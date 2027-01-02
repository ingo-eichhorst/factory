//! New runs that wait for an AI account's reset (#470), and only where its
//! declaration says so (`wait_at_percent`).
//!
//! Which reading of an account counts is decided here once, for the dispatch
//! and for the page that shows it. Two rules, both on the side of working:
//! what is not known, is old or was reset since holds nothing back, and a
//! person's word goes first.
use crate::store::TaskStore;
use crate::task::{SlotWait, TaskFilter, TaskStatus};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use factory_kernel::session_observation::AccountStanding;
use factory_kernel::session_usage::{RateLimitWindow, SessionUsage};
use factory_kernel::{
    old_after, AccountHold, AccountReadings, AccountReadingsFact, AccountWindow, FactProvider,
    FactoryError, Provide, Result, WindowState, L4, OLD_AFTER,
};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

/// Two resets this close are one: providers do not always say the same second.
const SAME_RESET: TimeDelta = TimeDelta::hours(1);

/// Who said how full an account is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitsFrom {
    /// The session observer, which sees every session on the account.
    Observer,
    /// What runs and standing agents here were last told.
    Usage,
}

/// The readings of an account that count, and who said each. For every window:
/// the observer's word while it says something about now, else the last one
/// Factory came by itself, else whatever there is to show.
pub fn limits(
    told: Option<&AccountStanding>,
    mut last: Vec<AccountWindow>,
    now: DateTime<Utc>,
) -> Vec<(LimitsFrom, AccountWindow)> {
    let current = |window: &AccountWindow| window.state(now) == WindowState::Current;
    let mut counts = Vec::new();
    for window in told.map(windows).unwrap_or_default() {
        let own = last
            .iter()
            .position(|own| own.window_minutes == window.window_minutes)
            .map(|at| last.remove(at));
        counts.push(match own {
            Some(own) if current(&own) && !current(&window) => (LimitsFrom::Usage, own),
            _ => (LimitsFrom::Observer, window),
        });
    }
    counts.extend(last.into_iter().map(|own| (LimitsFrom::Usage, own)));
    counts
}

fn windows(told: &AccountStanding) -> Vec<AccountWindow> {
    let window = |window: &RateLimitWindow| AccountWindow {
        window_minutes: window.window_minutes,
        used_percent: window.used_percent,
        resets_at: window.resets_at.as_deref().and_then(moment),
        read_at: told.read_at,
    };
    told.windows.iter().map(window).collect()
}

fn moment(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|at| at.to_utc())
}

/// Of the windows used to at least `at_percent`, the one that is reset last:
/// before that a run would still meet a full one.
pub fn full(
    account: &str,
    at_percent: f64,
    windows: &[(LimitsFrom, AccountWindow)],
    now: DateTime<Utc>,
) -> Option<AccountHold> {
    windows
        .iter()
        .map(|(_, window)| window)
        .filter(|window| window.state(now) == WindowState::Current)
        .filter_map(|window| {
            let used = window.used_percent.filter(|used| *used >= at_percent)?;
            Some(AccountHold {
                account: account.to_string(),
                window_minutes: window.window_minutes,
                used_percent: used,
                until: window.resets_at?,
                old_at: window.read_at? + old_after(window.window_minutes),
            })
        })
        .max_by_key(|hold| hold.until)
}

/// Whether `new` is the same wait as `before`, so that nothing new is to be
/// said. How full the window is changes all the time and is no news.
pub fn same_hold(new: &AccountHold, before: &AccountHold) -> bool {
    new.account == before.account
        && new.window_minutes == before.window_minutes
        && (new.until - before.until).abs() <= SAME_RESET
}

/// Whether the hold a task waits for is to be written down again although it is
/// the same one: a newer reading stands behind it, so it may last longer.
pub fn is_fresher(new: &AccountHold, before: &AccountHold) -> bool {
    new.old_at - before.old_at >= SAME_RESET
}

/// The limits runs and standing agents were last told, by declared account.
/// One window per length, as plans have them.
#[derive(Debug, Default)]
pub struct LastLimits(BTreeMap<String, Vec<AccountWindow>>);

