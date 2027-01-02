//! What a standing session did of its own, for the chart (#476): its direct
//! tasks as bars in its lane, and the work it had no task for.
//!
//! A direct task's bar is as authoritative as a run's. Work without a task is
//! the liveness record's word and nothing more: when the session was seen
//! working, never on what.

use crate::direct::{self, DirectRun, Stretch};
use crate::occupancy::{Doing, OccupancyBlock, OccupancySegment, OccupancyStretch, StatusChange};
use crate::occupancy_history::block_of;
use crate::run::Run;
use chrono::{DateTime, Utc};
use factory_agents::runtime::RuntimeStatus;

/// What one session did in a window, and how much of it had a task.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnWork {
    pub blocks: Vec<OccupancyBlock>,
    pub untracked: Vec<OccupancyStretch>,
    /// What it does now. `None` when it is there and does nothing.
    pub doing: Option<Doing>,
    /// Working time in the window: the tasks', and the work without one. What
    /// is shorter than `ANSWER_SECONDS` and has no task is an answer, and is in
    /// neither.
    pub working_seconds: i64,
    /// The part of it that belongs to a task.
    pub tracked_seconds: i64,
}

/// The session's own work in `from..until`, where `until` is not past `now`.
/// `changes` is its liveness, ascending, and has to reach back to the start of
/// the oldest run that is still open. `runs` are its direct runs that touch the
/// window, each with its task's title.
pub fn own_work(
    changes: &[StatusChange],
    runs: &[(&Run, Option<&str>)],
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    now: DateTime<Utc>,
) -> OwnWork {
    let work = changes.first().map_or_else(Vec::new, |first| direct::working(changes, first.at, until).0);
    let covered: Vec<Stretch> = runs.iter().map(|(run, _)| (run.started_at, run.ended_at.unwrap_or(now))).collect();
    let untracked = direct::clip(&direct::untracked(&work, &covered), from, until);
    let tracked: i64 = runs
        .iter()
        .filter_map(|(run, _)| Some((run, run.direct.as_ref()?)))
        .map(|(run, own)| {
            let whole = (run.started_at, run.ended_at.unwrap_or(now));
            // As its bar says it: where nobody watched this task, the whole of it, less the waiting, is the most
            // that is known, whatever was seen of the session at other times.
            let (worked, observed) = direct::working(changes, whole.0, whole.1);
            let worked = if observed { worked } else { vec![whole] };
            direct::seconds(&direct::clip(&direct::minus(&worked, &own.waited(whole.1)), from, until))
        })
        .sum();
    let last = changes.last().map(|c| c.status);
    let open = runs.iter().filter(|(run, _)| run.ended_at.is_none()).filter_map(|(run, _)| run.direct.as_ref());
    let doing = match last {
        _ if open.into_iter().any(|own| own.waiting_since().is_some()) => Some(Doing::Waiting),
        Some(RuntimeStatus::Working) => Some(Doing::Working),
        _ => None,
    };
    let goes_on = |to: DateTime<Utc>| to >= until && until >= now && last == Some(RuntimeStatus::Working);
    OwnWork {
        blocks: runs.iter().filter_map(|(run, title)| block(run, *title, changes, now)).collect(),
        working_seconds: tracked + direct::seconds(&untracked),
        tracked_seconds: tracked,
        untracked: untracked.into_iter().map(|(from, to)| OccupancyStretch { from, to: (!goes_on(to)).then_some(to) }).collect(),
        doing,
    }
}

/// One direct run as a bar. What it came to is settled when it ends; until
/// then it is measured against the liveness record.
fn block(run: &Run, title: Option<&str>, changes: &[StatusChange], now: DateTime<Utc>) -> Option<OccupancyBlock> {
    let own = run.direct.as_ref()?;
    let estimate = run.original_estimate.as_ref().map(|e| e.time.expected);
    let waits = own.waits.iter().map(|w| OccupancySegment { status: "waiting".into(), from: w.from, to: w.to }).collect();
    let mut block = block_of(run, title, estimate, waits);
    block.worked_seconds = own.worked_seconds;
    block.passed_at = own.estimate_passed_at;
    block.expected_end = None;
    if run.ended_at.is_none() {
        let measured = direct::measure(own, run.started_at, now, changes, estimate);
        block.worked_seconds = Some(measured.worked_seconds);
        block.passed_at = measured.passed_at;
        // The first estimate is the one that counts; the newest says when to expect it.
        let newest = run.agent_estimate.as_ref().map(|e| e.time.expected).or(estimate);
        block.expected_end = direct::measure(own, run.started_at, now, changes, newest).expected_end;
        block.idle_since = idle_since(own, run.started_at, changes, now);
    }
    if own.tracking != direct::TrackWork::Full {
        block.result = None;
    }
    Some(block)
}

