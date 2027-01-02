//! The built-in task store. Whole rows are kept as JSON with the few fields the
//! daemon queries on lifted out into columns, so the domain model can move
//! without a migration every time.
//!
//! There is no migration machinery. The schema carries a version, and a
//! database written by a different one is dropped and rebuilt -- which is the
//! honest thing for a prototype, as long as it says so out loud.

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use factory_core::adapter::{RuntimeStatus, TaskStore};
use factory_core::direct::DirectRun;
use factory_core::error::{FactoryError, Result};
use factory_core::agent::AgentSession;
use factory_core::occupancy::StatusChange;
use factory_core::run::{NewRun, Run, RunPatch, RunStatus, RunTaskStatus};
use factory_core::task::{Task, TaskEntry, TaskFilter, TaskPatch};
use factory_core::usage::UsageSnapshot;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Bumped whenever the shape below changes. A database at any other version is
/// discarded.
/// The task-store schema this build can open without discarding its task
/// tables. Backup restore checks this before it commits a restored root: a
/// newer or older snapshot must never be installed only for startup to erase
/// the operating history it was meant to recover.
pub const SCHEMA_VERSION: i64 = 4;

/// The rows `slot_gap_entries` reads, which an index of their own finds: they
/// are few, and may be as old as the journal. The query has to say it word for
/// word as the index does. The `CASE` keeps a row that is no JSON out of both,
/// where `json_extract` alone would fail the index, and with it the start.
const SLOT_GAP_ROWS: &str =
    "CASE WHEN json_valid(data) THEN json_extract(data, '$.kind') END IN ('schedule_skipped', 'slots_seen')";

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS tasks (
    id          TEXT PRIMARY KEY,
    status      TEXT NOT NULL,
    scope       TEXT NOT NULL,
    next_run_at TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    data        TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS tasks_due ON tasks(next_run_at);

CREATE TABLE IF NOT EXISTS runs (
    id         TEXT PRIMARY KEY,
    task_id    TEXT NOT NULL,
    attempt    INTEGER NOT NULL,
    status     TEXT NOT NULL,
    started_at TEXT NOT NULL,
    ended_at   TEXT,
    data       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS runs_task ON runs(task_id, attempt);
CREATE INDEX IF NOT EXISTS runs_open ON runs(ended_at);

CREATE TABLE IF NOT EXISTS task_entries (
    seq     INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL,
    run_id  TEXT,
    at      TEXT NOT NULL,
    data    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS entries_task ON task_entries(task_id, seq);
CREATE INDEX IF NOT EXISTS entries_run ON task_entries(run_id, seq);
-- `entries_of_kinds` reads a window of the journal by time. An index is
-- not a change of shape a row could notice, and this whole script runs on
-- every open with IF NOT EXISTS, so a database already at this version
-- gains it on its next start -- no version bump, and so no drop.
CREATE INDEX IF NOT EXISTS entries_at ON task_entries(at);

CREATE TABLE IF NOT EXISTS agent_sessions (
    id    TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    name  TEXT NOT NULL,
    state TEXT NOT NULL,
    data  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS agents_scope ON agent_sessions(scope, name);

-- Liveness, append-only. Deliberately outside the version handshake below:
-- this table is a log of what was observed, not a projection of the domain,
-- so a schema change to tasks or runs has no business erasing it. Nothing
-- else will ever have this history -- herdr answers "now" and keeps no past.
CREATE TABLE IF NOT EXISTS agent_status (
    seq     INTEGER PRIMARY KEY AUTOINCREMENT,
    subject TEXT NOT NULL,
    scope   TEXT NOT NULL,
    agent   TEXT NOT NULL,
    status  TEXT NOT NULL,
    at      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS agent_status_at ON agent_status(at);
CREATE INDEX IF NOT EXISTS agent_status_subject ON agent_status(subject, seq);

-- Usage snapshots (#117), append-only: one row per reading of a run's
-- session -- at dispatch, at each turn end, as the run ends -- answered or
-- not. `Run::usage` is derived from these. A new table rather than a change
-- to an old one's shape, so it joins a database already at this version on
-- its next start without a version bump (the same reasoning as
-- `entries_at` above); it annotates runs, so a version mismatch that
-- rebuilds them drops it with them (`DROP_ALL`).
CREATE TABLE IF NOT EXISTS run_usage (
    seq     INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id  TEXT NOT NULL,
    task_id TEXT NOT NULL,
    point   TEXT NOT NULL,
    at      TEXT NOT NULL,
    data    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS run_usage_run ON run_usage(run_id, seq);
"#;

/// What a version mismatch throws away. `agent_status` is not in here on
/// purpose: it is an observation log, and the runs it annotates being rebuilt
/// is no reason to forget what the agents were doing.
const DROP_ALL: &str = r#"
DROP TABLE IF EXISTS run_usage;
DROP TABLE IF EXISTS agent_sessions;
DROP TABLE IF EXISTS task_entries;
DROP TABLE IF EXISTS runs;
DROP TABLE IF EXISTS tasks;
"#;

pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
    name: String,
}

// The `adapter` field names the kind of adapter, not this instance: an error
// saying "sqlite" is what tells a reader which engine failed, whatever name a
// second sqlite database happens to be registered under.
fn adapter_err(e: impl std::fmt::Display) -> FactoryError {
    FactoryError::adapter("sqlite", e.to_string())
}

/// `agent_status` rows, by a query that takes one time as `?1`.
fn status_rows(conn: &Connection, sql: &str, at: &str) -> Result<Vec<StatusChange>> {
    let mut stmt = conn.prepare(sql).map_err(adapter_err)?;
    let rows = stmt
        .query_map(params![at], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .map_err(adapter_err)?;
    let mut out = Vec::new();
    for row in rows {
        let (subject, scope, agent, status, at) = row.map_err(adapter_err)?;
        out.push(StatusChange {
            subject,
            scope,
            agent,
            status: RuntimeStatus::parse(&status),
            at: parse_time(&at)?,
        });
    }
    Ok(out)
}

/// The database holds every instruction, result and agent token, so no other
/// account on the machine may read it. SQLite would create it by the umask,
/// which on most systems lets everyone read. It gives its `-wal` and `-shm` the
/// database's own mode, but only as it creates them, so ones left open by an
/// older daemon are tightened here too.
///
/// An existing database is never opened here: closing it again would drop the
/// locks SQLite holds on it in this process.
#[cfg(unix)]
fn keep_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        done => drop(done?),
    }
    for suffix in ["", "-wal", "-shm"] {
        let mut file = path.as_os_str().to_owned();
        file.push(suffix);
        match std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            done => done?,
        }
    }
    Ok(())
}

impl SqliteStore {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_named(path, "sqlite")
    }

    pub fn in_memory() -> Result<Self> {
        Self::in_memory_named("sqlite")
    }

    /// A second sqlite database, registered under a name of its own so a
    /// scope can be routed to it while another scope keeps the default one.
    pub fn open_named(path: &Path, name: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(adapter_err)?;
        }
        #[cfg(unix)]
        keep_private(path).map_err(adapter_err)?;
        let conn = Connection::open(path).map_err(adapter_err)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .map_err(adapter_err)?;
        Self::prepare(&conn, Some(path))?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            name: name.to_string(),
        })
    }

    pub fn in_memory_named(name: &str) -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(adapter_err)?;
        Self::prepare(&conn, None)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            name: name.to_string(),
        })
    }

    fn prepare(conn: &Connection, path: Option<&Path>) -> Result<()> {
        let found: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(adapter_err)?;

        let empty: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'tasks'",
                [],
                |r| r.get(0),
            )
            .map_err(adapter_err)?;

        if empty == 0 {
            // Nothing there yet; nothing to lose.
        } else if found != SCHEMA_VERSION {
            tracing::warn!(
                found,
                expected = SCHEMA_VERSION,
                database = %path.map(|p| p.display().to_string()).unwrap_or_else(|| ":memory:".into()),
                "this database was written by a different schema; dropping it and starting over"
            );
            conn.execute_batch(DROP_ALL).map_err(adapter_err)?;
        }

        conn.execute_batch(SCHEMA).map_err(adapter_err)?;
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS entries_slot_gaps ON task_entries(seq) WHERE {SLOT_GAP_ROWS}"
        ))
        .map_err(adapter_err)?;
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(adapter_err)?;
        Ok(())
    }

    /// Every call hops to the blocking pool; rusqlite is synchronous and a
    /// locked mutex must never be held across an await.
    async fn with_conn<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn.lock().map_err(|_| {
                FactoryError::adapter("sqlite", "connection mutex poisoned by an earlier panic")
            })?;
            f(&mut guard)
        })
        .await
        .map_err(|e| FactoryError::adapter("sqlite", format!("blocking task: {e}")))?
    }
}

