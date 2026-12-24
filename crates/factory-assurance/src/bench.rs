//! Bench runs: one per dataset@revision, the starts that added agents to it,
//! and the pure result aggregation that turns settled attempts into rows a
//! person can read.
//!
//! Everything here is a type or a pure function; what a start would add is
//! `bench_plan.rs`'s, and folding older runs together `bench_migration.rs`'s.
//! Starting, advancing, judging, cancelling and cleaning a run is
//! `factory-daemon`'s job (`src/bench/{store,engine}.rs`) -- it has the git
//! worktrees, the task store and the subprocesses this module never touches.
//!
//! **`config_hash` is a sha256 over harness, full arguments, and sandbox --
//! computed here, from the whole `args`, and never serialized itself.**
//! `ConfigSnapshot` carries only the hash and the same elided `flags`
//! `benchmark::Configuration` already shows; no argument value but the model
//! ever reaches a `BenchAttempt`, the same rule `benchmark.rs` lives by.

use crate::benchmark::{analyze_args, missing_fields};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub use crate::bench_plan::*;
pub use factory_kernel::BenchVerdict as Verdict;

/// What ties a task to the bench attempt that spawned it, following
/// `WorkflowOrigin`'s own shape. `#[serde(default)]` on `Task::bench_origin`
/// reads a task written before this field existed as `None`.
///
/// `base` and `reset` are the placement the attempt's workspace needs, decided by L5 when it creates the task and
/// carried on the origin so L4 can place the run without calling back up: the commit the worktree branches from, and a
/// command that runs in the fresh worktree before the agent starts. Both are absent in an origin written before they
/// existed (`#[serde(default)]`) and are not written when absent, so an old origin round-trips byte for byte.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BenchOrigin {
    pub bench_run_id: String,
    pub case_id: String,
    pub agent: String,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset: Option<String>,
}

// Only the benchmark owner interprets its legacy reference. L4 forwards it
// without depending on this type or gaining an accessor for its fields.
impl From<BenchOrigin> for factory_process::origin::OriginRef {
    fn from(origin: BenchOrigin) -> Self {
        serde_json::from_value(serde_json::to_value(&origin).expect("an origin serializes"))
            .expect("an opaque reference accepts plain JSON")
    }
}

impl TryFrom<&factory_process::origin::OriginRef> for BenchOrigin {
    type Error = serde_json::Error;
    fn try_from(reference: &factory_process::origin::OriginRef) -> Result<Self, Self::Error> {
        serde_json::from_value(serde_json::to_value(reference)?)
    }
}

/// The configuration tuple an attempt actually dispatched with, snapshotted
/// at the moment its task was created -- reusing `benchmark.rs`'s own
/// derivation so a bench result and the Configurations tab never disagree
/// about what a harness's `args` say. `flags` are already elided; the full
/// `args` behind `config_hash` never leave this snapshot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigSnapshot {
    pub harness: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub model_source: Option<String>,
    pub flags: Vec<String>,
    pub sandbox: String,
    pub missing: Vec<String>,
    pub config_hash: String,
}

