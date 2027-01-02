//! One request/response envelope, spoken by every interface adapter. The CLI
//! sends it over a unix socket, the HTTP adapter maps REST onto it; adding a
//! third interface means translating to this, not inventing a new API.

use crate::event::Event;
use factory_agents::agent::{AgentSession, AttachTarget, HarnessChoice, HarnessChosen, MaxSessionsReport, Restarted, ScaleReport, StopCheck};
use factory_agents::chat::AgentChat;
use factory_agents::harness::HarnessModels;
use factory_agents::role::{RoleOrigin, RoleSpec};
use factory_agents::runtime::{RuntimeConnectionDiagnostic, Screen};
use factory_assurance::benchmark::Configuration;
use factory_assurance::knowledge::{Document, Finding, Gap, Outside, Page, Refusal, Tag};
// `pub use`, unlike the plain knowledge/benchmark imports above: CLI value
// parsers (`factory task suggest --kind`, `factory suggestion list --state`)
// need `SuggestionKind`/`SuggestionState` nameable through
// `factory_core::protocol::*`'s glob re-export, the same canonical path
// `QualityReport` is reachable through.
pub use factory_assurance::suggestion::{
    self, Suggestion, SuggestionKind, SuggestionReport, SuggestionState,
};
// `pub use` for the same reason as the suggestion types: the CLI names them
// through `factory_core::protocol::*` (`#339`).
pub use factory_agents::memory::{MemoryOp, MemoryReceipt, MemoryWrite};
pub use factory_kernel::{MemoryTarget, ScopeMemory};
pub use factory_agents::skills::{
    ArchiveRecord, CurationReport, Proposal, ProposalState, SkillRow, SkillSubmission, SubmittedFile,
};
// `#343`: the CLI prints these, through `factory_core::protocol::*`.
pub use factory_kernel::{PageVersionFact, ScopePageFact};
// `#351`: the CLI prints a rename's answer.
pub use factory_process::rename::RenameReport;
use factory_composition::building::{Activity, Building, Cues, Makeup, RepoMetrics, Shape};
use factory_composition::config::ScopeAgent;
use factory_environment::dependencies::{
    Attachment, AttachmentKind, DependenciesReport, DoctorReport,
};
use factory_process::occupancy::Occupancy;
use factory_kernel::RunStatus;
use factory_process::run::Run;
use factory_process::task::{
    CloseReason, NewTask, Task, TaskEntry, TaskFilter, TaskPatch, TaskReport, TurnEnded,
};
use factory_process::workflow::{WorkflowDefinition, WorkflowDraft, WorkflowLint, WorkflowRun};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// What of the vault `Request::Knowledge` answers with: what `scope` and its
/// subtree own (`own`: only what it owns itself), plus `outside`, the pages in
/// other scopes those link to or from. Without a scope, everything.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub own: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", content = "params", rename_all = "snake_case")]
pub enum Request {
    #[serde(rename = "status")]
    Status,
    #[serde(rename = "adapters")]
    Adapters,
    /// One connection diagnostic per effective runtime, grouped with every
    /// scope that uses it.
    #[serde(rename = "runtime.connections")]
    RuntimeConnections,
    /// The scopes, the agents each one declares, and what they are doing.
    #[serde(rename = "agents")]
    Agents,
    /// Bring a declared standing agent up: every instance it keeps, or only
    /// `instance` (`#330`), counted from 1.
    #[serde(rename = "agent.start")]
    AgentStart {
        scope: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instance: Option<u32>,
    },
    /// Add an agent declaration to one scope's local Factory config.
    #[serde(rename = "agent.configure")]
    AgentConfigure { scope: String, agent: ScopeAgent },
    /// Remove an agent declaration from one scope's local Factory config.
    #[serde(rename = "agent.delete")]
    AgentDelete { scope: String, name: String },
    /// Take one down and leave it down. One instance: `scope/name` is
    /// instance 1, `scope/name#n` the others.
    #[serde(rename = "agent.stop")]
    AgentStop { id: String },
    /// What stopping one instance now would cost somebody (`#330`) -- a
    /// person attached, a turn under way, a question waiting -- asked by a
    /// page before it stops one. Changes nothing.
    #[serde(rename = "agent.stop_check")]
    AgentStopCheck { id: String },
    /// Resolve the command that attaches a terminal to one instance's
    /// session (`#330`), for `factory agent attach`. Journaled with who
    /// asked; the attaching itself is the runtime's.
    #[serde(rename = "agent.attach")]
    AgentAttach { id: String },
    /// Stop one idle standing instance and start it again from its
    /// declaration as it reads now, on the harness conversation it had.
    /// Refused, with nothing stopped, while it is worth something to
    /// somebody (attached, working, waiting on an answer), and without a
    /// conversation to resume unless `fresh`.
    #[serde(rename = "agent.restart")]
    AgentRestart {
        id: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        fresh: bool,
    },
    /// Put one standing instance on a harness and model of its own, or --
    /// with no `choice` -- back on its declaration's. One that is up is
    /// replaced by a new session: a conversation does not move from one
    /// harness to another. Refused, with nothing stopped, while stopping it
    /// would cost somebody something, unless `force`.
    #[serde(rename = "agent.harness")]
    AgentHarness {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<HarnessChoice>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
    /// The models one harness can be started with, asked of the harness now.
    #[serde(rename = "harness.models")]
    HarnessModels { harness: String },
    /// Keep `instances` standing sessions of one standing agent up, or move
    /// its count `by` that many (`#329`). Written into the scope's own config,
    /// then lined up live: missing instances start, surplus ones stop once
    /// nobody would lose anything by it. Exactly one of the two.
    #[serde(rename = "agent.scale")]
    AgentScale {
        scope: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instances: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<i64>,
    },
    /// Set how many sessions of one declared agent may be open at once: its
    /// `max_sessions:`, written into the scope's own config and live at once.
    /// Refused below the instances it keeps, as a config load refuses it. No
    /// open session is ended by it. The scope-wide `max_sessions` is not this.
    #[serde(rename = "agent.max_sessions")]
    AgentMaxSessions { scope: String, name: String, max_sessions: u32 },
    /// Rename one agent declared in a scope's own config (`#351`): the
    /// declaration's `name:`, the tasks still waiting for it, and its idle
    /// standing sessions, which come back up under the new name. Refused while
    /// a run or a standing instance of it is in flight. Workflows naming it are
    /// listed in the answer, not rewritten.
    #[serde(rename = "agent.rename")]
    AgentRename { scope: String, from: String, to: String },
    /// Every role in effect in one scope -- where each was defined, what it
    /// may do in the vocabulary the check uses, and who holds it -- plus where
    /// roles are written across the whole tree. With no scope, only the
    /// latter, and the roles that hold everywhere.
    #[serde(rename = "role.list")]
    RoleList {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Write one role into a scope's own config: its `scope.roles`, or the
    /// top-level `roles:` for the instance root. `replace` says the role is
    /// already defined in that file and this replaces it; without it, a name
    /// the file already defines is refused rather than silently overwritten.
    /// The owner's alone: an agent that could rewrite a role definition would
    /// not be bounded by the one it has.
    #[serde(rename = "role.define")]
    RoleDefine {
        scope: String,
        name: String,
        role: RoleSpec,
        #[serde(default)]
        replace: bool,
    },
    /// Remove one role from a scope's own config. Refused while an agent still
    /// depends on that definition. The owner's alone, like `RoleDefine`.
    #[serde(rename = "role.delete")]
    RoleDelete { scope: String, name: String },
    /// Give a standing agent a role, or take the given one away and let the
    /// config decide again. The owner's to do, and nobody else's.
    #[serde(rename = "agent.role")]
    AgentRole {
        id: String,
        /// `None` clears an assignment rather than naming one.
        #[serde(default)]
        role: Option<String>,
    },
    /// Type at a standing agent's session.
    #[serde(rename = "agent.input")]
    AgentInput {
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        keys: Vec<String>,
        id: String,
    },
    /// A standing agent's own conversation, as a chat: what was said in it and
    /// what the agent did in between. The owner's alone, unlike its screen:
    /// this is all of a conversation, not the part that happens to be shown.
    #[serde(rename = "agent.chat")]
    AgentChat {
        id: String,
        /// The `version` the caller has; the messages come back only when
        /// there is a newer one.
        #[serde(default)]
        known: Option<String>,
        /// How many things said to go back, 40 unless given.
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Say one thing to a standing agent: the text and Enter, the way its
    /// runtime hands over a task. Refused while it is asking something on its
    /// screen, where Enter would be an answer.
    #[serde(rename = "agent.say")]
    AgentSay { id: String, text: String },
    #[serde(rename = "agent.output")]
    AgentOutput {
        id: String,
        #[serde(default)]
        lines: Option<u32>,
    },
    /// One frame of a standing agent's screen, for a viewer that wants the
    /// terminal rather than the transcript.
    #[serde(rename = "agent.screen")]
    AgentScreen { id: String },
    /// The same for a task run's session.
    #[serde(rename = "run.screen")]
    RunScreen { id: String },
    /// Type at a task run's session, for the same reason.
    #[serde(rename = "run.input")]
    RunInput {
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        keys: Vec<String>,
        id: String,
    },
    /// `#106`: answer a blocked run -- `run.input` narrowed to the one case
    /// the Line tab offers it for. Only into the run's own session,
    /// only while the run is `Blocked`, and never without a reason, which
    /// is journaled as an intervention together with who gave it. The text
    /// itself is typed, not journaled: a record is no place for whatever a
    /// person had to type to unblock an agent. The run's status is left
    /// alone -- whether the answer unblocked it is the agent's to report.
    #[serde(rename = "run.answer")]
    RunAnswer {
        id: String,
        text: String,
        reason: String,
    },
    /// Answer the question a task is waiting on, wherever it is now: typed
    /// into its run's session while that session is still open, otherwise
    /// handed to a new run that resumes the same conversation -- a session
    /// closed by the blocked timeout, or lost, no longer leaves the question
    /// unanswerable. Journaled with who answered and why; a person's text is
    /// not. Answered with a line saying which of the two happened.
    ///
    /// `picked` (`#463`) are the question's options that were picked, from 0,
    /// and then `text` is a note beside them, or empty. Checked against what
    /// the question waiting now offers; the agent reads the options' own
    /// texts. Neither is an answer only where picking none of them is one.
    /// `asked` is the question the caller was shown (`Exception::asked`): a
    /// pick under another one is refused, since its numbers mean nothing
    /// there.
    #[serde(rename = "task.answer")]
    TaskAnswer {
        id: String,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        picked: Vec<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// `#463`: make the answer a standing rule as well, written into the
        /// orchestrator's policy file (`Request::Rules`). The owner's alone.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        always: bool,
    },
    /// A reply, on `channel`, to the channel message `message` -- answering
    /// the question it carried (`daemon.escalation`) as `task.answer`
    /// would. Numbers pick from the options it offered, by fixed rules
    /// (`factory_process::choice::parse_reply`). `task_not_found` when that message
    /// carried no question, so the gateway takes the reply as any other
    /// message. The owner's gateway's alone.
    #[serde(rename = "escalation.reply")]
    EscalationReply {
        channel: String,
        message: i64,
        text: String,
    },
    /// A press of one of a sent question's buttons: answers `run`'s question
    /// with the text of its `option`. The owner's gateway's alone.
    #[serde(rename = "escalation.choose")]
    EscalationChoose {
        channel: String,
        run: String,
        option: usize,
        /// The message it was pressed under: a run may have asked twice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<i64>,
    },
    /// A press under a question that takes several answers (`#463`):
    /// `picked` are the options ticked after it. Without `send` the buttons
    /// of `message` are drawn again with those ticks, and nothing is
    /// answered; with it they are `run`'s answer. To draw them again `run` may
    /// be an owner message no run asked about. The owner's gateway's alone.
    #[serde(rename = "escalation.pick")]
    EscalationPick {
        channel: String,
        run: String,
        message: i64,
        #[serde(default)]
        picked: Vec<usize>,
        #[serde(default)]
        send: bool,
    },
    /// The orchestrator's decision on the question its decision task `id`
    /// was made for (`daemon.orchestrator`): answer it on the owner's
    /// behalf, or escalate it to the owner. Once per decision task. With
    /// `notifications.manager_first` (`#463`) a decision task may hold
    /// several owner messages, and any of them may be settled; then once per
    /// message, which the decision names.
    #[serde(rename = "decision.resolve")]
    DecisionResolve {
        id: String,
        decision: Decision,
    },
    #[serde(rename = "task.create")]
    TaskCreate(NewTask),
    /// What a standing agent says about the work it does in its own
    /// conversation (#476), or its harness about a turn of it. Answered for
    /// the session the token belongs to and for no other.
    #[serde(rename = "work")]
    Work(factory_process::direct::WorkAsk),
    /// What finished work like this proposes as an estimate (#476): for a task
    /// that exists, or for one about to be made in `scope` by `agent`.
    #[serde(rename = "estimate.propose")]
    EstimatePropose {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        category: Option<String>,
    },
    #[serde(rename = "task.get")]
    TaskGet { id: String },
    #[serde(rename = "task.list")]
    TaskList(TaskFilter),
    /// `reason` (`#106`) is why, in the asker's words. It is not part of the
    /// patch -- a store applies a patch, and a reason is not a property of
    /// the task -- and it is only written down where the edit already
    /// journals something: pausing or resuming a schedule.
    #[serde(rename = "task.update")]
    TaskUpdate {
        id: String,
        patch: TaskPatch,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    #[serde(rename = "task.delete")]
    TaskDelete { id: String },
    /// Journaled with who asked, and `reason` when there is one (`#106`).
    /// `continue_run` (`continue` on the wire -- a Rust keyword) is
    /// `factory task run --continue` (`#178`): resume the task's newest
    /// run's harness session rather than start a fresh one. Refused outright
    /// unless that newest run is terminal and ended on an infrastructure
    /// failure; from there, `Engine::dispatch` falls back to a fresh session
    /// -- journaled with the exact reason -- for anything that stops the
    /// resume itself from going through.
    #[serde(rename = "task.run")]
    TaskRun {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(
            default,
            rename = "continue",
            skip_serializing_if = "std::ops::Not::not"
        )]
        continue_run: bool,
        /// Deliberately bypass a waiting trigger, with a journaled reason.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        override_wait: bool,
    },
    /// Journaled with who asked, and `reason` when there is one (`#106`).
    #[serde(rename = "task.cancel")]
    TaskCancel {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// The run the caller means to cancel. When given, the cancel is
        /// refused unless it is still the task's active run -- so a person
        /// cancelling the attempt they were shown never ends a retry that
        /// started in the meantime.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<String>,
    },
    /// `#122`: close a task on purpose, with a reason -- `completed` makes
    /// it `Done`, `not_planned` and `duplicate` make it `Cancelled` -- and
    /// an optional note, journaled with who closed it. Works with no run at
    /// all, and on a task blocked by a failure; refused while a run is
    /// active (cancel it first) and on a task already closed (reopen it
    /// first). Needs `task.close` and reach over the task -- or, for an
    /// improvement task (`#365`), over every suggestion tasked into it.
    /// Reopening needs the same.
    #[serde(rename = "task.close")]
    TaskClose {
        id: String,
        reason: CloseReason,
        /// The task this one duplicates. Only with `duplicate`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duplicate_of: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// `#122`: put a closed task back to `Pending`, its close record gone.
    /// Journaled with who asked, and `reason` when there is one.
    #[serde(rename = "task.reopen")]
    TaskReopen {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// `#106`: pass over a scheduled task's next slot. `next_run_at` moves
    /// to the slot after it, and the skip is journaled with who asked and
    /// why -- as `slot_skipped`, never `schedule_skipped`, which is the
    /// scheduler's record of slots that passed *without* anyone deciding so.
    /// `slot`, when given, is the firing the caller means to skip (the
    /// `next_run_at` it read); the skip is refused if the schedule has moved
    /// on since, rather than landing on a firing nobody chose.
    #[serde(rename = "task.skip_next")]
    TaskSkipNext {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<chrono::DateTime<chrono::Utc>>,
    },
    #[serde(rename = "task.report")]
    TaskReport { id: String, report: TaskReport },
    #[serde(rename = "task.attach")]
    TaskAttach {
        id: String,
        token: String,
        kind: AttachmentKind,
        filename: String,
        bytes: Vec<u8>,
    },
    /// `#275`: file a suggestion -- friction or an improvement idea -- on
    /// this task's active run. Authenticated the same way `TaskReport` is,
    /// by the run token carried in `suggestion.token`, and needs no grant:
    /// see `access::needs`'s comment on this one non-read `Needs::Nothing`
    /// arm. Factory fills in run, task, scope, agent, harness, session and
    /// usage itself; the agent states only `suggestion`'s own fields.
    #[serde(rename = "task.suggest")]
    TaskSuggest {
        id: String,
        suggestion: SuggestionReport,
    },
    /// `#337`: send the owner a message, and files, through a declared
    /// channel (`factory notify <channel>`). The recipient is the channel's
    /// own, fixed in the instance root's config; nothing here can name one.
    /// From a run -- identified by its token, never by an id given here --
    /// only through the channel its task's `deliver` names, the owner's
    /// standing approval; anything else is refused and journaled on the run.
    /// The owner (no token) may send through any declared channel. `files`
    /// are absolute paths the daemon reads: for a run, inside its working
    /// directory. Journaled with the channel, sizes and hashes -- never the
    /// text or a file.
    #[serde(rename = "notify")]
    Notify {
        channel: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        /// `#338`, the owner's only: the inbound message this answers. It
        /// goes as a reply to it, and is never a repeat of an answer to
        /// another message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<i64>,
        /// `#338`, the owner's only: buttons under the message, whose
        /// presses come back through `channel.poll`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        buttons: Vec<factory_environment::channels::Button>,
    },
    /// `#463`: put a message for the owner into the outbox (`factory notify
    /// owner`), which sends it where and when `notifications:` says for its
    /// class. From a run only when its task's `deliver` is `owner`, and never
    /// as `urgent`. Text only. `key` names what it is about: a message with a
    /// key that is still waiting replaces the one before it.
    /// [`Request::Notify`] to the channel `owner` is the same without the two
    /// options.
    #[serde(rename = "notify.owner")]
    NotifyOwner {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<factory_process::owner_messages::Class>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
    },
    /// `#463`: the `notifications:` block in effect, what its routes come to
    /// with the defaults filled in, and the channels there are. The owner's
    /// alone, like the four below: what it holds is meant for nobody else.
    #[serde(rename = "notifications")]
    Notifications,
    /// Write the whole `notifications:` block into the instance root's own
    /// config and use it from the next send on; nothing else in the file
    /// moves. `null` takes it out; to leave it unsaid is refused, so that a
    /// request somebody forgot to finish does not switch the messages off.
    /// With `replaces`, the [`NotificationsView::version`] the writer began
    /// from, it is refused when somebody else has changed the block since.
    #[serde(rename = "notifications.set")]
    NotificationsSet {
        #[serde(deserialize_with = "said")]
        notifications: Option<factory_process::owner_messages::config::Notifications>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
    },
    /// What the next bundle of each class would say if it went now.
    #[serde(rename = "notifications.preview")]
    NotificationsPreview,
    /// Send a test as `class`, now: to the channel its route names, or to
    /// `channel`.
    #[serde(rename = "notifications.test")]
    NotificationsTest {
        class: factory_process::owner_messages::Class,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
    },
    /// How far a test came that a channel's bridge took into its queue:
    /// `delivery` is what [`NotificationsTested::delivery`] named.
    #[serde(rename = "notifications.tested")]
    NotificationsTested { delivery: String },
    /// The outbox: the owner's open messages, and with `open_only: false` the
    /// settled ones after them, without their words. With `show` the newest
    /// of those first, whether open or settled, `class` narrows them, and the
    /// answer says how many there are in all.
    #[serde(rename = "owner_messages")]
    OwnerMessages {
        #[serde(default)]
        open_only: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        show: Option<ShowMessages>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        class: Option<factory_process::owner_messages::Class>,
    },
    /// One of them, with everything that was sent of it.
    #[serde(rename = "owner_message")]
    OwnerMessage { id: String },
    /// `#463`: the owner's word on the owner message `id`, whole or its first
    /// characters. A run's question is answered as [`Request::TaskAnswer`]
    /// does. Anything else becomes one task for the orchestrator, which
    /// carries out what was decided, and nothing more is sent about it.
    /// `picked` are options the message offers, from 0. `always` makes it a
    /// standing rule as well. The owner's alone, like the two below.
    #[serde(rename = "owner_message.answer")]
    OwnerMessageAnswer {
        id: String,
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        picked: Vec<usize>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        always: bool,
    },
    /// `#463`: the owner's standing rules, as they stand in the
    /// orchestrator's policy file.
    #[serde(rename = "rules")]
    Rules,
    /// Take the standing rule `id` -- whole, or its first characters -- out
    /// of that file. Nothing else in it moves.
    #[serde(rename = "rule.withdraw")]
    RuleWithdraw { id: String },
    /// `#338`: one `getUpdates` for a channel's bot token -- what came in,
    /// sorted against its `inbound:` allowlist, with an allowed message's
    /// files saved. A bot token has exactly one consumer: the first to poll
    /// holds it, in this daemon and on the host, and any other is refused
    /// with who holds it. `offset` is the first update the caller has not
    /// handled. The owner's only; the daemon's own Telegram gateway is its
    /// caller.
    #[serde(rename = "channel.poll")]
    ChannelPoll {
        channel: String,
        consumer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wait: Option<u64>,
    },
    /// `#338`: journal what became of something that came in on a channel
    /// -- ignored, refused, a confirmation asked, given or declined -- on
    /// the channels' own line (`factory:channels`). The owner's only.
    #[serde(rename = "channel.record")]
    ChannelRecord {
        channel: String,
        record: InboundRecord,
    },
    /// `#463`: a channel's bridge (`factory bridge imessage`) is there, and
    /// asks what is next: the recipient, at most one message to send, and
    /// the ones whose arrival is still to be seen. `bridge` names the caller
    /// across its restarts; a channel has one, and any other is refused
    /// while that one calls. Calling again says that nothing is in hand any
    /// more. `problem` is what it cannot do at the moment. The owner's only,
    /// like the two below: it hands over what was written to the owner.
    #[serde(rename = "channel.claim")]
    ChannelClaim {
        channel: String,
        bridge: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        problem: Option<factory_kernel::BridgeProblem>,
    },
    /// `#463`: what became of a claimed message. `channel_id` is the id the
    /// app gave it, which a reply names; `error` is why it failed, and never
    /// quotes the message or its recipient.
    #[serde(rename = "channel.report")]
    ChannelReport {
        channel: String,
        id: String,
        state: factory_kernel::DeliveryState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// `#463`: the owner wrote `text` on a channel with a bridge, as the
    /// message `channel_id`, in reply to `in_reply_to` when it was one. Taken
    /// when it answers a message of Factory's -- the line that says so goes
    /// into the channel's queue -- and otherwise left alone: nothing is kept
    /// of it. The same message twice is taken once.
    #[serde(rename = "channel.reply")]
    ChannelReply {
        channel: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        in_reply_to: Option<String>,
        channel_id: String,
        /// When it was written, which may be long ago: a number on its own
        /// is an answer to what had been asked by then.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<chrono::DateTime<chrono::Utc>>,
        /// The newest message that went out before it in that conversation,
        /// Factory's or anybody else's. A number on its own approves
        /// something only when that one was about it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<String>,
    },
    /// `#339`: add, replace or remove one entry of this task's scope's
    /// memory -- its facts, or the owner profile -- from the task's active
    /// run. The scope is the task's, never named. Authenticated like
    /// `TaskReport`: the run token rides in `write.token`.
    #[serde(rename = "memory.write")]
    MemoryWrite { id: String, write: MemoryWrite },
    /// `#339`: a scope's memory and skills, as a run of it would be handed
    /// them now.
    #[serde(rename = "memory.show")]
    MemoryShow { scope: String },
    /// `#339`: this task's active run's better procedure for one of its
    /// scope's skills -- filed as a proposal, written, or refused, as the
    /// skill's `learn:` says. The run token rides in `submission.token`.
    #[serde(rename = "skill.submit")]
    SkillSubmit { id: String, submission: SkillSubmission },
    /// `#339`: every declared skill, in a scope's subtree when one is named.
    #[serde(rename = "skill.list")]
    Skills {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
    },
    /// `#339`: skill proposals, newest first; the Inbox asks for `open` ones.
    #[serde(rename = "skill.proposals")]
    SkillProposals {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<ProposalState>,
    },
    #[serde(rename = "skill.proposal")]
    SkillProposal { id: String },
    /// `#339`: apply an open proposal to its skill. The owner's to decide.
    #[serde(rename = "skill.accept")]
    SkillAccept { id: String },
    /// `#339`: turn an open proposal down, saying why. The owner's too.
    #[serde(rename = "skill.reject")]
    SkillReject { id: String, reason: String },
    /// `#339`: one curation pass now: archive every skill no run has been
    /// handed for `unused_weeks` (the configured number, else 12).
    #[serde(rename = "skill.curate")]
    SkillCurate {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unused_weeks: Option<u32>,
        #[serde(default)]
        dry_run: bool,
    },
    #[serde(rename = "skill.archived")]
    SkillArchives,
    /// `#339`: put the newest archive of a skill back where it was.
    #[serde(rename = "skill.restore")]
    SkillRestore {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
    },
    /// A harness's lifecycle hook saying the agent's turn ended. Its own
    /// request rather than a kind of `TaskReport`, so nothing can mistake the
    /// harness speaking for the agent reporting.
    #[serde(rename = "task.turn_ended")]
    TaskTurnEnded { id: String, turn: TurnEnded },
    #[serde(rename = "task.entries")]
    TaskEntries {
        id: String,
        #[serde(default)]
        limit: Option<u32>,
        /// Only the task's own entries, the ones that belong to no run
        /// (`TaskStore::task_own_entries`).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        task_only: bool,
    },
    /// Terminal output for the task's most recent run.
    #[serde(rename = "task.output")]
    TaskOutput {
        id: String,
        #[serde(default)]
        lines: Option<u32>,
    },
    #[serde(rename = "workflow.create")]
    WorkflowCreate(WorkflowDraft),
    #[serde(rename = "workflow.get")]
    WorkflowGet { id: String },
    #[serde(rename = "workflow.list")]
    WorkflowList {
        #[serde(default)]
        scope: Option<String>,
    },
    #[serde(rename = "workflow.update")]
    WorkflowUpdate { id: String, workflow: WorkflowDraft },
    #[serde(rename = "workflow.delete")]
    WorkflowDelete { id: String },
    #[serde(rename = "workflow.run")]
    WorkflowStart {
        id: String,
        /// The values its declared inputs are started with (`#140`).
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        inputs: std::collections::BTreeMap<String, String>,
    },
    #[serde(rename = "workflow_run.get")]
    WorkflowRunGet { id: String },
    #[serde(rename = "workflow_run.list")]
    WorkflowRunList {
        #[serde(default)]
        workflow_id: Option<String>,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        limit: Option<u32>,
    },
    #[serde(rename = "workflow_run.cancel")]
    WorkflowRunCancel { id: String },
    /// `#118`'s author-facing preview: the control plan a stored workflow,
    /// a task (as its implicit one-node workflow) or a bare scope and
    /// category is held to, and what a run of it would get injected.
    /// `category` overrides the one the workflow or task names.
    #[serde(rename = "workflow.lint")]
    WorkflowLint {
        #[serde(default)]
        workflow: Option<String>,
        #[serde(default)]
        task: Option<String>,
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        category: Option<String>,
    },
    /// Every attestation a run's required steps left behind (`#118`).
    #[serde(rename = "run.attestations")]
    RunAttestations { id: String },
    /// Append-only artifact provenance for this completed run (#158).
    #[serde(rename = "run.provenance")]
    RunProvenance { id: String },
    /// `#343`: publish a version of a page a scope declares (`scope.pages`).
    /// `scope` defaults to the caller's own; an agent publishes only its own
    /// scope's pages, the owner any scope's. `html` is the page, UTF-8;
    /// `data` is stored beside it and handed to the page with `postMessage`
    /// when it is shown. Journaled on the publishing run. Refused over the
    /// page's `max_bytes`, and when its markup loads something the page CSP
    /// would block -- never stored half broken.
    #[serde(rename = "page.publish")]
    PagePublish {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        html: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
    },
    /// `#343`: the pages a scope and every scope below it declare -- every
    /// scope's, with no `scope` -- each with its current and kept versions.
    /// The live `ScopePageFact`, read on every call.
    #[serde(rename = "pages")]
    Pages {
        #[serde(default)]
        scope: Option<String>,
    },
    /// One declared page, by its scope and name.
    #[serde(rename = "page.get")]
    PageGet { scope: String, name: String },
    /// A version's HTML or its data, for showing it -- the current version
    /// when `version` (a sha256, or a unique prefix of seven or more) is
    /// left out.
    #[serde(rename = "page.content")]
    PageContent {
        scope: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        #[serde(default)]
        part: PagePart,
    },
    /// Show an older kept version of a page again (`#343`). A file under
    /// `.factory/pages/`, so it holds across a restart.
    #[serde(rename = "page.rollback")]
    PageRollback {
        scope: String,
        name: String,
        version: String,
    },
    /// Person/functionary decisions for enforced approval and rework.
    #[serde(rename = "run.approve")]
    RunApprove { id: String, reason: String },
    #[serde(rename = "run.reject")]
    RunReject { id: String, reason: String },
    #[serde(rename = "run.rework")]
    RunRework { id: String },
    #[serde(rename = "run.list")]
    RunList {
        task_id: String,
        #[serde(default)]
        limit: Option<u32>,
    },
    #[serde(rename = "run.get")]
    RunGet { id: String },
    #[serde(rename = "run.entries")]
    RunEntries {
        id: String,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Terminal output for one run: live from its session while it is running,
    /// and the transcript kept at the end once it is not.
    #[serde(rename = "run.output")]
    RunOutput {
        id: String,
        #[serde(default)]
        lines: Option<u32>,
    },
    /// What every bay was doing over a window: the runs that held it, what is
    /// scheduled to hold it next, and what the runtime saw in between.
    #[serde(rename = "occupancy")]
    Occupancy {
        /// How far back to look. Defaults to the last twelve hours. The
        /// width of the window when only one of `from` and `to` is given,
        /// and ignored when both are.
        #[serde(default)]
        minutes: Option<u32>,
        /// An explicit window, for a chart that has been panned or zoomed
        /// away from the one that ends a little after now. Either side of
        /// now, or across it; its width is still clamped.
        #[serde(default)]
        from: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(default)]
        to: Option<chrono::DateTime<chrono::Utc>>,
    },
    /// The run history the dashboard's window, sparklines, throughput chart
    /// and production-year grid all read from one request -- not one per
    /// card. A run carries no scope of its own; narrowed by joining through
    /// its task, the way `Occupancy` above already does.
    #[serde(rename = "production")]
    Production {
        /// How far back the throughput window looks, in minutes. Defaults to
        /// fourteen days.
        #[serde(default)]
        minutes: Option<u32>,
        /// Hour, day or week. Defaults to day. Sent by the caller rather than
        /// inferred from `minutes`, so a view can ask for exactly the
        /// granularity it draws instead of being silently regrouped.
        #[serde(default)]
        bin: Option<ProductionBin>,
        #[serde(default)]
        scope: Option<String>,
    },
    /// How big each scope is on disk, for the site plan's hall sizes. Nothing
    /// else needs this, which is why it is its own request rather than a field
    /// every `agents` call would have to pay for.
    #[serde(rename = "site.footprint")]
    SiteFootprint,
    /// The L2 Environment page: where every declared agent's runs execute
    /// (Sandboxes), and the honest inventory of what an agent can already
    /// reach because it runs as the daemon's owner (Secrets). Read-only, like
    /// `RuntimeConnections` -- it reports on what is already true rather than
    /// changing anything.
    #[serde(rename = "environment")]
    Environment,
    /// Every agent session on this host, with whose it is (`#468`). `wait`
    /// stays until each session has said what it used, rather than answering
    /// with what is known now.
    #[serde(rename = "observe")]
    Observe {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        wait: bool,
    },
    /// What is enforced for every declared agent, and what happened (`#469`).
    #[serde(rename = "observe.access")]
    ObserveAccess {
        #[serde(default)]
        scope: Option<String>,
    },
    #[serde(rename = "dependencies")]
    Dependencies { scope: String },
    #[serde(rename = "dependencies.vex")]
    DependenciesVex { scope: String },
    /// The L1 Doctor dependency view: newest Factory build versus the
    /// installed binaries, derived from immutable scan evidence.
    #[serde(rename = "doctor")]
    Doctor,
    /// The L1 Infrastructure page: what everything runs on -- the host and
    /// the daemon on it, read live on every request, and the AI accounts the
    /// root config declares with the agents each one pays for. Read-only,
    /// like `Environment`, and it never reads a credential: a provider is
    /// only ever what the config says it is.
    #[serde(rename = "infrastructure")]
    Infrastructure,
    /// The L1 Mac tab (`#260`): the host's macOS power mode for AC and for
    /// battery, which modes the host offers, and whether Factory may change
    /// it -- found out without changing anything. Read-only; off macOS the
    /// answer is "not applicable", never an error.
    #[serde(rename = "host.power_mode")]
    HostPowerMode,
    /// Set the host's power mode for every power source (`pmset -a
    /// powermode 0|1|2`), through `sudo -n` and a sudoers rule scoped to
    /// exactly those three commands. `mode` is one of three closed values;
    /// nothing else deserializes, so no free string reaches a command.
    /// Journaled with who changed it, from what, to what. Needs
    /// `host.power` vocabulary, restricted to the owner even with a named grant.
    #[serde(rename = "host.power_mode.set")]
    HostPowerModeSet { mode: PowerMode },
    /// Read-only important-date metadata and native policy/CRA projections.
    #[serde(rename = "important-dates")]
    ImportantDates {
        #[serde(default)]
        scope: Option<String>,
    },
    /// The L1 Backup page (`#116`): the configured destination and schedule,
    /// every snapshot of this instance found there with how it was kept and
    /// verified, and the honest warnings those facts add up to. Read-only,
    /// like `Infrastructure`: listing a destination changes nothing.
    #[serde(rename = "backup")]
    Backup,
    /// Take a snapshot now -- the same one the schedule takes -- then apply
    /// retention. `backup.run`, checked against the root scope like
    /// `policy.attest`: the instance's state is company-wide, not one
    /// project's. Refused while another backup operation is running.
    #[serde(rename = "backup.run")]
    BackupRun,
    /// The Operations tab (`#185`): every environment the systems Factory
    /// builds are deployed to -- declared ones and any a deployment names --
    /// with its status, current release, SLA figures and DORA keys, the
    /// release catalogue and the deployment history. Read-only, computed on
    /// read from recorded samples and deployments. `scope` narrows it to
    /// that scope's subtree.
    #[serde(rename = "environments")]
    Environments {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Operations' Web analysis (`#431`): the visitor totals of the public
    /// sites the scope and everything below it declare a file for, read from
    /// those files on every call.
    #[serde(rename = "web_analysis")]
    WebAnalysis {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Owner-only: create and start a revision-frozen, policy-gated promotion
    /// workflow. Deployment still requires an explicit approval of its run.
    #[serde(rename = "environment.promote")]
    EnvironmentPromote(factory_infrastructure::environments::Promote),
    #[serde(rename = "environment.recover")]
    EnvironmentRecover(factory_infrastructure::environments::Recover),
    #[serde(rename = "environment.check")]
    EnvironmentCheck { environment: String },
    #[serde(rename = "environment.samples")]
    EnvironmentSamples(factory_infrastructure::environments::SampleQuery),
    #[serde(rename = "release.detail")]
    ReleaseDetail(factory_infrastructure::environments::ReleaseQuery),
    #[serde(rename = "dependency.document")]
    DependencyDocument { scope: String, id: String },
    /// A deployment has begun (`#185`). `deploy.record`, checked against
    /// the environment's scope. Answers the recorded `Deployment`, whose
    /// `id` the matching `deploy.finish` names.
    #[serde(rename = "deploy.start")]
    DeployStart(factory_infrastructure::environments::DeployStart),
    /// A deployment has ended. A success is only recorded as one once the
    /// environment's own checks pass, unless `verify: false` says to skip
    /// them. The same grant as `DeployStart`.
    #[serde(rename = "deploy.finish")]
    DeployFinish(factory_infrastructure::environments::DeployFinish),
    #[serde(rename = "deploy.mirror_plan")]
    DeployMirrorPlan { id: String },
    /// Explicit approval of the exact metadata/destination, not a background effect.
    #[serde(rename = "deploy.publish")]
    DeployPublish { id: String, approval: String },
    /// Put a release in the catalogue without deploying it. The same grant.
    #[serde(rename = "release.add")]
    ReleaseAdd(factory_infrastructure::environments::ReleaseAdd),
    /// Unpack a snapshot into a temporary directory and prove it would
    /// restore: every checksum in its manifest, `integrity_check` on the
    /// database copy, and every authored-content loader. `snapshot: None`
    /// is the newest. The same grant as `BackupRun` -- unless `identity` is
    /// `Some`, which decrypts an encrypted snapshot and is the owner's alone
    /// (`#152`): a role grant must never become "read this key file".
    /// Nothing in the destination or the instance is changed; the result is
    /// recorded (an encrypted snapshot given no identity is refused before
    /// anything is recorded -- see the daemon's `backup` module).
    #[serde(rename = "backup.verify")]
    BackupVerify {
        #[serde(default)]
        snapshot: Option<String>,
        /// A path to a file holding one native `AGE-SECRET-KEY-1…` identity
        /// (`#152`), read once by the daemon and never stored, logged or
        /// echoed back. Required to verify an encrypted snapshot; refused
        /// for a path inside the instance's own `.factory/`. The HTTP verify
        /// endpoint never accepts one.
        #[serde(default)]
        identity: Option<PathBuf>,
    },
    /// Verify and materialize a snapshot as a new instance root -- plaintext
    /// as v1 did, or encrypted with `identity` supplied (`#152`). The
    /// destination must not exist or must be empty; the daemon stages it
    /// beside that destination and renames only after every required check
    /// passes. CLI-only and owner-only: there is intentionally no grant or
    /// HTTP endpoint for restore.
    #[serde(rename = "backup.restore")]
    BackupRestore {
        snapshot: String,
        into: PathBuf,
        /// See `BackupVerify::identity`.
        #[serde(default)]
        identity: Option<PathBuf>,
    },
    /// The L5 Knowledge tab: an index of `<root>/.factory/knowledge/`,
    /// rebuilt from the files on every request. Read-only, like
    /// `Environment` -- see `knowledge::index`, which does the actual walk.
    ///
    /// Params are a `KnowledgeView`, or nothing for the whole vault. A newtype
    /// over an `Option` and not a struct variant, so that `{"op":"knowledge"}`
    /// without params still parses; an older CLI sends exactly that.
    #[serde(rename = "knowledge")]
    Knowledge(Option<KnowledgeView>),
    /// Search the vault through the instance's knowledge provider
    /// (`daemon.knowledge_provider`). Read-only and open to every agent,
    /// like `Knowledge`. Hits are page ids with a reason, never page text --
    /// see `adapter::KnowledgeProvider`. `limit` absent means
    /// `DEFAULT_SEARCH_LIMIT`, and the daemon caps it at `MAX_SEARCH_LIMIT`.
    #[serde(rename = "knowledge.search")]
    KnowledgeSearch {
        #[serde(default)]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    /// Bulk-copy a directory tree into the vault, preserving relative paths
    /// so `[[area/page]]` still resolves afterwards. The daemon does the
    /// copy -- the CLI and the daemon share a machine and a user, so the CLI
    /// sends the path rather than the bytes. Needs `Grant::KnowledgeWrite`.
    #[serde(rename = "knowledge.import")]
    KnowledgeImport {
        source: String,
        /// Copy into this scope's folder of the vault; `into` is then
        /// relative to it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default)]
        into: Option<String>,
        #[serde(default)]
        overwrite: bool,
    },
    /// Add one or more files by path, the same way, for `factory knowledge
    /// add`. Needs `Grant::KnowledgeWrite`.
    #[serde(rename = "knowledge.add")]
    KnowledgeAdd {
        sources: Vec<String>,
        /// See `KnowledgeImport::scope`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default)]
        into: Option<String>,
        #[serde(default)]
        overwrite: bool,
    },
    /// Write one file's bytes directly -- the UI's "Add documents" upload,
    /// which cannot name a path on the daemon's own disk the way a CLI
    /// invocation can. `PUT /api/knowledge/files?path=&overwrite=` is the
    /// only caller in practice. Needs `Grant::KnowledgeWrite`.
    #[serde(rename = "knowledge.write_file")]
    KnowledgeWriteFile {
        /// The vault-relative target, or relative to `scope`'s folder.
        path: String,
        /// See `KnowledgeImport::scope`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default)]
        overwrite: bool,
        bytes: Vec<u8>,
    },
    /// The L5 Benchmarks tab: one configuration per distinct harness, full
    /// `args`, and sandbox that a task could be dispatched with today,
    /// including the foreman `daemon.foreman` would synthesize. Nothing is
    /// run and nothing is scored -- see `benchmark::configurations`.
    #[serde(rename = "benchmarks")]
    Benchmarks,
    /// Every dataset, summarized. Read-only.
    #[serde(rename = "datasets")]
    Datasets,
    /// One dataset, in full -- every case.
    #[serde(rename = "dataset")]
    Dataset { name: String },
    /// `factory dataset create`. `dataset.edit`, checked against the root
    /// scope: each dataset is for one scope, but the files are the root's.
    #[serde(rename = "dataset.create")]
    DatasetCreate {
        name: String,
        #[serde(default)]
        description: Option<String>,
        /// The scope it is for. Left out, the request is refused.
        #[serde(default)]
        scope: Option<String>,
    },
    /// `factory dataset case add`.
    #[serde(rename = "dataset.add_cases")]
    DatasetAddCases {
        name: String,
        cases: Vec<factory_assurance::dataset::Case>,
    },
    /// `factory dataset import`. All or nothing: a bad case anywhere refuses
    /// the whole file, naming every line or row and field that is wrong.
    #[serde(rename = "dataset.import")]
    DatasetImport {
        name: String,
        /// `jsonl`, `json`, `yaml`, `yml`, or `csv`.
        format: String,
        content: String,
        #[serde(default)]
        replace: bool,
    },
    /// `factory dataset from-tasks`. Each task becomes one case; a generated
    /// case never carries a `gate`.
    #[serde(rename = "dataset.from_tasks")]
    DatasetFromTasks { name: String, task_ids: Vec<String> },
    #[serde(rename = "dataset.delete_case")]
    DatasetDeleteCase { name: String, id: String },
    #[serde(rename = "dataset.delete")]
    DatasetDelete { name: String },
    /// `factory bench run`. `bench.run`, checked against the root scope, the
    /// same as `dataset.edit`. Adds to the one bench run of the dataset's
    /// current revision, or creates it.
    #[serde(rename = "bench.run")]
    BenchRunStart {
        dataset: String,
        /// An agent name from each `--agent [<scope>/]<agent>`; only the
        /// trailing name is kept, since the agent that actually resolves in
        /// each case's own scope is what matters, not the scope a person
        /// happened to find it under in the roster.
        agents: Vec<String>,
        /// Judged attempts per case for each agent's configuration; only
        /// what is missing is started.
        #[serde(default)]
        attempts: Option<u32>,
        /// How many of this start's attempts run at once.
        #[serde(default)]
        concurrency: Option<u32>,
        /// A subset of the dataset's cases. Absent means every case.
        #[serde(default)]
        cases: Option<Vec<String>>,
        /// Free text kept with this start.
        #[serde(default)]
        note: Option<String>,
    },
    /// What `bench.run` would do with the same values: whether the version
    /// has a run already, and what each agent is missing. Read-only.
    #[serde(rename = "bench.plan")]
    BenchRunPlan {
        dataset: String,
        agents: Vec<String>,
        #[serde(default)]
        attempts: Option<u32>,
        #[serde(default)]
        cases: Option<Vec<String>>,
    },
    /// Every bench run, most recently updated first. Read-only.
    #[serde(rename = "bench.runs")]
    BenchRuns {
        #[serde(default)]
        dataset: Option<String>,
    },
    /// One bench run, with its attempts and the results aggregated from
    /// them. An id from before runs of one version were folded together
    /// leads to the version's run. Read-only.
    #[serde(rename = "bench.run_get")]
    BenchRunGet { id: String },
    /// `factory bench cancel`: everything still going, or only `agent`'s.
    #[serde(rename = "bench.cancel")]
    BenchRunCancel {
        id: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// `factory bench clean`. Owner-only: an explicit removal of the
    /// worktrees and branches of every agent that has finished in this run,
    /// or of `agent`. Refused for one still going.
    #[serde(rename = "bench.clean")]
    BenchRunClean {
        id: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// The L6 Policy tab: every applicable control's status for `scope` and
    /// every scope below it, rolled up per framework over that subtree, plus
    /// every `n/a`, finding and catalogue -- so nothing is silent. `scope:
    /// None` means the whole instance. Read-only, like `Knowledge` and
    /// `Datasets` -- evaluated fresh on every request from the catalogues on
    /// disk, the knowledge index, and the attestations store, never a status
    /// table kept in step (ADR 0004).
    #[serde(rename = "policy")]
    Policy {
        #[serde(default)]
        scope: Option<String>,
    },
    /// The CRA Art. 14 reporting clock (`#157`, phase 1): the 24-hour early
    /// warning and 72-hour notification deadlines for every exploited L2
    /// finding and confirmed L4 security report over `scope`'s subtree (the
    /// whole instance when `scope` is `None`) -- the same rollup
    /// `Request::Policy` itself uses. Computed fresh on every read, like
    /// `Policy` (ADR 0004: no status table). Read-only.
    #[serde(rename = "policy.clock")]
    PolicyClock {
        #[serde(default)]
        scope: Option<String>,
    },
    /// One control's full detail in `scope`, the scope that owns it (#390):
    /// its data as that scope's policy states it, its status there, and its
    /// whole attestation history at that scope. Read-only.
    #[serde(rename = "policy.control")]
    PolicyControl {
        control: factory_direction::policy::ControlRef,
        scope: String,
    },
    /// Record an attestation -- the one check kind a person satisfies by
    /// saying so (ADR 0004). `policy.attest`, checked against the root
    /// scope like `knowledge.write`: an attestation speaks for the company,
    /// not for one project, even when it is recorded for a nested scope's
    /// control. `expires_at` is absolute; a CLI that wants to accept `30d`
    /// or a bare date converts it before sending this (`#78`).
    #[serde(rename = "policy.attest")]
    PolicyAttest {
        control: factory_direction::policy::ControlRef,
        scope: String,
        /// A pointer to the evidence, not the evidence itself.
        evidence: String,
        #[serde(default)]
        note: Option<String>,
        expires_at: chrono::DateTime<chrono::Utc>,
        /// A submission against the CRA Art. 14 reporting clock (`#157`,
        /// phase 1) -- absent for an ordinary attestation. `policy_attest`
        /// refuses it against any control but `cra/art-14`, an item that
        /// does not exist or belongs to a scope other than the canonical
        /// `scope` above, an excluded item, or a deadline that already has
        /// a live (unwithdrawn) submission. Uses the same grant and
        /// root-scope reach as an ordinary attestation -- not a new door.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clock: Option<factory_direction::reporting_clock::ClockMark>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        corrective: Option<factory_direction::reporting_clock::CorrectiveMeasureMark>,
    },
    /// Withdraw a previously recorded attestation. Append-only like the rest
    /// of the store: this writes a new row that references `id`, and never
    /// touches the one it names. `policy.attest`, the same grant as
    /// recording one.
    #[serde(rename = "policy.withdraw")]
    PolicyWithdraw {
        id: String,
        #[serde(default)]
        reason: Option<String>,
    },
    /// Close a gap: create the task that carries `control`'s own
    /// `remediation:` guidance and its current missing evidence, in `scope`.
    /// `#83`. Needs `task.create` in `scope`, under exactly the same reach
    /// rule `Request::TaskCreate` itself needs (`access.rs` maps both to
    /// `Grant::TaskCreate` and checks `scope` against the caller's own the
    /// same way) -- this is not a second door into task creation, it is the
    /// same one. Refused, naming the existing task, when a non-terminal
    /// task labelled `policy=<framework>/<id>` is already open in `scope`;
    /// refused outright when the control is already `satisfied`, `attested`,
    /// or `n/a` there. Answered with `Payload::Task`, the same as
    /// `Request::TaskCreate` -- it is an ordinary task in every way but how
    /// it was asked for.
    #[serde(rename = "policy.remediate")]
    PolicyRemediate {
        control: factory_direction::policy::ControlRef,
        scope: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// A snapshot of `Request::Policy { scope }` for an auditor:
    /// `policy_export::PolicyExport`, rendered as `format` (`"md"` or
    /// `"json"`; anything else is refused). `#83`. Read-only, like `Policy`
    /// itself.
    #[serde(rename = "policy.export")]
    PolicyExport {
        #[serde(default)]
        scope: Option<String>,
        format: String,
    },
    /// Every template in `.factory/policies/templates/` -- the lists of
    /// possible controls a scope picks its policy from (#390). Read-only.
    #[serde(rename = "policy.templates")]
    PolicyTemplates,
    /// One template, and per scope -- `scope` alone, or every scope whose
    /// policy picks from it -- whether each control is selected, `n/a` or
    /// not selected (#390). Read-only.
    #[serde(rename = "policy.template")]
    PolicyTemplate {
        name: String,
        #[serde(default)]
        scope: Option<String>,
    },
    /// Every named metric, computed fresh (`factory-daemon`'s `metrics.rs`)
    /// -- lazy like a policy fact: only the ids actually asked are computed.
    /// `ids` empty and no `scope` means every non-parameterised metric plus
    /// whatever the loaded goals catalogue and policy catalogues imply (see
    /// `Engine::metrics`'s own doc comment). `ids` empty *with* a `scope` is
    /// the L5 Metrics tab's listing (`#333`): exactly the metrics that
    /// subtree is measured by -- applicable policy `metric` checks, bound
    /// quality measures, current key results when the scope is the
    /// instance root, and its own declared `reported.*` metrics -- each
    /// with its source and consumers in `Payload::Metrics::rows`.
    /// Read-only.
    #[serde(rename = "metrics")]
    Metrics {
        #[serde(default)]
        ids: Vec<factory_assurance::metrics::MetricId>,
        /// Only this scope and its descendants. Absent means the whole
        /// instance; definitions marked `instance_wide` ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        /// Override the run-backed metrics' established default intervals.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<factory_assurance::metrics::MetricsWindow>,
    },
    /// The dashboard's resolved layout for `scope` (`#159`, phase 4 of
    /// `#150`): the nearest `dashboard:` block down `Scope.path`, the
    /// instance root's own top-level `dashboard:`, or `None` for "use the
    /// built-in default" -- see `Config::dashboard_for_scope`. `scope`
    /// absent means the instance root itself. An unknown scope is refused
    /// (`FactoryError::NoSuchScope`), unlike `roles_for`'s tolerant fallback
    /// to the built-in roles for a scope that has since gone: a dashboard
    /// request names a place to show, and a place that resolves to nothing
    /// has no dashboard to show, rather than silently substituting the
    /// root's. Read-only.
    #[serde(rename = "dashboard")]
    Dashboard {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Save `scope`'s own dashboard layout whole (`#160`, phase 5 of `#150`):
    /// the instance root's own configured scope writes its top-level
    /// `dashboard:`, any other scope writes `scope.dashboard` in its own
    /// config -- the same split `Request::RoleDefine` makes for a role
    /// layer, and `scope` is required for the same reason: naming which
    /// scope's own block this is, not a fallback to the caller's. Refused
    /// (`FactoryError::BadRequest`) when `tiles` is empty, names an unknown
    /// metric, or is otherwise invalid -- `Config::validate` checked whole,
    /// the same gate every other write here passes through before a byte is
    /// written. Answered with the resolved `Payload::Dashboard { tiles,
    /// source }` for `scope`, same as `Request::Dashboard` would answer
    /// right after. Needs `dashboard.edit` in `scope`.
    #[serde(rename = "dashboard.set")]
    DashboardSet {
        scope: String,
        tiles: Vec<factory_composition::dashboard::Tile>,
    },
    /// Remove `scope`'s own `dashboard:` block and reveal whatever it was
    /// overriding -- the nearest ancestor's layout, or the built-in default.
    /// Refused when `scope` writes no block of its own to remove. Answered
    /// like `Request::DashboardSet`. Needs `dashboard.edit` in `scope`.
    #[serde(rename = "dashboard.reset")]
    DashboardReset { scope: String },
    /// Set a declared secret's metadata -- `expires`, `renew` and `note`,
    /// replaced whole; a field left out is removed -- in the instance
    /// root's `secrets:` (`#244`). The only write to the catalogue, and it
    /// never carries, writes, reads back or returns a value: the entry's
    /// `source` is never touched. Journaled with who changed what.
    /// Answered with `Payload::Secret`. Needs `secrets.edit`.
    #[serde(rename = "secret.set")]
    SecretSet {
        name: String,
        #[serde(default)]
        metadata: factory_environment::secrets::SecretMetadata,
    },
    /// The L6 Goals tab: vision, mission, the north star and its inputs,
    /// every cycle's own summary, the asked-for (or current) cycle's full
    /// graded report, and the roadmap -- narrowed to `scope` (and its
    /// descendants) when given, the whole instance otherwise. Read-only,
    /// evaluated fresh from `.factory/goals/` on every call, like `Policy`.
    #[serde(rename = "goals")]
    Goals {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        cycle: Option<String>,
    },
    /// Record a check-in against a manual key result -- the one way a
    /// manual key result's value ever moves, the same append-only pattern
    /// `PolicyAttest` writes attestations with. `goals.checkin`, checked
    /// against the root scope for the same reason `policy.attest` is: a
    /// check-in speaks for the company's own goals. Refused when `kr` names
    /// no key result in any loaded cycle, or one that is not `manual: true`
    /// -- a computed key result cannot be checked in -- or when
    /// `confidence` is outside `0..=10` or `value` is not finite.
    #[serde(rename = "goals.checkin")]
    GoalsCheckIn {
        kr: factory_direction::goals::KrRef,
        value: f64,
        confidence: u8,
        #[serde(default)]
        note: Option<String>,
    },
    /// `#100`: the L6 Scenarios tab. Every scenario at
    /// `<root>/.factory/scenarios/`, played out against the exact policy
    /// evaluator, a seeded Monte Carlo forecast, the driver tree and
    /// signposts -- alongside the baseline they are all compared against.
    /// `scope: None` means the whole instance, the same "roll up the
    /// subtree" rule `Request::Policy`/`Request::Goals` already follow.
    /// Read-only, evaluated fresh on every call: a scenario file never
    /// changes the real config (`ScenariosReport`'s own doc comment).
    #[serde(rename = "scenarios")]
    Scenarios {
        #[serde(default)]
        scope: Option<String>,
    },
    /// L5 signpost observations, read directly by the Dashboard.
    #[serde(rename = "signposts")]
    Signposts,
    /// Turn a chosen scenario into real work: one task per newly-open
    /// control in `scope`'s own slice of that scenario's policy delta,
    /// through the exact path `Request::TaskCreate`/`Request::PolicyRemediate`
    /// themselves use. `#100`. An explicit owner/agent action -- a scenario
    /// itself never writes anything (design §8, the same guardrail
    /// `Request::PolicyRemediate` already answers to). Needs `task.create`
    /// in `scope`, the same reach rule `Request::TaskCreate` is checked
    /// against (`access.rs` maps both to `Grant::TaskCreate`, no wildcard).
    #[serde(rename = "scenario.promote")]
    ScenarioPromote {
        scenario: String,
        scope: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// Recompute a scenario's driver outcomes, tornado and forecast with
    /// slider overrides applied server-side -- pure and read-only, `#100`,
    /// for the UI's driver panel to call on every slider change (debounced
    /// client-side). `scenario: None` starts from the built-in baseline
    /// drivers alone, with no policy, goal or signpost context layered on
    /// top -- a bare what-if over the driver tree. `drivers` uses the same
    /// override syntax a scenario file's own `drivers:` map does (`×2`,
    /// `+20%`, `+5`, `=0.9`) and is layered over the named scenario's own
    /// `drivers:` overrides, last write wins -- see
    /// `ScenarioWhatIfResult`'s own doc comment for exactly how.
    #[serde(rename = "scenario.whatif")]
    ScenarioWhatIf {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        scenario: Option<String>,
        #[serde(default)]
        drivers: std::collections::BTreeMap<factory_direction::scenario::DriverId, String>,
    },
    /// `#107`: the L6 Quality attributes tab. Every scope's merged utility
    /// tree (`.factory/quality/` profiles bound by the root's `quality:` and
    /// each scope's `scope.quality`), every scenario judged against the
    /// same metric registry Goals reads and the same policy evidence the
    /// Policy tab gathers. `scope: None` is the whole instance; a scope
    /// narrows to it and its descendants, the "roll up the subtree" rule
    /// `Request::Policy` follows. Read-only, evaluated fresh on every call.
    #[serde(rename = "quality")]
    Quality {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Create the task that closes one quality scenario's gap in `scope`,
    /// labelled `quality=<scope>/<attribute>/<scenario>` -- the same door
    /// `Request::PolicyRemediate` opens, through `Engine::create`, needing
    /// `task.create` in `scope` under the same reach rule. Refused when the
    /// scenario is already `met`, or a `draft` (with no measure there is no
    /// gap to close, only a measure to write). When a non-terminal task
    /// with that label is already open in `scope`, answers *that* task,
    /// `created: false`, and creates nothing (`#98`).
    #[serde(rename = "quality.remediate")]
    QualityRemediate {
        scope: String,
        /// The attribute id, `characteristic[.sub-characteristic]`.
        attribute: String,
        scenario: String,
        #[serde(default)]
        agent: Option<String>,
    },
    /// `#275`: the L5 Improvement Suggestions tab and `factory suggestion
    /// list`. Every filed suggestion matching the filters, newest first,
    /// plus the same set folded by target -- `scope: None` is the whole
    /// instance, a scope narrows to it and its descendants, the same
    /// subtree rule `Request::Quality` follows. Read-only, computed fresh.
    #[serde(rename = "suggestions")]
    Suggestions {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        kind: Option<SuggestionKind>,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        state: Option<SuggestionState>,
    },
    /// One suggestion by id.
    #[serde(rename = "suggestion.get")]
    SuggestionGet { id: String },
    /// Create the improvement task that answers one suggestion, or a whole
    /// target group -- the only way a suggestion becomes work
    /// (`AGENTS.md`'s "Factory never creates a task from a suggestion on
    /// its own"). Needs `task.create`, the same door `Request::
    /// QualityRemediate` and `Request::PolicyRemediate` open, checked
    /// against the scope the suggestion(s) were filed from -- never the
    /// root scope the task actually lands in, which is the improver's, not
    /// the caller's to hold a grant over. Refused, naming it, when the
    /// instance declares no improvement agent (`daemon.improvement_agent`)
    /// or that agent is not in the root scope's roster -- never silently
    /// assigned to whichever agent complained.
    #[serde(rename = "suggestion.task")]
    SuggestionTask {
        /// One suggestion, or every id in a group -- `SuggestionGroup::ids`.
        ids: Vec<String>,
    },
    /// Dismiss a suggestion with a reason. Refused once it is already
    /// `dismissed` or `done`.
    #[serde(rename = "suggestion.dismiss")]
    SuggestionDismiss { id: String, reason: String },
    /// Mark a suggestion done. Refused once it is already `dismissed` or
    /// `done`.
    #[serde(rename = "suggestion.done")]
    SuggestionDone { id: String },
    /// Ask the agent that filed a suggestion a follow-up question
    /// (`#275`'s "Ask the agent", building on session resumption, `#178`):
    /// Factory starts a continuation run of the originating task that
    /// resumes its recorded session with the question, the same way
    /// `factory task run --continue` would, and the answer is recorded on
    /// the suggestion once that run reports. Refused -- never silently
    /// falling back to a fresh session -- when the task has a run in
    /// progress, or the harness cannot resume (no session was recorded, the
    /// adapter declares no resume, or the previous session is not confirmed
    /// gone).
    #[serde(rename = "suggestion.ask")]
    SuggestionAsk { id: String, question: String },
    /// `#106`: the L4 Line tab and `factory stats` -- what needs a
    /// human now, where work is stuck, and how the line has been running
    /// over `window`. A read projection over tasks, runs, standing agents
    /// and the journal, computed fresh on every call like
    /// `Request::Production` (`factory_core::operations`). `scope: None` is
    /// every scope; a scope means its whole subtree, resolved by
    /// `Scope.path` like the policy and scenario reports -- unlike
    /// production.rs, which matches a scope by its own name only.
    #[serde(rename = "operations")]
    Operations {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default)]
        window: factory_composition::operations::HealthWindow,
        /// Include the charts' per-step and per-run detail
        /// (`Health::days`, `Health::finished_runs`). The Line tab
        /// asks for it; the Inbox and `factory stats` do not.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        detail: bool,
    },
    /// `#119`: hand work in through the intake gate instead of straight
    /// onto the line. Creates a task in `TaskStatus::Intake` with its
    /// `Intake` record -- no run, and none until it is released. Needs
    /// `intake.add` in the target scope (`#172`; `task.create` before it).
    /// An agent's request is recorded as source `agent`, whatever it says.
    #[serde(rename = "intake.add")]
    IntakeAdd(factory_process::intake::NewIntake),
    /// The Intake view and `factory intake list`: every intake item in the
    /// four columns, computed fresh (`factory_core::intake::board`). A scope
    /// means its whole subtree, as for `Operations`.
    #[serde(rename = "intake.board")]
    IntakeBoard {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Start the triage node on an item: a task in the item's scope whose
    /// instructions are the generalised `ir:triage`, dispatched at once, that
    /// answers with `IntakeAssess`. Needs `intake.triage` and reach over the
    /// item (`#172`; `task.create` before it). Refused if the named `agent`
    /// -- or the scope's default, when none is named -- holds a role that
    /// may not `task.report`: a triage run that could never report its own
    /// result would start and stay stuck.
    #[serde(rename = "intake.triage")]
    IntakeTriage {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// Record an assessment on an item. With `decide`, also apply what the
    /// rules give -- ready or needs-info, never wontfix. Needs `intake.assess`
    /// and reach over the item -- or to be the run of the item's own triage
    /// task (`#172`; `task.edit` before it).
    #[serde(rename = "intake.assess")]
    IntakeAssess {
        id: String,
        assessment: factory_process::intake::Assessment,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        decide: bool,
    },
    /// Decide an item: release it, send it back, or close it. Needs
    /// `intake.decide` and the same reach as `IntakeAssess` (`#172`;
    /// `task.edit` before it). Releasing ready with `run: true` also needs
    /// `task.run`, exactly as a workflow-routed release already does.
    #[serde(rename = "intake.decide")]
    IntakeDecide {
        id: String,
        decision: factory_process::intake::Decision,
    },
    /// Add information to an item that is still in intake -- the answer to a
    /// needs-info, which puts it back in `received`. Needs `intake.info` with
    /// reach over the item, or to be the one who handed it in (`#172`;
    /// `task.create` before it).
    #[serde(rename = "intake.info")]
    IntakeInfo { id: String, text: String },
    /// Flag an item still in intake as a possible security report
    /// (`#170`) -- from anyone who could assess it: flagging only adds
    /// scrutiny. Needs `intake.assess` with the same reach `IntakeAssess`
    /// checks. Refused once the item already carries a flag of any kind.
    #[serde(rename = "intake.flag_security")]
    IntakeFlagSecurity { id: String, reason: String },
    /// A person confirms or dismisses a possible security report -- the one
    /// decision an agent never makes, whatever role it holds (`Needs::Owner`).
    /// Confirming needs no evidence; dismissing does, or it is refused.
    /// Journaled as `intake_security_confirmed`/`intake_security_dismissed`.
    #[serde(rename = "intake.security")]
    IntakeSecurity {
        id: String,
        verdict: factory_process::intake::SecurityVerdict,
        #[serde(default)]
        evidence: String,
    },
    /// Every confirmed security report over `scope`'s subtree (every scope,
    /// absent) -- `Engine::confirmed_security_reports`, read live off the
    /// store, including an item that has since left intake. The L4 fact the
    /// CRA reporting clock (`#157`, phase 2) will read; a plain read, needing
    /// nothing, like `IntakeBoard`.
    #[serde(rename = "intake.security_reports")]
    IntakeSecurityReports {
        #[serde(default)]
        scope: Option<String>,
    },
    /// Approve and post a decided GitHub item's triage comment and labels to
    /// the issue it came from (`#171`). The daemon never does this on its
    /// own -- a decision only records `awaiting_approval`; this request is
    /// the approval. Needs `intake.publish`, named exactly: never a
    /// wildcard, never in `foreman` or `triager`. Refused for anything not
    /// sourced from GitHub, for an item with no decision or no assessment to
    /// publish, and for one carrying a possible or confirmed security
    /// report -- posting triage details publicly would disclose it.
    #[serde(rename = "intake.publish")]
    IntakePublish { id: String },
    /// One task's usage and cost: every run's, and their sum (#117).
    /// Read-only, derived from what the runs already carry.
    #[serde(rename = "task.usage")]
    TaskUsage { id: String },
    /// One run's usage snapshots as taken -- dispatch, each turn end, run
    /// end -- answered or not. The record behind `Run::usage`.
    #[serde(rename = "run.usage")]
    RunUsage { id: String },
    /// Usage and cost summed over the runs that started in `[from, to)`,
    /// grouped (#117). `from` defaults to thirty days before `to`, `to` to
    /// now; `scope` narrows to that scope and its descendants, `direct` to what
    /// permanent agents did as tasks of their own (#476).
    #[serde(rename = "costs")]
    Costs {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        direct: bool,
        #[serde(default)]
        group_by: factory_process::usage::CostGroupBy,
        #[serde(default)]
        from: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(default)]
        to: Option<chrono::DateTime<chrono::Utc>>,
        #[serde(default)]
        scope: Option<String>,
    },
    /// L6 authored monthly scope limits and the single L4 spend read.
    /// UTC calendar month, with explicit unknown/partial amounts.
    #[serde(rename = "budget")]
    Budget {
        #[serde(default)]
        scope: Option<String>,
        #[serde(default = "factory_direction::budget::default_group_by")]
        group_by: factory_process::usage::CostGroupBy,
    },
    /// `#471`: let work go on for the rest of the UTC month although a budget
    /// that holds has reached its limit: one `task`, or the whole budget of one
    /// `scope`. Exactly one of the two. The owner's only, and recorded.
    #[serde(rename = "budget.release")]
    BudgetRelease {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Turn this connection into an event stream. Only the socket interface
    /// answers this; HTTP uses its WebSocket instead.
    #[serde(rename = "subscribe")]
    Subscribe,
    /// Whether the web interface has a password, since when, and how many
    /// logins are open. The owner's alone, like the two below.
    #[serde(rename = "login.status")]
    LoginStatus,
    /// Set the one password of the web interface, or replace it, which ends
    /// every login. Over the control socket only: the http interface refuses
    /// it even from a logged-in browser, so whoever finds one open cannot
    /// lock the owner out. Journaled without the password.
    #[serde(rename = "login.set_password")]
    LoginSetPassword { password: Password },
    /// End every login of the web interface; the password stays.
    #[serde(rename = "login.logout_everywhere")]
    LogoutEverywhere,
}

/// The web interface's password on its way to the daemon. It prints as
/// nothing: a request can be logged whole without it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    /// The shortest one the daemon takes, in characters.
    pub const MIN_CHARS: usize = 12;
    /// The longest, in bytes: hashing is slow on purpose, and nobody's
    /// password manager makes one this long.
    pub const MAX_BYTES: usize = 1024;

    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    /// The password itself, for the one place that hashes it.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    /// Why this cannot be a new password, if it cannot.
    pub fn refusal(&self) -> Option<String> {
        if self.0.chars().count() < Self::MIN_CHARS {
            return Some(format!("the password needs at least {} characters", Self::MIN_CHARS));
        }
        (self.0.len() > Self::MAX_BYTES).then(|| format!("the password is longer than {} bytes", Self::MAX_BYTES))
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(hidden)")
    }
}

/// `Request::LoginStatus`: the state of the web interface's login.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginReport {
    pub password_set: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password_changed_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Logins that are open now, over every browser.
    pub sessions: usize,
    /// When the login that asked ends unless it is used again. Only the http
    /// interface knows which one that is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The login file is there and cannot be read, and why: nobody can log
    /// in until a new password is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreadable: Option<String>,
}

/// The level that serves a request: the routing table the six level routers
/// (#193 phase 6) are built from.
///
/// `Router` is for requests no level owns. A request that is a page composing
/// several levels is filed under the level whose state it mostly reads; whether
/// such a module is a page or a service is decided module by module (D5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RouteLevel {
    L1,
    L2,
    L3,
    L4,
    L5,
    L6,
    Router,
}

impl Request {
    /// Which level serves this request. Exhaustive on purpose, with no wildcard
    /// arm: a new `Request` variant does not compile until it is placed.
    pub fn level(&self) -> RouteLevel {
        use RouteLevel::*;
        match self {
            // L1
            Request::Doctor |
            Request::Infrastructure |
            Request::HostPowerMode |
            Request::HostPowerModeSet { .. } |
            Request::ImportantDates { .. } |
            Request::Backup |
            Request::BackupRun |
            Request::Environments { .. } |
            Request::WebAnalysis { .. } |
            Request::EnvironmentPromote(..) |
            Request::EnvironmentRecover(..) |
            Request::EnvironmentCheck { .. } |
            Request::EnvironmentSamples(..) |
            Request::ReleaseDetail(..) |
            Request::DeployStart(..) |
            Request::DeployFinish(..) |
            Request::DeployMirrorPlan { .. } |
            Request::DeployPublish { .. } |
            Request::ReleaseAdd(..) |
            Request::BackupVerify { .. } |
            Request::BackupRestore { .. } => L1,
            // L2
            Request::TaskAttach { .. } |
            Request::Environment |
            Request::Observe { .. } |
            Request::ObserveAccess { .. } |
            Request::Dependencies { .. } |
            Request::DependenciesVex { .. } |
            Request::DependencyDocument { .. } |
            Request::ChannelPoll { .. } |
            Request::ChannelClaim { .. } |
            Request::ChannelReport { .. } |
            Request::SecretSet { .. } => L2,
            // L3
            Request::RuntimeConnections |
            Request::Agents |
            Request::AgentStart { .. } |
            Request::AgentConfigure { .. } |
            Request::AgentDelete { .. } |
            Request::AgentStop { .. } |
            Request::AgentStopCheck { .. } |
            Request::AgentAttach { .. } |
            Request::AgentRestart { .. } |
            Request::AgentHarness { .. } |
            Request::HarnessModels { .. } |
            Request::AgentScale { .. } |
            Request::AgentMaxSessions { .. } |
            Request::RoleList { .. } |
            Request::RoleDefine { .. } |
            Request::RoleDelete { .. } |
            Request::AgentRole { .. } |
            Request::AgentInput { .. } |
            Request::AgentChat { .. } |
            Request::AgentSay { .. } |
            Request::AgentOutput { .. } |
            Request::AgentScreen { .. } |
            Request::MemoryShow { .. } |
            Request::Skills { .. } |
            Request::SkillProposals { .. } |
            Request::SkillProposal { .. } |
            Request::SkillCurate { .. } |
            Request::SkillArchives |
            Request::SkillRestore { .. } => L3,
            // L4
            Request::RunScreen { .. } |
            Request::RunInput { .. } |
            Request::RunAnswer { .. } |
            Request::TaskAnswer { .. } |
            Request::EscalationReply { .. } |
            Request::EscalationChoose { .. } |
            Request::EscalationPick { .. } |
            Request::DecisionResolve { .. } |
            Request::TaskCreate(..) |
            Request::EstimatePropose { .. } |
            Request::Work(..) |
            Request::TaskGet { .. } |
            Request::TaskList(..) |
            Request::TaskUpdate { .. } |
            Request::TaskDelete { .. } |
            Request::TaskRun { .. } |
            Request::TaskCancel { .. } |
            Request::TaskClose { .. } |
            Request::TaskReopen { .. } |
            Request::TaskSkipNext { .. } |
            Request::TaskReport { .. } |
            Request::Notify { .. } |
            Request::NotifyOwner { .. } |
            Request::Notifications |
            Request::NotificationsSet { .. } |
            Request::NotificationsPreview |
            Request::NotificationsTest { .. } |
            Request::NotificationsTested { .. } |
            Request::OwnerMessages { .. } |
            Request::OwnerMessage { .. } |
            Request::OwnerMessageAnswer { .. } |
            Request::Rules |
            Request::RuleWithdraw { .. } |
            Request::BudgetRelease { .. } |
            Request::ChannelRecord { .. } |
            Request::ChannelReply { .. } |
            Request::MemoryWrite { .. } |
            Request::SkillSubmit { .. } |
            Request::SkillAccept { .. } |
            Request::SkillReject { .. } |
            Request::TaskTurnEnded { .. } |
            Request::TaskEntries { .. } |
            Request::TaskOutput { .. } |
            Request::WorkflowCreate(..) |
            Request::WorkflowGet { .. } |
            Request::WorkflowList { .. } |
            Request::WorkflowUpdate { .. } |
            Request::WorkflowDelete { .. } |
            Request::WorkflowStart { .. } |
            Request::WorkflowRunGet { .. } |
            Request::WorkflowRunList { .. } |
            Request::WorkflowRunCancel { .. } |
            Request::WorkflowLint { .. } |
            Request::RunAttestations { .. } |
            Request::RunProvenance { .. } |
            Request::PagePublish { .. } |
            Request::Pages { .. } |
            Request::PageGet { .. } |
            Request::PageContent { .. } |
            Request::PageRollback { .. } |
            Request::RunApprove { .. } |
            Request::RunReject { .. } |
            Request::RunRework { .. } |
            Request::RunList { .. } |
            Request::RunGet { .. } |
            Request::RunEntries { .. } |
            Request::RunOutput { .. } |
            Request::Occupancy { .. } |
            Request::Production { .. } |
            Request::SiteFootprint |
            Request::Operations { .. } |
            Request::IntakeAdd(..) |
            Request::IntakeBoard { .. } |
            Request::IntakeTriage { .. } |
            Request::IntakeAssess { .. } |
            Request::IntakeDecide { .. } |
            Request::IntakeInfo { .. } |
            Request::IntakeFlagSecurity { .. } |
            Request::IntakeSecurity { .. } |
            Request::IntakeSecurityReports { .. } |
            Request::IntakePublish { .. } |
            Request::TaskUsage { .. } |
            Request::RunUsage { .. } |
            Request::AgentRename { .. } |
            Request::Costs { .. } => L4,
            // L5
            Request::TaskSuggest { .. }
            | Request::Knowledge(_)
            | Request::KnowledgeSearch { .. }
            | Request::KnowledgeImport { .. }
            | Request::KnowledgeAdd { .. }
            | Request::KnowledgeWriteFile { .. }
            | Request::Benchmarks
            | Request::Datasets
            | Request::Dataset { .. }
            | Request::DatasetCreate { .. }
            | Request::DatasetAddCases { .. }
            | Request::DatasetImport { .. }
            | Request::DatasetFromTasks { .. }
            | Request::DatasetDeleteCase { .. }
            | Request::DatasetDelete { .. }
            | Request::BenchRunStart { .. }
            | Request::BenchRuns { .. }
            | Request::BenchRunGet { .. }
            | Request::BenchRunCancel { .. }
            | Request::BenchRunClean { .. }
            | Request::BenchRunPlan { .. }
            | Request::Metrics { .. }
            | Request::Signposts
            | Request::Quality { .. }
            | Request::QualityRemediate { .. }
            | Request::Suggestions { .. }
            | Request::SuggestionGet { .. }
            | Request::SuggestionTask { .. }
            | Request::SuggestionDismiss { .. }
            | Request::SuggestionDone { .. }
            | Request::SuggestionAsk { .. } => L5,
            // L6
            Request::Policy { .. } |
            Request::PolicyClock { .. } |
            Request::PolicyControl { .. } |
            Request::PolicyAttest { .. } |
            Request::PolicyWithdraw { .. } |
            Request::PolicyRemediate { .. } |
            Request::PolicyExport { .. } |
            Request::PolicyTemplates |
            Request::PolicyTemplate { .. } |
            Request::Dashboard { .. } |
            Request::DashboardSet { .. } |
            Request::DashboardReset { .. } |
            Request::Goals { .. } |
            Request::GoalsCheckIn { .. } |
            Request::Scenarios { .. } |
            Request::ScenarioPromote { .. } |
            Request::ScenarioWhatIf { .. } |
            Request::Budget { .. } => L6,
            // Router
            Request::Status |
            Request::Adapters |
            Request::LoginStatus |
            Request::LoginSetPassword { .. } |
            Request::LogoutEverywhere |
            Request::Subscribe => Router,
        }
    }
}

/// Which half of a page version `Request::PageContent` reads (`#343`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PagePart {
    #[default]
    Html,
    Data,
}

/// One page version's content: the HTML, or the `--data` JSON handed to it
/// with `postMessage` -- whichever `PagePart` asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageContentBody {
    pub scope: String,
    pub name: String,
    pub version: factory_kernel::PageVersionFact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// Struct variants throughout: an internally tagged enum can only carry a map,
/// and a `Tasks(Vec<Task>)` newtype would fail at serialization time rather
/// than at compile time.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Payload {
    /// The answer to every `login.*` request.
    Login {
        login: LoginReport,
    },
    RunProvenance {
        records: Vec<factory_kernel::ArtifactProvenance>,
    },
    /// `#343`: what `Request::PagePublish` stored.
    PageVersion {
        scope: String,
        name: String,
        version: factory_kernel::PageVersionFact,
    },
    /// `#343`: `Request::Pages`.
    Pages {
        pages: Vec<factory_kernel::ScopePageFact>,
    },
    /// `#343`: `Request::PageGet` and `Request::PageRollback`.
    Page {
        page: factory_kernel::ScopePageFact,
    },
    /// `#343`: `Request::PageContent`.
    PageContent {
        content: PageContentBody,
    },
    Ok,
    Status {
        status: StatusInfo,
    },
    Adapters {
        adapters: Vec<AdapterEntry>,
    },
    RuntimeConnections {
        runtimes: Vec<RuntimeConnectionView>,
    },
    Task {
        task: Task,
    },
    Tasks {
        tasks: Vec<Task>,
    },
    EstimateProposal {
        proposal: factory_process::estimates::EstimateProposal,
    },
    Work {
        work: factory_process::direct::WorkAnswer,
    },
    Workflow {
        workflow: WorkflowDefinition,
    },
    Workflows {
        workflows: Vec<WorkflowDefinition>,
    },
    WorkflowRun {
        run: WorkflowRun,
    },
    WorkflowRuns {
        runs: Vec<WorkflowRun>,
    },
    WorkflowLint {
        lint: WorkflowLint,
    },
    Attestations {
        attestations: Vec<factory_process::control_plan::StepAttestation>,
    },
    Run {
        run: Run,
    },
    Runs {
        runs: Vec<Run>,
    },
    Agent {
        agent: AgentSession,
    },
    /// What a scale did (`#329`).
    Scaled {
        scale: ScaleReport,
    },
    /// An agent's `max_sessions` before and now.
    MaxSessions {
        limit: MaxSessionsReport,
    },
    /// What a rename did (`#351`).
    Renamed {
        rename: RenameReport,
    },
    /// What stopping one instance would cost (`#330`).
    StopCheck {
        check: StopCheck,
    },
    /// Where `factory agent attach` takes a person (`#330`).
    Attach {
        attach: AttachTarget,
    },
    /// What `factory agent restart` did, and the conversation it resumed.
    Restarted {
        restart: Restarted,
    },
    /// What `factory agent harness` did.
    HarnessChosen {
        chosen: HarnessChosen,
    },
    HarnessModels {
        models: HarnessModels,
    },
    Scopes {
        scopes: Vec<ScopeView>,
        /// Every registered agent adapter, once -- not copied onto each
        /// scope in `scopes`. `ScopeView.available` used to carry this same
        /// list per scope; a handful of scopes made that harmless, but
        /// discovery can make a scope list a few thousand entries long, at
        /// which point the repeated copy is the bulk of the payload for
        /// saying the same thing every time.
        #[serde(default)]
        available: Vec<String>,
        /// The roles that hold in every scope -- built-in and instance --
        /// so a picker can offer them.
        #[serde(default)]
        roles: Vec<RoleView>,
        /// The roles in effect in each scope whose set differs from `roles`,
        /// because it or a scope above it defines roles of its own. Keyed by
        /// scope name, and absent for every scope that simply inherits the
        /// instance's, for the same reason `available` is served once.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        scope_roles: std::collections::BTreeMap<String, Vec<RoleView>>,
    },
    Roles {
        board: RoleBoard,
    },
    Entries {
        entries: Vec<TaskEntry>,
    },
    Text {
        text: String,
    },
    Deleted {
        deleted: bool,
    },
    Event {
        event: Event,
    },
    Occupancy {
        occupancy: Occupancy,
    },
    Production {
        production: Production,
    },
    Screen {
        screen: Screen,
    },
    Chat {
        chat: AgentChat,
    },
    SiteFootprint {
        footprint: SiteFootprint,
    },
    /// The L2 Environment page. There is deliberately no "everything here is
    /// reachable by every agent" sentence in this payload: it is a fact about
    /// how the daemon runs its agents, true whether or not this request
    /// succeeded, so the page states it from its own markup and goes on
    /// stating it when the fetch fails.
    Environment {
        sandboxes: Vec<SandboxRow>,
        credentials: Vec<CredentialRow>,
        /// The declared catalogue (`#244`), one row per entry.
        #[serde(default)]
        secrets: Vec<SecretRow>,
        /// Managed OpenShell providers whose credential is still written
        /// inline in a scope's config, not declared in the catalogue.
        #[serde(default)]
        undeclared: Vec<UndeclaredCredential>,
        /// The newest metadata changes, newest last.
        #[serde(default)]
        secret_changes: Vec<SecretChange>,
    },
    Observation {
        report: factory_composition::observation::ObservationReport,
    },
    AgentAccess {
        report: factory_composition::agent_access::AccessReport,
    },
    /// The answer to `Request::SecretSet`: the entry as it now stands.
    Secret {
        secret: SecretRow,
    },
    Attachment {
        attachment: Attachment,
    },
    /// The answer to `Request::Notify`.
    Notified {
        notified: Notified,
    },
    /// The answer to `Request::Notifications` and `Request::NotificationsSet`.
    Notifications {
        notifications: NotificationsView,
    },
    NotificationsPreview {
        preview: NotificationsPreview,
    },
    NotificationsTest {
        test: NotificationsTested,
    },
    /// The answer to `Request::NotificationsTested`; `null` for one nobody
    /// knows, or knows any more.
    NotificationsTested {
        delivery: Option<factory_kernel::ChannelDelivery>,
    },
    OwnerMessages {
        messages: Vec<factory_process::owner_messages::OwnerMessage>,
        /// How many there are of what was asked for, when `show` was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
    },
    /// The answer to `Request::OwnerMessage`.
    OwnerMessage {
        message: Box<factory_process::owner_messages::OwnerMessage>,
        /// Everything that carried it, oldest first.
        sends: Vec<factory_process::owner_messages::Send>,
    },
    /// The answer to `Request::Rules` and `Request::RuleWithdraw` (`#463`).
    Rules {
        rules: StandingRules,
    },
    /// The answer to `Request::ChannelPoll` (`#338`).
    ChannelUpdates {
        batch: factory_environment::channels::InboundBatch,
    },
    /// The answer to `Request::ChannelClaim` (`#463`).
    ChannelClaimed {
        claim: factory_environment::channel_queue::ChannelClaim,
    },
    /// The answer to `Request::ChannelReply` (`#463`).
    ChannelReplied {
        outcome: ReplyOutcome,
    },
    Dependencies {
        report: DependenciesReport,
    },
    Doctor {
        report: DoctorReport,
    },
    /// The L1 Infrastructure page, read from the bottom up: the host, the
    /// daemon on it, the declared AI accounts above that with the agents
    /// each one serves, and the model agents no account claims yet. A host
    /// fact that cannot be read is `null`, never a failed request.
    Infrastructure {
        host: HostFacts,
        daemon: DaemonFacts,
        providers: Vec<ProviderRow>,
        unassigned: Vec<UnassignedAgent>,
        /// Whether each harness the config names starts (`#131`), as its
        /// last probe before a dispatch found it. Read from the daemon's
        /// cache: showing the page never probes anything. Left out when
        /// the config names no harness with a probe.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        harnesses: Vec<factory_agents::harness::HarnessRow>,
        /// Which model each codex agent will ask for, and whether the Codex
        /// backend serves it to the installed client (`#340`). L1's last
        /// observation: showing the page fetches nothing. Left out when no
        /// scope declares a codex agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        codex_models: Option<factory_kernel::CodexModelsFact>,
    },
    /// The L1 Mac tab's power mode (`#260`) -- the answer to both
    /// `Request::HostPowerMode` and `Request::HostPowerModeSet`.
    HostPowerMode {
        report: PowerModeReport,
    },
    /// The L1 Backup page -- see `backup::BackupReport`. Boxed for the same
    /// reason `Operations` is.
    Backup {
        report: Box<factory_infrastructure::backup::BackupReport>,
    },
    /// The answer to `Request::BackupRun`: the snapshot as taken.
    BackupRun {
        snapshot: factory_infrastructure::backup::Snapshot,
    },
    /// The answer to `Request::BackupVerify`: every step and its outcome.
    BackupVerify {
        verification: factory_infrastructure::backup::Verification,
    },
    /// The Operations tab -- see `environments::EnvironmentsReport`. Boxed
    /// for the same reason `Operations` is.
    Environments {
        report: Box<factory_infrastructure::environments::EnvironmentsReport>,
    },
    /// The answer to `Request::WebAnalysis`.
    WebAnalysis {
        report: factory_infrastructure::web_analysis::WebAnalysisReport,
    },
    #[serde(rename = "environment_verification")]
    EnvironmentVerification {
        verification: factory_infrastructure::environments::DeployVerification,
    },
    #[serde(rename = "environment_samples")]
    EnvironmentSamples {
        page: factory_infrastructure::environments::SamplePage,
    },
    #[serde(rename = "release_detail")]
    ReleaseDetail {
        detail: Box<factory_infrastructure::environments::ReleaseDetail>,
    },
    #[serde(rename = "dependency_document")]
    DependencyDocument {
        attachment: factory_kernel::Attachment,
        document: serde_json::Value,
    },
    /// A deployment as recorded: the answer to `deploy.start` and
    /// `deploy.finish`.
    Deployment {
        deployment: Box<factory_infrastructure::environments::Deployment>,
    },
    DeploymentMirrorPlan {
        plan: factory_kernel::DeploymentMirrorPlan,
    },
    DeploymentMirror {
        receipt: factory_kernel::DeploymentMirrorFact,
    },
    /// The answer to `release.add`.
    ReleaseAdded {
        scope: String,
        release: factory_infrastructure::environments::ReleaseFacts,
    },
    /// The answer to `Request::BackupRestore`: the newly materialized root.
    BackupRestore {
        restoration: factory_infrastructure::backup::Restoration,
    },
    /// The L5 Knowledge tab. `present: false` when the vault
    /// (`<root>/.factory/knowledge/`) does not exist -- an empty state, not
    /// an error -- with `root` still naming the path that was looked in, and
    /// `legacy` naming `<root>/knowledge/wiki` when that v1 path exists. No
    /// page body text and no document bytes are ever in here; see
    /// `knowledge::index`.
    Knowledge {
        root: String,
        present: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        legacy: Option<String>,
        pages: Vec<Page>,
        tags: Vec<Tag>,
        documents: Vec<Document>,
        gaps: Vec<Gap>,
        findings: Vec<Finding>,
        /// The pages (and documents) outside the asked scope that something
        /// in view links to, or that link into it. Empty without a scope.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        outside: Vec<Outside>,
    },
    /// The answer to `Request::KnowledgeSearch`, best first, with the name of
    /// the provider that ranked it. `vault` is the vault's absolute path, so
    /// a hit's page is `<vault>/<page>.md` -- the one step from an id to the
    /// file an agent then opens for itself.
    KnowledgeHits {
        provider: String,
        vault: String,
        hits: Vec<factory_kernel::KnowledgeHit>,
    },
    /// The result of `Request::KnowledgeImport`/`KnowledgeAdd`/
    /// `KnowledgeWriteFile` -- never a body: `copied` and the rest are
    /// vault-relative paths, never bytes. See `knowledge::WriteResult`.
    KnowledgeWrite {
        copied: Vec<String>,
        skipped_existing: Vec<String>,
        skipped_hidden: Vec<String>,
        refused: Vec<Refusal>,
        truncated: bool,
    },
    /// The L5 Benchmarks tab. Every configuration is `pinned: false` today --
    /// see `benchmark::Configuration`.
    Benchmarks {
        configurations: Vec<Configuration>,
    },
    /// Every dataset, summarized -- see `dataset::DatasetSummary`.
    Datasets {
        root: String,
        datasets: Vec<factory_assurance::dataset::DatasetSummary>,
    },
    /// One dataset in full, with the findings against the live config a
    /// summary already carries too.
    Dataset {
        dataset: factory_assurance::dataset::Dataset,
        findings: Vec<factory_assurance::dataset::DatasetFinding>,
    },
    /// A bench run, with its attempts and the results aggregated from them
    /// -- see `bench::BenchRun::results`.
    BenchRun {
        run: factory_assurance::bench::BenchRun,
        results: Vec<factory_assurance::bench::BenchResult>,
    },
    /// Every bench run, most recently updated first.
    BenchRuns {
        runs: Vec<factory_assurance::bench::BenchRun>,
    },
    /// What a start would add to its version's run -- see `bench::BenchPlan`.
    BenchPlan {
        plan: factory_assurance::bench::BenchPlan,
    },
    /// The L6 Policy tab -- see `PolicyReport`.
    Policy {
        report: PolicyReport,
    },
    /// The answer to `Request::PolicyClock`.
    PolicyClock {
        clock: factory_direction::reporting_clock::ReportingClock,
    },
    ImportantDates {
        report: Box<factory_infrastructure::renewals::ImportantDatesReport>,
    },
    /// The answer to `Request::PolicyControl`.
    PolicyControl {
        detail: PolicyControlDetail,
    },
    /// The answer to `Request::PolicyAttest`/`Request::PolicyWithdraw`: the
    /// attestation as it now stands -- withdrawn, for the latter.
    PolicyAttestation {
        attestation: factory_direction::policy::Attestation,
    },
    /// The answer to `Request::PolicyExport`: the rendered body, its
    /// `format` (echoed back so a caller need not remember what it asked
    /// for), and the filename `policy_export::export_filename` computed for
    /// it -- the `http` interface's `Content-Disposition` and the CLI both
    /// read straight off this rather than re-deriving either.
    PolicyExport {
        format: String,
        filename: String,
        body: String,
    },
    /// The answer to `Request::PolicyTemplates`.
    PolicyTemplates {
        templates: Vec<factory_direction::policy_report::TemplateSummary>,
    },
    /// The answer to `Request::PolicyTemplate`.
    PolicyTemplate {
        view: factory_direction::policy_report::TemplateView,
    },
    /// The answer to `Request::Metrics`: every requested (or implied)
    /// metric's computed value, a history series for the ones that have
    /// one, and the definition behind each value -- exactly the ids in
    /// `values`, not the whole registry (`factory_assurance::metrics::registry()`,
    /// which a caller wanting the full vocabulary reads directly, off the
    /// wire in no request at all -- it is fixed and compiled in, not
    /// something the daemon computes).
    Metrics {
        values: Vec<factory_assurance::metrics::MetricValue>,
        series: Vec<factory_assurance::metrics::MetricSeries>,
        registry: Vec<MetricDefView>,
        /// `#278`: every `scope.metrics` declaration this call found
        /// wrong -- see `metrics_service::Metrics::findings`. Empty on the
        /// wire when there is nothing to report.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        findings: Vec<factory_assurance::reported::Finding>,
        /// `#333`: on a scoped listing (`ids` empty, a `scope` given), one
        /// row per value with where it comes from, its freshness and each
        /// consumer's verdict. Empty on the wire for every other request.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rows: Vec<factory_assurance::metrics_catalogue::MetricRow>,
    },
    /// The answer to `Request::Dashboard`: the resolved tile list, or `null`
    /// on the wire for "no block anywhere in the chain names one -- use the
    /// built-in default" (the default list itself lives in `dashboard-model.js`,
    /// not here), and `source` naming the scope whose `dashboard:` block
    /// answered -- `null` for the same built-in-default case, never a magic
    /// string like `"root"` or `"default"`: a scope can be named either of
    /// those, and `source` must never be mistaken for one.
    Dashboard {
        tiles: Option<Vec<factory_composition::dashboard::Tile>>,
        source: Option<String>,
        /// `#343`: for each `page` tile, keyed by its `page:`, the scope
        /// that declares it -- `Factory::page_tile_scopes`. Absent with no
        /// page tile.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        page_scopes: std::collections::BTreeMap<String, String>,
    },
    /// The L6 Goals tab -- see `GoalsReport`.
    Goals {
        report: GoalsReport,
    },
    /// The answer to `Request::GoalsCheckIn`: the check-in as recorded.
    GoalsCheckIn {
        checkin: factory_direction::goals::CheckIn,
    },
    /// The L6 Scenarios tab -- see `ScenariosReport`.
    Scenarios {
        report: ScenariosReport,
    },
    Signposts {
        fact: factory_kernel::SignpostFact,
    },
    /// The answer to `Request::ScenarioPromote` -- see `ScenarioPromoteResult`.
    ScenarioPromote {
        result: ScenarioPromoteResult,
    },
    /// The answer to `Request::ScenarioWhatIf` -- see `ScenarioWhatIfResult`.
    ScenarioWhatIf {
        result: ScenarioWhatIfResult,
    },
    /// The L6 Quality attributes tab -- see `QualityReport`.
    Quality {
        report: QualityReport,
    },
    /// The answer to `Request::QualityRemediate` -- see `QualityRemediation`.
    QualityRemediate {
        result: QualityRemediation,
    },
    /// `#275`: the answer to `Request::Suggestions` -- see
    /// `suggestion::Report`.
    Suggestions {
        report: suggestion::Report,
    },
    /// One suggestion by itself: `Request::SuggestionGet`'s answer, and
    /// what `Request::SuggestionDismiss`, `Request::SuggestionDone` and
    /// `Request::SuggestionAsk` answer with too, each already carrying the
    /// state change (or the recorded question) it just made.
    Suggestion {
        suggestion: Suggestion,
    },
    /// `#339`: a scope's memory and skills (`Request::MemoryShow`).
    Memory {
        scope: String,
        memory: factory_kernel::ScopeMemory,
    },
    /// `#339`: what one memory write did.
    MemoryWritten {
        receipt: MemoryReceipt,
    },
    Skills {
        skills: Vec<SkillRow>,
    },
    SkillProposals {
        proposals: Vec<Proposal>,
    },
    /// A submitted, accepted or rejected proposal, or one asked for by id.
    SkillProposal {
        proposal: Proposal,
    },
    SkillCuration {
        report: CurationReport,
    },
    SkillArchives {
        archives: Vec<ArchiveRecord>,
    },
    SkillRestored {
        archive: ArchiveRecord,
    },
    /// The answer to `Request::SuggestionTask`: the created improvement
    /// task, already linked back to every suggestion named in `ids`.
    SuggestionTask {
        task: Task,
    },
    /// The L4 Line tab -- see `factory_core::operations::OperationsReport`.
    /// Boxed: the report is several times the size of every other payload,
    /// and would otherwise set the size of every `Response` (serde writes a
    /// box as what it holds).
    Operations {
        report: Box<factory_composition::operations::OperationsReport>,
    },
    /// The Intake view -- see `factory_core::intake::IntakeBoard`.
    IntakeBoard {
        board: factory_process::intake::IntakeBoard,
    },
    /// `Request::IntakeSecurityReports`' answer.
    IntakeSecurityReports {
        reports: Vec<factory_process::intake::ConfirmedSecurityReport>,
    },
    /// `Request::TaskUsage`'s answer.
    TaskUsage {
        usage: factory_process::usage::TaskUsage,
    },
    /// `Request::RunUsage`'s answer.
    UsageSnapshots {
        snapshots: Vec<factory_process::usage::UsageSnapshot>,
    },
    /// `Request::Costs`' answer.
    Costs {
        report: factory_process::usage::CostReport,
    },
    Budget {
        report: factory_direction::budget::Report,
    },
    /// `Request::BudgetRelease`'s answer.
    BudgetReleased {
        release: factory_kernel::BudgetRelease,
    },
}

/// A request plus who is making it.
///
/// The token is how an agent says which agent it is. Absent means the owner --
/// the person at the socket. That is not a security boundary: every agent runs
/// as the owner and can read the socket, so one that leaves the token out is
/// indistinguishable from a person. It keeps agents inside their role by
/// accident, not against intent. The http interface is the exception: there an
/// absent token is the owner only behind a login.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Envelope {
    #[serde(flatten)]
    pub request: Request,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

impl From<Request> for Envelope {
    fn from(request: Request) -> Self {
        Self {
            request,
            token: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response {
    Ok { data: Payload },
    Error { code: String, message: String },
}

impl Response {
    pub fn ok(data: Payload) -> Self {
        Self::Ok { data }
    }

    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Error {
            code: code.into(),
            message: message.into(),
        }
    }
}

/// One declared agent's `max_sessions` picture, for `factory status`
/// (`#179`). Only an agent that declares its own cap gets a row -- a
/// scope-wide cap alone already shows in `factory stats`' Flow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapacityRow {
    pub scope: String,
    pub agent: String,
    pub in_use: u32,
    pub max: u32,
    pub waiting: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusInfo {
    pub instance: String,
    pub instance_id: String,
    pub root: String,
    pub version: String,
    pub uptime_seconds: u64,
    pub tasks_total: usize,
    pub tasks_active: usize,
    pub subscribers: usize,
    pub interfaces: Vec<String>,
    /// Every agent that declares its own `max_sessions`, across every scope.
    /// Absent on a build old enough to predate this, which reads as no
    /// declared agent caps -- the same as today.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capacity: Vec<CapacityRow>,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterEntry {
    pub kind: String,
    pub name: String,
    pub description: String,
    /// `builtin` or `plugin:<manifest path>`.
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterList {
    pub adapters: Vec<AdapterEntry>,
}

/// One runtime adapter connection and every scope whose effective
/// configuration points at it. The probe result is flattened so the wire
/// reads as one diagnostic card rather than a wrapper around one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeConnectionView {
    pub runtime: String,
    pub source: String,
    pub description: String,
    pub scopes: Vec<String>,
    pub checked_at: chrono::DateTime<chrono::Utc>,
    #[serde(flatten)]
    pub diagnostic: RuntimeConnectionDiagnostic,
}

impl From<AdapterList> for Payload {
    fn from(list: AdapterList) -> Self {
        Payload::Adapters {
            adapters: list.adapters,
        }
    }
}

/// One thing an agent is doing right now.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentActivity {
    pub run_id: String,
    pub task_id: String,
    pub task_title: String,
    pub scope: String,
    pub attempt: u32,
    pub status: String,
    pub runtime: String,
    pub trigger: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    /// The runtime's handle for the session, so a person can find the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// One agent in one scope, as the agents page shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentView {
    /// The standing agent's session id, when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// What it is called in this scope.
    pub name: String,
    /// The adapter behind it.
    pub adapter: String,
    /// The model its declaration asks for. Absent when it leaves that to the
    /// harness, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub description: String,
    /// `builtin` or `plugin:<manifest path>`.
    pub source: String,
    /// `permanent`, `temporary`, or `task`.
    pub lifetime: String,
    /// The role it is working under -- the config's, unless somebody gave it
    /// another.
    pub role: String,
    /// `none`, `docker`, `srt`, or `openshell` -- what the declaration
    /// says. Only `openshell` is enforced; see `Sandbox`'s doc comment.
    pub sandbox: String,
    /// Set when a person gave it this role, so the roster can say that the
    /// config says something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_role: Option<String>,
    pub autostart: bool,
    /// For a standing agent: `starting`, `ready`, `gone`, `stopped`.
    /// For a task agent: `task`.
    pub state: String,
    /// True when tasks in this scope use it unless they say otherwise.
    pub is_default: bool,
    /// False once the config stops declaring it.
    pub declared: bool,
    /// True only for a declaration physically owned by this scope's config.
    /// Synthesized foremen and bare adapter defaults cannot be deleted here.
    pub deletable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Task runs this agent is working on in this scope right now.
    pub active: Vec<AgentActivity>,
    /// For a `sandbox: openshell` agent, whether its sandbox prerequisites
    /// are in place ahead of any run (`#234`). Absent for every other agent
    /// and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<factory_environment::openshell::Readiness>,
    /// For a standing agent: how many standing sessions its declaration keeps
    /// up (`instances:`, 1 when it says nothing) (`#329`). Absent for a task
    /// agent and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wanted: Option<u32>,
    /// For a standing agent: every instance on record, lowest first, each with
    /// its own id, state and attach line. `id`, `state`, `attach` and the rest
    /// above are instance 1's, as they always were.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<AgentInstanceView>,
    /// How long a run of it may go unacknowledged before it fails as an
    /// `ack_timeout`, when its declaration sets a value that differs from
    /// the daemon's own `ack_timeout_seconds` (`#385`). Absent when it
    /// answers to the daemon's, and from an older daemon. A task's own
    /// `ack_timeout_seconds` still beats it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ack_timeout_seconds: Option<u64>,
}

/// One standing instance of an agent, as the roster lists it (`#329`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInstanceView {
    pub id: String,
    /// Counted from 1.
    pub instance: u32,
    /// `starting`, `ready`, `gone`, `stopped`.
    pub state: String,
    /// What this instance runs on: its declaration's harness and model,
    /// unless a person chose others for it.
    #[serde(default)]
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// True when a person chose them, so the roster can say that the config
    /// says something else.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub harness_chosen: bool,
    /// Above the count its declaration now wants: left up by a scale-down
    /// because stopping it would have cost somebody something, and stopped
    /// once it is idle.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub surplus: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attach: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What a person types to get into this instance's terminal from a shell
    /// (`#330`): `factory agent attach <id>`, quoted as a shell needs it.
    /// `attach` above is the runtime's own line, the fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect: Option<String>,
    /// What its runtime last said it was doing (`working`, `idle`, `blocked`,
    /// ...), as L3 last observed it. Absent while it is not up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    /// How a person was last seen at it, within the last minute: `its
    /// terminal was open in Factory 4s ago`. Absent when nobody was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attended: Option<String>,
    /// Who stopped it, while it stays stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// One role, as the roster, the pickers and the Roles view show it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleView {
    pub name: String,
    pub describe: String,
    /// What it may do, written the way the config writes it.
    pub grants: Vec<String>,
    /// `own`, `scope` or `subtree`.
    pub reach: String,
    /// Where this definition was written.
    #[serde(default)]
    pub origin: RoleOrigin,
    /// The inherited definition this one replaces, when it replaces one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<RoleOrigin>,
    /// The agents in the scope asked about that hold this role. Only filled in
    /// when the answer is about one scope.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held_by: Vec<RoleHolder>,
}

/// An agent holding a role, and how it came to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleHolder {
    pub name: String,
    /// Given with `factory agent role` rather than declared in the config.
    #[serde(default)]
    pub given: bool,
}

/// One grant in the words a person reads, so no view keeps its own copy of
/// the vocabulary `role.rs` exists to keep in one place.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantView {
    /// As the config writes it: `task.create`.
    pub name: String,
    /// As `Grant::describe` says it: `create tasks`.
    pub describe: String,
    /// `Tasks`, `Agents`, `Runs` or `Workflows`.
    pub group: String,
}

/// One place roles are written: Factory's own, the instance root's, or a
/// scope's `scope.roles`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleLayer {
    pub origin: RoleOrigin,
    /// The scope's path, for a scope layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// The nearest scope above this one that also writes roles. `None` sits
    /// the layer directly under the instance's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The definitions written here, each saying which one it replaces.
    pub roles: Vec<RoleView>,
}

/// The L3 Roles view in one answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleBoard {
    /// Every grant there is, in `Grant::ALL` order.
    pub grants: Vec<GrantView>,
    /// The scope `roles` is about, by its canonical name. `None` for all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The layer that scope writes when a role is defined there: the instance
    /// root's `roles:` for the root scope, its own `scope.roles` otherwise.
    /// A role whose origin is this one is "defined here".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<RoleOrigin>,
    /// Every role in effect in `scope`, with who holds each -- or, with no
    /// scope, the roles that hold everywhere.
    pub roles: Vec<RoleView>,
    /// Every layer that writes roles: Factory's, the instance root's, then
    /// each scope that defines roles of its own, in path order.
    pub layers: Vec<RoleLayer>,
}

// Canonical L6 response data; transport envelopes stay outside the ladder.
pub use factory_direction::policy_report::{
    CatalogueSummary, FrameworkApplicability, NotApplicableEntry, PolicyControlDetail,
    PolicyReport, ScopePolicy, Selection, TemplateControlSelection, TemplateScopeSelection,
    TemplateSummary, TemplateView, WorkflowEnforcement, WorkflowEnforcementFinding,
};

pub use factory_assurance::metrics::MetricDefView;

pub use factory_direction::goals_view::{CycleSummary, GoalsReport, InputView, NorthStarView};

// ============================================================= scenarios
pub use factory_direction::scenarios_view::{ScenarioScopeDelta, ScenarioBaseline, ScenarioResult, ScenarioDrivers, ScenarioBacklog, ScenarioGoalProbability, TriggeredSignpost, ScenariosReport, ScenarioWhatIfResult};

/// One control `Request::ScenarioPromote` created a task for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromotedControl {
    pub control: factory_direction::policy::ControlRef,
    pub task: Task,
}

/// One control `Request::ScenarioPromote` left alone, and why -- always
/// because a non-terminal task already carries that control's own
/// `policy=<framework>/<id>` label in the scope, the same rule
/// `Request::PolicyRemediate` refuses a second call under.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedControl {
    pub control: factory_direction::policy::ControlRef,
    pub existing_task: String,
}

/// The answer to `Request::ScenarioPromote`: one task created per
/// newly-open control in `scope`'s own slice of the scenario's policy
/// delta, and every control left alone because a remediation task for it is
/// already open.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioPromoteResult {
    pub scenario: String,
    pub scope: String,
    pub created: Vec<PromotedControl>,
    pub skipped: Vec<SkippedControl>,
}

/// One ISO 25010 characteristic as `QualityReport::catalogue` carries it:
/// `quality::CATALOGUE`'s entry, owned so it can be read back off the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CharacteristicView {
    pub id: String,
    pub title: String,
    pub subs: Vec<SubCharacteristicView>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubCharacteristicView {
    pub id: String,
    pub title: String,
    pub standard: factory_assurance::quality::Standard,
}

impl From<&factory_assurance::quality::Characteristic> for CharacteristicView {
    fn from(c: &factory_assurance::quality::Characteristic) -> Self {
        CharacteristicView {
            id: c.id.to_string(),
            title: c.title.to_string(),
            subs: c
                .subs
                .iter()
                .map(|s| SubCharacteristicView {
                    id: s.id.to_string(),
                    title: s.title.to_string(),
                    standard: s.standard,
                })
                .collect(),
        }
    }
}

/// One scope's row in `QualityReport`: its evaluated utility tree, plus the
/// remediation task already open for any of its scenarios, so a reader can
/// show that task instead of offering to create another (`#98`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScopeQuality {
    #[serde(flatten)]
    pub report: factory_assurance::quality::ScopeReport,
    /// `<attribute>/<scenario>` to the id of the non-terminal task in this
    /// scope labelled `quality=<scope>/<attribute>/<scenario>`.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub open_tasks: std::collections::BTreeMap<String, String>,
}

/// The L6 Quality attributes tab's whole answer: `Request::Quality`'s
/// response. `#107`. Nothing here is stored -- the profiles are re-read,
/// the chains re-resolved and every scenario re-judged on each call.
/// There is deliberately no score anywhere, per scope or overall: an
/// attribute is the worst of its scenarios, and that is as far as any
/// rollup goes (`quality.rs`'s module doc comment).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityReport {
    /// `None` when the whole instance was asked about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Every scope in the asked subtree whose chain binds at least one
    /// profile, in config order. A scope binding none is omitted, not
    /// shown empty: an undeclared attribute is "not a stated concern",
    /// never "failing".
    pub scopes: Vec<ScopeQuality>,
    /// `quality::load`'s findings (subject: the profile file) and every
    /// listed scope's `quality::applicable` findings (subject: the scope),
    /// sorted and deduplicated.
    pub findings: Vec<factory_assurance::quality::Finding>,
    /// The nine ISO 25010 characteristics in the standard's own order, each
    /// with its sub-characteristics -- every column a heatmap draws, whether
    /// or not any scope declares it.
    pub catalogue: Vec<CharacteristicView>,
    /// The history of every metric a listed scenario measures by that has
    /// one (the three production metrics, and a `reported.*` one whose
    /// document carries a `history`), for a sparkline beside the scenario.
    /// A metric appears once however many scenarios read it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series: Vec<factory_assurance::metrics::MetricSeries>,
}

/// The answer to `Request::QualityRemediate`: the task that now carries the
/// scenario's gap, and whether this call created it (`false`: one was
/// already open, and that one is returned instead).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityRemediation {
    pub task: Task,
    pub created: bool,
}