fn decode<T: serde::de::DeserializeOwned>(json: String) -> Result<T> {
    serde_json::from_str(&json)
        .map_err(|e| FactoryError::adapter("sqlite", format!("stored row is not readable: {e}")))
}

fn write_task(conn: &Connection, task: &Task) -> Result<()> {
    let data = serde_json::to_string(task).map_err(adapter_err)?;
    conn.execute(
        "INSERT INTO tasks (id, status, scope, next_run_at, created_at, updated_at, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET
             status = excluded.status,
             scope = excluded.scope,
             next_run_at = excluded.next_run_at,
             updated_at = excluded.updated_at,
             data = excluded.data",
        params![
            task.id,
            task.status.as_str(),
            task.scope,
            task.next_run_at.map(|t| t.to_rfc3339()),
            task.created_at.to_rfc3339(),
            task.updated_at.to_rfc3339(),
            data,
        ],
    )
    .map_err(adapter_err)?;
    Ok(())
}

fn write_run(conn: &Connection, run: &Run) -> Result<()> {
    let data = serde_json::to_string(run).map_err(adapter_err)?;
    conn.execute(
        "INSERT INTO runs (id, task_id, attempt, status, started_at, ended_at, data)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET
             status = excluded.status,
             ended_at = excluded.ended_at,
             data = excluded.data",
        params![
            run.id,
            run.task_id,
            run.attempt,
            run.status.as_str(),
            run.started_at.to_rfc3339(),
            run.ended_at.map(|t| t.to_rfc3339()),
            data,
        ],
    )
    .map_err(adapter_err)?;
    Ok(())
}

/// `None` when this database is not the one holding the task -- true for any
/// scope whose tasks live in another engine, and not an error on its own.
fn read_task_opt(conn: &Connection, id: &str) -> Result<Option<Task>> {
    let json: Option<String> = conn
        .query_row("SELECT data FROM tasks WHERE id = ?1", params![id], |r| r.get(0))
        .optional()
        .map_err(adapter_err)?;
    json.map(decode).transpose()
}

fn read_task(conn: &Connection, id: &str) -> Result<Task> {
    read_task_opt(conn, id)?.ok_or_else(|| FactoryError::TaskNotFound(id.to_string()))
}

/// A timestamp written by this store and read back. A row we cannot parse is
/// a bug in us, not bad input, so it is an adapter error rather than a skip.
fn parse_time(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|t| t.with_timezone(&Utc))
        .map_err(|e| adapter_err(format!("unreadable timestamp {raw:?}: {e}")))
}

fn collect<T: serde::de::DeserializeOwned>(
    stmt: &mut rusqlite::Statement<'_>,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<T>> {
    let rows = stmt
        .query_map(args, |r| r.get::<_, String>(0))
        .map_err(adapter_err)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(decode(row.map_err(adapter_err)?)?);
    }
    Ok(out)
}

/// Runs that have not finished: standing agents' own (`#476`), or all others.
fn open_runs(conn: &Connection, direct: bool) -> Result<Vec<Run>> {
    let mut stmt = conn
        .prepare(
            "SELECT data FROM runs
             WHERE status NOT IN ('done', 'failed', 'cancelled')
             ORDER BY started_at ASC",
        )
        .map_err(adapter_err)?;
    let mut runs: Vec<Run> = collect(&mut stmt, params![])?;
    runs.retain(|run| run.is_direct() == direct);
    Ok(runs)
}

/// Runs that overlap a window, of the same two kinds.
fn runs_in(conn: &Connection, from: DateTime<Utc>, to: DateTime<Utc>, direct: bool) -> Result<Vec<Run>> {
    // A run overlaps the window if it started before the window ended and has
    // not finished before the window began. An open run has no `ended_at`, and
    // is still going by definition.
    let mut stmt = conn
        .prepare(
            "SELECT data FROM runs
             WHERE started_at <= ?2 AND (ended_at IS NULL OR ended_at >= ?1)
             ORDER BY started_at ASC",
        )
        .map_err(adapter_err)?;
    let mut runs: Vec<Run> = collect(&mut stmt, params![from.to_rfc3339(), to.to_rfc3339()])?;
    runs.retain(|run| run.is_direct() == direct);
    Ok(runs)
}

impl SqliteStore {
    /// Both ways a run begins: the row, its number and the task's mirror in one
    /// transaction.
    async fn start_run(&self, new: &NewRun, direct: Option<&DirectRun>) -> Result<Run> {
        let (new, direct) = (new.clone(), direct.cloned());
        self.with_conn(move |conn| {
            // Reserve the writer before reading the next attempt. A deferred
            // WAL read cannot upgrade while another owner's connection writes;
            // that fails immediately, even with a busy timeout, and strands a
            // released workflow node without a run. The run and task mirror
            // still commit atomically in the same transaction.
            let tx = conn
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(adapter_err)?;

            let attempt: u32 = tx
                .query_row(
                    "SELECT COALESCE(MAX(attempt), 0) + 1 FROM runs WHERE task_id = ?1",
                    params![new.task_id],
                    |r| r.get(0),
                )
                .map_err(adapter_err)?;

            let started_at = Utc::now();
            // A standing agent's own work is under way when it is written
            // down (`#476`); anything else still has to be handed over.
            let first = match &direct {
                Some(_) => RunStatus::Running,
                None => RunStatus::Dispatching,
            };
            let run = Run {
                id: uuid::Uuid::new_v4().to_string(),
                task_id: new.task_id.clone(),
                attempt,
                status: first,
                trigger: new.trigger,
                agent: new.agent.clone(),
                adapter: new.adapter.clone(),
                // Not known until the daemon has decided whether this run
                // gets one and, if so, made it -- which happens after the
                // run row exists, since the worktree is named after it.
                worktree_path: None,
                worktree_branch: None,
                runtime: new.runtime.clone(),
                session: None,
                last_session: None,
                token: Some(new.token.clone()),
                spent_token_sha256: None,
                // Set right after, in the same `update_run` call that
                // records `original_estimate`/`provider_account`, when this
                // is a `--continue` dispatch -- `create_run` itself has no
                // notion of a previous run.
                superseded_token_sha256s: Vec::new(),
                continued_from: None,
                workflow_round: 0,
                feedback: None,
                resume_context: None,
                resumed_session: None,
                original_estimate: None,
                estimate_origin: None,
                agent_estimate: None,
                estimate_asked: false,
                provider_account: None,
                re_estimate: None,
                result: None,
                routed_to: None,
                error: None,
                started_at,
                ended_at: None,
                // Never later than the start: a slot or a request is
                // always in the past by the time the row exists, and a
                // caller that names none was dispatched on the spot.
                queued_at: Some(new.queued_at.map_or(started_at, |q| q.min(started_at))),
                scheduled_for: new.scheduled_for,
                fail_kind: None,
                blocked_since: None,
                blocked_source: None,
                blocked_secs: 0,
                block_suspected_since: None,
                turn_ended_at: None,
                turn_end_reason: None,
                turn_ended_session_id: None,
                timeout_warned_at: None,
                cost_warned_at: None,
                required_steps: Vec::new(),
                artifacts: Vec::new(),
                usage: None,
                direct,
            };
            write_run(&tx, &run)?;

            // The task's mirror of where it stands, updated in the same breath
            // -- but only when this database is the one holding the task. A
            // scope can keep its tasks in another engine while every run still
            // lands in the local ledger, and then mirroring the task is that
            // other store's job, not ours.
            if let Some(mut task) = read_task_opt(&tx, &new.task_id)? {
                task.runs = attempt;
                task.status = first.as_task_status();
                task.last_run_at = Some(run.started_at);
                // A new attempt is newer than whatever failed or closed the
                // task before it (`#122`): neither mirror may outlive it.
                task.failure = None;
                task.closure = None;
                task.routed_to = None;
                // The wait, if there was one, is over: a run now exists
                // (`#179`).
                task.slot_wait = None;
                task.updated_at = Utc::now();
                write_task(&tx, &task)?;
            }

            tx.commit().map_err(adapter_err)?;
            Ok(run)
        })
        .await
    }
}

