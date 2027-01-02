//! Direct work (#476): what a standing agent does in its own conversation, as
//! an ordinary task with one run bound to that session.
//!
//! The run never owns the session. It has no `session`, so nothing that ends a
//! run can close, interrupt or restart the conversation through it; what it
//! has instead is the session's subject in the liveness record. What is pure
//! about it is here: when it waited, how long was really worked, when its
//! estimate was passed, and which work had no task at all.
//!
//! An estimate means working time. Waiting for a person and sitting idle do
//! not count, and move the expected end.

use crate::occupancy::{spans_from, StatusChange};
use chrono::{DateTime, Duration, Utc};
pub use factory_agents::roster::TrackWork;
use factory_agents::runtime::RuntimeStatus;
use serde::{Deserialize, Serialize};

/// The title of every direct task of an agent whose work is kept as times only.
pub const NEUTRAL_TITLE: &str = "Work";
/// What a run of such an agent ends with.
pub const NEUTRAL_RESULT: &str = "(not kept: only times are tracked for this agent)";
/// The longest title an agent may give, in characters: a name for the bar, not
/// a summary of the conversation.
pub const TITLE_MAX: usize = 80;
/// Working longer than this without an open task is work without a task, and
/// the moment the agent is reminded. Anything shorter is an answer.
pub const ANSWER_SECONDS: i64 = 120;
/// A task nobody worked on for this long is closed as "no result reported".
pub const CLOSE_AFTER_HOURS: i64 = 24;
/// Two stretches of work this close are one: the runtime is polled, and a turn
/// flickers between its tool calls.
const SAME_TURN_SECONDS: i64 = 15;
/// A session has to have been quiet this long before working again is at once
/// an answer: a turn flickers between its tool calls.
const QUIET_SECONDS: i64 = 20;
/// How many finished tasks the answer to `start` looks back on.
pub const LOOK_BACK: usize = 10;

/// One stretch of time, whole.
pub type Stretch = (DateTime<Utc>, DateTime<Utc>);

/// A stretch the agent waited for a person. Open while it still does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub from: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DateTime<Utc>>,
}

/// What a direct run carries instead of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectRun {
    /// The standing session it belongs to: `<scope>/<name>`, or
    /// `<scope>/<name>#<n>`. An identity to compare, never a handle to use.
    pub subject: String,
    /// What was allowed to be written down when it was opened. The stricter of
    /// this and the agent's setting now applies to everything said later.
    pub tracking: TrackWork,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<Wait>,
    /// When the agent last said something about it or was last seen working.
    pub active_at: DateTime<Utc>,
    /// Settled when it ends: the liveness record is pruned, the run is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worked_seconds: Option<u64>,
    /// When the estimate was used up, settled with `worked_seconds`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate_passed_at: Option<DateTime<Utc>>,
}

impl DirectRun {
    pub fn open(subject: &str, tracking: TrackWork, at: DateTime<Utc>) -> Self {
        Self {
            subject: subject.to_string(),
            tracking,
            waits: Vec::new(),
            active_at: at,
            worked_seconds: None,
            estimate_passed_at: None,
        }
    }

    pub fn waiting_since(&self) -> Option<DateTime<Utc>> {
        self.waits.last().filter(|w| w.to.is_none()).map(|w| w.from)
    }

    /// It waits for a person from `at`. Whether that is news.
    pub fn wait(&mut self, at: DateTime<Utc>) -> bool {
        self.active_at = self.active_at.max(at);
        if self.waiting_since().is_some() {
            return false;
        }
        self.waits.push(Wait { from: at, to: None });
        true
    }

    /// It goes on at `at`. Whether it had been waiting.
    pub fn go_on(&mut self, at: DateTime<Utc>) -> bool {
        self.active_at = self.active_at.max(at);
        match self.waits.last_mut().filter(|w| w.to.is_none()) {
            Some(open) => {
                open.to = Some(at.max(open.from));
                true
            }
            None => false,
        }
    }

