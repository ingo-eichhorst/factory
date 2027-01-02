//! What the owner should hear of now, gathered across the levels (`#463`).
//!
//! **Page (D5).** The attention queue, the reporting clock, the important
//! dates, the environments, the proposed skill changes, the backup, the
//! intake board and the channels' bridges each know part of it and belong to
//! different levels. This reads them, puts each thing into one shape
//! (`OwnerItem`) and hands the lot to L4's outbox, which decides what is new,
//! when it goes and where (`outbox.rs`). No state: what was said before is
//! the outbox's to know.
//!
//! This is the one place that knows the sources by name. A new one is a
//! function here and, for a kind the outbox does not know yet, a `KIND_`.
//!
//! An item's key names the thing and never describes it: no text, no age, no
//! count. A changed key is a new message to the owner.

use crate::engine::{Due, Engine};
use crate::escalation::{Asking, Question};
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use factory_core::error::Result;
use factory_core::event::Event;
use factory_core::operations::{Action, Exception, ExceptionKind, HealthWindow, Severity};
use factory_core::protocol::ProposalState;
use factory_core::run::{RunStatus, Trigger};
use factory_direction::budget::Reached;
use factory_direction::reporting_clock::{ClockDeadlineState, ReportingClock};
use factory_infrastructure::backup_store::Recorded;
use factory_infrastructure::environments::{EnvStatus, EnvironmentCard, Tier};
use factory_kernel::{BackupFact, BridgeProblem, ChannelBridge, ChannelDeliveriesFact, ClockDeadlineKind, DateSource, ImportantDateEntry, RenewalMilestone};
use factory_process::intake::{IntakeBoard, IntakeCard, SecurityState};
use factory_process::owner_messages::sync::Gathered;
use factory_process::owner_messages::{self as om, encode_segment, inbox_href, route, short_digest, task_href, Class, OwnerItem};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tokio::time::Instant;

/// How often the outbox looks by itself. A run that stops to ask is looked
/// at sooner, on its event.
const EVERY: std::time::Duration = std::time::Duration::from_secs(15);
/// How long an event is given company before the look it asks for: one turn's
/// end is often several of them.
const AFTER_AN_EVENT: std::time::Duration = std::time::Duration::from_secs(3);
/// The sources that change by the hour and cost more to ask.
const SLOW_EVERY: std::time::Duration = std::time::Duration::from_secs(60);
/// A deadline of the reporting clock is urgent from here on.
const DEADLINE_NEAR_HOURS: i64 = 6;
/// A server is down once it has been for this long: one check that timed out
/// wakes nobody.
const DOWN_MINUTES: i64 = 2;
/// A bridge calls every other second. With a message waiting for it, it is
/// silent after this long, and after the other one in any case.
const BRIDGE_SILENT_WAITED_FOR_MINUTES: i64 = 5;
const BRIDGE_SILENT_MINUTES: i64 = 15;

/// An item of `source` with everything that is often empty left empty.
fn item(source: &str, kind: &str, key: String, class: Class, title: String, text: String, since: DateTime<Utc>) -> OwnerItem {
    OwnerItem {
        key,
        kind: kind.into(),
        source: source.into(),
        class,
        severity: None,
        scope: None,
        task_id: None,
        run_id: None,
        agent: None,
        title,
        text,
        href: String::new(),
        since,
        asked: None,
        choice: None,
        actions: Vec::new(),
        recommendation: None,
        tried: None,
        why_owner: None,
        also_of: Vec::new(),
    }
}

/// A time in a text, on the wall clock the owner reads.
fn shown(at: DateTime<Utc>, tz: Tz) -> String {
    at.with_timezone(&tz).format("%Y-%m-%d %H:%M").to_string()
}

/// A time in a key: the same characters whatever the configuration says.
fn slot(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%MZ").to_string()
}

// ============================================================== the sources

/// The attention queue, but for what it only noticed. `turns` says of its
/// blocked runs whose turn they are; one that is not the owner's is not in
/// the result. Of a run that failed with its question open it says which
/// question that is.
fn from_operations(attention: &[Exception], turns: &BTreeMap<String, Asking>) -> Vec<OwnerItem> {
    let mut items = Vec::new();
    let mut keys = BTreeSet::new();
    for e in attention.iter().filter(|e| !e.observation) {
        let question = match e.run_id.as_ref().and_then(|run| turns.get(run)) {
            Some(Asking::Held) if e.kind == ExceptionKind::Blocked => continue,
            Some(Asking::Owner(question)) => Some(question),
            Some(Asking::Nothing | Asking::Held) | None => None,
        };
        if let Some(item) = from_exception(e, question) {
            // Two agents on one credential are one thing to renew.
            if keys.insert(item.key.clone()) {
                items.push(item);
            }
        }
    }
    items
}

