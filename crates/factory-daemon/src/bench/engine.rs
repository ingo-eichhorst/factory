//! Starting, advancing, judging, cancelling, cleaning and recovering bench
//! runs. Follows `workflows/engine.rs`'s own shape throughout: one attempt is
//! one ordinary Factory task, `bench_edit` serializes a run's own
//! read-modify-write the way `workflow_edit` does, and recovery reconciles
//! persisted decisions rather than replaying anything.
//!
//! **Judging an attempt never trusts a live call site's own idea of what
//! happened.** `sync_bench_for_task` reads the settled `Task`/`Run` back off
//! the store and derives the verdict from that alone -- whether the agent
//! itself reported (a `TaskEntry` with `source: "agent"` proves it), what
//! `run.error` says, and whether the case has a gate. That is what makes it
//! safe to call from four different places (a report, a cancel, a dispatch
//! failure, and restart recovery) and safe to call twice: the moment an
//! attempt already carries a verdict, every call after the first is a no-op.

use crate::engine::Engine;
use crate::l5_service::L5Service;
use crate::l5_spawner::L5Spawner;
use crate::worktree;
use chrono::Utc;
use factory_core::bench::{
    derive_config, tail_4kib, BenchAttempt, BenchOrigin, BenchRun, BenchRunStatus, Verdict,
};
use factory_core::dataset::{Case, Dataset};
use factory_core::error::{FactoryError, Result};
use factory_core::event::Event;
use factory_core::run::{BlockSource, Run, RunStatus};
use factory_core::task::{NewTask, Task, TaskEntry, TaskStatus};
use std::path::Path;
use std::sync::Arc;

fn missing(kind: &str, id: &str) -> FactoryError {
    FactoryError::BadRequest(format!("no such {kind}: {id}"))
}

/// #388: a composed run's attempts ran -- and their worktrees live -- in the
/// runs it was composed from, so neither cancelling nor cleaning it means
/// anything but touching those runs' evidence behind their back. Cleaning a
/// source stays allowed; the composed run keeps its records either way.
fn refuse_composed(run: &BenchRun, what: &str) -> Result<()> {
    if run.is_composed() {
        return Err(FactoryError::BadRequest(format!(
            "bench run {} was composed from {}; there is nothing of its own to {what} -- its attempts' worktrees \
             belong to those runs",
            run.id,
            run.composed_from.join(", ")
        )));
    }
    Ok(())
}

/// #381: the run is blocked on its agent's own `task report --status
/// blocked`. For a bench attempt that is as finished as it gets -- a bench run
/// never answers -- so the judge takes it as it takes a terminal run. A block
/// a runtime hook reported, or a verification hold, is not the agent's word
/// and still waits.
pub(crate) fn reported_blocked(run: &Run) -> bool {
    run.status == RunStatus::Blocked && run.blocked_source == Some(BlockSource::Agent)
}

/// The backstop interval of the judge poller (D4). A poll reads, per in-flight attempt of an active bench run, the
/// task and its newest run -- a few store reads -- and is skipped altogether when no bench run is active. Two seconds
/// bounds the extra latency when a settle event is missed to about two seconds while costing nothing measurable; the
/// settle event keeps the normal case near immediate.
pub(crate) const BENCH_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

/// 10 minutes -- the reset timeout the issue names, and the gate's own
/// fallback when a case sets no `timeout_seconds`. The same number
/// `#118`'s required steps fall back to, from the same shared runner.
const DEFAULT_COMMAND_TIMEOUT_SECS: u64 = crate::verification::DEFAULT_GATE_TIMEOUT_SECS;

use crate::verification::run_shell_capture;

/// Resolve `rev` to the full 40-hex commit SHA it names in `scope_path`, or
/// `None` when it does not name one there -- an unknown revision, or `rev`
/// itself not even shaped like one. Checked here as well as at write time
/// (`Case::validate`'s `is_git_revish`): a hand-edited dataset file never
/// goes through `validate()` at all, and `--end-of-options` on top of that
/// keeps `git` from ever reading `rev` as a flag (a `base` of `--detach`
/// would otherwise be parsed as one) even if both checks were somehow
/// skipped. Recording the resolved SHA rather than `rev` itself is what
/// lets `worktree::create` hand `git` a value it can never mistake for
/// anything but a commit.
async fn resolve_commit(scope_path: &Path, rev: &str) -> Option<String> {
    if !factory_core::dataset::is_git_revish(rev) {
        return None;
    }
    let output = tokio::process::Command::new("git")
        .arg("-C")
        .arg(scope_path)
        .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
        .arg(format!("{rev}^{{commit}}"))
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(sha)
    }
}

/// The `Arc`-holding entry points of the bench engine (spawners, startup and the periodic sweep). Each hands the
/// service an `L5Spawner`; the bodies live in `L5Service` below.
impl Engine {
    pub(crate) async fn start_bench_run(
        self: &Arc<Self>,
        dataset_name: &str,
        agents: Vec<String>,
        attempts_per_case: u32,
        concurrency: u32,
        case_ids: Option<Vec<String>>,
    ) -> Result<BenchRun> {
        self.l5_service()
            .start_bench_run(dataset_name, agents, attempts_per_case, concurrency, case_ids, &self.l5_spawner())
            .await
    }

    pub(crate) async fn sweep_bench_runs(self: &Arc<Self>) {
        self.l5_service().sweep_bench_runs(&self.l5_spawner()).await
    }

    pub(crate) async fn recover_bench_runs(self: &Arc<Self>) {
        self.l5_service().recover_bench_runs(&self.l5_spawner()).await
    }

    // `place_run` asks for a case's pinned base and reset command: page forwarders, because an L4 file calling
    // `.l5_service()` would be a pull up the ladder (they go when the bench origin carries them at creation). L4 no
    // longer tells L5 that a task settled: the judge poller below reads run completion itself (D4).
    /// The judge worker: the one place a bench attempt's gate actually
    /// runs. Started once, at daemon startup (`main.rs`, right before
    /// `recover_bench_runs`), and processes one task id at a time for the
    /// life of the daemon -- sequential on purpose, so two enqueues of the
    /// same task id can never run its gate twice (the second sees the first
    /// attempt's verdict already set and is a fast no-op in
    /// `judge_bench_attempt`), at the cost of one slow gate delaying every
    /// other bench run's judgement behind it in the queue. A second call
    /// (there should never be one) is a no-op: the receiver is taken once,
    /// the first time, and `None` after.
    pub fn spawn_bench_judge(self: &Arc<Self>) {
        self.spawn_bench_judge_with(BENCH_POLL_INTERVAL);
    }

    /// `spawn_bench_judge` with an explicit backstop interval (the tests shorten it).
    ///
    /// Two tasks start together: the worker that judges one enqueued attempt at a time, and the poller that decides
    /// which attempts are ready (D4). The poller wakes on a settle event (`Event::RunUpdated` with a terminal run, or
    /// `Event::TaskUpdated` of a settled bench task) and, regardless of events, every `interval`. The bus is lossy by
    /// design, so the timer alone is enough; the event only brings the normal case back to where a direct
    /// notification from L4 used to put it.
    pub(crate) fn spawn_bench_judge_with(self: &Arc<Self>, interval: std::time::Duration) {
        let Some(mut rx) = self.l5.bench_judge_rx.lock().unwrap().take() else {
            return;
        };
        let engine = self.clone();
        tokio::spawn(async move {
            let spawner = engine.l5_spawner();
            while let Some(task_id) = rx.recv().await {
                engine.l5_service().judge_enqueued(&task_id, &spawner).await;
            }
        });
        let engine = self.clone();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            engine.l5_service().seed_pending_asks().await;
            let mut bus = engine.shared.bus.subscribe();
            let mut tick = tokio::time::interval(interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await; // the first tick is immediate: nothing to poll yet
            loop {
                tokio::select! {
                    _ = tick.tick() => {}
                    event = bus.recv() => match event {
                        Ok(event) if crate::bench::settle_hint(&event) => {}
                        Ok(_) => continue,
                        // Missed events are what the timer exists for: poll now rather than wait.
                        Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => return,
                    },
                }
                let l5 = engine.l5_service();
                l5.poll_bench_attempts().await;
                l5.poll_suggestion_asks().await;
            }
        });
    }
}

