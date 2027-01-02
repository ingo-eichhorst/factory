use crate::assignment::AssignedTask;
use crate::role::{Grant, Reach, RoleDef};
use crate::roster::TrackWork;
use factory_kernel::{FactoryError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub use crate::chat::Transcript;
pub use factory_kernel::{LaunchKind, LaunchSpec};

/// What ties a launch to one attempt at one task. Absent when the agent is
/// being started to stand there rather than to do something.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskBinding {
    pub task: AssignedTask,
    pub run_id: String,
    pub attempt: u32,
    /// The secret the agent must present when reporting on this run.
    pub token: String,
    /// Set when this run is working in a git worktree of its own rather than
    /// the scope, so the prompt can say so and name the branch. `None` for a
    /// run that used the scope directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    /// The worktree's root, set only when the run's working directory is a
    /// subdirectory of it: a scope inside a larger repository works in its
    /// own directory of a worktree of the whole repository (`#379`), and the
    /// prompt says so, since a commit there must take changes outside it
    /// too. `None` for a scope that is its own repository, a run without a
    /// worktree, or a sandboxed run -- and absent on the wire then, like
    /// `upstream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_root: Option<PathBuf>,
    /// Set only when this run is `factory task run --continue` (#178) having
    /// actually resumed the harness's own conversation -- mirrors
    /// `Run::resumed_session`. Tells `reporting_contract`/`prompt` to say
    /// earlier report commands, if any linger in the resumed history, are
    /// void, and names the session being picked back up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_session: Option<String>,
    /// This task's direct parents in a workflow, each with the output it
    /// finished with -- empty for a root node or a task outside any
    /// workflow. Computed once, at dispatch (`Engine::dispatch`), from that
    /// moment's workflow-run state; a task not spawned by a workflow never
    /// has one to compute. `TaskBinding` crosses the out-of-process plugin
    /// protocol, so an older plugin build must still decode a binding that
    /// carries this key (`default`), and the common case -- nothing
    /// upstream -- should not put an empty array on the wire on every
    /// dispatch either (`skip_serializing_if`). See `Task::worktree` for the
    /// same reasoning applied to another field added after the wire shape
    /// already existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstream: Vec<UpstreamOutput>,
    /// The knowledge pages this run was handed, searched once at dispatch
    /// when the task has `knowledge_hints` on and something matched. `None`
    /// otherwise -- and absent on the wire then, for the same reason as
    /// `upstream`. Page ids and reasons only, never page text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge: Option<factory_kernel::KnowledgeHints>,
    /// The scope's memory and skills (`#339`), read from its files once, at
    /// dispatch: its facts, the owner profile and the skills it may improve.
    /// `None` for a scope declaring none -- and absent on the wire then, for
    /// the same reason as `upstream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<factory_kernel::ScopeMemory>,
    /// The steps this run must pass before its `done` counts (`#118`) --
    /// `Run::required_steps`, fixed at dispatch. Named in the reporting
    /// contract so the agent can run them itself before it says it is done.
    /// Absent on the wire when empty, like `upstream`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_steps: Vec<factory_kernel::RequiredStep>,
    /// What the task is estimated at, in words, and whether the agent has to
    /// give its own (#476). `None` for a task without one, and absent on the
    /// wire then, like `upstream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate: Option<EstimateContext>,
    /// This workflow node's agent-selectable exits, fixed at dispatch with
    /// the current round counts. Empty outside a workflow node and then the
    /// reporting contract never mentions `--send-to`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agent_exits: Vec<AgentExitContext>,
    /// The channel the owner approved this task's result delivery to
    /// (`#337`), fixed at dispatch -- the task's `deliver`. The reporting
    /// contract names the one command that uses it. Absent on the wire when
    /// there is none, like `upstream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver: Option<String>,
    /// `deliver` is the outbox (`#463`) and no channel: what is sent waits for
    /// the owner's own times, and takes a class and no file.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outbox: bool,
    /// The channel this task is a message from (`#338`): the owner wrote it
    /// there, and the run's result goes back there as the answer. Set only
    /// when it is also the channel `deliver` names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExitContext {
    pub to: String,
    pub rule: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rounds: Option<u32>,
    #[serde(default)]
    pub rounds_used: u32,
}

/// One direct parent's contribution to a downstream workflow node's dispatch:
/// which node and task it came from, its title (so a prompt can name it
/// without a second lookup), and the result it finished with. `result` is
/// `None` when the parent task carries none -- reached today only if a task
/// somehow finished `Done` without ever calling `--result`, since a workflow
/// node only ever becomes a parent once its task is `Done`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamOutput {
    pub node_id: String,
    pub task_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
}

/// How much of a workflow parent's result a downstream dispatch keeps.
/// Applied once where `upstream` is computed (`Engine::dispatch`) and again,
/// defensively, wherever it is rendered (`HarnessAgent::prompt`), so a huge
/// result can never blow up a prompt or a task record even if some future
/// caller skips the first truncation.
pub const UPSTREAM_RESULT_BYTE_CAP: usize = 16 * 1024;

/// `s` as one shell word: bare when it is only safe characters, otherwise in
/// single quotes. For paths written into a command an agent types.
fn shell_word(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%=,".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Keep at most `max_bytes` of `s`'s tail, marking the cut so truncated text
/// reads as a cut rather than as the whole thing. The marker is budgeted
/// inside `max_bytes` rather than added on top of it, which is what makes
/// this idempotent: truncating an already-truncated string with the same cap
/// is a no-op instead of stacking a second marker in front of a shorter and
/// shorter tail.
pub fn truncate_tail(s: &str, max_bytes: usize) -> std::borrow::Cow<'_, str> {
    if s.len() <= max_bytes {
        return std::borrow::Cow::Borrowed(s);
    }
    let marker = format!("[... truncated to the last {max_bytes} bytes ...]\n");
    if marker.len() >= max_bytes {
        // A pathologically small cap: not even the marker fits. Neither
        // caller in this codebase asks for one anywhere near this small
        // (both are tens of kilobytes), but truncating the marker itself
        // keeps "never longer than max_bytes" true regardless of that.
        let mut end = max_bytes.min(marker.len());
        while end > 0 && !marker.is_char_boundary(end) {
            end -= 1;
        }
        return std::borrow::Cow::Owned(marker[..end].to_string());
    }
    let keep = max_bytes - marker.len();
    let mut start = s.len().saturating_sub(keep);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    std::borrow::Cow::Owned(format!("{marker}{}", &s[start..]))
}

/// Where a task run's upstream-outputs file lives, given only its task id and
/// the instance's guides directory -- the free-function twin of
/// `run_guide_path`, kept for the same reason: `close_session` needs to name
/// this file for cleanup long after the `AgentContext` that wrote it is gone.
pub fn upstream_output_path(guides_dir: &Path, task_id: &str) -> PathBuf {
    guides_dir.join(format!("upstream-{task_id}.json"))
}

/// Where a task run's knowledge-hints file lives -- `upstream_output_path`'s
/// twin, for the same reader (the shell agent) and the same cleanup.
pub fn knowledge_hints_path(guides_dir: &Path, task_id: &str) -> PathBuf {
    guides_dir.join(format!("knowledge-{task_id}.json"))
}

/// Where a task run's memory file lives -- the scope's memory and skills as
/// JSON, for the shell agent (`FACTORY_MEMORY_FILE`), removed with the others.
pub fn memory_path(guides_dir: &Path, task_id: &str) -> PathBuf {
    guides_dir.join(format!("memory-{task_id}.json"))
}

