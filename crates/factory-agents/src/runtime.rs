use factory_kernel::LaunchSpec;
use factory_kernel::Result;
use factory_kernel::SessionRef;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Names and values to write on a session. `None` takes the name away.
pub type SessionLabels = std::collections::BTreeMap<String, Option<String>>;

/// How long writing them may take. They are for whoever looks from outside,
/// so nothing waits long for them.
const LABEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// What Factory writes on a session of its own (#468): the agent, and the run
/// while one is going.
pub fn owner_labels(scope: &str, agent: &str, run: Option<&str>) -> SessionLabels {
    let word = |name: &str, value: Option<&str>| (format!("owner_{name}"), value.map(String::from));
    [
        word("system", Some(factory_kernel::SessionOwner::FACTORY)),
        word("scope", Some(scope)),
        word("agent", Some(agent)),
        word("run", run),
    ]
    .into()
}

/// What it takes away when the run is over.
pub fn run_is_over() -> SessionLabels {
    [("owner_run".to_string(), None)].into()
}

/// Write `labels` on `session`, and say whether there is nothing left to try.
/// A session works as well without them, so a failure is only logged.
pub async fn write_labels(runtime: &dyn AgentRuntime, session: &SessionRef, labels: &SessionLabels) -> bool {
    let problem = match tokio::time::timeout(LABEL_TIMEOUT, runtime.label(session, labels)).await {
        Ok(Ok(_)) => return true,
        Ok(Err(e)) => e.to_string(),
        Err(_) => format!("no answer within {} s", LABEL_TIMEOUT.as_secs()),
    };
    tracing::debug!(session = %session.handle, "could not write on the session whose it is: {problem}");
    false
}

/// One process in the foreground of a session, as its runtime sees it --
/// what a harness is asked about its own live conversation by
/// (`Agent::live_conversation`). Only what the runtime says: never a guess
/// from a process table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionProcess {
    pub pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartRequest {
    /// What this session is for -- a run id or a standing agent's id. Used in
    /// logs, not by the runtime.
    pub id: String,
    /// The Factory scope this session belongs to -- the grouping a runtime
    /// that wants one place per scope (one herdr workspace, for instance)
    /// should resolve or create. `#[serde(default)]` because `StartRequest`
    /// crosses the out-of-process plugin protocol: an older caller or plugin
    /// that never set this must still deserialize, and a runtime seeing it
    /// empty should fall back to something sensible rather than panic.
    #[serde(default)]
    pub scope: String,
    /// The name the runtime should give the agent, if it names agents. This is
    /// what `attach_command` will point at, so it wants to be readable.
    pub name: String,
    /// Human-readable label for this session's place within its scope's
    /// grouping -- a herdr tab, for instance. An agent's name, or a task's
    /// title.
    pub label: String,
    pub cwd: PathBuf,
    pub launch: LaunchSpec,
}

/// What the runtime can see about a session from the outside. This is a
/// liveness signal, not a completion signal -- a runtime that infers state from
/// a terminal's appearance will be wrong sometimes, so the daemon only uses
/// this to notice sessions that died or went quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeStatus {
    Starting,
    Idle,
    Working,
    Blocked,
    /// The session is no longer there, or the harness in it is not: a
    /// terminal with nothing left in it but its shell will never answer.
    Gone,
    Unknown,
}

impl RuntimeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Gone => "gone",
            Self::Unknown => "unknown",
        }
    }

    /// Anything unrecognised is `Unknown` rather than an error: a runtime is
    /// free to grow a state we have never heard of, and a chart that says
    /// "unknown" is better than one that refuses to draw.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "starting" => Self::Starting,
            "idle" => Self::Idle,
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "gone" => Self::Gone,
            _ => Self::Unknown,
        }
    }
}

/// How a `RuntimeStatus` was arrived at. `RuntimeStatus` on its own cannot
/// tell a harness that told the runtime the truth apart from a runtime that
/// guessed from the pane's appearance, and that difference is the whole of
/// what makes `Blocked` safe to act on -- see issue #7 and `AGENTS.md`'s "a
/// task's status comes from the agent calling `factory task report`, never
/// from looking at a terminal and guessing".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusSource {
    /// The harness told the runtime through a lifecycle hook. This is a
    /// report.
    Reported,
    /// The runtime guessed from the terminal's appearance. This is a guess.
    Inferred,
    /// The runtime does not say which it did.
    Unknown,
}

