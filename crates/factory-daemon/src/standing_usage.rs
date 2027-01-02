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
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use factory_core::error::Result;
use factory_core::event::Event;
use factory_core::run::{Run, RunPatch};
use factory_core::usage::{direct_usage, SnapshotPoint, UsageSnapshot};
use factory_kernel::{StandingAgentUsage, StandingAgentUsageFact, StandingUsageQuery};
use factory_process::standing_usage;
use factory_process::usage::RunReading;

use crate::l4_service::L4Service;
use crate::l4_spawner::L4Spawner;

/// How soon the last reading of an ended session is booked.
const COLLECT_EVERY: Duration = Duration::from_secs(30);

/// Every how many passes the sessions that are up are asked: ten minutes.
/// Each time starts the observer's plugin once per agent.
const ASK_LIVE_EVERY: u32 = 20;

/// How long a shutdown waits for the last readings to be booked.
const FINISH_WAIT: Duration = Duration::from_secs(5);

/// A snapshot is stored a little after the moment it is as of.
const STORED_LATE: TimeDelta = TimeDelta::minutes(1);

/// How long an ended run's last reading may still be on its way.
const LAST_READING: TimeDelta = TimeDelta::minutes(10);

/// Books until `shutdown`, and then stops at once, in the middle of a pass if
/// need be: the sessions live on and are asked again after the restart.
/// [`finish`] is the other half.
pub(crate) async fn run(l4: L4Spawner, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut timer = tokio::time::interval(COLLECT_EVERY);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let passes = async {
        let mut pass = 0;
        loop {
            tokio::select! {
                _ = timer.tick() => {
                    l4.book_standing_usage(pass == 0).await;
                    pass = (pass + 1) % ASK_LIVE_EVERY;
                }
                // Work an agent just opened or closed is read at once: what it
                // used is the difference between the two.
                () = l4.own_work_to_read() => l4.read_own_work().await,
            }
        }
    };
    tokio::select! {
        _ = passes => {}
        _ = shutdown.wait_for(|down| *down) => {}
    }
}

