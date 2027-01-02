//! End-to-end coverage against a real daemon subprocess, a real HTTP client,
//! and the `shell` agent under `herdr` -- the acceptance criterion this
//! repository's other tests cannot stand in for, because they all talk to an
//! in-process `Engine` with a fake runtime.
//!
//! Fails, saying why, when `herdr` is not on PATH or the `factory` binary is
//! not built next to `factory-daemon`. The second check is not incidental:
//! `ShellAgent::prompt` (see `crates/factory-plugins/src/builtin/agents.rs`)
//! writes the literal shell command `{factory_bin} task report {id} --status
//! done ...` into the session -- a task's terminal status comes from that
//! binary actually running, not from herdr's own idea of whether the pane
//! looks busy. Without it, no task here could ever reach `done`.
//!
//! It used to skip instead, and a skip is a pass: the test harness keeps a
//! passing test's stderr to itself, so every test here reported `ok` in 0.00s
//! and the reason was never shown. On a machine that cannot run them, set
//! `FACTORY_QA_SKIP_E2E=1` to skip on purpose; it only turns a missing
//! prerequisite into a skip, and changes nothing where both are there.
//!
//! `cargo test --workspace` builds a current `factory` itself, because
//! `factory-cli` has an integration test (`crates/factory-cli/tests/smoke.rs`).
//! `cargo test -p factory-daemon` builds only this package's targets, so the
//! fix there is `cargo build --workspace` (or `--bin factory`) first. Never
//! shells out to `cargo build` itself: it would have to work out the profile,
//! target triple and target directory from where `factory-daemon` lives, and
//! every test in this file would race to start it.
//!
//! Needs no herdr server of its own and is safe to run from anywhere --
//! including a Factory run's shell or a herdr pane, whose environment points
//! at the live herdr session and the live daemon. Every `provision()` starts a
//! headless herdr on a session of its own (`Herdr`), strips the live
//! instance's variables from everything it starts (`scrub`), and refuses to go
//! on unless the daemon under test reports that session as its runtime's
//! (`Daemon::assert_own_herdr`) -- before any task could open a pane.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

// ------------------------------------------------------------- test rig

/// What a Factory run's shell, or any herdr pane, carries that points at the
/// live instance: its herdr session and pane, its daemon and callback binary,
/// and the run's tokens and identity. Named one by one rather than every
/// `FACTORY_*`, so an operator's opt-ins (`FACTORY_OPENSHELL_SOURCE`,
/// `FACTORY_DATES_*`, `FACTORY_HERDR_USAGE_PLUGIN`) still reach the daemon.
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

/// Point a child that can reach herdr or a daemon at the rig's own herdr
/// session and at nothing of the live instance's. Setting `HERDR_SESSION`
/// alone would not do: an inherited `HERDR_SOCKET_PATH` wins over it.
fn scrub<'a>(command: &'a mut Command, session: &str) -> &'a mut Command {
    for name in LIVE_INSTANCE_ENV {
        command.env_remove(name);
    }
    command.env("HERDR_SESSION", session)
}

/// A headless herdr server of the rig's own, on a session nobody else uses,
/// so a test daemon's panes can only ever open there. Under the real `HOME`,
/// unlike `herdr_usage.rs`'s: a pane keeps the shell rc and git identity a
/// task's commands expect. Stopped, and its session directory removed, on
/// drop -- or earlier, by `Daemon`'s, once the daemon is gone.
struct Herdr {
    bin: PathBuf,
    session: String,
    /// As `herdr status --json` names it, which is also what the daemon's
    /// own runtime diagnostic reports.
    socket: String,
    server: Option<Child>,
}

