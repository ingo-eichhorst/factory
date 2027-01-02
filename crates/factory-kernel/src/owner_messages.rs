//! How the messages to the owner went (`#463`), as counts and times: what the
//! metrics read. Never a title, a text, an answer or a recipient, and no id
//! either: nothing of a single message leaves the outbox this way.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One stretch of time in the outbox.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnerMessagesFact {
    /// Everything since then is on record: the outbox has been on for that
    /// long, and its rows are kept for that long. `None` while it is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_from: Option<DateTime<Utc>>,
    /// How many messages reached a channel of the owner's for the first time,
    /// by class. A reminder is no second one.
    #[serde(default)]
    pub reached: BTreeMap<String, u64>,
    /// How many turns of the orchestrator at a message ended...
    #[serde(default)]
    pub manager_turns: u64,
    /// ... and how many of them with the matter settled or answered.
    #[serde(default)]
    pub manager_settled: u64,
    /// Questions that reached the owner although the same one had reached
    /// them as another message shortly before.
    #[serde(default)]
    pub asked_twice: u64,
    /// For every message the owner answered: the seconds from its first send.
    #[serde(default)]
    pub answer_seconds: Vec<u64>,
    #[serde(default)]
    pub gaps: DeliveryGaps,
}

/// What was not delivered as the routes say, by what went wrong.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryGaps {
    /// The channel did not take it, and another one stood in.
    #[serde(default)]
    pub fell_back: u64,
    /// Every try failed.
    #[serde(default)]
    pub given_up: u64,
    /// It lay longer with a bridge that said nothing than it may, and nothing
    /// stood in.
    #[serde(default)]
    pub waited: u64,
    /// Days on which the daily report did not go.
    #[serde(default)]
    pub reports: u64,
}

impl DeliveryGaps {
    pub fn total(&self) -> u64 {
        self.fell_back + self.given_up + self.waited + self.reports
    }
}
