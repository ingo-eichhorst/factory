//! What agents do with the grants their role gives them (#469), on the
//! instance's own database: one counter per day, agent and grant, and since
//! when each agent holds each grant.
//!
//! A role is L3's, so what became of it is as well. Counting decides nothing:
//! the check is `access.rs`'s, and it has answered before anything is counted.
use chrono::{DateTime, Days, NaiveDate, NaiveTime, SecondsFormat, TimeDelta, Utc};
use factory_kernel::{FactoryError, Grant, GrantUse, Result, GRANT_USE_DAYS};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// An empty `grant_name` is what no grant opens in the first table, and the
/// agent itself in the second.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS grant_use (
    day TEXT NOT NULL,
    scope TEXT NOT NULL,
    agent TEXT NOT NULL,
    grant_name TEXT NOT NULL,
    allowed INTEGER NOT NULL DEFAULT 0,
    refused INTEGER NOT NULL DEFAULT 0,
    last_allowed TEXT,
    last_refused TEXT,
    PRIMARY KEY (day, scope, agent, grant_name)
);
CREATE TABLE IF NOT EXISTS grant_held (
    scope TEXT NOT NULL,
    agent TEXT NOT NULL,
    grant_name TEXT NOT NULL,
    since TEXT NOT NULL,
    PRIMARY KEY (scope, agent, grant_name)
);
CREATE TABLE IF NOT EXISTS grant_looked (
    one INTEGER PRIMARY KEY CHECK (one = 1),
    at TEXT NOT NULL
);
"#;

/// How long nobody may have looked before all of it starts over. Factory
/// looks once an hour. In a longer gap it was off, or ran in a version that
/// does not count, and what was used then is not known.
const GAP: TimeDelta = TimeDelta::days(1);

/// An agent, as `(scope, name)`.
pub type AgentKey = (String, String);

/// What the store knows, for every agent that is in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Known {
    /// Since when the agent's requests are counted.
    pub watched: BTreeMap<AgentKey, DateTime<Utc>>,
    pub grants: BTreeMap<AgentKey, Vec<GrantUse>>,
}

fn error(error: impl std::fmt::Display) -> FactoryError {
    FactoryError::adapter("grant use sqlite", error.to_string())
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn time(text: String) -> Result<DateTime<Utc>> {
    text.parse().map_err(error)
}

fn named(grant: Option<Grant>) -> &'static str {
    grant.map(Grant::as_str).unwrap_or_default()
}

/// The first day that counts at `now`: early enough that the last
/// `GRANT_USE_DAYS` days are all in.
fn first_day(now: DateTime<Utc>) -> NaiveDate {
    let today = now.date_naive();
    today
        .checked_sub_days(Days::new(GRANT_USE_DAYS as u64))
        .unwrap_or(today)
}

/// When the counts read at `now` begin.
pub fn counted_from(now: DateTime<Utc>) -> DateTime<Utc> {
    first_day(now).and_time(NaiveTime::MIN).and_utc()
}

#[derive(Clone)]
pub struct GrantUseStore {
    conn: Arc<Mutex<Connection>>,
}

