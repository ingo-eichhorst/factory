//! A metric is a named, documented projection over data Factory already
//! records -- never a query language, so this stays inside design §8 the
//! same way `policy.rs` does. The registry ([`registry`]) is the fixed,
//! v1 vocabulary of metrics the Goals tab (`#99`) and the Scenarios tab
//! (`#100`) both read a KR or a driver from; [`resolve`] is how a metric
//! id an author typed into a YAML file (`goals.rs`'s `metric:` field, or a
//! scenario driver) turns into the definition that describes it, or a
//! reason it can't yet.
//!
//! ## What lives here, and what does not
//!
//! This module only carries the *vocabulary* -- what a metric means, its
//! unit, which way is better, and whether it is computed yet -- plus the
//! pure types a computed value or a time series come back as
//! ([`MetricValue`], [`MetricSeries`]) and a couple of pure helpers over
//! them ([`trend`]). It never reads a `Run`, a `Task`, a `PolicyReport` or
//! anything else Factory stores. L5's [`crate::metrics_service`] owns the
//! live gathering and computation, through typed lower facts and same-level
//! knowledge/benchmark calls. This module remains the pure vocabulary.
//!
//! ## Families and bound ids
//!
//! Most v1 metrics are fixed, no-parameter names (`throughput_week`,
//! `first_pass_yield`, `scrap_rate`). A few are *families*: one shape of
//! metric repeated once per framework, dataset, or goal -- `compliance.cra`
//! and `compliance.dsgvo` are both instances of the family the registry
//! lists as `compliance.<framework>`. [`registry`] lists a family under its
//! own pattern, placeholder segments spelled `<name>`; [`resolve`] takes a
//! concrete [`MetricId`] like `compliance.cra`, matches it against every
//! family's pattern (exact segment count, literal segments equal,
//! placeholder segments bind to anything), and returns the [`MetricDef`]
//! with that instance's id, title and description filled in. A `<name>`
//! placeholder is never itself a legal [`MetricId`] segment, so a pattern
//! and a bound id are never mistaken for each other by shape alone.
//!
//! `goal_tasks_done.<objective>.<kr>` is the one family a key result is
//! expected to reference *unbound* -- `goals.rs`'s
//! `KeyResult::bound_metric` is what fills in a KR's own objective and key
//! result id, so an author just writes `metric: goal_tasks_done` once per
//! KR rather than repeating both ids. This module has no notion of a KR at
//! all; binding stays entirely in `goals.rs`, which is the only crate-
//! internal caller allowed to depend on this one (never the other way).
//!
//! ## Deviation from the issue text
//!
//! The issue (and the task that carries it) describes a [`MetricId`]
//! segment as `[a-z0-9_]+`. That shape cannot hold a bound parameter,
//! though: a framework or dataset name is `dataset::is_slug`
//! (`[a-z0-9][a-z0-9-]*`, hyphens, no underscore), and the issue's own
//! example objective and key-result ids (`ship-compliant`,
//! `cra-open-zero`) are hyphenated too. [`MetricId`] widens the charset to
//! `[a-z0-9][a-z0-9_-]*` per segment instead, so a bound id can embed
//! either style of name unmodified. A family's own name segment
//! (`throughput_week`, `goal_tasks_done`) still reads as snake_case by
//! convention; nothing here enforces that convention specifically.

use chrono::{DateTime, NaiveDate, Utc};
use factory_kernel::Duration;
use serde::{Deserialize, Serialize};

// =========================================================== MetricsWindow

/// The dashboard-wide interval a metrics request may select. Leaving it
/// absent preserves each metric's established default; selecting one makes
/// every run-backed metric read the same trailing interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MetricsWindow {
    #[serde(rename = "day")]
    Day,
    #[serde(rename = "14d")]
    FourteenDays,
    #[serde(rename = "90d")]
    NinetyDays,
}

impl MetricsWindow {
    pub fn days(self) -> i64 {
        match self {
            Self::Day => 1,
            Self::FourteenDays => 14,
            Self::NinetyDays => 90,
        }
    }
}

impl std::fmt::Display for MetricsWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Day => "day",
            Self::FourteenDays => "14d",
            Self::NinetyDays => "90d",
        })
    }
}

impl std::str::FromStr for MetricsWindow {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "day" => Ok(Self::Day),
            "14d" => Ok(Self::FourteenDays),
            "90d" => Ok(Self::NinetyDays),
            _ => Err(format!(
                "{value:?} is not a metrics window; expected day, 14d, or 90d"
            )),
        }
    }
}

// ================================================================ MetricId
pub use factory_kernel::MetricId;
#[cfg(test)]
use factory_kernel::is_metric_segment;

// =============================================================== registry

/// A metric's unit, for display only -- never used in a computation here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    /// 0..1, typically shown as a percentage.
    Ratio,
    /// A plain, unitless count.
    Count,
    /// A count already expressed as a weekly rate (`throughput_week`).
    PerWeek,
    /// The same as a daily rate (`owner_messages_per_day.<class>`).
    PerDay,
    Seconds,
    Hours,
    /// `backup_verified_age_days` (`#154`): a day is the unit a verification
    /// this stale is actually read in, never a fraction of an hour.
    Days,
    /// US dollars, API-equivalent (`unit_cost`) -- what the run's usage
    /// would have cost at the price table it was snapshotted with.
    Usd,
}

/// Whether a metric follows a requested scope subtree or deliberately stays
/// instance-wide. Carried on every registry definition so a caller never
/// mistakes an unscoped number for a scoped one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricCoverage {
    ScopeAware,
    InstanceWide,
}

/// Which direction is an improvement for this metric -- display and
/// authoring guidance (a UI arrow, a check that a key result's own
/// `baseline`/`target` run the way the metric actually improves), not
/// something a computation here reads: `goals::score`'s linear formula
/// already infers direction from the sign of `target - baseline` alone
/// and never consults this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Better {
    Higher,
    Lower,
}

/// One metric's definition: what it means, its unit, which way is better,
/// which Factory data it projects, and whether it is computed yet.
///
/// [`registry`] lists these with `id` as a family's own pattern
/// (`compliance.<framework>`) where the metric has parameters; [`resolve`]
/// returns one with `id` bound to the concrete [`MetricId`] it was asked
/// about, and `title`/`description` filled in for that instance.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MetricDef {
    pub id: String,
    pub title: String,
    pub description: String,
    pub unit: Unit,
    pub better: Better,
    pub coverage: MetricCoverage,
    /// Which Factory data this metric projects -- documentation for a
    /// person or an agent reading the registry, not a pointer this module
    /// itself follows; computing the value is `factory-daemon`'s job.
    pub source: &'static str,
    /// `false` for a metric this module can name but `factory-daemon`
    /// cannot compute yet -- see `unavailable_reason`. [`resolve`] refuses
    /// one of these with [`MetricError::Unavailable`] rather than handing
    /// back a definition nothing can fill in.
    pub available: bool,
    pub unavailable_reason: Option<&'static str>,
}

pub(crate) fn fixed(
    id: &str,
    title: &str,
    description: &str,
    unit: Unit,
    better: Better,
    source: &'static str,
) -> MetricDef {
    MetricDef {
        id: id.to_string(),
        title: title.to_string(),
        description: description.to_string(),
        unit,
        better,
        coverage: MetricCoverage::ScopeAware,
        source,
        available: true,
        unavailable_reason: None,
    }
}

pub(crate) fn instance_wide(mut def: MetricDef) -> MetricDef {
    def.coverage = MetricCoverage::InstanceWide;
    def
}

