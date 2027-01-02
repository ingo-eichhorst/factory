//! `factory bridge imessage` (`#463`): carries the messages of a channel to
//! Messages on this Mac, and what the owner answers back.
//!
//! macOS lets only a program of the owner's own session use Messages, and
//! only one with Full Disk Access read its database. The daemon is neither,
//! so this runs in a terminal of that session and asks the daemon, every
//! other second: what is next, here is what became of it, here is what the
//! owner wrote. It decides nothing about an answer, and it writes ids and
//! states to its console, never a word of a message.
//!
//! What may go wrong between two of those calls:
//!
//! - it is killed after Messages took a message and before it said so. The
//!   daemon hands the message out again and says since when it was out; it is
//!   looked for in the database before it is sent a second time.
//! - the daemon does not answer. What is to be reported is kept and said
//!   first once it does, and no answer of the owner's is passed over.
//! - the database cannot be read. Then messages are sent, without a receipt,
//!   and the daemon is told, which tells the owner.

mod messages;
mod taken;

use crate::client::Client;
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration, Utc};
use clap::Args;
use factory_core::channel_queue::{ChannelClaim, ClaimedMessage, WatchedMessage};
use factory_core::protocol::{Payload, ReplyOutcome, Request, Response};
use factory_core::{BridgeProblem, DeliveryState};
use messages::{Fate, Messages};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use taken::{Taken, TakenFile, Unnamed};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PAUSE: std::time::Duration = std::time::Duration::from_secs(2);
/// The pause when the daemon wants none of it: another bridge has the
/// channel, or the channel is not declared.
const PAUSE_REFUSED: std::time::Duration = std::time::Duration::from_secs(10);
/// How long one send may take. Under the daemon's lease on a message.
const SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// A message that was out before and is not in the database is sent again
/// only this long after this bridge began and it was first out: the one
/// before it may have died while Messages was still at it.
const SETTLED_SECONDS: i64 = 90;
/// How long the row of a sent message is looked for.
const UNNAMED_HOURS: i64 = 1;
/// A failure is told once it is not a hiccup.
const READS_FAILED: u32 = 3;
const SENDS_FAILED: u32 = 2;
/// How often a reply the daemon fails on is tried before it is passed over.
const REPLY_TRIES: u32 = 5;
const HEARTBEAT_SECONDS: i64 = 30;

#[derive(Args, Debug)]
pub struct Options {
    /// The channel, as `channels:` names it. Its `to:` says to whom.
    #[arg(long)]
    channel: String,
    /// Send with this command instead of Messages: it gets the recipient as
    /// the first line of its input and the text after it, and its exit
    /// status says whether it went.
    #[arg(long, value_name = "COMMAND")]
    send_command: Option<String>,
    /// The database of Messages. Defaults to ~/Library/Messages/chat.db.
    #[arg(long, value_name = "FILE")]
    messages_db: Option<PathBuf>,
    /// The file that says which of the owner's messages Factory took, for
    /// whoever else reads that conversation. Defaults to
    /// ~/.local/state/factory/bridge-<channel>.json.
    #[arg(long, value_name = "FILE")]
    taken_file: Option<PathBuf>,
}

/// The script for `osascript`. Recipient and text are its arguments, so they
/// need no quoting -- and are in the process list while it runs.
const SCRIPT: &str = "on run argv
  tell application \"Messages\"
    set s to first service whose service type is iMessage
    send (item 2 of argv) to (buddy (item 1 of argv) of s)
  end tell
end run
";

/// The daemon's answer to one request.
trait Daemon {
    /// `Err` when it did not answer at all.
    async fn ask(&self, request: Request) -> Result<Response>;
}

impl Daemon for Client {
    async fn ask(&self, request: Request) -> Result<Response> {
        Client::ask(self, request).await
    }
}

