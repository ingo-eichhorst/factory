//! How the messages to the owner went over a stretch of time, in numbers
//! (`#463`): what L5's metrics are worked out from.
//!
//! Counted from the rows the outbox keeps anyway, which are blank once a
//! message is settled: a number here can say nothing of what a message said.

use super::manager::Outcome;
use super::report::{self, Row};
use super::store::OwnerMessageStore;
use super::sync::{KEEP_DAYS, SAME_QUESTION_DAYS};
use super::{Class, OwnerMessage, Send, SendState, State};
use chrono::{DateTime, Duration, Utc};
use factory_kernel::error::{FactoryError, Result};
use factory_kernel::{DeliveryGaps, FactProvider, OwnerMessagesFact, Provide, L4};
use std::collections::BTreeSet;

/// From when to when, the end not included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub from: DateTime<Utc>,
    pub until: DateTime<Utc>,
}

impl Span {
    fn has(&self, at: DateTime<Utc>) -> bool {
        self.from <= at && at < self.until
    }

    fn over(&self, at: Option<DateTime<Utc>>) -> bool {
        at.is_some_and(|at| self.has(at))
    }
}

/// What makes two messages the same question: the same words about the same
/// task, whichever run asked, or the same words about the same thing.
fn asks_what(message: &OwnerMessage) -> Option<(&str, &str)> {
    let item = &message.item;
    if message.class != Class::Question && !item.waits_for_a_word() {
        return None;
    }
    let question = item.key.strip_prefix("blocked:").and_then(|rest| rest.rsplit_once(':')).map(|(_, question)| question);
    Some(match (item.task_id.as_deref(), question) {
        (Some(task), Some(question)) => (task, question),
        _ => (item.key.as_str(), message.digest.as_str()),
    })
}

/// The same question had reached the owner as another message, within the
/// days in which a question that comes back is taken for the same.
fn was_asked_before(message: &OwnerMessage, messages: &[OwnerMessage]) -> bool {
    let (Some(what), Some(at)) = (asks_what(message), message.first_sent_at) else { return false };
    messages.iter().any(|other| {
        other.id != message.id
            && asks_what(other) == Some(what)
            && other.first_sent_at.is_some_and(|before| (before, &other.id) < (at, &message.id) && before + Duration::days(SAME_QUESTION_DAYS) >= at)
    })
}

/// Another channel stood in for `send`.
fn was_stood_in_for(send: &Send, sends: &[Send]) -> bool {
    sends.iter().any(|other| {
        other.instead_of.as_deref() == Some(send.channel.as_str())
            && other.reminder == send.reminder
            && other.message_ids.iter().any(|id| send.message_ids.contains(id))
    })
}

/// The days without a report, as the rows tell: one that was given up, and
/// every day that was passed over between two rows, because the daemon was
/// down. One that nobody confirmed counts as sent, here as everywhere.
/// `rows` is newest first.
fn without_a_report(rows: &[Row], span: Span) -> u64 {
    let failed = rows.iter().filter(|r| r.state == report::State::Failed && span.has(r.until)).count();
    let passed_over = rows.windows(2).flat_map(|pair| {
        let (next, last) = (&pair[0], &pair[1]);
        // At the hour of the last one, which is as near as anybody knows.
        (1..(next.day - last.day).num_days()).map(|days| last.until + Duration::days(days))
    });
    (failed + passed_over.filter(|at| span.has(*at)).count()) as u64
}

fn gaps(messages: &[OwnerMessage], sends: &[Send], rows: &[Row], span: Span, now: DateTime<Utc>) -> DeliveryGaps {
    // A line that says what became of a reply carries no message.
    let sends: Vec<Send> = sends.iter().filter(|s| s.line.is_none()).cloned().collect();
    let late = |send: &&Send| {
        let Some(late_at) = send.late_at.filter(|at| span.has(*at)) else { return false };
        let until = match (send.left_at, send.state) {
            (Some(left), _) => left,
            (None, SendState::Queued) => now,
            (None, _) => return false,
        };
        until > late_at && !was_stood_in_for(send, &sends)
    };
    DeliveryGaps {
        fell_back: sends.iter().filter(|s| s.instead_of.is_some() && s.state != SendState::Failed && span.has(s.at)).count() as u64,
        // What went as one message is given up as one, at one moment.
        given_up: messages.iter().flat_map(|m| &m.given_up).filter(|at| span.has(**at)).collect::<BTreeSet<_>>().len() as u64,
        waited: sends.iter().filter(late).count() as u64,
        reports: without_a_report(rows, span),
    }
}

