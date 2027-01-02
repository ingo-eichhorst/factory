//! What one look at the sources changes in the outbox (`#463`). Pure.

use super::{Class, Outcome, OwnerItem, OwnerMessage, State, Undecided, SOURCE_NOTIFY};
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, BTreeSet};

/// How long after it was settled the same thing may come back without being
/// news: an agent that flaps, a server that is down every other minute.
pub const FLAP_MINUTES: i64 = 60;
/// How long the text of a `factory notify owner` that is not on its way any
/// more stays in the list.
pub const NOTIFY_KEEP_DAYS: i64 = 14;
/// How far back a question is looked for that an agent asks again in a later
/// attempt at the same task.
pub const SAME_QUESTION_DAYS: i64 = 7;
/// How long a settled message is kept for the counts. Its words went when it
/// was settled.
pub const KEEP_DAYS: i64 = 90;

/// One look at the sources.
#[derive(Debug, Clone, Default)]
pub struct Gathered {
    pub items: Vec<OwnerItem>,
    /// The sources that did not answer, or were not asked this time. Not
    /// hearing of an item from one of them says nothing about it.
    pub unread: BTreeSet<String>,
}

/// What became of one message, with the message as it is now.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Queued(OwnerMessage),
    /// The facts or the class moved; nothing is sent for it.
    Refreshed(OwnerMessage),
    /// Back within [`FLAP_MINUTES`]: the same message, and not news.
    Reopened(OwnerMessage),
    Settled(OwnerMessage),
}

impl Change {
    pub fn message(&self) -> &OwnerMessage {
        match self {
            Self::Queued(m) | Self::Refreshed(m) | Self::Reopened(m) | Self::Settled(m) => m,
        }
    }

    pub fn message_mut(&mut self) -> &mut OwnerMessage {
        match self {
            Self::Queued(m) | Self::Refreshed(m) | Self::Reopened(m) | Self::Settled(m) => m,
        }
    }
}

/// `known` is every open message, and those settled within
/// [`FLAP_MINUTES`]. `class_for` is an item's class after the rules.
pub fn sync(known: &[OwnerMessage], gathered: &Gathered, class_for: &dyn Fn(&OwnerItem) -> Class, now: DateTime<Utc>) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut said: BTreeMap<&str, &OwnerItem> = BTreeMap::new();
    for item in &gathered.items {
        said.entry(&item.key).or_insert(item);
    }

    for message in known.iter().filter(|m| m.is_open()) {
        let mut next = message.clone();
        match said.remove(message.item.key.as_str()) {
            // It began when it was first seen: a source that looks back only
            // so far would otherwise move the start of a long outage along.
            Some(item) => next.item = OwnerItem { since: item.since.min(message.item.since), ..item.clone() },
            // Nothing says whether it still holds. One that is not on its way
            // any more -- given up, for the record, or sent without its words
            // -- goes after a while.
            None if message.item.source == SOURCE_NOTIFY => {
                let on_its_way = message.state == State::Waiting && message.class != Class::Report;
                if !on_its_way && message.created_at + Duration::days(NOTIFY_KEEP_DAYS) < now {
                    next.settle(State::Settled, "expired", now);
                }
            }
            None if gathered.unread.contains(&message.item.source) => {}
            None => match (next.state, next.settled_by.take()) {
                (State::Answered, Some(by)) => next.settle(State::Answered, &by, now),
                _ if matches!(next.outcome(), Some(Outcome::Settled { .. })) => next.settle(State::Settled, "manager", now),
                _ => next.settle(State::Settled, "source", now),
            },
        }
        if !next.is_open() {
            changes.push(Change::Settled(next));
            continue;
        }
        next.dress();
        next.class = class_for(&next.item);
        if next != *message {
            changes.push(Change::Refreshed(next));
        }
    }

    for item in said.into_values() {
        let class = class_for(item);
        // The newest settled row of this key: the one that may come back.
        let back = known
            .iter()
            .filter(|m| m.item.key == item.key && m.settled_at.is_some_and(|at| at + Duration::minutes(FLAP_MINUTES) >= now))
            .max_by_key(|m| m.settled_at)
            .filter(|_| !item.asks_anew());
        let Some(back) = back else {
            changes.push(Change::Queued(OwnerMessage::new(item.clone(), class, now)));
            continue;
        };
        let mut next = back.clone();
        next.item = item.clone();
        next.class = class;
        next.open_again(now);
        changes.push(Change::Reopened(next));
    }
    changes
}