/// `factory bridge imessage`. Runs until it is stopped.
pub async fn run(client: Client, options: Options) -> Result<()> {
    let home = || std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| anyhow!("HOME is not set; give --messages-db and --taken-file"));
    let db = match options.messages_db {
        Some(path) => path,
        None => home()?.join("Library/Messages/chat.db"),
    };
    let taken = match options.taken_file {
        Some(path) => path,
        None => home()?.join(format!(".local/state/factory/bridge-{}.json", options.channel)),
    };
    let now = Utc::now();
    // A first start begins with what comes after it. When the database
    // cannot be read now, it begins where it can be.
    let newest = Messages::open(&db).and_then(|m| m.newest()).unwrap_or(i64::MAX);
    let mut bridge = Bridge::new(client, &options.channel, options.send_command, db, TakenFile::open(&taken, &options.channel, newest, now)?, now);
    println!("bridge {} for the channel {}; what it took is in {}", short(&bridge.file.kept.bridge), options.channel, taken.display());
    loop {
        // Whatever it was -- a full disk, a daemon of another version -- may
        // be over the next time.
        let next = bridge.turn(Utc::now()).await.unwrap_or_else(|e| {
            bridge.trouble(Some(format!("{e:#}")));
            Next::Refused
        });
        for line in bridge.said.drain(..) {
            println!("{} {line}", Utc::now().format("%Y-%m-%d %H:%M:%S"));
        }
        match next {
            Next::AtOnce => {}
            Next::Pause => tokio::time::sleep(PAUSE).await,
            Next::Refused => tokio::time::sleep(PAUSE_REFUSED).await,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// Something was sent, and there may be more.
    AtOnce,
    Pause,
    Refused,
}

/// What became of one send.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Went {
    Yes,
    /// In fixed words.
    No(String),
    /// It was stopped at it, and Messages may have taken it.
    Unknown,
}