impl StatusSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Inferred => "inferred",
            Self::Unknown => "unknown",
        }
    }

    /// Anything unrecognised is `Unknown`, the same convention `RuntimeStatus`
    /// uses just above: a runtime is free to grow a provenance nobody has
    /// named yet, and "we don't know how it knows" is the honest answer to
    /// that, not a parse error.
    pub fn parse(raw: &str) -> Self {
        match raw {
            "reported" => Self::Reported,
            "inferred" => Self::Inferred,
            _ => Self::Unknown,
        }
    }
}

/// A status plus how much Factory is allowed to trust it. Only a `Reported`
/// `Blocked` is a fact the daemon may act on; an `Inferred` or `Unknown` one
/// is a suspicion, and stays one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusReport {
    pub status: RuntimeStatus,
    pub source: StatusSource,
}

/// Whether Factory can reach the runtime connection behind an adapter. This
/// is deliberately about the connection, not any agent session on it: a
/// healthy runtime can host no agents, and an unhealthy one says nothing
/// about whether a task finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeConnectionState {
    Healthy,
    Stopped,
    Unreachable,
    Incompatible,
    Degraded,
    /// The adapter does not implement connection diagnostics.
    Unsupported,
    /// The adapter answered, but its diagnostic could not be understood.
    Error,
}

/// One side of a runtime connection. A stopped runtime has a client but no
/// server peer, so each peer is optional in the diagnostic below.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimePeer {
    pub version: String,
    pub protocol: u32,
}

/// Runtime-neutral, safe-to-display connection facts. Concrete adapters own
/// the probe and translate into this vocabulary; neither the daemon nor a UI
/// should know the shape of a Herdr response (or any future runtime's).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeConnectionDiagnostic {
    pub state: RuntimeConnectionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<RuntimePeer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<RuntimePeer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restart_needed: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl RuntimeConnectionDiagnostic {
    pub fn unsupported() -> Self {
        Self {
            state: RuntimeConnectionState::Unsupported,
            session: None,
            endpoint: None,
            client: None,
            server: None,
            compatible: None,
            restart_needed: None,
            capabilities: Vec::new(),
            error: Some("this runtime does not report connection diagnostics".into()),
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            state: RuntimeConnectionState::Error,
            error: Some(message.into()),
            ..Self::unsupported()
        }
    }

    pub fn unreachable(message: impl Into<String>) -> Self {
        Self {
            state: RuntimeConnectionState::Unreachable,
            error: Some(message.into()),
            ..Self::unsupported()
        }
    }
}

/// One frame of a session's screen: what a person attached to it would be
/// looking at right now.
///
/// The frame is the rendered grid, not a byte stream -- the runtime has already
/// applied every cursor move and scroll, and what is left is text plus colour.
/// That is why it can be polled: each frame stands alone, so a dropped one
/// costs nothing and a late viewer needs no replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Screen {
    pub cols: u16,
    pub rows: u16,
    /// The visible grid, one line per row, carrying SGR escapes for colour.
    pub frame: String,
}

/// A push from a runtime that can push, rather than only answer when asked.
/// Narrow, and about sessions rather than panes -- this vocabulary must never
/// grow the nouns of whichever runtime happens to implement it. A variant is
/// added because the daemon needs it, not because one runtime's protocol
/// happens to have it.
#[derive(Debug, Clone)]
pub struct RuntimeEvent {
    pub session: SessionRef,
    pub kind: RuntimeEventKind,
}

#[derive(Debug, Clone)]
pub enum RuntimeEventKind {
    /// The session's liveness changed. Carries `RuntimeStatus`, which already
    /// degrades anything unrecognised to `Unknown` rather than erroring, so a
    /// push naming a state core has never heard of still lands somewhere
    /// sane.
    StatusChanged(RuntimeStatus),
    /// The session produced output. Nothing reads this yet -- output is a
    /// second pass, coalesced, once there is something to judge the volume
    /// against: unthrottled, it would blow the activity view's 500-row
    /// client-side window in seconds.
    OutputMoved,
    /// The session is no longer there.
    SessionGone,
}

/// A stream of a runtime's own pushes. A plain channel rather than a `Stream`
/// trait object -- nothing downstream needs combinators, and this way core
/// gains no dependency to get it.
pub type RuntimeEventStream = tokio::sync::mpsc::Receiver<RuntimeEvent>;

/// Adapter seam 2: where agents actually run. Opens a session, hands it a
/// prompt, and can be asked whether it is still alive.
#[async_trait::async_trait]
pub trait AgentRuntime: Send + Sync {
    fn name(&self) -> &str;

    fn description(&self) -> String {
        format!("{} runtime", self.name())
    }

