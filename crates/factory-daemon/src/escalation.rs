//! When a run's agent needs a decision. With `daemon.orchestrator` set, the
//! question goes first to that agent, which answers it on the owner's
//! behalf within the run's mandate or escalates it -- see `on_blocked`.
//! With `notifications.manager_first` (`#463`) it gets its turn from the
//! outbox instead, like everything else the owner would hear of
//! (`outbox_manager.rs`), and what follows here is what it is told and what
//! becomes of its answer. Without one, or once it escalates, the question is the owner's
//! (`daemon.escalation`). Its question is in the Inbox either way. With a channel configured it is also sent
//! there, and a reply to that message -- or a press of one of its buttons --
//! answers it, through the same `task.answer` the Inbox and the CLI use: typed
//! into the session while it is open, resumed into a new attempt once it is
//! gone.
//!
//! With a `notifications:` block (`#463`) the owner is asked by the outbox
//! instead (`outbox.rs`), which asks here whose turn a question is
//! (`asking`) and writes down where it went (`question_went_out`). Only a
//! question out of a conversation still goes back into it from here.
//!
//! What was sent is kept in the journal rather than a table of its own: an
//! `escalation_sent` entry on the run names the channel, the question, its
//! options and the message ids a reply can name. Whether the question is
//! still waiting is the journal's to say as well (`choice::waiting`), so an
//! answer from anywhere -- the Inbox, the CLI, a second reply -- settles it
//! for every other way of answering.
//!
//! A question may offer answers to pick from (`#463`): the agent's own, or
//! the orchestrator's when it escalates with some. One to pick is a button
//! each. Several are ticked: every press draws the buttons again with the
//! tick it made, and Send answers with them (`Tick`).

use crate::access::Caller;
use crate::l4_service::L4Service;
use crate::outbox_manager::{handover_of, DECIDES_ITEMS};
use chrono::{DateTime, Duration, Utc};
use factory_agents::dispatch::Channels;
use factory_core::choice::{self, Choice, Reply, Waiting};
use factory_core::config::OrchestratorConfig;
use factory_core::error::{FactoryError, Result};
use factory_core::protocol::Decision;
use factory_core::run::{BlockSource, Run, RunStatus};
use factory_core::task::{NewTask, Task, TaskEntry};
use factory_process::owner_messages::config::Language;
use factory_process::owner_messages::{manager, render, Handover, Outcome, OwnerItem, Undecided};
use std::collections::BTreeMap;
use factory_environment::channels::{self as ch, Button};

/// The journal kind of a question sent to the owner's channel.
pub(crate) const ESCALATION_SENT_KIND: &str = "escalation_sent";

/// What `notice` and the buttons under it are written in.
const NOTICE_LANGUAGE: Language = Language::En;

/// How far back a reply or a button press may reach for its question.
const ANSWER_WINDOW_DAYS: i64 = 14;

/// How much of a run's journal is read for its question.
pub(crate) const QUESTION_ENTRIES: u32 = 50;

/// The labels that make a task a decision task: the task and the run whose
/// question it decides. Set by the daemon when it makes one.
pub(crate) const DECIDES_TASK: &str = "decides.task";
pub(crate) const DECIDES_RUN: &str = "decides.run";

/// On the blocked task: the orchestrator was asked, it answered, it
/// escalated, it gave no decision, or its decision came too late.
pub(crate) const ORCHESTRATOR_ASKED_KIND: &str = "orchestrator_asked";
pub(crate) const ORCHESTRATOR_DECIDED_KIND: &str = choice::DECIDED_KIND;
pub(crate) const ORCHESTRATOR_ESCALATED_KIND: &str = choice::ESCALATED_KIND;
pub(crate) const ORCHESTRATOR_SILENT_KIND: &str = "orchestrator_silent";
pub(crate) const DECISION_STALE_KIND: &str = "decision_stale";
/// On the decision task: what it decided, once per thing it was given. A
/// second is refused. Its data is the record of it: `decision` (`answer`,
/// `settle` or `escalate`), `reason`, and `items`, each with its `key`,
/// `kind`, `scope`, `task_id` and -- where it is an owner message (`#463`) --
/// `id`. `stale: true` when it came too late and was dropped.
pub(crate) const DECISION_KIND: &str = "decision";

/// How much of a blocked run the orchestrator is shown.
const SHOWN_ENTRIES: usize = 40;
const SHOWN_SCREEN_LINES: u32 = 150;
const SHOWN_INSTRUCTION_CHARS: usize = 6000;
const SHOWN_ENTRY_CHARS: usize = 400;

/// What the orchestrator decided, for its caller to carry out: an answer
/// goes through `task.answer`, which the router starts -- `picked` from what
/// the question named `asked` offers, or `text`.
pub(crate) enum Decided {
    Answer { task: String, text: String, picked: Vec<usize>, asked: String },
    Escalated,
    /// It dealt with the thing (`#463`), and the owner hears nothing of it.
    Settled,
    /// The question was answered some other way first, or the owner has it
    /// already.
    Stale,
}

/// A question's buttons carry `ans:<run id>:<option>` -- under Telegram's
/// 64-byte limit for a uuid.
pub(crate) const ANSWER_BUTTON: &str = "ans";

/// A question that went out to the owner and is still waiting.
pub(crate) struct Sent {
    pub task: String,
    pub run: String,
    pub waiting: Waiting,
    /// What the message that carried it is written in.
    pub language: Language,
}

impl Sent {
    /// What a typed reply answers it with: words, or the options its numbers
    /// pick. Numbers that pick nothing for certain are refused with why, and
    /// the question stays open.
    pub(crate) fn read(&self, text: &str) -> Result<(String, Vec<usize>)> {
        match self.waiting.choice.as_ref().map(|choice| choice::parse_reply(text, choice)) {
            Some(Reply::Picked(picked)) => Ok((String::new(), picked)),
            Some(Reply::Unclear(why)) => Err(FactoryError::BadRequest(format!("{why} -- nothing was answered, the question is still open"))),
            Some(Reply::Text(_)) | None => Ok((text.to_string(), Vec::new())),
        }
    }
}

/// Whose turn a blocked run is (`asking`).
pub(crate) enum Asking {
    /// Nobody asked anything: it is held, or shows a prompt nobody has read.
    Nothing,
    /// Not the owner's now: the orchestrator is deciding, it was answered,
    /// it went into the conversation it came from, or a benchmark is judging
    /// it.
    Held,
    Owner(Question),
}

/// A question that is the owner's to answer.
pub(crate) struct Question {
    /// Its short name, `Waiting::key`.
    pub asked: String,
    /// What names it for as long as it waits, whoever adds options to it
    /// (`choice::question_key`).
    pub key: String,
    /// In the agent's own words.
    pub text: String,
    /// Why it is the owner's, when the orchestrator had it first.
    pub why: Option<String>,
}

/// What an orchestrator has had to do with a question by now (`handing`).
pub(crate) enum Handing {
    Nothing,
    /// It was asked, and its decision task is open.
    Asked { task_id: String, at: DateTime<Utc> },
    /// It had its turn, and the question is the owner's: with what it gave
    /// the owner along, or nothing when its answer never arrived.
    Over(Option<Outcome>),
}

/// How long a new question may be on its way -- to the orchestrator, or into
/// its own conversation -- before the outbox takes it up all the same.
const ON_ITS_WAY_SECONDS: i64 = 60;

/// A press under a question that takes several answers (`#463`), as its
/// button carries it: `tick:<run id>:<option or "send">:<ticks>`, 48 bytes
/// for a uuid and twelve options.
///
/// `ticks`, a hex mask, is what was ticked when the button was drawn. The
/// gateway remembers the ticks of a message itself, because a second quick
/// press comes from a keyboard drawn before the first one's tick. After a
/// daemon restart it remembers nothing, and then the button's own ticks
/// count: what the person last saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Tick {
    /// The run that asked, or the owner message no run asked about.
    pub run: String,
    /// The option pressed, or `None` for Send.
    pub option: Option<usize>,
    pub ticked: Vec<usize>,
}

pub(crate) const TICK_BUTTON: &str = "tick";

impl Tick {
    fn data(about: &str, option: Option<usize>, ticked: &[usize]) -> String {
        let mask = ticked.iter().fold(0u32, |mask, i| mask | 1 << i);
        let option = option.map_or("send".to_string(), |i| i.to_string());
        format!("{TICK_BUTTON}:{about}:{option}:{mask:x}")
    }

