//! `HerdrObserver` against a real herdr (#117, #467).
//!
//! Three tests, each skipped -- with a line saying why -- when what it needs is
//! not there:
//!
//! * `a_fixture_plugin_answers_through_an_isolated_herdr` stands up a herdr
//!   server of its own under a throwaway `HOME` (never the company's
//!   session: a separate `HOME` means a separate config, plugin list and
//!   socket), links `tests/fixtures/herdr-usage-plugin`, opens a pane and
//!   reads its usage. Skipped when there is no `herdr` on `PATH`.
//! * `states_labels_and_a_closed_tab_are_told_over_one_subscription` (#468)
//!   follows the events of a server of the same kind.
//! * `an_installed_usage_plugin_answers_in_the_contract` asks the herdr
//!   session this test process is pointed at (`HERDR_SESSION`) for the
//!   usage of the pane `FACTORY_USAGE_TEST_PANE` names, through whichever
//!   installed plugin offers `usage` (Irrlicht's). Skipped unless that pane
//!   is named -- a test run must never pick some real agent's pane on its
//!   own -- and when that session is not running or no plugin offers the
//!   action.

use factory_core::adapter::observer::{ObservedChange, ObservedChanges};
use factory_core::adapter::runtime::{owner_labels, run_is_over, AgentRuntime, RuntimeEventKind, RuntimeStatus};
use factory_core::adapter::Observer;
use factory_core::task::SessionRef;
use factory_plugins::{HerdrObserver, HerdrRuntime};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn herdr_on_path() -> bool {
    Command::new("herdr")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn session(pane: &str) -> SessionRef {
    SessionRef {
        runtime: "herdr".into(),
        handle: pane.into(),
        meta: Default::default(),
    }
}

/// A herdr server nobody else can see: its own `HOME`, so its own config,
/// plugins and socket. Stopped and removed on drop.
struct IsolatedHerdr {
    home: PathBuf,
    server: Child,
}

impl IsolatedHerdr {
    const SESSION: &'static str = "qa-none";

    fn start() -> Self {
        // Short on purpose: a socket path past `sun_path`'s ~104 bytes
        // cannot be bound at all.
        let home = PathBuf::from(format!("/tmp/fu-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
        std::fs::create_dir_all(&home).unwrap();
        let server = Self::command(&home)
            .arg("server")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start herdr server");
        let herdr = Self { home, server };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !herdr.socket().exists() {
            assert!(Instant::now() < deadline, "herdr server did not come up");
            std::thread::sleep(Duration::from_millis(50));
        }
        herdr
    }

    fn command(home: &Path) -> Command {
        let mut c = Command::new("herdr");
        c.env("HOME", home).env("HERDR_SESSION", Self::SESSION);
        for inherited in ["HERDR_SOCKET_PATH", "HERDR_CLIENT_SOCKET_PATH", "HERDR_ENV", "HERDR_PANE_ID"] {
            c.env_remove(inherited);
        }
        c
    }

    /// A `herdr` that reaches this server whatever the test's own shell
    /// points at, for what starts herdr itself.
    fn wrapper(&self) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = self.home.join("herdr");
        let script = format!(
            "#!/bin/sh\nunset HERDR_SOCKET_PATH HERDR_CLIENT_SOCKET_PATH HERDR_ENV HERDR_PANE_ID\nHOME='{}' HERDR_SESSION='{}' exec herdr \"$@\"\n",
            self.home.display(),
            Self::SESSION
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    fn socket(&self) -> PathBuf {
        self.home.join(".config/herdr/sessions").join(Self::SESSION).join("herdr.sock")
    }

    /// A command that answers with nothing when it went well.
    fn quiet(&self, args: &[&str]) {
        let out = Self::command(&self.home).args(args).output().unwrap();
        assert!(out.status.success(), "herdr {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = Self::command(&self.home).args(args).output().unwrap();
        assert!(out.status.success(), "herdr {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for IsolatedHerdr {
    fn drop(&mut self) {
        let _ = Self::command(&self.home).args(["server", "stop"]).output();
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

#[tokio::test]
async fn a_fixture_plugin_answers_through_an_isolated_herdr() {
    if !herdr_on_path() {
        eprintln!("skipped: no herdr on PATH");
        return;
    }
    let herdr = IsolatedHerdr::start();
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/herdr-usage-plugin");
    herdr.json(&["plugin", "link", fixture.to_str().unwrap()]);
    // Two panes, the second not focused: the plugin must be asked about the
    // pane the session is in, not whichever one herdr has in front.
    herdr.json(&["workspace", "create", "--label", "front"]);
    let created = herdr.json(&["workspace", "create", "--label", "back", "--no-focus"]);
    let pane = created
        .pointer("/result/root_pane/pane_id")
        .and_then(Value::as_str)
        .expect("a root pane")
        .to_string();

    let observer = HerdrObserver::with_bin("herdr").with_api_socket(herdr.socket());
    let usage = observer.usage(&session(&pane)).await.unwrap().expect("the fixture plugin answers");
    assert_eq!(usage.handle.as_deref(), Some(pane.as_str()), "asked about the session's own pane");
    let s = &usage.sessions[0];
    assert_eq!(s.tokens.input, Some(1200));
    assert_eq!(s.tokens.cache_read, None);
    assert_eq!(s.unavailable.get("tokens.cache_read").map(String::as_str), Some("the fixture does not say"));
    assert_eq!(s.cost.pricing_source.as_deref(), Some("fixture"));

    herdr.json(&["plugin", "unlink", "factory-usage-fixture"]);
    assert_eq!(
        observer.usage(&session(&pane)).await.unwrap(),
        None,
        "with no plugin offering usage the observer has no source, which is not an error"
    );
}

/// #468: one subscription to herdr's own events tells the runtime that a
/// session of its own changed state or is gone, and the observer that a label
/// changed. What the runtime writes on a pane, the observer reads there.
#[tokio::test]
async fn states_labels_and_a_closed_tab_are_told_over_one_subscription() {
    if !herdr_on_path() {
        eprintln!("skipped: no herdr on PATH");
        return;
    }
    let herdr = IsolatedHerdr::start();
    let created = herdr.json(&["workspace", "create", "--label", "one", "--no-focus"]);
    // A second one, because closing the only tab closes its workspace.
    herdr.json(&["workspace", "create", "--label", "two", "--no-focus"]);
    let id = |at: &str| created.pointer(at).and_then(Value::as_str).unwrap_or_else(|| panic!("{created}")).to_string();
    let (pane, tab) = (id("/result/root_pane/pane_id"), id("/result/tab/tab_id"));
    let agent_is = |state: &str| {
        herdr.quiet(&["pane", "report-agent", &pane, "--source", "test", "--agent", "claude", "--state", state]);
    };
    agent_is("idle");

    let runtime = HerdrRuntime::with_bin(herdr.wrapper());
    let observer = HerdrObserver::beside(&runtime);
    let mut pushed = runtime.watch().await.unwrap().expect("herdr pushes");
    let mut changes = observer.watch().await.unwrap().expect("and tells the observer");
    let mut session = session(&pane);
    session.meta.insert("mode".into(), "agent".into());
    assert_eq!(runtime.status(&session).await.unwrap(), RuntimeStatus::Idle, "asked once, so it is known");

    // Nothing is told of before the subscription is up, so say it again.
    let mut states = ["working", "idle"].into_iter().cycle();
    let told = loop {
        agent_is(states.next().unwrap());
        if let Ok(event) = tokio::time::timeout(Duration::from_secs(2), pushed.recv()).await {
            break event.expect("the runtime still pushes");
        }
    };
    assert_eq!(told.session.handle, pane);
    assert!(matches!(told.kind, RuntimeEventKind::StatusChanged(RuntimeStatus::Working | RuntimeStatus::Idle)), "{:?}", told.kind);

    // Everything about the states is said by now.
    while tokio::time::timeout(Duration::from_secs(1), changes.recv()).await.is_ok() {}
    assert!(runtime.label(&session, &owner_labels("demo", "builder", Some("r1"))).await.unwrap());
    assert_eq!(soon(&mut changes).await, ObservedChange::Sessions);
    let owner = || async { observer.sessions().await.unwrap().unwrap().remove(0).owner.expect("it says whose it is") };
    let told = owner().await;
    assert_eq!((told.system.as_deref(), told.scope.as_deref(), told.agent.as_deref(), told.run.as_deref()), (Some("factory"), Some("demo"), Some("builder"), Some("r1")));
    assert!(runtime.label(&session, &run_is_over()).await.unwrap());
    assert_eq!(soon(&mut changes).await, ObservedChange::Sessions);
    let told = owner().await;
    assert_eq!((told.agent.as_deref(), told.run), (Some("builder"), None), "only the run is over");

    herdr.quiet(&["pane", "report-metadata", &pane, "--source", "irrlicht", "--token", "irr_cost_usd=1.25"]);
    assert_eq!(soon(&mut changes).await, ObservedChange::Usage(pane.clone()), "a figure moves no session");

    herdr.json(&["tab", "close", &tab]);
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), pushed.recv()).await.expect("the closed tab is told of").unwrap();
        if matches!(event.kind, RuntimeEventKind::SessionGone) {
            break;
        }
    }
    assert!(observer.sessions().await.unwrap().unwrap().is_empty());
    let gone = runtime.label(&session, &run_is_over()).await.unwrap_err().to_string();
    assert!(gone.contains("pane_not_found") || gone.contains("not found"), "{gone}");
}

async fn soon(changes: &mut ObservedChanges) -> ObservedChange {
    tokio::time::timeout(Duration::from_secs(10), changes.recv()).await.expect("a change is told of").unwrap()
}

#[tokio::test]
async fn an_installed_usage_plugin_answers_in_the_contract() {
    if !herdr_on_path() {
        eprintln!("skipped: no herdr on PATH");
        return;
    }
    let Ok(pane) = std::env::var("FACTORY_USAGE_TEST_PANE") else {
        eprintln!("skipped: set FACTORY_USAGE_TEST_PANE to the herdr pane to read usage for");
        return;
    };
    let listed = Command::new("herdr").args(["plugin", "action", "list"]).output().unwrap();
    let offers_usage = listed.status.success()
        && serde_json::from_slice::<Value>(&listed.stdout)
            .ok()
            .and_then(|v| v.pointer("/result/actions").and_then(Value::as_array).cloned())
            .is_some_and(|a| a.iter().any(|a| a.get("action_id").and_then(Value::as_str) == Some("usage")));
    if !offers_usage {
        eprintln!(
            "skipped: no plugin offers `usage` on herdr session {:?}",
            std::env::var("HERDR_SESSION").unwrap_or_default()
        );
        return;
    }
    let usage = HerdrObserver::new()
        .usage(&session(&pane))
        .await
        .expect("the installed plugin answers")
        .expect("a plugin offers usage");
    assert_eq!(usage.schema, 1);
    if let Some(handle) = &usage.handle {
        assert_eq!(handle, &pane);
    }
    for s in &usage.sessions {
        assert!(!s.session_id.is_empty());
    }
}
