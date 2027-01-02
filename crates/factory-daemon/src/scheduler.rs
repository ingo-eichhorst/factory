//! Two loops on one timer: fire what is due, and notice which runs have gone
//! quiet.

use chrono::{DateTime, Utc};
use factory_agents::dispatch::Assignments;
use factory_core::adapter::runtime::RuntimeStatus;
use factory_core::run::{FailKind, Run, RunPatch, RunStatus, Trigger};
use factory_core::task::{Task, TaskEntry};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use crate::engine::Engine;
use crate::l4_service::L4Service;

/// The daemon's own patience, in seconds: what a run answers to when neither
/// its task nor its agent says otherwise.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Patience {
    pub(crate) ack: u64,
    pub(crate) timeout: u64,
    pub(crate) blocked: u64,
}

/// How long a run may take from its start to the moment its agent has the
/// task: the worktree, the sandbox, the session. Generous, because a busy
/// host makes every one of those slow and the slowest that bounds itself, a
/// sandbox, may take 30 minutes to create and 10 to upload. It is there for
/// the step that never comes back.
pub(crate) const SETUP_LIMIT: Duration = Duration::from_secs(45 * 60);

/// Whether a run's agent has been given its task yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Handover {
    At(DateTime<Utc>),
    /// This daemon is still setting the run up.
    Pending,
    /// The daemon that was setting it up is gone, and nothing goes on with it.
    Abandoned,
}

