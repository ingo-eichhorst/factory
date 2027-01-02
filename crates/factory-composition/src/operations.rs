//! How the line is running: the read projection behind the L4 Line
//! tab, `factory stats` and the Inbox's attention list (issue `#106`). Pure,
//! like `goals::evaluate` and `scenario::evaluate_signposts`: it is handed
//! tasks, runs, standing agents and a few journal-derived facts, with `now`
//! passed in rather than read off the clock, and it turns them into one
//! [`OperationsReport`]. Gathering those inputs from the store is
//! `factory-daemon`'s job; nothing here does I/O, and nothing here starts,
//! stops or changes anything -- a picture, not a controller (design §8).
//!
//! ## Words, fixed here
//!
//! *finished*, *scrapped*, *reworked* and *first pass* are
//! process-owned run history definitions. The predicates ([`is_finished`]
//! and its neighbours) and registry metric arithmetic are canonical
//! re-exports of `factory-process::operations`, not another evaluator here.
//! The separate production buckets are in `factory-process::production`;
//! the existing tests pin each projection's edge cases. Rework in
//! particular is not `attempt > 1` -- a scheduled task's every firing bumps
//! `attempt` -- but a `retry`, or a `manual`/`workflow` run whose task's
//! previous attempt failed or was cancelled ([`is_rework`]).
//!
//! * **cycle time** -- `started_at` to `ended_at` of a run that ended
//!   `done`. Done only: a failed or cancelled run did not complete the
//!   work, so its length says nothing about how long the work takes.
//! * **queue wait** -- `queued_at` to `started_at`: how long a run waited
//!   once it could have been dispatched. For a scheduled firing `queued_at`
//!   is already past any downtime and past the previous run's end (see
//!   `Run::queued_at`), so a daemon that was down or a task still running
//!   at its slot does not show up here. Only for a run that records
//!   `queued_at`; see "No data is not zero" below.
//! * **schedule lateness** -- `scheduled_for` to `started_at`: every second
//!   between a slot and its dispatch, whatever the cause. Reported apart
//!   from queue wait ([`ScheduleRow::last_late_s`]), never folded into it.
//! * **age** -- how long a run in progress has been going: `now -
//!   started_at`. A task that is due but not dispatched yet ages from its
//!   slot (`next_run_at`).
//! * **working time** -- a run's length, or its age, less the time it was
//!   blocked ([`worked`]). Only this is paced: an estimate says how long
//!   the work takes, and the finished runs it is otherwise compared with
//!   are counted the same way (#492).
//! * **recovery** -- from the end of the first failed run of a failure
//!   streak to the end of the same task's next run that ended `done`.
//!   Cancelled runs neither start nor end a streak.
//! * **intervention** -- what the record shows the owner doing to keep the
//!   line moving: a `manual` run of a task whose previous attempt ended
//!   failed or cancelled (run again), a run cancelled by the owner
//!   ([`FailKind::CancelledByPerson`]), and an answer the owner typed into
//!   a blocked run through `run.answer` ([`OperationsInput::answers`]). A
//!   `task.run` journals who asked, so a run an agent asked for is left
//!   out ([`OperationsInput::agent_runs`]); so is a cancel an agent asked
//!   for, which is `CancelledByAgent`. Two limits, pulling opposite ways:
//!   an agent that leaves its token out *is* the owner to Factory and is
//!   counted as one, and text typed straight into a run's terminal (not
//!   through `run.answer`) leaves no record and is not counted. Runs from
//!   before `task.run` journaled who asked count as the owner's.
//!
//! ## Percentiles and pace
//!
//! Every percentile here is nearest-rank over the sorted samples --
//! `index = round(p * (n - 1))`, the rule `scenario.rs` already uses for its
//! forecasts (one method, one place: [`factory_kernel::nearest_rank`]).
//! A run's pace is judged against the first of these there is
//! ([`PaceBasis`]):
//!
//! 1. **its task's estimate**, as the task carries it now -- somebody said
//!    how long this work takes. Past the high bound it is late, past
//!    [`ESTIMATE_OVERRUN`] times that bound badly so ([`estimate_lines`]);
//! 2. **its own task's finished runs**, at least [`MIN_HISTORY`] of them;
//! 3. **the same agent's finished runs in the same scope**, at least
//!    [`MIN_HISTORY`] of them;
//! 4. nothing. Fewer than [`MIN_HISTORY`] finished runs is "not enough
//!    history", which means no pace colour and never an `aging` exception
//!    -- a percentile of three runs is a guess wearing a number.
//!
//! The third step is the agent's runs and not the whole scope's because a
//! scope mixes work of very different lengths: a shell gate that fires
//! every few minutes and ends in seconds outnumbers everything else, and
//! its p85 calls every healthy coding run late. Nor is it the adapter's: a
//! manager's two-minute sweeps and an hour of building can both be
//! `claude-code`. A run with no pace is still not unwatched -- the
//! runtime's own suspicion ([`ExceptionKind::SuspectedStuck`]) needs no
//! history, and the run's timeout ends it as a failure.
//!
//! [`Aging::percentiles`] stays the whole scope's: the lines the chart
//! draws behind its dots, never what a dot is judged by.
//!
//! ## No data is not zero
//!
//! `queued_at`, `scheduled_for` and `fail_kind` did not exist before this
//! module did. A run made earlier has none of them, and a figure read off
//! those fields over a window that reaches back before them says so --
//! [`Figure::reason`] names [`OperationsReport::recorded_since`] -- instead
//! of reading the missing values as zeros. An old failed run with no
//! `fail_kind` is counted as `unclassified`, never as any one kind.
//!
//! ## The attention queue
//!
//! Only what a human can act on goes in it ([`ExceptionKind`]): an alert is
//! something a person must do something about; everything else is a
//! number in Flow or Health. A run that failed and will be retried is not
//! in it -- it is [`Flow::retrying`], a count -- and only one whose retries
//! are spent is (Dagster's *degraded* against *warning*). A task someone
//! closed (`Done` or `Cancelled`) is in it for none of its own reasons: not
//! for the failure it was closed on, nor for its schedule. A screen-read
//! suspicion is shown as a suspicion ([`Exception::suspicion`]) and never
//! as a status (`AGENTS.md`). A permanent agent is only ever judged on
//! whether its session is there, never on being quiet, and is never
//! `aging`. Each run appears at most once, as its most severe exception,
//! with any other kind it also matched listed in [`Exception::also`].
//!
//! An entry leaves it because the thing is over, never because time has
//! passed (#492). Missed slots stay until a later slot was kept
//! ([`factory_process::slot_gaps`]) or the owner has seen them; what was
//! missed stays on record in [`ScheduleRow::missed`] and
//! [`Health::missed_slots`]. A run past its estimate that still gives signs
//! of life is no entry but a note beside the run ([`AgingItem::note`]),
//! until it is silent as well or past the p95 line.

use chrono::{DateTime, Duration, Utc};
use factory_agents::agent::{AgentSession, AgentState, Lifetime};
use factory_assurance::metrics::MetricId;
use factory_process::choice::{self, Choice};
use factory_process::direct_figures::DirectFigures;
use factory_process::run::{FailKind, Run, RunStatus, Trigger};
use factory_process::task::{Estimate, EstimateFrom, Schedule, Task, TaskEntry, TaskStatus};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub use factory_process::operations::*;
pub use factory_process::slot_gaps::{SkippedSlots, SlotGaps};
use factory_process::slot_gaps::{last_kept_slot, on_time, reason_words};

/// How long past its slot a due task may sit undispatched before it counts
/// as late, when the caller names nothing -- two scheduler ticks at the
/// default tick, so a slot the next tick is about to fire is not an alarm.
pub const DEFAULT_LATE_AFTER_SECONDS: i64 = 120;

// ============================================================= run facts


// ================================================================= input

/// A scenario signpost that is past its threshold -- `ScenariosReport`'s
/// triggered list, handed over as it stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggeredSignpost {
    pub scenario: String,
    pub metric: MetricId,
    pub reason: String,
}

/// The health windows the page offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthWindow {
    #[default]
    #[serde(rename = "7d")]
    Week,
    #[serde(rename = "30d")]
    Month,
}

impl HealthWindow {
    pub fn days(self) -> i64 {
        match self {
            Self::Week => 7,
            Self::Month => 30,
        }
    }
}

/// Everything [`report`] reads. The daemon decides how much history to
/// hand over -- enough finished runs for the percentiles and both health
/// windows -- and which journal facts are recent enough to matter.
#[derive(Debug, Clone, Default)]
pub struct OperationsInput<'a> {
    pub now: DateTime<Utc>,
    pub tasks: &'a [Task],
    /// Every open run, plus the finished history.
    pub runs: &'a [Run],
    pub agents: &'a [AgentSession],
    /// Narrow everything to one scope and every scope nested under it --
    /// the subtree the rail means everywhere else; `None` is every scope.
    pub scope: Option<ScopeFilter>,
    /// Hand over [`Health::days`] and [`Health::finished_runs`] -- the
    /// tab's charts. The Inbox and `factory stats` read the report without
    /// them, and should not pay for them.
    pub detail: bool,
    pub window: HealthWindow,
    /// Session capacity per scope, where the config states one. Nothing
    /// enforces `max_sessions` today, so this is shown, never acted on.
    pub capacity: BTreeMap<String, u32>,
    /// A blocked run's reason in its agent's own words, by run id -- the
    /// journal line its `blocked` report wrote.
    pub block_reasons: BTreeMap<String, String>,
    /// The question a failed run's agent was still waiting on when the run
    /// ended (`pending_question`), by run id -- its task can be answered,
    /// which resumes the conversation, rather than only run again.
    pub questions: BTreeMap<String, String>,
    /// A question the orchestrator escalated to the owner, by run id: why.
    pub escalated: BTreeMap<String, String>,
    /// What the question a run is waiting on offers to pick from, by run id,
    /// with the question's short name (`choice::Waiting::key`).
    pub choices: BTreeMap<String, (String, Choice)>,
    /// A blocked run whose question was answered and whose agent has not said
    /// anything since, by run id: when it was answered.
    pub answered: BTreeMap<String, DateTime<Utc>>,
    /// When each open run last said anything, by run id: its newest
    /// journal entry. Silence past the p95 of its pace basis is a suspicion.
    pub last_progress: BTreeMap<String, DateTime<Utc>>,
    /// The gaps in every schedule, however old, and which of them somebody
    /// has seen. Whether one is over is worked out here, from `runs`.
    pub gaps: SlotGaps,
    pub signposts: Vec<TriggeredSignpost>,
    /// When the owner answered a blocked run (`run.answer`, journaled as
    /// `answer` by the owner) -- see "intervention" in the module doc.
    pub answers: Vec<DateTime<Utc>>,
    /// Manual runs an agent asked for, as `(task id, queued_at)` -- the
    /// `run_requested` entries an agent's `task.run` wrote. Not a person's
    /// "run again", so not an intervention.
    pub agent_runs: BTreeSet<(String, DateTime<Utc>)>,
    /// How long past its slot a due task may wait before it is late;
    /// `None` uses [`DEFAULT_LATE_AFTER_SECONDS`].
    pub late_after_seconds: Option<i64>,
    /// Every harness binary the daemon knows about (`#131`); the unhealthy
    /// ones are exceptions.
    pub harnesses: Vec<factory_agents::harness::HarnessRow>,
    /// Every `sandbox: openshell` agent's readiness (`#234`), with the
    /// scheduled tasks it would run.
    pub sandboxes: Vec<SandboxAttention>,
}

/// One sandboxed agent, for the attention queue.
#[derive(Debug, Clone, PartialEq)]
pub struct SandboxAttention {
    pub scope: String,
    pub agent: String,
    pub readiness: factory_environment::openshell::Readiness,
    /// `(task id, title)` of each task with an active schedule that
    /// dispatches to this agent.
    pub scheduled: Vec<(String, String)>,
}

/// The scope a report was asked for, and the subtree it covers: that scope
/// and every scope nested under it, by name. Which scopes are nested is the
/// config's to say (`Config::ancestors_of`), so the daemon works it out and
/// hands the names over.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeFilter {
    pub name: String,
    pub subtree: BTreeSet<String>,
}

impl ScopeFilter {
    /// Just `name` -- a scope with nothing nested under it.
    pub fn exactly(name: &str) -> Self {
        Self {
            name: name.to_string(),
            subtree: [name.to_string()].into_iter().collect(),
        }
    }

    pub fn covers(&self, scope: &str) -> bool {
        self.subtree.contains(scope)
    }
}

// ================================================================ report

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperationsReport {
    pub generated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Sorted by severity, then age, oldest first.
    pub attention: Vec<Exception>,
    /// One per scope with anything in flight, queued or retrying.
    pub flow: Vec<Flow>,
    pub aging: Aging,
    pub health: HealthReport,
    pub schedules: Vec<ScheduleRow>,
    /// Where the record of queue waits, slots and fail kinds begins --
    /// see "No data is not zero" in the module doc. `None` when no run
    /// handed over records them yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_since: Option<DateTime<Utc>>,
    /// What permanent agents did in their own conversations over the health
    /// window (#476). In no other part of this report.
    #[serde(default, skip_serializing_if = "DirectFigures::is_empty")]
    pub direct: DirectFigures,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Exception {
    pub kind: ExceptionKind,
    pub severity: Severity,
    /// The scope it belongs to; `None` for a signpost, which belongs to a
    /// scenario, and for a run whose task is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The standing agent, for `liveness_lost`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The schedule's slot it is about: the late one, or the first of those
    /// passed over. What tells two misses of one task apart (`#463`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<DateTime<Utc>>,
    /// When the condition began; `age_s` is `now` minus this.
    pub since: DateTime<Utc>,
    pub age_s: f64,
    /// Why, in the agent's own words when there are any.
    pub reason: String,
    pub actions: Vec<Action>,
    /// A guess, labelled as one wherever it is shown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspicion: bool,
    /// Something noticed, not something wrong.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub observation: bool,
    /// Other kinds the same run also matched -- a run appears once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<ExceptionKind>,
    /// The answers the question offers, to pick one from with one press or,
    /// with `multi`, `min` to `max` of (`task.answer` with `picked`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    /// Which question those options are under, to send back with a pick
    /// (`task.answer`'s `asked`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    /// The question was answered then, and its agent has not said that it
    /// went on: still blocked, but waiting for nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<DateTime<Utc>>,
}

impl Exception {
    /// What the question offers to pick from, if anything.
    pub fn choice(&self) -> Option<Choice> {
        (!self.options.is_empty()).then(|| Choice { options: self.options.clone(), multi: self.multi, min: self.min, max: self.max })
    }

    fn offering(mut self, offered: Option<&(String, Choice)>) -> Self {
        if let Some((asked, choice)) = offered {
            self.options = choice.options.clone();
            (self.multi, self.min, self.max) = (choice.multi, choice.min, choice.max);
            self.asked = Some(asked.clone());
        }
        self
    }
}

/// Work in flight by state, for one scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wip {
    /// Due and not dispatched yet.
    pub queued: u32,
    pub dispatching: u32,
    pub running: u32,
    pub blocked: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Flow {
    pub scope: String,
    pub wip: Wip,
    /// `wip.queued`, named for what the page calls it.
    pub queue_depth: u32,
    /// Over runs started in the health window.
    pub wait_p50: Figure,
    pub wait_p95: Figure,
    /// Open runs -- each holds one session.
    pub sessions_in_use: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions_max: Option<u32>,
    /// Tasks with a retry queued: failing, and not yet out of retries.
    pub retrying: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Queued,
    Dispatching,
    Running,
    Blocked,
}

/// One dot on the Aging WIP chart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgingItem {
    /// `None` for a task that is due and not dispatched: there is no run yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub task_id: String,
    pub title: String,
    pub scope: String,
    pub stage: Stage,
    pub age_s: f64,
    /// How long the run has worked, which its pace is judged by: its age less
    /// the time it was blocked ([`worked`]). `None` without a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace: Option<Pace>,
    pub basis: PaceBasis,
    /// Said beside the run and counted nowhere: it is past its estimate, or
    /// past what such runs usually take, and still gives signs of life.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScopePercentiles {
    pub scope: String,
    /// `None`: fewer than [`MIN_HISTORY`] runs ended done in this scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<AgePercentiles>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Aging {
    /// Oldest first.
    pub items: Vec<AgingItem>,
    pub percentiles: Vec<ScopePercentiles>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub window: Window,
    pub finished: u32,
    pub throughput_day: Figure,
    pub cycle_p50: Figure,
    pub cycle_p85: Figure,
    pub first_pass_yield: Figure,
    pub rework_rate: Figure,
    pub scrap_rate: Figure,
    pub fail_rate: Figure,
    /// Failed and cancelled runs by why. Only runs that record a kind.
    pub fail_by_kind: BTreeMap<FailKind, u32>,
    /// Failed or cancelled runs from before `fail_kind` was recorded.
    pub unclassified: u32,
    pub recover_p50: Figure,
    pub queue_wait_p50: Figure,
    pub queue_wait_p95: Figure,
    pub interventions: u32,
    pub interventions_per_100: Figure,
    /// Slots the schedules passed over in the window, each gap counted at its
    /// last slot. A gap that is over counts as much as one that is not.
    #[serde(default)]
    pub missed_slots: u32,
    /// The window cut into 24-hour steps from its start, oldest first -- the
    /// small multiples' lines and the cumulative flow diagram. Only with
    /// [`OperationsInput::detail`]. Steps, not
    /// calendar days: a window ends now, and each step of it lines up with
    /// the same step of the window before, which is what a ghost line is
    /// compared against.
    #[serde(default)]
    pub days: Vec<HealthDay>,
    /// Every run that finished in the window, newest first, at most
    /// [`FINISHED_RUNS_CAP`] -- the cycle-time scatter's dots. Only the
    /// current window carries them, and only with
    /// [`OperationsInput::detail`]; a ghost of a scatter is noise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finished_runs: Vec<FinishedRun>,
}