/// A scope and everything that runs in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeView {
    /// Stable identity from this scope's local Factory config.
    pub id: String,
    pub name: String,
    pub path: String,
    /// Kept to its own agents and the owner. An agent from outside is shown
    /// the scope and who is in it, never what they work on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// The adapter a task here runs on unless it says otherwise.
    pub default_agent: String,
    pub runtime: String,
    pub agents: Vec<AgentView>,
    /// The adapters a task here can be started with, when that genuinely
    /// differs from every adapter the instance has registered. Nothing
    /// produces that today -- every scope can be started with any registered
    /// adapter -- so this is normally absent; `Payload::Scopes::available`
    /// carries the shared list instead. See its doc comment for why the
    /// duplication moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<Vec<String>>,
    /// Where this scope's tasks are kept. The instance default unless the
    /// scope named something else.
    pub task_store: String,
    /// Every registered task-store adapter, so the page can say what the
    /// alternatives are.
    pub available_stores: Vec<String>,
    /// Whether this scope's directory can host a git worktree at all: a git
    /// repository with at least one commit to branch a worktree from. When
    /// it cannot, a task's "work in its own worktree" checkbox is disabled
    /// rather than quietly ignored.
    pub worktree_capable: bool,
    /// Why it cannot, in words fit to show next to the disabled checkbox.
    /// `None` exactly when `worktree_capable` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_reason: Option<String>,
}