/// The section a harness agent's prompt gets when its scope keeps memory or
/// skills (`#339`): the facts and the owner profile in full, every entry
/// numbered the way `factory memory replace|remove --entry <n>` names it,
/// and each skill's procedure by path -- never its text, which the agent
/// opens itself. Task content, like the knowledge hints: the commands that
/// change any of it are in the reporting contract.
pub fn memory_section(memory: &factory_kernel::ScopeMemory) -> String {
    let mut out = String::from("What this scope keeps between runs -- read it before you start:\n");
    let file = |out: &mut String, heading: &str, file: &factory_kernel::MemoryFile| {
        out.push_str(&format!(
            "\n{heading} ({}, {} of {} characters):\n",
            file.path, file.chars, file.max_chars
        ));
        if let Some(error) = &file.error {
            out.push_str(&format!("(could not be read: {error})\n"));
        } else if file.entries.is_empty() {
            out.push_str("(no entries yet)\n");
        }
        for (i, entry) in file.entries.iter().enumerate() {
            out.push_str(&format!("[{}] {}\n", i + 1, entry.replace('\n', "\n    ")));
        }
    };
    if let Some(facts) = &memory.facts {
        file(&mut out, "This scope's facts", facts);
    }
    if let Some(profile) = &memory.profile {
        let heading = if profile.shared {
            "The owner's profile, shared by every scope that keeps one"
        } else {
            "The owner's profile"
        };
        file(&mut out, heading, profile);
    }
    if !memory.skills.is_empty() {
        out.push_str("\nSkills -- procedures to follow. Open each one's SKILL.md before you start:\n");
        for skill in &memory.skills {
            let line = match (&skill.archived, &skill.error) {
                (Some(_), _) => format!(
                    "- {}: archived by curation, so this run does not have it (the owner restores it with `factory skill restore {}`)",
                    skill.name, skill.name
                ),
                (None, Some(error)) => format!("- {}: not available ({error})", skill.name),
                (None, None) => format!(
                    "- {}: {} (learn: {})",
                    skill.name,
                    skill.skill_file(),
                    match skill.learn {
                        factory_kernel::Learn::Propose => "propose -- a better procedure is filed for the owner to accept",
                        factory_kernel::Learn::Apply => "apply -- a better procedure is written at once",
                        factory_kernel::Learn::Off => "off -- follow it, do not change it",
                    }
                ),
            };
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// The memory and skill commands a run's contract names (`#339`), when its
/// scope keeps either; empty otherwise, and the contract says nothing. `id`
/// is the contract's own: in explicit mode it carries `--run-token` too.
fn learning_commands(memory: &factory_kernel::ScopeMemory, bin: &str, id: &str) -> String {
    let mut out = String::new();
    if memory.facts.is_some() || memory.profile.is_some() {
        let (flag, which, profile_note) = match (&memory.facts, &memory.profile) {
            (Some(_), Some(_)) => ("", "its facts", " Add `--profile` to any of these for the owner profile instead."),
            (None, Some(_)) => (" --profile", "the owner profile", ""),
            _ => ("", "its facts", ""),
        };
        out.push_str(&format!(
            "\nMemory -- what the next run of this scope should know goes into {which}, one entry per thing worth \
             remembering; `<n>` is an entry's number in the list above. A write that would go over a file's budget \
             is refused with the entries to drop -- nothing is ever cut to fit -- and one that looks like a secret \
             is refused outright: say where a credential is kept, never what it is. Each change is journaled on \
             this run.{profile_note}\n\
             - Remember: {bin} memory add --task {id}{flag} \"<one entry>\"\n\
             - Correct:  {bin} memory replace --task {id}{flag} --entry <n> \"<the entry as it should read>\"\n\
             - Forget:   {bin} memory remove --task {id}{flag} --entry <n>\n"
        ));
    }
    let learnable: Vec<&str> = memory
        .skills
        .iter()
        .filter(|s| s.present() && s.learn != factory_kernel::Learn::Off)
        .map(|s| s.name.as_str())
        .collect();
    if !learnable.is_empty() {
        out.push_str(&format!(
            "\nSkills ({}) -- when this run finds a better procedure than a skill's SKILL.md says (a pitfall, an \
             endpoint, a step that works better), change the skill: copy the files you change into a directory of \
             your own, keeping their paths relative to the skill, edit them there, and submit them. Only the files \
             you give change; `--remove <path>` deletes one. Edit nothing in the skill's own directory yourself.\n\
             - Improve a skill: {bin} skill submit --task {id} <skill> --from <dir> --summary \"<why the procedure is better>\"\n\
             `learn: propose` files it as a diff for the owner to accept in the Inbox; `learn: apply` writes it at \
             once. Either way it is journaled on this run.\n",
            learnable.join(", ")
        ));
    }
    out
}

/// Where a run's generated shell-agent script lives, given only its run id
/// and the instance's guides directory -- the free-function twin of
/// `run_guide_path`/`upstream_output_path`, kept for the same reason:
/// `close_session` needs to name this file for cleanup long after the
/// `AgentContext` that wrote it is gone. Keyed by run id, not task id: a
/// retry's fresh run and a previous attempt's still-closing session must
/// never share -- or delete out from under each other -- the same file.
/// That is a sharper risk here than for the guide or upstream files: this
/// one is *sourced* by the pane's shell for the run's whole duration,
/// rather than read once near the start of it.
pub fn run_shell_script_path(guides_dir: &Path, run_id: &str) -> PathBuf {
    guides_dir.join(format!("shell-{run_id}.sh"))
}

/// Where a run's generated harness settings live -- for Claude Code, the
/// `--settings` file that carries its turn-end hooks. Keyed by run id for the
/// same reason as `run_shell_script_path`: the harness reads it for the
/// session's whole life, and a retry must never share or delete a previous
/// attempt's copy. A file of its own, passed by path, rather than anything
/// written into the worktree: the scope's own `.claude/settings.json` is a
/// person's, and Claude Code merges hooks from both rather than replacing
/// either.
pub fn run_hook_settings_path(guides_dir: &Path, run_id: &str) -> PathBuf {
    guides_dir.join(format!("hooks-{run_id}.json"))
}

/// Everything an agent adapter needs to phrase a prompt and a launch.
#[derive(Debug, Clone)]
pub struct AgentContext {
    pub scope: String,
    /// The concrete agent Factory knows this session as -- a declaration's
    /// name, or a bare adapter used with no declaration. Not a harness name.
    pub agent_name: String,
    /// Absolute working directory for the run.
    pub cwd: PathBuf,
    /// Absolute path to the `factory` binary the agent is to call back with.
    pub factory_bin: PathBuf,
    /// Absolute path to the daemon's control socket.
    pub socket: PathBuf,
    /// The daemon's http interface as the agent can reach it, when the
    /// socket is out of its reach -- a run inside an OpenShell sandbox
    /// (`#218`), where the agent is on Linux in a VM and `socket` names a
    /// path on another machine. `Some` makes `env()` export `FACTORY_URL`
    /// instead of `FACTORY_SOCKET` and the explicit contract say `--url`
    /// instead of `--socket`; `None` is every other run, unchanged.
    pub callback_url: Option<String>,
    /// Where a guide written to a file, rather than passed as text, lives --
    /// under the instance root's `.factory/`, never inside a scope.
    pub guides_dir: PathBuf,
    /// `None` for a standing agent: it is being started to be there, and has
    /// nothing to report on.
    pub task: Option<TaskBinding>,
    /// What this agent presents to say which agent it is, when it is a standing
    /// one. A task run says so with its run token instead.
    pub identity_token: Option<String>,
    /// The role this agent is actually working under, resolved by
    /// `Engine::effective_role` at launch, the same call `caller_for` uses for
    /// every other request. `None` when the instance no longer defines the
    /// role the agent was given -- `access.rs` then refuses every grant, so
    /// the guide says so too rather than describing one that would be denied.
    pub role: Option<RoleDef>,
    /// The frameworks this agent's scope has its own policy for (#390): the
    /// files in its `.factory/policies/` (`Engine::policy_frameworks`),
    /// resolved once at launch the same way `role` is -- never re-read once
    /// the guide is built. Empty for a scope with no policy of its own,
    /// which is the common case and not an error; `factory_guide` then says
    /// nothing about policy at all rather than naming an empty list.
    pub policy_frameworks: Vec<String>,
    /// The objective and key result a `goal=<objective>/<kr>` label names,
    /// with both titles resolved from the goals catalogue at dispatch --
    /// `None` for a task carrying no such label, or naming one the
    /// catalogue does not (currently) define. Resolved once at launch, the
    /// same way `policy_frameworks` is, never re-read once the guide is
    /// built.
    pub goal: Option<GoalContext>,
    /// The H-importance quality attributes this agent's scope declares
    /// (`#107`), each with how its scenarios are measured and, when one is
    /// not met, its status -- resolved once at launch from the scope's
    /// merged utility tree, the same way `policy_frameworks` is. Empty for
    /// a scope binding no quality profile, or none ranked H, and then
    /// `factory_guide` says nothing about quality at all.
    pub quality: Vec<QualityAttributeContext>,
    /// For a standing agent (#476): which of its instances this is, and what is
    /// kept of its own work. `None` for a task run.
    pub own_work: Option<OwnWork>,
}

/// What a standing agent's guide says about its own work (#476), and which of
/// the agent's instances is being told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnWork {
    /// `Off` too for a harness that cannot tell Factory about its work: its
    /// guide then says nothing of it.
    pub track: TrackWork,
    /// Counted from 1. Each instance has files of its own.
    pub instance: u32,
}

/// A task's estimate as its agent is told it (#476).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EstimateContext {
    /// "usually 50 min to 3 h, from 12 tasks".
    pub words: String,
    /// The value is only the table's: the agent has to give its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm: bool,
}

/// One H-importance quality attribute, as `AgentContext::factory_guide`
/// names it: the attribute id and each of its scenarios in one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityAttributeContext {
    pub attribute: String,
    pub scenarios: Vec<QualityScenarioContext>,
}

/// One scenario under a [`QualityAttributeContext`]. Carries only what
/// changes when something real changes -- the measure's own wording and a
/// status word -- never a metric's current value or when it was read, so
/// the guide stays byte-for-byte the same from one dispatch to the next
/// while nothing about the scope's quality moved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityScenarioContext {
    pub scenario: String,
    /// `quality::describe_measure`'s one line; `None` for a draft.
    pub measure: Option<String>,
    /// `not met`, `stale` or `no data` -- `None` when the scenario is met
    /// (nothing to say) or a draft (`measure: None` already says it).
    pub status: Option<String>,
}

/// What `AgentContext::factory_guide` says about a task's `goal=` label:
/// the objective and key result it names, already resolved to their
/// authored titles so the guide never has to repeat raw ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalContext {
    pub objective_id: String,
    pub objective_title: String,
    pub kr_id: String,
    pub kr_title: String,
}

/// Where a task run's guide file lives, given only its task id and the
/// instance's guides directory. A free function rather than only a method on
/// `AgentContext` so a caller that has neither -- `close_session`, ending a
/// run after the launch that built the context is long gone -- can name the
/// exact same path without rebuilding the naming scheme by hand and risking
/// the two drifting apart. `AgentContext::guide_path` delegates here for the
/// task case; keep it that way rather than duplicating the format string.
pub fn run_guide_path(guides_dir: &Path, task_id: &str) -> PathBuf {
    guides_dir.join(format!("run-{task_id}.md"))
}

/// What a standing agent is told when it has worked for a while with no open
/// task (#476). Its harness puts it into the turn; Factory types nothing into
/// a conversation that is somebody's. The commands are in the guide.
pub fn work_reminder(bin: &str) -> String {
    format!(
        "Factory: you have been working for more than two minutes with no open task, so nobody can see what on. If this \
         will take longer, open one now: {bin} work start \"<short title>\" --estimate <how long the whole of it takes>. \
         For a quick answer, go on."
    )
}

/// The one message Factory types into a run's session when most of its time
/// limit is used. The reporting contract announces it, so an agent knows it
/// for what it is; the commands stay in the contract, which has the run's own.
pub fn timeout_warning(limit_secs: i64, left_secs: i64) -> String {
    let words = |secs: i64| match secs {
        120.. => format!("{} minutes", secs / 60),
        _ => format!("{secs} seconds"),
    };
    format!(
        "Message from Factory: this run has used most of its time limit of {}. In about {} it ends \
         as failed, finished or not. Save your work now: commit it, and push it if this task has you \
         push. Then report with the task report commands you were given: done if the work is \
         finished; blocked, naming what is left or what you are waiting for, if it is not. This is \
         the only warning.",
        words(limit_secs),
        words(left_secs),
    )
}

/// The same for a run that has used most of what one run may cost (#471).
pub fn cost_warning(limit_usd: f64, used_usd: f64) -> String {
    format!(
        "Message from Factory: this run has used ${used_usd:.2} of the ${limit_usd:.2} one run may cost. When it \
         goes over, it ends as failed, finished or not. Save your work now: commit it, and push it if this \
         task has you push. Then report with the task report commands you were given: done if the work is \
         finished; blocked, naming what is left or what you are waiting for, if it is not. This is the only \
         warning."
    )
}

impl AgentContext {
    pub fn binding(&self) -> Result<&TaskBinding> {
        self.task.as_ref().ok_or_else(|| {
            FactoryError::BadRequest(
                "this agent was started without a task, so there is nothing to say to it".into(),
            )
        })
    }

    /// The reporting contract, in the words every built-in agent puts in its
    /// prompt. Adapters are free to phrase it differently, but the commands
    /// have to be these.
    pub fn reporting_contract(&self) -> String {
        self.contract(false)
    }

    /// The same contract with the socket and the run token written into
    /// every command as flags (`#147`), for a harness whose commands do not
    /// run in the environment its session was started with. Codex runs them
    /// in a shared background host that keeps the environment of whichever
    /// session started it first, so `FACTORY_TOKEN` there is some earlier
    /// run's -- dead -- token. A flag beats the variable in the CLI, so a
    /// stale one can no longer win. The token is only good while the run is
    /// active and is cleared when it ends.
    pub fn reporting_contract_explicit(&self) -> String {
        self.contract(true)
    }