/// Everything but since when it is known. `rows` are the daily reports,
/// newest first.
pub fn count(messages: &[OwnerMessage], sends: &[Send], rows: &[Row], span: Span, now: DateTime<Utc>) -> OwnerMessagesFact {
    let mut counted = OwnerMessagesFact { gaps: gaps(messages, sends, rows, span, now), ..Default::default() };
    for message in messages {
        if span.over(message.first_sent_at) {
            *counted.reached.entry(message.class.as_str().to_string()).or_default() += 1;
            counted.asked_twice += u64::from(was_asked_before(message, messages));
        }
        let outcome = message.outcome();
        if let Some(outcome) = outcome.filter(|o| span.has(o.at())) {
            counted.manager_turns += 1;
            counted.manager_settled += u64::from(matches!(outcome, Outcome::Answered { .. } | Outcome::Settled { .. }));
        }
        // What the manager answered was not waiting for the owner.
        if let (State::Answered, Some(sent), Some(answered), false) =
            (message.state, message.first_sent_at, message.answered_at.filter(|at| span.has(*at)), matches!(outcome, Some(Outcome::Answered { .. })))
        {
            counted.answer_seconds.push((answered - sent).num_seconds().max(0) as u64);
        }
    }
    counted
}

/// L4's own read of its tables.
pub struct Provider {
    pub store: OwnerMessageStore,
    /// There is a `notifications:` block.
    pub on: bool,
}

impl FactProvider for Provider {
    type Level = L4;
}

#[async_trait::async_trait]
impl Provide<OwnerMessagesFact> for Provider {
    type Query = Span;
    type Value = OwnerMessagesFact;
    type Error = FactoryError;

    async fn get(&self, span: &Span) -> Result<OwnerMessagesFact> {
        let kept = span.until - Duration::days(KEEP_DAYS);
        let Some(since) = self.store.on_since().await?.filter(|_| self.on) else { return Ok(OwnerMessagesFact::default()) };
        let known_from = since.max(kept);
        let span = Span { from: span.from.max(known_from), ..*span };
        let messages = self.store.known(kept).await?;
        let sends = self.store.sends_since(kept).await?;
        // One row a day, for as long as the messages are kept.
        let rows = self.store.reports(KEEP_DAYS as u32 + 1).await?;
        Ok(OwnerMessagesFact { known_from: Some(known_from), ..count(&messages, &sends, &rows, span, span.until) })
    }
}

#[cfg(test)]
mod tests {
    use super::super::manager::{Handover, Undecided};
    use super::super::testing::{at, item};
    use super::super::{Line, OwnerItem};
    use super::*;
    use crate::operations::Action;

    fn day() -> Span {
        Span { from: at("2026-11-02T00:00:00Z"), until: at("2026-11-03T00:00:00Z") }
    }

    fn sent(key: &str, class: Class, when: &str) -> OwnerMessage {
        let mut message = OwnerMessage::new(item(key, class), class, at(when));
        message.first_sent_at = Some(at(when));
        message.state = State::Sent;
        message
    }

    /// A question of the task `task`, asked by its run `run`.
    fn asked(task: &str, run: &str, question: &str, when: &str) -> OwnerMessage {
        let mut message = sent(&format!("blocked:{run}:{question}"), Class::Question, when);
        message.item = OwnerItem { task_id: Some(task.into()), run_id: Some(run.into()), actions: vec![Action::Answer], ..message.item };
        message
    }

