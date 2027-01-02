//! The outbox (`#463`): every message to the owner goes through here, once,
//! on the channel and at the time `notifications:` gives its class.
//!
//! L4's half. What there is to say is gathered by `owner_items.rs`, a page
//! that reads across the levels; which class it has, when it is due, what
//! goes together and how it reads is `factory_process::owner_messages`, pure.
//! Here one pass puts the three together: bring the rows up to date, work out
//! what is due, hand it down to L3 (`Commands<L4, L3Port>`), which passes it
//! to the channel's owner in L2, and write down what became of it.
//!
//! With `manager_first:` the orchestrator has a message before the owner:
//! whose turn each one is, and what becomes of it, is `outbox_manager.rs`.
//!
//! A channel with a bridge takes a message into its queue and says later how
//! far it got. That is read, not told: every pass begins with
//! `ChannelDeliveriesFact`. What did not go within `fallback_after` is taken
//! back from the queue and goes to the fallback, so it arrives once.
//!
//! Nothing here knows a source by name. `factory notify owner` is the one
//! other way in (`queue`). The daily report is `outbox_report.rs`.
//!
//! Every step is journaled on `factory:outbox` with ids, keys, classes, sizes
//! and SHA-256 hashes -- never a title, a text, an option, an answer or a
//! recipient. Nor are they in a log line or an error: why a send failed is in
//! the message's own row, which `factory notifications list` shows the owner.

use crate::l4_service::L4Service;
use crate::outbox_manager::Turns;
use chrono::{DateTime, Duration, Utc};
use factory_agents::dispatch::Channels;
use factory_core::error::{FactoryError, Result};
use factory_core::protocol::{
    BundlePreview, ChannelView, NotificationsPreview, NotificationsTested, NotificationsView, ReportPreview, RouteView,
};
use factory_core::task::TaskEntry;
use factory_environment::channels::{self as ch, ChannelDecl, Outgoing, Receipt, Sensitive};
use factory_kernel::{ChannelDeliveriesFact, DeliveryState, ScopeTree};
use factory_process::owner_messages::config::{Notifications, SendTiming};
use factory_process::owner_messages::render::{self, Frame, Shown};
use factory_process::owner_messages::replies::Asks;
use factory_process::owner_messages::route::{self, Batch, Shape};
use factory_process::owner_messages::store::OwnerMessageStore;
use factory_process::owner_messages::sync::{self, Change, Gathered};
use factory_process::owner_messages::{sha256_hex, Class, Leg, OnItsWay, OwnerItem, OwnerMessage, Send, SendState, State, OUTBOX_JOURNAL};
use std::collections::{BTreeMap, BTreeSet};

/// How far back a run's journal is read for the answer that settled it.
const ANSWER_ENTRIES: u32 = 50;
/// How far back a send may reach that a bridge still reports on.
const FOLLOWED_DAYS: i64 = 14;
/// How many messages `factory notifications list` shows unless told.
const LISTED: u32 = 100;

/// L4's outbox state: its tables, and what keeps two writers apart.
pub(crate) struct Outbox {
    pub(crate) store: OwnerMessageStore,
    /// One pass at a time, sends included.
    pass: tokio::sync::Mutex<()>,
    /// Held while rows are read, changed and written back, and never while
    /// something is being sent: `factory notify owner` does not wait for a
    /// channel that hangs.
    pub(crate) edit: tokio::sync::Mutex<()>,
    /// One reader of what the bridges reported: a pass, or a reply that
    /// cannot wait for one.
    follow: tokio::sync::Mutex<()>,
    /// One reply at a time, so that the same one is not taken twice.
    replies: tokio::sync::Mutex<()>,
    /// Held while the daily report's row is read, changed and written back,
    /// and like `edit` never while the report is being sent.
    pub(crate) report: tokio::sync::Mutex<()>,
    /// Something was put in, or the routes were changed: look now.
    wake: tokio::sync::Notify,
    /// One writer of the orchestrator's policy file at a time.
    pub(crate) policy: std::sync::Mutex<()>,
}

impl Outbox {
    pub(crate) fn new(store: OwnerMessageStore) -> Self {
        Self {
            store,
            pass: Default::default(),
            edit: Default::default(),
            follow: Default::default(),
            replies: Default::default(),
            report: Default::default(),
            wake: Default::default(),
            policy: Default::default(),
        }
    }
}

impl crate::engine::Engine {
    /// Install the instance database's outbox in place of the in-memory one
    /// `Engine::new` starts with.
    pub fn with_owner_message_store(mut self, store: OwnerMessageStore) -> Self {
        self.l4.outbox = Outbox::new(store);
        self
    }
}

/// `scope` with every scope it is nested in.
pub(crate) fn lineage(scopes: &ScopeTree, scope: &str) -> Vec<String> {
    let Ok(node) = scopes.scope(scope) else { return vec![scope.to_string()] };
    std::iter::once(node).chain(scopes.ancestors_of(node)).map(|s| s.name.clone()).collect()
}

