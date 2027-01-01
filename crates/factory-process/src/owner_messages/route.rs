//! Which class an item has, when its message is due, and which messages go
//! together (`#463`). Pure: the time is an argument, and every answer is
//! worked out from the message and the configuration in effect now, so a
//! route changed at noon is the route used at noon.

use super::config::{ClockTime, Notifications, Quiet, QuietHours, Route, Rule, SendTiming};
use super::render::{fits_a_list, LIST_TEXTS};
use super::{Class, OwnerItem, OwnerMessage, State, SOURCE_NOTIFY};
use chrono::{DateTime, Days, Duration, LocalResult, NaiveDate, NaiveTime, TimeZone, Utc};
use chrono_tz::Tz;
use crate::operations::ExceptionKind;
use std::collections::BTreeMap;

/// How long a failed send waits before each further try. After the last it
/// is given up, and the message is `Failed`.
pub const RETRY_MINUTES: [i64; 3] = [1, 5, 15];

// =================================================================== class

/// The class of each kind the attention queue can hold, before the owner's
/// rules. No wildcard: a new kind does not compile until somebody has said
/// how soon the owner should hear of it.
pub fn class_of(kind: ExceptionKind) -> Class {
    match kind {
        // Work stands still until somebody decides.
        ExceptionKind::Blocked
        | ExceptionKind::FailedExhausted
        | ExceptionKind::HarnessUnhealthy
        | ExceptionKind::SandboxNotReady
        | ExceptionKind::CredentialExpiring => Class::Question,
        ExceptionKind::LivenessLost
        | ExceptionKind::SuspectedStuck
        | ExceptionKind::ScheduleLate
        | ExceptionKind::ScheduleMissed
        | ExceptionKind::SandboxImageStale => Class::Update,
        ExceptionKind::Aging | ExceptionKind::TriggeredSignpost => Class::Report,
    }
}

/// An item's class after the rules: the first that matches, or its own.
/// `lineage` is the item's scope with every scope above it.
pub fn class_for(item: &OwnerItem, rules: &[Rule], lineage: &[String]) -> Class {
    rules
        .iter()
        .find(|rule| {
            let m = &rule.matches;
            m.kind.as_ref().is_none_or(|k| *k == item.kind)
                && m.source.as_ref().is_none_or(|s| *s == item.source)
                && m.scope.as_ref().is_none_or(|s| lineage.contains(s))
        })
        .map_or(item.class, |rule| rule.class)
}

// ==================================================================== time

/// The wall clock the block is written in.
pub struct Clock {
    tz: Tz,
    quiet: Option<QuietHours>,
}

impl Clock {
    pub fn new(config: &Notifications) -> Self {
        // `Notifications::check` refused a zone nobody knows; a file edited
        // behind the daemon's back is read in UTC rather than not at all.
        let tz = factory_kernel::schedule_grid::timezone(config.timezone()).unwrap_or(Tz::UTC);
        Self { tz, quiet: config.quiet_hours }
    }

    /// The moment `date` shows `time`. A time the clock jumps over in spring
    /// is the first minute after the jump; one it shows twice in autumn is
    /// the first of the two -- what a cron schedule does here too.
    fn moment(&self, date: NaiveDate, time: NaiveTime) -> DateTime<Utc> {
        let wall = date.and_time(time);
        for minutes in 0..=24 * 60 {
            match self.tz.from_local_datetime(&(wall + Duration::minutes(minutes))) {
                LocalResult::Single(at) | LocalResult::Ambiguous(at, _) => return at.with_timezone(&Utc),
                LocalResult::None => {}
            }
        }
        Utc.from_utc_datetime(&wall)
    }

    /// The first moment after `after` whose wall clock shows `time`.
    pub(super) fn next(&self, time: NaiveTime, after: DateTime<Utc>) -> DateTime<Utc> {
        let today = after.with_timezone(&self.tz).date_naive();
        (0..4)
            .filter_map(|n| today.checked_add_days(Days::new(n)))
            .map(|day| self.moment(day, time))
            .find(|at| *at > after)
            .unwrap_or(after)
    }

    /// The last moment, not after `now`, whose wall clock shows `time`, and
    /// the date it shows with it.
    pub(super) fn latest(&self, time: NaiveTime, now: DateTime<Utc>) -> (NaiveDate, DateTime<Utc>) {
        let today = now.with_timezone(&self.tz).date_naive();
        (0..4)
            .filter_map(|n| today.checked_sub_days(Days::new(n)))
            .map(|day| (day, self.moment(day, time)))
            .find(|(_, at)| *at <= now)
            .unwrap_or((today, now))
    }

