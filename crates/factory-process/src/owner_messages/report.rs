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
//!
//! A channel with a bridge only takes a report into its queue, and says
//! later what became of it ([`State::Queued`], [`follow`]). Until then it has
//! not gone, and no second one is written: it goes, or it is taken back, and
//! the next one says that it did not arrive.

use super::config::{DailyReport, Notifications, SendTiming};
use super::route::{Clock, RETRY_MINUTES};
use super::{Class, Outcome, OwnerMessage, State as MessageState};
use crate::operations::ExceptionKind;
use chrono::{DateTime, Duration, NaiveDate, Utc};
use factory_kernel::{ChannelDelivery, DeliveryState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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
    /// In the queue of its channel's bridge, which has not said that it went.
    Queued,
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
    /// What its channel's queue calls it, for as long as the bridge may say
    /// more about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// The messages in it while that is so: their digests by their ids. They
    /// wait until it has arrived.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub carries: BTreeMap<String, String>,
}

impl Row {
    pub fn new(day: NaiveDate, state: State, until: DateTime<Utc>, seen: serde_json::Value) -> Self {
        Self { day, state, until, attempts: 0, channel: None, seen, error: None, delivery: None, carries: BTreeMap::new() }
    }

    /// Whether `message`, as it is now, is in a report that is under way.
    pub fn has(&self, message: &OwnerMessage) -> bool {
        self.carries.get(&message.id) == Some(&message.digest)
    }

    /// It arrived, or its bridge has nothing more to say about it.
    pub fn settle(&mut self) {
        self.delivery = None;
        self.carries.clear();
    }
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
    let by_night = due + Duration::minutes(LATE_MINUTES) < now && clock.is_quiet(now);
    match rows.first() {
        None => Step::Start(day),
        // One that may still go: two could arrive.
        Some(last) if matches!(last.state, State::Sending | State::Queued) => Step::Nothing,
        Some(last) if last.day < day && !by_night => Step::Write(day),
        // An hour after it went a bridge may say that it did not arrive.
        Some(last) if last.day == day && last.state == State::Waiting && again_at(last) <= now && !by_night => Step::Write(day),
        Some(_) => Step::Nothing,
    }
}

/// Whether the day of `last` is over: the next report is due.
pub fn is_over(last: &Row, daily: &DailyReport, config: &Notifications, now: DateTime<Utc>) -> bool {
    last.day < Clock::new(config).latest(daily.at.time(), now).0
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
    match last.state {
        State::Sending => {
            last.state = State::Unconfirmed;
            last.error = Some("Factory was stopped while it was being sent".into());
        }
        // Its day is over, and the next one is due.
        State::Waiting if is_over(last, daily, config, now) => last.state = State::Failed,
        _ => return false,
    }
    true
}

/// What a bridge said of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heard {
    Nothing,
    /// The app took it.
    Went,
    /// It is on the owner's device.
    Arrived,
    /// It did not go or did not arrive, or nobody knows.
    Lost,
}

/// Write down in `row` what its channel's queue says of it. `None` is a queue
/// that has forgotten it, after weeks.
pub fn follow(row: &mut Row, delivery: Option<&ChannelDelivery>) -> Heard {
    let Some(delivery) = delivery else {
        if row.state != State::Queued {
            return Heard::Nothing;
        }
        (row.state, row.error) = (State::Unconfirmed, Some("nothing is known of it any more".into()));
        row.settle();
        return Heard::Lost;
    };
    match delivery.state {
        DeliveryState::Queued => Heard::Nothing,
        DeliveryState::Sent if row.state == State::Sent => Heard::Nothing,
        DeliveryState::Sent => {
            row.state = State::Sent;
            Heard::Went
        }
        DeliveryState::Delivered | DeliveryState::Read => {
            row.state = State::Sent;
            Heard::Arrived
        }
        DeliveryState::Failed => {
            let why = delivery.error.as_deref().unwrap_or("the bridge did not say why");
            match delivery.may_have_gone {
                // Sent again it could arrive twice.
                true => (row.state, row.error) = (State::Unconfirmed, Some(format!("{why}, and the bridge had had it in its hands"))),
                false => did_not_go(row, why),
            }
            row.settle();
            Heard::Lost
        }
    }
}

/// Whether the owner has it, as far as anybody knows: what comes after it is
/// news, and what was in it is not. One in a bridge's queue will have gone
/// when the next one is written, or it will have been taken back.
fn went(row: &Row) -> bool {
    matches!(row.state, State::Started | State::Queued | State::Sent | State::Unconfirmed)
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
    message.state == MessageState::Waiting && message.is_open() && !message.is_dealt_with() && config.route(message.class).send == SendTiming::DailyReport
}