pub async fn run(engine: Arc<Engine>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let factory = engine.factory_snapshot();
    let tick = Duration::from_secs(factory.config.daemon.tick_seconds.max(1));
    let defaults = Patience {
        ack: factory.config.daemon.ack_timeout_seconds,
        timeout: factory.config.daemon.task_timeout_seconds,
        blocked: factory.config.daemon.blocked_timeout_seconds,
    };
    let mut ticker = tokio::time::interval(tick);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // How many ticks in a row each active run's session has read `Gone`.
    let mut gone_streaks: HashMap<String, u32> = HashMap::new();

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.changed() => {
                if *shutdown.borrow() { return; }
            }
        }

        // -- due tasks ---------------------------------------------------
        match engine.l4_service().due_now().await {
            Ok(due) => {
                for task in due {
                    // Held from the re-read to the move of `next_run_at`, so
                    // a `task.skip_next` in between cannot be fired past: a
                    // task whose slot changed since `due_now` read it is
                    // somebody else's decision now, and waits for the next
                    // tick to be looked at again.
                    let _slot = engine.l4.schedule_lock.lock().await;
                    let Some(task) = engine.l4_service().still_due(&task).await else {
                        continue;
                    };
                    // A task with a queued retry (`pending_retry`, set only by
                    // `Engine::queue_or_end_retry`) is due here because its
                    // backoff elapsed, not because the schedule's own next
                    // slot arrived -- so it gets `resume_from_retry` rather
                    // than `advance_schedule`, and `Trigger::Retry` rather
                    // than `Trigger::Schedule`. Either way the next firing is
                    // moved before dispatching, so a dispatch that takes
                    // longer than the interval cannot start the same task
                    // twice -- see each function's own comment for why they
                    // move it differently.
                    //
                    // The slot is read off the task first, because both of
                    // those move `next_run_at` on and it is gone after: it is
                    // when this run became due, and -- for the schedule's own
                    // firing -- the slot that fired it.
                    let slot = task.next_run_at.unwrap_or_else(Utc::now);
                    let retry = task.pending_retry.is_some();
                    let due = engine.l4_service().due_for(&task, slot, !retry).await;
                    let (trigger, advanced) = if retry {
                        (Trigger::Retry, engine.l4_service().resume_from_retry(&task).await)
                    } else {
                        (Trigger::Schedule, engine.l4_service().advance_schedule(&task).await)
                    };
                    if let Err(e) = advanced {
                        tracing::warn!(task = %task.id, "could not advance schedule: {e}");
                        continue;
                    }
                    tracing::info!(
                        task = %task.id,
                        title = %task.title,
                        trigger = trigger.as_str(),
                        "scheduled task is due"
                    );
                    let engine = engine.clone();
                    let id = task.id.clone();
                    tokio::spawn(async move {
                        engine.l4_service().start_run_due(&id, trigger, due).await;
                    });
                }
            }
            Err(e) => tracing::warn!("could not look for due tasks: {e}"),
        }

        // -- dependency-released tasks ----------------------------------
        // Decomposition roots are started by intake itself. Every later
        // part waits as an ordinary Pending task until all of its declared
        // predecessors are Done; the status transition at dispatch keeps
        // the next tick from claiming it a second time.
        match engine.l4_service().dependency_ready_tasks().await {
            Ok(tasks) => {
                for task in tasks {
                    let engine = engine.clone();
                    tokio::spawn(async move {
                        engine.l4_service().start_run_due(&task.id, Trigger::Dependency, crate::engine::Due::now()).await;
                    });
                }
            }
            Err(error) => tracing::warn!("could not look for dependency-ready tasks: {error}"),
        }

        // -- tasks held on a harness that did not start (#131) ---------------
        // Rate-limited and backgrounded inside; this only ever starts it.
        engine.recheck_harnesses();

        // -- tasks held on max_sessions (#179) --------------------------------
        // Queued onto the same capacity-release channel a run ending uses,
        // not run inline: one slow dispatch here would otherwise delay every
        // due task this tick still has to fire, the timeout checks below,
        // and supervise_agents, exactly what tokio::spawn-ing each due
        // dispatch above already avoids. The backstop for a restart, a
        // raised limit, or a wakeup the channel dropped; every ordinary
        // release reaches its waiting task immediately through that channel
        // on its own.
        engine.l4_service().enqueue_capacity_sweep();
        engine.l4_service().sweep_workspaces().await;

        // -- standing agents ---------------------------------------------
        // Their own rule: only ever checked for whether the session is still
        // there. A permanent agent that has said nothing all day is working
        // exactly as intended, and must never be caught by the run timeouts
        // below.
        factory_agents::dispatch::Supervision::supervise(crate::commands::l3(&engine).port()).await;
        // What L3 just observed about the standing agents' sessions, into the liveness record.
        engine.l4_service().sample_standing_agents().await;
        // What the runtime says the working agents are doing. Nothing else
        // keeps this: herdr answers "now" and forgets.
        engine.l4_service().record_run_liveness().await;

        // -- runs that stopped talking -----------------------------------
        let active = match engine.l4_service().active_runs().await {
            Ok(runs) => runs,
            Err(e) => {
                tracing::warn!("could not list active runs: {e}");
                continue;
            }
        };

        let still_active: HashSet<String> = active.iter().map(|run| run.id.clone()).collect();
        gone_streaks.retain(|id, _| still_active.contains(id));
        for run in active {
            let now = Utc::now();
            if engine
                .l4_service()
                .fail_if_overdue(&run, now, defaults)
                .await
            {
                continue;
            }
            engine.l4_service().warn_if_nearly_overdue(&run, now, defaults).await;

            // A session that is gone will never report. Give it a grace period
            // so a pane that is still coming up is not mistaken for a corpse.
            // Applies to a `Blocked` run too -- a block is honest only as long
            // as the session it names is actually still there.
            let age = (now - run.started_at).num_seconds();
            // A verifying run's agent is finished; its session going away
            // (a `shell` pane that exits) says nothing about the gates the
            // daemon is running for it.
            let reads_gone = run.status != RunStatus::Verifying
                && age > 30
                && engine.session_status(&run).await == RuntimeStatus::Gone;
            if confirmed_gone(&mut gone_streaks, &run.id, reads_gone) {
                engine
                    .l4_service()
                    .fail_run(
                        &run.id,
                        FailKind::SessionGone,
                        "the agent's session is gone and it never reported back",
                    )
                    .await;
            }
        }
    }
}

