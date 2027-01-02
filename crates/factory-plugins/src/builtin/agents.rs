//! The agents that ship in the box. Each one is the same shape -- a harness the
//! runtime knows by name, plus the words that carry a task into it.

use async_trait::async_trait;
use factory_core::adapter::agent::{
    memory_section, truncate_tail, Agent, AgentContext, LaunchKind, LaunchSpec, LiveConversation, Transcript,
    ResumeSpec, UpstreamOutput, UPSTREAM_RESULT_BYTE_CAP,
};
use std::path::{Path, PathBuf};
use factory_core::adapter::KnowledgeHints;
use factory_core::direct::TrackWork;
use factory_core::error::{FactoryError, Result};
use factory_core::harness::{HealthProbe, ModelSource, OwnLimit, OwnLimits};
use factory_core::openshell::SANDBOX_USAGE_FILE;

/// An interactive coding agent the runtime can start by name.
pub struct HarnessAgent {
    name: String,
    /// The name the runtime knows this harness by, which need not be ours:
    /// Factory calls it `claude-code`, herdr calls it `claude`.
    harness: String,
    description: String,
    args: Vec<String>,
}

impl HarnessAgent {
    pub fn new(
        name: impl Into<String>,
        harness: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            harness: harness.into(),
            description: description.into(),
            args: Vec::new(),
        }
    }

    pub fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }

    pub fn pi() -> Self {
        Self::new("pi", "pi", "the pi harness")
    }

    pub fn claude_code() -> Self {
        Self::new("claude-code", "claude", "Claude Code")
    }

    pub fn codex() -> Self {
        Self::new("codex", "codex", "OpenAI Codex CLI")
    }

    pub fn opencode() -> Self {
        Self::new("opencode", "opencode", "opencode")
    }
}

impl HarnessAgent {
    /// Where the harness keeps its own files: what its variable names, else
    /// its folder in the home directory.
    fn home(&self) -> Option<PathBuf> {
        let (var, dir) = match self.harness.as_str() {
            "claude" => ("CLAUDE_CONFIG_DIR", ".claude"),
            "codex" => ("CODEX_HOME", ".codex"),
            "pi" => ("", ".pi"),
            _ => return None,
        };
        (!var.is_empty())
            .then(|| std::env::var_os(var))
            .flatten()
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(dir)))
    }
}

#[async_trait]
impl Agent for HarnessAgent {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> String {
        self.description.clone()
    }

    async fn launch_spec(&self, ctx: &AgentContext) -> Result<LaunchSpec> {
        let mut args = self.args.clone();
        let mut env = ctx.env();

        // Every harness gets the guide to Factory itself, through whichever
        // mechanism its own CLI offers for extending the system prompt --
        // never the task prompt, so a standing agent (which never sees one)
        // gets it too. A path is preferred over inline text wherever the
        // harness accepts one: `herdr agent start … -- <args>` types this
        // into a pane's shell, and a bare path has no newline in it to worry
        // about surviving that intact.
        match self.harness.as_str() {
            "claude" => {
                env.insert("DISABLE_AUTOUPDATER".to_string(), "1".to_string());
                let path = ctx.write_guide_file()?;
                args.push("--append-system-prompt-file".into());
                args.push(path.display().to_string());
                // The turn-end hooks, so a turn that ends without a report
                // is known the moment it happens rather than at the run's
                // timeout -- see `claude_turn_end_settings`. A path, never
                // inline JSON, for the same reason as the guide above.
                // A standing agent's own work has hooks of its own.
                if let Some(settings) = claude_turn_end_settings(ctx).or_else(|| claude_own_work_settings(ctx)) {
                    let path = ctx.write_hook_settings(&settings)?;
                    args.push("--settings".into());
                    args.push(path.display().to_string());
                }
            }
            "pi" => {
                env.insert("PI_SKIP_VERSION_CHECK".to_string(), "1".to_string());
                // pi's own flag reads a path's contents when given one.
                let path = ctx.write_guide_file()?;
                args.push("--append-system-prompt".into());
                args.push(path.display().to_string());
            }
            // codex's `developer_instructions` config key takes the text
            // itself, not a path, and its own CLI otherwise offers nothing
            // else that would carry a system prompt in -- verified live: a
            // one-line value works, but herdr's own `agent start` refuses a
            // multi-paragraph argument outright ("agent arguments cannot be
            // encoded safely for the target shell") rather than mistype it.
            // So codex takes the documented fallback instead: `prompt()`
            // puts the guide above the task for a task run, and a standing
            // codex agent -- which never gets a `prompt()` call -- is told in
            // that one line which file to read (#476).
            "codex" => {
                args.push("-c".into());
                args.push("check_for_update_on_startup=false".into());
                if ctx.task.is_none() {
                    ctx.write_token_file()?;
                    let path = ctx.write_guide_file_explicit()?;
                    args.push("-c".into());
                    args.push(format!(
                        "developer_instructions=Before your first answer read {} and follow it for this whole session. \
                         It says what Factory is here and how to record your own work.",
                        path.display()
                    ));
                }
            }
            "opencode" => {
                env.insert(
                    "OPENCODE_DISABLE_AUTOUPDATE".to_string(),
                    "true".to_string(),
                );
                // Merged as a local config layer alongside a person's own
                // `opencode.json` -- its `instructions` array gains an entry
                // rather than losing whatever was already there.
                let path = ctx.write_guide_file()?;
                let content = serde_json::json!({ "instructions": [path.display().to_string()] });
                env.insert("OPENCODE_CONFIG_CONTENT".to_string(), content.to_string());
            }
            // A harness this build does not recognise gets no guide rather
            // than a guess at a flag that might not exist.
            _ => {}
        }

        Ok(LaunchSpec {
            kind: LaunchKind::Named(self.harness.clone()),
            args,
            env,
            agent_kind: None,
        })
    }

    /// Each of these gets the guide into a standing session's own context.
    fn tracks_own_work(&self) -> bool {
        matches!(self.harness.as_str(), "claude" | "codex" | "pi" | "opencode")
    }

    /// `<harness> --version`: the one flag every harness this build ships
    /// answers without starting a session, a model call, or an update. And
    /// for codex, the programs it starts from its own folder, by the same
    /// names `scripts/repair-harness` has for them.
    fn health_probe(&self) -> Option<HealthProbe> {
        let probe = HealthProbe::version(self.harness.clone());
        Some(match Path::new(&self.harness).file_name().and_then(|name| name.to_str()) {
            Some("codex") => probe.with_companions(&["codex-code-mode-host", "codex-exec-server"]),
            _ => probe,
        })
    }

    /// Claude Code has no listing, only aliases that follow its newest
    /// models; the others print theirs without a model call.
    fn model_source(&self) -> ModelSource {
        let listed = |args: &[&str], read| ModelSource::Command {
            command: std::iter::once(self.harness.as_str()).chain(args.iter().copied()).map(String::from).collect(),
            read,
        };
        match self.harness.as_str() {
            "claude" => ModelSource::Named(&["fable", "opus", "sonnet", "haiku"]),
            "codex" => listed(&["debug", "models"], codex_models),
            "pi" => listed(&["--list-models"], pi_models),
            "opencode" => listed(&["models"], opencode_models),
            _ => ModelSource::Unknown,
        }
    }

    fn own_limits(&self, declared: &[String]) -> OwnLimits {
        let args: Vec<&str> = self.args.iter().chain(declared).map(String::as_str).collect();
        match self.harness.as_str() {
            "claude" => claude_limits(&args),
            "codex" => codex_limits(&args),
            "pi" => pi_limits(&args),
            _ => OwnLimits::default(),
        }
    }

    /// Recorded identities only; never an interactive picker or "latest".
    fn resume_spec(&self, session_id: &str) -> Option<ResumeSpec> {
        let session_id = match self.harness.as_str() {
            "pi" => pi_session_id(session_id),
            _ => session_id,
        };
        if session_id.is_empty() || session_id.starts_with('-') || session_id.chars().any(char::is_control) {
            return None;
        }
        match self.harness.as_str() {
            "claude" => Some(ResumeSpec { args: vec!["--resume".into(), session_id.into()] }),
            // A subcommand, not a flag -- `Engine::dispatch` prepends this
            // ahead of everything else `launch_spec` and the scope's own
            // declared args add, which is what keeps it first.
            "codex" => Some(ResumeSpec { args: vec!["resume".into(), session_id.into()] }),
            "pi" => Some(ResumeSpec { args: vec!["--session".into(), session_id.into()] }),
            _ => None,
        }
    }

    /// Claude Code writes `<config>/sessions/<pid>.json` for every process it
    /// runs, and its `sessionId` is the conversation that process is in --
    /// the config directory being `CLAUDE_CONFIG_DIR`, else `~/.claude`.
    /// codex holds `<home>/thread-writer-locks/<thread>.lock` open for the
    /// thread it writes -- `<home>` being `CODEX_HOME`, else `~/.codex` --
    /// read from the files the process has open. pi and OpenCode keep no
    /// record by process.
    fn live_conversation(&self, pid: u32) -> Option<LiveConversation> {
        let found = match self.harness.as_str() {
            "claude" => claude_conversation_of(&self.home()?, pid),
            "codex" => codex_conversation_of(&self.home()?, &open_files(pid)?),
            _ => None,
        }?;
        let (LiveConversation::In(id) | LiveConversation::Empty(id)) = &found;
        self.resume_spec(id).is_some().then_some(found)
    }

    /// OpenCode keeps its conversations in a database of its own.
    fn transcript(&self, conversation: &str) -> Option<Transcript> {
        super::chat::transcript(&self.harness, &self.home()?, conversation)
    }

