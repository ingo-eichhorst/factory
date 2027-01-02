//! What L2 remembers between two looks at the sessions on this host (#468):
//! since when each is in its state, and what each was last said to have used.
//! In memory only. After a restart it is "at least since then" and "not asked
//! yet" until it is known again.

use crate::observer::{ObservedSession, ObservedState, StateSince};
use chrono::{DateTime, TimeDelta, Utc};
use factory_kernel::session_usage::SessionUsage;
use factory_kernel::{Observed, SessionRef};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

/// How long an answer about usage is shown before it is asked for again. Each
/// time starts the observer's plugin once per session.
const FRESH_FOR: TimeDelta = TimeDelta::seconds(60);

/// How long a question may be out before it counts as lost.
const ASKED_FOR: TimeDelta = TimeDelta::seconds(30);

/// How long after the last look somebody still counts as looking. An open page
/// asks again every half minute.
const LOOKS_FOR: TimeDelta = TimeDelta::seconds(90);

/// A session, as `SessionRef` tells one from another.
type Key = (String, String);

fn key(session: &ObservedSession) -> Key {
    (session.runtime.clone(), session.handle.clone())
}

/// One answer about what a session used, and when it was given.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub at: DateTime<Utc>,
    pub usage: Observed<SessionUsage>,
}

#[derive(Default)]
pub struct SessionMemory(Mutex<Remembered>);

#[derive(Default)]
struct Remembered {
    /// Whether the sessions were ever listed.
    begun: bool,
    states: BTreeMap<Key, (ObservedState, StateSince)>,
    readings: BTreeMap<Key, Reading>,
    asked: BTreeMap<Key, DateTime<Utc>>,
    looked_at: Option<DateTime<Utc>>,
}

impl SessionMemory {
    fn held(&self) -> std::sync::MutexGuard<'_, Remembered> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Say on each of `sessions`, which are all there are, since when it is in
    /// its state, and forget the ones that are gone.
    pub fn note(&self, sessions: &mut [ObservedSession], now: DateTime<Utc>) {
        let mut held = self.held();
        // At the first look nobody knows how long it has been like this.
        let at_least = !std::mem::replace(&mut held.begun, true);
        let before = std::mem::take(&mut held.states);
        for session in sessions.iter_mut() {
            let since = match before.get(&key(session)) {
                Some((state, since)) if *state == session.state => *since,
                _ => StateSince { at: now, at_least },
            };
            held.states.insert(key(session), (session.state, since));
            session.since = session.since.or(Some(since));
        }
        let Remembered {
            states,
            readings,
            asked,
            ..
        } = &mut *held;
        readings.retain(|session, _| states.contains_key(session));
        asked.retain(|session, _| states.contains_key(session));
    }

    pub fn reading(&self, session: &ObservedSession) -> Option<Reading> {
        self.held().readings.get(&key(session)).cloned()
    }

    /// Which of `sessions` are due to be asked what they used. The caller asks
    /// them: a second one that comes meanwhile is not given the same again.
    pub fn due(&self, sessions: Vec<SessionRef>, now: DateTime<Utc>) -> Vec<SessionRef> {
        let mut held = self.held();
        let Remembered {
            readings, asked, ..
        } = &mut *held;
        sessions
            .into_iter()
            .filter(|session| {
                let key = (session.runtime.clone(), session.handle.clone());
                let out = asked.get(&key).is_some_and(|at| now - *at < ASKED_FOR);
                let fresh = readings
                    .get(&key)
                    .is_some_and(|reading| now - reading.at < FRESH_FOR);
                if out || fresh {
                    return false;
                }
                asked.insert(key, now);
                true
            })
            .collect()
    }

    /// The answer to what `due` handed out.
    pub fn keep(&self, session: &SessionRef, usage: Observed<SessionUsage>, now: DateTime<Utc>) {
        let key = (session.runtime.clone(), session.handle.clone());
        let mut held = self.held();
        held.asked.remove(&key);
        // It may have gone while it was asked.
        if held.states.contains_key(&key) {
            held.readings.insert(key, Reading { at: now, usage });
        }
    }

    /// The sessions whose answer is still out, among `sessions`.
    pub fn out(&self, sessions: &[ObservedSession]) -> BTreeSet<String> {
        let held = self.held();
        sessions
            .iter()
            .filter(|s| held.asked.contains_key(&key(s)))
            .map(|s| s.handle.clone())
            .collect()
    }