impl LastLimits {
    /// What one answer about a session's use says of `account`, which the
    /// session's own `harness` is on. Another harness started inside it may be
    /// on another account, and a limit the observer is not sure of is not
    /// known. An adapter of a plugin may go by a name the observer does not
    /// know, so a session that is the only one counts as its own. `asked`
    /// stands in when it does not say when it was read.
    pub fn note(
        &mut self,
        account: &str,
        harness: &str,
        usage: &SessionUsage,
        asked: DateTime<Utc>,
    ) {
        let read_at = usage.sampled_at.unwrap_or(asked);
        let sure = |quality: &Option<String>| quality.as_ref().is_none_or(|q| q == "confirmed");
        let alone = usage.sessions.len() == 1;
        let told = usage
            .sessions
            .iter()
            .filter(|session| alone || session.adapter.as_ref().is_none_or(|seen| seen == harness))
            .filter_map(|session| session.rate_limit.as_ref())
            .filter(|limit| sure(&limit.attribution_quality));
        for window in told.flat_map(|limit| &limit.windows) {
            let (Some(minutes), Some(used), Some(resets_at)) = (
                window.window_minutes,
                window.used_percent.filter(|used| used.is_finite()),
                // One that was over when it was read says nothing any more.
                window
                    .resets_at
                    .as_deref()
                    .and_then(moment)
                    .filter(|at| *at > read_at),
            ) else {
                continue;
            };
            let new = AccountWindow {
                window_minutes: Some(minutes),
                used_percent: Some(used),
                resets_at: Some(resets_at),
                read_at: Some(read_at),
            };
            self.take(account, new);
        }
    }

    fn take(&mut self, account: &str, new: AccountWindow) {
        let known = self.0.entry(account.to_string()).or_default();
        match known
            .iter_mut()
            .find(|window| window.window_minutes == new.window_minutes)
        {
            Some(before) if replaces(&new, before) => *before = new,
            Some(_) => {}
            None => known.push(new),
        }
    }
}

/// How far back stored readings are looked through: the longest window plans
/// have, and a day.
const LOOK_BACK: TimeDelta = TimeDelta::days(8);

/// What L4 keeps of the accounts' limits. In memory: filled when first asked
/// from the stored snapshots of runs and from what tasks wait for already, and
/// from then on as readings come.
#[derive(Default)]
pub struct KnownLimits(Mutex<Known>);

#[derive(Default)]
struct Known {
    read_back: bool,
    last: LastLimits,
}

impl KnownLimits {
    fn held(&self) -> MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Somebody was told what a session of `harness` on `account` used.
    pub fn note(
        &self,
        account: Option<&str>,
        harness: &str,
        usage: Option<&SessionUsage>,
        asked: DateTime<Utc>,
    ) {
        if let (Some(account), Some(usage)) = (account, usage) {
            self.held().last.note(account, harness, usage, asked);
        }
    }

    /// The windows of `account`, as last told.
    pub async fn of(
        &self,
        tasks: &dyn TaskStore,
        account: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<AccountWindow>> {
        self.read_back(tasks, now).await?;
        Ok(self.held().last.0.get(account).cloned().unwrap_or_default())
    }

    /// Once. Two that ask at the same time both read, and note the same.
    async fn read_back(&self, tasks: &dyn TaskStore, now: DateTime<Utc>) -> Result<()> {
        if self.held().read_back {
            return Ok(());
        }
        let mut stored = Vec::new();
        for run in tasks
            .runs_between(now - LOOK_BACK, now + TimeDelta::seconds(1))
            .await?
        {
            if let Some(account) = run.provider_account {
                let snapshots = tasks.usage_snapshots(&run.id).await?;
                stored.push((account, run.adapter, snapshots));
            }
        }
        // What a standing agent was told is stored nowhere else.
        let waits = waiting(tasks).await?;
        let mut known = self.held();
        for (account, harness, snapshots) in &stored {
            for snapshot in snapshots {
                if let Some(usage) = &snapshot.usage {
                    known.last.note(account, harness, usage, snapshot.at);
                }
            }
        }
        for hold in waits {
            known.last.take(&hold.account, hold.window());
        }
        known.read_back = true;
        Ok(())
    }
}

/// What each task that waits for an account's reset waits for.
async fn waiting(tasks: &dyn TaskStore) -> Result<Vec<AccountHold>> {
    let pending = TaskFilter {
        status: Some(TaskStatus::Pending),
        ..Default::default()
    };
    let held = |wait: Option<SlotWait>| wait.and_then(|wait| wait.account);
    let tasks = tasks.list(&pending).await?;
    Ok(tasks
        .into_iter()
        .filter_map(|task| held(task.slot_wait))
        .collect())
}

/// L4's word on the accounts its runs and standing agents use.
pub struct Provider<'a> {
    pub known: &'a KnownLimits,
    pub tasks: &'a dyn TaskStore,
}

