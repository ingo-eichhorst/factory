//! Owner messages (`#463`): one thing the owner should know or decide, and
//! the outbox that holds them.
//!
//! A **source** -- the attention queue, the reporting clock, a date, a run's
//! `factory notify owner` -- says what is so now, as an [`OwnerItem`] with a
//! key. The outbox makes one [`OwnerMessage`] of it, gives it a [`Class`],
//! and sends it once, on the channel and at the time the owner configured
//! for that class. Nothing here knows a source by name: what an item is
//! called, says and links to comes with it, and its kind only picks its
//! class.
//!
//! Everything in this module is L4's own, pure, and told the time:
//!
//! - [`config`]: the root config's `notifications:` block;
//! - [`route`]: which class an item has, when it is due, what goes together;
//! - [`sync`]: what one look at the sources changes;
//! - [`manager`]: the orchestrator's turn at a message, before the owner's;
//! - [`rules`]: the owner's standing rules, in the orchestrator's policy file;
//! - [`render`]: the words;
//! - [`replies`]: what a reply on a channel answers, and the line back;
//! - [`counts`]: how the messages went, in numbers, for the metrics;
//! - [`report`]: when the daily report goes, and what became of the last;
//! - [`store`]: the tables.
//!
//! The daemon's `owner_items.rs` gathers the items across the levels, and
//! its `outbox.rs` runs the pass and hands the sends down to L3.

pub mod config;
pub mod counts;
pub mod manager;
pub mod render;
pub mod replies;
pub mod report;
pub mod route;
pub mod rules;
pub mod store;
pub mod sync;

use crate::choice::Choice;
use crate::operations::{Action, ExceptionKind, Severity};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use manager::{Handover, ManagerTurn, Outcome, Undecided, Why};

/// How soon, and how loudly, the owner hears of something.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    /// Damage or a legal deadline is near.
    Urgent,
    /// Work waits for the owner.
    Question,
    /// Good to know, nothing to do.
    Update,
    /// For the record.
    Report,
}

impl Class {
    pub const ALL: [Self; 4] = [Self::Urgent, Self::Question, Self::Update, Self::Report];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Urgent => "urgent",
            Self::Question => "question",
            Self::Update => "update",
            Self::Report => "report",
        }
    }
}

impl std::fmt::Display for Class {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for Class {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|c| c.as_str() == s.trim())
            .ok_or_else(|| format!("{s:?} is not a class; it is urgent, question, update or report"))
    }
}

/// Where a message stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Not sent yet: its time has not come, or a send is being tried again.
    Waiting,
    /// The orchestrator has it first ([`manager`]), or has settled it while
    /// its source still reports it. Nothing goes to the owner either way.
    WithManager,
    /// The channel took it.
    Sent,
    /// The channel says it arrived. Telegram never does.
    Delivered,
    Read,
    /// The owner has answered it. It stays open while its source still
    /// reports it, and nothing more is sent for it.
    Answered,
    /// Its source no longer reports it, or it needed nothing but to arrive.
    Settled,
    /// Every try failed.
    Failed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::WithManager => "with_manager",
            Self::Sent => "sent",
            Self::Delivered => "delivered",
            Self::Read => "read",
            Self::Answered => "answered",
            Self::Settled => "settled",
            Self::Failed => "failed",
        }
    }
}

// What is not an exception of the attention queue, by kind.
pub const KIND_APPROVAL: &str = "approval";
pub const KIND_DEADLINE: &str = "deadline";
pub const KIND_DATE: &str = "date";
pub const KIND_SERVER: &str = "server";
pub const KIND_SKILL_PROPOSAL: &str = "skill_proposal";
pub const KIND_BACKUP: &str = "backup";
pub const KIND_INTAKE: &str = "intake";
pub const KIND_NOTIFY: &str = "notify";
pub const KIND_BRIDGE: &str = "bridge";
pub const KIND_BUDGET: &str = "budget";

const OTHER_KINDS: [&str; 10] = [
    KIND_APPROVAL,
    KIND_DEADLINE,
    KIND_DATE,
    KIND_SERVER,
    KIND_SKILL_PROPOSAL,
    KIND_BACKUP,
    KIND_INTAKE,
    KIND_NOTIFY,
    KIND_BRIDGE,
    KIND_BUDGET,
];

pub const SOURCE_OPERATIONS: &str = "operations";
pub const SOURCE_CLOCK: &str = "clock";
pub const SOURCE_DATES: &str = "dates";
pub const SOURCE_ENVIRONMENTS: &str = "environments";
pub const SOURCE_SKILLS: &str = "skills";
pub const SOURCE_BACKUP: &str = "backup";
pub const SOURCE_INTAKE: &str = "intake";
/// What was put in by hand, with `factory notify owner`. Nothing can be
/// asked whether it still holds.
pub const SOURCE_NOTIFY: &str = "notify";
pub const SOURCE_BRIDGE: &str = "bridge";
/// The budgets that reached a step (`#471`).
pub const SOURCE_BUDGET: &str = "budget";