struct Bridge<D> {
    daemon: D,
    channel: String,
    send_command: Option<String>,
    send_timeout: std::time::Duration,
    db: PathBuf,
    file: TakenFile,
    started: DateTime<Utc>,
    /// Reports the daemon has not heard, oldest first.
    owed: Vec<Request>,
    reads_failed: u32,
    /// The last look at the database ended in an error.
    look_failed: bool,
    sends_failed: u32,
    /// A send that was stopped at it: the message, and when it began.
    stopped: Option<(String, DateTime<Utc>)>,
    /// Ids of rows that belong to a message of ours already, so that of two
    /// with the same words each has its own.
    found: BTreeSet<String>,
    /// How often the daemon failed on a reply, by its ROWID.
    tried: BTreeMap<i64, u32>,
    /// Lines for the console. Ids and states.
    said: Vec<String>,
    /// The last thing that was wrong, said once.
    trouble: Option<String>,
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

fn sha256(text: &str) -> String {
    Sha256::digest(text.replace("\r\n", "\n").trim().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

impl<D: Daemon> Bridge<D> {
    fn new(daemon: D, channel: &str, send_command: Option<String>, db: PathBuf, file: TakenFile, now: DateTime<Utc>) -> Self {
        Self {
            daemon,
            channel: channel.to_string(),
            send_command,
            send_timeout: SEND_TIMEOUT,
            db,
            file,
            started: now,
            owed: Vec::new(),
            reads_failed: 0,
            look_failed: false,
            sends_failed: 0,
            stopped: None,
            found: BTreeSet::new(),
            tried: BTreeMap::new(),
            said: Vec::new(),
            trouble: None,
        }
    }

    /// Something is wrong, or nothing is any more. Said when it changes, not
    /// every other second.
    fn trouble(&mut self, what: Option<String>) {
        if self.trouble != what {
            self.said.push(what.clone().unwrap_or_else(|| "all well again".into()));
            self.trouble = what;
        }
    }

    fn problem(&self) -> Option<BridgeProblem> {
        if self.reads_failed >= READS_FAILED {
            Some(BridgeProblem::CannotRead)
        } else if self.sends_failed >= SENDS_FAILED {
            Some(BridgeProblem::CannotSend)
        } else {
            None
        }
    }

    /// One round: report, ask, look, send.
    async fn turn(&mut self, now: DateTime<Utc>) -> Result<Next> {
        let (db, unreadable) = match Messages::open(&self.db) {
            Ok(db) => (Some(db), None),
            // SQLite's own words: they name the trouble and no content.
            Err(e) => (None, Some(format!("the database of Messages cannot be read: {e}"))),
        };
        let failed = db.is_none() || std::mem::take(&mut self.look_failed);
        self.reads_failed = if failed { self.reads_failed.saturating_add(1) } else { 0 };
        if !self.settle_debts().await {
            return Ok(Next::Pause);
        }
        let request = Request::ChannelClaim { channel: self.channel.clone(), bridge: self.file.kept.bridge.clone(), problem: self.problem() };
        let ChannelClaim { to, message, watch } = match self.daemon.ask(request).await {
            Ok(Response::Ok { data: Payload::ChannelClaimed { claim } }) => claim,
            Ok(Response::Error { message, .. }) => {
                self.trouble(Some(format!("the daemon refuses: {message}")));
                return Ok(Next::Refused);
            }
            Ok(_) => return Err(anyhow!("the daemon answered something else; are both of one version?")),
            Err(_) => {
                self.trouble(Some("the daemon does not answer; waiting for it".into()));
                return Ok(Next::Pause);
            }
        };
        self.found.extend(watch.iter().map(|w| w.channel_id.clone()));

        let (mut looked, mut wrong) = (false, unreadable);
        if let Some(db) = &db {
            // What the owner wrote before what is sent now: a number they
            // typed a minute ago is no answer to a question of this moment.
            looked = match self.look(db, &to, &watch, now).await {
                Ok(looked) => looked,
                Err(e) if e.is::<rusqlite::Error>() => {
                    self.look_failed = true;
                    wrong = Some(format!("the database of Messages cannot be read: {e}"));
                    false
                }
                Err(e) => return Err(e),
            };
        }
        // A daemon that went away meanwhile has been said.
        if looked || wrong.is_some() {
            self.trouble(wrong);
        }
        let next = match message {
            Some(message) => self.carry(message, db.as_ref(), &to, now).await?,
            None => Next::Pause,
        };
        if looked && now - self.file.kept.looked_at >= Duration::seconds(HEARTBEAT_SECONDS) {
            self.file.kept.looked_at = now;
        }
        self.file.save()?;
        Ok(next)
    }

    /// Say what the daemon has not heard yet. Nothing is asked for before:
    /// to ask says that nothing is in hand any more.
    async fn settle_debts(&mut self) -> bool {
        while let Some(report) = self.owed.first().cloned() {
            match self.daemon.ask(report).await {
                Ok(answer) => {
                    self.owed.remove(0);
                    if let Response::Error { message, .. } = answer {
                        self.said.push(format!("the daemon did not take a report: {message}"));
                    }
                }
                Err(_) => {
                    self.trouble(Some("the daemon does not answer; waiting for it".into()));
                    return false;
                }
            }
        }
        true
    }

    async fn report(&mut self, id: &str, state: DeliveryState, guid: Option<String>, error: Option<String>) {
        let why = error.as_ref().map(|e| format!(": {e}")).unwrap_or_default();
        self.said.push(format!("{} {}{why}", short(id), state.as_str()));
        self.owed.push(Request::ChannelReport { channel: self.channel.clone(), id: id.to_string(), state, channel_id: guid, error });
        self.settle_debts().await;
    }

    // ============================================================== looking

    /// Everything the database says: the names of what was sent, how far it
    /// got, and the owner's answers. Whether all of them were handed in.
    async fn look(&mut self, db: &Messages, to: &str, watch: &[WatchedMessage], now: DateTime<Utc>) -> Result<bool> {
        for unnamed in self.file.kept.unnamed.clone() {
            if let Some(guid) = self.row_of(db, to, &unnamed.sha256, unnamed.sent_at)? {
                self.file.kept.unnamed.retain(|u| u.id != unnamed.id);
                self.report(&unnamed.id, DeliveryState::Sent, Some(guid), None).await;
            } else if unnamed.sent_at + Duration::hours(UNNAMED_HOURS) < now {
                self.file.kept.unnamed.retain(|u| u.id != unnamed.id);
                self.said.push(format!("{} is not in the database; no receipt of it will come", short(&unnamed.id)));
            }
        }
        for message in watch {
            let (state, error) = match db.fate(&message.channel_id)? {
                Some(Fate::Failed(number)) => (DeliveryState::Failed, Some(format!("Messages could not deliver it (error {number})"))),
                Some(Fate::Read) => (DeliveryState::Read, None),
                Some(Fate::Delivered) => (DeliveryState::Delivered, None),
                Some(Fate::Sent) | None => continue,
            };
            if state > message.state {
                self.report(&message.id, state, Some(message.channel_id.clone()), error).await;
            }
        }
        // A question's reply names it by the id that was just reported.
        if !self.owed.is_empty() {
            return Ok(false);
        }
        self.read_replies(db, to, now).await
    }

    /// The row Messages wrote for what it was given at `since`.
    fn row_of(&mut self, db: &Messages, to: &str, sha: &str, since: DateTime<Utc>) -> Result<Option<String>> {
        let rows = db.own_since(to, since - Duration::seconds(2))?;
        let new: Vec<_> = rows.iter().filter(|r| !self.found.contains(&r.guid)).collect();
        let same = new.iter().find(|r| r.text.as_deref().is_some_and(|t| sha256(t) == sha));
        // One whose words cannot be read is ours when there is no other.
        let only = || new.first().filter(|r| new.len() == 1 && r.text.is_none());
        let found = same.or_else(only).map(|r| r.guid.clone());
        self.found.extend(found.clone());
        Ok(found)
    }

    async fn read_replies(&mut self, db: &Messages, to: &str, now: DateTime<Utc>) -> Result<bool> {
        let newest = db.newest()?;
        // A first start that could not read, or another database.
        if self.file.kept.looked_until > newest {
            self.file.kept.looked_until = newest;
        }
        let (incoming, until) = db.incoming(to, self.file.kept.looked_until, now)?;
        for message in incoming {
            let rowid = message.rowid;
            let request = Request::ChannelReply {
                channel: self.channel.clone(),
                text: message.text,
                in_reply_to: message.in_reply_to,
                channel_id: message.guid.clone(),
                at: Some(message.at),
                after: message.after,
            };
            match self.daemon.ask(request).await {
                Ok(Response::Ok { data: Payload::ChannelReplied { outcome } }) => {
                    if outcome != ReplyOutcome::NotAnAnswer {
                        self.file.kept.taken.push(Taken { rowid, guid: message.guid, at: now });
                        self.said.push(format!("message {rowid} was for Factory{}", if outcome == ReplyOutcome::AskedBack { ", which asks back" } else { "" }));
                    }
                }
                Ok(Response::Error { code, .. }) => {
                    let tries = self.tried.entry(rowid).or_insert(0);
                    *tries += 1;
                    if *tries < REPLY_TRIES {
                        return Ok(false);
                    }
                    self.said.push(format!("message {rowid} is passed over: the daemon failed on it {REPLY_TRIES} times ({code})"));
                }
                Ok(_) => return Err(anyhow!("the daemon answered something else")),
                Err(_) => {
                    self.trouble(Some("the daemon does not answer; waiting for it".into()));
                    return Ok(false);
                }
            }
            self.tried.remove(&rowid);
            self.file.kept.looked_until = rowid;
            // At once: whoever else reads along waits for it.
            self.file.kept.looked_at = now;
            self.file.save()?;
        }
        self.file.kept.looked_until = until;
        Ok(true)
    }

    // ============================================================== sending

    async fn carry(&mut self, message: ClaimedMessage, db: Option<&Messages>, to: &str, now: DateTime<Utc>) -> Result<Next> {
        let sha = sha256(&message.text);
        if let Some(out_since) = message.claimed_at {
            // It may have gone. Without the database nobody can know, and
            // then it is not sent: the daemon uses the fallback.
            let Some(db) = db.filter(|_| !self.look_failed) else { return Ok(Next::Pause) };
            if let Some(guid) = self.row_of(db, to, &sha, out_since)? {
                self.stopped = None;
                self.file.kept.unnamed.retain(|u| u.id != message.id);
                self.report(&message.id, DeliveryState::Sent, Some(guid), None).await;
                return Ok(Next::AtOnce);
            }
            let stopped = self.stopped.as_ref().filter(|(id, _)| *id == message.id).map_or(out_since, |(_, at)| *at);
            if now < self.started.max(out_since).max(stopped) + Duration::seconds(SETTLED_SECONDS) {
                return Ok(Next::Pause);
            }
        }
        match self.send(to, &message.text).await? {
            Went::Yes => {
                self.sends_failed = 0;
                // Written down first: killed here, this bridge finds it again.
                self.file.kept.unnamed.push(Unnamed { id: message.id.clone(), sha256: sha, sent_at: now });
                self.file.save()?;
                self.report(&message.id, DeliveryState::Sent, None, None).await;
                Ok(Next::AtOnce)
            }
            Went::No(why) => {
                self.sends_failed = self.sends_failed.saturating_add(1);
                self.report(&message.id, DeliveryState::Failed, None, Some(why)).await;
                Ok(Next::AtOnce)
            }
            Went::Unknown => {
                self.sends_failed = self.sends_failed.saturating_add(1);
                let why = format!("the send command took longer than {} seconds and was stopped", SEND_TIMEOUT.as_secs());
                if self.stopped.take().is_some_and(|(id, _)| id == message.id) {
                    // Twice is enough: the fallback is better than a third
                    // time. Should it turn up after all, that is said.
                    self.file.kept.unnamed.push(Unnamed { id: message.id.clone(), sha256: sha, sent_at: now });
                    self.report(&message.id, DeliveryState::Failed, None, Some(why)).await;
                } else {
                    // Not reported. It is handed out again, and looked for.
                    self.said.push(format!("{}: {why}", short(&message.id)));
                    self.stopped = Some((message.id, now));
                }
                Ok(Next::Pause)
            }
        }
    }

    async fn send(&self, to: &str, text: &str) -> Result<Went> {
        let (mut command, input) = match &self.send_command {
            Some(run) => {
                let mut command = tokio::process::Command::new("/bin/sh");
                command.args(["-c", run]);
                (command, format!("{to}\n{text}"))
            }
            None => {
                let mut command = tokio::process::Command::new("/usr/bin/osascript");
                command.args(["-", to, text]);
                (command, SCRIPT.to_string())
            }
        };
        command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = command.spawn().context("the send command did not start")?;
        let mut stdin = child.stdin.take();
        let mut stderr = child.stderr.take();
        let run = async {
            if let Some(stdin) = &mut stdin {
                // One that reads nothing is no failure: its status is.
                let _ = stdin.write_all(input.as_bytes()).await;
            }
            drop(stdin.take());
            let mut said = Vec::new();
            if let Some(stderr) = &mut stderr {
                let _ = stderr.take(64 * 1024).read_to_end(&mut said).await;
            }
            (child.wait().await, said)
        };
        let Ok((status, said)) = tokio::time::timeout(self.send_timeout, run).await else { return Ok(Went::Unknown) };
        let status = status.context("the send command")?;
        if status.success() {
            return Ok(Went::Yes);
        }
        Ok(Went::No(why(status.code(), &String::from_utf8_lossy(&said))))
    }
}

/// Why a send failed, without what the command printed: that may quote the
/// message. AppleScript ends its error with a number in brackets, and the
/// number says enough.
fn why(code: Option<i32>, said: &str) -> String {
    let status = code.map_or_else(|| "a signal".to_string(), |c| format!("exit status {c}"));
    let number = said.trim_end().strip_suffix(')').and_then(|s| s.rsplit_once('(')).map(|(_, n)| n).filter(|n| n.parse::<i32>().is_ok());
    match number {
        Some("-1743") => "this terminal may not control Messages (-1743)".into(),
        Some(number) => format!("the send command ended with {status} ({number})"),
        None => format!("the send command ended with {status}"),
    }
}

#[cfg(test)]
mod tests;
