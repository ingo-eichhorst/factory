//! What the Notifications page reads and tries out (`#463`): L4Service over
//! the outbox's own tables, and the block as it stands with everything a form
//! needs to change it. Nothing here sends a message but the test.

use crate::engine::Engine;
use crate::l4_service::L4Service;
use chrono::{DateTime, Utc};
use factory_core::error::{FactoryError, Result};
use factory_core::protocol::{ChannelView, NotificationChoices, NotificationsTested, NotificationsView, RouteView, ShowMessages};
use factory_environment::channels::{self as ch, Receipt};
use factory_kernel::{ChannelDeliveriesFact, ChannelDelivery};
use factory_process::owner_messages::config::{Notifications, DEFAULT_BATCH, DEFAULT_BURST};
use factory_process::owner_messages::store::Shown;
use factory_process::owner_messages::{self as om, counts, render, sha256_hex, Class, OwnerMessage, Send};

/// How many messages one page of them has unless it asks for more.
const PAGE: u32 = 50;

/// A name for what the block says: two that say the same have the same one.
pub(crate) fn version(block: Option<&Notifications>) -> String {
    sha256_hex(serde_json::to_string(&block).unwrap_or_default().as_bytes())[..16].to_string()
}

impl L4Service<'_> {
    /// `Request::Notifications`.
    pub(crate) async fn notifications(&self, now: DateTime<Utc>) -> Result<NotificationsView> {
        let snapshot = self.wiring.snapshot();
        let kept_out = snapshot.kept_from_orchestrator();
        let config = snapshot.config;
        let setup = self.setup();
        let bridges = self.wiring.facts().get::<ChannelDeliveriesFact>(&now).await?.bridges;
        Ok(NotificationsView {
            routes: setup.iter().flat_map(|s| Class::ALL.map(|class| RouteView { class, route: s.config.route(class) })).collect(),
            channels: config
                .channels
                .iter()
                .map(|c| ChannelView {
                    name: c.name.clone(),
                    kind: c.kind.as_str().into(),
                    inbound: c.takes_replies(),
                    sensitive: c.sensitive(),
                    buttons: c.has_buttons(),
                    files: c.kind.carries_files(),
                    bridge: bridges.iter().find(|b| b.channel == c.name).cloned(),
                })
                .collect(),
            sensitive: setup.as_ref().map(|s| s.sensitive().to_vec()).unwrap_or_default(),
            without_effect: setup.iter().flat_map(|s| s.config.without_effect()).map(str::to_string).collect(),
            version: version(setup.as_ref().map(|s| &s.config)),
            choices: NotificationChoices {
                defaults: Class::ALL.map(|class| RouteView { class, route: Notifications::default_route(class, "") }).into(),
                burst: DEFAULT_BURST,
                batch: DEFAULT_BATCH.into(),
                sensitive: kept_out,
                kinds: om::kinds().into_iter().map(Into::into).collect(),
                sources: om::SOURCES.map(str::to_string).into(),
                manager: config.daemon.orchestrator.filter(|o| o.enabled).map(|o| o.agent),
            },
            notifications: setup.map(|s| s.config),
        })
    }

    /// `Request::OwnerMessages` with `show`: one page, and how many there are.
    pub(crate) async fn owner_messages_page(&self, show: ShowMessages, class: Option<Class>, limit: Option<u32>) -> Result<(Vec<OwnerMessage>, u64)> {
        let open = match show {
            ShowMessages::All => None,
            ShowMessages::Open => Some(true),
            ShowMessages::Settled => Some(false),
        };
        self.state.outbox.store.page(Shown { open, class }, limit.unwrap_or(PAGE)).await
    }

    /// `Request::OwnerMessage`: one message with its sends. The lines that
    /// say what became of a reply are about it, and do not carry it.
    pub(crate) async fn owner_message(&self, id: &str) -> Result<(OwnerMessage, Vec<Send>)> {
        let message = self.state.outbox.store.get(&[id.to_string()]).await?.pop();
        let message = message.ok_or_else(|| FactoryError::BadRequest(format!("there is no message {id:?} in the outbox")))?;
        let mut sends = self.state.outbox.store.sends_of(id).await?;
        sends.retain(|s| s.line.is_none());
        Ok((message, sends))
    }

    /// `Request::NotificationsTest`: say on the channel of `class`, or on
    /// `channel`, that this is a test. Now, whatever the hour: somebody is
    /// waiting for it.
    pub(crate) async fn notifications_test(&self, class: Class, channel: Option<String>) -> Result<NotificationsTested> {
        let setup = self.setup().ok_or_else(Self::no_outbox)?;
        let channel = channel.unwrap_or_else(|| setup.config.route(class).channel);
        let Some(declared) = ch::find(&setup.channels, &channel) else {
            return Err(FactoryError::BadRequest(format!("channels: declares no channel {channel:?}")));
        };
        let text = render::test(class, &setup.frame(Some(declared), false, None));
        let receipt = self.deliver(&channel, text, Vec::new(), uuid::Uuid::new_v4().to_string()).await;
        let delivery = match &receipt {
            Ok(Receipt::Queued { id }) => Some(id.clone()),
            _ => None,
        };
        let queued = delivery.is_some();
        let sent = receipt.is_ok() && !queued;
        let error = match receipt {
            Ok(Receipt::Unconfirmed { .. }) => Some("the channel did not confirm it; look whether it arrived".to_string()),
            receipt => receipt.err().map(|e| e.to_string()),
        };
        let (kind, said) = match (sent, queued) {
            (true, _) => ("owner_message_sent", "a test went to"),
            (_, true) => ("owner_message_handed", "a test was handed to the bridge of"),
            _ => ("owner_message_failed", "a test did not go to"),
        };
        let data = serde_json::json!({ "channel": channel, "class": class, "test": true });
        self.outbox_entry(kind, format!("{said} {channel}"), data).await;
        Ok(NotificationsTested { class, channel, sent, queued, delivery, error })
    }

    /// `Request::NotificationsTested`: what the channel's queue knows of it.
    pub(crate) async fn notifications_tested(&self, delivery: &str, now: DateTime<Utc>) -> Result<Option<ChannelDelivery>> {
        let fact = self.wiring.facts().get::<ChannelDeliveriesFact>(&now).await?;
        Ok(fact.deliveries.into_iter().find(|d| d.id == delivery))
    }

    fn message_counts(&self) -> counts::Provider {
        counts::Provider { store: self.state.outbox.store.clone(), on: self.wiring.snapshot().config.notifications.is_some() }
    }
}

impl Engine {
    /// How the messages went, for `OwnerMessagesFact`.
    pub(crate) fn owner_message_counts(&self) -> counts::Provider {
        self.l4_service().message_counts()
    }
}
