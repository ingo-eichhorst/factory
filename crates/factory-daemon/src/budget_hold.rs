//! A budget that holds back new work, and a run that costs too much (#471).
//!
//! L6 owns the limits; they come down as authored data (`intent.rs`). Here L4
//! acts on them with its own spend: at dispatch, before a run exists, and now
//! and then while a run goes whose budget limits what one run may cost. The
//! rules are pure, in `factory_process::budget_hold`.
//!
//! Nothing here may stop work by being broken. Spend or releases that cannot
//! be read hold nothing, and a limits file that cannot be read changes
//! nothing: what waited goes on waiting, and everything else starts.
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use factory_agents::dispatch::Assignments;
use factory_core::error::{FactoryError, Result};
use factory_core::run::{FailKind, Run, RunPatch, RunStatus, Trigger};
use factory_core::task::{PendingRetry, SlotWait, Task, TaskClosure, TaskEntry, TaskPatch, TaskStatus};
use factory_core::usage::SnapshotPoint;
use factory_kernel::{AccountHold, BudgetLimit, BudgetRelease, CostRow, Month, SpendPrice};
use factory_process::account_wait::{is_fresher, same_hold};
use factory_process::budget_hold::{self, store::BudgetReleaseStore};
use factory_process::creation::REVIEW_STEP_LABEL;
use factory_process::task::BudgetWait;

use crate::engine::{Due, Engine};
use crate::l4_service::L4Service;
use crate::outbox_manager::{CARRIES_OUT, DECISION_LABELS};
use crate::schedule;

/// The journal releases of a whole budget are recorded in. Not a task, so a
/// fixed id of its own: `factory task log factory:budgets` reads it.
pub(crate) const BUDGETS_JOURNAL: &str = "factory:budgets";

/// How long a month's spend is good for. Every waiting task asks on every
/// tick, and adding up a month is not free.
const SPEND_FOR: Duration = Duration::from_secs(30);

/// How often the runs with a limit of their own are looked at. Each look
/// starts the observer's plugin once per run.
const CHECK_RUNS_EVERY: Duration = Duration::from_secs(120);

/// What L4 keeps about budgets.
pub struct BudgetState {
    releases: BudgetReleaseStore,
    /// The last spend read for a scope at a price, and the month it is of.
    spent: std::sync::Mutex<
        std::collections::HashMap<(String, SpendPrice), (Instant, DateTime<Utc>, CostRow)>,
    >,
    /// When the running ones were last looked at; held while they are.
    runs_checked: tokio::sync::Mutex<Option<Instant>>,
}

impl BudgetState {
    pub(crate) fn new(releases: BudgetReleaseStore) -> Self {
        Self {
            releases,
            spent: Default::default(),
            runs_checked: Default::default(),
        }
    }
}

impl Engine {
    /// Install the instance database's releases in place of the in-memory ones
    /// `Engine::new` starts with.
    pub fn with_budget_release_store(mut self, store: BudgetReleaseStore) -> Self {
        self.l4.budgets = BudgetState::new(store);
        self
    }

    /// What answers for the budgets that hold, from L4's own stores.
    pub(crate) fn budget_holds(&self) -> budget_hold::Provider<'_> {
        budget_hold::Provider {
            spend: crate::costs::measurement_provider(&self.l4, &self.factory_snapshot()),
            tasks: self.l4.store.as_ref(),
            releases: &self.l4.budgets.releases,
        }
    }
}

/// Who asked for a run that is held back, kept until it may start.
pub(crate) struct HeldRun {
    pub(crate) trigger: Trigger,
    pub(crate) due: Due,
    /// The attempt it goes on from, by run id.
    pub(crate) continue_from: Option<String>,
    /// How the task was closed when it was asked for, if it was.
    pub(crate) closure: Option<TaskClosure>,
    /// How many runs the task had then. One more, and somebody else started it.
    pub(crate) runs: u32,
}

/// What Factory starts itself because running work or the owner needs it: the
/// review of a run, the decision on a question an agent stopped with, and what
/// the owner decided. Held back, a run that is going could not finish.
pub(crate) fn serves_going_work(task: &Task) -> bool {
    [REVIEW_STEP_LABEL, CARRIES_OUT]
        .iter()
        .chain(&DECISION_LABELS)
        .any(|label| task.labels.contains_key(*label))
}

