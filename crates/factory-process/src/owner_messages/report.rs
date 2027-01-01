//! When the daily report goes, and what is known of the ones before (`#463`).
//! Pure, like [`super::route`].
//!
//! One row a day, by the date on the block's own clock, is what makes it one
//! report a day. The row is written before the report is handed to its
//! channel ([`State::Sending`]), and once more when it is known what became
//! of it. A row found in that state was left behind by a daemon that went
//! down in between: the report may have arrived, so it is not sent again, and
//! the next one says that nobody knows.
//!
//! What a report said is not kept. A failed one is written anew for its next
//! try, from the records as they are then.

use super::config::{DailyReport, Notifications, SendTiming};
use super::route::{Clock, RETRY_MINUTES};
use super::{OwnerMessage, State as MessageState};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

/// A report that missed its time by more than this goes when the quiet hours
/// are over. Before that it is on time, and its time is the owner's choice.
const LATE_MINUTES: i64 = 30;
/// The furthest back one report looks, after days without one.
pub const LOOKS_BACK_DAYS: i64 = 7;

/// Where one day's report stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// The daily report was switched on: what the first one counts from.
    Started,
    /// It did not go, and is tried again.
    Waiting,
    /// Handed to its channel, and no answer yet.
    Sending,
    Sent,
    /// It went, and nobody said whether it arrived.
    Unconfirmed,
    Failed,
}

/// One day's report. What it said is not in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Row {
    pub day: NaiveDate,
    pub state: State,
    /// Everything up to here is in it; the next one goes on from here.
    pub until: DateTime<Utc>,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// How things stood that the next report says the changes of. Its
    /// writer's own; nothing here reads it.
    #[serde(default)]
    pub seen: serde_json::Value,
    /// Why the last try failed, as the channel reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// A report as it goes out.
#[derive(Clone, PartialEq, Eq)]
pub struct Letter {
    pub subject: String,
    pub text: String,
    pub html: String,
}

/// Sizes, never words, like an item.
impl std::fmt::Debug for Letter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Letter").field("text", &self.text.len()).field("html", &self.html.len()).finish()
    }
}

/// What became of the report before this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    /// It arrived, or there was none.
    Fine,
    Failed(NaiveDate),
    Unconfirmed(NaiveDate),
}

/// What there is to do about the report now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// There never was one: note how things stand, and send none. Somebody
    /// who switches it on at noon does not want this morning's.
    Start(NaiveDate),
    Write(NaiveDate),
}

/// `rows` is newest first.
pub fn step(daily: &DailyReport, config: &Notifications, rows: &[Row], now: DateTime<Utc>) -> Step {
    let clock = Clock::new(config);
    let (day, due) = clock.latest(daily.at.time(), now);
    match rows.first() {
        None => Step::Start(day),
        Some(last) if last.day < day => {
            let late = due + Duration::minutes(LATE_MINUTES) < now;
            if late && clock.is_quiet(now) { Step::Nothing } else { Step::Write(day) }
        }
        Some(last) if last.day == day && last.state == State::Waiting && again_at(last) <= now => Step::Write(day),
        Some(_) => Step::Nothing,
    }
}

fn again_at(row: &Row) -> DateTime<Utc> {
    match row.attempts as usize {
        0 => row.until,
        n => row.until + Duration::minutes(RETRY_MINUTES[(n - 1).min(RETRY_MINUTES.len() - 1)]),
    }
}

/// When the next report goes, as things stand.
pub fn next_at(daily: &DailyReport, config: &Notifications, rows: &[Row], now: DateTime<Utc>) -> DateTime<Utc> {
    match (step(daily, config, rows, now), rows.first()) {
        (Step::Write(_), _) => now,
        (_, Some(last)) if last.state == State::Waiting && again_at(last) > now => again_at(last),
        _ => Clock::new(config).next(daily.at.time(), now),
    }
}

/// Put right what a daemon that went down left in the newest row; whether
/// there was anything. `now` is between two sends, so nothing is under way.
pub fn put_right(last: &mut Row, daily: &DailyReport, config: &Notifications, now: DateTime<Utc>) -> bool {
    let (day, _) = Clock::new(config).latest(daily.at.time(), now);
    match last.state {
        State::Sending => {
            last.state = State::Unconfirmed;
            last.error = Some("Factory was stopped while it was being sent".into());
        }
        // Its day is over, and the next one is due.
        State::Waiting if last.day < day => last.state = State::Failed,
        _ => return false,
    }
    true
}

/// Whether the owner has it, as far as anybody knows: what comes after it is
/// news, and what was in it is not.
fn went(row: &Row) -> bool {
    matches!(row.state, State::Started | State::Sent | State::Unconfirmed)
}

/// What the report of `day` has to say of the ones before it, and where it
/// begins: after the last one that went.
pub fn since(rows: &[Row], day: NaiveDate, now: DateTime<Utc>) -> (DateTime<Utc>, Before) {
    let mut earlier = rows.iter().filter(|r| r.day < day).peekable();
    let before = match earlier.peek() {
        Some(r) if r.state == State::Failed => Before::Failed(r.day),
        Some(r) if r.state == State::Unconfirmed => Before::Unconfirmed(r.day),
        _ => Before::Fine,
    };
    let from = earlier.find(|r| went(r)).map_or(now - Duration::days(1), |r| r.until);
    (from.clamp(now - Duration::days(LOOKS_BACK_DAYS), now), before)
}