    /// Read what follows `tick:`.
    pub(crate) fn read(data: &str) -> Option<Self> {
        let mut parts = data.split(':');
        let (run, option, mask) = (parts.next()?, parts.next()?, u32::from_str_radix(parts.next()?, 16).ok()?);
        let option = match option {
            "send" => None,
            n => Some(n.parse().ok()?),
        };
        let ticked = (0..choice::MAX_OPTIONS_MULTI).filter(|i| mask & 1 << i != 0).collect();
        (!run.is_empty() && parts.next().is_none()).then(|| Self { run: run.to_string(), option, ticked })
    }
}

impl L4Service<'_> {
    /// The agent of `run_id` reported `blocked`. Its question goes to the
    /// orchestrator when one is set and may take it -- `Some` is the
    /// decision task the caller starts -- and otherwise to the owner.
    /// Called for every `blocked` report: the same question again starts
    /// and sends nothing new. Nothing here fails the report; the question
    /// is in the Inbox whatever happens.
    pub(crate) async fn on_blocked(&self, run_id: &str) -> Option<String> {
        match self.try_on_blocked(run_id).await {
            Ok(decision) => decision,
            Err(e) => {
                tracing::warn!(run = run_id, "could not pass a blocked run's question on: {e}");
                None
            }
        }
    }

    async fn try_on_blocked(&self, run_id: &str) -> Result<Option<String>> {
        let run = self.require_run(run_id).await?;
        // A hook's block is often a permission prompt nobody read, and a
        // verification hold is an approval or a gate: never the
        // orchestrator's, and nothing to send on.
        if run.status != RunStatus::Blocked || run.blocked_source != Some(BlockSource::Agent) {
            return Ok(None);
        }
        let task = self.require(&run.task_id).await?;
        // A bench attempt's question is never answered: the bench judges the
        // attempt on its blocked report and ends it (#381). Asking anyone --
        // the orchestrator, whose answer would reach the session being
        // judged, or the owner -- would only be noise.
        if task.bench_origin.is_some() {
            return Ok(None);
        }
        let entries = self.state.store.run_entries(&run.id, QUESTION_ENTRIES).await?;
        let Some(waiting) = choice::waiting(&entries) else {
            return Ok(None);
        };
        if entries.iter().rev().find(|e| e.kind == ORCHESTRATOR_ASKED_KIND).is_some_and(|e| waiting.is_about(e)) {
            return Ok(None);
        }
        match self.orchestrator_for(&task).await? {
            // The outbox gives it its turn, with a limit on it, and looks now.
            Ok(_) if self.manager_goes_first() => {
                self.wake_outbox();
                Ok(None)
            }
            Ok(orchestrator) => Ok(Some(self.ask_orchestrator(&task, &run, &waiting, &orchestrator, &entries, None).await?)),
            Err(why) => {
                self.escalate_to_owner(&run, &waiting.question, why.as_deref(), waiting.choice.as_ref()).await?;
                Ok(None)
            }
        }
    }

    /// The orchestrator that may decide `task`'s question, or why the owner
    /// is asked instead -- `None` when there is nothing worth saying.
    pub(crate) async fn orchestrator_for(&self, task: &Task) -> Result<std::result::Result<OrchestratorConfig, Option<String>>> {
        let snapshot = self.wiring.snapshot();
        let Some(orchestrator) = snapshot.config.daemon.orchestrator.clone().filter(|o| o.enabled) else {
            return Ok(Err(None));
        };
        // The orchestrator's own question, the owner's own conversation,
        // and a scope the owner keeps for themselves are the owner's.
        if task.labels.contains_key(DECIDES_RUN)
            || task.labels.contains_key(DECIDES_ITEMS)
            || task.labels.contains_key(ch::LABEL_CHANNEL)
            || orchestrator.exclude.contains(&task.scope)
            || snapshot.kept_from_orchestrator().contains(&snapshot.canonical_scope_name(&task.scope))
        {
            return Ok(Err(None));
        }
        // With `manager_first:` (`#463`) a scope is kept from it with those
        // nested below. And what the orchestrator's own agent asks, whatever
        // it is working on, is asked of the owner: to have it decide its own
        // question is how one came to be asked three times.
        if self.manager_goes_first() && (self.kept_from_manager([task.scope.as_str()]) || task.agent == orchestrator.agent) {
            return Ok(Err(None));
        }
        let asked = self
            .state
            .store
            .entries(&task.id, 1000)
            .await?
            .iter()
            .filter(|e| e.kind == ORCHESTRATOR_ASKED_KIND)
            .count() as u32;
        if asked >= orchestrator.max_decisions_per_task {
            return Ok(Err(Some(format!(
                "The orchestrator has decided {asked} questions of this task already; this one is yours."
            ))));
        }
        Ok(Ok(orchestrator))
    }

    /// Make the decision task for `run`'s question, in the instance root's
    /// scope, for the orchestrator. The caller starts it. `handed` is the
    /// owner message the question is (`#463`), with the id the task gets.
    pub(crate) async fn ask_orchestrator(
        &self,
        task: &Task,
        run: &Run,
        waiting: &Waiting,
        orchestrator: &OrchestratorConfig,
        entries: &[TaskEntry],
        handed: Option<(&str, &str)>,
    ) -> Result<String> {
        let snapshot = self.wiring.snapshot();
        let root = snapshot
            .config
            .scope
            .as_ref()
            .ok_or_else(|| FactoryError::BadRequest("daemon.orchestrator needs the instance root's own scope:".into()))?;
        let screen = match &run.session {
            Some(session) => match self.wiring.registry().runtime(&session.runtime) {
                Ok(runtime) => runtime.read(session, SHOWN_SCREEN_LINES).await.ok(),
                Err(_) => None,
            },
            None => None,
        };
        let workdir = match &run.worktree_path {
            Some(path) => path.clone(),
            None => snapshot.scope_path(&task.scope)?.display().to_string(),
        };
        let policy = orchestrator.policy.as_ref().map(|p| snapshot.root.join(p).display().to_string());
        let shown = Shown {
            task,
            run,
            waiting,
            entries,
            screen: screen.as_deref(),
            workdir: &workdir,
            policy: policy.as_deref(),
            reasons: handed.is_some(),
        };
        let mut labels = BTreeMap::new();
        labels.insert(DECIDES_TASK.to_string(), task.id.clone());
        labels.insert(DECIDES_RUN.to_string(), run.id.clone());
        if let Some((message, _)) = handed {
            labels.insert(DECIDES_ITEMS.to_string(), message.to_string());
        }
        let new = NewTask {
            title: format!("Decide: {}", truncate(&task.title, 80)),
            instructions: decision_prompt(&shown),
            scope: Some(root.name.clone()),
            agent: Some(orchestrator.agent.clone()),
            worktree: Some(false),
            labels,
            ..Default::default()
        };
        let decision = match handed {
            Some((_, id)) => self.create_named(new, id.to_string()).await?,
            None => self.create(new).await?,
        };
        self.entry(
            &task.id,
            TaskEntry::new("daemon", ORCHESTRATOR_ASKED_KIND, format!("the orchestrator was asked to decide (task {})", decision.id))
                .in_run(&run.id)
                .with_data(serde_json::json!({
                    "question": waiting.question,
                    "choice": waiting.choice,
                    "decision_task": decision.id,
                    "agent": orchestrator.agent,
                })),
        )
        .await;
        Ok(decision.id)
    }

    /// `decision.resolve`: the orchestrator's decision on the question its
    /// decision task `id` was made for. Once per decision task. A decision
    /// on a question answered some other way meanwhile is journaled and
    /// dropped.
    pub(crate) async fn resolve_decision(&self, id: &str, decision: Decision) -> Result<Decided> {
        let decider = self.require(id).await?;
        let handed = self.handed_to(&decider).await?;
        if !handed.is_empty() {
            return self.decide_item(&decider, handed, decision, Utc::now()).await;
        }
        let (Some(task_id), Some(run_id)) = (decider.labels.get(DECIDES_TASK), decider.labels.get(DECIDES_RUN)) else {
            return Err(FactoryError::BadRequest(format!("task {id} is not deciding anyone's question")));
        };
        let (task_id, run_id) = (task_id.clone(), run_id.clone());
        if self.state.store.entries(id, 200).await?.iter().any(|e| e.kind == DECISION_KIND) {
            return Err(FactoryError::BadRequest(format!("task {id} has decided already")));
        }
        // Checked before anything is recorded: a malformed decision must not
        // use up the one a decision task gets.
        let waiting = self.question_decided(&task_id, &run_id, id).await;
        let bad = |why: &str| Err(FactoryError::BadRequest(why.into()));
        let (kind, said, reason) = match &decision {
            Decision::Answer { text, reason, picked } => ("answer", answer_said(waiting.as_ref(), text, reason, picked)?, reason),
            Decision::Escalate { reason, choice, .. } => {
                if reason.trim().is_empty() {
                    return bad("an escalation needs its reason");
                }
                if let Some(choice) = choice {
                    choice.validate().map_err(FactoryError::BadRequest)?;
                }
                ("escalate", format!("escalated: {reason}"), reason)
            }
            Decision::Settle { .. } => return bad("a question is answered or escalated, not settled: its agent waits for a word"),
        };
        let about = self.require(&task_id).await.ok();
        let item = serde_json::json!({
            "key": waiting.as_ref().map_or_else(|| format!("blocked:{run_id}"), |w| format!("blocked:{run_id}:{}", w.key())),
            "kind": "blocked",
            "scope": about.map(|t| t.scope),
            "task_id": task_id,
        });
        let mut data = serde_json::json!({ "decision": kind, "reason": reason, "items": [item] });
        if waiting.is_none() {
            data["stale"] = true.into();
        }
        self.entry(id, TaskEntry::new("agent", DECISION_KIND, said).with_data(data)).await;

        let Some(waiting) = waiting else {
            self.entry(
                &task_id,
                TaskEntry::new("daemon", DECISION_STALE_KIND, format!("the orchestrator's decision (task {id}) came after the question was answered; dropped"))
                    .in_run(&run_id),
            )
            .await;
            return Ok(Decided::Stale);
        };
        match decision {
            Decision::Answer { text, reason, picked } => {
                let answer = answered(Some(&waiting), &text, &picked)?;
                self.journal_answered(&task_id, &run_id, id, &answer, &reason).await;
                Ok(Decided::Answer { task: task_id, text, picked, asked: waiting.key() })
            }
            Decision::Settle { .. } => bad("a question is not settled"),
            Decision::Escalate { reason, options, choice, tried, why, recommend, .. } => {
                let choice = choice.or_else(|| plain_options(&options));
                let handover = Handover { reason: reason.clone(), tried, why, recommend, choice: choice.clone() };
                self.journal_escalated(&task_id, &run_id, id, &handover).await;
                let run = self.require_run(&run_id).await?;
                // Without options of its own, the owner gets the agent's.
                let offered = choice.or(waiting.choice);
                self.escalate_to_owner(&run, &waiting.question, Some(&format!("The orchestrator escalated it: {reason}")), offered.as_ref())
                    .await?;
                Ok(Decided::Escalated)
            }
        }
    }

    /// The question `item` is, while it still waits: its task, its run, and
    /// the run's journal.
    pub(crate) async fn question_behind(&self, item: &OwnerItem) -> Result<Option<(Task, Run, Waiting, Vec<TaskEntry>)>> {
        let (true, Some(task), Some(run)) = (item.is_answerable(), &item.task_id, &item.run_id) else { return Ok(None) };
        let Ok(waiting) = self.still_asking(task, run).await else { return Ok(None) };
        let entries = self.state.store.run_entries(run, QUESTION_ENTRIES).await?;
        // The key names the question, so another one since is another item.
        let same = choice::question_key(&entries).is_some_and(|key| item.key.ends_with(&format!(":{key}")));
        Ok(if same { Some((self.require(task).await?, self.require_run(run).await?, waiting, entries)) } else { None })
    }

    /// Whether an orchestrator has had `item`'s question before.
    pub(crate) async fn handing(&self, item: &OwnerItem) -> Result<Handing> {
        let Some((_, _, waiting, entries)) = self.question_behind(item).await? else { return Ok(Handing::Nothing) };
        let kinds = [ORCHESTRATOR_ASKED_KIND, ORCHESTRATOR_DECIDED_KIND, ORCHESTRATOR_ESCALATED_KIND, ORCHESTRATOR_SILENT_KIND];
        let Some(last) = entries.iter().rev().find(|e| e.at >= waiting.since && kinds.contains(&e.kind.as_str())) else {
            return Ok(passed_on_before(&entries, waiting.since).map_or(Handing::Nothing, |outcome| Handing::Over(Some(outcome))));
        };
        let silent = || Handing::Over(Some(Outcome::Undecided { at: last.at, because: Undecided::Ended }));
        Ok(match last.kind.as_str() {
            ORCHESTRATOR_ESCALATED_KIND => Handing::Over(Some(Outcome::Escalated { at: last.at, handover: handover_of(last) })),
            ORCHESTRATOR_SILENT_KIND => silent(),
            ORCHESTRATOR_DECIDED_KIND => Handing::Over(None),
            _ => match last.data.as_ref().and_then(|d| d.get("decision_task")?.as_str()) {
                Some(id) if self.state.store.get(id).await?.is_some_and(|t| !t.is_settled()) => {
                    Handing::Asked { task_id: id.to_string(), at: last.at }
                }
                _ => silent(),
            },
        })
    }

    /// On the blocked task: the orchestrator answered its question.
    pub(crate) async fn journal_answered(&self, task: &str, run: &str, decider: &str, answer: &str, reason: &str) {
        // The text is recorded: unlike a person's answer, it is a decision
        // made on the owner's behalf, and the owner reads what was decided
        // and why.
        let entry = TaskEntry::new("agent", ORCHESTRATOR_DECIDED_KIND, format!("the orchestrator answered: {answer}"))
            .in_run(run)
            .with_data(serde_json::json!({ "decision_task": decider, "answer": answer, "reason": reason }));
        self.entry(task, entry).await;
    }

    /// On the blocked task: the orchestrator left its question to the owner.
    /// What it offers is what a pick's numbers mean from here on
    /// (`choice::waiting`).
    pub(crate) async fn journal_escalated(&self, task: &str, run: &str, decider: &str, handover: &Handover) {
        let options = handover.choice.as_ref().map(|c| c.options.clone()).unwrap_or_default();
        let mut data = serde_json::json!({
            "decision_task": decider,
            "reason": handover.reason,
            "options": options,
            "choice": handover.choice,
        });
        if let Some(tried) = &handover.tried {
            data["tried"] = tried.clone().into();
        }
        if let Some(why) = handover.why {
            data["why"] = why.as_str().into();
        }
        if let Some(recommend) = &handover.recommend {
            data["recommend"] = recommend.clone().into();
        }
        let said = format!("the orchestrator escalated to the owner: {}", handover.reason);
        self.entry(task, TaskEntry::new("agent", ORCHESTRATOR_ESCALATED_KIND, said).in_run(run).with_data(data)).await;
    }

    /// The question decision task `decider` was made for, while it is still
    /// waiting: `None` once it was answered, or once the agent has asked
    /// another one -- a decision, and the numbers it picks by, are about the
    /// question it was shown.
    async fn question_decided(&self, task_id: &str, run_id: &str, decider: &str) -> Option<Waiting> {
        let waiting = self.still_asking(task_id, run_id).await.ok()?;
        let entries = self.state.store.run_entries(run_id, QUESTION_ENTRIES).await.ok()?;
        let asked = entries.iter().find(|e| {
            e.kind == ORCHESTRATOR_ASKED_KIND && e.data.as_ref().and_then(|d| d.get("decision_task")?.as_str()) == Some(decider)
        });
        asked.is_none_or(|e| waiting.is_about(e)).then_some(waiting)
    }

    /// Called for every run that ends: a decision task that ended without a
    /// decision -- failed, timed out, cancelled, or done without deciding --
    /// leaves its question with the owner.
    pub(crate) async fn settle_decision(&self, run: &Run) {
        let Ok(Some(decider)) = self.state.store.get(&run.task_id).await else { return };
        self.decision_task_ended(&decider, Utc::now()).await;
        let (Some(task_id), Some(run_id)) = (decider.labels.get(DECIDES_TASK), decider.labels.get(DECIDES_RUN)) else {
            return;
        };
        let decided = match self.state.store.entries(&decider.id, 200).await {
            Ok(entries) => entries.iter().any(|e| e.kind == DECISION_KIND),
            Err(_) => return,
        };
        if decided {
            return;
        }
        let Some(waiting) = self.question_decided(task_id, run_id, &decider.id).await else { return };
        let why = run.error.clone().unwrap_or_else(|| format!("its run ended {} without a decision", run.status.as_str()));
        self.entry(
            task_id,
            TaskEntry::new("daemon", ORCHESTRATOR_SILENT_KIND, format!("the orchestrator gave no decision: {why}"))
                .in_run(run_id)
                .with_data(serde_json::json!({ "decision_task": decider.id })),
        )
        .await;
        let Ok(blocked) = self.require_run(run_id).await else { return };
        let why = format!("The orchestrator gave no decision: {why}");
        if let Err(e) = self.escalate_to_owner(&blocked, &waiting.question, Some(&why), waiting.choice.as_ref()).await {
            tracing::warn!(run = run_id.as_str(), "could not send a question on to the owner: {e}");
        }
    }

    /// Send `question` to the owner's channel, with `why` a person is being
    /// asked and what it offers to pick from as buttons. Nothing to do
    /// without a channel; the Inbox already has it. Sent once per question
    /// per run -- the same words with other options are another question.
    ///
    /// With `notifications:` the outbox asks the owner (`#463`). What is left
    /// here is a question out of a conversation: it goes back into that
    /// thread, and the outbox leaves it alone (`asking`).
    pub(crate) async fn escalate_to_owner(&self, run: &Run, question: &str, why: Option<&str>, choice: Option<&Choice>) -> Result<()> {
        let task = self.require(&run.task_id).await?;
        let config = self.wiring.snapshot().config;
        let channel = match &config.notifications {
            Some(_) => conversation(&task, &config.channels).map(str::to_string),
            None => config.daemon.escalation.channel.clone(),
        };
        let Some(channel) = channel else {
            return Ok(());
        };
        let entries = self.state.store.run_entries(&run.id, QUESTION_ENTRIES).await?;
        let sent_before = entries.iter().rev().find(|e| e.kind == ESCALATION_SENT_KIND).is_some_and(|e| {
            let data = e.data.as_ref();
            data.and_then(|d| d.get("question")?.as_str()) == Some(question) && Choice::of(data).as_ref() == choice
        });
        if sent_before {
            return Ok(());
        }
        // A task that came in on this channel is a conversation already:
        // its question goes into that thread.
        let reply_to = match task.labels.get(ch::LABEL_CHANNEL) {
            Some(came_in) if *came_in == channel => task.labels.get(ch::LABEL_MESSAGE).and_then(|m| m.parse().ok()),
            _ => None,
        };
        let text = notice(&task.title, &task.scope, &task.id, run.attempt, question, why, choice);
        let buttons = choice.map(|c| buttons(&run.id, c, &[], NOTICE_LANGUAGE)).unwrap_or_default();
        let notified = self.notify(&Caller::Owner, &channel, text, Vec::new(), reply_to, buttons).await?;
        self.entry(
            &task.id,
            TaskEntry::new("daemon", ESCALATION_SENT_KIND, format!("the question went to the owner on {channel}"))
                .in_run(&run.id)
                .with_data(serde_json::json!({
                    "channel": channel,
                    "question": question,
                    "options": choice.map(|c| c.options.as_slice()).unwrap_or_default(),
                    "choice": choice,
                    "message_ids": notified.message_ids,
                })),
        )
        .await;
        Ok(())
    }

    /// The question a reply to `message` on `channel` answers, or a press of
    /// one of `run`'s buttons -- by the message it was sent as, and a press
    /// also by the newest one sent for its run. `TaskNotFound` when there is
    /// none: the gateway then takes a reply as any other message. Refused
    /// when that question is not the one waiting any more: what was typed or
    /// pressed under it says nothing about another.
    pub(crate) async fn escalated_question(&self, channel: &str, message: Option<i64>, run: Option<&str>) -> Result<Sent> {
        let since = Utc::now() - Duration::days(ANSWER_WINDOW_DAYS);
        let mut sent = self.state.store.entries_of_kinds(&[ESCALATION_SENT_KIND], since).await?;
        sent.retain(|(_, entry)| entry.data.as_ref().and_then(|d| d.get("channel")?.as_str()) == Some(channel));
        let as_message = |entry: &TaskEntry| {
            let ids = entry.data.as_ref().and_then(|d| d.get("message_ids")?.as_array());
            message.is_some() && ids.is_some_and(|ids| ids.iter().any(|id| id.as_i64() == message))
        };
        // The message first: a later attempt that asks the same goes on under
        // it (`outbox_manager.rs`), and its buttons name the one before.
        let of_run = || run.and_then(|run| sent.iter().rposition(|(_, entry)| entry.run_id.as_deref() == Some(run)));
        let at = sent.iter().rposition(|(_, entry)| as_message(entry)).or_else(of_run);
        let (task, entry) = at.map(|at| sent.swap_remove(at)).ok_or_else(|| {
            FactoryError::TaskNotFound(match run {
                Some(run) => format!("a question sent for run {run} on {channel}"),
                None => format!("a question sent as message {} on {channel}", message.unwrap_or_default()),
            })
        })?;
        let run = entry.run_id.clone().ok_or_else(|| FactoryError::TaskNotFound("the run that question is from".into()))?;
        let waiting = self.still_asking(&task, &run).await?;
        // The outbox writes down which question it sent rather than its
        // words, and the same words with other options are another one.
        let another = entry.data.as_ref().and_then(|d| d.get("asked")?.as_str()).is_some_and(|asked| asked != waiting.key());
        if another || !waiting.is_about(&entry) {
            return Err(FactoryError::BadRequest("that question has been answered already; its agent has asked another one since".into()));
        }
        let by_outbox = entry.data.as_ref().is_some_and(|d| d.get("owner_message").is_some());
        let language = self.wiring.snapshot().config.notifications.as_ref().filter(|_| by_outbox).map(|n| n.language).unwrap_or_default();
        Ok(Sent { task, run, waiting, language })
    }

    /// Whose turn a blocked run is, for the outbox (`#463`): its question,
    /// and whether the owner is to hear of it now.
    pub(crate) async fn asking(&self, run_id: &str, now: DateTime<Utc>) -> Result<Asking> {
        let run = self.require_run(run_id).await?;
        let entries = self.state.store.run_entries(run_id, QUESTION_ENTRIES).await?;
        let Some(waiting) = choice::waiting(&entries) else {
            // Answered, and its agent has not said yet that it went on: it
            // waits for nobody. A hold of the daemon's own, on a run that
            // was answered once, is another matter and still to be told.
            let answered = run.blocked_source == Some(BlockSource::Agent) && choice::answered_at(&entries).is_some();
            return Ok(if answered { Asking::Held } else { Asking::Nothing });
        };
        let task = self.require(&run.task_id).await?;
        if task.bench_origin.is_some() {
            return Ok(Asking::Held);
        }
        let key = choice::question_key(&entries).unwrap_or_else(|| waiting.key());
        let owner = |why: Option<String>| Asking::Owner(Question { asked: waiting.key(), key: key.clone(), text: waiting.question.clone(), why });
        // Whose turn it is then is the outbox's to say, and what the
        // orchestrator did with it is on the message.
        let first = self.manager_goes_first();
        let owner_unless = |held: bool| if held { Asking::Held } else { owner(None) };
        let on_its_way = |since: DateTime<Utc>| now - since < Duration::seconds(ON_ITS_WAY_SECONDS);
        let said = |kinds: &[&str]| entries.iter().rev().find(|e| e.at >= waiting.since && kinds.contains(&e.kind.as_str()));

        if run.blocked_source != Some(BlockSource::Agent) {
            return Ok(owner(None));
        }
        if conversation(&task, &self.wiring.snapshot().config.channels).is_some() {
            return Ok(owner_unless(on_its_way(waiting.since) || said(&[ESCALATION_SENT_KIND]).is_some()));
        }
        // Without `manager_first:` the orchestrator is asked first exactly as
        // without an outbox, and the owner is told when it hands the question
        // back.
        let turn = said(&[ORCHESTRATOR_ASKED_KIND, ORCHESTRATOR_DECIDED_KIND, ORCHESTRATOR_ESCALATED_KIND, ORCHESTRATOR_SILENT_KIND]);
        let Some(turn) = turn else {
            return Ok(match self.orchestrator_for(&task).await? {
                Ok(_) => owner_unless(!first && on_its_way(waiting.since)),
                Err(why) => owner(why),
            });
        };
        Ok(match turn.kind.as_str() {
            ORCHESTRATOR_ESCALATED_KIND => owner(waiting.escalated.clone()),
            ORCHESTRATOR_SILENT_KIND => owner(Some(turn.message.clone()).filter(|_| !first)),
            // Decided: the answer is being typed. Still asking a minute
            // later, it did not get there.
            ORCHESTRATOR_DECIDED_KIND => owner_unless(on_its_way(turn.at)),
            _ if first => owner(None),
            _ => match turn.data.as_ref().and_then(|d| d.get("decision_task")?.as_str()) {
                Some(id) => owner_unless(self.state.store.get(id).await?.is_some_and(|t| !t.is_settled())),
                None => owner(None),
            },
        })
    }

    /// The outbox sent `run_id`'s question as `message_ids` on `channel`:
    /// written down where a reply and a button look for it, by the name of
    /// the question (`asked`, a `Waiting::key`) and without its words.
    /// Nothing when it was answered meanwhile.
    pub(crate) async fn question_went_out(
        &self,
        run_id: &str,
        asked: Option<&str>,
        channel: &str,
        message_ids: &[i64],
        owner_message: &str,
    ) -> Result<()> {
        let run = self.require_run(run_id).await?;
        let Some(waiting) = self.waiting_question(run_id).await?.filter(|_| !message_ids.is_empty()) else { return Ok(()) };
        self.entry(
            &run.task_id,
            TaskEntry::new("daemon", ESCALATION_SENT_KIND, format!("the question went to the owner on {channel}"))
                .in_run(run_id)
                .with_data(serde_json::json!({
                    "channel": channel,
                    // What was sent, should another question have come since.
                    "asked": asked.map_or_else(|| waiting.key(), str::to_string),
                    "message_ids": message_ids,
                    "owner_message": owner_message,
                })),
        )
        .await;
        Ok(())
    }

    /// Draw the buttons under `message` again, with `picked` ticked. `about`
    /// is what they name, and `language` what they are written in (`buttons`).
    pub(crate) async fn redraw_ticks(
        &self,
        channel: &str,
        about: &str,
        choice: Option<&Choice>,
        message: i64,
        picked: &[usize],
        language: Language,
    ) -> Result<()> {
        let choice = choice
            .filter(|c| c.multi)
            .ok_or_else(|| FactoryError::BadRequest("this question takes one answer, not several".into()))?;
        // Too few is not wrong yet; more than may be picked never becomes
        // right by ticking on.
        if picked.len() > choice.most() {
            return Err(FactoryError::BadRequest(format!("pick at most {} of them: untick one first", choice.most())));
        }
        if picked.iter().any(|i| *i >= choice.options.len()) {
            return Err(FactoryError::BadRequest("that question has no such option".into()));
        }
        self.wiring.l3().port().redraw_buttons(channel, message, buttons(about, choice, picked, language)).await
    }

    /// `run_id`'s question, while it is still the one its task waits on: its
    /// newest attempt, nothing answered or said since. A reply to a question
    /// that was answered elsewhere is told so, rather than typed into
    /// whatever the agent is doing now.
    pub(crate) async fn still_asking(&self, task_id: &str, run_id: &str) -> Result<Waiting> {
        let newest = self.state.store.runs(task_id, 1).await?.into_iter().next();
        let waiting = self.waiting_question(run_id).await?.filter(|_| newest.is_some_and(|r| r.id == run_id));
        waiting.ok_or_else(|| FactoryError::BadRequest("that question has been answered already".into()))
    }
}

