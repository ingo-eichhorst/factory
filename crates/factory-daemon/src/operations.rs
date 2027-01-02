//! Where the Operations report is served, and the few actions it offers
//! (`#106`, the L4 Line tab and `factory stats`). Like `goals/mod.rs`
//! and `scenarios/mod.rs`: `factory_core::operations` is the pure model,
//! tested on its own, and decides what every number and exception means;
//! this module gathers what it reads from the store, the journal and the
//! config, and nothing else. It holds no state of its own -- the report is
//! computed on read, like `/api/production`, and nothing here keeps a copy.
//!
//! ## What is read, and how much
//!
//! * **Runs**: `TaskStore::runs_between` over [`HISTORY_DAYS`] (or two
//!   windows, if that is longer) -- every open run, since an open run
//!   overlaps any window that reaches now, plus every run that ended inside
//!   it. That one query is the global run listing the projection needs:
//!   enough finished runs for the pace percentiles, both health windows and
//!   a recovery that began before the current one. A failure older than the
//!   history is not in the dead set; it is history, not a thing to act on.
//! * **Open runs' journals**: `run_entries` per open run, which there are
//!   only ever a handful of -- the newest entry is the run's last word, and
//!   a blocked run's newest `blocked` entry is its reason, in its agent's
//!   own words (or the runtime's, for a block a lifecycle hook reported).
//! * **Journal-only facts**: one `TaskStore::entries_of_kinds` query for
//!   `answer` and `run_requested` entries (the owner's answers count as
//!   interventions; an agent's run requests are left out of them), so
//!   nothing walks every task's whole journal, transcripts and all.
//! * **Missed slots**: every `schedule_skipped` and `slots_seen` entry there
//!   is (`TaskStore::slot_gap_entries`), because a gap ends when the schedule
//!   works again and not when it is old ([`slot_gaps`], `#492`). For a gap
//!   from before the history above, its task's newest runs are read too.
//! * **Standing agents** as the store has them; the model judges only a
//!   permanent agent, and only on whether its session is there.
//! Scenario signposts are not a process input. The Dashboard reads L5's
//! fact directly; this report never evaluates or gathers them.
//!
//! ## Capacity, where it is declared (`#179`)
//!
//! A scope's own `max_sessions`, when it declares one, is what
//! [`Flow::sessions_max`] shows -- an agent's own cap is enforced at
//! dispatch (`Engine::capacity_for`) but is not summed into a scope figure
//! here, since two agents' caps do not add into one meaningful ceiling.
//! [`OperationsInput::capacity`] is filled from every scope's own
//! `max_sessions` (`Scope::max_sessions`, root included); a scope that
//! declares none leaves it absent -- still unknown, not a limit of zero.
//! `Flow::sessions_in_use` counts the same way admission does: a run
//! `Dispatching` or holding a session, never a session-less approval hold
//! (`#184`). A task waiting on either cap shows up in `queue_depth` as an
//! ordinary `Stage::Queued` item, aged from `Task.slot_wait.since`.
//!
//! ## Actions
//!
//! Every action the tab offers is a request that already existed, or a
//! narrow one beside it, and each is journaled with who asked and why
//! ([`Asked`]): run again (`task.run`), cancel (`task.cancel`), pause and
//! resume (`task.update`'s `schedule_paused`), skip the next slot
//! (`task.skip_next`, [`Engine::skip_next`]), say that missed slots have been
//! seen (`task.slots_seen`, [`Engine::slots_seen`], `#492`), answer a blocked run
//! (`run.answer`, [`Engine::answer_run`]), and close a task with a reason
//! or reopen it (`task.close`/`task.reopen`, [`Engine::close_task`],
//! `#122`). Nothing here starts, stops or
//! changes anything on its own -- a picture, not a controller (design §8).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use factory_core::error::{FactoryError, Result};
use factory_core::operations::{
    self, HealthWindow, OperationsInput, OperationsReport, ScopeFilter, SlotGaps,
};
use factory_core::slot_gaps;
use factory_core::adapter::agent::UpstreamOutput;
use factory_core::adapter::TaskStore;
use factory_core::choice::{self, Waiting};
use factory_core::adapter::runtime::RuntimeStatus;
use factory_core::run::{FailKind, RunStatus};
use factory_core::task::{CloseReason, Task, TaskClosure, TaskEntry, TaskFilter, TaskPatch, TaskStatus};

use crate::access::Caller;
use crate::engine::Engine;
use crate::l4_service::L4Service;
use crate::schedule;

/// How far back the report reads finished runs when the window asks for
/// less: the pace percentiles and the dead set want more history than a
/// seven-day window and its predecessor hold.
const HISTORY_DAYS: i64 = 60;

/// How much of an open run's journal is read for its last word and its
/// block reason. An open run has not written its transcript yet, and a
/// block reason older than this many lines has been talked over since.
const OPEN_RUN_ENTRIES: u32 = 50;

/// The journal kind of an answer typed into a blocked run -- what the
/// report counts as an intervention, when the owner gave it.
pub(crate) const ANSWER_KIND: &str = "answer";

/// The journal kind `task.run` writes, with who asked and the run's
/// `queued_at` -- how the report tells an agent's run from a person's.
pub(crate) const RUN_REQUESTED_KIND: &str = "run_requested";


/// Who asked for an action and why, as the journal records it: the entry's
/// `source` says whether a person or an agent asked, `data.by` which one,
/// and `data.reason` -- when one was given -- why.
pub(crate) struct Asked {
    pub by: String,
    /// The asking agent's scope, `None` for the owner (`#413`).
    pub scope: Option<String>,
    pub source: &'static str,
    pub reason: Option<String>,
}

impl Asked {
    pub(crate) fn new(caller: &Caller, reason: Option<String>) -> Self {
        Self {
            by: caller.describe(),
            scope: caller.scope().map(str::to_string),
            source: match caller {
                Caller::Owner => "owner",
                Caller::Agent { .. } => "agent",
            },
            // A reason of nothing but spaces is no reason.
            reason: reason.map(|r| r.trim().to_string()).filter(|r| !r.is_empty()),
        }
    }

    /// `"by the owner"`, `"by the owner: the host is being moved"`.
    pub(crate) fn words(&self) -> String {
        match &self.reason {
            Some(reason) => format!("by {}: {reason}", self.by),
            None => format!("by {}", self.by),
        }
    }

    /// `data` for the entry: who, why, and whatever the action adds.
    pub(crate) fn data(&self, mut extra: serde_json::Value) -> serde_json::Value {
        if let Some(map) = extra.as_object_mut() {
            map.insert("by".into(), self.by.clone().into());
            if let Some(scope) = &self.scope {
                map.insert("by_scope".into(), scope.clone().into());
            }
            if let Some(reason) = &self.reason {
                map.insert("reason".into(), reason.clone().into());
            }
        }
        extra
    }

    /// One journal line for an action this caller asked for.
    pub(crate) fn entry(&self, kind: &str, message: String, extra: serde_json::Value) -> TaskEntry {
        TaskEntry::new(self.source, kind, message).with_data(self.data(extra))
    }
}

#[path = "operations_report.rs"]
mod report;

/// What a `task.update` does to a task's schedule (`#338`): the schedule
/// before, and the one it will have.
pub(crate) type ScheduleChange = (Option<factory_core::task::Schedule>, Option<factory_core::task::Schedule>);

/// How a schedule reads in the journal: `0 9 * * 1 (Europe/Berlin)`,
/// `every 3600s`, or `none`.
pub(crate) fn describe_schedule(schedule: Option<&factory_core::task::Schedule>) -> String {
    match schedule {
        Some(factory_core::task::Schedule::Cron(cron)) => cron.describe(),
        Some(factory_core::task::Schedule::Every { seconds }) => format!("every {seconds}s"),
        None => "none".into(),
    }
}

impl L4Service<'_> {
    /// Whether a `task.update` changes the schedule, decided before the edit
    /// is written. Restating the schedule a task already has -- a form that
    /// saves every field -- is no change and journals nothing.
    pub(crate) async fn schedule_change(&self, id: &str, patch: &TaskPatch) -> Result<Option<ScheduleChange>> {
        if patch.schedule.is_none() && !patch.clear_schedule {
            return Ok(None);
        }
        let current = self.require(id).await?;
        let after = match (&patch.schedule, patch.clear_schedule) {
            (Some(schedule), _) => Some(schedule.clone()),
            (None, true) => None,
            (None, false) => current.schedule.clone(),
        };
        Ok((after != current.schedule).then_some((current.schedule, after)))
    }

    /// Journal a schedule change once the edit landed, as whoever asked for
    /// it -- what the store kept, never what was asked.
    pub(crate) async fn record_schedule_change(&self, task: &Task, (before, after): ScheduleChange, asked: &Asked) {
        if task.schedule != after {
            return;
        }
        let was = describe_schedule(before.as_ref());
        let message = match (&after, task.next_run_at) {
            (Some(schedule), Some(next)) => format!(
                "schedule set to {} {} (was {was}); next firing at {}",
                describe_schedule(Some(schedule)),
                asked.words(),
                next.to_rfc3339()
            ),
            (Some(schedule), None) => format!("schedule set to {} {} (was {was})", describe_schedule(Some(schedule)), asked.words()),
            (None, _) => format!("schedule removed {} (was {was})", asked.words()),
        };
        let data = serde_json::json!({ "before": before, "after": after });
        self.entry(&task.id, asked.entry("schedule_changed", message, data)).await;
    }
}