/// Since when nobody has worked on an open task that does not wait: its agent
/// stopped without closing it.
fn idle_since(own: &DirectRun, from: DateTime<Utc>, changes: &[StatusChange], now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if own.waiting_since().is_some() {
        return None;
    }
    let (work, observed) = direct::working(changes, from, now);
    let last = work.last().map_or(from, |(_, to)| *to);
    (observed && !direct::same_turn(last, now)).then_some(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct::{TrackWork, Wait};
    use crate::run::RunStatus;
    use crate::task::Estimate;

    const MIN: i64 = 60;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + minutes * MIN, 0).unwrap()
    }

    fn seen(status: RuntimeStatus, minutes: i64) -> StatusChange {
        StatusChange { subject: "demo/watcher".into(), scope: "demo".into(), agent: "watcher".into(), status, at: at(minutes) }
    }

    fn run(from: i64, to: Option<i64>, estimate: u64, waits: &[(i64, Option<i64>)]) -> Run {
        let mut run = crate::run::tests::minimal_finished_run();
        run.id = format!("run-{from}");
        run.started_at = at(from);
        run.ended_at = to.map(at);
        run.status = if to.is_some() { RunStatus::Done } else { RunStatus::Running };
        run.original_estimate = Some(Estimate::about(estimate * MIN as u64));
        let mut own = DirectRun::open("demo/watcher", TrackWork::Full, at(from));
        own.waits = waits.iter().map(|(from, to)| Wait { from: at(*from), to: to.map(at) }).collect();
        run.direct = Some(own);
        run
    }

    fn stretch(from: i64, to: Option<i64>) -> OccupancyStretch {
        OccupancyStretch { from: at(from), to: to.map(at) }
    }

    #[test]
    fn what_a_task_covers_is_the_tasks_and_the_rest_is_work_without_one() {
        use RuntimeStatus::{Idle, Working};
        let changes = [seen(Working, 0), seen(Idle, 10), seen(Working, 20), seen(Idle, 50), seen(Working, 60), seen(Idle, 61), seen(Working, 70)];
        // Worked 20 to 50 of it, waited 30 to 35.
        let done = run(20, Some(50), 10, &[(30, Some(35))]);
        let own = own_work(&changes, &[(&done, Some("Tidy up"))], at(-10), at(80), at(80));
        assert_eq!(own.untracked, [stretch(0, Some(10)), stretch(70, None)], "the minute at 60 was an answer");
        assert_eq!((own.tracked_seconds, own.working_seconds), (25 * MIN, 45 * MIN));
        assert_eq!(own.doing, Some(Doing::Working));
        assert_eq!((own.blocks.len(), own.blocks[0].title.as_str()), (1, "Tidy up"));
        // A window that begins in the middle counts what is in it.
        let part = own_work(&changes, &[(&done, None)], at(40), at(75), at(80));
        assert_eq!((part.tracked_seconds, part.working_seconds), (10 * MIN, 15 * MIN));
        assert_eq!(part.untracked, [stretch(70, Some(75))], "it goes on, but not in this window");
    }

    #[test]
    fn an_open_task_says_what_it_came_to_so_far_and_when_to_expect_it() {
        use RuntimeStatus::{Idle, Working};
        let working = [seen(Working, 0)];
        let open = run(0, None, 40, &[]);
        let own = own_work(&working, &[(&open, None)], at(-60), at(30), at(30));
        let bar = &own.blocks[0];
        assert_eq!((bar.worked_seconds, bar.passed_at, bar.expected_end), (Some(30 * MIN as u64), None, Some(at(40))));
        assert_eq!(bar.idle_since, None);

        // Waiting moves the expected end along with now, and is not working time.
        let waits = run(0, None, 40, &[(10, None)]);
        let stopped = [seen(Working, 0), seen(Idle, 10)];
        let own = own_work(&stopped, &[(&waits, None)], at(-60), at(30), at(30));
        let bar = &own.blocks[0];
        assert_eq!((bar.worked_seconds, bar.expected_end), (Some(10 * MIN as u64), Some(at(60))));
        assert_eq!((own.doing, bar.idle_since), (Some(Doing::Waiting), None));
        assert_eq!(bar.segments[0].status, "waiting");

        // Past its estimate: where, and with a new one from the agent, when to expect it now.
        let mut late = run(0, None, 20, &[]);
        let bar = own_work(&working, &[(&late, None)], at(-60), at(30), at(30)).blocks.remove(0);
        assert_eq!((bar.passed_at, bar.expected_end), (Some(at(20)), None));
        late.agent_estimate = Some(Estimate::about(45 * MIN as u64));
        let bar = own_work(&working, &[(&late, None)], at(-60), at(30), at(30)).blocks.remove(0);
        assert_eq!((bar.estimate_seconds, bar.passed_at, bar.expected_end), (Some(20 * MIN as u64), Some(at(20)), Some(at(45))));

        // Left open by an agent that stopped.
        let bar = own_work(&stopped, &[(&open, None)], at(-60), at(30), at(30)).blocks.remove(0);
        assert_eq!(bar.idle_since, Some(at(10)));
    }

    #[test]
    fn a_session_nobody_watched_has_its_tasks_and_no_work_without_one() {
        let done = run(0, Some(30), 10, &[(5, Some(15))]);
        let own = own_work(&[], &[(&done, None)], at(0), at(60), at(60));
        assert_eq!((own.tracked_seconds, own.working_seconds, own.doing), (20 * MIN, 20 * MIN, None));
        assert!(own.untracked.is_empty());
        assert_eq!(own_work(&[], &[], at(0), at(60), at(60)), OwnWork::default());

        // Watched only after it: the row counts what the task's own bar says.
        use RuntimeStatus::{Idle, Working};
        let done = run(0, Some(30), 10, &[]);
        let own = own_work(&[seen(Working, 40), seen(Idle, 50)], &[(&done, None)], at(0), at(60), at(60));
        assert_eq!((own.tracked_seconds, own.working_seconds), (30 * MIN, 40 * MIN));
    }

    #[test]
    fn with_times_only_the_bar_has_no_word_of_the_agents() {
        let mut done = run(0, Some(30), 10, &[]);
        done.result = Some(direct::NEUTRAL_RESULT.into());
        done.direct.as_mut().unwrap().tracking = TrackWork::Times;
        let own = own_work(&[], &[(&done, Some(direct::NEUTRAL_TITLE))], at(0), at(60), at(60));
        assert_eq!((own.blocks[0].title.as_str(), own.blocks[0].result.as_deref()), ("Work", None));
    }
}