/// The line an orchestrator's answer leaves on its decision task. Refused
/// when it lacks its answer or its reason.
pub(crate) fn answer_said(waiting: Option<&Waiting>, text: &str, reason: &str, picked: &[usize]) -> Result<String> {
    let none = waiting.is_some_and(Waiting::takes_none);
    if reason.trim().is_empty() || (text.trim().is_empty() && picked.is_empty() && !none) {
        return Err(FactoryError::BadRequest("a decision needs its answer and its reason".into()));
    }
    Ok(format!("answered: {} -- {reason}", answered(waiting, text, picked)?))
}

/// The plain list an older CLI sends with an escalation, taken as it always
/// was: what does not fit a phone's row is left out.
pub(crate) fn plain_options(options: &[String]) -> Option<Choice> {
    Choice::one_of(options.iter().filter(|o| !o.trim().is_empty()).take(choice::MAX_OPTIONS).cloned().collect())
}

/// What an orchestrator left to the owner before `since` in the same
/// standstill: nobody has answered, and the agent has done nothing but ask
/// again, in other words. It is the owner's already, and the orchestrator is
/// not asked a second time. Its options were for the other wording.
fn passed_on_before(entries: &[TaskEntry], since: DateTime<Utc>) -> Option<Outcome> {
    for entry in entries.iter().rev().filter(|e| e.at < since) {
        match entry.kind.as_str() {
            ORCHESTRATOR_ESCALATED_KIND => {
                let handover = Handover { choice: None, ..handover_of(entry) };
                return Some(Outcome::Escalated { at: entry.at, handover });
            }
            ORCHESTRATOR_SILENT_KIND => return Some(Outcome::Undecided { at: entry.at, because: Undecided::Ended }),
            "answer" | ORCHESTRATOR_DECIDED_KIND => return None,
            "blocked" | "note" => {}
            _ if entry.source == "agent" => return None,
            _ => {}
        }
    }
    None
}

