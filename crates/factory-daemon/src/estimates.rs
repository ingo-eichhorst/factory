//! No task without an estimate (#476): what the daemon does about it beside creation itself.
//!
//! Creation asks for one or fills it in (`factory-process`'s `creation` and `estimates`). Here is the rest of its life: a
//! proposal before the task exists, a change of it, the value a run is dispatched with, what the agent says when it takes
//! the work on, a scheduled task following its own runs, and the one pass over the tasks that were open without one.

use std::collections::HashMap;

use chrono::Utc;
use factory_agents::adapter::EstimateContext;
use factory_core::error::{FactoryError, Result};
use factory_core::event::Event;
use factory_core::run::{Run, RunStatus};
use factory_core::task::{Estimate, EstimateFrom, EstimateOrigin, Task, TaskEntry, TaskFilter, TaskPatch, TaskReport};
use factory_process::estimates::{self, EstimateProposal, Found, Subject, ORDINARY, OWN_RUNS};

use crate::l4_service::L4Service;

/// What the agent is told about its run's estimate, in its reporting contract.
pub(crate) fn told(run: &Run) -> Option<EstimateContext> {
    let time = &run.original_estimate.as_ref()?.time;
    let about = format!("{} to {}", estimates::words(time.low), estimates::words(time.high));
    let origin = run.estimate_origin.as_ref();
    Some(EstimateContext {
        confirm: origin.is_some_and(|o| o.from == EstimateFrom::Table),
        words: match origin.and_then(|o| o.reason.as_deref().filter(|_| o.from == EstimateFrom::History)) {
            Some(reason) => reason.to_string(),
            None => about,
        },
    })
}

/// How long after its start a run that was asked for an estimate may still give one: later it is no longer a forecast.
const ASKED_FOR: chrono::Duration = chrono::Duration::minutes(10);

/// Said to an agent that took on work nobody has estimated. Its report counts all the same.
pub(crate) const ASK_FOR_ESTIMATE: &str = "noted that you are working on it, but nobody has estimated this task yet: its value is \
    only the table's. Say how long you expect it to take, now: report running again with --estimate, for example --estimate 40m";

/// A patch that gives a task `found`.
fn patch_of(found: Found) -> TaskPatch {
    TaskPatch {
        estimate_seconds: Some(found.estimate.time.expected),
        estimate: Some(found.estimate),
        estimate_origin: Some(found.origin),
        ..Default::default()
    }
}