/// sha256 over harness, the full (unelided) arguments, and sandbox. A `\0`
/// separator between every field keeps `("a", ["b"], "c")` from hashing the
/// same as `("ab", [], "c")` -- string concatenation alone cannot tell those
/// apart.
pub fn config_hash(harness: &str, full_args: &[String], sandbox: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(harness.as_bytes());
    hasher.update([0u8]);
    for arg in full_args {
        hasher.update(arg.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(sandbox.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Derive the snapshot an attempt dispatches with. `full_args` never leaves
/// this function except folded into `config_hash`.
pub fn derive_config(harness: &str, full_args: &[String], sandbox: &str) -> ConfigSnapshot {
    let (model, flags) = analyze_args(full_args);
    let model_source = model.as_ref().map(|_| "args".to_string());
    let missing = missing_fields(&model);
    let hash = config_hash(harness, full_args, sandbox);
    ConfigSnapshot {
        harness: harness.to_string(),
        model,
        model_source,
        flags,
        sandbox: sandbox.to_string(),
        missing,
        config_hash: hash,
    }
}

/// A label fit for a person: `claude-code · opus · --permission-mode …`, or
/// `claude-code · no model recorded` with no flags at all.
pub fn config_label(config: &ConfigSnapshot) -> String {
    let model = config
        .model
        .as_deref()
        .unwrap_or("harness default, not recorded");
    if config.flags.is_empty() {
        format!("{} · {}", config.harness, model)
    } else {
        format!(
            "{} · {} · {}",
            config.harness,
            model,
            config.flags.join(" ")
        )
    }
}

/// Why an attempt stays readable but is not in the results. Nothing is ever
/// deleted from a bench run: an attempt that should not count says so here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum LeftOut {
    /// It was never judged (`error`, `skipped` or `cancelled`) and attempt
    /// `by` ran in its place.
    Replaced { by: String },
    /// `bench compose` (#388, gone) left it out on purpose in run `by`.
    Excluded { by: String },
    /// It ran from another commit than the one its version is frozen at, or
    /// from one nobody recorded.
    OtherBase,
    /// It ran another text of its case than the one its version is frozen at.
    OtherCase,
}

impl LeftOut {
    pub fn describe(&self) -> &'static str {
        match self {
            Self::Replaced { .. } => "replaced by a later attempt",
            Self::Excluded { .. } => "left out on purpose",
            Self::OtherBase => "ran from another base commit",
            Self::OtherCase => "ran another text of the case",
        }
    }
}

/// One case × agent × attempt. Starts with its identity and the configuration
/// it was planned for; every other field fills in as the attempt actually
/// runs. `verdict` is the one thing this attempt is ever settled by -- once it
/// is `Some`, only `left_out` may still change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BenchAttempt {
    pub id: String,
    pub case_id: String,
    /// The agent name requested, resolved in the case's own scope -- never
    /// necessarily the scope the roster first showed it in.
    pub agent: String,
    /// 1-based; `--attempts N` means N independent tries, not "retry until
    /// it passes". Counts on across the starts of one version. An attempt
    /// folded in from an older run keeps the number its reports quote, so two
    /// of those can share one; `addition` tells them apart.
    pub attempt: u32,
    /// The [`BenchAddition`] that started it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub addition: String,
    /// The commit it runs from. Absent when its case's base never resolved,
    /// so it never ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// `done`, `failed` or `blocked` -- the agent's own word about how it
    /// ended, set whenever the verdict came from the case's gate (or its
    /// absence, `Verdict::Unverified`) rather than from the daemon giving up.
    /// `blocked` (#381) means the attempt was judged on a blocked report: a
    /// bench run never answers, so the gate ran then and the run was ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reported: Option<String>,
    /// Free text: why this attempt was skipped, or the daemon's reason for
    /// giving up on it before any report came back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_exit_code: Option<i32>,
    /// The last 4 KiB of the gate command's combined stdout and stderr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<ConfigSnapshot>,
    /// Absent for an attempt that is in the results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_out: Option<LeftOut>,
}

impl BenchAttempt {
    pub fn pending(id: String, case_id: String, agent: String, attempt: u32) -> Self {
        Self {
            id,
            case_id,
            agent,
            attempt,
            addition: String::new(),
            base: None,
            task_id: None,
            run_id: None,
            verdict: None,
            reported: None,
            reason: None,
            gate_exit_code: None,
            gate_output: None,
            started_at: None,
            ended_at: None,
            wall_clock_seconds: None,
            config: None,
            left_out: None,
        }
    }

    /// In flight: a task exists and nothing has settled it yet.
    pub fn is_in_flight(&self) -> bool {
        self.task_id.is_some() && self.verdict.is_none()
    }

    pub fn is_pending(&self) -> bool {
        self.task_id.is_none() && self.verdict.is_none()
    }

    /// It got an answer about the agent's work: `pass`, `fail`, or
    /// `unverified` where the case has no gate. `error`, `skipped` and
    /// `cancelled` say only that nobody found out.
    pub fn is_judged(&self) -> bool {
        matches!(
            self.verdict,
            Some(Verdict::Pass | Verdict::Fail | Verdict::Unverified)
        )
    }

    pub fn config_hash(&self) -> Option<&str> {
        self.config.as_ref().map(|c| c.config_hash.as_str())
    }
}

/// The last 4 KiB of `text`, on a UTF-8 boundary -- never a byte slice that
/// would panic splitting a multi-byte character in half.
pub fn tail_4kib(text: &str) -> String {
    const CAP: usize = 4096;
    if text.len() <= CAP {
        return text.to_string();
    }
    let mut start = text.len() - CAP;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

/// The state of one addition, and of the bench run holding it. A run itself is
/// only ever `running` or `done`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BenchRunStatus {
    Running,
    Done,
    Cancelled,
}

impl BenchRunStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

/// One start: who was added to the version, when, and with which settings.
/// `concurrency` bounds this addition alone, so it never waits for a slot
/// another one holds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BenchAddition {
    /// For an addition folded in from an older bench run, that run's id.
    pub id: String,
    pub agents: Vec<String>,
    /// The judged attempts per case it was started for, not how many it
    /// started: an earlier addition may already have some of them.
    pub attempts_per_case: u32,
    pub concurrency: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub status: BenchRunStatus,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
}

