//! L4 Process's service (#193 phase 6, slice S9c): the first part of it.
//!
//! It owns access to `L4State` (the task store, the workflow ledger, run evidence, the
//! workspace owner and the liveness cache) and serves the Process level's own reports and
//! housekeeping that do not need the rest of the run lifecycle: usage and estimate snapshots,
//! the production report, run artifacts, workspace recovery/release, and the liveness record.
//! The task/run core (`dispatch`, `report`, `finish_run`, workflows, intake, verification)
//! moves in S9a/S9b; until then `Engine` keeps one-line forwarders for the small helpers
//! below (`entry`, `require`, `require_run`, `publish_task`) that those paths use everywhere.
//!
//! It reaches the rest of the daemon only through `Wiring<'a, L4>`: the configuration snapshot,
//! the adapter registry, the bus, and the facts L4 may read (L1 to L3).
//!
//! Page or service (D5), module by module (S9c):
//! - `costs.rs`, `production.rs`, `artifacts.rs`, `workspace_lifecycle.rs`: service.
//! - `worktree.rs`, `worktree/owner.rs`: plain git and ledger helpers, no `Engine` (the owner is
//!   `L4State::workspaces`).
//! - `occupancy.rs`: the liveness record (`record_status`, `record_gone`, `close_liveness`) is
//!   service; the chart (`occupancy`, which composes the roster) and the run turn-end handling stay
//!   `impl Engine` until S9a.
//! - `operations_report.rs` (the Operations tab) and `site.rs` (the site page): **pages**. They compose
//!   L4's tasks and runs with L2/L3 state (sandbox attention, the roster, the repository walk) and own
//!   no state. `operations.rs` keeps the task commands (skip, close, reopen, answer), which are L4's.
use factory_process::creation::Internal;
use factory_process::estimates::{EstimateProposal, EstimateRule};
use crate::facts::Wiring;
use crate::state::L4State;
use chrono::Utc;
use factory_core::adapter::runtime::RuntimeStatus;
use factory_core::error::{FactoryError, Result};
use factory_core::occupancy::StatusChange;
use factory_core::event::Event;
use factory_core::run::Run;
use crate::access::Caller;
use factory_core::task::{NewTask, Task, TaskEntry, WorkflowOrigin};
use factory_core::workflow::WorkflowActor;
use factory_kernel::L4;

/// The journal what is asked of standing agents is recorded in (`#330`). Not a task, so a fixed id of its own, like
/// the secrets catalogue's: `factory task log factory:agents` reads it.
pub(crate) const AGENTS_JOURNAL: &str = "factory:agents";

pub(crate) struct L4Service<'a> {
    pub(crate) state: &'a L4State,
    pub(crate) wiring: Wiring<'a, L4>,
    /// What L4 needs from above, supplied when the service is built (`factory_process::supplied`).
    pub(crate) above: &'a dyn factory_process::supplied::SuppliedFromAbove,
    /// The one authorization check, which only the access page can run (`access.rs`): L4 asks whether a caller may
    /// spawn a workflow node and is told yes or no.
    pub(crate) authority: &'a dyn SpawnAuthority,
}

/// What L4 asks of the authorization check: may this caller spawn a workflow node's task? The implementation
/// (`Engine`, in `supplied.rs`) delegates to `access.rs`'s `authorize`, the single check; nothing here, and nothing in
/// L4, reimplements it. Counted by the `above` scanner like `SuppliedFromAbove`.
#[async_trait::async_trait]
pub(crate) trait SpawnAuthority: Send + Sync {
    /// The authority a hand-typed `task.create` immediately followed by `task.run` would need from `caller`:
    /// exactly what a workflow node's spawn must never exceed. `asked` is whether the caller asks for it now, which
    /// is counted as a use of its grants (`#469`).
    async fn authorize_workflow_spawn(&self, caller: &Caller, template: &NewTask, asked: bool) -> Result<()>;
}

impl crate::engine::Engine {
    pub(crate) fn l4_service(&self) -> L4Service<'_> {
        L4Service {
            state: &self.l4,
            wiring: Wiring::new(self),
            above: self,
            authority: self,
        }
    }
}