    /// Facts about the runtime connection itself, when this adapter can
    /// provide them. Unsupported is an honest answer and keeps existing and
    /// out-of-process implementations source-compatible. Probe failures are
    /// returned as errors so the daemon can isolate them to one diagnostic
    /// card rather than fail a whole request.
    async fn connection_diagnostic(&self) -> Result<RuntimeConnectionDiagnostic> {
        Ok(RuntimeConnectionDiagnostic::unsupported())
    }

    /// Bring up a session with the agent running in it, ready for input.
    async fn start(&self, req: &StartRequest) -> Result<SessionRef>;

    /// Submit text to a session that is already up.
    async fn submit(&self, session: &SessionRef, text: &str) -> Result<()>;

    async fn status(&self, session: &SessionRef) -> Result<RuntimeStatus>;

    /// `status`, plus whether it is a report or a guess. Deliberately a
    /// separate method rather than a change to `status`'s return type --
    /// `status` is a public seam `examples/plugins` and every existing
    /// runtime already implement, and this default keeps all of them
    /// compiling and correct: a runtime that never says how it knows is
    /// honestly `Unknown`, not silently `Reported`.
    async fn status_report(&self, session: &SessionRef) -> Result<StatusReport> {
        Ok(StatusReport {
            status: self.status(session).await?,
            source: StatusSource::Unknown,
        })
    }

    /// Type literal text into the session without submitting it.
    async fn send_text(&self, session: &SessionRef, text: &str) -> Result<()>;

    /// Press keys: `enter`, `esc`, `up`, `down`, `ctrl-c`, and whatever else
    /// the runtime names. This is how a person answers a prompt the agent is
    /// sitting on without leaving the page.
    async fn send_keys(&self, session: &SessionRef, keys: &[String]) -> Result<()>;

    /// Whether text submitted to this session reaches an agent's input box.
    /// `false`, the default, is the safe answer of a runtime that cannot
    /// tell: a bare shell would run the text as a command. Asked before
    /// Factory types something nobody at the session asked for.
    fn takes_messages(&self, _session: &SessionRef) -> bool {
        false
    }
    /// The command a person types to get into this session themselves, when
    /// the runtime can name one. `None` is an honest answer -- better than a
    /// command that will not work.
    fn attach_command(&self, _session: &SessionRef) -> Option<String> {
        None
    }

    /// Recent terminal output, for the UI and for post-mortems.
    async fn read(&self, session: &SessionRef, lines: u32) -> Result<String>;

    /// The screen as it looks now, for a viewer that wants the terminal rather
    /// than the transcript. `None` is an honest answer from a runtime that can
    /// only produce scrollback -- the caller falls back to `read`.
    async fn screen(&self, _session: &SessionRef) -> Result<Option<Screen>> {
        Ok(None)
    }

    /// Events this runtime pushes on its own, for one that can. `None` is an
    /// honest "poll me" -- exactly what happens today -- not a failure:
    /// an out-of-process runtime cannot offer this yet (`proxy.rs` has no
    /// runtime proxy, and the plugin host is request/response with no
    /// notification path) and should not have to pretend otherwise. The poll
    /// stays the floor underneath this either way: a subscription that later
    /// drops falls back to it rather than the daemon going quiet.
    async fn watch(&self) -> Result<Option<RuntimeEventStream>> {
        Ok(None)
    }

    /// Write on the session whose it is, where anything that looks at it from
    /// outside can read it (#468): `None` takes a label away. Hints for
    /// whoever shows sessions, never a permission. `false`, the default, is
    /// a runtime that has no place for them.
    async fn label(&self, _session: &SessionRef, _labels: &SessionLabels) -> Result<bool> {
        Ok(false)
    }

    /// The processes in the foreground of this session now, harness first
    /// when the runtime can tell. Empty, the default, is the honest answer
    /// of a runtime that cannot see them; an error is one that could and
    /// did not answer. Asked for a harness that keeps its live conversation
    /// id by process: by `factory agent restart`, and by the supervisor,
    /// which notes the conversation a standing agent would come back on.
    async fn processes(&self, _session: &SessionRef) -> Result<Vec<SessionProcess>> {
        Ok(Vec::new())
    }

    /// The conversation the agent in this session told the runtime it is in:
    /// an id, or the path of its file. `None`, the default, when nothing did.
    /// Cheap, unlike asking the session observer (L2) what the session used:
    /// an open chat page asks every few seconds.
    async fn conversation(&self, _session: &SessionRef) -> Result<Option<String>> {
        Ok(None)
    }

    async fn stop(&self, session: &SessionRef) -> Result<()>;