pub const SOURCES: [&str; 10] = [
    SOURCE_OPERATIONS,
    SOURCE_CLOCK,
    SOURCE_DATES,
    SOURCE_ENVIRONMENTS,
    SOURCE_SKILLS,
    SOURCE_BACKUP,
    SOURCE_INTAKE,
    SOURCE_NOTIFY,
    SOURCE_BRIDGE,
    SOURCE_BUDGET,
];

/// Every kind an item can have, which is what a rule may name.
pub fn kinds() -> Vec<&'static str> {
    ExceptionKind::ALL.iter().map(|k| k.as_str()).chain(OTHER_KINDS).collect()
}

/// The name `factory notify` and `--deliver` know the outbox by.
pub const OWNER: &str = "owner";

/// The journal the outbox writes to. Not a task, so an id of its own like
/// the other `factory:` journals: `factory task log factory:outbox`.
pub const OUTBOX_JOURNAL: &str = "factory:outbox";

/// The longest text `factory notify owner` takes, in the UTF-16 units Telegram
/// counts. Its text is kept nowhere else, so it is refused when it is too
/// long rather than cut.
pub const NOTIFY_LIMIT: usize = 3000;

/// What a source says now: the facts of one thing, in plain words, and what
/// makes it the same thing the next time it is looked at.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct OwnerItem {
    /// Stable for as long as it is the same thing, and never a text, an age
    /// or a count: a key is journaled, and a changed one is a new message.
    pub key: String,
    /// One of [`kinds`].
    pub kind: String,
    /// One of [`SOURCES`].
    pub source: String,
    /// The default for its kind; the owner's rules come after.
    pub class: Class,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<Severity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub title: String,
    pub text: String,
    /// The UI fragment that opens exactly this.
    pub href: String,
    pub since: DateTime<Utc>,
    /// Which question of its run this is (`choice::Waiting::key`): an answer
    /// is about the one its sender was shown, and no other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
    /// The answers it offers to pick from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice: Option<Choice>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tried: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_owner: Option<String>,
    /// Other scopes whose words are in the text. Who may not read one of
    /// them may not read this either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_of: Vec<String>,
}

/// Sizes, never words: an item printed by accident must not put a question
/// into a log.
impl std::fmt::Debug for OwnerItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnerItem")
            .field("key", &self.key)
            .field("kind", &self.kind)
            .field("class", &self.class)
            .field("scope", &self.scope)
            .field("text", &(self.title.len() + self.text.len()))
            .field("options", &self.options().len())
            .finish()
    }
}

impl OwnerItem {
    fn options(&self) -> &[String] {
        self.choice.as_ref().map(|c| c.options.as_slice()).unwrap_or_default()
    }

    /// An answer typed on the channel can settle it.
    pub fn is_answerable(&self) -> bool {
        self.actions.contains(&Action::Answer)
    }

    /// The channel this is about: that its bridge is silent is not said on it.
    pub fn about_channel(&self) -> Option<&str> {
        self.key.strip_prefix(KIND_BRIDGE)?.strip_prefix(':').filter(|_| self.source == SOURCE_BRIDGE)
    }

    /// Every occurrence is its own message, however soon it follows the last:
    /// the agent asked again, or a run waits for its next approval.
    pub fn asks_anew(&self) -> bool {
        self.kind == ExceptionKind::Blocked.as_str() || self.kind == KIND_APPROVAL
    }

    /// Everything that was somebody's words, gone. What is left says that
    /// there was something, when, and what became of it.
    pub fn blank(&mut self) {
        self.title.clear();
        self.text.clear();
        self.choice = None;
        self.recommendation = None;
        self.tried = None;
        self.why_owner = None;
    }

    /// SHA-256 over what it says: how the journal names a text, and how a
    /// repeated `factory notify owner` is recognised once the text is gone.
    pub fn digest(&self) -> String {
        sha256_hex(format!("{}\u{0}{}\u{0}{}", self.title, self.text, self.options().join("\u{0}")).as_bytes())
    }

    /// What a number picks from, as a name for it; empty when it offers
    /// nothing. The facts beside it may move and the numbers still hold.
    pub fn offer(&self) -> String {
        self.choice.as_ref().map(|choice| sha256_hex(serde_json::to_string(choice).unwrap_or_default().as_bytes())).unwrap_or_default()
    }
}

