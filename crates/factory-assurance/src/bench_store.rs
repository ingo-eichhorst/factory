//! Where bench runs live: `bench_runs` (one row per dataset@revision) and
//! `bench_attempts` (one row per attempt). Follows `workflows/store.rs`
//! exactly -- its own `CREATE TABLE IF NOT EXISTS`, no `SCHEMA_VERSION` check,
//! so a mismatch in `store_sqlite.rs`'s own version drops the four *task*
//! tables and leaves these standing.
//!
//! `bench_runs.data` never carries the attempts themselves -- `get_run` and
//! `runs` always reassemble `.attempts` from `bench_attempts`, which is the
//! only table anything writes an attempt's progress to. That split is why
//! judging one attempt is a small write rather than rewriting a whole run's
//! worth of JSON on every gate that finishes.
//!
//! **One run per version is the table's own rule,** the unique index on
//! `(dataset, dataset_revision)`: two starts that race cannot both create it.
//! `dataset_revision` is `NULL` only on a row an older Factory wrote. Those
//! are folded together when the store opens (`bench_migration.rs`), and one
//! that does not decode keeps its `NULL`, is reported and otherwise left
//! alone. `bench_run_aliases` leads each folded run's id to its version's run.

use crate::bench::{sort_attempts, BenchAttempt, BenchRun, LeftOut};
use crate::bench_migration::{fold, Merged, StoredRun};
use chrono::{DateTime, Utc};
use factory_kernel::{FactoryError, Result};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS bench_runs (
    id TEXT PRIMARY KEY,
    dataset TEXT NOT NULL,
    dataset_revision INTEGER,
    status TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS bench_runs_dataset ON bench_runs(dataset, updated_at);
CREATE INDEX IF NOT EXISTS bench_runs_status ON bench_runs(status, updated_at);
CREATE TABLE IF NOT EXISTS bench_attempts (
    id TEXT PRIMARY KEY,
    bench_run_id TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS bench_attempts_run ON bench_attempts(bench_run_id);
CREATE TABLE IF NOT EXISTS bench_run_aliases (
    id TEXT PRIMARY KEY,
    bench_run_id TEXT NOT NULL
);
"#;

fn error(error: impl std::fmt::Display) -> FactoryError {
    FactoryError::adapter("bench sqlite", error.to_string())
}

fn decode<T: serde::de::DeserializeOwned>(json: &str) -> Result<T> {
    serde_json::from_str(json).map_err(error)
}

/// Decode every row, skipping (and naming) whichever ones do not -- a
/// corrupted row is data, not an outage, the same rule `workflows/store.rs`
/// lives by.
fn decode_all<T: serde::de::DeserializeOwned>(rows: Vec<(String, String)>, table: &str) -> Vec<T> {
    rows.into_iter()
        .filter_map(|(id, json)| match decode::<T>(&json) {
            Ok(value) => Some(value),
            Err(err) => {
                tracing::warn!(id, table, "skipping malformed row: {err}");
                None
            }
        })
        .collect()
}

/// The `(id, data)` rows of `sql`.
fn rows(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare(sql).map_err(error)?;
    let mapped = stmt
        .query_map(params, |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(error)?;
    mapped
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(error)
}

fn write_run(conn: &Connection, run: &BenchRun, updated_at: DateTime<Utc>) -> Result<()> {
    let mut meta = run.clone();
    meta.attempts = Vec::new();
    let data = serde_json::to_string(&meta).map_err(error)?;
    conn.execute(
        "INSERT INTO bench_runs (id, dataset, dataset_revision, status, updated_at, data) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET dataset=excluded.dataset, dataset_revision=excluded.dataset_revision,
             status=excluded.status, updated_at=excluded.updated_at, data=excluded.data",
        params![
            meta.id,
            meta.dataset,
            meta.dataset_revision as i64,
            meta.status.as_str(),
            updated_at.to_rfc3339(),
            data
        ],
    )
    .map_err(|e| match e.sqlite_error_code() {
        Some(rusqlite::ErrorCode::ConstraintViolation) => error(format!(
            "{} already has a bench run; a version has only one",
            run.version()
        )),
        _ => error(e),
    })?;
    Ok(())
}

fn write_attempt(conn: &Connection, run_id: &str, attempt: &BenchAttempt) -> Result<()> {
    let data = serde_json::to_string(attempt).map_err(error)?;
    conn.execute(
        "INSERT INTO bench_attempts (id, bench_run_id, data) VALUES (?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET bench_run_id=excluded.bench_run_id, data=excluded.data",
        params![attempt.id, run_id, data],
    )
    .map_err(error)?;
    Ok(())
}

/// Every run `sql` selects, each with its attempts. A run is always read
/// whole: never trusting whatever `attempts` happened to be embedded when its
/// row was last written.
fn load_runs(conn: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<BenchRun>> {
    let mut runs: Vec<BenchRun> = decode_all(rows(conn, sql, params)?, "bench_runs");
    for run in &mut runs {
        run.attempts = load_attempts(conn, &run.id)?;
    }
    Ok(runs)
}

fn load_attempts(conn: &Connection, run_id: &str) -> Result<Vec<BenchAttempt>> {
    let sql = "SELECT id, data FROM bench_attempts WHERE bench_run_id = ?1";
    let mut attempts = decode_all(rows(conn, sql, [run_id])?, "bench_attempts");
    sort_attempts(&mut attempts);
    Ok(attempts)
}

/// The tables as this version needs them, with every run an older Factory
/// wrote folded into its version's one run. One transaction: a daemon killed
/// halfway leaves the rows as they were, and the next start does it again.
/// Finding nothing left to fold is what makes it safe to repeat, so no marker
/// says it happened.
fn prepare(conn: &mut Connection, path: Option<&Path>) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(error)?;
    tx.execute_batch(SCHEMA).map_err(error)?;
    let versioned: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('bench_runs') WHERE name = 'dataset_revision')",
            [],
            |row| row.get(0),
        )
        .map_err(error)?;
    if !versioned {
        tx.execute_batch("ALTER TABLE bench_runs ADD COLUMN dataset_revision INTEGER;")
            .map_err(error)?;
    }
    tx.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS bench_runs_version ON bench_runs(dataset, dataset_revision);",
    )
    .map_err(error)?;

    let old = read_old_runs(&tx)?;
    let mut merged = Vec::new();
    let mut copy = None;
    if !old.is_empty() {
        let now = Utc::now();
        if let Some(path) = path {
            copy = Some(write_copy(&tx, path, now)?);
        }
        let existing = load_runs(
            &tx,
            "SELECT id, data FROM bench_runs WHERE dataset_revision IS NOT NULL",
            [],
        )?;
        merged = fold(old, existing, now);
        for version in &merged {
            write_merged(&tx, version)?;
        }
    }
    tx.commit().map_err(error)?;

    // Said only once it is true.
    if let Some(copy) = copy {
        tracing::info!(copy = %copy.display(), "copied the bench tables before folding runs of one version together");
    }
    for version in &merged {
        let left_out = |of: fn(&LeftOut) -> bool| {
            let all = version.run.attempts.iter();
            all.filter(|a| a.left_out.as_ref().is_some_and(of)).count()
        };
        tracing::info!(
            bench_run = version.run.id,
            from = version.folded.join(", "),
            attempts = version.run.attempts.len(),
            copies_dropped = version.copies.len(),
            left_out_replaced = left_out(|l| matches!(l, LeftOut::Replaced { .. })),
            left_out_on_purpose = left_out(|l| matches!(l, LeftOut::Excluded { .. })),
            left_out_other_base = left_out(|l| matches!(l, LeftOut::OtherBase)),
            left_out_other_case = left_out(|l| matches!(l, LeftOut::OtherCase)),
            "folded {} bench run(s) into the one of {}",
            version.folded.len(),
            version.run.version(),
        );
    }
    Ok(())
}

