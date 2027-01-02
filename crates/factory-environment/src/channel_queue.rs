//! The queue of a channel with a bridge (`#463`): what the daemon wants sent,
//! until the bridge has sent it and said so.
//!
//! One row per message. Its text is there only while the message waits;
//! once it went, failed or was taken back the text is gone, and the
//! connection overwrites what the row held instead of leaving it in the
//! file's free pages. The recipient is never in it.
//!
//! A bridge **claims** one message at a time. It has it for [`LEASE_SECONDS`]
//! then; a message whose bridge was never heard of again is handed out once
//! more, marked with when it was first claimed, so that the bridge looks
//! whether it went before it sends it a second time. What is not claimed
//! within [`WAIT_HOURS`] is given up: a question of yesterday that arrives
//! today helps nobody.
//!
//! [`Bridges`] is the other half: who the one bridge of a channel is, when it
//! was last heard of and what it says is wrong. It lives in memory, as a hold
//! on a bot token does.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use factory_kernel::{BridgeProblem, ChannelBridge, ChannelDeliveriesFact, ChannelDelivery, DeliveryState, FactoryError, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// How long a bridge has for what it claimed: longer than one send may take.
pub const LEASE_SECONDS: i64 = 120;
/// How long a message waits for a bridge before it is given up.
pub const WAIT_HOURS: i64 = 24;
/// How long after it was sent a message is asked about: whether it arrived,
/// and whether it was read.
pub const WATCH_DAYS: i64 = 7;
/// How long a row is kept, for what may still name it.
pub const KEEP_DAYS: i64 = 30;
/// The longest text, in characters. Messages would take more; nobody reads it.
pub const TEXT_LIMIT: usize = 8000;
/// Another bridge may take a channel over when the one before it has not
/// been heard of for this long: longer than its slowest step.
pub const BRIDGE_GONE_SECONDS: i64 = 120;
/// The daemon looks at its bridges several times a minute. When it did not
/// for this long the Mac slept or nobody asked, and a silence across that
/// gap is not the bridge's.
const LOOKS_APART_SECONDS: i64 = 180;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS channel_outgoing (
    id TEXT PRIMARY KEY,
    channel TEXT NOT NULL,
    digest TEXT NOT NULL,
    state TEXT NOT NULL,
    queued_at TEXT NOT NULL,
    at TEXT NOT NULL,
    text TEXT,
    bridge TEXT,
    claimed_at TEXT,
    leased_until TEXT,
    channel_id TEXT,
    error TEXT,
    run TEXT,
    task TEXT
);
CREATE INDEX IF NOT EXISTS channel_outgoing_waiting ON channel_outgoing (channel, queued_at) WHERE state = 'queued';
CREATE INDEX IF NOT EXISTS channel_outgoing_digest ON channel_outgoing (channel, digest);
CREATE INDEX IF NOT EXISTS channel_outgoing_queued ON channel_outgoing (queued_at);
";

/// Why a message that was taken back counts as failed.
const WITHDRAWN: &str = "it was taken back before it went";
const GIVEN_UP: &str = "no bridge took it within a day";

fn error(error: impl std::fmt::Display) -> FactoryError {
    FactoryError::adapter("channel queue sqlite", error.to_string())
}

/// Fixed width, so the column sorts as the times do.
fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn time(text: String) -> rusqlite::Result<DateTime<Utc>> {
    text.parse().map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e)))
}

fn state(text: &str) -> DeliveryState {
    use DeliveryState::*;
    [Queued, Sent, Delivered, Read].into_iter().find(|s| s.as_str() == text).unwrap_or(Failed)
}

/// One message for the queue.
pub struct NewMessage {
    pub channel: String,
    /// `channels::message_digest`: what makes two sends the same message.
    pub digest: String,
    pub text: String,
    pub run: Option<String>,
    pub task: Option<String>,
}

/// One message a bridge is to send. It prints without its text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedMessage {
    pub id: String,
    pub text: String,
    /// Set when it was handed out before and nothing was heard of it: since
    /// then it may have gone. Look before sending it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for ClaimedMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimedMessage").field("id", &self.id).field("text", &self.text.len()).field("claimed_at", &self.claimed_at).finish()
    }
}