    pub(super) fn is_quiet(&self, at: DateTime<Utc>) -> bool {
        let Some(QuietHours { from, until }) = self.quiet else { return false };
        let (from, until, shown) = (from.time(), until.time(), at.with_timezone(&self.tz).time());
        if from < until { from <= shown && shown < until } else { shown >= from || shown < until }
    }

    /// `at`, or the end of the quiet hours it falls in.
    fn awake(&self, at: DateTime<Utc>, route: &Route) -> DateTime<Utc> {
        match self.quiet {
            Some(quiet) if route.quiet_hours == Quiet::Respect && self.is_quiet(at) => self.next(quiet.until.time(), at),
            _ => at,
        }
    }

    /// The first of a route's times after `from`, or `from` itself for one
    /// that sends at once. `None` with the daily report, which the outbox
    /// does not send.
    fn slot(&self, send: &SendTiming, from: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let next = |times: &[NaiveTime]| times.iter().map(|t| self.next(*t, from)).min();
        match send {
            SendTiming::Now => Some(from),
            SendTiming::DailyReport => None,
            SendTiming::At(times) => next(&times.iter().map(|t| t.time()).collect::<Vec<_>>()),
            // Counted from midnight, so "every 4 hours" is 00:00, 04:00,
            // 08:00 ... on every day and after every restart.
            SendTiming::Every(every) => {
                let step = (every.seconds() / 60).clamp(1, 24 * 60) as usize;
                let times = (0..24 * 60).step_by(step).filter_map(|m| ClockTime::from_minutes(m)).map(ClockTime::time);
                next(&times.collect::<Vec<_>>())
            }
        }
    }
}

/// When something of `message` goes out next. In the past when it is overdue
/// -- a bundle time the daemon was not running for is made up once -- and
/// never inside quiet hours its route respects, not even then.
pub fn next_due(message: &OwnerMessage, config: &Notifications, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if !message.is_open() || message.state == State::WithManager {
        return None;
    }
    let route = config.route(message.class);
    let clock = Clock::new(config);
    let due = if message.attempts > 0 {
        let wait = RETRY_MINUTES[(message.attempts as usize - 1).min(RETRY_MINUTES.len() - 1)];
        message.tried_at.unwrap_or(message.created_at) + Duration::minutes(wait)
    } else if message.rounds == 0 {
        clock.slot(&route.send, message.created_at)?
    } else {
        // A reminder: only while nobody has read or answered it, and only
        // as many as the route allows.
        let repeat = route.repeat.as_ref()?;
        if matches!(message.state, State::Read | State::Answered) || message.rounds > repeat.max {
            return None;
        }
        let again = message.tried_at? + Duration::seconds(repeat.every.seconds().min(i64::MAX as u64 / 2_000) as i64);
        clock.slot(&route.send, again)?
    };
    let due = clock.awake(due, &route);
    // Overdue, and it is quiet now: it waits like everything else.
    if due <= now { Some(if clock.is_quiet(now) { clock.awake(now, &route).max(due) } else { due }) } else { Some(due) }
}

// =============================================================== what goes

/// How a batch is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// One message, in full.
    Single,
    /// Several, a title and a link each.
    List,
}

/// What goes out as one send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub channel: String,
    pub fallback: Option<String>,
    pub shape: Shape,
    /// Oldest first, urgent ones before the rest.
    pub ids: Vec<String>,
}