fn throughput_week_def() -> MetricDef {
    fixed(
        "throughput_week",
        "Throughput per week",
        "Finished runs in the trailing 7 days.",
        Unit::PerWeek,
        Better::Higher,
        "production.rs's daily grid (/api/production), summed over the trailing 7 days",
    )
}

fn first_pass_yield_def() -> MetricDef {
    fixed(
        "first_pass_yield",
        "First-pass yield",
        "Finished runs that ended done without being rework -- a re-attempt of work that did \
         not succeed, including workflow feedback rounds, not merely a repeat firing -- over finished, over the trailing 28 days. \
         Not `1 - reworked/finished`: a run scrapped on every attempt is `0.0` here, whatever \
         `reworked` says.",
        Unit::Ratio,
        Better::Higher,
        "production.rs's daily grid (/api/production): finished and first_pass, trailing 28 days",
    )
}

fn scrap_rate_def() -> MetricDef {
    fixed(
        "scrap_rate",
        "Scrap rate",
        "scrapped/finished, over the trailing 28 days.",
        Unit::Ratio,
        Better::Lower,
        "production.rs's daily grid (/api/production): finished and scrapped, trailing 28 days",
    )
}

/// The operations metrics' shared window: the same trailing 28 days the
/// production ratios use, so a KR over `fail_rate` and one over
/// `scrap_rate` are read over the same stretch of work.
const OPERATIONS_SOURCE: &str =
    "operations.rs's run facts over runs overlapping the trailing 28 days (TaskStore::runs_between)";

fn cycle_time_def(p: u32) -> MetricDef {
    fixed(
        &format!("cycle_time_p{p}"),
        &format!("Cycle time p{p}"),
        &format!(
            "The {p}th percentile (nearest rank) of started_at to ended_at, over runs that \
             ended done in the trailing 28 days. Done only: a run that failed or was \
             cancelled did not complete the work, and its length says nothing about how long \
             the work takes."
        ),
        Unit::Seconds,
        Better::Lower,
        OPERATIONS_SOURCE,
    )
}

fn queue_wait_p95_def() -> MetricDef {
    fixed(
        "queue_wait_p95",
        "Queue wait p95",
        "The 95th percentile (nearest rank) of queued_at to started_at -- how long a run \
         waited between becoming due and being dispatched -- over runs started in the \
         trailing 28 days. Runs from before queued_at was recorded are left out, never \
         counted as zero.",
        Unit::Seconds,
        Better::Lower,
        OPERATIONS_SOURCE,
    )
}

fn fail_rate_def() -> MetricDef {
    fixed(
        "fail_rate",
        "Fail rate",
        "failed/finished, over the trailing 28 days. Narrower than scrap_rate: a cancelled \
         run is scrap, not a failure.",
        Unit::Ratio,
        Better::Lower,
        OPERATIONS_SOURCE,
    )
}

fn rework_rate_def() -> MetricDef {
    fixed(
        "rework_rate",
        "Rework rate",
        "reworked/finished, over the trailing 28 days -- production.rs's own reworked \
         bucket: a retry, or a manual or workflow run of a task whose previous attempt failed \
         or was cancelled, or a workflow feedback round even after a done verdict. A scheduled firing is never rework, however many came before it.",
        Unit::Ratio,
        Better::Lower,
        OPERATIONS_SOURCE,
    )
}

/// `#158`: one batch read shared by conformance, gate and review metrics.
const ATTESTATION_SOURCE: &str =
    "Engine::attested_runs's finished runs and StepAttestations (factory_core::conformance), trailing 28 days; evidence: GET /api/runs/{id}/attestations";

fn conformance_rate_def(category: &str) -> MetricDef {
    fixed(
        &format!("conformance_rate.{category}"),
        &format!("Conformance rate ({category})"),
        &format!(
            "Share of {category}'s *held* runs (at least one enforced required step) that \
             actually conformed to their own control plan -- every enforced step's newest \
             attestation, by someone other than the run's own agent, passed -- among the \
             category's finished runs, over the trailing 28 days. A held run that was \
             cancelled or failed without passing evidence counts against the rate; an unheld \
             run (nothing ever required of it) is left out of both sides, as is a held run \
             whose own failure never reached an agent (an ack timeout, a run timeout, a \
             vanished session, a dispatch that never happened) -- it produced no work to \
             conform or not."
        ),
        Unit::Ratio,
        Better::Higher,
        ATTESTATION_SOURCE,
    )
}

fn gate_fail_rate_def() -> MetricDef {
    fixed(
        "gate_fail_rate",
        "Gate fail rate",
        "Failed gate attestations over every gate attestation, across every category and \
         every re-verification round, over the trailing 28 days. A round the andon stopped \
         at its first failure still counts every attestation that round actually left.",
        Unit::Ratio,
        Better::Lower,
        ATTESTATION_SOURCE,
    )
}

fn review_reject_rate_def() -> MetricDef {
    fixed(
        "review_reject_rate",
        "Review reject rate",
        "Failed independent review decisions over all review decisions on finished runs, \
         across every category, trailing 28 days. Each step and review round counts once \
         (newest duplicate wins); self-review and actors other than the frozen reviewer \
         are excluded. Missing reviews are unknown, not rejected. Approval and gate \
         decisions do not count.",
        Unit::Ratio,
        Better::Lower,
        ATTESTATION_SOURCE,
    )
}

fn time_to_recover_p50_def() -> MetricDef {
    fixed(
        "time_to_recover_p50",
        "Time to recover p50",
        "The median (nearest rank) time from the first failed run of a failure streak ending \
         to the same task's next run ending done, over recoveries that completed in the \
         trailing 28 days. A streak with no success yet is not a recovery and is left out.",
        Unit::Seconds,
        Better::Lower,
        OPERATIONS_SOURCE,
    )
}

/// The cost metrics' shared source (#117): each run's usage, measured by
/// the agent runtime and mirrored on the run.
const USAGE_SOURCE: &str =
    "each run's usage (Run.usage, from the session observer's snapshots) over runs that ended in the trailing 28 days \
     (usage::usage_metric over TaskStore::runs_between)";

fn unit_cost_def() -> MetricDef {
    fixed(
        "unit_cost",
        "Unit cost",
        "API-equivalent USD spent per finished unit: the cost of every run that finished in the \
         trailing 28 days -- failed and cancelled ones included, scrap is part of the price -- over \
         how many of them ended done. Only runs whose usage the runtime measured start to end count \
         on either side; an unmeasured run is left out, never taken as free.",
        Unit::Usd,
        Better::Lower,
        USAGE_SOURCE,
    )
}

fn tokens_per_run_def() -> MetricDef {
    fixed(
        "tokens_per_run",
        "Tokens per run",
        "The mean of every token type summed (input, output, cache read and write), over runs that \
         finished in the trailing 28 days with their usage measured start to end.",
        Unit::Count,
        Better::Lower,
        USAGE_SOURCE,
    )
}

/// `cost_week` (#164): known API-equivalent USD over runs *started* in the
/// trailing 7 days -- `Engine::spend`'s own window rule, not the `ended_at`
/// rule the two defs above use, since this is `Engine::spend` itself and no
/// other read.
fn cost_week_def() -> MetricDef {
    fixed(
        "cost_week",
        "Cost per week",
        "Known API-equivalent USD spent over runs started, and by standing agents, in the \
         trailing 7 days -- Engine::spend's own window (runs started, not ended), not \
         unit_cost/tokens_per_run's rule. No value, with a reason naming the known sum and the \
         counts, when any run or standing agent in the window is unknown, cost-unknown or \
         partial: a lower bound must never read as the whole truth.",
        Unit::Usd,
        Better::Lower,
        "Engine::spend over runs started in the trailing 7 days (TaskStore::runs_between)",
    )
}