    fn send(channel: &str, when: &str) -> Send {
        Send {
            id: format!("{channel}{when}"),
            channel: channel.into(),
            message_ids: vec!["m1".into()],
            digests: Vec::new(),
            offers: Vec::new(),
            channel_ids: Vec::new(),
            reminder: 0,
            at: at(when),
            state: SendState::Sent,
            instead_of: None,
            delivery: None,
            late_at: None,
            left_at: None,
            line: None,
        }
    }

    fn counted(messages: &[OwnerMessage], sends: &[Send]) -> OwnerMessagesFact {
        count(messages, sends, &[], day(), at("2026-11-02T20:00:00Z"))
    }

    #[test]
    fn a_message_counts_once_on_the_day_it_first_arrived() {
        let mut reminded = sent("a", Class::Question, "2026-11-01T09:00:00Z");
        reminded.last_sent_at = Some(at("2026-11-02T09:00:00Z"));
        let mut never = sent("b", Class::Question, "2026-11-02T09:00:00Z");
        never.first_sent_at = None;
        let messages = [
            reminded,
            never,
            sent("c", Class::Question, "2026-11-02T09:00:00Z"),
            sent("d", Class::Update, "2026-11-02T12:00:00Z"),
            sent("e", Class::Update, "2026-11-02T18:00:00Z"),
            sent("f", Class::Urgent, "2026-11-03T00:00:00Z"),
        ];
        let reached = counted(&messages, &[]).reached;
        assert_eq!(reached.into_iter().collect::<Vec<_>>(), [("question".to_string(), 1), ("update".to_string(), 2)]);
    }

    #[test]
    fn the_managers_share_is_of_the_turns_that_ended() {
        let turn = |key: &str, outcome: Option<Outcome>| {
            let mut message = sent(key, Class::Update, "2026-11-01T09:00:00Z");
            message.give_to_manager(at("2026-11-01T09:00:00Z"));
            if let Some(outcome) = outcome {
                message.end_turn(outcome, at("2026-11-02T09:00:00Z"));
            }
            message
        };
        let when = at("2026-11-02T09:00:00Z");
        let messages = [
            turn("a", Some(Outcome::Settled { at: when, reason: "done".into() })),
            turn("b", Some(Outcome::Answered { at: when })),
            turn("c", Some(Outcome::Escalated { at: when, handover: Handover::default() })),
            turn("d", Some(Outcome::Undecided { at: when, because: Undecided::TimeUp })),
            turn("e", Some(Outcome::Settled { at: at("2026-11-01T23:00:00Z"), reason: "the day before".into() })),
            turn("f", None),
        ];
        let counted = counted(&messages, &[]);
        assert_eq!((counted.manager_settled, counted.manager_turns), (2, 4));
    }

    #[test]
    fn the_same_question_as_another_message_was_asked_twice() {
        let first = asked("t1", "r1", "aaaaaaaa", "2026-11-01T09:00:00Z");
        let again = asked("t1", "r2", "aaaaaaaa", "2026-11-02T09:00:00Z");
        let twice = |messages: &[OwnerMessage]| counted(messages, &[]).asked_twice;
        assert_eq!(twice(&[first.clone(), again.clone()]), 1);
        assert_eq!(twice(&[first.clone()]), 0, "once is once, however often it was repeated");
        assert_eq!(twice(&[first.clone(), asked("t1", "r2", "bbbbbbbb", "2026-11-02T09:00:00Z")]), 0, "another question");
        assert_eq!(twice(&[first.clone(), asked("t2", "r2", "aaaaaaaa", "2026-11-02T09:00:00Z")]), 0, "another task");
        assert_eq!(twice(&[asked("t1", "r0", "aaaaaaaa", "2026-10-20T09:00:00Z"), again.clone()]), 0, "too long ago to be the same");
        let mut unheard = first.clone();
        unheard.first_sent_at = None;
        assert_eq!(twice(&[unheard, again]), 0, "the manager had the first");
        // What no run asked goes by what it is about and what it says; an
        // update is not a question.
        let held = [sent("failed:t1", Class::Question, "2026-11-01T09:00:00Z"), sent("failed:t1", Class::Question, "2026-11-02T09:00:00Z")];
        assert_eq!(twice(&held), 1);
        let told = [sent("failed:t1", Class::Update, "2026-11-01T09:00:00Z"), sent("failed:t1", Class::Update, "2026-11-02T09:00:00Z")];
        assert_eq!(twice(&told), 0);
    }

