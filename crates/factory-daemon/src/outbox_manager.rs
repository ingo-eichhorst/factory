//! The manager goes first (`#463`): with `notifications.manager_first` every
//! message that is not urgent is put to the orchestrator before the owner
//! hears of it.
//!
//! L4's half, over the outbox's rows (`outbox.rs`) and the tasks. Who has
//! what, and what the manager reads, is `factory_process::owner_messages::
//! manager`, pure. Here a pass gives the turns (`turns`), makes the decision
//! tasks (`ask`), and takes back what was not decided in time; `decide_item`
//! is what becomes of a decision, and `answer_owner_message` of the owner's.
//!
//! What holds throughout:
//!
//! - **Once.** A message has one turn. It is written down, with the id of
//!   the decision task, before that task is made: a daemon that stops in
//!   between leaves the owner an undecided message, never the manager the
//!   same one twice.
//! - **Nothing the manager may not see** is in a decision task, which is
//!   stored and read by its model: no message of a scope under
//!   `orchestrator.exclude`, or nested below one, or with such a scope's
//!   words in it. Asked again right before the prompt is written.
//! - **It always ends.** By a decision, by the end of the decision task, by
//!   `max_wait`, or because there is no manager any more.

use crate::escalation::{self, Decided, Handing, DECIDES_RUN, DECISION_KIND};
use crate::l4_service::L4Service;
use crate::operations::Asked;
use crate::outbox::{facts, lineage};
use chrono::{DateTime, Duration, Utc};
use factory_core::choice::{self, Choice};
use factory_core::config::OrchestratorConfig;
use factory_core::error::{FactoryError, Result};
use factory_core::protocol::{Decision, StandingRules};
use factory_core::run::RunStatus;
use factory_core::task::{CloseReason, NewTask, Task, TaskEntry, TaskFilter, TaskStatus};
use factory_process::owner_messages::manager::{self, goes_in_a_batch, short_id};
use factory_process::owner_messages::rules::{self, StandingRule};
use factory_process::owner_messages::sync::Change;
use factory_process::owner_messages::{
    route, Class, Handover, ManagerTurn, Outcome, OwnerItem, OwnerMessage, State, Undecided,
    SOURCE_BRIDGE, SOURCE_BUDGET, SOURCE_NOTIFY,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// On a decision task: the ids of the owner messages it decides.
pub(crate) const DECIDES_ITEMS: &str = "decides.items";
/// A decision task carries one of these: the run whose question it decides,
/// the owner messages it was given, or both.
pub(crate) const DECISION_LABELS: [&str; 2] = [DECIDES_RUN, DECIDES_ITEMS];
/// On one that was made for several updates at once.
pub(crate) const DECIDES_BATCH: &str = "decides.batch";
/// On the task that carries out what the owner decided: the owner message.
pub(crate) const CARRIES_OUT: &str = "carries_out.item";

/// How long a decision task may be there without a run before it is started
/// again: the daemon stopped between making and starting it.
const UNSTARTED_SECONDS: i64 = 60;
/// How far back a decision task's journal is read for what it decided.
const DECISIONS: u32 = 1000;

/// The orchestrator, while it goes first.
struct Manager {
    orchestrator: OrchestratorConfig,
    max_wait: Duration,
    batch: Duration,
}

/// A decision task to make, for the messages that name it as their turn's.
pub(crate) struct Ask {
    task_id: String,
    messages: Vec<String>,
}

/// What a pass does about the manager once its rows are written.
#[derive(Default)]
pub(crate) struct Turns {
    asks: Vec<Ask>,
    /// Decision tasks that were made and never started.
    unstarted: Vec<String>,
    /// Messages whose turn began or ended, for the journal.
    given: Vec<String>,
    over: Vec<String>,
    /// Decision tasks there may be nothing left to decide in.
    moot: BTreeSet<String>,
}

/// What the owner's word on a message comes to.
pub(crate) enum Answering {
    /// It is a run's question: `task.answer` takes it.
    Question { task: String, asked: Option<String> },
    /// The task that carries it out, for the caller to start.
    CarryOut { task: String },
}

impl L4Service<'_> {
    fn manager(&self) -> Option<Manager> {
        let config = self.wiring.snapshot().config;
        let first = config.notifications.as_ref()?.manager_first.as_ref()?.clone();
        let orchestrator = config.daemon.orchestrator.clone().filter(|o| o.enabled)?;
        config.scope.as_ref()?;
        Some(Manager { orchestrator, max_wait: first.max_wait(), batch: first.batch() })
    }

    /// Whether every message is the orchestrator's first: `manager_first:` is
    /// set, and there is one.
    pub(crate) fn manager_goes_first(&self) -> bool {
        self.manager().is_some()
    }

    /// Whether one of `scopes` is kept from the orchestrator: excluded or
    /// private, or nested below one that is. Without an orchestrator none is.
    pub(crate) fn kept_from_manager<'s>(&self, scopes: impl IntoIterator<Item = &'s str>) -> bool {
        let snapshot = self.wiring.snapshot();
        if snapshot.config.daemon.orchestrator.is_none() {
            return false;
        }
        let (tree, kept) = (snapshot.scope_tree(), snapshot.kept_from_orchestrator());
        scopes.into_iter().any(|s| lineage(&tree, s).iter().any(|name| kept.contains(name)))
    }

    fn item_kept_from_manager(&self, item: &OwnerItem) -> bool {
        self.kept_from_manager(item.scope.iter().chain(&item.also_of).map(String::as_str))
    }

    fn policy_path(&self, orchestrator: &OrchestratorConfig) -> Option<PathBuf> {
        orchestrator.policy.as_ref().map(|p| self.wiring.snapshot().root.join(p))
    }

    // ================================================================= a pass

    /// Whose turn each message is, before what changed is written. `taken`
    /// are the messages a later attempt goes on under, each with the run that
    /// asked first (`sync::same_question`).
    pub(crate) async fn turns(
        &self,
        changes: &[Change],
        taken: &[(String, String)],
        rows: &mut BTreeMap<String, OwnerMessage>,
        now: DateTime<Utc>,
    ) -> Result<Turns> {
        let mut turns = Turns::default();
        let manager = self.manager();
        for (id, run) in taken {
            if let Some(message) = rows.get_mut(id) {
                self.go_on(message, run).await?;
            }
        }
        for change in changes {
            let id = &change.message().id;
            match change {
                Change::Reopened(_) => {
                    if let Some(message) = rows.get_mut(id) {
                        self.renew(message, false).await?;
                    }
                }
                Change::Queued(_) => {
                    let (true, Some(message)) = (manager.is_some(), rows.get_mut(id)) else { continue };
                    if self.begin(message, now).await? {
                        turns.given.push(id.clone());
                    }
                }
                Change::Settled(message) => turns.moot.extend(message.manager.iter().filter_map(|turn| turn.task_id.clone())),
                Change::Refreshed(_) => {}
            }
        }

        let waiting: Vec<String> = rows.values().filter(|m| m.is_open() && m.awaits_manager()).map(|m| m.id.clone()).collect();
        for id in waiting {
            let message = rows.get_mut(&id).expect("just listed");
            if let Some(because) = self.still_the_managers(manager.as_ref(), message, &mut turns, now).await? {
                message.end_turn(Outcome::Undecided { at: now, because }, now);
                turns.moot.extend(message.manager.as_ref().and_then(|turn| turn.task_id.clone()));
                turns.over.push(id);
                continue;
            }
            // A rule of the owner's made it urgent meanwhile: both have it.
            if message.class == Class::Urgent && message.state == State::WithManager {
                message.state = State::Waiting;
            }
            let turn = message.manager.as_mut().expect("it awaits the manager");
            if turn.task_id.is_none() && !goes_in_a_batch(message) {
                let task_id = uuid::Uuid::new_v4().to_string();
                hand_over(message, &task_id, now);
                turns.asks.push(Ask { task_id, messages: vec![id] });
            }
        }
        if let Some(manager) = &manager {
            let due = manager::collected(rows.values(), manager.batch, now);
            if !due.is_empty() && !self.a_batch_is_open().await? {
                let task_id = uuid::Uuid::new_v4().to_string();
                for id in &due {
                    hand_over(rows.get_mut(id).expect("it was collected from them"), &task_id, now);
                }
                turns.asks.push(Ask { task_id, messages: due });
            }
        }
        Ok(turns)
    }

    /// Give a new message to the manager, when it may have it. Whether it is
    /// the manager's now.
    async fn begin(&self, message: &mut OwnerMessage, now: DateTime<Utc>) -> Result<bool> {
        let item = &message.item;
        // What somebody wrote to the owner, and that the owner cannot be
        // reached, are for the owner. So is a budget (#471): nobody else may
        // release it, and the manager's own run may be what it holds.
        if [SOURCE_NOTIFY, SOURCE_BRIDGE, SOURCE_BUDGET].contains(&item.source.as_str()) || self.item_kept_from_manager(item) {
            return Ok(false);
        }
        if let Some(task) = match &item.task_id {
            Some(id) => self.state.store.get(id).await?,
            None => None,
        } {
            if task.bench_origin.is_some() || is_a_decision(&task) {
                return Ok(false);
            }
            if item.is_answerable() {
                match self.handing(item).await? {
                    Handing::Nothing => {}
                    // It had the question before the message was there.
                    Handing::Asked { task_id, at } => {
                        let turn = ManagerTurn { task_id: Some(task_id), asked_at: Some(at), ..ManagerTurn::new(at) };
                        message.give_to_manager(now);
                        message.manager = Some(turn);
                        return Ok(true);
                    }
                    Handing::Over(outcome) => {
                        if let Some(outcome) = outcome {
                            message.manager = Some(ManagerTurn { outcome: Some(outcome), ..ManagerTurn::new(now) });
                            message.dress();
                        }
                        return Ok(false);
                    }
                }
                if self.orchestrator_for(&task).await?.is_err() {
                    return Ok(false);
                }
            }
        }
        message.give_to_manager(now);
        Ok(true)
    }

    /// Why `message`, which the manager has, is the owner's now -- or `None`
    /// while it is still the manager's.
    async fn still_the_managers(
        &self,
        manager: Option<&Manager>,
        message: &OwnerMessage,
        turns: &mut Turns,
        now: DateTime<Utc>,
    ) -> Result<Option<Undecided>> {
        let Some(manager) = manager.filter(|_| !self.item_kept_from_manager(&message.item)) else {
            return Ok(Some(Undecided::NoManager));
        };
        let turn = message.manager.as_ref().expect("it awaits the manager");
        if let Some(id) = &turn.task_id {
            // Gone, closed, or failed: nobody will decide it there. The end of
            // its run says so at once (`decision_task_ended`); this is for a
            // daemon that was not there to hear it.
            let task = self.state.store.get(id).await?;
            let Some(task) = task.filter(|t| !t.is_settled()) else { return Ok(Some(Undecided::Ended)) };
            let made = turn.asked_at.unwrap_or(turn.since);
            if task.status == TaskStatus::Pending && task.runs == 0 && task.slot_wait.is_none() && made + Duration::seconds(UNSTARTED_SECONDS) <= now {
                turns.unstarted.push(task.id);
            }
        }
        Ok((turn.since + manager.max_wait <= now).then_some(Undecided::TimeUp))
    }

    /// A decision task for updates that is not over. Found by its label and
    /// not by the messages in it: they may all have gone to the owner while
    /// the manager still works on them.
    async fn a_batch_is_open(&self) -> Result<bool> {
        let root = self.wiring.snapshot().config.scope.map(|s| s.name);
        let tasks = self.state.store.list(&TaskFilter { scope: root, ..Default::default() }).await?;
        Ok(tasks.iter().any(|t| t.labels.contains_key(DECIDES_BATCH) && !t.is_settled()))
    }

    /// Whether the task `id` is the manager deciding something.
    pub(crate) async fn is_decision_task(&self, id: &str) -> Result<bool> {
        Ok(self.state.store.get(id).await?.is_some_and(|task| is_a_decision(&task)))
    }

    /// The messages of a turn that began or ended, in the journal.
    pub(crate) async fn journal_turns(&self, turns: &Turns, rows: &BTreeMap<String, OwnerMessage>) {
        for message in turns.given.iter().filter_map(|id| rows.get(id)) {
            self.outbox_entry("owner_message_to_manager", format!("{} is the manager's first", message.item.key), facts(message)).await;
        }
        for message in turns.over.iter().filter_map(|id| rows.get(id)) {
            self.journal_decided(message).await;
        }
    }

    async fn journal_decided(&self, message: &OwnerMessage) {
        let Some(outcome) = message.outcome() else { return };
        let mut data = facts(message);
        data["decision"] = outcome.as_str().into();
        data["decision_task"] = message.manager.as_ref().and_then(|t| t.task_id.clone()).into();
        if let Outcome::Undecided { because, .. } = outcome {
            data["because"] = serde_json::json!(because);
        }
        self.outbox_entry("owner_message_decided", format!("{}: {} by the manager", message.item.key, outcome.as_str()), data).await;
    }

    /// Make the decision tasks of `turns`, and close those there is nothing
    /// left to decide in. The tasks for the caller to start. One that could
    /// not be made leaves its messages without a task, and the next pass
    /// gives them to the owner.
    pub(crate) async fn ask(&self, turns: Turns) -> Vec<String> {
        let mut start = turns.unstarted;
        for ask in turns.asks {
            match self.ask_one(&ask).await {
                Ok(true) => start.push(ask.task_id),
                Ok(false) => {}
                Err(e) => tracing::warn!(task = %ask.task_id, "the manager could not be asked: {e}"),
            }
        }
        for task in turns.moot {
            self.close_moot(&task).await;
        }
        start.sort();
        start.dedup();
        start
    }

    async fn ask_one(&self, ask: &Ask) -> Result<bool> {
        let Some(manager) = self.manager() else { return Ok(false) };
        let root = self.wiring.snapshot().config.scope.map(|s| s.name);
        let mut messages = self.state.outbox.store.get(&ask.messages).await?;
        messages.retain(|m| m.is_open() && m.awaits_manager() && !self.item_kept_from_manager(&m.item));
        messages.sort_by(|a, b| (a.item.since, &a.id).cmp(&(b.item.since, &b.id)));
        let title = match messages.as_slice() {
            [] => return Ok(false),
            [one] => {
                if let Some((task, run, waiting, entries)) = self.question_behind(&one.item).await? {
                    let handed = Some((one.id.as_str(), ask.task_id.as_str()));
                    self.ask_orchestrator(&task, &run, &waiting, &manager.orchestrator, &entries, handed).await?;
                    return Ok(true);
                }
                // Answered since the sources were looked at.
                if one.item.is_answerable() {
                    return Ok(false);
                }
                format!("Decide: {}", escalation::truncate(&one.item.title, 80))
            }
            several => format!("Decide: {} updates", several.len()),
        };
        let policy = self.policy_path(&manager.orchestrator).map(|p| p.display().to_string());
        let mut labels = BTreeMap::from([(DECIDES_ITEMS.to_string(), messages.iter().map(|m| m.id.as_str()).collect::<Vec<_>>().join(","))]);
        if messages.iter().all(goes_in_a_batch) {
            labels.insert(DECIDES_BATCH.to_string(), messages.len().to_string());
        }
        let new = NewTask {
            title,
            instructions: manager::prompt(&messages.iter().collect::<Vec<_>>(), policy.as_deref()),
            scope: root,
            agent: Some(manager.orchestrator.agent.clone()),
            worktree: Some(false),
            labels,
            ..Default::default()
        };
        self.create_decision(new, Some(ask.task_id.clone())).await?;
        Ok(true)
    }

    /// Close the decision task `id` when nothing in it waits for the manager
    /// any more and nobody is working on it: it was settled at its source, or
    /// the owner has it. What waits for a manager that is not there would
    /// otherwise all be done once it is back.
    async fn close_moot(&self, id: &str) {
        let Ok(Some(task)) = self.state.store.get(id).await else { return };
        if task.status.is_terminal() || !task.labels.contains_key(DECIDES_ITEMS) {
            return;
        }
        let Ok(messages) = self.handed_to(&task).await else { return };
        let waiting = messages.iter().any(|m| m.is_open() && m.awaits_manager());
        if waiting || !matches!(self.state.store.active_run(id).await, Ok(None)) {
            return;
        }
        let by = Asked {
            by: "the outbox".into(),
            scope: None,
            source: "daemon",
            reason: Some("nothing in it is waiting for the manager any more".into()),
        };
        // Refused when a run began in between, and then it is not moot.
        let _ = self.close_task(id, CloseReason::NotPlanned, None, &by).await;
    }

    // ================================================== one question, several runs

    /// `message` was asked by `first` and goes on under a later attempt
    /// (`sync::same_question`): what was said and sent of it is written into
    /// that attempt's journal, where an answer from anywhere looks for it.
    async fn go_on(&self, message: &mut OwnerMessage, first: &str) -> Result<()> {
        let (Some(task), Some(run)) = (message.item.task_id.clone(), message.item.run_id.clone()) else { return Ok(()) };
        let before = self.state.store.run_entries(first, escalation::QUESTION_ENTRIES).await?;
        let newest = |kind: &str| before.iter().rev().find(|e| e.kind == kind);
        if matches!(message.outcome(), Some(Outcome::Escalated { .. })) {
            if let Some(entry) = newest(escalation::ORCHESTRATOR_ESCALATED_KIND) {
                // Its words went when the first attempt's message settled.
                if let Some(turn) = &mut message.manager {
                    turn.outcome = Some(Outcome::Escalated { at: entry.at, handover: handover_of(entry) });
                }
                message.dress();
                self.again(&task, &run, entry, first).await;
            }
        }
        let sent = newest(escalation::ESCALATION_SENT_KIND)
            .filter(|e| e.data.as_ref().and_then(|d| d.get("owner_message")?.as_str()) == Some(message.id.as_str()));
        if let Some(entry) = sent {
            self.again(&task, &run, entry, first).await;
        }
        // The manager was still at it. If it still is, its answer is about
        // the same question; otherwise it gets this one from the start, since
        // whatever it said came when nobody was asking any more.
        self.renew(message, true).await
    }

    /// `message` is back and the manager had not decided it. When its
    /// decision task was closed before the manager ever saw it, it gets
    /// another; so does one that was seen if `seen` says so.
    async fn renew(&self, message: &mut OwnerMessage, seen: bool) -> Result<()> {
        let Some(turn) = message.manager.as_mut().filter(|turn| turn.outcome.is_none()) else { return Ok(()) };
        let Some(id) = &turn.task_id else { return Ok(()) };
        let over = match self.state.store.get(id).await? {
            Some(task) => task.is_settled() && (seen || task.runs == 0),
            None => true,
        };
        if over {
            turn.task_id = None;
            turn.asked_at = None;
        }
        Ok(())
    }

    async fn again(&self, task: &str, run: &str, entry: &TaskEntry, first: &str) {
        let mut data = entry.data.clone().unwrap_or_default();
        data["from_run"] = first.into();
        self.entry(task, TaskEntry::new(&entry.source, &entry.kind, entry.message.clone()).in_run(run).with_data(data)).await;
    }

    // ============================================================== a decision

    /// The owner messages decision task `decider` was given: by its label, or
    /// -- for one made before `manager_first:` was set -- by the messages that
    /// name it. The message has the last word: a label is whatever somebody
    /// wrote on a task, and decides nothing by itself.
    pub(crate) async fn handed_to(&self, decider: &Task) -> Result<Vec<OwnerMessage>> {
        let is_its = |m: &OwnerMessage| m.manager.as_ref().and_then(|t| t.task_id.as_deref()) == Some(decider.id.as_str());
        let ids = labelled(decider);
        if !ids.is_empty() {
            let mut messages = self.state.outbox.store.get(&ids).await?;
            messages.retain(is_its);
            messages.sort_by_key(|m| ids.iter().position(|id| *id == m.id));
            return Ok(messages);
        }
        if !decider.labels.contains_key(DECIDES_RUN) || self.wiring.snapshot().config.notifications.is_none() {
            return Ok(Vec::new());
        }
        let mut open = self.state.outbox.store.known(Utc::now()).await?;
        open.retain(is_its);
        Ok(open)
    }

    /// The manager's decision on one of `handed`. Everything that can be
    /// wrong with it is refused before anything is written down: a malformed
    /// decision does not use up the one a message gets.
    pub(crate) async fn decide_item(&self, decider: &Task, handed: Vec<OwnerMessage>, decision: Decision, now: DateTime<Utc>) -> Result<Decided> {
        let bad = |why: String| Err(FactoryError::BadRequest(why));
        let named = match &decision {
            Decision::Answer { .. } => None,
            Decision::Escalate { item, .. } | Decision::Settle { item, .. } => item.as_deref(),
        };
        let message = one_of(&handed, named)?;
        let decided = self.state.store.entries(&decider.id, DECISIONS).await?;
        let names = |e: &TaskEntry| {
            let items = e.data.as_ref().and_then(|d| d.get("items")?.as_array()).cloned().unwrap_or_default();
            items.iter().any(|i| i.get("id").and_then(|id| id.as_str()) == Some(message.id.as_str()))
        };
        if decided.iter().any(|e| e.kind == DECISION_KIND && names(e)) {
            return bad(format!("{} has been decided already", short_id(&message.id)));
        }

        let question = self.question_behind(&message.item).await?;
        let waiting = question.as_ref().map(|(_, _, waiting, _)| waiting);
        let asks = message.item.is_answerable();
        // What becomes of the message, and the line in the decision task's
        // journal. The choice an older CLI sends as a plain list is read as
        // it always was.
        let (outcome, name, said) = match &decision {
            Decision::Answer { text, reason, picked } => {
                if !asks {
                    return bad(format!("nobody asked anything in {}; settle it or escalate it", short_id(&message.id)));
                }
                (Outcome::Answered { at: now }, "answer", escalation::answer_said(waiting, text, reason, picked)?)
            }
            Decision::Settle { reason, .. } => {
                if reason.trim().is_empty() {
                    return bad("settling needs its reason: what you did, or why nothing needs doing".into());
                }
                if message.item.waits_for_a_word() && self.stands_still(&message.item, waiting.is_some()).await {
                    return bad(format!(
                        "{} is waiting for a word: {}",
                        short_id(&message.id),
                        if asks { "answer it or escalate it" } else { "only the owner can give it, so escalate it with what you recommend" }
                    ));
                }
                (Outcome::Settled { at: now, reason: reason.trim().into() }, "settle", format!("settled {}: {reason}", message.item.key))
            }
            Decision::Escalate { reason, options, choice, tried, why, recommend, .. } => {
                let handover = Handover {
                    reason: reason.trim().into(),
                    tried: tried.clone(),
                    why: *why,
                    recommend: recommend.clone(),
                    choice: choice.clone().or_else(|| escalation::plain_options(options)),
                };
                if self.wiring.snapshot().config.notifications.is_some_and(|n| n.manager_first.is_some()) {
                    if let Some(missing) = handover.missing() {
                        return bad(missing);
                    }
                }
                if handover.reason.is_empty() {
                    return bad("an escalation needs its reason".into());
                }
                if let Some(choice) = &handover.choice {
                    // The owner approves with 1 and rejects with 2. Options
                    // beside that would be numbered the same and mean
                    // something else.
                    if message.item.waits_for_a_word() && !asks {
                        return bad(format!(
                            "{} is approved or not, so it takes no options of its own; say what you would do with --recommend",
                            short_id(&message.id)
                        ));
                    }
                    choice.validate().map_err(FactoryError::BadRequest)?;
                }
                (Outcome::Escalated { at: now, handover }, "escalate", format!("escalated: {reason}"))
            }
        };
        let reason = match &decision {
            Decision::Answer { reason, .. } | Decision::Settle { reason, .. } | Decision::Escalate { reason, .. } => reason.trim().to_string(),
        };

        let (message, stale) = {
            let _edit = self.state.outbox.edit.lock().await;
            let Some(mut row) = self.state.outbox.store.get(std::slice::from_ref(&message.id)).await?.pop() else {
                return bad(format!("the message {} is gone", short_id(&message.id)));
            };
            // The owner has it, or has answered it. And what its source
            // settled meanwhile is settled -- but when the manager says it
            // was its doing, that is how it was settled.
            let over = !row.awaits_manager();
            let gone = !row.is_open() || (asks && waiting.is_none());
            let stale = over || (gone && name != "settle");
            if !stale {
                row.end_turn(outcome.clone(), now);
                if let (Outcome::Escalated { handover, .. }, Some(waiting)) = (&outcome, waiting) {
                    // The question goes by its options too.
                    let choice = handover.choice.clone().or_else(|| waiting.choice.clone());
                    row.item.asked = Some(choice::Waiting { choice, ..waiting.clone() }.key());
                }
                if row.is_open() {
                    row.due_at = self.setup().and_then(|s| route::next_due(&row, &s.config, now));
                } else {
                    row.settled_by = Some("manager".into());
                    let at = row.settled_at.unwrap_or(now);
                    row.settle(State::Settled, "manager", at);
                }
                self.state.outbox.store.write(vec![row.clone()]).await?;
            }
            (row, stale)
        };
        let mut data = serde_json::json!({ "decision": name, "reason": reason, "items": [record(&message)] });
        if stale {
            data["stale"] = true.into();
        }
        self.entry(&decider.id, TaskEntry::new("agent", DECISION_KIND, said).with_data(data)).await;
        if stale {
            if let (true, Some(task), Some(run)) = (asks, &message.item.task_id, &message.item.run_id) {
                let said = format!("the orchestrator's decision (task {}) came too late; dropped", decider.id);
                self.entry(task, TaskEntry::new("daemon", escalation::DECISION_STALE_KIND, said).in_run(run)).await;
            }
            return Ok(Decided::Stale);
        }
        self.journal_decided(&message).await;
        self.wake_outbox();
        // Decided by the owner, for a manager that has not got to it: it need
        // not any more.
        self.close_moot(&decider.id).await;

        match (decision, question) {
            (Decision::Answer { text, reason, picked }, Some((task, run, waiting, _))) => {
                self.journal_answered(&task.id, &run.id, &decider.id, &escalation::answered(Some(&waiting), &text, &picked)?, &reason).await;
                Ok(Decided::Answer { task: task.id, text, picked, asked: waiting.key() })
            }
            (Decision::Answer { .. }, None) => Ok(Decided::Stale),
            (Decision::Settle { .. }, _) => Ok(Decided::Settled),
            (Decision::Escalate { .. }, question) => {
                if let (Some((task, run, _, _)), Some(Outcome::Escalated { handover, .. })) = (question, message.outcome()) {
                    self.journal_escalated(&task.id, &run.id, &decider.id, handover).await;
                }
                Ok(Decided::Escalated)
            }
        }
    }

    /// Whether `item` stands still waiting for a word, now and not when it
    /// was last looked at: a manager that closed the task says so at once.
    async fn stands_still(&self, item: &OwnerItem, asks: bool) -> bool {
        let closed = match &item.task_id {
            Some(id) => self.state.store.get(id).await.ok().flatten().is_none_or(|t| t.status.is_terminal()),
            None => false,
        };
        let blocked = match &item.run_id {
            Some(run) => self.require_run(run).await.is_ok_and(|r| r.status == RunStatus::Blocked),
            None => true,
        };
        !closed && if item.is_answerable() { asks } else { blocked }
    }

    /// A decision task's run is over. What it was given and said nothing
    /// about is the owner's.
    pub(crate) async fn decision_task_ended(&self, decider: &Task, now: DateTime<Utc>) {
        if let Err(e) = self.take_back(decider, now).await {
            tracing::warn!(task = %decider.id, "what a decision task left undecided stays with the manager for now: {e}");
        }
    }

    async fn take_back(&self, decider: &Task, now: DateTime<Utc>) -> Result<()> {
        if !is_a_decision(decider) {
            return Ok(());
        }
        let left = {
            let _edit = self.state.outbox.edit.lock().await;
            let mut left = self.handed_to(decider).await?;
            left.retain(|m| m.is_open() && m.awaits_manager());
            let setup = self.setup();
            for message in &mut left {
                message.end_turn(Outcome::Undecided { at: now, because: Undecided::Ended }, now);
                message.due_at = setup.as_ref().and_then(|s| route::next_due(message, &s.config, now));
            }
            self.state.outbox.store.write(left.clone()).await?;
            left
        };
        for message in &left {
            self.journal_decided(message).await;
        }
        // Failed, it would be one more thing that waits for the owner, about
        // what the owner has in front of them already.
        self.close_moot(&decider.id).await;
        if !left.is_empty() {
            self.wake_outbox();
        }
        Ok(())
    }

    // ========================================================= the owner's word

    /// The owner answers the message `id`: what the caller is to do for it.
    /// A run's question is `task.answer`'s. Anything else is made a task for
    /// the manager here, and the message is answered.
    pub(crate) async fn answer_owner_message(&self, id: &str, text: &str, picked: &[usize], via: &Asked, now: DateTime<Utc>) -> Result<Answering> {
        let bad = |why: String| Err(FactoryError::BadRequest(why));
        let edit = self.state.outbox.edit.lock().await;
        let mut message = self.open_message(id, now).await?;
        let item = &message.item;
        if message.state == State::Answered {
            return bad(format!("it has been answered already, by {}", message.settled_by.as_deref().unwrap_or("the owner")));
        }
        if let (true, Some(task), Some(_)) = (item.is_answerable(), &item.task_id, &item.run_id) {
            return Ok(Answering::Question { task: task.clone(), asked: item.asked.clone() });
        }
        if item.waits_for_a_word() {
            let run = item.run_id.as_deref().unwrap_or("<run>");
            return bad(format!("it waits for your approval and not for an answer: factory run approve {run} --reason \"<why>\", reject, or rework"));
        }
        let decided = decided_words(item, text, picked)?;
        if item.source == SOURCE_BUDGET {
            return bad(format!("only you can release a budget; the orchestrator cannot. In Factory: {}, or factory budget release", item.href));
        }
        let orchestrator = self.wiring.snapshot().config.daemon.orchestrator.filter(|o| o.enabled);
        let Some(orchestrator) = orchestrator else {
            return bad(format!("nobody asked a question here, and there is no orchestrator to carry out what you decide. Do it in Factory: {}", item.href));
        };
        if self.item_kept_from_manager(item) {
            return bad(format!("its scope is kept from the orchestrator, which would have to carry it out. Do it in Factory: {}", item.href));
        }
        if item.source == SOURCE_BRIDGE {
            return bad(format!("only you can start a bridge, in a terminal of this Mac; the orchestrator cannot. See {}", item.href));
        }
        let policy = self.policy_path(&orchestrator).map(|p| p.display().to_string());
        let task = self
            .create(NewTask {
                title: format!("Carry out: {}", escalation::truncate(&item.title, 80)),
                instructions: manager::carry_out(&message, &decided, policy.as_deref()),
                scope: self.wiring.snapshot().config.scope.map(|s| s.name),
                agent: Some(orchestrator.agent),
                worktree: Some(false),
                labels: BTreeMap::from([(CARRIES_OUT.to_string(), message.id.clone())]),
                ..Default::default()
            })
            .await?;
        let on = via.reason.as_deref().and_then(|r| r.strip_prefix("replied on "));
        let by = on.map_or_else(|| via.by.clone(), |channel| format!("{} on {channel}", via.by));
        message.state = State::Answered;
        message.settled_by = Some(by.clone());
        message.answered_at = Some(now);
        message.due_at = None;
        self.state.outbox.store.write(vec![message.clone()]).await?;
        let mut data = facts(&message);
        data["by"] = by.clone().into();
        data["task"] = task.id.clone().into();
        self.outbox_entry("owner_message_answered", format!("{} was answered by {by}", message.item.key), data).await;
        drop(edit);
        // What a bridge still has of it need not go any more.
        self.wake_outbox();
        // The manager need not decide any more what the owner has decided.
        if let Some(asked) = message.manager.and_then(|turn| turn.task_id) {
            self.close_moot(&asked).await;
        }
        Ok(Answering::CarryOut { task: task.id })
    }

    /// The open message whose id is `id` or begins with it.
    async fn open_message(&self, id: &str, now: DateTime<Utc>) -> Result<OwnerMessage> {
        let id = id.trim();
        let mut open = self.state.outbox.store.known(now).await?;
        open.retain(|m| m.is_open() && !id.is_empty() && m.id.starts_with(id));
        match open.len() {
            1 => Ok(open.remove(0)),
            0 => Err(FactoryError::TaskNotFound(format!("an open message {id:?}; `factory notifications list` shows them"))),
            n => Err(FactoryError::BadRequest(format!("{n} open messages begin with {id:?}; give more of the id"))),
        }
    }

    // =========================================================== standing rules

    /// Whether an answer in one of `scopes` makes no rule: the policy file is
    /// read by the manager's model, and a channel's provider is not to read
    /// of a sensitive scope either.
    fn makes_no_rule<'s>(&self, scopes: impl IntoIterator<Item = &'s str>) -> bool {
        let snapshot = self.wiring.snapshot();
        let sensitive = snapshot.config.notifications.as_ref().and_then(|n| n.sensitive.clone()).unwrap_or_default();
        let scopes: Vec<&str> = scopes.into_iter().collect();
        let tree = snapshot.scope_tree();
        self.kept_from_manager(scopes.iter().copied()) || scopes.iter().any(|s| lineage(&tree, s).iter().any(|name| sensitive.contains(name)))
    }

    /// The policy file, with its text.
    fn policy_file(&self) -> Result<(PathBuf, String)> {
        let orchestrator = self.wiring.snapshot().config.daemon.orchestrator.filter(|o| o.enabled);
        let path = orchestrator.as_ref().and_then(|o| self.policy_path(o)).ok_or_else(|| {
            FactoryError::BadRequest("there is no file to keep a standing rule in: daemon.orchestrator names no policy".into())
        })?;
        // Where a link leads: replacing the link itself would leave the file
        // behind it as it was.
        let path = std::fs::canonicalize(&path).map_err(|e| policy_error("open", &path, &e))?;
        let text = std::fs::read_to_string(&path).map_err(|e| policy_error("read", &path, &e))?;
        Ok((path, text))
    }

    /// `Request::Rules`.
    pub(crate) fn standing_rules(&self) -> Result<StandingRules> {
        let snapshot = self.wiring.snapshot();
        let orchestrator = snapshot.config.daemon.orchestrator.clone().filter(|o| o.enabled);
        if orchestrator.is_none_or(|o| o.policy.is_none()) {
            return Ok(StandingRules::default());
        }
        let (path, text) = self.policy_file()?;
        Ok(StandingRules {
            policy: Some(path.display().to_string()),
            kept_out: snapshot.config.scopes.iter().map(|s| s.name.clone()).filter(|s| self.makes_no_rule([s.as_str()])).collect(),
            rules: rules::read(&text).map_err(|e| broken_policy(&path, e))?,
        })
    }

    /// The rule "always `answer`" to `asked`, or why there can be none. Asked
    /// before the answer itself is given, so that a refusal is one of both.
    fn draft_rule(&self, scopes: &[&str], asked: &str, answer: &str, now: DateTime<Utc>) -> Result<StandingRule> {
        if self.makes_no_rule(scopes.iter().copied()) {
            return Err(FactoryError::BadRequest(
                "no standing rule can be made here: its scope is kept from the orchestrator, or sensitive, and the rules are read by the \
                 orchestrator's model. Answer without \"always\""
                    .into(),
            ));
        }
        let (path, text) = self.policy_file()?;
        rules::read(&text).map_err(|e| broken_policy(&path, e))?;
        let zone = self.wiring.snapshot().config.notifications.as_ref().and_then(|n| factory_kernel::schedule_grid::timezone(n.timezone()).ok());
        let date = zone.map_or_else(|| now.date_naive(), |tz| now.with_timezone(&tz).date_naive());
        Ok(StandingRule::new(date, scopes.first().copied(), asked, answer))
    }

    /// The rule an answer to the message `id` would make.
    pub(crate) async fn rule_of_message(&self, id: &str, text: &str, picked: &[usize], now: DateTime<Utc>) -> Result<StandingRule> {
        let message = self.open_message(id, now).await?;
        let item = &message.item;
        let scopes: Vec<&str> = item.scope.iter().chain(&item.also_of).map(String::as_str).collect();
        self.draft_rule(&scopes, &format!("{}: {}", item.title, item.text), &decided_words(item, text, picked)?, now)
    }

    /// The rule an answer to the question of the task `id` would make.
    pub(crate) async fn rule_of_task(&self, id: &str, text: &str, picked: &[usize], now: DateTime<Utc>) -> Result<StandingRule> {
        let task = self.require(id).await?;
        let run = self.state.store.runs(id, 1).await?.into_iter().next();
        let waiting = match &run {
            Some(run) => self.waiting_question(&run.id).await?,
            None => None,
        };
        let waiting = waiting.ok_or_else(|| FactoryError::BadRequest("that question has been answered already".into()))?;
        let answer = escalation::answered(Some(&waiting), text, picked)?;
        self.draft_rule(&[task.scope.as_str()], &format!("{}: {}", task.title, waiting.question), &answer, now)
    }

    /// Write `rule` down.
    pub(crate) async fn write_rule(&self, rule: &StandingRule, by: &str) -> Result<()> {
        {
            let _one = self.state.outbox.policy.lock().unwrap_or_else(|e| e.into_inner());
            let (path, text) = self.policy_file()?;
            let text = rules::add(&text, rule).map_err(|e| broken_policy(&path, e))?;
            crate::configuration::atomic_write(&path, &text)?;
        }
        let data = serde_json::json!({ "rule": rule.id, "scope": rule.scope, "by": by });
        self.outbox_entry("standing_rule_added", format!("the standing rule {} was made by {by}", rule.id), data).await;
        Ok(())
    }

    /// `Request::RuleWithdraw`.
    pub(crate) async fn withdraw_rule(&self, id: &str, by: &str) -> Result<StandingRules> {
        let rule = {
            let _one = self.state.outbox.policy.lock().unwrap_or_else(|e| e.into_inner());
            let (path, text) = self.policy_file()?;
            let (text, rule) = rules::withdraw(&text, id).map_err(FactoryError::BadRequest)?;
            crate::configuration::atomic_write(&path, &text)?;
            rule
        };
        let data = serde_json::json!({ "rule": rule.id, "scope": rule.scope, "by": by });
        self.outbox_entry("standing_rule_withdrawn", format!("the standing rule {} was withdrawn by {by}", rule.id), data).await;
        self.standing_rules()
    }
}

