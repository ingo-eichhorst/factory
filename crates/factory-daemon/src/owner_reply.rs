//! What the owner writes on a channel, as an answer to a message of the
//! outbox's (`#463`). The iMessage bridge hands it in (`channel.reply`) and
//! the Telegram gateway does (`interfaces/telegram.rs`), and from there on
//! there is one way for both.
//!
//! A reply names the message it is to by the id the channel gave it, which
//! the outbox wrote on its send. On a channel with a bridge a number on its
//! own is an answer as well, when a question that numbers its answers is
//! open there; with several open the owner is asked which, by letter. Who
//! else reads that conversation is left everything else.
//!
//! What it says is read by fixed rules (`owner_messages::replies`) and
//! carried out by the handlers the Inbox uses, as the owner, with the reason
//! "replied on <channel>". One line goes back. What was written is in no
//! journal entry, log line or error of this file.

use crate::access::Caller;
use crate::engine::Engine;
use crate::l4_service::L4Service;
use crate::operations::Asked;
use crate::outbox::Setup;
use chrono::{DateTime, Duration, Utc};
use factory_core::error::{FactoryError, Result};
use factory_core::protocol::ReplyOutcome;
use factory_core::run::{BlockSource, RunStatus};
use factory_environment::channels::{self as ch, ChannelDecl, Receipt};
use factory_process::control_plan::AttestationVerdict;
use factory_process::owner_messages::replies::{self, Answer, Asks};
use factory_process::owner_messages::{inbox_href, Line, OwnerMessage, Send, SendState, SOURCE_NOTIFY};
use std::sync::Arc;

/// How far back a reply may reach for the message it is to.
const REPLY_DAYS: i64 = 14;
/// How long a letter on its own still means one of the last ones asked about.
const LETTER_HOURS: i64 = 24;

/// What became of something the owner wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OwnerReply {
    /// It was for Factory: what was done with it, or why nothing was, in one
    /// line, and the message it was about.
    Taken { line: String, about: Vec<String> },
    /// Which of these it is about is to be said first. In the order of their
    /// letters.
    AskBack { line: String, about: Vec<String> },
    /// Nothing of the outbox's is meant.
    NotAnAnswer,
}

/// L4's half: what to do for it.
enum Read {
    Said(OwnerReply),
    Do { message: Box<OwnerMessage>, asked: Option<String>, answer: Answer },
}