fn from_exception(e: &Exception, question: Option<&Question>) -> Option<OwnerItem> {
    let run = e.run_id.as_deref().unwrap_or_default();
    let task = e.task_id.as_deref().unwrap_or_default();
    let scope = e.scope.as_deref();
    let named = e.title.as_deref().unwrap_or_default();
    let agent = e.agent.as_deref().unwrap_or_default();
    let whose = format!("{}/{agent}", scope.unwrap_or_default());
    let agent_href = || match scope {
        Some(s) => format!("#{0}/harn/roster/agent/{0}/{1}", encode_segment(s), encode_segment(agent)),
        None => inbox_href(None),
    };
    let task_href = || if task.is_empty() { inbox_href(scope) } else { task_href(scope, task) };

    let mut kind = e.kind.as_str();
    let (key, title, href) = match e.kind {
        ExceptionKind::Blocked if e.actions.contains(&Action::Approve) => {
            kind = om::KIND_APPROVAL;
            (format!("approval:{run}"), named.to_string(), task_href())
        }
        ExceptionKind::Blocked if e.actions.contains(&Action::AcceptRework) => (format!("rework:{run}"), named.to_string(), task_href()),
        ExceptionKind::Blocked => {
            let asked = question.map_or_else(|| short_digest(&e.reason), |q| q.key.clone());
            (format!("blocked:{run}:{asked}"), named.to_string(), task_href())
        }
        // It went down while it waited for its answer, and waits for it
        // still: the question that was asked already, not another thing.
        ExceptionKind::FailedExhausted if question.is_some() => {
            let asked = question.map(|q| q.key.as_str()).unwrap_or_default();
            (format!("blocked:{run}:{asked}"), named.to_string(), task_href())
        }
        ExceptionKind::FailedExhausted => (format!("failed_exhausted:{run}"), named.to_string(), task_href()),
        ExceptionKind::Aging => (format!("aging:{run}"), named.to_string(), task_href()),
        ExceptionKind::SuspectedStuck => (format!("suspected_stuck:{run}"), named.to_string(), task_href()),
        ExceptionKind::ScheduleLate => (format!("schedule_late:{task}:{}", slot(e.slot.unwrap_or(e.since))), named.to_string(), task_href()),
        // By the day the newest gap was recorded: the entry stays until the
        // schedule works again (#492), and one that missed slots on another
        // day is news. By the day and not by the gap, as a task may pass over
        // every other slot.
        ExceptionKind::ScheduleMissed => {
            (format!("schedule_missed:{task}:{}", e.since.format("%Y-%m-%d")), named.to_string(), task_href())
        }
        ExceptionKind::LivenessLost => (format!("liveness_lost:{whose}"), format!("Agent {agent}"), agent_href()),
        ExceptionKind::HarnessUnhealthy => (format!("harness_unhealthy:{named}"), format!("Harness {agent}"), inbox_href(None)),
        ExceptionKind::SandboxNotReady => (format!("sandbox_not_ready:{whose}"), format!("Sandbox of agent {agent}"), agent_href()),
        ExceptionKind::SandboxImageStale => (format!("sandbox_image_stale:{whose}"), format!("Sandbox image of agent {agent}"), agent_href()),
        ExceptionKind::CredentialExpiring => (format!("credential_expiring:{named}"), format!("Credential {named}"), inbox_href(scope)),
        ExceptionKind::TriggeredSignpost => return None,
    };
    let text = match (e.kind, question) {
        (ExceptionKind::Blocked, Some(q)) if kind != om::KIND_APPROVAL => q.text.clone(),
        _ => e.reason.clone(),
    };
    let mut item = item(om::SOURCE_OPERATIONS, kind, key, route::class_of(e.kind), title, text, e.since);
    item.severity = Some(e.severity);
    item.scope = e.scope.clone();
    item.task_id = e.task_id.clone();
    item.run_id = e.run_id.clone();
    item.agent = e.agent.clone();
    item.href = href;
    item.asked = question.map(|q| q.asked.clone()).or_else(|| e.asked.clone());
    item.choice = e.choice();
    item.actions = e.actions.clone();
    item.why_owner = question.and_then(|q| q.why.clone());
    // Blocked, and nobody asked anything: a prompt its harness shows. There
    // is no question a reply could answer.
    if kind == ExceptionKind::Blocked.as_str() && question.is_none() {
        item.actions.retain(|a| *a != Action::Answer);
    }
    Some(item)
}

/// The legal deadlines that are near or past. Neither the vulnerability nor
/// the report's title goes out: the link leads to both.
fn from_clock(clock: &ReportingClock, tz: Tz) -> Vec<OwnerItem> {
    let mut items = Vec::new();
    for entry in clock.items.iter().filter(|i| i.excluded.is_none()) {
        for d in &entry.deadlines {
            let near = clock.now + Duration::hours(DEADLINE_NEAR_HOURS) >= d.due_at;
            let text = match d.state {
                ClockDeadlineState::Overdue => format!("It was due by {} and is not recorded as sent.", shown(d.due_at, tz)),
                ClockDeadlineState::Due if near => format!("It is due by {}.", shown(d.due_at, tz)),
                _ => continue,
            };
            let what = match d.deadline {
                ClockDeadlineKind::EarlyWarning => "early warning (24 hours)",
                ClockDeadlineKind::Notification => "notification (72 hours)",
                ClockDeadlineKind::FinalReport => "final report (14 days)",
            };
            let key = format!("deadline:{}:{}:{}", entry.item, d.deadline, d.state);
            let since = if d.state == ClockDeadlineState::Overdue { d.due_at } else { entry.awareness_at };
            let mut item = item(om::SOURCE_CLOCK, om::KIND_DEADLINE, key, Class::Urgent, format!("CRA report: {what}"), text, since);
            item.severity = Some(Severity::High);
            item.scope = Some(entry.scope.clone());
            item.href = inbox_href(Some(&entry.scope));
            items.push(item);
        }
    }
    items
}

