//! Adapter seam: who can say what the agent sessions on this host are doing
//! and using (#467, ADR 0006 amendment 5). Called a *session observer*
//! wherever the name stands alone, so nobody takes it for the daemon's event
//! bus, which the code also calls an observer bus.
//!
//! An observer only looks. Starting, stopping and talking to a session stay
//! with the agent runtime (L3), and nothing an observer says may allow,
//! refuse or bill anything. It is never asked for, and never hands over,
//! what was said in a session.
//!
//! `Provider` publishes its answers as L2 facts. It is the one place that
//! decides what a missing, failing or silent observer means: the value is
//! unknown, with the reason. No run is held up or failed for it.

use crate::account_standings;
use crate::observed_sessions::SessionMemory;
use crate::sandbox_runtime::{read_usage, Teardown, META_KEY};
pub use factory_kernel::session_observation::{
    AccessOutcome, AccountStanding, ObservedSession, ObservedState, SessionAccess, SessionHints,
    SessionOwner, StateSince, ToolAccess,
};
use factory_kernel::session_usage::SessionUsage;
use factory_kernel::{
    AccountStandingsFact, FactProvider, FactoryError, Observed, ObservedSessionsFact, Provide,
    Result, SessionAccessFact, SessionRef, SessionUsageFact, L2,
};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

/// How long an observer has for one answer. Usage is read before a task is
/// handed over and on every run's way out, so a hanging observer must cost a
/// few seconds and an "unknown", never a stuck run.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// The name that switches observing off (`daemon.session_observer: none`).
pub const SWITCHED_OFF: &str = "none";

/// The source of what a sandboxed session's own harness wrote down.
const SANDBOX: &str = "sandbox";

/// Something changed, and what to ask again. Never the answer itself: a
/// change can be missed, so it is an early hint and asking stays the floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedChange {
    /// A session came, went or changed its state.
    Sessions,
    Accounts,
    /// The handle of the session that used something.
    Usage(String),
    Access(String),
}

/// A plain channel, like the runtime seam's event stream.
pub type ObservedChanges = tokio::sync::mpsc::Receiver<ObservedChange>;

/// The session observer. Every answer is a value, `Ok(None)` for "this
/// observer has no source for that", or an error whose message is kept as the
/// reason the value is unknown.
#[async_trait::async_trait]
pub trait Observer: Send + Sync {
    fn name(&self) -> &str;

    fn description(&self) -> String {
        format!("{} session observer", self.name())
    }

    /// What the harness sessions in this session have used so far, cumulative
    /// per harness session, in the #117 contract.
    async fn usage(&self, _session: &SessionRef) -> Result<Option<SessionUsage>> {
        Ok(None)
    }

    /// What runs on this host, whoever started it, with its owner labels
    /// where it carries any.
    async fn sessions(&self) -> Result<Option<Vec<ObservedSession>>> {
        Ok(None)
    }

    /// Which part of this host's sessions `sessions` can see at all, in
    /// words, when that is not every one of them.
    fn sees(&self) -> Option<&str> {
        None
    }

    /// How each AI account in use on this host stands.
    async fn accounts(&self) -> Result<Option<Vec<AccountStanding>>> {
        Ok(None)
    }

    /// What this session used of its tools, was allowed and was refused.
    async fn access(&self, _session: &SessionRef) -> Result<Option<SessionAccess>> {
        Ok(None)
    }

    /// Changes as they happen. `None` is an honest "ask me".
    async fn watch(&self) -> Result<Option<ObservedChanges>> {
        Ok(None)
    }
}

/// Observing switched off: it has a source for nothing.
pub struct NoObserver;

#[async_trait::async_trait]
impl Observer for NoObserver {
    fn name(&self) -> &str {
        SWITCHED_OFF
    }

    fn description(&self) -> String {
        "no session observer: what runs used is unknown".into()
    }
}

/// L2's live provider of what the chosen observer says.
pub struct Provider {
    /// The one `daemon.session_observer` names, or why there is none.
    pub observer: Result<Arc<dyn Observer>>,
    /// What L2 knows of the sessions from before.
    pub memory: Arc<SessionMemory>,
}

impl Provider {
    async fn ask<T, F>(&self, what: &str, ask: impl FnOnce(Arc<dyn Observer>) -> F) -> Observed<T>
    where
        F: Future<Output = Result<Option<T>>>,
    {
        let observer = match &self.observer {
            Ok(observer) => observer.clone(),
            Err(e) => return Observed::unknown(SWITCHED_OFF, e.to_string()),
        };
        let name = observer.name().to_string();
        match tokio::time::timeout(ANSWER_TIMEOUT, ask(observer)).await {
            Ok(Ok(Some(value))) => Observed::known(name, value),
            Ok(Ok(None)) if name == SWITCHED_OFF => Observed::unknown(
                name,
                format!("no session observer is switched on, so nobody can say its {what} (`daemon.session_observer: {SWITCHED_OFF}`)"),
            ),
            Ok(Ok(None)) => {
                let reason = format!("the {name} observer has no source for {what}");
                Observed::unknown(name, reason)
            }
            Ok(Err(e)) => Observed::unknown(name, e.to_string()),
            Err(_) => {
                let reason = format!("the {name} observer did not answer within {} seconds", ANSWER_TIMEOUT.as_secs());
                Observed::unknown(name, reason)
            }
        }
    }

