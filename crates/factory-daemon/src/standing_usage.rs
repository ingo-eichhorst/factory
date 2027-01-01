//! What permanent agents use, booked beside the runs (#467).
//!
//! L4 reads L3's `StandingAgentUsageFact` on a timer: every session that is
//! up is asked now and then, and the last reading of one L3 ended is fetched
//! soon after. What a reading adds is worked out by
//! `factory_process::standing_usage`; here it is only given what the runs
//! read of the same conversations, so that nothing is counted twice.
//!
//! Nothing here can hold anything up. It is a loop of its own, an observer
//! that does not answer is a gap in the ledger with its reason, and a
//! reading that could not be kept is taken up again on the next pass.
use std::collections::BTreeMap;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use factory_core::error::Result;
use factory_core::usage::{SnapshotPoint, UsageSnapshot};
use factory_kernel::{StandingAgentUsage, StandingAgentUsageFact};
use factory_process::standing_usage;
use factory_process::usage::RunReading;

use crate::l4_service::L4Service;
use crate::l4_spawner::L4Spawner;

/// How soon the last reading of an ended session is booked.
const COLLECT_EVERY: Duration = Duration::from_secs(30);

/// Every how many passes the sessions that are up are asked: ten minutes.
/// Each time starts the observer's plugin once per agent.
const ASK_LIVE_EVERY: u32 = 20;

/// A snapshot is stored a little after the moment it is as of.
const STORED_LATE: TimeDelta = TimeDelta::minutes(1);

/// How long an ended run's last reading may still be on its way.
const LAST_READING: TimeDelta = TimeDelta::minutes(10);

pub(crate) async fn run(l4: L4Spawner, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut timer = tokio::time::interval(COLLECT_EVERY);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    for pass in 0u32.. {
        tokio::select! {
            _ = timer.tick() => l4.book_standing_usage(pass % ASK_LIVE_EVERY == 0).await,
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    // The sessions live on and are asked again after the
                    // restart; the readings of ended ones are only in memory.
                    l4.book_standing_usage(false).await;
                    return;
                }
            }
        }
    }
}

impl crate::engine::Engine {
    /// Install the instance database's ledger in place of the in-memory one
    /// `Engine::new` starts with.
    pub fn with_standing_usage_store(mut self, store: standing_usage::store::StandingUsageStore) -> Self {
        self.l4.standing_usage = store;
        self
    }
}