/// The dates whose next step has come. `credentials` are the (scope, agent,
/// provider) the attention queue reports already.
fn from_dates(entries: &[ImportantDateEntry], credentials: &BTreeSet<(String, String, String)>, tz: Tz) -> Vec<OwnerItem> {
    let mut items = Vec::new();
    for entry in entries.iter().filter(|e| !e.resolved) {
        let o = &entry.observation;
        let Some(milestone) = entry.milestone else { continue };
        // The reporting clock says its own.
        if matches!(o.source, DateSource::CraDeadline | DateSource::PolicyAttestation) {
            continue;
        }
        let said_already = |d: &factory_kernel::DateDependency| {
            let part = |p: &Option<String>| p.clone().unwrap_or_default();
            credentials.contains(&(part(&d.scope), part(&d.agent), part(&d.provider)))
        };
        if o.source == DateSource::Openshell && o.affects.iter().any(said_already) {
            continue;
        }
        let (step, class) = match milestone {
            RenewalMilestone::Lead => ("lead", Class::Update),
            RenewalMilestone::SevenDays => ("seven_days", Class::Update),
            RenewalMilestone::ScheduledRun => ("scheduled_run", Class::Update),
            RenewalMilestone::OneDay => ("one_day", Class::Question),
            RenewalMilestone::Expired => ("expired", Class::Question),
        };
        let when = match o.expires_at {
            Some(at) if milestone == RenewalMilestone::Expired => format!("expired on {}", shown(at, tz)),
            Some(at) => format!("expires on {}", shown(at, tz)),
            None => "expires soon".to_string(),
        };
        let mut text = format!("It {when}.");
        let mut also_of = Vec::new();
        if milestone == RenewalMilestone::ScheduledRun {
            if let Some(run) = entry.scheduled_risks.first() {
                text.push_str(&format!(" The scheduled run of {:?} comes after that.", run.title));
                also_of.push(run.scope.clone());
            }
        }
        if !o.renew.trim().is_empty() {
            text.push_str(&format!(" To renew it: {}", o.renew.trim()));
        }
        let since = o.expires_at.map_or(o.attempted_at, |at| match milestone {
            RenewalMilestone::Expired => at,
            _ => at - Duration::seconds(o.lead_seconds.min(i64::MAX as u64 / 2_000) as i64),
        });
        let mut item = item(om::SOURCE_DATES, om::KIND_DATE, format!("date:{}:{step}", o.id), class, o.name.clone(), text, since);
        item.scope = o.scope.clone();
        item.also_of = also_of;
        item.href = format!("#all/infra/dates/date/{}", encode_segment(&o.id));
        items.push(item);
    }
    items
}

/// The environments that do not answer.
fn from_environments(cards: &[EnvironmentCard], now: DateTime<Utc>, tz: Tz) -> Vec<OwnerItem> {
    cards
        .iter()
        .filter(|c| c.declared && !c.paused && c.status == EnvStatus::Down)
        .filter_map(|card| {
            let since = card.status_since.filter(|at| *at + Duration::minutes(DOWN_MINUTES) <= now)?;
            let class = if card.tier == Tier::Production { Class::Urgent } else { Class::Update };
            let text = format!("No check has reached it since {}.", shown(since, tz));
            let mut item =
                item(om::SOURCE_ENVIRONMENTS, om::KIND_SERVER, format!("server:{}", card.name), class, format!("{} is down", card.name), text, since);
            item.severity = Some(if class == Class::Urgent { Severity::High } else { Severity::Medium });
            item.scope = Some(card.scope.clone());
            item.href = format!("#{}/proc/environments", encode_segment(&card.scope));
            Some(item)
        })
        .collect()
}

/// The budgets that reached a step (`#471`): the highest one of each, and the
/// month is in the key, so that every step is said once a month. Work that is
/// held back is a question: the owner can let it go on.
fn from_budgets(reached: &[Reached], now: DateTime<Utc>, tz: Tz) -> Vec<OwnerItem> {
    let mut items = Vec::new();
    for Reached { budget, step, named, month } in reached {
        let hold = budget.hold.as_ref().filter(|hold| hold.released.is_none());
        // Released, the limit is not a thing to answer any more; a step the
        // budget names is still one to know of.
        if hold.is_none() && !named {
            continue;
        }
        let least = if budget.assessment.lower_bound { "At least " } else { "" };
        let limit = budget.monthly_usd.unwrap_or_default();
        let mut text = format!("{least}{step}% of the ${limit:.2} for {month} is used. Counted: {}.", budget.counts.words());
        if let Some(hold) = hold {
            text.push_str(&format!(
                " No new run starts in {} before {}, and what is running finishes. You can release one task, or the budget for the rest of the month.",
                budget.scope,
                shown(hold.until, tz)
            ));
        }
        let class = if hold.is_some() { Class::Question } else { Class::Update };
        let title = format!("The budget of {}", budget.scope);
        let mut item = item(om::SOURCE_BUDGET, om::KIND_BUDGET, format!("budget:{}:{month}:{step}", budget.id), class, title, text, now);
        item.severity = Some(if hold.is_some() { Severity::High } else { Severity::Medium });
        item.scope = Some(budget.scope.clone());
        item.href = format!("#{}/dir/budget", encode_segment(&budget.scope));
        items.push(item);
    }
    items
}

