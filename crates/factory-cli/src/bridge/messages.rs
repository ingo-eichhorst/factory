//! The database of Messages, read-only: what of ours is in it, how far it
//! got, and what the owner wrote.
//!
//! macOS gives it to a program only with Full Disk Access; without, opening
//! or reading it fails, and that is an error here like any other. Nothing in
//! this file writes, and nothing it returns is printed.

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::path::Path;

/// Times in it are nanoseconds since 2001-01-01 UTC.
const EPOCH_SECONDS: i64 = 978_307_200;
/// How many of the newest rows are looked through for one of ours.
const RECENT_ROWS: i64 = 2000;
/// A message is written before it is filed under its conversation. One that
/// is not filed yet is waited for, this long.
const UNFILED_SECONDS: i64 = 60;

pub struct Messages(Connection);

/// A message of ours.
#[derive(Clone, PartialEq, Eq)]
pub struct Own {
    pub guid: String,
    /// `None` when its words could not be read.
    pub text: Option<String>,
}

/// A message of the owner's, from the one conversation with them.
#[derive(Clone, PartialEq, Eq)]
pub struct Incoming {
    pub rowid: i64,
    pub guid: String,
    pub text: String,
    pub at: DateTime<Utc>,
    /// The message it is an inline reply to.
    pub in_reply_to: Option<String>,
    /// The newest message this Mac had sent there before it, by whatever
    /// program. `None` when there is none, or nobody can say yet.
    pub after: Option<String>,
}

/// How far a message of ours got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Sent,
    Delivered,
    Read,
    /// Messages' own number for what went wrong.
    Failed(i64),
}

pub fn from_apple(nanoseconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(EPOCH_SECONDS + nanoseconds / 1_000_000_000, (nanoseconds % 1_000_000_000).unsigned_abs() as u32).unwrap_or_default()
}

pub fn to_apple(at: DateTime<Utc>) -> i64 {
    (at.timestamp() - EPOCH_SECONDS) * 1_000_000_000 + i64::from(at.timestamp_subsec_nanos())
}

/// The words in an `attributedBody`: a typedstream, in which the string
/// stands after the class name `NSString`, a `+` and its length.
fn words_in(body: &[u8]) -> Option<String> {
    const NAME: &[u8] = b"NSString";
    let named = body.windows(NAME.len()).position(|w| w == NAME)? + NAME.len();
    let plus = named + body.get(named..)?.iter().position(|b| *b == b'+')?;
    let rest = body.get(plus + 1..)?;
    let (length, rest) = match *rest.first()? {
        0x81 => (u16::from_le_bytes(rest.get(1..3)?.try_into().ok()?) as usize, rest.get(3..)?),
        0x82 => (u32::from_le_bytes(rest.get(1..5)?.try_into().ok()?) as usize, rest.get(5..)?),
        short => (short as usize, rest.get(1..)?),
    };
    String::from_utf8(rest.get(..length)?.to_vec()).ok()
}

/// What somebody typed: without the character that stands for an attachment.
fn plain(text: Option<String>, body: Option<Vec<u8>>) -> Option<String> {
    let text = text.filter(|t| !t.is_empty()).or_else(|| words_in(&body?))?;
    Some(text.replace('\u{fffc}', "").replace("\r\n", "\n").trim().to_string())
}

