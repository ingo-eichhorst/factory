//! Direct work (#476): what a standing agent does in its own conversation, kept as an ordinary task
//! with one run bound to that session. The rules and the arithmetic are pure in
//! `factory-process/src/direct.rs`.
//!
//! Nothing here may touch the conversation. A direct run has no session, and this file asks no
//! runtime for anything (what the session used is read by `standing_usage.rs`) and calls neither `finish_run` nor `close_session`, the two that do. The
//! store leaves direct runs out of `active_runs` and `runs_between`, so no watchdog, no slot count
//! and no figure meets one by accident: whoever wants them asks for `open_direct_runs` or
//! `direct_runs_between`.
//!
//! Waiting for the owner keeps the run `running` and is written down beside it. `blocked` is what
//! raises messages, escalations and decisions, and a conversation needs none of them: the question
//! is already in front of the person it is for.

use crate::engine::Engine;
use crate::l4_service::L4Service;
use chrono::{DateTime, Duration, Utc};
use factory_core::adapter::runtime::RuntimeStatus;
use factory_core::agent::AgentSession;
use factory_core::direct::{self, DirectMark, DirectRun, TrackWork, TurnEvent, WorkAnswer, WorkAsk, WorkCall};
use factory_core::error::{FactoryError, Result};
use factory_core::event::Event;
use factory_core::occupancy::StatusChange;
use factory_core::protocol::Request;
use factory_core::run::{FailKind, NewRun, Run, RunPatch, RunStatus, Trigger};
use factory_core::task::{NewTask, Task, TaskEntry, TaskPatch, TaskStatus};
use factory_core::usage::SnapshotPoint;
use factory_process::direct_figures::DirectFigures;
use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

/// How often a run that is being worked on has that written down. Every tick would be a write and
/// a reload of every open page for nothing anybody can see.
const ACTIVE_EVERY: Duration = Duration::minutes(5);
/// How far back `start` looks for the agent's last tasks.
const LOOK_BACK_DAYS: i64 = 90;

/// What L4 remembers about turns under way. In memory only: after a restart the next hook starts
/// it again, and the worst that is lost is one reminder.
#[derive(Default)]
pub(crate) struct DirectState {
    turns: Mutex<HashMap<String, Turn>>,
    /// One change at a time: a cancel and the agent's own `done` may arrive together.
    gate: tokio::sync::Mutex<()>,
    /// Runs whose session is to be asked what it has used, for `standing_usage`'s loop: nobody
    /// who opens or closes a task waits for an observer.
    to_read: Mutex<Vec<(String, SnapshotPoint)>>,
    pub(crate) wanted: tokio::sync::Notify,
}

impl DirectState {
    fn read_soon(&self, run: &Run, point: SnapshotPoint) {
        self.to_read.lock().unwrap_or_else(|p| p.into_inner()).push((run.id.clone(), point));
        self.wanted.notify_one();
    }

    pub(crate) fn take_to_read(&self) -> Vec<(String, SnapshotPoint)> {
        std::mem::take(&mut self.to_read.lock().unwrap_or_else(|p| p.into_inner()))
    }

    /// As after a restart of the daemon.
    #[cfg(test)]
    pub(crate) fn forget_turns(&self) {
        self.turns.lock().unwrap().clear();
    }
}

struct Turn {
    since: DateTime<Utc>,
    reminded: bool,
}

/// The standing agents that are to open tasks for their own work, by scope and name.
pub(crate) fn tracked_agents(factory: &factory_core::config::Factory) -> BTreeSet<(String, String)> {
    let scopes = factory.config.scopes.iter();
    let declared = scopes.flat_map(|scope| scope.declared_agents().into_iter().map(|agent| (scope.name.clone(), agent)));
    declared.filter(|(_, agent)| agent.track_work() != TrackWork::Off).map(|(scope, agent)| (scope, agent.name())).collect()
}