impl L4Service<'_> {



    /// `Request::TaskSkipNext`: pass over a scheduled task's next firing.
    ///
    /// * With no retry queued, the next firing is the schedule's slot, and
    ///   the schedule moves to the first slot after it -- or after now, when
    ///   the slot has already passed undispatched, so skipping a late slot
    ///   never turns into firing an earlier one.
    /// * With a retry queued, the retry is the next firing, and skipping it
    ///   ends the streak exactly as `end_retry_streak` does: the regular
    ///   slot the streak stood in front of (`PendingRetry::resume_at`) comes
    ///   back, or the first slot after now if that has passed too. Skipping
    ///   from the retry's own time instead would lose that slot and let an
    ///   `every` schedule drift by the backoff.
    ///
    /// `slot`, when given, is the firing the caller means to skip -- the
    /// `next_run_at` it was looking at. If the schedule has moved on since
    /// (the scheduler fired it, somebody else skipped it) the skip is
    /// refused rather than landing on a firing nobody chose. Either way
    /// it runs under `schedule_lock`, which the scheduler holds while it
    /// re-reads and fires a due task, so a slot is fired or skipped, never
    /// both.
    pub(crate) async fn skip_next(&self, id: &str, slot: Option<DateTime<Utc>>, asked: &Asked) -> Result<Task> {
        let _slot = self.state.schedule_lock.lock().await;
        let task = self.require(id).await?;
        let Some(s) = &task.schedule else {
            return Err(FactoryError::BadRequest("only a scheduled task has a next slot to skip".into()));
        };
        if task.schedule_paused {
            return Err(FactoryError::BadRequest(
                "the schedule is paused, so no slot is coming to skip; resume it first".into(),
            ));
        }
        let Some(next_firing) = task.next_run_at else {
            return Err(FactoryError::BadRequest("the task has no next slot to skip".into()));
        };
        if let Some(expected) = slot {
            if expected != next_firing {
                return Err(FactoryError::BadRequest(format!(
                    "the next firing is {} now, not {}; the schedule moved on since it was read -- look again",
                    next_firing.to_rfc3339(),
                    expected.to_rfc3339()
                )));
            }
        }
        let now = Utc::now();
        let next = match &task.pending_retry {
            Some(retry) if retry.resume_at > now => retry.resume_at,
            Some(_) => schedule::next_after(s, now)?,
            None => schedule::next_after(s, next_firing.max(now))?,
        };
        let dropped_retry = task.pending_retry.is_some();
        let updated = self
            .state.store
            .update(
                id,
                &TaskPatch {
                    next_run_at: Some(next),
                    clear_pending_retry: dropped_retry,
                    ..Default::default()
                },
            )
            .await?;
        let what = if dropped_retry { "the queued retry" } else { "the slot" };
        let then = if dropped_retry { "resuming the regular schedule" } else { "next firing" };
        self.entry(
            id,
            asked.entry(
                "slot_skipped",
                format!(
                    "{what} at {} skipped {}; {then} at {}",
                    next_firing.to_rfc3339(),
                    asked.words(),
                    next.to_rfc3339()
                ),
                serde_json::json!({ "skipped": next_firing, "next": next, "dropped_retry": dropped_retry }),
            ),
        )
        .await;
        self.wiring.bus().publish(factory_core::event::Event::TaskUpdated { task: updated.clone() });
        Ok(updated)
    }

    /// `Request::TaskSlotsSeen` (`#492`): the owner has seen that this task
    /// missed slots. Its entry leaves the attention queue and comes back only
    /// for a gap recorded later; the history keeps all of them.
    ///
    /// `through`, when given, is the `since` of the entry the caller was
    /// looking at: a gap recorded after it stays, because they have not seen it.
    pub(crate) async fn slots_seen(&self, id: &str, through: Option<DateTime<Utc>>, asked: &Asked) -> Result<Task> {
        let task = self.require(id).await?;
        let entries = self.state.store.slot_gap_entries().await?;
        let gaps = SlotGaps::read(entries.iter().map(|(task, entry)| (task.as_str(), entry)));
        let kept = self.state.store.last_kept_slot(id, on_time(self.wiring.snapshot().config.daemon.tick_seconds)).await?;
        let open: Vec<_> = gaps.open(id, kept).filter(|gap| through.is_none_or(|at| gap.at <= at)).collect();
        let (Some(first), Some(last), Some(recorded)) =
            (open.iter().map(|gap| gap.first).min(), open.iter().map(|gap| gap.last).max(), open.iter().map(|gap| gap.at).max())
        else {
            return Err(FactoryError::BadRequest(
                "no missed slots of this task are waiting to be looked at: they are over, or were marked as seen before".into(),
            ));
        };
        let count: u32 = open.iter().map(|gap| gap.count).sum();
        let entry = asked.entry(
            slot_gaps::SEEN_KIND,
            format!(
                "{count} missed slot{} between {} and {} marked as seen {}",
                if count == 1 { "" } else { "s" },
                first.to_rfc3339(),
                last.to_rfc3339(),
                asked.words(),
            ),
            serde_json::json!({ "through": recorded, "count": count, "first": first, "last": last }),
        );
        // Not `self.entry`, which only warns: this entry is the whole effect.
        self.state.store.append_entry(id, &entry).await?;
        self.wiring.bus().publish(factory_core::event::Event::TaskEntry { id: id.to_string(), entry });
        self.wiring.bus().publish(factory_core::event::Event::TaskUpdated { task: task.clone() });
        Ok(task)
    }

    /// `Request::TaskClose` (`#122`): dispose of a task on purpose, with a
    /// reason. A failure waits for exactly this -- the daemon never closes
    /// one on its own -- so it works on a task with no run at all, a task
    /// blocked by a failure, a pending or a scheduled one.
    ///
    /// Refused while a run is active: that run would go on reporting into a
    /// task somebody closed, so it is cancelled first, on purpose. Refused
    /// on a task already closed, whose reason is changed by reopening it
    /// and closing it again -- two lines in the journal rather than one
    /// quietly rewritten. Refused in intake, which has its own `wontfix`.
    ///
    /// Held under `schedule_lock`, so a scheduled task is closed or fired,
    /// never both. A queued retry goes with the close: nothing fires a
    /// closed task.
    pub(crate) async fn close_task(
        &self,
        id: &str,
        reason: CloseReason,
        duplicate_of: Option<String>,
        asked: &Asked,
    ) -> Result<Task> {
        let _slot = self.state.schedule_lock.lock().await;
        let task = self.require(id).await?;
        if task.status == TaskStatus::Intake {
            return Err(FactoryError::BadRequest(
                "this task is still in intake: close it there (factory intake decide <id> wontfix)".into(),
            ));
        }
        if let Some(run) = self.state.store.active_run(id).await? {
            return Err(FactoryError::BadRequest(format!(
                "attempt {} of this task is still {}; cancel it before closing the task",
                run.attempt,
                run.status.as_str()
            )));
        }
        if let Some(already) = task.close_reason() {
            return Err(FactoryError::BadRequest(format!(
                "the task is already closed ({}); reopen it first to close it another way",
                already.label()
            )));
        }
        let duplicate_of = duplicate_of.map(|d| d.trim().to_string()).filter(|d| !d.is_empty());
        if let Some(other) = &duplicate_of {
            if reason != CloseReason::Duplicate {
                return Err(FactoryError::BadRequest(
                    "--duplicate-of goes with the reason duplicate, and nothing else".into(),
                ));
            }
            if other == id {
                return Err(FactoryError::BadRequest("a task cannot duplicate itself".into()));
            }
            self.require(other).await?;
        }

        let closure = TaskClosure {
            reason,
            duplicate_of: duplicate_of.clone(),
            note: asked.reason.clone(),
            by: asked.by.clone(),
            at: Utc::now(),
        };
        let updated = self
            .state.store
            .update(
                id,
                &TaskPatch {
                    status: Some(reason.status()),
                    closure: Some(closure),
                    clear_after: true,
                    clear_pending_retry: task.pending_retry.is_some(),
                    // A closed task waits for nothing (`#179`) -- this is
                    // also how a task only ever waiting for a slot, never
                    // dispatched, is dropped from the line: there is no run
                    // for `TaskCancel` to act on, but closing needs none.
                    clear_slot_wait: task.slot_wait.is_some(),
                    ..Default::default()
                },
            )
            .await?;
        let how = match &duplicate_of {
            Some(other) => format!("as a duplicate of {other}"),
            None => format!("as {}", reason.label()),
        };
        let was = if task.has_failed() { "its last attempt failed; " } else { "" };
        self.entry(
            id,
            asked.entry(
                "closed",
                format!("{was}closed {how} {}", asked.words()),
                serde_json::json!({
                    "close_reason": reason.as_str(),
                    "duplicate_of": duplicate_of,
                    "was": task.status.as_str(),
                    "fail_kind": task.failure.as_ref().and_then(|f| f.kind).map(|k| k.as_str()),
                }),
            ),
        )
        .await;
        self.wiring.bus().publish(factory_core::event::Event::TaskUpdated { task: updated.clone() });
        self.sweep_workspaces().await;
        // `#274`: a closed task's sandboxed conversation, if it preserved
        // one, is released the same way its worktree is -- no new sweeper,
        // just the existing per-task release point.
        self.remove_preserved_session(id);
        Ok(updated)
    }

    /// `Request::TaskReopen` (`#122`): a closed task back to `Pending`, its
    /// close record gone. A scheduled one picks its schedule up from now --
    /// the slots that passed while it was closed were not missed, and never
    /// fire as a burst of catch-up runs -- exactly as resuming a paused one
    /// does. Its last run's result and error stay: they are still what
    /// happened last. The failure it may have been closed on goes -- a
    /// pending task carrying one would read as a task waiting on a retry.
    pub(crate) async fn reopen_task(&self, id: &str, asked: &Asked) -> Result<Task> {
        let _slot = self.state.schedule_lock.lock().await;
        let task = self.require(id).await?;
        crate::direct::refuse_direct(&task, "reopened")?;
        let Some(was) = task.close_reason() else {
            return Err(FactoryError::BadRequest(format!(
                "the task is {}, not closed; only a closed task is reopened",
                task.status.as_str()
            )));
        };
        // Intake's `wontfix` is a triage verdict; reopening past it would
        // put an item on the line that was never released (`#119`).
        if task.intake.as_ref().is_some_and(|i| i.stage == factory_core::intake::IntakeStage::Wontfix) {
            return Err(FactoryError::BadRequest(
                "this task was closed in intake as wontfix; intake decides it again, not reopen".into(),
            ));
        }
        let next_run_at = match &task.schedule {
            Some(s) if !task.schedule_paused => Some(schedule::next_after(s, Utc::now())?),
            _ => None,
        };
        let updated = self
            .state.store
            .update(
                id,
                &TaskPatch {
                    status: Some(TaskStatus::Pending),
                    clear_closure: true,
                    // Somebody looked at it and put it back: a failure it
                    // was closed on is dealt with, and must not make the
                    // pending task read as one mid-retry.
                    clear_failure: true,
                    next_run_at,
                    ..Default::default()
                },
            )
            .await?;
        self.entry(
            id,
            asked.entry(
                "reopened",
                format!("reopened {} (it was closed as {})", asked.words(), was.label()),
                serde_json::json!({ "was": was.as_str() }),
            ),
        )
        .await;
        self.wiring.bus().publish(factory_core::event::Event::TaskUpdated { task: updated.clone() });
        Ok(updated)
    }


    /// `Request::RunAnswer`: type `text` into a blocked run's own session and
    /// press enter. Refused for a run that is not `Blocked` -- an answer to a
    /// question nobody is asking lands in whatever the agent is doing -- and
    /// for one with no session, which Factory did not open or has already
    /// closed. Standing agents' sessions are never reached from here: the
    /// id is a run's. The reason is required and journaled as an
    /// intervention; the text is not, since a record is no place for what
    /// a person had to type. The run stays `Blocked` until its agent says
    /// otherwise.
    ///
    /// The answer is journaled the moment the text is in the session, before
    /// enter is pressed: text that reached the agent is on record even if
    /// the keypress then fails, so a person retrying after an error is
    /// looking at a journal that says the first attempt typed something. A
    /// failed keypress is journaled too, and returned as the error.
    ///
    /// There is a race nothing here can close: the agent may unblock itself
    /// between the `Blocked` check and the text arriving, and then the
    /// answer lands in whatever it is doing next. The window is one runtime
    /// call wide; the journal records that an answer was sent either way.
    pub(crate) async fn answer_run(&self, run_id: &str, text: &str, asked: &Asked) -> Result<()> {
        if asked.reason.is_none() {
            return Err(FactoryError::BadRequest(
                "an answer needs a reason: it is journaled as an intervention".into(),
            ));
        }
        if text.trim().is_empty() {
            return Err(FactoryError::BadRequest("an answer needs some text to type".into()));
        }
        let run = self.require_run(run_id).await?;
        if run.status != RunStatus::Blocked {
            return Err(FactoryError::BadRequest(format!(
                "run {run_id} is {}, not blocked; only a run waiting for a human is answered",
                run.status.as_str()
            )));
        }
        self.type_answer(&run, &Composed { text: text.to_string(), picked: None }, asked).await
    }

    /// Type an answer into a blocked run's own session, journal it, press
    /// enter. The body of `answer_run`, which `answer_task` shares: what the
    /// journal says and in which order is the same whichever asked.
    async fn type_answer(&self, run: &factory_core::run::Run, answer: &Composed, asked: &Asked) -> Result<()> {
        let Some(session) = run.session.as_ref() else {
            return Err(FactoryError::BadRequest(format!("run {} has no session to answer into", run.id)));
        };
        let runtime = self.wiring.registry().runtime(&session.runtime)?;
        runtime.send_text(session, &answer.text).await?;
        self.entry(
            &run.task_id,
            asked.entry(ANSWER_KIND, format!("answered {}{}", asked.words(), answer.which()), answer.data()).in_run(&run.id),
        )
        .await;
        if let Err(e) = runtime.send_keys(session, &["enter".to_string()]).await {
            self.entry(
                &run.task_id,
                TaskEntry::new(
                    "daemon",
                    "answer_unsent",
                    format!("the answer was typed but enter could not be pressed: {e}"),
                )
                .in_run(&run.id),
            )
            .await;
            return Err(e);
        }
        Ok(())
    }

    /// `Request::TaskAnswer`: answer the question a task is waiting on,
    /// wherever it is now.
    ///
    /// - Its run is `Blocked` and the session is still there: the answer is
    ///   typed into it, exactly as `answer_run` does.
    /// - The session is gone (closed by the blocked timeout, lost) or the run
    ///   already failed: the answer goes to a new attempt that resumes the
    ///   same conversation, the way `task run --continue` does, carried in as
    ///   a note naming the question and who answered it. A resume that has
    ///   to fall back to a fresh session still goes ahead, journaled as
    ///   `continue_fallback` -- the answer and the question travel with it,
    ///   which is better than leaving the task where it is. The caller
    ///   starts that attempt (`Answered::Resume`): dispatch takes a while,
    ///   and the answer to the request should not.
    ///
    /// Refused for a run held for an approval or a failed gate -- those are
    /// answered by approve, reject or accept-rework -- for one doing
    /// something else, and for a task whose newest attempt did not fail.
    /// Picked options (`#463`) are held against the question waiting now
    /// before anything happens to its run (`compose`).
    pub(crate) async fn answer_task(&self, task_id: &str, answer: impl Into<Answer<'_>>, asked: &Asked) -> Result<Answered> {
        let answer: Answer<'_> = answer.into();
        let task = self.require(task_id).await?;
        crate::direct::refuse_direct(&task, "answered here")?;
        // Picking none of them is an answer only where the question says so.
        if answer.is_empty() {
            let none = match self.state.store.runs(task_id, 1).await?.first() {
                Some(run) => self.waiting_question(&run.id).await?.is_some_and(|w| w.takes_none()),
                None => false,
            };
            if !none {
                return Err(FactoryError::BadRequest("an answer needs some text, or an option picked".into()));
            }
        }
        if task.closure.is_some() {
            return Err(FactoryError::BadRequest(format!("task {task_id} is closed; reopen it before answering")));
        }
        let mut composed = None;
        if let Some(run) = self.state.store.active_run(task_id).await? {
            if run.status != RunStatus::Blocked {
                return Err(FactoryError::BadRequest(format!(
                    "attempt {} of this task is {}, not waiting for an answer",
                    run.attempt,
                    run.status.as_str()
                )));
            }
            if run.blocked_source == Some(factory_core::run::BlockSource::Verification) {
                return Err(FactoryError::BadRequest(format!(
                    "attempt {} is held for an approval or a failed required step, not a question: \
                     approve, reject or accept the rework instead",
                    run.attempt
                )));
            }
            let answer = self.compose(&run.id, &answer).await?;
            // A runtime that cannot say is not a session that is gone: the
            // answer is typed, and a failure to type it is the error.
            let open = match &run.session {
                Some(session) => self
                    .wiring
                    .registry()
                    .runtime(&session.runtime)?
                    .status(session)
                    .await
                    .map_or(true, |status| status != RuntimeStatus::Gone),
                None => false,
            };
            if open {
                self.type_answer(&run, &answer, asked).await?;
                return Ok(Answered::Typed { attempt: run.attempt, picked: answer.picked });
            }
            // A new attempt is a new run: say so while the question is still
            // open, rather than lose the answer to a wait (`#471`).
            self.budget_gate(&task).await?;
            composed = Some(answer);
            self.fail_run(
                &run.id,
                FailKind::SessionGone,
                "the session waiting for an answer is gone; the answer resumes its conversation in a new attempt",
            )
            .await;
        }
        let Some(prev) = self.state.store.runs(task_id, 1).await?.into_iter().next() else {
            return Err(FactoryError::BadRequest(format!("task {task_id} has no run to answer")));
        };
        if prev.status != RunStatus::Failed {
            return Err(FactoryError::BadRequest(format!(
                "attempt {} of this task ended {}; there is no question waiting -- run it again instead",
                prev.attempt,
                prev.status.as_str()
            )));
        }
        let answer = match composed {
            Some(answer) => answer,
            None => {
                self.budget_gate(&task).await?;
                self.compose(&prev.id, &answer).await?
            }
        };
        let from = match asked.source {
            "owner" => "the owner".to_string(),
            _ => asked.by.clone(),
        };
        let asked_line = match self.waiting_question(&prev.id).await? {
            Some(w) => {
                let options = w.choice.map(|c| format!("The options were:\n{}\n\n", c.numbered())).unwrap_or_default();
                format!("You asked: {}\n\n{options}", w.question)
            }
            None => String::new(),
        };
        let mut data = answer.data();
        data["resumes"] = prev.attempt.into();
        let note = UpstreamOutput {
            node_id: "answer".into(),
            task_id: task_id.to_string(),
            title: format!("Your question was answered by {from}"),
            result: Some(format!(
                "{asked_line}The answer, from {from}:\n\n{}\n\nContinue the task from where you stopped.",
                answer.text
            )),
        };
        self.entry(
            task_id,
            asked
                .entry(
                    ANSWER_KIND,
                    format!(
                        "answered {}{}; a new attempt resumes attempt {}'s conversation with it",
                        asked.words(),
                        answer.which(),
                        prev.attempt
                    ),
                    data,
                )
                .in_run(&prev.id),
        )
        .await;
        Ok(Answered::Resume { prev: Box::new(prev), note, picked: answer.picked })
    }

    /// The question `run_id`'s agent is waiting on, with what it offers.
    pub(crate) async fn waiting_question(&self, run_id: &str) -> Result<Option<Waiting>> {
        Ok(choice::waiting(&self.state.store.run_entries(run_id, OPEN_RUN_ENTRIES).await?))
    }

    /// What the agent of `run_id` reads for `answer`. Words go as they came.
    /// A pick is held against the question that is waiting now, whatever its
    /// sender was looking at, and refused when that one was answered, is
    /// another one, or does not take it.
    async fn compose(&self, run_id: &str, answer: &Answer<'_>) -> Result<Composed> {
        let words = answer.picked.is_empty() && !answer.is_empty();
        if words && answer.asked.is_none() {
            return Ok(Composed { text: answer.text.to_string(), picked: None });
        }
        let refused = |why: &str| FactoryError::BadRequest(why.into());
        let waiting = self.waiting_question(run_id).await?.ok_or_else(|| refused("that question has been answered already"))?;
        if answer.asked.is_some_and(|asked| asked != waiting.key()) {
            return Err(refused("the question has changed since you were shown it; look at it again before you answer"));
        }
        if words {
            return Ok(Composed { text: answer.text.to_string(), picked: None });
        }
        let (choice, options) = waiting.pick(answer.picked).map_err(FactoryError::BadRequest)?;
        let text = choice::answer_text(choice, &options, Some(answer.text));
        Ok(Composed { text, picked: Some(Picked { options, offered_at: waiting.offered_at }) })
    }
}

