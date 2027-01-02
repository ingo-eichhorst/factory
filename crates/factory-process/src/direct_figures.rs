//! Figures of what permanent agents do in their own conversations (#476). Every
//! other figure of the process is about dispatched runs; these stand beside
//! them and are never added to one.

use crate::direct::{self, whose, Stretch};
use crate::occupancy::StatusChange;
use crate::occupancy_direct::own_work;
use crate::run::{FailKind, Run, RunStatus};
use crate::store::TaskStore;
use chrono::{DateTime, Utc};
use factory_kernel::Result;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectFigures {
    /// Tasks open now, and how many of them wait for an answer.
    pub open: u32,
    pub waiting: u32,
    /// Tasks that ended in the window, by how.
    pub done: u32,
    pub failed: u32,
    pub cancelled: u32,
    /// Closed by the daemon, because nobody had worked on them for a day.
    pub no_result: u32,
    /// Of those done or failed, how many had an estimate and how many kept to
    /// it, by working time.
    pub estimated: u32,
    pub within_estimate: u32,
    /// Working time in the window that belongs to a task and that does not, of
    /// the agents that are to keep one. An agent nobody tracks any more is in
    /// neither: half of it would make the share of the others look better.
    pub tracked_seconds: i64,
    pub untracked_seconds: i64,
    /// The time the agents waited for an answer meanwhile.
    pub waited_seconds: i64,
}

impl DirectFigures {
    /// How much of the working time has a task. `None` when nobody was seen
    /// working.
    pub fn tracked_share(&self) -> Option<f64> {
        let worked = self.tracked_seconds + self.untracked_seconds;
        (worked > 0).then(|| self.tracked_seconds as f64 / worked as f64)
    }