    async fn prompt(&self, ctx: &AgentContext) -> Result<String> {
        let binding = ctx.binding()?;
        let task = &binding.task;
        // `#178`: a resumed run's prompt is the short continue note the
        // triage asked for, not the task replayed in full -- the harness's
        // own resumed conversation already has the original instructions,
        // any upstream output and knowledge hints in it from the run this
        // one picked up from.
        if let Some(session_id) = &binding.resumed_session {
            let mut prompt = String::new();
            if self.harness == "codex" {
                prompt.push_str(&ctx.factory_guide());
                prompt.push_str("\n\n---\n\n");
            }
            prompt.push_str(&format!(
                "Factory is continuing this task (\"{title}\", {id}): the previous run ended, \
                 and this session ({session_id}) picks the \
                 same conversation back up in the same working directory. You are the same \
                 agent -- carry on from where you left off rather than starting over.\n\
                 \n\
                 ---\n\
                 {contract}",
                title = task.title,
                id = task.id,
                contract = if self.harness == "codex" {
                    ctx.reporting_contract_explicit()
                } else {
                    ctx.reporting_contract()
                },
            ));
            if !binding.upstream.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&upstream_section(&binding.upstream));
            }
            // Unlike the knowledge hints, memory is read again for every run:
            // the run being resumed may itself have changed it (`#339`).
            if let Some(memory) = &binding.memory {
                prompt.push_str("\n\n");
                prompt.push_str(&memory_section(memory));
            }
            return Ok(prompt);
        }
        let instructions = if task.instructions.trim().is_empty() {
            "(no further detail was given -- work from the title)"
        } else {
            task.instructions.trim()
        };
        let mut prompt = String::new();
        // codex has no system-prompt mechanism this build could get working
        // (see `launch_spec`), so it takes the fallback: the guide goes above
        // the task here instead, and never in both places for the same run.
        if self.harness == "codex" {
            prompt.push_str(&ctx.factory_guide());
            prompt.push_str("\n\n---\n\n");
        }
        prompt.push_str(&format!(
            "You have been given a task by Factory.\n\
             \n\
             Task: {title}\n\
             Task id: {id}\n\
             Working directory: {cwd}\n",
            title = task.title,
            id = task.id,
            cwd = ctx.cwd.display(),
        ));
        // A fresh worktree holds only what git tracks -- an agent that reaches
        // for something ignored or never committed needs to hear that here,
        // not discover it as an unexplained failure partway through.
        // `#379`: a scope inside a larger repository works in its own
        // directory of a worktree of the whole repository, and a commit made
        // from there must not leave behind what it changed outside it.
        let nested = binding.worktree_root.as_deref().and_then(|root| {
            ctx.cwd.strip_prefix(root).ok().filter(|prefix| !prefix.as_os_str().is_empty()).map(|prefix| (root, prefix))
        });
        match (&binding.worktree_branch, nested) {
            (Some(branch), Some((root, prefix))) => prompt.push_str(&format!(
                "This directory is {prefix} inside a git worktree of the whole repository, \
                 rooted at {root}, on branch {branch}. Commit your work as you go, and \
                 include any changes outside this directory too (for example \
                 `git -C {root} add -A`) -- a person decides what happens to the branch \
                 afterward, so nothing here merges, rebases, or pushes it for you. \
                 Anything the repository's git ignores or never tracked -- .env, \
                 node_modules, target, and the like -- is not present.\n",
                prefix = prefix.display(),
                root = root.display(),
            )),
            (Some(branch), None) => prompt.push_str(&format!(
                "This directory is a git worktree of the scope, on branch {branch}. \
                 Commit your work here as you go -- a person decides what happens to \
                 the branch afterward, so nothing here merges, rebases, or pushes it \
                 for you. Anything the scope's git ignores or never tracked -- .env, \
                 node_modules, target, and the like -- is not present.\n"
            )),
            (None, _) => {}
        }
        // Direct parents only, never a transitive ancestor -- see the
        // README's Workflows section. This is task content (what upstream
        // steps produced), not an instruction about Factory itself, so it
        // lives here rather than in `factory_guide`/`reporting_contract`.
        if !binding.upstream.is_empty() {
            prompt.push('\n');
            prompt.push_str(&upstream_section(&binding.upstream));
        }
        // Task content too: which pages of the company's knowledge base
        // this task's own words matched, searched once at dispatch. Paths
        // and reasons, never page text -- the agent opens what it needs.
        if let Some(hints) = &binding.knowledge {
            prompt.push('\n');
            prompt.push_str(&knowledge_section(hints));
        }
        // Task content as well: what this scope keeps between runs (`#339`),
        // read from its files at dispatch. The commands that change it are in
        // the contract, with the rest.
        if let Some(memory) = &binding.memory {
            prompt.push('\n');
            prompt.push_str(&memory_section(memory));
        }
        prompt.push_str(&format!(
            "\n{instructions}\n\
             \n\
             ---\n\
             {contract}",
            instructions = instructions,
            // `#147`: codex runs commands in a shared host that keeps some
            // earlier session's environment, so its contract carries the
            // socket and run token as flags rather than trusting FACTORY_*.
            contract = if self.harness == "codex" {
                ctx.reporting_contract_explicit()
            } else {
                ctx.reporting_contract()
            },
        ));
        Ok(prompt)
    }
}

/// `codex debug models`: its catalogue as JSON, less what it hides from its
/// own picker.
fn codex_models(printed: &str) -> Vec<String> {
    let catalogue: serde_json::Value = serde_json::from_str(printed).unwrap_or_default();
    let models = catalogue["models"].as_array().map(Vec::as_slice).unwrap_or_default();
    models
        .iter()
        .filter(|model| model["visibility"] != "hide")
        .filter_map(|model| model["slug"].as_str().map(String::from))
        .collect()
}

/// `pi --list-models`: a table whose first two columns are the provider and
/// the model, under one header line. `provider/model` names both at once.
fn pi_models(printed: &str) -> Vec<String> {
    printed
        .lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            Some((columns.next()?, columns.next()?))
        })
        .skip_while(|row| *row != ("provider", "model"))
        .skip(1)
        .map(|(provider, model)| format!("{provider}/{model}"))
        .collect()
}

/// `opencode models`: one `provider/model` a line.
fn opencode_models(printed: &str) -> Vec<String> {
    printed.lines().map(str::trim).filter(|line| line.contains('/') && !line.contains(' ')).map(String::from).collect()
}

/// The tools a Claude Code task run may not use: each stops the turn to wait
/// for a person at the terminal. See `claude_turn_end_settings`.
const CLAUDE_TASK_RUN_DENIED: [&str; 2] = ["AskUserQuestion", "EnterPlanMode"];

/// Claude Code settings that make the harness itself say when a task run's
/// turn ends: its `Stop` hook for a turn that finished, `StopFailure` for one
/// an API error cut short. herdr only guesses a `claude` pane's state from the
/// screen, which `AGENTS.md` does not let the daemon act on; this is the
/// harness speaking, which it does. `None` for a standing agent, which has no
/// run to end.
///
/// Both hooks are `async`: Claude Code neither waits for them nor reads their
/// exit code or output, so a slow or absent daemon can never stall or alter a
/// turn. The command identifies the run by task id alone and takes the token
/// from `FACTORY_TASK_TOKEN`, which a hook inherits from the session -- the
/// secret stays out of the file. Claude Code merges these with the hooks in
/// the worktree's own `.claude/settings.json` rather than replacing them.
///
/// The same file denies a task run the two tools that stop and wait for a
/// person at the terminal -- `AskUserQuestion` and `EnterPlanMode` -- the way
/// the OpenShell image already does. Nobody is at a task run's terminal: a
/// question has to go through `factory task report --status blocked`, where
/// the Inbox, an answer and a resume can find it, or the run sits `running`
/// on a prompt nobody sees until its timeout. A permission deny merges with
/// the session's other settings like a hook does.
///
/// Inside an OpenShell sandbox it also sets the status line, whose command is
/// the one documented place Claude Code hands out its session's running cost.
/// Factory's keeps that in a file in the sandbox and shows nothing; see
/// the session observer. On the host a person's own status line is left
/// alone: the runtime observes the session from outside there.
fn claude_turn_end_settings(ctx: &AgentContext) -> Option<String> {
    let binding = ctx.task.as_ref()?;
    let bin = shell_quote_always(&ctx.factory_bin.display().to_string());
    let id = shell_quote_always(&binding.task.id);
    let hook = |event: &str| {
        serde_json::json!([{
            "hooks": [{
                "type": "command",
                "command": format!("{bin} task turn-ended {id} --event {event}"),
                "async": true,
            }]
        }])
    };
    let mut settings = serde_json::json!({
        "hooks": {
            "Stop": hook("stop"),
            "StopFailure": hook("stop-failure"),
        },
        "permissions": {
            "deny": CLAUDE_TASK_RUN_DENIED,
        }
    });
    if ctx.callback_url.is_some() {
        // A resumed conversation brings its earlier cost along.
        let resumed = if binding.resumed_session.is_some() {
            " --resumed"
        } else {
            ""
        };
        settings["statusLine"] = serde_json::json!({
            "type": "command",
            "command": format!("{bin} task usage-line --out {SANDBOX_USAGE_FILE}{resumed}"),
        });
    }
    Some(serde_json::to_string_pretty(&settings).unwrap_or_default())
}

/// Claude Code settings for a standing agent whose own work is tracked (#476):
/// the harness says when a turn begins, uses a tool and ends. The daemon learns
/// from that when a question was answered, and its reply to a tool call is what
/// reminds an agent that has worked for a while with no open task. The hooks
/// hand over nothing of what was said: the command ignores everything in the
/// payload but whether a helper agent made the call.
///
/// They are waited for, so that they arrive in order; the command gives up
/// after two seconds and never fails, so a missing daemon costs a turn no more.
fn claude_own_work_settings(ctx: &AgentContext) -> Option<String> {
    ctx.own_work.filter(|own| ctx.task.is_none() && own.track != TrackWork::Off)?;
    let bin = shell_quote_always(&ctx.factory_bin.display().to_string());
    let hook = |event: &str| {
        serde_json::json!([{
            "hooks": [{
                "type": "command",
                "command": format!("{bin} work turn --event {event}"),
                "timeout": 5,
            }]
        }])
    };
    let settings = serde_json::json!({
        "hooks": {
            "UserPromptSubmit": hook("prompt"),
            "PostToolUse": hook("tool"),
            "Stop": hook("stop"),
        }
    });
    Some(serde_json::to_string_pretty(&settings).unwrap_or_default())
}

/// The section a harness agent's prompt gets when this task followed others
/// in a workflow -- each direct parent named by its title and node/task id,
/// with the result it finished with (or a plain admission that it reported
/// none). Truncated again here, defensively: `Engine::dispatch` already caps
/// each result when it computes `upstream`, but this is what actually bounds
/// what reaches a prompt, so it does not simply trust that the value in hand
/// was already capped by whoever set it.
fn upstream_section(upstream: &[UpstreamOutput]) -> String {
    let mut out = String::from("Output from the workflow steps this task follows:\n\n");
    for parent in upstream {
        out.push_str(&format!(
            "- {title} (node {node_id}, task {task_id}):\n",
            title = parent.title,
            node_id = parent.node_id,
            task_id = parent.task_id,
        ));
        match parent.result.as_deref().map(str::trim) {
            Some(result) if !result.is_empty() => {
                out.push_str(&truncate_tail(result, UPSTREAM_RESULT_BYTE_CAP));
                out.push('\n');
            }
            _ => out.push_str("(no result reported)\n"),
        }
        out.push('\n');
    }
    out
}

/// The section a harness agent's prompt gets when its task asked for
/// knowledge hints and something matched.
fn knowledge_section(hints: &KnowledgeHints) -> String {
    let mut out = String::from(
        "Pages in the company knowledge base that matched this task. They are \
         not included here -- open the ones that look useful before you start:\n\n",
    );
    for hit in &hints.hits {
        out.push_str(&format!("- {} -- {} ({})\n", hints.path_of(hit), hit.title, hit.why));
    }
    out
}

/// The last value `args` give one of `flags`, written `--flag value` or
/// `--flag=value`. The last one is the one a harness takes.
fn last_value<'a>(args: &[&'a str], flags: &[&str]) -> Option<&'a str> {
    let mut found = None;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        if flags.contains(&arg) {
            found = args.next();
        } else if let Some((flag, value)) = arg.split_once('=') {
            if flags.contains(&flag) {
                found = Some(value);
            }
        }
    }
    found
}