    fn contract(&self, explicit: bool) -> String {
        let Some(binding) = &self.task else {
            return String::new();
        };
        let bin = if explicit {
            let token = &binding.token;
            let endpoint = match &self.callback_url {
                Some(url) => format!("--url {}", shell_word(url)),
                None => format!(
                    "--socket {}",
                    shell_word(&self.socket.display().to_string())
                ),
            };
            format!(
                "{} {endpoint} --token {token}",
                shell_word(&self.factory_bin.display().to_string()),
            )
        } else {
            self.factory_bin.display().to_string()
        };
        let id = if explicit {
            format!("{} --run-token {}", binding.task.id, binding.token)
        } else {
            binding.task.id.clone()
        };
        // `task attach` otherwise reads the task from FACTORY_TASK_ID, which
        // is just as stale there as the token.
        let attach_to = if explicit {
            format!(" --id {} --run-token {}", binding.task.id, binding.token)
        } else {
            String::new()
        };
        let checks: Vec<String> = binding
            .required_steps
            .iter()
            .filter(|s| s.kind.enforced())
            .map(|s| {
                let command = s
                    .command
                    .as_deref()
                    .map(|c| format!(" (`{c}`)"))
                    .unwrap_or_else(|| " (no command declared)".into());
                let by = if s.required_by.is_empty() {
                    String::new()
                } else {
                    format!(", required by {}", s.required_by.join(", "))
                };
                format!("- {}{command}{by}\n", s.step)
            })
            .collect();
        let verification = if checks.is_empty() {
            String::new()
        } else {
            format!(
                "\n\nBefore done counts, Factory runs these checks itself, in your working \
                 directory, and the run waits in `verifying` until they pass:\n{}\
                 Run them yourself before you report done. If one fails, the run is blocked \
                 with the reason; fix it and report done again.",
                checks.concat()
            )
        };
        let routing = if binding.agent_exits.is_empty() {
            String::new()
        } else {
            let choices = binding
                .agent_exits
                .iter()
                .map(|exit| match exit.max_rounds {
                    Some(max) => format!(
                        "- {}: {} ({} used, {} left of {})\n",
                        exit.to,
                        exit.rule,
                        exit.rounds_used,
                        max.saturating_sub(exit.rounds_used),
                        max
                    ),
                    None => format!("- {}: {}\n", exit.to, exit.rule),
                })
                .collect::<String>();
            format!(
                "\n- Finished and route: {bin} task report {id} --status done --send-to <node> --result \"<findings for that node>\"\n\
                 \nThis workflow node may choose one of these declared routes when it finishes:\n{choices}\
                 Use `--send-to` only when its rule holds. Otherwise report plain `done`; check exits and the default route are Factory's to choose.\n"
            )
        };
        let delivery = match &binding.deliver {
            Some(owner) if binding.outbox => format!(
                "Result delivery: the owner approved sending them this task's result, with \
                 `{bin} notify {owner} \"<text>\" --class update` (at most 3000 characters, no file), before you report \
                 done -- your token stops working then. Use `--class question` only when something waits for \
                 their decision, and `--class report` for what only has to be on record. Factory sends it at the \
                 time they chose for that class. Write it to them, in plain words: what happened, what it means, \
                 and what they have to do, if anything. The same message within 12 hours is not sent again.\n\
                 \n"
            ),
            Some(channel) => format!(
                "Result delivery: the owner approved sending this task's result to the channel {channel}, with \
                 `{bin} notify {channel} \"<text>\" [--file <path>]` (files inside this run's working directory, \
                 at most 50 MB each), before you report done -- your token stops working then. Only that \
                 channel, and no other external effect. The same message within 12 hours is not sent again.\n\
                 \n"
            ),
            None => String::new(),
        };
        let reply = match &binding.reply {
            Some(channel) => format!(
                "Answering: this task is a message the owner sent through the channel {channel}, and your `--result` is \
                 sent back to them there as the answer -- write it to them, in the language they wrote in, and keep it \
                 short. Files that came with the message are listed in the instructions as paths on this host. To send \
                 them a file, use the notify command above with `--file`. To run, list or reschedule one of their tasks, \
                 do not do it yourself: end your result with one line, `/jobs`, `/run <task id>` or \
                 `/schedule <task id> <cron> [timezone]`, and they get a button to confirm it.\n\
                 \n"
            ),
            None => String::new(),
        };
        let learning = binding.memory.as_ref().map(|m| learning_commands(m, &bin, &id)).unwrap_or_default();
        let (own_estimate, estimate) = match &binding.estimate {
            Some(e) if e.confirm => (
                " --estimate <how long it will take, such as 40m>",
                format!(
                    "Estimate: nobody has estimated this task. Its value, {}, is only a table's, so your first report \
                     has to carry your own with `--estimate`: your working time for the whole run, honest rather than \
                     safe. It is measured afterwards.\n\
                     \n",
                    e.words
                ),
            ),
            Some(e) => (
                "",
                format!(
                    "Estimate: {}. If you expect something else, add `--estimate <duration>` (such as 40m) to your first \
                     report; both are kept and measured.\n\
                     \n",
                    e.words
                ),
            ),
            None => ("", String::new()),
        };
        let scope = &self.scope;
        let contract = format!(
            "Report progress by running these commands in your shell. They are how \
             this task is tracked; nothing watches your terminal to guess.\n\
             \n\
             - Starting work:   {bin} task report {id} --status running{own_estimate} --message \"<what you are doing>\"\n\
             - A useful update: {bin} task report {id} --message \"<the update>\"\n\
             - Need a human:    {bin} task report {id} --status blocked --message \"<what you need>\"\n\
             - Once answered:   {bin} task report {id} --status running --message \"<what you do now>\"\n\
             - Finished:        {bin} task report {id} --status done --result \"<what you did>\"\n\
             {routing}\
             - Gave up:         {bin} task report {id} --status failed --error \"<why>\"\n\
             \n\
             {estimate}\
             When you need a human to choose, add the answers to the blocked command, each a short line: \
             `--option \"<answer>\" --option \"<answer>\"` (2 to 4, one is picked), or with `--multi [--min <n>] [--max <n>]` \
             any of up to 12. You are answered in words or with the options that were picked. After an answer any report \
             counts as running; if you still have to wait, report blocked again.\n\
             \n\
             Release outputs: add `--artifact <file>` to the done command (repeat for multiple files). Paths are relative to this run's working directory. Factory captures their bytes and publishes provenance only after required verification passes; do not change the source or outputs while it verifies.\n\
             \n\
             {delivery}\
             {reply}\
             Dependency scans attach CycloneDX documents with `{bin} task attach{attach_to} --kind sbom|vulnerabilities <file>`. \
             Authored VEX is available with `{bin} dependencies vex {scope}`.\n\
             \n\
             Friction that is not yours to fix, or an improvement idea -- a blocked web call, a \
             missing grant, secret, tool or dependency; stale or misleading documentation; task \
             instructions or a spec that sent you the wrong way; a workflow, gate or entity that made \
             you do something pointless: `{bin} task suggest {id} --kind capability|docs|spec|process|entity|other \
             --target \"<what should change>\" --summary \"<one line>\" [--detail \"<more>\"] \
             [--wasted-tokens <n>]`. Usable any number of times, at any point in the run. Needs no grant. \
             Never put a secret in it -- leave it out rather than redact it, there is nothing to \
             redact. Not a substitute for reporting blocked when you genuinely cannot continue, and \
             not yours to act on: filing one does not fix it, and nothing here fixes it on its own \
             either -- it reaches a person, and if they act on it, a dedicated improvement agent, \
             never you.\n\
             {learning}\
             \n\
             Report running first, then finish with exactly one of done, failed, or \
             blocked -- before your turn ends. When your harness says a turn ended \
             without one of them, and nothing is still running in the background to \
             wake you, Factory may end the run as failed.\n\
             \n\
             A run has a time limit, and may have a cost limit. When about 80% of one \
             is used, Factory types one \
             message into this session saying so: save your work and report then."
        );
        let explicit_note = if explicit {
            "\n\nRun these commands exactly as written, flags included. Your shell may \
             carry another run's FACTORY_* variables, and the flags are what say which \
             run is reporting."
        } else {
            ""
        };
        // `#178`/`#180`: this run picked an earlier run's conversation back
        // up, either after infrastructure failed or for workflow feedback.
        // Whatever `factory task report` command sits
        // earlier in this same history belonged to that run, which is over
        // -- reporting with it now gets refused (`Engine::check_run_token`,
        // `Engine::caller_for`) with exactly the reason this sentence gives,
        // so the agent hears it before it happens rather than only after.
        let resumed_note = if binding.resumed_session.is_some() {
            "\n\nThis run picked up an earlier session of this same task, after that \
             run ended. Any `factory task report` command \
             you see earlier in this conversation's history belonged to that run and is \
             void now -- a newer run exists. Use only the commands above, which carry \
             this run's own token."
        } else {
            ""
        };
        contract + explicit_note + resumed_note + &verification
    }

    /// A short, adapter-neutral guide to Factory itself: what it is, who this
    /// agent is, how to call it, and exactly the commands its role allows.
    /// Adapters put this in the agent's *system* prompt rather than the task
    /// prompt, so it survives however long the session runs and whatever of
    /// the task prompt gets compacted away. It deliberately says nothing
    /// about reporting: `reporting_contract()` already carries those exact
    /// commands, in the task prompt, and this points there instead of saying
    /// them a second time in a second place.
    pub fn factory_guide(&self) -> String {
        self.guide(false)
    }

    /// The guide for a harness that runs its commands where `FACTORY_*` may be
    /// another session's (#147): it names the socket and the token's file.
    pub fn factory_guide_explicit(&self) -> String {
        self.guide(true)
    }

    fn guide(&self, explicit: bool) -> String {
        let mut out = String::new();
        if self
            .task
            .as_ref()
            .is_some_and(|binding| binding.worktree_branch.is_some())
        {
            out.push_str("This git workspace belongs to the task, not this conversation. Keep intended changes on its branch; a new run can reuse these files even with a fresh session. Never remove the worktree yourself. Factory releases it only after the task closes, or its whole workflow ends with no live or person-held run; dirty, ignored or unpushed work is retained and journaled.\n\n");
        }

        out.push_str(
            "You are running inside Factory, a daemon that hands tasks to \
             coding agents and tracks what happens. A scope is a place work \
             happens -- a project with its own agents and configuration. A \
             task is the standing intent: what to do, and with which agent; \
             a run is one attempt at it, with its own session and outcome. \
             Status comes only from an agent calling `task report`, never \
             from what a terminal looks like. Creating a task does not \
             start it, and there is no queue that will: an unscheduled task \
             stays pending until someone runs it with `task run <id>`, and a \
             scheduled one waits for its slot.\n\n",
        );

        match &self.task {
            Some(binding) => out.push_str(&format!(
                "You are {name}, in scope {scope}, working task {task_id} \
                 (\"{title}\"). This session ends with the run.\n\n",
                name = self.agent_name,
                scope = self.scope,
                task_id = binding.task.id,
                title = binding.task.title,
            )),
            None => out.push_str(&format!(
                "You are {name}, a standing agent in scope {scope}: you were \
                 started to be here, not to finish something. If nobody has \
                 given you a task, that is the job -- sit quiet and wait \
                 rather than looking for work.\n\n",
                name = self.agent_name,
                scope = self.scope,
            )),
        }

        if self
            .task
            .as_ref()
            .is_some_and(|binding| binding.task.workflow_origin.is_some())
        {
            out.push_str("Workflow feedback starts a new run of the same task, not a new task. Read the supplied findings and upstream outputs again. A compatible conversation may resume, but only this run's reporting commands and token are valid. Independent verification reviewers start fresh conversations.\n\n");
        }

        if let Some(binding) = self.task.as_ref().filter(|binding| {
            binding.task.parent_task_id.is_some()
                && binding
                    .task
                    .workflow_origin
                    .as_ref()
                    .and_then(|origin| origin.workspace.as_ref())
                    .is_some()
        }) {
            let base = &binding
                .task
                .workflow_origin
                .as_ref()
                .and_then(|origin| origin.workspace.as_ref())
                .expect("filtered above")
                .base_ref;
            out.push_str(&format!(
                "This is one internal part of a decomposed task. Your worktree was based on the integration branch `{base}`. Commit every intended change to your own branch before reporting done. Do not push it or open a pull request: Factory's single-writer integrator merges child branches, tests their combined result, and opens the one pull request to main for a person to review.\n\n"
            ));
        }

        match &self.role {
            Some(def) => {
                let reach = match def.reach {
                    Reach::Own => {
                        "your own work only -- tasks assigned to you, the run you hold, yourself"
                    }
                    Reach::Scope => "everything in your scope, and nothing past it",
                    Reach::Subtree => {
                        "everything in your scope and in every scope below it, \
                         and nothing above or beside it"
                    }
                };
                out.push_str(&format!(
                    "Your role is {role} ({describe}). Its reach is {reach}. \
                     A role describes your job; it is not a lock, so follow \
                     it rather than test it. If a command is refused, the \
                     reply names the grant you are missing -- that is the \
                     answer, not a reason to try again a different way. \
                     `factory agent role` can hand you a different role \
                     while you run; `factory agents` shows the one actually \
                     in effect right now.\n\n",
                    role = def.name,
                    describe = def.describe,
                    reach = reach,
                ));
            }
            None => out.push_str(
                "You were given a role this instance no longer defines, so \
                 none of the write commands below are yours -- only reading \
                 is. `factory agents` shows the roles this instance knows.\n\n",
            ),
        }

        let bin = self.factory_bin.display();
        let token = if explicit {
            format!(
                "Put `{}` right after it in every command: what you run may find another session's \
                 token in its environment.",
                self.explicit_flags()
            )
        } else {
            "FACTORY_TOKEN is already set in your environment and sent on every request, so you \
             never need to pass --token yourself."
                .to_string()
        };
        out.push_str(&format!(
            "Call Factory as {bin} -- the absolute path, so a `factory` \
             missing from your PATH does not matter. {token} Add --json to any \
             command for output meant to be parsed rather than read.\n\n\
             Reading is open to every agent, whatever your role: {bin} task \
             list, task show <id>, task log <id>, task output <id>; {bin} \
             agents; {bin} run list [task-id], run show <run-id>, run log \
             <run-id>, run output <run-id>; {bin} adapters; {bin} infra, \
             which shows the host, the daemon and which AI account each \
             agent's model calls go to; {bin} backup status, backup list, \
             which show whether the instance's state is backed up, how \
             recently and whether a backup has been verified; {bin} env \
             [<name>], which shows the environments this company deploys \
             to, what runs on each, its health and SLA, and {bin} deploy \
             list.\n\n\
             The company's knowledge base is part of that: {bin} knowledge \
             search <words> [--tag <tag>] lists the pages that match, best \
             first, as file paths with the reason each matched. It never \
             prints a page's text -- open the file to read it. Every page \
             belongs to a scope: you are searched your own, your sub-scopes' \
             and the company-wide ones above you, not another project's \
             (--scope <scope> asks from somewhere else). Worth a look before \
             you start on anything about a client, a product or a process the \
             company already has.\n\n",
        ));

        if let Some(own) = self.own_work.filter(|own| self.task.is_none() && own.track != TrackWork::Off) {
            out.push_str(&self.own_work_section(own, explicit));
        }

        if let Some(binding) = &self.task {
            out.push_str(&format!(
                "Something in your way is not yours to fix, or an idea worth recording: {bin} \
                 task suggest {task_id} files it -- friction from a blocked capability, stale or \
                 misleading docs, a spec that sent you the wrong way, a pointless process step, \
                 or a confusing entity. It needs no grant; any agent may use it on its own run. \
                 Factory records the run, task, scope, agent, harness and usage itself -- you \
                 only say what changed. Never put a secret in it. It is not a substitute for \
                 reporting blocked when you genuinely cannot continue, and it is not yours to \
                 act on: a person decides whether it becomes work, and if so it goes to a \
                 dedicated improvement agent, never back to you.\n\n",
                task_id = binding.task.id,
            ));
        }

        if !self.policy_frameworks.is_empty() {
            out.push_str(&format!(
                "Your scope is committed to {frameworks} -- {bin} policy \
                 status --scope {scope} shows every control and where each \
                 one stands.\n\n",
                frameworks = self.policy_frameworks.join(", "),
                scope = self.scope,
            ));
        }

        if let Some(goal) = &self.goal {
            out.push_str(&format!(
                "This task serves objective \"{objective}\" ({objective_id}), key result \
                 \"{kr}\" ({objective_id}/{kr_id}) -- goals enforce nothing, so this is context, \
                 not an instruction on top of your own.\n\n",
                objective = goal.objective_title,
                objective_id = goal.objective_id,
                kr = goal.kr_title,
                kr_id = goal.kr_id,
            ));
        }

        if !self.quality.is_empty() {
            out.push_str(&format!(
                "What \"good\" means in {scope}: these quality attributes are ranked H \
                 importance here, each with how it is measured. They are a picture, not a \
                 gate -- nothing is blocked on them -- but a change that makes one worse \
                 should say so. {bin} quality scope {scope} shows every scenario and its \
                 evidence.\n",
                scope = self.scope,
            ));
            for attr in &self.quality {
                let scenarios: Vec<String> = attr
                    .scenarios
                    .iter()
                    .map(|s| {
                        let measure = s.measure.as_deref().unwrap_or("no measure yet");
                        match &s.status {
                            Some(status) => format!("{}: {measure} [{status}]", s.scenario),
                            None => format!("{}: {measure}", s.scenario),
                        }
                    })
                    .collect();
                out.push_str(&format!("- {}: {}\n", attr.attribute, scenarios.join("; ")));
            }
            out.push('\n');
        }

        if let Some(def) = &self.role {
            let lines = self.granted_command_lines(def);
            if !lines.is_empty() {
                out.push_str("Your role also lets you:\n");
                for line in lines {
                    out.push_str(&format!("- {line}\n"));
                }
                out.push('\n');
            }
        }

        out.push_str(
            "Your reach stops where the boundary above says it does. Never \
             write anything of Factory's own -- like this guide -- into a \
             scope; a scope owns only its own config.yaml and the \
             policies a person authored in its .factory/policies/, and \
             everything else Factory keeps stays under the instance root's \
             .factory/.",
        );

        out
    }