/// Refuse what would start direct work again, or hand it to a session of its own.
pub(crate) fn refuse_direct(task: &Task, what: &str) -> Result<()> {
    match &task.direct {
        None => Ok(()),
        Some(mark) => Err(FactoryError::BadRequest(format!(
            "this is direct work of {} in its own conversation, so it cannot be {what}; ask the agent in its chat, \
             or create a new task",
            mark.subject
        ))),
    }
}

/// An edit of direct work may change what it is called or filed under, never make it something
/// that runs, and never put words into one that keeps none.
pub(crate) fn refuse_direct_edit(task: &Task, tracking: TrackWork, patch: &TaskPatch) -> Result<()> {
    if task.direct.is_none() {
        return Ok(());
    }
    let runs = patch.schedule.is_some()
        || patch.after.is_some()
        || patch.agent.is_some()
        || patch.scope.is_some()
        || patch.runtime.is_some()
        || patch.status.is_some()
        || patch.retry.is_some();
    if runs {
        return refuse_direct(task, "scheduled, moved or given to another agent");
    }
    if tracking != TrackWork::Full && (patch.title.is_some() || patch.instructions.is_some()) {
        return Err(FactoryError::BadRequest(
            "only times are kept for this agent's work, so its tasks have no title or text of their own".into(),
        ));
    }
    Ok(())
}

impl Engine {
    /// See [`L4Service::bind_direct`].
    pub(crate) async fn bind_direct(&self, token: Option<&str>, request: Request) -> Request {
        self.l4_service().bind_direct(token, request).await
    }
}

