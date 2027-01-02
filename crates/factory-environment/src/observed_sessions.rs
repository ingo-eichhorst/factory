//! What L2 remembers between two looks at the sessions on this host (#468):
//! since when each is in its state, and what each was last said to have used.
//! In memory only. After a restart it is "at least since then" and "not asked
//! yet" until it is known again.

use crate::observer::{AccountStanding, ObservedSession, ObservedState, StateSince};
use chrono::{DateTime, TimeDelta, Utc};
use factory_kernel::session_usage::SessionUsage;
use factory_kernel::{Observed, SessionRef};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio::time::Instant;

/// How long an answer about usage is shown before it is asked for again. Each
/// time starts the observer's plugin once per session.
const FRESH_FOR: TimeDelta = TimeDelta::seconds(60);

/// How long an answer about the accounts stands for the next one who asks.
const ACCOUNTS_FOR: std::time::Duration = std::time::Duration::from_secs(60);

/// How long ago the last listing may be for a change since then to have
/// happened just now. Whoever follows the sessions lists them every half
/// minute; after a longer silence nobody knows when it happened.
const FOLLOWED_FOR: TimeDelta = TimeDelta::seconds(90);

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

/// A session that is being asked what it used. Nobody else is given the same
/// one until this is answered or dropped, as it is when whoever asked left.
pub struct Question {
    memory: Arc<SessionMemory>,
    pub session: SessionRef,
}

impl Question {
    pub fn answer(self, usage: Observed<SessionUsage>, now: DateTime<Utc>) {
        let key = (self.session.runtime.clone(), self.session.handle.clone());
        let mut held = self.memory.held();
        // It may have gone while it was asked.
        if held.states.contains_key(&key) {
            held.readings.insert(key, Reading { at: now, usage });
        }
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        let key = (self.session.runtime.clone(), self.session.handle.clone());
        self.memory.held().asked.remove(&key);
        self.memory.over.notify_waiters();
    }
}

#[derive(Default)]
pub struct SessionMemory {
    remembered: Mutex<Remembered>,
    /// Told each time a question is over.
    over: Notify,
    /// The last answer about the accounts, by which observer and when.
    accounts: tokio::sync::Mutex<Option<(String, Instant, AccountsTold)>>,
}

type AccountsTold = Observed<Vec<AccountStanding>>;

#[derive(Default)]
struct Remembered {
    /// When the sessions were last listed.
    listed: Option<DateTime<Utc>>,
    states: BTreeMap<Key, (ObservedState, StateSince)>,
    readings: BTreeMap<Key, Reading>,
    asked: BTreeSet<Key>,
    looked_at: Option<DateTime<Utc>>,
}