/// Free text about the version as a whole, kept from a run `bench compose`
/// made before one run held every configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BenchNote {
    pub from: String,
    pub at: DateTime<Utc>,
    pub text: String,
}

/// The one bench run of a dataset at a revision: the version's cases and base
/// commits, frozen when each first ran, every start that added agents to it,
/// and every attempt those starts made. A new revision gets a new, empty run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BenchRun {
    pub id: String,
    pub dataset: String,
    pub dataset_revision: u64,
    /// The cases this version has attempted, as they read when each first
    /// ran. A later edit to the dataset never changes them.
    pub cases: Vec<crate::dataset::Case>,
    /// Each case's resolved base commit, resolved once when the case first
    /// ran: its own `base`, or the scope's HEAD at that moment. Every
    /// attempt of every agent, however much later, starts from it.
    pub case_bases: BTreeMap<String, String>,
    /// A digest of every case the revision had when this run was created, by
    /// case id -- what shows that a dataset file changed without a new
    /// revision, even in a case nothing has run yet. Empty for a run folded
    /// together from older ones, until the next start.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub revision_cases: BTreeMap<String, String>,
    /// Oldest first.
    pub additions: Vec<BenchAddition>,
    pub status: BenchRunStatus,
    pub attempts: Vec<BenchAttempt>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    /// The ids of older bench runs folded into this one; each still leads
    /// here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_from: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<BenchNote>,
}

fn case_digest(case: &crate::dataset::Case) -> String {
    let json = serde_json::to_vec(case).expect("a case serializes");
    format!("{:x}", Sha256::digest(json))
}

pub(crate) fn case_digests(cases: &[crate::dataset::Case]) -> BTreeMap<String, String> {
    cases
        .iter()
        .map(|c| (c.id.clone(), case_digest(c)))
        .collect()
}

impl BenchRun {
    /// `finance@4`.
    pub fn version(&self) -> String {
        format!("{}@{}", self.dataset, self.dataset_revision)
    }

    /// Every agent ever added, in the order each was first.
    pub fn agents(&self) -> Vec<String> {
        let mut agents: Vec<String> = Vec::new();
        for agent in self.additions.iter().flat_map(|a| &a.agents) {
            if !agents.contains(agent) {
                agents.push(agent.clone());
            }
        }
        agents
    }

    /// Whether `agent` still has an attempt without a verdict.
    pub fn is_going(&self, agent: &str) -> bool {
        self.attempts
            .iter()
            .any(|a| a.agent == agent && a.verdict.is_none())
    }

    /// Whether `id` names this run: its own id, or an older run's folded into
    /// it.
    pub fn is_named(&self, id: &str) -> bool {
        self.id == id || self.merged_from.iter().any(|old| old == id)
    }

    /// How the dataset's cases differ from the ones this version is frozen
    /// at, one line per case. Empty when they are the same: a case the
    /// revision had all along and nothing has run yet is no difference.
    pub fn changes_since_frozen(&self, cases: &[crate::dataset::Case]) -> Vec<String> {
        let mut changes = Vec::new();
        for frozen in &self.cases {
            match cases.iter().find(|c| c.id == frozen.id) {
                None => changes.push(format!("{:?} is gone", frozen.id)),
                Some(case) if case != frozen => changes.push(format!("{:?} changed", frozen.id)),
                Some(_) => {}
            }
        }
        if self.revision_cases.is_empty() {
            return changes;
        }
        let now = case_digests(cases);
        for (id, digest) in &self.revision_cases {
            if self.cases.iter().any(|c| &c.id == id) {
                continue;
            }
            match now.get(id) {
                None => changes.push(format!("{id:?} is gone")),
                Some(current) if current != digest => changes.push(format!("{id:?} changed")),
                Some(_) => {}
            }
        }
        for id in now.keys() {
            if !self.revision_cases.contains_key(id) {
                changes.push(format!("{id:?} is new"));
            }
        }
        changes
    }

