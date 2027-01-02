//! L4 releases intent through L3; L2 alone checks and removes owned workspaces.
use crate::l4_service::L4Service;
use crate::worktree::{Outcome, OwnedWorkspace, SCOPE_WORKSPACE_CAP};
use factory_core::adapter::runtime::RuntimeStatus;
use factory_core::error::{FactoryError, Result};
use factory_core::task::{SessionRef, TaskEntry, TaskFilter, TaskStatus};
use factory_core::workflow::WorkflowNodeStatus;
use factory_kernel::WorkspaceLifetime;
use std::path::Path;

impl L4Service<'_> {
    /// Refuse work that needs more new workspaces than `scope_path` has free
    /// (`#387`). Point in time only: nothing is held for the caller.
    pub(crate) async fn require_workspace_room(&self, scope: &str, scope_path: &Path, wanted: usize) -> Result<()> {
        let short = self
            .state
            .workspaces
            .short_of_room(scope_path, wanted)
            .await
            .map_err(|e| FactoryError::adapter("workspace", e))?;
        match short {
            None => Ok(()),
            Some(free) => Err(FactoryError::BadRequest(format!(
                "scope {scope:?} does not have the workspaces for this: {wanted} needed, {free} free under the cap \
                 of {SCOPE_WORKSPACE_CAP}; free some with `factory bench clean <run-id>...` (finished bench runs \
                 keep their worktrees) or plan fewer attempts"
            ))),
        }
    }

    /// Upgrade legacy ownership from authoritative run receipts, never from a
    /// directory/branch scan. Require the exact daemon-generated run directory.
    pub(crate) async fn recover_workspaces(&self) {
        let factory = self.wiring.snapshot();
        let Ok(tasks) = self.state.store.list(&TaskFilter::default()).await else {
            return;
        };
        let mut known = match self.state.workspaces.records().await {
            Ok(records) => records
                .into_iter()
                .map(|record| record.path)
                .collect::<std::collections::HashSet<_>>(),
            Err(error) => {
                tracing::warn!("workspace recovery: {error}");
                return;
            }
        };
        for task in tasks {
            let Ok(scope) = factory.scope_path(&task.scope) else {
                continue;
            };
            let Ok(attempts) = self.state.store.runs(&task.id, u32::MAX).await else {
                continue;
            };
            for attempt in attempts {
                let (Some(path), Some(branch)) = (attempt.worktree_path, attempt.worktree_branch)
                else {
                    continue;
                };
                let path = std::path::PathBuf::from(path);
                if known.contains(&path)
                    || !path.exists()
                    || path != factory.worktrees_dir().join(&attempt.id)
                {
                    continue;
                }
                let spec = factory_kernel::WorkspaceSpec {
                    task_id: task.id.clone(),
                    workflow_run_id: task
                        .workflow_origin
                        .as_ref()
                        .map(|origin| origin.workflow_run_id.clone()),
                    lifetime: if task.bench_origin.is_some() {
                        WorkspaceLifetime::Run
                    } else {
                        WorkspaceLifetime::Task
                    },
                };
                match self
                    .state.workspaces
                    .adopt(spec, &scope, path.clone(), branch)
                    .await
                {
                    Ok(_) => {
                        known.insert(path.clone());
                        self.entry(
                            &task.id,
                            TaskEntry::new(
                                "daemon",
                                "workspace_adopted",
                                format!("adopted recorded legacy workspace {}", path.display()),
                            ),
                        )
                        .await;
                    }
                    Err(error) => {
                        self.entry(
                            &task.id,
                            TaskEntry::new(
                                "daemon",
                                "workspace_retained",
                                format!(
                                    "legacy workspace {} was not adopted: {error}",
                                    path.display()
                                ),
                            ),
                        )
                        .await
                    }
                }
            }
        }
        // Integration workspaces have their own durable workflow receipt,
        // not an agent run. Apply the same exact-path ownership proof.
        if let Ok(workflows) = self.state.workflows.runs(None, None, u32::MAX).await {
            for workflow in workflows {
                let Some(integration) = workflow.integration else {
                    continue;
                };
                let path = std::path::PathBuf::from(integration.worktree_path);
                if known.contains(&path)
                    || !path.exists()
                    || path
                        != factory
                            .worktrees_dir()
                            .join(format!("integration-{}", workflow.id))
                {
                    continue;
                }
                let Ok(scope) = factory.scope_path(&workflow.scope) else {
                    continue;
                };
                let spec = factory_kernel::WorkspaceSpec {
                    task_id: integration.parent_task_id.clone(),
                    workflow_run_id: Some(workflow.id),
                    lifetime: WorkspaceLifetime::Task,
                };
                match self
                    .state.workspaces
                    .adopt(spec, &scope, path.clone(), integration.branch)
                    .await
                {
                    Ok(_) => {
                        known.insert(path);
                    }
                    Err(error) => {
                        self.entry(
                            &integration.parent_task_id,
                            TaskEntry::new(
                                "daemon",
                                "workspace_retained",
                                format!(
                                    "legacy integration workspace {} was not adopted: {error}",
                                    path.display()
                                ),
                            ),
                        )
                        .await
                    }
                }
            }
        }
        self.sweep_workspaces().await;
    }

    pub(crate) async fn require_workspace_quiet(
        &self,
        task_id: &str,
        path: &Path,
        excluding: Option<&str>,
    ) -> Result<()> {
        self.workspace_quiet(task_id, path, excluding, &mut Sessions::default()).await
    }

    async fn workspace_quiet(
        &self,
        task_id: &str,
        path: &Path,
        excluding: Option<&str>,
        sessions: &mut Sessions,
    ) -> Result<()> {
        for attempt in self.state.store.runs(task_id, u32::MAX).await? {
            if excluding == Some(attempt.id.as_str())
                || attempt
                    .worktree_path
                    .as_deref()
                    .map(Path::new)
                    .is_some_and(|previous| previous != path)
            {
                continue;
            }
            if !attempt.status.is_terminal() {
                return Err(FactoryError::BadRequest(
                    "another run still owns this workspace".into(),
                ));
            }
            if let Some(session) = attempt.last_session.as_ref().or(attempt.session.as_ref()) {
                let gone = match sessions.gone(session) {
                    Some(gone) => gone,
                    None => {
                        let runtime = self.wiring.registry().runtime(&session.runtime)?;
                        let gone = matches!(runtime.status(session).await, Ok(RuntimeStatus::Gone));
                        sessions.answers.push((session.clone(), gone));
                        gone
                    }
                };
                if !gone {
                    return Err(FactoryError::BadRequest(format!(
                        "workspace retained: session for run {} is not confirmed gone",
                        attempt.id
                    )));
                }
            }
        }
        Ok(())
    }

    /// Startup and periodic backstop, one at a time. No workflow_edit
    /// acquisition here: callers may already hold that lock.
    pub(crate) async fn sweep_workspaces(&self) {
        if let Err(error) = self.release_closed_workspaces().await {
            tracing::warn!("workspace sweep: {error}");
        }
    }

    /// Look, ask, look again. Which workspaces are over, whether their
    /// sessions are gone and whether their trees are clean is found out
    /// without `admission_lock`: that is most of a sweep's time, all of it
    /// spent waiting for runtimes and `git`, and every dispatch needs the
    /// lock. Only a workspace that passed all of it is removed under the
    /// lock, after a second look at the store: a run admitted in between owns
    /// its tree again, and one that came and went has a session nobody asked
    /// about. The owner is held first, because it may be busy making a
    /// worktree for another run.
    async fn release_closed_workspaces(&self) -> Result<()> {
        let _sweep = self.state.workspace_sweep.lock().await;
        let owner = &self.state.workspaces;
        let adapter = |e| FactoryError::adapter("workspace", e);
        let mut sessions = Sessions::default();
        let records = owner.records().await.map_err(adapter)?;
        let (over, completed_workflows) = self.closed_workspaces(&records, &mut sessions).await?;
        if over.is_empty() {
            return Ok(());
        }
        sessions.asked_all = true;
        for record in &over {
            let outcomes = match crate::assignments::refusal(owner, record).await.map_err(adapter)? {
                Some(refused) => refused,
                None => {
                    let owner = owner.hold().await;
                    let _admission = self.state.admission_lock.lock().await;
                    let (still, _) = self.closed_workspaces(std::slice::from_ref(record), &mut sessions).await?;
                    if still.is_empty() {
                        continue;
                    }
                    crate::assignments::release_held(&owner, std::slice::from_ref(&record.path)).await.map_err(adapter)?
                }
            };
            self.journal_releases(outcomes).await;
        }
        let remaining = owner.records().await.map_err(adapter)?;
        for id in completed_workflows {
            if remaining
                .iter()
                .any(|record| record.spec.workflow_run_id.as_deref() == Some(&id))
            {
                continue;
            }
            if let Some(workflow) = self.state.workflows.mark_workspace_cleanup(&id).await? {
                self.wiring.bus()
                    .publish(factory_core::event::Event::WorkflowRunUpdated { run: workflow });
            }
        }
        Ok(())
    }

    /// Those of `records` whose work is over and whose sessions are gone, and
    /// the workflows among their owners.
    async fn closed_workspaces(
        &self,
        records: &[OwnedWorkspace],
        sessions: &mut Sessions,
    ) -> Result<(Vec<OwnedWorkspace>, std::collections::BTreeSet<String>)> {
        if records.is_empty() {
            return Ok(Default::default());
        }
        let tasks = self.state.store.list(&TaskFilter::default()).await?;
        let active = self.state.store.active_runs().await?;
        let mut eligible = Vec::new();
        let mut completed_workflows = std::collections::BTreeSet::new();
        let mut workflow_eligibility = std::collections::BTreeMap::new();
        for record in records {
            // Bench workspaces are evidence, explicitly removed by bench clean.
            if record.spec.lifetime == WorkspaceLifetime::Run {
                continue;
            }
            let task = tasks.iter().find(|task| task.id == record.spec.task_id);
            let workflow = if let Some(id) = &record.spec.workflow_run_id {
                if let Some(eligible_workflow) = workflow_eligibility.get(id) {
                    if *eligible_workflow {
                        eligible.push(record.clone());
                    }
                    continue;
                }
                workflow_eligibility.insert(id.clone(), false);
                let Some(workflow) = self.state.workflows.get_run(id).await? else {
                    continue;
                };
                if !workflow.status.is_terminal() {
                    continue;
                }
                if workflow.nodes.iter().any(|node| {
                    node.task_id
                        .as_ref()
                        .is_some_and(|id| !tasks.iter().any(|task| task.id == *id))
                }) {
                    continue;
                }
                if workflow.nodes.iter().any(|node| {
                    matches!(
                        node.status,
                        WorkflowNodeStatus::Dispatching
                            | WorkflowNodeStatus::Running
                            | WorkflowNodeStatus::Blocked
                            | WorkflowNodeStatus::Verifying
                    )
                }) {
                    continue;
                }
                let siblings: Vec<_> = tasks
                    .iter()
                    .filter(|task| {
                        task.workflow_origin
                            .as_ref()
                            .is_some_and(|origin| origin.workflow_run_id == *id)
                    })
                    .collect();
                if siblings
                    .iter()
                    .any(|task| active.iter().any(|run| run.task_id == task.id))
                {
                    continue;
                }
                // Include verification runs whose tasks may have no graph node.
                if active.iter().any(|attempt| {
                    workflow
                        .nodes
                        .iter()
                        .any(|node| node.task_id.as_deref() == Some(&attempt.task_id))
                }) {
                    continue;
                }
                let mut quiet = true;
                for sibling in &siblings {
                    for attempt in self.state.store.runs(&sibling.id, u32::MAX).await? {
                        if let Some(path) = attempt.worktree_path {
                            if self
                                .workspace_quiet(&sibling.id, Path::new(&path), None, sessions)
                                .await
                                .is_err()
                            {
                                quiet = false;
                                break;
                            }
                        }
                    }
                    if !quiet {
                        break;
                    }
                }
                if !quiet {
                    continue;
                }
                workflow_eligibility.insert(id.clone(), true);
                Some(workflow)
            } else {
                let Some(task) = task else {
                    continue;
                }; // Unknown/deleted owner: retain.
                if !matches!(task.status, TaskStatus::Done | TaskStatus::Cancelled)
                    || (task.schedule.is_some() && task.closure.is_none())
                    || active.iter().any(|run| run.task_id == task.id)
                {
                    continue;
                }
                if self
                    .workspace_quiet(&task.id, &record.path, None, sessions)
                    .await
                    .is_err()
                {
                    continue;
                }
                None
            };
            eligible.push(record.clone());
            if let Some(workflow) = workflow {
                completed_workflows.insert(workflow.id);
            }
        }
        Ok((eligible, completed_workflows))
    }

    async fn journal_releases(&self, outcomes: Vec<Outcome>) {
        for (record, outcome) in outcomes {
            let (kind, description) = match outcome {
                Ok(()) => (
                    "workspace_released",
                    format!("released {} on {}", record.path.display(), record.branch),
                ),
                Err(reason) => (
                    "workspace_retained",
                    format!(
                        "retained {} on {}: {reason}",
                        record.path.display(),
                        record.branch
                    ),
                ),
            };
            self.entry(&record.spec.task_id, TaskEntry::new("daemon", kind, description)
                .with_data(serde_json::json!({ "path": record.path, "branch": record.branch, "workflow_run_id": record.spec.workflow_run_id }))).await;
        }
    }
}

/// What the runtimes said about the sessions a sweep asked about, each asked
/// once. After `asked_all` nobody is asked any more: a session without an
/// answer came up since, and is not gone.
#[derive(Default)]
struct Sessions {
    answers: Vec<(SessionRef, bool)>,
    asked_all: bool,
}

impl Sessions {
    fn gone(&self, session: &SessionRef) -> Option<bool> {
        self.answers
            .iter()
            .find(|(asked, _)| asked == session)
            .map(|(_, gone)| *gone)
            .or(self.asked_all.then_some(false))
    }
}