impl L4Service<'_> {
    pub(crate) async fn require(&self, id: &str) -> Result<Task> {
        self.state
            .store
            .get(id)
            .await?
            .ok_or_else(|| FactoryError::TaskNotFound(id.to_string()))
    }

    pub(crate) async fn workflow_run(&self, id: &str) -> Result<factory_core::workflow::WorkflowRun> {
        self.state
            .workflows
            .get_run(id)
            .await?
            .ok_or_else(|| FactoryError::BadRequest(format!("no such workflow run: {id}")))
    }

    pub(crate) async fn workflow_definition(&self, id: &str) -> Result<factory_core::workflow::WorkflowDefinition> {
        self.state
            .workflows
            .get_definition(id)
            .await?
            .ok_or_else(|| FactoryError::BadRequest(format!("no such workflow: {id}")))
    }

    pub(crate) async fn require_run(&self, id: &str) -> Result<Run> {
        self.state
            .store
            .get_run(id)
            .await?
            .ok_or_else(|| FactoryError::TaskNotFound(format!("run {id}")))
    }

    pub(crate) async fn publish_task(&self, id: &str) {
        if let Ok(Some(task)) = self.state.store.get(id).await {
            self.wiring.bus().publish(Event::TaskUpdated { task });
        }
    }

    /// A line in a task's journal, published as it is written. A store that will not
    /// write is a line in the log, never an error: the journal is a record, not a gate.
    pub(crate) async fn entry(&self, task_id: &str, entry: TaskEntry) {
        if let Err(e) = self.state.store.append_entry(task_id, &entry).await {
            tracing::warn!(task = task_id, "could not record journal entry: {e}");
        }
        self.wiring.bus().publish(Event::TaskEntry {
            id: task_id.to_string(),
            entry,
        });
    }

    /// Every attestation a run has collected, oldest first.
    pub(crate) async fn run_attestations(&self, run_id: &str) -> Result<Vec<factory_core::control_plan::StepAttestation>> {
        self.require_run(run_id).await?;
        self.state.run_evidence.step_attestations(run_id).await
    }
}

/// The liveness record the occupancy chart is drawn from (`seen_status`, `append_status`): L4's.
impl crate::l4_service::L4Service<'_> {
    /// Write down that a session's liveness changed -- and only then.
    ///
    /// This is the whole of Factory's liveness history. The runtime has none:
    /// herdr will say what an agent is doing now and has no idea what it was
    /// doing an hour ago, so a status that is not appended here when it is
    /// seen is gone for good. What that costs is honest to state: the runtime
    /// is polled, so a flip and a flip back between two ticks leaves no trace.
    ///
    /// Skipping a sample when nothing changed is right for this record and
    /// wrong for anything that wants to know an agent is still doing what it
    /// was doing -- `agents.rs`'s pushed-event handler feeds this for the
    /// chart and publishes on the bus separately, on purpose, rather than
    /// folding that into here.
    pub(crate) async fn record_status(
        &self,
        subject: &str,
        scope: &str,
        agent: &str,
        status: RuntimeStatus,
    ) {
        self.record_status_at(subject, scope, agent, status, Utc::now()).await
    }

    /// `record_status`, for an observation made earlier (L3's, read from its log) that keeps the time it was made.
    pub(crate) async fn record_status_at(
        &self,
        subject: &str,
        scope: &str,
        agent: &str,
        status: RuntimeStatus,
        at: chrono::DateTime<Utc>,
    ) {
        {
            let mut seen = match self.state.seen_status.lock() {
                Ok(seen) => seen,
                // A poisoned lock is not a reason to take the daemon down over
                // a chart. Skip the sample and carry on.
                Err(_) => return,
            };
            if seen.get(subject) == Some(&status) {
                return;
            }
            seen.insert(subject.to_string(), status);
        }
        let change = StatusChange {
            subject: subject.to_string(),
            scope: scope.to_string(),
            agent: agent.to_string(),
            status,
            at,
        };
        if let Err(e) = self.state.store.append_status(&change).await {
            tracing::debug!(subject, "could not record liveness: {e}");
        }
    }
    /// A session that is not there any more. Closes the open span rather than
    /// letting the chart draw it forward to now.
    pub(crate) async fn record_gone(&self, subject: &str, scope: &str, agent: &str) {
        self.record_status(subject, scope, agent, RuntimeStatus::Gone)
            .await;
    }
    /// Read what L3 has observed about standing agents' sessions since the last read (a fact, from a cursor) and
    /// append it to the liveness record with the times L3 made the observations. The scheduler's tick does this right
    /// after supervising, a pushed runtime event does it before recording its own sample so the record stays in
    /// order, and `close_liveness` does it before closing the spans. L3 never calls L4 for this.
    pub(crate) async fn sample_standing_agents(&self) {
        let mut cursor = self.state.standing_cursor.lock().await;
        let fact = match self.wiring.facts().get::<factory_kernel::StandingAgentObservationsFact>(&*cursor).await {
            Ok(fact) => fact,
            Err(error) => {
                tracing::debug!("could not read the standing agents' observations: {error}");
                return;
            }
        };
        for observation in fact.observations {
            let status = RuntimeStatus::parse(&observation.status);
            self.record_status_at(&observation.subject, &observation.scope, &observation.agent, status, observation.at)
                .await;
        }
        *cursor = fact.next;
        drop(cursor);
        self.journal_standing_actions().await;
    }

    /// Journal what L3 was asked to do to its standing agents since the last read (`#330`): one entry per start,
    /// stop, attach or scale under `factory:agents`, with who asked. Read the way the observations are, from a
    /// cursor, so L3 tells nobody; on the same tick, so nothing waits on a second timer.
    async fn journal_standing_actions(&self) {
        let mut cursor = self.state.actions_cursor.lock().await;
        let fact = match self.wiring.facts().get::<factory_kernel::StandingAgentActionsFact>(&*cursor).await {
            Ok(fact) => fact,
            Err(error) => {
                tracing::debug!("could not read what the standing agents were asked to do: {error}");
                return;
            }
        };
        for action in fact.actions {
            let mut entry = TaskEntry::new(action.source.clone(), format!("agent_{}", action.action), action.message.clone())
                .with_data(serde_json::json!({
                    "id": action.subject,
                    "scope": action.scope,
                    "agent": action.agent,
                    "by": action.by,
                }));
            entry.at = action.at;
            if let Err(e) = self.state.store.append_entry(AGENTS_JOURNAL, &entry).await {
                tracing::warn!(agent = %action.subject, "a standing agent's {} was not journaled: {e}", action.action);
            }
        }
        *cursor = fact.next;
    }

    /// Close every open liveness span on the way out. Nothing observes an
    /// agent while the daemon is down, and a span left open would be drawn
    /// straight through the outage as though someone had been watching.
    pub async fn close_liveness(&self) {
        self.sample_standing_agents().await;
        for agent in self.state.store.agents().await.unwrap_or_default() {
            if agent.session.is_some() {
                self.record_gone(&agent.id, &agent.scope, &agent.name).await;
            }
        }
        for run in self.state.store.active_runs().await.unwrap_or_default() {
            let Ok(Some(task)) = self.state.store.get(&run.task_id).await else {
                continue;
            };
            self.record_gone(&format!("run:{}", run.id), &task.scope, &run.agent)
                .await;
        }
    }
}

