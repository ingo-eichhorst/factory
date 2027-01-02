//! The Agent observation page (#468): every agent session on this host, put
//! together from what each level knows on its own.
//!
//! L2 says which sessions there are, and reads on them whose they are and
//! what Irrlicht writes there. L3 and L4 know which sessions they started.
//! Nothing below asks anything above for this: it is put together here, in
//! one pure function.
//!
//! A label is a hint, because any local program can write one. So what
//! Factory has on record decides; a label only speaks for a session Factory
//! has no record of, and the row says so.

use chrono::{DateTime, Utc};
use factory_environment::observed_sessions::Reading;
use factory_environment::observer::{ObservedSession, ObservedState, SessionOwner, StateSince};
use factory_kernel::session_usage::{RateLimitWindow, SessionUsage};
use factory_kernel::{Observed, ScopeTree, SessionRef};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The whole answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservationReport {
    pub at: DateTime<Utc>,
    /// The session observer asked.
    pub observer: String,
    /// Sessions of agents Factory knows.
    pub live: Vec<SessionRow>,
    /// Everybody else's.
    pub unassigned: Vec<SessionRow>,
    /// What this answer cannot say, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Missing>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missing {
    /// `sessions`, `elsewhere`, `hints` or `usage`.
    pub what: String,
    pub why: String,
}

/// How a row's agent is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerFrom {
    /// Factory started this session and has it on record.
    Record,
    /// Only the session's own label says so.
    Label,
}

/// One session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRow {
    pub runtime: String,
    pub handle: String,
    /// Its agent's scope. Of an unassigned one the scope it works in the
    /// folder of, which only says where to look for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Which instance of a standing agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_from: Option<OwnerFrom>,
    /// What an unassigned session's labels say of whose it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claims: Option<SessionOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    pub state: ObservedState,
    /// Why it is in that state, as a fixed code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<StateSince>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Of the whole conversation the session is in, like `cost_usd`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_used_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_resets_at: Option<DateTime<Utc>>,
    /// Whether it runs in a sandbox. `None` when Factory did not start it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandboxed: Option<bool>,
    /// Who said each of `state`, `model`, `tokens`, `cost` and `quota`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub from: BTreeMap<String, String>,
    /// Why one of them is not there.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unknown: BTreeMap<String, String>,
    /// Which of `tokens` and `cost` leave something out that is not known.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub at_least: Vec<String>,
}

/// A session Factory started, as L3 (a standing agent) or L4 (a run) has it.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub session: SessionRef,
    pub scope: String,
    pub agent: String,
    pub instance: Option<u32>,
    pub run: Option<String>,
    pub task: Option<String>,
    pub task_title: Option<String>,
    pub sandboxed: bool,
}

/// What `report` puts together. Plain values: nothing in it asks anybody.
pub struct Given<'a> {
    pub at: DateTime<Utc>,
    pub sessions: Observed<Vec<ObservedSession>>,
    /// Which part of the host's sessions the observer can see, if not all.
    pub sees: Option<String>,
    pub recorded: &'a [Recorded],
    /// Every declared agent, as `(scope, name)`.
    pub declared: &'a BTreeSet<(String, String)>,
    /// Every scope and its absolute folder.
    pub folders: &'a [(String, PathBuf)],
    /// What each session was last said to have used, by handle.
    pub readings: &'a BTreeMap<String, Reading>,
    /// The sessions being asked right now.
    pub asking: &'a BTreeSet<String>,
}

