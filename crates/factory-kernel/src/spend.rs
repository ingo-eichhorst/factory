//! Plain L4 spend schema (#164/#193). Aggregation and evaluation stay in their owners.
use chrono::{DateTime, Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};

/// What `factory cost` and `GET /api/costs` group by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostGroupBy {
    #[default]
    Task,
    /// The task's `issue=<n>` label.
    Issue,
    Scope,
    /// The agent that ran it, within its scope -- `scope/agent`, since an
    /// agent's name is only unique inside one.
    Agent,
    /// The configured provider account snapshotted on the run.
    Provider,
    /// The task's `workflow_origin.workflow_id`, when it has one (#164).
    Workflow,
}

impl CostGroupBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Issue => "issue",
            Self::Scope => "scope",
            Self::Agent => "agent",
            Self::Provider => "provider",
            Self::Workflow => "workflow",
        }
    }
}

impl std::str::FromStr for CostGroupBy {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "task" => Self::Task,
            "issue" => Self::Issue,
            "scope" => Self::Scope,
            "agent" => Self::Agent,
            "provider" => Self::Provider,
            "workflow" => Self::Workflow,
            other => return Err(format!(
                "cannot group costs by {other:?}: use task, issue, scope, agent, provider or workflow"
            )),
        })
    }
}

/// Token sums, where each is the total over the runs that knew it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenSums {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

/// What the standing agents in a group add to its sums (#467). They have no
/// run, so they are counted apart, as agents.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StandingSpend {
    /// Standing agents that used something, or whose use nobody could say.
    pub agents: u32,
    /// Of those, with no cost anybody could say.
    pub unknown: u32,
    /// Of those, with a cost that is a lower bound.
    pub partial: u32,
    /// Of those, with tokens of some type that nobody could say.
    pub tokens_incomplete: u32,
    /// Their part of the row's `cost_usd`.
    pub cost_usd: f64,
}

impl StandingSpend {
    pub fn is_empty(&self) -> bool {
        self.agents == 0
    }
}

/// What the tasks that permanent agents opened for their own work add to a
/// group's sums (#476). Their tokens were the standing agents' before they
/// were a task's, and are counted in one of the two: a total is the same
/// whether an agent opens tasks or not.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DirectSpend {
    pub tasks: u32,
    /// Of those, with a use nobody could say. It is then among the standing
    /// agents', so the sum is not short by it.
    pub unknown: u32,
    /// Of those, with a cost that is a lower bound.
    pub partial: u32,
    /// Of those, with tokens that were read and no price for them. Their cost
    /// is in no sum.
    #[serde(default)]
    pub cost_unknown: u32,
    /// Their part of the row's `cost_usd`.
    pub cost_usd: f64,
}

impl DirectSpend {
    /// Those whose cost is in the sums.
    pub fn costed(&self) -> u32 {
        self.tasks.saturating_sub(self.unknown).saturating_sub(self.cost_unknown)
    }

    pub fn is_empty(&self) -> bool {
        self.tasks == 0
    }
}

