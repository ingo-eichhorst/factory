//! No task without an estimate (#476): what a task takes one from when nobody
//! gave it.
//!
//! The order is always the same. What somebody said comes first. Then finished
//! work: a scheduled task's own runs, otherwise the reference class of #168,
//! which is the computation triage uses and not a second one. Then #168's
//! complexity table. Whoever asks from outside is refused instead of filled in,
//! with the value this module would have proposed; what Factory creates itself
//! is never refused.

use crate::control_plan;
use crate::intake::{
    self, reference_estimate, ReferenceEstimate, REFERENCE_MIN_SAMPLES, TRIAGE_LABEL,
};
use crate::run::{Run, RunStatus};
use crate::store::TaskStore;
use crate::task::{
    Estimate, EstimateFrom, EstimateOrigin, Task, TaskFilter, TaskStatus, TimeEstimateRange,
};
use chrono::{DateTime, Utc};
use factory_kernel::Result;
use serde::{Deserialize, Serialize};

/// The table's row for a task nobody assessed: a small extension, 45 min to 2 h.
pub const ORDINARY: u8 = 3;
/// And for one that reads and decides, such as a review: 15 to 45 min.
pub const SMALL: u8 = 1;
/// How many of a task's own runs its estimate looks back over.
pub const OWN_RUNS: u32 = 50;

/// What happens to a new task nobody gave an estimate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimateRule {
    /// A person or an agent asks for it: refused, with a proposal.
    Required { by_agent: bool },
    /// Factory makes it itself: filled in, from the table's row for this
    /// complexity when there is too little finished work. Never refused.
    Filled { complexity: u8 },
}

/// An estimate with its source.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub estimate: Estimate,
    pub origin: EstimateOrigin,
}

/// Which work an estimate is looked up for.
#[derive(Debug, Clone, Copy)]
pub struct Subject<'a> {
    pub scope: &'a str,
    pub category: Option<&'a str>,
    pub agent: &'a str,
    /// The task itself, when it exists and has a schedule: its own finished
    /// runs say more than any other task's.
    pub own_runs_of: Option<&'a str>,
}

impl<'a> Subject<'a> {
    pub fn of(task: &'a Task) -> Self {
        Self {
            scope: &task.scope,
            category: task.category.as_deref(),
            agent: &task.agent,
            own_runs_of: task.schedule.is_some().then_some(task.id.as_str()),
        }
    }
}

/// What a form, the CLI and a refusal show before a task exists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EstimateProposal {
    pub scope: String,
    pub category: String,
    pub agent: String,
    /// Absent with too little finished work: whoever asks has to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<Estimate>,
    /// How much finished work there is, and how much a proposal needs.
    pub samples: u32,
    pub needed: u32,
    /// "usually 50 min to 3 h, from 12 tasks", or why there is no proposal.
    pub reason: String,
}

/// A time as a person says it: `45 s`, `50 min`, `1 h 20 min`.
pub fn words(seconds: u64) -> String {
    if seconds < 60 {
        return format!("{seconds} s");
    }
    let minutes = (seconds + 30) / 60;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

/// The same as an option's value: `45s`, `50m`, `80m`.
pub fn option_value(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m", (seconds + 30) / 60)
    }
}

/// `90`, `45s`, `40m`, `2h`, `1h30m`: a bare number is seconds, as it always
/// was for `--estimate`.
pub fn parse_duration(text: &str) -> std::result::Result<u64, String> {
    let clean: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let wrong = || format!("{text:?} is not a duration; write 45s, 40m, 2h or 1h30m");
    if clean.is_empty() {
        return Err(wrong());
    }
    let (mut total, mut digits, mut unit) = (0u64, String::new(), String::new());
    let mut add = |digits: &mut String, unit: &mut String| -> std::result::Result<(), String> {
        let n: u64 = digits.parse().map_err(|_| wrong())?;
        let each = match unit.to_lowercase().as_str() {
            "" | "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            _ => return Err(wrong()),
        };
        total = n.checked_mul(each).and_then(|n| total.checked_add(n)).ok_or_else(wrong)?;
        digits.clear();
        unit.clear();
        Ok(())
    };
    for c in clean.chars() {
        if c.is_ascii_digit() {
            if !unit.is_empty() {
                add(&mut digits, &mut unit)?;
            }
            digits.push(c);
        } else {
            unit.push(c);
        }
    }
    add(&mut digits, &mut unit)?;
    Ok(total)
}