/// What Factory makes itself is never refused for want of an estimate (#476).
const FILLED: EstimateRule = EstimateRule::Filled { complexity: factory_process::estimates::ORDINARY };
/// The same for a review or a decision, which the table has as small work.
const FILLED_SMALL: EstimateRule = EstimateRule::Filled { complexity: factory_process::estimates::SMALL };

/// Task creation: every way a task is born goes through the L4 creation command (`commands::process`).
impl L4Service<'_> {
    /// Factory's own: an estimate it lacks is filled in (#476).
    pub async fn create(&self, new: NewTask) -> Result<Task> {
        self.create_task(new, Internal::default(), FILLED).await
    }

    /// What somebody asked for, through any interface. Refused without an
    /// estimate, with the value finished work proposes (#476).
    pub(crate) async fn create_asked(&self, new: NewTask, by_agent: bool) -> Result<Task> {
        let rule = EstimateRule::Required { by_agent };
        self.create_task(new, Internal::default(), rule).await
    }

    /// Something to be decided, a small piece of work. `id` when somebody has
    /// written one down already, so that what was to be made is known even if
    /// the daemon stops in between.
    pub(crate) async fn create_decision(&self, new: NewTask, id: Option<String>) -> Result<Task> {
        self.create_task(new, Internal { id, ..Internal::default() }, FILLED_SMALL).await
    }

    /// A standing agent's own work (#476), `running` from its first write. The
    /// agent is asked for an estimate like anybody else.
    pub(crate) async fn create_direct(&self, new: NewTask, mark: factory_core::direct::DirectMark) -> Result<Task> {
        let rule = EstimateRule::Required { by_agent: true };
        self.create_task(new, Internal { direct: Some(mark), ..Internal::default() }, rule).await
    }

    /// What finished work proposes for `new`, before it exists.
    pub(crate) async fn propose_estimate(&self, new: &NewTask) -> Result<EstimateProposal> {
        let observer = crate::commands::CreationObserver(self.wiring.bus().clone());
        let snapshot = self.wiring.snapshot();
        crate::commands::process_with(self.state.store.as_ref(), self.wiring.registry(), &snapshot, &observer)
            .propose(new)
            .await
    }

    /// A task born inside the intake gate (`#119`): `TaskStatus::Intake`
    /// from its first write, so there is no moment it could be dispatched.
    pub(crate) async fn create_intake_task(
        &self,
        new: NewTask,
        intake: factory_core::intake::Intake,
    ) -> Result<Task> {
        if new.schedule.is_some() {
            return Err(FactoryError::BadRequest(
                "an intake item has no schedule; release it first, then schedule the task".into(),
            ));
        }
        self.create_task(new, Internal { intake: Some(intake), ..Internal::default() }, FILLED).await
    }

    pub(crate) async fn create_workflow_task(
        &self,
        new: NewTask,
        origin: WorkflowOrigin,
        id: String,
    ) -> Result<Task> {
        self.create_task(new, Internal { workflow: Some(origin), id: Some(id), ..Internal::default() }, FILLED).await
    }

    pub(crate) async fn create_bench_task(
        &self,
        new: NewTask,
        origin: factory_core::bench::BenchOrigin,
        id: String,
    ) -> Result<Task> {
        self.create_task(new, Internal { bench: Some(origin.into()), id: Some(id), ..Internal::default() }, FILLED).await
    }

    pub(crate) async fn create_review_task(
        &self,
        new: NewTask,
        origin: Option<WorkflowOrigin>,
        id: String,
    ) -> Result<Task> {
        let internal = Internal { workflow: origin, id: Some(id), review: true, ..Internal::default() };
        self.create_task(new, internal, FILLED_SMALL).await
    }

    async fn create_task(&self, new: NewTask, internal: Internal, rule: EstimateRule) -> Result<Task> {
        let observer = crate::commands::CreationObserver(self.wiring.bus().clone());
        let snapshot = self.wiring.snapshot();
        let process = crate::commands::process_with(
            self.state.store.as_ref(),
            self.wiring.registry(),
            &snapshot,
            &observer,
        );
        let receipt = process
            .create_extended(new, internal, rule)
            .await?;
        self.require(&receipt.id).await
    }

    /// Re-derive who a persisted `WorkflowActor` is right now, honouring a
    /// role change since the run started -- a workflow run remembers who
    /// asked, not a frozen copy of what they were allowed to do that moment.
    pub(crate) async fn caller_for_actor(&self, actor: &WorkflowActor) -> Caller {
        match actor {
            WorkflowActor::Owner => Caller::Owner,
            WorkflowActor::Agent { scope, name } => Caller::Agent {
                scope: scope.clone(),
                name: name.clone(),
                role: self.effective_role(scope, name).await,
                run_id: None,
            },
        }
    }

    /// May `caller` spawn this workflow node's task? Asked of the authorization check; see [`SpawnAuthority`].
    pub(crate) async fn authorize_workflow_spawn(&self, caller: &Caller, template: &NewTask) -> Result<()> {
        self.may_spawn(caller, template, true).await
    }

    /// The same once more, when a node of a workflow somebody started earlier is spawned: a role can have changed
    /// since. Nobody asks for anything then, so it is no further use of a grant.
    pub(crate) async fn recheck_workflow_spawn(&self, caller: &Caller, template: &NewTask) -> Result<()> {
        self.may_spawn(caller, template, false).await
    }

    async fn may_spawn(&self, caller: &Caller, template: &NewTask, asked: bool) -> Result<()> {
        self.authority.authorize_workflow_spawn(caller, template, asked).await
    }
}