/// A message that went, and whose arrival or reading is still to be seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchedMessage {
    pub id: String,
    pub channel_id: String,
    pub state: DeliveryState,
}

/// What a bridge gets for one call: the recipient, at most one message to
/// send, and the ones to keep an eye on. It prints without the recipient.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelClaim {
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<ClaimedMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch: Vec<WatchedMessage>,
}

impl std::fmt::Debug for ChannelClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelClaim").field("message", &self.message).field("watch", &self.watch).finish()
    }
}

#[derive(Clone)]
pub struct ChannelQueue {
    conn: Arc<Mutex<Connection>>,
}

impl ChannelQueue {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_connection(Connection::open(path).map_err(error)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory().map_err(error)?)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(error)?;
        conn.pragma_update(None, "secure_delete", "ON").map_err(error)?;
        conn.execute_batch(SCHEMA).map_err(error)?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }

    async fn with<T: Send + 'static>(&self, work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || work(&mut *conn.lock().map_err(error)?)).await.map_err(error)?
    }

    /// Put `message` at the end of its channel's queue; its id there.
    pub async fn put(&self, message: NewMessage, now: DateTime<Utc>) -> Result<String> {
        self.with(move |conn| {
            let id = uuid::Uuid::new_v4().to_string();
            conn.execute("DELETE FROM channel_outgoing WHERE queued_at < ?1", params![stamp(now - Duration::days(KEEP_DAYS))]).map_err(error)?;
            conn.execute(
                "INSERT INTO channel_outgoing (id, channel, digest, state, queued_at, at, text, run, task) VALUES (?1, ?2, ?3, 'queued', ?4, ?4, ?5, ?6, ?7)",
                params![id, message.channel, message.digest, stamp(now), message.text, message.run, message.task],
            )
            .map_err(error)?;
            Ok(id)
        })
        .await
    }

    /// The same message on the same channel, queued at or after `since` and
    /// not failed: its id, and when that was.
    pub async fn same_since(&self, channel: &str, digest: &str, since: DateTime<Utc>) -> Result<Option<(String, DateTime<Utc>)>> {
        let (channel, digest) = (channel.to_string(), digest.to_string());
        self.with(move |conn| {
            conn.query_row(
                "SELECT id, queued_at FROM channel_outgoing WHERE channel = ?1 AND digest = ?2 AND queued_at >= ?3 AND state <> 'failed' \
                 ORDER BY queued_at DESC LIMIT 1",
                params![channel, digest, stamp(since)],
                |row| Ok((row.get(0)?, time(row.get(1)?)?)),
            )
            .optional()
            .map_err(error)
        })
        .await
    }

    /// The next message of `channel` for `bridge`. Whoever claims has nothing
    /// in hand any more, so what the same bridge had before is handed out
    /// again at once, and what another one had when its time is up. With
    /// `only_new` nothing that was out before: a bridge that cannot see
    /// whether it went must not have it, and then it can be withdrawn.
    pub async fn claim(&self, channel: &str, bridge: &str, only_new: bool, now: DateTime<Utc>) -> Result<Option<ClaimedMessage>> {
        let (channel, bridge) = (channel.to_string(), bridge.to_string());
        self.with(move |conn| {
            give_up(conn, now)?;
            let next: Option<(ClaimedMessage, Option<String>)> = conn
                .query_row(
                    "SELECT id, text, claimed_at FROM channel_outgoing WHERE channel = ?1 AND state = 'queued' \
                     AND (leased_until IS NULL OR leased_until <= ?2 OR bridge = ?3) AND (claimed_at IS NULL OR NOT ?4) \
                     ORDER BY queued_at, rowid LIMIT 1",
                    params![channel, stamp(now), bridge, only_new],
                    |row| Ok((ClaimedMessage { id: row.get(0)?, text: row.get(1)?, claimed_at: None }, row.get(2)?)),
                )
                .optional()
                .map_err(error)?;
            let Some((mut message, before)) = next else { return Ok(None) };
            message.claimed_at = before.map(time).transpose().map_err(error)?;
            conn.execute(
                "UPDATE channel_outgoing SET bridge = ?2, leased_until = ?3, claimed_at = COALESCE(claimed_at, ?4) WHERE id = ?1",
                params![message.id, bridge, stamp(now + Duration::seconds(LEASE_SECONDS)), stamp(now)],
            )
            .map_err(error)?;
            Ok(Some(message))
        })
        .await
    }

    /// What went on `channel` in the last days and has not been read, as far
    /// as is known.
    pub async fn watched(&self, channel: &str, now: DateTime<Utc>) -> Result<Vec<WatchedMessage>> {
        let channel = channel.to_string();
        self.with(move |conn| {
            let mut query = conn
                .prepare(
                    "SELECT id, channel_id, state FROM channel_outgoing WHERE channel = ?1 AND queued_at >= ?2 \
                     AND state IN ('sent', 'delivered') AND channel_id IS NOT NULL ORDER BY queued_at, rowid",
                )
                .map_err(error)?;
            let rows = query
                .query_map(params![channel, stamp(now - Duration::days(WATCH_DAYS))], |row| {
                    Ok(WatchedMessage { id: row.get(0)?, channel_id: row.get(1)?, state: state(&row.get::<_, String>(2)?) })
                })
                .map_err(error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(error)
        })
        .await
    }

    /// What became of `id`. A message only gets further: a report that comes
    /// late or twice changes nothing. One that was given up or taken back and
    /// then went after all did go.
    pub async fn report(&self, channel: &str, id: &str, to: DeliveryState, channel_id: Option<String>, why: Option<String>, now: DateTime<Utc>) -> Result<()> {
        if to == DeliveryState::Queued {
            return Err(FactoryError::BadRequest("a report says sent, delivered, read or failed".into()));
        }
        let (channel, id) = (channel.to_string(), id.to_string());
        self.with(move |conn| {
            let was: Option<String> = conn
                .query_row("SELECT state FROM channel_outgoing WHERE id = ?1 AND channel = ?2", params![id, channel], |row| row.get(0))
                .optional()
                .map_err(error)?;
            let Some(was) = was.map(|s| state(&s)) else {
                return Err(FactoryError::BadRequest(format!("the channel {channel} has no message {id} in its queue")));
            };
            let further = match (was, to) {
                (DeliveryState::Failed, DeliveryState::Failed) => false,
                (DeliveryState::Failed, _) => true,
                (was, DeliveryState::Failed) => was < DeliveryState::Delivered,
                (was, to) => to > was,
            };
            conn.execute(
                "UPDATE channel_outgoing SET state = ?2, at = CASE WHEN ?3 THEN ?4 ELSE at END, error = ?5, channel_id = COALESCE(channel_id, ?6), \
                 text = NULL, leased_until = NULL WHERE id = ?1 AND (?3 OR channel_id IS NULL AND ?6 IS NOT NULL)",
                params![id, if further { to } else { was }.as_str(), further, stamp(now), why.filter(|_| to == DeliveryState::Failed), channel_id],
            )
            .map_err(error)?;
            Ok(())
        })
        .await
    }

    /// Take `id` back: whether it will not go any more. Not while a bridge
    /// has it in its hands.
    pub async fn withdraw(&self, channel: &str, id: &str, now: DateTime<Utc>) -> Result<bool> {
        let (channel, id) = (channel.to_string(), id.to_string());
        self.with(move |conn| {
            conn.execute(
                "UPDATE channel_outgoing SET state = 'failed', error = ?4, at = ?3, text = NULL, leased_until = NULL \
                 WHERE id = ?1 AND channel = ?2 AND state = 'queued' AND (leased_until IS NULL OR leased_until <= ?3)",
                params![id, channel, stamp(now), WITHDRAWN],
            )
            .map_err(error)?;
            let now_is: Option<String> = conn
                .query_row("SELECT state FROM channel_outgoing WHERE id = ?1 AND channel = ?2", params![id, channel], |row| row.get(0))
                .optional()
                .map_err(error)?;
            // One that is not there any more does not go either.
            Ok(now_is.is_none_or(|s| state(&s) == DeliveryState::Failed))
        })
        .await
    }

    /// Every message of the last weeks, oldest first, and how far it got.
    pub async fn deliveries(&self, now: DateTime<Utc>) -> Result<Vec<ChannelDelivery>> {
        self.with(move |conn| {
            // Here as well as when a bridge claims: without one nobody does.
            give_up(conn, now)?;
            let mut query = conn
                .prepare(
                    "SELECT id, channel, state, queued_at, at, channel_id, error, claimed_at IS NOT NULL AND state = 'failed' AND error IN (?2, ?3) \
                     FROM channel_outgoing WHERE queued_at >= ?1 ORDER BY queued_at, rowid",
                )
                .map_err(error)?;
            let rows = query
                .query_map(params![stamp(now - Duration::days(KEEP_DAYS)), WITHDRAWN, GIVEN_UP], |row| {
                    Ok(ChannelDelivery {
                        id: row.get(0)?,
                        channel: row.get(1)?,
                        state: state(&row.get::<_, String>(2)?),
                        queued_at: time(row.get(3)?)?,
                        at: time(row.get(4)?)?,
                        channel_id: row.get(5)?,
                        error: row.get(6)?,
                        may_have_gone: row.get(7)?,
                    })
                })
                .map_err(error)?;
            rows.collect::<rusqlite::Result<_>>().map_err(error)
        })
        .await
    }
}