impl GrantUseStore {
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
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || work(&mut *conn.lock().map_err(error)?))
            .await
            .map_err(error)?
    }

    /// One answer to `agent` about each of `grants`.
    pub async fn count(
        &self,
        agent: AgentKey,
        grants: Vec<Option<Grant>>,
        allowed: bool,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let column = if allowed { "allowed" } else { "refused" };
        let sql = format!(
            "INSERT INTO grant_use (day, scope, agent, grant_name, {column}, last_{column}) VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT (day, scope, agent, grant_name) DO UPDATE SET {column} = {column} + 1, last_{column} = ?5"
        );
        self.with(move |conn| {
            let tx = conn.transaction().map_err(error)?;
            for grant in grants {
                tx.execute(
                    &sql,
                    params![
                        at.date_naive().to_string(),
                        agent.0,
                        agent.1,
                        named(grant),
                        stamp(at)
                    ],
                )
                .map_err(error)?;
            }
            tx.commit().map_err(error)
        })
        .await
    }

    /// These are the agents there are and what each of them holds at `at`.
    /// One that is new, and a grant that is, is held since now; what is not
    /// held any more is forgotten, so that it starts again when it comes back,
    /// and an agent's counters go with it: the next one of that name is
    /// another. Counters nobody reads any more go as well.
    pub async fn hold(
        &self,
        held: BTreeMap<AgentKey, BTreeSet<Grant>>,
        at: DateTime<Utc>,
    ) -> Result<()> {
        self.with(move |conn| {
            let tx = conn.transaction().map_err(error)?;
            let wanted: BTreeSet<(&str, &str, &str)> = held
                .iter()
                .flat_map(|((scope, agent), grants)| {
                    std::iter::once("").chain(grants.iter().map(|g| g.as_str())).map(move |name| (scope.as_str(), agent.as_str(), name))
                })
                .collect();
            let looked: Option<String> =
                tx.query_row("SELECT at FROM grant_looked", [], |row| row.get(0)).optional().map_err(error)?;
            if looked.map(time).transpose()?.is_some_and(|looked| at - looked > GAP) {
                tx.execute_batch("DELETE FROM grant_held; DELETE FROM grant_use;").map_err(error)?;
            }
            tx.execute("INSERT OR REPLACE INTO grant_looked (one, at) VALUES (1, ?1)", params![stamp(at)]).map_err(error)?;
            let known = read_held(&tx)?;
            for (scope, agent, name) in known.keys() {
                if !wanted.contains(&(scope, agent, name)) {
                    tx.execute("DELETE FROM grant_held WHERE scope = ?1 AND agent = ?2 AND grant_name = ?3", params![scope, agent, name])
                        .map_err(error)?;
                    if name.is_empty() {
                        tx.execute("DELETE FROM grant_use WHERE scope = ?1 AND agent = ?2", params![scope, agent]).map_err(error)?;
                    }
                }
            }
            for (scope, agent, name) in wanted {
                if !known.contains_key(&(scope.into(), agent.into(), name.into())) {
                    tx.execute("INSERT INTO grant_held (scope, agent, grant_name, since) VALUES (?1, ?2, ?3, ?4)", params![scope, agent, name, stamp(at)])
                        .map_err(error)?;
                }
            }
            tx.execute("DELETE FROM grant_use WHERE day < ?1", params![first_day(at).to_string()]).map_err(error)?;
            tx.commit().map_err(error)
        })
        .await
    }

    /// Everything known at `now`, over the days that count.
    pub async fn known(&self, now: DateTime<Utc>) -> Result<Known> {
        self.with(move |conn| {
            let mut known = Known::default();
            let mut grants: BTreeMap<AgentKey, BTreeMap<Option<Grant>, GrantUse>> = BTreeMap::new();
            for ((scope, agent, name), since) in read_held(conn)? {
                if name.is_empty() {
                    known.watched.insert((scope, agent), since);
                } else if let Some(grant) = grant_of(&name) {
                    line(grants.entry((scope, agent)).or_default(), Some(grant)).held_since = Some(since);
                }
            }
            let mut query = conn
                .prepare(
                    "SELECT scope, agent, grant_name, SUM(allowed), SUM(refused), MAX(last_allowed), MAX(last_refused)
                     FROM grant_use WHERE day >= ?1 GROUP BY scope, agent, grant_name",
                )
                .map_err(error)?;
            let mut rows = query.query(params![first_day(now).to_string()]).map_err(error)?;
            while let Some(row) = rows.next().map_err(error)? {
                let name: String = row.get(2).map_err(error)?;
                let grant = grant_of(&name);
                // One this version has no word for is nobody's to explain.
                if grant.is_none() && !name.is_empty() {
                    continue;
                }
                let of = (row.get(0).map_err(error)?, row.get(1).map_err(error)?);
                let line = line(grants.entry(of).or_default(), grant);
                line.allowed = row.get::<_, i64>(3).map_err(error)?.max(0) as u64;
                line.refused = row.get::<_, i64>(4).map_err(error)?.max(0) as u64;
                line.last_allowed = row.get::<_, Option<String>>(5).map_err(error)?.map(time).transpose()?;
                line.last_refused = row.get::<_, Option<String>>(6).map_err(error)?.map(time).transpose()?;
            }
            known.grants = grants.into_iter().map(|(agent, lines)| (agent, lines.into_values().collect())).collect();
            Ok(known)
        })
        .await
    }
}