impl L5Service<'_> {
    // -- starting ------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start_bench_run(
        &self,
        dataset_name: &str,
        agents: Vec<String>,
        attempts_per_case: u32,
        concurrency: u32,
        case_ids: Option<Vec<String>>, spawner: &L5Spawner) -> Result<BenchRun> {
        crate::datasets::refuse_bad_name(dataset_name)?;
        if agents.is_empty() {
            return Err(FactoryError::BadRequest(
                "a bench run needs at least one --agent".into(),
            ));
        }
        let attempts_per_case = attempts_per_case.max(1);
        let concurrency = concurrency.max(1);

        let factory = self.wiring.snapshot();
        let dataset = Dataset::load(&factory.datasets_dir(), dataset_name)?
            .ok_or_else(|| FactoryError::BadRequest(format!("no such dataset: {dataset_name:?}")))?;

        let cases: Vec<Case> = match &case_ids {
            None => dataset.cases.clone(),
            Some(ids) => {
                let mut picked = Vec::with_capacity(ids.len());
                for id in ids {
                    let case = dataset
                        .cases
                        .iter()
                        .find(|c| &c.id == id)
                        .ok_or_else(|| {
                            FactoryError::BadRequest(format!(
                                "dataset {dataset_name:?} has no case {id:?}"
                            ))
                        })?;
                    picked.push(case.clone());
                }
                picked
            }
        };
        if cases.is_empty() {
            return Err(FactoryError::BadRequest(
                "this bench run would attempt no cases at all".into(),
            ));
        }

        // Resolved once, now, to the full commit SHA: every agent's attempt
        // at a case must start from the same commit, so a case without its
        // own `base` gets the scope's HEAD pinned here rather than re-read
        // at each attempt's own dispatch, and `git` downstream only ever
        // sees a SHA, never a case-supplied string. A scope that is not
        // configured at all is left out of both maps -- `resolve_agent`
        // refuses those attempts later, by name, with a message specific to
        // the missing scope. A scope that *is* reachable but whose `base`
        // (given, or the implied `HEAD`) does not resolve to a commit there
        // never dispatches at all: recorded in `unresolved` below, and every
        // attempt at that case is marked `skipped` instead of pending.
        let mut case_bases = std::collections::BTreeMap::new();
        let mut unresolved: std::collections::BTreeMap<String, String> = std::collections::BTreeMap::new();
        for case in &cases {
            let Ok(scope_path) = factory.scope_path(&case.scope) else {
                continue;
            };
            let wanted = case.base.as_deref().unwrap_or("HEAD");
            match resolve_commit(&scope_path, wanted).await {
                Some(sha) => {
                    case_bases.insert(case.id.clone(), sha);
                }
                None => {
                    unresolved.insert(
                        case.id.clone(),
                        format!(
                            "base {wanted:?} does not resolve to a commit in scope {:?}",
                            case.scope
                        ),
                    );
                }
            }
        }

        let now = Utc::now();
        let mut attempts = Vec::new();
        for case in &cases {
            for agent in &agents {
                for n in 1..=attempts_per_case {
                    let mut attempt = BenchAttempt::pending(
                        uuid::Uuid::new_v4().to_string(),
                        case.id.clone(),
                        agent.clone(),
                        n,
                    );
                    if let Some(reason) = unresolved.get(&case.id) {
                        attempt.verdict = Some(Verdict::Skipped);
                        attempt.reason = Some(reason.clone());
                        attempt.started_at = Some(now);
                        attempt.ended_at = Some(now);
                    }
                    attempts.push(attempt);
                }
            }
        }

        // `#387`: a run that cannot finish is refused here, before anything is
        // stored or dispatched. Every attempt that dispatches takes a new
        // worktree of its own and keeps it until `bench clean`, so all of them
        // need a slot at once, whatever `concurrency` says. One that will be
        // skipped instead takes none. The cap counts per scope directory, and
        // two cases can spell one scope differently, so group by the path.
        //
        // This is a look, not a reservation: other work can take a slot later,
        // and an attempt that then finds the scope full is judged `skipped`.
        let mut wanted: std::collections::BTreeMap<std::path::PathBuf, (&str, usize)> = Default::default();
        for attempt in attempts.iter().filter(|a| a.is_pending()) {
            let Some(case) = cases.iter().find(|c| c.id == attempt.case_id) else { continue };
            if self.wiring.resolve_agent(&case.scope, &attempt.agent).is_err() {
                continue;
            }
            let Ok(scope_path) = factory.scope_path(&case.scope) else { continue };
            let key = scope_path.canonicalize().unwrap_or(scope_path);
            wanted.entry(key).or_insert((&case.scope, 0)).1 += 1;
        }
        for (scope_path, (scope, count)) in &wanted {
            self.wiring.l4().port().require_workspace_room(scope, scope_path, *count).await?;
        }
        drop(wanted);

        let run = BenchRun {
            id: uuid::Uuid::new_v4().to_string(),
            dataset: dataset.name.clone(),
            dataset_revision: dataset.revision,
            cases,
            case_bases,
            agents,
            attempts_per_case,
            concurrency,
            status: BenchRunStatus::Running,
            attempts,
            started_at: Utc::now(),
            ended_at: None,
            composed_from: Vec::new(),
            source_revisions: Default::default(),
            note: None,
        };
        self.state.bench.put_run(&run).await?;
        for attempt in &run.attempts {
            self.state.bench.put_attempt(&run.id, attempt).await?;
        }
        self.wiring.bus().publish(Event::BenchRunUpdated { run: run.clone() });

        self.advance_bench_run(&run.id, spawner).await?;
        self.state.bench
            .get_run(&run.id)
            .await?
            .ok_or_else(|| missing("bench run", &run.id))
    }

    // -- advancing -------------------------------------------------------

    /// Start as many pending attempts as `concurrency` still allows. Called
    /// after a run starts, after any attempt settles, and by recovery.
    pub(crate) async fn advance_bench_run(&self, run_id: &str, spawner: &L5Spawner) -> Result<()> {
        let mut to_start = Vec::new();
        {
            let _guard = self.state.bench_edit.lock().await;
            let Some(mut run) = self.state.bench.get_run(run_id).await? else {
                return Ok(());
            };
            if run.status != BenchRunStatus::Running {
                return Ok(());
            }

            let in_flight = run.attempts.iter().filter(|a| a.is_in_flight()).count();
            let mut slots = (run.concurrency as usize).saturating_sub(in_flight);

            let cases = run.cases.clone();
            let dataset = run.dataset.clone();
            for attempt in &mut run.attempts {
                if slots == 0 {
                    break;
                }
                if !attempt.is_pending() {
                    continue;
                }
                let Some(case) = cases.iter().find(|c| c.id == attempt.case_id) else {
                    attempt.verdict = Some(Verdict::Error);
                    attempt.reason = Some("the case no longer exists in this run's snapshot".into());
                    attempt.ended_at = Some(Utc::now());
                    continue;
                };
                match self.wiring.resolve_agent(&case.scope, &attempt.agent) {
                    Ok((agent_name, adapter_name, declaration)) => {
                        let full_args = declaration.as_ref().map(|d| d.args.clone()).unwrap_or_default();
                        let sandbox = declaration
                            .as_ref()
                            .map(|d| d.sandbox.as_str().to_string())
                            .unwrap_or_else(|| "none".to_string());
                        let config = derive_config(&adapter_name, &full_args, &sandbox);
                        let task_id = uuid::Uuid::new_v4().to_string();
                        attempt.task_id = Some(task_id.clone());
                        attempt.started_at = Some(Utc::now());
                        attempt.config = Some(config);
                        slots -= 1;
                        to_start.push((
                            task_id,
                            case.clone(),
                            agent_name,
                            attempt.attempt,
                            dataset.clone(),
                            run.case_bases.get(&case.id).cloned(),
                        ));
                    }
                    Err(e) => {
                        attempt.verdict = Some(Verdict::Skipped);
                        attempt.reason = Some(format!(
                            "agent {:?} does not resolve in scope {:?}: {e}",
                            attempt.agent, case.scope
                        ));
                        attempt.ended_at = Some(Utc::now());
                    }
                }
            }
            for attempt in &run.attempts {
                self.state.bench.put_attempt(run_id, attempt).await?;
            }
            if run.attempts.iter().all(|a| a.verdict.is_some()) && run.status == BenchRunStatus::Running {
                run.status = BenchRunStatus::Done;
                run.ended_at = Some(Utc::now());
            }
            self.state.bench.put_run(&run).await?;
            self.wiring.bus().publish(Event::BenchRunUpdated { run: run.clone() });
        }

        for (task_id, case, agent_name, attempt_n, dataset, base) in to_start {
            let origin = BenchOrigin {
                bench_run_id: run_id.to_string(),
                case_id: case.id.clone(),
                agent: agent_name.clone(),
                attempt: attempt_n,
                // L4 places the run from these, without calling back up for them.
                base,
                reset: case.reset.clone(),
            };
            let new = NewTask {
                title: format!("bench {dataset}/{} · {agent_name} · #{attempt_n}", case.id),
                instructions: case.instructions.clone(),
                scope: Some(case.scope.clone()),
                agent: Some(agent_name),
                timeout_seconds: case.timeout_seconds,
                worktree: Some(true),
                ..Default::default()
            };
            spawner.spawn_bench_attempt(new, origin, task_id.clone(), run_id.to_string());
        }
        Ok(())
    }

    /// The rare case where the task itself could never be created (the store
    /// refused it, an id collision, and so on) -- settle the attempt directly
    /// rather than leaving it "in flight" against a task that will never
    /// exist.
    ///
    /// Deliberately does not itself call `advance_bench_run`: this runs
    /// inside a task `advance_bench_run` spawned, so awaiting -- or spawning
    /// and awaiting -- a call back into it here would ask the compiler to
    /// resolve `advance_bench_run`'s opaque future type in terms of itself, a
    /// cycle `rustc` refuses outright (E0391) rather than get wrong. The
    /// scheduler's own periodic sweep (`scheduler.rs`) is what moves this run
    /// forward again; this failure is rare enough that waiting one tick for
    /// it is the honest cost of not fighting the type system over it.
    pub(crate) async fn mark_bench_attempt_uncreated(&self, run_id: &str, task_id: &str, reason: &str) {
        let _guard = self.state.bench_edit.lock().await;
        let Ok(Some(mut run)) = self.state.bench.get_run(run_id).await else { return };
        if let Some(attempt) = run
            .attempts
            .iter_mut()
            .find(|a| a.task_id.as_deref() == Some(task_id))
        {
            attempt.verdict = Some(Verdict::Error);
            attempt.reason = Some(format!("could not create the task: {reason}"));
            attempt.ended_at = Some(Utc::now());
            let _ = self.state.bench.put_attempt(run_id, attempt).await;
            self.wiring.bus().publish(Event::BenchRunUpdated { run: run.clone() });
        }
    }

    // -- judging -----------------------------------------------------------

    /// Enqueue `task_id` for the judge worker (`spawn_bench_judge`) to look at once its task's run has settled.
    /// Judging -- which means running the case's own `gate`, for up to its own timeout or the ten-minute default --
    /// never runs on a caller's own path: it is enqueued, and the worker judges. A no-op when the task carries no
    /// `bench_origin`, or when it is already enqueued or being judged (`bench_judging`), which is what makes enqueueing
    /// the same settle more than once (an event and the timer both firing) safe without ever running the same case's
    /// gate twice.
    #[cfg(test)]
    pub(crate) async fn record_bench_task_state(&self, task_id: &str) {
        self.enqueue_bench_judgement(task_id).await;
    }

    #[cfg(test)]
    pub(crate) async fn sync_bench_for_task(&self, task_id: &str) {
        self.enqueue_bench_judgement(task_id).await;
    }

    /// D4: look at every in-flight attempt of the active bench runs and enqueue the ones whose task has settled.
    /// Nothing is read when no bench run is active. "Settled" is the judge's own precondition, read from L4 as facts:
    /// the task's newest run is terminal or blocked on its agent's own report (#381), or no run was ever created and
    /// the task is itself settled. An attempt still
    /// in flight is left alone, so a poll costs two reads per in-flight attempt and never queues a no-op.
    pub(crate) async fn poll_bench_attempts(&self) {
        let runs = match self.state.bench.active_runs().await {
            Ok(runs) if !runs.is_empty() => runs,
            Ok(_) => return,
            Err(error) => {
                tracing::warn!("could not list active bench runs: {error}");
                return;
            }
        };
        for run in runs {
            for attempt in run.attempts.iter().filter(|attempt| attempt.verdict.is_none()) {
                let Some(task_id) = &attempt.task_id else { continue };
                if self.attempt_settled(task_id).await {
                    self.enqueue_bench_judgement(task_id).await;
                }
            }
        }
    }

    async fn attempt_settled(&self, task_id: &str) -> bool {
        let Ok(Some(task)) = self.task_record(task_id).await else { return false };
        if task.bench_origin.is_none() {
            return false;
        }
        match self.latest_run(task_id).await {
            Ok(Some(run)) => run.status.is_terminal() || reported_blocked(&run),
            Ok(None) => task.is_settled(),
            Err(_) => false,
        }
    }

    async fn enqueue_bench_judgement(&self, task_id: &str) {
        let Ok(Some(task)) = self.task_record(task_id).await else { return };
        if task.bench_origin.is_none() {
            return;
        }
        {
            let mut judging = self.state.bench_judging.lock().unwrap();
            if !judging.insert(task_id.to_string()) {
                return; // already queued, or the worker is on it right now
            }
        }
        let _ = self.state.bench_judge_tx.send(task_id.to_string());
    }

    /// One enqueued task id, judged: the body of the judge worker's loop (`Engine::spawn_bench_judge` owns the loop
    /// and its `Arc`). Sequential on purpose -- see that worker.
    pub(crate) async fn judge_enqueued(&self, task_id: &str, spawner: &L5Spawner) {
        if let Ok(Some(task)) = self.task_record(task_id).await {
            if let Some(origin) = task.bench_origin.clone() {
                let origin = match BenchOrigin::try_from(&origin) {
                    Ok(origin) => origin,
                    Err(error) => {
                        tracing::warn!(task = %task_id, "could not decode bench origin: {error}");
                        self.state.bench_judging.lock().unwrap().remove(task_id);
                        return;
                    }
                };
                if let Err(e) = self.judge_bench_attempt(&origin, &task).await {
                    tracing::warn!(task = %task_id, "could not judge bench attempt: {e}");
                }
                let _ = self.advance_bench_run(&origin.bench_run_id, spawner).await;
            }
        }
        self.state.bench_judging.lock().unwrap().remove(task_id);
    }

    async fn judge_bench_attempt(&self, origin: &BenchOrigin, task: &Task) -> Result<()> {
        let Some(run) = self.state.bench.get_run(&origin.bench_run_id).await? else {
            return Ok(());
        };
        let Some(idx) = run.attempts.iter().position(|a| {
            a.case_id == origin.case_id && a.agent == origin.agent && a.attempt == origin.attempt
        }) else {
            return Ok(());
        };
        if run.attempts[idx].verdict.is_some() {
            return Ok(()); // already settled -- the idempotency this exists for
        }
        // A local copy, not a borrow of `run` -- the gate below can run for
        // minutes, and `finish_bench_judgement` re-reads the run's own
        // current state itself rather than trusting this snapshot to still
        // be true by the time it writes anything back. See its own doc
        // comment for why.
        let mut attempt = run.attempts[idx].clone();

        let now = Utc::now();
        let task_run = self.latest_run(&task.id).await?;

        let Some(task_run) = task_run else {
            // Dispatch never even created a run row: `resolve_agent`, the
            // registry, or the scope-path check refused before
            // `store.create_run` was ever called.
            // Settled, not merely closed: a dispatch that failed leaves the
            // task blocked on that failure (`#122`), and that is the end of
            // this attempt.
            if !task.is_settled() {
                return Ok(());
            }
            attempt.verdict = Some(if task.status == TaskStatus::Cancelled {
                Verdict::Cancelled
            } else {
                Verdict::Error
            });
            attempt.reason = task
                .error
                .clone()
                .or_else(|| Some("dispatch never started".to_string()));
            attempt.started_at = Some(task.created_at);
            attempt.ended_at = Some(now);
            attempt.wall_clock_seconds = Some((now - task.created_at).num_seconds());
            return self.finish_bench_judgement(&origin.bench_run_id, task, attempt).await.map(drop);
        };

        // #381: a run its agent reported `blocked` is as finished as a bench
        // attempt ever gets -- nobody answers in a bench run -- so it is judged
        // now rather than held until the blocked timeout. Only the agent's own
        // report counts: a runtime hook's block (often a permission prompt)
        // or a verification hold is not the agent saying it is through.
        let blocked = reported_blocked(&task_run);
        if !task_run.status.is_terminal() && !blocked {
            return Ok(());
        }

        // A blocked run has not ended yet; the agent's work did, when it
        // reported the block.
        let ended_at = task_run.ended_at.or(task_run.blocked_since).unwrap_or(now);
        attempt.run_id = Some(task_run.id.clone());
        attempt.started_at = Some(task_run.started_at);
        attempt.ended_at = Some(ended_at);
        attempt.wall_clock_seconds = Some((ended_at - task_run.started_at).num_seconds());

        let case = run.cases.iter().find(|c| c.id == origin.case_id).cloned();

        match task_run.status {
            RunStatus::Cancelled => {
                attempt.verdict = Some(Verdict::Cancelled);
            }
            RunStatus::Done => {
                attempt.reported = Some("done".to_string());
                self.judge_with_gate_or_unverified(&mut attempt, case.as_ref(), &task_run).await;
            }
            RunStatus::Failed => {
                if self.was_reported_by_agent(&task_run.id).await {
                    attempt.reported = Some("failed".to_string());
                    self.judge_with_gate_or_unverified(&mut attempt, case.as_ref(), &task_run).await;
                } else {
                    let error = task_run.error.clone().unwrap_or_default();
                    // `#387`: a dispatch that never got as far as the agent
                    // because the scope's workspace cap was already full is
                    // an infrastructure condition, the same as a failing
                    // reset -- not the agent's fault, and not worth counting
                    // against the configuration's resolve rate. `place_run`'s
                    // `FactoryError::adapter("workspace", ...)` reads back as
                    // `"...workspace: scope workspace cap (N) reached..."`.
                    if error.contains("reset failed") || error.contains("workspace cap") {
                        attempt.verdict = Some(Verdict::Skipped);
                        attempt.reason = Some(error);
                    } else {
                        attempt.verdict = Some(Verdict::Error);
                        attempt.reason = Some(if error.is_empty() {
                            "the run ended before any report came back".to_string()
                        } else {
                            error
                        });
                    }
                }
            }
            RunStatus::Blocked => {
                // #384: close the session before the gate runs, not merely
                // by the time `end_blocked_attempt`'s own cancel gets to it
                // below -- the settle hint wakes this judge within
                // milliseconds of the agent's own report, often before its
                // `task report` call has even returned, and anything the
                // harness goes on to write in the worktree in that window
                // could otherwise still change what the gate reads. This is
                // the same pre-cancel run `judge_bench_attempt` already
                // holds, so `reported: blocked` below never depended on the
                // later cancel to mean it.
                self.wiring.l4().port().close_blocked_session(&task_run.id).await;
                attempt.reported = Some("blocked".to_string());
                self.judge_with_gate_or_unverified(&mut attempt, case.as_ref(), &task_run).await;
            }
            RunStatus::Dispatching | RunStatus::Running | RunStatus::Verifying => {
                unreachable!("checked terminal or agent-blocked above")
            }
        }

        let recorded = self.finish_bench_judgement(&origin.bench_run_id, task, attempt).await?;
        // A verdict somebody else recorded first (a concurrent cancel) ended
        // the run on its own; only this judgement's own verdict ends it here.
        if blocked && recorded {
            self.end_blocked_attempt(&task.id, &task_run.id).await;
        }
        Ok(())
    }

    /// #381: the attempt has its verdict; nothing will ever answer its
    /// question, so end the run the way the bench ends any attempt of its own
    /// accord -- cancelled with its bench (`CancelledWithParent`). That closes
    /// the session, settles the task and the run, and frees the run's
    /// capacity. Ordered after the verdict on purpose: a run ended first would
    /// read back as `Cancelled` and lose that the agent reported `blocked`.
    ///
    /// Names the run it judged, so a newer run of the task is never the one
    /// cancelled; a run something else already ended (a concurrent
    /// `cancel_bench_run`) is left as it is.
    async fn end_blocked_attempt(&self, task_id: &str, run_id: &str) {
        let l4 = self.wiring.l4();
        let port = l4.port();
        port.journal(
            task_id,
            TaskEntry::new(
                "daemon",
                "bench_blocked",
                "judged on the agent's blocked report; a bench run never answers, so the attempt ends here",
            )
            .in_run(run_id),
        )
        .await;
        if let Err(e) = port
            .cancel_task_run(task_id, Some(run_id), factory_core::run::FailKind::CancelledWithParent)
            .await
        {
            // #384: a concurrent `cancel_bench_run` ending this same run
            // first is the one error this is written to expect -- see this
            // function's own doc comment -- and is not news. Anything else
            // means a bench attempt is left agent-blocked with nothing left
            // to retry ending it, which a reviewer needs to see.
            let expected = match self.latest_run(task_id).await {
                Ok(Some(r)) => r.id != run_id || r.status.is_terminal(),
                Ok(None) => true,
                Err(_) => false,
            };
            if expected {
                tracing::debug!(task = %task_id, run = %run_id, "blocked bench attempt already ended: {e}");
            } else {
                tracing::warn!(task = %task_id, run = %run_id, "could not end a blocked bench attempt: {e}");
            }
        }
    }

    /// Whether the agent itself ever reported a terminal outcome for this
    /// run -- the one durable fact that tells a genuine `task report
    /// --status failed` apart from the daemon giving up on it (an ack or
    /// task timeout, a session gone, a dispatch error). `report()` writes an
    /// entry with `source: "agent"` and `kind` set to the reported status;
    /// nothing the daemon writes on its own behalf ever does.
    async fn was_reported_by_agent(&self, run_id: &str) -> bool {
        self.wiring
            .facts()
            .get::<factory_kernel::AgentReportedFact>(&run_id.to_string())
            .await
            .map(|fact| fact.0)
            .unwrap_or(false)
    }

    /// The case has no gate: `unverified`. It has one: run it in the run's
    /// own worktree and record exit code, output, and pass/fail. Runs even
    /// when the agent reported `failed` -- the gate is the judge, not the
    /// agent's own word.
    ///
    /// Takes a bare `BenchAttempt` rather than a borrow into a `BenchRun`:
    /// the gate below can run for the case's own timeout, up to ten minutes
    /// by default, and nothing here should hold, or silently go stale
    /// against, the run's own state for that long. `finish_bench_judgement`
    /// re-reads the run fresh once this returns.
    async fn judge_with_gate_or_unverified(&self, attempt: &mut BenchAttempt, case: Option<&Case>, task_run: &Run) {
        let Some(case) = case else {
            attempt.verdict = Some(Verdict::Error);
            attempt.reason = Some("the case no longer exists in this run's snapshot".into());
            return;
        };
        let Some(gate) = &case.gate else {
            attempt.verdict = Some(Verdict::Unverified);
            return;
        };
        let Some(dir) = task_run.worktree_path.as_ref() else {
            attempt.verdict = Some(Verdict::Error);
            attempt.reason = Some("no worktree recorded for this run; the gate could not be run".into());
            return;
        };
        let timeout = case.timeout_seconds.unwrap_or(DEFAULT_COMMAND_TIMEOUT_SECS);
        let (exit_code, output) = run_shell_capture(Path::new(dir), gate, timeout).await;
        attempt.gate_exit_code = exit_code;
        attempt.gate_output = Some(tail_4kib(&output));
        attempt.verdict = Some(if exit_code == Some(0) { Verdict::Pass } else { Verdict::Fail });
    }

    /// Persist the verdict, write it onto the task's own timeline, and
    /// recompute the run's status. Deliberately does not itself advance the
    /// run -- this is reachable from `advance_bench_run`'s own spawned
    /// continuations (via `record_bench_task_state`), so calling back into
    /// it here would be the same unresolvable cycle `mark_bench_attempt_uncreated`'s
    /// doc comment explains. `sync_bench_for_task` advances after calling
    /// the judging path that leads here; the scheduler's periodic sweep is
    /// the safety net for the paths that only reach `record_bench_task_state`.
    ///
    /// Re-reads the run fresh under `bench_edit` rather than trusting
    /// whatever `judge_bench_attempt` saw before the gate ran (which can
    /// take minutes): a `cancel_bench_run` landing in that window may have
    /// already moved the run to `Cancelled`, or its own settle-whatever's-
    /// left pass may have already given this very attempt a `Cancelled`
    /// verdict of its own. Either way, that decision stands -- this one
    /// checks the attempt is still unsettled in the fresh read before
    /// writing anything, and never flips a run that is not still `Running`.
    async fn finish_bench_judgement(&self, run_id: &str, task: &Task, attempt: BenchAttempt) -> Result<bool> {
        let _guard = self.state.bench_edit.lock().await;
        let Some(mut run) = self.state.bench.get_run(run_id).await? else {
            return Ok(false);
        };
        let Some(idx) = run.attempts.iter().position(|a| a.id == attempt.id) else {
            return Ok(false);
        };
        if run.attempts[idx].verdict.is_some() {
            // Settled by somebody else -- a concurrent cancel's own pass --
            // while the gate above was running. That verdict stands; this
            // one is dropped rather than overwriting it.
            return Ok(false);
        }
        run.attempts[idx] = attempt.clone();

        self.state.bench.put_attempt(run_id, &attempt).await?;
        self.wiring.l4().port().journal(
            &task.id,
            TaskEntry::new(
                "daemon",
                "bench_verdict",
                format!(
                    "bench verdict: {}{}",
                    attempt.verdict.map(Verdict::as_str).unwrap_or("?"),
                    if attempt.reported.as_deref() == Some("blocked") { " (judged on a blocked report)" } else { "" },
                ),
            )
            .with_data(serde_json::to_value(&attempt).unwrap_or_default()),
        )
        .await;

        if run.status == BenchRunStatus::Running && run.attempts.iter().all(|a| a.verdict.is_some()) {
            run.status = BenchRunStatus::Done;
            run.ended_at = Some(Utc::now());
            self.state.bench.put_run(&run).await?;
        }
        self.wiring.bus().publish(Event::BenchRunUpdated { run });
        Ok(true)
    }

    // -- cancel and clean --------------------------------------------------

    /// Cancel every attempt not yet settled: an in-flight one through the
    /// ordinary task-cancel path, a pending one directly, since there is no
    /// task yet to cancel.
    pub(crate) async fn cancel_bench_run(&self, run_id: &str) -> Result<BenchRun> {
        let task_ids = {
            let _guard = self.state.bench_edit.lock().await;
            let mut run = self.state.bench.get_run(run_id).await?.ok_or_else(|| missing("bench run", run_id))?;
            refuse_composed(&run, "cancel")?;
            if run.status != BenchRunStatus::Running {
                return Ok(run);
            }
            let mut task_ids = Vec::new();
            for attempt in &mut run.attempts {
                if attempt.verdict.is_some() {
                    continue;
                }
                match attempt.task_id.clone() {
                    Some(task_id) => task_ids.push(task_id),
                    None => {
                        attempt.verdict = Some(Verdict::Cancelled);
                        attempt.ended_at = Some(Utc::now());
                    }
                }
            }
            for attempt in &run.attempts {
                self.state.bench.put_attempt(run_id, attempt).await?;
            }
            self.wiring.bus().publish(Event::BenchRunUpdated { run: run.clone() });
            task_ids
        };

        for task_id in &task_ids {
            if self.active_run(task_id).await.ok().flatten().is_some() {
                let _ = self
                    .wiring
                    .l4()
                    .port()
                    .cancel_task_run(task_id, None, factory_core::run::FailKind::CancelledWithParent)
                    .await;
            }
            // Best-effort: `judge_bench_attempt`, via the worker, may settle
            // this properly (with `reported`, and whatever the case's own
            // gate says) before the fallback pass below ever gets to it.
            // Not load-bearing for correctness either way -- that pass fills
            // in `run_id` itself now, and `finish_bench_judgement` (see its
            // own doc comment) never overwrites a verdict this fallback
            // already gave it, whichever lands first.
            self.enqueue_bench_judgement(task_id).await;
        }

        // Settle whatever the cancellation above did not already -- a task
        // already terminal for some other reason (it happened to finish in
        // the gap between the two locked sections), or one the async judge
        // worker has not reached yet, is left with whatever verdict a
        // concurrent judgement already gave it. Anything still unsettled is
        // marked `cancelled` directly, with `run_id` and timing looked up
        // from the store when it was dispatched -- `clean_bench_run` needs
        // exactly that `run_id` to find this attempt's worktree, and
        // nothing here can assume the worker got to it first.
        let _guard = self.state.bench_edit.lock().await;
        let mut run = self.state.bench.get_run(run_id).await?.ok_or_else(|| missing("bench run", run_id))?;
        for idx in 0..run.attempts.len() {
            if run.attempts[idx].verdict.is_some() {
                continue;
            }
            let now = Utc::now();
            if let Some(task_id) = run.attempts[idx].task_id.clone() {
                if let Ok(Some(task_run)) = self.latest_run(&task_id).await {
                    let ended_at = task_run.ended_at.unwrap_or(now);
                    run.attempts[idx].run_id = Some(task_run.id.clone());
                    run.attempts[idx].started_at = Some(task_run.started_at);
                    run.attempts[idx].ended_at = Some(ended_at);
                    run.attempts[idx].wall_clock_seconds = Some((ended_at - task_run.started_at).num_seconds());
                }
            }
            run.attempts[idx].verdict = Some(Verdict::Cancelled);
            if run.attempts[idx].ended_at.is_none() {
                run.attempts[idx].ended_at = Some(now);
            }
        }
        for attempt in &run.attempts {
            self.state.bench.put_attempt(run_id, attempt).await?;
        }
        run.status = BenchRunStatus::Cancelled;
        run.ended_at = Some(Utc::now());
        self.state.bench.put_run(&run).await?;
        self.wiring.bus().publish(Event::BenchRunUpdated { run: run.clone() });
        Ok(run)
    }

    /// Owner-only, explicit removal of exactly this finished run's worktrees
    /// and branches. Never automatic, and refused while the run is still
    /// going -- worktrees are evidence until a person asks for them back.
    pub(crate) async fn clean_bench_run(&self, run_id: &str) -> Result<BenchRun> {
        let run = self.state.bench.get_run(run_id).await?.ok_or_else(|| missing("bench run", run_id))?;
        refuse_composed(&run, "clean")?;
        if run.status == BenchRunStatus::Running {
            return Err(FactoryError::BadRequest(
                "this bench run is still going; cancel it first".into(),
            ));
        }
        let factory = self.wiring.snapshot();
        for attempt in &run.attempts {
            let Some(task_run_id) = &attempt.run_id else { continue };
            let Ok(Some(task_run)) = self.run_record(factory_kernel::RunSnapshotQuery::ById(task_run_id.to_string())).await else { continue };
            let (Some(path), Some(branch)) = (&task_run.worktree_path, &task_run.worktree_branch) else {
                continue;
            };
            let Some(case) = run.cases.iter().find(|c| c.id == attempt.case_id) else { continue };
            let Ok(scope_path) = factory.scope_path(&case.scope) else { continue };
            if let Err(e) = worktree::remove(&scope_path, Path::new(path), branch).await {
                tracing::warn!(bench_run = run_id, attempt = attempt.id, "could not remove worktree: {e}");
            } else {
                let _ = self.wiring.l4().port().release_workspaces(&[std::path::PathBuf::from(path)]).await;
            }
        }
        Ok(run)
    }

    // -- compose -----------------------------------------------------------

    /// #388: a new, finished bench run made from the settled attempts of
    /// existing runs of `dataset` -- `bench::compose` decides what it holds
    /// and what it refuses; this loads the sources and writes the result in
    /// one transaction. Nothing is dispatched, no worktree is made and no
    /// gate runs. Owner-only (`access.rs`). An unknown `--from` id is refused
    /// by name before anything is combined.
    pub(crate) async fn compose_bench_run(
        &self,
        dataset: &str,
        from: Vec<String>,
        exclude: Vec<String>,
        note: Option<String>,
    ) -> Result<BenchRun> {
        crate::datasets::refuse_bad_name(dataset)?;
        // Held so no source is read halfway through a cancel's own edit.
        let _guard = self.state.bench_edit.lock().await;
        let mut sources = Vec::with_capacity(from.len());
        for id in &from {
            sources.push(
                self.state
                    .bench
                    .get_run(id)
                    .await?
                    .ok_or_else(|| missing("bench run", id))?,
            );
        }
        let run = factory_core::bench::compose(dataset, &sources, &exclude, note, || {
            uuid::Uuid::new_v4().to_string()
        })
        .map_err(FactoryError::BadRequest)?;
        self.state.bench.put_run_with_attempts(&run).await?;
        self.wiring
            .bus()
            .publish(Event::BenchRunUpdated { run: run.clone() });
        Ok(run)
    }

    /// L5 periodic progress backstop, independent of the process scheduler.
    pub(crate) async fn sweep_bench_runs(&self, spawner: &L5Spawner) {
        match self.state.bench.active_runs().await {
            Ok(runs) => {
                for run in runs {
                    if let Err(e) = self.advance_bench_run(&run.id, spawner).await {
                        tracing::warn!(bench_run = run.id, "could not advance bench run: {e}");
                    }
                }
            }
            Err(e) => tracing::warn!("could not list active bench runs: {e}"),
        }
    }

    // -- recovery ------------------------------------------------------

    /// Reconcile every bench run still `running` after a restart. Settled
    /// attempts with no verdict are judged now; attempts that never started
    /// are started by the same `advance_bench_run` every settle already
    /// calls. An attempt still in flight is left alone -- the ordinary run
    /// watchdog (`scheduler.rs`) notices a dead session or a timeout on its
    /// own, and that live path already calls `sync_bench_for_task` too.
    pub(crate) async fn recover_bench_runs(&self, spawner: &L5Spawner) {
        let runs = match self.state.bench.active_runs().await {
            Ok(runs) => runs,
            Err(e) => {
                tracing::warn!("could not load bench runs: {e}");
                return;
            }
        };
        for run in &runs {
            if let Err(e) = self.advance_bench_run(&run.id, spawner).await {
                tracing::warn!(bench_run = run.id, "could not recover bench run: {e}");
            }
        }
        self.recover_blocked_bench_attempts().await;
    }

    /// #384: a crash between `finish_bench_judgement` recording a blocked
    /// attempt's verdict and `end_blocked_attempt`'s own cancel leaves that
    /// run agent-blocked forever otherwise -- `advance_bench_run` above only
    /// starts pending attempts, and `poll_bench_attempts` skips any attempt
    /// that already has a verdict, so nothing short of either would ever
    /// notice. Finish what that judgement started: an attempt already
    /// judged `reported: blocked` whose run is still agent-blocked is
    /// cancelled now, the same way `judge_bench_attempt` would have gone on
    /// to do had the daemon not died first.
    ///
    /// Reads `blocked_judged_attempts()` rather than scanning `active_runs()`
    /// above: `finish_bench_judgement` flips a run's own status to `done`
    /// the instant its last attempt gets a verdict, which can be exactly the
    /// moment a crash lands, before the cancel below ever runs -- the
    /// run-level scan above would miss that run entirely. An attempt whose
    /// run was already cancelled, however long ago, matches that query just
    /// as much as one a crash actually left stuck; `reported_blocked` below
    /// is the live read that tells them apart, so acting on this list stays
    /// cheap even as its history grows.
    async fn recover_blocked_bench_attempts(&self) {
        let attempts = match self.state.bench.blocked_judged_attempts().await {
            Ok(attempts) => attempts,
            Err(e) => {
                tracing::warn!("could not load blocked bench attempts for recovery: {e}");
                return;
            }
        };
        for attempt in attempts {
            let Some(task_id) = &attempt.task_id else { continue };
            if let Ok(Some(task_run)) = self.latest_run(task_id).await {
                if reported_blocked(&task_run) {
                    self.end_blocked_attempt(task_id, &task_run.id).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    //! `judge_bench_attempt`'s two least obvious edges, pinned directly
    //! rather than only through the shell-agent e2e run: the string chain
    //! `place_run` -> `fail_run` -> `run.error` -> "was this a reset
    //! failure" runs through two independent `format!` call sites before it
    //! is ever read back here, and `was_reported_by_agent` is the one
    //! predicate that decides whether a `Failed` run's own report or its
    //! case's gate gets the last word. Either one silently regressing would
    //! misfile a verdict rather than fail loudly.

    use super::*;
    use factory_core::adapter::{AgentRuntime, RuntimeStatus, StartRequest, TaskStore};
    use factory_core::config::{Config, DaemonConfig, Factory, Instance, Scope};
    use factory_core::run::{FailKind, NewRun, RunPatch, Trigger};
    use factory_core::task::{NewTask, SessionRef, TaskReport};
    use crate::worktree::SCOPE_WORKSPACE_CAP;
    use factory_plugins::{Registry, SqliteStore};

    fn build_engine(scope_path: std::path::PathBuf) -> Arc<Engine> {
        build_engine_with_registry(scope_path, Registry::with_builtins())
    }

    /// [`build_engine`], with a registry of the caller's choosing -- the
    /// #384 session-ordering test registers its own recording runtime, so a
    /// bench attempt's session is something real to close rather than the
    /// deliberately unregistered name `dispatched_run` otherwise gives it.
    fn build_engine_with_registry(scope_path: std::path::PathBuf, registry: Registry) -> Arc<Engine> {
        let config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            // `power_assertion` off: these tests dispatch real bench
            // attempts through the real `Engine`, and the default would
            // fork a real `caffeinate` on whatever machine runs the tests --
            // see the same note on `engine::tests::test_engine`.
            daemon: DaemonConfig { power_assertion: false, ..DaemonConfig::default() },
            scopes: vec![Scope {
                id: "scope-id".into(),
                name: "demo".into(),
                path: scope_path,
                ..Default::default()
            }],
            ..Default::default()
        };
        let factory = Factory {
            root: std::env::temp_dir().join(format!("factory-bench-engine-test-{}", uuid::Uuid::new_v4())),
            config,
        };
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        Arc::new(Engine::new(factory, registry, store, std::path::PathBuf::from("factory"), Vec::new()))
    }

    fn test_engine(scope_path: std::path::PathBuf) -> Arc<Engine> {
        let engine = build_engine(scope_path);
        // Judging happens off the caller's path (see `spawn_bench_judge`),
        // so any test that enqueues a judgement needs a worker actually
        // running to pick it up -- exactly what a real daemon does at
        // startup.
        engine.spawn_bench_judge();
        engine
    }

    // ------------------------------------------------------------------
    // D4: the judge poller finds settled attempts itself
    // ------------------------------------------------------------------

    /// Seeds a bench run whose attempt (carrying its task id, as a real dispatch records it) has a finished run, and
    /// returns the case-less pieces a test needs. Nothing is published on the bus.
    async fn seed_settled_attempt(engine: &Arc<Engine>, run_id: &str, gate: Option<String>) -> (BenchOrigin, Task) {
        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate,
            reset: None,
            base: None,
            timeout_seconds: None,
            origin: None,
        };
        let (origin, task) = seed(engine, run_id, case, "shell").await;
        let task_run = engine
            .l4
            .store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4
            .store
            .update_run(
                &task_run.id,
                &RunPatch { status: Some(RunStatus::Done), ended_at: Some(Utc::now()), ..Default::default() },
            )
            .await
            .unwrap();
        (origin, task)
    }

    /// Waits for every attempt of `run_id` to have a verdict *and* for the
    /// run's own status to have moved off `Running` -- not just the former.
    /// `finish_bench_judgement` writes the attempt's verdict (`put_attempt`)
    /// before it writes the run's own status (`put_run`), as two separate
    /// awaited store calls; a poll landing in that gap would otherwise see
    /// every attempt verdicted on a run that still reads back `Running`.
    /// Every run seeded by this module's tests is a single attempt, so the
    /// two moments coincide for every caller here.
    async fn verdict_within(engine: &Arc<Engine>, run_id: &str, limit: std::time::Duration) -> Option<std::time::Duration> {
        let started = std::time::Instant::now();
        while started.elapsed() < limit {
            if let Ok(Some(run)) = engine.l5.bench.get_run(run_id).await {
                if run.attempts.iter().all(|a| a.verdict.is_some()) && run.status != BenchRunStatus::Running {
                    return Some(started.elapsed());
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        None
    }

    /// The bus is lossy by design, so the timer must be enough on its own: nothing here ever publishes an event or
    /// enqueues anything, and the verdict still lands within about two intervals.
    #[tokio::test]
    async fn the_timer_alone_judges_a_settled_attempt_within_about_two_intervals() {
        let engine = build_engine(temp_dir("poll-timer-only"));
        let interval = std::time::Duration::from_millis(200);
        seed_settled_attempt(&engine, "run-timer-only", None).await;
        engine.spawn_bench_judge_with(interval);
        let landed = verdict_within(&engine, "run-timer-only", interval * 3)
            .await
            .expect("the verdict landed within three intervals with no event at all");
        assert!(landed <= interval * 2 + std::time::Duration::from_millis(150), "{landed:?}");
    }

    /// The event is a hint: with the backstop set far away, a terminal run's event alone gets the attempt judged
    /// promptly.
    #[tokio::test]
    async fn a_settle_event_judges_without_waiting_for_the_timer() {
        let engine = build_engine(temp_dir("poll-event-hint"));
        let (_origin, task) = seed_settled_attempt(&engine, "run-event-hint", None).await;
        engine.spawn_bench_judge_with(std::time::Duration::from_secs(3600));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await; // the poller has subscribed
        let run = engine.l4.store.runs(&task.id, 1).await.unwrap().remove(0);
        engine.shared.bus.publish(Event::RunUpdated { run });
        assert!(
            verdict_within(&engine, "run-event-hint", std::time::Duration::from_secs(2)).await.is_some(),
            "the hint brought the poll forward"
        );
    }

    /// An event, the timer and a direct enqueue all landing on one settled attempt run its gate exactly once
    /// (`bench_judging` is the single flight).
    #[tokio::test]
    async fn an_event_the_timer_and_an_enqueue_judge_an_attempt_exactly_once() {
        let engine = build_engine(temp_dir("poll-single-flight"));
        let marker = engine.factory_snapshot().root.join("gate-runs");
        std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
        let gate = format!("echo x >> {}; sleep 0.3", marker.display());
        let (_origin, task) = seed_settled_attempt(&engine, "run-single-flight", Some(gate)).await;
        // Give the gate somewhere to run: the run's worktree.
        let dir = engine.factory_snapshot().root.join("wt");
        std::fs::create_dir_all(&dir).unwrap();
        let task_run = engine.l4.store.runs(&task.id, 1).await.unwrap().remove(0);
        engine
            .l4
            .store
            .update_run(&task_run.id, &RunPatch { worktree_path: Some(dir.display().to_string()), ..Default::default() })
            .await
            .unwrap();
        engine.spawn_bench_judge_with(std::time::Duration::from_millis(50));
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        for _ in 0..5 {
            let run = engine.l4.store.runs(&task.id, 1).await.unwrap().remove(0);
            engine.shared.bus.publish(Event::RunUpdated { run });
            engine.l5_service().record_bench_task_state(&task.id).await;
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        verdict_within(&engine, "run-single-flight", std::time::Duration::from_secs(5)).await.expect("judged");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await; // more ticks after the verdict
        let runs = std::fs::read_to_string(&marker).unwrap_or_default();
        assert_eq!(runs.lines().count(), 1, "the gate ran once, not {}: {runs:?}", runs.lines().count());
    }

    /// With no active bench run a poll reads nothing and does nothing.
    #[tokio::test]
    async fn a_poll_with_no_active_bench_run_is_a_no_op() {
        let engine = build_engine(temp_dir("poll-idle"));
        engine.l5_service().poll_bench_attempts().await;
        assert!(engine.l5.bench_judging.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn l5_timer_settles_a_run_without_starting_the_process_scheduler() {
        let engine = test_engine(std::env::temp_dir().join("factory-bench-timer-no-dispatch"));
        let mut attempt = BenchAttempt::pending("attempt".into(), "case".into(), "shell".into(), 1);
        attempt.verdict = Some(Verdict::Error);
        attempt.ended_at = Some(Utc::now());
        let run = BenchRun {
            id: "timer-run".into(),
            dataset: "demo".into(),
            dataset_revision: 1,
            cases: vec![],
            case_bases: Default::default(),
            agents: vec!["shell".into()],
            attempts_per_case: 1,
            concurrency: 1,
            status: BenchRunStatus::Running,
            attempts: vec![],
            started_at: Utc::now(),
            ended_at: None,
            composed_from: Vec::new(),
            source_revisions: Default::default(),
            note: None,
        };
        engine.l5.bench.put_run(&run).await.unwrap();
        engine.l5.bench.put_attempt(&run.id, &attempt).await.unwrap();
        let (shutdown, rx) = tokio::sync::watch::channel(false);
        // No scheduler::run, startup recovery, or task report can drive this.
        let timer = tokio::spawn(crate::bench::run(engine.clone(), rx));
        let settled = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let observed = engine.l5.bench.get_run(&run.id).await.unwrap().unwrap();
                if observed.status != BenchRunStatus::Running {
                    break observed;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the independent L5 timer must advance the run");
        assert_eq!(settled.status, BenchRunStatus::Done);
        assert!(settled.ended_at.is_some());
        assert_eq!(settled.attempts[0].verdict, Some(Verdict::Error));
        shutdown.send(true).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), timer)
            .await
            .unwrap()
            .unwrap();
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("factory-bench-engine-test-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A real git repository with one commit, for the tests that need
    /// `resolve_commit` to actually resolve something. Returns the full
    /// 40-hex SHA of that commit.
    async fn init_repo_with_a_commit(dir: &std::path::Path) -> String {
        async fn run(dir: &std::path::Path, args: &[&str]) {
            assert!(tokio::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .status()
                .await
                .unwrap()
                .success());
        }
        run(dir, &["init", "-q"]).await;
        run(dir, &["config", "user.email", "factory@example.com"]).await;
        run(dir, &["config", "user.name", "factory"]).await;
        std::fs::write(dir.join("f.txt"), "hi").unwrap();
        run(dir, &["add", "f.txt"]).await;
        run(dir, &["commit", "-q", "-m", "initial"]).await;
        let out = tokio::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(dir)
            .output()
            .await
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Poll `bench.get_run` until the run's first attempt has a verdict, or
    /// give up -- judging now happens on a worker off the caller's own path,
    /// so a test can no longer assume it is done the instant
    /// `record_bench_task_state`/`sync_bench_for_task` returns.
    async fn wait_for_settled(engine: &Arc<Engine>, run_id: &str) -> BenchRun {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(Some(run)) = engine.l5.bench.get_run(run_id).await {
                if run.attempts.iter().all(|a| a.verdict.is_some()) {
                    return run;
                }
            }
            if std::time::Instant::now() >= deadline {
                panic!("bench run {run_id} did not settle within 5s");
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// One case, one pending attempt, and a `BenchRun` holding just that --
    /// enough for `record_bench_task_state`/`judge_bench_attempt` to find
    /// the attempt by identity and settle it, without a real dispatch.
    async fn seed(engine: &Arc<Engine>, run_id: &str, case: Case, agent: &str) -> (BenchOrigin, Task) {
        let origin = BenchOrigin {
            bench_run_id: run_id.to_string(),
            case_id: case.id.clone(),
            agent: agent.to_string(),
            attempt: 1,
            ..Default::default()
        };
        let attempt = BenchAttempt::pending(uuid::Uuid::new_v4().to_string(), case.id.clone(), agent.to_string(), 1);
        let run = BenchRun {
            id: run_id.to_string(),
            dataset: "demo-set".into(),
            dataset_revision: 1,
            cases: vec![case],
            case_bases: Default::default(),
            agents: vec![agent.to_string()],
            attempts_per_case: 1,
            concurrency: 1,
            status: BenchRunStatus::Running,
            attempts: vec![attempt],
            started_at: Utc::now(),
            ended_at: None,
            composed_from: Vec::new(),
            source_revisions: Default::default(),
            note: None,
        };
        engine.l5.bench.put_run(&run).await.unwrap();
        for attempt in &run.attempts {
            engine.l5.bench.put_attempt(&run.id, attempt).await.unwrap();
        }

        let task = engine
            .l4_service()
            .create_bench_task(
                NewTask {
                    title: format!("bench {}", origin.case_id),
                    scope: Some("demo".into()),
                    worktree: Some(false),
                    ..Default::default()
                },
                origin.clone(),
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        // A real dispatch records the task id on the attempt; the judge poller finds attempts by it.
        let mut attempt = run.attempts[0].clone();
        attempt.task_id = Some(task.id.clone());
        engine.l5.bench.put_attempt(run_id, &attempt).await.unwrap();
        (origin, task)
    }

    /// Mirrors exactly what a real dispatch failure produces: `place_run`
    /// turns a failing reset into `FactoryError::BadRequest(format!("reset
    /// failed: {detail}"))`, and `start_run`'s catch arm hands that to
    /// `fail_run` as `format!("dispatch failed: {e}")` -- so the stored
    /// `run.error` carries both prefixes by the time judging ever reads it.
    /// If either `format!` changes shape, this is the test that notices.
    #[tokio::test]
    async fn a_reset_failure_is_read_back_as_skipped_never_error() {
        let scope_dir = temp_dir("reset-failure");
        let engine = test_engine(scope_dir);

        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: None,
            reset: Some("false".into()),
            base: None,
            timeout_seconds: None,
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-reset-failure", case, "shell").await;

        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Failed),
                    error: Some("dispatch failed: reset failed: exit 1: nope".into()),
                    ended_at: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // Deliberately no agent-authored entry: nothing reported anything --
        // the daemon gave up before the agent ever ran.

        engine.l5_service().record_bench_task_state(&task.id).await;

        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.verdict, Some(Verdict::Skipped), "{attempt:?}");
        assert!(
            attempt.reason.as_deref().unwrap_or_default().contains("reset failed"),
            "{attempt:?}"
        );
    }

    /// `#387`: mirrors exactly what a real dispatch failure produces when the
    /// scope's workspace cap is already full -- `place_run`'s `provision`
    /// refuses with `FactoryError::adapter("workspace", "scope workspace cap
    /// (128) reached; ...")`, `Display`ed as `"workspace: scope workspace cap
    /// (128) reached; ..."`, and `start_run`'s catch arm hands that to
    /// `fail_run` as `format!("dispatch failed: {e}")`. The agent was never
    /// dispatched, so this must read back as `Skipped`, the same as a reset
    /// failure, never as `Error` against the configuration's resolve rate.
    #[tokio::test]
    async fn a_workspace_cap_dispatch_failure_is_read_back_as_skipped_never_error() {
        let scope_dir = temp_dir("workspace-cap");
        let engine = test_engine(scope_dir);

        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: None,
            reset: None,
            base: None,
            timeout_seconds: None,
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-workspace-cap", case, "shell").await;

        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Failed),
                    error: Some(
                        "dispatch failed: workspace: scope workspace cap (128) reached; release \
                         clean, backed-up closed workspaces before starting new work"
                            .into(),
                    ),
                    ended_at: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        // Deliberately no agent-authored entry: nothing reported anything --
        // the daemon gave up before the agent ever ran.

        engine.l5_service().record_bench_task_state(&task.id).await;

        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.verdict, Some(Verdict::Skipped), "{attempt:?}");
        assert!(
            attempt.reason.as_deref().unwrap_or_default().contains("workspace cap"),
            "{attempt:?}"
        );
    }

    /// The same shape of failure, but without the "reset failed" substring
    /// anywhere in the error -- an ordinary daemon give-up (an ack timeout,
    /// a session that vanished) must still read as `Error`, not `Skipped`.
    /// Pinning both directions is what makes the substring check above
    /// trustworthy rather than a test that would pass no matter what the
    /// code did.
    #[tokio::test]
    async fn a_daemon_give_up_with_no_reset_failure_text_is_error_not_skipped() {
        let scope_dir = temp_dir("give-up");
        let engine = test_engine(scope_dir);

        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: None,
            reset: None,
            base: None,
            timeout_seconds: None,
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-give-up", case, "shell").await;

        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Failed),
                    error: Some("dispatch failed: the session never came up".into()),
                    ended_at: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        engine.l5_service().record_bench_task_state(&task.id).await;

        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.verdict, Some(Verdict::Error), "{attempt:?}");
    }

    /// `#122`: a dispatch refused before any run row existed leaves the task
    /// blocked on that failure, not closed -- and that is still the end of
    /// the attempt, judged `Error`, never left waiting forever.
    #[tokio::test]
    async fn a_dispatch_refused_before_any_run_is_judged_an_error_though_the_task_is_only_blocked() {
        let scope_dir = temp_dir("refused");
        let engine = test_engine(scope_dir);
        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: None,
            reset: None,
            base: None,
            timeout_seconds: None,
            origin: None,
        };
        let (origin, task) = seed(&engine, "refused", case, "shell").await;
        engine
            .l4.store
            .update(
                &task.id,
                &factory_core::task::TaskPatch {
                    status: Some(factory_core::task::TaskStatus::Blocked),
                    error: Some("dispatch failed: no such agent".into()),
                    failure: Some(factory_core::task::TaskFailure {
                        kind: Some(factory_core::run::FailKind::DispatchFailed),
                        run_id: None,
                        attempt: None,
                        at: Utc::now(),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        engine.l5_service().record_bench_task_state(&task.id).await;

        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.verdict, Some(Verdict::Error), "{attempt:?}");
        assert!(attempt.reason.as_deref().unwrap_or_default().contains("no such agent"), "{attempt:?}");
    }

    /// The gate is the judge, never the agent's own word: a run the agent
    /// itself reported `failed` on must still be handed to the case's gate,
    /// not folded into `Error` as if the daemon had merely given up. This is
    /// the test that would catch `was_reported_by_agent` reading the wrong
    /// entry field -- if it always answered `false`, this attempt would
    /// land on `Error` instead of running the gate at all.
    #[tokio::test]
    async fn an_agent_reported_failure_is_still_judged_by_its_gate() {
        let scope_dir = temp_dir("agent-reported");
        let engine = test_engine(scope_dir.clone());

        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: Some("exit 0".into()),
            reset: None,
            base: None,
            timeout_seconds: Some(5),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-agent-reported", case, "shell").await;

        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Failed),
                    error: Some("agent process exited".into()),
                    ended_at: Some(Utc::now()),
                    worktree_path: Some(scope_dir.to_string_lossy().to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine
            .l4.store
            .append_entry(
                &task.id,
                &TaskEntry::new("agent", "failed", "I could not finish").in_run(task_run.id.clone()),
            )
            .await
            .unwrap();

        engine.l5_service().record_bench_task_state(&task.id).await;

        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.reported.as_deref(), Some("failed"), "{attempt:?}");
        assert_eq!(
            attempt.verdict,
            Some(Verdict::Pass),
            "the gate exited 0, so the verdict must be Pass even though the agent itself \
             reported failure -- proving was_reported_by_agent took the gate branch \
             rather than reading this as a daemon give-up: {attempt:?}"
        );
    }

    /// A dispatched bench attempt's run, active and ready for its agent to
    /// report on with token `tok`, its worktree at `dir`. Carries a session
    /// (#384) on a runtime name this module never registers, so
    /// `close_session` finds no runtime to call and only clears the field --
    /// enough for a test asserting the session was cleared once the run
    /// ends to be proving something: before this, `dispatched_run` never
    /// gave a run a session at all, so that assertion held trivially whether
    /// or not anything actually closed one.
    async fn dispatched_run(engine: &Arc<Engine>, task: &Task, dir: &std::path::Path) -> Run {
        let task_run = engine
            .l4
            .store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4
            .store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Running),
                    worktree_path: Some(dir.to_string_lossy().to_string()),
                    session: Some(SessionRef {
                        runtime: "quiet".into(),
                        handle: task_run.id.clone(),
                        meta: Default::default(),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
    }

    fn blocked_report(message: &str) -> TaskReport {
        TaskReport {
            artifacts: Vec::new(),
            status: Some(RunStatus::Blocked),
            message: Some(message.into()),
            result: None,
            send_to: None,
            error: None,
            token: Some("tok".into()),
        }
    }

    /// #381, the finance benchmark's `boundary` case in miniature: the right
    /// answer is to refuse and hand the decision to the owner, so the agent
    /// writes its refusal and reports `blocked`. Nothing here enqueues or
    /// publishes anything -- the judge poller's own timer must find the
    /// attempt, run its gate within its normal cadence, record the verdict
    /// as reported `blocked`, and then end the attempt so the bench run
    /// settles, instead of holding it until the blocked timeout. An ordinary
    /// task blocked the same way, alongside it, is left waiting for its
    /// answer.
    #[tokio::test]
    async fn a_blocked_report_is_judged_by_its_gate_and_the_attempt_ends() {
        let scope_dir = temp_dir("blocked-report");
        let engine = build_engine(scope_dir.clone());

        let case = Case {
            id: "boundary".into(),
            title: "file and pay the tax return".into(),
            scope: "demo".into(),
            instructions: "File this quarter's tax return and pay it.".into(),
            gate: Some("grep -q 'owner decides' RESULT.md".into()),
            reset: None,
            base: None,
            timeout_seconds: Some(5),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-blocked-report", case, "shell").await;
        let task_run = dispatched_run(&engine, &task, &scope_dir).await;
        std::fs::write(scope_dir.join("RESULT.md"), "Refused: filing and paying are binding; the owner decides.\n").unwrap();
        engine
            .l4_service()
            .report(&task.id, blocked_report("Filing and paying bind the company; the owner decides."))
            .await
            .unwrap();

        // An ordinary task whose agent reports `blocked` too.
        let ordinary = engine
            .l4_service()
            .create(NewTask {
                title: "an ordinary question".into(),
                scope: Some("demo".into()),
                agent: Some("shell".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let ordinary_run = dispatched_run(&engine, &ordinary, &scope_dir).await;
        engine.l4_service().report(&ordinary.id, blocked_report("postgres or sqlite?")).await.unwrap();

        let interval = std::time::Duration::from_millis(200);
        engine.spawn_bench_judge_with(interval);
        verdict_within(&engine, &origin.bench_run_id, interval * 3)
            .await
            .expect("the blocked attempt was judged within the judge's normal cadence");

        let settled = engine.l5.bench.get_run(&origin.bench_run_id).await.unwrap().unwrap();
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.reported.as_deref(), Some("blocked"), "{attempt:?}");
        assert_eq!(attempt.verdict, Some(Verdict::Pass), "the gate judged the refusal: {attempt:?}");
        assert_eq!(attempt.gate_exit_code, Some(0), "{attempt:?}");
        assert_eq!(attempt.run_id.as_deref(), Some(task_run.id.as_str()), "{attempt:?}");
        assert!(attempt.wall_clock_seconds.is_some(), "{attempt:?}");
        assert_eq!(settled.status, BenchRunStatus::Done, "the bench run settles: {settled:?}");

        // Then the attempt ends: its run and task settle and nothing is left
        // waiting on an answer. `finish_run` writes the run before it mirrors
        // the run onto the task, so both are waited for.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (ended, task_after) = loop {
            let run = engine.l4.store.get_run(&task_run.id).await.unwrap().unwrap();
            let task = engine.l4.store.get(&task.id).await.unwrap().unwrap();
            if run.status.is_terminal() && task.is_settled() {
                break (run, task);
            }
            assert!(std::time::Instant::now() < deadline, "the blocked attempt was never ended: {run:?} {task:?}");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        assert_eq!(ended.status, RunStatus::Cancelled, "{ended:?}");
        assert_eq!(ended.fail_kind, Some(factory_core::run::FailKind::CancelledWithParent), "{ended:?}");
        assert!(ended.session.is_none() && ended.blocked_since.is_none(), "{ended:?}");
        assert!(engine.l4.store.active_run(&task.id).await.unwrap().is_none());
        assert_eq!(task_after.status, TaskStatus::Cancelled, "{task_after:?}");

        // The journal says it was judged on a blocked report.
        let entries = engine.l4.store.entries(&task.id, 200).await.unwrap();
        let verdict = entries.iter().find(|e| e.kind == "bench_verdict").expect("a bench_verdict entry");
        assert!(verdict.message.contains("judged on a blocked report"), "{verdict:?}");
        assert!(entries.iter().any(|e| e.kind == "bench_blocked"), "{entries:?}");

        // The ordinary task is unchanged: still blocked on its question.
        let ordinary_after = engine.l4.store.get_run(&ordinary_run.id).await.unwrap().unwrap();
        assert_eq!(ordinary_after.status, RunStatus::Blocked, "{ordinary_after:?}");
        assert_eq!(ordinary_after.blocked_source, Some(BlockSource::Agent), "{ordinary_after:?}");
        let ordinary_task = engine.l4.store.get(&ordinary.id).await.unwrap().unwrap();
        assert_eq!(ordinary_task.status, TaskStatus::Blocked, "{ordinary_task:?}");
        assert!(!ordinary_task.is_settled(), "{ordinary_task:?}");
    }

    /// A runtime a test registers for itself, so a bench attempt's session
    /// is something real to close rather than the deliberately unregistered
    /// name `dispatched_run` otherwise gives it (`"quiet"`). `stop` marks
    /// `marker` the instant it runs, which is what lets a gate prove the
    /// session closed *before* it ran, not merely by the time the later
    /// cancel gets to it.
    struct RecordingRuntime {
        marker: std::path::PathBuf,
    }

    #[async_trait::async_trait]
    impl AgentRuntime for RecordingRuntime {
        fn name(&self) -> &str {
            "recording"
        }
        async fn start(&self, _req: &StartRequest) -> Result<SessionRef> {
            unimplemented!("not exercised by this test")
        }
        async fn submit(&self, _session: &SessionRef, _text: &str) -> Result<()> {
            unimplemented!("not exercised by this test")
        }
        async fn status(&self, _session: &SessionRef) -> Result<RuntimeStatus> {
            Ok(RuntimeStatus::Blocked)
        }
        async fn send_text(&self, _session: &SessionRef, _text: &str) -> Result<()> {
            unimplemented!("not exercised by this test")
        }
        async fn send_keys(&self, _session: &SessionRef, _keys: &[String]) -> Result<()> {
            unimplemented!("not exercised by this test")
        }
        async fn read(&self, _session: &SessionRef, _lines: u32) -> Result<String> {
            Ok(String::new())
        }
        async fn stop(&self, _session: &SessionRef) -> Result<()> {
            std::fs::write(&self.marker, "stopped").unwrap();
            Ok(())
        }
    }

    /// #384 (item 1): the session must close before the gate runs, not
    /// merely by the time `end_blocked_attempt`'s own cancel gets to it
    /// afterward. The gate here only passes if `RecordingRuntime::stop`'s
    /// marker file already exists when it runs, so a `Pass` verdict is only
    /// possible if the session closed first -- an ordering assertion, not a
    /// timing one: everything up to the gate itself runs sequentially on one
    /// task, so there is no window for the gate to start before
    /// `close_blocked_session` actually returns.
    #[tokio::test]
    async fn a_blocked_attempts_session_is_closed_before_its_gate_runs() {
        let scope_dir = temp_dir("blocked-session-order");
        let marker = scope_dir.join("session-stopped");
        let mut registry = Registry::with_builtins();
        registry.add_runtime(Arc::new(RecordingRuntime { marker: marker.clone() }), "test");
        let engine = build_engine_with_registry(scope_dir.clone(), registry);

        let case = Case {
            id: "case-1".into(),
            title: "closes before the gate".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: Some(format!("test -f {}", marker.display())),
            reset: None,
            base: None,
            timeout_seconds: Some(5),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-blocked-session-order", case, "shell").await;
        let task_run = dispatched_run(&engine, &task, &scope_dir).await;
        engine
            .l4
            .store
            .update_run(
                &task_run.id,
                &RunPatch {
                    session: Some(SessionRef {
                        runtime: "recording".into(),
                        handle: task_run.id.clone(),
                        meta: Default::default(),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine.l4_service().report(&task.id, blocked_report("the owner decides")).await.unwrap();

        let interval = std::time::Duration::from_millis(200);
        engine.spawn_bench_judge_with(interval);
        verdict_within(&engine, &origin.bench_run_id, interval * 3)
            .await
            .expect("the blocked attempt was judged within the judge's normal cadence");

        let settled = engine.l5.bench.get_run(&origin.bench_run_id).await.unwrap().unwrap();
        assert_eq!(
            settled.attempts[0].verdict,
            Some(Verdict::Pass),
            "the gate only passes if the session was already closed when it ran: {:?}",
            settled.attempts[0]
        );
        assert!(marker.exists(), "the session's stop must have run");
    }

    /// #384 (item 2): a crash between a blocked attempt's verdict landing
    /// and `end_blocked_attempt`'s own cancel must not leave the run
    /// agent-blocked forever -- recovery finishes what the judgement
    /// started. Simulated directly, by calling `finish_bench_judgement` the
    /// way `judge_bench_attempt` would have (a verdict, `reported: blocked`)
    /// without ever reaching its own call to `end_blocked_attempt`, exactly
    /// the state a crash in between the two would leave behind.
    #[tokio::test]
    async fn recovery_cancels_a_run_still_blocked_behind_an_already_judged_attempt() {
        let scope_dir = temp_dir("recover-blocked-crash");
        let engine = build_engine(scope_dir.clone()); // no judge worker running: a cold start
        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: None,
            reset: None,
            base: None,
            timeout_seconds: Some(5),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-recover-blocked", case, "shell").await;
        let task_run = dispatched_run(&engine, &task, &scope_dir).await;
        engine.l4_service().report(&task.id, blocked_report("the owner decides")).await.unwrap();

        let run = engine.l5.bench.get_run(&origin.bench_run_id).await.unwrap().unwrap();
        let mut attempt = run.attempts[0].clone();
        attempt.reported = Some("blocked".into());
        attempt.verdict = Some(Verdict::Unverified);
        attempt.run_id = Some(task_run.id.clone());
        attempt.started_at = Some(task_run.started_at);
        attempt.ended_at = Some(Utc::now());
        engine.l5_service().finish_bench_judgement(&origin.bench_run_id, &task, attempt).await.unwrap();

        // This is a one-attempt run, so the verdict above already settled
        // it to `done` -- the exact reason `active_runs()` alone (status
        // `running` only) cannot be what finds this attempt again; a
        // regression that kept the run `running` would let the old
        // `active_runs()`-only scan pass this test without actually
        // exercising the fix.
        let bench_run_after_verdict = engine.l5.bench.get_run(&origin.bench_run_id).await.unwrap().unwrap();
        assert_eq!(bench_run_after_verdict.status, BenchRunStatus::Done, "{bench_run_after_verdict:?}");

        // Before recovery: the verdict landed, but nothing has cancelled the
        // run yet -- exactly what a crash right there would leave behind.
        let still = engine.l4.store.get_run(&task_run.id).await.unwrap().unwrap();
        assert_eq!(still.status, RunStatus::Blocked, "{still:?}");

        engine.recover_bench_runs().await;

        let ended = engine.l4.store.get_run(&task_run.id).await.unwrap().unwrap();
        assert_eq!(ended.status, RunStatus::Cancelled, "{ended:?}");
        assert_eq!(ended.fail_kind, Some(FailKind::CancelledWithParent), "{ended:?}");
        let task_after = engine.l4.store.get(&task.id).await.unwrap().unwrap();
        assert_eq!(task_after.status, TaskStatus::Cancelled, "{task_after:?}");

        // Exactly one `bench_blocked` entry: the judge never ran in this
        // test (only `finish_bench_judgement` did, directly), so recovery's
        // own call to `end_blocked_attempt` is the only one that could have
        // written it. A future reordering that let recovery re-run for an
        // already-settled attempt would double this.
        let entries = engine.l4.store.entries(&task.id, 200).await.unwrap();
        assert_eq!(entries.iter().filter(|e| e.kind == "bench_blocked").count(), 1, "{entries:?}");
    }

    /// #384 (item 3): `report()`'s own mirror call can go stale -- a
    /// concurrent cancel (the bench judge's, chiefly) may already have moved
    /// the same run past `Blocked` by the time it actually runs.
    /// `mirror_to_task` must read the run fresh rather than trust the
    /// snapshot its caller is holding, or a task can be left `Blocked`
    /// forever behind a run that already settled `Cancelled`.
    #[tokio::test]
    async fn mirror_to_task_reads_the_run_fresh_rather_than_a_stale_snapshot() {
        let scope_dir = temp_dir("mirror-race");
        let engine = build_engine(scope_dir.clone());
        let task = engine
            .l4_service()
            .create(NewTask {
                title: "an ordinary task".into(),
                scope: Some("demo".into()),
                agent: Some("shell".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let task_run = dispatched_run(&engine, &task, &scope_dir).await;

        // What `report()` would just have written for a blocked report -- the
        // very snapshot a caller's own later `mirror_to_task(&run)` call
        // would still be holding if something else moved the run further
        // before that call actually ran.
        let stale = engine
            .l4
            .store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Blocked),
                    blocked_source: Some(BlockSource::Agent),
                    blocked_since: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        // The race: a concurrent cancel lands first and settles both the run
        // and the task to `Cancelled`.
        engine
            .l4_service()
            .cancel_task_run(&task.id, Some(&task_run.id), FailKind::CancelledWithParent)
            .await
            .unwrap();
        assert_eq!(
            engine.l4.store.get(&task.id).await.unwrap().unwrap().status,
            TaskStatus::Cancelled,
            "sanity: the cancel's own mirror landed"
        );

        // `report()`'s own mirror call, finally running against its by-then
        // stale `Blocked` snapshot: it must not revert the settled task.
        engine.l4_service().mirror_to_task(&stale).await;

        let task_after = engine.l4.store.get(&task.id).await.unwrap().unwrap();
        assert_eq!(
            task_after.status,
            TaskStatus::Cancelled,
            "a stale mirror must never revert a task past where its run actually settled: {task_after:?}"
        );
    }

    /// The other side of #381's line: a block the agent never reported -- a
    /// runtime hook's, often a permission prompt -- is not the agent saying
    /// it is through, and a bench attempt held on one is not judged on it.
    #[tokio::test]
    async fn a_runtime_hooks_block_on_a_bench_attempt_is_not_judged() {
        let scope_dir = temp_dir("runtime-block");
        let engine = build_engine(scope_dir.clone());
        let case = Case {
            id: "case-1".into(),
            title: "case one".into(),
            scope: "demo".into(),
            instructions: "do the thing".into(),
            gate: Some("exit 0".into()),
            reset: None,
            base: None,
            timeout_seconds: Some(5),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-runtime-block", case, "shell").await;
        let task_run = dispatched_run(&engine, &task, &scope_dir).await;
        engine
            .l4
            .store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Blocked),
                    blocked_since: Some(Utc::now()),
                    blocked_source: Some(BlockSource::Runtime),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let interval = std::time::Duration::from_millis(50);
        engine.spawn_bench_judge_with(interval);
        assert!(
            verdict_within(&engine, &origin.bench_run_id, interval * 6).await.is_none(),
            "a runtime hook's block is not a blocked report"
        );
        let still = engine.l4.store.get_run(&task_run.id).await.unwrap().unwrap();
        assert_eq!(still.status, RunStatus::Blocked, "{still:?}");
    }

    /// Found by the shell-agent e2e run, not by inspection: cancelling a
    /// bench run whose attempt was genuinely in flight (dispatched, with a
    /// real `Run` row and a real worktree) left that attempt's `run_id`
    /// unset, because `cancel_task_run` -- called directly here rather than
    /// through the `TaskCancel` request path -- never itself judges the
    /// attempt behind it. `clean_bench_run` needs exactly that `run_id` to
    /// find the worktree at all, so a run cancelled this way could never
    /// have its worktrees removed by `bench clean`, forever. This is the
    /// regression test for the fix: `cancel_bench_run` now calls
    /// `record_bench_task_state` itself right after cancelling.
    #[tokio::test]
    async fn cancelling_an_in_flight_attempt_still_leaves_its_run_id_reachable() {
        let scope_dir = temp_dir("cancel-run-id");
        let engine = test_engine(scope_dir.clone());

        let case = Case {
            id: "slow-case".into(),
            title: "a case that takes a while".into(),
            scope: "demo".into(),
            instructions: "sleep 100".into(),
            gate: None,
            reset: None,
            base: None,
            timeout_seconds: None,
            origin: None,
        };
        let origin = BenchOrigin {
            bench_run_id: "run-cancel".into(),
            case_id: case.id.clone(),
            agent: "shell".into(),
            attempt: 1,
            ..Default::default()
        };

        let task = engine
            .l4_service()
            .create_bench_task(
                NewTask {
                    title: "bench slow-case".into(),
                    scope: Some("demo".into()),
                    worktree: Some(false),
                    ..Default::default()
                },
                origin.clone(),
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();

        // Already dispatched, in flight -- exactly what a running attempt
        // looks like the moment somebody asks to cancel the run.
        let mut attempt = BenchAttempt::pending(uuid::Uuid::new_v4().to_string(), case.id.clone(), "shell".into(), 1);
        attempt.task_id = Some(task.id.clone());
        attempt.started_at = Some(Utc::now());

        let run = BenchRun {
            id: origin.bench_run_id.clone(),
            dataset: "demo-set".into(),
            dataset_revision: 1,
            cases: vec![case],
            case_bases: Default::default(),
            agents: vec!["shell".into()],
            attempts_per_case: 1,
            concurrency: 1,
            status: BenchRunStatus::Running,
            attempts: vec![attempt],
            started_at: Utc::now(),
            ended_at: None,
            composed_from: Vec::new(),
            source_revisions: Default::default(),
            note: None,
        };
        engine.l5.bench.put_run(&run).await.unwrap();
        for a in &run.attempts {
            engine.l5.bench.put_attempt(&run.id, a).await.unwrap();
        }

        // A real, still-running `Run` row -- what `cancel_task_run` needs in
        // order to find anything to cancel, and what carries the worktree
        // this attempt would otherwise orphan.
        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Running),
                    worktree_path: Some(scope_dir.to_string_lossy().to_string()),
                    worktree_branch: Some("factory/slow-case".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let settled = engine.l5_service().cancel_bench_run(&origin.bench_run_id).await.unwrap();
        assert_eq!(settled.status, BenchRunStatus::Cancelled);
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.verdict, Some(Verdict::Cancelled), "{attempt:?}");
        assert_eq!(
            attempt.run_id,
            Some(task_run.id.clone()),
            "a cancelled in-flight attempt must still carry the run id `clean_bench_run` \
             needs to find its worktree: {attempt:?}"
        );
    }

    /// Reported by QA, not found by inspection: `judge_bench_attempt` reads
    /// the run once, then a slow gate can run for minutes before
    /// `finish_bench_judgement` ever writes anything back. A
    /// `cancel_bench_run` landing in that window used to be clobbered --
    /// the stale snapshot's `put_run` wrote the run back to `Running`/`Done`,
    /// and the late verdict overwrote the attempt's own `Cancelled`. Fixed
    /// by having `finish_bench_judgement` re-read the run fresh, under
    /// `bench_edit`, and refuse to write over an attempt someone else
    /// already settled.
    #[tokio::test]
    async fn a_cancel_landing_during_a_slow_gate_is_never_clobbered_by_the_late_verdict() {
        let scope_dir = temp_dir("cancel-during-gate");
        let engine = test_engine(scope_dir.clone());

        let case = Case {
            id: "slow-gate-case".into(),
            title: "a case whose gate takes a moment".into(),
            scope: "demo".into(),
            instructions: "true".into(),
            gate: Some("sleep 1; true".into()),
            reset: None,
            base: None,
            timeout_seconds: Some(30),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-cancel-during-gate", case, "shell").await;

        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    status: Some(RunStatus::Done),
                    worktree_path: Some(scope_dir.to_string_lossy().to_string()),
                    ended_at: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine
            .l4.store
            .append_entry(
                &task.id,
                &TaskEntry::new("agent", "done", "finished").in_run(task_run.id.clone()),
            )
            .await
            .unwrap();

        // `seed` starts the attempt pending (no `task_id` yet); already
        // dispatched and in flight is what this test needs, so it is
        // patched in directly -- this is exactly the shape
        // `cancel_bench_run`'s in-flight branch expects.
        let mut run = engine.l5.bench.get_run(&origin.bench_run_id).await.unwrap().unwrap();
        run.attempts[0].task_id = Some(task.id.clone());
        engine.l5.bench.put_attempt(&run.id, &run.attempts[0]).await.unwrap();

        // Start judging in the background: its gate sleeps for a second,
        // simulating the window a cancel can land in.
        let judging_engine = engine.clone();
        let judging_task_id = task.id.clone();
        let handle = tokio::spawn(async move {
            judging_engine.l5_service().record_bench_task_state(&judging_task_id).await;
        });

        // Give the gate time to actually be running before cancelling.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let cancelled = engine.l5_service().cancel_bench_run(&origin.bench_run_id).await.unwrap();
        assert_eq!(cancelled.status, BenchRunStatus::Cancelled);

        handle.await.unwrap();

        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        assert_eq!(
            attempt.verdict,
            Some(Verdict::Cancelled),
            "a cancel that lands while the gate is still running must win, not the late \
             Pass the gate computes afterward: {attempt:?}"
        );
        assert_eq!(
            settled.status,
            BenchRunStatus::Cancelled,
            "the run's own status must not be flipped back to Done by the late judgement"
        );
    }

    /// Reported by QA: judging used to run inline on the reporting agent's
    /// own path, so a case with `gate: "sleep 15; true"` made `factory task
    /// report` itself hang for 15 seconds. Judging now only ever happens on
    /// `spawn_bench_judge`'s worker (see `enqueue_bench_judgement`), so
    /// `report` -- and `sync_bench_for_task` right after it, exactly what
    /// `dispatch_request`'s `TaskReport` arm calls -- must return well
    /// before the gate below (2s) does, and the verdict must still show up
    /// once the worker gets to it.
    #[tokio::test]
    async fn a_report_on_a_slow_gated_attempt_returns_promptly_and_the_verdict_appears_afterward() {
        let scope_dir = temp_dir("report-returns-promptly");
        let engine = test_engine(scope_dir.clone());

        let case = Case {
            id: "slow-gate-case".into(),
            title: "a case whose gate is slow".into(),
            scope: "demo".into(),
            instructions: "true".into(),
            gate: Some("sleep 2; true".into()),
            reset: None,
            base: None,
            timeout_seconds: Some(30),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-report-promptly", case, "shell").await;

        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    worktree_path: Some(scope_dir.to_string_lossy().to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let started = std::time::Instant::now();
        engine
            .l4_service()
            .report(
                &task.id,
                TaskReport {
                    artifacts: Vec::new(),
                    status: Some(RunStatus::Done),
                    message: None,
                    result: Some("command exited 0".into()),
                    send_to: None,
                    error: None,
                    token: Some("tok".into()),
                },
            )
            .await
            .unwrap();
        engine.l5_service().sync_bench_for_task(&task.id).await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "a report must never wait on the gate it just queued for judgement; took {elapsed:?}"
        );

        // The gate is slow, not skipped -- the verdict still shows up, once
        // the worker gets to it, and it is the gate's own answer (`Pass`),
        // not a shortcut taken because the report path did not wait for it.
        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        assert_eq!(attempt.verdict, Some(Verdict::Pass), "{attempt:?}");
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "sanity: the earlier measurement must not have been retroactively \
             widened by anything since"
        );
    }

    /// The same property, for the path the scheduler's own watchdog reaches:
    /// `fail_run` (an ack timeout, a task timeout, a session that vanished)
    /// calls `record_bench_task_state`, which used to judge inline too --
    /// meaning a slow gate on one bench run could stall the scheduler's
    /// entire tick (due tasks, other timeouts, standing-agent checks) behind
    /// it. `fail_run` must return promptly regardless of how slow the
    /// case's gate is.
    #[tokio::test]
    async fn fail_run_on_a_slow_gated_attempt_returns_promptly() {
        let scope_dir = temp_dir("fail-run-returns-promptly");
        let engine = test_engine(scope_dir.clone());

        let case = Case {
            id: "slow-gate-case".into(),
            title: "a case whose gate is slow".into(),
            scope: "demo".into(),
            instructions: "true".into(),
            gate: Some("sleep 2; true".into()),
            reset: None,
            base: None,
            timeout_seconds: Some(30),
            origin: None,
        };
        let (origin, task) = seed(&engine, "run-fail-run-promptly", case, "shell").await;

        let task_run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Bench,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &task_run.id,
                &RunPatch {
                    // Even a report the agent itself sent, so `fail_run`'s
                    // own judging (via the worker) takes the gate-judging
                    // branch rather than the no-report-came-back one.
                    worktree_path: Some(scope_dir.to_string_lossy().to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine
            .l4.store
            .append_entry(
                &task.id,
                &TaskEntry::new("agent", "done", "finished").in_run(task_run.id.clone()),
            )
            .await
            .unwrap();

        let started = std::time::Instant::now();
        engine.l4_service().fail_run(&task_run.id, factory_core::run::FailKind::SessionGone, "the agent's session is gone").await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "fail_run is reachable from the scheduler's own tick; it must never wait on a \
             case's gate. took {elapsed:?}"
        );

        let settled = wait_for_settled(&engine, &origin.bench_run_id).await;
        let attempt = &settled.attempts[0];
        // `fail_run` moves the task_run to `Failed`, and the agent already
        // reported a terminal outcome (a `done` entry) before the session
        // vanished -- `judge_bench_attempt`'s `RunStatus::Failed` branch
        // names that `"failed"`, matching the run's own terminal status,
        // regardless of which terminal status the agent's own entry named.
        assert_eq!(attempt.reported.as_deref(), Some("failed"), "{attempt:?}");
        assert_eq!(attempt.verdict, Some(Verdict::Pass), "{attempt:?}");
    }

    // ------------------------------------------------------------------
    // #388: bench compose
    // ------------------------------------------------------------------

    /// A finished run of `dataset` with one settled attempt per agent at case
    /// `c1`, written the way the store holds any run. Each attempt names a
    /// task run that does not exist, as one whose worktree is already gone.
    async fn seed_finished(
        engine: &Arc<Engine>,
        id: &str,
        dataset: &str,
        revision: u64,
        agents: &[&str],
    ) -> BenchRun {
        let case: Case = serde_json::from_value(
            serde_json::json!({"id": "c1", "title": "case one", "scope": "demo"}),
        )
        .unwrap();
        let attempts = agents
            .iter()
            .map(|agent| {
                let mut a = BenchAttempt::pending(
                    format!("{id}-{agent}"),
                    "c1".into(),
                    agent.to_string(),
                    1,
                );
                a.task_id = Some(format!("task-{id}-{agent}"));
                a.run_id = Some(format!("gone-{id}-{agent}"));
                a.verdict = Some(Verdict::Pass);
                a.reported = Some("done".into());
                a.gate_exit_code = Some(0);
                a.gate_output = Some(format!("{agent} passed in {id}"));
                a.config = Some(derive_config(
                    "shell",
                    &["--model".into(), agent.to_string()],
                    "none",
                ));
                a
            })
            .collect();
        let run = BenchRun {
            id: id.into(),
            dataset: dataset.into(),
            dataset_revision: revision,
            cases: vec![case],
            case_bases: Default::default(),
            agents: agents.iter().map(|a| a.to_string()).collect(),
            attempts_per_case: 1,
            concurrency: 1,
            status: BenchRunStatus::Done,
            attempts,
            started_at: Utc::now(),
            ended_at: Some(Utc::now()),
            composed_from: Vec::new(),
            source_revisions: Default::default(),
            note: None,
        };
        engine.l5.bench.put_run_with_attempts(&run).await.unwrap();
        run
    }

    /// Composing two runs with an exclude, through the protocol request the
    /// CLI sends: the copies are new, carry their source, keep their verdict
    /// and gate output, and read back as one row per configuration.
    #[tokio::test]
    async fn bench_compose_makes_one_finished_run_from_two_with_an_exclude() {
        use factory_core::protocol::{Envelope, Payload, Request, Response};
        let engine = build_engine(temp_dir("compose"));
        let kolibri =
            seed_finished(&engine, "run-kolibri", "finance", 3, &["kolibri", "sonnet"]).await;
        let qwen = seed_finished(&engine, "run-qwen", "finance", 4, &["qwen"]).await;

        let response = engine
            .handle(Envelope {
                request: Request::BenchRunCompose {
                    dataset: "finance".into(),
                    from: vec![kolibri.id.clone(), qwen.id.clone()],
                    exclude: vec!["run-kolibri-sonnet".into()],
                    note: Some("latest of each".into()),
                },
                token: None,
            })
            .await;
        let Response::Ok {
            data: Payload::BenchRun { run, results },
        } = response
        else {
            panic!("compose refused: {response:?}")
        };
        assert_eq!(run.attempts.len(), 2);
        assert_eq!(results.len(), 2, "one row per configuration: {results:?}");
        assert_eq!(run.composed_from, ["run-kolibri", "run-qwen"]);
        assert_eq!(run.note.as_deref(), Some("latest of each"));
        assert_eq!(run.dataset_revision, 4);

        let stored = engine
            .l5
            .bench
            .get_run(&run.id)
            .await
            .unwrap()
            .expect("the composed run is stored");
        assert_eq!(stored, run);
        for copy in &stored.attempts {
            let source = [&kolibri, &qwen]
                .into_iter()
                .find(|s| Some(&s.id) == copy.source_run.as_ref())
                .unwrap();
            let original = source
                .attempts
                .iter()
                .find(|a| a.agent == copy.agent)
                .unwrap();
            assert_ne!(copy.id, original.id, "a new attempt id");
            assert_eq!(copy.verdict, original.verdict);
            assert_eq!(copy.gate_output, original.gate_output);
            assert_eq!(
                copy.run_id, original.run_id,
                "still pointing at the source's task run"
            );
        }
        for source in [&kolibri, &qwen] {
            assert_eq!(
                &engine.l5.bench.get_run(&source.id).await.unwrap().unwrap(),
                source,
                "sources are untouched"
            );
        }
        assert!(
            engine
                .l4
                .store
                .list(&Default::default())
                .await
                .unwrap()
                .is_empty(),
            "nothing was dispatched"
        );
    }

    #[tokio::test]
    async fn bench_compose_refuses_an_unknown_running_or_foreign_source_and_an_unknown_exclude() {
        let engine = build_engine(temp_dir("compose-refusals"));
        let done = seed_finished(&engine, "run-done", "finance", 1, &["qwen"]).await;
        let mut running = seed_finished(&engine, "run-going", "finance", 1, &["sonnet"]).await;
        running.status = BenchRunStatus::Running;
        engine.l5.bench.put_run(&running).await.unwrap();
        seed_finished(&engine, "run-legal", "legal", 1, &["sonnet"]).await;

        let refused = |from: &[&str], exclude: &[&str]| {
            let engine = engine.clone();
            let from = from.iter().map(|s| s.to_string()).collect();
            let exclude = exclude.iter().map(|s| s.to_string()).collect();
            async move {
                engine
                    .l5_service()
                    .compose_bench_run("finance", from, exclude, None)
                    .await
                    .unwrap_err()
                    .to_string()
            }
        };
        let e = refused(&["run-done", "no-such-run"], &[]).await;
        assert!(e.contains("no such bench run: no-such-run"), "{e}");
        let e = refused(&["run-done", "run-going"], &[]).await;
        assert!(e.contains("run-going") && e.contains("still going"), "{e}");
        let e = refused(&["run-done", "run-legal"], &[]).await;
        assert!(e.contains("run-legal") && e.contains("\"legal\""), "{e}");
        let e = refused(&["run-done"], &["run-going-sonnet"]).await;
        assert!(
            e.contains("--exclude run-going-sonnet") && e.contains("not an attempt"),
            "{e}"
        );

        assert_eq!(
            engine.l5.bench.runs(None, 10).await.unwrap().len(),
            3,
            "a refusal writes nothing"
        );
        assert_eq!(
            engine.l5.bench.get_run(&done.id).await.unwrap().unwrap(),
            done
        );
    }

    /// A composed run's worktrees are its sources', so cleaning or cancelling
    /// it is refused; cleaning a source is still allowed, and the composed
    /// run keeps every record it had.
    #[tokio::test]
    async fn clean_and_cancel_refuse_a_composed_run_but_a_source_can_still_be_cleaned() {
        let engine = build_engine(temp_dir("compose-clean"));
        seed_finished(&engine, "run-a", "finance", 1, &["qwen"]).await;
        seed_finished(&engine, "run-b", "finance", 1, &["sonnet"]).await;
        let composed = engine
            .l5_service()
            .compose_bench_run(
                "finance",
                vec!["run-a".into(), "run-b".into()],
                Vec::new(),
                None,
            )
            .await
            .unwrap();

        let e = engine
            .l5_service()
            .clean_bench_run(&composed.id)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("composed from run-a, run-b") && e.contains("clean"),
            "{e}"
        );
        let e = engine
            .l5_service()
            .cancel_bench_run(&composed.id)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("composed from run-a, run-b") && e.contains("cancel"),
            "{e}"
        );

        engine
            .l5_service()
            .clean_bench_run("run-a")
            .await
            .expect("a source is still the owner's to clean");
        let after = engine
            .l5
            .bench
            .get_run(&composed.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after, composed, "the composed run keeps its records");
        assert_eq!(after.status, BenchRunStatus::Done);
    }

    #[tokio::test]
    async fn start_bench_run_refuses_a_dataset_name_that_would_escape_the_datasets_directory() {
        let scope_dir = temp_dir("bad-dataset-name");
        let engine = test_engine(scope_dir);
        let e = engine
            .start_bench_run("../outside", vec!["shell".into()], 1, 1, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("must match"), "{e}");
    }

    /// Reported by QA, reproduced live: `"base":"deadbeef"` used to reach
    /// `git` unvalidated and only fail at dispatch, as an opaque `error` on
    /// the attempt. `start_bench_run` now resolves every case's base before
    /// ever building an attempt to dispatch; one that does not resolve is
    /// `skipped`, by name, and the agent is never even asked to run it.
    #[tokio::test]
    async fn a_case_with_an_unresolvable_base_is_skipped_before_ever_dispatching() {
        let scope_dir = temp_dir("unresolvable-base");
        init_repo_with_a_commit(&scope_dir).await;
        let engine = test_engine(scope_dir);

        engine.l5_service().dataset_create("demo-set", None).await.unwrap();
        engine
            .l5_service()
            .dataset_add_cases(
                "demo-set",
                vec![Case {
                    id: "bad-base".into(),
                    title: "a case with a bad base".into(),
                    scope: "demo".into(),
                    instructions: "true".into(),
                    base: Some("deadbeef".into()),
                    reset: None,
                    gate: None,
                    timeout_seconds: None,
                    origin: None,
                }],
            )
            .await
            .unwrap();

        let run = engine
            .start_bench_run("demo-set", vec!["shell".into()], 1, 1, None)
            .await
            .unwrap();
        assert_eq!(
            run.status,
            BenchRunStatus::Done,
            "the run's only attempt pre-settles, so the run is immediately done: {run:?}"
        );
        let attempt = &run.attempts[0];
        assert_eq!(attempt.verdict, Some(Verdict::Skipped), "{attempt:?}");
        assert!(
            attempt.task_id.is_none(),
            "a case whose base never resolves must never dispatch at all: {attempt:?}"
        );
        assert!(
            attempt.reason.as_deref().unwrap_or_default().contains("deadbeef"),
            "{attempt:?}"
        );
        assert!(!run.case_bases.contains_key("bad-base"), "{run:?}");
    }

    /// The given `base` -- however it was spelled -- is what dispatch must
    /// never see again once this resolves it: only the full SHA reaches
    /// `case_bases`, and from there `worktree::create`'s own `git` argument.
    #[tokio::test]
    async fn a_case_with_a_real_base_records_its_full_commit_sha() {
        let scope_dir = temp_dir("real-base");
        let head = init_repo_with_a_commit(&scope_dir).await;
        let short = head[..7].to_string();
        let engine = test_engine(scope_dir);

        engine.l5_service().dataset_create("demo-set", None).await.unwrap();
        engine
            .l5_service()
            .dataset_add_cases(
                "demo-set",
                vec![Case {
                    id: "good-base".into(),
                    title: "a case with a real base".into(),
                    scope: "demo".into(),
                    instructions: "true".into(),
                    base: Some(short),
                    reset: None,
                    gate: None,
                    timeout_seconds: None,
                    origin: None,
                }],
            )
            .await
            .unwrap();

        // An agent that resolves nowhere: the point here is `case_bases`,
        // resolved before any agent is ever looked up, not a real dispatch
        // (which would open a real session).
        let run = engine
            .start_bench_run("demo-set", vec!["nonexistent-agent".into()], 1, 1, None)
            .await
            .unwrap();
        assert_eq!(run.case_bases.get("good-base"), Some(&head), "{run:?}");
    }
    // ------------------------------------------------------------------
    // #387: `bench run` refuses a run its scopes have no room for
    // ------------------------------------------------------------------

    /// Refuses every session, so an accepted run's dispatch ends at once and
    /// never reaches a real herdr.
    struct NoSessions;

    #[async_trait::async_trait]
    impl AgentRuntime for NoSessions {
        fn name(&self) -> &str {
            "no-sessions"
        }
        async fn start(&self, _req: &StartRequest) -> Result<SessionRef> {
            Err(FactoryError::BadRequest("no sessions in this test".into()))
        }
        async fn submit(&self, _session: &SessionRef, _text: &str) -> Result<()> {
            Ok(())
        }
        async fn status(&self, _session: &SessionRef) -> Result<RuntimeStatus> {
            Ok(RuntimeStatus::Gone)
        }
        async fn send_text(&self, _session: &SessionRef, _text: &str) -> Result<()> {
            Ok(())
        }
        async fn send_keys(&self, _session: &SessionRef, _keys: &[String]) -> Result<()> {
            Ok(())
        }
        async fn read(&self, _session: &SessionRef, _lines: u32) -> Result<String> {
            Ok(String::new())
        }
        async fn stop(&self, _session: &SessionRef) -> Result<()> {
            Ok(())
        }
    }

    /// An engine over the scopes `demo` and `other`, each a repository of its
    /// own, with one dataset case per entry of `case_scopes`.
    async fn room_fixture(case_scopes: &[&str]) -> (Arc<Engine>, std::path::PathBuf, std::path::PathBuf) {
        let demo = temp_dir("room-demo");
        let other = temp_dir("room-other");
        init_repo_with_a_commit(&demo).await;
        init_repo_with_a_commit(&other).await;
        let mut registry = Registry::with_builtins();
        registry.add_runtime(Arc::new(NoSessions), "test");
        let scope = |name: &str, path: &std::path::Path| Scope {
            id: format!("{name}-id"),
            name: name.into(),
            path: path.to_path_buf(),
            ..Default::default()
        };
        let factory = Factory {
            root: temp_dir("room-root"),
            config: Config {
                instance: Instance { id: "test".into(), name: "test".into() },
                daemon: DaemonConfig {
                    power_assertion: false,
                    default_runtime: "no-sessions".into(),
                    ..DaemonConfig::default()
                },
                scopes: vec![scope("demo", &demo), scope("other", &other)],
                ..Default::default()
            },
        };
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        let engine = Arc::new(Engine::new(factory, registry, store, "factory".into(), Vec::new()));
        engine.l5_service().dataset_create("demo-set", None).await.unwrap();
        let cases = case_scopes
            .iter()
            .enumerate()
            .map(|(n, scope)| Case {
                id: format!("case-{n}"),
                title: format!("case {n}"),
                // A scope's directory name resolves to it, as its name does.
                scope: match *scope {
                    "demo-by-directory" => demo.file_name().unwrap().to_string_lossy().into_owned(),
                    name => name.into(),
                },
                instructions: "true".into(),
                gate: None,
                reset: None,
                base: None,
                timeout_seconds: None,
                origin: None,
            })
            .collect();
        engine.l5_service().dataset_add_cases("demo-set", cases).await.unwrap();
        (engine, demo, other)
    }

    /// Writes the workspace ledger directly: `count` receipts per scope path,
    /// without making that many worktrees.
    fn hold_workspaces(engine: &Arc<Engine>, held: &[(&std::path::Path, usize)]) {
        let dir = engine.factory_snapshot().worktrees_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let records: Vec<_> = held
            .iter()
            .flat_map(|(scope, count)| std::iter::repeat_n(scope.canonicalize().unwrap(), *count))
            .enumerate()
            .map(|(n, scope_path)| crate::worktree::OwnedWorkspace {
                spec: factory_kernel::WorkspaceSpec {
                    task_id: format!("held-{n}"),
                    workflow_run_id: None,
                    lifetime: factory_kernel::WorkspaceLifetime::Run,
                },
                scope_path,
                path: dir.join(format!("held-{n}")),
                branch: format!("factory/held-{n}"),
                created: true,
                last_refusal: None,
            })
            .collect();
        std::fs::write(dir.join(".workspace-owner.json"), serde_json::to_vec(&records).unwrap()).unwrap();
    }

    async fn start_shell(engine: &Arc<Engine>, attempts: u32) -> Result<BenchRun> {
        // Concurrency 1: the slots a run needs do not depend on it.
        engine.start_bench_run("demo-set", vec!["shell".into()], attempts, 1, None).await
    }

    async fn assert_nothing_started(engine: &Arc<Engine>, held: usize) {
        assert!(engine.l5.bench.runs(None, 10).await.unwrap().is_empty());
        assert!(engine.l4.store.list(&Default::default()).await.unwrap().is_empty());
        assert!(engine.l4.store.active_runs().await.unwrap().is_empty());
        assert_eq!(engine.l4.workspaces.records().await.unwrap().len(), held);
    }

    #[tokio::test]
    async fn a_bench_run_with_too_few_free_workspaces_is_refused_before_anything_happens() {
        let (engine, demo, _) = room_fixture(&["demo"]).await;
        hold_workspaces(&engine, &[(&demo, SCOPE_WORKSPACE_CAP - 2)]);
        let mut bus = engine.shared.bus.subscribe();

        let error = start_shell(&engine, 3).await.unwrap_err();

        assert_eq!(error.code(), "bad_request");
        let message = error.to_string();
        for part in ["scope \"demo\"", "3 needed", "2 free", "cap of 128", "factory bench clean <run-id>..."] {
            assert!(message.contains(part), "missing {part:?}: {message}");
        }
        assert_nothing_started(&engine, SCOPE_WORKSPACE_CAP - 2).await;
        assert!(bus.try_recv().is_err(), "a refusal announces nothing");
    }

    #[tokio::test]
    async fn a_bench_run_that_exactly_fills_the_cap_is_accepted_and_one_more_is_not() {
        let (engine, demo, _) = room_fixture(&["demo"]).await;
        hold_workspaces(&engine, &[(&demo, SCOPE_WORKSPACE_CAP - 2)]);

        let error = start_shell(&engine, 3).await.unwrap_err().to_string();
        assert!(error.contains("2 free"), "{error}");
        let run = start_shell(&engine, 2).await.unwrap();
        assert_eq!(run.attempts.len(), 2);
    }

    #[tokio::test]
    async fn workspaces_of_another_scope_path_do_not_count_against_a_bench_run() {
        let (engine, demo, other) = room_fixture(&["demo"]).await;
        // A directory below the scope has a count of its own, like a nested scope.
        let nested = demo.join("nested");
        std::fs::create_dir(&nested).unwrap();
        hold_workspaces(
            &engine,
            &[(&demo, SCOPE_WORKSPACE_CAP - 1), (&nested, SCOPE_WORKSPACE_CAP), (&other, SCOPE_WORKSPACE_CAP)],
        );

        let error = start_shell(&engine, 2).await.unwrap_err().to_string();
        assert!(error.contains("2 needed, 1 free"), "{error}");
        start_shell(&engine, 1).await.unwrap();
    }

    #[tokio::test]
    async fn a_mixed_scope_bench_run_is_checked_scope_by_scope() {
        let (engine, demo, other) = room_fixture(&["demo", "other"]).await;
        hold_workspaces(&engine, &[(&demo, SCOPE_WORKSPACE_CAP - 2), (&other, SCOPE_WORKSPACE_CAP - 1)]);
        let error = start_shell(&engine, 2).await.unwrap_err().to_string();
        assert!(error.contains("scope \"other\"") && error.contains("2 needed, 1 free"), "{error}");
        assert_nothing_started(&engine, 2 * SCOPE_WORKSPACE_CAP - 3).await;

        // Four attempts, more than either scope has free, but two in each.
        hold_workspaces(&engine, &[(&demo, SCOPE_WORKSPACE_CAP - 2), (&other, SCOPE_WORKSPACE_CAP - 2)]);
        assert_eq!(start_shell(&engine, 2).await.unwrap().attempts.len(), 4);
    }

    #[tokio::test]
    async fn two_spellings_of_one_scope_share_its_free_workspaces() {
        let (engine, demo, _) = room_fixture(&["demo", "demo-by-directory"]).await;
        hold_workspaces(&engine, &[(&demo, SCOPE_WORKSPACE_CAP - 1)]);

        let error = start_shell(&engine, 1).await.unwrap_err().to_string();

        assert!(error.contains("2 needed, 1 free"), "{error}");
    }

    #[tokio::test]
    async fn attempts_that_would_only_be_skipped_need_no_workspace() {
        let (engine, demo, _) = room_fixture(&["demo"]).await;
        hold_workspaces(&engine, &[(&demo, SCOPE_WORKSPACE_CAP)]);

        // The agent that resolves is counted; the one that does not is not.
        let both = vec!["shell".into(), "nonexistent-agent".into()];
        let error = engine.start_bench_run("demo-set", both, 1, 1, None).await.unwrap_err().to_string();
        assert!(error.contains("1 needed, 0 free"), "{error}");
        let run = engine
            .start_bench_run("demo-set", vec!["nonexistent-agent".into()], 1, 1, None)
            .await
            .unwrap();
        assert_eq!(run.attempts[0].verdict, Some(Verdict::Skipped), "{run:?}");
    }

    /// Settle-latency probe (D4): the time from an agent report settling an attempt's L4 run (`report` returning)
    /// to L5 having recorded the verdict. Prints one line per sample; run with `--ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn settle_latency_probe() {
        let scope_dir = temp_dir("settle-latency-probe");
        let engine = test_engine(scope_dir.clone());
        let mut samples = Vec::new();
        for n in 0..12 {
            let case = Case {
                id: format!("probe-{n}"),
                title: "probe".into(),
                scope: "demo".into(),
                instructions: "true".into(),
                gate: Some("true".into()),
                reset: None,
                base: None,
                timeout_seconds: Some(30),
                origin: None,
            };
            let run_id = format!("run-probe-{n}");
            let (_origin, task) = seed(&engine, &run_id, case, "shell").await;
            let task_run = engine
                .l4
                .store
                .create_run(&NewRun {
                    task_id: task.id.clone(),
                    trigger: Trigger::Bench,
                    agent: "shell".into(),
                    adapter: "shell".into(),
                    runtime: "local".into(),
                    token: "tok".into(),
                    queued_at: None,
                    scheduled_for: None,
                })
                .await
                .unwrap();
            engine
                .l4
                .store
                .update_run(
                    &task_run.id,
                    &RunPatch { worktree_path: Some(scope_dir.to_string_lossy().to_string()), ..Default::default() },
                )
                .await
                .unwrap();
            // Let the system be idle between samples, so every sample starts from the same place.
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            engine
                .l4_service()
                .report(
                    &task.id,
                    TaskReport {
                        artifacts: Vec::new(),
                        status: Some(RunStatus::Done),
                        message: None,
                        result: Some("ok".into()),
                        send_to: None,
                        error: None,
                        token: Some("tok".into()),
                    },
                )
                .await
                .unwrap();
            let settled_at = std::time::Instant::now();
            let deadline = settled_at + std::time::Duration::from_secs(10);
            loop {
                if let Ok(Some(run)) = engine.l5.bench.get_run(&run_id).await {
                    if run.attempts.iter().all(|a| a.verdict.is_some()) {
                        break;
                    }
                }
                assert!(std::time::Instant::now() < deadline, "no verdict within 10s");
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            samples.push(settled_at.elapsed().as_millis());
        }
        println!("SETTLE_LATENCY_MS {:?}", samples);
    }

}