/// Every run an older Factory wrote, with its attempts. A row that does not
/// decode is named in the log and stays where it is.
fn read_old_runs(conn: &Connection) -> Result<Vec<StoredRun>> {
    let mut stmt = conn
        .prepare("SELECT id, updated_at, data FROM bench_runs WHERE dataset_revision IS NULL")
        .map_err(error)?;
    let found = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(error)?;
    let mut old = Vec::new();
    for (id, updated_at, data) in found {
        let run: crate::bench_migration::OldRun = match decode(&data) {
            Ok(run) => run,
            Err(err) => {
                tracing::warn!(
                    id,
                    "this bench run does not decode and stays as it is: {err}"
                );
                continue;
            }
        };
        let attempts = rows(
            conn,
            "SELECT id, data FROM bench_attempts WHERE bench_run_id = ?1",
            [&id],
        )?;
        let total = attempts.len();
        let attempts: Vec<_> = decode_all(attempts, "bench_attempts");
        old.push(StoredRun {
            updated_at: DateTime::parse_from_rfc3339(&updated_at)
                .map(|at| at.to_utc())
                .unwrap_or(run.started_at),
            unreadable: total - attempts.len(),
            attempts,
            run,
        });
    }
    Ok(old)
}

/// Put one version back in place of the rows it was folded from.
fn write_merged(conn: &Connection, version: &Merged) -> Result<()> {
    let id = &version.run.id;
    for old in version.folded.iter().filter(|old| *old != id) {
        conn.execute("DELETE FROM bench_runs WHERE id = ?1", [old])
            .map_err(error)?;
        conn.execute(
            "INSERT INTO bench_run_aliases (id, bench_run_id) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET bench_run_id=excluded.bench_run_id",
            params![old, id],
        )
        .map_err(error)?;
    }
    for copy in &version.copies {
        conn.execute("DELETE FROM bench_attempts WHERE id = ?1", [copy])
            .map_err(error)?;
    }
    write_run(conn, &version.run, version.updated_at)?;
    for attempt in &version.run.attempts {
        write_attempt(conn, id, attempt)?;
    }
    Ok(())
}

