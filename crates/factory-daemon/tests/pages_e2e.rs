//! Scope pages (#343) end to end: a real daemon subprocess, the `shell` agent
//! under `herdr` publishing through the real `factory` callback binary, and
//! -- when Google Chrome is installed -- a real browser showing the page in
//! the real UI, so the isolation claims are tested in a browser rather than
//! asserted about one.
//!
//! Fails, saying why, without `herdr` on PATH or the `factory` binary built
//! next to `factory-daemon`, like `workflow_shell_e2e.rs` -- whose header says
//! why that is not a skip, and how `FACTORY_QA_SKIP_E2E=1` makes it one. The
//! browser half skips on its own without Chrome. Needs no herdr server of its
//! own: like that file's, every `provision()` starts a headless herdr on a
//! session of its own, strips the live instance's variables from what it
//! starts and checks the daemon reports that session before any task runs, so
//! it is safe from a Factory run's shell or a herdr pane.
//!
//! The Notifications page (#463) is here too, for the browser: set up, refused,
//! changed by somebody else and saved, as a person does it.
//!
//! The rig is a copy of `workflow_shell_e2e.rs`'s, cut down to what this file
//! uses, rather than a shared module both would have to agree on.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const REFERENCE_PAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/pages/conference-radar.html");
const REFERENCE_DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/pages/conference-radar.json");
const PROBE: &str = include_str!("fixtures/pages/probe.html");
const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

// ------------------------------------------------------------- test rig

/// What a Factory run's shell, or any herdr pane, carries that points at the
/// live instance. Named one by one rather than every `FACTORY_*`, so an
/// operator's opt-ins still reach the daemon.
const LIVE_INSTANCE_ENV: &[&str] = &[
    "HERDR_SOCKET_PATH",
    "HERDR_CLIENT_SOCKET_PATH",
    "HERDR_PANE_ID",
    "HERDR_TAB_ID",
    "HERDR_WORKSPACE_ID",
    "HERDR_ENV",
    "FACTORY_SOCKET",
    "FACTORY_URL",
    "FACTORY_ROOT",
    "FACTORY_BIN",
    "FACTORY_TOKEN",
    "FACTORY_TASK_TOKEN",
    "FACTORY_RUN_TOKEN",
    "FACTORY_TASK_ID",
    "FACTORY_RUN_ID",
    "FACTORY_RUN_ATTEMPT",
    "FACTORY_SCOPE",
];

/// Point a child at the rig's own herdr session and at nothing of the live
/// instance's; an inherited `HERDR_SOCKET_PATH` would win over the session.
fn scrub<'a>(command: &'a mut Command, session: &str) -> &'a mut Command {
    for name in LIVE_INSTANCE_ENV {
        command.env_remove(name);
    }
    command.env("HERDR_SESSION", session)
}

/// A headless herdr server on a session of the rig's own, under the real
/// `HOME`. Stopped, and its session directory removed, on drop.
struct Herdr {
    bin: PathBuf,
    session: String,
    socket: String,
    server: Option<Child>,
}

