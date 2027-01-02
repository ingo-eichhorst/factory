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
    agent_plans, changed_without_a_revision, derive_config, nothing_missing, plan_cells, tail_4kib,
    worktree_not_carried, BenchAddition, BenchAttempt, BenchOrigin, BenchPlan, BenchRun, BenchRunStatus, BenchStart,
    CellPlan, ConfigSnapshot, Verdict, WantedCell,
};
use factory_core::config::Sandbox;
use factory_core::dataset::{Case, Dataset};
use factory_core::error::{FactoryError, Result};
use factory_core::event::Event;
use factory_core::run::{BlockSource, Run, RunStatus};
use factory_core::task::{NewTask, Task, TaskEntry, TaskStatus};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

/// A start, worked out against the version it would join.
struct Planned {
    /// The version's run with the start's cases frozen, not yet added to.
    run: BenchRun,
    exists: bool,
    new_cases: Vec<String>,
    cells: Vec<CellPlan>,
    /// Why a case's base is no commit, by case id.
    unresolved_bases: BTreeMap<String, String>,
    refusal: Option<String>,
}

/// An agent this run never had is a typo, not an agent with nothing to do.
fn refuse_unknown_agent(run: &BenchRun, agent: Option<&str>) -> Result<()> {
    match agent {
        Some(name) if !run.agents().iter().any(|a| a == name) => Err(FactoryError::BadRequest(format!(
            "agent {name:?} is not part of {}; it has {}",
            run.version(),
            run.agents().join(", ")
        ))),
        _ => Ok(()),
    }
}

