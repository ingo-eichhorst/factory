//! How full an AI account is, as somebody last said it (#470).
//!
//! L2 says it from what an observer knows of whole accounts
//! (`AccountStandingsFact`). L4 says it from what its runs and standing agents
//! were told on the way (`AccountReadingsFact`), which is older and covers only
//! what ran here. Both speak of windows in the same words.
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

/// How long a reading says something about now: the length of the shorter of
/// the two windows plans have. Use only grows until a window is reset, so a
/// full one stays full for that long, unless the provider resets it early or
/// the plan is changed. After that nothing is held back on it.
pub const OLD_AFTER: TimeDelta = TimeDelta::hours(5);

/// One window of an account's plan, as last read. Each part is absent when
/// nobody said it, never zero.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<DateTime<Utc>>,
    /// When it was so, which can be long before anybody asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<DateTime<Utc>>,
}

/// What a reading is worth now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    Current,
    /// Read too long ago to say anything about now.
    Old,
    /// The window was reset since, so what was used then is used no more.
    Reset,
    /// The use, the reset or the time of the reading is not known.
    Unknown,
}

impl AccountWindow {
    pub fn state(&self, now: DateTime<Utc>) -> WindowState {
        let used = self.used_percent.filter(|used| used.is_finite());
        let (Some(_), Some(resets_at), Some(read_at)) = (used, self.resets_at, self.read_at) else {
            return WindowState::Unknown;
        };
        if resets_at <= now {
            WindowState::Reset
        } else if now - read_at >= OLD_AFTER {
            WindowState::Old
        } else {
            WindowState::Current
        }
    }
}

/// A window that holds new runs back, and until when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountHold {
    /// The name `infrastructure.providers` gives the account.
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_minutes: Option<u32>,
    /// In whole percent, to be read by people.
    pub used_percent: u32,
    /// When the window is reset.
    pub until: DateTime<Utc>,
}

impl AccountHold {
    pub fn used(&self) -> String {
        format!("{} %", self.used_percent)
    }
}

/// "5-hour window", "7-day window": what people call a window of this length.
pub fn window_name(minutes: Option<u32>) -> String {
    match minutes {
        Some(minutes) if minutes > 0 && minutes % 1440 == 0 => {
            format!("{}-day window", minutes / 1440)
        }
        Some(minutes) if minutes > 0 && minutes % 60 == 0 => {
            format!("{}-hour window", minutes / 60)
        }
        Some(minutes) => format!("{minutes}-minute window"),
        None => "window".into(),
    }
}

/// What runs and standing agents were last told of the declared accounts'
/// limits, and how many tasks wait for one. Producer: L4. No query.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountReadingsFact {
    pub accounts: Vec<AccountReadings>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountReadings {
    /// The name `infrastructure.providers` gives it.
    pub account: String,
    pub windows: Vec<AccountWindow>,
    /// Tasks that wait for its reset now.
    pub waiting: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_is_called_by_its_length() {
        let names = [Some(300), Some(10_080), Some(90), None].map(window_name);
        assert_eq!(
            names,
            [
                "5-hour window",
                "7-day window",
                "90-minute window",
                "window"
            ]
        );
    }

    #[test]
    fn a_reading_counts_only_while_all_of_it_is_known_and_it_is_neither_old_nor_reset() {
        let now: DateTime<Utc> = "2027-01-02T12:00:00Z".parse().unwrap();
        let window = AccountWindow {
            window_minutes: Some(300),
            used_percent: Some(100.0),
            resets_at: Some(now + TimeDelta::minutes(1)),
            read_at: Some(now - TimeDelta::minutes(299)),
        };
        assert_eq!(window.state(now), WindowState::Current);
        let but = |change: fn(&mut AccountWindow, DateTime<Utc>)| {
            let mut window = window.clone();
            change(&mut window, now);
            window.state(now)
        };
        assert_eq!(
            but(|w, now| w.read_at = Some(now - OLD_AFTER)),
            WindowState::Old
        );
        assert_eq!(but(|w, now| w.resets_at = Some(now)), WindowState::Reset);
        for unknown in [
            but(|w, _| w.used_percent = None),
            but(|w, _| w.used_percent = Some(f64::NAN)),
            but(|w, _| w.resets_at = None),
            but(|w, _| w.read_at = None),
        ] {
            assert_eq!(unknown, WindowState::Unknown);
        }
        assert_eq!(
            but(|w, _| w.window_minutes = None),
            WindowState::Current,
            "its length changes nothing"
        );
    }
}