impl L4Service<'_> {
    async fn read_reply(
        &self,
        setup: &Setup,
        channel: &ChannelDecl,
        text: &str,
        in_reply_to: Option<&str>,
        written: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Read> {
        // The answer may be quicker than the next look at what the bridge
        // reported, and until then its message has no id a reply could name.
        self.follow_deliveries(setup, now).await?;
        let sends = self.state.outbox.store.sends(&channel.name, now - Duration::days(REPLY_DAYS)).await?;
        if let Some(to) = in_reply_to {
            let Some(send) = sends.iter().find(|s| s.channel_ids.iter().any(|id| id == to)) else {
                return Ok(Read::Said(OwnerReply::NotAnAnswer));
            };
            return match send.message_ids.as_slice() {
                [] => Ok(Read::Said(OwnerReply::NotAnAnswer)),
                _ if send.line == Some(Line::Which) => self.read_which(setup, channel, &sends, send, text).await,
                [id] => self.read_answer(setup, channel, said_in(&sends, send, id), id, text).await,
                _ => {
                    let link = setup.link(&inbox_href(None));
                    Ok(taken(replies::was_a_list(setup.config.language, link.as_deref()), Vec::new()))
                }
            };
        }
        // On Telegram a message that replies to nothing is the conversation
        // with an agent, as it always was.
        if !channel.kind.has_bridge() {
            return Ok(Read::Said(OwnerReply::NotAnAnswer));
        }
        // What had not been asked when it was written is not what it answers.
        let sends: Vec<Send> = sends.into_iter().filter(|s| s.at <= written).collect();
        let asked_back = sends.iter().find(|s| s.line == Some(Line::Which) && s.at >= written - Duration::hours(LETTER_HOURS));
        if let Some(which) = asked_back {
            if let Some((at, rest)) = replies::lettered(text, which.message_ids.len()) {
                let named = self.state.outbox.store.get(&which.message_ids[at..=at]).await?;
                if named.first().is_some_and(|m| Asks::of(&m.item).is_answered_by(rest)) {
                    let id = &which.message_ids[at];
                    return self.read_answer(setup, channel, said_in(&sends, which, id), id, rest).await;
                }
            }
        }
        let open = self.numbered_on(setup, channel, &sends, text).await?;
        match open.as_slice() {
            [] => Ok(Read::Said(OwnerReply::NotAnAnswer)),
            [one] => {
                let newest = sends.iter().find(|s| s.line.is_none() && s.message_ids.contains(&one.id));
                self.read_answer(setup, channel, newest, &one.id, text).await
            }
            several => Ok(self.which(setup, &several.iter().collect::<Vec<_>>())),
        }
    }

    fn which(&self, setup: &Setup, messages: &[&OwnerMessage]) -> Read {
        let shown = &messages[..messages.len().min(replies::LETTERS)];
        Read::Said(OwnerReply::AskBack {
            line: replies::which(setup.config.language, shown),
            about: shown.iter().map(|m| m.id.clone()).collect(),
        })
    }

    /// The open messages that reached `channel` alone and that `text`, on its
    /// own, could be an answer to; oldest first.
    async fn numbered_on(&self, setup: &Setup, channel: &ChannelDecl, sends: &[Send], text: &str) -> Result<Vec<OwnerMessage>> {
        let reached = |s: &&Send| s.line.is_none() && s.message_ids.len() == 1 && !matches!(s.state, SendState::Queued | SendState::Failed);
        let mut ids: Vec<String> = sends.iter().filter(reached).map(|s| s.message_ids[0].clone()).collect();
        ids.sort();
        ids.dedup();
        let mut open = self.state.outbox.store.get(&ids).await?;
        open.retain(|m| m.is_open() && !setup.reduced(m, Some(channel)) && Asks::of(&m.item).is_answered_by(text));
        open.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        let mut waiting = Vec::new();
        for message in open {
            if self.still_waits(&message).await? {
                waiting.push(message);
            }
        }
        Ok(waiting)
    }

    /// A reply to the line that asked which one is meant.
    async fn read_which(&self, setup: &Setup, channel: &ChannelDecl, sends: &[Send], send: &Send, text: &str) -> Result<Read> {
        if let Some((at, rest)) = replies::lettered(text, send.message_ids.len()) {
            let id = &send.message_ids[at];
            return self.read_answer(setup, channel, said_in(sends, send, id), id, rest).await;
        }
        // No letter, and one of them is enough to know.
        let found = self.state.outbox.store.get(&send.message_ids).await?;
        let mut open = Vec::new();
        for id in &send.message_ids {
            if let Some(message) = found.iter().find(|m| m.id == *id && m.is_open()) {
                if self.still_waits(message).await? {
                    open.push(message);
                }
            }
        }
        match open.as_slice() {
            [] => Ok(taken(replies::stale(setup.config.language), Vec::new())),
            [one] => self.read_answer(setup, channel, said_in(sends, send, &one.id), &one.id, text).await,
            several => Ok(self.which(setup, several)),
        }
    }

    /// `text` as the answer to the message `id`, which went out in `send`.
    async fn read_answer(&self, setup: &Setup, channel: &ChannelDecl, send: Option<&Send>, id: &str, text: &str) -> Result<Read> {
        let language = setup.config.language;
        let about = vec![id.to_string()];
        let Some(message) = self.state.outbox.store.get(&about).await?.pop() else {
            return Ok(taken(replies::stale(language), Vec::new()));
        };
        let link = setup.link(&message.item.href);
        // The channel was told none of its words, so what came back is not
        // read either: it goes to nobody.
        if setup.reduced(&message, Some(channel)) {
            let line = if message.is_open() { replies::answer_there(language, link.as_deref()) } else { replies::stale(language) };
            return Ok(taken(line, about));
        }
        // A text somebody sent asks nothing; a reply to it is for whoever
        // the owner talks to there.
        if message.item.source == SOURCE_NOTIFY {
            return Ok(Read::Said(OwnerReply::NotAnAnswer));
        }
        let asks = Asks::of(&message.item);
        if !message.is_open() || !self.still_waits(&message).await? {
            return Ok(taken(replies::stale(language), about));
        }
        if asks == Asks::Nothing {
            // `#463`, step 4, gives an item without a question an answer of
            // its own (`answer_item`). This is the place for it: until then
            // the owner is told where it can be dealt with.
            return Ok(taken(replies::no_question(language, link.as_deref()), about));
        }
        // An approval is about what its message said. The run may be held for
        // another step by now, under the same message.
        let said = send.and_then(|s| s.digests.get(s.message_ids.iter().position(|m| m == id)?));
        if matches!(asks, Asks::Approval | Asks::Rework) && said != Some(&message.digest) {
            return Ok(taken(replies::changed(language, link.as_deref()), about));
        }
        Ok(match asks.read(text) {
            Answer::Unclear => taken(replies::unclear(language, &asks), about),
            answer => Read::Do { asked: message.item.asked.clone(), message: Box::new(message), answer },
        })
    }

    /// Whether what `message` asked is still waiting this moment; the row may
    /// be a look behind.
    async fn still_waits(&self, message: &OwnerMessage) -> Result<bool> {
        let (Some(task), Some(run)) = (&message.item.task_id, &message.item.run_id) else { return Ok(true) };
        match Asks::of(&message.item) {
            Asks::Nothing => Ok(true),
            Asks::Question(_) => match self.still_asking(task, run).await {
                // The same words with other options are another question.
                Ok(waiting) => Ok(message.item.asked.as_ref().is_none_or(|asked| *asked == waiting.key())),
                Err(FactoryError::BadRequest(_)) => Ok(false),
                Err(e) => Err(e),
            },
            Asks::Approval | Asks::Rework => {
                let run = self.require_run(run).await?;
                Ok(run.status == RunStatus::Blocked && run.blocked_source == Some(BlockSource::Verification))
            }
        }
    }

    /// What was done with the message `channel_id` before, when the bridge
    /// did not hear it and asks again.
    async fn replied_before(&self, channel_id: &str) -> Result<Option<ReplyOutcome>> {
        let send = self.state.outbox.store.send(&line_id(channel_id)).await?;
        Ok(send.map(|s| if s.line == Some(Line::Which) { ReplyOutcome::AskedBack } else { ReplyOutcome::Taken }))
    }

    /// Queue `line`, about the owner's message `channel_id`, for the bridge.
    /// It stays in the outbox's table of sends, so that a reply to it is
    /// understood and the same message is not taken twice.
    async fn say_on(&self, channel: &str, channel_id: &str, line: String, about: Vec<String>, kind: Line, now: DateTime<Utc>) -> Result<()> {
        let id = line_id(channel_id);
        let receipt = self.deliver(channel, line, Vec::new(), id.clone()).await;
        let (state, delivery) = match &receipt {
            Ok(Receipt::Queued { id }) => (SendState::Queued, Some(id.clone())),
            Ok(_) => (SendState::Sent, None),
            Err(_) => (SendState::Failed, None),
        };
        let data = serde_json::json!({ "channel": channel, "line": kind, "messages": about });
        let send = Send {
            id,
            channel: channel.to_string(),
            message_ids: about,
            digests: Vec::new(),
            channel_ids: Vec::new(),
            reminder: 0,
            at: now,
            state,
            instead_of: None,
            delivery,
            line: Some(kind),
        };
        self.state.outbox.store.record_send(send).await?;
        let (kind, said) = match receipt {
            Ok(_) => ("owner_message_handed", "a line about a reply was handed to the bridge of"),
            Err(_) => ("owner_message_failed", "a line about a reply was not taken by"),
        };
        self.outbox_entry(kind, format!("{said} {channel}"), data).await;
        Ok(())
    }
}