fn estimate_accuracy_def() -> MetricDef {
    fixed(
        "estimate_accuracy",
        "Estimate accuracy",
        "The share of runs that finished in the trailing 28 days with an original estimate (`#117`'s \
         Run.original_estimate) whose terminal wall time fell within that estimate's low-high range. A \
         run with no original estimate is left out, never scored as a miss.",
        Unit::Ratio,
        Better::Higher,
        "each run's original_estimate and wall time (started_at to ended_at) over runs that ended in the \
         trailing 28 days (usage::usage_metric over TaskStore::runs_between)",
    )
}

/// The sources `estimate_accuracy` can be split by (#476), as
/// `factory_process::task::EstimateFrom` spells them.
const ESTIMATE_SOURCES: [(&str, &str); 4] = [
    ("given", "somebody gave when the task was made"),
    ("history", "was taken from finished work like it"),
    ("table", "was taken from the complexity table, for want of finished work"),
    ("agent", "the agent itself gave when it took the work on"),
];

fn estimate_accuracy_by_def(source: &str, words: &str) -> MetricDef {
    fixed(
        &format!("estimate_accuracy.{source}"),
        &format!("Estimate accuracy ({source})"),
        &format!(
            "Estimate accuracy over the estimates that {words}, in the trailing 28 days. Runs from before \
             the source was recorded are left out."
        ),
        Unit::Ratio,
        Better::Higher,
        "each run's estimate by its source and its wall time (started_at to ended_at) over runs that ended \
         in the trailing 28 days (usage::usage_metric over TaskStore::runs_between)",
    )
}

/// The intake metrics' shared source (#165): decision events read off the
/// task journal, over the trailing 28 days -- `intake::registry_metric`
/// mirrors `operations::registry_metric` for the run-backed families.
const INTAKE_SOURCE: &str =
    "the task journal's intake decision events (triage_verdict, intake_needs_info, \
     intake_closed, intake_split) over the trailing 28 days (TaskStore::entries_of_kinds)";

fn ready_rate_def() -> MetricDef {
    fixed(
        "ready_rate",
        "Ready rate",
        "Ready decisions over every intake decision event (ready, needs-info, wontfix, split) in \
         the trailing 28 days -- the same shared denominator needs_info_rate and duplicate_rate \
         read, so the three shares never add to more than one: an invalid or out-of-scope wontfix \
         and a split are in the denominator only. An item sent back for information and later \
         released counts as two events.",
        Unit::Ratio,
        Better::Higher,
        INTAKE_SOURCE,
    )
}

fn needs_info_rate_def() -> MetricDef {
    fixed(
        "needs_info_rate",
        "Needs-info rate",
        "Needs-info decisions over every intake decision event in the trailing 28 days -- the \
         same shared denominator as ready_rate and duplicate_rate.",
        Unit::Ratio,
        Better::Lower,
        INTAKE_SOURCE,
    )
}

fn duplicate_rate_def() -> MetricDef {
    fixed(
        "duplicate_rate",
        "Duplicate rate",
        "Wontfix decisions closed as a duplicate over every intake decision event in the trailing \
         28 days -- the same shared denominator as ready_rate and needs_info_rate. An invalid or \
         out-of-scope wontfix, and a split, count in the denominator only.",
        Unit::Ratio,
        Better::Lower,
        INTAKE_SOURCE,
    )
}

fn intake_lead_time_def() -> MetricDef {
    fixed(
        "intake_lead_time",
        "Intake lead time",
        "The median (nearest rank) of a ready decision's own time minus the item's \
         Intake.received_at, over items released ready in the trailing 28 days. A GitHub item's \
         received_at is the issue's own createdAt, from before it was ever labelled for triage.",
        Unit::Seconds,
        Better::Lower,
        INTAKE_SOURCE,
    )
}

/// The backup fact's own shared source (`#154`): `BackupFact`, derived at
/// most once per call, off the same captured state `GET /api/backup`
/// itself reads -- never the report's own repository or Time Machine
/// probes, which stay out of it.
const BACKUP_SOURCE: &str = "factory_core::backup::resolve_backup_fact over the daemon's captured backup state (BackupFact)";

fn backup_age_hours_def() -> MetricDef {
    instance_wide(fixed(
        "backup_age_hours",
        "Backup age",
        "Hours since the newest backup snapshot, whether or not it has been verified. No value, \
         with a reason, when no backup is configured, the destination cannot be reached, or none \
         has been taken yet.",
        Unit::Hours,
        Better::Lower,
        BACKUP_SOURCE,
    ))
}

fn backup_verified_age_days_def() -> MetricDef {
    instance_wide(fixed(
        "backup_verified_age_days",
        "Backup verified age",
        "Days since the newest verification of a snapshot still in the destination that passed. \
         No value, with a reason, when no backup is configured, the destination cannot be reached, \
         no snapshot exists yet, none has ever been verified, or the newest verification failed.",
        Unit::Days,
        Better::Lower,
        BACKUP_SOURCE,
    ))
}

fn web_visitors_def() -> MetricDef {
    fixed("web_visitors", "Website visitors",
        "Daily visitors summed across sites in the scope, over the last 14 complete days by default. A return on another day counts again.",
        Unit::Count, Better::Higher, "Web analysis • visitors.all")
}

fn web_page_views_def() -> MetricDef {
    fixed(
        "web_page_views",
        "Website page views",
        "Page loads across sites in the scope, over the last 14 complete days by default.",
        Unit::Count,
        Better::Higher,
        "Web analysis • views.all",
    )
}

fn agent_hours_def() -> MetricDef {
    fixed(
        "agent_hours",
        "Agent hours",
        "Hours covered by run blocks in the selected scope subtree and window. Overlapping runs for one agent count once; blocked time remains included.",
        Unit::Hours,
        Better::Lower,
        "occupancy.rs's per-agent busy_seconds, summed and divided by 3600",
    )
}

fn blocked_hours_def() -> MetricDef {
    fixed(
        "blocked_hours",
        "Blocked hours",
        "Hours covered by blocked segments inside run blocks in the selected scope subtree and window. Blocked time is part of agent_hours, never subtracted from it.",
        Unit::Hours,
        Better::Lower,
        "occupancy.rs's per-agent blocked_seconds, summed and divided by 3600",
    )
}

/// `reported.<source>.<metric>` (`#278`): a scope's own domain data, read
/// from the file it declared through `scope.metrics.source`. The pure
/// vocabulary binds any two segments, exactly like `compliance.<framework>`
/// -- whether `source` is actually declared, and whether it declares
/// `metric`, is answered at evaluation by `reported::value_for`, never
/// here. `title`/`unit`/`description` are generic placeholders:
/// `metrics_service::finish` overlays the scope's own declared `title` and
/// `unit` once it has read the declaration, since this pure function has no
/// access to it.
fn reported_def(source: &str, metric: &str) -> MetricDef {
    fixed(
        &format!("reported.{source}.{metric}"),
        &format!("Reported metric ({source}.{metric})"),
        &format!(
            "A metric scope {source:?} reports through its own declared source, under id \
             {metric:?}. Its title and unit come from that scope's own declaration."
        ),
        Unit::Count,
        Better::Higher,
        "a scope-declared metrics source file, read through reported::value_for (#278)",
    )
}

fn compliance_def(framework: &str) -> MetricDef {
    fixed(
        &format!("compliance.{framework}"),
        &format!("Compliance share ({framework})"),
        &format!(
            "Share of {framework}'s counted (regulation/standard) controls that are \
             satisfied, attested, or not applicable, in the selected scope subtree rollup."
        ),
        Unit::Ratio,
        Better::Higher,
        "policy::rollup over policy::worst_across_scopes for the selected subtree (PolicyReport)",
    )
}