/// Copy both tables, every row as it is, into a database of their own beside
/// the instance's. It has its name only once it is complete.
fn write_copy(conn: &Connection, database: &Path, now: DateTime<Utc>) -> Result<PathBuf> {
    let name = format!("bench-before-merge-{}.sqlite", now.format("%Y%m%dT%H%M%SZ"));
    let path = database.with_file_name(&name);
    let partial = database.with_file_name(format!("{name}.partial"));
    if partial.exists() {
        std::fs::remove_file(&partial).map_err(error)?;
    }
    let mut copy = Connection::open(&partial).map_err(error)?;
    let tx = copy.transaction().map_err(error)?;
    tx.execute_batch(
        "CREATE TABLE bench_runs (id TEXT PRIMARY KEY, dataset TEXT NOT NULL, status TEXT NOT NULL, updated_at TEXT NOT NULL, data TEXT NOT NULL);
         CREATE TABLE bench_attempts (id TEXT PRIMARY KEY, bench_run_id TEXT NOT NULL, data TEXT NOT NULL);",
    )
    .map_err(error)?;
    for (table, columns) in [
        ("bench_runs", "id, dataset, status, updated_at, data"),
        ("bench_attempts", "id, bench_run_id, data"),
    ] {
        let width = columns.split(", ").count();
        let mut read = conn
            .prepare(&format!("SELECT {columns} FROM {table}"))
            .map_err(error)?;
        let mut write = tx
            .prepare(&format!(
                "INSERT INTO {table} ({columns}) VALUES ({})",
                vec!["?"; width].join(", ")
            ))
            .map_err(error)?;
        let mut found = read.query([]).map_err(error)?;
        while let Some(row) = found.next().map_err(error)? {
            let values = (0..width)
                .map(|column| row.get::<_, rusqlite::types::Value>(column))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(error)?;
            write
                .execute(rusqlite::params_from_iter(values))
                .map_err(error)?;
        }
    }
    tx.commit().map_err(error)?;
    copy.close().map_err(|(_, err)| error(err))?;
    std::fs::rename(&partial, &path).map_err(error)?;
    Ok(path)
}

#[derive(Clone)]
pub struct BenchStore {
    conn: Arc<Mutex<Connection>>,
    /// Why the tables could not be brought up to date. Every call then says
    /// so, rather than one failed merge keeping the whole daemon from
    /// starting.
    unavailable: Option<Arc<str>>,
}