impl FactProvider for Provider<'_> {
    type Level = L4;
}

#[async_trait]
impl Provide<AccountReadingsFact> for Provider<'_> {
    type Query = ();
    type Value = AccountReadingsFact;
    type Error = FactoryError;
    async fn get(&self, _: &()) -> Result<AccountReadingsFact> {
        self.known.read_back(self.tasks, Utc::now()).await?;
        let row = |account: &str| AccountReadings {
            account: account.to_string(),
            ..Default::default()
        };
        let mut accounts = BTreeMap::new();
        for (account, windows) in &self.known.held().last.0 {
            accounts.insert(
                account.clone(),
                AccountReadings {
                    windows: windows.clone(),
                    ..row(account)
                },
            );
        }
        for hold in waiting(self.tasks).await? {
            accounts
                .entry(hold.account.clone())
                .or_insert_with(|| row(&hold.account))
                .waiting += 1;
        }
        Ok(AccountReadingsFact {
            accounts: accounts.into_values().collect(),
        })
    }
}

/// Several sessions tell of one account, and one that sat idle repeats what it
/// heard long ago. A later reset is the next window. Within one window use only
/// grows, so the highest stands. Neither holds against one that nobody said
/// again for so long that the plan may have changed.
fn replaces(new: &AccountWindow, before: &AccountWindow) -> bool {
    let (Some(resets), Some(reset)) = (new.resets_at, before.resets_at) else {
        return true;
    };
    let (Some(read), Some(was_read)) = (new.read_at, before.read_at) else {
        return true;
    };
    if read - was_read >= OLD_AFTER {
        return true;
    }
    if (resets - reset).abs() > SAME_RESET {
        return resets > reset;
    }
    match new.used_percent.partial_cmp(&before.used_percent) {
        Some(Ordering::Equal) => read > was_read,
        order => order == Some(Ordering::Greater),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(minutes: i64) -> DateTime<Utc> {
        "2027-01-02T12:00:00Z".parse::<DateTime<Utc>>().unwrap() + TimeDelta::minutes(minutes)
    }

    fn window(minutes: u32, used: f64, resets: i64, read: i64) -> AccountWindow {
        AccountWindow {
            window_minutes: Some(minutes),
            used_percent: Some(used),
            resets_at: Some(at(resets)),
            read_at: Some(at(read)),
        }
    }

    /// One answer about a session, read at `read` minutes.
    fn usage(read: i64, windows: &[(u32, f64, i64)]) -> SessionUsage {
        let windows: Vec<_> = windows
            .iter()
            .map(|(minutes, used, resets)| {
                json!({"window_minutes": minutes, "used_percent": used, "resets_at": at(*resets)})
            })
            .collect();
        let session =
            json!({"session_id": "s", "rate_limit": {"provider": "v", "windows": windows}});
        SessionUsage::parse(
            &json!({"schema": 1, "sampled_at": at(read), "sessions": [session]}).to_string(),
        )
        .unwrap()
    }

    fn told(windows: &[(u32, f64, i64)], read: Option<i64>) -> AccountStanding {
        AccountStanding {
            account: "account-1".into(),
            provider: None,
            plan_type: None,
            windows: usage(0, windows)
                .sessions
                .remove(0)
                .rate_limit
                .unwrap()
                .windows,
            read_at: read.map(at),
        }
    }

    fn ours(windows: &[AccountWindow]) -> Vec<(LimitsFrom, AccountWindow)> {
        limits(None, windows.to_vec(), at(0))
    }

    #[test]
    fn a_window_is_full_at_the_limit_and_the_one_reset_last_counts() {
        let full_at = |limit, windows: &[AccountWindow]| {
            full("plan", limit, &ours(windows), at(0)).map(|hold| hold.until)
        };
        let short = window(300, 95.0, 60, -1);
        let week = window(10_080, 95.0, 4_000, -1);
        assert_eq!(full_at(95.0, &[short.clone()]), Some(at(60)));
        assert_eq!(full_at(95.1, &[short.clone()]), None);
        assert_eq!(
            full_at(95.0, &[week.clone(), short.clone()]),
            Some(at(4_000))
        );
        assert_eq!(
            full_at(95.0, &[window(10_080, 20.0, 4_000, -1), short]),
            Some(at(60))
        );
    }

    #[test]
    fn what_is_unknown_old_or_reset_since_holds_nothing() {
        let holds = |window: AccountWindow| full("plan", 50.0, &ours(&[window]), at(0)).is_some();
        assert!(holds(window(300, 100.0, 1, -299)));
        assert!(holds(window(10_080, 100.0, 4_000, -1439)));
        assert!(!holds(window(10_080, 100.0, 4_000, -1440)), "old");
        assert!(!holds(window(300, 100.0, 0, -10)), "reset");
        for unknown in [
            AccountWindow {
                used_percent: None,
                ..window(300, 0.0, 9, -1)
            },
            AccountWindow {
                used_percent: Some(f64::NAN),
                ..window(300, 0.0, 9, -1)
            },
            AccountWindow {
                resets_at: None,
                ..window(300, 100.0, 9, -1)
            },
            AccountWindow {
                read_at: None,
                ..window(300, 100.0, 9, -1)
            },
        ] {
            assert!(!holds(unknown));
        }
    }

    #[test]
    fn a_wait_is_the_same_while_its_window_is() {
        let hold = |minutes, used, until| {
            let windows = ours(&[window(minutes, used, until, -1)]);
            full("plan", 90.0, &windows, at(0)).unwrap()
        };
        let before = hold(300, 95.0, 60);
        assert!(
            same_hold(&hold(300, 99.0, 61), &before),
            "fuller, and a minute is nothing"
        );
        assert!(
            !same_hold(&hold(300, 95.0, 360), &before),
            "the next window"
        );
        assert!(!same_hold(&hold(10_080, 95.0, 60), &before));
        assert!(!same_hold(
            &AccountHold {
                account: "other".into(),
                ..before.clone()
            },
            &before
        ));
    }

    #[test]
    fn the_observer_counts_while_it_says_something_about_now() {
        use LimitsFrom::{Observer, Usage};
        let from = |told: Option<&AccountStanding>, last: &[AccountWindow]| {
            let counts = limits(told, last.to_vec(), at(0));
            let row = |(from, w): &(_, AccountWindow)| (*from, w.used_percent.unwrap());
            counts.iter().map(row).collect::<Vec<_>>()
        };
        let last = [window(300, 40.0, 60, -5)];
        let fresh = told(&[(300, 90.0, 60)], Some(-1));
        assert_eq!(from(Some(&fresh), &last), [(Observer, 90.0)]);
        for silent in [
            told(&[], Some(-1)),
            told(&[(300, 90.0, 60)], None),
            told(&[(300, 90.0, 60)], Some(-600)),
            told(&[(300, 90.0, -5)], Some(-9)),
        ] {
            assert_eq!(from(Some(&silent), &last), [(Usage, 40.0)], "{silent:?}");
        }
        let old = told(&[(300, 90.0, 60)], Some(-600));
        assert_eq!(
            from(Some(&old), &[]),
            [(Observer, 90.0)],
            "better than nothing to show"
        );
        assert_eq!(from(None, &last), [(Usage, 40.0)]);
        assert_eq!(from(None, &[]), []);
    }

    /// Each window by itself: what the observer knows of the week says nothing
    /// about a short window that began since.
    #[test]
    fn a_current_week_does_not_hide_that_the_short_window_is_full() {
        let told = told(&[(10_080, 30.0, 4_000), (300, 80.0, -60)], Some(-120));
        let counts = limits(Some(&told), vec![window(300, 100.0, 200, -5)], at(0));
        let row = |(from, w): &(_, AccountWindow)| (*from, w.used_percent.unwrap());
        assert_eq!(
            counts.iter().map(row).collect::<Vec<_>>(),
            [(LimitsFrom::Observer, 30.0), (LimitsFrom::Usage, 100.0)]
        );
        assert_eq!(full("plan", 95.0, &counts, at(0)).unwrap().until, at(200));
    }

    /// A harness started inside another one may be on another account.
    #[test]
    fn only_the_sessions_of_the_accounts_own_harness_tell_of_it_and_only_for_sure() {
        let session = |adapter: &str, quality: &str, used: f64| {
            json!({"session_id": "s", "adapter": adapter, "rate_limit": {
                "attribution_quality": quality,
                "windows": [{"window_minutes": 300, "used_percent": used, "resets_at": at(60)}]}})
        };
        let usage = |sessions: &[serde_json::Value]| {
            let usage = json!({"schema": 1, "sampled_at": at(0), "sessions": sessions});
            SessionUsage::parse(&usage.to_string()).unwrap()
        };
        let own = session("pi", "confirmed", 20.0);
        let others = [
            session("codex", "confirmed", 100.0),
            session("pi", "guessed", 90.0),
        ];
        assert_eq!(after(&[usage(&others)]), []);
        assert_eq!(
            after(&[usage(&others[..1])]),
            [(300, 100.0, 60, 0)],
            "a plugin's own name for what it starts"
        );
        let [a, b] = others;
        assert_eq!(after(&[usage(&[a, own, b])]), [(300, 20.0, 60, 0)]);
    }

    fn after(readings: &[SessionUsage]) -> Vec<(u32, f64, i64, i64)> {
        let mut last = LastLimits::default();
        for reading in readings {
            last.note("plan", "pi", reading, at(0));
        }
        let minutes = |moment: Option<DateTime<Utc>>| (moment.unwrap() - at(0)).num_minutes();
        last.0
            .get("plan")
            .into_iter()
            .flatten()
            .map(|w| {
                (
                    w.window_minutes.unwrap(),
                    w.used_percent.unwrap(),
                    minutes(w.resets_at),
                    minutes(w.read_at),
                )
            })
            .collect()
    }

    #[test]
    fn an_idle_session_that_repeats_an_old_figure_does_not_hide_the_newer_one() {
        let busy = usage(10, &[(300, 95.0, 200), (10_080, 30.0, 9_000)]);
        assert_eq!(
            after(&[busy.clone()]),
            [(300, 95.0, 200, 10), (10_080, 30.0, 9_000, 10)]
        );
        // Lower in the same window, and from a window before this one.
        let idle = usage(20, &[(300, 40.0, 201), (10_080, 99.0, 30)]);
        assert_eq!(after(&[busy.clone(), idle.clone()]), after(&[busy.clone()]));
        assert_eq!(
            after(&[idle, busy.clone()]),
            after(&[busy.clone()]),
            "in any order"
        );
        let same = usage(30, &[(300, 95.0, 200)]);
        assert_eq!(
            after(&[busy.clone(), same])[0],
            (300, 95.0, 200, 30),
            "said again is newer"
        );
        let next = usage(210, &[(300, 2.0, 500)]);
        assert_eq!(
            after(&[busy.clone(), next])[0],
            (300, 2.0, 500, 210),
            "the next window begins"
        );
        let over = usage(210, &[(300, 99.0, 200)]);
        assert_eq!(after(&[over]), [], "it was over when it was read");
        let changed = usage(310, &[(10_080, 10.0, 9_000)]);
        assert_eq!(
            after(&[busy, changed])[1],
            (10_080, 10.0, 9_000, 310),
            "nobody said the higher one again for five hours"
        );
    }

    #[test]
    fn a_window_with_a_part_missing_is_not_a_reading() {
        let usage = SessionUsage::parse(
            &json!({"schema": 1, "sessions": [
                {"session_id": "a"},
                {"session_id": "b", "rate_limit": {"windows": [
                    {"window_minutes": 300, "used_percent": 10.0},
                    {"window_minutes": 300, "resets_at": at(60)},
                    {"used_percent": 10.0, "resets_at": at(60)},
                    {"window_minutes": 300, "used_percent": 10.0, "resets_at": "soon"},
                    {"window_minutes": 10_080, "used_percent": 10.0, "resets_at": at(60)},
                ]}},
            ]})
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            after(&[usage]),
            [(10_080, 10.0, 60, 0)],
            "dated by when it was asked"
        );
    }
}