/// What holds new runs back until a moment that is known.
#[derive(Clone)]
pub(crate) enum Holder {
    Budget(BudgetWait),
    /// An AI account with a full window (`#470`).
    Account(AccountHold),
}

impl Holder {
    /// What the run of a task that waited was held by, if it was one of them.
    pub(crate) fn of(wait: &SlotWait) -> Option<Self> {
        let account = || wait.account.clone().map(Self::Account);
        wait.budget.clone().map(Self::Budget).or_else(account)
    }

    /// Whether `wait` is for the same one, though perhaps for another time.
    fn holds(&self, wait: &SlotWait) -> bool {
        match self {
            Self::Budget(budget) => wait.budget.as_ref().is_some_and(|held| held.id == budget.id),
            Self::Account(hold) => wait.account.as_ref().is_some_and(|held| held.account == hold.account),
        }
    }

    /// Whether `wait` says so already.
    fn said_by(&self, wait: &SlotWait) -> bool {
        match self {
            Self::Budget(budget) => wait.budget.as_ref() == Some(budget),
            Self::Account(hold) => wait.account.as_ref().is_some_and(|held| same_hold(hold, held)),
        }
    }

    /// The hold to write down in place of the one `wait` names, when a newer
    /// reading stands behind it.
    fn fresher_than(&self, wait: &SlotWait) -> Option<AccountHold> {
        match (self, &wait.account) {
            (Self::Account(hold), Some(held)) => is_fresher(hold, held).then(|| hold.clone()),
            _ => None,
        }
    }

    fn words(&self) -> String {
        match self {
            Self::Budget(budget) => format!("the budget of {}", budget.scope),
            Self::Account(hold) => format!("the AI account {}", hold.account),
        }
    }

    /// The journal's kinds for a task it holds, and for the slots that passed.
    fn kinds(&self) -> (&'static str, &'static str) {
        match self {
            Self::Budget(_) => ("budget_held", "budget_slots_passed"),
            Self::Account(_) => ("account_held", "account_slots_passed"),
        }
    }
}

/// What a person releases: one task from every budget, or one scope's budget.
pub(crate) enum Releasing {
    Task(String),
    Budget(String),
}