impl BenchStore {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).map_err(error)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .map_err(error)?;
        Ok(Self::prepared(conn, Some(path)))
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(error)?;
        Ok(Self::prepared(conn, None))
    }

    fn prepared(mut conn: Connection, path: Option<&Path>) -> Self {
        let unavailable = prepare(&mut conn, path).err().map(|err| {
            tracing::error!(
                "the bench tables could not be brought up to date and are unchanged; benchmarks stay off until a \
                 restart gets through: {err}"
            );
            Arc::from(format!(
                "the bench tables could not be brought up to date when the daemon started: {err}"
            ))
        });
        Self {
            conn: Arc::new(Mutex::new(conn)),
            unavailable,
        }
    }

    async fn with_conn<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        if let Some(why) = &self.unavailable {
            return Err(error(why));
        }
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| error("connection mutex poisoned"))?;
            f(&mut guard)
        })
        .await
        .map_err(error)?
    }

    /// Write the run's own metadata -- everything but `attempts`, which
    /// lives in `bench_attempts` and is never trusted from this column.
    pub async fn put_run(&self, run: &BenchRun) -> Result<()> {
        self.put_run_with(run, &[]).await
    }

    pub async fn put_attempt(&self, run_id: &str, attempt: &BenchAttempt) -> Result<()> {
        let run_id = run_id.to_string();
        let attempt = attempt.clone();
        self.with_conn(move |conn| write_attempt(conn, &run_id, &attempt))
            .await
    }

    /// The run and the attempts that changed with it, in one transaction:
    /// either all of it is there afterwards or none is. Refused when the
    /// version already has a run under another id.
    pub async fn put_run_with(&self, run: &BenchRun, changed: &[BenchAttempt]) -> Result<()> {
        let run = run.clone();
        let changed = changed.to_vec();
        self.with_conn(move |conn| {
            let tx = conn.transaction().map_err(error)?;
            write_run(&tx, &run, Utc::now())?;
            for attempt in &changed {
                write_attempt(&tx, &run.id, attempt)?;
            }
            tx.commit().map_err(error)
        })
        .await
    }

    /// The run `id` names -- its own id, or that of an older run folded into
    /// it, which reports and tasks still quote.
    pub async fn get_run(&self, id: &str) -> Result<Option<BenchRun>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let row: Option<String> = conn
                .query_row(
                    "SELECT data FROM bench_runs WHERE id = ?1
                     UNION ALL
                     SELECT r.data FROM bench_run_aliases a JOIN bench_runs r ON r.id = a.bench_run_id WHERE a.id = ?1
                     LIMIT 1",
                    [&id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(error)?;
            let Some(row) = row else { return Ok(None) };
            let mut run: BenchRun = decode(&row)?;
            run.attempts = load_attempts(conn, &run.id)?;
            Ok(Some(run))
        })
        .await
    }

    /// The one run of `dataset` at `revision`, if anything ever ran there.
    pub async fn version(&self, dataset: &str, revision: u64) -> Result<Option<BenchRun>> {
        let dataset = dataset.to_string();
        self.with_conn(move |conn| {
            let sql =
                "SELECT id, data FROM bench_runs WHERE dataset = ?1 AND dataset_revision = ?2";
            let runs = load_runs(conn, sql, params![dataset, revision as i64])?;
            Ok(runs.into_iter().next())
        })
        .await
    }

    /// The revisions of `dataset` that have a run, newest first.
    pub async fn revisions(&self, dataset: &str) -> Result<Vec<u64>> {
        let dataset = dataset.to_string();
        self.with_conn(move |conn| {
            let sql = "SELECT dataset_revision FROM bench_runs WHERE dataset = ?1 AND dataset_revision IS NOT NULL
                       ORDER BY dataset_revision DESC";
            let mut stmt = conn.prepare(sql).map_err(error)?;
            let found = stmt
                .query_map([&dataset], |row| row.get::<_, i64>(0))
                .map_err(error)?;
            found
                .map(|revision| revision.map(|r| r as u64).map_err(error))
                .collect()
        })
        .await
    }

    /// Every run, most recently updated first, optionally narrowed to one
    /// dataset.
    pub async fn runs(&self, dataset: Option<&str>, limit: u32) -> Result<Vec<BenchRun>> {
        let dataset = dataset.map(str::to_string);
        self.with_conn(move |conn| {
            load_runs(
                conn,
                "SELECT id, data FROM bench_runs WHERE ?1 IS NULL OR dataset = ?1 ORDER BY updated_at DESC LIMIT ?2",
                params![dataset, limit],
            )
        })
        .await
    }

    /// Every run still `running`, for restart recovery.
    pub async fn active_runs(&self) -> Result<Vec<BenchRun>> {
        self.with_conn(|conn| {
            load_runs(
                conn,
                "SELECT id, data FROM bench_runs WHERE status = 'running' ORDER BY updated_at",
                [],
            )
        })
        .await
    }

    /// Every attempt ever judged `reported: blocked`, across every run
    /// regardless of its own status -- #384's crash recovery needs exactly
    /// these. `finish_bench_judgement` flips a run to `done` the instant its
    /// last attempt gets a verdict, which can be the very moment a crash
    /// lands, before `end_blocked_attempt`'s own cancel ever runs --
    /// `active_runs()` alone (status `running` only) would miss that run
    /// entirely. An attempt whose run was already cancelled, however long
    /// ago, matches this query just as much as one a crash actually left
    /// behind; the caller tells them apart with a live read of the run,
    /// which is what keeps acting on this list cheap even as it grows.
    pub async fn blocked_judged_attempts(&self) -> Result<Vec<BenchAttempt>> {
        self.with_conn(|conn| {
            // The `CASE` keeps one row that is no JSON at all from failing
            // the whole query.
            let sql = "SELECT id, data FROM (
                           SELECT id, data, CASE WHEN json_valid(data) THEN data ELSE '{}' END AS json FROM bench_attempts
                       ) WHERE json_extract(json, '$.reported') = 'blocked' AND json_extract(json, '$.verdict') IS NOT NULL";
            Ok(decode_all(rows(conn, sql, [])?, "bench_attempts"))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{BenchAttempt, BenchRunStatus};
    use crate::dataset::Dataset;
    use serde_json::{json, Value};

    /// Every run is of a dataset of its own unless a test says otherwise: a
    /// version has only one.
    fn run(id: &str) -> BenchRun {
        let mut run = BenchRun::of_version(id.into(), &Dataset::new(id, None), chrono::Utc::now());
        run.status = BenchRunStatus::Running;
        run
    }

    #[tokio::test]
    async fn a_run_and_its_attempts_round_trip() {
        let store = BenchStore::in_memory().unwrap();
        let run = run("r1");
        store.put_run(&run).await.unwrap();
        let attempt = BenchAttempt::pending("a1".into(), "case-a".into(), "builder".into(), 1);
        store.put_attempt(&run.id, &attempt).await.unwrap();

        let loaded = store.get_run("r1").await.unwrap().unwrap();
        assert_eq!(loaded.attempts.len(), 1);
        assert_eq!(loaded.attempts[0].id, "a1");
    }

    #[tokio::test]
    async fn put_run_never_trusts_the_embedded_attempts_field() {
        let store = BenchStore::in_memory().unwrap();
        let mut run = run("r1");
        // A caller that (wrongly) hands `put_run` a run carrying attempts
        // must not have those embedded attempts silently become the source
        // of truth -- only `put_attempt` may write to `bench_attempts`.
        run.attempts = vec![BenchAttempt::pending(
            "phantom".into(),
            "c".into(),
            "a".into(),
            1,
        )];
        store.put_run(&run).await.unwrap();
        let loaded = store.get_run("r1").await.unwrap().unwrap();
        assert!(loaded.attempts.is_empty(), "{:?}", loaded.attempts);
    }

    #[tokio::test]
    async fn active_runs_lists_only_running_ones() {
        let store = BenchStore::in_memory().unwrap();
        let mut done = run("done-run");
        done.status = BenchRunStatus::Done;
        store.put_run(&done).await.unwrap();
        store.put_run(&run("running-run")).await.unwrap();

        let active = store.active_runs().await.unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "running-run");
    }

    /// #384: `blocked_judged_attempts` finds a judged-blocked attempt
    /// regardless of its own run's status -- unlike `active_runs` above, on
    /// purpose, since `finish_bench_judgement` flips the run to `done` the
    /// instant its last attempt gets a verdict, which can be before the
    /// attempt's own cancel ever runs. An attempt with no verdict yet, or
    /// one the agent never reported `blocked` on, must not come back.
    #[tokio::test]
    async fn blocked_judged_attempts_finds_them_regardless_of_run_status() {
        let store = BenchStore::in_memory().unwrap();
        let mut done = run("done-run");
        done.status = BenchRunStatus::Done;
        store.put_run(&done).await.unwrap();

        let mut judged = BenchAttempt::pending("judged".into(), "case-a".into(), "shell".into(), 1);
        judged.reported = Some("blocked".into());
        judged.verdict = Some(crate::bench::Verdict::Pass);
        store.put_attempt(&done.id, &judged).await.unwrap();

        // Not yet judged: a verdict has not landed, so this is still in
        // flight, not a crash recovery is meant to find.
        let mut unverdicted =
            BenchAttempt::pending("unverdicted".into(), "case-b".into(), "shell".into(), 1);
        unverdicted.reported = Some("blocked".into());
        store.put_attempt(&done.id, &unverdicted).await.unwrap();

        // Judged, but not on a blocked report -- an ordinary `done` verdict.
        let mut ordinary =
            BenchAttempt::pending("ordinary".into(), "case-c".into(), "shell".into(), 1);
        ordinary.reported = Some("done".into());
        ordinary.verdict = Some(crate::bench::Verdict::Pass);
        store.put_attempt(&done.id, &ordinary).await.unwrap();

        let found = store.blocked_judged_attempts().await.unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].id, "judged");
    }

    #[tokio::test]
    async fn a_version_has_one_run_even_when_two_starts_race_to_create_it() {
        let store = BenchStore::in_memory().unwrap();
        let of = |id: &str, revision: u64| {
            let mut run = run(id);
            run.dataset = "demo".into();
            run.dataset_revision = revision;
            run
        };
        let (first, second) = (of("r1", 4), of("r2", 4));
        let attempt = |id: &str| BenchAttempt::pending(id.into(), "c".into(), "shell".into(), 1);
        let (one, two) = ([attempt("a1")], [attempt("a2")]);
        let results = tokio::join!(
            store.put_run_with(&first, &one),
            store.put_run_with(&second, &two)
        );
        let refused = match results {
            (Ok(()), Err(e)) | (Err(e), Ok(())) => e.to_string(),
            other => panic!("exactly one may create the version: {other:?}"),
        };
        assert!(
            refused.contains("demo@4 already has a bench run"),
            "{refused}"
        );
        let kept = store.version("demo", 4).await.unwrap().unwrap();
        assert_eq!(
            kept.attempts.len(),
            1,
            "the refused one left no attempt behind"
        );
        assert_eq!(store.runs(None, 10).await.unwrap().len(), 1);

        // Another version is another run, and writing the first again is no
        // second one.
        store.put_run(&of("r5", 5)).await.unwrap();
        store.put_run(&kept).await.unwrap();
        assert_eq!(store.revisions("demo").await.unwrap(), [5, 4]);
        assert!(store.version("demo", 3).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn runs_narrows_by_dataset() {
        let store = BenchStore::in_memory().unwrap();
        let mut other = run("r-other");
        other.dataset = "other".into();
        let mut demo = run("r-demo");
        demo.dataset = "demo".into();
        store.put_run(&demo).await.unwrap();
        store.put_run(&other).await.unwrap();

        let narrowed = store.runs(Some("demo"), 10).await.unwrap();
        assert_eq!(narrowed.len(), 1);
        assert_eq!(narrowed[0].id, "r-demo");
    }

    // -- folding older runs together -------------------------------------

    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("factory-bench-merge-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn database(&self) -> std::path::PathBuf {
            self.0.join("factory.sqlite")
        }
        fn copies(&self) -> Vec<std::path::PathBuf> {
            let mut found: Vec<_> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| {
                    p.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("bench-before-merge-")
                })
                .collect();
            found.sort();
            found
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    /// The tables and rows an older Factory left: no `dataset_revision`, no
    /// aliases, one run per start.
    fn old_database(path: &Path, runs: &[Value], attempts: &[(&str, Value)]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS bench_runs (id TEXT PRIMARY KEY, dataset TEXT NOT NULL, status TEXT NOT NULL, updated_at TEXT NOT NULL, data TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS bench_attempts (id TEXT PRIMARY KEY, bench_run_id TEXT NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
        for run in runs {
            let updated = run["ended_at"]
                .as_str()
                .or(run["started_at"].as_str())
                .unwrap();
            conn.execute(
                "INSERT INTO bench_runs (id, dataset, status, updated_at, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    run["id"].as_str().unwrap(),
                    run["dataset"].as_str().unwrap(),
                    run["status"].as_str().unwrap(),
                    updated,
                    run.to_string()
                ],
            )
            .unwrap();
        }
        for (run, attempt) in attempts {
            conn.execute(
                "INSERT INTO bench_attempts (id, bench_run_id, data) VALUES (?1, ?2, ?3)",
                params![attempt["id"].as_str().unwrap(), run, attempt.to_string()],
            )
            .unwrap();
        }
    }

    /// The exact JSON an older daemon wrote for a run of `cases` at `base`.
    fn old_run(
        id: &str,
        revision: u64,
        hour: u32,
        base: &str,
        cases: &[&str],
        agent: &str,
    ) -> Value {
        let case_bases: serde_json::Map<String, Value> =
            cases.iter().map(|c| (c.to_string(), json!(base))).collect();
        json!({
            "id": id, "dataset": "demo", "dataset_revision": revision,
            "cases": cases.iter().map(|c| json!({"id": c, "title": c, "scope": "s", "instructions": "go", "gate": "true"})).collect::<Vec<_>>(),
            "case_bases": case_bases, "agents": [agent], "attempts_per_case": 1, "concurrency": 1,
            "status": "done", "attempts": [],
            "started_at": format!("2026-11-01T{hour:02}:00:00Z"), "ended_at": format!("2026-11-01T{hour:02}:30:00Z"),
        })
    }

    fn old_attempt(id: &str, case: &str, agent: &str, n: u32, verdict: &str) -> Value {
        json!({
            "id": id, "case_id": case, "agent": agent, "attempt": n, "task_id": format!("task-{id}"),
            "run_id": format!("run-{id}"), "verdict": verdict, "reported": "done", "gate_exit_code": 0,
            "gate_output": format!("said {id}"), "started_at": "2026-11-01T01:00:00Z",
            "ended_at": "2026-11-01T01:05:00Z", "wall_clock_seconds": 300,
            "config": {"harness": "shell", "model": agent, "flags": [], "sandbox": "none", "missing": [], "config_hash": format!("hash-{agent}")},
        })
    }

    /// What `bench compose` wrote for one attempt it copied.
    fn copy_of(id: &str, source: &str, original: &Value) -> Value {
        let mut copy = original.clone();
        copy["id"] = json!(id);
        copy["source_run"] = json!(source);
        copy
    }

    fn composed(id: &str, hour: u32, from: &[(&str, u64)], note: &str) -> Value {
        let mut run = old_run(id, 4, hour, "new", &["a", "b"], "x");
        run["concurrency"] = json!(0);
        run["composed_from"] = json!(from.iter().map(|(id, _)| id).collect::<Vec<_>>());
        run["source_revisions"] = from
            .iter()
            .map(|(id, r)| (id.to_string(), json!(r)))
            .collect::<serde_json::Map<_, _>>()
            .into();
        run["note"] = json!(note);
        run
    }

    /// `(attempt id, left out)` of every attempt, by id.
    fn marks(run: &BenchRun) -> Vec<(String, Option<LeftOut>)> {
        let mut marks: Vec<_> = run
            .attempts
            .iter()
            .map(|a| (a.id.clone(), a.left_out.clone()))
            .collect();
        marks.sort_by(|a, b| a.0.cmp(&b.0));
        marks
    }

    /// Three starts of demo@4 (one from another commit, one with a flaky
    /// attempt somebody reran), one of demo@3, and a composed run over both
    /// versions that left the flaky attempt out.
    fn history() -> (Vec<Value>, Vec<(&'static str, Value)>) {
        let x1 = old_attempt("x1", "a", "x", 1, "error");
        let x2 = old_attempt("x2", "b", "x", 1, "pass");
        let y1 = old_attempt("y1", "a", "y", 1, "fail");
        let v3 = old_attempt("v3", "a", "z", 1, "pass");
        (
            vec![
                old_run("third-version", 3, 1, "old", &["a"], "z"),
                old_run("other-base", 4, 2, "old", &["a", "b"], "x"),
                old_run("first-x", 4, 3, "new", &["a", "b"], "x"),
                old_run("only-y", 4, 4, "new", &["a"], "y"),
                composed(
                    "side-by-side",
                    5,
                    &[("first-x", 4), ("only-y", 4), ("third-version", 3)],
                    "x without its crash",
                ),
            ],
            vec![
                ("third-version", v3.clone()),
                ("other-base", old_attempt("o1", "a", "x", 1, "pass")),
                ("first-x", x1),
                ("first-x", x2.clone()),
                ("only-y", y1.clone()),
                ("side-by-side", copy_of("c1", "first-x", &x2)),
                ("side-by-side", copy_of("c2", "only-y", &y1)),
                ("side-by-side", copy_of("c3", "third-version", &v3)),
            ],
        )
    }

    #[tokio::test]
    async fn every_run_of_a_version_is_folded_into_one_and_no_evidence_is_lost() {
        let scratch = Scratch::new();
        let (runs, attempts) = history();
        old_database(&scratch.database(), &runs, &attempts);

        let store = BenchStore::open(&scratch.database()).unwrap();
        assert_eq!(store.revisions("demo").await.unwrap(), [4, 3]);
        let run = store.version("demo", 4).await.unwrap().unwrap();
        assert_eq!(run.id, "other-base", "the oldest one keeps its id");
        assert_eq!(run.merged_from, ["first-x", "only-y", "side-by-side"]);
        assert_eq!(run.case_bases["a"], "new", "frozen at the newest base");
        assert_eq!(
            marks(&run),
            [
                ("o1".into(), Some(LeftOut::OtherBase)),
                (
                    "x1".into(),
                    Some(LeftOut::Excluded {
                        by: "side-by-side".into()
                    })
                ),
                ("x2".into(), None),
                ("y1".into(), None),
            ],
            "and the copies are gone"
        );
        let o1 = run.attempts.iter().find(|a| a.id == "o1").unwrap();
        assert_eq!(
            (
                o1.base.as_deref(),
                o1.addition.as_str(),
                o1.gate_output.as_deref(),
                o1.run_id.as_deref()
            ),
            (Some("old"), "other-base", Some("said o1"), Some("run-o1"))
        );
        assert_eq!(run.notes.len(), 1);
        assert_eq!(
            (run.notes[0].from.as_str(), run.notes[0].text.as_str()),
            ("side-by-side", "x without its crash")
        );
        let additions: Vec<_> = run
            .additions
            .iter()
            .map(|a| (a.id.as_str(), a.status))
            .collect();
        assert_eq!(
            additions,
            [
                ("other-base", BenchRunStatus::Done),
                ("first-x", BenchRunStatus::Done),
                ("only-y", BenchRunStatus::Done)
            ]
        );
        // What each configuration had passed, it still has: the copy added
        // nothing and the other version stayed a version of its own.
        let passes: Vec<_> = run
            .results()
            .iter()
            .map(|r| (r.agents[0].clone(), r.pass, r.fail))
            .collect();
        assert_eq!(passes, [("x".to_string(), 1, 0), ("y".to_string(), 0, 1)]);
        assert_eq!(
            marks(&store.version("demo", 3).await.unwrap().unwrap()),
            [("v3".into(), None)]
        );
    }

    #[tokio::test]
    async fn the_id_of_every_older_run_still_leads_to_the_run_it_is_in() {
        let scratch = Scratch::new();
        let (runs, attempts) = history();
        old_database(&scratch.database(), &runs, &attempts);
        let store = BenchStore::open(&scratch.database()).unwrap();
        for old in ["other-base", "first-x", "only-y", "side-by-side"] {
            let run = store
                .get_run(old)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{old}"));
            assert_eq!(run.id, "other-base");
            assert!(run.is_named(old));
        }
        assert_eq!(
            store
                .get_run("third-version")
                .await
                .unwrap()
                .unwrap()
                .dataset_revision,
            3
        );
        assert!(store.get_run("never-was").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn the_tables_are_copied_as_they_were_and_opening_again_changes_nothing() {
        let scratch = Scratch::new();
        let (runs, attempts) = history();
        old_database(&scratch.database(), &runs, &attempts);
        let first = BenchStore::open(&scratch.database()).unwrap();
        let before = first.runs(None, 10).await.unwrap();
        drop(first);

        let copies = scratch.copies();
        assert_eq!(copies.len(), 1, "{copies:?}");
        let copy = Connection::open(&copies[0]).unwrap();
        let count = |table: &str| {
            copy.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
        };
        assert_eq!((count("bench_runs"), count("bench_attempts")), (5, 8));
        let row: String = copy
            .query_row(
                "SELECT data FROM bench_runs WHERE id = 'side-by-side'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&row).unwrap(),
            runs[4],
            "row for row, as an older Factory wrote it"
        );

        let again = BenchStore::open(&scratch.database()).unwrap();
        assert_eq!(again.runs(None, 10).await.unwrap(), before);
        assert_eq!(
            scratch.copies(),
            copies,
            "with nothing to fold there is nothing to copy"
        );
    }

    /// Stopped before it committed: the rows are the old ones, so the next
    /// start finds everything still to do.
    #[tokio::test]
    async fn a_merge_that_was_interrupted_is_done_by_the_next_start() {
        let scratch = Scratch::new();
        let (runs, attempts) = history();
        old_database(&scratch.database(), &runs, &attempts);
        {
            let mut conn = Connection::open(scratch.database()).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute_batch("ALTER TABLE bench_runs ADD COLUMN dataset_revision INTEGER;")
                .unwrap();
            for version in fold(read_old_runs(&tx).unwrap(), Vec::new(), Utc::now()) {
                tx.execute_batch("CREATE TABLE IF NOT EXISTS bench_run_aliases (id TEXT PRIMARY KEY, bench_run_id TEXT NOT NULL);").unwrap();
                write_merged(&tx, &version).unwrap();
            }
            // Dropped without a commit, as a killed daemon would leave it.
        }
        let store = BenchStore::open(&scratch.database()).unwrap();
        assert_eq!(store.runs(None, 10).await.unwrap().len(), 2);
        assert_eq!(
            store
                .version("demo", 4)
                .await
                .unwrap()
                .unwrap()
                .attempts
                .len(),
            4
        );
    }

    #[tokio::test]
    async fn a_row_that_does_not_decode_is_left_alone_and_stops_nothing() {
        let scratch = Scratch::new();
        let (mut runs, attempts) = history();
        runs.push(json!({"id": "broken", "dataset": "demo", "status": "done", "started_at": "2026-11-01T06:00:00Z", "surprise": true}));
        old_database(&scratch.database(), &runs, &attempts);
        {
            let conn = Connection::open(scratch.database()).unwrap();
            conn.execute(
                "INSERT INTO bench_attempts VALUES ('no-json', 'only-y', 'not json at all')",
                [],
            )
            .unwrap();
        }
        let store = BenchStore::open(&scratch.database()).unwrap();
        assert_eq!(
            store
                .version("demo", 4)
                .await
                .unwrap()
                .unwrap()
                .attempts
                .len(),
            4
        );
        assert_eq!(
            store.runs(None, 10).await.unwrap().len(),
            2,
            "listed without the broken one"
        );
        assert!(
            store.blocked_judged_attempts().await.unwrap().is_empty(),
            "one row of no JSON fails no query"
        );
        let conn = store.conn.lock().unwrap();
        let kept: (String, Option<i64>) = conn
            .query_row(
                "SELECT data, dataset_revision FROM bench_runs WHERE id = 'broken'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&kept.0).unwrap(), runs[5]);
        assert_eq!(kept.1, None);
        let raw: String = conn
            .query_row(
                "SELECT data FROM bench_attempts WHERE id = 'no-json'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(raw, "not json at all");
    }

    /// The copy is all that is readable of an attempt whose own run does not
    /// decode, so it stays, out of the results because nothing says which
    /// commit it ran from.
    #[tokio::test]
    async fn a_copy_whose_original_does_not_decode_is_kept() {
        let scratch = Scratch::new();
        let (mut runs, attempts) = history();
        runs[3] = json!({"id": "only-y", "dataset": "demo", "status": "done", "started_at": "2026-11-01T04:00:00Z"});
        old_database(&scratch.database(), &runs, &attempts);
        let store = BenchStore::open(&scratch.database()).unwrap();
        let run = store.version("demo", 4).await.unwrap().unwrap();
        let kept = run
            .attempts
            .iter()
            .find(|a| a.agent == "y")
            .expect("the copy");
        assert_eq!(
            (kept.id.as_str(), kept.addition.as_str()),
            ("c2", "side-by-side")
        );
        assert_eq!(kept.left_out, Some(LeftOut::OtherBase));
    }

    #[tokio::test]
    async fn a_run_that_judged_nothing_never_decides_what_the_version_is_frozen_at() {
        let scratch = Scratch::new();
        let mut cancelled = old_run("cancelled", 4, 9, "newest", &["a"], "x");
        cancelled["status"] = json!("cancelled");
        let mut never_ran = old_attempt("n1", "a", "x", 1, "cancelled");
        never_ran["config"] = Value::Null;
        old_database(
            &scratch.database(),
            &[old_run("judged", 4, 3, "new", &["a"], "x"), cancelled],
            &[
                ("judged", old_attempt("x1", "a", "x", 1, "pass")),
                ("cancelled", never_ran),
            ],
        );
        let store = BenchStore::open(&scratch.database()).unwrap();
        let run = store.version("demo", 4).await.unwrap().unwrap();
        assert_eq!(run.case_bases["a"], "new");
        assert_eq!(
            marks(&run),
            [("n1".into(), Some(LeftOut::OtherBase)), ("x1".into(), None)]
        );
        assert_eq!(run.additions[1].status, BenchRunStatus::Cancelled);
        assert_eq!(
            run.status,
            BenchRunStatus::Done,
            "a run itself is running or done"
        );
    }

    #[tokio::test]
    async fn an_attempt_a_later_run_repeated_is_marked_as_replaced_by_it() {
        let scratch = Scratch::new();
        let mut never_ran = old_attempt("n1", "a", "x", 1, "cancelled");
        never_ran["config"] = Value::Null;
        old_database(
            &scratch.database(),
            &[
                old_run("one", 4, 3, "new", &["a"], "x"),
                old_run("two", 4, 5, "new", &["a"], "x"),
            ],
            &[
                ("one", never_ran),
                ("one", old_attempt("n2", "a", "x", 2, "error")),
                ("two", old_attempt("x1", "a", "x", 1, "pass")),
                ("two", old_attempt("x2", "a", "x", 2, "error")),
            ],
        );
        let store = BenchStore::open(&scratch.database()).unwrap();
        let replaced = || Some(LeftOut::Replaced { by: "x1".into() });
        assert_eq!(
            marks(&store.version("demo", 4).await.unwrap().unwrap()),
            [
                ("n1".into(), replaced()),
                ("n2".into(), replaced()),
                ("x1".into(), None),
                ("x2".into(), None)
            ],
            "an error nobody reran stays in the results"
        );
    }

    /// A bench going while the daemon is replaced: it goes on as an addition
    /// of its own, from its own base.
    #[tokio::test]
    async fn a_run_still_going_stays_going() {
        let scratch = Scratch::new();
        let mut going = old_run("going", 4, 5, "newer", &["a", "b"], "y");
        going["status"] = json!("running");
        going["ended_at"] = Value::Null;
        going["concurrency"] = json!(2);
        let mut pending = old_attempt("p1", "a", "y", 1, "pass");
        pending["verdict"] = Value::Null;
        old_database(
            &scratch.database(),
            &[old_run("done", 4, 3, "new", &["a"], "x"), going],
            &[
                ("done", old_attempt("x1", "a", "x", 1, "pass")),
                ("going", pending),
            ],
        );
        let store = BenchStore::open(&scratch.database()).unwrap();
        let active = store.active_runs().await.unwrap();
        assert_eq!(active.len(), 1);
        let run = &active[0];
        assert_eq!(
            (run.additions[1].status, run.additions[1].concurrency),
            (BenchRunStatus::Running, 2)
        );
        assert_eq!(
            run.case_bases["a"], "newer",
            "what is going will have an answer"
        );
        assert_eq!(
            run.attempts.iter().find(|a| a.id == "p1").unwrap().left_out,
            None
        );
    }

    /// The daemon was put back to an older one and forward again: what it
    /// wrote in between joins the run the version already has.
    #[tokio::test]
    async fn runs_an_older_factory_adds_after_the_merge_join_the_existing_run() {
        let scratch = Scratch::new();
        let (runs, attempts) = history();
        old_database(&scratch.database(), &runs, &attempts);
        drop(BenchStore::open(&scratch.database()).unwrap());
        old_database(
            &scratch.database(),
            &[old_run("afterwards", 4, 9, "newest", &["a"], "z")],
            &[("afterwards", old_attempt("z1", "a", "z", 1, "pass"))],
        );
        let store = BenchStore::open(&scratch.database()).unwrap();
        let run = store.get_run("afterwards").await.unwrap().unwrap();
        assert_eq!((run.id.as_str(), run.attempts.len()), ("other-base", 5));
        assert_eq!(run.case_bases["a"], "new", "what is frozen stays frozen");
        assert_eq!(marks(&run)[4], ("z1".into(), Some(LeftOut::OtherBase)));
        assert_eq!(
            store.get_run("only-y").await.unwrap().unwrap().id,
            "other-base"
        );
    }

    /// A merge that fails must not keep the daemon from starting; bench calls
    /// then say what is wrong.
    #[tokio::test]
    async fn a_merge_that_fails_leaves_the_rows_and_only_turns_benchmarks_off() {
        let scratch = Scratch::new();
        let (runs, attempts) = history();
        old_database(&scratch.database(), &runs, &attempts);
        {
            let conn = Connection::open(scratch.database()).unwrap();
            // No room for the alias table: something else has its name.
            conn.execute_batch("CREATE VIEW bench_run_aliases AS SELECT 1 AS one;")
                .unwrap();
        }
        let store = BenchStore::open(&scratch.database()).expect("the daemon starts");
        let refused = store.runs(None, 10).await.unwrap_err().to_string();
        assert!(
            refused.contains("could not be brought up to date"),
            "{refused}"
        );
        let conn = Connection::open(scratch.database()).unwrap();
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM bench_runs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 5);
    }
}
