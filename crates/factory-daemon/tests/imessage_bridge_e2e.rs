//! The iMessage bridge (`#463`) end to end: a real daemon, the real `factory
//! bridge imessage` process, and the `shell` agent under `herdr` that asks and
//! gets the answer. Messages itself is a fake: a send command and a database
//! with its tables, both in the test's own directory, and a thread that does
//! to them what Messages and the owner would. No message leaves this Mac and
//! the real database is not opened.
//!
//! Fails, saying why, without `herdr` on PATH or the `factory` binary built
//! next to `factory-daemon`, like `workflow_shell_e2e.rs`, whose header says
//! why and what `FACTORY_QA_SKIP_E2E=1` does. The rig is a copy of
//! `pages_e2e.rs`'s, for the reason given there.
//!
//! The daemon looks for messages every 15 seconds and the bridge every two,
//! so these wait for real time; everything that needs hours is tested with
//! time as an argument (`bridge_tests.rs`, `owner_messages/route.rs`).

use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const OWNER: &str = "owner@example.com";
const CHAT: &str = "777000777";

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

    fn stop(&mut self) {
        let mut child = self.child.take().expect("daemon is running");
        let pid = child.id().to_string();
        let status = Command::new("kill").args(["-TERM", &pid]).status().expect("run kill(1)");
        assert!(status.success(), "kill -TERM {pid} failed");
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().expect("poll child").is_none() {
            assert!(Instant::now() < deadline, "daemon did not exit after SIGTERM");
            std::thread::sleep(Duration::from_millis(50));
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

/// A local stand-in for Telegram's Bot API (`#337`): it records every call
/// and answers each with a fresh message id. No real Telegram traffic, ever.
struct FakeBotApi {
    port: u16,
    calls: Arc<Mutex<Vec<(String, Vec<u8>)>>>,
}

impl FakeBotApi {
    fn start() -> Self {
        use std::io::BufRead;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the fake Bot API");
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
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

// ------------------------------------------------------------ the fake phone

/// The database and the send command, and the thread between them: what the
/// command was given is in the database a moment later, as with Messages.
struct Phone {
    dir: PathBuf,
    db: Arc<Mutex<Connection>>,
    sent: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

/// Seconds between 1970 and 2001, where the times of Messages begin.
const EPOCH: i64 = 978_307_200;

/// The words as today's macOS keeps them: in a typedstream, with the column
/// `text` empty.
fn attributed(text: &str) -> Vec<u8> {
    let mut body = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+".to_vec();
    body.push(0x81);
    body.extend((text.len() as u16).to_le_bytes());
    body.extend(text.as_bytes());
    body.extend(b"\x86\x84\x02iI\x01");
    body
}

impl Phone {
    fn new(root: &Path) -> Self {
        let dir = root.join("phone");
        std::fs::create_dir_all(&dir).unwrap();
        let db = Connection::open(dir.join("chat.db")).unwrap();
        // Chat 1 is the one with the owner, chat 2 a group they are in.
        db.execute_batch(
            "CREATE TABLE message (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, guid TEXT UNIQUE NOT NULL, text TEXT, attributedBody BLOB, date INTEGER, \
             is_from_me INTEGER DEFAULT 0, is_system_message INTEGER DEFAULT 0, associated_message_type INTEGER DEFAULT 0, handle_id INTEGER DEFAULT 0, \
             is_delivered INTEGER DEFAULT 0, date_delivered INTEGER DEFAULT 0, date_read INTEGER DEFAULT 0, error INTEGER DEFAULT 0, service TEXT, \
             thread_originator_guid TEXT); \
             CREATE TABLE chat (ROWID INTEGER PRIMARY KEY, chat_identifier TEXT); \
             CREATE TABLE chat_message_join (chat_id INTEGER, message_id INTEGER); \
             CREATE TABLE handle (ROWID INTEGER PRIMARY KEY, id TEXT); \
             CREATE TABLE chat_handle_join (chat_id INTEGER, handle_id INTEGER); \
             INSERT INTO handle VALUES (1, 'owner@example.com'), (2, 'friend@example.com'); \
             INSERT INTO chat VALUES (1, 'owner@example.com'), (2, 'chat100'), (3, 'friend@example.com'); \
             INSERT INTO chat_handle_join VALUES (1, 1), (2, 1), (2, 2), (3, 2);",
        )
        .unwrap();
        let script = dir.join("send.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\ncat > $$.part && mv $$.part $$.out || exit 1\n\
             while [ -e $$.out ]; do sleep 0.05; done\n\
             if [ -e kill ]; then rm kill; kill -9 \"$(cat bridge.pid)\"; fi\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();

        let phone = Self { dir, db: Arc::new(Mutex::new(db)), sent: Arc::default(), stop: Arc::default() };
        let (dir, db, sent, stop) = (phone.dir.clone(), phone.db.clone(), phone.sent.clone(), phone.stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                for file in std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|f| f.path()) {
                    if file.extension().is_some_and(|e| e == "out") {
                        let given = std::fs::read_to_string(&file).unwrap();
                        let (to, text) = given.split_once('\n').unwrap();
                        assert_eq!(to, OWNER);
                        insert(&db.lock().unwrap(), 1, 0, text, None);
                        sent.lock().unwrap().push(text.to_string());
                        std::fs::remove_file(&file).unwrap();
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        phone
    }

    /// What was sent to the owner so far.
    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }

    /// Messages' name for the sent message that says `part`.
    fn guid_of(&self, part: &str) -> String {
        let n = self.sent().iter().position(|t| t.contains(part)).unwrap_or_else(|| panic!("nothing said {part:?}"));
        let db = self.db.lock().unwrap();
        db.query_row("SELECT guid FROM message WHERE is_from_me = 1 ORDER BY ROWID LIMIT 1 OFFSET ?1", params![n as i64], |r| r.get(0)).unwrap()
    }

    /// The owner writes, as an inline reply to `to`.
    fn writes(&self, text: &str, to: Option<&str>) -> String {
        insert(&self.db.lock().unwrap(), 1, 1, text, to)
    }

    /// The owner in a group, somebody else in their own chat, and a tapback.
    fn noise(&self, text: &str) {
        let db = self.db.lock().unwrap();
        insert(&db, 2, 1, text, None);
        insert(&db, 3, 2, text, None);
        let tapback = insert(&db, 1, 1, text, None);
        db.execute("UPDATE message SET associated_message_type = 2001 WHERE guid = ?1", params![tapback]).unwrap();
    }

    fn read(&self, guid: &str) {
        let now = chrono::Utc::now().timestamp() - EPOCH;
        let db = self.db.lock().unwrap();
        db.execute("UPDATE message SET is_delivered = 1, date_delivered = ?2, date_read = ?2 WHERE guid = ?1", params![guid, now * 1_000_000_000]).unwrap();
    }
}

impl Drop for Phone {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn insert(db: &Connection, chat: i64, handle: i64, text: &str, to: Option<&str>) -> String {
    let guid = uuid::Uuid::new_v4().to_string().to_uppercase();
    let date = (chrono::Utc::now().timestamp_millis() - EPOCH * 1000) * 1_000_000;
    db.execute(
        "INSERT INTO message (guid, attributedBody, date, is_from_me, handle_id, thread_originator_guid) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![guid, attributed(text), date, handle == 0, handle, to],
    )
    .unwrap();
    db.execute("INSERT INTO chat_message_join VALUES (?1, last_insert_rowid())", params![chat]).unwrap();
    guid
}

/// The real bridge, in a process of its own. Killed on drop.
struct Bridge(Child);

impl Drop for Bridge {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn bridge(daemon: &Daemon, phone: &Phone) -> Bridge {
    let console = std::fs::OpenOptions::new().create(true).append(true).open(phone.dir.join("console")).unwrap();
    let child = scrub(&mut Command::new(&daemon.factory_bin), &daemon.herdr.session)
        .arg("--root")
        .arg(&daemon.root)
        .args(["bridge", "imessage", "--channel", "mac"])
        .arg("--send-command")
        .arg(format!("'{}'", phone.dir.join("send.sh").display()))
        .arg("--messages-db")
        .arg(phone.dir.join("chat.db"))
        .arg("--taken-file")
        .arg(phone.dir.join("taken.json"))
        .stdin(Stdio::null())
        .stdout(Stdio::from(console.try_clone().unwrap()))
        .stderr(Stdio::from(console))
        .spawn()
        .expect("start the bridge");
    std::fs::write(phone.dir.join("bridge.pid"), child.id().to_string()).unwrap();
    Bridge(child)
}

// ----------------------------------------------------------------- fixture

/// What goes where at first: everything to the Mac, with the phone behind it.
fn routes() -> Value {
    json!({
        "routes": {
            "urgent": {"channel": "mac", "fallback": "phone", "fallback_after": "1s"},
            "question": {"channel": "mac", "fallback": "phone"},
        }
    })
}

/// A fresh instance whose root scope, `demo`, runs the `shell` harness, with a
/// channel `mac` for the bridge and a channel `phone` on a fake Bot API.
fn provision(bot: &FakeBotApi) -> Daemon {
    provision_with(bot, |_| {})
}

/// The same, after `change` of its configuration.
fn provision_with(bot: &FakeBotApi, change: impl FnOnce(&mut serde_yaml_ng::Value)) -> Daemon {
    let herdr_bin = find_on_path("herdr").unwrap();
    let factory_bin = find_factory_bin().unwrap();
    let root = std::env::temp_dir().join(format!("f463-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]));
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

    let token = root.join(".factory/bot-token");
    std::fs::write(&token, "123456:E2E-not-a-real-token").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();

    let port = free_port();
    let config_path = root.join(".factory/config.yaml");
    let mut doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&std::fs::read_to_string(&config_path).unwrap()).unwrap();
    let interfaces = doc["daemon"]["interfaces"].as_sequence_mut().unwrap();
    interfaces.retain(|i| i["kind"].as_str() != Some("http"));
    interfaces.push(serde_yaml_ng::to_value(json!({"kind": "http", "bind": format!("127.0.0.1:{port}")})).unwrap());
    doc["daemon"]["power_assertion"] = false.into();
    doc["scope"]["agent"] = serde_yaml_ng::to_value(json!({"harness": "shell", "lifetime": "task"})).unwrap();
    doc["secrets"] = serde_yaml_ng::to_value(json!([{"name": "bot", "kind": "token", "source": {"from": "file", "path": token}, "expires": "never"}])).unwrap();
    doc["channels"] = serde_yaml_ng::to_value(json!([
        {"name": "mac", "kind": "imessage", "to": {"from": "command", "run": format!("printf {OWNER}")}},
        {"name": "phone", "kind": "telegram", "token": {"secret": "bot"}, "chat": {"from": "command", "run": format!("printf {CHAT}")},
         "api": format!("http://127.0.0.1:{}", bot.port)},
    ]))
    .unwrap();
    doc["notifications"] = serde_yaml_ng::to_value(routes()).unwrap();
    change(&mut doc);
    std::fs::write(&config_path, serde_yaml_ng::to_string(&doc).unwrap()).unwrap();
    let mut daemon = Daemon { child: None, root, port, factory_bin, herdr };
    daemon.spawn();
    daemon
}

/// A task that asks `question` with three options, and whose result is the
/// answer it was given. Its id.
fn asks(daemon: &Daemon, title: &str, question: &str) -> String {
    let base = daemon.base_url();
    let instructions = format!(
        "\"$FACTORY_BIN\" task report \"$FACTORY_TASK_ID\" --status blocked --message '{question}' --option Docs --option Tests --option Version --multi\n\
         IFS= read -r line; echo \"got $line\"\nwhile IFS= read -r -t 2 line; do echo \"got $line\"; done"
    );
    let task = call("POST", &format!("{base}/api/tasks"), Some(&json!({"title": title, "estimate_seconds": 600, "scope": "demo", "agent": "shell", "worktree": false, "instructions": instructions})));
    let id = task["task"]["id"].as_str().unwrap().to_string();
    call("POST", &format!("{base}/api/tasks/{id}/run"), Some(&json!({})));
    id
}

/// The task once it is done, and what was picked.
fn answered(daemon: &Daemon, id: &str) -> (Value, Value) {
    let base = daemon.base_url();
    let task = wait_for("the run to go on with the answer and finish", Duration::from_secs(60), || {
        let task = call("GET", &format!("{base}/api/tasks/{id}"), None)["task"].clone();
        matches!(task["status"].as_str(), Some("done" | "failed")).then_some(task)
    });
    assert_eq!(task["status"], "done", "{task}");
    let entries = call("GET", &format!("{base}/api/tasks/{id}/entries"), None)["entries"].clone();
    let answers: Vec<_> = entries.as_array().unwrap().iter().filter(|e| e["kind"] == "answer").cloned().collect();
    assert_eq!(answers.len(), 1, "answered once: {answers:?}");
    (task, answers[0]["data"].clone())
}

/// The owner message about the task `id`, as the daemon has it.
fn message_about(daemon: &Daemon, id: &str) -> Option<Value> {
    let messages = call("GET", &format!("{}/api/owner-messages", daemon.base_url()), None)["messages"].clone();
    messages.as_array().unwrap().iter().find(|m| m["item"]["task_id"] == id).cloned()
}

fn arrives(phone: &Phone, part: &str) -> String {
    let found = wait_for(&format!("{part:?} on the Mac"), Duration::from_secs(40), || {
        phone.sent().into_iter().find(|t| t.contains(part)).map(Value::from)
    });
    found.as_str().unwrap().to_string()
}

fn on_telegram(bot: &FakeBotApi, part: &str) -> usize {
    bot.calls().iter().filter(|(path, body)| path.ends_with("/sendMessage") && body.windows(part.len()).any(|w| w == part.as_bytes())).count()
}

/// Whether `text` says `numbers`, and not with the end of one longer number or
/// id and the start of the next, as a time beside an id can.
fn says_numbers(text: &str, numbers: &str) -> bool {
    let goes_on = |c: Option<char>| c.is_some_and(|c| c.is_ascii_hexdigit());
    text.match_indices(numbers)
        .any(|(at, _)| !goes_on(text[..at].chars().next_back()) && !goes_on(text[at + numbers.len()..].chars().next()))
}

// --------------------------------------------------------------- the tests

#[test]
fn an_answer_in_numbers_is_told_from_a_time_beside_an_id() {
    assert!(!says_numbers("2027-01-02 01:03:11 30435b92 sent\n", "1 3"));
    for written in ["1 3", "2027-01-02 01:03:11 30435b92 took 1 3\n", r#"{"text":"1 3"}"#, r"said\n1 3\n"] {
        assert!(says_numbers(written, "1 3"), "{written}");
    }
}

/// Acceptance 2 of `#463`: three options arrive as a numbered list, `1 3`
/// resumes the run with exactly those two, and the Inbox has it as answered.
/// What is not for Factory is left alone, and no word of any of it is in a
/// log or in the file the bridge keeps.
#[test]
fn a_question_goes_to_the_mac_and_1_3_resumes_the_run_with_exactly_those_two() {
    if missing_prerequisites() {
        return;
    }
    let bot = FakeBotApi::start();
    let daemon = provision(&bot);
    let phone = Phone::new(&daemon.root);
    let _bridge = bridge(&daemon, &phone);
    let id = asks(&daemon, "Tidy up", "MARKER-Q which of these?");
    let text = arrives(&phone, "MARKER-Q");
    assert!(text.contains("1. Docs\n2. Tests\n3. Version"), "{text}");

    phone.noise("2");
    let weather = phone.writes("MARKER-W what is the weather?", None);
    let reply = phone.writes("1 3", None);
    let (task, said) = answered(&daemon, &id);
    assert_eq!((&said["picked"], &said["reason"]), (&json!([0, 2]), &json!("replied on mac")));
    let result = task["result"].as_str().unwrap();
    assert!(result.contains("Docs") && result.contains("Version") && !result.contains("Tests"), "{result}");
    assert!(arrives(&phone, "1 and 3 taken").contains("Tidy up"));
    wait_for("the Inbox to have it as answered", Duration::from_secs(30), || {
        message_about(&daemon, &id).filter(|m| m["state"] == "answered" && m["settled_by"] == "the owner on mac")
    });

    let taken: Value = serde_json::from_slice(&std::fs::read(phone.dir.join("taken.json")).unwrap()).unwrap();
    let ids: Vec<_> = taken["taken"].as_array().unwrap().iter().map(|t| t["guid"].as_str().unwrap()).collect();
    assert_eq!(ids, [reply.as_str()], "{weather} is for whoever else reads along");
    assert_eq!(phone.sent().len(), 2, "the question and one line: {:?}", phone.sent());
    assert_eq!(bot.calls().len(), 0);
    for file in [daemon.root.join("daemon.log"), phone.dir.join("console"), phone.dir.join("taken.json")] {
        let text = std::fs::read_to_string(&file).unwrap();
        for private in ["MARKER", OWNER, "Tidy up"] {
            assert!(!text.contains(private), "{} says {private:?}: {text}", file.display());
        }
        assert!(!says_numbers(&text, "1 3"), "{} says what the owner answered: {text}", file.display());
    }
}

/// Acceptance 6: no bridge runs, and an urgent message is on the fallback.
/// A bridge that comes later does not send it a second time.
#[test]
fn with_the_bridge_stopped_what_is_urgent_arrives_on_the_fallback_and_only_there() {
    if missing_prerequisites() {
        return;
    }
    let bot = FakeBotApi::start();
    let daemon = provision(&bot);
    let phone = Phone::new(&daemon.root);
    let out = scrub(&mut Command::new(&daemon.factory_bin), &daemon.herdr.session)
        .arg("--root")
        .arg(&daemon.root)
        .args(["notify", "owner", "MARKER-U the server is down", "--class", "urgent"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    wait_for("the fallback", Duration::from_secs(60), || (on_telegram(&bot, "MARKER-U") == 1).then_some(Value::Null));
    assert!(phone.sent().is_empty());

    let _bridge = bridge(&daemon, &phone);
    // A question after it shows that the bridge is at work.
    asks(&daemon, "Tidy up", "MARKER-Q which of these?");
    arrives(&phone, "MARKER-Q");
    assert!(phone.sent().iter().all(|t| !t.contains("MARKER-U")), "{:?}", phone.sent());
    assert_eq!(on_telegram(&bot, "MARKER-U"), 1);
}

/// Acceptance 7: one change of the settings, no restart. What was asked on
/// the Mac before can still be answered there, by a reply to it.
#[test]
fn questions_move_to_telegram_with_one_change_and_no_restart() {
    if missing_prerequisites() {
        return;
    }
    let bot = FakeBotApi::start();
    let daemon = provision(&bot);
    let phone = Phone::new(&daemon.root);
    let _bridge = bridge(&daemon, &phone);
    let first = asks(&daemon, "Tidy up", "MARKER-1 which of these?");
    arrives(&phone, "MARKER-1");
    assert_eq!(on_telegram(&bot, "MARKER-1"), 0);

    let mut moved = routes();
    moved["routes"]["question"] = json!({"channel": "phone"});
    call("PUT", &format!("{}/api/notifications", daemon.base_url()), Some(&json!({"notifications": moved})));
    asks(&daemon, "Release", "MARKER-2 which of these?");
    wait_for("the second question on Telegram", Duration::from_secs(40), || (on_telegram(&bot, "MARKER-2") == 1).then_some(Value::Null));
    assert!(phone.sent().iter().all(|t| !t.contains("MARKER-2")));

    phone.writes("alle", Some(&phone.guid_of("MARKER-1")));
    assert_eq!(answered(&daemon, &first).1["picked"], json!([0, 1, 2]));
}

/// Step 4 over the bridge: a failed run is an update, the manager has it
/// first and leaves it to the owner with two options, and `2` in reply is what
/// the manager is to carry out, word for word.
#[test]
fn a_2_in_reply_to_what_the_manager_escalated_is_what_it_has_to_carry_out() {
    if missing_prerequisites() {
        return;
    }
    let bot = FakeBotApi::start();
    let daemon = provision_with(&bot, |doc| {
        doc["scope"]["agents"] = serde_yaml_ng::to_value(json!([{"name": "boss", "harness": "shell", "lifetime": "task", "max_sessions": 1}])).unwrap();
        doc["daemon"]["orchestrator"] = serde_yaml_ng::to_value(json!({"agent": "boss"})).unwrap();
        doc["notifications"] = serde_yaml_ng::to_value(json!({
            "manager_first": {"max_wait": "1h", "batch": "1s"},
            "routes": {"question": {"channel": "mac"}, "update": {"channel": "mac", "send": "now"}},
            "rules": [{"match": {"kind": "failed_exhausted"}, "class": "update"}],
        }))
        .unwrap();
    });
    let phone = Phone::new(&daemon.root);
    let _bridge = bridge(&daemon, &phone);
    let base = daemon.base_url();
    let create = |title: &str, agent: &str, instructions: &str| {
        let task = json!({"title": title, "estimate_seconds": 600, "scope": "demo", "agent": agent, "worktree": false, "instructions": instructions});
        let id = call("POST", &format!("{base}/api/tasks"), Some(&task))["task"]["id"].as_str().unwrap().to_string();
        call("POST", &format!("{base}/api/tasks/{id}/run"), Some(&json!({})));
        id
    };
    let task_with = |label: &str| {
        let tasks = call("GET", &format!("{base}/api/tasks"), None)["tasks"].clone();
        tasks.as_array().unwrap().iter().filter(|t| !t["labels"][label].is_null()).cloned().collect::<Vec<_>>()
    };
    // A shell would run the manager's prompt as commands. It is busy with
    // something else for as long as this test lasts, and the test decides.
    let busy = create("Something else", "boss", "sleep 600");
    wait_for("the manager to be busy", Duration::from_secs(30), || {
        (call("GET", &format!("{base}/api/tasks/{busy}"), None)["task"]["status"] == "running").then_some(Value::Null)
    });

    let failed = create("Nightly import", "shell", "exit 3");
    let decider = wait_for("the manager to get it", Duration::from_secs(60), || task_with("decides.items").pop());
    assert!(decider["instructions"].as_str().unwrap().contains("Nightly import"), "{decider}");
    assert!(phone.sent().is_empty(), "the manager has it first: {:?}", phone.sent());
    let out = scrub(&mut Command::new(&daemon.factory_bin), &daemon.herdr.session)
        .arg("--root")
        .arg(&daemon.root)
        .args(["decision", "escalate", "--task", decider["id"].as_str().unwrap(), "--tried", "ran it again by hand", "--why", "money"])
        .args(["--recommend", "pay for it", "--reason", "the source asks for money now", "--option", "Pay for the source", "--option", "Use the free copy"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let text = arrives(&phone, "Nightly import");
    assert!(text.contains("1. Pay for the source\n2. Use the free copy") && text.contains("The manager carries it out."), "{text}");

    phone.writes("2", Some(&phone.guid_of("Nightly import")));
    arrives(&phone, "Nightly import: 2 taken; the manager carries it out.");
    let carried = task_with("carries_out.item");
    assert_eq!(carried.len(), 1, "{carried:?}");
    let said = carried[0]["instructions"].as_str().unwrap();
    assert!(said.contains("The owner decided:\n\nUse the free copy\n\n"), "{said}");
    assert_eq!(carried[0]["agent"], "boss");
    let message = message_about(&daemon, &failed).unwrap();
    assert_eq!((&message["state"], &message["settled_by"]), (&json!("answered"), &json!("the owner on mac")));
    assert_eq!(phone.sent().len(), 2, "the message and one line: {:?}", phone.sent());
    assert_eq!(bot.calls().len(), 0);
}

/// The bridge is killed when Messages has the message and the daemon does not
/// know it yet; then the daemon is away while the owner answers.
#[test]
fn a_killed_bridge_sends_nothing_twice_and_an_answer_waits_for_a_daemon_that_is_away() {
    if missing_prerequisites() {
        return;
    }
    let bot = FakeBotApi::start();
    let mut daemon = provision(&bot);
    let phone = Phone::new(&daemon.root);
    std::fs::write(phone.dir.join("kill"), "").unwrap();
    let mut first = bridge(&daemon, &phone);
    let id = asks(&daemon, "Tidy up", "MARKER-Q which of these?");
    arrives(&phone, "MARKER-Q");
    wait_for("the bridge to be killed", Duration::from_secs(10), || first.0.try_wait().unwrap().map(|_| Value::Null));
    let state = |daemon: &Daemon| message_about(daemon, &id).unwrap()["state"].clone();
    assert_eq!(state(&daemon), "waiting", "nobody said that it went");

    let _second = bridge(&daemon, &phone);
    wait_for("the second bridge to find it", Duration::from_secs(40), || (state(&daemon) == "sent").then_some(Value::Null));
    phone.read(&phone.guid_of("MARKER-Q"));
    wait_for("that it was read", Duration::from_secs(40), || (state(&daemon) == "read").then_some(Value::Null));

    daemon.stop();
    phone.writes("1 und 3", None);
    // Long enough for the bridge to have asked in vain.
    wait_for("the bridge to notice", Duration::from_secs(10), || {
        std::fs::read_to_string(phone.dir.join("console")).unwrap().contains("the daemon does not answer").then_some(Value::Null)
    });
    daemon.spawn();
    assert_eq!(answered(&daemon, &id).1["picked"], json!([0, 2]));
    arrives(&phone, "1 and 3 taken");
    assert_eq!(phone.sent().iter().filter(|t| t.contains("MARKER-Q")).count(), 1, "{:?}", phone.sent());
}
