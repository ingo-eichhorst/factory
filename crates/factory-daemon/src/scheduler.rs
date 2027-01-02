//! Two loops on the same tick, each in a task of its own: one fires what is
//! due, and the watchdog sweeps, supervises, and notices which runs have gone
//! quiet.
//!
//! Apart, because every step of the watchdog waits for somebody else's answer
//! -- a runtime, `git`, a harness -- and on a busy host that answer can take
//! minutes, or never come. Firing waits for the store and nothing else, so a
//! slot is not missed for it. What the two share is the store and two locks,
//! `schedule_lock` and `admission_lock`: hold neither across a runtime or an
//! unbounded `git`, or the loops are one again.

use chrono::{DateTime, Utc};
use factory_agents::dispatch::Assignments;
use factory_core::adapter::runtime::RuntimeStatus;
use factory_core::run::{FailKind, Run, RunPatch, RunStatus, Trigger};
use factory_core::task::{Task, TaskEntry};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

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

pub async fn run(engine: Arc<Engine>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let factory = engine.factory_snapshot();
    let tick = Duration::from_secs(factory.config.daemon.tick_seconds.max(1));
    let defaults = Patience {
        ack: factory.config.daemon.ack_timeout_seconds,
        timeout: factory.config.daemon.task_timeout_seconds,
        blocked: factory.config.daemon.blocked_timeout_seconds,
    };
    // Ends with this future: aborting the one aborts the other.
    let mut watchdog = tokio::task::JoinSet::new();
    watchdog.spawn({
        let (engine, shutdown) = (engine.clone(), shutdown.clone());
        async move { watch(&engine, shutdown, tick, defaults).await }
    });

    let mut ticker = ticker(tick);
    while next_tick(&mut ticker, &mut shutdown).await {
        // -- due tasks ---------------------------------------------------
        let pass = Pass::begin("firing what is due", "due tasks", SLOW_PASS);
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
        pass.step("dependency-released tasks");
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
        // due task of the ticks after this one, exactly what tokio::spawn-ing
        // each due dispatch above already avoids. The backstop for a restart, a
        // raised limit, or a wakeup the channel dropped; every ordinary
        // release reaches its waiting task immediately through that channel
        // on its own.
        engine.l4_service().enqueue_capacity_sweep();
    }
    watchdog.join_next().await;
}