/// The send that told the owner what `id` says: `to` itself, or for a line of
/// ours the newest one before it.
fn said_in<'a>(sends: &'a [Send], to: &'a Send, id: &str) -> Option<&'a Send> {
    if to.line.is_none() {
        return Some(to);
    }
    sends.iter().find(|s| s.line.is_none() && s.message_ids.iter().any(|m| m == id))
}

fn taken(line: String, about: Vec<String>) -> Read {
    Read::Said(OwnerReply::Taken { line, about })
}

/// The id of the line that answers the owner's message `channel_id`.
fn line_id(channel_id: &str) -> String {
    format!("reply:{channel_id}")
}

impl Engine {
    /// What the owner wrote on `channel`, in reply to the message the channel
    /// calls `in_reply_to` when it was one, at `written`: find what it
    /// answers and do that.
    pub(crate) async fn owner_reply(
        self: &Arc<Self>,
        channel: &str,
        text: &str,
        in_reply_to: Option<&str>,
        written: DateTime<Utc>,
    ) -> Result<OwnerReply> {
        let l4 = self.l4_service();
        let Some(setup) = l4.setup() else { return Ok(OwnerReply::NotAnAnswer) };
        let Some(declared) = ch::find(&setup.channels, channel) else { return Ok(OwnerReply::NotAnAnswer) };
        let (message, asked, answer) = match l4.read_reply(&setup, declared, text, in_reply_to, written, Utc::now()).await? {
            Read::Said(reply) => return Ok(reply),
            Read::Do { message, asked, answer } => (message, asked, answer),
        };
        let item = &message.item;
        let (task, run) = (item.task_id.clone().unwrap_or_default(), item.run_id.clone().unwrap_or_default());
        let how = format!("replied on {channel}");
        let answers = |text: &str, picked: &[usize]| {
            let (engine, asked) = (self.clone(), asked.clone());
            let by = Asked::new(&Caller::Owner, Some(how.clone()));
            let (text, picked) = (text.to_string(), picked.to_vec());
            Box::pin(async move {
                let answer = crate::operations::Answer { text: &text, picked: &picked, asked: asked.as_deref() };
                engine.answer_task(task.clone(), answer, &by).await.map(drop)
            })
        };
        let done = match &answer {
            Answer::Picked(picked) => answers("", picked).await,
            Answer::Words(words) => answers(words, &[]).await,
            Answer::Approve => Box::pin(self.decide_approval(&Caller::Owner, &run, AttestationVerdict::Pass, &how)).await.map(drop),
            Answer::Reject => Box::pin(self.decide_approval(&Caller::Owner, &run, AttestationVerdict::Fail, &how)).await.map(drop),
            Answer::AcceptRework => Box::pin(self.accept_rework(&Caller::Owner, &run)).await.map(drop),
            Answer::Unclear => Ok(()),
        };
        let language = setup.config.language;
        let line = match done {
            Ok(()) => replies::done(language, &item.title, &answer),
            Err(e) => replies::refused(language, &e.to_string()),
        };
        // The message it answered is over: look, before a reminder of it goes.
        l4.wake_outbox();
        Ok(OwnerReply::Taken { line, about: vec![message.id.clone()] })
    }