/// One group's sums. Every sum is over the runs that knew that number, and
/// the counts beside it say how many did not -- a run whose usage is
/// unknown is counted, never silently dropped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CostRow {
    pub key: String,
    /// Something readable for `key` when it is an id -- a task's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub runs: u32,
    /// Runs whose usage could not be measured at all.
    pub runs_unknown: u32,
    /// Measured runs whose figures are a lower bound.
    pub runs_partial: u32,
    /// Runs of an agent that starts no model: a measured zero. They say
    /// nothing about how well the others are measured (#471).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub runs_no_model: u32,
    pub tokens: TokenSums,
    /// Measured runs with at least one token type unknown, so `tokens` is
    /// short by whatever they used of it.
    pub runs_tokens_incomplete: u32,
    pub cost_usd: f64,
    /// Measured runs with no cost, so `cost_usd` is short by theirs.
    pub runs_cost_unknown: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pricing_sources: Vec<String>,
    /// Runs with an `original_estimate` at all -- `#168`'s estimate-vs-actual,
    /// alongside the usage sums above rather than replacing them. A run with
    /// no estimate is in neither this nor `within_range`: it has no range to
    /// have missed. `#[serde(default)]`: absent on every report from before
    /// this existed.
    #[serde(default)]
    pub estimated_runs: u32,
    /// Of `estimated_runs`, how many are terminal with a wall time inside
    /// their own `[low, high]`. A run still going is counted in
    /// `estimated_runs` but not here -- it has no actual yet to compare.
    #[serde(default)]
    pub within_range: u32,
    /// The nearest-rank median, over `estimated_runs`' own terminal ones, of
    /// actual wall seconds over the estimate's `expected` -- 1.0 is exactly
    /// on the mark, over 1.0 ran long. `None` with nothing to take a median
    /// of, never 0 or 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_actual_over_expected: Option<f64>,
    /// The standing agents in these sums, beside the runs.
    #[serde(default, skip_serializing_if = "StandingSpend::is_empty")]
    pub standing: StandingSpend,
    /// Permanent agents' own work in these sums, also beside the runs: `runs`
    /// and every figure about estimates are about dispatched ones alone.
    #[serde(default, skip_serializing_if = "DirectSpend::is_empty")]
    pub direct: DirectSpend,
}

impl CostRow {
    pub fn new(key: impl Into<String>, label: Option<String>) -> Self {
        Self {
            key: key.into(),
            label,
            ..Default::default()
        }
    }
}

/// UTC run-start day, not the day a charge was billed by a provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailySpend {
    pub day: chrono::NaiveDate,
    pub spent: CostRow,
    pub unattributed_runs: u32,
}

/// Spend surfaces charge runs by start time. Measured forecasting inputs
/// preserve the usage metrics' finished-run cohort and `(from, to]` window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpendBasis {
    #[default]
    Started,
    Finished,
}

fn is_started(basis: &SpendBasis) -> bool {
    *basis == SpendBasis::Started
}

/// Plain shared spend query (#164/#193): runs that started in `[from, to)`
/// (`from` defaults to thirty days before `to`, `to` to now), narrowed to
/// `scope`'s own subtree when given, summed per `group_by`. Plain serde
/// data -- the same shape whether it comes off the wire (`Request::Costs`)
/// or is built in-process (`cost_week`). Evaluation stays with each owner.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SpendQuery {
    #[serde(default)]
    pub basis: SpendBasis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DateTime<Utc>>,
    #[serde(default)]
    pub group_by: CostGroupBy,
    /// Only what permanent agents did as tasks of their own (#476).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_only: bool,
    /// What a run and a standing agent are counted at (#471).
    #[serde(default, skip_serializing_if = "SpendPrice::is_api")]
    pub counts: SpendPrice,
}

/// What spend is counted at (#471). Neither is ever a fallback for the
/// other: what has no figure of the kind asked for is unknown.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SpendPrice {
    /// The API list price of the tokens, whoever pays how. Work on a
    /// subscription counts at what it would have cost there.
    #[default]
    ApiPrice,
    /// What the account is paid: the share of the plan's price for work on a
    /// subscription, and the API price for work on a key.
    PlanPrice,
}

impl SpendPrice {
    pub fn is_api(&self) -> bool {
        *self == Self::ApiPrice
    }

    /// In words, for every place that shows a figure.
    pub fn words(self) -> &'static str {
        match self {
            Self::ApiPrice => "API list price, also for work on a subscription",
            Self::PlanPrice => "share of the plan price; work on an API key at its price",
        }
    }
}

/// A UTC calendar month up to now: the window of a budget.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Month {
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub as_of: DateTime<Utc>,
}