fn open_controls_def(framework: &str) -> MetricDef {
    fixed(
        &format!("open_controls.{framework}"),
        &format!("Open controls ({framework})"),
        &format!("Count of {framework}'s counted controls that are still open or stale, in the selected scope subtree rollup."),
        Unit::Count,
        Better::Lower,
        "policy::rollup's open+stale counts for the selected subtree (PolicyReport)",
    )
}

fn bench_resolve_rate_def(dataset: &str) -> MetricDef {
    instance_wide(fixed(
        &format!("bench.resolve_rate.{dataset}"),
        &format!("Bench resolve rate ({dataset})"),
        &format!("The share of gated attempts that passed, for the configuration judged last within the newest version of dataset {dataset} that has a finished one. The value's reason names it; an unverified attempt never counts."),
        Unit::Ratio,
        Better::Higher,
        "bench::BenchRun::judged_configurations' first BenchResult.resolve_rate",
    ))
}

fn goal_tasks_done_def(objective: &str, kr: &str) -> MetricDef {
    instance_wide(fixed(
        &format!("goal_tasks_done.{objective}.{kr}"),
        &format!("Goal tasks done ({objective}/{kr})"),
        &format!(
            "Count of tasks labelled goal={objective}/{kr} whose newest run is done. A key \
             result usually writes just `metric: goal_tasks_done`; goals::KeyResult::bound_metric \
             fills in its own objective and key-result id."
        ),
        Unit::Count,
        Better::Higher,
        "task labels (goal=<objective>/<kr>), the newest run per labelled task",
    ))
}

fn quality_def(characteristic: &str) -> MetricDef {
    fixed(
        &format!("quality.{characteristic}"),
        &format!("Quality scenarios met ({characteristic})"),
        &format!(
            "Share of every declared quality scenario under ISO 25010 characteristic \
             {characteristic} that is met, counted once per scope it applies in within the \
             selected subtree. A draft or no-data scenario counts against it: declared but \
             not shown to be met is not met."
        ),
        Unit::Ratio,
        Better::Higher,
        "quality::evaluate over each selected scope's merged utility tree (/api/quality)",
    )
}

/// The environment metrics' shared source (`#185`).
const ENVIRONMENT_SOURCE: &str =
    "environments::report over the health samples and deployments the daemon records (/api/environments)";

/// One `<name>.<env>` metric of a running environment -- an SLA figure or
/// one of DORA's four keys for the promotion path ending there.
fn environment_def(name: &str, env: &str) -> Option<MetricDef> {
    let (title, description, unit, better) = match name {
        "availability" => (
            "Availability",
            "The share of healthy samples of every declared check over the environment's SLO window              (28 days without one). No samples is no value, never 100%.",
            Unit::Ratio,
            Better::Higher,
        ),
        "error_budget" => (
            "Error budget remaining",
            "What is left of the SLO's error budget over its window: 1 untouched, 0 spent, below 0              overspent. Needs an SLO.",
            Unit::Ratio,
            Better::Higher,
        ),
        "incidents" => (
            "Incidents",
            "Incidents -- two or more consecutive failures of a check, until it answers again --              open in the SLO window.",
            Unit::Count,
            Better::Lower,
        ),
        "mttr" => (
            "Mean time to restore",
            "The mean duration of the incidents that ended in the SLO window.",
            Unit::Seconds,
            Better::Lower,
        ),
        "deploy_frequency" => (
            "Deployment frequency (DORA)",
            "Successful deployments per week over the SLO window.",
            Unit::PerWeek,
            Better::Higher,
        ),
        "lead_time_p50" => (
            "Lead time for changes p50 (DORA)",
            "The median time from a released commit's committer time to its deployment finishing,              over successful deployments in the SLO window that recorded when their commit was made.",
            Unit::Seconds,
            Better::Lower,
        ),
        "change_failure_rate" => (
            "Change failure rate (DORA)",
            "The share of finished deployments in the SLO window that failed (a failed post-deploy \
             verification included), were rolled back, or were followed by an incident within an \
             hour, before the next deployment.",
            Unit::Ratio,
            Better::Lower,
        ),
        "time_to_restore_p50" => (
            "Time to restore p50 (DORA)",
            "The median duration of the incidents that ended in the SLO window.",
            Unit::Seconds,
            Better::Lower,
        ),
        _ => return None,
    };
    Some(fixed(
        &format!("{name}.{env}"),
        &format!("{title} ({env})"),
        description,
        unit,
        better,
        ENVIRONMENT_SOURCE,
    ))
}

fn direct_accuracy_def() -> MetricDef {
    fixed(
        "estimate_accuracy.direct",
        "Estimate accuracy (direct work)",
        "The share of tasks a permanent agent opened for work in its own conversation, and ended itself in the trailing 28 \
         days, whose working time fell within its estimate's low-high range. Waiting for an answer is not working time. In \
         no other estimate accuracy.",
        Unit::Ratio,
        Better::Higher,
        "each direct run's original_estimate and worked_seconds (direct_figures::read over TaskStore::direct_runs_between)",
    )
}

fn tracked_work_share_def() -> MetricDef {
    fixed(
        "tracked_work_share",
        "Tracked work",
        "How much of the time permanent agents worked in their own conversations in the trailing 28 days belongs to a task. \
         Work of two minutes or less without one is an answer and counts on neither side, and agents whose work is not to \
         be kept (track_work: off) are left out. Those of a harness that cannot open tasks are not.",
        Unit::Ratio,
        Better::Higher,
        "the liveness record of permanent agents' sessions against their direct runs (direct_figures::read)",
    )
}

/// The figures about runs, which are all about dispatched ones. Said in each
/// description, because a permanent agent's own work (#476) is a run as well.
const ABOUT_DISPATCHED_RUNS: &[&str] = &[
    "throughput_week", "first_pass_yield", "scrap_rate", "agent_hours", "blocked_hours", "cycle_time_p50", "cycle_time_p85",
    "queue_wait_p95", "fail_rate", "rework_rate", "gate_fail_rate", "review_reject_rate", "time_to_recover_p50", "unit_cost",
    "tokens_per_run", "estimate_accuracy", "estimate_accuracy.given", "estimate_accuracy.history", "estimate_accuracy.table",
    "estimate_accuracy.agent",
];

fn saying_whether_direct(mut def: MetricDef) -> MetricDef {
    if ABOUT_DISPATCHED_RUNS.contains(&def.id.as_str()) {
        def.description.push_str(" Direct work of permanent agents is not in it.");
    } else if def.id == "cost_week" {
        def.description.push_str(" Direct work of permanent agents is in it.");
    }
    def
}

/// The metric names every environment has, `availability.<env>` and so on.
pub const ENVIRONMENT_METRICS: [&str; 8] = [
    "availability",
    "error_budget",
    "incidents",
    "mttr",
    "deploy_frequency",
    "lead_time_p50",
    "change_failure_rate",
    "time_to_restore_p50",
];