/// What waited too long fails. Looks first, so an ordinary call takes no
/// write lock.
fn give_up(conn: &Connection, now: DateTime<Utc>) -> Result<()> {
    const STALE: &str = "state = 'queued' AND queued_at < ?1 AND (leased_until IS NULL OR leased_until <= ?2)";
    let before = stamp(now - Duration::hours(WAIT_HOURS));
    let stale: bool = conn
        .query_row(&format!("SELECT EXISTS (SELECT 1 FROM channel_outgoing WHERE {STALE})"), params![before, stamp(now)], |row| row.get(0))
        .map_err(error)?;
    if stale {
        conn.execute(
            &format!("UPDATE channel_outgoing SET state = 'failed', error = ?3, at = ?2, text = NULL, leased_until = NULL WHERE {STALE}"),
            params![before, stamp(now), GIVEN_UP],
        )
        .map_err(error)?;
    }
    Ok(())
}

// ================================================================== bridges

#[derive(Default)]
struct Roll {
    /// When somebody last asked how the bridges are.
    looked_at: Option<DateTime<Utc>>,
    /// Since when each channel's bridge could have been heard of.
    listening: BTreeMap<String, DateTime<Utc>>,
    bridges: BTreeMap<String, Bridge>,
}

struct Bridge {
    id: String,
    since: DateTime<Utc>,
    heard: DateTime<Utc>,
    problem: Option<BridgeProblem>,
}

