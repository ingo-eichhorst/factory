//! Slots a schedule passed over, and when such a gap is over (#492).
//!
//! The scheduler writes one `schedule_skipped` entry for each gap. A gap ends
//! because the schedule works again, never because time has passed: a run for
//! a slot after the gap's last one started on time and ended done. The run
//! that catches up is for an earlier slot and a retry is for none, so neither
//! ends a gap. A person may say that they have seen one (`slots_seen`), which
//! holds for the gaps known by then and for no later one.
use crate::run::{Run, RunStatus};
use crate::task::TaskEntry;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The scheduler's entry about the slots it passed over.
pub const SKIPPED_KIND: &str = "schedule_skipped";
/// A person has seen the gaps recorded up to `data.through`.
pub const SEEN_KIND: &str = "slots_seen";

/// A run started on time within this long after its slot, or within two
/// scheduler ticks where that is longer. A schedule that works starts some
/// seconds after its slot: the tick has to come round, and then the workspace
/// is made.
pub const ON_TIME_SECONDS: i64 = 120;

/// One gap: a `schedule_skipped` entry, as the daemon read it back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkippedSlots {
    pub task_id: String,
    /// When the entry was written: when the late firing passed them over.
    pub at: DateTime<Utc>,
    pub count: u32,
    pub first: DateTime<Utc>,
    pub last: DateTime<Utc>,
    /// Why, as the entry recorded it; see [`reason_words`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl SkippedSlots {
    /// An entry read back. One without its data is left out rather than
    /// guessed at; the scheduler writes none.
    pub fn read(task_id: &str, entry: &TaskEntry) -> Option<Self> {
        let data = entry.data.as_ref()?;
        Some(Self {
            task_id: task_id.to_string(),
            at: entry.at,
            count: data.get("count")?.as_u64()? as u32,
            first: time(data, "first")?,
            last: time(data, "last")?,
            reason: data.get("reason").and_then(|v| v.as_str()).map(str::to_string),
        })
    }

    /// Whether the schedule has worked again since; `kept` is
    /// [`last_kept_slot`] of its runs.
    pub fn is_over(&self, kept: Option<DateTime<Utc>>) -> bool {
        kept.is_some_and(|slot| slot > self.last)
    }
}

fn time(data: &serde_json::Value, key: &str) -> Option<DateTime<Utc>> {
    data.get(key).and_then(|v| serde_json::from_value(v.clone()).ok())
}

/// The newest slot among `runs`, all of one task, that was kept: its run
/// started within `on_time` of it and ended done.
pub fn last_kept_slot<'a>(runs: impl IntoIterator<Item = &'a Run>, on_time: Duration) -> Option<DateTime<Utc>> {
    runs.into_iter()
        .filter(|run| run.status == RunStatus::Done)
        .filter_map(|run| run.scheduled_for.filter(|slot| run.started_at - *slot <= on_time))
        .max()
}

/// How late a run may start and still be on time, where a slot counts as late
/// after `late_after`.
pub fn on_time(late_after: Duration) -> Duration {
    late_after.max(Duration::seconds(ON_TIME_SECONDS))
}

/// Every gap on record, oldest first, and how far somebody has seen them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SlotGaps {
    pub skipped: Vec<SkippedSlots>,
    /// By task: the gaps recorded up to this moment have been seen.
    pub seen: BTreeMap<String, DateTime<Utc>>,
}

impl SlotGaps {
    /// From [`SKIPPED_KIND`] and [`SEEN_KIND`] entries, each with its task.
    pub fn read<'a>(entries: impl IntoIterator<Item = (&'a str, &'a TaskEntry)>) -> Self {
        let mut gaps = Self::default();
        for (task_id, entry) in entries {
            match entry.kind.as_str() {
                SKIPPED_KIND => gaps.skipped.extend(SkippedSlots::read(task_id, entry)),
                SEEN_KIND => {
                    if let Some(through) = entry.data.as_ref().and_then(|data| time(data, "through")) {
                        let seen = gaps.seen.entry(task_id.to_string()).or_insert(through);
                        *seen = through.max(*seen);
                    }
                }
                _ => {}
            }
        }
        gaps
    }

    pub fn is_seen(&self, gap: &SkippedSlots) -> bool {
        self.seen.get(&gap.task_id).is_some_and(|through| gap.at <= *through)
    }

    /// The gaps of one task that somebody should still look at.
    pub fn open<'a>(&'a self, task_id: &'a str, kept: Option<DateTime<Utc>>) -> impl Iterator<Item = &'a SkippedSlots> {
        self.skipped.iter().filter(move |gap| gap.task_id == task_id && !gap.is_over(kept) && !self.is_seen(gap))
    }
}