/// An answer as it comes in: words, or options picked from the question --
/// from 0 -- with the words as a note beside them.
#[derive(Clone, Copy)]
pub(crate) struct Answer<'a> {
    pub text: &'a str,
    pub picked: &'a [usize],
    /// The question its sender was shown (`Waiting::key`), when they say.
    pub asked: Option<&'a str>,
}

impl Answer<'_> {
    fn is_empty(&self) -> bool {
        self.picked.is_empty() && self.text.trim().is_empty()
    }
}

impl<'a> From<&'a str> for Answer<'a> {
    fn from(text: &'a str) -> Self {
        Self { text, picked: &[], asked: None }
    }
}

/// An answer as the agent reads it.
struct Composed {
    text: String,
    picked: Option<Picked>,
}

/// The options an answer took, and the journal entry that lists them.
pub(crate) struct Picked {
    pub options: Vec<usize>,
    offered_at: Option<DateTime<Utc>>,
}

impl Composed {
    /// The journal's word on it: which options by number, how long it was.
    /// Never the words themselves.
    fn data(&self) -> serde_json::Value {
        let mut data = serde_json::json!({ "chars": self.text.chars().count() });
        if let Some(picked) = &self.picked {
            data["picked"] = picked.options.clone().into();
            data["offered_at"] = serde_json::json!(picked.offered_at);
        }
        data
    }

    fn which(&self) -> String {
        self.picked.as_ref().map(|p| format!(" -- {}", choice::taken(&p.options))).unwrap_or_default()
    }
}

/// How late a run may start and still have kept its slot, on an instance that
/// ticks every `tick_seconds`.
fn on_time(tick_seconds: u64) -> Duration {
    slot_gaps::on_time(late_after(tick_seconds))
}

/// Two ticks: a slot the next tick is about to fire is not late.
fn late_after(tick_seconds: u64) -> Duration {
    Duration::seconds(2 * tick_seconds as i64)
}

/// Every gap on record but those that were over before `runs_from`, where
/// `runs`, the report's history, begins: it could not see that they are.
async fn slot_gaps_on_record(store: &dyn TaskStore, runs: &[factory_core::run::Run], runs_from: DateTime<Utc>, tick_seconds: u64) -> Result<SlotGaps> {
    let entries = store.slot_gap_entries().await?;
    let mut gaps = SlotGaps::read(entries.iter().map(|(task, entry)| (task.as_str(), entry)));
    let older: BTreeSet<String> = gaps.skipped.iter().filter(|gap| gap.last < runs_from).map(|gap| gap.task_id.clone()).collect();
    for task in older {
        let mut kept = slot_gaps::last_kept_slot(runs.iter().filter(|run| run.task_id == task), on_time(tick_seconds));
        if kept.is_none() {
            kept = store.last_kept_slot(&task, on_time(tick_seconds)).await?;
        }
        gaps.skipped.retain(|gap| gap.task_id != task || gap.last >= runs_from || !gap.is_over(kept));
    }
    Ok(gaps)
}

/// What `answer_task` did with an answer, or left for its caller to start.
pub(crate) enum Answered {
    /// Typed into this attempt's open session.
    Typed { attempt: u32, picked: Option<Picked> },
    /// The session is gone: start an attempt that resumes `prev`'s
    /// conversation, with `note` carrying the question and the answer.
    Resume { prev: Box<factory_core::run::Run>, note: UpstreamOutput, picked: Option<Picked> },
}


#[cfg(test)]
mod tests {
    //! Engine-level Operations reports and actions, on a temporary instance
    //! with a real sqlite store -- not `factory_core::operations` itself
    //! (covered on its own), but this module's gathering and journaling,
    //! each exception kind end to end the way a real request reaches it.
    use std::sync::Arc;