impl L4Service<'_> {
    /// Fail `run` if it has run out of patience at `now`, and say whether it
    /// did. A task may set its own patience; read it per run rather than once
    /// before the loop, or an override would only take effect after the
    /// daemon was restarted.
    ///
    /// `run` is the row as the tick listed it, which on a busy host may be
    /// minutes old, so the verdict is on the row as it is now. Somebody at
    /// work on the run puts it off to the next tick: a report being written
    /// down, a session being started, an end being recorded.
    pub(crate) async fn fail_if_overdue(
        &self,
        run: &Run,
        now: DateTime<Utc>,
        defaults: Patience,
    ) -> bool {
        let reports = self.report_lock(&run.task_id);
        let Ok(_no_report) = reports.try_write() else { return false };
        // `fail_run` would wait for this one, and the whole tick with it.
        if self.run_lifecycle_lock(&run.id).try_lock().is_err() {
            return false;
        }
        let Ok(run) = self.require_run(&run.id).await else { return false };
        if run.status.is_terminal() {
            return false;
        }
        let task = self.state.store.get(&run.task_id).await.ok().flatten();
        let patience = Patience {
            ack: self.ack_timeout_for(task.as_ref(), &run, defaults.ack),
            timeout: timeout_for(task.as_ref(), defaults) as u64,
            blocked: task.as_ref().and_then(|t| t.blocked_timeout_seconds).unwrap_or(defaults.blocked),
        };
        let handover = match run.status {
            RunStatus::Dispatching => match self.state.store.run_entries(&run.id, 1000).await {
                Ok(journal) => handover_of(&run, &journal, self.wiring.booted_at()),
                Err(e) => {
                    tracing::warn!(run = %run.id, "could not read whether the agent has its task: {e}");
                    return false;
                }
            },
            // It has spoken, so it has the task; nothing below asks when.
            _ => Handover::At(run.started_at),
        };

        let Some((kind, why)) =
            overdue(run.status, working_since(&run), handover, run.blocked_since, now, patience)
        else {
            return false;
        };
        // A run nobody acknowledged may be a harness that stopped
        // starting since it was last probed: the next dispatch to
        // it probes again rather than trusting the cache (#131).
        if kind == FailKind::AckTimeout {
            self.doubt_harness_of(task.as_ref());
        }
        self.fail_run(&run.id, kind, &why).await;
        true
    }

    /// Type one warning into `run`'s session once most of its timeout is
    /// used, so the agent can push and report before `fail_if_overdue` ends
    /// the run. A session that cannot take it now -- it sits on a prompt, or
    /// the runtime did not answer -- is tried again on the next tick. An
    /// error is not retried: the text may have arrived, and a tick is five
    /// seconds.
    pub(crate) async fn warn_if_nearly_overdue(&self, run: &Run, now: DateTime<Utc>, defaults: Patience) {
        let task = self.state.store.get(&run.task_id).await.ok().flatten();
        let timeout_secs = timeout_for(task.as_ref(), defaults);
        if left_to_warn_of(run, now, timeout_secs).is_none() {
            return;
        }
        // The tick's list may be old by now: never type at a run that has
        // since reported, or started waiting for a person.
        let Ok(run) = self.require_run(&run.id).await else { return };
        let (Some(left), Some(session)) = (left_to_warn_of(&run, now, timeout_secs), &run.session) else {
            return;
        };
        let text = factory_agents::adapter::timeout_warning(timeout_secs, left);
        let said = match self.wiring.l3().port().message(session, &text).await {
            Ok(false) => return,
            Ok(true) => format!("{left}s left of the run's {timeout_secs}s timeout; told the agent to save its work and report"),
            Err(e) => format!("{left}s left of the run's {timeout_secs}s timeout, and the agent could not be warned: {e}"),
        };
        self.patch_run(&run, RunPatch { timeout_warned_at: Some(now), ..Default::default() }).await;
        self.entry(&run.task_id, TaskEntry::new("daemon", "timeout_warning", said).in_run(&run.id)).await;
    }

    /// How long `run` may stay `Dispatching` after its agent was given the
    /// task before it is failed as an `ack_timeout`: its task's own
    /// `ack_timeout_seconds`, which names this one piece of work and so is
    /// the most specific; else the one its agent's declaration sets
    /// (`#385`), for an agent whose first turn is slow on every task (a local
    /// model's long prefill); else the daemon's.
    ///
    /// The agent is the one the run actually dispatched to, `run.agent`, not
    /// whatever the task names now, and it is looked up in the live config,
    /// so an edited declaration counts from the next tick. One that no longer
    /// resolves -- removed since, or a bare adapter name that declares
    /// nothing -- has no patience of its own, and the daemon's applies.
    pub(crate) fn ack_timeout_for(&self, task: Option<&Task>, run: &Run, default: u64) -> u64 {
        let Some(task) = task else { return default };
        task.ack_timeout_seconds
            .or_else(|| {
                self.wiring
                    .resolve_agent(&task.scope, &run.agent)
                    .ok()
                    .and_then(|(_, _, declared)| declared)
                    .and_then(|declared| declared.ack_timeout_seconds)
            })
            .unwrap_or(default)
    }
}