/// A send a channel's bridge has: the channel takes it into its queue, and
/// says later what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OnItsWay {
    /// [`Send::id`].
    pub send: String,
    /// What the channel's queue calls it.
    pub delivery: String,
    pub channel: String,
    /// When the queue took it.
    pub at: DateTime<Utc>,
    /// [`OwnerMessage::digest`] of what it says.
    pub digest: String,
    /// It stands in for another channel, and nothing stands in for it.
    #[serde(default)]
    pub stood_in: bool,
    pub leg: Leg,
}

/// How far that is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Leg {
    /// In the queue, or in the bridge's hands.
    Queued,
    /// The app took it; whether it arrived is still open.
    Went,
    /// It did not go, and the fallback has not taken it yet.
    Bounced,
}

/// One row of the outbox.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OwnerMessage {
    pub id: String,
    pub item: OwnerItem,
    /// After the owner's rules.
    pub class: Class,
    pub state: State,
    /// What its first send is timed from.
    pub created_at: DateTime<Utc>,
    /// When something of it goes out next: the first send, another try, or
    /// a reminder. `None` when nothing more will.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<DateTime<Utc>>,
    /// How many times it reached a channel; the first is not a reminder.
    #[serde(default)]
    pub sends: u32,
    /// How many sends are over, whether they went or were given up.
    #[serde(default)]
    pub rounds: u32,
    /// Failed tries of the send that is under way.
    #[serde(default)]
    pub attempts: u32,
    /// The last try, whatever became of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tried_at: Option<DateTime<Utc>>,
    /// When it reached a channel for the first time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_sent_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sent_at: Option<DateTime<Utc>>,
    /// When the channel's bridge said that it was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<DateTime<Utc>>,
    /// When the owner answered it, or somebody in their place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<DateTime<Utc>>,
    /// When a send of it was given up, because every try had failed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub given_up: Vec<DateTime<Utc>>,
    /// The channel the last send went out on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Its newest send, while a bridge still has something to say about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_its_way: Option<OnItsWay>,
    /// The orchestrator's turn at it, when it had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<ManagerTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_at: Option<DateTime<Utc>>,
    /// `source`, `manager`, `delivered`, `sent`, `expired`, or who answered
    /// and where -- which is known before it is settled, while its source
    /// still reports what was answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_by: Option<String>,
    /// Why the last try failed, as the channel reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// [`OwnerItem::digest`] of what it said, kept once the words are gone.
    pub digest: String,
}

impl OwnerMessage {
    pub fn new(item: OwnerItem, class: Class, now: DateTime<Utc>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            class,
            state: State::Waiting,
            created_at: now,
            due_at: None,
            sends: 0,
            rounds: 0,
            attempts: 0,
            tried_at: None,
            first_sent_at: None,
            last_sent_at: None,
            read_at: None,
            answered_at: None,
            given_up: Vec::new(),
            channel: None,
            on_its_way: None,
            manager: None,
            settled_at: None,
            settled_by: None,
            error: None,
            digest: item.digest(),
            item,
        }
    }

    pub fn is_open(&self) -> bool {
        self.settled_at.is_none()
    }

    /// Nobody waits for it any more: no reminder, no place in the next
    /// bundle, and no words kept.
    pub fn settle(&mut self, state: State, by: &str, now: DateTime<Utc>) {
        self.state = state;
        self.settled_at = Some(now);
        self.settled_by = Some(by.to_string());
        self.due_at = None;
        self.on_its_way = None;
        self.item.blank();
        if let Some(turn) = &mut self.manager {
            turn.blank();
        }
    }
}

/// What became of one send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendState {
    /// In the queue of the channel's bridge.
    Queued,
    Sent,
    /// The channel had all of it and did not say whether it takes it. It
    /// counts as sent.
    Unconfirmed,
    /// Only a channel with a bridge gets further than `Sent`.
    Delivered,
    Read,
    /// It did not go, or was taken back before it could.
    Failed,
}

/// One message on a channel: one owner message, or several in a bundle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Send {
    /// Worked out from what it carries ([`route::send_id`]), so the same
    /// send tried again is the same row.
    pub id: String,
    pub channel: String,
    /// The owner messages in it.
    pub message_ids: Vec<String>,
    /// What each of them said then ([`OwnerMessage::digest`]), in the same
    /// order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub digests: Vec<String>,
    /// What each of them offered to pick from then ([`OwnerItem::offer`]), in
    /// the same order: a number in a reply is about these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offers: Vec<String>,
    /// The ids the channel gave it, which is what a reply names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_ids: Vec<String>,
    /// 0 is the first send.
    #[serde(default)]
    pub reminder: u32,
    pub at: DateTime<Utc>,
    pub state: SendState,
    /// The channel that did not work, when this one stood in for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instead_of: Option<String>,
    /// What the queue of the channel's bridge calls it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// When it has lain with that bridge longer than its route gives it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub late_at: Option<DateTime<Utc>>,
    /// When it left that queue: it went, or was taken back. Not when the
    /// bridge said that it could not go.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_at: Option<DateTime<Utc>>,
    /// It is a line about something the owner wrote there: an answer to a
    /// reply, with the messages it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<Line>,
}