/// Which bridge each channel has, as far as this daemon knows.
#[derive(Clone, Default)]
pub struct Bridges(Arc<Mutex<Roll>>);

impl Bridges {
    /// `bridge` calls for `channel`: it is the channel's one bridge now, or
    /// the error says since when another is.
    pub fn call(&self, channel: &str, bridge: &str, problem: Option<BridgeProblem>, now: DateTime<Utc>) -> Result<()> {
        if bridge.trim().is_empty() {
            return Err(FactoryError::BadRequest("a bridge names itself".into()));
        }
        let mut roll = self.0.lock().map_err(error)?;
        match roll.bridges.get_mut(channel) {
            Some(held) if held.id == bridge => {
                held.heard = now;
                held.problem = problem;
            }
            Some(held) if now - held.heard < Duration::seconds(BRIDGE_GONE_SECONDS) => {
                return Err(FactoryError::Denied(format!(
                    "the channel {channel} already has its one bridge, since {}; a second one would send the same messages. \
                     Stop that one, and {BRIDGE_GONE_SECONDS} seconds after its last call this one may take over",
                    held.since.to_rfc3339_opts(SecondsFormat::Secs, true)
                )));
            }
            _ => {
                roll.bridges.insert(channel.to_string(), Bridge { id: bridge.to_string(), since: now, heard: now, problem });
            }
        }
        Ok(())
    }

