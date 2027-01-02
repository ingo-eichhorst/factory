//! Live spend and immutable dispatch/attestation evidence, owned by L4.
//! Only own stores and a current plain scope tree cross this boundary.
use crate::{
    control_plan::{self, RequiredStep},
    evidence_store::RunEvidenceStore,
    plan_price::{self, Accounts},
    run::{Run, RunStatus},
    standing_usage::{add_standing, store::StandingUsageStore, StandingUsage},
    store::TaskStore,
    task::{Task, TaskFilter},
    usage::{CostGroupBy, CostReport, CostReportExt, CostRow, CostRowExt, SpendQuery},
    window::Window,
    workflow_store::WorkflowStore,
};
use async_trait::async_trait;
use chrono::{Duration, Utc};
use factory_kernel::{AttestedRun, FactoryError, Provide, Result, ScopeTree};
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_WINDOW_DAYS: i64 = 30;
/// A task has no explicit issue label, distinct from a deleted task.
pub const NO_ISSUE: &str = "(no issue)";
/// A known task is standalone, distinct from a deleted task's unknown workflow.
pub const NO_WORKFLOW: &str = "(no workflow)";
/// What standing agents used belongs to no task, so to none of its groups (#467).
pub const STANDING_AGENTS: &str = "(standing agents)";

pub struct AttestedQuery {
    pub scopes: Option<BTreeSet<String>>,
    pub categories: Option<BTreeSet<String>>,
    pub window: Window,
}

pub use factory_kernel::ProductionQuery;
pub struct ProcessMetricsQuery {
    pub scope: Option<String>,
    pub now: chrono::DateTime<Utc>,
    /// Plain duration input, projected from the outside request vocabulary.
    pub window_days: Option<i64>,
    pub names: BTreeSet<String>,
}

pub struct MeasurementProvider<'a> {
    pub(crate) store: &'a dyn TaskStore,
    workflows: &'a WorkflowStore,
    evidence: &'a RunEvidenceStore,
    standing: &'a StandingUsageStore,
    pub(crate) scopes: ScopeTree,
    /// The standing agents, by scope and name, that are to open tasks for their
    /// own work (#476), as they are declared now.
    pub(crate) tracked: std::collections::BTreeSet<(String, String)>,
    accounts: Accounts,
}
impl<'a> MeasurementProvider<'a> {
    pub fn new(
        store: &'a dyn TaskStore,
        workflows: &'a WorkflowStore,
        evidence: &'a RunEvidenceStore,
        standing: &'a StandingUsageStore,
        scopes: ScopeTree,
    ) -> Self {
        Self {
            store,
            workflows,
            evidence,
            standing,
            scopes,
            tracked: Default::default(),
            accounts: Accounts::new(),
        }
    }

    pub fn tracking(self, tracked: std::collections::BTreeSet<(String, String)>) -> Self {
        Self { tracked, ..self }
    }

