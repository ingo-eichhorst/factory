//! Access, as the Agent observation page shows it (#469): for every agent,
//! what is enforced beside what actually happened.
//!
//! Only the two together say whether an agent may do more than it needs. What
//! is enforced comes from the declarations and the role it works under, and
//! what happened from whoever could have seen it: the sandbox's log for the
//! network, Factory's own check for its grants. Nobody else is asked, so the
//! rest is unknown and never "unused".
//!
//! One pure function over plain values. It names no host, file, database or
//! secret, only how many, and it changes nothing: a suggestion is a text.

use crate::observation::Missing;
use chrono::{DateTime, TimeDelta, Utc};
use factory_agents::harness::{OwnLimit, OwnLimits};
use factory_environment::openshell::SandboxLimits;
use factory_environment::sandbox::Sandbox;
use factory_kernel::{
    AccessDisposition, AgentGrantUse, Grant, GrantUse, GrantUseFact, RoleHome,
    SandboxServiceEvidenceFact, GRANT_USE_DAYS,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The whole answer: a row per agent and area, and one more where part of an
/// area is allowed and the rest is not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessReport {
    pub at: DateTime<Utc>,
    pub rows: Vec<AccessRow>,
    /// What limits how far to trust it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Missing>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    Network,
    Files,
    Databases,
    Secrets,
    Tools,
    Grants,
}

/// What a row's limit does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    /// This much is allowed, and there is a limit to it.
    Allowed,
    /// This is refused.
    Forbidden,
    /// Nothing is enforced.
    Nothing,
    /// Whether anything is enforced is not known.
    NotKnown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforcer {
    Sandbox,
    /// The agent's own program, by its permission mode.
    Program,
    /// Factory's role check.
    Factory,
    Nobody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Happened {
    Yes,
    /// Only from a source that would have seen it, over a time it watched.
    No,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    SandboxLog,
    /// Factory's own check of every request.
    FactoryCheck,
}

/// What the two together say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Assessment {
    InOrder,
    /// More is allowed than was needed.
    MoreThanNeeded,
    Unknown,
    /// Something was tried and refused: look at it.
    AttemptRefused,
    Quiet,
    /// The limit holds, and whether anybody tried is not seen.
    AttemptsNotSeen,
    /// It happened, and nothing limits it.
    Gap,
    /// Nothing limits it, and it did not happen so far.
    OpenRisk,
    /// Nothing limits it, and nobody would see it.
    Blind,
}

