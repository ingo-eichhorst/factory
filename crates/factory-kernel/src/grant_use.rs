//! What became of the requests an agent made of Factory (#469): how often its
//! role let one through and how often it was refused, per grant. Counts and
//! times, never what a request said.
use crate::Grant;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// How far back the counts go, and how long a grant has to have been held and
/// watched before "not used" says anything.
pub const GRANT_USE_DAYS: i64 = 30;

/// Where the role an agent works under is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoleHome {
    /// Ships with Factory, and no scope can change it.
    BuiltIn,
    /// In a config file, named in words.
    Written(String),
    /// Nowhere, so it allows nothing.
    Nowhere,
}

/// One grant of one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantUse {
    /// `None` stands for everything that is the owner's alone, which no grant
    /// opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Grant>,
    /// Since when the agent holds it, as far as Factory has seen. `None` when
    /// it does not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_since: Option<DateTime<Utc>>,
    #[serde(default)]
    pub allowed: u64,
    #[serde(default)]
    pub refused: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_allowed: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_refused: Option<DateTime<Utc>>,
}

/// One declared agent, under the role it works under now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentGrantUse {
    pub scope: String,
    pub agent: String,
    pub role: String,
    pub role_home: RoleHome,
    /// Since when its requests are counted.
    pub watched_since: DateTime<Utc>,
    /// Every grant it holds, and every other one it used or was refused.
    pub grants: Vec<GrantUse>,
}

/// What every declared agent did with what its role lets it do. No query.
///
/// Only requests that carry an agent's own token are in it. One without a
/// token is the owner's, whoever sent it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantUseFact {
    /// The counts are of the time since then.
    pub from: DateTime<Utc>,
    pub agents: Vec<AgentGrantUse>,
}