    /// Take away what a session that went `Gone` on its own left behind --
    /// the terminal its harness ran in, with nothing in it but a shell -- once
    /// another has taken its place. Unlike `stop` it touches nothing else, and
    /// nothing at all while anything is still running there. The default is a
    /// runtime that leaves nothing behind.
    async fn clear_remains(&self, _session: &SessionRef) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_source_round_trips_through_its_wire_string() {
        for s in [
            StatusSource::Reported,
            StatusSource::Inferred,
            StatusSource::Unknown,
        ] {
            assert_eq!(StatusSource::parse(s.as_str()), s);
        }
    }

    #[test]
    fn an_unrecognised_status_source_parses_to_unknown_rather_than_erroring() {
        // The same convention as `RuntimeStatus::parse`: a runtime is free to
        // grow a provenance nobody named yet, and that is not a parse error.
        assert_eq!(
            StatusSource::parse("guessed-from-tea-leaves"),
            StatusSource::Unknown
        );
    }

    /// A runtime that only ever implements what the trait required before
    /// this issue -- every runtime that existed until now, and any plugin
    /// written against the old seam.
    struct BareRuntime;

    #[async_trait::async_trait]
    impl AgentRuntime for BareRuntime {
        fn name(&self) -> &str {
            "bare"
        }
        async fn start(&self, _req: &StartRequest) -> Result<SessionRef> {
            unimplemented!("not exercised by this test")
        }
        async fn submit(&self, _session: &SessionRef, _text: &str) -> Result<()> {
            unimplemented!("not exercised by this test")
        }
        async fn status(&self, _session: &SessionRef) -> Result<RuntimeStatus> {
            Ok(RuntimeStatus::Blocked)
        }
        async fn send_text(&self, _session: &SessionRef, _text: &str) -> Result<()> {
            unimplemented!("not exercised by this test")
        }
        async fn send_keys(&self, _session: &SessionRef, _keys: &[String]) -> Result<()> {
            unimplemented!("not exercised by this test")
        }
        async fn read(&self, _session: &SessionRef, _lines: u32) -> Result<String> {
            unimplemented!("not exercised by this test")
        }
        async fn stop(&self, _session: &SessionRef) -> Result<()> {
            unimplemented!("not exercised by this test")
        }
    }

    fn session() -> SessionRef {
        SessionRef {
            runtime: "bare".into(),
            handle: "h".into(),
            meta: Default::default(),
        }
    }

    #[tokio::test]
    async fn the_default_status_report_calls_through_to_status_and_says_unknown() {
        let report = BareRuntime.status_report(&session()).await.unwrap();
        assert_eq!(
            report.status,
            RuntimeStatus::Blocked,
            "still answers what status() says"
        );
        assert_eq!(
            report.source,
            StatusSource::Unknown,
            "a runtime that never says how it knows must not come out Reported"
        );
    }

    #[tokio::test]
    async fn an_existing_runtime_without_a_probe_is_honestly_unsupported() {
        let diagnostic = BareRuntime.connection_diagnostic().await.unwrap();
        assert_eq!(diagnostic.state, RuntimeConnectionState::Unsupported);
        assert!(diagnostic.client.is_none());
        assert!(diagnostic.server.is_none());
    }
}

/// How the L3 provider finds the runtime a session runs on, by the name the session carries. The registry that holds
/// the runtimes lives above this crate and implements it.
pub trait RuntimeDirectory: Send + Sync {
    fn runtime(&self, name: &str) -> Option<std::sync::Arc<dyn AgentRuntime>>;
}

/// L3's provider for `SessionStatusFact`: ask the session's runtime what it is doing and where it learned that. An
/// unknown runtime or a failed read is `unknown` / `unknown`, never an error.
pub struct StatusProvider<'a> {
    pub runtimes: &'a dyn RuntimeDirectory,
}
impl factory_kernel::FactProvider for StatusProvider<'_> {
    type Level = factory_kernel::L3;
}
#[async_trait::async_trait]
impl factory_kernel::Provide<factory_kernel::SessionStatusFact> for StatusProvider<'_> {
    type Query = SessionRef;
    type Value = factory_kernel::SessionStatusFact;
    type Error = factory_kernel::FactoryError;
    async fn get(&self, session: &SessionRef) -> Result<Self::Value> {
        let unknown = StatusReport { status: RuntimeStatus::Unknown, source: StatusSource::Unknown };
        let report = match self.runtimes.runtime(&session.runtime) {
            Some(runtime) => runtime.status_report(session).await.unwrap_or(unknown),
            None => unknown,
        };
        Ok(factory_kernel::SessionStatusFact {
            status: report.status.as_str().to_string(),
            source: format!("{:?}", report.source),
        })
    }
}