/// How many finished runs one report hands over for the scatter.
pub const FINISHED_RUNS_CAP: usize = 2000;

/// One 24-hour step of a health window. The counts are the same words
/// [`Health`]'s figures are made of, so a step's line and the window's
/// number cannot disagree; `waiting` and `in_progress` are how many runs
/// stood in each state at the step's end -- the two upper bands of a
/// cumulative flow diagram, over the cumulative `finished` below them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthDay {
    /// The step's end; it covers the 24 hours before it.
    pub to: DateTime<Utc>,
    pub finished: u32,
    pub done: u32,
    pub scrapped: u32,
    pub failed: u32,
    pub reworked: u32,
    pub first_pass: u32,
    /// The step's part of [`Health::missed_slots`].
    #[serde(default)]
    pub missed_slots: u32,
    /// Queued and not yet started at `to` -- only a run that records
    /// `queued_at` can say it was. The step ending now counts the queue
    /// instead ([`Flow::queue_depth`]): a run exists only once dispatched,
    /// so nothing on record is waiting at this instant.
    pub waiting: u32,
    /// Started and not yet ended at `to`.
    pub in_progress: u32,
}

/// A run that finished in the window: a dot on the cycle-time scatter when
/// it ended done, a count in the page's "since you last looked" either way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FinishedRun {
    pub run_id: String,
    pub task_id: String,
    pub ended_at: DateTime<Utc>,
    pub status: RunStatus,
    /// Only for a run that ended done -- see [`cycle_time`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_s: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthReport {
    pub window: HealthWindow,
    pub current: Health,
    /// The same length of time just before it -- the ghost line.
    pub previous: Health,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleState {
    /// Waiting for its next slot.
    Due,
    /// The slot passed and it has not been dispatched.
    Late,
    /// Slots were passed over without firing, and it has not worked since.
    Missed,
    Paused,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleRow {
    pub task_id: String,
    pub title: String,
    pub scope: String,
    /// How the schedule reads: `0 9 * * 1`, `every 600s`.
    pub schedule: String,
    /// The cron's timezone; `None` is UTC (or an `every` schedule, which no
    /// timezone changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<DateTime<Utc>>,
    pub state: ScheduleState,
    /// Slots passed over in the gaps still open: what its `schedule_missed`
    /// exception counts.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: u32,
    /// When the newest of those gaps was recorded, the `since` of that
    /// exception: how far somebody who marks them as seen has seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_at: Option<DateTime<Utc>>,
    /// Every slot passed over in the health window, over or not, seen or not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missed: Option<MissedSlots>,
    /// How late its newest scheduled firing started (`started_at -
    /// scheduled_for`); `None` before slots were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_late_s: Option<f64>,
    /// A retry is queued and will fire first.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub retrying: bool,
}

/// How many slots a schedule passed over, and between when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissedSlots {
    pub count: u32,
    pub first: DateTime<Utc>,
    pub last: DateTime<Utc>,
}

impl MissedSlots {
    /// All of `gaps` as one; `None` when there is none.
    fn of<'a>(gaps: impl IntoIterator<Item = &'a SkippedSlots>) -> Option<Self> {
        gaps.into_iter().map(|gap| Self { count: gap.count, first: gap.first, last: gap.last }).reduce(|all, gap| Self {
            count: all.count + gap.count,
            first: all.first.min(gap.first),
            last: all.last.max(gap.last),
        })
    }
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

// ================================================================= build

/// The whole report. See the module doc for what each part means.
/// The question a run is still waiting on: its agent's newest `blocked`
/// report, unless an answer (`answer`, whoever gave it) or a later report of
/// the agent's own came after it. A note does not take a question back.
/// `entries` oldest first, the way the store returns a run's journal.
pub fn pending_question(entries: &[TaskEntry]) -> Option<&str> {
    choice::open_question(entries).map(|entry| entry.message.as_str())
}

/// A question's reason with the orchestrator's word on why it is the
/// owner's, when it escalated one.
fn with_escalation(reason: String, escalated: Option<&String>) -> String {
    match escalated {
        Some(why) => format!("{reason} -- the orchestrator escalated it: {why}"),
        None => reason,
    }
}