pub fn report(given: Given) -> ObservationReport {
    let observer = given.sessions.source.clone();
    let mut missing = Vec::new();
    let mut say = |what: &str, why: String| {
        missing.push(Missing {
            what: what.into(),
            why,
        })
    };
    let (mut live, mut unassigned) = (Vec::new(), Vec::new());
    match &given.sessions.value {
        Some(sessions) => {
            for session in sessions {
                let row = row(session, &given, &observer);
                if row.agent.is_some() {
                    live.push(row)
                } else {
                    unassigned.push(row)
                }
            }
            if let Some(sees) = &given.sees {
                say(
                    "elsewhere",
                    format!("Only {sees} are seen. One anywhere else on this host is not listed."),
                );
            }
            if !sessions.is_empty() && sessions.iter().all(|session| session.hints.is_none()) {
                say("hints", format!(
                    "No session carries Irrlicht's labels (`irr_*`), so its state is {observer}'s, and there is no reason for it. Irrlicht writes them once that is switched on there."
                ));
            }
            if let Some(why) = no_usage_at_all(sessions, given.readings) {
                let but = if sessions.iter().any(has_labelled_figures) {
                    " where no label says them"
                } else {
                    ""
                };
                say(
                    "usage",
                    format!("Model, tokens, cost and quota are unknown{but}: {why}."),
                );
            }
        }
        None => {
            // Still worth showing what Factory itself started.
            live.extend(
                given
                    .recorded
                    .iter()
                    .map(|recorded| of_record(recorded, &given)),
            );
            let why = given
                .sessions
                .unknown
                .clone()
                .unwrap_or_else(|| "no reason given".into());
            say("sessions", format!("Nobody says which sessions there are: {why}. Listed is only what Factory started, without its state."));
        }
    }
    let order = |row: &SessionRow| {
        (
            row.scope.clone(),
            row.agent.clone(),
            row.run.is_some(),
            row.instance,
            row.handle.clone(),
        )
    };
    live.sort_by_key(order);
    unassigned.sort_by_key(|row| (row.folder.clone(), row.handle.clone()));
    ObservationReport {
        at: given.at,
        observer,
        live,
        unassigned,
        missing,
    }
}

impl ObservationReport {
    /// Only what belongs to `scope` or a scope below it.
    pub fn narrow(
        mut self,
        scopes: &ScopeTree,
        scope: Option<&str>,
    ) -> factory_kernel::Result<Self> {
        if scope.is_some() {
            let (_, subtree) = scopes.subtree_scopes(scope)?;
            let wanted: BTreeSet<&str> = subtree.iter().map(|s| s.name.as_str()).collect();
            let keep = |row: &SessionRow| {
                row.scope
                    .as_deref()
                    .is_some_and(|scope| wanted.contains(scope))
            };
            self.live.retain(keep);
            self.unassigned.retain(keep);
        }
        Ok(self)
    }
}

/// Whether a label on it says at least one of tokens, cost and quota.
fn has_labelled_figures(session: &ObservedSession) -> bool {
    session.hints.as_ref().is_some_and(|hints| {
        hints.tokens.is_some() || hints.cost_usd.is_some() || hints.quota_used_percent.is_some()
    })
}

/// The reason no session's usage is known, when it is the same for all that
/// were asked.
fn no_usage_at_all(
    sessions: &[ObservedSession],
    readings: &BTreeMap<String, Reading>,
) -> Option<String> {
    let mut reasons = sessions
        .iter()
        .filter_map(|session| readings.get(&session.handle))
        .map(|r| r.usage.unknown.as_ref());
    let first = reasons.next()??;
    reasons
        .all(|reason| reason == Some(first))
        .then(|| first.clone())
}

fn empty(runtime: &str, handle: &str) -> SessionRow {
    SessionRow {
        runtime: runtime.into(),
        handle: handle.into(),
        scope: None,
        agent: None,
        instance: None,
        run: None,
        task: None,
        task_title: None,
        owner_from: None,
        claims: None,
        harness: None,
        folder: None,
        state: ObservedState::Unknown,
        reason: None,
        since: None,
        models: Vec::new(),
        tokens: None,
        cost_usd: None,
        quota_used_percent: None,
        quota_resets_at: None,
        sandboxed: None,
        from: BTreeMap::new(),
        unknown: BTreeMap::new(),
        at_least: Vec::new(),
    }
}