/// The v1 metric registry, sorted by `id` (a family's own pattern for a
/// parameterised metric, e.g. `compliance.<framework>`).
pub fn registry() -> Vec<MetricDef> {
    let mut defs = vec![
        throughput_week_def(),
        first_pass_yield_def(),
        scrap_rate_def(),
        web_visitors_def(),
        web_page_views_def(),
        agent_hours_def(),
        blocked_hours_def(),
        backup_age_hours_def(),
        backup_verified_age_days_def(),
        compliance_def("<framework>"),
        open_controls_def("<framework>"),
        reported_def("<source>", "<metric>"),
        bench_resolve_rate_def("<dataset>"),
        goal_tasks_done_def("<objective>", "<kr>"),
        quality_def("<characteristic>"),
        cycle_time_def(50),
        cycle_time_def(85),
        queue_wait_p95_def(),
        fail_rate_def(),
        rework_rate_def(),
        gate_fail_rate_def(),
        review_reject_rate_def(),
        conformance_rate_def("<category>"),
        time_to_recover_p50_def(),
        unit_cost_def(),
        tokens_per_run_def(),
        cost_week_def(),
        estimate_accuracy_def(),
        ready_rate_def(),
        needs_info_rate_def(),
        duplicate_rate_def(),
        intake_lead_time_def(),
    ];
    defs.extend(
        ENVIRONMENT_METRICS
            .iter()
            .filter_map(|m| environment_def(m, "<env>")),
    );
    defs.extend(ESTIMATE_SOURCES.map(|(source, words)| estimate_accuracy_by_def(source, words)));
    defs.extend([direct_accuracy_def(), tracked_work_share_def()]);
    defs.extend(crate::owner_message_metrics::registry());
    defs.sort_by(|a, b| a.id.cmp(&b.id));
    defs.into_iter().map(saying_whether_direct).collect()
}

/// Why [`resolve`] refused a [`MetricId`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MetricError {
    /// No family's pattern matches `id` -- an unknown metric name, or a
    /// family referenced unbound (e.g. bare `compliance` with no
    /// framework, or `goal_tasks_done` outside a key result that would
    /// bind it -- see `goals::KeyResult::bound_metric`).
    #[error("{0} is not a known metric")]
    Unknown(MetricId),
    /// The family exists, and `id` is shaped correctly, but
    /// `factory-daemon` cannot compute it yet. No metric is unavailable
    /// today -- `unit_cost` and `tokens_per_run`, the last two, became
    /// computable with #117 -- but the variant stays, and everything that
    /// handles it, so the next metric named before it can be computed has
    /// an honest place to go.
    #[error("{id} is not available yet: {reason}")]
    Unavailable { id: MetricId, reason: &'static str },
}

/// Turn a concrete [`MetricId`] into the [`MetricDef`] that describes it,
/// with any bound parameter (a framework, a dataset, an objective/key
/// result pair) filled into `id`, `title` and `description`. Matches each
/// registry family by exact segment count with every literal segment
/// equal -- `compliance` alone, or `compliance.cra.extra`, matches nothing
/// and is [`MetricError::Unknown`], the same as a name this module has
/// never heard of.
pub fn resolve(id: &MetricId) -> std::result::Result<MetricDef, MetricError> {
    let segments: Vec<&str> = id.as_str().split('.').collect();
    let def = match segments.as_slice() {
        ["throughput_week"] => throughput_week_def(),
        ["first_pass_yield"] => first_pass_yield_def(),
        ["scrap_rate"] => scrap_rate_def(),
        ["cycle_time_p50"] => cycle_time_def(50),
        ["cycle_time_p85"] => cycle_time_def(85),
        ["queue_wait_p95"] => queue_wait_p95_def(),
        ["fail_rate"] => fail_rate_def(),
        ["rework_rate"] => rework_rate_def(),
        ["gate_fail_rate"] => gate_fail_rate_def(),
        ["review_reject_rate"] => review_reject_rate_def(),
        ["conformance_rate", category] => conformance_rate_def(category),
        ["time_to_recover_p50"] => time_to_recover_p50_def(),
        ["unit_cost"] => unit_cost_def(),
        ["tokens_per_run"] => tokens_per_run_def(),
        ["cost_week"] => cost_week_def(),
        ["estimate_accuracy"] => estimate_accuracy_def(),
        ["estimate_accuracy", "direct"] => direct_accuracy_def(),
        ["tracked_work_share"] => tracked_work_share_def(),
        ["estimate_accuracy", source] => match ESTIMATE_SOURCES.iter().find(|(name, _)| name == source) {
            Some((name, words)) => estimate_accuracy_by_def(name, words),
            None => return Err(MetricError::Unknown(id.clone())),
        },
        ["ready_rate"] => ready_rate_def(),
        ["needs_info_rate"] => needs_info_rate_def(),
        ["duplicate_rate"] => duplicate_rate_def(),
        ["intake_lead_time"] => intake_lead_time_def(),
        ["web_visitors"] => web_visitors_def(),
        ["web_page_views"] => web_page_views_def(),
        ["agent_hours"] => agent_hours_def(),
        ["blocked_hours"] => blocked_hours_def(),
        ["backup_age_hours"] => backup_age_hours_def(),
        ["backup_verified_age_days"] => backup_verified_age_days_def(),
        ["compliance", framework] => compliance_def(framework),
        ["open_controls", framework] => open_controls_def(framework),
        ["reported", source, metric] => reported_def(source, metric),
        ["bench", "resolve_rate", dataset] => bench_resolve_rate_def(dataset),
        ["goal_tasks_done", objective, kr] => goal_tasks_done_def(objective, kr),
        // Bound like `compliance.<framework>`: this module knows no quality
        // catalogue (the same one-way rule it keeps with `goals.rs`), so a
        // characteristic ISO 25010 does not name still resolves here, and
        // `factory-daemon` answers it with `value: None` and the reason.
        ["quality", characteristic] => quality_def(characteristic),
        [name, env] if ENVIRONMENT_METRICS.contains(name) => {
            environment_def(name, env).expect("every ENVIRONMENT_METRICS name has a definition")
        }
        _ => match crate::owner_message_metrics::define(id.as_str()) {
            Some(def) => def,
            None => return Err(MetricError::Unknown(id.clone())),
        },
    };
    Ok(saying_whether_direct(def))
}

// ================================================================ computed
pub use factory_kernel::MetricValue;

// ============================================================== judgement

/// What [`judge_metric`] decided about a value already in hand. `met` and
/// `not_met` only ever come from a finite value within `max_age`; `stale` is
/// a `met` value whose `as_of` fell outside it; `no_data` covers every value
/// this module could not judge at all -- never computed, `null`, or not a
/// finite number. `#278`: the caller's own status vocabulary decides what
/// each of these means for it -- Quality's `ScenarioStatus` keeps all four
/// apart (`quality::evaluate_metric`); a policy `check: metric`
/// (`checks::direct_status`) folds `not_met`, `stale` and `no_data` into
/// `open`, since nothing closes a control the way a draft closes a
/// scenario (ADR 0004's "status is only what evidence says").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricJudgement {
    Met,
    NotMet,
    Stale,
    NoData,
}

/// Inclusive bounds and a freshness window -- the shape a Quality
/// `MetricMeasure` and a policy `Check::Metric` (`#278`) both carry, judged
/// identically by [`judge_metric`]. `max_age` here must be the caller's own
/// *effective* window (a policy control's `max_age` after every layer's
/// `tighten` and every check's own `max_age` are folded in -- never a
/// `Check` variant's own field alone), the same rule `within_max_age`
/// already documents for `task`/`workflow`/`gate`.
#[derive(Debug, Clone, Copy, Default)]
pub struct MetricBounds {
    pub above: Option<f64>,
    pub below: Option<f64>,
    pub max_age: Option<Duration>,
}

/// `{metric} >= {above} <= {below} (max_age {w})"` -- whichever parts
/// `bounds` actually carries, space-joined. The one place this wording is
/// built, so a Quality `MetricMeasure`'s own `describe_measure` and a
/// policy `Check::Metric`'s own `describe` read identically for the same
/// bounds.
pub fn describe_bounds(metric: &MetricId, bounds: MetricBounds) -> String {
    let mut parts = vec![metric.to_string()];
    if let Some(a) = bounds.above {
        parts.push(format!(">= {a}"));
    }
    if let Some(b) = bounds.below {
        parts.push(format!("<= {b}"));
    }
    if let Some(w) = bounds.max_age {
        parts.push(format!("(max_age {w})"));
    }
    parts.join(" ")
}