#[async_trait]
impl TaskStore for SqliteStore {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> String {
        if self.name == "sqlite" {
            "tasks, runs and journal in the instance's own sqlite database".into()
        } else {
            format!(
                "tasks, runs and journal in the instance's own sqlite database, registered as \"{}\"",
                self.name
            )
        }
    }

    async fn create(&self, task: &Task) -> Result<Task> {
        let task = task.clone();
        self.with_conn(move |conn| {
            write_task(conn, &task)?;
            Ok(task)
        })
        .await
    }

    async fn get(&self, id: &str) -> Result<Option<Task>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let row: Option<String> = conn
                .query_row("SELECT data FROM tasks WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .map_err(adapter_err)?;
            row.map(decode).transpose()
        })
        .await
    }

    async fn list(&self, filter: &TaskFilter) -> Result<Vec<Task>> {
        let filter = filter.clone();
        self.with_conn(move |conn| {
            let mut sql = String::from("SELECT data FROM tasks WHERE 1=1");
            let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
            if let Some(status) = filter.status {
                sql.push_str(" AND status = ?");
                args.push(Box::new(status.as_str().to_string()));
            }
            if let Some(scope) = &filter.scope {
                sql.push_str(" AND scope = ?");
                args.push(Box::new(scope.clone()));
            }
            if let Some(parent) = &filter.parent_task_id {
                sql.push_str(" AND json_extract(data, '$.parent_task_id') = ?");
                args.push(Box::new(parent.clone()));
            }
            sql.push_str(" ORDER BY created_at DESC");
            if let Some(limit) = filter.limit {
                sql.push_str(&format!(" LIMIT {limit}"));
            }
            let mut stmt = conn.prepare(&sql).map_err(adapter_err)?;
            let refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|b| b.as_ref()).collect();
            collect(&mut stmt, refs.as_slice())
        })
        .await
    }

    async fn update(&self, id: &str, patch: &TaskPatch) -> Result<Task> {
        let id = id.to_string();
        let patch = patch.clone();
        self.with_conn(move |conn| {
            let mut task = read_task(conn, &id)?;

            if let Some(v) = patch.title {
                task.title = v;
            }
            if let Some(v) = patch.instructions {
                task.instructions = v;
            }
            if let Some(v) = patch.status {
                task.status = v;
            }
            if patch.clear_schedule {
                task.schedule = None;
                task.next_run_at = None;
            }
            if let Some(v) = patch.schedule {
                task.schedule = Some(v);
            }
            if patch.clear_after {
                task.after = None;
                task.after_condition = None;
            }
            if let Some(v) = patch.after {
                task.after = Some(v);
            }
            if let Some(v) = patch.after_condition {
                task.after_condition = Some(v);
            }
            if let Some(v) = patch.estimate_origin {
                task.estimate_origin = Some(v);
            }
            if let Some(v) = patch.estimate_seconds {
                task.estimate_seconds = Some(v);
                task.estimate = Some(factory_core::task::Estimate::point(v));
            }
            if let Some(v) = patch.estimate {
                task.estimate_seconds = Some(v.time.expected);
                task.estimate = Some(v);
            }
            if let Some(v) = patch.scope {
                task.scope = v;
            }
            if let Some(v) = patch.agent {
                task.agent = v;
            }
            if let Some(v) = patch.runtime {
                task.runtime = v;
            }
            if patch.clear_ack_timeout {
                task.ack_timeout_seconds = None;
            }
            if let Some(v) = patch.ack_timeout_seconds {
                task.ack_timeout_seconds = Some(v);
            }
            if patch.clear_timeout {
                task.timeout_seconds = None;
            }
            if let Some(v) = patch.timeout_seconds {
                task.timeout_seconds = Some(v);
            }
            if patch.clear_blocked_timeout {
                task.blocked_timeout_seconds = None;
            }
            if let Some(v) = patch.blocked_timeout_seconds {
                task.blocked_timeout_seconds = Some(v);
            }
            if patch.clear_result {
                task.result = None;
            }
            if let Some(v) = patch.result {
                task.result = Some(v);
            }
            if patch.clear_routed_to {
                task.routed_to = None;
            }
            if let Some(v) = patch.routed_to {
                task.routed_to = Some(v);
            }
            if patch.clear_error {
                task.error = None;
            }
            if let Some(v) = patch.error {
                task.error = Some(v);
            }
            if let Some(v) = patch.runs {
                task.runs = v;
            }
            if let Some(v) = patch.last_run_at {
                task.last_run_at = Some(v);
            }
            if let Some(v) = patch.next_run_at {
                task.next_run_at = Some(v);
            }
            if let Some(v) = patch.labels {
                task.labels = v;
            }
            if patch.clear_retry {
                task.retry = None;
            }
            if let Some(v) = patch.retry {
                task.retry = Some(v);
            }
            if let Some(v) = patch.knowledge_hints {
                task.knowledge_hints = v;
            }
            if patch.clear_pending_retry {
                task.pending_retry = None;
            }
            if let Some(v) = patch.pending_retry {
                task.pending_retry = Some(v);
            }
            if let Some(v) = patch.schedule_paused {
                task.schedule_paused = v;
            }
            if patch.clear_category {
                task.category = None;
            }
            if let Some(v) = patch.category {
                task.category = Some(v);
            }
            if let Some(v) = patch.intake {
                task.intake = Some(v);
            }
            if patch.clear_failure {
                task.failure = None;
            }
            if let Some(v) = patch.failure {
                task.failure = Some(v);
            }
            if patch.clear_closure {
                task.closure = None;
            }
            if let Some(v) = patch.closure {
                task.closure = Some(v);
            }
            if patch.clear_slot_wait {
                task.slot_wait = None;
            }
            if let Some(v) = patch.slot_wait {
                task.slot_wait = Some(v);
            }
            if patch.clear_deliver {
                task.deliver = None;
            }
            if let Some(v) = patch.deliver {
                task.deliver = Some(v);
            }
            if let Some(v) = patch.direct {
                task.direct = Some(v);
            }
            task.updated_at = Utc::now();

            write_task(conn, &task)?;
            Ok(task)
        })
        .await
    }

    async fn delete(&self, id: &str) -> Result<bool> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            conn.execute("DELETE FROM task_entries WHERE task_id = ?1", params![id])
                .map_err(adapter_err)?;
            conn.execute("DELETE FROM runs WHERE task_id = ?1", params![id])
                .map_err(adapter_err)?;
            let n = conn
                .execute("DELETE FROM tasks WHERE id = ?1", params![id])
                .map_err(adapter_err)?;
            Ok(n > 0)
        })
        .await
    }

    async fn create_run(&self, new: &NewRun) -> Result<Run> {
        self.start_run(new, None).await
    }

    async fn create_direct_run(&self, new: &NewRun, direct: &DirectRun) -> Result<Run> {
        self.start_run(new, Some(direct)).await
    }

    async fn get_run(&self, id: &str) -> Result<Option<Run>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let row: Option<String> = conn
                .query_row("SELECT data FROM runs WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .map_err(adapter_err)?;
            row.map(decode).transpose()
        })
        .await
    }

    async fn update_run(&self, id: &str, patch: &RunPatch) -> Result<Run> {
        let id = id.to_string();
        let patch = patch.clone();
        self.with_conn(move |conn| {
            let json: Option<String> = conn
                .query_row("SELECT data FROM runs WHERE id = ?1", params![id], |r| r.get(0))
                .optional()
                .map_err(adapter_err)?;
            let mut run: Run = decode(
                json.ok_or_else(|| FactoryError::TaskNotFound(format!("run {id}")))?,
            )?;

            if let Some(v) = patch.status {
                run.status = v;
            }
            if patch.clear_session {
                run.session = None;
            }
            if let Some(v) = patch.session {
                run.session = Some(v.clone());
                run.last_session = Some(v);
            }
            if let Some(v) = patch.last_session {
                run.last_session = Some(v);
            }
            if let Some(v) = patch.original_estimate {
                run.original_estimate = Some(v);
            }
            if let Some(v) = patch.estimate_origin {
                run.estimate_origin = Some(v);
            }
            if let Some(v) = patch.agent_estimate {
                run.agent_estimate = Some(v);
            }
            if let Some(v) = patch.estimate_asked {
                run.estimate_asked = v;
            }
            if let Some(v) = patch.provider_account {
                run.provider_account = Some(v);
            }
            if let Some(v) = patch.re_estimate {
                run.re_estimate = Some(v);
            }
            if let Some(v) = patch.result {
                run.result = Some(v);
            }
            if patch.clear_routed_to {
                run.routed_to = None;
            }
            if let Some(v) = patch.routed_to {
                run.routed_to = Some(v);
            }
            if let Some(v) = patch.error {
                run.error = Some(v);
            }
            if patch.clear_token {
                run.token = None;
            }
            if let Some(v) = patch.spent_token_sha256 {
                run.spent_token_sha256 = Some(v);
            }
            if !patch.superseded_token_sha256s.is_empty() {
                run.superseded_token_sha256s = patch.superseded_token_sha256s;
            }
            if let Some(v) = patch.continued_from {
                run.continued_from = Some(v);
            }
            if patch.clear_resumed_session {
                run.resumed_session = None;
            }
            if let Some(v) = patch.resumed_session {
                run.resumed_session = Some(v);
            }
            if let Some(v) = patch.workflow_round {
                run.workflow_round = v;
            }
            if let Some(v) = patch.feedback {
                run.feedback = Some(v);
            }
            if let Some(v) = patch.resume_context {
                run.resume_context = Some(v);
            }
            if let Some(v) = patch.ended_at {
                run.ended_at = Some(v);
            }
            if patch.clear_blocked {
                // The block that ends here is added to the run's total
                // waiting time, so the run timeout does not count it.
                if let Some(since) = run.blocked_since {
                    run.blocked_secs += (Utc::now() - since).num_seconds().max(0) as u64;
                }
                run.blocked_since = None;
                run.blocked_source = None;
            }
            if let Some(v) = patch.blocked_since {
                run.blocked_since = Some(v);
            }
            if let Some(v) = patch.blocked_source {
                run.blocked_source = Some(v);
            }
            if patch.clear_block_suspicion {
                run.block_suspected_since = None;
            }
            if let Some(v) = patch.block_suspected_since {
                run.block_suspected_since = Some(v);
            }
            if patch.clear_turn_ended {
                run.turn_ended_at = None;
                run.turn_end_reason = None;
            }
            if let Some(v) = patch.turn_ended_at {
                run.turn_ended_at = Some(v);
            }
            if let Some(v) = patch.turn_end_reason {
                run.turn_end_reason = Some(v);
            }
            if let Some(v) = patch.turn_ended_session_id {
                run.turn_ended_session_id = Some(v);
            }
            if let Some(v) = patch.timeout_warned_at {
                run.timeout_warned_at = Some(v);
            }
            if let Some(v) = patch.cost_warned_at {
                run.cost_warned_at = Some(v);
            }
            // A run that reached a terminal state is over, whether or not the
            // caller remembered to say when.
            if run.status.is_terminal() && run.ended_at.is_none() {
                run.ended_at = Some(Utc::now());
            }
            if let Some(v) = patch.worktree_path {
                run.worktree_path = Some(v);
            }
            if let Some(v) = patch.worktree_branch {
                run.worktree_branch = Some(v);
            }
            if let Some(v) = patch.fail_kind {
                run.fail_kind = Some(v);
            }
            if let Some(v) = patch.required_steps {
                run.required_steps = v;
            }
            if let Some(v) = patch.artifacts {
                run.artifacts = v;
            }
            if let Some(v) = patch.usage {
                run.usage = Some(v);
            }
            if let Some(v) = patch.direct {
                run.direct = Some(v);
            }

            write_run(conn, &run)?;
            Ok(run)
        })
        .await
    }

    async fn runs(&self, task_id: &str, limit: u32) -> Result<Vec<Run>> {
        let task_id = task_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data FROM runs WHERE task_id = ?1 ORDER BY attempt DESC LIMIT ?2",
                )
                .map_err(adapter_err)?;
            collect(&mut stmt, params![task_id, limit])
        })
        .await
    }

    async fn active_run(&self, task_id: &str) -> Result<Option<Run>> {
        let task_id = task_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data FROM runs
                     WHERE task_id = ?1 AND status NOT IN ('done', 'failed', 'cancelled')
                     ORDER BY attempt DESC LIMIT 1",
                )
                .map_err(adapter_err)?;
            Ok(collect::<Run>(&mut stmt, params![task_id])?.into_iter().next())
        })
        .await
    }

    async fn active_runs(&self) -> Result<Vec<Run>> {
        self.with_conn(|conn| open_runs(conn, false)).await
    }

    async fn open_direct_runs(&self) -> Result<Vec<Run>> {
        self.with_conn(|conn| open_runs(conn, true)).await
    }

    async fn put_agent(&self, agent: &AgentSession) -> Result<()> {
        let agent = agent.clone();
        self.with_conn(move |conn| {
            let data = serde_json::to_string(&agent).map_err(adapter_err)?;
            conn.execute(
                "INSERT INTO agent_sessions (id, scope, name, state, data)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                     state = excluded.state,
                     data = excluded.data",
                params![agent.id, agent.scope, agent.name, agent.state.as_str(), data],
            )
            .map_err(adapter_err)?;
            Ok(())
        })
        .await
    }

    async fn get_agent(&self, id: &str) -> Result<Option<AgentSession>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let row: Option<String> = conn
                .query_row(
                    "SELECT data FROM agent_sessions WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(adapter_err)?;
            row.map(decode).transpose()
        })
        .await
    }

    async fn agents(&self) -> Result<Vec<AgentSession>> {
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare("SELECT data FROM agent_sessions ORDER BY scope, name")
                .map_err(adapter_err)?;
            collect(&mut stmt, params![])
        })
        .await
    }

    async fn delete_agent(&self, id: &str) -> Result<bool> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let n = conn
                .execute("DELETE FROM agent_sessions WHERE id = ?1", params![id])
                .map_err(adapter_err)?;
            Ok(n > 0)
        })
        .await
    }

    async fn append_entry(&self, task_id: &str, entry: &TaskEntry) -> Result<()> {
        let task_id = task_id.to_string();
        let entry = entry.clone();
        self.with_conn(move |conn| {
            let data = serde_json::to_string(&entry).map_err(adapter_err)?;
            conn.execute(
                "INSERT INTO task_entries (task_id, run_id, at, data) VALUES (?1, ?2, ?3, ?4)",
                params![task_id, entry.run_id, entry.at.to_rfc3339(), data],
            )
            .map_err(adapter_err)?;
            Ok(())
        })
        .await
    }

    async fn entries(&self, task_id: &str, limit: u32) -> Result<Vec<TaskEntry>> {
        let task_id = task_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data FROM (
                         SELECT seq, data FROM task_entries WHERE task_id = ?1
                         ORDER BY seq DESC LIMIT ?2
                     ) ORDER BY seq ASC",
                )
                .map_err(adapter_err)?;
            collect(&mut stmt, params![task_id, limit])
        })
        .await
    }

    async fn task_own_entries(&self, task_id: &str, limit: u32) -> Result<Vec<TaskEntry>> {
        let task_id = task_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data FROM (
                         SELECT seq, data FROM task_entries WHERE task_id = ?1 AND run_id IS NULL
                         ORDER BY seq DESC LIMIT ?2
                     ) ORDER BY seq ASC",
                )
                .map_err(adapter_err)?;
            collect(&mut stmt, params![task_id, limit])
        })
        .await
    }

    async fn run_entries(&self, run_id: &str, limit: u32) -> Result<Vec<TaskEntry>> {
        let run_id = run_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data FROM (
                         SELECT seq, data FROM task_entries WHERE run_id = ?1
                         ORDER BY seq DESC LIMIT ?2
                     ) ORDER BY seq ASC",
                )
                .map_err(adapter_err)?;
            collect(&mut stmt, params![run_id, limit])
        })
        .await
    }

    async fn entries_of_kinds(
        &self,
        kinds: &[&str],
        since: DateTime<Utc>,
    ) -> Result<Vec<(String, TaskEntry)>> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let kinds: Vec<String> = kinds.iter().map(|k| k.to_string()).collect();
        let since = since.to_rfc3339();
        self.with_conn(move |conn| {
            // The kind lives inside the JSON row, so it is matched there --
            // after the `at` index has narrowed the scan to the window.
            let marks: Vec<String> = (0..kinds.len()).map(|i| format!("?{}", i + 2)).collect();
            let sql = format!(
                "SELECT task_id, data FROM task_entries
                 WHERE at > ?1 AND json_extract(data, '$.kind') IN ({})
                 ORDER BY seq ASC",
                marks.join(", ")
            );
            let mut stmt = conn.prepare(&sql).map_err(adapter_err)?;
            let mut args: Vec<&dyn rusqlite::ToSql> = vec![&since];
            for kind in &kinds {
                args.push(kind);
            }
            let rows = stmt
                .query_map(args.as_slice(), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(adapter_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (task_id, data) = row.map_err(adapter_err)?;
                out.push((task_id, decode(data)?));
            }
            Ok(out)
        })
        .await
    }

    async fn slot_gap_entries(&self) -> Result<Vec<(String, TaskEntry)>> {
        self.with_conn(move |conn| {
            let sql = format!("SELECT task_id, data FROM task_entries WHERE {SLOT_GAP_ROWS} ORDER BY seq ASC");
            let mut stmt = conn.prepare(&sql).map_err(adapter_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(adapter_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (task_id, data) = row.map_err(adapter_err)?;
                out.push((task_id, decode(data)?));
            }
            Ok(out)
        })
        .await
    }

    /// Newest first, and no further than the first one that was kept.
    async fn last_kept_slot(&self, task_id: &str, on_time: chrono::Duration) -> Result<Option<DateTime<Utc>>> {
        let task_id = task_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare("SELECT data FROM runs WHERE task_id = ?1 AND status = 'done' ORDER BY attempt DESC")
                .map_err(adapter_err)?;
            let rows = stmt.query_map(params![task_id], |r| r.get::<_, String>(0)).map_err(adapter_err)?;
            for row in rows {
                let run: Run = decode(row.map_err(adapter_err)?)?;
                if let Some(slot) = factory_core::slot_gaps::last_kept_slot([&run], on_time) {
                    return Ok(Some(slot));
                }
            }
            Ok(None)
        })
        .await
    }

    async fn runs_between(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Run>> {
        self.with_conn(move |conn| runs_in(conn, from, to, false)).await
    }

    async fn direct_runs_between(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Run>> {
        self.with_conn(move |conn| runs_in(conn, from, to, true)).await
    }

    async fn append_usage(&self, snapshot: &UsageSnapshot) -> Result<()> {
        let data = serde_json::to_string(snapshot).map_err(adapter_err)?;
        let (run_id, task_id) = (snapshot.run_id.clone(), snapshot.task_id.clone());
        let (point, at) = (snapshot.point.as_str(), snapshot.at.to_rfc3339());
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO run_usage (run_id, task_id, point, at, data) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![run_id, task_id, point, at, data],
            )
            .map_err(adapter_err)?;
            Ok(())
        })
        .await
    }

    async fn usage_snapshots(&self, run_id: &str) -> Result<Vec<UsageSnapshot>> {
        let run_id = run_id.to_string();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare("SELECT data FROM run_usage WHERE run_id = ?1 ORDER BY seq ASC")
                .map_err(adapter_err)?;
            collect(&mut stmt, params![run_id])
        })
        .await
    }

    async fn runs_that_read(&self, conversation: &str, since: Option<DateTime<Utc>>) -> Result<Vec<String>> {
        // As serde writes it into `data`. `at` first: it spares reading the
        // document of every snapshot that is too old to matter.
        let named = format!("\"session_id\":{}", serde_json::to_string(conversation).map_err(adapter_err)?);
        let since = since.map(|at| at.to_rfc3339()).unwrap_or_default();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare("SELECT run_id FROM run_usage WHERE at >= ?1 AND instr(data, ?2) > 0 GROUP BY run_id ORDER BY MIN(seq)")
                .map_err(adapter_err)?;
            let ids = stmt.query_map(params![since, named], |row| row.get(0)).map_err(adapter_err)?;
            ids.collect::<std::result::Result<Vec<String>, _>>().map_err(adapter_err)
        })
        .await
    }

    async fn append_status(&self, change: &StatusChange) -> Result<()> {
        let (subject, scope, agent) = (
            change.subject.clone(),
            change.scope.clone(),
            change.agent.clone(),
        );
        let (status, at) = (change.status.as_str(), change.at.to_rfc3339());
        self.with_conn(move |conn| {
            conn.execute(
                "INSERT INTO agent_status (subject, scope, agent, status, at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![subject, scope, agent, status, at],
            )
            .map_err(adapter_err)?;
            Ok(())
        })
        .await
    }

    async fn status_changes(&self, since: DateTime<Utc>) -> Result<Vec<StatusChange>> {
        let since = since.to_rfc3339();
        self.with_conn(move |conn| {
            status_rows(
                conn,
                "SELECT subject, scope, agent, status, at FROM agent_status
                 WHERE at >= ?1 ORDER BY seq ASC",
                &since,
            )
        })
        .await
    }

    async fn standing_status_before(&self, at: DateTime<Utc>) -> Result<Vec<StatusChange>> {
        let at = at.to_rfc3339();
        self.with_conn(move |conn| {
            status_rows(
                conn,
                "SELECT subject, scope, agent, status, at FROM agent_status
                 WHERE seq IN (
                     SELECT MAX(seq) FROM agent_status
                     WHERE at < ?1 AND subject NOT LIKE 'run:%'
                     GROUP BY subject
                 )
                 ORDER BY seq ASC",
                &at,
            )
        })
        .await
    }

    async fn status_origin(&self) -> Result<Option<DateTime<Utc>>> {
        self.with_conn(move |conn| {
            let raw: Option<String> = conn
                .query_row("SELECT at FROM agent_status ORDER BY seq ASC LIMIT 1", [], |r| r.get(0))
                .optional()
                .map_err(adapter_err)?;
            raw.map(|at| parse_time(&at)).transpose()
        })
        .await
    }

    async fn due(&self, now: DateTime<Utc>) -> Result<Vec<Task>> {
        let now = now.to_rfc3339();
        self.with_conn(move |conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT data FROM tasks
                     WHERE next_run_at IS NOT NULL AND next_run_at <= ?1 AND status IN ('pending', 'blocked')
                     ORDER BY next_run_at ASC",
                )
                .map_err(adapter_err)?;
            // A scheduled task blocked by a failure keeps firing (`#122`):
            // its schedule is still the intent, and the next run that
            // succeeds clears the block. One blocked on a question has an
            // active run and is not due -- `failure` is only ever set on a
            // task whose newest run has ended. It lives only in the JSON
            // row, like `schedule_paused` below, so it is sorted out after
            // decoding.
            // `schedule_paused` lives only in the JSON row -- no column, so
            // no schema change, and a schema change here drops the whole
            // database (see the module comment). Due tasks are a handful
            // per tick, so passing over the paused ones after decoding
            // costs nothing.
            let mut due: Vec<Task> = collect(&mut stmt, params![now])?;
            due.retain(|t| !t.schedule_paused && t.fires());
            Ok(due)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::run::{BlockSource, Trigger};
    use factory_core::task::TaskStatus;

    #[cfg(unix)]
    #[test]
    fn no_other_account_can_read_the_database() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("factory-store-{}", uuid::Uuid::new_v4()));
        let path = dir.join("factory.sqlite");
        let modes = || -> Vec<(String, u32)> {
            let mut files: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|f| f.unwrap())
                .map(|f| (f.file_name().into_string().unwrap(), f.metadata().unwrap().permissions().mode() & 0o777))
                .collect();
            files.sort();
            files
        };
        let private: Vec<_> = ["factory.sqlite", "factory.sqlite-shm", "factory.sqlite-wal"]
            .map(|f| (f.to_string(), 0o600))
            .into();

        let new = SqliteStore::open(&path).unwrap();
        assert_eq!(modes(), private, "a new database");

        // What an older daemon left behind, `-wal` and `-shm` still there.
        for (file, _) in modes() {
            std::fs::set_permissions(dir.join(file), std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let again = SqliteStore::open(&path).unwrap();
        assert_eq!(modes(), private, "an older daemon's database");
        drop((new, again));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn sample_task(id: &str) -> Task {
        let now = Utc::now();
        Task {
            estimate_origin: None,
            after: None,
            after_condition: None,
            id: id.to_string(),
            title: "a title".into(),
            instructions: "do the thing".into(),
            scope: "demo".into(),
            agent: "assistant".into(),
            runtime: "shell".into(),
            status: TaskStatus::Pending,
            schedule: None,
            estimate_seconds: None,
            estimate: None,
            result: None,
            routed_to: None,
            error: None,
            runs: 0,
            ack_timeout_seconds: None,
            timeout_seconds: None,
            blocked_timeout_seconds: None,
            labels: Default::default(),
            created_at: now,
            updated_at: now,
            last_run_at: None,
            next_run_at: None,
            worktree: false,
            knowledge_hints: false,
            workflow_origin: None,
            parent_task_id: None,
            decomposition_part: None,
            depends_on: Vec::new(),
            bench_origin: None,
            retry: None,
            pending_retry: None,
            schedule_paused: false,
            category: None,
            intake: None,
            failure: None,
            closure: None,
            slot_wait: None,
            deliver: None,
            direct: None,
            created_from: None,
        }
    }

    fn sample_new_run(task_id: &str) -> NewRun {
        NewRun {
            task_id: task_id.to_string(),
            trigger: Trigger::Manual,
            agent: "assistant".into(),
            adapter: "shell".into(),
            runtime: "shell".into(),
            token: "tok".into(),
            queued_at: None,
            scheduled_for: None,
        }
    }

    // A standing agent idle for days has one row, days old, and that row is
    // what says it is up. Only the newest one before the cut, and never a
    // run's (#331).
    #[tokio::test]
    async fn the_newest_standing_change_before_a_time_is_found_however_old() {
        let store = SqliteStore::in_memory().unwrap();
        let cut = Utc::now();
        let change = |subject: &str, status, days_ago: i64| StatusChange {
            subject: subject.into(),
            scope: "demo".into(),
            agent: "w".into(),
            status,
            at: cut - chrono::Duration::days(days_ago),
        };
        for c in [
            change("demo/w", RuntimeStatus::Working, 9),
            change("demo/w", RuntimeStatus::Idle, 8),
            change("run:r1", RuntimeStatus::Working, 7),
            change("demo/w#2", RuntimeStatus::Gone, 3),
            change("demo/w", RuntimeStatus::Working, -1),
        ] {
            store.append_status(&c).await.unwrap();
        }
        let before = store.standing_status_before(cut).await.unwrap();
        let found: Vec<_> = before.iter().map(|c| (c.subject.as_str(), c.status)).collect();
        assert_eq!(found, [("demo/w", RuntimeStatus::Idle), ("demo/w#2", RuntimeStatus::Gone)]);
        assert_eq!(before[0].at, cut - chrono::Duration::days(8));
    }

    // The regression guard: a task this database actually holds must still
    // get its mirror updated exactly as before, whatever else `create_run`
    // now tolerates.
    #[tokio::test]
    async fn a_run_for_a_task_the_store_holds_still_bumps_its_mirror() {
        let store = SqliteStore::in_memory().unwrap();
        let task = sample_task("t1");
        store.create(&task).await.unwrap();

        let run = store.create_run(&sample_new_run("t1")).await.unwrap();
        assert_eq!(run.attempt, 1);

        let mirrored = store.get("t1").await.unwrap().unwrap();
        assert_eq!(mirrored.runs, 1);
        assert_eq!(mirrored.status, TaskStatus::Dispatching);
        assert_eq!(mirrored.last_run_at, Some(run.started_at));
    }

    #[tokio::test]
    async fn tasks_can_be_queried_by_their_real_parent_relation() {
        let store = SqliteStore::in_memory().unwrap();
        let mut child = sample_task("child");
        child.parent_task_id = Some("parent".into());
        store.create(&sample_task("parent")).await.unwrap();
        store.create(&child).await.unwrap();

        let found = store
            .list(&TaskFilter { parent_task_id: Some("parent".into()), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(found.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), vec!["child"]);
    }

    // A scope's tasks can live in another engine entirely; the run still
    // belongs in this local ledger, and there is no row here to mirror it onto.
    #[tokio::test]
    async fn a_run_can_be_created_for_a_task_this_database_does_not_hold() {
        let store = SqliteStore::in_memory().unwrap();

        let run = store.create_run(&sample_new_run("elsewhere-1")).await.unwrap();
        assert_eq!(run.attempt, 1);
        assert_eq!(run.task_id, "elsewhere-1");

        // Nothing was ever written to the tasks table for it.
        assert!(store.get("elsewhere-1").await.unwrap().is_none());
        assert!(store.list(&TaskFilter::default()).await.unwrap().is_empty());
    }

    // The attempt counter is read from the runs table, not the task row, so it
    // still climbs correctly when there is no task row to read.
    #[tokio::test]
    async fn a_second_run_for_a_task_the_store_does_not_hold_gets_attempt_two() {
        let store = SqliteStore::in_memory().unwrap();

        let first = store.create_run(&sample_new_run("elsewhere-2")).await.unwrap();
        let second = store.create_run(&sample_new_run("elsewhere-2")).await.unwrap();

        assert_eq!(first.attempt, 1);
        assert_eq!(second.attempt, 2);
    }

    // Two sqlite databases can be registered side by side under different
    // names -- proof that the routing a multi-store instance depends on
    // actually works, not just that the type signature allows it.
    #[tokio::test]
    async fn two_in_memory_named_stores_report_different_names_and_do_not_see_each_others_tasks() {
        let a = SqliteStore::in_memory_named("a").unwrap();
        let b = SqliteStore::in_memory_named("b").unwrap();
        assert_eq!(a.name(), "a");
        assert_eq!(b.name(), "b");

        a.create(&sample_task("only-in-a")).await.unwrap();

        assert!(a.get("only-in-a").await.unwrap().is_some());
        assert!(b.get("only-in-a").await.unwrap().is_none());
    }

    /// `Run` is kept as JSON in a `data` column with nothing lifted out for
    /// the three new fields, so nothing here needed a schema change -- this
    /// pins down that the round trip actually holds, not just that it ought
    /// to.
    #[tokio::test]
    async fn a_cleared_block_is_added_to_the_runs_waiting_time() {
        let store = SqliteStore::in_memory().unwrap();
        store.create(&sample_task("t1")).await.unwrap();
        let run = store
            .create_run(&NewRun {
                task_id: "t1".into(),
                trigger: Trigger::Manual,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "herdr".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        assert_eq!(run.blocked_secs, 0);
        let block = |since| RunPatch {
            status: Some(RunStatus::Blocked),
            blocked_since: Some(since),
            blocked_source: Some(BlockSource::Agent),
            ..Default::default()
        };
        let unblock = RunPatch { status: Some(RunStatus::Running), clear_blocked: true, ..Default::default() };

        store.update_run(&run.id, &block(Utc::now() - chrono::Duration::hours(2))).await.unwrap();
        let first = store.update_run(&run.id, &unblock).await.unwrap();
        assert!((7200..7260).contains(&first.blocked_secs), "{}", first.blocked_secs);

        // A second block adds to the first; clearing with no block open adds nothing.
        store.update_run(&run.id, &block(Utc::now() - chrono::Duration::minutes(10))).await.unwrap();
        store.update_run(&run.id, &unblock).await.unwrap();
        let second = store.update_run(&run.id, &unblock).await.unwrap();
        assert!((7800..7860).contains(&second.blocked_secs), "{}", second.blocked_secs);
    }

    #[tokio::test]
    async fn a_runs_block_state_round_trips_through_sqlite() {
        let store = SqliteStore::in_memory().unwrap();
        store.create(&sample_task("t1")).await.unwrap();
        let run = store
            .create_run(&NewRun {
                task_id: "t1".into(),
                trigger: Trigger::Manual,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "herdr".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        assert!(run.blocked_since.is_none(), "a fresh run starts with no block at all");

        let since = Utc::now();
        store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Blocked),
                    blocked_since: Some(since),
                    blocked_source: Some(BlockSource::Runtime),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let reloaded = store.get_run(&run.id).await.unwrap().unwrap();
        assert_eq!(reloaded.status, RunStatus::Blocked);
        assert_eq!(reloaded.blocked_source, Some(BlockSource::Runtime));
        assert_eq!(reloaded.blocked_since, Some(since));

        let cleared = store
            .update_run(
                &run.id,
                &RunPatch {
                    clear_blocked: true,
                    block_suspected_since: Some(since),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(cleared.blocked_since.is_none(), "clear_blocked drops the timestamp");
        assert!(cleared.blocked_source.is_none(), "clear_blocked drops the source too");
        assert_eq!(cleared.block_suspected_since, Some(since), "a suspicion is a separate field");

        let unsuspected = store
            .update_run(
                &run.id,
                &RunPatch {
                    clear_block_suspicion: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(unsuspected.block_suspected_since.is_none());
    }

    #[tokio::test]
    async fn a_tasks_blocked_timeout_override_round_trips_and_clears() {
        let store = SqliteStore::in_memory().unwrap();
        store.create(&sample_task("t1")).await.unwrap();

        let with_override = store
            .update(
                "t1",
                &TaskPatch {
                    blocked_timeout_seconds: Some(7200),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(with_override.blocked_timeout_seconds, Some(7200));

        let reloaded = store.get("t1").await.unwrap().unwrap();
        assert_eq!(reloaded.blocked_timeout_seconds, Some(7200));

        let cleared = store
            .update(
                "t1",
                &TaskPatch {
                    clear_blocked_timeout: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(cleared.blocked_timeout_seconds.is_none());
    }

    #[tokio::test]
    async fn a_tasks_estimate_round_trips_and_cannot_be_cleared() {
        let store = SqliteStore::in_memory().unwrap();
        store.create(&sample_task("t1")).await.unwrap();

        let estimated = store
            .update(
                "t1",
                &TaskPatch {
                    estimate_seconds: Some(900),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(estimated.estimate_seconds, Some(900));
        assert_eq!(estimated.estimate, Some(factory_core::task::Estimate::point(900)));
        assert_eq!(
            store.get("t1").await.unwrap().unwrap().estimate_seconds,
            Some(900)
        );

        let range = factory_core::task::Estimate {
            time: factory_core::task::TimeEstimateRange { low: 600, expected: 1200, high: 1800 },
            cost: Some(factory_core::task::CostEstimateRange { low: 1.0, expected: 2.0, high: 4.0 }),
        };
        let estimated = store
            .update("t1", &TaskPatch { estimate: Some(range.clone()), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(estimated.estimate_seconds, Some(1200));
        assert_eq!(estimated.estimate, Some(range));

        // Every task has an estimate (#476): an older client that sends the
        // clearing field changes nothing.
        let kept = store
            .update("t1", &TaskPatch { clear_estimate: true, ..Default::default() })
            .await
            .unwrap();
        assert_eq!(kept.estimate_seconds, Some(1200));

        // Where a value came from is kept with it, on the task and the run.
        let origin = factory_core::task::EstimateOrigin::given(true);
        store
            .update("t1", &TaskPatch { estimate_origin: Some(origin.clone()), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(store.get("t1").await.unwrap().unwrap().estimate_origin, Some(origin.clone()));
        let run = store.create_run(&sample_new_run("t1")).await.unwrap();
        let own = factory_core::task::Estimate::about(60);
        store
            .update_run(
                &run.id,
                &RunPatch {
                    estimate_origin: Some(origin.clone()),
                    agent_estimate: Some(own.clone()),
                    estimate_asked: Some(true),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let run = store.get_run(&run.id).await.unwrap().unwrap();
        assert_eq!((run.estimate_origin, run.agent_estimate, run.estimate_asked), (Some(origin), Some(own), true));
    }

    // The three operations facts ride in the JSON row, with no column of
    // their own -- this pins the round trip, and that a caller naming no
    // queue time gets the run's own start rather than nothing.
    #[tokio::test]
    async fn a_runs_queue_and_fail_facts_round_trip_through_sqlite() {
        use factory_core::run::FailKind;
        let store = SqliteStore::in_memory().unwrap();
        store.create(&sample_task("t1")).await.unwrap();

        let slot = Utc::now() - chrono::Duration::minutes(3);
        let run = store
            .create_run(&NewRun {
                trigger: Trigger::Schedule,
                queued_at: Some(slot),
                scheduled_for: Some(slot),
                ..sample_new_run("t1")
            })
            .await
            .unwrap();
        assert_eq!(run.queued_at, Some(slot));
        assert_eq!(run.scheduled_for, Some(slot));
        assert_eq!(run.fail_kind, None);

        store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Failed),
                    fail_kind: Some(FailKind::AckTimeout),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let reloaded = store.get_run(&run.id).await.unwrap().unwrap();
        assert_eq!(reloaded.queued_at, Some(slot));
        assert_eq!(reloaded.scheduled_for, Some(slot));
        assert_eq!(reloaded.fail_kind, Some(FailKind::AckTimeout));

        let manual = store.create_run(&sample_new_run("t1")).await.unwrap();
        assert_eq!(manual.queued_at, Some(manual.started_at), "no queue time named means dispatched on the spot");
        assert_eq!(manual.scheduled_for, None);

        let future = store
            .create_run(&NewRun {
                queued_at: Some(Utc::now() + chrono::Duration::hours(1)),
                ..sample_new_run("t1")
            })
            .await
            .unwrap();
        assert_eq!(future.queued_at, Some(future.started_at), "a queue wait is never negative");
    }

    #[tokio::test]
    async fn a_paused_schedule_is_not_due_and_round_trips() {
        let store = SqliteStore::in_memory().unwrap();
        let past = Utc::now() - chrono::Duration::minutes(1);
        for id in ["running", "paused"] {
            let mut task = sample_task(id);
            task.schedule = Some(factory_core::task::Schedule::Every { seconds: 60 });
            task.next_run_at = Some(past);
            store.create(&task).await.unwrap();
        }

        let paused = store
            .update("paused", &TaskPatch { schedule_paused: Some(true), ..Default::default() })
            .await
            .unwrap();
        assert!(paused.schedule_paused);
        assert!(paused.schedule.is_some(), "pausing keeps the schedule");
        assert_eq!(paused.next_run_at, Some(past), "and the slot it would have fired");
        assert!(store.get("paused").await.unwrap().unwrap().schedule_paused);

        let due: Vec<String> = store.due(Utc::now()).await.unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(due, vec!["running".to_string()]);

        let resumed = store
            .update("paused", &TaskPatch { schedule_paused: Some(false), ..Default::default() })
            .await
            .unwrap();
        assert!(!resumed.schedule_paused);
        assert_eq!(store.due(Utc::now()).await.unwrap().len(), 2);
    }

    /// `#122`: a scheduled task blocked by a failure keeps firing; one
    /// blocked on a question (it has a run) and a closed one do not. A new
    /// run clears the failure and any close record with it.
    #[tokio::test]
    async fn a_task_blocked_by_a_failure_is_due_and_a_new_run_clears_the_mirror() {
        let store = SqliteStore::in_memory().unwrap();
        let past = Utc::now() - chrono::Duration::minutes(1);
        for (id, status) in [
            ("failed", TaskStatus::Blocked),
            ("asking", TaskStatus::Blocked),
            ("closed", TaskStatus::Cancelled),
        ] {
            let mut task = sample_task(id);
            task.schedule = Some(factory_core::task::Schedule::Every { seconds: 60 });
            task.next_run_at = Some(past);
            task.status = status;
            store.create(&task).await.unwrap();
        }
        let failure = factory_core::task::TaskFailure {
            kind: Some(factory_core::run::FailKind::AgentFailed),
            run_id: Some("r0".into()),
            attempt: Some(1),
            at: Utc::now(),
        };
        let marked = store
            .update("failed", &TaskPatch { failure: Some(failure), ..Default::default() })
            .await
            .unwrap();
        assert!(marked.blocked_by_failure(), "the failure round-trips");
        let due: Vec<String> = store.due(Utc::now()).await.unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(due, vec!["failed".to_string()]);

        store
            .create_run(&NewRun {
                task_id: "failed".into(),
                trigger: Trigger::Schedule,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "herdr".into(),
                token: "t".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        let task = store.get("failed").await.unwrap().unwrap();
        assert_eq!(task.status, TaskStatus::Dispatching);
        assert!(task.failure.is_none(), "a new attempt is newer than the failure");
    }

    #[tokio::test]
    async fn usage_snapshots_are_kept_in_order_and_an_existing_database_gains_the_table() {
        use factory_core::usage::{SnapshotPoint, UsageSnapshot};
        let dir = std::env::temp_dir().join(format!("factory-sqlite-usage-{}", uuid::Uuid::new_v4()));
        let path = dir.join("f.sqlite");
        {
            let store = SqliteStore::open(&path).unwrap();
            store.create(&sample_task("t1")).await.unwrap();
        }
        // A database written before `run_usage` existed, at the same version.
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("DROP TABLE run_usage;").unwrap();
        }
        let store = SqliteStore::open(&path).unwrap();
        assert!(store.get("t1").await.unwrap().is_some(), "gaining a table drops nothing");

        let snap = |point, reason: &str| UsageSnapshot {
            run_id: "r1".into(),
            task_id: "t1".into(),
            point,
            at: Utc::now(),
            runtime: "herdr".into(),
            usage: None,
            unknown: Some(reason.into()),
        };
        store.append_usage(&snap(SnapshotPoint::Dispatch, "a")).await.unwrap();
        store.append_usage(&snap(SnapshotPoint::RunEnd, "b")).await.unwrap();
        store.append_usage(&UsageSnapshot { run_id: "r2".into(), ..snap(SnapshotPoint::Dispatch, "c") }).await.unwrap();
        let got = store.usage_snapshots("r1").await.unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].unknown.as_deref(), Some("a"));
        assert_eq!(got[1].point, SnapshotPoint::RunEnd);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn entries_of_kinds_reads_a_window_of_named_kinds_across_tasks() {
        let store = SqliteStore::in_memory().unwrap();
        let now = Utc::now();
        let at = |mins: i64, kind: &str| {
            let mut e = TaskEntry::new("daemon", kind, format!("{kind} {mins}m ago"));
            e.at = now - chrono::Duration::minutes(mins);
            e
        };
        store.append_entry("a", &at(120, "schedule_skipped")).await.unwrap();
        store.append_entry("a", &at(30, "schedule_skipped")).await.unwrap();
        store.append_entry("a", &at(20, "transcript")).await.unwrap();
        store.append_entry("b", &at(10, "answer")).await.unwrap();

        let found = store
            .entries_of_kinds(&["schedule_skipped", "answer"], now - chrono::Duration::hours(1))
            .await
            .unwrap();
        let seen: Vec<(String, String)> = found.into_iter().map(|(t, e)| (t, e.kind)).collect();
        assert_eq!(
            seen,
            vec![("a".to_string(), "schedule_skipped".to_string()), ("b".to_string(), "answer".to_string())],
            "only the named kinds, only inside the window, oldest first"
        );
        assert!(store.entries_of_kinds(&[], now - chrono::Duration::days(1)).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn slot_gaps_are_found_by_their_own_index_however_old_they_are() {
        use factory_core::slot_gaps::{SEEN_KIND, SKIPPED_KIND};
        let store = SqliteStore::in_memory().unwrap();
        let old = |kind: &str| TaskEntry { at: Utc::now() - chrono::Duration::days(400), ..TaskEntry::new("scheduler", kind, kind) };
        for (task, kind) in [("a", SKIPPED_KIND), ("a", "transcript"), ("b", SKIPPED_KIND), ("a", SEEN_KIND)] {
            store.append_entry(task, &old(kind)).await.unwrap();
        }
        let plan = store
            .with_conn(|conn| {
                // A row nobody can read must fail neither the index nor the query.
                conn.execute("INSERT INTO task_entries (task_id, at, data) VALUES ('a', '', 'not json')", []).map_err(adapter_err)?;
                conn.query_row(&format!("EXPLAIN QUERY PLAN SELECT data FROM task_entries WHERE {SLOT_GAP_ROWS} ORDER BY seq"), [], |r| r.get::<_, String>(3))
                    .map_err(adapter_err)
            })
            .await
            .unwrap();
        assert!(plan.contains("entries_slot_gaps"), "{plan}");
        let found: Vec<_> = store.slot_gap_entries().await.unwrap().into_iter().map(|(task, e)| (task, e.kind)).collect();
        assert_eq!(found, [("a".into(), SKIPPED_KIND.to_string()), ("b".into(), SKIPPED_KIND.into()), ("a".into(), SEEN_KIND.into())]);
    }

    #[tokio::test]
    async fn the_last_kept_slot_is_found_behind_any_number_of_runs_that_kept_none() {
        let store = SqliteStore::in_memory().unwrap();
        let on_time = chrono::Duration::seconds(120);
        let run = async |task: &str, late: i64, status| {
            let at = Utc::now();
            let new = NewRun { scheduled_for: Some(at - chrono::Duration::seconds(late)), ..sample_new_run(task) };
            let run = store.create_run(&new).await.unwrap();
            store.update_run(&run.id, &RunPatch { status: Some(status), ended_at: Some(at), ..Default::default() }).await.unwrap();
            new.scheduled_for.unwrap()
        };
        store.create(&sample_task("t")).await.unwrap();
        store.create(&sample_task("other")).await.unwrap();
        run("t", 5, RunStatus::Done).await;
        let kept = run("t", 5, RunStatus::Done).await;
        assert_eq!(store.last_kept_slot("t", on_time).await.unwrap(), Some(kept), "the newest of them");
        for _ in 0..20 {
            run("t", 5, RunStatus::Failed).await;
            run("t", 600, RunStatus::Done).await;
        }
        assert_eq!(store.last_kept_slot("t", on_time).await.unwrap(), Some(kept));
        assert_eq!(store.last_kept_slot("other", on_time).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_tasks_own_entries_are_not_crowded_out_by_its_runs() {
        let store = SqliteStore::in_memory().unwrap();
        store.append_entry("t", &TaskEntry::new("owner", "schedule_paused", "paused")).await.unwrap();
        for i in 0..300 {
            store.append_entry("t", &TaskEntry::new("agent", "progress", format!("line {i}")).in_run("r")).await.unwrap();
        }
        store.append_entry("t", &TaskEntry::new("owner", "schedule_resumed", "resumed")).await.unwrap();
        assert!(!store.entries("t", 200).await.unwrap().iter().any(|e| e.kind == "schedule_paused"), "the run's lines push it out");
        let own: Vec<String> = store.task_own_entries("t", 200).await.unwrap().into_iter().map(|e| e.kind).collect();
        assert_eq!(own, vec!["schedule_paused", "schedule_resumed"], "oldest first, no run's lines");
        assert_eq!(store.task_own_entries("t", 1).await.unwrap()[0].kind, "schedule_resumed", "the newest when limited");
    }

    #[tokio::test]
    async fn run_allocation_waits_for_an_independent_wal_writer_before_reading_its_attempt() {
        use std::time::Duration;
        struct Root(std::path::PathBuf);
        impl Drop for Root {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root =
            Root(std::env::temp_dir().join(format!("factory-run-writer-{}", uuid::Uuid::new_v4())));
        std::fs::create_dir_all(&root.0).unwrap();
        let database = root.0.join("tasks.sqlite");
        let store = Arc::new(SqliteStore::open(&database).unwrap());
        store.create(&sample_task("queued")).await.unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .busy_timeout(Duration::from_secs(2))
            .unwrap();
        let mut writer = Connection::open(&database).unwrap();
        writer.execute_batch("CREATE TABLE other_owner (id INTEGER PRIMARY KEY, value INTEGER); INSERT INTO other_owner VALUES (1, 0);").unwrap();
        let transaction = writer
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        transaction
            .execute("UPDATE other_owner SET value = 1 WHERE id = 1", [])
            .unwrap();
        let allocator = store.clone();
        let mut pending =
            tokio::spawn(async move { allocator.create_run(&sample_new_run("queued")).await });
        // Wait until the allocator has entered its own connection, not for an
        // arbitrary delay before the blocking worker has even been scheduled.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if pending.is_finished() || store.conn.try_lock().is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let early = tokio::time::timeout(Duration::from_millis(100), &mut pending).await;
        transaction.commit().unwrap();
        assert!(early.is_err(), "allocation must wait at its write reservation, not read a WAL snapshot then fail to upgrade: {early:?}");
        let run = pending.await.unwrap().unwrap();
        assert_eq!(run.attempt, 1);
        let task = store.get("queued").await.unwrap().unwrap();
        assert_eq!(task.runs, 1);
        assert_eq!(task.status, TaskStatus::Dispatching);
        assert_eq!(store.runs("queued", 10).await.unwrap().len(), 1);
        assert_eq!(
            writer
                .query_row::<i64, _, _>("SELECT value FROM other_owner WHERE id = 1", [], |row| row
                    .get(0))
                .unwrap(),
            1
        );
    }
}