/// Where one declared agent's runs execute, for the Sandboxes tab. Built
/// directly from `ScopeView`/`AgentView` rather than recomputed, so it can
/// never disagree with the roster the same fields already appear on there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxRow {
    pub scope: String,
    pub scope_path: String,
    pub runtime: String,
    pub agent: String,
    pub harness: String,
    /// `permanent`, `temporary`, or `task`.
    pub lifetime: String,
    /// `none`, `docker`, `srt`, or `openshell`.
    pub sandbox: String,
    /// Whether dispatch actually puts this agent's runs inside `sandbox`
    /// (`Sandbox::is_enforced`) -- `openshell` only, today. Absent from an
    /// older daemon's answer, which enforced nothing.
    #[serde(default)]
    pub enforced: bool,
    pub worktree_capable: bool,
    /// See `AgentView::readiness`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readiness: Option<factory_environment::openshell::Readiness>,
}

/// One place on disk a credential might already sit, checked for existence
/// only -- see `Payload::Environment`. The value itself is never read, held,
/// or returned; `present` is the whole of what this says.
pub use factory_environment::credentials::CredentialRow;

/// One declared secret (`#244`), as the Secrets tab shows it. Everything
/// here is metadata or a yes/no about the source; never a value, and never
/// anything a source printed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretRow {
    pub name: String,
    pub kind: factory_environment::secrets::SecretKind,
    /// `file`, `command`, `env` or `keychain`.
    pub from: String,
    /// Where it lives, in words: the path, the command, the variable's
    /// name, the Keychain item.
    pub source: String,
    /// For a `file`: whether it is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub present: Option<bool>,
    /// For a `file` that is there: owned by the daemon's user and readable
    /// by nobody else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_only: Option<bool>,
    /// Whether the source gave a value at the provisioner's last pass --
    /// it ran, or was found. `None` until the first pass has checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolves: Option<bool>,
    /// Why it did not. Never a value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<factory_environment::secrets::Expiry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_left: Option<i64>,
    pub state: factory_environment::secrets::ExpiryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renew: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Every scope, agent and provider that names it.
    #[serde(default)]
    pub used_by: Vec<SecretUse>,
}