/// The judgement `quality::evaluate_metric` and `checks::direct_status`'s
/// `Check::Metric` arm (`#278`) both apply to an already-resolved value:
/// a non-finite bound never reads as met (`.nan` compares false both ways,
/// so leaving it unchecked would read every value as satisfying it); then
/// `as_of` against `max_age` (older is `stale`); then both inclusive
/// bounds against the value (either failing is `not_met`); `met` otherwise.
/// A `None`/non-finite value is `no_data`, with the metric's own reason
/// when it gave one. Returns the judgement, the reason line(s) that
/// explain it (worded the same regardless of caller), and the finite value
/// read -- `Some` for every outcome but `no_data`, exactly mirroring what
/// `quality::ScenarioResult::value` already carries.
pub fn judge_metric(
    metric: &MetricId,
    bounds: MetricBounds,
    mv: &MetricValue,
    now: DateTime<Utc>,
) -> (MetricJudgement, Vec<String>, Option<f64>) {
    if bounds.above.is_some_and(|a| !a.is_finite()) || bounds.below.is_some_and(|b| !b.is_finite())
    {
        return (
            MetricJudgement::NoData,
            vec![format!("{metric}'s bound is not a finite number")],
            None,
        );
    }
    let Some(v) = mv.value.filter(|v| v.is_finite()) else {
        let why = match mv.value {
            Some(v) => format!("{v} is not a finite number"),
            None => mv
                .reason
                .clone()
                .unwrap_or_else(|| "no reason given".to_string()),
        };
        return (
            MetricJudgement::NoData,
            vec![format!("{metric} could not be computed: {why}")],
            None,
        );
    };
    if let Some(max_age) = bounds.max_age {
        if now - mv.as_of > max_age.as_time_delta() {
            return (
                MetricJudgement::Stale,
                vec![format!(
                    "{metric} = {v} as of {}, older than {max_age}",
                    mv.as_of
                )],
                Some(v),
            );
        }
    }
    let mut failed = Vec::new();
    if let Some(a) = bounds.above {
        if v < a {
            failed.push(format!("{metric} = {v}, below the required {a}"));
        }
    }
    if let Some(b) = bounds.below {
        if v > b {
            failed.push(format!("{metric} = {v}, above the allowed {b}"));
        }
    }
    if failed.is_empty() {
        (
            MetricJudgement::Met,
            vec![format!("{metric} = {v}, meets {}", describe_bounds(metric, bounds))],
            Some(v),
        )
    } else {
        (MetricJudgement::NotMet, failed, Some(v))
    }
}

/// One metric's history, one point per day -- L5's output.
/// A `NaiveDate` rather than a `DateTime<Utc>` per point: every v1 metric
/// this backs (production's daily grid, a bench run's settle date) is
/// already bucketed by calendar day, and a bare date is what a chart's x
/// axis wants without a time-of-day to throw away.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricSeries {
    pub id: MetricId,
    /// Chronological order, oldest first -- [`trend`] assumes it.
    pub points: Vec<(NaiveDate, f64)>,
}

/// Which way a series is moving, read off its two halves rather than just
/// its first and last point -- one noisy day at either end should not flip
/// the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trend {
    Up,
    Down,
    Flat,
}

/// `None` for fewer than two points -- nothing to compare. Otherwise the
/// mean of the first half of `points` against the mean of the second half;
/// a move smaller than 1% of the larger half's own scale reads as
/// [`Trend::Flat`] rather than noise being called a direction.
pub fn trend(series: &MetricSeries) -> Option<Trend> {
    let n = series.points.len();
    if n < 2 {
        return None;
    }
    let mid = n / 2;
    let mean =
        |slice: &[(NaiveDate, f64)]| slice.iter().map(|(_, v)| v).sum::<f64>() / slice.len() as f64;
    let first = mean(&series.points[..mid]);
    let second = mean(&series.points[mid..]);
    let delta = second - first;
    let scale = first.abs().max(second.abs()).max(1e-9);
    if delta.abs() / scale < 0.01 {
        Some(Trend::Flat)
    } else if delta > 0.0 {
        Some(Trend::Up)
    } else {
        Some(Trend::Down)
    }
}

/// `MetricDef`, with its two `&'static str` fields turned
/// into owned `String`s so it can cross the wire and come back --
/// `MetricDef` itself stays `Serialize`-only (see its own doc comment: it
/// is a fixed, compiled-in vocabulary, never something a caller builds),
/// so this is the view `Payload::Metrics::registry` actually carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricDefView {
    pub id: String,
    pub title: String,
    pub description: String,
    pub unit: Unit,
    pub better: Better,
    pub coverage: MetricCoverage,
    pub source: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
}