impl L4Service<'_> {
    /// What finished work like `task` proposes for it. Reads only.
    pub(crate) async fn propose_for(&self, task: &Task) -> Result<EstimateProposal> {
        let snapshot = self.wiring.snapshot();
        let canonical = |name: &str| snapshot.canonical_scope_name(name);
        estimates::propose(self.state.store.as_ref(), &canonical, Subject::of(task), Utc::now()).await
    }

    /// A `task.update` that touches the estimate: the daemon says where the new value comes from, `auto` takes the proposal,
    /// and nobody can leave the task without one.
    pub(crate) async fn estimate_change(&self, id: &str, patch: &mut TaskPatch, by_agent: bool) -> Result<()> {
        patch.estimate_origin = None;
        if patch.clear_estimate {
            return Err(FactoryError::BadRequest(
                "a task always has an estimate: set another one, or --estimate auto to go back to what finished work proposes".into(),
            ));
        }
        let given = patch.estimate.is_some() || patch.estimate_seconds.is_some();
        if patch.estimate_auto {
            if given {
                return Err(FactoryError::BadRequest("give an estimate or take the proposed one, not both".into()));
            }
            let task = self.require(id).await?;
            let snapshot = self.wiring.snapshot();
            let canonical = |name: &str| snapshot.canonical_scope_name(name);
            let subject = Subject::of(&task);
            let history = estimates::from_history(self.state.store.as_ref(), &canonical, subject, Utc::now()).await?;
            let (Some(found), _) = history else {
                return Err(FactoryError::BadRequest(estimates::proposal(&canonical, subject, history).refusal()));
            };
            patch.estimate_seconds = Some(found.estimate.time.expected);
            patch.estimate = Some(found.estimate);
            patch.estimate_origin = Some(found.origin);
            return Ok(());
        }
        if !given {
            return Ok(());
        }
        match (&patch.estimate, patch.estimate_seconds) {
            (Some(estimate), _) => estimate.validate().map_err(FactoryError::BadRequest)?,
            (None, Some(seconds)) => {
                let estimate = Estimate::about(seconds);
                estimate.validate().map_err(FactoryError::BadRequest)?;
                patch.estimate = Some(estimate);
            }
            (None, None) => {}
        }
        patch.estimate_origin = Some(EstimateOrigin::given(by_agent));
        Ok(())
    }

    /// What a run is dispatched with. A task from before every task had one is given it now.
    pub(crate) async fn estimate_at_dispatch(&self, task: &Task) -> (Option<Estimate>, Option<EstimateOrigin>) {
        if let Some(estimate) = task.effective_estimate() {
            return (Some(estimate), task.estimate_origin.clone());
        }
        let snapshot = self.wiring.snapshot();
        let canonical = |name: &str| snapshot.canonical_scope_name(name);
        let mut found =
            estimates::fill(self.state.store.as_ref(), &canonical, Subject::of(task), ORDINARY, Utc::now()).await;
        found.origin.filled = true;
        if let Err(e) = self.state.store.update(&task.id, &patch_of(found.clone())).await {
            tracing::warn!(task = task.id, "could not keep the estimate filled in at dispatch: {e}");
        }
        (Some(found.estimate), Some(found.origin))
    }

    /// The agent's own estimate, off its report, and whether it has to be asked for one. With its first report it may say how
    /// long the work takes; where the task's value is only the table's it has to, and is told so once. The report is taken
    /// either way: a run must never fail over its estimate, and one left unacknowledged would.
    pub(crate) async fn agents_estimate(&self, run: &Run, report: &TaskReport) -> Result<(Option<Estimate>, bool)> {
        match report.estimate_seconds {
            Some(seconds) => {
                let said = Estimate::about(seconds);
                said.validate().map_err(FactoryError::BadRequest)?;
                let over = report.status.is_some_and(RunStatus::is_terminal);
                let asked = run.estimate_asked && Utc::now() - run.started_at <= ASKED_FOR;
                let note = if run.agent_estimate.is_some() {
                    "a later estimate was not taken: the first one is the one that is measured"
                } else if over || !(run.status == RunStatus::Dispatching || asked) {
                    "an estimate was not taken: it came after the first report, when it is no forecast any more"
                } else {
                    return Ok((Some(said), false));
                };
                self.entry(&run.task_id, TaskEntry::new("daemon", "estimate", note).in_run(&run.id)).await;
                Ok((None, false))
            }
            None => {
                let from_table = run.estimate_origin.as_ref().is_some_and(|o| o.from == EstimateFrom::Table);
                let first = run.status == RunStatus::Dispatching && report.status == Some(RunStatus::Running);
                let thinks = self.wiring.registry().agent(&run.adapter).is_ok_and(|a| a.uses_model());
                Ok((None, from_table && first && thinks && run.agent_estimate.is_none() && !run.estimate_asked))
            }
        }
    }

    /// A scheduled task follows its own finished runs, unless a person set its estimate.
    pub(crate) async fn follow_own_runs(&self, run: &Run) {
        if run.status != RunStatus::Done {
            return;
        }
        let Ok(Some(task)) = self.state.store.get(&run.task_id).await else { return };
        if task.schedule.is_none() || task.estimate_is_a_persons() {
            return;
        }
        let runs = match self.state.store.runs(&task.id, OWN_RUNS).await {
            Ok(runs) => runs,
            Err(e) => return tracing::warn!(task = task.id, "could not read the runs its estimate follows: {e}"),
        };
        let Some(found) = estimates::from_own_runs(&runs) else { return };
        if task.estimate.as_ref() == Some(&found.estimate) && task.estimate_origin.as_ref() == Some(&found.origin) {
            return;
        }
        match self.state.store.update(&task.id, &patch_of(found)).await {
            Ok(task) => self.wiring.bus().publish(Event::TaskUpdated { task }),
            Err(e) => tracing::warn!(task = task.id, "could not keep the estimate its runs give: {e}"),
        }
    }

    /// Give every open task without an estimate one, and mark it. Runs at each start and finds nothing after the first.
    /// Finished tasks are not touched.
    pub async fn fill_open_estimates(&self) -> usize {
        let tasks = match self.state.store.list(&TaskFilter::default()).await {
            Ok(tasks) => tasks,
            Err(e) => {
                tracing::warn!("could not read the tasks that need an estimate: {e}");
                return 0;
            }
        };
        let snapshot = self.wiring.snapshot();
        let canonical = |name: &str| snapshot.canonical_scope_name(name);
        // One look per scope, category and agent: many open tasks share them.
        let mut looked: HashMap<(String, Option<String>, String), Found> = HashMap::new();
        let mut filled = 0;
        for task in tasks.iter().filter(|t| !t.status.is_terminal() && t.effective_estimate().is_none()) {
            let store = self.state.store.as_ref();
            let own = match &task.schedule {
                Some(_) => store.runs(&task.id, OWN_RUNS).await.ok().and_then(|runs| estimates::from_own_runs(&runs)),
                None => None,
            };
            let mut found = match own {
                Some(found) => found,
                None => {
                    let key = (canonical(&task.scope), task.category.clone(), task.agent.clone());
                    match looked.get(&key) {
                        Some(found) => found.clone(),
                        None => {
                            let subject = Subject { own_runs_of: None, ..Subject::of(task) };
                            let found = estimates::fill(store, &canonical, subject, ORDINARY, Utc::now()).await;
                            looked.insert(key, found.clone());
                            found
                        }
                    }
                }
            };
            found.origin.filled = true;
            let reason = found.origin.reason.clone().unwrap_or_default();
            // Looking finished work up took a moment, and the API is open: what somebody set meanwhile is theirs.
            match store.get(&task.id).await {
                Ok(Some(now)) if !now.status.is_terminal() && now.effective_estimate().is_none() => {}
                _ => continue,
            }
            match store.update(&task.id, &patch_of(found)).await {
                Ok(updated) => {
                    filled += 1;
                    let said = format!("had no estimate, and every task has one now: {reason}");
                    self.entry(&task.id, TaskEntry::new("daemon", "estimate", said)).await;
                    self.wiring.bus().publish(Event::TaskUpdated { task: updated });
                }
                Err(e) => tracing::warn!(task = task.id, "could not fill in an estimate: {e}"),
            }
        }
        if filled > 0 {
            tracing::info!("filled in the estimate of {filled} open task(s) that had none");
        }
        filled
    }
}