    #[test]
    fn an_answer_is_timed_from_the_first_send_and_the_managers_is_none_of_the_owners() {
        let answered = |when: &str| {
            let mut message = asked("t1", "r1", "aaaaaaaa", "2026-11-01T23:00:00Z");
            message.answered_at = Some(at(when));
            message.settle(State::Answered, "the owner", at(when));
            message
        };
        let mut by_manager = answered("2026-11-02T01:00:00Z");
        by_manager.manager = Some(super::super::manager::ManagerTurn {
            outcome: Some(Outcome::Answered { at: at("2026-11-02T01:00:00Z") }),
            ..super::super::manager::ManagerTurn::new(at("2026-11-01T22:00:00Z"))
        });
        let mut unheard = answered("2026-11-02T01:00:00Z");
        unheard.first_sent_at = None;
        let messages = [answered("2026-11-02T01:00:00Z"), answered("2026-11-02T00:30:00Z"), answered("2026-11-03T01:00:00Z"), by_manager, unheard];
        assert_eq!(counted(&messages, &[]).answer_seconds, [7200, 5400]);
    }

    #[test]
    fn a_gap_is_what_did_not_go_as_the_route_says() {
        let of = |sends: &[Send]| counted(&[], sends).gaps;
        let failed = Send { state: SendState::Failed, ..send("phone", "2026-11-02T09:00:00Z") };
        let stood_in = Send { instead_of: Some("phone".into()), ..send("spare", "2026-11-02T09:00:00Z") };
        assert_eq!(of(&[send("phone", "2026-11-02T09:00:00Z")]).total(), 0);
        assert_eq!(of(&[failed.clone()]).total(), 0, "it is tried again, and that may work");
        assert_eq!(of(&[failed, stood_in.clone()]), DeliveryGaps { fell_back: 1, ..Default::default() });
        assert_eq!(of(&[Send { state: SendState::Failed, ..stood_in.clone() }]).total(), 0);
        assert_eq!(of(&[Send { at: at("2026-11-01T09:00:00Z"), ..stood_in.clone() }]).total(), 0, "the day before");
        assert_eq!(of(&[Send { line: Some(Line::Done), ..stood_in }]).total(), 0);

        // One bundle of three that was given up is one gap.
        let mut bundle = ["a", "b", "c"].map(|key| sent(key, Class::Update, "2026-11-02T12:00:00Z"));
        for message in &mut bundle {
            message.given_up = vec![at("2026-11-02T12:21:00Z")];
        }
        bundle[0].given_up.push(at("2026-11-02T18:21:00Z"));
        assert_eq!(counted(&bundle, &[]).gaps, DeliveryGaps { given_up: 2, ..Default::default() });
    }