fn grant_of(name: &str) -> Option<Grant> {
    Grant::ALL.into_iter().find(|grant| grant.as_str() == name)
}

/// A grant nothing is known of yet.
pub fn unused(grant: Option<Grant>) -> GrantUse {
    GrantUse {
        grant,
        held_since: None,
        allowed: 0,
        refused: 0,
        last_allowed: None,
        last_refused: None,
    }
}

fn line(lines: &mut BTreeMap<Option<Grant>, GrantUse>, grant: Option<Grant>) -> &mut GrantUse {
    lines.entry(grant).or_insert_with(|| unused(grant))
}

fn read_held(conn: &Connection) -> Result<BTreeMap<(String, String, String), DateTime<Utc>>> {
    let mut query = conn
        .prepare("SELECT scope, agent, grant_name, since FROM grant_held")
        .map_err(error)?;
    let rows = query
        .query_map([], |row| {
            Ok((
                (row.get(0)?, row.get(1)?, row.get(2)?),
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(error)?;
    rows.map(|row| {
        let (key, since) = row.map_err(error)?;
        Ok((key, time(since)?))
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        format!("2027-03-{day:02}T{hour:02}:00:00Z")
            .parse()
            .unwrap()
    }

    fn clerk() -> AgentKey {
        ("demo".into(), "clerk".into())
    }

    fn holding(grants: &[Grant]) -> BTreeMap<AgentKey, BTreeSet<Grant>> {
        BTreeMap::from([(clerk(), grants.iter().copied().collect())])
    }

    async fn of_clerk(store: &GrantUseStore, now: DateTime<Utc>) -> Vec<GrantUse> {
        store
            .known(now)
            .await
            .unwrap()
            .grants
            .remove(&clerk())
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn answers_are_added_up_per_grant_and_not_kept_one_by_one() {
        let store = GrantUseStore::in_memory().unwrap();
        for hour in [8, 9, 10] {
            store
                .count(clerk(), vec![Some(Grant::TaskEdit)], true, at(5, hour))
                .await
                .unwrap();
        }
        store
            .count(clerk(), vec![Some(Grant::TaskEdit)], false, at(6, 7))
            .await
            .unwrap();
        store
            .count(clerk(), vec![None], false, at(6, 8))
            .await
            .unwrap();
        let lines = of_clerk(&store, at(6, 12)).await;
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(
            (lines[0].grant, lines[0].allowed, lines[0].refused),
            (None, 0, 1),
            "the owner's own, which no grant opens"
        );
        let edit = &lines[1];
        assert_eq!(
            (edit.grant, edit.allowed, edit.refused),
            (Some(Grant::TaskEdit), 3, 1)
        );
        assert_eq!(
            (edit.last_allowed, edit.last_refused),
            (Some(at(5, 10)), Some(at(6, 7)))
        );
        assert_eq!(
            edit.held_since, None,
            "being let through is not the same as holding it still"
        );
        let rows: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM grant_use", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 3, "one per day and grant, however often");
    }

    #[tokio::test]
    async fn a_grant_is_held_since_it_was_first_seen_and_starts_again_after_it_was_gone() {
        let store = GrantUseStore::in_memory().unwrap();
        store
            .hold(holding(&[Grant::TaskEdit]), at(1, 1))
            .await
            .unwrap();
        store
            .hold(holding(&[Grant::TaskEdit, Grant::TaskRun]), at(1, 4))
            .await
            .unwrap();
        let since = |lines: &[GrantUse], grant| {
            lines
                .iter()
                .find(|l| l.grant == Some(grant))
                .and_then(|l| l.held_since)
        };
        let lines = of_clerk(&store, at(1, 5)).await;
        assert_eq!(since(&lines, Grant::TaskEdit), Some(at(1, 1)));
        assert_eq!(since(&lines, Grant::TaskRun), Some(at(1, 4)));

        store
            .hold(holding(&[Grant::TaskEdit]), at(1, 6))
            .await
            .unwrap();
        store
            .hold(holding(&[Grant::TaskEdit, Grant::TaskRun]), at(1, 9))
            .await
            .unwrap();
        let known = store.known(at(1, 10)).await.unwrap();
        assert_eq!(
            since(&known.grants[&clerk()], Grant::TaskRun),
            Some(at(1, 9))
        );
        assert_eq!(
            known.watched[&clerk()],
            at(1, 1),
            "the agent itself was there all along"
        );

        store.hold(BTreeMap::new(), at(1, 10)).await.unwrap();
        assert_eq!(
            store.known(at(1, 11)).await.unwrap(),
            Known::default(),
            "an agent nobody declares any more"
        );
    }

    /// `hold` again and again, as the daemon does, from `from` to `to`.
    async fn looked_all_along(
        store: &GrantUseStore,
        grants: &[Grant],
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) {
        let mut at = from;
        while at <= to {
            store.hold(holding(grants), at).await.unwrap();
            at += TimeDelta::hours(12);
        }
    }

    #[tokio::test]
    async fn a_day_without_a_look_starts_everything_over() {
        let store = GrantUseStore::in_memory().unwrap();
        looked_all_along(&store, &[Grant::TaskRun], at(1, 0), at(5, 0)).await;
        store
            .count(clerk(), vec![Some(Grant::TaskRun)], true, at(5, 1))
            .await
            .unwrap();
        store
            .hold(holding(&[Grant::TaskRun]), at(6, 0))
            .await
            .unwrap();
        assert_eq!(
            store.known(at(6, 1)).await.unwrap().watched[&clerk()],
            at(1, 0),
            "a day is still no gap"
        );
        store
            .hold(holding(&[Grant::TaskRun]), at(9, 0))
            .await
            .unwrap();
        let known = store.known(at(9, 1)).await.unwrap();
        assert_eq!(known.watched[&clerk()], at(9, 0));
        assert_eq!(
            known.grants[&clerk()],
            [GrantUse {
                held_since: Some(at(9, 0)),
                ..unused(Some(Grant::TaskRun))
            }]
        );
    }

    #[tokio::test]
    async fn the_next_agent_of_a_name_does_not_get_the_last_ones_counters() {
        let store = GrantUseStore::in_memory().unwrap();
        store
            .hold(holding(&[Grant::TaskRun]), at(1, 0))
            .await
            .unwrap();
        store
            .count(clerk(), vec![Some(Grant::TaskDelete)], false, at(1, 1))
            .await
            .unwrap();
        store.hold(BTreeMap::new(), at(1, 2)).await.unwrap();
        store
            .hold(holding(&[Grant::TaskRun]), at(1, 3))
            .await
            .unwrap();
        assert!(of_clerk(&store, at(1, 4))
            .await
            .iter()
            .all(|line| line.refused == 0));
    }

    #[tokio::test]
    async fn thirty_days_count_and_older_counters_are_dropped() {
        let store = GrantUseStore::in_memory().unwrap();
        let now = at(31, 12);
        let used = now - TimeDelta::days(GRANT_USE_DAYS);
        store
            .count(clerk(), vec![Some(Grant::TaskRun)], true, used)
            .await
            .unwrap();
        store
            .count(
                clerk(),
                vec![Some(Grant::TaskRun)],
                true,
                used - TimeDelta::days(1),
            )
            .await
            .unwrap();
        assert_eq!(
            of_clerk(&store, now).await[0].allowed,
            1,
            "a use thirty days ago counts, one before it does not"
        );
        assert!(counted_from(now) <= used);
        store.hold(BTreeMap::new(), now).await.unwrap();
        let rows: i64 = store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM grant_use", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn the_counters_outlive_the_process() {
        let path =
            std::env::temp_dir().join(format!("factory-grant-use-{}.sqlite", uuid::Uuid::new_v4()));
        let store = GrantUseStore::open(&path).unwrap();
        store
            .hold(holding(&[Grant::TaskEdit]), at(1, 0))
            .await
            .unwrap();
        store
            .count(clerk(), vec![Some(Grant::TaskEdit)], true, at(2, 0))
            .await
            .unwrap();
        let before = store.known(at(3, 0)).await.unwrap();
        drop(store);
        assert_eq!(
            GrantUseStore::open(&path)
                .unwrap()
                .known(at(3, 0))
                .await
                .unwrap(),
            before
        );
        let _ = std::fs::remove_file(path);
    }
}