fn missing(kind: &str, id: &str) -> FactoryError {
    FactoryError::BadRequest(format!("no such {kind}: {id}"))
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
    pub(crate) async fn start_bench_run(self: &Arc<Self>, start: BenchStart) -> Result<BenchRun> {
        self.l5_service().start_bench_run(start, &self.l5_spawner()).await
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

    /// What `start` would do to the run of its dataset's current revision.
    /// Nothing is stored or dispatched; a start does exactly this under
    /// `bench_edit` and then writes it.
    async fn plan_start(&self, start: &BenchStart) -> Result<Planned> {
        crate::datasets::refuse_bad_name(&start.dataset)?;
        if start.agents.is_empty() {
            return Err(FactoryError::BadRequest("a bench run needs at least one --agent".into()));
        }
        let factory = self.wiring.snapshot();
        let dataset = Dataset::load(&factory.datasets_dir(), &start.dataset)?
            .ok_or_else(|| FactoryError::BadRequest(format!("no such dataset: {:?}", start.dataset)))?;
        let cases: Vec<Case> = match &start.cases {
            None => dataset.cases.clone(),
            Some(ids) => ids
                .iter()
                .map(|id| {
                    dataset.cases.iter().find(|c| &c.id == id).cloned().ok_or_else(|| {
                        FactoryError::BadRequest(format!("dataset {:?} has no case {id:?}", start.dataset))
                    })
                })
                .collect::<Result<_>>()?,
        };
        if cases.is_empty() {
            return Err(FactoryError::BadRequest("this bench run would attempt no cases at all".into()));
        }

        let stored = self.state.bench.version(&dataset.name, dataset.revision).await?;
        let exists = stored.is_some();
        let run = stored.unwrap_or_else(|| BenchRun::of_version(uuid::Uuid::new_v4().to_string(), &dataset, Utc::now()));
        let mut planned = Planned {
            exists,
            new_cases: cases
                .iter()
                .filter(|case| !run.cases.iter().any(|c| c.id == case.id))
                .map(|case| case.id.clone())
                .collect(),
            run,
            cells: Vec::new(),
            unresolved_bases: BTreeMap::new(),
            refusal: None,
        };
        match dataset.require_one_scope(&factory.scope_tree()) {
            Ok(()) => {}
            Err(FactoryError::BadRequest(refusal)) => {
                planned.refusal = Some(refusal);
                return Ok(planned);
            }
            Err(e) => return Err(e),
        }
        let changes = planned.run.changes_since_frozen(&dataset.cases);
        if !changes.is_empty() {
            planned.refusal = Some(changed_without_a_revision(&planned.run.version(), &changes));
            return Ok(planned);
        }

        // Resolved once per version, to the full commit SHA, when the case
        // first joins it: every attempt at a case, of every agent and however
        // much later, starts from the same commit, and `git` downstream only
        // ever sees a SHA, never a case-supplied string. A scope that is not
        // configured at all is left out of both maps -- `resolve_agent`
        // refuses those attempts later, by name, with a message specific to
        // the missing scope. A scope that *is* reachable but whose `base`
        // (given, or the implied `HEAD`) does not resolve to a commit there
        // never dispatches at all: its attempts are marked `skipped` instead
        // of pending, and the next start tries to resolve it again.
        let mut bases = BTreeMap::new();
        for case in &cases {
            if planned.run.case_bases.contains_key(&case.id) {
                continue;
            }
            let Ok(scope_path) = factory.scope_path(&case.scope) else { continue };
            let wanted = case.base.as_deref().unwrap_or("HEAD");
            match resolve_commit(&scope_path, wanted).await {
                Some(sha) => {
                    bases.insert(case.id.clone(), sha);
                }
                None => {
                    let reason = format!("base {wanted:?} does not resolve to a commit in scope {:?}", case.scope);
                    planned.unresolved_bases.insert(case.id.clone(), reason);
                }
            }
        }
        planned.run.freeze(&dataset, &cases, &bases);

        let mut wanted = Vec::new();
        for case in &cases {
            for agent in &start.agents {
                let config = self.bench_config(&case.scope, agent).map(|(_, config)| config);
                wanted.push(WantedCell { case_id: case.id.clone(), agent: agent.clone(), config });
            }
        }
        planned.cells = plan_cells(&planned.run, wanted, start.attempts.max(1));
        if planned.cells.iter().all(|cell| cell.missing == 0) {
            let agents = agent_plans(&planned.cells);
            planned.refusal = Some(nothing_missing(&planned.run.version(), start.attempts.max(1), &agents));
            return Ok(planned);
        }

        // `#387`: a start that cannot finish is refused here, before anything
        // is stored or dispatched. Only what it would really dispatch counts:
        // not an attempt that will be skipped instead, and not what the
        // version holds already. The cases are all in one scope, however each
        // spells it.
        let scope = &cases[0].scope;
        let dispatched: Vec<&CellPlan> = planned
            .cells
            .iter()
            .filter(|cell| {
                cell.missing > 0
                    && cell.unresolved.is_none()
                    && !planned.unresolved_bases.contains_key(&cell.case_id)
            })
            .collect();

        // Every attempt runs in a worktree, so an agent whose sandbox takes
        // none would fail each of its attempts at dispatch.
        let mut uncarried: Vec<String> = Vec::new();
        let mut why = "";
        for cell in &dispatched {
            if uncarried.contains(&cell.agent) {
                continue;
            }
            if let Some(reason) = self.worktree_refusal(scope, &cell.agent) {
                uncarried.push(cell.agent.clone());
                why = reason;
            }
        }
        if !uncarried.is_empty() {
            planned.refusal = Some(worktree_not_carried(&uncarried, why));
            return Ok(planned);
        }

        // Every attempt that dispatches takes a new worktree of its own and
        // keeps it until `bench clean`, so all of them need a slot at once,
        // whatever `concurrency` says. The cap counts per scope directory.
        //
        // This is a look, not a reservation: other work can take a slot later,
        // and an attempt that then finds the scope full is judged `skipped`.
        let needed: usize = dispatched.iter().map(|cell| cell.missing as usize).sum();
        if let (true, Ok(scope_path)) = (needed > 0, factory.scope_path(scope)) {
            let scope_path = scope_path.canonicalize().unwrap_or(scope_path);
            match self
                .wiring
                .l4()
                .port()
                .require_workspace_room(scope, &scope_path, needed)
                .await
            {
                Ok(()) => {}
                Err(FactoryError::BadRequest(refusal)) => planned.refusal = Some(refusal),
                Err(e) => return Err(e),
            }
        }
        Ok(planned)
    }

    /// What `agent` is in `scope` right now, and the configuration a bench
    /// attempt of it there would run -- or why it does not resolve.
    fn bench_config(&self, scope: &str, agent: &str) -> std::result::Result<(String, ConfigSnapshot), String> {
        match self.wiring.resolve_agent(scope, agent) {
            Ok((name, adapter, declaration)) => {
                let args = declaration.as_ref().map(|d| d.args.clone()).unwrap_or_default();
                let sandbox = declaration
                    .as_ref()
                    .map(|d| d.sandbox.as_str().to_string())
                    .unwrap_or_else(|| "none".to_string());
                Ok((name, derive_config(&adapter, &args, &sandbox)))
            }
            Err(e) => Err(format!("agent {agent:?} does not resolve in scope {scope:?}: {e}")),
        }
    }

    /// Why `agent` cannot run in a git worktree in `scope`: its sandbox's own
    /// answer, the one a dispatch would refuse the run with.
    fn worktree_refusal(&self, scope: &str, agent: &str) -> Option<&'static str> {
        let (_, _, declaration) = self.wiring.resolve_agent(scope, agent).ok()?;
        declaration.filter(|d| d.sandbox == Sandbox::Openshell)?.openshell?.worktree_refusal()
    }

    /// The plan a person reads before they start anything.
    pub(crate) async fn plan_bench_run(&self, start: BenchStart) -> Result<BenchPlan> {
        let planned = self.plan_start(&start).await?;
        Ok(BenchPlan {
            dataset: planned.run.dataset.clone(),
            dataset_revision: planned.run.dataset_revision,
            run_id: planned.exists.then(|| planned.run.id.clone()),
            attempts: start.attempts.max(1),
            new_cases: planned.new_cases,
            agents: agent_plans(&planned.cells),
            starts: planned.cells.iter().map(|cell| cell.missing).sum(),
            refusal: planned.refusal,
        })
    }

    /// Add `start` to the one run of its dataset's current revision, creating
    /// that run if this is its first. Held under `bench_edit` from reading the
    /// version to writing it, so two starts at once see each other: the second
    /// joins what the first created and never starts an attempt twice.
    pub(crate) async fn start_bench_run(&self, start: BenchStart, spawner: &L5Spawner) -> Result<BenchRun> {
        let run_id = {
            let _guard = self.state.bench_edit.lock().await;
            let planned = self.plan_start(&start).await?;
            if let Some(refusal) = planned.refusal {
                return Err(FactoryError::BadRequest(refusal));
            }
            let mut agents: Vec<String> = Vec::new();
            for cell in planned.cells.iter().filter(|cell| cell.missing > 0) {
                if !agents.contains(&cell.agent) {
                    agents.push(cell.agent.clone());
                }
            }
            let now = Utc::now();
            let addition = BenchAddition {
                id: uuid::Uuid::new_v4().to_string(),
                agents,
                attempts_per_case: start.attempts.max(1),
                concurrency: start.concurrency.max(1),
                note: start.note.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()),
                status: BenchRunStatus::Running,
                started_at: now,
                ended_at: None,
            };
            let mut run = planned.run;
            let changed = run.add(addition, &planned.cells, &planned.unresolved_bases, now, || {
                uuid::Uuid::new_v4().to_string()
            });
            self.state.bench.put_run_with(&run, &changed).await?;
            let id = run.id.clone();
            self.wiring.bus().publish(Event::BenchRunUpdated { run });
            id
        };

        self.advance_bench_run(&run_id, spawner).await?;
        self.state
            .bench
            .get_run(&run_id)
            .await?
            .ok_or_else(|| missing("bench run", &run_id))
    }

    // -- advancing -------------------------------------------------------

    /// Start as many pending attempts of each addition as its own
    /// `concurrency` still allows. Called after a start, after any attempt
    /// settles, and by recovery.
    pub(crate) async fn advance_bench_run(&self, run_id: &str, spawner: &L5Spawner) -> Result<()> {
        let mut to_start = Vec::new();
        let run = {
            let _guard = self.state.bench_edit.lock().await;
            let Some(mut run) = self.state.bench.get_run(run_id).await? else {
                return Ok(());
            };
            if run.status != BenchRunStatus::Running {
                return Ok(());
            }

            let mut slots: BTreeMap<String, usize> = run
                .additions
                .iter()
                .filter(|a| a.status == BenchRunStatus::Running)
                .map(|a| (a.id.clone(), a.concurrency.max(1) as usize))
                .collect();
            for attempt in run.attempts.iter().filter(|a| a.is_in_flight()) {
                if let Some(free) = slots.get_mut(&attempt.addition) {
                    *free = free.saturating_sub(1);
                }
            }

            let mut changed = Vec::new();
            for attempt in run.attempts.iter_mut().filter(|a| a.is_pending()) {
                let Some(free) = slots.get_mut(&attempt.addition).filter(|free| **free > 0) else { continue };
                let now = Utc::now();
                let Some(case) = run.cases.iter().find(|c| c.id == attempt.case_id) else {
                    attempt.verdict = Some(Verdict::Error);
                    attempt.reason = Some("the case no longer exists in this run's snapshot".into());
                    attempt.ended_at = Some(now);
                    changed.push(attempt.clone());
                    continue;
                };
                // Resolved again here: an attempt records what it was really
                // dispatched with, which an edit since the start may have
                // changed.
                match self.bench_config(&case.scope, &attempt.agent) {
                    Ok((agent_name, config)) => {
                        attempt.task_id = Some(uuid::Uuid::new_v4().to_string());
                        attempt.started_at = Some(now);
                        attempt.config = Some(config);
                        *free -= 1;
                        to_start.push((attempt.clone(), case.clone(), agent_name));
                    }
                    Err(reason) => {
                        attempt.verdict = Some(Verdict::Skipped);
                        attempt.reason = Some(reason);
                        attempt.ended_at = Some(now);
                    }
                }
                changed.push(attempt.clone());
            }
            let moved = run.refresh(Utc::now());
            if changed.is_empty() && !moved {
                return Ok(());
            }
            self.state.bench.put_run_with(&run, &changed).await?;
            self.wiring.bus().publish(Event::BenchRunUpdated { run: run.clone() });
            run
        };

        for (attempt, case, agent_name) in to_start {
            let Some(task_id) = attempt.task_id else { continue };
            let origin = BenchOrigin {
                bench_run_id: run.id.clone(),
                case_id: case.id.clone(),
                agent: agent_name.clone(),
                attempt: attempt.attempt,
                // L4 places the run from these, without calling back up for them.
                base: attempt.base,
                reset: case.reset.clone(),
            };
            let new = NewTask {
                title: format!("bench {}/{} · {agent_name} · #{}", run.dataset, case.id, attempt.attempt),
                instructions: case.instructions.clone(),
                scope: Some(case.scope.clone()),
                agent: Some(agent_name),
                timeout_seconds: case.timeout_seconds,
                worktree: Some(true),
                ..Default::default()
            };
            spawner.spawn_bench_attempt(new, origin, task_id, run.id.clone());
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
            let _ = self.state.bench.put_attempt(&run.id, attempt).await;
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
        // By its task, the one thing about an attempt that is never reused: a
        // version can hold two `#1`s of one agent, from runs it was folded
        // together from.
        let Some(idx) = run.attempts.iter().position(|a| a.task_id.as_deref() == Some(task.id.as_str())) else {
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
            return self.finish_bench_judgement(&run.id, task, attempt).await.map(drop);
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

        let case = run.cases.iter().find(|c| c.id == attempt.case_id).cloned();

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

        let recorded = self.finish_bench_judgement(&run.id, task, attempt).await?;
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
    /// already moved its addition to `Cancelled`, or its own settle-whatever's-
    /// left pass may have already given this very attempt a `Cancelled`
    /// verdict of its own. Either way, that decision stands -- this one
    /// checks the attempt is still unsettled in the fresh read before
    /// writing anything, and never touches an addition that is not still
    /// `Running`.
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
        run.refresh(Utc::now());
        self.state.bench.put_run_with(&run, std::slice::from_ref(&attempt)).await?;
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

        self.wiring.bus().publish(Event::BenchRunUpdated { run });
        Ok(true)
    }

    // -- cancel and clean --------------------------------------------------

    /// Cancel every attempt not yet settled, of every agent or of the one
    /// named: an in-flight one through the ordinary task-cancel path, a
    /// pending one directly, since there is no task yet to cancel. Only what
    /// is going when this is called is touched: an agent somebody adds in the
    /// meantime runs on, and so does every other agent when one is named.
    pub(crate) async fn cancel_bench_run(&self, run_id: &str, agent: Option<&str>) -> Result<BenchRun> {
        let (task_ids, additions) = {
            let _guard = self.state.bench_edit.lock().await;
            let mut run = self.state.bench.get_run(run_id).await?.ok_or_else(|| missing("bench run", run_id))?;
            refuse_unknown_agent(&run, agent)?;
            let mut task_ids = Vec::new();
            let mut additions = BTreeSet::new();
            let mut changed = Vec::new();
            for attempt in &mut run.attempts {
                if attempt.verdict.is_some() || agent.is_some_and(|name| attempt.agent != name) {
                    continue;
                }
                additions.insert(attempt.addition.clone());
                match attempt.task_id.clone() {
                    Some(task_id) => task_ids.push(task_id),
                    None => {
                        attempt.verdict = Some(Verdict::Cancelled);
                        attempt.ended_at = Some(Utc::now());
                        changed.push(attempt.clone());
                    }
                }
            }
            if additions.is_empty() {
                return Ok(run); // nothing of it is going
            }
            self.state.bench.put_run_with(&run, &changed).await?;
            self.wiring.bus().publish(Event::BenchRunUpdated { run });
            (task_ids, additions)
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
        let mut changed = Vec::new();
        for attempt in &mut run.attempts {
            let Some(task_id) = attempt.task_id.clone().filter(|id| task_ids.contains(id)) else { continue };
            if attempt.verdict.is_some() {
                continue;
            }
            let now = Utc::now();
            if let Ok(Some(task_run)) = self.latest_run(&task_id).await {
                let ended_at = task_run.ended_at.unwrap_or(now);
                attempt.run_id = Some(task_run.id.clone());
                attempt.started_at = Some(task_run.started_at);
                attempt.ended_at = Some(ended_at);
                attempt.wall_clock_seconds = Some((ended_at - task_run.started_at).num_seconds());
            }
            attempt.verdict = Some(Verdict::Cancelled);
            attempt.ended_at.get_or_insert(now);
            changed.push(attempt.clone());
        }
        run.end_cancelled(&additions, Utc::now());
        self.state.bench.put_run_with(&run, &changed).await?;
        self.wiring.bus().publish(Event::BenchRunUpdated { run: run.clone() });
        Ok(run)
    }

    /// Owner-only, explicit removal of the worktrees and branches of every
    /// agent that has finished in this run, or of the one named. Never
    /// automatic, and never an agent that is still going -- worktrees are
    /// evidence until a person asks for them back.
    pub(crate) async fn clean_bench_run(&self, run_id: &str, agent: Option<&str>) -> Result<BenchRun> {
        let run = self.state.bench.get_run(run_id).await?.ok_or_else(|| missing("bench run", run_id))?;
        refuse_unknown_agent(&run, agent)?;
        let finished = |attempt: &BenchAttempt| !run.is_going(&attempt.agent);
        if let Some(name) = agent.filter(|name| run.is_going(name)) {
            return Err(FactoryError::BadRequest(format!(
                "agent {name:?} is still going in this bench run; cancel it first"
            )));
        }
        if !run.attempts.is_empty() && !run.attempts.iter().any(finished) {
            return Err(FactoryError::BadRequest(
                "every agent of this bench run is still going; cancel it first".into(),
            ));
        }
        let factory = self.wiring.snapshot();
        for attempt in run.attempts.iter().filter(|a| finished(a) && agent.is_none_or(|name| a.agent == name)) {
            let Some(task_run_id) = &attempt.run_id else { continue };
            let Ok(Some(task_run)) = self.run_record(factory_kernel::RunSnapshotQuery::ById(task_run_id.to_string())).await else { continue };
            let (Some(path), Some(branch)) = (&task_run.worktree_path, &task_run.worktree_branch) else {
                continue;
            };
            let Some(case) = run.cases.iter().find(|c| c.id == attempt.case_id) else { continue };
            let Ok(scope_path) = factory.scope_path(&case.scope) else { continue };
            if let Err(e) = worktree::remove(&scope_path, Path::new(path), branch).await {
                tracing::warn!(bench_run = run.id, attempt = attempt.id, "could not remove worktree: {e}");
            } else {
                let _ = self.wiring.l4().port().release_workspaces(&[std::path::PathBuf::from(path)]).await;
            }
        }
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

    /// A run of `demo-set` going under one start called `start`, which every
    /// attempt given belongs to.
    fn going(id: &str, cases: Vec<Case>, mut attempts: Vec<BenchAttempt>) -> BenchRun {
        let mut dataset = Dataset::new("demo-set", None);
        dataset.revision = 1;
        dataset.cases = cases;
        let mut run = BenchRun::of_version(id.into(), &dataset, Utc::now());
        run.freeze(&dataset, &dataset.cases, &BTreeMap::new());
        let mut agents: Vec<String> = attempts.iter().map(|a| a.agent.clone()).collect();
        agents.dedup();
        run.additions.push(BenchAddition {
            id: "start".into(),
            agents,
            attempts_per_case: 1,
            concurrency: 1,
            note: None,
            status: BenchRunStatus::Running,
            started_at: Utc::now(),
            ended_at: None,
        });
        run.status = BenchRunStatus::Running;
        attempts.iter_mut().for_each(|a| a.addition = "start".into());
        run.attempts = attempts;
        run
    }

    /// `agents` at every case of `demo-set`, `attempts` times, one at a time.
    fn start_of(agents: &[&str], attempts: u32) -> BenchStart {
        BenchStart {
            dataset: "demo-set".into(),
            agents: agents.iter().map(|a| a.to_string()).collect(),
            attempts,
            concurrency: 1,
            cases: None,
            note: None,
        }
    }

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
        let run = going("timer-run", vec![], vec![attempt]);
        engine.l5.bench.put_run_with(&run, &run.attempts).await.unwrap();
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
        let mut run = going(run_id, vec![case], vec![attempt]);
        // Every run in here is a version of its own: the tests of one engine
        // seed several.
        run.dataset = format!("demo-set-{run_id}");
        engine.l5.bench.put_run_with(&run, &run.attempts).await.unwrap();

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
            estimate_seconds: None,
            artifacts: Vec::new(),
            status: Some(RunStatus::Blocked),
            message: Some(message.into()),
            result: None,
            send_to: None,
            error: None,
            choice: None,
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

        let run = going(&origin.bench_run_id, vec![case], vec![attempt]);
        engine.l5.bench.put_run_with(&run, &run.attempts).await.unwrap();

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

        let settled = engine.l5_service().cancel_bench_run(&origin.bench_run_id, None).await.unwrap();
        assert_eq!(settled.additions[0].status, BenchRunStatus::Cancelled);
        assert_eq!(settled.status, BenchRunStatus::Done, "a run is running or done; what was cancelled is the start");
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
        let cancelled = engine.l5_service().cancel_bench_run(&origin.bench_run_id, None).await.unwrap();
        assert_eq!(cancelled.additions[0].status, BenchRunStatus::Cancelled);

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
            settled.additions[0].status,
            BenchRunStatus::Cancelled,
            "the start must not be flipped back to Done by the late judgement"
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
                    estimate_seconds: None,
                    artifacts: Vec::new(),
                    status: Some(RunStatus::Done),
                    message: None,
                    result: Some("command exited 0".into()),
                    send_to: None,
                    error: None,
                    choice: None,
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

    #[tokio::test]
    async fn start_bench_run_refuses_a_dataset_name_that_would_escape_the_datasets_directory() {
        let scope_dir = temp_dir("bad-dataset-name");
        let engine = test_engine(scope_dir);
        let e = engine
            .start_bench_run(BenchStart { dataset: "../outside".into(), ..start_of(&["shell"], 1) })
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

        engine
            .l5_service()
            .dataset_create("demo-set", None, Some("demo"))
            .await
            .unwrap();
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
            .start_bench_run(start_of(&["shell"], 1))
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

        engine
            .l5_service()
            .dataset_create("demo-set", None, Some("demo"))
            .await
            .unwrap();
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
            .start_bench_run(start_of(&["nonexistent-agent"], 1))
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
        room_fixture_over(crate::bench::BenchStore::in_memory().unwrap(), case_scopes).await
    }

    async fn room_fixture_over(
        bench: crate::bench::BenchStore,
        case_scopes: &[&str],
    ) -> (Arc<Engine>, std::path::PathBuf, std::path::PathBuf) {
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
            // Two agents of one harness that differ in their model.
            agents: serde_yaml_ng::from_str(
                "- { harness: shell, name: fast, args: [--model, small] }\n\
                 - { harness: shell, name: slow, args: [--model, large] }\n",
            )
            .unwrap(),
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
        let engine = Engine::new(factory, registry, store, "factory".into(), Vec::new()).with_bench_store(bench);
        let engine = Arc::new(engine);
        engine
            .l5_service()
            .dataset_create("demo-set", None, Some("demo"))
            .await
            .unwrap();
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
        engine.start_bench_run(start_of(&["shell"], attempts)).await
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
    async fn a_dataset_with_cases_of_two_scopes_is_not_started() {
        let (engine, _, _) = room_fixture(&["demo", "demo"]).await;
        // Only a file edited by hand, or one from before the rule, gets here.
        let dir = engine.factory_snapshot().datasets_dir();
        let mut mixed = Dataset::load(&dir, "demo-set").unwrap().unwrap();
        mixed.scope = None;
        mixed.cases[1].scope = "other".into();
        mixed.write_atomic(&dir).unwrap();

        let plan = engine
            .l5_service()
            .plan_bench_run(start_of(&["fast"], 1))
            .await
            .unwrap();
        assert!(
            plan.refusal.unwrap().contains("a dataset is for one scope"),
            "the dialog says so before a start"
        );
        let error = start_shell(&engine, 1).await.unwrap_err().to_string();
        assert!(error.contains("\"case-1\" is in other"), "{error}");
        assert_eq!(error.matches("invalid request").count(), 1, "{error}");
        assert_nothing_started(&engine, 0).await;

        mixed.cases[1].scope = "demo".into();
        mixed.write_atomic(&dir).unwrap();
        assert_eq!(
            start_shell(&engine, 1).await.unwrap().attempts.len(),
            2,
            "a file without `scope:` still runs"
        );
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
        let both = start_of(&["shell", "nonexistent-agent"], 1);
        let error = engine.start_bench_run(both).await.unwrap_err().to_string();
        assert!(error.contains("1 needed, 0 free"), "{error}");
        let run = engine
            .start_bench_run(start_of(&["nonexistent-agent"], 1))
            .await
            .unwrap();
        assert_eq!(run.attempts[0].verdict, Some(Verdict::Skipped), "{run:?}");
    }

    /// Declares `name` in `demo`, in an OpenShell sandbox whose CLI does not
    /// exist, or changes the `upload` of the one that is there. The model is
    /// its own, since agents of one configuration share their attempts.
    fn declare_boxed(engine: &Arc<Engine>, name: &str, upload: &str) {
        let mut factory = engine.shared.factory.write().unwrap();
        let agents = &mut factory.config.scopes[0].agents;
        agents.retain(|agent| agent.name() != name);
        agents.push(
            serde_yaml_ng::from_str(&format!(
                "{{ harness: shell, name: {name}, args: [--model, {name}], lifetime: task, sandbox: openshell, \
                 openshell: {{ image: img, cli: /nonexistent/openshell, upload: {upload}, policy: {{}} }} }}"
            ))
            .unwrap(),
        );
    }

    async fn refusal_of(engine: &Arc<Engine>, start: BenchStart) -> Option<String> {
        engine.l5_service().plan_bench_run(start).await.unwrap().refusal
    }

    #[tokio::test]
    async fn an_agent_whose_sandbox_takes_no_worktree_is_refused_before_anything_happens() {
        let (engine, _, _) = room_fixture(&["demo", "demo-by-directory"]).await;
        declare_boxed(&engine, "boxed", "workdir");
        declare_boxed(&engine, "crated", "workdir");
        let mut bus = engine.shared.bus.subscribe();

        let error = engine.start_bench_run(start_of(&["fast", "boxed"], 3)).await.unwrap_err();

        assert_eq!(error.code(), "bad_request");
        let message = error.to_string();
        for part in ["agent \"boxed\"", "git worktree", "OpenShell sandbox", "upload: none"] {
            assert!(message.contains(part), "missing {part:?}: {message}");
        }
        assert!(!message.contains("fast"), "only the agent it is about: {message}");
        assert!(!message.contains("--no-worktree"), "a bench run has no such option: {message}");
        assert_nothing_started(&engine, 0).await;
        assert!(bus.try_recv().is_err(), "a refusal announces nothing");

        let shown = refusal_of(&engine, start_of(&["fast", "boxed"], 3)).await.unwrap();
        assert_eq!(message, format!("invalid request: {shown}"), "the dialog says the same before a start");
        let both = refusal_of(&engine, start_of(&["boxed", "crated"], 1)).await.unwrap();
        assert!(both.contains("agents \"boxed\", \"crated\""), "{both}");
        assert_eq!(refusal_of(&engine, start_of(&["fast", "slow", "shell"], 3)).await, None, "no sandbox, no refusal");
    }

    #[tokio::test]
    async fn a_sandbox_that_uploads_nothing_is_not_refused_for_its_worktree() {
        let (engine, _, _) = room_fixture(&["demo"]).await;
        declare_boxed(&engine, "boxed", "none");

        assert_eq!(refusal_of(&engine, start_of(&["boxed"], 2)).await, None);
        let run = engine.start_bench_run(start_of(&["boxed"], 2)).await.unwrap();
        assert_eq!(run.attempts.len(), 2);
    }

    #[tokio::test]
    async fn a_sandboxed_agent_that_dispatches_nothing_refuses_no_start() {
        let (engine, _, _) = room_fixture(&["demo"]).await;
        declare_boxed(&engine, "boxed", "none");
        let run = engine.start_bench_run(start_of(&["boxed"], 1)).await.unwrap();
        settle(&engine, &run.id, Verdict::Pass).await;
        declare_boxed(&engine, "boxed", "workdir");

        // Its one attempt is judged, so only the other agent's start.
        let run = engine.start_bench_run(start_of(&["boxed", "fast"], 1)).await.unwrap();
        assert_eq!(started_by(&run, 1).iter().map(|a| a.agent.as_str()).collect::<Vec<_>>(), ["fast"]);
        let more = refusal_of(&engine, start_of(&["boxed", "fast"], 2)).await.unwrap();
        assert!(more.contains("agent \"boxed\""), "{more}");

        // A case without a commit to start from is skipped, never dispatched.
        let nowhere = Case { base: Some("no-such-commit".into()), ..any_case("nowhere") };
        engine.l5_service().dataset_add_cases("demo-set", vec![nowhere]).await.unwrap();
        let only = BenchStart { cases: Some(vec!["nowhere".into()]), ..start_of(&["boxed"], 1) };
        let run = engine.start_bench_run(only).await.unwrap();
        assert_eq!(run.attempts[0].verdict, Some(Verdict::Skipped), "{run:?}");
    }

    // ------------------------------------------------------------------
    // One run per dataset version
    // ------------------------------------------------------------------

    /// Settle everything `run_id` still has open with `verdict`, as the judge
    /// would, and bring the run up to date.
    async fn settle(engine: &Arc<Engine>, run_id: &str, verdict: Verdict) -> BenchRun {
        let _guard = engine.l5.bench_edit.lock().await;
        let mut run = engine.l5.bench.get_run(run_id).await.unwrap().unwrap();
        for attempt in run.attempts.iter_mut().filter(|a| a.verdict.is_none()) {
            attempt.verdict = Some(verdict);
            attempt.ended_at = Some(Utc::now());
        }
        run.refresh(Utc::now());
        engine.l5.bench.put_run_with(&run, &run.attempts).await.unwrap();
        run
    }

    fn started_by<'a>(run: &'a BenchRun, addition: usize) -> Vec<&'a BenchAttempt> {
        run.attempts.iter().filter(|a| a.addition == run.additions[addition].id).collect()
    }

    /// The owner's rule: a model that joins later is recorded in the one run
    /// of the version, and only a new version starts empty.
    #[tokio::test]
    async fn an_agent_added_later_joins_the_run_of_the_version_and_a_new_version_starts_empty() {
        let (engine, _, _) = room_fixture(&["demo"]).await;
        let first = engine.start_bench_run(start_of(&["fast"], 1)).await.unwrap();
        let before = settle(&engine, &first.id, Verdict::Pass).await;

        let note = Some("  the larger one  ".to_string());
        let joined = engine
            .start_bench_run(BenchStart { note, concurrency: 3, ..start_of(&["slow"], 2) })
            .await
            .unwrap();
        assert_eq!(joined.id, first.id);
        assert_eq!(joined.agents(), ["fast", "slow"]);
        assert_eq!(joined.status, BenchRunStatus::Running);
        assert_eq!(joined.additions[0], before.additions[0], "a finished start is never touched by a later one");
        assert_eq!(joined.attempts[0], before.attempts[0]);
        let added = &joined.additions[1];
        assert_eq!((added.attempts_per_case, added.concurrency), (2, 3));
        assert_eq!(added.note.as_deref(), Some("the larger one"));
        assert_eq!(engine.l5.bench.runs(None, 10).await.unwrap().len(), 1);

        settle(&engine, &first.id, Verdict::Pass).await;
        engine.l5_service().dataset_add_cases("demo-set", vec![any_case("another")]).await.unwrap();
        let next = engine.start_bench_run(start_of(&["fast"], 1)).await.unwrap();
        assert_ne!(next.id, first.id);
        assert_eq!(next.dataset_revision, first.dataset_revision + 1);
        assert_eq!((next.agents(), next.attempts.len()), (vec!["fast".to_string()], 2), "nothing of the old version");
    }

    fn any_case(id: &str) -> Case {
        serde_json::from_value(serde_json::json!({"id": id, "title": id, "scope": "demo", "instructions": "true"}))
            .unwrap()
    }

    #[tokio::test]
    async fn two_starts_at_once_make_one_run_and_start_nothing_twice() {
        let (engine, _, _) = room_fixture(&["demo"]).await;
        let (one, two, again) = tokio::join!(
            engine.start_bench_run(start_of(&["fast"], 1)),
            engine.start_bench_run(start_of(&["slow"], 1)),
            engine.start_bench_run(start_of(&["fast"], 1)),
        );
        let refused = [&one, &two, &again].into_iter().filter(|r| r.is_err()).count();
        assert_eq!(refused, 1, "the same start twice finds nothing missing the second time");
        assert_eq!(two.unwrap().id, one.or(again).unwrap().id);
        let runs = engine.l5.bench.runs(None, 10).await.unwrap();
        assert_eq!(runs.len(), 1);
        let mut agents: Vec<_> = runs[0].attempts.iter().map(|a| a.agent.as_str()).collect();
        agents.sort_unstable();
        assert_eq!(agents, ["fast", "slow"]);
    }

    async fn commit(dir: &std::path::Path, message: &str) {
        let done = tokio::process::Command::new("git")
            .args(["commit", "-q", "--allow-empty", "-m", message])
            .current_dir(dir)
            .status()
            .await
            .unwrap();
        assert!(done.success());
    }

    #[tokio::test]
    async fn an_agent_added_after_head_moved_starts_from_the_same_commit() {
        let (engine, demo, _) = room_fixture(&["demo", "demo"]).await;
        let only = |case: &str, agent: &str| BenchStart { cases: Some(vec![case.into()]), ..start_of(&[agent], 1) };
        let first = engine.start_bench_run(only("case-0", "fast")).await.unwrap();
        let frozen = first.case_bases["case-0"].clone();
        assert_eq!(first.case_bases.len(), 1, "a case joins when it is first run");

        commit(&demo, "moved on").await;
        let head = resolve_commit(&demo, "HEAD").await.unwrap();
        assert_ne!(head, frozen);
        let run = engine.start_bench_run(start_of(&["slow"], 1)).await.unwrap();
        assert_eq!(run.case_bases["case-0"], frozen);
        assert_eq!(run.case_bases["case-1"], head, "and one that joins now is frozen now");
        let bases: Vec<_> = started_by(&run, 1).iter().map(|a| a.base.clone().unwrap()).collect();
        assert_eq!(bases, [frozen, head]);
    }

    #[tokio::test]
    async fn a_dataset_edited_without_a_new_revision_is_refused() {
        let (engine, _, _) = room_fixture(&["demo"]).await;
        let first = engine.start_bench_run(start_of(&["fast"], 1)).await.unwrap();
        let file = engine.factory_snapshot().datasets_dir().join("demo-set.yaml");
        let text = std::fs::read_to_string(&file).unwrap();
        let edited = text.replace("instructions: 'true'", "instructions: 'false'");
        assert_ne!(edited, text, "{text}");
        std::fs::write(&file, edited).unwrap();

        let error = engine.start_bench_run(start_of(&["slow"], 1)).await.unwrap_err();
        assert_eq!(error.code(), "bad_request");
        let error = error.to_string();
        assert!(error.contains("\"case-0\" changed") && error.contains("revision"), "{error}");
        let plan = engine.l5_service().plan_bench_run(start_of(&["slow"], 1)).await.unwrap();
        assert!(plan.refusal.unwrap().contains("revision"));
        assert_eq!(engine.l5.bench.get_run(&first.id).await.unwrap().unwrap().additions.len(), 1);
    }

    #[tokio::test]
    async fn the_same_command_starts_only_what_is_missing_and_is_refused_once_nothing_is() {
        let (engine, _, _) = room_fixture(&["demo"]).await;
        let run = engine.start_bench_run(start_of(&["fast"], 1)).await.unwrap();
        settle(&engine, &run.id, Verdict::Pass).await;

        let plan = engine.l5_service().plan_bench_run(start_of(&["fast"], 3)).await.unwrap();
        assert_eq!((plan.run_id.as_deref(), plan.starts, plan.refusal), (Some(run.id.as_str()), 2, None));
        let run = engine.start_bench_run(start_of(&["fast"], 3)).await.unwrap();
        assert_eq!(started_by(&run, 1).len(), 2, "one of three was there");

        // Never judged: the same command runs them again.
        settle(&engine, &run.id, Verdict::Error).await;
        let run = engine.start_bench_run(start_of(&["fast"], 3)).await.unwrap();
        assert_eq!(started_by(&run, 2).len(), 2);
        assert_eq!(run.attempts.iter().filter(|a| a.left_out.is_some()).count(), 2, "and the old ones are replaced");
        settle(&engine, &run.id, Verdict::Fail).await;

        let error = engine.start_bench_run(start_of(&["fast"], 3)).await.unwrap_err();
        assert_eq!(error.code(), "bad_request");
        let error = error.to_string();
        assert!(error.contains("nothing is missing") && error.contains("new version"), "{error}");
        let plan = engine.l5_service().plan_bench_run(start_of(&["fast"], 3)).await.unwrap();
        assert_eq!((plan.starts, plan.refusal), (0, Some(error.trim_start_matches("invalid request: ").to_string())));
    }

    #[tokio::test]
    async fn a_plan_changes_nothing() {
        let (engine, _, _) = room_fixture(&["demo"]).await;
        let plan = engine.l5_service().plan_bench_run(start_of(&["fast", "slow"], 2)).await.unwrap();
        assert_eq!((plan.run_id, plan.starts, plan.new_cases.as_slice()), (None, 4, &["case-0".to_string()][..]));
        assert_nothing_started(&engine, 0).await;
    }

    /// How many attempts of each start were dispatched.
    fn in_flight(run: &BenchRun) -> Vec<usize> {
        (0..run.additions.len()).map(|n| started_by(run, n).iter().filter(|a| a.is_in_flight()).count()).collect()
    }

    #[tokio::test]
    async fn every_start_runs_at_its_own_concurrency() {
        let (engine, _, _) = room_fixture(&["demo", "demo", "demo"]).await;
        let run = engine.start_bench_run(start_of(&["slow"], 1)).await.unwrap();
        assert_eq!(in_flight(&run), [1]);
        let run = engine
            .start_bench_run(BenchStart { concurrency: 2, ..start_of(&["fast"], 1) })
            .await
            .unwrap();
        assert_eq!(in_flight(&run), [1, 2], "the slow one holds nobody back");

        // One of the second start ends: its slot is its own again.
        let mut ended = started_by(&run, 1)[0].clone();
        ended.verdict = Some(Verdict::Pass);
        ended.ended_at = Some(Utc::now());
        engine.l5.bench.put_attempt(&run.id, &ended).await.unwrap();
        engine.l5_service().advance_bench_run(&run.id, &engine.l5_spawner()).await.unwrap();
        let run = engine.l5.bench.get_run(&run.id).await.unwrap().unwrap();
        assert_eq!(in_flight(&run), [1, 2]);
        assert!(started_by(&run, 0).iter().filter(|a| a.is_pending()).count() == 2);
    }

    #[tokio::test]
    async fn cancelling_one_agent_leaves_the_others_going() {
        let (engine, _, _) = room_fixture(&["demo", "demo"]).await;
        engine.start_bench_run(start_of(&["fast"], 1)).await.unwrap();
        let run = engine.start_bench_run(start_of(&["slow"], 1)).await.unwrap();

        let error = engine.l5_service().cancel_bench_run(&run.id, Some("sloth")).await.unwrap_err().to_string();
        assert!(error.contains("\"sloth\" is not part of demo-set@"), "{error}");
        let run = engine.l5_service().cancel_bench_run(&run.id, Some("slow")).await.unwrap();
        assert!(started_by(&run, 1).iter().all(|a| a.verdict == Some(Verdict::Cancelled)), "{run:?}");
        assert!(started_by(&run, 0).iter().all(|a| a.verdict.is_none()), "{run:?}");
        let states: Vec<_> = run.additions.iter().map(|a| a.status).collect();
        assert_eq!(states, [BenchRunStatus::Running, BenchRunStatus::Cancelled]);
        assert_eq!(run.status, BenchRunStatus::Running);

        // And the same command brings back what was cancelled.
        let run = engine.start_bench_run(start_of(&["slow"], 1)).await.unwrap();
        assert_eq!(started_by(&run, 2).len(), 2);
    }

    /// A worktree for the first attempt of `agent`, held by the task run the
    /// attempt names.
    async fn give_worktree(engine: &Arc<Engine>, run_id: &str, agent: &str, demo: &std::path::Path) -> std::path::PathBuf {
        let mut run = engine.l5.bench.get_run(run_id).await.unwrap().unwrap();
        let attempt = run.attempts.iter_mut().find(|a| a.agent == agent).unwrap();
        let (path, branch) = (temp_dir("clean").join(agent), format!("factory/bench-{agent}"));
        let made = tokio::process::Command::new("git")
            .args(["worktree", "add", "-q", "-b", &branch])
            .arg(&path)
            .current_dir(demo)
            .status()
            .await
            .unwrap();
        assert!(made.success());
        let task_run = engine
            .l4
            .store
            .create_run(&NewRun {
                task_id: attempt.task_id.clone().unwrap(),
                trigger: Trigger::Bench,
                agent: agent.into(),
                adapter: "shell".into(),
                runtime: "local".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        let patch = RunPatch {
            status: Some(RunStatus::Done),
            worktree_path: Some(path.to_string_lossy().into_owned()),
            worktree_branch: Some(branch),
            ended_at: Some(Utc::now()),
            ..Default::default()
        };
        engine.l4.store.update_run(&task_run.id, &patch).await.unwrap();
        attempt.run_id = Some(task_run.id);
        let attempt = attempt.clone();
        engine.l5.bench.put_attempt(run_id, &attempt).await.unwrap();
        path
    }

    #[tokio::test]
    async fn clean_removes_what_has_finished_and_never_what_is_going() {
        let (engine, demo, _) = room_fixture(&["demo"]).await;
        let run = engine.start_bench_run(start_of(&["fast"], 1)).await.unwrap();
        settle(&engine, &run.id, Verdict::Pass).await;
        engine.start_bench_run(start_of(&["slow"], 1)).await.unwrap();
        let fast = give_worktree(&engine, &run.id, "fast", &demo).await;
        let slow = give_worktree(&engine, &run.id, "slow", &demo).await;
        let clean = |agent: Option<&'static str>| {
            let (engine, id) = (engine.clone(), run.id.clone());
            async move { engine.l5_service().clean_bench_run(&id, agent).await }
        };

        let error = clean(Some("slow")).await.unwrap_err().to_string();
        assert!(error.contains("still going") && error.contains("cancel it first"), "{error}");
        assert!(clean(Some("sloth")).await.is_err());
        assert!(fast.exists() && slow.exists());
        clean(None).await.unwrap();
        assert!(!fast.exists(), "the finished one's is gone");
        assert!(slow.exists(), "the other one is still at work in its own");

        settle(&engine, &run.id, Verdict::Fail).await;
        clean(Some("slow")).await.unwrap();
        assert!(!slow.exists());
        assert_eq!(engine.l5.bench.get_run(&run.id).await.unwrap().unwrap().attempts.len(), 2, "the results stay");
    }

    /// A task keeps the `bench_origin` it was made with, so one from before
    /// the runs of a version were folded together names a run that is now part
    /// of another. It is judged there, and its worktree can still be cleaned.
    #[tokio::test]
    async fn a_task_of_a_run_that_was_folded_into_another_is_still_judged_and_cleaned() {
        let database = temp_dir("folded").join("factory.sqlite");
        {
            let conn = rusqlite::Connection::open(&database).unwrap();
            conn.execute_batch(
                "CREATE TABLE bench_runs (id TEXT PRIMARY KEY, dataset TEXT NOT NULL, status TEXT NOT NULL, updated_at TEXT NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE bench_attempts (id TEXT PRIMARY KEY, bench_run_id TEXT NOT NULL, data TEXT NOT NULL);",
            )
            .unwrap();
            for (id, agent, status, hour, verdict) in
                [("first", "fast", "done", 1, Some("pass")), ("second", "slow", "running", 2, None)]
            {
                let started = format!("2026-11-01T0{hour}:00:00Z");
                let run = serde_json::json!({
                    "id": id, "dataset": "demo-set", "dataset_revision": 9, "case_bases": {"c": "same"},
                    "cases": [{"id": "c", "title": "c", "scope": "demo", "instructions": "true"}],
                    "agents": [agent], "attempts_per_case": 1, "concurrency": 1, "status": status,
                    "attempts": [], "started_at": started, "ended_at": null,
                });
                let attempt = serde_json::json!({
                    "id": format!("attempt-{id}"), "case_id": "c", "agent": agent, "attempt": 1,
                    "task_id": format!("task-{id}"), "verdict": verdict,
                });
                conn.execute(
                    "INSERT INTO bench_runs VALUES (?1, 'demo-set', ?2, ?3, ?4)",
                    rusqlite::params![id, status, started, run.to_string()],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO bench_attempts VALUES (?1, ?2, ?3)",
                    rusqlite::params![format!("attempt-{id}"), id, attempt.to_string()],
                )
                .unwrap();
            }
        }
        let bench = crate::bench::BenchStore::open(&database).unwrap();
        let (engine, demo, _) = room_fixture_over(bench, &["demo"]).await;
        let origin = BenchOrigin {
            bench_run_id: "second".into(),
            case_id: "c".into(),
            agent: "slow".into(),
            attempt: 1,
            ..Default::default()
        };
        let new = NewTask { title: "bench c".into(), scope: Some("demo".into()), worktree: Some(false), ..Default::default() };
        engine.l4_service().create_bench_task(new, origin, "task-second".into()).await.unwrap();
        let worktree = give_worktree(&engine, "first", "slow", &demo).await;

        engine.spawn_bench_judge();
        engine.l5_service().record_bench_task_state("task-second").await;
        let run = wait_for_settled(&engine, "second").await;
        assert_eq!((run.id.as_str(), run.attempts.len()), ("first", 2));
        let judged = run.attempts.iter().find(|a| a.agent == "slow").unwrap();
        assert!(judged.verdict.is_some_and(|v| v != Verdict::Skipped), "{judged:?}");

        assert!(worktree.exists());
        engine.l5_service().clean_bench_run("second", Some("slow")).await.unwrap();
        assert!(!worktree.exists());
    }

    #[tokio::test]
    async fn a_restart_takes_up_every_start_that_was_going() {
        let (engine, _, _) = room_fixture(&["demo", "demo"]).await;
        let mut dataset = Dataset::load(&engine.factory_snapshot().datasets_dir(), "demo-set").unwrap().unwrap();
        dataset.name = "demo-set".into();
        let pending = |n: usize, agent: &str, addition: &str| {
            let mut a = BenchAttempt::pending(format!("{agent}-{n}"), format!("case-{n}"), agent.into(), 1);
            a.addition = addition.into();
            a.base = Some("frozen".into());
            a
        };
        let mut run = going("stopped", dataset.cases.clone(), vec![pending(0, "fast", ""), pending(1, "fast", "")]);
        run.additions.push(BenchAddition { id: "second".into(), agents: vec!["slow".into()], ..run.additions[0].clone() });
        run.attempts.extend([pending(0, "slow", "second"), pending(1, "slow", "second")]);
        // Judged, but the daemon died before it wrote that the start was over.
        run.additions.push(BenchAddition { id: "third".into(), ..run.additions[0].clone() });
        let mut judged = pending(0, "fast", "third");
        judged.id = "judged".into();
        judged.verdict = Some(Verdict::Pass);
        run.attempts.push(judged);
        engine.l5.bench.put_run_with(&run, &run.attempts).await.unwrap();

        engine.recover_bench_runs().await;

        let run = engine.l5.bench.get_run("stopped").await.unwrap().unwrap();
        assert_eq!(in_flight(&run), [1, 1, 0]);
        let states: Vec<_> = run.additions.iter().map(|a| a.status).collect();
        assert_eq!(states, [BenchRunStatus::Running, BenchRunStatus::Running, BenchRunStatus::Done]);
    }

    /// Only what this start dispatches needs a slot, not what the version
    /// holds already.
    #[tokio::test]
    async fn a_top_up_needs_room_only_for_what_it_adds() {
        let (engine, demo, _) = room_fixture(&["demo"]).await;
        let run = start_shell(&engine, 3).await.unwrap();
        settle(&engine, &run.id, Verdict::Pass).await;
        hold_workspaces(&engine, &[(&demo, SCOPE_WORKSPACE_CAP - 1)]);
        let error = start_shell(&engine, 5).await.unwrap_err().to_string();
        assert!(error.contains("2 needed, 1 free"), "{error}");
        start_shell(&engine, 4).await.unwrap();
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
                        estimate_seconds: None,
                        artifacts: Vec::new(),
                        status: Some(RunStatus::Done),
                        message: None,
                        result: Some("ok".into()),
                        send_to: None,
                        error: None,
                        choice: None,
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