/// The sends due at `now`. One route's bundle is one send; what goes at once
/// goes one by one, until there is more of it on one channel than the burst
/// allows. A question that offers options always goes alone: its buttons
/// answer one question.
pub fn batches(messages: &[OwnerMessage], config: &Notifications, now: DateTime<Utc>) -> Vec<Batch> {
    let mut due: Vec<&OwnerMessage> =
        messages.iter().filter(|m| next_due(m, config, now).is_some_and(|at| at <= now)).collect();
    due.sort_by(|a, b| (a.class, a.created_at, &a.id).cmp(&(b.class, b.created_at, &b.id)));

    let mut alone = Vec::new();
    // By where they go; a bundled class is a group of its own.
    let mut groups: BTreeMap<(Option<Class>, String, Option<String>), Vec<&OwnerMessage>> = BTreeMap::new();
    for message in due {
        let route = config.route(message.class);
        if message.item.choice.is_some() {
            alone.push((message, route));
            continue;
        }
        let bundle = (route.send != SendTiming::Now).then_some(message.class);
        groups.entry((bundle, route.channel, route.fallback)).or_default().push(message);
    }

    let single = |message: &OwnerMessage, channel: &str, fallback: &Option<String>| Batch {
        channel: channel.to_string(),
        fallback: fallback.clone(),
        shape: Shape::Single,
        ids: vec![message.id.clone()],
    };
    let mut out: Vec<Batch> = alone.iter().map(|(m, route)| single(m, &route.channel, &route.fallback)).collect();
    for ((bundle, channel, fallback), members) in groups {
        let (members, long): (Vec<_>, Vec<_>) = members.into_iter().partition(|m| fits_a_list(&m.item));
        out.extend(long.iter().map(|m| single(m, &channel, &fallback)));
        let together = match bundle {
            Some(_) => members.len() > 1,
            None => members.len() > config.burst().max(1),
        };
        if together {
            let list = |part: Vec<&OwnerMessage>| Batch {
                channel: channel.clone(),
                fallback: fallback.clone(),
                shape: if part.len() > 1 { Shape::List } else { Shape::Single },
                ids: part.iter().map(|m| m.id.clone()).collect(),
            };
            out.extend(parts(members).into_iter().map(list));
        } else {
            out.extend(members.iter().map(|m| single(m, &channel, &fallback)));
        }
    }
    out
}

/// `members` cut where a list would hold more texts than it can show whole:
/// one with a source behind it may be counted as "and more", a text from
/// `factory notify owner` may not.
fn parts(members: Vec<&OwnerMessage>) -> Vec<Vec<&OwnerMessage>> {
    let mut parts = vec![Vec::new()];
    let mut texts = 0;
    for message in members {
        let text = message.item.source == SOURCE_NOTIFY;
        if text && texts == LIST_TEXTS {
            parts.push(Vec::new());
            texts = 0;
        }
        texts += usize::from(text);
        parts.last_mut().expect("there is always one").push(message);
    }
    parts
}

/// The next bundle of every class that is bundled: when, where, and the
/// messages that would be in it if it went as things stand.
pub struct NextBundle {
    pub class: Class,
    pub at: DateTime<Utc>,
    pub channel: String,
    pub ids: Vec<String>,
}

pub fn next_bundles(messages: &[OwnerMessage], config: &Notifications, now: DateTime<Utc>) -> Vec<NextBundle> {
    let clock = Clock::new(config);
    Class::ALL
        .into_iter()
        .filter_map(|class| {
            let route = config.route(class);
            if route.send == SendTiming::Now {
                return None;
            }
            let at = clock.awake(clock.slot(&route.send, now)?, &route);
            let mut waiting: Vec<&OwnerMessage> = messages
                .iter()
                .filter(|m| m.class == class && next_due(m, config, now).is_some_and(|due| due <= at))
                .collect();
            waiting.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
            Some(NextBundle { class, at, channel: route.channel, ids: waiting.iter().map(|m| m.id.clone()).collect() })
        })
        .collect()
}

/// What names one send: the channel, and which send of which messages it is.
/// The same send tried again -- by a daemon that went down before it could
/// write that the first try went -- has the same id, and the channel's own
/// repeat check then drops it; a reminder has another.
pub fn send_id(channel: &str, members: &[&OwnerMessage]) -> String {
    let mut named = channel.to_string();
    for message in members {
        named.push_str(&format!("\u{0}{}:{}", message.id, message.rounds));
    }
    super::sha256_hex(named.as_bytes())[..32].to_string()
}

// ============================================================ what it does

/// The send went out on `channel`; `told` when it carried the message's own
/// words and not only that something is waiting.
pub fn went(message: &mut OwnerMessage, channel: &str, told: bool, now: DateTime<Utc>) {
    message.state = State::Sent;
    message.sends += 1;
    message.rounds += 1;
    message.attempts = 0;
    message.tried_at = Some(now);
    message.last_sent_at = Some(now);
    message.channel = Some(channel.to_string());
    message.error = None;
    // Nobody can be asked whether it still holds: having arrived is all it
    // was for. One whose words could not go along stays, to be read in
    // Factory, which is the only place that has them.
    if message.item.source == SOURCE_NOTIFY && told {
        message.settle(State::Settled, "delivered", now);
    }
}

