//! The session observer that ships in the box (#467): herdr, asked over its
//! socket API. What a session used comes from a herdr plugin's `usage` action
//! (Irrlicht's, #117), and which sessions there are from herdr's own panes.
//! For accounts and access it has no source until that plugin offers one.
//!
//! An action has to be told which pane it is about:
//! `herdr plugin action invoke` has no pane argument and always acts on the
//! focused pane -- verified on herdr 0.8.0, where neither `HERDR_PANE_ID`
//! nor `HERDR_ACTIVE_PANE_ID` in the caller's environment changes that --
//! which from a daemon is whichever pane a person last clicked. The socket's
//! `plugin.action.invoke` takes the pane as `context.focused_pane_id`, and
//! herdr hands it to the plugin as `HERDR_PANE_ID`. The invoke returns
//! before the command finishes; its stdout is read back from
//! `plugin.log.list` by the log id the invoke answered with.
//!
//! Nothing here waits for itself: `factory_environment::observer::Provider`
//! bounds every answer, whichever observer gives it.

use super::herdr_api::HerdrApi;
use super::herdr_events::{Changed, HerdrEvents, PaneChange};
use super::HerdrRuntime;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use factory_core::adapter::observer::{
    ObservedChange, ObservedChanges, ObservedSession, ObservedState, Observer, SessionHints, SessionOwner,
};
use factory_core::error::{FactoryError, Result};
use factory_core::task::SessionRef;
use factory_core::usage::SessionUsage;
use factory_environment::process_folders;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;

const ADAPTER: &str = "herdr";
/// Whose labels `irr_*` are.
const HINTS_BY: &str = "irrlicht";
/// The action a usage plugin offers -- the #117 contract's name for it.
const USAGE_ACTION: &str = "usage";
/// How far back `plugin.log.list` is read for the invocation's own entry.
/// Concurrent reads from other runs interleave there; this is generous.
const USAGE_LOG_WINDOW: u32 = 200;
/// How long asking herdr for the processes of new panes may take, and how many
/// are asked at once. Without them the sessions are still worth telling.
const PROGRAMS_WITHIN: Duration = Duration::from_secs(1);
const PANES_AT_ONCE: usize = 8;

pub struct HerdrObserver {
    api: Arc<HerdrApi>,
    events: Arc<HerdrEvents>,
    /// The process each pane was opened with. It stays the same for as long
    /// as the pane is there, so each is asked for once.
    shells: Mutex<BTreeMap<String, u32>>,
}

impl HerdrObserver {
    pub fn new() -> Self {
        Self::with_bin(std::env::var("FACTORY_HERDR_BIN").unwrap_or_else(|_| "herdr".into()))
    }

    pub fn with_bin(bin: impl Into<String>) -> Self {
        Self::on(HerdrEvents::new(Arc::new(HerdrApi::new(bin))))
    }

    /// The observer beside `runtime`: on the same herdr, and on the one
    /// subscription to its events.
    pub fn beside(runtime: &HerdrRuntime) -> Self {
        Self::on(runtime.events())
    }

    fn on(events: Arc<HerdrEvents>) -> Self {
        Self { api: events.api().clone(), events, shells: Mutex::default() }
    }

    /// Talk to this API socket rather than the one `herdr status` names.
    /// For tests, which stand up a fake herdr of their own.
    pub fn with_api_socket(self, socket: impl Into<PathBuf>) -> Self {
        self.api.set_socket(Some(socket.into()));
        self
    }