/// The watchdog: one pass per tick, one after the other, so a pass never
/// overlaps with itself however long it takes.
async fn watch(
    engine: &Engine,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    tick: Duration,
    defaults: Patience,
) {
    // How many ticks in a row each active run's session has read `Gone`.
    let mut gone_streaks: HashMap<String, u32> = HashMap::new();

    let mut ticker = ticker(tick);
    while next_tick(&mut ticker, &mut shutdown).await {
        let pass = Pass::begin("the watchdog", "workspaces of closed tasks", SLOW_PASS);
        engine.l4_service().sweep_workspaces().await;

        // -- standing agents ---------------------------------------------
        // Their own rule: only ever checked for whether the session is still
        // there. A permanent agent that has said nothing all day is working
        // exactly as intended, and must never be caught by the run timeouts
        // below.
        pass.step("standing agents");
        factory_agents::dispatch::Supervision::supervise(crate::commands::l3(engine).port()).await;
        // What L3 just observed about the standing agents' sessions, into the liveness record.
        pass.step("the record of the standing agents");
        engine.l4_service().sample_standing_agents().await;
        // What the runtime says the working agents are doing. Nothing else
        // keeps this: herdr answers "now" and forgets.
        pass.step("what the runs are doing");
        engine.l4_service().record_run_liveness().await;

        // -- runs that stopped talking -----------------------------------
        pass.step("runs out of time");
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
            pass.step("runs out of time");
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
            pass.step("runs whose session is gone");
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

fn ticker(tick: Duration) -> tokio::time::Interval {
    let mut ticker = tokio::time::interval(tick);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker
}

/// Wait for the next tick; `false` once the daemon is stopping.
async fn next_tick(ticker: &mut tokio::time::Interval, shutdown: &mut tokio::sync::watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = ticker.tick() => true,
        changed = shutdown.changed() => changed.is_ok() && !*shutdown.borrow(),
    }
}

/// How long a pass of either loop may take before the log says so.
pub(crate) const SLOW_PASS: Duration = Duration::from_secs(60);

/// One pass of a loop, and where its time goes. One that takes longer than
/// `limit` is logged when it is over, with its slowest step -- and already
/// when the limit runs out, with the step it is in: a step that never comes
/// back never ends its pass.
pub(crate) struct Pass {
    of: &'static str,
    limit: Duration,
    pub(crate) began: Instant,
    pub(crate) steps: Arc<Mutex<Steps>>,
    alarm: tokio::task::JoinHandle<()>,
}

pub(crate) struct Steps {
    now: &'static str,
    pub(crate) since: Instant,
    /// What the steps before it took, by name: one that is taken once per run
    /// counts as one.
    took: Vec<(&'static str, Duration)>,
}

impl Steps {
    fn enter(&mut self, next: &'static str) {
        let took = self.since.elapsed();
        match self.took.iter_mut().find(|(step, _)| *step == self.now) {
            Some((_, total)) => *total += took,
            None => self.took.push((self.now, took)),
        }
        (self.now, self.since) = (next, Instant::now());
    }
}

pub(crate) fn held(steps: &Mutex<Steps>) -> MutexGuard<'_, Steps> {
    steps.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Pass {
    pub(crate) fn begin(of: &'static str, first: &'static str, limit: Duration) -> Self {
        let began = Instant::now();
        let steps = Arc::new(Mutex::new(Steps { now: first, since: began, took: Vec::new() }));
        let alarm = tokio::spawn({
            let steps = steps.clone();
            async move {
                tokio::time::sleep(limit).await;
                let (step, since) = { let steps = held(&steps); (steps.now, steps.since) };
                tracing::warn!(
                    step,
                    step_secs = since.elapsed().as_secs(),
                    "scheduler: a pass of {of} is still going after {}s",
                    began.elapsed().as_secs()
                );
            }
        });
        Self { of, limit, began, steps, alarm }
    }

    pub(crate) fn step(&self, next: &'static str) {
        held(&self.steps).enter(next);
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        self.alarm.abort();
        let took = self.began.elapsed();
        if took <= self.limit {
            return;
        }
        let mut steps = held(&self.steps);
        steps.enter("");
        if let Some((step, longest)) = steps.took.iter().max_by_key(|(_, took)| *took) {
            tracing::warn!(
                slowest_step = step,
                step_secs = longest.as_secs(),
                "scheduler: a pass of {} took {}s",
                self.of,
                took.as_secs()
            );
        }
    }
}

impl L4Service<'_> {
    /// Fail `run` if it has run out of patience at `now`, and say whether it
    /// did. A task may set its own patience; read it per run rather than once
    /// before the loop, or an override would only take effect after the
    /// daemon was restarted.
    pub(crate) async fn fail_if_overdue(
        &self,
        run: &Run,
        now: DateTime<Utc>,
        defaults: Patience,
    ) -> bool {
        let task = self.state.store.get(&run.task_id).await.ok().flatten();
        let ack_secs = self.ack_timeout_for(task.as_ref(), run, defaults.ack) as i64;
        let timeout_secs = timeout_for(task.as_ref(), defaults);
        let blocked_secs = task
            .as_ref()
            .and_then(|t| t.blocked_timeout_seconds)
            .unwrap_or(defaults.blocked) as i64;

        let Some((kind, why)) = overdue(
            run.status,
            working_since(run),
            run.blocked_since,
            now,
            ack_secs,
            timeout_secs,
            blocked_secs,
        ) else {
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

    /// How long `run` may stay `Dispatching` before it is failed as an
    /// `ack_timeout`: its task's own `ack_timeout_seconds`, which names this
    /// one piece of work and so is the most specific; else the one its
    /// agent's declaration sets (`#385`), for an agent whose first turn is
    /// slow on every task (a local model's long prefill); else the daemon's.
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
/// A `Blocked` run is measured against `blocked_secs` from `blocked_since`,
/// never against `ack_secs` or `timeout_secs` from `started_at` -- `ack_secs`
/// exists to catch a run that never said a word, and `timeout_secs` caps how
/// long the whole run may take, however often it reports in the meantime.
/// A run sitting on a hook-reported block is not silent, so `ack_secs` never
/// applies to it; `timeout_secs` is suspended for exactly as long as it
/// stays blocked, in favour of `blocked_secs`, and picks back up the moment
/// it unblocks, where it left off: the caller passes the run's start moved on
/// by every block that has ended (`Run::blocked_secs`) as `started_at`.
fn overdue(
    status: RunStatus,
    started_at: DateTime<Utc>,
    blocked_since: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    ack_secs: i64,
    timeout_secs: i64,
    blocked_secs: i64,
) -> Option<(FailKind, String)> {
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
        let blocked_age = (now - since).num_seconds();
        if blocked_age > blocked_secs {
            return Some((FailKind::BlockedTimeout, format!(
                "blocked and waiting for a human for {blocked_secs}s and nobody answered. \
                 Its session is still open -- it is sitting on a question."
            )));
        }
        return None;
    }

    let age = (now - started_at).num_seconds();

    // Still `dispatching` means the agent was given the task and has not
    // said a word about it. Something is in front of it.
    if status == RunStatus::Dispatching && age > ack_secs {
        return Some((FailKind::AckTimeout, format!(
            "the agent never acknowledged the task within {ack_secs}s. \
             Its session is usually still there -- look at it: an agent \
             waiting on a trust prompt or a login looks exactly like this."
        )));
    }

    // `started_at` here is the caller's working clock: the run's own
    // `started_at` moved on by `Run::blocked_secs`, every block that has
    // ended. The stored `started_at` is never nudged -- occupancy's rule is
    // that a blocked run still honestly occupies its bay, and its chart
    // reads it -- but the run timeout caps work, and a run answered after a
    // long wait used to fail here on the first tick after it unblocked, for
    // having waited.
    if age > timeout_secs {
        // Name the condition this actually is -- a total-duration cap on
        // `age`, not a silence watchdog -- so whoever reads the run's error
        // goes looking at the right clock instead of the time since its
        // last report.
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

    #[test]
    fn a_run_answered_after_a_long_block_is_not_failed_for_having_waited() {
        // Started at 0 with a 1 h cap, blocked for 10 h, answered at 10 h
        // 10 min: 10 minutes of work, so the run timeout is far off.
        let blocked_secs = 10 * 3600;
        let working_since = at(0) + chrono::Duration::seconds(blocked_secs);
        assert_eq!(overdue(RunStatus::Running, working_since, None, at(blocked_secs + 600), 100, 3600, 86_400), None);
        // And it still has a cap: an hour of work after the block fails it.
        let (kind, _) = overdue(RunStatus::Running, working_since, None, at(blocked_secs + 3601), 100, 3600, 86_400).unwrap();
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
        let judged = |secs| overdue(run.status, working_since(&run), None, at(waited + secs), 100, 3600, 86_400);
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
        assert_eq!(overdue(RunStatus::Verifying, at(0), None, at(1_000_000), 100, 3600, 10_000), None);
    }

    #[test]
    fn a_reported_blocks_timeout_is_measured_from_blocked_since_not_started_at() {
        // Started long ago, but only blocked recently -- well inside the
        // blocked timeout, even though `now - started_at` alone would not be.
        let started = at(0);
        let blocked_since = at(500);
        let now = at(500 + 600);
        assert_eq!(
            overdue(RunStatus::Blocked, started, Some(blocked_since), now, 100, 100, 1000),
            None,
            "600s blocked is under a 1000s blocked timeout, however old the run itself is"
        );

        let now_past = at(500 + 1001);
        assert_eq!(
            overdue(RunStatus::Blocked, started, Some(blocked_since), now_past, 100, 100, 1000).map(|(k, _)| k),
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
            overdue(RunStatus::Blocked, started, Some(blocked_since), now, 1, 1, 100_000),
            None,
        );
    }

    #[test]
    fn a_run_still_dispatching_past_its_ack_timeout_fails_with_that_reason() {
        let (kind, why) = overdue(RunStatus::Dispatching, at(0), None, at(200), 100, 10_000, 10_000).unwrap();
        assert!(why.contains("never acknowledged"), "{why}");
        assert_eq!(kind, FailKind::AckTimeout);
    }

    #[test]
    fn a_running_run_past_its_task_timeout_fails_with_that_reason() {
        let (kind, why) = overdue(RunStatus::Running, at(0), None, at(4000), 100, 3600, 10_000).unwrap();
        assert!(why.contains("ran for longer than 3600s"), "{why}");
        assert_eq!(kind, FailKind::RunTimeout);
    }

    #[test]
    fn the_task_timeout_message_names_a_duration_cap_not_a_silence_watchdog() {
        // Regression for the mismatch in issue #63: `age` is `now -
        // started_at`, so a run that reported constantly right up until the
        // tick that catches it is still killed here -- the message must not
        // claim it went quiet, only that it ran too long.
        let (_, why) = overdue(RunStatus::Running, at(0), None, at(5726), 100, 5400, 10_000).unwrap();
        assert!(!why.contains("no report"), "{why}");
        assert!(why.contains("ran for longer than 5400s without finishing"), "{why}");
    }

    #[test]
    fn a_run_within_every_timeout_is_left_alone() {
        assert_eq!(overdue(RunStatus::Running, at(0), None, at(10), 100, 3600, 10_000), None);
    }
}