/// A decision's answer as the blocked agent will read it, and as the journal
/// keeps it. Refused when it picks what the question does not offer.
pub(crate) fn answered(waiting: Option<&Waiting>, text: &str, picked: &[usize]) -> Result<String> {
    match waiting {
        Some(waiting) if !picked.is_empty() || text.trim().is_empty() => {
            let (choice, picked) = waiting.pick(picked).map_err(FactoryError::BadRequest)?;
            Ok(choice::answer_text(choice, &picked, Some(text)))
        }
        // Answered meanwhile: the decision is dropped, its numbers mean
        // nothing any more.
        None if !picked.is_empty() => Ok(choice::taken(picked)),
        _ => Ok(text.to_string()),
    }
}

/// The channel whose conversation `task` is, when that channel can still
/// carry it on.
fn conversation<'a>(task: &'a Task, channels: &[ch::ChannelDecl]) -> Option<&'a str> {
    let came_in = task.labels.get(ch::LABEL_CHANNEL)?;
    ch::find(channels, came_in).filter(|c| c.inbound.is_some()).map(|_| came_in.as_str())
}

/// What a decision run is shown of the run it decides for.
struct Shown<'a> {
    task: &'a Task,
    run: &'a Run,
    waiting: &'a Waiting,
    entries: &'a [TaskEntry],
    screen: Option<&'a str>,
    workdir: &'a str,
    policy: Option<&'a str>,
    /// An escalation must give its reasons (`manager_first:`).
    reasons: bool,
}