    /// After a cancel that reached `additions`: each that has nothing left
    /// going and lost an attempt to it ends `cancelled`, even where the last
    /// judgement had just made it `done`.
    pub fn end_cancelled(&mut self, additions: &BTreeSet<String>, now: DateTime<Utc>) {
        for addition in &mut self.additions {
            if !additions.contains(&addition.id) {
                continue;
            }
            let mut own = self.attempts.iter().filter(|a| a.addition == addition.id);
            if own.clone().all(|a| a.verdict.is_some())
                && own.any(|a| a.verdict == Some(Verdict::Cancelled))
            {
                addition.status = BenchRunStatus::Cancelled;
                addition.ended_at.get_or_insert(now);
            }
        }
        self.refresh(now);
    }

    /// Bring the additions' states and the run's own up to date with the
    /// attempts: an addition whose attempts all have a verdict is `done`, and
    /// the run is `running` while any addition is. Returns whether anything
    /// moved. A finished addition is never touched again.
    pub fn refresh(&mut self, now: DateTime<Utc>) -> bool {
        let mut moved = false;
        for addition in &mut self.additions {
            let going = self
                .attempts
                .iter()
                .any(|a| a.addition == addition.id && a.verdict.is_none());
            if addition.status == BenchRunStatus::Running && !going {
                addition.status = BenchRunStatus::Done;
                addition.ended_at = Some(now);
                moved = true;
            }
        }
        let running = self
            .additions
            .iter()
            .any(|a| a.status == BenchRunStatus::Running);
        let (status, ended_at) = if running {
            (BenchRunStatus::Running, None)
        } else {
            (
                BenchRunStatus::Done,
                self.additions.iter().filter_map(|a| a.ended_at).max(),
            )
        };
        moved |= (self.status, self.ended_at) != (status, ended_at);
        self.status = status;
        self.ended_at = ended_at;
        moved
    }

    /// The attempts that count, by `config_hash`; the empty hash holds those
    /// that never resolved a configuration.
    fn by_configuration(&self) -> BTreeMap<&str, Vec<&BenchAttempt>> {
        let mut groups: BTreeMap<&str, Vec<&BenchAttempt>> = BTreeMap::new();
        for attempt in self.attempts.iter().filter(|a| a.left_out.is_none()) {
            groups
                .entry(attempt.config_hash().unwrap_or_default())
                .or_default()
                .push(attempt);
        }
        groups
    }