/// Neither the channel nor its fallback took it.
pub fn did_not_go(message: &mut OwnerMessage, error: &str, now: DateTime<Utc>) {
    message.tried_at = Some(now);
    message.error = Some(error.to_string());
    message.attempts += 1;
    if message.attempts as usize > RETRY_MINUTES.len() {
        // Given up. Where the route repeats, the next reminder is the next
        // try; otherwise it stays in the list as failed.
        message.attempts = 0;
        message.rounds += 1;
        message.state = State::Failed;
    }
}

/// The routes were changed: what never arrived is tried again from the
/// start, now that there may be a channel that works.
pub fn try_again(message: &mut OwnerMessage) -> bool {
    if !message.is_open() || message.sends > 0 || (message.attempts == 0 && message.state != State::Failed) {
        return false;
    }
    message.state = State::Waiting;
    message.attempts = 0;
    message.rounds = 0;
    true
}

#[cfg(test)]
mod tests {
    use super::super::testing::{at, item};
    use super::*;

    fn config(yaml: &str) -> Notifications {
        let config: Notifications = serde_yaml_ng::from_str(yaml).unwrap();
        config.check(&["phone", "mail"], &["demo", "private"]).unwrap();
        config
    }

    /// Berlin, quiet from 21:00 to 08:00, as on the issue's instance.
    fn berlin(routes: &str) -> Notifications {
        config(&format!(
            "timezone: Europe/Berlin\nquiet_hours: {{ from: \"21:00\", until: \"08:00\" }}\nroutes: {{ question: {{ channel: phone }}{routes} }}"
        ))
    }

    fn message(key: &str, class: Class, created: &str) -> OwnerMessage {
        let mut message = OwnerMessage::new(item(key, class), class, at(created));
        message.id = key.to_string();
        message
    }

    #[test]
    fn every_kind_of_attention_item_has_the_class_the_issue_gives_it() {
        let of = |class: Class| -> Vec<&str> {
            ExceptionKind::ALL.iter().filter(|k| class_of(**k) == class).map(|k| k.as_str()).collect()
        };
        assert!(of(Class::Urgent).is_empty());
        assert_eq!(of(Class::Question), ["blocked", "failed_exhausted", "harness_unhealthy", "sandbox_not_ready", "credential_expiring"]);
        assert_eq!(of(Class::Update), ["suspected_stuck", "schedule_late", "schedule_missed", "liveness_lost", "sandbox_image_stale"]);
        assert_eq!(of(Class::Report), ["aging", "triggered_signpost"]);
    }