pub(crate) fn span(time: &TimeEstimateRange) -> String {
    if words(time.low) == words(time.high) {
        format!("usually {}", words(time.expected))
    } else {
        format!("usually {} to {}", words(time.low), words(time.high))
    }
}

fn count(n: u32, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// #168's reference class for a scope, category and agent, read from the
/// store: a cheap pass over the task list, then each survivor's runs.
/// `intake::reference_estimate` picks the sample and does the arithmetic.
pub async fn reference_class(
    store: &dyn TaskStore,
    canonical: &(dyn Fn(&str) -> String + Sync),
    scope: &str,
    category: &str,
    agent: Option<&str>,
    at: DateTime<Utc>,
) -> Result<ReferenceEstimate> {
    let (tasks, runs) = finished_like(store, canonical, scope, category, at).await?;
    Ok(reference_estimate(scope, category, agent, at, &tasks, &runs, canonical))
}

/// The finished tasks a reference class is picked from, and their runs.
async fn finished_like(
    store: &dyn TaskStore,
    canonical: &(dyn Fn(&str) -> String + Sync),
    scope: &str,
    category: &str,
    at: DateTime<Utc>,
) -> Result<(Vec<Task>, Vec<Run>)> {
    let target = canonical(scope);
    let from = at - chrono::Duration::days(intake::REFERENCE_WINDOW_DAYS);
    let (mut tasks, mut runs) = (Vec::new(), Vec::new());
    for task in store.list(&TaskFilter::default()).await? {
        // The end of a run is mirrored onto its task, so a task nobody
        // touched since has no run that ended in the window.
        // And what a permanent agent did in its own conversation (#476) says
        // nothing about a task somebody is going to be given.
        let out = task.status != TaskStatus::Done
            || task.direct.is_some()
            || task.updated_at < from
            || task.labels.contains_key(TRIAGE_LABEL)
            || control_plan::effective_category(task.category.as_deref()) != category
            || canonical(&task.scope) != target;
        if out {
            continue;
        }
        let Ok(own) = store.runs(&task.id, u32::MAX).await else {
            continue;
        };
        runs.extend(own);
        tasks.push(task);
    }
    Ok((tasks, runs))
}

/// A scheduled task's estimate from its own finished runs: the median, between
/// the fast and the slow ones. Below [`REFERENCE_MIN_SAMPLES`] runs the range
/// is drawn wider, because one or two runs say little about the spread.
pub fn from_own_runs(runs: &[Run]) -> Option<Found> {
    let mut lengths: Vec<u64> = runs
        .iter()
        .filter(|r| r.status == RunStatus::Done)
        .filter_map(|r| r.ended_at.map(|end| (end - r.started_at).num_seconds()))
        .filter(|s| *s > 0)
        .map(|s| s as u64)
        .collect();
    if lengths.is_empty() {
        return None;
    }
    lengths.sort_unstable();
    let n = lengths.len();
    let at = |p| lengths[factory_kernel::nearest_rank(n, p)];
    let (mut low, expected, mut high) = (at(0.10), at(0.50), at(0.90));
    if (n as u32) < REFERENCE_MIN_SAMPLES {
        let about = TimeEstimateRange::about(expected);
        low = low.min(about.low);
        high = high.max(about.high);
    }
    let time = TimeEstimateRange { low, expected, high };
    Some(Found {
        origin: EstimateOrigin {
            from: EstimateFrom::History,
            samples: n as u32,
            reason: Some(format!("{}, from {} of its own", span(&time), count(n as u32, "run"))),
            by_agent: false,
            filled: false,
        },
        estimate: Estimate { time, cost: None },
    })
}

/// A reference class as an estimate, when there is enough of it.
pub fn from_reference(reference: &ReferenceEstimate) -> Option<Found> {
    let range = intake::Estimate::from_reference(reference.time?, reference.cost);
    let time = TimeEstimateRange {
        low: range.min_seconds,
        expected: range.midpoint(),
        high: range.max_seconds,
    };
    Some(Found {
        origin: EstimateOrigin {
            from: EstimateFrom::History,
            samples: reference.time_samples,
            reason: Some(format!("{}, from {}", span(&time), count(reference.time_samples, "task"))),
            by_agent: false,
            filled: false,
        },
        estimate: Estimate { time, cost: range.cost },
    })
}

/// The complexity table's range. A level it has no range for, 9 and 10, takes
/// the widest it has: this path may not fail.
pub fn from_table(complexity: u8) -> Found {
    let range = intake::Estimate::from_complexity(complexity.clamp(1, 8))
        .expect("the table has a range for 1 to 8");
    let time = TimeEstimateRange {
        low: range.min_seconds,
        expected: range.midpoint(),
        high: range.max_seconds,
    };
    Found {
        origin: EstimateOrigin {
            from: EstimateFrom::Table,
            samples: 0,
            reason: Some(format!(
                "{} to {} for work of this size, from the table: too little finished work like it",
                words(time.low),
                words(time.high)
            )),
            by_agent: false,
            filled: false,
        },
        estimate: Estimate { time, cost: None },
    }
}

/// Look the work up: its own runs if it has a schedule, then the reference
/// class. The second value says how much of the latter there was.
pub async fn from_history(
    store: &dyn TaskStore,
    canonical: &(dyn Fn(&str) -> String + Sync),
    subject: Subject<'_>,
    at: DateTime<Utc>,
) -> Result<(Option<Found>, u32)> {
    if let Some(task_id) = subject.own_runs_of {
        if let Some(found) = from_own_runs(&store.runs(task_id, OWN_RUNS).await?) {
            let samples = found.origin.samples;
            return Ok((Some(found), samples));
        }
    }
    // Only this agent's own tasks. Intake widens a thin class to the whole
    // scope, where somebody looks at the basis it names; here the value is
    // taken as it is, and a script's seconds say nothing about a model.
    let category = control_plan::effective_category(subject.category);
    let (mut tasks, runs) = finished_like(store, canonical, subject.scope, category, at).await?;
    tasks.retain(|task| task.agent == subject.agent);
    let reference = reference_estimate(subject.scope, category, Some(subject.agent), at, &tasks, &runs, canonical);
    Ok((from_reference(&reference), reference.time_samples))
}

/// The estimate of something Factory makes itself. Never fails: a store that
/// cannot be read right now is no reason to drop the task.
pub async fn fill(
    store: &dyn TaskStore,
    canonical: &(dyn Fn(&str) -> String + Sync),
    subject: Subject<'_>,
    complexity: u8,
    at: DateTime<Utc>,
) -> Found {
    match from_history(store, canonical, subject, at).await {
        Ok((Some(found), _)) => found,
        Ok((None, _)) => from_table(complexity),
        Err(e) => {
            tracing::warn!(scope = subject.scope, "no history to estimate from: {e}");
            from_table(complexity)
        }
    }
}

/// What to propose for a task before it exists, or before it is changed.
pub async fn propose(
    store: &dyn TaskStore,
    canonical: &(dyn Fn(&str) -> String + Sync),
    subject: Subject<'_>,
    at: DateTime<Utc>,
) -> Result<EstimateProposal> {
    let history = from_history(store, canonical, subject, at).await?;
    Ok(proposal(canonical, subject, history))
}

/// [`from_history`]'s answer as a proposal.
pub fn proposal(
    canonical: &(dyn Fn(&str) -> String + Sync),
    subject: Subject<'_>,
    (found, samples): (Option<Found>, u32),
) -> EstimateProposal {
    let reason = match &found {
        Some(found) => found.origin.reason.clone().unwrap_or_default(),
        None => format!(
            "{} like this in the last {} days, and a proposal needs {REFERENCE_MIN_SAMPLES}",
            match samples {
                0 => "no finished task".to_string(),
                n => format!("only {}", count(n, "finished task")),
            },
            intake::REFERENCE_WINDOW_DAYS
        ),
    };
    EstimateProposal {
        scope: canonical(subject.scope),
        category: control_plan::effective_category(subject.category).to_string(),
        agent: subject.agent.to_string(),
        estimate: found.map(|f| f.estimate),
        samples,
        needed: REFERENCE_MIN_SAMPLES,
        reason,
    }
}

impl EstimateProposal {
    /// Why a task without an estimate is refused, and what would be accepted.
    pub fn refusal(&self) -> String {
        let asks = "a task needs an estimate of how long it will take: pass --estimate (estimate_seconds over HTTP)";
        match &self.estimate {
            Some(estimate) => format!(
                "{asks}. Work like this is {}. Proposed: --estimate {}, or --estimate auto to take it as it is",
                self.reason,
                option_value(estimate.time.expected)
            ),
            None => {
                let table = from_table(ORDINARY).estimate.time;
                format!(
                    "{asks}. There is no proposal: {}. The table says {} to {} for a small extension: --estimate {} \
                     if that is what this is, otherwise your own value",
                    self.reason,
                    words(table.low),
                    words(table.high),
                    option_value(table.expected)
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_is_read_the_way_people_write_it() {
        for (text, seconds) in [
            ("900", 900),
            ("45s", 45),
            ("40m", 2400),
            ("40 min", 2400),
            ("2h", 7200),
            ("1h30m", 5400),
            ("1 h 20 min", 4800),
        ] {
            assert_eq!(parse_duration(text), Ok(seconds), "{text}");
        }
        for text in ["", "m", "soon", "4x", "-5m", "1.5h"] {
            assert!(parse_duration(text).is_err(), "{text}");
        }
    }

    #[test]
    fn one_number_means_a_range_around_it_and_never_zero() {
        let time = TimeEstimateRange::about(2400);
        assert_eq!((time.low, time.expected, time.high), (1200, 2400, 3600));
        for seconds in [1, 2, 3, TimeEstimateRange::MAX_SECONDS] {
            TimeEstimateRange::about(seconds).validate().unwrap();
        }
        for seconds in [TimeEstimateRange::MAX_SECONDS + 1, u64::MAX] {
            assert!(TimeEstimateRange::about(seconds).validate().unwrap_err().contains("at most a year"));
        }
    }

    #[test]
    fn the_table_answers_for_every_level_and_says_it_is_the_table() {
        for level in 0..=10 {
            let found = from_table(level);
            found.estimate.validate().unwrap();
            assert_eq!(found.origin.from, EstimateFrom::Table);
        }
    }

    #[test]
    fn a_missing_proposal_says_how_much_there_is_to_go_by() {
        let subject = Subject { scope: "demo", category: None, agent: "builder", own_runs_of: None };
        let none = |samples| proposal(&|scope: &str| scope.to_string(), subject, (None, samples));
        assert!(none(0).reason.starts_with("no finished task like this in the last"), "{}", none(0).reason);
        assert!(none(2).reason.starts_with("only 2 finished tasks like this"), "{}", none(2).reason);
        assert!(none(0).refusal().contains("There is no proposal: no finished task like this"), "{}", none(0).refusal());
    }

    #[test]
    fn a_refusal_names_the_option_and_a_value_with_and_without_history() {
        let mut proposal = EstimateProposal {
            scope: "demo".into(),
            category: "feature".into(),
            agent: "builder".into(),
            estimate: Some(Estimate::about(4800)),
            samples: 12,
            needed: 5,
            reason: "usually 50 min to 3 h, from 12 tasks".into(),
        };
        let said = proposal.refusal();
        assert!(said.contains("--estimate 80m") && said.contains("from 12 tasks"), "{said}");
        proposal.estimate = None;
        proposal.reason = "only 2 finished tasks like this".into();
        let said = proposal.refusal();
        assert!(said.contains("--estimate 82m") || said.contains("--estimate 83m"), "{said}");
    }
}