impl Month {
    pub fn at(now: DateTime<Utc>) -> Result<Self, String> {
        let first = |year, month| Utc.with_ymd_and_hms(year, month, 1, 0, 0, 0).single();
        let from = first(now.year(), now.month())
            .ok_or("month start is outside the supported date range")?;
        let (year, next) = if now.month() == 12 {
            (now.year().checked_add(1).ok_or("year overflow")?, 1)
        } else {
            (now.year(), now.month() + 1)
        };
        let until = first(year, next).ok_or("month end is outside the supported date range")?;
        Ok(Self {
            from,
            until,
            as_of: now,
        })
    }

    pub fn elapsed_fraction(&self) -> f64 {
        let elapsed = (self.as_of - self.from).num_milliseconds().max(0) as f64;
        let total = (self.until - self.from).num_milliseconds() as f64;
        if total <= 0.0 {
            return 0.0;
        }
        (elapsed / total).clamp(0.0, 1.0)
    }

    /// `2027-01`: the month as a name.
    pub fn name(&self) -> String {
        self.from.format("%Y-%m").to_string()
    }
}

/// One authored budget as plain input to L4, which decides with it at
/// dispatch and while a run goes (#471). L6 owns the file it comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetLimit {
    /// The id of the scope it is written for.
    pub id: String,
    pub scope: String,
    pub monthly_usd: f64,
    pub counts: SpendPrice,
    /// Whether reaching it holds new runs. Reporting alone is the default.
    pub holds: bool,
    /// The most one run may cost.
    pub run_usd: Option<f64>,
}

/// The budgets asked about, as authored; L4 adds what it measured.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BudgetHoldsQuery {
    pub limits: Vec<BudgetLimit>,
    /// Tasks the budgets leave alone, as somebody wrote their ids down.
    pub exempt_tasks: Vec<String>,
    pub now: Option<DateTime<Utc>>,
}

/// What L4 does about the budgets that may hold (#471): the ones that have
/// reached their limit this month, and nothing about the others.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BudgetHoldsFact {
    pub holds: Vec<BudgetHold>,
    /// Which of the exempted ids no task has: those exempt nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_tasks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetHold {
    /// The id of the scope the budget is written for.
    pub id: String,
    /// Tasks that wait for it now.
    pub waiting: u32,
    /// When new runs start again by themselves: the end of the month.
    pub until: DateTime<Utc>,
    /// Set when a person let work go on in spite of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub released: Option<BudgetRelease>,
}

/// A person's word that work goes on although a budget has reached its
/// limit: one task's, or the whole budget's, until the month is over.
/// Append-only (#471).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetRelease {
    pub id: String,
    /// The scope id of the budget, when the whole budget is released.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<String>,
    /// The task, when it is one task that may run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// The first moment it no longer holds.
    pub until: DateTime<Utc>,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpendFigure {
    pub value: Option<f64>,
    pub reason: Option<String>,
    pub as_of: Option<DateTime<Utc>>,
}

/// Measured-subset values never conceal incomplete cohort coverage: the
/// reason names missing/partial/unattributed observations when applicable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinishedSpend {
    pub unit_cost: SpendFigure,
    pub tokens_per_run: SpendFigure,
}

/// Live L4 spend, with backward-compatible cost API JSON. Totals contain only known
/// amounts; the adjacent unknown/partial counters are part of the fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostReport {
    #[serde(default, skip_serializing_if = "is_started")]
    pub basis: SpendBasis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<FinishedSpend>,
    pub group_by: CostGroupBy,
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Most expensive first.
    pub rows: Vec<CostRow>,
    pub total: CostRow,
    /// Runs, and standing agents, whose scope cannot be recovered from a
    /// task/current scope.
    /// For a narrowed query they are not in its sums but could belong to
    /// that subtree. All-instance sums still include these runs normally.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unattributed_runs: u32,
    /// Read-on-request history; no second aggregate store or repricing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub daily: Vec<DailySpend>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}