    /// One row per configuration among the attempts that count, best first:
    /// by resolve rate, then by mean time. See [`BenchResult`].
    pub fn results(&self) -> Vec<BenchResult> {
        let mut rows: Vec<BenchResult> = self
            .by_configuration()
            .into_iter()
            .map(|(hash, attempts)| self.result(hash, &attempts))
            .collect();
        let rate = |r: &BenchResult| r.resolve_rate.unwrap_or(-1.0);
        let time = |r: &BenchResult| r.mean_wall_clock_seconds.unwrap_or(f64::INFINITY);
        rows.sort_by(|a, b| {
            rate(b)
                .total_cmp(&rate(a))
                .then_with(|| time(a).total_cmp(&time(b)))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.config_hash.cmp(&b.config_hash))
        });
        rows
    }

    fn result(&self, hash: &str, attempts: &[&BenchAttempt]) -> BenchResult {
        let count = |verdict: Verdict| {
            attempts
                .iter()
                .filter(|a| a.verdict == Some(verdict))
                .count() as u32
        };
        let (pass, fail) = (count(Verdict::Pass), count(Verdict::Fail));
        let times: Vec<i64> = attempts
            .iter()
            .filter_map(|a| a.wall_clock_seconds)
            .collect();
        // The hash is derived from exactly the fields that would otherwise
        // differ, so any attempt's configuration speaks for all of them.
        let config = attempts.iter().find_map(|a| a.config.as_ref());
        let added: Vec<&BenchAddition> = self
            .additions
            .iter()
            .filter(|addition| attempts.iter().any(|a| a.addition == addition.id))
            .collect();
        BenchResult {
            config_hash: hash.to_string(),
            label: config
                .map(config_label)
                .unwrap_or_else(|| "(no configuration -- the agent never resolved)".to_string()),
            agents: attempts
                .iter()
                .map(|a| a.agent.clone())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            attempts: attempts.len() as u32,
            going: attempts.iter().filter(|a| a.verdict.is_none()).count() as u32,
            pass,
            fail,
            unverified: count(Verdict::Unverified),
            skipped: count(Verdict::Skipped),
            cancelled: count(Verdict::Cancelled),
            error: count(Verdict::Error),
            resolve_rate: (pass + fail > 0).then(|| f64::from(pass) / f64::from(pass + fail)),
            mean_wall_clock_seconds: (!times.is_empty())
                .then(|| times.iter().sum::<i64>() as f64 / times.len() as f64),
            cost: None,
            missing: config.map(|c| c.missing.clone()).unwrap_or_default(),
            added_at: added.iter().map(|a| a.started_at).min(),
            note: added
                .iter()
                .max_by_key(|a| (a.note.is_some(), a.started_at))
                .and_then(|a| a.note.clone()),
        }
    }

    /// The configurations a reader may quote -- something of theirs was judged
    /// and nothing is still going -- the one judged last first.
    pub fn judged_configurations(&self) -> Vec<JudgedConfiguration<'_>> {
        let mut judged: Vec<JudgedConfiguration<'_>> = self
            .by_configuration()
            .into_iter()
            .filter(|(_, attempts)| {
                attempts.iter().all(|a| a.verdict.is_some())
                    && attempts.iter().any(|a| a.is_judged())
            })
            .map(|(hash, attempts)| JudgedConfiguration {
                result: self.result(hash, &attempts),
                judged_at: attempts
                    .iter()
                    .filter(|a| a.is_judged())
                    .filter_map(|a| a.ended_at)
                    .max(),
                attempts,
            })
            .collect();
        judged.sort_by(|a, b| {
            b.judged_at
                .cmp(&a.judged_at)
                .then_with(|| a.result.label.cmp(&b.result.label))
                .then_with(|| a.result.config_hash.cmp(&b.result.config_hash))
        });
        judged
    }
}

/// Case, then agent, then attempt number: the order a run always reads back
/// in. Two attempts folded in from older runs can share all three; their
/// addition, then their id, keeps that order stable too.
pub(crate) fn sort_attempts(attempts: &mut [BenchAttempt]) {
    attempts.sort_by(|a, b| {
        a.case_id
            .cmp(&b.case_id)
            .then_with(|| a.agent.cmp(&b.agent))
            .then_with(|| a.attempt.cmp(&b.attempt))
            .then_with(|| a.addition.cmp(&b.addition))
            .then_with(|| a.id.cmp(&b.id))
    });
}

/// See [`BenchRun::judged_configurations`].
#[derive(Debug, Clone)]
pub struct JudgedConfiguration<'a> {
    pub result: BenchResult,
    /// When its newest judged attempt ended.
    pub judged_at: Option<DateTime<Utc>>,
    pub attempts: Vec<&'a BenchAttempt>,
}

