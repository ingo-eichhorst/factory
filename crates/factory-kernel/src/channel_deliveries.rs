//! What became of the messages on a channel that says so later (`#463`), and
//! whether anybody is there to carry them.
//!
//! Telegram answers a send at once. A channel with a **bridge** -- a program
//! in the owner's own session that hands messages to an app of theirs --
//! takes a message into a queue first and hears of it afterwards. Ids,
//! states and times only: never a text, never a recipient.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// How far a message got. In the order it happens, but for `Failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    /// In the channel's queue: the bridge has not said that it went.
    Queued,
    /// The app took it.
    Sent,
    /// It is on the recipient's device.
    Delivered,
    Read,
    /// It did not go, or the app took it and could not deliver it.
    Failed,
}

impl DeliveryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sent => "sent",
            Self::Delivered => "delivered",
            Self::Read => "read",
            Self::Failed => "failed",
        }
    }
}

/// One message a channel's queue took.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDelivery {
    /// The queue's own id, which the send was answered with.
    pub id: String,
    pub channel: String,
    pub state: DeliveryState,
    pub queued_at: DateTime<Utc>,
    /// When `state` was last reported.
    pub at: DateTime<Utc>,
    /// The id the app gave it, once it is known: what a reply names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// Why it failed, in the bridge's fixed words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// It failed because it was taken back or given up, and a bridge had it
    /// in its hands before that: nobody knows whether it went.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub may_have_gone: bool,
}

/// What a bridge can say is wrong with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeProblem {
    /// It cannot read the app's database: nothing is known to be delivered,
    /// and no reply is seen.
    CannotRead,
    /// The app takes nothing from it.
    CannotSend,
}

/// The bridge of one channel, as its daemon last heard of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelBridge {
    pub channel: String,
    /// Nothing was heard of it since: its last call, or when the daemon
    /// began to listen for one.
    pub quiet_since: DateTime<Utc>,
    /// How many messages wait for it.
    pub waiting: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<BridgeProblem>,
}

/// Every message of the last weeks on a channel that reports later, and the
/// bridge of every such channel that is declared.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDeliveriesFact {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliveries: Vec<ChannelDelivery>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bridges: Vec<ChannelBridge>,
}