impl L4Service<'_> {
    /// Book what standing agents used since the last time: the last readings
    /// of ended sessions, and with `ask_live` those of every one that is up.
    pub(crate) async fn book_standing_usage(&self, ask_live: bool) {
        let mut cursor = self.state.standing_usage_cursor.lock().await;
        let fact = match self.wiring.facts().get::<StandingAgentUsageFact>(&(*cursor, ask_live)).await {
            Ok(fact) => fact,
            Err(e) => {
                tracing::warn!("could not read what standing agents used: {e}");
                return;
            }
        };
        let mut all_kept = true;
        for reading in &fact.readings {
            if let Err(e) = self.book_reading(reading).await {
                tracing::warn!(agent = %reading.subject, "what a standing agent used was not booked: {e}");
                all_kept = false;
            }
        }
        // Booking one twice changes nothing, so the lot is read again.
        if all_kept {
            *cursor = fact.next;
        }
    }

    async fn book_reading(&self, reading: &StandingAgentUsage) -> Result<()> {
        let provider = self.provider_account_of(reading);
        // The lock a run's snapshots are stored under: none may land between
        // looking what runs read and moving the mark past it.
        let _guard = self.state.usage_edit.lock().await;
        let ledger = self.state.standing_usage.ledger(reading, provider.as_deref()).await?;
        let mut runs = BTreeMap::new();
        let listed = reading.usage.value.iter().flat_map(|usage| &usage.sessions);
        for session in listed.filter(|session| !session.is_process_placeholder()) {
            let since = ledger.marks.get(&session.session_id).map(|mark| mark.at);
            runs.insert(session.session_id.clone(), self.runs_reading(&session.session_id, since).await?);
        }
        let (row, marks) = standing_usage::book(reading, provider.as_deref(), &runs, ledger);
        self.state.standing_usage.keep(row, marks).await
    }

    /// The account a standing agent's use is on: its declaration's, on the
    /// harness this session was started with.
    fn provider_account_of(&self, reading: &StandingAgentUsage) -> Option<String> {
        let declared = self.wiring.resolve_agent(&reading.scope, &reading.agent).ok().and_then(|(_, _, declared)| declared);
        let infrastructure = &self.wiring.snapshot().config.infrastructure;
        infrastructure.provider_account(declared.as_ref(), &reading.adapter)
    }

    /// What runs read of `conversation` since it was last booked, oldest first.
    async fn runs_reading(&self, conversation: &str, since: Option<DateTime<Utc>>) -> Result<Vec<RunReading>> {
        let mut readings = Vec::new();
        for id in self.state.store.runs_that_read(conversation, since.map(|at| at - STORED_LATE)).await? {
            let snapshots = self.state.store.usage_snapshots(&id).await?;
            let open = match self.state.store.get_run(&id).await? {
                // Ended, and its last reading may still be on its way.
                Some(run) if run.status.is_terminal() => {
                    let read = |s: &UsageSnapshot| s.point == SnapshotPoint::RunEnd;
                    !snapshots.iter().any(read) && run.ended_at.is_some_and(|end| Utc::now() - end < LAST_READING)
                }
                Some(_) => true,
                None => false,
            };
            readings.extend(RunReading::of(&snapshots, conversation, open));
        }
        readings.sort_by_key(|reading| reading.last.0);
        Ok(readings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::tests::{recording_engine, StubRuntime};
    use crate::engine::Engine;
    use factory_core::adapter::runtime::RuntimeStatus;
    use factory_core::protocol::{Payload, Request, Response};
    use factory_core::run::{RunStatus, Trigger};
    use factory_core::task::{NewTask, TaskReport};
    use factory_core::usage::{CostGroupBy, CostReport, SessionUsage, UsageState};
    use std::sync::Arc;

    const KEEPER: &str = "demo/keeper";

    /// A permanent agent that may work on tasks as well, and its observer.
    async fn up() -> (Arc<Engine>, Arc<StubRuntime>, std::path::PathBuf) {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: keeper\n    harness: configured\n    lifetime: permanent\n    max_sessions: 3\n",
        );
        engine.l3_service().reconcile_agents().await;
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        (engine, stub, root)
    }

    fn used(conversation: &str, input: u64, usd: f64) -> SessionUsage {
        let tokens = serde_json::json!({"input": input, "output": 0, "cache_read": 0, "cache_write": 0});
        let session = serde_json::json!({
            "session_id": conversation, "adapter": "configured", "tokens": tokens,
            "cost": {"usd": usd, "pricing_source": "prices@1"},
            "last_assistant_text": "never kept",
        });
        SessionUsage::parse(&serde_json::json!({"schema": 1, "sessions": [session]}).to_string()).unwrap()
    }

    /// What `factory cost` is answered.
    async fn costs(engine: &Arc<Engine>, group_by: CostGroupBy) -> CostReport {
        let to = Some(Utc::now() + TimeDelta::seconds(1));
        match engine.handle_request(Request::Costs { group_by, from: None, to, scope: None }).await {
            Response::Ok { data: Payload::Costs { report } } => report,
            other => panic!("{other:?}"),
        }
    }

    /// Each group's cost in cents, runs and standing agents.
    async fn groups(engine: &Arc<Engine>, group_by: CostGroupBy) -> Vec<(String, u32, u32, u32)> {
        let report = costs(engine, group_by).await;
        let cents = |usd: f64| (usd * 100.0).round() as u32;
        report.rows.iter().map(|row| (row.key.clone(), cents(row.cost_usd), row.runs, row.standing.agents)).collect()
    }

    async fn book(engine: &Arc<Engine>) {
        engine.l4_spawner().book_standing_usage(true).await;
    }

    async fn dispatched(engine: &Arc<Engine>) -> (String, factory_core::run::Run) {
        let new = NewTask {
            title: "t".into(),
            instructions: "i".into(),
            scope: Some("demo".into()),
            agent: Some("keeper".into()),
            worktree: Some(false),
            ..Default::default()
        };
        let task = engine.l4_service().create(new).await.unwrap();
        engine.l4_service().start_run(&task.id, Trigger::Manual).await;
        let run = engine.l4.store.active_run(&task.id).await.unwrap().expect("dispatched");
        (task.id, run)
    }

    async fn done(engine: &Arc<Engine>, task: &str, run: &factory_core::run::Run) -> factory_core::run::Run {
        let report = TaskReport {
            artifacts: Vec::new(),
            status: Some(RunStatus::Done),
            message: None,
            result: Some("ok".into()),
            send_to: None,
            error: None,
            choice: None,
            token: run.token.clone(),
        };
        engine.l4_service().report(task, report).await.unwrap();
        engine.l4.store.get_run(&run.id).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn a_permanent_agents_use_is_in_the_costs_once_as_a_row_of_its_own() {
        let (engine, stub, root) = up().await;
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        book(&engine).await;
        stub.set_session_usage(KEEPER, used("a", 250, 2.5));
        book(&engine).await;
        book(&engine).await;
        assert_eq!(groups(&engine, CostGroupBy::Agent).await, [("demo/keeper (standing)".into(), 250, 0, 1)]);
        assert_eq!(groups(&engine, CostGroupBy::Scope).await, [("demo".into(), 250, 0, 1)]);
        assert_eq!(groups(&engine, CostGroupBy::Task).await, [("(standing agents)".into(), 250, 0, 1)]);
        let report = costs(&engine, CostGroupBy::Task).await;
        assert_eq!((report.total.tokens.input, report.total.cost_usd), (250, 2.5));
        assert_eq!((report.total.standing.unknown, report.total.standing.partial), (0, 0));
        assert_eq!((report.daily.len(), report.daily[0].spent.cost_usd), (1, 2.5));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn nothing_is_counted_twice_when_it_works_on_a_run_too() {
        // In a conversation of the run's own, and, as an observer that
        // cannot tell the two sessions apart would say, in the same one.
        for (in_the_run, then) in [("b", 150), ("a", 170)] {
            let (engine, stub, root) = up().await;
            stub.set_session_usage(KEEPER, used("a", 100, 1.0));
            book(&engine).await;

            stub.set_usage_of_others(if in_the_run == "a" { used("a", 150, 1.5) } else { SessionUsage::nothing() });
            let (task, run) = dispatched(&engine).await;
            stub.set_usage_of_others(used(in_the_run, 400, 4.0));
            stub.set_session_usage(KEEPER, used("a", if in_the_run == "a" { 300 } else { 150 }, if in_the_run == "a" { 3.0 } else { 1.5 }));
            book(&engine).await;
            let run = done(&engine, &task, &run).await;
            let of_the_run = run.usage.unwrap().cost_usd.unwrap();
            if in_the_run == "a" {
                assert!((of_the_run - 2.5).abs() < 1e-9);
                stub.set_session_usage(KEEPER, used("a", 420, 4.2));
            }
            book(&engine).await;

            let by_agent = groups(&engine, CostGroupBy::Agent).await;
            let of_run = ("demo/keeper".to_string(), (of_the_run * 100.0).round() as u32, 1, 0);
            assert_eq!(by_agent, [of_run.clone(), ("demo/keeper (standing)".into(), then, 0, 1)]);
            let by_scope = groups(&engine, CostGroupBy::Scope).await;
            assert_eq!(by_scope, [("demo".to_string(), of_run.1 + then, 1, 1)], "one conversation, each part once");
            std::fs::remove_dir_all(root).ok();
        }
    }

    #[tokio::test]
    async fn a_session_is_read_right_before_it_is_ended_and_says_so_when_it_was_not() {
        let (engine, stub, root) = up().await;
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        book(&engine).await;
        // Nobody asks the live sessions from here on.
        let collect = || async { engine.l4_spawner().book_standing_usage(false).await };
        stub.set_session_usage(KEEPER, used("a", 180, 1.8));
        let stopped = engine.handle_request(Request::AgentStop { id: KEEPER.into() }).await;
        assert!(matches!(stopped, Response::Ok { .. }), "{stopped:?}");
        collect().await;
        assert_eq!(groups(&engine, CostGroupBy::Scope).await, [("demo".into(), 180, 0, 1)]);
        assert_eq!(costs(&engine, CostGroupBy::Scope).await.total.standing.partial, 0, "all of it");

        // Up again, in a new conversation, and then its session just dies.
        stub.set_session_usage(KEEPER, used("b", 20, 0.2));
        engine.l3_service().start_instance("demo", "keeper", 1).await.unwrap();
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        book(&engine).await;
        stub.set_status(KEEPER, RuntimeStatus::Gone);
        engine.l3_service().supervise_agents().await;
        collect().await;
        let total = costs(&engine, CostGroupBy::Scope).await.total;
        assert_eq!(((total.cost_usd * 100.0).round(), total.standing.agents, total.standing.partial), (200.0, 1, 1));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn with_no_answer_it_is_listed_as_unknown_and_everything_goes_on() {
        let (engine, stub, root) = up().await;
        book(&engine).await;
        let total = costs(&engine, CostGroupBy::Scope).await.total;
        assert_eq!((total.cost_usd, total.standing.agents, total.standing.unknown), (0.0, 1, 1));
        let rows = engine.l4.standing_usage.between(DateTime::UNIX_EPOCH, Utc::now()).await.unwrap();
        assert_eq!(rows[0].unknown.as_deref(), Some("the stub observer has no source for usage"));

        // An observer that sees its process only: still no conversation.
        stub.set_session_usage(KEEPER, used("proc-7", 0, 0.0));
        book(&engine).await;
        assert_eq!(costs(&engine, CostGroupBy::Scope).await.total.standing.unknown, 1);

        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        book(&engine).await;
        stub.forget_usage(KEEPER);
        book(&engine).await;
        let total = costs(&engine, CostGroupBy::Scope).await.total;
        assert_eq!((total.cost_usd, total.standing.unknown, total.standing.partial), (1.0, 0, 1), "at least that");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn with_observing_switched_off_a_run_starts_and_finishes_and_says_why_its_usage_is_unknown() {
        let (engine, stub, root) = up().await;
        engine.shared.factory.write().unwrap().config.daemon.session_observer = "none".into();
        stub.set_usage_of_others(used("b", 400, 4.0));
        let (task, run) = dispatched(&engine).await;
        let run = done(&engine, &task, &run).await;
        assert_eq!(run.status, RunStatus::Done);
        let usage = run.usage.unwrap();
        assert_eq!((usage.state, usage.cost_usd), (UsageState::Unknown, None));
        assert!(usage.reason.as_deref().unwrap().contains("no session observer is switched on"), "{usage:?}");
        book(&engine).await;
        let total = costs(&engine, CostGroupBy::Scope).await.total;
        assert_eq!((total.runs_unknown, total.standing.unknown, total.cost_usd), (1, 1, 0.0));
        std::fs::remove_dir_all(root).ok();
    }
}