/// One provider naming a secret: `scope / agent / provider`, the provider
/// by its name on the gateway (this instance's suffix included).
pub use factory_environment::credential_expiry::SecretUse;

/// A managed OpenShell provider whose credential is written inline in a
/// scope's config (`#234`) rather than declared in the catalogue: it works,
/// and the Secrets tab names it so it can be moved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UndeclaredCredential {
    pub scope: String,
    pub agent: String,
    pub provider: String,
    pub from: String,
    pub source: String,
    /// The provider's own `expires:`, if it gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<chrono::NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_left: Option<i64>,
    pub state: factory_environment::secrets::ExpiryState,
}

/// What became of one `Request::Notify` (`#337`). Counts and ids only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notified {
    pub channel: String,
    pub outcome: NotifyOutcome,
    /// The channel ledger's id for the send -- for a repeat, the earlier
    /// send it repeats.
    pub delivery: String,
    /// How many messages the text went as, and how many files went.
    #[serde(default)]
    pub messages: usize,
    #[serde(default)]
    pub documents: usize,
    /// For a repeat: when the identical message went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<chrono::DateTime<chrono::Utc>>,
    /// Telegram's ids for the text's messages, in order -- what a reply to
    /// one of them names. Empty for a repeat, which sent nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub message_ids: Vec<i64>,
    /// For a message the outbox took (`#463`): its class after the owner's
    /// rules, and when it goes. No time for one that waits for the daily
    /// report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<factory_process::owner_messages::Class>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_at: Option<chrono::DateTime<chrono::Utc>>,
    /// It was sent, and the channel did not say that it took it: a mail
    /// whose server broke off after the last line.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unconfirmed: bool,
}