/// The block in effect, and what of the instance it is read against.
pub(crate) struct Setup {
    pub(crate) config: Notifications,
    pub(crate) channels: Vec<ChannelDecl>,
    pub(crate) scopes: ScopeTree,
    pub(crate) sensitive: Vec<String>,
    /// What the orchestrator is kept out of; `None` without one.
    kept_out: Option<Vec<String>>,
}

impl Setup {
    /// `scope` with every scope it is nested in.
    fn lineage(&self, scope: Option<&str>) -> Vec<String> {
        scope.map(|name| lineage(&self.scopes, name)).unwrap_or_default()
    }

    fn class_for(&self, item: &OwnerItem) -> Class {
        route::class_for(item, &self.config.rules, &self.lineage(item.scope.as_deref()))
    }

    /// Whether `channel` may say of `message` only that it is there.
    pub(crate) fn reduced(&self, message: &OwnerMessage, channel: Option<&ChannelDecl>) -> bool {
        let mut scopes = message.item.scope.iter().chain(&message.item.also_of);
        scopes.any(|s| self.counts_only(Some(s), channel))
    }

    /// Whether `channel` may say of `scope` only that there is something.
    pub(crate) fn counts_only(&self, scope: Option<&str>, channel: Option<&ChannelDecl>) -> bool {
        channel.is_none_or(|c| c.sensitive() == Sensitive::Reduced) && self.lineage(scope).iter().any(|s| self.sensitive.contains(s))
    }

    /// Whether the orchestrator carries out what the owner says about `item`.
    /// What a run asked is its agent's to hear, and no business of its.
    pub(crate) fn carries_out(&self, item: &OwnerItem) -> bool {
        let kept = |out: &Vec<String>| item.scope.iter().chain(&item.also_of).any(|s| self.lineage(Some(s)).iter().any(|s| out.contains(s)));
        matches!(Asks::of(item), Asks::Decision(_)) && self.kept_out.as_ref().is_some_and(|out| !kept(out))
    }

    /// `href` as an address the owner can open from anywhere, when one is set.
    pub(crate) fn link(&self, href: &str) -> Option<String> {
        render::link(&Frame::new(&self.config), href)
    }

    /// The same for the channel that has it now.
    fn reduced_on_its_way(&self, message: &OwnerMessage) -> bool {
        message.on_its_way.as_ref().is_some_and(|w| self.reduced(message, ch::find(&self.channels, &w.channel)))
    }

    /// The frame for a send on `name`.
    fn frame<'a>(&'a self, channel: Option<&ChannelDecl>, buttons: bool, instead_of: Option<&'a str>) -> Frame<'a> {
        Frame { takes_replies: channel.is_some_and(ChannelDecl::takes_replies), buttons, instead_of, ..Frame::new(&self.config) }
    }

    /// `members` as one send on `name`: the text, what a mail with it is
    /// called, and the buttons under it.
    fn written(&self, shape: Shape, members: &[&OwnerMessage], name: &str, instead_of: Option<&str>) -> Written {
        let channel = ch::find(&self.channels, name);
        let shown: Vec<Shown<'_>> = members.iter().map(|m| Shown { message: m, reduced: self.reduced(m, channel) }).collect();
        let subject = render::subject(&shown, &self.frame(channel, false, instead_of));
        let (text, buttons) = match (shape, shown.as_slice()) {
            (Shape::Single, [one]) => {
                let item = &one.message.item;
                let carries_out = self.carries_out(item);
                // What a press names: the run that asked, or the message
                // nobody had asked about.
                let about = match &item.run_id {
                    Some(run) if item.is_answerable() => Some(run),
                    _ => carries_out.then_some(&one.message.id),
                };
                // A press is answered by the gateway that takes the channel's
                // messages in; without one it would do nothing.
                let pressed = !one.reduced && channel.is_some_and(|c| c.inbound.is_some());
                let buttons = match (about, &item.choice) {
                    (Some(about), Some(choice)) if pressed => crate::escalation::buttons(about, choice, &[], self.config.language),
                    _ => Vec::new(),
                };
                (render::single(*one, &Frame { carries_out, ..self.frame(channel, !buttons.is_empty(), instead_of) }), buttons)
            }
            _ => (render::list(&shown, &self.frame(channel, false, instead_of)), Vec::new()),
        };
        Written { text, subject, buttons }
    }
}

/// One send as it reads on its channel.
struct Written {
    text: String,
    subject: String,
    buttons: Vec<ch::Button>,
}

/// `text` for `channel`, and nothing with it. `nonce` names the send: the
/// same one again is not sent twice.
pub(crate) fn plain(channel: &str, text: String, nonce: String) -> Outgoing {
    Outgoing {
        channel: channel.to_string(),
        text,
        subject: None,
        html: None,
        files: Vec::new(),
        run: None,
        task: None,
        reply_to: None,
        buttons: Vec::new(),
        nonce: Some(nonce),
    }
}

/// What an entry on the outbox's journal says of a message: everything but
/// what it says.
pub(crate) fn facts(message: &OwnerMessage) -> serde_json::Value {
    serde_json::json!({
        "id": message.id,
        "key": message.item.key,
        "class": message.class,
        "kind": message.item.kind,
        "sha256": message.digest,
    })
}