impl L4Service<'_> {
    /// Which standing session asks, for the two requests that depend on it: direct work is only ever
    /// its own, and a task it creates points back to what it is working on. Worked out from the token,
    /// so no request can name another session. Nobody for the owner, a run, and a token nobody has.
    async fn bind_direct(&self, token: Option<&str>, request: Request) -> Request {
        if !matches!(request, Request::Work(_) | Request::TaskCreate(_)) {
            return request;
        }
        let by = match token.filter(|t| !t.is_empty()) {
            Some(token) => {
                let agents = self.state.store.agents().await.unwrap_or_default();
                agents.into_iter().find(|agent| agent.token.as_deref() == Some(token)).map(|agent| agent.id)
            }
            None => None,
        };
        match (request, by) {
            (Request::Work(mut ask), by) => {
                ask.by = by;
                Request::Work(ask)
            }
            (Request::TaskCreate(mut new), Some(subject)) => {
                new.created_from = self.open_direct(&subject).await.ok().flatten().map(|run| run.task_id);
                Request::TaskCreate(new)
            }
            (other, _) => other,
        }
    }

    /// What a request may change about direct work.
    pub(crate) async fn direct_change(&self, id: &str, patch: &mut TaskPatch) -> Result<()> {
        // The mark is the daemon's alone: with it, or without it, a task is somebody else's.
        patch.direct = None;
        let task = self.require(id).await?;
        if task.direct.is_none() {
            return Ok(());
        }
        let kept = self.state.store.runs(id, 1).await?.into_iter().next().and_then(|run| run.direct).map(|d| d.tracking);
        let tracking = self.tracking_of(&task.scope, &task.agent);
        refuse_direct_edit(&task, kept.map_or(tracking, |k| k.max(tracking)), patch)
    }

    /// How the work of this agent is tracked now: its declaration, read live.
    pub(crate) fn tracking_of(&self, scope: &str, name: &str) -> TrackWork {
        let factory = self.wiring.snapshot();
        factory
            .scope(scope)
            .ok()
            .and_then(|s| s.declared_agents().into_iter().find(|a| a.name() == name))
            .map(|a| a.track_work())
            .unwrap_or(TrackWork::Off)
    }

    /// What an agent says about its own work, or its harness about a turn. `ask.by` is the standing
    /// session the token belongs to, filled in by the daemon; no request can name another one.
    pub(crate) async fn work(&self, ask: WorkAsk) -> Result<WorkAnswer> {
        let agent = match &ask.by {
            Some(id) => self.state.store.get_agent(id).await?,
            None => None,
        };
        let Some(agent) = agent else {
            return Err(FactoryError::Denied(
                "direct work is reported by a permanent agent from its own session; a task run reports with \
                 `factory task report`, and work for somebody else is `factory task create`"
                    .into(),
            ));
        };
        let now = Utc::now();
        let allowed = self.tracking_of(&agent.scope, &agent.name);
        if let WorkCall::Turn { event } = ask.call {
            return Ok(self.turn(&agent, allowed, event, now).await);
        }
        // Said in a turn nobody told us of, such as the first after a restart. Its hooks follow, and the
        // one for this very call must not read as a new turn: that would end the wait it may ask for.
        self.turns_seen().entry(agent.id.clone()).or_insert(Turn { since: now, reminded: false });
        let _one_at_a_time = self.state.direct.gate.lock().await;
        let open = self.open_direct(&agent.id).await?;
        // The stricter of what was agreed when it was opened and what is agreed now. From here on
        // there is nothing left of a text that may not be kept: not for the store, the journal, an
        // event or the log.
        let tracking = open.as_ref().and_then(|run| run.direct.as_ref()).map_or(allowed, |d| allowed.max(d.tracking));
        let call = ask.call.keeping(tracking);
        match (call, open) {
            (WorkCall::Start { .. }, _) if allowed == TrackWork::Off => Err(FactoryError::BadRequest(
                "the work of this agent is not tracked (track_work: off), so there is no task to open".into(),
            )),
            (WorkCall::Start { .. }, Some(run)) => {
                let task = self.require(&run.task_id).await?;
                Err(FactoryError::BadRequest(format!(
                    "{:?} is still open, and a session has one task at a time. A follow-up on it belongs to it: \
                     `factory work progress`. For something new, close it first: `factory work done` or `failed`",
                    task.title
                )))
            }
            (WorkCall::Start { title, estimate_seconds }, None) => {
                self.start_work(&agent, allowed, title.as_deref(), estimate_seconds, now).await
            }
            (WorkCall::Status, None) => Ok(WorkAnswer::said("no open task")),
            (_, None) => Err(FactoryError::BadRequest(
                "there is no open task in this session; open one with `factory work start \"<title>\" --estimate 40m`".into(),
            )),
            (call, Some(run)) => self.say_work(run, call, now).await,
        }
    }

    async fn start_work(
        &self,
        agent: &AgentSession,
        tracking: TrackWork,
        title: Option<&str>,
        estimate_seconds: Option<u64>,
        now: DateTime<Utc>,
    ) -> Result<WorkAnswer> {
        let so_far = self.look_back(agent, now).await;
        let Some(seconds) = estimate_seconds.filter(|s| *s > 0) else {
            let so_far = so_far.map(|s| format!(" For comparison: {s}.")).unwrap_or_default();
            return Err(FactoryError::BadRequest(format!(
                "say how long it will take, such as --estimate 40m: the chart draws when to expect it, and the \
                 estimate is held against what it really took. Count your working time only, not waiting for an \
                 answer.{so_far}"
            )));
        };
        let title = direct::title(title, tracking).map_err(FactoryError::BadRequest)?;
        let new = NewTask {
            title,
            scope: Some(agent.scope.clone()),
            agent: Some(agent.name.clone()),
            estimate_seconds: Some(seconds),
            worktree: Some(false),
            ..Default::default()
        };
        let task = self.create_direct(new, DirectMark::working(&agent.id)).await?;
        let started = self
            .state
            .store
            .create_direct_run(
                &NewRun {
                    task_id: task.id.clone(),
                    trigger: Trigger::Direct,
                    agent: agent.name.clone(),
                    adapter: agent.agent.clone(),
                    runtime: agent.runtime.clone(),
                    // Every run has one. Nobody is given it: this run is spoken for by the session's own.
                    token: factory_core::new_token(),
                    queued_at: None,
                    scheduled_for: None,
                },
                &DirectRun::open(&agent.id, tracking, now),
            )
            .await;
        let run = match started {
            Ok(run) => run,
            Err(e) => {
                // No run, no work: a task left behind would stand as running for ever.
                let _ = self.state.store.delete(&task.id).await;
                self.wiring.bus().publish(Event::TaskDeleted { id: task.id });
                return Err(e);
            }
        };
        let patch = RunPatch {
            original_estimate: task.effective_estimate(),
            estimate_origin: task.estimate_origin.clone(),
            ..Default::default()
        };
        let run = self.state.store.update_run(&run.id, &patch).await?;
        self.entry(&task.id, TaskEntry::new("agent", "running", "working on it in its own conversation").in_run(&run.id)).await;
        self.state.direct.read_soon(&run, SnapshotPoint::Dispatch);
        self.wiring.bus().publish(Event::RunUpdated { run: run.redacted() });
        self.publish_task(&task.id).await;
        let so_far = so_far.map(|s| format!("; {s}")).unwrap_or_default();
        Ok(WorkAnswer { task: Some(task.id), ..WorkAnswer::said(format!("open: {}{so_far}", task.title)) })
    }

    /// Anything said about the open task, by the session that works on it.
    async fn say_work(&self, run: Run, call: WorkCall, now: DateTime<Utc>) -> Result<WorkAnswer> {
        let mut direct = run.direct.clone().unwrap_or_else(|| DirectRun::open("", TrackWork::Times, run.started_at));
        let answer = |text: &str| WorkAnswer { task: Some(run.task_id.clone()), ..WorkAnswer::said(text) };
        match call {
            WorkCall::Progress { text, estimate_seconds } => {
                let resumed = direct.go_on(now);
                let again = estimate_seconds.filter(|s| *s > 0).map(factory_core::task::Estimate::about);
                if let Some(again) = &again {
                    again.validate().map_err(FactoryError::BadRequest)?;
                }
                let words = again.as_ref().map(|e| format!("now expects {}", factory_core::estimates::words(e.time.expected)));
                if resumed {
                    self.entry(&run.task_id, TaskEntry::new("agent", "working", "working on it again").in_run(&run.id)).await;
                }
                for said in [words, text].into_iter().flatten() {
                    self.entry(&run.task_id, TaskEntry::new("agent", "running", said).in_run(&run.id)).await;
                }
                self.keep_direct(&run, direct, RunPatch { agent_estimate: again, ..Default::default() }).await?;
                Ok(answer("noted"))
            }
            WorkCall::Waiting { text } => {
                if direct.wait(now) || text.is_some() {
                    let said = text.unwrap_or_else(|| "waiting for an answer".into());
                    self.entry(&run.task_id, TaskEntry::new("agent", "waiting", said).in_run(&run.id)).await;
                }
                self.keep_direct(&run, direct, RunPatch::default()).await?;
                Ok(answer("waiting; the time until you work on it again does not count against the estimate"))
            }
            WorkCall::Done { text } => {
                self.end_direct(&run, RunStatus::Done, text, None, now).await?;
                Ok(answer("done"))
            }
            WorkCall::Failed { text } => {
                self.end_direct(&run, RunStatus::Failed, text, Some(FailKind::AgentFailed), now).await?;
                Ok(answer("closed as failed"))
            }
            WorkCall::Status => {
                let task = self.require(&run.task_id).await?;
                let state = match direct.waiting_since() {
                    Some(_) => "waiting for an answer",
                    None => "working",
                };
                Ok(answer(&format!("open: {} ({state})", task.title)))
            }
            WorkCall::Start { .. } | WorkCall::Turn { .. } => unreachable!("answered before a task is looked at"),
        }
    }

    fn turns_seen(&self) -> std::sync::MutexGuard<'_, HashMap<String, Turn>> {
        self.state.direct.turns.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The harness saying a turn began, used a tool or ended.
    pub(crate) async fn turn(&self, agent: &AgentSession, tracking: TrackWork, event: TurnEvent, now: DateTime<Utc>) -> WorkAnswer {
        let (due, began) = {
            let mut turns = self.turns_seen();
            match event {
                TurnEvent::Prompt => {
                    turns.insert(agent.id.clone(), Turn { since: now, reminded: false });
                    (false, true)
                }
                TurnEvent::Stop => {
                    turns.remove(&agent.id);
                    (false, false)
                }
                // A turn nobody typed for, such as one a finished background job began.
                TurnEvent::Tool => {
                    let began = !turns.contains_key(&agent.id);
                    let turn = turns.entry(agent.id.clone()).or_insert(Turn { since: now, reminded: false });
                    let due = !turn.reminded && (now - turn.since).num_seconds() >= direct::ANSWER_SECONDS;
                    (due, began)
                }
            }
        };
        if began {
            let _one_at_a_time = self.state.direct.gate.lock().await;
            if let Ok(Some(run)) = self.open_direct(&agent.id).await {
                self.works_again(&run, now).await;
            }
        }
        if !due || tracking == TrackWork::Off || !matches!(self.open_direct(&agent.id).await, Ok(None)) {
            return WorkAnswer::default();
        }
        if let Some(turn) = self.turns_seen().get_mut(&agent.id) {
            turn.reminded = true;
        }
        let remind = factory_agents::adapter::work_reminder(&self.wiring.factory_bin().display().to_string());
        WorkAnswer { remind: Some(remind), ..WorkAnswer::default() }
    }

    /// Cancel it, on a person's or an agent's word. Ends the task and nothing else: the
    /// conversation goes on and is told nothing.
    pub(crate) async fn cancel_direct(&self, run: &Run, kind: FailKind) -> Result<Run> {
        let _one_at_a_time = self.state.direct.gate.lock().await;
        self.end_direct(run, RunStatus::Cancelled, None, Some(kind), Utc::now()).await
    }

    /// End a direct run at `at`. The only way one ends.
    async fn end_direct(&self, run: &Run, status: RunStatus, text: Option<String>, kind: Option<FailKind>, at: DateTime<Utc>) -> Result<Run> {
        let run = self.require_run(&run.id).await?;
        let Some(mut direct) = run.direct.clone().filter(|_| !run.status.is_terminal()) else {
            return Err(FactoryError::BadRequest("that work has already ended".into()));
        };
        direct.go_on(at);
        let changes = self.liveness_of(&direct.subject, run.started_at).await;
        let estimate = run.original_estimate.as_ref().map(|e| e.time.expected);
        let measured = direct::measure(&direct, run.started_at, at, &changes, estimate);
        direct.worked_seconds = Some(measured.worked_seconds);
        direct.estimate_passed_at = measured.passed_at;
        let tracking = direct.tracking;
        let text = match status {
            RunStatus::Done if tracking != TrackWork::Full => Some(direct::NEUTRAL_RESULT.to_string()),
            _ => text,
        };
        let (result, error) = match status {
            RunStatus::Done => (text, None),
            _ => (None, text),
        };
        let words = match (status, kind) {
            (RunStatus::Done, _) => result.clone().unwrap_or_else(|| "done".into()),
            (_, Some(FailKind::NoResultReported)) => "nobody worked on it for a day and no result was reported".into(),
            (RunStatus::Cancelled, _) => "cancelled; the conversation goes on".into(),
            _ => error.clone().unwrap_or_else(|| "failed".into()),
        };
        let by = if matches!(kind, None | Some(FailKind::AgentFailed)) { "agent" } else { "daemon" };
        let patch = RunPatch { status: Some(status), result, error, fail_kind: kind, ended_at: Some(at), clear_token: true, ..Default::default() };
        // Up to here the turn had a task, so it has not been working without one.
        if let Some(turn) = self.turns_seen().get_mut(&direct.subject) {
            turn.since = turn.since.max(at);
        }
        let run = self.keep_direct(&run, direct, patch).await?;
        self.state.direct.read_soon(&run, SnapshotPoint::RunEnd);
        self.entry(&run.task_id, TaskEntry::new(by, status.as_str(), words).in_run(&run.id)).await;
        Ok(run)
    }

    /// Write a direct run down and let everybody see it.
    async fn keep_direct(&self, run: &Run, direct: DirectRun, patch: RunPatch) -> Result<Run> {
        let run = self.state.store.update_run(&run.id, &RunPatch { direct: Some(direct), ..patch }).await?;
        self.wiring.bus().publish(Event::RunUpdated { run: run.redacted() });
        self.mirror_to_task(&run).await;
        Ok(run)
    }

    async fn works_again(&self, run: &Run, at: DateTime<Utc>) {
        let Some(mut direct) = run.direct.clone() else { return };
        if !direct.go_on(at) {
            return;
        }
        if let Err(e) = self.keep_direct(run, direct, RunPatch::default()).await {
            tracing::warn!(run = %run.id, "could not note that direct work goes on: {e}");
            return;
        }
        self.entry(&run.task_id, TaskEntry::new("daemon", "working", "working on it again").in_run(&run.id)).await;
    }

    /// What standing agents did in their own conversations between two times.
    pub(crate) async fn direct_runs(&self, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<Run>> {
        self.state.store.direct_runs_between(from, to).await
    }

    /// Their figures for the days that end at `now`, for a scope and those under it, or for all.
    pub(crate) async fn direct_figures(&self, scope: Option<&str>, days: i64, now: DateTime<Utc>) -> Result<DirectFigures> {
        let factory = self.wiring.snapshot();
        let tracked = tracked_agents(&factory);
        let scopes: Option<BTreeSet<String>> = match scope {
            None => None,
            Some(name) => Some(factory.scope_tree().subtree_scopes(Some(name))?.1.iter().map(|s| s.name.clone()).collect()),
        };
        let who = |scope: &str, agent: &str| {
            let scope = factory.canonical_scope_name(scope);
            let asked_for = scopes.as_ref().is_none_or(|scopes| scopes.contains(&scope));
            asked_for.then(|| tracked.contains(&(scope, agent.to_string())))
        };
        factory_process::direct_figures::read(self.state.store.as_ref(), &who, now - Duration::days(days), now).await
    }

    /// The open direct task of one standing session, if it has one.
    pub(crate) async fn open_direct(&self, subject: &str) -> Result<Option<Run>> {
        let open = self.state.store.open_direct_runs().await?;
        Ok(open.into_iter().find(|run| run.direct.as_ref().is_some_and(|d| d.subject == subject)))
    }

    /// How the agent's last finished tasks compared with their estimates.
    async fn look_back(&self, agent: &AgentSession, now: DateTime<Utc>) -> Option<String> {
        let since = now - Duration::days(LOOK_BACK_DAYS);
        let mut runs = self.state.store.direct_runs_between(since, now).await.unwrap_or_default();
        let all = AgentSession::id_for(&agent.scope, &agent.name);
        runs.retain(|run| {
            run.status == RunStatus::Done && run.direct.as_ref().is_some_and(|d| d.subject.split('#').next() == Some(all.as_str()))
        });
        runs.sort_by_key(|run| std::cmp::Reverse(run.ended_at));
        let compared: Vec<(u64, u64)> = runs
            .iter()
            .filter_map(|run| Some((run.direct.as_ref()?.worked_seconds?, run.original_estimate.as_ref()?.time.expected)))
            .collect();
        direct::look_back(&compared)
    }

    /// What one session was seen doing since `from`, with the state it was in then.
    pub(crate) async fn liveness_of(&self, subject: &str, from: DateTime<Utc>) -> Vec<StatusChange> {
        let (changes, _) = self.liveness_record(from).await.unwrap_or_default();
        changes.into_iter().filter(|c| c.subject == subject).collect()
    }

    /// Once a tick, after the sessions were sampled: note which open work is being worked on, end a
    /// wait the harness does not tell us the end of, and close what nobody has worked on for a day.
    pub(crate) async fn tend_direct_work(&self, now: DateTime<Utc>) {
        let open = match self.state.store.open_direct_runs().await {
            Ok(open) if open.is_empty() => return,
            Ok(open) => open,
            Err(e) => {
                tracing::warn!("could not look at direct work: {e}");
                return;
            }
        };
        let _one_at_a_time = self.state.direct.gate.lock().await;
        let last: HashMap<String, StatusChange> =
            self.state.store.standing_status_before(now).await.unwrap_or_default().into_iter().map(|c| (c.subject.clone(), c)).collect();
        for run in open {
            // Read again under the gate: it may have ended since.
            let Ok(run) = self.require_run(&run.id).await else { continue };
            let Some(direct) = run.direct.clone().filter(|_| !run.status.is_terminal()) else { continue };
            let seen = last.get(&direct.subject);
            if seen.is_some_and(|c| c.status == RuntimeStatus::Working) {
                if let Some(asked) = direct.waiting_since() {
                    let changes = self.liveness_of(&direct.subject, asked).await;
                    if let Some(at) = direct::answered(&changes, asked, now) {
                        self.works_again(&run, at).await;
                    }
                } else if now - direct.active_at >= ACTIVE_EVERY {
                    let seen = DirectRun { active_at: now, ..direct };
                    if let Err(e) = self.state.store.update_run(&run.id, &RunPatch { direct: Some(seen), ..Default::default() }).await {
                        tracing::warn!(run = %run.id, "could not note that direct work goes on: {e}");
                    }
                }
                continue;
            }
            let gone_since = match seen.filter(|c| c.status == RuntimeStatus::Gone) {
                Some(gone) if !self.session_is_up(&direct.subject).await => Some(gone.at),
                _ => None,
            };
            if direct.stale(now, gone_since) {
                // It ended when the session was last seen working, not when somebody noticed.
                let changes = self.liveness_of(&direct.subject, run.started_at).await;
                let (work, _) = direct::working(&changes, run.started_at, now);
                let at = work.last().map_or(direct.active_at, |(_, to)| direct.active_at.max(*to));
                let ended = self.end_direct(&run, RunStatus::Cancelled, None, Some(FailKind::NoResultReported), at).await;
                if let Err(e) = ended {
                    tracing::warn!(run = %run.id, "could not close direct work nobody finished: {e}");
                }
            }
        }
    }

    /// Whether there is a session by this name, as the roster has it: after a restart of the daemon
    /// the record says gone for a moment longer.
    async fn session_is_up(&self, subject: &str) -> bool {
        // A store that cannot say is no reason to close anything.
        self.state.store.get_agent(subject).await.map_or(true, |agent| agent.is_some_and(|a| a.state.is_live()))
    }

    /// At the start: a direct task that says it is under way and has no open run. Either its end was
    /// written on the run and not on the task yet, or its `start` never got as far as a run.
    pub(crate) async fn settle_direct_orphans(&self) {
        let Ok(tasks) = self.state.store.list(&Default::default()).await else { return };
        for task in tasks.into_iter().filter(|t| t.direct.is_some() && t.status == TaskStatus::Running) {
            let Ok(runs) = self.state.store.runs(&task.id, 1).await else { continue };
            match runs.first() {
                Some(run) if run.status.is_terminal() => self.mirror_to_task(run).await,
                Some(_) => {}
                None => {
                    let patch = TaskPatch { status: Some(TaskStatus::Cancelled), ..Default::default() };
                    let _ = self.state.store.update(&task.id, &patch).await;
                }
            }
        }
    }
}