/// What an entry's `reason` says, after "never fired:" and the like. Entries
/// from before the daemon compared its own start time with the slots say only
/// `not_running`, and which of the two it was is not on record.
pub fn reason_words(reason: Option<&str>) -> &'static str {
    match reason {
        Some("still_active") => "the previous run was still going",
        Some("queued") => "a run was already queued, waiting for a capacity slot",
        Some("daemon_down") => "the daemon was not running",
        Some("daemon_behind") => "the daemon was running and behind, or the host was asleep",
        Some("not_running") => "the daemon was not running, or running and behind: which is not recorded",
        _ => "no reason recorded",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(minute: i64) -> DateTime<Utc> {
        "2026-09-25T02:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(minute)
    }

    /// A run for the slot at `slot`, or for none, that started at `started`.
    fn run(slot: Option<DateTime<Utc>>, started: DateTime<Utc>, status: &str) -> Run {
        serde_json::from_value(serde_json::json!({
            "id": "r", "task_id": "t", "attempt": 1, "status": status, "trigger": "schedule", "agent": "shell",
            "adapter": "shell", "runtime": "herdr", "started_at": started, "scheduled_for": slot,
        }))
        .unwrap()
    }

    fn gap(recorded: i64, first: i64, last: i64) -> SkippedSlots {
        SkippedSlots { task_id: "t".into(), at: at(recorded), count: 5, first: at(first), last: at(last), reason: None }
    }

    #[test]
    fn a_gap_is_over_once_a_later_slot_was_kept_and_by_nothing_less() {
        // Every 15 minutes: 02:15 to 03:15 were missed, 02:00 fired at 03:20.
        let gap = gap(80, 15, 75);
        let on_time = on_time(Duration::seconds(10));
        let over = |runs: &[Run]| gap.is_over(last_kept_slot(runs, on_time));
        let catch_up = run(Some(at(0)), at(80), "done");
        let started = at(90) + Duration::seconds(40);
        assert!(!over(&[]), "nothing has run since");
        assert!(!over(&[catch_up.clone()]), "the late firing is for a slot before the gap");
        assert!(!over(&[run(Some(at(75)), at(75), "done")]), "the last missed slot itself is not a later one");
        for status in ["running", "blocked", "failed", "cancelled"] {
            assert!(!over(&[catch_up.clone(), run(Some(at(90)), started, status)]), "{status}");
        }
        assert!(!over(&[run(Some(at(90)), at(93), "done")]), "three minutes late is late");
        assert!(!over(&[run(None, at(95), "done")]), "a retry, or a run somebody asked for, is for no slot");
        assert!(over(&[catch_up, run(Some(at(90)), started, "done"), run(Some(at(105)), at(106), "failed")]));
    }

    #[test]
    fn on_time_is_two_minutes_or_two_ticks_where_they_are_longer() {
        assert_eq!(on_time(Duration::seconds(10)), Duration::seconds(120));
        assert_eq!(on_time(Duration::seconds(600)), Duration::seconds(600));
    }

    #[test]
    fn what_somebody_has_seen_says_nothing_of_a_later_gap() {
        let skipped = |minute, first, last| {
            let mut entry = TaskEntry::new("scheduler", SKIPPED_KIND, "1 slot passed")
                .with_data(serde_json::json!({ "count": 1, "first": at(first), "last": at(last), "reason": "daemon_behind" }));
            entry.at = at(minute);
            entry
        };
        let seen = TaskEntry::new("owner", SEEN_KIND, "seen").with_data(serde_json::json!({ "through": at(80) }));
        let entries = [skipped(80, 15, 75), seen, skipped(200, 180, 195), TaskEntry::new("scheduler", SKIPPED_KIND, "no data")];
        let gaps = SlotGaps::read(entries.iter().map(|e| ("t", e)).chain([("other", &entries[0])]));
        assert_eq!(gaps.skipped.len(), 3, "the one without its data is left out");
        let open = |task, kept| gaps.open(task, kept).map(|g| g.at).collect::<Vec<_>>();
        assert_eq!(open("t", None), [at(200)]);
        assert_eq!(open("other", None), [at(80)], "seen on one task only");
        assert!(open("t", Some(at(210))).is_empty());
    }

    #[test]
    fn an_old_entry_says_that_it_does_not_say_which() {
        assert_eq!(reason_words(Some("daemon_down")), "the daemon was not running");
        assert!(reason_words(Some("daemon_behind")).starts_with("the daemon was running and behind"));
        assert!(reason_words(Some("not_running")).ends_with("which is not recorded"));
        assert_eq!(reason_words(Some("from a later version")), "no reason recorded");
        assert_eq!(reason_words(None), "no reason recorded");
    }
}