impl From<MetricDef> for MetricDefView {
    fn from(d: MetricDef) -> Self {
        Self {
            id: d.id,
            title: d.title,
            description: d.description,
            unit: d.unit,
            better: d.better,
            coverage: d.coverage,
            source: d.source.to_string(),
            available: d.available,
            unavailable_reason: d.unavailable_reason.map(str::to_string),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_kernel::is_slug;

    // -- MetricId ------------------------------------------------------

    #[test]
    fn a_metric_id_round_trips_through_its_string_form() {
        let id = MetricId::new("compliance.cra").unwrap();
        assert_eq!(id.to_string(), "compliance.cra");
        assert_eq!("compliance.cra".parse::<MetricId>().unwrap(), id);
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"compliance.cra\"");
        assert_eq!(serde_json::from_str::<MetricId>(&json).unwrap(), id);
    }

    #[test]
    fn a_metric_id_accepts_underscores_and_hyphens_in_the_same_segment() {
        assert!(MetricId::new("goal_tasks_done.ship-compliant.cra-open-zero").is_ok());
        assert!(MetricId::new("bench.resolve_rate.eval-set-a").is_ok());
    }

    #[test]
    fn a_metric_id_refuses_the_wrong_shape() {
        assert!(MetricId::new("").is_err());
        assert!(MetricId::new("Compliance.cra").is_err());
        assert!(MetricId::new("compliance..cra").is_err());
        assert!(MetricId::new(".compliance").is_err());
        assert!(MetricId::new("compliance.").is_err());
        assert!(MetricId::new("compliance.<framework>").is_err());
    }

    #[test]
    fn every_string_dataset_is_slug_accepts_is_also_a_valid_metric_segment() {
        // The relationship the module doc comment claims: `MetricId`'s
        // charset is a strict superset of `dataset::is_slug`'s, so a
        // dataset, framework, objective or key-result id built by that
        // rule always binds cleanly into a metric id.
        for candidate in [
            "cra",
            "eval-set-a",
            "ship-compliant",
            "cra-open-zero",
            "a",
            "a1-b2",
        ] {
            assert!(
                is_slug(candidate),
                "test fixture {candidate:?} is not even a slug"
            );
            assert!(
                is_metric_segment(candidate),
                "{candidate:?} should be a valid metric segment"
            );
        }
    }

    #[test]
    fn metrics_windows_use_the_wire_and_cli_spellings() {
        for (text, window, days) in [
            ("day", MetricsWindow::Day, 1),
            ("14d", MetricsWindow::FourteenDays, 14),
            ("90d", MetricsWindow::NinetyDays, 90),
        ] {
            assert_eq!(text.parse::<MetricsWindow>().unwrap(), window);
            assert_eq!(window.to_string(), text);
            assert_eq!(window.days(), days);
            assert_eq!(
                serde_json::to_value(window).unwrap(),
                serde_json::json!(text)
            );
        }
        assert!("7d".parse::<MetricsWindow>().is_err());
    }

    // -- registry --------------------------------------------------------

    #[test]
    fn the_registry_is_sorted_by_id_and_covers_every_v1_family() {
        let ids: Vec<String> = registry().into_iter().map(|d| d.id).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
        for expect in [
            "throughput_week",
            "agent_hours",
            "blocked_hours",
            "first_pass_yield",
            "scrap_rate",
            "compliance.<framework>",
            "open_controls.<framework>",
            "reported.<source>.<metric>",
            "bench.resolve_rate.<dataset>",
            "goal_tasks_done.<objective>.<kr>",
            "quality.<characteristic>",
            "cycle_time_p50",
            "cycle_time_p85",
            "queue_wait_p95",
            "fail_rate",
            "rework_rate",
            "gate_fail_rate",
            "review_reject_rate",
            "conformance_rate.<category>",
            "time_to_recover_p50",
            "unit_cost",
            "tokens_per_run",
            "cost_week",
            "estimate_accuracy",
            "ready_rate",
            "needs_info_rate",
            "duplicate_rate",
            "intake_lead_time",
            "backup_age_hours",
            "backup_verified_age_days",
        ] {
            assert!(
                ids.iter().any(|id| id == expect),
                "missing {expect} in {ids:?}"
            );
        }
    }

    #[test]
    fn the_intake_metrics_are_ratios_or_seconds_with_the_right_direction() {
        for (id, unit, better) in [
            ("ready_rate", Unit::Ratio, Better::Higher),
            ("needs_info_rate", Unit::Ratio, Better::Lower),
            ("duplicate_rate", Unit::Ratio, Better::Lower),
            ("intake_lead_time", Unit::Seconds, Better::Lower),
        ] {
            let def = resolve(&MetricId::new(id).unwrap()).unwrap();
            assert_eq!(def.unit, unit, "{id}");
            assert_eq!(def.better, better, "{id}");
            assert!(def.available, "{id}");
            assert_eq!(def.coverage, MetricCoverage::ScopeAware, "{id}");
        }
    }

    #[test]
    fn hour_metrics_are_scope_aware_and_only_goal_bench_backup_and_owner_families_are_instance_wide() {
        for id in ["agent_hours", "blocked_hours"] {
            let def = resolve(&MetricId::new(id).unwrap()).unwrap();
            assert_eq!(def.unit, Unit::Hours, "{id}");
            assert_eq!(def.coverage, MetricCoverage::ScopeAware, "{id}");
        }
        for id in [
            "bench.resolve_rate.eval-set-a",
            "goal_tasks_done.ship-compliant.cra-open-zero",
            "backup_age_hours",
            "backup_verified_age_days",
        ] {
            assert_eq!(
                resolve(&MetricId::new(id).unwrap()).unwrap().coverage,
                MetricCoverage::InstanceWide,
                "{id}"
            );
        }
        assert!(registry()
            .into_iter()
            .filter(|d| d.coverage == MetricCoverage::InstanceWide)
            .all(|d| d.id.starts_with("bench.")
                || d.id.starts_with("goal_tasks_done.")
                || d.id.starts_with("backup_")
                // #463: there is one outbox, and one owner.
                || d.id.starts_with("owner_")));
    }

    #[test]
    fn the_backup_metrics_are_hours_and_days_with_lower_the_better() {
        let hours = resolve(&MetricId::new("backup_age_hours").unwrap()).unwrap();
        assert_eq!((hours.unit, hours.better), (Unit::Hours, Better::Lower));
        assert!(hours.available);

        let days = resolve(&MetricId::new("backup_verified_age_days").unwrap()).unwrap();
        assert_eq!((days.unit, days.better), (Unit::Days, Better::Lower));
        assert!(days.available);

        assert_eq!(
            serde_json::to_value(Unit::Days).unwrap(),
            serde_json::json!("days")
        );
    }

    #[test]
    fn unit_cost_and_tokens_per_run_are_available_since_runs_record_usage() {
        // #117: a run carries its usage now, so the two metrics that used
        // to be named but uncomputable (design §12.6) resolve like any other.
        for (id, unit) in [("unit_cost", Unit::Usd), ("tokens_per_run", Unit::Count)] {
            let def = resolve(&MetricId::new(id).unwrap()).unwrap();
            assert!(def.available, "{id}");
            assert_eq!(def.unavailable_reason, None, "{id}");
            assert_eq!((def.unit, def.better), (unit, Better::Lower), "{id}");
        }
        assert_eq!(
            serde_json::to_value(Unit::Usd).unwrap(),
            serde_json::json!("usd")
        );
    }

    #[test]
    fn cost_week_is_a_scope_aware_usd_metric_where_lower_is_better() {
        let def = resolve(&MetricId::new("cost_week").unwrap()).unwrap();
        assert!(def.available);
        assert_eq!(def.unavailable_reason, None);
        assert_eq!(
            (def.unit, def.better, def.coverage),
            (Unit::Usd, Better::Lower, MetricCoverage::ScopeAware)
        );
    }

    #[test]
    fn the_sources_of_estimate_accuracy_are_the_ones_an_estimate_can_have() {
        let sources: Vec<&str> = ESTIMATE_SOURCES.iter().map(|(name, _)| *name).collect();
        let known = factory_process::task::EstimateFrom::ALL.map(|s| s.as_str());
        assert_eq!(sources, known);
        for source in sources {
            resolve(&MetricId::new(format!("estimate_accuracy.{source}")).unwrap()).unwrap();
        }
        assert!(resolve(&MetricId::new("estimate_accuracy.guess").unwrap()).is_err());
    }

    #[test]
    fn a_figure_about_runs_says_whether_direct_work_is_in_it() {
        let registry = registry();
        for id in ABOUT_DISPATCHED_RUNS {
            let def = registry.iter().find(|def| def.id == *id).unwrap_or_else(|| panic!("{id} is no metric"));
            assert!(def.description.ends_with("is not in it."), "{id}: {}", def.description);
            assert_eq!(resolve(&MetricId::new(*id).unwrap()).unwrap().description, def.description, "{id}");
        }
        // One that reads runs and is not listed has to be looked at.
        let runs = registry.iter().filter(|def| def.source.contains("runs_between") && !def.source.contains("direct_runs"));
        for def in runs {
            assert!(def.description.contains("irect work of permanent agents"), "{} does not say", def.id);
        }
        for id in ["estimate_accuracy.direct", "tracked_work_share"] {
            let def = resolve(&MetricId::new(id).unwrap()).unwrap();
            assert_eq!((def.unit, def.better, def.coverage), (Unit::Ratio, Better::Higher, MetricCoverage::ScopeAware));
        }
    }

    #[test]
    fn estimate_accuracy_is_a_scope_aware_ratio_where_higher_is_better() {
        let def = resolve(&MetricId::new("estimate_accuracy").unwrap()).unwrap();
        assert!(def.available);
        assert_eq!(def.unavailable_reason, None);
        assert_eq!(
            (def.unit, def.better, def.coverage),
            (Unit::Ratio, Better::Higher, MetricCoverage::ScopeAware)
        );
    }

    #[test]
    fn the_operations_metrics_are_seconds_or_ratios_and_all_lower_is_better() {
        for (id, unit) in [
            ("cycle_time_p50", Unit::Seconds),
            ("cycle_time_p85", Unit::Seconds),
            ("queue_wait_p95", Unit::Seconds),
            ("fail_rate", Unit::Ratio),
            ("rework_rate", Unit::Ratio),
            ("time_to_recover_p50", Unit::Seconds),
        ] {
            let def = resolve(&MetricId::new(id).unwrap()).unwrap();
            assert_eq!(def.unit, unit, "{id}");
            assert_eq!(def.better, Better::Lower, "{id}");
            assert!(def.available, "{id}");
        }
    }

    // -- resolve -----------------------------------------------------------

    #[test]
    fn resolve_binds_a_fixed_metric_with_no_parameters() {
        let def = resolve(&MetricId::new("first_pass_yield").unwrap()).unwrap();
        assert_eq!(def.id, "first_pass_yield");
        assert!(def.available);
    }

    #[test]
    fn resolve_binds_a_single_parameter_family() {
        let def = resolve(&MetricId::new("compliance.cra").unwrap()).unwrap();
        assert_eq!(def.id, "compliance.cra");
        assert!(def.title.contains("cra"));
        assert!(def.description.contains("cra"));

        let def = resolve(&MetricId::new("open_controls.dsgvo").unwrap()).unwrap();
        assert_eq!(def.id, "open_controls.dsgvo");

        let def = resolve(&MetricId::new("quality.reliability").unwrap()).unwrap();
        assert_eq!(def.id, "quality.reliability");
        assert_eq!((def.unit, def.better), (Unit::Ratio, Better::Higher));
        assert!(matches!(
            resolve(&MetricId::new("quality").unwrap()),
            Err(MetricError::Unknown(_))
        ));
    }

    /// `#278`: `reported.<source>.<metric>` binds like `compliance.<framework>`
    /// -- the pure vocabulary never checks whether `source` or `metric` is
    /// actually declared; that is `reported::value_for`'s job at evaluation.
    #[test]
    fn resolve_binds_reported_metrics_as_a_two_parameter_family() {
        let def = resolve(&MetricId::new("reported.finance.beleg_coverage").unwrap()).unwrap();
        assert_eq!(def.id, "reported.finance.beleg_coverage");
        assert!(def.title.contains("finance.beleg_coverage"));
        assert_eq!(def.coverage, MetricCoverage::ScopeAware);

        assert!(matches!(
            resolve(&MetricId::new("reported").unwrap()),
            Err(MetricError::Unknown(_))
        ));
        assert!(matches!(
            resolve(&MetricId::new("reported.finance").unwrap()),
            Err(MetricError::Unknown(_))
        ));
        assert!(matches!(
            resolve(&MetricId::new("reported.finance.x.extra").unwrap()),
            Err(MetricError::Unknown(_))
        ));
    }

    #[test]
    fn resolve_binds_a_two_and_three_segment_family() {
        let def = resolve(&MetricId::new("bench.resolve_rate.eval-set-a").unwrap()).unwrap();
        assert_eq!(def.id, "bench.resolve_rate.eval-set-a");

        let def = resolve(&MetricId::new("goal_tasks_done.ship-compliant.cra-open-zero").unwrap())
            .unwrap();
        assert_eq!(def.id, "goal_tasks_done.ship-compliant.cra-open-zero");
        assert!(def.title.contains("ship-compliant/cra-open-zero"));
    }

    #[test]
    fn resolve_refuses_an_unbound_family_or_an_unknown_name() {
        assert_eq!(
            resolve(&MetricId::new("compliance").unwrap()),
            Err(MetricError::Unknown(MetricId::new("compliance").unwrap()))
        );
        assert!(matches!(
            resolve(&MetricId::new("compliance.cra.extra").unwrap()),
            Err(MetricError::Unknown(_))
        ));
        assert!(matches!(
            resolve(&MetricId::new("bogus_metric").unwrap()),
            Err(MetricError::Unknown(_))
        ));
        assert!(matches!(
            resolve(&MetricId::new("goal_tasks_done").unwrap()),
            Err(MetricError::Unknown(_))
        ));
    }

    /// `#158`: `conformance_rate.<category>` binds like `compliance.<framework>`;
    /// bare `conformance_rate` and a three-segment id are `Unknown`, the same
    /// rule every other single-parameter family follows.
    #[test]
    fn resolve_binds_conformance_rate_and_gate_fail_rate() {
        let def = resolve(&MetricId::new("conformance_rate.feature").unwrap()).unwrap();
        assert_eq!(def.id, "conformance_rate.feature");
        assert!(def.title.contains("feature"));
        assert!(def.description.contains("feature"));
        assert_eq!(
            (def.unit, def.better, def.coverage),
            (Unit::Ratio, Better::Higher, MetricCoverage::ScopeAware)
        );

        assert!(matches!(
            resolve(&MetricId::new("conformance_rate").unwrap()),
            Err(MetricError::Unknown(_))
        ));
        assert!(matches!(
            resolve(&MetricId::new("conformance_rate.feature.extra").unwrap()),
            Err(MetricError::Unknown(_))
        ));

        let def = resolve(&MetricId::new("gate_fail_rate").unwrap()).unwrap();
        assert_eq!(def.id, "gate_fail_rate");
        assert_eq!(
            (def.unit, def.better, def.coverage),
            (Unit::Ratio, Better::Lower, MetricCoverage::ScopeAware)
        );
        let def = resolve(&MetricId::new("review_reject_rate").unwrap()).unwrap();
        assert_eq!(
            (def.unit, def.better, def.coverage),
            (Unit::Ratio, Better::Lower, MetricCoverage::ScopeAware)
        );
        assert!(def.source.contains("Attestation"));
        assert!(resolve(&MetricId::new("review_reject_rate.extra").unwrap()).is_err());
    }

    #[test]
    fn every_fixed_registry_entry_round_trips_through_resolve() {
        // `registry()` and `resolve()` each spell out the fixed (no `<..>`
        // placeholder) metrics independently; this pins them together so a
        // future edit to one that forgets the other fails a test instead of
        // silently drifting.
        for entry in registry() {
            if entry.id.contains('<') {
                continue;
            }
            let id = MetricId::new(entry.id.clone()).unwrap();
            match resolve(&id) {
                Ok(resolved) => assert_eq!(
                    resolved, entry,
                    "resolve({}) != registry()'s own entry",
                    entry.id
                ),
                Err(MetricError::Unavailable { .. }) => assert!(
                    !entry.available,
                    "{} is available in the registry but resolve refuses it",
                    entry.id
                ),
                Err(e) => panic!("resolve({}) failed: {e}", entry.id),
            }
        }
    }

    // -- trend -------------------------------------------------------------

    fn series(values: &[f64]) -> MetricSeries {
        let start = NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        MetricSeries {
            id: MetricId::new("throughput_week").unwrap(),
            points: values
                .iter()
                .enumerate()
                .map(|(i, v)| (start + chrono::Duration::days(i as i64), *v))
                .collect(),
        }
    }

    #[test]
    fn trend_is_none_for_fewer_than_two_points() {
        assert_eq!(trend(&series(&[])), None);
        assert_eq!(trend(&series(&[5.0])), None);
    }

    #[test]
    fn trend_reads_a_clear_rise_or_fall() {
        assert_eq!(trend(&series(&[1.0, 1.0, 5.0, 5.0])), Some(Trend::Up));
        assert_eq!(trend(&series(&[5.0, 5.0, 1.0, 1.0])), Some(Trend::Down));
    }

    #[test]
    fn trend_reads_a_tiny_move_as_flat() {
        assert_eq!(
            trend(&series(&[10.0, 10.0, 10.001, 10.001])),
            Some(Trend::Flat)
        );
        assert_eq!(trend(&series(&[0.0, 0.0, 0.0, 0.0])), Some(Trend::Flat));
    }
}