impl SessionMemory {
    fn held(&self) -> std::sync::MutexGuard<'_, Remembered> {
        self.remembered.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Say on each of `sessions`, which are all there are, since when it is in
    /// its state, and forget the ones that are gone.
    pub fn note(&self, sessions: &mut [ObservedSession], now: DateTime<Utc>) {
        let mut held = self.held();
        // At the first look, and at the first one after a silence, nobody
        // knows how long it has been like this.
        let last = held.listed.replace(now);
        let at_least = last.is_none_or(|last| now - last > FOLLOWED_FOR);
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
            states, readings, ..
        } = &mut *held;
        readings.retain(|session, _| states.contains_key(session));
    }

    /// What was said of the accounts within the last minute, or else what
    /// `ask` answers. Every task that waits for one asks on every tick, so
    /// those that come meanwhile get the same answer.
    pub(crate) async fn accounts(&self, observer: &str, ask: impl Future<Output = AccountsTold>) -> AccountsTold {
        let mut last = self.accounts.lock().await;
        if let Some((by, at, told)) = &*last {
            if by == observer && at.elapsed() < ACCOUNTS_FOR {
                return told.clone();
            }
        }
        let told = ask.await;
        *last = Some((observer.to_string(), Instant::now(), told.clone()));
        told
    }

    pub fn reading(&self, session: &ObservedSession) -> Option<Reading> {
        self.held().readings.get(&key(session)).cloned()
    }

    /// Which of `sessions` are due to be asked what they used. The caller asks
    /// them: a second one that comes meanwhile is not given the same again.
    pub fn due(self: &Arc<Self>, sessions: &[SessionRef], now: DateTime<Utc>) -> Vec<Question> {
        let mut held = self.held();
        let Remembered {
            readings, asked, ..
        } = &mut *held;
        sessions
            .iter()
            .filter(|session| {
                let key = (session.runtime.clone(), session.handle.clone());
                let fresh = readings
                    .get(&key)
                    .is_some_and(|reading| now - reading.at < FRESH_FOR);
                !fresh && asked.insert(key)
            })
            .map(|session| Question {
                memory: self.clone(),
                session: session.clone(),
            })
            .collect()
    }

    /// Wait until none of `sessions` is being asked any more, by anybody.
    pub async fn answered(&self, sessions: &[SessionRef]) {
        let mut over = std::pin::pin!(self.over.notified());
        loop {
            // Listening before looking, so that no answer falls between.
            over.as_mut().enable();
            let out = {
                let held = self.held();
                let is_out =
                    |s: &SessionRef| held.asked.contains(&(s.runtime.clone(), s.handle.clone()));
                sessions.iter().any(is_out)
            };
            if !out {
                return;
            }
            over.as_mut().await;
            over.set(self.over.notified());
        }
    }

    /// The sessions whose answer is still out, among `sessions`.
    pub fn out(&self, sessions: &[ObservedSession]) -> BTreeSet<String> {
        let held = self.held();
        sessions
            .iter()
            .filter(|s| held.asked.contains(&key(s)))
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

    fn nothing() -> Observed<SessionUsage> {
        Observed::known("stub", SessionUsage::nothing())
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
        assert_eq!(
            since(&memory, &[("a", Working), ("b", Idle)], 131),
            [(131, true), (10, false)],
            "nobody looked for a while, so a may have changed long ago"
        );
        assert_eq!(
            since(&memory, &[("a", Working), ("b", Working)], 161),
            [(131, true), (161, false)]
        );
    }

    #[test]
    fn a_session_is_asked_once_a_minute_and_by_one_at_a_time() {
        let memory = Arc::new(SessionMemory::default());
        since(&memory, &[("a", ObservedState::Idle)], 0);
        let due = |now| memory.due(&[reference("a")], at(now));
        let out = || memory.out(&[session("a", ObservedState::Idle)]).len();
        let question = due(0).remove(0);
        assert_eq!(
            (due(500).len(), out()),
            (0, 1),
            "it is being asked already, however long that takes"
        );
        question.answer(nothing(), at(502));
        assert_eq!(out(), 0);
        assert_eq!((due(503).len(), due(561).len()), (0, 0), "it is known");
        drop(due(562).remove(0));
        assert_eq!(
            (out(), due(563).len()),
            (0, 1),
            "whoever asked went away without an answer"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn what_somebody_else_asked_can_be_waited_for() {
        let memory = Arc::new(SessionMemory::default());
        since(
            &memory,
            &[("a", ObservedState::Idle), ("b", ObservedState::Idle)],
            0,
        );
        let (a, b) = ([reference("a")], [reference("b")]);
        memory.answered(&a).await;
        let mut questions = memory.due(&[reference("a"), reference("b")], at(1));
        let waits = |sessions| {
            let memory = memory.clone();
            async move {
                tokio::time::timeout(
                    std::time::Duration::from_secs(60),
                    memory.answered(sessions),
                )
                .await
                .is_err()
            }
        };
        assert!(waits(&a).await);
        questions.remove(0).answer(nothing(), at(2));
        assert!(!waits(&a).await && waits(&b).await, "only a has answered");
        let (waited, ()) = tokio::join!(waits(&b), async { drop(questions) });
        assert!(!waited, "told while it waits");
    }

    #[tokio::test(start_paused = true)]
    async fn the_accounts_are_asked_once_a_minute_however_many_want_to_know() {
        let memory = SessionMemory::default();
        let asked = std::sync::atomic::AtomicU32::new(0);
        let (memory, asked) = (&memory, &asked);
        let ask = |observer: &'static str| {
            memory.accounts(observer, async move {
                let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                tokio::time::sleep(std::time::Duration::from_secs(4)).await;
                Observed::unknown(observer, format!("answer {n}"))
            })
        };
        let (first, second) = tokio::join!(ask("stub"), ask("stub"));
        assert_eq!((first.unknown.as_deref(), &first), (Some("answer 1"), &second), "both waited for one answer");
        tokio::time::advance(ACCOUNTS_FOR - std::time::Duration::from_secs(1)).await;
        assert_eq!(ask("stub").await, first, "one that failed is not asked again at once either");
        assert_eq!(ask("other").await.unknown.as_deref(), Some("answer 2"), "another observer is another answer");
        tokio::time::advance(ACCOUNTS_FOR).await;
        assert_eq!(ask("other").await.unknown.as_deref(), Some("answer 3"));
    }

    #[test]
    fn what_a_gone_session_used_is_forgotten_and_not_taken_up_again() {
        let memory = Arc::new(SessionMemory::default());
        since(&memory, &[("a", ObservedState::Idle)], 0);
        let ask = |now| memory.due(&[reference("a")], at(now)).remove(0);
        ask(0).answer(nothing(), at(1));
        assert!(memory.reading(&session("a", ObservedState::Idle)).is_some());
        let late = ask(61);
        since(&memory, &[], 62);
        late.answer(nothing(), at(63));
        since(&memory, &[("a", ObservedState::Idle)], 64);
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