    /// How a standing agent opens and closes tasks for what it does in its own
    /// conversation (#476). What is left out with `times` is left out here
    /// too: an agent is not asked for words the daemon would throw away.
    fn own_work_section(&self, own: OwnWork, explicit: bool) -> String {
        let bin = self.factory_bin.display();
        let work = if explicit { format!("{bin} {} work", self.explicit_flags()) } else { format!("{bin} work") };
        let full = own.track == TrackWork::Full;
        let say = |words: &str| if full { format!(" \"{words}\"") } else { String::new() };
        let mut out = format!(
            "What you do here for somebody, or on your own, is a task too once it takes more than \
             about two minutes. Open it when you start, so that others see what you are on and how \
             long it will take. These commands are yours whatever your role, and they only ever \
             mean this session:\n\
             - {work} start{title} --estimate 40m -- first thing. The estimate is required: how \
             long you expect to work, not counting time you wait for an answer. The reply says how \
             your last ones turned out.\n\
             - {work} progress{what} -- when something worth knowing happened; with --estimate 1h \
             when your first guess was wrong.\n\
             - {work} waiting{question} -- when you cannot go on without an answer. Nobody is sent a \
             message; it goes on by itself when they write to you.\n\
             - {work} done{result} -- when it is finished, or {work} failed{why} when it will not \
             be.\n\
             - {work} status -- what you have open.\n\
             A quick answer needs no task. A follow-up on the same subject belongs to the open \
             task; close that one before you start on a new subject, because one is open at a time. \
             Closing a task never ends this conversation. ",
            title = say("<title>"),
            what = say("<what happened>"),
            question = say("<what you need>"),
            result = say("<the result, in a sentence or two>"),
            why = say("<why>"),
        );
        out.push_str(if full {
            "Others can read what you write there, so use a short title and words of your own: no \
             customer names, no amounts, no secrets, and nothing quoted from the conversation.\n\n"
        } else {
            "Only the times are kept for you: what it is about is not asked, and any text you send \
             is thrown away.\n\n"
        });
        out
    }

    fn explicit_flags(&self) -> String {
        format!(
            "--socket {} --token-file {}",
            shell_word(&self.socket.display().to_string()),
            shell_word(&self.token_path().display().to_string()),
        )
    }

    /// One line per grant this role holds, each mapped to the command that
    /// exercises it. A grant with no command of its own yet -- reachable
    /// today only through the web UI -- says so honestly rather than
    /// inventing one.
    fn granted_command_lines(&self, def: &RoleDef) -> Vec<String> {
        let bin = self.factory_bin.display();
        let scope = &self.scope;
        let mut lines = Vec::new();
        for grant in Grant::ALL {
            if !def.allows(grant) {
                continue;
            }
            lines.push(match grant {
                Grant::TaskCreate => format!(
                    "task.create -> {bin} task create \"<title>\" -i \"<instructions>\" --scope {scope} --agent <agent> \
                     --estimate <how long it will take, such as 40m, or auto for what work like it took>; \
                     that creates it and nothing more -- it is not dispatched until `task run <id>` \
                     (or `task create --run`, which does both), its schedule fires, or upstream work completes when created with --after <task id>"
                ),
                Grant::TaskEdit => {
                    format!("task.edit -> {bin} task edit <id> ... (see --help for every field)")
                }
                Grant::TaskDelete => format!("task.delete -> {bin} task delete <id>"),
                Grant::TaskRun => format!("task.run -> {bin} task run <id>; an after trigger waits for upstream work. Running early requires --override-wait --reason \"<why>\" and is journaled; workflow gates still apply"),
                Grant::TaskCancel => format!("task.cancel -> {bin} task cancel <id>"),
                Grant::TaskClose => format!(
                    "task.close -> {bin} task close <id> --reason completed|not_planned|duplicate [--duplicate-of <id>] [--note <why>], {bin} task reopen <id>"
                ),
                Grant::TaskReport => match &self.task {
                    // Not repeated here: the exact commands for this run are
                    // already in the task prompt.
                    Some(_) => {
                        "task.report -> the exact commands are in your task prompt, not repeated here".to_string()
                    }
                    None => format!(
                        "task.report -> {bin} task report <id> --status <running|done|failed|blocked> --message/--result/--error \"...\", once you are given a task to report on"
                    ),
                },
                Grant::TaskAttach => format!(
                    "task.attach -> {bin} task attach --kind sbom|vulnerabilities <file>"
                ),
                Grant::AgentStart => format!("agent.start -> {bin} agent start {scope} <name> [--instance <n>]"),
                Grant::AgentConfigure => format!(
                    "agent.configure -> {bin} agent scale {scope} <name> <n|+n|-n> keeps that many standing instances of an agent up; {bin} agent max-sessions {scope} <name> <n> sets how many sessions of an agent may be open at once, standing instances and runs together, and the tasks waiting for a slot start once it allows them; {bin} agent rename {scope} <from> <to> renames one, and the tasks waiting for it move with it; {bin} agent harness <id> <harness> [--model <model>] puts one standing instance on another harness or model, on a new session (its conversation is left behind; --config goes back to the declaration); {bin} agent configure {scope} --file <agent.yaml> adds a declaration; deleting one is the web UI's Roster, not this CLI"
                ),
                Grant::AgentStop => format!("agent.stop -> {bin} agent stop <id> (one instance: <scope>/<name> is the first, '<scope>/<name>#2' the second)"),
                Grant::AgentRestart => format!(
                    "agent.restart -> {bin} agent restart <id> [--fresh] stops one idle standing instance and starts it from its declaration as it reads now (the harness installed now, the declared args now), back on the conversation it had, and prints that conversation's id; refused with nothing stopped -- the reason says busy -- while someone is attached to it or it is working or waiting on an answer, and refused without a conversation to resume unless --fresh. Scope reach covers your own scope's standing agents, and every scope's from the instance root scope"
                ),
                Grant::AgentInput => {
                    format!("agent.input -> {bin} agent input <id> --text \"...\" --key enter")
                }
                Grant::RunInput => {
                    "run.input -> type into a run's own terminal; today that is the web UI, not this CLI".to_string()
                }
                Grant::RunApprove => format!(
                    "run.approve -> {bin} run approve|reject <run-id> --reason \"...\"; {bin} run rework <run-id> accepts a verification rework proposal"
                ),
                Grant::WorkflowCreate => {
                    "workflow.create -> create a workflow in your scope; today that is the web UI's Process > Workflows view or POST /api/workflows, not this CLI".to_string()
                }
                Grant::WorkflowEdit => {
                    "workflow.edit -> change a workflow in your scope; today that is the web UI's Process > Workflows view or PATCH /api/workflows/<id>, not this CLI".to_string()
                }
                Grant::WorkflowDelete => {
                    "workflow.delete -> delete a workflow in your scope; today that is the web UI's Process > Workflows view or DELETE /api/workflows/<id>, not this CLI".to_string()
                }
                Grant::WorkflowRun => {
                    "workflow.run -> start a workflow in your scope, which also needs task.create and task.run for every node it spawns; today that is the web UI or POST /api/workflows/<id>/run, not this CLI".to_string()
                }
                Grant::WorkflowCancel => {
                    "workflow.cancel -> cancel a workflow run in your scope; today that is the web UI or POST /api/workflow-runs/<id>/cancel, not this CLI".to_string()
                }
                Grant::KnowledgeWrite => format!(
                    "knowledge.write -> {bin} knowledge import <dir> or {bin} knowledge add <file>..., with --scope <scope> to put them in that scope's folder; the grant itself is company-wide, not scoped to {scope}"
                ),
                Grant::DatasetEdit => format!(
                    "dataset.edit -> {bin} dataset create|case add|case rm|rm|import|from-tasks ..."
                ),
                Grant::BenchRun => format!(
                    "bench.run -> {bin} bench run <dataset> --agent <scope>/<agent> [--attempts N] [--concurrency N]; also bench cancel/clean <run-id>"
                ),
                Grant::PolicyAttest => format!(
                    "policy.attest -> {bin} policy attest <framework>/<id> --scope <scope> --evidence <pointer> --expires <30d|2027-01-01> [--note \"...\"]; also {bin} policy withdraw <attestation-id> --reason \"...\"; the subject is whichever scope the attestation is recorded for, but the grant itself is company-wide, not scoped to {scope}"
                ),
                Grant::GoalsCheckIn => format!(
                    "goals.checkin -> {bin} goals checkin <objective>/<kr> --value <n> --confidence <0-10> [--note \"...\"]; only for a manual key result, and the grant itself is company-wide, not scoped to {scope}"
                ),
                Grant::BackupRun => format!(
                    "backup.run -> {bin} backup run; {bin} backup verify [<snapshot>]; a backup is of the whole instance, not scoped to {scope}"
                ),
                Grant::DeployRecord => format!(
                    "deploy.record -> {bin} deploy start --env <env> --commit <sha> [--describe ..] [--committed-at <rfc3339>] prints the deployment id; {bin} deploy finish <id> --status succeeded|failed|rolled-back [--reason \"...\"]; {bin} release add --commit <sha>; only for environments of {scope}"
                ),
                Grant::IntakeAdd => format!(
                    "intake.add -> {bin} intake add \"<title>\" -i \"<what is asked>\" --scope {scope}; \
                     for work that is not yet clear, tested or known to be ours -- it is triaged before \
                     it can run. Relaying an email or chat request on somebody else's behalf (#167): \
                     add --source email|chat --provider <name> --reference <message-id> --requester <who> \
                     [--received-at <RFC3339>] -- the daemon records who relayed it, never what you claim"
                ),
                Grant::IntakeInfo => format!(
                    "intake.info -> {bin} intake info <id> \"...\"; answers a needs-info and puts the \
                     item back in the queue"
                ),
                Grant::IntakeTriage => format!(
                    "intake.triage -> {bin} intake triage <id> [--agent <agent>]; starts a triage run \
                     that assesses the item and submits it"
                ),
                Grant::IntakeAssess => format!(
                    "intake.assess -> {bin} intake assess <id> --file <assessment.json> [--decide]; also \
                     {bin} intake flag-security <id> --reason \"...\" to flag a possible security report -- \
                     confirming or dismissing one is the owner's alone, never yours"
                ),
                Grant::IntakeDecide => format!(
                    "intake.decide -> {bin} intake decide <id> ready|needs-info|split|wontfix [--run] \
                     (--run also needs task.run)"
                ),
                Grant::IntakePublish => format!(
                    "intake.publish -> {bin} intake publish <id>; posts the decided triage comment and \
                     applies the labels to the GitHub issue it came from -- only once you approve it; \
                     Factory never posts on its own"
                ),
                Grant::DeployPublish => format!(
                    "deploy.publish -> {bin} deploy mirror-plan <id>, then {bin} deploy publish <id> --approval <digest>; \
                     explicitly approves that exact GitHub repository, commit, environment and status; never automatic"
                ),
                Grant::SecretsEdit => {
                    "secrets.edit -> change a declared secret's expires, renew or note (never its value) in the \
                     instance root's secrets:; today that is the web UI's L2 Environment > Secrets tab, or \
                     PUT /api/secrets/<name>, not this CLI; the catalogue is company-wide, not scoped"
                        .to_string()
                }
                Grant::HostPower => {
                    "host.power is reserved for the owner through the UI/CLI; an agent, task, schedule or run \
                     cannot change the shared host's power mode, even with this grant. Reading is allowed."
                        .to_string()
                }
                Grant::PagePublish => format!(
                    "page.publish -> {bin} page publish <name> --file <page.html> [--title \"...\"] [--data <data.json>]; \
                     only a page {scope} declares under scope.pages. The page is shown sandboxed under a strict CSP: \
                     inline scripts and styles, images and fonts only as data: URIs, no network at all -- the --data \
                     JSON reaches it by postMessage. {bin} page list shows what is declared and published"
                ),
                Grant::DashboardEdit => {
                    "dashboard.edit -> save or reset the dashboard layout for a scope; today that is the \
                     web UI's Dashboard > Customise, or PUT/DELETE /api/dashboard?scope=, not this CLI"
                        .to_string()
                }
            });
        }
        lines
    }