impl L4Service<'_> {
    /// Before a run exists: refuse to start one while a budget of the task's
    /// scope, or of one above it, has reached a limit that holds. `start_run`
    /// makes a wait of the refusal. A run that only waited for its approval is
    /// not asked about here, and neither is what Factory itself starts for
    /// work that is going, or because the owner said so.
    pub(crate) async fn budget_gate(&self, task: &Task) -> Result<()> {
        if serves_going_work(task) {
            return Ok(());
        }
        let now = Utc::now();
        let limits = match self
            .wiring
            .intent()
            .budget_limits(&task.id, &task.scope)
            .await
        {
            Ok(limits) => limits,
            Err(e) => {
                let waits = task.slot_wait.as_ref().and_then(|wait| wait.budget.clone());
                if let Some(hold) = waits.filter(|wait| wait.until > now) {
                    return Err(held_by(hold));
                }
                tracing::warn!(
                    task = task.id,
                    "the limits cannot be read, so none of them holds: {e}"
                );
                return Ok(());
            }
        };
        match self.holding_budget(limits, &task.id, now).await {
            Ok(None) => Ok(()),
            Ok(Some(hold)) => Err(held_by(hold)),
            Err(e) => {
                tracing::warn!(
                    task = task.id,
                    "what was spent or released cannot be read, so no budget holds: {e}"
                );
                Ok(())
            }
        }
    }

    /// The first of `limits` that holds the task now.
    async fn holding_budget(
        &self,
        mut limits: Vec<BudgetLimit>,
        task: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<BudgetWait>> {
        limits.retain(|limit| limit.holds);
        if limits.is_empty() {
            return Ok(None);
        }
        let until = Month::at(now).map_err(FactoryError::BadRequest)?.until;
        let releases = self.state.budgets.releases.active(now).await?;
        for limit in limits {
            if budget_hold::release_for(&releases, &limit.id, Some(task)).is_some() {
                continue;
            }
            if budget_hold::reached(&limit, &self.spent_of(&limit, now).await?) {
                return Ok(Some(BudgetWait {
                    id: limit.id,
                    scope: limit.scope,
                    until,
                }));
            }
        }
        Ok(None)
    }

    /// What counts against `limit` this month, as of at most `SPEND_FOR` ago.
    async fn spent_of(&self, limit: &BudgetLimit, now: DateTime<Utc>) -> Result<CostRow> {
        let month = Month::at(now).map_err(FactoryError::BadRequest)?.from;
        let key = (limit.scope.clone(), limit.counts);
        if let Some((read, of, spent)) = self.state.budgets.spent.lock().unwrap().get(&key) {
            if *of == month && read.elapsed() < SPEND_FOR {
                return Ok(spent.clone());
            }
        }
        let read = Instant::now();
        let spent = crate::costs::measurement_provider(self.state, &self.wiring.snapshot())
            .spent_of(limit, now)
            .await?;
        self.state
            .budgets
            .spent
            .lock()
            .unwrap()
            .insert(key, (read, month, spent.clone()));
        Ok(spent)
    }

    /// The task waits for `holder`: `Pending`, with the wait on it, as one
    /// that waits for a slot. Said once; the sweep asks again on every tick.
    pub(crate) async fn wait_for(
        &self,
        task_id: &str,
        asked: HeldRun,
        holder: Holder,
        reason: String,
    ) {
        // Closing a task takes the same lock: what was closed while this was
        // on its way stays closed.
        let slot = self.state.schedule_lock.lock().await;
        if let Ok(Some(task)) = self.state.store.get(task_id).await {
            let before = task.slot_wait.as_ref().filter(|wait| holder.holds(wait));
            if task.closure != asked.closure || task.runs != asked.runs {
                tracing::debug!(
                    task = task_id,
                    "closed or started in the meantime, so it waits for nothing"
                );
            } else if let Some(before) = before.filter(|wait| holder.said_by(wait)) {
                tracing::debug!(task = task_id, "{reason}");
                if let Some(account) = holder.fresher_than(before) {
                    let wait = SlotWait { account: Some(account), ..before.clone() };
                    let patch = TaskPatch { slot_wait: Some(wait), ..Default::default() };
                    let _ = self.state.store.update(task_id, &patch).await;
                    self.publish_task(task_id).await;
                }
            } else {
                tracing::info!(task = task_id, "{reason}");
                let agent = self
                    .wiring
                    .resolve_agent(&task.scope, &task.agent)
                    .map_or_else(|_| task.agent.clone(), |(name, ..)| name);
                let (budget, account) = match holder.clone() {
                    Holder::Budget(budget) => (Some(budget), None),
                    Holder::Account(hold) => (None, Some(hold)),
                };
                let data = match &holder {
                    Holder::Budget(budget) => serde_json::json!({ "budget": budget.id, "scope": budget.scope, "until": budget.until }),
                    Holder::Account(hold) => serde_json::json!(hold),
                };
                let wait = SlotWait {
                    agent,
                    scope: task.scope.clone(),
                    trigger: asked.trigger,
                    queued_at: asked.due.queued_at,
                    scheduled_for: asked.due.scheduled_for,
                    since: before.map_or_else(Utc::now, |wait| wait.since),
                    stuck: None,
                    budget,
                    account,
                    despite_account: task.slot_wait.as_ref().and_then(|wait| wait.despite_account.clone()),
                    continue_from: asked.continue_from,
                };
                let patch = TaskPatch {
                    status: Some(TaskStatus::Pending),
                    slot_wait: Some(wait),
                    // Its upstream released it, and this is what it waits for
                    // now. Admission does the same for one that starts.
                    clear_after: asked.trigger == Trigger::Dependency
                        && task.after.is_some()
                        && self.dependency_blockers(&task).await.is_ok_and(|open| open.is_empty()),
                    ..Default::default()
                };
                let _ = self.state.store.update(task_id, &patch).await;
                self.entry(
                    task_id,
                    TaskEntry::new("daemon", holder.kinds().0, reason).with_data(data),
                )
                .await;
                self.publish_task(task_id).await;
            }
        }
        drop(slot);
        self.record_workflow_task_state(task_id).await;
    }

    /// A task that was held waits no more, or only for a slot. The slots of its
    /// schedule that passed meanwhile are this one run, not another right
    /// after it.
    pub(crate) async fn pass_held_slots(&self, task_id: &str, holder: &Holder) {
        // The lock the scheduler fires under, and the task as it is by now.
        let _slot = self.state.schedule_lock.lock().await;
        let Ok(Some(task)) = self.state.store.get(task_id).await else {
            return;
        };
        let now = Utc::now();
        let (Some(every), Some(mut first)) =
            (&task.schedule, task.next_run_at.filter(|at| *at <= now))
        else {
            return;
        };
        if let Some(retry) = &task.pending_retry {
            // The moment of the retry is no slot of the schedule. The slot it
            // stands in front of is, and that one may be still to come.
            first = retry.resume_at;
            if first > now {
                let patch = TaskPatch { next_run_at: Some(first), ..Default::default() };
                let _ = self.state.store.update(&task.id, &patch).await;
                return;
            }
        }
        let later = schedule::skipped_between(every, first, now);
        let count = 1 + later.as_ref().map_or(0, |skipped| skipped.count);
        let passed = match &later {
            Some(skipped) => format!(
                "{count} slots between {} and {}",
                first.to_rfc3339(),
                skipped.last.to_rfc3339()
            ),
            None => format!("the slot at {}", first.to_rfc3339()),
        };
        let next = match schedule::next_after(every, now) {
            Ok(next) => next,
            Err(e) => {
                tracing::warn!(
                    task = task.id,
                    "could not move the schedule past the hold: {e}"
                );
                return;
            }
        };
        let patch = TaskPatch {
            next_run_at: Some(next),
            // A retry puts the slot it stands in front of back when it is over.
            pending_retry: task.pending_retry.map(|retry| PendingRetry { resume_at: next, ..retry }),
            ..Default::default()
        };
        if let Err(e) = self.state.store.update(&task.id, &patch).await {
            tracing::warn!(
                task = task.id,
                "could not move the schedule past the hold: {e}"
            );
            return;
        }
        let said = format!(
            "{passed} passed while {} held the task; it runs once",
            holder.words()
        );
        self.entry(
            &task.id,
            TaskEntry::new("scheduler", holder.kinds().1, said),
        )
        .await;
        self.publish_task(&task.id).await;
    }

    /// A person lets work go on for the rest of the month in spite of a
    /// budget. Recorded for good; asked again, it answers with the release
    /// there is.
    pub(crate) async fn release_budget(
        &self,
        what: Releasing,
        reason: Option<String>,
        by: &str,
    ) -> Result<BudgetRelease> {
        let reason = reason
            .map(|reason| reason.trim().to_string())
            .filter(|reason| !reason.is_empty());
        let now = Utc::now();
        let (budget, task, name) = match &what {
            Releasing::Task(id) => {
                let task = self.require(id).await?;
                let limits = self
                    .wiring
                    .intent()
                    .budget_limits(&task.id, &task.scope)
                    .await?;
                if !limits.iter().any(|limit| limit.holds) {
                    return Err(FactoryError::BadRequest(format!(
                        "no budget can hold task {id}, so there is nothing to release it from"
                    )));
                }
                (None, Some(task.id), String::new())
            }
            Releasing::Budget(scope) => match self.wiring.intent().budget_of(scope).await? {
                Some(limit) if limit.holds => (Some(limit.id), None, limit.scope),
                Some(limit) => {
                    return Err(FactoryError::BadRequest(format!(
                        "the budget of {} only reports, so there is nothing to release",
                        limit.scope
                    )))
                }
                None => {
                    return Err(FactoryError::BadRequest(format!(
                        "{scope} has no budget of its own"
                    )))
                }
            },
        };
        let active = self.state.budgets.releases.active(now).await?;
        if let Some(there) = active
            .into_iter()
            .find(|release| release.budget == budget && release.task == task)
        {
            return Ok(there);
        }
        let until = Month::at(now).map_err(FactoryError::BadRequest)?.until;
        let release = BudgetRelease {
            id: uuid::Uuid::new_v4().to_string(),
            budget,
            task,
            until,
            by: by.to_string(),
            reason,
            at: now,
        };
        self.state.budgets.releases.add(release.clone()).await?;
        let why = release
            .reason
            .as_ref()
            .map(|reason| format!(": {reason}"))
            .unwrap_or_default();
        let (journal, said) = match &release.task {
            Some(task) => (
                task.as_str(),
                format!(
                    "released from every budget until {} by {by}{why}",
                    day(until)
                ),
            ),
            None => (
                BUDGETS_JOURNAL,
                format!(
                    "the budget of {name} holds no new run until {}, released by {by}{why}",
                    day(until)
                ),
            ),
        };
        let data = serde_json::to_value(&release).unwrap_or_default();
        self.entry(
            journal,
            TaskEntry::new(by, "budget_released", said).with_data(data),
        )
        .await;
        self.enqueue_capacity_sweep();
        Ok(release)
    }

    /// Look at the runs whose budget limits what one run may cost: warn the
    /// agent once when most of it is used, and stop the run when it is over.
    /// From every tick; it does something every `CHECK_RUNS_EVERY` at most, and
    /// never twice at once.
    pub(crate) async fn check_run_costs(&self) {
        let Ok(mut checked) = self.state.budgets.runs_checked.try_lock() else {
            return;
        };
        if checked.is_some_and(|at| at.elapsed() < CHECK_RUNS_EVERY) {
            return;
        }
        *checked = Some(Instant::now());
        let runs = match self.active_runs().await {
            Ok(runs) => runs,
            Err(e) => {
                tracing::warn!("could not list the runs to check what they cost: {e}");
                return;
            }
        };
        for run in runs {
            self.check_run_cost(&run).await;
        }
    }

    /// One run, if it is at work: one that waits for a person uses nothing,
    /// and one that is being verified has finished.
    pub(crate) async fn check_run_cost(&self, run: &Run) {
        if run.status != RunStatus::Running || run.session.is_none() {
            return;
        }
        let Ok(Some(task)) = self.state.store.get(&run.task_id).await else {
            return;
        };
        let limits = match self
            .wiring
            .intent()
            .budget_limits(&task.id, &task.scope)
            .await
        {
            Ok(limits) => limits,
            Err(e) => {
                tracing::warn!(run = run.id, "could not ask what the run may cost: {e}");
                return;
            }
        };
        if !limits.iter().any(|limit| limit.run_usd.is_some()) {
            return;
        }
        self.snapshot_usage(run, SnapshotPoint::Checked).await;
        // It may have reported while it was being asked.
        let Ok(run) = self.require_run(&run.id).await else {
            return;
        };
        if run.status != RunStatus::Running {
            return;
        }
        let accounts = self.wiring.snapshot().config.infrastructure.billing();
        let Some(spend) = budget_hold::run_spend(
            &limits,
            run.usage.as_ref(),
            run.provider_account.as_deref(),
            &accounts,
        ) else {
            return;
        };
        let (cost, limit, scope) = (spend.cost_usd, spend.limit_usd, &spend.scope);
        if spend.over() {
            let why = format!(
                "cost ${cost:.2} so far, more than the ${limit:.2} the budget of {scope} lets one run cost; stopped. \
                 The agent may have been working -- look at what it left before starting it again."
            );
            self.fail_run(&run.id, FailKind::CostLimit, &why).await;
        } else if spend.nearly() && run.cost_warned_at.is_none() {
            let Some(session) = &run.session else { return };
            let used = format!(
                "${cost:.2} of the ${limit:.2} the budget of {scope} lets one run cost is used"
            );
            let said = match self
                .wiring
                .l3()
                .port()
                .message(session, &factory_agents::adapter::cost_warning(limit, cost))
                .await
            {
                // It sits on a prompt: the next look tries again.
                Ok(false) => return,
                Ok(true) => format!("{used}; told the agent to save its work and report"),
                Err(e) => format!("{used}, and the agent could not be warned: {e}"),
            };
            self.patch_run(
                &run,
                RunPatch {
                    cost_warned_at: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await;
            self.entry(
                &run.task_id,
                TaskEntry::new("daemon", "cost_warning", said).in_run(&run.id),
            )
            .await;
        }
    }
}

fn held_by(hold: BudgetWait) -> FactoryError {
    FactoryError::BudgetHeld {
        budget: hold.id,
        scope: hold.scope,
        until: hold.until,
    }
}

fn day(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d").to_string()
}

#[cfg(test)]
#[path = "budget_hold_tests.rs"]
mod tests;