    /// How the bridge of each of `channels` is, with how many messages
    /// `waiting` has for it.
    fn view(&self, channels: &[String], waiting: &BTreeMap<String, u32>, now: DateTime<Utc>) -> Result<Vec<ChannelBridge>> {
        let mut roll = self.0.lock().map_err(error)?;
        if roll.looked_at.replace(now).is_none_or(|at| now - at > Duration::seconds(LOOKS_APART_SECONDS)) {
            roll.listening.clear();
        }
        roll.listening.retain(|name, _| channels.contains(name));
        Ok(channels
            .iter()
            .map(|channel| {
                let listening = *roll.listening.entry(channel.clone()).or_insert(now);
                let bridge = roll.bridges.get(channel);
                ChannelBridge {
                    channel: channel.clone(),
                    quiet_since: bridge.map_or(listening, |b| b.heard.max(listening)),
                    waiting: waiting.get(channel).copied().unwrap_or_default(),
                    problem: bridge.and_then(|b| b.problem),
                }
            })
            .collect())
    }
}

/// The one producer of [`ChannelDeliveriesFact`]. Asked with the time.
pub struct Provider {
    pub queue: ChannelQueue,
    pub bridges: Bridges,
    /// The declared channels that have a bridge.
    pub channels: Vec<String>,
}

impl factory_kernel::FactProvider for Provider {
    type Level = factory_kernel::L2;
}