/// The state of the backup, in at most two items: the archive, and the last
/// test of one.
fn from_backup(fact: &BackupFact, recorded: &[Recorded], tz: Tz) -> Vec<OwnerItem> {
    if !fact.configured {
        return Vec::new();
    }
    let href = "#all/infra/backup".to_string();
    let new = |what: &str, title: &str, text: String, since| {
        let mut item = item(om::SOURCE_BACKUP, om::KIND_BACKUP, format!("backup:{what}"), Class::Question, title.into(), text, since);
        item.severity = Some(Severity::High);
        item.href = href.clone();
        item
    };
    let failure = recorded.iter().filter(|r| !matches!(r, Recorded::Verified { .. })).max_by_key(|r| r.at()).and_then(|newest| match newest {
        Recorded::Failed { failure } => Some(failure),
        _ => None,
    });
    let mut items = Vec::new();
    if fact.recent.is_none() {
        items.push(new("run", "Backup", "The place the backups are kept cannot be reached.".into(), fact.at));
    } else if let Some(failure) = failure {
        items.push(new("run", "Backup", format!("The last backup failed: {}", failure.reason), failure.at));
    } else if let (Some(false), Some(newest)) = (fact.recent, fact.newest) {
        items.push(new("run", "Backup", format!("There has been none since {}.", shown(newest, tz)), newest));
    }
    if let Some(tested) = fact.last_verified.as_ref().filter(|v| !v.ok) {
        items.push(new("verify", "Test of the backup", format!("The backup {} could not be read back.", tested.snapshot), tested.at));
    }
    items
}

/// What came in and waits for a person: for a look, for a decision, or for
/// the word on whether it is a security report.
fn from_intake(board: &IntakeBoard) -> Vec<OwnerItem> {
    let new = |card: &IntakeCard, what: &str, class, text: &str, since| {
        let mut item = item(om::SOURCE_INTAKE, om::KIND_INTAKE, format!("intake:{}:{what}", card.id), class, card.title.clone(), text.into(), since);
        item.scope = Some(card.scope.clone());
        item.task_id = Some(card.id.clone());
        item.href = task_href(Some(&card.scope), &card.id);
        item
    };
    let mut items = Vec::new();
    for card in board.columns.received.iter().filter(|c| c.triage_task.is_none() || c.triage_task_ended) {
        items.push(new(card, "received", Class::Update, "It came in and nobody has looked at it yet.", card.received_at));
    }
    for card in board.columns.triaging.iter().filter(|c| c.triage.is_some() && c.decision.is_none()) {
        items.push(new(card, "decision", Class::Update, "It has been assessed and waits for your decision.", card.received_at));
    }
    for card in board.columns.received.iter().chain(&board.columns.triaging).chain(&board.columns.needs_info) {
        if let Some(flag) = card.security.as_ref().filter(|f| f.state == SecurityState::Possible) {
            items.push(new(card, "security", Class::Question, "It may be a security report. Confirm or dismiss it: a deadline may run.", flag.flagged_at));
        }
    }
    items
}

/// The bridges that are silent, or say that they cannot do their work. Of a
/// channel in `used`, or with something waiting: one that nothing is sent on
/// needs no bridge.
fn from_bridges(bridges: &[ChannelBridge], used: &BTreeSet<&str>, now: DateTime<Utc>, tz: Tz) -> Vec<OwnerItem> {
    let silent = |b: &ChannelBridge| {
        let least = if b.waiting > 0 { BRIDGE_SILENT_WAITED_FOR_MINUTES } else { BRIDGE_SILENT_MINUTES };
        b.quiet_since + Duration::minutes(least) <= now
    };
    bridges
        .iter()
        .filter(|b| b.waiting > 0 || used.contains(b.channel.as_str()))
        .filter_map(|b| {
            let name = &b.channel;
            let (title, text) = match b.problem {
                _ if silent(b) => (
                    format!("The bridge of {name} is silent"),
                    format!(
                        "Nothing has been heard of it since {}, so nothing is sent on {name} and no reply arrives. \
                         Start it in a terminal of your own session: factory bridge imessage --channel {name}",
                        shown(b.quiet_since, tz)
                    ),
                ),
                Some(BridgeProblem::CannotRead) => (
                    format!("The bridge of {name} cannot read"),
                    "It may not read the database of Messages, so it sees no reply and no receipt. \
                     Give the terminal it runs in Full Disk Access, in System Settings under Privacy & Security."
                        .into(),
                ),
                Some(BridgeProblem::CannotSend) => (
                    format!("The bridge of {name} cannot send"),
                    "Messages took nothing from it several times in a row. Look whether Messages is open and signed in, \
                     and whether the terminal may control it, in System Settings under Privacy & Security, Automation."
                        .into(),
                ),
                None => return None,
            };
            let mut item = item(om::SOURCE_BRIDGE, om::KIND_BRIDGE, format!("{}:{name}", om::KIND_BRIDGE), Class::Urgent, title, text, b.quiet_since);
            item.severity = Some(Severity::High);
            item.href = inbox_href(None);
            Some(item)
        })
        .collect()
}

// =============================================================== the gather

/// The sources a quick look leaves out.
const SLOW: [&str; 6] =
    [om::SOURCE_CLOCK, om::SOURCE_DATES, om::SOURCE_ENVIRONMENTS, om::SOURCE_SKILLS, om::SOURCE_BACKUP, om::SOURCE_BUDGET];