    /// `Request::ChannelReply`: [`Self::owner_reply`] for a channel with a
    /// bridge, whose line goes back through its queue.
    pub(crate) async fn channel_reply(
        self: &Arc<Self>,
        channel: &str,
        text: &str,
        in_reply_to: Option<&str>,
        channel_id: &str,
        written: Option<DateTime<Utc>>,
    ) -> Result<ReplyOutcome> {
        let l4 = self.l4_service();
        if !ch::find(&self.factory_snapshot().config.channels, channel).is_some_and(|c| c.kind.has_bridge()) {
            return Err(FactoryError::BadRequest(format!("no channel {channel:?} with a bridge is declared")));
        }
        if channel_id.trim().is_empty() {
            return Err(FactoryError::BadRequest("a reply names the message it is".into()));
        }
        let _one = l4.replies_lock().await;
        if let Some(outcome) = l4.replied_before(channel_id).await? {
            return Ok(outcome);
        }
        let (line, about, kind, outcome) = match self.owner_reply(channel, text, in_reply_to, written.unwrap_or_else(Utc::now)).await? {
            OwnerReply::NotAnAnswer => return Ok(ReplyOutcome::NotAnAnswer),
            OwnerReply::Taken { line, about } => (line, about, Line::Said, ReplyOutcome::Taken),
            OwnerReply::AskBack { line, about } => (line, about, Line::Which, ReplyOutcome::AskedBack),
        };
        l4.say_on(channel, channel_id, line, about, kind, Utc::now()).await?;
        Ok(outcome)
    }
}