    /// How each account is paid for. Only spend at the plan's price asks.
    pub fn with_accounts(mut self, accounts: Accounts) -> Self {
        self.accounts = accounts;
        self
    }
}
impl factory_kernel::FactProvider for MeasurementProvider<'_> {
    type Level = factory_kernel::L4;
}
impl MeasurementProvider<'_> {
    /// The only spend aggregation, owned by L4; every consumer uses its typed port.
    async fn spend(&self, q: &SpendQuery) -> Result<CostReport> {
        let to = q.to.unwrap_or_else(Utc::now);
        let from = q.from.unwrap_or(to - Duration::days(DEFAULT_WINDOW_DAYS));
        if from >= to {
            return Err(FactoryError::BadRequest(format!(
                "the window is empty: {from} is not before {to}"
            )));
        }
        let snapshot = &self.scopes;
        // A scope means its whole subtree, the reading Operations, Policy
        // and Scenarios give it; a name that resolves to nothing is refused.
        let (scope_name, members) = match q.scope.as_deref() {
            None => (None, None),
            Some(name) => {
                let asked = snapshot.scope(name)?;
                let mut members: BTreeSet<String> = snapshot
                    .scopes
                    .iter()
                    .filter(|scope| {
                        scope.path == asked.path
                            || snapshot
                                .ancestors_of(scope)
                                .iter()
                                .any(|parent| parent.path == asked.path)
                    })
                    .map(|scope| scope.name.clone())
                    .collect();
                members.insert(asked.name.clone());
                (Some(asked.name.clone()), Some(members))
            }
        };

        let mut runs = match q.direct_only {
            false => self.store.runs_between(from, to).await?,
            true => Vec::new(),
        };
        // What permanent agents did as tasks of their own (#476). Their use is
        // in the same sums, as it was when it had no task; like the rest of a
        // standing agent's it is no finished run's.
        if q.basis == factory_kernel::SpendBasis::Started {
            runs.extend(self.store.direct_runs_between(from, to).await?);
        }
        let runs: Vec<Run> = runs
            .into_iter()
            .filter(|r| match q.basis {
                factory_kernel::SpendBasis::Started => r.started_at >= from && r.started_at < to,
                factory_kernel::SpendBasis::Finished => {
                    r.status.is_terminal() && r.ended_at.is_some_and(|end| end > from && end <= to)
                }
            })
            .collect();
        let mut tasks: BTreeMap<String, Option<Task>> = BTreeMap::new();
        for run in &runs {
            if !tasks.contains_key(&run.task_id) {
                let task = self.store.get(&run.task_id).await?;
                tasks.insert(run.task_id.clone(), task);
            }
        }

        // Every workflow definition a task in this window points to, looked
        // up once per id and cached -- the `tasks` map's own pattern above.
        // Only built for `CostGroupBy::Workflow`, so no other grouping pays
        // for a workflow store round trip it never asked for. A deleted
        // definition (`get_definition` answers `None`, or errors) caches as
        // `None`: the group still keys by `workflow_id`, just unlabelled.
        let mut workflow_names: BTreeMap<String, Option<String>> = BTreeMap::new();
        if q.group_by == CostGroupBy::Workflow {
            for task in tasks.values().flatten() {
                let Some(origin) = &task.workflow_origin else {
                    continue;
                };
                if workflow_names.contains_key(&origin.workflow_id) {
                    continue;
                }
                let name = self
                    .workflows
                    .get_definition(&origin.workflow_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|def| def.name);
                workflow_names.insert(origin.workflow_id.clone(), name);
            }
        }

        // By the newest reading in each of their rows; they start no run and
        // finish none, so a cohort of finished runs has none of it (#467).
        let standing: Vec<StandingUsage> = match q.basis {
            factory_kernel::SpendBasis::Started => self.standing.between(from, to).await?,
            factory_kernel::SpendBasis::Finished => Vec::new(),
        };
        let standing: Vec<StandingUsage> = match (q.direct_only, q.counts.is_api()) {
            (true, _) => Vec::new(),
            (false, true) => standing,
            (false, false) => standing
                .iter()
                .map(|used| plan_price::standing(used, q.counts, &self.accounts).into_owned())
                .collect(),
        };
        let scope_gone = |row: &&StandingUsage| snapshot.scope(&row.scope).is_err();
        let agents_in_gone_scopes = |rows: &mut dyn Iterator<Item = &StandingUsage>| {
            rows.filter(scope_gone).map(|row| row.agent.as_str()).collect::<BTreeSet<_>>().len() as u32
        };

        let now = Utc::now();
        // A deleted task, failed lookup or removed scope cannot establish
        // which subtree owns the run. Preserve that uncertainty separately
        // from scoped sums so a budget never treats it as free.
        let unattributed_runs = runs
            .iter()
            .filter(|run| {
                tasks
                    .get(&run.task_id)
                    .and_then(Option::as_ref)
                    .is_none_or(|task| snapshot.scope(&task.scope).is_err())
            })
            .count()
            .min(u32::MAX as usize) as u32;
        let unattributed_runs = unattributed_runs.saturating_add(agents_in_gone_scopes(&mut standing.iter()));
        let mut rows: BTreeMap<String, CostRow> = BTreeMap::new();
        let mut total = CostRow::new("total", None);
        // `median_actual_over_expected` (`#168`) needs every ratio at once
        // (a nearest-rank median), so each group's own ratios are gathered
        // here and folded into its `CostRow` after the loop, rather than
        // carried on the row itself the way a running sum would be.
        let mut ratios: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        let mut total_ratios: Vec<f64> = Vec::new();
        let mut daily: BTreeMap<chrono::NaiveDate, factory_kernel::DailySpend> = BTreeMap::new();
        let mut cohort = Vec::new();
        for run in &runs {
            let task = tasks.get(&run.task_id).and_then(Option::as_ref);
            let day = run.started_at.date_naive();
            let daily_row = daily
                .entry(day)
                .or_insert_with(|| factory_kernel::DailySpend {
                    day,
                    spent: CostRow::new(day.to_string(), None),
                    unattributed_runs: 0,
                });
            if task.is_none_or(|task| snapshot.scope(&task.scope).is_err()) {
                daily_row.unattributed_runs = daily_row.unattributed_runs.saturating_add(1);
            }
            if let Some(members) = &members {
                // A deleted task's scope is unknown, so it is in no scope.
                if !task.is_some_and(|t| members.contains(&snapshot.canonical_scope_name(&t.scope)))
                {
                    continue;
                }
            }
            let (key, label) = group_key(
                q.group_by,
                run,
                task,
                |s| snapshot.canonical_scope_name(s),
                &workflow_names,
            );
            // Direct work has no share of a plan, as the standing agent it
            // belongs to has none: at the plan's price its cost is unknown.
            let usage = run.usage.as_ref().map(|usage| {
                plan_price::run(
                    usage,
                    run.provider_account.as_deref(),
                    q.counts,
                    &self.accounts,
                )
            });
            let usage = usage.as_deref();
            if run.is_direct() {
                rows.entry(key.clone())
                    .or_insert_with(|| CostRow::new(key, label))
                    .add_direct(usage);
                total.add_direct(usage);
                daily_row.spent.add_direct(usage);
                continue;
            }
            if q.basis == factory_kernel::SpendBasis::Finished {
                cohort.push(run.clone());
            }
            let terminal_wall = run.status.is_terminal().then(|| {
                (run.ended_at.unwrap_or(now) - run.started_at)
                    .num_seconds()
                    .max(0) as u64
            });
            if let (Some(estimate), Some(wall)) = (run.original_estimate.as_ref(), terminal_wall) {
                if estimate.time.expected > 0 {
                    let ratio = wall as f64 / estimate.time.expected as f64;
                    ratios.entry(key.clone()).or_default().push(ratio);
                    total_ratios.push(ratio);
                }
            }
            let row = rows
                .entry(key.clone())
                .or_insert_with(|| CostRow::new(key, label));
            row.add(usage);
            row.add_estimate(run.original_estimate.as_ref(), terminal_wall);
            total.add(usage);
            total.add_estimate(run.original_estimate.as_ref(), terminal_wall);
            daily_row.spent.add(usage);
        }
        let mut by_key: BTreeMap<String, Vec<&StandingUsage>> = BTreeMap::new();
        let mut by_day: BTreeMap<chrono::NaiveDate, Vec<&StandingUsage>> = BTreeMap::new();
        for used in &standing {
            by_day.entry(used.at.date_naive()).or_default().push(used);
        }
        let counted = |used: &&StandingUsage| {
            let scope = snapshot.canonical_scope_name(&used.scope);
            members.as_ref().is_none_or(|members| members.contains(&scope))
        };
        for used in standing.iter().filter(counted) {
            let scope = snapshot.canonical_scope_name(&used.scope);
            by_key.entry(standing_key(q.group_by, used, scope)).or_default().push(used);
        }
        for (key, used) in by_key {
            add_standing(rows.entry(key.clone()).or_insert_with(|| CostRow::new(key, None)), used);
        }
        add_standing(&mut total, standing.iter().filter(counted));
        for (day, used) in by_day {
            let row = daily.entry(day).or_insert_with(|| factory_kernel::DailySpend {
                day,
                spent: CostRow::new(day.to_string(), None),
                unattributed_runs: 0,
            });
            row.unattributed_runs =
                row.unattributed_runs.saturating_add(agents_in_gone_scopes(&mut used.iter().copied()));
            add_standing(&mut row.spent, used.into_iter().filter(counted));
        }
        let median = |values: &mut [f64]| {
            (!values.is_empty()).then(|| {
                values.sort_by(f64::total_cmp);
                values[factory_kernel::nearest_rank(values.len(), 0.5)]
            })
        };
        for row in rows.values_mut() {
            if let Some(values) = ratios.get_mut(&row.key) {
                row.median_actual_over_expected = median(values);
            }
        }
        total.median_actual_over_expected = median(&mut total_ratios);
        let mut rows: Vec<CostRow> = rows.into_values().collect();
        CostReport::sort_rows(&mut rows);
        let finished = if q.basis == factory_kernel::SpendBasis::Finished {
            let figure = |id: &str, missing: u32| {
                let mut f = crate::usage::usage_metric_in_window(id, &cohort, from, to)
                    .expect("the two usage metric names are compiled-in vocabulary");
                let unattributed = if scope_name.is_some() {
                    unattributed_runs
                } else {
                    0
                };
                if missing > 0 || total.runs_partial > 0 || unattributed > 0 {
                    let coverage = format!("{missing} unmeasured, {} partial, {unattributed} unattributed finished runs; measured-subset figures are not a complete forecasting baseline", total.runs_partial);
                    f.reason = Some(match f.reason {
                        Some(reason) => format!("{reason}; {coverage}"),
                        None => coverage,
                    });
                }
                if f.value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                    f.value = None;
                    f.reason = Some("the measured result is not finite and nonnegative".into());
                }
                factory_kernel::SpendFigure {
                    value: f.value,
                    reason: f.reason,
                    as_of: f.as_of,
                }
            };
            Some(factory_kernel::FinishedSpend {
                unit_cost: figure(
                    "unit_cost",
                    total.runs_unknown.saturating_add(total.runs_cost_unknown),
                ),
                tokens_per_run: figure(
                    "tokens_per_run",
                    total
                        .runs_unknown
                        .saturating_add(total.runs_tokens_incomplete),
                ),
            })
        } else {
            None
        };
        Ok(CostReport {
            basis: q.basis,
            finished,
            group_by: q.group_by,
            from,
            to,
            scope: scope_name,
            rows,
            total,
            unattributed_runs,
            daily: daily
                .into_values()
                .filter(|day| {
                    let spent = &day.spent;
                    spent.runs > 0 || !spent.standing.is_empty() || !spent.direct.is_empty() || day.unattributed_runs > 0
                })
                .collect(),
        })
    }
    /// Finished runs in (from, to], with exact canonical scopes/categories.
    /// Frozen dispatch-time requirements and one batch of attestations are
    /// carried unchanged; bench attempts never enter the denominator.
    async fn attested_runs(
        &self,
        scopes: Option<&BTreeSet<String>>,
        categories: Option<&BTreeSet<String>>,
        window: Window,
    ) -> Result<Vec<AttestedRun>> {
        let mut runs = self.store.runs_between(window.from, window.to).await?;
        runs.retain(|r| r.ended_at.is_some_and(|ended| window.contains(ended)));
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let snapshot = &self.scopes;
        let tasks = self.store.list(&TaskFilter::default()).await?;
        let tasks_by_id: BTreeMap<&str, &Task> = tasks.iter().map(|t| (t.id.as_str(), t)).collect();

        struct Resolved {
            run_id: String,
            task_id: String,
            scope: String,
            category: String,
            agent: String,
            status: RunStatus,
            ended_at: chrono::DateTime<Utc>,
            fail_kind: Option<crate::run::FailKind>,
            required_steps: Vec<RequiredStep>,
        }
        let mut resolved = Vec::new();
        for run in runs {
            let Some(task) = tasks_by_id.get(run.task_id.as_str()) else {
                continue;
            };
            if task.bench_origin.is_some() {
                continue;
            }
            let scope = snapshot.canonical_scope_name(&task.scope);
            if let Some(scopes) = scopes {
                if !scopes.contains(&scope) {
                    continue;
                }
            }
            let category = control_plan::effective_category(task.category.as_deref()).to_string();
            if let Some(categories) = categories {
                if !categories.contains(&category) {
                    continue;
                }
            }
            resolved.push(Resolved {
                run_id: run.id.clone(),
                task_id: task.id.clone(),
                scope,
                category,
                agent: run.agent.clone(),
                status: run.status,
                ended_at: run.ended_at.expect("retained above"),
                fail_kind: run.fail_kind,
                required_steps: run.required_steps.clone(),
            });
        }
        if resolved.is_empty() {
            return Ok(Vec::new());
        }
        let run_ids: Vec<String> = resolved.iter().map(|r| r.run_id.clone()).collect();
        let mut attestations_by_run = self.evidence.step_attestations_for(&run_ids).await?;
        Ok(resolved
            .into_iter()
            .map(|r| AttestedRun {
                attestations: attestations_by_run.remove(&r.run_id).unwrap_or_default(),
                run_id: r.run_id,
                task_id: r.task_id,
                scope: r.scope,
                category: r.category,
                agent: r.agent,
                status: r.status,
                ended_at: r.ended_at,
                fail_kind: r.fail_kind,
                required_steps: r.required_steps,
            })
            .collect())
    }
}
#[async_trait]
impl Provide<CostReport> for MeasurementProvider<'_> {
    type Query = SpendQuery;
    type Value = CostReport;
    type Error = FactoryError;
    async fn get(&self, q: &SpendQuery) -> Result<CostReport> {
        self.spend(q).await
    }
}