fn of_record(recorded: &Recorded, given: &Given) -> SessionRow {
    let mut row = empty(&recorded.session.runtime, &recorded.session.handle);
    own(&mut row, recorded);
    // Who does not say which sessions there are says nothing about them.
    let why = given
        .sessions
        .unknown
        .as_deref()
        .unwrap_or("no reason given");
    for what in ["state", "model", "tokens", "cost", "quota"] {
        said(&mut row, what, None, why);
    }
    row
}

fn own(row: &mut SessionRow, recorded: &Recorded) {
    row.scope = Some(recorded.scope.clone());
    row.agent = Some(recorded.agent.clone());
    row.instance = recorded.instance;
    row.run = recorded.run.clone();
    row.task = recorded.task.clone();
    row.task_title = recorded.task_title.clone();
    row.sandboxed = Some(recorded.sandboxed);
    row.owner_from = Some(OwnerFrom::Record);
}

fn row(session: &ObservedSession, given: &Given, observer: &str) -> SessionRow {
    let mut row = empty(&session.runtime, &session.handle);
    row.harness = session.harness.clone();
    row.folder = session.cwd.clone();
    let recorded = given
        .recorded
        .iter()
        .find(|r| r.session.runtime == session.runtime && r.session.handle == session.handle);
    match (recorded, session.owner.as_ref()) {
        (Some(recorded), _) => own(&mut row, recorded),
        (None, Some(owner)) => match named(owner, given.declared) {
            Some((scope, agent)) => {
                row.scope = Some(scope);
                row.agent = Some(agent);
                row.run = owner.run.clone();
                row.owner_from = Some(OwnerFrom::Label);
            }
            None => row.claims = Some(owner.clone()),
        },
        (None, None) => {}
    }
    if row.agent.is_none() {
        row.scope = row
            .folder
            .as_deref()
            .and_then(|folder| scope_of(Path::new(folder), given.folders));
    }

    let hints = session.hints.as_ref();
    match hints.and_then(|h| Some((h, h.state?))) {
        Some((hints, state)) => {
            row.state = state;
            row.reason = hints.reason.clone();
            row.since = hints.since.map(|at| StateSince {
                at,
                at_least: false,
            });
            row.from.insert("state".into(), hints.by.clone());
        }
        None => {
            row.state = session.state;
            row.since = session.since;
            if session.state != ObservedState::Unknown {
                row.from.insert("state".into(), observer.into());
            }
        }
    }
    usage(&mut row, session, given);
    row
}

/// The declared agent an owner label names, if it names one.
fn named(owner: &SessionOwner, declared: &BTreeSet<(String, String)>) -> Option<(String, String)> {
    if owner.system.as_deref() != Some(SessionOwner::FACTORY) {
        return None;
    }
    let named = (owner.scope.clone()?, owner.agent.clone()?);
    declared.contains(&named).then_some(named)
}

/// The deepest scope whose folder `folder` is in.
fn scope_of(folder: &Path, folders: &[(String, PathBuf)]) -> Option<String> {
    folders
        .iter()
        .filter(|(_, path)| folder.starts_with(path))
        .max_by_key(|(_, path)| path.components().count())
        .map(|(scope, _)| scope.clone())
}

