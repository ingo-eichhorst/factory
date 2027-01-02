//! The outbox's tables (`#463`), on the instance's own database: one row per
//! owner message, one per send, one per daily report, and since when it is
//! on.
//!
//! What a message says is in its row only while somebody may still have to
//! read it. Settling one blanks it (`OwnerMessage::settle`), and the
//! connection overwrites what a row held before instead of leaving it in the
//! file's free pages.

use super::report::Row;
use super::{Class, OwnerMessage, Send};
use chrono::{DateTime, Days, SecondsFormat, Utc};
use factory_kernel::error::{FactoryError, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS owner_messages (
    id TEXT PRIMARY KEY,
    key TEXT NOT NULL,
    class TEXT NOT NULL,
    state TEXT NOT NULL,
    created_at TEXT NOT NULL,
    due_at TEXT,
    settled_at TEXT,
    data TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS owner_messages_open ON owner_messages(key) WHERE settled_at IS NULL;
CREATE INDEX IF NOT EXISTS owner_messages_settled ON owner_messages(settled_at);
CREATE INDEX IF NOT EXISTS owner_messages_created ON owner_messages(created_at);
CREATE TABLE IF NOT EXISTS owner_message_sends (
    id TEXT PRIMARY KEY,
    channel TEXT NOT NULL,
    at TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS owner_message_sends_channel ON owner_message_sends(channel, at);
CREATE TABLE IF NOT EXISTS owner_messages_on (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    since TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS owner_message_reports (
    day TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    data TEXT NOT NULL
);
"#;

fn error(error: impl std::fmt::Display) -> FactoryError {
    FactoryError::adapter("outbox sqlite", error.to_string())
}

/// Fixed width, so the column sorts as the times do.
fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// When a message was first reported: `created_at` moves on when the
/// manager's turn ends. What the page shows (`reportedAt` in
/// `ui/js/notifications-model.js`), so that is what it is sorted by.
const REPORTED: &str = "min(created_at, coalesce(strftime('%Y-%m-%dT%H:%M:%f', json_extract(data, '$.manager.since')), created_at))";

/// Which messages a page shows. The default is all of them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shown {
    /// Only the open ones, or only the settled ones.
    pub open: Option<bool>,
    pub class: Option<Class>,
}

#[derive(Clone)]
pub struct OwnerMessageStore {
    conn: Arc<Mutex<Connection>>,
}

impl OwnerMessageStore {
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

    async fn with<T: std::marker::Send + 'static>(&self, work: impl FnOnce(&mut Connection) -> Result<T> + std::marker::Send + 'static) -> Result<T> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || work(&mut *conn.lock().map_err(error)?)).await.map_err(error)?
    }

    /// Every open message, and every one settled at or after `settled_since`,
    /// oldest first.
    pub async fn known(&self, settled_since: DateTime<Utc>) -> Result<Vec<OwnerMessage>> {
        self.with(move |conn| {
            let rows = select(conn, "WHERE settled_at IS NULL OR settled_at >= ?1 ORDER BY created_at, id", params![stamp(settled_since)])?;
            let mut known = Vec::with_capacity(rows.len());
            for (id, data) in rows {
                match serde_json::from_str(&data) {
                    Ok(message) => known.push(message),
                    // Written by another version, or damaged. Closed, because
                    // an open row nobody can read would hold its key for ever
                    // and the thing itself could never be said again.
                    Err(e) => {
                        tracing::warn!(message = %id, "an owner message cannot be read and is dropped: {}", e.classify_words());
                        conn.execute("UPDATE owner_messages SET settled_at = ?2, data = '{}' WHERE id = ?1", params![id, stamp(Utc::now())]).map_err(error)?;
                    }
                }
            }
            Ok(known)
        })
        .await
    }

    /// The newest messages first, open ones before settled ones.
    pub async fn list(&self, open_only: bool, limit: u32) -> Result<Vec<OwnerMessage>> {
        self.with(move |conn| {
            let open = if open_only { "WHERE settled_at IS NULL " } else { "" };
            let rows = select(conn, &format!("{open}ORDER BY settled_at IS NOT NULL, created_at DESC, id LIMIT ?1"), params![limit])?;
            Ok(rows.into_iter().filter_map(|(_, data)| serde_json::from_str(&data).ok()).collect())
        })
        .await
    }

    /// The last reported of these first, whether open or settled, and how
    /// many of them there are in all.
    pub async fn page(&self, shown: Shown, limit: u32) -> Result<(Vec<OwnerMessage>, u64)> {
        self.with(move |conn| {
            let open = match shown.open {
                Some(true) => "settled_at IS NULL",
                Some(false) => "settled_at IS NOT NULL",
                None => "1",
            };
            let class = shown.class.map(Class::as_str);
            let which = format!("WHERE {open} AND (?1 IS NULL OR class = ?1)");
            let total: i64 =
                conn.query_row(&format!("SELECT COUNT(*) FROM owner_messages {which}"), params![class], |row| row.get(0)).map_err(error)?;
            let rows = select(conn, &format!("{which} ORDER BY {REPORTED} DESC, id LIMIT ?2"), params![class, limit])?;
            Ok((rows.into_iter().filter_map(|(_, data)| serde_json::from_str(&data).ok()).collect(), total as u64))
        })
        .await
    }

    /// The open message of `key`.
    pub async fn open_by_key(&self, key: &str) -> Result<Option<OwnerMessage>> {
        let key = key.to_string();
        self.with(move |conn| {
            let rows = select(conn, "WHERE key = ?1 AND settled_at IS NULL", params![key])?;
            Ok(rows.into_iter().find_map(|(_, data)| serde_json::from_str(&data).ok()))
        })
        .await
    }

    /// The newest message of `key`, open or settled.
    pub async fn newest_by_key(&self, key: &str) -> Result<Option<OwnerMessage>> {
        let key = key.to_string();
        self.with(move |conn| {
            let rows = select(conn, "WHERE key = ?1 ORDER BY created_at DESC LIMIT 1", params![key])?;
            Ok(rows.into_iter().find_map(|(_, data)| serde_json::from_str(&data).ok()))
        })
        .await
    }

    /// The messages among `ids` that are there, in no order.
    pub async fn get(&self, ids: &[String]) -> Result<Vec<OwnerMessage>> {
        let ids = ids.to_vec();
        self.with(move |conn| {
            let mut found = Vec::with_capacity(ids.len());
            for id in ids {
                let rows = select(conn, "WHERE id = ?1", params![id])?;
                found.extend(rows.into_iter().filter_map(|(_, data)| serde_json::from_str(&data).ok()));
            }
            Ok(found)
        })
        .await
    }

    /// Write these, all or none. Nothing to write touches nothing.
    pub async fn write(&self, messages: Vec<OwnerMessage>) -> Result<()> {
        if messages.is_empty() {
            return Ok(());
        }
        self.with(move |conn| {
            let tx = conn.transaction().map_err(error)?;
            // Settled ones first: a key is free before the next row takes it.
            let (open, settled): (Vec<_>, Vec<_>) = messages.iter().partition(|m| m.is_open());
            for message in settled.into_iter().chain(open) {
                tx.execute(
                    "INSERT INTO owner_messages (id, key, class, state, created_at, due_at, settled_at, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
                     ON CONFLICT(id) DO UPDATE SET key = excluded.key, class = excluded.class, state = excluded.state, created_at = excluded.created_at, \
                     due_at = excluded.due_at, settled_at = excluded.settled_at, data = excluded.data",
                    params![
                        message.id,
                        message.item.key,
                        message.class.as_str(),
                        message.state.as_str(),
                        stamp(message.created_at),
                        message.due_at.map(stamp),
                        message.settled_at.map(stamp),
                        serde_json::to_string(message).map_err(error)?,
                    ],
                )
                .map_err(error)?;
            }
            tx.commit().map_err(error)
        })
        .await
    }

    /// One send, or what became of it when it was tried again.
    pub async fn record_send(&self, send: Send) -> Result<()> {
        self.with(move |conn| {
            conn.execute(
                "INSERT INTO owner_message_sends (id, channel, at, data) VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(id) DO UPDATE SET at = excluded.at, data = excluded.data",
                params![send.id, send.channel, stamp(send.at), serde_json::to_string(&send).map_err(error)?],
            )
            .map_err(error)?;
            Ok(())
        })
        .await
    }

    /// The send `id`.
    pub async fn send(&self, id: &str) -> Result<Option<Send>> {
        let id = id.to_string();
        self.with(move |conn| {
            let data: Option<String> = conn
                .query_row("SELECT data FROM owner_message_sends WHERE id = ?1", params![id], |row| row.get(0))
                .optional()
                .map_err(error)?;
            data.map(|data| serde_json::from_str(&data).map_err(error)).transpose()
        })
        .await
    }

    /// What was sent on `channel` at or after `since`, newest first: where a
    /// reply finds the messages it answers.
    pub async fn sends(&self, channel: &str, since: DateTime<Utc>) -> Result<Vec<Send>> {
        let channel = channel.to_string();
        self.with(move |conn| {
            sends(conn, "WHERE channel = ?1 AND at >= ?2 ORDER BY at DESC, id", params![channel, stamp(since)])
        })
        .await
    }

    /// What was sent on any channel at or after `since`, oldest first.
    pub async fn sends_since(&self, since: DateTime<Utc>) -> Result<Vec<Send>> {
        self.with(move |conn| sends(conn, "WHERE at >= ?1 ORDER BY at, id", params![stamp(since)])).await
    }

    /// Every send that carried the message `id`, oldest first.
    pub async fn sends_of(&self, id: &str) -> Result<Vec<Send>> {
        let id = id.to_string();
        self.with(move |conn| {
            sends(conn, "WHERE EXISTS (SELECT 1 FROM json_each(data, '$.message_ids') WHERE value = ?1) ORDER BY at, id", params![id])
        })
        .await
    }

    /// Since when the outbox is on without a break; `None` while it is off.
    pub async fn on_since(&self) -> Result<Option<DateTime<Utc>>> {
        self.with(|conn| on_since(conn)).await
    }

    /// It is on. Only the first call says since when.
    pub async fn turned_on(&self, now: DateTime<Utc>) -> Result<()> {
        self.with(move |conn| {
            if on_since(conn)?.is_none() {
                conn.execute("INSERT OR REPLACE INTO owner_messages_on (one, since) VALUES (1, ?1)", params![stamp(now)]).map_err(error)?;
            }
            Ok(())
        })
        .await
    }

    /// It is off: what comes later begins anew.
    pub async fn turned_off(&self) -> Result<()> {
        self.with(|conn| {
            if on_since(conn)?.is_some() {
                conn.execute("DELETE FROM owner_messages_on", []).map_err(error)?;
            }
            Ok(())
        })
        .await
    }

    /// The newest daily reports first.
    pub async fn reports(&self, limit: u32) -> Result<Vec<Row>> {
        self.with(move |conn| {
            let mut query = conn.prepare("SELECT data FROM owner_message_reports ORDER BY day DESC LIMIT ?1").map_err(error)?;
            let rows = query.query_map(params![limit], |row| row.get::<_, String>(0)).map_err(error)?;
            let rows: Vec<String> = rows.collect::<rusqlite::Result<_>>().map_err(error)?;
            // One that another version wrote is passed over: a report too
            // many is better than none from then on.
            Ok(rows.iter().filter_map(|data| serde_json::from_str(data).ok()).collect())
        })
        .await
    }

    /// One day's report as it stands now. The ones from before `KEEP_DAYS`
    /// go with it.
    pub async fn write_report(&self, row: Row) -> Result<()> {
        self.with(move |conn| {
            let state = serde_json::to_value(row.state).map_err(error)?;
            conn.execute(
                "INSERT INTO owner_message_reports (day, state, data) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(day) DO UPDATE SET state = excluded.state, data = excluded.data",
                params![row.day.to_string(), state.as_str(), serde_json::to_string(&row).map_err(error)?],
            )
            .map_err(error)?;
            let before = row.day.checked_sub_days(Days::new(super::sync::KEEP_DAYS as u64)).unwrap_or(row.day);
            conn.execute("DELETE FROM owner_message_reports WHERE day < ?1", params![before.to_string()]).map_err(error)?;
            Ok(())
        })
        .await
    }

    /// The report was switched off.
    pub async fn forget_reports(&self) -> Result<()> {
        self.with(move |conn| conn.execute("DELETE FROM owner_message_reports", []).map(|_| ()).map_err(error)).await
    }

    /// Drop what was settled, and sent, before `before`; how many messages
    /// that were. Looks first, so an ordinary pass takes no write lock.
    pub async fn prune(&self, before: DateTime<Utc>) -> Result<usize> {
        self.with(move |conn| {
            let before = stamp(before);
            let stale: bool = conn
                .query_row("SELECT EXISTS (SELECT 1 FROM owner_messages WHERE settled_at < ?1)", params![before], |row| row.get(0))
                .map_err(error)?;
            if !stale {
                return Ok(0);
            }
            conn.execute("DELETE FROM owner_message_sends WHERE at < ?1", params![before]).map_err(error)?;
            conn.execute("DELETE FROM owner_messages WHERE settled_at < ?1", params![before]).map_err(error)
        })
        .await
    }
}