/// The run's own cap on working time: its task's, else the daemon's.
fn timeout_for(task: Option<&Task>, defaults: Patience) -> i64 {
    task.and_then(|t| t.timeout_seconds).unwrap_or(defaults.timeout) as i64
}

/// Where the run's timeout counts from: its start, moved on by every block
/// that has ended. Time spent waiting on a person is the blocked timeout's,
/// never the run's.
fn working_since(run: &Run) -> DateTime<Utc> {
    run.started_at + chrono::Duration::seconds(run.blocked_secs as i64)
}

/// Whether and when `run`'s agent was given its task, from the run's own
/// journal: `dispatched` is the last thing a dispatch writes.
fn handover_of(run: &Run, journal: &[TaskEntry], booted_at: DateTime<Utc>) -> Handover {
    match journal.iter().rev().find(|e| e.source == "daemon" && e.kind == "dispatched") {
        Some(entry) => Handover::At(entry.at),
        None if working_since(run) < booted_at => Handover::Abandoned,
        None => Handover::Pending,
    }
}

/// The seconds `run` has left, once it has used 80% of `timeout_secs` and
/// has not been warned. On the same clock as `overdue`, and only for a run
/// that clock is running for: `Blocked` suspends it, `Verifying` is past it,
/// and `Dispatching` answers to the ack timeout.
fn left_to_warn_of(run: &Run, now: DateTime<Utc>, timeout_secs: i64) -> Option<i64> {
    if run.status != RunStatus::Running || run.timeout_warned_at.is_some() {
        return None;
    }
    let left = timeout_secs - (now - working_since(run)).num_seconds();
    (left >= 0 && left <= timeout_secs / 5).then_some(left)
}

/// How many ticks in a row a session must read `Gone` before its run is
/// failed for it. Failing a run closes its session, so one wrong reading is
/// not recoverable: a blocked run once lost the live session waiting on its
/// answer to a single probe that failed while the daemon was out of file
/// descriptors. Three readings is ten to fifteen seconds at the default tick.
const GONE_READINGS: u32 = 3;

/// Count one tick's reading of `run`'s session; whether it has now read
/// `Gone` `GONE_READINGS` times in a row. Any other reading starts over.
fn confirmed_gone(streaks: &mut HashMap<String, u32>, run: &str, reads_gone: bool) -> bool {
    if !reads_gone {
        streaks.remove(run);
        return false;
    }
    let streak = streaks.entry(run.to_string()).or_default();
    *streak += 1;
    *streak >= GONE_READINGS
}