impl Engine {
    /// Everything the owner should hear of now. A source that does not
    /// answer, or that a quick look (`slow: false`) does not ask, is in
    /// `unread`: not hearing of a thing is not hearing that it is over.
    pub(crate) async fn owner_items(&self, slow: bool, now: DateTime<Utc>) -> Gathered {
        let tz = self
            .factory_snapshot()
            .config
            .notifications
            .as_ref()
            .and_then(|n| factory_kernel::schedule_grid::timezone(n.timezone()).ok())
            .unwrap_or(Tz::UTC);
        let mut out = Gathered::default();
        let mut take = |source: &str, found: Result<Vec<OwnerItem>>| match found {
            Ok(items) => out.items.extend(items),
            Err(e) => {
                tracing::warn!(source, "what the owner should hear of could not be read: {e}");
                out.unread.insert(source.to_string());
            }
        };
        let (operations, credentials) = match self.owner_items_of_operations(now).await {
            Ok((items, credentials)) => (Ok(items), credentials),
            Err(e) => (Err(e), BTreeSet::new()),
        };
        take(om::SOURCE_OPERATIONS, operations);
        let bridges = crate::facts::Facts::<factory_kernel::People>::new(self).get::<ChannelDeliveriesFact>(&now).await;
        let config = &self.factory_snapshot().config;
        let used = config.notifications.as_ref().map(|n| n.channels()).unwrap_or_default();
        take(om::SOURCE_BRIDGE, bridges.map(|fact| from_bridges(&fact.bridges, &used, now, tz)));
        take(om::SOURCE_INTAKE, self.l4_service().intake_board(None).await.map(|board| from_intake(&board)));
        if slow {
            let l6 = self.l6_service();
            take(om::SOURCE_CLOCK, l6.policy_clock(None).await.map(|clock| from_clock(&clock, tz)));
            take(om::SOURCE_BUDGET, l6.budgets_reached(now).await.map(|reached| from_budgets(&reached, now, tz)));
            take(om::SOURCE_DATES, self.important_dates(None).await.map(|r| from_dates(&r.entries, &credentials, tz)));
            let environments = crate::facts::infrastructure_environments(self).recent(now).await;
            take(om::SOURCE_ENVIRONMENTS, environments.map(|cards| from_environments(&cards, now, tz)));
            take(om::SOURCE_SKILLS, self.owner_items_of_skills().await);
            let backup = self.l1_service().backup_provider().capture(now).await;
            take(om::SOURCE_BACKUP, backup.map(|c| from_backup(&factory_infrastructure::backup_facts::fact(&c), &c.recorded, tz)));
        } else {
            out.unread.extend(SLOW.map(String::from));
        }
        out
    }

    /// The attention queue's items, and the credentials it speaks of.
    async fn owner_items_of_operations(&self, now: DateTime<Utc>) -> Result<(Vec<OwnerItem>, BTreeSet<(String, String, String)>)> {
        let mut report = self.operations_report(None, HealthWindow::Week, false).await?;
        let l4 = self.l4_service();
        // A decision that takes long ends with `max_wait` at the latest, and
        // what it is about is the owner's then: that is what they hear.
        let mut slow_decisions = BTreeSet::new();
        for task in report.attention.iter().filter(|e| e.kind == ExceptionKind::Aging).filter_map(|e| e.task_id.as_ref()) {
            if l4.is_decision_task(task).await? {
                slow_decisions.insert(task.clone());
            }
        }
        report.attention.retain(|e| e.kind != ExceptionKind::Aging || !e.task_id.as_ref().is_some_and(|t| slow_decisions.contains(t)));
        let mut turns = BTreeMap::new();
        let may_ask = [ExceptionKind::Blocked, ExceptionKind::FailedExhausted];
        for e in report.attention.iter().filter(|e| may_ask.contains(&e.kind) && e.actions.contains(&Action::Answer)) {
            let Some(run) = &e.run_id else { continue };
            turns.insert(run.clone(), l4.asking(run, now).await?);
        }
        let suffix = factory_environment::openshell::instance_suffix(&self.factory_snapshot().config.instance.id);
        let credentials = report
            .attention
            .iter()
            .filter(|e| e.kind == ExceptionKind::CredentialExpiring)
            .map(|e| {
                // The dates call a credential what the gateway calls it.
                let on_the_gateway = factory_environment::openshell::managed_name(e.title.as_deref().unwrap_or_default(), &suffix);
                (e.scope.clone().unwrap_or_default(), e.agent.clone().unwrap_or_default(), on_the_gateway)
            })
            .collect();
        Ok((from_operations(&report.attention, &turns), credentials))
    }

    async fn owner_items_of_skills(&self) -> Result<Vec<OwnerItem>> {
        let open = self.l3_service().skill_proposals(None, Some(ProposalState::Open)).await?;
        Ok(open
            .into_iter()
            .map(|p| {
                let mut item = item(
                    om::SOURCE_SKILLS,
                    om::KIND_SKILL_PROPOSAL,
                    format!("skill_proposal:{}", p.id),
                    Class::Update,
                    format!("A change to the skill {} is proposed", p.skill),
                    p.summary,
                    p.filed_at,
                );
                item.href = format!("#{}/dash/inbox/skill/{}", encode_segment(&p.scope), encode_segment(&p.id));
                item.scope = Some(p.scope);
                item
            })
            .collect())
    }
}

// =============================================================== the worker