pub fn report(input: &OperationsInput<'_>) -> OperationsReport {
    let now = input.now;
    let late_after = Duration::seconds(
        input
            .late_after_seconds
            .unwrap_or(DEFAULT_LATE_AFTER_SECONDS),
    );

    let tasks: BTreeMap<&str, &Task> = input
        .tasks
        .iter()
        .filter(|t| input.scope.as_ref().is_none_or(|s| s.covers(&t.scope)))
        .map(|t| (t.id.as_str(), t))
        .collect();
    // A run carries no scope of its own: it is joined through its task, and
    // one whose task is gone belongs to no scope -- counted only when no
    // scope is asked for, production.rs's stance on the same join.
    let runs: Vec<&Run> = input
        .runs
        .iter()
        .filter(|r| match &input.scope {
            None => true,
            Some(_) => tasks.contains_key(r.task_id.as_str()),
        })
        .collect();
    let owned: Vec<Run> = runs.iter().map(|r| (*r).clone()).collect();
    let scope_of = |task_id: &str| tasks.get(task_id).map(|t| t.scope.clone());

    // -- pace history ----------------------------------------------------
    let mut task_cycles: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    let mut agent_cycles: BTreeMap<(String, &str), Vec<f64>> = BTreeMap::new();
    let mut scope_cycles: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    // The time each finished run worked, like the age of the open ones below:
    // the two are only ever compared with each other.
    for run in &runs {
        if let Some(ct) = cycle_time(run).map(|_| worked(run, now)) {
            task_cycles
                .entry(run.task_id.as_str())
                .or_default()
                .push(ct);
            if let Some(scope) = scope_of(&run.task_id) {
                agent_cycles
                    .entry((scope.clone(), run.agent.as_str()))
                    .or_default()
                    .push(ct);
                scope_cycles.entry(scope).or_default().push(ct);
            }
        }
    }
    let scope_lines: BTreeMap<String, Option<AgePercentiles>> = scope_cycles
        .iter()
        .map(|(s, c)| (s.clone(), age_percentiles(c)))
        .collect();
    let basis_for = |run: &Run, task: Option<&Task>| -> (PaceBasis, Option<AgePercentiles>) {
        // What the agent said about this run, then what somebody said about
        // the task. A value the daemon filled in (#476) says less than the
        // finished runs below, and only stands in where there are too few.
        let filled = task.is_some_and(|t| {
            t.estimate_origin.as_ref().is_some_and(|o| {
                matches!(o.from, EstimateFrom::History | EstimateFrom::Table)
            })
        });
        let estimate = task.and_then(Task::effective_estimate);
        let lines = |e: &Estimate| (PaceBasis::Estimate, Some(estimate_lines(&e.time)));
        if let Some(own) = &run.agent_estimate {
            return lines(own);
        }
        if let Some(estimate) = estimate.as_ref().filter(|_| !filled) {
            return lines(estimate);
        }
        if let Some(lines) = task_cycles
            .get(run.task_id.as_str())
            .and_then(|c| age_percentiles(c))
        {
            return (PaceBasis::Task, Some(lines));
        }
        match task
            .and_then(|t| agent_cycles.get(&(t.scope.clone(), run.agent.as_str())))
            .and_then(|c| age_percentiles(c))
        {
            Some(lines) => (PaceBasis::Agent, Some(lines)),
            None => estimate.as_ref().map_or((PaceBasis::NotEnoughHistory, None), lines),
        }
    };

    let mut attention: Vec<Exception> = Vec::new();
    let mut aging_items: Vec<AgingItem> = Vec::new();
    let mut flow: BTreeMap<String, Flow> = BTreeMap::new();
    let flow_for = |flow: &mut BTreeMap<String, Flow>, scope: &str| -> Flow {
        flow.remove(scope).unwrap_or_else(|| Flow {
            scope: scope.to_string(),
            wip: Wip::default(),
            queue_depth: 0,
            wait_p50: Figure::of(None, 0, METRIC_EMPTY_NO_WAIT),
            wait_p95: Figure::of(None, 0, METRIC_EMPTY_NO_WAIT),
            sessions_in_use: 0,
            sessions_max: input.capacity.get(scope).copied(),
            retrying: 0,
        })
    };

    // -- open runs: flow, aging, and their exceptions ----------------------
    let open_tasks: BTreeSet<&str> = runs
        .iter()
        .filter(|r| !r.status.is_terminal())
        .map(|r| r.task_id.as_str())
        .collect();
    for run in runs.iter().filter(|r| !r.status.is_terminal()) {
        let task = tasks.get(run.task_id.as_str());
        let scope = task.map(|t| t.scope.clone()).unwrap_or_default();
        let title = task
            .map(|t| t.title.clone())
            .unwrap_or_else(|| run.task_id.clone());
        let mut f = flow_for(&mut flow, &scope);
        // The same rule `#179`'s admission counts against a declared limit:
        // still dispatching, or already holding a session. A run this
        // daemon is holding open on someone's answer with no session of its
        // own (an approval hold, `#184`) is open but is not spending
        // anything the harness or the account is charged for.
        if run.status == RunStatus::Dispatching || run.session.is_some() {
            f.sessions_in_use += 1;
        }
        let stage = match run.status {
            RunStatus::Dispatching => {
                f.wip.dispatching += 1;
                Stage::Dispatching
            }
            RunStatus::Blocked => {
                f.wip.blocked += 1;
                Stage::Blocked
            }
            _ => {
                f.wip.running += 1;
                Stage::Running
            }
        };
        flow.insert(scope.clone(), f);

        let age = seconds(now - run.started_at);
        let working = worked(run, now);
        let (basis, lines) = basis_for(run, task.copied());
        let mut item = AgingItem {
            run_id: Some(run.id.clone()),
            task_id: run.task_id.clone(),
            title: title.clone(),
            scope: scope.clone(),
            stage,
            age_s: age,
            worked_s: Some(working),
            pace: lines.as_ref().map(|l| pace(working, l)),
            basis,
            note: None,
        };

        // Every exception this run matches, most severe kept.
        let mut found: Vec<Exception> = Vec::new();
        let base = |kind, severity, since: DateTime<Utc>, reason: String, actions: Vec<Action>| {
            Exception {
                kind,
                severity,
                scope: task.map(|t| t.scope.clone()),
                task_id: Some(run.task_id.clone()),
                title: Some(title.clone()),
                run_id: Some(run.id.clone()),
                agent: None,
                slot: None,
                since,
                age_s: seconds(now - since),
                reason,
                actions,
                suspicion: false,
                observation: false,
                also: Vec::new(),
                options: Vec::new(),
                multi: false, min: None, max: None, asked: None, answered_at: None,
            }
        };
        if run.status == RunStatus::Blocked {
            let since = run.blocked_since.unwrap_or(run.started_at);
            let reason = input
                .block_reasons
                .get(&run.id)
                .cloned()
                .unwrap_or_else(|| "blocked, waiting for a human".into());
            let actions = match run.blocked_source {
                Some(factory_process::run::BlockSource::Verification)
                    if run.session.is_none()
                        && run.required_steps.iter().any(|s| {
                            s.kind == factory_process::control_plan::StepKind::Approval
                        }) =>
                {
                    vec![Action::Approve, Action::Reject, Action::Cancel]
                }
                Some(factory_process::run::BlockSource::Verification)
                    if reason.contains("failed:") =>
                {
                    vec![Action::AcceptRework, Action::Cancel]
                }
                _ => vec![Action::Answer, Action::Cancel],
            };
            let reason = with_escalation(reason, input.escalated.get(&run.id));
            let mut blocked = base(ExceptionKind::Blocked, Severity::High, since, reason, actions).offering(input.choices.get(&run.id));
            blocked.answered_at = input.answered.get(&run.id).copied();
            found.push(blocked);
        } else {
            if let Some(since) = run.block_suspected_since {
                let mut e = base(
                    ExceptionKind::SuspectedStuck,
                    Severity::Medium,
                    since,
                    "the runtime thinks this may be waiting for input; the agent has not said so"
                        .into(),
                    vec![Action::Cancel],
                );
                e.suspicion = true;
                found.push(e);
            } else if let (Some(last), Some(lines)) =
                (input.last_progress.get(&run.id), lines.as_ref())
            {
                let silent = seconds(now - *last);
                if silent > lines.p95 {
                    let mut e = base(
                        ExceptionKind::SuspectedStuck,
                        Severity::Medium,
                        *last,
                        format!(
                            "nothing said for {}, longer than {} ({})",
                            human(silent),
                            p95_words(basis),
                            human(lines.p95)
                        ),
                        vec![Action::Cancel],
                    );
                    e.suspicion = true;
                    found.push(e);
                }
            }
            if let Some(lines) = lines.as_ref() {
                let past = |line: String, value: f64| {
                    let blocked = age - working;
                    let without = if blocked < 60.0 { String::new() } else { format!(" without the {} it was blocked", human(blocked)) };
                    format!("running for {}{without}, past {line} ({})", human(working), human(value))
                };
                match pace(working, lines) {
                    Pace::AboveP95 => found.push(base(
                        ExceptionKind::Aging,
                        Severity::High,
                        run.started_at,
                        past(p95_words(basis), lines.p95),
                        vec![Action::Cancel],
                    )),
                    // Late and at work: nothing for anybody to do yet. With a
                    // suspicion beside it, the suspicion is the problem.
                    Pace::P85ToP95 => {
                        let note = past(p85_words(basis), lines.p85);
                        if !found.is_empty() {
                            found.push(base(ExceptionKind::Aging, Severity::Medium, run.started_at, note.clone(), vec![Action::Cancel]));
                        }
                        item.note = Some(note);
                    }
                    _ => {}
                }
            }
        }
        aging_items.push(item);
        if let Some(e) = keep_worst(found) {
            attention.push(e);
        }
    }

    // -- tasks: queued, retrying, exhausted, schedules --------------------
    let mut newest: BTreeMap<&str, &Run> = BTreeMap::new();
    for &run in &runs {
        let slot = newest.entry(run.task_id.as_str()).or_insert(run);
        if run.attempt > slot.attempt {
            *slot = run;
        }
    }
    let mut runs_of: BTreeMap<&str, Vec<&Run>> = BTreeMap::new();
    for &run in &runs {
        runs_of.entry(run.task_id.as_str()).or_default().push(run);
    }
    let current = Window::trailing(now, input.window.days());
    // The gaps of tasks this report covers.
    let gaps: Vec<&SkippedSlots> = input.gaps.skipped.iter().filter(|gap| tasks.contains_key(gap.task_id.as_str())).collect();
    let mut last_late: BTreeMap<&str, (DateTime<Utc>, f64)> = BTreeMap::new();
    for run in &runs {
        if let Some(slot) = run.scheduled_for {
            let late = seconds(run.started_at - slot);
            let entry = last_late
                .entry(run.task_id.as_str())
                .or_insert((run.started_at, late));
            if run.started_at > entry.0 {
                *entry = (run.started_at, late);
            }
        }
    }

    let mut schedules = Vec::new();
    for task in tasks.values() {
        let active = open_tasks.contains(task.id.as_str());
        if task.pending_retry.is_some() {
            let mut f = flow_for(&mut flow, &task.scope);
            f.retrying += 1;
            flow.insert(task.scope.clone(), f);
        }

        // Waiting for a `max_sessions` slot (`#179`) or for a budget (`#471`): the queue, same as a
        // due-and-not-dispatched schedule below, but aged from when the
        // wait began rather than from a schedule slot -- a manual or
        // retried run has no slot to measure from anyway. Checked first and
        // ahead of the schedule branch's own `!active` (which a waiting
        // task, having no run, already satisfies) so a scheduled task whose
        // own next slot also happens to have passed while it waits is
        // counted once, not twice.
        if let Some(wait) = task.slot_wait.as_ref().filter(|_| task.after.is_none()) {
            let mut f = flow_for(&mut flow, &task.scope);
            f.wip.queued += 1;
            f.queue_depth += 1;
            flow.insert(task.scope.clone(), f);
            aging_items.push(AgingItem {
                run_id: None,
                task_id: task.id.clone(),
                title: task.title.clone(),
                scope: task.scope.clone(),
                stage: Stage::Queued,
                age_s: seconds(now - wait.since),
                worked_s: None,
                pace: None,
                basis: PaceBasis::NotPaced,
                note: None,
            });
        } else {
            // Due and not dispatched: the queue.
            let overdue = task.next_run_at.filter(|at| {
                *at <= now
                    && task.after.is_none()
                    && task.schedule.is_some()
                    && !task.schedule_paused
                    && !active
            });
            if let Some(at) = overdue {
                if task.status == TaskStatus::Pending {
                    let mut f = flow_for(&mut flow, &task.scope);
                    f.wip.queued += 1;
                    f.queue_depth += 1;
                    flow.insert(task.scope.clone(), f);
                    aging_items.push(AgingItem {
                        run_id: None,
                        task_id: task.id.clone(),
                        title: task.title.clone(),
                        scope: task.scope.clone(),
                        stage: Stage::Queued,
                        age_s: seconds(now - at),
                        worked_s: None,
                        pace: None,
                        basis: PaceBasis::NotPaced,
                        note: None,
                    });
                }
            }
        }

        // The dead set: failed, and nothing will try again on its own. A
        // bench attempt's failure is the benchmark's data, not the line's.
        // A closed task is not in it: closing one keeps its last run's
        // failure, but whoever closed it has already dealt with it.
        if let Some(run) = newest.get(task.id.as_str()) {
            if run.status == RunStatus::Failed
                && task.pending_retry.is_none()
                && !active
                && task.bench_origin.is_none()
                && !task.status.is_terminal()
            {
                let since = run.ended_at.unwrap_or(run.started_at);
                let question = input.questions.get(&run.id);
                let mut actions = vec![Action::RunAgain];
                if question.is_some() {
                    actions.insert(0, Action::Answer);
                }
                if task.schedule.is_some() && !task.schedule_paused {
                    actions.push(Action::PauseSchedule);
                }
                let why = run.error.clone().unwrap_or_else(|| "failed".into());
                let reason = match question {
                    // The question first: it is what a person can act on,
                    // and answering it picks the conversation back up.
                    Some(question) => format!("waiting for your answer: {question} (attempt {} ended: {why})", run.attempt),
                    None if task.schedule.is_some() => {
                        format!("attempt {} failed with no retry left: {why}", run.attempt)
                    }
                    None => format!("attempt {} failed: {why}", run.attempt),
                };
                let (reason, offered) = match question {
                    Some(_) => (with_escalation(reason, input.escalated.get(&run.id)), input.choices.get(&run.id)),
                    None => (reason, None),
                };
                let failed = Exception {
                    kind: ExceptionKind::FailedExhausted,
                    severity: Severity::High,
                    scope: Some(task.scope.clone()),
                    task_id: Some(task.id.clone()),
                    title: Some(task.title.clone()),
                    run_id: Some(run.id.clone()),
                    agent: None,
                    slot: None,
                    since,
                    age_s: seconds(now - since),
                    reason,
                    actions,
                    suspicion: false,
                    observation: false,
                    also: Vec::new(),
                    options: Vec::new(),
                    multi: false, min: None, max: None, asked: None, answered_at: None,
                };
                attention.push(failed.offering(offered));
            }
        }

        let Some(schedule) = &task.schedule else {
            continue;
        };
        let kept = last_kept_slot(runs_of.get(task.id.as_str()).into_iter().flatten().copied(), on_time(late_after));
        let open: Vec<&SkippedSlots> = input.gaps.open(&task.id, kept).collect();
        let missed = MissedSlots::of(open.iter().copied());
        let newest = open.iter().map(|gap| gap.at).max();
        let late_at = task.next_run_at.filter(|at| *at + late_after < now);
        let state = if task.schedule_paused {
            ScheduleState::Paused
        } else if late_at.is_some() {
            ScheduleState::Late
        } else if missed.is_some() {
            ScheduleState::Missed
        } else {
            ScheduleState::Due
        };
        let (schedule_text, timezone) = describe(schedule);
        schedules.push(ScheduleRow {
            task_id: task.id.clone(),
            title: task.title.clone(),
            scope: task.scope.clone(),
            schedule: schedule_text,
            timezone,
            next_run_at: task.next_run_at,
            state,
            skipped: missed.map_or(0, |m| m.count),
            skipped_at: newest,
            missed: MissedSlots::of(gaps.iter().copied().filter(|gap| gap.task_id == task.id && current.contains(gap.last))),
            last_late_s: last_late.get(task.id.as_str()).map(|(_, late)| *late),
            retrying: task.pending_retry.is_some(),
        });

        // Nothing fires a closed task (`Task::fires`), though closing it
        // leaves its schedule and `next_run_at` standing: a slot of one
        // passing, or slots it skipped before, are nothing to act on.
        if task.schedule_paused || task.status.is_terminal() {
            continue;
        }
        let schedule_actions = |active: bool| {
            let mut a = Vec::new();
            if !active {
                a.push(Action::RunNow);
            }
            a.push(Action::SkipNext);
            a.push(Action::PauseSchedule);
            a
        };
        if let Some(at) = late_at {
            // With a retry queued, `next_run_at` is the retry's time, not
            // one of the schedule's slots -- say which it is.
            let what = if task.pending_retry.is_some() {
                format!("the retry due at {}", at.to_rfc3339())
            } else {
                format!("the slot at {}", at.to_rfc3339())
            };
            let reason = if active {
                format!("{what} passed while the previous run was still going")
            } else if let Some(budget) = task
                .slot_wait
                .as_ref()
                .and_then(|wait| wait.budget.as_ref())
            {
                format!("{what} passed while the budget of {} held it", budget.scope)
            } else if task.slot_wait.is_some() {
                // `#179`: dispatch was tried and held on `max_sessions`, not
                // skipped outright -- the Queued item beside this exception
                // already says so; this just avoids contradicting it.
                format!("{what} passed while it was waiting for a capacity slot")
            } else {
                format!("{what} passed and nothing was dispatched")
            };
            attention.push(Exception {
                kind: ExceptionKind::ScheduleLate,
                severity: Severity::Medium,
                scope: Some(task.scope.clone()),
                task_id: Some(task.id.clone()),
                title: Some(task.title.clone()),
                run_id: None,
                agent: None,
                slot: Some(at),
                since: at,
                age_s: seconds(now - at),
                reason,
                actions: schedule_actions(active),
                suspicion: false,
                observation: false,
                also: Vec::new(),
                options: Vec::new(),
                multi: false, min: None, max: None, asked: None, answered_at: None,
            });
        }
        if let (Some(MissedSlots { count, first, last }), Some(at)) = (missed, newest) {
            // Counted per reason rather than letting one entry's reason
            // speak for all of them: a night of downtime and one long run
            // are different stories, and a person should see both.
            let mut by_reason: BTreeMap<&str, u32> = BTreeMap::new();
            for s in &open {
                *by_reason.entry(reason_words(s.reason.as_deref())).or_default() += s.count;
            }
            let why = if by_reason.len() == 1 {
                by_reason.keys().next().expect("non-empty").to_string()
            } else {
                by_reason
                    .iter()
                    .map(|(why, n)| format!("{n} as {why}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            attention.push(Exception {
                kind: ExceptionKind::ScheduleMissed,
                severity: Severity::Medium,
                scope: Some(task.scope.clone()),
                task_id: Some(task.id.clone()),
                title: Some(task.title.clone()),
                run_id: None,
                agent: None,
                slot: Some(first),
                since: at,
                age_s: seconds(now - at),
                reason: format!(
                    "{count} slot{} between {} and {} never fired: {why}",
                    if count == 1 { "" } else { "s" },
                    first.to_rfc3339(),
                    last.to_rfc3339()
                ),
                actions: {
                    let mut actions = schedule_actions(active);
                    actions.push(Action::MarkSeen);
                    actions
                },
                suspicion: false,
                observation: false,
                also: Vec::new(),
                options: Vec::new(),
                multi: false, min: None, max: None, asked: None, answered_at: None,
            });
        }
    }

    // -- standing agents: session only, never silence ---------------------
    for agent in input.agents {
        if agent.lifetime != Lifetime::Permanent
            || agent.state != AgentState::Gone
            || !agent.declared
        {
            continue;
        }
        if input
            .scope
            .as_ref()
            .is_some_and(|s| !s.covers(&agent.scope))
        {
            continue;
        }
        attention.push(Exception {
            kind: ExceptionKind::LivenessLost,
            severity: Severity::High,
            scope: Some(agent.scope.clone()),
            task_id: None,
            title: None,
            run_id: None,
            agent: Some(agent.name.clone()),
            slot: None,
            since: agent.last_seen_at,
            age_s: seconds(now - agent.last_seen_at),
            reason: agent
                .error
                .clone()
                .unwrap_or_else(|| "the permanent agent's session is gone".into()),
            actions: Vec::new(),
            suspicion: false,
            observation: false,
            also: Vec::new(),
            options: Vec::new(),
            multi: false, min: None, max: None, asked: None, answered_at: None,
        });
    }

    // -- harnesses that do not start: one per binary (#131) ----------------
    // Host-wide, so a scope filter keeps one only when a task it holds is in
    // that scope's subtree.
    for h in input
        .harnesses
        .iter()
        .filter(|h| h.state == factory_agents::harness::HarnessState::Unhealthy)
    {
        if input
            .scope
            .as_ref()
            .is_some_and(|s| !h.held.iter().any(|t| s.covers(&t.scope)))
        {
            continue;
        }
        let since = h.unhealthy_since.or(h.checked_at).unwrap_or(now);
        let mut reason = format!(
            "{} does not start: {}",
            h.harness,
            h.reason.as_deref().unwrap_or("its probe failed")
        );
        if let Some(repair) = &h.repair {
            reason.push_str(&format!(". Repair: `{repair}`"));
        }
        match h.held.len() {
            0 => {}
            1 => reason.push_str(". 1 task is held on it"),
            n => reason.push_str(&format!(". {n} tasks are held on it")),
        }
        attention.push(Exception {
            kind: ExceptionKind::HarnessUnhealthy,
            severity: Severity::High,
            scope: None,
            // The one task, when there is only one: something to click.
            task_id: (h.held.len() == 1).then(|| h.held[0].task_id.clone()),
            title: Some(h.binary.clone()),
            run_id: None,
            agent: Some(h.harness.clone()),
            slot: None,
            since,
            age_s: seconds(now - since),
            reason,
            actions: Vec::new(),
            suspicion: false,
            observation: false,
            also: Vec::new(),
            options: Vec::new(),
            multi: false, min: None, max: None, asked: None, answered_at: None,
        });
    }

    // -- sandboxed agents that are not ready (#234) ------------------------
    for sb in &input.sandboxes {
        if input.scope.as_ref().is_some_and(|s| !s.covers(&sb.scope)) {
            continue;
        }
        let single = |list: &[(String, String)]| (list.len() == 1).then(|| list[0].0.clone());
        if sb.readiness.state == factory_environment::openshell::ReadinessState::Needs
            && !sb.scheduled.is_empty()
        {
            let mut reason = sb.readiness.reason();
            match sb.scheduled.len() {
                1 => reason.push_str(&format!(
                    ". Its scheduled task {:?} cannot run until then",
                    sb.scheduled[0].1
                )),
                n => reason.push_str(&format!(". {n} scheduled tasks cannot run until then")),
            }
            attention.push(Exception {
                kind: ExceptionKind::SandboxNotReady,
                severity: Severity::High,
                scope: Some(sb.scope.clone()),
                task_id: single(&sb.scheduled),
                title: Some(sb.agent.clone()),
                run_id: None,
                agent: Some(sb.agent.clone()),
                slot: None,
                since: sb.readiness.since,
                age_s: seconds(now - sb.readiness.since),
                reason,
                actions: Vec::new(),
                suspicion: false,
                observation: false,
                also: Vec::new(),
                options: Vec::new(),
                multi: false, min: None, max: None, asked: None, answered_at: None,
            });
        }
        if let Some(failure) = &sb.readiness.image_build_failure {
            let command = failure.command.as_ref()
                .map(|command| format!("; rebuild with `{command}`"))
                .unwrap_or_default();
            attention.push(Exception {
                kind: ExceptionKind::SandboxImageStale,
                severity: Severity::Medium,
                scope: Some(sb.scope.clone()),
                task_id: single(&sb.scheduled),
                title: Some(sb.agent.clone()),
                run_id: None,
                agent: Some(sb.agent.clone()),
                slot: None,
                since: failure.since,
                age_s: seconds(now - failure.since),
                reason: format!(
                    "the current sandbox image ({}) failed to build ({}); the selected image is older: {}{}",
                    failure.expected_key, failure.reason,
                    sb.readiness.image.as_deref().unwrap_or("unknown"), command
                ),
                actions: Vec::new(),
                suspicion: false,
                observation: false,
                also: Vec::new(),
                options: Vec::new(),
                multi: false, min: None, max: None, asked: None, answered_at: None,
            });
        }
        for expiring in &sb.readiness.expiring {
            let when = if expiring.days_left < 0 {
                format!("expired on {}", expiring.expires)
            } else {
                format!(
                    "expires on {} ({} days)",
                    expiring.expires, expiring.days_left
                )
            };
            // Since the warning window opened: the same item, ageing, on
            // every read -- not a new one each time.
            let since = expiring
                .expires
                .and_hms_opt(0, 0, 0)
                .map(|midnight| {
                    midnight.and_utc()
                        - Duration::days(factory_environment::openshell::EXPIRY_WARNING_DAYS)
                })
                .unwrap_or(now)
                .min(now);
            attention.push(Exception {
                kind: ExceptionKind::CredentialExpiring,
                severity: if expiring.days_left < 7 { Severity::High } else { Severity::Medium },
                scope: Some(sb.scope.clone()),
                task_id: single(&sb.scheduled),
                title: Some(expiring.provider.clone()),
                run_id: None,
                agent: Some(sb.agent.clone()),
                slot: None,
                since,
                age_s: seconds(now - since),
                reason: format!(
                    "the credential of the OpenShell provider {} {when}; renew it and put the new value in {}, \
                     then update expires: in the agent's openshell block",
                    expiring.provider, expiring.source
                ),
                actions: Vec::new(),
                suspicion: false,
                observation: false,
                also: Vec::new(),
                options: Vec::new(),
                multi: false, min: None, max: None, asked: None, answered_at: None,
            });
        }
    }

    // -- signposts: observations ------------------------------------------
    for sp in &input.signposts {
        attention.push(Exception {
            kind: ExceptionKind::TriggeredSignpost,
            severity: Severity::Low,
            scope: None,
            task_id: None,
            title: Some(sp.scenario.clone()),
            run_id: None,
            agent: None,
            slot: None,
            since: now,
            age_s: 0.0,
            reason: format!("{}: {}", sp.metric, sp.reason),
            actions: Vec::new(),
            suspicion: false,
            observation: true,
            also: Vec::new(),
            options: Vec::new(),
            multi: false, min: None, max: None, asked: None, answered_at: None,
        });
    }

    sort_attention(&mut attention);
    aging_items.sort_by(|a, b| {
        b.age_s
            .total_cmp(&a.age_s)
            .then_with(|| a.task_id.cmp(&b.task_id))
    });

    // -- health and the flow's waits ---------------------------------------
    let since = recorded_since(&owned);
    let mut waits_by_scope: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for run in owned.iter().filter(|r| current.contains(r.started_at)) {
        if let (Some(wait), Some(scope)) = (queue_wait(run), scope_of(&run.task_id)) {
            waits_by_scope.entry(scope).or_default().push(wait);
        }
    }
    let mut flow: Vec<Flow> = flow.into_values().collect();
    for f in &mut flow {
        let waits = waits_by_scope.get(&f.scope).cloned().unwrap_or_default();
        f.wait_p50 =
            Figure::percentile_of(&waits, 0.50, METRIC_EMPTY_NO_WAIT).recorded(&current, since);
        f.wait_p95 =
            Figure::percentile_of(&waits, 0.95, METRIC_EMPTY_NO_WAIT).recorded(&current, since);
    }

    let prev_runs = predecessors(&owned);
    let missed_in = |window: &Window| gaps.iter().filter(|gap| window.contains(gap.last)).map(|gap| gap.count).sum::<u32>();
    let steps = |window: &Window| {
        let mut days = health_days(&owned, window, &prev_runs);
        let mut from = window.from;
        for day in &mut days {
            day.missed_slots = missed_in(&Window { from, to: day.to });
            from = day.to;
        }
        days
    };
    let charts = input.detail;
    let queued_now: u32 = flow.iter().map(|f| f.wip.queued).sum();

    let percentiles = scope_lines
        .into_iter()
        .map(|(scope, lines)| ScopePercentiles { scope, lines })
        .collect();

    OperationsReport {
        generated_at: now,
        scope: input.scope.as_ref().map(|s| s.name.clone()),
        attention,
        flow,
        aging: Aging {
            items: aging_items,
            percentiles,
        },
        health: HealthReport {
            window: input.window,
            current: Health {
                days: if charts {
                    let mut days = steps(&current);
                    // The step ending now: a run is only made at dispatch,
                    // so nothing on record is "queued and not started" at
                    // this instant -- what is waiting now is the queue,
                    // tasks due and not dispatched, counted above.
                    if let Some(last) = days.last_mut() {
                        last.waiting = queued_now;
                    }
                    days
                } else {
                    Vec::new()
                },
                finished_runs: if charts {
                    let ended: Vec<&Run> = owned.iter().filter(|r| ended_in(r, &current)).collect();
                    finished_runs(&ended)
                } else {
                    Vec::new()
                },
                missed_slots: missed_in(&current),
                ..health(&owned, &current, since, &input.answers, &input.agent_runs)
            },
            // The ghost gets its steps for the lines; a ghost of a scatter
            // is noise, so it gets no runs, and none are computed for it.
            previous: Health {
                days: if charts {
                    steps(&current.previous())
                } else {
                    Vec::new()
                },
                missed_slots: missed_in(&current.previous()),
                ..health(
                    &owned,
                    &current.previous(),
                    since,
                    &input.answers,
                    &input.agent_runs,
                )
            },
        },
        schedules,
        recorded_since: since,
        // Counted by L4, and put in by who is asked for the whole report.
        direct: DirectFigures::default(),
    }
}

/// The health strip for one window.
pub fn health(
    runs: &[Run],
    window: &Window,
    since: Option<DateTime<Utc>>,
    answers: &[DateTime<Utc>],
    agent_runs: &BTreeSet<(String, DateTime<Utc>)>,
) -> Health {
    let finished: Vec<&Run> = runs.iter().filter(|r| ended_in(r, window)).collect();
    let n = finished.len();
    let prev = predecessors(runs);
    let share = |hit: &dyn Fn(&Run) -> bool| {
        Figure::of(
            (n > 0).then(|| finished.iter().filter(|&&r| hit(r)).count() as f64 / n as f64),
            n,
            METRIC_EMPTY_NO_FINISHED,
        )
    };

    let mut fail_by_kind: BTreeMap<FailKind, u32> = BTreeMap::new();
    let mut unclassified = 0;
    for run in finished.iter().filter(|r| is_scrapped(r)) {
        match run.fail_kind {
            Some(kind) => *fail_by_kind.entry(kind).or_default() += 1,
            None => unclassified += 1,
        }
    }

    let interventions = interventions(runs, window, answers, agent_runs);
    let cycles = cycle_times(runs, window);
    let waits = queue_waits(runs, window);
    Health {
        window: *window,
        finished: n as u32,
        throughput_day: Figure {
            value: Some(n as f64 / window.days().max(f64::EPSILON)),
            samples: n as u32,
            reason: None,
        },
        cycle_p50: Figure::percentile_of(&cycles, 0.50, METRIC_EMPTY_NO_DONE),
        cycle_p85: Figure::percentile_of(&cycles, 0.85, METRIC_EMPTY_NO_DONE),
        first_pass_yield: share(&|r| is_first_pass(r, &prev)),
        rework_rate: share(&|r| is_reworked(r, &prev)),
        scrap_rate: share(&is_scrapped),
        fail_rate: share(&is_failed),
        fail_by_kind,
        unclassified,
        recover_p50: Figure::percentile_of(
            &recovery_times(runs, window),
            0.50,
            METRIC_EMPTY_NO_RECOVERY,
        ),
        queue_wait_p50: Figure::percentile_of(&waits, 0.50, METRIC_EMPTY_NO_WAIT)
            .recorded(window, since),
        queue_wait_p95: Figure::percentile_of(&waits, 0.95, METRIC_EMPTY_NO_WAIT)
            .recorded(window, since),
        interventions,
        interventions_per_100: Figure::of(
            (n > 0).then(|| interventions as f64 * 100.0 / n as f64),
            n,
            METRIC_EMPTY_NO_FINISHED,
        ),
        missed_slots: 0,
        days: Vec::new(),
        finished_runs: Vec::new(),
    }
}

/// [`Health::days`]: `window` in 24-hour steps from its start, the last one
/// cut short at the window's end when the window is not whole days long.
pub fn health_days(runs: &[Run], window: &Window, prev: &Predecessors<'_>) -> Vec<HealthDay> {
    let step = Duration::days(1);
    let mut out = Vec::new();
    let mut from = window.from;
    while from < window.to {
        let to = (from + step).min(window.to);
        let slice = Window { from, to };
        let ended: Vec<&Run> = runs.iter().filter(|r| ended_in(r, &slice)).collect();
        let count = |hit: &dyn Fn(&Run) -> bool| ended.iter().filter(|&&r| hit(r)).count() as u32;
        // Standing at `to`: a run is in a state from the moment it entered
        // it up to, not including, the moment it left.
        let open_at = |r: &Run| r.ended_at.is_none_or(|end| end > to);
        out.push(HealthDay {
            to,
            finished: ended.len() as u32,
            done: count(&|r| r.status == RunStatus::Done),
            scrapped: count(&is_scrapped),
            failed: count(&is_failed),
            reworked: count(&|r| is_reworked(r, prev)),
            first_pass: count(&|r| is_first_pass(r, prev)),
            missed_slots: 0,
            waiting: runs
                .iter()
                .filter(|r| r.queued_at.is_some_and(|q| q <= to) && r.started_at > to && open_at(r))
                .count() as u32,
            in_progress: runs
                .iter()
                .filter(|r| r.started_at <= to && open_at(r))
                .count() as u32,
        });
        from = to;
    }
    out
}

/// [`Health::finished_runs`], newest first and capped.
fn finished_runs(finished: &[&Run]) -> Vec<FinishedRun> {
    let mut out: Vec<FinishedRun> = finished
        .iter()
        .map(|r| FinishedRun {
            run_id: r.id.clone(),
            task_id: r.task_id.clone(),
            ended_at: r.ended_at.expect("finished"),
            status: r.status,
            cycle_s: cycle_time(r),
        })
        .collect();
    out.sort_by(|a, b| {
        b.ended_at
            .cmp(&a.ended_at)
            .then_with(|| a.run_id.cmp(&b.run_id))
    });
    out.truncate(FINISHED_RUNS_CAP);
    out
}

/// Interventions in `window`, as the module doc defines them.
pub fn interventions(
    runs: &[Run],
    window: &Window,
    answers: &[DateTime<Utc>],
    agent_runs: &BTreeSet<(String, DateTime<Utc>)>,
) -> u32 {
    // A person's "run again" is exactly production.rs's manual rework --
    // less the ones an agent asked for.
    let prev = predecessors(runs);
    let by_agent = |r: &Run| {
        r.queued_at
            .is_some_and(|q| agent_runs.contains(&(r.task_id.clone(), q)))
    };
    let run_again = runs
        .iter()
        .filter(|r| {
            r.trigger == Trigger::Manual && window.contains(r.started_at) && is_rework(r, &prev)
        })
        .filter(|r| !by_agent(r))
        .count();
    let cancels = runs
        .iter()
        .filter(|r| r.fail_kind == Some(FailKind::CancelledByPerson) && ended_in(r, window))
        .count();
    let answered = answers.iter().filter(|at| window.contains(**at)).count();
    (run_again + cancels + answered) as u32
}

/// The most severe of a run's exceptions, the rest named in `also`. Ties go
/// to the more specific kind -- `ExceptionKind`'s own order.
fn keep_worst(mut found: Vec<Exception>) -> Option<Exception> {
    found.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.kind.cmp(&b.kind)));
    let mut iter = found.into_iter();
    let mut worst = iter.next()?;
    worst.also = iter.map(|e| e.kind).collect();
    Some(worst)
}