impl OwnerMessage {
    /// Its source reports it again: the same message, as far as it had come.
    fn open_again(&mut self, now: DateTime<Utc>) {
        self.settled_at = None;
        // What the owner decided about it an hour ago at most holds.
        if self.state != State::Answered {
            self.settled_by = None;
            self.state = if self.sends > 0 { State::Sent } else { State::Waiting };
        }
        if let Some(turn) = &mut self.manager {
            match turn.outcome {
                Some(Outcome::Answered { at }) => {
                    // It answered, and the agent still waits: the answer did
                    // not get there, and the question is the owner's.
                    turn.outcome = Some(Outcome::Undecided { at, because: Undecided::NoManager });
                }
                Some(Outcome::Settled { .. }) if self.state == State::Waiting => self.state = State::WithManager,
                None if self.state == State::Waiting => {
                    turn.since = now;
                    self.state = State::WithManager;
                }
                _ => {}
            }
        }
        if self.sends == 0 {
            // It was gone before anything was said: what is due is timed
            // from its return, not from a bundle it was rightly left out of.
            self.created_at = now;
            self.rounds = 0;
            self.attempts = 0;
        }
        self.dress();
    }
}

/// A question a later attempt at the same task asks again, word for word and
/// unanswered, is the one that was asked before: its message goes on under
/// the new attempt, with what was sent of it and what the manager said,
/// instead of a new one. `earlier` is what was settled within
/// [`SAME_QUESTION_DAYS`]. The messages this was done for, by id, each with
/// the run that asked first.
pub fn same_question(changes: &mut Vec<Change>, earlier: &[OwnerMessage], now: DateTime<Utc>) -> Vec<(String, String)> {
    /// `blocked:<run>:<question>` without the run.
    fn question(item: &OwnerItem) -> Option<(&str, &str)> {
        let (what, question) = item.key.rsplit_once(':')?;
        Some((item.task_id.as_deref()?, what.strip_prefix("blocked:").map(|_| question)?))
    }
    let mut taken = Vec::new();
    let asked: Vec<OwnerMessage> = changes
        .iter()
        .filter_map(|c| match c {
            Change::Queued(m) if m.item.is_answerable() && question(&m.item).is_some() => Some(m.clone()),
            _ => None,
        })
        .collect();
    for new in asked {
        let settled_now = changes.iter().filter_map(|c| match c {
            Change::Settled(m) => Some(m),
            _ => None,
        });
        let before = settled_now
            .chain(earlier)
            .filter(|m| !m.is_open() && !m.is_dealt_with() && m.item.run_id != new.item.run_id && question(&m.item) == question(&new.item))
            .max_by_key(|m| m.settled_at)
            .cloned();
        let Some(mut next) = before else { continue };
        let Some(run) = next.item.run_id.take() else { continue };
        // Which question it is goes by its options too, and the manager's
        // are among them.
        let asked = next.item.asked.take();
        next.item = new.item.clone();
        if matches!(next.outcome(), Some(Outcome::Escalated { .. })) {
            next.item.asked = asked.or(next.item.asked.take());
        }
        next.class = new.class;
        next.open_again(now);
        changes.retain(|c| c.message().id != new.id && c.message().id != next.id);
        taken.push((next.id.clone(), run));
        changes.push(Change::Reopened(next));
    }
    taken
}

#[cfg(test)]
mod tests {
    use super::super::route::{next_due, went};
    use super::super::testing::{at, item};
    use super::*;

    const T0: &str = "2026-11-02T09:00:00Z";

    fn gathered(items: &[OwnerItem]) -> Gathered {
        Gathered { items: items.to_vec(), unread: BTreeSet::new() }
    }

    fn pass(known: &[OwnerMessage], gathered: &Gathered, now: &str) -> Vec<Change> {
        sync(known, gathered, &|i| i.class, at(now))
    }

    /// `known` after `changes`, as the store would hold them.
    fn after(known: &[OwnerMessage], changes: &[Change]) -> Vec<OwnerMessage> {
        let mut all: BTreeMap<String, OwnerMessage> = known.iter().map(|m| (m.id.clone(), m.clone())).collect();
        for change in changes {
            all.insert(change.message().id.clone(), change.message().clone());
        }
        all.into_values().collect()
    }

    fn config() -> super::super::config::Notifications {
        serde_yaml_ng::from_str("routes: { question: { channel: phone, repeat: { every: 1h, max: 5 } } }").unwrap()
    }