    /// The usage of a session inside an OpenShell sandbox: what its own
    /// harness wrote there. An observer on this host sees the `openshell`
    /// client and never the harness in the VM, so none is asked. No document
    /// yet is an answer with no session in it, not a failure.
    async fn sandbox_usage(session: &SessionRef) -> Observed<SessionUsage> {
        let Some(sandbox) = Teardown::from_meta(&session.meta) else {
            return Observed::unknown(SANDBOX, "the session's sandbox record cannot be read");
        };
        match read_usage(&sandbox).await {
            Ok(None) => Observed::known(SANDBOX, SessionUsage::nothing()),
            Ok(Some(text)) => match SessionUsage::parse(&text) {
                Ok(usage) => Observed::known(SANDBOX, usage),
                Err(e) => Observed::unknown(SANDBOX, format!("the sandbox's own account: {e}")),
            },
            Err(e) => Observed::unknown(SANDBOX, e),
        }
    }
}

impl FactProvider for Provider {
    type Level = L2;
}

#[async_trait::async_trait]
impl Provide<SessionUsageFact> for Provider {
    type Query = SessionRef;
    type Value = SessionUsageFact;
    type Error = FactoryError;
    async fn get(&self, session: &SessionRef) -> Result<SessionUsageFact> {
        if session.meta.contains_key(META_KEY) {
            return Ok(SessionUsageFact(Self::sandbox_usage(session).await));
        }
        Ok(SessionUsageFact(self.ask("usage", |o| async move { o.usage(session).await }).await))
    }
}

#[async_trait::async_trait]
impl Provide<ObservedSessionsFact> for Provider {
    type Query = ();
    type Value = ObservedSessionsFact;
    type Error = FactoryError;
    async fn get(&self, _: &()) -> Result<ObservedSessionsFact> {
        let mut told = self.ask("sessions", |o| async move { o.sessions().await }).await;
        if let Some(sessions) = &mut told.value {
            self.memory.note(sessions, chrono::Utc::now());
        }
        Ok(ObservedSessionsFact(told))
    }
}

#[async_trait::async_trait]
impl Provide<AccountStandingsFact> for Provider {
    type Query = ();
    type Value = AccountStandingsFact;
    type Error = FactoryError;
    async fn get(&self, _: &()) -> Result<AccountStandingsFact> {
        let observer = self.observer.as_ref().map_or(SWITCHED_OFF, |o| o.name());
        let ask = async { account_standings::safe(self.ask("accounts", |o| async move { o.accounts().await }).await) };
        Ok(AccountStandingsFact(self.memory.accounts(observer, ask).await))
    }
}