#[async_trait::async_trait]
impl factory_kernel::Provide<ChannelDeliveriesFact> for Provider {
    type Query = DateTime<Utc>;
    type Value = ChannelDeliveriesFact;
    type Error = FactoryError;
    async fn get(&self, now: &DateTime<Utc>) -> Result<ChannelDeliveriesFact> {
        let deliveries = self.queue.deliveries(*now).await?;
        let mut waiting = BTreeMap::new();
        for delivery in deliveries.iter().filter(|d| d.state == DeliveryState::Queued) {
            *waiting.entry(delivery.channel.clone()).or_insert(0) += 1;
        }
        Ok(ChannelDeliveriesFact { bridges: self.bridges.view(&self.channels, &waiting, *now)?, deliveries })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_kernel::Provide;

    fn at(minutes: i64) -> DateTime<Utc> {
        "2026-11-02T09:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(minutes)
    }

    fn new(text: &str) -> NewMessage {
        NewMessage { channel: "phone".into(), digest: crate::channels::message_digest("phone", text, &[]), text: text.into(), run: None, task: None }
    }

    async fn one(queue: &ChannelQueue, now: DateTime<Utc>) -> ChannelDelivery {
        let mut all = queue.deliveries(now).await.unwrap();
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    /// Every byte the database file holds, free pages included.
    fn holds(path: &Path, words: &str) -> bool {
        let bytes = std::fs::read(path).unwrap();
        bytes.windows(words.len()).any(|w| w == words.as_bytes())
    }

    #[tokio::test]
    async fn a_message_goes_once_and_its_words_are_gone_from_the_file_then() {
        let path = std::env::temp_dir().join(format!("factory-queue-{}.sqlite", uuid::Uuid::new_v4()));
        let queue = ChannelQueue::open(&path).unwrap();
        let id = queue.put(new("PRIVATE WORDS"), at(0)).await.unwrap();
        queue.put(new("the second"), at(1)).await.unwrap();
        assert!(holds(&path, "PRIVATE WORDS"), "this looks at nothing");

        let first = queue.claim("phone", "b1", false, at(2)).await.unwrap().unwrap();
        assert_eq!((first.id.as_str(), first.text.as_str(), first.claimed_at), (id.as_str(), "PRIVATE WORDS", None), "the oldest first");
        assert!(!format!("{first:?}").contains("PRIVATE"));
        assert_eq!(queue.claim("other", "b1", false, at(2)).await.unwrap(), None);
        queue.report("phone", &id, DeliveryState::Sent, Some("guid-1".into()), None, at(3)).await.unwrap();
        assert!(!holds(&path, "PRIVATE WORDS"));

        // A daemon that starts again goes on where this one stopped.
        let queue = ChannelQueue::open(&path).unwrap();
        assert_eq!(queue.claim("phone", "b1", false, at(4)).await.unwrap().unwrap().text, "the second");
        let watched = queue.watched("phone", at(4)).await.unwrap();
        assert_eq!(watched, [WatchedMessage { id: id.clone(), channel_id: "guid-1".into(), state: DeliveryState::Sent }]);
        queue.report("phone", &id, DeliveryState::Read, None, None, at(5)).await.unwrap();
        assert!(queue.watched("phone", at(6)).await.unwrap().is_empty(), "nothing more comes after read");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn a_bridge_that_went_away_leaves_its_message_to_the_next_with_a_warning() {
        let queue = ChannelQueue::in_memory().unwrap();
        queue.put(new("hello"), at(0)).await.unwrap();
        queue.claim("phone", "b1", false, at(1)).await.unwrap().unwrap();
        assert_eq!(queue.claim("phone", "b2", false, at(2)).await.unwrap(), None, "the first still has it");
        let again = queue.claim("phone", "b2", false, at(1) + Duration::seconds(LEASE_SECONDS)).await.unwrap().unwrap();
        assert_eq!(again.claimed_at, Some(at(1)), "it may have gone since");
        // The same bridge, started again, has nothing in hand: no waiting.
        let restarted = queue.claim("phone", "b2", false, at(4)).await.unwrap().unwrap();
        assert_eq!(restarted.claimed_at, Some(at(1)));
        // It cannot look whether it went: then it does not get it, but it
        // gets what is new, and the other can be taken back in time.
        let new = queue.put(new("world"), at(4)).await.unwrap();
        assert_eq!(queue.claim("phone", "b2", true, at(5)).await.unwrap().unwrap().id, new);
        assert!(queue.withdraw("phone", &restarted.id, at(7)).await.unwrap());
    }

    #[tokio::test]
    async fn a_message_gets_only_further() {
        let queue = ChannelQueue::in_memory().unwrap();
        let id = queue.put(new("hello"), at(0)).await.unwrap();
        for (to, channel_id, is) in [
            (DeliveryState::Sent, None, DeliveryState::Sent),
            (DeliveryState::Delivered, None, DeliveryState::Delivered),
            // Found late, and it changes nothing but that it is known.
            (DeliveryState::Sent, Some("guid-1"), DeliveryState::Delivered),
            (DeliveryState::Failed, None, DeliveryState::Delivered),
            (DeliveryState::Read, Some("guid-2"), DeliveryState::Read),
        ] {
            queue.report("phone", &id, to, channel_id.map(String::from), None, at(1)).await.unwrap();
            assert_eq!(one(&queue, at(1)).await.state, is, "after {to:?}");
        }
        assert_eq!(one(&queue, at(1)).await.channel_id.as_deref(), Some("guid-1"), "the first id stays");

        assert!(queue.report("phone", &id, DeliveryState::Queued, None, None, at(1)).await.is_err());
        assert!(queue.report("phone", "nothing", DeliveryState::Sent, None, None, at(1)).await.is_err());
        assert!(queue.report("other", &id, DeliveryState::Sent, None, None, at(1)).await.is_err(), "another channel's");
    }

    #[tokio::test]
    async fn what_is_taken_back_is_never_handed_out_and_what_is_in_hand_is_not_taken_back() {
        let queue = ChannelQueue::in_memory().unwrap();
        let id = queue.put(new("hello"), at(0)).await.unwrap();
        queue.claim("phone", "b1", false, at(1)).await.unwrap().unwrap();
        assert!(!queue.withdraw("phone", &id, at(1)).await.unwrap(), "it may be going this moment");
        assert!(queue.withdraw("phone", &id, at(5)).await.unwrap());
        assert!(queue.withdraw("phone", &id, at(5)).await.unwrap(), "twice is no harm");
        assert_eq!(queue.claim("phone", "b1", false, at(5)).await.unwrap(), None);
        let back = one(&queue, at(5)).await;
        assert_eq!((back.error.as_deref(), back.may_have_gone), (Some(WITHDRAWN), true), "the bridge had it for a while");

        // The bridge was slow rather than gone: it did go, and that is said.
        queue.report("phone", &id, DeliveryState::Sent, Some("guid".into()), None, at(6)).await.unwrap();
        let went = one(&queue, at(6)).await;
        assert_eq!((went.state, went.error, went.may_have_gone), (DeliveryState::Sent, None, false));
        assert!(!queue.withdraw("phone", &id, at(7)).await.unwrap(), "it went already");
    }

    #[tokio::test]
    async fn a_message_nobody_takes_for_a_day_is_given_up_without_a_bridge_asking() {
        let queue = ChannelQueue::in_memory().unwrap();
        queue.put(new("hello"), at(0)).await.unwrap();
        assert_eq!(one(&queue, at(24 * 60)).await.state, DeliveryState::Queued);
        let late = one(&queue, at(24 * 60 + 1)).await;
        assert_eq!((late.state, late.error.as_deref(), late.may_have_gone), (DeliveryState::Failed, Some(GIVEN_UP), false));
        assert_eq!(queue.claim("phone", "b1", false, at(24 * 60 + 2)).await.unwrap(), None);
        queue.put(new("much later"), at(31 * 24 * 60)).await.unwrap();
        assert_eq!(queue.deliveries(at(31 * 24 * 60)).await.unwrap().len(), 1, "and dropped in the end");
    }

    #[tokio::test]
    async fn the_same_message_is_found_until_it_failed() {
        let queue = ChannelQueue::in_memory().unwrap();
        let id = queue.put(new("hello"), at(0)).await.unwrap();
        let digest = new("hello").digest;
        assert_eq!(queue.same_since("phone", &digest, at(0)).await.unwrap(), Some((id.clone(), at(0))));
        assert_eq!(queue.same_since("phone", &digest, at(1)).await.unwrap(), None);
        assert_eq!(queue.same_since("other", &digest, at(0)).await.unwrap(), None);
        queue.claim("phone", "b1", false, at(1)).await.unwrap().unwrap();
        queue.report("phone", &id, DeliveryState::Failed, None, Some("exit status 1".into()), at(1)).await.unwrap();
        assert!(!one(&queue, at(1)).await.may_have_gone, "the bridge says that it did not");
        assert_eq!(queue.same_since("phone", &digest, at(0)).await.unwrap(), None, "a failed one may be tried again");
    }

    #[test]
    fn a_channel_has_one_bridge_until_it_has_been_silent_for_long_enough() {
        let bridges = Bridges::default();
        bridges.call("phone", "b1", None, at(0)).unwrap();
        bridges.call("other", "b2", None, at(0)).unwrap();
        let refused = bridges.call("phone", "b2", None, at(1)).unwrap_err();
        assert!(matches!(refused, FactoryError::Denied(_)) && refused.to_string().contains("already has its one bridge"), "{refused}");
        bridges.call("phone", "b1", None, at(1)).unwrap();
        bridges.call("phone", "b2", None, at(3)).unwrap();
        assert!(bridges.call("phone", "b1", None, at(4)).is_err(), "the one before it is the second one now");
        assert!(bridges.call("phone", " ", None, at(9)).is_err());
    }

    #[tokio::test]
    async fn a_silence_is_counted_from_when_somebody_listened() {
        let provider = Provider { queue: ChannelQueue::in_memory().unwrap(), bridges: Bridges::default(), channels: vec!["phone".into()] };
        let quiet = |minute| {
            let provider = &provider;
            async move { provider.get(&at(minute)).await.unwrap().bridges.remove(0) }
        };
        assert_eq!(quiet(0).await.quiet_since, at(0), "a daemon that just started has heard nobody yet");
        provider.queue.put(new("hello"), at(0)).await.unwrap();
        assert_eq!((quiet(2).await.quiet_since, quiet(4).await.waiting), (at(0), 1));
        provider.bridges.call("phone", "b1", Some(BridgeProblem::CannotRead), at(5)).unwrap();
        let heard = quiet(6).await;
        assert_eq!((heard.quiet_since, heard.problem), (at(5), Some(BridgeProblem::CannotRead)));
        // The Mac slept for an hour: both of them did.
        assert_eq!(quiet(66).await.quiet_since, at(66));
        provider.bridges.call("phone", "b1", None, at(67)).unwrap();
        assert_eq!(quiet(68).await.problem, None);
    }
}