/// Whether `message` needs the owner now: by its class, or because the
/// manager left it to them. What the manager still has does not yet, and what
/// either of them has dealt with does not any more, though its source may go
/// on reporting it.
pub fn needs_the_owner(message: &OwnerMessage) -> bool {
    let is_left_to_them = matches!(message.outcome(), Some(Outcome::Escalated { .. }));
    message.is_open()
        && message.state != MessageState::WithManager
        && !message.is_dealt_with()
        && (matches!(message.class, Class::Urgent | Class::Question) || is_left_to_them)
}

/// Who said what is to become of a run that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DealtWith {
    ByManager,
    ByOwner,
}

/// The run whose failure `message` reports, when somebody has dealt with it.
/// That it failed stays true, so its source goes on reporting it.
pub fn failure_dealt_with(message: &OwnerMessage) -> Option<(String, DealtWith)> {
    if message.item.kind != ExceptionKind::FailedExhausted.as_str() || !message.is_dealt_with() {
        return None;
    }
    let by = if message.state == MessageState::Answered { DealtWith::ByOwner } else { DealtWith::ByManager };
    Some((message.item.run_id.clone()?, by))
}

#[cfg(test)]
mod tests {
    use super::super::testing::{at, item};
    use super::super::Undecided;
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
        Row::new(day(on), state, at(until), on.into())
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
    fn says(state: DeliveryState) -> ChannelDelivery {
        let failed = state == DeliveryState::Failed;
        ChannelDelivery {
            id: "d1".into(),
            channel: "mac".into(),
            state,
            queued_at: at("2026-11-03T06:30:00Z"),
            at: at("2026-11-03T06:31:00Z"),
            channel_id: None,
            error: failed.then(|| "exit status 1".into()),
            may_have_gone: false,
        }
    }

    fn queued(on: &str) -> Row {
        let carries = BTreeMap::from([("m1".to_string(), "digest".to_string())]);
        Row { delivery: Some("d1".into()), carries, channel: Some("mac".into()), ..row(on, State::Queued, &format!("{on}T06:30:00Z")) }
    }

    #[test]
    fn one_in_a_bridges_queue_has_not_gone_and_no_other_is_written_beside_it() {
        let c = config("");
        let mut today = queued("2026-11-03");
        for now in ["2026-11-03T06:31:00Z", "2026-11-04T06:30:00Z", "2026-11-09T12:00:00Z"] {
            assert_eq!(what(&c, &[today.clone()], now), Step::Nothing, "{now}");
        }
        let daily = c.daily_report.as_ref().unwrap();
        assert!(!is_over(&today, daily, &c, at("2026-11-04T06:29:00Z")) && is_over(&today, daily, &c, at("2026-11-04T06:30:00Z")));
        assert_eq!(next_at(daily, &c, &[today.clone()], at("2026-11-03T06:31:00Z")), at("2026-11-04T06:30:00Z"));

        assert_eq!((follow(&mut today, Some(&says(DeliveryState::Queued))), today.state), (Heard::Nothing, State::Queued));
        assert_eq!((follow(&mut today, Some(&says(DeliveryState::Sent))), today.state), (Heard::Went, State::Sent));
        assert_eq!(follow(&mut today, Some(&says(DeliveryState::Sent))), Heard::Nothing);
        assert!(today.delivery.is_some() && !today.carries.is_empty(), "the phone may still say that it has it, or not");
        assert_eq!((follow(&mut today, Some(&says(DeliveryState::Read))), today.state), (Heard::Arrived, State::Sent));
        assert_eq!(what(&c, &[today], "2026-11-04T06:30:00Z"), Step::Write(day("2026-11-04")));
    }

    #[test]
    fn one_a_bridge_lost_is_tried_again_and_one_it_may_have_sent_is_not() {
        let c = config("quiet_hours: { from: \"21:00\", until: \"07:00\" }");
        for mut today in [queued("2026-11-03"), Row { state: State::Sent, ..queued("2026-11-03") }] {
            assert_eq!(follow(&mut today, Some(&says(DeliveryState::Failed))), Heard::Lost);
            assert_eq!((today.state, today.attempts, today.delivery.as_ref(), today.carries.len()), (State::Waiting, 1, None, 0));
            assert_eq!(what(&c, &[today.clone()], "2026-11-03T06:31:00Z"), Step::Write(day("2026-11-03")));
            // It took the app until the night to say so.
            assert_eq!(what(&c, &[today], "2026-11-03T22:00:00Z"), Step::Nothing);
        }
        let mut today = queued("2026-11-03");
        assert_eq!(follow(&mut today, Some(&ChannelDelivery { may_have_gone: true, ..says(DeliveryState::Failed) })), Heard::Lost);
        assert_eq!((today.state, what(&c, &[today.clone()], "2026-11-03T12:00:00Z")), (State::Unconfirmed, Step::Nothing));
        assert_eq!(since(&[today], day("2026-11-04"), at("2026-11-04T06:30:00Z")).1, Before::Unconfirmed(day("2026-11-03")));

        // Weeks later the queue has no trace of it, and the next one goes.
        let mut forgotten = queued("2026-11-03");
        assert_eq!((follow(&mut forgotten, None), forgotten.state), (Heard::Lost, State::Unconfirmed));
        assert_eq!(what(&c, &[forgotten], "2026-12-24T06:30:00Z"), Step::Write(day("2026-12-24")));
        let mut went = Row { state: State::Sent, ..queued("2026-11-03") };
        assert_eq!((follow(&mut went, None), went.state), (Heard::Nothing, State::Sent));
    }