/// An optional field that has to be there: `null` is an answer, and no field
/// is a mistake.
pub fn said<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(from: D) -> std::result::Result<Option<T>, D::Error> {
    Deserialize::deserialize(from)
}

/// Which of the owner's messages a page asks for (`#463`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShowMessages {
    All,
    Open,
    Settled,
}

/// `notifications:` as it stands (`#463`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationsView {
    /// The block as written; `null` when there is none, and then there is no
    /// outbox.
    pub notifications: Option<factory_process::owner_messages::config::Notifications>,
    /// Every class's route with its defaults filled in. Empty without a block.
    #[serde(default)]
    pub routes: Vec<RouteView>,
    /// The channels a route may name.
    #[serde(default)]
    pub channels: Vec<ChannelView>,
    /// The scopes a channel marked `sensitive: reduced` tells nothing of.
    #[serde(default)]
    pub sensitive: Vec<String>,
    /// Parts of the block that are read and that nothing acts on yet.
    #[serde(default)]
    pub without_effect: Vec<String>,
    /// Names the block as it stands, whatever is in it: see
    /// [`Request::NotificationsSet`].
    #[serde(default)]
    pub version: String,
    /// What a form needs besides to offer every setting there is.
    #[serde(default)]
    pub choices: NotificationChoices,
}