    #[test]
    fn one_item_is_one_message_however_often_it_is_seen() {
        let now = gathered(&[item("failed_exhausted:r1", Class::Question), item("failed_exhausted:r1", Class::Question)]);
        let first = pass(&[], &now, T0);
        assert!(matches!(first.as_slice(), [Change::Queued(_)]), "{first:?}");
        let mut known = after(&[], &first);
        for minute in 1..50 {
            let changes = pass(&known, &now, &format!("2026-11-02T09:{minute:02}:00Z"));
            assert!(changes.is_empty(), "a pass that changed nothing writes nothing: {changes:?}");
            known = after(&known, &changes);
        }
        assert_eq!(known.len(), 1);
    }

    #[test]
    fn changed_facts_are_kept_and_nothing_is_sent_for_them() {
        let mut known = after(&[], &pass(&[], &gathered(&[item("aging:r1", Class::Question)]), T0));
        went(&mut known[0], "phone", true, at(T0));
        let mut later = item("aging:r1", Class::Question);
        later.text = "running for 3h".into();
        later.since = at("2026-11-02T09:05:00Z");
        let changes = pass(&known, &gathered(&[later]), "2026-11-02T09:10:00Z");
        let [Change::Refreshed(message)] = changes.as_slice() else { panic!("{changes:?}") };
        assert_eq!((message.item.text.as_str(), message.sends, message.id.as_str()), ("running for 3h", 1, known[0].id.as_str()));
        assert_eq!(next_due(message, &config(), at("2026-11-02T09:10:00Z")), Some(at("2026-11-02T10:00:00Z")), "the reminder, when it was due anyway");
        assert_ne!(message.digest, known[0].digest);
        assert_eq!(message.item.since, at(T0), "it began when it was first seen");
    }

    #[test]
    fn an_item_its_source_no_longer_reports_is_settled_and_reminds_nobody() {
        let mut known = after(&[], &pass(&[], &gathered(&[item("failed_exhausted:r1", Class::Question)]), T0));
        went(&mut known[0], "phone", true, at(T0));
        assert!(next_due(&known[0], &config(), at(T0)).is_some(), "a reminder was due");
        let changes = pass(&known, &gathered(&[]), "2026-11-02T09:10:00Z");
        let [Change::Settled(message)] = changes.as_slice() else { panic!("{changes:?}") };
        assert_eq!((message.state, message.settled_by.as_deref()), (State::Settled, Some("source")));
        assert_eq!((message.item.title.as_str(), message.item.text.as_str()), ("", ""));
        assert_eq!(next_due(message, &config(), at("2026-11-03T09:00:00Z")), None);
    }

    #[test]
    fn a_source_that_could_not_be_read_settles_nothing() {
        let known = after(&[], &pass(&[], &gathered(&[item("failed_exhausted:r1", Class::Question)]), T0));
        let silent = Gathered { items: Vec::new(), unread: BTreeSet::from(["operations".to_string()]) };
        assert!(pass(&known, &silent, "2026-11-02T12:00:00Z").is_empty());
        let other = Gathered { items: Vec::new(), unread: BTreeSet::from(["dates".to_string()]) };
        assert_eq!(pass(&known, &other, "2026-11-02T12:00:00Z").len(), 1, "one that answered does");
    }

    #[test]
    fn what_comes_back_within_the_hour_is_the_same_message_and_later_a_new_one() {
        let items = gathered(&[item("liveness_lost:demo/agent", Class::Question)]);
        let mut known = after(&[], &pass(&[], &items, T0));
        went(&mut known[0], "phone", true, at(T0));
        let id = known[0].id.clone();
        let known = after(&known, &pass(&known, &gathered(&[]), "2026-11-02T09:10:00Z"));
        let soon = pass(&known, &items, "2026-11-02T10:10:00Z");
        let [Change::Reopened(back)] = soon.as_slice() else { panic!("{soon:?}") };
        assert_eq!((back.id.as_str(), back.state, back.sends), (id.as_str(), State::Sent, 1));
        assert_eq!(back.item.title, "title of liveness_lost:demo/agent");
        let later = pass(&known, &items, "2026-11-02T10:10:01Z");
        assert!(matches!(later.as_slice(), [Change::Queued(m)] if m.id != id), "{later:?}");
    }

    #[test]
    fn one_that_was_never_sent_is_timed_from_its_return() {
        let items = gathered(&[item("server:demo", Class::Question)]);
        let known = after(&[], &pass(&[], &items, T0));
        let known = after(&known, &pass(&known, &gathered(&[]), "2026-11-02T09:10:00Z"));
        let back = pass(&known, &items, "2026-11-02T09:40:00Z");
        let [Change::Reopened(back)] = back.as_slice() else { panic!("{back:?}") };
        assert_eq!((back.created_at, back.state), (at("2026-11-02T09:40:00Z"), State::Waiting));
    }