/// One row of a bench run's results table, one per distinct `config_hash`
/// among the attempts that count. Attempts that never resolved a configuration
/// at all (the agent did not exist in the case's scope) land in their own row,
/// `config_hash: ""`, so nothing here is silently dropped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BenchResult {
    pub config_hash: String,
    pub label: String,
    pub agents: Vec<String>,
    pub attempts: u32,
    /// Of `attempts`, how many have no verdict yet.
    #[serde(default)]
    pub going: u32,
    pub pass: u32,
    pub fail: u32,
    pub unverified: u32,
    pub skipped: u32,
    pub cancelled: u32,
    pub error: u32,
    /// `pass / (pass + fail)`; `None` when nothing was gated at all.
    pub resolve_rate: Option<f64>,
    pub mean_wall_clock_seconds: Option<f64>,
    /// Always `null` on the wire -- never recorded, and the payload says so
    /// rather than showing a `0`.
    pub cost: Option<f64>,
    pub missing: Vec<String>,
    /// When the configuration first joined the version.
    #[serde(default)]
    pub added_at: Option<DateTime<Utc>>,
    /// The note of the newest addition that ran it and has one.
    #[serde(default)]
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    /// An origin written before `base` and `reset` existed still parses (both absent) and round-trips unchanged;
    /// one that carries them round-trips with them, and L4 sees them as a placement.
    #[test]
    fn a_pre_change_origin_parses_without_placement_and_round_trips_unchanged() {
        let legacy = serde_json::json!({"bench_run_id": "b", "case_id": "c", "agent": "shell", "attempt": 2});
        let origin: BenchOrigin = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(
            (origin.base.as_deref(), origin.reset.as_deref()),
            (None, None)
        );
        assert_eq!(
            serde_json::to_value(&origin).unwrap(),
            legacy,
            "no new keys are written for an old origin"
        );
        let reference: factory_process::origin::OriginRef = origin.clone().into();
        assert_eq!(serde_json::to_value(&reference).unwrap(), legacy);
        assert_eq!(BenchOrigin::try_from(&reference).unwrap(), origin);
        assert_eq!(reference.placement(), Ok(Default::default()));

        let placed = BenchOrigin {
            base: Some("0123abc".into()),
            reset: Some("make clean".into()),
            ..origin
        };
        let reference: factory_process::origin::OriginRef = placed.clone().into();
        assert_eq!(BenchOrigin::try_from(&reference).unwrap(), placed);
        let placement = reference.placement().unwrap();
        assert_eq!(
            (placement.base.as_deref(), placement.reset.as_deref()),
            (Some("0123abc"), Some("make clean"))
        );
    }

    use super::*;

    fn config(harness: &str, args: &[&str]) -> ConfigSnapshot {
        derive_config(
            harness,
            &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            "none",
        )
    }

    fn attempt(
        config: Option<ConfigSnapshot>,
        verdict: Option<Verdict>,
        wall: Option<i64>,
    ) -> BenchAttempt {
        let mut a = BenchAttempt::pending("id".into(), "case".into(), "agent".into(), 1);
        a.config = config;
        a.verdict = verdict;
        a.wall_clock_seconds = wall;
        a
    }

    fn run_of(attempts: Vec<BenchAttempt>) -> BenchRun {
        let mut run = BenchRun::of_version(
            "r1".into(),
            &crate::dataset::Dataset::new("demo", None),
            Utc::now(),
        );
        run.attempts = attempts;
        run
    }

    #[test]
    fn config_hash_is_stable_and_sensitive_to_every_field() {
        let a = config_hash("claude-code", &["--model".into(), "opus".into()], "none");
        let b = config_hash("claude-code", &["--model".into(), "opus".into()], "none");
        assert_eq!(a, b);
        let different_sandbox =
            config_hash("claude-code", &["--model".into(), "opus".into()], "docker");
        assert_ne!(a, different_sandbox);
        let different_args =
            config_hash("claude-code", &["--model".into(), "sonnet".into()], "none");
        assert_ne!(a, different_args);
        let different_harness = config_hash("pi", &["--model".into(), "opus".into()], "none");
        assert_ne!(a, different_harness);
    }

    #[test]
    fn no_argument_value_but_the_model_ever_appears_in_a_config_snapshot_or_an_attempt() {
        let snapshot = config("claude-code", &["--model", "opus", "--api-key", "s3cret"]);
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains("s3cret"), "{json}");
        assert!(json.contains("opus"));

        let mut a = BenchAttempt::pending("a1".into(), "case-a".into(), "builder".into(), 1);
        a.config = Some(snapshot);
        let json = serde_json::to_string(&a).unwrap();
        assert!(!json.contains("s3cret"), "{json}");

        let run = run_of(vec![a]);
        let json = serde_json::to_string(&run).unwrap();
        assert!(!json.contains("s3cret"), "{json}");
    }

    #[test]
    fn resolve_rate_excludes_unverified_from_both_halves_of_the_fraction() {
        // One pass, one fail, two unverified: 1/(1+1) = 0.5, not 1/4 = 0.25.
        let cfg = config("claude-code", &["--model", "opus"]);
        let attempts = vec![
            attempt(Some(cfg.clone()), Some(Verdict::Pass), Some(10)),
            attempt(Some(cfg.clone()), Some(Verdict::Fail), Some(20)),
            attempt(Some(cfg.clone()), Some(Verdict::Unverified), Some(30)),
            attempt(Some(cfg), Some(Verdict::Unverified), Some(40)),
        ];
        let results = run_of(attempts).results();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].resolve_rate, Some(0.5));
        assert_eq!(results[0].unverified, 2);
        assert_eq!(results[0].attempts, 4);
        assert_eq!(results[0].mean_wall_clock_seconds, Some(25.0));
        assert_eq!(results[0].cost, None);
    }

    #[test]
    fn a_configuration_with_nothing_gated_has_no_resolve_rate() {
        let cfg = config("claude-code", &[]);
        let attempts = vec![attempt(Some(cfg), Some(Verdict::Unverified), None)];
        let results = run_of(attempts).results();
        assert_eq!(results[0].resolve_rate, None);
    }

    #[test]
    fn attempts_with_different_args_land_in_different_rows() {
        let a = attempt(
            Some(config("claude-code", &["--model", "opus"])),
            Some(Verdict::Pass),
            Some(1),
        );
        let b = attempt(
            Some(config("claude-code", &["--model", "sonnet"])),
            Some(Verdict::Pass),
            Some(1),
        );
        let results = run_of(vec![a, b]).results();
        assert_eq!(results.len(), 2, "{results:?}");
    }

    #[test]
    fn an_attempt_with_no_configuration_gets_its_own_row_and_is_never_dropped() {
        let never_resolved = attempt(None, Some(Verdict::Skipped), None);
        let results = run_of(vec![never_resolved]).results();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].config_hash, "");
        assert_eq!(results[0].skipped, 1);
    }

    #[test]
    fn tail_4kib_never_panics_on_a_multibyte_boundary() {
        let text = "é".repeat(3000); // 2 bytes each, ~6000 bytes total
        let tail = tail_4kib(&text);
        assert!(tail.len() <= 4096);
        assert!(text.ends_with(&tail));
    }

    #[test]
    fn tail_4kib_is_a_no_op_under_the_cap() {
        assert_eq!(tail_4kib("short"), "short");
    }

    fn case(id: &str) -> crate::dataset::Case {
        serde_json::from_value(
            serde_json::json!({"id": id, "title": id, "scope": "demo", "gate": "true"}),
        )
        .unwrap()
    }

    fn at(minute: i64) -> DateTime<Utc> {
        "2026-11-01T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::minutes(minute)
    }

    fn addition(id: &str, agents: &[&str], minute: i64) -> BenchAddition {
        BenchAddition {
            id: id.into(),
            agents: agents.iter().map(|a| a.to_string()).collect(),
            attempts_per_case: 1,
            concurrency: 1,
            note: None,
            status: BenchRunStatus::Running,
            started_at: at(minute),
            ended_at: None,
        }
    }

    /// An attempt of `agent`, one model each, belonging to `addition`.
    fn of(
        id: &str,
        addition: &str,
        agent: &str,
        verdict: Option<Verdict>,
        minute: i64,
    ) -> BenchAttempt {
        let mut a = attempt(
            Some(config("shell", &["--model", agent])),
            verdict,
            verdict.map(|_| 60),
        );
        a.id = id.into();
        a.agent = agent.into();
        a.addition = addition.into();
        a.ended_at = verdict.map(|_| at(minute));
        a
    }

    #[test]
    fn results_are_sorted_by_rate_then_time_and_name_when_and_why_they_joined() {
        let mut run = run_of(vec![
            of("a1", "one", "slow", Some(Verdict::Pass), 1),
            of("b1", "one", "poor", Some(Verdict::Fail), 1),
            of("c1", "two", "fast", Some(Verdict::Pass), 9),
            of("d1", "two", "new", None, 9),
        ]);
        run.attempts[2].wall_clock_seconds = Some(5);
        run.additions = vec![
            addition("one", &["slow", "poor"], 0),
            addition("two", &["fast", "new"], 8),
        ];
        run.additions[1].note = Some("after the prompt fix".into());
        let rows = run.results();
        let agents: Vec<_> = rows.iter().map(|r| r.agents[0].as_str()).collect();
        assert_eq!(
            agents,
            ["fast", "slow", "poor", "new"],
            "the best first, one without an answer last"
        );
        assert_eq!(rows[0].added_at, Some(at(8)));
        assert_eq!(rows[0].note.as_deref(), Some("after the prompt fix"));
        assert_eq!(
            (rows[1].added_at, rows[1].note.as_deref()),
            (Some(at(0)), None)
        );
        assert_eq!((rows[3].going, rows[3].resolve_rate), (1, None));
    }

    #[test]
    fn an_attempt_that_was_left_out_is_in_no_result() {
        let mut run = run_of(vec![
            of("a1", "one", "a", Some(Verdict::Fail), 1),
            of("a2", "one", "a", Some(Verdict::Pass), 2),
        ]);
        run.attempts[0].left_out = Some(LeftOut::OtherBase);
        assert_eq!(
            (run.results()[0].attempts, run.results()[0].resolve_rate),
            (1, Some(1.0))
        );
        assert_eq!(run.attempts.len(), 2, "it stays readable");
    }

    #[test]
    fn the_configuration_judged_last_is_read_and_one_still_going_is_not() {
        let mut run = run_of(vec![
            of("a1", "one", "first", Some(Verdict::Pass), 1),
            of("b1", "one", "second", Some(Verdict::Fail), 5),
            // Ended later, but nobody found out anything about it.
            of("c1", "one", "broken", Some(Verdict::Error), 7),
            of("d1", "two", "going", Some(Verdict::Pass), 9),
            of("d2", "two", "going", None, 9),
        ]);
        run.attempts[3].case_id = "other".into();
        let judged = run.judged_configurations();
        let agents: Vec<_> = judged.iter().map(|c| c.result.agents[0].as_str()).collect();
        assert_eq!(agents, ["second", "first"]);
        assert_eq!(judged[0].judged_at, Some(at(5)));
    }

    #[test]
    fn a_run_goes_while_any_addition_does_and_a_finished_one_is_never_touched_again() {
        let mut run = run_of(vec![
            of("a1", "one", "a", Some(Verdict::Pass), 1),
            of("b1", "two", "b", None, 0),
        ]);
        run.additions = vec![addition("one", &["a"], 0), addition("two", &["b"], 0)];
        assert!(run.refresh(at(3)));
        assert_eq!(run.additions[0].status, BenchRunStatus::Done);
        assert_eq!((run.status, run.ended_at), (BenchRunStatus::Running, None));
        run.attempts[1].verdict = Some(Verdict::Fail);
        assert!(run.refresh(at(9)));
        assert_eq!(run.additions[0].ended_at, Some(at(3)));
        assert_eq!(
            (run.status, run.ended_at),
            (BenchRunStatus::Done, Some(at(9)))
        );
        assert!(!run.refresh(at(20)), "nothing is left to move");
    }

    #[test]
    fn a_change_to_the_dataset_without_a_new_revision_is_named_even_in_a_case_nothing_ran() {
        let mut dataset = crate::dataset::Dataset::new("demo", None);
        dataset.cases = vec![case("ran"), case("waiting")];
        let mut run = BenchRun::of_version("r".into(), &dataset, at(0));
        run.freeze(&dataset, &dataset.cases[..1], &BTreeMap::new());
        assert!(
            run.changes_since_frozen(&dataset.cases).is_empty(),
            "a case still to come is no change"
        );

        let mut cases = dataset.cases.clone();
        cases[0].gate = Some("false".into());
        cases[1].instructions = "do more".into();
        cases.push(case("third"));
        assert_eq!(
            run.changes_since_frozen(&cases),
            ["\"ran\" changed", "\"waiting\" changed", "\"third\" is new"]
        );
        assert_eq!(
            run.changes_since_frozen(&dataset.cases[..1]),
            ["\"waiting\" is gone"]
        );
        // A run folded together from older ones knows only what it ran.
        run.revision_cases.clear();
        assert_eq!(run.changes_since_frozen(&cases), ["\"ran\" changed"]);
    }

    #[test]
    fn config_label_reads_naturally_with_and_without_flags() {
        let bare = derive_config("shell", &[], "none");
        assert_eq!(config_label(&bare), "shell · harness default, not recorded");
        let flagged = config("claude-code", &["--model", "opus", "--yolo"]);
        assert_eq!(config_label(&flagged), "claude-code · opus · --yolo");
    }
}