    /// `ExceptionKind::ALL` is written by hand; this is what fails when a
    /// kind is added to the enum and not to it.
    #[test]
    fn the_list_of_kinds_is_the_whole_enum() {
        fn place(kind: ExceptionKind) -> usize {
            match kind {
                ExceptionKind::Blocked => 0,
                ExceptionKind::SuspectedStuck => 1,
                ExceptionKind::FailedExhausted => 2,
                ExceptionKind::Aging => 3,
                ExceptionKind::ScheduleLate => 4,
                ExceptionKind::ScheduleMissed => 5,
                ExceptionKind::LivenessLost => 6,
                ExceptionKind::TriggeredSignpost => 7,
                ExceptionKind::HarnessUnhealthy => 8,
                ExceptionKind::SandboxNotReady => 9,
                ExceptionKind::SandboxImageStale => 10,
                ExceptionKind::CredentialExpiring => 11,
            }
        }
        for (n, kind) in ExceptionKind::ALL.into_iter().enumerate() {
            assert_eq!(place(kind), n);
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str(), "the name a rule matches is the one on the wire");
        }
    }

    #[test]
    fn the_first_rule_that_matches_wins_and_a_scope_covers_what_is_nested_below_it() {
        let config = config(
            "routes: { question: { channel: phone } }\nrules:\n\
             - { match: { kind: failed_exhausted, scope: private }, class: urgent }\n\
             - { match: { kind: failed_exhausted }, class: update }\n\
             - { match: { source: operations }, class: report }\n",
        );
        let own = |scope: &str, above: &[&str]| {
            let mut i = item("failed_exhausted:r1", Class::Question);
            i.scope = Some(scope.into());
            let lineage: Vec<String> = std::iter::once(scope).chain(above.iter().copied()).map(str::to_string).collect();
            class_for(&i, &config.rules, &lineage)
        };
        assert_eq!(own("private", &[]), Class::Urgent);
        assert_eq!(own("private-notes", &["private"]), Class::Urgent, "nested below it");
        assert_eq!(own("private-notes", &[]), Class::Update, "a name that only begins alike is another scope");
        let mut other = item("aging:r1", Class::Report);
        other.kind = "suspected_stuck".into();
        other.class = Class::Update;
        assert_eq!(class_for(&other, &config.rules, &[]), Class::Report, "by its source");
        other.source = "dates".into();
        assert_eq!(class_for(&other, &config.rules, &[]), Class::Update, "no rule: its own class");
    }

    #[test]
    fn at_night_an_urgent_message_goes_and_a_question_waits_until_eight() {
        let config = berlin("");
        // 23:00 in Berlin, which is 22:00 UTC in November.
        let now = at("2026-11-02T22:00:00Z");
        let messages = [message("u", Class::Urgent, "2026-11-02T22:00:00Z"), message("q", Class::Question, "2026-11-02T22:00:00Z")];
        let sent: Vec<_> = batches(&messages, &config, now).into_iter().flat_map(|b| b.ids).collect();
        assert_eq!(sent, ["u"]);
        assert_eq!(next_due(&messages[1], &config, now), Some(at("2026-11-03T07:00:00Z")), "08:00 in Berlin");
        assert!(batches(&messages[1..], &config, at("2026-11-03T06:59:59Z")).is_empty());
        assert_eq!(batches(&messages[1..], &config, at("2026-11-03T07:00:00Z")).len(), 1);
        // One that was due before the quiet hours and could not go then does
        // not go in the middle of them either.
        let late = message("late", Class::Question, "2026-11-02T14:00:00Z");
        assert!(batches(std::slice::from_ref(&late), &config, now).is_empty());
        assert_eq!(next_due(&late, &config, now), Some(at("2026-11-03T07:00:00Z")));
    }

    #[test]
    fn quiet_hours_end_by_the_wall_clock_on_the_nights_it_changes() {
        let config = berlin("");
        // Spring: the clock goes from 02:00 to 03:00 on 2027-03-28, so eight
        // o'clock is 06:00 UTC and no longer 07:00.
        let spring = message("q", Class::Question, "2027-03-27T22:00:00Z");
        assert_eq!(next_due(&spring, &config, at("2027-03-27T22:00:00Z")), Some(at("2027-03-28T06:00:00Z")));
        // Autumn: back from 03:00 to 02:00 on 2026-10-25, from 06:00 UTC to 07:00.
        let autumn = message("q", Class::Question, "2026-10-24T21:00:00Z");
        assert_eq!(next_due(&autumn, &config, at("2026-10-24T21:00:00Z")), Some(at("2026-10-25T07:00:00Z")));
    }

    #[test]
    fn a_bundle_time_follows_the_wall_clock_too_and_one_the_clock_jumps_over_is_the_minute_after() {
        let at_times = |times: &str| config(&format!("timezone: Europe/Berlin\nroutes: {{ question: {{ channel: phone }}, update: {{ channel: phone, send: {{ at: [{times}] }} }} }}"));
        let due = |config: &Notifications, created: &str| next_due(&message("m", Class::Update, created), config, at(created)).unwrap();
        let noon = at_times("\"12:00\"");
        assert_eq!(due(&noon, "2027-03-27T12:00:00Z"), at("2027-03-28T10:00:00Z"), "summer time: noon is 10:00 UTC");
        assert_eq!(due(&noon, "2027-03-26T12:00:00Z"), at("2027-03-27T11:00:00Z"));
        let gap = at_times("\"02:30\"");
        assert_eq!(due(&gap, "2027-03-27T12:00:00Z"), at("2027-03-28T01:00:00Z"), "02:30 does not exist; 03:00 is the next minute there is");
        // 02:30 comes twice on this night: the bundle goes at the first.
        assert_eq!(due(&gap, "2026-10-24T12:00:00Z"), at("2026-10-25T00:30:00Z"));
        assert_eq!(due(&gap, "2026-10-25T00:30:00Z"), at("2026-10-26T01:30:00Z"), "and not again at the second");
    }

    #[test]
    fn updates_between_two_times_are_one_bundle_and_nothing_waiting_is_none() {
        let config = berlin(", update: { channel: phone, send: { at: [\"12:00\", \"18:00\"] } }");
        let messages = [
            message("c", Class::Update, "2026-11-02T12:30:00Z"),
            message("a", Class::Update, "2026-11-02T11:00:00Z"),
            message("b", Class::Update, "2026-11-02T12:00:00Z"),
        ];
        assert!(batches(&messages, &config, at("2026-11-02T16:59:59Z")).is_empty());
        let at_six = batches(&messages, &config, at("2026-11-02T17:00:00Z"));
        assert_eq!(at_six, [Batch { channel: "phone".into(), fallback: None, shape: Shape::List, ids: vec!["a".into(), "b".into(), "c".into()] }]);
        assert!(batches(&[], &config, at("2026-11-02T17:00:00Z")).is_empty());
        // Created on the stroke of a bundle time: it is in the next one.
        assert_eq!(next_due(&message("d", Class::Update, "2026-11-02T11:00:00Z"), &config, at("2026-11-02T11:00:00Z")), Some(at("2026-11-02T17:00:00Z")));
    }

    #[test]
    fn a_bundle_time_missed_while_the_daemon_was_down_is_made_up_once() {
        let config = berlin(", update: { channel: phone, send: { at: [\"12:00\", \"18:00\"] } }");
        let mut late = message("a", Class::Update, "2026-11-02T10:00:00Z");
        // Noon passed at 11:00 UTC; the daemon is back at half past.
        let back = at("2026-11-02T11:30:00Z");
        assert_eq!(batches(std::slice::from_ref(&late), &config, back).len(), 1);
        went(&mut late, "phone", true, back);
        assert!(batches(std::slice::from_ref(&late), &config, at("2026-11-02T17:00:00Z")).is_empty(), "six o'clock has nothing new");
    }

    #[test]
    fn a_bundle_time_inside_the_quiet_hours_moves_to_their_end() {
        let config = berlin(", update: { channel: phone, send: { at: [\"22:00\"] } }");
        let due = next_due(&message("a", Class::Update, "2026-11-02T10:00:00Z"), &config, at("2026-11-02T10:00:00Z"));
        assert_eq!(due, Some(at("2026-11-03T07:00:00Z")));
    }

    #[test]
    fn every_four_hours_is_counted_from_midnight() {
        let config = config("timezone: Europe/Berlin\nroutes: { question: { channel: phone }, update: { channel: phone, send: { every: 4h } } }");
        let due = |created: &str| next_due(&message("a", Class::Update, created), &config, at(created)).unwrap();
        assert_eq!(due("2026-11-02T10:00:00Z"), at("2026-11-02T11:00:00Z"), "12:00 in Berlin");
        assert_eq!(due("2026-11-02T11:00:00Z"), at("2026-11-02T15:00:00Z"));
        assert_eq!(due("2026-11-02T19:30:00Z"), at("2026-11-02T23:00:00Z"), "midnight");
    }

    #[test]
    fn a_reminder_comes_after_its_interval_as_often_as_allowed_and_not_once_it_was_read() {
        let config = config("routes: { question: { channel: phone, repeat: { every: 24h, max: 2 } } }");
        let mut asked = message("q", Class::Question, "2026-11-02T09:00:00Z");
        for (n, when) in ["2026-11-02T09:00:00Z", "2026-11-03T09:00:00Z", "2026-11-04T09:00:00Z"].into_iter().enumerate() {
            assert_eq!(next_due(&asked, &config, at(when)), Some(at(when)), "send {n}");
            assert_eq!(asked.sends, n as u32);
            went(&mut asked, "phone", true, at(when));
        }
        assert_eq!(next_due(&asked, &config, at("2026-12-01T00:00:00Z")), None, "two reminders, then quiet");
        let mut read = message("q", Class::Question, "2026-11-02T09:00:00Z");
        went(&mut read, "phone", true, at("2026-11-02T09:00:00Z"));
        read.state = State::Read;
        assert_eq!(next_due(&read, &config, at("2026-12-01T00:00:00Z")), None);
        let mut settled = message("q", Class::Question, "2026-11-02T09:00:00Z");
        went(&mut settled, "phone", true, at("2026-11-02T09:00:00Z"));
        settled.settle(State::Settled, "source", at("2026-11-02T10:00:00Z"));
        assert_eq!(next_due(&settled, &config, at("2026-12-01T00:00:00Z")), None);
    }

    #[test]
    fn a_reminder_waits_for_the_end_of_the_quiet_hours_as_a_first_send_does() {
        let config = berlin(", urgent: { channel: phone, quiet_hours: respect, repeat: { every: 10h, max: 1 } }");
        let mut m = message("u", Class::Urgent, "2026-11-02T14:00:00Z");
        went(&mut m, "phone", true, at("2026-11-02T14:00:00Z"));
        assert_eq!(next_due(&m, &config, at("2026-11-02T15:00:00Z")), Some(at("2026-11-03T07:00:00Z")));
    }

    #[test]
    fn a_failed_send_is_tried_again_after_one_five_and_fifteen_minutes_and_then_given_up() {
        let config = config("routes: { question: { channel: phone } }");
        let mut m = message("q", Class::Question, "2026-11-02T09:00:00Z");
        let mut now = at("2026-11-02T09:00:00Z");
        for wait in RETRY_MINUTES {
            did_not_go(&mut m, "no route to host", now);
            assert_eq!(m.state, State::Waiting);
            now += Duration::minutes(wait);
            assert_eq!(next_due(&m, &config, now - Duration::seconds(1)), Some(now));
        }
        did_not_go(&mut m, "no route to host", now);
        assert_eq!((m.state, next_due(&m, &config, now + Duration::days(9))), (State::Failed, None));
        assert!(m.is_open(), "it is still in the list");
        // Another route: another chance, from the start.
        assert!(try_again(&mut m));
        assert_eq!((m.state, next_due(&m, &config, now)), (State::Waiting, Some(at("2026-11-02T09:00:00Z"))));
        went(&mut m, "phone", true, now);
        assert!(!try_again(&mut m), "what arrived is not sent again");
    }

    #[test]
    fn an_urgent_message_that_could_not_be_sent_is_tried_again_at_its_reminder() {
        let config = config("routes: { question: { channel: phone } }");
        let mut m = message("u", Class::Urgent, "2026-11-02T09:00:00Z");
        let now = at("2026-11-02T09:00:00Z");
        for _ in 0..4 {
            did_not_go(&mut m, "down", now);
        }
        assert_eq!((m.state, m.sends), (State::Failed, 0));
        assert_eq!(next_due(&m, &config, now), Some(at("2026-11-02T10:00:00Z")));
        went(&mut m, "phone", true, at("2026-11-02T10:00:00Z"));
        assert_eq!((m.state, m.sends), (State::Sent, 1), "and what arrives then is its first send, not a reminder");
    }

    #[test]
    fn more_than_the_burst_goes_as_one_list_and_a_question_with_options_never_joins_it() {
        let config = config("burst: 2\nroutes: { question: { channel: phone } }");
        let now = at("2026-11-02T09:00:00Z");
        let mut messages: Vec<_> = ["a", "b"].iter().map(|k| message(k, Class::Question, "2026-11-02T09:00:00Z")).collect();
        let mut chosen = message("z", Class::Question, "2026-11-02T08:00:00Z");
        chosen.item.choice = crate::choice::Choice::one_of(vec!["yes".into(), "no".into()]);
        messages.push(chosen);
        let two = batches(&messages, &config, now);
        assert_eq!(two.iter().map(|b| (b.shape, b.ids.len())).collect::<Vec<_>>(), [(Shape::Single, 1); 3]);
        messages.push(message("c", Class::Question, "2026-11-02T09:00:00Z"));
        messages.push(message("u", Class::Urgent, "2026-11-02T09:00:00Z"));
        let many = batches(&messages, &config, now);
        assert_eq!(many.len(), 2);
        assert_eq!((many[0].shape, many[0].ids.as_slice()), (Shape::Single, ["z".to_string()].as_slice()));
        assert_eq!((many[1].shape, many[1].ids.join("")), (Shape::List, "uabc".to_string()), "the urgent one first");
    }

    #[test]
    fn what_goes_to_different_places_is_not_one_list() {
        let config = config("burst: 1\nroutes: { question: { channel: phone }, urgent: { channel: mail } }");
        let messages: Vec<_> = [("a", Class::Question), ("b", Class::Question), ("u", Class::Urgent), ("v", Class::Urgent)]
            .iter()
            .map(|(k, c)| message(k, *c, "2026-11-02T09:00:00Z"))
            .collect();
        let sends = batches(&messages, &config, at("2026-11-02T09:00:00Z"));
        let mut named: Vec<_> = sends.iter().map(|b| format!("{}:{}", b.channel, b.ids.join(""))).collect();
        named.sort();
        assert_eq!(named, ["mail:uv", "phone:ab"]);
    }

    #[test]
    fn what_waits_for_the_daily_report_is_due_never_and_what_the_manager_has_not_yet() {
        let config = config("routes: { question: { channel: phone } }");
        let now = at("2027-11-02T09:00:00Z");
        assert_eq!(next_due(&message("r", Class::Report, "2026-11-02T09:00:00Z"), &config, now), None);
        let mut held = message("q", Class::Question, "2026-11-02T09:00:00Z");
        held.state = State::WithManager;
        assert_eq!(next_due(&held, &config, now), None);
    }

    #[test]
    fn a_send_tried_again_has_the_same_name_and_a_reminder_another() {
        let mut m = message("q", Class::Question, "2026-11-02T09:00:00Z");
        let first = send_id("phone", &[&m]);
        did_not_go(&mut m, "down", at("2026-11-02T09:00:00Z"));
        assert_eq!(send_id("phone", &[&m]), first);
        assert_ne!(send_id("mail", &[&m]), first);
        went(&mut m, "phone", true, at("2026-11-02T09:01:00Z"));
        assert_ne!(send_id("phone", &[&m]), first);
    }

    #[test]
    fn a_message_without_a_source_is_over_once_it_has_arrived() {
        let mut m = message("notify:x", Class::Update, "2026-11-02T09:00:00Z");
        m.item.source = SOURCE_NOTIFY.into();
        went(&mut m, "phone", true, at("2026-11-02T09:00:00Z"));
        assert_eq!((m.state, m.settled_by.as_deref(), m.item.text.as_str()), (State::Settled, Some("delivered"), ""));
    }

    #[test]
    fn a_text_a_reduced_channel_could_not_carry_stays_to_be_read() {
        let mut m = message("notify:x", Class::Update, "2026-11-02T09:00:00Z");
        m.item.source = SOURCE_NOTIFY.into();
        went(&mut m, "phone", false, at("2026-11-02T09:00:00Z"));
        assert_eq!((m.state, m.is_open(), m.item.text.as_str()), (State::Sent, true, "text of notify:x"));
    }

    #[test]
    fn a_list_never_swallows_a_text_that_is_kept_nowhere_else() {
        let config = config("burst: 1\nroutes: { question: { channel: phone } }");
        let now = at("2026-11-02T09:00:00Z");
        let text = |n: usize, length: usize| {
            let mut m = message(&format!("{n:02}"), Class::Question, "2026-11-02T09:00:00Z");
            m.item.source = SOURCE_NOTIFY.into();
            m.item.text = "x".repeat(length);
            m
        };
        let mut messages: Vec<_> = (0..LIST_TEXTS + 2).map(|n| text(n, 100)).collect();
        messages.push(text(99, 1000));
        let sends = batches(&messages, &config, now);
        assert_eq!(sends.iter().map(|b| (b.shape, b.ids.len())).collect::<Vec<_>>(), [(Shape::Single, 1), (Shape::List, LIST_TEXTS), (Shape::List, 2)]);
        assert_eq!(sends[0].ids, ["99"], "too long for a line of a list: on its own");
    }

    #[test]
    fn the_next_bundle_is_named_with_its_time_and_what_is_in_it() {
        let config = berlin(", update: { channel: mail, send: { at: [\"12:00\", \"18:00\"] } }");
        let messages = [message("b", Class::Update, "2026-11-02T10:30:00Z"), message("a", Class::Update, "2026-11-02T10:00:00Z"), message("q", Class::Question, "2026-11-02T10:00:00Z")];
        let next = next_bundles(&messages, &config, at("2026-11-02T10:45:00Z"));
        assert_eq!(next.len(), 1, "a question goes at once and the report is not the outbox's");
        assert_eq!((next[0].class, next[0].at, next[0].channel.as_str(), next[0].ids.join("")), (Class::Update, at("2026-11-02T11:00:00Z"), "mail", "ab".to_string()));
    }
}