impl L4Service<'_> {
    pub(crate) fn setup(&self) -> Option<Setup> {
        let snapshot = self.wiring.snapshot();
        let config = snapshot.config.notifications.clone()?;
        // Unless the block says otherwise, what the orchestrator is kept out
        // of is not for a channel's provider to read either.
        let orchestrator = snapshot.config.daemon.orchestrator.as_ref();
        let sensitive = config.sensitive.clone().unwrap_or_else(|| orchestrator.map(|o| o.exclude.clone()).unwrap_or_default());
        let kept_out = orchestrator.filter(|o| o.enabled).map(|o| o.exclude.clone());
        Some(Setup { config, channels: snapshot.config.channels.clone(), scopes: snapshot.scope_tree(), sensitive, kept_out })
    }

    fn no_outbox() -> FactoryError {
        FactoryError::BadRequest(
            "there is no outbox: the instance root's .factory/config.yaml has no notifications: block. \
             Write one with `factory notifications set --file <yaml>`"
                .into(),
        )
    }

    pub(crate) async fn outbox_entry(&self, kind: &str, message: String, data: serde_json::Value) {
        self.entry(OUTBOX_JOURNAL, TaskEntry::new("daemon", kind, message).with_data(data)).await;
    }

    /// Resolves when somebody put a message in or changed the routes.
    pub(crate) async fn outbox_woken(&self) {
        self.state.outbox.wake.notified().await;
    }

    pub(crate) fn wake_outbox(&self) {
        self.state.outbox.wake.notify_one();
    }

    /// Held while one reply is read and carried out.
    pub(crate) async fn replies_lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.state.outbox.replies.lock().await
    }

    // ================================================================ a pass

    /// Bring the outbox up to date with what the sources say, and send what
    /// is due. Does nothing without a `notifications:` block, and writes
    /// nothing when nothing changed. The decision tasks it made for the
    /// orchestrator, for the caller to start.
    pub(crate) async fn outbox_pass(&self, gathered: Gathered, now: DateTime<Utc>) -> Result<Vec<String>> {
        let Some(setup) = self.setup() else { return Ok(Vec::new()) };
        let _pass = self.state.outbox.pass.lock().await;
        self.follow_deliveries(&setup, now).await?;
        let (open, turns) = self.bring_up_to_date(&setup, &gathered, now).await?;
        let start = self.ask(turns).await;
        let by_id: BTreeMap<&str, &OwnerMessage> = open.iter().map(|m| (m.id.as_str(), m)).collect();
        // A mail server may take minutes to say no, and whatever is behind it
        // waits: what is urgent goes first, and of that what goes by chat.
        let mut batches = route::batches(&open, &setup.config, now);
        batches.sort_by_key(|batch| {
            let is_urgent = batch.ids.iter().filter_map(|id| by_id.get(id.as_str())).any(|m| m.class == Class::Urgent);
            let is_mail = ch::find(&setup.channels, &batch.channel).is_some_and(|c| c.kind == ch::ChannelKind::Email);
            (!is_urgent, is_mail)
        });
        for batch in batches {
            let members: Vec<&OwnerMessage> = batch.ids.iter().filter_map(|id| by_id.get(id.as_str()).copied()).collect();
            // What cannot be written down may be sent again: the next pass
            // finds it due, and the channel's own repeat check drops it.
            self.send_batch(&setup, &batch, &members, now).await?;
        }
        self.state.outbox.store.prune(now - Duration::days(sync::KEEP_DAYS)).await?;
        Ok(start)
    }

    /// What the bridges reported since the last pass, on the sends it is
    /// about and on the messages in them.
    pub(crate) async fn follow_deliveries(&self, setup: &Setup, now: DateTime<Utc>) -> Result<()> {
        let _follow = self.state.outbox.follow.lock().await;
        let deliveries = self.wiring.facts().get::<ChannelDeliveriesFact>(&now).await?.deliveries;
        let channels: BTreeSet<&str> = deliveries.iter().map(|d| d.channel.as_str()).collect();
        let by_id: BTreeMap<&str, &factory_kernel::ChannelDelivery> = deliveries.iter().map(|d| (d.id.as_str(), d)).collect();
        for channel in channels {
            for mut send in self.state.outbox.store.sends(channel, now - Duration::days(FOLLOWED_DAYS)).await? {
                let Some(delivery) = send.delivery.as_deref().and_then(|id| by_id.get(id)) else { continue };
                let state = match delivery.state {
                    DeliveryState::Queued => SendState::Queued,
                    DeliveryState::Sent => SendState::Sent,
                    DeliveryState::Delivered => SendState::Delivered,
                    DeliveryState::Read => SendState::Read,
                    DeliveryState::Failed => SendState::Failed,
                };
                let ids: Vec<String> = delivery.channel_id.iter().cloned().collect();
                let (moved, named) = (state != send.state, !ids.is_empty() && ids != send.channel_ids);
                if !moved && !named {
                    continue;
                }
                let went = moved && state != SendState::Failed && matches!(send.state, SendState::Queued | SendState::Failed);
                send.state = state;
                if named {
                    send.channel_ids = ids;
                }
                // The messages first: a daemon that goes down in between
                // finds the same report again, and it changes nothing twice.
                let about = if send.line.is_none() { self.messages_follow(setup, &send, delivery.error.as_deref(), now).await? } else { Vec::new() };
                let mut data = serde_json::json!({ "channel": channel, "state": state, "messages": about.iter().map(facts).collect::<Vec<_>>() });
                if let Some(other) = &send.instead_of {
                    data["instead_of"] = other.clone().into();
                }
                if let Some(line) = send.line {
                    data["line"] = serde_json::json!(line);
                }
                let n = send.message_ids.len();
                self.state.outbox.store.record_send(send).await?;
                if went {
                    self.outbox_entry("owner_message_sent", format!("{n} message(s) sent to {channel}"), data.clone()).await;
                }
                match state {
                    SendState::Delivered | SendState::Read if moved => {
                        self.outbox_entry("owner_message_arrived", format!("{n} message(s) on {channel}: {}", delivery.state.as_str()), data).await
                    }
                    SendState::Failed if moved => {
                        self.outbox_entry("owner_message_failed", format!("{channel} did not take {n} message(s)"), data).await;
                        tracing::warn!(channel, "a message to the owner was not sent; `factory notifications list` says why");
                    }
                    _ => {}
                }
            }
        }
        // What only had to arrive, and whose bridge never heard whether.
        let _edit = self.state.outbox.edit.lock().await;
        let mut over = self.state.outbox.store.known(now).await?;
        over.retain(|m| m.is_open() && route::went_long_ago(m, now) && !setup.reduced_on_its_way(m));
        for message in &mut over {
            message.settle(State::Settled, "sent", now);
        }
        self.state.outbox.store.write(over.clone()).await?;
        for message in &over {
            self.journal_settled(message).await;
        }
        Ok(())
    }

    /// One report on the open messages `send` carried; those messages.
    async fn messages_follow(&self, setup: &Setup, send: &Send, error: Option<&str>, now: DateTime<Utc>) -> Result<Vec<OwnerMessage>> {
        let _edit = self.state.outbox.edit.lock().await;
        let mut rows = self.state.outbox.store.get(&send.message_ids).await?;
        rows.retain(OwnerMessage::is_open);
        let channel = ch::find(&setup.channels, &send.channel);
        let mut changed = Vec::new();
        for message in &mut rows {
            let told = !setup.reduced(message, channel);
            if route::reported(message, send, told, error, &setup.config, now) {
                message.due_at = route::next_due(message, &setup.config, now);
                changed.push(message.clone());
            }
        }
        self.state.outbox.store.write(changed.clone()).await?;
        for message in changed.iter().filter(|m| !m.is_open()) {
            self.journal_settled(message).await;
        }
        Ok(rows)
    }

    /// Take `way` back from its bridge's queue, for every message in it:
    /// whether it will not go any more. What the bridge has in its hands
    /// stays, and the next pass knows whether it went.
    async fn recall(&self, setup: &Setup, way: &OnItsWay, now: DateTime<Utc>) -> Result<bool> {
        if !self.wiring.l3().port().withdraw(&way.channel, &way.delivery).await? {
            return Ok(false);
        }
        {
            let _edit = self.state.outbox.edit.lock().await;
            let mut rows = self.state.outbox.store.known(now).await?;
            rows.retain(|m| m.is_open() && m.on_its_way.as_ref().is_some_and(|w| w.delivery == way.delivery));
            for message in &mut rows {
                message.on_its_way = None;
                message.due_at = route::next_due(message, &setup.config, now);
            }
            self.state.outbox.store.write(rows).await?;
        }
        if let Some(send) = self.state.outbox.store.send(&way.send).await?.filter(|s| s.delivery.as_ref() == Some(&way.delivery)) {
            self.state.outbox.store.record_send(Send { state: SendState::Failed, ..send }).await?;
        }
        let data = serde_json::json!({ "channel": way.channel });
        self.outbox_entry("owner_message_recalled", format!("a message was taken back from the bridge of {}", way.channel), data).await;
        Ok(true)
    }

    /// Nobody has to hear any more what these were -- they are over, read,
    /// answered, or the orchestrator settled them: what of them a bridge still
    /// has to send is not sent. Nor is what waits again under another text,
    /// which then goes out as that.
    async fn recall_the_needless(&self, setup: &Setup, known: &[OwnerMessage], rows: &BTreeMap<String, OwnerMessage>, now: DateTime<Utc>) -> Result<()> {
        let waiting = |m: &&OwnerMessage| m.on_its_way.as_ref().is_some_and(|w| w.leg == Leg::Queued);
        let under_way = |m: &OwnerMessage| m.on_its_way.as_ref().map(|w| w.delivery.clone());
        let needed = |m: &OwnerMessage| {
            rows.get(&m.id).is_some_and(|r| r.is_open() && r.state != State::Read && !r.is_dealt_with() && under_way(r) == under_way(m))
        };
        let queued: Vec<&OwnerMessage> = known.iter().filter(|m| m.is_open()).filter(waiting).collect();
        let kept: BTreeSet<&str> = queued.iter().filter(|m| needed(m)).filter_map(|m| Some(m.on_its_way.as_ref()?.delivery.as_str())).collect();
        let needless: BTreeMap<&str, &OnItsWay> =
            queued.iter().filter_map(|m| m.on_its_way.as_ref()).map(|w| (w.delivery.as_str(), w)).filter(|(id, _)| !kept.contains(id)).collect();
        for way in needless.into_values() {
            self.recall(setup, way, now).await?;
        }
        Ok(())
    }

    /// The open messages after one look at the sources, and what there is to
    /// do about the orchestrator's.
    async fn bring_up_to_date(&self, setup: &Setup, gathered: &Gathered, now: DateTime<Utc>) -> Result<(Vec<OwnerMessage>, Turns)> {
        let edit = self.state.outbox.edit.lock().await;
        let known = self.state.outbox.store.known(now - Duration::minutes(sync::FLAP_MINUTES)).await?;
        let mut changes = sync::sync(&known, gathered, &|item| setup.class_for(item), now);
        for change in &mut changes {
            if let Change::Settled(message) = change {
                if let Some(by) = self.answered_by(message).await {
                    message.state = State::Answered;
                    message.settled_by = Some(by);
                }
            }
        }
        // Only a new question can be one that was asked before, and then the
        // look goes further back.
        let mut taken = Vec::new();
        if changes.iter().any(|c| matches!(c, Change::Queued(m) if m.item.is_answerable())) {
            let earlier = self.state.outbox.store.known(now - Duration::days(sync::SAME_QUESTION_DAYS)).await?;
            taken = sync::same_question(&mut changes, &earlier, now);
        }

        let mut rows: BTreeMap<String, OwnerMessage> = known.iter().filter(|m| m.is_open()).map(|m| (m.id.clone(), m.clone())).collect();
        rows.extend(changes.iter().map(|c| (c.message().id.clone(), c.message().clone())));
        let turns = self.turns(&changes, &taken, &mut rows, now).await?;
        for message in rows.values_mut() {
            message.due_at = route::next_due(message, &setup.config, now);
        }
        let before: BTreeMap<&str, &OwnerMessage> = known.iter().map(|m| (m.id.as_str(), m)).collect();
        let changed: Vec<OwnerMessage> = rows.values().filter(|m| before.get(m.id.as_str()) != Some(m)).cloned().collect();
        self.state.outbox.store.write(changed).await?;
        drop(edit);

        for change in &changes {
            let message = change.message();
            match change {
                Change::Queued(_) => self.journal_queued(message, false).await,
                Change::Reopened(_) => self.journal_queued(message, true).await,
                Change::Settled(_) => self.journal_settled(message).await,
                Change::Refreshed(_) => {}
            }
        }
        self.journal_turns(&turns, &rows).await;
        self.recall_the_needless(setup, &known, &rows, now).await?;
        Ok((rows.into_values().filter(OwnerMessage::is_open).collect(), turns))
    }

    async fn journal_queued(&self, message: &OwnerMessage, back: bool) {
        let mut data = facts(message);
        if back {
            data["back"] = true.into();
        }
        let said = if back { "is back" } else { "queued" };
        self.outbox_entry("owner_message_queued", format!("{} {said} as {}", message.item.key, message.class), data).await;
    }

    async fn journal_settled(&self, message: &OwnerMessage) {
        let by = message.settled_by.clone().unwrap_or_default();
        let mut data = facts(message);
        data["by"] = by.clone().into();
        data["sends"] = message.sends.into();
        let (kind, said) = match message.state {
            State::Answered => ("owner_message_answered", format!("{} was answered by {by}", message.item.key)),
            _ => ("owner_message_settled", format!("{} is settled ({by})", message.item.key)),
        };
        self.outbox_entry(kind, said, data).await;
    }

    /// Who answered what `message` asked, when that is why its source no
    /// longer reports it. The name and the way only: the reason beside an
    /// answer is somebody's words.
    async fn answered_by(&self, message: &OwnerMessage) -> Option<String> {
        let run = message.item.run_id.as_deref()?;
        let entries = self.state.store.run_entries(run, ANSWER_ENTRIES).await.ok()?;
        let answer = entries
            .iter()
            .rev()
            .find(|e| [crate::operations::ANSWER_KIND, "approved", "rework_accepted"].contains(&e.kind.as_str()) && e.at >= message.item.since)?;
        let said = |key: &str| answer.data.as_ref().and_then(|d| d.get(key)?.as_str());
        let by = said("by").unwrap_or(if answer.source == "owner" { "the owner" } else { &answer.source });
        // An approval's entry has its reason as its text.
        let reason = said("reason").or((answer.kind != crate::operations::ANSWER_KIND).then_some(answer.message.as_str()));
        let on = reason.and_then(|r| r.strip_prefix("replied on ").or_else(|| r.strip_prefix("chose on ")));
        Some(match on {
            Some(channel) => format!("{by} on {channel}"),
            None => by.to_string(),
        })
    }

    // ================================================================= sends

    /// One send: on its route's channel, or on the fallback when that one
    /// does not take it.
    async fn send_batch(&self, setup: &Setup, batch: &Batch, members: &[&OwnerMessage], now: DateTime<Utc>) -> Result<()> {
        // What a bridge still has of these is taken back first, so that it
        // does not arrive a second time. When it is too late for that, this
        // waits: the next pass knows more.
        let queued: BTreeMap<&str, &OnItsWay> = members
            .iter()
            .filter_map(|m| m.on_its_way.as_ref())
            .filter(|w| w.leg == Leg::Queued)
            .map(|w| (w.delivery.as_str(), w))
            .collect();
        for way in queued.into_values() {
            if !self.recall(setup, way, now).await? {
                return Ok(());
            }
        }
        let tries = std::iter::once((batch.channel.as_str(), batch.instead_of.as_deref()))
            .chain(batch.fallback.as_deref().map(|f| (f, Some(batch.channel.as_str()))));
        let mut why = String::new();
        for (channel, instead_of) in tries {
            let Written { text, subject, buttons } = setup.written(batch.shape, members, channel, instead_of);
            let id = route::send_id(channel, members);
            let mut data = serde_json::json!({
                "channel": channel,
                "messages": members.iter().map(|m| facts(m)).collect::<Vec<_>>(),
                "reminder": members.iter().map(|m| m.sends).max().unwrap_or_default(),
                "bytes": text.len(),
                "sha256": sha256_hex(text.as_bytes()),
            });
            if let Some(other) = instead_of {
                data["instead_of"] = other.into();
            }
            let receipt = self.hand_down(Outgoing { subject: Some(subject), buttons, ..plain(channel, text, id.clone()) }).await;
            let mut send = Send {
                id,
                channel: channel.to_string(),
                message_ids: batch.ids.clone(),
                digests: members.iter().map(|m| m.digest.clone()).collect(),
                offers: members.iter().map(|m| m.item.offer()).collect(),
                channel_ids: Vec::new(),
                reminder: members.iter().map(|m| m.sends).max().unwrap_or_default(),
                at: now,
                state: SendState::Sent,
                instead_of: instead_of.map(str::to_string),
                delivery: None,
                line: None,
            };
            match receipt {
                // In the queue of the channel's bridge. The send first: a
                // message that is on its way without one is never heard of.
                Ok(Receipt::Queued { id: delivery }) => {
                    (send.state, send.delivery) = (SendState::Queued, Some(delivery.clone()));
                    let way = OnItsWay {
                        send: send.id.clone(),
                        delivery,
                        channel: channel.to_string(),
                        at: now,
                        digest: String::new(),
                        stood_in: instead_of.is_some(),
                        leg: Leg::Queued,
                    };
                    self.state.outbox.store.record_send(send).await?;
                    self.with_the_bridge(setup, members, &way, now).await?;
                    self.outbox_entry("owner_message_handed", format!("{} message(s) handed to the bridge of {channel}", members.len()), data).await;
                    return Ok(());
                }
                Ok(receipt) => {
                    // A repeat is a send of before the daemon went down: it
                    // arrived, and nobody could write so.
                    let (numbers, unsure) = match receipt {
                        Receipt::Sent { messages, .. } => (messages, None),
                        Receipt::Repeat { .. } | Receipt::Queued { .. } => (Vec::new(), None),
                        // Sent again it could arrive twice. It counts, and
                        // the message says what is known of it.
                        Receipt::Unconfirmed { .. } => {
                            send.state = SendState::Unconfirmed;
                            data["unconfirmed"] = true.into();
                            (Vec::new(), Some(format!("{channel} did not confirm it; it may not have arrived")))
                        }
                    };
                    send.channel_ids = numbers.iter().map(i64::to_string).collect();
                    let told = |m: &OwnerMessage| !setup.reduced(m, ch::find(&setup.channels, channel));
                    self.after_send(setup, members, now, |m| {
                        route::went(m, channel, told(m), now);
                        if unsure.is_some() && m.settled_at.is_some() {
                            m.settled_by = Some("sent, not confirmed".into());
                        }
                        m.error = unsure.clone();
                    })
                    .await?;
                    self.state.outbox.store.record_send(send).await?;
                    self.outbox_entry("owner_message_sent", format!("{} message(s) sent to {channel}", members.len()), data).await;
                    self.remember_question(setup, batch, members, channel, &numbers).await?;
                    return Ok(());
                }
                Err(e) => {
                    why = e.to_string();
                    send.state = SendState::Failed;
                    self.state.outbox.store.record_send(send).await?;
                    self.outbox_entry("owner_message_failed", format!("{channel} did not take {} message(s)", members.len()), data).await;
                    tracing::warn!(channel, "a message to the owner was not sent; `factory notifications list` says why");
                }
            }
        }
        self.after_send(setup, members, now, |m| route::did_not_go(m, &why, now)).await
    }

    /// Hand one text down to its channel.
    pub(crate) async fn deliver(&self, channel: &str, text: String, buttons: Vec<ch::Button>, nonce: String) -> Result<Receipt> {
        self.hand_down(Outgoing { buttons, ..plain(channel, text, nonce) }).await
    }

    /// The same for a send with more to it than a text.
    pub(crate) async fn hand_down(&self, outgoing: Outgoing) -> Result<Receipt> {
        self.wiring.l3().port().deliver(outgoing).await
    }

    /// Write down what became of `members`, on the rows as they are now. One
    /// whose text was replaced while it was on its way (`queue`) has not been
    /// said yet, and stays as it is: waiting.
    pub(crate) async fn after_send(&self, setup: &Setup, members: &[&OwnerMessage], now: DateTime<Utc>, what: impl Fn(&mut OwnerMessage)) -> Result<()> {
        let _edit = self.state.outbox.edit.lock().await;
        let sent: BTreeMap<&str, &str> = members.iter().map(|m| (m.id.as_str(), m.digest.as_str())).collect();
        let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
        let mut rows = self.state.outbox.store.get(&ids).await?;
        rows.retain(|m| m.is_open() && sent.get(m.id.as_str()) == Some(&m.digest.as_str()));
        for message in &mut rows {
            what(message);
            message.due_at = route::next_due(message, &setup.config, now);
        }
        self.state.outbox.store.write(rows).await
    }

    /// Write down that a bridge has `members`, each with what it says there:
    /// one whose text was replaced meanwhile has to be taken back again.
    async fn with_the_bridge(&self, setup: &Setup, members: &[&OwnerMessage], way: &OnItsWay, now: DateTime<Utc>) -> Result<()> {
        let _edit = self.state.outbox.edit.lock().await;
        let digests: BTreeMap<&str, &str> = members.iter().map(|m| (m.id.as_str(), m.digest.as_str())).collect();
        let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
        let mut rows = self.state.outbox.store.get(&ids).await?;
        rows.retain(OwnerMessage::is_open);
        for message in &mut rows {
            let digest = digests.get(message.id.as_str()).map(|d| d.to_string()).unwrap_or_default();
            route::handed(message, OnItsWay { digest, ..way.clone() });
            message.due_at = route::next_due(message, &setup.config, now);
        }
        self.state.outbox.store.write(rows).await
    }

    /// Where a question went, for the reply and the button that answer it.
    /// Only one that went alone and with its words: a reply to a list says
    /// nothing about which of them it answers.
    async fn remember_question(&self, setup: &Setup, batch: &Batch, members: &[&OwnerMessage], channel: &str, numbers: &[i64]) -> Result<()> {
        let (Shape::Single, [message]) = (batch.shape, members) else { return Ok(()) };
        let (Some(run), true) = (&message.item.run_id, message.item.is_answerable()) else { return Ok(()) };
        if setup.reduced(message, ch::find(&setup.channels, channel)) {
            return Ok(());
        }
        self.question_went_out(run, message.item.asked.as_deref(), channel, numbers, &message.id).await
    }

    // ============================================================ put in by hand

    /// `factory notify owner`: one message, without a source that could say
    /// whether it still holds. `Err` with when it went, for one that said the
    /// same within the channel's repeat window.
    pub(crate) async fn queue(&self, item: OwnerItem, now: DateTime<Utc>) -> Result<std::result::Result<OwnerMessage, (OwnerMessage, DateTime<Utc>)>> {
        let setup = self.setup().ok_or_else(Self::no_outbox)?;
        let _edit = self.state.outbox.edit.lock().await;
        let class = setup.class_for(&item);
        let digest = item.digest();
        let mut message = match self.state.outbox.store.newest_by_key(&item.key).await? {
            Some(m) if m.is_open() => {
                let mut next = m;
                // Another text for what is still waiting takes its place. One
                // that is not on its way any more starts over.
                if next.state != State::Waiting && next.digest != digest || next.state == State::Failed {
                    next = OwnerMessage { id: next.id, ..OwnerMessage::new(item.clone(), class, now) };
                }
                next.item = item;
                next.digest = digest;
                next.class = class;
                next
            }
            Some(m) if m.digest == digest && m.last_sent_at.is_some_and(|at| at + Duration::hours(ch::REPEAT_WINDOW_HOURS) > now) => {
                let at = m.last_sent_at.expect("just looked");
                return Ok(Err((m, at)));
            }
            _ => OwnerMessage::new(item, class, now),
        };
        message.due_at = route::next_due(&message, &setup.config, now);
        self.state.outbox.store.write(vec![message.clone()]).await?;
        self.journal_queued(&message, false).await;
        self.state.outbox.wake.notify_one();
        Ok(Ok(message))
    }

    // ================================================================ the owner

    /// `Request::OwnerMessages`.
    pub(crate) async fn owner_messages(&self, open_only: bool, limit: Option<u32>) -> Result<Vec<OwnerMessage>> {
        self.state.outbox.store.list(open_only, limit.unwrap_or(LISTED)).await
    }

    /// `Request::Notifications`.
    pub(crate) fn notifications(&self) -> NotificationsView {
        let channels = self.wiring.snapshot().config.channels;
        let setup = self.setup();
        NotificationsView {
            routes: setup.iter().flat_map(|s| Class::ALL.map(|class| RouteView { class, route: s.config.route(class) })).collect(),
            channels: channels
                .iter()
                .map(|c| ChannelView {
                    name: c.name.clone(),
                    kind: c.kind.as_str().into(),
                    inbound: c.takes_replies(),
                    sensitive: c.sensitive(),
                })
                .collect(),
            sensitive: setup.as_ref().map(|s| s.sensitive.clone()).unwrap_or_default(),
            without_effect: setup.iter().flat_map(|s| s.config.without_effect()).map(str::to_string).collect(),
            notifications: setup.map(|s| s.config),
        }
    }

    /// `Request::NotificationsPreview`: the next bundles as they would read
    /// if they went as things stand. The report is `daily_report.rs`'s to
    /// write; without a `daily_report:` there is none, and that is said.
    pub(crate) async fn notifications_preview(&self, now: DateTime<Utc>) -> Result<NotificationsPreview> {
        let setup = self.setup().ok_or_else(Self::no_outbox)?;
        let open = self.state.outbox.store.known(now).await?;
        let open: Vec<OwnerMessage> = open.into_iter().filter(OwnerMessage::is_open).collect();
        let bundles = route::next_bundles(&open, &setup.config, now)
            .into_iter()
            .map(|next| {
                let members: Vec<OwnerMessage> = open.iter().filter(|m| next.ids.contains(&m.id)).cloned().collect();
                let texts = route::batches(&members, &setup.config, next.at)
                    .iter()
                    .map(|batch| {
                        let of = |id: &String| members.iter().find(|m| m.id == *id);
                        setup.written(batch.shape, &batch.ids.iter().filter_map(of).collect::<Vec<_>>(), &batch.channel, None).text
                    })
                    .collect();
                BundlePreview { class: next.class, at: next.at, channel: next.channel, messages: next.ids.len(), texts }
            })
            .collect();
        let waiting = open.iter().filter(|m| setup.config.route(m.class).send == SendTiming::DailyReport).count();
        let report = ReportPreview {
            built: false,
            note: Some(format!(
                "there is no daily report: the block has no daily_report:; {waiting} message(s) are kept for it and listed by `factory notifications list`"
            )),
            ..Default::default()
        };
        Ok(NotificationsPreview { at: now, bundles, report })
    }

    /// `Request::NotificationsTest`: say on the channel of `class` that this
    /// is a test. Now, whatever the hour: somebody is waiting for it.
    pub(crate) async fn notifications_test(&self, class: Class) -> Result<NotificationsTested> {
        let setup = self.setup().ok_or_else(Self::no_outbox)?;
        let channel = setup.config.route(class).channel;
        let text = render::test(class, &setup.frame(ch::find(&setup.channels, &channel), false, None));
        let receipt = self.deliver(&channel, text, Vec::new(), uuid::Uuid::new_v4().to_string()).await;
        let queued = matches!(receipt, Ok(Receipt::Queued { .. }));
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
        Ok(NotificationsTested { class, channel, sent, queued, error })
    }

    /// The block was written, or taken out (`configuration.rs`), by `by`:
    /// journal it, and give what never arrived another chance.
    pub(crate) async fn notifications_changed(&self, by: &str, now: DateTime<Utc>) -> Result<()> {
        let Some(setup) = self.setup() else {
            self.outbox_entry("notifications_changed", format!("notifications: taken out by {by}"), serde_json::json!({ "by": by, "set": false })).await;
            return self.outbox_off(now).await;
        };
        let routes: BTreeMap<&str, String> = Class::ALL.iter().map(|c| (c.as_str(), setup.config.route(*c).channel)).collect();
        let data = serde_json::json!({ "by": by, "set": true, "routes": routes, "rules": setup.config.rules.len() });
        self.outbox_entry("notifications_changed", format!("notifications: written by {by}"), data).await;
        {
            let _edit = self.state.outbox.edit.lock().await;
            let mut again = self.state.outbox.store.known(now).await?;
            again.retain_mut(|m| route::try_again(m));
            self.state.outbox.store.write(again).await?;
        }
        self.report_again().await?;
        self.state.outbox.wake.notify_one();
        Ok(())
    }

    /// There is no block: nothing waits any more, and no text is kept. What
    /// an earlier one left open is settled; with nothing left, nothing is
    /// written.
    pub(crate) async fn outbox_off(&self, now: DateTime<Utc>) -> Result<()> {
        self.report_off(now).await?;
        let _edit = self.state.outbox.edit.lock().await;
        let mut open = self.state.outbox.store.known(now).await?;
        open.retain(OwnerMessage::is_open);
        let ways: Vec<OnItsWay> = open.iter().filter_map(|m| m.on_its_way.clone()).filter(|w| w.leg == Leg::Queued).collect();
        for message in &mut open {
            message.settle(State::Settled, "switched off", now);
        }
        self.state.outbox.store.write(open.clone()).await?;
        for message in &open {
            self.journal_settled(message).await;
        }
        for way in ways {
            self.wiring.l3().port().withdraw(&way.channel, &way.delivery).await?;
        }
        Ok(())
    }
}