/// What L4 reads of L3: facts, and the configuration both share.
impl L4Service<'_> {
    /// The role an agent runs under right now (L3's `EffectiveRoleFact`).
    pub(crate) async fn effective_role(&self, scope: &str, name: &str) -> factory_core::role::Role {
        self.wiring
            .facts()
            .get::<factory_kernel::EffectiveRoleFact>(&(scope.to_string(), name.to_string()))
            .await
            .map(|fact| factory_core::role::Role::new(fact.0))
            .unwrap_or_default()
    }

    /// The version L3 last observed for an adapter's harness binary (L3's `HarnessVersionFact`).
    pub(crate) async fn harness_version_of(
        &self,
        adapter: &str,
        probe: &factory_agents::harness::HealthProbe,
    ) -> Option<String> {
        self.wiring
            .facts()
            .get::<factory_kernel::HarnessVersionFact>(&(adapter.to_string(), probe.clone()))
            .await
            .ok()
            .and_then(|fact| fact.0)
    }

    /// The health probe of the harness an agent resolves to, if its adapter declares one: a pure function of the
    /// configuration and the adapter registry.
    pub(crate) fn probe_for(&self, scope: &str, agent: &str) -> Option<factory_agents::harness::HealthProbe> {
        let (_, adapter, _) = self.wiring.resolve_agent(scope, agent).ok()?;
        self.wiring.registry().agent(&adapter).ok()?.health_probe()
    }
}