fn policy_error(what: &str, path: &std::path::Path, e: &std::io::Error) -> FactoryError {
    FactoryError::BadRequest(format!("could not {what} the orchestrator's policy {}: {e}", path.display()))
}

fn broken_policy(path: &std::path::Path, why: String) -> FactoryError {
    FactoryError::BadRequest(format!("{}: {why}", path.display()))
}

fn hand_over(message: &mut OwnerMessage, task_id: &str, now: DateTime<Utc>) {
    if let Some(turn) = &mut message.manager {
        turn.task_id = Some(task_id.to_string());
        turn.asked_at = Some(now);
    }
}

fn is_a_decision(task: &Task) -> bool {
    DECISION_LABELS.iter().any(|label| task.labels.contains_key(*label))
}

fn labelled(task: &Task) -> Vec<String> {
    task.labels.get(DECIDES_ITEMS).map(|ids| ids.split(',').map(str::to_string).collect()).unwrap_or_default()
}

/// The message of `handed` a decision is about.
fn one_of<'m>(handed: &'m [OwnerMessage], named: Option<&str>) -> Result<&'m OwnerMessage> {
    let held = || handed.iter().map(|m| format!("{} ({})", short_id(&m.id), m.item.kind)).collect::<Vec<_>>().join(", ");
    let named = named.map(str::trim).filter(|id| !id.is_empty());
    let found: Vec<&OwnerMessage> = handed.iter().filter(|m| named.is_none_or(|id| m.id.starts_with(id))).collect();
    match (found.as_slice(), named) {
        ([one], _) => Ok(one),
        (_, None) => Err(FactoryError::BadRequest(format!("this decision task holds several things; say which one you mean: {}", held()))),
        ([], Some(id)) => Err(FactoryError::BadRequest(format!("{id:?} is not in this decision task, which holds {}", held()))),
        (_, Some(id)) => Err(FactoryError::BadRequest(format!("{id:?} could be several of {}; give more of the id", held()))),
    }
}