#[async_trait::async_trait]
impl Provide<SessionAccessFact> for Provider {
    type Query = SessionRef;
    type Value = SessionAccessFact;
    type Error = FactoryError;
    async fn get(&self, session: &SessionRef) -> Result<SessionAccessFact> {
        Ok(SessionAccessFact(self.ask("access", |o| async move { o.access(session).await }).await))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_kernel::Facts;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn session() -> SessionRef {
        SessionRef { runtime: "stub".into(), handle: "pane".into(), meta: BTreeMap::new() }
    }

    /// A session whose sandbox answers `usage_read` with what `script` prints.
    fn sandboxed(script: Option<&str>) -> SessionRef {
        let teardown = json!({
            "sandbox": "factory-aaaabbbb", "state_dir": "/tmp/x", "cwd": "/tmp/x", "download_dir": "/tmp/x/download",
            "delete": ["true"], "usage_read": script.map(|s| ["/bin/sh", "-c", s]),
        });
        let mut session = session();
        session.meta.insert(META_KEY.into(), teardown.to_string());
        session
    }

    /// Answers what the test tells it to.
    enum Stub {
        Says(SessionUsage),
        Nothing,
        Fails,
        Hangs,
        /// For a sandboxed session: an observer must not be asked at all.
        MustNotBeAsked,
    }

    #[async_trait::async_trait]
    impl Observer for Stub {
        fn name(&self) -> &str {
            "stub"
        }
        async fn usage(&self, _: &SessionRef) -> Result<Option<SessionUsage>> {
            match self {
                Self::Says(usage) => Ok(Some(usage.clone())),
                Self::Nothing => Ok(None),
                Self::Fails => Err(FactoryError::adapter("stub", "its daemon is not running")),
                Self::Hangs => std::future::pending().await,
                Self::MustNotBeAsked => panic!("it sees the openshell client, not the harness"),
            }
        }
    }

    fn provider(observer: impl Observer + 'static) -> Provider {
        Provider { observer: Ok(Arc::new(observer)), memory: Default::default() }
    }

    async fn usage(provider: &Provider, session: &SessionRef) -> Observed<SessionUsage> {
        // Read the way L3 and L4 do, through the checked boundary.
        Facts::<factory_kernel::L4>::new().get::<SessionUsageFact, _>(provider, session).await.unwrap().0
    }

    #[tokio::test]
    async fn an_answer_is_published_with_the_name_of_who_gave_it() {
        let told = usage(&provider(Stub::Says(SessionUsage::nothing())), &session()).await;
        assert_eq!(told, Observed::known("stub", SessionUsage::nothing()));
    }

    #[tokio::test(start_paused = true)]
    async fn no_source_a_failure_and_silence_are_each_unknown_with_the_reason() {
        for (stub, reason) in [
            (Stub::Nothing, "the stub observer has no source for usage"),
            (Stub::Fails, "its daemon is not running"),
            (Stub::Hangs, "did not answer within 5 seconds"),
        ] {
            let told = usage(&provider(stub), &session()).await;
            assert_eq!(told.value, None);
            assert!(told.unknown.as_deref().unwrap().contains(reason), "{told:?}");
            assert_eq!(told.source, "stub");
        }
    }

    #[tokio::test]
    async fn switched_off_or_not_registered_says_so() {
        let told = usage(&provider(NoObserver), &session()).await;
        assert!(told.unknown.unwrap().contains("daemon.session_observer: none"));
        let missing = Provider {
            observer: Err(FactoryError::NoSuchAdapter { kind: "observer", name: "x".into(), available: "herdr".into() }),
            memory: Default::default(),
        };
        let told = usage(&missing, &session()).await;
        assert!(told.value.is_none() && told.unknown.unwrap().contains("herdr"));
    }

    #[tokio::test]
    async fn what_an_observer_never_learned_is_not_supported_rather_than_empty() {
        let p = provider(Stub::Nothing);
        let people = Facts::<factory_kernel::People>::new();
        let sessions = people.get::<ObservedSessionsFact, _>(&p, &()).await.unwrap().0;
        assert!(sessions.value.is_none() && sessions.unknown.unwrap().contains("no source for sessions"));
        let accounts = people.get::<AccountStandingsFact, _>(&p, &()).await.unwrap().0;
        assert!(accounts.value.is_none() && accounts.unknown.unwrap().contains("no source for accounts"));
        let access = people.get::<SessionAccessFact, _>(&p, &session()).await.unwrap().0;
        assert!(access.value.is_none() && access.unknown.unwrap().contains("no source for access"));
        assert!(Stub::Nothing.watch().await.unwrap().is_none(), "ask me");
    }

    #[tokio::test]
    async fn a_sandboxed_session_is_asked_for_its_own_account_and_never_the_observer() {
        let own = r#"{"schema":1,"sessions":[{"session_id":"s1","adapter":"claude-code","cost":{"usd":1.25,"pricing_source":"claude-code@2"}}]}"#;
        let echo = format!("echo '{own}'");
        for p in [provider(Stub::MustNotBeAsked), provider(NoObserver)] {
            let told = usage(&p, &sandboxed(Some(&echo))).await;
            assert_eq!(told.source, "sandbox");
            let session = told.value.unwrap().sessions.remove(0);
            assert_eq!(session.cost.usd, Some(1.25));
            assert_eq!(session.tokens.total(), None);
            let none_yet = usage(&p, &sandboxed(Some("true"))).await;
            assert!(none_yet.value.unwrap().sessions.is_empty(), "no document yet is an answer, not a failure");
        }
    }

    #[tokio::test]
    async fn a_sandbox_that_cannot_say_is_unknown_with_the_reason_never_a_zero() {
        let p = provider(Stub::MustNotBeAsked);
        let mut unreadable = session();
        unreadable.meta.insert(META_KEY.into(), "{}".into());
        for (session, reason) in [
            (sandboxed(Some("echo gateway gone >&2; exit 3")), "gateway gone"),
            (sandboxed(Some("echo not json")), "not JSON"),
            (sandboxed(None), "nothing in this run's sandbox reports"),
            (unreadable, "sandbox record cannot be read"),
        ] {
            let told = usage(&p, &session).await;
            assert!(told.value.is_none() && told.unknown.as_deref().unwrap().contains(reason), "{told:?}");
        }
    }
}