/// Whether an active run has run out of patience, and why -- judged only by
/// its own status and timestamps, so this is testable without a store, a
/// runtime, or an `Engine`. The kind comes back with the prose, decided in
/// the same branch that wrote it, so the two cannot disagree. `None` means
/// "leave it running"; the caller still
/// has its own, separate `Gone`-session check to make afterwards.
///
/// A `Dispatching` run waits twice, and each wait has its own clock. Until
/// the handover it is the daemon's to set up, and answers to `SETUP_LIMIT`;
/// the agent cannot be late for a task it does not have. From the handover
/// on it answers to `patience.ack`, which exists to catch an agent that
/// never said a word.
///
/// A `Blocked` run is measured against `patience.blocked` from
/// `blocked_since`, never against `patience.ack` or `patience.timeout`, the
/// cap on how long the whole run may take, however often it reports in the
/// meantime. A run sitting on a hook-reported block is not silent, so the
/// ack timeout never applies to it; the run timeout is suspended for exactly
/// as long as it stays blocked, and picks back up the moment it unblocks,
/// where it left off: the caller passes the run's start moved on by every
/// block that has ended (`Run::blocked_secs`) as `started_at`.
fn overdue(
    status: RunStatus,
    started_at: DateTime<Utc>,
    handover: Handover,
    blocked_since: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    patience: Patience,
) -> Option<(FailKind, String)> {
    let Patience { ack: ack_secs, timeout: timeout_secs, blocked: blocked_secs } = patience;
    let past = |since: DateTime<Utc>, secs: u64| (now - since).num_seconds() > secs as i64;
    // `#118`: the agent has said done and the daemon is running its
    // required gates, each bounded by its own timeout. Neither the ack nor
    // the run's total-duration cap is about this stretch -- the work is
    // finished -- so neither may fail it mid-verification.
    if status == RunStatus::Verifying {
        return None;
    }
    if status == RunStatus::Blocked {
        // `blocked_since` should always be set by whatever put the run into
        // `Blocked`, but a run that somehow lacks it is still a run someone
        // is waiting on, not a run to lose track of -- fall back to when it
        // started rather than never expiring it at all.
        let since = blocked_since.unwrap_or(started_at);
        if past(since, blocked_secs) {
            return Some((FailKind::BlockedTimeout, format!(
                "blocked and waiting for a human for {blocked_secs}s and nobody answered. \
                 Its session is still open -- it is sitting on a question."
            )));
        }
        return None;
    }

    if status == RunStatus::Dispatching {
        match handover {
            // The agent was given the task and has not said a word about it.
            // Something is in front of it.
            Handover::At(given) if past(given, ack_secs) => {
                return Some((FailKind::AckTimeout, format!(
                    "the agent never acknowledged the task within {ack_secs}s of being given it. \
                     Its session is usually still there -- look at it: an agent \
                     waiting on a trust prompt or a login looks exactly like this."
                )));
            }
            Handover::At(_) => {}
            // Never less than the ack timeout: whoever raised that above the
            // limit had a slow setup in mind, too. And the run's own cap
            // still holds, only not with its words about an agent at work.
            Handover::Pending => {
                let setup_secs = ack_secs.max(SETUP_LIMIT.as_secs()).min(timeout_secs);
                return past(started_at, setup_secs).then(|| (FailKind::DispatchFailed, format!(
                    "the run was still being set up after {setup_secs}s and the task never reached \
                     the agent: its worktree, its sandbox or the start of its session hangs. \
                     Nothing has worked on the task, so it can be started again."
                )));
            }
            // Only as long as the ack timeout: a handover cut off just
            // before it was written down still gets to report.
            Handover::Abandoned => {
                return past(started_at, ack_secs.min(timeout_secs)).then(|| (FailKind::DispatchFailed,
                    "the daemon restarted while it was setting this run up, and nothing goes on \
                     with it. Start the task again.".into()
                ));
            }
        }
    }

    // `started_at` here is the caller's working clock: the run's own
    // `started_at` moved on by `Run::blocked_secs`, every block that has
    // ended. The stored `started_at` is never nudged -- occupancy's rule is
    // that a blocked run still honestly occupies its bay, and its chart
    // reads it -- but the run timeout caps work, and a run answered after a
    // long wait used to fail here on the first tick after it unblocked, for
    // having waited.
    if past(started_at, timeout_secs) {
        // Name the condition this actually is -- a total-duration cap, not a
        // silence watchdog -- so whoever reads the run's error goes looking
        // at the right clock instead of the time since its last report.
        return Some((FailKind::RunTimeout, format!(
            "ran for longer than {timeout_secs}s without finishing; giving up. The agent may \
             still be working -- look at its session before starting it again."
        )));
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_700_000_000 + secs, 0).unwrap()
    }

    /// `overdue` on a run that was handed over the moment it started.
    fn judge(
        status: RunStatus,
        started_at: DateTime<Utc>,
        blocked_since: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        ack: u64,
        timeout: u64,
        blocked: u64,
    ) -> Option<(FailKind, String)> {
        overdue(status, started_at, Handover::At(started_at), blocked_since, now, Patience { ack, timeout, blocked })
    }

    /// `overdue` on a run started at 0 that its agent has not answered yet.
    fn silent(handover: Handover, secs: i64, ack: u64, timeout: u64) -> Option<(FailKind, String)> {
        overdue(RunStatus::Dispatching, at(0), handover, None, at(secs), Patience { ack, timeout, blocked: 86_400 })
    }

    #[test]
    fn the_ack_timeout_counts_from_the_handover_not_from_the_start() {
        // Five and a half minutes of worktree and session start, as on a
        // busy host, against an ack timeout of three.
        let given = Handover::At(at(330));
        assert_eq!(silent(given, 330 + 180, 180, 3600), None);
        let (kind, why) = silent(given, 330 + 181, 180, 3600).unwrap();
        assert_eq!(kind, FailKind::AckTimeout);
        assert!(why.contains("within 180s of being given it"), "{why}");
        // The run's own cap still counts from its start.
        assert_eq!(silent(given, 401, 180, 400).unwrap().0, FailKind::RunTimeout);
    }

    #[test]
    fn a_setup_that_hangs_ends_at_its_own_limit_and_does_not_blame_the_agent() {
        let limit = SETUP_LIMIT.as_secs();
        let ends_after = |ack, timeout, secs: u64| {
            assert_eq!(silent(Handover::Pending, secs as i64, ack, timeout), None, "{secs}s is still patience");
            let (kind, why) = silent(Handover::Pending, secs as i64 + 1, ack, timeout).unwrap();
            assert_eq!(kind, FailKind::DispatchFailed);
            assert!(why.contains(&format!("still being set up after {secs}s")), "{why}");
            assert!(!why.contains("acknowledged") && !why.contains("may still be working"), "{why}");
        };
        ends_after(180, 3600, limit);
        ends_after(limit + 600, 7200, limit + 600); // a raised ack timeout never shortens the setup
        ends_after(180, 600, 600); // and the run's own cap still holds
    }

    #[test]
    fn a_setup_the_daemon_did_not_survive_ends_as_soon_as_an_ack_timeout() {
        assert_eq!(silent(Handover::Abandoned, 180, 180, 3600), None);
        let (kind, why) = silent(Handover::Abandoned, 181, 180, 3600).unwrap();
        assert_eq!(kind, FailKind::DispatchFailed);
        assert!(why.contains("the daemon restarted"), "{why}");
    }

    #[test]
    fn the_handover_is_the_daemons_own_dispatched_line() {
        let line = |source: &str, kind: &str, secs| TaskEntry { at: at(secs), ..TaskEntry::new(source, kind, "") };
        let run = run_in("dispatching", 0);
        let setting_up = [line("daemon", "started", 0), line("agent", "dispatched", 5)];
        assert_eq!(handover_of(&run, &setting_up, at(-60)), Handover::Pending);
        assert_eq!(handover_of(&run, &setting_up, at(60)), Handover::Abandoned, "started before this daemon did");
        let given = [line("daemon", "started", 0), line("daemon", "dispatched", 330), line("agent", "note", 340)];
        for booted_at in [at(-60), at(400)] {
            assert_eq!(handover_of(&run, &given, booted_at), Handover::At(at(330)));
        }
        // Held for an approval for ten minutes, then set up by this daemon.
        assert_eq!(handover_of(&run_in("dispatching", 600), &setting_up, at(300)), Handover::Pending);
    }

    #[test]
    fn a_run_answered_after_a_long_block_is_not_failed_for_having_waited() {
        // Started at 0 with a 1 h cap, blocked for 10 h, answered at 10 h
        // 10 min: 10 minutes of work, so the run timeout is far off.
        let blocked_secs = 10 * 3600;
        let working_since = at(0) + chrono::Duration::seconds(blocked_secs);
        assert_eq!(judge(RunStatus::Running, working_since, None, at(blocked_secs + 600), 100, 3600, 86_400), None);
        // And it still has a cap: an hour of work after the block fails it.
        let (kind, _) = judge(RunStatus::Running, working_since, None, at(blocked_secs + 3601), 100, 3600, 86_400).unwrap();
        assert_eq!(kind, FailKind::RunTimeout);
    }

    /// A run started at 0 that has spent `blocked` seconds waiting on a person.
    fn run_in(status: &str, blocked: u64) -> Run {
        serde_json::from_value(serde_json::json!({
            "id": "r1", "task_id": "t1", "attempt": 1, "status": status, "trigger": "manual",
            "agent": "builder", "runtime": "herdr", "started_at": at(0), "blocked_secs": blocked,
        }))
        .unwrap()
    }

    #[test]
    fn a_run_is_warned_from_80_percent_of_its_timeout_until_it_is_overdue() {
        let run = run_in("running", 0);
        assert_eq!(left_to_warn_of(&run, at(2879), 3600), None);
        assert_eq!(left_to_warn_of(&run, at(2880), 3600), Some(720));
        assert_eq!(left_to_warn_of(&run, at(3600), 3600), Some(0));
        assert_eq!(left_to_warn_of(&run, at(3601), 3600), None, "overdue by then");
        let warned = Run { timeout_warned_at: Some(at(2880)), ..run };
        assert_eq!(left_to_warn_of(&warned, at(2885), 3600), None, "once");
    }

    #[test]
    fn the_warning_leaves_out_blocked_time_exactly_as_the_timeout_does() {
        // Ten hours blocked, then back at work: both count from the tenth hour.
        let waited = 10 * 3600;
        let run = run_in("running", waited as u64);
        assert_eq!(left_to_warn_of(&run, at(waited + 2879), 3600), None);
        assert_eq!(left_to_warn_of(&run, at(waited + 2880), 3600), Some(720));
        let judged = |secs| judge(run.status, working_since(&run), None, at(waited + secs), 100, 3600, 86_400);
        assert_eq!(judged(3600), None);
        assert!(judged(3601).is_some());
    }

    #[test]
    fn only_a_running_run_is_warned() {
        for status in ["dispatching", "blocked", "verifying", "done", "failed"] {
            assert_eq!(left_to_warn_of(&run_in(status, 0), at(3000), 3600), None, "{status}");
        }
    }

    #[test]
    fn a_session_is_gone_only_after_three_readings_in_a_row() {
        let mut streaks = HashMap::new();
        // Two bad readings, a good one, two more bad: never three in a row.
        for reads_gone in [true, true, false, true, true] {
            assert!(!confirmed_gone(&mut streaks, "r1", reads_gone));
        }
        assert!(confirmed_gone(&mut streaks, "r1", true), "the third in a row confirms it");
        // Each run counts its own.
        assert!(!confirmed_gone(&mut streaks, "r2", true));
    }

    #[test]
    fn a_verifying_run_is_never_overdue_however_long_its_gates_take() {
        assert_eq!(judge(RunStatus::Verifying, at(0), None, at(1_000_000), 100, 3600, 10_000), None);
    }

    #[test]
    fn a_reported_blocks_timeout_is_measured_from_blocked_since_not_started_at() {
        // Started long ago, but only blocked recently -- well inside the
        // blocked timeout, even though `now - started_at` alone would not be.
        let started = at(0);
        let blocked_since = at(500);
        let now = at(500 + 600);
        assert_eq!(
            judge(RunStatus::Blocked, started, Some(blocked_since), now, 100, 100, 1000),
            None,
            "600s blocked is under a 1000s blocked timeout, however old the run itself is"
        );

        let now_past = at(500 + 1001);
        assert_eq!(
            judge(RunStatus::Blocked, started, Some(blocked_since), now_past, 100, 100, 1000).map(|(k, _)| k),
            Some(FailKind::BlockedTimeout),
            "1001s blocked exceeds a 1000s blocked timeout"
        );
    }

    #[test]
    fn a_blocked_run_is_exempt_from_the_ordinary_ack_and_task_timeouts() {
        // Ack and task timeouts are tiny; the blocked timeout is generous.
        // A `Blocked` run must answer to none of the first two.
        let started = at(0);
        let blocked_since = at(0);
        let now = at(50_000);
        assert_eq!(
            judge(RunStatus::Blocked, started, Some(blocked_since), now, 1, 1, 100_000),
            None,
        );
    }

    #[test]
    fn a_run_still_dispatching_past_its_ack_timeout_fails_with_that_reason() {
        let (kind, why) = judge(RunStatus::Dispatching, at(0), None, at(200), 100, 10_000, 10_000).unwrap();
        assert!(why.contains("never acknowledged"), "{why}");
        assert_eq!(kind, FailKind::AckTimeout);
    }

    #[test]
    fn a_running_run_past_its_task_timeout_fails_with_that_reason() {
        let (kind, why) = judge(RunStatus::Running, at(0), None, at(4000), 100, 3600, 10_000).unwrap();
        assert!(why.contains("ran for longer than 3600s"), "{why}");
        assert_eq!(kind, FailKind::RunTimeout);
    }

    #[test]
    fn the_task_timeout_message_names_a_duration_cap_not_a_silence_watchdog() {
        // Regression for the mismatch in issue #63: `age` is `now -
        // started_at`, so a run that reported constantly right up until the
        // tick that catches it is still killed here -- the message must not
        // claim it went quiet, only that it ran too long.
        let (_, why) = judge(RunStatus::Running, at(0), None, at(5726), 100, 5400, 10_000).unwrap();
        assert!(!why.contains("no report"), "{why}");
        assert!(why.contains("ran for longer than 5400s without finishing"), "{why}");
    }

    #[test]
    fn a_run_within_every_timeout_is_left_alone() {
        assert_eq!(judge(RunStatus::Running, at(0), None, at(10), 100, 3600, 10_000), None);
    }
}