impl Herdr {
    fn start(bin: PathBuf) -> Self {
        // Short: the session's sockets live in a directory named after it,
        // and a socket path past `sun_path`'s ~104 bytes cannot be bound.
        let session = format!("e2e-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        // `herdr status` names the socket even while no server runs, and
        // knows where herdr keeps it, `XDG_CONFIG_HOME` included.
        let status = scrub(&mut Command::new(&bin), &session)
            .args(["status", "--json"])
            .output()
            .expect("run herdr status");
        assert!(status.status.success(), "herdr status: {}", String::from_utf8_lossy(&status.stderr));
        let status: Value = serde_json::from_slice(&status.stdout).expect("herdr status --json");
        let socket = status
            .pointer("/server/socket")
            .and_then(Value::as_str)
            .expect("herdr status names the session's socket")
            .to_string();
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
            let exited = herdr.server.as_mut().and_then(|s| s.try_wait().expect("poll herdr server"));
            if let Some(status) = exited {
                let log = Path::new(&herdr.socket).with_file_name("herdr-server.log");
                panic!(
                    "herdr server for {} exited ({status}) before opening {}; {}:\n{}",
                    herdr.session,
                    herdr.socket,
                    log.display(),
                    std::fs::read_to_string(&log).unwrap_or_default()
                );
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
        // `server stop` takes the sockets with it but leaves the log behind.
        // This session's own directory, recognised by its own name -- never
        // anything above it.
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

/// Kills the daemon, stops its herdr and removes the temp root even when an
/// assertion panics partway through -- `Drop` runs during unwinding, plain
/// cleanup code after the assertions would not.
struct Daemon {
    child: Option<Child>,
    root: PathBuf,
    port: u16,
    factory_bin: PathBuf,
    herdr: Herdr,
    github_path: Option<PathBuf>,
}

impl Daemon {
    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn spawn(&mut self) {
        assert!(self.child.is_none(), "a previous daemon was never stopped");
        let log = std::fs::File::create(self.root.join("daemon.log")).expect("daemon.log");
        let mut command = Command::new(env!("CARGO_BIN_EXE_factory-daemon"));
        scrub(&mut command, &self.herdr.session)
            .arg("--root")
            .arg(&self.root)
            .arg("run")
            .env("FACTORY_BIN", &self.factory_bin)
            .env("FACTORY_HERDR_BIN", &self.herdr.bin)
            .env("FACTORY_RENEWALS_DISCOVERY", "0")
            // No usage source, whatever herdr plugins this machine has.
            .env("FACTORY_HERDR_USAGE_PLUGIN", "none")
            // Without the stack cargo gives every child, as a hand-started daemon runs.
            .env_remove("RUST_MIN_STACK")
            .stdout(Stdio::from(log.try_clone().expect("dup log fd")))
            .stderr(Stdio::from(log));
        if let Some(directory) = &self.github_path {
            command.env("PATH", format!("{}:{}", directory.display(), std::env::var("PATH").unwrap_or_default()));
        }
        let child = command.spawn().expect("spawn factory-daemon");
        self.child = Some(child);
        self.wait_for_http();
        self.assert_own_herdr();
    }

    /// Fail closed before a task can open a pane: the daemon's herdr runtime
    /// has to be talking to the rig's own session. Its diagnostic is `herdr
    /// status --json` run in the daemon's own environment, so an inherited
    /// `HERDR_SOCKET_PATH` -- which wins over `HERDR_SESSION` -- shows here.
    /// It shows in `endpoint`: herdr names the session after `HERDR_SESSION`
    /// even when the socket it reaches belongs to another one, so the
    /// session alone would pass.
    fn assert_own_herdr(&self) {
        let url = format!("{}/api/agent-runtime", self.base_url());
        let runtimes = expect_ok(&url, &get(&url))["runtimes"].clone();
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

    /// Send SIGTERM without a `libc`/`nix` dependency -- `kill(1)` already
    /// does exactly this, and it is on every machine that can run this test.
    fn sigterm(&mut self) {
        let Some(child) = &mut self.child else {
            panic!("daemon is not running");
        };
        let pid = child.id().to_string();
        let status = Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .expect("run kill(1)");
        assert!(status.success(), "kill -TERM {pid} failed: {status}");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match child.try_wait().expect("poll child") {
                Some(_) => break,
                None if Instant::now() > deadline => panic!("daemon did not exit after SIGTERM"),
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        self.child = None;
    }

    fn wait_for_http(&self) {
        let url = format!("{}/api/status", self.base_url());
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some((200, _)) = raw_request("GET", &url, None) {
                return;
            }
            if Instant::now() > deadline {
                let log = std::fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default();
                panic!("daemon never answered /api/status; log:\n{log}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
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

/// Where the daemon looks for its callback binary (`factory_bin()` in
/// `main.rs`): a sibling of its own executable, which is where cargo puts
/// every workspace binary. Never built here -- only ever found.
fn find_factory_bin() -> Option<PathBuf> {
    let daemon = PathBuf::from(env!("CARGO_BIN_EXE_factory-daemon"));
    let sibling = daemon.parent()?.join("factory");
    sibling.is_file().then_some(sibling)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind an ephemeral port")
        .local_addr()
        .expect("read local_addr")
        .port()
}

// ------------------------------------------------------------- http helpers
//
// A hand-rolled HTTP/1.1 client rather than a crate: this test's only need
// for one was GET/POST with a small JSON body, and pulling in a real client
// for that outweighs the dozen lines below. `Connection: close` is the
// whole trick -- the daemon closes its end once the response is fully
// written, so reading the socket to EOF *is* reading the whole response,
// with no need to parse `Content-Length` or chunked framing at all.

/// One request, or `None` for any connection/IO failure -- used by
/// `wait_for_http`, which needs to retry a daemon that is not listening
/// yet, not panic the first time it is not.
fn raw_request(method: &str, url: &str, body: Option<&Value>) -> Option<(u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let payload = body.map(|value| serde_json::to_vec(value).expect("serialize request body"));

    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n");
    if let Some(payload) = &payload {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    request.push_str("\r\n");

    let mut stream = std::net::TcpStream::connect(authority).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(10))).ok()?;
    stream.write_all(request.as_bytes()).ok()?;
    if let Some(payload) = &payload {
        stream.write_all(payload).ok()?;
    }

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).ok()?;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, response_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status: u16 = head.lines().next()?.split_whitespace().nth(1)?.parse().ok()?;
    Some((status, response_body.to_string()))
}

fn get(url: &str) -> Value {
    let (status, body) = raw_request("GET", url, None).unwrap_or_else(|| panic!("GET {url}: no response"));
    if status != 200 {
        panic!("GET {url} -> HTTP {status}: {body}");
    }
    serde_json::from_str(&body).unwrap_or_else(|e| panic!("GET {url} json ({e}): {body}"))
}

fn expect_ok(url: &str, value: &Value) -> Value {
    if value["status"] != "ok" {
        panic!("{url} refused: {value}");
    }
    value["data"].clone()
}

fn post(url: &str, body: &Value) -> Value {
    let (status, text) =
        raw_request("POST", url, Some(body)).unwrap_or_else(|| panic!("POST {url}: no response"));
    if status != 200 {
        panic!("POST {url} -> HTTP {status}: {text}");
    }
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("POST {url} json ({e}): {text}"))
}

fn wait_for<F>(what: &str, timeout: Duration, mut poll: F) -> Value
where
    F: FnMut() -> Option<Value>,
{
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = poll() {
            return value;
        }
        if Instant::now() > deadline {
            panic!("timed out after {timeout:?} waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn run_status(base: &str, run_id: &str) -> Value {
    expect_ok(
        &format!("{base}/api/workflow-runs/{run_id}"),
        &get(&format!("{base}/api/workflow-runs/{run_id}")),
    )["run"]
        .clone()
}

fn tasks(base: &str) -> Vec<Value> {
    expect_ok(&format!("{base}/api/tasks"), &get(&format!("{base}/api/tasks")))["tasks"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

// ----------------------------------------------------------------- fixture

fn task_node(id: &str, instructions: &str) -> Value {
    json!({
        "id": id,
        "task": {
            "title": id,
            "instructions": instructions,
            "agent": "shell",
            "worktree": false,
        },
    })
}

fn edge(id: &str, from: &str, to: &str) -> Value {
    json!({ "id": id, "from": from, "to": to })
}

/// A fresh instance: `init`, an HTTP bind on a free port, and a git-backed
/// `demo` scope whose default agent is the `shell` harness -- everything
/// `factory task report` and `git` might want, so the daemon under test
/// behaves exactly as a real one would.
fn provision() -> Daemon {
    let herdr_bin = find_on_path("herdr").expect("checked by the caller");
    let factory_bin = find_factory_bin().expect("checked by the caller");

    // The process id alone would collide: the default test harness runs every
    // `#[test]` in this binary as a thread of one process, and more than one
    // of them now calls `provision()`. The uuid is what keeps two concurrent
    // instances from fighting over the same root.
    let root = std::env::temp_dir().join(format!("f45e2e-{}-{}", std::process::id(), uuid::Uuid::new_v4()));
    if root.exists() {
        std::fs::remove_dir_all(&root).expect("clear a leftover root from a previous run");
    }
    std::fs::create_dir_all(&root).expect("create temp root");

    let herdr = Herdr::start(herdr_bin);
    let init = scrub(&mut Command::new(env!("CARGO_BIN_EXE_factory-daemon")), &herdr.session)
        .arg("--root")
        .arg(&root)
        .arg("init")
        .arg("--name")
        .arg("demo")
        .output()
        .expect("run factory-daemon init");
    assert!(
        init.status.success(),
        "factory-daemon init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let git_init = Command::new("git")
        .arg("init")
        .arg("--quiet")
        .arg(&root)
        .status()
        .expect("run git init");
    assert!(git_init.success(), "git init failed in {}", root.display());

    let port = free_port();
    let config_path = root.join(".factory/config.yaml");
    let text = std::fs::read_to_string(&config_path).expect("read generated config.yaml");
    let mut doc: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&text).expect("parse generated config.yaml");

    let mut http = serde_yaml_ng::Mapping::new();
    http.insert("kind".into(), "http".into());
    http.insert("bind".into(), format!("127.0.0.1:{port}").into());
    let interfaces = doc["daemon"]["interfaces"]
        .as_sequence_mut()
        .expect("daemon.interfaces is a list");
    // `factory-daemon init` already wrote a default `http` entry with no
    // `bind` of its own, which falls back to a fixed default port -- drop it
    // rather than leave it running alongside ours, or two instances
    // provisioned for two tests in the same process (this file now has more
    // than one) collide on that fixed port even though each picked its own
    // free one for the interface it actually talks to.
    interfaces.retain(|i| i["kind"].as_str() != Some("http"));
    interfaces.push(serde_yaml_ng::Value::Mapping(http));

    let mut agent = serde_yaml_ng::Mapping::new();
    agent.insert("harness".into(), "shell".into());
    agent.insert("lifetime".into(), "task".into());
    doc["scope"]["agent"] = serde_yaml_ng::Value::Mapping(agent);

    std::fs::write(&config_path, serde_yaml_ng::to_string(&doc).expect("serialize config.yaml"))
        .expect("write config.yaml");

    let mut daemon = Daemon {
        child: None,
        root,
        port,
        factory_bin,
        herdr,
        github_path: None,
    };
    daemon.spawn();
    // The browser loads the roster immediately. Exercise the real axum
    // request stack too, not only workflow endpoints on a test thread.
    expect_ok(&format!("{}/api/agents", daemon.base_url()),
        &get(&format!("{}/api/agents", daemon.base_url())));
    daemon
}

// -------------------------------------------------------------- the test

/// Opt in with an existing Factory rootfs/image and a connected OpenShell
/// gateway. No profiles, providers, credentials or global settings are changed.
#[test]
fn openshell_observations_are_real_enforcement_evidence_and_survive_vm_cleanup() {
    let Some(image) = std::env::var_os("FACTORY_QA_OPENSHELL_IMAGE") else {
        eprintln!("skipping OpenShell acceptance: set FACTORY_QA_OPENSHELL_IMAGE to an existing Factory image");
        return;
    };
    if missing_prerequisites() { return; }
    let openshell = find_on_path("openshell").expect("OpenShell CLI required by the opted-in test");
    let mut daemon = provision(); daemon.sigterm();
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["scope"]["agent"] = serde_yaml_ng::to_value(json!({
        "name": "shell", "harness": "shell", "lifetime": "task", "sandbox": "openshell",
        "openshell": {"cli": openshell, "image": image.to_string_lossy(), "providers": [], "upload": "none", "policy": {
            "filesystem_policy": {"include_workdir": true,
                "read_only": ["/usr", "/lib", "/bin", "/sbin", "/etc", "/opt", "/proc", "/sys", "/var", "/dev/urandom", "/dev/random"],
                "read_write": ["/sandbox", "/tmp", "/dev/null", "/dev/zero", "/dev/tty", "/dev/pts", "/dev/shm"]},
            "network_policies": {"qa_callback": {"endpoints": [{"host": "host.openshell.internal", "port": daemon.port}], "binaries": [{"path": "/usr/bin/curl"}]}}
        }}
    })).unwrap();
    config["scope"]["dependencies"] = serde_yaml_ng::to_value(json!({"services": [
        {"name": "callback", "transport": "network", "endpoints": [format!("host.openshell.internal:{}", daemon.port)]},
        {"name": "files", "transport": "file", "path": "/tmp"}
    ]})).unwrap();
    let instance = config["instance"]["id"].as_str().unwrap().to_string();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap(); daemon.spawn();
    let base = daemon.base_url(); let url = format!("{base}/api/tasks");
    let task = expect_ok(&url, &post(&url, &json!({"estimate_seconds": 600, "title": "Observed services acceptance", "scope": "demo", "agent": "shell", "worktree": false,
        "instructions": format!("curl --noproxy '*' --max-time 10 -sS http://host.openshell.internal:{}/api/status >/dev/null || true; curl --noproxy '*' --max-time 10 -sS http://host.openshell.internal:1 >/dev/null || true; printf observations-done", daemon.port)})))["task"].clone();
    let id = task["id"].as_str().unwrap(); let start = format!("{base}/api/tasks/{id}/run");
    expect_ok(&start, &post(&start, &json!({})));
    let runs_url = format!("{base}/api/tasks/{id}/runs");
    let history = wait_for("OpenShell provisioning to release the queued run", Duration::from_secs(180), || {
        let history = expect_ok(&runs_url, &get(&runs_url));
        history["runs"].as_array().filter(|runs| !runs.is_empty()).map(|_| history.clone())
    });
    let run = history["runs"][0]["id"].as_str().unwrap().to_string();
    struct SandboxGuard { cli: PathBuf, sandbox: String, instance: String, run: String }
    impl Drop for SandboxGuard {
        fn drop(&mut self) {
            let get = Command::new(&self.cli).args(["sandbox", "get", &self.sandbox, "-o", "json"]).output();
            if let Ok(output) = get {
                if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) {
                    if value["labels"]["factory.instance"] == self.instance && value["labels"]["factory.run"] == self.run {
                        let _ = Command::new(&self.cli).args(["sandbox", "delete", &self.sandbox]).stdout(Stdio::null()).stderr(Stdio::null()).status();
                    }
                }
            }
        }
    }
    let guard = SandboxGuard { cli: openshell, sandbox: format!("factory-{}", &run[..8]), instance, run: run.clone() };
    wait_for("the real OpenShell shell report", Duration::from_secs(180), || tasks(&base).into_iter()
        .find(|task| task["id"] == id && matches!(task["status"].as_str(), Some("done") | Some("blocked") | Some("failed"))));
    let current = tasks(&base).into_iter().find(|task| task["id"] == id).unwrap();
    assert_eq!(current["status"], "done", "{current}");
    let deps_url = format!("{base}/api/dependencies?scope=demo");
    let evidence_started = Instant::now();
    let report = wait_for("preserved native allow and deny observations", Duration::from_secs(30), || {
        let report = expect_ok(&deps_url, &get(&deps_url))["report"].clone();
        let captures = report["service_evidence"]["captures"].as_array()?;
        let accesses: Vec<_> = captures.iter().flat_map(|capture| capture["accesses"].as_array().into_iter().flatten()).collect();
        if evidence_started.elapsed() > Duration::from_secs(28) {
            let entries_url = format!("{base}/api/tasks/{id}/entries");
            let entries = expect_ok(&entries_url, &get(&entries_url));
            let messages: Vec<_> = entries["entries"].as_array().unwrap().iter().filter(|entry| entry["kind"] == "done").map(|entry| &entry["message"]).collect();
            panic!("Missing native observations: {report}; shell outcome: {messages:?}");
        }
        (accesses.iter().any(|row| row["target"] == format!("host.openshell.internal:{}", daemon.port) && row["disposition"] == "allowed" && row["process"].as_str().is_some_and(|process| process.contains("curl")))
            && accesses.iter().any(|row| row["target"].as_str().is_some_and(|target| target.ends_with(":1")) && row["disposition"] == "denied" && row["process"].as_str().is_some_and(|process| process.contains("curl")))).then_some(report)
    });
    assert_eq!(report["services"][1]["transport"], "file");
    assert!(report["service_evidence"]["captures"].as_array().unwrap().iter().all(|capture| capture["partial"] == true));
    wait_for("only this run sandbox to be deleted", Duration::from_secs(30), || {
        let output = Command::new(&guard.cli).args(["sandbox", "get", &guard.sandbox, "-o", "json"]).output().unwrap();
        (!output.status.success()).then_some(json!(true))
    });
    let preserved = expect_ok(&deps_url, &get(&deps_url))["report"].clone();
    assert!(!preserved["service_evidence"]["captures"].as_array().unwrap().is_empty());
    daemon.sigterm(); daemon.spawn();
    let restarted = expect_ok(&deps_url, &get(&deps_url))["report"].clone();
    assert_eq!(restarted["service_evidence"], preserved["service_evidence"]);
    let cli = Command::new(&daemon.factory_bin).arg("--root").arg(&daemon.root).arg("--url").arg(&base)
        .args(["--json", "dependencies", "demo"]).env_remove("FACTORY_TOKEN").env_remove("FACTORY_TASK_TOKEN").env_remove("FACTORY_RUN_TOKEN").output().unwrap();
    assert!(cli.status.success(), "{}", String::from_utf8_lossy(&cli.stderr));
    let cli_json: Value = serde_json::from_slice(&cli.stdout).unwrap();
    assert_eq!(cli_json["report"]["service_evidence"], restarted["service_evidence"]);
}

#[test]
fn task_inventory_links_follow_real_shell_completion_and_restart() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    daemon.sigterm();
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["quality"] = serde_yaml_ng::to_value(json!(["inventory"])).unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    std::fs::create_dir_all(daemon.root.join(".factory/policies")).unwrap();
    std::fs::write(daemon.root.join(".factory/policies/house.yaml"), serde_yaml_ng::to_string(&json!({
        "framework": "house", "title": "Inventory acceptance", "kind": "best-practice",
        "controls": [{"id": "missing", "title": "Missing authored evidence", "evidence": [{"check": "knowledge"}]}]
    })).unwrap()).unwrap();
    std::fs::create_dir_all(daemon.root.join(".factory/quality")).unwrap();
    std::fs::write(daemon.root.join(".factory/quality/inventory.yaml"),
        "attributes:\n  - id: reliability\n    importance: M\n    difficulty: L\n    scenarios:\n      - {id: someday}\n").unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let policy_url = format!("{base}/api/policy?scope=demo");
    let quality_url = format!("{base}/api/quality?scope=demo");
    let links = || {
        let policy = expect_ok(&policy_url, &get(&policy_url));
        let quality = expect_ok(&quality_url, &get(&quality_url));
        (policy["report"]["rows"][0]["open_tasks"]["house/missing"].clone(),
         quality["report"]["scopes"][0]["open_tasks"]["reliability/someday"].clone())
    };
    assert_eq!(links(), (Value::Null, Value::Null));
    let task_url = format!("{base}/api/tasks");
    let created = expect_ok(&task_url, &post(&task_url, &json!({
        "estimate_seconds": 600, "title": "Inventory shell acceptance", "instructions": "printf inventory-acceptance",
        "scope": "demo", "agent": "shell", "worktree": false,
        "labels": {"policy": "house/missing", "quality": "demo/reliability/someday"}
    })));
    let id = created["task"]["id"].as_str().unwrap().to_string();
    assert_eq!(links(), (json!(id), json!(id)));
    daemon.sigterm(); daemon.spawn();
    assert_eq!(links(), (json!(id), json!(id)), "pending standing intent survives restart");
    let start = format!("{base}/api/tasks/{id}/run");
    expect_ok(&start, &post(&start, &json!({})));
    wait_for("the inventory task's actual shell report", Duration::from_secs(30), || {
        tasks(&base).into_iter().find(|task| task["id"] == id && task["status"] == "done")
    });
    assert_eq!(links(), (Value::Null, Value::Null), "closed work stops being a remediation link on the next read");
    daemon.sigterm(); daemon.spawn();
    assert_eq!(links(), (Value::Null, Value::Null), "closed state is not a transient cache");
}

#[test]
fn important_dates_are_live_metadata_warnings_not_a_scheduler_gate() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    let base = daemon.base_url(); let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["renewals"] = serde_yaml_ng::to_value(json!([{ "name": "subscription", "kind": "subscription", "expires": "2020-01-01", "affects": ["demo/shell"], "renew": "renew with the owner" }])).unwrap();
    let alerts = daemon.root.join("expiry-alerts.json");
    config["renewals_notify"] = serde_yaml_ng::to_value(json!({"command": format!("cat >> '{}'", alerts.display()), "timeout": "2s"})).unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.sigterm(); daemon.spawn();
    let report = || expect_ok(&format!("{base}/api/important-dates"), &get(&format!("{base}/api/important-dates")))["report"].clone();
    let first = report(); assert_eq!(first["overdue"], 1); assert_eq!(first["entries"][0]["milestone"], "expired");
    let identity = first["entries"][0]["observation"]["id"].clone();
    for _ in 0..3 { let r = report(); assert_eq!(r["entries"].as_array().unwrap().len(), 1); assert_eq!(r["entries"][0]["observation"]["id"], identity); }
    wait_for("one overdue push receipt", Duration::from_secs(10), || std::fs::read(&alerts).ok().filter(|bytes| !bytes.is_empty()).map(|_| json!(true)));
    let receipt = std::fs::read(&alerts).unwrap();
    let cli = Command::new(&daemon.factory_bin).arg("--root").arg(&daemon.root).arg("--url").arg(&base).args(["--json", "dates", "--scope", "demo"]).env_remove("FACTORY_TOKEN").env_remove("FACTORY_TASK_TOKEN").env_remove("FACTORY_RUN_TOKEN").output().unwrap();
    assert!(cli.status.success(), "{}", String::from_utf8_lossy(&cli.stderr));
    let cli: Value = serde_json::from_slice(&cli.stdout).unwrap(); assert_eq!(cli["report"]["overdue"], 1);
    let created = expect_ok(&format!("{base}/api/tasks"), &post(&format!("{base}/api/tasks"), &json!({"estimate_seconds": 600, "title": "scheduled audit", "instructions": "true", "scope": "demo", "agent": "shell", "schedule": {"every": {"seconds": 90 * 86400}}})));
    let task = created["task"].clone();
    let r = report(); assert_eq!(r["entries"][0]["scheduled_risks"][0]["task"], task["id"]);
    assert_eq!(r["entries"][0]["scheduled_risks"][0]["next_run_at"], task["next_run_at"]);
    // Expiry information is a warning. It never pauses/cancels the standing
    // task or touches its authoritative due time.
    let stored = tasks(&base).into_iter().find(|stored| stored["id"] == task["id"]).unwrap();
    assert_eq!(stored["next_run_at"], task["next_run_at"]); assert_eq!(stored["status"], "pending");
    assert_ne!(stored["schedule_paused"], true);
    config["renewals"][0]["expires"] = "2090-01-01".into();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    let renewed = report(); assert_eq!(renewed["overdue"], 0); assert!(renewed["entries"][0]["milestone"].is_null());
    assert_eq!(renewed["entries"][0]["observation"]["id"], identity);
    daemon.sigterm(); daemon.spawn();
    assert_eq!(report()["overdue"], 0); assert_eq!(std::fs::read(&alerts).unwrap(), receipt);
    config["renewals"][0]["expires"] = "2020-01-01".into();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.sigterm(); daemon.spawn(); assert_eq!(report()["overdue"], 1);
    assert_eq!(std::fs::read(&alerts).unwrap(), receipt, "returning to the same expired date after restart does not duplicate a push");
    for asset in ["js/dates.js", "js/dates-model.js"] { assert_eq!(raw_request("GET", &format!("{base}/ui/{asset}"), None).unwrap().0, 200); }
}

/// `#339` end to end, through real shell runs: a run writes the scope's
/// memory with `factory memory`, the next run is handed it (the shell agent
/// as `$FACTORY_MEMORY_FILE`), a write over budget fails with what to drop
/// and changes nothing, a run's skill change waits for the owner on the
/// endpoint the Inbox reads until Accept applies it, and curation archives
/// the skill with a backup that restore brings back, file for file.
#[test]
fn scope_memory_and_skills_round_trip_through_shell_runs_the_inbox_and_curation() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    let base = daemon.base_url();
    let root = daemon.root.clone();
    let path = root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["scope"]["memory"] = serde_yaml_ng::to_value(json!({
        "facts": { "path": "memory/MEMORY.md", "max_chars": 200 },
        "profile": { "path": "memory/USER.md", "max_chars": 120, "shared": "owner" },
    })).unwrap();
    config["scope"]["skills"] = serde_yaml_ng::to_value(json!([{ "path": "skill/", "learn": "propose" }])).unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    std::fs::create_dir_all(root.join("skill/references")).unwrap();
    let skill = "---\nname: conference-radar-tracking\n---\n# steps\n1. Search.\n";
    std::fs::write(root.join("skill/SKILL.md"), skill).unwrap();
    std::fs::write(root.join("skill/references/sources.md"), "- sessionize\n").unwrap();
    daemon.sigterm(); daemon.spawn();

    let task_url = format!("{base}/api/tasks");
    let run_shell = |title: &str, command: &str| -> (String, Value) {
        let created = expect_ok(&task_url, &post(&task_url, &json!({
            "estimate_seconds": 600, "title": title, "instructions": command, "scope": "demo", "agent": "shell", "worktree": false,
        })));
        let id = created["task"]["id"].as_str().unwrap().to_string();
        let start = format!("{base}/api/tasks/{id}/run");
        expect_ok(&start, &post(&start, &json!({})));
        let task = wait_for(title, Duration::from_secs(60), || {
            tasks(&base).into_iter().find(|t| t["id"] == id && matches!(t["status"].as_str(), Some("done") | Some("blocked") | Some("failed")))
        });
        (id, task)
    };
    // What the command printed: the shell agent reports its stdout with the
    // result (`--result-file`), unwrapped, unlike the pane's screen.
    let output = |id: &str| {
        let url = format!("{base}/api/tasks/{id}/runs");
        let runs = expect_ok(&url, &get(&url))["runs"].clone();
        runs[0]["result"].as_str().unwrap_or_default().to_string()
    };
    let entries = |id: &str| {
        let url = format!("{base}/api/tasks/{id}/entries");
        expect_ok(&url, &get(&url))["entries"].as_array().cloned().unwrap_or_default()
    };

    // A run remembers two things: one for the scope, one for the owner.
    let (first, task) = run_shell(
        "remember",
        r#""$FACTORY_BIN" memory add "Ingo was accepted at DevLand 2027." && "$FACTORY_BIN" memory add --profile "Prefers to be asked in German.""#,
    );
    assert_eq!(task["status"], "done", "{task} {}", output(&first));
    assert_eq!(std::fs::read_to_string(root.join("memory/MEMORY.md")).unwrap(), "Ingo was accepted at DevLand 2027.\n");
    assert_eq!(std::fs::read_to_string(root.join("memory/USER.md")).unwrap(), "Prefers to be asked in German.\n");
    let journal = entries(&first);
    assert!(journal.iter().any(|e| e["kind"] == "memory" && e["message"].as_str().unwrap().starts_with("added [1] to the facts")), "{journal:?}");

    // The next run is handed both, and the skill.
    let (second, task) = run_shell("recall", r#"cat "$FACTORY_MEMORY_FILE""#);
    assert_eq!(task["status"], "done", "{task}");
    let handed = output(&second);
    for expected in ["Ingo was accepted at DevLand 2027.", "Prefers to be asked in German.", "\"name\": \"conference-radar-tracking\"", "\"learn\": \"propose\""] {
        assert!(handed.contains(expected), "{expected:?} not in {handed}");
    }
    assert!(entries(&second).iter().any(|e| e["kind"] == "memory" && e["message"].as_str().unwrap().starts_with("handed this scope's memory")));

    // Over budget: the run fails with what to drop, and nothing changes.
    let (third, task) = run_shell("overflow", r#""$FACTORY_BIN" memory add "$(printf '%0180d' 0)" 2>&1"#);
    assert_ne!(task["status"], "done", "{task}");
    let refusal = output(&third);
    assert!(refusal.contains("over budget, so nothing was written"), "{refusal}");
    assert!(refusal.contains("[1] 34 chars: Ingo was accepted at DevLand 2027."), "{refusal}");
    assert_eq!(std::fs::read_to_string(root.join("memory/MEMORY.md")).unwrap(), "Ingo was accepted at DevLand 2027.\n");

    // A better procedure waits for the owner, then Accept applies it.
    let (fourth, task) = run_shell(
        "improve",
        r#"d=$(mktemp -d "${TMPDIR:-/tmp}/skill-XXXXXX") && printf '%s\n' '---' 'name: conference-radar-tracking' '---' '# steps' '1. Try the JSON API first.' '2. Search.' > "$d/SKILL.md" && "$FACTORY_BIN" skill submit conference-radar-tracking --from "$d" --summary "the JSON API answers before the page renders""#,
    );
    assert_eq!(task["status"], "done", "{task} {}", output(&fourth));
    assert_eq!(std::fs::read_to_string(root.join("skill/SKILL.md")).unwrap(), skill, "nothing changes until the owner accepts");
    let open = format!("{base}/api/skills/proposals?state=open");
    let proposals = expect_ok(&open, &get(&open))["proposals"].as_array().cloned().unwrap();
    assert_eq!(proposals.len(), 1, "{proposals:?}");
    assert!(proposals[0]["diff"].as_str().unwrap().contains("+1. Try the JSON API first."), "{}", proposals[0]["diff"]);
    let id = proposals[0]["id"].as_str().unwrap();
    let accept = format!("{base}/api/skills/proposals/{id}/accept");
    let accepted = expect_ok(&accept, &post(&accept, &json!({})));
    assert_eq!(accepted["proposal"]["state"], "accepted");
    let better = "---\nname: conference-radar-tracking\n---\n# steps\n1. Try the JSON API first.\n2. Search.\n";
    assert_eq!(std::fs::read_to_string(root.join("skill/SKILL.md")).unwrap(), better);
    assert!(expect_ok(&open, &get(&open))["proposals"].as_array().unwrap().is_empty(), "gone from the Inbox");
    assert!(entries(&fourth).iter().any(|e| e["kind"] == "skill" && e["message"].as_str().unwrap().starts_with("the owner accepted")));

    // Curation: archived with a backup, out of the scope; restore puts it back.
    let curate = format!("{base}/api/skills/curate");
    let report = expect_ok(&curate, &post(&curate, &json!({ "unused_weeks": 0 })))["report"].clone();
    let archive = report["unused"][0]["archive"].as_str().unwrap_or_else(|| panic!("{report}")).to_string();
    assert!(!root.join("skill").exists());
    let kept = root.join(".factory/skills/archive").join(&archive);
    assert!(kept.join("manifest.json").is_file() && kept.join("skill.tar.zst").is_file());
    let restore = format!("{base}/api/skills/restore");
    let restored = expect_ok(&restore, &post(&restore, &json!({ "name": "conference-radar-tracking" })));
    assert_eq!(restored["archive"]["id"], archive.as_str());
    assert_eq!(std::fs::read_to_string(root.join("skill/SKILL.md")).unwrap(), better);
    assert_eq!(std::fs::read_to_string(root.join("skill/references/sources.md")).unwrap(), "- sessionize\n");
    for asset in ["js/skills-model.js"] { assert_eq!(raw_request("GET", &format!("{base}/ui/{asset}"), None).unwrap().0, 200); }
}

#[test]
fn approved_github_mirror_uses_the_real_cli_api_and_persistent_receipts_without_live_outbound_writes() {
    if missing_prerequisites() { return; }
    use std::os::unix::fs::PermissionsExt;
    let mut daemon = provision(); daemon.sigterm();
    let config_path = daemon.root.join(".factory/config.yaml");
    let mut scope: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    scope["scope"]["environments"] = serde_yaml_ng::from_str("- name: mirror-test\n  tier: staging\n  checks: [{ kind: command, command: 'true' }]\n  github_deployments: { repository: fixture-owner/fixture-repo }\n").unwrap();
    std::fs::write(&config_path, serde_yaml_ng::to_string(&scope).unwrap()).unwrap();
    let fixture = daemon.root.join("fake-github"); std::fs::create_dir(&fixture).unwrap();
    let gh = fixture.join("gh");
    std::fs::write(&gh, format!(r#"#!/bin/sh
set -eu
data='{}'
printf '%s\n' "$*" >> "$data/calls"
case "$2" in
  *'/statuses?'*) if test -f "$data/status.json"; then printf '['; cat "$data/status.json"; printf ']'; else printf '[]'; fi ;;
  *'/statuses') cat > "$data/status-input.json"
    if test -f "$data/fail-status"; then printf 'credential-error-sentinel-not-for-publication' >&2; exit 1; fi
    cp "$data/expected-status.json" "$data/status.json"; cat "$data/status.json" ;;
  *'/deployments?'*) if test -f "$data/deployment.json"; then printf '['; cat "$data/deployment.json"; printf ']'; else printf '[]'; fi ;;
  *'/deployments') cat > "$data/deployment-input.json"; cp "$data/expected-deployment.json" "$data/deployment.json"; cat "$data/deployment.json" ;;
  *) exit 3 ;;
esac
"#, fixture.display())).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    daemon.github_path = Some(fixture.clone()); daemon.spawn();
    let factory_bin = daemon.factory_bin.clone();
    let instance_root = daemon.root.clone();
    let instance_url = daemon.base_url();
    let cli = |args: &[&str]| Command::new(&factory_bin).arg("--root").arg(&instance_root).arg("--url").arg(&instance_url).arg("--json").args(args).env_remove("FACTORY_TOKEN").env_remove("FACTORY_TASK_TOKEN").env_remove("FACTORY_RUN_TOKEN").env_remove("FACTORY_URL").env_remove("FACTORY_SOCKET").output().unwrap();
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let submitted_sha = sha.to_uppercase();
    let output = cli(&["deploy", "start", "--env", "mirror-test", "--commit", &submitted_sha, "--via", "private-origin-sentinel"]);
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let deployment: Value = serde_json::from_slice(&output.stdout).unwrap(); let id = deployment["deployment"]["id"].as_str().unwrap().to_owned();
    let plan_url = format!("{}/api/deployments/{id}/mirror-plan", daemon.base_url());
    let plan = expect_ok(&plan_url, &get(&plan_url))["plan"].clone();
    assert_eq!(plan["commit"], sha, "GitHub's lowercase object id is canonical in the approved plan");
    let publish_url = format!("{}/api/deployments/{id}/publish", daemon.base_url());
    let inspected = cli(&["deploy", "mirror-plan", &id]);
    assert!(inspected.status.success()); assert_eq!(serde_json::from_slice::<Value>(&inspected.stdout).unwrap()["plan"], plan);
    assert!(!fixture.join("calls").exists());
    let (status, _) = raw_request("POST", &publish_url, Some(&json!({"approval": "unapproved"}))).unwrap();
    assert_ne!(status, 200);
    assert!(!fixture.join("calls").exists());
    std::fs::write(fixture.join("expected-deployment.json"), json!({"id": 71, "sha": sha, "task": "factory:mirror", "environment": "mirror-test",
        "production_environment": false, "transient_environment": false,
        "payload": {"factory_deployment": id, "scope": "demo"}}).to_string()).unwrap();
    let set_status = |plan: &Value, number: u64| std::fs::write(fixture.join("expected-status.json"),
        json!({"id": number, "state": plan["state"], "description": format!("Factory mirror {}", plan["approval"].as_str().unwrap())}).to_string()).unwrap();
    set_status(&plan, 81);
    std::fs::write(fixture.join("fail-status"), "1").unwrap();
    let failed = cli(&["deploy", "publish", &id, "--approval", plan["approval"].as_str().unwrap()]);
    assert!(!failed.status.success());
    let failed: Value = serde_json::from_slice(&failed.stdout).unwrap(); assert_eq!(failed["receipt"]["phase"], "failed");
    assert!(!failed.to_string().contains("credential-error-sentinel"));
    daemon.sigterm(); daemon.spawn();
    std::fs::remove_file(fixture.join("fail-status")).unwrap();
    let resumed = cli(&["deploy", "publish", &id, "--approval", plan["approval"].as_str().unwrap()]);
    assert!(resumed.status.success(), "{}", String::from_utf8_lossy(&resumed.stderr));
    let resumed: Value = serde_json::from_slice(&resumed.stdout).unwrap(); assert_eq!(resumed["receipt"]["phase"], "published");
    let finish_url = format!("{}/api/deployments/{id}/finish", daemon.base_url());
    expect_ok(&finish_url, &post(&finish_url, &json!({"status": "succeeded"})));
    let updated = expect_ok(&plan_url, &get(&plan_url))["plan"].clone();
    assert_eq!(updated["verified"], true); assert_ne!(updated["approval"], plan["approval"]);
    let (status, _) = raw_request("POST", &publish_url, Some(&json!({"approval": plan["approval"]}))).unwrap();
    assert_ne!(status, 200);
    set_status(&updated, 82);
    let published = expect_ok(&publish_url, &post(&publish_url, &json!({"approval": updated["approval"]})))["receipt"].clone();
    assert_eq!(published["phase"], "published"); assert_eq!(published["remote_id"], 71); assert_eq!(published["status_id"], 82);
    daemon.sigterm(); daemon.spawn();
    let calls = std::fs::read_to_string(fixture.join("calls")).unwrap();
    assert_eq!(calls.lines().filter(|line| line.contains("/deployments --method POST")).count(), 1);
    assert_eq!(expect_ok(&publish_url, &post(&publish_url, &json!({"approval": updated["approval"]})))["receipt"], published);
    assert_eq!(std::fs::read_to_string(fixture.join("calls")).unwrap(), calls, "persisted successful retries do not issue another write");
    let report_url = format!("{}/api/environments?scope=demo", daemon.base_url());
    let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    assert_eq!(report["deployment_mirrors"][&id]["receipt"], published);
    assert_eq!(report["deployments"].as_array().unwrap().len(), 1); assert_eq!(report["deployments"][0]["status"], "succeeded");
    assert!(tasks(&daemon.base_url()).is_empty(), "publishing metadata never manufactures a release task or another deployment");
    let posted: Value = serde_json::from_slice(&std::fs::read(fixture.join("deployment-input.json")).unwrap()).unwrap();
    assert_eq!(posted["auto_merge"], false); assert_eq!(posted["required_contexts"], json!([]));
    assert!(!posted.to_string().contains("private-origin-sentinel"));
    let status: Value = serde_json::from_slice(&std::fs::read(fixture.join("status-input.json")).unwrap()).unwrap(); assert_eq!(status["auto_inactive"], false);
}

#[test]
fn offline_recovery_receipts_import_without_fake_runs_and_survive_outbox_removal_and_restart() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    let other = daemon.root.join("projects/other/.factory");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("config.yaml"), "version: 1\nscope:\n  id: other-scope\n  name: other\n").unwrap();
    daemon.sigterm();
    let cli = |args: &[&str]| {
        let output = Command::new(&daemon.factory_bin).arg("--root").arg(&daemon.root)
            .env("FACTORY_URL", "http://127.0.0.1:1").args(["recovery-journal"]).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    let started = |scope: &str, command: &str| cli(&["start", "--scope", scope, "--env", "offline-test",
        "--source", "test-shell", "--actor", "operator", "--reason", "record while daemon is down", "--command", command]);
    let failed = started("demo", "false");
    let actual_exit = Command::new("sh").args(["-c", "false"]).status().unwrap().code().unwrap().to_string();
    assert!(raw_request("GET", &format!("{}/api/status", daemon.base_url()), None).is_none());
    cli(&["finish", &failed, "--exit-code", &actual_exit, "--local-http", "false", "--detail", "actual false command and unavailable HTTP"]);
    let pending = started("demo", "awaiting a result; no runtime outcome inferred");
    let foreign = started("other", "true");
    let actual_exit = Command::new("sh").args(["-c", "true"]).status().unwrap().code().unwrap().to_string();
    cli(&["finish", &foreign, "--exit-code", &actual_exit]);
    daemon.spawn();
    // Prove startup imports without requiring an Operations page request.
    wait_for("offline recovery history is persisted at startup", Duration::from_secs(5), || {
        let db = rusqlite::Connection::open_with_flags(daemon.root.join(".factory/factory.sqlite"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        let count: i64 = db.query_row("SELECT COUNT(*) FROM recovery_journal", [], |row| row.get(0)).ok()?;
        (count == 5).then_some(json!(true))
    });
    std::fs::rename(daemon.root.join(".factory/recovery-outbox"), daemon.root.join(".factory/recovery-outbox-archived")).unwrap();
    let report_url = format!("{}/api/environments", daemon.base_url());
    let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    let actions = report["recovery_journal"]["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 3);
    let action = actions.iter().find(|action| action["id"] == failed).unwrap();
    assert_eq!(action["finish"]["exit_code"], 1);
    assert_eq!(action["finish"]["local_http"], false);
    assert!(action["finish"]["network_routes"].is_null(), "an unperformed network probe stays unknown");
    assert!(actions.iter().find(|action| action["id"] == pending).unwrap().get("finish").is_none());
    assert!(report["deployments"].as_array().unwrap().is_empty());
    assert!(tasks(&daemon.base_url()).is_empty(), "offline receipts never create or complete Factory tasks");
    let scoped_url = format!("{report_url}?scope=other");
    let scoped = expect_ok(&scoped_url, &get(&scoped_url))["report"]["recovery_journal"]["actions"].clone();
    assert_eq!(scoped.as_array().unwrap().len(), 1); assert_eq!(scoped[0]["id"], foreign);
    daemon.sigterm(); daemon.spawn();
    assert_eq!(expect_ok(&report_url, &get(&report_url))["report"]["recovery_journal"]["actions"], report["recovery_journal"]["actions"]);
}

#[test]
fn ensure_restarts_a_real_dead_daemon_offline_and_records_a_failed_required_route_without_a_deployment() {
    if missing_prerequisites() { return; }
    use std::os::unix::fs::{symlink, PermissionsExt};
    let mut daemon = provision();
    let assets = daemon.root.join("release-test");
    let env_home = assets.join("envs/qa");
    std::fs::create_dir_all(env_home.join("bin")).unwrap();
    symlink(env!("CARGO_BIN_EXE_factory-daemon"), env_home.join("bin/factory-daemon")).unwrap();
    symlink(&daemon.root, env_home.join("root")).unwrap();
    std::fs::write(env_home.join("RELEASED"), "bind: 127.0.0.1\n").unwrap();
    let conf = assets.join("envs.conf");
    std::fs::write(&conf, format!("qa {} any isolated\n", daemon.port)).unwrap();
    let fake_bin = assets.join("fixtures"); std::fs::create_dir_all(&fake_bin).unwrap();
    let route_log = assets.join("route-attempts");
    let tailscale = fake_bin.join("tailscale");
    // Metadata discovery may read `tailscale status`; only a mutating Serve
    // invocation is a route repair, not every call to the same binary.
    std::fs::write(&tailscale, "#!/bin/sh\nif [ \"${1:-}\" = serve ] && [ \"${2:-}\" != status ]; then printf 'route attempt\\n' >> \"$RECOVERY_TEST_ROUTE_LOG\"; fi\nexit 42\n").unwrap();
    std::fs::set_permissions(&tailscale, std::fs::Permissions::from_mode(0o755)).unwrap();
    let original = daemon.child.as_ref().unwrap().id();
    std::fs::write(env_home.join("daemon.pid"), original.to_string()).unwrap();
    // Clean up only the new process launched by this isolated script fixture.
    struct Installed { pid_file: PathBuf, original: u32 }
    impl Drop for Installed {
        fn drop(&mut self) {
            if let Ok(pid) = std::fs::read_to_string(&self.pid_file).unwrap_or_default().trim().parse::<u32>() {
                if pid != self.original {
                    let _ = Command::new("kill").args(["-TERM", &pid.to_string()]).status();
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
    }
    let _installed = Installed { pid_file: env_home.join("daemon.pid"), original };
    daemon.sigterm();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join(".claude/skills/release/scripts/ensure.sh");
    let run = |record_cli: &Path| scrub(&mut Command::new("bash"), &daemon.herdr.session).arg(&script).arg("qa")
        .env("FACTORY_ENVS", assets.join("envs")).env("FACTORY_ENVS_CONF", &conf)
        .env("FACTORY_RELEASE_ROOT", &daemon.root).env("FACTORY_RELEASE_SCOPE", "demo")
        .env("FACTORY_RECORD_CLI", record_cli).env("FACTORY_BIN", &daemon.factory_bin).env("FACTORY_HERDR_BIN", &daemon.herdr.bin)
        .env("RECOVERY_TEST_ROUTE_LOG", &route_log)
        .env("FACTORY_RENEWALS_DISCOVERY", "0")
        .env("PATH", format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap_or_default()))
        .output().unwrap();
    let refused = run(&assets.join("missing-record-cli"));
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no restart was attempted"));
    assert!(!route_log.exists());
    assert!(raw_request("GET", &format!("{}/api/status", daemon.base_url()), None).is_none());
    let output = run(&daemon.factory_bin);
    assert_eq!(output.status.code(), Some(1), "the intentionally failed route provider must not be called success: {}", String::from_utf8_lossy(&output.stderr));
    daemon.wait_for_http();
    daemon.assert_own_herdr();
    let report_url = format!("{}/api/environments", daemon.base_url());
    let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    let action = &report["recovery_journal"]["actions"][0];
    assert_eq!(action["source"], "ensure.sh"); assert_eq!(action["reason"], "installed daemon was not running");
    assert_eq!(action["finish"]["exit_code"], 1); assert_eq!(action["finish"]["local_http"], true);
    assert_eq!(action["finish"]["network_routes"], false);
    assert!(report["deployments"].as_array().unwrap().is_empty()); assert!(tasks(&daemon.base_url()).is_empty());
    let pid = std::fs::read_to_string(env_home.join("daemon.pid")).unwrap();
    let output = run(&daemon.factory_bin);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(env_home.join("daemon.pid")).unwrap(), pid, "a running daemon is not restarted for route repair");
    let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    assert_eq!(report["recovery_journal"]["actions"].as_array().unwrap().len(), 2);
    assert_eq!(report["recovery_journal"]["actions"][0]["reason"], "verify and repair routes for a running daemon");
    let before = std::fs::read_to_string(&route_log).unwrap();
    let refused = run(&assets.join("missing-record-cli"));
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("no route repair was attempted"));
    assert_eq!(std::fs::read_to_string(&route_log).unwrap(), before, "no unjournaled route mutation on a receipt-write failure");
}

#[test]
fn release_evidence_matches_a_real_build_and_sbom_and_survives_git_changes_and_restart() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(&daemon.root).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&["config", "user.email", "release-evidence@example.invalid"]);
    git(&["config", "user.name", "Release evidence QA"]);
    std::fs::write(daemon.root.join(".gitignore"), "*\n").unwrap();
    git(&["add", "-f", ".gitignore"]);
    git(&["commit", "-q", "-m", "baseline"]);
    git(&["remote", "add", "origin", "https://github.com/owner/repo.git"]);
    let baseline = git(&["rev-parse", "HEAD"]);
    let base = daemon.base_url();
    let releases_url = format!("{base}/api/releases");
    expect_ok(&releases_url, &post(&releases_url, &json!({ "scope": "demo", "commit": baseline })));
    git(&["commit", "-q", "--allow-empty", "-m", "Merge pull request #90 from release", "-m", "Fixes #91\nRefs #92"]);
    let commit = git(&["rev-parse", "HEAD"]);
    let sbom = |sha: &str, phase: &str| json!({ "bomFormat": "CycloneDX", "specVersion": "1.6", "version": 1,
        "metadata": { "lifecycles": [{ "phase": phase }], "component": { "type": "application", "name": "product", "version": "v1",
            "properties": [{ "name": "factory:git-sha", "value": sha }] } }, "components": [] });
    let instructions = format!(
        "set -eu\nprintf 'built release bytes' > product.bin\nprintf '%s' '{}' > build.cdx.json\nprintf '%s' '{}' > wrong.cdx.json\nprintf '%s' '{}' > running.cdx.json\n\
         \"$FACTORY_BIN\" task attach --kind sbom build.cdx.json\n\"$FACTORY_BIN\" task attach --kind sbom wrong.cdx.json\n\"$FACTORY_BIN\" task attach --kind sbom running.cdx.json\n\
         \"$FACTORY_BIN\" task report \"$FACTORY_TASK_ID\" --status done --artifact product.bin --result 'immutable product build'\n",
        sbom(&commit, "build"), sbom(&"a".repeat(40), "build"), sbom(&commit, "operations")
    );
    let task_url = format!("{base}/api/tasks");
    let task = expect_ok(&task_url, &post(&task_url, &json!({ "estimate_seconds": 600, "title": "Build product with provenance", "instructions": instructions,
        "scope": "demo", "agent": "shell", "worktree": false, "category": "release" })))["task"].clone();
    let task_id = task["id"].as_str().unwrap();
    let run_url = format!("{task_url}/{task_id}/run");
    expect_ok(&run_url, &post(&run_url, &json!({})));
    wait_for("shell-agent build reports immutable artifacts", Duration::from_secs(30), || {
        tasks(&base).into_iter().find(|task| task["id"] == task_id && task["status"] == "done")
    });
    let history_url = format!("{task_url}/{task_id}/runs");
    let producing_run = expect_ok(&history_url, &get(&history_url))["runs"][0].clone();
    let run_id = producing_run["id"].as_str().unwrap();
    expect_ok(&releases_url, &post(&releases_url, &json!({ "scope": "demo", "commit": commit, "version": "v1", "build_run": run_id })));
    let detail_url = format!("{releases_url}/detail?scope=demo&commit={commit}");
    let detail = wait_for("completed source-matching build evidence is readable", Duration::from_secs(5), || {
        let detail = expect_ok(&detail_url, &get(&detail_url))["detail"].clone();
        detail["build"].is_object().then_some(detail)
    });
    assert_eq!(detail["changes"]["base"], baseline);
    assert_eq!(detail["changes"]["commits"].as_array().unwrap().len(), 1);
    assert_eq!(detail["changes"]["commits"][0]["pull_requests"], json!([90]));
    assert_eq!(detail["changes"]["commits"][0]["issues"], json!([91]));
    assert_eq!(detail["build"]["run"]["id"], run_id);
    assert_eq!(detail["build"]["artifacts"][0]["artifact"]["source"]["commit"], commit);
    assert_eq!(detail["build"]["artifacts"][0]["artifact"]["source"]["dirty"], false);
    // Router reads are people-side composition, not L4 reading its own fact.
    let provenance_url = format!("{base}/api/runs/{run_id}/provenance");
    assert_eq!(expect_ok(&provenance_url, &get(&provenance_url))["records"], detail["build"]["artifacts"]);
    let costs_url = format!("{base}/api/costs?scope=demo&group_by=task");
    let costs = expect_ok(&costs_url, &get(&costs_url))["report"].clone();
    assert_eq!(costs["total"]["runs"], 1);
    assert_eq!(costs["rows"][0]["key"], task_id);
    assert_eq!(detail["sboms"].as_array().unwrap().len(), 1, "wrong commit and operations lifecycle are not release build SBOMs");
    let document_url = format!("{base}/api/dependencies/documents/{}?scope=demo", detail["sboms"][0]["attachment"]["id"].as_str().unwrap());
    let document = expect_ok(&document_url, &get(&document_url));
    assert_eq!(document["document"]["metadata"]["component"]["properties"][0]["value"], commit);
    // A deployment actor is distinct from the producing run and does not
    // replace the build's provenance when the same release is deployed.
    let deployments_url = format!("{base}/api/deployments");
    let deployment = expect_ok(&deployments_url, &post(&deployments_url, &json!({ "environment": "review-evidence", "scope": "demo", "commit": commit,
        "version": "v1", "build_run": run_id, "compare_to": baseline })))["deployment"].clone();
    let finish = format!("{deployments_url}/{}/finish", deployment["id"].as_str().unwrap());
    expect_ok(&finish, &post(&finish, &json!({ "status": "succeeded" })));
    let selected_url = format!("{detail_url}&deployment={}", deployment["id"].as_str().unwrap());
    let selected = expect_ok(&selected_url, &get(&selected_url))["detail"].clone();
    assert_eq!(selected["build"]["run"]["id"], run_id);
    assert_eq!(deployment["actor"]["kind"], "person");
    let report_url = format!("{base}/api/environments");
    let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    assert_eq!(report["environments"][0]["effectiveness"].as_array().unwrap().len(), 4);
    assert_eq!(report["releases"][0]["effectiveness"]["finished"], 1);
    assert_eq!(report["releases"][0]["effectiveness"]["observing"], 1, "fresh success is still inside the observation horizon");
    let (_, wrong_selection) = raw_request("GET", &format!("{detail_url}&deployment=unknown"), None).unwrap();
    assert!(wrong_selection.contains("does not belong"));
    expect_ok(&releases_url, &post(&releases_url, &json!({ "scope": "demo", "commit": "b".repeat(40), "build_run": run_id })));
    let mismatch_url = format!("{releases_url}/detail?scope=demo&commit={}", "b".repeat(40));
    let mismatch = expect_ok(&mismatch_url, &get(&mismatch_url))["detail"].clone();
    assert!(mismatch.get("build").is_none(), "a run cannot prove a different source commit");
    assert!(mismatch["sboms"].as_array().unwrap().is_empty());
    let other_version = expect_ok(&deployments_url, &post(&deployments_url, &json!({ "environment": "review-version", "scope": "demo",
        "commit": commit, "version": "v2", "build_run": run_id })))["deployment"].clone();
    let version_url = format!("{detail_url}&deployment={}", other_version["id"].as_str().unwrap());
    let version_detail = expect_ok(&version_url, &get(&version_url))["detail"].clone();
    assert_eq!(version_detail["release"]["version"], "v2", "the header identifies the selected deployment, not the aggregate catalogue");
    assert!(version_detail["sboms"].as_array().unwrap().is_empty(), "an exact commit does not override a mismatched product version");
    let other_scope = daemon.root.join("projects/other/.factory");
    std::fs::create_dir_all(&other_scope).unwrap();
    std::fs::write(other_scope.join("config.yaml"), "version: 1\nscope:\n  id: other-scope\n  name: other\n").unwrap();
    std::fs::rename(daemon.root.join(".git"), daemon.root.join("git-is-unavailable")).unwrap();
    daemon.sigterm();
    daemon.spawn();
    let recovered = expect_ok(&selected_url, &get(&selected_url))["detail"].clone();
    assert_eq!(recovered["changes"], selected["changes"]);
    assert_eq!(recovered["build"], selected["build"]);
    assert_eq!(recovered["sboms"], selected["sboms"]);
    assert_eq!(expect_ok(&document_url, &get(&document_url))["document"], document["document"]);
    let (_, wrong_scope) = raw_request("GET", &document_url.replace("scope=demo", "scope=other"), None).unwrap();
    assert!(wrong_scope.contains("no such attachment"), "{wrong_scope}");
    expect_ok(&releases_url, &post(&releases_url, &json!({ "scope": "other", "commit": commit, "build_run": run_id })));
    let foreign_url = format!("{releases_url}/detail?scope=other&commit={commit}");
    let foreign = expect_ok(&foreign_url, &get(&foreign_url))["detail"].clone();
    assert!(foreign.get("build").is_none(), "a completed run from another scope cannot prove this release");
    assert!(foreign["sboms"].as_array().unwrap().is_empty());
}

/// #342: a `--no-worktree` scope inside the instance's own repository, which
/// does not ignore `.factory/artifacts/`. The real shell agent first reports
/// while one of its artifacts is still being rewritten -- refused, and no
/// copy left behind -- then reports three artifacts while another writer
/// keeps changing a file elsewhere in the repository, which succeeds at once.
#[test]
fn a_no_worktree_scope_in_the_instance_repo_reports_artifacts_through_the_shell_agent() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    daemon.sigterm();
    let root = daemon.root.clone();
    std::fs::create_dir_all(root.join("projects/radar/.factory")).unwrap();
    std::fs::write(root.join("projects/radar/.factory/config.yaml"),
        "version: 1\nscope:\n  id: 6b0f3c2e-342a-4c1d-9e57-000000000342\n  name: radar\n  agent:\n    harness: shell\n    lifetime: task\n").unwrap();
    std::fs::write(root.join("projects/radar/README.md"), "the conference radar\n").unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git").current_dir(&root).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["config", "user.email", "radar@example.invalid"]);
    git(&["config", "user.name", "Radar QA"]);
    // No .gitignore: the instance store, its database and this rig's log
    // are all untracked files the company repository can see.
    git(&["add", "projects/radar/README.md"]);
    git(&["commit", "-q", "-m", "baseline"]);
    daemon.spawn();

    // Each writer is bounded, so a run that never reaches `kill` cannot
    // leave it running for long. `kill $churn` is such a line: an accepted
    // `done` closes the pane before the report returns, and it is the pane's
    // HUP that ends that writer. So each is an `sh` of its own, not a
    // `( ... )` of the pane's zsh: that one answers a HUP by running the
    // shell's exit hooks, and one caught inside `printf` waits there for ever
    // for the stdio lock it already holds.
    let instructions = "mkdir -p out data\n\
        printf 'radar html' > out/radar.html\nprintf 'radar md' > out/radar.md\nprintf '{\"events\":[]}' > data/events.json\n\
        sh -c 'n=0; while [ $n -lt 300000 ]; do printf x >> out/radar.md; n=$((n+1)); done' & writer=$!\n\
        \"$FACTORY_BIN\" task report \"$FACTORY_TASK_ID\" --status done --artifact out/radar.html --artifact out/radar.md --artifact data/events.json --result 'radar' > ../../refused.txt 2>&1\n\
        echo \"exit $?\" >> ../../refused.txt\n\
        kill $writer; wait $writer 2>/dev/null\n\
        sh -c 'n=0; while [ $n -lt 300000 ]; do printf x >> ../../company-notes.md; n=$((n+1)); done' & churn=$!\n\
        \"$FACTORY_BIN\" task report \"$FACTORY_TASK_ID\" --status done --artifact out/radar.html --artifact out/radar.md --artifact data/events.json --result 'radar built'\n\
        reported=$?\n\
        kill $churn; wait $churn 2>/dev/null\n\
        exit $reported\n";
    let base = daemon.base_url();
    let task_url = format!("{base}/api/tasks");
    let task = expect_ok(&task_url, &post(&task_url, &json!({ "estimate_seconds": 600, "title": "Conference radar", "instructions": instructions,
        "scope": "radar", "agent": "shell", "worktree": false })))["task"].clone();
    let task_id = task["id"].as_str().unwrap();
    let run_url = format!("{task_url}/{task_id}/run");
    expect_ok(&run_url, &post(&run_url, &json!({})));
    wait_for("the radar reports its artifacts", Duration::from_secs(60), || {
        tasks(&base).into_iter().find(|task| task["id"] == task_id && matches!(task["status"].as_str(), Some("done" | "failed" | "blocked")))
    });
    let refused = std::fs::read_to_string(root.join("refused.txt")).unwrap();
    assert!(refused.contains("changed while"), "an artifact rewritten during its capture is refused: {refused}");
    assert!(!refused.contains("exit 0"), "{refused}");
    let history_url = format!("{task_url}/{task_id}/runs");
    let run = expect_ok(&history_url, &get(&history_url))["runs"][0].clone();
    assert_eq!(run["status"], "done", "{run}");
    assert!(run["worktree_path"].is_null());
    let run_id = run["id"].as_str().unwrap();
    let provenance_url = format!("{base}/api/runs/{run_id}/provenance");
    let records = wait_for("three artifacts are published", Duration::from_secs(10), || {
        let records = expect_ok(&provenance_url, &get(&provenance_url))["records"].clone();
        (records.as_array().map_or(0, Vec::len) == 3).then_some(records)
    });
    let mut names: Vec<_> = records.as_array().unwrap().iter()
        .map(|record| record["artifact"]["name"].as_str().unwrap().to_owned()).collect();
    names.sort();
    assert_eq!(names, ["events.json", "radar.html", "radar.md"]);
    assert!(std::fs::metadata(root.join("company-notes.md")).unwrap().len() > 0, "the other writer ran");
    // Exactly the three published copies: the refused attempt left none.
    let store = root.join(".factory/artifacts");
    let mut copies = Vec::new();
    let mut pending = vec![store.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            if entry.path().is_dir() { pending.push(entry.path()) } else { copies.push(entry.path()) }
        }
    }
    assert_eq!(copies.len(), 3, "{copies:?}");
    assert!(copies.iter().all(|copy| copy.starts_with(store.join(run_id))));
    assert!(git(&["status", "--porcelain", "--untracked-files=all"]).contains(".factory/artifacts/"),
        "the store is visible to the instance repository");
}

/// Fails, saying why, when this binary and the environment cannot run any
/// test in this file -- or, with `FACTORY_QA_SKIP_E2E=1`, prints why and
/// returns `true` so the test skips. Shared so a second test does not have to
/// repeat (or drift from) the same two checks.
fn missing_prerequisites() -> bool {
    let missing = if find_on_path("herdr").is_none() {
        "herdr is not on PATH"
    } else if find_factory_bin().is_none() {
        "the `factory` binary is not built next to factory-daemon \
         (run `cargo build --workspace` or `cargo build --bin factory` first) -- \
         the shell agent's own prompt calls back into it to report status, so \
         without it no task here could ever reach `done`"
    } else {
        return false;
    };
    if std::env::var_os("FACTORY_QA_SKIP_E2E").is_some_and(|value| value == "1") {
        eprintln!("skipping (FACTORY_QA_SKIP_E2E=1): {missing}");
        return true;
    }
    panic!("{missing}; set FACTORY_QA_SKIP_E2E=1 to skip the end-to-end tests instead");
}

/// `#330` against a real daemon, a real herdr and the real `factory` CLI: two
/// standing `shell` sessions of one declaration, each listed, stopped and
/// started on its own; a stopped one stays down across a daemon restart;
/// attach is refused with the reason (a shell pane has no named agent); and
/// all of it is journaled under `factory:agents` with who asked.
#[test]
fn two_shell_standing_instances_are_stopped_started_and_journaled_one_at_a_time_through_the_cli() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    daemon.sigterm();
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["scope"]["agents"] =
        serde_yaml_ng::from_str("[{ name: watcher, harness: shell, lifetime: permanent, instances: 2 }]").unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let (factory_bin, root) = (daemon.factory_bin.clone(), daemon.root.clone());

    let cli = |args: &[&str]| {
        let output = Command::new(&factory_bin)
            .arg("--root")
            .arg(&root)
            .arg("--url")
            .arg(&base)
            .args(args)
            .env_remove("FACTORY_TOKEN")
            .env_remove("FACTORY_TASK_TOKEN")
            .env_remove("FACTORY_RUN_TOKEN")
            .env_remove("FACTORY_SOCKET")
            .env_remove("FACTORY_URL")
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let states = || -> Vec<(String, String)> {
        let roster = expect_ok(&format!("{base}/api/agents"), &get(&format!("{base}/api/agents")));
        let watcher = roster["scopes"][0]["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"] == "watcher")
            .cloned()
            .unwrap_or_default();
        watcher["instances"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|i| (i["id"].as_str().unwrap_or("").to_string(), i["state"].as_str().unwrap_or("").to_string()))
            .collect()
    };
    let both = |first: &str, second: &str| {
        vec![("demo/watcher".to_string(), first.to_string()), ("demo/watcher#2".to_string(), second.to_string())]
    };

    wait_for("two standing shell instances up", Duration::from_secs(30), || {
        (states() == both("ready", "ready")).then(|| json!(true))
    });
    let (ok, listed, err) = cli(&["agents"]);
    assert!(ok, "{err}");
    assert!(listed.contains("#1   demo/watcher ") && listed.contains("#2   demo/watcher#2 "), "{listed}");

    // #2 alone goes down, by its id; #1 keeps running.
    let (ok, out, err) = cli(&["agent", "stop", "demo/watcher#2"]);
    assert!(ok && out.contains("demo/watcher#2"), "{out}{err}");
    assert_eq!(states(), both("ready", "stopped"));
    let (ok, listed, _) = cli(&["agents"]);
    assert!(ok && listed.contains("stopped by the owner"), "{listed}");

    // A shell pane has no named agent: attach says why rather than print a
    // command that fails, and a stopped instance has nothing to attach to.
    let (ok, _, err) = cli(&["agent", "attach", "demo/watcher"]);
    assert!(!ok && err.contains("a shell pane has no named agent"), "{err}");
    let (ok, _, err) = cli(&["agent", "attach", "demo/watcher#2"]);
    assert!(!ok && err.contains("is stopped"), "{err}");

    // A restart adopts #1 and leaves #2 down: a person stopped it.
    daemon.sigterm();
    daemon.spawn();
    wait_for("#1 adopted after the restart", Duration::from_secs(30), || {
        (states() == both("ready", "stopped")).then(|| json!(true))
    });

    // Started again, by its id; #1 untouched.
    let (ok, out, err) = cli(&["agent", "start", "demo/watcher#2"]);
    assert!(ok, "{out}{err}");
    wait_for("#2 back up", Duration::from_secs(30), || (states() == both("ready", "ready")).then(|| json!(true)));

    // Journaled with who asked, read back through the CLI.
    let journal = wait_for("the factory:agents journal", Duration::from_secs(15), || {
        let (ok, text, _) = cli(&["task", "log", "factory:agents"]);
        (ok && text.contains("demo/watcher#2 started by the owner")).then(|| json!(text))
    });
    let journal = journal.as_str().unwrap();
    assert!(journal.contains("demo/watcher#2 stopped by the owner"), "{journal}");
}

fn provision_recovery(command: &str) -> (Daemon, serde_yaml_ng::Value) {
    let mut daemon = provision();
    daemon.sigterm();
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["scope"]["agents"] = serde_yaml_ng::from_str("[{ name: operator, harness: shell, lifetime: task, role: foreman }]").unwrap();
    config["scope"]["environments"] = serde_yaml_ng::from_str(
        "- name: production\n  checks: [{ name: api, kind: command, command: 'test -f healthy', every: 5s, timeout: 2s }]\n  recover: { agent: operator, command: 'touch healthy', timeout: 30s }\n"
    ).unwrap();
    config["scope"]["environments"][0]["recover"]["command"] = command.into();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    (daemon, config)
}

#[test]
fn recovery_is_approved_journalled_verified_and_not_a_deployment() {
    if missing_prerequisites() { return; }
    let (mut daemon, mut config) = provision_recovery("touch healthy");
    let path = daemon.root.join(".factory/config.yaml");
    std::fs::write(daemon.root.join("healthy"), "installed release was healthy").unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let deployments_url = format!("{base}/api/deployments");
    let installed = "a".repeat(40);
    let deployed = expect_ok(&deployments_url, &post(&deployments_url, &json!({ "environment": "production", "commit": installed })))["deployment"].clone();
    let finish = format!("{deployments_url}/{}/finish", deployed["id"].as_str().unwrap());
    expect_ok(&finish, &post(&finish, &json!({ "status": "succeeded" })));
    std::fs::remove_file(daemon.root.join("healthy")).unwrap();
    let report_url = format!("{base}/api/environments");
    let down = wait_for("continuous health sees the installed system fail", Duration::from_secs(15), || {
        let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
        (report["environments"][0]["status"] == "down").then_some(report)
    });
    assert_eq!(down["environments"][0]["recovery_ready"], true);
    let recover = format!("{base}/api/environments/recover");
    let selection = json!({ "environment": "production", "reason": "restart installed system after failed health checks" });
    let started = expect_ok(&recover, &post(&recover, &selection))["run"].clone();
    let workflow_run_id = started["id"].as_str().unwrap();
    let held = wait_for("recovery is held for the owner", Duration::from_secs(15), || {
        tasks(&base).into_iter().find(|t| t["title"] == "Recover production" && t["status"] == "blocked")
    });
    assert_eq!(held["category"], "recovery");
    assert!(!daemon.root.join("healthy").exists());
    let (_, duplicate) = raw_request("POST", &recover, Some(&selection)).unwrap();
    assert!(duplicate.contains("already pending"), "{duplicate}");
    config["scope"]["environments"][0]["recover"]["command"] = "echo newer recipe must not run; exit 9".into();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.sigterm();
    daemon.spawn();
    assert!(!daemon.root.join("healthy").exists(), "restart is not approval");
    let pending = expect_ok(&report_url, &get(&report_url))["report"].clone();
    let action = &pending["recoveries"][0];
    assert_eq!(action["reason"], selection["reason"]);
    assert_eq!(action["requested_by"], "owner");
    assert_eq!(action["expected_commit"], installed);
    assert_eq!(action["run"]["status"], "blocked");
    let approve = format!("{base}/api/runs/{}/approve", action["run"]["id"].as_str().unwrap());
    expect_ok(&approve, &post(&approve, &json!({ "reason": "approved restart of the installed release" })));
    wait_for("repaired system passes mandatory checks", Duration::from_secs(30), || {
        let run = run_status(&base, workflow_run_id);
        (run["status"] == "done").then_some(run)
    });
    let recovered = expect_ok(&report_url, &get(&report_url))["report"].clone();
    assert_eq!(recovered["environments"][0]["status"], "up");
    assert_eq!(recovered["environments"][0]["current"]["id"], deployed["id"]);
    assert_eq!(recovered["deployments"].as_array().unwrap().len(), 1, "restart cannot inflate DORA deployments");
    assert_eq!(recovered["recoveries"][0]["status"], "done");
    assert_eq!(recovered["recoveries"][0]["run"]["status"], "done");
    let journal = format!("{base}/api/tasks/{}/entries", held["id"].as_str().unwrap());
    let entries = expect_ok(&journal, &get(&journal));
    assert!(entries["entries"].as_array().unwrap().iter().any(|e| e["kind"] == "approved"));
    let samples = format!("{base}/api/environments/samples?environment=production&check=api&scope=demo&limit=1");
    let page = expect_ok(&samples, &get(&samples))["page"].clone();
    assert_eq!(page["samples"].as_array().unwrap().len(), 1);
    assert_eq!(page["samples"][0]["ok"], true);
    let older = format!("{samples}&from={}&to={}&before={}", page["from"].as_str().unwrap(), page["to"].as_str().unwrap(), page["next_before"].as_i64().unwrap());
    let earlier = expect_ok(&older, &get(&older))["page"].clone();
    assert_ne!(earlier["samples"][0]["id"], page["samples"][0]["id"]);
    daemon.sigterm();
    daemon.spawn();
    let persisted = expect_ok(&report_url, &get(&report_url))["report"].clone();
    assert_eq!(persisted["recoveries"][0]["status"], "done");
    assert_eq!(persisted["deployments"].as_array().unwrap().len(), 1);
    assert_eq!(expect_ok(&older, &get(&older))["page"], earlier, "fixed sample page survives restart");
}

#[test]
fn failed_recovery_commands_and_failed_or_paused_checks_never_report_success() {
    if missing_prerequisites() { return; }
    for (command, pause_before_approval) in [("exit 7", false), ("true", false), ("touch healthy", true)] {
        let (mut daemon, mut config) = provision_recovery(command);
        daemon.spawn();
        let base = daemon.base_url();
        let recover = format!("{base}/api/environments/recover");
        let started = expect_ok(&recover, &post(&recover, &json!({ "environment": "production", "reason": "exercise failed recovery" })))["run"].clone();
        let task = wait_for("failed-path recovery waits for approval", Duration::from_secs(15), || {
            tasks(&base).into_iter().find(|t| t["title"] == "Recover production" && t["status"] == "blocked")
        });
        if pause_before_approval {
            daemon.sigterm();
            config["scope"]["environments"][0]["paused"] = true.into();
            std::fs::write(daemon.root.join(".factory/config.yaml"), serde_yaml_ng::to_string(&config).unwrap()).unwrap();
            daemon.spawn();
        }
        let report_url = format!("{base}/api/environments");
        let held = expect_ok(&report_url, &get(&report_url))["report"]["recoveries"][0].clone();
        let approve = format!("{base}/api/runs/{}/approve", held["run"]["id"].as_str().unwrap());
        expect_ok(&approve, &post(&approve, &json!({ "reason": "approve negative-path QA" })));
        wait_for("command or mandatory health verification fails the reported task", Duration::from_secs(30), || {
            let action = expect_ok(&report_url, &get(&report_url))["report"]["recoveries"][0].clone();
            (action["run"]["status"] == "failed").then_some(action)
        });
        let failed_task = wait_for("failed attempt is mirrored to its standing task", Duration::from_secs(5), || {
            tasks(&base).into_iter().find(|t| t["id"] == task["id"] && t["status"] == "blocked" && t["error"].is_string())
        });
        assert_eq!(failed_task["status"], "blocked", "failed attempts leave the standing task open");
        assert!(failed_task["error"].is_string());
        for restart in [false, true] {
            if restart { daemon.sigterm(); daemon.spawn(); }
            let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
            assert_eq!(report["recoveries"][0]["workflow_run_id"], started["id"]);
            assert_eq!(report["recoveries"][0]["run"]["status"], "failed");
            assert!(report["deployments"].as_array().unwrap().is_empty(), "recovery must not fabricate a deployment");
            assert_ne!(report["recoveries"][0]["status"], "done");
        }
    }
}

#[test]
fn promotion_is_pinned_policy_gated_owner_approved_and_verified_after_restart() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    daemon.sigterm();
    let git = |args: &[&str]| {
        let out = Command::new("git").current_dir(&daemon.root).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["config", "user.email", "promotion@example.invalid"]);
    git(&["config", "user.name", "Promotion QA"]);
    std::fs::write(daemon.root.join(".gitignore"), ".factory/\ndaemon.log\n").unwrap();
    std::fs::write(daemon.root.join("release-source"), "v1").unwrap();
    git(&["add", ".gitignore", "release-source"]);
    git(&["commit", "-q", "-m", "verified source"]);
    let selected = git(&["rev-parse", "HEAD"]);
    let marker = daemon.root.join(".factory/promoted");
    let permit = daemon.root.join(".factory/gate-allowed");
    let config_path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    config["scope"]["agents"] = serde_yaml_ng::from_str(
        "[{ name: releaser, harness: shell, lifetime: task, role: foreman, max_sessions: 1 }]",
    )
    .unwrap();
    config["scope"]["environments"] = serde_yaml_ng::to_value(json!([
        { "name": "staging", "promotes_to": "production", "checks": [{ "name": "source", "kind": "command", "command": "true", "every": "5s", "timeout": "2s" }] },
        { "name": "production", "checks": [{ "name": "installed", "kind": "command", "command": format!("test -f '{}'", marker.display()), "every": "5s", "timeout": "2s" }],
          "deploy": { "agent": "releaser", "prepare": "test \"$(cat release-source)\" = v1", "command": format!("printf '%s' \"$FACTORY_RELEASE_COMMIT\" > '{}'", marker.display()) } }
    ])).unwrap();
    std::fs::write(&config_path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    std::fs::create_dir_all(daemon.root.join(".factory/policies")).unwrap();
    let policy = json!({ "framework": "house", "title": "Release policy", "kind": "best-practice", "controls": [
        { "id": "tested", "title": "Selected release checked", "requires": [{ "applies_to": ["release"], "step": "tests",
          "gate": format!("test \"$(cat release-source)\" = v1 && test -f '{}'", permit.display()) }] }
    ] });
    std::fs::write(daemon.root.join(".factory/policies/house.yaml"), serde_yaml_ng::to_string(&policy).unwrap()).unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let start = format!("{base}/api/deployments");
    let receipt = expect_ok(&start, &post(&start, &json!({ "environment": "staging", "commit": selected })))["deployment"].clone();
    let finish = format!("{base}/api/deployments/{}/finish", receipt["id"].as_str().unwrap());
    let verified = expect_ok(&finish, &post(&finish, &json!({ "status": "succeeded" })));
    assert_eq!(verified["deployment"]["verification"]["ok"], true);
    // Moving the scope's HEAD after verification must not select another release.
    std::fs::write(daemon.root.join("release-source"), "v2").unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git").current_dir(&daemon.root).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    git(&["add", "release-source"]);
    git(&["commit", "-q", "-m", "next release, not selected"]);
    assert_ne!(git(&["rev-parse", "HEAD"]), selected);
    let promote = format!("{base}/api/environments/promote");
    let selection = json!({ "environment": "staging", "deployment": receipt["id"] });
    let started = expect_ok(&promote, &post(&promote, &selection))["run"].clone();
    let workflow_run_id = started["id"].as_str().unwrap();
    assert_eq!(started["definition"]["workspace_ref"], selected);
    let initial = tasks(&base);
    assert_eq!(initial.len(), 2, "gates are not extra tasks");
    let preflight_id = initial.iter().find(|t| t["title"] == "Release preflight").unwrap()["id"].as_str().unwrap().to_owned();
    let deploy_id = initial.iter().find(|t| t["title"].as_str().unwrap().starts_with("Deploy ")).unwrap()["id"].as_str().unwrap().to_owned();
    wait_for("preflight fails its release policy gate", Duration::from_secs(30), || {
        tasks(&base).into_iter().find(|t| t["id"] == preflight_id && t["status"] == "blocked")
    });
    assert_eq!(tasks(&base).into_iter().find(|t| t["id"] == deploy_id).unwrap()["runs"], 0,
        "the approval node must not bypass the failed upstream gate");
    assert!(!marker.exists());
    let (_, duplicate) = raw_request("POST", &promote, Some(&selection)).unwrap();
    assert!(duplicate.contains("already pending"), "{duplicate}");
    let preflight_runs = format!("{base}/api/tasks/{preflight_id}/runs");
    let first = expect_ok(&preflight_runs, &get(&preflight_runs))["runs"][0].clone();
    std::fs::write(&permit, "allowed").unwrap();
    let rework = format!("{base}/api/runs/{}/rework", first["id"].as_str().unwrap());
    expect_ok(&rework, &post(&rework, &json!({})));
    wait_for("deploy run waits for owner approval", Duration::from_secs(30), || {
        tasks(&base).into_iter().find(|t| t["id"] == deploy_id && t["status"] == "blocked" && t["runs"] == 1)
    });
    assert!(!marker.exists(), "passing preflight is not owner approval");
    daemon.sigterm();
    daemon.spawn();
    assert_eq!(run_status(&base, workflow_run_id)["definition"]["workspace_ref"], selected);
    assert!(!marker.exists(), "restart must not approve a deployment");
    let deploy_runs = format!("{base}/api/tasks/{deploy_id}/runs");
    let held = expect_ok(&deploy_runs, &get(&deploy_runs))["runs"][0].clone();
    assert_eq!(held["blocked_source"], "verification");
    assert!(held.get("session").is_none(), "approval must hold the run before launching its shell");
    assert!(held["required_steps"].as_array().unwrap().iter().any(|step| step["step"] == "environment-promotion" && step["kind"] == "approval"));
    let approve = format!("{base}/api/runs/{}/approve", held["id"].as_str().unwrap());
    expect_ok(&approve, &post(&approve, &json!({ "reason": "reviewed selected release and preflight evidence" })));
    wait_for("verified promotion workflow completes", Duration::from_secs(30), || {
        let run = run_status(&base, workflow_run_id);
        (run["status"] == "done").then_some(run)
    });
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), selected);
    let report_url = format!("{base}/api/environments");
    let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    let current = &report["environments"].as_array().unwrap().iter().find(|c| c["name"] == "production").unwrap()["current"];
    assert_eq!(current["release"]["commit"], selected);
    assert_eq!(current["verification"]["ok"], true);
    assert_eq!(current["strict_verification"], true);
    assert_eq!(current["manual"], false);
    assert_eq!(current["actor"]["kind"], "run");
    assert_eq!(current["actor"]["task_id"], deploy_id);
    assert_eq!(current["via"], "promotion");
    let (_, redundant) = raw_request("POST", &promote, Some(&selection)).unwrap();
    assert!(redundant.contains("already runs this release"), "{redundant}");
}

#[test]
fn promotion_check_failure_is_not_a_successful_release_or_a_running_orphan() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    daemon.sigterm();
    for args in [vec!["config", "user.email", "promotion@example.invalid"], vec!["config", "user.name", "Promotion QA"],
        vec!["commit", "-q", "--allow-empty", "-m", "selected release"]] {
        let output = Command::new("git").current_dir(&daemon.root).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    let commit = Command::new("git").current_dir(&daemon.root).args(["rev-parse", "HEAD"]).output().unwrap();
    let selected = String::from_utf8(commit.stdout).unwrap().trim().to_owned();
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["scope"]["agents"] = serde_yaml_ng::from_str("[{ name: releaser, harness: shell, lifetime: task, role: foreman }]").unwrap();
    config["scope"]["environments"] = serde_yaml_ng::from_str(
        "- name: staging\n  promotes_to: production\n  checks: [{ kind: command, name: source, command: 'true' }]\n- name: production\n  checks: [{ kind: command, name: installed, command: 'echo wrong-release >&2; exit 1' }]\n  deploy: { agent: releaser, command: 'printf deployed' }\n"
    ).unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let url = format!("{base}/api/deployments");
    let source = expect_ok(&url, &post(&url, &json!({ "environment": "staging", "commit": selected })))["deployment"].clone();
    let finish = format!("{url}/{}/finish", source["id"].as_str().unwrap());
    expect_ok(&finish, &post(&finish, &json!({ "status": "succeeded" })));
    let promote = format!("{base}/api/environments/promote");
    expect_ok(&promote, &post(&promote, &json!({ "environment": "staging", "deployment": source["id"] })));
    let held_task = wait_for("promotion owner hold", Duration::from_secs(30), || {
        tasks(&base).into_iter().find(|t| t["title"].as_str().unwrap().starts_with("Deploy ") && t["status"] == "blocked")
    });
    let runs = format!("{base}/api/tasks/{}/runs", held_task["id"].as_str().unwrap());
    let held = expect_ok(&runs, &get(&runs))["runs"][0].clone();
    let approve = format!("{base}/api/runs/{}/approve", held["id"].as_str().unwrap());
    expect_ok(&approve, &post(&approve, &json!({ "reason": "reviewed release" })));
    let report_url = format!("{base}/api/environments");
    let failed = wait_for("mandatory post-deploy check fails", Duration::from_secs(30), || {
        let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
        report["deployments"].as_array().unwrap().iter()
            .find(|d| d["environment"] == "production" && d["status"] == "failed").cloned()
    });
    assert_eq!(failed["strict_verification"], true);
    assert_eq!(failed["verification"]["ok"], false);
    assert!(failed["reason"].as_str().unwrap().contains("wrong-release"));
    let failed_task = wait_for("shell agent reports deploy command failure", Duration::from_secs(15), || {
        tasks(&base).into_iter().find(|t| t["id"] == held_task["id"] && t["status"] == "blocked" && t["error"].is_string())
    });
    assert_eq!(failed_task["runs"], 1);
    daemon.sigterm();
    daemon.spawn();
    let report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    let target = report["environments"].as_array().unwrap().iter().find(|c| c["name"] == "production").unwrap();
    assert!(target.get("current").is_none());
    assert!(target.get("running").is_none());
    assert_eq!(report["deployments"][0]["id"], failed["id"]);
    assert_eq!(report["deployments"][0]["status"], "failed");
}

#[test]
fn waiting_tasks_exist_before_release_and_survive_a_real_restart() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    let base = daemon.base_url();
    let release = daemon.root.join("release-parent");
    let instruction = format!("while ! test -f '{}'; do sleep 0.1; done; printf 'bound at dispatch\\n'", release.display());
    let draft = json!({ "name": "waiting", "scope": "demo",
        "nodes": [task_node("parent", &instruction), task_node("child", "cat \"$FACTORY_UPSTREAM_FILE\"")],
        "edges": [edge("parent-child", "parent", "child")] });
    let created = expect_ok(&format!("{base}/api/workflows"), &post(&format!("{base}/api/workflows"), &draft));
    let id = created["workflow"]["id"].as_str().unwrap();
    let started = expect_ok(&format!("{base}/api/workflows/{id}/run"), &post(&format!("{base}/api/workflows/{id}/run"), &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    let initial = tasks(&base);
    assert_eq!(initial.len(), 2, "all task nodes exist at start");
    let parent = initial.iter().find(|task| task["title"] == "parent").unwrap();
    let child = initial.iter().find(|task| task["title"] == "child").unwrap();
    let child_id = child["id"].as_str().unwrap();
    assert_eq!(child["after"], json!([parent["id"]]));
    assert_eq!(child["status"], "pending");
    assert_eq!(child["runs"], 0);
    let (_, refusal) = raw_request("POST", &format!("{base}/api/tasks/{child_id}/run"), Some(&json!({}))).unwrap();
    assert!(refusal.contains("override-wait"), "{refusal}");
    wait_for("parent launch", Duration::from_secs(15), || {
        tasks(&base).into_iter().find(|task| task["id"] == parent["id"] && task["status"] == "running")
    });
    daemon.sigterm();
    daemon.spawn();
    let recovered = tasks(&base);
    assert_eq!(recovered.len(), 2);
    let recovered_child = recovered.iter().find(|task| task["id"] == child["id"]).unwrap();
    assert_eq!(recovered_child["after"], child["after"]);
    assert_eq!(recovered_child["runs"], 0);
    std::fs::write(&release, b"released").unwrap();
    let finished = wait_for("upstream-triggered completion", Duration::from_secs(30), || {
        let run = run_status(&base, run_id);
        (run["status"] == "done").then_some(run)
    });
    assert_eq!(finished["status"], "done");
    let all = tasks(&base);
    let completed = all.iter().find(|task| task["id"] == child["id"]).unwrap();
    assert_eq!(completed["runs"], 1);
    assert!(completed.get("after").is_none());
    assert!(completed["result"].as_str().unwrap().contains("bound at dispatch"));
}

#[test]
fn slow_health_recovers_after_a_shell_task_and_history_survives_restart() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    daemon.sigterm();
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["scope"]["environments"] = serde_yaml_ng::from_str(
        "- name: staging\n  slo: { availability: 99% }\n  checks:\n    - { name: api, kind: command, command: 'if ! test -f healthy; then sleep 0.6; fi', every: 5s, timeout: 2s, slow_after_ms: 250 }\n",
    ).unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let report = || {
        let url = format!("{base}/api/environments");
        expect_ok(&url, &get(&url))["report"].clone()
    };
    let slow = wait_for("slow check degrades staging", Duration::from_secs(15), || {
        let r = report();
        (r["environments"][0]["status"] == "degraded").then_some(r)
    });
    let card = &slow["environments"][0];
    assert_eq!(card["uptime_window"], 1.0);
    assert_eq!(card["error_budget"], 1.0);
    assert_eq!(card["incidents"], json!([]));
    assert_eq!(card["checks"][0]["last"]["slow"], true);
    assert!(card["checks"][0]["last"]["detail"].as_str().unwrap().contains("exceeds 250ms"));

    let draft = json!({ "name": "restore-health", "scope": "demo",
        "nodes": [task_node("restore", "touch healthy")], "edges": [] });
    let created = expect_ok(&format!("{base}/api/workflows"), &post(&format!("{base}/api/workflows"), &draft));
    let id = created["workflow"]["id"].as_str().unwrap();
    let started = expect_ok(&format!("{base}/api/workflows/{id}/run"), &post(&format!("{base}/api/workflows/{id}/run"), &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    wait_for("shell agent reports restore done", Duration::from_secs(30), || {
        let run = run_status(&base, run_id);
        (run["status"] == "done").then_some(run)
    });
    let recovered = wait_for("fast check restores staging", Duration::from_secs(15), || {
        let r = report();
        (r["environments"][0]["status"] == "up").then_some(r)
    });
    assert_eq!(recovered["environments"][0]["uptime_window"], 1.0);
    daemon.sigterm();
    // Raising the threshold does not rewrite samples already classified slow.
    config["scope"]["environments"][0]["checks"][0]["slow_after_ms"] = 1000.into();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.spawn();
    let persisted = report();
    let card = &persisted["environments"][0];
    assert_eq!(card["status"], "up");
    assert_eq!(card["checks"][0]["slow_after_ms"], 1000);
    assert!(card["checks"][0]["strip"].as_array().unwrap().iter().any(|b| b["slow"].as_u64().unwrap() > 0));
    assert_eq!(card["incidents"], json!([]));
}

#[test]
fn workspace_files_survive_fresh_shell_retry_restart_and_are_released_only_after_close_is_safe() {
    if missing_prerequisites() { return; }
    let mut daemon = provision();
    for args in [vec!["config", "user.email", "workspace@example.invalid"], vec!["config", "user.name", "Workspace QA"]] {
        assert!(Command::new("git").current_dir(&daemon.root).args(args).status().unwrap().success());
    }
    std::fs::write(daemon.root.join(".gitignore"), ".factory/\n").unwrap();
    for args in [vec!["add", ".gitignore"], vec!["commit", "-q", "-m", "base"]] {
        assert!(Command::new("git").current_dir(&daemon.root).args(args).status().unwrap().success());
    }
    let base = daemon.base_url();
    let created = expect_ok(&format!("{base}/api/tasks"), &post(&format!("{base}/api/tasks"), &json!({
        "estimate_seconds": 600, "title": "Workspace continuity", "instructions": "printf 'unfinished work' > unfinished; exit 7",
        "agent": "shell", "worktree": true,
    })));
    let id = created["task"]["id"].as_str().unwrap().to_string();
    expect_ok(&format!("{base}/api/tasks/{id}/run"), &post(&format!("{base}/api/tasks/{id}/run"), &json!({})));
    wait_for("first shell attempt fails", Duration::from_secs(25), || {
        tasks(&base).into_iter().find(|task| task["id"] == id && task["status"] == "blocked")
    });
    let first = expect_ok(&format!("{base}/api/tasks/{id}/runs"), &get(&format!("{base}/api/tasks/{id}/runs")))["runs"][0].clone();
    let path = PathBuf::from(first["worktree_path"].as_str().unwrap());
    assert_eq!(std::fs::read_to_string(path.join("unfinished")).unwrap(), "unfinished work");
    daemon.sigterm();
    daemon.spawn();
    assert!(path.exists());
    let (_, patched) = raw_request("PATCH", &format!("{base}/api/tasks/{id}"), Some(&json!({
        "instructions": "test \"$(cat unfinished)\" = 'unfinished work' && printf 'continued with existing files'"
    }))).unwrap();
    expect_ok("patch instructions", &serde_json::from_str::<Value>(&patched).unwrap());
    expect_ok(&format!("{base}/api/tasks/{id}/run"), &post(&format!("{base}/api/tasks/{id}/run"), &json!({})));
    wait_for("fresh shell retry completes", Duration::from_secs(25), || {
        tasks(&base).into_iter().find(|task| task["id"] == id && task["status"] == "done")
    });
    let second = expect_ok(&format!("{base}/api/tasks/{id}/runs"), &get(&format!("{base}/api/tasks/{id}/runs")))["runs"][0].clone();
    assert_eq!(second["worktree_path"], first["worktree_path"]);
    assert_eq!(second["worktree_branch"], first["worktree_branch"]);
    assert!(second["resumed_session"].is_null(), "shell starts a fresh conversation, not a fake resume");
    assert!(path.exists(), "closed task with untracked work must be retained");
    // The done mirror is published before the asynchronous finish path's
    // workspace sweep. Wait for its retention decision before moving the
    // file, or the sweep may correctly find it already clean and never leave
    // the retention receipt this test asserts below.
    wait_for("unsafe closed workspace is retained and journalled", Duration::from_secs(10), || {
        let url = format!("{base}/api/tasks/{id}/entries");
        let entries = expect_ok(&url, &get(&url));
        entries["entries"].as_array().unwrap().iter()
            .any(|entry| entry["kind"] == "workspace_retained").then_some(entries)
    });
    let saved = daemon.root.join("saved-work");
    std::fs::rename(path.join("unfinished"), &saved).unwrap();
    daemon.sigterm();
    daemon.spawn();
    wait_for("startup sweep releases safe closed workspace", Duration::from_secs(15), || {
        (!path.exists()).then(|| json!({"released": true}))
    });
    assert_eq!(std::fs::read_to_string(saved).unwrap(), "unfinished work");
    let entries = wait_for("release receipt is journalled", Duration::from_secs(10), || {
        let entries = expect_ok(&format!("{base}/api/tasks/{id}/entries"), &get(&format!("{base}/api/tasks/{id}/entries")));
        entries["entries"].as_array().unwrap().iter().any(|entry| entry["kind"] == "workspace_released").then_some(entries)
    });
    let entries = entries["entries"].as_array().unwrap();
    assert!(entries.iter().any(|entry| entry["kind"] == "workspace_retained"));
    assert!(entries.iter().any(|entry| entry["kind"] == "workspace_released"));
}

#[test]
fn diamond_dag_and_restart_recovery_with_the_shell_agent() {
    if missing_prerequisites() {
        return;
    }

    let mut daemon = provision();
    let base = daemon.base_url();

    // -- a diamond: a -> b, a -> c, b -> d, c -> d -----------------------
    let draft = json!({
        "name": "diamond",
        "scope": "demo",
        "nodes": [
            task_node("a", "true"),
            task_node("b", "true"),
            task_node("c", "true"),
            task_node("d", "true"),
        ],
        "edges": [
            edge("ab", "a", "b"),
            edge("ac", "a", "c"),
            edge("bd", "b", "d"),
            edge("cd", "c", "d"),
        ],
    });
    let created = expect_ok(
        &format!("{base}/api/workflows"),
        &post(&format!("{base}/api/workflows"), &draft),
    );
    let workflow_id = created["workflow"]["id"].as_str().unwrap().to_string();

    let started = expect_ok(
        &format!("{base}/api/workflows/{workflow_id}/run"),
        &post(&format!("{base}/api/workflows/{workflow_id}/run"), &json!({})),
    );
    let run_id = started["run"]["id"].as_str().unwrap().to_string();

    let finished = wait_for("the diamond run to finish", Duration::from_secs(30), || {
        let run = run_status(&base, &run_id);
        matches!(run["status"].as_str(), Some("done") | Some("failed") | Some("cancelled"))
            .then_some(run)
    });
    assert_eq!(
        finished["status"], "done",
        "the diamond run did not succeed: {finished}"
    );

    // Exactly one task per node, each carrying that node's provenance.
    let all_tasks = tasks(&base);
    let mut by_node = std::collections::HashMap::new();
    for task in &all_tasks {
        let Some(origin) = task["workflow_origin"].as_object() else { continue };
        if origin["workflow_run_id"].as_str() != Some(run_id.as_str()) {
            continue;
        }
        let node_id = origin["node_id"].as_str().unwrap().to_string();
        assert!(
            by_node.insert(node_id.clone(), task.clone()).is_none(),
            "node {node_id:?} spawned more than one task"
        );
    }
    assert_eq!(
        by_node.len(),
        4,
        "expected exactly 4 tasks, one per node: {all_tasks:#?}"
    );
    for node_id in ["a", "b", "c", "d"] {
        let task = &by_node[node_id];
        assert_eq!(task["status"], "done", "node {node_id} did not finish done: {task}");
        assert_eq!(
            task["result"], "command exited 0",
            "node {node_id}'s task never actually ran `factory task report`: {task}"
        );
    }

    // d must not have been created before both its parents were done --
    // RFC3339 UTC timestamps of the same precision sort lexicographically in
    // chronological order, so a plain string comparison is exact.
    let created_at = |id: &str| by_node[id]["created_at"].as_str().unwrap().to_string();
    let (b_at, c_at, d_at) = (created_at("b"), created_at("c"), created_at("d"));
    assert!(d_at >= b_at, "d ({d_at}) was created before b ({b_at})");
    assert!(d_at >= c_at, "d ({d_at}) was created before c ({c_at})");

    // -- restart mid-run: a root that is still running when SIGTERM lands --
    let restart_draft = json!({
        "name": "restart-probe",
        "scope": "demo",
        "nodes": [task_node("root", "sleep 5")],
        "edges": [],
    });
    let restart_wf = expect_ok(
        &format!("{base}/api/workflows"),
        &post(&format!("{base}/api/workflows"), &restart_draft),
    );
    let restart_wf_id = restart_wf["workflow"]["id"].as_str().unwrap().to_string();
    let restart_started = expect_ok(
        &format!("{base}/api/workflows/{restart_wf_id}/run"),
        &post(&format!("{base}/api/workflows/{restart_wf_id}/run"), &json!({})),
    );
    let restart_run_id = restart_started["run"]["id"].as_str().unwrap().to_string();

    // Wait for the shell prompt's own first report -- "running" -- so
    // SIGTERM lands while `sleep 5` is actually in flight, not before the
    // session even exists.
    wait_for("the restart-probe root to start running", Duration::from_secs(15), || {
        let run = run_status(&base, &restart_run_id);
        run["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["node_id"] == "root")
            .filter(|n| n["status"] == "running")
            .cloned()
    });

    daemon.sigterm();
    daemon.spawn(); // same --root: recovery runs at startup, see main.rs

    let restart_finished = wait_for(
        "the restart-probe run to finish after recovery",
        Duration::from_secs(30),
        || {
            let run = run_status(&base, &restart_run_id);
            matches!(run["status"].as_str(), Some("done") | Some("failed") | Some("cancelled"))
                .then_some(run)
        },
    );
    assert_eq!(
        restart_finished["status"], "done",
        "the restart-probe run did not survive the restart: {restart_finished}"
    );

    let after_restart = tasks(&base);
    let root_tasks: Vec<&Value> = after_restart
        .iter()
        .filter(|task| {
            task["workflow_origin"]["workflow_run_id"].as_str() == Some(restart_run_id.as_str())
        })
        .collect();
    assert_eq!(
        root_tasks.len(),
        1,
        "restart recovery duplicated the root task: {root_tasks:#?}"
    );
    assert_eq!(root_tasks[0]["status"], "done");
}

/// Issue #57: a node's task receives the outputs of its direct parents. Node
/// A prints to stdout; node B reads `$FACTORY_UPSTREAM_FILE` back out with
/// `cat`, which is the acceptance bar the design settled on -- a downstream
/// shell command must be able to get at what its parent said with nothing
/// more than that one environment variable.
#[test]
fn a_downstream_shell_node_reads_its_parents_stdout_from_the_upstream_file() {
    if missing_prerequisites() {
        return;
    }

    let daemon = provision();
    let base = daemon.base_url();

    let draft = json!({
        "name": "upstream-outputs",
        "scope": "demo",
        "nodes": [
            task_node("a", "printf 'hello from A\\n'"),
            task_node("b", "cat \"$FACTORY_UPSTREAM_FILE\""),
        ],
        "edges": [edge("ab", "a", "b")],
    });
    let created = expect_ok(
        &format!("{base}/api/workflows"),
        &post(&format!("{base}/api/workflows"), &draft),
    );
    let workflow_id = created["workflow"]["id"].as_str().unwrap().to_string();

    let started = expect_ok(
        &format!("{base}/api/workflows/{workflow_id}/run"),
        &post(&format!("{base}/api/workflows/{workflow_id}/run"), &json!({})),
    );
    let run_id = started["run"]["id"].as_str().unwrap().to_string();

    let finished = wait_for("the upstream-outputs run to finish", Duration::from_secs(30), || {
        let run = run_status(&base, &run_id);
        matches!(run["status"].as_str(), Some("done") | Some("failed") | Some("cancelled"))
            .then_some(run)
    });
    assert_eq!(
        finished["status"], "done",
        "the upstream-outputs run did not succeed: {finished}"
    );

    let all_tasks = tasks(&base);
    let mut by_node = std::collections::HashMap::new();
    for task in &all_tasks {
        let Some(origin) = task["workflow_origin"].as_object() else { continue };
        if origin["workflow_run_id"].as_str() != Some(run_id.as_str()) {
            continue;
        }
        let node_id = origin["node_id"].as_str().unwrap().to_string();
        by_node.insert(node_id, task.clone());
    }
    assert_eq!(by_node.len(), 2, "expected exactly 2 tasks, one per node: {all_tasks:#?}");

    let a_result = by_node["a"]["result"].as_str().unwrap_or_default();
    assert!(a_result.contains("hello from A"), "a's own stdout should be in its result: {a_result:?}");
    assert!(a_result.contains("command exited 0"), "and its exit code: {a_result:?}");

    let b_result = by_node["b"]["result"].as_str().unwrap_or_default();
    assert!(
        b_result.contains("hello from A"),
        "b read a's parent output back out of $FACTORY_UPSTREAM_FILE: {b_result:?}"
    );
}

#[test]
fn feedback_is_two_runs_per_task_through_real_shell_reports_and_restart() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    let base = daemon.base_url();
    let mut review = task_node("review", "touch reviewed; printf 'fix the parser\\n'");
    review["exits"] = json!([{ "to": "implement", "check": "test ! -f fixed", "max_rounds": 2 }]);
    let draft = json!({
        "name": "feedback-rounds", "scope": "demo",
        "nodes": [task_node("implement", "if test -f reviewed; then touch fixed; cat \"$FACTORY_UPSTREAM_FILE\"; else printf 'initial work\\n'; fi"), review],
        "edges": [edge("review-work", "implement", "review")]
    });
    let created = expect_ok(&format!("{base}/api/workflows"), &post(&format!("{base}/api/workflows"), &draft));
    let workflow = created["workflow"]["id"].as_str().unwrap();
    let started = expect_ok(&format!("{base}/api/workflows/{workflow}/run"),
        &post(&format!("{base}/api/workflows/{workflow}/run"), &json!({})));
    let workflow_run = started["run"]["id"].as_str().unwrap();
    let finished = wait_for("feedback rounds to settle", Duration::from_secs(45), || {
        let run = run_status(&base, workflow_run);
        matches!(run["status"].as_str(), Some("done" | "failed" | "cancelled")).then_some(run)
    });
    assert_eq!(finished["status"], "done", "{finished}");
    let original_tasks = tasks(&base);
    assert_eq!(original_tasks.len(), 2, "feedback must not clone tasks: {original_tasks:?}");
    for task in &original_tasks {
        assert_eq!(task["runs"], 2);
        assert_eq!(task["status"], "done");
        assert!(!task["title"].as_str().unwrap().contains("rework"));
        let task_id = task["id"].as_str().unwrap();
        let history = expect_ok(&format!("{base}/api/tasks/{task_id}/runs"),
            &get(&format!("{base}/api/tasks/{task_id}/runs")));
        let runs = history["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 2);
        let second = runs.iter().find(|run| run["attempt"] == 2).unwrap();
        assert_eq!(second["workflow_round"], 1);
        assert_eq!(second["task_id"], task["id"]);
        if task["title"] == "implement" {
            assert!(second["feedback"]["feedback"].as_str().unwrap().contains("fix the parser"));
            assert!(second["result"].as_str().unwrap().contains("fix the parser"));
            assert!(second["result"].as_str().unwrap().contains("review sent this work back"));
        }
        let node = finished["nodes"].as_array().unwrap().iter().find(|node| node["task_id"] == task["id"]).unwrap();
        assert_eq!(node["attempts"].as_array().unwrap().len(), 2);
        assert!(node.get("superseded_task_ids").is_none());
    }
    daemon.sigterm();
    daemon.spawn();
    assert_eq!(run_status(&base, workflow_run)["status"], "done");
    let recovered_tasks = tasks(&base);
    for task in original_tasks {
        assert!(recovered_tasks.iter().any(|recovered| recovered["id"] == task["id"] && recovered["runs"] == 2));
    }
}

/// The real proof against the pty: a command over 1100 bytes -- comfortably
/// past the 1024-byte canonical-mode limit (`MAX_CANON`) that a typed line
/// this long would have been silently cut off by -- still reaches `done`,
/// because `ShellAgent::prompt` only ever types a short `. '<script path>'`
/// regardless of how long the instructions are.
#[test]
fn a_shell_instruction_over_eleven_hundred_bytes_still_reaches_done() {
    if missing_prerequisites() {
        return;
    }

    let daemon = provision();
    let base = daemon.base_url();

    let payload = "y".repeat(1150);
    let instructions = format!("printf '%s\\n' '{payload}'");
    assert!(instructions.len() > 1100, "the instruction really is the long case: {}", instructions.len());

    let draft = json!({
        "name": "long-instruction",
        "scope": "demo",
        "nodes": [task_node("solo", &instructions)],
        "edges": [],
    });
    let created = expect_ok(
        &format!("{base}/api/workflows"),
        &post(&format!("{base}/api/workflows"), &draft),
    );
    let workflow_id = created["workflow"]["id"].as_str().unwrap().to_string();

    let started = expect_ok(
        &format!("{base}/api/workflows/{workflow_id}/run"),
        &post(&format!("{base}/api/workflows/{workflow_id}/run"), &json!({})),
    );
    let run_id = started["run"]["id"].as_str().unwrap().to_string();

    let finished = wait_for("the long-instruction run to finish", Duration::from_secs(30), || {
        let run = run_status(&base, &run_id);
        matches!(run["status"].as_str(), Some("done") | Some("failed") | Some("cancelled"))
            .then_some(run)
    });
    assert_eq!(
        finished["status"], "done",
        "an instruction over 1100 bytes must still reach done via a real pty: {finished}"
    );

    let all_tasks = tasks(&base);
    let task = all_tasks
        .iter()
        .find(|t| t["workflow_origin"]["workflow_run_id"].as_str() == Some(run_id.as_str()))
        .unwrap();
    let result = task["result"].as_str().unwrap_or_default();
    assert!(
        result.contains(&payload),
        "the long stdout should have made it through whole (result is {} bytes)",
        result.len()
    );
}

/// `#468` against a real herdr: a run's session is in Live under its agent
/// while it goes, its state follows the pane, the event an open page waits
/// for comes by itself, and it is gone when the run ends. A session somebody
/// started by hand is in Unassigned. Irrlicht is not there until a made-up
/// label says so.
#[test]
fn a_runs_session_is_observed_live_and_one_started_by_hand_is_unassigned() {
    if missing_prerequisites() {
        return;
    }
    let daemon = provision();
    let base = daemon.base_url();
    let herdr = |args: &[&str]| -> Value {
        let out = scrub(&mut Command::new(&daemon.herdr.bin), &daemon.herdr.session).args(args).output().expect("run herdr");
        assert!(out.status.success(), "herdr {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap_or_default()
    };
    let observe = |query: &str| {
        let url = format!("{base}/api/observe{query}");
        expect_ok(&url, &get(&url))["report"].clone()
    };
    let rows = |report: &Value, list: &str| report[list].as_array().cloned().unwrap_or_default();
    let missing = |report: &Value, what: &str| rows(report, "missing").iter().any(|m| m["what"] == what);
    // Herdr sees no agent in a shell pane, so the test says in its place what
    // a harness's own hook would.
    let agent_is = |pane: &str, state: &str| {
        herdr(&["pane", "report-agent", pane, "--source", "e2e", "--agent", "claude", "--state", state]);
    };

    // Everything the daemon pushes, as an open page hears it.
    let heard = daemon.root.join("events.log");
    struct Watching(Child);
    impl Drop for Watching {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let watching = scrub(&mut Command::new(&daemon.factory_bin), &daemon.herdr.session)
        .arg("--root")
        .arg(&daemon.root)
        .args(["--json", "watch"])
        .stdout(Stdio::from(std::fs::File::create(&heard).unwrap()))
        .stderr(Stdio::null())
        .spawn()
        .expect("run factory watch");
    let _watching = Watching(watching);
    let pushes = || std::fs::read_to_string(&heard).unwrap_or_default().matches("sessions_observed").count();
    // A program that never ran before can take seconds to start, and nobody
    // hears what was said until then. So something is said until it is heard.
    wait_for("somebody to listen", Duration::from_secs(60), || {
        post(
            &format!("{base}/api/tasks"),
            &json!({ "estimate_seconds": 60, "title": "Knock", "scope": "demo", "agent": "shell", "instructions": "true" }),
        );
        std::fs::metadata(&heard).is_ok_and(|log| log.len() > 0).then(|| json!(true))
    });
    // How many came, once none follows what was done before.
    let settled = || loop {
        let so_far = pushes();
        std::thread::sleep(Duration::from_secs(2));
        if pushes() == so_far {
            return so_far;
        }
    };

    let report = observe("");
    assert_eq!((rows(&report, "live").len(), rows(&report, "unassigned").len()), (0, 0), "{report}");

    let may_end = daemon.root.join("may-end");
    let created = expect_ok(
        "create",
        &post(
            &format!("{base}/api/tasks"),
            &json!({
                "estimate_seconds": 60, "title": "Sort the shelves", "scope": "demo", "agent": "shell", "worktree": false,
                "instructions": format!("until [ -e '{}' ]; do sleep 0.2; done; echo sorted", may_end.display()),
            }),
        ),
    );
    let task = created["task"]["id"].as_str().unwrap().to_string();
    expect_ok("run", &post(&format!("{base}/api/tasks/{task}/run"), &json!({})));
    let row = wait_for("the run's session in Live", Duration::from_secs(30), || rows(&observe(""), "live").first().cloned());
    assert_eq!((&row["scope"], &row["agent"], &row["task"], &row["owner_from"]), (&json!("demo"), &json!("shell"), &json!(task), &json!("record")), "{row}");
    assert_eq!((&row["task_title"], &row["sandboxed"]), (&json!("Sort the shelves"), &json!(false)));
    let pane = row["handle"].as_str().unwrap().to_string();

    // What L3 wrote on the pane, as any other program reads it there.
    let labels = herdr(&["pane", "get", &pane]).pointer("/result/pane/tokens").cloned().unwrap_or_default();
    assert_eq!(
        labels,
        json!({ "owner_system": "factory", "owner_scope": "demo", "owner_agent": "shell", "owner_run": row["run"] }),
    );

    let live_state = |wanted: &str| {
        wait_for(&format!("the run's session to be {wanted}"), Duration::from_secs(20), || {
            rows(&observe(""), "live").into_iter().find(|row| row["state"] == wanted)
        })
    };
    agent_is(&pane, "working");
    let row = live_state("working");
    assert_eq!((&row["from"]["state"], &row["harness"]), (&json!("herdr"), &json!("claude")), "{row}");
    let report = observe("");
    assert!(missing(&report, "hints") && missing(&report, "elsewhere"), "without Irrlicht the page says so: {report}");

    // A change comes by itself: nothing is asked between the two counts.
    let before = settled();
    agent_is(&pane, "blocked");
    wait_for("the daemon to say that something changed", Duration::from_secs(10), || (pushes() > before).then(|| json!(true)));
    let row = live_state("blocked");
    assert!(row["since"]["at"].is_string() && row["since"]["at_least"].is_null(), "seen from its beginning: {row}");
    assert!(row["unknown"]["cost"].is_string(), "no usage source here, and it says why: {row}");

    // Started by hand, in a folder of its own.
    let folder = daemon.root.join("by-hand");
    std::fs::create_dir_all(&folder).unwrap();
    let opened = herdr(&["workspace", "create", "--cwd", folder.to_str().unwrap(), "--label", "by-hand", "--no-focus"]);
    let by_hand = opened.pointer("/result/root_pane/pane_id").and_then(Value::as_str).unwrap_or_else(|| panic!("{opened}")).to_string();
    agent_is(&by_hand, "idle");
    let row = wait_for("the session started by hand", Duration::from_secs(20), || rows(&observe(""), "unassigned").first().cloned());
    assert_eq!((&row["handle"], &row["agent"], &row["scope"], &row["state"]), (&json!(by_hand), &Value::Null, &json!("demo"), &json!("idle")), "{row}");
    assert!(row["folder"].as_str().unwrap().ends_with("/by-hand"), "{row}");

    // Labels as Irrlicht will write them (ingo-eichhorst/Irrlicht#2373).
    herdr(&["pane", "report-metadata", &by_hand, "--source", "irrlicht", "--token", "irr_state=waiting",
        "--token", "irr_reason=permission_prompt", "--token", "irr_cost_usd=1.25"]);
    let row = wait_for("Irrlicht's word", Duration::from_secs(20), || {
        rows(&observe("?scope=demo"), "unassigned").into_iter().find(|row| row["state"] == "blocked")
    });
    assert_eq!((&row["reason"], &row["cost_usd"], &row["from"]["cost"]), (&json!("permission_prompt"), &json!(1.25), &json!("irrlicht")), "{row}");
    assert!(!missing(&observe(""), "hints"));

    // The same over the CLI.
    let out = scrub(&mut Command::new(&daemon.factory_bin), &daemon.herdr.session)
        .arg("--root")
        .arg(&daemon.root)
        .arg("observe")
        .output()
        .expect("run factory observe");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("demo/shell") && text.contains(&by_hand) && text.contains("(permission_prompt)"), "{text}");

    std::fs::write(&may_end, "").unwrap();
    wait_for("the run's session to be gone from Live", Duration::from_secs(30), || rows(&observe(""), "live").is_empty().then(|| json!(true)));
}

/// A local stand-in for Telegram's Bot API (`#337`): it records every call
/// and answers each with a fresh message id. No real Telegram traffic, ever.
struct FakeBotApi {
    port: u16,
    calls: std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>,
}

impl FakeBotApi {
    fn start() -> Self {
        use std::io::BufRead;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the fake Bot API");
        let port = listener.local_addr().unwrap().port();
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = calls.clone();
        std::thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                if reader.read_line(&mut first).is_err() {
                    continue;
                }
                let path = first.split_whitespace().nth(1).unwrap_or_default().to_string();
                let (mut length, mut expect) = (0usize, false);
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).is_err() || line.trim_end().is_empty() {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(v) = lower.strip_prefix("content-length:") {
                        length = v.trim().parse().unwrap_or(0);
                    }
                    expect |= lower.starts_with("expect:");
                }
                if expect {
                    let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                }
                let mut body = vec![0; length];
                if reader.read_exact(&mut body).is_err() {
                    continue;
                }
                seen.lock().unwrap().push((path, body));
                let json = format!(r#"{{"ok":true,"result":{{"message_id":{}}}}}"#, n + 1);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                    json.len()
                );
            }
        });
        Self { port, calls }
    }

    fn calls(&self) -> Vec<(String, Vec<u8>)> {
        self.calls.lock().unwrap().clone()
    }
}

fn entries(base: &str, id: &str) -> Vec<Value> {
    let url = format!("{base}/api/tasks/{id}/entries");
    expect_ok(&url, &get(&url))["entries"].as_array().cloned().unwrap_or_default()
}

/// `#337`'s acceptance, end to end: a *scheduled* shell task the owner gave
/// `deliver: owner-telegram` sends its summary and a 1.7 MB HTML report
/// through the real `factory notify` -- the callback binary, its
/// `FACTORY_TOKEN`, the daemon reading the bot token from the secrets
/// catalogue and sending with `curl` -- to a fake Bot API, with nobody in the
/// loop. Its next scheduled run sends the same message and is skipped as a
/// repeat. A task without the approval is refused, and every outcome is on
/// the run's journal with the channel, sizes and hashes, never the text.
#[test]
fn a_scheduled_task_with_standing_approval_delivers_to_a_fake_bot_api_and_one_without_is_refused() {
    if missing_prerequisites() {
        return;
    }
    const TOKEN: &str = "123456:E2E-not-a-real-token";
    const CHAT: &str = "777000777";
    let bot = FakeBotApi::start();
    let mut daemon = provision();
    daemon.sigterm();
    let token_file = daemon.root.join(".factory/bot-token");
    std::fs::write(&token_file, TOKEN).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["secrets"] = serde_yaml_ng::to_value(json!([
        {"name": "telegram-bot-token", "kind": "token", "source": {"from": "file", "path": token_file.display().to_string()}, "expires": "never"}
    ]))
    .unwrap();
    config["channels"] = serde_yaml_ng::to_value(json!([{
        "name": "owner-telegram", "kind": "telegram",
        "token": {"secret": "telegram-bot-token"},
        "chat": {"from": "command", "run": format!("printf {CHAT}")},
        "api": format!("http://127.0.0.1:{}", bot.port),
    }]))
    .unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    daemon.spawn();
    let base = daemon.base_url();

    std::fs::create_dir_all(daemon.root.join("out")).unwrap();
    let mut html = b"<!doctype html><title>Konferenz-Radar</title><p>E2E-MARKER".to_vec();
    html.extend(std::iter::repeat_n(b'r', 1_700_000));
    std::fs::write(daemon.root.join("out/radar.html"), &html).unwrap();
    let summary = "Konferenz-Radar: 2 neue CFPs";
    let instructions = format!("\"$FACTORY_BIN\" notify owner-telegram '{summary}' --file out/radar.html");

    // Created by the owner (no token over HTTP), on a schedule.
    let url = format!("{base}/api/tasks");
    let approved = expect_ok(&url, &post(&url, &json!({
        "estimate_seconds": 600, "title": "Konferenz-Radar", "scope": "demo", "agent": "shell", "worktree": false,
        "instructions": instructions, "schedule": {"every": {"seconds": 2}}, "deliver": "owner-telegram",
    })))["task"]["id"].as_str().unwrap().to_string();
    assert!(entries(&base, &approved).iter().any(|e| e["kind"] == "delivery_approved"));

    let sent = wait_for("the scheduled run's delivery", Duration::from_secs(60), || {
        entries(&base, &approved).into_iter().find(|e| e["kind"] == "notify_sent")
    });
    assert_eq!(sent["data"]["approval"], "task");
    assert_eq!(sent["data"]["files"][0]["bytes"], html.len());
    let calls = bot.calls();
    assert_eq!(calls.len(), 2, "one message, one document: {:?}", calls.iter().map(|c| &c.0).collect::<Vec<_>>());
    assert_eq!(calls[0].0, format!("/bot{TOKEN}/sendMessage"));
    assert_eq!(calls[1].0, format!("/bot{TOKEN}/sendDocument"));
    let has = |body: &[u8], needle: &[u8]| body.windows(needle.len()).any(|w| w == needle);
    assert!(has(&calls[0].1, CHAT.as_bytes()) && has(&calls[0].1, summary.as_bytes()));
    assert!(has(&calls[1].1, &html), "the report arrives whole");

    // The schedule fires again; the identical message is not sent twice.
    wait_for("the next scheduled run's repeat", Duration::from_secs(60), || {
        entries(&base, &approved).into_iter().find(|e| e["kind"] == "notify_skipped")
    });
    assert_eq!(bot.calls().len(), 2, "a repeating schedule does not spam");
    let journal = serde_json::to_string(&entries(&base, &approved)).unwrap();
    for secret in [summary, TOKEN, CHAT, "E2E-MARKER"] {
        assert!(!journal.contains(secret), "the journal must not carry {secret:?}");
    }
    let pause = format!("{base}/api/tasks/{approved}");
    let _ = raw_request("PATCH", &pause, Some(&json!({"patch": {"schedule_paused": true}})));

    // No approval: refused, journaled on the run, nothing reaches the Bot API.
    let refused = expect_ok(&url, &post(&url, &json!({
        "estimate_seconds": 600, "title": "Unapproved", "scope": "demo", "agent": "shell", "worktree": false,
        "instructions": format!("\"$FACTORY_BIN\" notify owner-telegram 'should not go'"),
    })))["task"]["id"].as_str().unwrap().to_string();
    let start = format!("{base}/api/tasks/{refused}/run");
    expect_ok(&start, &post(&start, &json!({})));
    let entry = wait_for("the unapproved send's refusal", Duration::from_secs(60), || {
        entries(&base, &refused).into_iter().find(|e| e["kind"] == "notify_refused")
    });
    assert!(entry["run_id"].is_string(), "journaled on the run: {entry}");
    assert_eq!(bot.calls().len(), 2);
}

/// Exercise the live L6 service through both public transports with actual
/// process evidence. With no usage source even a shell run's usage is unknown,
/// never guessed free cost.
#[test]
fn budget_service_rereads_intent_after_shell_completion_and_restart() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    let base = daemon.base_url();
    let config: serde_yaml_ng::Value = serde_yaml_ng::from_str(
        &std::fs::read_to_string(daemon.root.join(".factory/config.yaml")).unwrap(),
    )
    .unwrap();
    let scope_id = config["scope"]["id"].as_str().unwrap();
    let limits = daemon.root.join(".factory/budgets/limits.yaml");
    std::fs::create_dir_all(limits.parent().unwrap()).unwrap();
    let write_limit = |cap: u32| {
        let catalogue = json!({"version": 1, "scopes": {scope_id: {"monthly_usd": cap}}});
        std::fs::write(&limits, serde_yaml_ng::to_string(&catalogue).unwrap()).unwrap();
    };
    write_limit(10);
    let url = format!("{base}/api/budget?scope=demo");
    let report = || expect_ok(&url, &get(&url))["report"].clone();
    let before = report();
    assert_eq!(before["budgets"][0]["id"], scope_id);
    assert_eq!(before["budgets"][0]["monthly_usd"], 10.0);
    assert_eq!(before["spend"]["total"]["runs"], 0);