/// What a `notifications:` block can say, and what leaving it out means.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NotificationChoices {
    /// Every class's route when it names a channel only; `channel` is empty.
    pub defaults: Vec<RouteView>,
    pub burst: u32,
    /// How long updates are collected for the manager.
    pub batch: String,
    /// The scopes that are sensitive when the block names none: those the
    /// orchestrator is kept out of.
    #[serde(default)]
    pub sensitive: Vec<String>,
    /// What a rule can look at.
    pub kinds: Vec<String>,
    pub sources: Vec<String>,
    /// The agent `manager_first:` gives a message to. `None` without an
    /// orchestrator, and then the setting does nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
}

/// One class's route in effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteView {
    pub class: factory_process::owner_messages::Class,
    #[serde(flatten)]
    pub route: factory_process::owner_messages::config::Route,
}

/// What was done with something the owner wrote on a channel (`#463`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyOutcome {
    /// It was for Factory, and a line on the channel says what it did.
    Taken,
    /// It was for Factory, which has to know more: a line asks.
    AskedBack,
    /// It is somebody else's to read.
    NotAnAnswer,
}

/// A declared channel, without its recipient.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelView {
    pub name: String,
    pub kind: String,
    /// An answer written on it reaches Factory.
    pub inbound: bool,
    pub sensitive: factory_environment::channels::Sensitive,
    /// A question's options stand under it as buttons.
    #[serde(default)]
    pub buttons: bool,
    /// `factory notify` can send files on it.
    #[serde(default)]
    pub files: bool,
    /// The program that carries its messages, for a channel that needs one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bridge: Option<factory_kernel::ChannelBridge>,
}

/// What would go out next.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationsPreview {
    pub at: chrono::DateTime<chrono::Utc>,
    /// The next bundle of every class that is bundled.
    pub bundles: Vec<BundlePreview>,
    pub report: ReportPreview,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BundlePreview {
    pub class: factory_process::owner_messages::Class,
    /// When it goes; with nothing in it, nothing does.
    pub at: chrono::DateTime<chrono::Utc>,
    pub channel: String,
    /// How many messages are in it.
    pub messages: usize,
    /// Each send as it would read now: one, unless a text in it is too long
    /// for a list and goes on its own.
    pub texts: Vec<String>,
}

/// The daily report in the preview: as it would read now, when it goes, and
/// where. `built: false` with a `note` when the block has no `daily_report:`;
/// with one, a `note` says what became of the last when it did not arrive.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReportPreview {
    pub built: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<chrono::DateTime<chrono::Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The same as a web page, for a mail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// How many messages are kept for it.
    #[serde(default)]
    pub waiting: usize,
    /// The one before it, while the owner does not have that: what the `note`
    /// says, for a reader with words of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<LastReport>,
}

/// A daily report that did not arrive, or of which nobody knows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastReport {
    pub day: chrono::NaiveDate,
    pub state: factory_process::owner_messages::report::State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Why, as the channel reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// What became of a test.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationsTested {
    pub class: factory_process::owner_messages::Class,
    pub channel: String,
    pub sent: bool,
    /// It is in the queue of the channel's bridge, and has not gone yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queued: bool,
    /// What that queue calls it, for [`Request::NotificationsTested`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<String>,
    /// Why it did not go, as the channel reported it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The owner's standing rules, and where one can be made (`#463`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StandingRules {
    /// The file they are in. `None` without an orchestrator that has a
    /// policy: then there is nowhere to write one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    /// The scopes an answer makes no rule in: the file is read by the
    /// orchestrator's model, which is not to see theirs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept_out: Vec<String>,
    pub rules: Vec<factory_process::owner_messages::rules::StandingRule>,
}

/// What an orchestrator decided about a blocked run's question, or about
/// another thing that was waiting for the owner (`#463`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Decision {
    /// Answer it: `text` goes to the blocked agent as the answer, and
    /// `reason` -- why, with the evidence -- into the record beside it.
    /// `picked` picks from the options the question offers, as
    /// `Request::TaskAnswer` does, and then `text` is a note or empty.
    Answer {
        #[serde(default)]
        text: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        picked: Vec<usize>,
    },
    /// The owner must decide: `reason` says why, and `choice` is what the
    /// owner picks from -- without one, whatever the agent's own question
    /// offered. `options` is the plain list, at most four, an older CLI
    /// sends in its place.
    Escalate {
        reason: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        options: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<factory_process::choice::Choice>,
        /// Which owner message, whole or its first characters. Needed only
        /// where the decision task holds several.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
        /// What the orchestrator did to settle it itself, why only the owner
        /// can decide it, and what it would do. With `manager_first` an
        /// escalation without one of them is refused.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tried: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<factory_process::owner_messages::Why>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recommend: Option<String>,
    },
    /// It is dealt with, `reason` says how: the owner is sent nothing about
    /// it for as long as its source still reports it. Not for a question or
    /// an approval that is still waiting for a word.
    Settle {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
    },
}

/// One journal line about something that came in on a channel (`#338`).
/// The kind is one of a fixed few, so nothing written this way can pass for
/// a send, a run or an approval. `data` carries ids and counts, never what
/// a message said.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InboundRecord {
    pub kind: InboundKind,
    pub message: String,
    #[serde(default)]
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboundKind {
    /// The gateway started taking messages in.
    Started,
    /// Something came in that the allowlist or the chat does not let in.
    Ignored,
    /// The gateway could not poll: another consumer holds the token, or
    /// Telegram refused.
    Refused,
    /// A change waits for the owner's confirmation.
    Proposed,
    Confirmed,
    Declined,
    /// Something an allowed message asked for could not be done.
    Failed,
}

impl InboundKind {
    /// The journal kind: `inbound_ignored`, ...
    pub fn journal_kind(self) -> &'static str {
        match self {
            Self::Started => "inbound_started",
            Self::Ignored => "inbound_ignored",
            Self::Refused => "inbound_refused",
            Self::Proposed => "inbound_proposed",
            Self::Confirmed => "inbound_confirmed",
            Self::Declined => "inbound_declined",
            Self::Failed => "inbound_failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyOutcome {
    Sent,
    /// Not sent again: the same message went to this channel within the
    /// repeat window (`channels::REPEAT_WINDOW_HOURS`).
    Skipped,
    /// In the outbox (`#463`), which sends it when its class is due -- or,
    /// without a `class`, in the queue of the channel's own bridge.
    Queued,
}

/// One journaled metadata change. Metadata only, as the journal holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SecretChange {
    pub at: chrono::DateTime<chrono::Utc>,
    pub secret: String,
    pub by: String,
    pub message: String,
}

pub use factory_infrastructure::host::{HostFacts, DiskFacts};

/// The host's macOS power mode (`#260`), as System Settings calls it
/// *Energy Mode*. Closed: these three are the only values the wire accepts,
/// and the daemon maps each to its `pmset powermode` number itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerMode {
    /// `powermode 0`: macOS decides.
    Automatic,
    /// `powermode 2`: High Power.
    HighPerformance,
    /// `powermode 1`: Low Power.
    EnergySaving,
}

impl PowerMode {
    /// In the order the segmented control draws them.
    pub const ALL: [PowerMode; 3] = [Self::Automatic, Self::HighPerformance, Self::EnergySaving];

    /// The wire name: `automatic`, `high_performance`, `energy_saving`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::HighPerformance => "high_performance",
            Self::EnergySaving => "energy_saving",
        }
    }

    /// What a person reads.
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::HighPerformance => "High performance",
            Self::EnergySaving => "Energy saving",
        }
    }
}

impl std::fmt::Display for PowerMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

impl std::str::FromStr for PowerMode {
    type Err = String;

    /// The wire name, with `-` accepted for `_` so a CLI argument reads
    /// naturally. Nothing else: not a number, not a near miss.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.replace('-', "_").as_str() {
            "automatic" => Ok(Self::Automatic),
            "high_performance" => Ok(Self::HighPerformance),
            "energy_saving" => Ok(Self::EnergySaving),
            _ => Err(format!("{s:?} is not a power mode; use automatic, high-performance or energy-saving")),
        }
    }
}

/// The L1 Mac tab's answer (`#260`). Read fresh on every request; every
/// reading that fails is `null` or empty with a line in `notes`, never a
/// failed request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerModeReport {
    /// `false` off macOS: nothing here applies, and nothing below is read.
    pub applicable: bool,
    /// The modes this host offers, in `PowerMode::ALL` order -- empty when
    /// `pmset -g cap` lists neither `lowpowermode` nor `highpowermode`.
    pub supported: Vec<PowerMode>,
    /// The mode set for AC power, `null` when unreadable or not reported.
    pub ac: Option<PowerMode>,
    /// The mode set for battery power, `null` on a Mac with no battery.
    pub battery: Option<PowerMode>,
    /// The modes the sudoers rule lets this daemon set right now, found
    /// with a command-specific verbose sudo listing requiring explicit
    /// NOPASSWD in its matching rule; never executes the command.
    pub permitted: Vec<PowerMode>,
    /// Every supported mode is permitted: the control is live.
    pub can_change: bool,
    /// The one step that stays a person's: the rule to install.
    pub sudoers: SudoersRule,
    /// Why a reading is missing, in words.
    #[serde(default)]
    pub notes: Vec<String>,
    /// The newest changes, oldest first.
    #[serde(default)]
    pub changes: Vec<PowerModeChange>,
}

/// The sudoers drop-in that lets the daemon run exactly the three
/// `pmset -a powermode` commands as root, and nothing else.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SudoersRule {
    /// Where it goes: `/etc/sudoers.d/factory-pmset`.
    pub path: String,
    /// The user the daemon runs as, which the rule names.
    pub user: String,
    /// The rule's one line.
    pub rule: String,
    /// A shell command that checks the rule with `visudo -cf` and only then
    /// installs it, root-owned and `0440`.
    pub install: String,
    /// The whole-configuration check to run afterwards.
    pub check: String,
    /// The host's administrator accounts -- members of the `admin` group,
    /// without `root` and `_`-prefixed system accounts -- read without
    /// root (`dscl`). Installing the rule needs one of them: the daemon's
    /// own user usually cannot `sudo` at all. Empty when none was found.
    #[serde(default)]
    pub admins: Vec<String>,
    /// Whether `user` is itself one of `admins`, so it can install the rule
    /// from its own account.
    #[serde(default)]
    pub user_is_admin: bool,
}

/// One step of installing the rule: what to do, and the command to paste
/// for it, if any -- each in a block of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallStep {
    pub text: String,
    pub command: Option<String>,
}

impl SudoersRule {
    /// The administrator to switch to first, when the daemon's own user is
    /// not one and one is known.
    pub fn switch_to(&self) -> Option<&str> {
        if self.user_is_admin {
            None
        } else {
            self.admins.first().map(String::as_str)
        }
    }

    /// The install as steps a person runs one at a time -- the same wording
    /// the L1 Mac tab's `installSteps` uses. `su - <admin>` is a step of its
    /// own: pasted together with the install, `su`'s password prompt
    /// swallows the typed-ahead lines and opens a shell that ran nothing.
    pub fn install_steps(&self) -> Vec<InstallStep> {
        let step = |text: String, command: Option<String>| InstallStep { text, command };
        match self.switch_to() {
            Some(admin) => vec![
                step(format!("Run this alone and enter {admin}'s password:"), Some(format!("su - {admin}"))),
                step("Then, in that shell, paste:".into(), Some(self.install.clone())),
                step("Then `exit`, and Refresh.".into(), None),
            ],
            None if self.user_is_admin => vec![step(
                "This checks the rule with `visudo -cf` before installing it, root-owned and read-only:".into(),
                Some(self.install.clone()),
            )],
            None => vec![step(
                "This checks the rule with `visudo -cf` before installing it, root-owned and read-only. \
                 Run it from an administrator account:"
                    .into(),
                Some(self.install.clone()),
            )],
        }
    }
}