/// Severity first, then the oldest first; the rest only to keep the order
/// stable between two reads of the same state.
pub fn sort_attention(attention: &mut [Exception]) {
    attention.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then(b.age_s.total_cmp(&a.age_s))
            .then(a.kind.cmp(&b.kind))
            .then(a.task_id.cmp(&b.task_id))
            .then(a.run_id.cmp(&b.run_id))
            .then(a.agent.cmp(&b.agent))
    });
}

fn describe(schedule: &Schedule) -> (String, Option<String>) {
    match schedule {
        Schedule::Cron(c) => (c.expr.clone(), c.timezone.clone()),
        Schedule::Every { seconds } => (format!("every {seconds}s"), None),
    }
}

/// What the p85 line of `basis` is called in a reason.
fn p85_words(basis: PaceBasis) -> String {
    match basis {
        PaceBasis::Estimate => "the high bound of its task's estimate".into(),
        _ => format!("the p85 of {}", history_words(basis)),
    }
}

/// [`p85_words`] for the p95 line.
fn p95_words(basis: PaceBasis) -> String {
    match basis {
        PaceBasis::Estimate => {
            format!("{ESTIMATE_OVERRUN} times the high bound of its task's estimate")
        }
        _ => format!("the p95 of {}", history_words(basis)),
    }
}

fn history_words(basis: PaceBasis) -> &'static str {
    match basis {
        PaceBasis::Task => "this task's finished runs",
        _ => "its agent's finished runs in this scope",
    }
}

