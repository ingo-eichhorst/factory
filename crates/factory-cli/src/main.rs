//! `factory` -- the command-line face of the daemon, and the thing a dispatched
//! agent calls to say how it is getting on.

mod bridge;
mod client;
mod learning;
mod observe;
mod work;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use factory_core::choice::Choice;
use factory_core::bench::{BenchAttempt, BenchResult, BenchRun, Verdict};
use factory_core::dataset::{Case, Dataset, DatasetFinding, DatasetSummary};
use factory_core::dependencies::{AttachmentKind, DependenciesReport};
use factory_core::event::Event;
use factory_core::goals::{self as goals_core, Band, CycleStatus, KrRef};
use factory_core::knowledge::FindingKind;
use factory_core::metrics::{MetricId, MetricsWindow, Unit};
use factory_core::operations::{self as ops, HealthWindow, OperationsReport};
use factory_core::policy::{self, ControlRef};
use factory_core::reporting_clock::{self, ClockDeadlineKind, ClockItemRef, ClockMark};
use factory_core::protocol::{
    Decision, GoalsReport, Password, Payload, PolicyControlDetail, PolicyReport, Request, Response, ScenarioPromoteResult, ScenarioResult, ScenariosReport,
};
use factory_core::scenario;
use factory_core::usage::{CostRowExt, TokenSumsExt};
use factory_core::run::{BlockSource, Run, RunStatus};
use factory_core::task::{
    CloseReason, CronSchedule, NewTask, RetryPolicy, Schedule, Task, TaskFilter, TaskPatch, TaskReport,
    TaskStatus,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use client::Client;

const BUILD_VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (",
    env!("FACTORY_GIT_SHA"),
    ")"
);

#[derive(Parser)]
#[command(name = "factory", about = "Talk to a Factory daemon", version = BUILD_VERSION)]
struct Cli {
    /// Instance root. Defaults to the nearest ancestor holding a .factory/.
    #[arg(long, global = true, env = "FACTORY_ROOT")]
    root: Option<PathBuf>,

    /// Control socket. Overrides everything else.
    #[arg(long, global = true)]
    socket: Option<PathBuf>,

    /// Reach the daemon over its http interface instead of the socket, as
    /// http://host:port. For an agent that cannot see the socket -- a run in
    /// an OpenShell sandbox, which Factory starts with FACTORY_URL set. The
    /// same request and token go to the same handler, so roles apply as over
    /// the socket. Without an agent's token it is refused: over http only a
    /// browser that has logged in is the owner.
    #[arg(long, global = true, env = "FACTORY_URL")]
    url: Option<String>,

    /// Print the daemon's answer as JSON.
    #[arg(long, global = true)]
    json: bool,

    /// Say which agent is calling. Factory sets FACTORY_TOKEN in every session
    /// it opens, so an agent rarely has to pass this.
    #[arg(long, global = true, env = "FACTORY_TOKEN", hide_env_values = true)]
    token: Option<String>,

    /// The same, read from a file, and it wins over FACTORY_TOKEN: for an
    /// agent whose commands may run in another session's environment.
    #[arg(long, global = true, value_name = "FILE")]
    token_file: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

impl Cli {
    fn token(&self) -> Result<Option<String>> {
        let Some(file) = &self.token_file else {
            return Ok(self.token.clone());
        };
        let token = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
        // An empty one would be read as the person at the keyboard.
        match token.trim() {
            "" => bail!("{} holds no token", file.display()),
            token => Ok(Some(token.to_string())),
        }
    }
}

#[derive(Subcommand)]
enum BridgeCommand {
    /// To Messages on this Mac, for a channel of kind `imessage`. The
    /// terminal needs Full Disk Access to read its database, and macOS asks
    /// once whether it may control Messages. One bridge per channel.
    Imessage(bridge::Options),
}

#[derive(Subcommand)]
enum Command {
    /// What the daemon is doing.
    Status,

    /// Carry a channel's messages to an app that only your own session may
    /// use, and your answers back. Keeps running; start it in a terminal of
    /// that session.
    #[command(subcommand)]
    Bridge(BridgeCommand),

    /// What a permanent agent does in its own conversation, as a task: it
    /// opens one when it starts something and closes it when it is done. Only
    /// that agent can say it, and only for its own session, which goes on
    /// whatever becomes of the task.
    #[command(subcommand)]
    Work(work::WorkCmd),

    /// Which adapters are registered, and where each came from.
    Adapters,
    /// The web interface's login: one password, the owner's.
    #[command(subcommand)]
    Login(LoginCmd),
    /// The scopes, their agents, and what each is doing right now.
    Agents,
    /// Every agent session on this host: those of agents Factory knows, with
    /// what each does and uses, and those of nobody it knows. Waits until each
    /// has said what it used.
    Observe {
        /// Only this scope and the scopes under it.
        #[arg(long)]
        scope: Option<String>,
        /// Instead: what is enforced for every agent, by whom, and what
        /// happened.
        #[arg(long)]
        access: bool,
    },
    /// L1 Infrastructure: the host, the daemon on it, and which declared AI
    /// account each agent's model calls go to. Read-only; never reads a
    /// credential.
    Infra,
    /// Send the owner a message, and files, through a channel the instance
    /// root's `channels:` declares (`#337`). The recipient is the channel's
    /// own; nothing here can name another. From a run, only through the
    /// channel its task's `--deliver` names -- anything else is refused and
    /// journaled on the run. A text over 4096 characters goes as several
    /// messages, cut at line breaks, at most ten; each file goes as a
    /// document of at most 50 MB. The same message to the same channel
    /// within 12 hours is not sent again. Journaled with the channel, sizes
    /// and hashes, never the text or a file.
    Notify {
        /// The channel's name, as in `owner-telegram`.
        channel: String,
        /// What to say.
        text: String,
        /// A file to send with it; repeatable, at most five. A run's files
        /// must be inside its working directory.
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<PathBuf>,
        /// Only to `owner`, the outbox (`#463`): how soon the owner should
        /// hear of it. `question` when work waits for the owner, `update`
        /// (the default) when there is nothing to do, `report` for the
        /// record, `urgent` from the owner alone. It goes where and when the
        /// root's `notifications:` says for that class, without files and
        /// with at most 3000 characters.
        #[arg(long)]
        class: Option<factory_core::owner_messages::Class>,
        /// Only to `owner`: what it is about, in a word. A message that has
        /// not gone yet is replaced by the next one with the same key.
        #[arg(long)]
        key: Option<String>,
    },
    /// Every message to the owner (`#463`): where each class of them goes
    /// and when, what is waiting, and what the next bundle will say. With no
    /// subcommand, the routes.
    Notifications {
        #[command(subcommand)]
        command: Option<NotificationsCmd>,
    },
    /// The owner's standing rules (`#463`): what was answered with "always",
    /// kept in the orchestrator's policy file for it to decide by.
    #[command(subcommand)]
    Rule(RuleCmd),
    /// L1 Mac (`#260`): the host's macOS power mode for AC and battery, and
    /// whether Factory may change it. With a mode -- automatic,
    /// high-performance or energy-saving -- sets it for every power source
    /// (`pmset -a powermode`), which works once the sudoers rule it prints is
    /// installed. Needs `host.power` when an agent asks.
    #[command(name = "power-mode")]
    PowerMode {
        /// automatic, high-performance or energy-saving.
        #[arg(value_parser = parse_power_mode)]
        mode: Option<factory_core::protocol::PowerMode>,
    },
    /// Important dates: expiry metadata, dependencies, renewal lines and native clocks.
    Dates { #[arg(long)] scope: Option<String> },
    /// L1 Backup: whether the instance's own state -- the database, the
    /// authored content, the configs -- is backed up, how recently, and
    /// whether a backup has been proved to restore. With no subcommand,
    /// prints the status.
    Backup {
        #[command(subcommand)]
        command: Option<BackupCmd>,
    },
    /// Operations (`#185`): the environments what this company builds is
    /// deployed to, what runs on each, whether it is healthy and whether it
    /// meets its SLO. With a name, that environment's checks, incidents and
    /// deployments.
    Env {
        /// One environment. Every one when left out.
        name: Option<String>,
        /// Only this scope and the scopes under it.
        #[arg(long)]
        scope: Option<String>,
    },
    /// Start a frozen promotion workflow; deployment waits for owner approval.
    Promote {
        environment: String,
        #[arg(long)]
        deployment: String,
    },
    /// Restart/repair an installed environment through an owner-approved task.
    Recover { environment: String, #[arg(long)] reason: String },
    /// Record an explicit script recovery offline; never dispatches a task or connects to the daemon.
    #[command(subcommand)]
    RecoveryJournal(RecoveryJournalCmd),
    /// Run declared health checks now and record their answers; failed checks exit nonzero.
    EnvironmentCheck { environment: String },
    /// Record deployments as they start and finish, or list them.
    #[command(subcommand)]
    Deploy(DeployCmd),
    /// The release catalogue: what is available to deploy.
    #[command(subcommand)]
    Release(ReleaseCmd),
    /// Start, stop and type at standing agents.
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Look at individual runs.
    #[command(subcommand)]
    Run(RunCmd),
    /// An orchestrator's decision on the question its task was made for
    /// (`daemon.orchestrator`): answer it on the owner's behalf, or
    /// escalate it to the owner. Run from the decision task's own session.
    #[command(subcommand)]
    Decision(DecisionCmd),
    /// Follow the event stream.
    Watch,
    /// Create, run, and report on tasks.
    #[command(subcommand)]
    Task(TaskCmd),
    /// Workflows: define, start (with `--input`), follow and cancel runs;
    /// `lint` previews the control plan a run is held to.
    #[command(subcommand)]
    Workflow(WorkflowCmd),
    /// Read one scope's dependency inventory, or merge its authored VEX.
    Dependencies {
        /// `<scope>`, or `vex <scope>`.
        #[arg(num_args = 1..=2)]
        args: Vec<String>,
    },
    /// The L5 Knowledge tab: an index of the instance's knowledge vault,
    /// rebuilt from the files on every call. With no subcommand, prints the
    /// index; `import`/`add` are the only way anything is ever written --
    /// files are copied in, never edited or deleted.
    #[command(args_conflicts_with_subcommands = true)]
    Knowledge {
        /// Only what this scope and its sub-scopes own (default: the whole
        /// vault).
        #[arg(long)]
        scope: Option<String>,
        /// With `--scope`, only what that scope owns itself.
        #[arg(long, requires = "scope")]
        own: bool,
        #[command(subcommand)]
        command: Option<KnowledgeCmd>,
    },
    /// The L5 Benchmarks tab: one configuration per distinct harness, full
    /// arguments and sandbox a task could be dispatched with today, and what
    /// each one is still missing to be a comparable score. With no
    /// subcommand, keeps that v1 output; `run`, `runs`, `show`, `cancel` and
    /// `clean` are v2's bench runs.
    Bench {
        #[command(subcommand)]
        cmd: Option<BenchCmd>,
    },
    /// Datasets: sets of cases a bench run attempts. `<root>/.factory/datasets/<name>.yaml`
    /// is the source of truth; every read re-parses it, so a hand edit shows
    /// up on the next call.
    #[command(subcommand)]
    Dataset(DatasetCmd),
    /// The L6 Policy tab: ADR 0004's catalogue of controls checked against
    /// evidence Factory already has -- `<root>/.factory/policies/<framework>.yaml`,
    /// re-read on every call, never a status table kept in step. With no
    /// subcommand, prints the status board: one line per framework with its
    /// rollup and whether it is compliant, then every open or stale control,
    /// then findings.
    Policy {
        /// Only this scope and its descendants (default: the whole instance).
        #[arg(long)]
        scope: Option<String>,
        /// Only this framework.
        #[arg(long)]
        framework: Option<String>,
        #[command(subcommand)]
        command: Option<PolicyCmd>,
    },
    /// Every named metric, computed fresh off data Factory already records
    /// -- the shared vocabulary the L6 Goals tab's key results (and, later,
    /// Scenarios) read from. With no ids, every non-parameterised metric
    /// plus whatever the loaded goals and policy catalogues imply; with no
    /// ids and `--scope`, the L5 Metrics tab's listing (#333): what that
    /// subtree is measured by, each with its source and its consumers.
    Metrics {
        /// e.g. `throughput_week`, `compliance.cra`, `bench.resolve_rate.eval-set-a`.
        ids: Vec<String>,
        /// Only this scope and its descendants (instance-wide metrics say so
        /// in their registry definition and ignore this selection). With no
        /// ids, list only the metrics this subtree is measured by.
        #[arg(long)]
        scope: Option<String>,
        /// Override run-backed metric intervals: day, 14d, or 90d.
        #[arg(long)]
        window: Option<MetricsWindow>,
    },
    /// The dashboard's resolved layout for a scope (`#159`): the nearest
    /// `dashboard:` block down its path, the instance root's own, or the
    /// built-in default when nothing overrides it.
    Dashboard {
        /// The scope to resolve for (default: the instance root itself).
        #[arg(long)]
        scope: Option<String>,
    },
    /// What runs used and cost, summed per task, GitHub issue (`issue=<n>`
    /// label), scope, agent, provider or workflow (#117, #164), and what
    /// standing agents used beside them (#467), read about every ten
    /// minutes. Usage comes from the session observer; what it could not
    /// measure is counted as unknown, never as free.
    Cost {
        /// task, issue, scope, agent, provider or workflow.
        #[arg(long, default_value = "task")]
        by: String,
        /// Runs started since this: `7d`, `12h`, `2026-09-01` or RFC 3339.
        /// Default: 30 days ago.
        #[arg(long)]
        since: Option<String>,
        /// Runs started before this, the same spellings. Default: now.
        #[arg(long)]
        until: Option<String>,
        /// Only this scope and its descendants.
        #[arg(long)]
        scope: Option<String>,
        /// Only what permanent agents did in their own conversations, as the
        /// tasks they opened for it. Without this it is part of the sums.
        #[arg(long)]
        direct: bool,
    },
    /// L6 monthly scope budgets and month-to-date spend. Limits are authored
    /// in .factory/budgets/limits.yaml, never inferred from provider plans.
    /// One that says `on_exceeded: hold` starts no new run once it is reached.
    #[command(args_conflicts_with_subcommands = true)]
    Budget {
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, default_value = "scope")]
        by: String,
        #[command(subcommand)]
        command: Option<BudgetCmd>,
    },
    /// The L6 Goals tab: vision, mission, the north star and its inputs,
    /// every cycle's own summary, the asked (or current) cycle's graded
    /// report, and the roadmap. With no subcommand, prints the status view
    /// -- the same thing `factory goals status` prints.
    Goals {
        /// Only this scope and its descendants (default: the whole instance).
        #[arg(long)]
        scope: Option<String>,
        /// The cycle to report on (default: the current one, if any).
        #[arg(long)]
        cycle: Option<String>,
        #[command(subcommand)]
        command: Option<GoalsCmd>,
    },
    /// The L6 Scenarios tab (`#100`): every scenario at
    /// `<root>/.factory/scenarios/`, played against the exact policy
    /// evaluator, a seeded Monte Carlo forecast, the driver tree and
    /// signposts -- alongside the baseline they are compared against. A
    /// scenario file never changes the real config; everything here is
    /// recomputed on every call. With no subcommand, prints the board --
    /// the same thing `factory scenario list` prints.
    Scenario {
        /// Only this scope and its descendants (default: the whole instance).
        #[arg(long)]
        scope: Option<String>,
        #[command(subcommand)]
        command: Option<ScenarioCmd>,
    },
    /// The L6 Quality attributes tab (`#107`): which ISO 25010 qualities
    /// each scope declares (`.factory/quality/` profiles, bound by the
    /// root's `quality:` and each scope's `scope.quality`), how much they
    /// matter, and whether each scenario is met -- measured, never claimed.
    /// With no subcommand, prints the status board -- the same thing
    /// `factory quality status` prints.
    Quality {
        /// Only this scope and its descendants (default: the whole instance).
        #[arg(long)]
        scope: Option<String>,
        #[command(subcommand)]
        command: Option<QualityCmd>,
    },
    /// `#275`: the L5 Improvement Suggestions tab. What agents flagged as
    /// friction or an improvement idea while they worked, newest first,
    /// filterable and folded by target. With no subcommand, lists them --
    /// the same thing `factory suggestion list` prints.
    Suggestion {
        #[command(subcommand)]
        command: Option<SuggestionCmd>,
    },
    /// `#339`: a scope's memory -- its facts and the owner profile, handed
    /// to every run of it -- and, from inside a run, the commands that
    /// change one entry within its budget.
    Memory {
        #[command(subcommand)]
        command: learning::MemoryCmd,
    },
    /// `#339`: the skills scopes' runs are handed and may improve: what is
    /// declared, the changes runs proposed, curation and restore.
    Skill {
        #[command(subcommand)]
        command: learning::SkillCmd,
    },
    /// The L4 Operations tab (`#106`, design §12.5's `factory stats`): what
    /// needs a human now, work in flight and how old it is, the process's
    /// health over the last 7 or 30 days against the window before it, and
    /// every schedule's state. A read projection over tasks, runs and the
    /// journal, computed fresh on every call. With no subcommand, prints
    /// the summary -- the same thing `factory stats summary` prints.
    Stats {
        /// Only this scope and the scopes below it (default: every scope).
        #[arg(long)]
        scope: Option<String>,
        /// The health window: `7d` or `30d`.
        #[arg(long, value_parser = parse_window)]
        window: Option<HealthWindow>,
        #[command(subcommand)]
        command: Option<StatsCmd>,
    },
    /// Intake (`#119`), the inbound quality gate: work handed in here is
    /// held outside the dispatchable queue until triage -- the seven
    /// readiness axes, category, priority and estimate -- releases it
    /// (`ready`), sends it back (`needs-info`) or closes it (`wontfix`).
    /// With no subcommand, prints the board: received, triaging, needs-info
    /// and recently released.
    Intake {
        /// Only this scope and the scopes below it (default: every scope).
        #[arg(long)]
        scope: Option<String>,
        #[command(subcommand)]
        command: Option<IntakeCmd>,
    },
    /// Scope pages (`#343`): an HTML page a scope declares under
    /// `scope.pages` and its agents publish, shown in the web UI's Pages view
    /// and as a dashboard tile, sandboxed under a strict CSP. With no
    /// subcommand, lists them -- the same thing `factory page list` prints.
    Page {
        #[command(subcommand)]
        command: Option<PageCmd>,
    },
}

#[derive(Subcommand)]
enum PageCmd {
    /// Publish a new version of a page your scope declares and make it the
    /// one shown. From inside a run, FACTORY_TOKEN says which run and scope
    /// this is, and the publish is journaled on that run.
    Publish {
        /// The page's name, as `scope.pages` declares it.
        name: String,
        /// The page itself: one self-contained HTML file. Everything inline
        /// or `data:` -- the page CSP loads nothing from the network.
        #[arg(long)]
        file: PathBuf,
        /// What the UI shows as its title. Defaults to the declared title.
        #[arg(long)]
        title: Option<String>,
        /// A JSON document stored with this version and handed to the page
        /// with postMessage when it is shown -- the page never fetches it.
        #[arg(long)]
        data: Option<PathBuf>,
        /// Whose page. Defaults to the calling run's own scope; the owner
        /// must name one.
        #[arg(long)]
        scope: Option<String>,
    },
    /// Every declared page, with its current version: a scope and the
    /// scopes below it, or every scope.
    List {
        #[arg(long)]
        scope: Option<String>,
    },
    /// One page and every version still kept.
    Show {
        name: String,
        #[arg(long)]
        scope: String,
    },
    /// Show an older kept version of a page again.
    Rollback {
        name: String,
        #[arg(long)]
        scope: String,
        /// The version's sha256, or at least its first seven characters.
        #[arg(long)]
        version: String,
    },
}

#[derive(Subcommand)]
enum IntakeCmd {
    /// The board: every item in intake, by column, oldest first.
    List {
        #[arg(long)]
        scope: Option<String>,
    },
    /// Hand an item in. It is not a task anyone can run until it is
    /// released.
    Add {
        title: String,
        /// What is being asked for, as the requester put it.
        #[arg(short, long, default_value = "")]
        instructions: String,
        /// The scope it is thought to belong to; triage routes it.
        #[arg(long)]
        scope: Option<String>,
        /// `email` or `chat`: relayed on somebody else's behalf (`#167`) --
        /// open to any caller holding `intake.add`, recorded as relayed,
        /// never trusted. Absent means an ordinary item from whoever is
        /// asking.
        #[arg(long, value_parser = ["email", "chat"])]
        source: Option<String>,
        /// Where it came from: an issue URL, a mail id -- and, with
        /// `--source email|chat`, the provider's own message id, required.
        #[arg(long)]
        reference: Option<String>,
        /// The system that relayed it -- `apple-mail`, `imessage`. Only
        /// with `--source email|chat`.
        #[arg(long)]
        provider: Option<String>,
        /// On whose behalf, when that is not you -- with `--source
        /// email|chat` this is the sender's own address or handle, and is
        /// required.
        #[arg(long)]
        requester: Option<String>,
        /// RFC 3339: the provider's own receipt time. Absent means now;
        /// refused if it is in the future. Only with `--source email|chat`.
        #[arg(long)]
        received_at: Option<String>,
        /// Repeatable: `--label area=infra`.
        #[arg(long = "label")]
        labels: Vec<String>,
        /// Flag it as a possible security report right away -- the same as
        /// `flag-security` straight after (`#170`).
        #[arg(long)]
        security: bool,
    },
    /// One item: its text, where it stands, its assessment and decision.
    Show { id: String },
    /// Start the triage node: a run that assesses the item and submits it.
    Triage {
        id: String,
        /// The agent to triage with (default: the scope's own).
        #[arg(long)]
        agent: Option<String>,
    },
    /// Record an assessment, read as JSON from a file (`-` for stdin) --
    /// the shape a triage run's instructions show.
    Assess {
        id: String,
        #[arg(long)]
        file: PathBuf,
        /// Also apply what the rules give: ready releases, needs-info sends
        /// it back, and a complete executable split expands into tasks.
        #[arg(long)]
        decide: bool,
    },
    /// Decide: `ready` releases, `needs-info` sends it back with questions,
    /// `split` replaces it with smaller intake items, `wontfix` closes it --
    /// only with a verified reason and evidence.
    Decide {
        id: String,
        #[arg(value_parser = ["ready", "needs-info", "split", "wontfix"])]
        decision: String,
        /// split: the parts as a JSON array of `{id, title, instructions,
        /// depends_on, acceptance, owns, interface, estimate_seconds}` (`-` for stdin). Absent takes the
        /// assessment's proposal.
        #[arg(long)]
        file: Option<PathBuf>,
        /// ready: dispatch the released task at once.
        #[arg(long)]
        run: bool,
        /// needs-info: repeatable. Absent asks the assessment's questions,
        /// or its failed axes.
        #[arg(long = "question")]
        questions: Vec<String>,
        /// wontfix: duplicate, invalid or out-of-scope.
        #[arg(long, value_parser = ["duplicate", "invalid", "out-of-scope"])]
        reason: Option<String>,
        /// wontfix: what verifies the reason.
        #[arg(long)]
        evidence: Option<String>,
        /// wontfix duplicate: what it duplicates.
        #[arg(long)]
        duplicate_of: Option<String>,
    },
    /// Approve and post a decided GitHub item's triage comment and labels to
    /// the issue it came from (`#171`). Factory never does this on its own;
    /// this is the approval. Needs `intake.publish`, named exactly -- never
    /// a wildcard, never `foreman` or `triager`. Refused for anything not
    /// sourced from GitHub, for an item with no decision or no assessment,
    /// and for one carrying a possible or confirmed security report.
    Publish { id: String },
    /// Add information to an item -- the answer to a needs-info, which puts
    /// it back in the queue.
    Info {
        id: String,
        text: String,
        /// Then start a triage run on it straight away.
        #[arg(long)]
        triage: bool,
        /// With `--triage`: the agent to triage with.
        #[arg(long, requires = "triage")]
        agent: Option<String>,
    },
    /// Flag an item still in the gate as a possible security report
    /// (`#170`) -- anyone who could assess the item may; it only adds
    /// scrutiny. Refused once the item already carries a flag of any kind.
    FlagSecurity {
        id: String,
        #[arg(long)]
        reason: String,
    },
    /// A person confirms or dismisses a possible security report. Owner
    /// only -- an agent may flag (above), never decide.
    Security {
        id: String,
        #[arg(value_parser = ["confirm", "dismiss"])]
        verdict: String,
        /// Required to dismiss; optional to confirm.
        #[arg(long)]
        evidence: Option<String>,
    },
    /// Every confirmed security report -- the L4 fact `#157`'s reporting
    /// clock will read.
    SecurityReports {
        #[arg(long)]
        scope: Option<String>,
    },
}

#[derive(Subcommand)]
enum QualityCmd {
    /// One line per scope and attribute: importance/difficulty and the
    /// attribute's rollup, the worst of its scenarios. No score -- there is
    /// none, per scope or overall.
    Status {
        #[arg(long)]
        scope: Option<String>,
    },
    /// One scope's whole utility tree: every attribute, every scenario with
    /// its measure, status, reasons and any open remediation task, then its
    /// trade-offs.
    Scope { name: String },
    /// Everything wrong with the profiles or the chains that bind them --
    /// unknown ids, loosening, more than seven attributes, an H attribute
    /// nobody measures.
    Findings {
        #[arg(long)]
        scope: Option<String>,
    },
    /// Create the task that closes one scenario's gap in `--scope`, labelled
    /// `quality=<scope>/<attribute>/<scenario>`. Needs `task.create` there,
    /// the same rule `factory task create` is checked against. Refused for
    /// a met scenario or a draft; answers the already-open task, creating
    /// nothing, when there is one.
    Remediate {
        /// `<attribute>/<scenario>`, e.g. `reliability.recoverability/daemon-restart`.
        scenario: String,
        #[arg(long)]
        scope: String,
        /// Overrides which agent the task runs as; the scope's own default
        /// otherwise.
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Subcommand)]
enum SuggestionCmd {
    /// Newest first, folded by target with a count and summed cost.
    List {
        /// Only this scope and its descendants (default: the whole instance).
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, value_parser = parse_suggestion_kind)]
        kind: Option<factory_core::protocol::SuggestionKind>,
        #[arg(long)]
        target: Option<String>,
        #[arg(long, value_parser = parse_suggestion_state)]
        state: Option<factory_core::protocol::SuggestionState>,
    },
    /// One suggestion in full, history included.
    Show { id: String },
    /// Create the improvement task that answers one suggestion, or a whole
    /// target group -- the only way a suggestion becomes work. Addressed to
    /// the root scope's declared improvement agent; refused, naming it,
    /// when none is configured. Needs `task.create` in the scope the
    /// suggestion(s) were filed from.
    Task {
        /// One suggestion id, or every id in a group (repeat the flag).
        #[arg(long = "id", required = true)]
        ids: Vec<String>,
    },
    /// Dismiss a suggestion with a reason. Refused once it is already
    /// dismissed or done.
    Dismiss {
        id: String,
        #[arg(long)]
        reason: String,
    },
    /// Mark a suggestion done. Refused once it is already dismissed or done.
    Done { id: String },
    /// Ask the agent that filed a suggestion a follow-up question: Factory
    /// resumes its recorded session with a continuation run, the same way
    /// `factory task run --continue` would, and the answer is recorded on
    /// the suggestion once that run reports. Refused, rather than silently
    /// starting a fresh session, when the task has a run in progress or the
    /// harness cannot resume.
    Ask {
        id: String,
        question: String,
    },
}

#[derive(Subcommand)]
enum StatsCmd {
    /// Attention, flow, aging, health and schedules, briefly.
    Summary {
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, value_parser = parse_window)]
        window: Option<HealthWindow>,
    },
    /// Only what needs a human: every exception, most severe and oldest
    /// first, with its reason and the actions it allows.
    Attention {
        #[arg(long)]
        scope: Option<String>,
    },
}

#[derive(Subcommand)]
enum ScenarioCmd {
    /// The scenario board: the baseline (its own forecast and policy
    /// rollup), then one summary line per scenario, then every currently
    /// triggered signpost, then findings.
    List {
        #[arg(long)]
        scope: Option<String>,
    },
    /// One scenario's full detail: its exact policy delta (subtree and per
    /// scope), driver outcomes and tornado, forecast, goal-scenario
    /// probabilities, and signposts.
    Show {
        name: String,
        #[arg(long)]
        scope: Option<String>,
    },
    /// Turn a scenario into real work: one task per newly-open control in
    /// `--scope`'s own slice of the scenario's policy delta, through the
    /// exact path `factory task create`/`factory policy remediate`
    /// themselves use. Skips a control that already has a non-terminal
    /// task labelled `policy=<framework>/<id>` there. Needs `task.create`
    /// in `--scope`, the same reach rule `factory task create` itself is
    /// checked against. A scenario itself never writes anything -- this is
    /// always an explicit, named action.
    Promote {
        name: String,
        #[arg(long)]
        scope: String,
        /// Overrides which agent every created task runs as; each scope's
        /// own default otherwise.
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Subcommand)]
enum GoalsCmd {
    /// Vision, mission, north star, objectives and their key results,
    /// roadmap, and findings.
    Status {
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        cycle: Option<String>,
    },
    /// Every cycle on disk, oldest first, with its own status and score.
    Cycles,
    /// Record a check-in against a manual key result -- the one way its
    /// value ever moves. `goals.checkin`, owner or a root-scope foreman
    /// only. Refused for a key result that is computed (backed by a
    /// metric), that no loaded cycle defines, or for a confidence outside
    /// `0..=10`.
    #[command(name = "checkin")]
    CheckIn {
        /// `objective/kr`.
        kr: String,
        #[arg(long)]
        value: f64,
        /// 0..=10.
        #[arg(long)]
        confidence: u8,
        #[arg(long)]
        note: Option<String>,
    },
}

/// What a release is, as `deploy start`, `deploy record` and `release add`
/// take it.
#[derive(clap::Args)]
struct ReleaseArgs {
    /// The commit being released.
    #[arg(long)]
    commit: String,
    /// `git describe`'s answer.
    #[arg(long)]
    describe: Option<String>,
    /// A version or tag.
    #[arg(long)]
    version: Option<String>,
    /// The build profile, e.g. release or debug.
    #[arg(long)]
    profile: Option<String>,
    /// Built from a working tree with uncommitted changes.
    #[arg(long)]
    dirty: bool,
    /// Where it was built from: a ref, a branch or a worktree path.
    #[arg(long)]
    source: Option<String>,
    /// The commit's committer time (RFC 3339). Asked of the scope's git
    /// repository when left out; lead time for changes starts here.
    #[arg(long)]
    committed_at: Option<String>,
    /// Explicit producing run. Evidence must match this scope and source commit.
    #[arg(long)]
    build_run: Option<String>,
    /// The producing scope, when different from the release's scope.
    #[arg(long)]
    build_scope: Option<String>,
    /// Compare against this immutable Git revision; otherwise use the previous release.
    #[arg(long)]
    compare_to: Option<String>,
}

impl ReleaseArgs {
    fn facts(self) -> Result<factory_core::environments::ReleaseFacts> {
        Ok(factory_core::environments::ReleaseFacts {
            commit: self.commit,
            describe: self.describe,
            version: self.version,
            profile: self.profile,
            dirty: self.dirty,
            source: self.source,
            committed_at: self.committed_at.as_deref().map(parse_rfc3339).transpose()?,
            build_run: self.build_run,
            build_scope: self.build_scope,
            compare_to: self.compare_to,
            changes: None,
        })
    }
}

fn parse_rfc3339(text: &str) -> Result<chrono::DateTime<chrono::Utc>> {
    Ok(chrono::DateTime::parse_from_rfc3339(text.trim())
        .map_err(|e| anyhow!("{text:?} is not an RFC 3339 time: {e}"))?
        .with_timezone(&chrono::Utc))
}

fn parse_deploy_status(text: &str) -> Result<factory_core::environments::DeployStatus> {
    use factory_core::environments::DeployStatus;
    match text.trim().replace('-', "_").as_str() {
        "succeeded" | "success" | "ok" => Ok(DeployStatus::Succeeded),
        "failed" | "failure" => Ok(DeployStatus::Failed),
        "rolled_back" => Ok(DeployStatus::RolledBack),
        other => Err(anyhow!("{other:?} is not how a deployment ends: succeeded, failed or rolled-back")),
    }
}

#[derive(Subcommand)]
enum DeployCmd {
    /// Inspect the exact opt-in GitHub destination/metadata and its approval digest. No outbound write.
    MirrorPlan { id: String },
    /// Explicitly approve publishing that frozen plan to GitHub; requires deploy.publish.
    Publish { id: String, #[arg(long)] approval: String },
    /// A deployment has begun. Prints its id, which `finish` names.
    /// `deploy.record`, in the environment's scope.
    Start {
        /// The environment, e.g. staging.
        #[arg(long = "env")]
        environment: String,
        /// Skipped, paused or missing checks can never count as success.
        #[arg(long)]
        strict_verification: bool,
        /// The scope, for an environment nobody declared. A declared one's
        /// own scope is used.
        #[arg(long)]
        scope: Option<String>,
        #[command(flatten)]
        release: ReleaseArgs,
        /// What is recording it, when not a person by hand: release.sh.
        #[arg(long)]
        via: Option<String>,
        /// When it began (RFC 3339), for recording one after the fact.
        #[arg(long)]
        started_at: Option<String>,
    },
    /// A deployment has ended. A success runs the environment's own checks
    /// first, and is recorded as failed if they do not pass -- then this
    /// exits non-zero.
    Finish {
        id: String,
        /// succeeded, failed or rolled-back.
        #[arg(long)]
        status: String,
        #[arg(long)]
        reason: Option<String>,
        /// Record a success without running the checks. Said on the record.
        #[arg(long)]
        no_verify: bool,
    },
    /// Start and finish in one go, for a deployment done by hand.
    Record {
        #[arg(long = "env")]
        environment: String,
        #[arg(long)]
        scope: Option<String>,
        #[command(flatten)]
        release: ReleaseArgs,
        #[arg(long)]
        status: String,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long)]
        via: Option<String>,
        #[arg(long)]
        started_at: Option<String>,
        #[arg(long)]
        no_verify: bool,
    },
    /// Deployments, running ones first, then newest first.
    List {
        #[arg(long = "env")]
        environment: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum RecoveryJournalCmd {
    /// Persist a start before acting. Requires an explicit existing instance root.
    Start {
        #[arg(long)] scope: String,
        #[arg(long = "env")] environment: String,
        #[arg(long)] source: String,
        #[arg(long)] actor: String,
        #[arg(long)] reason: String,
        #[arg(long)] command: String,
        #[arg(long)] commit: Option<String>,
    },
    /// Persist the script's reported exit and observed route checks; immutable and retryable.
    Finish {
        id: String,
        #[arg(long)] exit_code: u8,
        #[arg(long, action = clap::ArgAction::Set)] local_http: Option<bool>,
        #[arg(long, action = clap::ArgAction::Set)] network_routes: Option<bool>,
        #[arg(long)] detail: Option<String>,
    },
}

fn offline_recovery(root: &Path, command: &RecoveryJournalCmd, json: bool) -> Result<()> {
    use factory_core::recovery_journal::{self, ScriptRecoveryAction, ScriptRecoveryFinish};
    let action = match command {
        RecoveryJournalCmd::Start { scope, environment, source, actor, reason, command, commit } => recovery_journal::start(root,
            ScriptRecoveryAction { id: String::new(), scope: scope.clone(), environment: environment.clone(),
                source: source.clone(), actor: actor.clone(), reason: reason.clone(), command: command.clone(),
                expected_commit: commit.clone(), started_at: chrono::Utc::now(), finish: None })?,
        RecoveryJournalCmd::Finish { id, exit_code, local_http, network_routes, detail } => recovery_journal::finish(root, id,
            ScriptRecoveryFinish { at: chrono::Utc::now(), exit_code: *exit_code, local_http: *local_http,
                network_routes: *network_routes, detail: detail.clone() })?,
    };
    if json { println!("{}", serde_json::to_string(&action)?); }
    else { println!("{}", action.id); }
    Ok(())
}

#[derive(Subcommand)]
enum ReleaseCmd {
    /// Put a release in the catalogue without deploying it.
    Add {
        #[arg(long)]
        scope: String,
        #[command(flatten)]
        release: ReleaseArgs,
    },
    /// Every release, newest first, with where each is running.
    List {
        #[arg(long)]
        scope: Option<String>,
    },
}

#[derive(Subcommand)]
enum BackupCmd {
    /// The status: the newest backup's age against its schedule, the
    /// destination, the last verification and every warning -- the same
    /// thing `factory backup` with no subcommand prints.
    Status,
    /// Take a backup now, the same one the schedule takes, then apply
    /// retention. `backup.run`: the owner, or a root-scope agent holding it.
    Run,
    /// Every snapshot of this instance in the destination, newest first,
    /// with whether each was verified and which retention rule keeps it.
    List,
    /// Unpack a snapshot into a temporary directory and prove it would
    /// restore: its checksums, the database's integrity_check and every
    /// authored-content loader. Exits non-zero when a check fails. An
    /// encrypted snapshot needs `--identity`, and decrypting it that way is
    /// the owner's alone (`#152`).
    Verify {
        /// The snapshot's file name, as `list` shows it. The newest when
        /// left out.
        snapshot: Option<String>,
        /// A file holding the one native age identity (`AGE-SECRET-KEY-1…`)
        /// that decrypts this snapshot. Required for an encrypted one;
        /// refused for a path inside this instance's own `.factory/`. Never
        /// stored, logged or sent anywhere but read once by the daemon.
        #[arg(long)]
        identity: Option<PathBuf>,
    },
    /// Verify a snapshot, then materialize it into a new instance root --
    /// plaintext as before, or encrypted with `--identity` (`#152`).
    /// Owner-only. The destination must not exist or must be empty; this
    /// never stops the current daemon or switches roots for you.
    Restore {
        /// The snapshot's file name, as `list` shows it.
        snapshot: String,
        /// A new or empty instance root. Relative paths are resolved by this
        /// CLI before the request reaches the daemon.
        #[arg(long)]
        into: PathBuf,
        /// See `verify --identity`.
        #[arg(long)]
        identity: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum PolicyCmd {
    /// The status board -- the same thing `factory policy` with no
    /// subcommand prints.
    Status {
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        framework: Option<String>,
    },
    /// One control's full detail: its checks, freshness window, status and
    /// attestation history. Without `--scope`, looked up wherever the whole
    /// instance's status board shows it applying, as long as that is
    /// exactly one scope -- name one explicitly if it applies in several.
    Show {
        /// `framework/id`, e.g. `cra/annex-i-2-1`.
        control: String,
        #[arg(long)]
        scope: Option<String>,
    },
    /// Record an attestation -- the one check a person satisfies by saying
    /// so, and the only new state ADR 0004 introduces. `policy.attest`,
    /// owner or a root-scope foreman only.
    Attest {
        /// `framework/id`.
        control: String,
        #[arg(long)]
        scope: String,
        /// A pointer to the evidence -- a document, a ticket, a page --
        /// not the evidence itself.
        #[arg(long)]
        evidence: String,
        /// `30d`, `12w`, a bare date (`2027-01-01`), or a full RFC3339
        /// timestamp. Defaults to `520w` (chosen since `Duration` has no
        /// years) when `--clock-item` or `--corrective-item` is given -- CRA evidence is kept far
        /// longer than an ordinary attestation's expiry ever matters for --
        /// and is otherwise required.
        #[arg(long)]
        expires: Option<String>,
        #[arg(long)]
        note: Option<String>,
        /// Also submit against a CRA Art. 14 reporting-clock item (`#157`,
        /// phase 1): `finding:<scope>:<vulnerability>` or
        /// `report:<task-id>`, from `factory policy clock`. Requires
        /// `--deadline`.
        #[arg(long = "clock-item", requires = "deadline", conflicts_with = "corrective_item")]
        clock_item: Option<String>,
        /// Which deadline this submits: `early-warning`, `notification`
        /// or `final-report`. Requires `--clock-item`.
        #[arg(long, requires = "clock_item")]
        deadline: Option<String>,
        /// Record evidenced corrective/mitigating measure availability for
        /// this clock item, instead of a submission.
        #[arg(long, requires = "available_at", conflicts_with = "clock_item")]
        corrective_item: Option<String>,
        /// When the measure became available (RFC3339), not the record time.
        #[arg(long, requires = "corrective_item")]
        available_at: Option<chrono::DateTime<chrono::Utc>>,
    },
    /// The CRA Art. 14 reporting clock (`#157`, phase 1): every exploited L2
    /// finding and confirmed L4 security report's 24-hour early-warning and
    /// 72-hour notification deadlines, plus the 14-day final report once
    /// corrective-measure availability is evidenced. `--scope` narrows to that subtree,
    /// the whole instance when absent -- the same rollup `status` itself
    /// uses.
    Clock {
        #[arg(long)]
        scope: Option<String>,
    },
    /// Withdraw a previously recorded attestation. Appends a new row; the
    /// one it names is never edited.
    Withdraw {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Every framework some scope has a policy for, with its title, kind
    /// and how many (scope, control) pairs it has.
    Frameworks,
    /// The templates in `.factory/policies/templates/` -- lists of possible
    /// controls (the CRA, ISO 27001, ...) a scope picks its policy from --
    /// and which scopes pick from each.
    Templates,
    /// One template: show each scope's selection, or print a skeleton.
    Template {
        #[command(subcommand)]
        cmd: TemplateCmd,
    },
    /// Close a gap: create the task that carries the control's own
    /// `remediation:` guidance and its current missing evidence, in
    /// `--scope`. Needs `task.create` there, under the same rule
    /// `factory task create` itself needs -- this is not a way around it.
    /// Refused, naming the existing task, when a non-terminal task labelled
    /// `policy=<framework>/<id>` is already open in that scope; refused
    /// outright when the control is already satisfied, attested, or n/a.
    Remediate {
        /// `framework/id`.
        control: String,
        #[arg(long)]
        scope: String,
        /// Overrides which agent the task runs as; the scope's own default
        /// otherwise.
        #[arg(long)]
        agent: Option<String>,
    },
    /// A snapshot for an auditor: every framework's rollup, then each
    /// control's status, reasons, evidence pointers and attestation
    /// history, and every n/a rationale -- printed to stdout.
    Export {
        /// Only this scope and its descendants (default: the whole
        /// instance).
        #[arg(long)]
        scope: Option<String>,
        #[arg(long, default_value = "md")]
        format: String,
    },
}

#[derive(Subcommand)]
enum TemplateCmd {
    /// Each control of the template and whether `--scope` has selected it,
    /// marked it n/a, or not selected it -- every scope picking from it
    /// when `--scope` is absent.
    Show {
        name: String,
        #[arg(long)]
        scope: Option<String>,
    },
    /// Print a skeleton policy picking every control of the template, to
    /// stdout -- Factory never writes a policy itself. Save it as
    /// `<scope>/.factory/policies/<framework>.yaml` and give each control
    /// that scope's own evidence.
    Skeleton {
        name: String,
        /// The framework name for the policy file (default: the template's).
        #[arg(long)]
        framework: Option<String>,
    },
}

#[derive(Subcommand)]
enum BenchCmd {
    /// Add agents to the bench run of the dataset's current revision, or
    /// create that run if nothing has run at this revision yet.
    ///
    /// A dataset has one bench run per revision. Its cases and the commit each
    /// starts from are frozen when a case first runs, so an agent added weeks
    /// later still compares. Only what is missing is started: attempts that
    /// ended `error`, `skipped` or `cancelled` were not judged, and are run
    /// again. Refused when nothing is missing, when the dataset's cases
    /// changed without a new revision, and when an agent's OpenShell sandbox
    /// cannot carry the git worktree every attempt runs in.
    Run {
        dataset: String,
        /// `[<scope>/]<agent>`, repeatable. Only the trailing name is used --
        /// the agent must resolve in each case's own scope, not the scope it
        /// happened to be found under in the roster.
        #[arg(long = "agent", required = true)]
        agents: Vec<String>,
        /// Judged attempts per case for each agent's configuration, counting
        /// those the run already has.
        #[arg(long, default_value_t = 1)]
        attempts: u32,
        /// How many attempts of this start run at once. Every start has its
        /// own, so agents started apart never wait for each other.
        #[arg(long, default_value_t = 1)]
        concurrency: u32,
        /// A case id to attempt, repeatable. Omit for every case.
        #[arg(long = "case")]
        cases: Vec<String>,
        /// Free text kept with this start and shown beside its results.
        #[arg(long)]
        note: Option<String>,
    },
    /// List bench runs, one per dataset revision, most recently updated first.
    Runs {
        #[arg(long)]
        dataset: Option<String>,
    },
    /// One bench run: a result per configuration, every start that added to
    /// it, and every attempt. An id from before runs of one revision were
    /// folded together still leads to the run they are in.
    Show { id: String },
    /// Cancel what is still going in a bench run: every in-flight attempt is
    /// cancelled and the rest marked so.
    Cancel {
        id: String,
        /// Only this agent's attempts; every other agent runs on.
        #[arg(long)]
        agent: Option<String>,
    },
    /// Remove the worktrees and branches of every agent that has finished in
    /// each named run, one request per id (`#387`). Owner only. An agent still
    /// going keeps its worktrees, and a bad id among several never stops the
    /// rest.
    Clean {
        #[arg(required = true)]
        ids: Vec<String>,
        /// Only this agent's worktrees; refused while it is still going.
        #[arg(long)]
        agent: Option<String>,
    },
}

#[derive(Subcommand)]
enum DatasetCmd {
    /// List every dataset.
    List,
    /// One dataset: its cases, description, and findings.
    Show { name: String },
    /// Create an empty dataset for one scope: every case in it is that
    /// scope's work.
    Create {
        name: String,
        #[arg(long)]
        scope: String,
        #[arg(long)]
        description: Option<String>,
    },
    /// Add or remove a case.
    #[command(subcommand)]
    Case(CaseCmd),
    /// Bulk import cases from a file: `.jsonl` (one case per line), `.json`
    /// (an array), `.yaml`/`.yml` (a whole dataset or a list of cases), or
    /// `.csv` (a header row of case field names; `origin` is not accepted).
    /// All or nothing -- a bad case anywhere refuses the whole file. A case
    /// without a scope is in the dataset's. Creates the dataset, for the one
    /// scope its cases name, if it does not exist yet.
    Import {
        name: String,
        file: PathBuf,
        /// Overrides the format normally inferred from the file's extension.
        #[arg(long)]
        format: Option<String>,
        /// Replace every existing case instead of appending.
        #[arg(long)]
        replace: bool,
    },
    /// Turn recorded tasks into cases. Each becomes one case, with its id a
    /// slug of the title, de-duplicated; a generated case never carries a
    /// `gate`. All of them must be tasks of the dataset's scope.
    FromTasks {
        name: String,
        /// Explicit task ids. Omit and use --scope/--status to select in
        /// bulk instead.
        task_ids: Vec<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        status: Option<TaskStatus>,
    },
    /// Delete a whole dataset.
    Rm { name: String },
}

#[derive(Subcommand)]
enum CaseCmd {
    Add {
        name: String,
        #[arg(long)]
        id: String,
        #[arg(long)]
        title: String,
        /// Only ever the dataset's own scope, so it can be left out.
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        instructions: String,
        /// A commit to branch attempts from. Absent means the scope's HEAD
        /// when the case first runs at this revision.
        #[arg(long)]
        base: Option<String>,
        /// Runs in the attempt worktree before the agent starts.
        #[arg(long)]
        reset: Option<String>,
        /// Runs in the attempt worktree after the attempt ends; its exit
        /// status is the verdict. Absent means the case runs `unverified`.
        #[arg(long)]
        gate: Option<String>,
        #[arg(long)]
        timeout: Option<u64>,
    },
    Rm { name: String, id: String },
}

#[derive(Subcommand)]
enum NotificationsCmd {
    /// The routes in effect, with every default filled in.
    Show,
    /// Write the whole `notifications:` block of the instance root's config,
    /// from a file that holds it -- with or without the `notifications:`
    /// line -- or `-` for standard input. Checked first, and used from the
    /// next send on, without a restart.
    Set {
        #[arg(long, value_name = "YAML", required_unless_present = "off")]
        file: Option<PathBuf>,
        /// Take the block out: no outbox, and what it still held is dropped.
        #[arg(long, conflicts_with = "file")]
        off: bool,
    },
    /// The messages that are open: what waits, what was sent and still
    /// stands, and what could not be sent, with the reason.
    List {
        /// The settled ones as well. Their words are gone.
        #[arg(long)]
        all: bool,
    },
    /// Answer one of them, by its id or the first characters of it. A run's
    /// question is answered as `factory task answer` does. Anything else
    /// becomes one task for the orchestrator, which carries out what you
    /// decide; nothing more is sent about it.
    Answer {
        id: String,
        #[arg(required_unless_present = "pick")]
        text: Option<String>,
        /// Pick from what it offers, by number: 1 or 1,3, or none. Any text
        /// is then a note beside them.
        #[arg(long)]
        pick: Vec<String>,
        /// Make it a standing rule as well: the orchestrator decides the
        /// like of it this way from now on.
        #[arg(long)]
        always: bool,
    },
    /// What the next bundle of each class would say if it went now.
    Preview,
    /// Send a test to the channel of a class, now.
    Test {
        #[arg(long, default_value = "question")]
        class: factory_core::owner_messages::Class,
    },
}

#[derive(Subcommand)]
enum RuleCmd {
    /// The standing rules there are, and the file they are in.
    List,
    /// Take one out of that file, by its id or the first characters of it.
    /// The rest of the file stays as it is.
    Withdraw { id: String },
}

#[derive(Subcommand)]
enum LoginCmd {
    /// Set the web interface's password, or replace it, which logs every
    /// browser out. Asks for it twice, without showing it. Works over the
    /// control socket only, so it is also the way back in when the password
    /// is forgotten.
    SetPassword,
    /// Whether a password is set, since when, and how many logins are open.
    Status,
    /// End every login. The password stays.
    LogoutEverywhere,
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Bring a declared standing agent up: every instance it keeps
    /// (`start <scope> <name>`), or one -- `--instance 2`, or its id
    /// (`start 'demo/watcher#2'`).
    Start {
        /// The scope, or one instance's id (`demo/watcher#2`).
        scope: String,
        name: Option<String>,
        /// One instance only, counted from 1.
        #[arg(long)]
        instance: Option<u32>,
    },
    /// Take one instance down and leave it down: `demo/watcher` is instance
    /// 1, `'demo/watcher#2'` the second. The others keep running.
    Stop { id: String },
    /// Stop one standing instance and start it again from its declaration as
    /// it reads now -- the harness installed now, the args declared now --
    /// back on the harness conversation it was in (claude `--resume`, codex
    /// `resume`, pi `--session`). Prints that conversation's id; `--json`
    /// returns it as `restart.conversation`.
    ///
    /// Refused, with nothing stopped and a non-zero exit, while it is busy:
    /// somebody is attached to it, it is in the middle of a turn, or it is
    /// waiting on an answer -- the refusal names which, and says "busy", so a
    /// job can try again on its next tick. Also refused when no conversation
    /// is known for it, or its harness cannot resume one, unless `--fresh`.
    /// Needs `agent.restart`: scope reach covers the agent's own scope, and
    /// every scope from the instance's root scope.
    Restart {
        /// One instance's id: `demo/watcher`, or `'demo/watcher#2'`.
        id: String,
        /// Start it on a new conversation when its own cannot be resumed.
        #[arg(long)]
        fresh: bool,
    },
    /// Replace this terminal with one instance's: the daemon resolves its
    /// session and this runs the runtime's own attach command (herdr's), so
    /// detaching works the way it always does. Over `--url`, or with
    /// `--print`, it prints the command instead.
    Attach {
        id: String,
        /// Print the command rather than running it.
        #[arg(long)]
        print: bool,
    },
    /// Keep N standing sessions of a standing agent up (`instances:`), or move
    /// the count by +N / -N. Written into the scope's own config; instances
    /// that are busy or that somebody is attached to are never stopped. A count
    /// that takes all of `max_sessions` is kept, with a warning: no task of the
    /// agent can start then.
    Scale {
        scope: String,
        name: String,
        /// `3`, `+1` or `-1`.
        #[arg(allow_hyphen_values = true)]
        instances: String,
    },
    /// Set how many sessions of an agent may be open at once (`max_sessions:`):
    /// its standing instances and the runs of its tasks together. Written into
    /// the scope's own config and in force at once, without a restart; tasks
    /// waiting for a slot start within seconds once it allows them. A lower
    /// limit ends nothing that is open. Refused below the instances the agent
    /// keeps (`agent scale` changes those). Taking the limit away, and the
    /// scope's own `max_sessions`, stay edits of the scope's config.
    MaxSessions {
        scope: String,
        name: String,
        max_sessions: u32,
    },
    /// Add an agent to a scope's own config. The file holds one declaration as
    /// it stands under `agents:`, in YAML or JSON:
    ///
    ///   { name: reviewer, harness: claude-code, role: worker }
    ///
    /// A name the scope already declares is refused, never replaced. `agent
    /// scale`, `agent max-sessions` and `agent rename` change the count, the
    /// limit and the name of one it has; anything else is an edit of the scope's
    /// `.factory/config.yaml`, followed by a restart of the daemon.
    Configure {
        scope: String,
        /// The declaration; `-` reads it from stdin.
        #[arg(long)]
        file: PathBuf,
    },
    /// Rename an agent this scope's own config declares. Its `name:` is
    /// rewritten, tasks still waiting for it move to the new name, and its idle
    /// standing sessions come back up under it. Refused while one of its runs or
    /// standing instances is in flight. Workflows that name it are listed, not
    /// rewritten.
    Rename {
        scope: String,
        from: String,
        to: String,
    },
    /// What its terminal shows right now.
    Output {
        id: String,
        #[arg(long, default_value_t = 200)]
        lines: u32,
    },
    /// Give it a role, or clear the one it was given.
    Role {
        id: String,
        /// The role to give it. Leave it out to go back to the config's.
        role: Option<String>,
    },
    /// Put one standing instance on another harness or model than its
    /// declaration's, or back on it with `--config`. The choice is kept with
    /// that instance, over restarts, and the config file is not touched.
    ///
    /// An instance that is up starts a new session on them: the conversation it
    /// was in is left behind, and its id printed. Refused, with nothing
    /// stopped, while it is busy -- somebody is attached to it, it is in the
    /// middle of a turn, or it is waiting on an answer -- unless `--force`.
    /// Tasks started for the agent keep running on its declaration.
    Harness {
        /// One instance's id: `demo/watcher`, or `'demo/watcher#2'`.
        id: String,
        /// `claude-code`, `codex`, `pi`, `opencode`, or a plugin's.
        #[arg(required_unless_present = "config")]
        harness: Option<String>,
        /// The model, as that harness's own `--model` takes it. Left out, it is
        /// the harness's default. `factory agent models <harness>` lists them.
        #[arg(long)]
        model: Option<String>,
        /// Back to what the config says.
        #[arg(long, conflicts_with_all = ["harness", "model"])]
        config: bool,
        /// Also while it is busy, losing what it is in the middle of.
        #[arg(long)]
        force: bool,
    },
    /// List the models a harness can be started with, as the harness says.
    Models { harness: String },
    /// Type at it: text, then any keys. `--key enter` submits.
    Input {
        id: String,
        #[arg(short, long)]
        text: Option<String>,
        /// Repeatable: `--key enter`, `--key esc`, `--key ctrl-c`.
        #[arg(long = "key")]
        keys: Vec<String>,
    },
}

#[derive(Subcommand)]
enum BudgetCmd {
    /// Let work go on for the rest of the UTC month although a budget that
    /// holds has reached its limit. For the owner; recorded for good.
    #[command(group(clap::ArgGroup::new("what").required(true).args(["scope", "task"])))]
    Release {
        /// The whole budget of this scope.
        #[arg(long)]
        scope: Option<String>,
        /// This task only, from every budget.
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Subcommand)]
enum KnowledgeCmd {
    /// Copy a directory tree into the vault, preserving relative paths so
    /// `[[area/page]]` still resolves afterwards. Pages and documents travel
    /// together; nothing already there is ever edited or deleted.
    Import {
        source: PathBuf,
        /// Add to this scope's folder of the vault; `--into` is then relative
        /// to it.
        #[arg(long)]
        scope: Option<String>,
        /// Where under the vault the tree lands. Defaults to the vault root.
        #[arg(long)]
        into: Option<String>,
        /// Replace a target that already exists, instead of skipping it.
        #[arg(long)]
        overwrite: bool,
    },
    /// Add one or more files to the vault. Without `--into`, each file finds
    /// its own default: the vault root for a `.md` file, `documents/` for
    /// anything else.
    Add {
        files: Vec<PathBuf>,
        /// Add to this scope's folder of the vault; `--into` is then relative
        /// to it.
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        into: Option<String>,
        #[arg(long)]
        overwrite: bool,
    },
    /// Find pages by words and tags, best first. Prints each page's path and
    /// why it matched -- never its text; open the file to read it.
    Search {
        /// Words to look for. Quote them or not; they are joined either way.
        words: Vec<String>,
        /// Only pages carrying this tag. Repeat for more; a page needs all.
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Search what this scope, its sub-scopes and the scopes above it own,
        /// and weigh pages whose `area` is it. An agent's own scope is used
        /// when it gives none; without one, everything is searched.
        #[arg(long)]
        scope: Option<String>,
        /// How many pages at most (default 10, never more than 50).
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Subcommand)]
enum WorkflowCmd {
    /// The control plan (`#118`) a workflow, a task or a scope's category is
    /// held to: the steps its policy controls and quality attributes
    /// require, which of them a run gets injected as locked gates, which
    /// authored gate nodes already satisfy one, and the before/after rules
    /// the graph breaks. A preview for authors -- the daemon enforces the
    /// same plan when a run reports done.
    Lint {
        /// A stored workflow's id.
        workflow: Option<String>,
        /// Lint a task instead, as the one-node workflow it runs as.
        #[arg(long, conflicts_with = "workflow")]
        task: Option<String>,
        /// With neither a workflow nor a task: the scope whose plan to show.
        #[arg(long)]
        scope: Option<String>,
        /// The category to plan for, instead of the one the workflow or
        /// task names (or `default`).
        #[arg(long)]
        category: Option<String>,
    },
    /// Every workflow definition, or a scope's.
    List {
        #[arg(long)]
        scope: Option<String>,
    },
    /// One definition: its inputs, nodes, edges and ordered exits.
    Show { id: String },
    /// Create a workflow from a YAML or JSON file shaped like
    /// `WorkflowDraft` -- `name`, `scope`, `inputs`, `nodes`, `edges`.
    Create {
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Replace a workflow's definition with a file's. A run already going
    /// keeps the revision it started with.
    Update {
        id: String,
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Start a run. Each input the workflow declares is `--input name=value`.
    Start {
        id: String,
        #[arg(long = "input", value_name = "NAME=VALUE")]
        inputs: Vec<String>,
    },
    /// A workflow's runs, newest first -- or every run, without an id.
    Runs {
        id: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// One run: every node's status, task, route, and repeated round.
    Run { run_id: String },
    /// Cancel a run and every task of it still going.
    Cancel { run_id: String },
}

#[derive(Subcommand)]
enum RunCmd {
    /// The runs of a task, newest first.
    List {
        task_id: Option<String>,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
    /// One run.
    Show { id: String },
    /// The evidence a run's required steps left (`#118`): who ran each
    /// gate, on which commit, and what it found. Append-only.
    Attestations { id: String },
    /// Immutable release artifact evidence, as in-toto / SLSA v1 statements.
    Provenance { id: String },
    /// Pass a required person approval before the subject is dispatched.
    Approve {
        id: String,
        #[arg(long)]
        reason: String,
    },
    /// Reject a required approval and keep the line stopped.
    Reject {
        id: String,
        #[arg(long)]
        reason: String,
    },
    /// Accept the verifier's evidence-backed rework proposal.
    Rework { id: String },
    /// One run's usage snapshots as the runtime answered them -- at
    /// dispatch, each turn end and the end -- the record behind the usage
    /// `run show` prints (#117).
    Usage { id: String },
    /// One run's journal.
    Log {
        id: String,
        #[arg(long, default_value_t = 100)]
        limit: u32,
    },
    /// One run's terminal: live while it runs, its transcript afterwards.
    Output {
        id: String,
        #[arg(long, default_value_t = 200)]
        lines: u32,
    },
    /// Answer a blocked run: type the text into its own session and press
    /// enter. Only while the run is blocked. The reason is required and is
    /// journaled, with who gave it, as an intervention; the text is not.
    Answer {
        id: String,
        text: String,
        #[arg(long)]
        reason: String,
    },
}

/// The answers a question offers to pick from (`#463`).
#[derive(clap::Args)]
struct ChoiceArgs {
    /// An answer to pick from, a line of at most 120 characters; repeat it,
    /// for 2 to 4 answers, or up to 12 with --multi.
    #[arg(long = "option")]
    options: Vec<String>,
    /// Several of them may be picked, not just one.
    #[arg(long, requires = "options")]
    multi: bool,
    /// With --multi, the fewest to pick; without it none is an answer too.
    #[arg(long, requires = "multi")]
    min: Option<u32>,
    /// With --multi, the most to pick.
    #[arg(long, requires = "multi")]
    max: Option<u32>,
}

impl ChoiceArgs {
    fn choice(self) -> Option<Choice> {
        let Self { options, multi, min, max } = self;
        (!options.is_empty()).then_some(Choice { options, multi, min, max })
    }
}

/// `--pick 1,3` as positions from 0. `none` picks nothing, and says so.
fn picked(pick: &[String]) -> Result<Vec<usize>> {
    let words: Vec<&str> = pick.iter().flat_map(|p| p.split([',', ' '])).filter(|w| !w.is_empty()).collect();
    if let [none] = words.as_slice() {
        if none.eq_ignore_ascii_case("none") {
            return Ok(Vec::new());
        }
    }
    words
        .iter()
        .map(|w| match w.parse::<usize>() {
            Ok(n) if n > 0 => Ok(n - 1),
            _ => Err(anyhow!("--pick takes the numbers of the options, such as 1,3, or none; not {w:?}")),
        })
        .collect()
}

#[derive(Subcommand)]
enum DecisionCmd {
    /// Answer the question: the text goes to the blocked agent as the
    /// answer, typed into its session or carried into its resumed one.
    Answer {
        #[arg(required_unless_present = "pick")]
        text: Option<String>,
        /// Pick from the options the question offers, by number: 1 or 1,3,
        /// or none. Any text is then a note beside them.
        #[arg(long)]
        pick: Vec<String>,
        /// Why, with the evidence. Recorded beside the answer.
        #[arg(long)]
        reason: String,
        /// The decision task; `FACTORY_TASK_ID` in its own session.
        #[arg(long)]
        task: Option<String>,
    },
    /// Deal with something that was waiting for the owner, so that it goes
    /// no further: nothing is sent about it for as long as its source still
    /// reports it. Not for a question or an approval that still waits.
    Settle {
        /// Which of the messages the decision task holds, by the first
        /// characters of its id. Not needed when it holds one.
        item: Option<String>,
        /// What you did, or why nothing needs doing. The owner reads it.
        #[arg(long)]
        reason: String,
        #[arg(long)]
        task: Option<String>,
    },
    /// Leave it to the owner, saying why, with options the owner can answer
    /// by picking. Without any, the owner gets the ones a question came
    /// with. With `notifications.manager_first` it must also say what was
    /// tried, why only the owner can decide, and what you would do.
    Escalate {
        /// Which of the messages the decision task holds, by the first
        /// characters of its id. Not needed when it holds one.
        item: Option<String>,
        #[arg(long)]
        reason: String,
        /// What you did or looked up to settle it yourself.
        #[arg(long)]
        tried: Option<String>,
        /// Why only the owner can decide: money, people, legal, secret,
        /// irreversible, sensitive or preference.
        #[arg(long)]
        why: Option<factory_core::owner_messages::Why>,
        /// What you would do.
        #[arg(long)]
        recommend: Option<String>,
        #[command(flatten)]
        choice: ChoiceArgs,
        #[arg(long)]
        task: Option<String>,
    },
}

#[derive(Subcommand)]
enum TaskCmd {
    /// List tasks.
    List {
        /// A status, or `failed` (blocked by a failed run) or `closed`
        /// (done or cancelled).
        #[arg(long)]
        status: Option<StatusFilter>,
        #[arg(long)]
        scope: Option<String>,
        /// Only direct children produced from this parent task.
        #[arg(long)]
        parent: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Create a task. Creating does not start it: nothing dispatches a
    /// pending task on its own, so pass `--run`, give it a `--schedule`/`--after`, or
    /// run it later with `factory task run <id>`.
    Create {
        title: String,
        /// What the agent is being asked to do.
        #[arg(short, long, default_value = "")]
        instructions: String,
        #[arg(long)]
        scope: Option<String>,
        /// An agent the scope declares (`assistant`), or any adapter (`pi`).
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        runtime: Option<String>,
        /// `every 300`, `every 5m`, or a cron expression.
        #[arg(long)]
        schedule: Option<String>,
        /// Start once all these tasks are done. Repeat for multiple parents.
        #[arg(long, conflicts_with_all = ["schedule", "run"])]
        after: Vec<String>,
        /// The IANA timezone a cron schedule's fields are read in, as in
        /// `Europe/Berlin`. Without it they are UTC.
        #[arg(long, requires = "schedule")]
        timezone: Option<String>,
        /// How long one run will take: 40m, 1h30m, or plain seconds. Every
        /// task needs one; it never stops a run. `auto` takes the value that
        /// finished work like this proposes, when there is enough of it.
        #[arg(long, value_parser = parse_estimate, value_name = "DURATION|auto")]
        estimate: Option<EstimateArg>,
        /// Low and high for a range; `--estimate` is the expected value. With
        /// neither, one number means give or take half of it.
        #[arg(long, value_parser = parse_time)]
        estimate_low: Option<u64>,
        #[arg(long, value_parser = parse_time)]
        estimate_high: Option<u64>,
        /// Low, expected and high API-equivalent dollar estimate.
        #[arg(long)]
        estimate_cost_low: Option<f64>,
        #[arg(long)]
        estimate_cost: Option<f64>,
        #[arg(long)]
        estimate_cost_high: Option<f64>,
        /// Seconds this task's agent has to acknowledge a run.
        #[arg(long)]
        ack_timeout: Option<u64>,
        /// Seconds a run of this task may take.
        #[arg(long)]
        timeout: Option<u64>,
        /// Seconds a run may sit `blocked` waiting for a human before the
        /// daemon gives up on it too.
        #[arg(long)]
        blocked_timeout: Option<u64>,
        /// How a failed *scheduled* run of this task is retried: `none`, or
        /// `<attempts>x<backoff>` as in `3x5m`. Unset uses the daemon's
        /// default -- see `factory task show` on an existing task for what
        /// that resolves to.
        #[arg(long)]
        retry: Option<String>,
        /// Repeatable: `--label area=infra`.
        #[arg(long = "label")]
        labels: Vec<String>,
        /// Give this task its own git worktree, made fresh before each run.
        /// On unless you pass `--no-worktree`.
        #[arg(long)]
        worktree: bool,
        #[arg(long)]
        no_worktree: bool,
        /// Hand each run the knowledge pages that match this task's title and
        /// instructions, searched when the run starts.
        #[arg(long)]
        knowledge_hints: bool,
        /// What kind of work this is -- `feature`, `bugfix`, `release`,
        /// `docs` -- which picks the control plan its runs are held to.
        /// Without it the task is planned as `default`.
        #[arg(long)]
        category: Option<String>,
        /// The owner's standing approval for this task's runs to send its
        /// result through this channel (`factory notify <channel>`), with
        /// no person in the loop. Only that channel, and nothing else the
        /// run does; only the owner can give it.
        #[arg(long, value_name = "CHANNEL")]
        deliver: Option<String>,
        /// Dispatch it immediately as well.
        #[arg(long)]
        run: bool,
    },
    /// Change a task. Only what you pass is touched.
    Edit {
        id: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(short, long)]
        instructions: Option<String>,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        runtime: Option<String>,
        /// `every 300`, `every 5m`, or a cron expression.
        #[arg(long)]
        schedule: Option<String>,
        /// The IANA timezone a cron schedule's fields are read in, as in
        /// `Europe/Berlin`. Without it they are UTC. Goes with `--schedule`,
        /// which it is part of: an edit restates the whole schedule.
        #[arg(long, requires = "schedule")]
        timezone: Option<String>,
        /// Drop the schedule and go back to manual.
        #[arg(long)]
        no_schedule: bool,
        /// How long one run will take: 40m, 1h30m, or plain seconds. `auto`
        /// goes back to what finished work proposes.
        #[arg(long, value_parser = parse_estimate, value_name = "DURATION|auto")]
        estimate: Option<EstimateArg>,
        #[arg(long, value_parser = parse_time)]
        estimate_low: Option<u64>,
        #[arg(long, value_parser = parse_time)]
        estimate_high: Option<u64>,
        #[arg(long)]
        estimate_cost_low: Option<f64>,
        #[arg(long)]
        estimate_cost: Option<f64>,
        #[arg(long)]
        estimate_cost_high: Option<f64>,
        #[arg(long)]
        ack_timeout: Option<u64>,
        #[arg(long)]
        timeout: Option<u64>,
        #[arg(long)]
        blocked_timeout: Option<u64>,
        /// Go back to the instance defaults.
        #[arg(long)]
        default_timeouts: bool,
        /// `none`, or `<attempts>x<backoff>` as in `3x5m`.
        #[arg(long)]
        retry: Option<String>,
        /// Go back to the daemon's default retry policy.
        #[arg(long)]
        default_retry: bool,
        /// Repeatable; replaces the whole set.
        #[arg(long = "label")]
        labels: Vec<String>,
        /// Hand each run the knowledge pages that match this task.
        #[arg(long, conflicts_with = "no_knowledge_hints")]
        knowledge_hints: bool,
        /// Stop handing runs knowledge pages.
        #[arg(long)]
        no_knowledge_hints: bool,
        /// Stop the schedule firing, keeping it: nothing runs on its own
        /// until it is resumed.
        #[arg(long, conflicts_with = "resume_schedule")]
        pause_schedule: bool,
        /// Start a paused schedule again, from now -- the slots it passed
        /// while paused are not caught up.
        #[arg(long)]
        resume_schedule: bool,
        /// Why -- journaled with who asked when the edit pauses or resumes
        /// the schedule.
        #[arg(long)]
        reason: Option<String>,
        /// Set the category its runs are planned as.
        #[arg(long, conflicts_with = "default_category")]
        category: Option<String>,
        /// Go back to the default category.
        #[arg(long)]
        default_category: bool,
        /// Give, or move, the standing approval for this task's result
        /// delivery through a channel. Owner only; journaled.
        #[arg(long, value_name = "CHANNEL", conflicts_with = "no_deliver")]
        deliver: Option<String>,
        /// Withdraw the task's standing delivery approval. Owner only.
        #[arg(long)]
        no_deliver: bool,
    },
    /// Show one task.
    Show { id: Option<String> },
    /// Dispatch a task now. Journaled with who asked, and why if you say.
    Run {
        id: Option<String>,
        #[arg(long)]
        reason: Option<String>,
        /// Resume the task's newest run's harness session (`#178`) instead
        /// of starting fresh. Refused unless that run is terminal and ended
        /// on an infrastructure failure (an ack timeout, a run timeout, a
        /// session gone, or a dispatch failure after a session had already
        /// come up); from there Factory falls back to a fresh session --
        /// journaled with the reason -- for anything that stops the resume
        /// itself from going through.
        #[arg(long = "continue")]
        continue_run: bool,
        /// Run before upstream releases it. Requires a journaled --reason.
        #[arg(long, requires = "reason")]
        override_wait: bool,
    },
    /// Stop a running task and close its session. Journaled with who
    /// asked, and why if you say.
    Cancel {
        id: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Close a task on purpose, with a reason: `completed`, `not_planned`
    /// (won't do) or `duplicate`. Works with no run in progress -- a task
    /// blocked by a failure waits for exactly this. Journaled with who
    /// closed it, and the note if you give one.
    Close {
        id: Option<String>,
        /// completed, not_planned or duplicate.
        #[arg(long, value_parser = parse_close_reason)]
        reason: CloseReason,
        /// The task this one duplicates (with --reason duplicate).
        #[arg(long)]
        duplicate_of: Option<String>,
        /// Why, in a few words.
        #[arg(long)]
        note: Option<String>,
    },
    /// Answer the question a task is waiting on. Typed into its run's
    /// session while that is still open; once the session is gone -- the
    /// blocked timeout closed it, or it was lost -- a new attempt resumes
    /// the same conversation with your answer. Journaled with who answered,
    /// and why if you say; your text is not.
    Answer {
        id: String,
        #[arg(required_unless_present = "pick")]
        text: Option<String>,
        /// Pick from the options the question offers, by number: 1 or 1,3,
        /// or none. `factory stats attention` lists them. Any text is then a
        /// note beside them.
        #[arg(long)]
        pick: Vec<String>,
        /// Make it a standing rule as well: the orchestrator answers the
        /// like of it this way from now on. `factory rule list` shows them.
        #[arg(long)]
        always: bool,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Put a closed task back to pending. Journaled with who asked, and
    /// why if you say.
    Reopen {
        id: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Pass over a scheduled task's next slot: the one after it is the next
    /// firing. A queued retry is the next slot, and is dropped. Journaled
    /// with who asked, and why if you say.
    SkipNext {
        id: Option<String>,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Delete a task.
    Delete { id: Option<String> },
    /// The task's journal.
    Log {
        id: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Recent terminal output from the task's session.
    Output {
        id: Option<String>,
        #[arg(long, default_value_t = 120)]
        lines: u32,
    },
    /// Say how a task is going. This is what a dispatched agent calls.
    Report {
        id: Option<String>,
        #[arg(long)]
        status: Option<RunStatus>,
        #[arg(short, long)]
        message: Option<String>,
        /// Your own estimate of the whole run, such as 40m: with your first
        /// report. The task's value is kept beside it, and both are measured.
        #[arg(long, value_parser = parse_time, value_name = "DURATION")]
        estimate: Option<u64>,
        /// With `--status blocked`: answers to your question to pick from.
        #[command(flatten)]
        choice: ChoiceArgs,
        #[arg(long)]
        result: Option<String>,
        /// On `done`, select one declared `agent:` exit of this workflow node.
        #[arg(long = "send-to", requires = "status")]
        send_to: Option<String>,
        /// Read the result's body from a file instead of (or alongside)
        /// --result -- the `shell` agent's own report line uses this to
        /// carry a command's captured stdout, which can hold quotes, `$`,
        /// backticks and newlines that would not survive being typed inline.
        /// Combines with --result rather than conflicting with it:
        /// --result becomes a header, this file's content becomes the body,
        /// joined by a blank line -- unless the file is empty, in which case
        /// the header alone is the result. Tail-truncated to the last 64 KiB
        /// on a UTF-8 boundary, with non-UTF-8 bytes decoded lossily and a
        /// truncation marker prepended, so a noisy command cannot blow up
        /// the task record.
        #[arg(long = "result-file")]
        result_file: Option<PathBuf>,
        /// Capture a release artifact from this run's working directory.
        /// Repeat for multiple files; only valid with --status done.
        #[arg(long = "artifact", requires = "status")]
        artifacts: Vec<String>,
        #[arg(long)]
        error: Option<String>,
        /// Defaults to FACTORY_TASK_TOKEN, which the daemon sets in the
        /// session alongside FACTORY_TOKEN.
        #[arg(long = "run-token", env = "FACTORY_TASK_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
    /// `#275`: file a suggestion -- friction or an improvement idea -- on
    /// this task's active run. Usable any number of times during the run,
    /// authenticated the same way `report` is, and needs no grant: every
    /// role that can hold a run at all can use this on it. Never a
    /// substitute for `--status blocked` when you genuinely cannot
    /// continue, and never put a secret in it -- there is nothing here to
    /// redact, so leave it out instead. Factory records the run, task,
    /// scope, agent, harness, session and usage so far on its own; filing
    /// one changes nothing about the run itself and does not act on it --
    /// that happens, if at all, through a person pressing "create
    /// improvement task", never automatically and never by you.
    Suggest {
        id: Option<String>,
        /// capability, docs, spec, process, entity or other.
        #[arg(long, value_parser = parse_suggestion_kind)]
        kind: factory_core::protocol::SuggestionKind,
        /// What should change, as precisely as you can: a level and entity
        /// (`L2 sandbox <name>`, `L3 role <name>`, `L2 secret <name>`), a
        /// file path, a workflow, or a task id.
        #[arg(long)]
        target: String,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        detail: Option<String>,
        /// Your own estimate of tokens burned on this, if you can tell.
        #[arg(long = "wasted-tokens")]
        wasted_tokens: Option<u64>,
        #[arg(long = "run-token", env = "FACTORY_TASK_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
    /// Attach an immutable CycloneDX scan document to this run.
    Attach {
        #[arg(long)]
        kind: AttachmentKind,
        file: PathBuf,
        /// Defaults to FACTORY_TASK_ID.
        #[arg(long)]
        id: Option<String>,
        #[arg(long = "run-token", env = "FACTORY_TASK_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
    /// What a harness's turn-end hook runs -- Claude Code's `Stop` and
    /// `StopFailure`, from the settings file Factory generates for a run.
    /// Not for agents: it reads the hook's JSON from stdin, prints nothing,
    /// and exits 0 whatever happens, because it runs inside the harness and
    /// must never be the thing that disturbs a turn.
    #[command(hide = true)]
    TurnEnded {
        id: Option<String>,
        #[arg(long, value_enum)]
        event: HookEvent,
        #[arg(long = "run-token", env = "FACTORY_TASK_TOKEN", hide_env_values = true)]
        token: Option<String>,
    },
    /// What a sandboxed Claude Code run's status line runs: keeps the running
    /// cost its JSON carries as a usage document in `--out`, for the daemon to
    /// read before the sandbox goes. Not for agents, and like the hook above
    /// it prints nothing and exits 0 whatever happens.
    #[command(hide = true)]
    UsageLine {
        #[arg(long)]
        out: PathBuf,
        /// The run resumed a conversation, whose earlier cost Claude Code
        /// counts on from: take what it shows first off every later figure.
        #[arg(long)]
        resumed: bool,
    },
}

/// Which hook fired, as `task turn-ended --event` spells it.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum HookEvent {
    Stop,
    StopFailure,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if let Command::RecoveryJournal(command) = &cli.command {
        let root = cli.root.as_deref().ok_or_else(|| anyhow!("offline recovery-journal requires --root (or FACTORY_ROOT)"))?;
        return offline_recovery(root, command, cli.json);
    }
    let located =
        cli.token().and_then(|token| Client::locate(cli.socket.clone(), cli.url.clone(), cli.root.clone(), token));
    let client = match located {
        Err(_) if matches!(&cli.command, Command::Work(command) if command.is_hook()) => return Ok(()),
        located => located?,
    };

    match cli.command {
        Command::RecoveryJournal(_) => unreachable!("offline command is handled before locating any client"),
        Command::Bridge(BridgeCommand::Imessage(options)) => bridge::run(client, options).await,
        Command::Work(command) => work::run(client, command, cli.json).await,
        Command::Status => {
            let payload = client.send(Request::Status).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Status { status } => {
                    let mut out = format!(
                        "{}  ({})\n  root        {}\n  version     {}\n  uptime      {}s\n  tasks       {} total, {} active\n  interfaces  {}\n  watching    {} subscriber(s)\n  socket      {}",
                        status.instance,
                        status.instance_id,
                        status.root,
                        status.version,
                        status.uptime_seconds,
                        status.tasks_total,
                        status.tasks_active,
                        status.interfaces.join(", "),
                        status.subscribers,
                        client.endpoint(),
                    );
                    if !status.capacity.is_empty() {
                        out.push_str("\n  capacity    ");
                        let rows: Vec<String> = status
                            .capacity
                            .iter()
                            .map(|c| {
                                if c.waiting > 0 {
                                    format!("{} {}/{}, {} waiting", c.agent, c.in_use, c.max, c.waiting)
                                } else {
                                    format!("{} {}/{}", c.agent, c.in_use, c.max)
                                }
                            })
                            .collect();
                        out.push_str(&rows.join("; "));
                    }
                    Some(out)
                }
                _ => None,
            })
        }

        Command::Env { name, scope } => {
            let payload = client.send(Request::Environments { scope }).await?;
            match name {
                None => print(&payload, cli.json, env_list_text),
                Some(name) => {
                    let Payload::Environments { report } = &payload else {
                        return print(&payload, cli.json, |_| None);
                    };
                    let card = report
                        .environments
                        .iter()
                        .find(|c| c.name == name)
                        .ok_or_else(|| anyhow!("no environment named {name:?} is declared or deployed to"))?;
                    if cli.json {
                        println!("{}", serde_json::to_string_pretty(card)?);
                        Ok(())
                    } else {
                        println!("{}", env_detail_text(card, &report.deployments, report.generated_at));
                        Ok(())
                    }
                }
            }
        }

        Command::Promote { environment, deployment } => {
            let payload = client.send(Request::EnvironmentPromote(factory_core::environments::Promote { environment, deployment })).await?;
            print(&payload, cli.json, |payload| match payload {
                Payload::WorkflowRun { run } => Some(format!("promotion workflow {}; deployment waits for owner approval", run.id)),
                _ => None,
            })
        }
        Command::Recover { environment, reason } => {
            let payload = client.send(Request::EnvironmentRecover(factory_core::environments::Recover { environment, reason })).await?;
            print(&payload, cli.json, |payload| match payload {
                Payload::WorkflowRun { run } => Some(format!("recovery workflow {}; command waits for owner approval", run.id)),
                _ => None,
            })
        }
        Command::EnvironmentCheck { environment } => {
            let payload = client.send(Request::EnvironmentCheck { environment }).await?;
            let passed = matches!(&payload, Payload::EnvironmentVerification { verification } if verification.ok && !verification.checks.is_empty());
            print(&payload, cli.json, |payload| match payload {
                Payload::EnvironmentVerification { verification } => Some(format!("{}: {} health checks", if passed { "passed" } else { "FAILED" }, verification.checks.len())),
                _ => None,
            })?;
            if !passed { return Err(anyhow!("environment verification did not pass")); }
            Ok(())
        }
        Command::Deploy(cmd) => match cmd {
            DeployCmd::MirrorPlan { id } => {
                let payload = client.send(Request::DeployMirrorPlan { id }).await?;
                print(&payload, cli.json, |payload| match payload {
                    Payload::DeploymentMirrorPlan { plan } => Some(format!("{}: {} {} at {} → {}\nverified: {:?}\napproval: {}\nThis creates GitHub deployment events (task factory:mirror). Inspect downstream automation before approving.",
                        plan.deployment, plan.repository, plan.environment, plan.commit, plan.state, plan.verified, plan.approval)),
                    _ => None,
                })
            }
            DeployCmd::Publish { id, approval } => {
                let payload = client.send(Request::DeployPublish { id, approval }).await?;
                let published = matches!(&payload, Payload::DeploymentMirror { receipt } if receipt.phase == factory_core::environments::DeploymentMirrorPhase::Published);
                print(&payload, cli.json, |payload| match payload {
                    Payload::DeploymentMirror { receipt } => Some(format!("{:?}: {} {}{}", receipt.phase, receipt.plan.repository, receipt.plan.deployment,
                        receipt.error.as_ref().map(|error| format!(" — {error}")).unwrap_or_default())),
                    _ => None,
                })?;
                if !published { return Err(anyhow!("deployment mirror was not published; its failure receipt is stored")); }
                Ok(())
            }
            DeployCmd::Start { environment, strict_verification, scope, release, via, started_at } => {
                let req = factory_core::environments::DeployStart {
                    environment,
                    strict_verification,
                    scope,
                    release: release.facts()?,
                    via,
                    started_at: started_at.as_deref().map(parse_rfc3339).transpose()?,
                };
                let payload = client.send(Request::DeployStart(req)).await?;
                // The bare id, so a script can keep it: id=$(factory deploy start ...)
                print(&payload, cli.json, |p| match p {
                    Payload::Deployment { deployment } => Some(deployment.id.clone()),
                    _ => None,
                })
            }
            DeployCmd::Finish { id, status, reason, no_verify } => {
                let wanted = parse_deploy_status(&status)?;
                let req = factory_core::environments::DeployFinish { id, status: wanted, reason, verify: !no_verify };
                let payload = client.send(Request::DeployFinish(req)).await?;
                print(&payload, cli.json, deployment_text)?;
                refused_success(&payload, wanted)
            }
            DeployCmd::Record { environment, scope, release, status, reason, via, started_at, no_verify } => {
                let wanted = parse_deploy_status(&status)?;
                let start = factory_core::environments::DeployStart {
                    environment,
                    strict_verification: false,
                    scope,
                    release: release.facts()?,
                    via,
                    started_at: started_at.as_deref().map(parse_rfc3339).transpose()?,
                };
                let Payload::Deployment { deployment } = client.send(Request::DeployStart(start)).await? else {
                    return Err(anyhow!("the daemon did not answer with a deployment"));
                };
                let finish = factory_core::environments::DeployFinish {
                    id: deployment.id.clone(),
                    status: wanted,
                    reason,
                    verify: !no_verify,
                };
                let payload = client.send(Request::DeployFinish(finish)).await?;
                print(&payload, cli.json, deployment_text)?;
                refused_success(&payload, wanted)
            }
            DeployCmd::List { environment, scope, limit } => {
                let payload = client.send(Request::Environments { scope }).await?;
                let Payload::Environments { report } = &payload else {
                    return print(&payload, cli.json, |_| None);
                };
                let rows: Vec<&factory_core::environments::Deployment> = report
                    .deployments
                    .iter()
                    .filter(|d| environment.as_ref().is_none_or(|e| &d.environment == e))
                    .take(limit)
                    .collect();
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&rows)?);
                } else {
                    println!("{}", deployments_table(&rows, report.generated_at));
                }
                Ok(())
            }
        },

        Command::Release(cmd) => match cmd {
            ReleaseCmd::Add { scope, release } => {
                let req = factory_core::environments::ReleaseAdd { scope, release: release.facts()? };
                let payload = client.send(Request::ReleaseAdd(req)).await?;
                print(&payload, cli.json, |p| match p {
                    Payload::ReleaseAdded { scope, release } => {
                        Some(format!("release {} added to {scope}", short(&release.commit)))
                    }
                    _ => None,
                })
            }
            ReleaseCmd::List { scope } => {
                let payload = client.send(Request::Environments { scope }).await?;
                let Payload::Environments { report } = &payload else {
                    return print(&payload, cli.json, |_| None);
                };
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&report.releases)?);
                    return Ok(());
                }
                if report.releases.is_empty() {
                    println!("no releases recorded yet");
                    return Ok(());
                }
                println!("{:<10} {:<28} {:<16} {:<18} {:>7}  RUNNING ON", "COMMIT", "DESCRIBE", "SCOPE", "FIRST SEEN", "DEPLOYS");
                for r in &report.releases {
                    println!(
                        "{:<10} {:<28} {:<16} {:<18} {:>7}  {}",
                        short(&r.facts.commit),
                        r.facts.version.as_deref().or(r.facts.describe.as_deref()).unwrap_or("--"),
                        r.scope,
                        r.first_seen.format("%Y-%m-%d %H:%M"),
                        if r.failed_deployments > 0 {
                            format!("{}/{}!", r.deployments, r.failed_deployments)
                        } else {
                            r.deployments.to_string()
                        },
                        if r.running_on.is_empty() { "--".into() } else { r.running_on.join(", ") }
                    );
                }
                Ok(())
            }
        },

        Command::Infra => {
            let payload = client.send(Request::Infrastructure).await?;
            print(&payload, cli.json, infrastructure_text)
        }

        Command::Notify { channel, text, files, class, key } => {
            let files = notify_files(&files)?;
            let request = if class.is_some() || key.is_some() {
                if channel != factory_core::owner_messages::OWNER || !files.is_empty() {
                    return Err(anyhow!("--class and --key are for `factory notify owner \"<text>\"`, which takes no file"));
                }
                Request::NotifyOwner { text, class, key }
            } else {
                Request::Notify { channel, text, files, reply_to: None, buttons: Vec::new() }
            };
            let payload = client.send(request).await?;
            print(&payload, cli.json, notified_text)
        }

        Command::Notifications { command } => match command.unwrap_or(NotificationsCmd::Show) {
            NotificationsCmd::Show => {
                let payload = client.send(Request::Notifications).await?;
                print(&payload, cli.json, notifications_text)
            }
            NotificationsCmd::Set { file, off: _ } => {
                let notifications = file.map(|file| notifications_from(&file)).transpose()?;
                let payload = client.send(Request::NotificationsSet { notifications, replaces: None }).await?;
                print(&payload, cli.json, notifications_text)
            }
            NotificationsCmd::List { all } => {
                let payload = client.send(Request::OwnerMessages { open_only: !all, limit: None, show: None, class: None }).await?;
                print(&payload, cli.json, owner_messages_text)
            }
            NotificationsCmd::Answer { id, text, pick, always } => {
                let request = Request::OwnerMessageAnswer { id, text: text.unwrap_or_default(), picked: picked(&pick)?, always };
                let payload = client.send(request).await?;
                print(&payload, cli.json, |p| match p {
                    Payload::Text { text } => Some(text.clone()),
                    _ => None,
                })
            }
            NotificationsCmd::Preview => {
                let payload = client.send(Request::NotificationsPreview).await?;
                print(&payload, cli.json, notifications_preview_text)
            }
            NotificationsCmd::Test { class } => {
                let payload = client.send(Request::NotificationsTest { class, channel: None }).await?;
                print(&payload, cli.json, notifications_test_text)?;
                match payload {
                    Payload::NotificationsTest { test } if !test.sent && !test.queued => Err(anyhow!("the test did not reach {}", test.channel)),
                    _ => Ok(()),
                }
            }
        },

        Command::Rule(cmd) => {
            let request = match cmd {
                RuleCmd::List => Request::Rules,
                RuleCmd::Withdraw { id } => Request::RuleWithdraw { id },
            };
            let payload = client.send(request).await?;
            print(&payload, cli.json, rules_text)
        }

        Command::PowerMode { mode } => {
            let request = match mode {
                Some(mode) => Request::HostPowerModeSet { mode },
                None => Request::HostPowerMode,
            };
            let payload = client.send(request).await?;
            print(&payload, cli.json, power_mode_text)
        }

        Command::Dates { scope } => {
            let payload = client.send(Request::ImportantDates { scope }).await?;
            print(&payload, cli.json, |payload| match payload {
                Payload::ImportantDates { report } => Some(report.entries.iter().map(|entry| {
                    let item = &entry.observation;
                    let date = item.expires_at.map(|date| date.to_rfc3339()).unwrap_or_else(|| if item.no_expiry { match item.source { factory_core::renewals::DateSource::GithubAuth => "no reported expiry".into(), factory_core::renewals::DateSource::CodexModel => "served".into(), _ => "no expiry".into() } } else { "unknown".into() });
                    let dependencies = item.affects.iter().map(|dependency| dependency.label.as_str()).collect::<Vec<_>>().join(", ");
                    format!("{}  {date}  {:?} / {:?}{}\n  {}\n  affects: {dependencies}\n  renew: {} · owner: {}\n", item.name, entry.state, item.basis, if entry.resolved { " (resolved by native clock)" } else { "" }, item.detail, item.renew, item.owner)
                }).collect::<Vec<_>>().join("\n")),
                _ => None,
            })
        }

        Command::Backup { command } => match command.unwrap_or(BackupCmd::Status) {
            BackupCmd::Status => {
                let payload = client.send(Request::Backup).await?;
                print(&payload, cli.json, backup_status_text)
            }
            BackupCmd::List => {
                let payload = client.send(Request::Backup).await?;
                print(&payload, cli.json, backup_list_text)
            }
            BackupCmd::Run => {
                let payload = client.send(Request::BackupRun).await?;
                print(&payload, cli.json, backup_run_text)
            }
            BackupCmd::Verify { snapshot, identity } => {
                let identity = identity.as_deref().map(absolute);
                let payload = client.send(Request::BackupVerify { snapshot, identity }).await?;
                print(&payload, cli.json, backup_verify_text)?;
                match payload {
                    Payload::BackupVerify { verification } if !verification.ok => {
                        Err(anyhow!("verification of {} failed", verification.snapshot))
                    }
                    _ => Ok(()),
                }
            }
            BackupCmd::Restore { snapshot, into, identity } => {
                let into = absolute(&into);
                let identity = identity.as_deref().map(absolute);
                let payload = client.send(Request::BackupRestore { snapshot, into, identity }).await?;
                print(&payload, cli.json, backup_restore_text)
            }
        },

        Command::Adapters => {
            let payload = client.send(Request::Adapters).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Adapters { adapters } => {
                    let mut out = String::new();
                    let mut kind = "";
                    for a in adapters {
                        if a.kind != kind {
                            kind = &a.kind;
                            out.push_str(&format!("\n{}\n", kind.to_uppercase()));
                        }
                        out.push_str(&format!(
                            "  {:<14} {:<46} {}\n",
                            a.name, a.description, a.source
                        ));
                    }
                    Some(out.trim_start_matches('\n').trim_end().to_string())
                }
                _ => None,
            })
        }

        Command::Watch => {
            eprintln!("watching {} -- ctrl-c to stop", client.endpoint());
            client
                .subscribe(|msg| {
                    match msg {
                        Response::Ok {
                            data: Payload::Event { event },
                        } => {
                            if cli.json {
                                println!("{}", serde_json::to_string(&event).unwrap_or_default());
                            } else {
                                println!("{}", describe_event(&event));
                            }
                        }
                        Response::Error { message, .. } => eprintln!("! {message}"),
                        _ => {}
                    }
                    true
                })
                .await
        }

        Command::Agents => {
            let payload = client.send(Request::Agents).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Scopes {
                    scopes,
                    roles,
                    scope_roles,
                    ..
                } => {
                    let mut out = String::new();
                    for s in scopes {
                        out.push_str(&format!(
                            "{}  {}\n              id {} · default {} on {}\n",
                            s.name, s.path, s.id, s.default_agent, s.runtime
                        ));
                        for a in &s.agents {
                            let mut flags = vec![
                                match &a.assigned_role {
                                    Some(r) => format!("{r}, given"),
                                    None => a.role.clone(),
                                },
                                a.lifetime.clone(),
                            ];
                            if a.is_default {
                                flags.push("default".into());
                            }
                            if a.autostart {
                                flags.push("autostart".into());
                            }
                            if !a.declared {
                                flags.push("undeclared".into());
                            }
                            // Sent only when it differs from the daemon's (`#385`).
                            if let Some(secs) = a.ack_timeout_seconds {
                                flags.push(format!("ack {secs}s"));
                            }
                            // One standing session keeps its state on the row;
                            // more than one (`#329`) is a count there. Either
                            // way every instance on record gets a line of its
                            // own (`#330`): its id, state, uptime and the
                            // command that attaches to it.
                            let several = a.wanted.is_some_and(|n| n > 1) || a.instances.len() > 1;
                            let state = if several {
                                let up = a.instances.iter().filter(|i| i.state == "ready" || i.state == "starting").count();
                                let stopped = a.instances.iter().filter(|i| i.state == "stopped").count();
                                let mut state = format!("{up}/{} up", a.wanted.unwrap_or(1));
                                if stopped > 0 {
                                    state.push_str(&format!(", stopped {stopped} of {}", a.instances.len()));
                                }
                                state
                            } else {
                                a.state.clone()
                            };
                            out.push_str(&format!(
                                "  {:<20} {:<12} [{}]\n",
                                a.name,
                                state,
                                flags.join(", ")
                            ));
                            if a.instances.is_empty() {
                                if let Some(cmd) = &a.attach {
                                    out.push_str(&format!("      attach: {cmd}\n"));
                                }
                                if let Some(err) = &a.error {
                                    out.push_str(&format!("      error:  {err}\n"));
                                }
                            } else {
                                out.push_str(&instance_lines(a, chrono::Utc::now()));
                            }
                            for w in &a.active {
                                out.push_str(&format!(
                                    "      {} attempt {} ({}) -- {}\n",
                                    w.status, w.attempt, w.trigger, w.task_title
                                ));
                            }
                        }
                        out.push('\n');
                    }
                    // What there is to give an agent, so nobody has to guess a
                    // name and be told no: the roles every scope has, then the
                    // ones a scope has only because it, or a scope above it,
                    // defines them.
                    for r in roles {
                        out.push_str(&format!(
                            "role {:<14} {:<6} {}\n",
                            r.name, r.reach, r.describe
                        ));
                    }
                    for (scope, scoped) in scope_roles {
                        for r in scoped.iter().filter(|r| {
                            matches!(r.origin, factory_core::role::RoleOrigin::Scope { .. })
                        }) {
                            let from = match &r.origin {
                                factory_core::role::RoleOrigin::Scope { scope: from } => from.as_str(),
                                _ => "",
                            };
                            out.push_str(&format!(
                                "role {:<14} {:<6} {}  (in {scope}, from {from})\n",
                                r.name, r.reach, r.describe
                            ));
                        }
                    }
                    Some(out.trim_end().to_string())
                }
                _ => None,
            })
        }

        Command::Agent(cmd) => agent_cmd(cli.json, &client, cmd).await,
        Command::Login(cmd) => login_cmd(cli.json, &client, cmd).await,
        Command::Run(cmd) => run_cmd(cli.json, &client, cmd).await,
        Command::Decision(cmd) => {
            let (task, decision) = match cmd {
                DecisionCmd::Answer { text, pick, reason, task } => {
                    (task, Decision::Answer { text: text.unwrap_or_default(), reason, picked: picked(&pick)? })
                }
                DecisionCmd::Settle { item, reason, task } => (task, Decision::Settle { reason, item }),
                DecisionCmd::Escalate { item, reason, tried, why, recommend, choice, task } => {
                    (task, Decision::Escalate { reason, options: Vec::new(), choice: choice.choice(), item, tried, why, recommend })
                }
            };
            let payload = client.send(Request::DecisionResolve { id: need_id(task)?, decision }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Text { text } => Some(text.clone()),
                _ => None,
            })
        }
        Command::Task(cmd) => task(cli.json, &client, cmd).await,
        Command::Workflow(cmd) => workflow_cmd(cli.json, &client, cmd).await,
        Command::Dependencies { args } => {
            let request = match args.as_slice() {
                [scope] => Request::Dependencies { scope: scope.clone() },
                [verb, scope] if verb == "vex" => Request::DependenciesVex { scope: scope.clone() },
                _ => return Err(anyhow!("use `factory dependencies <scope>` or `factory dependencies vex <scope>`")),
            };
            let payload = client.send(request).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Dependencies { report } => Some(dependencies_text(report)),
                Payload::Text { text } => Some(text.clone()),
                _ => None,
            })
        }

        Command::Knowledge { scope, own, command: None } => {
            // Nothing at all for the whole vault, which an older daemon reads too.
            let view = scope.map(|scope| factory_core::protocol::KnowledgeView { scope: Some(scope), own });
            let payload = client.send(Request::Knowledge(view)).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Knowledge { root, present, legacy, pages, tags, documents, gaps, findings, outside } => {
                    if !*present {
                        return Some(match legacy {
                            Some(old) => format!(
                                "no vault at {root}\n\nfound the old wiki at {old} -- bring it in with:\n  factory knowledge import {old}"
                            ),
                            None => format!("no vault at {root}\n\nstart one with:\n  factory knowledge import <dir>"),
                        });
                    }
                    let total_links: usize = pages.iter().map(|p| p.links.len()).sum();
                    let mut out = format!(
                        "{root}  ({} pages, {total_links} links, {} tags, {} documents, {} gaps)\n",
                        pages.len(),
                        tags.len(),
                        documents.len(),
                        gaps.len(),
                    );
                    if !pages.is_empty() {
                        out.push_str("\nPAGES\n");
                        for p in pages {
                            out.push_str(&format!(
                                "  {:<28} {:<28} scope={:<12} area={:<12} status={:<10} sources={:<3} links={:<3} backlinks={:<3} tags={:<3} documents={}\n",
                                p.id,
                                p.title,
                                p.scope.as_deref().unwrap_or("-"),
                                p.area.as_deref().unwrap_or("-"),
                                p.status.as_deref().unwrap_or("-"),
                                p.sources,
                                p.links.len(),
                                p.backlinks.len(),
                                p.tags.len(),
                                p.documents.len(),
                            ));
                        }
                    }
                    if !tags.is_empty() {
                        out.push_str("\nTAGS\n");
                        for t in tags {
                            out.push_str(&format!("  #{:<24} {} page(s)\n", t.name, t.pages.len()));
                        }
                    }
                    if !documents.is_empty() {
                        out.push_str("\nDOCUMENTS\n");
                        for d in documents {
                            out.push_str(&format!(
                                "  {:<40} {:<6} {:>10} bytes  scope={:<12} referenced by {}\n",
                                d.id,
                                d.ext,
                                d.bytes,
                                d.scope.as_deref().unwrap_or("-"),
                                d.referenced_by.len()
                            ));
                        }
                    }
                    if !gaps.is_empty() {
                        out.push_str("\nGAPS\n");
                        for g in gaps {
                            out.push_str(&format!(
                                "  {:<28} {} pointer(s): {}\n",
                                g.target,
                                g.from.len(),
                                g.from.join(", ")
                            ));
                        }
                    }
                    if !findings.is_empty() {
                        out.push_str("\nFINDINGS\n");
                        for f in findings {
                            out.push_str(&format!(
                                "  {:<22} {:<28} {}\n",
                                finding_kind_str(&f.kind),
                                f.note,
                                f.detail
                            ));
                        }
                    }
                    if !outside.is_empty() {
                        out.push_str("\nLINKED IN OTHER SCOPES\n");
                        for o in outside {
                            out.push_str(&format!(
                                "  {:<40} scope={}\n",
                                o.id,
                                o.scope.as_deref().unwrap_or("-")
                            ));
                        }
                    }
                    Some(out.trim_end().to_string())
                }
                _ => None,
            })
        }

        Command::Knowledge { command: Some(cmd), .. } => knowledge_cmd(cli.json, &client, cmd).await,

        Command::Bench { cmd: None } => {
            let payload = client.send(Request::Benchmarks).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Benchmarks { configurations } => {
                    let pinned = configurations.iter().filter(|c| c.pinned).count();
                    let mut out =
                        format!("{} configuration(s), {pinned} pinned\n", configurations.len());
                    for c in configurations {
                        out.push_str(&format!(
                            "\n{}  model={}{}  sandbox={}  [{}]\n",
                            c.harness,
                            c.model.as_deref().unwrap_or("harness default, not recorded"),
                            c.model_source
                                .as_deref()
                                .map(|s| format!(" ({s})"))
                                .unwrap_or_default(),
                            c.sandbox,
                            if c.pinned { "pinned" } else { "unpinned" },
                        ));
                        if !c.flags.is_empty() {
                            out.push_str(&format!("  flags: {}\n", c.flags.join(", ")));
                        }
                        for a in &c.agents {
                            out.push_str(&format!(
                                "  agent: {}/{}  ({}{})\n",
                                a.scope,
                                a.agent,
                                a.lifetime,
                                if a.declared { "" } else { ", synthesized" },
                            ));
                        }
                        out.push_str(&format!("  missing: {}\n", c.missing.join(", ")));
                    }
                    Some(out.trim_end().to_string())
                }
                _ => None,
            })
        }
        Command::Bench { cmd: Some(cmd) } => bench_cmd(cli.json, &client, cmd).await,
        Command::Dataset(cmd) => dataset_cmd(cli.json, &client, cmd).await,

        Command::Policy { scope, framework, command } => {
            // `--scope`/`--framework` before the subcommand name (or with
            // none at all) are the same flags `status` itself takes after
            // it -- clap hands each occurrence to whichever level asked for
            // it, so `factory policy --scope S status` must not let the
            // leading one quietly vanish under `status`'s own (absent) one.
            let cmd = match command {
                None => PolicyCmd::Status { scope, framework },
                Some(PolicyCmd::Status { scope: s, framework: f }) => {
                    PolicyCmd::Status { scope: s.or(scope), framework: f.or(framework) }
                }
                // `export` takes its own `--scope` too (no `--framework` --
                // an export is not narrowed by one), so the leading flag
                // merges the same way `status`'s does.
                Some(PolicyCmd::Export { scope: s, format }) if framework.is_none() => {
                    PolicyCmd::Export { scope: s.or(scope), format }
                }
                Some(_) if scope.is_some() || framework.is_some() => {
                    return Err(anyhow!(
                        "--scope/--framework before the subcommand only apply to `status`/`export`; \
                         repeat them after the subcommand name if it takes its own"
                    ));
                }
                Some(other) => other,
            };
            policy_cmd(cli.json, &client, cmd).await
        }

        Command::Metrics { ids, scope, window } => {
            let ids: std::result::Result<Vec<MetricId>, String> = ids.into_iter().map(|s| s.parse()).collect();
            let ids = ids.map_err(|e| anyhow!(e))?;
            let payload = client.send(Request::Metrics { ids, scope, window }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Metrics { values, series, registry, findings, rows } if !rows.is_empty() => {
                    Some(metrics_listing_text(values, registry, rows, findings))
                }
                Payload::Metrics { values, series, registry, findings, .. } => {
                    Some(metrics_text(values, series, registry, findings))
                }
                _ => None,
            })
        }

        Command::Dashboard { scope } => {
            let payload = client.send(Request::Dashboard { scope }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Dashboard { tiles, source, .. } => Some(dashboard_text(tiles, source)),
                _ => None,
            })
        }

        Command::Cost { by, since, until, scope, direct } => {
            let group_by: factory_core::usage::CostGroupBy = by.parse().map_err(|e: String| anyhow!(e))?;
            let now = chrono::Utc::now();
            let from = since.as_deref().map(|t| parse_when(t, now)).transpose()?;
            let to = until.as_deref().map(|t| parse_when(t, now)).transpose()?;
            let payload = client.send(Request::Costs { group_by, from, to, scope, direct }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Costs { report } => Some(costs_text(report)),
                _ => None,
            })
        }

        Command::Observe { scope, access: true } => {
            let payload = client.send(Request::ObserveAccess { scope }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::AgentAccess { report } => Some(observe::access_text(report)),
                _ => None,
            })
        }

        Command::Observe { scope, access: false } => {
            let payload = client.send(Request::Observe { scope, wait: true }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Observation { report } => Some(observe::text(report)),
                _ => None,
            })
        }

        Command::Budget { command: Some(BudgetCmd::Release { scope, task, reason }), .. } => {
            let payload = client.send(Request::BudgetRelease { scope, task, reason }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::BudgetReleased { release } => Some(released_text(release)),
                _ => None,
            })
        }
        Command::Budget { scope, by, command: None } => {
            let group_by = by.parse().map_err(|e: String| anyhow!(e))?;
            let payload = client.send(Request::Budget { scope, group_by }).await?;
            print(&payload, cli.json, |p| match p {
                Payload::Budget { report } => Some(budget_text(report)),
                _ => None,
            })
        }
        Command::Goals { scope, cycle, command } => {
            // `--scope`/`--cycle` before the subcommand name (or with none
            // at all) are the same flags `status` itself takes after it --
            // clap hands each occurrence to whichever level asked for it,
            // the same merge `Command::Policy` does above.
            let cmd = match command {
                None => GoalsCmd::Status { scope, cycle },
                Some(GoalsCmd::Status { scope: s, cycle: c }) => GoalsCmd::Status { scope: s.or(scope), cycle: c.or(cycle) },
                Some(_) if scope.is_some() || cycle.is_some() => {
                    return Err(anyhow!(
                        "--scope/--cycle before the subcommand only apply to `status`; repeat \
                         them after the subcommand name if it takes its own"
                    ));
                }
                Some(other) => other,
            };
            goals_cmd(cli.json, &client, cmd).await
        }

        Command::Scenario { scope, command } => {
            // `--scope` before the subcommand name (or with none at all) is
            // the same flag `list` itself takes after it -- the same merge
            // `Command::Policy`/`Command::Goals` do above.
            let cmd = match command {
                None => ScenarioCmd::List { scope },
                Some(ScenarioCmd::List { scope: s }) => ScenarioCmd::List { scope: s.or(scope) },
                Some(_) if scope.is_some() => {
                    return Err(anyhow!(
                        "--scope before the subcommand only applies to `list`; repeat it after \
                         the subcommand name if it takes its own"
                    ));
                }
                Some(other) => other,
            };
            scenario_cmd(cli.json, &client, cmd).await
        }

        Command::Quality { scope, command } => {
            // `--scope` before the subcommand name (or with none at all) is
            // the same flag `status`/`findings` take after it -- the merge
            // `Command::Scenario` does above.
            let cmd = match command {
                None => QualityCmd::Status { scope },
                Some(QualityCmd::Status { scope: s }) => QualityCmd::Status { scope: s.or(scope) },
                Some(QualityCmd::Findings { scope: s }) => QualityCmd::Findings { scope: s.or(scope) },
                Some(_) if scope.is_some() => {
                    return Err(anyhow!(
                        "--scope before the subcommand only applies to `status` and `findings`; repeat \
                         it after the subcommand name if it takes its own"
                    ));
                }
                Some(other) => other,
            };
            quality_cmd(cli.json, &client, cmd).await
        }

        Command::Stats { scope, window, command } => {
            // The same merge `Command::Scenario` does: flags before the
            // subcommand name count for it too.
            let cmd = match command {
                None => StatsCmd::Summary { scope, window },
                Some(StatsCmd::Summary { scope: s, window: w }) => StatsCmd::Summary { scope: s.or(scope), window: w.or(window) },
                Some(StatsCmd::Attention { scope: s }) => StatsCmd::Attention { scope: s.or(scope) },
            };
            stats_cmd(cli.json, &client, cmd).await
        }

        Command::Intake { scope, command } => {
            // The same merge `Command::Scenario` does: `--scope` before the
            // subcommand name counts for `list`.
            let cmd = match command {
                None => IntakeCmd::List { scope },
                Some(IntakeCmd::List { scope: s }) => IntakeCmd::List { scope: s.or(scope) },
                Some(IntakeCmd::Add {
                    scope: s,
                    title,
                    instructions,
                    source,
                    reference,
                    provider,
                    requester,
                    received_at,
                    labels,
                    security,
                }) => IntakeCmd::Add {
                    scope: s.or(scope),
                    title,
                    instructions,
                    source,
                    reference,
                    provider,
                    requester,
                    received_at,
                    labels,
                    security,
                },
                Some(IntakeCmd::SecurityReports { scope: s }) => IntakeCmd::SecurityReports { scope: s.or(scope) },
                Some(_) if scope.is_some() => {
                    return Err(anyhow!(
                        "--scope before the subcommand only applies to `list`, `add` and `security-reports`; \
                         the others name an item"
                    ));
                }
                Some(other) => other,
            };
            intake_cmd(cli.json, &client, cmd).await
        }

        Command::Suggestion { command } => {
            suggestion_cmd(cli.json, &client, command.unwrap_or(SuggestionCmd::List {
                scope: None,
                kind: None,
                target: None,
                state: None,
            })).await
        }
        Command::Memory { command } => learning::memory_cmd(cli.json, &client, command).await,
        Command::Skill { command } => learning::skill_cmd(cli.json, &client, command).await,
        Command::Page { command } => {
            page_cmd(cli.json, &client, command.unwrap_or(PageCmd::List { scope: None })).await
        }
    }
}

async fn page_cmd(json: bool, client: &Client, cmd: PageCmd) -> Result<()> {
    match cmd {
        PageCmd::Publish { name, file, title, data, scope } => {
            let bytes = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let html = String::from_utf8(bytes)
                .map_err(|_| anyhow!("{} is not UTF-8 text; a page is one UTF-8 HTML file", file.display()))?;
            let data = match data {
                Some(path) => {
                    let text = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                    Some(serde_json::from_slice::<serde_json::Value>(&text)
                        .with_context(|| format!("{} is not JSON", path.display()))?)
                }
                None => None,
            };
            let payload = client.send(Request::PagePublish { scope, name, title, html, data }).await?;
            print(&payload, json, |p| match p {
                Payload::PageVersion { scope, name, version } => Some(format!(
                    "published {scope}/{name} version {} ({} bytes)",
                    &version.sha256[..12],
                    version.bytes
                )),
                _ => None,
            })
        }
        PageCmd::List { scope } => {
            let payload = client.send(Request::Pages { scope }).await?;
            print(&payload, json, |p| match p {
                Payload::Pages { pages } => Some(pages_text(pages)),
                _ => None,
            })
        }
        PageCmd::Show { name, scope } => {
            let payload = client.send(Request::PageGet { scope, name }).await?;
            print(&payload, json, |p| match p {
                Payload::Page { page } => Some(page_detail_text(page)),
                _ => None,
            })
        }
        PageCmd::Rollback { name, scope, version } => {
            let payload = client.send(Request::PageRollback { scope, name, version }).await?;
            print(&payload, json, |p| match p {
                Payload::Page { page } => Some(match &page.current {
                    Some(current) => format!("{}/{} shows version {} again", page.scope, page.name, &current.sha256[..12]),
                    None => format!("{}/{} has no version to show", page.scope, page.name),
                }),
                _ => None,
            })
        }
    }
}

fn pages_text(pages: &[factory_core::protocol::ScopePageFact]) -> String {
    if pages.is_empty() {
        return "no scope declares a page (scope.pages)".into();
    }
    pages
        .iter()
        .map(|p| match &p.current {
            Some(v) => format!(
                "{}/{}  {}  version {}  {} bytes  {}  by {}",
                p.scope,
                p.name,
                p.title,
                &v.sha256[..12],
                v.bytes,
                v.published_at.format("%Y-%m-%d %H:%M UTC"),
                v.published_by
            ),
            None => format!("{}/{}  {}  not published yet", p.scope, p.name, p.title),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn page_detail_text(page: &factory_core::protocol::ScopePageFact) -> String {
    let mut out = format!(
        "{}/{}  {}\nmax {} bytes, keeps {} versions\n",
        page.scope, page.name, page.title, page.max_bytes, page.keep
    );
    if page.versions.is_empty() {
        out.push_str("not published yet\n");
    }
    for v in &page.versions {
        let shown = page.current.as_ref().is_some_and(|c| c.sha256 == v.sha256);
        out.push_str(&format!(
            "{} {}  {} bytes{}  {}  by {}{}\n",
            if shown { "*" } else { " " },
            &v.sha256[..12],
            v.bytes,
            v.data_bytes.map(|d| format!(" ({d} data)")).unwrap_or_default(),
            v.published_at.format("%Y-%m-%d %H:%M UTC"),
            v.published_by,
            v.run_id.as_deref().map(|r| format!(", run {r}")).unwrap_or_default()
        ));
    }
    out.trim_end().to_string()
}

async fn intake_cmd(json: bool, client: &Client, cmd: IntakeCmd) -> Result<()> {
    use factory_core::intake::{Decision, NewIntake, SecurityVerdict, SourceKind, WontfixReason};
    let payload = match cmd {
        IntakeCmd::List { scope } => client.send(Request::IntakeBoard { scope }).await?,
        IntakeCmd::Add { title, instructions, scope, source, reference, provider, requester, received_at, labels, security } => {
            let source = match source.as_deref() {
                Some("email") => SourceKind::Email,
                Some("chat") => SourceKind::Chat,
                _ => SourceKind::Cli,
            };
            let received_at = match received_at {
                Some(t) => Some(
                    chrono::DateTime::parse_from_rfc3339(t.trim())
                        .map(|t| t.with_timezone(&chrono::Utc))
                        .map_err(|e| anyhow!("--received-at {t:?} is not RFC 3339: {e}"))?,
                ),
                None => None,
            };
            client
                .send(Request::IntakeAdd(NewIntake {
                    title,
                    instructions,
                    scope,
                    source: Some(source),
                    reference,
                    provider,
                    requester,
                    received_at,
                    labels: parse_labels(&labels)?,
                    security,
                }))
                .await?
        }
        IntakeCmd::Show { id } => client.send(Request::TaskGet { id }).await?,
        IntakeCmd::Triage { id, agent } => client.send(Request::IntakeTriage { id, agent }).await?,
        IntakeCmd::Assess { id, file, decide } => {
            let text = read_file_or_stdin(&file)?;
            let assessment = serde_json::from_str(&text).map_err(|e| anyhow!("not an assessment: {e}"))?;
            client.send(Request::IntakeAssess { id, assessment, decide }).await?
        }
        IntakeCmd::Decide { id, decision, file, run, questions, reason, evidence, duplicate_of } => {
            if file.is_some() && decision != "split" {
                return Err(anyhow!("--file only goes with split"));
            }
            let decision = match decision.as_str() {
                "ready" => Decision::Ready { run },
                "needs-info" => Decision::NeedsInfo { questions },
                "split" => Decision::Split {
                    parts: match file {
                        Some(file) => serde_json::from_str(&read_file_or_stdin(&file)?)
                            .map_err(|e| anyhow!("not a list of parts: {e}"))?,
                        None => Vec::new(),
                    },
                },
                _ => Decision::Wontfix {
                    reason: match reason.as_deref() {
                        Some("duplicate") => WontfixReason::Duplicate,
                        Some("invalid") => WontfixReason::Invalid,
                        Some("out-of-scope") => WontfixReason::OutOfScope,
                        _ => return Err(anyhow!("wontfix needs --reason duplicate|invalid|out-of-scope")),
                    },
                    evidence: evidence.unwrap_or_default(),
                    duplicate_of,
                },
            };
            client.send(Request::IntakeDecide { id, decision }).await?
        }
        IntakeCmd::Publish { id } => client.send(Request::IntakePublish { id }).await?,
        IntakeCmd::Info { id, text, triage, agent } => {
            let answered = client.send(Request::IntakeInfo { id: id.clone(), text }).await?;
            if triage {
                client.send(Request::IntakeTriage { id, agent }).await?
            } else {
                answered
            }
        }
        IntakeCmd::FlagSecurity { id, reason } => client.send(Request::IntakeFlagSecurity { id, reason }).await?,
        IntakeCmd::Security { id, verdict, evidence } => {
            let verdict = match verdict.as_str() {
                "confirm" => SecurityVerdict::Confirm,
                _ => SecurityVerdict::Dismiss,
            };
            client.send(Request::IntakeSecurity { id, verdict, evidence: evidence.unwrap_or_default() }).await?
        }
        IntakeCmd::SecurityReports { scope } => client.send(Request::IntakeSecurityReports { scope }).await?,
    };
    print(&payload, json, |p| match p {
        Payload::IntakeBoard { board } => Some(intake_board_text(board)),
        Payload::Task { task } => Some(intake_item_text(task)),
        Payload::IntakeSecurityReports { reports } => Some(intake_security_reports_text(reports)),
        _ => None,
    })
}

/// A card's line: full id (it is what every other `intake` command takes),
/// age, priority/category/estimate once assessed, the seven axes as a row
/// of marks, the title.
fn read_file_or_stdin(file: &std::path::Path) -> Result<String> {
    if file.as_os_str() == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)?;
        Ok(text)
    } else {
        std::fs::read_to_string(file).map_err(|e| anyhow!("cannot read {}: {e}", file.display()))
    }
}

/// What would move a held-back item, one line per action with its reasons
/// under it -- and the command that does it.
fn next_actions_text(id: &str, actions: &[factory_core::intake::NextAction], indent: &str) -> String {
    use factory_core::intake::NextActionKind;
    let mut out = String::new();
    for a in actions {
        let command = match a.action {
            NextActionKind::CloseDuplicate => format!(
                "factory intake decide {id} wontfix --reason duplicate --duplicate-of {} --evidence \"...\"",
                a.reference.as_deref().unwrap_or("<ref>")
            ),
            NextActionKind::Split => format!("factory intake decide {id} split [--file parts.json]"),
            NextActionKind::AddInfo => format!("factory intake info {id} \"...\" --triage"),
        };
        out.push_str(&format!("{indent}-> {}: {}\n{indent}   {command}\n", a.action.as_str().replace('_', "-"), a.hint));
        for r in &a.reasons {
            out.push_str(&format!("{indent}   because {r}\n"));
        }
    }
    out
}

/// `email/apple-mail (<abc@x>) relayed by the owner` -- what a card and
/// `intake show` print for where an item came from (`#167`): the kind, its
/// provider when there is one, the reference, and who relayed it when that
/// was not the source itself.
fn intake_source_text(source: &factory_core::intake::IntakeSource) -> String {
    let mut text = source.kind.as_str().to_string();
    if let Some(p) = &source.provider {
        text.push('/');
        text.push_str(p);
    }
    if let Some(r) = &source.reference {
        text.push_str(&format!(" ({r})"));
    }
    if let Some(by) = &source.relayed_by {
        text.push_str(&format!(" relayed by {by}"));
    }
    text
}

fn intake_card_line(c: &factory_core::intake::IntakeCard) -> String {
    let (verdict, marks) = match &c.triage {
        Some(t) => (
            format!(
                "{} {} {}",
                t.priority.as_str(),
                t.assessment.category,
                t.estimate.map(|e| e.describe()).unwrap_or_else(|| "-".into())
            ),
            t.assessment.axes.iter().map(|a| if a.pass { '+' } else { 'x' }).collect::<String>(),
        ),
        None => ("-".into(), ".......".into()),
    };
    // A possible or confirmed security report's own fast-lane mark
    // (`#170`) -- `board()` already sorted it first; this is only the
    // visible reason why.
    let sec_mark = match c.security.as_ref().map(|f| f.state) {
        Some(factory_core::intake::SecurityState::Possible) => "!P",
        Some(factory_core::intake::SecurityState::Confirmed) => "!C",
        _ => "  ",
    };
    let mut line = format!(
        "{sec_mark}{}  {:>7}  {}  {:<24} {} [{}] from {} ({})",
        c.id,
        duration(c.age_seconds.max(0) as u64),
        marks,
        verdict,
        c.title,
        c.scope,
        c.requester,
        intake_source_text(&c.source),
    );
    if let Some(f) = &c.security {
        line.push_str(&format!(
            "\n      security: {} ({})",
            f.state.as_str(),
            if f.reason.trim().is_empty() { "no reason given" } else { f.reason.trim() }
        ));
    }
    if c.stage == factory_core::intake::IntakeStage::Triaging && c.triage.is_none() {
        if let Some(t) = &c.triage_task {
            line.push_str(&format!("\n      triage run in task {t}"));
        }
    }
    if c.stage == factory_core::intake::IntakeStage::Triaging
        && c.triage_task_ended
        && c.triage.is_none()
    {
        line.push_str("\n      the triage run ended without an assessment");
    }
    if let Some(parent) = &c.parent {
        line.push_str(&format!("\n      part of {parent}"));
    }
    for q in &c.questions {
        line.push_str(&format!("\n      ? {q}"));
    }
    let next = next_actions_text(&c.id, &c.next_actions, "      ");
    if !next.is_empty() {
        line.push('\n');
        line.push_str(next.trim_end());
    }
    line
}

fn intake_board_text(board: &factory_core::intake::IntakeBoard) -> String {
    let columns = [
        ("RECEIVED", &board.columns.received),
        ("TRIAGING", &board.columns.triaging),
        ("NEEDS INFO", &board.columns.needs_info),
        ("READY (released, last 14 days)", &board.columns.ready),
    ];
    let mut out = String::new();
    for (name, cards) in columns {
        out.push_str(&format!("{name}  {}\n", cards.len()));
        for c in cards.iter() {
            out.push_str(&intake_card_line(c));
            out.push('\n');
        }
    }
    out.push_str(&format!(
        "split in the last {} days: {}\nclosed as wontfix in the last {0} days: {}\naxes: {}",
        board.ready_window_days,
        board.split,
        board.wontfix,
        board.axes.iter().map(|a| a.label.as_str()).collect::<Vec<_>>().join(", ")
    ));
    let definitions = intake_definitions_text(&board.routes);
    if !definitions.is_empty() {
        out.push_str("\ndefinitions of ready (#169):\n");
        out.push_str(&definitions);
    }
    out
}

/// Each route's effective definition of ready and its findings (`#169`),
/// for `factory intake` / `factory intake list --scope`. Silent for a scope
/// whose chain adds nothing and reads cleanly -- the common case, and
/// exactly today's seven axes.
fn intake_definitions_text(routes: &[factory_core::intake::RouteOptions]) -> String {
    let mut out = String::new();
    for r in routes {
        let d = &r.definition;
        let default = d.checks.is_empty()
            && d.max_complexity == factory_core::ready::DEFAULT_MAX_COMPLEXITY
            && d.observability_tolerance == factory_core::ready::Tolerance::default()
            && d.unreadable.is_empty()
            && r.findings.is_empty();
        if default {
            continue;
        }
        out.push_str(&format!("  scope `{}`\n", r.scope));
        if !d.unreadable.is_empty() {
            for line in &d.unreadable {
                out.push_str(&format!("    ! {line}\n"));
            }
        }
        for c in &d.checks {
            let categories = if c.categories.is_empty() { "every category".to_string() } else { c.categories.join(", ") };
            out.push_str(&format!("    check `{}` ({categories}) -- {}\n", c.id, c.pass_condition));
        }
        if d.max_complexity != factory_core::ready::DEFAULT_MAX_COMPLEXITY {
            out.push_str(&format!("    max_complexity: {}\n", d.max_complexity));
        }
        if d.observability_tolerance != factory_core::ready::Tolerance::default() {
            out.push_str(&format!("    observability_tolerance: {}\n", d.observability_tolerance.as_str()));
        }
        // `Unreadable` findings are left out here: `d.unreadable` above
        // already said the same thing as the blocker sentence that gates
        // every assessment for this scope, and printing both reads as the
        // same fact twice.
        for f in r.findings.iter().filter(|f| f.kind != factory_core::ready::FindingKind::Unreadable) {
            out.push_str(&format!("    finding [{}] {:?}: {}\n", f.subject, f.kind, f.detail));
        }
    }
    out
}

/// `factory intake security-reports` -- every confirmed security report,
/// awareness time first (`#170`): the L4 fact `#157`'s reporting clock will
/// read.
fn intake_security_reports_text(reports: &[factory_core::intake::ConfirmedSecurityReport]) -> String {
    if reports.is_empty() {
        return "no confirmed security reports".into();
    }
    let mut out = String::new();
    for r in reports {
        out.push_str(&format!(
            "  {}  {}  aware since {}  confirmed by {} at {}  from {}{}\n",
            r.item,
            r.scope,
            r.awareness_at.to_rfc3339(),
            r.confirmed_by,
            r.confirmed_at.to_rfc3339(),
            r.source.kind.as_str(),
            r.source.reference.as_ref().map(|s| format!(" ({s})")).unwrap_or_default(),
        ));
    }
    out
}

fn intake_item_text(task: &Task) -> String {
    let Some(i) = &task.intake else { return detail(task) };
    let mut out = format!(
        "{}\n  {}\n  status     {} ({})\n  scope      {}\n  from       {} via {}\n  received   {}\n",
        task.id,
        task.title,
        task.status.as_str(),
        i.stage.as_str().replace('_', "-"),
        task.scope,
        i.requester,
        intake_source_text(&i.source),
        i.received_at.to_rfc3339(),
    );
    if let Some(f) = &i.security {
        out.push_str(&format!(
            "  security   {} -- flagged by {} at {}: {}\n",
            f.state.as_str(),
            f.flagged_by,
            f.flagged_at.to_rfc3339(),
            if f.reason.trim().is_empty() { "no reason given" } else { f.reason.trim() },
        ));
        if let (Some(by), Some(at)) = (&f.decided_by, f.decided_at) {
            out.push_str(&format!(
                "             decided by {by} at {}{}\n",
                at.to_rfc3339(),
                f.evidence.as_ref().map(|e| format!(": {e}")).unwrap_or_default(),
            ));
        }
    }
    if let Some(t) = &i.triage_task {
        out.push_str(&format!("  triage run task {t}\n"));
    }
    if let Some(t) = &i.triage {
        out.push_str(&format!(
            "  assessed   by {} at {}: {}\n  category   {}\n  priority   {} (impact {}, urgency {})\n  estimate   {} (complexity {}){}\n  route      {}{}{}{}{}\n",
            t.by,
            t.at.to_rfc3339(),
            t.verdict.as_str().replace('_', "-"),
            t.assessment.category,
            t.priority.as_str(),
            t.assessment.impact.as_str(),
            t.assessment.urgency.as_str(),
            t.estimate.map(|e| e.describe()).unwrap_or_else(|| "none".into()),
            t.assessment.complexity,
            t.estimate_basis.as_ref().map(|b| format!("\n  basis      {}", b.describe())).unwrap_or_default(),
            t.assessment.routing.scope,
            t.assessment.routing.agent.as_ref().map(|a| format!(" as {a}")).unwrap_or_default(),
            t.assessment.routing.workflow.as_ref().map(|w| format!(", workflow {w}")).unwrap_or_default(),
            if t.assessment.routing.inputs.is_empty() {
                String::new()
            } else {
                let inputs: Vec<String> = t.assessment.routing.inputs.iter().map(|(k, v)| format!("{k}={v}")).collect();
                format!(" with {}", inputs.join(", "))
            },
            if t.assessment.routing.agents.is_empty() {
                String::new()
            } else {
                let agents: Vec<String> =
                    t.assessment.routing.agents.iter().map(|(k, v)| format!("{k} by {v}")).collect();
                format!("; {}", agents.join(", "))
            },
        ));
        for a in &t.assessment.axes {
            out.push_str(&format!(
                "    {} {:<14} {}{}\n",
                if a.pass { "+" } else { "x" },
                a.axis.as_str(),
                a.evidence,
                a.cost.map(|c| format!(" [cost {c:?}]").to_lowercase()).unwrap_or_default()
            ));
        }
        if !t.assessment.summary.is_empty() {
            out.push_str(&format!("  summary    {}\n", t.assessment.summary));
        }
        if !t.assessment.split.is_empty() {
            let executable = t
                .assessment
                .split
                .iter()
                .any(|p| !p.owns.is_empty() || p.estimate_seconds.is_some());
            out.push_str(&format!(
                "  {} into {} parts:\n",
                if executable { "executable plan" } else { "proposed split" },
                t.assessment.split.len()
            ));
            for p in &t.assessment.split {
                let after = if p.depends_on.is_empty() {
                    String::new()
                } else {
                    format!(" (after {})", p.depends_on.join(", "))
                };
                out.push_str(&format!("    {:<14} {}{after}\n", p.id, p.title));
            }
        }
    }
    let candidates = factory_core::intake::candidates_with_verdicts(i);
    if !candidates.is_empty() {
        out.push_str("  possible duplicates:\n");
        for c in &candidates {
            let matched = match c.matched {
                factory_core::intake::DuplicateMatch::Source => "source".to_string(),
                factory_core::intake::DuplicateMatch::Text => format!("text {}%", c.score.unwrap_or(0)),
            };
            out.push_str(&format!(
                "    {:<10} {:<12} {} ({}) [{matched}] {}\n",
                c.verdict.as_str(),
                c.kind.as_str(),
                c.reference,
                c.title,
                c.evidence,
            ));
        }
    }
    for q in &i.questions {
        out.push_str(&format!("  ? {q}\n"));
    }
    // `show` fetches one task, not the board, so it has no per-scope
    // definition of ready (`#169`) to hold this against; the seven built-in
    // axes' own next actions still show correctly, and the scope-aware ones
    // (`factory intake` / `factory intake list --scope`, which read
    // `board.routes`) are authoritative for a scope's extra checks and caps.
    let next = next_actions_text(
        &task.id,
        &factory_core::intake::next_actions(i, &factory_core::ready::ReadyDefinition::default()),
        "  ",
    );
    if !next.is_empty() {
        out.push_str("  what moves it:\n");
        out.push_str(&next);
    }
    if let Some(d) = &i.decision {
        out.push_str(&format!("  decided    {} by {} at {}", d.decision.as_str().replace('_', "-"), d.by, d.at.to_rfc3339()));
        if let Some(run) = &d.workflow_run {
            out.push_str(&format!(" (workflow run {run})"));
        }
        if !d.parts.is_empty() {
            out.push_str(&format!(" into {}", d.parts.join(", ")));
        }
        out.push('\n');
    }
    if let Some(o) = &i.outbound {
        out.push_str(&format!("  outbound   {}", o.state.as_str()));
        if let Some(url) = &o.comment_url {
            out.push_str(&format!(" -- {url}"));
        }
        out.push('\n');
        if !o.labels_skipped.is_empty() {
            out.push_str(&format!("             labels skipped (missing in the repository): {}\n", o.labels_skipped.join(", ")));
        }
        if let Some(error) = &o.last_error {
            out.push_str(&format!("             error: {error}\n"));
        }
    }
    if let Some(r) = &task.result {
        out.push_str(&format!("  result     {r}\n"));
    }
    // The item as handed in, and anything added to it since.
    if !task.instructions.trim().is_empty() {
        out.push_str(&format!("\n{}\n", task.instructions.trim()));
    }
    out.trim_end().to_string()
}

/// `factory infra`, for a person: the host, the daemon on it, then each
/// declared provider with the agents it serves, then the model agents none
/// claims. A fact the daemon could not read prints as `--`.
fn parse_power_mode(s: &str) -> std::result::Result<factory_core::protocol::PowerMode, String> {
    s.parse()
}

/// `factory power-mode`: the mode per source, what is offered, and -- until
/// the daemon may change it -- the rule that would let it.
fn power_mode_text(payload: &Payload) -> Option<String> {
    let Payload::HostPowerMode { report } = payload else { return None };
    let mut out = String::new();
    if !report.applicable {
        out.push_str("power mode: not applicable (this host is not macOS)\n");
        return Some(out.trim_end().to_string());
    }
    if report.supported.is_empty() {
        out.push_str("power mode: not supported (pmset -g cap lists neither lowpowermode nor highpowermode)\n");
    }
    let shown = |m: Option<factory_core::protocol::PowerMode>| m.map(|m| m.label()).unwrap_or("--");
    match (report.ac, report.battery) {
        (a, b) if b.is_some() && a != b => {
            out.push_str(&format!("power mode: mixed\n  AC          {}\n  battery     {}\n", shown(a), shown(b)))
        }
        (a, b) => out.push_str(&format!("power mode: {}\n", shown(a.or(b)))),
    }
    if !report.supported.is_empty() {
        let offered: Vec<&str> = report.supported.iter().map(|m| m.label()).collect();
        out.push_str(&format!("  offered     {}\n", offered.join(", ")));
        if report.can_change {
            out.push_str("  change      factory power-mode automatic|high-performance|energy-saving\n");
        } else {
            let s = &report.sudoers;
            out.push_str(&format!(
                "  read-only   Factory may not change it until {} holds:\n    {}\n  install\n",
                s.path, s.rule
            ));
            for (n, step) in s.install_steps().iter().enumerate() {
                out.push_str(&format!("    {}. {}\n", n + 1, step.text));
                if let Some(command) = &step.command {
                    out.push_str(&format!("         {command}\n"));
                }
            }
            if s.switch_to().is_none() {
                out.push_str(&format!("  check       {}\n", s.check));
            }
        }
    }
    for note in &report.notes {
        out.push_str(&format!("  note        {note}\n"));
    }
    if let Some(last) = report.changes.last() {
        out.push_str(&format!("  last change {} · {}\n", last.at.format("%Y-%m-%d %H:%M"), last.message));
    }
    Some(out.trim_end().to_string())
}

/// `--file` paths as the daemon reads them: absolute, from where the
/// command was typed. Checked here only to fail fast -- the daemon checks
/// again, and decides.
fn notify_files(files: &[PathBuf]) -> Result<Vec<String>> {
    files
        .iter()
        .map(|file| {
            let path = std::path::absolute(file).with_context(|| format!("--file {}", file.display()))?;
            let meta = std::fs::metadata(&path).with_context(|| format!("--file {}", file.display()))?;
            if !meta.is_file() {
                bail!("--file {} is not a regular file", file.display());
            }
            if meta.len() > factory_core::channels::DOCUMENT_LIMIT {
                bail!(
                    "--file {} is {} bytes; Telegram's Bot API takes a document of at most 50 MB",
                    file.display(),
                    meta.len()
                );
            }
            path.to_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow!("--file {} is not a UTF-8 path", file.display()))
        })
        .collect()
}

fn notified_text(payload: &Payload) -> Option<String> {
    let Payload::Notified { notified } = payload else { return None };
    Some(match notified.outcome {
        factory_core::protocol::NotifyOutcome::Sent => format!(
            "sent to {}: {} message(s), {} file(s){}",
            notified.channel,
            notified.messages,
            notified.documents,
            if notified.unconfirmed { "; it did not confirm that it took it, so look whether it arrived" } else { "" }
        ),
        factory_core::protocol::NotifyOutcome::Skipped => {
            let ago = notified
                .sent_at
                .map(|at| format!(" {} minutes ago", (chrono::Utc::now() - at).num_minutes()))
                .unwrap_or_default();
            format!("skipped: the same message went to {}{ago}", notified.channel)
        }
        // Without a class it is not the outbox's: a channel with a bridge.
        factory_core::protocol::NotifyOutcome::Queued if notified.class.is_none() => {
            format!("queued on {}: its bridge sends it when it next asks", notified.channel)
        }
        factory_core::protocol::NotifyOutcome::Queued => {
            let class = notified.class.map(|c| format!(" as {c}")).unwrap_or_default();
            let when = match notified.due_at {
                Some(at) if at <= chrono::Utc::now() => "goes now".to_string(),
                Some(at) => format!("goes at {}", utc_minute(at)),
                None => "is kept for the daily report".to_string(),
            };
            format!("in the outbox{class}; it {when}")
        }
    })
}

fn utc_minute(at: chrono::DateTime<chrono::Utc>) -> String {
    format!("{} UTC", at.format("%Y-%m-%d %H:%M"))
}

/// The block in `file`: the whole of it, or under its own key as it stands
/// in the config.
fn notifications_from(file: &Path) -> Result<factory_core::owner_messages::config::Notifications> {
    let text = if file == Path::new("-") {
        std::io::read_to_string(std::io::stdin())?
    } else {
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?
    };
    notifications_block(&text).with_context(|| format!("{}", file.display()))
}

fn notifications_block(text: &str) -> Result<factory_core::owner_messages::config::Notifications> {
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(text)?;
    match value.get("notifications") {
        Some(block) => Ok(serde_yaml_ng::from_value(block.clone())?),
        None => Ok(serde_yaml_ng::from_str(text)?),
    }
}

fn notifications_text(payload: &Payload) -> Option<String> {
    use factory_core::owner_messages::config::{Quiet, SendTiming};
    let Payload::Notifications { notifications: view } = payload else { return None };
    let channels = view
        .channels
        .iter()
        .map(|c| {
            let back = if c.inbound { ", takes answers" } else { "" };
            let reduced = match c.sensitive {
                factory_core::channels::Sensitive::Reduced if !view.sensitive.is_empty() => format!(", told nothing of {}", view.sensitive.join(", ")),
                factory_core::channels::Sensitive::Reduced => ", reduced".into(),
                factory_core::channels::Sensitive::Full => String::new(),
            };
            format!("  {:<16} {}{back}{reduced}\n", c.name, c.kind)
        })
        .collect::<String>();
    let Some(block) = &view.notifications else {
        return Some(format!("There is no notifications: block, so there is no outbox.\n\nCHANNELS\n{}", channels.trim_end()));
    };
    let mut out = format!("{:<9} {:<16} {:<16} {:<24} {:<12} REPEATS\n", "CLASS", "CHANNEL", "FALLBACK", "SENDS", "QUIET HOURS");
    for row in &view.routes {
        let sends = match &row.route.send {
            SendTiming::Now => "at once".to_string(),
            SendTiming::DailyReport => "with the daily report".into(),
            SendTiming::At(times) => format!("at {}", times.iter().map(|t| t.to_string()).collect::<Vec<_>>().join(", ")),
            SendTiming::Every(every) => format!("every {}", String::from(every.clone())),
        };
        let repeats = match &row.route.repeat {
            Some(r) if r.max > 0 => format!("every {}, {} time(s)", String::from(r.every.clone()), r.max),
            _ => "never".into(),
        };
        out.push_str(&format!(
            "{:<9} {:<16} {:<16} {sends:<24} {:<12} {repeats}\n",
            row.class.as_str(),
            row.route.channel,
            row.route.fallback.as_deref().unwrap_or("--"),
            if row.route.quiet_hours == Quiet::Ignore { "ignored" } else { "respected" },
        ));
    }
    let quiet = block.quiet_hours.map_or_else(|| "none".to_string(), |q| format!("{} to {}", q.from, q.until));
    out.push_str(&format!("\nQuiet hours: {quiet} ({})\n", block.timezone()));
    if let Some(first) = &block.manager_first {
        let minutes = |span: chrono::Duration| format!("{}m", span.num_minutes());
        out.push_str(&format!("Manager first: decides within {}, updates together every {}\n", minutes(first.max_wait()), minutes(first.batch())));
    }
    if !block.rules.is_empty() {
        out.push_str("\nRULES, the first that matches\n");
        for rule in &block.rules {
            let parts = [("kind", &rule.matches.kind), ("scope", &rule.matches.scope), ("source", &rule.matches.source)];
            let what = parts.iter().filter_map(|(k, v)| v.as_ref().map(|v| format!("{k} {v}"))).collect::<Vec<_>>().join(", ");
            out.push_str(&format!("  {what} -> {}\n", rule.class));
        }
    }
    out.push_str(&format!("\nCHANNELS\n{channels}"));
    if !view.without_effect.is_empty() {
        out.push_str(&format!("\nRead, and nothing acts on it yet: {}\n", view.without_effect.join(", ")));
    }
    Some(out.trim_end().to_string())
}

fn owner_messages_text(payload: &Payload) -> Option<String> {
    let Payload::OwnerMessages { messages, .. } = payload else { return None };
    if messages.is_empty() {
        return Some("Nothing is waiting for you.".into());
    }
    let mut out = String::new();
    for m in messages {
        // A settled one has no words left; its key says what it was.
        let title = if m.item.title.is_empty() { m.item.key.as_str() } else { m.item.title.as_str() };
        let scope = m.item.scope.as_ref().map(|s| format!(" ({s})")).unwrap_or_default();
        // The id as far as a command needs it.
        out.push_str(&format!("{} {:<9} {:<12} {title}{scope}\n", short_id(&m.id), m.class.as_str(), m.state.as_str()));
        let mut told = Vec::new();
        told.extend(manager_told(m));
        if let (Some(at), Some(channel)) = (m.last_sent_at, &m.channel) {
            told.push(format!("sent {} time(s), last on {channel} at {}", m.sends, utc_minute(at)));
        }
        // `due_at` is the fallback's turn then, where there is one.
        let with_bridge = m.on_its_way.as_ref().filter(|w| w.leg == factory_core::owner_messages::Leg::Queued);
        if let Some(way) = with_bridge {
            let then = m.due_at.map(|at| format!(", and elsewhere at {} if it did not go by then", utc_minute(at))).unwrap_or_default();
            told.push(format!("with the bridge of {} since {}{then}", way.channel, utc_minute(way.at)));
        }
        if let (Some(at), Some(by)) = (m.settled_at, &m.settled_by) {
            told.push(format!("settled at {} ({by})", utc_minute(at)));
        } else if let Some(at) = m.due_at.filter(|_| with_bridge.is_none()) {
            told.push(format!("goes {}at {}", if m.sends > 0 { "again " } else { "" }, utc_minute(at)));
        }
        if let Some(error) = m.error.as_deref().filter(|_| m.settled_at.is_none()) {
            // One that went and was not confirmed did not fail.
            let failed = if m.attempts == 0 && m.state == factory_core::owner_messages::State::Sent { "" } else { "last try failed: " };
            told.push(format!("{failed}{}", error.lines().next().unwrap_or_default()));
        }
        if !told.is_empty() {
            out.push_str(&format!("{:<31} {}\n", "", told.join("; ")));
        }
    }
    Some(out.trim_end().to_string())
}

/// What the orchestrator had to do with a message, when it had it first.
fn manager_told(m: &factory_core::owner_messages::OwnerMessage) -> Option<String> {
    use factory_core::owner_messages::{Outcome, Undecided};
    let turn = m.manager.as_ref()?;
    let task = turn.task_id.as_ref().map(|t| format!(" (task {})", short_id(t))).unwrap_or_default();
    Some(match &turn.outcome {
        None if turn.task_id.is_none() => "the manager gets it with the next batch".to_string(),
        None => format!("the manager has it since {}{task}", utc_minute(turn.since)),
        Some(Outcome::Answered { .. }) => format!("the manager answered it{task}"),
        Some(Outcome::Settled { reason, .. }) if reason.is_empty() => format!("the manager settled it{task}"),
        Some(Outcome::Settled { reason, .. }) => format!("the manager settled it{task}: {reason}"),
        Some(Outcome::Escalated { .. }) => format!("the manager left it to you{task}"),
        Some(Outcome::Undecided { because: Undecided::NoManager, .. }) => return None,
        Some(Outcome::Undecided { .. }) => format!("the manager did not decide it{task}"),
    })
}

fn rules_text(payload: &Payload) -> Option<String> {
    let Payload::Rules { rules } = payload else { return None };
    let Some(policy) = &rules.policy else {
        return Some("There is nowhere to keep a standing rule: daemon.orchestrator names no policy.".into());
    };
    if rules.rules.is_empty() {
        return Some(format!("No standing rules in {policy}."));
    }
    let mut out = format!("{} standing rule(s) in {policy}:\n", rules.rules.len());
    for rule in &rules.rules {
        let scope = rule.scope.as_ref().map(|s| format!(", scope {s}")).unwrap_or_default();
        out.push_str(&format!("\n{}  {}{scope}\n  asked:  {}\n  always: {}\n", rule.id, rule.date, rule.asked, rule.answer));
    }
    Some(out.trim_end().to_string())
}

fn notifications_preview_text(payload: &Payload) -> Option<String> {
    let Payload::NotificationsPreview { preview } = payload else { return None };
    let mut out = String::new();
    for bundle in &preview.bundles {
        out.push_str(&format!("{} on {}, {}: {} message(s)\n", bundle.class, bundle.channel, utc_minute(bundle.at), bundle.messages));
        for text in &bundle.texts {
            out.push_str(&format!("\n{}\n\n", text.lines().map(|l| format!("  | {l}")).collect::<Vec<_>>().join("\n")));
        }
    }
    let report = &preview.report;
    match (&report.text, report.at) {
        (Some(text), at) => out.push_str(&format!(
            "Daily report{}{}:\n{}{}\n{text}\n",
            report.channel.as_ref().map(|c| format!(" on {c}")).unwrap_or_default(),
            at.map(|at| format!(", {}", utc_minute(at))).unwrap_or_default(),
            report.note.as_ref().map(|n| format!("({n})\n")).unwrap_or_default(),
            report.subject.as_ref().map(|s| format!("Subject: {s}\n")).unwrap_or_default()
        )),
        _ => out.push_str(&format!("Daily report: {}\n", report.note.as_deref().unwrap_or("nothing in it"))),
    }
    Some(out.trim_end().to_string())
}

fn notifications_test_text(payload: &Payload) -> Option<String> {
    let Payload::NotificationsTest { test } = payload else { return None };
    Some(match &test.error {
        None if test.queued => format!("a test of class {} is queued on {}: its bridge sends it when it next asks", test.class, test.channel),
        None => format!("a test of class {} went to {}", test.class, test.channel),
        Some(why) if test.sent => format!("a test of class {} went to {}; {why}", test.class, test.channel),
        Some(why) => format!("{} did not take it: {why}", test.channel),
    })
}

fn infrastructure_text(payload: &Payload) -> Option<String> {
    let Payload::Infrastructure { host, daemon, providers, unassigned, harnesses, codex_models } = payload else {
        return None;
    };
    const UNKNOWN: &str = "--";
    let or = |v: Option<String>| v.unwrap_or_else(|| UNKNOWN.to_string());
    let mut out = String::new();

    out.push_str(&format!("HOST  {}\n", or(host.hostname.clone())));
    out.push_str(&format!("  model       {}\n", or(host.model.clone())));
    out.push_str(&format!("  chip        {}\n", or(host.chip.clone())));
    out.push_str(&format!("  cores       {}\n", or(host.cores.map(|c| c.to_string()))));
    out.push_str(&format!("  memory      {}\n", or(host.memory_bytes.map(bytes))));
    out.push_str(&format!(
        "  os          {} ({})\n",
        or(host.os.clone()),
        or(host.arch.clone())
    ));
    out.push_str(&format!("  uptime      {}\n", or(host.uptime_seconds.map(duration))));
    out.push_str(&format!(
        "  load        {}\n",
        or(host.load.map(|l| format!("{:.2} {:.2} {:.2}", l[0], l[1], l[2])))
    ));
    out.push_str(&format!(
        "  disk        {}\n",
        or(host.disk.as_ref().map(|d| {
            let used = d.total_bytes.saturating_sub(d.free_bytes);
            let percent = if d.total_bytes == 0 { 0.0 } else { used as f64 * 100.0 / d.total_bytes as f64 };
            format!(
                "{}  {} free of {} ({percent:.0}% used)",
                d.mount,
                bytes(d.free_bytes),
                bytes(d.total_bytes)
            )
        }))
    ));

    let uptime = (chrono::Utc::now() - daemon.started_at).num_seconds().max(0) as u64;
    out.push_str(&format!("\nDAEMON  factory {}  (pid {})\n", daemon.version, daemon.pid));
    out.push_str(&format!(
        "  up          {}, since {}\n",
        duration(uptime),
        daemon.started_at.format("%Y-%m-%d %H:%M:%S UTC")
    ));
    out.push_str(&format!("  root        {}\n", daemon.root));
    out.push_str(&format!(
        "  store       {}  {}  {}\n",
        daemon.store.kind,
        daemon.store.path,
        or(daemon.store.size_bytes.map(bytes))
    ));
    out.push_str(&format!("  socket      {}\n", daemon.socket));
    let interfaces: Vec<String> = daemon
        .interfaces
        .iter()
        .map(|i| match &i.bind {
            Some(bind) => format!("{} {bind}", i.kind),
            None => i.kind.clone(),
        })
        .collect();
    out.push_str(&format!("  interfaces  {}\n", interfaces.join(", ")));
    out.push_str(&format!(
        "  runtime     {}{}\n",
        daemon.runtime,
        daemon
            .herdr_session
            .as_deref()
            .map(|s| format!(" (session {s})"))
            .unwrap_or_default()
    ));

    out.push_str("\nPROVIDERS\n");
    if providers.is_empty() {
        out.push_str(
            "  none declared -- add them under infrastructure.providers in the root .factory/config.yaml\n",
        );
    }
    for p in providers {
        let mut badge = p.kind.as_str().to_string();
        if let Some(env) = &p.env {
            badge.push_str(&format!(", key in ${env}"));
        }
        if let Some(plan) = &p.plan {
            badge.push_str(&format!(", {plan}"));
        }
        out.push_str(&format!("  {}  {}  ({badge})\n", p.name, p.vendor));
        if p.agents.is_empty() {
            out.push_str("    no agents\n");
        }
        for a in &p.agents {
            out.push_str(&format!(
                "    {:<32} {:<14} via {}\n",
                format!("{}/{}", a.scope, a.agent),
                a.harness,
                a.via.as_str()
            ));
        }
    }

    if !unassigned.is_empty() {
        out.push_str("\nUNASSIGNED  model agents no provider claims\n");
        for a in unassigned {
            out.push_str(&format!("    {:<32} {}\n", format!("{}/{}", a.scope, a.agent), a.harness));
        }
    }

    // #131: whether each harness starts, as the last probe before a
    // dispatch found it. Nothing is probed to print this.
    if !harnesses.is_empty() {
        out.push_str("\nHARNESSES  checked with --version before a dispatch\n");
        for h in harnesses {
            let said = match h.state {
                factory_core::harness::HarnessState::Healthy => h.version.clone().unwrap_or_default(),
                factory_core::harness::HarnessState::Unprobed => "not probed since the daemon started".into(),
                factory_core::harness::HarnessState::Unhealthy => h.reason.clone().unwrap_or_default(),
            };
            out.push_str(&format!("  {:<10} {:<10} {:<40} {said}\n", h.harness, h.state.as_str(), h.binary));
            if let Some(repair) = &h.repair {
                out.push_str(&format!("    repair: {repair}\n"));
            }
            if !h.held.is_empty() {
                let held: Vec<String> = h.held.iter().map(|t| format!("{} ({})", t.task_id, t.title)).collect();
                out.push_str(&format!("    held: {} task(s) -- {}\n", held.len(), held.join(", ")));
            }
            if let Some(auto) = &h.auto_repair {
                out.push_str(&format!("    automatic repair: {auto}\n"));
            }
        }
    }

    // #340: the model each codex agent will ask for, against the backend's
    // list for the installed client, as L1 last observed it.
    if let Some(models) = codex_models {
        let fetched = models.observed_at.map(|at| format!(", list fetched {}", utc(&at))).unwrap_or_default();
        out.push_str(&format!(
            "\nCODEX MODELS  served to codex {}{fetched}\n",
            models.client_version.as_deref().unwrap_or(UNKNOWN)
        ));
        let verdict = |served: Option<bool>| match served {
            Some(true) => "served",
            Some(false) => "NOT SERVED",
            None => "unknown",
        };
        if let Some(model) = &models.default_model {
            out.push_str(&format!("  {:<32} {:<16} {}\n", "(config.toml default)", model, verdict(models.default_served)));
        }
        for agent in &models.agents {
            let note = agent.note.as_deref().map(|note| format!(" -- {note}")).unwrap_or_default();
            out.push_str(&format!(
                "  {:<32} {:<16} {:<10} {}{note}\n",
                format!("{}/{}", agent.scope, agent.agent),
                agent.model.as_deref().unwrap_or(UNKNOWN),
                verdict(agent.served),
                agent.source.as_str(),
            ));
        }
        if !models.served.is_empty() {
            let shown: Vec<&str> = models.served.iter().filter(|m| !m.hidden).map(|m| m.slug.as_str()).collect();
            let hidden = models.served.len() - shown.len();
            let hidden = if hidden > 0 { format!(" (and {hidden} hidden)") } else { String::new() };
            out.push_str(&format!("  served: {}{hidden}\n", shown.join(", ")));
        }
        if let Some(issue) = &models.issue {
            out.push_str(&format!("  issue: {issue}\n"));
        }
    }
    Some(out.trim_end().to_string())
}

fn utc(t: &chrono::DateTime<chrono::Utc>) -> String {
    t.format("%Y-%m-%d %H:%M UTC").to_string()
}

/// How long ago `then` was, against the daemon's own clock.
fn ago(now: chrono::DateTime<chrono::Utc>, then: chrono::DateTime<chrono::Utc>) -> String {
    format!("{} ago", duration((now - then).num_seconds().max(0) as u64))
}

fn kept_by_text(kept: &[factory_core::backup::KeptBy]) -> String {
    use factory_core::backup::KeptBy;
    if kept.is_empty() {
        return "deleted at the next backup".into();
    }
    kept.iter()
        .map(|k| match k {
            KeptBy::Newest => "newest",
            KeptBy::Daily => "daily",
            KeptBy::Weekly => "weekly",
            KeptBy::Monthly => "monthly",
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn short(commit: &str) -> String {
    commit.chars().take(9).collect()
}

fn pct_or(v: Option<f64>) -> String {
    v.map(|v| format!("{:.2}%", v * 100.0)).unwrap_or_else(|| "--".into())
}

fn env_status(s: factory_core::environments::EnvStatus) -> &'static str {
    use factory_core::environments::EnvStatus;
    match s {
        EnvStatus::Up => "up",
        EnvStatus::Degraded => "DEGRADED",
        EnvStatus::Down => "DOWN",
        EnvStatus::Unknown => "unknown",
    }
}

fn tier(t: factory_core::environments::Tier) -> &'static str {
    use factory_core::environments::Tier;
    match t {
        Tier::Production => "production",
        Tier::Staging => "staging",
        Tier::Ephemeral => "ephemeral",
    }
}

/// A finish that asked for a success and was recorded as a failure -- its
/// checks did not pass -- is an error to whoever asked, so a script stops.
fn refused_success(payload: &Payload, wanted: factory_core::environments::DeployStatus) -> Result<()> {
    use factory_core::environments::DeployStatus;
    match payload {
        Payload::Deployment { deployment } if wanted == DeployStatus::Succeeded && deployment.status != DeployStatus::Succeeded => {
            Err(anyhow!("recorded as {}: {}", deployment.status.as_str(), deployment.reason.as_deref().unwrap_or("")))
        }
        _ => Ok(()),
    }
}

fn deployment_text(payload: &Payload) -> Option<String> {
    let Payload::Deployment { deployment: d } = payload else { return None };
    let mut out = format!(
        "deployment {}  {} of {} to {}",
        d.id,
        d.status.as_str(),
        short(&d.release.commit),
        d.environment
    );
    if let Some(secs) = d.duration_seconds() {
        out.push_str(&format!(" in {}", duration(secs as u64)));
    }
    if let Some(v) = &d.verification {
        for s in &v.checks {
            out.push_str(&format!(
                "
  {} {}  {}",
                if s.ok { "ok  " } else { "FAIL" },
                s.check,
                s.detail.as_deref().unwrap_or("")
            ));
        }
    } else if d.finished() {
        out.push_str("
  not verified");
    }
    if let Some(r) = &d.reason {
        out.push_str(&format!("
  reason: {r}"));
    }
    Some(out)
}

fn deployments_table(rows: &[&factory_core::environments::Deployment], now: chrono::DateTime<chrono::Utc>) -> String {
    if rows.is_empty() {
        return "no deployments recorded yet".into();
    }
    let mut out = format!("{:<14} {:<10} {:<12} {:>8} {:<16} {:<14} REASON
", "ENV", "COMMIT", "STATUS", "TOOK", "WHO", "WHEN");
    for d in rows {
        let who = match &d.via {
            Some(via) => format!("{} via {via}", d.actor.name),
            None if d.manual => format!("{} (by hand)", d.actor.name),
            None => d.actor.name.clone(),
        };
        out.push_str(&format!(
            "{:<14} {:<10} {:<12} {:>8} {:<16} {:<14} {}
",
            d.environment,
            short(&d.release.commit),
            d.status.as_str(),
            d.duration_seconds().map(|s| duration(s as u64)).unwrap_or_else(|| "--".into()),
            who,
            ago(now, d.started_at),
            d.reason.as_deref().unwrap_or("")
        ));
    }
    out.trim_end().to_string()
}

/// `factory env`: one line per environment, in promotion order.
fn env_list_text(payload: &Payload) -> Option<String> {
    let Payload::Environments { report } = payload else { return None };
    if report.environments.is_empty() {
        return Some(
            "no environments declared or deployed to -- declare them under `environments:` in a scope's \
             .factory/config.yaml"
                .into(),
        );
    }
    let mut out = format!(
        "{:<14} {:<11} {:<9} {:<10} {:>9} {:>9} {:>9} {:>8}  SINCE
",
        "ENV", "TIER", "STATUS", "RUNNING", "24H", "7D", "SLO", "BUDGET"
    );
    for c in &report.environments {
        let slo = match &c.slo {
            Some(s) => format!("{}/{:.1}%", pct_or(c.uptime_window), s.target * 100.0),
            None => pct_or(c.uptime_window),
        };
        out.push_str(&format!(
            "{:<14} {:<11} {:<9} {:<10} {:>9} {:>9} {:>9} {:>8}  {}
",
            c.name,
            tier(c.tier),
            if c.paused { "paused" } else { env_status(c.status) },
            c.current.as_ref().map(|d| short(&d.release.commit)).unwrap_or_else(|| "--".into()),
            pct_or(c.uptime_24h),
            pct_or(c.uptime_7d),
            slo,
            c.error_budget.map(|b| format!("{:.0}%", b * 100.0)).unwrap_or_else(|| "--".into()),
            c.status_since.map(|t| ago(report.generated_at, t)).unwrap_or_else(|| "--".into())
        ));
    }
    Some(out.trim_end().to_string())
}

fn env_detail_text(
    c: &factory_core::environments::EnvironmentCard,
    deployments: &[factory_core::environments::Deployment],
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let mut out = format!(
        "{}  {}  {}  (scope {}{})
",
        c.name,
        tier(c.tier),
        if c.paused { "paused" } else { env_status(c.status) },
        c.scope,
        if c.declared { "" } else { ", not declared" }
    );
    if let Some(url) = &c.url {
        out.push_str(&format!("  url          {url}
"));
    }
    if let Some(next) = &c.promotes_to {
        out.push_str(&format!("  promotes to  {next}
"));
    }
    match &c.current {
        Some(d) => out.push_str(&format!(
            "  running      {} {}  since {}
",
            short(&d.release.commit),
            d.release.version.as_deref().or(d.release.describe.as_deref()).unwrap_or(""),
            ago(now, d.finished_at.unwrap_or(d.started_at))
        )),
        None => out.push_str("  running      nothing recorded
"),
    }
    if let Some(d) = &c.running {
        out.push_str(&format!("  deploying    {} since {}
", short(&d.release.commit), ago(now, d.started_at)));
    }
    out.push_str(&format!("  uptime       24h {}  7d {}  window {}
", pct_or(c.uptime_24h), pct_or(c.uptime_7d), pct_or(c.uptime_window)));
    if let Some(slo) = &c.slo {
        out.push_str(&format!(
            "  slo          {:.2}% over {}d, error budget {}
",
            slo.target * 100.0,
            slo.window_days,
            c.error_budget.map(|b| format!("{:.0}% left", b * 100.0)).unwrap_or_else(|| "--".into())
        ));
    }
    let d = &c.dora;
    out.push_str(&format!(
        "  dora         {}/week, lead time {}, change failure {}, restore {} (mttr {})
",
        d.deploy_frequency.map(|v| format!("{v:.1}")).unwrap_or_else(|| "--".into()),
        d.lead_time_p50.map(|v| duration(v as u64)).unwrap_or_else(|| "--".into()),
        pct_or(d.change_failure_rate),
        d.time_to_restore_p50.map(|v| duration(v as u64)).unwrap_or_else(|| "--".into()),
        d.mttr.map(|v| duration(v as u64)).unwrap_or_else(|| "--".into()),
    ));
    if !c.checks.is_empty() {
        out.push_str("
CHECKS
");
        for ch in &c.checks {
            let last = match &ch.last {
                Some(s) => format!("{} {}  {}", if s.ok { "ok  " } else { "FAIL" }, ago(now, s.at), s.detail.as_deref().unwrap_or("")),
                None => "not checked yet".into(),
            };
            out.push_str(&format!("  {:<24} every {:>4}s  {}
", ch.name, ch.every_seconds, last));
        }
    }
    if !c.incidents.is_empty() {
        out.push_str("
INCIDENTS
");
        for i in &c.incidents {
            out.push_str(&format!(
                "  {}  {}  {}
",
                utc(&i.started_at),
                match i.ended_at {
                    Some(_) => format!("lasted {}", duration(i.duration_seconds(now) as u64)),
                    None => format!("OPEN for {}", duration(i.duration_seconds(now) as u64)),
                },
                i.checks.join(", ")
            ));
        }
    }
    let mine: Vec<&factory_core::environments::Deployment> =
        deployments.iter().filter(|d| d.environment == c.name).take(10).collect();
    out.push_str("
DEPLOYMENTS
");
    out.push_str(&deployments_table(&mine, now));
    out
}

/// `factory backup status`, for a person: the hero line, the facts under
/// it, then every warning.
fn backup_status_text(payload: &Payload) -> Option<String> {
    use factory_core::backup::{AgeLevel, RepositoryState, TimeMachineFact, WarningLevel};
    let Payload::Backup { report } = payload else { return None };
    let mut out = String::new();
    let level = match report.age {
        AgeLevel::Fresh => "fresh",
        AgeLevel::Stale => "STALE",
        AgeLevel::Overdue => "OVERDUE",
        AgeLevel::None => "NO BACKUP",
    };
    match report.snapshots.first() {
        Some(newest) => out.push_str(&format!(
            "BACKUP  {level}  newest {} ({}), {}\n",
            ago(report.now, newest.at),
            utc(&newest.at),
            bytes(newest.size_bytes)
        )),
        None => out.push_str(&format!("BACKUP  {level}\n")),
    }
    if let Some(config) = &report.config {
        if let Some(d) = &report.destination {
            let device = match d.same_device {
                Some(true) => "SAME DEVICE as the instance",
                Some(false) => "another device",
                None => "device unknown",
            };
            let free = d.free_bytes.map(|b| format!(", {} free", bytes(b))).unwrap_or_default();
            let state = if d.exists { format!("{device}{free}") } else { "MISSING".into() };
            out.push_str(&format!("  destination  {}  ({state})\n", d.path));
        }
        out.push_str(&format!(
            "  schedule     {}\n",
            config.schedule.as_ref().map(|s| s.describe()).unwrap_or_else(|| "none -- only when someone runs one".into())
        ));
        if let Some(next) = &report.next_run {
            out.push_str(&format!("  next         {}\n", utc(next)));
        }
        out.push_str(&format!(
            "  verify       {}\n",
            config.verify_schedule.as_ref().map(|s| s.describe()).unwrap_or_else(|| "no drill scheduled".into())
        ));
        if let Some(next) = &report.next_verify {
            out.push_str(&format!("  next drill   {}\n", utc(next)));
        }
        if let Some(reason) = &report.verify_skipped {
            out.push_str(&format!("  drill skip   {reason}\n"));
        }
        out.push_str(&format!(
            "  keep         {} daily, {} weekly, {} monthly{}\n",
            config.keep.daily,
            config.keep.weekly,
            config.keep.monthly,
            if config.include_logs { "; logs included" } else { "" }
        ));
        out.push_str(&format!("  snapshots    {}\n", report.snapshots.len()));
        out.push_str(&format!(
            "  verified     {}\n",
            match &report.last_verified {
                Some(v) => format!("{}  {}  {}", utc(&v.at), if v.ok { "ok" } else { "FAILED" }, v.snapshot),
                None => "never".into(),
            }
        ));
        out.push_str(&format!(
            "  encrypted    {}\n",
            match &config.encrypt_to {
                Some(recipient) => format!("yes, to {recipient}"),
                None => "no".into(),
            }
        ));
        if report.running {
            out.push_str("  running      a backup operation is in progress\n");
        }
    }
    // `#155`: scope source code is backed up by pushing it, not by the
    // snapshot above, so this reads whether or not one is even configured.
    if !report.code.is_empty() {
        out.push_str("\nCODE\n");
        for repo in &report.code {
            let scopes = repo.scopes.join(", ");
            let remote = repo.remote_url.as_deref().unwrap_or("--");
            let state = match &repo.state {
                RepositoryState::Tracked { upstream, ahead, .. } if *ahead > 0 => {
                    format!("{upstream}, {ahead} unpushed (as of last fetch)")
                }
                RepositoryState::Tracked { upstream, .. } => format!("{upstream}, up to date (as of last fetch)"),
                RepositoryState::NoDirectory => "no such directory".into(),
                RepositoryState::NotARepository => "not a git repository".into(),
                RepositoryState::NoCommits => "no commits yet".into(),
                RepositoryState::DetachedHead => "detached HEAD".into(),
                RepositoryState::NoRemote => "no remote configured".into(),
                RepositoryState::NoUpstream => "no upstream branch".into(),
                RepositoryState::InspectionFailed { reason } => format!("unknown -- {reason}"),
            };
            out.push_str(&format!("  {scopes:<24} {remote:<44} {state}\n"));
        }
    }
    // `#279`: a scope's own declared `backup.include` directories, shown
    // whether or not a backup is even configured -- the same reasoning
    // `code` above already follows.
    if !report.scope_includes.is_empty() {
        out.push_str("\nSCOPE DATA\n");
        for row in &report.scope_includes {
            let path = row.path.as_deref().unwrap_or(&row.declared);
            let state = match &row.unavailable {
                Some(reason) => reason.clone(),
                None => match (row.files, row.bytes) {
                    (Some(files), Some(size)) => format!("{files} file{} · {}", if files == 1 { "" } else { "s" }, bytes(size)),
                    _ => "not backed up yet".into(),
                },
            };
            out.push_str(&format!("  {:<16} {:<30} {state}\n", row.scope, path));
        }
    }
    out.push_str("\nTIME MACHINE  ");
    out.push_str(&match &report.time_machine {
        Some(TimeMachineFact::Configured { destinations }) => format!("configured -- {}\n", destinations.join(", ")),
        Some(TimeMachineFact::NotConfigured) => "not configured\n".to_string(),
        Some(TimeMachineFact::Unavailable { reason }) => format!("unknown -- {reason}\n"),
        Some(TimeMachineFact::Unsupported) => "not supported on this platform\n".to_string(),
        None => "unknown -- this daemon did not report it\n".to_string(),
    });
    if !report.warnings.is_empty() {
        out.push_str("\nWARNINGS\n");
        for w in &report.warnings {
            let mark = match w.level {
                WarningLevel::Bad => "!!",
                WarningLevel::Warn => "! ",
            };
            out.push_str(&format!("  {mark} {}\n", w.message));
        }
    }
    Some(out.trim_end().to_string())
}

/// `factory backup list`: one line per snapshot, newest first.
fn backup_list_text(payload: &Payload) -> Option<String> {
    let Payload::Backup { report } = payload else { return None };
    let Some(config) = &report.config else {
        return Some("no backup is configured -- add infrastructure.backup to the root .factory/config.yaml".into());
    };
    if report.snapshots.is_empty() {
        return Some(format!("no snapshots in {}", config.destination.display()));
    }
    let mut out = format!("{:<62} {:>10} {:>6} {:<3} {:<22} KEPT BY\n", "SNAPSHOT", "SIZE", "FILES", "ENC", "VERIFIED");
    for s in &report.snapshots {
        let verified = match &s.verified {
            Some(v) => format!("{} {}", if v.ok { "ok" } else { "FAILED" }, v.at.format("%Y-%m-%d %H:%M")),
            None => "--".into(),
        };
        out.push_str(&format!(
            "{:<62} {:>10} {:>6} {:<3} {:<22} {}\n",
            s.name,
            bytes(s.size_bytes),
            s.files.map(|n| n.to_string()).unwrap_or_else(|| "--".into()),
            if s.encrypted { "yes" } else { "" },
            verified,
            kept_by_text(&s.kept_by)
        ));
    }
    Some(out.trim_end().to_string())
}

fn backup_run_text(payload: &Payload) -> Option<String> {
    let Payload::BackupRun { snapshot } = payload else { return None };
    let mut out = format!(
        "backed up to {}\n  {} files, {} archived ({} database), in {:.1}s\n",
        snapshot.path,
        snapshot.files,
        bytes(snapshot.size_bytes),
        bytes(snapshot.database_bytes),
        snapshot.duration_ms as f64 / 1000.0
    );
    if snapshot.pruned.is_empty() {
        out.push_str("  retention deleted nothing");
    } else {
        out.push_str(&format!("  retention deleted {}: {}", snapshot.pruned.len(), snapshot.pruned.join(", ")));
    }
    Some(out)
}

fn backup_verify_text(payload: &Payload) -> Option<String> {
    use factory_core::backup::CheckStatus;
    let Payload::BackupVerify { verification } = payload else { return None };
    let mut out = format!(
        "{}  {}  in {:.1}s\n",
        if verification.ok { "VERIFIED" } else { "FAILED" },
        verification.snapshot,
        verification.duration_ms as f64 / 1000.0
    );
    for c in &verification.checks {
        let status = match c.status {
            CheckStatus::Ok => "ok  ",
            CheckStatus::Warn => "warn",
            CheckStatus::Fail => "FAIL",
        };
        out.push_str(&format!("  {status}  {:<10} {}\n", c.name, c.detail));
    }
    Some(out.trim_end().to_string())
}

fn backup_restore_text(payload: &Payload) -> Option<String> {
    let Payload::BackupRestore { restoration } = payload else { return None };
    let root = shell_word(&restoration.into);
    Some(format!(
        "RESTORED  {}\n  {} files -> {}  in {:.1}s\n\
         Nothing was switched or started. To switch over:\n\
         1. Stop the current factory-daemon.\n\
         2. Start the restored instance: factory-daemon --root {root} run\n\
         3. Point the CLI at it: factory --root {root} status",
        restoration.snapshot,
        restoration.files,
        restoration.into,
        restoration.duration_ms as f64 / 1000.0,
    ))
}

/// One shell word for the concrete commands printed after restore.
fn shell_word(value: &str) -> String {
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:@%=,".contains(c)) {
        value.to_string()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// Binary units, one decimal: `64.0 GiB`.
fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The two largest units that apply: `10d 4h`, `3h 12m`, `42s`.
fn duration(seconds: u64) -> String {
    let (d, h, m, s) = (seconds / 86_400, seconds / 3_600 % 24, seconds / 60 % 60, seconds % 60);
    match (d, h, m) {
        (0, 0, 0) => format!("{s}s"),
        (0, 0, _) => format!("{m}m {s}s"),
        (0, _, _) => format!("{h}h {m}m"),
        _ => format!("{d}d {h}h"),
    }
}

/// The exact strings `Payload::Knowledge`'s findings carry on the wire.
fn finding_kind_str(kind: &FindingKind) -> &'static str {
    match kind {
        FindingKind::Unsourced => "unsourced",
        FindingKind::SecretSource => "secret_source",
        FindingKind::MissingSource => "missing_source",
        FindingKind::IncompleteFrontmatter => "incomplete_frontmatter",
        FindingKind::Orphan => "orphan",
        FindingKind::AmbiguousLink => "ambiguous_link",
        FindingKind::Truncated => "truncated",
        FindingKind::UnknownScope => "unknown_scope",
    }
}

/// A source path, made absolute against the current directory when it is
/// not already -- the daemon's refusals compare a source against the
/// instance root purely as strings, never by asking the filesystem, so a
/// relative path has to be resolved here rather than there.
fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map(|cwd| cwd.join(p)).unwrap_or_else(|_| p.to_path_buf())
    }
}

async fn knowledge_cmd(json: bool, client: &Client, cmd: KnowledgeCmd) -> Result<()> {
    match cmd {
        KnowledgeCmd::Import { source, scope, into, overwrite } => {
            let payload = client
                .send(Request::KnowledgeImport {
                    source: absolute(&source).display().to_string(),
                    scope,
                    into,
                    overwrite,
                })
                .await?;
            print(&payload, json, knowledge_write_text)
        }
        KnowledgeCmd::Add { files, scope, into, overwrite } => {
            let sources = files.iter().map(|f| absolute(f).display().to_string()).collect();
            let payload = client
                .send(Request::KnowledgeAdd { sources, scope, into, overwrite })
                .await?;
            print(&payload, json, knowledge_write_text)
        }
        KnowledgeCmd::Search { words, tags, scope, limit } => {
            let payload = client
                .send(Request::KnowledgeSearch { text: words.join(" "), tags, scope, limit })
                .await?;
            print(&payload, json, |p| match p {
                Payload::KnowledgeHits { provider, vault, hits } => Some(if hits.is_empty() {
                    format!("no page matches ({provider} search of {vault})")
                } else {
                    hits.iter()
                        .map(|h| {
                            let scope = h.scope.as_deref().map(|s| format!("  [{s}]")).unwrap_or_default();
                            format!("{vault}/{}.md  {}{scope}\n    {}", h.page, h.title, h.why)
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }),
                _ => None,
            })
        }
    }
}

async fn dataset_cmd(json: bool, client: &Client, cmd: DatasetCmd) -> Result<()> {
    match cmd {
        DatasetCmd::List => {
            let payload = client.send(Request::Datasets).await?;
            print(&payload, json, |p| match p {
                Payload::Datasets { root, datasets } => Some(if datasets.is_empty() {
                    format!("no datasets in {root}")
                } else {
                    datasets.iter().map(dataset_summary_line).collect::<Vec<_>>().join("\n")
                }),
                _ => None,
            })
        }
        DatasetCmd::Show { name } => {
            let payload = client.send(Request::Dataset { name }).await?;
            print(&payload, json, |p| match p {
                Payload::Dataset { dataset, findings } => Some(dataset_detail(dataset, findings)),
                _ => None,
            })
        }
        DatasetCmd::Create {
            name,
            scope,
            description,
        } => {
            let payload = client
                .send(Request::DatasetCreate {
                    name,
                    description,
                    scope: Some(scope),
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Dataset { dataset, findings } => Some(dataset_detail(dataset, findings)),
                _ => None,
            })
        }
        DatasetCmd::Case(CaseCmd::Add {
            name,
            id,
            title,
            scope,
            instructions,
            base,
            reset,
            gate,
            timeout,
        }) => {
            let case = Case {
                id,
                title,
                scope: scope.unwrap_or_default(),
                instructions,
                base,
                reset,
                gate,
                timeout_seconds: timeout,
                origin: None,
            };
            let payload = client
                .send(Request::DatasetAddCases { name, cases: vec![case] })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Dataset { dataset, findings } => Some(dataset_detail(dataset, findings)),
                _ => None,
            })
        }
        DatasetCmd::Case(CaseCmd::Rm { name, id }) => {
            let payload = client.send(Request::DatasetDeleteCase { name, id }).await?;
            print(&payload, json, |p| match p {
                Payload::Dataset { dataset, findings } => Some(dataset_detail(dataset, findings)),
                _ => None,
            })
        }
        DatasetCmd::Import { name, file, format, replace } => {
            let format = format.or_else(|| {
                file.extension().and_then(|e| e.to_str()).map(str::to_string)
            }).ok_or_else(|| anyhow!("cannot tell the import format from {file:?}; pass --format"))?;
            let content = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let payload = client
                .send(Request::DatasetImport { name, format, content, replace })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Dataset { dataset, findings } => Some(dataset_detail(dataset, findings)),
                _ => None,
            })
        }
        DatasetCmd::FromTasks { name, task_ids, scope, status } => {
            let task_ids = if !task_ids.is_empty() {
                task_ids
            } else if scope.is_some() || status.is_some() {
                let payload = client
                    .send(Request::TaskList(TaskFilter { status, scope, ..Default::default() }))
                    .await?;
                match payload {
                    Payload::Tasks { tasks } => tasks.into_iter().map(|t| t.id).collect(),
                    _ => return Err(anyhow!("unexpected answer to task.list")),
                }
            } else {
                return Err(anyhow!(
                    "name task ids directly, or select in bulk with --scope/--status"
                ));
            };
            if task_ids.is_empty() {
                return Err(anyhow!("no tasks matched; nothing to generate cases from"));
            }
            let payload = client
                .send(Request::DatasetFromTasks { name, task_ids })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Dataset { dataset, findings } => Some(dataset_detail(dataset, findings)),
                _ => None,
            })
        }
        DatasetCmd::Rm { name } => {
            let payload = client.send(Request::DatasetDelete { name: name.clone() }).await?;
            print(&payload, json, |p| match p {
                Payload::Deleted { deleted } => Some(if *deleted {
                    format!("deleted {name}")
                } else {
                    format!("no such dataset: {name}")
                }),
                _ => None,
            })
        }
    }
}

fn dataset_summary_line(d: &DatasetSummary) -> String {
    format!(
        "{:<20} {:<20} rev {:<4} {:>3} case(s), {:>3} gated{}",
        d.name,
        d.scope.as_deref().unwrap_or("--"),
        d.revision,
        d.cases,
        d.gated,
        if d.findings.is_empty() {
            String::new()
        } else {
            format!(", {} finding(s)", d.findings.len())
        }
    )
}

fn dataset_detail(d: &Dataset, findings: &[DatasetFinding]) -> String {
    let mut out = format!(
        "{}  rev {}{}\n",
        d.name,
        d.revision,
        d.description.as_deref().map(|s| format!("  -- {s}")).unwrap_or_default()
    );
    if let Some(scope) = &d.scope {
        out.push_str(&format!("  scope {scope}\n"));
    }
    if d.cases.is_empty() {
        out.push_str("  no cases\n");
    }
    for c in &d.cases {
        out.push_str(&format!(
            "\n  {}  {}\n    scope {}  base {}  gate {}  reset {}\n",
            c.id,
            c.title,
            c.scope,
            c.base.as_deref().unwrap_or("scope HEAD"),
            c.gate.as_deref().unwrap_or("-- unverified"),
            c.reset.as_deref().unwrap_or("--"),
        ));
        if let Some(origin) = &c.origin {
            out.push_str(&format!(
                "    origin: task {} run {} outcome {} recorded {}\n",
                origin.task, origin.run, origin.outcome, origin.recorded_at.to_rfc3339()
            ));
        }
    }
    if !findings.is_empty() {
        out.push_str("\nFINDINGS\n");
        for f in findings {
            out.push_str(&format!("  {:?}  {}  {}\n", f.kind, f.case, f.detail));
        }
    }
    out.trim_end().to_string()
}

async fn policy_cmd(json: bool, client: &Client, cmd: PolicyCmd) -> Result<()> {
    match cmd {
        PolicyCmd::Status { scope, framework } => {
            let payload = client.send(Request::Policy { scope }).await?;
            print(&payload, json, |p| match p {
                Payload::Policy { report } => Some(policy_status_text(report, framework.as_deref())),
                _ => None,
            })
        }

        PolicyCmd::Show { control, scope } => {
            let control_ref: ControlRef = control.parse().map_err(|e: String| anyhow!(e))?;
            let scope = match scope {
                Some(s) => s,
                None => {
                    // Not named: find every scope the whole instance's
                    // status board shows this control applying in, and use
                    // it if that is exactly one -- the common case, since
                    // most controls apply company-wide via the root's own
                    // `policies:`.
                    let payload = client.send(Request::Policy { scope: None }).await?;
                    let Payload::Policy { report } = payload else {
                        return Err(anyhow!("unexpected answer to policy"));
                    };
                    let matches: Vec<String> = report
                        .rows
                        .iter()
                        .filter(|r| r.statuses.iter().any(|s| s.control == control_ref))
                        .map(|r| r.scope.clone())
                        .collect();
                    match matches.as_slice() {
                        [one] => one.clone(),
                        [] => return Err(anyhow!("{control_ref} applies in no scope")),
                        many => {
                            return Err(anyhow!(
                                "{control_ref} applies in {} scopes ({}); name one with --scope",
                                many.len(),
                                many.join(", ")
                            ))
                        }
                    }
                }
            };
            let payload = client
                .send(Request::PolicyControl { control: control_ref, scope })
                .await?;
            print(&payload, json, |p| match p {
                Payload::PolicyControl { detail } => Some(policy_control_text(detail)),
                _ => None,
            })
        }

        PolicyCmd::Attest { control, scope, evidence, expires, note, clock_item, deadline, corrective_item, available_at } => {
            let control: ControlRef = control.parse().map_err(|e: String| anyhow!(e))?;
            let clock = match (clock_item, deadline) {
                (Some(item), Some(deadline)) => {
                    let item: ClockItemRef = item.parse().map_err(|e: String| anyhow!(e))?;
                    let deadline: ClockDeadlineKind = deadline.parse().map_err(|e: String| anyhow!(e))?;
                    Some(ClockMark { item, deadline })
                }
                _ => None,
            };
            let corrective = match (corrective_item, available_at) {
                (Some(item), Some(available_at)) => Some(reporting_clock::CorrectiveMeasureMark {
                    item: item.parse().map_err(|e: String| anyhow!(e))?, available_at,
                }),
                _ => None,
            };
            let expires = match expires {
                Some(e) => e,
                None if clock.is_some() || corrective.is_some() => "520w".to_string(),
                None => return Err(anyhow!("--expires is required unless --clock-item or --corrective-item is given")),
            };
            let expires_at = policy::parse_expiry(&expires, chrono::Utc::now()).map_err(|e| anyhow!(e))?;
            let payload = client
                .send(Request::PolicyAttest { control, scope, evidence, note, expires_at, clock, corrective })
                .await?;
            print(&payload, json, |p| match p {
                Payload::PolicyAttestation { attestation } => Some(attestation_line(attestation)),
                _ => None,
            })
        }

        PolicyCmd::Clock { scope } => {
            let payload = client.send(Request::PolicyClock { scope }).await?;
            print(&payload, json, |p| match p {
                Payload::PolicyClock { clock } => Some(policy_clock_text(clock)),
                _ => None,
            })
        }

        PolicyCmd::Withdraw { id, reason } => {
            let payload = client.send(Request::PolicyWithdraw { id, reason }).await?;
            print(&payload, json, |p| match p {
                Payload::PolicyAttestation { attestation } => Some(attestation_line(attestation)),
                _ => None,
            })
        }

        PolicyCmd::Templates => {
            let payload = client.send(Request::PolicyTemplates).await?;
            print(&payload, json, |p| match p {
                Payload::PolicyTemplates { templates } => Some(policy_templates_text(templates)),
                _ => None,
            })
        }

        PolicyCmd::Template {
            cmd: TemplateCmd::Show { name, scope },
        } => {
            let payload = client.send(Request::PolicyTemplate { name, scope }).await?;
            print(&payload, json, |p| match p {
                Payload::PolicyTemplate { view } => Some(policy_template_text(view)),
                _ => None,
            })
        }

        PolicyCmd::Template {
            cmd: TemplateCmd::Skeleton { name, framework },
        } => {
            let payload = client
                .send(Request::PolicyTemplate { name, scope: None })
                .await?;
            print(&payload, json, |p| match p {
                Payload::PolicyTemplate { view } => Some(
                    policy::skeleton(&view.template, framework.as_deref())
                        .trim_end()
                        .to_string(),
                ),
                _ => None,
            })
        }

        PolicyCmd::Frameworks => {
            let payload = client.send(Request::Policy { scope: None }).await?;
            print(&payload, json, |p| match p {
                Payload::Policy { report } => Some(if report.catalogues.is_empty() {
                    "no policies on disk".to_string()
                } else {
                    report
                        .catalogues
                        .iter()
                        .map(|c| {
                            format!(
                                "{:<12} {:<12} {:<40} {:>3} control(s)",
                                c.framework,
                                policy_kind_str(c.kind),
                                c.title,
                                c.controls
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }),
                _ => None,
            })
        }

        PolicyCmd::Remediate { control, scope, agent } => {
            let control: ControlRef = control.parse().map_err(|e: String| anyhow!(e))?;
            let payload = client
                .send(Request::PolicyRemediate { control, scope, agent })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Task { task } => Some(format!(
                    "created {}  \"{}\"  scope {}  agent {}\n  {}",
                    task.id,
                    task.title,
                    task.scope,
                    task.agent,
                    task.instructions.lines().collect::<Vec<_>>().join("\n  "),
                )),
                _ => None,
            })
        }

        PolicyCmd::Export { scope, format } => {
            let payload = client.send(Request::PolicyExport { scope, format }).await?;
            print(&payload, json, |p| match p {
                Payload::PolicyExport { body, .. } => Some(body.clone()),
                _ => None,
            })
        }
    }
}

fn policy_kind_str(kind: policy::Kind) -> &'static str {
    match kind {
        policy::Kind::Regulation => "regulation",
        policy::Kind::Standard => "standard",
        policy::Kind::BestPractice => "best-practice",
    }
}

/// One line per framework's rollup over the asked scope's subtree, plainly
/// noting that "compliant" means the evidence is complete, never certified
/// (ADR 0004); then, once the root restricts any framework (#332), where
/// each one applies; then every open or stale control (the worst status
/// across every scope it applies to, via the same
/// `policy::worst_across_scopes` the daemon's own rollup is built from);
/// then every finding.
fn policy_status_text(report: &PolicyReport, framework: Option<&str>) -> String {
    let mut out = String::new();
    let titles: std::collections::BTreeMap<&str, &str> = report
        .catalogues
        .iter()
        .map(|c| (c.framework.as_str(), c.title.as_str()))
        .collect();

    let rollups: Vec<&factory_core::policy::FrameworkRollup> = report
        .rollup
        .iter()
        .filter(|r| framework.is_none_or(|f| r.framework == f))
        .collect();

    if rollups.is_empty() {
        out.push_str("no applicable frameworks\n");
    }
    for r in &rollups {
        let title = titles.get(r.framework.as_str()).copied().unwrap_or("");
        out.push_str(&format!(
            "{:<12} {:<32} {} satisfied, {} attested, {} stale, {} open, {} n/a  [{}]\n",
            r.framework,
            title,
            r.counts.satisfied,
            r.counts.attested,
            r.counts.stale,
            r.counts.open,
            r.counts.not_applicable,
            if r.compliant { "compliant" } else { "not compliant" },
        ));
        let bp = &r.best_practice;
        if bp.satisfied + bp.attested + bp.stale + bp.open + bp.not_applicable > 0 {
            out.push_str(&format!(
                "             best practice (shown, never counted): {} satisfied, {} attested, {} stale, {} open, {} n/a\n",
                bp.satisfied, bp.attested, bp.stale, bp.open, bp.not_applicable,
            ));
        }
    }
    out.push_str("\n\"compliant\" means the evidence is complete -- not that anything is certified.\n");

    // #390: a policy belongs to one scope, so the aggregate says which
    // scopes own one for each framework -- and every scope in the subtree
    // that has none, listed rather than counted -- whenever there is more
    // than the one asked scope to speak of.
    if report
        .applicability
        .iter()
        .any(|a| !a.no_policy.is_empty() || a.covers.len() > 1)
    {
        out.push_str("\nAPPLICABILITY\n");
        for a in report
            .applicability
            .iter()
            .filter(|a| framework.is_none_or(|f| a.framework == f))
        {
            out.push_str(&format!("  {:<12} {}\n", a.framework, a.describe()));
        }
    }

    // Every (scope, control) pair, labelled with the scope that owns it.
    let mut section = |label: &str, kind: factory_core::policy::StatusKind| {
        let matching: Vec<(&str, &factory_core::policy::ControlStatus)> = report
            .rows
            .iter()
            .flat_map(|row| row.statuses.iter().map(move |s| (row.scope.as_str(), s)))
            .filter(|(_, s)| s.status.kind() == kind)
            .filter(|(_, s)| framework.is_none_or(|f| s.control.framework == f))
            .collect();
        if matching.is_empty() {
            return;
        }
        out.push_str(&format!("\n{label}\n"));
        for (scope, s) in matching {
            out.push_str(&format!(
                "  {:<16} {:<24} {}\n",
                scope,
                s.control.to_string(),
                s.title
            ));
            for reason in s.status.reasons() {
                out.push_str(&format!("      {reason}\n"));
            }
        }
    };
    section("OPEN", factory_core::policy::StatusKind::Open);
    section("STALE", factory_core::policy::StatusKind::Stale);

    let unselected: Vec<(&str, &factory_core::policy::NotSelected)> = report
        .rows
        .iter()
        .flat_map(|row| {
            row.not_selected
                .iter()
                .map(move |c| (row.scope.as_str(), c))
        })
        .filter(|(_, c)| framework.is_none_or(|f| c.control.framework == f))
        .collect();
    if !unselected.is_empty() {
        out.push_str("\nNOT SELECTED (listed, never counted)\n");
        for (scope, c) in unselected {
            out.push_str(&format!(
                "  {:<16} {:<24} {}\n",
                scope,
                c.control.to_string(),
                c.title
            ));
        }
    }

    if !report.findings.is_empty() {
        out.push_str("\nFINDINGS\n");
        for f in &report.findings {
            out.push_str(&format!("  {:?}  {}  {}\n", f.kind, f.subject, f.detail));
        }
    }

    out.trim_end().to_string()
}

fn policy_templates_text(templates: &[factory_core::protocol::TemplateSummary]) -> String {
    if templates.is_empty() {
        return "no templates in .factory/policies/templates/".to_string();
    }
    templates
        .iter()
        .map(|t| {
            format!(
                "{:<12} {:<14} {:<40} {:>3} control(s)  {}",
                t.template,
                policy_kind_str(t.kind),
                t.title,
                t.controls,
                if t.used_by.is_empty() {
                    "used by no scope".to_string()
                } else {
                    format!("used by {}", t.used_by.join(", "))
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn policy_template_text(view: &factory_core::protocol::TemplateView) -> String {
    use factory_core::protocol::Selection;
    let t = &view.template;
    let mut out = format!(
        "{}  {}  [{}]  {} control(s)\n",
        t.template,
        t.title,
        policy_kind_str(t.kind),
        t.controls.len()
    );
    if view.scopes.is_empty() {
        out.push_str("\nno scope picks from it yet -- `factory policy template skeleton` prints a policy to start from\n");
        for c in &t.controls {
            out.push_str(&format!("  {:<20} {}\n", c.id, c.title));
        }
    }
    for scope in &view.scopes {
        match &scope.framework {
            Some(framework) => out.push_str(&format!("\n{} (policy {framework})\n", scope.scope)),
            None => out.push_str(&format!(
                "\n{} (no policy from this template)\n",
                scope.scope
            )),
        }
        for c in &scope.controls {
            let state = match c.selection {
                Selection::Selected => "selected".to_string(),
                Selection::NotApplicable => {
                    format!("n/a: {}", c.rationale.as_deref().unwrap_or_default())
                }
                Selection::NotSelected => "not selected".to_string(),
            };
            out.push_str(&format!("  {:<20} {:<14} {}\n", c.id, state, c.title));
        }
    }
    out.trim_end().to_string()
}

fn policy_control_text(d: &PolicyControlDetail) -> String {
    let mut out = format!(
        "{}  {}  [{}]\n  status: {}\n",
        d.control,
        d.title,
        policy_kind_str(d.kind),
        // `StatusKind::as_str()` -- moved to `factory_core::policy` (`#83`)
        // so this and `policy_export::export_markdown` agree on the wire
        // spelling from one place rather than two copies of the same match.
        d.status.kind().as_str(),
    );
    for reason in d.status.reasons() {
        out.push_str(&format!("    {reason}\n"));
    }
    if let Some(age) = d.max_age {
        out.push_str(&format!("  max_age: {age}\n"));
    }
    if !d.maps_to.is_empty() {
        out.push_str(&format!(
            "  maps_to: {}\n",
            d.maps_to.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(", ")
        ));
    }
    if let Some(na) = &d.not_applicable {
        out.push_str(&format!("  not applicable at {}: {}\n", na.scope, na.rationale));
    }
    if let Some(remediation) = &d.remediation {
        out.push_str(&format!("\nREMEDIATION\n  {}\n", remediation.trim()));
    }
    out.push_str("\nEVIDENCE\n");
    for check in &d.checks {
        // `Check::describe()` -- moved to `factory_core::policy` (`#83`) so
        // this, a remediation task's own instructions
        // (`policy::remediation_instructions`), and `policy-model.js`'s
        // documented port all read the same wording from one place.
        out.push_str(&format!("  {}\n", check.describe()));
    }
    if !d.attestations.is_empty() {
        out.push_str("\nATTESTATIONS\n");
        for a in &d.attestations {
            out.push_str(&format!("  {}\n", attestation_line(a)));
        }
    }
    out.trim_end().to_string()
}

fn attestation_line(a: &factory_core::policy::Attestation) -> String {
    let withdrawn = match &a.withdrawn {
        Some(w) => format!(
            "  withdrawn {} by {}{}",
            w.at.to_rfc3339(),
            w.by,
            w.reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default()
        ),
        None => String::new(),
    };
    let note = a.note.as_deref().map(|n| format!("  note={n}")).unwrap_or_default();
    format!(
        "{}  {} at {}  by {}  evidence={}  attested {} expires {}{note}{withdrawn}",
        a.id,
        a.control,
        a.scope,
        a.attested_by,
        a.evidence,
        a.attested_at.to_rfc3339(),
        a.expires_at.to_rfc3339(),
    )
}

/// `factory policy clock [--scope]`: one block per item, its awareness time
/// and whether the newest evidence still reports it, then either why it is
/// excluded or its deadlines and whatever submission met (or missed)
/// each one.
fn policy_clock_text(clock: &reporting_clock::ReportingClock) -> String {
    if clock.items.is_empty() {
        return "no reporting-clock items".to_string();
    }
    let mut out = String::new();
    for item in &clock.items {
        out.push_str(&format!(
            "{}  scope={}  aware {}{}\n",
            item.item,
            item.scope,
            item.awareness_at.to_rfc3339(),
            if item.reported_now { "" } else { "  (not in the newest scan)" },
        ));
        if let Some(state) = &item.excluded {
            out.push_str(&format!("  excluded: {state}\n"));
            continue;
        }
        match &item.corrective_measure {
            Some(m) => out.push_str(&format!("  corrective measure available {}  evidence={}  ({} by {})\n", m.available_at.to_rfc3339(), m.evidence, m.attestation, m.by)),
            None => out.push_str("  final_report awaiting corrective-measure evidence\n"),
        }
        for deadline in &item.deadlines {
            let submission = deadline
                .submission
                .as_ref()
                .map(|s| format!("  ({} by {} at {})", s.attestation, s.by, s.at.to_rfc3339()))
                .unwrap_or_default();
            out.push_str(&format!(
                "  {:<14} due {}  {}{submission}\n",
                deadline.deadline, deadline.due_at.to_rfc3339(), deadline.state,
            ));
        }
    }
    out.trim_end().to_string()
}

// ================================================================== metrics

/// A fraction as a percentage that never claims more than is true: short of
/// the whole it reads `>99%` rather than `100%`, and anything above nothing
/// reads `<1%` rather than `0%`. `ui/js/goals-model.js`'s `percentText` is
/// the same rule.
fn percent_text(fraction: f64, digits: usize) -> String {
    let percent = fraction * 100.0;
    let step = 10f64.powi(-(digits as i32));
    let shown = format!("{percent:.digits$}");
    let rounded: f64 = shown.parse().unwrap_or(percent);
    if fraction < 1.0 && rounded >= 100.0 {
        format!(">{:.digits$}%", 100.0 - step)
    } else if fraction > 0.0 && rounded <= 0.0 {
        format!("<{step:.digits$}%")
    } else {
        format!("{shown}%")
    }
}

/// A key result's, an objective's or a cycle's score, `--` when unscored.
fn score_text(score: Option<f64>) -> String {
    score
        .map(|s| percent_text(s, 0))
        .unwrap_or_else(|| "--".to_string())
}

/// A metric's value in its own unit: a ratio as a percentage, as the web UI
/// shows it, and every other unit, or one nobody could name, as the number.
fn metric_number(value: Option<f64>, unit: Option<Unit>) -> String {
    match (value, unit) {
        (None, _) => "--".to_string(),
        (Some(v), Some(Unit::Ratio)) => percent_text(v, 1),
        (Some(v), _) => format!("{v:.4}"),
    }
}

/// `factory metrics [ids…] [--json]`: one line per value, its trend if it
/// has a series, and why it is `--` when it is `None`, plus -- `#278` --
/// one line per `scope.metrics` declaration this call found wrong.
fn metrics_text(
    values: &[factory_core::metrics::MetricValue],
    series: &[factory_core::metrics::MetricSeries],
    registry: &[factory_core::protocol::MetricDefView],
    findings: &[factory_core::reported::Finding],
) -> String {
    if values.is_empty() && findings.is_empty() {
        return "no metrics computed".to_string();
    }
    let mut out = String::new();
    for v in values {
        let def = registry.iter().find(|d| d.id == v.id.as_str());
        let title = def.map(|d| d.title.as_str()).unwrap_or(v.id.as_str());
        let value = metric_number(v.value, def.map(|d| d.unit));
        let trend = series
            .iter()
            .find(|s| s.id == v.id)
            .and_then(factory_core::metrics::trend)
            .map(|t| {
                format!(
                    "  {}",
                    match t {
                        factory_core::metrics::Trend::Up => "up",
                        factory_core::metrics::Trend::Down => "down",
                        factory_core::metrics::Trend::Flat => "flat",
                    }
                )
            })
            .unwrap_or_default();
        let reason = v.reason.as_deref().map(|r| format!("  ({r})")).unwrap_or_default();
        out.push_str(&format!("{:<40} {:<12} {value:>10}{trend}{reason}\n", v.id.as_str(), title));
    }
    if !findings.is_empty() {
        out.push_str("\nscope.metrics declaration findings:\n");
        for f in findings {
            out.push_str(&format!("  {}: {}\n", f.subject, f.detail));
        }
    }
    out.trim_end().to_string()
}

/// `#333`: `factory metrics --scope S` with no ids -- every metric the
/// subtree is measured by, each with its value (or `--` and why), how fresh
/// it is, where it comes from, and every consumer's verdict.
fn metrics_listing_text(
    values: &[factory_core::metrics::MetricValue],
    registry: &[factory_core::protocol::MetricDefView],
    rows: &[factory_core::metrics_catalogue::MetricRow],
    findings: &[factory_core::reported::Finding],
) -> String {
    use factory_core::metrics_catalogue::{ConsumerStatus, Freshness, MetricSource};
    let mut out = String::new();
    for row in rows {
        let value = values.iter().find(|v| v.id == row.id);
        let def = registry.iter().find(|d| d.id == row.id.as_str());
        let title = def.map(|d| d.title.as_str()).unwrap_or(row.id.as_str());
        let shown = metric_number(value.and_then(|v| v.value), def.map(|d| d.unit));
        let freshness = match row.freshness {
            Freshness::Fresh => "fresh",
            Freshness::Stale => "stale",
            Freshness::NoData => "no data",
            Freshness::NoWindow => "no window",
        };
        let as_of = value
            .map(|v| v.as_of.format("%Y-%m-%d %H:%M UTC").to_string())
            .unwrap_or_default();
        out.push_str(&format!("{:<40} {title}\n", row.id.as_str()));
        out.push_str(&format!("  value    {shown}  as of {as_of}  ({freshness}"));
        if let Some(max_age) = row.max_age {
            out.push_str(&format!(", max_age {max_age}"));
        }
        out.push_str(")\n");
        if let Some(reason) = value.and_then(|v| v.reason.as_deref()) {
            out.push_str(&format!("  reason   {reason}\n"));
        }
        let source = match &row.source {
            MetricSource::BuiltIn => "built-in".to_string(),
            MetricSource::File { scope, path, .. } => format!("file {path} (scope {scope})"),
            MetricSource::Service { scope, service, url, .. } => {
                format!("service {service} at {url} (scope {scope})")
            }
            MetricSource::Unresolved { service, reason, .. } => match service {
                Some(service) => format!("service {service}, unresolved: {reason}"),
                None => format!("unresolved: {reason}"),
            },
        };
        out.push_str(&format!("  source   {source}\n"));
        for consumer in &row.consumers {
            let status = match consumer.status {
                ConsumerStatus::Met => "met",
                ConsumerStatus::NotMet => "not met",
                ConsumerStatus::Stale => "stale",
                ConsumerStatus::NoData => "no data",
                ConsumerStatus::Draft => "draft",
            };
            let kind = match consumer.kind {
                factory_core::metrics_catalogue::ConsumerKind::Policy => "control",
                factory_core::metrics_catalogue::ConsumerKind::Quality => "scenario",
                factory_core::metrics_catalogue::ConsumerKind::Goal => "key result",
            };
            let at = consumer.scope.as_deref().map(|s| format!(" @ {s}")).unwrap_or_default();
            out.push_str(&format!("  used by  {kind} {}{at}: {status}\n", consumer.id));
        }
    }
    if !findings.is_empty() {
        out.push_str("\nscope.metrics declaration findings:\n");
        for f in findings {
            out.push_str(&format!("  {}: {}\n", f.subject, f.detail));
        }
    }
    out.trim_end().to_string()
}

fn dashboard_text(tiles: &Option<Vec<factory_core::dashboard::Tile>>, source: &Option<String>) -> String {
    // The server pairs `tiles: null` with `source: null` always -- see
    // `Config::dashboard`'s doc comment -- so `tiles == None` is the whole
    // answer for "built-in default"; a name in `source` otherwise, never a
    // magic string like `"root"` or `"default"`.
    let tiles = match tiles {
        Some(tiles) => tiles,
        None => return "(built-in default)".to_string(),
    };
    let mut out = match source {
        Some(name) => format!("source: {name}\n"),
        None => String::new(),
    };
    for tile in tiles {
        let what = match (&tile.metric, &tile.view) {
            (Some(metric), _) => format!("metric {}", metric.as_str()),
            (None, Some(view)) => format!("view {}", view.as_str()),
            (None, None) => "?".to_string(),
        };
        out.push_str(&format!("{:<8} {what}\n", format!("[{}]", tile.size.as_str())));
    }
    out.trim_end().to_string()
}

// =================================================================== goals

async fn goals_cmd(json: bool, client: &Client, cmd: GoalsCmd) -> Result<()> {
    match cmd {
        GoalsCmd::Status { scope, cycle } => {
            let payload = client.send(Request::Goals { scope, cycle }).await?;
            let units = match &payload {
                Payload::Goals { report } if !json => goals_units(client, report).await,
                _ => BTreeMap::new(),
            };
            print(&payload, json, |p| match p {
                Payload::Goals { report } => Some(goals_status_text(report, &units)),
                _ => None,
            })
        }
        GoalsCmd::Cycles => {
            let payload = client.send(Request::Goals { scope: None, cycle: None }).await?;
            print(&payload, json, |p| match p {
                Payload::Goals { report } => Some(goals_cycles_text(report)),
                _ => None,
            })
        }
        GoalsCmd::CheckIn { kr, value, confidence, note } => {
            let kr: KrRef = kr.parse().map_err(|e: String| anyhow!(e))?;
            let payload = client
                .send(Request::GoalsCheckIn { kr, value, confidence, note })
                .await?;
            print(&payload, json, |p| match p {
                Payload::GoalsCheckIn { checkin } => Some(format!(
                    "{}  {}  value={}  confidence={}/10  by {} at {}{}",
                    checkin.id,
                    checkin.kr,
                    checkin.value,
                    checkin.confidence,
                    checkin.by,
                    checkin.at.to_rfc3339(),
                    checkin.note.as_deref().map(|n| format!("  note={n}")).unwrap_or_default(),
                )),
                _ => None,
            })
        }
    }
}

fn band_str(band: Band) -> &'static str {
    match band {
        Band::Green => "green",
        Band::Yellow => "yellow",
        Band::Red => "red",
    }
}

fn cycle_status_str(status: CycleStatus) -> &'static str {
    match status {
        CycleStatus::Future => "future",
        CycleStatus::Current => "current",
        CycleStatus::Past => "past",
    }
}

/// The unit of every metric `report` shows a value of. The built-in ones are
/// this binary's own vocabulary; only a scope knows what its `reported.*`
/// metrics are measured in, so those are asked of the daemon. When it does
/// not answer, their values are printed without a unit.
async fn goals_units(client: &Client, report: &GoalsReport) -> BTreeMap<MetricId, Unit> {
    let ids: BTreeSet<&MetricId> = report
        .north_star
        .iter()
        .map(|n| &n.metric)
        .chain(report.inputs.iter().map(|i| &i.metric))
        .chain(
            report
                .report
                .iter()
                .flat_map(|cycle| &cycle.objectives)
                .flat_map(|objective| &objective.key_results)
                .filter_map(|kr| kr.metric.as_ref()),
        )
        .collect();
    let (reported, built_in): (Vec<_>, Vec<_>) = ids
        .into_iter()
        .partition(|id| id.as_str().starts_with("reported."));
    let mut units: BTreeMap<MetricId, Unit> = built_in
        .into_iter()
        .filter_map(|id| Some((id.clone(), factory_core::metrics::resolve(id).ok()?.unit)))
        .collect();
    if !reported.is_empty() {
        let ids = reported.into_iter().cloned().collect();
        let asked = client
            .send(Request::Metrics {
                ids,
                scope: None,
                window: None,
            })
            .await;
        if let Ok(Payload::Metrics { registry, .. }) = asked {
            units.extend(
                registry
                    .iter()
                    .filter_map(|d| Some((d.id.parse().ok()?, d.unit))),
            );
        }
    }
    units
}

/// `factory goals [status]`: vision/mission, the north star and its inputs,
/// then per objective its key results (value, target, score, band), then
/// the roadmap by lane, then findings.
fn goals_status_text(report: &GoalsReport, units: &BTreeMap<MetricId, Unit>) -> String {
    let number = |value: Option<f64>, metric: Option<&MetricId>| {
        metric_number(value, metric.and_then(|id| units.get(id)).copied())
    };
    let mut out = String::new();
    if let Some(d) = &report.direction {
        out.push_str(&format!("vision:  {}\nmission: {}\n", d.vision, d.mission));
    }
    if let Some(ns) = &report.north_star {
        let value = number(ns.value.value, Some(&ns.metric));
        out.push_str(&format!("\nnorth star: {} = {value}  ({})\n", ns.metric, ns.why));
    }
    if !report.inputs.is_empty() {
        out.push_str("inputs:\n");
        for i in &report.inputs {
            let value = number(i.value.value, Some(&i.metric));
            out.push_str(&format!("  {:<30} {value}\n", i.metric.to_string()));
        }
    }

    match &report.report {
        Some(cr) => {
            out.push_str(&format!(
                "\ncycle {} ({}, {:.0}% elapsed)\n",
                cr.cycle_id,
                cycle_status_str(cr.status),
                cr.elapsed * 100.0
            ));
            for objective in &cr.objectives {
                let score = score_text(objective.score);
                out.push_str(&format!("  {} ({})  score {score}\n", objective.title, objective.objective));
                for kr in &objective.key_results {
                    let value = number(kr.value, kr.metric.as_ref());
                    let band = kr.band.map(band_str).unwrap_or("unscored");
                    let kind = match kr.kind {
                        goals_core::KrKind::Committed => "committed",
                        goals_core::KrKind::Aspirational => "aspirational",
                    };
                    out.push_str(&format!(
                        "    [{band:<8}] {:<40} {kind:<12} value={value}  {}\n",
                        kr.title, kr.source
                    ));
                    for reason in &kr.reasons {
                        out.push_str(&format!("               {reason}\n"));
                    }
                }
            }
        }
        None => out.push_str("\nno current cycle\n"),
    }

    if !report.roadmap.is_empty() {
        out.push_str("\nroadmap:\n");
        for lane in [goals_core::Lane::Now, goals_core::Lane::Next, goals_core::Lane::Later] {
            let items: Vec<&factory_core::goals::RoadmapItem> = report.roadmap.iter().filter(|r| r.lane == lane).collect();
            if items.is_empty() {
                continue;
            }
            let lane_name = match lane {
                goals_core::Lane::Now => "now",
                goals_core::Lane::Next => "next",
                goals_core::Lane::Later => "later",
            };
            out.push_str(&format!("  {lane_name}\n"));
            for item in items {
                out.push_str(&format!("    {}  [{}]\n", item.title, item.objectives.join(", ")));
            }
        }
    }

    if !report.findings.is_empty() {
        out.push_str("\nfindings:\n");
        for f in &report.findings {
            out.push_str(&format!("  {:?}  {}  {}\n", f.kind, f.subject, f.detail));
        }
    }

    out.trim_end().to_string()
}

/// `factory goals cycles`: every cycle on disk with its own status and score.
fn goals_cycles_text(report: &GoalsReport) -> String {
    if report.cycles.is_empty() {
        return "no cycles on disk".to_string();
    }
    report
        .cycles
        .iter()
        .map(|c| {
            let score = score_text(c.score);
            format!("{:<12} {}..{}  {:<8} score {score}", c.id, c.from, c.to, cycle_status_str(c.status))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// =============================================================== quality

async fn quality_cmd(json: bool, client: &Client, cmd: QualityCmd) -> Result<()> {
    match cmd {
        QualityCmd::Status { scope } => {
            let payload = client.send(Request::Quality { scope }).await?;
            print(&payload, json, |p| match p {
                Payload::Quality { report } => Some(quality_status_text(report)),
                _ => None,
            })
        }
        QualityCmd::Scope { name } => {
            let payload = client.send(Request::Quality { scope: Some(name.clone()) }).await?;
            print(&payload, json, |p| match p {
                // The report covers `name` and everything below it; this
                // view is `name`'s own tree. Canonical names come back, so
                // match on the report's own `scope`, not what was typed.
                Payload::Quality { report } => Some(
                    report
                        .scopes
                        .iter()
                        .find(|s| Some(&s.report.scope) == report.scope.as_ref())
                        .map(quality_scope_text)
                        .unwrap_or_else(|| format!("no quality profile applies at {name}")),
                ),
                _ => None,
            })
        }
        QualityCmd::Findings { scope } => {
            let payload = client.send(Request::Quality { scope }).await?;
            print(&payload, json, |p| match p {
                Payload::Quality { report } => Some(quality_findings_text(&report.findings)),
                _ => None,
            })
        }
        QualityCmd::Remediate { scenario, scope, agent } => {
            let (attribute, scenario) = parse_quality_target(&scenario)?;
            let payload = client
                .send(Request::QualityRemediate { scope, attribute, scenario, agent })
                .await?;
            print(&payload, json, |p| match p {
                Payload::QualityRemediate { result } => Some(format!(
                    "{}  {}  {}",
                    if result.created { "created" } else { "already open" },
                    result.task.id,
                    result.task.title
                )),
                _ => None,
            })
        }
    }
}

async fn suggestion_cmd(json: bool, client: &Client, cmd: SuggestionCmd) -> Result<()> {
    match cmd {
        SuggestionCmd::List { scope, kind, target, state } => {
            let payload = client.send(Request::Suggestions { scope, kind, target, state }).await?;
            print(&payload, json, |p| match p {
                Payload::Suggestions { report } => Some(suggestions_text(report)),
                _ => None,
            })
        }
        SuggestionCmd::Show { id } => {
            let payload = client.send(Request::SuggestionGet { id }).await?;
            print(&payload, json, |p| match p {
                Payload::Suggestion { suggestion } => Some(suggestion_detail_text(suggestion)),
                _ => None,
            })
        }
        SuggestionCmd::Task { ids } => {
            let payload = client.send(Request::SuggestionTask { ids }).await?;
            print(&payload, json, |p| match p {
                Payload::SuggestionTask { task } => Some(format!("created {}  {}", task.id, task.title)),
                _ => None,
            })
        }
        SuggestionCmd::Dismiss { id, reason } => {
            let payload = client.send(Request::SuggestionDismiss { id, reason }).await?;
            print(&payload, json, |p| match p {
                Payload::Suggestion { suggestion } => Some(format!("{} is now dismissed", suggestion.id)),
                _ => None,
            })
        }
        SuggestionCmd::Done { id } => {
            let payload = client.send(Request::SuggestionDone { id }).await?;
            print(&payload, json, |p| match p {
                Payload::Suggestion { suggestion } => Some(format!("{} is now done", suggestion.id)),
                _ => None,
            })
        }
        SuggestionCmd::Ask { id, question } => {
            let payload = client.send(Request::SuggestionAsk { id, question }).await?;
            print(&payload, json, |p| match p {
                Payload::Suggestion { suggestion } => Some(format!(
                    "asked; run {} resumed",
                    suggestion.ask.as_ref().map(|a| a.run_id.as_str()).unwrap_or("?")
                )),
                _ => None,
            })
        }
    }
}

fn suggestions_text(report: &factory_core::protocol::suggestion::Report) -> String {
    if report.groups.is_empty() {
        return "no suggestions\n".to_string();
    }
    let mut out = String::new();
    for group in &report.groups {
        out.push_str(&format!(
            "[{}] {}  x{} (open {})  wasted ~{} tokens, ${:.2}\n",
            group.kind, group.target, group.count, group.open_count, group.total_wasted_tokens, group.total_cost_usd
        ));
        for id in &group.ids {
            if let Some(s) = report.suggestions.iter().find(|s| &s.id == id) {
                out.push_str(&format!(
                    "  {:<8} {:<10} {} ({}/{})\n",
                    &s.id[..8.min(s.id.len())],
                    s.state.as_str(),
                    s.summary,
                    s.scope,
                    s.agent
                ));
            }
        }
    }
    out
}

fn suggestion_detail_text(s: &factory_core::protocol::Suggestion) -> String {
    let mut out = format!(
        "{}  [{}] {}\nstate: {}\nscope: {}  agent: {}  harness: {}\nrun: {}  task: {}\nfiled: {}\nsummary: {}\n",
        s.id, s.kind, s.target, s.state.as_str(), s.scope, s.agent, s.harness, s.run_id, s.task_id,
        s.filed_at.to_rfc3339(), s.summary,
    );
    if let Some(detail) = &s.detail {
        out.push_str(&format!("detail: {detail}\n"));
    }
    if let Some(usage) = &s.usage {
        out.push_str(&format!(
            "usage at filing: {} tokens, ${:.2}\n",
            usage.total_tokens.map_or("?".to_string(), |t| t.to_string()),
            usage.cost_usd.unwrap_or(0.0),
        ));
    }
    if let Some(wasted) = s.wasted_tokens {
        out.push_str(&format!("wasted tokens (claimed): {wasted}\n"));
    }
    if let Some(task_id) = &s.improvement_task_id {
        out.push_str(&format!("improvement task: {task_id}\n"));
    }
    if let Some(reason) = &s.dismiss_reason {
        out.push_str(&format!("dismissed: {reason}\n"));
    }
    if let Some(ask) = &s.ask {
        out.push_str(&format!("asked: {}\n", ask.question));
        match &ask.answer {
            Some(answer) => out.push_str(&format!("answered: {answer}\n")),
            None => out.push_str("answered: (waiting on the resumed run)\n"),
        }
    }
    out.push_str("history:\n");
    for event in &s.history {
        out.push_str(&format!(
            "  {} {} {}{}\n",
            event.at.to_rfc3339(),
            event.by,
            event.kind,
            event.note.as_deref().map(|n| format!(" -- {n}")).unwrap_or_default(),
        ));
    }
    out
}

/// `<attribute>/<scenario>` -> the two halves. Neither half can hold a `/`
/// (an attribute id is `characteristic[.sub]`, a scenario id a slug), so
/// the first one is the split.
fn parse_quality_target(s: &str) -> Result<(String, String)> {
    match s.split_once('/') {
        Some((a, b)) if !a.is_empty() && !b.is_empty() && !b.contains('/') => Ok((a.to_string(), b.to_string())),
        _ => Err(anyhow!("{s:?} is not <attribute>/<scenario>, e.g. reliability.recoverability/daemon-restart")),
    }
}

fn level_str(level: factory_core::quality::Level) -> &'static str {
    match level {
        factory_core::quality::Level::High => "H",
        factory_core::quality::Level::Medium => "M",
        factory_core::quality::Level::Low => "L",
    }
}

/// `factory quality [status]`: per scope, one line per attribute --
/// (importance, difficulty) and its rollup -- then how many findings.
fn quality_status_text(report: &factory_core::protocol::QualityReport) -> String {
    let mut out = String::new();
    if report.scopes.is_empty() {
        out.push_str("no quality profile applies anywhere asked\n");
    }
    for scope in &report.scopes {
        let r = &scope.report;
        out.push_str(&format!("{}  ({})\n", r.scope, r.profiles.join(", ")));
        for a in &r.attributes {
            out.push_str(&format!(
                "  ({},{})  {:<8} {}\n",
                level_str(a.importance),
                level_str(a.difficulty),
                a.status.as_str(),
                a.id
            ));
        }
    }
    if !report.findings.is_empty() {
        out.push_str(&format!("\n{} finding(s) -- factory quality findings\n", report.findings.len()));
    }
    out.trim_end().to_string()
}

/// `factory quality scope <name>`: the whole utility tree of one scope.
fn quality_scope_text(scope: &factory_core::protocol::ScopeQuality) -> String {
    let r = &scope.report;
    let mut out = format!("{}  (profiles: {})\n", r.scope, r.profiles.join(", "));
    for a in &r.attributes {
        out.push_str(&format!(
            "\n{}  importance {}, difficulty {}  -- {}  (from {} at {})\n",
            a.id,
            level_str(a.importance),
            level_str(a.difficulty),
            a.status.as_str(),
            a.declared_at.profile,
            a.declared_at.scope
        ));
        for s in &a.scenarios {
            let sc = &s.scenario.scenario;
            let measure = sc
                .measure
                .as_ref()
                .map(factory_core::quality::describe_measure)
                .unwrap_or_else(|| "no measure yet".to_string());
            out.push_str(&format!("  [{:<7}] {}  {measure}\n", s.status.as_str(), sc.id));
            if let Some(task) = scope.open_tasks.get(&format!("{}/{}", a.id, sc.id)) {
                out.push_str(&format!("            remediation task open: {task}\n"));
            }
            for reason in &s.reasons {
                out.push_str(&format!("            {reason}\n"));
            }
        }
    }
    if !r.tradeoffs.is_empty() {
        out.push_str("\ntrade-offs:\n");
        for t in &r.tradeoffs {
            let decision = t.tradeoff.decision.as_deref().map(|d| format!("  ({d})")).unwrap_or_default();
            out.push_str(&format!(
                "  {} <-> {}: {}{decision}\n",
                t.tradeoff.between[0], t.tradeoff.between[1], t.tradeoff.point
            ));
        }
    }
    out.trim_end().to_string()
}

fn quality_findings_text(findings: &[factory_core::quality::Finding]) -> String {
    if findings.is_empty() {
        return "no findings".to_string();
    }
    findings
        .iter()
        .map(|f| {
            let kind = serde_json::to_value(f.kind).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            format!("{kind:<30} {}  {}", f.subject, f.detail)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ============================================================= scenarios

async fn scenario_cmd(json: bool, client: &Client, cmd: ScenarioCmd) -> Result<()> {
    match cmd {
        ScenarioCmd::List { scope } => {
            let payload = client.send(Request::Scenarios { scope }).await?;
            print(&payload, json, |p| match p {
                Payload::Scenarios { report } => Some(scenarios_list_text(report)),
                _ => None,
            })
        }

        ScenarioCmd::Show { name, scope } => {
            let payload = client.send(Request::Scenarios { scope }).await?;
            let Payload::Scenarios { report } = &payload else {
                return Err(anyhow!("unexpected answer to scenarios"));
            };
            if !report.scenarios.iter().any(|s| s.scenario.name == name) {
                return Err(anyhow!("no such scenario: {name:?}"));
            }
            // `--json` prints the whole report, not just this one scenario:
            // a scenario's numbers (its delta, its forecast) only mean
            // something read next to `baseline`, which a lone
            // `ScenarioResult` would not carry.
            print(&payload, json, |p| match p {
                Payload::Scenarios { report } => report.scenarios.iter().find(|s| s.scenario.name == name).map(|s| scenario_detail_text(report, s)),
                _ => None,
            })
        }

        ScenarioCmd::Promote { name, scope, agent } => {
            let payload = client.send(Request::ScenarioPromote { scenario: name, scope, agent }).await?;
            print(&payload, json, |p| match p {
                Payload::ScenarioPromote { result } => Some(scenario_promote_text(result)),
                _ => None,
            })
        }
    }
}

fn signpost_state_str(state: scenario::SignpostState) -> &'static str {
    match state {
        scenario::SignpostState::Quiet => "quiet",
        scenario::SignpostState::Triggered => "TRIGGERED",
        scenario::SignpostState::NotYetActive => "not yet active",
        scenario::SignpostState::NoData => "no data",
    }
}

/// `p10=..w p50=..w p90=..w (N samples)`, `"never"` for a percentile that
/// never clears the backlog within the horizon, or the forecast's own
/// `reason` when there was nothing to sample from at all.
fn forecast_summary(f: &scenario::Forecast) -> String {
    match &f.reason {
        Some(reason) => format!("n/a ({reason})"),
        None => {
            let week = |w: Option<u32>| w.map(|w| format!("{w}w")).unwrap_or_else(|| "never".to_string());
            format!(
                "p10={} p50={} p90={}  ({} samples, seed {})",
                week(f.completion_week.p10),
                week(f.completion_week.p50),
                week(f.completion_week.p90),
                f.samples,
                f.seed
            )
        }
    }
}

fn policy_delta_line(d: &scenario::PolicyDelta) -> String {
    let mut out = format!(
        "{} newly open, {} newly stale, {} newly applicable (already covered), {} unchanged",
        d.newly_open.len(),
        d.newly_stale.len(),
        d.newly_applicable_but_covered.len(),
        d.unchanged,
    );
    if !d.missing_from_scenario.is_empty() {
        out.push_str(&format!(", {} missing from the scenario (!)", d.missing_from_scenario.len()));
    }
    out
}

/// `factory scenario [list] [--scope S] [--json]`: the baseline, one
/// summary line per scenario, every currently triggered signpost, then
/// findings.
fn scenarios_list_text(report: &ScenariosReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("BASELINE{}\n", report.scope.as_ref().map(|s| format!(" ({s})")).unwrap_or_default()));
    out.push_str(&format!("  forecast: {}\n", forecast_summary(&report.baseline.forecast)));
    for r in &report.baseline.policy {
        out.push_str(&format!(
            "  policy {:<12} {} satisfied, {} attested, {} stale, {} open, {} n/a  [{}]\n",
            r.framework,
            r.counts.satisfied,
            r.counts.attested,
            r.counts.stale,
            r.counts.open,
            r.counts.not_applicable,
            if r.compliant { "compliant" } else { "not compliant" },
        ));
    }

    if report.scenarios.is_empty() {
        out.push_str("\nno scenarios on disk\n");
    } else {
        out.push_str("\nSCENARIOS\n");
        for s in &report.scenarios {
            let triggered = s.signposts.iter().filter(|sp| sp.state == scenario::SignpostState::Triggered).count();
            out.push_str(&format!(
                "  {:<20} {:<40} backlog={:<5} {}{}\n",
                s.scenario.name,
                s.scenario.title,
                s.backlog.total,
                forecast_summary(&s.forecast),
                if triggered > 0 { format!("  [{triggered} signpost(s) triggered]") } else { String::new() },
            ));
        }
    }

    if !report.triggered.is_empty() {
        out.push_str("\nTRIGGERED SIGNPOSTS (observation only -- no automatic consequence)\n");
        for t in &report.triggered {
            out.push_str(&format!("  {:<20} {:<20} {}\n", t.scenario, t.metric, t.reason));
        }
    }

    if !report.findings.is_empty() {
        out.push_str("\nFINDINGS\n");
        for f in &report.findings {
            out.push_str(&format!("  {:?}  {}  {}\n", f.kind, f.subject, f.detail));
        }
    }
    if !report.policy_findings.is_empty() {
        out.push_str("\nPOLICY FINDINGS\n");
        for f in &report.policy_findings {
            out.push_str(&format!("  {:?}  {}  {}\n", f.kind, f.subject, f.detail));
        }
    }

    out.trim_end().to_string()
}

/// `factory scenario show <name> [--scope S] [--json]`: one scenario's
/// whole computed answer, laid out in the order the issue's own display
/// section lists it -- forecast, drivers, policy delta, goal scenarios,
/// signposts.
fn scenario_detail_text(report: &ScenariosReport, s: &ScenarioResult) -> String {
    let mut out = format!("{}  {}\n", s.scenario.name, s.scenario.title);
    if let Some(a) = &s.scenario.assumptions {
        out.push_str(&format!("  {}\n", a.trim()));
    }
    out.push_str(&format!("  kind: {}   horizon: {}\n", s.scenario.kind.join(", "), s.scenario.horizon));

    out.push_str("\nFORECAST\n");
    out.push_str(&format!(
        "  backlog: {} (newly-open controls: {}, open goal tasks: {})\n",
        s.backlog.total, s.backlog.newly_open_controls, s.backlog.open_goal_tasks
    ));
    out.push_str(&format!("  scenario: {}\n", forecast_summary(&s.forecast)));
    out.push_str(&format!("  baseline: {}\n", forecast_summary(&report.baseline.forecast)));

    out.push_str("\nDRIVERS\n");
    let mut ids: Vec<&String> = report.baseline.drivers.keys().chain(s.drivers.overridden.keys()).collect();
    ids.sort();
    ids.dedup();
    for id in ids {
        let base = report.baseline.drivers.get(id).map(|v| format!("{v:.3}")).unwrap_or_else(|| "--".to_string());
        let over = s.drivers.overridden.get(id).map(|v| format!("{v:.3}")).unwrap_or_else(|| "--".to_string());
        out.push_str(&format!("  {id:<20} baseline={base:<10} scenario={over:<10}\n"));
    }
    out.push_str("  outcomes:\n");
    for (id, after) in &s.drivers.outcomes_after {
        let before = s.drivers.outcomes_before.get(id).copied().unwrap_or(0.0);
        out.push_str(&format!("    {id:<24} {before:.3} -> {after:.3}\n"));
    }
    if !s.drivers.tornado.is_empty() {
        out.push_str("  tornado:\n");
        for bar in &s.drivers.tornado {
            out.push_str(&format!(
                "    {:<20} {:.3} .. {:.3}  (span {:.3})\n",
                bar.driver, bar.low_outcome, bar.high_outcome, bar.span
            ));
        }
    }

    if !s.policy.is_empty() || s.policy_subtree.unchanged > 0 || !s.policy_subtree.newly_open.is_empty() {
        out.push_str("\nPOLICY DELTA\n");
        out.push_str(&format!("  subtree: {}\n", policy_delta_line(&s.policy_subtree)));
        for row in &s.policy {
            out.push_str(&format!("  {:<20} {}\n", row.scope, policy_delta_line(&row.delta)));
        }
    }

    if !s.goals.is_empty() {
        out.push_str("\nGOAL SCENARIOS\n");
        for g in &s.goals {
            let p = match g.probability.probability {
                Some(p) => format!("p={p:.2}"),
                None => "p=n/a".to_string(),
            };
            let target = g.target.map(|t| format!("{t}")).unwrap_or_else(|| "--".to_string());
            let by = g.by.map(|b| b.to_string()).unwrap_or_else(|| "--".to_string());
            let reason = g.probability.reason.as_deref().map(|r| format!("  ({r})")).unwrap_or_default();
            out.push_str(&format!("  {:<20} target={target} by={by}  {p}{reason}\n", g.kr.to_string()));
        }
    }

    if !s.signposts.is_empty() {
        out.push_str("\nSIGNPOSTS\n");
        for (status, def) in s.signposts.iter().zip(&s.scenario.signposts) {
            out.push_str(&format!("  {:<20} [{}]  {}\n", def.metric, signpost_state_str(status.state), status.reason));
        }
    }

    if !s.findings.is_empty() {
        out.push_str("\nFINDINGS\n");
        for f in &s.findings {
            out.push_str(&format!("  {:?}  {}\n", f.kind, f.detail));
        }
    }

    out.trim_end().to_string()
}

fn scenario_promote_text(r: &ScenarioPromoteResult) -> String {
    let mut out = format!("scenario {} -> scope {}\n", r.scenario, r.scope);
    if r.created.is_empty() {
        out.push_str("  created: none\n");
    } else {
        out.push_str("  created:\n");
        for c in &r.created {
            out.push_str(&format!("    {}  {}  \"{}\"\n", c.control, c.task.id, c.task.title));
        }
    }
    if !r.skipped.is_empty() {
        out.push_str("  skipped (already an open task for it):\n");
        for sk in &r.skipped {
            out.push_str(&format!("    {}  existing task {}\n", sk.control, sk.existing_task));
        }
    }
    out.trim_end().to_string()
}

/// `--window 7d|30d`, spelled the way the wire spells it.
fn parse_window(text: &str) -> Result<HealthWindow> {
    serde_json::from_value(serde_json::Value::String(text.to_string()))
        .map_err(|_| anyhow!("--window takes 7d or 30d, not {text:?}"))
}

async fn stats_cmd(json: bool, client: &Client, cmd: StatsCmd) -> Result<()> {
    let (scope, window, attention_only) = match cmd {
        StatsCmd::Summary { scope, window } => (scope, window, false),
        StatsCmd::Attention { scope } => (scope, None, true),
    };
    let payload = client
        .send(Request::Operations { scope, window: window.unwrap_or_default(), detail: false })
        .await?;
    print(&payload, json, |p| match p {
        Payload::Operations { report } if attention_only => Some(attention_text(report)),
        Payload::Operations { report } => Some(stats_text(report)),
        _ => None,
    })
}

/// How many attention rows the summary shows before pointing at
/// `factory stats attention` for the rest.
const SUMMARY_ATTENTION_ROWS: usize = 5;

fn severity_str(s: ops::Severity) -> &'static str {
    match s {
        ops::Severity::High => "high",
        ops::Severity::Medium => "medium",
        ops::Severity::Low => "low",
    }
}

fn action_str(a: ops::Action) -> &'static str {
    match a {
        ops::Action::RunAgain => "run again",
        ops::Action::Cancel => "cancel",
        ops::Action::Answer => "answer",
        ops::Action::RunNow => "run now",
        ops::Action::SkipNext => "skip next",
        ops::Action::PauseSchedule => "pause schedule",
        ops::Action::ResumeSchedule => "resume schedule",
        ops::Action::Approve => "approve",
        ops::Action::Reject => "reject",
        ops::Action::AcceptRework => "accept rework",
    }
}

/// One exception as a line, then its reason and actions beneath it.
fn exception_text(e: &ops::Exception) -> String {
    let what = e
        .title
        .clone()
        .or_else(|| e.agent.clone())
        .unwrap_or_else(|| "-".into());
    let mut flags = Vec::new();
    if e.suspicion {
        flags.push("suspicion, not a status".to_string());
    }
    if e.observation {
        flags.push("observation".to_string());
    }
    if e.answered_at.is_some() {
        flags.push("answered, waiting for the agent".to_string());
    }
    if !e.also.is_empty() {
        flags.push(format!("also {}", e.also.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")));
    }
    let mut out = format!(
        "  {:<6} {:<18} {:<14} {:<32} {:>8}{}\n      {}\n",
        severity_str(e.severity),
        e.kind.as_str(),
        e.scope.as_deref().unwrap_or("-"),
        what,
        duration(e.age_s as u64),
        if flags.is_empty() { String::new() } else { format!("  [{}]", flags.join("; ")) },
        e.reason,
    );
    let mut ids = Vec::new();
    if let Some(run) = &e.run_id {
        ids.push(format!("run {run}"));
    } else if let Some(task) = &e.task_id {
        ids.push(format!("task {task}"));
    }
    if !e.actions.is_empty() {
        ids.push(format!("can: {}", e.actions.iter().map(|a| action_str(*a)).collect::<Vec<_>>().join(", ")));
    }
    if !ids.is_empty() {
        out.push_str(&format!("      {}\n", ids.join("  ")));
    }
    if let (Some(choice), Some(task)) = (e.choice(), &e.task_id) {
        for line in choice.numbered().lines() {
            out.push_str(&format!("      {line}\n"));
        }
        let example = if choice.multi { "1,2" } else { "1" };
        out.push_str(&format!("      pick {}: factory task answer {task} --pick {example}\n", choice.rule()));
    }
    out
}

/// `factory stats attention`: every exception, as the report sorted them.
fn attention_text(report: &OperationsReport) -> String {
    if report.attention.is_empty() {
        return "Nothing needs you.".into();
    }
    let mut out = format!("NEEDS ATTENTION  {}\n", report.attention.len());
    for e in &report.attention {
        out.push_str(&exception_text(e));
    }
    out.trim_end().to_string()
}

/// A figure, or why there is none. `fmt` formats a present value.
fn figure(f: &ops::Figure, fmt: impl Fn(f64) -> String) -> String {
    match f.value {
        Some(v) => fmt(v),
        None => format!("-- ({})", f.reason.as_deref().unwrap_or("no data")),
    }
}

fn secs(v: f64) -> String {
    duration(v.round() as u64)
}

fn pct(v: f64) -> String {
    format!("{:.0}%", v * 100.0)
}

/// What permanent agents did in their own conversations (#476), and that none of
/// it is in the figures above it.
fn direct_text(d: &factory_core::direct_figures::DirectFigures, days: i64) -> String {
    let mut out = format!("\nDIRECT WORK  last {days}d, permanent agents' own tasks; in no figure above\n");
    if d.is_empty() {
        out.push_str("  none, and nobody was seen working without a task\n");
        return out;
    }
    let row = |name: &str, text: String| format!("  {name:<20} {text}\n");
    let waiting = if d.waiting > 0 { format!(" ({} waiting for an answer)", d.waiting) } else { String::new() };
    out.push_str(&row("open now", format!("{}{waiting}", d.open)));
    let ended = [(d.done, "done"), (d.failed, "failed"), (d.cancelled, "cancelled"), (d.no_result, "closed without a result")];
    let ended: Vec<String> = ended.iter().filter(|(n, _)| *n > 0).map(|(n, how)| format!("{n} {how}")).collect();
    out.push_str(&row("ended", if ended.is_empty() { "none".into() } else { ended.join(", ") }));
    out.push_str(&row("waited for an answer", secs(d.waited_seconds as f64)));
    let worked = (d.tracked_seconds + d.untracked_seconds) as f64;
    out.push_str(&row(
        "working time",
        d.tracked_share().map(|share| format!("{}, {} of it as tasks", secs(worked), pct(share))).unwrap_or_else(|| "none seen".into()),
    ));
    out.push_str(&row(
        "estimate accuracy",
        d.accuracy().map(|a| format!("{} ({} of {} within range)", pct(a), d.within_estimate, d.estimated)).unwrap_or_else(|| "--".into()),
    ));
    out
}

/// `factory stats` / `factory stats summary`.
fn stats_text(report: &OperationsReport) -> String {
    let mut out = format!(
        "OPERATIONS  {}  as of {}\n\n",
        report.scope.as_deref().unwrap_or("every scope"),
        report.generated_at.format("%Y-%m-%d %H:%M UTC")
    );

    if report.attention.is_empty() {
        out.push_str("NEEDS ATTENTION  none -- nothing needs you\n");
    } else {
        out.push_str(&format!("NEEDS ATTENTION  {}\n", report.attention.len()));
        for e in report.attention.iter().take(SUMMARY_ATTENTION_ROWS) {
            out.push_str(&exception_text(e));
        }
        if report.attention.len() > SUMMARY_ATTENTION_ROWS {
            out.push_str(&format!(
                "  ... and {} more: factory stats attention\n",
                report.attention.len() - SUMMARY_ATTENTION_ROWS
            ));
        }
    }

    out.push_str("\nFLOW NOW\n");
    if report.flow.is_empty() {
        out.push_str("  nothing in flight, queued or retrying\n");
    } else {
        out.push_str(&format!(
            "  {:<14} {:>6} {:>6} {:>7} {:>7} {:>8}  {:<22} {}\n",
            "scope", "queued", "disp.", "running", "blocked", "retrying", "wait p50 / p95", "sessions"
        ));
        for f in &report.flow {
            out.push_str(&format!(
                "  {:<14} {:>6} {:>6} {:>7} {:>7} {:>8}  {:<22} {}\n",
                f.scope,
                f.wip.queued,
                f.wip.dispatching,
                f.wip.running,
                f.wip.blocked,
                f.retrying,
                format!(
                    "{} / {}",
                    f.wait_p50.value.map(secs).unwrap_or_else(|| "--".into()),
                    f.wait_p95.value.map(secs).unwrap_or_else(|| "--".into())
                ),
                match f.sessions_max {
                    Some(max) => format!("{} of {max}", f.sessions_in_use),
                    None => format!("{} (no limit declared)", f.sessions_in_use),
                },
            ));
        }
    }

    out.push_str("\nAGING WIP  oldest first\n");
    if report.aging.items.is_empty() {
        out.push_str("  nothing in progress\n");
    }
    for item in &report.aging.items {
        let pace = match (item.pace, item.basis) {
            (Some(p), basis) => format!(
                "{} ({})",
                serde_json::to_value(p).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default(),
                match basis {
                    ops::PaceBasis::Estimate => "vs its estimate",
                    ops::PaceBasis::Task => "vs this task",
                    _ => "vs its agent",
                }
            ),
            (None, ops::PaceBasis::NotPaced) => "not paced yet".into(),
            (None, _) => "not enough history".into(),
        };
        let stage = serde_json::to_value(item.stage).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        out.push_str(&format!(
            "  {:<14} {:<32} {:<11} {:>8}  {}\n",
            item.scope,
            item.title,
            stage,
            secs(item.age_s),
            pace
        ));
    }

    let h = &report.health;
    let days = h.window.days();
    out.push_str(&format!("\nHEALTH  last {days}d  (the {days}d before it)\n"));
    let row = |name: &str, now: String, before: String| format!("  {name:<20} {now:<36} ({before})\n");
    // The window before only needs its number: why the current one has
    // none is said once, beside it.
    let was = |f: &ops::Figure, fmt: &dyn Fn(f64) -> String| f.value.map(fmt).unwrap_or_else(|| "--".into());
    let (c, p) = (&h.current, &h.previous);
    out.push_str(&row("finished", c.finished.to_string(), p.finished.to_string()));
    out.push_str(&row("throughput / day", figure(&c.throughput_day, |v| format!("{v:.1}")), was(&p.throughput_day, &|v| format!("{v:.1}"))));
    out.push_str(&row("cycle time p50", figure(&c.cycle_p50, secs), was(&p.cycle_p50, &secs)));
    out.push_str(&row("cycle time p85", figure(&c.cycle_p85, secs), was(&p.cycle_p85, &secs)));
    out.push_str(&row("first-pass yield", figure(&c.first_pass_yield, pct), was(&p.first_pass_yield, &pct)));
    out.push_str(&row("rework rate", figure(&c.rework_rate, pct), was(&p.rework_rate, &pct)));
    out.push_str(&row("scrap rate", figure(&c.scrap_rate, pct), was(&p.scrap_rate, &pct)));
    out.push_str(&row("fail rate", figure(&c.fail_rate, pct), was(&p.fail_rate, &pct)));
    out.push_str(&row("time to recover p50", figure(&c.recover_p50, secs), was(&p.recover_p50, &secs)));
    out.push_str(&row("queue wait p95", figure(&c.queue_wait_p95, secs), was(&p.queue_wait_p95, &secs)));
    out.push_str(&row(
        "interventions / 100",
        figure(&c.interventions_per_100, |v| format!("{v:.1} ({} in all)", c.interventions)),
        was(&p.interventions_per_100, &|v| format!("{v:.1}")),
    ));
    if !c.fail_by_kind.is_empty() || c.unclassified > 0 {
        let mut kinds: Vec<String> = c
            .fail_by_kind
            .iter()
            .map(|(k, n)| format!("{} {n}", serde_json::to_value(k).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()))
            .collect();
        if c.unclassified > 0 {
            kinds.push(format!("unclassified {}", c.unclassified));
        }
        out.push_str(&format!("  scrapped by why      {}\n", kinds.join(", ")));
    }

    out.push_str(&direct_text(&report.direct, days));

    if !report.schedules.is_empty() {
        out.push_str("\nSCHEDULES\n");
        for row in &report.schedules {
            let state = serde_json::to_value(row.state).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            out.push_str(&format!(
                "  {:<14} {:<32} {:<8} {} ({})  next {}{}\n",
                row.scope,
                row.title,
                state,
                row.schedule,
                row.timezone.as_deref().unwrap_or("UTC"),
                row.next_run_at.map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_else(|| "--".into()),
                if row.skipped > 0 { format!("  ({} slot(s) passed over)", row.skipped) } else { String::new() },
            ));
        }
    }

    match report.recorded_since {
        Some(since) => out.push_str(&format!(
            "\nqueue waits, slots and fail kinds are on record from {}\n",
            since.format("%Y-%m-%d")
        )),
        None => out.push_str("\nno run records queue waits, slots or fail kinds yet\n"),
    }
    out.trim_end().to_string()
}

async fn bench_cmd(json: bool, client: &Client, cmd: BenchCmd) -> Result<()> {
    match cmd {
        BenchCmd::Run { dataset, agents, attempts, concurrency, cases, note } => {
            let payload = client
                .send(Request::BenchRunStart {
                    dataset,
                    agents,
                    attempts: Some(attempts),
                    concurrency: Some(concurrency),
                    cases: if cases.is_empty() { None } else { Some(cases) },
                    note,
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::BenchRun { run, results } => Some(bench_run_detail(run, results)),
                _ => None,
            })
        }
        BenchCmd::Runs { dataset } => {
            let payload = client.send(Request::BenchRuns { dataset }).await?;
            print(&payload, json, |p| match p {
                Payload::BenchRuns { runs } => Some(if runs.is_empty() {
                    "no bench runs".to_string()
                } else {
                    runs.iter().map(bench_run_line).collect::<Vec<_>>().join("\n")
                }),
                _ => None,
            })
        }
        BenchCmd::Show { id } => {
            let payload = client.send(Request::BenchRunGet { id }).await?;
            print(&payload, json, |p| match p {
                Payload::BenchRun { run, results } => Some(bench_run_detail(run, results)),
                _ => None,
            })
        }
        BenchCmd::Cancel { id, agent } => {
            let payload = client.send(Request::BenchRunCancel { id, agent }).await?;
            print(&payload, json, |p| match p {
                Payload::BenchRun { run, results } => Some(bench_run_detail(run, results)),
                _ => None,
            })
        }
        BenchCmd::Clean { ids, agent } => {
            // `#387`: freeing more than one old run's worktrees used to be
            // one invocation per id; this is still one `BenchRunClean`
            // request per id -- no wire change -- but one command, and a
            // refused id (still running, unknown) is reported and skipped
            // rather than aborting the rest.
            let mut failed = Vec::new();
            for id in ids {
                let request = Request::BenchRunClean { id: id.clone(), agent: agent.clone() };
                match client.send(request).await {
                    Ok(payload) => print(&payload, json, |p| match p {
                        Payload::BenchRun { run, .. } => Some(bench_clean_text(run, agent.as_deref())),
                        _ => None,
                    })?,
                    Err(e) => {
                        eprintln!("{id}: {e}");
                        failed.push(id);
                    }
                }
            }
            if failed.is_empty() {
                Ok(())
            } else {
                bail!("could not clean: {}", failed.join(", "))
            }
        }
    }
}

/// What a clean removed, and which agents it left alone because they are
/// still going.
fn bench_clean_text(run: &BenchRun, agent: Option<&str>) -> String {
    let (going, finished): (Vec<String>, Vec<String>) = run
        .agents()
        .into_iter()
        .filter(|name| agent.is_none_or(|only| only == name))
        .partition(|name| run.is_going(name));
    // No number: the answer does not say how many were still there.
    let mut out = format!("cleaned the worktrees of {} in {}", finished.join(", "), run.version());
    if !going.is_empty() {
        out.push_str(&format!("; {} still going, left alone", going.join(", ")));
    }
    out
}

/// The first eight characters of a run id, the way `bench runs` lists it.
fn short_id(id: &str) -> &str {
    &id[..8.min(id.len())]
}

fn knowledge_write_text(p: &Payload) -> Option<String> {
    match p {
        Payload::KnowledgeWrite { copied, skipped_existing, skipped_hidden, refused, truncated } => {
            let mut out = format!(
                "{} copied, {} skipped (existing), {} skipped (hidden), {} refused",
                copied.len(),
                skipped_existing.len(),
                skipped_hidden.len(),
                refused.len(),
            );
            if *truncated {
                out.push_str(" -- truncated: stopped past the 10,000-file cap");
            }
            out.push('\n');
            for path in copied {
                out.push_str(&format!("  copied    {path}\n"));
            }
            for path in skipped_existing {
                out.push_str(&format!("  existing  {path}\n"));
            }
            for r in refused {
                match &r.path {
                    Some(path) => out.push_str(&format!("  refused   {path} -- {}\n", r.reason)),
                    None => out.push_str(&format!("  refused   {}\n", r.reason)),
                }
            }
            Some(out.trim_end().to_string())
        }
        _ => None,
    }
}

fn bench_run_line(r: &BenchRun) -> String {
    let counted = || r.attempts.iter().filter(|a| a.left_out.is_none());
    format!(
        "{}  {}  agents={}  {:<9} {}/{} settled",
        short_id(&r.id),
        r.version(),
        r.agents().join(","),
        r.status.as_str(),
        counted().filter(|a| a.verdict.is_some()).count(),
        counted().count(),
    )
}

fn bench_run_detail(r: &BenchRun, results: &[BenchResult]) -> String {
    let counted: Vec<&BenchAttempt> = r.attempts.iter().filter(|a| a.left_out.is_none()).collect();
    let settled = counted.iter().filter(|a| a.verdict.is_some()).count();
    let mut out = format!(
        "{}\n  dataset    {}\n  agents     {}\n  status     {}\n  progress   {settled}/{} settled\n  started    {}\n",
        r.id,
        r.version(),
        r.agents().join(", "),
        r.status.as_str(),
        counted.len(),
        r.started_at.to_rfc3339(),
    );
    if let Some(ended) = r.ended_at {
        out.push_str(&format!("  ended      {}\n", ended.to_rfc3339()));
    }
    if !r.merged_from.is_empty() {
        out.push_str(&format!("  merged     from {}\n", r.merged_from.join(", ")));
    }
    for note in &r.notes {
        out.push_str(&format!("  note       {}\n", note.text));
    }
    out.push_str("\nRESULTS\n");
    for res in results {
        out.push_str(&format!(
            "  {:<40} attempts={:<3} pass={:<3} fail={:<3} unverified={:<3} skipped={:<3} cancelled={:<3} error={:<3} resolve_rate={} mean_wall_clock={} cost=not recorded{}\n",
            res.label,
            res.attempts,
            res.pass,
            res.fail,
            res.unverified,
            res.skipped,
            res.cancelled,
            res.error,
            res.resolve_rate.map(|r| format!("{r:.3}")).unwrap_or_else(|| "n/a".into()),
            res.mean_wall_clock_seconds.map(|s| format!("{s:.0}s")).unwrap_or_else(|| "n/a".into()),
            match res.going {
                0 => String::new(),
                n => format!(" going={n}"),
            },
        ));
        if let Some(note) = &res.note {
            out.push_str(&format!("      {note}\n"));
        }
    }
    out.push_str("\nADDED\n");
    for a in &r.additions {
        out.push_str(&format!(
            "  {}  {:<9} {}  attempts={} concurrency={}{}\n",
            a.started_at.format("%Y-%m-%d %H:%M UTC"),
            a.status.as_str(),
            a.agents.join(", "),
            a.attempts_per_case,
            a.concurrency,
            a.note.as_deref().map(|n| format!("  {n}")).unwrap_or_default(),
        ));
    }
    let attempt_lines = |out: &mut String, a: &BenchAttempt| {
        out.push_str(&format!(
            "  {:<24} {:<12} #{:<2} {:<10} {}\n",
            a.case_id,
            a.agent,
            a.attempt,
            a.verdict.map(verdict_str).unwrap_or("pending"),
            a.task_id.as_deref().unwrap_or("--"),
        ));
        if let Some(why) = &a.left_out {
            out.push_str(&format!("      {}\n", why.describe()));
        }
        if a.reported.as_deref() == Some("blocked") {
            out.push_str("      judged on a blocked report\n");
        }
        if let Some(reason) = &a.reason {
            out.push_str(&format!("      {reason}\n"));
        }
    };
    out.push_str("\nATTEMPTS\n");
    for a in &counted {
        attempt_lines(&mut out, a);
    }
    if counted.len() < r.attempts.len() {
        out.push_str("\nNOT IN THE RESULTS\n");
        for a in r.attempts.iter().filter(|a| a.left_out.is_some()) {
            attempt_lines(&mut out, a);
        }
    }
    out.trim_end().to_string()
}

fn verdict_str(v: Verdict) -> &'static str {
    v.as_str()
}

/// One agent as `agents:` declares it. YAML reads JSON too. An unknown field
/// is refused here; everything else the daemon checks.
fn agent_declaration(file: &std::path::Path) -> Result<factory_core::config::ScopeAgent> {
    serde_yaml_ng::from_str(&read_file_or_stdin(file)?)
        .map_err(|e| anyhow!("{} is not one agent declaration: {e}", file.display()))
}

async fn login_cmd(json: bool, client: &Client, cmd: LoginCmd) -> Result<()> {
    let request = match cmd {
        LoginCmd::Status => Request::LoginStatus,
        LoginCmd::LogoutEverywhere => Request::LogoutEverywhere,
        LoginCmd::SetPassword => {
            if let client::Endpoint::Http(url) = &client.endpoint {
                bail!(
                    "the password is set over the control socket, on the machine that runs Factory, not over {url}: \
                     leave out --url and FACTORY_URL"
                );
            }
            // Asked first, so nobody types a password for a daemon that is not
            // there or that will not take it from them.
            let Payload::Login { login } = client.send(Request::LoginStatus).await? else {
                bail!("the daemon does not know about logins; it is older than this command");
            };
            if login.password_set {
                eprintln!("This replaces the password and logs every browser out.");
            }
            Request::LoginSetPassword { password: ask_new_password(|prompt| Ok(rpassword::prompt_password(prompt)?))? }
        }
    };
    let payload = client.send(request).await?;
    print(&payload, json, |p| match p {
        Payload::Login { login } => Some(login_text(login)),
        _ => None,
    })
}

/// A new password, asked for twice. `ask` shows a prompt and reads one line
/// without echo.
fn ask_new_password(mut ask: impl FnMut(&str) -> Result<String>) -> Result<Password> {
    let password = Password::new(ask(&format!("New password (at least {} characters): ", Password::MIN_CHARS))?);
    if let Some(why) = password.refusal() {
        bail!("{why}; nothing was changed");
    }
    if Password::new(ask("The same again: ")?) != password {
        bail!("the two are not the same; nothing was changed");
    }
    Ok(password)
}

fn login_text(login: &factory_core::protocol::LoginReport) -> String {
    if let Some(why) = &login.unreadable {
        return format!("nobody can log in: {why}\nset a new password: factory login set-password");
    }
    if !login.password_set {
        return "no password is set: on a loopback address the web interface lets in whoever uses this machine, on any other no browser\nset one: factory login set-password".into();
    }
    let since = login.password_changed_at.map(|at| format!(" since {}", at.format("%Y-%m-%d %H:%M UTC"))).unwrap_or_default();
    format!("a password is set{since}\nopen logins: {}", login.sessions)
}

async fn agent_cmd(json: bool, client: &Client, cmd: AgentCmd) -> Result<()> {
    match cmd {
        AgentCmd::Start { scope, name, instance } => {
            let payload = client.send(start_request(scope, name, instance)?).await?;
            print(&payload, json, |p| match p {
                Payload::Agent { agent } => Some(agent_line(agent)),
                _ => None,
            })
        }
        AgentCmd::Attach { id, print: only_print } => {
            let payload = client.send(Request::AgentAttach { id }).await?;
            let Payload::Attach { attach } = &payload else {
                return print(&payload, json, |_| None);
            };
            if !attach_runs_here(&client.endpoint, json, only_print) {
                if !json && matches!(client.endpoint, client::Endpoint::Http(_)) {
                    eprintln!("(over --url: run this where the daemon's herdr is)");
                }
                return print(&payload, json, |_| Some(attach.command.clone()));
            }
            let (program, args) = attach
                .argv
                .split_first()
                .ok_or_else(|| anyhow!("{} has an empty attach command", attach.id))?;
            use std::os::unix::process::CommandExt;
            // Only returns if it could not be run at all.
            let error = std::process::Command::new(program).args(args).exec();
            Err(anyhow!("could not run `{}`: {error}", attach.command))
        }
        AgentCmd::Stop { id } => {
            let payload = client.send(Request::AgentStop { id }).await?;
            print(&payload, json, |p| match p {
                Payload::Agent { agent } => Some(agent_line(agent)),
                _ => None,
            })
        }
        AgentCmd::Restart { id, fresh } => {
            let payload = client.send(Request::AgentRestart { id, fresh }).await?;
            print(&payload, json, |p| match p {
                Payload::Restarted { restart } => Some(restart.summary()),
                _ => None,
            })
        }
        AgentCmd::Scale { scope, name, instances: count } => {
            let (instances, by) = scale_count(&count)?;
            let payload = client.send(Request::AgentScale { scope, name, instances, by }).await?;
            print(&payload, json, |p| match p {
                Payload::Scaled { scale } => Some(scale.summary()),
                _ => None,
            })
        }
        AgentCmd::MaxSessions { scope, name, max_sessions } => {
            let payload = client.send(Request::AgentMaxSessions { scope, name, max_sessions }).await?;
            print(&payload, json, |p| match p {
                Payload::MaxSessions { limit } => Some(limit.summary()),
                _ => None,
            })
        }
        AgentCmd::Configure { scope, file } => {
            let agent = agent_declaration(&file)?;
            let done = format!("{} is declared in {scope}", agent.name());
            let payload = client.send(Request::AgentConfigure { scope, agent }).await?;
            print(&payload, json, |p| match p {
                Payload::Ok => Some(done.clone()),
                _ => None,
            })
        }
        AgentCmd::Rename { scope, from, to } => {
            let payload = client.send(Request::AgentRename { scope, from, to }).await?;
            print(&payload, json, |p| match p {
                Payload::Renamed { rename } => Some(rename.summary()),
                _ => None,
            })
        }
        AgentCmd::Role { id, role } => {
            let payload = client.send(Request::AgentRole { id, role }).await?;
            print(&payload, json, |p| match p {
                Payload::Agent { agent } => Some(format!(
                    "{}  {}{}",
                    agent.id,
                    agent.role,
                    if agent.assigned_role.is_some() {
                        " (given)"
                    } else {
                        " (from the config)"
                    }
                )),
                _ => None,
            })
        }
        AgentCmd::Harness { id, harness, model, config: _, force } => {
            let choice = harness.map(|harness| factory_core::agent::HarnessChoice { harness, model });
            let payload = client.send(Request::AgentHarness { id, choice, force }).await?;
            print(&payload, json, |p| match p {
                Payload::HarnessChosen { chosen } => Some(chosen.summary()),
                _ => None,
            })
        }
        AgentCmd::Models { harness } => {
            let payload = client.send(Request::HarnessModels { harness }).await?;
            print(&payload, json, |p| match p {
                Payload::HarnessModels { models } => {
                    let mut lines = models.models.clone();
                    lines.extend(models.note.iter().map(|note| format!("({note})")));
                    Some(lines.join("\n"))
                }
                _ => None,
            })
        }
        AgentCmd::Output { id, lines } => {
            let payload = client
                .send(Request::AgentOutput {
                    id,
                    lines: Some(lines),
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Text { text } => Some(if text.trim().is_empty() {
                    "(nothing on its terminal)".into()
                } else {
                    text.clone()
                }),
                _ => None,
            })
        }
        AgentCmd::Input { id, text, keys } => {
            if text.is_none() && keys.is_empty() {
                return Err(anyhow!("nothing to send; pass --text or --key"));
            }
            client.send(Request::AgentInput { id, text, keys }).await?;
            println!("sent");
            Ok(())
        }
    }
}

/// `start <scope> <name> [--instance n]`, or `start <id>` for the one
/// instance an id names (`demo/watcher` is instance 1). The id is taken apart
/// the way the daemon writes it -- a name holds neither `/` nor `#`.
fn start_request(scope: String, name: Option<String>, instance: Option<u32>) -> Result<Request> {
    if instance == Some(0) {
        return Err(anyhow!("instances are counted from 1"));
    }
    if let Some(name) = name {
        return Ok(Request::AgentStart { scope, name, instance });
    }
    if instance.is_some() {
        return Err(anyhow!("give the instance in the id ('{scope}#2') or as --instance with <scope> <name>, not both"));
    }
    let (scope, name, instance) = factory_core::agent::AgentSession::split_id(&scope).ok_or_else(|| {
        anyhow!("start takes <scope> <name> for every instance, or one instance's id: <scope>/<name>[#n], not {scope:?}")
    })?;
    Ok(Request::AgentStart { scope, name, instance: Some(instance) })
}

/// Whether `factory agent attach` runs the attach command itself: only
/// against a local socket, where the daemon's herdr is this machine's, and
/// never when the answer was asked for as data.
fn attach_runs_here(endpoint: &client::Endpoint, json: bool, only_print: bool) -> bool {
    matches!(endpoint, client::Endpoint::Socket(_)) && !json && !only_print
}

/// `3h 2m`, `45s`, `2d 4h`: how long something has been up.
fn uptime(since: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> String {
    let secs = (now - since).num_seconds().max(0);
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        s => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

/// One standing agent's instances for `factory agents` (`#330`): a line per
/// instance with its id, state and uptime, then the command that attaches to
/// it and the runtime's own line underneath as the fallback.
fn instance_lines(a: &factory_core::protocol::AgentView, now: chrono::DateTime<chrono::Utc>) -> String {
    let mut out = String::new();
    for i in &a.instances {
        let mut state = i.state.clone();
        if let Some(by) = &i.stopped_by {
            state.push_str(&format!(" by {by}"));
            if let Some(at) = i.stopped_at {
                state.push_str(&format!(" {} ago", uptime(at, now)));
            }
        }
        if let Some(started) = i.started_at {
            state.push_str(&format!(" · up {}", uptime(started, now)));
        }
        if let Some(activity) = &i.activity {
            state.push_str(&format!(" · {activity}"));
        }
        if i.harness_chosen {
            let on = factory_core::agent::harness_words(&i.harness, i.model.as_deref());
            state.push_str(&format!(" · {on}, chosen for it"));
        }
        if i.surplus {
            state.push_str(" (draining: stops once idle)");
        }
        out.push_str(&format!("      #{:<3} {:<28} {state}\n", i.instance, i.id));
        if let Some(seen) = &i.attended {
            out.push_str(&format!("           seen:    {seen}\n"));
        }
        if let Some(cmd) = &i.connect {
            out.push_str(&format!("           connect: {cmd}\n"));
        }
        if let Some(cmd) = &i.attach {
            out.push_str(&format!("           herdr:   {cmd}\n"));
        }
        if let Some(err) = &i.error {
            out.push_str(&format!("           error:   {err}\n"));
        }
    }
    out
}

/// `3` is a count, `+1` and `-1` move it: `(instances, by)`, one of them set.
fn scale_count(text: &str) -> Result<(Option<u32>, Option<i64>)> {
    let text = text.trim();
    let bad = || anyhow!("instances is a count (3) or a change to it (+1, -1), not {text:?}");
    if let Some(delta) = text.strip_prefix('+') {
        return Ok((None, Some(delta.parse::<i64>().map_err(|_| bad())?)));
    }
    if text.starts_with('-') {
        return Ok((None, Some(text.parse::<i64>().map_err(|_| bad())?)));
    }
    Ok((Some(text.parse::<u32>().map_err(|_| bad())?), None))
}

fn agent_line(a: &factory_core::agent::AgentSession) -> String {
    let mut s = format!(
        "{}  {:<9} {} on {}",
        a.id,
        a.state.as_str(),
        a.agent,
        a.runtime
    );
    if let Some(cmd) = &a.attach {
        s.push_str(&format!("\n  attach: {cmd}"));
    }
    if let Some(err) = &a.error {
        s.push_str(&format!("\n  error:  {err}"));
    }
    s
}

async fn run_cmd(json: bool, client: &Client, cmd: RunCmd) -> Result<()> {
    match cmd {
        RunCmd::List { task_id, limit } => {
            let payload = client
                .send(Request::RunList {
                    task_id: need_id(task_id)?,
                    limit: Some(limit),
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Runs { runs } => Some(if runs.is_empty() {
                    "no runs yet".into()
                } else {
                    runs.iter().map(run_line).collect::<Vec<_>>().join("\n")
                }),
                _ => None,
            })
        }
        RunCmd::Show { id } => {
            let payload = client.send(Request::RunGet { id }).await?;
            print(&payload, json, |p| match p {
                Payload::Run { run } => Some(run_detail(run)),
                _ => None,
            })
        }
        RunCmd::Attestations { id } => {
            let payload = client.send(Request::RunAttestations { id }).await?;
            print(&payload, json, |p| match p {
                Payload::Attestations { attestations } => Some(attestations_text(attestations)),
                _ => None,
            })
        }
        RunCmd::Provenance { id } => {
            let payload = client.send(Request::RunProvenance { id }).await?;
            print(&payload, json, |p| match p {
                Payload::RunProvenance { records } => Some(if records.is_empty() {
                    "no published artifact provenance".into()
                } else {
                    records.iter().map(|r| format!("{}  sha256:{}  {} bytes", r.artifact.name, r.artifact.sha256, r.artifact.size_bytes)).collect::<Vec<_>>().join("\n")
                }),
                _ => None,
            })
        }
        RunCmd::Approve { id, reason } => {
            let payload = client
                .send(Request::RunApprove {
                    id: id.clone(),
                    reason,
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Run { run } => Some(format!("approved {id}: {}", run.status.as_str())),
                _ => None,
            })
        }
        RunCmd::Reject { id, reason } => {
            let payload = client
                .send(Request::RunReject {
                    id: id.clone(),
                    reason,
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Run { run } => Some(format!("rejected {id}: {}", run.status.as_str())),
                _ => None,
            })
        }
        RunCmd::Rework { id } => {
            let payload = client.send(Request::RunRework { id: id.clone() }).await?;
            print(&payload, json, |p| match p {
                Payload::Run { run } => {
                    Some(format!("accepted rework for {id}: {}", run.status.as_str()))
                }
                _ => None,
            })
        }
        RunCmd::Usage { id } => {
            let payload = client.send(Request::RunUsage { id }).await?;
            print(&payload, json, |p| match p {
                Payload::UsageSnapshots { snapshots } => Some(snapshots_text(snapshots)),
                _ => None,
            })
        }
        RunCmd::Log { id, limit } => {
            let payload = client
                .send(Request::RunEntries {
                    id,
                    limit: Some(limit),
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Entries { entries } => Some(entries_text(entries)),
                _ => None,
            })
        }
        RunCmd::Answer { id, text, reason } => {
            let payload = client.send(Request::RunAnswer { id: id.clone(), text, reason }).await?;
            print(&payload, json, |p| match p {
                Payload::Ok => Some(format!("answered {id}")),
                _ => None,
            })
        }

        RunCmd::Output { id, lines } => {
            let payload = client
                .send(Request::RunOutput {
                    id,
                    lines: Some(lines),
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Text { text } => Some(if text.trim().is_empty() {
                    "(no terminal output yet)".into()
                } else {
                    text.clone()
                }),
                _ => None,
            })
        }
    }
}

async fn task(json: bool, client: &Client, cmd: TaskCmd) -> Result<()> {
    match cmd {
        TaskCmd::List {
            status,
            scope,
            parent,
            limit,
        } => {
            // `failed` and `closed` are not one stored status each, so the
            // daemon is asked for the nearest thing and the rest is sorted
            // out here -- and the limit applied after, not before.
            let narrowed = status.is_some_and(|f| f.narrows());
            let mut payload = client
                .send(Request::TaskList(TaskFilter {
                    status: status.and_then(StatusFilter::wire),
                    scope,
                    parent_task_id: parent,
                    limit: if narrowed { None } else { limit },
                }))
                .await?;
            if let (Some(filter), Payload::Tasks { tasks }) = (status, &mut payload) {
                tasks.retain(|t| filter.keeps(t));
                if let Some(limit) = limit {
                    tasks.truncate(limit as usize);
                }
            }
            print(&payload, json, |p| match p {
                Payload::Tasks { tasks } => Some(if tasks.is_empty() {
                    "no tasks".into()
                } else {
                    tasks.iter().map(one_line).collect::<Vec<_>>().join("\n")
                }),
                _ => None,
            })
        }

        TaskCmd::Create {
            title,
            instructions,
            scope,
            agent,
            runtime,
            schedule,
            after,
            timezone,
            estimate,
            estimate_low,
            estimate_high,
            estimate_cost_low,
            estimate_cost,
            estimate_cost_high,
            ack_timeout,
            timeout,
            blocked_timeout,
            retry,
            labels,
            worktree,
            no_worktree,
            knowledge_hints,
            category,
            deliver,
            run,
        } => {
            let schedule = schedule
                .as_deref()
                .map(|text| parse_schedule(text, timezone.as_deref()))
                .transpose()?;
            let retry = retry.as_deref().map(parse_retry).transpose()?;
            let (estimate, estimate_auto) = EstimateArg::split(estimate);
            let estimate_range = estimate_from_args(
                estimate_low,
                estimate,
                estimate_high,
                estimate_cost_low,
                estimate_cost,
                estimate_cost_high,
            )?;
            // Absent means on -- so passing neither flag says the same thing
            // as passing `--worktree` does. `--no-worktree` is the only way
            // to mean off, and it wins if both are somehow given.
            let worktree = if no_worktree {
                Some(false)
            } else if worktree {
                Some(true)
            } else {
                None
            };
            let payload = client
                .send(Request::TaskCreate(NewTask {
                    after: (!after.is_empty()).then_some(after),
                    after_condition: None,
                    title,
                    instructions,
                    scope,
                    agent,
                    runtime,
                    parent_task_id: None,
                    decomposition_part: None,
                    depends_on: Vec::new(),
                    schedule,
                    estimate_seconds: estimate_range.as_ref().map(|value| value.time.expected),
                    estimate: estimate_range,
                    estimate_auto,
                    ack_timeout_seconds: ack_timeout,
                    timeout_seconds: timeout,
                    blocked_timeout_seconds: blocked_timeout,
                    retry,
                    labels: parse_labels(&labels)?,
                    worktree,
                    knowledge_hints,
                    category,
                    deliver,
                    created_from: None,
                }))
                .await?;
            let created = match &payload {
                Payload::Task { task } => task.clone(),
                _ => return Err(anyhow!("unexpected answer to task.create")),
            };
            if run {
                client
                    .send(Request::TaskRun {
                        override_wait: false,
                        id: created.id.clone(),
                        reason: None,
                        continue_run: false,
                    })
                    .await?;
            }
            print(&payload, json, |p| match p {
                Payload::Task { task } => Some(format!(
                    "{}\n{}\n{}",
                    task.id,
                    one_line(task),
                    created_note(task, run)
                )),
                _ => None,
            })
        }

        TaskCmd::Edit {
            id,
            title,
            instructions,
            scope,
            agent,
            runtime,
            schedule,
            timezone,
            no_schedule,
            estimate,
            estimate_low,
            estimate_high,
            estimate_cost_low,
            estimate_cost,
            estimate_cost_high,
            ack_timeout,
            timeout,
            blocked_timeout,
            default_timeouts,
            retry,
            default_retry,
            labels,
            knowledge_hints,
            no_knowledge_hints,
            pause_schedule,
            resume_schedule,
            reason,
            category,
            default_category,
            deliver,
            no_deliver,
        } => {
            let retry = retry.as_deref().map(parse_retry).transpose()?;
            let (estimate, estimate_auto) = EstimateArg::split(estimate);
            let estimate_range = estimate_from_args(
                estimate_low,
                estimate,
                estimate_high,
                estimate_cost_low,
                estimate_cost,
                estimate_cost_high,
            )?;
            let patch = TaskPatch {
                title,
                instructions,
                scope,
                agent,
                runtime,
                schedule: schedule
                    .as_deref()
                    .map(|text| parse_schedule(text, timezone.as_deref()))
                    .transpose()?,
                clear_schedule: no_schedule,
                estimate_seconds: estimate_range.as_ref().map(|value| value.time.expected),
                estimate: estimate_range,
                estimate_auto,
                ack_timeout_seconds: ack_timeout,
                timeout_seconds: timeout,
                blocked_timeout_seconds: blocked_timeout,
                clear_ack_timeout: default_timeouts,
                clear_timeout: default_timeouts,
                clear_blocked_timeout: default_timeouts,
                retry,
                clear_retry: default_retry,
                knowledge_hints: match (knowledge_hints, no_knowledge_hints) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                },
                schedule_paused: match (pause_schedule, resume_schedule) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                },
                labels: if labels.is_empty() {
                    None
                } else {
                    Some(parse_labels(&labels)?)
                },
                category,
                clear_category: default_category,
                deliver,
                clear_deliver: no_deliver,
                ..Default::default()
            };
            let payload = client
                .send(Request::TaskUpdate {
                    id: need_id(id)?,
                    patch,
                    reason,
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Task { task } => Some(detail(task)),
                _ => None,
            })
        }

        TaskCmd::Show { id } => {
            let id = need_id(id)?;
            let payload = client.send(Request::TaskGet { id: id.clone() }).await?;
            // The usage block is a second read, for people only: `--json`
            // keeps answering exactly the task, as it always has. A daemon
            // that predates #117 refuses the request, and the task still
            // prints.
            let usage = if json {
                None
            } else {
                match client.send(Request::TaskUsage { id }).await {
                    Ok(Payload::TaskUsage { usage }) => Some(usage),
                    _ => None,
                }
            };
            print(&payload, json, |p| match p {
                Payload::Task { task } => Some(match &usage {
                    Some(u) if !u.runs.is_empty() => format!("{}\n\n{}", detail(task), task_usage_text(u)),
                    _ => detail(task),
                }),
                _ => None,
            })
        }

        TaskCmd::Run { id, reason, continue_run, override_wait } => {
            let id = need_id(id)?;
            client.send(Request::TaskRun { id: id.clone(), reason, continue_run, override_wait }).await?;
            if continue_run {
                println!("continuing {id}");
            } else {
                println!("dispatching {id}");
            }
            Ok(())
        }

        TaskCmd::Cancel { id, reason } => {
            let payload = client.send(Request::TaskCancel { id: need_id(id)?, reason, run: None }).await?;
            print(&payload, json, |p| match p {
                Payload::Run { run } => Some(run_line(run)),
                _ => None,
            })
        }

        TaskCmd::Close { id, reason, duplicate_of, note } => {
            let payload = client.send(Request::TaskClose { id: need_id(id)?, reason, duplicate_of, note }).await?;
            print(&payload, json, |p| match p {
                Payload::Task { task } => Some(format!(
                    "closed {} as {}",
                    task.id,
                    task.close_reason().map_or("closed", |r| r.label())
                )),
                _ => None,
            })
        }

        TaskCmd::Answer { id, text, pick, always, reason } => {
            let answer = Request::TaskAnswer { id, text: text.unwrap_or_default(), picked: picked(&pick)?, asked: None, reason, always };
            let payload = client.send(answer).await?;
            print(&payload, json, |p| match p {
                Payload::Text { text } => Some(text.clone()),
                _ => None,
            })
        }

        TaskCmd::Reopen { id, reason } => {
            let payload = client.send(Request::TaskReopen { id: need_id(id)?, reason }).await?;
            print(&payload, json, |p| match p {
                Payload::Task { task } => Some(format!("reopened {}; it is {}", task.id, task.status.as_str())),
                _ => None,
            })
        }

        TaskCmd::SkipNext { id, reason } => {
            let payload = client.send(Request::TaskSkipNext { id: need_id(id)?, reason, slot: None }).await?;
            print(&payload, json, |p| match p {
                Payload::Task { task } => Some(match task.next_run_at {
                    Some(next) => format!("skipped; next firing at {}", next.to_rfc3339()),
                    None => "skipped".to_string(),
                }),
                _ => None,
            })
        }

        TaskCmd::Delete { id } => {
            let id = need_id(id)?;
            let payload = client.send(Request::TaskDelete { id: id.clone() }).await?;
            print(&payload, json, |p| match p {
                Payload::Deleted { deleted } => Some(if *deleted {
                    format!("deleted {id}")
                } else {
                    format!("no such task: {id}")
                }),
                _ => None,
            })
        }

        TaskCmd::Log { id, limit } => {
            let payload = client
                .send(Request::TaskEntries {
                    id: need_id(id)?,
                    limit: Some(limit),
                    task_only: false,
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Entries { entries } => Some(entries_text(entries)),
                _ => None,
            })
        }

        TaskCmd::Output { id, lines } => {
            let payload = client
                .send(Request::TaskOutput {
                    id: need_id(id)?,
                    lines: Some(lines),
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Text { text } => Some(text.clone()),
                _ => None,
            })
        }

        TaskCmd::Report {
            id,
            status,
            message,
            estimate,
            choice,
            result,
            send_to,
            result_file,
            artifacts,
            error,
            token,
        } => {
            let choice = choice.choice();
            if status.is_none()
                && message.is_none()
                && result.is_none()
                && send_to.is_none()
                && result_file.is_none()
                && error.is_none()
                && estimate.is_none()
            {
                return Err(anyhow!(
                    "nothing to report; pass --status, --message, --estimate, --result, --result-file, or --error"
                ));
            }
            let result = combine_result(result, result_file.as_deref())?;
            let note = status.is_none();
            let payload = client
                .send(Request::TaskReport {
                    id: need_id(id)?,
                    report: TaskReport {
                        estimate_seconds: estimate,
                        artifacts,
                        status,
                        message,
                        result,
                        send_to,
                        error,
                        choice,
                        token,
                    },
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Run { run } => Some(recorded(run, note)),
                _ => None,
            })
        }

        TaskCmd::Suggest { id, kind, target, summary, detail, wasted_tokens, token } => {
            let payload = client
                .send(Request::TaskSuggest {
                    id: need_id(id)?,
                    suggestion: factory_core::protocol::SuggestionReport {
                        kind,
                        target,
                        summary,
                        detail,
                        wasted_tokens,
                        token,
                    },
                })
                .await?;
            print(&payload, json, |p| match p {
                Payload::Suggestion { suggestion } => Some(format!("filed as {}", suggestion.id)),
                _ => None,
            })
        }

        TaskCmd::Attach { id, kind, file, token } => {
            let token = token.ok_or_else(|| anyhow!(
                "task attach needs the run callback token in FACTORY_TASK_TOKEN or --run-token"
            ))?;
            let bytes = std::fs::read(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            let filename = file.file_name().and_then(|n| n.to_str()).unwrap_or("attachment.cdx.json").to_string();
            let payload = client.send(Request::TaskAttach {
                id: need_id(id)?, token, kind, filename, bytes,
            }).await?;
            print(&payload, json, |p| match p {
                Payload::Attachment { attachment } => Some(format!(
                    "attached {} for run {} attempt {}", attachment.kind, attachment.run_id, attachment.attempt
                )),
                _ => None,
            })
        }

        // Every failure is written to stderr (Claude Code keeps an async
        // hook's in its debug log) and swallowed: nothing this can say would
        // be seen by anyone who could act on it mid-turn, and the daemon's
        // own timeouts still stand behind it if the call never lands.
        TaskCmd::UsageLine { out, resumed } => {
            let line = read_hook_input().await;
            if let Some(usage) = usage_from_status_line(&line, chrono::Utc::now()) {
                let _ = if resumed {
                    keep_resumed_usage(&out, usage)
                } else {
                    keep_usage(&out, &usage)
                };
            }
            Ok(())
        }

        TaskCmd::TurnEnded { id, event, token } => {
            let hook = read_hook_input().await;
            let turn = turn_ended_from_hook(event, &hook, token);
            let sent = match need_id(id) {
                Ok(id) => client.send(Request::TaskTurnEnded { id, turn }).await.map(|_| ()),
                Err(e) => Err(e),
            };
            if let Err(e) = sent {
                eprintln!("factory task turn-ended: {e}");
            }
            Ok(())
        }
    }
}

/// OpenShell's own `[reason:...]` text (#274) for a connection cut only
/// because the sandbox's policy was mid-switch, not refused on its merits.
/// An exact match on OpenShell's wording, not a prefix or substring: any
/// other reason stays an ordinary, unlabeled denial.
const STALE_POLICY_REASON: &str = "policy generation is stale";

fn dependencies_text(report: &DependenciesReport) -> String {
    let mut out = format!("{} dependencies\n", report.scope);
    if report.documents.is_empty() { out.push_str("  no scans\n"); }
    for document in &report.documents {
        let identity = document
            .sbom
            .identity
            .as_ref()
            .map(|identity| format!(" v{} {}", identity.version, identity.git_sha))
            .unwrap_or_default();
        out.push_str(&format!(
            "  {:<8} {}{}{}\n", document.state, document.sbom.attachment.attached_at, identity,
            if document.vulnerabilities.is_some() { " + vulnerabilities" } else { "" }
        ));
    }
    if !report.findings.is_empty() {
        out.push_str("findings\n");
        for finding in &report.findings {
            out.push_str(&format!(
                "  {:<10} {:<8} {} {} {}\n",
                format!("{:?}", finding.status).to_ascii_lowercase(),
                finding.severity.as_str(), finding.id, finding.affected.name, finding.state
            ));
            out.push_str(&format!(
                "    reported reachability: {}\n",
                finding.reachability.as_deref().unwrap_or("unknown")
            ));
            if let Some(detail) = &finding.analysis_detail {
                out.push_str(&format!("    analysis detail: {detail}\n"));
            }
            if let Some(scan) = &finding.analysis_scan {
                out.push_str(&format!(
                    "    analysis evidence: document {} run {} at {}\n",
                    scan.attachment.id, scan.attachment.run_id, scan.attachment.attached_at
                ));
            }
        }
    }
    if !report.services.is_empty() {
        out.push_str("services\n");
        for service in &report.services {
            out.push_str(&format!("  {} ({:?})", service.service.name, service.service.transport));
            if let Some(credential) = &service.service.credential {
                out.push_str(&format!(" credential {credential}: {}", match service.credential_present {
                    Some(true) => "present", Some(false) => "absent", None => "unknown",
                }));
            }
            out.push('\n');
        }
    }
    out.push_str("sandbox service observations (partial enforcement evidence, not a verdict)\n");
    match &report.service_evidence {
        None => out.push_str("  unknown: no sandbox evidence in this response\n"),
        Some(evidence) => {
            if evidence.captures.iter().all(|capture| capture.accesses.is_empty()) {
                out.push_str("  unknown: no supported access records in the available evidence\n");
            }
            for capture in &evidence.captures {
                out.push_str(&format!("  run {} task {} agent {} sandbox {}\n    {} captured {} (partial)\n",
                    capture.run_id, capture.task_id, capture.agent, capture.sandbox, capture.source, capture.captured_at));
                if let Some(issue) = &capture.issue { out.push_str(&format!("    {issue}\n")); }
                for access in &capture.accesses {
                    // OpenShell cuts connections while a sandbox's policy is
                    // mid-switch and the attempt is retried -- a transient
                    // refusal, not a real one. Label it; never drop the row.
                    let disposition = if access.reason.as_deref() == Some(STALE_POLICY_REASON) {
                        format!("{:?} (transient: policy generation is stale, not a refusal)", access.disposition)
                    } else {
                        format!("{:?}", access.disposition)
                    };
                    out.push_str(&format!("    {} {:?} {} {} process {} policy {}\n", access.at,
                        access.transport, access.target, disposition,
                        access.process.as_deref().unwrap_or("unknown"), access.policy.as_deref().unwrap_or("unknown")));
                }
            }
            for finding in &evidence.findings { out.push_str(&format!("  {finding}\n")); }
        }
    }
    out.push_str("  Socket and file use are unknown without actual access records; configured paths and listeners are not observations.\n");
    out.trim_end().to_string()
}

/// The JSON a hook is handed on stdin, or `Null` when there is none to read
/// -- run by hand at a terminal, or piped something that is not JSON. Bounded
/// in time: Claude Code writes the payload and closes the pipe, and a hook
/// left waiting on one that never closes would be a process nobody reaps.
async fn read_hook_input() -> serde_json::Value {
    use std::io::IsTerminal;
    use tokio::io::AsyncReadExt;
    if std::io::stdin().is_terminal() {
        return serde_json::Value::Null;
    }
    let mut buf = Vec::new();
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::io::stdin().read_to_end(&mut buf),
    )
    .await;
    match read {
        Ok(Ok(_)) => serde_json::from_slice(&buf).unwrap_or(serde_json::Value::Null),
        _ => serde_json::Value::Null,
    }
}

/// The usage document a Claude Code status line's JSON amounts to: the
/// session's own running cost, and why there are no token counts. The line
/// also carries the context window of the last request, which is not what the
/// session used -- so it is left out rather than passed off as a total.
/// `None` when it names no session or no cost.
fn usage_from_status_line(
    line: &serde_json::Value,
    at: chrono::DateTime<chrono::Utc>,
) -> Option<factory_core::usage::SessionUsage> {
    use factory_core::usage::{HarnessUsage, SessionUsage, TokenCounts, UsageCost};
    let text = |path: &str| {
        line.pointer(path)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let usd = line
        .pointer("/cost/total_cost_usd")?
        .as_f64()
        .filter(|usd| usd.is_finite() && *usd >= 0.0)?;
    let unavailable = ["input", "output", "cache_read", "cache_write"].map(|kind| {
        (
            format!("tokens.{kind}"),
            "Claude Code reports its running cost, not a running token count".to_string(),
        )
    });
    Some(SessionUsage {
        sampled_at: Some(at),
        sessions: vec![HarnessUsage {
            session_id: text("/session_id")?,
            adapter: Some("claude-code".into()),
            model: text("/model/id"),
            tokens: TokenCounts::default(),
            cost: UsageCost {
                usd: Some(usd),
                pricing_source: Some(match text("/version") {
                    Some(version) => format!("claude-code@{version}"),
                    None => "claude-code".into(),
                }),
            },
            elapsed_seconds: line
                .pointer("/cost/total_duration_ms")
                .and_then(|v| v.as_f64())
                .map(|ms| ms / 1000.0),
            active_seconds: None,
            subagents: Vec::new(),
            rate_limit: None,
            digest: None,
            unavailable: unavailable.into(),
        }],
        ..SessionUsage::nothing()
    })
}

/// [`keep_usage`] for a run that resumed a conversation. The status line shows
/// before the first reply, so the first document is what the conversation had
/// cost already; it is kept beside `out`, and `out` gets only what came after.
/// A figure below it means the counter was cleared, and stands as it is.
fn keep_resumed_usage(
    out: &Path,
    mut usage: factory_core::usage::SessionUsage,
) -> std::io::Result<()> {
    let mut start = out.as_os_str().to_owned();
    start.push(".start");
    let start = PathBuf::from(start);
    let kept = std::fs::read_to_string(&start)
        .ok()
        .and_then(|text| factory_core::usage::SessionUsage::parse(&text).ok());
    let before = match kept {
        Some(before) => before,
        None => {
            keep_usage(&start, &usage)?;
            usage.clone()
        }
    };
    let since = |now: Option<f64>, then: Option<f64>| match (now, then) {
        (Some(now), Some(then)) if now >= then => Some(now - then),
        _ => now,
    };
    if let (Some(now), Some(then)) = (usage.sessions.first_mut(), before.sessions.first()) {
        now.cost.usd = since(now.cost.usd, then.cost.usd);
        now.elapsed_seconds = since(now.elapsed_seconds, then.elapsed_seconds);
    }
    keep_usage(out, &usage)
}

/// Replace `out` in one step: Claude Code cancels a status line command when
/// a newer update starts another, and a half-written document would lose the
/// reading before it as well.
fn keep_usage(out: &Path, usage: &factory_core::usage::SessionUsage) -> std::io::Result<()> {
    let mut temporary = out.as_os_str().to_owned();
    temporary.push(format!(".{}", std::process::id()));
    let temporary = PathBuf::from(temporary);
    std::fs::write(&temporary, serde_json::to_vec(usage)?)
        .and_then(|()| std::fs::rename(&temporary, out))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
}

/// The most of the agent's last message a turn-end call carries. The daemon
/// caps it again before it lands in a run's `error`.
const HOOK_LAST_MESSAGE_BYTE_CAP: usize = 4096;

/// Translate a Claude Code hook payload into what the daemon is told. Pure,
/// so the payload's actual shape -- captured from the installed `claude`,
/// which does not always match its own documentation -- can be pinned in a
/// test:
///
/// * `last_assistant_message` is a plain string on the wire; the documented
///   `{ "type": "text", "text": ... }` object is accepted too.
/// * `background_tasks` lists what the harness will wake the agent for,
///   each entry with a `status`; one still `running` (or in any state not
///   known to be over) means the turn paused rather than finished.
///   `session_crons` wake it too, so every one of those counts.
/// * `error` and `error_details` are `StopFailure`'s.
fn turn_ended_from_hook(
    event: HookEvent,
    hook: &serde_json::Value,
    token: Option<String>,
) -> factory_core::task::TurnEnded {
    use factory_core::task::{TurnEndEvent, TurnEnded};
    const OVER: [&str; 6] = ["completed", "failed", "killed", "stopped", "cancelled", "done"];

    let text = |key: &str| {
        hook.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let background = hook
        .get("background_tasks")
        .and_then(|v| v.as_array())
        .map(|tasks| {
            tasks
                .iter()
                .filter(|t| {
                    let status = t.get("status").and_then(|s| s.as_str()).unwrap_or("");
                    !OVER.contains(&status)
                })
                .count()
        })
        .unwrap_or(0);
    let crons = hook
        .get("session_crons")
        .and_then(|v| v.as_array())
        .map(Vec::len)
        .unwrap_or(0);
    let last_message = match hook.get("last_assistant_message") {
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        Some(v) => v.get("text").and_then(|t| t.as_str()),
        None => None,
    }
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .map(|s| factory_core::adapter::agent::truncate_tail(s, HOOK_LAST_MESSAGE_BYTE_CAP).into_owned());

    TurnEnded {
        event: match event {
            HookEvent::Stop => TurnEndEvent::Stop,
            HookEvent::StopFailure => TurnEndEvent::StopFailure,
        },
        pending_background: u32::try_from(background + crons).unwrap_or(u32::MAX),
        error: text("error"),
        error_details: text("error_details"),
        last_message,
        token: token.filter(|t| !t.is_empty()),
        // `#178`: Claude Code's Stop/StopFailure payload always names its
        // own session -- kept on the run as `--continue`'s fallback source
        // for which session to resume.
        session_id: text("session_id"),
    }
}

/// An agent's own task id is in its environment, so it need not repeat it.
fn need_id(id: Option<String>) -> Result<String> {
    id.or_else(|| std::env::var("FACTORY_TASK_ID").ok().filter(|s| !s.is_empty()))
        .ok_or_else(|| anyhow!("no task id given and FACTORY_TASK_ID is not set"))
}

/// The most `--result-file` will contribute to a report -- the tail, since
/// the end of a command's output is usually the part that matters, kept
/// small enough that a runaway command cannot bloat a task record.
const RESULT_FILE_BYTE_CAP: usize = 64 * 1024;

/// `--result` and `--result-file` combine rather than conflict: `--result`
/// is a short header, `--result-file`'s content is the body, joined by a
/// blank line -- except when the file is empty, where the header alone is
/// the result and there is no trailing blank line. A caller that passes only
/// one of the two behaves exactly as if the other did not exist.
fn combine_result(header: Option<String>, path: Option<&Path>) -> Result<Option<String>> {
    let Some(path) = path else { return Ok(header) };
    let body = read_result_file(path)?;
    Ok(Some(match (header, body.is_empty()) {
        (Some(header), false) => format!("{header}\n\n{body}"),
        (Some(header), true) => header,
        (None, _) => body,
    }))
}

/// What `task report` answers. A note leaves a blocked run blocked, so its
/// agent is told that it is, and what ends it (`#490`).
fn recorded(run: &Run, note: bool) -> String {
    let attempt = run.attempt;
    if !note || run.status != RunStatus::Blocked {
        return format!("recorded; attempt {attempt} is {}", run.status.as_str());
    }
    let why = match run.blocked_source {
        Some(BlockSource::Agent) => {
            ": nobody has answered its question yet. If you go on without an answer, report --status running"
        }
        Some(BlockSource::Verification) => ": it is held for an approval or a failed required step, and a note does not end that",
        _ => "; a note does not end that",
    };
    format!("recorded; attempt {attempt} is still blocked{why}")
}

/// Read `--result-file`'s content as the report's body. The file is
/// arbitrary command output, not guaranteed to be valid UTF-8, so it is
/// decoded lossily rather than rejected outright.
fn read_result_file(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path).map_err(|e| anyhow!("reading {}: {e}", path.display()))?;
    Ok(tail_lossy(&bytes, RESULT_FILE_BYTE_CAP))
}

/// Keep at most `max_bytes` of `bytes`' tail and decode it lossily, marking
/// the cut when there is one. `start` is walked forward past any UTF-8
/// continuation bytes so a valid multi-byte character at the front of the
/// kept slice survives intact; `from_utf8_lossy` replaces anything actually
/// invalid with U+FFFD regardless.
fn tail_lossy(bytes: &[u8], max_bytes: usize) -> String {
    if bytes.len() <= max_bytes {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let marker = format!("[... truncated to the last {max_bytes} bytes ...]\n");
    let keep = max_bytes.saturating_sub(marker.len());
    let mut start = bytes.len().saturating_sub(keep);
    while start < bytes.len() && bytes[start] & 0xC0 == 0x80 {
        start += 1;
    }
    format!("{marker}{}", String::from_utf8_lossy(&bytes[start..]))
}

fn parse_labels(pairs: &[String]) -> Result<std::collections::BTreeMap<String, String>> {
    parse_pairs(pairs, "labels")
}

fn parse_pairs(pairs: &[String], what: &str) -> Result<std::collections::BTreeMap<String, String>> {
    pairs
        .iter()
        .map(|p| {
            p.split_once('=')
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .ok_or_else(|| anyhow!("{what} look like key=value, not {p:?}"))
        })
        .collect()
}

/// `timezone` is `--timezone`'s value. Whether it names a real zone is the
/// daemon's to say, where every way of setting a schedule is checked alike.
fn parse_schedule(text: &str, timezone: Option<&str>) -> Result<Schedule> {
    let text = text.trim();
    let timezone = timezone.map(str::trim).filter(|t| !t.is_empty());
    if let Some(rest) = text.strip_prefix("every ").or_else(|| text.strip_prefix("every")) {
        if timezone.is_some() {
            return Err(anyhow!(
                "an `every` schedule is an interval, and no timezone changes it; --timezone is for a cron schedule"
            ));
        }
        let seconds = parse_duration_seconds(rest.trim())
            .map_err(|_| anyhow!("`every` wants a number, as in `every 300` or `every 5m`"))?;
        return Ok(Schedule::Every { seconds });
    }
    Ok(Schedule::Cron(CronSchedule {
        expr: text.strip_prefix("cron ").unwrap_or(text).trim().to_string(),
        timezone: timezone.map(str::to_string),
    }))
}

/// A plain number of seconds, or one with units -- `300`, `5m`, `1h30m`.
/// Shared by `parse_schedule`'s `every` form, `parse_retry`'s backoff and the
/// estimates, so they do not drift into accepting different spellings.
fn parse_duration_seconds(text: &str) -> Result<u64> {
    factory_core::estimates::parse_duration(text).map_err(anyhow::Error::msg)
}

fn parse_time(text: &str) -> std::result::Result<u64, String> {
    factory_core::estimates::parse_duration(text)
}

/// What `--estimate` takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EstimateArg {
    Seconds(u64),
    /// Whatever finished work like it proposes.
    Auto,
}

impl EstimateArg {
    fn split(arg: Option<Self>) -> (Option<u64>, bool) {
        match arg {
            Some(Self::Seconds(seconds)) => (Some(seconds), false),
            Some(Self::Auto) => (None, true),
            None => (None, false),
        }
    }
}

fn parse_estimate(text: &str) -> std::result::Result<EstimateArg, String> {
    if text.trim().eq_ignore_ascii_case("auto") {
        return Ok(EstimateArg::Auto);
    }
    parse_time(text).map(EstimateArg::Seconds)
}

/// `none`, or `<attempts>x<backoff>` as in `3x5m` -- three retries, five
/// minutes apart.
fn parse_retry(text: &str) -> Result<RetryPolicy> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("none") {
        return Ok(RetryPolicy::None);
    }
    let (attempts, backoff) = text
        .split_once('x')
        .ok_or_else(|| anyhow!("retry wants `none` or `<attempts>x<backoff>`, as in `3x5m`"))?;
    let max_attempts: u32 = attempts
        .trim()
        .parse()
        .map_err(|_| anyhow!("retry's attempt count must be a number, as in `3x5m`"))?;
    let backoff_seconds = parse_duration_seconds(backoff.trim())?;
    Ok(RetryPolicy::Backoff { max_attempts, backoff_seconds })
}

fn estimate_from_args(
    low: Option<u64>,
    expected: Option<u64>,
    high: Option<u64>,
    cost_low: Option<f64>,
    cost_expected: Option<f64>,
    cost_high: Option<f64>,
) -> Result<Option<factory_core::task::Estimate>> {
    let any_time = low.is_some() || expected.is_some() || high.is_some();
    let any_cost = cost_low.is_some() || cost_expected.is_some() || cost_high.is_some();
    if any_cost && !any_time {
        return Err(anyhow!("a cost estimate needs a time estimate too"));
    }
    if !any_time {
        return Ok(None);
    }
    let expected = expected.ok_or_else(|| anyhow!("--estimate is required as the expected duration"))?;
    let time = match (low, high) {
        (None, None) => factory_core::task::TimeEstimateRange::about(expected),
        (Some(low), Some(high)) => factory_core::task::TimeEstimateRange { low, expected, high },
        _ => return Err(anyhow!("--estimate-low and --estimate-high must be given together")),
    };
    let cost = match (cost_low, cost_expected, cost_high) {
        (None, None, None) => None,
        (Some(low), Some(expected), Some(high)) => {
            Some(factory_core::task::CostEstimateRange { low, expected, high })
        }
        _ => {
            return Err(anyhow!(
                "--estimate-cost-low, --estimate-cost and --estimate-cost-high must all be given together"
            ))
        }
    };
    let estimate = factory_core::task::Estimate { time, cost };
    estimate.validate().map_err(anyhow::Error::msg)?;
    Ok(Some(estimate))
}

/// What `--status` takes on `task list`: a stored status, or one of the two
/// a person asks for that are not one (`#122`) -- `failed`, a task blocked
/// by a failed run, and `closed`, done or cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusFilter {
    Is(TaskStatus),
    Failed,
    Closed,
}

impl std::str::FromStr for StatusFilter {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        Ok(match s {
            "failed" => Self::Failed,
            "closed" => Self::Closed,
            other => Self::Is(other.parse()?),
        })
    }
}

impl StatusFilter {
    /// The status the daemon is asked for.
    fn wire(self) -> Option<TaskStatus> {
        match self {
            Self::Is(status) => Some(status),
            Self::Failed => Some(TaskStatus::Blocked),
            Self::Closed => None,
        }
    }

    /// Whether the daemon's answer still needs sorting here.
    fn narrows(self) -> bool {
        !matches!(self, Self::Is(_))
    }

    fn keeps(self, t: &Task) -> bool {
        match self {
            Self::Is(status) => t.status == status,
            Self::Failed => t.has_failed(),
            Self::Closed => t.status.is_terminal(),
        }
    }
}

fn parse_close_reason(text: &str) -> std::result::Result<CloseReason, String> {
    text.parse()
}

fn parse_suggestion_kind(text: &str) -> std::result::Result<factory_core::protocol::SuggestionKind, String> {
    factory_core::protocol::SuggestionKind::parse(text).ok_or_else(|| {
        format!(
            "{text:?} is not a suggestion kind; use one of: {}",
            factory_core::protocol::SuggestionKind::ALL
                .iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

fn parse_suggestion_state(text: &str) -> std::result::Result<factory_core::protocol::SuggestionState, String> {
    factory_core::protocol::SuggestionState::parse(text)
        .ok_or_else(|| format!("{text:?} is not a suggestion state; use open, tasked, dismissed or done"))
}

/// Why a task is where it is, when its status alone does not say: the
/// failure it is blocked on, or how it was closed (`#122`).
fn standing(t: &Task) -> Option<String> {
    if t.status == TaskStatus::Pending {
        if let Some(after) = &t.after {
            let waiting = if after.is_empty() { "waiting for workflow release".into() } else { format!("waiting on {}", after.join(", ")) };
            return Some(match &t.after_condition {
                Some(condition) => format!("{waiting}; {condition}"),
                None => waiting,
            });
        }
    }
    if t.has_failed() {
        let kind = t.failure.as_ref().and_then(|f| f.kind).map_or("unclassified", |k| k.as_str());
        return Some(format!("last attempt failed: {kind}"));
    }
    let reason = t.close_reason()?;
    Some(match t.closure.as_ref().and_then(|c| c.duplicate_of.as_deref()) {
        Some(other) => format!("duplicate of {other}"),
        None => reason.label().to_string(),
    })
}

/// What `task create` says after the task line: whether anything will start
/// it. Nothing dispatches a pending task on its own -- there is no queue
/// (`#124`) -- so a task created without `--run` or a schedule sits there
/// until someone runs it, and the output has to say so rather than let
/// `pending` read as "waiting its turn".
fn created_note(t: &Task, dispatched: bool) -> String {
    if dispatched {
        return format!("dispatched; `factory task show {}` follows it", t.id);
    }
    if let Some(after) = &t.after {
        return format!("created, waiting on {}; starts once its upstream tasks finish", after.join(", "));
    }
    match (&t.schedule, t.next_run_at) {
        (Some(_), Some(next)) => format!(
            "created, not dispatched; its schedule first fires it at {} -- `factory task run {}` runs it now",
            next.to_rfc3339(),
            t.id
        ),
        _ => format!(
            "created, not dispatched; run it with `factory task run {}` -- nothing starts it on its own",
            t.id
        ),
    }
}

fn one_line(t: &Task) -> String {
    let runs = match t.runs {
        0 => "         ".to_string(),
        1 => "  1 run  ".to_string(),
        n => format!("{n:>3} runs "),
    };
    let why = standing(t).map(|w| format!("  [{w}]")).unwrap_or_default();
    format!(
        "{}  {:<12} {} {:<10} {:<12} {}{why}",
        &t.id[..8.min(t.id.len())],
        t.status.as_str(),
        runs,
        t.scope,
        t.agent,
        t.title
    )
}

fn run_line(r: &Run) -> String {
    format!(
        "{}  attempt {:<3} {:<12} {:<9} {}",
        &r.id[..8.min(r.id.len())],
        r.attempt,
        r.status.as_str(),
        r.trigger.as_str(),
        r.started_at.format("%Y-%m-%d %H:%M:%S")
    )
}

async fn workflow_cmd(json: bool, client: &Client, cmd: WorkflowCmd) -> Result<()> {
    match cmd {
        WorkflowCmd::Lint { workflow, task, scope, category } => {
            let payload = client.send(Request::WorkflowLint { workflow, task, scope, category }).await?;
            print(&payload, json, |p| match p {
                Payload::WorkflowLint { lint } => Some(lint_text(lint)),
                _ => None,
            })
        }
        WorkflowCmd::List { scope } => {
            let payload = client.send(Request::WorkflowList { scope }).await?;
            print(&payload, json, |p| match p {
                Payload::Workflows { workflows } => Some(
                    workflows
                        .iter()
                        .map(|w| format!("{}  {}  r{}  {} nodes  ({})", w.id, w.name, w.revision, w.nodes.len(), w.scope))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
        }
        WorkflowCmd::Show { id } => {
            let payload = client.send(Request::WorkflowGet { id }).await?;
            print(&payload, json, |p| match p {
                Payload::Workflow { workflow } => Some(workflow_text(workflow)),
                _ => None,
            })
        }
        WorkflowCmd::Create { file } => {
            let draft = read_workflow_file(&file)?;
            let payload = client.send(Request::WorkflowCreate(draft)).await?;
            print(&payload, json, |p| match p {
                Payload::Workflow { workflow } => Some(format!("created {}\n\n{}", workflow.id, workflow_text(workflow))),
                _ => None,
            })
        }
        WorkflowCmd::Update { id, file } => {
            let workflow = read_workflow_file(&file)?;
            let payload = client.send(Request::WorkflowUpdate { id, workflow }).await?;
            print(&payload, json, |p| match p {
                Payload::Workflow { workflow } => Some(format!("updated to r{}\n\n{}", workflow.revision, workflow_text(workflow))),
                _ => None,
            })
        }
        WorkflowCmd::Start { id, inputs } => {
            let inputs = parse_pairs(&inputs, "inputs")?;
            let payload = client.send(Request::WorkflowStart { id, inputs }).await?;
            print(&payload, json, |p| match p {
                Payload::WorkflowRun { run } => Some(workflow_run_text(run)),
                _ => None,
            })
        }
        WorkflowCmd::Runs { id, limit } => {
            let payload =
                client.send(Request::WorkflowRunList { workflow_id: id, scope: None, limit: Some(limit) }).await?;
            print(&payload, json, |p| match p {
                Payload::WorkflowRuns { runs } => Some(
                    runs.iter()
                        .map(|r| {
                            format!(
                                "{}  {:?}  {}  r{}  {}",
                                r.id,
                                r.status,
                                r.definition.name,
                                r.revision,
                                r.created_at.to_rfc3339()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
        }
        WorkflowCmd::Run { run_id } => {
            let payload = client.send(Request::WorkflowRunGet { id: run_id }).await?;
            print(&payload, json, |p| match p {
                Payload::WorkflowRun { run } => Some(workflow_run_text(run)),
                _ => None,
            })
        }
        WorkflowCmd::Cancel { run_id } => {
            let payload = client.send(Request::WorkflowRunCancel { id: run_id }).await?;
            print(&payload, json, |p| match p {
                Payload::WorkflowRun { run } => Some(workflow_run_text(run)),
                _ => None,
            })
        }
    }
}

/// A workflow file: YAML, which JSON also is.
fn read_workflow_file(path: &std::path::Path) -> Result<factory_core::workflow::WorkflowDraft> {
    let text = std::fs::read_to_string(path).map_err(|e| anyhow!("reading {}: {e}", path.display()))?;
    serde_yaml_ng::from_str(&text).map_err(|e| anyhow!("{} is not a workflow: {e}", path.display()))
}

fn workflow_text(w: &factory_core::workflow::WorkflowDefinition) -> String {
    let mut s = format!("{}  {}  r{}  (scope {})\n", w.id, w.name, w.revision, w.scope);
    if !w.description.trim().is_empty() {
        s.push_str(&format!("{}\n", w.description.trim()));
    }
    for input in &w.inputs {
        s.push_str(&format!("input {}  {}\n", input.name, input.description));
    }
    if w.part.is_some() {
        match w.part_shape() {
            Ok(part) => s.push_str(&format!(
                "part workflow: entry {}, deliverable {}, terminal {}\n",
                part.entry, part.deliverable, part.terminal
            )),
            Err(error) => s.push_str(&format!("part workflow: {error}\n")),
        }
    }
    let order = w.validate().unwrap_or_else(|_| w.nodes.iter().map(|n| n.id.clone()).collect());
    for id in order {
        let Some(node) = w.nodes.iter().find(|n| n.id == id) else { continue };
        let after: Vec<&str> = w.edges.iter().filter(|e| e.to == id).map(|e| e.from.as_str()).collect();
        s.push_str(&format!("  {}  {}", node.id, node.task.title));
        if let Some(agent) = &node.task.agent {
            s.push_str(&format!("  [{agent}]"));
        }
        if !after.is_empty() {
            s.push_str(&format!("  after {}", after.join(", ")));
        }
        for (index, exit) in node.exits.iter().enumerate() {
            let condition = exit
                .check
                .as_ref()
                .map(|check| format!("check {check:?}"))
                .unwrap_or_else(|| format!("agent {}", exit.agent.as_deref().unwrap_or("")));
            let rounds = exit
                .max_rounds
                .map(|rounds| format!(", at most {rounds}x"))
                .unwrap_or_default();
            s.push_str(&format!(
                "  exit {} -> {} ({condition}{rounds})",
                index + 1,
                exit.to
            ));
        }
        s.push('\n');
    }
    s
}

fn workflow_run_text(r: &factory_core::workflow::WorkflowRun) -> String {
    let mut s = format!("{}  {:?}  {}  r{}\n", r.id, r.status, r.definition.name, r.revision);
    for (name, value) in &r.inputs {
        s.push_str(&format!("input {name}={value}\n"));
    }
    if let Some(error) = &r.error {
        s.push_str(&format!("error: {error}\n"));
    }
    for node in &r.nodes {
        s.push_str(&format!("  {}  {:?}", node.node_id, node.status));
        if let Some(task) = &node.task_id {
            s.push_str(&format!("  task {task}"));
        }
        if node.round > 0 {
            s.push_str(&format!("  rework {}", node.round));
        }
        if let Some(to) = &node.routed_to {
            s.push_str(&format!("  -> {to}"));
        }
        if let Some(reason) = &node.skip_reason {
            s.push_str(&format!("  -- {reason}"));
        }
        if let Some(error) = &node.error {
            s.push_str(&format!("  -- {error}"));
        }
        s.push('\n');
    }
    s
}

/// `factory workflow lint`, for a person: each category's plan, then what a
/// run would get injected, then what the graph gets wrong.
fn lint_text(lint: &factory_core::workflow::WorkflowLint) -> String {
    let mut s = String::new();
    if !lint.subject.is_empty() {
        s.push_str(&format!("{}  (scope {})\n", lint.subject, lint.scope));
    }
    if let Some(part) = &lint.part {
        s.push_str(&format!(
            "part workflow: entry {}, deliverable {}, terminal {} -- shown as every part gets it, over two sample parts (b after a)\n",
            part.entry, part.deliverable, part.terminal
        ));
    }
    for plan in &lint.plans {
        s.push_str(&format!("\nplan for {} at {}:\n", plan.category, plan.scope));
        if plan.steps.is_empty() {
            s.push_str("  nothing required\n");
        }
        for step in &plan.steps {
            let command = step.command.as_deref().map(|c| format!(" `{c}`")).unwrap_or_default();
            let enforced = if step.enforced { "" } else { "  [not enforced until v2]" };
            let order = [
                step.before.iter().map(|b| format!("before {b}")).collect::<Vec<_>>(),
                step.after.iter().map(|a| format!("after {a}")).collect::<Vec<_>>(),
            ]
            .concat();
            let order = if order.is_empty() { String::new() } else { format!(" [{}]", order.join(", ")) };
            s.push_str(&format!(
                "  {:<14} {}{command}{order}  <- {}{enforced}\n",
                step.id,
                step.kind.as_str(),
                step.required_by.join(", ")
            ));
        }
        for waiver in &plan.waived {
            s.push_str(&format!(
                "  waived: {} ({}) n/a at {}: {}\n",
                waiver.control,
                waiver.steps.join(", "),
                waiver.scope,
                waiver.rationale
            ));
        }
        for finding in &plan.findings {
            s.push_str(&format!("  ! {finding}\n"));
        }
    }
    if !lint.injections.is_empty() {
        s.push_str("\ninjected at run start:\n");
        for i in &lint.injections {
            let how = if i.satisfied_by_authored {
                format!("satisfied by authored gate {}", i.gate_node_id)
            } else {
                format!("+ locked gate {}", i.gate_node_id)
            };
            s.push_str(&format!("  {:<14} after {:<18} {how}\n", i.step, i.node_id));
        }
    }
    if !lint.violations.is_empty() {
        s.push_str("\nordering violations:\n");
        for v in &lint.violations {
            s.push_str(&format!("  ! {v}\n"));
        }
    }
    s.trim_end().to_string()
}

fn attestations_text(attestations: &[factory_core::control_plan::StepAttestation]) -> String {
    if attestations.is_empty() {
        return "no attestations".into();
    }
    attestations
        .iter()
        .map(|a| {
            let code = a.exit_code.map(|c| format!("exit {c}")).unwrap_or_else(|| "did not finish".into());
            let commit = a.commit.as_deref().map(|c| &c[..c.len().min(12)]).unwrap_or("-");
            let dirty = if a.dirty == Some(true) { "+dirty" } else { "" };
            let by = if a.required_by.is_empty() { String::new() } else { format!("  <- {}", a.required_by.join(", ")) };
            format!(
                "{}  {:<14} {:<4} {code:<14} by {}  on {commit}{dirty}{by}",
                a.at.to_rfc3339(),
                a.step,
                a.verdict.as_str(),
                a.actor
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn run_detail(r: &Run) -> String {
    let mut s = format!(
        "{}\n  task       {}\n  attempt    {}\n  status     {}\n  trigger    {}\n  agent      {} on {}\n  started    {}\n",
        r.id,
        r.task_id,
        r.attempt,
        r.status.as_str(),
        r.trigger.as_str(),
        r.agent,
        r.runtime,
        r.started_at.to_rfc3339(),
    );
    if let Some(ended) = r.ended_at {
        s.push_str(&format!(
            "  ended      {} ({}s)\n",
            ended.to_rfc3339(),
            (ended - r.started_at).num_seconds()
        ));
    }
    if let Some(session) = &r.session {
        s.push_str(&format!("  session    {} {}\n", session.runtime, session.handle));
    }
    if let Some(provider) = &r.provider_account {
        s.push_str(&format!("  provider   {provider}\n"));
    }
    if let Some(estimate) = &r.original_estimate {
        s.push_str(&format!(
            "  estimated  {}s / {}s / {}s",
            estimate.time.low, estimate.time.expected, estimate.time.high
        ));
        if let Some(cost) = &estimate.cost {
            s.push_str(&format!("; {} / {} / {}", fmt_usd(cost.low), fmt_usd(cost.expected), fmt_usd(cost.high)));
        }
        s.push('\n');
    }
    if let Some(estimate) = &r.re_estimate {
        if let Some(time) = &estimate.time {
            s.push_str(&format!(
                "  re-estimate {}s / {}s / {}s ({} samples)\n",
                time.low, time.expected, time.high, estimate.sample_count
            ));
        } else if let Some(reason) = &estimate.reason {
            s.push_str(&format!("  re-estimate unavailable -- {reason}\n"));
        }
    }
    if let Some(since) = r.blocked_since {
        let source = r.blocked_source.map(|s| s.as_str()).unwrap_or("?");
        s.push_str(&format!("  blocked    since {} ({source})\n", since.to_rfc3339()));
    }
    if let Some(since) = r.block_suspected_since {
        s.push_str(&format!(
            "  suspected  blocked since {} -- a guess from the screen, unconfirmed\n",
            since.to_rfc3339()
        ));
    }
    if let Some(branch) = &r.worktree_branch {
        s.push_str(&format!("  branch     {branch}\n"));
    }
    if let Some(path) = &r.worktree_path {
        s.push_str(&format!("  worktree   {path}\n"));
    }
    for (i, step) in r.required_steps.iter().enumerate() {
        let label = if i == 0 { "requires" } else { "" };
        let command = step.command.as_deref().map(|c| format!(" `{c}`")).unwrap_or_default();
        let by = if step.required_by.is_empty() { String::new() } else { format!(" ({})", step.required_by.join(", ")) };
        s.push_str(&format!("  {label:<10} {}{command}{by}\n", step.step));
    }
    if let Some(u) = &r.usage {
        s.push_str(&format!("\n{}\n", usage_block(u)));
    }
    if let Some(v) = &r.result {
        s.push_str(&format!("\nresult:\n{v}\n"));
    }
    if let Some(v) = &r.error {
        s.push_str(&format!("\nerror:\n{v}\n"));
    }
    s.trim_end().to_string()
}

// -- usage and cost (#117) -----------------------------------------------------

/// Dollars, to the cent; a non-zero amount under a cent says so rather than
/// printing as free.
fn fmt_usd(v: f64) -> String {
    if v > 0.0 && v < 0.005 {
        "<$0.01".into()
    } else {
        format!("${v:.2}")
    }
}

fn fmt_tokens(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1_000_000.0),
        n if n >= 1_000 => format!("{:.1}k", n as f64 / 1_000.0),
        n => n.to_string(),
    }
}

fn fmt_count(v: Option<u64>) -> String {
    v.map(fmt_tokens).unwrap_or_else(|| "?".into())
}

/// A run's usage, the way `run show` prints it. `?` is a count the runtime
/// could not observe -- never a zero.
fn usage_block(u: &factory_core::usage::RunUsage) -> String {
    use factory_core::usage::UsageState;
    if u.state == UsageState::Unknown {
        return format!(
            "usage      unknown -- {}",
            u.reason.as_deref().unwrap_or("no reason recorded")
        );
    }
    if u.no_model {
        return "usage      $0.00 -- no model used".into();
    }
    let t = &u.tokens;
    let mut s = format!(
        "usage{}\n  tokens     {} in, {} out, {} cache read, {} cache write (total {})\n  cost       {}",
        if u.partial { " (at least)" } else { "" },
        fmt_count(t.input),
        fmt_count(t.output),
        fmt_count(t.cache_read),
        fmt_count(t.cache_write),
        fmt_count(t.total()),
        u.cost_usd.map(fmt_usd).unwrap_or_else(|| "unknown".into()),
    );
    if !u.pricing_sources.is_empty() {
        s.push_str(&format!(" priced by {}", u.pricing_sources.join(", ")));
    }
    if !u.models.is_empty() {
        s.push_str(&format!("\n  model      {}", u.models.join(", ")));
    }
    if let Some(seconds) = u.elapsed_seconds {
        s.push_str(&format!("\n  elapsed    {seconds:.1}s"));
    }
    if let Some(seconds) = u.active_seconds {
        s.push_str(&format!("\n  active     {seconds:.1}s"));
    }
    for share in &u.plan_share {
        s.push_str(&format!(
            "\n  plan share {:.2}% of {}m {} ({:?})",
            share.used_percent, share.window_minutes, share.provider_account, share.attribution
        ));
    }
    if let Some(reason) = &u.plan_share_unknown {
        s.push_str(&format!("\n  plan share unknown -- {reason}"));
    }
    s.push_str(&format!(
        "\n  sessions   {} harness session{}",
        u.sessions,
        if u.sessions == 1 { "" } else { "s" }
    ));
    for (session, digest) in &u.digests {
        s.push_str(&format!("\n  record     {digest} ({session})"));
    }
    if let (Some(at), Some(point)) = (u.as_of, u.as_of_point) {
        s.push_str(&format!("\n  as of      {} ({})", at.format("%Y-%m-%d %H:%M:%S"), point.as_str()));
    }
    for note in &u.notes {
        s.push_str(&format!("\n  note       {note}"));
    }
    s
}

fn task_usage_text(u: &factory_core::usage::TaskUsage) -> String {
    // The run of a task a standing agent opened itself (#476) is counted beside the others.
    let (runs, unknown) = (u.total.runs + u.total.direct.tasks, u.total.runs_unknown + u.total.direct.unknown);
    let mut s = format!("usage over {runs} run{}\n", if runs == 1 { "" } else { "s" });
    if unknown == runs {
        s.push_str("  total      unknown -- no run's usage was measured\n");
    } else {
        s.push_str(&format!(
            "  total      {} tokens, {}{}\n",
            fmt_tokens(u.total.tokens.total()),
            sum_usd(&u.total),
            unknown_suffix(&u.total)
        ));
    }
    // The task's figures are sums over its runs, estimates included: say
    // so, or a retry's second estimate reads as the task's own.
    let over = if u.runs.len() == 1 { String::new() } else { format!(" over {} runs", u.runs.len()) };
    if let Some(comparison) = &u.time_comparison {
        s.push_str(&format!(
            "  time       {} actual / {}s expected{over} ({})\n",
            comparison
                .actual
                .map(|seconds| format!("{seconds}s"))
                .unwrap_or_else(|| "unknown".into()),
            comparison.expected,
            comparison
                .actual_over_expected
                .map(|ratio| format!("{ratio:.2}x"))
                .unwrap_or_else(|| "unknown".into())
        ));
    }
    if let Some(comparison) = &u.cost_comparison {
        s.push_str(&format!(
            "  cost       {} actual / {} expected{over}\n",
            comparison.actual.map(fmt_usd).unwrap_or_else(|| "unknown".into()),
            fmt_usd(comparison.expected)
        ));
    }
    for r in &u.runs {
        let what = match r.usage.state {
            factory_core::usage::UsageState::Known => format!(
                "{} tokens, {}{}",
                fmt_count(r.usage.tokens.total()),
                r.usage.cost_usd.map(fmt_usd).unwrap_or_else(|| "cost unknown".into()),
                if r.usage.partial { " (at least)" } else { "" }
            ),
            factory_core::usage::UsageState::Unknown => format!(
                "unknown -- {}",
                r.usage.reason.as_deref().unwrap_or("no reason recorded")
            ),
        };
        s.push_str(&format!(
            "  attempt {:<3} {:<10} {:>6}s  {what}\n",
            r.attempt,
            r.status.as_str(),
            r.wall_seconds
        ));
    }
    s.trim_end().to_string()
}

/// A group's cost, or `?` when nobody in it had a measured cost --
/// a sum of nothing is not $0.00.
fn sum_usd(row: &factory_core::usage::CostRow) -> String {
    if !row.has_cost() {
        "?".into()
    } else {
        fmt_usd(row.cost_usd)
    }
}

/// What a sum is missing, said beside it.
fn unknown_suffix(row: &factory_core::usage::CostRow) -> String {
    let mut parts = Vec::new();
    if row.runs_unknown > 0 {
        parts.push(format!("{} unknown", row.runs_unknown));
    }
    if row.runs_cost_unknown > 0 {
        parts.push(format!("{} without a cost", row.runs_cost_unknown));
    }
    if row.runs_partial > 0 {
        parts.push(format!("{} partial", row.runs_partial));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" (runs not fully in the sum: {})", parts.join(", "))
    }
}

/// `3/5 in range, 1.20x median` -- `#168`'s estimate vs actual for one
/// group, or `-` when nothing in it carries an `original_estimate` at all.
fn estimate_vs_actual(row: &factory_core::usage::CostRow) -> String {
    if row.estimated_runs == 0 {
        return "-".into();
    }
    match row.median_actual_over_expected {
        Some(ratio) => format!("{}/{} in range, {ratio:.2}x median", row.within_range, row.estimated_runs),
        None => format!("{}/{} in range", row.within_range, row.estimated_runs),
    }
}

fn budget_text(report: &factory_core::budget::Report) -> String {
    let mut text = format!("Budget — UTC month {} through {} (as of {})\nAuthored limits: {}\nSubtree caps overlap: they are not summed. Projection is linear observed pace.\n\n", report.month.from, report.month.until, report.month.as_of, report.catalogue);
    for row in &report.budgets {
        let limit = row.monthly_usd.map(|v| format!("${v:.2}")).unwrap_or_else(|| "unconfigured".into());
        let remaining = row.assessment.remaining_usd.map(|v| format!("${v:.2}")).unwrap_or_else(|| "unknown".into());
        let projected = row.assessment.projected_month_usd.map(|v| format!("${v:.2}")).unwrap_or_else(|| "unknown".into());
        let known = if row.assessment.lower_bound { "at least " } else { "" };
        text.push_str(&format!("{} [{}]: limit {limit}; {known}${:.2} known; remaining {remaining}; month projection {projected}\n  {}\n", row.scope, row.relation, row.spent.cost_usd, row.assessment.reason));
        if row.monthly_usd.is_some() {
            text.push_str(&format!("  Counts: {}\n", row.counts.words()));
        }
        text.push_str(&hold_text(row));
    }
    for finding in &report.findings { text.push_str(&format!("Finding: {finding}\n")); }
    text.push_str("\nSelected spend:\n");
    text.push_str(&costs_text(&report.spend));
    text
}

/// What a budget does beyond reporting, if anything.
fn hold_text(row: &factory_core::budget::ScopeBudget) -> String {
    let mut text = String::new();
    if let Some(usd) = row.run_usd {
        text.push_str(&format!("  One run may cost ${usd:.2}; then it is stopped\n"));
    }
    if row.on_exceeded == factory_core::budget::OnExceeded::Hold {
        text.push_str(&match &row.hold {
            None => "  Holds new runs once the limit is reached\n".to_string(),
            Some(hold) => match &hold.released {
                Some(release) => format!("  Limit reached, and released until {} by {}: new runs start\n", release.until.format("%Y-%m-%d"), release.by),
                None => format!(
                    "  Limit reached: no new run starts before {}; {} {}. Let it go on with: factory budget release --scope {}\n",
                    hold.until.format("%Y-%m-%d %H:%M UTC"),
                    hold.waiting,
                    if hold.waiting == 1 { "task waits" } else { "tasks wait" },
                    row.scope
                ),
            },
        });
    }
    text
}

fn released_text(release: &factory_core::budget::BudgetRelease) -> String {
    let what = match &release.task {
        Some(task) => format!("task {task} is released from every budget"),
        None => "the budget holds no new run".to_string(),
    };
    format!("{what} until {} (released by {} at {})", release.until.format("%Y-%m-%d %H:%M UTC"), release.by, release.at.format("%Y-%m-%d %H:%M UTC"))
}

fn costs_text(r: &factory_core::usage::CostReport) -> String {
    let mut s = format!(
        "cost by {}, runs started {} to {}{}\n",
        r.group_by.as_str(),
        r.from.format("%Y-%m-%d %H:%M"),
        r.to.format("%Y-%m-%d %H:%M"),
        r.scope.as_deref().map(|sc| format!(", scope {sc}")).unwrap_or_default()
    );
    if r.unattributed_runs > 0 {
        s.push_str(&format!("{} runs or standing agents have unknown scope attribution; scoped sums may exclude their spend.\n", r.unattributed_runs));
    }
    if r.rows.is_empty() {
        s.push_str("nothing in that window: no run, and no standing agent read");
        return s;
    }
    let key_width = r.rows.iter().map(|row| row.key.chars().count().min(40)).max().unwrap_or(3).max(5);
    s.push_str(&format!(
        "{:<key_width$}  {:>5}  {:>6}  {:>8}  {:>7}  {:>8}  {:>9}  {:<28}  {}\n",
        "GROUP", "RUNS", "DIRECT", "STANDING", "UNKNOWN", "TOKENS", "COST", "ESTIMATE", ""
    ));
    let line = |row: &factory_core::usage::CostRow| {
        let key: String = row.key.chars().take(40).collect();
        format!(
            "{:<key_width$}  {:>5}  {:>6}  {:>8}  {:>7}  {:>8}  {:>9}  {:<28}  {}",
            key,
            row.runs,
            row.direct.tasks,
            row.standing.agents,
            row.runs_unknown + row.runs_cost_unknown + row.standing.unknown + row.direct.unknown + row.direct.cost_unknown,
            if row.runs_unknown == row.runs && row.tokens.total() == 0 && !row.has_cost() {
                "?".to_string()
            } else {
                fmt_tokens(row.tokens.total())
            },
            sum_usd(row),
            estimate_vs_actual(row),
            row.label.as_deref().unwrap_or("")
        )
    };
    for row in &r.rows {
        s.push_str(&line(row));
        s.push('\n');
    }
    s.push_str(&line(&r.total));
    let missing = r.total.runs_unknown + r.total.runs_cost_unknown;
    if missing > 0 {
        s.push_str(&format!(
            "\n\n{missing} of {} runs have no measured cost (UNKNOWN); the sums leave them out rather than count them as free.",
            r.total.runs
        ));
    }
    let direct = &r.total.direct;
    if direct.tasks > 0 {
        let (tasks, are) = if direct.tasks == 1 { ("task", "is") } else { ("tasks", "are") };
        s.push_str(&format!(
            "\n\n{} {tasks} permanent agents opened for their own work (DIRECT) {are} in these sums, with {} of the cost.",
            direct.tasks,
            if direct.costed() > 0 { fmt_usd(direct.cost_usd) } else { "?".into() }
        ));
        if direct.unknown > 0 {
            s.push_str(&format!(" For {} nobody could say; what those used is counted under STANDING.", direct.unknown));
        }
        if direct.cost_unknown > 0 {
            s.push_str(&format!(" For {} there is no price, so that cost is in no sum.", direct.cost_unknown));
        }
    }
    let standing = &r.total.standing;
    if standing.agents > 0 {
        let (agents, are) = if standing.agents == 1 { ("agent", "is") } else { ("agents", "are") };
        s.push_str(&format!(
            "\n\n{} standing {agents} {are} in these sums beside the runs, with {} of the cost.",
            standing.agents,
            if standing.agents > standing.unknown { fmt_usd(standing.cost_usd) } else { "?".into() }
        ));
        if standing.unknown > 0 {
            s.push_str(&format!(" {} could not be measured.", standing.unknown));
        }
        if standing.partial > 0 {
            s.push_str(&format!(" {} used at least what is shown.", standing.partial));
        }
    }
    s.trim_end().to_string()
}

fn snapshots_text(snapshots: &[factory_core::usage::UsageSnapshot]) -> String {
    if snapshots.is_empty() {
        return "no usage snapshots for this run".into();
    }
    snapshots
        .iter()
        .map(|snap| {
            let what = match (&snap.usage, &snap.unknown) {
                (Some(u), _) => {
                    let cost: Option<f64> = u
                        .sessions
                        .iter()
                        .flat_map(|h| std::iter::once(h.cost.usd).chain(h.subagents.iter().map(|a| a.cost.usd)))
                        .try_fold(0.0, |sum, c| c.map(|c| sum + c));
                    format!(
                        "{} session{}, cumulative {}",
                        u.sessions.len(),
                        if u.sessions.len() == 1 { "" } else { "s" },
                        cost.map(fmt_usd).unwrap_or_else(|| "cost unknown".into())
                    )
                }
                (None, why) => format!("no answer -- {}", why.as_deref().unwrap_or("no reason recorded")),
            };
            format!("{}  {:<10} {}", snap.at.format("%Y-%m-%d %H:%M:%S"), snap.point.as_str(), what)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `7d`, `12h`, `30m`, a date (`2026-09-01`, midnight UTC) or RFC 3339.
fn parse_when(text: &str, now: chrono::DateTime<chrono::Utc>) -> Result<chrono::DateTime<chrono::Utc>> {
    let text = text.trim();
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(text) {
        return Ok(t.with_timezone(&chrono::Utc));
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return Ok(d.and_hms_opt(0, 0, 0).expect("midnight exists").and_utc());
    }
    if let Some(days) = text.strip_suffix('d').and_then(|n| n.trim().parse::<i64>().ok()) {
        return Ok(now - chrono::Duration::days(days));
    }
    let seconds = parse_duration_seconds(text)
        .map_err(|_| anyhow!("{text:?} is not a time: use 7d, 12h, 2026-09-01 or RFC 3339"))?;
    Ok(now - chrono::Duration::seconds(seconds as i64))
}

fn entries_text(entries: &[factory_core::task::TaskEntry]) -> String {
    if entries.is_empty() {
        return "no entries".into();
    }
    entries
        .iter()
        .map(|e| {
            format!(
                "{}  {:<8} {:<12} {}",
                e.at.format("%H:%M:%S"),
                e.source,
                e.kind,
                e.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn detail(t: &Task) -> String {
    let mut s = format!(
        "{}\n  title      {}\n  status     {}\n  scope      {}\n  agent      {} on {}\n  created    {}\n",
        t.id,
        t.title,
        t.status.as_str(),
        t.scope,
        t.agent,
        t.runtime,
        t.created_at.to_rfc3339(),
    );
    if let Some(category) = &t.category {
        s.push_str(&format!("  category   {category}\n"));
    }
    if let Some(sched) = &t.schedule {
        let paused = if t.schedule_paused { " (paused)" } else { "" };
        s.push_str(&format!("  schedule   {}{paused}\n", describe_schedule(sched)));
        s.push_str(&format!(
            "  retry      {}\n",
            t.retry.map(describe_retry).unwrap_or_else(|| "(daemon default)".into())
        ));
    }
    if let Some(next) = t.next_run_at {
        s.push_str(&format!("  next run   {}\n", next.to_rfc3339()));
    }
    if let Some((wait, budget)) = t.slot_wait.as_ref().and_then(|wait| Some((wait, wait.budget.as_ref()?))) {
        s.push_str(&format!(
            "  held       by the budget of {} since {}; starts at {}, or after `factory budget release --task {}`\n",
            budget.scope,
            wait.since.to_rfc3339(),
            budget.until.to_rfc3339(),
            t.id
        ));
    } else if let Some(wait) = &t.slot_wait {
        s.push_str(&format!("  waiting    for a {} slot since {}", wait.agent, wait.since.to_rfc3339()));
        if let Some(why) = &wait.stuck {
            s.push_str(&format!("; this will not clear by itself: {why}"));
        }
        s.push('\n');
    }
    // The one thing `AGENTS.md` warns loudest about getting wrong: a task
    // sitting `pending` on a stale `error` from an attempt a retry already
    // superseded. Surfaced here, right next to `next run`, so a retry in
    // flight is visible from `factory task show` alone -- no daemon log
    // needed to notice a scheduled run failed and is being tried again.
    if let Some(retry) = &t.pending_retry {
        s.push_str(&format!(
            "  retrying   attempt {} queued, resuming the regular schedule at {} once it settles\n",
            retry.attempts,
            retry.resume_at.to_rfc3339(),
        ));
    }
    if let Some(f) = t.failure.as_ref().filter(|_| t.has_failed()) {
        let kind = f.kind.map_or("unclassified", |k| k.as_str());
        let attempt = f.attempt.map(|a| format!("attempt {a} ")).unwrap_or_default();
        s.push_str(&format!(
            "  failed     {attempt}{kind} at {} -- run it again, or close it with a reason\n",
            f.at.to_rfc3339()
        ));
    }
    if let Some(reason) = t.close_reason() {
        let mut line = format!("  closed     {}", reason.label());
        if let Some(c) = &t.closure {
            if let Some(other) = &c.duplicate_of {
                line.push_str(&format!(" of {other}"));
            }
            line.push_str(&format!(" by {} at {}", c.by, c.at.to_rfc3339()));
            if let Some(note) = &c.note {
                line.push_str(&format!(": {note}"));
            }
        }
        s.push_str(&line);
        s.push('\n');
    }
    if let Some(estimate) = t.effective_estimate() {
        s.push_str(&format!(
            "  estimate   {}s / {}s / {}s",
            estimate.time.low, estimate.time.expected, estimate.time.high
        ));
        if let Some(cost) = estimate.cost {
            s.push_str(&format!("; {} / {} / {}", fmt_usd(cost.low), fmt_usd(cost.expected), fmt_usd(cost.high)));
        }
        if let Some(origin) = &t.estimate_origin {
            let who = match (origin.from, origin.by_agent) {
                (factory_core::task::EstimateFrom::Given, true) => "given by an agent",
                (factory_core::task::EstimateFrom::Given, false) => "given",
                _ => origin.reason.as_deref().unwrap_or(origin.from.as_str()),
            };
            let filled = if origin.filled { "; filled in, it had none" } else { "" };
            s.push_str(&format!(" ({who}{filled})"));
        }
        s.push('\n');
    }
    if t.worktree {
        s.push_str("  worktree   yes, a fresh one before each run\n");
    }
    if t.knowledge_hints {
        s.push_str("  knowledge  matching pages handed to each run\n");
    }
    if let Some(channel) = &t.deliver {
        s.push_str(&format!("  delivers   its result to {channel}, approved by the owner\n"));
    }
    if t.runs > 0 {
        s.push_str(&format!("  runs       {}\n", t.runs));
    }
    if let Some(v) = t.ack_timeout_seconds {
        s.push_str(&format!("  ack after  {v}s\n"));
    }
    if let Some(v) = t.timeout_seconds {
        s.push_str(&format!("  timeout    {v}s\n"));
    }
    if let Some(v) = t.blocked_timeout_seconds {
        s.push_str(&format!("  blocked    {v}s\n"));
    }
    if !t.labels.is_empty() {
        let labels: Vec<String> = t.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
        s.push_str(&format!("  labels     {}\n", labels.join(" ")));
    }
    if !t.instructions.trim().is_empty() {
        s.push_str(&format!("\n{}\n", t.instructions.trim()));
    }
    if let Some(r) = &t.result {
        s.push_str(&format!("\nresult:\n{r}\n"));
    }
    if let Some(e) = &t.error {
        s.push_str(&format!("\nerror:\n{e}\n"));
    }
    s.trim_end().to_string()
}

fn describe_schedule(s: &Schedule) -> String {
    match s {
        Schedule::Cron(cron) => format!("cron {}", cron.describe()),
        Schedule::Every { seconds } => format!("every {seconds}s"),
    }
}

fn describe_retry(p: RetryPolicy) -> String {
    match p {
        RetryPolicy::None => "none".into(),
        RetryPolicy::Backoff { max_attempts, backoff_seconds } => {
            format!("{max_attempts}x{backoff_seconds}s")
        }
    }
}

fn describe_event(e: &Event) -> String {
    match e {
        Event::ImportantDatesUpdated { .. } => "important dates refreshed".into(),
        Event::SessionsObserved { .. } => "the sessions on this host changed".into(),
        Event::DaemonStarted { instance, .. } => format!("daemon up: {instance}"),
        Event::TaskCreated { task } => format!("created  {}", one_line(task)),
        Event::TaskUpdated { task } => format!("updated  {}", one_line(task)),
        Event::TaskDeleted { id } => format!("deleted  {id}"),
        Event::WorkflowCreated { workflow } => format!("workflow created  {}", workflow.name),
        Event::WorkflowUpdated { workflow } => format!("workflow updated  {} r{}", workflow.name, workflow.revision),
        Event::WorkflowDeleted { id } => format!("workflow deleted  {id}"),
        Event::WorkflowRunUpdated { run } => format!("workflow run  {}  {:?}", run.id, run.status),
        Event::BenchRunUpdated { run } => format!(
            "bench run  {}  {}  {}/{} settled",
            run.id,
            run.dataset,
            run.attempts.iter().filter(|a| a.left_out.is_none() && a.verdict.is_some()).count(),
            run.attempts.iter().filter(|a| a.left_out.is_none()).count(),
        ),
        Event::TaskEntry { id, entry } => format!(
            "entry    {}  {:<8} {}",
            &id[..8.min(id.len())],
            entry.source,
            entry.message
        ),
        Event::RunStarted { run } => format!("run      {}", run_line(run)),
        Event::RunUpdated { run } => format!("run      {}", run_line(run)),
        Event::AgentUpdated { agent } => {
            format!("agent    {}  {}", agent.id, agent.state.as_str())
        }
        Event::AgentRemoved { id } => format!("agent    {id}  removed"),
        Event::AgentConfigured { scope, name } => {
            format!("agent    {scope}/{name}  configured")
        }
        Event::AgentDeleted { scope, name } => {
            format!("agent    {scope}/{name}  deleted")
        }
        Event::AgentScaled { scope, name, previous, wanted, by, .. } => {
            format!("agent    {scope}/{name}  scaled {previous} -> {wanted} by {by}")
        }
        Event::AgentMaxSessionsSet { scope, name, max_sessions, by, .. } => {
            format!("agent    {scope}/{name}  max_sessions {max_sessions} by {by}")
        }
        Event::AgentRenamed { scope, from, to } => {
            format!("agent    {scope}/{from}  renamed {to}")
        }
        Event::RolesChanged { scope, name } => {
            format!("role     {name} in {scope}  changed")
        }
        Event::DashboardChanged { scope } => {
            format!("dashboard {scope}  changed")
        }
        Event::PolicyChanged { scope, control } => {
            format!("policy   {control} in {scope}  changed")
        }
        Event::GoalsChanged { kr } => {
            format!("goals    {kr}  checked in")
        }
        Event::QualityChanged { profiles } => {
            format!("quality  profiles changed ({})", profiles.join(", "))
        }
        Event::BackupCompleted { snapshot } => {
            format!("backup   {}  completed ({} files)", snapshot.name, snapshot.files)
        }
        Event::BackupFailed { reason, .. } => format!("backup   failed: {reason}"),
        Event::BackupVerified { verification } => format!(
            "backup   {}  verified {}",
            verification.snapshot,
            if verification.ok { "ok" } else { "FAILED" }
        ),
        Event::DeploymentUpdated { deployment: d } => {
            format!("deploy   {} to {}  {}  ({})", short(&d.release.commit), d.environment, d.status.as_str(), d.id)
        }
        Event::EnvironmentStatusChanged { environment, status, .. } => {
            format!("env      {environment}  {}", env_status(*status))
        }
        Event::AgentActivity {
            subject, status, ..
        } => format!("activity {subject}  {}", status.as_str()),
    }
}

/// Human-readable unless `--json`, and never silently empty: a payload the
/// formatter does not know about is printed as JSON rather than swallowed.
fn print<F>(payload: &Payload, json: bool, human: F) -> Result<()>
where
    F: Fn(&Payload) -> Option<String>,
{
    if json {
        println!("{}", serde_json::to_string_pretty(payload)?);
        return Ok(());
    }
    match human(payload) {
        Some(text) => {
            if !text.is_empty() {
                println!("{text}");
            }
            Ok(())
        }
        None => match payload {
            Payload::Ok => Ok(()),
            other => {
                println!("{}", serde_json::to_string_pretty(other)?);
                Ok(())
            }
        },
    }
}

#[cfg(test)]
mod tests {
    fn bench_run(attempts: Vec<BenchAttempt>) -> BenchRun {
        let mut dataset = factory_core::dataset::Dataset::new("demo", None);
        dataset.revision = 3;
        let mut run = BenchRun::of_version("8f16d6d2-0000-0000-0000-000000000000".into(), &dataset, chrono::Utc::now());
        let mut agents: Vec<String> = attempts.iter().map(|a| a.agent.clone()).collect();
        agents.dedup();
        run.additions.push(factory_core::bench::BenchAddition {
            id: "one".into(),
            agents,
            attempts_per_case: 1,
            concurrency: 2,
            note: Some("after the prompt fix".into()),
            status: factory_core::bench::BenchRunStatus::Done,
            started_at: "2026-11-01T10:00:00Z".parse().unwrap(),
            ended_at: None,
        });
        run.attempts = attempts;
        run
    }

    fn bench_attempt(agent: &str, n: u32, verdict: Option<Verdict>) -> BenchAttempt {
        let mut a = BenchAttempt::pending(format!("a-{agent}-{n}"), "boundary".into(), agent.into(), n);
        a.task_id = Some(format!("task-{agent}-{n}"));
        a.run_id = verdict.map(|_| format!("run-{agent}-{n}"));
        a.addition = "one".into();
        a.verdict = verdict;
        a
    }

    /// #381: `bench show` says which attempts were judged on a blocked
    /// report, and says nothing of the kind for the others.
    #[test]
    fn bench_show_names_an_attempt_judged_on_a_blocked_report() {
        let mut blocked = bench_attempt("first", 1, Some(Verdict::Pass));
        blocked.reported = Some("blocked".into());
        let run = bench_run(vec![blocked, bench_attempt("second", 1, Some(Verdict::Pass))]);
        let text = bench_run_detail(&run, &[]);
        let attempts = text.split("ATTEMPTS").nth(1).unwrap();
        let (first, second) = attempts.split_once("second").unwrap();
        assert!(first.contains("judged on a blocked report"), "{text}");
        assert!(!second.contains("blocked"), "{text}");
    }

    /// Who was added, when and with which settings; what is not in the
    /// results stands apart and says why.
    #[test]
    fn bench_show_lists_every_start_and_sets_replaced_attempts_apart() {
        let mut replaced = bench_attempt("x", 1, Some(Verdict::Error));
        replaced.left_out = Some(factory_core::bench::LeftOut::Replaced { by: "a-x-2".into() });
        let mut run = bench_run(vec![replaced, bench_attempt("x", 2, Some(Verdict::Pass))]);
        run.merged_from = vec!["an-older-run".into()];
        let text = bench_run_detail(&run, &run.results());
        assert!(text.contains("dataset    demo@3"), "{text}");
        assert!(text.contains("progress   1/1 settled"), "{text}");
        assert!(text.contains("merged     from an-older-run"), "{text}");
        assert!(text.contains("2026-11-01 10:00 UTC  done      x  attempts=1 concurrency=2  after the prompt fix"), "{text}");
        let (kept, apart) = text.split_once("NOT IN THE RESULTS").unwrap();
        assert!(kept.contains("#2") && !kept.contains("#1 "), "{text}");
        assert!(apart.contains("#1") && apart.contains("replaced by a later attempt"), "{text}");
        assert!(bench_run_line(&run).ends_with("1/1 settled"), "{}", bench_run_line(&run));
        assert!(!bench_run_detail(&bench_run(vec![bench_attempt("x", 1, None)]), &[]).contains("NOT IN THE RESULTS"));
    }

    #[test]
    fn bench_clean_says_what_it_left_alone() {
        let run = bench_run(vec![bench_attempt("done", 1, Some(Verdict::Pass)), bench_attempt("slow", 1, None)]);
        assert_eq!(
            bench_clean_text(&run, None),
            "cleaned the worktrees of done in demo@3; slow still going, left alone"
        );
        assert_eq!(bench_clean_text(&run, Some("done")), "cleaned the worktrees of done in demo@3");
    }

    #[test]
    fn bench_takes_a_note_and_an_agent_to_cancel_or_clean_and_compose_is_gone() {
        let parse = |args: &[&str]| {
            let cli = Cli::try_parse_from(["factory", "bench"].iter().chain(args)).ok()?;
            match cli.command {
                Command::Bench { cmd } => cmd,
                _ => None,
            }
        };
        assert!(matches!(
            parse(&["run", "demo", "--agent", "x", "--note", "why"]),
            Some(BenchCmd::Run { note: Some(n), attempts: 1, concurrency: 1, .. }) if n == "why"
        ));
        assert!(matches!(parse(&["cancel", "r1", "--agent", "x"]), Some(BenchCmd::Cancel { agent: Some(a), .. }) if a == "x"));
        assert!(matches!(parse(&["cancel", "r1"]), Some(BenchCmd::Cancel { agent: None, .. })));
        assert!(matches!(
            parse(&["clean", "r1", "r2", "--agent", "x"]),
            Some(BenchCmd::Clean { ids, agent: Some(_) }) if ids == ["r1", "r2"]
        ));
        assert!(parse(&["compose", "demo", "--from", "r1"]).is_none());
    }

    #[test]
    fn policy_templates_and_template_show_and_skeleton_parse_and_render_the_selection() {
        let cli = Cli::try_parse_from(["factory", "policy", "templates"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Policy {
                command: Some(PolicyCmd::Templates),
                ..
            }
        ));
        let cli = Cli::try_parse_from([
            "factory", "policy", "template", "show", "cra", "--scope", "irrlicht",
        ])
        .unwrap();
        let Command::Policy {
            command:
                Some(PolicyCmd::Template {
                    cmd: TemplateCmd::Show { name, scope },
                }),
            ..
        } = cli.command
        else {
            panic!("template show")
        };
        assert_eq!((name.as_str(), scope.as_deref()), ("cra", Some("irrlicht")));
        let cli = Cli::try_parse_from([
            "factory",
            "policy",
            "template",
            "skeleton",
            "cra",
            "--framework",
            "cra-product",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Policy {
                command: Some(PolicyCmd::Template {
                    cmd: TemplateCmd::Skeleton { .. }
                }),
                ..
            }
        ));
        assert!(
            Cli::try_parse_from(["factory", "policy", "template", "show"]).is_err(),
            "a name is required"
        );

        let templates: Vec<factory_core::protocol::TemplateSummary> = serde_json::from_value(serde_json::json!([
            {"template": "cra", "title": "Cyber Resilience Act", "kind": "regulation", "controls": 12, "used_by": ["irrlicht"]},
            {"template": "iso27001", "title": "ISO/IEC 27001", "kind": "standard", "controls": 20}
        ]))
        .unwrap();
        let text = policy_templates_text(&templates);
        assert!(
            text.contains("cra") && text.contains("used by irrlicht"),
            "{text}"
        );
        assert!(text.contains("used by no scope"), "{text}");
        assert_eq!(
            policy_templates_text(&[]),
            "no templates in .factory/policies/templates/"
        );

        let view: factory_core::protocol::TemplateView = serde_json::from_value(serde_json::json!({
            "template": {"template": "cra", "title": "Cyber Resilience Act", "kind": "regulation",
                "controls": [{"id": "sbom", "title": "SBOM"}, {"id": "hw", "title": "Hardware"}, {"id": "cvd", "title": "Disclosure"}]},
            "scopes": [
                {"scope": "irrlicht", "framework": "cra", "controls": [
                    {"id": "sbom", "title": "SBOM", "selection": "selected"},
                    {"id": "hw", "title": "Hardware", "selection": "not_applicable", "rationale": "No hardware ships"},
                    {"id": "cvd", "title": "Disclosure", "selection": "not_selected"}
                ]},
                {"scope": "projects", "controls": []}
            ]
        }))
        .unwrap();
        let text = policy_template_text(&view);
        assert!(
            text.starts_with("cra  Cyber Resilience Act  [regulation]  3 control(s)"),
            "{text}"
        );
        assert!(text.contains("irrlicht (policy cra)"), "{text}");
        assert!(text.contains("sbom") && text.contains("selected"), "{text}");
        assert!(text.contains("n/a: No hardware ships"), "{text}");
        assert!(text.contains("not selected"), "{text}");
        assert!(
            text.contains("projects (no policy from this template)"),
            "{text}"
        );
        let skeleton = policy::skeleton(&view.template, Some("cra-product"));
        assert!(
            skeleton.contains("framework: cra-product\ntemplate: cra\n"),
            "{skeleton}"
        );
        assert!(skeleton.contains("  - id: hw "), "{skeleton}");
    }

    #[test]
    fn notify_takes_a_channel_a_text_and_files_and_never_a_recipient() {
        let cli = Cli::try_parse_from(["factory", "notify", "owner-telegram", "Radar: 2 neue CFPs", "--file", "out/a.html", "--file", "b.pdf"]).unwrap();
        let Command::Notify { channel, text, files, .. } = cli.command else { panic!("notify") };
        assert_eq!((channel.as_str(), text.as_str()), ("owner-telegram", "Radar: 2 neue CFPs"));
        assert_eq!(files, vec![PathBuf::from("out/a.html"), PathBuf::from("b.pdf")]);
        for extra in ["--chat", "--to", "--recipient"] {
            assert!(Cli::try_parse_from(["factory", "notify", "owner-telegram", "hi", extra, "42"]).is_err(), "{extra}");
        }
        assert!(Cli::try_parse_from(["factory", "notify", "owner-telegram"]).is_err(), "a text is required");
    }

    #[test]
    fn notify_owner_takes_a_class_and_a_key() {
        let cli = Cli::try_parse_from(["factory", "notify", "owner", "2 new", "--class", "question", "--key", "radar"]).unwrap();
        let Command::Notify { class, key, .. } = cli.command else { panic!("notify") };
        assert_eq!((class, key.as_deref()), (Some(factory_core::owner_messages::Class::Question), Some("radar")));
        assert!(Cli::try_parse_from(["factory", "notify", "owner", "2 new", "--class", "loud"]).is_err());
    }

    const NOTIFICATIONS: &str = "quiet_hours: { from: \"21:00\", until: \"08:00\" }\nrules:\n- match: { kind: server, scope: demo }\n  class: urgent\n\
                                 routes:\n  question: { channel: phone }\n  update: { channel: desk, send: { every: 4h } }\n";

    #[test]
    fn notifications_set_reads_the_block_with_or_without_its_own_line() {
        let bare = notifications_block(NOTIFICATIONS).unwrap();
        let indented: String = NOTIFICATIONS.lines().map(|l| format!("  {l}\n")).collect();
        assert_eq!(notifications_block(&format!("notifications:\n{indented}")).unwrap(), bare);
        assert!(notifications_block("routes: { question: { chanel: phone } }").unwrap_err().to_string().contains("chanel"));

        assert!(Cli::try_parse_from(["factory", "notifications", "set"]).is_err(), "nothing said is not `off`");
        assert!(Cli::try_parse_from(["factory", "notifications", "set", "--off"]).is_ok());
    }

    #[test]
    fn notifications_shows_every_class_with_its_defaults_and_what_has_no_effect_yet() {
        use factory_core::owner_messages::Class;
        use factory_core::protocol::{ChannelView, NotificationsView, RouteView};
        let block = notifications_block(NOTIFICATIONS).unwrap();
        let view = NotificationsView {
            routes: Class::ALL.map(|class| RouteView { class, route: block.route(class) }).to_vec(),
            channels: vec![ChannelView {
                name: "desk".into(),
                kind: "telegram".into(),
                inbound: false,
                sensitive: factory_core::channels::Sensitive::Reduced,
                buttons: false,
                files: true,
                bridge: None,
            }],
            sensitive: vec!["private".into()],
            without_effect: vec!["manager_first".into()],
            version: String::new(),
            choices: Default::default(),
            notifications: Some(block),
        };
        let text = notifications_text(&Payload::Notifications { notifications: view }).unwrap();
        let row = |class: &str| text.lines().find(|l| l.starts_with(class)).unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(row("urgent"), "urgent phone -- at once ignored every 1h, 3 time(s)");
        assert_eq!(row("update"), "update desk -- every 4h respected never");
        for part in ["Quiet hours: 21:00 to 08:00 (UTC)", "kind server, scope demo -> urgent", "told nothing of private", "nothing acts on it yet: manager_first"] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn the_list_names_a_settled_message_by_its_key_and_says_why_one_did_not_go() {
        let message = |title: &str, more: serde_json::Value| {
            let mut value = serde_json::json!({
                "id": "m", "class": "question", "state": "waiting", "created_at": "2026-11-02T09:00:00Z", "digest": "d",
                "item": { "key": "server:shop", "kind": "server", "source": "environments", "class": "urgent", "title": title, "text": "",
                          "href": "", "since": "2026-11-02T09:00:00Z" } });
            value.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            serde_json::from_value(value).unwrap()
        };
        let text = owner_messages_text(&Payload::OwnerMessages {
            messages: vec![
                message("shop is down", serde_json::json!({ "due_at": "2026-11-02T09:05:00Z", "error": "chat not found\nand more" })),
                message("", serde_json::json!({ "state": "settled", "settled_at": "2026-11-02T10:00:00Z", "settled_by": "source" })),
            ],
            total: None,
        })
        .unwrap();
        for part in ["shop is down", "goes at 2026-11-02 09:05 UTC; last try failed: chat not found\n", "server:shop", "settled at 2026-11-02 10:00 UTC (source)"] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn the_list_says_what_the_manager_did_and_by_which_id_to_answer() {
        let message = |turn: serde_json::Value| {
            let value = serde_json::json!({
                "id": "0123456789abcdef", "class": "question", "state": "waiting", "created_at": "2026-11-02T09:00:00Z", "digest": "d", "manager": turn,
                "item": { "key": "server:shop", "kind": "server", "source": "environments", "class": "urgent", "title": "shop is down", "text": "",
                          "href": "", "since": "2026-11-02T09:00:00Z" } });
            owner_messages_text(&Payload::OwnerMessages { messages: vec![serde_json::from_value(value).unwrap()], total: None }).unwrap()
        };
        let at = "2026-11-02T09:00:00Z";
        for (turn, said) in [
            (serde_json::json!({ "since": at }), "the manager gets it with the next batch"),
            (serde_json::json!({ "since": at, "task_id": "abcdef0123456789" }), "the manager has it since 2026-11-02 09:00 UTC (task abcdef01)"),
            (serde_json::json!({ "since": at, "outcome": { "decision": "settled", "at": at, "reason": "restarted it" } }), "the manager settled it: restarted it"),
            (serde_json::json!({ "since": at, "outcome": { "decision": "undecided", "at": at, "because": "time_up" } }), "the manager did not decide it"),
        ] {
            let text = message(turn);
            assert!(text.starts_with("01234567 question") && text.contains(said), "{said}: {text}");
        }
    }

    #[test]
    fn a_decision_settles_or_escalates_one_of_the_things_it_holds() {
        let parse = |args: &[&str]| Cli::try_parse_from(["factory", "decision"].iter().chain(args)).map(|cli| cli.command);
        match parse(&["settle", "0a1b2c3d", "--reason", "restarted it"]).unwrap() {
            Command::Decision(DecisionCmd::Settle { item, reason, .. }) => assert_eq!((item.as_deref(), reason.as_str()), (Some("0a1b2c3d"), "restarted it")),
            _ => panic!("settle"),
        }
        assert!(parse(&["settle", "0a1b2c3d"]).is_err(), "a reason is part of it");
        match parse(&["escalate", "0a1b2c3d", "--reason", "r", "--tried", "t", "--why", "money", "--recommend", "x", "--option", "a", "--option", "b"]).unwrap() {
            Command::Decision(DecisionCmd::Escalate { item, why, .. }) => {
                assert_eq!((item.as_deref(), why), (Some("0a1b2c3d"), Some(factory_core::owner_messages::Why::Money)))
            }
            _ => panic!("escalate"),
        }
        let refused = Cli::try_parse_from(["factory", "decision", "escalate", "--reason", "r", "--why", "because"]).err().unwrap().to_string();
        assert!(refused.contains("money, people, legal, secret, irreversible, sensitive or preference"), "{refused}");
    }

    #[test]
    fn an_owner_message_is_answered_by_its_id_and_a_rule_taken_back_by_its_own() {
        match Cli::try_parse_from(["factory", "notifications", "answer", "0a1b2c3d", "--pick", "1,3", "--always"]).unwrap().command {
            Command::Notifications { command: Some(NotificationsCmd::Answer { id, text, pick, always }) } => {
                assert_eq!((id.as_str(), text, picked(&pick).unwrap(), always), ("0a1b2c3d", None, vec![0, 2], true))
            }
            _ => panic!("answer"),
        }
        assert!(Cli::try_parse_from(["factory", "notifications", "answer", "0a1b2c3d"]).is_err(), "nothing was said");
        assert!(matches!(Cli::try_parse_from(["factory", "rule", "withdraw", "aaaa"]).unwrap().command, Command::Rule(RuleCmd::Withdraw { id }) if id == "aaaa"));
        let rules = factory_core::protocol::StandingRules {
            policy: Some("/srv/policy.md".into()),
            kept_out: Vec::new(),
            rules: vec![serde_json::from_value(serde_json::json!({ "id": "aaaa1111", "date": "2026-11-02", "scope": "demo", "asked": "Which region?", "answer": "Frankfurt" })).unwrap()],
        };
        let text = rules_text(&Payload::Rules { rules }).unwrap();
        for part in ["/srv/policy.md", "aaaa1111  2026-11-02, scope demo", "asked:  Which region?", "always: Frankfurt"] {
            assert!(text.contains(part), "{part}: {text}");
        }
    }

    #[test]
    fn notify_files_are_made_absolute_and_checked_for_telegrams_limit_before_anything_is_sent() {
        let dir = std::env::temp_dir().join(format!("factory-cli-notify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let small = dir.join("report.html");
        std::fs::write(&small, "<p>hi</p>").unwrap();
        let paths = notify_files(std::slice::from_ref(&small)).unwrap();
        assert_eq!(paths, vec![small.display().to_string()]);
        assert!(notify_files(&[PathBuf::from("no-such-report.html")]).unwrap_err().to_string().contains("--file no-such-report.html"));
        let big = dir.join("big.bin");
        std::fs::File::create(&big).unwrap().set_len(factory_core::channels::DOCUMENT_LIMIT + 1).unwrap();
        assert!(notify_files(&[big]).unwrap_err().to_string().contains("at most 50 MB"));
        assert!(notify_files(std::slice::from_ref(&dir)).unwrap_err().to_string().contains("not a regular file"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deliver_is_given_on_create_and_moved_or_withdrawn_on_edit() {
        let cli = Cli::try_parse_from([
            "factory", "task", "create", "Konferenz-Radar", "--scope", "conferenz-radar", "--schedule", "0 9 * * 1",
            "--timezone", "Europe/Berlin", "--no-worktree", "--deliver", "owner-telegram",
        ])
        .unwrap();
        let Command::Task(TaskCmd::Create { deliver, .. }) = cli.command else { panic!("task create") };
        assert_eq!(deliver.as_deref(), Some("owner-telegram"));
        let cli = Cli::try_parse_from(["factory", "task", "edit", "t1", "--no-deliver"]).unwrap();
        assert!(matches!(cli.command, Command::Task(TaskCmd::Edit { no_deliver: true, deliver: None, .. })));
        assert!(Cli::try_parse_from(["factory", "task", "edit", "t1", "--deliver", "a", "--no-deliver"]).is_err());
    }

    #[test]
    fn offline_recovery_cli_requires_explicit_reported_fields_and_keeps_unknown_checks_optional() {
        let cli = Cli::try_parse_from(["factory", "--root", "/tmp/instance", "recovery-journal", "start", "--scope", "demo",
            "--env", "prod", "--source", "ensure.sh", "--actor", "operator", "--reason", "not running", "--command", "restart installed"]).unwrap();
        assert!(matches!(cli.command, Command::RecoveryJournal(RecoveryJournalCmd::Start { .. })));
        let cli = Cli::try_parse_from(["factory", "--root", "/tmp/instance", "recovery-journal", "finish", "uuid", "--exit-code", "1"]).unwrap();
        assert!(matches!(cli.command, Command::RecoveryJournal(RecoveryJournalCmd::Finish { local_http: None, network_routes: None, .. })));
        assert!(Cli::try_parse_from(["factory", "recovery-journal", "finish", "uuid", "--exit-code", "999"]).is_err());
    }

    #[test]
    fn start_takes_a_scope_and_name_or_one_instances_id() {
        let start = |scope: &str, name: Option<&str>, instance| start_request(scope.into(), name.map(Into::into), instance);
        let parts = |r: Request| match r {
            Request::AgentStart { scope, name, instance } => (scope, name, instance),
            other => panic!("{other:?}"),
        };
        assert_eq!(parts(start("demo", Some("watcher"), None).unwrap()), ("demo".into(), "watcher".into(), None));
        assert_eq!(parts(start("demo", Some("watcher"), Some(2)).unwrap()), ("demo".into(), "watcher".into(), Some(2)));
        assert_eq!(parts(start("projects/demo/watcher#2", None, None).unwrap()), ("projects/demo".into(), "watcher".into(), Some(2)));
        assert_eq!(parts(start("demo/watcher", None, None).unwrap()), ("demo".into(), "watcher".into(), Some(1)), "a bare id is #1");
        assert!(start("demo/watcher#2", None, Some(3)).unwrap_err().to_string().contains("not both"));
        assert!(start("demo", Some("watcher"), Some(0)).is_err());
        assert!(start("watcher", None, None).unwrap_err().to_string().contains("<scope>/<name>[#n]"));
        // The CLI spells it out the same way.
        let cli = Cli::try_parse_from(["factory", "agent", "start", "demo", "watcher", "--instance", "2"]).unwrap();
        assert!(matches!(cli.command, Command::Agent(AgentCmd::Start { instance: Some(2), .. })));
        let cli = Cli::try_parse_from(["factory", "agent", "attach", "demo/watcher#2", "--print"]).unwrap();
        assert!(matches!(cli.command, Command::Agent(AgentCmd::Attach { print: true, ref id }) if id == "demo/watcher#2"));
    }

    #[test]
    fn restart_takes_one_instances_id_and_a_fresh_flag() {
        let cli = Cli::try_parse_from(["factory", "--root", "/tmp/instance", "agent", "restart", "demo/watcher#2"]).unwrap();
        assert!(matches!(cli.command, Command::Agent(AgentCmd::Restart { fresh: false, ref id }) if id == "demo/watcher#2"));
        let cli = Cli::try_parse_from(["factory", "agent", "restart", "demo/watcher", "--fresh"]).unwrap();
        assert!(matches!(cli.command, Command::Agent(AgentCmd::Restart { fresh: true, .. })));
        assert!(Cli::try_parse_from(["factory", "agent", "restart"]).is_err(), "an id is required");
        // What business-factory's nightly refresh asks before it restarts
        // anything: help that exits 0 is how it learns the command exists.
        let help = Cli::try_parse_from(["factory", "agent", "restart", "--help"]).err().unwrap();
        assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        assert_eq!(help.exit_code(), 0);
        assert!(help.to_string().contains("busy"), "{help}");
    }

    #[test]
    fn attach_runs_the_command_only_against_a_local_socket() {
        let socket = client::Endpoint::Socket(PathBuf::from("/tmp/f/.factory/factory.sock"));
        let http = client::Endpoint::Http(client::HttpUrl::parse("http://127.0.0.1:8787").unwrap());
        assert!(attach_runs_here(&socket, false, false));
        assert!(!attach_runs_here(&socket, false, true), "--print");
        assert!(!attach_runs_here(&socket, true, false), "--json is data");
        assert!(!attach_runs_here(&http, false, false), "--url prints instead");
    }

    #[test]
    fn factory_agents_lists_each_instance_of_a_two_shell_standing_agent() {
        let now = chrono::Utc::now();
        let agent: factory_core::protocol::AgentView = serde_json::from_value(serde_json::json!({
            "id": "demo/watcher", "name": "watcher", "adapter": "shell", "description": "", "source": "builtin",
            "lifetime": "permanent", "role": "worker", "sandbox": "none", "autostart": true, "state": "ready",
            "is_default": false, "declared": true, "deletable": true, "active": [], "wanted": 2,
            "instances": [
                { "id": "demo/watcher", "instance": 1, "state": "ready", "session": "p1",
                  "started_at": now - chrono::Duration::minutes(125), "activity": "idle" },
                { "id": "demo/watcher#2", "instance": 2, "state": "stopped",
                  "stopped_by": "the owner", "stopped_at": now - chrono::Duration::seconds(40) },
            ],
        }))
        .unwrap();
        assert_eq!(
            instance_lines(&agent, now),
            "      #1   demo/watcher                 ready · up 2h 5m · idle\n\
             \x20     #2   demo/watcher#2               stopped by the owner 40s ago\n"
        );
        // A named harness's instance carries both commands: Factory's, and the
        // runtime's own underneath as the fallback.
        let mut named = agent.clone();
        named.instances[0].connect = Some("factory agent attach demo/watcher".into());
        named.instances[0].attach = Some("herdr --session factory agent attach factory-demo-watcher".into());
        named.instances[0].attended = Some("its terminal was open in Factory 3s ago".into());
        let lines = instance_lines(&named, now);
        assert!(lines.contains("           seen:    its terminal was open in Factory 3s ago\n"), "{lines}");
        assert!(lines.contains("           connect: factory agent attach demo/watcher\n"), "{lines}");
        assert!(lines.contains("           herdr:   herdr --session factory agent attach factory-demo-watcher\n"), "{lines}");
        assert_eq!(uptime(now - chrono::Duration::hours(50), now), "2d 2h");
    }

    #[test]
    fn agent_harness_needs_a_harness_or_the_word_for_going_back() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["factory", "agent", "harness"], args].concat());
        let cli = parse(&["demo/w#2", "codex", "--model", "gpt-6-sol"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Agent(AgentCmd::Harness { ref id, harness: Some(ref h), model: Some(ref m), config: false, force: false })
                if id == "demo/w#2" && h == "codex" && m == "gpt-6-sol"
        ));
        assert!(matches!(
            parse(&["demo/w", "--config", "--force"]).unwrap().command,
            Command::Agent(AgentCmd::Harness { harness: None, model: None, config: true, force: true, .. })
        ));
        // The id alone would throw a conversation away without being asked to.
        assert!(parse(&["demo/w"]).is_err());
        assert!(parse(&["demo/w", "--model", "opus"]).is_err());
        assert!(parse(&["demo/w", "codex", "--config"]).is_err());
    }

    #[test]
    fn a_scale_count_is_absolute_or_a_signed_change() {
        assert_eq!(scale_count("3").unwrap(), (Some(3), None));
        assert_eq!(scale_count("+1").unwrap(), (None, Some(1)));
        assert_eq!(scale_count("-2").unwrap(), (None, Some(-2)));
        assert!(scale_count("three").unwrap_err().to_string().contains("+1"));
        assert!(scale_count("+").is_err());
        // `-1` is the count, not a flag.
        let cli = Cli::try_parse_from(["factory", "agent", "scale", "root", "claude", "-1"]).unwrap();
        assert!(matches!(cli.command, Command::Agent(AgentCmd::Scale { ref instances, .. }) if instances == "-1"));
        let cli = Cli::try_parse_from(["factory", "agent", "max-sessions", "root", "claude", "3"]).unwrap();
        assert!(matches!(cli.command, Command::Agent(AgentCmd::MaxSessions { max_sessions: 3, .. })));
        assert!(Cli::try_parse_from(["factory", "agent", "max-sessions", "root", "claude"]).is_err(), "the limit is required");
        let cli = Cli::try_parse_from(["factory", "agent", "rename", "projects/factory", "Codex Builder", "reviewer"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Agent(AgentCmd::Rename { ref scope, ref from, ref to })
                if scope == "projects/factory" && from == "Codex Builder" && to == "reviewer"
        ));
    }


    #[test]
    fn a_new_password_is_asked_for_twice_and_never_taken_as_an_argument() {
        assert!(Cli::try_parse_from(["factory", "login", "set-password", "a long enough password"]).is_err());
        assert!(matches!(
            Cli::try_parse_from(["factory", "login", "set-password"]).unwrap().command,
            Command::Login(LoginCmd::SetPassword)
        ));
        let typed = |lines: &'static [&'static str]| {
            let mut lines = lines.iter();
            ask_new_password(move |_| Ok(lines.next().expect("asked once too often").to_string()))
        };
        assert_eq!(typed(&["correct horse battery", "correct horse battery"]).unwrap().reveal(), "correct horse battery");
        let error = typed(&["correct horse battery", "correct horse batterz"]).unwrap_err().to_string();
        assert!(error.contains("not the same") && !error.contains("horse"), "{error}");
        assert!(typed(&["short"]).unwrap_err().to_string().contains("at least 12"), "refused before it is asked again");
    }

    #[test]
    fn an_agent_declaration_is_read_as_yaml_or_json_and_a_stray_field_is_refused() {
        let dir = std::env::temp_dir().join(format!("factory-cli-declare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |text: &str| {
            let file = dir.join("agent.yaml");
            std::fs::write(&file, text).unwrap();
            agent_declaration(&file)
        };
        let yaml = read("name: reviewer\nharness: pi\nargs: [--model, local]\n").unwrap();
        assert_eq!((yaml.name().as_str(), yaml.harness.as_str(), yaml.args.len()), ("reviewer", "pi", 2));
        assert_eq!(read(r#"{"name": "reviewer", "harness": "pi"}"#).unwrap().name(), "reviewer");
        assert!(read("name: reviewer\nharness: pi\nmodle: x\n").unwrap_err().to_string().contains("modle"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn release_recording_accepts_an_explicit_producing_run_scope_and_comparison() {
        let parsed = Cli::try_parse_from(["factory", "release", "add", "--scope", "demo", "--commit", "sha",
            "--build-run", "build-id", "--build-scope", "source", "--compare-to", "base-sha"]).unwrap();
        let Command::Release(ReleaseCmd::Add { release, .. }) = parsed.command else { panic!("release add"); };
        let facts = release.facts().unwrap();
        assert_eq!(facts.build_run.as_deref(), Some("build-id"));
        assert_eq!(facts.build_scope.as_deref(), Some("source"));
        assert_eq!(facts.compare_to.as_deref(), Some("base-sha"));
        assert!(facts.changes.is_none(), "captured comparisons belong to the daemon, not the CLI");
        assert!(Cli::try_parse_from(["factory", "deploy", "start", "--env", "review", "--commit", "sha", "--build-run", "build-id"]).is_ok());
    }

    #[test]
    fn recovery_requires_a_reason_and_health_check_is_a_separate_command() {
        let parsed = Cli::try_parse_from(["factory", "recover", "production", "--reason", "restart installed system"]).unwrap();
        assert!(matches!(parsed.command, Command::Recover { environment, reason } if environment == "production" && reason == "restart installed system"));
        assert!(Cli::try_parse_from(["factory", "recover", "production"]).is_err());
        let parsed = Cli::try_parse_from(["factory", "environment-check", "production"]).unwrap();
        assert!(matches!(parsed.command, Command::EnvironmentCheck { environment } if environment == "production"));
    }

    #[test]
    fn environment_promotion_requires_a_deployment_selection_and_strict_start_is_explicit() {
        let parsed = Cli::try_parse_from(["factory", "promote", "staging", "--deployment", "verified-id"]).unwrap();
        assert!(matches!(parsed.command, Command::Promote { environment, deployment } if environment == "staging" && deployment == "verified-id"));
        assert!(Cli::try_parse_from(["factory", "promote", "staging"]).is_err());
        assert!(Cli::try_parse_from(["factory", "deploy", "start", "--env", "production", "--commit", "abc", "--strict-verification"]).is_ok());
        assert!(Cli::try_parse_from(["factory", "env", "production"]).is_ok(), "existing environment read syntax is unchanged");
    }

    #[test]
    fn provenance_cli_supports_repeated_artifacts_and_run_lookup() {
        let cli = Cli::try_parse_from([
            "factory",
            "task",
            "report",
            "t1",
            "--status",
            "done",
            "--artifact",
            "a.bin",
            "--artifact",
            "b.bin",
        ])
        .unwrap();
        match cli.command {
            Command::Task(TaskCmd::Report { artifacts, .. }) => {
                assert_eq!(artifacts, vec!["a.bin", "b.bin"])
            }
            _ => panic!("expected task report"),
        }
        assert!(
            Cli::try_parse_from(["factory", "task", "report", "t1", "--artifact", "a.bin"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["factory", "run", "provenance", "r1", "--json"]).is_ok());
    }
    #[test]
    fn corrective_measure_cli_requires_paired_flags_and_refuses_a_submission_mix() {
        let base = ["factory", "policy", "attest", "cra/art-14", "--scope", "demo", "--evidence", "fix"];
        let parse = |extra: &[&str]| Cli::try_parse_from(base.iter().copied().chain(extra.iter().copied()));
        assert!(parse(&["--corrective-item", "report:t1", "--available-at", "2026-10-01T09:00:00Z"]).is_ok());
        assert!(parse(&["--corrective-item", "report:t1"]).is_err());
        assert!(parse(&["--available-at", "2026-10-01T09:00:00Z"]).is_err());
        assert!(parse(&["--corrective-item", "report:t1", "--available-at", "not-a-date"]).is_err());
        assert!(parse(&["--corrective-item", "report:t1", "--available-at", "2026-10-01T09:00:00Z", "--clock-item", "report:t1", "--deadline", "final-report"]).is_err());
    }

    use super::*;

    fn write_temp(bytes: &[u8]) -> PathBuf {
        let path = std::env::temp_dir().join(format!("factory-cli-test-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    fn created(schedule: Option<factory_core::task::Schedule>) -> Task {
        let mut t = factory_core::adapter::store::task_from_new(
            NewTask { title: "t".into(), schedule, ..Default::default() },
            "demo".into(),
            "shell".into(),
            "herdr".into(),
        );
        t.id = "abc123".into();
        t
    }

    #[test]
    fn backup_restore_requires_a_snapshot_and_destination_and_prints_cutover_steps() {
        let cli = Cli::try_parse_from([
            "factory",
            "backup",
            "restore",
            "factory-backup-demo-20260925T030000Z.tar.zst",
            "--into",
            "/tmp/restored factory",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Backup {
                command: Some(BackupCmd::Restore { snapshot, into, identity: None })
            } if snapshot.ends_with(".tar.zst") && into == PathBuf::from("/tmp/restored factory")
        ));
        assert!(Cli::try_parse_from(["factory", "backup", "restore", "snapshot"]).is_err());

        // `#260`: three names, nothing else.
        assert!(matches!(
            Cli::try_parse_from(["factory", "power-mode"]).unwrap().command,
            Command::PowerMode { mode: None }
        ));
        assert!(matches!(
            Cli::try_parse_from(["factory", "power-mode", "high-performance"]).unwrap().command,
            Command::PowerMode { mode: Some(factory_core::protocol::PowerMode::HighPerformance) }
        ));
        for bad in ["3", "auto; rm", "", "high"] {
            assert!(Cli::try_parse_from(["factory", "power-mode", bad]).is_err(), "{bad:?}");
        }

        // Read-only until the rule is installed: the rule and its install
        // command are printed; mixed sources are both shown.
        use factory_core::protocol::{PowerMode, PowerModeReport, SudoersRule};
        let report = PowerModeReport {
            applicable: true,
            supported: PowerMode::ALL.to_vec(),
            ac: Some(PowerMode::HighPerformance),
            battery: Some(PowerMode::Automatic),
            permitted: Vec::new(),
            can_change: false,
            sudoers: SudoersRule {
                path: "/etc/sudoers.d/factory-pmset".into(),
                user: "factory".into(),
                rule: "factory ALL=(root) NOPASSWD: ...".into(),
                install: "sudo visudo -cf ...".into(),
                check: "sudo visudo -c".into(),
                admins: vec!["ingo".into()],
                user_is_admin: false,
            },
            notes: Vec::new(),
            changes: Vec::new(),
        };
        let text = power_mode_text(&Payload::HostPowerMode { report }).unwrap();
        assert!(text.starts_with("power mode: mixed"), "{text}");
        assert!(text.contains("AC          High performance"), "{text}");
        assert!(text.contains("battery     Automatic"), "{text}");
        assert!(text.contains("factory ALL=(root) NOPASSWD: ..."), "{text}");
        assert!(
            text.contains(
                "  install\n    1. Run this alone and enter ingo's password:\n         su - ingo\n    \
                 2. Then, in that shell, paste:\n         sudo visudo -cf ...\n    3. Then `exit`, and Refresh."
            ),
            "{text}"
        );

        let with_identity = Cli::try_parse_from([
            "factory",
            "backup",
            "restore",
            "factory-backup-demo-20260925T030000Z.tar.zst.age",
            "--into",
            "/tmp/restored",
            "--identity",
            "/tmp/key.txt",
        ])
        .unwrap();
        assert!(matches!(
            with_identity.command,
            Command::Backup { command: Some(BackupCmd::Restore { identity: Some(path), .. }) }
                if path == Path::new("/tmp/key.txt")
        ));

        let payload = Payload::BackupRestore {
            restoration: factory_core::backup::Restoration {
                snapshot: "snapshot.tar.zst".into(),
                into: "/tmp/restored factory".into(),
                files: 12,
                checks: vec![],
                duration_ms: 1500,
            },
        };
        let text = backup_restore_text(&payload).unwrap();
        assert!(text.contains("12 files -> /tmp/restored factory"), "{text}");
        assert!(text.contains("Nothing was switched or started"), "{text}");
        assert!(text.contains("factory-daemon --root '/tmp/restored factory' run"), "{text}");
        assert!(text.contains("factory --root '/tmp/restored factory' status"), "{text}");
    }

    /// `#152`: `--identity` is optional on `backup verify`, and absent by
    /// default so a plaintext snapshot's verify is unchanged.
    #[test]
    fn backup_verify_takes_an_optional_identity() {
        let cli = Cli::try_parse_from(["factory", "backup", "verify"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Backup { command: Some(BackupCmd::Verify { snapshot: None, identity: None }) }
        ));
        let cli = Cli::try_parse_from(["factory", "backup", "verify", "snap.tar.zst.age", "--identity", "/tmp/key.txt"])
            .unwrap();
        assert!(matches!(
            cli.command,
            Command::Backup { command: Some(BackupCmd::Verify { snapshot: Some(s), identity: Some(path) }) }
                if s == "snap.tar.zst.age" && path == Path::new("/tmp/key.txt")
        ));
    }

    /// A minimal but complete `BackupReport` with one encrypted snapshot, for
    /// `#152`'s status/list text.
    fn encrypted_report() -> factory_core::backup::BackupReport {
        use factory_core::backup::*;
        let now = chrono::Utc::now();
        BackupReport {
            now,
            config: Some(BackupConfig {
                destination: PathBuf::from("/Volumes/Backup"),
                schedule: None,
                verify_schedule: None,
                keep: Keep::default(),
                include_logs: false,
                encrypt_to: Some("age1exampleexampleexampleexampleexampleexampleexampleexample".into()),
            }),
            destination: Some(DestinationFacts {
                path: "/Volumes/Backup".into(),
                exists: true,
                same_device: Some(false),
                free_bytes: None,
                total_bytes: None,
            }),
            age: AgeLevel::Fresh,
            due_by: None,
            next_run: None,
            next_verify: None,
            verify_skipped: None,
            running: false,
            last_verified: None,
            last_failure: None,
            warnings: vec![],
            snapshots: vec![SnapshotRow {
                name: "factory-backup-demo-20260925T030000Z.tar.zst.age".into(),
                at: now,
                size_bytes: 1024,
                files: Some(3),
                verified: None,
                kept_by: vec![KeptBy::Newest],
                encrypted: true,
            }],
            include: vec![],
            exclude: vec![],
            code: vec![],
            time_machine: None,
            scope_includes: vec![],
        }
    }

    #[test]
    fn backup_status_names_the_configured_recipient_when_encrypted() {
        let payload = Payload::Backup { report: Box::new(encrypted_report()) };
        let text = backup_status_text(&payload).unwrap();
        assert!(text.contains("encrypted    yes, to age1example"), "{text}");
    }

    /// `#156`: `factory backup status` prints the drill's own schedule, its
    /// next slot and, when set, why it would currently skip -- right beside
    /// the backup's own "next".
    #[test]
    fn backup_status_prints_the_next_drill_and_its_skip_reason_when_set() {
        use factory_core::backup::BackupSchedule;
        let mut report = encrypted_report();
        report.config.as_mut().unwrap().verify_schedule =
            Some(BackupSchedule { cron: "*/30 * * * *".into(), timezone: None });
        report.next_verify = Some(report.now + chrono::Duration::minutes(10));
        report.verify_skipped = Some("newest snapshot is encrypted; verify it with --identity".into());
        let payload = Payload::Backup { report: Box::new(report) };
        let text = backup_status_text(&payload).unwrap();
        assert!(text.contains("verify       */30 * * * * (UTC)"), "{text}");
        assert!(text.contains("next drill   "), "{text}");
        assert!(text.contains("drill skip   newest snapshot is encrypted; verify it with --identity"), "{text}");
    }

    #[test]
    fn backup_status_names_no_drill_scheduled_when_verify_schedule_is_unset() {
        let payload = Payload::Backup { report: Box::new(encrypted_report()) };
        let text = backup_status_text(&payload).unwrap();
        assert!(text.contains("verify       no drill scheduled"), "{text}");
        assert!(!text.contains("next drill"), "{text}");
        assert!(!text.contains("drill skip"), "{text}");
    }

    /// `#279`: `factory backup status` lists each scope's own declared
    /// `backup.include` directories, with the newest snapshot's own count
    /// when there is one and a plain reason otherwise -- never a path the
    /// daemon did not already resolve and send.
    #[test]
    fn backup_status_prints_a_scope_data_section_per_declared_directory() {
        use factory_core::backup::{ScopeIncludeRow, ScopeIncludeState};
        let mut report = encrypted_report();
        report.scope_includes = vec![
            ScopeIncludeRow {
                scope: "finance".into(),
                declared: "../data/finance".into(),
                path: Some("data/finance".into()),
                state: ScopeIncludeState::Ready,
                unavailable: None,
                files: Some(12),
                bytes: Some(34_000),
            },
            ScopeIncludeRow {
                scope: "finance".into(),
                declared: "../data/invoices".into(),
                path: Some("data/invoices".into()),
                state: ScopeIncludeState::Missing,
                unavailable: Some("declared, but does not exist yet".into()),
                files: None,
                bytes: None,
            },
        ];
        let payload = Payload::Backup { report: Box::new(report) };
        let text = backup_status_text(&payload).unwrap();
        assert!(text.contains("SCOPE DATA"), "{text}");
        assert!(text.contains("finance") && text.contains("data/finance") && text.contains("12 files"), "{text}");
        assert!(text.contains("data/invoices") && text.contains("declared, but does not exist yet"), "{text}");
    }

    #[test]
    fn backup_status_omits_the_scope_data_section_when_nothing_is_declared() {
        let payload = Payload::Backup { report: Box::new(encrypted_report()) };
        let text = backup_status_text(&payload).unwrap();
        assert!(!text.contains("SCOPE DATA"), "{text}");
    }

    #[test]
    fn backup_list_marks_an_encrypted_snapshot() {
        let payload = Payload::Backup { report: Box::new(encrypted_report()) };
        let text = backup_list_text(&payload).unwrap();
        assert!(text.contains("ENC"), "{text}");
        let row = text.lines().find(|l| l.contains("tar.zst.age")).unwrap();
        assert!(row.contains("yes"), "{row}");
    }

    /// `#490`: a note leaves a question open, and its agent hears so.
    #[test]
    fn a_note_on_a_blocked_run_says_that_it_is_still_blocked_and_what_ends_it() {
        let run = |status: &str, source: Option<&str>| -> Run {
            serde_json::from_value(serde_json::json!({
                "id": "r", "task_id": "t", "attempt": 2, "status": status, "agent": "a", "adapter": "shell",
                "runtime": "herdr", "trigger": "manual", "started_at": "2030-01-01T00:00:00Z", "blocked_source": source,
            }))
            .unwrap()
        };
        let asked = recorded(&run("blocked", Some("agent")), true);
        assert!(asked.starts_with("recorded; attempt 2 is still blocked") && asked.contains("--status running"), "{asked}");
        for source in ["verification", "runtime"] {
            let held = recorded(&run("blocked", Some(source)), true);
            assert!(held.contains("still blocked") && !held.contains("--status running"), "{held}");
        }
        // A report with a status, and a note on a run at work, read as ever.
        assert_eq!(recorded(&run("blocked", Some("agent")), false), "recorded; attempt 2 is blocked");
        assert_eq!(recorded(&run("running", None), true), "recorded; attempt 2 is running");
    }

    #[test]
    fn creating_an_unscheduled_task_says_it_is_not_dispatched_and_how_to_run_it() {
        let note = created_note(&created(None), false);
        assert!(note.starts_with("created, not dispatched"), "{note}");
        assert!(note.contains("`factory task run abc123`"), "{note}");
    }

    #[test]
    fn creating_a_scheduled_task_names_its_first_firing() {
        let mut t = created(Some(factory_core::task::Schedule::Every { seconds: 300 }));
        let at = chrono::DateTime::parse_from_rfc3339("2026-09-25T18:00:00Z").unwrap().with_timezone(&chrono::Utc);
        t.next_run_at = Some(at);
        let note = created_note(&t, false);
        assert!(note.contains("first fires it at 2026-09-25T18:00:00+00:00"), "{note}");
        assert!(note.contains("`factory task run abc123`"), "{note}");
    }

    #[test]
    fn creating_with_run_says_it_was_dispatched() {
        let note = created_note(&created(None), true);
        assert!(note.starts_with("dispatched"), "{note}");
        assert!(!note.contains("not dispatched"), "{note}");
    }

    #[test]
    fn result_file_alone_becomes_the_result() {
        let path = write_temp(b"hello from the command\n");
        let result = combine_result(None, Some(&path)).unwrap();
        assert_eq!(result, Some("hello from the command\n".to_string()));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn result_and_result_file_combine_with_a_header_and_a_blank_line() {
        let path = write_temp(b"the stdout");
        let result = combine_result(Some("command exited 0".into()), Some(&path)).unwrap();
        assert_eq!(result, Some("command exited 0\n\nthe stdout".to_string()));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn an_empty_result_file_leaves_the_header_alone_with_no_trailing_blank_line() {
        let path = write_temp(b"");
        let result = combine_result(Some("command exited 0".into()), Some(&path)).unwrap();
        assert_eq!(result, Some("command exited 0".to_string()));
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn neither_result_nor_result_file_reports_nothing() {
        assert_eq!(combine_result(None, None).unwrap(), None);
    }

    #[test]
    fn a_missing_result_file_is_a_readable_error() {
        let path = std::env::temp_dir().join(format!("factory-cli-test-missing-{}", uuid::Uuid::new_v4()));
        let err = combine_result(None, Some(&path)).unwrap_err();
        assert!(err.to_string().contains("reading"), "{err}");
    }

    #[test]
    fn result_file_content_under_the_cap_is_untouched() {
        let body = "short and sweet";
        assert_eq!(tail_lossy(body.as_bytes(), RESULT_FILE_BYTE_CAP), body);
    }

    #[test]
    fn result_file_content_over_the_cap_keeps_the_tail_and_marks_the_cut() {
        let body = "0123456789".repeat(1000); // 10,000 bytes
        let kept = tail_lossy(body.as_bytes(), 100);
        assert!(kept.len() <= 100, "{} bytes, over the cap", kept.len());
        assert!(kept.ends_with('9'), "the tail survives, not the head: {kept:?}");
        assert!(kept.contains("truncated"), "the cut is marked: {kept}");
    }

    #[test]
    fn non_utf8_result_file_content_is_decoded_lossily() {
        // A lone continuation byte (0x80) is not valid UTF-8 on its own.
        let mut bytes = b"before ".to_vec();
        bytes.push(0x80);
        bytes.extend_from_slice(b" after");
        let text = tail_lossy(&bytes, RESULT_FILE_BYTE_CAP);
        assert!(text.contains("before"));
        assert!(text.contains("after"));
        assert!(text.contains('\u{FFFD}'), "the invalid byte becomes a replacement character: {text:?}");
    }

    #[test]
    fn a_truncation_cut_never_splits_a_multibyte_character() {
        let body = "é".repeat(100); // each 'é' is 2 bytes in UTF-8
        let kept = tail_lossy(body.as_bytes(), 51); // an odd cap forces the issue
        assert!(!kept.contains('\u{FFFD}'), "a clean cut needs no replacement character: {kept:?}");
    }

    // -- `task turn-ended`, the hook's side of issue #69 --------------------

    /// Verbatim, less the paths, from the installed `claude` 2.1.280's
    /// `Stop` hook -- not its documentation, which shows
    /// `last_assistant_message` as an object and a `stop_reason` that never
    /// arrives. A fixture written from the docs is how #67's first pass
    /// passed its tests while reading a key that does not exist.
    const LIVE_STOP: &str = r#"{"session_id":"93b16ca2-62a5-493a-ad7a-fd2d2d4df973","transcript_path":"/x.jsonl","cwd":"/x","prompt_id":"9180f541-fb48-423f-9e34-c3b5fc5aedf1","permission_mode":"default","effort":{"level":"high"},"hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"pong","background_tasks":[],"session_crons":[]}"#;

    /// The same, captured with a `run_in_background` shell still going.
    const LIVE_STOP_WITH_BACKGROUND: &str = r#"{"hook_event_name":"Stop","stop_hook_active":false,"last_assistant_message":"started","background_tasks":[{"id":"b5lt1eoho","type":"shell","status":"running","description":"Sleep for 25 seconds in background","command":"sleep 25"}],"session_crons":[]}"#;

    fn hook(json: &str) -> serde_json::Value {
        serde_json::from_str(json).unwrap()
    }

    /// Captured from Claude Code 2.1.356, trimmed to the fields around the
    /// ones read.
    const LIVE_STATUS_LINE: &str = r#"{"session_id":"93b16ca2-62a5-493a-ad7a-fd2d2d4df973","transcript_path":"/x.jsonl","version":"2.1.356","model":{"id":"claude-haiku-5-5","display_name":"Haiku 5.5"},"cost":{"total_cost_usd":0.00898691,"total_duration_ms":5928,"total_api_duration_ms":2526,"total_lines_added":0,"total_lines_removed":0},"context_window":{"total_input_tokens":61704,"total_output_tokens":3,"context_window_size":1000000,"current_usage":{"input_tokens":2,"output_tokens":3,"cache_creation_input_tokens":2711,"cache_read_input_tokens":58991}}}"#;

    #[test]
    fn a_status_line_becomes_a_usage_document_with_the_cost_and_no_token_total() {
        let usage = usage_from_status_line(&hook(LIVE_STATUS_LINE), chrono::Utc::now()).unwrap();
        // The document is what the daemon's own reader accepts.
        let read =
            factory_core::usage::SessionUsage::parse(&serde_json::to_string(&usage).unwrap())
                .unwrap();
        assert_eq!(read, usage);
        assert_eq!(
            read.session_for_adapter("claude-code"),
            Some("93b16ca2-62a5-493a-ad7a-fd2d2d4df973")
        );
        let session = &read.sessions[0];
        assert_eq!(session.cost.usd, Some(0.00898691));
        assert_eq!(
            session.cost.pricing_source.as_deref(),
            Some("claude-code@2.1.356")
        );
        assert_eq!(session.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(session.elapsed_seconds, Some(5.928));
        assert_eq!(
            session.tokens,
            Default::default(),
            "the last request's context is not what the session used"
        );
        assert!(session.unavailable["tokens.input"].contains("running cost"));
    }

    #[test]
    fn a_status_line_without_a_session_or_a_cost_writes_nothing() {
        for json in [
            "null",
            "{}",
            r#"{"session_id":"s"}"#,
            r#"{"cost":{"total_cost_usd":1}}"#,
            r#"{"session_id":"s","cost":{"total_cost_usd":-1}}"#,
        ] {
            assert_eq!(
                usage_from_status_line(&hook(json), chrono::Utc::now()),
                None,
                "{json}"
            );
        }
    }

    #[test]
    fn a_resumed_conversations_earlier_cost_is_not_this_runs() {
        let dir = std::env::temp_dir().join(format!("factory-usage-line-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("usage.json");
        let after = |usd: f64, ms: u64| {
            let line = serde_json::json!({
                "session_id": "s", "cost": {"total_cost_usd": usd, "total_duration_ms": ms},
            });
            keep_resumed_usage(
                &out,
                usage_from_status_line(&line, chrono::Utc::now()).unwrap(),
            )
            .unwrap();
            let kept = std::fs::read_to_string(&out).unwrap();
            let kept = factory_core::usage::SessionUsage::parse(&kept).unwrap();
            (kept.sessions[0].cost.usd, kept.sessions[0].elapsed_seconds)
        };
        // Five dollars came along; the first line shows them before any reply.
        assert_eq!(after(5.0, 60_000), (Some(0.0), Some(0.0)));
        assert_eq!(after(5.25, 61_000), (Some(0.25), Some(1.0)));
        assert_eq!(after(6.5, 90_000), (Some(1.5), Some(30.0)));
        // `/clear` starts the counter again.
        assert_eq!(after(0.5, 2_000), (Some(0.5), Some(2.0)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_kept_usage_document_is_replaced_whole_and_leaves_no_other_file() {
        let dir = std::env::temp_dir().join(format!("factory-usage-line-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("usage.json");
        std::fs::write(
            &out,
            "an older and much longer document than the one that replaces it".repeat(50),
        )
        .unwrap();
        let usage = usage_from_status_line(&hook(LIVE_STATUS_LINE), chrono::Utc::now()).unwrap();
        keep_usage(&out, &usage).unwrap();
        assert_eq!(
            factory_core::usage::SessionUsage::parse(&std::fs::read_to_string(&out).unwrap())
                .unwrap(),
            usage
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert!(keep_usage(&dir.join("gone/usage.json"), &usage).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_live_stop_payload_is_a_finished_turn_with_its_last_message() {
        let turn = turn_ended_from_hook(HookEvent::Stop, &hook(LIVE_STOP), Some("tok".into()));
        assert_eq!(turn.event, factory_core::task::TurnEndEvent::Stop);
        assert_eq!(turn.pending_background, 0);
        assert_eq!(turn.last_message.as_deref(), Some("pong"));
        assert_eq!(turn.token.as_deref(), Some("tok"));
        assert!(turn.error.is_none());
    }

    /// `#178`: Claude Code's own session id, carried on the run as
    /// `--continue`'s fallback source for which session to resume.
    #[test]
    fn a_live_stop_payload_carries_its_own_session_id() {
        let turn = turn_ended_from_hook(HookEvent::Stop, &hook(LIVE_STOP), Some("tok".into()));
        assert_eq!(turn.session_id.as_deref(), Some("93b16ca2-62a5-493a-ad7a-fd2d2d4df973"));
    }

    #[test]
    fn a_payload_naming_no_session_leaves_it_unset() {
        let turn = turn_ended_from_hook(HookEvent::Stop, &hook(LIVE_STOP_WITH_BACKGROUND), None);
        assert!(turn.session_id.is_none());
    }

    /// `#178`: `factory task run --continue <id>` parses to `continue_run`.
    #[test]
    fn task_run_continue_flag_parses() {
        let cli = Cli::try_parse_from(["factory", "task", "run", "t1", "--continue"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Task(TaskCmd::Run { id: Some(ref id), continue_run: true, .. }) if id == "t1"
        ));
    }

    #[test]
    fn task_run_without_the_flag_does_not_continue() {
        let cli = Cli::try_parse_from(["factory", "task", "run", "t1"]).unwrap();
        assert!(matches!(cli.command, Command::Task(TaskCmd::Run { continue_run: false, .. })));
    }

    #[test]
    fn a_running_background_task_means_the_turn_only_paused() {
        let turn = turn_ended_from_hook(HookEvent::Stop, &hook(LIVE_STOP_WITH_BACKGROUND), None);
        assert_eq!(turn.pending_background, 1);
    }

    #[test]
    fn finished_background_tasks_do_not_count_but_session_crons_do() {
        let payload = hook(
            r#"{"background_tasks":[{"status":"completed"},{"status":"failed"},{"status":"killed"}],
                "session_crons":[{"id":"c1"}]}"#,
        );
        let turn = turn_ended_from_hook(HookEvent::Stop, &payload, None);
        assert_eq!(turn.pending_background, 1, "only the cron will wake it");

        // A state this build has never heard of is not assumed to be over.
        let unknown = hook(r#"{"background_tasks":[{"status":"queued"}]}"#);
        assert_eq!(turn_ended_from_hook(HookEvent::Stop, &unknown, None).pending_background, 1);
    }

    #[test]
    fn the_documented_object_form_of_the_last_message_is_read_too() {
        let payload = hook(r#"{"last_assistant_message":{"type":"text","text":"I'll help"}}"#);
        let turn = turn_ended_from_hook(HookEvent::Stop, &payload, None);
        assert_eq!(turn.last_message.as_deref(), Some("I'll help"));
    }

    #[test]
    fn a_stop_failure_carries_the_api_error() {
        let payload = hook(
            r#"{"hook_event_name":"StopFailure","error":"server_error","error_details":"Connection reset"}"#,
        );
        let turn = turn_ended_from_hook(HookEvent::StopFailure, &payload, None);
        assert_eq!(turn.event, factory_core::task::TurnEndEvent::StopFailure);
        assert_eq!(turn.error.as_deref(), Some("server_error"));
        assert_eq!(turn.error_details.as_deref(), Some("Connection reset"));
        assert!(turn.last_message.is_none(), "absent when no message was started");
    }

    #[test]
    fn no_payload_at_all_is_still_a_turn_that_ended() {
        // Run by hand, or a harness that sends nothing: the event itself is
        // the fact, and nothing pending is the honest reading of silence.
        let turn = turn_ended_from_hook(HookEvent::Stop, &serde_json::Value::Null, Some(String::new()));
        assert_eq!(turn.pending_background, 0);
        assert!(turn.last_message.is_none());
        assert!(turn.token.is_none(), "an empty token is no token");
    }

    #[test]
    fn a_long_last_message_keeps_its_end() {
        let long = format!("{}THE END", "x".repeat(HOOK_LAST_MESSAGE_BYTE_CAP * 2));
        let payload = serde_json::json!({ "last_assistant_message": long });
        let turn = turn_ended_from_hook(HookEvent::Stop, &payload, None);
        let kept = turn.last_message.unwrap();
        assert!(kept.len() <= HOOK_LAST_MESSAGE_BYTE_CAP);
        assert!(kept.ends_with("THE END"));
    }

    // -- quality -------------------------------------------------------------

    #[test]
    fn quality_parses_with_and_without_a_subcommand() {
        let cli = Cli::try_parse_from(["factory", "quality"]).unwrap();
        assert!(matches!(cli.command, Command::Quality { scope: None, command: None }));

        let cli = Cli::try_parse_from(["factory", "quality", "--scope", "demo", "status"]).unwrap();
        assert!(matches!(cli.command, Command::Quality { scope: Some(_), command: Some(QualityCmd::Status { scope: None }) }));

        let cli = Cli::try_parse_from(["factory", "quality", "scope", "demo", "--json"]).unwrap();
        assert!(cli.json);
        assert!(matches!(cli.command, Command::Quality { command: Some(QualityCmd::Scope { ref name }), .. } if name == "demo"));

        let cli = Cli::try_parse_from(["factory", "quality", "findings", "--scope", "demo"]).unwrap();
        assert!(matches!(cli.command, Command::Quality { command: Some(QualityCmd::Findings { scope: Some(_) }), .. }));

        let cli = Cli::try_parse_from([
            "factory", "quality", "remediate", "reliability.recoverability/daemon-restart", "--scope", "demo",
        ])
        .unwrap();
        assert!(matches!(cli.command, Command::Quality { command: Some(QualityCmd::Remediate { .. }), .. }));
        assert!(
            Cli::try_parse_from(["factory", "quality", "remediate", "reliability/x"]).is_err(),
            "--scope is required: a remediation task lands in one named scope"
        );
    }

    #[test]
    fn task_suggest_parses_its_flags_and_needs_kind_target_and_summary() {
        let cli = Cli::try_parse_from([
            "factory", "task", "suggest", "t1", "--kind", "capability", "--target", "L2 secret stripe_key",
            "--summary", "blocked web call", "--detail", "needed outbound https", "--wasted-tokens", "500",
        ])
        .unwrap();
        let Command::Task(TaskCmd::Suggest { id, kind, target, summary, detail, wasted_tokens, .. }) = cli.command else {
            panic!("expected TaskCmd::Suggest");
        };
        assert_eq!(id, Some("t1".to_string()));
        assert_eq!(kind, factory_core::protocol::SuggestionKind::Capability);
        assert_eq!(target, "L2 secret stripe_key");
        assert_eq!(summary, "blocked web call");
        assert_eq!(detail, Some("needed outbound https".to_string()));
        assert_eq!(wasted_tokens, Some(500));

        assert!(
            Cli::try_parse_from(["factory", "task", "suggest", "t1", "--target", "x", "--summary", "y"]).is_err(),
            "--kind is required"
        );
        assert!(
            Cli::try_parse_from(["factory", "task", "suggest", "t1", "--kind", "bogus", "--target", "x", "--summary", "y"])
                .is_err(),
            "an unknown kind is refused rather than silently accepted"
        );
    }

    #[test]
    fn suggestion_parses_its_subcommands_with_no_subcommand_defaulting_to_list() {
        let cli = Cli::try_parse_from(["factory", "suggestion"]).unwrap();
        assert!(matches!(cli.command, Command::Suggestion { command: None }));

        let cli = Cli::try_parse_from(["factory", "suggestion", "list", "--scope", "demo", "--state", "open"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Suggestion { command: Some(SuggestionCmd::List {
                scope: Some(_), state: Some(factory_core::protocol::SuggestionState::Open), ..
            }) }
        ));

        let cli = Cli::try_parse_from(["factory", "suggestion", "show", "s1"]).unwrap();
        assert!(matches!(cli.command, Command::Suggestion { command: Some(SuggestionCmd::Show { ref id }) } if id == "s1"));

        let cli = Cli::try_parse_from(["factory", "suggestion", "task", "--id", "s1", "--id", "s2"]).unwrap();
        let Command::Suggestion { command: Some(SuggestionCmd::Task { ids }) } = cli.command else {
            panic!("expected SuggestionCmd::Task");
        };
        assert_eq!(ids, vec!["s1".to_string(), "s2".to_string()]);

        let cli = Cli::try_parse_from(["factory", "suggestion", "dismiss", "s1", "--reason", "not worth it"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Suggestion { command: Some(SuggestionCmd::Dismiss { ref id, ref reason }) }
                if id == "s1" && reason == "not worth it"
        ));

        let cli = Cli::try_parse_from(["factory", "suggestion", "done", "s1"]).unwrap();
        assert!(matches!(cli.command, Command::Suggestion { command: Some(SuggestionCmd::Done { ref id }) } if id == "s1"));

        let cli = Cli::try_parse_from(["factory", "suggestion", "ask", "s1", "why did this fail?"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Suggestion { command: Some(SuggestionCmd::Ask { ref id, ref question }) }
                if id == "s1" && question == "why did this fail?"
        ));

        assert!(
            Cli::try_parse_from(["factory", "suggestion", "task"]).is_err(),
            "at least one --id is required"
        );
    }

    #[test]
    fn a_quality_target_is_attribute_then_scenario() {
        assert_eq!(
            parse_quality_target("reliability.recoverability/daemon-restart").unwrap(),
            ("reliability.recoverability".to_string(), "daemon-restart".to_string())
        );
        for bad in ["reliability", "/x", "reliability/", "a/b/c"] {
            assert!(parse_quality_target(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_hook_command_factory_writes_parses() {
        // The exact argv `claude_turn_end_settings` puts in a hook, minus the
        // binary: if this stops parsing, every hook silently does nothing.
        for event in ["stop", "stop-failure"] {
            let cli = Cli::try_parse_from(["factory", "task", "turn-ended", "t1", "--event", event])
                .unwrap_or_else(|e| panic!("{event}: {e}"));
            assert!(matches!(cli.command, Command::Task(TaskCmd::TurnEnded { .. })));
        }
    }

    #[test]
    fn dependency_commands_parse_in_the_documented_forms() {
        let attach = Cli::try_parse_from([
            "factory", "task", "attach", "--kind", "sbom", "scan.cdx.json",
        ]).unwrap();
        assert!(matches!(attach.command, Command::Task(TaskCmd::Attach {
            kind: AttachmentKind::Sbom, ref file, id: None, ..
        }) if file == Path::new("scan.cdx.json")));

        let read = Cli::try_parse_from(["factory", "dependencies", "demo"]).unwrap();
        assert!(matches!(read.command, Command::Dependencies { ref args } if args == &["demo"]));
        let vex = Cli::try_parse_from(["factory", "dependencies", "vex", "demo"]).unwrap();
        assert!(matches!(vex.command, Command::Dependencies { ref args } if args == &["vex", "demo"]));
    }

    #[test]
    fn dependency_rows_show_the_product_version_and_commit_when_present() {
        let report: DependenciesReport = serde_json::from_value(serde_json::json!({
            "scope": "factory",
            "documents": [{
                "state": "built",
                "sbom": {
                    "attachment": {
                        "id": "s1", "kind": "sbom", "scope": "factory", "run_id": "r1",
                        "task_id": "t1", "attempt": 1, "attached_at": "2026-09-25T12:00:00Z",
                        "filename": "build.cdx.json", "spec_version": "1.6", "states": ["built"]
                    },
                    "identity": { "version": "0.1.0", "git_sha": "0123456789abcdef" }
                }
            }],
            "findings": [],
            "services": []
        }))
        .unwrap();
        let text = dependencies_text(&report);
        assert!(text.contains("built"));
        assert!(text.contains("v0.1.0 0123456789abcdef"));
    }

    #[test]
    fn dependency_reachability_text_preserves_raw_evidence_and_original_scan() {
        let mut report: DependenciesReport = serde_json::from_value(serde_json::json!({
            "scope":"demo", "documents":[], "services":[], "findings":[{
                "id":"CVE-REACH", "state":"built", "status":"open", "severity":"high",
                "affected":{"bom_ref":"pkg:cargo/demo@1", "name":"demo", "path":[]},
                "scan":{"attachment":{"id":"s", "kind":"vulnerabilities", "scope":"demo", "run_id":"r", "task_id":"t", "attempt":1,
                    "attached_at":"2026-10-01T00:00:00Z", "filename":"v.cdx.json", "spec_version":"1.6", "states":[]}},
                "reachability":"unreachable", "analysis_detail":"raw evidence; not a verdict"
            }]
        })).unwrap();
        let text = dependencies_text(&report);
        assert!(text.contains("reported reachability: unreachable"));
        assert!(text.contains("analysis detail: raw evidence; not a verdict"));
        assert!(text.contains("open"));
        report.findings[0].analysis_scan = Some(report.findings[0].scan.clone());
        report.findings[0].scan.attachment.id = "newer-absence".into();
        report.findings[0].reachability = None;
        let text = dependencies_text(&report);
        assert!(text.contains("reported reachability: unknown"));
        assert!(text.contains("analysis evidence: document s run r at"));
        assert!(!text.contains("document newer-absence"));
    }

    #[test]
    fn dependency_observation_text_preserves_dispositions_provenance_and_unknowns() {
        let report: DependenciesReport = serde_json::from_value(serde_json::json!({
            "scope": "demo", "documents": [], "findings": [], "services": [],
            "service_evidence": {"scope": "demo", "captures": [{"id": "capture", "run_id": "run", "task_id": "task",
                "agent": "curator", "sandbox": "factory-run", "source": "OpenShell supervisor/proxy OCSF", "partial": true,
                "captured_at": "2026-10-04T12:00:00Z", "accesses": [{"at": "2026-10-04T11:59:00Z", "transport": "network",
                    "target": "api.github.com:443", "disposition": "denied"}]}]}
        })).unwrap();
        let text = dependencies_text(&report);
        assert!(text.contains("api.github.com:443") && text.contains("Denied"));
        assert!(text.contains("run run task task agent curator") && text.contains("partial"));
        assert!(text.contains("not a verdict") && text.contains("Socket and file use are unknown"));
    }

    #[test]
    fn policy_status_labels_each_pair_with_its_scope_and_lists_no_policy_and_not_selected() {
        let status = |scope: &str, kind: &str| {
            serde_json::json!({
                "scope": scope,
                "statuses": [{"control": "cra/sbom", "title": "SBOM", "kind": "regulation", "status": kind, "reasons": ["why"]}],
                "rollup": [],
                "not_selected": [{"control": "cra/hw", "title": "Hardware"}],
            })
        };
        let report: PolicyReport = serde_json::from_value(serde_json::json!({
            "scope": "projects", "rows": [status("irrlicht", "open"), status("factory", "satisfied")],
            "rollup": [], "not_applicable": [], "findings": [], "catalogues": [],
            "applicability": [
                {"framework": "cra", "covers": ["irrlicht", "factory"], "no_policy": ["projects"]}
            ]
        })).unwrap();
        let text = policy_status_text(&report, None);
        assert!(text.contains("\nAPPLICABILITY\n"), "{text}");
        assert!(
            text.contains("  cra          policy at irrlicht, factory; no policy at projects"),
            "{text}"
        );
        assert!(
            text.contains("\nOPEN\n  irrlicht         cra/sbom"),
            "{text}"
        );
        assert!(
            !text.contains("  factory          cra/sbom"),
            "a satisfied pair is not listed: {text}"
        );
        assert!(
            text.contains("NOT SELECTED (listed, never counted)"),
            "{text}"
        );
        assert!(text.contains("  factory          cra/hw"), "{text}");
        assert!(!policy_status_text(&report, Some("dsgvo")).contains("cra/hw"));

        let alone: PolicyReport = serde_json::from_value(serde_json::json!({
            "rows": [], "rollup": [], "not_applicable": [], "findings": [], "catalogues": [],
            "applicability": [{"framework": "cra", "covers": ["company"]}]
        }))
        .unwrap();
        assert!(
            !policy_status_text(&alone, None).contains("APPLICABILITY"),
            "one scope with its own policy, nothing to add"
        );
    }

    #[test]
    fn a_stale_policy_denial_is_labeled_transient_but_an_ordinary_denial_is_not() {
        let report: DependenciesReport = serde_json::from_value(serde_json::json!({
            "scope": "demo", "documents": [], "findings": [], "services": [],
            "service_evidence": {"scope": "demo", "captures": [{"id": "capture", "run_id": "run", "task_id": "task",
                "agent": "curator", "sandbox": "factory-run", "source": "OpenShell supervisor/proxy OCSF", "partial": true,
                "captured_at": "2026-10-04T12:00:00Z", "accesses": [
                    {"at": "2026-10-04T07:20:18Z", "transport": "network", "target": "downloads.claude.ai:443", "disposition": "denied"},
                    {"at": "2026-10-04T07:20:25Z", "transport": "network", "target": "api.anthropic.com:443", "disposition": "denied",
                        "reason": "policy generation is stale"}
                ]}]}
        })).unwrap();
        let text = dependencies_text(&report);
        // The real denial stays an ordinary, unlabeled "Denied" on its own line.
        let ordinary = text.lines().find(|line| line.contains("downloads.claude.ai")).unwrap();
        assert!(ordinary.contains("Denied") && !ordinary.contains("transient"));
        // The policy-switch refusal is never dropped, but is distinct from it.
        let transient = text.lines().find(|line| line.contains("api.anthropic.com")).unwrap();
        assert!(transient.contains("Denied") && transient.contains("transient: policy generation is stale"));
    }

    // -- --timezone ----------------------------------------------------------

    #[test]
    fn a_cron_schedule_takes_its_timezone_from_the_flag() {
        let s = parse_schedule("0 9 * * 1", Some("Europe/Berlin")).unwrap();
        assert_eq!(
            s,
            Schedule::Cron(CronSchedule { expr: "0 9 * * 1".into(), timezone: Some("Europe/Berlin".into()) })
        );
        assert_eq!(describe_schedule(&s), "cron 0 9 * * 1 (Europe/Berlin)");
        assert_eq!(parse_schedule("cron 0 7 * * 1", None).unwrap(), Schedule::Cron("0 7 * * 1".into()));
    }

    #[test]
    fn an_interval_with_a_timezone_is_refused() {
        let err = parse_schedule("every 5m", Some("Europe/Berlin")).unwrap_err().to_string();
        assert!(err.contains("--timezone is for a cron schedule"), "{err}");
    }

    #[test]
    fn a_timezone_on_its_own_is_refused_by_the_parser() {
        // An edit restates the whole schedule; a zone with no expression
        // would have to guess which schedule it belongs to.
        for sub in ["create", "edit"] {
            let args: Vec<&str> = match sub {
                "create" => vec!["factory", "task", "create", "t", "--timezone", "Europe/Berlin"],
                _ => vec!["factory", "task", "edit", "id", "--timezone", "Europe/Berlin"],
            };
            assert!(Cli::try_parse_from(args).is_err(), "{sub}");
        }
        assert!(Cli::try_parse_from([
            "factory", "task", "edit", "id", "--schedule", "0 9 * * 1", "--timezone", "Europe/Berlin",
        ])
        .is_ok());
    }

    #[test]
    fn an_estimate_is_a_duration_or_auto_and_cannot_be_taken_away() {
        let estimate = |words: &[&str]| match Cli::try_parse_from(["factory", "task"].iter().chain(words)).map(|c| c.command) {
            Ok(Command::Task(TaskCmd::Create { estimate, .. } | TaskCmd::Edit { estimate, .. })) => Ok(estimate),
            Ok(_) => panic!("neither create nor edit"),
            Err(e) => Err(e.to_string()),
        };
        assert_eq!(estimate(&["create", "t", "--estimate", "40m"]).unwrap(), Some(EstimateArg::Seconds(2400)));
        assert_eq!(estimate(&["create", "t", "--estimate", "1h30m"]).unwrap(), Some(EstimateArg::Seconds(5400)));
        assert_eq!(estimate(&["edit", "t", "--estimate", "900"]).unwrap(), Some(EstimateArg::Seconds(900)));
        assert_eq!(estimate(&["create", "t", "--estimate", "auto"]).unwrap(), Some(EstimateArg::Auto));
        assert!(estimate(&["create", "t", "--estimate", "soon"]).unwrap_err().contains("not a duration"));
        assert!(estimate(&["edit", "t", "--no-estimate"]).is_err());
        let report = ["factory", "task", "report", "t", "--status", "running", "--estimate", "40m"];
        assert!(matches!(
            Cli::try_parse_from(report).unwrap().command,
            Command::Task(TaskCmd::Report { estimate: Some(2400), .. })
        ));
    }

    #[test]
    fn task_estimate_shorthand_and_ranges_parse_without_ambiguity() {
        let about = estimate_from_args(None, Some(900), None, None, None, None)
            .unwrap()
            .unwrap();
        assert_eq!((about.time.low, about.time.expected, about.time.high), (450, 900, 1350));
        let range = estimate_from_args(
            Some(600),
            Some(900),
            Some(1800),
            Some(1.0),
            Some(2.0),
            Some(4.0),
        )
        .unwrap()
        .unwrap();
        assert_eq!(range.time.low, 600);
        assert_eq!(range.cost.unwrap().expected, 2.0);
        assert!(estimate_from_args(Some(600), Some(900), None, None, None, None).is_err());
        assert!(estimate_from_args(None, None, None, Some(1.0), Some(2.0), Some(3.0)).is_err());
    }

    #[test]
    fn infra_prints_unreadable_facts_as_dashes_and_lists_the_unassigned() {
        use factory_core::config::{ProviderKind, ProviderVia};
        use factory_core::protocol::*;
        let payload = Payload::Infrastructure {
            host: HostFacts { arch: Some("aarch64".into()), ..Default::default() },
            daemon: DaemonFacts {
                version: "0.1.0".into(),
                pid: 42,
                started_at: chrono::Utc::now(),
                root: "/inst".into(),
                store: StoreFacts { kind: "sqlite".into(), path: ".factory/factory.sqlite".into(), size_bytes: None },
                socket: ".factory/factory.sock".into(),
                interfaces: vec![
                    InterfaceFacts { kind: "cli".into(), bind: None },
                    InterfaceFacts { kind: "http".into(), bind: Some("127.0.0.1:8787".into()) },
                ],
                runtime: "herdr".into(),
                herdr_session: Some("factory".into()),
            },
            providers: vec![ProviderRow {
                name: "openrouter".into(),
                vendor: "openrouter".into(),
                kind: ProviderKind::ApiKey,
                plan: None,
                env: Some("OPENROUTER_API_KEY".into()),
                agents: vec![ProviderAgent {
                    scope: "lab".into(),
                    agent: "model-lab".into(),
                    harness: "opencode".into(),
                    via: ProviderVia::Agent,
                }],
                windows: Vec::new(),
                active_runs: Vec::new(),
                usage_unknown: None,
            }],
            unassigned: vec![UnassignedAgent { scope: "demo".into(), agent: "helper".into(), harness: "codex".into() }],
            harnesses: vec![factory_core::harness::HarnessRow {
                harness: "codex".into(),
                binary: "/opt/homebrew/bin/codex".into(),
                state: factory_core::harness::HarnessState::Unhealthy,
                checked_at: Some(chrono::Utc::now()),
                unhealthy_since: Some(chrono::Utc::now()),
                version: None,
                reason: Some("`/opt/homebrew/bin/codex --version` did not answer in 10s".into()),
                repair: Some("scripts/repair-harness codex".into()),
                held: vec![factory_core::harness::HeldTask {
                    task_id: "t1".into(),
                    scope: "demo".into(),
                    title: "fix it".into(),
                }],
                auto_repair: None,
            }],
            codex_models: Some(factory_core::harness::CodexModelsFact {
                client_version: Some("0.157.0".into()),
                served: vec![
                    factory_core::harness::CodexServedModel { slug: "gpt-6-astra".into(), hidden: false },
                    factory_core::harness::CodexServedModel { slug: "gpt-6-sol".into(), hidden: false },
                    factory_core::harness::CodexServedModel { slug: "gpt-reserve".into(), hidden: true },
                ],
                observed_at: Some(chrono::Utc::now()),
                issue: None,
                default_model: Some("gpt-6.1-sol".into()),
                default_served: Some(false),
                agents: vec![
                    factory_core::harness::CodexAgentModel {
                        scope: "factory".into(),
                        agent: "codex".into(),
                        model: Some("gpt-6.1-sol".into()),
                        source: factory_core::harness::CodexModelSource::ConfigDefault,
                        served: Some(false),
                        note: None,
                    },
                    factory_core::harness::CodexAgentModel {
                        scope: "radar".into(),
                        agent: "scout".into(),
                        model: Some("gpt-6-sol".into()),
                        source: factory_core::harness::CodexModelSource::Declared,
                        served: Some(true),
                        note: None,
                    },
                ],
            }),
        };
        let text = infrastructure_text(&payload).unwrap();
        assert!(text.contains("CODEX MODELS  served to codex 0.157.0, list fetched"), "{text}");
        assert!(text.contains("(config.toml default)") && text.contains("factory/codex"), "{text}");
        assert!(text.lines().any(|l| l.contains("factory/codex") && l.contains("gpt-6.1-sol") && l.contains("NOT SERVED") && l.contains("config.toml")), "{text}");
        assert!(text.lines().any(|l| l.contains("radar/scout") && l.contains("gpt-6-sol") && l.contains("served") && l.contains("declared")), "{text}");
        assert!(text.contains("served: gpt-6-astra, gpt-6-sol (and 1 hidden)"), "{text}");
        assert!(text.contains("HARNESSES") && text.contains("unhealthy"), "{text}");
        assert!(text.contains("repair: scripts/repair-harness codex"), "{text}");
        assert!(text.contains("held: 1 task(s) -- t1 (fix it)"), "{text}");
        assert!(text.contains("HOST  --"), "{text}");
        assert!(text.contains("chip        --"), "{text}");
        assert!(text.contains("-- (aarch64)"), "{text}");
        assert!(text.contains("cli, http 127.0.0.1:8787"), "{text}");
        assert!(text.contains("herdr (session factory)"), "{text}");
        assert!(text.contains("api-key, key in $OPENROUTER_API_KEY"), "{text}");
        assert!(text.contains("lab/model-lab") && text.contains("via agent"), "{text}");
        assert!(text.contains("UNASSIGNED") && text.contains("demo/helper"), "{text}");
    }

    #[test]
    fn infra_sizes_and_durations_read_like_a_person_wrote_them() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(68_719_476_736), "64.0 GiB");
        assert_eq!(bytes(1_995_218_165_760), "1.8 TiB");
        assert_eq!(duration(42), "42s");
        assert_eq!(duration(3 * 3600 + 12 * 60), "3h 12m");
        assert_eq!(duration(864_000 + 4 * 3600), "10d 4h");
    }

    // -- factory stats, and the actions' reasons (#106) --------------------

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("factory").chain(args.iter().copied())).unwrap()
    }

    #[test]
    fn deployment_mirror_publication_requires_a_specific_approval() {
        assert!(matches!(parse(&["deploy", "mirror-plan", "d1"]).command,
            Command::Deploy(DeployCmd::MirrorPlan { id }) if id == "d1"));
        assert!(matches!(parse(&["deploy", "publish", "d1", "--approval", "digest"]).command,
            Command::Deploy(DeployCmd::Publish { id, approval }) if id == "d1" && approval == "digest"));
        assert!(Cli::try_parse_from(["factory", "deploy", "publish", "d1"]).is_err());
    }

    #[test]
    fn intake_parses_its_subcommands_and_refuses_an_unknown_decision() {
        assert!(matches!(parse(&["intake"]).command, Command::Intake { scope: None, command: None }));
        match parse(&["intake", "add", "Broken link", "-i", "the footer", "--scope", "web", "--reference", "mail-7"]).command {
            Command::Intake { command: Some(IntakeCmd::Add { title, scope: Some(s), reference: Some(r), .. }), .. } => {
                assert_eq!((title.as_str(), s.as_str(), r.as_str()), ("Broken link", "web", "mail-7"));
            }
            _ => panic!("not an add"),
        }
        match parse(&["intake", "decide", "abc", "needs-info", "--question", "which page?", "--question", "since when?"])
            .command
        {
            Command::Intake { command: Some(IntakeCmd::Decide { decision, questions, .. }), .. } => {
                assert_eq!(decision, "needs-info");
                assert_eq!(questions.len(), 2);
            }
            _ => panic!("not a decide"),
        }
        assert!(matches!(
            parse(&["intake", "assess", "abc", "--file", "-", "--decide"]).command,
            Command::Intake { command: Some(IntakeCmd::Assess { decide: true, .. }), .. }
        ));
        let bad = Cli::try_parse_from(["factory", "intake", "decide", "abc", "maybe"]);
        assert!(bad.is_err(), "only ready, needs-info, split or wontfix");
        match parse(&["intake", "decide", "abc", "split", "--file", "parts.json"]).command {
            Command::Intake { command: Some(IntakeCmd::Decide { decision, file: Some(f), .. }), .. } => {
                assert_eq!((decision.as_str(), f.to_str().unwrap()), ("split", "parts.json"));
            }
            _ => panic!("not a split"),
        }
        assert!(matches!(
            parse(&["intake", "info", "abc", "the answer", "--triage", "--agent", "codex"]).command,
            Command::Intake { command: Some(IntakeCmd::Info { triage: true, agent: Some(_), .. }), .. }
        ));
        assert!(Cli::try_parse_from(["factory", "intake", "info", "abc", "x", "--agent", "codex"]).is_err());
        match parse(&["intake", "publish", "abc"]).command {
            Command::Intake { command: Some(IntakeCmd::Publish { id }), .. } => assert_eq!(id, "abc"),
            _ => panic!("not a publish"),
        }
    }

    #[test]
    fn intake_parses_the_relay_flags_and_refuses_an_unknown_source() {
        match parse(&[
            "intake",
            "add",
            "Invoice question",
            "--source",
            "email",
            "--provider",
            "apple-mail",
            "--reference",
            "<abc@x>",
            "--requester",
            "a@b.c",
            "--received-at",
            "2026-09-26T08:00:00Z",
        ])
        .command
        {
            Command::Intake {
                command:
                    Some(IntakeCmd::Add {
                        source: Some(source),
                        provider: Some(provider),
                        reference: Some(reference),
                        requester: Some(requester),
                        received_at: Some(received_at),
                        ..
                    }),
                ..
            } => {
                assert_eq!(
                    (source.as_str(), provider.as_str(), reference.as_str(), requester.as_str(), received_at.as_str()),
                    ("email", "apple-mail", "<abc@x>", "a@b.c", "2026-09-26T08:00:00Z")
                );
            }
            _ => panic!("not a relayed add"),
        }
        match parse(&["intake", "add", "A chat request", "--source", "chat"]).command {
            Command::Intake { command: Some(IntakeCmd::Add { source: Some(s), .. }), .. } => assert_eq!(s, "chat"),
            _ => panic!("not a chat add"),
        }
        assert!(
            Cli::try_parse_from(["factory", "intake", "add", "x", "--source", "github"]).is_err(),
            "github is never a caller-chosen source"
        );
    }

    #[test]
    fn intake_parses_the_security_fast_lane_subcommands() {
        match parse(&["intake", "add", "Possible RCE", "--scope", "web", "--security"]).command {
            Command::Intake { command: Some(IntakeCmd::Add { security: true, .. }), .. } => {}
            _ => panic!("expected --security to parse"),
        }
        match parse(&["intake", "add", "Ordinary bug", "--scope", "web"]).command {
            Command::Intake { command: Some(IntakeCmd::Add { security: false, .. }), .. } => {}
            _ => panic!("--security absent should default to false"),
        }
        match parse(&["intake", "flag-security", "abc", "--reason", "looks like an injection"]).command {
            Command::Intake { command: Some(IntakeCmd::FlagSecurity { id, reason }), .. } => {
                assert_eq!((id.as_str(), reason.as_str()), ("abc", "looks like an injection"));
            }
            _ => panic!("not a flag-security"),
        }
        match parse(&["intake", "security", "abc", "confirm"]).command {
            Command::Intake { command: Some(IntakeCmd::Security { id, verdict, evidence: None }), .. } => {
                assert_eq!((id.as_str(), verdict.as_str()), ("abc", "confirm"));
            }
            _ => panic!("not a confirm"),
        }
        match parse(&["intake", "security", "abc", "dismiss", "--evidence", "false positive"]).command {
            Command::Intake { command: Some(IntakeCmd::Security { id, verdict, evidence: Some(e) }), .. } => {
                assert_eq!((id.as_str(), verdict.as_str(), e.as_str()), ("abc", "dismiss", "false positive"));
            }
            _ => panic!("not a dismiss"),
        }
        assert!(
            Cli::try_parse_from(["factory", "intake", "security", "abc", "maybe"]).is_err(),
            "only confirm or dismiss"
        );
        match parse(&["intake", "security-reports"]).command {
            Command::Intake { command: Some(IntakeCmd::SecurityReports { scope: None }), .. } => {}
            _ => panic!("not a security-reports"),
        }
        match parse(&["intake", "security-reports", "--scope", "web"]).command {
            Command::Intake { command: Some(IntakeCmd::SecurityReports { scope: Some(s) }), .. } => {
                assert_eq!(s, "web");
            }
            _ => panic!("not a scoped security-reports"),
        }
        // `--scope` before the subcommand is left for the run loop's own
        // merge to fold in (the same as `list` and `add`) -- parsing alone
        // leaves it on the outer `Command::Intake`.
        match parse(&["intake", "--scope", "web", "security-reports"]).command {
            Command::Intake { scope: Some(outer), command: Some(IntakeCmd::SecurityReports { scope: None }) } => {
                assert_eq!(outer, "web");
            }
            _ => panic!("not a pre-subcommand scope waiting to be merged"),
        }
    }

    #[test]
    fn stats_takes_its_flags_before_or_after_the_subcommand() {
        match parse(&["stats"]).command {
            Command::Stats { scope: None, window: None, command: None } => {}
            _ => panic!("bare `factory stats`"),
        }
        match parse(&["stats", "--scope", "demo", "--window", "30d"]).command {
            Command::Stats { scope: Some(s), window: Some(HealthWindow::Month), command: None } => assert_eq!(s, "demo"),
            _ => panic!("flags before"),
        }
        match parse(&["stats", "attention", "--scope", "demo"]).command {
            Command::Stats { command: Some(StatsCmd::Attention { scope: Some(s) }), .. } => assert_eq!(s, "demo"),
            _ => panic!("attention"),
        }
        match parse(&["stats", "summary", "--window", "7d"]).command {
            Command::Stats { command: Some(StatsCmd::Summary { window: Some(HealthWindow::Week), .. }), .. } => {}
            _ => panic!("summary"),
        }
        assert!(Cli::try_parse_from(["factory", "stats", "--window", "9d"]).is_err());
    }

    #[test]
    fn a_percentage_claims_neither_the_whole_nor_nothing_before_it_is_true() {
        for (fraction, whole, tenth) in [
            (0.0, "0%", "0.0%"),
            (0.0004, "<1%", "<0.1%"),
            (0.004, "<1%", "0.4%"),
            (0.317, "32%", "31.7%"),
            (0.996, ">99%", "99.6%"),
            (0.9996, ">99%", ">99.9%"),
            (1.0, "100%", "100.0%"),
            (1.25, "125%", "125.0%"),
        ] {
            assert_eq!(percent_text(fraction, 0), whole, "{fraction}");
            assert_eq!(percent_text(fraction, 1), tenth, "{fraction}");
        }
        assert_eq!(score_text(None), "--");
        assert_eq!(
            score_text(Some(goals_core::score(4.0, 0.0, 4.0))),
            "0%",
            "never -0%"
        );
    }

    #[test]
    fn goals_and_metrics_print_a_ratio_as_a_percentage_and_other_units_as_the_number() {
        let kr = |id: &str, metric: Option<&str>, value: f64| {
            serde_json::json!({
                "kr": format!("keep-trust/{id}"), "title": id, "kind": "committed", "manual": metric.is_none(),
                "metric": metric, "baseline": 0.0, "target": 1.0, "value": value, "score": 0.996, "band": "yellow",
                "on_pace": true, "source": "somewhere", "reasons": [], "confidence": null
            })
        };
        let report: GoalsReport = serde_json::from_value(serde_json::json!({
            "cycles": [{ "id": "2026-q4", "from": "2026-10-01", "to": "2026-12-31", "status": "current", "score": 0.996 }],
            "report": { "cycle_id": "2026-q4", "status": "current", "elapsed": 0.5, "objectives": [{
                "objective": "keep-trust", "title": "Keep trust", "score": 0.996, "key_results": [
                    kr("share", Some("reported.demo.share"), 0.317),
                    kr("count", Some("reported.demo.count"), 7.0),
                    kr("by-hand", None, 0.5),
                ]
            }] },
            "findings": [], "inputs": [], "roadmap": [], "checkins": {}
        }))
        .unwrap();
        let units = BTreeMap::from([
            ("reported.demo.share".parse().unwrap(), Unit::Ratio),
            ("reported.demo.count".parse().unwrap(), Unit::Count),
        ]);
        let text = goals_status_text(&report, &units);
        for want in ["score >99%", "value=31.7%", "value=7.0000", "value=0.5000"] {
            assert!(text.contains(want), "missing {want:?} in:\n{text}");
        }
        assert!(goals_cycles_text(&report).ends_with("score >99%"));

        let answer: Payload = serde_json::from_value(serde_json::json!({
            "kind": "metrics",
            "values": [
                { "id": "reported.demo.share", "value": 0.317, "as_of": "2026-10-20T09:00:00Z", "reason": null },
                { "id": "reported.demo.count", "value": 7.0, "as_of": "2026-10-20T09:00:00Z", "reason": null }
            ],
            "series": [], "findings": [],
            "registry": [
                { "id": "reported.demo.share", "title": "Share", "description": "", "unit": "ratio", "better": "higher",
                  "source": "", "available": true, "unavailable_reason": null, "coverage": "scope_aware" },
                { "id": "reported.demo.count", "title": "Count", "description": "", "unit": "count", "better": "higher",
                  "source": "", "available": true, "unavailable_reason": null, "coverage": "scope_aware" }
            ]
        }))
        .unwrap();
        let Payload::Metrics {
            values,
            series,
            registry,
            findings,
            ..
        } = answer
        else {
            panic!("not metrics")
        };
        let text = metrics_text(&values, &series, &registry, &findings);
        assert!(
            text.contains(" 31.7%") && text.contains(" 7.0000"),
            "{text}"
        );
    }

    /// `#333`: the scoped listing names each metric's value, freshness,
    /// source and every consumer's verdict.
    #[test]
    fn the_metrics_listing_names_value_source_and_each_consumers_verdict() {
        let answer: factory_core::protocol::Payload = serde_json::from_value(serde_json::json!({
            "kind": "metrics",
            "values": [{ "id": "reported.finance.bookings_without_beleg", "value": 2.0, "as_of": "2026-10-20T09:00:00Z", "reason": null }],
            "series": [],
            "registry": [],
            "rows": [{
                "id": "reported.finance.bookings_without_beleg",
                "source": { "kind": "service", "source": "finance", "scope": "finance", "service": "fava",
                            "endpoint": "127.0.0.1:8793", "path": "/metrics", "url": "http://127.0.0.1:8793/metrics" },
                "freshness": "fresh",
                "max_age": "1w",
                "consumers": [{ "kind": "policy", "id": "gobd/belegprinzip", "scope": "finance", "status": "not_met", "below": 0.0 }]
            }]
        }))
        .unwrap();
        let factory_core::protocol::Payload::Metrics { values, registry, rows, findings, .. } = answer else {
            panic!("metrics payload")
        };
        let text = metrics_listing_text(&values, &registry, &rows, &findings);
        assert!(text.contains("reported.finance.bookings_without_beleg"), "{text}");
        assert!(text.contains("2.0000"), "{text}");
        assert!(text.contains("fresh, max_age 1w"), "{text}");
        assert!(text.contains("service fava at http://127.0.0.1:8793/metrics (scope finance)"), "{text}");
        assert!(text.contains("used by  control gobd/belegprinzip @ finance: not met"), "{text}");
    }

    #[test]
    fn metrics_takes_scope_and_dashboard_window_presets() {
        match parse(&[
            "metrics",
            "agent_hours",
            "--scope",
            "demo",
            "--window",
            "14d",
        ])
        .command
        {
            Command::Metrics {
                ids,
                scope: Some(scope),
                window: Some(MetricsWindow::FourteenDays),
            } => {
                assert_eq!(ids, vec!["agent_hours"]);
                assert_eq!(scope, "demo");
            }
            _ => panic!("metrics flags"),
        }
        assert!(Cli::try_parse_from(["factory", "metrics", "--window", "7d"]).is_err());
    }

    #[test]
    fn upstream_triggers_and_explicit_overrides_have_unambiguous_cli_flags() {
        match parse(&["task", "create", "child", "--after", "a", "--after", "b"]).command {
            Command::Task(TaskCmd::Create { after, .. }) => assert_eq!(after, vec!["a", "b"]),
            _ => panic!("after create"),
        }
        assert!(Cli::try_parse_from(["factory", "task", "create", "child", "--after", "a", "--run"]).is_err());
        assert!(Cli::try_parse_from(["factory", "task", "create", "child", "--after", "a", "--schedule", "every 5m"]).is_err());
        assert!(Cli::try_parse_from(["factory", "task", "run", "child", "--override-wait"]).is_err());
        match parse(&["task", "run", "child", "--override-wait", "--reason", "investigate"]).command {
            Command::Task(TaskCmd::Run { override_wait: true, reason: Some(reason), .. }) => assert_eq!(reason, "investigate"),
            _ => panic!("after override"),
        }
    }

    #[test]
    fn a_created_upstream_wait_is_not_described_as_manual_work() {
        let mut task = created(None);
        task.after = Some(vec!["parent-id".into()]);
        task.after_condition = Some("conditional: review route".into());
        assert!(one_line(&task).contains("waiting on parent-id; conditional: review route"));
        let note = created_note(&task, false);
        assert!(note.contains("starts once its upstream tasks finish"));
        assert!(!note.contains("nothing starts it"));
    }

    /// `#463`: a blocked report and an escalation offer answers the same way,
    /// and an answer picks from them by the numbers a person reads.
    #[test]
    fn a_question_offers_answers_and_an_answer_picks_from_them() {
        let report = ["task", "report", "t1", "--status", "blocked", "--message", "which?"];
        let offers = ["--option", "Docs", "--option", "Tests", "--option", "Version"];
        let choice = |cli: Cli| match cli.command {
            Command::Task(TaskCmd::Report { choice, .. }) => choice.choice(),
            Command::Decision(DecisionCmd::Escalate { choice, .. }) => choice.choice(),
            _ => panic!("neither asks"),
        };
        let options = vec!["Docs".to_string(), "Tests".into(), "Version".into()];
        assert_eq!(choice(parse(&report)), None, "a report without options is what it always was");
        assert_eq!(choice(parse(&[&report[..], &offers].concat())), Choice::one_of(options.clone()));
        let several = Some(Choice { options, multi: true, min: Some(1), max: Some(2) });
        let bounds = ["--multi", "--min", "1", "--max", "2"];
        assert_eq!(choice(parse(&[&report[..], &offers, &bounds].concat())), several);
        assert_eq!(choice(parse(&[&["decision", "escalate", "--reason", "yours"][..], &offers, &bounds].concat())), several);
        let refused = |args: &[&str]| Cli::try_parse_from([&["factory"], args].concat()).is_err();
        assert!(refused(&[&report[..], &["--multi"]].concat()), "several of nothing");
        assert!(refused(&[&report[..], &offers, &["--max", "2"]].concat()), "a maximum of one");

        match parse(&["task", "answer", "t1", "--pick", "1,3", "only the README"]).command {
            Command::Task(TaskCmd::Answer { text, pick, .. }) => {
                assert_eq!((picked(&pick).unwrap(), text.as_deref()), (vec![0, 2], Some("only the README")));
            }
            _ => panic!("task answer"),
        }
        match parse(&["decision", "answer", "--pick", "2", "--reason", "the tests come first"]).command {
            Command::Decision(DecisionCmd::Answer { text: None, pick, .. }) => assert_eq!(picked(&pick).unwrap(), [1]),
            _ => panic!("decision answer"),
        }
        assert!(refused(&["task", "answer", "t1"]), "neither words nor a pick");
        assert_eq!(picked(&["1".into(), "3".into()]).unwrap(), [0, 2]);
        assert_eq!(picked(&["none".into()]).unwrap(), Vec::<usize>::new());
        for wrong in ["0", "a", "1,none", "-1"] {
            assert!(picked(&[wrong.into()]).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_attention_list_shows_what_a_question_offers_and_how_to_pick() {
        let item = |extra: serde_json::Value| -> ops::Exception {
            let mut item = serde_json::json!({
                "kind": "blocked", "severity": "high", "scope": "demo", "task_id": "t1", "run_id": "r1", "title": "Tidy up",
                "since": "2026-10-05T09:00:00Z", "age_s": 60, "reason": "which ones?", "actions": ["answer"]
            });
            item.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            serde_json::from_value(item).unwrap()
        };
        let plain = exception_text(&item(serde_json::json!({})));
        assert!(!plain.contains("--pick"), "{plain}");
        let several = exception_text(&item(serde_json::json!({ "options": ["Docs", "Tests"], "multi": true, "min": 1 })));
        assert!(several.contains("1. Docs\n      2. Tests\n      pick at least 1: factory task answer t1 --pick 1,2"), "{several}");
        let answered = exception_text(&item(serde_json::json!({ "answered_at": "2026-10-05T09:01:00Z" })));
        assert!(answered.contains("[answered, waiting for the agent]"), "{answered}");
    }

    #[test]
    fn the_actions_carry_a_reason_and_an_answer_needs_one() {
        match parse(&["task", "run", "t1", "--reason", "try again"]).command {
            Command::Task(TaskCmd::Run { reason: Some(r), .. }) => assert_eq!(r, "try again"),
            _ => panic!("run"),
        }
        match parse(&["task", "cancel", "t1"]).command {
            Command::Task(TaskCmd::Cancel { reason: None, .. }) => {}
            _ => panic!("cancel"),
        }
        match parse(&["task", "skip-next", "t1", "--reason", "holiday"]).command {
            Command::Task(TaskCmd::SkipNext { id: Some(id), reason: Some(_) }) => assert_eq!(id, "t1"),
            _ => panic!("skip-next"),
        }
        match parse(&["task", "edit", "t1", "--pause-schedule", "--reason", "stop the line"]).command {
            Command::Task(TaskCmd::Edit { pause_schedule: true, reason: Some(_), .. }) => {}
            _ => panic!("edit"),
        }
        match parse(&["decision", "escalate", "--reason", "widens the mandate", "--option", "Merge as-is", "--option", "Wait"]).command {
            Command::Decision(DecisionCmd::Escalate { reason, choice, task, .. }) => {
                assert_eq!((reason.as_str(), choice.options, task), ("widens the mandate", vec!["Merge as-is".to_string(), "Wait".to_string()], None));
            }
            _ => panic!("decision escalate"),
        }
        match parse(&["decision", "answer", "use postgres", "--reason", "the repo already does"]).command {
            Command::Decision(DecisionCmd::Answer { text, .. }) => assert_eq!(text.as_deref(), Some("use postgres")),
            _ => panic!("decision answer"),
        }
        match parse(&["task", "answer", "t1", "merge as-is"]).command {
            Command::Task(TaskCmd::Answer { id, text, pick, reason, .. }) => {
                assert_eq!((id.as_str(), text.as_deref(), pick.len(), reason), ("t1", Some("merge as-is"), 0, None));
            }
            _ => panic!("task answer"),
        }
        match parse(&["run", "answer", "r1", "use staging", "--reason", "it asked"]).command {
            Command::Run(RunCmd::Answer { id, text, reason }) => {
                assert_eq!((id.as_str(), text.as_str(), reason.as_str()), ("r1", "use staging", "it asked"));
            }
            _ => panic!("answer"),
        }
        assert!(Cli::try_parse_from(["factory", "run", "answer", "r1", "yes"]).is_err(), "no reason, no answer");
        match parse(&["task", "close", "t1", "--reason", "not_planned", "--note", "the client dropped it"]).command {
            Command::Task(TaskCmd::Close { id: Some(id), reason: CloseReason::NotPlanned, duplicate_of: None, note: Some(note) }) => {
                assert_eq!((id.as_str(), note.as_str()), ("t1", "the client dropped it"));
            }
            _ => panic!("close"),
        }
        match parse(&["task", "close", "t1", "--reason", "duplicate", "--duplicate-of", "t0"]).command {
            Command::Task(TaskCmd::Close { reason: CloseReason::Duplicate, duplicate_of: Some(of), .. }) => assert_eq!(of, "t0"),
            _ => panic!("close duplicate"),
        }
        assert!(Cli::try_parse_from(["factory", "task", "close", "t1"]).is_err(), "no reason, no close");
        assert!(Cli::try_parse_from(["factory", "task", "close", "t1", "--reason", "meh"]).is_err());
        match parse(&["task", "reopen", "t1"]).command {
            Command::Task(TaskCmd::Reopen { id: Some(_), reason: None }) => {}
            _ => panic!("reopen"),
        }
    }

    #[test]
    fn task_list_status_takes_failed_and_closed_as_well_as_a_stored_status() {
        assert_eq!("failed".parse::<StatusFilter>().unwrap(), StatusFilter::Failed);
        assert_eq!("closed".parse::<StatusFilter>().unwrap(), StatusFilter::Closed);
        assert_eq!("pending".parse::<StatusFilter>().unwrap(), StatusFilter::Is(TaskStatus::Pending));
        assert!("nonsense".parse::<StatusFilter>().is_err());
        assert_eq!(StatusFilter::Failed.wire(), Some(TaskStatus::Blocked));
        assert_eq!(StatusFilter::Closed.wire(), None);
        match parse(&["task", "list", "--parent", "parent-id"]).command {
            Command::Task(TaskCmd::List { parent: Some(parent), .. }) => assert_eq!(parent, "parent-id"),
            _ => panic!("task list --parent"),
        }
    }

    #[test]
    fn an_empty_report_reads_as_nothing_needing_anyone() {
        let now = chrono::Utc::now();
        let report = ops::report(&ops::OperationsInput { now, ..Default::default() });
        assert_eq!(attention_text(&report), "Nothing needs you.");
        let text = stats_text(&report);
        assert!(text.contains("NEEDS ATTENTION  none"), "{text}");
        assert!(text.contains("HEALTH  last 7d"), "{text}");
        assert!(text.contains("no run records queue waits"), "{text}");
    }

    // -- usage and cost (#117) ----------------------------------------------

    #[test]
    fn budget_cli_defaults_to_scope_and_accepts_provider_account_grouping() {
        let cli = Cli::try_parse_from(["factory", "budget"]).unwrap();
        assert!(matches!(cli.command, Command::Budget { by, scope: None, command: None } if by == "scope"));
        let cli = Cli::try_parse_from(["factory", "budget", "--scope", "work", "--by", "provider"]).unwrap();
        assert!(matches!(cli.command, Command::Budget { by, scope: Some(scope), command: None } if by == "provider" && scope == "work"));
    }

    #[test]
    fn budget_cli_shows_unknown_remaining_and_unattributed_scoped_spend() {
        use factory_core::budget;
        use factory_core::usage::{CostGroupBy, CostReport, CostRow};
        let month = budget::Month::at(chrono::Utc::now()).unwrap();
        let spent = CostRow { runs: 1, runs_unknown: 1, ..CostRow::new("total", None) };
        let assessment = budget::assess(Some(50.0), &spent, 1, &month);
        let report = budget::Report { catalogue: ".factory/budgets/limits.yaml".into(), group_by: CostGroupBy::Scope,
            spend: CostReport { basis: Default::default(), finished: None, group_by: CostGroupBy::Scope, from: month.from, to: month.as_of, scope: Some("work".into()), rows: vec![spent.clone()], total: spent.clone(), unattributed_runs: 1, daily: Vec::new() },
            budgets: vec![budget::ScopeBudget { id: "stable".into(), scope: "work".into(), path: "projects/work".into(), relation: "ancestor".into(), monthly_usd: Some(50.0), spent, unattributed_runs: 1, daily: Vec::new(), assessment,
                counts: Default::default(), on_exceeded: Default::default(), run_usd: None, step: None, hold: None }],
            month, findings: Vec::new() };
        let text = budget_text(&report);
        assert!(text.contains("remaining unknown") && text.contains("month projection unknown"), "{text}");
        assert!(text.contains("unknown scope attribution") && text.contains("[ancestor]"), "{text}");
        assert!(text.contains("Subtree caps overlap: they are not summed."), "{text}");
        // `#471`: what it counts is always said, and here the figure is a lower bound.
        assert!(text.contains("Counts: API list price, also for work on a subscription") && text.contains("at least $0.00"), "{text}");
        assert!(!text.contains("new run"), "a budget that only reports: {text}");

        let now = month_start();
        let mut row = report.budgets[0].clone();
        (row.on_exceeded, row.run_usd) = (budget::OnExceeded::Hold, Some(2.0));
        assert!(hold_text(&row).contains("One run may cost $2.00") && hold_text(&row).contains("once the limit is reached"));
        let release = budget::BudgetRelease { id: "r".into(), budget: Some("stable".into()), task: None, until: now, by: "the owner".into(), reason: None, at: now };
        let mut hold: budget::BudgetHold = serde_json::from_value(serde_json::json!({ "id": "stable", "waiting": 2, "until": now })).unwrap();
        row.hold = Some(hold.clone());
        let held = hold_text(&row);
        assert!(held.contains("no new run starts before 2027-02-01 00:00 UTC; 2 tasks wait.") && held.contains("factory budget release --scope work"), "{held}");
        hold.released = Some(release.clone());
        row.hold = Some(hold);
        assert!(hold_text(&row).contains("released until 2027-02-01 by the owner"), "{}", hold_text(&row));
        assert!(released_text(&release).starts_with("the budget holds no new run until 2027-02-01"));
        assert!(released_text(&budget::BudgetRelease { task: Some("t1".into()), budget: None, ..release }).starts_with("task t1 is released from every budget"));
    }

    fn month_start() -> chrono::DateTime<chrono::Utc> {
        "2027-02-01T00:00:00Z".parse().unwrap()
    }

    #[test]
    fn a_release_names_one_task_or_one_scope() {
        let parsed = |args: &[&str]| Cli::try_parse_from(["factory", "budget", "release"].iter().chain(args));
        assert!(matches!(parsed(&["--task", "t1", "--reason", "urgent"]).unwrap().command,
            Command::Budget { command: Some(BudgetCmd::Release { scope: None, task: Some(task), reason: Some(reason) }), .. } if task == "t1" && reason == "urgent"));
        assert!(matches!(parsed(&["--scope", "work"]).unwrap().command,
            Command::Budget { command: Some(BudgetCmd::Release { scope: Some(scope), task: None, reason: None }), .. } if scope == "work"));
        assert!(parsed(&[]).is_err());
        assert!(parsed(&["--scope", "work", "--task", "t1"]).is_err());
    }

    #[test]
    fn a_when_is_a_span_back_a_date_or_rfc3339() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-09-25T12:00:00Z").unwrap().with_timezone(&chrono::Utc);
        assert_eq!(parse_when("7d", now).unwrap().to_rfc3339(), "2026-09-18T12:00:00+00:00");
        assert_eq!(parse_when("12h", now).unwrap().to_rfc3339(), "2026-09-25T00:00:00+00:00");
        assert_eq!(parse_when("2026-09-01", now).unwrap().to_rfc3339(), "2026-09-01T00:00:00+00:00");
        assert_eq!(
            parse_when("2026-09-01T10:00:00+02:00", now).unwrap().to_rfc3339(),
            "2026-09-01T08:00:00+00:00"
        );
        assert!(parse_when("last tuesday", now).is_err());
    }

    #[test]
    fn an_unknown_count_prints_as_a_question_mark_and_an_unknown_run_says_why() {
        use factory_core::usage::{RunUsage, TokenCounts, UsageState};
        let mut u = RunUsage::unknown("the herdr runtime has no source for usage", 1);
        assert_eq!(usage_block(&u), "usage      unknown -- the herdr runtime has no source for usage");
        let script = RunUsage { state: UsageState::Known, no_model: true, cost_usd: Some(0.0), ..RunUsage::unknown("", 2) };
        assert_eq!(usage_block(&script), "usage      $0.00 -- no model used");
        u.state = UsageState::Known;
        u.reason = None;
        u.tokens = TokenCounts { input: Some(61_000), output: Some(900), cache_read: None, cache_write: Some(0) };
        u.cost_usd = Some(2.7);
        u.pricing_sources = vec!["litellm@x".into()];
        let text = usage_block(&u);
        assert!(text.contains("61.0k in, 900 out, ? cache read, 0 cache write (total ?)"), "{text}");
        assert!(text.contains("$2.70 priced by litellm@x"), "{text}");
        assert_eq!(fmt_usd(0.001), "<$0.01");
        assert_eq!(fmt_usd(0.0), "$0.00");
    }

    #[test]
    fn the_cost_table_says_how_many_runs_are_not_in_its_sums() {
        use factory_core::usage::{CostGroupBy, CostReport, CostRow};
        let mut row = CostRow::new("issue=117", None);
        row.add(None);
        let report = CostReport {
            basis: Default::default(), finished: None,
            group_by: CostGroupBy::Issue,
            from: chrono::Utc::now() - chrono::Duration::days(30),
            to: chrono::Utc::now(),
            scope: None,
            rows: vec![row.clone()],
            total: CostRow { key: "total".into(), ..row },
            unattributed_runs: 0,
            daily: Vec::new(),
        };
        let text = costs_text(&report);
        assert!(text.contains("issue=117"), "{text}");
        assert!(!text.contains("$0.00"), "a group with nothing measured is ?, not free: {text}");
        assert!(text.contains("1 of 1 runs have no measured cost"), "{text}");
    }

    #[test]
    fn the_cost_table_counts_standing_agents_beside_the_runs() {
        use factory_core::usage::{CostGroupBy, CostReport, CostRow, StandingSpend};
        let report = |standing: StandingSpend, cost: f64| {
            let mut row = CostRow::new("(standing agents)", None);
            row.cost_usd = cost;
            row.standing = standing;
            CostReport {
                basis: Default::default(), finished: None,
                group_by: CostGroupBy::Task,
                from: chrono::Utc::now() - chrono::Duration::days(30),
                to: chrono::Utc::now(),
                scope: None,
                rows: vec![row.clone()],
                total: row,
                unattributed_runs: 0,
                daily: Vec::new(),
            }
        };
        let two = StandingSpend { agents: 2, unknown: 1, partial: 1, tokens_incomplete: 1, cost_usd: 3.0 };
        let text = costs_text(&report(two, 3.0));
        assert!(text.contains("2 standing agents are in these sums beside the runs, with $3.00 of the cost."), "{text}");
        assert!(text.contains("1 could not be measured. 1 used at least what is shown."), "{text}");
        let silent = StandingSpend { agents: 1, unknown: 1, ..Default::default() };
        let text = costs_text(&report(silent, 0.0));
        assert!(text.contains("with ? of the cost") && !text.contains("$0.00"), "nothing measured is ?, not free: {text}");
    }

    #[test]
    fn the_cost_table_says_where_the_cost_of_direct_work_is() {
        use factory_core::usage::{CostGroupBy, CostReport, CostRow, DirectSpend};
        let text = |direct: DirectSpend, cost: f64| {
            let mut row = CostRow::new("Tidy up", None);
            (row.cost_usd, row.direct) = (cost, direct);
            costs_text(&CostReport {
                basis: Default::default(), finished: None,
                group_by: CostGroupBy::Task,
                from: chrono::Utc::now() - chrono::Duration::days(30),
                to: chrono::Utc::now(),
                scope: None,
                rows: vec![row.clone()],
                total: row,
                unattributed_runs: 0,
                daily: Vec::new(),
            })
        };
        let some = text(DirectSpend { tasks: 3, unknown: 1, cost_unknown: 1, partial: 0, cost_usd: 2.0 }, 2.0);
        assert!(some.contains("$2.00"), "{some}");
        assert!(some.contains("For 1 nobody could say; what those used is counted under STANDING."), "{some}");
        assert!(some.contains("For 1 there is no price, so that cost is in no sum."), "{some}");
        let none = text(DirectSpend { tasks: 1, cost_unknown: 1, ..Default::default() }, 0.0);
        assert!(!none.contains("$0.00") && !none.contains("STANDING."), "no price is ?, not free: {none}");
    }

    #[test]
    fn a_direct_tasks_usage_counts_its_run() {
        use factory_core::usage::{CostRow, DirectSpend, TaskUsage};
        let text = |direct: DirectSpend, tokens: u64| {
            let mut total = CostRow { cost_usd: direct.cost_usd, direct, ..Default::default() };
            total.tokens.input = tokens;
            task_usage_text(&TaskUsage {
                task_id: "t".into(), total, original_estimate: None, actual_wall_seconds: None, actual_active_seconds: None,
                actual_cost_usd: None, time_comparison: None, cost_comparison: None, runs: Vec::new(),
            })
        };
        let read = text(DirectSpend { tasks: 1, cost_usd: 0.25, ..Default::default() }, 1200);
        assert!(read.starts_with("usage over 1 run\n  total      1.2k tokens, $0.25"), "{read}");
        let unread = text(DirectSpend { tasks: 1, unknown: 1, ..Default::default() }, 0);
        assert!(unread.starts_with("usage over 1 run\n  total      unknown"), "{unread}");
    }

    #[test]
    fn the_cost_table_shows_estimate_vs_actual_per_group_when_there_is_one() {
        use factory_core::usage::{CostGroupBy, CostReport, CostRow};
        let mut row = CostRow::new("scope=web", None);
        row.runs = 5;
        row.estimated_runs = 5;
        row.within_range = 4;
        row.median_actual_over_expected = Some(1.2);
        let mut nothing = CostRow::new("scope=demo", None);
        nothing.runs = 1;
        let report = CostReport {
            basis: Default::default(), finished: None,
            group_by: CostGroupBy::Scope,
            from: chrono::Utc::now() - chrono::Duration::days(30),
            to: chrono::Utc::now(),
            scope: None,
            rows: vec![row, nothing],
            total: CostRow::new("total", None),
            unattributed_runs: 0,
            daily: Vec::new(),
        };
        let text = costs_text(&report);
        assert!(text.contains("4/5 in range, 1.20x median"), "{text}");
        assert!(text.contains("scope=demo"), "{text}");
        // A group with nothing estimated says so plainly, not "0/0".
        let demo_line = text.lines().find(|l| l.contains("scope=demo")).unwrap();
        assert!(demo_line.contains(" - "), "{demo_line}");
    }

    #[test]
    fn intake_definitions_text_is_silent_for_a_scope_with_nothing_declared() {
        let plain = factory_core::intake::RouteOptions { scope: "demo".into(), ..Default::default() };
        assert_eq!(intake_definitions_text(&[plain]), "");
    }

    #[test]
    fn intake_definitions_text_names_the_scope_its_extra_checks_limits_and_findings() {
        use factory_core::ready::{AppliedCheck, Finding, FindingKind, Origin, ReadyDefinition, Tolerance};
        let route = factory_core::intake::RouteOptions {
            scope: "security-team".into(),
            definition: ReadyDefinition {
                scope: "security-team".into(),
                checks: vec![AppliedCheck {
                    id: "threat-model".into(),
                    pass_condition: "names a threat model".into(),
                    categories: vec!["security-report".into()],
                    declared_at: Origin { scope: "security-team".into(), file: "security".into() },
                }],
                max_complexity: 6,
                observability_tolerance: Tolerance::Low,
                unreadable: vec![],
            },
            findings: vec![Finding {
                kind: FindingKind::Loosening,
                subject: "security-team".into(),
                detail: "max_complexity 8 loosens the inherited 6".into(),
            }],
            ..Default::default()
        };
        let text = intake_definitions_text(&[route]);
        assert!(text.contains("scope `security-team`"), "{text}");
        assert!(text.contains("threat-model") && text.contains("security-report"), "{text}");
        assert!(text.contains("max_complexity: 6"), "{text}");
        assert!(text.contains("observability_tolerance: low"), "{text}");
        assert!(text.contains("loosens the inherited 6"), "{text}");
    }

    #[test]
    fn intake_definitions_text_shows_an_unreadable_definition_even_with_nothing_else_declared() {
        let route = factory_core::intake::RouteOptions {
            scope: "demo".into(),
            definition: factory_core::ready::ReadyDefinition {
                scope: "demo".into(),
                unreadable: vec!["definition of ready for demo could not be read: ...".into()],
                ..Default::default()
            },
            ..Default::default()
        };
        let text = intake_definitions_text(&[route]);
        assert!(text.contains("could not be read"), "{text}");
    }

    #[test]
    fn intake_definitions_text_never_says_unreadable_twice() {
        use factory_core::ready::{Finding, FindingKind, ReadyDefinition};
        let route = factory_core::intake::RouteOptions {
            scope: "demo".into(),
            definition: ReadyDefinition {
                scope: "demo".into(),
                unreadable: vec!["definition of ready for demo could not be read: security binds \"security\", but no security.yaml file exists".into()],
                ..Default::default()
            },
            findings: vec![Finding {
                kind: FindingKind::Unreadable,
                subject: "demo".into(),
                detail: "binds \"security\", but no security.yaml file exists".into(),
            }],
            ..Default::default()
        };
        let text = intake_definitions_text(&[route]);
        assert_eq!(text.matches("could not be read").count(), 1, "{text}");
        assert!(!text.contains("finding ["), "an Unreadable finding restates the blocker sentence -- left out: {text}");
    }

    #[test]
    fn a_part_workflow_says_which_node_plays_which_role() {
        let draft: factory_core::workflow::WorkflowDraft =
            serde_yaml_ng::from_str(include_str!("../../../workflows/epic-part.yaml")).unwrap();
        let definition = factory_core::workflow::WorkflowDefinition::from_draft(draft);
        let text = super::workflow_text(&definition);
        assert!(text.contains("part workflow: entry implement, deliverable implement, terminal review"), "{text}");
        let lint = factory_core::workflow::WorkflowLint {
            subject: definition.id.clone(),
            scope: "factory".into(),
            plans: Vec::new(),
            injections: Vec::new(),
            violations: Vec::new(),
            injected: None,
            part: Some(definition.part_shape().unwrap()),
        };
        assert!(super::lint_text(&lint).contains("over two sample parts (b after a)"));
    }

    #[test]
    fn help_never_prints_the_value_of_a_secret_environment_variable() {
        // Agents run `--help` inside a run, where these hold the run's own
        // tokens, and clap prints an env-backed option's current value unless
        // told not to. Only a variable known to hold no secret may be shown.
        const SHOWN: [&str; 2] = ["FACTORY_ROOT", "FACTORY_URL"];
        fn visit(command: &clap::Command, path: &str, seen: &mut Vec<String>, leaks: &mut Vec<String>) {
            for arg in command.get_arguments() {
                let Some(name) = arg.get_env().and_then(|name| name.to_str()) else { continue };
                seen.push(name.to_string());
                if !SHOWN.contains(&name) && !arg.is_hide_env_values_set() {
                    leaks.push(format!("{path} --{} ({name})", arg.get_long().unwrap_or_default()));
                }
            }
            for sub in command.get_subcommands() {
                visit(sub, &format!("{path} {}", sub.get_name()), seen, leaks);
            }
        }
        let (mut seen, mut leaks) = (Vec::new(), Vec::new());
        visit(&<Cli as clap::CommandFactory>::command(), "factory", &mut seen, &mut leaks);
        for name in ["FACTORY_TOKEN", "FACTORY_TASK_TOKEN"] {
            assert!(seen.iter().any(|s| s == name), "{name} backs no option any more: {seen:?}");
        }
        assert!(leaks.is_empty(), "set hide_env_values = true on: {leaks:#?}");
    }
}