    #[test]
    fn a_question_asked_again_is_asked_again() {
        for kind in ["blocked", "approval"] {
            let mut asked = item(&format!("{kind}:r1"), Class::Question);
            asked.kind = kind.into();
            let known = after(&[], &pass(&[], &gathered(std::slice::from_ref(&asked)), T0));
            let known = after(&known, &pass(&known, &gathered(&[]), "2026-11-02T09:10:00Z"));
            let again = pass(&known, &gathered(&[asked]), "2026-11-02T09:11:00Z");
            assert!(matches!(again.as_slice(), [Change::Queued(_)]), "{kind}: {again:?}");
        }
    }

    fn settled_by_the_manager(message: &mut OwnerMessage, now: &str) {
        message.end_turn(Outcome::Settled { at: at(now), reason: "restarted it".into() }, at(now));
    }

    #[test]
    fn what_the_manager_settled_stays_quiet_for_as_long_as_its_source_reports_it() {
        let items = gathered(&[item("liveness_lost:demo/agent", Class::Question)]);
        let mut known = after(&[], &pass(&[], &items, T0));
        known[0].give_to_manager(at(T0));
        settled_by_the_manager(&mut known[0], "2026-11-02T09:05:00Z");
        for now in ["2026-11-02T09:06:00Z", "2026-11-09T09:00:00Z"] {
            assert!(pass(&known, &items, now).is_empty());
            assert_eq!((next_due(&known[0], &config(), at(now)), known[0].is_open()), (None, true), "{now}");
        }
        let gone = after(&known, &pass(&known, &gathered(&[]), "2026-11-09T09:00:00Z"));
        assert_eq!((gone[0].state, gone[0].settled_by.as_deref()), (State::Settled, Some("manager")));
        // And when it only flaps.
        let back = pass(&gone, &items, "2026-11-09T09:30:00Z");
        let [Change::Reopened(back)] = back.as_slice() else { panic!("{back:?}") };
        assert_eq!((back.state, next_due(back, &config(), at("2026-11-09T09:30:00Z"))), (State::WithManager, None));
    }

    #[test]
    fn what_the_owner_answered_stays_answered_while_its_source_still_reports_it() {
        let items = gathered(&[item("failed_exhausted:r1", Class::Question)]);
        let mut known = after(&[], &pass(&[], &items, T0));
        went(&mut known[0], "phone", true, at(T0));
        known[0].state = State::Answered;
        known[0].settled_by = Some("the owner".into());
        assert!(pass(&known, &items, "2026-11-02T12:00:00Z").is_empty());
        assert_eq!(next_due(&known[0], &config(), at("2026-11-02T12:00:00Z")), None, "nobody is reminded of what they decided");
        let gone = pass(&known, &gathered(&[]), "2026-11-02T12:00:00Z");
        assert!(matches!(gone.as_slice(), [Change::Settled(m)] if m.state == State::Answered && m.settled_by.as_deref() == Some("the owner")), "{gone:?}");
    }

    #[test]
    fn a_thing_that_goes_and_comes_back_undecided_is_the_managers_again_with_all_its_time() {
        let items = gathered(&[item("server:demo", Class::Question)]);
        let mut known = after(&[], &pass(&[], &items, T0));
        known[0].give_to_manager(at(T0));
        let known = after(&known, &pass(&known, &gathered(&[]), "2026-11-02T09:10:00Z"));
        let back = pass(&known, &items, "2026-11-02T09:40:00Z");
        let [Change::Reopened(back)] = back.as_slice() else { panic!("{back:?}") };
        assert_eq!((back.state, back.manager.as_ref().unwrap().since), (State::WithManager, at("2026-11-02T09:40:00Z")));
    }

    fn asked(run: &str, question: &str) -> OwnerItem {
        OwnerItem {
            kind: "blocked".into(),
            run_id: Some(run.into()),
            asked: Some(question.into()),
            actions: vec![crate::operations::Action::Answer],
            ..item(&format!("blocked:{run}:{question}"), Class::Question)
        }
    }