/// What the daily report and the metrics read of a decision: what it was
/// about, and none of its words. `also_of` only where there is another scope
/// with words in it: the reason may repeat them.
fn record(message: &OwnerMessage) -> serde_json::Value {
    let item = &message.item;
    let mut record = serde_json::json!({ "id": message.id, "key": item.key, "kind": item.kind, "scope": item.scope, "task_id": item.task_id });
    if !item.also_of.is_empty() {
        record["also_of"] = serde_json::json!(item.also_of);
    }
    record
}

/// What the owner decided, in words: the options picked from what `item`
/// offers, and what was said beside them.
fn decided_words(item: &OwnerItem, text: &str, picked: &[usize]) -> Result<String> {
    let bad = |why: String| FactoryError::BadRequest(why);
    if !picked.is_empty() {
        let choice = item.choice.as_ref().ok_or_else(|| bad("it offers nothing to pick from; answer it in words".into()))?;
        let picked = choice.check(picked).map_err(bad)?;
        return Ok(choice::answer_text(choice, &picked, Some(text)));
    }
    if text.trim().is_empty() {
        return match item.choice.as_ref().filter(|c| c.check(&[]).is_ok()) {
            Some(choice) => Ok(choice::answer_text(choice, &[], None)),
            None => Err(bad("an answer needs some text, or an option picked".into())),
        };
    }
    Ok(text.trim().to_string())
}

/// What an `orchestrator_escalated` entry gave the owner along.
pub(crate) fn handover_of(entry: &TaskEntry) -> Handover {
    let data = entry.data.as_ref();
    let text = |key: &str| data.and_then(|d| d.get(key)?.as_str()).map(str::to_string);
    Handover {
        reason: text("reason").unwrap_or_default(),
        tried: text("tried"),
        why: text("why").and_then(|w| w.parse().ok()),
        recommend: text("recommend"),
        choice: Choice::of(data),
    }
}