/// The outbox's own loop: look, send what is due, and wait for the next
/// tick, for a run that stops, or for a message put in by hand. A send that
/// hangs holds up nothing but the next look.
pub(crate) async fn run(engine: Arc<Engine>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut bus = engine.shared.bus.subscribe();
    let mut looked: Option<Instant> = None;
    let mut off = false;
    // The daily report, one at a time and beside everything else: its mail
    // server may take minutes to answer. It ends with this.
    let mut report = tokio::task::JoinSet::new();
    loop {
        let now = Utc::now();
        let done = if engine.factory_snapshot().config.notifications.is_some() {
            off = false;
            let slow = looked.is_none_or(|at| at.elapsed() >= SLOW_EVERY);
            if slow {
                looked = Some(Instant::now());
            }
            let gathered = engine.owner_items(slow, now).await;
            let passed = engine.l4_service().outbox_pass(gathered, now).await;
            while let Some(ended) = report.try_join_next() {
                match ended {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => tracing::warn!("the daily report: {e}"),
                    Err(e) => tracing::warn!("the daily report: {e}"),
                }
            }
            // After the pass: what was just settled does not need the owner,
            // and what is urgent is on its way already.
            if report.is_empty() {
                let engine = engine.clone();
                report.spawn(async move { engine.send_daily_report(Utc::now()).await });
            }
            passed.map(|decisions| {
                // The orchestrator's decision tasks: dispatching one takes a
                // while, and nothing here waits for it.
                for task in decisions {
                    engine.l4_spawner().spawn_start_run_due(task, Trigger::Manual, Due::now());
                }
            })
        } else if !off {
            // Once: what a block that was taken out of the file left behind.
            off = true;
            looked = None;
            engine.l4_service().outbox_off(now).await
        } else {
            Ok(())
        };
        if let Err(e) = done {
            tracing::warn!("the outbox: {e}");
        }

        let tick = tokio::time::sleep(EVERY);
        tokio::pin!(tick);
        let outbox = engine.l4_service();
        loop {
            tokio::select! {
                _ = &mut tick => break,
                _ = outbox.outbox_woken() => break,
                event = bus.recv() => match event {
                    Ok(Event::RunUpdated { run }) if matches!(run.status, RunStatus::Blocked | RunStatus::Failed) => {
                        let soon = Instant::now() + AFTER_AN_EVENT;
                        if soon < tick.deadline() {
                            tick.as_mut().reset(soon);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    _ => {}
                },
                _ = shutdown.changed() => if *shutdown.borrow() { return },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const NOW: &str = "2026-11-02T09:00:00Z";

    fn at(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    /// An exception as the queue writes one, with `more` over it.
    fn exception(kind: &str, more: Value) -> Exception {
        let mut value = json!({
            "kind": kind, "severity": "high", "scope": "demo", "task_id": "t1", "title": "Import", "since": NOW, "age_s": 0.0,
            "reason": "why", "actions": [] });
        value.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        serde_json::from_value(value).unwrap()
    }

    fn question(text: &str, asked: &str) -> Question {
        Question { asked: asked.into(), key: asked.into(), text: text.into(), why: None }
    }

    /// The ages, counts and words of a thing move while it is the same thing;
    /// what makes it another thing is in the key.
    #[test]
    fn a_key_holds_while_the_thing_does_and_says_nothing_of_it() {
        let key = |e: &Exception, q: Option<&Question>| from_exception(e, q).unwrap().key;
        let blocked = exception("blocked", json!({ "run_id": "r1", "actions": ["answer", "cancel"] }));
        assert_eq!(key(&blocked, Some(&question("Which region, Frankfurt?", "0a1b2c3d"))), "blocked:r1:0a1b2c3d");
        let prompt = key(&blocked, None);
        assert!(prompt.starts_with("blocked:r1:") && !prompt.contains("why"), "{prompt}");

        for (kind, more, expected) in [
            ("blocked", json!({ "run_id": "r1", "actions": ["approve", "reject", "cancel"] }), "approval:r1"),
            ("blocked", json!({ "run_id": "r1", "actions": ["accept_rework", "cancel"] }), "rework:r1"),
            ("failed_exhausted", json!({ "run_id": "r1" }), "failed_exhausted:r1"),
            ("aging", json!({ "run_id": "r1" }), "aging:r1"),
            ("suspected_stuck", json!({ "run_id": "r1" }), "suspected_stuck:r1"),
            ("schedule_late", json!({ "slot": "2026-11-02T08:30:00Z" }), "schedule_late:t1:2026-11-02T08:30Z"),
            ("schedule_missed", json!({ "slot": "2026-10-30T08:30:00Z", "since": "2026-11-02T08:30:00Z" }), "schedule_missed:t1:2026-11-02"),
            ("liveness_lost", json!({ "agent": "lead" }), "liveness_lost:demo/lead"),
            ("harness_unhealthy", json!({ "agent": "codex", "title": "codex-bin", "scope": null }), "harness_unhealthy:codex-bin"),
            ("sandbox_not_ready", json!({ "agent": "lead" }), "sandbox_not_ready:demo/lead"),
            ("sandbox_image_stale", json!({ "agent": "lead" }), "sandbox_image_stale:demo/lead"),
            ("credential_expiring", json!({ "agent": "lead", "title": "github" }), "credential_expiring:github"),
        ] {
            let e = exception(kind, more.clone());
            let item = from_exception(&e, None).unwrap();
            assert_eq!(item.key, expected);
            assert!(item.href.starts_with('#') && !item.title.is_empty() && om::kinds().contains(&item.kind.as_str()), "{kind}: {item:?}");
            let mut later = e.clone();
            (later.reason, later.age_s) = ("said otherwise".into(), 900.0);
            assert_eq!(key(&later, None), expected);
        }
    }

    #[test]
    fn what_is_held_back_or_only_noticed_is_no_item_and_one_credential_is_one() {
        let blocked = exception("blocked", json!({ "run_id": "r1", "actions": ["answer", "cancel"] }));
        let held = BTreeMap::from([("r1".to_string(), Asking::Held)]);
        let credential = |agent: &str| exception("credential_expiring", json!({ "agent": agent, "title": "github" }));
        let items = from_operations(
            &[blocked, exception("triggered_signpost", json!({ "observation": true })), credential("lead"), credential("scout")],
            &held,
        );
        assert_eq!(items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(), ["credential_expiring:github"]);
    }

    #[test]
    fn a_block_nobody_asked_anything_about_offers_no_answer() {
        let prompt = exception("blocked", json!({ "run_id": "r1", "actions": ["answer", "cancel"] }));
        assert!(!from_exception(&prompt, None).unwrap().is_answerable());
        let asked = from_exception(&prompt, Some(&question("Which region?", "0a1b2c3d"))).unwrap();
        assert!(asked.is_answerable() && asked.text == "Which region?");
    }

    #[test]
    fn a_deadline_is_urgent_when_it_is_near_or_past_and_names_no_vulnerability_in_its_words() {
        let clock: ReportingClock = serde_json::from_value(json!({ "now": NOW, "items": [
            { "item": { "kind": "finding", "scope": "demo", "vulnerability": "CVE-2026-1" }, "scope": "demo", "awareness_at": "2026-11-01T10:00:00Z",
              "deadlines": [
                { "deadline": "early_warning", "due_at": "2026-11-02T10:00:00Z", "state": "due" },
                { "deadline": "notification", "due_at": "2026-11-04T10:00:00Z", "state": "due" },
                { "deadline": "final_report", "due_at": "2026-11-02T08:00:00Z", "state": "overdue" } ] },
            { "item": { "kind": "report", "item": "t9" }, "scope": "demo", "awareness_at": NOW, "excluded": "not affected",
              "deadlines": [ { "deadline": "early_warning", "due_at": "2026-11-01T10:00:00Z", "state": "overdue" } ] } ] }))
        .unwrap();
        let items = from_clock(&clock, "Europe/Berlin".parse().unwrap());
        assert_eq!(
            items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            ["deadline:finding:demo:CVE-2026-1:early_warning:due", "deadline:finding:demo:CVE-2026-1:final_report:overdue"]
        );
        assert!(items.iter().all(|i| i.class == Class::Urgent && !format!("{}{}", i.title, i.text).contains("CVE")));
        assert_eq!(items[0].text, "It is due by 2026-11-02 11:00.");
    }

    fn date(id: &str, source: &str, milestone: Value, more: Value) -> ImportantDateEntry {
        let mut observation = json!({
            "id": id, "name": "Weather key", "kind": "credential", "scope": "demo", "expires_at": "2026-11-03T09:00:00Z", "no_expiry": false,
            "basis": "observed", "source": source, "detail": "", "observed_at": null, "attempted_at": NOW, "issue": null, "affects": [],
            "lead_seconds": 86400, "renew": "ask the vendor", "owner": "owner" });
        observation.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        serde_json::from_value(json!({
            "observation": observation, "declared_expires_at": null, "declared_no_expiry": false, "conflict": false, "state": "due_soon",
            "milestone": milestone, "scheduled_risks": [], "href": "", "resolved": false })).unwrap()
    }

    #[test]
    fn a_date_is_one_item_per_milestone_and_a_question_from_the_last_day_on() {
        let none = BTreeSet::new();
        let steps = |entry| from_dates(&[entry], &none, Tz::UTC).into_iter().map(|i| (i.key, i.class)).collect::<Vec<_>>();
        assert_eq!(steps(date("k", "declaration", json!("lead"), json!({}))), [("date:k:lead".to_string(), Class::Update)]);
        assert_eq!(steps(date("k", "declaration", json!("one_day"), json!({}))), [("date:k:one_day".to_string(), Class::Question)]);
        assert!(steps(date("k", "declaration", Value::Null, json!({}))).is_empty());
        assert!(steps(date("k", "cra_deadline", json!("expired"), json!({}))).is_empty(), "the clock says its own");
        let said = from_dates(&[date("k", "declaration", json!("expired"), json!({}))], &none, Tz::UTC).remove(0);
        assert_eq!(said.text, "It expired on 2026-11-03 09:00. To renew it: ask the vendor");
    }

    /// The title of a scheduled task is its own scope's words, and not the
    /// credential's: whoever is kept from that scope is kept from the text.
    #[test]
    fn a_date_that_names_a_scheduled_task_says_whose_words_it_holds() {
        let risk = json!([{ "task": "t1", "title": "Pay the bills", "scope": "private", "agent": "clerk", "next_run_at": "2026-11-04T09:00:00Z" }]);
        let mut entry = serde_json::to_value(date("k", "declaration", json!("scheduled_run"), json!({}))).unwrap();
        entry["scheduled_risks"] = risk;
        let item = from_dates(&[serde_json::from_value(entry).unwrap()], &BTreeSet::new(), Tz::UTC).remove(0);
        assert!(item.text.contains("Pay the bills"), "{}", item.text);
        assert_eq!((item.scope.as_deref(), item.also_of), (Some("demo"), vec!["private".to_string()]));
    }

    #[test]
    fn a_credential_the_queue_reports_is_not_reported_as_a_date_too() {
        let affects = json!({ "affects": [{ "scope": "demo", "agent": "lead", "environment": null, "provider": "github-x1", "label": "l" }] });
        let entry = date("openshell:active:github-x1", "openshell", json!("one_day"), affects);
        let reported = BTreeSet::from([("demo".to_string(), "lead".to_string(), "github-x1".to_string())]);
        assert!(from_dates(std::slice::from_ref(&entry), &reported, Tz::UTC).is_empty());
        assert_eq!(from_dates(&[entry], &BTreeSet::new(), Tz::UTC).len(), 1);
    }

    fn backup(recent: Option<bool>, newest: Option<&str>, tested: Value) -> BackupFact {
        serde_json::from_value(json!({ "at": NOW, "configured": true, "newest": newest, "recent": recent, "offsite": null, "verified": null, "last_verified": tested })).unwrap()
    }

    #[test]
    fn a_backup_is_reported_when_it_is_overdue_failed_or_cannot_be_read_back() {
        let failed: Recorded = serde_json::from_value(json!({ "kind": "failed", "failure": { "at": "2026-11-02T02:00:00Z", "trigger": "schedule", "reason": "disk full" } })).unwrap();
        let texts = |fact: BackupFact, recorded: &[Recorded]| from_backup(&fact, recorded, Tz::UTC).into_iter().map(|i| (i.key, i.text)).collect::<Vec<_>>();
        assert!(texts(backup(Some(true), Some("2026-11-02T01:00:00Z"), Value::Null), &[]).is_empty());
        assert!(texts(backup(Some(false), None, Value::Null), &[]).is_empty(), "one that has never been due is not late");
        assert_eq!(
            texts(backup(Some(false), Some("2026-10-30T01:00:00Z"), Value::Null), &[]),
            [("backup:run".to_string(), "There has been none since 2026-10-30 01:00.".to_string())]
        );
        assert_eq!(texts(backup(Some(true), Some("2026-11-02T01:00:00Z"), Value::Null), &[failed])[0].1, "The last backup failed: disk full");
        assert!(texts(backup(None, None, Value::Null), &[])[0].1.contains("cannot be reached"));
        let broken = texts(backup(Some(true), Some("2026-11-02T01:00:00Z"), json!({ "snapshot": "a", "at": NOW, "ok": false })), &[]);
        assert_eq!(broken[0].0, "backup:verify");
        let mut off = backup(None, None, Value::Null);
        off.configured = false;
        assert!(texts(off, &[]).is_empty());
    }

    #[tokio::test]
    async fn a_server_is_down_after_two_minutes_and_urgent_in_production() {
        use factory_infrastructure::environment_facts::Provider;
        use factory_infrastructure::environment_store::EnvironmentStore;
        let declarations = ["shop: { tier: production", "trial: { tier: staging"]
            .map(|text| {
                let (name, tier) = text.split_once(": { tier: ").unwrap();
                let yaml = format!("name: {name}\ntier: {tier}\nchecks:\n- {{ name: web, kind: tcp, host: 127.0.0.1, port: 1, every: 30s }}\n");
                ("demo".to_string(), serde_yaml_ng::from_str(&yaml).unwrap())
            })
            .to_vec();
        let store = EnvironmentStore::in_memory().unwrap();
        let sample = |name: &str, when: &str, ok: bool| {
            serde_json::from_value(json!({ "environment": name, "check": "web", "at": when, "ok": ok, "latency_ms": 1 })).unwrap()
        };
        for name in ["shop", "trial"] {
            for (when, ok) in [("2026-11-02T08:50:00Z", true), ("2026-11-02T08:57:00Z", false), ("2026-11-02T08:58:00Z", false)] {
                store.append_sample(sample(name, when, ok)).await.unwrap();
            }
        }
        let provider = Provider { store: &store, scopes: factory_kernel::ScopeTree::default(), declarations };
        let found = |cards: &[EnvironmentCard], now: &str| from_environments(cards, at(now), Tz::UTC).into_iter().map(|i| (i.key, i.class)).collect::<Vec<_>>();
        let cards = provider.recent(at("2026-11-02T08:58:30Z")).await.unwrap();
        assert!(found(&cards, "2026-11-02T08:58:30Z").is_empty(), "90 seconds");
        assert_eq!(found(&cards, NOW), [("server:trial".to_string(), Class::Update), ("server:shop".to_string(), Class::Urgent)]);
    }

    #[test]
    fn a_bridge_is_missed_sooner_when_something_waits_for_it_and_never_when_nobody_needs_it() {
        let bridge = |quiet_since: &str, waiting, problem| ChannelBridge { channel: "mac".into(), quiet_since: at(quiet_since), waiting, problem };
        let items = |b: ChannelBridge, used: &[&str]| from_bridges(&[b], &used.iter().copied().collect(), at(NOW), Tz::UTC);
        for (b, used, is) in [
            (bridge("2026-11-02T08:55:01Z", 1, None), true, false),
            (bridge("2026-11-02T08:55:00Z", 1, None), true, true),
            (bridge("2026-11-02T08:55:00Z", 0, None), true, false),
            (bridge("2026-11-02T08:45:00Z", 0, None), true, true),
            (bridge("2026-11-02T08:45:00Z", 0, None), false, false),
            (bridge("2026-11-02T08:45:00Z", 1, None), false, true),
            (bridge(NOW, 0, Some(BridgeProblem::CannotRead)), true, true),
        ] {
            assert_eq!(!items(b.clone(), if used { &["mac"] } else { &[] }).is_empty(), is, "{b:?}, used: {used}");
        }
        let silent = &items(bridge("2026-11-02T08:45:00Z", 2, Some(BridgeProblem::CannotSend)), &["mac"])[0];
        assert_eq!((silent.key.as_str(), silent.class, silent.about_channel()), ("bridge:mac", Class::Urgent, Some("mac")));
        assert!(silent.text.contains("since 2026-11-02 08:45") && silent.text.contains("factory bridge imessage --channel mac"), "{}", silent.text);
        assert!(items(bridge(NOW, 0, Some(BridgeProblem::CannotSend)), &["mac"])[0].title.ends_with("cannot send"));
    }
}