/// What a line about the owner's reply is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Line {
    /// It says what was done.
    Done,
    /// It says why nothing was done, and what would be an answer.
    Said,
    /// It asks which of its messages was meant: A is the first, B the second.
    Which,
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Eight characters that stand for a text in a key.
pub fn short_digest(text: &str) -> String {
    sha256_hex(text.as_bytes())[..8].to_string()
}

/// One URL segment, written as the UI's own `encodeURIComponent` does.
pub fn encode_segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The Inbox of `scope`, or of every scope: where an item without a page of
/// its own is found.
pub fn inbox_href(scope: Option<&str>) -> String {
    format!("#{}/dash/inbox", scope.map_or_else(|| "all".into(), encode_segment))
}

/// A task, open over the scope's task list.
pub fn task_href(scope: Option<&str>, task: &str) -> String {
    format!("#{}/proc/tasks/task/{}", scope.map_or_else(|| "all".into(), encode_segment), encode_segment(task))
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    pub fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    pub fn item(key: &str, class: Class) -> OwnerItem {
        OwnerItem {
            key: key.into(),
            kind: "failed_exhausted".into(),
            source: SOURCE_OPERATIONS.into(),
            class,
            severity: None,
            scope: Some("demo".into()),
            task_id: Some("t1".into()),
            run_id: None,
            agent: None,
            title: format!("title of {key}"),
            text: format!("text of {key}"),
            href: task_href(Some("demo"), "t1"),
            since: at("2026-11-02T09:00:00Z"),
            asked: None,
            choice: None,
            actions: Vec::new(),
            recommendation: None,
            tried: None,
            why_owner: None,
            also_of: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{testing::*, *};

    #[test]
    fn an_item_printed_by_accident_shows_no_words() {
        let mut item = item("blocked:r1:00000000", Class::Question);
        item.title = "a private title".into();
        item.text = "a private question".into();
        item.choice = Choice::one_of(vec!["a private option".into()]);
        let message = OwnerMessage::new(item, Class::Question, at("2026-11-02T09:00:00Z"));
        let shown = format!("{message:?}");
        assert!(shown.contains("blocked:r1:00000000") && !shown.contains("private"), "{shown}");
    }

    #[test]
    fn a_settled_message_keeps_what_it_was_and_none_of_its_words() {
        let mut asked = item("blocked:r1:00000000", Class::Question);
        asked.choice = Choice::one_of(vec!["eu".into(), "us".into()]);
        asked.recommendation = Some("eu".into());
        asked.tried = Some("asked the docs".into());
        asked.why_owner = Some("it costs money".into());
        let mut message = OwnerMessage::new(asked, Class::Question, at("2026-11-02T09:00:00Z"));
        let digest = message.digest.clone();
        message.settle(State::Settled, "source", at("2026-11-02T10:00:00Z"));
        let kept = serde_json::to_string(&message).unwrap();
        for word in ["title of", "text of", "eu", "docs", "money"] {
            assert!(!kept.contains(word), "{word} is still in {kept}");
        }
        assert_eq!((message.item.key.as_str(), message.item.scope.as_deref()), ("blocked:r1:00000000", Some("demo")));
        assert_eq!(message.digest, digest);
        assert!(!message.is_open() && message.due_at.is_none());
    }

    #[test]
    fn a_class_reads_back_from_its_name_and_a_wrong_one_says_which_there_are() {
        for class in Class::ALL {
            assert_eq!(class.as_str().parse::<Class>().unwrap(), class);
            assert_eq!(serde_json::to_string(&class).unwrap(), format!("{:?}", class.as_str()));
        }
        assert!("loud".parse::<Class>().unwrap_err().contains("urgent, question, update or report"));
    }

    #[test]
    fn a_scope_with_a_slash_or_an_umlaut_stays_one_segment_of_its_link() {
        assert_eq!(inbox_href(Some("a/b ü")), "#a%2Fb%20%C3%BC/dash/inbox");
        assert_eq!(task_href(None, "t-1"), "#all/proc/tasks/task/t-1");
    }

    #[test]
    fn every_kind_is_named_once() {
        let mut named = kinds();
        named.sort();
        let all = named.len();
        named.dedup();
        assert_eq!(all, named.len());
        assert_eq!(all, ExceptionKind::ALL.len() + OTHER_KINDS.len());
    }
}