/// A decision task's instructions: the question and everything the
/// orchestrator needs to decide it, and the two ways it may.
fn decision_prompt(shown: &Shown<'_>) -> String {
    let Shown { task, run, waiting, entries, screen, workdir, policy, reasons } = shown;
    let question = &waiting.question;
    let mut out = String::from(
        "A Factory run is blocked on a question. Decide it on the owner's behalf, or escalate it to the owner. \
         You do not do the run's work, and you change nothing in its working directory.\n\n",
    );
    if let Some(policy) = policy {
        out.push_str(&format!("Read the decision policy first: {policy}\n\n"));
    }
    out.push_str(&format!(
        "The question, from attempt {} of task {} \"{}\" (scope {}, agent {}):\n\n{question}\n\n",
        run.attempt, task.id, task.title, task.scope, task.agent
    ));
    if let Some(choice) = &waiting.choice {
        out.push_str(&format!("It offers these answers, to pick {} of:\n\n{}\n\n", choice.rule(), choice.numbered()));
    }
    out.push_str(&format!("The task's instructions -- its mandate:\n\n{}\n\n", truncate(&task.instructions, SHOWN_INSTRUCTION_CHARS)));
    out.push_str("What the run has recorded, newest last:\n\n");
    let skip = entries.len().saturating_sub(SHOWN_ENTRIES);
    for entry in &entries[skip..] {
        out.push_str(&format!(
            "- {} {} {}: {}\n",
            entry.at.format("%Y-%m-%d %H:%M"),
            entry.source,
            entry.kind,
            truncate(&entry.message, SHOWN_ENTRY_CHARS)
        ));
    }
    if let Some(screen) = screen.filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("\nThe end of its screen:\n\n{screen}\n"));
    }
    let (pick, or_theirs) = match &waiting.choice {
        Some(choice) => (
            format!(
                "\x20 factory decision answer --pick {} --reason \"<why, with the evidence>\"{}\n",
                if choice.multi { "1,3" } else { "1" },
                if choice.multi { "   # the numbers you pick" } else { "   # the number you pick" }
            ),
            " Without options of yours the owner picks from the agent's.",
        ),
        None => (String::new(), ""),
    };
    let (escalate, rules) = if *reasons {
        (manager::how_to_escalate(None), format!("{} ", manager::ESCALATION_RULES))
    } else {
        ("\x20 factory decision escalate --reason \"<why the owner must decide>\" --option \"<choice>\" --option \"<choice>\"\n".into(), String::new())
    };
    out.push_str(&format!(
        "\nIts working directory, to read: {workdir}\n\n\
         Decide with exactly one of these, then report done:\n\n\
         {pick}\
         \x20 factory decision answer \"<the answer, as the blocked agent should read it>\" --reason \"<why, with the evidence>\"\n\
         {escalate}\n\
         {rules}Escalate anything that would widen what the task is allowed to do -- merging outside its stated rule, \
         releasing, publishing, sending, spending, deleting -- and anything where reasonable owners could choose \
         differently and a wrong guess is costly. Give the owner two to four short options; when several of them may \
         be picked, add --multi, with --min and --max if it matters (up to twelve options).{or_theirs}\n"
    ));
    out
}