pub fn assess(limit: Limit, happened: Happened) -> Assessment {
    match (limit, happened) {
        (Limit::Allowed, Happened::Yes) => Assessment::InOrder,
        (Limit::Allowed, Happened::No) => Assessment::MoreThanNeeded,
        (Limit::Allowed, Happened::Unknown) => Assessment::Unknown,
        (Limit::Forbidden, Happened::Yes) => Assessment::AttemptRefused,
        (Limit::Forbidden, Happened::No) => Assessment::Quiet,
        (Limit::Forbidden, Happened::Unknown) => Assessment::AttemptsNotSeen,
        (Limit::Nothing, Happened::Yes) => Assessment::Gap,
        (Limit::Nothing, Happened::No) => Assessment::OpenRisk,
        (Limit::Nothing, Happened::Unknown) => Assessment::Blind,
        (Limit::NotKnown, _) => Assessment::Unknown,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessRow {
    pub scope: String,
    pub agent: String,
    /// The instances it is about, when they do not all run the same way.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<u32>,
    pub area: Area,
    pub limit: Limit,
    pub by: Enforcer,
    /// The limit in words.
    pub what: String,
    pub happened: Happened,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    /// How often, and the span that was watched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
    /// Of the network: how many different hosts, and in the logs of how many
    /// runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosts: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<u64>,
    /// Of Factory's grants: which.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<GrantLine>,
    /// Why it is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    pub assessment: Assessment,
    /// What could be taken away, and the evidence for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestion: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantLine {
    /// `None` is what only the owner may ask for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<Grant>,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_since: Option<DateTime<Utc>>,
}

/// One declared agent.
#[derive(Debug, Clone)]
pub struct Declared {
    pub scope: String,
    pub agent: String,
    pub sandbox: Sandbox,
    /// What its sandbox lets it reach. There exactly when the sandbox is
    /// enforced and not only declared.
    pub limits: Option<SandboxLimits>,
    /// Each way it runs in, with the instances that do. One way for nearly
    /// every agent.
    pub running: Vec<Running>,
}

#[derive(Debug, Clone)]
pub struct Running {
    pub instances: Vec<u32>,
    pub harness: String,
    pub own: OwnLimits,
}

/// What `report` puts together. Plain values: nothing in it asks anybody.
pub struct Given<'a> {
    pub at: DateTime<Utc>,
    pub agents: &'a [Declared],
    pub grants: &'a GrantUseFact,
    /// Of every scope that has an agent in an enforced sandbox.
    pub evidence: &'a [SandboxServiceEvidenceFact],
}

const NO_OBSERVER: &str = "no observer says it yet";

pub fn report(given: Given) -> AccessReport {
    let mut rows = Vec::new();
    for agent in given.agents {
        rows.extend(network(agent, &given));
        rows.extend(files(agent));
        rows.push(databases(agent));
        rows.push(secrets(agent));
        rows.extend(tools(agent));
        let uses = given
            .grants
            .agents
            .iter()
            .find(|uses| uses.scope == agent.scope && uses.agent == agent.agent);
        rows.extend(uses.into_iter().flat_map(|uses| grants(uses, &given)));
    }
    for row in &mut rows {
        row.assessment = assess(row.limit, row.happened);
    }
    let mut missing = Vec::new();
    let mut say = |what: &str, why: &str| {
        missing.push(Missing {
            what: what.into(),
            why: why.into(),
        })
    };
    if !given.agents.is_empty() {
        say("observer", "What agents did with files, databases, secrets and tools is unknown, because no observer tells Factory yet. Unknown is not the same as unused.");
        say("token", "Factory's check counts a request for an agent when it carries that agent's token. One without a token counts as the owner's, whoever sent it.");
    }
    if given.agents.iter().any(|agent| agent.limits.is_some()) {
        say("log", "A sandbox log is never complete, so a host that is not in it may have been reached or refused all the same.");
    }
    for finding in given
        .evidence
        .iter()
        .flat_map(|fact| &fact.findings)
        .collect::<BTreeSet<_>>()
    {
        say("log", &format!("{finding}."));
    }
    AccessReport {
        at: given.at,
        rows,
        missing,
    }
}

/// A row nobody saw anything of. `report` assesses them all at the end.
fn row(
    agent: &Declared,
    area: Area,
    limit: Limit,
    by: Enforcer,
    what: impl Into<String>,
) -> AccessRow {
    AccessRow {
        scope: agent.scope.clone(),
        agent: agent.agent.clone(),
        instances: Vec::new(),
        area,
        limit,
        by,
        what: what.into(),
        happened: Happened::Unknown,
        source: None,
        count: None,
        since: None,
        until: None,
        hosts: None,
        runs: None,
        grants: Vec::new(),
        why: Some(NO_OBSERVER.into()),
        assessment: Assessment::Unknown,
        suggestion: None,
    }
}

fn several(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ----------------------------------------------------------------- network

fn network(agent: &Declared, given: &Given) -> Vec<AccessRow> {
    let Some(limits) = &agent.limits else {
        let what = if agent.sandbox.is_none() {
            "Nothing that Factory knows of".to_string()
        } else {
            format!(
                "`sandbox: {}` is declared, and nothing enforces it yet",
                agent.sandbox.as_str()
            )
        };
        let mut open = row(agent, Area::Network, Limit::Nothing, Enforcer::Nobody, what);
        open.why = Some("nobody watches the network of an agent outside a sandbox".into());
        return vec![open];
    };
    let mut reach = Vec::new();
    if limits.host_entries > 0 {
        reach.push(several(
            limits.host_entries,
            "host or pattern in its policy",
            "hosts and patterns in its policy",
        ));
    }
    if limits.credentials > 0 {
        reach.push("the hosts its credentials are for".into());
    }
    reach.push("Factory itself".into());
    let allowed = format!("Only {}", reach.join(", "));
    let log = Log::of(agent, given);
    vec![
        log.say(
            row(
                agent,
                Area::Network,
                Limit::Allowed,
                Enforcer::Sandbox,
                allowed,
            ),
            false,
        ),
        log.say(
            row(
                agent,
                Area::Network,
                Limit::Forbidden,
                Enforcer::Sandbox,
                "Every other host",
            ),
            true,
        ),
    ]
}

/// Run, time, host, refused, program.
type Entry<'a> = (&'a str, DateTime<Utc>, &'a str, bool, Option<&'a str>);

/// What the sandbox logs of one agent's runs say, each entry once: a log is
/// read several times while its run goes on.
struct Log<'a> {
    entries: BTreeSet<Entry<'a>>,
    runs: BTreeSet<&'a str>,
    span: Option<(DateTime<Utc>, DateTime<Utc>)>,
    /// What was wrong with the newest of them.
    issue: Option<&'a str>,
}

