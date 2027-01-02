//! Standing agents: starting them, keeping them, and letting a person type at
//! them.
//!
//! A task agent lives for one run and is failed if it goes quiet. A standing
//! agent is quiet by design -- it is only ever checked for whether its session
//! is still there.

use chrono::Utc;
use factory_agents::roster::TrackWork;
use factory_core::adapter::agent::{Agent, AgentContext, LiveConversation, OwnWork};
use factory_core::adapter::runtime::{owner_labels, write_labels, AgentRuntime, RuntimeStatus, Screen, StartRequest};
use factory_core::agent::{
    AgentSession, AgentState, AttachTarget, HarnessChoice, HarnessChosen, KeptInstance, KeptUp, Lifetime, MovedInstance,
    MaxSessionsReport, RenameCheck, RenameSessions, Restarted, ScaleReport, StopCheck, StopReason,
};
use factory_core::harness::{HarnessModels, ModelSource};
use factory_core::role::Role;
use factory_core::config::ScopeAgent;
use factory_core::error::{FactoryError, Result};
use factory_core::event::Event;
use factory_core::task::SessionRef;
use factory_core::usage::SessionUsage;
use factory_kernel::{Observed, StandingAgentUsage};
use std::collections::HashMap;

use crate::engine::append_declared_args;
use crate::l3_service::{Asker, L3Service, Presence};
#[cfg(test)]
use crate::engine::Engine;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use factory_core::adapter::runtime::{RuntimeEvent, RuntimeEventKind, RuntimeEventStream};

// ============================================================== capacity

/// Herdr names are lowercase identifiers of at most 32 characters, starting
/// with a lowercase letter. `factory-` stays the outer namespace: herdr agent
/// names are global and `start()` adopts any existing agent carrying the name
/// it is about to ask for (see `adopt_named`), so nothing generated here may
/// collide with a name a person gave their own hand-made agent just because
/// the scope prefix was dropped.
///
/// `readable` is returned verbatim when it already fits in 32 characters and
/// is already clean (lowercase letters, digits, `-`, `_` -- nothing to clean
/// up). Otherwise it is normalized -- lowercased, any run of characters
/// outside `[a-z0-9_-]` collapsed to a single `-`, no leading, trailing or
/// doubled `-` -- and its readable part is cut at a `-` boundary rather than
/// mid-word, then a suffix is appended so two different inputs that would
/// otherwise collide once truncated still don't:
///
/// - `required_suffix` given (a task run's own id fragment): that literal
///   suffix, verbatim and never itself truncated. It is already the
///   discriminator -- two runs of the same scope and agent always carry
///   different ids -- so no further hash is needed, and stacking one on top
///   would only eat into the budget for the readable part.
/// - `required_suffix` absent (a standing agent): a stable hash of the whole
///   *un-normalized* `readable` string, so case and punctuation variants that
///   would otherwise normalize to identical text still produce different
///   names.
pub(crate) fn herdr_name(readable: &str, required_suffix: Option<&str>) -> String {
    const MAX: usize = 32;

    if required_suffix.is_none() && is_clean_herdr_name(readable) && readable.len() <= MAX {
        return readable.to_string();
    }

    let suffix = match required_suffix {
        Some(s) => s.to_string(),
        None => {
            let mut hash = 0x811c_9dc5u32;
            for byte in readable.as_bytes() {
                hash ^= u32::from(*byte);
                hash = hash.wrapping_mul(0x0100_0193);
            }
            format!("{hash:08x}")
        }
    };

    let clean = normalize_herdr_name(readable);
    let budget = MAX.saturating_sub(suffix.len() + 1);
    let cut = cut_herdr_name_at_boundary(&clean, budget);
    format!("{cut}-{suffix}")
}

fn is_clean_herdr_name(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Lowercase; collapse any run of characters outside `[a-z0-9_-]` -- `-`
/// itself included, so a source that already has doubled dashes comes out
/// clean too -- to a single `-`; never emit a leading or trailing `-`.
fn normalize_herdr_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut pending_dash = false;
    for c in s.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c);
        } else if !out.is_empty() {
            // A `-` in the source and any other disallowed character are
            // treated the same way here: both just mark a boundary. Pushed
            // lazily, so a run of several never yields more than one `-`.
            pending_dash = true;
        }
    }
    out
}

/// Cut `clean` down to `budget` characters, preferring the last `-` boundary
/// so a truncated name reads as a shortened word list rather than a word cut
/// in half. A boundary too close to the start would throw away almost all of
/// the readable signal, so it is only honoured when it leaves a reasonable
/// amount behind; otherwise this hard-cuts at `budget` instead.
fn cut_herdr_name_at_boundary(clean: &str, budget: usize) -> String {
    const MIN_READABLE: usize = 8;
    if clean.len() <= budget {
        return clean.to_string();
    }
    let slice = &clean[..budget];
    match slice.rfind('-') {
        Some(pos) if pos >= MIN_READABLE => slice[..pos].to_string(),
        _ => slice.trim_end_matches('-').to_string(),
    }
}

/// A standing instance's herdr name: `factory-{scope}-{name}`, cleaned up and
/// truncated as `herdr_name` describes. Instance 1 keeps exactly the name a
/// standing agent had before it could have more than one, so a session
/// already running under it is adopted, not duplicated. The others carry their
/// number behind a `#` (`#329`): no clean name contains one, so `herdr_name`
/// always hashes them, and instance 2 of `watcher` never comes out named like
/// instance 1 of an agent called `watcher-2`.
fn runtime_name(scope: &str, name: &str, instance: u32) -> String {
    match instance {
        0 | 1 => herdr_name(&format!("factory-{scope}-{name}"), None),
        n => herdr_name(&format!("factory-{scope}-{name}#{n}"), None),
    }
}

/// What a restart hands the start it makes: the adapter's resume args, and
/// the conversation they name.
struct Resume {
    args: Vec<String>,
    conversation: String,
}

/// The conversation a restart found an instance in (`conversation_of`).
enum Found {
    /// This one.
    In(String),
    /// This one, with nothing said in it yet (`LiveConversation::Empty`).
    Empty(String),
    /// None; what was asked and what answered.
    Unknown(String),
}

/// How long a restart waits for the session it stopped to be gone before it
/// gives up on starting the new one.
const RESTART_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How many sessions are asked what they used at the same time.
const USAGE_AT_ONCE: usize = 4;

/// How long the last reading of a session is waited for where others wait
/// too: no run starts during a rename, and the supervisor's tick is the
/// scheduler's.
const BRIEF_USAGE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a rename waits for an instance somebody is in the middle of.
const RENAME_HOLD_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// How long a harness may take to list its models before the picker is told
/// there is no list. The installed ones answer in under a second.
const MODELS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How a restart goes about it.
#[derive(Default)]
struct RestartHow {
    /// On a new conversation, whatever it was in.
    fresh: bool,
    /// Also while stopping it costs somebody something: they were asked.
    force: bool,
    /// Come back on this harness and model rather than the ones it is on;
    /// `Some(None)` is its declaration's.
    choice: Option<Option<HarnessChoice>>,
}

/// How long after it came up an instance has to have been seen up for its
/// conversation to be worth going back to when it dies (`last_conversation`):
/// a few ticks, which a harness that falls over on opening it does not last.
const RESUME_PROVEN: chrono::Duration = chrono::Duration::seconds(20);

/// Why a scale-down that wanted `instance` gone could not take it.
fn kept(agent: &AgentSession, why: KeptUp) -> KeptInstance {
    KeptInstance { id: agent.id.clone(), instance: agent.instance, why }
}