/// The program's own word for what it was given, so that nothing else an
/// argument says gets any further.
fn word(value: &str, words: &[&'static str]) -> OwnLimit {
    words.iter().find(|word| **word == value).map(|word| OwnLimit::Mode(*word)).unwrap_or_default()
}

/// Whether any of `flags` stands in `args`, with a value or without.
fn given(args: &[&str], flags: &[&str]) -> bool {
    args.iter().any(|arg| flags.contains(&arg.split('=').next().unwrap_or(arg)))
}

const TOOL_LIST: OwnLimit = OwnLimit::Mode("tool list");

/// Claude Code's permission mode is over its tools, and its file tools are
/// some of them. So is a list of the tools it gets, which holds without a mode
/// too; what that leaves of the files depends on the list.
fn claude_limits(args: &[&str]) -> OwnLimits {
    let mode = last_value(args, &["--permission-mode"]);
    let listed = given(args, &["--disallowedTools", "--disallowed-tools"])
        || last_value(args, &["--tools"]).is_some_and(|tools| tools != "default");
    if args.contains(&"--dangerously-skip-permissions") || mode == Some("bypassPermissions") {
        return match listed {
            true => OwnLimits { files: OwnLimit::NotSaid, tools: TOOL_LIST },
            false => OwnLimits { files: OwnLimit::Off, tools: OwnLimit::Off },
        };
    }
    let limit = mode.map(|mode| word(mode, &["acceptEdits", "auto", "default", "dontAsk", "manual", "plan"])).unwrap_or_default();
    OwnLimits { files: limit, tools: if listed && limit == OwnLimit::NotSaid { TOOL_LIST } else { limit } }
}

/// codex has two: a sandbox its commands run in, and whether it asks before
/// one. Without the question the sandbox is what limits a command.
fn codex_limits(args: &[&str]) -> OwnLimits {
    if ["--dangerously-bypass-approvals-and-sandbox", "--yolo"].iter().any(|flag| args.contains(flag)) {
        return OwnLimits { files: OwnLimit::Off, tools: OwnLimit::Off };
    }
    // `-c key=value` sets the same two.
    let set = |key: &str| {
        args.windows(2)
            .filter(|pair| ["-c", "--config"].contains(&pair[0]))
            .filter_map(|pair| pair[1].split_once('='))
            .filter(|(name, _)| name.trim() == key)
            .map(|(_, value)| value.trim().trim_matches('"'))
            .last()
    };
    let files = match last_value(args, &["-s", "--sandbox"]).or_else(|| set("sandbox_mode")) {
        Some("danger-full-access") => OwnLimit::Off,
        Some(mode) => word(mode, &["read-only", "workspace-write"]),
        None if ["--approve-for-me", "--full-auto"].iter().any(|flag| args.contains(flag)) => OwnLimit::Mode("workspace-write"),
        None => OwnLimit::NotSaid,
    };
    let tools = match last_value(args, &["-a", "--ask-for-approval"]).or_else(|| set("approval_policy")) {
        Some("never") => files,
        Some(policy) => word(policy, &["on-request", "on-failure", "untrusted"]),
        None => OwnLimit::NotSaid,
    };
    OwnLimits { files, tools }
}

/// pi asks nobody. All it can be given is a list of its tools, and one of
/// `+names` only adds to them.
fn pi_limits(args: &[&str]) -> OwnLimits {
    let fewer = given(args, &["--exclude-tools", "-xt", "--no-tools", "-nt", "--no-builtin-tools", "-nbt"])
        || last_value(args, &["--tools", "-t"]).is_some_and(|tools| tools.split(',').any(|tool| !tool.trim().starts_with('+')));
    let tools = if fewer { TOOL_LIST } else { OwnLimit::Off };
    OwnLimits { files: if fewer { OwnLimit::NotSaid } else { OwnLimit::Off }, tools }
}

/// Not an AI agent at all: runs the task's instructions as a shell command and
/// reports the outcome itself. It exists so the dispatch path -- scope, launch,
/// prompt, callback, event -- can be exercised end to end without spending a
/// model call, and as the smallest possible example of the seam.
pub struct ShellAgent;

#[async_trait]
impl Agent for ShellAgent {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> String {
        "runs the instructions as a shell command and reports the exit status and stdout".into()
    }

    fn uses_model(&self) -> bool {
        false
    }

    /// A command is run as it stands.
    fn own_limits(&self, _: &[String]) -> OwnLimits {
        OwnLimits { files: OwnLimit::Off, tools: OwnLimit::Off }
    }

    async fn launch_spec(&self, ctx: &AgentContext) -> Result<LaunchSpec> {
        // Nothing to start: the session's own shell is the agent. The upstream
        // file, if this task has one, is written here so it exists as soon as
        // the session comes up -- `prompt` writes it too (see its own
        // comment), so neither call depends on running before the other.
        let mut env = ctx.env();
        if let Some(path) = ctx.write_upstream_file()? {
            env.insert("FACTORY_UPSTREAM_FILE".into(), path.display().to_string());
        }
        if let Some(path) = ctx.write_knowledge_file()? {
            env.insert("FACTORY_KNOWLEDGE_FILE".into(), path.display().to_string());
        }
        if let Some(path) = ctx.write_memory_file()? {
            env.insert("FACTORY_MEMORY_FILE".into(), path.display().to_string());
        }
        Ok(LaunchSpec {
            kind: LaunchKind::Command(Vec::new()),
            args: Vec::new(),
            env,
            agent_kind: None,
        })
    }

    async fn prompt(&self, ctx: &AgentContext) -> Result<String> {
        let binding = ctx.binding()?;
        let bin = ctx.factory_bin.display().to_string();
        let id = &binding.task.id;
        let command = binding.task.instructions.trim();
        let command = if command.is_empty() { "true" } else { command };

        // A downstream node reads its parents' outputs from a file rather
        // than having them spliced into the script below -- quotes, `$`,
        // backticks and newlines in a parent's stdout would otherwise have
        // to survive being embedded in the text that reports *this* task.
        // The path is daemon-generated -- guides_dir joined with a task id
        // -- so it never contains a quote or a newline in practice, but this
        // runs in the daemon process, where a stray one is skipped rather
        // than asserted into a panic (a plugin -- and this is one of the
        // built-in ones -- must never take the daemon down with it).
        let export_upstream = ctx
            .write_upstream_file()?
            .and_then(|path| shell_single_quote(&path.display().to_string()))
            .map(|quoted| format!("export FACTORY_UPSTREAM_FILE={quoted}\n"))
            .unwrap_or_default();
        // The knowledge hints, the same way and for the same reason: a JSON
        // file of `{vault, hits}` a command can read, never spliced in.
        let export_knowledge = ctx
            .write_knowledge_file()?
            .and_then(|path| shell_single_quote(&path.display().to_string()))
            .map(|quoted| format!("export FACTORY_KNOWLEDGE_FILE={quoted}\n"))
            .unwrap_or_default();
        // And the scope's memory and skills (`#339`): `{facts, profile,
        // skills}` as JSON, the same way again.
        let export_memory = ctx
            .write_memory_file()?
            .and_then(|path| shell_single_quote(&path.display().to_string()))
            .map(|quoted| format!("export FACTORY_MEMORY_FILE={quoted}\n"))
            .unwrap_or_default();

        // Everything the report needs -- the running/done/failed calls, the
        // stdout capture, and cleanup -- lives in a script file rather than
        // in the line typed into the pane. A pty's line discipline in
        // canonical mode caps how much it buffers before a newline (1024
        // bytes, MAX_CANON, on both Linux and macOS) and silently drops
        // anything past that with no error anywhere: a real workflow run
        // hung exactly this way against an earlier, inline draft of this
        // feature, cut off mid-line at byte 1023. Writing the wrapper to a
        // file instead means the typed line is just `. '<path>'`, whose
        // length never depends on the command's own, and the instructions
        // go into the file verbatim, so a multi-line instruction now works
        // too (the `( … )` subshell below spans lines exactly as well as it
        // spans one, which is what makes that safe). The instructions sit on
        // lines of their own inside it, never beside the closing `)`: a
        // trailing `# comment` would otherwise swallow the `)`, and a heredoc
        // terminator would never match, and either one leaves a script that
        // does not parse and a run that never reports.
        //
        // `echo $? > "$_factory_rc"` runs before the pipe to `tee` can
        // replace `$?` with `tee`'s own status, which is what makes the
        // captured code the command's rather than the pipe's. `mktemp`
        // takes an explicit template because the BSD `mktemp` on macOS
        // (unlike GNU's) refuses a bare invocation. No `PIPESTATUS`/
        // `pipestatus` and no process substitution: the script has to run
        // in both bash and zsh, the same as the old one-liner did.
        //
        // The first line inside the `{` drops the exit hooks the pane's zsh
        // was started with, for the subshells only. A pane closing under a
        // running script -- its own `done`, a cancel, a timeout -- sends HUP,
        // and a subshell of an interactive zsh answers that by running those
        // hooks. One caught inside `printf` or `echo` never came back from
        // its hook's own output and stayed behind as an idle zsh. macOS
        // registers such a hook (/etc/zshrc_Apple_Terminal), and so may the
        // owner's .zshrc. Two `unset`s rather than an assignment, so that
        // bash, which has no such hooks, reads the line as well.
        let bin_quoted = shell_quote_always(&bin);
        let script = format!(
            "# Generated by Factory's shell agent for run {run_id}; sourced\n\
             # into the pane's own shell (see ShellAgent::prompt), not run as\n\
             # a subprocess, so it behaves exactly as if typed there.\n\
             _factory_bin={bin_quoted}\n\
             _factory_id={id}\n\
             _factory_out=$(mktemp \"${{TMPDIR:-/tmp}}/factory-out-XXXXXX\")\n\
             _factory_rc=$(mktemp \"${{TMPDIR:-/tmp}}/factory-rc-XXXXXX\")\n\
             \"$_factory_bin\" task report \"$_factory_id\" --status running --message 'shell agent started' >/dev/null\n\
             {{ unset zshexit_functions; unset -f zshexit 2>/dev/null; (\n\
             {export_upstream}{export_knowledge}{export_memory}{command}\n\
             ); echo $? > \"$_factory_rc\"; }} | tee \"$_factory_out\"\n\
             _factory_code=$(cat \"$_factory_rc\")\n\
             if [ \"$_factory_code\" = 0 ]; then\n\
             \"$_factory_bin\" task report \"$_factory_id\" --status done --result 'command exited 0' --result-file \"$_factory_out\"\n\
             else\n\
             \"$_factory_bin\" task report \"$_factory_id\" --status failed --result \"command exited $_factory_code\" --error \"command exited $_factory_code\" --result-file \"$_factory_out\"\n\
             fi\n\
             rm -f \"$_factory_out\" \"$_factory_rc\"\n",
            run_id = binding.run_id,
        );
        let path = ctx.write_shell_script(&script)?;

        // The path is daemon-generated (guides_dir, a fixed "shell-" prefix,
        // a run id, ".sh") and could only ever approach this by way of an
        // absurdly deep instance root; the check exists so that stays true
        // by construction rather than by assumption.
        const MAX_TYPED_LINE_BYTES: usize = 1000;
        let line = format!(". {}", shell_quote_always(&path.display().to_string()));
        if line.len() > MAX_TYPED_LINE_BYTES {
            return Err(FactoryError::BadRequest(format!(
                "the shell agent's script path is {} bytes, too long to type into a pane safely: {}",
                line.len(),
                path.display(),
            )));
        }
        Ok(line)
    }
}

/// Escape `s` for embedding inside single quotes in shell text, with no
/// fallback: used for the shell agent's own generated paths (its script
/// path in the typed line, its binary path inside the script), where there
/// is nothing sensible to skip to -- an unquoted or unescaped path there
/// breaks every report call outright, not just the one feature riding along.
fn shell_quote_always(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Escape `s` for embedding inside single quotes in the shell script above,
/// for the one case where skipping is the better fallback: the upstream
/// file's `export` line is optional, so a path that somehow held a newline
/// (which cannot be escaped inside a single quoted word) is left un-exported
/// rather than breaking the script.
fn shell_single_quote(s: &str) -> Option<String> {
    if s.contains('\n') {
        return None;
    }
    Some(format!("'{}'", s.replace('\'', r"'\''")))
}

/// The id pi opens a session by, from the name one was recorded under. The
/// runtime names a pi session by its file, `<timestamp>_<id>.jsonl` without
/// the ending, and `pi --session` finds that under no id. The timestamp is
/// always `2026-12-29T23-29-53-006Z`; a name that does not start with one is
/// the id already, whatever underscores are in it. What pi reads as a path is
/// left as one.
fn pi_session_id(recorded: &str) -> &str {
    const STAMP: &[u8] = b"0000-00-00T00-00-00-000Z";
    if recorded.contains(['/', '\\']) || recorded.ends_with(".jsonl") {
        return recorded;
    }
    let Some((stamp, id)) = recorded.split_once('_') else { return recorded };
    let is_stamp = stamp.len() == STAMP.len()
        && stamp.bytes().zip(STAMP).all(|(b, form)| if *form == b'0' { b.is_ascii_digit() } else { b == *form });
    if is_stamp {
        id
    } else {
        recorded
    }
}

/// The `sessionId` in Claude Code's `<config>/sessions/<pid>.json`, when that
/// file is there and says it is this process's: a record left by an earlier
/// process that happened to have the same pid names another `pid`. Claude Code
/// writes a conversation's transcript, `<config>/projects/<folder>/<id>.jsonl`,
/// once something is said in it, and refuses to resume one without. A config
/// with no `projects` folder to look in says nothing about that.
fn claude_conversation_of(config: &Path, pid: u32) -> Option<LiveConversation> {
    let text = std::fs::read_to_string(config.join("sessions").join(format!("{pid}.json"))).ok()?;
    let record: serde_json::Value = serde_json::from_str(&text).ok()?;
    if record.get("pid").and_then(serde_json::Value::as_u64).is_some_and(|p| p != u64::from(pid)) {
        return None;
    }
    let id = record.get("sessionId").and_then(serde_json::Value::as_str)?.to_string();
    let transcript = format!("{id}.jsonl");
    let unsaid = std::fs::read_dir(config.join("projects"))
        .is_ok_and(|mut projects| !projects.any(|project| project.is_ok_and(|p| p.path().join(&transcript).exists())));
    Some(if unsaid { LiveConversation::Empty(id) } else { LiveConversation::In(id) })
}

/// The thread a codex process writes, named by the one
/// `<home>/thread-writer-locks/<thread>.lock` among the files it has open --
/// a process holding several (a sub-agent's as well) does not say which is
/// its own. codex writes a thread's rollout,
/// `<home>/sessions/YYYY/MM/DD/rollout-<time>-<thread>.jsonl`, at its first
/// turn: a thread with no rollout there or in `archived_sessions` is one
/// nothing has been said in. A home with no `sessions` folder to look in
/// says nothing either way.
fn codex_conversation_of(home: &Path, open: &[PathBuf]) -> Option<LiveConversation> {
    let locks = std::fs::canonicalize(home.join("thread-writer-locks")).ok()?;
    let mut threads: Vec<&str> = open
        .iter()
        .filter(|path| path.parent() == Some(locks.as_path()))
        .filter_map(|path| path.file_name()?.to_str()?.strip_suffix(".lock"))
        .filter(|thread| !thread.starts_with('.'))
        .collect();
    threads.sort_unstable();
    threads.dedup();
    let [thread] = threads[..] else { return None };
    let suffix = format!("-{thread}.jsonl");
    let written = holds_rollout(&home.join("sessions"), &suffix, 3)?
        || holds_rollout(&home.join("archived_sessions"), &suffix, 3).unwrap_or(false);
    let thread = thread.to_string();
    Some(if written { LiveConversation::In(thread) } else { LiveConversation::Empty(thread) })
}

/// Whether `dir`, or a folder in it up to `depth` levels down, holds a
/// `rollout-…<suffix>` file. `None` when `dir` itself cannot be read.
fn holds_rollout(dir: &Path, suffix: &str, depth: u8) -> Option<bool> {
    let entries = std::fs::read_dir(dir).ok()?;
    Some(entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            depth > 0 && holds_rollout(&path, suffix, depth - 1).unwrap_or(false)
        } else {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(suffix))
        }
    }))
}

