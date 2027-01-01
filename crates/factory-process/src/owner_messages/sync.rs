//! What one look at the sources changes in the outbox (`#463`). Pure.

use super::{Class, OwnerItem, OwnerMessage, State, SOURCE_NOTIFY};
use chrono::{DateTime, Duration, Utc};
use std::collections::{BTreeMap, BTreeSet};

/// How long after it was settled the same thing may come back without being
/// news: an agent that flaps, a server that is down every other minute.
pub const FLAP_MINUTES: i64 = 60;
/// How long the text of a `factory notify owner` that is not on its way any
/// more stays in the list.
pub const NOTIFY_KEEP_DAYS: i64 = 14;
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
            None => next.settle(State::Settled, "source", now),
        }
        if !next.is_open() {
            changes.push(Change::Settled(next));
            continue;
        }
        next.digest = next.item.digest();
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
        next.digest = item.digest();
        next.class = class;
        next.settled_at = None;
        next.settled_by = None;
        if next.sends > 0 {
            next.state = State::Sent;
        } else {
            // It was gone before anything was said: what is due is timed
            // from its return, not from a bundle it was rightly left out of.
            next.state = State::Waiting;
            next.created_at = now;
            next.rounds = 0;
            next.attempts = 0;
        }
        changes.push(Change::Reopened(next));
    }
    changes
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
