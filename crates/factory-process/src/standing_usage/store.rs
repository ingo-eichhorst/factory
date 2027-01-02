//! The standing agents' ledger (#467), on the instance's own database: the
//! rows, a mark per conversation, and when booking began.
use super::{hour_of, Ledger, Mark, StandingUsage};
use chrono::{DateTime, SecondsFormat, Utc};
use factory_kernel::error::{FactoryError, Result};
use factory_kernel::StandingAgentUsage;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use std::path::Path;
use std::sync::{Arc, Mutex};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS standing_usage (
    agent TEXT NOT NULL,
    provider TEXT NOT NULL,
    hour TEXT NOT NULL,
    at TEXT NOT NULL,
    data TEXT NOT NULL,
    PRIMARY KEY (agent, provider, hour)
);
CREATE INDEX IF NOT EXISTS standing_usage_at ON standing_usage(at);
CREATE INDEX IF NOT EXISTS standing_usage_agent ON standing_usage(agent, at);
CREATE TABLE IF NOT EXISTS standing_usage_marks (
    conversation TEXT PRIMARY KEY,
    agent TEXT NOT NULL,
    in_session INTEGER NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS standing_usage_marks_agent ON standing_usage_marks(agent, in_session);
CREATE TABLE IF NOT EXISTS standing_usage_origin (at TEXT NOT NULL);
"#;

fn error(error: impl std::fmt::Display) -> FactoryError {
    FactoryError::adapter("standing usage sqlite", error.to_string())
}

/// Fixed width, so the column sorts as the times do.
fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn read<T: DeserializeOwned>(data: String) -> Result<T> {
    serde_json::from_str(&data).map_err(error)
}

fn text(row: &Row<'_>) -> rusqlite::Result<String> {
    row.get(0)
}

#[derive(Clone)]
pub struct StandingUsageStore {
    conn: Arc<Mutex<Connection>>,
}

impl StandingUsageStore {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_connection(Connection::open(path).map_err(error)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory().map_err(error)?)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5)).map_err(error)?;
        conn.execute_batch(SCHEMA).map_err(error)?;
        // Booking begins the first time the ledger is opened, and only then.
        conn.execute(
            "INSERT INTO standing_usage_origin (at) SELECT ?1 WHERE NOT EXISTS (SELECT 1 FROM standing_usage_origin)",
            params![stamp(Utc::now())],
        )
        .map_err(error)?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }

    async fn with<T: Send + 'static>(&self, work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static) -> Result<T> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || work(&mut *conn.lock().map_err(error)?)).await.map_err(error)?
    }

    /// What bears on `reading`.
    pub async fn ledger(&self, reading: &StandingAgentUsage, provider_account: Option<&str>) -> Result<Ledger> {
        let (agent, provider, hour) = (reading.subject.clone(), provider_account.unwrap_or_default().to_string(), stamp(hour_of(reading.at)));
        let conversations: Vec<String> =
            reading.usage.value.iter().flat_map(|usage| &usage.sessions).map(|session| session.session_id.clone()).collect();
        self.with(move |conn| {
            let one = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> Result<Option<String>> {
                conn.query_row(sql, params, text).optional().map_err(error)
            };
            let origin: String = conn.query_row("SELECT at FROM standing_usage_origin ORDER BY at LIMIT 1", [], text).map_err(error)?;
            let mut ledger = Ledger {
                origin: origin.parse().map_err(error)?,
                row: one("SELECT data FROM standing_usage WHERE agent = ?1 AND provider = ?2 AND hour = ?3", &[&agent, &provider, &hour])?
                    .map(read)
                    .transpose()?,
                newest: one("SELECT data FROM standing_usage WHERE agent = ?1 ORDER BY at DESC LIMIT 1", &[&agent])?
                    .map(read)
                    .transpose()?,
                ..Default::default()
            };
            let mut found: Vec<String> = Vec::new();
            for conversation in &conversations {
                found.extend(one("SELECT data FROM standing_usage_marks WHERE conversation = ?1", &[conversation])?);
            }
            let mut theirs = conn
                .prepare("SELECT data FROM standing_usage_marks WHERE agent = ?1 AND in_session = 1")
                .map_err(error)?;
            for data in theirs.query_map(params![agent], text).map_err(error)? {
                found.push(data.map_err(error)?);
            }
            for data in found {
                let mark: Mark = read(data)?;
                ledger.marks.insert(mark.conversation.clone(), mark);
            }
            Ok(ledger)
        })
        .await
    }

    /// Keep what `book` answered, all of it or nothing.
    pub async fn keep(&self, row: Option<StandingUsage>, marks: Vec<Mark>) -> Result<()> {
        if row.is_none() && marks.is_empty() {
            return Ok(());
        }
        self.with(move |conn| {
            let tx = conn.transaction().map_err(error)?;
            if let Some(row) = row {
                tx.execute(
                    "INSERT OR REPLACE INTO standing_usage (agent, provider, hour, at, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        row.agent,
                        row.provider_account.as_deref().unwrap_or_default(),
                        stamp(row.hour),
                        stamp(row.at),
                        serde_json::to_string(&row).map_err(error)?
                    ],
                )
                .map_err(error)?;
            }
            for mark in marks {
                tx.execute(
                    "INSERT OR REPLACE INTO standing_usage_marks (conversation, agent, in_session, data) VALUES (?1, ?2, ?3, ?4)",
                    params![mark.conversation, mark.agent, mark.in_session, serde_json::to_string(&mark).map_err(error)?],
                )
                .map_err(error)?;
            }
            tx.commit().map_err(error)
        })
        .await
    }

    /// Every row whose newest reading is in `[from, to)`, oldest first.
    pub async fn between(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<StandingUsage>> {
        self.with(move |conn| {
            let mut rows = conn.prepare("SELECT data FROM standing_usage WHERE at >= ?1 AND at < ?2 ORDER BY at, agent").map_err(error)?;
            let rows = rows.query_map(params![stamp(from), stamp(to)], text).map_err(error)?;
            rows.map(|data| read(data.map_err(error)?)).collect()
        })
        .await
    }
}