    /// A row that an earlier version wrote, and what one says of its messages.
    /// Whose a message is, with the manager before the owner.
    #[test]
    fn what_the_manager_has_or_settled_is_neither_for_the_report_nor_what_needs_the_owner() {
        let c = config("");
        let now = at("2026-11-02T09:00:00Z");
        let whose = |m: &OwnerMessage| (waits_for_it(m, &c), needs_the_owner(m));
        let new = |class| OwnerMessage::new(item("aging:r1", class), class, now);
        let with_manager = |class| {
            let mut m = new(class);
            m.give_to_manager(now);
            m
        };
        let after = |class, outcome| {
            let mut m = with_manager(class);
            m.end_turn(outcome, now);
            m
        };
        let settled = || Outcome::Settled { at: now, reason: "it went through".into() };
        let escalated = || Outcome::Escalated { at: now, handover: Default::default() };
        let undecided = || Outcome::Undecided { at: now, because: Undecided::TimeUp };
        let (report, update, question, urgent) = (Class::Report, Class::Update, Class::Question, Class::Urgent);
        assert_eq!([report, update, question, urgent].map(|class| whose(&new(class))), [(true, false), (false, false), (false, true), (false, true)]);
        assert_eq!([report, question, urgent].map(|class| whose(&with_manager(class))), [(false, false), (false, false), (false, true)], "the urgent is both's");
        assert_eq!([report, question, urgent].map(|class| whose(&after(class, settled()))), [(false, false); 3]);
        assert_eq!([report, update, question].map(|class| whose(&after(class, escalated()))), [(true, true), (false, true), (false, true)], "the manager says that only they can decide");
        assert_eq!([report, update, question].map(|class| whose(&after(class, undecided()))), [(true, false), (false, false), (false, true)]);
        // A rule made it a matter for the report after it was settled.
        assert_eq!(whose(&OwnerMessage { class: report, ..after(urgent, settled()) }), (false, false));
        assert_eq!(whose(&OwnerMessage { state: MessageState::Answered, ..after(question, escalated()) }), (false, false));
    }

    #[test]
    fn a_failure_is_dealt_with_by_whoever_said_what_becomes_of_it() {
        let now = at("2026-11-02T09:00:00Z");
        let mut failed = OwnerMessage::new(item("failed_exhausted:r1", Class::Question), Class::Question, now);
        (failed.item.kind, failed.item.run_id) = ("failed_exhausted".into(), Some("r1".into()));
        assert_eq!(failure_dealt_with(&failed), None);
        let mut settled = failed.clone();
        settled.give_to_manager(now);
        assert_eq!(failure_dealt_with(&settled), None, "it has not said anything");
        settled.end_turn(Outcome::Settled { at: now, reason: "the service was away".into() }, now);
        assert_eq!(failure_dealt_with(&settled), Some(("r1".into(), DealtWith::ByManager)));
        let answered = OwnerMessage { state: MessageState::Answered, ..failed.clone() };
        assert_eq!(failure_dealt_with(&answered), Some(("r1".into(), DealtWith::ByOwner)));
        // What the run asked before it failed says nothing about its failure.
        let mut asked = answered;
        asked.item.kind = "blocked".into();
        assert_eq!(failure_dealt_with(&asked), None);
    }

    #[test]
    fn a_row_keeps_no_words_and_an_older_one_is_read() {
        let old: Row = serde_json::from_str(r#"{"day":"2026-11-03","state":"sent","until":"2026-11-03T06:30:00Z","seen":{}}"#).unwrap();
        assert_eq!(old.delivery, None);
        let text = serde_json::to_string(&queued("2026-11-03")).unwrap();
        assert!(text.contains(r#""carries":{"m1":"digest"}"#), "{text}");
        assert_eq!(serde_json::from_str::<Row>(&text).unwrap(), queued("2026-11-03"));
    }
}