/// Model, tokens, cost and quota: from the session's own labels where they say
/// it, and from the last answer to what it used otherwise.
fn usage(row: &mut SessionRow, session: &ObservedSession, given: &Given) {
    let reading = given.readings.get(&row.handle);
    let used = reading.and_then(|r| r.usage.value.as_ref());
    let source = reading.map(|r| r.usage.source.clone()).unwrap_or_default();
    let why = match reading {
        Some(reading) => reading
            .usage
            .unknown
            .clone()
            .unwrap_or_else(|| "nothing was reported".into()),
        None if given.asking.contains(&row.handle) => "it is being asked".into(),
        None if row.harness.is_none() => "no agent was seen in it".into(),
        None => "it was not asked yet".into(),
    };
    let hints = session.hints.as_ref();

    if let Some(used) = used {
        for model in used.sessions.iter().filter_map(|s| s.model.clone()) {
            if !row.models.contains(&model) {
                row.models.push(model);
            }
        }
    }
    said(
        row,
        "model",
        (!row.models.is_empty()).then_some(source.as_str()),
        &why,
    );

    if let Some((by, tokens)) = hints.and_then(|h| Some((&h.by, h.tokens?))) {
        row.tokens = Some(tokens);
        said(row, "tokens", Some(by), &why);
    } else {
        let (tokens, all) = used.map(tokens_of).unwrap_or((None, true));
        row.tokens = tokens;
        said(row, "tokens", tokens.map(|_| source.as_str()), &why);
        if tokens.is_some() && !all {
            row.at_least.push("tokens".into());
        }
    }

    if let Some((by, cost)) = hints.and_then(|h| Some((&h.by, h.cost_usd?))) {
        row.cost_usd = Some(cost);
        said(row, "cost", Some(by), &why);
    } else {
        let (cost, all) = used.map(cost_of).unwrap_or((None, true));
        row.cost_usd = cost;
        said(row, "cost", cost.map(|_| source.as_str()), &why);
        if cost.is_some() && !all {
            row.at_least.push("cost".into());
        }
    }

    if let Some((hints, used)) = hints.and_then(|h| Some((h, h.quota_used_percent?))) {
        row.quota_used_percent = Some(used);
        row.quota_resets_at = hints.quota_resets_at;
        said(row, "quota", Some(&hints.by), &why);
    } else {
        let tightest = used.and_then(|used| tightest(used, given.at));
        row.quota_used_percent = tightest.map(|(percent, _)| percent);
        row.quota_resets_at = tightest.and_then(|(_, resets)| resets);
        said(row, "quota", tightest.map(|_| source.as_str()), &why);
    }
}

fn said(row: &mut SessionRow, what: &str, by: Option<&str>, why: &str) {
    match by {
        Some(by) => row.from.insert(what.into(), by.into()),
        None => row.unknown.insert(what.into(), why.into()),
    };
}

/// A sum of what is known, and whether that is all there is.
fn sum<T: std::iter::Sum<T> + Copy>(parts: &[Option<T>]) -> (Option<T>, bool) {
    let known: Vec<T> = parts.iter().copied().flatten().collect();
    let all = known.len() == parts.len();
    ((!known.is_empty()).then(|| known.into_iter().sum()), all)
}

fn tokens_of(used: &SessionUsage) -> (Option<u64>, bool) {
    let counts = used
        .sessions
        .iter()
        .flat_map(|s| std::iter::once(&s.tokens).chain(s.subagents.iter().map(|a| &a.tokens)));
    sum(&counts
        .flat_map(|t| [t.input, t.output, t.cache_read, t.cache_write])
        .collect::<Vec<_>>())
}

fn cost_of(used: &SessionUsage) -> (Option<f64>, bool) {
    // A subagent's is listed apart and is not in its parent's.
    let costs = used
        .sessions
        .iter()
        .flat_map(|s| std::iter::once(&s.cost).chain(s.subagents.iter().map(|a| &a.cost)));
    sum(&costs.map(|c| c.usd).collect::<Vec<_>>())
}

/// The fullest window of the session's account. One that has been reset since
/// it was read says nothing any more.
fn tightest(used: &SessionUsage, now: DateTime<Utc>) -> Option<(f64, Option<DateTime<Utc>>)> {
    let resets = |window: &RateLimitWindow| {
        window
            .resets_at
            .as_deref()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.to_utc())
    };
    used.sessions
        .iter()
        .filter_map(|session| session.rate_limit.as_ref())
        .flat_map(|limit| &limit.windows)
        .filter_map(|window| Some((window.used_percent?, resets(window))))
        .filter(|(_, resets)| resets.is_none_or(|at| at > now))
        .max_by(|a, b| a.0.total_cmp(&b.0))
}

#[cfg(test)]
#[path = "observation_tests.rs"]
mod tests;