fn select(conn: &Connection, rest: &str, values: impl rusqlite::Params) -> Result<Vec<(String, String)>> {
    let mut query = conn.prepare(&format!("SELECT id, data FROM owner_messages {rest}")).map_err(error)?;
    let rows = query.query_map(values, |row| Ok((row.get(0)?, row.get(1)?))).map_err(error)?;
    rows.collect::<rusqlite::Result<_>>().map_err(error)
}

fn sends(conn: &Connection, rest: &str, values: impl rusqlite::Params) -> Result<Vec<Send>> {
    let mut query = conn.prepare(&format!("SELECT data FROM owner_message_sends {rest}")).map_err(error)?;
    let rows = query.query_map(values, |row| row.get::<_, String>(0)).map_err(error)?;
    rows.map(|data| serde_json::from_str(&data.map_err(error)?).map_err(error)).collect()
}

fn on_since(conn: &Connection) -> Result<Option<DateTime<Utc>>> {
    let since: Option<String> = conn.query_row("SELECT since FROM owner_messages_on", [], |row| row.get(0)).optional().map_err(error)?;
    Ok(since.and_then(|at| at.parse().ok()))
}

/// Where a row stopped being readable, without quoting it: serde's own words
/// name the value they tripped over.
trait ClassifyWords {
    fn classify_words(&self) -> String;
}