impl Herdr {
    fn start(bin: PathBuf) -> Self {
        let session = format!("e2e-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let status = scrub(&mut Command::new(&bin), &session).args(["status", "--json"]).output().unwrap();
        assert!(status.status.success(), "herdr status: {}", String::from_utf8_lossy(&status.stderr));
        let status: Value = serde_json::from_slice(&status.stdout).unwrap();
        let socket = status.pointer("/server/socket").and_then(Value::as_str).expect("herdr names a socket").to_string();
        let server = scrub(&mut Command::new(&bin), &session)
            .arg("server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start herdr server");
        let mut herdr = Self { bin, session, socket, server: Some(server) };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !Path::new(&herdr.socket).exists() {
            if let Some(status) = herdr.server.as_mut().and_then(|s| s.try_wait().unwrap()) {
                let log = Path::new(&herdr.socket).with_file_name("herdr-server.log");
                panic!("herdr server exited ({status}):\n{}", std::fs::read_to_string(log).unwrap_or_default());
            }
            assert!(Instant::now() < deadline, "herdr server for {} never opened {}", herdr.session, herdr.socket);
            std::thread::sleep(Duration::from_millis(50));
        }
        herdr
    }

    fn stop(&mut self) {
        let Some(mut server) = self.server.take() else {
            return;
        };
        let _ = scrub(&mut Command::new(&self.bin), &self.session)
            .args(["server", "stop"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = server.kill();
        let _ = server.wait();
        if let Some(directory) = Path::new(&self.socket)
            .parent()
            .filter(|d| d.file_name() == Some(self.session.as_ref()))
        {
            let _ = std::fs::remove_dir_all(directory);
        }
    }
}

impl Drop for Herdr {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Daemon {
    child: Option<Child>,
    root: PathBuf,
    port: u16,
    factory_bin: PathBuf,
    herdr: Herdr,
}

impl Daemon {
    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn spawn(&mut self) {
        assert!(self.child.is_none(), "a previous daemon was never stopped");
        let log = std::fs::File::create(self.root.join("daemon.log")).expect("daemon.log");
        let child = scrub(&mut Command::new(env!("CARGO_BIN_EXE_factory-daemon")), &self.herdr.session)
            .arg("--root")
            .arg(&self.root)
            .arg("run")
            .env("FACTORY_BIN", &self.factory_bin)
            .env("FACTORY_HERDR_BIN", &self.herdr.bin)
            .env("FACTORY_RENEWALS_DISCOVERY", "0")
            // Without the stack cargo gives every child, as a hand-started daemon runs.
            .env_remove("RUST_MIN_STACK")
            .stdout(Stdio::from(log.try_clone().expect("dup log fd")))
            .stderr(Stdio::from(log))
            .spawn()
            .expect("spawn factory-daemon");
        self.child = Some(child);
        let url = format!("{}/api/status", self.base_url());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some((200, _, _)) = raw_request("GET", &url, None) {
                return self.assert_own_herdr();
            }
            if Instant::now() > deadline {
                let log = std::fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default();
                panic!("daemon never answered /api/status; log:\n{log}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Fail closed before a task can open a pane: the daemon's herdr runtime
    /// -- `herdr status --json` in the daemon's own environment -- has to be
    /// on the rig's own session. `endpoint` is the part that tells: herdr
    /// echoes `HERDR_SESSION` back even when the socket it reaches is not it.
    fn assert_own_herdr(&self) {
        let runtimes = call("GET", &format!("{}/api/agent-runtime", self.base_url()), None)["runtimes"].clone();
        let own = runtimes.as_array().into_iter().flatten().any(|runtime| {
            runtime["runtime"] == "herdr"
                && runtime["session"] == self.herdr.session.as_str()
                && runtime["endpoint"] == self.herdr.socket.as_str()
        });
        assert!(
            own,
            "the daemon under test does not reach the rig's herdr session {} ({}); \
             refusing to let it open a pane anywhere else: {runtimes}",
            self.herdr.session, self.herdr.socket
        );
    }

    /// A restart, the way `launchctl kickstart -k` does one: SIGTERM, then a
    /// fresh process on the same root.
    fn restart(&mut self) {
        let mut child = self.child.take().expect("daemon is running");
        let pid = child.id().to_string();
        let status = Command::new("kill").args(["-TERM", &pid]).status().expect("run kill(1)");
        assert!(status.success(), "kill -TERM {pid} failed");
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().expect("poll child").is_none() {
            assert!(Instant::now() < deadline, "daemon did not exit after SIGTERM");
            std::thread::sleep(Duration::from_millis(50));
        }
        self.spawn();
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.herdr.stop();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let candidate = dir.join(name);
        candidate.is_file().then_some(candidate)
    })
}

fn find_factory_bin() -> Option<PathBuf> {
    let daemon = PathBuf::from(env!("CARGO_BIN_EXE_factory-daemon"));
    let sibling = daemon.parent()?.join("factory");
    sibling.is_file().then_some(sibling)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// Fails, saying why, when this file's tests cannot run; `true` (and prints
/// why) instead with `FACTORY_QA_SKIP_E2E=1`.
fn missing_prerequisites() -> bool {
    let missing = if find_on_path("herdr").is_none() {
        "herdr is not on PATH"
    } else if find_factory_bin().is_none() {
        "the `factory` binary is not built next to factory-daemon (cargo build --workspace first)"
    } else {
        return false;
    };
    if std::env::var_os("FACTORY_QA_SKIP_E2E").is_some_and(|value| value == "1") {
        eprintln!("skipping (FACTORY_QA_SKIP_E2E=1): {missing}");
        return true;
    }
    panic!("{missing}; set FACTORY_QA_SKIP_E2E=1 to skip the end-to-end tests instead");
}

/// One HTTP/1.1 request with `Connection: close`: status, lowercased head,
/// body. `None` for any connection failure.
fn raw_request(method: &str, url: &str, body: Option<&Value>) -> Option<(u16, String, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let payload = body.map(|value| serde_json::to_vec(value).unwrap());
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n");
    if let Some(payload) = &payload {
        request.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", payload.len()));
    }
    request.push_str("\r\n");
    let mut stream = std::net::TcpStream::connect(authority).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
    stream.write_all(request.as_bytes()).ok()?;
    if let Some(payload) = &payload {
        stream.write_all(payload).ok()?;
    }
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = head.lines().next()?.split_whitespace().nth(1)?.parse().ok()?;
    Some((status, head.to_ascii_lowercase(), body.to_string()))
}

fn call(method: &str, url: &str, body: Option<&Value>) -> Value {
    let (status, _, text) = raw_request(method, url, body).unwrap_or_else(|| panic!("{method} {url}: no response"));
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{method} {url} json ({e}): {text}"));
    assert_eq!(status, 200, "{method} {url} -> HTTP {status}: {text}");
    assert_eq!(value["status"], "ok", "{method} {url}: {value}");
    value["data"].clone()
}

fn wait_for<F: FnMut() -> Option<Value>>(what: &str, timeout: Duration, mut poll: F) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out after {timeout:?} waiting for {what}");
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// A fresh instance whose root scope, `demo`, runs the `shell` harness and
/// declares two pages, with the reference page on its dashboard and one page
/// in its knowledge vault, so the knowledge view has a graph to draw.
fn provision() -> Daemon {
    let herdr_bin = find_on_path("herdr").unwrap();
    let factory_bin = find_factory_bin().unwrap();
    let root = std::env::temp_dir().join(format!("f343-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
    std::fs::create_dir_all(&root).unwrap();
    let herdr = Herdr::start(herdr_bin);
    let init = scrub(&mut Command::new(env!("CARGO_BIN_EXE_factory-daemon")), &herdr.session)
        .arg("--root")
        .arg(&root)
        .args(["init", "--name", "demo"])
        .output()
        .unwrap();
    assert!(init.status.success(), "init: {}", String::from_utf8_lossy(&init.stderr));
    assert!(Command::new("git").arg("init").arg("--quiet").arg(&root).status().unwrap().success());

    let port = free_port();
    let config_path = root.join(".factory/config.yaml");
    let mut doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    let interfaces = doc["daemon"]["interfaces"].as_sequence_mut().unwrap();
    interfaces.retain(|i| i["kind"].as_str() != Some("http"));
    interfaces.push(serde_yaml_ng::to_value(json!({"kind": "http", "bind": format!("127.0.0.1:{port}")})).unwrap());
    doc["daemon"]["power_assertion"] = false.into();
    doc["scope"]["agent"] = serde_yaml_ng::to_value(json!({"harness": "shell", "lifetime": "task"})).unwrap();
    doc["scope"]["pages"] = serde_yaml_ng::to_value(json!([
        {"name": "conference-radar", "title": "Konferenz-Radar", "max_bytes": "5MB", "keep": 3},
        {"name": "probe"}
    ]))
    .unwrap();
    doc["dashboard"] = serde_yaml_ng::to_value(json!({"tiles": [
        {"page": "conference-radar", "size": "xl"},
        {"view": "kpis", "size": "xl"}
    ]}))
    .unwrap();
    std::fs::write(&config_path, serde_yaml_ng::to_string(&doc).unwrap()).unwrap();
    let vault = root.join(".factory/knowledge");
    std::fs::create_dir_all(&vault).unwrap();
    std::fs::write(vault.join("radar.md"), "---\ntitle: Radar\n---\n\n# Radar\n\nWhere the radar's dates come from.\n").unwrap();

    let mut daemon = Daemon { child: None, root, port, factory_bin, herdr };
    daemon.spawn();
    daemon
}

/// Run `instructions` as a `shell` task in `demo` and wait for its run to end.
fn shell_task(base: &str, title: &str, instructions: &str) -> Value {
    let created = call(
        "POST",
        &format!("{base}/api/tasks"),
        Some(&json!({"title": title, "estimate_seconds": 600, "instructions": instructions, "scope": "demo", "agent": "shell", "worktree": false})),
    );
    let id = created["task"]["id"].as_str().unwrap().to_string();
    call("POST", &format!("{base}/api/tasks/{id}/run"), Some(&json!({})));
    wait_for(title, Duration::from_secs(60), || {
        let task = call("GET", &format!("{base}/api/tasks/{id}"), None)["task"].clone();
        matches!(task["status"].as_str(), Some("done" | "failed" | "blocked")).then_some(task)
    })
}

fn pages(base: &str) -> Vec<Value> {
    call("GET", &format!("{base}/api/pages?scope=demo"), None)["pages"].as_array().cloned().unwrap()
}

fn page<'a>(pages: &'a [Value], name: &str) -> &'a Value {
    pages.iter().find(|p| p["name"] == name).unwrap_or_else(|| panic!("no page {name}: {pages:?}"))
}

// -------------------------------------------------------------- the tests

/// A `shell` run publishes the reference page through `factory page
/// publish`, journaled on that run; an undeclared page is refused; a
/// rollback survives a restart; and the page is served under its own CSP.
#[test]
fn a_shell_run_publishes_the_reference_page_and_a_rollback_survives_a_restart() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    let base = daemon.base_url();
    assert!(page(&pages(&base), "conference-radar")["current"].is_null(), "declared, not published yet");

    let publish = format!(
        "\"$FACTORY_BIN\" page publish conference-radar --file '{REFERENCE_PAGE}' --data '{REFERENCE_DATA}' && \
         \"$FACTORY_BIN\" page publish conference-radar --file '{REFERENCE_PAGE}' --title 'Without data'"
    );
    let task = shell_task(&base, "publish the radar", &publish);
    assert_eq!(task["status"], "done", "{task}");
    let id = task["id"].as_str().unwrap();

    let entries = call("GET", &format!("{base}/api/tasks/{id}/entries"), None)["entries"].as_array().cloned().unwrap();
    let published: Vec<&Value> = entries.iter().filter(|e| e["kind"] == "page_published").collect();
    assert_eq!(published.len(), 2, "every publish is journaled on the run: {entries:?}");
    assert!(published.iter().all(|e| e["run_id"].is_string() && e["data"]["sha256"].is_string() && e["data"]["bytes"].is_u64()));

    let radar = page(&pages(&base), "conference-radar").clone();
    let versions = radar["versions"].as_array().unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(radar["current"]["title"], "Without data");
    let with_data = versions.iter().find(|v| v["data_bytes"].is_u64()).expect("the first publish carried data");
    assert_eq!(with_data["run_id"], published[0]["run_id"]);
    let with_data_sha = with_data["sha256"].as_str().unwrap().to_string();

    // Refused: a page the scope does not declare. The run's own output says why.
    let refused = shell_task(
        &base,
        "publish an undeclared page",
        &format!("\"$FACTORY_BIN\" page publish not-declared --file '{REFERENCE_PAGE}' 2>&1; echo \"exit=$?\""),
    );
    let said = refused["result"].as_str().unwrap_or_default();
    assert!(said.contains("declares no page \"not-declared\"") && said.contains("exit=1"), "{refused}");

    // Roll back to the version with data, then restart the daemon.
    let rolled = call(
        "POST",
        &format!("{base}/api/pages/rollback"),
        Some(&json!({"scope": "demo", "name": "conference-radar", "version": &with_data_sha[..10]})),
    );
    assert_eq!(rolled["page"]["current"]["sha256"], with_data_sha.as_str());
    daemon.restart();
    let radar = page(&pages(&base), "conference-radar").clone();
    assert_eq!(radar["current"]["sha256"], with_data_sha.as_str(), "the rollback survives a restart");

    let (status, head, html) = raw_request("GET", &format!("{base}/pages/demo/conference-radar"), None).unwrap();
    assert_eq!(status, 200);
    assert_eq!(html, std::fs::read_to_string(REFERENCE_PAGE).unwrap());
    assert!(head.contains("content-security-policy: default-src 'none'; script-src 'unsafe-inline'"), "{head}");
    assert!(head.contains("connect-src 'none'") && head.contains("sandbox allow-scripts"), "{head}");

    let dashboard = call("GET", &format!("{base}/api/dashboard"), None);
    assert_eq!(dashboard["page_scopes"]["conference-radar"], "demo", "{dashboard}");

    // In a browser: the dashboard tile and the Pages view render the reference
    // page and hand it the version's data with postMessage -- and the UI's own
    // baseline CSP refuses nothing the UI itself does, there or on the views
    // that load scripts, draw on a canvas or open sockets of their own.
    if let Some(chrome) = chrome() {
        for (route, drawn) in [
            ("all/dash/dashboard", "document.querySelector('#dash iframe[data-page-key]')"),
            ("demo/dash/pages/demo/conference-radar", "document.querySelector('#pages-frame iframe[data-page-key]')"),
        ] {
            let mut ui = open_view(&chrome, &daemon, route, drawn);
            ui.wait_for_line("the reference page to render the published data", |line| {
                line.contains("factory-page conference-radar rendered 12 conferences from factory data")
            });
            assert_ui_csp_quiet(&ui.console(), &base);
        }
        for (route, drawn) in [
            ("all/dash/site", "document.getElementById('site-labels').childElementCount"),
            ("all/imp/knowledge", "document.getElementById('knowledge-graph').childElementCount"),
            ("all/dir/policy", "!document.getElementById('policy-empty').hidden"),
            ("all/harn/occupancy", "document.querySelector('#occ .occ-axis')"),
        ] {
            assert_ui_csp_quiet(&open_view(&chrome, &daemon, route, drawn).console(), &base);
        }
    }
}

/// Opens the UI at `#<route>` and returns once that route's view is on screen
/// and has drawn -- `drawn`, a JavaScript expression, says when -- and the
/// UI's socket is live. A quiet console proves nothing about a view that
/// never got that far.
fn open_view(chrome: &Path, daemon: &Daemon, route: &str, drawn: &str) -> Browser {
    let view = route.split('/').nth(2).expect("<scope>/<level>/<view>");
    let mut ui = Browser::open(chrome, &format!("{}/#{route}", daemon.base_url()), &daemon.root);
    ui.wait_until(
        &format!("the {view} view to draw"),
        &format!(
            "!document.getElementById('view-{view}').hidden && \
             document.getElementById('dot').classList.contains('live') && ({drawn})"
        ),
    );
    ui
}

/// No console line reports the UI's own CSP refusing something -- only a
/// page's, from under `/pages/`, may.
fn assert_ui_csp_quiet(log: &str, base: &str) {
    let page_source = format!("source: {base}/pages/");
    let refused: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("Content Security Policy") && !l.contains(&page_source))
        .collect();
    assert!(refused.is_empty(), "the UI's baseline CSP refused the UI itself:\n{}", refused.join("\n"));
}

/// The isolation claims, in a real browser: the probe page, shown in the UI's
/// own Pages view, reaches neither the UI's storage nor `/api/*` nor the
/// network. A control run of the same probe outside the sandbox and CSP
/// proves the probe would have noticed.
#[test]
fn a_page_in_the_ui_cannot_reach_the_api_the_uis_storage_or_the_network() {
    if missing_prerequisites() {
        return;
    }
    let Some(chrome) = chrome() else {
        eprintln!("skipping: Google Chrome is not installed at {CHROME}");
        return;
    };
    let daemon = provision();
    let base = daemon.base_url();

    let canary = Canary::start();
    let probe = PROBE.replace("__CANARY__", &canary.url()).replace("__DAEMON__", &base);
    let published = call(
        "POST",
        &format!("{base}/api/pages/publish"),
        Some(&json!({"scope": "demo", "name": "probe", "html": probe})),
    );
    assert!(published["version"]["sha256"].is_string(), "{published}");

    let mut ui = Browser::open(&chrome, &format!("{base}/#demo/dash/pages/demo/probe"), &daemon.root);
    let results = probe_results(&mut ui);
    assert_eq!(results["origin"], "null", "an opaque origin: {results}");
    for key in ["storage", "parent_storage", "parent_document", "cookie"] {
        let got = results[key].as_str().unwrap_or_default();
        assert!(got.starts_with("blocked:"), "{key} reached the UI: {got} ({results})");
    }
    for key in ["api_status", "api_status_absolute", "api_create_task", "api_create_task_simple", "xhr", "fetch_canary"] {
        let got = results[key].as_str().unwrap_or_default();
        assert!(got.starts_with("blocked:"), "{key} was not refused: {got} ({results})");
    }
    assert_eq!(results["popup_canary"], "opened:false", "{results}");
    assert!(results["top_navigation"].as_str().unwrap_or_default().starts_with("blocked:"), "{results}");
    // Let anything late arrive before counting, with the page still open. No
    // HTTP request reached the canary -- not even the frame navigating itself
    // away, the last thing the probe does, which the UI's own
    // `frame-src 'self'` refuses. Chrome may still open and drop a bare TCP
    // connection for that refused navigation before it checks the policy
    // (no request line, nothing sent); that is counted apart and documented
    // in the README rather than mistaken for a request.
    ui.wait_for_line("the UI to refuse the frame navigating itself away", |line| {
        line.contains("frame-src 'self'") && line.contains(&canary.url())
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(canary.hits(), Vec::<String>::new(), "the page reached the network: {results}");
    eprintln!("bare connections the browser opened and dropped: {}", canary.bare());
    let tasks = call("GET", &format!("{base}/api/tasks"), None)["tasks"].as_array().cloned().unwrap();
    assert!(!tasks.iter().any(|t| t["title"] == "probe-pwned"), "a page created a task through /api/*");

    // The control: the same probe, served plainly -- top level, no CSP, no
    // sandbox. Here it must reach storage and the canary, or the assertions
    // above proved nothing.
    let control_canary = Canary::start();
    let plain = Canary::serving(PROBE.replace("__CANARY__", &control_canary.url()).replace("__DAEMON__", &base));
    let mut control = Browser::open(&chrome, &format!("{}/probe", plain.url()), &daemon.root);
    let results = probe_results(&mut control);
    assert!(results["storage"].as_str().unwrap_or_default().starts_with("read:"), "control: {results}");
    std::thread::sleep(Duration::from_millis(500));
    let hits = control_canary.hits();
    assert!(hits.iter().any(|h| h.contains("/fetch")), "control canary saw {hits:?}");
    assert!(hits.iter().any(|h| h.contains("/image")), "control canary saw {hits:?}");
}

/// The Notifications page as a person uses it: switched on from nothing, a
/// setting that cannot hold and what was typed beside it, a change somebody
/// else made meanwhile, and another channel for questions that the next one
/// uses, without a restart.
#[test]
fn the_notifications_page_changes_where_messages_go_and_loses_nothing_that_was_typed() {
    if missing_prerequisites() {
        return;
    }
    let Some(chrome) = chrome() else {
        eprintln!("skipping: Google Chrome is not installed at {CHROME}");
        return;
    };
    // Two channels on a made-up Telegram of this test's own.
    let bot = Canary::serving(r#"{"ok":true,"result":{"message_id":7}}"#.into());
    let mut daemon = provision();
    let token = daemon.root.join(".factory/bot-token");
    std::fs::write(&token, format!("123456:{}", "A".repeat(35))).unwrap();
    std::fs::set_permissions(&token, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let config_path = daemon.root.join(".factory/config.yaml");
    let mut config = std::fs::read_to_string(&config_path).unwrap();
    config.push_str(&format!("secrets:\n- {{ name: bot-token, kind: token, source: {{ from: file, path: {} }}, expires: never }}\nchannels:\n", token.display()));
    for (name, chat) in [("phone", 111), ("spare", 222)] {
        config.push_str(&format!(
            "- {{ name: {name}, kind: telegram, token: {{ secret: bot-token }}, chat: {{ from: command, run: 'printf {chat}' }}, api: '{}' }}\n",
            bot.url()
        ));
    }
    // And a mail server that nobody asks: the page only shows the mail.
    config.push_str("- { name: post, kind: email, smtp: 'smtp://127.0.0.1:9', from: { from: command, run: 'printf factory@example.com' }, to: { from: command, run: 'printf owner@example.com' } }\n");
    std::fs::write(&config_path, config).unwrap();
    daemon.restart();
    let base = daemon.base_url();
    let block = || call("GET", &format!("{base}/api/notifications"), None)["notifications"]["notifications"].clone();

    let mut ui = open_view(&chrome, &daemon, "all/dash/notifications", "document.querySelector('.notif-off [data-do=start]')");
    // As the keyboard and the mouse do it: the events the browser sends.
    // A button that is pressed has the focus, as it has with either of them.
    let press = |ui: &mut Browser, what: &str| ui.evaluate(&format!("(() => {{ const el = document.querySelector({what:?}); el.focus(); el.click(); }})()"));
    let type_in = |ui: &mut Browser, id: &str, text: &str| {
        ui.evaluate(&format!(
            "(() => {{ const el = document.getElementById({id:?}); el.focus(); el.value = {text:?}; el.dispatchEvent(new Event(el.tagName === 'SELECT' ? 'change' : 'input', {{ bubbles: true }})); }})()"
        ));
    };
    let said = |toast: &str| format!("document.body.innerText.includes({toast:?})");

    press(&mut ui, ".notif-off [data-do=start]");
    ui.wait_until("the form", "document.getElementById('nf-routes.question.channel')");
    assert_eq!(block(), Value::Null, "nothing is on before it is saved");
    type_in(&mut ui, "nf-link_base", "https://factory.example.net");
    type_in(&mut ui, "nf-timezone", "Europe/Atlantis");
    press(&mut ui, "#notif-save [data-do=save]");
    ui.wait_until("the refusal at its setting", "document.getElementById('nf-timezone-err')?.textContent.includes('Atlantis')");
    assert_eq!(ui.evaluate("document.getElementById('nf-link_base').value + ' ' + document.getElementById('nf-timezone').value"), "https://factory.example.net Europe/Atlantis");
    assert_eq!(block(), Value::Null);
    type_in(&mut ui, "nf-timezone", "Europe/Berlin");
    press(&mut ui, "#notif-save [data-do=save]");
    ui.wait_until("the block to be saved", "document.getElementById('notif-sub').textContent === 'on'");
    assert_eq!(block()["timezone"], "Europe/Berlin");
    assert_eq!(block()["routes"]["question"], json!({"channel": "phone"}), "no default is written");

    // Somebody else changes it while this page is being edited.
    type_in(&mut ui, "nf-routes.question.channel", "spare");
    let mut theirs = block();
    theirs["language"] = "de".into();
    call("PUT", &format!("{base}/api/notifications"), Some(&json!({"notifications": theirs})));
    press(&mut ui, "#notif-save [data-do=save]");
    ui.wait_until("the page to say so", &said("changed elsewhere while you were editing"));
    assert_eq!(block(), theirs, "theirs is not overwritten");
    assert_eq!(ui.evaluate("document.getElementById('nf-routes.question.channel').value"), "spare", "nor is mine lost");
    press(&mut ui, "[data-do=mine]");
    press(&mut ui, "#notif-save [data-do=save]");
    ui.wait_until("the channel to be saved", "document.querySelector('#notif-save [role=status]').textContent === 'Saved'");
    assert_eq!(block()["routes"]["question"]["channel"], "spare");

    // What goes out now goes there.
    let before = bot.hits().len();
    press(&mut ui, "[data-test=question]");
    ui.wait_until("what came of the test", &said("Sent on spare"));
    assert!(bot.hits().len() > before);

    // The daily report, as the mail would look: in a frame this page cannot
    // look into, and so nothing in the frame can look out of it.
    press(&mut ui, "#nf-daily_report");
    ui.wait_until("its settings", "document.getElementById('nf-daily_report.channel')?.value === 'post'");
    press(&mut ui, "#notif-save [data-do=save]");
    ui.wait_until("it to be saved", "document.querySelector('#notif-save [role=status]').textContent === 'Saved'");
    assert_eq!(block()["daily_report"], json!({"channel": "post", "at": "07:30"}));
    press(&mut ui, "[data-do=to-next]");
    ui.wait_until("the mail", "document.querySelector('.notif-mail')?.srcdoc.includes('<!DOCTYPE html>')");
    assert_eq!(ui.evaluate("(({ sandbox, allow, contentDocument }) => [String(sandbox), allow, contentDocument])(document.querySelector('.notif-mail'))"), json!(["", "", null]));
    assert!(ui.evaluate("location.hash").as_str().unwrap().ends_with("/notifications/next"));
    assert_ui_csp_quiet(&ui.console(), &base);
}

// --------------------------------------------------------------- browser

fn chrome() -> Option<PathBuf> {
    let path = PathBuf::from(CHROME);
    path.is_file().then_some(path)
}

/// How long a page may take to get where a test waits for it. Reaching it is
/// a failure, never a reason to go on.
const PAGE_DEADLINE: Duration = Duration::from_secs(60);

/// One page open in headless Chrome, on a throwaway profile, until dropped.
///
/// It runs on the real clock and a test waits for what the page does, driving
/// Chrome over its debugging pipe. `--virtual-time-budget` cannot do that: a
/// scope page's sandboxed frame runs in a process of its own, which the UI's
/// virtual clock does not wait for, so Chrome could spend the whole budget
/// and quit while the frame still had no data.
struct Browser {
    chrome: Child,
    /// Chrome reads commands here, each ended by a NUL ...
    commands: ChildStdin,
    /// ... and answers here.
    answers: Receiver<Value>,
    /// Every line Chrome wrote to stderr so far.
    stderr: Arc<Mutex<Vec<String>>>,
    /// The page's debugging session, once attached.
    session: Option<String>,
    sent: u64,
    url: String,
    profile: PathBuf,
}

impl Browser {
    fn open(chrome: &Path, url: &str, scratch: &Path) -> Self {
        let profile = scratch.join(format!("chrome-{}", uuid::Uuid::new_v4().simple()));
        // `--remote-debugging-pipe` is file descriptors 3 and 4, which only a
        // shell can hand over without `unsafe`; `exec` leaves Chrome itself as
        // the child.
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exec \"$0\" \"$@\" 3<&0 4>&1 </dev/null >&2"])
            .arg(chrome)
            .args([
                "--headless=new",
                "--disable-gpu",
                // WebGL in software: without it the site plan falls back to words.
                "--enable-unsafe-swiftshader",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-component-update",
                "--disable-sync",
                "--enable-logging=stderr",
                "--v=0",
                "--remote-debugging-pipe",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run Chrome");

        let (answer, answers) = mpsc::channel();
        let pipe = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || {
            for message in pipe.split(0).map_while(Result::ok) {
                let Ok(message) = serde_json::from_slice(&message) else { continue };
                if answer.send(message).is_err() {
                    return;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let (lines, log) = (stderr.clone(), BufReader::new(child.stderr.take().unwrap()));
        std::thread::spawn(move || {
            for line in log.split(b'\n').map_while(Result::ok) {
                lines.lock().unwrap().push(String::from_utf8_lossy(&line).into_owned());
            }
        });

        let commands = child.stdin.take().unwrap();
        let mut browser =
            Self { chrome: child, commands, answers, stderr, session: None, sent: 0, url: url.to_string(), profile };
        let page = browser.wait("Chrome to open its first page", |chrome| {
            let targets = chrome.command("Target.getTargets", json!({}));
            let page = targets["targetInfos"].as_array()?.iter().find(|target| target["type"] == "page")?;
            Some(page["targetId"].clone())
        });
        let attached = browser.command("Target.attachToTarget", json!({"targetId": page, "flatten": true}));
        browser.session = Some(attached["sessionId"].as_str().expect("a session").to_string());
        let navigated = browser.command("Page.navigate", json!({"url": url}));
        assert!(navigated["errorText"].is_null(), "Chrome could not open {url}: {navigated}");
        browser
    }

    /// The result of a DevTools command that has to succeed.
    fn command(&mut self, method: &str, params: Value) -> Value {
        let answer = self.ask(method, params);
        assert!(answer["error"].is_null(), "{method}: {answer}");
        answer["result"].clone()
    }

    /// Send one DevTools command and return Chrome's answer, error or not.
    fn ask(&mut self, method: &str, params: Value) -> Value {
        self.sent += 1;
        let mut message = json!({"id": self.sent, "method": method, "params": params});
        if let Some(session) = &self.session {
            message["sessionId"] = session.as_str().into();
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        let sent = self.commands.write_all(&bytes);
        let deadline = Instant::now() + PAGE_DEADLINE;
        while sent.is_ok() {
            match self.answers.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(answer) if answer["id"] == self.sent => return answer,
                Ok(_) => {} // an event, not an answer
                Err(_) => break,
            }
        }
        let exited = self.chrome.try_wait().ok().flatten();
        panic!("Chrome never answered {method} (exited: {exited:?}); stderr:\n{}", self.stderr.lock().unwrap().join("\n"));
    }

    /// `expression` in the page's own document; null while it throws or there
    /// is no document to ask, as while the page is still loading.
    fn evaluate(&mut self, expression: &str) -> Value {
        self.ask("Runtime.evaluate", json!({"expression": expression, "returnByValue": true}))["result"]["result"]["value"].clone()
    }

    /// Wait until `condition`, a JavaScript expression, holds in the page.
    fn wait_until(&mut self, what: &str, condition: &str) {
        self.wait(what, |page| (page.evaluate(&format!("!!({condition})")) == true).then_some(()))
    }

    /// Wait for a console line, from any frame, and return it.
    fn wait_for_line(&mut self, what: &str, wanted: impl Fn(&str) -> bool) -> String {
        self.wait(what, |page| page.console_so_far().into_iter().find(|line| wanted(line)))
    }

    fn wait<T>(&mut self, what: &str, mut poll: impl FnMut(&mut Self) -> Option<T>) -> T {
        let deadline = Instant::now() + PAGE_DEADLINE;
        loop {
            if let Some(value) = poll(self) {
                return value;
            }
            if Instant::now() > deadline {
                let shown = self.evaluate("document.body.innerText.slice(0, 2000)");
                panic!(
                    "{}: waited {PAGE_DEADLINE:?} for {what}; console:\n{}\nthe page shows:\n{}",
                    self.url,
                    self.console_so_far().join("\n"),
                    shown.as_str().unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// What every frame has logged to the console so far. Chrome prints each
    /// message as `INFO:CONSOLE... "message", source: ...` on stderr.
    fn console_so_far(&self) -> Vec<String> {
        self.stderr.lock().unwrap().iter().filter(|line| line.contains(":CONSOLE")).cloned().collect()
    }

    /// The console with everything the page itself has logged up to now: a
    /// line of our own goes in last, and once it is out so is the rest.
    fn console(&mut self) -> String {
        let mark = format!("factory-e2e mark {}", uuid::Uuid::new_v4().simple());
        self.evaluate(&format!("console.log('{mark}')"));
        self.wait_for_line("the console to catch up", |line| line.contains(&mark));
        self.console_so_far().join("\n")
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Asked first, so Chrome takes its helper processes down with it.
        let _ = self.commands.write_all(b"{\"id\":0,\"method\":\"Browser.close\"}\0");
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(self.chrome.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.chrome.kill();
        let _ = self.chrome.wait();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

fn probe_results(page: &mut Browser) -> Value {
    let line = page.wait_for_line("the probe to report", |line| line.contains("\"FACTORY-PROBE "));
    let start = line.find("FACTORY-PROBE ").unwrap() + "FACTORY-PROBE ".len();
    let end = line.rfind("\", source:").unwrap();
    serde_json::from_str(&line[start..end]).unwrap_or_else(|e| panic!("probe output ({e}): {line}"))
}

/// A loopback listener that records every request it is sent and answers
/// each with `body` (or an empty 204) -- the canary a page must never reach,
/// and the plain server the control run is served from.
struct Canary {
    port: u16,
    /// The request line of every HTTP request it was sent.
    hits: Arc<Mutex<Vec<String>>>,
    /// Connections that sent nothing before closing.
    bare: Arc<AtomicUsize>,
}

/// Whether `request` announces more of a body than has arrived.
fn body_to_come(request: &[u8]) -> bool {
    let text = String::from_utf8_lossy(request);
    let Some((head, body)) = text.split_once("\r\n\r\n") else { return !text.starts_with("GET") };
    let length = head.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok());
    body.len() < length.unwrap_or(0)
}

impl Canary {
    fn start() -> Self {
        Self::listen(None)
    }

    fn serving(body: String) -> Self {
        Self::listen(Some(body))
    }

    fn listen(body: Option<String>) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let bare = Arc::new(AtomicUsize::new(0));
        let (seen, counted) = (hits.clone(), bare.clone());
        std::thread::spawn(move || {
            let bare = counted;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let first = String::from_utf8_lossy(&buf[..n]).lines().next().unwrap_or("").to_string();
                if first.is_empty() {
                    bare.fetch_add(1, Ordering::SeqCst);
                    continue;
                }
                seen.lock().unwrap().push(first);
                // A request with a body is read to its end: closing on unread
                // bytes would take the answer with it.
                let mut request = buf[..n].to_vec();
                while body_to_come(&request) {
                    match stream.read(&mut buf) {
                        Ok(n) if n > 0 => request.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                let response = match &body {
                    Some(html) => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                        html.len()
                    ),
                    None => "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = stream.write_all(response.as_bytes());
            }
        });
        Self { port, hits, bare }
    }

    fn bare(&self) -> usize {
        self.bare.load(Ordering::SeqCst)
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}
