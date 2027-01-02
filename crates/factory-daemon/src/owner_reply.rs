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
//! Somebody else may write there too, and ask for a number. So an approval
//! takes one on its own only right after a message of ours about it, and is
//! asked about by letter in every other case: what it lets go may not be
//! undone. The same holds for what the manager carries out once it is said.
//!
//! A number is about the options its message showed. When others are offered
//! by now -- an urgent message goes out before the manager has put any to it
//! -- the number picks nothing.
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
use factory_process::owner_messages::{inbox_href, Line, OwnerMessage, Send, SendState, State, SOURCE_NOTIFY};
use std::sync::Arc;

/// How far back a reply may reach for the message it is to.
const REPLY_DAYS: i64 = 14;
/// How long a letter on its own still means one of the last ones asked about.
const LETTER_HOURS: i64 = 24;

/// Something the owner wrote on a channel, and where it stands.
#[derive(Clone, Copy)]
pub(crate) struct Written<'a> {
    pub text: &'a str,
    /// The message it is a reply to, by the channel's id.
    pub in_reply_to: Option<&'a str>,
    pub at: DateTime<Utc>,
    /// The newest message that went out before it there, whoever sent it.
    /// `None` when that is not known.
    pub after: Option<&'a str>,
}

/// What became of something the owner wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OwnerReply {
    /// It was for Factory and was done: what, in one line, and the message it
    /// was about.
    Done { line: String, about: Vec<String> },
    /// It was for Factory, and nothing was done with it: why, and the message
    /// it was about.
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
        written: Written<'_>,
        now: DateTime<Utc>,
    ) -> Result<Read> {
        let text = written.text;
        // The answer may be quicker than the next look at what the bridge
        // reported, and until then its message has no id a reply could name.
        self.follow_deliveries(setup, now).await?;
        let sends = self.state.outbox.store.sends(&channel.name, now - Duration::days(REPLY_DAYS)).await?;
        if let Some(to) = written.in_reply_to {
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
        let sends: Vec<Send> = sends.into_iter().filter(|s| s.at <= written.at).collect();
        // Ours, when the last thing the owner saw there was: then everything
        // up to it is what they had seen of us.
        let before = written.after.and_then(|after| sends.iter().find(|s| reached(s) && s.channel_ids.iter().any(|id| id == after)));
        let seen: Vec<Send> = before.map(|b| sends.iter().filter(|s| s.at <= b.at && reached(s)).cloned().collect()).unwrap_or_default();

        let letters = |s: &&Send| s.line == Some(Line::Which) && s.at >= written.at - Duration::hours(LETTER_HOURS);
        let last_seen = seen.iter().find(letters);
        if let Some(which) = last_seen.or_else(|| sends.iter().find(letters)) {
            if let Some((at, rest)) = replies::lettered(text, which.message_ids.len()) {
                let id = &which.message_ids[at];
                let named = self.state.outbox.store.get(std::slice::from_ref(id)).await?;
                if named.first().is_some_and(|m| Asks::of(&m.item).is_answered_by(rest)) {
                    if last_seen.is_some() {
                        return self.read_answer(setup, channel, said_in(&seen, which, id), id, rest).await;
                    }
                    // Somebody else wrote since, and a letter may be for them.
                    let open = self.numbered_on(setup, channel, &sends, rest).await?;
                    return Ok(match open.iter().any(|m| m.id == *id) {
                        true => self.which(setup, &open.iter().collect::<Vec<_>>()),
                        false => Read::Said(OwnerReply::NotAnAnswer),
                    });
                }
            }
        }
        let open = self.numbered_on(setup, channel, &sends, text).await?;
        match open.as_slice() {
            [] => Ok(Read::Said(OwnerReply::NotAnAnswer)),
            [one] => {
                let told = |sends: &[Send]| sends.iter().find(|s| s.line.is_none() && reached(s) && s.message_ids.contains(&one.id)).cloned();
                // A rejected approval stays open, and a number under "rejected"
                // is no answer to what was asked before it.
                let asked = |b: &Send| b.message_ids == [one.id.clone()] && b.line != Some(Line::Done);
                let said = match Asks::of(&one.item) {
                    Asks::Approval | Asks::Rework | Asks::Decision(_) if before.is_some_and(asked) => told(&seen),
                    Asks::Approval | Asks::Rework | Asks::Decision(_) => return Ok(self.which(setup, &[one])),
                    Asks::Question(_) | Asks::Nothing => told(&sends),
                };
                self.read_answer(setup, channel, said.as_ref(), &one.id, text).await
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
        let alone = |s: &&Send| s.line.is_none() && s.message_ids.len() == 1 && reached(s);
        let mut ids: Vec<String> = sends.iter().filter(alone).map(|s| s.message_ids[0].clone()).collect();
        ids.sort();
        ids.dedup();
        let mut open = self.state.outbox.store.get(&ids).await?;
        open.retain(|m| {
            let asks = Asks::of(&m.item);
            // Nobody waits for a word on what the manager has settled.
            let over = matches!(asks, Asks::Decision(_)) && m.is_dealt_with();
            m.is_open() && !over && !setup.reduced(m, Some(channel)) && asks.is_answered_by(text)
        });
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
        // Nobody asked anything, and nobody would do what is said: the owner
        // is told where it can be dealt with.
        if asks == Asks::Nothing || (matches!(asks, Asks::Decision(_)) && !setup.carries_out(&message.item)) {
            return Ok(taken(replies::no_question(language, link.as_deref()), about));
        }
        let at = |s: &Send| s.message_ids.iter().position(|m| m == id);
        // An approval is about what its message said. The run may be held for
        // another step by now, under the same message.
        let said = send.and_then(|s| s.digests.get(at(s)?));
        if matches!(asks, Asks::Approval | Asks::Rework) && said != Some(&message.digest) {
            return Ok(taken(replies::changed(language, link.as_deref()), about));
        }
        let offered = send.and_then(|s| s.offers.get(at(s)?));
        Ok(match asks.read(text) {
            Answer::Picked(_) if offered != Some(&message.item.offer()) => taken(replies::changed(language, link.as_deref()), about),
            Answer::Unclear => taken(replies::unclear(language, &asks), about),
            answer => Read::Do { asked: message.item.asked.clone(), message: Box::new(message), answer },
        })
    }

    /// Whether what `message` asked is still waiting this moment; the row may
    /// be a look behind.
    async fn still_waits(&self, message: &OwnerMessage) -> Result<bool> {
        let asks = Asks::of(&message.item);
        // The manager has the owner's word, and its source goes on reporting
        // it until that is done.
        if matches!(asks, Asks::Decision(_)) {
            return Ok(message.state != State::Answered);
        }
        let (Some(task), Some(run)) = (&message.item.task_id, &message.item.run_id) else { return Ok(true) };
        match asks {
            Asks::Nothing | Asks::Decision(_) => Ok(true),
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

    async fn is_owner_message(&self, id: &str) -> Result<bool> {
        Ok(!self.state.outbox.store.get(std::slice::from_ref(&id.to_string())).await?.is_empty())
    }

    /// Draw the buttons under `channel`'s message `message` again, with
    /// `picked` ticked, when it is about the owner message `about`. Whether it
    /// is: otherwise `about` is a run.
    pub(crate) async fn tick_item(&self, channel: &str, about: &str, message: i64, picked: &[usize]) -> Result<bool> {
        let Some(row) = self.state.outbox.store.get(std::slice::from_ref(&about.to_string())).await?.pop() else { return Ok(false) };
        if !row.is_open() || !self.still_waits(&row).await? {
            return Err(FactoryError::BadRequest("that has been answered already".into()));
        }
        let language = self.setup().map(|s| s.config.language).unwrap_or_default();
        self.redraw_ticks(channel, about, row.item.choice.as_ref(), message, picked, language).await?;
        Ok(true)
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
            offers: Vec::new(),
            channel_ids: Vec::new(),
            reminder: 0,
            at: now,
            state,
            instead_of: None,
            delivery,
            late_at: None,
            left_at: None,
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

/// Whether the owner can have seen it.
fn reached(send: &Send) -> bool {
    !matches!(send.state, SendState::Queued | SendState::Failed)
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
    /// What the owner wrote on `channel`: find what it answers and do that.
    pub(crate) async fn owner_reply(self: &Arc<Self>, channel: &str, written: Written<'_>) -> Result<OwnerReply> {
        let l4 = self.l4_service();
        let Some(setup) = l4.setup() else { return Ok(OwnerReply::NotAnAnswer) };
        let Some(declared) = ch::find(&setup.channels, channel) else { return Ok(OwnerReply::NotAnAnswer) };
        let (message, asked, answer) = match l4.read_reply(&setup, declared, written, Utc::now()).await? {
            Read::Said(reply) => return Ok(reply),
            Read::Do { message, asked, answer } => (message, asked, answer),
        };
        let item = &message.item;
        let (task, run) = (item.task_id.clone().unwrap_or_default(), item.run_id.clone().unwrap_or_default());
        let how = format!("replied on {channel}");
        // What no run asked is the manager's to carry out.
        let decides = matches!(Asks::of(item), Asks::Decision(_)).then(|| message.id.clone());
        let answers = |text: &str, picked: &[usize]| {
            let (engine, asked, decides) = (self.clone(), asked.clone(), decides.clone());
            let by = Asked::new(&Caller::Owner, Some(how.clone()));
            let (text, picked) = (text.to_string(), picked.to_vec());
            Box::pin(async move {
                if let Some(id) = decides {
                    return engine.answer_item(&id, &text, &picked, &by).await.map(drop);
                }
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
        let about = vec![message.id.clone()];
        let said = if decides.is_some() { replies::carried_out } else { replies::done };
        let reply = match done {
            Ok(()) => OwnerReply::Done { line: said(language, &item.title, &answer), about },
            Err(e) => OwnerReply::Taken { line: replies::refused(language, &e.to_string()), about },
        };
        // The message it answered is over: look, before a reminder of it goes.
        l4.wake_outbox();
        Ok(reply)
    }

    /// A press of a button under the message `about` (`escalation::buttons`),
    /// in the channel's own `message`: the numbers it stands for, as a reply
    /// to that. `None` when `about` is no message of the outbox's, but the run
    /// whose question it is.
    pub(crate) async fn owner_press(self: &Arc<Self>, channel: &str, about: &str, message: i64, picked: &[usize]) -> Result<Option<OwnerReply>> {
        if !self.l4_service().is_owner_message(about).await? {
            return Ok(None);
        }
        let numbers: Vec<String> = picked.iter().map(|i| (i + 1).to_string()).collect();
        let text = if numbers.is_empty() { "none".to_string() } else { numbers.join(" ") };
        let to = message.to_string();
        let written = Written { text: &text, in_reply_to: Some(&to), at: Utc::now(), after: None };
        self.owner_reply(channel, written).await.map(Some)
    }

    /// `Request::ChannelReply`: [`Self::owner_reply`] for a channel with a
    /// bridge, whose line goes back through its queue.
    pub(crate) async fn channel_reply(self: &Arc<Self>, channel: &str, channel_id: &str, written: Written<'_>) -> Result<ReplyOutcome> {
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
        let (line, about, kind, outcome) = match self.owner_reply(channel, written).await? {
            OwnerReply::NotAnAnswer => return Ok(ReplyOutcome::NotAnAnswer),
            OwnerReply::Done { line, about } => (line, about, Line::Done, ReplyOutcome::Taken),
            OwnerReply::Taken { line, about } => (line, about, Line::Said, ReplyOutcome::Taken),
            OwnerReply::AskBack { line, about } => (line, about, Line::Which, ReplyOutcome::AskedBack),
        };
        l4.say_on(channel, channel_id, line, about, kind, Utc::now()).await?;
        Ok(outcome)
    }
}