/// Book the last readings of ended sessions, which are only in memory. For
/// the very end of a shutdown, when nobody can end a session any more.
pub(crate) async fn finish(l4: &L4Spawner, booking: tokio::task::JoinHandle<()>) {
    booking.abort();
    let last = async {
        l4.read_own_work().await;
        l4.book_standing_usage(false).await;
    };
    if tokio::time::timeout(FINISH_WAIT, last).await.is_err() {
        tracing::warn!("the last use of standing agents ended just now was not booked in time");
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
        let query = StandingUsageQuery::Since { cursor: *cursor, ask_live };
        let fact = match self.wiring.facts().get::<StandingAgentUsageFact>(&query).await {
            Ok(fact) => fact,
            Err(e) => {
                tracing::warn!("could not read what standing agents used: {e}");
                return;
            }
        };
        let mut failed = BTreeSet::new();
        for reading in &fact.readings {
            // A newer one booked first would make the one that failed look
            // old, and it would never be taken up again.
            if failed.contains(reading.subject.as_str()) {
                continue;
            }
            // First for the task the agent has open (#476): what that read is the
            // task's, and the ledger leaves it out.
            self.read_for_open_work(reading).await;
            if let Err(e) = self.book_reading(reading).await {
                tracing::warn!(agent = %reading.subject, "what a standing agent used was not booked: {e}");
                failed.insert(reading.subject.as_str());
            }
        }
        // Booking one twice changes nothing, so the lot is read again.
        if failed.is_empty() {
            *cursor = fact.next;
        }
    }

    /// Read the sessions whose agents opened or closed a task for their own
    /// work (#476) since the last time.
    pub(crate) async fn read_own_work(&self) {
        for (run_id, point) in self.state.direct.take_to_read() {
            let Ok(Some(run)) = self.state.store.get_run(&run_id).await else { continue };
            let Some(direct) = &run.direct else { continue };
            let query = StandingUsageQuery::Now(direct.subject.clone());
            match self.wiring.facts().get::<StandingAgentUsageFact>(&query).await {
                Ok(fact) => {
                    for reading in &fact.readings {
                        self.keep_own_reading(&run, point, reading).await;
                    }
                }
                Err(e) => tracing::warn!(run = %run.id, "could not read what a standing agent used for its task: {e}"),
            }
        }
    }

    /// A reading of a session whose agent has a task open. A long task has a
    /// figure while it goes on, and one whose session ends keeps its last.
    async fn read_for_open_work(&self, reading: &StandingAgentUsage) {
        if let Ok(Some(run)) = self.open_direct(&reading.subject).await {
            if run.started_at <= reading.at {
                self.keep_own_reading(&run, SnapshotPoint::TurnEnded, reading).await;
            }
        }
    }

    /// Keep a reading of the session as one of the run's, and bring the run's
    /// usage up to date: the same two steps as for a run with a session of its
    /// own, except that the conversation may change meanwhile. From its first
    /// reading to its last a conversation is the run's (`RunReading`), so the
    /// ledger books none of that again.
    ///
    /// Without a first reading there is nothing to take a difference from, so
    /// no later one is kept either: what was used then stays the standing
    /// agent's in the ledger, and the run says it is unknown.
    async fn keep_own_reading(&self, run: &Run, point: SnapshotPoint, reading: &StandingAgentUsage) {
        let _guard = self.state.usage_edit.lock().await;
        let mut snapshots = self.state.store.usage_snapshots(&run.id).await.unwrap_or_default();
        let began = snapshots.iter().any(|s| s.point == SnapshotPoint::Dispatch && s.usage.is_some());
        if point != SnapshotPoint::Dispatch && !began {
            return;
        }
        let snapshot = UsageSnapshot {
            run_id: run.id.clone(),
            task_id: run.task_id.clone(),
            point,
            at: reading.at,
            runtime: run.runtime.clone(),
            usage: reading.usage.value.clone(),
            unknown: reading.usage.unknown.clone(),
        };
        if let Err(e) = self.state.store.append_usage(&snapshot).await {
            tracing::warn!(run = %run.id, "could not keep what a standing agent used for its task: {e}");
            return;
        }
        snapshots.push(snapshot);
        let patch = RunPatch {
            usage: Some(direct_usage(&snapshots)),
            provider_account: reading.provider_account.clone(),
            ..Default::default()
        };
        match self.state.store.update_run(&run.id, &patch).await {
            Ok(run) => self.wiring.bus().publish(Event::RunUpdated { run: run.redacted() }),
            Err(e) => tracing::warn!(run = %run.id, "could not record what a standing agent used for its task: {e}"),
        }
    }

    async fn book_reading(&self, reading: &StandingAgentUsage) -> Result<()> {
        let provider = reading.provider_account.as_deref();
        self.state.account_limits.note(provider, &reading.adapter, reading.usage.value.as_ref(), reading.at);
        // The lock a run's snapshots are stored under: none may land between
        // looking what runs read and moving the mark past it.
        let _guard = self.state.usage_edit.lock().await;
        let ledger = self.state.standing_usage.ledger(reading, provider).await?;
        let mut runs = BTreeMap::new();
        let listed = reading.usage.value.iter().flat_map(|usage| &usage.sessions);
        for session in listed.filter(|session| !session.is_process_placeholder()) {
            let since = ledger.marks.get(&session.session_id).map(|mark| mark.at);
            runs.insert(session.session_id.clone(), self.runs_reading(&session.session_id, since).await?);
        }
        let (row, marks) = standing_usage::book(reading, provider, &runs, ledger);
        self.state.standing_usage.keep(row, marks).await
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
    use crate::agents::tests::{config_file, recording_engine, scaled_engine, StubRuntime};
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
        match engine.handle_request(Request::Costs { group_by, from: None, to, scope: None, direct: false }).await {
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
            estimate_seconds: None,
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

    /// What the agent says about its own work, with its session's token.
    async fn work(engine: &Arc<Engine>, call: factory_core::direct::WorkCall) -> Option<String> {
        let token = crate::agents::tests::instance(engine, KEEPER).await.token;
        let request = Request::Work(call.into());
        match engine.handle(factory_core::protocol::Envelope { request, token }).await {
            Response::Ok { data: Payload::Work { work } } => work.task,
            other => panic!("{other:?}"),
        }
    }

    fn open() -> factory_core::direct::WorkCall {
        factory_core::direct::WorkCall::Start { title: Some("Tidy up".into()), estimate_seconds: Some(600) }
    }

    async fn run_of(engine: &Arc<Engine>, task: &str) -> Run {
        engine.l4.store.runs(task, 1).await.unwrap().remove(0)
    }

    #[tokio::test]
    async fn its_own_work_has_what_was_used_while_it_was_open_and_the_rest_stays_with_the_agent() {
        let (engine, stub, root) = up().await;
        let l4 = || engine.l4_spawner();
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        book(&engine).await;
        let task = work(&engine, open()).await.unwrap();
        l4().read_own_work().await;
        stub.set_session_usage(KEEPER, used("a", 150, 1.5));
        book(&engine).await;
        let so_far = run_of(&engine, &task).await.usage.unwrap().cost_usd.unwrap();
        assert!((so_far - 0.5).abs() < 1e-9, "a long task has a figure while it goes on: {so_far}");

        stub.set_session_usage(KEEPER, used("a", 300, 3.0));
        work(&engine, factory_core::direct::WorkCall::Done { text: None }).await;
        l4().read_own_work().await;
        stub.set_session_usage(KEEPER, used("a", 320, 3.2));
        book(&engine).await;
        let usage = run_of(&engine, &task).await.usage.unwrap();
        assert!((usage.cost_usd.unwrap() - 2.0).abs() < 1e-9);
        assert_eq!(usage.tokens.input, Some(200));

        assert_eq!(groups(&engine, CostGroupBy::Agent).await, [("demo/keeper (standing)".into(), 320, 0, 1)]);
        assert_eq!(groups(&engine, CostGroupBy::Workflow).await, [("(standing agents)".into(), 320, 0, 1)]);
        let mut by_task = groups(&engine, CostGroupBy::Task).await;
        by_task.sort_by_key(|row| row.1);
        assert_eq!(by_task, [("(standing agents)".to_string(), 120, 0, 1), (task.clone(), 200, 0, 0)]);
        let report = costs(&engine, CostGroupBy::Scope).await;
        let direct = &report.total.direct;
        assert_eq!((direct.tasks, direct.unknown, direct.partial, (direct.cost_usd * 100.0).round()), (1, 0, 0, 200.0));
        assert_eq!((report.total.runs, report.total.estimated_runs), (0, 0), "no dispatched run, and no estimate of one");
        assert_eq!(((report.daily[0].spent.cost_usd * 100.0).round(), report.daily[0].spent.direct.tasks), (320.0, 1));

        let Response::Ok { data: Payload::TaskUsage { usage } } = engine.handle_request(Request::TaskUsage { id: task.clone() }).await else { panic!() };
        assert_eq!((usage.total.direct.tasks, usage.total.runs, (usage.total.cost_usd * 100.0).round()), (1, 0, 200.0));
        let time = usage.time_comparison.unwrap();
        assert_eq!(time.actual, run_of(&engine, &task).await.direct.unwrap().worked_seconds, "working time, not time on the clock");

        let alone = Request::Costs { group_by: CostGroupBy::Agent, from: None, to: None, scope: None, direct: true };
        let Response::Ok { data: Payload::Costs { report } } = engine.handle_request(alone).await else { panic!() };
        assert_eq!(((report.total.cost_usd * 100.0).round(), report.total.standing.agents, report.rows.len()), (200.0, 0, 1));
        std::fs::remove_dir_all(root).ok();
    }

    /// The conversation is cleared, or the agent started afresh, while its task is open.
    #[tokio::test]
    async fn own_work_that_goes_on_in_another_conversation_keeps_what_the_first_one_used() {
        let (engine, stub, root) = up().await;
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        book(&engine).await;
        let task = work(&engine, open()).await.unwrap();
        engine.l4_spawner().read_own_work().await;
        stub.set_session_usage(KEEPER, used("a", 250, 2.5));
        book(&engine).await;
        stub.set_session_usage(KEEPER, used("b", 40, 0.4));
        book(&engine).await;
        let cents = |run: Run| (run.usage.unwrap().cost_usd.unwrap() * 100.0).round();
        assert_eq!(cents(run_of(&engine, &task).await), 190.0, "150 of the first and 40 of the second");
        stub.set_session_usage(KEEPER, used("b", 60, 0.6));
        work(&engine, factory_core::direct::WorkCall::Done { text: None }).await;
        engine.l4_spawner().read_own_work().await;
        stub.set_session_usage(KEEPER, used("b", 70, 0.7));
        book(&engine).await;
        assert_eq!(cents(run_of(&engine, &task).await), 210.0);
        let total = costs(&engine, CostGroupBy::Scope).await.total;
        assert_eq!(((total.cost_usd * 100.0).round(), total.tokens.input), (320.0, 320), "all that was used, once");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn own_work_whose_start_was_not_read_is_unknown_and_its_use_stays_with_the_agent() {
        let (engine, stub, root) = up().await;
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        book(&engine).await;
        stub.forget_usage(KEEPER);
        let task = work(&engine, open()).await.unwrap();
        engine.l4_spawner().read_own_work().await;
        stub.set_session_usage(KEEPER, used("a", 300, 3.0));
        book(&engine).await;
        work(&engine, factory_core::direct::WorkCall::Done { text: None }).await;
        engine.l4_spawner().read_own_work().await;
        book(&engine).await;
        let usage = run_of(&engine, &task).await.usage.expect("that nobody could say");
        assert!(!usage.is_known());
        let total = costs(&engine, CostGroupBy::Scope).await.total;
        assert_eq!((total.cost_usd, total.direct.tasks, total.direct.unknown, total.direct.cost_usd), (3.0, 1, 1, 0.0));
        std::fs::remove_dir_all(root).ok();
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

    async fn rows(engine: &Arc<Engine>) -> Vec<standing_usage::StandingUsage> {
        engine.l4.standing_usage.between(DateTime::UNIX_EPOCH, Utc::now()).await.unwrap()
    }

    async fn stop(engine: &Arc<Engine>, id: &str) {
        let stopped = engine.handle_request(Request::AgentStop { id: id.into() }).await;
        assert!(matches!(stopped, Response::Ok { .. }), "{stopped:?}");
    }

    #[tokio::test]
    async fn a_session_somebody_is_ending_is_theirs_to_read_last() {
        let (engine, stub, root) = up().await;
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        let ending = engine.l3.lifecycle.hold(KEEPER).await;
        let pass = tokio::spawn({
            let engine = engine.clone();
            async move { book(&engine).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!pass.is_finished(), "it waits for whoever is ending the session");
        let mut agent = engine.l3.agents.get_agent(KEEPER).await.unwrap().unwrap();
        agent.state = factory_core::agent::AgentState::Stopped;
        engine.l3.agents.put_agent(&agent).await.unwrap();
        drop(ending);
        pass.await.unwrap();
        assert!(rows(&engine).await.is_empty(), "and leaves the last word to them");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn its_use_is_on_the_account_its_session_was_started_on_whatever_becomes_of_its_declaration() {
        let (engine, stub, root) = up().await;
        {
            let config = &mut engine.shared.factory.write().unwrap().config;
            config.infrastructure = serde_yaml_ng::from_str(
                "providers:\n  - {name: by-harness, vendor: v, kind: subscription, harnesses: [configured]}\n  - {name: its-own, vendor: v, kind: subscription, harnesses: []}\n  - {name: other, vendor: v, kind: subscription, harnesses: [bypid]}\n",
            )
            .unwrap();
            config.scopes[0].agents[0].provider = Some("its-own".into());
        }
        // Up since before the account was written down: the declaration's.
        stub.set_session_usage(KEEPER, used("a", 10, 0.1));
        book(&engine).await;
        stop(&engine, KEEPER).await;
        // On another harness than its declaration's it is on that one's.
        let mut agent = engine.l3.agents.get_agent(KEEPER).await.unwrap().unwrap();
        let declared = agent.assigned_harness.replace(factory_agents::roster::HarnessChoice { harness: "bypid".into(), model: None });
        engine.l3.agents.put_agent(&agent).await.unwrap();
        let moved = engine.l3_service().start_instance("demo", "keeper", 1).await.unwrap();
        assert_eq!(moved.provider_account.as_deref(), Some("other"));
        stop(&engine, KEEPER).await;
        agent.assigned_harness = declared;
        engine.l3.agents.put_agent(&agent).await.unwrap();
        engine.l3_service().start_instance("demo", "keeper", 1).await.unwrap();
        // Gone from the configuration before its last reading is booked.
        engine.shared.factory.write().unwrap().config.scopes[0].agents.clear();
        stub.set_session_usage(KEEPER, used("b", 20, 0.2));
        stop(&engine, KEEPER).await;
        book(&engine).await;
        let accounts: Vec<_> = rows(&engine).await.into_iter().map(|row| (row.provider_account.unwrap(), row.tokens.input)).collect();
        assert_eq!(accounts, [("its-own".to_string(), Some(30))]);

        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_agent_given_work_while_its_usage_is_read_is_not_stopped() {
        let (engine, stub, root) = scaled_engine("- name: keeper\n  harness: configured\n  lifetime: permanent\n");
        let marker = std::fs::read_to_string(config_file(&root)).unwrap();
        engine.l3_service().reconcile_agents().await;
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        stub.work_when_asked.store(true, std::sync::atomic::Ordering::SeqCst);
        let refused = |response: Response| match response {
            Response::Error { message, .. } => assert!(message.contains("othing was"), "{message}"),
            other => panic!("{other:?}"),
        };
        refused(engine.handle_request(Request::AgentRestart { id: KEEPER.into(), fresh: true }).await);
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        refused(engine.handle_request(Request::AgentRename { scope: "demo".into(), from: "keeper".into(), to: "warden".into() }).await);
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        assert_eq!(std::fs::read_to_string(config_file(&root)).unwrap(), marker, "not even its name changed");
        // Above its count, so it is to go as soon as it is idle.
        engine.shared.factory.write().unwrap().config.scopes[0].agents[0].instances = Some(1);
        let mut extra = engine.l3.agents.get_agent(KEEPER).await.unwrap().unwrap().as_instance(2);
        extra.session.as_mut().unwrap().handle = StubRuntime::handle(&extra.id);
        engine.l3.agents.put_agent(&extra).await.unwrap();
        stub.set_status(&extra.id, RuntimeStatus::Idle);
        engine.l3_service().supervise_agents().await;
        assert!(stub.stopped_handles().is_empty(), "{:?}", stub.stopped_handles());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_shutdown_breaks_off_a_pass_and_books_what_ends_up_to_its_own_end() {
        let (engine, stub, root) = up().await;
        stub.set_usage_hanging(KEEPER, true);
        let (down, heard) = tokio::sync::watch::channel(false);
        let mut booking = tokio::spawn(run(engine.l4_spawner(), heard));
        tokio::time::sleep(Duration::from_millis(50)).await;
        down.send(true).unwrap();
        let broken_off = tokio::time::timeout(Duration::from_secs(2), &mut booking).await;
        broken_off.expect("it does not wait for the observer").unwrap();
        // The interfaces still finish what they were asked.
        stub.set_usage_hanging(KEEPER, false);
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        stop(&engine, KEEPER).await;
        assert!(rows(&engine).await.is_empty());
        finish(&engine.l4_spawner(), tokio::spawn(async {})).await;
        assert_eq!(rows(&engine).await[0].tokens.input, Some(100));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_reading_that_could_not_be_kept_is_taken_up_again_before_any_later_one() {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: keeper\n    harness: configured\n    lifetime: permanent\n",
        );
        let path = root.join("ledger.sqlite");
        let store = standing_usage::store::StandingUsageStore::open(&path).unwrap();
        let engine = Arc::into_inner(engine).expect("nobody else has it yet");
        let engine = Arc::new(engine.with_standing_usage_store(store));
        engine.l3_service().reconcile_agents().await;
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        stub.set_session_usage(KEEPER, used("a", 100, 1.0));
        book(&engine).await;
        // The store refuses what the ended session adds, and nothing else.
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER busy BEFORE INSERT ON standing_usage
             WHEN json_extract(NEW.data, '$.tokens.input') IN (80, 180) BEGIN SELECT RAISE(ABORT, 'busy'); END;",
        )
        .unwrap();
        stub.set_session_usage(KEEPER, used("a", 180, 1.8));
        stop(&engine, KEEPER).await;
        engine.l3_service().start_instance("demo", "keeper", 1).await.unwrap();
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        stub.set_session_usage(KEEPER, used("b", 20, 0.2));
        book(&engine).await;
        assert_eq!(costs(&engine, CostGroupBy::Scope).await.total.tokens.input, 100);
        conn.execute_batch("DROP TRIGGER busy;").unwrap();
        book(&engine).await;
        let total = costs(&engine, CostGroupBy::Scope).await.total;
        assert_eq!((total.tokens.input, total.standing.partial), (200, 0), "both sessions, and nothing missing");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_rename_undoes_no_stop_and_leaves_an_instance_in_other_hands_alone() {
        let (engine, stub, root) = scaled_engine("- name: keeper\n  harness: configured\n  lifetime: permanent\n");
        let marker = std::fs::read_to_string(config_file(&root)).unwrap();
        engine.l3_service().reconcile_agents().await;
        stub.set_status(KEEPER, RuntimeStatus::Idle);
        let rename = || Request::AgentRename { scope: "demo".into(), from: "keeper".into(), to: "warden".into() };
        let stopping = engine.l3.lifecycle.hold(KEEPER).await;
        match engine.handle_request(rename()).await {
            Response::Error { message, .. } => assert!(message.contains("being started, stopped or restarted"), "{message}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(std::fs::read_to_string(config_file(&root)).unwrap(), marker);
        assert!(stub.stopped_handles().is_empty());

        // Free in a moment, and what was done to it in that moment stands.
        let renaming = tokio::spawn({
            let (engine, rename) = (engine.clone(), rename());
            async move { engine.handle_request(rename).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        let mut agent = engine.l3.agents.get_agent(KEEPER).await.unwrap().unwrap();
        (agent.state, agent.session) = (factory_core::agent::AgentState::Stopped, None);
        engine.l3.agents.put_agent(&agent).await.unwrap();
        drop(stopping);
        let renamed = renaming.await.unwrap();
        assert!(matches!(renamed, Response::Ok { .. }), "{renamed:?}");
        let moved = engine.l3.agents.get_agent("demo/warden").await.unwrap().unwrap();
        assert_eq!(moved.state, factory_core::agent::AgentState::Stopped, "somebody stopped it");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_instance_added_while_a_rename_waits_is_not_moved_unheld() {
        // Added while the rename waits for the first one, and while it asks
        // the first one what it used.
        for asking in [false, true] {
            let (engine, stub, root) = scaled_engine("- name: keeper\n  harness: configured\n  lifetime: permanent\n");
            let marker = std::fs::read_to_string(config_file(&root)).unwrap();
            engine.l3_service().reconcile_agents().await;
            stub.set_status(KEEPER, RuntimeStatus::Idle);
            stub.set_usage_hanging(KEEPER, asking);
            let busy = if asking { None } else { Some(engine.l3.lifecycle.hold(KEEPER).await) };
            let renaming = tokio::spawn({
                let engine = engine.clone();
                let rename = Request::AgentRename { scope: "demo".into(), from: "keeper".into(), to: "warden".into() };
                async move { engine.handle_request(rename).await }
            });
            tokio::time::sleep(Duration::from_millis(200)).await;
            let second = "demo/keeper#2";
            let first = engine.l3.agents.get_agent(KEEPER).await.unwrap().unwrap();
            let mut added = first.as_instance(2);
            (added.state, added.session) = (factory_core::agent::AgentState::Ready, None);
            engine.l3.agents.put_agent(&added).await.unwrap();
            let _starting = engine.l3.lifecycle.try_hold(second).expect("nobody has it yet");
            drop(busy);
            match renaming.await.unwrap() {
                Response::Error { message, .. } => assert!(message.contains(second), "{message}"),
                other => panic!("{other:?}"),
            }
            assert_eq!(std::fs::read_to_string(config_file(&root)).unwrap(), marker);
            assert!(stub.stopped_handles().is_empty());
            assert!(engine.l3.agents.get_agent(second).await.unwrap().is_some());
            std::fs::remove_dir_all(root).ok();
        }
    }

    #[tokio::test]
    async fn one_slow_session_costs_a_rename_only_its_own_reading() {
        let (engine, stub, root) =
            scaled_engine("- name: keeper\n  harness: configured\n  lifetime: permanent\n  instances: 2\n");
        engine.l3_service().reconcile_agents().await;
        for id in [KEEPER, "demo/keeper#2"] {
            stub.set_status(id, RuntimeStatus::Idle);
        }
        stub.set_usage_hanging(KEEPER, true);
        stub.set_session_usage("demo/keeper#2", used("b", 100, 1.0));
        let rename = Request::AgentRename { scope: "demo".into(), from: "keeper".into(), to: "warden".into() };
        let renamed = engine.handle_request(rename).await;
        assert!(matches!(renamed, Response::Ok { .. }), "{renamed:?}");
        engine.l4_spawner().book_standing_usage(false).await;
        let rows = rows(&engine).await;
        let of = |id: &str| rows.iter().find(|row| row.agent == id).unwrap_or_else(|| panic!("{rows:?}"));
        assert!(of(KEEPER).unknown.as_deref().unwrap().contains("not read in time"));
        assert_eq!((of("demo/keeper#2").tokens.input, &of("demo/keeper#2").unknown), (Some(100), &None));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn surplus_instances_are_asked_at_once_and_one_wanted_again_meanwhile_stays() {
        let (engine, stub, root) =
            scaled_engine("- name: keeper\n  harness: configured\n  lifetime: permanent\n  instances: 3\n");
        engine.l3_service().reconcile_agents().await;
        for id in [KEEPER, "demo/keeper#2", "demo/keeper#3"] {
            stub.set_status(id, RuntimeStatus::Idle);
            stub.set_usage_hanging(id, true);
        }
        let count = |wanted| engine.shared.factory.write().unwrap().config.scopes[0].agents[0].instances = Some(wanted);
        count(1);
        let begun = std::time::Instant::now();
        let supervising = tokio::spawn({
            let engine = engine.clone();
            async move { engine.l3_service().supervise_agents().await }
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(engine.l3.lifecycle.try_hold("demo/keeper#2").is_none(), "nobody else may start or stop it meanwhile");
        count(2);
        supervising.await.unwrap();
        assert!(begun.elapsed() < Duration::from_millis(3900), "one wait, not one each: {:?}", begun.elapsed());
        assert_eq!(stub.stopped_handles(), [StubRuntime::handle("demo/keeper#3")]);
        assert!(engine.l3.agents.get_agent("demo/keeper#2").await.unwrap().unwrap().state.is_live());
        assert!(engine.l3.agents.get_agent("demo/keeper#3").await.unwrap().is_none());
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