impl ClassifyWords for serde_json::Error {
    fn classify_words(&self) -> String {
        format!("{:?} error at column {}", self.classify(), self.column())
    }
}

#[cfg(test)]
mod tests {
    use super::super::manager::{Outcome, Undecided};
    use super::super::testing::{at, item};
    use super::super::{Class, SendState, State};
    use super::*;

    fn message(key: &str, created: &str) -> OwnerMessage {
        OwnerMessage::new(item(key, Class::Update), Class::Update, at(created))
    }

    #[tokio::test]
    async fn a_message_reads_back_as_it_was_written_and_a_settled_one_is_known_for_a_while() {
        let store = OwnerMessageStore::in_memory().unwrap();
        let (mut a, b) = (message("a", "2026-11-02T09:00:00Z"), message("b", "2026-11-02T08:00:00Z"));
        store.write(vec![a.clone(), b.clone()]).await.unwrap();
        assert_eq!(store.known(at("2026-11-02T09:00:00Z")).await.unwrap(), [b.clone(), a.clone()], "oldest first");
        a.settle(State::Settled, "source", at("2026-11-02T10:00:00Z"));
        store.write(vec![a.clone()]).await.unwrap();
        assert_eq!(store.known(at("2026-11-02T10:00:00Z")).await.unwrap().len(), 2);
        assert_eq!(store.known(at("2026-11-02T10:00:01Z")).await.unwrap(), [b.clone()]);
        assert_eq!(store.list(false, 10).await.unwrap(), [b.clone(), a.clone()], "open ones first");
        assert_eq!(store.list(true, 10).await.unwrap(), [b.clone()]);
        assert_eq!(store.open_by_key("a").await.unwrap(), None);
        assert_eq!(store.newest_by_key("a").await.unwrap(), Some(a));
        assert_eq!(store.get(&[b.id.clone(), "gone".into()]).await.unwrap(), [b]);
    }