    pub fn accuracy(&self) -> Option<f64> {
        (self.estimated > 0).then(|| f64::from(self.within_estimate) / f64::from(self.estimated))
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Whether an agent is asked about, by scope and name, and then whether its own
/// work is to have tasks: the working time of one that keeps none is no lapse.
pub type Who<'a> = dyn Fn(&str, &str) -> Option<bool> + Sync + 'a;

/// The figures of the window that ends now.
pub async fn read(store: &dyn TaskStore, who: &Who<'_>, from: DateTime<Utc>, now: DateTime<Utc>) -> Result<DirectFigures> {
    let mut changes = store.standing_status_before(from).await?;
    changes.extend(store.status_changes(from).await?);
    Ok(figures(&changes, &store.direct_runs_between(from, now).await?, who, from, now))
}

fn figures(changes: &[StatusChange], runs: &[Run], who: &Who<'_>, from: DateTime<Utc>, now: DateTime<Utc>) -> DirectFigures {
    let mut out = DirectFigures::default();
    let mut sessions: BTreeMap<&str, (Vec<StatusChange>, Vec<(&Run, Option<&str>)>)> = BTreeMap::new();
    for change in changes.iter().filter(|c| !c.subject.starts_with("run:")) {
        sessions.entry(&change.subject).or_default().0.push(change.clone());
    }
    for run in runs {
        if let Some(own) = &run.direct {
            sessions.entry(&own.subject).or_default().1.push((run, None));
        }
    }
    for (subject, (changes, runs)) in sessions {
        let (scope, agent) = whose(subject);
        let Some(keeps) = who(scope, agent) else { continue };
        let work = own_work(&changes, &runs, from, now, now);
        if keeps {
            out.tracked_seconds += work.tracked_seconds;
            out.untracked_seconds += work.working_seconds - work.tracked_seconds;
        }
        for (run, _) in runs {
            out.count(run, from, now);
        }
    }
    out
}

impl DirectFigures {
    fn count(&mut self, run: &Run, from: DateTime<Utc>, now: DateTime<Utc>) {
        let Some(own) = &run.direct else { return };
        let waits: Vec<Stretch> = own.waited(run.ended_at.unwrap_or(now));
        self.waited_seconds += direct::seconds(&direct::clip(&waits, from, now));
        let Some(ended) = run.ended_at else {
            self.open += 1;
            self.waiting += u32::from(own.waiting_since().is_some());
            return;
        };
        if ended <= from || ended > now {
            return;
        }
        match run.status {
            RunStatus::Done => self.done += 1,
            RunStatus::Failed => self.failed += 1,
            _ if run.fail_kind == Some(FailKind::NoResultReported) => self.no_result += 1,
            _ => self.cancelled += 1,
        }
        // How long one took that was given up or forgotten says nothing about
        // the estimate.
        if matches!(run.status, RunStatus::Done | RunStatus::Failed) {
            if let (Some(worked), Some(estimate)) = (own.worked_seconds, &run.original_estimate) {
                self.estimated += 1;
                self.within_estimate += u32::from((estimate.time.low..=estimate.time.high).contains(&worked));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::direct::{DirectRun, TrackWork, Wait};
    use crate::task::Estimate;
    use factory_agents::runtime::RuntimeStatus;

    fn at(minutes: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + minutes * 60, 0).unwrap()
    }

    fn seen(subject: &str, status: RuntimeStatus, minutes: i64) -> StatusChange {
        let (scope, agent) = whose(subject);
        StatusChange { subject: subject.into(), scope: scope.into(), agent: agent.into(), status, at: at(minutes) }
    }

    fn run(subject: &str, from: i64, to: Option<i64>, status: RunStatus) -> Run {
        let mut run = crate::run::tests::minimal_finished_run();
        (run.started_at, run.ended_at, run.status) = (at(from), to.map(at), status);
        run.original_estimate = Some(Estimate::about(20 * 60));
        let mut own = DirectRun::open(subject, TrackWork::Full, at(from));
        own.worked_seconds = to.map(|to| (to - from) as u64 * 60);
        run.direct = Some(own);
        run
    }

    #[test]
    fn they_say_what_became_of_the_tasks_and_how_much_work_had_one() {
        use RuntimeStatus::{Idle, Working};
        let changes = [
            // It did nothing while the forgotten one was open.
            seen("a/b/keeper", Idle, -210), seen("a/b/keeper", Working, 0), seen("a/b/keeper", Idle, 60),
            seen("a/b/keeper#2", Working, 0), seen("a/b/keeper#2", Idle, 20),
            seen("other/quiet", Working, 0), seen("other/quiet", Idle, 50),
            seen("run:x", Working, 0),
        ];
        let mut open = run("a/b/keeper", 50, None, RunStatus::Running);
        open.direct.as_mut().unwrap().waits.push(Wait { from: at(60), to: None });
        let mut forgotten = run("a/b/keeper", -200, Some(-100), RunStatus::Cancelled);
        forgotten.fail_kind = Some(FailKind::NoResultReported);
        let runs = [
            run("a/b/keeper", 0, Some(20), RunStatus::Done),
            run("a/b/keeper", 20, Some(22), RunStatus::Failed),
            open, forgotten,
            // From when its work was still kept: it counts as ended, and its time in no share.
            run("other/quiet", 0, Some(40), RunStatus::Done),
        ];
        // One that keeps no tasks is not held to them, and another scope's is not asked about.
        let all = figures(&changes, &runs, &|_, agent| Some(agent != "quiet"), at(-300), at(70));
        assert_eq!((all.open, all.waiting, all.done, all.failed, all.cancelled, all.no_result), (1, 1, 2, 1, 0, 1));
        assert_eq!((all.estimated, all.within_estimate), (3, 1), "the forgotten one is in neither");
        assert_eq!((all.tracked_seconds, all.untracked_seconds), (32 * 60, 48 * 60), "28 minutes of the one, 20 of the other");
        assert_eq!((all.waited_seconds, all.tracked_share()), (10 * 60, Some(0.4)));

        let recent = figures(&changes, &runs, &|scope, _| (scope == "a/b").then_some(true), at(0), at(70));
        assert_eq!((recent.done, recent.no_result), (1, 0), "only what ended in the window");
        let none = figures(&changes, &runs, &|_, _| None, at(0), at(70));
        assert_eq!((none.is_empty(), none.tracked_share(), none.accuracy()), (true, None, None));
    }
}