/// The files a process has open, as the system names them: `/proc/<pid>/fd`
/// on Linux, `lsof` elsewhere, given five seconds to answer.
#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    let entries = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?;
    Some(entries.flatten().filter_map(|entry| std::fs::read_link(entry.path()).ok()).collect())
}

#[cfg(not(target_os = "linux"))]
fn open_files(pid: u32) -> Option<Vec<PathBuf>> {
    use std::io::Read;
    use std::time::{Duration, Instant};
    let mut child = std::process::Command::new("lsof")
        .args(["-w", "-n", "-P", "-F", "n", "-a", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        stdout.read_to_string(&mut out).map(|_| out)
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = reader.join().ok()?.ok()?;
    Some(out.lines().filter_map(|line| line.strip_prefix('n')).map(PathBuf::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::adapter::agent::{OwnWork, TaskBinding};
    use factory_core::task::{Task, TaskStatus};
    use std::path::PathBuf;

    /// What `agent` limits by itself, with `args` declared for it.
    fn own_limits(agent: HarnessAgent, args: &str) -> (OwnLimit, OwnLimit) {
        let args: Vec<String> = args.split_whitespace().map(String::from).collect();
        let limits = agent.own_limits(&args);
        (limits.files, limits.tools)
    }

    #[test]
    fn own_limits_are_the_programs_words_for_the_mode_its_arguments_name() {
        use OwnLimit::{Mode, NotSaid, Off};
        let claude = |args| own_limits(HarnessAgent::claude_code(), args);
        assert_eq!(claude("--model opus"), (NotSaid, NotSaid), "its own settings decide");
        assert_eq!(claude("--permission-mode plan --model opus"), (Mode("plan"), Mode("plan")));
        assert_eq!(claude("--permission-mode=plan --permission-mode auto"), (Mode("auto"), Mode("auto")), "the last one holds");
        assert_eq!(claude("--permission-mode bypassPermissions"), (Off, Off));
        assert_eq!(claude("--permission-mode auto --dangerously-skip-permissions"), (Off, Off));
        assert_eq!(claude("--dangerously-skip-permissions --tools Read"), (NotSaid, Mode("tool list")));
        assert_eq!(claude("--dangerously-skip-permissions --disallowed-tools=Bash"), (NotSaid, Mode("tool list")));
        assert_eq!(claude("--dangerously-skip-permissions --tools default"), (Off, Off), "the default set is every tool");
        assert_eq!(claude("--tools Read --permission-mode plan"), (Mode("plan"), Mode("plan")));

        let codex = |args| own_limits(HarnessAgent::codex(), args);
        assert_eq!(codex("--model x"), (NotSaid, NotSaid));
        assert_eq!(codex("-s workspace-write -a on-request"), (Mode("workspace-write"), Mode("on-request")));
        assert_eq!(codex("--sandbox read-only -a never"), (Mode("read-only"), Mode("read-only")), "nobody is asked, and the sandbox still holds");
        assert_eq!(codex("--sandbox=danger-full-access --ask-for-approval never"), (Off, Off));
        assert_eq!(codex("-c sandbox_mode=\"read-only\" -c approval_policy=never"), (Mode("read-only"), Mode("read-only")));
        assert_eq!(codex("--yolo -s read-only"), (Off, Off));
        assert_eq!(codex("-a never"), (NotSaid, NotSaid), "which sandbox is not said");

        let pi = |args| own_limits(HarnessAgent::pi(), args);
        assert_eq!(pi("--model x"), (Off, Off));
        assert_eq!(pi("--tools read,grep"), (NotSaid, Mode("tool list")));
        assert_eq!(pi("--tools +codemode"), (Off, Off), "one more than it has anyway");
        assert_eq!(pi("-xt bash"), (NotSaid, Mode("tool list")));
        assert_eq!(own_limits(HarnessAgent::opencode(), ""), (NotSaid, NotSaid));
        assert_eq!(own_limits(HarnessAgent::claude_code().with_args(vec!["--permission-mode".into(), "plan".into()]), ""), (Mode("plan"), Mode("plan")));
    }

    #[test]
    fn own_limits_never_hand_on_a_word_the_program_does_not_have() {
        for args in ["--permission-mode hunter2", "--permission-mode", "--permission-mode="] {
            assert_eq!(own_limits(HarnessAgent::claude_code(), args), (OwnLimit::NotSaid, OwnLimit::NotSaid), "{args}");
        }
        assert_eq!(own_limits(HarnessAgent::codex(), "-s hunter2 -a hunter2"), (OwnLimit::NotSaid, OwnLimit::NotSaid));
    }

    #[test]
    fn each_harness_listing_is_read_as_what_its_model_flag_takes() {
        let codex = r#"{"models":[{"slug":"gpt-6-sol","visibility":"list"},{"slug":"gpt-reserve","visibility":"hide"}]}"#;
        assert_eq!(codex_models(codex), ["gpt-6-sol"]);
        assert!(codex_models("error: unknown command").is_empty());
        let pi = "a notice first\nprovider  model  context  max-out  thinking  images\n\
                  ionos     Qwen/Qwen3.8-27B  262.1K  32.8K  yes  no\nopenai-codex  gpt-6-sol  272K  128K  yes  yes\n";
        assert_eq!(pi_models(pi), ["ionos/Qwen/Qwen3.8-27B", "openai-codex/gpt-6-sol"]);
        assert!(pi_models("No models available").is_empty());
        assert_eq!(opencode_models("opencode/big-pickle\nsplash/muse-30b\n\nsome notice\n"), ["opencode/big-pickle", "splash/muse-30b"]);
        let listing = |harness: &str| HarnessAgent::new("x", harness, "test").model_source();
        assert!(matches!(listing("codex"), ModelSource::Command { command, .. } if command == ["codex", "debug", "models"]));
        assert!(matches!(listing("claude"), ModelSource::Named(names) if names.contains(&"opus")));
        assert!(matches!(listing("mystery"), ModelSource::Unknown));
    }

    #[test]
    fn codex_alone_is_probed_with_the_programs_it_starts_beside_itself() {
        let companions = |harness: &str| HarnessAgent::new("x", harness, "test").health_probe().unwrap().companions;
        let codex = ["codex-code-mode-host", "codex-exec-server"];
        assert_eq!(companions("codex"), codex);
        assert_eq!(companions("/opt/homebrew/bin/codex"), codex, "a path is the same harness");
        for harness in ["claude", "pi", "opencode"] {
            assert!(companions(harness).is_empty(), "{harness} starts nothing beside itself");
        }
        // What `repair-harness codex` checks and signs for: a companion only
        // one of the two knows is held without a repair, or repaired unseen.
        let script = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/repair-harness")).unwrap();
        assert!(script.contains(&format!("companions=\"{}\"", codex.join(" "))), "the script's own list differs");
    }

    #[test]
    fn a_pi_conversation_named_by_its_file_is_resumed_by_its_id() {
        const STAMP: &str = "2026-12-29T23-29-53-006Z";
        const UUID: &str = "01a2c423-896e-7148-be9f-bfcf15999012";
        let resumed = |harness: &str, recorded: &str| {
            HarnessAgent::new("x", harness, "test")
                .resume_spec(recorded)
                .map(|spec| spec.args)
        };
        let session = |id: &str| Some(vec!["--session".to_string(), id.to_string()]);

        assert_eq!(resumed("pi", &format!("{STAMP}_{UUID}")), session(UUID));
        assert_eq!(
            resumed("pi", &format!("{STAMP}_nightly_books")),
            session("nightly_books")
        );
        // The file's own timestamp only, never a part of the id after it.
        assert_eq!(
            resumed("pi", &format!("{STAMP}_{STAMP}_b")),
            session(&format!("{STAMP}_b"))
        );

        // An id that is one already, whatever underscores or dates are in it.
        for id in [
            UUID,
            "nightly_books",
            "2026-12-29_books",
            "2026-12-29T23-29-53Z_books",
            STAMP,
        ] {
            assert_eq!(resumed("pi", id), session(id));
        }

        // A path stays the path it is.
        for path in [
            format!("/sessions/{STAMP}_{UUID}.jsonl"),
            format!("{STAMP}_{UUID}.jsonl"),
        ] {
            assert_eq!(resumed("pi", &path), session(&path));
        }

        // What is left has to be an id still.
        for name in [format!("{STAMP}_"), format!("{STAMP}_--fork")] {
            assert_eq!(resumed("pi", &name), None);
        }

        // Another harness's id is never read as a pi file name.
        let name = format!("{STAMP}_{UUID}");
        assert_eq!(
            resumed("claude", &name),
            Some(vec!["--resume".to_string(), name.clone()])
        );
    }

    #[test]
    fn resume_specs_use_only_recorded_identities() {
        for (harness, prefix) in [("claude", "--resume"), ("codex", "resume"), ("pi", "--session")] {
            let agent = HarnessAgent::new(harness, harness, "test");
            assert_eq!(agent.resume_spec("recorded-id").unwrap().args, vec![prefix, "recorded-id"]);
            for invalid in ["", "--latest", "bad\nidentity"] {
                assert!(agent.resume_spec(invalid).is_none());
            }
        }
        let agent = HarnessAgent::new("opencode", "opencode", "test");
        assert!(agent.resume_spec("recorded-id").is_none());
    }

    #[test]
    fn a_claude_process_names_its_conversation_by_its_own_pid_record_only() {
        let config = std::env::temp_dir().join(format!("factory-claude-sessions-{}", uuid::Uuid::new_v4()));
        let sessions = config.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(
            sessions.join("4242.json"),
            r#"{"pid":4242,"sessionId":"59edd824-a565-46f8-a94a-b0555ddc645b","cwd":"/x","kind":"interactive"}"#,
        )
        .unwrap();
        // A record a recycled pid left behind names a different process.
        std::fs::write(sessions.join("7.json"), r#"{"pid":8,"sessionId":"someone-else"}"#).unwrap();
        std::fs::write(sessions.join("9.json"), "not json").unwrap();
        let id = "59edd824-a565-46f8-a94a-b0555ddc645b".to_string();
        assert_eq!(claude_conversation_of(&config, 4242), Some(LiveConversation::In(id.clone())), "no projects to look in");
        assert_eq!(claude_conversation_of(&config, 7), None);
        assert_eq!(claude_conversation_of(&config, 9), None);
        assert_eq!(claude_conversation_of(&config, 1), None, "no record at all");
        // Its transcript is there once something was said, whichever folder.
        let project = config.join("projects/-x");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("another.jsonl"), "{}\n").unwrap();
        assert_eq!(claude_conversation_of(&config, 4242), Some(LiveConversation::Empty(id.clone())));
        std::fs::write(project.join(format!("{id}.jsonl")), "{}\n").unwrap();
        assert_eq!(claude_conversation_of(&config, 4242), Some(LiveConversation::In(id)));
        // pi and OpenCode keep none; they say so rather than guess.
        for harness in ["pi", "opencode"] {
            assert_eq!(HarnessAgent::new(harness, harness, "test").live_conversation(4242), None);
        }
        std::fs::remove_dir_all(config).ok();
    }

    #[test]
    fn a_codex_process_names_the_thread_whose_writer_lock_it_holds_and_whether_anything_was_said_in_it() {
        let root = std::env::temp_dir().join(format!("factory-codex-home-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("thread-writer-locks")).unwrap();
        std::fs::create_dir_all(root.join("sessions/2026/10/30")).unwrap();
        // What lsof names: the real path, which a temp dir on macOS is not.
        let home = std::fs::canonicalize(&root).unwrap();
        let lock = |thread: &str| home.join("thread-writer-locks").join(format!("{thread}.lock"));
        let spoken = "01a18d71-bf32-7211-acd8-c839e211cff5";
        let silent = "01a18d99-debd-7291-ab5f-6d4ee91faaa4";
        std::fs::write(home.join(format!("sessions/2026/10/30/rollout-2026-10-30T16-33-24-{spoken}.jsonl")), "{}\n").unwrap();
        let other = [home.join("logs_2.sqlite"), home.join("thread-writer-locks/.coordination.lock")];

        let open = |locks: &[&str]| -> Vec<PathBuf> { other.iter().cloned().chain(locks.iter().map(|t| lock(t))).collect() };
        assert_eq!(codex_conversation_of(&root, &open(&[spoken])), Some(LiveConversation::In(spoken.into())));
        assert_eq!(codex_conversation_of(&root, &open(&[silent])), Some(LiveConversation::Empty(silent.into())));
        // Two threads in one process: which is its own is not said.
        assert_eq!(codex_conversation_of(&root, &open(&[spoken, silent])), None);
        assert_eq!(codex_conversation_of(&root, &open(&[])), None, "no thread at all");
        // A lock of the same name somewhere else is not codex's.
        assert_eq!(codex_conversation_of(&root, &[root.join("elsewhere").join(format!("{silent}.lock"))]), None);

        // An archived rollout is still something said.
        std::fs::create_dir_all(home.join("archived_sessions")).unwrap();
        std::fs::write(home.join(format!("archived_sessions/rollout-2026-10-30T17-17-13-{silent}.jsonl")), "{}\n").unwrap();
        assert_eq!(codex_conversation_of(&root, &open(&[silent])), Some(LiveConversation::In(silent.into())));

        // With no sessions folder to look in, an empty thread is not assumed.
        std::fs::remove_dir_all(home.join("sessions")).unwrap();
        std::fs::remove_dir_all(home.join("archived_sessions")).unwrap();
        assert_eq!(codex_conversation_of(&root, &open(&[silent])), None);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn open_files_names_a_file_this_process_holds() {
        let path = std::env::temp_dir().join(format!("factory-open-files-{}", uuid::Uuid::new_v4()));
        let held = std::fs::File::create(&path).unwrap();
        let real = std::fs::canonicalize(&path).unwrap();
        let open = open_files(std::process::id()).expect("the system names this process's files");
        assert!(open.contains(&real), "{real:?} not in {open:?}");
        drop(held);
        std::fs::remove_file(path).ok();
    }

    fn sample_task() -> Task {
        let now = chrono::Utc::now();
        Task {
            estimate_origin: None,
            after: None,
            after_condition: None,
            id: "t1".into(),
            title: "fix the flaky test".into(),
            instructions: "make it stop flaking".into(),
            scope: "demo".into(),
            agent: "claude-code".into(),
            runtime: "herdr".into(),
            status: TaskStatus::Dispatching,
            schedule: None,
            estimate_seconds: None,
            estimate: None,
            result: None,
            routed_to: None,
            error: None,
            runs: 1,
            ack_timeout_seconds: None,
            timeout_seconds: None,
            blocked_timeout_seconds: None,
            labels: Default::default(),
            created_at: now,
            updated_at: now,
            last_run_at: None,
            next_run_at: None,
            worktree: true,
            knowledge_hints: false,
            workflow_origin: None,
            parent_task_id: None,
            decomposition_part: None,
            depends_on: Vec::new(),
            bench_origin: None,
            retry: None,
            pending_retry: None,
            schedule_paused: false,
            category: None,
            intake: None,
            failure: None,
            closure: None,
            slot_wait: None,
            deliver: None,
            direct: None,
            created_from: None,
        }
    }

    /// A fresh, real directory every call, so tests that write a guide file
    /// never race each other or a previous run's leftovers.
    fn fresh_guides_dir() -> PathBuf {
        std::env::temp_dir().join(format!("factory-builtin-agents-test-{}", uuid::Uuid::new_v4()))
    }

    fn ctx(worktree_branch: Option<String>) -> AgentContext {
        AgentContext {
            scope: "demo".into(),
            agent_name: "claude-code".into(),
            cwd: PathBuf::from("/tmp/somewhere"),
            factory_bin: PathBuf::from("/usr/local/bin/factory"),
            socket: PathBuf::from("/tmp/factory.sock"),
            callback_url: None,
            guides_dir: fresh_guides_dir(),
            task: Some(TaskBinding {
                estimate: None,
                task: (&sample_task()).try_into().unwrap(),
                run_id: "r1".into(),
                attempt: 1,
                token: "tok".into(),
                worktree_branch,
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
            }),
            identity_token: None,
            role: None,
            policy_frameworks: Vec::new(),
            goal: None,
            quality: Vec::new(),
            own_work: None,
        }
    }

    fn ctx_with_upstream(upstream: Vec<UpstreamOutput>) -> AgentContext {
        let mut context = ctx(None);
        context.task.as_mut().unwrap().upstream = upstream;
        context
    }

    #[tokio::test]
    async fn a_run_in_its_own_worktree_is_told_the_branch_and_told_to_commit() {
        let agent = HarnessAgent::claude_code();
        let prompt = agent
            .prompt(&ctx(Some("factory/t1-fix-the-flaky-test".into())))
            .await
            .unwrap();
        assert!(
            prompt.contains("factory/t1-fix-the-flaky-test"),
            "the branch name should be right there in the prompt: {prompt}"
        );
        assert!(prompt.contains("git worktree"), "and said plainly what this directory is");
        assert!(prompt.contains("Commit your work"), "and that committing is expected");
    }

    /// `#379`: a scope inside a larger repository works in its own directory
    /// of a worktree of the whole repository. The prompt names both, and that
    /// a commit has to take what changed outside the directory too.
    #[tokio::test]
    async fn a_nested_scope_is_told_where_it_sits_in_the_worktree_and_to_commit_from_the_root() {
        let agent = HarnessAgent::claude_code();
        let mut nested = ctx(Some("factory/t1-fix-the-flaky-test".into()));
        nested.cwd = PathBuf::from("/tmp/worktrees/r1/company/finance");
        nested.task.as_mut().unwrap().worktree_root = Some(PathBuf::from("/tmp/worktrees/r1"));
        let prompt = agent.prompt(&nested).await.unwrap();
        assert!(prompt.contains("Working directory: /tmp/worktrees/r1/company/finance\n"), "{prompt}");
        assert!(
            prompt.contains(
                "This directory is company/finance inside a git worktree of the whole repository, \
                 rooted at /tmp/worktrees/r1, on branch factory/t1-fix-the-flaky-test."
            ),
            "{prompt}"
        );
        assert!(prompt.contains("git -C /tmp/worktrees/r1 add -A"), "{prompt}");
        assert!(!prompt.contains("a git worktree of the scope"), "{prompt}");

        // The same run without a root -- a scope that is its own repository -- reads exactly as before.
        let own = agent.prompt(&ctx(Some("factory/t1-fix-the-flaky-test".into()))).await.unwrap();
        assert!(own.contains(
            "This directory is a git worktree of the scope, on branch factory/t1-fix-the-flaky-test. \
             Commit your work here as you go"
        ), "{own}");
        assert!(!own.contains("whole repository"), "{own}");
    }

    #[tokio::test]
    async fn a_run_in_the_scope_itself_hears_nothing_about_worktrees() {
        let agent = HarnessAgent::claude_code();
        let prompt = agent.prompt(&ctx(None)).await.unwrap();
        assert!(!prompt.contains("worktree"), "nothing to say when there is not one: {prompt}");
        assert!(!prompt.contains("Commit your work"));
    }

    #[tokio::test]
    async fn the_ordinary_prompt_is_unchanged_by_the_worktree_branch_alone() {
        // Pins the refactor from one `format!` into a `format!` plus
        // conditional `push_str`: without a worktree, the words a person saw
        // before this feature existed must be exactly the words they see now.
        let agent = HarnessAgent::claude_code();
        let prompt = agent.prompt(&ctx(None)).await.unwrap();
        assert_eq!(
            prompt,
            format!(
                "You have been given a task by Factory.\n\
                 \n\
                 Task: fix the flaky test\n\
                 Task id: t1\n\
                 Working directory: /tmp/somewhere\n\
                 \n\
                 make it stop flaking\n\
                 \n\
                 ---\n\
                 {contract}",
                contract = ctx(None).reporting_contract(),
            )
        );
    }

    // -- upstream outputs, in the prompt for a harness agent -----------------

    #[tokio::test]
    async fn only_codex_gets_the_socket_and_run_token_written_into_its_contract() {
        // `#147`: codex's commands run where FACTORY_* may be another run's.
        let codex = HarnessAgent::codex().prompt(&ctx(None)).await.unwrap();
        assert!(codex.contains(&ctx(None).reporting_contract_explicit()), "{codex}");
        assert!(codex.contains("--run-token"), "{codex}");
        for agent in [HarnessAgent::claude_code(), HarnessAgent::opencode()] {
            let prompt = agent.prompt(&ctx(None)).await.unwrap();
            assert!(prompt.contains(&ctx(None).reporting_contract()), "{prompt}");
            assert!(!prompt.contains("--run-token"), "{prompt}");
        }
    }

    #[tokio::test]
    async fn a_root_nodes_prompt_is_unchanged_by_this_feature() {
        // Same guarantee as `the_ordinary_prompt_is_unchanged_by_the_worktree_branch_alone`,
        // for the other thing that can now be added to a task's prompt: with
        // nothing upstream, byte for byte, this must read exactly as it did
        // before `upstream` existed.
        let agent = HarnessAgent::claude_code();
        let prompt = agent.prompt(&ctx_with_upstream(Vec::new())).await.unwrap();
        assert!(!prompt.contains("Output from the workflow steps"));
        assert_eq!(prompt, agent.prompt(&ctx(None)).await.unwrap());
    }

    #[tokio::test]
    async fn a_downstream_nodes_prompt_names_every_direct_parent() {
        let agent = HarnessAgent::claude_code();
        let upstream = vec![
            UpstreamOutput {
                node_id: "a".into(),
                task_id: "ta".into(),
                title: "build it".into(),
                result: Some("build succeeded".into()),
            },
            UpstreamOutput {
                node_id: "b".into(),
                task_id: "tb".into(),
                title: "lint it".into(),
                result: None,
            },
        ];
        let prompt = agent.prompt(&ctx_with_upstream(upstream)).await.unwrap();
        assert!(prompt.contains("Output from the workflow steps this task follows"));
        assert!(prompt.contains("build it"));
        assert!(prompt.contains("node a"));
        assert!(prompt.contains("task ta"));
        assert!(prompt.contains("build succeeded"));
        assert!(prompt.contains("lint it"));
        assert!(prompt.contains("node b"));
        assert!(prompt.contains("(no result reported)"), "a parent with no result says so plainly: {prompt}");
    }

    #[tokio::test]
    async fn a_huge_parent_result_is_truncated_in_the_prompt() {
        let agent = HarnessAgent::claude_code();
        let huge = "x".repeat(UPSTREAM_RESULT_BYTE_CAP * 4);
        let upstream = vec![UpstreamOutput {
            node_id: "a".into(),
            task_id: "ta".into(),
            title: "noisy".into(),
            result: Some(huge),
        }];
        let prompt = agent.prompt(&ctx_with_upstream(upstream)).await.unwrap();
        assert!(
            prompt.len() < UPSTREAM_RESULT_BYTE_CAP * 2,
            "the huge result must not reach the prompt whole: {} bytes",
            prompt.len()
        );
        assert!(prompt.contains("truncated"), "the cut is marked: {prompt}");
    }

    // -- launch-time update checks are disabled per harness (#131) ----------

    #[tokio::test]
    async fn codex_disables_its_startup_update_check_for_task_and_standing_launches() {
        for standing in [false, true] {
            let mut context = ctx(None);
            if standing {
                context.task = None;
            }
            let launch = HarnessAgent::codex().launch_spec(&context).await.unwrap();
            assert_eq!(
                launch.args[..2],
                ["-c", "check_for_update_on_startup=false"],
                "the exact Codex config override must be present"
            );
            // And where its guide is, which a task run has in its prompt (#476).
            assert_eq!(launch.args.len(), if standing { 4 } else { 2 }, "{:?}", launch.args);
            assert_eq!(launch.env, context.env());
        }
    }

    #[tokio::test]
    async fn claude_disables_its_auto_updater_for_task_and_standing_launches() {
        for standing in [false, true] {
            let mut context = ctx(None);
            if standing {
                context.task = None;
            }
            let launch = HarnessAgent::claude_code()
                .launch_spec(&context)
                .await
                .unwrap();
            let mut expected_env = context.env();
            expected_env.insert("DISABLE_AUTOUPDATER".to_string(), "1".to_string());
            assert_eq!(launch.env, expected_env);
            std::fs::remove_dir_all(&context.guides_dir).ok();
        }
    }

    #[tokio::test]
    async fn pi_skips_its_version_check_for_task_and_standing_launches() {
        for standing in [false, true] {
            let mut context = ctx(None);
            if standing {
                context.task = None;
            }
            let launch = HarnessAgent::pi().launch_spec(&context).await.unwrap();
            let mut expected_env = context.env();
            expected_env.insert("PI_SKIP_VERSION_CHECK".to_string(), "1".to_string());
            assert_eq!(launch.env, expected_env);
            std::fs::remove_dir_all(&context.guides_dir).ok();
        }
    }

    #[tokio::test]
    async fn opencode_disables_auto_update_without_replacing_its_guide_config() {
        for standing in [false, true] {
            let mut context = ctx(None);
            if standing {
                context.task = None;
            }
            let launch = HarnessAgent::opencode()
                .launch_spec(&context)
                .await
                .unwrap();
            assert_eq!(
                launch
                    .env
                    .get("OPENCODE_DISABLE_AUTOUPDATE")
                    .map(String::as_str),
                Some("true")
            );
            assert!(
                launch.env.contains_key("OPENCODE_CONFIG_CONTENT"),
                "the independent guide-bearing config remains present"
            );
            assert_eq!(launch.env.len(), context.env().len() + 2);
            std::fs::remove_dir_all(&context.guides_dir).ok();
        }
    }

    // -- the guide, injected per harness in `launch_spec` -------------------

    #[tokio::test]
    async fn claude_gets_the_guide_as_a_system_prompt_file() {
        let context = ctx(None);
        let launch = HarnessAgent::claude_code().launch_spec(&context).await.unwrap();
        let flag = launch
            .args
            .iter()
            .position(|a| a == "--append-system-prompt-file")
            .expect("claude gets the file flag");
        let path = &launch.args[flag + 1];
        assert_eq!(std::fs::read_to_string(path).unwrap(), context.factory_guide());
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    // -- the turn-end hooks, claude only (issue #69) ------------------------

    #[tokio::test]
    async fn a_claude_task_run_gets_async_stop_and_stop_failure_hooks_by_settings_file() {
        let context = ctx(None);
        let launch = HarnessAgent::claude_code().launch_spec(&context).await.unwrap();
        let flag = launch
            .args
            .iter()
            .position(|a| a == "--settings")
            .expect("claude gets a settings file");
        let path = &launch.args[flag + 1];
        assert_eq!(
            PathBuf::from(path),
            factory_core::adapter::agent::run_hook_settings_path(&context.guides_dir, "r1"),
            "keyed by run, so a retry never shares an earlier attempt's file"
        );
        let settings: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        for (event, flag) in [("Stop", "stop"), ("StopFailure", "stop-failure")] {
            let hook = &settings["hooks"][event][0]["hooks"][0];
            assert_eq!(hook["type"], "command", "{event}");
            assert_eq!(hook["async"], true, "{event} must never hold up a turn");
            let command = hook["command"].as_str().unwrap();
            assert_eq!(
                command,
                format!("'/usr/local/bin/factory' task turn-ended 't1' --event {flag}"),
            );
        }
        assert!(
            !std::fs::read_to_string(path).unwrap().contains("tok"),
            "the run token comes from the session's environment, never the file"
        );
        let denied = settings["permissions"]["deny"].as_array().unwrap();
        for tool in ["AskUserQuestion", "EnterPlanMode"] {
            assert!(denied.iter().any(|d| d == tool), "a task run may not stop to ask at its terminal: {tool}");
        }
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[tokio::test]
    async fn only_a_sandboxed_claude_run_keeps_its_own_cost_through_the_status_line() {
        let settings = |ctx: &AgentContext| -> serde_json::Value {
            serde_json::from_str(&claude_turn_end_settings(ctx).unwrap()).unwrap()
        };
        let mut context = ctx(None);
        assert!(
            settings(&context).get("statusLine").is_none(),
            "a person's own status line stays on the host"
        );
        context.callback_url = Some("http://host.openshell.internal:8787".into());
        assert_eq!(
            settings(&context)["statusLine"],
            serde_json::json!({
                "type": "command",
                "command": "'/usr/local/bin/factory' task usage-line --out /sandbox/.factory-run/usage.json",
            })
        );
        context.task.as_mut().unwrap().resumed_session = Some("s-1".into());
        assert!(settings(&context)["statusLine"]["command"]
            .as_str()
            .unwrap()
            .ends_with("/usage.json --resumed"));
    }

    #[tokio::test]
    async fn a_standing_claude_agent_gets_hooks_for_its_own_work_and_none_for_a_run() {
        let mut standing = ctx(None);
        standing.task = None;
        let launch = HarnessAgent::claude_code().launch_spec(&standing).await.unwrap();
        assert!(!launch.args.iter().any(|a| a == "--settings"), "not tracked, and no run to end");

        for (instance, file) in [(1, "agent-demo-claude-code.settings.json"), (2, "agent-demo-claude-code#2.settings.json")] {
            standing.own_work = Some(OwnWork { track: TrackWork::Full, instance });
            let launch = HarnessAgent::claude_code().launch_spec(&standing).await.unwrap();
            let at = launch.args.iter().position(|a| a == "--settings").expect("its own hooks") + 1;
            assert_eq!(launch.args[at], standing.guides_dir.join(file).display().to_string());
            let text = std::fs::read_to_string(&launch.args[at]).unwrap();
            let settings: serde_json::Value = serde_json::from_str(&text).unwrap();
            let events: Vec<&String> = settings["hooks"].as_object().unwrap().keys().collect();
            assert_eq!(events.len(), 3, "{text}");
            for (event, says) in [("UserPromptSubmit", "prompt"), ("PostToolUse", "tool"), ("Stop", "stop")] {
                let command = settings["hooks"][event][0]["hooks"][0]["command"].as_str().unwrap();
                assert_eq!(command, format!("'/usr/local/bin/factory' work turn --event {says}"));
            }
            assert!(settings["permissions"].is_null(), "a person is at this terminal: nothing is denied");
            assert!(!text.contains("turn-ended"), "{text}");
        }
        std::fs::remove_dir_all(&standing.guides_dir).ok();
    }

    #[tokio::test]
    async fn only_claude_gets_the_turn_end_hooks() {
        for agent in [HarnessAgent::pi(), HarnessAgent::codex(), HarnessAgent::opencode()] {
            let context = ctx(None);
            let launch = agent.launch_spec(&context).await.unwrap();
            assert!(!launch.args.iter().any(|a| a == "--settings"), "{}", agent.name());
            std::fs::remove_dir_all(&context.guides_dir).ok();
        }
    }

    #[tokio::test]
    async fn pi_gets_the_guide_as_a_system_prompt_file() {
        let context = ctx(None);
        let launch = HarnessAgent::pi().launch_spec(&context).await.unwrap();
        let flag = launch
            .args
            .iter()
            .position(|a| a == "--append-system-prompt")
            .expect("pi gets the file flag");
        let path = &launch.args[flag + 1];
        assert_eq!(std::fs::read_to_string(path).unwrap(), context.factory_guide());
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[tokio::test]
    async fn codex_gets_no_guide_in_launch_spec_and_no_file_either() {
        // Verified live that herdr refuses a multi-paragraph argument
        // outright ("agent arguments cannot be encoded safely for the target
        // shell"), and codex's own `developer_instructions` config key takes
        // text rather than a path -- so codex takes the documented fallback
        // in `prompt()` instead of anything here.
        let context = ctx(None);
        let launch = HarnessAgent::codex().launch_spec(&context).await.unwrap();
        assert_eq!(launch.args, ["-c", "check_for_update_on_startup=false"]);
        assert!(!context.guides_dir.exists(), "nothing was written to a file");
    }

    #[tokio::test]
    async fn a_codex_task_run_gets_the_guide_above_the_task_in_its_prompt() {
        let context = ctx(None);
        let prompt = HarnessAgent::codex().prompt(&context).await.unwrap();
        let guide = context.factory_guide();
        assert!(prompt.starts_with(&guide), "the guide leads, the task follows: {prompt}");
        assert!(prompt.contains("You have been given a task by Factory."));
    }

    #[tokio::test]
    async fn a_codex_standing_agent_is_told_in_one_line_which_guide_to_read() {
        use std::os::unix::fs::PermissionsExt;
        let mut standing = ctx(None);
        standing.task = None;
        standing.identity_token = Some("its-own-secret".into());
        standing.own_work = Some(OwnWork { track: TrackWork::Full, instance: 2 });
        let launch = HarnessAgent::codex().launch_spec(&standing).await.unwrap();
        assert_eq!(launch.args[..3], ["-c", "check_for_update_on_startup=false", "-c"]);
        let guide = standing.guides_dir.join("agent-demo-claude-code#2.md");
        let line = &launch.args[3];
        assert!(line.starts_with("developer_instructions=") && line.contains(&guide.display().to_string()), "{line}");
        // What herdr refuses to type is a line break; quotes would need two
        // shells and TOML to agree.
        assert!(!line.contains(['\n', '\'', '"', '$', '`', '\\']), "{line}");

        // Its commands may run in another session's environment (`#147`), so
        // the guide names the socket and this session's own token, by file.
        let text = std::fs::read_to_string(&guide).unwrap();
        let token = standing.guides_dir.join("agent-demo-claude-code#2.token");
        let flags = format!("--socket /tmp/factory.sock --token-file '{}'", token.display());
        assert!(text.contains(&format!("{flags} work start ")), "{text}");
        assert!(!text.contains("its-own-secret") && !line.contains("its-own-secret"));
        assert_eq!(std::fs::read_to_string(&token).unwrap(), "its-own-secret");
        assert_eq!(std::fs::metadata(&token).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(&standing.guides_dir).ok();
    }

    /// Two instances that shared one would report as each other.
    #[tokio::test]
    async fn every_instance_has_a_token_file_of_its_own_tracked_or_not() {
        let mut standing = ctx(None);
        standing.task = None;
        let mut guides = Vec::new();
        for instance in [1, 2] {
            standing.own_work = Some(OwnWork { track: TrackWork::Off, instance });
            standing.identity_token = Some(format!("secret-{instance}"));
            HarnessAgent::codex().launch_spec(&standing).await.unwrap();
            guides.push((standing.token_path(), format!("secret-{instance}")));
        }
        assert_ne!(guides[0].0, guides[1].0);
        for (path, secret) in guides {
            assert_eq!(std::fs::read_to_string(path).unwrap(), secret);
        }
        assert!(!standing.factory_guide().contains("work start"), "and nothing is asked of an agent nobody tracks");
        std::fs::remove_dir_all(&standing.guides_dir).ok();
    }

    #[test]
    fn the_four_harnesses_can_be_told_about_their_own_work_and_shell_cannot() {
        for agent in [HarnessAgent::claude_code(), HarnessAgent::codex(), HarnessAgent::pi(), HarnessAgent::opencode()] {
            assert!(agent.tracks_own_work(), "{}", agent.name());
        }
        assert!(!ShellAgent.tracks_own_work());
    }

    #[tokio::test]
    async fn opencode_gets_the_guide_through_a_config_content_env_var() {
        let context = ctx(None);
        let launch = HarnessAgent::opencode().launch_spec(&context).await.unwrap();
        let content = launch
            .env
            .get("OPENCODE_CONFIG_CONTENT")
            .expect("opencode gets the env var");
        let value: serde_json::Value = serde_json::from_str(content).unwrap();
        let path = value["instructions"][0]
            .as_str()
            .expect("instructions names the guide's path");
        assert_eq!(std::fs::read_to_string(path).unwrap(), context.factory_guide());
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[tokio::test]
    async fn an_unrecognised_harness_carries_no_guide() {
        let agent = HarnessAgent::new("mystery", "not-a-real-harness", "made up for this test");
        let context = ctx(None);
        let launch = agent.launch_spec(&context).await.unwrap();
        assert!(launch.args.is_empty(), "nothing to inject for a harness this build cannot name a flag for");
        assert!(!launch.env.contains_key("OPENCODE_CONFIG_CONTENT"));
        assert!(!context.guides_dir.exists());
    }

    #[tokio::test]
    async fn declared_args_still_land_after_the_guide_claude_code_injects() {
        // `append_declared_args` itself lives in factory-daemon and is
        // exercised there; this pins the half `launch_spec` owns -- that its
        // own defaults come first and the injected flag follows them, so
        // whatever the caller appends after still lands last of all.
        let context = ctx(None);
        let launch = HarnessAgent::claude_code()
            .with_args(vec!["--model".into(), "opus".into()])
            .launch_spec(&context)
            .await
            .unwrap();
        assert_eq!(launch.args[0], "--model");
        assert_eq!(launch.args[1], "opus");
        assert_eq!(launch.args[2], "--append-system-prompt-file");
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[tokio::test]
    async fn the_shell_agents_launch_is_unchanged_without_upstream_outputs() {
        // The shell agent is not a model and gets no guide at all; with
        // nothing upstream, its launch carries nothing new either.
        let context = ctx(None);
        let launch = ShellAgent.launch_spec(&context).await.unwrap();
        assert_eq!(launch.kind, LaunchKind::Command(Vec::new()));
        assert!(launch.args.is_empty());
        assert_eq!(launch.env, context.env());
    }

    #[tokio::test]
    async fn the_shell_agents_prompt_is_just_the_script_path() {
        let context = ctx(None);
        let prompt = ShellAgent.prompt(&context).await.unwrap();
        let script_path = context.shell_script_path().expect("a task run always gets one");
        assert_eq!(prompt, format!(". '{}'", script_path.display()));
        assert!(
            prompt.len() < 300,
            "the typed line no longer scales with the instance root or the instruction: {} bytes",
            prompt.len()
        );
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[tokio::test]
    async fn the_shell_agents_script_carries_the_whole_report_wrapper() {
        let context = ctx(None);
        ShellAgent.prompt(&context).await.unwrap();
        let script_path = context.shell_script_path().unwrap();
        let script = std::fs::read_to_string(&script_path).unwrap();
        let bin = context.factory_bin.display();

        assert!(script.contains(&format!("_factory_bin='{bin}'")), "{script}");
        assert!(script.contains("_factory_id=t1"), "{script}");
        assert!(
            script.contains("--status running --message 'shell agent started' >/dev/null"),
            "{script}"
        );
        assert!(script.contains("make it stop flaking"), "the instruction, verbatim: {script}");
        assert!(
            script.contains("--status done --result 'command exited 0' --result-file \"$_factory_out\""),
            "{script}"
        );
        assert!(
            script.contains(
                "--status failed --result \"command exited $_factory_code\" \
                 --error \"command exited $_factory_code\" --result-file \"$_factory_out\""
            ),
            "{script}"
        );
        assert!(script.contains("rm -f \"$_factory_out\" \"$_factory_rc\""), "{script}");
        assert!(!script.contains("FACTORY_UPSTREAM_FILE"), "nothing upstream, nothing exported: {script}");
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[tokio::test]
    async fn a_huge_instruction_produces_a_short_typed_line_via_a_script_file() {
        let mut context = ctx(None);
        let long_command = format!("printf '%s' '{}'", "x".repeat(2000));
        context.task.as_mut().unwrap().task.instructions = long_command.clone();

        let prompt = ShellAgent.prompt(&context).await.unwrap();
        assert!(
            prompt.len() < 300,
            "the typed line must not scale with the instruction's length: {} bytes",
            prompt.len()
        );
        assert!(prompt.starts_with(". '"), "{prompt}");

        let script_path = context.shell_script_path().unwrap();
        let script = std::fs::read_to_string(&script_path).unwrap();
        assert!(script.contains(&long_command), "the instruction goes into the file verbatim");
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[tokio::test]
    async fn the_shell_agents_prompt_and_launch_export_the_upstream_file_only_when_there_is_one() {
        let upstream = vec![UpstreamOutput {
            node_id: "a".into(),
            task_id: "ta".into(),
            title: "build it".into(),
            result: Some("build succeeded".into()),
        }];
        let context = ctx_with_upstream(upstream);
        let expected_path = context.upstream_path().expect("this task has an upstream file");

        let launch = ShellAgent.launch_spec(&context).await.unwrap();
        assert_eq!(
            launch.env.get("FACTORY_UPSTREAM_FILE"),
            Some(&expected_path.display().to_string()),
            "launch_spec exports it too, for herdr's own --env"
        );

        let prompt = ShellAgent.prompt(&context).await.unwrap();
        assert!(prompt.starts_with(". '"), "the typed line is still just the script path: {prompt}");

        let script_path = context.shell_script_path().unwrap();
        let script = std::fs::read_to_string(&script_path).unwrap();
        assert!(
            script.contains(&format!("export FACTORY_UPSTREAM_FILE='{}'", expected_path.display())),
            "the script exports it too, for robustness: {script}"
        );
        assert!(script.contains("--result-file"), "stdout still goes through a file: {script}");

        let written: Vec<UpstreamOutput> =
            serde_json::from_str(&std::fs::read_to_string(&expected_path).unwrap()).unwrap();
        assert_eq!(written.len(), 1);
        assert_eq!(written[0].result.as_deref(), Some("build succeeded"));
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    fn ctx_with_knowledge() -> AgentContext {
        let mut context = ctx(None);
        context.task.as_mut().unwrap().knowledge = Some(KnowledgeHints {
            vault: "/co/.factory/knowledge".into(),
            hits: vec![factory_core::adapter::KnowledgeHit {
                page: "clients/acme".into(),
                title: "Acme GmbH".into(),
                score: 4.0,
                why: "tags: invoicing".into(),
                scope: None,
            }],
        });
        context
    }

    #[tokio::test]
    async fn a_harness_prompt_lists_the_knowledge_pages_by_path_and_reason() {
        let prompt = HarnessAgent::claude_code().prompt(&ctx_with_knowledge()).await.unwrap();
        assert!(prompt.contains("company knowledge base"), "{prompt}");
        assert!(
            prompt.contains("- /co/.factory/knowledge/clients/acme.md -- Acme GmbH (tags: invoicing)"),
            "{prompt}"
        );
        let hints_at = prompt.find("company knowledge base").unwrap();
        let contract_at = prompt.find("Report progress").unwrap();
        assert!(hints_at < contract_at, "task content comes before the reporting contract");
    }

    #[tokio::test]
    async fn a_prompt_without_knowledge_hints_says_nothing_about_them() {
        let prompt = HarnessAgent::claude_code().prompt(&ctx(None)).await.unwrap();
        assert!(!prompt.contains("knowledge base"), "{prompt}");
        let launch = ShellAgent.launch_spec(&ctx(None)).await.unwrap();
        assert!(!launch.env.contains_key("FACTORY_KNOWLEDGE_FILE"));
    }

    #[tokio::test]
    async fn the_shell_agent_exports_the_knowledge_file_in_its_launch_and_its_script() {
        let context = ctx_with_knowledge();
        let launch = ShellAgent.launch_spec(&context).await.unwrap();
        let path = launch.env.get("FACTORY_KNOWLEDGE_FILE").expect("exported for herdr's own --env").clone();

        ShellAgent.prompt(&context).await.unwrap();
        let script = std::fs::read_to_string(context.shell_script_path().unwrap()).unwrap();
        assert!(script.contains(&format!("export FACTORY_KNOWLEDGE_FILE='{path}'")), "{script}");

        let written: KnowledgeHints = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written, context.task.as_ref().unwrap().knowledge.clone().unwrap());
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    fn ctx_with_memory() -> AgentContext {
        let mut context = ctx(None);
        context.task.as_mut().unwrap().memory = Some(factory_agents::memory::ScopeMemory {
            facts: Some(factory_agents::memory::MemoryFile {
                path: "/co/projects/radar/memory/MEMORY.md".into(),
                max_chars: 2200,
                chars: 54,
                entries: vec!["Ingo is accepted for DevLand 2027.".into(), "Track CFPs\nbroadly.".into()],
                shared: false,
                error: None,
            }),
            profile: Some(factory_agents::memory::MemoryFile {
                path: "/co/memory/USER.md".into(),
                max_chars: 1400,
                chars: 29,
                entries: vec!["Prefers to be asked in German.".into()],
                shared: true,
                error: None,
            }),
            skills: vec![
                factory_agents::memory::SkillHandle {
                    name: "conference-radar-tracking".into(),
                    path: "/co/projects/radar/skill".into(),
                    learn: factory_agents::memory::Learn::Propose,
                    archived: None,
                    error: None,
                },
                factory_agents::memory::SkillHandle {
                    name: "old-map".into(),
                    path: "/co/projects/radar/old".into(),
                    learn: factory_agents::memory::Learn::Apply,
                    archived: Some("radar/old-map-20260101T000000Z".into()),
                    error: None,
                },
            ],
        });
        context
    }

    /// `#339`: every harness is handed the scope's facts and the owner
    /// profile in full, numbered, and each skill by path -- on a fresh run
    /// and a resumed one alike, since memory may have changed in between --
    /// and its contract names the commands that change them.
    #[tokio::test]
    async fn every_harness_prompt_carries_the_scopes_memory_and_skills_and_the_commands_for_them() {
        let context = ctx_with_memory();
        for agent in [HarnessAgent::claude_code(), HarnessAgent::codex(), HarnessAgent::pi()] {
            let prompt = agent.prompt(&context).await.unwrap();
            assert!(prompt.contains("This scope's facts (/co/projects/radar/memory/MEMORY.md, 54 of 2200 characters):\n[1] Ingo is accepted for DevLand 2027.\n[2] Track CFPs\n    broadly.\n"), "{prompt}");
            assert!(prompt.contains("The owner's profile, shared by every scope that keeps one (/co/memory/USER.md, 29 of 1400 characters):\n[1] Prefers to be asked in German.\n"), "{prompt}");
            assert!(prompt.contains("- conference-radar-tracking: /co/projects/radar/skill/SKILL.md (learn: propose"), "{prompt}");
            assert!(prompt.contains("- old-map: archived by curation, so this run does not have it"), "{prompt}");
            assert!(prompt.contains("memory add --task t1"), "{prompt}");
            assert!(prompt.contains("Add `--profile` to any of these for the owner profile"), "{prompt}");
            assert!(prompt.contains("skill submit --task t1"), "{prompt}");
            assert!(prompt.contains("Skills (conference-radar-tracking)"), "an archived skill is not offered for change: {prompt}");
            assert!(prompt.find("keeps between runs").unwrap() < prompt.find("Report progress").unwrap());

            let mut resumed = context.clone();
            resumed.task.as_mut().unwrap().resumed_session = Some("s-1".into());
            let prompt = agent.prompt(&resumed).await.unwrap();
            assert!(prompt.contains("[1] Ingo is accepted for DevLand 2027."), "a resumed run gets it too: {prompt}");
        }
        let codex = HarnessAgent::codex().prompt(&context).await.unwrap();
        assert!(codex.contains("memory add --task t1 --run-token "), "codex's contract carries the token: {codex}");

        let plain = HarnessAgent::claude_code().prompt(&ctx(None)).await.unwrap();
        assert!(!plain.contains("keeps between runs") && !plain.contains("memory add"), "{plain}");
    }

    #[tokio::test]
    async fn the_shell_agent_exports_the_memory_file_in_its_launch_and_its_script() {
        let context = ctx_with_memory();
        let launch = ShellAgent.launch_spec(&context).await.unwrap();
        let path = launch.env.get("FACTORY_MEMORY_FILE").expect("exported").clone();
        ShellAgent.prompt(&context).await.unwrap();
        let script = std::fs::read_to_string(context.shell_script_path().unwrap()).unwrap();
        assert!(script.contains(&format!("export FACTORY_MEMORY_FILE='{path}'")), "{script}");
        let written: factory_agents::memory::ScopeMemory = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written, context.task.as_ref().unwrap().memory.clone().unwrap());
        assert!(!ShellAgent.launch_spec(&ctx(None)).await.unwrap().env.contains_key("FACTORY_MEMORY_FILE"));
        std::fs::remove_dir_all(&context.guides_dir).ok();
    }

    #[test]
    fn shell_single_quote_escapes_embedded_quotes_and_refuses_a_newline() {
        assert_eq!(shell_single_quote("plain"), Some("'plain'".to_string()));
        assert_eq!(shell_single_quote("it's"), Some(r"'it'\''s'".to_string()));
        assert_eq!(shell_single_quote("a\nb"), None, "a newline cannot survive a one-line command");
    }

    // -- actually running the line, in both bash and zsh ---------------------
    //
    // Everything above pins the *text* of the line. This runs it for real, in
    // both shells this line has to work in, against a stub standing in for
    // the real `factory` binary -- so quoting, the temp-file dance, and the
    // exit code really do survive a live shell rather than just looking like
    // they should on paper.

    fn find_on_path(name: &str) -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path).find_map(|dir| {
            let candidate = dir.join(name);
            candidate.is_file().then_some(candidate)
        })
    }

    /// Stands in for the real `factory` binary: instead of talking to a
    /// daemon, it records every invocation's `--status`, `--error`,
    /// `--result`, and (reading the file `--result-file` names, since that
    /// is the whole point being tested) `--result-file`'s content, into
    /// files under `$STUB_DIR` -- each call overwrites the last, so what is
    /// left after the whole line runs is whatever the *final* report said.
    /// `--result` and `--result-file` are captured separately rather than
    /// combined here: how they combine into one report is the real CLI's
    /// own job (and its own unit tests), not something worth re-implementing
    /// in a shell script for this one.
    const STUB_FACTORY: &str = r#"#!/bin/sh
echo "$@" >> "$STUB_DIR/calls.log"
prev=""
for arg in "$@"; do
  case "$prev" in
    --status) echo "$arg" > "$STUB_DIR/last_status" ;;
    --error) printf '%s' "$arg" > "$STUB_DIR/last_error" ;;
    --result) printf '%s' "$arg" > "$STUB_DIR/last_result_header" ;;
    --result-file) cat "$arg" > "$STUB_DIR/last_result_body" 2>/dev/null || : ;;
  esac
  prev="$arg"
done
exit 0
"#;

    fn write_stub_factory(dir: &std::path::Path) -> PathBuf {
        let path = dir.join("factory");
        std::fs::write(&path, STUB_FACTORY).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&path, perms).unwrap();
        }
        path
    }

    #[derive(Debug)]
    struct StubReport {
        status: String,
        error: String,
        result_header: String,
        result_body: String,
        pane_stdout: String,
        /// What `ShellAgent::prompt` actually returned -- `. '<script path>'`
        /// today -- so a caller can assert on its shape or length without
        /// recomputing it.
        line: String,
    }

    async fn run_shell_line(shell: &str, command: &str) -> StubReport {
        let dir = std::env::temp_dir().join(format!("factory-shell-line-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let stub = write_stub_factory(&dir);

        let mut context = ctx(None);
        context.factory_bin = stub;
        // The script file lands under the same directory this function
        // cleans up at the end, rather than the `ctx(None)` default, so one
        // `remove_dir_all` gets both the stub's recorded files and it.
        context.guides_dir = dir.join("guides");
        context.task.as_mut().unwrap().task.instructions = command.to_string();
        let line = ShellAgent.prompt(&context).await.unwrap();

        let output = std::process::Command::new(shell)
            .arg("-c")
            .arg(&line)
            .env("STUB_DIR", &dir)
            .output()
            .unwrap_or_else(|e| panic!("running `{shell} -c '{line}'`: {e}"));

        let report = StubReport {
            status: std::fs::read_to_string(dir.join("last_status")).unwrap_or_default().trim().to_string(),
            error: std::fs::read_to_string(dir.join("last_error")).unwrap_or_default(),
            result_header: std::fs::read_to_string(dir.join("last_result_header")).unwrap_or_default(),
            result_body: std::fs::read_to_string(dir.join("last_result_body")).unwrap_or_default(),
            pane_stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            line,
        };
        std::fs::remove_dir_all(&dir).ok();
        report
    }

    #[tokio::test]
    async fn the_shell_line_survives_quoting_and_carries_real_stdout_and_exit_code() {
        for shell in ["bash", "zsh"] {
            if find_on_path(shell).is_none() {
                eprintln!("skipping {shell}: not on PATH");
                continue;
            }

            // Single quotes, double quotes, `$` that must not expand, a
            // backtick, and more than one line.
            let success = run_shell_line(
                shell,
                r#"printf '%s\n' 'it'\''s "quoted" $HOME'; printf '%s\n' 'back`tick`'"#,
            )
            .await;
            assert_eq!(success.status, "done", "{shell}: {success:?}");
            assert_eq!(success.result_header, "command exited 0", "{shell}: {success:?}");
            assert_eq!(
                success.result_body,
                "it's \"quoted\" $HOME\nback`tick`\n",
                "the command's real stdout, byte for byte ({shell}): {success:?}"
            );
            assert!(
                success.pane_stdout.contains(r#"it's "quoted" $HOME"#),
                "stdout stays visible in the pane too ({shell}): {success:?}"
            );

            let failure = run_shell_line(shell, "echo out; exit 3").await;
            assert_eq!(failure.status, "failed", "{shell}: {failure:?}");
            assert_eq!(failure.error.trim(), "command exited 3", "{shell}: {failure:?}");
            assert_eq!(failure.result_header, "command exited 3", "{shell}: {failure:?}");
            assert_eq!(failure.result_body, "out\n", "{shell}: {failure:?}");

            // A real newline in the instructions themselves, not just `\n`
            // inside a printf format string -- only possible now that the
            // instruction goes into a script file verbatim rather than a
            // typed line, where an embedded newline would have submitted
            // the command early.
            let multiline = run_shell_line(shell, "printf 'one\\n'\nprintf 'two\\n'").await;
            assert_eq!(multiline.status, "done", "{shell}: {multiline:?}");
            assert_eq!(multiline.result_body, "one\ntwo\n", "{shell}: {multiline:?}");

            // The two shapes that break if the instruction shares a line
            // with the subshell's closing `)`: a trailing comment, and a
            // heredoc whose terminator has to stand alone on its line.
            let heredoc = run_shell_line(shell, "cat <<EOF\nfrom a heredoc\nEOF\necho done # trailing comment").await;
            assert_eq!(heredoc.status, "done", "{shell}: {heredoc:?}");
            assert_eq!(heredoc.result_body, "from a heredoc\ndone\n", "{shell}: {heredoc:?}");
        }
    }

    /// The HUP goes straight to the instructions' subshell instead of coming
    /// from a closing pane: whether that one gets stuck depends on where the
    /// signal lands, but whether it runs the hooks at all does not.
    #[tokio::test]
    async fn a_hung_up_script_does_not_run_the_exit_hooks_of_the_panes_zsh() {
        if find_on_path("zsh").is_none() {
            eprintln!("skipping: zsh is not on PATH");
            return;
        }
        let dir = std::env::temp_dir().join(format!("factory-shell-hup-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut context = ctx(None);
        context.factory_bin = write_stub_factory(&dir);
        context.guides_dir = dir.join("guides");
        context.task.as_mut().unwrap().task.instructions = "sh -c 'kill -HUP $PPID'\necho survived".into();
        let line = ShellAgent.prompt(&context).await.unwrap();

        // Both ways zsh knows an exit hook, each noting how deep a subshell
        // it ran in. `-f` keeps this machine's own rc files out of it, and
        // `+m` keeps an interactive zsh from taking the test's terminal.
        let hooks = "zshexit() { echo \"function $ZSH_SUBSHELL\" >> \"$STUB_DIR/hooks\"; }\n\
                     listed() { echo \"list $ZSH_SUBSHELL\" >> \"$STUB_DIR/hooks\"; }\n\
                     zshexit_functions=(listed)\n";
        let output = std::process::Command::new("zsh")
            .args(["-f", "-i", "+m", "-c"])
            .arg(format!("{hooks}{line}"))
            .env("STUB_DIR", &dir)
            .output()
            .unwrap();
        let ran = std::fs::read_to_string(dir.join("hooks")).unwrap_or_default();
        let status = std::fs::read_to_string(dir.join("last_status")).unwrap_or_default();
        std::fs::remove_dir_all(&dir).ok();

        assert_eq!(status.trim(), "failed", "the HUP ended the instructions: {output:?}");
        assert!(!String::from_utf8_lossy(&output.stdout).contains("survived"), "{output:?}");
        assert_eq!(ran, "function 0\nlist 0\n", "only the pane's own shell, at its own exit, runs its hooks");
    }

    #[tokio::test]
    async fn a_huge_instruction_produces_a_short_typed_line_and_still_runs() {
        // The real proof that moving the wrapper into a file actually fixes
        // the pty problem this feature ran into: an instruction this long
        // would never have survived being typed whole (see `prompt`'s own
        // comment on `MAX_CANON`), but the typed line itself no longer
        // scales with it, so it runs exactly as any other command would.
        for shell in ["bash", "zsh"] {
            if find_on_path(shell).is_none() {
                eprintln!("skipping {shell}: not on PATH");
                continue;
            }
            let payload = "x".repeat(2000);
            let command = format!("printf '%s\\n' '{payload}'");
            assert!(command.len() > 2000, "the instruction really is the ~2000-byte case: {}", command.len());

            let report = run_shell_line(shell, &command).await;
            assert!(
                report.line.len() < 300,
                "the typed line must not scale with the instruction's length ({shell}): {} bytes",
                report.line.len()
            );
            assert_eq!(report.status, "done", "{shell}: {report:?}");
            assert!(
                report.result_body.contains(&payload),
                "{shell}: the ~2000-byte stdout should have survived intact"
            );
        }
    }
}