impl L3Service<'_> {
    /// Which standing agent holds this session, if one does: `(subject, scope, name)`,
    /// a standing agent's own id. A task run's session is L4's to say.
    pub(crate) async fn agent_subject_for_session(&self, session: &SessionRef) -> Option<(String, String, String)> {
        let agents = self.state.agents.agents().await.ok()?;
        let agent = agents.into_iter().find(|a| a.session.as_ref() == Some(session))?;
        Some((agent.id, agent.scope, agent.name))
    }

    fn declared(&self, scope: &str, name: &str) -> Result<ScopeAgent> {
        let factory = self.wiring.snapshot();
        factory
            .scope(scope)?
            .agents_with(&factory.config.daemon.foreman)
            .into_iter()
            .find(|a| a.name() == name)
            .ok_or_else(|| {
                FactoryError::BadRequest(format!("scope {scope:?} declares no agent named {name:?}"))
            })
    }

    fn runtime_for(&self, scope: &str) -> String {
        let factory = self.wiring.snapshot();
        factory
            .scope(scope)
            .ok()
            .and_then(|s| s.runtime.clone())
            .unwrap_or_else(|| factory.config.daemon.default_runtime.clone())
    }

    /// Every row on file for one declaration, lowest instance first.
    async fn instances_of(&self, scope: &str, name: &str) -> Result<Vec<AgentSession>> {
        let mut rows: Vec<AgentSession> = self
            .state
            .agents
            .agents()
            .await?
            .into_iter()
            .filter(|a| a.scope == scope && a.name == name)
            .collect();
        rows.sort_by_key(|a| a.instance);
        Ok(rows)
    }

    /// The session already on file for `(canonical_scope, name)`, migrating
    /// it onto its canonical id first if it is only on file under the id a
    /// scope's pre-migration bare name would have given it -- the same
    /// `<scope>/<name>` scheme, just a shorter `scope`. Without this, a
    /// standing agent started before a scope's identity became its path
    /// looks gone the first time this daemon starts under the new scheme,
    /// and gets started a second time right next to the one already running.
    /// Self-healing rather than permanent: once this has run for a session,
    /// `AgentSession::id_for(canonical_scope, name)` is the only id it has,
    /// and every future lookup finds it on the first try.
    ///
    /// Instance 1 only: nothing was ever written under an old id with a `#n`.
    async fn existing_agent(&self, canonical_scope: &str, name: &str) -> Result<Option<AgentSession>> {
        let id = AgentSession::id_for(canonical_scope, name);
        if let Some(found) = self.state.agents.get_agent(&id).await? {
            return Ok(Some(found));
        }
        let Some(legacy_id) = AgentSession::legacy_id_for(canonical_scope, name) else {
            return Ok(None);
        };
        let Some(mut legacy) = self.state.agents.get_agent(&legacy_id).await? else {
            return Ok(None);
        };
        tracing::info!(
            from = %legacy_id,
            to = %id,
            "migrating a standing agent onto its scope's current identity"
        );
        legacy.id = id;
        legacy.scope = canonical_scope.to_string();
        self.state.agents.put_agent(&legacy).await?;
        let _ = self.state.agents.delete_agent(&legacy_id).await;
        Ok(Some(legacy))
    }

    /// Bring a declared standing agent up: every instance its declaration
    /// wants that is not already live (`#329`). Idempotent: an instance already
    /// live is left as it is rather than started twice. Answers the lowest
    /// instance -- instance 1, for every declaration that has one -- and, if an
    /// instance would not start, the first such error once every other has
    /// had its chance.
    pub async fn start_agent(&self, scope: &str, name: &str) -> Result<AgentSession> {
        let factory = self.wiring.snapshot();
        let scope = factory.scope(scope)?.name.clone();
        let decl = self.declared(&scope, name)?;
        let mut first = None;
        let mut failed = None;
        for instance in 1..=decl.instance_count() {
            match self.start_instance(&scope, name, instance).await {
                Ok(agent) => {
                    first.get_or_insert(agent);
                }
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        match (failed, first) {
            (Some(e), _) => Err(e),
            (None, Some(agent)) => Ok(agent),
            (None, None) => Err(FactoryError::BadRequest(format!("{name:?} in {scope:?} has no instance to start"))),
        }
    }

    /// Bring one instance of a declared standing agent up. Idempotent: an
    /// instance already live is returned as it is rather than started twice.
    /// Waits for anything else in the middle of that instance -- a restart,
    /// say -- and decides only once it has it to itself.
    pub async fn start_instance(&self, scope: &str, name: &str, instance: u32) -> Result<AgentSession> {
        let scope = self.wiring.snapshot().scope(scope)?.name.clone();
        let _held = self.state.lifecycle.hold(&AgentSession::instance_id(&scope, name, instance.max(1))).await;
        self.start_instance_held(&scope, name, instance, None).await
    }

    /// `start_instance`, for a caller already holding the instance -- and,
    /// for a restart, on the conversation `resume` names.
    async fn start_instance_held(
        &self,
        scope: &str,
        name: &str,
        instance: u32,
        resume: Option<Resume>,
    ) -> Result<AgentSession> {
        let factory = self.wiring.snapshot();
        // Canonical from here down, whatever the caller typed -- a bare name
        // from before a scope's identity became its path still resolves
        // (`Factory::scope`'s fallback), and a session started from it must
        // land under the same id reconciliation and the occupancy chart both
        // expect.
        let scope = factory.scope(scope)?.name.clone();
        let scope = scope.as_str();
        let instance = instance.max(1);

        let decl = self.declared(scope, name)?;
        if !decl.lifetime.is_standing() {
            return Err(FactoryError::BadRequest(format!(
                "{name:?} in {scope:?} is a task agent; start a task with it instead"
            )));
        }
        // One above the count would be drained the moment the supervisor saw
        // it, so it is never started: the count is `scale`'s to change.
        if instance > decl.instance_count() {
            return Err(FactoryError::BadRequest(format!(
                "{name:?} in {scope:?} keeps {} instance(s); #{instance} is not one of them. \
                 `factory agent scale {} {} {instance}` keeps that many",
                decl.instance_count(),
                AgentSession::quoted_id(scope),
                AgentSession::quoted_id(name),
            )));
        }

        let existing = if instance == 1 {
            self.existing_agent(scope, name).await?
        } else {
            self.state.agents.get_agent(&AgentSession::instance_id(scope, name, instance)).await?
        };
        if let Some(existing) = &existing {
            if existing.state.is_live() && self.agent_alive(existing).await {
                return Ok(existing.clone());
            }
        }
        // What this instance was chosen to run on is its own, and is what the
        // declaration means for it from here down.
        let assigned_harness = existing.as_ref().and_then(|a| a.assigned_harness.clone());
        let decl = decl.running(assigned_harness.as_ref());
        // A role is the declaration's: instance 1 holds it, the others wear it.
        let assigned_role = if instance == 1 {
            existing.and_then(|a| a.assigned_role)
        } else {
            self.state
                .agents
                .get_agent(&AgentSession::id_for(scope, name))
                .await?
                .and_then(|a| a.assigned_role)
        };

        let runtime_name_ = self.runtime_for(scope);
        let adapter = self.wiring.registry().agent(&decl.harness)?;
        let runtime = self.wiring.registry().runtime(&runtime_name_)?;
        let cwd = factory.scope_path(scope)?;
        if !cwd.is_dir() {
            return Err(FactoryError::BadRequest(format!(
                "scope {scope:?} points at {}, which is not a directory",
                cwd.display()
            )));
        }

        let mut agent = AgentSession::new(
            scope,
            name,
            &decl.harness,
            &runtime_name_,
            decl.lifetime,
            decl.role.clone(),
        )
        .as_instance(instance);
        // A role somebody gave this agent outlives the session it was given in.
        agent.assigned_role = assigned_role;
        agent.role = agent.role_with(&decl.role);
        agent.assigned_harness = assigned_harness;
        // A fresh token each time it comes up: an old session's token must not
        // still speak for the agent that replaced it.
        let identity = factory_core::new_token();
        agent.token = Some(identity.clone());
        agent.state = AgentState::Starting;
        agent.started_at = Utc::now();
        agent.error = None;
        agent.conversation = resume.as_ref().map(|r| r.conversation.clone());
        agent.resumed = agent.conversation.clone();
        agent.provider_account = factory.config.infrastructure.provider_account(Some(&decl), &decl.harness);
        self.state.agents.put_agent(&agent).await?;
        self.wiring.bus().publish(Event::AgentUpdated {
            agent: agent.clone(),
        });

        // Resolved the same way `caller_for` resolves it for every other
        // request, and only after the row above is written, so this reads
        // back the role the access check will actually apply rather than
        // whatever the agent was wearing before this start.
        let role = self.effective_role(scope, name).await;
        let role = self.wiring.roles_for(scope).get(&role).cloned();

        // No task: a standing agent is started to be there, and is told
        // nothing about one -- but it still gets the guide to Factory itself,
        // including which frameworks its scope is committed to (a permanent
        // agent gets this exactly once, at start, the same as its role).
        let policy_frameworks = self.wiring.policy_frameworks(scope);
        let ctx = AgentContext {
            scope: scope.to_string(),
            agent_name: name.to_string(),
            cwd: cwd.clone(),
            factory_bin: self.wiring.factory_bin().to_path_buf(),
            socket: factory.socket_path(),
            callback_url: None,
            guides_dir: factory.guides_dir(),
            task: None,
            identity_token: Some(identity),
            role,
            policy_frameworks,
            goal: None,
            // The quality block is a task run's: judging a scope's
            // scenarios reads metrics and evidence as of the dispatch, and a
            // standing agent's guide is written once and kept for its whole
            // life, so any status in it would soon be a stale claim.
            quality: Vec::new(),
            // How its own work is kept as tasks (`#476`): agreed at its
            // start, because a session keeps the guide it began with. The
            // daemon still asks the declaration on every call.
            own_work: Some(OwnWork {
                track: if adapter.tracks_own_work() { decl.track_work() } else { TrackWork::Off },
                instance,
            }),
        };

        // `#340`: a standing codex agent whose model the backend does not
        // serve to the installed client would sit at an HTTP 400 on the first
        // thing it is asked; it fails to start instead, saying why.
        if let Err(e) = self.codex_model_gate(scope, name, &decl.harness, agent.assigned_harness.as_ref()).await {
            return self.mark_agent_failed(agent, e).await;
        }
        let mut launch = match adapter.launch_spec(&ctx).await {
            Ok(l) => l,
            Err(e) => return self.mark_agent_failed(agent, e).await,
        };
        // Ahead of everything else, as a run's `--continue` puts them: codex's
        // `resume <id>` is a subcommand, which has to lead.
        if let Some(resume) = &resume {
            launch.args.splice(0..0, resume.args.iter().cloned());
        }
        append_declared_args(&mut launch, Some(&decl));

        let session = match runtime
            .start(&StartRequest {
                id: agent.id.clone(),
                scope: scope.to_string(),
                name: runtime_name(scope, name, instance),
                // The tab says which one it is once there is more than one.
                label: match instance {
                    1 => name.to_string(),
                    n => format!("{name} #{n}"),
                },
                cwd,
                launch,
            })
            .await
        {
            Ok(s) => s,
            Err(e) => return self.mark_agent_failed(agent, e).await,
        };

        agent.attach = runtime.attach_command(&session);
        agent.session = Some(session);
        // A new session, even when herdr gives it the pane id of the last one.
        if let Ok(mut labelled) = self.state.labelled.lock() {
            labelled.remove(&agent.id);
        }
        self.write_owner(&agent).await;
        agent.state = AgentState::Ready;
        agent.last_seen_at = Utc::now();
        self.state.agents.put_agent(&agent).await?;
        self.wiring.bus().publish(Event::AgentUpdated {
            agent: agent.clone(),
        });
        tracing::info!(agent = %agent.id, "standing agent is up");
        Ok(agent)
    }

    /// Write on a standing agent's session whose it is (`#468`), once for
    /// each session: a daemon that takes one over does not know whether an
    /// older one did.
    async fn write_owner(&self, agent: &AgentSession) {
        let Some(session) = &agent.session else { return };
        let written = |labelled: &std::collections::HashMap<String, String>| labelled.get(&agent.id) == Some(&session.handle);
        if self.state.labelled.lock().is_ok_and(|labelled| written(&labelled)) {
            return;
        }
        let Ok(runtime) = self.wiring.registry().runtime(&session.runtime) else { return };
        if write_labels(&*runtime, session, &owner_labels(&agent.scope, &agent.name, None)).await {
            if let Ok(mut labelled) = self.state.labelled.lock() {
                labelled.insert(agent.id.clone(), session.handle.clone());
            }
        }
    }

    async fn mark_agent_failed(
        &self,
        mut agent: AgentSession,
        e: FactoryError,
    ) -> Result<AgentSession> {
        agent.state = AgentState::Gone;
        agent.error = Some(e.to_string());
        agent.session = None;
        let _ = self.state.agents.put_agent(&agent).await;
        self.wiring.bus().publish(Event::AgentUpdated { agent });
        Err(e)
    }

    /// Stop a standing agent and leave it stopped. Nothing restarts it until
    /// somebody asks, not even a permanent one -- otherwise the button would
    /// do nothing anybody could see. One instance: the one `id` names; the
    /// others keep running. Who asked is kept on the row while it stays
    /// down, and journaled (`#330`).
    pub async fn stop_agent(&self, id: &str, asker: &Asker) -> Result<AgentSession> {
        let id = self.require_agent(id).await?.id;
        let _held = self.state.lifecycle.hold(&id).await;
        let mut agent = self.require_agent(&id).await?;
        let used = self.read_usage(&agent).await;
        if let Some(session) = &agent.session {
            if let Ok(runtime) = self.wiring.registry().runtime(&session.runtime) {
                let _ = runtime.stop(session).await;
            }
        }
        self.note_last_usage(used);
        agent.session = None;
        agent.attach = None;
        agent.token = None;
        agent.state = AgentState::Stopped;
        agent.stopped_by = Some(asker.by.clone());
        agent.stopped_at = Some(Utc::now());
        agent.last_seen_at = Utc::now();
        self.state.agents.put_agent(&agent).await?;
        self.wiring.bus().publish(Event::AgentUpdated {
            agent: agent.clone(),
        });
        self.observe(&agent.id, &agent.scope, &agent.name, RuntimeStatus::Gone);
        self.state.attention.forget(&agent.id);
        self.asked(asker, "stopped", &agent.id, &agent.scope, &agent.name, format!("{} stopped by {}", agent.id, asker.by));
        tracing::info!(agent = %agent.id, by = %asker.by, "standing agent stopped");
        Ok(agent)
    }

    /// Bring a standing agent up because somebody asked (`#330`): one
    /// instance, or every instance it keeps -- a stopped one included, since
    /// asking is what a stopped one waits for. Journaled with who asked.
    pub async fn start_asked(
        &self,
        scope: &str,
        name: &str,
        instance: Option<u32>,
        asker: &Asker,
    ) -> Result<AgentSession> {
        let started = match instance {
            Some(instance) => self.start_instance(scope, name, instance).await,
            None => self.start_agent(scope, name).await,
        };
        let canonical = self.wiring.snapshot().scope(scope).map(|s| s.name.clone()).unwrap_or_else(|_| scope.to_string());
        let (subject, what) = match instance {
            Some(instance) => (AgentSession::instance_id(&canonical, name, instance), String::new()),
            None => (AgentSession::id_for(&canonical, name), " (every instance it keeps)".to_string()),
        };
        let (action, message) = match &started {
            Ok(_) => ("started", format!("{subject} started by {}{what}", asker.by)),
            Err(e) => ("start_refused", format!("{subject} asked to start by {}{what}, and it did not: {e}", asker.by)),
        };
        self.asked(asker, action, &subject, &canonical, name, message);
        started
    }

    /// `factory agent restart <id>`: stop one standing instance and start it
    /// again from its declaration as it reads now -- the harness installed
    /// now, the args declared now -- back on the harness conversation it was
    /// in. Holds the instance throughout, so nothing else (the supervisor
    /// least of all) starts it in between. Journaled with who asked, the
    /// session it left, the one it came back on, and the conversation.
    ///
    /// Refused with nothing stopped while it is worth something to somebody
    /// (`kept_up_by`), and refused without a conversation to resume unless
    /// `fresh`; the conversation found is written on its row before
    /// anything is stopped either way.
    pub async fn restart_asked(&self, id: &str, fresh: bool, asker: &Asker) -> Result<Restarted> {
        let found = self.require_agent(id).await?;
        let mut stopped = false;
        let restarted = {
            let _held = self.state.lifecycle.hold(&found.id).await;
            self.restart_held(&found.id, RestartHow { fresh, ..Default::default() }, asker, &mut stopped).await
        };
        let (action, message) = match &restarted {
            Ok(r) => (
                "restarted",
                format!(
                    "{} restarted by {}: session {} -> {}; {}",
                    found.id,
                    asker.by,
                    r.previous_session,
                    r.agent.session.as_ref().map(|s| s.handle.as_str()).unwrap_or("none"),
                    match (&r.conversation, &r.left, &r.empty) {
                        (Some(conversation), _, _) => format!("resumed conversation {conversation}"),
                        (None, Some(left), _) => format!("fresh conversation, leaving {left}"),
                        (None, None, Some(empty)) => format!("fresh conversation, {empty} had nothing said in it"),
                        (None, None, None) => "fresh conversation, none was known".to_string(),
                    }
                ),
            ),
            // Refused is nothing touched; failed is stopped and not back up.
            Err(e) => (
                if stopped { "restart_failed" } else { "restart_refused" },
                format!("{} asked to restart by {}, and it did not: {e}", found.id, asker.by),
            ),
        };
        self.asked(asker, action, &found.id, &found.scope, &found.name, message);
        restarted
    }

    async fn refuse_if_busy(&self, agent: &AgentSession, how: &RestartHow) -> Result<()> {
        let kept = if how.force { None } else { self.kept_up_by(agent).await };
        let Some(why) = kept else { return Ok(()) };
        let detail = match why {
            KeptUp::Attached => self
                .state
                .attention
                .presence(&agent.id)
                .map(|(how, ago)| how.words(ago))
                .unwrap_or_else(|| why.words().to_string()),
            _ => why.words().to_string(),
        };
        let next = match how.choice {
            Some(_) => "switch it once it is idle, or with `--force`",
            None => "restart it once it is idle",
        };
        Err(FactoryError::BadRequest(format!("{} is busy: {detail}. Nothing was stopped; {next}", agent.id)))
    }

    async fn restart_held(&self, id: &str, how: RestartHow, asker: &Asker, stopped: &mut bool) -> Result<Restarted> {
        // Read again now that it is held: whatever was on file before the
        // wait is not what is on file now.
        let mut agent = self.require_agent(id).await?;
        let quoted = AgentSession::quoted_id(&agent.id);
        let decl = self.declared(&agent.scope, &agent.name)?;
        if !decl.lifetime.is_standing() {
            return Err(FactoryError::BadRequest(format!("{} is a task agent; it has no standing session to restart", agent.id)));
        }
        if !agent.declared || agent.instance > decl.instance_count() {
            return Err(FactoryError::BadRequest(format!(
                "{} is not one of the {} instance(s) its declaration keeps: it goes once it is idle, and nothing restarts it",
                agent.id,
                decl.instance_count()
            )));
        }
        let session = match &agent.session {
            Some(session) if agent.state.is_live() => session.clone(),
            _ => {
                return Err(FactoryError::BadRequest(format!(
                    "{} is {}: there is no session to restart. `factory agent start {quoted}` brings it up",
                    agent.id,
                    agent.state.as_str()
                )))
            }
        };

        // Worth something to somebody: left exactly as it is. The word
        // `busy` is what a caller retrying on its next tick looks for.
        self.refuse_if_busy(&agent, &how).await?;
        if !self.agent_alive(&agent).await {
            return Err(FactoryError::BadRequest(format!(
                "{}'s session is already gone; there is nothing to restart. `factory agent start {quoted}` brings it up",
                agent.id
            )));
        }

        // What it comes back on: what was just chosen for it, or what it was
        // chosen to run on before, or the declaration as it is.
        let chosen = how.choice.as_ref().unwrap_or(&agent.assigned_harness).clone();
        let decl = decl.running(chosen.as_ref());

        // Everything the start will need, asked before anything is stopped:
        // a restart that cannot come back up must not take the old one down.
        let factory = self.wiring.snapshot();
        let adapter = self.wiring.registry().agent(&decl.harness)?;
        let runtime = self.wiring.registry().runtime(&session.runtime)?;
        self.wiring.registry().runtime(&self.runtime_for(&agent.scope))?;
        let cwd = factory.scope_path(&agent.scope)?;
        if !cwd.is_dir() {
            return Err(FactoryError::BadRequest(format!(
                "scope {:?} points at {}, which is not a directory; nothing was stopped",
                agent.scope,
                cwd.display()
            )));
        }
        self.codex_model_gate(&agent.scope, &agent.name, &decl.harness, chosen.as_ref()).await?;
        if let Some(probe) = adapter.health_probe() {
            let config = factory.config.daemon.harness_health.clone();
            let harness = crate::harness_health::harness_name(&probe);
            if let crate::harness_health::Verdict::Unhealthy { problem, .. } = self.state.harness.check(&harness, &probe, &config, false).await {
                return Err(FactoryError::BadRequest(format!(
                    "{harness} does not start ({problem}); {} was left running on the one it has",
                    agent.id
                )));
            }
        }

        // Which conversation it is in, written down before anything stops.
        // One leaving its harness leaves a conversation of that harness.
        let leaving = how.choice.is_some().then(|| self.wiring.registry().agent(&agent.agent).ok()).flatten();
        let found = match &leaving {
            Some(old) => self.conversation_of(&agent, &agent.agent, &session, runtime.as_ref(), old.as_ref()).await,
            None => self.conversation_of(&agent, &decl.harness, &session, runtime.as_ref(), adapter.as_ref()).await,
        };
        let conversation = match &found {
            Found::In(conversation) => Some(conversation.clone()),
            Found::Empty(_) | Found::Unknown(_) => None,
        };
        if conversation.is_some() && agent.conversation != conversation {
            agent.conversation = conversation.clone();
            self.state.agents.put_agent(&agent).await?;
            self.wiring.bus().publish(Event::AgentUpdated { agent: agent.clone() });
        }
        let resume = match (&found, how.fresh) {
            (_, true) => None,
            (Found::In(conversation), false) => match adapter.resume_spec(conversation) {
                Some(spec) => Some(Resume { args: spec.args, conversation: conversation.clone() }),
                None => {
                    return Err(FactoryError::BadRequest(format!(
                        "{} is in conversation {conversation}, but the {} adapter declares no way to resume one; nothing was \
                         stopped. `factory agent restart {quoted} --fresh` restarts it on a new conversation",
                        agent.id, decl.harness
                    )))
                }
            },
            // Nothing said in it, so nothing a resume could open and nothing
            // a fresh start loses.
            (Found::Empty(_), false) => None,
            (Found::Unknown(unknown), false) => {
                return Err(FactoryError::BadRequest(format!(
                    "no conversation is known for {} ({unknown}); nothing was stopped. \
                     `factory agent restart {quoted} --fresh` restarts it on a new conversation",
                    agent.id
                )))
            }
        };
        let empty = match found {
            Found::Empty(conversation) => Some(conversation),
            Found::In(_) | Found::Unknown(_) => None,
        };

        let used = self.read_usage(&agent).await;
        // Asking took a moment, and somebody may have given it work in it.
        self.refuse_if_busy(&agent, &how).await?;
        // Down, and confirmed down: two processes on one conversation is the
        // one thing a restart must never make, and a runtime that adopts a
        // session by name would hand a start the one still closing.
        let stop = runtime.stop(&session).await;
        // A stop that errored with the session still there changed nothing:
        // that is a refusal, not a failure.
        *stopped = stop.is_ok();
        if !self.gone(runtime.as_ref(), &session).await {
            let why = match stop {
                Err(e) => format!("its session would not stop ({e}); it was left as it was"),
                Ok(()) => {
                    self.note_last_usage(used);
                    // Asked to stop and not seen to go: left down, and saying
                    // so, rather than started on a conversation that may
                    // still be open.
                    agent.state = AgentState::Stopped;
                    agent.stopped_by = Some(asker.by.clone());
                    agent.stopped_at = Some(Utc::now());
                    agent.error = Some(format!(
                        "a restart stopped its session and could not see it go within {}s; left stopped so nothing \
                         opens its conversation twice",
                        RESTART_STOP_WAIT.as_secs()
                    ));
                    agent.session = None;
                    agent.attach = None;
                    agent.token = None;
                    self.state.agents.put_agent(&agent).await?;
                    self.wiring.bus().publish(Event::AgentUpdated { agent: agent.clone() });
                    format!(
                        "its session did not go within {}s of being stopped, so it was left stopped. \
                         `factory agent start {quoted}` brings it up",
                        RESTART_STOP_WAIT.as_secs()
                    )
                }
            };
            return Err(FactoryError::BadRequest(format!("{} was not restarted: {why}", agent.id)));
        }
        // Gone, however the stop answered: from here a failure is a failure.
        *stopped = true;
        self.note_last_usage(used);
        self.observe(&agent.id, &agent.scope, &agent.name, RuntimeStatus::Gone);
        // Written only now, so a refusal above leaves the old choice standing;
        // and before the start, which reads it from here.
        if how.choice.is_some() {
            agent.assigned_harness = chosen;
            self.state.agents.put_agent(&agent).await?;
        }

        let resumed = resume.as_ref().map(|r| r.conversation.clone());
        let started = self.start_instance_held(&agent.scope, &agent.name, agent.instance, resume).await.map_err(|e| {
            FactoryError::BadRequest(format!(
                "{} was stopped and did not come back up: {e}{}",
                agent.id,
                resumed.as_deref().map(|c| format!(" (its conversation was {c})")).unwrap_or_default()
            ))
        })?;
        tracing::info!(agent = %started.id, conversation = ?resumed, by = %asker.by, "standing agent restarted");
        Ok(Restarted {
            agent: started.redacted(),
            left: if resumed.is_none() { conversation } else { None },
            conversation: resumed,
            empty,
            previous_session: session.handle,
        })
    }

    /// `factory agent harness <id>`: put one instance on a harness and model
    /// of its own, or back on its declaration's. One that is up is stopped
    /// and started again on them, always on a new conversation -- none moves
    /// from one harness to another -- and its other instances are not touched.
    /// Journaled with who asked and the conversation left behind.
    ///
    /// Everything a restart asks before it stops anything is asked here too,
    /// of the harness it is going to. While it is worth something to somebody
    /// (`kept_up_by`) it is refused unless `force`: a page that has shown what
    /// would be lost and been told to go ahead.
    pub async fn choose_harness(
        &self,
        id: &str,
        choice: Option<HarnessChoice>,
        force: bool,
        asker: &Asker,
    ) -> Result<HarnessChosen> {
        let found = self.require_agent(id).await?;
        let mut stopped = false;
        let chosen = {
            let _held = self.state.lifecycle.hold(&found.id).await;
            self.choose_harness_held(&found.id, choice, force, asker, &mut stopped).await
        };
        let (action, message) = match &chosen {
            Ok(c) if !c.changed => return chosen,
            Ok(c) => ("harness_chosen", format!("{}, asked by {}", c.summary(), asker.by)),
            Err(e) => (
                if stopped { "harness_failed" } else { "harness_refused" },
                format!("{} asked onto another harness or model by {}, and it did not go: {e}", found.id, asker.by),
            ),
        };
        self.asked(asker, action, &found.id, &found.scope, &found.name, message);
        chosen
    }

    async fn choose_harness_held(
        &self,
        id: &str,
        choice: Option<HarnessChoice>,
        force: bool,
        asker: &Asker,
        stopped: &mut bool,
    ) -> Result<HarnessChosen> {
        let mut agent = self.require_agent(id).await?;
        let decl = self.declared(&agent.scope, &agent.name)?;
        if !decl.lifetime.is_standing() {
            return Err(FactoryError::BadRequest(format!(
                "{} is a task agent; what its runs start on is its declaration's `harness:` and `args:`",
                agent.id
            )));
        }
        let choice = self.checked_choice(&decl, choice)?;
        let running = decl.running(choice.as_ref());
        let mut chosen = HarnessChosen {
            agent: agent.redacted(),
            harness: running.harness.clone(),
            model: running.model(),
            chosen: choice.is_some(),
            changed: agent.assigned_harness != choice,
            restarted: false,
            left: None,
        };
        if !chosen.changed {
            return Ok(chosen);
        }
        if agent.state.is_live() && self.agent_alive(&agent).await {
            let how = RestartHow { fresh: true, force, choice: Some(choice) };
            let restarted = self.restart_held(&agent.id, how, asker, stopped).await?;
            chosen.agent = restarted.agent;
            chosen.restarted = true;
            chosen.left = restarted.left;
            return Ok(chosen);
        }
        // Not up: nothing to replace. It is on them whenever it next starts,
        // and one a person stopped stays stopped.
        self.codex_model_gate(&agent.scope, &agent.name, &running.harness, choice.as_ref()).await?;
        agent.assigned_harness = choice;
        self.state.agents.put_agent(&agent).await?;
        self.wiring.bus().publish(Event::AgentUpdated { agent: agent.clone() });
        chosen.agent = agent.redacted();
        Ok(chosen)
    }

    /// A choice as it is kept: trimmed, on a harness this instance has that
    /// talks to a model, and `None` when it is what the declaration says
    /// anyway -- so that one follows the config when that changes.
    fn checked_choice(&self, decl: &ScopeAgent, choice: Option<HarnessChoice>) -> Result<Option<HarnessChoice>> {
        let Some(choice) = choice else {
            return Ok(None);
        };
        let harness = choice.harness.trim().to_string();
        let model = choice.model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        if !self.wiring.registry().agent(&harness)?.uses_model() {
            return Err(FactoryError::BadRequest(format!(
                "{harness:?} talks to no model, so a standing agent cannot be put on it"
            )));
        }
        // It becomes an argument: a value that reads as a flag would be one.
        if let Some(model) = &model {
            if model.starts_with('-') || model.chars().any(char::is_control) {
                return Err(FactoryError::BadRequest(format!("{model:?} is not the name of a model")));
            }
        }
        if harness == decl.harness && model == decl.model() {
            return Ok(None);
        }
        Ok(Some(HarnessChoice { harness, model }))
    }

    /// The models `harness` can be started with, asked of it now. A harness
    /// that cannot say is an answer with none and why: a person can still
    /// type one.
    pub async fn harness_models(&self, harness: &str) -> Result<HarnessModels> {
        let mut answer = HarnessModels { harness: harness.to_string(), models: Vec::new(), note: None };
        match self.wiring.registry().agent(harness)?.model_source() {
            ModelSource::Unknown => answer.note = Some(format!("{harness} does not say which models it has")),
            ModelSource::Named(names) => answer.models = names.iter().map(|name| name.to_string()).collect(),
            ModelSource::Command { command, read } => match crate::harness_health::output_of(command, MODELS_TIMEOUT).await {
                Ok(printed) => {
                    answer.models = read(&printed);
                    if answer.models.is_empty() {
                        answer.note = Some(format!("{harness} listed no models"));
                    }
                }
                Err(why) => answer.note = Some(why),
            },
        }
        Ok(answer)
    }

    /// What a session has used so far, by L2's word, or why nobody can say.
    pub(crate) async fn usage_of(&self, session: &SessionRef) -> std::result::Result<SessionUsage, String> {
        match self.wiring.facts().get::<factory_kernel::SessionUsageFact>(session).await {
            Ok(factory_kernel::SessionUsageFact(told)) => {
                told.value.ok_or_else(|| told.unknown.unwrap_or_else(|| "no reason given".into()))
            }
            Err(e) => Err(e.to_string()),
        }
    }

    /// What a live instance's session has used so far, for the cost ledger
    /// (#467). `None` when there is nothing to ask: no session up, or a
    /// harness that starts no model.
    async fn read_usage(&self, agent: &AgentSession) -> Option<StandingAgentUsage> {
        let session = agent.session.as_ref()?;
        if !self.uses_a_model(agent) {
            return None;
        }
        let adapter = self.wiring.registry().agent(&agent.agent).ok();
        let at = Utc::now();
        let mut usage = match self.wiring.facts().get::<factory_kernel::SessionUsageFact>(session).await {
            Ok(factory_kernel::SessionUsageFact(told)) => told,
            Err(e) => Observed::unknown("none", e.to_string()),
        };
        // An answer with no conversation in it is "nothing used" only when
        // the harness itself says nothing was said yet.
        let names_none = |used: &SessionUsage| used.sessions.iter().all(|s| s.is_process_placeholder());
        if usage.value.as_ref().is_some_and(names_none) {
            usage = match adapter {
                Some(adapter) if self.nothing_said(session, adapter.as_ref()).await => {
                    Observed::known(usage.source, SessionUsage::nothing())
                }
                _ => {
                    let reason = format!("the {} observer names no conversation in its session", usage.source);
                    Observed::unknown(usage.source, reason)
                }
            };
        }
        Some(self.usage_reading(agent, at, usage))
    }

    /// The same for whoever must not wait long: a late answer is unknown.
    async fn read_usage_briefly(&self, agent: &AgentSession) -> Option<StandingAgentUsage> {
        match tokio::time::timeout(BRIEF_USAGE_WAIT, self.read_usage(agent)).await {
            Ok(reading) => reading,
            Err(_) => {
                let late = Observed::unknown("none", "its last use was not read in time before its session was ended");
                Some(self.usage_reading(agent, Utc::now(), late))
            }
        }
    }

    fn usage_reading(&self, agent: &AgentSession, at: chrono::DateTime<Utc>, usage: Observed<SessionUsage>) -> StandingAgentUsage {
        // A session from before the account was written down at its start: by
        // what its declaration says now.
        let provider_account = agent.provider_account.clone().or_else(|| {
            let declared = self.declared(&agent.scope, &agent.name).ok();
            let running = declared.map(|declared| declared.running(agent.assigned_harness.as_ref()));
            self.wiring.snapshot().config.infrastructure.provider_account(running.as_ref(), &agent.agent)
        });
        StandingAgentUsage {
            subject: agent.id.clone(),
            scope: agent.scope.clone(),
            agent: agent.name.clone(),
            adapter: agent.agent.clone(),
            provider_account,
            started_at: agent.started_at,
            resumed: agent.resumed.clone(),
            at,
            ended: false,
            usage,
        }
    }

    async fn nothing_said(&self, session: &SessionRef, adapter: &dyn Agent) -> bool {
        let Ok(runtime) = self.wiring.registry().runtime(&session.runtime) else { return false };
        let Ok(processes) = runtime.processes(session).await else { return false };
        matches!(processes.iter().find_map(|p| adapter.live_conversation(p.pid)), Some(LiveConversation::Empty(_)))
    }

    /// Keep the reading taken right before a session was ended, for L4 to
    /// find: the session itself can no longer be asked.
    fn note_last_usage(&self, reading: Option<StandingAgentUsage>) {
        if let Some(reading) = reading {
            self.state.liveness.push_last_usage(StandingAgentUsage { ended: true, ..reading });
        }
    }

    /// Whether an instance is up on a harness that starts a model.
    fn uses_a_model(&self, agent: &AgentSession) -> bool {
        agent.state.is_live() && self.wiring.registry().agent(&agent.agent).map_or(true, |adapter| adapter.uses_model())
    }

    /// The same for a session that was up and is gone before anybody asked.
    fn note_gone_unread(&self, agent: &AgentSession) {
        if self.uses_a_model(agent) {
            let gone = Observed::unknown("none", "its session was gone before its last use could be read");
            self.note_last_usage(Some(self.usage_reading(agent, Utc::now(), gone)));
        }
    }

    /// What every session that is up has used by now. A few at a time: each
    /// may start a program, and a silent observer is waited for.
    pub(crate) async fn live_usage(&self) -> Vec<StandingAgentUsage> {
        use futures_util::StreamExt;
        let agents = self.state.agents.agents().await.unwrap_or_default();
        let asked = agents.into_iter().map(|agent| async move {
            let reading = self.read_usage(&agent).await?;
            // Whoever is ending this session has read it too, and theirs is
            // the last word: wait for them, and keep this one only when the
            // session is still up afterwards.
            let _held = self.state.lifecycle.hold(&agent.id).await;
            let now = self.state.agents.get_agent(&agent.id).await.ok().flatten();
            now.is_some_and(|now| now.state.is_live() && now.started_at == agent.started_at).then_some(reading)
        });
        futures_util::stream::iter(asked).buffer_unordered(USAGE_AT_ONCE).filter_map(|r| async { r }).collect().await
    }

    /// What one instance's session has used by now. `None` when it is not up,
    /// or runs on a harness that starts no model.
    pub(crate) async fn usage_now(&self, subject: &str) -> Result<Option<StandingAgentUsage>> {
        match self.state.agents.get_agent(subject).await? {
            Some(agent) => Ok(self.read_usage(&agent).await),
            None => Ok(None),
        }
    }

    /// The harness conversation a live instance is in, or why none is
    /// known. What its usage says this adapter was seen running as
    /// first -- the same reading a run's `--continue` resumes from -- and,
    /// failing that, what the harness itself keeps by the process id the
    /// runtime names. Never the latest conversation in a directory.
    async fn conversation_of(
        &self,
        agent: &AgentSession,
        harness: &str,
        session: &SessionRef,
        runtime: &dyn AgentRuntime,
        adapter: &dyn Agent,
    ) -> Found {
        // A conversation of the harness it is running is not one the harness
        // it is declared with now could open.
        if agent.agent != harness {
            return Found::Unknown(format!("it is running {}, and its declaration now names {harness}", agent.agent));
        }
        let mut unknown = Vec::new();
        match self.usage_of(session).await {
            Ok(usage) => match usage.session_for_adapter(harness) {
                Some(id) => return Found::In(id.to_string()),
                None => unknown.push(format!("its usage names no {harness} conversation")),
            },
            Err(why) => unknown.push(format!("its usage could not be read: {why}")),
        }
        match runtime.processes(session).await {
            Ok(processes) => match processes.iter().find_map(|p| adapter.live_conversation(p.pid)) {
                Some(LiveConversation::In(id)) => return Found::In(id),
                Some(LiveConversation::Empty(id)) => return Found::Empty(id),
                None => unknown.push(format!("no process in its session names a {harness} conversation")),
            },
            Err(e) => unknown.push(format!("its processes could not be read: {e}")),
        }
        Found::Unknown(unknown.join("; "))
    }

    /// Put the conversation a live instance is in now on its row, by the
    /// harness's own record of the process alone: a person moves to another
    /// one without Factory hearing of it, and asking what it used
    /// this often would cost far more. One nothing has been said in is none to
    /// come back to; a harness that does not say leaves the row as it was.
    async fn note_conversation(&self, agent: &mut AgentSession) {
        let Some(session) = &agent.session else { return };
        let registry = self.wiring.registry();
        let (Ok(runtime), Ok(adapter)) = (registry.runtime(&session.runtime), registry.agent(&agent.agent)) else {
            return;
        };
        let Ok(processes) = runtime.processes(session).await else { return };
        match processes.iter().find_map(|p| adapter.live_conversation(p.pid)) {
            Some(LiveConversation::In(id)) => agent.conversation = Some(id),
            Some(LiveConversation::Empty(_)) => agent.conversation = None,
            None => {}
        }
    }

    /// Whether a session the runtime was asked to stop is gone, asked until
    /// it says so or `RESTART_STOP_WAIT` is up. An error asking is not an
    /// answer.
    async fn gone(&self, runtime: &dyn AgentRuntime, session: &SessionRef) -> bool {
        let deadline = tokio::time::Instant::now() + RESTART_STOP_WAIT;
        loop {
            if matches!(runtime.status(session).await, Ok(RuntimeStatus::Gone)) {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }

    /// What stopping one instance now would cost somebody (`#330`), for the
    /// page to ask before it stops one: the same three things a scale-down
    /// never stops an instance for, each named. A person attached comes
    /// first.
    pub async fn stop_check(&self, id: &str) -> Result<StopCheck> {
        let agent = self.require_agent(id).await?;
        let live = agent.state.is_live();
        let mut reasons = Vec::new();
        if live {
            if let Some((how, ago)) = self.state.attention.presence(&agent.id) {
                reasons.push(StopReason { why: KeptUp::Attached, detail: how.words(ago) });
            }
            if let Some(why) = self.busy(&agent).await {
                reasons.push(StopReason { why, detail: why.words().to_string() });
            }
        }
        Ok(StopCheck { id: agent.id, instance: agent.instance, live, reasons })
    }

    /// Where `factory agent attach <id>` goes (`#330`): the runtime's own
    /// attach command for that instance's session, asked of the runtime now.
    /// A person is about to be in front of it, so that counts as attention
    /// for the next minute, and it is journaled with who asked. Refused,
    /// saying why, when the instance is not up or its runtime cannot name a
    /// command -- a shell pane has no named agent to attach to.
    pub async fn attach(&self, id: &str, asker: &Asker) -> Result<AttachTarget> {
        let agent = self.require_agent(id).await?;
        let quoted = AgentSession::quoted_id(&agent.id);
        let session = agent.session.as_ref().filter(|_| agent.state.is_live()).ok_or_else(|| {
            FactoryError::BadRequest(format!(
                "{} is {}: there is no session to attach to. `factory agent start {quoted}` brings it up",
                agent.id,
                agent.state.as_str()
            ))
        })?;
        let command = self
            .wiring
            .registry()
            .runtime(&session.runtime)
            .ok()
            .and_then(|runtime| runtime.attach_command(session))
            .or_else(|| agent.attach.clone())
            .ok_or_else(|| {
                FactoryError::BadRequest(format!(
                    "{}'s runtime names no command to attach to its session with -- a shell pane has no \
                     named agent. Open its terminal on the roster instead, or `factory agent output {quoted}`",
                    agent.id
                ))
            })?;
        self.state.attention.saw(&agent.id, Presence::Attach(asker.by.clone()));
        self.asked(
            asker,
            "attached",
            &agent.id,
            &agent.scope,
            &agent.name,
            format!("{} attached to by {}: {command}", agent.id, asker.by),
        );
        Ok(AttachTarget {
            argv: command.split_whitespace().map(str::to_string).collect(),
            command,
            id: agent.id,
            scope: agent.scope,
            name: agent.name,
            instance: agent.instance,
        })
    }

    /// The roster's per-instance view of what only L3 knows (`#330`): what
    /// the runtime last said each instance was doing, and how a person was
    /// last seen at it. Both read from L3's own memory -- the roster asks no
    /// runtime anything.
    pub fn decorate_instances(&self, scopes: &mut [factory_core::protocol::ScopeView]) {
        for scope in scopes {
            for agent in &mut scope.agents {
                for instance in &mut agent.instances {
                    let live = instance.state == AgentState::Ready.as_str() || instance.state == AgentState::Starting.as_str();
                    if !live {
                        continue;
                    }
                    // `unknown` says nothing a person could act on -- a
                    // shell pane is always that -- so it is left out.
                    instance.activity = self
                        .state
                        .liveness
                        .last_status(&instance.id)
                        .filter(|status| status != RuntimeStatus::Unknown.as_str());
                    instance.attended = self.state.attention.presence(&instance.id).map(|(how, ago)| how.words(ago));
                }
            }
        }
    }

    /// Give a standing agent a role, or take the given one away and let the
    /// config decide again.
    ///
    /// The session it is already in keeps running: a role is checked when the
    /// agent asks for something, not when it starts, so the new one holds from
    /// its next request. Only a person does this -- an agent that could hand
    /// itself a role would not be bounded by the one it has.
    ///
    /// A standing agent, because that is what has a row to remember it in. A
    /// task agent is whatever its scope declares for the length of one run, so
    /// its role is a question for the config. Every instance of it, whichever
    /// one `id` names: two instances of one declaration are the same agent,
    /// and must never be told two different things about what they may do.
    pub async fn set_agent_role(&self, id: &str, role: Option<Role>) -> Result<AgentSession> {
        let agent = self.require_agent(id).await?;
        if let Some(role) = &role {
            // The agent's own scope's roles: one defined in `projects/a` is
            // valid there and does not exist for an agent in `projects/b`.
            let roles = self.wiring.roles_for(&agent.scope);
            if !roles.contains(role) {
                return Err(FactoryError::BadRequest(format!(
                    "no role named {:?} in {}. The roles available there are: {}",
                    role.as_str(),
                    agent.scope,
                    roles.names().join(", ")
                )));
            }
        }
        let declared = self.role_of(&agent.scope, &agent.name);
        let mut answer = agent.clone();
        for listed in self.instances_of(&agent.scope, &agent.name).await? {
            // Held, and read again: a row written back from before a restart
            // finished would put its old session back.
            let _held = self.state.lifecycle.hold(&listed.id).await;
            let Some(mut row) = self.state.agents.get_agent(&listed.id).await? else {
                continue;
            };
            row.assigned_role = role.clone();
            row.role = row.role_with(&declared);
            row.last_seen_at = Utc::now();
            self.state.agents.put_agent(&row).await?;
            self.wiring.bus().publish(Event::AgentUpdated {
                agent: row.clone(),
            });
            if row.id == agent.id {
                answer = row;
            }
        }
        tracing::info!(agent = %answer.id, role = %answer.role, "role set");
        Ok(answer)
    }

    /// Type at an agent. This is how a person answers the prompt an agent is
    /// sitting on -- a trust dialog, a permission question -- without leaving
    /// the page.
    pub async fn agent_input(&self, id: &str, text: Option<&str>, keys: &[String]) -> Result<()> {
        let agent = self.require_agent(id).await?;
        let session = agent.session.as_ref().ok_or_else(|| {
            FactoryError::BadRequest(format!("{id} has no session to type into"))
        })?;
        self.state.attention.saw(&agent.id, Presence::Typed);
        let runtime = self.wiring.registry().runtime(&session.runtime)?;
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            runtime.send_text(session, text).await?;
        }
        if !keys.is_empty() {
            runtime.send_keys(session, keys).await?;
        }
        Ok(())
    }


    pub async fn agent_output(&self, id: &str, lines: u32) -> Result<String> {
        let agent = self.require_agent(id).await?;
        let Some(session) = &agent.session else {
            return Ok(String::new());
        };
        self.state.attention.saw(&agent.id, Presence::Transcript);
        let runtime = self.wiring.registry().runtime(&session.runtime)?;
        Ok(runtime.read(session, lines).await.unwrap_or_default())
    }

    /// One frame of a standing agent's screen. A runtime that cannot render one
    /// says so, and the caller shows the transcript instead.
    pub async fn agent_screen(&self, id: &str) -> Result<Option<Screen>> {
        let agent = self.require_agent(id).await?;
        let Some(session) = &agent.session else {
            return Ok(None);
        };
        self.state.attention.touch(&agent.id);
        let runtime = self.wiring.registry().runtime(&session.runtime)?;
        runtime.screen(session).await
    }

    /// The instance an id names. `scope/name` and `scope/name#1` are both
    /// instance 1 (`#330`); a `#n` that is not on file says which are.
    pub async fn require_agent(&self, id: &str) -> Result<AgentSession> {
        let canonical = AgentSession::canonical_id(id);
        if let Some(agent) = self.state.agents.get_agent(&canonical).await? {
            return Ok(agent);
        }
        let declaration = AgentSession::declaration_id(&canonical);
        let mut known: Vec<String> = self
            .state
            .agents
            .agents()
            .await?
            .into_iter()
            .filter(|a| AgentSession::id_for(&a.scope, &a.name) == declaration)
            .map(|a| a.id)
            .collect();
        known.sort();
        Err(FactoryError::TaskNotFound(if known.is_empty() || declaration == canonical {
            format!("agent {id}")
        } else {
            format!("agent {id}; {declaration} has {}", known.join(", "))
        }))
    }

    /// Is the session still there -- and, on the way past, write down what it
    /// was doing. The supervisor asks the runtime once per tick anyway, and
    /// that answer is the only record of liveness anyone will ever have.
    async fn agent_alive(&self, agent: &AgentSession) -> bool {
        let Some(session) = &agent.session else {
            return false;
        };
        let status = match self.wiring.registry().runtime(&session.runtime) {
            // A runtime that could not answer has not said the session is
            // gone; restarting on that would start a second instance beside
            // one that is still running.
            Ok(rt) => rt.status(session).await.unwrap_or(RuntimeStatus::Unknown),
            Err(_) => RuntimeStatus::Gone,
        };
        self.observe(&agent.id, &agent.scope, &agent.name, status);
        status != RuntimeStatus::Gone
    }

    /// What, if anything, stopping this instance now would cost somebody: a
    /// person who has it in front of them, a turn it is in the middle of, a
    /// question it is waiting on an answer to. L3's own observation only --
    /// the attention it has seen and the runtime's word on the session. A run
    /// is L4's and never comes into it: no run is ever given a standing
    /// agent's session.
    async fn kept_up_by(&self, agent: &AgentSession) -> Option<KeptUp> {
        if self.state.attention.attended(&agent.id) {
            return Some(KeptUp::Attached);
        }
        self.busy(agent).await
    }

    /// The runtime's word on whether an instance is in the middle of
    /// something: a turn, or a question it is waiting on an answer to.
    async fn busy(&self, agent: &AgentSession) -> Option<KeptUp> {
        let session = agent.session.as_ref()?;
        let status = match self.wiring.registry().runtime(&session.runtime) {
            Ok(rt) => rt.status(session).await.unwrap_or(RuntimeStatus::Unknown),
            Err(_) => RuntimeStatus::Unknown,
        };
        self.observe(&agent.id, &agent.scope, &agent.name, status);
        match status {
            RuntimeStatus::Working => Some(KeptUp::Working),
            RuntimeStatus::Blocked => Some(KeptUp::Blocked),
            _ => None,
        }
    }

    /// How many instances the declaration of `agent` wants now, if it still
    /// has one.
    fn wanted_count(&self, agent: &AgentSession) -> Option<u32> {
        let declared = self.declared(&agent.scope, &agent.name).ok()?;
        declared.lifetime.is_standing().then(|| declared.instance_count())
    }

    /// Above that count: left up by a scale-down because it was busy.
    fn is_surplus(&self, agent: &AgentSession) -> bool {
        self.wanted_count(agent).is_some_and(|count| agent.instance > count)
    }

    /// Take away an instance its declaration no longer wants, after a
    /// scale-down -- if nobody would lose anything by it: its session is
    /// closed and its row goes. One that `kept_up_by` says is still worth
    /// something stays exactly as it is, except that it is no longer declared
    /// (so nothing restarts it should it die), and the answer says why; the
    /// supervisor asks again on every tick, and it goes once it is idle.
    /// `None` once it is gone.
    async fn drain(&self, mut agent: AgentSession) -> Option<KeptUp> {
        if agent.state.is_live() {
            let mut kept = self.kept_up_by(&agent).await;
            let mut used = None;
            if kept.is_none() {
                used = self.read_usage_briefly(&agent).await;
                // Asking took a moment, and somebody may have given it work
                // in it, or scaled its agent up again and counted on it.
                if self.wanted_count(&agent).is_some_and(|count| agent.instance <= count) {
                    return Some(KeptUp::Wanted);
                }
                kept = self.kept_up_by(&agent).await;
            }
            if let Some(why) = kept {
                if agent.declared {
                    agent.declared = false;
                    let _ = self.state.agents.put_agent(&agent).await;
                    self.wiring.bus().publish(Event::AgentUpdated { agent: agent.clone() });
                    tracing::info!(agent = %agent.id, "surplus standing instance left up because {}", why.words());
                }
                return Some(why);
            }
            if let Some(session) = &agent.session {
                if let Ok(rt) = self.wiring.registry().runtime(&session.runtime) {
                    let _ = rt.stop(session).await;
                }
            }
            self.note_last_usage(used);
            self.observe(&agent.id, &agent.scope, &agent.name, RuntimeStatus::Gone);
        }
        let _ = self.state.agents.delete_agent(&agent.id).await;
        self.state.attention.forget(&agent.id);
        self.wiring.bus().publish(Event::AgentRemoved { id: agent.id.clone() });
        tracing::info!(agent = %agent.id, "surplus standing instance stopped");
        None
    }

    /// Line up what the config declares with what is actually still running,
    /// after a restart or a config change. Three different things can be true
    /// of each instance a declaration wants, and each needs its own answer;
    /// an instance above the count it wants is drained.
    pub async fn reconcile_agents(&self) {
        let factory = self.wiring.snapshot();
        let stored = self.state.agents.agents().await.unwrap_or_default();
        let mut seen = std::collections::BTreeSet::new();

        for scope in &factory.config.scopes {
            for decl in scope.standing_agents_with(&factory.config.daemon.foreman) {
                let name = decl.name();
                let wanted = decl.instance_count();
                for instance in 1..=wanted {
                    self.reconcile_instance(&scope.name, &decl, instance, &stored, &mut seen).await;
                }
                // Instances above the count: a scale-down made while this
                // daemon was not running, or a count lowered by hand. Highest
                // first, as a scale-down takes them.
                let mut surplus: Vec<&AgentSession> = stored
                    .iter()
                    .filter(|a| a.scope == scope.name && a.name == name && a.instance > wanted)
                    .collect();
                surplus.sort_by_key(|a| std::cmp::Reverse(a.instance));
                for extra in surplus {
                    seen.insert(extra.id.clone());
                    let _held = self.state.lifecycle.hold(&extra.id).await;
                    if let Ok(Some(extra)) = self.state.agents.get_agent(&extra.id).await {
                        self.drain(extra).await;
                    }
                }
            }
        }

        // A stored agent the config no longer declares. Its session is real and
        // nobody is tracking it any more, so close it rather than leave a pane
        // for somebody to find next week.
        for listed in stored {
            if seen.contains(&listed.id) {
                continue;
            }
            let _held = self.state.lifecycle.hold(&listed.id).await;
            let Ok(Some(agent)) = self.state.agents.get_agent(&listed.id).await else {
                continue;
            };
            tracing::warn!(agent = %agent.id, "no longer declared; closing its session");
            let used = self.read_usage_briefly(&agent).await;
            if let Some(session) = &agent.session {
                if let Ok(rt) = self.wiring.registry().runtime(&session.runtime) {
                    let _ = rt.stop(session).await;
                }
            }
            self.note_last_usage(used);
            let _ = self.state.agents.delete_agent(&agent.id).await;
            self.wiring.bus().publish(Event::AgentRemoved { id: agent.id });
        }
    }

    /// One instance a declaration wants, lined up with what is on file.
    async fn reconcile_instance(
        &self,
        scope: &str,
        decl: &ScopeAgent,
        instance: u32,
        stored: &[AgentSession],
        seen: &mut std::collections::BTreeSet<String>,
    ) {
        let name = decl.name();
        let id = AgentSession::instance_id(scope, &name, instance);
        // Only instance 1 can be on file under the id its scope's
        // pre-migration bare name would have given it.
        let legacy_id = (instance == 1).then(|| AgentSession::legacy_id_for(scope, &name)).flatten();
        seen.insert(id.clone());
        if let Some(lid) = &legacy_id {
            seen.insert(lid.clone());
        }
        // Held while it is lined up, and its own row read again once it is:
        // one restarted since `stored` was read is on a session `stored`
        // has never heard of.
        let _held = self.state.lifecycle.hold(&id).await;
        let current = self.state.agents.get_agent(&id).await.ok().flatten();

        // A session found under its canonical id first; failing that, under
        // the id its scope's pre-migration bare name would have given it --
        // rewritten onto the canonical one before anything below decides what
        // to do with it, so the "no longer declared" sweep after this never
        // sees the id it used to have and closes a session that just moved
        // house. `migrated_from` is only set when the row actually came from
        // the legacy lookup, so the cleanup below never deletes a row this
        // scope did not just claim.
        let mut migrated_from: Option<String> = None;
        let found = current.or_else(|| {
            legacy_id.as_deref().and_then(|lid| {
                stored.iter().find(|a| a.id == lid).map(|a| {
                    tracing::info!(
                        from = %lid, to = %id,
                        "migrating a standing agent onto its scope's current identity"
                    );
                    migrated_from = Some(lid.to_string());
                    let mut a = a.clone();
                    a.id = id.clone();
                    a.scope = scope.to_string();
                    a
                })
            })
        });

        match found {
            // Still there from before: adopt it rather than opening a second
            // session beside the one already running.
            Some(existing) if existing.state.is_live() && self.agent_alive(&existing).await => {
                let mut a = existing;
                a.declared = true;
                a.lifetime = decl.lifetime;
                a.role = a.role_with(&decl.role);
                a.last_seen_at = Utc::now();
                let _ = self.state.agents.put_agent(&a).await;
                tracing::info!(agent = %id, "adopted a standing agent that outlived the daemon");
            }
            // Known but not running. Start it if it is meant to start itself;
            // a stopped one stays stopped.
            Some(existing) => {
                self.note_gone_unread(&existing);
                let mut a = existing.clone();
                a.declared = true;
                a.lifetime = decl.lifetime;
                a.role = a.role_with(&decl.role);
                a.session = None;
                if a.state != AgentState::Stopped {
                    a.state = AgentState::Gone;
                }
                let _ = self.state.agents.put_agent(&a).await;
                if decl.autostart() && a.state != AgentState::Stopped {
                    self.bring_back_held(&existing, decl).await;
                }
            }
            // Never seen. Record it so the page can show it, and start it if
            // it wants starting.
            None => {
                let a = AgentSession::new(
                    scope,
                    &name,
                    &decl.harness,
                    &self.runtime_for(scope),
                    decl.lifetime,
                    decl.role.clone(),
                )
                .as_instance(instance);
                let _ = self.state.agents.put_agent(&a).await;
                if decl.autostart() {
                    self.autostart_held(scope, &name, instance).await;
                }
            }
        }

        if let Some(lid) = migrated_from {
            let _ = self.state.agents.delete_agent(&lid).await;
        }
    }

    /// Start an instance its holder found wanting one, saying so if it would
    /// not come up.
    async fn autostart_held(&self, scope: &str, name: &str, instance: u32) {
        if let Err(e) = self.start_instance_held(scope, name, instance, None).await {
            tracing::warn!(scope, name, instance, "could not start standing agent: {e}");
        }
    }

    /// Bring an instance back whose session went without anybody stopping it
    /// -- the host restarted, the harness died -- on the conversation it was
    /// last seen in. `was` is its row from before that was noticed, with the
    /// session it had. What that session left in the runtime is cleared away,
    /// unless a person has it in front of them.
    async fn bring_back_held(&self, was: &AgentSession, decl: &ScopeAgent) {
        match self.last_conversation(was, decl) {
            Some(resume) => self.resume_or_start_held(was, resume).await,
            None => self.autostart_held(&was.scope, &was.name, was.instance).await,
        }
        let Some(left) = was.session.as_ref().filter(|_| !self.state.attention.attended(&was.id)) else {
            return;
        };
        if let Ok(runtime) = self.wiring.registry().runtime(&left.runtime) {
            if let Err(e) = runtime.clear_remains(left).await {
                tracing::warn!(agent = %was.id, session = %left.handle, "could not clear away what its old session left: {e}");
            }
        }
    }

    /// How to open the conversation `was` was last seen in again. `None` when
    /// none is known, when it is not one its declared harness could open --
    /// and when it was not seen up for longer than `RESUME_PROVEN`: one its
    /// harness falls over on would otherwise be tried for ever, one
    /// short-lived session after another.
    fn last_conversation(&self, was: &AgentSession, decl: &ScopeAgent) -> Option<Resume> {
        let decl = decl.running(was.assigned_harness.as_ref());
        let conversation = was.conversation.clone().filter(|_| was.agent == decl.harness)?;
        if was.session.is_some() && was.last_seen_at - was.started_at < RESUME_PROVEN {
            tracing::warn!(agent = %was.id, conversation, "it went right after it came up; starting it on a new conversation");
            return None;
        }
        let args = self.wiring.registry().agent(&decl.harness).ok()?.resume_spec(&conversation)?.args;
        Some(Resume { args, conversation })
    }

    /// Start an instance on `resume`, or on a new conversation should that not
    /// come up. When neither does it is not the conversation that is wrong, so
    /// it stays on the row for the next try.
    async fn resume_or_start_held(&self, was: &AgentSession, resume: Resume) {
        let conversation = resume.conversation.clone();
        let Err(e) = self.start_instance_held(&was.scope, &was.name, was.instance, Some(resume)).await else {
            tracing::info!(agent = %was.id, conversation, "standing agent is back on its conversation");
            return;
        };
        tracing::warn!(agent = %was.id, conversation, "could not bring it back on its conversation, starting a new one: {e}");
        if let Err(e) = self.start_instance_held(&was.scope, &was.name, was.instance, None).await {
            tracing::warn!(agent = %was.id, "could not start standing agent: {e}");
            if let Ok(Some(mut agent)) = self.state.agents.get_agent(&was.id).await {
                agent.conversation = Some(conversation);
                let _ = self.state.agents.put_agent(&agent).await;
            }
        }
    }

    /// Line one declaration's instances up with the count its config now
    /// gives it, once `factory agent scale` has written that count (`#329`).
    ///
    /// Up: the instances it lacks are recorded, and handed back to be started
    /// when the agent is up already -- growing something that is running means
    /// more of it running -- or when it starts itself and nobody has stopped
    /// it. Down: the instances above the count are drained, highest first;
    /// one a person would lose something by is left up and named, never
    /// forced. The router starts what this hands back, in the background, the
    /// way a newly configured agent is started.
    pub async fn scale_agent(&self, scope: &str, name: &str, previous: u32) -> Result<(ScaleReport, Vec<u32>)> {
        let decl = self.declared(scope, name)?;
        let wanted = decl.instance_count();
        let rows = self.instances_of(scope, name).await?;
        let up_already = rows.iter().any(|a| a.state.is_live());
        let held_down = rows.iter().any(|a| a.state == AgentState::Stopped);
        let start = up_already || (decl.autostart() && !held_down);

        let mut report = ScaleReport {
            scope: scope.to_string(),
            name: name.to_string(),
            previous,
            wanted,
            warning: decl.no_slot_for_runs(scope, self.wiring.snapshot().scope(scope)?.max_sessions),
            ..ScaleReport::default()
        };
        let mut to_start = Vec::new();
        for instance in 1..=wanted {
            if let Some(row) = rows.iter().find(|a| a.instance == instance) {
                // Left up by an earlier scale-down and wanted again: it is
                // one of the count once more, restarted should it die.
                if !row.declared {
                    let mut row = row.clone();
                    row.declared = true;
                    self.state.agents.put_agent(&row).await?;
                    self.wiring.bus().publish(Event::AgentUpdated { agent: row });
                }
                continue;
            }
            let a = AgentSession::new(scope, name, &decl.harness, &self.runtime_for(scope), decl.lifetime, decl.role.clone())
                .as_instance(instance);
            self.state.agents.put_agent(&a).await?;
            self.wiring.bus().publish(Event::AgentUpdated { agent: a.clone() });
            if start {
                report.started.push(a.id.clone());
                to_start.push(instance);
            }
        }
        for listed in rows.iter().rev().filter(|a| a.instance > wanted) {
            let _held = self.state.lifecycle.hold(&listed.id).await;
            let Some(extra) = self.state.agents.get_agent(&listed.id).await? else {
                continue;
            };
            match self.drain(extra.clone()).await {
                None => report.stopped.push(extra.id.clone()),
                Some(why) => report.kept.push(kept(&extra, why)),
            }
        }
        report.up = self
            .instances_of(scope, name)
            .await?
            .iter()
            .filter(|a| a.state.is_live())
            .count() as u32;
        Ok((report, to_start))
    }

    /// What a new `max_sessions` means for an agent, once `factory agent
    /// max-sessions` has written it. Nothing is lined up with it here: open
    /// sessions stay, and a task waiting for a slot is tried again on every
    /// scheduler tick, against the limit as it is then.
    pub fn max_sessions_report(&self, scope: &str, name: &str, previous: Option<u32>, max_sessions: u32) -> Result<MaxSessionsReport> {
        let scope_max = self.wiring.snapshot().scope(scope)?.max_sessions;
        Ok(MaxSessionsReport {
            scope: scope.to_string(),
            name: name.to_string(),
            previous,
            max_sessions,
            warning: self.declared(scope, name)?.no_slot_for_runs(scope, scope_max),
        })
    }

    /// What renaming `name` now would interrupt (`#351`): the first of its
    /// instances that is starting, working, waiting on an answer or has a
    /// person at it -- the things a scale-down never stops one for -- named.
    async fn rename_blocker(&self, scope: &str, name: &str) -> Result<Option<String>> {
        for agent in self.instances_of(scope, name).await? {
            if agent.state == AgentState::Starting {
                return Ok(Some(format!("{} is starting", agent.id)));
            }
            if agent.state.is_live() {
                if let Some(why) = self.kept_up_by(&agent).await {
                    return Ok(Some(format!("{}: {}", agent.id, why.words())));
                }
            }
        }
        Ok(None)
    }

    /// Whether `from` can be renamed to `to` now, with nothing written: the
    /// name checked by the configuration owner exactly as the rename will
    /// check it, and no instance in flight. A rename never interrupts one.
    pub async fn rename_check(&self, scope: &str, from: &str, to: &str) -> Result<RenameCheck> {
        let planned = self.wiring.rename_declaration(scope, from, to, false)?;
        let check = RenameCheck {
            scope: planned.scope,
            from: planned.from,
            to: planned.to,
            changed: planned.changed,
            default_harness: planned.default_harness,
        };
        if check.changed {
            self.refuse_rename_in_flight(&check.scope, from).await?;
        }
        Ok(check)
    }

    async fn refuse_rename_in_flight(&self, scope: &str, from: &str) -> Result<()> {
        match self.rename_blocker(scope, from).await? {
            Some(why) => Err(FactoryError::BadRequest(format!(
                "{from:?} in {scope:?} has a standing instance in flight ({why}); rename it once it is idle. \
                 Nothing was changed"
            ))),
            None => Ok(()),
        }
    }

    /// Hold every instance of `from`, so that nobody else starts, stops or
    /// reads one until all of them have moved, and answer their rows as they
    /// are then. One that somebody is in the middle of is not waited for
    /// long: no run starts during a rename.
    async fn hold_for_rename(
        &self,
        scope: &str,
        from: &str,
    ) -> Result<(HashMap<String, tokio::sync::OwnedMutexGuard<()>>, Vec<AgentSession>)> {
        let mut held = HashMap::new();
        loop {
            // Waiting for one took a moment, and a scale-up may have added
            // another in it: done only when every row listed is held.
            let rows = self.instances_of(scope, from).await?;
            let Some(id) = rows.iter().map(|row| &row.id).find(|id| !held.contains_key(*id)) else {
                return Ok((held, rows));
            };
            let hold = tokio::time::timeout(RENAME_HOLD_WAIT, self.state.lifecycle.hold(id)).await.map_err(|_| {
                FactoryError::BadRequest(format!(
                    "{id} is being started, stopped or restarted; rename {from:?} once that is through. Nothing was changed"
                ))
            })?;
            held.insert(id.clone(), hold);
        }
    }

    /// Rename a declared agent (`#351`): its declaration first, so a refused
    /// edit never touches a session, then every standing instance on file
    /// moved onto the new name -- the same instance number, the role
    /// somebody gave it and, for one a person stopped, that stop. The
    /// sessions that were up are closed; the answer says which instance
    /// numbers to bring up again under the new name, which the caller does
    /// in the background the way a scale does. One that was gone stays gone,
    /// for the supervisor to restart if its declaration starts itself.
    pub async fn rename_agent(&self, scope: &str, from: &str, to: &str, asker: &Asker) -> Result<(RenameSessions, Vec<u32>)> {
        let check = self.rename_check(scope, from, to).await?;
        if !check.changed {
            return Ok((RenameSessions::default(), Vec::new()));
        }
        let (scope, to) = (check.scope, check.to);
        let (held, rows) = self.hold_for_rename(&scope, from).await?;
        let used = futures_util::future::join_all(rows.iter().map(|row| self.read_usage_briefly(row))).await;
        self.refuse_rename_in_flight(&scope, from).await?;
        // Asking took a moment too.
        if let Some(new) = self.instances_of(&scope, from).await?.iter().find(|row| !held.contains_key(&row.id)) {
            return Err(FactoryError::BadRequest(format!(
                "{} was added just now; rename {from:?} once it is up. Nothing was changed",
                new.id
            )));
        }
        self.wiring.rename_declaration(&scope, from, &to, true)?;
        let decl = self.declared(&scope, &to)?;

        let mut sessions = RenameSessions::default();
        let mut to_start = Vec::new();
        for (old, used) in rows.into_iter().zip(used) {
            let was_live = old.state.is_live();
            if let Some(session) = &old.session {
                if let Ok(runtime) = self.wiring.registry().runtime(&session.runtime) {
                    let _ = runtime.stop(session).await;
                }
            }
            self.note_last_usage(used);
            if was_live {
                self.observe(&old.id, &old.scope, &old.name, RuntimeStatus::Gone);
            }
            self.state.attention.forget(&old.id);
            self.state.agents.delete_agent(&old.id).await?;
            self.wiring.bus().publish(Event::AgentRemoved { id: old.id.clone() });
            // A surplus instance a scale-down was still draining is not one
            // of the count: it goes, rather than coming back under the new name.
            if old.instance > decl.instance_count() {
                continue;
            }
            let mut new = AgentSession::new(&scope, &to, &decl.harness, &old.runtime, decl.lifetime, decl.role.clone())
                .as_instance(old.instance);
            new.assigned_role = old.assigned_role.clone();
            new.role = new.role_with(&decl.role);
            new.assigned_harness = old.assigned_harness.clone();
            if old.state == AgentState::Stopped {
                new.stopped_by = old.stopped_by.clone();
                new.stopped_at = old.stopped_at;
            } else if !was_live {
                new.state = old.state;
            }
            self.state.agents.put_agent(&new).await?;
            self.wiring.bus().publish(Event::AgentUpdated { agent: new.clone() });
            if was_live {
                sessions.started.push(new.id.clone());
                to_start.push(new.instance);
            }
            sessions.moved.push(MovedInstance { from: old.id, to: new.id });
        }
        let (was, now) = (AgentSession::id_for(&scope, from), AgentSession::id_for(&scope, &to));
        self.asked(asker, "renamed", &now, &scope, &to, format!("{was} renamed {now} by {}", asker.by));
        tracing::info!(from = %was, to = %now, by = %asker.by, "standing agent renamed");
        Ok((sessions, to_start))
    }

    /// The standing-agent watchdog. Deliberately not the run watchdog: a
    /// permanent agent that has said nothing for an hour is doing its job.
    pub async fn supervise_agents(&self) {
        let agents = self.state.agents.agents().await.unwrap_or_default();
        let (surplus, agents): (Vec<_>, Vec<_>) = agents.into_iter().partition(|agent| self.is_surplus(agent));
        // Taken away once they are not busy, and all at once: each is asked
        // what it used first, and a silent observer is waited for once rather
        // than once for each.
        futures_util::future::join_all(surplus.into_iter().map(|listed| async move {
            let Some(_held) = self.state.lifecycle.try_hold(&listed.id) else { return };
            if let Ok(Some(agent)) = self.state.agents.get_agent(&listed.id).await {
                if self.is_surplus(&agent) {
                    self.drain(agent).await;
                }
            }
        }))
        .await;
        for listed in agents {
            // An instance somebody is starting, stopping or restarting right
            // now is theirs: its old session going away is not a death, and
            // starting it here would be the second start. Looked at again on
            // the next tick, from its row as it is then.
            let Some(_held) = self.state.lifecycle.try_hold(&listed.id) else {
                continue;
            };
            let Ok(Some(agent)) = self.state.agents.get_agent(&listed.id).await else {
                continue;
            };
            // Scaled down since it was listed: the next tick's.
            if !agent.declared || agent.state == AgentState::Stopped || self.is_surplus(&agent) {
                continue;
            }
            if agent.state.is_live() {
                if self.agent_alive(&agent).await {
                    let mut a = agent;
                    let now = Utc::now();
                    // About once a minute, not on every tick: it asks the
                    // runtime and the harness, and is only for `bring_back_held`.
                    if now.timestamp() / 60 != a.last_seen_at.timestamp() / 60 {
                        self.note_conversation(&mut a).await;
                        self.write_owner(&a).await;
                    }
                    a.last_seen_at = now;
                    a.state = AgentState::Ready;
                    let _ = self.state.agents.put_agent(&a).await;
                    continue;
                }
                self.note_gone_unread(&agent);
                let mut a = agent.clone();
                a.state = AgentState::Gone;
                a.session = None;
                a.attach = None;
                let _ = self.state.agents.put_agent(&a).await;
                self.wiring.bus().publish(Event::AgentUpdated { agent: a });
                tracing::warn!(agent = %agent.id, "standing agent's session is gone");
            }

            // Gone and permanent means bring it back -- this instance, not
            // the first.
            let declaration = self.declared(&agent.scope, &agent.name).ok().filter(|d| d.lifetime.is_standing());
            if let Some(decl) = declaration.filter(|d| agent.lifetime == Lifetime::Permanent && d.autostart()) {
                tracing::info!(agent = %agent.id, "restarting permanent agent");
                self.bring_back_held(&agent, &decl).await;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    //! A live herdr subscription cannot be asserted here, so these exercise
    //! `on_runtime_event` and `watch_runtimes` against a stub runtime that
    //! pushes events on demand -- the daemon-side half of this issue. The
    //! CLI-driven wait loop in `runtime_herdr.rs` itself is what the ticket
    //! asks be checked by hand against a real herdr instance instead.

    use super::*;
    use async_trait::async_trait;
    use factory_core::adapter::runtime::AgentRuntime;
    use factory_core::config::{Config, DaemonConfig, Factory, Instance};
    use factory_core::protocol::{Payload, Request, Response};
    use factory_core::run::{NewRun, RunPatch, RunStatus, Trigger};
    use factory_core::task::{NewTask, Task, TaskReport, TaskStatus};
    use factory_plugins::registry::Registry;
    use factory_plugins::{HarnessAgent, SqliteStore};
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::sync::mpsc;

    fn is_valid_herdr_name(name: &str) -> bool {
        (1..=32).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_lowercase())
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    }

    #[test]
    fn runtime_names_obey_herdrs_identifier_contract() {
        let generated = runtime_name("factory", "Codex-Builder", 1);
        assert!(is_valid_herdr_name(&generated), "{generated}");
        assert_eq!(generated, runtime_name("factory", "Codex-Builder", 1));
    }

    #[test]
    fn normalized_and_truncated_runtime_names_stay_distinct() {
        assert_ne!(runtime_name("demo", "Builder", 1), runtime_name("demo", "builder", 1));
        assert_ne!(
            runtime_name("a-very-long-scope-name", "a-very-long-agent-name-one", 1),
            runtime_name("a-very-long-scope-name", "a-very-long-agent-name-two", 1)
        );
    }

    #[test]
    fn a_clean_name_that_already_fits_is_returned_verbatim() {
        // Unchanged behaviour for the common case -- `factory-demo-watcher`,
        // the exact form the README's attach-command example still uses.
        assert_eq!(runtime_name("demo", "watcher", 1), "factory-demo-watcher");
    }

    #[test]
    fn truncated_names_cut_at_a_word_boundary_not_mid_word() {
        // The exact defect the issue named: `factory-factory-codex-b-e63be92f`
        // cut `builder` mid-word. The hash is unchanged (it still hashes the
        // un-normalized original), so this pins the boundary cut without
        // pinning the hash algorithm to a second, redundant assertion.
        let generated = runtime_name("factory", "Codex Builder", 1);
        assert!(is_valid_herdr_name(&generated), "{generated}");
        assert_eq!(generated, "factory-factory-codex-e63be92f");
        assert!(
            !generated.contains("-b-"),
            "must not cut mid-word: {generated}"
        );
    }

    #[test]
    fn run_names_obey_herdrs_identifier_contract() {
        let generated = herdr_name(&format!("factory-{}-{}", "demo", "shell"), Some("a1b2c3d4"));
        assert!(is_valid_herdr_name(&generated), "{generated}");
        assert_eq!(generated, "factory-demo-shell-a1b2c3d4");
    }

    #[test]
    fn two_runs_of_the_same_scope_and_agent_differ() {
        let a = herdr_name(&format!("factory-{}-{}", "demo", "shell"), Some("aaaaaaaa"));
        let b = herdr_name(&format!("factory-{}-{}", "demo", "shell"), Some("bbbbbbbb"));
        assert_ne!(a, b);
    }

    #[test]
    fn the_run_id_fragment_survives_even_long_scope_and_agent_names() {
        let generated = herdr_name(
            &format!(
                "factory-{}-{}",
                "a-very-long-scope-name-indeed", "a-very-long-agent-name-here-too"
            ),
            Some("deadbeef"),
        );
        assert!(is_valid_herdr_name(&generated), "{generated}");
        assert!(
            generated.ends_with("-deadbeef"),
            "the run's own discriminator must never be truncated away: {generated}"
        );
    }

    fn engine() -> Arc<Engine> {
        engine_with(Registry::with_builtins())
    }

    fn engine_with(registry: Registry) -> Arc<Engine> {
        let config = Config {
            instance: Instance {
                id: "i".into(),
                name: "test".into(),
            },
            // `power_assertion` off: this file's tests dispatch real runs
            // through `start_run`, and the default would fork a real
            // `caffeinate` on whatever machine runs `cargo test` -- see the
            // same note on `engine::tests::test_engine`.
            daemon: DaemonConfig { power_assertion: false, ..DaemonConfig::default() },
            scopes: vec![serde_yaml_ng::from_str("name: demo\npath: .\n").unwrap()],
            ..Default::default()
        };
        let factory = Factory {
            root: PathBuf::from("/tmp/factory-agents-test"),
            config,
        };
        Arc::new(Engine::new(
            factory,
            registry,
            Arc::new(SqliteStore::in_memory().unwrap()),
            PathBuf::from("factory"),
            vec![],
        ))
    }

    pub(crate) fn session(handle: &str) -> SessionRef {
        SessionRef {
            runtime: "herdr".into(),
            handle: handle.into(),
            meta: Default::default(),
        }
    }

    async fn standing_agent(engine: &Engine, scope: &str, name: &str, sess: SessionRef) -> AgentSession {
        let mut agent = AgentSession::new(scope, name, "pi", "herdr", Lifetime::Permanent, Role::worker());
        agent.state = AgentState::Ready;
        agent.session = Some(sess);
        engine.l4.store.put_agent(&agent).await.unwrap();
        agent
    }

    /// A task with one active run, its session set to `sess`.
    pub(crate) async fn task_and_run(engine: &Engine, scope: &str, agent_name: &str, sess: SessionRef) -> (Task, String) {
        let now = Utc::now();
        let task = Task {
            estimate_origin: None,
            after: None,
            after_condition: None,
            id: "t1".into(),
            title: "t".into(),
            instructions: String::new(),
            scope: scope.into(),
            agent: agent_name.into(),
            runtime: "herdr".into(),
            status: TaskStatus::Running,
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
            worktree: false,
            knowledge_hints: false,
            labels: Default::default(),
            created_at: now,
            updated_at: now,
            last_run_at: None,
            next_run_at: None,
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
        };
        let task = engine.l4.store.create(&task).await.unwrap();
        let run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Manual,
                agent: agent_name.into(),
                adapter: "pi".into(),
                runtime: "herdr".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        let run = engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Running),
                    session: Some(sess),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        (task, run.id)
    }

    #[tokio::test]
    async fn a_push_maps_onto_the_standing_agent_holding_the_session() {
        let engine = engine();
        let sess = session("pane-1");
        let agent = standing_agent(&engine, "demo", "watcher", sess.clone()).await;

        let mut bus = engine.shared.bus.subscribe();
        engine
            .on_runtime_event(RuntimeEvent {
                session: sess,
                kind: RuntimeEventKind::StatusChanged(RuntimeStatus::Working),
            })
            .await;

        let ev = bus.try_recv().expect("a bus event");
        // The whole point: activity with no task behind it.
        assert_eq!(ev.task_id(), None);
        match ev {
            Event::AgentActivity {
                subject,
                scope,
                agent: agent_name,
                status,
                ..
            } => {
                assert_eq!(subject, agent.id);
                assert_eq!(scope, "demo");
                assert_eq!(agent_name, "watcher");
                assert_eq!(status, RuntimeStatus::Working);
            }
            other => panic!("expected AgentActivity, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_push_maps_onto_the_run_holding_the_session() {
        let engine = engine();
        let sess = session("pane-2");
        let (task, run_id) = task_and_run(&engine, "demo", "pi", sess.clone()).await;

        let mut bus = engine.shared.bus.subscribe();
        engine
            .on_runtime_event(RuntimeEvent {
                session: sess,
                kind: RuntimeEventKind::StatusChanged(RuntimeStatus::Idle),
            })
            .await;

        let ev = bus.try_recv().expect("a bus event");
        assert_eq!(ev.task_id(), None);
        match ev {
            Event::AgentActivity {
                subject,
                scope,
                agent,
                status,
                ..
            } => {
                assert_eq!(subject, format!("run:{run_id}"));
                assert_eq!(scope, task.scope);
                assert_eq!(agent, "pi");
                assert_eq!(status, RuntimeStatus::Idle);
            }
            other => panic!("expected AgentActivity, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_repeated_status_still_publishes_even_though_the_chart_record_does_not() {
        let engine = engine();
        let sess = session("pane-3");
        standing_agent(&engine, "demo", "watcher", sess.clone()).await;

        let mut bus = engine.shared.bus.subscribe();
        for _ in 0..2 {
            engine
                .on_runtime_event(RuntimeEvent {
                    session: sess.clone(),
                    kind: RuntimeEventKind::StatusChanged(RuntimeStatus::Working),
                })
                .await;
        }

        // Published on both pushes -- an agent that is already `working` and
        // keeps working is exactly the case this exists for.
        assert!(bus.try_recv().is_ok(), "first push should publish");
        assert!(bus.try_recv().is_ok(), "second push should publish too");
        assert!(bus.try_recv().is_err(), "only two pushes happened");

        // But `record_status`, feeding the occupancy chart, keeps only the
        // one real change.
        let changes = engine
            .l4.store
            .status_changes(Utc::now() - chrono::Duration::hours(1))
            .await
            .unwrap();
        let for_subject = changes.iter().filter(|c| c.subject == "demo/watcher").count();
        assert_eq!(for_subject, 1, "record_status should have skipped the repeat");
    }

    #[tokio::test]
    async fn a_pushed_event_never_moves_a_run_or_a_task_status() {
        let engine = engine();
        let sess = session("pane-4");
        let (task, run_id) = task_and_run(&engine, "demo", "pi", sess.clone()).await;
        // What the store actually holds once the run exists, not the literal
        // handed to `create()` -- `create_run` mirrors its own status onto
        // the task, which is the baseline a pushed event must leave alone.
        let before = engine.l4.store.get(&task.id).await.unwrap().unwrap();

        engine
            .on_runtime_event(RuntimeEvent {
                session: sess,
                kind: RuntimeEventKind::SessionGone,
            })
            .await;

        let run_after = engine.l4.store.get_run(&run_id).await.unwrap().unwrap();
        assert_eq!(
            run_after.status,
            RunStatus::Running,
            "a pushed event must never move a run's status"
        );
        let task_after = engine.l4.store.get(&task.id).await.unwrap().unwrap();
        assert_eq!(
            task_after.status, before.status,
            "nor a task's -- only the agent's own report may do that"
        );
    }

    #[tokio::test]
    async fn an_event_with_no_matching_session_is_dropped_quietly() {
        let engine = engine();
        let mut bus = engine.shared.bus.subscribe();
        engine
            .on_runtime_event(RuntimeEvent {
                session: session("nobody-holds-this"),
                kind: RuntimeEventKind::StatusChanged(RuntimeStatus::Blocked),
            })
            .await;
        assert!(bus.try_recv().is_err(), "nothing to attach the push to");
    }

    /// A runtime that pushes, standing in for herdr: `watch()` hands back a
    /// channel and stores the sending half so the test can push through it.
    pub(crate) struct StubRuntime {
        tx: std::sync::Mutex<Option<mpsc::Sender<RuntimeEvent>>>,
        starts: std::sync::Mutex<Vec<StartRequest>>,
        stops: std::sync::Mutex<Vec<SessionRef>>,
        /// What `status` answers per session handle; `Unknown` otherwise. A
        /// session stopped is `Gone` until one is started under it again.
        statuses: std::sync::Mutex<std::collections::HashMap<String, RuntimeStatus>>,
        /// What `usage` answers per session handle; `None` otherwise.
        usages: std::sync::Mutex<std::collections::HashMap<String, factory_core::usage::SessionUsage>>,
        /// While set, being asked for usage gives the session work, as if
        /// somebody had sent it some in that moment.
        pub(crate) work_when_asked: std::sync::atomic::AtomicBool,
        /// The session handles `usage` never answers for.
        usage_hanging: std::sync::Mutex<std::collections::HashSet<String>>,
        /// What `processes` answers per session handle; none otherwise.
        processes: std::sync::Mutex<std::collections::HashMap<String, Vec<factory_core::adapter::runtime::SessionProcess>>>,
        /// While set, `start` records its request and then waits here: a
        /// start that is under way, for as long as a test needs one.
        gate: std::sync::Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        /// While set, `start` records its request and fails.
        failing: std::sync::atomic::AtomicBool,
        /// While set, `stop` records its request and fails, leaving the
        /// session as it was.
        stop_failing: std::sync::atomic::AtomicBool,
        /// While set, `start` records its request and fails if it was asked
        /// to resume a conversation: one the harness can no longer open.
        resume_failing: std::sync::atomic::AtomicBool,
        /// The sessions whose remains were cleared away.
        cleared: std::sync::Mutex<Vec<String>>,
        /// What was submitted, in order.
        said: std::sync::Mutex<Vec<String>>,
        /// The labels on each session, by handle, and every write of them.
        labels: std::sync::Mutex<std::collections::HashMap<String, std::collections::BTreeMap<String, String>>>,
        pub(crate) label_writes: std::sync::atomic::AtomicUsize,
        pub(crate) label_failing: std::sync::atomic::AtomicBool,
        /// What `sessions` answers, and the changes it tells of.
        pub(crate) observed: std::sync::Mutex<Vec<factory_core::adapter::observer::ObservedSession>>,
        /// `sessions` cannot say which there are.
        pub(crate) sessions_hidden: std::sync::atomic::AtomicBool,
        pub(crate) changes: std::sync::Mutex<Option<mpsc::Sender<factory_core::adapter::observer::ObservedChange>>>,
        /// How often `usage` was asked.
        pub(crate) usage_asked: std::sync::atomic::AtomicUsize,
    }

    impl StubRuntime {
        pub(crate) fn new() -> Self {
            Self {
                tx: std::sync::Mutex::new(None),
                starts: std::sync::Mutex::new(Vec::new()),
                stops: std::sync::Mutex::new(Vec::new()),
                statuses: std::sync::Mutex::new(Default::default()),
                usages: std::sync::Mutex::new(Default::default()),
                processes: std::sync::Mutex::new(Default::default()),
                gate: std::sync::Mutex::new(None),
                failing: std::sync::atomic::AtomicBool::new(false),
                stop_failing: std::sync::atomic::AtomicBool::new(false),
                work_when_asked: Default::default(),
                usage_hanging: Default::default(),
                resume_failing: std::sync::atomic::AtomicBool::new(false),
                cleared: std::sync::Mutex::new(Vec::new()),
                said: std::sync::Mutex::new(Vec::new()),
                labels: Default::default(),
                label_writes: Default::default(),
                label_failing: Default::default(),
                observed: Default::default(),
                sessions_hidden: Default::default(),
                changes: Default::default(),
                usage_asked: Default::default(),
            }
        }

        /// What is written on the session with this handle, as `name=value`.
        pub(crate) fn labels_on(&self, handle: &str) -> Vec<String> {
            let labels = self.labels.lock().unwrap();
            labels.get(handle).into_iter().flatten().map(|(name, value)| format!("{name}={value}")).collect()
        }

        pub(crate) fn said(&self) -> Vec<String> {
            self.said.lock().unwrap().clone()
        }

        /// The usage `id`'s session reports: one harness session of
        /// `adapter`, in conversation `conversation`.
        fn set_usage(&self, id: &str, adapter: &str, conversation: &str) {
            self.set_usage_listing(id, adapter, &[conversation]);
        }

        /// The same with several sessions of `adapter`, in this order.
        fn set_usage_listing(&self, id: &str, adapter: &str, session_ids: &[&str]) {
            let sessions: Vec<_> =
                session_ids.iter().map(|session| serde_json::json!({"session_id": session, "adapter": adapter})).collect();
            let usage =
                factory_core::usage::SessionUsage::parse(&serde_json::json!({"schema": 1, "sessions": sessions}).to_string())
                    .unwrap();
            self.usages.lock().unwrap().insert(Self::handle(id), usage);
        }

        /// What every session says that has no usage of its own set: a run's,
        /// whose id is not known before it is dispatched.
        pub(crate) fn set_usage_of_others(&self, usage: factory_core::usage::SessionUsage) {
            self.usages.lock().unwrap().insert(String::new(), usage);
        }

        pub(crate) fn set_session_usage(&self, id: &str, usage: factory_core::usage::SessionUsage) {
            self.usages.lock().unwrap().insert(Self::handle(id), usage);
        }

        /// Whether being asked what `id` used gets no answer at all.
        pub(crate) fn set_usage_hanging(&self, id: &str, hangs: bool) {
            let mut hanging = self.usage_hanging.lock().unwrap();
            if hangs { hanging.insert(Self::handle(id)) } else { hanging.remove(&Self::handle(id)) };
        }

        /// From now on the observer cannot say what `id` used.
        pub(crate) fn forget_usage(&self, id: &str) {
            self.usages.lock().unwrap().remove(&Self::handle(id));
        }

        pub(crate) fn set_processes(&self, id: &str, pids: &[u32]) {
            let processes = pids
                .iter()
                .map(|pid| factory_core::adapter::runtime::SessionProcess { pid: *pid, name: None, argv: Vec::new() })
                .collect();
            self.processes.lock().unwrap().insert(Self::handle(id), processes);
        }

        /// Hold every `start` from here on until `open` is called.
        fn close_gate(&self) -> Arc<tokio::sync::Semaphore> {
            let gate = Arc::new(tokio::sync::Semaphore::new(0));
            *self.gate.lock().unwrap() = Some(gate.clone());
            gate
        }

        /// The handle `start` gives the session it opens for `id`.
        pub(crate) fn handle(id: &str) -> String {
            format!("stub-{id}")
        }

        pub(crate) fn set_status(&self, id: &str, status: RuntimeStatus) {
            self.statuses.lock().unwrap().insert(Self::handle(id), status);
        }

        pub(crate) fn started_ids(&self) -> Vec<String> {
            self.starts.lock().unwrap().iter().map(|s| s.id.clone()).collect()
        }

        pub(crate) fn stopped_handles(&self) -> Vec<String> {
            self.stops.lock().unwrap().iter().map(|s| s.handle.clone()).collect()
        }
    }

    #[async_trait]
    impl AgentRuntime for StubRuntime {
        fn name(&self) -> &str {
            "stub"
        }
        async fn start(&self, req: &StartRequest) -> Result<SessionRef> {
            self.starts.lock().unwrap().push(req.clone());
            self.statuses.lock().unwrap().remove(&Self::handle(&req.id));
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.acquire().await.unwrap().forget();
            }
            if self.failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(FactoryError::adapter("stub", "the pane would not open"));
            }
            let resumes = req.launch.args.first().is_some_and(|a| a == "--resume");
            if resumes && self.resume_failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(FactoryError::adapter("stub", "no conversation found with that id"));
            }
            // As herdr does: a named harness becomes a named agent a person can
            // attach to; a shell pane (`shell`'s empty command) does not.
            let mut meta = std::collections::BTreeMap::new();
            if matches!(req.launch.kind, factory_core::adapter::agent::LaunchKind::Named(_)) {
                meta.insert("agent_name".to_string(), req.name.clone());
            }
            Ok(SessionRef {
                runtime: "stub".into(),
                handle: Self::handle(&req.id),
                meta,
            })
        }
        fn attach_command(&self, session: &SessionRef) -> Option<String> {
            Some(format!("herdr --session qa agent attach {}", session.meta.get("agent_name")?))
        }
        fn takes_messages(&self, session: &SessionRef) -> bool {
            session.meta.contains_key("agent_name")
        }
        async fn submit(&self, _session: &SessionRef, text: &str) -> Result<()> {
            self.said.lock().unwrap().push(text.to_string());
            Ok(())
        }
        async fn status(&self, session: &SessionRef) -> Result<RuntimeStatus> {
            Ok(self.statuses.lock().unwrap().get(&session.handle).copied().unwrap_or(RuntimeStatus::Unknown))
        }
        async fn send_text(&self, _session: &SessionRef, _text: &str) -> Result<()> {
            Ok(())
        }
        async fn send_keys(&self, _session: &SessionRef, _keys: &[String]) -> Result<()> {
            Ok(())
        }
        async fn read(&self, _session: &SessionRef, _lines: u32) -> Result<String> {
            Ok(String::new())
        }
        async fn stop(&self, session: &SessionRef) -> Result<()> {
            self.stops.lock().unwrap().push(session.clone());
            if self.stop_failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(FactoryError::adapter("stub", "the pane would not close"));
            }
            self.statuses.lock().unwrap().insert(session.handle.clone(), RuntimeStatus::Gone);
            Ok(())
        }
        async fn label(&self, session: &SessionRef, labels: &factory_core::adapter::runtime::SessionLabels) -> Result<bool> {
            self.label_writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.label_failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(FactoryError::adapter("stub", "the pane takes no labels"));
            }
            let mut written = self.labels.lock().unwrap();
            let on = written.entry(session.handle.clone()).or_default();
            for (name, value) in labels {
                match value {
                    Some(value) => on.insert(name.clone(), value.clone()),
                    None => on.remove(name),
                };
            }
            Ok(true)
        }
        async fn clear_remains(&self, session: &SessionRef) -> Result<()> {
            self.cleared.lock().unwrap().push(session.handle.clone());
            Ok(())
        }
        async fn processes(&self, session: &SessionRef) -> Result<Vec<factory_core::adapter::runtime::SessionProcess>> {
            Ok(self.processes.lock().unwrap().get(&session.handle).cloned().unwrap_or_default())
        }
        async fn watch(&self) -> Result<Option<RuntimeEventStream>> {
            let (tx, rx) = mpsc::channel(16);
            *self.tx.lock().unwrap() = Some(tx);
            Ok(Some(rx))
        }
    }

    #[async_trait]
    impl factory_core::adapter::Observer for StubRuntime {
        fn name(&self) -> &str {
            "stub"
        }
        async fn usage(&self, session: &SessionRef) -> Result<Option<factory_core::usage::SessionUsage>> {
            use std::sync::atomic::Ordering;
            self.usage_asked.fetch_add(1, Ordering::SeqCst);
            let hangs = self.usage_hanging.lock().unwrap().contains(&session.handle);
            if hangs {
                std::future::pending::<()>().await;
            }
            if self.work_when_asked.load(Ordering::SeqCst) {
                self.statuses.lock().unwrap().insert(session.handle.clone(), RuntimeStatus::Working);
            }
            let usages = self.usages.lock().unwrap();
            Ok(usages.get(&session.handle).or_else(|| usages.get("")).cloned())
        }
        async fn sessions(&self) -> Result<Option<Vec<factory_core::adapter::observer::ObservedSession>>> {
            let hidden = self.sessions_hidden.load(std::sync::atomic::Ordering::SeqCst);
            Ok((!hidden).then(|| self.observed.lock().unwrap().clone()))
        }
        async fn watch(&self) -> Result<Option<factory_core::adapter::observer::ObservedChanges>> {
            let (tx, rx) = mpsc::channel(16);
            *self.changes.lock().unwrap() = Some(tx);
            Ok(Some(rx))
        }
    }

    pub(crate) fn recording_engine(scope_yaml: &str) -> (Arc<Engine>, Arc<StubRuntime>, PathBuf) {
        let root =
            std::env::temp_dir().join(format!("factory-agent-args-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let stub = Arc::new(StubRuntime::new());
        let engine = recording_engine_over(scope_yaml, &root, stub.clone(), Arc::new(SqliteStore::in_memory().unwrap()));
        (engine, stub, root)
    }

    /// The same engine over a store and a runtime that outlive it: a second
    /// one built over both is a daemon restarted under sessions still running.
    pub(crate) fn recording_engine_over(
        scope_yaml: &str,
        root: &std::path::Path,
        stub: Arc<StubRuntime>,
        store: Arc<SqliteStore>,
    ) -> Arc<Engine> {
        let config = Config {
            instance: Instance {
                id: "i".into(),
                name: "test".into(),
            },
            // Same reason as `engine()`/`engine_with` above: off, so a real
            // run dispatched here never forks a real `caffeinate`. The
            // harness probe off as well: these dispatch `pi` to a stub
            // runtime, and must not depend on `pi` being installed where
            // the tests run (#131).
            daemon: DaemonConfig {
                power_assertion: false,
                session_observer: "stub".into(),
                harness_health: factory_core::config::HarnessHealthConfig {
                    enabled: false,
                    ..Default::default()
                },
                ..DaemonConfig::default()
            },
            scopes: vec![serde_yaml_ng::from_str(scope_yaml).unwrap()],
            ..Default::default()
        };
        let mut registry = Registry::with_builtins();
        registry.add_agent(
            Arc::new(
                HarnessAgent::new("configured", "pi", "configured test agent")
                    .with_args(vec!["--model".into(), "sonnet".into()]),
            ),
            "test",
        );
        registry.add_agent(Arc::new(ByPid { name: "bypid", resumes: true }), "test");
        registry.add_agent(Arc::new(ByPid { name: "bypid-noresume", resumes: false }), "test");
        registry.add_runtime(stub.clone(), "test");
        registry.add_observer(stub, "test");
        Arc::new(Engine::new(
            Factory {
                root: root.to_path_buf(),
                config,
            },
            registry,
            store,
            PathBuf::from("factory"),
            vec![],
        ))
    }

    /// A `demo` scope whose config is on disk as well as in the snapshot, so
    /// a scale has a file to write: `agents` is its `agents:` list, written
    /// the way a person would, two spaces in.
    pub(crate) fn scaled_engine(agents: &str) -> (Arc<Engine>, Arc<StubRuntime>, PathBuf) {
        let (engine, stub, root) =
            recording_engine(&format!("id: scope-id\nname: demo\npath: .\nruntime: stub\nagents:\n{agents}"));
        let indented: String = agents.lines().map(|line| format!("  {line}\n")).collect();
        std::fs::create_dir_all(root.join(factory_core::config::FACTORY_DIR)).unwrap();
        std::fs::write(
            config_file(&root),
            format!("version: 1\nscope:\n  id: scope-id\n  name: demo\n  runtime: stub\n  agents:\n{indented}"),
        )
        .unwrap();
        (engine, stub, root)
    }

    pub(crate) fn config_file(root: &std::path::Path) -> PathBuf {
        root.join(factory_core::config::FACTORY_DIR).join(factory_core::config::CONFIG_FILE)
    }

    const THREE_WATCHERS: &str =
        "  - name: watcher\n    harness: configured\n    lifetime: permanent\n    max_sessions: 5\n    instances: 3\n";

    async fn scale(engine: &Arc<Engine>, instances: Option<u32>, by: Option<i64>) -> std::result::Result<ScaleReport, String> {
        match engine
            .handle_request(Request::AgentScale { scope: "demo".into(), name: "watcher".into(), instances, by })
            .await
        {
            Response::Ok { data: Payload::Scaled { scale } } => Ok(scale),
            Response::Error { message, .. } => Err(message),
            other => panic!("unexpected answer {other:?}"),
        }
    }

    /// A scale-up starts its new instances in the background; wait for them.
    pub(crate) async fn started(stub: &StubRuntime, count: usize) -> Vec<String> {
        for _ in 0..300 {
            if stub.starts.lock().unwrap().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stub.started_ids()
    }

    pub(crate) async fn rows(engine: &Engine) -> Vec<String> {
        let mut ids: Vec<String> = engine.l3.agents.agents().await.unwrap().into_iter().map(|a| a.id).collect();
        ids.sort();
        ids
    }

    #[test]
    fn instance_one_keeps_its_herdr_name_and_the_others_never_collide_with_a_declared_name() {
        assert_eq!(runtime_name("demo", "watcher", 1), "factory-demo-watcher");
        let second = runtime_name("demo", "watcher", 2);
        assert!(is_valid_herdr_name(&second), "{second}");
        assert!(second.starts_with("factory-demo-watcher-2-"), "readable, and carries its number: {second}");
        assert_ne!(second, runtime_name("demo", "watcher-2", 1), "never an agent called watcher-2");
        assert_ne!(second, runtime_name("demo", "watcher", 3));
        assert_eq!(second, runtime_name("demo", "watcher", 2), "stable, so a restart adopts it");
        let long = runtime_name("factory", "business-factory-claude", 2);
        assert!(is_valid_herdr_name(&long), "{long}");
        assert_ne!(long, runtime_name("factory", "business-factory-claude", 1));
    }

    #[tokio::test]
    async fn instances_three_brings_up_three_standing_sessions_and_a_restart_adopts_all_of_them() {
        let root = std::env::temp_dir().join(format!("factory-agent-instances-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let yaml = format!("name: demo\npath: .\nruntime: stub\nagents:\n{THREE_WATCHERS}");
        let stub = Arc::new(StubRuntime::new());
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let engine = recording_engine_over(&yaml, &root, stub.clone(), store.clone());

        engine.l3_service().reconcile_agents().await;

        let starts = stub.starts.lock().unwrap().clone();
        let ids: Vec<&str> = starts.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["demo/watcher", "demo/watcher#2", "demo/watcher#3"]);
        let labels: Vec<&str> = starts.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["watcher", "watcher #2", "watcher #3"]);
        let names: std::collections::BTreeSet<&str> = starts.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names.len(), 3, "three herdr names: {names:?}");
        assert_eq!(starts[0].name, "factory-demo-watcher", "instance 1 is named as before");

        // `factory agents`: one row, three instances, each its own id and state.
        let Response::Ok { data: Payload::Scopes { scopes, .. } } = engine.handle_request(Request::Agents).await else {
            panic!("the roster");
        };
        let watcher = scopes[0].agents.iter().find(|a| a.name == "watcher").unwrap();
        assert_eq!(watcher.wanted, Some(3));
        assert_eq!(watcher.id.as_deref(), Some("demo/watcher"), "the row itself is instance 1's");
        let listed: Vec<(&str, &str)> = watcher.instances.iter().map(|i| (i.id.as_str(), i.state.as_str())).collect();
        assert_eq!(listed, [("demo/watcher", "ready"), ("demo/watcher#2", "ready"), ("demo/watcher#3", "ready")]);

        // The daemon restarts: a new engine over the same rows and the same
        // sessions adopts every one rather than starting a duplicate.
        drop(engine);
        let restarted = recording_engine_over(&yaml, &root, stub.clone(), store);
        restarted.l3_service().reconcile_agents().await;
        assert_eq!(stub.starts.lock().unwrap().len(), 3, "nothing started twice");
        assert_eq!(rows(&restarted).await, ["demo/watcher", "demo/watcher#2", "demo/watcher#3"]);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_single_instance_declaration_is_unchanged_in_id_name_and_roster() {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: watcher\n    harness: configured\n    lifetime: permanent\n",
        );
        engine.l3_service().reconcile_agents().await;
        let starts = stub.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 1);
        assert_eq!((starts[0].id.as_str(), starts[0].name.as_str()), ("demo/watcher", "factory-demo-watcher"));
        let row = engine.l3.agents.get_agent("demo/watcher").await.unwrap().unwrap();
        assert_eq!(row.instance, 1);
        assert!(serde_json::to_value(&row).unwrap().get("instance").is_none(), "written exactly as before");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn every_live_instance_spends_a_slot_of_max_sessions() {
        let (engine, _stub, root) =
            recording_engine(&format!("name: demo\npath: .\nruntime: stub\nagents:\n{THREE_WATCHERS}"));
        engine.l3_service().reconcile_agents().await;
        let cap = engine.l4_service().capacity_for("demo", "watcher", Some(5)).await.unwrap();
        assert_eq!((cap.in_use, cap.scope_in_use), (3, 3), "three standing instances, three slots");
        assert!(!cap.held(), "two left for runs");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn scaling_up_writes_the_count_and_starts_the_new_instances() {
        let (engine, stub, root) = scaled_engine(
            "  - name: watcher   # the one we talk to\n    harness: configured\n    lifetime: permanent\n    max_sessions: 5\n",
        );
        engine.l3_service().reconcile_agents().await;
        assert_eq!(stub.started_ids(), ["demo/watcher"]);

        let report = scale(&engine, Some(3), None).await.unwrap();
        assert_eq!((report.previous, report.wanted), (1, 3));
        assert_eq!(report.started, ["demo/watcher#2", "demo/watcher#3"]);
        assert!(report.stopped.is_empty() && report.kept.is_empty());
        assert_eq!(started(&stub, 3).await, ["demo/watcher", "demo/watcher#2", "demo/watcher#3"]);

        // Persisted where the YAML is the source of truth, comment and all,
        // and live in the snapshot without a restart.
        let text = std::fs::read_to_string(config_file(&root)).unwrap();
        assert!(text.contains("  - name: watcher   # the one we talk to\n"), "{text}");
        assert!(text.contains("      max_sessions: 5\n      instances: 3\n"), "{text}");
        let live = engine.factory_snapshot();
        assert_eq!(live.scope("demo").unwrap().declared_agents()[0].instances, Some(3));

        // Relative, from the count the file now has.
        let report = scale(&engine, None, Some(1)).await.unwrap();
        assert_eq!((report.previous, report.wanted), (3, 4));
        assert_eq!(started(&stub, 4).await.len(), 4);
        assert!(std::fs::read_to_string(config_file(&root)).unwrap().contains("instances: 4\n"));
        std::fs::remove_dir_all(root).ok();
    }

    /// A count that takes every session is kept -- people may only want to
    /// talk to the agent -- but the scale says so, and so does a task that
    /// then waits for a slot no run will ever free. Scaled down again, the
    /// task starts.
    #[tokio::test]
    async fn a_count_that_leaves_no_slot_for_runs_is_kept_with_a_warning_and_its_tasks_say_why_they_wait() {
        let (engine, stub, root) = scaled_engine(
            "  - name: watcher\n    harness: configured\n    lifetime: permanent\n    max_sessions: 2\n",
        );
        engine.l3_service().reconcile_agents().await;
        let report = scale(&engine, Some(2), None).await.unwrap();
        assert_eq!((report.previous, report.wanted), (1, 2), "accepted all the same");
        let warning = report.warning.clone().unwrap();
        assert!(warning.contains("watcher's 2 standing instances hold all of its max_sessions (2)"), "{warning}");
        assert!(report.summary().contains(&warning), "{}", report.summary());
        assert_eq!(started(&stub, 2).await.len(), 2);
        assert!(std::fs::read_to_string(config_file(&root)).unwrap().contains("instances: 2\n"));

        let task = engine
            .l4_service()
            .create(factory_core::task::NewTask {
                title: "its scheduled work".into(),
                instructions: "true".into(),
                scope: Some("demo".into()),
                agent: Some("watcher".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        engine.l4_service().start_run(&task.id, factory_core::run::Trigger::Manual).await;
        let held = engine.l4.store.get(&task.id).await.unwrap().unwrap();
        let wait = held.slot_wait.unwrap();
        assert_eq!(wait.stuck.as_deref(), Some(warning.as_str()), "the task gives the same reason");
        let journal = |entries: Vec<factory_core::task::TaskEntry>| -> Vec<String> {
            entries.into_iter().filter(|e| e.kind == "capacity_held").map(|e| e.message).collect()
        };
        let said = journal(engine.l4.store.entries(&task.id, 20).await.unwrap());
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("waiting for a watcher slot (2/2 in use); this will not clear by itself: "), "{said:?}");
        let refused = match engine
            .handle_request(Request::TaskRun { id: task.id.clone(), reason: None, continue_run: false, override_wait: false })
            .await
        {
            Response::Error { message, .. } => message,
            other => panic!("{other:?}"),
        };
        assert!(refused.contains("this will not clear by itself"), "{refused}");

        // Trying again changes nothing and is not journaled again.
        engine.l4_service().recheck_capacity().await;
        assert_eq!(journal(engine.l4.store.entries(&task.id, 20).await.unwrap()).len(), 1);

        // #2 is busy, so it stays up after the scale-down, but it will go:
        // the wait keeps its place and no longer says it is stuck.
        stub.set_status("demo/watcher#2", RuntimeStatus::Working);
        let report = scale(&engine, Some(1), None).await.unwrap();
        assert_eq!((report.kept.len(), report.warning), (1, None));
        engine.l4_service().recheck_capacity().await;
        let after = engine.l4.store.get(&task.id).await.unwrap().unwrap().slot_wait.unwrap();
        assert_eq!((after.stuck, after.since), (None, wait.since));
        assert_eq!(journal(engine.l4.store.entries(&task.id, 20).await.unwrap()).len(), 2);

        // It goes, and the task is admitted.
        stub.set_status("demo/watcher#2", RuntimeStatus::Idle);
        engine.l3_service().supervise_agents().await;
        engine.l4_service().recheck_capacity().await;
        assert!(engine.l4.store.get(&task.id).await.unwrap().unwrap().slot_wait.is_none(), "the slot is free");
        std::fs::remove_dir_all(root).ok();
    }

    /// The way out the warning names: a raised limit lets the waiting task in
    /// without a restart, and a lowered one ends neither its run nor a
    /// standing session.
    #[tokio::test]
    async fn a_new_session_limit_admits_a_waiting_task_and_a_lower_one_ends_nothing() {
        let (engine, stub, root) = scaled_engine(
            "  - name: watcher\n    harness: configured\n    lifetime: permanent\n    max_sessions: 2\n    instances: 2\n",
        );
        engine.l3_service().reconcile_agents().await;
        let limit = |max_sessions| {
            let engine = engine.clone();
            async move {
                match engine
                    .handle_request(Request::AgentMaxSessions { scope: "demo".into(), name: "watcher".into(), max_sessions })
                    .await
                {
                    Response::Ok { data: Payload::MaxSessions { limit } } => Ok(limit),
                    Response::Error { message, .. } => Err(message),
                    other => panic!("{other:?}"),
                }
            }
        };
        let mut waiting = Vec::new();
        for title in ["first", "second"] {
            let task = engine
                .l4_service()
                .create(factory_core::task::NewTask {
                    title: title.into(),
                    instructions: "true".into(),
                    scope: Some("demo".into()),
                    agent: Some("watcher".into()),
                    worktree: Some(false),
                    ..Default::default()
                })
                .await
                .unwrap();
            engine.l4_service().start_run(&task.id, factory_core::run::Trigger::Manual).await;
            waiting.push(task.id);
        }
        let waits = |id: String| {
            let engine = engine.clone();
            async move { engine.l4.store.get(&id).await.unwrap().unwrap().slot_wait }
        };
        let stuck = waits(waiting[0].clone()).await.unwrap().stuck.unwrap();
        assert!(stuck.contains("raise it with `factory agent max-sessions demo watcher 3`"), "{stuck}");

        let raised = limit(3).await.unwrap();
        assert_eq!((raised.previous, raised.max_sessions, raised.warning), (Some(2), 3, None));
        engine.l4_service().recheck_capacity().await;
        assert!(waits(waiting[0].clone()).await.is_none(), "one slot, the first in the queue");
        let run = engine.l4.store.active_run(&waiting[0]).await.unwrap().unwrap();
        assert_eq!(waits(waiting[1].clone()).await.unwrap().stuck, None, "the second waits for that run, which ends");

        // Back to two, with three sessions open: all three stay.
        let lowered = limit(2).await.unwrap();
        assert!(lowered.warning.unwrap().contains("hold all of its max_sessions (2)"));
        engine.l3_service().supervise_agents().await;
        engine.l4_service().recheck_capacity().await;
        assert!(stub.stopped_handles().is_empty(), "nothing was stopped");
        assert_eq!(engine.l4.store.active_run(&waiting[0]).await.unwrap().map(|r| r.id), Some(run.id));
        assert_eq!(rows(&engine).await, ["demo/watcher", "demo/watcher#2"]);

        let before = std::fs::read_to_string(config_file(&root)).unwrap();
        let e = limit(1).await.unwrap_err();
        assert!(e.contains("instances: 2 but max_sessions: 1"), "{e}");
        assert_eq!(std::fs::read_to_string(config_file(&root)).unwrap(), before);
        let said = journal(&engine).await;
        assert!(
            said.iter().any(|(source, kind, message)| source == "owner"
                && kind == "agent_max_sessions_set"
                && message == "demo/watcher max_sessions set by the owner: watcher in demo: max_sessions 2 -> 3"),
            "{said:#?}"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn scaling_down_never_stops_a_busy_or_attended_instance_and_drains_it_once_idle() {
        let (engine, stub, root) = scaled_engine(THREE_WATCHERS);
        engine.l3_service().reconcile_agents().await;
        // #3 is in the middle of a turn; a person has #2's terminal open.
        stub.set_status("demo/watcher#3", RuntimeStatus::Working);
        engine.l3_service().agent_screen("demo/watcher#2").await.unwrap();

        let report = scale(&engine, Some(1), None).await.unwrap();
        assert_eq!((report.previous, report.wanted, report.up), (3, 1, 3));
        assert!(report.stopped.is_empty(), "{report:?}");
        let kept: Vec<(&str, KeptUp)> = report.kept.iter().map(|k| (k.id.as_str(), k.why)).collect();
        assert_eq!(kept, [("demo/watcher#3", KeptUp::Working), ("demo/watcher#2", KeptUp::Attached)]);
        assert!(report.summary().contains("demo/watcher#3 left up because it is working"), "{}", report.summary());
        assert!(stub.stopped_handles().is_empty(), "nothing was forced down");
        assert!(std::fs::read_to_string(config_file(&root)).unwrap().contains("instances: 1\n"));

        // #3 finishes its turn: the next supervision tick takes it. #2 is
        // still in front of somebody, so it stays.
        stub.set_status("demo/watcher#3", RuntimeStatus::Idle);
        engine.l3_service().supervise_agents().await;
        assert_eq!(stub.stopped_handles(), [StubRuntime::handle("demo/watcher#3")]);
        assert_eq!(rows(&engine).await, ["demo/watcher", "demo/watcher#2"]);
        assert!(!engine.l3.agents.get_agent("demo/watcher#2").await.unwrap().unwrap().declared, "left up, not wanted");
        // A surplus instance that dies is not brought back.
        assert_eq!(stub.starts.lock().unwrap().len(), 3);

        // Wanted again before it went: #2 is one of the count once more, and
        // brought back should it die; #3 is started afresh.
        let report = scale(&engine, Some(3), None).await.unwrap();
        assert_eq!(report.started, ["demo/watcher#3"]);
        assert_eq!(started(&stub, 4).await.last().map(String::as_str), Some("demo/watcher#3"));
        assert!(engine.l3.agents.get_agent("demo/watcher#2").await.unwrap().unwrap().declared);
        scale(&engine, Some(1), None).await.unwrap();

        // The terminal is closed: #2 goes too, and #1 is left alone.
        engine.l3.attention.forget("demo/watcher#2");
        engine.l3_service().supervise_agents().await;
        assert_eq!(rows(&engine).await, ["demo/watcher"]);
        assert_eq!(stub.stopped_handles().len(), 3);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn scaling_down_idle_instances_stops_the_highest_first() {
        let (engine, stub, root) = scaled_engine(THREE_WATCHERS);
        engine.l3_service().reconcile_agents().await;
        let report = scale(&engine, None, Some(-2)).await.unwrap();
        assert_eq!(report.stopped, ["demo/watcher#3", "demo/watcher#2"]);
        assert_eq!(report.up, 1);
        assert_eq!(
            stub.stopped_handles(),
            [StubRuntime::handle("demo/watcher#3"), StubRuntime::handle("demo/watcher#2")]
        );
        // Admission sees the slots come back at once.
        let cap = engine.l4_service().capacity_for("demo", "watcher", Some(5)).await.unwrap();
        assert_eq!(cap.in_use, 1);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_scale_no_daemon_could_keep_is_refused_with_the_file_untouched() {
        let (engine, stub, root) = scaled_engine(&format!(
            "{THREE_WATCHERS}  - name: builder\n    harness: configured\n"
        ));
        engine.l3_service().reconcile_agents().await;
        let before = std::fs::read_to_string(config_file(&root)).unwrap();
        let starts = stub.starts.lock().unwrap().len();

        let e = scale(&engine, Some(0), None).await.unwrap_err();
        assert!(e.contains("keep nothing up"), "{e}");
        let e = scale(&engine, None, Some(-3)).await.unwrap_err();
        assert!(e.contains("keep nothing up"), "{e}");
        let e = scale(&engine, Some(6), None).await.unwrap_err();
        assert!(e.contains("instances: 6 but max_sessions: 5"), "names both numbers: {e}");
        let e = match engine
            .handle_request(Request::AgentScale { scope: "demo".into(), name: "builder".into(), instances: Some(2), by: None })
            .await
        {
            Response::Error { message, .. } => message,
            other => panic!("{other:?}"),
        };
        assert!(e.contains("task agent"), "{e}");
        let e = match engine
            .handle_request(Request::AgentScale { scope: "demo".into(), name: "nobody".into(), instances: Some(2), by: None })
            .await
        {
            Response::Error { message, .. } => message,
            other => panic!("{other:?}"),
        };
        assert!(e.contains("no local agent declaration"), "{e}");

        assert_eq!(std::fs::read_to_string(config_file(&root)).unwrap(), before, "byte for byte");
        assert_eq!(stub.starts.lock().unwrap().len(), starts, "nothing started");
        assert!(stub.stopped_handles().is_empty(), "nothing stopped");
        // The same count again is not an error, and writes nothing.
        let report = scale(&engine, Some(3), None).await.unwrap();
        assert_eq!((report.previous, report.wanted, report.up), (3, 3, 3));
        assert_eq!(std::fs::read_to_string(config_file(&root)).unwrap(), before);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_gone_instance_is_brought_back_as_itself() {
        let (engine, stub, root) =
            recording_engine(&format!("name: demo\npath: .\nruntime: stub\nagents:\n{THREE_WATCHERS}"));
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/watcher#2", RuntimeStatus::Gone);
        engine.l3_service().supervise_agents().await;
        assert_eq!(stub.started_ids().last().map(String::as_str), Some("demo/watcher#2"));
        assert_eq!(stub.starts.lock().unwrap().len(), 4, "only the one that went");
        std::fs::remove_dir_all(root).ok();
    }

    /// `demo/keeper` as it is after some time up: started an hour ago, last
    /// seen two minutes ago, in `conversation`.
    async fn long_up(engine: &Engine, conversation: Option<&str>) {
        let mut agent = instance(engine, "demo/keeper").await;
        agent.started_at = Utc::now() - chrono::Duration::hours(1);
        agent.last_seen_at = Utc::now() - chrono::Duration::minutes(2);
        agent.conversation = conversation.map(str::to_string);
        engine.l3.agents.put_agent(&agent).await.unwrap();
    }

    /// The conversation each start so far was asked to resume.
    fn resumed(stub: &StubRuntime) -> Vec<Option<String>> {
        let starts = stub.starts.lock().unwrap();
        starts
            .iter()
            .map(|s| s.launch.args.iter().position(|a| a == "--resume").map(|at| s.launch.args[at + 1].clone()))
            .collect()
    }

    #[tokio::test]
    async fn an_agent_whose_session_went_comes_back_on_its_conversation_whoever_notices() {
        // The supervisor, and the reconcile of a daemon that comes up after
        // the host did: both find the row live and its session gone.
        for daemon_restarted in [false, true] {
            let (engine, stub, root) = recording_engine(&keeper("[--model, opus]"));
            engine.l3_service().reconcile_agents().await;
            long_up(&engine, Some(CONVERSATION)).await;
            stub.set_status("demo/keeper", RuntimeStatus::Gone);
            match daemon_restarted {
                true => engine.l3_service().reconcile_agents().await,
                false => engine.l3_service().supervise_agents().await,
            }

            assert_eq!(resumed(&stub), [None, Some(CONVERSATION.to_string())]);
            let back = instance(&engine, "demo/keeper").await;
            assert_eq!((back.state, back.conversation.as_deref()), (AgentState::Ready, Some(CONVERSATION)));
            assert_eq!(*stub.cleared.lock().unwrap(), [StubRuntime::handle("demo/keeper")], "the old pane is cleared away");
            assert!(stub.stopped_handles().is_empty(), "and never its whole tab");
            engine.l3_service().supervise_agents().await;
            assert_eq!(stub.starts.lock().unwrap().len(), 2, "once");
            std::fs::remove_dir_all(root).ok();
        }
    }

    #[tokio::test]
    async fn what_a_person_has_in_front_of_them_is_not_cleared_away() {
        let (engine, stub, root) = recording_engine(&keeper("[]"));
        engine.l3_service().reconcile_agents().await;
        long_up(&engine, Some(CONVERSATION)).await;
        engine.l3_service().agent_screen("demo/keeper").await.unwrap();
        stub.set_status("demo/keeper", RuntimeStatus::Gone);
        engine.l3_service().supervise_agents().await;
        assert_eq!(stub.starts.lock().unwrap().len(), 2, "it still comes back");
        assert!(stub.cleared.lock().unwrap().is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_conversation_that_does_not_open_gives_way_to_a_new_one_and_a_runtime_that_is_down_does_not() {
        let (engine, stub, root) = recording_engine(&keeper("[]"));
        engine.l3_service().reconcile_agents().await;
        let known = Some(CONVERSATION.to_string());

        // Nothing starts at all: the conversation is not what is wrong, and
        // the next tick goes back to it.
        long_up(&engine, Some(CONVERSATION)).await;
        stub.set_status("demo/keeper", RuntimeStatus::Gone);
        stub.failing.store(true, std::sync::atomic::Ordering::SeqCst);
        engine.l3_service().supervise_agents().await;
        assert_eq!(resumed(&stub), [None, known.clone(), None]);
        let down = instance(&engine, "demo/keeper").await;
        assert_eq!((down.state, down.conversation.as_deref()), (AgentState::Gone, Some(CONVERSATION)));

        // Only the resume fails: a new conversation, in the same tick.
        stub.failing.store(false, std::sync::atomic::Ordering::SeqCst);
        stub.resume_failing.store(true, std::sync::atomic::Ordering::SeqCst);
        engine.l3_service().supervise_agents().await;
        assert_eq!(resumed(&stub)[3..], [known, None]);
        let up = instance(&engine, "demo/keeper").await;
        assert_eq!((up.state, up.conversation), (AgentState::Ready, None));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_agent_that_goes_right_after_it_came_back_is_not_resumed_again() {
        let (engine, stub, root) = recording_engine(&keeper("[]"));
        engine.l3_service().reconcile_agents().await;
        long_up(&engine, Some(CONVERSATION)).await;
        for _ in 0..2 {
            stub.set_status("demo/keeper", RuntimeStatus::Gone);
            engine.l3_service().supervise_agents().await;
        }
        assert_eq!(resumed(&stub), [None, Some(CONVERSATION.to_string()), None]);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn the_supervisor_notes_the_conversation_a_live_agent_is_in_about_once_a_minute() {
        let (engine, stub, root) =
            recording_engine("name: demo\npath: .\nruntime: stub\nagents:\n  - name: keeper\n    harness: bypid\n    lifetime: permanent\n");
        engine.l3_service().reconcile_agents().await;
        let noted = |last: Option<&'static str>, pids: &'static [u32]| {
            let (engine, stub) = (engine.clone(), stub.clone());
            async move {
                long_up(&engine, last).await;
                stub.set_processes("demo/keeper", pids);
                engine.l3_service().supervise_agents().await;
                instance(&engine, "demo/keeper").await.conversation
            }
        };
        assert_eq!(noted(None, &[17, 4242]).await.as_deref(), Some("by-pid"));
        assert_eq!(noted(Some("before"), &[4242]).await.as_deref(), Some("by-pid"), "it moved to another");
        assert_eq!(noted(Some("before"), &[17]).await.as_deref(), Some("before"), "nobody says: left as it was");
        assert_eq!(noted(Some("before"), &[5150]).await, None, "nothing said in this one yet");
        std::fs::remove_dir_all(root).ok();
    }

    /// A harness that keeps its conversation by process id, as Claude Code
    /// does in `~/.claude/sessions/<pid>.json`: pid 4242 is in `by-pid`, and
    /// pid 5150 in `unsaid`, which nothing has been said in yet.
    struct ByPid {
        name: &'static str,
        resumes: bool,
    }

    #[async_trait]
    impl factory_core::adapter::agent::Agent for ByPid {
        fn name(&self) -> &str {
            self.name
        }
        async fn launch_spec(&self, _ctx: &AgentContext) -> Result<factory_core::adapter::agent::LaunchSpec> {
            Ok(factory_core::adapter::agent::LaunchSpec {
                kind: factory_core::adapter::agent::LaunchKind::Named("bypid".into()),
                args: Vec::new(),
                env: Default::default(),
                agent_kind: None,
            })
        }
        async fn prompt(&self, _ctx: &AgentContext) -> Result<String> {
            Ok(String::new())
        }
        fn resume_spec(&self, session_id: &str) -> Option<factory_core::adapter::agent::ResumeSpec> {
            self.resumes.then(|| factory_core::adapter::agent::ResumeSpec { args: vec!["--session".into(), session_id.into()] })
        }
        fn live_conversation(&self, pid: u32) -> Option<LiveConversation> {
            match pid {
                4242 => Some(LiveConversation::In("by-pid".to_string())),
                5150 => Some(LiveConversation::Empty("unsaid".to_string())),
                _ => None,
            }
        }
        fn transcript(&self, conversation: &str) -> Option<factory_core::adapter::agent::Transcript> {
            use factory_core::chat::{ChatMessage, Speaker};
            fn entry(line: &serde_json::Value) -> Vec<ChatMessage> {
                let said = |key: &str, from| line[key].as_str().map(|text| ChatMessage { from, text: text.into(), at: None, tool: None });
                said("person", Speaker::Person).or_else(|| said("agent", Speaker::Agent)).into_iter().collect()
            }
            let path = chat_file(conversation);
            path.is_file().then_some(factory_core::adapter::agent::Transcript { path, entry })
        }
    }

    /// Where `ByPid` writes a conversation.
    pub(crate) fn chat_file(conversation: &str) -> PathBuf {
        std::env::temp_dir().join(format!("factory-bypid-{}-{conversation}.jsonl", std::process::id()))
    }

    /// A standing claude-code agent, `demo/keeper`, declared with `args`.
    fn keeper(args: &str) -> String {
        format!(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: keeper\n    harness: claude-code\n    lifetime: permanent\n    args: {args}\n"
        )
    }

    const CONVERSATION: &str = "59edd824-a565-46f8-a94a-b0555ddc645b";

    async fn restart(engine: &Arc<Engine>, id: &str, fresh: bool) -> std::result::Result<Restarted, String> {
        match ask(engine, Request::AgentRestart { id: id.into(), fresh }).await? {
            Payload::Restarted { restart } => Ok(restart),
            other => panic!("{other:?}"),
        }
    }

    /// One instance's row as it is stored, to compare byte for byte.
    async fn row(engine: &Engine, id: &str) -> serde_json::Value {
        serde_json::to_value(instance(engine, id).await).unwrap()
    }

    #[tokio::test]
    async fn an_idle_claude_agent_comes_back_on_its_own_conversation_with_the_args_declared_now() {
        let (engine, stub, root) = recording_engine(&keeper("[--model, sonnet]"));
        engine.l3_service().reconcile_agents().await;
        engine.l3_service().set_agent_role("demo/keeper", Some(Role::foreman())).await.unwrap();
        let before = instance(&engine, "demo/keeper").await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        stub.set_usage("demo/keeper", "claude-code", CONVERSATION);
        // The declaration has moved on since it started; the restart reads it
        // as it is now.
        engine.shared.factory.write().unwrap().config.scopes[0].agents[0].args = vec!["--model".into(), "opus".into()];

        let restarted = restart(&engine, "demo/keeper", false).await.unwrap();
        assert_eq!(restarted.conversation.as_deref(), Some(CONVERSATION));
        assert_eq!(restarted.summary(), format!("demo/keeper resumed conversation {CONVERSATION}"));
        assert_eq!(restarted.previous_session, StubRuntime::handle("demo/keeper"));
        assert!(restarted.agent.token.is_none(), "the answer is redacted");

        let starts = stub.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 2, "the first start, then the restart's");
        let args = &starts[1].launch.args;
        assert_eq!(&args[..2], ["--resume", CONVERSATION], "the conversation first: {args:?}");
        assert_eq!(&args[args.len() - 2..], ["--model", "opus"], "the args declared now, last: {args:?}");
        assert!(!args.iter().any(|a| a == "sonnet"), "{args:?}");
        assert!(!starts[0].launch.args.iter().any(|a| a == "--resume"));
        assert_eq!((starts[1].id.as_str(), starts[1].name.as_str()), ("demo/keeper", "factory-demo-keeper"));
        assert_eq!(stub.stopped_handles(), [StubRuntime::handle("demo/keeper")]);

        // The same id and instance, the role it was given, a new identity.
        let after = instance(&engine, "demo/keeper").await;
        assert_eq!((after.id.as_str(), after.instance, after.state), ("demo/keeper", 1, AgentState::Ready));
        assert_eq!((after.role.clone(), after.assigned_role.clone()), (Role::foreman(), Some(Role::foreman())));
        assert!(after.token.is_some() && after.token != before.token, "a fresh token, as any start gives");
        assert_eq!(after.conversation.as_deref(), Some(CONVERSATION));

        // Journaled: who asked, the session it left and the one it is in,
        // and the conversation.
        let handle = StubRuntime::handle("demo/keeper");
        let journal = journal(&engine).await;
        assert!(
            journal.iter().any(|(source, kind, message)| source == "owner"
                && kind == "agent_restarted"
                && *message
                    == format!("demo/keeper restarted by the owner: session {handle} -> {handle}; resumed conversation {CONVERSATION}")),
            "{journal:#?}"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_attached_working_or_blocked_instance_is_refused_and_left_exactly_as_it_was() {
        let (engine, stub, root) = recording_engine(&keeper("[--model, opus]"));
        engine.l3_service().reconcile_agents().await;
        stub.set_usage("demo/keeper", "claude-code", CONVERSATION);
        let before = row(&engine, "demo/keeper").await;

        for (status, words) in [(RuntimeStatus::Working, "it is working"), (RuntimeStatus::Blocked, "it is waiting on an answer")] {
            stub.set_status("demo/keeper", status);
            for fresh in [false, true] {
                let e = restart(&engine, "demo/keeper", fresh).await.unwrap_err();
                assert!(e.contains(&format!("demo/keeper is busy: {words}. Nothing was stopped")), "{e}");
            }
        }
        // Idle, but somebody has its terminal open.
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        engine.l3_service().agent_screen("demo/keeper").await.unwrap();
        let e = restart(&engine, "demo/keeper", false).await.unwrap_err();
        assert!(e.contains("demo/keeper is busy: its terminal was open in Factory"), "{e}");

        assert_eq!(row(&engine, "demo/keeper").await, before, "the row, field for field");
        assert!(stub.stopped_handles().is_empty(), "nothing stopped");
        assert_eq!(stub.starts.lock().unwrap().len(), 1, "nothing started");
        let journal = journal(&engine).await;
        let refused = journal.iter().filter(|(_, kind, _)| kind == "agent_restart_refused").count();
        assert_eq!(refused, 5, "{journal:#?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn with_no_conversation_known_it_is_refused_and_fresh_starts_it_on_a_new_one() {
        let (engine, stub, root) = recording_engine(&keeper("[--model, opus]"));
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        let before = row(&engine, "demo/keeper").await;

        let e = restart(&engine, "demo/keeper", false).await.unwrap_err();
        assert!(e.contains("no conversation is known for demo/keeper"), "{e}");
        assert!(e.contains("the stub observer has no source for usage") && e.contains("no process in its session"), "says why: {e}");
        assert!(e.contains("factory agent restart demo/keeper --fresh"), "{e}");
        assert!(!e.contains("busy"), "not something a later tick fixes: {e}");
        assert_eq!(row(&engine, "demo/keeper").await, before);
        assert!(stub.stopped_handles().is_empty());

        let restarted = restart(&engine, "demo/keeper", true).await.unwrap();
        assert_eq!((restarted.conversation.as_deref(), restarted.left.as_deref()), (None, None));
        assert_eq!(restarted.summary(), "demo/keeper restarted fresh");
        let starts = stub.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 2);
        assert!(!starts[1].launch.args.iter().any(|a| a == "--resume"), "{:?}", starts[1].launch.args);
        assert_eq!(instance(&engine, "demo/keeper").await.conversation, None);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_conversation_kept_by_process_is_found_and_written_down_before_anything_stops() {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: one\n    harness: bypid\n    lifetime: permanent\n  \
             - name: two\n    harness: bypid-noresume\n    lifetime: permanent\n",
        );
        engine.l3_service().reconcile_agents().await;
        for id in ["demo/one", "demo/two"] {
            stub.set_status(id, RuntimeStatus::Idle);
            // No usage, so the harness's own record by pid is what says.
            stub.set_processes(id, &[17, 4242]);
        }

        // A harness that cannot resume is refused with nothing stopped, but
        // the conversation it found is on the row for whoever comes next.
        let e = restart(&engine, "demo/two", false).await.unwrap_err();
        assert!(e.contains("is in conversation by-pid, but the bypid-noresume adapter declares no way to resume one"), "{e}");
        assert_eq!(instance(&engine, "demo/two").await.conversation.as_deref(), Some("by-pid"));
        assert!(stub.stopped_handles().is_empty());
        // `--fresh` goes ahead, and says which conversation it left.
        let fresh = restart(&engine, "demo/two", true).await.unwrap();
        assert_eq!(fresh.left.as_deref(), Some("by-pid"));
        assert_eq!(fresh.summary(), "demo/two restarted fresh, leaving conversation by-pid");

        let restarted = restart(&engine, "demo/one", false).await.unwrap();
        assert_eq!(restarted.conversation.as_deref(), Some("by-pid"));
        let starts = stub.starts.lock().unwrap().clone();
        let last = starts.last().unwrap();
        assert_eq!((last.id.as_str(), &last.launch.args[..2]), ("demo/one", &["--session".to_string(), "by-pid".to_string()][..]));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_process_the_usage_lists_by_its_pid_is_never_the_conversation_a_restart_resumes() {
        let (engine, stub, root) =
            recording_engine("name: demo\npath: .\nruntime: stub\nagents:\n  - name: one\n    harness: bypid\n    lifetime: permanent\n");
        engine.l3_service().reconcile_agents().await;
        // What Irrlicht answers for a process whose conversation it does not
        // know, and a harness that keeps no record of that process either.
        stub.set_status("demo/one", RuntimeStatus::Idle);
        stub.set_usage("demo/one", "bypid", "proc-17");
        stub.set_processes("demo/one", &[17]);
        let before = row(&engine, "demo/one").await;

        let e = restart(&engine, "demo/one", false).await.unwrap_err();
        assert!(e.contains("no conversation is known for demo/one"), "{e}");
        assert!(e.contains("its usage names no bypid conversation"), "says why: {e}");
        assert!(e.contains("nothing was stopped"), "{e}");
        assert_eq!(row(&engine, "demo/one").await, before, "and nothing written down as its conversation");
        assert!(stub.stopped_handles().is_empty(), "nothing stopped");
        assert_eq!(stub.starts.lock().unwrap().len(), 1, "nothing started");

        // The harness knows which conversation the process is in.
        let resumed = |stub: &StubRuntime| stub.starts.lock().unwrap().last().unwrap().launch.args[..2].to_vec();
        stub.set_usage("demo/one", "bypid", "proc-4242");
        stub.set_processes("demo/one", &[17, 4242]);
        let restarted = restart(&engine, "demo/one", false).await.unwrap();
        assert_eq!(restarted.conversation.as_deref(), Some("by-pid"));
        assert_eq!(resumed(&stub), ["--session", "by-pid"]);

        // A conversation the usage does name wins, listed after a process or not.
        stub.set_status("demo/one", RuntimeStatus::Idle);
        stub.set_usage_listing("demo/one", "bypid", &["proc-4242", CONVERSATION]);
        let restarted = restart(&engine, "demo/one", false).await.unwrap();
        assert_eq!(restarted.conversation.as_deref(), Some(CONVERSATION));
        assert_eq!(resumed(&stub), ["--session", CONVERSATION]);
        assert_eq!(instance(&engine, "demo/one").await.conversation.as_deref(), Some(CONVERSATION));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_conversation_nothing_was_said_in_is_restarted_fresh_without_asking_for_fresh() {
        let (engine, stub, root) =
            recording_engine("name: demo\npath: .\nruntime: stub\nagents:\n  - name: one\n    harness: bypid\n    lifetime: permanent\n");
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/one", RuntimeStatus::Idle);
        stub.set_processes("demo/one", &[17, 5150]);

        let restarted = restart(&engine, "demo/one", false).await.unwrap();
        assert_eq!(
            (restarted.conversation.as_deref(), restarted.left.as_deref(), restarted.empty.as_deref()),
            (None, None, Some("unsaid"))
        );
        assert_eq!(restarted.summary(), "demo/one restarted fresh: nothing had been said in conversation unsaid");
        let starts = stub.starts.lock().unwrap().clone();
        assert_eq!(starts.len(), 2, "the first start, then the restart's");
        assert!(!starts[1].launch.args.iter().any(|a| a == "--session"), "{:?}", starts[1].launch.args);
        assert_eq!(instance(&engine, "demo/one").await.conversation, None, "nothing worth writing down");
        let journal = journal(&engine).await;
        assert!(
            journal.iter().any(|(_, kind, message)| kind == "agent_restarted"
                && message.ends_with("fresh conversation, unsaid had nothing said in it")),
            "{journal:#?}"
        );
        std::fs::remove_dir_all(root).ok();
    }

    /// Two instances of a claude-code agent with arguments of its own.
    const TWO_KEEPERS: &str = "  - name: keeper\n    harness: claude-code\n    lifetime: permanent\n    instances: 2\n    \
                               args: [--permission-mode, auto, --model, opus]\n";

    async fn choose(
        engine: &Arc<Engine>,
        id: &str,
        choice: Option<(&str, Option<&str>)>,
        force: bool,
    ) -> std::result::Result<HarnessChosen, String> {
        let choice = choice.map(|(harness, model)| HarnessChoice { harness: harness.into(), model: model.map(Into::into) });
        match ask(engine, Request::AgentHarness { id: id.into(), choice, force }).await? {
            Payload::HarnessChosen { chosen } => Ok(chosen),
            other => panic!("{other:?}"),
        }
    }

    /// The program an instance was last started as, and its arguments after
    /// the adapter's own.
    fn last_start(stub: &StubRuntime) -> (String, String, Vec<String>) {
        let starts = stub.starts.lock().unwrap();
        let last = starts.last().unwrap();
        let factory_core::adapter::agent::LaunchKind::Named(program) = &last.launch.kind else {
            panic!("{:?}", last.launch.kind)
        };
        (last.id.clone(), program.clone(), last.launch.args.clone())
    }

    #[tokio::test]
    async fn one_instance_goes_onto_another_harness_and_model_and_stays_there() {
        let (engine, stub, root) = scaled_engine(TWO_KEEPERS);
        engine.l3_service().reconcile_agents().await;
        engine.l3_service().set_agent_role("demo/keeper", Some(Role::foreman())).await.unwrap();
        let config = std::fs::read_to_string(config_file(&root)).unwrap();
        let first = row(&engine, "demo/keeper").await;
        stub.set_status("demo/keeper#2", RuntimeStatus::Idle);
        stub.set_usage("demo/keeper#2", "claude-code", CONVERSATION);

        let chosen = choose(&engine, "demo/keeper#2", Some(("codex", Some("gpt-6-sol"))), false).await.unwrap();
        assert!(chosen.changed && chosen.restarted && chosen.chosen);
        assert_eq!(chosen.left.as_deref(), Some(CONVERSATION), "the conversation left behind is named");
        assert_eq!(
            chosen.summary(),
            format!("demo/keeper#2 runs on codex with gpt-6-sol, on a new session, leaving conversation {CONVERSATION}")
        );
        assert!(chosen.agent.token.is_none(), "the answer is redacted");

        // A new codex session with that model, and none of claude's arguments.
        let (id, program, args) = last_start(&stub);
        assert_eq!((id.as_str(), program.as_str()), ("demo/keeper#2", "codex"));
        assert_eq!(&args[args.len() - 2..], ["--model", "gpt-6-sol"]);
        assert!(!args.iter().any(|a| a == "--permission-mode" || a == "opus" || a == CONVERSATION), "{args:?}");
        let second = instance(&engine, "demo/keeper#2").await;
        assert_eq!((second.agent.as_str(), second.role.clone(), second.conversation.clone()), ("codex", Role::foreman(), None));

        // The other instance and the config are as they were.
        assert_eq!(row(&engine, "demo/keeper").await, first);
        assert_eq!(stub.stopped_handles(), [StubRuntime::handle("demo/keeper#2")]);
        assert_eq!(std::fs::read_to_string(config_file(&root)).unwrap(), config);

        // The roster says who runs what, and what the config says.
        let Payload::Scopes { scopes, .. } = ask(&engine, Request::Agents).await.unwrap() else { panic!() };
        let agent = scopes[0].agents.iter().find(|a| a.name == "keeper").unwrap();
        assert_eq!((agent.adapter.as_str(), agent.model.as_deref()), ("claude-code", Some("opus")));
        let on: Vec<_> = agent.instances.iter().map(|i| (i.harness.as_str(), i.model.as_deref(), i.harness_chosen)).collect();
        assert_eq!(on, [("claude-code", Some("opus"), false), ("codex", Some("gpt-6-sol"), true)]);

        // It outlives a plain restart, which resumes codex's conversation, ...
        stub.set_status("demo/keeper#2", RuntimeStatus::Idle);
        stub.set_usage("demo/keeper#2", "codex", "codex-thread");
        let restarted = restart(&engine, "demo/keeper#2", false).await.unwrap();
        assert_eq!(restarted.conversation.as_deref(), Some("codex-thread"));
        let (_, program, args) = last_start(&stub);
        assert_eq!((program.as_str(), &args[..2]), ("codex", &["resume".to_string(), "codex-thread".to_string()][..]));
        assert_eq!(&args[args.len() - 2..], ["--model", "gpt-6-sol"]);

        // ... and its session dying under it.
        let mut dead = instance(&engine, "demo/keeper#2").await;
        dead.started_at = Utc::now() - chrono::Duration::hours(1);
        engine.l3.agents.put_agent(&dead).await.unwrap();
        stub.set_status("demo/keeper#2", RuntimeStatus::Gone);
        engine.l3_service().supervise_agents().await;
        let (id, program, args) = last_start(&stub);
        assert_eq!((id.as_str(), program.as_str()), ("demo/keeper#2", "codex"));
        assert_eq!(&args[..2], ["resume", "codex-thread"]);

        // Back to the config's, on a new session again.
        stub.set_status("demo/keeper#2", RuntimeStatus::Idle);
        let back = choose(&engine, "demo/keeper#2", None, false).await.unwrap();
        assert_eq!((back.chosen, back.restarted, back.left.as_deref()), (false, true, Some("codex-thread")));
        let (_, program, args) = last_start(&stub);
        assert_eq!(program, "claude");
        assert_eq!(&args[args.len() - 4..], ["--permission-mode", "auto", "--model", "opus"]);

        let journal = journal(&engine).await;
        assert!(
            journal.iter().any(|(source, kind, message)| source == "owner"
                && kind == "agent_harness_chosen"
                && message.contains("demo/keeper#2 runs on codex with gpt-6-sol")
                && message.contains(CONVERSATION)
                && message.ends_with("asked by the owner")),
            "{journal:#?}"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn another_model_on_the_declared_harness_keeps_the_other_declared_arguments() {
        let (engine, stub, root) = scaled_engine(TWO_KEEPERS);
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);

        choose(&engine, "demo/keeper", Some(("claude-code", Some(" sonnet "))), false).await.unwrap();
        let (_, _, args) = last_start(&stub);
        assert_eq!(&args[args.len() - 4..], ["--permission-mode", "auto", "--model", "sonnet"]);
        assert!(!args.iter().any(|a| a == "opus"), "{args:?}");
        // No model at all is the harness's own default, not the declared one.
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        choose(&engine, "demo/keeper", Some(("claude-code", None)), false).await.unwrap();
        let (_, _, args) = last_start(&stub);
        assert_eq!(&args[args.len() - 2..], ["--permission-mode", "auto"]);
        // What the config says anyway is not a choice: it follows the config.
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        let same = choose(&engine, "demo/keeper", Some(("claude-code", Some("opus"))), false).await.unwrap();
        assert!(!same.chosen && same.restarted);
        assert_eq!(instance(&engine, "demo/keeper").await.assigned_harness, None);
        // And asking for what it is on already restarts nothing.
        let starts = stub.starts.lock().unwrap().len();
        let again = choose(&engine, "demo/keeper", None, false).await.unwrap();
        assert!(!again.changed && !again.restarted);
        assert_eq!(stub.starts.lock().unwrap().len(), starts);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_busy_instance_is_switched_only_when_told_to_go_ahead() {
        let (engine, stub, root) = scaled_engine(TWO_KEEPERS);
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Working);
        let before = row(&engine, "demo/keeper").await;

        let e = choose(&engine, "demo/keeper", Some(("codex", None)), false).await.unwrap_err();
        assert!(e.contains("demo/keeper is busy: it is working. Nothing was stopped"), "{e}");
        assert_eq!(row(&engine, "demo/keeper").await, before, "and the choice is not kept either");
        assert!(stub.stopped_handles().is_empty());

        // The runtime would not let go of it: still on what it was on.
        stub.stop_failing.store(true, std::sync::atomic::Ordering::SeqCst);
        let e = choose(&engine, "demo/keeper", Some(("codex", None)), true).await.unwrap_err();
        assert!(e.contains("would not stop"), "{e}");
        assert_eq!(instance(&engine, "demo/keeper").await.assigned_harness, None);
        stub.stop_failing.store(false, std::sync::atomic::Ordering::SeqCst);

        let chosen = choose(&engine, "demo/keeper", Some(("codex", None)), true).await.unwrap();
        assert!(chosen.restarted);
        assert_eq!(last_start(&stub).1, "codex");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_stopped_instance_stays_stopped_and_starts_on_what_was_chosen_for_it() {
        let (engine, stub, root) = scaled_engine(TWO_KEEPERS);
        engine.l3_service().reconcile_agents().await;
        ask(&engine, Request::AgentStop { id: "demo/keeper#2".into() }).await.unwrap();
        let starts = stub.starts.lock().unwrap().len();

        let chosen = choose(&engine, "demo/keeper#2", Some(("pi", Some("local/qwen"))), false).await.unwrap();
        assert!(chosen.changed && !chosen.restarted);
        assert_eq!(chosen.summary(), "demo/keeper#2 runs on pi with local/qwen once it starts");
        engine.l3_service().supervise_agents().await;
        assert_eq!(stub.starts.lock().unwrap().len(), starts, "choosing is not starting");
        assert_eq!(instance(&engine, "demo/keeper#2").await.state, AgentState::Stopped);

        ask(&engine, Request::AgentStart { scope: "demo".into(), name: "keeper".into(), instance: Some(2) }).await.unwrap();
        let (_, program, args) = last_start(&stub);
        assert_eq!((program.as_str(), &args[args.len() - 2..]), ("pi", &["--model".to_string(), "local/qwen".to_string()][..]));

        // A rename moves the choice along with the instance.
        ask(&engine, Request::AgentRename { scope: "demo".into(), from: "keeper".into(), to: "guard".into() }).await.unwrap();
        let moved = instance(&engine, "demo/guard#2").await.assigned_harness;
        assert_eq!(moved.map(|c| c.harness).as_deref(), Some("pi"));
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_choice_nothing_could_start_is_refused_before_anything_stops() {
        let (engine, stub, root) = scaled_engine(&format!("{TWO_KEEPERS}  - name: runner\n    harness: claude-code\n"));
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        let before = row(&engine, "demo/keeper").await;
        for (harness, model, words) in [
            ("no-such-harness", None, "no-such-harness"),
            ("shell", None, "talks to no model"),
            ("codex", Some("--yolo"), "is not the name of a model"),
        ] {
            let e = choose(&engine, "demo/keeper", Some((harness, model)), true).await.unwrap_err();
            assert!(e.contains(words), "{e}");
        }
        let e = choose(&engine, "demo/runner", Some(("codex", None)), true).await.unwrap_err();
        assert!(e.contains("demo/runner"), "a task agent has no instance: {e}");
        assert_eq!(row(&engine, "demo/keeper").await, before);
        assert!(stub.stopped_handles().is_empty());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_codex_model_known_not_to_be_served_is_refused_and_an_unread_list_refuses_nothing() {
        let (engine, stub, root) = scaled_engine(TWO_KEEPERS);
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        stub.set_status("demo/keeper#2", RuntimeStatus::Idle);
        choose(&engine, "demo/keeper#2", Some(("codex", Some("gpt-gone"))), false).await.unwrap();

        engine.l1.codex_models.record(factory_infrastructure::codex_models::Observation {
            client_version: Some("0.180.0".into()),
            served: vec![factory_kernel::CodexServedModel { slug: "gpt-6-sol".into(), hidden: false }],
            observed_at: Some(Utc::now()),
            ..Default::default()
        });
        let before = row(&engine, "demo/keeper").await;
        let stopped = stub.stopped_handles();
        let e = choose(&engine, "demo/keeper", Some(("codex", Some("gpt-gone"))), true).await.unwrap_err();
        assert!(e.contains("model gpt-gone is not served") && e.contains("served: gpt-6-sol"), "{e}");
        assert_eq!(row(&engine, "demo/keeper").await, before);
        assert_eq!(stub.stopped_handles(), stopped, "nothing stopped");
        choose(&engine, "demo/keeper", Some(("codex", Some("gpt-6-sol"))), false).await.unwrap();
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_harness_answers_with_its_models_or_says_why_it_has_none() {
        let (engine, _, root) = scaled_engine(TWO_KEEPERS);
        let models = |harness: &str| ask(&engine, Request::HarnessModels { harness: harness.into() });
        let Payload::HarnessModels { models: claude } = models("claude-code").await.unwrap() else { panic!() };
        assert!(claude.models.iter().any(|m| m == "opus") && claude.note.is_none(), "{claude:?}");
        let Payload::HarnessModels { models: unknown } = models("bypid").await.unwrap() else { panic!() };
        assert!(unknown.models.is_empty() && unknown.note.unwrap().contains("does not say"));
        assert!(models("no-such-harness").await.is_err());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn nothing_starts_an_instance_a_second_time_while_a_restart_is_in_the_middle_of_it() {
        let (engine, stub, root) = recording_engine(&keeper("[--model, opus]"));
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        stub.set_usage("demo/keeper", "claude-code", CONVERSATION);

        let gate = stub.close_gate();
        let restarting = tokio::spawn({
            let engine = engine.clone();
            async move { restart(&engine, "demo/keeper", false).await }
        });
        // The old session is stopped and gone, and the new one is being
        // started: its row says `starting` with no session -- what a
        // supervisor tick would otherwise take for a death.
        assert_eq!(started(&stub, 2).await.len(), 2);
        assert_eq!(stub.stopped_handles().len(), 1);
        let mid = instance(&engine, "demo/keeper").await;
        assert_eq!((mid.state, mid.session.is_none()), (AgentState::Starting, true));
        // Bounded: a supervisor that did start it would sit in that start
        // behind the gate, and this should fail rather than hang.
        for _ in 0..3 {
            let tick = tokio::time::timeout(Duration::from_secs(5), engine.l3_service().supervise_agents()).await;
            assert!(tick.is_ok(), "a supervisor tick went into a second start: {:?}", stub.started_ids());
        }
        assert_eq!(stub.starts.lock().unwrap().len(), 2, "the supervisor started nothing");

        // Anything else asked meanwhile waits for it, then finds it up.
        let asked_start = tokio::spawn({
            let engine = engine.clone();
            async move { ask(&engine, Request::AgentStart { scope: "demo".into(), name: "keeper".into(), instance: None }).await }
        });
        let reconciled = tokio::spawn({
            let engine = engine.clone();
            async move { engine.l3_service().reconcile_agents().await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(stub.starts.lock().unwrap().len(), 2);

        gate.add_permits(16);
        let within = Duration::from_secs(10);
        let restarted = tokio::time::timeout(within, restarting).await.expect("the restart finishes").unwrap().unwrap();
        tokio::time::timeout(within, asked_start).await.expect("the start finishes").unwrap().unwrap();
        tokio::time::timeout(within, reconciled).await.expect("the reconcile finishes").unwrap();
        engine.l3_service().supervise_agents().await;
        assert_eq!(stub.starts.lock().unwrap().len(), 2, "one restart, one start");
        assert_eq!(stub.stopped_handles().len(), 1);
        assert_eq!(restarted.conversation.as_deref(), Some(CONVERSATION));
        assert_eq!(instance(&engine, "demo/keeper").await.state, AgentState::Ready);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_restart_that_stops_and_cannot_start_again_says_which_conversation_to_pick_up() {
        let (engine, stub, root) = recording_engine(&keeper("[--model, opus]"));
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        stub.set_usage("demo/keeper", "claude-code", CONVERSATION);
        stub.failing.store(true, std::sync::atomic::Ordering::SeqCst);

        let e = restart(&engine, "demo/keeper", false).await.unwrap_err();
        assert!(e.contains("demo/keeper was stopped and did not come back up"), "{e}");
        assert!(e.contains(&format!("(its conversation was {CONVERSATION})")), "{e}");
        assert!(!e.contains("busy"), "a failure, not a try-later: {e}");
        let row = instance(&engine, "demo/keeper").await;
        assert_eq!((row.state, row.conversation.as_deref()), (AgentState::Gone, Some(CONVERSATION)));
        assert!(row.error.is_some());
        let journal = journal(&engine).await;
        assert!(
            journal.iter().any(|(_, kind, message)| kind == "agent_restart_failed" && message.contains(CONVERSATION)),
            "{journal:#?}"
        );
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_session_that_would_not_stop_is_left_as_it_was_and_journaled_as_refused() {
        let (engine, stub, root) = recording_engine(&keeper("[--model, opus]"));
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        stub.set_usage("demo/keeper", "claude-code", CONVERSATION);
        let mut before = row(&engine, "demo/keeper").await;
        stub.stop_failing.store(true, std::sync::atomic::Ordering::SeqCst);

        let e = restart(&engine, "demo/keeper", false).await.unwrap_err();
        assert!(e.contains("its session would not stop") && e.contains("it was left as it was"), "{e}");
        // Only the conversation, written down before the stop was asked.
        before["conversation"] = CONVERSATION.into();
        assert_eq!(row(&engine, "demo/keeper").await, before);
        assert_eq!(stub.starts.lock().unwrap().len(), 1, "nothing started");
        let journal = journal(&engine).await;
        let kinds = |kind: &str| journal.iter().filter(|(_, k, _)| k == kind).count();
        assert_eq!((kinds("agent_restart_refused"), kinds("agent_restart_failed")), (1, 0), "{journal:#?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn an_instance_that_is_not_up_or_no_longer_wanted_is_not_restarted() {
        let (engine, stub, root) = scaled_engine(THREE_WATCHERS);
        engine.l3_service().reconcile_agents().await;
        ask(&engine, Request::AgentStop { id: "demo/watcher#2".into() }).await.unwrap();
        let e = restart(&engine, "demo/watcher#2", true).await.unwrap_err();
        assert!(e.contains("demo/watcher#2 is stopped: there is no session to restart"), "{e}");
        // #3 is busy, so a scale-down leaves it up -- no longer one of the count.
        stub.set_status("demo/watcher#3", RuntimeStatus::Working);
        scale(&engine, Some(2), None).await.unwrap();
        stub.set_status("demo/watcher#3", RuntimeStatus::Idle);
        let e = restart(&engine, "demo/watcher#3", true).await.unwrap_err();
        assert!(e.contains("is not one of the 2 instance(s) its declaration keeps"), "{e}");
        let e = restart(&engine, "demo/nobody", true).await.unwrap_err();
        assert!(e.contains("demo/nobody"), "{e}");
        assert_eq!(stub.starts.lock().unwrap().len(), 3, "nothing started");
        std::fs::remove_dir_all(root).ok();
    }

    /// Two standing `shell` sessions of one declaration (`#330`).
    pub(crate) const TWO_SHELLS: &str = "  - name: watcher\n    harness: shell\n    lifetime: permanent\n    instances: 2\n";

    pub(crate) async fn ask(engine: &Arc<Engine>, request: Request) -> std::result::Result<Payload, String> {
        match engine.handle_request(request).await {
            Response::Ok { data } => Ok(data),
            Response::Error { message, .. } => Err(message),
        }
    }

    pub(crate) async fn instance(engine: &Engine, id: &str) -> AgentSession {
        engine.l3.agents.get_agent(id).await.unwrap().unwrap_or_else(|| panic!("no row {id}"))
    }

    /// What the `factory:agents` journal says, once L4 has read L3's log.
    pub(crate) async fn journal(engine: &Engine) -> Vec<(String, String, String)> {
        engine.l4_service().sample_standing_agents().await;
        engine
            .l4
            .store
            .entries(crate::l4_service::AGENTS_JOURNAL, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|e| (e.source, e.kind, e.message))
            .collect()
    }

    #[tokio::test]
    async fn two_shell_instances_stop_and_start_one_at_a_time_and_a_stopped_one_stays_down() {
        let (engine, stub, root) = scaled_engine(TWO_SHELLS);
        engine.l3_service().reconcile_agents().await;
        assert_eq!(stub.started_ids(), ["demo/watcher", "demo/watcher#2"]);

        // #2 alone goes down; #1 keeps running.
        let Payload::Agent { agent } = ask(&engine, Request::AgentStop { id: "demo/watcher#2".into() }).await.unwrap() else {
            panic!("an agent")
        };
        assert_eq!((agent.id.as_str(), agent.state), ("demo/watcher#2", AgentState::Stopped));
        assert_eq!(agent.stopped_by.as_deref(), Some("the owner"));
        assert_eq!(stub.stopped_handles(), [StubRuntime::handle("demo/watcher#2")]);
        assert_eq!(instance(&engine, "demo/watcher").await.state, AgentState::Ready);

        // Nothing brings it back on its own: not the supervisor, not a
        // restart's reconcile, not a scale-up around it.
        engine.l3_service().supervise_agents().await;
        engine.l3_service().reconcile_agents().await;
        let report = scale(&engine, Some(3), None).await.unwrap();
        assert_eq!(report.started, ["demo/watcher#3"]);
        assert_eq!(started(&stub, 3).await, ["demo/watcher", "demo/watcher#2", "demo/watcher#3"]);
        assert_eq!(instance(&engine, "demo/watcher#2").await.state, AgentState::Stopped);

        // The roster says so, one instance at a time.
        let Payload::Scopes { scopes, .. } = ask(&engine, Request::Agents).await.unwrap() else { panic!("the roster") };
        let watcher = scopes[0].agents.iter().find(|a| a.name == "watcher").unwrap();
        let listed: Vec<(&str, &str, Option<&str>)> =
            watcher.instances.iter().map(|i| (i.id.as_str(), i.state.as_str(), i.stopped_by.as_deref())).collect();
        assert_eq!(
            listed,
            [("demo/watcher", "ready", None), ("demo/watcher#2", "stopped", Some("the owner")), ("demo/watcher#3", "ready", None)]
        );
        assert!(watcher.instances[0].started_at.is_some() && watcher.instances[1].started_at.is_none(), "uptime while up");
        // A shell pane is no named agent: there is nothing to connect to,
        // and attaching says so instead of handing out a command that fails.
        assert!(watcher.instances.iter().all(|i| i.connect.is_none() && i.attach.is_none()));
        let e = ask(&engine, Request::AgentAttach { id: "demo/watcher#3".into() }).await.unwrap_err();
        assert!(e.contains("a shell pane has no named agent"), "{e}");

        // Brought back by its number -- only it.
        let Payload::Agent { agent } = ask(
            &engine,
            Request::AgentStart { scope: "demo".into(), name: "watcher".into(), instance: Some(2) },
        )
        .await
        .unwrap() else {
            panic!("an agent")
        };
        assert_eq!((agent.id.as_str(), agent.state, agent.stopped_by), ("demo/watcher#2", AgentState::Ready, None));
        assert_eq!(stub.started_ids().len(), 4);
        assert_eq!(stub.started_ids().last().map(String::as_str), Some("demo/watcher#2"));

        // `#1` is the bare id; a number the declaration does not keep is
        // refused; one with no row says which there are.
        let Payload::Agent { agent } = ask(&engine, Request::AgentStop { id: "demo/watcher#1".into() }).await.unwrap() else {
            panic!("an agent")
        };
        assert_eq!(agent.id, "demo/watcher");
        let e = ask(&engine, Request::AgentStart { scope: "demo".into(), name: "watcher".into(), instance: Some(5) })
            .await
            .unwrap_err();
        assert!(e.contains("keeps 3 instance(s); #5 is not one of them"), "{e}");
        let e = ask(&engine, Request::AgentStop { id: "demo/watcher#7".into() }).await.unwrap_err();
        assert!(e.contains("demo/watcher has demo/watcher, demo/watcher#2, demo/watcher#3"), "{e}");
        assert_eq!(instance(&engine, "demo/watcher#3").await.state, AgentState::Ready, "#3 untouched throughout");

        // Each of those is journaled under `factory:agents`, with who asked.
        let journal = journal(&engine).await;
        let said = |kind: &str, message: &str| {
            journal.iter().any(|(source, k, m)| source == "owner" && k == kind && m.starts_with(message))
        };
        assert!(said("agent_stopped", "demo/watcher#2 stopped by the owner"), "{journal:#?}");
        assert!(said("agent_scaled", "demo/watcher scaled 2 -> 3 by the owner"), "{journal:#?}");
        assert!(said("agent_started", "demo/watcher#2 started by the owner"), "{journal:#?}");
        assert!(said("agent_stopped", "demo/watcher stopped by the owner"), "{journal:#?}");
        assert!(said("agent_start_refused", "demo/watcher#5 asked to start by the owner, and it did not"), "{journal:#?}");
        assert_eq!(journal.len(), 5, "{journal:#?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn attach_resolves_one_instances_own_session_and_a_stop_check_then_names_who_is_there() {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: watcher\n    harness: configured\n    lifetime: permanent\n    instances: 2\n",
        );
        engine.l3_service().reconcile_agents().await;
        let check = |id: &'static str| {
            let engine = engine.clone();
            async move {
                match ask(&engine, Request::AgentStopCheck { id: id.into() }).await.unwrap() {
                    Payload::StopCheck { check } => check,
                    other => panic!("{other:?}"),
                }
            }
        };
        let quiet = check("demo/watcher#2").await;
        assert!(quiet.live && quiet.reasons.is_empty(), "nothing lost yet: {quiet:?}");

        // Resolved by the daemon from the runtime's own line, per instance.
        let Payload::Attach { attach } = ask(&engine, Request::AgentAttach { id: "demo/watcher#2".into() }).await.unwrap()
        else {
            panic!("an attach")
        };
        let second = runtime_name("demo", "watcher", 2);
        assert_eq!((attach.id.as_str(), attach.instance), ("demo/watcher#2", 2));
        assert_eq!(attach.command, format!("herdr --session qa agent attach {second}"));
        assert_eq!(attach.argv, ["herdr", "--session", "qa", "agent", "attach", second.as_str()]);
        let Payload::Attach { attach } = ask(&engine, Request::AgentAttach { id: "demo/watcher".into() }).await.unwrap() else {
            panic!("an attach")
        };
        assert_eq!(attach.argv.last().map(String::as_str), Some("factory-demo-watcher"), "#1 is its own session");

        // Somebody is now in front of #2, and stopping it says who before it
        // happens; a turn under way is named as well.
        let attached = check("demo/watcher#2").await;
        assert_eq!(attached.reasons.len(), 1, "{attached:?}");
        assert_eq!(attached.reasons[0].why, KeptUp::Attached);
        assert!(attached.reasons[0].detail.starts_with("the owner attached to it with factory agent attach"), "{attached:?}");
        stub.set_status("demo/watcher#2", RuntimeStatus::Working);
        let busy = check("demo/watcher#2").await;
        assert_eq!(busy.reasons.iter().map(|r| r.why).collect::<Vec<_>>(), [KeptUp::Attached, KeptUp::Working]);
        assert!(busy.warning().unwrap().starts_with("demo/watcher#2: the owner attached to it"), "{busy:?}");

        // The roster carries the same, and the quoted command to connect with.
        let Payload::Scopes { scopes, .. } = ask(&engine, Request::Agents).await.unwrap() else { panic!("the roster") };
        let watcher = scopes[0].agents.iter().find(|a| a.name == "watcher").unwrap();
        let two = &watcher.instances[1];
        assert_eq!(two.connect.as_deref(), Some("factory agent attach 'demo/watcher#2'"));
        assert_eq!(watcher.instances[0].connect.as_deref(), Some("factory agent attach demo/watcher"));
        assert_eq!(two.activity.as_deref(), Some("working"));
        assert!(two.attended.as_deref().is_some_and(|a| a.contains("factory agent attach")), "{two:?}");

        // Stopped, there is nothing to attach to and nothing to lose.
        ask(&engine, Request::AgentStop { id: "demo/watcher#2".into() }).await.unwrap();
        let e = ask(&engine, Request::AgentAttach { id: "demo/watcher#2".into() }).await.unwrap_err();
        assert!(e.contains("is stopped") && e.contains("factory agent start 'demo/watcher#2'"), "{e}");
        let down = check("demo/watcher#2").await;
        assert!(!down.live && down.reasons.is_empty(), "{down:?}");
        assert_eq!(instance(&engine, "demo/watcher").await.state, AgentState::Ready);

        let journal = journal(&engine).await;
        let attaches: Vec<&str> =
            journal.iter().filter(|(_, kind, _)| kind == "agent_attached").map(|(_, _, m)| m.as_str()).collect();
        assert_eq!(attaches.len(), 2, "{journal:#?}");
        assert!(attaches[0].starts_with("demo/watcher#2 attached to by the owner: herdr --session qa"), "{attaches:?}");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_role_given_to_one_instance_is_worn_by_every_instance() {
        let (engine, _stub, root) =
            recording_engine(&format!("name: demo\npath: .\nruntime: stub\nagents:\n{THREE_WATCHERS}"));
        engine.l3_service().reconcile_agents().await;
        engine.l3_service().set_agent_role("demo/watcher#3", Some(Role::foreman())).await.unwrap();
        for id in ["demo/watcher", "demo/watcher#2", "demo/watcher#3"] {
            let row = engine.l3.agents.get_agent(id).await.unwrap().unwrap();
            assert_eq!((row.role.clone(), row.assigned_role.clone()), (Role::foreman(), Some(Role::foreman())), "{id}");
        }
        assert_eq!(engine.l3_service().effective_role("demo", "watcher").await, Role::foreman());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn standing_agent_arguments_follow_the_adapter_defaults() {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: watcher\n    harness: configured\n    lifetime: permanent\n    args: [--model, opus]\n",
        );

        engine.l3_service().start_agent("demo", "watcher").await.unwrap();

        let starts = stub.starts.lock().unwrap();
        let args = &starts[0].launch.args;
        // The adapter's own default first, then the guide `pi` gets injected
        // as its own flag, then the scope's declared `args:` last of all --
        // so a declaration can still override or add to what the adapter and
        // the guide put there.
        assert_eq!(&args[0..2], ["--model", "sonnet"]);
        assert_eq!(args[2], "--append-system-prompt");
        assert_eq!(&args[args.len() - 2..], ["--model", "opus"]);
        // The scope names the workspace a runtime like herdr should group
        // this session into; the label is now the bare agent name, since
        // `factory: scope/name` used to carry both jobs at once.
        assert_eq!(starts[0].scope, "demo");
        assert_eq!(starts[0].label, "watcher");
        drop(starts);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn deleting_a_standing_declaration_closes_its_session() {
        let (engine, stub, root) = recording_engine(
            "id: scope-id\nname: demo\npath: .\nruntime: stub\nagents:\n  - name: Watcher\n    harness: configured\n    lifetime: permanent\n",
        );
        std::fs::create_dir_all(root.join(factory_core::config::FACTORY_DIR)).unwrap();
        std::fs::write(
            root.join(factory_core::config::FACTORY_DIR)
                .join(factory_core::config::CONFIG_FILE),
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  runtime: stub\n  agents:\n    - name: Watcher\n      harness: configured\n      lifetime: permanent\n",
        )
        .unwrap();
        let standing = engine.l3_service().start_agent("demo", "Watcher").await.unwrap();
        let session = standing.session.clone().unwrap();

        let response = engine
            .handle_request(Request::AgentDelete {
                scope: "demo".into(),
                name: "Watcher".into(),
            })
            .await;

        assert!(matches!(
            response,
            Response::Ok {
                data: Payload::Deleted { deleted: true }
            }
        ));
        assert_eq!(stub.stops.lock().unwrap().as_slice(), &[session]);
        assert!(engine.l4.store.get_agent(&standing.id).await.unwrap().is_none());
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn task_agent_arguments_follow_the_adapter_defaults() {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: builder\n    harness: configured\n    args: [--model, opus]\n",
        );
        let task = engine
            .l4_service()
            .create(NewTask {
                title: "exercise configured args".into(),
                instructions: "true".into(),
                scope: Some("demo".into()),
                agent: Some("builder".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();

        engine.l4_service().start_run(&task.id, Trigger::Manual).await;

        let starts = stub.starts.lock().unwrap();
        let args = &starts[0].launch.args;
        assert_eq!(&args[0..2], ["--model", "sonnet"], "the adapter's own defaults come first");
        assert_eq!(args[2], "--append-system-prompt", "then the guide's flag");
        assert_eq!(&args[args.len() - 2..], ["--model", "opus"], "the declared override lands last");
        // A run's scope is its task's canonical scope, its label the task's
        // title (truncated), and its name carries the scope, the agent, and
        // the run's own discriminator -- never `factory-run-<hex>` alone.
        assert_eq!(starts[0].scope, "demo");
        assert_eq!(starts[0].label, "exercise configured args");
        assert!(starts[0].name.starts_with("factory-demo-builder-"), "{}", starts[0].name);
        drop(starts);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_legacy_named_tasks_run_lands_in_the_scopes_canonical_workspace() {
        // `engine.l4_service().create()` already canonicalizes a task's scope on the way
        // in (see its own comment), so a legacy-named row can only exist the
        // way an old one on disk would: written directly, bypassing it.
        //
        // Scope and agent names are kept short enough that neither is a
        // truncation casualty -- this test is about which scope name wins,
        // not about the truncation behaviour covered elsewhere.
        let (engine, stub, root) = recording_engine(
            "name: proj/demo\npath: .\nruntime: stub\nagents:\n  - name: shell\n    harness: configured\n    args: [--model, opus]\n",
        );
        let now = Utc::now();
        let task = Task {
            estimate_origin: None,
            after: None,
            after_condition: None,
            id: "legacy-task".into(),
            title: "legacy run".into(),
            instructions: "true".into(),
            scope: "demo".into(), // the scope's pre-migration bare name
            agent: "shell".into(),
            runtime: "stub".into(),
            status: TaskStatus::Pending,
            schedule: None,
            estimate_seconds: None,
            estimate: None,
            result: None,
            routed_to: None,
            error: None,
            runs: 0,
            ack_timeout_seconds: None,
            timeout_seconds: None,
            blocked_timeout_seconds: None,
            worktree: false,
            knowledge_hints: false,
            labels: Default::default(),
            created_at: now,
            updated_at: now,
            last_run_at: None,
            next_run_at: None,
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
        };
        engine.l4.store.create(&task).await.unwrap();

        engine.l4_service().start_run(&task.id, Trigger::Manual).await;

        let starts = stub.starts.lock().unwrap();
        assert_eq!(
            starts[0].scope, "proj/demo",
            "a legacy-named task's run must resolve to the scope's canonical name, \
             the same workspace its standing agents use"
        );
        assert!(
            starts[0].name.starts_with("factory-proj-demo-shell-"),
            "{}",
            starts[0].name
        );
        drop(starts);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_bare_adapter_does_not_borrow_arguments_from_another_declaration() {
        let (engine, stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: builder\n    harness: configured\n    args: [--model, opus]\n",
        );
        let task = engine
            .l4_service()
            .create(NewTask {
                title: "use the adapter directly".into(),
                instructions: "true".into(),
                scope: Some("demo".into()),
                agent: Some("configured".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();

        engine.l4_service().start_run(&task.id, Trigger::Manual).await;

        let starts = stub.starts.lock().unwrap();
        // No declaration named "configured" itself, so nothing to append --
        // just the adapter's own default and, after it, the guide's flag.
        let args = &starts[0].launch.args;
        assert_eq!(args.len(), 4, "{args:?}");
        assert_eq!(&args[0..3], ["--model", "sonnet", "--append-system-prompt"]);
        drop(starts);
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_task_runs_guide_file_outlives_dispatch_and_is_gone_once_the_run_ends() {
        // Pins the fix for the bug this replaced: the guide was deleted right
        // after the prompt was submitted, on the assumption every harness had
        // already read it by then. That is false for `opencode`, which
        // re-resolves its configured instruction paths on every request
        // rather than once at startup -- an early delete made the guide
        // silently vanish partway through the run. The file must survive
        // dispatch and disappear only once the run actually ends, through
        // whichever path closes it.
        let (engine, _stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: builder\n    harness: configured\n",
        );
        let task = engine
            .l4_service()
            .create(NewTask {
                title: "exercise guide cleanup".into(),
                instructions: "true".into(),
                scope: Some("demo".into()),
                agent: Some("builder".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();

        engine.l4_service().start_run(&task.id, Trigger::Manual).await;

        let guide = factory_core::adapter::agent::run_guide_path(&engine.factory_snapshot().guides_dir(), &task.id);
        assert!(guide.exists(), "still there once the harness is up and running");

        let run = engine.l4.store.active_run(&task.id).await.unwrap().unwrap();
        engine
            .l4_service()
            .report(
                &task.id,
                TaskReport {
                    estimate_seconds: None,
                    artifacts: Vec::new(),
                    status: Some(RunStatus::Done),
                    message: None,
                    result: Some("ok".into()),
                    send_to: None,
                    error: None,
                    choice: None,
                    token: run.token.clone(),
                },
            )
            .await
            .unwrap();

        assert!(!guide.exists(), "gone once the agent's own terminal report closes the run");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_task_runs_guide_file_is_also_cleaned_up_when_the_watchdog_gives_up_on_it() {
        // The same cleanup, reached through `fail_run` instead of a report --
        // `close_session` is the one place both paths (and a cancel, and a
        // task deleted out from under an active run) go through.
        let (engine, _stub, root) = recording_engine(
            "name: demo\npath: .\nruntime: stub\nagents:\n  - name: builder\n    harness: configured\n",
        );
        let task = engine
            .l4_service()
            .create(NewTask {
                title: "exercise watchdog cleanup".into(),
                instructions: "true".into(),
                scope: Some("demo".into()),
                agent: Some("builder".into()),
                worktree: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();

        engine.l4_service().start_run(&task.id, Trigger::Manual).await;

        let guide = factory_core::adapter::agent::run_guide_path(&engine.factory_snapshot().guides_dir(), &task.id);
        assert!(guide.exists());

        let run = engine.l4.store.active_run(&task.id).await.unwrap().unwrap();
        engine.l4_service().fail_run(&run.id, factory_core::run::FailKind::AckTimeout, "gave up waiting").await;

        assert!(!guide.exists(), "gone once the watchdog closes the run too");
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn watch_runtimes_carries_a_stub_runtimes_pushes_to_the_bus() {
        let mut registry = Registry::with_builtins();
        let stub = Arc::new(StubRuntime::new());
        registry.add_runtime(stub.clone(), "test");
        let engine = engine_with(registry);

        let sess = session("stub-pane-1");
        let agent = standing_agent(&engine, "demo", "watcher", sess.clone()).await;

        let mut bus = engine.shared.bus.subscribe();
        engine.watch_runtimes().await;

        let tx = stub
            .tx
            .lock()
            .unwrap()
            .clone()
            .expect("watch_runtimes should have called the stub's watch()");
        tx.send(RuntimeEvent {
            session: sess,
            kind: RuntimeEventKind::StatusChanged(RuntimeStatus::Blocked),
        })
        .await
        .unwrap();

        let ev = tokio::time::timeout(Duration::from_secs(1), bus.recv())
            .await
            .expect("the pushed event should reach the bus")
            .unwrap();
        match ev {
            Event::AgentActivity {
                subject, agent: a, status, ..
            } => {
                assert_eq!(subject, agent.id);
                assert_eq!(a, "watcher");
                assert_eq!(status, RuntimeStatus::Blocked);
            }
            other => panic!("expected AgentActivity, got {other:?}"),
        }
    }
}