#[cfg(test)]
mod read_tests {
    use factory_core::adapter::runtime::RuntimeStatus;

    /// Standing agents' liveness reaches L4 as a fact read from a cursor, with the time L3 observed it: the same
    /// samples and transitions the old direct call produced, and nothing recorded twice.
    #[tokio::test]
    async fn l4_records_l3s_standing_agent_observations_with_their_own_times_exactly_once() {
        let (engine, _root) = crate::environments::tests::engine_with("  - name: prod\n");
        let l3 = engine.l3_service();
        let before = chrono::Utc::now() - chrono::Duration::seconds(1);
        l3.observe("demo/w", "demo", "w", RuntimeStatus::Working);
        l3.observe("demo/w", "demo", "w", RuntimeStatus::Working); // a repeat: a chart keeps one
        l3.observe("demo/w", "demo", "w", RuntimeStatus::Idle);
        l3.observe("demo/w", "demo", "w", RuntimeStatus::Gone);
        // Nothing is in L4's record until L4 reads.
        assert!(engine.l4.store.status_changes(before).await.unwrap().is_empty());

        engine.l4_service().sample_standing_agents().await;
        let first: Vec<_> = engine.l4.store.status_changes(before).await.unwrap();
        let statuses: Vec<_> = first.iter().map(|c| c.status).collect();
        assert_eq!(statuses, [RuntimeStatus::Working, RuntimeStatus::Idle, RuntimeStatus::Gone], "{first:?}");
        assert!(first.iter().all(|c| c.subject == "demo/w" && c.scope == "demo" && c.agent == "w"));
        assert!(first.windows(2).all(|pair| pair[0].at <= pair[1].at), "kept in the order they were observed");

        // A second read finds nothing new: the cursor moved, and a repeat is still a repeat.
        engine.l4_service().sample_standing_agents().await;
        assert_eq!(engine.l4.store.status_changes(before).await.unwrap().len(), 3);
        l3.observe("demo/w", "demo", "w", RuntimeStatus::Gone);
        engine.l4_service().sample_standing_agents().await;
        assert_eq!(engine.l4.store.status_changes(before).await.unwrap().len(), 3, "gone after gone is not a change");
        l3.observe("demo/w", "demo", "w", RuntimeStatus::Working);
        engine.l4_service().sample_standing_agents().await;
        assert_eq!(engine.l4.store.status_changes(before).await.unwrap().len(), 4);
    }

    /// The log is bounded and ordered; a cursor reads only what came after it.
    #[test]
    fn the_observation_log_reads_from_a_cursor_and_forgets_only_the_oldest() {
        let log = crate::l3_service::LivenessLog::default();
        let obs = |n: usize| factory_kernel::StandingAgentObservation {
            subject: format!("s{n}"),
            scope: "demo".into(),
            agent: "a".into(),
            status: "working".into(),
            at: chrono::Utc::now(),
        };
        for n in 0..3 {
            log.push(obs(n));
        }
        let (all, next) = log.since(0);
        assert_eq!((all.len(), next), (3, 3));
        log.push(obs(3));
        let (after, next) = log.since(next);
        assert_eq!((after.iter().map(|o| o.subject.as_str()).collect::<Vec<_>>(), next), (vec!["s3"], 4));
        for n in 4..9000 {
            log.push(obs(n));
        }
        let (kept, next) = log.since(0);
        assert_eq!(next, 9000);
        assert!(kept.len() < 9000 && kept.len() > 1000, "bounded, not emptied: {}", kept.len());
        assert_eq!(kept.last().unwrap().subject, "s8999");
    }

    /// L4 reads the effective role and the harness version from L3 as facts, and they are what L3 itself answers.
    #[tokio::test]
    async fn l4_reads_the_effective_role_and_harness_version_as_l3_facts() {
        let (engine, _root) = crate::environments::tests::engine_with("  - name: prod\n");
        let l4 = engine.l4_service();
        for (scope, agent) in [("company", "nobody"), ("no-such-scope", "x")] {
            assert_eq!(
                l4.effective_role(scope, agent).await,
                engine.l3_service().effective_role(scope, agent).await,
                "{scope}/{agent}"
            );
        }
        let probe = factory_agents::harness::HealthProbe::version("nonexistent-binary-for-the-test");
        assert_eq!(l4.harness_version_of("claude-code", &probe).await, None, "nothing observed yet");
    }
}