    #[test]
    fn a_bridge_that_said_nothing_for_too_long_is_a_gap_unless_another_channel_stood_in() {
        let queued = Send {
            state: SendState::Queued,
            delivery: Some("d1".into()),
            late_at: Some(at("2026-11-02T09:10:00Z")),
            ..send("mac", "2026-11-02T09:00:00Z")
        };
        let waited = |sends: &[Send], now: &str| count(&[], sends, &[], day(), at(now)).gaps.waited;
        assert_eq!(waited(&[queued.clone()], "2026-11-02T09:09:00Z"), 0);
        assert_eq!(waited(&[queued.clone()], "2026-11-02T09:11:00Z"), 1);
        let went = |left: &str, state| Send { state, left_at: Some(at(left)), ..queued.clone() };
        assert_eq!(waited(&[went("2026-11-02T09:01:00Z", SendState::Read)], "2026-11-02T20:00:00Z"), 0);
        assert_eq!(waited(&[went("2026-11-02T11:00:00Z", SendState::Delivered)], "2026-11-02T20:00:00Z"), 1);
        // Taken back after that long, and nobody else had it ...
        let taken = went("2026-11-02T11:00:00Z", SendState::Failed);
        assert_eq!(waited(&[taken.clone()], "2026-11-02T20:00:00Z"), 1);
        // ... or the fallback had it, and then that is the gap.
        let stood_in = Send { instead_of: Some("mac".into()), ..send("spare", "2026-11-02T09:10:00Z") };
        let both = count(&[], &[taken, stood_in], &[], day(), at("2026-11-02T20:00:00Z")).gaps;
        assert_eq!((both.fell_back, both.waited), (1, 0));
        // The bridge said that it could not go: it is tried again.
        assert_eq!(waited(&[Send { state: SendState::Failed, ..queued }], "2026-11-02T20:00:00Z"), 0);
    }

    #[test]
    fn a_day_without_its_report_is_a_gap() {
        use report::State::{Failed, Queued, Sent, Started, Unconfirmed, Waiting};
        let row = |day: u32, state| Row::new(format!("2026-11-{day:02}").parse().unwrap(), state, at(&format!("2026-11-{day:02}T06:30:00Z")), Default::default());
        let of = |rows: &[Row], from: u32, until: u32| {
            let span = Span { from: at(&format!("2026-11-{from:02}T00:00:00Z")), until: at(&format!("2026-11-{until:02}T00:00:00Z")) };
            count(&[], &[], rows, span, span.until).gaps
        };
        assert_eq!(of(&[row(4, Sent), row(3, Failed), row(2, Sent)], 1, 5), DeliveryGaps { reports: 1, ..Default::default() });
        assert_eq!(of(&[row(4, Sent), row(3, Failed), row(2, Sent)], 4, 5).total(), 0, "the day before");
        for state in [Waiting, Queued, Unconfirmed, Started] {
            assert_eq!(of(&[row(4, state), row(3, Sent)], 1, 5).total(), 0, "{state:?}: it may still go, or went");
        }
        // The daemon was down from the 2nd to the 5th, and the 6th told of it.
        let back = [row(6, Sent), row(1, Sent)];
        assert_eq!((of(&back, 1, 7).reports, of(&back, 4, 7).reports, of(&back, 6, 7).reports), (4, 2, 0));
        assert_eq!(of(&[row(1, Started)], 1, 7).reports, 0, "what comes after the last row is not late yet");
    }

    #[tokio::test]
    async fn what_was_before_the_outbox_was_on_or_is_kept_no_longer_is_not_known() {
        let store = OwnerMessageStore::in_memory().unwrap();
        let read = |on: bool, until: &str| {
            let provider = Provider { store: store.clone(), on };
            let span = Span { from: DateTime::<Utc>::UNIX_EPOCH, until: at(until) };
            async move { provider.get(&span).await.unwrap() }
        };
        store.write(vec![sent("before", Class::Update, "2026-11-01T09:00:00Z"), sent("after", Class::Update, "2026-11-02T10:00:00Z")]).await.unwrap();
        assert_eq!(read(true, "2026-11-03T00:00:00Z").await, OwnerMessagesFact::default(), "no pass yet");
        store.turned_on(at("2026-11-02T09:00:00Z")).await.unwrap();
        let fact = read(true, "2026-11-03T00:00:00Z").await;
        assert_eq!((fact.known_from, fact.reached["update"]), (Some(at("2026-11-02T09:00:00Z")), 1), "from before it was on is left out");
        assert_eq!(read(false, "2026-11-03T00:00:00Z").await, OwnerMessagesFact::default(), "it is off");
        let later = read(true, "2027-06-01T00:00:00Z").await;
        assert_eq!(later.known_from, Some(at("2027-03-03T00:00:00Z")), "ninety days are kept");
        assert_eq!(later.reached.get("update"), None);
    }
}