    /// Where this session's guide file would live, whether or not anything
    /// has written it yet. Named per task, not per run: only one run of a
    /// task is ever in progress at a time, so a retry safely overwrites
    /// rather than leaving the last attempt's file behind. A standing
    /// agent's is named for its own identity, so restarting it overwrites
    /// the same file instead of piling up a new one.
    pub fn guide_path(&self) -> PathBuf {
        match &self.task {
            Some(binding) => run_guide_path(&self.guides_dir, &binding.task.id),
            None => self.own_file("md"),
        }
    }

    /// A standing instance's own file. Instance 1 has the name it always had;
    /// no agent name can hold a `#`, so no other agent's file is meant.
    fn own_file(&self, kind: &str) -> PathBuf {
        let n = self.own_work.map_or(1, |own| own.instance);
        let nth = if n > 1 { format!("#{n}") } else { String::new() };
        self.guides_dir.join(format!("agent-{}-{}{nth}.{kind}", self.scope, self.agent_name))
    }

    /// Where a standing instance's own token is, for a harness whose commands
    /// cannot trust their environment.
    pub fn token_path(&self) -> PathBuf {
        self.own_file("token")
    }

    /// Write that token, readable by the owner alone.
    pub fn write_token_file(&self) -> Result<Option<PathBuf>> {
        let Some(token) = &self.identity_token else {
            return Ok(None);
        };
        let path = self.token_path();
        let wrote = || -> std::io::Result<()> {
            use std::{io::Write, os::unix::fs::{OpenOptionsExt, PermissionsExt}};
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file =
                std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
            // `mode` only counts for a file that was not there.
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file.write_all(token.as_bytes())
        };
        wrote().map_err(|e| FactoryError::Other(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        Ok(Some(path))
    }

    /// Write the guide to its file, for a harness whose own system-prompt
    /// mechanism wants a path rather than inline text. Overwrites whatever
    /// was there, per `guide_path`'s naming.
    pub fn write_guide_file(&self) -> Result<PathBuf> {
        self.write_guide(self.factory_guide())
    }

    /// The same file with the explicit guide in it.
    pub fn write_guide_file_explicit(&self) -> Result<PathBuf> {
        self.write_guide(self.factory_guide_explicit())
    }

    fn write_guide(&self, guide: String) -> Result<PathBuf> {
        let path = self.guide_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                FactoryError::Other(anyhow::anyhow!("making {}: {e}", parent.display()))
            })?;
        }
        std::fs::write(&path, guide)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        Ok(path)
    }

    /// Write this run's knowledge hints to their file, for an agent (the
    /// shell agent) that would rather be pointed at a path than have them
    /// spliced into a typed line. `None` when the run was handed none.
    /// Idempotent, like `write_upstream_file`, and for the same reason.
    pub fn write_knowledge_file(&self) -> Result<Option<PathBuf>> {
        let Some(binding) = self.task.as_ref() else {
            return Ok(None);
        };
        let Some(hints) = &binding.knowledge else {
            return Ok(None);
        };
        let path = knowledge_hints_path(&self.guides_dir, &binding.task.id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                FactoryError::Other(anyhow::anyhow!("making {}: {e}", parent.display()))
            })?;
        }
        let json = serde_json::to_string_pretty(hints)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("encoding knowledge hints: {e}")))?;
        std::fs::write(&path, json)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        Ok(Some(path))
    }

    /// Write this run's memory and skills to their file, for the shell agent,
    /// the same way and for the same reason as `write_knowledge_file`. `None`
    /// when the scope keeps none.
    pub fn write_memory_file(&self) -> Result<Option<PathBuf>> {
        let Some(binding) = self.task.as_ref() else {
            return Ok(None);
        };
        let Some(memory) = &binding.memory else {
            return Ok(None);
        };
        let path = memory_path(&self.guides_dir, &binding.task.id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                FactoryError::Other(anyhow::anyhow!("making {}: {e}", parent.display()))
            })?;
        }
        let json = serde_json::to_string_pretty(memory)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("encoding scope memory: {e}")))?;
        std::fs::write(&path, json)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        Ok(Some(path))
    }

    /// Where this run's upstream-outputs file would live, if it has anything
    /// to write -- `None` for a root node or a task outside any workflow,
    /// same check `write_upstream_file` makes, so a caller can name the path
    /// without writing anything first.
    pub fn upstream_path(&self) -> Option<PathBuf> {
        let binding = self.task.as_ref()?;
        if binding.upstream.is_empty() {
            return None;
        }
        Some(upstream_output_path(&self.guides_dir, &binding.task.id))
    }

    /// Write this run's upstream outputs to their file, for an agent (the
    /// shell agent, today) that would rather point a command at a path than
    /// have a parent's stdout -- quotes, `$`, backticks, newlines and all --
    /// spliced into a typed line. `None` when there is nothing to write
    /// rather than an empty file, so a caller can tell "no parents" from
    /// "write failed". Idempotent: called from both `launch_spec` (so the
    /// path is real before `FACTORY_UPSTREAM_FILE` is exported) and `prompt`
    /// (so the inline `export` in the typed line does not depend on that
    /// order), and overwriting the same content twice is harmless.
    pub fn write_upstream_file(&self) -> Result<Option<PathBuf>> {
        let Some(path) = self.upstream_path() else {
            return Ok(None);
        };
        let upstream = &self.binding()?.upstream;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                FactoryError::Other(anyhow::anyhow!("making {}: {e}", parent.display()))
            })?;
        }
        let json = serde_json::to_string_pretty(upstream)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("encoding upstream outputs: {e}")))?;
        std::fs::write(&path, json)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        Ok(Some(path))
    }

    /// Where this run's shell-agent script would live. `None` only for a
    /// standing agent, which has no run to key a script by.
    pub fn shell_script_path(&self) -> Option<PathBuf> {
        self.task
            .as_ref()
            .map(|b| run_shell_script_path(&self.guides_dir, &b.run_id))
    }

    /// Write the shell agent's whole command wrapper -- the running/done/
    /// failed report calls, the stdout capture, and cleanup -- to its file,
    /// so the line actually typed into the pane can be a short `. '<path>'`
    /// instead of carrying all of that itself. See `ShellAgent::prompt`'s
    /// own comment for why that matters.
    pub fn write_shell_script(&self, contents: &str) -> Result<PathBuf> {
        let path = self.shell_script_path().ok_or_else(|| {
            FactoryError::BadRequest(
                "this agent was started without a task, so there is no run to script for".into(),
            )
        })?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                FactoryError::Other(anyhow::anyhow!("making {}: {e}", parent.display()))
            })?;
        }
        std::fs::write(&path, contents)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        Ok(path)
    }

    /// Write this session's harness settings file: a run's (see
    /// `run_hook_settings_path`), or a standing instance's own.
    pub fn write_hook_settings(&self, contents: &str) -> Result<PathBuf> {
        let path = match &self.task {
            Some(binding) => run_hook_settings_path(&self.guides_dir, &binding.run_id),
            None => self.own_file("settings.json"),
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                FactoryError::Other(anyhow::anyhow!("making {}: {e}", parent.display()))
            })?;
        }
        std::fs::write(&path, contents)
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("writing {}: {e}", path.display())))?;
        Ok(path)
    }

    /// The same contract as environment, for adapters that would rather read it.
    pub fn env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::from([
            ("FACTORY_SCOPE".to_string(), self.scope.clone()),
            (
                "FACTORY_BIN".to_string(),
                self.factory_bin.display().to_string(),
            ),
        ]);
        // One way to reach the daemon, never both: a sandboxed run that
        // inherited a host socket path would only have a path to nothing.
        match &self.callback_url {
            Some(url) => env.insert("FACTORY_URL".to_string(), url.clone()),
            None => env.insert(
                "FACTORY_SOCKET".to_string(),
                self.socket.display().to_string(),
            ),
        };
        // One variable says which agent is calling, whether it is standing
        // there or working a task. The CLI sends it on every request.
        if let Some(token) = self
            .task
            .as_ref()
            .map(|b| b.token.clone())
            .or_else(|| self.identity_token.clone())
        {
            env.insert("FACTORY_TOKEN".into(), token);
        }
        if let Some(b) = &self.task {
            env.insert("FACTORY_TASK_ID".into(), b.task.id.clone());
            env.insert("FACTORY_TASK_TOKEN".into(), b.token.clone());
            env.insert("FACTORY_RUN_ID".into(), b.run_id.clone());
            env.insert("FACTORY_RUN_ATTEMPT".into(), b.attempt.to_string());
        }
        env
    }
}