    /// Whether nobody has worked on it for so long that its agent is taken to
    /// have stopped without closing it. A question may wait as long as it likes,
    /// unless the session it was asked in is gone (`gone_since`): then nobody can
    /// answer it, and nobody is left who could close it.
    pub fn stale(&self, now: DateTime<Utc>, gone_since: Option<DateTime<Utc>>) -> bool {
        let quiet_since = match (self.waiting_since(), gone_since) {
            (None, _) => self.active_at,
            (Some(_), Some(gone)) => self.active_at.max(gone),
            (Some(_), None) => return false,
        };
        now - quiet_since >= Duration::hours(CLOSE_AFTER_HOURS)
    }

    pub(crate) fn waited(&self, until: DateTime<Utc>) -> Vec<Stretch> {
        self.waits.iter().map(|w| (w.from, w.to.unwrap_or(until).min(until))).collect()
    }
}

/// The scope and the agent a standing session's id names: `<scope>/<name>`, or
/// `<scope>/<name>#<n>`. A name has neither a `/` nor a `#` in it.
pub fn whose(subject: &str) -> (&str, &str) {
    let agent = subject.rsplit_once('#').map_or(subject, |(agent, _)| agent);
    agent.rsplit_once('/').unwrap_or(("", agent))
}

/// What a task carries to say that it is direct work, and whether it waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectMark {
    /// The standing session that does it.
    pub subject: String,
    /// Since when it waits for a person. The task stays `running` meanwhile:
    /// nobody is sent a message about a question asked in a conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<DateTime<Utc>>,
}

impl DirectMark {
    pub fn working(subject: &str) -> Self {
        Self { subject: subject.to_string(), waiting_since: None }
    }
}

impl From<&DirectRun> for DirectMark {
    fn from(run: &DirectRun) -> Self {
        Self { subject: run.subject.clone(), waiting_since: run.waiting_since() }
    }
}

/// What a standing agent says about its own work, or its harness about a turn.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "say", rename_all = "snake_case")]
pub enum WorkCall {
    Start {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        estimate_seconds: Option<u64>,
    },
    Progress {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        estimate_seconds: Option<u64>,
    },
    Waiting {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Failed {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    Status,
    Turn { event: TurnEvent },
}

/// What a harness's own hooks say about a turn. Never what was said in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEvent {
    /// Somebody typed something: a turn begins.
    Prompt,
    /// A tool was used.
    Tool,
    /// The turn ended.
    Stop,
}

impl WorkCall {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Start { .. } => "start",
            Self::Progress { .. } => "progress",
            Self::Waiting { .. } => "waiting",
            Self::Done { .. } => "done",
            Self::Failed { .. } => "failed",
            Self::Status => "status",
            Self::Turn { .. } => "turn",
        }
    }

    /// The same call with only the words that may be kept.
    pub fn keeping(self, tracking: TrackWork) -> Self {
        match self {
            Self::Start { title, estimate_seconds } => Self::Start { title: kept(title, tracking), estimate_seconds },
            Self::Progress { text, estimate_seconds } => Self::Progress { text: kept(text, tracking), estimate_seconds },
            Self::Waiting { text } => Self::Waiting { text: kept(text, tracking) },
            Self::Done { text } => Self::Done { text: kept(text, tracking) },
            Self::Failed { text } => Self::Failed { text: kept(text, tracking) },
            other @ (Self::Status | Self::Turn { .. }) => other,
        }
    }
}

/// Only which call it is: this is what would reach a log or an error.
impl std::fmt::Debug for WorkCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "work {}", self.name())
    }
}

/// A call and who makes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAsk {
    #[serde(flatten)]
    pub call: WorkCall,
    /// The standing session the request's token belongs to. Never on the
    /// wire: the daemon works it out, so nobody can speak for another.
    #[serde(skip)]
    pub by: Option<String>,
}

