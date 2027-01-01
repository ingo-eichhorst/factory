//! L2's channels with a bridge (`#463`): what the daemon queues for one, and
//! what the bridge asks and reports.
//!
//! macOS lets only a program from the owner's own session use Messages, and
//! the daemon is none. So a send on such a channel ends in its queue
//! (`factory_environment::channel_queue`), and `factory bridge imessage`,
//! running in a terminal of that session, calls: `claim` says it is there and
//! takes what is next, `report` says what became of it. What it reports is
//! read as `ChannelDeliveriesFact`; nothing here tells the outbox.
//!
//! The recipient is read from its source here, like a bot token, and handed
//! to the bridge with every claim. It is in no row, log line or error.

use crate::channels::{read, refused};
use crate::l2_service::L2Service;
use chrono::{DateTime, Utc};
use factory_core::error::Result;
use factory_core::openshell::ProviderCredential;
use factory_environment::channel_queue::{self, Bridges, ChannelClaim, ChannelQueue, NewMessage};
use factory_environment::channels::{self as ch, ChannelDecl, Outgoing, Receipt};
use factory_kernel::{BridgeProblem, DeliveryState};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// A bridge calls every other second; its recipient's source -- a command,
/// perhaps, or the keychain -- is asked once in this long.
const RECIPIENT_FRESH: Duration = Duration::from_secs(60);

/// What L2 keeps for these channels.
pub(crate) struct Bridged {
    pub(crate) queue: ChannelQueue,
    pub(crate) bridges: Bridges,
    recipients: std::sync::Mutex<BTreeMap<String, Recipient>>,
}

/// A recipient, with the declaration it was read from.
struct Recipient {
    from: ProviderCredential,
    address: String,
    read_at: Instant,
}

impl Bridged {
    pub(crate) fn in_memory() -> Self {
        Self::new(ChannelQueue::in_memory().expect("an in-memory channel queue should open"))
    }

    fn new(queue: ChannelQueue) -> Self {
        Self { queue, bridges: Bridges::default(), recipients: Default::default() }
    }
}

impl crate::engine::Engine {
    /// Install the instance database's queue in place of the in-memory one
    /// `Engine::new` starts with.
    pub fn with_channel_queue(mut self, queue: ChannelQueue) -> Self {
        self.l2.channels.bridged = Bridged::new(queue);
        self
    }
}

impl L2Service<'_> {
    fn bridged_channel(&self, name: &str) -> Result<ChannelDecl> {
        let config = self.wiring.snapshot().config;
        let channel = ch::find(&config.channels, name).ok_or_else(|| {
            refused(format!("no channel {name:?} is declared in the instance root's channels: (it declares: {})", ch::names(&config.channels)))
        })?;
        if !channel.kind.has_bridge() {
            return Err(refused(format!("the channel {name} is of kind {}, which has no bridge", channel.kind.as_str())));
        }
        Ok(channel.clone())
    }

    /// `deliver` for a channel with a bridge: one message in its queue.
    pub(crate) async fn queue_for_bridge(&self, channel: &ChannelDecl, outgoing: Outgoing, now: DateTime<Utc>) -> Result<Receipt> {
        if outgoing.text.trim().is_empty() {
            return Err(refused("there is no text to send"));
        }
        let long = outgoing.text.chars().count();
        if long > channel_queue::TEXT_LIMIT {
            return Err(refused(format!(
                "the text is {long} characters, more than the {} that go to the channel {} at once",
                channel_queue::TEXT_LIMIT,
                channel.name
            )));
        }
        if !outgoing.files.is_empty() || !outgoing.buttons.is_empty() || outgoing.reply_to.is_some() {
            return Err(refused(format!("the channel {} carries text only: no files, no buttons and no reply to a message", channel.name)));
        }
        let digest = outgoing.digest(&[]);
        let _one = self.state.channels.sending.lock().await;
        let queue = &self.state.channels.bridged.queue;
        let since = now - chrono::Duration::hours(ch::REPEAT_WINDOW_HOURS);
        if let Some((id, queued_at)) = queue.same_since(&channel.name, &digest, since).await? {
            // The very same send, by a daemon that went down before it could
            // write down that it was queued: this is the answer it missed.
            return Ok(if outgoing.nonce.is_some() { Receipt::Queued { id } } else { Receipt::Repeat { id, sent_at: queued_at } });
        }
        let message = NewMessage { channel: channel.name.clone(), digest, text: outgoing.text, run: outgoing.run, task: outgoing.task };
        Ok(Receipt::Queued { id: queue.put(message, now).await? })
    }

    /// `Request::ChannelClaim`: `bridge` is there, `problem` is what it
    /// cannot do at the moment, and this is what it is to do next.
    pub(crate) async fn claim(&self, name: &str, bridge: &str, problem: Option<BridgeProblem>, now: DateTime<Utc>) -> Result<ChannelClaim> {
        let channel = self.bridged_channel(name)?;
        // Before the call counts: a bridge that is never told whom to write
        // to does nothing, and is as good as silent.
        let to = self.recipient(&channel).await?;
        let bridged = &self.state.channels.bridged;
        bridged.bridges.call(name, bridge, problem, now)?;
        let only_new = problem == Some(BridgeProblem::CannotRead);
        Ok(ChannelClaim { to, message: bridged.queue.claim(name, bridge, only_new, now).await?, watch: bridged.queue.watched(name, now).await? })
    }

    async fn recipient(&self, channel: &ChannelDecl) -> Result<String> {
        let recipients = &self.state.channels.bridged.recipients;
        if let Some(known) = recipients.lock().unwrap().get(&channel.name) {
            if Some(&known.from) == channel.to.as_ref() && known.read_at.elapsed() < RECIPIENT_FRESH {
                return Ok(known.address.clone());
            }
        }
        let address = read(channel, channel.to.as_ref(), "to", &self.wiring.snapshot().config.secrets).await?.trim().to_string();
        if address.is_empty() || address.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(refused(format!("what the channel {}'s to: holds is not one phone number or address", channel.name)));
        }
        if let Some(from) = channel.to.clone() {
            let recipient = Recipient { from, address: address.clone(), read_at: Instant::now() };
            recipients.lock().unwrap().insert(channel.name.clone(), recipient);
        }
        Ok(address)
    }

    /// `Request::ChannelReport`. Whoever asks is the owner, and a message
    /// that went did go, whichever bridge says so.
    pub(crate) async fn report_delivery(
        &self,
        name: &str,
        id: &str,
        state: DeliveryState,
        channel_id: Option<String>,
        why: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.bridged_channel(name)?;
        self.state.channels.bridged.queue.report(name, id, state, channel_id, why, now).await
    }

    /// Who reads `ChannelDeliveriesFact` from this queue and these bridges.
    pub(crate) fn deliveries_provider(&self) -> channel_queue::Provider {
        let channels = self.wiring.snapshot().config.channels;
        channel_queue::Provider {
            queue: self.state.channels.bridged.queue.clone(),
            bridges: self.state.channels.bridged.bridges.clone(),
            channels: channels.into_iter().filter(|c| c.kind.has_bridge()).map(|c| c.name).collect(),
        }
    }

    /// Take back what is still in the queue, also of a channel that is not
    /// declared any more.
    pub(crate) async fn withdraw(&self, name: &str, id: &str, now: DateTime<Utc>) -> Result<bool> {
        self.state.channels.bridged.queue.withdraw(name, id, now).await
    }
}