    #[test]
    fn a_later_attempt_that_asks_the_same_goes_on_under_the_first_message() {
        let handover = super::super::Handover { reason: "yours".into(), tried: Some("the docs".into()), choice: crate::choice::Choice::one_of(vec!["a".into(), "b".into()]), ..Default::default() };
        let mut known = after(&[], &pass(&[], &gathered(&[asked("r1", "0a0a0a0a")]), T0));
        known[0].end_turn(Outcome::Escalated { at: at(T0), handover }, at(T0));
        known[0].item.asked = Some("1b1b1b1b".into());
        went(&mut known[0], "phone", true, at(T0));
        let second = gathered(&[asked("r2", "0a0a0a0a")]);
        let mut changes = pass(&known, &second, "2026-11-02T09:10:00Z");
        assert_eq!(same_question(&mut changes, &[], at("2026-11-02T09:10:00Z")), [(known[0].id.clone(), "r1".to_string())]);
        let [Change::Reopened(on)] = changes.as_slice() else { panic!("{changes:?}") };
        assert_eq!((on.id.as_str(), on.item.key.as_str(), on.item.run_id.as_deref(), on.sends), (known[0].id.as_str(), "blocked:r2:0a0a0a0a", Some("r2"), 1));
        assert_eq!(on.item.asked.as_deref(), Some("1b1b1b1b"), "the question as it was put to the owner");
        assert_eq!(next_due(on, &config(), at("2026-11-02T09:10:00Z")), Some(at("2026-11-02T10:00:00Z")), "a reminder, when one was due anyway");

        // Settled by now, and its words gone: still the same question.
        let earlier = after(&known, &pass(&known, &gathered(&[]), "2026-11-02T09:10:00Z"));
        let mut days_later = pass(&[], &second, "2026-11-05T09:10:00Z");
        assert_eq!(same_question(&mut days_later, &earlier, at("2026-11-05T09:10:00Z")).len(), 1);
    }

    #[test]
    fn another_question_another_task_or_an_answered_one_is_a_new_message() {
        let now = at("2026-11-02T09:10:00Z");
        let mut known = after(&[], &pass(&[], &gathered(&[asked("r1", "0a0a0a0a")]), T0));
        went(&mut known[0], "phone", true, at(T0));
        let other_task = OwnerItem { task_id: Some("t2".into()), ..asked("r2", "0a0a0a0a") };
        for next in [asked("r2", "2c2c2c2c"), other_task] {
            let mut changes = pass(&known, &gathered(&[next]), "2026-11-02T09:10:00Z");
            assert!(same_question(&mut changes, &[], now).is_empty() && changes.len() == 2, "{changes:?}");
        }
        let mut answered = known.clone();
        answered[0].settle(State::Answered, "the owner", at("2026-11-02T09:05:00Z"));
        let mut changes = pass(&answered, &gathered(&[asked("r2", "0a0a0a0a")]), "2026-11-02T09:10:00Z");
        assert!(same_question(&mut changes, &answered, now).is_empty(), "a word was given, and the agent asks again");
        // The manager's answer never reached the first attempt: the second
        // one's question is asked from the start.
        known[0].manager = Some(super::super::ManagerTurn::new(at(T0)));
        known[0].end_turn(Outcome::Answered { at: at(T0) }, at(T0));
        let mut changes = pass(&known, &gathered(&[asked("r2", "0a0a0a0a")]), "2026-11-02T09:10:00Z");
        assert!(same_question(&mut changes, &[], now).is_empty());
    }

    #[test]
    fn a_rule_written_later_moves_what_is_already_waiting() {
        let known = after(&[], &pass(&[], &gathered(&[item("failed_exhausted:r1", Class::Question)]), T0));
        let silent = Gathered { items: Vec::new(), unread: BTreeSet::from(["operations".to_string()]) };
        let changes = sync(&known, &silent, &|_| Class::Update, at("2026-11-02T09:01:00Z"));
        assert!(matches!(changes.as_slice(), [Change::Refreshed(m)] if m.class == Class::Update && m.item.class == Class::Question), "{changes:?}");
    }

    #[test]
    fn what_was_put_in_by_hand_is_not_settled_for_having_no_source_but_not_kept_for_ever() {
        let mut note = item("notify:disk", Class::Update);
        note.source = SOURCE_NOTIFY.into();
        let mut known = vec![OwnerMessage::new(note, Class::Update, at(T0))];
        assert!(pass(&known, &gathered(&[]), "2026-12-24T09:00:00Z").is_empty(), "it still waits for its bundle");
        known[0].state = State::Failed;
        assert!(pass(&known, &gathered(&[]), "2026-11-16T09:00:00Z").is_empty());
        let gone = pass(&known, &gathered(&[]), "2026-11-16T09:00:01Z");
        assert!(matches!(gone.as_slice(), [Change::Settled(m)] if m.settled_by.as_deref() == Some("expired") && m.item.text.is_empty()));
    }
}