impl<'a> Log<'a> {
    fn of(agent: &Declared, given: &Given<'a>) -> Self {
        let from = given.at - TimeDelta::days(GRANT_USE_DAYS);
        let mut captures: Vec<_> = given
            .evidence
            .iter()
            .filter(|fact| fact.scope == agent.scope)
            .flat_map(|fact| &fact.captures)
            .filter(|capture| capture.agent == agent.agent && capture.captured_at >= from)
            .collect();
        captures.sort_by_key(|capture| capture.captured_at);
        let entries: BTreeSet<_> = captures
            .iter()
            .flat_map(|capture| {
                capture
                    .accesses
                    .iter()
                    .map(|access| (capture.run_id.as_str(), access))
            })
            .filter(|(_, access)| access.at >= from)
            .map(|(run, access)| {
                let refused = access.disposition != AccessDisposition::Allowed;
                (
                    run,
                    access.at,
                    access.target.as_str(),
                    refused,
                    access.process.as_deref(),
                )
            })
            .collect();
        let first = captures
            .iter()
            .map(|capture| capture.captured_at)
            .chain(entries.iter().map(|entry| entry.1))
            .min();
        Self {
            entries,
            runs: captures
                .iter()
                .map(|capture| capture.run_id.as_str())
                .collect(),
            span: first.zip(captures.last().map(|capture| capture.captured_at)),
            issue: captures.last().and_then(|capture| capture.issue.as_deref()),
        }
    }

    /// `row`, with what is in here of what was refused or let through. What is
    /// not in here is not known, because no log says it is all there is.
    fn say(&self, mut row: AccessRow, refused: bool) -> AccessRow {
        let entries: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.3 == refused)
            .collect();
        (row.since, row.until) = self.span.unzip();
        if !self.runs.is_empty() {
            row.source = Some(Source::SandboxLog);
            row.runs = Some(self.runs.len() as u64);
        }
        if entries.is_empty() {
            row.why = Some(match (self.runs.is_empty(), self.issue) {
                (true, _) => format!("there is no sandbox log of the last {GRANT_USE_DAYS} days"),
                (_, Some(issue)) => issue.to_string(),
                _ => "the log has none, and it is not complete".into(),
            });
            return row;
        }
        row.why = None;
        row.happened = Happened::Yes;
        row.count = Some(entries.len() as u64);
        row.hosts = Some(
            entries
                .iter()
                .map(|entry| entry.2)
                .collect::<BTreeSet<_>>()
                .len() as u64,
        );
        row
    }
}

// --------------------------------------- files, databases, secrets and tools

fn files(agent: &Declared) -> Vec<AccessRow> {
    let Some(limits) = &agent.limits else {
        return by_program(agent, Area::Files, |own| own.files);
    };
    let mut what = if limits.uploads {
        "A copy of its working folder"
    } else {
        "No file of this host"
    }
    .to_string();
    if let Some((write, read)) = limits.folders {
        what.push_str(&format!(
            "; inside the sandbox it may write to {} and read {} more",
            several(write, "folder", "folders"),
            several(read, "folder", "folders")
        ));
    }
    vec![row(
        agent,
        Area::Files,
        Limit::Allowed,
        Enforcer::Sandbox,
        what,
    )]
}