impl Messages {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        let messages = Self(conn);
        // Without the permission some versions open it and refuse the first
        // read.
        messages.newest()?;
        Ok(messages)
    }

    /// The newest row there is; 0 when there is none.
    pub fn newest(&self) -> Result<i64> {
        Ok(self.0.query_row("SELECT COALESCE(MAX(ROWID), 0) FROM message", [], |row| row.get(0))?)
    }

    /// What was sent to `recipient` at or after `since`, oldest first.
    pub fn own_since(&self, recipient: &str, since: DateTime<Utc>) -> Result<Vec<Own>> {
        let mut query = self.0.prepare(
            "SELECT m.guid, m.text, m.attributedBody FROM message m \
             JOIN chat_message_join cm ON cm.message_id = m.ROWID JOIN chat c ON c.ROWID = cm.chat_id \
             WHERE m.ROWID > ?1 AND m.date >= ?2 AND m.is_from_me = 1 AND COALESCE(m.associated_message_type, 0) = 0 \
             AND lower(c.chat_identifier) = lower(?3) ORDER BY m.ROWID",
        )?;
        let rows = query.query_map(params![self.newest()? - RECENT_ROWS, to_apple(since), recipient], |row| {
            Ok(Own { guid: row.get(0)?, text: plain(row.get(1)?, row.get(2)?) })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How far the message `guid` got; `None` when it is not there any more.
    pub fn fate(&self, guid: &str) -> Result<Option<Fate>> {
        let row = self
            .0
            .query_row(
                "SELECT COALESCE(error, 0), COALESCE(is_delivered, 0), COALESCE(date_delivered, 0), COALESCE(date_read, 0) FROM message WHERE guid = ?1",
                params![guid],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?, row.get::<_, i64>(3)?)),
            )
            .optional()?;
        Ok(row.map(|row| match row {
            (_, _, _, read) if read > 0 => Fate::Read,
            (_, 1.., _, _) | (_, _, 1.., _) => Fate::Delivered,
            (0, ..) => Fate::Sent,
            (error, ..) => Fate::Failed(error),
        }))
    }

    /// The newest ordinary message from this Mac in `chat` before the row
    /// `rowid`. One that is not filed yet may be it, and then it is unknown.
    fn own_before(&self, chat: i64, rowid: i64) -> Result<Option<String>> {
        let newest: Option<(String, Option<i64>)> = self
            .0
            .query_row(
                "SELECT m.guid, cm.chat_id FROM message m LEFT JOIN chat_message_join cm ON cm.message_id = m.ROWID \
                 WHERE m.ROWID < ?1 AND m.is_from_me = 1 AND COALESCE(m.is_system_message, 0) = 0 AND COALESCE(m.associated_message_type, 0) = 0 \
                 AND (cm.chat_id IS NULL OR cm.chat_id = ?2 \
                 OR cm.chat_id IN (SELECT ROWID FROM chat WHERE chat_identifier = (SELECT chat_identifier FROM chat WHERE ROWID = ?2))) \
                 ORDER BY m.ROWID DESC LIMIT 1",
                params![rowid, chat],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(newest.filter(|(_, chat)| chat.is_some()).map(|(guid, _)| guid))
    }

    /// What the owner wrote after the row `after`, in the conversation with
    /// nobody else in it; and the last row that was looked at.
    pub fn incoming(&self, recipient: &str, after: i64, now: DateTime<Utc>) -> Result<(Vec<Incoming>, i64)> {
        let newest = self.newest()?;
        let mut query = self.0.prepare(
            "SELECT m.ROWID, m.guid, m.text, m.attributedBody, m.date, m.thread_originator_guid, cm.chat_id, \
             (SELECT COUNT(*) FROM chat_handle_join ch WHERE ch.chat_id = cm.chat_id) \
             FROM message m JOIN handle h ON h.ROWID = m.handle_id LEFT JOIN chat_message_join cm ON cm.message_id = m.ROWID \
             WHERE m.ROWID > ?1 AND m.ROWID <= ?2 AND m.is_from_me = 0 AND COALESCE(m.is_system_message, 0) = 0 \
             AND COALESCE(m.associated_message_type, 0) = 0 AND lower(h.id) = lower(?3) ORDER BY m.ROWID",
        )?;
        let mut rows = query.query(params![after, newest, recipient])?;
        let mut incoming = Vec::new();
        while let Some(row) = rows.next()? {
            let (rowid, at): (i64, _) = (row.get(0)?, from_apple(row.get(4)?));
            let (chat, people): (Option<i64>, i64) = (row.get(6)?, row.get(7)?);
            if chat.is_none() && now - at < chrono::Duration::seconds(UNFILED_SECONDS) {
                return Ok((incoming, rowid - 1));
            }
            let Some(text) = plain(row.get(2)?, row.get(3)?).filter(|t| !t.is_empty() && people == 1) else { continue };
            let after = chat.map(|chat| self.own_before(chat, rowid)).transpose()?.flatten();
            incoming.push(Incoming { rowid, guid: row.get(1)?, text, at, in_reply_to: row.get(5)?, after });
        }
        Ok((incoming, newest))
    }
}

/// A database with the tables of Messages, as far as they are read here, for
/// the tests: nobody opens the real one.
#[cfg(test)]
pub mod testing {
    use super::*;

    pub struct Fake {
        pub path: std::path::PathBuf,
        conn: Connection,
    }

    /// `text` as today's macOS keeps it.
    pub fn attributed(text: &str) -> Vec<u8> {
        let mut body = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
        match text.len() {
            short @ 0..=0x7f => body.push(short as u8),
            long @ 0x80..=0xffff => {
                body.push(0x81);
                body.extend((long as u16).to_le_bytes());
            }
            longer => {
                body.push(0x82);
                body.extend((longer as u32).to_le_bytes());
            }
        }
        body.extend(text.as_bytes());
        body.extend(b"\x86\x84\x02iI\x01\x05\x92\x84\x84\x84\x0cNSDictionary\x00");
        body
    }

    impl Fake {
        /// The one conversation (chat 1) with `owner@example.com`, a group
        /// (chat 2) they are in, and somebody else (chat 3).
        pub fn new(dir: &Path) -> Self {
            let path = dir.join("chat.db");
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, text TEXT, attributedBody BLOB, date INTEGER, \
                 is_from_me INTEGER DEFAULT 0, is_system_message INTEGER DEFAULT 0, associated_message_type INTEGER DEFAULT 0, handle_id INTEGER DEFAULT 0, \
                 is_delivered INTEGER DEFAULT 0, date_delivered INTEGER DEFAULT 0, date_read INTEGER DEFAULT 0, error INTEGER DEFAULT 0, service TEXT, \
                 thread_originator_guid TEXT); \
                 CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, chat_identifier TEXT); \
                 CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER); \
                 CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT); \
                 CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER); \
                 INSERT INTO handle VALUES (1, 'Owner@Example.com'), (2, 'friend@example.com'); \
                 INSERT INTO chat VALUES (1, 'owner@example.com'), (2, 'chat100'), (3, 'friend@example.com'); \
                 INSERT INTO chat_handle_join VALUES (1, 1), (2, 1), (2, 2), (3, 2);",
            )
            .unwrap();
            Self { path, conn }
        }

        fn insert(&self, chat: i64, handle: i64, mine: bool, text: &str, at: DateTime<Utc>, to: Option<&str>) -> String {
            let guid = format!("GUID-{}", self.conn.query_row("SELECT COUNT(*) + 1 FROM message", [], |r| r.get::<_, i64>(0)).unwrap());
            self.conn
                .execute(
                    "INSERT INTO message (guid, attributedBody, date, is_from_me, handle_id, thread_originator_guid) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![guid, attributed(text), to_apple(at), mine, handle, to],
                )
                .unwrap();
            self.conn.execute("INSERT INTO chat_message_join VALUES (?1, last_insert_rowid())", params![chat]).unwrap();
            guid
        }

        /// The owner writes.
        pub fn writes(&self, text: &str, at: DateTime<Utc>, to: Option<&str>) -> String {
            self.insert(1, 1, false, text, at, to)
        }
        pub fn writes_in_the_group(&self, text: &str, at: DateTime<Utc>) -> String {
            self.insert(2, 1, false, text, at, None)
        }
        pub fn somebody_else_writes(&self, text: &str, at: DateTime<Utc>) -> String {
            self.insert(3, 2, false, text, at, None)
        }
        /// Messages has sent this to the owner.
        pub fn sent(&self, text: &str, at: DateTime<Utc>) -> String {
            self.insert(1, 0, true, text, at, None)
        }
        pub fn sent_to_the_group(&self, text: &str, at: DateTime<Utc>) -> String {
            self.insert(2, 0, true, text, at, None)
        }
        pub fn set(&self, guid: &str, what: &str) {
            assert_eq!(self.conn.execute(&format!("UPDATE message SET {what} WHERE guid = ?1"), params![guid]).unwrap(), 1);
        }
        /// A table that is read goes by another name.
        pub fn break_it(&self) {
            self.conn.execute_batch("ALTER TABLE handle RENAME TO handles").unwrap();
        }
        pub fn unfile(&self, guid: &str) {
            self.conn.execute("DELETE FROM chat_message_join WHERE message_id = (SELECT ROWID FROM message WHERE guid = ?1)", params![guid]).unwrap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{attributed, Fake};
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    fn dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("factory-messages-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_words_are_found_at_every_length_the_format_writes() {
        for text in ["1 3", "Grüße 🎉", &"x".repeat(127), &"ü".repeat(200), &"lang ".repeat(20_000)] {
            assert_eq!(words_in(&attributed(text)).as_deref(), Some(text));
        }
        let whole = attributed("1 3");
        for cut in 0..whole.len() {
            // A blob that ends anywhere is no words, and no panic.
            let _ = words_in(&whole[..cut]);
        }
        assert_eq!(words_in(b"NSString without a plus"), None);
        assert_eq!(plain(None, Some(attributed("\u{fffc} a picture \u{fffc}"))).as_deref(), Some("a picture"));
        assert_eq!(plain(Some("old".into()), Some(attributed("new"))).as_deref(), Some("old"), "where the old column is filled it is right");
        assert_eq!(from_apple(to_apple(at("2026-11-02T09:00:00.250Z"))), at("2026-11-02T09:00:00.250Z"));
    }

    #[test]
    fn only_the_owners_own_words_in_the_conversation_with_nobody_else_come_in() {
        let dir = dir();
        let fake = Fake::new(&dir);
        let now = at("2026-11-02T09:00:00Z");
        fake.writes("before", now, None);
        fake.sent("ours", now);
        fake.writes_in_the_group("1", now);
        fake.somebody_else_writes("2", now);
        let tapback = fake.writes("Liked “ours”", now, None);
        fake.set(&tapback, "associated_message_type = 2001");
        let system = fake.writes("named the conversation", now, None);
        fake.set(&system, "is_system_message = 1");
        let empty = fake.writes("\u{fffc}", now, None);
        let answer = fake.writes("1 3", now, Some("GUID-2"));
        let messages = Messages::open(&fake.path).unwrap();
        let (incoming, until) = messages.incoming("owner@example.com", 1, now).unwrap();
        assert!(incoming.iter().all(|m| m.guid != empty));
        assert_eq!((incoming.len(), until), (1, 8));
        assert_eq!((incoming[0].guid.as_str(), incoming[0].text.as_str(), incoming[0].in_reply_to.as_deref()), (answer.as_str(), "1 3", Some("GUID-2")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Whoever sent it from this Mac, and nothing that only looks like it.
    #[test]
    fn a_message_comes_with_the_one_that_went_out_before_it() {
        let dir = dir();
        let fake = Fake::new(&dir);
        let now = at("2026-11-02T09:00:00Z");
        fake.writes("first", now, None);
        fake.sent("ours", now);
        let assistants = fake.sent("the assistant's", now);
        let tapback = fake.sent("Liked “first”", now);
        fake.set(&tapback, "associated_message_type = 2001");
        fake.sent_to_the_group("somewhere else", now);
        fake.somebody_else_writes("hello", now);
        fake.writes("1", now, None);
        let late = fake.sent("only just sent", now);
        fake.unfile(&late);
        fake.writes("2", now, None);
        fake.sent("after all of it", now);
        let (incoming, _) = Messages::open(&fake.path).unwrap().incoming("owner@example.com", 0, now).unwrap();
        let after: Vec<_> = incoming.iter().map(|m| (m.text.as_str(), m.after.as_deref())).collect();
        assert_eq!(after, [("first", None), ("1", Some(assistants.as_str())), ("2", None)], "one that is not filed yet may be it");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_message_that_is_not_filed_yet_is_looked_at_again() {
        let dir = dir();
        let fake = Fake::new(&dir);
        let now = at("2026-11-02T09:00:00Z");
        fake.writes("first", now, None);
        let second = fake.writes("second", now, None);
        fake.writes("third", now, None);
        fake.unfile(&second);
        let messages = Messages::open(&fake.path).unwrap();
        let (incoming, until) = messages.incoming("owner@example.com", 0, now).unwrap();
        assert_eq!((incoming.len(), until), (1, 1), "nothing is passed over");
        let (incoming, until) = messages.incoming("owner@example.com", 1, now + chrono::Duration::minutes(2)).unwrap();
        assert_eq!((incoming.len(), until), (1, 3), "and nothing waits for ever");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn how_far_a_message_got() {
        let dir = dir();
        let fake = Fake::new(&dir);
        let now = at("2026-11-02T09:00:00Z");
        let guid = fake.sent("ours", now);
        let messages = Messages::open(&fake.path).unwrap();
        for (what, fate) in [
            ("error = 0", Fate::Sent),
            ("error = 22", Fate::Failed(22)),
            ("is_delivered = 1", Fate::Delivered),
            ("is_delivered = 0, date_delivered = 5", Fate::Delivered),
            ("date_read = 7", Fate::Read),
        ] {
            fake.set(&guid, what);
            assert_eq!(messages.fate(&guid).unwrap(), Some(fate), "{what}");
        }
        assert_eq!(messages.fate("nothing").unwrap(), None);
        assert!(messages.own_since("OWNER@example.com", now).unwrap()[0].text.as_deref() == Some("ours"));
        assert!(messages.own_since("owner@example.com", now + chrono::Duration::seconds(1)).unwrap().is_empty());
        assert!(messages.own_since("friend@example.com", now).unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_database_that_is_not_there_or_not_ours_to_read_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = dir();
        assert!(Messages::open(&dir.join("nothing.db")).is_err());
        assert!(!dir.join("nothing.db").exists(), "and it is not made");
        let fake = Fake::new(&dir);
        std::fs::set_permissions(&fake.path, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert!(Messages::open(&fake.path).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