/// One journaled power-mode change.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PowerModeChange {
    pub at: chrono::DateTime<chrono::Utc>,
    pub by: String,
    pub from_ac: Option<PowerMode>,
    pub from_battery: Option<PowerMode>,
    pub to: PowerMode,
    pub message: String,
}

/// The daemon answering, and where it keeps its state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonFacts {
    pub version: String,
    pub pid: u32,
    pub started_at: chrono::DateTime<chrono::Utc>,
    pub root: String,
    pub store: StoreFacts,
    /// The control socket, relative to `root` when it sits under it -- a
    /// deep root puts it in the temporary directory instead, and then this
    /// is that absolute path.
    pub socket: String,
    pub interfaces: Vec<InterfaceFacts>,
    /// The instance's default runtime adapter, `daemon.default_runtime`.
    pub runtime: String,
    /// The herdr session the daemon's own runtime calls go to, from its
    /// `HERDR_SESSION`. `null` when the runtime is not herdr or none is set.
    pub herdr_session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoreFacts {
    /// The instance's task-store adapter, `daemon.task_store`.
    pub kind: String,
    /// The daemon's database, relative to `root`.
    pub path: String,
    /// `null` when the file could not be read.
    pub size_bytes: Option<u64>,
}

pub use factory_infrastructure::interfaces::InterfaceFacts;

/// One declared AI account and every agent it serves. Never a value: `env`
/// is the name of the variable an api-key provider's key lives in, as the
/// config wrote it, and nothing ever reads the variable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRow {
    pub name: String,
    pub vendor: String,
    pub kind: factory_composition::config::ProviderKind,
    pub plan: Option<String>,
    pub env: Option<String>,
    pub agents: Vec<ProviderAgent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<ProviderWindow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_runs: Vec<ProviderRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_unknown: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderWindow {
    pub window_minutes: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_percent: Option<f64>,
    pub resets_at: String,
    /// When the runtime sampled the reading (`SessionUsage::sampled_at`).
    pub sampled_at: chrono::DateTime<chrono::Utc>,
    /// The runtime did not say when it sampled, so `sampled_at` is when
    /// Factory asked -- and the reading is never called fresh.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sample_time_estimated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_quality: Option<String>,
    /// How the change that ended at this reading was charged: to one run
    /// (`direct`) or split across several (`apportioned`). Fixed by the
    /// interval the reading closed, not by who is running now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<factory_process::usage::PlanShareAttribution>,
    /// Why that change could not be attributed, when it could not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_unknown: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trend_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unknown: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRun {
    pub run_id: String,
    pub task_id: String,
    pub scope: String,
    pub agent: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderAgent {
    pub scope: String,
    pub agent: String,
    pub harness: String,
    /// `agent` when the agent's own `provider:` chose this account,
    /// `harness` when its harness's default did.
    pub via: factory_composition::config::ProviderVia,
}

/// A model agent no provider claims. Not an error: it tells a person what
/// to declare next. `shell` agents are never listed -- they make no model
/// call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnassignedAgent {
    pub scope: String,
    pub agent: String,
    pub harness: String,
}

/// How big a scope is on disk, for the site plan's hall footprint. The
/// prototype this is ported from sized a hall as `2.6 + sqrt(k) * 0.85`
/// where `k` is the codebase's megabytes; this is where `k` comes from.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeFootprint {
    pub name: String,
    /// `None` when the scope's directory could not be read -- gone, or a
    /// permission the daemon does not have. A hall with no footprint is drawn
    /// at a default size and says so, rather than claiming a number nobody
    /// measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// The scope's top-level entries -- a directory, or every loose file in
    /// the root as one entry -- largest first, for the site plan to treemap
    /// onto the hall's floor. Empty both when `size_bytes` is `None` (the
    /// scope could not be walked, so there is nothing to show) and when it is
    /// genuinely `Some(0)` (walked, and there was nothing there): the two
    /// stay tellable apart by `size_bytes` alone, the way they already were
    /// before this field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub areas: Vec<ScopeArea>,
    /// Whether the walk that produced `size_bytes` and `areas` stopped at
    /// `ENTRY_CAP` before it finished the tree. A truncated walk's numbers
    /// are a lower bound, not a measurement -- enough to size a hall next to
    /// its neighbours, not enough for the floor's proportions to be trusted,
    /// so the hall has to say "partial" rather than draw them as exact.
    pub truncated: bool,
    /// The same walk's counts, gathered into the shape the size mapping
    /// takes: files, source files, bytes and the directories holding them.
    /// `bytes` and `truncated` repeat what is above rather than being read
    /// from it, so that `building::size_score` has one whole input and no
    /// caller can hand it half of one.
    #[serde(default)]
    pub metrics: RepoMetrics,
    /// What that size makes the building: its tier, its floors, its footprint
    /// in tenths of a grid unit, and the window bays on a face. Structure
    /// only -- nothing here moves when a run starts.
    pub shape: Shape,
    /// What Factory is doing in the scope right now.
    pub activity: Activity,
    /// What that activity lights: how far up the building, what the roof
    /// beacon says, how fast it beats. Emissive only -- no dimensions.
    pub cues: Cues,
    /// How many files of each family the same walk counted (`#413`).
    #[serde(default)]
    pub makeup: Makeup,
    /// Which building the scope is drawn as, and where that came from.
    #[serde(default)]
    pub building: Building,
}

/// One run the site plan shows (`#413`): open, or ended a moment ago so that a
/// page just opened can still show the trip back.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteRun {
    pub run_id: String,
    pub task_id: String,
    pub task_title: String,
    pub scope: String,
    pub agent: String,
    pub status: RunStatus,
    /// What started it, as `Trigger` writes it.
    pub trigger: String,
    pub started_at: chrono::DateTime<chrono::Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The scope that asked for it. `None` is a person, a schedule, or nobody
    /// on record -- all of which come in through the main gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<String>,
}

/// One instance of an agent, as the site plan shows it (`#493`): an open run,
/// or a standing instance, or both in one when the run is carried out in the
/// standing instance's own session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SiteInstance {
    /// The standing instance's id (`shop/keeper#2`), else the run's.
    pub id: String,
    pub scope: String,
    pub agent: String,
    /// Which standing instance it is, counted from 1. Absent for a run in a
    /// session of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<u32>,
    /// The run it is carrying out, or a standing instance's own work (`#476`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<InstanceRun>,
    pub doing: InstanceDoing,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since: Option<factory_kernel::session_observation::StateSince>,
    /// Why it is not up, when something went wrong.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The folder of its scope it works in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Workplace>,
    /// Why that is not known, for one that is up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_place: Option<NoPlace>,
    /// The other folders it has changed, the newest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub touched: Vec<String>,
}

/// The open run of an instance, and its task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceRun {
    pub run_id: String,
    pub task_id: String,
    pub task_title: String,
    pub status: RunStatus,
}

/// What an instance is doing. For a run, what the run says; for a standing
/// instance, what its session was last seen doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceDoing {
    Starting,
    Working,
    /// Waiting for an answer.
    Waiting,
    /// A run being checked.
    Checking,
    /// Up, and waiting for its next message.
    Resting,
    /// Up, and nobody says what it is doing.
    Up,
    /// It should be up, and its start went wrong.
    Failed,
    /// It should be up, and its session is gone.
    Lost,
    /// Not running, and nothing is wrong with that.
    Down,
}

pub use factory_process::workplaces::{NoPlace, Workplace};

/// One top-level entry of a scope's root, as the floor treemap draws it. A
/// directory keeps its own name; every file lying loose in the root -- a
/// `Cargo.toml`, a `README.md` -- is one entry rather than one per file, and
/// is named for what it is rather than invented as a directory that does not
/// exist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScopeArea {
    pub name: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteFootprint {
    pub scopes: Vec<ScopeFootprint>,
    /// Runs that are open, then runs that ended in the last few minutes.
    #[serde(default)]
    pub runs: Vec<SiteRun>,
    /// Everybody: each open run and each standing instance, once (`#493`).
    #[serde(default)]
    pub instances: Vec<SiteInstance>,
}

pub use factory_kernel::{ProductionBin, ProductionBucket, ProductionFact as Production};