fn databases(agent: &Declared) -> AccessRow {
    match &agent.limits {
        Some(_) => row(
            agent,
            Area::Databases,
            Limit::Allowed,
            Enforcer::Sandbox,
            "Only over the network, on the hosts it may reach",
        ),
        None => row(
            agent,
            Area::Databases,
            Limit::Nothing,
            Enforcer::Nobody,
            "Nothing that Factory knows of",
        ),
    }
}

fn secrets(agent: &Declared) -> AccessRow {
    match &agent.limits {
        Some(limits) => {
            let what = match limits.credentials {
                0 => "None is handed in".into(),
                n => format!(
                    "{}, kept outside: it only sees a placeholder",
                    several(n, "credential", "credentials")
                ),
            };
            row(
                agent,
                Area::Secrets,
                Limit::Allowed,
                Enforcer::Sandbox,
                what,
            )
        }
        None => row(
            agent,
            Area::Secrets,
            Limit::Nothing,
            Enforcer::Nobody,
            "It runs as the user Factory runs as, and can read what that user can",
        ),
    }
}

fn tools(agent: &Declared) -> Vec<AccessRow> {
    by_program(agent, Area::Tools, |own| own.tools)
}

/// What the agent's own program limits: a row for each limit its instances
/// run under.
fn by_program(agent: &Declared, area: Area, of: impl Fn(&OwnLimits) -> OwnLimit) -> Vec<AccessRow> {
    let mut ways: Vec<((&str, OwnLimit), Vec<u32>)> = Vec::new();
    for running in &agent.running {
        let way = (running.harness.as_str(), of(&running.own));
        match ways.iter_mut().find(|(known, _)| *known == way) {
            Some((_, instances)) => instances.extend(&running.instances),
            None => ways.push((way, running.instances.clone())),
        }
    }
    let differ = ways.len() > 1;
    ways.into_iter()
        .map(|((harness, limit), instances)| {
            let mut row = match limit {
                OwnLimit::Mode(mode) => row(agent, area, Limit::Allowed, Enforcer::Program, format!("{harness} runs with `{mode}`")),
                OwnLimit::Off => row(agent, area, Limit::Nothing, Enforcer::Nobody, format!("{harness} runs without a limit of its own")),
                OwnLimit::NotSaid => {
                    row(agent, area, Limit::NotKnown, Enforcer::Program, format!("Not known: that is up to the settings of {harness}, which Factory does not read"))
                }
            };
            if differ {
                row.instances = instances;
            }
            row
        })
        .collect()
}

// ------------------------------------------------------------------- grants