    /// Which plugin answers `usage`, if any does. Asked every time rather than
    /// configured: the plugin's id is its author's to choose, and installing
    /// or removing it should take effect without touching Factory. More than
    /// one is refused as ambiguous unless `FACTORY_HERDR_USAGE_PLUGIN` names
    /// the one to use.
    async fn usage_plugin(&self) -> Result<Option<String>> {
        let listed = self.api.call("plugin.action.list", json!({})).await?;
        let mut offering: Vec<String> = listed
            .get("actions")
            .and_then(Value::as_array)
            .map(|actions| {
                actions
                    .iter()
                    .filter(|a| a.get("action_id").and_then(Value::as_str) == Some(USAGE_ACTION))
                    .filter_map(|a| a.get("plugin_id").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        offering.sort();
        offering.dedup();
        if let Ok(wanted) = std::env::var("FACTORY_HERDR_USAGE_PLUGIN") {
            return Ok(offering.into_iter().find(|p| *p == wanted));
        }
        match offering.len() {
            0 => Ok(None),
            1 => Ok(offering.pop()),
            _ => Err(FactoryError::adapter(
                ADAPTER,
                format!(
                    "more than one herdr plugin offers `{USAGE_ACTION}` ({}); set FACTORY_HERDR_USAGE_PLUGIN to choose",
                    offering.join(", ")
                ),
            )),
        }
    }

    /// The folders of the programs each of `panes` has started, newest first.
    async fn programs(&self, panes: &[&str]) -> BTreeMap<String, Vec<PathBuf>> {
        let mut shells = self.shells.lock().unwrap_or_else(|p| p.into_inner()).clone();
        shells.retain(|pane, _| panes.contains(&pane.as_str()));
        let mut unknown = panes.iter().filter(|pane| !shells.contains_key(**pane)).map(|pane| pane.to_string()).collect::<Vec<_>>();
        let mut asked = tokio::task::JoinSet::new();
        let until = tokio::time::Instant::now() + PROGRAMS_WITHIN;
        loop {
            while asked.len() < PANES_AT_ONCE {
                let Some(pane) = unknown.pop() else { break };
                let api = self.api.clone();
                asked.spawn(async move {
                    let told = api.call("pane.process_info", json!({ "pane_id": pane })).await.ok()?;
                    let pid = told.pointer("/process_info/shell_pid").and_then(Value::as_u64)?;
                    Some((pane, u32::try_from(pid).ok()?))
                });
            }
            // One that does not answer in time holds up nobody else, and the
            // ones that did are known the next time.
            let Ok(Some(told)) = tokio::time::timeout_at(until, asked.join_next()).await else { break };
            shells.extend(told.ok().flatten());
        }
        let pids: Vec<u32> = shells.values().copied().collect();
        let found = tokio::task::spawn_blocking(move || process_folders::below(&pids)).await.unwrap_or_default();
        // One that is not running any more is asked for again the next time.
        shells.retain(|_, pid| found.contains_key(pid));
        *self.shells.lock().unwrap_or_else(|p| p.into_inner()) = shells.clone();
        shells.into_iter().filter_map(|(pane, pid)| Some((pane, found.get(&pid)?.clone()))).collect()
    }

    /// Invoke `usage` for one pane and wait for what it printed.
    async fn invoke_usage(&self, plugin: &str, pane: &str) -> Result<String> {
        let invoked = self
            .api
            .call(
                "plugin.action.invoke",
                json!({
                    "plugin_id": plugin,
                    "action_id": USAGE_ACTION,
                    "context": { "focused_pane_id": pane },
                }),
            )
            .await?;
        let mut log = invoked.get("log").cloned().unwrap_or(Value::Null);
        let log_id = log
            .get("log_id")
            .and_then(Value::as_str)
            .ok_or_else(|| FactoryError::adapter(ADAPTER, "herdr's invoke answered no log id"))?
            .to_string();
        loop {
            match log.get("status").and_then(Value::as_str) {
                Some("succeeded") => {
                    return Ok(log.get("stdout").and_then(Value::as_str).unwrap_or_default().to_string())
                }
                Some("failed") => {
                    let why = log
                        .get("error")
                        .and_then(Value::as_str)
                        .filter(|e| !e.is_empty())
                        .or_else(|| log.get("stderr").and_then(Value::as_str).map(str::trim).filter(|e| !e.is_empty()))
                        .unwrap_or("no reason given");
                    let code = log.get("exit_code").and_then(Value::as_i64);
                    return Err(FactoryError::adapter(
                        ADAPTER,
                        format!(
                            "the `{USAGE_ACTION}` action of plugin {plugin} failed{}: {}",
                            code.map(|c| format!(" (exit {c})")).unwrap_or_default(),
                            truncate_reason(why)
                        ),
                    ));
                }
                _ => {}
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
            let logs = self
                .api
                .call("plugin.log.list", json!({ "plugin_id": plugin, "limit": USAGE_LOG_WINDOW }))
                .await?;
            if let Some(found) = logs
                .get("logs")
                .and_then(Value::as_array)
                .and_then(|l| l.iter().find(|e| e.get("log_id").and_then(Value::as_str) == Some(&log_id)))
            {
                log = found.clone();
            }
        }
    }
}

impl Default for HerdrObserver {
    fn default() -> Self {
        Self::new()
    }
}

/// One pane as an observed session. `None` for a pane nobody put an agent or
/// an owner label in. A pane's title is never read: harnesses put there what
/// the conversation is about.
fn observed(pane: &Value) -> Option<ObservedSession> {
    let text = |at: &str| pane.pointer(at).and_then(Value::as_str).filter(|t| !t.is_empty()).map(String::from);
    let label = |name: &str| text(&format!("/tokens/owner_{name}"));
    let owner = SessionOwner {
        system: label("system"),
        scope: label("scope"),
        agent: label("agent"),
        run: label("run"),
    };
    let owner = (owner != SessionOwner::default()).then_some(owner);
    let harness = text("/agent");
    if harness.is_none() && owner.is_none() {
        return None;
    }
    Some(ObservedSession {
        runtime: ADAPTER.into(),
        handle: text("/pane_id")?,
        harness,
        state: match pane.get("agent_status").and_then(Value::as_str) {
            Some("working") => ObservedState::Working,
            // herdr calls a finished turn nobody has looked at `done`.
            Some("idle" | "done") => ObservedState::Idle,
            Some("blocked") => ObservedState::Blocked,
            _ => ObservedState::Unknown,
        },
        since: None,
        cwd: text("/foreground_cwd").or_else(|| text("/cwd")),
        programs_in: Vec::new(),
        owner,
        hints: hints(pane),
    })
}

/// Irrlicht's labels on a pane (ingo-eichhorst/Irrlicht#2373), or none.
/// Each is taken only in the form it has to have: a figure that is none, a
/// state nobody knows or a reason that is not one short code is left out, so
/// no sentence can come in this way.
fn hints(pane: &Value) -> Option<SessionHints> {
    let label = |name: &str| pane.pointer(&format!("/tokens/irr_{name}")).and_then(Value::as_str).map(str::trim);
    let figure = |name: &str| {
        let text = label(name)?;
        text.strip_suffix('%').unwrap_or(text).trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)
    };
    let said = SessionHints {
        by: HINTS_BY.into(),
        state: label("state").and_then(|word| match word {
            "working" => Some(ObservedState::Working),
            "waiting" | "blocked" => Some(ObservedState::Blocked),
            "ready" | "idle" | "done" => Some(ObservedState::Idle),
            _ => None,
        }),
        reason: label("reason").filter(|code| is_code(code)).map(String::from),
        since: label("since").and_then(moment),
        cost_usd: figure("cost_usd"),
        tokens: label("tokens").and_then(|n| n.parse().ok()),
        quota_used_percent: figure("quota"),
        quota_resets_at: label("quota_reset").and_then(moment),
    };
    (said != SessionHints { by: HINTS_BY.into(), ..Default::default() }).then_some(said)
}

/// One short word of a fixed list, such as `permission_prompt`.
fn is_code(text: &str) -> bool {
    (1..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// A moment as RFC 3339, or as seconds or milliseconds since 1970.
fn moment(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(at) = DateTime::parse_from_rfc3339(text) {
        return Some(at.to_utc());
    }
    let n: i64 = text.parse().ok().filter(|n| *n > 0)?;
    // Milliseconds since 1970 have had twelve digits since 1973.
    if n < 100_000_000_000 { DateTime::from_timestamp(n, 0) } else { DateTime::from_timestamp_millis(n) }
}

#[async_trait]
impl Observer for HerdrObserver {
    fn name(&self) -> &str {
        ADAPTER
    }

    fn description(&self) -> String {
        "herdr's panes, and the usage a herdr plugin reports for one".into()
    }

    /// Usage from whichever herdr plugin offers the #117 `usage` action --
    /// Irrlicht's. No such plugin is `None`: there is no source for it then,
    /// which is not a failure of anything. Everything else that goes wrong
    /// -- herdr unreachable, the plugin failing, an answer in a schema this
    /// Factory does not read -- is an error.
    async fn usage(&self, session: &SessionRef) -> Result<Option<SessionUsage>> {
        if session.runtime != ADAPTER {
            return Err(FactoryError::adapter(
                ADAPTER,
                format!("this session is in the {} runtime, which herdr cannot see into", session.runtime),
            ));
        }
        let Some(plugin) = self.usage_plugin().await? else {
            return Ok(None);
        };
        let stdout = self.invoke_usage(&plugin, &session.handle).await?;
        SessionUsage::parse(&stdout)
            .map(Some)
            .map_err(|e| FactoryError::adapter(ADAPTER, format!("plugin {plugin}: {e}")))
    }

    async fn sessions(&self) -> Result<Option<Vec<ObservedSession>>> {
        let mut sessions: Vec<ObservedSession> = self.api.panes().await?.iter().filter_map(observed).collect();
        let panes: Vec<&str> = sessions.iter().map(|session| session.handle.as_str()).collect();
        let programs = self.programs(&panes).await;
        for session in &mut sessions {
            let mut seen: BTreeSet<&PathBuf> = BTreeSet::new();
            let own = session.cwd.as_ref().map(PathBuf::from);
            session.programs_in = programs
                .get(&session.handle)
                .into_iter()
                .flatten()
                .filter(|folder| Some(*folder) != own.as_ref() && seen.insert(folder))
                .map(|folder| folder.to_string_lossy().into_owned())
                .collect();
        }
        Ok(Some(sessions))
    }

    fn sees(&self) -> Option<&str> {
        Some("sessions in herdr's panes")
    }

    async fn watch(&self) -> Result<Option<ObservedChanges>> {
        let mut changes = self.events.listen();
        let (tell, told) = mpsc::channel(64);
        tokio::spawn(async move {
            loop {
                let change = tokio::select! {
                    change = changes.recv() => change,
                    _ = tell.closed() => return,
                };
                let change = match change {
                    Ok(PaneChange { pane, what: Changed::Figures }) => ObservedChange::Usage(pane),
                    Ok(_) => ObservedChange::Sessions,
                    // Too slow for some of them, so anything may have changed.
                    Err(RecvError::Lagged(_)) => ObservedChange::Sessions,
                    Err(RecvError::Closed) => return,
                };
                if tell.send(change).await.is_err() {
                    return;
                }
            }
        });
        Ok(Some(told))
    }
}

/// A plugin's stderr is kept as a reason on the run; keep it to a line.
fn truncate_reason(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > 200 {
        format!("{}...", line.chars().take(200).collect::<String>())
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    fn pane() -> SessionRef {
        SessionRef { runtime: "herdr".into(), handle: "pane1".into(), meta: Default::default() }
    }

    /// A herdr that answers its socket API from a table, remembering every
    /// request it was sent. The socket lives under `/tmp` with a short name:
    /// a path past `sun_path`'s ~104 bytes cannot be bound at all.
    struct FakeHerdr {
        socket: PathBuf,
        seen: Arc<StdMutex<Vec<Value>>>,
    }

    impl Drop for FakeHerdr {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    fn fake_herdr<F>(answer: F) -> FakeHerdr
    where
        F: Fn(&str, &Value) -> Value + Send + Sync + 'static,
    {
        let socket = PathBuf::from(format!("/tmp/fh-{}.sock", &uuid::Uuid::new_v4().simple().to_string()[..12]));
        let listener = UnixListener::bind(&socket).unwrap();
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let (log, answer) = (seen.clone(), Arc::new(answer));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (log, answer) = (log.clone(), answer.clone());
                tokio::spawn(async move {
                    let (read, mut write) = stream.into_split();
                    let mut line = String::new();
                    BufReader::new(read).read_line(&mut line).await.unwrap();
                    let req: Value = serde_json::from_str(&line).unwrap();
                    log.lock().unwrap().push(req.clone());
                    let method = req["method"].as_str().unwrap().to_string();
                    let reply = answer(&method, &req["params"]);
                    let mut out = serde_json::to_vec(&reply).unwrap();
                    out.push(b'\n');
                    let _ = write.write_all(&out).await;
                });
            }
        });
        FakeHerdr { socket, seen }
    }

    fn ok(result: Value) -> Value {
        json!({ "id": "x", "result": result })
    }

    fn actions(plugins: &[&str]) -> Value {
        ok(json!({ "type": "plugin_action_list", "actions": plugins.iter().map(|p| json!({
            "plugin_id": p, "action_id": "usage", "title": "Usage", "contexts": ["pane"], "command": ["x"]
        })).collect::<Vec<_>>() }))
    }

    const USAGE_JSON: &str = r#"{"schema":1,"pane_id":"w3:p1","sessions":[{"session_id":"s1","adapter":"codex",
        "model":"gpt-5","tokens":{"input":61000,"output":900,"cache_read":null,"cache_write":null},
        "cost":{"usd":2.70,"pricing_source":"litellm@test"},"last_assistant_text":"never stored"}]}"#;

    /// Answers `usage` for plugin `irrlicht`: the invoke says running, the
    /// first log read says running still, the second has the output.
    fn working_plugin(stdout: &'static str, status: &'static str) -> impl Fn(&str, &Value) -> Value {
        let reads = Arc::new(StdMutex::new(0));
        move |method, _params| match method {
            "plugin.action.list" => actions(&["irrlicht"]),
            "plugin.action.invoke" => ok(json!({ "type": "plugin_action_invoked",
                "log": { "log_id": "plugin-log-7", "plugin_id": "irrlicht", "status": "running" } })),
            "plugin.log.list" => {
                let mut n = reads.lock().unwrap();
                *n += 1;
                let mine = if *n < 2 {
                    json!({ "log_id": "plugin-log-7", "status": "running" })
                } else {
                    json!({ "log_id": "plugin-log-7", "status": status, "exit_code": if status == "failed" { 3 } else { 0 },
                            "stdout": stdout, "stderr": "irrlichd is not running\nmore" })
                };
                ok(json!({ "type": "plugin_log_list", "logs": [
                    { "log_id": "plugin-log-6", "status": "succeeded", "stdout": "{\"schema\":1,\"sessions\":[]}" },
                    mine,
                ] }))
            }
            other => json!({ "id": "x", "error": { "code": "unknown_method", "message": other } }),
        }
    }

    fn observer_on(fake: &FakeHerdr) -> HerdrObserver {
        HerdrObserver::with_bin("/nonexistent/herdr").with_api_socket(&fake.socket)
    }

    #[tokio::test]
    async fn usage_asks_the_plugin_about_the_sessions_own_pane_and_parses_the_answer() {
        let fake = fake_herdr(working_plugin(USAGE_JSON, "succeeded"));
        let usage = observer_on(&fake).usage(&pane()).await.unwrap().unwrap();
        assert_eq!(usage.sessions[0].tokens.input, Some(61_000));
        assert_eq!(usage.sessions[0].tokens.cache_read, None);
        assert_eq!(usage.sessions[0].cost.pricing_source.as_deref(), Some("litellm@test"));

        let seen = fake.seen.lock().unwrap().clone();
        let invoke = seen.iter().find(|r| r["method"] == "plugin.action.invoke").unwrap();
        assert_eq!(invoke["params"]["plugin_id"], "irrlicht");
        assert_eq!(invoke["params"]["action_id"], "usage");
        assert_eq!(
            invoke["params"]["context"]["focused_pane_id"], "pane1",
            "the pane is passed as context, never left to herdr's focus"
        );
    }

    #[tokio::test]
    async fn no_plugin_offering_usage_is_none_not_an_error() {
        let fake = fake_herdr(|method, _| match method {
            "plugin.action.list" => actions(&[]),
            _ => panic!("nothing should be invoked"),
        });
        assert_eq!(observer_on(&fake).usage(&pane()).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_failing_plugin_is_an_error_carrying_its_first_line_of_stderr() {
        let fake = fake_herdr(working_plugin("", "failed"));
        let err = observer_on(&fake).usage(&pane()).await.unwrap_err().to_string();
        assert!(err.contains("exit 3") && err.contains("irrlichd is not running"), "{err}");
        assert!(!err.contains("more"), "one line of stderr, not the whole of it: {err}");
    }

    #[tokio::test]
    async fn an_answer_in_another_schema_is_refused() {
        let fake = fake_herdr(working_plugin(r#"{"schema":2,"sessions":[]}"#, "succeeded"));
        let err = observer_on(&fake).usage(&pane()).await.unwrap_err().to_string();
        assert!(err.contains("schema 2"), "{err}");
    }

    #[tokio::test]
    async fn two_plugins_offering_usage_is_ambiguous() {
        let fake = fake_herdr(|method, _| match method {
            "plugin.action.list" => actions(&["irrlicht", "other"]),
            _ => panic!("nothing should be invoked"),
        });
        let err = observer_on(&fake).usage(&pane()).await.unwrap_err().to_string();
        assert!(err.contains("irrlicht, other"), "{err}");
    }

    #[tokio::test]
    async fn an_unreachable_socket_is_an_error_and_is_forgotten() {
        let rt = HerdrObserver::with_bin("/nonexistent/herdr").with_api_socket("/tmp/fh-not-there.sock");
        let err = rt.usage(&pane()).await.unwrap_err().to_string();
        assert!(err.contains("cannot reach"), "{err}");
        assert!(rt.api.known_socket().is_none(), "the next read asks herdr status again");
    }

    #[tokio::test]
    async fn a_session_of_another_runtime_is_never_looked_up_as_a_pane() {
        let fake = fake_herdr(|_, _| panic!("its handle could name somebody else's pane"));
        let mut elsewhere = pane();
        elsewhere.runtime = "other".into();
        let err = observer_on(&fake).usage(&elsewhere).await.unwrap_err().to_string();
        assert!(err.contains("other runtime"), "{err}");
    }

    #[tokio::test]
    async fn sessions_are_the_panes_with_an_agent_or_an_owner_and_carry_no_title() {
        let fake = fake_herdr(|method, _| {
            if method == "pane.process_info" {
                return ok(json!({ "type": "pane_process_info", "process_info": { "pane_id": "w1:p1" } }));
            }
            assert_eq!(method, "pane.list");
            ok(json!({ "type": "pane_list", "panes": [
                { "pane_id": "w1:p1", "agent": "claude", "agent_status": "working", "cwd": "/a", "foreground_cwd": "/a/b",
                  "title": "what it is about", "terminal_title": "the same",
                  "tokens": { "owner_system": "factory", "owner_scope": "demo", "owner_agent": "builder", "owner_run": "r1", "note": "free text" } },
                { "pane_id": "w1:p2", "agent": "codex", "agent_status": "done", "cwd": "/c" },
                { "pane_id": "w1:p3", "agent_status": "unknown", "cwd": "/a shell" },
                { "pane_id": "w1:p4", "agent_status": "unknown", "tokens": { "owner_scope": "demo" } },
            ] }))
        });
        let seen = observer_on(&fake).sessions().await.unwrap().unwrap();
        let handles: Vec<_> = seen.iter().map(|s| s.handle.as_str()).collect();
        assert_eq!(handles, ["w1:p1", "w1:p2", "w1:p4"], "a pane with a bare shell is nobody's session");
        assert_eq!((seen[0].state, seen[1].state, seen[2].state), (ObservedState::Working, ObservedState::Idle, ObservedState::Unknown));
        assert_eq!(seen[0].cwd.as_deref(), Some("/a/b"));
        let owner = seen[0].owner.as_ref().unwrap();
        assert_eq!((owner.system.as_deref(), owner.scope.as_deref()), (Some("factory"), Some("demo")));
        assert_eq!((owner.agent.as_deref(), owner.run.as_deref()), (Some("builder"), Some("r1")));
        assert_eq!(seen[1].owner, None);
        let kept = serde_json::to_string(&seen).unwrap();
        assert!(!kept.contains("about") && !kept.contains("same") && !kept.contains("free text"), "{kept}");
    }

    /// A session that stays where it was started, with a program in a folder
    /// of its own. Its pane is asked for its process once, and again only when
    /// that process is gone.
    #[tokio::test]
    async fn a_session_says_which_folders_its_programs_are_in() {
        let folder = std::env::temp_dir().join(format!("factory-pane-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&folder).unwrap();
        let folder = folder.canonicalize().unwrap();
        let mut shell = std::process::Command::new("sh")
            .args(["-c", "(cd \"$1\" && exec sleep 30) & wait", "sh"])
            .arg(&folder)
            .current_dir("/")
            .spawn()
            .unwrap();
        let pid = shell.id();
        let fake = fake_herdr(move |method, _| match method {
            "pane.list" => ok(json!({ "type": "pane_list", "panes": [
                { "pane_id": "w1:p1", "agent": "claude", "agent_status": "working", "cwd": "/" },
            ] })),
            "pane.process_info" => ok(json!({ "type": "pane_process_info", "process_info": {
                "pane_id": "w1:p1", "shell_pid": pid,
                "foreground_processes": [{ "pid": pid, "name": "sh", "cmdline": "sh -c open-sesame" }],
            } })),
            _ => panic!("{method}"),
        });
        let observer = observer_on(&fake);
        let wanted = folder.to_string_lossy().into_owned();
        let mut seen = Vec::new();
        for _ in 0..500 {
            seen = observer.sessions().await.unwrap().unwrap();
            if seen[0].programs_in == [wanted.clone()] {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = std::process::Command::new("pkill").args(["-P", &pid.to_string()]).status();
        let _ = shell.kill();
        let _ = shell.wait();
        std::fs::remove_dir_all(&folder).ok();
        assert_eq!(seen[0].programs_in, [wanted], "the folder, and not the session's own");
        assert!(!serde_json::to_string(&seen).unwrap().contains("sesame"));
        let asked = || fake.seen.lock().unwrap().iter().filter(|r| r["method"] == "pane.process_info").count();
        assert_eq!(asked(), 1);
        for _ in 0..2 {
            assert!(observer.sessions().await.unwrap().unwrap()[0].programs_in.is_empty());
        }
        assert!(asked() > 1, "its process is gone, so the pane may have another by now");
    }

    /// One pane that does not answer holds up nobody else, and what the others
    /// said is kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_pane_that_does_not_answer_hides_no_others_programs() {
        let mut shell = std::process::Command::new("sleep").arg("60").current_dir("/").spawn().unwrap();
        let pid = shell.id();
        let pane = |n: usize| format!("w1:p{n}");
        let fake = fake_herdr(move |method, params| match method {
            "pane.list" => ok(json!({ "type": "pane_list", "panes": (0..12).map(|n| json!(
                { "pane_id": pane(n), "agent": "claude", "agent_status": "working", "cwd": "/" }
            )).collect::<Vec<_>>() })),
            "pane.process_info" => {
                if params["pane_id"] == "w1:p11" {
                    std::thread::sleep(Duration::from_secs(4));
                }
                ok(json!({ "type": "pane_process_info", "process_info": { "shell_pid": pid } }))
            }
            _ => panic!("{method}"),
        });
        let observer = observer_on(&fake);
        let seen = observer.sessions().await.unwrap().unwrap();
        let known = observer.shells.lock().unwrap().len();
        let _ = shell.kill();
        let _ = shell.wait();
        assert_eq!((seen.len(), known), (12, 11));
    }

    #[test]
    fn irrlichts_labels_are_read_as_figures_states_and_codes() {
        let seen = observed(&json!({ "pane_id": "w1:p1", "agent": "claude", "agent_status": "idle", "tokens": {
            "irr_state": "waiting", "irr_reason": "permission_prompt", "irr_since": "2027-01-02T03:00:00Z",
            "irr_cost_usd": "1.25", "irr_tokens": "61000", "irr_quota": "42.5%", "irr_quota_reset": "1798870000",
        } })).unwrap();
        assert_eq!(seen.state, ObservedState::Idle, "herdr's own word stays herdr's");
        let hints = seen.hints.unwrap();
        assert_eq!((hints.by.as_str(), hints.state, hints.reason.as_deref()), ("irrlicht", Some(ObservedState::Blocked), Some("permission_prompt")));
        assert_eq!((hints.cost_usd, hints.tokens, hints.quota_used_percent), (Some(1.25), Some(61_000), Some(42.5)));
        assert_eq!(hints.since.unwrap().to_rfc3339(), "2027-01-02T03:00:00+00:00");
        assert_eq!(hints.quota_resets_at, DateTime::from_timestamp(1_798_870_000, 0));
        assert_eq!(moment("1798870000000"), DateTime::from_timestamp(1_798_870_000, 0), "milliseconds as well");
    }

    #[test]
    fn a_label_in_another_form_is_left_out_and_no_sentence_comes_in() {
        let seen = observed(&json!({ "pane_id": "w1:p1", "agent": "claude", "tokens": {
            "irr_state": "pondering the question", "irr_reason": "you asked me to delete it", "irr_since": "just now",
            "irr_cost_usd": "a lot", "irr_tokens": "-3", "irr_quota": "NaN", "irr_note": "what was said",
        } })).unwrap();
        assert_eq!(seen.hints, None, "nothing in them can be used");
        let one = observed(&json!({ "pane_id": "w1:p1", "agent": "claude", "tokens": { "irr_cost_usd": "-1", "irr_tokens": "7" } }));
        let hints = one.unwrap().hints.unwrap();
        assert_eq!((hints.cost_usd, hints.tokens), (None, Some(7)));
    }

    #[tokio::test]
    async fn accounts_and_access_have_no_source_yet() {
        let observer = HerdrObserver::with_bin("/nonexistent/herdr");
        assert!(observer.accounts().await.unwrap().is_none());
        assert!(observer.access(&pane()).await.unwrap().is_none());
    }
}