    /// Somebody is looking at the sessions now.
    pub fn looked(&self, now: DateTime<Utc>) {
        self.held().looked_at = Some(now);
    }

    /// Whether somebody is. Nobody is told of a change, and no session is
    /// asked anything, for nobody.
    pub fn is_looked_at(&self, now: DateTime<Utc>) -> bool {
        self.held().looked_at.is_some_and(|at| now - at < LOOKS_FOR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).unwrap()
    }

    fn session(handle: &str, state: ObservedState) -> ObservedSession {
        ObservedSession {
            runtime: "herdr".into(),
            handle: handle.into(),
            harness: Some("claude".into()),
            state,
            since: None,
            cwd: None,
            owner: None,
            hints: None,
        }
    }

    fn reference(handle: &str) -> SessionRef {
        SessionRef {
            runtime: "herdr".into(),
            handle: handle.into(),
            meta: Default::default(),
        }
    }

    fn since(memory: &SessionMemory, seen: &[(&str, ObservedState)], now: i64) -> Vec<(i64, bool)> {
        let mut sessions: Vec<_> = seen
            .iter()
            .map(|(handle, state)| session(handle, *state))
            .collect();
        memory.note(&mut sessions, at(now));
        sessions
            .iter()
            .map(|s| s.since.unwrap())
            .map(|s| ((s.at - at(0)).num_seconds(), s.at_least))
            .collect()
    }

    #[test]
    fn a_state_keeps_its_beginning_until_it_changes() {
        use ObservedState::{Idle, Working};
        let memory = SessionMemory::default();
        assert_eq!(
            since(&memory, &[("a", Working)], 0),
            [(0, true)],
            "it may have been so for long"
        );
        assert_eq!(
            since(&memory, &[("a", Working), ("b", Idle)], 10),
            [(0, true), (10, false)],
            "b is new"
        );
        assert_eq!(
            since(&memory, &[("a", Idle), ("b", Idle)], 20),
            [(20, false), (10, false)]
        );
        assert_eq!(since(&memory, &[("b", Idle)], 30), [(10, false)]);
        assert_eq!(
            since(&memory, &[("a", Idle), ("b", Idle)], 40),
            [(40, false), (10, false)],
            "a went and came back"
        );
    }

    #[test]
    fn a_session_is_asked_once_a_minute_and_by_one_at_a_time() {
        let memory = SessionMemory::default();
        since(&memory, &[("a", ObservedState::Idle)], 0);
        let due = |now| memory.due(vec![reference("a")], at(now)).len();
        assert_eq!((due(0), due(1)), (1, 0), "it is being asked already");
        assert_eq!(memory.out(&[session("a", ObservedState::Idle)]).len(), 1);
        memory.keep(
            &reference("a"),
            Observed::known("stub", SessionUsage::nothing()),
            at(2),
        );
        assert!(memory.out(&[session("a", ObservedState::Idle)]).is_empty());
        assert_eq!((due(3), due(61), due(62)), (0, 0, 1));
        assert_eq!(
            (due(91), due(92)),
            (0, 1),
            "an answer that never came is asked for again"
        );
    }

    #[test]
    fn what_a_gone_session_used_is_forgotten_and_not_taken_up_again() {
        let memory = SessionMemory::default();
        since(&memory, &[("a", ObservedState::Idle)], 0);
        memory.keep(
            &reference("a"),
            Observed::known("stub", SessionUsage::nothing()),
            at(1),
        );
        assert!(memory.reading(&session("a", ObservedState::Idle)).is_some());
        since(&memory, &[], 2);
        memory.keep(
            &reference("a"),
            Observed::known("stub", SessionUsage::nothing()),
            at(3),
        );
        since(&memory, &[("a", ObservedState::Idle)], 4);
        assert!(
            memory.reading(&session("a", ObservedState::Idle)).is_none(),
            "another session in the same place"
        );
    }

    #[test]
    fn somebody_looks_for_as_long_as_an_open_page_takes_to_ask_again() {
        let memory = SessionMemory::default();
        assert!(!memory.is_looked_at(at(0)));
        memory.looked(at(0));
        assert!(memory.is_looked_at(at(89)) && !memory.is_looked_at(at(90)));
    }
}