    #[tokio::test]
    async fn a_key_has_one_open_message_and_is_free_again_once_that_is_settled() {
        let store = OwnerMessageStore::in_memory().unwrap();
        let mut first = message("a", "2026-11-02T09:00:00Z");
        store.write(vec![first.clone()]).await.unwrap();
        assert!(store.write(vec![message("a", "2026-11-02T09:01:00Z"), message("b", "2026-11-02T09:01:00Z")]).await.is_err());
        assert_eq!(store.list(true, 10).await.unwrap().len(), 1, "all or none");
        first.settle(State::Answered, "owner", at("2026-11-02T10:00:00Z"));
        // In one write, and in the order that would not work row by row.
        store.write(vec![message("a", "2026-11-02T10:00:00Z"), first]).await.unwrap();
        assert_eq!(store.list(false, 10).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_settled_messages_words_are_not_in_the_file_any_more() {
        let path = std::env::temp_dir().join(format!("factory-outbox-{}.sqlite", uuid::Uuid::new_v4()));
        let store = OwnerMessageStore::open(&path).unwrap();
        let mut asked = message("a", "2026-11-02T09:00:00Z");
        asked.item.text = "xylophone-merger-terms ".repeat(300);
        store.write(vec![asked.clone()]).await.unwrap();
        let holds = || String::from_utf8_lossy(&std::fs::read(&path).unwrap()).contains("xylophone-merger-terms");
        assert!(holds());
        asked.settle(State::Settled, "source", at("2026-11-02T10:00:00Z"));
        store.write(vec![asked]).await.unwrap();
        assert!(!holds());
        drop(store);
        std::fs::remove_file(&path).unwrap();
    }

    #[tokio::test]
    async fn a_day_has_one_report_and_the_old_ones_go() {
        use super::super::report::State::{Failed, Sending, Sent};
        let store = OwnerMessageStore::in_memory().unwrap();
        let row = |day: &str, state| Row {
            channel: Some("mail".into()),
            ..Row::new(day.parse().unwrap(), state, at("2026-11-02T06:30:00Z"), serde_json::json!({ "controls": {} }))
        };
        for (day, state) in [("2026-07-01", Sent), ("2026-11-02", Sending), ("2026-11-01", Failed), ("2026-11-02", Sent)] {
            store.write_report(row(day, state)).await.unwrap();
        }
        assert_eq!(store.reports(10).await.unwrap(), [row("2026-11-02", Sent), row("2026-11-01", Failed)]);
        assert_eq!(store.reports(1).await.unwrap().len(), 1);
        store.conn.lock().unwrap().execute("UPDATE owner_message_reports SET data = '{}' WHERE day = '2026-11-02'", []).unwrap();
        assert_eq!(store.reports(10).await.unwrap(), [row("2026-11-01", Failed)]);
        store.forget_reports().await.unwrap();
        assert!(store.reports(10).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_row_nobody_can_read_does_not_hold_its_key() {
        let store = OwnerMessageStore::in_memory().unwrap();
        store.write(vec![message("a", "2026-11-02T09:00:00Z")]).await.unwrap();
        store.conn.lock().unwrap().execute("UPDATE owner_messages SET data = '{\"from\":\"the future\"}'", []).unwrap();
        assert!(store.known(at("2026-11-02T09:00:00Z")).await.unwrap().is_empty());
        store.write(vec![message("a", "2026-11-02T09:01:00Z")]).await.unwrap();
        assert_eq!(store.list(true, 10).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_page_has_the_newest_first_and_says_how_many_there_are() {
        let store = OwnerMessageStore::in_memory().unwrap();
        let mut settled = message("settled", "2026-11-02T10:00:00Z");
        settled.settle(State::Settled, "source", at("2026-11-02T10:30:00Z"));
        let urgent = OwnerMessage::new(item("urgent", Class::Urgent), Class::Urgent, at("2026-11-02T11:00:00Z"));
        store.write(vec![message("old", "2026-11-02T09:00:00Z"), settled, urgent]).await.unwrap();
        let page = |shown: Shown, limit: u32| {
            let store = store.clone();
            async move {
                let (messages, total) = store.page(shown, limit).await.unwrap();
                (messages.into_iter().map(|m| m.item.key).collect::<Vec<_>>(), total)
            }
        };
        let all = Shown::default();
        assert_eq!(page(all, 2).await, (vec!["urgent".to_string(), "settled".into()], 3), "a settled one keeps its place");
        assert_eq!(page(Shown { open: Some(true), ..all }, 9).await, (vec!["urgent".to_string(), "old".into()], 2));
        assert_eq!(page(Shown { open: Some(false), ..all }, 9).await, (vec!["settled".to_string()], 1));
        assert_eq!(page(Shown { class: Some(Class::Urgent), open: Some(true) }, 9).await, (vec!["urgent".to_string()], 1));
        assert_eq!(page(Shown { class: Some(Class::Report), ..all }, 9).await, (vec![], 0));

        // The manager had this one from before all others until after them:
        // its first send is timed anew, and it is no newer for that.
        let mut escalated = message("escalated", "2026-11-02T08:00:00Z");
        escalated.give_to_manager(at("2026-11-02T08:00:00Z"));
        escalated.end_turn(Outcome::Undecided { at: at("2026-11-02T12:00:00Z"), because: Undecided::TimeUp }, at("2026-11-02T12:00:00Z"));
        assert_eq!(escalated.created_at, at("2026-11-02T12:00:00Z"));
        store.write(vec![escalated]).await.unwrap();
        assert_eq!(page(all, 9).await.0, ["urgent", "settled", "old", "escalated"]);
    }

    #[tokio::test]
    async fn since_when_it_is_on_is_said_once_until_it_is_off() {
        let store = OwnerMessageStore::in_memory().unwrap();
        assert_eq!(store.on_since().await.unwrap(), None);
        store.turned_on(at("2026-11-02T09:00:00Z")).await.unwrap();
        store.turned_on(at("2026-11-02T10:00:00Z")).await.unwrap();
        assert_eq!(store.on_since().await.unwrap(), Some(at("2026-11-02T09:00:00Z")));
        store.turned_off().await.unwrap();
        assert_eq!(store.on_since().await.unwrap(), None);
        store.turned_on(at("2026-11-02T11:00:00Z")).await.unwrap();
        assert_eq!(store.on_since().await.unwrap(), Some(at("2026-11-02T11:00:00Z")));
    }

    #[tokio::test]
    async fn a_send_tried_again_is_one_row_and_old_rows_go() {
        let store = OwnerMessageStore::in_memory().unwrap();
        let mut send = Send {
            id: "s1".into(),
            channel: "phone".into(),
            message_ids: vec!["a".into()],
            digests: Vec::new(),
            offers: Vec::new(),
            channel_ids: Vec::new(),
            reminder: 0,
            at: at("2026-11-02T09:00:00Z"),
            state: SendState::Failed,
            instead_of: None,
            delivery: None,
            late_at: None,
            left_at: None,
            line: None,
        };
        store.record_send(send.clone()).await.unwrap();
        (send.state, send.at, send.channel_ids) = (SendState::Sent, at("2026-11-02T09:01:00Z"), vec!["77".into()]);
        store.record_send(send.clone()).await.unwrap();
        assert_eq!(store.sends("phone", at("2026-11-02T00:00:00Z")).await.unwrap(), [send.clone()]);
        let bundle = Send { id: "s2".into(), message_ids: vec!["b".into(), "a".into()], at: at("2026-11-02T08:00:00Z"), ..send.clone() };
        store.record_send(bundle.clone()).await.unwrap();
        assert_eq!(store.sends_of("a").await.unwrap(), [bundle.clone(), send.clone()], "alone and in a bundle, in order");
        assert_eq!(store.sends_of("b").await.unwrap(), [bundle]);
        assert!(store.sends_of("s1").await.unwrap().is_empty());
        assert_eq!(store.sends_since(at("2026-11-02T09:00:00Z")).await.unwrap(), [send]);
        assert!(store.sends("mail", at("2026-11-02T00:00:00Z")).await.unwrap().is_empty());

        let mut old = message("old", "2026-11-02T09:00:00Z");
        old.settle(State::Settled, "source", at("2026-11-02T10:00:00Z"));
        store.write(vec![old, message("open", "2026-11-02T09:00:00Z")]).await.unwrap();
        assert_eq!(store.prune(at("2026-11-02T10:00:00Z")).await.unwrap(), 0);
        assert_eq!(store.prune(at("2026-11-02T10:00:01Z")).await.unwrap(), 1);
        assert_eq!(store.list(false, 10).await.unwrap().len(), 1, "an open one stays, however old");
        assert!(store.sends("phone", at("2026-11-02T00:00:00Z")).await.unwrap().is_empty());
    }
}