/// How things stood when the owner last heard of it.
pub fn seen(rows: &[Row], day: NaiveDate) -> serde_json::Value {
    let heard = rows.iter().find(|r| r.day < day && went(r));
    heard.map(|r| r.seen.clone()).unwrap_or_default()
}

/// The channel did not take it.
pub fn did_not_go(row: &mut Row, error: &str) {
    row.attempts += 1;
    row.error = Some(error.to_string());
    row.state = if row.attempts as usize > RETRY_MINUTES.len() { State::Failed } else { State::Waiting };
}

/// The block was changed: one that was given up is tried again.
pub fn try_again(row: &mut Row) -> bool {
    let given_up = row.state == State::Failed;
    if given_up {
        row.state = State::Waiting;
        row.attempts = 0;
    }
    given_up
}

/// Whether `message` waits for the daily report.
pub fn waits_for_it(message: &OwnerMessage, config: &Notifications) -> bool {
    message.state == MessageState::Waiting && message.is_open() && config.route(message.class).send == SendTiming::DailyReport
}

#[cfg(test)]
mod tests {
    use super::super::testing::at;
    use super::*;

    fn config(more: &str) -> Notifications {
        serde_yaml_ng::from_str(&format!(
            "timezone: Europe/Berlin\n{more}\nroutes: {{ question: {{ channel: phone }} }}\ndaily_report: {{ channel: mail, at: \"07:30\" }}"
        ))
        .unwrap()
    }

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn row(on: &str, state: State, until: &str) -> Row {
        Row { day: day(on), state, until: at(until), attempts: 0, channel: None, seen: on.into(), error: None }
    }

    fn what(config: &Notifications, rows: &[Row], now: &str) -> Step {
        step(config.daily_report.as_ref().unwrap(), config, rows, at(now))
    }

    #[test]
    fn it_goes_once_a_day_at_its_time_and_once_after_it_was_missed() {
        let c = config("");
        let mut rows = vec![row("2026-11-02", State::Sent, "2026-11-02T06:30:05Z")];
        assert_eq!(what(&c, &rows, "2026-11-02T06:31:00Z"), Step::Nothing);
        assert_eq!(what(&c, &rows, "2026-11-03T06:29:59Z"), Step::Nothing);
        assert_eq!(what(&c, &rows, "2026-11-03T06:30:00Z"), Step::Write(day("2026-11-03")));
        // Down for three days: one report, and the next at its time.
        assert_eq!(what(&c, &rows, "2026-11-05T14:00:00Z"), Step::Write(day("2026-11-05")));
        rows.insert(0, row("2026-11-05", State::Sent, "2026-11-05T14:00:00Z"));
        assert_eq!(what(&c, &rows, "2026-11-05T14:00:15Z"), Step::Nothing);
        assert_eq!(what(&c, &rows, "2026-11-06T06:30:00Z"), Step::Write(day("2026-11-06")));
        // Its time was moved to later on a day that had one.
        let evening = Notifications { daily_report: Some(DailyReport { channel: "mail".into(), at: "18:00".parse().unwrap() }), ..c };
        assert_eq!(what(&evening, &rows, "2026-11-05T17:00:00Z"), Step::Nothing);
    }

    #[test]
    fn it_goes_once_on_the_days_the_clock_changes() {
        for (at_time, from) in [("07:30", "2026-10-24"), ("02:30", "2026-10-24"), ("02:30", "2026-03-28")] {
            let c = Notifications { daily_report: Some(DailyReport { channel: "mail".into(), at: at_time.parse().unwrap() }), ..config("") };
            let mut now = at(&format!("{from}T12:00:00Z"));
            let mut rows = vec![row(from, State::Sent, &format!("{from}T12:00:00Z"))];
            let mut sent = Vec::new();
            for _ in 0..3 * 24 * 60 {
                now += Duration::minutes(1);
                if let Step::Write(today) = step(c.daily_report.as_ref().unwrap(), &c, &rows, now) {
                    rows.insert(0, Row { day: today, until: now, ..rows[0].clone() });
                    sent.push(now.with_timezone(&chrono_tz::Europe::Berlin).format("%d %H:%M").to_string());
                }
            }
            assert_eq!(sent.len(), 3, "{at_time} from {from}: {sent:?}");
            // 02:30 is not there on the last Sunday in March.
            let on_time = |s: &&String| s.ends_with(at_time) || (from == "2026-03-28" && *s == "29 03:00");
            assert_eq!(sent.iter().filter(on_time).count(), 3, "{sent:?}");
        }
    }