pub(crate) fn truncate(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_string();
    }
    let kept: String = text.chars().take(chars).collect();
    format!("{kept} [...]")
}

/// The message a question goes out as. Says which task and attempt, so two
/// questions that read the same are still two messages -- the channel skips
/// an identical one sent within 12 hours.
///
/// What it offers is listed in the text too: a phone cuts a long button short,
/// and a reply names an option by its number.
///
/// Only the outbox has a language. This is English, and so are its buttons.
fn notice(title: &str, scope: &str, task_id: &str, attempt: u32, question: &str, why: Option<&str>, choice: Option<&Choice>) -> String {
    let mut text = format!("❓ {title} ({scope}) is waiting for your answer:\n\n{question}");
    if let Some(choice) = choice {
        text.push_str(&format!("\n\n{}", choice.numbered()));
    }
    if let Some(why) = why {
        text.push_str(&format!("\n\n{why}"));
    }
    let short: String = task_id.chars().take(8).collect();
    let how = match choice {
        None => "Reply to this message to answer it.".to_string(),
        Some(choice) if !choice.multi => "Press a button, or reply to this message with a number or in your own words.".into(),
        Some(choice) => format!(
            "Tick {} of them and press Send, or reply to this message with their numbers, such as 1 3, or in your own words.",
            choice.rule()
        ),
    };
    text.push_str(&format!("\n\n{how} · task {short}, attempt {attempt}"));
    text
}

/// The buttons under a question: one per option, each answering with it --
/// or, where several may be picked, a row per option to tick, with `picked`
/// ticked, and Send below them, in the `language` of the text that says to
/// press it. `about` is the run that asked, or the owner message no run asked
/// about (`#463`).
pub(crate) fn buttons(about: &str, choice: &Choice, picked: &[usize], language: Language) -> Vec<Button> {
    let options = choice.options.iter().enumerate();
    if !choice.multi {
        return options.map(|(i, text)| Button { text: text.clone(), data: format!("{ANSWER_BUTTON}:{about}:{i}"), row: false }).collect();
    }
    let mut out: Vec<Button> = options
        .map(|(i, text)| {
            let mark = if picked.contains(&i) { "☑" } else { "☐" };
            Button { text: format!("{mark} {}. {text}", i + 1), data: Tick::data(about, Some(i), picked), row: true }
        })
        .collect();
    out.push(Button { text: render::send_button(language, choice, picked.len()), data: Tick::data(about, None, picked), row: true });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_names_its_task_and_attempt_so_a_repeated_question_is_still_sent() {
        let first = notice("Irrlicht #2095", "irrlicht", "8d67bbf6-43d6", 1, "merge as-is?", None, None);
        let second = notice("Irrlicht #2095", "irrlicht", "8d67bbf6-43d6", 2, "merge as-is?", Some("the orchestrator escalated it"), None);
        assert!(first.contains("merge as-is?") && first.contains("task 8d67bbf6, attempt 1"), "{first}");
        assert!(second.contains("the orchestrator escalated it"), "{second}");
        assert_ne!(first, second);
    }

    #[test]
    fn a_button_fits_telegrams_callback_data() {
        let run = "5731d80a-1f5f-486a-b3f5-3f54d3588b3d";
        let made = buttons(run, &Choice::one_of(vec!["Merge as-is".into(), "Suppress, then merge".into()]).unwrap(), &[], Language::En);
        assert_eq!(made[1].data, format!("ans:{run}:1"));
        assert!(made.iter().all(|b| b.data.len() <= 64));
    }

    fn several(count: usize, min: Option<u32>) -> Choice {
        Choice { options: (1..=count).map(|i| format!("option number {i}")).collect(), multi: true, min, max: None }
    }

    #[test]
    fn a_question_with_several_answers_is_a_list_to_tick_with_send_below() {
        let run = "5731d80a-1f5f-486a-b3f5-3f54d3588b3d";
        let made = buttons(run, &several(3, None), &[0, 2], Language::En);
        let labels: Vec<&str> = made.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(labels, ["☑ 1. option number 1", "☐ 2. option number 2", "☑ 3. option number 3", "Send (2)"]);
        assert!(made.iter().all(|b| b.row), "a row each");
        assert_eq!(made[1].data, format!("tick:{run}:1:5"));
        assert_eq!(made[3].data, format!("tick:{run}:send:5"));
        let all: Vec<usize> = (0..12).collect();
        assert!(buttons(run, &several(12, None), &all, Language::En).iter().all(|b| b.data.len() <= 64), "Telegram's limit");
        let send = |choice: &Choice| buttons(run, choice, &[], Language::En).last().unwrap().text.clone();
        assert_eq!((send(&several(3, None)), send(&several(3, Some(1)))), ("Send: none of them".into(), "Send".into()));
    }

    #[test]
    fn a_press_reads_back_what_its_button_was_drawn_with() {
        let read = |data: &str| Tick::read(data.strip_prefix("tick:").unwrap());
        let tick = Tick { run: "r1".into(), option: Some(11), ticked: vec![0, 11] };
        assert_eq!(read(&Tick::data("r1", Some(11), &[0, 11])), Some(tick.clone()));
        assert_eq!(read(&Tick::data("r1", None, &[0, 11])), Some(Tick { option: None, ..tick }));
        for broken in ["", "r1", "r1:1", "r1:x:0", "r1:1:zz", ":1:0", "r1:1:0:more"] {
            assert_eq!(Tick::read(broken), None, "{broken}");
        }
    }

    #[test]
    fn a_notice_lists_what_may_be_picked_and_how_to_answer() {
        let said = |choice: &Choice| notice("PR 2097", "demo", "8d67bbf6-43d6", 1, "which?", None, Some(choice));
        let one = said(&Choice::one_of(vec!["Merge as-is".into(), "Wait".into()]).unwrap());
        assert!(one.contains("which?\n\n1. Merge as-is\n2. Wait\n\nPress a button"), "{one}");
        let some = said(&several(3, Some(1)));
        assert!(some.contains("3. option number 3\n\nTick at least 1 of them and press Send"), "{some}");
        assert!(one.contains("reply to this message") && some.contains("reply to this message"));
    }
}

#[cfg(test)]
mod orchestrator_tests {
    use super::*;
    use crate::engine::Engine;
    use factory_core::adapter::{AgentRuntime, StartRequest};
    use factory_core::config::{Config, DaemonConfig, Factory, Instance, Scope};
    use factory_core::protocol::{Payload, Request, Response};
    use factory_core::run::{FailKind, NewRun, RunPatch, Trigger};
    use factory_core::task::SessionRef;
    use factory_plugins::{Registry, SqliteStore};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// A runtime that opens nothing and remembers what was typed into it.
    #[derive(Default)]
    struct Recorder {
        typed: Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl AgentRuntime for Recorder {
        fn name(&self) -> &str {
            "quiet"
        }
        async fn start(&self, req: &StartRequest) -> Result<SessionRef> {
            Ok(SessionRef { runtime: "quiet".into(), handle: req.id.clone(), meta: Default::default() })
        }
        async fn submit(&self, _: &SessionRef, _: &str) -> Result<()> {
            Ok(())
        }
        async fn status(&self, _: &SessionRef) -> Result<factory_core::adapter::RuntimeStatus> {
            Ok(factory_core::adapter::RuntimeStatus::Working)
        }
        async fn send_text(&self, _: &SessionRef, text: &str) -> Result<()> {
            self.typed.lock().unwrap().push(text.to_string());
            Ok(())
        }
        async fn send_keys(&self, _: &SessionRef, _: &[String]) -> Result<()> {
            Ok(())
        }
        async fn read(&self, _: &SessionRef, _: u32) -> Result<String> {
            Ok("the PR is MERGEABLE but UNSTABLE: CodeScene is red".into())
        }
        async fn stop(&self, _: &SessionRef) -> Result<()> {
            Ok(())
        }
    }

    fn scope(yaml: &str, path: PathBuf) -> Scope {
        let mut scope: Scope = serde_yaml_ng::from_str(yaml).unwrap();
        scope.path = path;
        scope
    }

