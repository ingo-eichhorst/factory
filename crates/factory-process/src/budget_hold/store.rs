//! What a person released (#471), on the instance's own database. Append-only:
//! a release ends by its own date, and nothing rewrites or deletes one.
use chrono::{DateTime, SecondsFormat, Utc};
use factory_kernel::{BudgetRelease, FactoryError, Result};
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::{Arc, Mutex};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS budget_releases (
    id TEXT PRIMARY KEY,
    until TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS budget_releases_until ON budget_releases(until);
"#;

fn error(error: impl std::fmt::Display) -> FactoryError {
    FactoryError::adapter("budget releases sqlite", error.to_string())
}

/// Fixed width, so the column sorts as the times do.
fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

#[derive(Clone)]
pub struct BudgetReleaseStore {
    conn: Arc<Mutex<Connection>>,
}

impl BudgetReleaseStore {
    pub fn open(path: &Path) -> Result<Self> {
        Self::from_connection(Connection::open(path).map_err(error)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory().map_err(error)?)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(error)?;
        conn.execute_batch(SCHEMA).map_err(error)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn with<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || work(&*conn.lock().map_err(error)?))
            .await
            .map_err(error)?
    }

    pub async fn add(&self, release: BudgetRelease) -> Result<()> {
        self.with(move |conn| {
            let data = serde_json::to_string(&release).map_err(error)?;
            conn.execute(
                "INSERT INTO budget_releases (id, until, data) VALUES (?1, ?2, ?3)",
                params![release.id, stamp(release.until), data],
            )
            .map_err(error)?;
            Ok(())
        })
        .await
    }

    /// The ones that count at `now`, the oldest first.
    pub async fn active(&self, now: DateTime<Utc>) -> Result<Vec<BudgetRelease>> {
        self.with(move |conn| {
            let mut found = conn
                .prepare("SELECT data FROM budget_releases WHERE until > ?1")
                .map_err(error)?;
            let rows = found
                .query_map(params![stamp(now)], |row| row.get::<_, String>(0))
                .map_err(error)?;
            let mut releases = Vec::new();
            for data in rows {
                let release: BudgetRelease =
                    serde_json::from_str(&data.map_err(error)?).map_err(error)?;
                if release.at <= now {
                    releases.push(release);
                }
            }
            releases.sort_by_key(|release| release.at);
            Ok(releases)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(id: &str, at: &str, until: &str) -> BudgetRelease {
        BudgetRelease {
            id: id.into(),
            budget: Some("b".into()),
            task: None,
            until: until.parse().unwrap(),
            by: "owner".into(),
            reason: Some("made up".into()),
            at: at.parse().unwrap(),
        }
    }

    #[tokio::test]
    async fn a_release_counts_until_its_month_is_over_and_survives_a_restart() {
        let path = std::env::temp_dir().join(format!(
            "factory-budget-release-{}.sqlite",
            uuid::Uuid::new_v4()
        ));
        let store = BudgetReleaseStore::open(&path).unwrap();
        let first = release("one", "2027-01-10T00:00:00Z", "2027-02-01T00:00:00Z");
        store.add(first.clone()).await.unwrap();
        assert!(
            store.add(first.clone()).await.is_err(),
            "nothing is written over"
        );
        drop(store);
        let store = BudgetReleaseStore::open(&path).unwrap();
        let at = |raw: &str| raw.parse::<DateTime<Utc>>().unwrap();
        assert_eq!(
            store.active(at("2027-01-31T23:59:59Z")).await.unwrap(),
            [first]
        );
        assert!(store
            .active(at("2027-02-01T00:00:00Z"))
            .await
            .unwrap()
            .is_empty());
        assert!(
            store
                .active(at("2027-01-09T00:00:00Z"))
                .await
                .unwrap()
                .is_empty(),
            "not before it was said"
        );
        let _ = std::fs::remove_file(&path);
    }
}