    use super::*;
    use factory_core::adapter::{AgentRuntime, StartRequest, TaskStore};
    use factory_core::agent::{AgentSession, AgentState, Lifetime};
    use factory_core::config::{Config, DaemonConfig, Factory, Instance, Scope};
    use factory_core::operations::ExceptionKind;
    use factory_core::protocol::{Payload, Request, Response};
    use factory_core::role::Role;
    use factory_core::run::{FailKind, NewRun, Run, RunPatch, Trigger};
    use factory_core::task::{NewTask, Schedule, SessionRef};
    use factory_plugins::{Registry, SqliteStore};
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// A runtime that opens nothing and remembers what was typed into it.
    #[derive(Default)]
    struct TypingRuntime {
        typed: Mutex<Vec<String>>,
        /// Refuse every keypress, as a session that died mid-answer would.
        keys_fail: std::sync::atomic::AtomicBool,
        /// Say every session is gone, as herdr does for a closed pane.
        gone: std::sync::atomic::AtomicBool,
        /// Every session sits on a prompt that Enter would answer.
        prompting: std::sync::atomic::AtomicBool,
        /// Every session is a bare shell, with no agent to read a message.
        shell: std::sync::atomic::AtomicBool,
        /// Submitting types the text and then fails.
        submit_fails: std::sync::atomic::AtomicBool,
        /// What was submitted, apart from what was typed key by key.
        submitted: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl AgentRuntime for TypingRuntime {
        fn name(&self) -> &str {
            "quiet"
        }
        async fn start(&self, req: &StartRequest) -> Result<SessionRef> {
            Ok(SessionRef { runtime: "quiet".into(), handle: req.id.clone(), meta: Default::default() })
        }
        async fn submit(&self, _: &SessionRef, text: &str) -> Result<()> {
            self.submitted.lock().unwrap().push(text.to_string());
            if self.submit_fails.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(FactoryError::Other(anyhow::anyhow!("no answer after typing")));
            }
            Ok(())
        }
        fn takes_messages(&self, _: &SessionRef) -> bool {
            !self.shell.load(std::sync::atomic::Ordering::SeqCst)
        }
        async fn status(&self, _: &SessionRef) -> Result<factory_core::adapter::RuntimeStatus> {
            Ok(if self.gone.load(std::sync::atomic::Ordering::SeqCst) {
                factory_core::adapter::RuntimeStatus::Gone
            } else if self.prompting.load(std::sync::atomic::Ordering::SeqCst) {
                factory_core::adapter::RuntimeStatus::Blocked
            } else {
                factory_core::adapter::RuntimeStatus::Working
            })
        }
        async fn send_text(&self, _: &SessionRef, text: &str) -> Result<()> {
            self.typed.lock().unwrap().push(text.to_string());
            Ok(())
        }
        async fn send_keys(&self, _: &SessionRef, keys: &[String]) -> Result<()> {
            if self.keys_fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(FactoryError::Other(anyhow::anyhow!("the pane is gone")));
            }
            self.typed.lock().unwrap().extend(keys.iter().map(|k| format!("<{k}>")));
            Ok(())
        }
        async fn read(&self, _: &SessionRef, _: u32) -> Result<String> {
            Ok(String::new())
        }
        async fn stop(&self, _: &SessionRef) -> Result<()> {
            Ok(())
        }
    }

    fn scope(id: &str, name: &str, path: PathBuf) -> Scope {
        let mut scope: Scope = serde_yaml_ng::from_str(&format!("id: {id}\nname: {name}\nruntime: quiet\n")).unwrap();
        scope.path = path;
        scope
    }

    /// Three scopes -- `demo`, `child` nested under it, and `other` -- on a
    /// store in memory, with
    /// [`TypingRuntime`] as the runtime every run's session belongs to.
    fn test_engine() -> (Arc<Engine>, Arc<TypingRuntime>, PathBuf) {
        test_engine_with(|_| Arc::new(SqliteStore::in_memory().unwrap()))
    }

    /// [`test_engine`] on a store of the caller's making -- a file, when a
    /// test has to reach under the store to backdate a row.
    fn test_engine_with(store: impl FnOnce(&PathBuf) -> Arc<dyn TaskStore>) -> (Arc<Engine>, Arc<TypingRuntime>, PathBuf) {
        let root = std::env::temp_dir().join(format!("factory-operations-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("projects/demo/child")).unwrap();
        std::fs::create_dir_all(root.join("projects/other")).unwrap();
        let config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            daemon: DaemonConfig { power_assertion: false, ..DaemonConfig::default() },
            scopes: vec![
                scope("demo-id", "demo", root.join("projects/demo")),
                scope("child-id", "child", root.join("projects/demo/child")),
                scope("other-id", "other", root.join("projects/other")),
            ],
            ..Default::default()
        };
        let runtime = Arc::new(TypingRuntime::default());
        let mut registry = Registry::with_builtins();
        registry.add_runtime(runtime.clone(), "test");
        let store: Arc<dyn TaskStore> = store(&root);
        let engine = Arc::new(Engine::new(Factory { root: root.clone(), config }, registry, store, PathBuf::from("factory"), Vec::new()));
        (engine, runtime, root)
    }

    async fn task_in(engine: &Engine, scope: &str, title: &str, schedule: Option<Schedule>) -> Task {
        engine
            .l4_service()
            .create(NewTask {
                title: title.into(),
                instructions: "true".into(),
                scope: Some(scope.into()),
                agent: Some("shell".into()),
                worktree: Some(false),
                schedule,
                ..Default::default()
            })
            .await
            .unwrap()
    }

    async fn run_of(engine: &Engine, task_id: &str) -> Run {
        engine
            .l4.store
            .create_run(&NewRun {
                task_id: task_id.into(),
                trigger: Trigger::Manual,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "quiet".into(),
                token: "tok".into(),
                queued_at: Some(Utc::now()),
                scheduled_for: None,
            })
            .await
            .unwrap()
    }

    fn session(run: &Run) -> SessionRef {
        SessionRef { runtime: "quiet".into(), handle: run.id.clone(), meta: Default::default() }
    }

    /// A run of `task_id`, blocked, with its agent's reason in the journal.
    async fn blocked_run(engine: &Engine, task_id: &str, why: &str) -> Run {
        let run = run_of(engine, task_id).await;
        let run = engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Blocked),
                    session: Some(session(&run)),
                    blocked_since: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine.l4_service().entry(task_id, TaskEntry::new("agent", "blocked", why).in_run(&run.id)).await;
        run
    }

    fn kinds(report: &OperationsReport) -> Vec<ExceptionKind> {
        report.attention.iter().map(|e| e.kind).collect()
    }

    fn owner(reason: &str) -> Asked {
        Asked::new(&Caller::Owner, Some(reason.into()))
    }

    // -- the exception kinds, end to end ------------------------------------

    #[tokio::test]
    async fn a_blocked_run_is_reported_in_its_agents_own_words() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "needs a key", None).await;
        let run = blocked_run(&engine, &task.id, "I need the staging API key").await;

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let e = report.attention.iter().find(|e| e.kind == ExceptionKind::Blocked).expect("blocked");
        assert_eq!(e.run_id.as_deref(), Some(run.id.as_str()));
        assert_eq!(e.reason, "I need the staging API key");
        assert!(e.actions.contains(&operations::Action::Answer));
        assert_eq!(report.flow[0].wip.blocked, 1);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_run_the_runtime_suspects_is_a_suspicion_never_a_status() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "quiet one", None).await;
        let run = run_of(&engine, &task.id).await;
        engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Running),
                    block_suspected_since: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let e = report.attention.iter().find(|e| e.kind == ExceptionKind::SuspectedStuck).expect("suspected");
        assert!(e.suspicion);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_failure_with_no_retry_left_is_in_the_dead_set() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "breaks", None).await;
        let run = run_of(&engine, &task.id).await;
        engine.l4_service().fail_run(&run.id, FailKind::AgentFailed, "exit 1").await;

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let e = report.attention.iter().find(|e| e.kind == ExceptionKind::FailedExhausted).expect("exhausted");
        assert!(e.reason.contains("exit 1"), "{}", e.reason);
        assert_eq!(e.actions, vec![operations::Action::RunAgain]);
        assert_eq!(report.health.current.fail_by_kind.get(&FailKind::AgentFailed), Some(&1));
        std::fs::remove_dir_all(root).ok();
    }

    /// Closing a task leaves its last run failed, so the dead set has to
    /// read the task's status, not only its newest run: closed as completed
    /// or as not planned, through the real close, it is gone from the queue.
    #[tokio::test]
    async fn a_failed_task_someone_closed_leaves_the_dead_set() {
        let (engine, _, root) = test_engine();
        for reason in [CloseReason::Completed, CloseReason::NotPlanned] {
            let task = task_in(&engine, "demo", "breaks", None).await;
            let run = run_of(&engine, &task.id).await;
            engine.l4_service().fail_run(&run.id, FailKind::AgentFailed, "exit 1").await;
            let exhausted = |report: &OperationsReport| {
                report.attention.iter().any(|e| e.kind == ExceptionKind::FailedExhausted && e.task_id.as_deref() == Some(task.id.as_str()))
            };
            let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
            assert!(exhausted(&report), "blocked on its failure, it is in the dead set: {:?}", report.attention);

            let closed = engine.l4_service().close_task(&task.id, reason, None, &owner("dealt with")).await.unwrap();
            assert_eq!(closed.status, reason.status());
            let run = engine.l4.store.get_run(&run.id).await.unwrap().unwrap();
            assert_eq!(run.status, RunStatus::Failed, "closing keeps the failure");
            let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
            assert!(!exhausted(&report), "{reason:?}: {:?}", report.attention);
        }
        std::fs::remove_dir_all(root).ok();
    }

    /// `#234`: `sandbox_not_ready` is raised for the scheduled tasks a
    /// sandbox that is not ready would hold up. Nothing fires a closed task,
    /// so a closed one is held up by nothing: it raises no such item, and
    /// the slot closing left standing is not late either.
    #[tokio::test]
    async fn a_closed_scheduled_task_is_neither_late_nor_held_up_by_its_sandbox() {
        use factory_core::openshell::{Readiness, ReadinessState};
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "hourly", Some(Schedule::Every { seconds: 3600 })).await;
        engine
            .l4.store
            .update(&task.id, &TaskPatch { next_run_at: Some(Utc::now() - Duration::hours(1)), ..Default::default() })
            .await
            .unwrap();
        let at = Utc::now();
        engine.l2.provision.set_for_test(
            &("demo".to_string(), task.agent.clone()),
            Readiness {
                state: ReadinessState::Needs,
                thing: Some("the OpenShell gateway openshell, which is stopped".into()),
                command: None,
                since: at,
                checked_at: at,
                image: None,
                image_build_failure: None,
                notes: vec![],
                expiring: vec![],
            },
        );
        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        assert!(kinds(&report).contains(&ExceptionKind::SandboxNotReady), "{:?}", report.attention);
        assert!(kinds(&report).contains(&ExceptionKind::ScheduleLate), "{:?}", report.attention);

        engine.l4_service().close_task(&task.id, CloseReason::NotPlanned, None, &owner("not needed")).await.unwrap();
        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        assert!(report.attention.is_empty(), "{:?}", report.attention);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_run_past_the_p95_of_its_task_is_aging() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "usually instant", None).await;
        // Five runs that ended the moment they started: a p95 of zero.
        for _ in 0..operations::MIN_HISTORY {
            let run = run_of(&engine, &task.id).await;
            engine
                .l4.store
                .update_run(
                    &run.id,
                    &RunPatch { status: Some(RunStatus::Done), ended_at: Some(run.started_at), ..Default::default() },
                )
                .await
                .unwrap();
        }
        let open = run_of(&engine, &task.id).await;
        engine
            .l4.store
            .update_run(&open.id, &RunPatch { status: Some(RunStatus::Running), ..Default::default() })
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let e = report.attention.iter().find(|e| e.run_id.as_deref() == Some(open.id.as_str())).expect("the open run");
        assert_eq!(e.kind, ExceptionKind::Aging);
        let item = report.aging.items.iter().find(|i| i.run_id.as_deref() == Some(open.id.as_str())).unwrap();
        assert_eq!(item.basis, operations::PaceBasis::Task);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_overdue_slot_is_late_and_a_passed_over_one_is_missed() {
        let (engine, _, root) = test_engine();
        let late = task_in(&engine, "demo", "late", Some(Schedule::Every { seconds: 3600 })).await;
        engine
            .l4.store
            .update(&late.id, &TaskPatch { next_run_at: Some(Utc::now() - Duration::hours(1)), ..Default::default() })
            .await
            .unwrap();

        // Fired an hour late on a one-minute schedule: the scheduler writes
        // down the slots between, exactly as a real late tick would.
        let missed = task_in(&engine, "demo", "missed", Some(Schedule::Every { seconds: 60 })).await;
        let missed = engine
            .l4.store
            .update(&missed.id, &TaskPatch { next_run_at: Some(Utc::now() - Duration::hours(1)), ..Default::default() })
            .await
            .unwrap();
        engine.l4_service().advance_schedule(&missed).await.unwrap();

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let of = |id: &str| report.attention.iter().filter(|e| e.task_id.as_deref() == Some(id)).map(|e| e.kind).collect::<Vec<_>>();
        assert_eq!(of(&late.id), vec![ExceptionKind::ScheduleLate]);
        assert_eq!(of(&missed.id), vec![ExceptionKind::ScheduleMissed]);
        let row = report.schedules.iter().find(|r| r.task_id == missed.id).unwrap();
        assert!(row.skipped > 0);
        std::fs::remove_dir_all(root).ok();
    }

    /// A scheduled task whose newest gap, `hours` ago, was written down.
    async fn with_gap(engine: &Engine, title: &str, hours: i64) -> Task {
        let task = task_in(engine, "demo", title, Some(Schedule::Every { seconds: 3600 })).await;
        gap_of(engine, &task.id, hours).await;
        task
    }

    async fn gap_of(engine: &Engine, task_id: &str, hours: i64) {
        let slot = Utc::now() - Duration::hours(hours);
        let mut entry = TaskEntry::new("scheduler", slot_gaps::SKIPPED_KIND, "2 slots passed")
            .with_data(serde_json::json!({ "count": 2, "first": slot - Duration::hours(1), "last": slot, "reason": "daemon_down" }));
        entry.at = slot + Duration::minutes(1);
        engine.l4.store.append_entry(task_id, &entry).await.unwrap();
    }

    /// A run that starts now, for a slot `late` ago or for none.
    async fn run_for_slot(engine: &Engine, task_id: &str, late: Option<Duration>, status: RunStatus) {
        let new = NewRun {
            task_id: task_id.into(),
            trigger: Trigger::Schedule,
            agent: "shell".into(),
            adapter: "shell".into(),
            runtime: "quiet".into(),
            token: "tok".into(),
            queued_at: Some(Utc::now()),
            scheduled_for: late.map(|late| Utc::now() - late),
        };
        let run = engine.l4.store.create_run(&new).await.unwrap();
        let patch = RunPatch { status: Some(status), ended_at: Some(Utc::now()), ..Default::default() };
        engine.l4.store.update_run(&run.id, &patch).await.unwrap();
    }

    async fn says_missed(engine: &Engine, task_id: &str) -> bool {
        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        report.attention.iter().any(|e| e.kind == ExceptionKind::ScheduleMissed && e.task_id.as_deref() == Some(task_id))
    }

    /// Issue #492: gone because the schedule works again, and for no other
    /// reason -- not the day that passed, the run that caught up, one that
    /// failed, or one somebody started.
    #[tokio::test]
    async fn missed_slots_stay_listed_until_a_later_slot_is_kept() {
        let (engine, _, root) = test_engine();
        let task = with_gap(&engine, "nightly import", 30).await;
        assert!(says_missed(&engine, &task.id).await, "more than a day ago, and still not kept");

        run_for_slot(&engine, &task.id, Some(Duration::hours(30)), RunStatus::Done).await;
        assert!(says_missed(&engine, &task.id).await, "the run that caught up");
        run_for_slot(&engine, &task.id, Some(Duration::minutes(10)), RunStatus::Done).await;
        assert!(says_missed(&engine, &task.id).await, "a later slot, ten minutes late");
        run_for_slot(&engine, &task.id, None, RunStatus::Done).await;
        assert!(says_missed(&engine, &task.id).await, "for no slot");
        run_for_slot(&engine, &task.id, Some(Duration::seconds(30)), RunStatus::Failed).await;
        assert!(says_missed(&engine, &task.id).await, "on time, and failed");

        run_for_slot(&engine, &task.id, Some(Duration::seconds(30)), RunStatus::Done).await;
        assert!(!says_missed(&engine, &task.id).await, "on time and done");
        // What was missed stays on record.
        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        assert_eq!(report.health.current.missed_slots, 2);
        let row = report.schedules.iter().find(|r| r.task_id == task.id).unwrap();
        assert_eq!((row.skipped, row.missed.map(|m| m.count)), (0, Some(2)));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_gap_older_than_the_history_goes_only_by_the_runs_of_its_task() {
        let (engine, _, root) = test_engine();
        let (broken, fixed) = (with_gap(&engine, "never again", 24 * 200).await, with_gap(&engine, "works again", 24 * 200).await);
        run_for_slot(&engine, &fixed.id, Some(Duration::seconds(5)), RunStatus::Done).await;
        assert!(says_missed(&engine, &broken.id).await);
        assert!(!says_missed(&engine, &fixed.id).await);

        // However many runs have failed since it worked again.
        for _ in 0..30 {
            run_for_slot(&engine, &fixed.id, Some(Duration::seconds(5)), RunStatus::Failed).await;
        }
        // The run that ended it is not among those the report was given.
        let store = &*engine.l4.store;
        let gaps = slot_gaps_on_record(store, &[], Utc::now() - Duration::days(60), 5).await.unwrap();
        assert_eq!(gaps.skipped.iter().map(|g| g.task_id.as_str()).collect::<Vec<_>>(), vec![broken.id.as_str()]);
        std::fs::remove_dir_all(root).ok();
    }

    /// Issue #492: seen is the owner's word about the gaps there are, and
    /// says nothing about the next one.
    #[tokio::test]
    async fn missed_slots_marked_as_seen_come_back_only_for_a_new_gap() {
        let (engine, _, root) = test_engine();
        let task = with_gap(&engine, "nightly import", 30).await;
        let shown = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let entry = shown.attention.iter().find(|e| e.kind == ExceptionKind::ScheduleMissed).unwrap();
        assert!(entry.actions.contains(&operations::Action::MarkSeen));
        gap_of(&engine, &task.id, 3).await;

        // One that was written down after the list was read is not seen.
        engine.l4_service().slots_seen(&task.id, Some(entry.since), &owner("the host was being moved")).await.unwrap();
        assert!(says_missed(&engine, &task.id).await);
        engine.l4_service().slots_seen(&task.id, None, &Asked::new(&Caller::Owner, None)).await.unwrap();
        assert!(!says_missed(&engine, &task.id).await);

        let entries = engine.l4.store.entries(&task.id, 50).await.unwrap();
        let seen: Vec<_> = entries.iter().filter(|e| e.kind == slot_gaps::SEEN_KIND).collect();
        assert_eq!(seen.len(), 2);
        assert!(seen[0].message.contains("2 missed slots") && seen[0].message.contains("by the owner: the host was being moved"), "{}", seen[0].message);
        assert_eq!(seen[0].data.as_ref().unwrap()["count"], 2);

        let again = engine.l4_service().slots_seen(&task.id, None, &owner("twice")).await.unwrap_err();
        assert!(again.to_string().contains("no missed slots"), "{again}");
        gap_of(&engine, &task.id, 1).await;
        assert!(says_missed(&engine, &task.id).await, "a new gap");
        std::fs::remove_dir_all(root).ok();
    }

    /// The entry is all that marking does, so one that was not written is an
    /// error to whoever asked and not a line in the log.
    #[tokio::test]
    async fn slots_are_not_said_to_be_seen_when_that_could_not_be_written() {
        let (engine, _, root) = test_engine_with(|root| Arc::new(SqliteStore::open(&root.join("test.sqlite")).unwrap()));
        let task = with_gap(&engine, "nightly import", 30).await;
        rusqlite::Connection::open(root.join("test.sqlite"))
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON task_entries WHEN json_extract(NEW.data, '$.kind') = 'slots_seen'
                 BEGIN SELECT RAISE(FAIL, 'the disk is full'); END;",
            )
            .unwrap();
        let refused = engine.l4_service().slots_seen(&task.id, None, &owner("seen")).await.unwrap_err();
        assert!(refused.to_string().contains("the disk is full"), "{refused}");
        assert!(says_missed(&engine, &task.id).await);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_permanent_agent_whose_session_is_gone_has_lost_liveness() {
        let (engine, _, root) = test_engine();
        let agent = |name: &str, lifetime, state| AgentSession {
            id: AgentSession::id_for("demo", name),
            name: name.into(),
            scope: "demo".into(),
            instance: 1,
            agent: "shell".into(),
            runtime: "quiet".into(),
            lifetime,
            role: Role::worker(),
            assigned_role: None,
            assigned_harness: None,
            state,
            token: None,
            session: None,
            attach: None,
            declared: true,
            error: None,
            stopped_by: None,
            stopped_at: None,
            conversation: None,
            resumed: None,
            provider_account: None,
            started_at: Utc::now(),
            last_seen_at: Utc::now(),
        };
        engine.l4.store.put_agent(&agent("keeper", Lifetime::Permanent, AgentState::Gone)).await.unwrap();
        engine.l4.store.put_agent(&agent("temp", Lifetime::Temporary, AgentState::Gone)).await.unwrap();
        engine.l4.store.put_agent(&agent("fine", Lifetime::Permanent, AgentState::Ready)).await.unwrap();

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let lost: Vec<&str> = report
            .attention
            .iter()
            .filter(|e| e.kind == ExceptionKind::LivenessLost)
            .filter_map(|e| e.agent.as_deref())
            .collect();
        assert_eq!(lost, vec!["keeper"], "only a permanent agent, only for its session");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn operations_never_gathers_signposts_and_dashboard_fact_matches_scenarios() {
        let (engine, _, root) = test_engine();
        std::fs::create_dir_all(root.join(".factory/scenarios")).unwrap();
        std::fs::write(
            root.join(".factory/scenarios/slow-year.yaml"),
            "name: slow-year\ntitle: A slow year\nsignposts:\n  - { metric: throughput_week, below: 999 }\n",
        )
        .unwrap();

        assert!(!engine.l5.signpost_cache.is_populated());
        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        assert!(!kinds(&report).contains(&ExceptionKind::TriggeredSignpost));
        assert!(!engine.l5.signpost_cache.is_populated(), "Operations never consulted the signpost provider");
        let fact = engine.signposts_fact(Utc::now(), true).await.unwrap();
        assert_eq!(fact.triggered.len(), 1);
        assert_eq!(fact.triggered[0].scenario, "slow-year");
        // The full Scenarios report says the same thing.
        let full = engine.scenarios_report(None).await.unwrap();
        assert_eq!(full.triggered.len(), 1);

        let scoped = engine.operations_report(Some("demo"), HealthWindow::Week, false).await.unwrap();
        assert!(!kinds(&scoped).contains(&ExceptionKind::TriggeredSignpost));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_parent_scope_reports_the_work_of_the_scopes_nested_under_it() {
        let (engine, _, root) = test_engine();
        // The parent itself has no work at all; its child does.
        let nested = task_in(&engine, "child", "nested", None).await;
        let there = task_in(&engine, "other", "there", None).await;
        blocked_run(&engine, &nested.id, "nested needs a hand").await;
        blocked_run(&engine, &there.id, "not ours").await;
        engine.l4_service().entry(&nested.id, TaskEntry::new("owner", ANSWER_KIND, "answered").with_data(serde_json::json!({}))).await;

        let report = engine.operations_report(Some("demo"), HealthWindow::Week, true).await.unwrap();
        assert_eq!(report.scope.as_deref(), Some("demo"));
        let e = report.attention.iter().find(|e| e.kind == ExceptionKind::Blocked).expect("the child's block");
        assert_eq!(e.scope.as_deref(), Some("child"));
        assert_eq!(e.reason, "nested needs a hand", "the block reason is read for a nested scope's run too");
        assert!(report.attention.iter().all(|e| e.scope.as_deref() == Some("child")), "{:?}", report.attention);
        assert_eq!(report.flow.iter().map(|f| f.scope.as_str()).collect::<Vec<_>>(), vec!["child"]);
        assert_eq!(report.health.current.interventions, 1, "the child's answer counts under the parent");
        assert_eq!(report.health.current.days.len(), 7, "the charts' detail, asked for");

        // The child alone does not reach up to its parent's other work.
        let child = engine.operations_report(Some("child"), HealthWindow::Week, false).await.unwrap();
        assert_eq!(child.attention.len(), 1);
        assert!(child.health.current.days.is_empty(), "no detail unless asked");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_task_that_failed_long_ago_stays_in_the_queue() {
        let (engine, _, root) = test_engine_with(|root| {
            Arc::new(SqliteStore::open(&root.join(".factory/ops-test.sqlite")).unwrap())
        });
        let task = task_in(&engine, "demo", "failed in spring", None).await;
        let run = run_of(&engine, &task.id).await;
        engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch { status: Some(RunStatus::Failed), ended_at: Some(Utc::now()), error: Some("gave up".into()), ..Default::default() },
            )
            .await
            .unwrap();
        // Blocked on that failure, as a failed run leaves its task (`#122`).
        let failed = factory_core::task::TaskFailure {
            kind: Some(factory_core::run::FailKind::AgentFailed),
            run_id: Some(run.id.clone()),
            attempt: Some(run.attempt),
            at: Utc::now(),
        };
        engine
            .l4.store
            .update(&task.id, &TaskPatch { status: Some(TaskStatus::Blocked), failure: Some(failed), ..Default::default() })
            .await
            .unwrap();
        // Well before any history the report reads.
        let then = (Utc::now() - Duration::days(200)).to_rfc3339();
        let conn = rusqlite::Connection::open(root.join(".factory/ops-test.sqlite")).unwrap();
        conn.execute(
            "UPDATE runs SET started_at = ?1, ended_at = ?1,
               data = json_set(data, '$.started_at', ?1, '$.ended_at', ?1) WHERE id = ?2",
            rusqlite::params![then, run.id],
        )
        .unwrap();
        drop(conn);

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let e = report.attention.iter().find(|e| e.kind == ExceptionKind::FailedExhausted).expect("still exhausted");
        assert_eq!(e.run_id.as_deref(), Some(run.id.as_str()));
        assert_eq!(report.health.current.finished, 0, "fetched for the queue, not counted as this week's work");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_cancel_that_names_its_run_never_ends_a_different_one() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "retried meanwhile", None).await;
        let first = run_of(&engine, &task.id).await;
        engine
            .l4.store
            .update_run(&first.id, &RunPatch { status: Some(RunStatus::Failed), ended_at: Some(Utc::now()), ..Default::default() })
            .await
            .unwrap();
        // A retry started after the person was shown the first attempt.
        let retry = run_of(&engine, &task.id).await;

        let response = engine
            .handle_request(Request::TaskCancel { id: task.id.clone(), reason: None, run: Some(first.id.clone()) })
            .await;
        match response {
            Response::Error { message, .. } => assert!(message.contains("no longer the task's active run"), "{message}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        let still = engine.l4.store.get_run(&retry.id).await.unwrap().unwrap();
        assert!(!still.status.is_terminal(), "the retry is untouched");

        let response = engine
            .handle_request(Request::TaskCancel { id: task.id.clone(), reason: None, run: Some(retry.id.clone()) })
            .await;
        assert!(matches!(response, Response::Ok { .. }), "{response:?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_scope_narrows_every_part_and_an_unknown_one_is_refused() {
        let (engine, _, root) = test_engine();
        let here = task_in(&engine, "demo", "here", None).await;
        let there = task_in(&engine, "other", "there", None).await;
        blocked_run(&engine, &here.id, "here").await;
        blocked_run(&engine, &there.id, "there").await;

        let report = engine.operations_report(Some("demo"), HealthWindow::Month, false).await.unwrap();
        assert_eq!(report.scope.as_deref(), Some("demo"));
        assert!(report.attention.iter().all(|e| e.scope.as_deref() == Some("demo")), "{:?}", report.attention);
        assert_eq!(report.flow.len(), 1);
        assert_eq!(report.health.window, HealthWindow::Month);
        assert_eq!(report.flow[0].sessions_max, None, "no limit is declared anywhere, so none is shown");

        assert!(engine.operations_report(Some("nowhere"), HealthWindow::Week, false).await.is_err());
        std::fs::remove_dir_all(root).ok();
    }

    // -- the actions, and what each one journals ---------------------------

    fn entry_of<'a>(entries: &'a [TaskEntry], kind: &str) -> &'a TaskEntry {
        entries.iter().rev().find(|e| e.kind == kind).unwrap_or_else(|| panic!("no {kind} entry in {entries:?}"))
    }

    fn data_str<'a>(entry: &'a TaskEntry, key: &str) -> Option<&'a str> {
        entry.data.as_ref().and_then(|d| d.get(key)).and_then(|v| v.as_str())
    }

    #[tokio::test]
    async fn skip_next_moves_the_schedule_one_slot_and_journals_who_and_why() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "hourly", Some(Schedule::Every { seconds: 3600 })).await;
        let slot = task.next_run_at.unwrap();

        let skipped = engine.l4_service().skip_next(&task.id, None, &owner("the host is being moved")).await.unwrap();
        let next = skipped.next_run_at.unwrap();
        assert!(next > slot, "past the skipped slot");
        assert!(next <= slot + Duration::seconds(3600) + Duration::seconds(5), "and no further than the one after it");

        let entries = engine.l4.store.entries(&task.id, 50).await.unwrap();
        let e = entry_of(&entries, "slot_skipped");
        assert_eq!(e.source, "owner");
        assert_eq!(data_str(e, "by"), Some("the owner"));
        assert_eq!(data_str(e, "reason"), Some("the host is being moved"));
        assert!(!entries.iter().any(|e| e.kind == "schedule_skipped"), "a decision is not a missed slot");

        let one_off = task_in(&engine, "demo", "one-off", None).await;
        let err = engine.l4_service().skip_next(&one_off.id, None, &owner("x")).await.unwrap_err();
        assert!(err.to_string().contains("only a scheduled task"), "{err}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn skipping_a_late_slot_never_fires_an_earlier_one() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "hourly", Some(Schedule::Every { seconds: 3600 })).await;
        engine
            .l4.store
            .update(&task.id, &TaskPatch { next_run_at: Some(Utc::now() - Duration::hours(5)), ..Default::default() })
            .await
            .unwrap();
        let skipped = engine.l4_service().skip_next(&task.id, None, &owner("stale")).await.unwrap();
        assert!(skipped.next_run_at.unwrap() > Utc::now(), "from now, not from the overdue slot");
        std::fs::remove_dir_all(root).ok();
    }

    // -- the warning before a run's timeout ----------------------------------

    /// A run at work in a live session, on a task with a 1000 s timeout.
    async fn working_run(engine: &Engine) -> Run {
        let task = task_in(engine, "demo", "long work", None).await;
        let patch = factory_core::task::TaskPatch { timeout_seconds: Some(1000), ..Default::default() };
        engine.l4.store.update(&task.id, &patch).await.unwrap();
        let run = run_of(engine, &task.id).await;
        let patch = RunPatch { status: Some(RunStatus::Running), session: Some(session(&run)), ..Default::default() };
        engine.l4.store.update_run(&run.id, &patch).await.unwrap()
    }

    /// One watchdog look at `run`, `secs` after it started. The daemon's own
    /// timeout is far off, so only the task's can be what is measured.
    async fn warn_at(engine: &Engine, run: &Run, secs: i64) {
        let defaults = crate::scheduler::Patience { ack: 180, timeout: 1_000_000, blocked: 86_400 };
        engine.l4_service().warn_if_nearly_overdue(run, run.started_at + chrono::Duration::seconds(secs), defaults).await;
    }

    async fn warnings(engine: &Engine, run: &Run) -> Vec<String> {
        let entries = engine.l4.store.run_entries(&run.id, 50).await.unwrap();
        entries.into_iter().filter(|e| e.kind == "timeout_warning").map(|e| e.message).collect()
    }

    #[tokio::test]
    async fn a_run_near_its_timeout_is_warned_in_its_own_session_once() {
        let (engine, runtime, root) = test_engine();
        let run = working_run(&engine).await;

        warn_at(&engine, &run, 799).await;
        assert!(runtime.submitted.lock().unwrap().is_empty(), "not before 80%");

        // `run` is the row as it was before the warning each time, as a tick
        // holding an old list has it: the stored row is what says "once".
        for secs in [800, 805, 990] {
            warn_at(&engine, &run, secs).await;
        }
        let submitted = runtime.submitted.lock().unwrap().clone();
        assert_eq!(submitted.len(), 1, "{submitted:?}");
        assert!(submitted[0].contains("In about 3 minutes it ends as failed"), "{}", submitted[0]);
        let stored = engine.l4_service().require_run(&run.id).await.unwrap();
        assert_eq!(stored.timeout_warned_at, Some(run.started_at + chrono::Duration::seconds(800)));
        assert_eq!(stored.status, RunStatus::Running, "a warning changes no status");
        assert_eq!(warnings(&engine, &run).await.len(), 1);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_session_on_a_prompt_is_warned_only_once_the_prompt_is_gone() {
        let (engine, runtime, root) = test_engine();
        let run = working_run(&engine).await;
        runtime.prompting.store(true, std::sync::atomic::Ordering::SeqCst);
        warn_at(&engine, &run, 800).await;
        assert!(runtime.submitted.lock().unwrap().is_empty(), "Enter would have answered the prompt");
        assert!(warnings(&engine, &run).await.is_empty());

        runtime.prompting.store(false, std::sync::atomic::Ordering::SeqCst);
        warn_at(&engine, &run, 805).await;
        assert_eq!(runtime.submitted.lock().unwrap().len(), 1);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_shell_is_never_typed_at() {
        let (engine, runtime, root) = test_engine();
        let run = working_run(&engine).await;
        runtime.shell.store(true, std::sync::atomic::Ordering::SeqCst);
        warn_at(&engine, &run, 900).await;
        assert!(runtime.submitted.lock().unwrap().is_empty(), "it would run the text as a command");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_run_that_blocked_since_the_tick_listed_it_is_not_warned() {
        let (engine, runtime, root) = test_engine();
        let listed = working_run(&engine).await;
        let blocked = RunPatch { status: Some(RunStatus::Blocked), blocked_since: Some(Utc::now()), ..Default::default() };
        engine.l4.store.update_run(&listed.id, &blocked).await.unwrap();
        warn_at(&engine, &listed, 900).await;
        assert!(runtime.submitted.lock().unwrap().is_empty(), "it is waiting for a person");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_warning_that_failed_to_send_is_journaled_and_not_typed_again() {
        let (engine, runtime, root) = test_engine();
        let run = working_run(&engine).await;
        runtime.submit_fails.store(true, std::sync::atomic::Ordering::SeqCst);
        warn_at(&engine, &run, 800).await;
        warn_at(&engine, &run, 805).await;
        assert_eq!(runtime.submitted.lock().unwrap().len(), 1, "the text may have arrived");
        let said = warnings(&engine, &run).await;
        assert_eq!(said.len(), 1);
        assert!(said[0].contains("could not be warned"), "{}", said[0]);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_answer_types_into_the_blocked_runs_own_session_and_journals_an_intervention() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "needs a key", None).await;
        let run = blocked_run(&engine, &task.id, "which key?").await;

        let response = engine
            .handle_request(Request::RunAnswer {
                id: run.id.clone(),
                text: "use the staging one".into(),
                reason: "it asked which key".into(),
            })
            .await;
        assert!(matches!(response, Response::Ok { .. }), "{response:?}");
        assert_eq!(*runtime.typed.lock().unwrap(), vec!["use the staging one".to_string(), "<enter>".to_string()]);

        let entries = engine.l4.store.run_entries(&run.id, 50).await.unwrap();
        let e = entry_of(&entries, ANSWER_KIND);
        assert_eq!(data_str(e, "by"), Some("the owner"));
        assert_eq!(data_str(e, "reason"), Some("it asked which key"));
        assert!(!e.message.contains("staging"), "the text itself is not journaled: {}", e.message);
        assert_eq!(
            engine.l4_service().require_run(&run.id).await.unwrap().status,
            RunStatus::Blocked,
            "whether it is unblocked is the agent's to say"
        );

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        assert_eq!(report.health.current.interventions, 1, "an answer is an intervention");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_task_answer_types_into_a_session_that_is_still_open() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "needs a key", None).await;
        blocked_run(&engine, &task.id, "which key?").await;
        let response = engine
            .handle_request(Request::TaskAnswer { id: task.id.clone(), text: "staging".into(), picked: Vec::new(), asked: None, reason: None, always: false })
            .await;
        match response {
            Response::Ok { data: Payload::Text { text } } => assert!(text.contains("typed into attempt 1"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(*runtime.typed.lock().unwrap(), vec!["staging".to_string(), "<enter>".to_string()]);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_task_answer_resumes_the_conversation_once_its_session_is_gone() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "merge?", None).await;
        let blocked = blocked_run(&engine, &task.id, "merge as-is or suppress?").await;
        runtime.gone.store(true, std::sync::atomic::Ordering::SeqCst);

        let answered = engine.l4_service().answer_task(&task.id, "merge as-is", &Asked::new(&Caller::Owner, None)).await.unwrap();
        let Answered::Resume { prev, note, .. } = answered else { panic!("a gone session is resumed, not typed into") };
        assert_eq!(prev.id, blocked.id);
        assert_eq!(prev.status, RunStatus::Failed);
        assert_eq!(prev.fail_kind, Some(FailKind::SessionGone));
        let said = note.result.unwrap();
        assert!(said.contains("You asked: merge as-is or suppress?"), "{said}");
        assert!(said.contains("merge as-is\n\nContinue the task"), "{said}");
        assert!(note.title.contains("the owner"), "{}", note.title);
        assert!(runtime.typed.lock().unwrap().is_empty(), "nothing typed into a gone session");

        let entries = engine.l4.store.run_entries(&blocked.id, 50).await.unwrap();
        let e = entry_of(&entries, ANSWER_KIND);
        assert_eq!(e.data.as_ref().unwrap()["resumes"], 1);
        assert!(!e.message.contains("merge as-is"), "a person's text is not journaled: {}", e.message);
        std::fs::remove_dir_all(root).ok();
    }

    /// A blocked run whose agent offered three answers, any of them to pick.
    async fn asking_run(engine: &Engine, task_id: &str) -> Run {
        let run = blocked_run(engine, task_id, "").await;
        ask(engine, &run, "which ones?", &["Docs", "Tests", "Version"]).await;
        run
    }

    async fn ask(engine: &Engine, run: &Run, question: &str, options: &[&str]) {
        let choice = choice::Choice { options: options.iter().map(|o| o.to_string()).collect(), multi: true, ..Default::default() };
        let entry = TaskEntry::new("agent", "blocked", question).in_run(&run.id).with_data(serde_json::json!({ "choice": choice }));
        engine.l4_service().entry(&run.task_id, entry).await;
    }

    async fn item_of(engine: &Engine, task: &Task) -> operations::Exception {
        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        report.attention.into_iter().find(|e| e.task_id.as_deref() == Some(task.id.as_str())).expect("the question is in the Inbox")
    }

    fn pick(task: &Task, picked: &[usize], text: &str, asked: Option<String>) -> Request {
        Request::TaskAnswer { id: task.id.clone(), text: text.into(), picked: picked.to_vec(), asked, reason: None, always: false }
    }

    /// `#463`: the Inbox shows what may be picked, two are, and the agent
    /// reads exactly those two.
    #[tokio::test]
    async fn two_of_three_options_reach_the_blocked_agent_and_the_question_is_settled() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "tidy up", None).await;
        let run = asking_run(&engine, &task.id).await;
        let shown = item_of(&engine, &task).await;
        assert_eq!((shown.options.len(), shown.multi, shown.answered_at), (3, true, None));

        match engine.handle_request(pick(&task, &[2, 0], "only the README", shown.asked.clone())).await {
            Response::Ok { data: Payload::Text { text } } => assert_eq!(text, "1 and 3 taken: typed into attempt 1's session"),
            other => panic!("{other:?}"),
        }
        let read = "Picked 2 of the 3 options: 1. \"Docs\"; 3. \"Version\" -- note: only the README";
        assert_eq!(*runtime.typed.lock().unwrap(), vec![read.to_string(), "<enter>".to_string()]);

        let entries = engine.l4.store.run_entries(&run.id, 50).await.unwrap();
        let answer = entry_of(&entries, ANSWER_KIND);
        let data = answer.data.as_ref().unwrap();
        assert_eq!((&data["picked"], &data["chars"]), (&serde_json::json!([0, 2]), &read.chars().count().into()));
        let asked_at: DateTime<Utc> = serde_json::from_value(data["offered_at"].clone()).unwrap();
        assert!(entries.iter().any(|e| e.at == asked_at && e.message == "which ones?"), "the numbers are explained by that entry");
        assert!(!format!("{answer:?}").contains("README") && !format!("{answer:?}").contains("Version"), "no words: {answer:?}");

        // Answered, and the agent has not said so yet: nobody is asked.
        let after = item_of(&engine, &task).await;
        assert_eq!(after.answered_at, Some(answer.at));
        assert!(after.options.is_empty() && after.asked.is_none());
        let again = engine.handle_request(pick(&task, &[1], "", shown.asked)).await;
        assert!(matches!(&again, Response::Error { message, .. } if message.contains("answered already")), "{again:?}");
        std::fs::remove_dir_all(root).ok();
    }

    /// Options are checked where the agent can still change them: at its
    /// report. A refused one records nothing, and the run goes on as it was.
    #[tokio::test]
    async fn a_report_offers_answers_only_with_a_question_and_only_ones_a_person_can_pick() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "tidy up", None).await;
        let run = run_of(&engine, &task.id).await;
        let report = |status: &str, message: &str, options: &[&str]| -> Request {
            let report = serde_json::json!({ "status": status, "message": message, "token": run.token, "choice": { "options": options } });
            Request::TaskReport { id: task.id.clone(), report: serde_json::from_value(report).unwrap() }
        };
        for (request, why) in [
            (report("running", "going on", &["a", "b"]), "--status blocked"),
            (report("blocked", " ", &["a", "b"]), "--message"),
            (report("blocked", "which?", &["a"]), "at least 2"),
            (report("blocked", "which?", &["a", "b", "c", "d", "e"]), "at most 4 options"),
        ] {
            let refused = engine.handle_request(request).await;
            assert!(matches!(&refused, Response::Error { code, message } if code == "bad_request" && message.contains(why)), "{refused:?}");
        }
        assert!(engine.l4.store.run_entries(&run.id, 50).await.unwrap().iter().all(|e| e.source != "agent"), "nothing was recorded");

        assert!(matches!(engine.handle_request(report("blocked", "which?", &["a", "b"])).await, Response::Ok { .. }));
        let entries = engine.l4.store.run_entries(&run.id, 50).await.unwrap();
        assert_eq!(entry_of(&entries, "blocked").data, Some(serde_json::json!({ "choice": { "options": ["a", "b"] } })));
        assert_eq!(item_of(&engine, &task).await.options, ["a", "b"]);
        std::fs::remove_dir_all(root).ok();
    }

    /// A pick is checked before its run is touched, so a wrong one leaves
    /// the question as it was -- also when the session is gone and a right
    /// one would end the attempt.
    #[tokio::test]
    async fn a_pick_the_waiting_question_does_not_take_changes_nothing() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "tidy up", None).await;
        let run = asking_run(&engine, &task.id).await;
        let first = item_of(&engine, &task).await.asked;
        runtime.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        ask(&engine, &run, "and which now?", &["Docs", "Tests"]).await;
        for (picked, asked, why) in
            [(vec![0, 2], None, "no option 3"), (vec![0], first, "has changed since you were shown it")]
        {
            let refused = engine.handle_request(pick(&task, &picked, "", asked)).await;
            assert!(matches!(&refused, Response::Error { message, .. } if message.contains(why)), "{refused:?}");
        }
        assert_eq!(engine.l4_service().require_run(&run.id).await.unwrap().status, RunStatus::Blocked);

        // A question that offers nothing is answered in words.
        let plain = task_in(&engine, "demo", "a key", None).await;
        blocked_run(&engine, &plain.id, "which key?").await;
        let refused = engine.handle_request(pick(&plain, &[0], "", None)).await;
        assert!(matches!(&refused, Response::Error { message, .. } if message.contains("nothing to pick from")), "{refused:?}");
        let refused = engine.handle_request(pick(&plain, &[], "", None)).await;
        assert!(matches!(&refused, Response::Error { message, .. } if message.contains("needs some text")), "{refused:?}");
        assert!(runtime.typed.lock().unwrap().is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_pick_resumes_the_conversation_of_a_gone_session_with_the_options_it_answers() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "tidy up", None).await;
        let blocked = asking_run(&engine, &task.id).await;
        runtime.gone.store(true, std::sync::atomic::Ordering::SeqCst);
        let two = Answer { text: "", picked: &[0, 2], asked: None };
        let answered = engine.l4_service().answer_task(&task.id, two, &owner("r")).await.unwrap();
        let Answered::Resume { prev, note, picked } = answered else { panic!("resumed") };
        assert_eq!((prev.id, picked.unwrap().options), (blocked.id.clone(), vec![0, 2]));
        let said = note.result.unwrap();
        assert!(said.contains("You asked: which ones?\n\nThe options were:\n1. Docs\n2. Tests\n3. Version\n\n"), "{said}");
        assert!(said.contains("Picked 2 of the 3 options: 1. \"Docs\"; 3. \"Version\"\n\nContinue"), "{said}");
        let entries = engine.l4.store.run_entries(&blocked.id, 50).await.unwrap();
        let data = entry_of(&entries, ANSWER_KIND).data.clone().unwrap();
        assert_eq!((&data["picked"], &data["resumes"]), (&serde_json::json!([0, 2]), &1.into()));
        std::fs::remove_dir_all(root).ok();
    }

    /// "None of them" is an answer where the question allows it, and it is
    /// one on purpose: an empty answer to any other question stays refused.
    #[tokio::test]
    async fn none_of_them_is_an_answer_where_the_question_takes_it() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "tidy up", None).await;
        asking_run(&engine, &task.id).await;
        assert!(matches!(engine.handle_request(pick(&task, &[], "", None)).await, Response::Ok { .. }));
        assert_eq!(runtime.typed.lock().unwrap()[0], "Picked none of the 3 options");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_task_whose_blocked_run_timed_out_is_answered_by_resuming_it() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "overnight", None).await;
        let blocked = blocked_run(&engine, &task.id, "which region?").await;
        engine.l4_service().fail_run(&blocked.id, FailKind::BlockedTimeout, "nobody answered").await;

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        let item = report.attention.iter().find(|e| e.task_id.as_deref() == Some(task.id.as_str())).unwrap();
        assert_eq!(item.actions.first(), Some(&factory_core::operations::Action::Answer), "{item:?}");
        assert!(item.reason.contains("which region?"), "{}", item.reason);

        let answered = engine.l4_service().answer_task(&task.id, "eu-central", &owner("morning")).await.unwrap();
        assert!(matches!(answered, Answered::Resume { ref prev, .. } if prev.id == blocked.id));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_task_answer_is_refused_with_no_question_to_answer() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "t", None).await;
        let run = run_of(&engine, &task.id).await;
        engine
            .l4.store
            .update_run(&run.id, &RunPatch { status: Some(RunStatus::Running), session: Some(session(&run)), ..Default::default() })
            .await
            .unwrap();
        let err = engine.l4_service().answer_task(&task.id, "yes", &owner("r")).await.err().unwrap();
        assert!(err.to_string().contains("not waiting for an answer"), "{err}");
        let err = engine.l4_service().answer_task(&task.id, "  ", &owner("r")).await.err().unwrap();
        assert!(err.to_string().contains("needs some text"), "{err}");
        engine
            .l4.store
            .update_run(&run.id, &RunPatch { status: Some(RunStatus::Done), ..Default::default() })
            .await
            .unwrap();
        let err = engine.l4_service().answer_task(&task.id, "yes", &owner("r")).await.err().unwrap();
        assert!(err.to_string().contains("no question waiting"), "{err}");
        assert!(runtime.typed.lock().unwrap().is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_answer_is_refused_without_a_reason_or_a_blocked_run() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "t", None).await;
        let blocked = blocked_run(&engine, &task.id, "?").await;
        let err = engine.l4_service().answer_run(&blocked.id, "yes", &Asked::new(&Caller::Owner, Some("   ".into()))).await.unwrap_err();
        assert!(err.to_string().contains("needs a reason"), "{err}");

        engine
            .l4.store
            .update_run(&blocked.id, &RunPatch { status: Some(RunStatus::Running), clear_blocked: true, ..Default::default() })
            .await
            .unwrap();
        let err = engine.l4_service().answer_run(&blocked.id, "yes", &owner("r")).await.unwrap_err();
        assert!(err.to_string().contains("not blocked"), "{err}");
        assert!(runtime.typed.lock().unwrap().is_empty(), "nothing typed on a refusal");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn run_cancel_and_pause_journal_who_asked_and_why() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "weekly", Some(Schedule::Every { seconds: 3600 })).await;

        let run = run_of(&engine, &task.id).await;
        let response = engine
            .handle_request(Request::TaskCancel { id: task.id.clone(), reason: Some("wrong branch".into()), run: None })
            .await;
        assert!(matches!(response, Response::Ok { .. }), "{response:?}");
        let entries = engine.l4.store.run_entries(&run.id, 50).await.unwrap();
        let e = entry_of(&entries, "cancel_requested");
        assert_eq!(data_str(e, "reason"), Some("wrong branch"));

        let response = engine
            .handle_request(Request::TaskUpdate {
                id: task.id.clone(),
                patch: TaskPatch { schedule_paused: Some(true), ..Default::default() },
                reason: Some("stop the line".into()),
            })
            .await;
        assert!(matches!(response, Response::Ok { data: Payload::Task { .. } }), "{response:?}");
        let entries = engine.l4.store.entries(&task.id, 50).await.unwrap();
        let e = entry_of(&entries, "schedule_paused");
        assert_eq!(e.source, "owner");
        assert_eq!(data_str(e, "reason"), Some("stop the line"));
        assert!(e.message.contains("by the owner: stop the line"), "{}", e.message);

        let response = engine
            .handle_request(Request::TaskRun { override_wait: false, id: task.id.clone(), reason: Some("try again".into()), continue_run: false })
            .await;
        assert!(matches!(response, Response::Ok { .. }), "{response:?}");
        let entries = engine.l4.store.entries(&task.id, 50).await.unwrap();
        assert_eq!(data_str(entry_of(&entries, "run_requested"), "reason"), Some("try again"));
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn an_agent_asking_is_journaled_as_an_agent_and_a_blank_reason_is_none() {
        let caller = Caller::Agent { scope: "demo".into(), name: "w".into(), role: Role::worker(), run_id: None };
        let asked = Asked::new(&caller, Some("  ".into()));
        assert_eq!(asked.source, "agent");
        assert!(asked.by.contains("w"));
        assert_eq!(asked.reason, None);
        assert_eq!(asked.words(), format!("by {}", asked.by));
    }

    // -- review fixes -------------------------------------------------------

    #[tokio::test]
    async fn only_the_owners_answers_and_runs_again_are_interventions() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "flaky", None).await;
        let first = run_of(&engine, &task.id).await;
        engine.l4_service().fail_run(&first.id, FailKind::AgentFailed, "exit 1").await;
        // An agent asks for the run again: journaled with its queued_at,
        // exactly as `task.run` writes it.
        let again = run_of(&engine, &task.id).await;
        let agent = Asked::new(
            &Caller::Agent { scope: "demo".into(), name: "foreman".into(), role: Role::worker(), run_id: None },
            Some("tidying up".into()),
        );
        engine
            .l4_service()
            .entry(
                &task.id,
                agent.entry(RUN_REQUESTED_KIND, "run requested".into(), serde_json::json!({ "queued_at": again.queued_at })),
            )
            .await;
        // And answers a blocked run of another task.
        let other = task_in(&engine, "demo", "asks", None).await;
        let blocked = blocked_run(&engine, &other.id, "?").await;
        engine.l4_service().entry(&other.id, agent.entry(ANSWER_KIND, "answered".into(), serde_json::json!({})).in_run(&blocked.id)).await;

        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        assert_eq!(report.health.current.interventions, 0, "nothing here was the owner's doing");

        // The owner's answer is.
        engine.l4_service().answer_run(&blocked.id, "yes", &owner("it asked")).await.unwrap();
        let report = engine.operations_report(None, HealthWindow::Week, false).await.unwrap();
        assert_eq!(report.health.current.interventions, 1);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn skipping_a_queued_retry_resumes_the_regular_slot_it_stood_in_front_of() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "hourly", Some(Schedule::Every { seconds: 3600 })).await;
        let regular = Utc::now() + Duration::minutes(40);
        engine
            .l4.store
            .update(
                &task.id,
                &TaskPatch {
                    next_run_at: Some(Utc::now() + Duration::minutes(5)),
                    pending_retry: Some(factory_core::task::PendingRetry { attempts: 1, resume_at: regular }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        let skipped = engine.l4_service().skip_next(&task.id, None, &owner("not today")).await.unwrap();
        assert_eq!(skipped.next_run_at, Some(regular), "the regular slot, not one drifted by the backoff");
        assert!(skipped.pending_retry.is_none());
        let entries = engine.l4.store.entries(&task.id, 50).await.unwrap();
        let e = entry_of(&entries, "slot_skipped");
        assert!(e.message.contains(&regular.to_rfc3339()), "{}", e.message);

        // A streak whose regular slot has passed as well resumes from now.
        engine
            .l4.store
            .update(
                &task.id,
                &TaskPatch {
                    pending_retry: Some(factory_core::task::PendingRetry {
                        attempts: 1,
                        resume_at: Utc::now() - Duration::minutes(10),
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let skipped = engine.l4_service().skip_next(&task.id, None, &owner("still not")).await.unwrap();
        let next = skipped.next_run_at.unwrap();
        assert!(next > Utc::now() && next <= Utc::now() + Duration::seconds(3600), "{next}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_skip_for_a_slot_that_moved_on_is_refused_and_the_scheduler_leaves_a_skipped_slot_alone() {
        let (engine, _, root) = test_engine();
        let task = task_in(&engine, "demo", "hourly", Some(Schedule::Every { seconds: 3600 })).await;
        let seen = task.next_run_at.unwrap();

        let stale = seen - Duration::hours(1);
        let err = engine.l4_service().skip_next(&task.id, Some(stale), &owner("x")).await.unwrap_err();
        assert!(err.to_string().contains("moved on"), "{err}");
        assert_eq!(engine.l4_service().require(&task.id).await.unwrap().next_run_at, Some(seen), "nothing moved");

        // The scheduler read the task as due; a skip lands before it fires.
        let as_the_scheduler_saw_it = engine.l4_service().require(&task.id).await.unwrap();
        engine.l4_service().skip_next(&task.id, Some(seen), &owner("x")).await.unwrap();
        assert!(engine.l4_service().still_due(&as_the_scheduler_saw_it).await.is_none(), "the skipped slot is not fired");
        let fresh = engine.l4_service().require(&task.id).await.unwrap();
        assert!(engine.l4_service().still_due(&fresh).await.is_some());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_answer_is_on_record_once_typed_even_when_enter_fails() {
        let (engine, runtime, root) = test_engine();
        let task = task_in(&engine, "demo", "t", None).await;
        let run = blocked_run(&engine, &task.id, "?").await;
        runtime.keys_fail.store(true, std::sync::atomic::Ordering::SeqCst);

        assert!(engine.l4_service().answer_run(&run.id, "yes", &owner("it asked")).await.is_err());
        let kinds: Vec<String> = engine.l4.store.run_entries(&run.id, 50).await.unwrap().into_iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&ANSWER_KIND.to_string()), "{kinds:?}");
        assert!(kinds.contains(&"answer_unsent".to_string()), "{kinds:?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn signposts_are_reused_until_a_scenario_file_changes() {
        let (engine, _, root) = test_engine();
        let dir = root.join(".factory/scenarios");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("slow-year.yaml");
        std::fs::write(&file, "name: slow-year\ntitle: A slow year\nsignposts:\n  - { metric: throughput_week, below: 999 }\n").unwrap();

        let now = Utc::now();
        assert_eq!(engine.triggered_signposts_cached(now).await.unwrap().len(), 1);
        assert!(engine.l5.signpost_cache.is_populated(), "kept by L5");
        assert_eq!(engine.triggered_signposts_cached(now).await.unwrap().len(), 1, "served from the cache");

        std::fs::remove_file(&file).unwrap();
        assert!(engine.triggered_signposts_cached(now).await.unwrap().is_empty(), "a removed file is not answered from the cache");
        std::fs::remove_dir_all(root).ok();
    }
}