#[async_trait]
impl Provide<AttestedRun> for MeasurementProvider<'_> {
    type Query = AttestedQuery;
    type Value = Vec<AttestedRun>;
    type Error = FactoryError;
    async fn get(&self, q: &AttestedQuery) -> Result<Self::Value> {
        self.attested_runs(q.scopes.as_ref(), q.categories.as_ref(), q.window)
            .await
    }
}

/// The group a standing agent's use is in. Its own row wherever a group
/// means runs, so that nobody reads the two as one.
fn standing_key(group_by: CostGroupBy, used: &StandingUsage, scope: String) -> String {
    match group_by {
        CostGroupBy::Scope => scope,
        CostGroupBy::Provider => used.provider_account.clone().unwrap_or_else(|| "(unknown provider)".into()),
        CostGroupBy::Agent => format!("{scope}/{} (standing)", used.name),
        CostGroupBy::Task | CostGroupBy::Issue | CostGroupBy::Workflow => STANDING_AGENTS.into(),
    }
}

/// Which group a run falls in, and a readable label when the key is an id.
/// `workflow_names` is `spend`'s own memoised `workflow_id -> definition
/// name` lookup -- empty, and never consulted, for every grouping but
/// `Workflow`.
fn group_key(
    group_by: CostGroupBy,
    run: &Run,
    task: Option<&Task>,
    canonical: impl Fn(&str) -> String,
    workflow_names: &BTreeMap<String, Option<String>>,
) -> (String, Option<String>) {
    match group_by {
        CostGroupBy::Task => (
            run.task_id.clone(),
            Some(
                task.map(|t| t.title.clone())
                    .unwrap_or_else(|| "(deleted task)".into()),
            ),
        ),
        // A standing agent's own work is beside its other use, which has no
        // issue and no workflow either (#476).
        CostGroupBy::Issue | CostGroupBy::Workflow if run.is_direct() => (STANDING_AGENTS.into(), None),
        CostGroupBy::Agent if run.is_direct() => (
            format!("{}/{} (standing)", task.map(|t| canonical(&t.scope)).unwrap_or_else(|| "?".into()), run.agent),
            None,
        ),
        CostGroupBy::Issue => (
            task.and_then(|t| t.labels.get("issue"))
                .map(|n| format!("issue={n}"))
                .unwrap_or_else(|| NO_ISSUE.into()),
            None,
        ),
        CostGroupBy::Scope => (
            task.map(|t| canonical(&t.scope))
                .unwrap_or_else(|| "(deleted task)".into()),
            None,
        ),
        CostGroupBy::Agent => (
            format!(
                "{}/{}",
                task.map(|t| canonical(&t.scope))
                    .unwrap_or_else(|| "?".into()),
                run.agent
            ),
            None,
        ),
        CostGroupBy::Provider => (
            run.provider_account
                .clone()
                .unwrap_or_else(|| "(unknown provider)".into()),
            None,
        ),
        // A deleted task's workflow is unknown, so it is never `NO_WORKFLOW`
        // -- that means "standalone", a positive fact a deleted task cannot
        // offer.
        CostGroupBy::Workflow => match task {
            None => ("(deleted task)".into(), None),
            Some(t) => match &t.workflow_origin {
                None => (NO_WORKFLOW.into(), None),
                Some(origin) => (
                    origin.workflow_id.clone(),
                    workflow_names.get(&origin.workflow_id).cloned().flatten(),
                ),
            },
        },
    }
}
