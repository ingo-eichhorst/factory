//! What a session observer says about the agent sessions on this host (#467):
//! figures, states, ids and fixed codes, never anything a session said.
//!
//! An answer is for display and as evidence. Nothing may be allowed, refused
//! or billed on the word of one: a label can be written by anybody who can
//! reach the session, and an agent can reach the files its figures come from.
use crate::session_usage::{RateLimitWindow, SessionUsage};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// One answer, and where it came from. Exactly one of `value` and `unknown`
/// is set: what an observer cannot say is unknown with its reason, never
/// empty, zero or left out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Observed<T> {
    /// The observer's name, or `sandbox` for what a sandboxed session's own
    /// harness wrote down.
    pub source: String,
    #[serde(default = "Option::default", skip_serializing_if = "Option::is_none")]
    pub value: Option<T>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown: Option<String>,
}

impl<T> Observed<T> {
    pub fn known(source: impl Into<String>, value: T) -> Self {
        Self { source: source.into(), value: Some(value), unknown: None }
    }

    pub fn unknown(source: impl Into<String>, reason: impl Into<String>) -> Self {
        Self { source: source.into(), value: None, unknown: Some(reason.into()) }
    }
}

/// What one session has used so far, in the #117 contract. Query: the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionUsageFact(pub Observed<SessionUsage>);

/// What runs on this host, whoever started it. No query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservedSessionsFact(pub Observed<Vec<ObservedSession>>);

/// How the AI accounts in use on this host stand. No query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountStandingsFact(pub Observed<Vec<AccountStanding>>);

/// What one session used, was allowed and was refused. Query: the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionAccessFact(pub Observed<SessionAccess>);

/// What one standing agent's session had used when L3 asked (#467). L3 asks
/// while the session is up and once more right before it ends one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandingAgentUsage {
    /// The instance's own id: `scope/name`, `scope/name#2`.
    pub subject: String,
    pub scope: String,
    pub agent: String,
    /// The harness adapter it runs on.
    pub adapter: String,
    /// The AI account it is on, as Factory binds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_account: Option<String>,
    /// When this session was started.
    pub started_at: DateTime<Utc>,
    /// The conversation it was brought back on. What that had used before is
    /// not this session's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed: Option<String>,
    /// When it was asked.
    pub at: DateTime<Utc>,
    /// The last reading of this session: it is over.
    #[serde(default)]
    pub ended: bool,
    pub usage: Observed<SessionUsage>,
}

/// What a reader of [`StandingAgentUsageFact`] wants to know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StandingUsageQuery {
    /// The last readings of ended sessions from this sequence number on, and
    /// with `ask_live` what every session that is up has used by now.
    Since { cursor: u64, ask_live: bool },
    /// What the session of this one instance has used by now, and nothing of
    /// the log: no reading when it is not up, or starts no model.
    Now(String),
}

/// What standing agents' sessions have used. The last readings of ended
/// sessions come from a bounded log, in order; `next` is where to read it from
/// next. L3 does not know who reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StandingAgentUsageFact {
    pub readings: Vec<StandingAgentUsage>,
    pub next: u64,
}

/// One agent session on this host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservedSession {
    /// The runtime it is in and that runtime's handle for it, as `SessionRef`
    /// has them.
    pub runtime: String,
    pub handle: String,
    /// Which harness: `claude`, `codex`, ... `None` when no agent was seen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default)]
    pub state: ObservedState,
    /// Since when it is in that state. An observer need not know: L2
    /// remembers what it was told before (#468).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<StateSince>,
    /// The folder it works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The other folders the programs it started are in right now, the newest
    /// program's first (#493). An agent that works in a checkout of its own
    /// mostly stays in `cwd`, and only its programs go there. Folders, never
    /// what runs in them; empty also when the observer cannot tell.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub programs_in: Vec<String>,
    /// Who the session says it belongs to. A label, so a hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<SessionOwner>,
    /// What another program says of it in labels. Hints as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hints: Option<SessionHints>,
}

impl ObservedSession {
    /// What it is doing and since when: as the program that watches it wrote
    /// on it, and as the observer sees it where nobody did.
    pub fn doing(&self) -> (ObservedState, Option<StateSince>) {
        match self.hints.as_ref().and_then(|hints| Some((hints.state?, hints.since))) {
            Some((state, since)) => (state, since.map(|at| StateSince { at, at_least: false })),
            None => (self.state, self.since),
        }
    }
}

/// Since when a session is in its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateSince {
    pub at: DateTime<Utc>,
    /// It already was when it was first seen, so it is at least that long.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub at_least: bool,
}

/// What a program that watches sessions, such as Irrlicht, wrote on one
/// (#468): figures, states and short codes. Any local program can write such
/// a label, so they are for display, and nothing is booked on them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionHints {
    /// Whose labels these are.
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ObservedState>,
    /// Why it is in that state: a fixed code, never a sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// How much of its account's tightest window is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_resets_at: Option<DateTime<Utc>>,
}

/// What a session is doing, as the observer sees it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedState {
    Working,
    /// Waiting for its next message.
    Idle,
    /// Waiting for an answer.
    Blocked,
    /// The observer does not know, or used a word this Factory does not.
    #[default]
    #[serde(other)]
    Unknown,
}

/// The labels a session carries about whose it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOwner {
    /// The program that started it, such as `factory`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

impl SessionOwner {
    /// Factory's word for itself in `system`.
    pub const FACTORY: &'static str = "factory";
}

/// One AI account's plan windows, as its provider reports them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountStanding {
    /// The observer's own stable reference to the account. Opaque: never an
    /// address, a name or a key.
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    #[serde(default)]
    pub windows: Vec<RateLimitWindow>,
    /// When the provider said so, which can be long before it was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<DateTime<Utc>>,
}

/// What a session used of the tools it has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccess {
    /// Since when the observer has watched this session. What happened
    /// before is in no count, and absent means it cannot say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watched_since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub tools: Vec<ToolAccess>,
}

/// How often one tool was let through, refused or asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAccess {
    /// The harness's own name for the tool, never what it was called with.
    pub tool: String,
    pub outcome: AccessOutcome,
    /// Who decided: a fixed code such as `rule`, `hook` or `person`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessOutcome {
    Allowed,
    Refused,
    /// A person was asked, and the observer does not know the answer.
    Asked,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_answer_carries_its_source_and_a_value_or_the_reason_there_is_none() {
        let known = SessionUsageFact(Observed::known("herdr", SessionUsage::nothing()));
        assert_eq!(
            serde_json::to_value(&known).unwrap(),
            json!({"source": "herdr", "value": {"schema": 1, "sessions": []}})
        );
        let unknown = SessionAccessFact(Observed::unknown("herdr", "no source"));
        let wire = json!({"source": "herdr", "unknown": "no source"});
        assert_eq!(serde_json::to_value(&unknown).unwrap(), wire);
        assert_eq!(serde_json::from_value::<SessionAccessFact>(wire).unwrap(), unknown);
    }

    #[test]
    fn a_session_reads_back_without_what_this_factory_has_no_field_for() {
        let read: ObservedSession = serde_json::from_value(json!({
            "runtime": "herdr", "handle": "w1:p1", "state": "dreaming",
            "title": "what the session is about", "owner": {"system": "factory", "note": "text"}
        }))
        .unwrap();
        assert_eq!(read.state, ObservedState::Unknown, "a word nobody here knows is not an error");
        let wire = serde_json::to_string(&read).unwrap();
        assert!(!wire.contains("about") && !wire.contains("text"), "{wire}");
    }
}