fn grants(uses: &AgentGrantUse, given: &Given) -> Vec<AccessRow> {
    let whole = given.at - TimeDelta::days(GRANT_USE_DAYS);
    let held: Vec<&GrantUse> = uses
        .grants
        .iter()
        .filter(|line| line.held_since.is_some())
        .collect();
    let (used, idle): (Vec<&GrantUse>, Vec<&GrantUse>) =
        held.into_iter().partition(|line| line.allowed > 0);
    let (unused, early): (Vec<&GrantUse>, Vec<&GrantUse>) = idle
        .into_iter()
        .partition(|line| line.held_since.is_some_and(|since| since <= whole));

    let base = |limit: Limit, what: String, happened: Happened, lines: Vec<GrantLine>| AccessRow {
        scope: uses.scope.clone(),
        agent: uses.agent.clone(),
        instances: Vec::new(),
        area: Area::Grants,
        limit,
        by: Enforcer::Factory,
        what,
        happened,
        source: Some(Source::FactoryCheck),
        count: (happened == Happened::Yes).then(|| lines.iter().map(|line| line.count).sum()),
        since: Some(uses.watched_since.max(given.grants.from)),
        until: Some(given.at),
        hosts: None,
        runs: None,
        grants: lines,
        why: None,
        assessment: Assessment::Unknown,
        suggestion: None,
    };
    let given_by = |lines: &[&GrantUse]| {
        format!(
            "{} of the role `{}`",
            several(lines.len(), "grant", "grants"),
            uses.role
        )
    };
    let allowed = |line: &&GrantUse| GrantLine {
        grant: line.grant,
        count: line.allowed,
        last_at: line.last_allowed,
        held_since: line.held_since,
    };

    let mut rows = Vec::new();
    if !used.is_empty() {
        rows.push(base(
            Limit::Allowed,
            given_by(&used),
            Happened::Yes,
            used.iter().map(allowed).collect(),
        ));
    }
    if !unused.is_empty() {
        let mut row = base(
            Limit::Allowed,
            given_by(&unused),
            Happened::No,
            unused.iter().map(allowed).collect(),
        );
        row.suggestion = Some(suggestion(uses, &unused, given.grants));
        rows.push(row);
    }
    if !early.is_empty() {
        let mut row = base(
            Limit::Allowed,
            given_by(&early),
            Happened::Unknown,
            early.iter().map(allowed).collect(),
        );
        row.why = Some(format!(
            "not used so far, but held for less than {GRANT_USE_DAYS} days as far as Factory has seen, which is too short to call it unused"
        ));
        rows.push(row);
    }
    let refused: Vec<GrantLine> = uses
        .grants
        .iter()
        .filter(|line| line.refused > 0)
        .map(|line| GrantLine {
            grant: line.grant,
            count: line.refused,
            last_at: line.last_refused,
            held_since: line.held_since,
        })
        .collect();
    let what = match uses.role_home {
        RoleHome::Nowhere => format!(
            "Everything a grant is needed for: no role `{}` is defined",
            uses.role
        ),
        _ => "Every other grant, and its own ones outside their reach".into(),
    };
    let happened = if refused.is_empty() {
        Happened::No
    } else {
        Happened::Yes
    };
    rows.push(base(Limit::Forbidden, what, happened, refused));
    rows
}

/// More than this many grants are a number with the first of them: the row
/// lists them all.
const NAMED: usize = 5;

/// Which grants could go, why, and what stands in the way. A text: nobody's
/// role changes by it.
fn suggestion(uses: &AgentGrantUse, unused: &[&GrantUse], all: &GrantUseFact) -> String {
    let names = |grants: Vec<Grant>| {
        let (first, more) = if grants.len() > NAMED {
            (NAMED - 2, grants.len() + 2 - NAMED)
        } else {
            (grants.len(), 0)
        };
        let first = grants[..first]
            .iter()
            .map(|grant| grant.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if more > 0 {
            format!("{first} and {more} more")
        } else {
            first
        }
    };
    let them = if unused.len() == 1 { "it" } else { "them" };
    let used_by_others: BTreeSet<Grant> = all
        .agents
        .iter()
        .filter(|other| (&other.scope, &other.agent) != (&uses.scope, &uses.agent))
        .filter(|other| other.role == uses.role && other.role_home == uses.role_home)
        .flat_map(|other| &other.grants)
        .filter(|line| line.allowed > 0 && unused.iter().any(|mine| mine.grant == line.grant))
        .filter_map(|line| line.grant)
        .collect();
    let role = &uses.role;
    let how = match &uses.role_home {
        RoleHome::BuiltIn => format!("The role `{role}` is built in and stays as it is, so that takes another role without {them}."),
        _ if !used_by_others.is_empty() => format!(
            "Other agents with the role `{role}` used {}, so that takes another role for this one.",
            names(used_by_others.iter().copied().collect())
        ),
        RoleHome::Written(home) => format!("The role `{role}` gives {them}, written in {home}."),
        RoleHome::Nowhere => String::new(),
    };
    let quiet = if uses
        .grants
        .iter()
        .all(|line| line.allowed == 0 && line.refused == 0)
    {
        " It asked Factory for nothing else either in that time."
    } else {
        ""
    };
    format!(
        "{} not used in {GRANT_USE_DAYS} days, and Factory saw every request. If nothing needs {them}, take {them} away. {how}{quiet}",
        names(unused.iter().filter_map(|line| line.grant).collect())
    )
}

#[cfg(test)]
#[path = "agent_access_tests.rs"]
mod tests;