/// `90s`, `12m`, `3.5h`, `2.0d` -- enough for a reason line.
fn human(secs: f64) -> String {
    if secs < 120.0 {
        format!("{secs:.0}s")
    } else if secs < 7200.0 {
        format!("{:.0}m", secs / 60.0)
    } else if secs < 172_800.0 {
        format!("{:.1}h", secs / 3600.0)
    } else {
        format!("{:.1}d", secs / 86_400.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_agents::agent::Role;
    use factory_process::task::{CronSchedule, PendingRetry, SessionRef};

    fn with_session(mut r: Run) -> Run {
        r.session = Some(SessionRef {
            runtime: "herdr".into(),
            handle: "h".into(),
            meta: Default::default(),
        });
        r
    }

    fn now() -> DateTime<Utc> {
        "2026-09-25T12:00:00Z".parse().unwrap()
    }

    /// `mins` minutes before `now()`.
    fn ago(mins: i64) -> DateTime<Utc> {
        now() - Duration::minutes(mins)
    }

    fn task(id: &str, scope: &str) -> Task {
        Task {
            estimate_origin: None,
            after: None,
            after_condition: None,
            id: id.into(),
            title: format!("title of {id}"),
            instructions: String::new(),
            scope: scope.into(),
            agent: "shell".into(),
            runtime: "herdr".into(),
            status: TaskStatus::Pending,
            schedule: None,
            estimate_seconds: None,
            estimate: None,
            result: None,
            routed_to: None,
            error: None,
            runs: 0,
            ack_timeout_seconds: None,
            timeout_seconds: None,
            blocked_timeout_seconds: None,
            labels: Default::default(),
            created_at: ago(100_000),
            updated_at: ago(100_000),
            last_run_at: None,
            next_run_at: None,
            worktree: false,
            knowledge_hints: false,
            workflow_origin: None,
            parent_task_id: None,
            decomposition_part: None,
            depends_on: Vec::new(),
            bench_origin: None,
            retry: None,
            pending_retry: None,
            schedule_paused: false,
            category: None,
            intake: None,
            failure: None,
            closure: None,
            slot_wait: None,
            deliver: None,
            direct: None,
            created_from: None,
        }
    }

    fn scheduled(mut t: Task, next: DateTime<Utc>) -> Task {
        t.schedule = Some(Schedule::Cron(CronSchedule {
            expr: "0 9 * * 1".into(),
            timezone: Some("Europe/Berlin".into()),
        }));
        t.next_run_at = Some(next);
        t
    }

    /// A run of `task` that started `started` minutes ago and, with `ended`,
    /// finished that many minutes ago. Recorded the way a run made today is:
    /// queued the moment it started.
    fn run(
        id: &str,
        task: &str,
        attempt: u32,
        status: RunStatus,
        started: i64,
        ended: Option<i64>,
    ) -> Run {
        Run {
            artifacts: Vec::new(),
            id: id.into(),
            task_id: task.into(),
            attempt,
            status,
            trigger: Trigger::Manual,
            agent: "shell".into(),
            adapter: "shell".into(),
            worktree_path: None,
            worktree_branch: None,
            runtime: "herdr".into(),
            session: None,
            last_session: None,
            token: None,
            spent_token_sha256: None,
            superseded_token_sha256s: Vec::new(),
            continued_from: None,
            workflow_round: 0,
            feedback: None,
            resume_context: None,
            resumed_session: None,
            original_estimate: None,
            estimate_origin: None,
            agent_estimate: None,
            estimate_asked: false,
            provider_account: None,
            re_estimate: None,
            result: None,
            routed_to: None,
            error: None,
            started_at: ago(started),
            ended_at: ended.map(ago),
            queued_at: Some(ago(started)),
            scheduled_for: None,
            fail_kind: None,
            blocked_since: None,
            blocked_source: None,
            blocked_secs: 0,
            block_suspected_since: None,
            turn_ended_at: None,
            turn_end_reason: None,
            turn_ended_session_id: None,
            timeout_warned_at: None,
            cost_warned_at: None,
            required_steps: Vec::new(),
            usage: None,
            direct: None,
        }
    }

    /// A run from before the operations facts existed.
    fn old(mut r: Run) -> Run {
        r.queued_at = None;
        r.scheduled_for = None;
        r.fail_kind = None;
        r
    }

    /// `n` done runs of `task`, each `mins` minutes long, finished well
    /// before any window edge the tests look at.
    fn history(task: &str, n: u32, mins: &[i64]) -> Vec<Run> {
        (0..n)
            .map(|i| {
                let len = mins[i as usize % mins.len()];
                let end = 600 + i as i64 * 10;
                run(
                    &format!("{task}-h{i}"),
                    task,
                    i + 1,
                    RunStatus::Done,
                    end + len,
                    Some(end),
                )
            })
            .collect()
    }

    fn input<'a>(tasks: &'a [Task], runs: &'a [Run]) -> OperationsInput<'a> {
        OperationsInput {
            now: now(),
            tasks,
            runs,
            ..Default::default()
        }
    }

    // -- run facts --------------------------------------------------------

    #[test]
    fn the_production_words_hold_their_edge_cases() {
        // production.rs's own: scrapped first time round is neither
        // reworked nor first pass; a manual re-run after it is reworked.
        let scrapped = run("a", "t", 1, RunStatus::Failed, 20, Some(15));
        let rerun = run("b", "t", 2, RunStatus::Done, 10, Some(5));
        let runs = vec![scrapped.clone(), rerun.clone()];
        let prev = predecessors(&runs);
        assert!(
            is_scrapped(&scrapped)
                && !is_reworked(&scrapped, &prev)
                && !is_first_pass(&scrapped, &prev)
        );
        assert!(
            is_reworked(&rerun, &prev) && !is_first_pass(&rerun, &prev) && !is_scrapped(&rerun)
        );
        let cancelled = run("c", "t", 1, RunStatus::Cancelled, 10, Some(5));
        assert!(
            is_scrapped(&cancelled) && !is_failed(&cancelled),
            "a cancel is scrap, not a failure"
        );
        let open = run("d", "t", 1, RunStatus::Running, 10, None);
        assert!(!is_finished(&open) && !is_scrapped(&open));
    }

    #[test]
    fn a_scheduled_firing_is_never_rework_and_a_retry_always_is() {
        // attempt counts firings of standing work, not corrections: the
        // hundredth scheduled firing after a failure, done clean, is a
        // first pass (the fix production.rs made in #110).
        let failed = run("a", "t", 99, RunStatus::Failed, 20, Some(15));
        let mut firing = run("b", "t", 100, RunStatus::Done, 10, Some(5));
        firing.trigger = Trigger::Schedule;
        let mut retry = run("c", "u", 2, RunStatus::Done, 10, Some(5));
        retry.trigger = Trigger::Retry;
        let runs = vec![failed, firing.clone(), retry.clone()];
        let prev = predecessors(&runs);
        assert!(!is_reworked(&firing, &prev) && is_first_pass(&firing, &prev));
        assert!(
            is_reworked(&retry, &prev),
            "a retry is rework even with no predecessor in view"
        );
        let again = run("d", "v", 7, RunStatus::Done, 10, Some(5));
        assert!(
            !is_reworked(&again, &predecessors(std::slice::from_ref(&again))),
            "a predecessor out of view did not fail"
        );
    }

    #[test]
    fn cycle_time_is_done_only_and_queue_wait_is_unknown_for_old_runs() {
        assert_eq!(
            cycle_time(&run("a", "t", 1, RunStatus::Done, 30, Some(20))),
            Some(600.0)
        );
        assert_eq!(
            cycle_time(&run("b", "t", 1, RunStatus::Failed, 30, Some(20))),
            None
        );
        let mut waited = run("c", "t", 1, RunStatus::Done, 30, Some(20));
        waited.queued_at = Some(ago(32));
        assert_eq!(queue_wait(&waited), Some(120.0));
        assert_eq!(queue_wait(&old(waited)), None, "unknown, never zero");
    }

    // -- percentiles and pace ----------------------------------------------

    #[test]
    fn percentiles_are_nearest_rank_and_monotone() {
        let v: Vec<f64> = (1..=10).map(f64::from).collect();
        // round(p * 9): p50 -> index 5 (4.5 rounds up), p95 -> index 9.
        assert_eq!(percentile(&v, 0.50), Some(6.0));
        assert_eq!(percentile(&v, 0.95), Some(10.0));
        assert_eq!(percentile(&v, 0.0), Some(1.0));
        assert_eq!(percentile(&[], 0.5), None);
        let reversed: Vec<f64> = v.iter().rev().copied().collect();
        assert_eq!(
            percentile(&reversed, 0.50),
            Some(6.0),
            "order of the input does not matter"
        );
        let lines = age_percentiles(&v).unwrap();
        assert!(lines.p50 <= lines.p70 && lines.p70 <= lines.p85 && lines.p85 <= lines.p95);
        assert_eq!(lines.samples, 10);
    }

    #[test]
    fn fewer_than_five_samples_is_not_enough_history() {
        assert_eq!(age_percentiles(&[1.0, 2.0, 3.0, 4.0]), None);
        assert!(age_percentiles(&[1.0, 2.0, 3.0, 4.0, 5.0]).is_some());
    }

    #[test]
    fn pace_reads_each_band_and_a_value_on_a_line_is_still_below_it() {
        let lines = AgePercentiles {
            p50: 10.0,
            p70: 20.0,
            p85: 30.0,
            p95: 40.0,
            samples: 9,
        };
        assert_eq!(pace(5.0, &lines), Pace::BelowP50);
        assert_eq!(pace(10.0, &lines), Pace::BelowP50);
        assert_eq!(pace(15.0, &lines), Pace::P50ToP70);
        assert_eq!(pace(25.0, &lines), Pace::P70ToP85);
        assert_eq!(pace(35.0, &lines), Pace::P85ToP95);
        assert_eq!(pace(41.0, &lines), Pace::AboveP95);
    }

    // -- aging --------------------------------------------------------------

    #[test]
    fn a_run_is_paced_against_its_own_task_when_it_has_five_finished_runs() {
        let tasks = vec![task("t", "demo")];
        let mut runs = history("t", 5, &[10]);
        runs.push(run("live", "t", 6, RunStatus::Running, 60, None));
        let r = report(&input(&tasks, &runs));
        let item = r
            .aging
            .items
            .iter()
            .find(|i| i.run_id.as_deref() == Some("live"))
            .unwrap();
        assert_eq!(item.basis, PaceBasis::Task);
        assert_eq!(item.pace, Some(Pace::AboveP95));
        let aging = r
            .attention
            .iter()
            .find(|e| e.kind == ExceptionKind::Aging)
            .unwrap();
        assert_eq!(aging.severity, Severity::High);
        assert_eq!(aging.run_id.as_deref(), Some("live"));
        assert!(aging.reason.contains("p95"), "{}", aging.reason);
    }

    #[test]
    fn a_task_with_little_history_falls_back_to_its_agents_runs_in_the_scope() {
        let tasks = vec![task("new", "demo"), task("a", "demo"), task("b", "demo")];
        let mut runs = history("a", 3, &[10]);
        runs.extend(history("b", 3, &[10]));
        // 12 minutes against an agent whose runs here all took 10: past p95.
        runs.push(run("live", "new", 1, RunStatus::Running, 12, None));
        let r = report(&input(&tasks, &runs));
        let item = r
            .aging
            .items
            .iter()
            .find(|i| i.run_id.as_deref() == Some("live"))
            .unwrap();
        assert_eq!(item.basis, PaceBasis::Agent);
        let aging = r
            .attention
            .iter()
            .find(|e| e.kind == ExceptionKind::Aging)
            .unwrap();
        assert_eq!(aging.severity, Severity::High);
        assert_eq!(
            aging.reason,
            "running for 12m, past the p95 of its agent's finished runs in this scope (10m)"
        );
    }

    /// `r`, made by `agent` on `adapter`.
    fn by(mut r: Run, agent: &str, adapter: &str) -> Run {
        r.agent = agent.into();
        r.adapter = adapter.into();
        r
    }

    /// A scope whose history is a shell gate's: 40 runs of a minute each.
    fn gate_history() -> Vec<Run> {
        history("gate", 40, &[1])
    }

    fn live(r: &OperationsReport) -> &AgingItem {
        r.aging
            .items
            .iter()
            .find(|i| i.run_id.as_deref() == Some("live"))
            .unwrap()
    }

    fn estimated(mut t: Task, low: u64, expected: u64, high: u64) -> Task {
        t.estimate = Some(factory_process::task::Estimate {
            time: factory_process::task::TimeEstimateRange {
                low,
                expected,
                high,
            },
            cost: None,
        });
        t
    }

    #[test]
    fn a_run_within_its_tasks_estimate_is_not_aging_whatever_the_scope_usually_takes() {
        // irrlicht, 2026-12-12: 45 minutes into work estimated at 2.5h to
        // 5h, flagged against a scope of short gate runs.
        let tasks = vec![
            task("gate", "demo"),
            estimated(task("t", "demo"), 9000, 13_500, 18_000),
        ];
        let mut runs = gate_history();
        runs.push(run("live", "t", 1, RunStatus::Running, 45, None));
        let r = report(&input(&tasks, &runs));
        assert_eq!(live(&r).basis, PaceBasis::Estimate);
        assert_eq!(live(&r).pace, Some(Pace::BelowP50));
        assert!(r.attention.is_empty(), "{:?}", r.attention);
    }

    #[test]
    fn an_estimate_outranks_the_tasks_own_finished_runs() {
        let tasks = vec![estimated(task("t", "demo"), 1800, 3600, 7200)];
        let mut runs = history("t", 5, &[1]);
        runs.push(run("live", "t", 6, RunStatus::Running, 30, None));
        let r = report(&input(&tasks, &runs));
        assert_eq!(live(&r).basis, PaceBasis::Estimate);
        assert!(r.attention.is_empty(), "{:?}", r.attention);
    }

    /// What is said of the run `live`: its exceptions, and the note beside it.
    fn said_of_live(r: &OperationsReport) -> (Vec<(ExceptionKind, Severity, String)>, Option<String>) {
        let of_live = r.attention.iter().filter(|e| e.run_id.as_deref() == Some("live"));
        (of_live.map(|e| (e.kind, e.severity, e.reason.clone())).collect(), live(r).note.clone())
    }

    #[test]
    fn a_value_the_daemon_filled_in_gives_way_to_finished_runs_and_the_agents_own_wins_over_both() {
        let filled = |from| {
            let mut task = estimated(task("t", "demo"), 1800, 3600, 7200);
            task.estimate_origin = Some(factory_process::task::EstimateOrigin { from, ..factory_process::task::EstimateOrigin::given(false) });
            vec![task]
        };
        let now = run("live", "t", 6, RunStatus::Running, 30, None);
        let mut runs = history("t", 5, &[1]);
        runs.push(now.clone());
        for from in [EstimateFrom::Table, EstimateFrom::History] {
            let tasks = filled(from);
            assert_eq!(live(&report(&input(&tasks, &runs))).basis, PaceBasis::Task, "five finished runs say more");
            let alone = vec![now.clone()];
            assert_eq!(live(&report(&input(&tasks, &alone))).basis, PaceBasis::Estimate, "better than nothing");
        }
        let given = filled(EstimateFrom::Given);
        assert_eq!(live(&report(&input(&given, &runs))).basis, PaceBasis::Estimate);

        // What the agent said for this run, over a task with no estimate and five runs of a minute.
        runs.last_mut().unwrap().agent_estimate = Some(Estimate::about(7200));
        let tasks = vec![task("t", "demo")];
        let said = report(&input(&tasks, &runs));
        assert_eq!((live(&said).basis, live(&said).pace), (PaceBasis::Estimate, Some(Pace::BelowP50)));
    }

    #[test]
    fn a_run_past_its_estimate_has_a_note_and_far_past_it_is_a_problem() {
        // High bound 5h: late from there, badly late from 7.5h.
        let tasks = vec![estimated(task("t", "demo"), 9000, 13_500, 18_000)];
        let aging_at = |mins: i64| said_of_live(&report(&input(&tasks, &[run("live", "t", 1, RunStatus::Running, mins, None)])));
        assert_eq!(aging_at(300), (vec![], None), "on the bound is not past it");
        assert_eq!(aging_at(330), (vec![], Some("running for 5.5h, past the high bound of its task's estimate (5.0h)".into())));
        let far = "running for 8.0h, past 1.5 times the high bound of its task's estimate (7.5h)";
        assert_eq!(aging_at(480), (vec![(ExceptionKind::Aging, Severity::High, far.into())], None));
    }

    #[test]
    fn a_run_past_its_estimate_that_may_be_stuck_is_a_problem() {
        let tasks = vec![estimated(task("t", "demo"), 1800, 2700, 3600)];
        let mut stuck = run("live", "t", 1, RunStatus::Running, 70, None);
        stuck.block_suspected_since = Some(ago(5));
        let runs = [stuck];
        let r = report(&input(&tasks, &runs));
        assert_eq!(r.attention.len(), 1);
        assert_eq!((r.attention[0].kind, r.attention[0].also.as_slice()), (ExceptionKind::SuspectedStuck, &[ExceptionKind::Aging][..]));
        assert!(live(&r).note.is_some(), "and it is still past its estimate");
    }

    #[test]
    fn the_time_a_run_was_blocked_is_not_time_it_worked() {
        let tasks = vec![estimated(task("t", "demo"), 1800, 2700, 3600)];
        let said = |blocked_mins: u64, age: i64| {
            let mut live = run("live", "t", 1, RunStatus::Running, age, None);
            live.blocked_secs = blocked_mins * 60;
            said_of_live(&report(&input(&tasks, &[live])))
        };
        assert_eq!(said(40, 70), (vec![], None), "30 minutes of work against an hour");
        let (problems, note) = said(40, 110);
        assert!(problems.is_empty());
        assert_eq!(note.as_deref(), Some("running for 70m without the 40m it was blocked, past the high bound of its task's estimate (60m)"));
        assert!(said(0, 70).1.is_some(), "never blocked, it is past it");

        // Blocked now: that wait is no work either, and the run has no note.
        let mut waiting = run("live", "t", 1, RunStatus::Blocked, 200, None);
        waiting.blocked_since = Some(ago(150));
        let runs = [waiting];
        let r = report(&input(&tasks, &runs));
        assert_eq!((live(&r).age_s, live(&r).worked_s), (200.0 * 60.0, Some(50.0 * 60.0)));
        assert_eq!((live(&r).pace, &live(&r).note), (Some(Pace::P50ToP70), &None));
    }

    #[test]
    fn a_history_is_the_time_its_runs_worked() {
        // Five runs of 60 minutes that waited 50 of them for an answer.
        let tasks = vec![task("t", "demo")];
        let mut runs = history("t", 5, &[60]);
        for run in &mut runs {
            run.blocked_secs = 50 * 60;
        }
        runs.push(run("live", "t", 6, RunStatus::Running, 30, None));
        let r = report(&input(&tasks, &runs));
        let lines = r.aging.percentiles[0].lines.expect("five runs are enough");
        assert_eq!((lines.p50, lines.p95), (600.0, 600.0));
        let (problems, _) = said_of_live(&r);
        assert_eq!(problems.iter().map(|(kind, ..)| *kind).collect::<Vec<_>>(), [ExceptionKind::Aging], "30 minutes of work against 10");
        assert_eq!(r.health.current.cycle_p50.value, Some(3600.0), "the cycle time stays what it is");
    }

    #[test]
    fn a_point_estimate_is_its_own_high_bound() {
        // The older `estimate_seconds` alone, as a task made before ranges has.
        let mut t = task("t", "demo");
        t.estimate_seconds = Some(3600);
        let tasks = vec![t];
        for (mins, problem, noted) in [(59, false, false), (70, false, true), (100, true, false)] {
            let runs = vec![run("live", "t", 1, RunStatus::Running, mins, None)];
            let r = report(&input(&tasks, &runs));
            assert_eq!(live(&r).basis, PaceBasis::Estimate);
            let (problems, note) = said_of_live(&r);
            assert_eq!((!problems.is_empty(), note.is_some()), (problem, noted), "{mins}m");
        }
    }

    #[test]
    fn a_scope_full_of_short_shell_runs_says_nothing_about_another_agents_run() {
        // The root scope, 2026-12-26: a claude-code run six minutes in,
        // flagged against the 84s its scheduled shell runs take. The
        // manager's short sweeps share its adapter and not its work.
        let tasks = vec![
            task("gate", "demo"),
            task("sweep", "demo"),
            task("t", "demo"),
        ];
        let mut runs = gate_history();
        runs.extend(
            history("sweep", 20, &[3])
                .into_iter()
                .map(|r| by(r, "manager", "claude-code")),
        );
        runs.push(by(
            run("live", "t", 1, RunStatus::Running, 6, None),
            "claude-code",
            "claude-code",
        ));
        let mut inp = input(&tasks, &runs);
        inp.last_progress.insert("live".into(), ago(5));
        let r = report(&inp);
        assert_eq!(live(&r).basis, PaceBasis::NotEnoughHistory);
        assert_eq!(live(&r).pace, None);
        assert!(r.attention.is_empty(), "{:?}", r.attention);

        // Without a pace, the runtime's own suspicion still gets through.
        runs.last_mut().unwrap().block_suspected_since = Some(ago(4));
        let r = report(&input(&tasks, &runs));
        assert_eq!(r.attention.len(), 1, "{:?}", r.attention);
        assert_eq!(r.attention[0].kind, ExceptionKind::SuspectedStuck);
    }

    #[test]
    fn a_real_overrun_is_still_flagged_in_a_scope_full_of_short_shell_runs() {
        // Five builds of 30 minutes by the same agent: 40 minutes is late,
        // 20 is not, whatever the gate's runs or another scope's take.
        let tasks = vec![
            task("gate", "demo"),
            task("built", "demo"),
            task("elsewhere", "other"),
            task("t", "demo"),
        ];
        let mut runs = gate_history();
        for (task, mins) in [("built", 30), ("elsewhere", 600)] {
            runs.extend(
                history(task, 5, &[mins])
                    .into_iter()
                    .map(|r| by(r, "builder", "claude-code")),
            );
        }
        for (mins, late) in [(20, false), (40, true)] {
            let mut runs = runs.clone();
            runs.push(by(
                run("live", "t", 1, RunStatus::Running, mins, None),
                "builder",
                "claude-code",
            ));
            let r = report(&input(&tasks, &runs));
            assert_eq!(live(&r).basis, PaceBasis::Agent);
            let flagged: Vec<_> = r.attention.iter().map(|e| (e.kind, e.severity)).collect();
            let expected = match late {
                true => vec![(ExceptionKind::Aging, Severity::High)],
                false => vec![],
            };
            assert_eq!(flagged, expected, "{mins}m");
        }
    }

    #[test]
    fn with_too_little_history_anywhere_there_is_no_pace_and_no_aging() {
        let tasks = vec![task("t", "demo")];
        let mut runs = history("t", 4, &[1]);
        runs.push(run("live", "t", 5, RunStatus::Running, 10_000, None));
        let r = report(&input(&tasks, &runs));
        let item = r
            .aging
            .items
            .iter()
            .find(|i| i.run_id.as_deref() == Some("live"))
            .unwrap();
        assert_eq!(item.basis, PaceBasis::NotEnoughHistory);
        assert_eq!(item.pace, None);
        assert!(
            r.attention.is_empty(),
            "no pace, no aging: {:?}",
            r.attention
        );
        assert_eq!(r.aging.percentiles[0].lines, None);
    }

    #[test]
    fn past_p85_but_not_p95_is_a_note_beside_the_run() {
        let tasks = vec![task("t", "demo")];
        // Cycle times 1..=20 minutes: p85 is 17m (index round(.85*19)=16),
        // p95 is 19m (index 18).
        let lens: Vec<i64> = (1..=20).collect();
        let mut runs = history("t", 20, &lens);
        runs.push(run("live", "t", 21, RunStatus::Running, 18, None));
        let (problems, note) = said_of_live(&report(&input(&tasks, &runs)));
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(note.as_deref(), Some("running for 18m, past the p85 of this task's finished runs (17m)"));
    }

    // -- exceptions -----------------------------------------------------------

    #[test]
    fn a_blocked_run_carries_its_agents_reason_and_can_be_answered() {
        let tasks = vec![task("t", "demo")];
        let mut blocked = run("r", "t", 1, RunStatus::Blocked, 30, None);
        blocked.blocked_since = Some(ago(20));
        let runs = vec![blocked];
        let mut inp = input(&tasks, &runs);
        inp.block_reasons
            .insert("r".into(), "which database should I migrate?".into());
        let r = report(&inp);
        assert_eq!(r.attention.len(), 1);
        let e = &r.attention[0];
        assert_eq!(e.kind, ExceptionKind::Blocked);
        assert_eq!(e.severity, Severity::High);
        assert_eq!(e.reason, "which database should I migrate?");
        assert_eq!(e.since, ago(20), "aged from the block, not the run");
        assert_eq!(e.actions, vec![Action::Answer, Action::Cancel]);
        assert!(!e.suspicion);
    }

    #[test]
    fn a_screen_read_suspicion_is_labelled_a_suspicion() {
        let tasks = vec![task("t", "demo")];
        let mut r1 = run("r", "t", 1, RunStatus::Running, 30, None);
        r1.block_suspected_since = Some(ago(5));
        let runs = vec![r1];
        let r = report(&input(&tasks, &runs));
        let e = &r.attention[0];
        assert_eq!(e.kind, ExceptionKind::SuspectedStuck);
        assert!(e.suspicion);
        assert_eq!(e.severity, Severity::Medium);
    }

    #[test]
    fn silence_past_the_p95_is_a_suspicion_and_a_run_appears_once() {
        let tasks = vec![task("t", "demo")];
        let mut runs = history("t", 5, &[10]);
        runs.push(run("live", "t", 6, RunStatus::Running, 60, None));
        let mut inp = input(&tasks, &runs);
        inp.last_progress.insert("live".into(), ago(50));
        let r = report(&inp);
        let for_run: Vec<_> = r
            .attention
            .iter()
            .filter(|e| e.run_id.as_deref() == Some("live"))
            .collect();
        assert_eq!(for_run.len(), 1, "one row per run: {:?}", r.attention);
        assert_eq!(
            for_run[0].kind,
            ExceptionKind::Aging,
            "high aging outranks a medium suspicion"
        );
        assert_eq!(for_run[0].also, vec![ExceptionKind::SuspectedStuck]);
    }

    #[test]
    fn a_retrying_task_is_a_count_and_an_exhausted_one_is_an_exception() {
        let mut retrying = scheduled(task("retrying", "demo"), ago(-5));
        retrying.pending_retry = Some(PendingRetry {
            attempts: 1,
            resume_at: ago(-600),
        });
        let exhausted = scheduled(task("exhausted", "demo"), ago(-600));
        let tasks = vec![retrying, exhausted];
        let mut failed = run("x1", "exhausted", 3, RunStatus::Failed, 30, Some(25));
        failed.error = Some("exit 1".into());
        let runs = vec![
            run("r1", "retrying", 1, RunStatus::Failed, 30, Some(25)),
            failed,
        ];
        let r = report(&input(&tasks, &runs));
        let kinds: Vec<_> = r
            .attention
            .iter()
            .map(|e| (e.kind, e.task_id.clone().unwrap()))
            .collect();
        assert_eq!(
            kinds,
            vec![(ExceptionKind::FailedExhausted, "exhausted".to_string())]
        );
        assert_eq!(
            r.attention[0].actions,
            vec![Action::RunAgain, Action::PauseSchedule]
        );
        assert!(r.attention[0].reason.contains("exit 1"));
        assert_eq!(r.flow[0].retrying, 1);
    }

    #[test]
    fn a_failed_run_still_waiting_on_its_question_can_be_answered() {
        let tasks = vec![task("asked", "demo")];
        let mut failed = run("x1", "asked", 1, RunStatus::Failed, 300, Some(10));
        failed.error = Some("the agent's session is gone and it never reported back".into());
        let runs = vec![failed];
        let mut inp = input(&tasks, &runs);
        inp.questions.insert("x1".into(), "merge as-is or suppress?".into());
        let r = report(&inp);
        assert_eq!(r.attention[0].kind, ExceptionKind::FailedExhausted);
        assert_eq!(r.attention[0].actions, vec![Action::Answer, Action::RunAgain]);
        assert!(r.attention[0].reason.starts_with("waiting for your answer: merge as-is or suppress?"), "{}", r.attention[0].reason);
        assert!(r.attention[0].reason.contains("session is gone"));
    }

    #[test]
    fn a_question_is_pending_until_an_answer_or_the_agents_next_report() {
        let entry = |source: &str, kind: &str, message: &str| TaskEntry::new(source, kind, message);
        let asked = vec![entry("agent", "running", "on it"), entry("agent", "blocked", "which db?"), entry("daemon", "failed", "gone")];
        assert_eq!(pending_question(&asked), Some("which db?"));
        let noted = vec![entry("agent", "blocked", "which db?"), entry("agent", "note", "still here")];
        assert_eq!(pending_question(&noted), Some("which db?"), "a note does not take the question back");
        let answered = vec![entry("agent", "blocked", "which db?"), entry("owner", "answer", "answered")];
        assert_eq!(pending_question(&answered), None);
        let moved_on = vec![entry("agent", "blocked", "which db?"), entry("agent", "running", "found it")];
        assert_eq!(pending_question(&moved_on), None);
        assert_eq!(pending_question(&[entry("daemon", "blocked", "a hook said so")]), None, "only the agent asks");
    }

    #[test]
    fn a_failure_followed_by_a_success_or_a_bench_attempt_is_not_in_the_dead_set() {
        let mut bench = task("bench", "demo");
        bench.bench_origin = Some(
            factory_assurance::bench::BenchOrigin {
                bench_run_id: "b".into(),
                case_id: "c".into(),
                agent: "pi".into(),
                attempt: 1,
                ..Default::default()
            }
            .into(),
        );
        let tasks = vec![task("recovered", "demo"), bench];
        let runs = vec![
            run("a", "recovered", 1, RunStatus::Failed, 30, Some(25)),
            run("b", "recovered", 2, RunStatus::Done, 20, Some(10)),
            run("c", "bench", 1, RunStatus::Failed, 30, Some(25)),
        ];
        assert!(report(&input(&tasks, &runs)).attention.is_empty());
    }

    /// A task the owner closed -- done, or cancelled -- has been dealt with,
    /// even though closing it leaves its last run failed. The same task
    /// still blocked on that failure is what the dead set is for.
    #[test]
    fn a_closed_task_with_an_exhausted_failure_is_not_in_the_dead_set_and_a_blocked_one_is() {
        let report_for = |status: TaskStatus| {
            let mut t = task("t", "demo");
            t.status = status;
            t.failure = Some(factory_process::task::TaskFailure {
                kind: Some(FailKind::AgentFailed),
                run_id: Some("x1".into()),
                attempt: Some(2),
                at: ago(25),
            });
            let mut failed = run("x1", "t", 2, RunStatus::Failed, 30, Some(25));
            failed.error = Some("exit 1".into());
            report(&input(&[t], &[failed]))
        };
        let blocked = report_for(TaskStatus::Blocked);
        assert_eq!(
            kinds_of(&blocked),
            vec![(ExceptionKind::FailedExhausted, "t".to_string())]
        );
        for closed in [TaskStatus::Done, TaskStatus::Cancelled] {
            let r = report_for(closed);
            assert!(r.attention.is_empty(), "{closed:?}: {:?}", r.attention);
        }
    }

    /// Nothing fires a closed task (`Task::fires`), and closing one leaves
    /// its schedule and `next_run_at` as they were -- so a slot of a closed
    /// task passing, or slots it skipped before it was closed, are nothing
    /// for a person to act on. Still late while it is open.
    #[test]
    fn a_closed_scheduled_task_is_never_late_or_missed() {
        let report_for = |status: TaskStatus| {
            let mut t = scheduled(task("t", "demo"), ago(30));
            t.status = status;
            let tasks = vec![t];
            let mut inp = input(&tasks, &[]);
            inp.gaps.skipped = vec![gap("t", 50, 2, 120, 60, Some("daemon_down"))];
            report(&inp)
        };
        let open = report_for(TaskStatus::Pending);
        assert_eq!(
            kinds_of(&open),
            vec![
                (ExceptionKind::ScheduleMissed, "t".to_string()),
                (ExceptionKind::ScheduleLate, "t".to_string())
            ]
        );
        for closed in [TaskStatus::Done, TaskStatus::Cancelled] {
            let r = report_for(closed);
            assert!(r.attention.is_empty(), "{closed:?}: {:?}", r.attention);
        }
    }

    fn kinds_of(r: &OperationsReport) -> Vec<(ExceptionKind, String)> {
        r.attention
            .iter()
            .map(|e| (e.kind, e.task_id.clone().unwrap_or_default()))
            .collect()
    }

    #[test]
    fn a_slot_passed_and_undispatched_is_late_and_a_paused_one_is_not() {
        let mut paused = scheduled(task("paused", "demo"), ago(60));
        paused.schedule_paused = true;
        let tasks = vec![
            scheduled(task("late", "demo"), ago(30)),
            paused,
            scheduled(task("soon", "demo"), ago(-30)),
        ];
        let r = report(&input(&tasks, &[]));
        let late: Vec<_> = r
            .attention
            .iter()
            .map(|e| (e.kind, e.task_id.clone().unwrap()))
            .collect();
        assert_eq!(
            late,
            vec![(ExceptionKind::ScheduleLate, "late".to_string())]
        );
        assert_eq!(
            r.attention[0].actions,
            vec![Action::RunNow, Action::SkipNext, Action::PauseSchedule]
        );
        let state = |id: &str| r.schedules.iter().find(|s| s.task_id == id).unwrap().state;
        assert_eq!(state("late"), ScheduleState::Late);
        assert_eq!(state("paused"), ScheduleState::Paused);
        assert_eq!(state("soon"), ScheduleState::Due);
        let row = r.schedules.iter().find(|s| s.task_id == "late").unwrap();
        assert_eq!(
            row.timezone.as_deref(),
            Some("Europe/Berlin"),
            "the timezone is shown"
        );
        // The queue holds the late one, aged from its slot, unpaced.
        assert_eq!(r.flow[0].wip.queued, 1);
        let queued = r
            .aging
            .items
            .iter()
            .find(|i| i.stage == Stage::Queued)
            .unwrap();
        assert_eq!(queued.age_s, 1800.0);
        assert_eq!(queued.basis, PaceBasis::NotPaced);
    }

    /// `#179`: a late slot held on capacity says so, rather than claiming
    /// nothing was dispatched right beside the Queued item that says
    /// otherwise.
    #[test]
    fn a_late_slot_held_on_capacity_says_so_not_that_nothing_was_dispatched() {
        let mut t = scheduled(task("held", "demo"), ago(30));
        t.slot_wait = Some(factory_process::task::SlotWait {
            agent: "codex".into(),
            scope: "demo".into(),
            trigger: factory_process::run::Trigger::Schedule,
            queued_at: ago(30),
            scheduled_for: Some(ago(30)),
            since: ago(30),
            stuck: None,
            budget: None,
            continue_from: None,
        });
        let r = report(&input(&[t], &[]));
        let e = r
            .attention
            .iter()
            .find(|e| e.kind == ExceptionKind::ScheduleLate)
            .unwrap();
        assert!(
            e.reason.ends_with("waiting for a capacity slot"),
            "{}",
            e.reason
        );
    }

    /// `#179`: a task waiting for a `max_sessions` slot counts in the queue
    /// too, aged from when the wait began rather than from a schedule slot
    /// -- the only anchor a manual or retried wait even has.
    #[test]
    fn upstream_waits_are_not_in_the_due_or_capacity_queue() {
        let mut t = scheduled(task("waiting", "demo"), ago(30));
        t.after = Some(vec!["parent".into()]);
        t.slot_wait = Some(factory_process::task::SlotWait {
            agent: "codex".into(),
            scope: "demo".into(),
            trigger: factory_process::run::Trigger::Dependency,
            queued_at: ago(40),
            scheduled_for: None,
            since: ago(20),
            stuck: None,
            budget: None,
            continue_from: None,
        });
        assert!(!t.fires());
        let r = report(&input(&[t], &[]));
        assert!(r
            .flow
            .iter()
            .all(|flow| flow.queue_depth == 0 && flow.wip.queued == 0));
        assert!(r.aging.items.iter().all(|item| item.stage != Stage::Queued));
    }

    #[test]
    fn a_task_waiting_for_a_capacity_slot_counts_in_the_queue_aged_from_the_wait() {
        let mut t = task("waiting", "demo");
        t.slot_wait = Some(factory_process::task::SlotWait {
            agent: "codex".into(),
            scope: "demo".into(),
            trigger: factory_process::run::Trigger::Manual,
            queued_at: ago(40),
            scheduled_for: None,
            since: ago(20),
            stuck: None,
            budget: None,
            continue_from: None,
        });
        let r = report(&input(&[t], &[]));
        assert_eq!(r.flow[0].wip.queued, 1);
        assert_eq!(r.flow[0].queue_depth, 1);
        let queued = r
            .aging
            .items
            .iter()
            .find(|i| i.stage == Stage::Queued)
            .unwrap();
        assert_eq!(
            queued.age_s,
            20.0 * 60.0,
            "aged from slot_wait.since, not queued_at"
        );
    }

    /// A scheduled task's own next slot can pass while it is still waiting
    /// for capacity -- it must count once, as a capacity wait, not twice.
    #[test]
    fn a_scheduled_tasks_own_late_slot_does_not_double_count_a_capacity_wait() {
        let mut t = scheduled(task("both", "demo"), ago(30));
        t.slot_wait = Some(factory_process::task::SlotWait {
            agent: "codex".into(),
            scope: "demo".into(),
            trigger: factory_process::run::Trigger::Schedule,
            queued_at: ago(30),
            scheduled_for: Some(ago(30)),
            since: ago(30),
            stuck: None,
            budget: None,
            continue_from: None,
        });
        let r = report(&input(&[t], &[]));
        assert_eq!(r.flow[0].wip.queued, 1, "counted once");
        assert_eq!(
            r.aging
                .items
                .iter()
                .filter(|i| i.stage == Stage::Queued)
                .count(),
            1
        );
    }

    #[test]
    fn an_overdue_retry_is_named_a_retry_not_a_slot() {
        let mut t = scheduled(task("t", "demo"), ago(10));
        t.pending_retry = Some(PendingRetry {
            attempts: 1,
            resume_at: ago(-600),
        });
        let tasks = vec![t];
        let r = report(&input(&tasks, &[]));
        let e = r
            .attention
            .iter()
            .find(|e| e.kind == ExceptionKind::ScheduleLate)
            .unwrap();
        assert!(e.reason.starts_with("the retry due at"), "{}", e.reason);
        assert_eq!(e.slot, Some(ago(10)));
    }

    /// `count` slots of `task`, missed between `first` and `last` minutes ago
    /// and recorded `at` minutes ago.
    fn gap(task: &str, at: i64, count: u32, first: i64, last: i64, reason: Option<&str>) -> SkippedSlots {
        SkippedSlots { task_id: task.into(), at: ago(at), count, first: ago(first), last: ago(last), reason: reason.map(Into::into) }
    }

    /// A run for the slot `slot` minutes ago that started `late` minutes after it.
    fn for_slot(id: &str, task: &str, attempt: u32, status: RunStatus, slot: i64, late: i64) -> Run {
        let ended = (!matches!(status, RunStatus::Running | RunStatus::Blocked)).then_some(slot - late);
        let mut run = run(id, task, attempt, status, slot - late, ended);
        run.scheduled_for = Some(ago(slot));
        run
    }

    #[test]
    fn missed_slots_with_one_reason_say_it_plainly() {
        let tasks = vec![scheduled(task("t", "demo"), ago(-60))];
        let said = |reason: &str| {
            let mut inp = input(&tasks, &[]);
            inp.gaps.skipped = vec![gap("t", 50, 2, 120, 60, Some(reason))];
            report(&inp).attention[0].reason.clone()
        };
        assert!(said("daemon_down").ends_with("never fired: the daemon was not running"), "{}", said("daemon_down"));
        assert!(said("daemon_behind").contains("never fired: the daemon was running and behind"), "{}", said("daemon_behind"));
        assert!(said("not_running").ends_with("which is not recorded"), "{}", said("not_running"));
    }

    #[test]
    fn missed_slots_stay_until_a_later_slot_was_kept_and_not_for_a_day() {
        // Every 15 minutes, five slots missed between two days and 47 hours ago.
        let day = 24 * 60;
        let tasks = vec![scheduled(task("t", "demo"), ago(-5))];
        let missed = |runs: &[Run]| {
            let mut inp = input(&tasks, runs);
            inp.gaps.skipped = vec![gap("t", 2 * day - 80, 5, 2 * day - 15, 2 * day - 75, Some("daemon_behind"))];
            let r = report(&inp);
            let row = &r.schedules[0];
            assert_eq!(row.missed, Some(MissedSlots { count: 5, first: ago(2 * day - 15), last: ago(2 * day - 75) }), "on record either way");
            assert_eq!(r.health.current.missed_slots, 5);
            assert_eq!(row.skipped > 0, row.state == ScheduleState::Missed);
            let entry = r.attention.iter().find(|e| e.kind == ExceptionKind::ScheduleMissed);
            (row.skipped, entry.map(|e| e.actions.contains(&Action::MarkSeen)))
        };
        let there = (5, Some(true));
        assert_eq!(missed(&[]), there, "two days later, and nothing has run");
        let catch_up = for_slot("a", "t", 1, RunStatus::Done, 2 * day, 80);
        assert_eq!(missed(&[catch_up.clone()]), there, "the run that caught up");
        let next = |status, late| vec![catch_up.clone(), for_slot("b", "t", 2, status, 60, late)];
        assert_eq!(missed(&next(RunStatus::Failed, 0)), there, "the next one failed");
        assert_eq!(missed(&next(RunStatus::Done, 30)), there, "the next one started late");
        assert_eq!(missed(&next(RunStatus::Running, 0)), there, "the next one is not over");
        assert_eq!(missed(&next(RunStatus::Done, 1)), (0, None), "and now it ended well");
    }

    #[test]
    fn seen_slots_come_back_only_for_a_new_gap() {
        let tasks = vec![scheduled(task("t", "demo"), ago(-60))];
        let mut inp = input(&tasks, &[]);
        inp.gaps.skipped = vec![gap("t", 300, 4, 360, 310, None)];
        inp.gaps.seen.insert("t".into(), ago(300));
        let r = report(&inp);
        assert!(r.attention.is_empty(), "{:?}", r.attention);
        assert_eq!((r.schedules[0].state, r.schedules[0].skipped), (ScheduleState::Due, 0));
        assert_eq!(r.schedules[0].missed.map(|m| m.count), Some(4), "still on record");
        inp.gaps.skipped.push(gap("t", 50, 1, 60, 60, None));
        let r = report(&inp);
        assert!(r.attention[0].reason.starts_with("1 slot "), "{}", r.attention[0].reason);
        assert_eq!((r.attention[0].since, r.schedules[0].skipped_at), (ago(50), Some(ago(50))), "either place marks the same gaps as seen");
        assert_eq!(r.attention[0].slot, Some(ago(60)));
    }

    #[test]
    fn health_counts_missed_slots_where_they_were_missed() {
        let day = 24 * 60;
        let tasks = vec![scheduled(task("t", "demo"), ago(-60)), scheduled(task("u", "other"), ago(-60))];
        let mut inp = input(&tasks, &[]);
        inp.detail = true;
        inp.gaps.skipped = vec![
            gap("t", 30, 2, 90, 45, None),
            gap("t", 3 * day, 3, 3 * day + 90, 3 * day + 10, None),
            gap("u", 9 * day, 7, 9 * day + 5, 9 * day + 5, None),
            gap("gone", 30, 100, 90, 45, None),
        ];
        let counts = |r: &OperationsReport| (r.health.current.missed_slots, r.health.previous.missed_slots);
        let r = report(&inp);
        assert_eq!(counts(&r), (5, 7));
        let days: Vec<u32> = r.health.current.days.iter().map(|d| d.missed_slots).collect();
        assert_eq!(days, [0, 0, 0, 3, 0, 0, 2]);
        inp.scope = Some(ScopeFilter::exactly("other"));
        assert_eq!(counts(&report(&inp)), (0, 7));
    }

    #[test]
    fn a_sandboxed_agent_that_needs_something_is_in_the_inbox_before_its_slot() {
        use factory_environment::openshell::{Expiring, Readiness, ReadinessState};
        let since = ago(5);
        let readiness = |state| Readiness {
            state,
            thing: Some("the credential for factory-claude from the file ~/t (it is empty)".into()),
            command: Some("claude setup-token".into()),
            since,
            checked_at: now(),
            image: None,
            image_build_failure: None,
            notes: vec![],
            expiring: vec![],
        };
        let sandboxed = |state, scheduled: Vec<(String, String)>| SandboxAttention {
            scope: "herdr".into(),
            agent: "curator".into(),
            readiness: readiness(state),
            scheduled,
        };
        let weekly = vec![("t1".to_string(), "Weekly audit".to_string())];
        let inp = OperationsInput {
            now: now(),
            sandboxes: vec![sandboxed(ReadinessState::Needs, weekly.clone())],
            ..Default::default()
        };
        let r = report(&inp);
        assert_eq!(r.attention.len(), 1);
        let e = &r.attention[0];
        assert_eq!(
            (e.kind, e.severity),
            (ExceptionKind::SandboxNotReady, Severity::High)
        );
        assert_eq!(e.task_id.as_deref(), Some("t1"));
        assert!(
            e.reason.contains("needs the credential for factory-claude")
                && e.reason.contains("`claude setup-token`"),
            "{}",
            e.reason
        );
        assert!(
            e.reason.contains("\"Weekly audit\" cannot run"),
            "{}",
            e.reason
        );
        assert_eq!(e.age_s, 300.0, "since it was known, not since the slot");

        for quiet in [
            sandboxed(ReadinessState::Needs, vec![]),
            sandboxed(ReadinessState::Preparing, weekly.clone()),
            sandboxed(ReadinessState::Ready, weekly.clone()),
        ] {
            let r = report(&OperationsInput {
                now: now(),
                sandboxes: vec![quiet],
                ..Default::default()
            });
            assert!(
                r.attention.is_empty(),
                "nothing scheduled, or nothing missing: {:?}",
                r.attention
            );
        }
        let mut expiring = sandboxed(ReadinessState::Ready, weekly);
        expiring.readiness.expiring = vec![Expiring {
            provider: "factory-claude".into(),
            expires: chrono::NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
            days_left: 12,
            source: "the file ~/t".into(),
        }];
        let r = report(&OperationsInput {
            now: now(),
            sandboxes: vec![expiring],
            scope: Some(ScopeFilter::exactly("herdr")),
            ..Default::default()
        });
        assert_eq!(r.attention[0].kind, ExceptionKind::CredentialExpiring);
        assert!(
            r.attention[0]
                .reason
                .contains("expires on 2027-01-01 (12 days)")
                && r.attention[0].reason.contains("the file ~/t"),
            "{}",
            r.attention[0].reason
        );
        assert!(report(&OperationsInput {
            now: now(),
            sandboxes: vec![sandboxed(
                ReadinessState::Needs,
                vec![("t".into(), "x".into())]
            )],
            scope: Some(ScopeFilter::exactly("other")),
            ..Default::default()
        })
        .attention
        .is_empty());
    }

    #[test]
    fn a_failed_image_rebuild_is_attention_even_when_ready_and_unscheduled() {
        use factory_environment::openshell::{Readiness, ReadinessState};
        let sandbox = SandboxAttention {
            scope: "demo".into(), agent: "curator".into(), scheduled: vec![],
            readiness: Readiness {
                state: ReadinessState::Ready, thing: None, command: None,
                since: ago(60), checked_at: now(), image: Some("/old/rootfs.tar.gz".into()),
                image_build_failure: Some(factory_kernel::ImageBuildFailure {
                    expected_key: "new-key".into(), reason: "missing C compiler; see /build.log".into(),
                    since: ago(5), command: Some("build-image.sh rootfs".into()),
                }), notes: vec![], expiring: vec![],
            },
        };
        let mut input = OperationsInput { now: now(), sandboxes: vec![sandbox], ..Default::default() };
        let result = report(&input);
        assert_eq!(result.attention.len(), 1);
        let item = &result.attention[0];
        assert_eq!((item.kind, item.severity), (ExceptionKind::SandboxImageStale, Severity::Medium));
        assert_eq!(item.age_s, 300.0, "age starts at the failed build, not readiness");
        assert!(item.reason.contains("new-key") && item.reason.contains("/old/rootfs.tar.gz"));
        assert!(item.reason.contains("/build.log") && item.reason.contains("build-image.sh rootfs"));
        assert!(!item.suspicion && !item.observation && item.actions.is_empty());
        input.scope = Some(ScopeFilter::exactly("elsewhere"));
        assert!(report(&input).attention.is_empty());
        input.scope = None;
        input.sandboxes[0].readiness.image_build_failure = None;
        assert!(report(&input).attention.is_empty(), "recovery removes the warning");
    }

    #[test]
    fn a_slot_within_the_grace_is_not_late_yet() {
        let tasks = vec![scheduled(task("t", "demo"), now() - Duration::seconds(30))];
        let r = report(&input(&tasks, &[]));
        assert!(r.attention.is_empty());
        assert_eq!(r.schedules[0].state, ScheduleState::Due);
    }

    #[test]
    fn skipped_slots_become_one_missed_exception_per_task() {
        let tasks = vec![scheduled(task("t", "demo"), ago(-60))];
        let mut inp = input(&tasks, &[]);
        inp.gaps.skipped = vec![
            gap("t", 100, 2, 300, 240, Some("daemon_down")),
            gap("t", 50, 1, 120, 120, Some("still_active")),
            gap("gone", 50, 1, 120, 120, None),
        ];
        let r = report(&inp);
        assert_eq!(r.attention.len(), 1);
        let e = &r.attention[0];
        assert_eq!(e.kind, ExceptionKind::ScheduleMissed);
        assert_eq!(e.slot, Some(ago(300)), "the first of them, which stays the same as more are added");
        assert!(e.reason.starts_with("3 slots"), "{}", e.reason);
        // Both reasons, each with its own count -- one does not speak for all.
        assert!(
            e.reason.contains("1 as the previous run was still going"),
            "{}",
            e.reason
        );
        assert!(
            e.reason.contains("2 as the daemon was not running"),
            "{}",
            e.reason
        );
        assert_eq!(r.schedules[0].state, ScheduleState::Missed);
        assert_eq!(r.schedules[0].skipped, 3);
    }

    #[test]
    fn only_a_permanent_agents_lost_session_is_an_exception() {
        let agent = |name: &str, lifetime, state| {
            let mut a = AgentSession::new("demo", name, "pi", "herdr", lifetime, Role::default());
            a.state = state;
            a.last_seen_at = ago(15);
            a
        };
        let agents = vec![
            agent("keeper", Lifetime::Permanent, AgentState::Gone),
            agent("quiet", Lifetime::Permanent, AgentState::Ready),
            agent("temp", Lifetime::Temporary, AgentState::Gone),
            agent("stopped", Lifetime::Permanent, AgentState::Stopped),
        ];
        let inp = OperationsInput {
            now: now(),
            agents: &agents,
            ..Default::default()
        };
        let r = report(&inp);
        assert_eq!(r.attention.len(), 1);
        assert_eq!(r.attention[0].kind, ExceptionKind::LivenessLost);
        assert_eq!(r.attention[0].agent.as_deref(), Some("keeper"));
        assert_eq!(r.attention[0].severity, Severity::High);
    }

    #[test]
    fn an_unhealthy_harness_is_one_high_exception_naming_its_repair() {
        use factory_agents::harness::{HarnessRow, HarnessState, HeldTask};
        let row = |binary: &str, state, held: Vec<HeldTask>| HarnessRow {
            harness: "codex".into(),
            binary: binary.into(),
            state,
            checked_at: Some(ago(1)),
            unhealthy_since: (state == HarnessState::Unhealthy).then(|| ago(2)),
            version: None,
            reason: (state == HarnessState::Unhealthy)
                .then(|| "`/opt/homebrew/bin/codex --version` did not answer in 10s".into()),
            repair: (state == HarnessState::Unhealthy)
                .then(|| "scripts/repair-harness codex".into()),
            held,
            auto_repair: None,
        };
        let held = |id: &str, scope: &str| HeldTask {
            task_id: id.into(),
            scope: scope.into(),
            title: id.into(),
        };
        let harnesses = vec![
            row(
                "/opt/homebrew/bin/codex",
                HarnessState::Unhealthy,
                vec![held("a", "web"), held("b", "web"), held("c", "api")],
            ),
            row("/usr/local/bin/claude", HarnessState::Healthy, vec![]),
        ];
        let inp = OperationsInput {
            now: now(),
            harnesses: harnesses.clone(),
            ..Default::default()
        };
        let r = report(&inp);
        assert_eq!(
            r.attention.len(),
            1,
            "one per binary, not one per held task"
        );
        let e = &r.attention[0];
        assert_eq!(e.kind, ExceptionKind::HarnessUnhealthy);
        assert_eq!(e.severity, Severity::High);
        assert_eq!(e.title.as_deref(), Some("/opt/homebrew/bin/codex"));
        assert!(e.reason.contains("did not answer in 10s"), "{}", e.reason);
        assert!(
            e.reason.contains("Repair: `scripts/repair-harness codex`"),
            "{}",
            e.reason
        );
        assert!(e.reason.contains("3 tasks are held"), "{}", e.reason);
        assert_eq!(e.age_s, 120.0);

        let only = ScopeFilter::exactly;
        let r = report(&OperationsInput {
            now: now(),
            harnesses: harnesses.clone(),
            scope: Some(only("api")),
            ..Default::default()
        });
        assert_eq!(r.attention.len(), 1, "a task it holds is in this scope");
        let r = report(&OperationsInput {
            now: now(),
            harnesses,
            scope: Some(only("docs")),
            ..Default::default()
        });
        assert!(r.attention.is_empty(), "nothing it holds is in this scope");
    }

    #[test]
    fn a_triggered_signpost_is_a_low_observation() {
        let inp = OperationsInput {
            now: now(),
            signposts: vec![TriggeredSignpost {
                scenario: "demand-doubles".into(),
                metric: MetricId::new("throughput_week").unwrap(),
                reason: "above 40".into(),
            }],
            ..Default::default()
        };
        let r = report(&inp);
        assert_eq!(r.attention[0].kind, ExceptionKind::TriggeredSignpost);
        assert!(r.attention[0].observation);
        assert_eq!(r.attention[0].severity, Severity::Low);
    }

    #[test]
    fn the_queue_is_sorted_by_severity_then_age() {
        let mk = |kind, severity, age_s: f64, id: &str| Exception {
            kind,
            severity,
            scope: None,
            task_id: Some(id.into()),
            title: None,
            run_id: None,
            agent: None,
            slot: None,
            since: now(),
            age_s,
            reason: String::new(),
            actions: Vec::new(),
            suspicion: false,
            observation: false,
            also: Vec::new(),
            options: Vec::new(),
            multi: false, min: None, max: None, asked: None, answered_at: None,
        };
        let mut q = vec![
            mk(
                ExceptionKind::TriggeredSignpost,
                Severity::Low,
                9_999.0,
                "a",
            ),
            mk(ExceptionKind::ScheduleLate, Severity::Medium, 10.0, "b"),
            mk(ExceptionKind::Blocked, Severity::High, 5.0, "c"),
            mk(ExceptionKind::FailedExhausted, Severity::High, 50.0, "d"),
            mk(ExceptionKind::ScheduleMissed, Severity::Medium, 100.0, "e"),
        ];
        sort_attention(&mut q);
        let order: Vec<_> = q.iter().map(|e| e.task_id.clone().unwrap()).collect();
        assert_eq!(order, vec!["d", "c", "e", "b", "a"]);
    }

    #[test]
    fn a_parent_scope_covers_work_that_lives_only_in_its_children() {
        let tasks = vec![task("child-work", "child"), task("elsewhere", "other")];
        let mut a = run("a", "child-work", 1, RunStatus::Blocked, 10, None);
        a.blocked_since = Some(ago(5));
        let mut b = run("b", "elsewhere", 1, RunStatus::Blocked, 10, None);
        b.blocked_since = Some(ago(5));
        let runs = vec![a, b];
        let parent = ScopeFilter {
            name: "parent".into(),
            subtree: ["parent".to_string(), "child".to_string()]
                .into_iter()
                .collect(),
        };
        let r = report(&OperationsInput {
            scope: Some(parent),
            ..input(&tasks, &runs)
        });
        assert_eq!(r.scope.as_deref(), Some("parent"));
        assert_eq!(r.attention.len(), 1);
        assert_eq!(r.attention[0].scope.as_deref(), Some("child"));
        assert_eq!(
            r.flow.iter().map(|f| f.scope.as_str()).collect::<Vec<_>>(),
            vec!["child"]
        );
        assert_eq!(r.aging.items.len(), 1);
    }

    #[test]
    fn a_scope_filter_keeps_only_that_scopes_work() {
        let tasks = vec![task("here", "demo"), task("there", "other")];
        let mut a = with_session(run("a", "here", 1, RunStatus::Blocked, 10, None));
        a.blocked_since = Some(ago(5));
        let mut b = with_session(run("b", "there", 1, RunStatus::Blocked, 10, None));
        b.blocked_since = Some(ago(5));
        let orphan = with_session(run("c", "deleted", 1, RunStatus::Running, 10, None));
        let runs = vec![a, b, orphan];
        let mut inp = input(&tasks, &runs);
        inp.scope = Some(ScopeFilter::exactly("demo"));
        let r = report(&inp);
        assert_eq!(r.attention.len(), 1);
        assert_eq!(r.attention[0].scope.as_deref(), Some("demo"));
        assert_eq!(r.flow.len(), 1);
        assert_eq!(r.flow[0].scope, "demo");
        // Unfiltered, the run whose task is gone still counts, unscoped.
        let r = report(&input(&tasks, &runs));
        assert_eq!(r.flow.iter().map(|f| f.sessions_in_use).sum::<u32>(), 3);
    }

    // -- flow ------------------------------------------------------------------

    #[test]
    fn flow_counts_wip_by_state_sessions_and_capacity() {
        let tasks = vec![task("a", "demo"), task("b", "demo"), task("c", "demo")];
        let runs = vec![
            // Still dispatching -- no session yet, but it already counts.
            run("1", "a", 1, RunStatus::Dispatching, 1, None),
            with_session(run("2", "b", 1, RunStatus::Running, 1, None)),
            with_session(run("3", "c", 1, RunStatus::Blocked, 1, None)),
        ];
        let mut inp = input(&tasks, &runs);
        inp.capacity.insert("demo".into(), 4);
        let r = report(&inp);
        let f = &r.flow[0];
        assert_eq!(
            f.wip,
            Wip {
                queued: 0,
                dispatching: 1,
                running: 1,
                blocked: 1
            }
        );
        assert_eq!(f.sessions_in_use, 3);
        assert_eq!(f.sessions_max, Some(4));
    }

    /// The counterpart `#179` asks for: a run this daemon is holding open on
    /// someone's answer, with no session of its own (the `#184` shape), is
    /// open work -- it shows up in `wip.blocked` -- but is not spending
    /// anything a `max_sessions` limit would count against, so it must not
    /// inflate `sessions_in_use` either.
    #[test]
    fn a_session_less_blocked_run_is_open_but_does_not_use_a_session() {
        let tasks = vec![task("a", "demo")];
        let runs = vec![run("1", "a", 1, RunStatus::Blocked, 1, None)];
        let r = report(&input(&tasks, &runs));
        let f = &r.flow[0];
        assert_eq!(f.wip.blocked, 1, "still open work");
        assert_eq!(
            f.sessions_in_use, 0,
            "but no session to count against a limit"
        );
    }

    /// Triage's own "no limit -> sessions_max absent" pairing: when the
    /// config declares a cap, `sessions_max` states it instead of leaving it
    /// unknown -- `flow_counts_wip_by_state_sessions_and_capacity` already
    /// covers that half; this locks the other.
    #[test]
    fn no_declared_capacity_leaves_sessions_max_absent() {
        let tasks = vec![task("a", "demo")];
        let runs = vec![run("1", "a", 1, RunStatus::Running, 1, None)];
        let r = report(&input(&tasks, &runs));
        assert_eq!(r.flow[0].sessions_max, None);
    }

    #[test]
    fn flow_waits_are_percentiles_of_recorded_waits_only() {
        let tasks = vec![task("t", "demo")];
        let mut runs = Vec::new();
        for (i, wait) in [60, 120, 180, 240, 300].into_iter().enumerate() {
            let mut r = run(
                &format!("r{i}"),
                "t",
                i as u32 + 1,
                RunStatus::Done,
                100,
                Some(50),
            );
            r.queued_at = Some(r.started_at - Duration::seconds(wait));
            runs.push(r);
        }
        runs.push(run("live", "t", 9, RunStatus::Running, 1, None));
        let r = report(&input(&tasks, &runs));
        let f = &r.flow[0];
        // The live run waited 0s; with it the six waits are 0,60..300.
        assert_eq!(f.wait_p50.value, Some(180.0));
        assert_eq!(f.wait_p95.value, Some(300.0));
        assert_eq!(f.wait_p95.samples, 6);
    }

    // -- health ------------------------------------------------------------------

    #[test]
    fn health_reads_the_window_and_the_one_before_it() {
        let tasks = vec![task("t", "demo")];
        let day = 24 * 60;
        let runs = vec![
            // This week: a failure, then a recovery an hour later, then a
            // cancel by a person and a first-pass success.
            {
                let mut r = run("f", "t", 1, RunStatus::Failed, 3 * day + 10, Some(3 * day));
                r.fail_kind = Some(FailKind::RunTimeout);
                r
            },
            run(
                "ok",
                "t",
                2,
                RunStatus::Done,
                3 * day - 30,
                Some(3 * day - 60),
            ),
            {
                let mut r = run("x", "u", 1, RunStatus::Cancelled, 100, Some(90));
                r.fail_kind = Some(FailKind::CancelledByPerson);
                r
            },
            run("fp", "v", 1, RunStatus::Done, 50, Some(40)),
            // Last week: one done.
            run(
                "prev",
                "w",
                1,
                RunStatus::Done,
                10 * day,
                Some(10 * day - 5),
            ),
        ];
        let r = report(&input(&tasks, &runs));
        let h = &r.health.current;
        assert_eq!(r.health.window, HealthWindow::Week);
        assert_eq!(h.finished, 4);
        assert_eq!(h.fail_rate.value, Some(0.25));
        assert_eq!(h.scrap_rate.value, Some(0.5));
        assert_eq!(h.rework_rate.value, Some(0.25));
        assert_eq!(h.first_pass_yield.value, Some(0.25));
        assert_eq!(h.recover_p50.value, Some(3600.0));
        assert_eq!(h.fail_by_kind.get(&FailKind::RunTimeout), Some(&1));
        assert_eq!(h.fail_by_kind.get(&FailKind::CancelledByPerson), Some(&1));
        assert_eq!(h.unclassified, 0);
        assert_eq!(
            h.interventions, 2,
            "the manual run after the failure, and the person's cancel"
        );
        assert_eq!(h.interventions_per_100.value, Some(50.0));
        assert!((h.throughput_day.value.unwrap() - 4.0 / 7.0).abs() < 1e-9);
        assert_eq!(r.health.previous.finished, 1);
        assert_eq!(r.health.previous.cycle_p50.value, Some(300.0));
    }

    #[test]
    fn health_days_step_the_window_and_the_finished_runs_feed_the_scatter() {
        let tasks = vec![task("t", "demo")];
        let day = 24 * 60;
        let mut waiting = run("w", "t", 3, RunStatus::Running, 30, None);
        // Queued two days ago, started half an hour ago: it stood waiting at
        // the end of every step in between.
        waiting.queued_at = Some(ago(2 * day + 30));
        let runs = vec![
            run(
                "a",
                "t",
                1,
                RunStatus::Done,
                6 * day + 90,
                Some(6 * day + 30),
            ),
            {
                let mut r = run(
                    "b",
                    "t",
                    2,
                    RunStatus::Failed,
                    3 * day + 20,
                    Some(3 * day + 10),
                );
                r.fail_kind = Some(FailKind::AgentFailed);
                r
            },
            waiting,
            run("prev", "t", 0, RunStatus::Done, 9 * day, Some(9 * day - 5)),
        ];
        let r = report(&OperationsInput {
            detail: true,
            ..input(&tasks, &runs)
        });
        let h = &r.health.current;
        assert_eq!(h.days.len(), 7);
        assert_eq!(h.days.last().unwrap().to, now());
        assert_eq!(
            h.days.iter().map(|d| d.finished).sum::<u32>(),
            h.finished,
            "the steps add up to the window"
        );
        assert_eq!(h.days[0].done, 1);
        assert_eq!(h.days[0].first_pass, 1);
        assert_eq!(h.days[3].failed, 1);
        assert_eq!(h.days[3].scrapped, 1);
        assert_eq!(
            h.days[5].waiting, 1,
            "queued two days ago and not started by that step's end"
        );
        assert_eq!(
            h.days[6].waiting, 0,
            "the step ending now counts the queue, and nothing is queued"
        );
        assert_eq!(h.days[6].in_progress, 1, "started before now and not ended");
        assert_eq!(h.finished_runs.len(), 2);
        assert_eq!(h.finished_runs[0].run_id, "b", "newest first");
        assert_eq!(
            h.finished_runs[0].cycle_s, None,
            "a failure has no cycle time"
        );
        assert_eq!(h.finished_runs[1].cycle_s, Some(3600.0));
        // The ghost window has its steps but hands no dots over.
        assert_eq!(r.health.previous.days.len(), 7);
        assert_eq!(
            r.health.previous.days.iter().map(|d| d.done).sum::<u32>(),
            1
        );
        assert!(r.health.previous.finished_runs.is_empty());
        // Without the charts asked for, none of it is computed or sent.
        let plain = report(&input(&tasks, &runs));
        assert!(
            plain.health.current.days.is_empty() && plain.health.current.finished_runs.is_empty()
        );
        assert!(plain.health.previous.days.is_empty());
        assert_eq!(
            plain.health.current.finished, h.finished,
            "the figures do not depend on it"
        );
    }

    #[test]
    fn the_cfd_step_ending_now_counts_the_queue_and_old_open_runs() {
        let mut due = scheduled(task("due", "demo"), ago(30));
        due.status = TaskStatus::Pending;
        let tasks = vec![due, task("long", "demo")];
        // Started long before either window, still going.
        let runs = vec![run(
            "old",
            "long",
            1,
            RunStatus::Running,
            90 * 24 * 60,
            None,
        )];
        let r = report(&OperationsInput {
            detail: true,
            ..input(&tasks, &runs)
        });
        let days = &r.health.current.days;
        assert_eq!(
            days.last().unwrap().waiting,
            1,
            "the due, undispatched task"
        );
        assert!(
            days.iter().all(|d| d.in_progress == 1),
            "a run older than the history is in progress all along"
        );
    }

    #[test]
    fn a_manual_run_after_a_failure_is_an_intervention_and_a_first_run_is_not() {
        let window = Window::trailing(now(), 7);
        let failed = run("a", "t", 1, RunStatus::Failed, 60, Some(50));
        let again = run("b", "t", 2, RunStatus::Done, 40, Some(30));
        let fresh = run("c", "u", 1, RunStatus::Done, 40, Some(30));
        let mut retry = run("d", "v", 2, RunStatus::Done, 40, Some(30));
        retry.trigger = Trigger::Retry;
        let prior = run("e", "v", 1, RunStatus::Failed, 60, Some(50));
        let runs = vec![failed, again, fresh, retry, prior];
        let none = BTreeSet::new();
        assert_eq!(
            interventions(&runs, &window, &[], &none),
            1,
            "the automatic retry is not a person"
        );
        assert_eq!(
            interventions(&runs, &window, &[ago(5), ago(20_000)], &none),
            2,
            "answers count inside the window only"
        );
        // The same run again, asked for by an agent: not a person's doing.
        let asked: BTreeSet<_> = [("t".to_string(), ago(40))].into_iter().collect();
        assert_eq!(
            interventions(&runs, &window, &[], &asked),
            0,
            "an agent's run again is not an intervention"
        );
    }

    #[test]
    fn old_runs_without_the_new_facts_read_as_no_data_never_zero() {
        let tasks = vec![task("t", "demo")];
        let day = 24 * 60;
        // Everything is from before the facts were recorded.
        let mut failed = old(run(
            "a",
            "t",
            1,
            RunStatus::Failed,
            2 * day,
            Some(2 * day - 5),
        ));
        failed.error = Some("the agent never acknowledged the task within 300s".into());
        let runs = vec![
            failed,
            old(run("b", "t", 2, RunStatus::Done, day, Some(day - 5))),
        ];
        let r = report(&input(&tasks, &runs));
        assert_eq!(r.recorded_since, None);
        let h = &r.health.current;
        assert_eq!(h.queue_wait_p50.value, None);
        assert_eq!(
            h.queue_wait_p50.reason.as_deref(),
            Some("not recorded by any run yet")
        );
        assert_eq!(h.unclassified, 1, "an old failure is unclassified");
        assert!(h.fail_by_kind.is_empty(), "never guessed from its prose");
        assert_eq!(
            h.fail_rate.value,
            Some(0.5),
            "the facts every run has are still counted"
        );
    }

    #[test]
    fn a_window_reaching_back_before_the_record_says_from_when() {
        let tasks = vec![task("t", "demo")];
        let day = 24 * 60;
        // Recorded from two days ago; the week window starts before that.
        let runs = vec![
            old(run(
                "a",
                "t",
                1,
                RunStatus::Done,
                5 * day,
                Some(5 * day - 5),
            )),
            run("b", "t", 2, RunStatus::Done, 2 * day, Some(2 * day - 5)),
        ];
        let r = report(&input(&tasks, &runs));
        assert_eq!(r.recorded_since, Some(ago(2 * day)));
        let h = &r.health.current;
        assert_eq!(
            h.queue_wait_p50.value,
            Some(0.0),
            "the one run that records it waited 0s"
        );
        assert!(
            h.queue_wait_p50
                .reason
                .as_deref()
                .unwrap()
                .contains("only runs from 2026-09-23"),
            "{:?}",
            h.queue_wait_p50.reason
        );
        let prev = &r.health.previous;
        assert_eq!(prev.queue_wait_p50.value, None);
        assert_eq!(
            prev.queue_wait_p50.reason.as_deref(),
            Some("no data before 2026-09-23")
        );
    }

    #[test]
    fn the_schedule_row_shows_how_late_the_last_firing_started() {
        let tasks = vec![scheduled(task("t", "demo"), ago(-60))];
        let mut r1 = run("a", "t", 1, RunStatus::Done, 100, Some(90));
        r1.scheduled_for = Some(ago(103));
        r1.trigger = Trigger::Schedule;
        let mut r2 = run("b", "t", 2, RunStatus::Done, 50, Some(40));
        r2.scheduled_for = Some(ago(50));
        r2.trigger = Trigger::Schedule;
        let runs = vec![r1, r2];
        let r = report(&input(&tasks, &runs));
        assert_eq!(
            r.schedules[0].last_late_s,
            Some(0.0),
            "the newest firing, not the worst"
        );
    }

    // -- registry metrics --------------------------------------------------------

    #[test]
    fn the_registry_metrics_come_from_the_same_functions_as_the_page() {
        let window = Window::trailing(now(), 28);
        let mut runs = history("t", 5, &[10, 20, 30, 40, 50]);
        runs.push({
            let mut r = run("f", "u", 1, RunStatus::Failed, 500, Some(490));
            r.queued_at = Some(r.started_at - Duration::seconds(90));
            r
        });
        runs.push(run("ok", "u", 2, RunStatus::Done, 400, Some(430 - 60)));
        let fig = |id| registry_metric(id, &runs, &window).unwrap();
        // Done runs took 10, 20, 30, 40 and 50 minutes, and "ok" 30:
        // nearest rank over six is index round(2.5) = 3 and round(4.25) = 4.
        assert_eq!(fig("cycle_time_p50").value, Some(30.0 * 60.0));
        assert_eq!(fig("cycle_time_p85").value, Some(40.0 * 60.0));
        assert_eq!(fig("queue_wait_p95").value, Some(90.0));
        assert_eq!(fig("fail_rate").value, Some(1.0 / 7.0));
        // The history's re-runs followed successes; only "ok" re-ran a failure.
        assert_eq!(fig("rework_rate").value, Some(1.0 / 7.0));
        assert_eq!(fig("time_to_recover_p50").value, Some(120.0 * 60.0));
        assert!(
            registry_metric("scrap_rate", &runs, &window).is_none(),
            "not one of ours"
        );
    }

    #[test]
    fn a_registry_metric_is_as_of_the_newest_run_behind_it() {
        let window = Window::trailing(now(), 28);
        let mut runs = history("t", 5, &[10, 20, 30, 40, 50]);
        runs.push(run("f", "u", 1, RunStatus::Failed, 500, Some(490)));
        runs.push(run("ok", "u", 2, RunStatus::Done, 400, Some(370)));
        // Started later than anything else, still going: a queue wait, not
        // a finished run.
        runs.push(run("live", "v", 1, RunStatus::Running, 300, None));
        let as_of = |id| registry_metric_as_of(id, &runs, &window);
        for id in [
            "cycle_time_p50",
            "cycle_time_p85",
            "fail_rate",
            "rework_rate",
            "time_to_recover_p50",
        ] {
            assert_eq!(
                as_of(id),
                Some(ago(370)),
                "{id}: the newest run it counts ended then"
            );
        }
        assert_eq!(
            as_of("queue_wait_p95"),
            Some(ago(300)),
            "a wait is known once the run starts"
        );
        assert_eq!(as_of("scrap_rate"), None, "not one of ours");
        assert_eq!(
            registry_metric_as_of("fail_rate", &[], &window),
            None,
            "nothing behind it"
        );
    }

    #[test]
    fn a_registry_metric_with_nothing_to_read_is_none_with_a_reason() {
        let window = Window::trailing(now(), 28);
        let fig = registry_metric("cycle_time_p50", &[], &window).unwrap();
        assert_eq!(fig.value, None);
        assert_eq!(fig.reason.as_deref(), Some(METRIC_EMPTY_NO_DONE));
        let fig = registry_metric(
            "time_to_recover_p50",
            &[run("a", "t", 1, RunStatus::Failed, 9, Some(8))],
            &window,
        )
        .unwrap();
        assert_eq!(
            fig.value, None,
            "a streak with no success yet is not a recovery"
        );
    }

    #[test]
    fn the_report_round_trips_through_json_with_snake_case_kinds() {
        let tasks = vec![task("t", "demo")];
        let mut b = run("r", "t", 1, RunStatus::Blocked, 30, None);
        b.blocked_since = Some(ago(20));
        let mut f = run("f", "u", 1, RunStatus::Failed, 30, Some(20));
        f.fail_kind = Some(FailKind::AckTimeout);
        let runs = vec![b, f];
        let r = report(&input(&tasks, &runs));
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["attention"][0]["kind"], "blocked");
        assert_eq!(json["health"]["window"], "7d");
        assert_eq!(json["health"]["current"]["fail_by_kind"]["ack_timeout"], 1);
        let back: OperationsReport = serde_json::from_value(json).unwrap();
        assert_eq!(back, r);
    }
}