#[cfg(test)]
mod tests {
    #[test]
    fn signpost_fact_adapter_preserves_legacy_json_and_validates_metric_identity() {
        let row = factory_kernel::SignpostObservation {
            scenario: "slow-year".into(),
            metric: "fail_rate".into(),
            reason: "4 is above 2".into(),
        };
        let wire = TriggeredSignpost::try_from(row.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(&wire).unwrap(),
            serde_json::to_value(row).unwrap()
        );
        assert!(
            TriggeredSignpost::try_from(factory_kernel::SignpostObservation {
                scenario: "x".into(),
                metric: "bad metric".into(),
                reason: "x".into()
            })
            .is_err()
        );
        let request: Request =
            serde_json::from_value(serde_json::json!({"op":"signposts"})).unwrap();
        assert!(matches!(request, Request::Signposts));
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({"op":"signposts"})
        );
    }

    use super::*;

    #[test]
    fn budget_wire_defaults_to_scope_and_remains_read_only() {
        let env: Envelope = serde_json::from_str(r#"{"op":"budget","params":{}}"#).unwrap();
        assert!(matches!(
            env.request,
            Request::Budget {
                scope: None,
                group_by: factory_process::usage::CostGroupBy::Scope
            }
        ));
        let env: Envelope = serde_json::from_str(
            r#"{"op":"budget","params":{"scope":"work","group_by":"workflow"}}"#,
        )
        .unwrap();
        assert!(matches!(
            env.request,
            Request::Budget {
                scope: Some(_),
                group_by: factory_process::usage::CostGroupBy::Workflow
            }
        ));
    }

    // `flatten` over an adjacently tagged enum routes through a content buffer,
    // which is a rough edge in serde. Prove it round-trips before anything is
    // built on top of it.
    #[test]
    fn an_envelope_carries_a_request_and_a_token() {
        let json = r#"{"op":"task.list","params":{},"token":"abc"}"#;
        let env: Envelope = serde_json::from_str(json).expect("envelope parses");
        assert_eq!(env.token.as_deref(), Some("abc"));
        assert!(matches!(env.request, Request::TaskList(_)));

        let back = serde_json::to_string(&env).unwrap();
        let again: Envelope = serde_json::from_str(&back).unwrap();
        assert_eq!(again.token.as_deref(), Some("abc"));
        assert!(matches!(again.request, Request::TaskList(_)));
    }

    #[test]
    fn a_request_without_a_token_still_parses() {
        let env: Envelope = serde_json::from_str(r#"{"op":"status"}"#).expect("no token is fine");
        assert!(env.token.is_none());
        assert!(matches!(env.request, Request::Status));
    }

    #[test]
    fn a_runtime_connection_request_is_a_read_without_parameters() {
        let env: Envelope =
            serde_json::from_str(r#"{"op":"runtime.connections"}"#).expect("request parses");
        assert!(matches!(env.request, Request::RuntimeConnections));
    }

    #[test]
    fn an_environment_request_is_a_read_without_parameters() {
        let env: Envelope =
            serde_json::from_str(r#"{"op":"environment"}"#).expect("request parses");
        assert!(matches!(env.request, Request::Environment));
    }

    #[test]
    fn a_backup_restore_request_carries_the_snapshot_and_new_root() {
        let json = r#"{"op":"backup.restore","params":{"snapshot":"factory-backup-demo-20260925T030000Z.tar.zst","into":"/tmp/restored"}}"#;
        let env: Envelope = serde_json::from_str(json).expect("request parses");
        assert!(matches!(
            &env.request,
            Request::BackupRestore { snapshot, into, identity: None }
                if snapshot.ends_with(".tar.zst") && into == &PathBuf::from("/tmp/restored")
        ));
        let back = serde_json::to_string(&env).unwrap();
        let again: Envelope = serde_json::from_str(&back).unwrap();
        assert!(matches!(again.request, Request::BackupRestore { .. }));
    }

    /// `#152`: an identity is opt in on the wire, and old clients that never
    /// send one still parse.
    #[test]
    fn backup_verify_and_restore_carry_an_optional_identity_path() {
        let json = r#"{"op":"backup.verify","params":{"snapshot":"s.tar.zst.age","identity":"/home/me/key.txt"}}"#;
        let env: Envelope = serde_json::from_str(json).expect("request parses");
        assert!(matches!(
            &env.request,
            Request::BackupVerify { snapshot: Some(s), identity: Some(path) }
                if s == "s.tar.zst.age" && path == &PathBuf::from("/home/me/key.txt")
        ));

        let no_identity: Envelope =
            serde_json::from_str(r#"{"op":"backup.verify","params":{}}"#).unwrap();
        assert!(matches!(
            no_identity.request,
            Request::BackupVerify {
                snapshot: None,
                identity: None
            }
        ));

        let restore_json = r#"{"op":"backup.restore","params":{"snapshot":"s.tar.zst.age","into":"/tmp/r","identity":"/home/me/key.txt"}}"#;
        let restore: Envelope = serde_json::from_str(restore_json).unwrap();
        assert!(matches!(
            &restore.request,
            Request::BackupRestore { identity: Some(path), .. } if path == &PathBuf::from("/home/me/key.txt")
        ));
    }

    #[test]
    fn a_knowledge_request_is_a_read_without_parameters() {
        // What an older CLI, in a sandbox image say, still sends.
        let env: Envelope = serde_json::from_str(r#"{"op":"knowledge"}"#).expect("request parses");
        assert!(matches!(env.request, Request::Knowledge(None)));
        for empty in [r#"{"op":"knowledge","params":{}}"#, r#"{"op":"knowledge","params":null}"#, r#"{"op":"knowledge","token":"t"}"#] {
            let env: Envelope = serde_json::from_str(empty).expect(empty);
            let view = match env.request {
                Request::Knowledge(view) => view.unwrap_or_default(),
                other => panic!("{other:?}"),
            };
            assert_eq!(view, KnowledgeView::default(), "{empty}");
        }
        let env: Envelope =
            serde_json::from_str(r#"{"op":"knowledge","params":{"scope":"shop","own":true}}"#).unwrap();
        assert!(matches!(&env.request, Request::Knowledge(Some(KnowledgeView { scope: Some(s), own: true })) if s == "shop"));
        assert_eq!(
            serde_json::to_value(Request::Knowledge(None)).unwrap(),
            serde_json::json!({"op":"knowledge","params":null})
        );
    }

    #[test]
    fn a_benchmarks_request_is_a_read_without_parameters() {
        let env: Envelope = serde_json::from_str(r#"{"op":"benchmarks"}"#).expect("request parses");
        assert!(matches!(env.request, Request::Benchmarks));
    }

    #[test]
    fn a_datasets_request_is_a_read_without_parameters() {
        let env: Envelope = serde_json::from_str(r#"{"op":"datasets"}"#).expect("request parses");
        assert!(matches!(env.request, Request::Datasets));
    }

    #[test]
    fn a_dashboard_request_defaults_scope_to_none_and_reads_it_when_given() {
        let env: Envelope =
            serde_json::from_str(r#"{"op":"dashboard","params":{}}"#).expect("no scope is fine");
        assert!(matches!(env.request, Request::Dashboard { scope: None }));

        let env: Envelope = serde_json::from_str(r#"{"op":"dashboard","params":{"scope":"demo"}}"#)
            .expect("request parses");
        assert!(matches!(env.request, Request::Dashboard { scope: Some(s) } if s == "demo"));
    }

    #[test]
    fn dashboard_set_and_reset_require_a_scope_named_exactly() {
        let env: Envelope = serde_json::from_str(
            r#"{"op":"dashboard.set","params":{"scope":"demo","tiles":[{"view":"kpis","size":"s"}]}}"#,
        )
        .expect("request parses");
        match &env.request {
            Request::DashboardSet { scope, tiles } => {
                assert_eq!(scope, "demo");
                assert_eq!(tiles.len(), 1);
                assert_eq!(
                    tiles[0].view,
                    Some(factory_composition::dashboard::ViewId::Kpis)
                );
            }
            other => panic!("wrong request: {other:?}"),
        }
        let back = serde_json::to_string(&env).unwrap();
        let again: Envelope = serde_json::from_str(&back).unwrap();
        assert!(matches!(again.request, Request::DashboardSet { .. }));

        // No default: unlike the read, a write must name which scope's own
        // block this is.
        let missing_scope = serde_json::from_str::<Envelope>(
            r#"{"op":"dashboard.set","params":{"tiles":[{"view":"kpis","size":"s"}]}}"#,
        );
        assert!(missing_scope.is_err());

        let env: Envelope =
            serde_json::from_str(r#"{"op":"dashboard.reset","params":{"scope":"demo"}}"#)
                .expect("request parses");
        assert!(matches!(env.request, Request::DashboardReset { scope } if scope == "demo"));
        let missing_scope =
            serde_json::from_str::<Envelope>(r#"{"op":"dashboard.reset","params":{}}"#);
        assert!(missing_scope.is_err());
    }

    #[test]
    fn a_dashboard_payload_carries_null_tiles_and_the_source_on_the_wire() {
        let payload = Payload::Dashboard {
            tiles: None,
            source: None,
            page_scopes: Default::default(),
        };
        let json = serde_json::to_value(&payload).unwrap();
        assert_eq!(json["kind"], "dashboard");
        assert_eq!(json["tiles"], serde_json::Value::Null);
        assert_eq!(
            json["source"],
            serde_json::Value::Null,
            "never a magic string like \"default\""
        );

        let tile = factory_composition::dashboard::Tile {
            metric: Some(factory_assurance::metrics::MetricId::new("throughput_week").unwrap()),
            view: None,
            page: None,
            size: factory_composition::dashboard::TileSize::S,
        };
        let payload = Payload::Dashboard {
            tiles: Some(vec![tile]),
            source: Some("demo".into()),
            page_scopes: Default::default(),
        };
        let json = serde_json::to_value(&payload).unwrap();
        assert_eq!(json["source"], "demo");
        assert_eq!(json["tiles"][0]["metric"], "throughput_week");
        assert_eq!(json["tiles"][0]["size"], "s");
        assert!(
            json["tiles"][0].get("view").is_none(),
            "view is omitted, not null, when absent"
        );
        assert!(json.get("page_scopes").is_none(), "absent with no page tile");
    }

    #[test]
    fn page_requests_parse_from_the_wire_and_publish_carries_text_not_bytes() {
        let env: Envelope = serde_json::from_str(
            r#"{"op":"page.publish","params":{"name":"radar","html":"<p>hi</p>","data":{"n":1}}}"#,
        )
        .expect("request parses");
        match env.request {
            Request::PagePublish { scope, name, title, html, data } => {
                assert_eq!((scope, name.as_str(), title, html.as_str()), (None, "radar", None, "<p>hi</p>"));
                assert_eq!(data, Some(serde_json::json!({"n": 1})));
            }
            other => panic!("{other:?}"),
        }
        let env: Envelope = serde_json::from_str(
            r#"{"op":"page.content","params":{"scope":"demo","name":"radar"}}"#,
        )
        .unwrap();
        assert!(matches!(env.request, Request::PageContent { part: PagePart::Html, version: None, .. }));
        let env: Envelope = serde_json::from_str(r#"{"op":"pages","params":{}}"#).unwrap();
        assert!(matches!(env.request, Request::Pages { scope: None }));
        assert_eq!(Request::PageRollback { scope: "a".into(), name: "b".into(), version: "c".into() }.level(), RouteLevel::L4);
    }

    #[test]
    fn a_dataset_request_names_the_dataset() {
        let env: Envelope =
            serde_json::from_str(r#"{"op":"dataset","params":{"name":"registration"}}"#)
                .expect("request parses");
        assert!(matches!(env.request, Request::Dataset { name } if name == "registration"));
    }

    #[test]
    fn a_dataset_create_request_round_trips() {
        let json = r#"{"op":"dataset.create","params":{"name":"registration","description":"d","scope":"demo"}}"#;
        let env: Envelope = serde_json::from_str(json).expect("request parses");
        match &env.request {
            Request::DatasetCreate {
                name,
                description,
                scope,
            } => {
                assert_eq!(scope.as_deref(), Some("demo"));
                assert_eq!(name, "registration");
                assert_eq!(description.as_deref(), Some("d"));
            }
            other => panic!("wrong request: {other:?}"),
        }
        let back = serde_json::to_string(&env).unwrap();
        let again: Envelope = serde_json::from_str(&back).unwrap();
        assert!(matches!(again.request, Request::DatasetCreate { .. }));
    }

    #[test]
    fn a_bench_run_start_request_keeps_only_the_agent_names() {
        let json = r#"{"op":"bench.run","params":{"dataset":"registration","agents":["builder"],"attempts":2,"concurrency":2}}"#;
        let env: Envelope = serde_json::from_str(json).expect("request parses");
        match env.request {
            Request::BenchRunStart {
                dataset,
                agents,
                attempts,
                concurrency,
                cases,
                note,
            } => {
                assert_eq!(note, None);
                assert_eq!(dataset, "registration");
                assert_eq!(agents, vec!["builder".to_string()]);
                assert_eq!(attempts, Some(2));
                assert_eq!(concurrency, Some(2));
                assert_eq!(cases, None);
            }
            other => panic!("wrong request: {other:?}"),
        }
    }

    #[test]
    fn a_bench_runs_request_narrows_by_an_optional_dataset() {
        let env: Envelope =
            serde_json::from_str(r#"{"op":"bench.runs","params":{}}"#).expect("no dataset is fine");
        assert!(matches!(env.request, Request::BenchRuns { dataset: None }));
        let env: Envelope =
            serde_json::from_str(r#"{"op":"bench.runs","params":{"dataset":"registration"}}"#)
                .expect("request parses");
        assert!(
            matches!(env.request, Request::BenchRuns { dataset: Some(d) } if d == "registration")
        );
    }

    #[test]
    fn cancel_and_clean_take_an_optional_agent_and_a_plan_reads_like_a_start() {
        let parse = |json: &str| {
            serde_json::from_str::<Envelope>(json)
                .expect("request parses")
                .request
        };
        assert!(matches!(
            parse(r#"{"op":"bench.cancel","params":{"id":"r1"}}"#),
            Request::BenchRunCancel { agent: None, .. }
        ));
        assert!(matches!(
            parse(r#"{"op":"bench.clean","params":{"id":"r1","agent":"builder"}}"#),
            Request::BenchRunClean { agent: Some(a), .. } if a == "builder"
        ));
        assert!(matches!(
            parse(
                r#"{"op":"bench.plan","params":{"dataset":"registration","agents":["builder"],"attempts":3}}"#
            ),
            Request::BenchRunPlan {
                attempts: Some(3),
                cases: None,
                ..
            }
        ));
    }

    #[test]
    fn a_datasets_payload_carries_the_wire_fields_the_issue_names() {
        let response = Response::ok(Payload::Datasets {
            root: "/inst/.factory/datasets".into(),
            datasets: vec![factory_assurance::dataset::DatasetSummary {
                name: "registration".into(),
                description: Some("Registering a scope".into()),
                scope: Some("demo".into()),
                revision: 3,
                cases: 2,
                gated: 1,
                findings: vec![],
            }],
        });
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(
            json.pointer("/data/kind")
                .and_then(serde_json::Value::as_str),
            Some("datasets")
        );
        assert_eq!(
            json.pointer("/data/datasets/0/name")
                .and_then(serde_json::Value::as_str),
            Some("registration")
        );
        assert_eq!(
            json.pointer("/data/datasets/0/scope")
                .and_then(serde_json::Value::as_str),
            Some("demo")
        );
        assert_eq!(
            json.pointer("/data/datasets/0/revision")
                .and_then(serde_json::Value::as_u64),
            Some(3)
        );
    }

    #[test]
    fn a_bench_run_payload_carries_the_result_aggregation() {
        use factory_assurance::bench::{BenchAttempt, BenchResult, BenchRun, Verdict};
        let mut attempt =
            BenchAttempt::pending("a1".into(), "add-scope".into(), "builder".into(), 1);
        attempt.verdict = Some(Verdict::Pass);
        let dataset = factory_assurance::dataset::Dataset::new("registration", None);
        let mut run = BenchRun::of_version("r1".into(), &dataset, chrono::Utc::now());
        run.attempts = vec![attempt];
        let results: Vec<BenchResult> = run.results();
        let response = Response::ok(Payload::BenchRun { run, results });
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(
            json.pointer("/data/kind")
                .and_then(serde_json::Value::as_str),
            Some("bench_run")
        );
        assert_eq!(
            json.pointer("/data/run/status")
                .and_then(serde_json::Value::as_str),
            Some("done")
        );
        assert!(json.pointer("/data/results/0/resolve_rate").is_some());
    }

    #[test]
    fn a_knowledge_payload_carries_the_wire_fields_the_issue_names() {
        let response = Response::ok(Payload::Knowledge {
            root: "/inst/.factory/knowledge".into(),
            present: true,
            legacy: None,
            pages: vec![factory_assurance::knowledge::Page {
                id: "partners/acme".into(),
                title: "Acme GmbH".into(),
                frontmatter: true,
                area: Some("partners".into()),
                status: Some("current".into()),
                updated: Some("2026-09-01".into()),
                sources: 2,
                links: vec!["partners/jane-doe".into()],
                gaps: vec!["example.club".into()],
                backlinks: vec!["company/pricing".into()],
                tags: vec!["pricing".into()],
                documents: vec!["documents/acme-contract.pdf".into()],
                scope: Some("shop".into()),
            }],
            tags: vec![factory_assurance::knowledge::Tag {
                name: "pricing".into(),
                pages: vec!["partners/acme".into()],
            }],
            documents: vec![factory_assurance::knowledge::Document {
                id: "documents/acme-contract.pdf".into(),
                ext: "pdf".into(),
                bytes: 48213,
                referenced_by: vec!["partners/acme".into()],
                scope: None,
            }],
            gaps: vec![factory_assurance::knowledge::Gap {
                target: "example.club".into(),
                from: vec!["partners/acme".into(), "partners/jane-doe".into()],
            }],
            findings: vec![factory_assurance::knowledge::Finding {
                kind: factory_assurance::knowledge::FindingKind::Unsourced,
                note: "partners/jane-doe".into(),
                detail: "no sources in frontmatter".into(),
            }],
            outside: Vec::new(),
        });
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(
            json.pointer("/data/kind")
                .and_then(serde_json::Value::as_str),
            Some("knowledge")
        );
        assert_eq!(
            json.pointer("/data/pages/0/id")
                .and_then(serde_json::Value::as_str),
            Some("partners/acme")
        );
        assert_eq!(
            json.pointer("/data/tags/0/name")
                .and_then(serde_json::Value::as_str),
            Some("pricing")
        );
        assert_eq!(
            json.pointer("/data/documents/0/id")
                .and_then(serde_json::Value::as_str),
            Some("documents/acme-contract.pdf")
        );
        assert_eq!(
            json.pointer("/data/gaps/0/target")
                .and_then(serde_json::Value::as_str),
            Some("example.club")
        );
        assert_eq!(
            json.pointer("/data/findings/0/kind")
                .and_then(serde_json::Value::as_str),
            Some("unsourced")
        );
        // Additive: an owner is named, and nothing empty is sent at all.
        assert_eq!(json.pointer("/data/pages/0/scope"), Some(&serde_json::json!("shop")));
        assert!(json.pointer("/data/documents/0/scope").is_none());
        assert!(json.pointer("/data/outside").is_none());
    }

    #[test]
    fn a_knowledge_import_request_parses_with_its_optional_fields_defaulted() {
        let env: Envelope = serde_json::from_str(
            r#"{"op":"knowledge.import","params":{"source":"/tmp/import-me"}}"#,
        )
        .expect("request parses");
        assert!(matches!(
            env.request,
            Request::KnowledgeImport {
                into: None,
                overwrite: false,
                ..
            }
        ));
    }

    #[test]
    fn a_knowledge_write_result_carries_the_wire_shape_the_issue_names() {
        let response = Response::ok(Payload::KnowledgeWrite {
            copied: vec!["documents/x.pdf".into()],
            skipped_existing: vec![],
            skipped_hidden: vec![],
            refused: vec![factory_assurance::knowledge::Refusal {
                path: None,
                reason: "a source under data/secrets/ is never read".into(),
            }],
            truncated: false,
        });
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(
            json.pointer("/data/copied/0")
                .and_then(serde_json::Value::as_str),
            Some("documents/x.pdf")
        );
        assert!(
            json.pointer("/data/refused/0/path").is_none(),
            "a secret-source refusal must not carry even a null path field"
        );
    }

    #[test]
    fn a_benchmarks_payload_carries_the_wire_fields_the_issue_names() {
        let response = Response::ok(Payload::Benchmarks {
            configurations: vec![Configuration {
                harness: "claude-code".into(),
                model: Some("opus".into()),
                model_source: Some("args".into()),
                flags: vec!["--permission-mode …".into(), "--yolo".into()],
                sandbox: "none".into(),
                agents: vec![factory_assurance::benchmark::ConfiguredAgent {
                    scope: "projects/demo".into(),
                    agent: "builder".into(),
                    lifetime: "temporary".into(),
                    declared: true,
                }],
                missing: vec![
                    "harness version".into(),
                    "tool surface".into(),
                    "context policy".into(),
                    "retry budget".into(),
                ],
                pinned: false,
            }],
        });
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(
            json.pointer("/data/kind")
                .and_then(serde_json::Value::as_str),
            Some("benchmarks")
        );
        assert_eq!(
            json.pointer("/data/configurations/0/harness")
                .and_then(serde_json::Value::as_str),
            Some("claude-code")
        );
        assert_eq!(
            json.pointer("/data/configurations/0/agents/0/scope")
                .and_then(serde_json::Value::as_str),
            Some("projects/demo")
        );
        assert_eq!(
            json.pointer("/data/configurations/0/pinned")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
    }

    #[test]
    fn a_runtime_diagnostic_flattens_into_one_wire_card() {
        let response = Response::ok(Payload::RuntimeConnections {
            runtimes: vec![RuntimeConnectionView {
                runtime: "bare".into(),
                source: "builtin".into(),
                description: "bare runtime".into(),
                scopes: vec!["demo".into()],
                checked_at: chrono::Utc::now(),
                diagnostic: RuntimeConnectionDiagnostic::unsupported(),
            }],
        });
        let json = serde_json::to_value(response).unwrap();
        assert_eq!(
            json.pointer("/data/kind")
                .and_then(serde_json::Value::as_str),
            Some("runtime_connections")
        );
        assert_eq!(
            json.pointer("/data/runtimes/0/state")
                .and_then(serde_json::Value::as_str),
            Some("unsupported")
        );
        assert_eq!(
            json.pointer("/data/runtimes/0/scopes/0")
                .and_then(serde_json::Value::as_str),
            Some("demo")
        );
    }

    #[test]
    fn a_request_with_params_survives_the_flatten() {
        let json = r#"{"op":"task.get","params":{"id":"t1"},"token":"t"}"#;
        let env: Envelope = serde_json::from_str(json).unwrap();
        match env.request {
            Request::TaskGet { id } => assert_eq!(id, "t1"),
            other => panic!("wrong request: {other:?}"),
        }
    }

    #[test]
    fn an_agent_configuration_request_round_trips_every_declaration_field() {
        let json = r#"{"op":"agent.configure","params":{"scope":"demo","agent":{"name":"reviewer","harness":"pi","lifetime":"permanent","role":"foreman","autostart":false,"args":["--model","local model"],"sandbox":"docker"}}}"#;
        let env: Envelope = serde_json::from_str(json).unwrap();
        match &env.request {
            Request::AgentConfigure { scope, agent } => {
                assert_eq!(scope, "demo");
                assert_eq!(agent.name(), "reviewer");
                assert_eq!(agent.harness, "pi");
                assert_eq!(agent.args, vec!["--model", "local model"]);
                assert!(!agent.autostart());
                assert_eq!(agent.sandbox, factory_composition::config::Sandbox::Docker);
            }
            other => panic!("wrong request: {other:?}"),
        }
        let back = serde_json::to_string(&env).unwrap();
        let again: Envelope = serde_json::from_str(&back).unwrap();
        assert!(matches!(again.request, Request::AgentConfigure { .. }));
    }

    #[test]
    fn an_agent_deletion_request_names_its_scope_and_declaration() {
        let json = r#"{"op":"agent.delete","params":{"scope":"demo","name":"reviewer"}}"#;
        let env: Envelope = serde_json::from_str(json).unwrap();
        assert!(matches!(
            env.request,
            Request::AgentDelete { scope, name }
                if scope == "demo" && name == "reviewer"
        ));
    }

    /// The two lines `factory task turn-ended` actually wrote to a socket
    /// when a real `claude` 2.1.280 fired Factory's generated hooks -- one
    /// normal turn, one ended on an API error (an unknown `--model`) -- so
    /// the daemon's side is held to the wire the CLI speaks, not to a shape
    /// either side only assumed.
    #[test]
    fn a_turn_end_as_the_real_hook_sent_it_parses() {
        use factory_process::task::TurnEndEvent;
        let stop = r#"{"op":"task.turn_ended","params":{"id":"task-e2e","turn":{"event":"stop","pending_background":0,"last_message":"pong","token":"secret-run-token"}},"token":"secret-run-token"}"#;
        let failure = r#"{"op":"task.turn_ended","params":{"id":"task-e2e","turn":{"event":"stop_failure","pending_background":0,"error":"model_not_found","last_message":"There's an issue with the selected model (claude-no-such-model-9). It may not exist or you may not have access to it. Run --model to pick a different model.","token":"secret-run-token"}},"token":"secret-run-token"}"#;

        let envelope: Envelope = serde_json::from_str(stop).unwrap();
        assert_eq!(envelope.token.as_deref(), Some("secret-run-token"));
        let Request::TaskTurnEnded { id, turn } = envelope.request else {
            panic!("not a turn end");
        };
        assert_eq!(id, "task-e2e");
        assert_eq!(turn.event, TurnEndEvent::Stop);
        assert_eq!(turn.last_message.as_deref(), Some("pong"));
        assert_eq!(turn.token.as_deref(), Some("secret-run-token"));

        let Request::TaskTurnEnded { turn, .. } =
            serde_json::from_str::<Envelope>(failure).unwrap().request
        else {
            panic!("not a turn end");
        };
        assert_eq!(turn.event, TurnEndEvent::StopFailure);
        assert_eq!(turn.error.as_deref(), Some("model_not_found"));
        assert!(
            turn.error_details.is_none(),
            "not every StopFailure carries details"
        );
    }

    /// The issue's own example, key for key: this shape is the contract the
    /// L1 page is built against, so the test is the example itself rather
    /// than a paraphrase of it. The only addition is `kind`, which every
    /// payload carries.
    const INFRASTRUCTURE_EXAMPLE: &str = r#"{
      "kind": "infrastructure",
      "host": {
        "hostname": "factory-mac",
        "model": "Mac17,7",
        "chip": "Apple M5 Max",
        "cores": 18,
        "memory_bytes": 68719476736,
        "os": "macOS 26.6.1",
        "arch": "aarch64",
        "uptime_seconds": 864000,
        "load": [2.1, 1.8, 1.6],
        "disk": { "mount": "/", "total_bytes": 1995218165760, "free_bytes": 1539316654080 }
      },
      "daemon": {
        "version": "0.1.0",
        "pid": 4242,
        "started_at": "2026-09-24T08:00:00Z",
        "root": "/Users/factory/business-factory",
        "store": { "kind": "sqlite", "path": ".factory/factory.sqlite", "size_bytes": 12582912 },
        "socket": ".factory/factory.sock",
        "interfaces": [ { "kind": "cli" }, { "kind": "http", "bind": "192.168.188.92:8791" } ],
        "runtime": "herdr",
        "herdr_session": "factory"
      },
      "providers": [
        {
          "name": "claude-max",
          "vendor": "anthropic",
          "kind": "subscription",
          "plan": "Max 20x",
          "env": null,
          "agents": [ { "scope": "factory", "agent": "claude-code", "harness": "claude-code", "via": "harness" } ]
        }
      ],
      "unassigned": [ { "scope": "model-lab", "agent": "model-lab", "harness": "opencode" } ]
    }"#;

    fn infrastructure_example() -> Payload {
        use factory_composition::config::{ProviderKind, ProviderVia};
        Payload::Infrastructure {
            host: HostFacts {
                hostname: Some("factory-mac".into()),
                model: Some("Mac17,7".into()),
                chip: Some("Apple M5 Max".into()),
                cores: Some(18),
                memory_bytes: Some(68_719_476_736),
                os: Some("macOS 26.6.1".into()),
                arch: Some("aarch64".into()),
                uptime_seconds: Some(864_000),
                load: Some([2.1, 1.8, 1.6]),
                disk: Some(DiskFacts {
                    mount: "/".into(),
                    total_bytes: 1_995_218_165_760,
                    free_bytes: 1_539_316_654_080,
                }),
            },
            daemon: DaemonFacts {
                version: "0.1.0".into(),
                pid: 4242,
                started_at: "2026-09-24T08:00:00Z".parse().unwrap(),
                root: "/Users/factory/business-factory".into(),
                store: StoreFacts {
                    kind: "sqlite".into(),
                    path: ".factory/factory.sqlite".into(),
                    size_bytes: Some(12_582_912),
                },
                socket: ".factory/factory.sock".into(),
                interfaces: vec![
                    InterfaceFacts {
                        kind: "cli".into(),
                        bind: None,
                    },
                    InterfaceFacts {
                        kind: "http".into(),
                        bind: Some("192.168.188.92:8791".into()),
                    },
                ],
                runtime: "herdr".into(),
                herdr_session: Some("factory".into()),
            },
            providers: vec![ProviderRow {
                name: "claude-max".into(),
                vendor: "anthropic".into(),
                kind: ProviderKind::Subscription,
                plan: Some("Max 20x".into()),
                env: None,
                agents: vec![ProviderAgent {
                    scope: "factory".into(),
                    agent: "claude-code".into(),
                    harness: "claude-code".into(),
                    via: ProviderVia::Harness,
                }],
                windows: Vec::new(),
                active_runs: Vec::new(),
                usage_unknown: None,
            }],
            unassigned: vec![UnassignedAgent {
                scope: "model-lab".into(),
                agent: "model-lab".into(),
                harness: "opencode".into(),
            }],
            harnesses: vec![],
            codex_models: None,
        }
    }

    #[test]
    fn the_infrastructure_payload_is_the_issues_wire_shape_and_round_trips() {
        let expected: serde_json::Value = serde_json::from_str(INFRASTRUCTURE_EXAMPLE).unwrap();
        let written = serde_json::to_value(infrastructure_example()).unwrap();
        assert_eq!(
            written, expected,
            "serializes to exactly the documented shape"
        );

        let read: Payload = serde_json::from_value(expected.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(read).unwrap(),
            expected,
            "and reads back to it"
        );

        // Inside a response, where the page actually finds it.
        let response = serde_json::to_value(Response::ok(infrastructure_example())).unwrap();
        assert_eq!(
            response.pointer("/data/kind").and_then(|v| v.as_str()),
            Some("infrastructure")
        );
        assert_eq!(
            response
                .pointer("/data/providers/0/agents/0/via")
                .and_then(|v| v.as_str()),
            Some("harness")
        );
    }

    #[test]
    fn an_unreadable_host_fact_is_null_on_the_wire_never_missing() {
        let Payload::Infrastructure { daemon, .. } = infrastructure_example() else {
            unreachable!()
        };
        let payload = Payload::Infrastructure {
            host: HostFacts::default(),
            daemon: DaemonFacts {
                store: StoreFacts {
                    size_bytes: None,
                    ..daemon.store.clone()
                },
                herdr_session: None,
                ..daemon
            },
            providers: vec![ProviderRow {
                name: "openrouter".into(),
                vendor: "openrouter".into(),
                kind: factory_composition::config::ProviderKind::ApiKey,
                plan: None,
                env: Some("OPENROUTER_API_KEY".into()),
                agents: vec![],
                windows: Vec::new(),
                active_runs: Vec::new(),
                usage_unknown: None,
            }],
            unassigned: vec![],
            harnesses: vec![],
            codex_models: None,
        };
        let json = serde_json::to_value(&payload).unwrap();
        for field in [
            "hostname",
            "model",
            "chip",
            "cores",
            "memory_bytes",
            "os",
            "arch",
            "uptime_seconds",
            "load",
            "disk",
        ] {
            assert_eq!(
                json["host"].get(field),
                Some(&serde_json::Value::Null),
                "host.{field} is present and null, not left out"
            );
        }
        assert_eq!(
            json["daemon"]["store"].get("size_bytes"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(
            json["daemon"].get("herdr_session"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(
            json["providers"][0].get("plan"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(json["providers"][0]["kind"], "api-key");
        assert_eq!(json["providers"][0]["env"], "OPENROUTER_API_KEY");
        assert!(
            json["daemon"]["interfaces"][0].get("bind").is_none(),
            "a socket interface has no address, which is left out rather than null"
        );
        let back: Payload = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(serde_json::to_value(back).unwrap(), json);
    }

    #[test]
    fn the_infrastructure_request_is_a_bare_op() {
        let wire = serde_json::to_value(Envelope {
            request: Request::Infrastructure,
            token: None,
        })
        .unwrap();
        assert_eq!(wire["op"], "infrastructure");
        let env: Envelope = serde_json::from_str(r#"{"op":"infrastructure"}"#).unwrap();
        assert!(matches!(env.request, Request::Infrastructure));

        let wire = serde_json::to_value(Envelope {
            request: Request::Doctor,
            token: None,
        })
        .unwrap();
        assert_eq!(wire["op"], "doctor");
        let env: Envelope = serde_json::from_str(r#"{"op":"doctor"}"#).unwrap();
        assert!(matches!(env.request, Request::Doctor));
    }
}

#[cfg(test)]
mod route_level_tests {
    use super::*;

    fn parse(json: &str) -> Request {
        serde_json::from_str(json).expect("a request")
    }

    #[test]
    fn requests_are_filed_under_the_level_that_serves_them() {
        assert_eq!(parse(r#"{"op":"status"}"#).level(), RouteLevel::Router);
        assert_eq!(parse(r#"{"op":"adapters"}"#).level(), RouteLevel::Router);
        assert_eq!(parse(r#"{"op":"subscribe"}"#).level(), RouteLevel::Router);
        assert_eq!(parse(r#"{"op":"infrastructure"}"#).level(), RouteLevel::L1);
        assert_eq!(parse(r#"{"op":"secret.set","params":{"name":"x","metadata":{}}}"#).level(), RouteLevel::L2);
        assert_eq!(parse(r#"{"op":"agents"}"#).level(), RouteLevel::L3);
        assert_eq!(parse(r#"{"op":"task.get","params":{"id":"t"}}"#).level(), RouteLevel::L4);
        assert_eq!(parse(r#"{"op":"signposts"}"#).level(), RouteLevel::L5);
        assert_eq!(parse(r#"{"op":"policy","params":{}}"#).level(), RouteLevel::L6);
    }
}