    #[test]
    fn the_first_one_waits_for_the_next_morning() {
        let c = config("");
        assert_eq!(what(&c, &[], "2026-11-02T11:00:00Z"), Step::Start(day("2026-11-02")));
        let started = [row("2026-11-02", State::Started, "2026-11-02T11:00:00Z")];
        assert_eq!(what(&c, &started, "2026-11-02T11:00:15Z"), Step::Nothing);
        assert_eq!(what(&c, &started, "2026-11-03T06:30:00Z"), Step::Write(day("2026-11-03")));
        // Switched on a minute before its time, it is that morning's.
        assert_eq!(what(&c, &[], "2026-11-02T06:29:00Z"), Step::Start(day("2026-11-01")));
    }

    #[test]
    fn a_failed_one_is_tried_again_and_given_up_and_the_next_says_so() {
        let c = config("");
        let mut today = row("2026-11-03", State::Sending, "2026-11-03T06:30:00Z");
        for (attempt, minutes) in RETRY_MINUTES.into_iter().enumerate() {
            did_not_go(&mut today, "no route to host");
            assert_eq!((today.state, today.attempts as usize), (State::Waiting, attempt + 1));
            let again = today.until + Duration::minutes(minutes);
            let rows = [today.clone()];
            let step = |now| step(c.daily_report.as_ref().unwrap(), &c, &rows, now);
            assert_eq!(step(again - Duration::seconds(1)), Step::Nothing);
            assert_eq!(step(again), Step::Write(today.day));
            assert_eq!(next_at(c.daily_report.as_ref().unwrap(), &c, &rows, again - Duration::seconds(1)), again);
            today = Row { state: State::Sending, until: again, ..today };
        }
        did_not_go(&mut today, "no route to host");
        assert_eq!(today.state, State::Failed);
        let rows = [today.clone(), row("2026-11-02", State::Sent, "2026-11-02T06:30:00Z")];
        assert_eq!(what(&c, &rows, "2026-11-03T20:00:00Z"), Step::Nothing);
        let next = day("2026-11-04");
        let now = at("2026-11-04T06:30:00Z");
        assert_eq!(since(&rows, next, now), (at("2026-11-02T06:30:00Z"), Before::Failed(day("2026-11-03"))), "it goes back to the last that went");
        assert_eq!(seen(&rows, next), serde_json::json!("2026-11-02"));
        // The owner changed the block: now.
        assert!(try_again(&mut today) && !try_again(&mut today));
        assert_eq!(what(&c, &[today], "2026-11-03T20:00:00Z"), Step::Write(day("2026-11-03")));
    }

    #[test]
    fn one_that_was_under_way_when_the_daemon_went_down_is_not_sent_again() {
        let c = config("");
        let daily = c.daily_report.as_ref().unwrap();
        let mut today = row("2026-11-03", State::Sending, "2026-11-03T06:30:00Z");
        assert_eq!(what(&c, &[today.clone()], "2026-11-03T06:31:00Z"), Step::Nothing);
        assert!(put_right(&mut today, daily, &c, at("2026-11-03T06:31:00Z")));
        assert!(!put_right(&mut today, daily, &c, at("2026-11-03T06:31:00Z")));
        assert_eq!(what(&c, &[today.clone()], "2026-11-03T20:00:00Z"), Step::Nothing);
        let next = since(&[today], day("2026-11-04"), at("2026-11-04T06:30:00Z"));
        assert_eq!(next, (at("2026-11-03T06:30:00Z"), Before::Unconfirmed(day("2026-11-03"))));

        // Down between two tries, and up again the next day.
        let mut waiting = Row { state: State::Waiting, attempts: 1, ..row("2026-11-03", State::Waiting, "2026-11-03T06:30:00Z") };
        assert!(!put_right(&mut waiting, daily, &c, at("2026-11-03T06:31:00Z")));
        assert!(put_right(&mut waiting, daily, &c, at("2026-11-04T06:31:00Z")) && waiting.state == State::Failed);
    }

    #[test]
    fn a_missed_one_does_not_go_at_night_and_one_at_its_time_does() {
        let quiet = config("quiet_hours: { from: \"21:00\", until: \"08:00\" }");
        let rows = [row("2026-11-01", State::Sent, "2026-11-01T06:30:00Z")];
        assert_eq!(what(&quiet, &rows, "2026-11-02T06:30:10Z"), Step::Write(day("2026-11-02")), "07:30 is what was asked for");
        assert_eq!(what(&quiet, &rows, "2026-11-02T23:00:00Z"), Step::Nothing);
        assert_eq!(what(&quiet, &rows, "2026-11-03T06:30:00Z"), Step::Write(day("2026-11-03")));
        assert_eq!(what(&quiet, &rows, "2026-11-02T12:00:00Z"), Step::Write(day("2026-11-02")));
    }

    #[test]
    fn it_looks_back_to_the_last_one_and_not_further_than_a_week() {
        let now = at("2026-11-20T06:30:00Z");
        assert_eq!(since(&[], day("2026-11-20"), now), (now - Duration::days(1), Before::Fine));
        let long_ago = [row("2026-11-02", State::Sent, "2026-11-02T06:30:00Z")];
        assert_eq!(since(&long_ago, day("2026-11-20"), now).0, now - Duration::days(7));
    }
}