impl From<WorkCall> for WorkAsk {
    fn from(call: WorkCall) -> Self {
        Self { call, by: None }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAnswer {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The task it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    /// For a hook to put in front of the agent: it has been working for a
    /// while and nobody can see on what.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind: Option<String>,
}

impl WorkAnswer {
    pub fn said(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }
}

/// What a direct run comes to so far, or at its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    pub worked_seconds: u64,
    pub waited_seconds: u64,
    /// When the work reached the estimate, if it did.
    pub passed_at: Option<DateTime<Utc>>,
    /// When it would be done if it is worked on from now and the estimate is
    /// right. `None` without an estimate, or once it is passed.
    pub expected_end: Option<DateTime<Utc>>,
}

/// Measure a direct run over `from..until`. `changes` is its session's
/// liveness, ascending. A session nothing was observed of -- the runtime does
/// not say, or nobody was watching -- counts as working whenever it did not
/// wait, which is the most that is known.
pub fn measure(
    run: &DirectRun,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    changes: &[StatusChange],
    estimate: Option<u64>,
) -> Measured {
    let waited = run.waited(until);
    let (work, observed) = working(changes, from, until);
    let work = if observed { work } else { vec![(from, until)] };
    let work = minus(&work, &waited);
    let worked = seconds(&work);
    let passed_at = estimate.and_then(|estimate| reached(&work, i64::try_from(estimate).unwrap_or(i64::MAX)));
    Measured {
        worked_seconds: worked.max(0) as u64,
        waited_seconds: seconds(&clip(&waited, from, until)).max(0) as u64,
        expected_end: match (estimate, passed_at) {
            (Some(estimate), None) => after(until, estimate.saturating_sub(worked.max(0) as u64)),
            _ => None,
        },
        passed_at,
    }
}

/// `seconds` after `at`, or `None` for a moment no clock has: an estimate from
/// before they had a limit must not take the chart down.
pub fn after(at: DateTime<Utc>, seconds: u64) -> Option<DateTime<Utc>> {
    at.checked_add_signed(Duration::try_seconds(i64::try_from(seconds).ok()?)?)
}

/// When a question asked at `asked` was answered, as far as the session's
/// liveness shows it: it works again after a quiet moment. The turn that asked
/// goes on for a little, and flickers; so after a moment too short to tell, it is
/// an answer once it has worked for longer than that turn needs to end. A session
/// that never paused and works on and on does not wait, whatever it said. A gap
/// in the record is no quiet moment: the daemon leaves one when it restarts.
/// `changes` is its liveness, ascending, with the state it was in when it asked.
pub fn answered(changes: &[StatusChange], asked: DateTime<Utc>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (mut quiet, mut back): (Option<DateTime<Utc>>, Option<DateTime<Utc>>) = (None, None);
    for span in spans_from(changes, now) {
        if span.to.is_some_and(|to| to <= asked) {
            continue;
        }
        let (from, to) = (span.from.max(asked), span.to.unwrap_or(now));
        match span.status {
            RuntimeStatus::Working => {
                if let Some(quiet) = quiet.take() {
                    if (from - quiet).num_seconds() >= QUIET_SECONDS {
                        return Some(from);
                    }
                    back.get_or_insert(from);
                }
                let since = back.unwrap_or(asked);
                if (to - since).num_seconds() >= ANSWER_SECONDS {
                    return Some(since);
                }
            }
            _ => {
                quiet.get_or_insert(from);
            }
        }
    }
    None
}

/// The stretches a session was seen working in `from..until`, and whether the
/// runtime said anything about it at all there.
pub fn working(changes: &[StatusChange], from: DateTime<Utc>, until: DateTime<Utc>) -> (Vec<Stretch>, bool) {
    let mut observed = false;
    let mut out: Vec<Stretch> = Vec::new();
    for span in spans_from(changes, until) {
        let (start, end) = (span.from.max(from), span.to.unwrap_or(until).min(until));
        if end <= start {
            continue;
        }
        observed |= span.status != RuntimeStatus::Unknown;
        if span.status != RuntimeStatus::Working {
            continue;
        }
        match out.last_mut().filter(|last| start - last.1 <= Duration::seconds(SAME_TURN_SECONDS)) {
            Some(last) => last.1 = end,
            None => out.push((start, end)),
        }
    }
    (out, observed)
}

/// Whether work that was last seen at `last` is still the same turn at `now`.
pub(crate) fn same_turn(last: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    now - last <= Duration::seconds(SAME_TURN_SECONDS)
}

/// Work without a task: what of `work` no run of the session covers, in
/// stretches long enough to be more than an answer.
pub fn untracked(work: &[Stretch], covered: &[Stretch]) -> Vec<Stretch> {
    minus(work, covered).into_iter().filter(|(from, to)| (*to - *from).num_seconds() >= ANSWER_SECONDS).collect()
}

/// `a` without `b`. Neither has to be sorted.
pub fn minus(a: &[Stretch], b: &[Stretch]) -> Vec<Stretch> {
    let mut cuts: Vec<Stretch> = b.iter().copied().filter(|(from, to)| to > from).collect();
    cuts.sort();
    let mut out = Vec::new();
    for &(mut from, to) in a {
        for &(cut_from, cut_to) in &cuts {
            if cut_to <= from || cut_from >= to {
                continue;
            }
            if cut_from > from {
                out.push((from, cut_from));
            }
            from = from.max(cut_to);
        }
        if to > from {
            out.push((from, to));
        }
    }
    out.sort();
    out
}

pub fn clip(stretches: &[Stretch], from: DateTime<Utc>, until: DateTime<Utc>) -> Vec<Stretch> {
    stretches.iter().map(|(a, b)| ((*a).max(from), (*b).min(until))).filter(|(a, b)| b > a).collect()
}

/// The seconds in stretches that do not overlap.
pub fn seconds(stretches: &[Stretch]) -> i64 {
    stretches.iter().map(|(from, to)| (*to - *from).num_seconds()).sum()
}

/// When the work first came to `target` seconds.
fn reached(work: &[Stretch], target: i64) -> Option<DateTime<Utc>> {
    let mut so_far = 0;
    for (from, to) in work {
        let here = (*to - *from).num_seconds();
        if so_far + here >= target {
            return Some(*from + Duration::seconds(target - so_far));
        }
        so_far += here;
    }
    None
}

/// How the last finished tasks compared with what was estimated, newest first
/// as `(worked, expected)`: said to the agent when it estimates the next one.
pub fn look_back(finished: &[(u64, u64)]) -> Option<String> {
    let mut ratios: Vec<f64> = finished
        .iter()
        .filter(|(worked, expected)| *worked > 0 && *expected > 0)
        .take(LOOK_BACK)
        .map(|(worked, expected)| *worked as f64 / *expected as f64)
        .collect();
    if ratios.is_empty() {
        return None;
    }
    ratios.sort_by(f64::total_cmp);
    let median = ratios[factory_kernel::nearest_rank(ratios.len(), 0.5)];
    let which = match ratios.len() {
        1 => "your last task".to_string(),
        n => format!("your last {n} tasks"),
    };
    Some(if (0.9..=1.1).contains(&median) {
        format!("{which} took about as long as you estimated")
    } else if median < 0.1 {
        format!("{which} took less than a tenth of the estimate")
    } else {
        format!("{which} took {median:.1} times the estimate")
    })
}

/// The title a direct task is stored with. An agent's own, on one line; the
/// neutral one where only times may be kept, whatever was sent.
pub fn title(said: Option<&str>, tracking: TrackWork) -> Result<String, String> {
    if tracking != TrackWork::Full {
        return Ok(NEUTRAL_TITLE.to_string());
    }
    let one_line = said.unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.is_empty() {
        return Err("say what you are working on: factory work start \"<short title of your own>\" --estimate 40m".into());
    }
    if one_line.chars().count() > TITLE_MAX {
        return Err(format!("a title is a few words of your own, at most {TITLE_MAX} characters; details belong in `factory work progress`"));
    }
    Ok(one_line)
}

/// What may be kept of a text the agent sent: all of it, or nothing.
pub fn kept(text: Option<String>, tracking: TrackWork) -> Option<String> {
    text.filter(|t| tracking == TrackWork::Full && !t.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap()
    }

    fn seen(states: &[(i64, RuntimeStatus)]) -> Vec<StatusChange> {
        states
            .iter()
            .map(|(minute, status)| StatusChange {
                subject: "demo/helper".into(),
                scope: "demo".into(),
                agent: "helper".into(),
                status: *status,
                at: at(*minute),
            })
            .collect()
    }

    use RuntimeStatus::{Gone, Idle, Unknown, Working};

    #[test]
    fn the_estimate_is_working_time_and_waiting_moves_the_expected_end() {
        let mut run = DirectRun::open("demo/helper", TrackWork::Full, at(0));
        let changes = seen(&[(0, Working), (10, Idle), (30, Working)]);
        assert!(run.wait(at(9)) && !run.wait(at(10)), "waiting twice is one wait");
        assert!(run.go_on(at(30)) && !run.go_on(at(31)));
        let so_far = measure(&run, at(0), at(40), &changes, Some(40 * 60));
        assert_eq!((so_far.worked_seconds, so_far.waited_seconds), (19 * 60, 21 * 60));
        assert_eq!((so_far.passed_at, so_far.expected_end), (None, Some(at(61))));
        // Ten minutes on the clock reach a ten-minute estimate only after the wait.
        let short = measure(&run, at(0), at(40), &changes, Some(600));
        assert_eq!((short.passed_at, short.expected_end), (Some(at(31)), None));
    }

    #[test]
    fn a_session_nobody_could_observe_counts_as_working_when_it_does_not_wait() {
        let mut run = DirectRun::open("demo/helper", TrackWork::Full, at(0));
        run.wait(at(10));
        run.go_on(at(20));
        for changes in [seen(&[]), seen(&[(0, Unknown)])] {
            assert_eq!(measure(&run, at(0), at(30), &changes, None).worked_seconds, 20 * 60);
        }
        // Idle the whole time is an observation, and no work.
        assert_eq!(measure(&run, at(0), at(30), &seen(&[(0, Idle)]), None).worked_seconds, 0);
    }

    #[test]
    fn work_that_no_task_covers_is_work_without_a_task_unless_it_is_only_an_answer() {
        let changes = seen(&[(0, Working), (1, Idle), (10, Working), (20, Idle), (30, Working), (50, Gone)]);
        let (work, observed) = working(&changes, at(0), at(60));
        assert!(observed);
        assert_eq!(work, [(at(0), at(1)), (at(10), at(20)), (at(30), at(50))]);
        // One task from minute 12 to 40: what is left is before and after it, and the one-minute answer is dropped.
        assert_eq!(untracked(&work, &[(at(12), at(40))]), [(at(10), at(12)), (at(40), at(50))]);
        assert_eq!(untracked(&work, &[(at(0), at(60))]), []);
    }

    #[test]
    fn a_flicker_between_two_tool_calls_is_one_turn() {
        let mut changes = seen(&[(0, Working), (1, Idle), (1, Working), (3, Idle)]);
        changes[2].at += Duration::seconds(10);
        assert_eq!(working(&changes, at(0), at(5)).0, [(at(0), at(3))]);
    }

    #[test]
    fn a_task_goes_stale_after_a_day_without_work_but_not_while_it_waits() {
        let mut run = DirectRun::open("demo/helper", TrackWork::Full, at(0));
        assert!(!run.stale(at(23 * 60), None));
        assert!(run.stale(at(24 * 60), None));
        run.wait(at(1));
        assert!(!run.stale(at(72 * 60), None), "the owner may answer after the weekend");
        // Unless there is no session left to answer in.
        assert!(!run.stale(at(72 * 60), Some(at(71 * 60))), "it may only be starting again");
        assert!(run.stale(at(72 * 60), Some(at(48 * 60))));
        run.go_on(at(72 * 60));
        assert!(!run.stale(at(72 * 60 + 1), None));
    }

    #[test]
    fn a_question_is_answered_when_the_session_works_again_and_not_while_its_turn_ends() {
        let second = |s: i64| at(0) + Duration::seconds(s);
        let seen_at = |states: &[(i64, RuntimeStatus)]| {
            let mut changes = seen(&states.iter().map(|(_, status)| (0, *status)).collect::<Vec<_>>());
            for (change, (s, _)) in changes.iter_mut().zip(states) {
                change.at = second(*s);
            }
            changes
        };
        // Asked at 0, in the middle of a turn that began a minute before.
        let asking = (-60, Working);
        let answered = |states: &[(i64, RuntimeStatus)], now: i64| answered(&seen_at(states), at(0), second(now));
        assert_eq!(answered(&[asking], 30), None, "the turn that asked is ending");
        assert_eq!(answered(&[asking, (5, Idle)], 3600), None, "nobody has answered");
        assert_eq!(answered(&[asking, (5, Idle), (3600, Working)], 3601), Some(second(3600)));
        // Answered after ten seconds: told from a flicker once it goes on.
        let quick = [asking, (5, Idle), (15, Working)];
        assert_eq!((answered(&quick, 30), answered(&quick, 134)), (None, None));
        assert_eq!(answered(&quick, 135), Some(second(15)));
        assert_eq!(answered(&[asking, (5, Idle), (8, Working), (12, Idle)], 3600), None, "that was the flicker");
        // No pause at all: it works, so it does not wait.
        assert_eq!(answered(&[asking], 120), Some(at(0)));
        // A restart of the daemon is no quiet moment of the session's.
        let restart = [asking, (5, Gone), (40, Working)];
        assert_eq!((answered(&restart, 60), answered(&restart, 120)), (None, Some(at(0))));
        // Nothing but idle was seen, because the turn was short.
        assert_eq!(answered(&[(-60, Idle), (300, Working)], 301), Some(second(300)));
    }

    #[test]
    fn an_estimate_beyond_any_clock_has_no_expected_end_and_breaks_nothing() {
        let run = DirectRun::open("demo/helper", TrackWork::Full, at(0));
        for estimate in [u64::MAX, i64::MAX as u64, i64::MAX as u64 / 1000] {
            let measured = measure(&run, at(0), at(10), &[], Some(estimate));
            assert_eq!((measured.worked_seconds, measured.passed_at, measured.expected_end), (600, None, None));
            assert!(crate::task::Estimate::about(estimate).validate().is_err());
        }
    }

    #[test]
    fn times_keep_no_word_whatever_was_sent() {
        let secret = "call the customer about the invoice";
        assert_eq!(title(Some(secret), TrackWork::Times).unwrap(), NEUTRAL_TITLE);
        assert_eq!(title(None, TrackWork::Times).unwrap(), NEUTRAL_TITLE);
        assert_eq!(kept(Some(secret.into()), TrackWork::Times), None);
        assert_eq!(kept(Some(secret.into()), TrackWork::Full).as_deref(), Some(secret));
        assert_eq!(title(Some("  two\n lines "), TrackWork::Full).unwrap(), "two lines");
        assert!(title(Some(" "), TrackWork::Full).is_err());
        assert!(title(Some(&"x".repeat(TITLE_MAX + 1)), TrackWork::Full).is_err());
    }

    #[test]
    fn a_call_keeps_only_its_kind_and_its_times_and_never_prints_a_word() {
        let secret = Some("call the customer".to_string());
        let calls = [
            WorkCall::Start { title: secret.clone(), estimate_seconds: Some(60) },
            WorkCall::Progress { text: secret.clone(), estimate_seconds: Some(90) },
            WorkCall::Waiting { text: secret.clone() },
            WorkCall::Done { text: secret.clone() },
            WorkCall::Failed { text: secret },
        ];
        for call in calls {
            assert!(!format!("{:?}", WorkAsk::from(call.clone())).contains("customer"));
            assert!(serde_json::to_string(&WorkAsk::from(call.clone())).unwrap().contains("customer"));
            for tracking in [TrackWork::Times, TrackWork::Off] {
                let kept = call.clone().keeping(tracking);
                assert!(!serde_json::to_string(&kept).unwrap().contains("customer"), "{kept:?}");
                assert_eq!(kept.name(), call.name());
            }
            assert_eq!(call.clone().keeping(TrackWork::Full), call);
        }
        let timed = WorkCall::Start { title: Some("x".into()), estimate_seconds: Some(60) }.keeping(TrackWork::Times);
        assert_eq!(timed, WorkCall::Start { title: None, estimate_seconds: Some(60) });
        // Who asks is never read off the wire.
        let forged: WorkAsk = serde_json::from_str(r#"{"say":"status","by":"demo/other"}"#).unwrap();
        assert_eq!(forged, WorkAsk::from(WorkCall::Status));
    }

    #[test]
    fn the_look_back_is_the_median_of_the_last_ten() {
        assert_eq!(look_back(&[]), None);
        assert_eq!(look_back(&[(0, 600)]), None, "nothing measured is no evidence");
        assert_eq!(look_back(&[(840, 600)]).unwrap(), "your last task took 1.4 times the estimate");
        assert_eq!(look_back(&[(20, 600)]).unwrap(), "your last task took less than a tenth of the estimate");
        assert_eq!(look_back(&[(600, 600), (620, 600), (590, 600)]).unwrap(), "your last 3 tasks took about as long as you estimated");
        let mut many = vec![(1200, 600); LOOK_BACK];
        many.extend([(60, 600); 30]);
        assert_eq!(look_back(&many).unwrap(), "your last 10 tasks took 2.0 times the estimate");
    }
}