    let workflow_url = format!("{base}/api/workflows");
    let created = expect_ok(
        &workflow_url,
        &post(
            &workflow_url,
            &json!({"name": "budget-smoke", "scope": "demo",
                "nodes": [task_node("budget", "printf 'budget smoke\\n'")], "edges": []}),
        ),
    );
    let workflow_id = created["workflow"]["id"].as_str().unwrap();
    let start_url = format!("{workflow_url}/{workflow_id}/run");
    let started = expect_ok(&start_url, &post(&start_url, &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    let finished = wait_for("budget shell run to settle", Duration::from_secs(30), || {
        let run = run_status(&base, run_id);
        matches!(run["status"].as_str(), Some("done" | "failed" | "cancelled"))
            .then_some(run)
    });
    assert_eq!(finished["status"], "done", "{finished}");
    let after = report();
    assert_eq!(after["spend"]["total"]["runs"], 1);
    assert_eq!(after["spend"]["total"]["runs_unknown"], 1);
    assert_eq!(after["budgets"][0]["assessment"]["state"], "unknown");

    write_limit(20);
    assert_eq!(report()["budgets"][0]["monthly_usd"], 20.0);
    daemon.sigterm();
    daemon.spawn();
    let recovered = report();
    assert_eq!(recovered["budgets"][0]["monthly_usd"], 20.0);
    assert_eq!(recovered["spend"]["total"], after["spend"]["total"]);
    assert_eq!(recovered["budgets"][0]["assessment"]["state"], "unknown");
    let output = Command::new(&daemon.factory_bin)
        .arg("--root")
        .arg(&daemon.root)
        .arg("--url")
        .arg(&base)
        .args(["--json", "budget", "--scope", "demo"])
        .env_remove("FACTORY_TOKEN")
        .env_remove("FACTORY_TASK_TOKEN")
        .env_remove("FACTORY_RUN_TOKEN")
        .env_remove("FACTORY_SOCKET")
        .env_remove("FACTORY_URL")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cli: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(cli["report"]["budgets"][0]["monthly_usd"], 20.0);
    assert_eq!(cli["report"]["spend"]["total"], recovered["spend"]["total"]);
    assert_eq!(cli["report"]["budgets"][0]["assessment"]["state"], "unknown");
}

#[test]
fn goals_service_uses_live_metrics_and_retains_manual_checkins_through_cli_and_restart() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    let base = daemon.base_url();
    let directory = daemon.root.join(".factory/goals");
    std::fs::create_dir_all(&directory).unwrap();
    let cycle = "cycle: {id: active, from: 2020-01-01, to: 2099-12-31}\nobjectives:\n  - id: ship\n    title: Ship\n    key_results:\n      - {id: manual, title: Manual, kind: committed, manual: true, baseline: 0, target: 1}\n      - {id: computed, title: Computed, kind: committed, metric: first_pass_yield, baseline: 0, target: 1}\n";
    std::fs::write(directory.join("active.yaml"), cycle).unwrap();
    let url = format!("{base}/api/goals?scope=demo&cycle=active");
    let report = || expect_ok(&url, &get(&url))["report"].clone();
    let before = report();
    assert!(before["report"]["objectives"][0]["key_results"][1]["value"].is_null());
    let workflow_url = format!("{base}/api/workflows");
    let created = expect_ok(
        &workflow_url,
        &post(
            &workflow_url,
            &json!({"name": "goals-smoke", "scope": "demo", "nodes": [task_node("goal", "printf 'goals smoke\\n'")], "edges": []}),
        ),
    );
    let workflow_id = created["workflow"]["id"].as_str().unwrap();
    let start_url = format!("{workflow_url}/{workflow_id}/run");
    let started = expect_ok(&start_url, &post(&start_url, &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    let finished = wait_for("Goals shell run to settle", Duration::from_secs(30), || {
        let run = run_status(&base, run_id);
        matches!(
            run["status"].as_str(),
            Some("done" | "failed" | "cancelled")
        )
        .then_some(run)
    });
    assert_eq!(finished["status"], "done", "{finished}");
    assert_eq!(
        report()["report"]["objectives"][0]["key_results"][1]["value"],
        1.0
    );
    let checkins_url = format!("{base}/api/goals/checkins");
    expect_ok(
        &checkins_url,
        &post(
            &checkins_url,
            &json!({"kr": "ship/manual", "value": 0.5, "confidence": 7, "note": "first"}),
        ),
    );
    let cli = |args: &[&str]| {
        Command::new(&daemon.factory_bin)
            .arg("--root")
            .arg(&daemon.root)
            .arg("--url")
            .arg(&base)
            .arg("--json")
            .args(args)
            .env_remove("FACTORY_TOKEN")
            .env_remove("FACTORY_TASK_TOKEN")
            .env_remove("FACTORY_RUN_TOKEN")
            .env_remove("FACTORY_SOCKET")
            .env_remove("FACTORY_URL")
            .output()
            .unwrap()
    };
    let output = cli(&[
        "goals",
        "checkin",
        "ship/manual",
        "--value",
        "1",
        "--confidence",
        "8",
        "--note",
        "second",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let checkin: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(checkin["checkin"]["value"], 1.0);
    let after = report();
    assert_eq!(
        after["checkins"]["ship/manual"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        after["report"]["objectives"][0]["key_results"][0]["confidence"],
        8
    );
    let (status, _) = raw_request(
        "POST",
        &checkins_url,
        Some(&json!({"kr": "ship/manual", "value": 1, "confidence": 11})),
    )
    .unwrap();
    assert_eq!(status, 400);
    std::fs::write(
        directory.join("active.yaml"),
        cycle
            .replace("title: Ship", "title: Updated")
            .replacen("target: 1", "target: 2", 1),
    )
    .unwrap();
    let changed = report();
    assert_eq!(changed["report"]["objectives"][0]["title"], "Updated");
    assert_eq!(
        changed["report"]["objectives"][0]["key_results"][0]["score"],
        0.5
    );
    daemon.sigterm();
    daemon.spawn();
    let restarted = report();
    assert_eq!(restarted["checkins"], after["checkins"]);
    assert_eq!(
        restarted["report"]["objectives"][0]["key_results"][1]["value"],
        1.0
    );
    // Build a fresh CLI invocation after restart rather than keeping any
    // service/metric state in the test client.
    let output = Command::new(&daemon.factory_bin)
        .arg("--root")
        .arg(&daemon.root)
        .arg("--url")
        .arg(&base)
        .args([
            "--json", "goals", "status", "--scope", "demo", "--cycle", "active",
        ])
        .env_remove("FACTORY_TOKEN")
        .env_remove("FACTORY_TASK_TOKEN")
        .env_remove("FACTORY_RUN_TOKEN")
        .env_remove("FACTORY_SOCKET")
        .env_remove("FACTORY_URL")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let restored: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(restored["report"]["checkins"], restarted["checkins"]);
    assert_eq!(
        restored["report"]["report"]["objectives"][0]["key_results"][0]["score"],
        0.5
    );
}

#[test]
fn policy_intent_rereads_catalogues_and_receipts_after_shell_completion_and_restart() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    daemon.sigterm();
    let config_path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    std::fs::write(&config_path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    let directory = daemon.root.join(".factory/policies");
    std::fs::create_dir_all(&directory).unwrap();
    let catalogue = "framework: cra\ntitle: CRA\nkind: regulation\ncontrols:\n  - {id: a, title: Knowledge, evidence: [{check: knowledge}]}\n  - {id: b, title: Attestation, evidence: [{check: attestation}]}\n";
    std::fs::write(directory.join("cra.yaml"), catalogue).unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let metrics_url = format!("{base}/api/metrics?ids=compliance.cra&scope=demo");
    let current = || {
        expect_ok(&metrics_url, &get(&metrics_url))["values"][0]["value"]
            .as_f64()
            .unwrap()
    };
    assert_eq!(current(), 0.0);
    let cli_root = daemon.root.clone();
    let cli_factory = daemon.factory_bin.clone();
    let cli = |args: &[&str]| {
        let output = Command::new(&cli_factory)
            .arg("--root")
            .arg(&cli_root)
            .arg("--url")
            .arg(&base)
            .arg("--json")
            .args(args)
            .env_remove("FACTORY_TOKEN")
            .env_remove("FACTORY_TASK_TOKEN")
            .env_remove("FACTORY_RUN_TOKEN")
            .env_remove("FACTORY_SOCKET")
            .env_remove("FACTORY_URL")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    let attested = cli(&[
        "policy",
        "attest",
        "cra/b",
        "--scope",
        "demo",
        "--evidence",
        "QA evidence",
        "--expires",
        "3d",
    ]);
    let attestation_id = attested["attestation"]["id"].as_str().unwrap().to_string();
    assert_eq!(current(), 0.5);
    let knowledge = daemon.root.join(".factory/knowledge");
    std::fs::create_dir_all(&knowledge).unwrap();
    std::fs::write(
        knowledge.join("qa.md"),
        "---\ntags: [control/cra/a]\n---\n# Evidence\n",
    )
    .unwrap();
    assert_eq!(current(), 1.0);
    let policy_url = format!("{base}/api/policy?scope=demo");
    let board = expect_ok(&policy_url, &get(&policy_url));
    assert_eq!(
        board["report"]["rows"][0]["statuses"][0]["status"],
        "satisfied"
    );
    assert_eq!(
        board["report"]["rows"][0]["statuses"][1]["status"],
        "attested"
    );
    // A new authored control counts immediately, not only after a reload.
    std::fs::write(
        directory.join("cra.yaml"),
        format!("{catalogue}  - {{id: c, title: Missing, evidence: [{{check: knowledge}}]}}\n"),
    )
    .unwrap();
    assert!((current() - 2.0 / 3.0).abs() < f64::EPSILON);
    let workflow_url = format!("{base}/api/workflows");
    let created = expect_ok(
        &workflow_url,
        &post(
            &workflow_url,
            &json!({"name": "policy-intent-smoke", "scope": "demo", "nodes": [task_node("intent", "printf 'policy intent smoke\\n'")], "edges": []}),
        ),
    );
    let start_url = format!(
        "{workflow_url}/{}/run",
        created["workflow"]["id"].as_str().unwrap()
    );
    let started = expect_ok(&start_url, &post(&start_url, &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    let finished = wait_for(
        "policy intent shell run to settle",
        Duration::from_secs(30),
        || {
            let run = run_status(&base, run_id);
            matches!(
                run["status"].as_str(),
                Some("done" | "failed" | "cancelled")
            )
            .then_some(run)
        },
    );
    assert_eq!(finished["status"], "done", "{finished}");
    assert!((current() - 2.0 / 3.0).abs() < f64::EPSILON);
    cli(&[
        "policy",
        "withdraw",
        &attestation_id,
        "--reason",
        "QA withdrawal",
    ]);
    assert!((current() - 1.0 / 3.0).abs() < f64::EPSILON);
    daemon.sigterm();
    daemon.spawn();
    assert!((current() - 1.0 / 3.0).abs() < f64::EPSILON);
    let restored = cli(&["metrics", "--scope", "demo", "compliance.cra"]);
    assert!((restored["values"][0]["value"].as_f64().unwrap() - current()).abs() < f64::EPSILON);
    let detail_url = format!("{base}/api/policy/controls/cra/b?scope=demo");
    let detail = expect_ok(&detail_url, &get(&detail_url));
    assert_eq!(detail["detail"]["attestations"][0]["id"], attestation_id);
    assert!(detail["detail"]["attestations"][0]["withdrawn"].is_object());
}

#[test]
fn policy_service_uses_live_l5_check_results_and_maps_real_reported_runs_after_restart() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    daemon.sigterm();
    let config_path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    std::fs::write(config_path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    let directory = daemon.root.join(".factory/policies");
    std::fs::create_dir_all(&directory).unwrap();
    let catalogue = "framework: cra\ntitle: CRA\nkind: regulation\ncontrols:\n  - {id: plant, title: Plant, evidence: [{check: task, task: policy-proof}]}\n  - {id: mapped, title: Mapped, maps_to: [cra/plant], evidence: [{check: knowledge}]}\n";
    std::fs::write(directory.join("cra.yaml"), catalogue).unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let board_url = format!("{base}/api/policy?scope=demo");
    let detail_url = format!("{base}/api/policy/controls/cra/mapped?scope=demo");
    let first = expect_ok(&board_url, &get(&board_url));
    assert!(first["report"]["rows"][0]["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .all(|status| status["status"] == "open"));
    let workflows_url = format!("{base}/api/workflows");
    let created = expect_ok(
        &workflows_url,
        &post(
            &workflows_url,
            &json!({"name":"policy-service-proof", "scope":"demo", "nodes":[task_node("policy-proof", "printf 'policy service proof\\n'")], "edges":[]}),
        ),
    );
    let start_url = format!(
        "{workflows_url}/{}/run",
        created["workflow"]["id"].as_str().unwrap()
    );
    let started = expect_ok(&start_url, &post(&start_url, &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    let finished = wait_for(
        "reported policy service proof",
        Duration::from_secs(30),
        || {
            let run = run_status(&base, run_id);
            matches!(
                run["status"].as_str(),
                Some("done" | "failed" | "cancelled")
            )
            .then_some(run)
        },
    );
    assert_eq!(finished["status"], "done", "{finished}");
    let current = expect_ok(&board_url, &get(&board_url));
    assert!(
        current["report"]["rows"][0]["statuses"]
            .as_array()
            .unwrap()
            .iter()
            .all(|status| status["status"] == "satisfied"),
        "{current}"
    );
    let detail = expect_ok(&detail_url, &get(&detail_url));
    assert_eq!(detail["detail"]["status"]["status"], "satisfied");
    assert!(detail["detail"]["refs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reference| reference["kind"] == "run"));
    std::fs::write(
        directory.join("cra.yaml"),
        catalogue.replace("title: Mapped", "title: Updated"),
    )
    .unwrap();
    assert_eq!(
        expect_ok(&detail_url, &get(&detail_url))["detail"]["title"],
        "Updated"
    );
    daemon.sigterm();
    daemon.spawn();
    let restored = expect_ok(&detail_url, &get(&detail_url));
    assert_eq!(restored["detail"]["status"]["status"], "satisfied");
    assert_eq!(restored["detail"]["refs"], detail["detail"]["refs"]);
}

#[test]
fn waiting_restart_repeatedly_retains_dispatch_and_completion_evidence() {
    if missing_prerequisites() {
        return;
    }
    fn redact(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.retain(|key, _| !key.to_ascii_lowercase().contains("token"));
                for child in map.values_mut() {
                    redact(child);
                }
            }
            Value::Array(values) => {
                for child in values {
                    redact(child);
                }
            }
            Value::String(text)
                if text.contains("--token") || text.contains("FACTORY_RUN_TOKEN") =>
            {
                *text = "<redacted reporting command>".into()
            }
            _ => {}
        }
    }
    for trial in 0..8 {
        let mut daemon = provision();
        let base = daemon.base_url();
        let release = daemon.root.join("release-parent");
        let instruction = format!(
            "while ! test -f '{}'; do sleep 0.1; done; printf 'bound at dispatch\\n'",
            release.display()
        );
        let url = format!("{base}/api/workflows");
        let created = expect_ok(
            &url,
            &post(
                &url,
                &json!({"name":"waiting", "scope":"demo", "nodes":[task_node("parent", &instruction), task_node("child", "cat \"$FACTORY_UPSTREAM_FILE\"")], "edges":[edge("parent-child", "parent", "child")]}),
            ),
        );
        let start_url = format!("{url}/{}/run", created["workflow"]["id"].as_str().unwrap());
        let started = expect_ok(&start_url, &post(&start_url, &json!({})));
        let run_id = started["run"]["id"].as_str().unwrap();
        let initial = tasks(&base);
        let parent = initial
            .iter()
            .find(|task| task["title"] == "parent")
            .unwrap();
        let child = initial
            .iter()
            .find(|task| task["title"] == "child")
            .unwrap();
        assert_eq!(child["after"], json!([parent["id"]]));
        let (_, refusal) = raw_request(
            "POST",
            &format!("{base}/api/tasks/{}/run", child["id"].as_str().unwrap()),
            Some(&json!({})),
        )
        .unwrap();
        assert!(refusal.contains("override-wait"));
        wait_for("parent launch", Duration::from_secs(15), || {
            tasks(&base)
                .into_iter()
                .find(|task| task["id"] == parent["id"] && task["status"] == "running")
        });
        daemon.sigterm();
        daemon.spawn();
        std::fs::write(&release, b"released").unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let final_run = loop {
            let run = run_status(&base, run_id);
            if run["status"] == "done" || Instant::now() >= deadline {
                break run;
            }
            std::thread::sleep(Duration::from_millis(150));
        };
        if final_run["status"] != "done" {
            let mut observations =
                json!({"trial":trial, "workflow_run": final_run, "tasks": tasks(&base)});
            for task in [&parent, &child] {
                let id = task["id"].as_str().unwrap();
                for suffix in ["runs", "entries", "output"] {
                    let url = format!("{base}/api/tasks/{id}/{suffix}");
                    if let Some((code, body)) = raw_request("GET", &url, None) {
                        observations[format!("{}-{suffix}", task["title"].as_str().unwrap())] = json!({"http":code, "body":serde_json::from_str::<Value>(&body).unwrap_or(Value::String(body))});
                    }
                }
            }
            redact(&mut observations);
            eprintln!(
                "WAITING_RESTART_OBSERVATIONS {}",
                serde_json::to_string_pretty(&observations).unwrap()
            );
            let log = std::fs::read_to_string(daemon.root.join("daemon.log")).unwrap_or_default();
            for line in log
                .lines()
                .rev()
                .take(100)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                if !line.to_ascii_lowercase().contains("token") {
                    eprintln!("DAEMON {line}");
                }
            }
        }
        assert_eq!(
            final_run["status"], "done",
            "trial {trial} failed after restart; diagnostics above"
        );
        eprintln!("waiting restart trial {trial} completed");
    }
}

#[test]
fn policy_clock_owner_reads_confirmed_intake_and_keeps_receipts_through_real_restart() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    daemon.sigterm();
    let config_path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    std::fs::write(config_path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    let directory = daemon.root.join(".factory/policies");
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("cra.yaml"), "framework: cra\ntitle: CRA\nkind: regulation\ncontrols:\n  - {id: art-14, title: Reporting, evidence: [{check: attestation}]}\n").unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let workflows_url = format!("{base}/api/workflows");
    let created = expect_ok(
        &workflows_url,
        &post(
            &workflows_url,
            &json!({"name":"clock-owner-proof", "scope":"demo", "nodes":[task_node("clock-proof", "printf 'clock owner proof\\n'")], "edges":[]}),
        ),
    );
    let start_url = format!(
        "{workflows_url}/{}/run",
        created["workflow"]["id"].as_str().unwrap()
    );
    let started = expect_ok(&start_url, &post(&start_url, &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    let finished = wait_for(
        "reported clock-owner proof",
        Duration::from_secs(30),
        || {
            let run = run_status(&base, run_id);
            matches!(
                run["status"].as_str(),
                Some("done" | "failed" | "cancelled")
            )
            .then_some(run)
        },
    );
    assert_eq!(finished["status"], "done", "{finished}");
    let clock_url = format!("{base}/api/policy/clock?scope=demo");
    assert!(expect_ok(&clock_url, &get(&clock_url))["clock"]["items"]
        .as_array()
        .unwrap()
        .is_empty());
    let intake_url = format!("{base}/api/intake");
    let intake = expect_ok(
        &intake_url,
        &post(
            &intake_url,
            &json!({"title":"QA-only security report", "scope":"demo", "security":true}),
        ),
    );
    let item_id = intake["task"]["id"].as_str().unwrap();
    let awareness = intake["task"]["intake"]["received_at"].clone();
    let confirm_url = format!("{intake_url}/{item_id}/security");
    expect_ok(
        &confirm_url,
        &post(
            &confirm_url,
            &json!({"verdict":"confirm", "evidence":"own isolated QA fixture"}),
        ),
    );
    let first = expect_ok(&clock_url, &get(&clock_url));
    assert_eq!(first["clock"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["clock"]["items"][0]["awareness_at"], awareness);
    assert_eq!(first["clock"]["items"][0]["item"]["item"], item_id);
    assert_eq!(
        first["clock"]["items"][0]["deadlines"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let attest_url = format!("{base}/api/policy/attestations");
    let item = format!("report:{item_id}");
    let available = chrono::Utc::now() - chrono::Duration::hours(1);
    let corrective_body = json!({"control":"cra/art-14", "scope":"demo", "evidence":"QA corrective evidence", "expires":"3d", "corrective_item":item, "available_at":available});
    let anchor = expect_ok(&attest_url, &post(&attest_url, &corrective_body));
    let anchor_id = anchor["attestation"]["id"].as_str().unwrap().to_owned();
    let current = expect_ok(&clock_url, &get(&clock_url));
    assert_eq!(
        current["clock"]["items"][0]["corrective_measure"]["attestation"],
        anchor_id
    );
    assert_eq!(
        current["clock"]["items"][0]["deadlines"][2]["due_at"],
        serde_json::to_value(available + chrono::Duration::days(14)).unwrap()
    );
    let submission_body = json!({"control":"cra/art-14", "scope":"demo", "evidence":"QA final notice", "expires":"3d", "clock_item":item, "deadline":"final_report"});
    let submitted = expect_ok(&attest_url, &post(&attest_url, &submission_body));
    let submitted_id = submitted["attestation"]["id"].as_str().unwrap().to_owned();
    let (_, refused) = raw_request("POST", &attest_url, Some(&submission_body)).unwrap();
    assert!(
        refused.contains("already has a live submission"),
        "{refused}"
    );
    daemon.sigterm();
    daemon.spawn();
    let restored = expect_ok(&clock_url, &get(&clock_url));
    assert_eq!(restored["clock"]["items"][0]["awareness_at"], awareness);
    assert_eq!(
        restored["clock"]["items"][0]["corrective_measure"]["attestation"],
        anchor_id
    );
    assert_eq!(
        restored["clock"]["items"][0]["deadlines"][2]["state"],
        "met"
    );
    assert_eq!(
        restored["clock"]["items"][0]["deadlines"][2]["submission"]["attestation"],
        submitted_id
    );
    let withdraw_url = format!("{attest_url}/{anchor_id}/withdraw?reason=incorrect");
    expect_ok(&withdraw_url, &post(&withdraw_url, &json!({})));
    let current = expect_ok(&clock_url, &get(&clock_url));
    assert_eq!(
        current["clock"]["items"][0]["deadlines"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(current["clock"]["items"][0]
        .get("corrective_measure")
        .is_none());
    daemon.sigterm();
    daemon.spawn();
    assert_eq!(
        expect_ok(&clock_url, &get(&clock_url))["clock"]["items"][0]["deadlines"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn scenarios_owner_reads_live_files_metrics_and_promotes_id_only_work_through_two_restarts() {
    if missing_prerequisites() {
        return;
    }
    let mut daemon = provision();
    daemon.sigterm();
    let config_path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    std::fs::write(config_path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    let policies = daemon.root.join(".factory/policies");
    std::fs::create_dir_all(policies.join("drafts")).unwrap();
    std::fs::write(policies.join("house.yaml"), "framework: house\ntitle: House\nkind: regulation\ncontrols:\n  - {id: base, title: Base, evidence: [{check: attestation}]}\n").unwrap();
    std::fs::write(policies.join("drafts/next.yaml"), "framework: next\ntitle: Next\nkind: regulation\ncontrols:\n  - {id: new, title: New, evidence: [{check: attestation}]}\n").unwrap();
    let scenarios = daemon.root.join(".factory/scenarios");
    std::fs::create_dir_all(&scenarios).unwrap();
    let scenario_path = scenarios.join("future.yaml");
    std::fs::write(&scenario_path, "name: future\ntitle: Future\npolicy: {add_frameworks: [next]}\ndrivers: {capacity_factor: '=2'}\nsignposts: [{metric: throughput_week, below: 99}]\n").unwrap();
    daemon.spawn();
    let base = daemon.base_url();
    let report_url = format!("{base}/api/scenarios?scope=demo");
    let read = || expect_ok(&report_url, &get(&report_url))["report"].clone();
    let throughput = |report: &Value| {
        report["baseline"]["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|metric| metric["id"] == "throughput_week")
            .unwrap()["value"]
            .clone()
    };
    assert_eq!(throughput(&read()), json!(0.0));
    let workflows = format!("{base}/api/workflows");
    let created = expect_ok(
        &workflows,
        &post(
            &workflows,
            &json!({"name":"scenarios-owner-proof", "scope":"demo", "nodes":[task_node("scenario-proof", "printf 'scenario owner proof\\n'")], "edges":[]}),
        ),
    );
    let start = format!(
        "{workflows}/{}/run",
        created["workflow"]["id"].as_str().unwrap()
    );
    let started = expect_ok(&start, &post(&start, &json!({})));
    let run_id = started["run"]["id"].as_str().unwrap();
    let done = wait_for("reported scenario proof", Duration::from_secs(30), || {
        let run = run_status(&base, run_id);
        matches!(
            run["status"].as_str(),
            Some("done" | "failed" | "cancelled")
        )
        .then_some(run)
    });
    assert_eq!(done["status"], "done", "{done}");
    let measured = read();
    assert_eq!(throughput(&measured), json!(1.0));
    assert_eq!(
        measured["scenarios"][0]["policy_subtree"]["newly_open"],
        json!(["next/new"])
    );
    assert_eq!(measured["triggered"][0]["scenario"], "future");
    assert_eq!(
        measured["scenarios"][0]["drivers"]["overridden"]["capacity_factor"],
        2.0
    );
    let whatif = format!("{base}/api/scenarios/whatif");
    let answer = expect_ok(
        &whatif,
        &post(
            &whatif,
            &json!({"scenario":"future", "scope":"demo", "drivers":{"capacity_factor":"=3"}}),
        ),
    );
    assert_eq!(
        answer["result"]["drivers"]["overridden"]["capacity_factor"],
        3.0
    );
    let (_, invalid) = raw_request(
        "POST",
        &whatif,
        Some(&json!({"scenario":"future", "scope":"demo", "drivers":{"capacity_factor":"banana"}})),
    )
    .unwrap();
    assert!(invalid.contains("capacity_factor"), "{invalid}");
    let promote = format!("{base}/api/scenarios/promote");
    let request = json!({"scenario":"future", "scope":"demo", "agent":"shell"});
    let receipt = expect_ok(&promote, &post(&promote, &request))["result"].clone();
    assert_eq!(receipt["created"].as_array().unwrap().len(), 1);
    let task = &receipt["created"][0]["task"];
    let id = task["id"].as_str().unwrap().to_owned();
    assert_eq!(task["scope"], "demo");
    assert_eq!(task["labels"]["policy"], "next/new");
    assert_eq!(task["labels"]["scenario"], "future");
    assert_eq!(task["status"], "pending");
    assert_eq!(
        task["runs"], 0,
        "promotion creates manual work, not a fake completed run"
    );
    let duplicate = expect_ok(&promote, &post(&promote, &request))["result"].clone();
    assert!(duplicate["created"].as_array().unwrap().is_empty());
    assert_eq!(duplicate["skipped"][0]["existing_task"], id);
    daemon.sigterm();
    daemon.spawn();
    let restored = read();
    assert_eq!(throughput(&restored), json!(1.0));
    assert_eq!(
        restored["scenarios"][0]["policy_subtree"],
        measured["scenarios"][0]["policy_subtree"]
    );
    assert_eq!(
        expect_ok(&promote, &post(&promote, &request))["result"]["skipped"][0]["existing_task"],
        id
    );
    assert_eq!(
        tasks(&base).into_iter().find(|t| t["id"] == id).unwrap()["runs"],
        0
    );
    std::fs::write(&scenario_path, "name: future\ntitle: Revised future\npolicy: {add_frameworks: [next]}\ndrivers: {capacity_factor: '=4'}\nsignposts: [{metric: throughput_week, below: 99}]\n").unwrap();
    std::fs::write(policies.join("drafts/next.yaml"), "framework: next\ntitle: Next\nkind: regulation\ncontrols:\n  - {id: new, title: New, evidence: [{check: knowledge}]}\n").unwrap();
    let knowledge = daemon.root.join(".factory/knowledge");
    std::fs::create_dir_all(&knowledge).unwrap();
    std::fs::write(
        knowledge.join("next.md"),
        "---\ntags: [control/next/new]\n---\n# New evidence\n",
    )
    .unwrap();
    let revised = read();
    assert_eq!(
        revised["scenarios"][0]["scenario"]["title"],
        "Revised future"
    );
    assert_eq!(
        revised["scenarios"][0]["drivers"]["overridden"]["capacity_factor"],
        4.0
    );
    assert!(revised["scenarios"][0]["policy_subtree"]["newly_open"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(
        expect_ok(&promote, &post(&promote, &request))["result"]["created"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    daemon.sigterm();
    daemon.spawn();
    let final_report = read();
    assert_eq!(
        final_report["scenarios"][0]["drivers"],
        revised["scenarios"][0]["drivers"]
    );
    assert_eq!(
        final_report["scenarios"][0]["policy_subtree"],
        revised["scenarios"][0]["policy_subtree"]
    );
    assert_eq!(
        final_report["scenarios"][0]["forecast"],
        revised["scenarios"][0]["forecast"]
    );
    assert_eq!(run_status(&base, run_id)["status"], "done");
    assert_eq!(
        tasks(&base).into_iter().find(|t| t["id"] == id).unwrap()["labels"],
        task["labels"]
    );
}

#[test]
fn workflow_preview_owners_read_live_requirements_but_dispatch_freezes_its_own_plan() {
    if missing_prerequisites() { return; }
    let mut daemon = provision(); daemon.sigterm();
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["quality"] = serde_yaml_ng::from_str("[base]").unwrap();
    config["scope"]["agents"] = serde_yaml_ng::from_str("[{name: critic, harness: shell, lifetime: task}]").unwrap();
    std::fs::write(path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
    for arguments in [vec!["config", "user.email", "preview@example.invalid"], vec!["config", "user.name", "Preview QA"],
        vec!["commit", "-q", "--allow-empty", "-m", "preview fixture"]] {
        let output = Command::new("git").current_dir(&daemon.root).args(arguments).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }
    let policies = daemon.root.join(".factory/policies"); let quality = daemon.root.join(".factory/quality");
    std::fs::create_dir_all(&policies).unwrap(); std::fs::create_dir_all(&quality).unwrap();
    let catalogue = |extra: &str| format!("framework: house\ntitle: House\nkind: best-practice\ncontrols:\n  - id: tested\n    title: Tested\n    requires:\n      - {{applies_to: [feature], step: tests, gate: 'true', timeout_seconds: 90}}\n{extra}");
    let profile = |seconds: u64| format!("attributes:\n  - id: reliability\n    importance: H\n    difficulty: M\n    requires:\n      - {{applies_to: [feature], step: tests, gate: 'true', timeout_seconds: {seconds}}}\n    scenarios: [{{id: availability}}]\n");
    std::fs::write(policies.join("house.yaml"), catalogue("      - {applies_to: [feature], step: review, by: independent}\n      - {applies_to: [feature], step: approval, by: person}\n")).unwrap();
    std::fs::write(quality.join("base.yaml"), profile(30)).unwrap(); daemon.spawn();
    let base = daemon.base_url(); let workflows = format!("{base}/api/workflows");
    let mut node = task_node("work", "printf 'preview-owner-work\\n'"); node["task"]["worktree"] = json!(true);
    let created = expect_ok(&workflows, &post(&workflows, &json!({"name":"Preview owner", "scope":"demo", "category":"feature", "nodes":[node], "edges":[]})));
    let workflow = created["workflow"]["id"].as_str().unwrap();
    let lint_url = format!("{base}/api/workflow-lint?workflow={workflow}");
    let lint = || expect_ok(&lint_url, &get(&lint_url))["lint"].clone();
    let first = lint();
    assert_eq!(first["plans"][0]["steps"].as_array().unwrap().len(), 3);
    assert_eq!(first["plans"][0]["steps"].as_array().unwrap().iter().find(|step| step["step"] == "tests").unwrap()["timeout_seconds"], 30);
    let controls = first["injected"]["nodes"].as_array().unwrap();
    assert_eq!(controls.iter().find(|node| node["kind"] == "review").unwrap()["gate"]["actor"], "critic");
    assert_eq!(controls.iter().find(|node| node["kind"] == "approval").unwrap()["gate"]["actor"], "owner");
    let report_url = format!("{base}/api/policy?scope=demo");
    let first_report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    assert_eq!(first_report["workflow_enforcement"].as_array().unwrap().len(), 3);
    assert!(first_report.get("workflow_findings").is_none());
    let tasks_url = format!("{base}/api/tasks");
    let task = expect_ok(&tasks_url, &post(&tasks_url, &json!({"estimate_seconds": 600, "title":"Fresh dispatch", "scope":"demo", "agent":"shell",
        "category":"feature", "worktree":true, "instructions":"printf 'fresh dispatch proof\\n'"})))["task"].clone();
    let task_id = task["id"].as_str().unwrap();
    // Authored requirements change after task creation and the first preview.
    std::fs::write(policies.join("house.yaml"), catalogue("")).unwrap();
    std::fs::write(quality.join("base.yaml"), profile(5)).unwrap();
    let updated = lint(); assert_eq!(updated["plans"][0]["steps"].as_array().unwrap().len(), 1);
    assert_eq!(updated["plans"][0]["steps"][0]["timeout_seconds"], 5);
    let start = format!("{base}/api/tasks/{task_id}/run"); expect_ok(&start, &post(&start, &json!({})));
    let runs_url = format!("{base}/api/tasks/{task_id}/runs");
    let run = wait_for("shell-reported work and its live compiled gate", Duration::from_secs(30), || {
        let history = expect_ok(&runs_url, &get(&runs_url));
        history["runs"].as_array().unwrap().first().filter(|run| run["status"] == "done").cloned()
    });
    assert_eq!(run["required_steps"].as_array().unwrap().len(), 1);
    assert_eq!(run["required_steps"][0]["timeout_seconds"], 5);
    assert_eq!(run["required_steps"][0]["required_by"], json!(["house/tested", "quality/reliability"]));
    let completed = tasks(&base).into_iter().find(|row| row["id"] == task_id).unwrap();
    assert!(completed["result"].as_str().unwrap().contains("fresh dispatch proof"));
    let evidence_url = format!("{base}/api/runs/{}/attestations", run["id"].as_str().unwrap());
    let evidence = expect_ok(&evidence_url, &get(&evidence_url));
    assert_eq!(evidence["attestations"][0]["verdict"], "pass");
    // A later read is live; the execution snapshot and append-only receipt
    // remain the exact plan actually used, including after a daemon restart.
    std::fs::write(quality.join("base.yaml"), profile(2)).unwrap();
    assert_eq!(lint()["plans"][0]["steps"][0]["timeout_seconds"], 2);
    daemon.sigterm(); daemon.spawn();
    let restarted = expect_ok(&runs_url, &get(&runs_url))["runs"][0].clone();
    assert_eq!(restarted["required_steps"], run["required_steps"]); assert_eq!(restarted["status"], "done");
    assert_eq!(expect_ok(&evidence_url, &get(&evidence_url)), evidence);
    assert_eq!(lint()["plans"][0]["steps"][0]["timeout_seconds"], 2);
    let final_report = expect_ok(&report_url, &get(&report_url))["report"].clone();
    assert_eq!(final_report["workflow_enforcement"].as_array().unwrap().len(), 1);
}

/// `#338`'s stand-in for Telegram: what `FakeBotApi` is, plus the inbound
/// side -- a queue `getUpdates` answers from (waiting a little when it is
/// empty, as a long poll does), files for `getFile` and their downloads --
/// and one thread per connection, so a waiting poll never holds up a send.
struct FakeTelegram {
    port: u16,
    calls: std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>,
    updates: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    files: std::sync::Arc<std::sync::Mutex<Vec<(String, String, Vec<u8>)>>>,
}

fn form_field(body: &[u8], name: &str) -> Option<String> {
    let body = String::from_utf8_lossy(body);
    let marker = format!("name=\"{name}\"\r\n\r\n");
    let start = body.find(&marker)? + marker.len();
    let end = body[start..].find("\r\n--").map(|at| start + at).unwrap_or(body.len());
    Some(body[start..end].to_string())
}

impl FakeTelegram {
    fn start() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the fake Bot API");
        let port = listener.local_addr().unwrap().port();
        let fake = Self {
            port,
            calls: Default::default(),
            updates: Default::default(),
            files: Default::default(),
        };
        let (calls, updates, files) = (fake.calls.clone(), fake.updates.clone(), fake.files.clone());
        let next = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(5000));
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (calls, updates, files, next) = (calls.clone(), updates.clone(), files.clone(), next.clone());
                std::thread::spawn(move || {
                    use std::io::BufRead;
                    let mut writer = stream.try_clone().unwrap();
                    let mut reader = std::io::BufReader::new(stream);
                    let mut first = String::new();
                    if reader.read_line(&mut first).is_err() {
                        return;
                    }
                    let path = first.split_whitespace().nth(1).unwrap_or_default().to_string();
                    let (mut length, mut expect) = (0usize, false);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() || line.trim_end().is_empty() {
                            break;
                        }
                        let lower = line.to_ascii_lowercase();
                        if let Some(v) = lower.strip_prefix("content-length:") {
                            length = v.trim().parse().unwrap_or(0);
                        }
                        expect |= lower.starts_with("expect:");
                    }
                    if expect {
                        let _ = writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                    }
                    let mut body = vec![0; length];
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    calls.lock().unwrap().push((path.clone(), body.clone()));
                    let method = path.rsplit('/').next().unwrap_or_default().to_string();
                    let reply: Vec<u8> = if let Some(rest) = path.strip_prefix("/file/bot") {
                        let wanted = rest.split_once('/').map(|(_, p)| p.to_string()).unwrap_or_default();
                        files.lock().unwrap().iter().find(|(_, p, _)| *p == wanted).map(|(_, _, b)| b.clone()).unwrap_or_default()
                    } else {
                        let result = match method.as_str() {
                            "getUpdates" => {
                                let offset: i64 = form_field(&body, "offset").and_then(|o| o.parse().ok()).unwrap_or(0);
                                let deadline = Instant::now() + Duration::from_secs(2);
                                loop {
                                    let ready: Vec<Value> = {
                                        let mut queued = updates.lock().unwrap();
                                        queued.retain(|u| u["update_id"].as_i64().unwrap_or(0) >= offset);
                                        queued.clone()
                                    };
                                    if !ready.is_empty() || Instant::now() > deadline {
                                        break json!(ready);
                                    }
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                            }
                            "getFile" => {
                                let id = form_field(&body, "file_id").unwrap_or_default();
                                let found = files.lock().unwrap().iter().find(|(i, _, _)| *i == id).map(|(_, p, b)| (p.clone(), b.len()));
                                match found {
                                    Some((p, size)) => json!({ "file_id": id, "file_path": p, "file_size": size }),
                                    None => Value::Null,
                                }
                            }
                            "answerCallbackQuery" => json!(true),
                            _ => json!({ "message_id": next.fetch_add(1, std::sync::atomic::Ordering::SeqCst) }),
                        };
                        json!({ "ok": true, "result": result }).to_string().into_bytes()
                    };
                    let _ = write!(writer, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len());
                    let _ = writer.write_all(&reply);
                });
            }
        });
        fake
    }

    fn push(&self, update: Value) {
        self.updates.lock().unwrap().push(update);
    }

    /// Every `sendMessage`: (the message it answers, its text, its buttons' data).
    fn sent(&self) -> Vec<(Option<i64>, String, Vec<String>)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _)| path.ends_with("/sendMessage"))
            .map(|(_, body)| {
                let reply = form_field(body, "reply_parameters")
                    .and_then(|p| serde_json::from_str::<Value>(&p).ok())
                    .and_then(|p| p["message_id"].as_i64());
                let buttons = form_field(body, "reply_markup")
                    .and_then(|m| serde_json::from_str::<Value>(&m).ok())
                    .map(|m| {
                        m["inline_keyboard"][0]
                            .as_array()
                            .map(|row| row.iter().filter_map(|b| b["callback_data"].as_str().map(str::to_string)).collect())
                            .unwrap_or_default()
                    })
                    .unwrap_or_default();
                (reply, form_field(body, "text").unwrap_or_default(), buttons)
            })
            .collect()
    }

    /// Any `sendMessage` that says `containing`, whatever it answers.
    fn said(&self, containing: &str) -> Option<Value> {
        self.sent().into_iter().find(|(_, text, _)| text.contains(containing)).map(|(to, text, _)| json!({ "to": to, "text": text }))
    }

    fn answer_to(&self, message: i64, containing: &str) -> Option<Value> {
        self.sent()
            .into_iter()
            .find(|(to, text, _)| *to == Some(message) && text.contains(containing))
            .map(|(_, text, buttons)| json!({ "text": text, "buttons": buttons }))
    }
}

/// Configure `daemon` (stopped) with a Telegram channel that takes messages
/// in from `owner` as tasks for the `shell` agent in `demo`.
fn configure_telegram(daemon: &Daemon, token: &str, chat: i64, owner: i64, api: u16) {
    let token_file = daemon.root.join(".factory/bot-token");
    std::fs::write(&token_file, token).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let path = daemon.root.join(".factory/config.yaml");
    let mut config: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    config["secrets"] = serde_yaml_ng::to_value(json!([
        {"name": "telegram-bot-token", "kind": "token", "source": {"from": "file", "path": token_file.display().to_string()}, "expires": "never"}
    ]))
    .unwrap();
    config["channels"] = serde_yaml_ng::to_value(json!([{
        "name": "owner-telegram", "kind": "telegram",
        "token": {"secret": "telegram-bot-token"},
        "chat": {"from": "command", "run": format!("printf {chat}")},
        "api": format!("http://127.0.0.1:{api}"),
        "inbound": {"users": [owner], "scope": "demo", "agent": "shell"},
    }]))
    .unwrap();
    std::fs::write(&path, serde_yaml_ng::to_string(&config).unwrap()).unwrap();
}

/// `#338`'s acceptance, end to end: a real daemon polls a fake Bot API
/// through its Telegram gateway. The owner's message becomes a run of the
/// `shell` agent -- acknowledged within seconds, answered with what the run
/// reported when it ends; a stranger's is journaled and never answered; a
/// document lands as a file the run reads; a file the run makes goes back
/// through `factory notify` as a document; `/jobs`, a confirmed
/// `/schedule` and `/run` go through the one handler as the owner's and are
/// journaled so. A second daemon on the same bot token is refused, with who
/// holds it. No real Telegram traffic.
#[test]
fn telegram_messages_reach_the_shell_agent_files_go_both_ways_and_schedules_change_only_on_a_yes() {
    if missing_prerequisites() {
        return;
    }
    const CHAT: i64 = 777000777;
    const OWNER: i64 = 4100001;
    let token = format!("{}:E2E-inbound-{}", 300000 + std::process::id() % 600000, uuid::Uuid::new_v4().simple());
    let bot = FakeTelegram::start();
    let mut daemon = provision();
    daemon.sigterm();
    configure_telegram(&daemon, &token, CHAT, OWNER, bot.port);
    daemon.spawn();
    let base = daemon.base_url();
    let channels = "factory:channels";
    wait_for("the gateway started", Duration::from_secs(15), || {
        entries(&base, channels).into_iter().find(|e| e["kind"] == "inbound_started")
    });
    let message = |update: i64, id: i64, from: i64, text: &str| {
        json!({ "update_id": update, "message": { "message_id": id, "date": 1_790_000_000,
            "from": { "id": from, "is_bot": false }, "chat": { "id": CHAT, "type": "private" }, "text": text } })
    };

    // A stranger: journaled, never answered.
    bot.push(message(1, 10, 999, "echo intruder"));
    let ignored = wait_for("the stranger journaled", Duration::from_secs(15), || {
        entries(&base, channels).into_iter().find(|e| e["kind"] == "inbound_ignored")
    });
    assert_eq!(ignored["data"]["user"], 999);

    // The owner: acknowledged within seconds, answered when the run ends. The
    // estimate (`#476`) is the message's last word.
    let asked = Instant::now();
    bot.push(message(2, 11, OWNER, "echo pong-from-shell ~1m"));
    wait_for("the acknowledgement", Duration::from_secs(10), || bot.answer_to(11, "answer here"));
    assert!(asked.elapsed() < Duration::from_secs(10), "acknowledged in {:?}", asked.elapsed());
    wait_for("the run's answer", Duration::from_secs(90), || bot.answer_to(11, "pong-from-shell"));
    assert!(bot.sent().iter().all(|(_, text, _)| !text.contains("intruder")), "the stranger got nothing");

    // A document: saved, and the run reads it by its path.
    bot.files.lock().unwrap().push(("DOC-1".into(), "documents/file_1.txt".into(), b"hello from the phone".to_vec()));
    bot.push(json!({ "update_id": 3, "message": { "message_id": 12, "date": 1_790_000_000,
        "from": { "id": OWNER }, "chat": { "id": CHAT, "type": "private" },
        "caption": "cat .factory/channels/owner-telegram/inbox/*/3-0-note.txt ~1m",
        "document": { "file_id": "DOC-1", "file_name": "note.txt", "mime_type": "text/plain", "file_size": 20 } } }));
    wait_for("the document's content in the answer", Duration::from_secs(90), || bot.answer_to(12, "hello from the phone"));

    // A file the run makes goes back as a document, under the task's approval.
    bot.push(message(4, 13, OWNER, "mkdir -p out && printf 'E2E-REPORT-BODY' > out/report.md && \"$FACTORY_BIN\" notify owner-telegram 'Hier ist der Bericht' --file out/report.md && echo report-sent ~1m"));
    wait_for("the answer after the send", Duration::from_secs(90), || bot.answer_to(13, "report-sent"));
    let document = bot.calls.lock().unwrap().iter().find(|(p, _)| p.ends_with("/sendDocument")).cloned().expect("a document went");
    assert!(String::from_utf8_lossy(&document.1).contains("E2E-REPORT-BODY"));

    // Schedules, from the chat: list, reschedule only on a yes, run now.
    let url = format!("{base}/api/tasks");
    let radar = expect_ok(&url, &post(&url, &json!({
        "estimate_seconds": 600, "title": "Konferenz-Radar", "scope": "demo", "agent": "shell", "worktree": false, "instructions": "echo radar",
        "schedule": {"cron": {"expr": "0 9 * * 1", "timezone": "Europe/Berlin"}},
    })))["task"]["id"].as_str().unwrap().to_string();
    bot.push(message(5, 14, OWNER, "/jobs"));
    wait_for("the job list", Duration::from_secs(15), || bot.answer_to(14, "Konferenz-Radar – 0 9 * * 1 (Europe/Berlin)"));
    bot.push(message(6, 15, OWNER, "/schedule Konferenz-Radar 0 8 * * 5"));
    let question = wait_for("the question", Duration::from_secs(15), || bot.answer_to(15, "Reschedule"));
    let yes = question["buttons"][0].as_str().unwrap().to_string();
    let task_url = format!("{base}/api/tasks/{radar}");
    assert_eq!(expect_ok(&task_url, &get(&task_url))["task"]["schedule"]["cron"]["expr"], "0 9 * * 1", "not before the yes");
    bot.push(json!({ "update_id": 7, "callback_query": { "id": "Q7", "from": { "id": OWNER }, "data": yes,
        "message": { "message_id": 5001, "chat": { "id": CHAT } } } }));
    // Said under the question the button was pressed on.
    let done = wait_for("the reschedule", Duration::from_secs(15), || bot.said("Rescheduled"));
    assert_eq!(done["to"], 5001, "{done}");
    let schedule = expect_ok(&task_url, &get(&task_url))["task"]["schedule"].clone();
    assert_eq!(schedule, json!({"cron": {"expr": "0 8 * * 5", "timezone": "Europe/Berlin"}}));
    let changed = entries(&base, &radar).into_iter().find(|e| e["kind"] == "schedule_changed").expect("journaled");
    assert_eq!(changed["source"], "owner");
    assert!(changed["message"].as_str().unwrap().contains("by the owner: confirmed on Telegram"), "{changed}");
    bot.push(message(8, 16, OWNER, "/run Konferenz-Radar"));
    wait_for("the start", Duration::from_secs(15), || bot.answer_to(16, "Started: Konferenz-Radar"));
    let requested = wait_for("the run requested", Duration::from_secs(15), || {
        entries(&base, &radar).into_iter().find(|e| e["kind"] == "run_requested")
    });
    assert!(requested["message"].as_str().unwrap().contains("by the owner: asked on Telegram"), "{requested}");
    let kinds: Vec<Value> = entries(&base, channels).into_iter().map(|e| e["kind"].clone()).collect();
    assert!(kinds.contains(&json!("inbound_proposed")) && kinds.contains(&json!("inbound_confirmed")), "{kinds:?}");

    // A second daemon on the same bot token: refused, with who holds it.
    let mut second = provision();
    second.sigterm();
    configure_telegram(&second, &token, CHAT, OWNER, bot.port);
    second.spawn();
    let refused = wait_for("the second consumer refused", Duration::from_secs(15), || {
        entries(&second.base_url(), channels).into_iter().find(|e| e["kind"] == "inbound_refused")
    });
    let why = refused["message"].as_str().unwrap();
    assert!(why.contains("already has its one getUpdates consumer on this host") && why.contains(&daemon.root.display().to_string()), "{why}");
    assert!(!why.contains(&token));
    // The first keeps taking messages in.
    // Without an estimate nothing runs until the owner says one.
    bot.push(message(9, 17, OWNER, "echo still-here"));
    wait_for("how long it may take", Duration::from_secs(15), || bot.answer_to(17, "How long may this take?"));
    bot.push(message(10, 18, OWNER, "1m"));
    wait_for("the first daemon still answers", Duration::from_secs(90), || bot.answer_to(17, "still-here"));

    let journal = serde_json::to_string(&entries(&base, channels)).unwrap();
    for secret in [token.as_str(), "intruder", "hello from the phone"] {
        assert!(!journal.contains(secret), "the channels' journal must not carry {secret:?}");
    }
}
