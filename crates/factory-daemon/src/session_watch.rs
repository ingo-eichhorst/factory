//! L2's eye on the sessions of this host (#468).
//!
//! One loop follows what the session observer says by itself, and looks every
//! half minute in case it says nothing. It keeps since when each session is in
//! its state. Nothing is written to the database, and the bus hears of a
//! change only while somebody has the sessions open.

use crate::engine::Engine;
use crate::l2_service::L2Service;
use chrono::Utc;
use factory_core::event::Event;
use factory_environment::observer::{ObservedChange, ObservedChanges, ObservedSession, Provider};
use factory_kernel::{ObservedSessionsFact, Provide, SessionRef, SessionUsageFact};
use futures_util::StreamExt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// How often to look when nobody says that anything changed.
const EVERY: Duration = Duration::from_secs(30);
/// The least time between two looks. What comes meanwhile is one change.
const APART: Duration = Duration::from_secs(1);
/// How many sessions are asked at once what they used. Each question may start
/// a program.
const AT_ONCE: usize = 4;

/// Who reads the session observer's facts from this daemon.
pub(crate) fn provider(engine: &Engine) -> Provider {
    engine.l2_service().observer_provider()
}

impl L2Service<'_> {
    /// Who answers about sessions: the observer `daemon.session_observer`
    /// names now, with what is remembered from before.
    pub(crate) fn observer_provider(&self) -> Provider {
        let name = self.wiring.snapshot().config.daemon.session_observer;
        Provider {
            observer: self.wiring.registry().observer(&name),
            memory: self.state.sessions.clone(),
        }
    }

    /// Ask those of `sessions` that are due what they used, and tell whoever
    /// is looking once all have answered. Who is asked is settled at once, and
    /// the asking itself is the future's: to wait for, or to let run. It is
    /// done when none of `sessions` is being asked any more, by anybody.
    pub(crate) fn ask_usage(
        &self,
        sessions: Vec<SessionRef>,
    ) -> impl Future<Output = ()> + Send + 'static {
        let (provider, bus) = (self.observer_provider(), self.wiring.bus().clone());
        let due = provider.memory.due(&sessions, Utc::now());
        async move {
            if !due.is_empty() {
                futures_util::stream::iter(due)
                    .for_each_concurrent(AT_ONCE, |question| async {
                        // Whatever goes wrong is in the answer, as its reason.
                        if let Ok(SessionUsageFact(told)) =
                            Provide::<SessionUsageFact>::get(&provider, &question.session).await
                        {
                            question.answer(told, Utc::now());
                        }
                    })
                    .await;
                bus.publish(Event::SessionsObserved { at: Utc::now() });
            }
            provider.memory.answered(&sessions).await;
        }
    }

    /// What a session costs changes all the time, and is nothing to look for
    /// when nobody does.
    fn is_worth_a_look(&self, change: &ObservedChange) -> bool {
        match change {
            ObservedChange::Sessions => true,
            ObservedChange::Usage(_) => self.state.sessions.is_looked_at(Utc::now()),
            ObservedChange::Accounts | ObservedChange::Access(_) => false,
        }
    }

    /// Look once. Says so on the bus when something is not as in `before` and
    /// somebody is there to see it.
    async fn look(&self, before: &mut Option<Vec<ObservedSession>>) {
        let Ok(ObservedSessionsFact(told)) =
            Provide::<ObservedSessionsFact>::get(&self.observer_provider(), &()).await
        else {
            return;
        };
        // Programs come and go all the time, and the list does not show them.
        let seen = told.value.map(|mut sessions| {
            sessions.iter_mut().for_each(|session| session.programs_in.clear());
            sessions
        });
        if seen != *before && self.state.sessions.is_looked_at(Utc::now()) {
            self.wiring
                .bus()
                .publish(Event::SessionsObserved { at: Utc::now() });
        }
        *before = seen;
    }
}

/// The next change, or never when the observer does not tell of any.
async fn next(changes: &mut Option<ObservedChanges>) -> Option<ObservedChange> {
    match changes {
        Some(changes) => changes.recv().await,
        None => std::future::pending().await,
    }
}

pub(crate) async fn run(engine: Arc<Engine>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let (mut changes, mut watched, mut seen) = (None, String::new(), None);
    loop {
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tick.tick() => {
                // Another observer may be named by now, and one that ended
                // its stream may have one again.
                let name = engine.factory_snapshot().config.daemon.session_observer;
                if changes.is_none() || watched != name {
                    changes = match engine.l2_service().observer_provider().observer {
                        Ok(observer) => observer.watch().await.unwrap_or_default(),
                        Err(_) => None,
                    };
                    watched = name;
                }
            }
            change = next(&mut changes) => match change {
                None => {
                    changes = None;
                    continue;
                }
                Some(change) if !engine.l2_service().is_worth_a_look(&change) => continue,
                Some(_) => {}
            },
        }
        engine.l2_service().look(&mut seen).await;
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(APART) => {}
        }
        // Everything said meanwhile is answered by one more look.
        while let Some(Ok(change)) = changes.as_mut().map(|changes| changes.try_recv()) {
            if engine.l2_service().is_worth_a_look(&change) {
                tick.reset_immediately();
            }
        }
    }
}

#[cfg(test)]
#[path = "session_watch_tests.rs"]
mod tests;