/// Adapter seam 1: a coding agent. Knows how its harness is started and how to
/// say a task to it.
#[async_trait::async_trait]
pub trait Agent: Send + Sync {
    fn name(&self) -> &str;

    /// One line for `factory adapters`.
    fn description(&self) -> String {
        format!("{} agent", self.name())
    }

    /// How to bring this agent up. Called for a task run and for a standing
    /// agent alike; `ctx.task` says which.
    async fn launch_spec(&self, ctx: &AgentContext) -> Result<LaunchSpec>;

    /// The text submitted to the agent once it is up. Only called when there
    /// is a task: a standing agent is started and then left alone.
    async fn prompt(&self, ctx: &AgentContext) -> Result<String>;

    /// Whether this agent works by talking to a model. `true`, the default
    /// and what a plugin gets, is a harness: a run of it the runtime saw no
    /// session in is a run nobody measured, and stays unknown. `false` is an
    /// agent that starts none -- `shell` -- so a runtime that looked and saw
    /// no harness session has measured that the run used nothing. A harness
    /// the command starts itself counts when a reading sees its session; one
    /// that came and went between two readings is missed.
    fn uses_model(&self) -> bool {
        true
    }

    /// Whether a standing session of this agent can be told how to open tasks
    /// for its own work (#476). `false`, the default and what a plugin gets,
    /// makes everything it does show as work without a task, and the chart
    /// names it as the one that cannot.
    fn tracks_own_work(&self) -> bool {
        false
    }

    /// How the daemon checks, before a task is handed over, that the program
    /// this agent starts starts at all (`#131`). Declared, never run, by the
    /// adapter: the daemon runs it, with a timeout, so a harness that hangs
    /// cannot stall a dispatch and an adapter has nothing it could panic
    /// in. `None` -- the default, and what a plugin gets -- means there is
    /// nothing to check, and the task is dispatched as it always was.
    fn health_probe(&self) -> Option<crate::harness::HealthProbe> {
        None
    }

    /// Where the models this harness can be started with are known from, so
    /// that a person can choose one. Declared the same way as `health_probe`.
    fn model_source(&self) -> crate::harness::ModelSource {
        crate::harness::ModelSource::Unknown
    }

    /// What this harness's own permission settings limit when it is started
    /// with `declared` after its own arguments (`#469`). For a page that shows
    /// it: nothing is allowed or refused on it. The default, and what a plugin
    /// gets, is that Factory does not know.
    fn own_limits(&self, declared: &[String]) -> crate::harness::OwnLimits {
        let _ = declared;
        Default::default()
    }

    /// How to pick a harness's own conversation back up by its session id
    /// (`#178`, `factory task run --continue`), declared the same way as
    /// `health_probe` -- never run, only asked. `None`, the default and what
    /// a plugin gets (the out-of-process protocol has no wire for this), means
    /// this harness never resumes: `--continue` falls back to a fresh session
    /// and journals why. Only the built-in `HarnessAgent` overrides it, and
    /// only for `claude-code`, `codex` and `pi`. `session_id` is the name the
    /// conversation was recorded under; turning that into what the harness's
    /// own CLI takes is this method's job, so no caller has to.
    fn resume_spec(&self, session_id: &str) -> Option<ResumeSpec> {
        let _ = session_id;
        None
    }

    /// The conversation a process of this harness that is running now is
    /// in, read from where the harness itself keeps it by process id --
    /// declared the same way as `resume_spec`. Asked by `factory agent
    /// restart` when the runtime's usage named none, and by the supervisor,
    /// so an agent whose session dies comes back where it was. Never
    /// "the latest conversation in this directory": `None`, the default and
    /// what a plugin gets, means this harness keeps no such record, and the
    /// restart says it found no conversation rather than guessing one.
    fn live_conversation(&self, pid: u32) -> Option<LiveConversation> {
        let _ = pid;
        None
    }

    /// The file this harness writes `conversation` to and how it reads, for a
    /// page that shows it as a chat. `None`, the default and what a plugin
    /// gets, leaves that page with the agent's screen.
    fn transcript(&self, conversation: &str) -> Option<Transcript> {
        let _ = conversation;
        None
    }
}

/// What `Agent::live_conversation` hands back: the conversation a running
/// process is in, and whether there is anything in it to go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveConversation {
    /// This one, which `resume_spec` opens again.
    In(String),
    /// One nothing has been said in yet: the harness has written no record
    /// of it that a resume could open, so a fresh start loses nothing. codex
    /// keeps a thread in memory until its first turn.
    Empty(String),
}