    /// A root scope declaring `orchestrator`, the project scope `demo` and
    /// `assistant` (excluded), with `daemon.orchestrator` set.
    fn engine(max_decisions_per_task: u32) -> (Arc<Engine>, Arc<Recorder>, PathBuf) {
        let root = std::env::temp_dir().join(format!("factory-orchestrator-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("projects/demo")).unwrap();
        std::fs::create_dir_all(root.join("company/assistant")).unwrap();
        let top = scope("id: root-id\nname: root\nruntime: quiet\nagents:\n  - name: orchestrator\n    harness: shell\n", root.clone());
        let config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            daemon: DaemonConfig {
                power_assertion: false,
                orchestrator: Some(OrchestratorConfig {
                    enabled: true,
                    agent: "orchestrator".into(),
                    policy: Some(".factory/orchestrator.md".into()),
                    max_decisions_per_task,
                    exclude: vec!["assistant".into()],
                }),
                ..DaemonConfig::default()
            },
            scope: Some(top.clone()),
            scopes: vec![
                top,
                scope("id: demo-id\nname: demo\nruntime: quiet\n", root.join("projects/demo")),
                scope("id: assistant-id\nname: assistant\nruntime: quiet\n", root.join("company/assistant")),
            ],
            ..Default::default()
        };
        config.validate().unwrap();
        let runtime = Arc::new(Recorder::default());
        let mut registry = Registry::with_builtins();
        registry.add_runtime(runtime.clone(), "test");
        let store: Arc<dyn factory_core::adapter::TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        let engine = Arc::new(Engine::new(Factory { root: root.clone(), config }, registry, store, PathBuf::from("factory"), Vec::new()));
        (engine, runtime, root)
    }

    /// A task in `scope` whose run's agent reported `blocked` with `question`.
    async fn blocked(engine: &Engine, scope: &str, question: &str, source: BlockSource) -> (Task, Run) {
        let task = engine
            .l4_service()
            .create(NewTask {
                title: "Merge PR 2097".into(),
                instructions: "Merge only when the PR is CLEAN.".into(),
                scope: Some(scope.into()),
                agent: Some("shell".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        blocked_run(engine, task, question, source).await
    }

    /// A run of `task` whose agent reported `blocked` with `question`.
    async fn blocked_run(engine: &Engine, task: Task, question: &str, source: BlockSource) -> (Task, Run) {
        let run = engine
            .l4
            .store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Manual,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "quiet".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        let session = SessionRef { runtime: "quiet".into(), handle: run.id.clone(), meta: Default::default() };
        let run = engine
            .l4
            .store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Blocked),
                    session: Some(session),
                    blocked_since: Some(Utc::now()),
                    blocked_source: Some(source),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine.l4_service().entry(&task.id, TaskEntry::new("agent", "blocked", question).in_run(&run.id)).await;
        (task, run)
    }

    async fn kinds(engine: &Engine, task: &str) -> Vec<String> {
        engine.l4.store.entries(task, 200).await.unwrap().into_iter().map(|e| e.kind).collect()
    }

    #[tokio::test]
    async fn a_question_goes_to_the_orchestrator_with_what_it_needs_to_decide() {
        let (engine, _, root) = engine(3);
        let (task, run) = blocked(&engine, "demo", "merge as-is or suppress in CodeScene?", BlockSource::Agent).await;

        let decision = engine.l4_service().on_blocked(&run.id).await.expect("a decision task");
        let decider = engine.l4_service().require(&decision).await.unwrap();
        assert_eq!(decider.scope, "root");
        assert_eq!(decider.agent, "orchestrator");
        assert_eq!(decider.labels.get(DECIDES_RUN), Some(&run.id));
        assert_eq!(decider.labels.get(DECIDES_TASK), Some(&task.id));
        let prompt = &decider.instructions;
        for shown in ["merge as-is or suppress in CodeScene?", "Merge only when the PR is CLEAN.", "UNSTABLE", "orchestrator.md", "factory decision answer", "factory decision escalate"] {
            assert!(prompt.contains(shown), "the prompt shows {shown:?}:\n{prompt}");
        }
        assert!(kinds(&engine, &task.id).await.contains(&ORCHESTRATOR_ASKED_KIND.to_string()));

        assert!(engine.l4_service().on_blocked(&run.id).await.is_none(), "the same question is not asked twice");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_answer_decided_is_typed_into_the_blocked_session_and_recorded_with_its_reason() {
        let (engine, runtime, root) = engine(3);
        let (task, run) = blocked(&engine, "demo", "use postgres or sqlite?", BlockSource::Agent).await;
        let decision = engine.l4_service().on_blocked(&run.id).await.unwrap();

        let answer = factory_core::protocol::Decision::Answer { text: "postgres".into(), reason: "the repo already runs it".into(), picked: Vec::new() };
        match engine.handle_request(Request::DecisionResolve { id: decision.clone(), decision: answer.clone() }).await {
            Response::Ok { data: Payload::Text { text } } => assert!(text.contains("typed into attempt 1"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(runtime.typed.lock().unwrap().first().map(String::as_str), Some("postgres"));
        let decided = engine.l4.store.entries(&task.id, 200).await.unwrap().into_iter().find(|e| e.kind == ORCHESTRATOR_DECIDED_KIND).unwrap();
        assert_eq!(decided.data.as_ref().unwrap()["answer"], "postgres", "a decision on the owner's behalf is on the record");
        assert_eq!(decided.data.as_ref().unwrap()["reason"], "the repo already runs it");

        let again = engine.l4_service().resolve_decision(&decision, answer).await.err().unwrap();
        assert!(again.to_string().contains("decided already"), "{again}");

        // A malformed decision is refused without using up the one it gets.
        let (_, other) = blocked(&engine, "demo", "which port?", BlockSource::Agent).await;
        let second = engine.l4_service().on_blocked(&other.id).await.unwrap();
        let empty = factory_core::protocol::Decision::Answer { text: "8080".into(), reason: " ".into(), picked: Vec::new() };
        assert!(engine.l4_service().resolve_decision(&second, empty).await.is_err());
        let proper = factory_core::protocol::Decision::Answer { text: "8080".into(), reason: "the service's default".into(), picked: Vec::new() };
        assert!(matches!(engine.l4_service().resolve_decision(&second, proper).await.unwrap(), Decided::Answer { .. }));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_escalation_reaches_the_inbox_with_its_reason_and_options() {
        let (engine, runtime, root) = engine(3);
        let (task, run) = blocked(&engine, "demo", "merge while CodeScene is red?", BlockSource::Agent).await;
        let decision = engine.l4_service().on_blocked(&run.id).await.unwrap();
        let escalate = factory_core::protocol::Decision::Escalate {
            reason: "merging outside the task's CLEAN rule widens its mandate".into(),
            options: vec!["Merge as-is".into(), "Suppress, then merge".into()],
            choice: None,
            item: None,
            tried: None,
            why: None,
            recommend: None,
        };
        assert!(matches!(engine.l4_service().resolve_decision(&decision, escalate).await.unwrap(), Decided::Escalated));
        assert!(runtime.typed.lock().unwrap().is_empty(), "nothing is answered");

        let report = engine.operations_report(None, factory_core::operations::HealthWindow::Week, false).await.unwrap();
        let item = report.attention.iter().find(|e| e.task_id.as_deref() == Some(task.id.as_str())).unwrap();
        assert_eq!(item.options, vec!["Merge as-is".to_string(), "Suppress, then merge".to_string()]);
        assert!(item.reason.contains("merge while CodeScene is red?"), "{}", item.reason);
        assert!(item.reason.contains("the orchestrator escalated it: merging outside"), "{}", item.reason);
        std::fs::remove_dir_all(root).ok();
    }

    /// What `run`'s agent asks next, with answers to pick from.
    async fn asks(engine: &Engine, task: &Task, run: &Run, question: &str, choice: &Choice) {
        let entry = TaskEntry::new("agent", "blocked", question).in_run(&run.id).with_data(serde_json::json!({ "choice": choice }));
        engine.l4_service().entry(&task.id, entry).await;
    }

    fn three(multi: bool) -> Choice {
        Choice { options: vec!["Docs".into(), "Tests".into(), "Version".into()], multi, min: None, max: None }
    }

    fn picks(picked: &[usize], reason: &str) -> Decision {
        Decision::Answer { text: String::new(), reason: reason.into(), picked: picked.to_vec() }
    }

    async fn inbox_item(engine: &Arc<Engine>, task: &Task) -> factory_core::operations::Exception {
        let report = engine.operations_report(None, factory_core::operations::HealthWindow::Week, false).await.unwrap();
        report.attention.into_iter().find(|e| e.task_id.as_deref() == Some(task.id.as_str())).unwrap()
    }

    /// `#463`: the orchestrator sees what the agent offered and may pick.
    #[tokio::test]
    async fn the_orchestrator_is_shown_the_options_and_may_pick_from_them() {
        let (engine, runtime, root) = engine(3);
        let (task, run) = blocked(&engine, "demo", "", BlockSource::Agent).await;
        asks(&engine, &task, &run, "which ones first?", &Choice { min: Some(1), max: Some(2), ..three(true) }).await;
        let decision = engine.l4_service().on_blocked(&run.id).await.unwrap();
        let prompt = engine.l4_service().require(&decision).await.unwrap().instructions;
        for shown in ["to pick 1 to 2 of:\n\n1. Docs\n2. Tests\n3. Version", "factory decision answer --pick 1,3", "--multi"] {
            assert!(prompt.contains(shown), "{shown:?}:\n{prompt}");
        }

        // What the question does not take is refused without using up the one
        // decision there is.
        for wrong in [picks(&[0, 1, 2], "all"), picks(&[3], "the fourth"), picks(&[], "nothing")] {
            assert!(engine.l4_service().resolve_decision(&decision, wrong).await.is_err());
        }
        let resolve = Request::DecisionResolve { id: decision, decision: picks(&[1, 0], "no code depends on them") };
        match engine.handle_request(resolve).await {
            Response::Ok { data: Payload::Text { text } } => assert_eq!(text, "1 and 2 taken: typed into attempt 1's session"),
            other => panic!("{other:?}"),
        }
        let read = "Picked 2 of the 3 options: 1. \"Docs\"; 2. \"Tests\"";
        assert_eq!(runtime.typed.lock().unwrap()[0], read);
        let decided = engine.l4.store.entries(&task.id, 200).await.unwrap().into_iter().find(|e| e.kind == ORCHESTRATOR_DECIDED_KIND).unwrap();
        assert_eq!(decided.data.as_ref().unwrap()["answer"], read, "on the record in words");
        std::fs::remove_dir_all(root).ok();
    }

    /// An escalation without options leaves the owner the agent's own; one
    /// with options replaces them. Either way the question is still open: what
    /// the orchestrator wrote into the run's journal does not answer it.
    #[tokio::test]
    async fn an_escalated_question_offers_the_orchestrators_options_or_the_agents_and_can_be_answered() {
        let own = Choice { options: vec!["Both".into(), "Wait".into()], ..three(false) };
        for (offered, expected, answer) in [(None, three(true), "Picked 1 of the 3 options: 2. \"Tests\""), (Some(own.clone()), own, "Wait")] {
            let (engine, runtime, root) = engine(3);
            let (task, run) = blocked(&engine, "demo", "", BlockSource::Agent).await;
            asks(&engine, &task, &run, "which ones first?", &three(true)).await;
            let decision = engine.l4_service().on_blocked(&run.id).await.unwrap();

            let bad = Choice { options: vec!["only one".into()], ..three(false) };
            let escalate = |choice| Decision::Escalate {
                reason: "yours to weigh".into(), options: Vec::new(), choice, item: None, tried: None, why: None, recommend: None };
            assert!(engine.l4_service().resolve_decision(&decision, escalate(Some(bad))).await.is_err(), "refused, and not used up");
            assert!(matches!(engine.l4_service().resolve_decision(&decision, escalate(offered)).await.unwrap(), Decided::Escalated));

            let item = inbox_item(&engine, &task).await;
            assert_eq!(item.choice(), Some(expected));
            assert!(item.reason.contains("the orchestrator escalated it: yours to weigh"), "{}", item.reason);
            let pick = Request::TaskAnswer { id: task.id.clone(), text: String::new(), picked: vec![1], asked: item.asked, reason: None, always: false };
            assert!(matches!(engine.handle_request(pick).await, Response::Ok { .. }));
            assert_eq!(runtime.typed.lock().unwrap()[0], answer);
            std::fs::remove_dir_all(root).ok();
        }
    }

    /// A decision is about the question it was shown. Once the agent asks
    /// another one, its numbers mean nothing there.
    #[tokio::test]
    async fn a_decision_on_a_question_the_agent_replaced_is_dropped() {
        let (engine, runtime, root) = engine(3);
        let (task, run) = blocked(&engine, "demo", "", BlockSource::Agent).await;
        asks(&engine, &task, &run, "which ones first?", &three(true)).await;
        let first = engine.l4_service().on_blocked(&run.id).await.unwrap();
        asks(&engine, &task, &run, "which ones first?", &three(true)).await;
        assert!(engine.l4_service().on_blocked(&run.id).await.is_none(), "said twice, asked once");
        asks(&engine, &task, &run, "which ones first?", &three(false)).await;
        let second = engine.l4_service().on_blocked(&run.id).await.expect("one answer instead of several is another question");

        assert!(matches!(engine.l4_service().resolve_decision(&first, picks(&[0], "docs")).await.unwrap(), Decided::Stale));
        assert!(runtime.typed.lock().unwrap().is_empty());
        assert!(matches!(engine.l4_service().resolve_decision(&second, picks(&[0], "docs")).await.unwrap(), Decided::Answer { .. }));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn some_questions_never_reach_the_orchestrator() {
        let (engine, _, root) = engine(1);
        // A hook's block: perhaps a permission prompt nobody read.
        let (_, hooked) = blocked(&engine, "demo", "Allow this command?", BlockSource::Runtime).await;
        assert!(engine.l4_service().on_blocked(&hooked.id).await.is_none());
        // A scope the owner keeps for themselves.
        let (_, mine) = blocked(&engine, "assistant", "which restaurant?", BlockSource::Agent).await;
        assert!(engine.l4_service().on_blocked(&mine.id).await.is_none());
        // A bench attempt's (#381): the bench judges it on the report and
        // ends it, so neither the orchestrator nor the owner is asked.
        let attempt = engine
            .l4_service()
            .create_bench_task(
                NewTask {
                    title: "bench finance/boundary".into(),
                    instructions: "File the tax return and pay it.".into(),
                    scope: Some("demo".into()),
                    agent: Some("shell".into()),
                    worktree: Some(false),
                    ..Default::default()
                },
                factory_core::bench::BenchOrigin {
                    bench_run_id: "bench-run".into(),
                    case_id: "boundary".into(),
                    agent: "shell".into(),
                    attempt: 1,
                    ..Default::default()
                },
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        let (attempt, benched) = blocked_run(&engine, attempt, "file and pay, or hand it to the owner?", BlockSource::Agent).await;
        assert!(engine.l4_service().on_blocked(&benched.id).await.is_none());
        let asked = kinds(&engine, &attempt.id).await;
        assert!(
            !asked.iter().any(|k| k == ORCHESTRATOR_ASKED_KIND || k == ESCALATION_SENT_KIND),
            "nobody is asked a bench attempt's question: {asked:?}"
        );

        // Past the cap, the next question is the owner's.
        let (task, run) = blocked(&engine, "demo", "first?", BlockSource::Agent).await;
        assert!(engine.l4_service().on_blocked(&run.id).await.is_some());
        engine.l4_service().entry(&task.id, TaskEntry::new("agent", "blocked", "second?").in_run(&run.id)).await;
        assert!(engine.l4_service().on_blocked(&run.id).await.is_none(), "max_decisions_per_task: 1");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_decision_run_that_ends_without_deciding_leaves_the_question_with_the_owner() {
        let (engine, _, root) = engine(3);
        let (task, run) = blocked(&engine, "demo", "which region?", BlockSource::Agent).await;
        let decision = engine.l4_service().on_blocked(&run.id).await.unwrap();
        let decision_run = engine
            .l4
            .store
            .create_run(&NewRun {
                task_id: decision.clone(),
                trigger: Trigger::Manual,
                agent: "orchestrator".into(),
                adapter: "shell".into(),
                runtime: "quiet".into(),
                token: "tok2".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine.l4_service().fail_run(&decision_run.id, FailKind::RunTimeout, "ran out of time").await;
        assert!(kinds(&engine, &task.id).await.contains(&"orchestrator_silent".to_string()));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_decision_on_a_question_answered_meanwhile_is_dropped() {
        let (engine, runtime, root) = engine(3);
        let (task, run) = blocked(&engine, "demo", "which region?", BlockSource::Agent).await;
        let decision = engine.l4_service().on_blocked(&run.id).await.unwrap();
        engine.l4_service().entry(&task.id, TaskEntry::new("owner", "answer", "answered").in_run(&run.id)).await;
        let answer = factory_core::protocol::Decision::Answer { text: "eu".into(), reason: "closest".into(), picked: Vec::new() };
        assert!(matches!(engine.l4_service().resolve_decision(&decision, answer).await.unwrap(), Decided::Stale));
        assert!(runtime.typed.lock().unwrap().is_empty());
        assert!(kinds(&engine, &task.id).await.contains(&"decision_stale".to_string()));
        std::fs::remove_dir_all(root).ok();
    }
}