/// What `Agent::resume_spec` hands back: the extra arguments that make the
/// harness's own CLI pick up an existing conversation instead of starting a
/// new one. Prepended to `LaunchSpec::args`, ahead of anything
/// `append_declared_args` adds -- a subcommand like codex's `resume <id>`
/// has to come first; a flag like claude's `--resume <id>` does not care,
/// but prepending is correct either way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeSpec {
    pub args: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role::Roles;
    use factory_kernel::{WorkflowOrigin, WorkflowWorkspace};
    use std::collections::BTreeSet;

    fn task() -> AssignedTask {
        AssignedTask::new("t1", "fix the flaky test", "")
    }

    fn base(role: Option<RoleDef>) -> AgentContext {
        AgentContext {
            scope: "demo".into(),
            agent_name: "watcher".into(),
            cwd: PathBuf::from("/tmp/somewhere"),
            factory_bin: PathBuf::from("/usr/local/bin/factory"),
            socket: PathBuf::from("/tmp/factory.sock"),
            callback_url: None,
            guides_dir: PathBuf::from("/tmp/factory-guides"),
            task: None,
            identity_token: Some("identity".into()),
            role,
            policy_frameworks: Vec::new(),
            goal: None,
            quality: Vec::new(),
            own_work: None,
        }
    }

    fn with_task(mut ctx: AgentContext) -> AgentContext {
        ctx.task = Some(TaskBinding {
            estimate: None,
            task: task(),
            run_id: "r1".into(),
            attempt: 1,
            token: "tok".into(),
            worktree_branch: None,
            worktree_root: None,
            resumed_session: None,
            upstream: Vec::new(),
            knowledge: None,
            memory: None,
            required_steps: Vec::new(),
            agent_exits: Vec::new(),
            deliver: None,
            outbox: false,
            reply: None,
        });
        ctx.identity_token = None;
        ctx
    }

    fn worker() -> RoleDef {
        Roles::presets()
            .get(&crate::role::Role::worker())
            .unwrap()
            .clone()
    }

    fn foreman() -> RoleDef {
        Roles::presets()
            .get(&crate::role::Role::foreman())
            .unwrap()
            .clone()
    }

    fn triager() -> RoleDef {
        Roles::presets()
            .get(&crate::role::Role::triager())
            .unwrap()
            .clone()
    }

    fn custom(grants: &[Grant], reach: Reach) -> RoleDef {
        RoleDef {
            name: crate::role::Role::new("runner"),
            describe: "starts what is already on the board".into(),
            grants: grants.iter().copied().collect::<BTreeSet<_>>(),
            reach,
        }
    }

    #[test]
    fn a_worker_is_never_told_it_can_create_tasks() {
        let guide = base(Some(worker())).factory_guide();
        assert!(guide.contains("task.edit"));
        assert!(guide.contains("run.input"));
        assert!(
            !guide.contains("task.create"),
            "a worker cannot create tasks: {guide}"
        );
        assert!(!guide.contains("agent.start"));
    }

    #[test]
    fn a_worker_is_told_it_can_assess_and_decide_intake_items() {
        // What `task.edit` used to say for it, before `#172` gave intake its
        // own grants.
        let guide = base(Some(worker())).factory_guide();
        assert!(guide.contains("intake.assess"), "{guide}");
        assert!(guide.contains("intake.decide"), "{guide}");
        assert!(
            !guide.contains("intake.add"),
            "a worker never had task.create, so never intake.add: {guide}"
        );
        assert!(!guide.contains("intake.triage"), "{guide}");
    }

    #[test]
    fn a_foreman_is_told_it_can_create_edit_and_assign_tasks_in_its_scope() {
        let guide = base(Some(foreman())).factory_guide();
        for grant in [
            "task.create",
            "task.edit",
            "task.delete",
            "task.run",
            "task.cancel",
            "agent.start",
        ] {
            assert!(guide.contains(grant), "a foreman has {grant}: {guide}");
        }
        assert!(guide.contains("everything in your scope"));
        // Every grant but the one outward GitHub effect (`#171`) -- a scope's
        // day-to-day running is not the standing permission to post outside
        // Factory.
        assert!(!guide.contains("intake.publish"), "{guide}");
    }

    #[test]
    fn a_triager_is_told_the_intake_commands_and_never_to_create_or_edit_a_task() {
        let guide = base(Some(triager())).factory_guide();
        for grant in [
            "intake.add",
            "intake.info",
            "intake.triage",
            "intake.assess",
            "intake.decide",
        ] {
            assert!(guide.contains(grant), "a triager has {grant}: {guide}");
        }
        assert!(!guide.contains("task.create ->"), "{guide}");
        assert!(!guide.contains("task.edit ->"), "{guide}");
        assert!(
            !guide.contains("task.report ->"),
            "the triager coordinates; it never reports a run: {guide}"
        );
        assert!(!guide.contains("agent.start"), "{guide}");
        assert!(guide.contains("everything in your scope"));
        assert!(
            !guide.contains("intake.publish"),
            "coordinating triage is not publishing (#171): {guide}"
        );
    }

    #[test]
    fn a_role_holding_intake_publish_is_told_the_command_and_a_worker_is_not() {
        let guide = base(Some(custom(&[Grant::IntakePublish], Reach::Scope))).factory_guide();
        assert!(guide.contains("intake.publish -> "), "{guide}");
        assert!(guide.contains("factory intake publish"), "{guide}");
        let worker_guide = base(Some(worker())).factory_guide();
        assert!(!worker_guide.contains("intake.publish"), "{worker_guide}");
    }

    #[test]
    fn a_custom_role_gets_exactly_its_grants_and_nothing_the_grants_do_not_cover() {
        let guide = base(Some(custom(
            &[Grant::TaskRun, Grant::TaskCancel],
            Reach::Scope,
        )))
        .factory_guide();
        assert!(guide.contains("task.run"));
        assert!(guide.contains("task.cancel"));
        assert!(!guide.contains("task.create"));
        assert!(!guide.contains("task.edit"));
        assert!(!guide.contains("agent.input"));
    }

    #[test]
    fn a_subtree_role_is_told_it_reaches_below_its_scope_and_never_above() {
        // `#376`: the third reach, and the one sentence that says how far.
        let guide = base(Some(custom(&[Grant::TaskRun], Reach::Subtree))).factory_guide();
        assert!(
            guide.contains(
                "Its reach is everything in your scope and in every scope below it, \
                 and nothing above or beside it."
            ),
            "{guide}"
        );
        let scope_guide = base(Some(custom(&[Grant::TaskRun], Reach::Scope))).factory_guide();
        assert!(
            !scope_guide.contains("every scope below it"),
            "{scope_guide}"
        );
    }

    #[test]
    fn the_guide_for_agent_configure_names_what_this_cli_does_and_what_only_the_roster_does() {
        let guide = base(Some(custom(&[Grant::AgentConfigure], Reach::Scope))).factory_guide();
        assert!(guide.contains("agent max-sessions demo <name> <n> sets how many sessions"), "{guide}");
        assert!(guide.contains("agent configure demo --file <agent.yaml> adds a declaration; deleting one is the web UI's Roster"), "{guide}");
    }

    #[test]
    fn a_role_this_instance_no_longer_defines_claims_no_grants() {
        // `access.rs` refuses every grant when `Roles::get` finds nothing for
        // the role an agent is holding; the guide must not promise more than
        // that check would allow, so it says nothing under "your role also
        // lets you" rather than guessing.
        let guide = base(None).factory_guide();
        assert!(!guide.contains("Your role also lets you"));
        assert!(guide.contains("no longer defines"));
    }

    #[test]
    fn every_agent_is_told_it_can_search_the_knowledge_base_whatever_its_role() {
        // Searching is a read, open to every agent -- so it is named in the
        // reading sentence, not among the grants, and a role with no grants
        // at all (or one the instance no longer defines) still hears of it.
        for role in [Some(worker()), Some(custom(&[], Reach::Own)), None] {
            let guide = base(role).factory_guide();
            assert!(guide.contains("knowledge search <words>"), "{guide}");
            assert!(guide.contains("never prints a page's text"), "{guide}");
        }
    }

    #[test]
    fn every_agent_is_told_a_created_task_is_not_started_and_there_is_no_queue() {
        // `#124`: an agent that creates a task and expects the daemon to pick
        // it up once an agent is free waits forever. Whatever the role --
        // one that can only read may still be asked why a task never ran.
        for role in [Some(worker()), Some(custom(&[], Reach::Own)), None] {
            let guide = base(role).factory_guide();
            assert!(
                guide.contains("Creating a task does not start it"),
                "{guide}"
            );
            assert!(guide.contains("there is no queue"), "{guide}");
            assert!(guide.contains("`task run <id>`"), "{guide}");
        }
    }

    #[test]
    fn the_task_create_line_says_creating_is_not_dispatching() {
        let guide = base(Some(custom(&[Grant::TaskCreate], Reach::Scope))).factory_guide();
        let line = guide
            .lines()
            .find(|l| l.starts_with("- task.create"))
            .expect(&guide);
        assert!(
            line.contains("it is not dispatched until `task run <id>`"),
            "{line}"
        );
        assert!(line.contains("`task create --run`"), "{line}");
    }

    #[test]
    fn the_guide_names_the_frameworks_a_scope_with_policies_has() {
        let mut ctx = base(Some(worker()));
        ctx.policy_frameworks = vec!["cra".into(), "gdpr".into()];
        let guide = ctx.factory_guide();
        assert!(guide.contains("cra, gdpr"), "{guide}");
        assert!(guide.contains("policy status --scope demo"), "{guide}");
    }

    #[test]
    fn the_guide_says_nothing_about_policy_for_a_scope_with_none() {
        let guide = base(Some(worker())).factory_guide();
        assert!(
            !guide.contains("policy status"),
            "no policies apply, so nothing should point at the command: {guide}"
        );
    }

    #[test]
    fn the_guide_names_the_objective_and_key_result_a_goal_label_resolved_to() {
        let mut ctx = base(Some(worker()));
        ctx.goal = Some(GoalContext {
            objective_id: "ship-compliant".into(),
            objective_title: "Every product can ship CRA-compliant".into(),
            kr_id: "cra-open-zero".into(),
            kr_title: "No open CRA controls".into(),
        });
        let guide = ctx.factory_guide();
        assert!(
            guide.contains("Every product can ship CRA-compliant"),
            "{guide}"
        );
        assert!(guide.contains("No open CRA controls"), "{guide}");
        assert!(guide.contains("ship-compliant/cra-open-zero"), "{guide}");
    }

    #[test]
    fn the_guide_says_nothing_about_a_goal_when_the_task_carries_no_label() {
        let guide = base(Some(worker())).factory_guide();
        assert!(!guide.contains("This task serves objective"), "{guide}");
    }

    fn quality_context() -> Vec<QualityAttributeContext> {
        vec![
            QualityAttributeContext {
                attribute: "reliability.recoverability".into(),
                scenarios: vec![
                    QualityScenarioContext {
                        scenario: "daemon-restart".into(),
                        measure: Some("scrap_rate <= 0.05 within 7d".into()),
                        status: Some("not met".into()),
                    },
                    QualityScenarioContext {
                        scenario: "little-work-scrapped".into(),
                        measure: Some("scrap_rate <= 0.1".into()),
                        status: None,
                    },
                ],
            },
            QualityAttributeContext {
                attribute: "security.confidentiality".into(),
                scenarios: vec![QualityScenarioContext {
                    scenario: "agents-sandboxed".into(),
                    measure: None,
                    status: None,
                }],
            },
        ]
    }

    /// The quality block exactly, as a snapshot: the one place its wording
    /// is pinned, so a change to it is a change someone meant to make.
    #[test]
    fn the_guide_names_a_scopes_h_importance_quality_attributes_one_line_each() {
        let mut ctx = base(Some(worker()));
        ctx.quality = quality_context();
        let guide = ctx.factory_guide();
        let expected = "What \"good\" means in demo: these quality attributes are ranked H \
             importance here, each with how it is measured. They are a picture, not a gate -- \
             nothing is blocked on them -- but a change that makes one worse should say so. \
             /usr/local/bin/factory quality scope demo shows every scenario and its evidence.\n\
             - reliability.recoverability: daemon-restart: scrap_rate <= 0.05 within 7d [not met]; \
             little-work-scrapped: scrap_rate <= 0.1\n\
             - security.confidentiality: agents-sandboxed: no measure yet\n\n";
        assert!(guide.contains(expected), "{guide}");
    }

    #[test]
    fn the_quality_block_is_byte_stable_and_absent_when_nothing_is_ranked_h() {
        let mut ctx = base(Some(worker()));
        ctx.quality = quality_context();
        assert_eq!(ctx.factory_guide(), ctx.clone().factory_guide());
        let guide = base(Some(worker())).factory_guide();
        assert!(!guide.contains("quality"), "{guide}");
    }

    #[test]
    fn the_explicit_contract_names_the_socket_and_run_token_in_every_command() {
        let ctx = with_task(base(Some(worker())));
        let explicit = ctx.reporting_contract_explicit();
        let id = &ctx.task.as_ref().unwrap().task.id;
        let report = format!(
            "--socket /tmp/factory.sock --token tok task report {id} --run-token tok --status"
        );
        // All six report lines, and attach, carry both flags.
        assert_eq!(explicit.matches(&report).count(), 5, "{explicit}");
        assert!(
            explicit.contains(&format!(
                "--token tok task report {id} --run-token tok --message"
            )),
            "{explicit}"
        );
        assert!(
            explicit.contains(&format!("task attach --id {id} --run-token tok --kind")),
            "{explicit}"
        );
        assert!(explicit.contains("exactly as written"), "{explicit}");
        // The ordinary contract leaves all of it to the environment.
        let plain = ctx.reporting_contract();
        assert!(
            !plain.contains("--run-token")
                && !plain.contains("--socket")
                && !plain.contains("tok "),
            "{plain}"
        );
    }

    #[test]
    fn the_contract_says_how_to_go_on_after_an_answer() {
        let contract = with_task(base(Some(worker()))).reporting_contract();
        let (asks, after) = contract.split_once("- Need a human:").expect("how to ask");
        assert!(!asks.contains("Once answered"));
        let line = after.lines().nth(1).unwrap();
        assert!(line.starts_with("- Once answered:") && line.contains("--status running"), "{line}");
    }

    /// `#463`: the one place an agent learns that it can offer answers.
    #[test]
    fn the_contract_says_how_to_offer_answers_to_pick_from() {
        let contract = with_task(base(Some(worker()))).reporting_contract();
        for said in ["`--option \"<answer>\" --option \"<answer>\"`", "--multi [--min <n>] [--max <n>]", "up to 12"] {
            assert!(contract.contains(said), "{said}: {contract}");
        }
    }

    #[test]
    fn send_to_appears_only_for_a_node_with_agent_exits_and_names_rules_and_rounds() {
        let plain = with_task(base(Some(worker()))).reporting_contract();
        assert!(!plain.contains("--send-to"), "{plain}");

        let mut routed = with_task(base(Some(worker())));
        routed.task.as_mut().unwrap().agent_exits = vec![AgentExitContext {
            to: "implement".into(),
            rule: "concrete findings the implementer can fix alone".into(),
            max_rounds: Some(5),
            rounds_used: 2,
        }];
        let contract = routed.reporting_contract();
        assert!(
            contract.contains("--status done --send-to <node>"),
            "{contract}"
        );
        assert!(
            contract.contains(
                "implement: concrete findings the implementer can fix alone (2 used, 3 left of 5)"
            ),
            "{contract}"
        );
        assert!(
            contract.contains("Factory's to choose.\n- Gave up:"),
            "{contract}"
        );
    }

    #[test]
    fn a_message_from_a_channel_is_told_its_result_is_the_answer_and_how_to_ask_for_a_confirmation() {
        let plain = with_task(base(Some(worker()))).reporting_contract();
        assert!(!plain.contains("Answering:"), "{plain}");

        let mut message = with_task(base(Some(worker())));
        let binding = message.task.as_mut().unwrap();
        binding.deliver = Some("owner-telegram".into());
        binding.reply = Some("owner-telegram".into());
        let contract = message.reporting_contract();
        assert!(
            contract.contains("a message the owner sent through the channel owner-telegram")
                && contract.contains("`/schedule <task id> <cron> [timezone]`")
                && contract.contains("notify owner-telegram"),
            "{contract}"
        );
    }

    #[test]
    fn the_contract_says_the_estimate_and_asks_for_the_agents_own_where_it_is_the_tables() {
        let mut ctx = with_task(base(Some(worker())));
        assert!(!ctx.reporting_contract().contains("stimate"), "a run without one is asked nothing");

        let set = |ctx: &mut AgentContext, confirm| {
            let words = "usually 50 min to 3 h".to_string();
            ctx.task.as_mut().unwrap().estimate = Some(EstimateContext { words, confirm });
        };
        set(&mut ctx, false);
        let told = ctx.reporting_contract();
        assert!(told.contains("Estimate: usually 50 min to 3 h.") && told.contains("If you expect something else"), "{told}");
        assert!(told.contains("--status running --message"), "{told}");

        set(&mut ctx, true);
        let asked = ctx.reporting_contract();
        assert!(asked.contains("--status running --estimate <how long it will take, such as 40m> --message"), "{asked}");
        assert!(asked.contains("nobody has estimated this task") && asked.contains("usually 50 min to 3 h"), "{asked}");
    }

    #[test]
    fn a_result_for_the_outbox_is_told_its_classes_and_nothing_of_files() {
        let mut ctx = with_task(base(Some(worker())));
        let binding = ctx.task.as_mut().unwrap();
        (binding.deliver, binding.outbox) = (Some("owner".into()), true);
        let contract = ctx.reporting_contract();
        assert!(contract.contains("notify owner \"<text>\" --class update") && contract.contains("--class question"), "{contract}");
        assert!(!contract.contains("--file") && !contract.contains("urgent"), "{contract}");
    }

    #[test]
    fn notify_appears_only_for_a_task_the_owner_approved_delivery_for_and_names_that_channel() {
        let plain = with_task(base(Some(worker()))).reporting_contract();
        assert!(!plain.contains(" notify "), "{plain}");

        let mut approved = with_task(base(Some(worker())));
        approved.task.as_mut().unwrap().deliver = Some("owner-telegram".into());
        let contract = approved.reporting_contract();
        assert!(
            contract.contains("notify owner-telegram \"<text>\" [--file <path>]")
                && contract.contains("Only that channel, and no other external effect."),
            "{contract}"
        );
    }

    #[test]
    fn the_reporting_contract_names_task_suggest_with_no_grant_or_secret_mentioned() {
        let ctx = with_task(base(Some(worker())));
        let id = &ctx.task.as_ref().unwrap().task.id;
        let contract = ctx.reporting_contract();
        assert!(
            contract.contains(&format!("task suggest {id} --kind capability|docs|spec|process|entity|other")),
            "{contract}"
        );
        assert!(contract.contains("Never put a secret in it"), "{contract}");
        assert!(contract.contains("Not a substitute for reporting blocked"), "{contract}");

        // A standing agent (no task) has no `{id}` to suggest against, so
        // the contract -- which is empty for one anyway -- names nothing.
        let standing = base(Some(worker())).reporting_contract();
        assert!(standing.is_empty());
    }

    #[test]
    fn the_guide_explains_task_suggest_and_says_filing_one_is_not_fixing_it() {
        let guide = with_task(base(Some(worker()))).factory_guide();
        assert!(guide.contains("task suggest"), "{guide}");
        assert!(guide.contains("needs no grant"), "{guide}");
        assert!(guide.contains("Never put a secret in it"), "{guide}");
        assert!(
            guide.contains("not a substitute for reporting blocked when you genuinely cannot continue"),
            "{guide}"
        );
        assert!(
            guide.contains("not yours to act on"),
            "a worker is told suggesting is not fixing it itself: {guide}"
        );

        // A standing agent (no task) is never told to suggest against a
        // task id it does not have.
        let standing = base(Some(worker())).factory_guide();
        assert!(!standing.contains("task suggest"), "{standing}");
    }

    #[test]
    fn shell_word_quotes_only_what_needs_it() {
        assert_eq!(shell_word("/tmp/factory.sock"), "/tmp/factory.sock");
        assert_eq!(shell_word("/Users/a b/f.sock"), "'/Users/a b/f.sock'");
        assert_eq!(shell_word("/it's"), "'/it'\\''s'");
    }

    #[test]
    fn the_guide_never_repeats_the_reporting_contract() {
        let ctx = with_task(base(Some(worker())));
        let guide = ctx.factory_guide();
        let contract = ctx.reporting_contract();
        assert!(!contract.is_empty());
        // The reporting contract's own distinctive phrasing must appear only
        // in the contract, not duplicated into the guide.
        assert!(!guide.contains("<what you are doing>"));
        assert!(!guide.contains("Gave up:"));
        assert!(
            guide.contains("task prompt"),
            "it points at the contract instead: {guide}"
        );
    }

    #[test]
    fn a_standing_agent_holding_task_report_gets_a_generic_form_since_it_has_no_task_prompt() {
        let guide = base(Some(worker())).factory_guide();
        assert!(
            !guide.contains("task prompt"),
            "there is no task prompt to point at: {guide}"
        );
        assert!(guide.contains("task.report"));
        assert!(guide.contains("factory task report"));
    }

    #[test]
    fn who_you_are_differs_for_a_standing_agent_and_a_task_run() {
        let standing = base(Some(worker())).factory_guide();
        assert!(standing.contains("a standing agent"));
        assert!(standing.contains("sit quiet and wait"));

        let running = with_task(base(Some(worker()))).factory_guide();
        assert!(running.contains("working task t1"));
        assert!(!running.contains("a standing agent"));
    }

    #[test]
    fn a_decomposition_child_is_told_the_single_writer_handoff_contract() {
        let mut ctx = with_task(base(Some(worker())));
        let task = &mut ctx.task.as_mut().unwrap().task;
        task.parent_task_id = Some("parent".into());
        task.workflow_origin = Some(WorkflowOrigin {
            workflow_id: "workflow".into(),
            workflow_run_id: "run".into(),
            node_id: "child".into(),
            workspace: Some(WorkflowWorkspace {
                base_ref: "factory/issue-180".into(),
            }),
        });

        let guide = ctx.factory_guide();
        assert!(
            guide.contains("based on the integration branch `factory/issue-180`"),
            "{guide}"
        );
        assert!(guide.contains("Commit every intended change"), "{guide}");
        assert!(
            guide.contains("Do not push it or open a pull request"),
            "{guide}"
        );
        assert!(guide.contains("one pull request to main"), "{guide}");
    }

    #[test]
    fn the_guide_never_names_a_harness_or_herdr() {
        // Adapter-neutral: every harness injects the same text.
        let guide = with_task(base(Some(foreman())))
            .factory_guide()
            .to_lowercase();
        for phrase in ["herdr", "claude", "codex", "opencode"] {
            assert!(
                !guide.contains(phrase),
                "{phrase} should not appear: {guide}"
            );
        }
        let words: BTreeSet<&str> = guide
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        assert!(
            !words.contains("pi"),
            "pi should not appear as its own word: {guide}"
        );
    }

    #[test]
    fn guide_paths_are_named_per_task_for_a_run_and_per_identity_for_a_standing_agent() {
        let standing = base(None);
        assert_eq!(
            standing.guide_path(),
            PathBuf::from("/tmp/factory-guides/agent-demo-watcher.md")
        );

        let running = with_task(base(None));
        assert_eq!(
            running.guide_path(),
            PathBuf::from("/tmp/factory-guides/run-t1.md")
        );
    }

    #[test]
    fn a_task_runs_guide_path_agrees_with_the_free_function_a_caller_with_no_context_would_use() {
        // `close_session`, ending a run well after the `AgentContext` that
        // launched it is gone, has only a task id and the guides directory
        // to work with. It must land on exactly the path `guide_path` built,
        // or it deletes nothing and a run leaks a file. Delegation to
        // `run_guide_path`, pinned here, is what keeps that true by
        // construction rather than by two format strings staying in sync.
        let running = with_task(base(None));
        assert_eq!(
            running.guide_path(),
            run_guide_path(&PathBuf::from("/tmp/factory-guides"), "t1")
        );
    }

    // -- upstream outputs -----------------------------------------------

    /// A fresh, real directory every call. `base()`'s guides_dir is a fixed
    /// path shared by every test in this module that doesn't touch the
    /// filesystem; a test that actually writes and reads a file back needs
    /// one of its own, or it races another test using the very same path.
    fn fresh_guides_dir() -> PathBuf {
        std::env::temp_dir().join(format!("factory-core-agent-test-{}", uuid::Uuid::new_v4()))
    }

    fn upstream(entries: Vec<UpstreamOutput>) -> AgentContext {
        let mut ctx = with_task(base(None));
        ctx.guides_dir = fresh_guides_dir();
        ctx.task.as_mut().unwrap().upstream = entries;
        ctx
    }

    fn one_output() -> UpstreamOutput {
        UpstreamOutput {
            node_id: "a".into(),
            task_id: "ta".into(),
            title: "build it".into(),
            result: Some("ok".into()),
        }
    }

    #[test]
    fn a_task_with_no_upstream_gets_no_file_and_no_path() {
        let ctx = with_task(base(None));
        assert_eq!(ctx.upstream_path(), None);
        assert_eq!(ctx.write_upstream_file().unwrap(), None);
        assert!(!ctx.guides_dir.exists(), "nothing at all was written");
    }

    #[test]
    fn a_standing_agent_has_no_upstream_path_either() {
        // No task at all means no binding to read `upstream` off of.
        let ctx = base(None);
        assert_eq!(ctx.upstream_path(), None);
        assert_eq!(ctx.write_upstream_file().unwrap(), None);
    }

    #[test]
    fn a_task_with_upstream_writes_a_json_file_named_by_task_id() {
        let ctx = upstream(vec![one_output()]);
        let expected = upstream_output_path(&ctx.guides_dir, "t1");
        assert_eq!(ctx.upstream_path(), Some(expected.clone()));
        let path = ctx
            .write_upstream_file()
            .unwrap()
            .expect("something to write");
        assert_eq!(path, expected);
        let written: Vec<UpstreamOutput> =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].node_id, "a");
        assert_eq!(written[0].result.as_deref(), Some("ok"));
        std::fs::remove_dir_all(&ctx.guides_dir).ok();
    }

    #[test]
    fn writing_the_upstream_file_twice_is_harmless() {
        // `launch_spec` and `prompt` each call this independently rather than
        // relying on one having already run; the second write must not fail
        // or change the outcome.
        let ctx = upstream(vec![one_output()]);
        let first = ctx.write_upstream_file().unwrap().unwrap();
        let second = ctx.write_upstream_file().unwrap().unwrap();
        assert_eq!(first, second);
        std::fs::remove_dir_all(&ctx.guides_dir).ok();
    }

    // -- the shell agent's generated script ------------------------------

    fn with_fresh_guides_dir() -> AgentContext {
        let mut ctx = with_task(base(None));
        ctx.guides_dir = fresh_guides_dir();
        ctx
    }

    #[test]
    fn a_standing_agent_has_no_shell_script_path() {
        let ctx = base(None);
        assert_eq!(ctx.shell_script_path(), None);
        assert!(ctx.write_shell_script("echo hi").is_err());
    }

    #[test]
    fn a_shell_script_is_named_by_run_id_not_task_id() {
        let ctx = with_fresh_guides_dir();
        let expected = run_shell_script_path(&ctx.guides_dir, "r1");
        assert_eq!(ctx.shell_script_path(), Some(expected.clone()));
        let path = ctx.write_shell_script("echo hi").unwrap();
        assert_eq!(path, expected);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "echo hi");
        std::fs::remove_dir_all(&ctx.guides_dir).ok();
    }

    #[test]
    fn two_runs_of_the_same_task_get_two_different_script_files() {
        // The whole point of keying by run id: a retry must never collide
        // with -- or have its script deleted by a late cleanup of -- an
        // earlier attempt's file.
        let mut first = with_fresh_guides_dir();
        first.guides_dir = fresh_guides_dir();
        let mut second = first.clone();
        second.task.as_mut().unwrap().run_id = "r2".into();

        let first_path = first.write_shell_script("attempt one").unwrap();
        let second_path = second.write_shell_script("attempt two").unwrap();
        assert_ne!(first_path, second_path);
        assert_eq!(std::fs::read_to_string(&first_path).unwrap(), "attempt one");
        assert_eq!(
            std::fs::read_to_string(&second_path).unwrap(),
            "attempt two"
        );
        std::fs::remove_dir_all(&first.guides_dir).ok();
    }

    #[test]
    fn truncate_tail_keeps_the_end_and_marks_the_cut() {
        let long = "a".repeat(100);
        let kept = truncate_tail(&long, 80);
        assert!(
            kept.len() <= 80,
            "never longer than the cap: {} bytes",
            kept.len()
        );
        assert!(
            kept.ends_with('a'),
            "the tail, not the head, survives: {kept}"
        );
        assert!(kept.contains("truncated"), "the cut is marked: {kept}");
    }

    #[test]
    fn truncate_tail_never_exceeds_the_cap_even_when_the_marker_alone_would_not_fit() {
        // Neither real caller asks for anything near this small, but the
        // invariant -- never longer than `max_bytes` -- has to hold even
        // when the marker text itself does not fit in the budget.
        let long = "a".repeat(100);
        let kept = truncate_tail(&long, 10);
        assert!(
            kept.len() <= 10,
            "never longer than the cap: {} bytes",
            kept.len()
        );
    }

    #[test]
    fn truncate_tail_is_a_no_op_under_the_cap() {
        let short = "hello";
        assert_eq!(truncate_tail(short, 40), std::borrow::Cow::Borrowed(short));
    }

    #[test]
    fn truncate_tail_never_splits_a_multibyte_character() {
        let s = "é".repeat(30); // each 'é' is 2 bytes in UTF-8
                                // The byte budget alone lands mid-character; slicing there would
                                // have panicked outright if the boundary walk were missing.
        let kept = truncate_tail(&s, 60);
        assert!(
            kept.ends_with('é'),
            "the kept tail is whole characters, not a stray byte: {kept:?}"
        );
    }

    #[test]
    fn truncate_tail_is_idempotent() {
        // The marker is budgeted inside the cap rather than added on top of
        // it, precisely so a second pass (the defensive one in a harness
        // prompt's rendering, after the first at dispatch) is a no-op rather
        // than stacking a second marker in front of an ever-shorter tail.
        let long = "the quick brown fox jumps over the lazy dog ".repeat(50);
        let once = truncate_tail(&long, 200).into_owned();
        let twice = truncate_tail(&once, 200);
        assert_eq!(once, twice.into_owned());
    }
}
