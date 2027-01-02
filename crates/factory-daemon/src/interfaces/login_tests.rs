//! The gate, over real sockets: the interface as `serve` mounts it, spoken to
//! in plain HTTP/1.1, because what counts is what reaches the router.

use super::*;
use crate::login::LOGIN_JOURNAL;
use factory_core::adapter::TaskStore;
use factory_core::config::{Config, DaemonConfig, Factory, Instance, Scope};
use factory_core::error::Result;
use factory_core::protocol::{Envelope, Request as Ask};
use factory_plugins::{Registry, SqliteStore};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const PASSWORD: &str = "a password for the tests";

struct Rig {
    engine: Arc<Engine>,
    addr: SocketAddr,
    root: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn engine_at(root: &std::path::Path) -> Arc<Engine> {
    std::fs::create_dir_all(root.join(".factory")).unwrap();
    let mut scope: Scope = serde_yaml_ng::from_str(
        "id: demo-id\nname: demo\nagents:\n  - harness: shell\npages:\n  - { name: board }\n",
    )
    .unwrap();
    scope.path = PathBuf::from("projects/demo");
    let config = Config {
        instance: Instance {
            id: "test".into(),
            name: "test".into(),
        },
        daemon: DaemonConfig {
            power_assertion: false,
            ..DaemonConfig::default()
        },
        scopes: vec![scope],
        ..Default::default()
    };
    let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
    let factory = Factory {
        root: root.to_path_buf(),
        config,
    };
    Arc::new(Engine::new(
        factory,
        Registry::with_builtins(),
        store,
        PathBuf::from("factory"),
        Vec::new(),
    ))
}

async fn mount(engine: &Arc<Engine>, loopback: bool) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = guard(
        super::super::http::router(engine.clone()),
        engine.clone(),
        loopback,
    );
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

/// An instance whose listener says it is on loopback, or past it.
async fn rig(loopback: bool) -> Rig {
    let root = std::env::temp_dir().join(format!("factory-gate-{}", uuid::Uuid::new_v4()));
    let engine = engine_at(&root);
    let addr = mount(&engine, loopback).await;
    Rig { engine, addr, root }
}

async fn rig_with_password() -> Rig {
    let rig = rig(false).await;
    rig.set_password(PASSWORD).await;
    rig
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.head
            .lines()
            .filter_map(|l| l.split_once(": "))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v)
    }
}

async fn send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Reply {
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !headers.iter().any(|(n, _)| *n == "Host") {
        head.push_str(&format!("Host: {addr}\r\n"));
    }
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(format!("{head}\r\n{body}").as_bytes())
        .await
        .unwrap();
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw).await;
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("{method} {path}: no answer: {text:?}"));
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head: head.into(),
        body: body.into(),
    }
}

impl Rig {
    fn origin(&self) -> String {
        format!("http://{}", self.addr)
    }

    async fn set_password(&self, password: &str) {
        let answer = self
            .engine
            .handle_request(Ask::LoginSetPassword {
                password: Password::new(password),
            })
            .await;
        assert!(matches!(answer, Response::Ok { .. }), "{answer:?}");
    }

    async fn try_password(&self, password: &str) -> Reply {
        let body = serde_json::json!({ "password": password }).to_string();
        send(
            self.addr,
            "POST",
            "/api/login",
            &[("Origin", &self.origin())],
            &body,
        )
        .await
    }

    /// Log in; the browser's `Cookie` header from then on.
    async fn log_in(&self) -> String {
        let reply = self.try_password(PASSWORD).await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        cookie_of(&reply)
    }

    async fn get(&self, path: &str, cookie: &str) -> Reply {
        send(self.addr, "GET", path, &[("Cookie", cookie)], "").await
    }

    async fn post(&self, path: &str, cookie: &str, body: &str) -> Reply {
        send(
            self.addr,
            "POST",
            path,
            &[("Cookie", cookie), ("Origin", &self.origin())],
            body,
        )
        .await
    }

    async fn journal(&self) -> Vec<factory_core::task::TaskEntry> {
        self.engine
            .l4
            .store
            .entries(LOGIN_JOURNAL, 100)
            .await
            .unwrap()
    }

    /// A task with a run in progress whose agent holds `token`.
    async fn run_with(&self, token: &str) -> factory_core::task::Task {
        let task = self
            .engine
            .l4_service()
            .create(factory_core::task::NewTask {
                title: "work".into(),
                instructions: "true".into(),
                scope: Some("demo".into()),
                agent: Some("shell".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let run = factory_core::run::NewRun {
            task_id: task.id.clone(),
            trigger: factory_core::run::Trigger::Manual,
            agent: "shell".into(),
            adapter: "shell".into(),
            runtime: "herdr".into(),
            token: token.into(),
            queued_at: None,
            scheduled_for: None,
        };
        self.engine.l4.store.create_run(&run).await.unwrap();
        task
    }
}

fn cookie_of(reply: &Reply) -> String {
    reply
        .header("set-cookie")
        .expect("a cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

// --------------------------------------------------------------- every route

/// Every path `router` names, read out of its source. A route written in a way
/// this does not read fails the count below rather than going untested.
fn routes() -> Vec<String> {
    let source = include_str!("http.rs");
    let start = source
        .find("fn router(engine: Arc<Engine>) -> Router {")
        .expect("fn router");
    let body = &source[start..start + source[start..].find("\n}\n").expect("its end")];
    let code: String = body
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    for other in [
        ".nest(",
        ".nest_service(",
        ".route_service(",
        ".fallback(",
        ".fallback_service(",
    ] {
        assert!(
            !code.contains(other),
            "{other} adds routes this test does not see"
        );
    }
    let paths: Vec<String> = code
        .split(".route(")
        .skip(1)
        .map(|rest| {
            let rest = rest
                .trim_start()
                .strip_prefix('"')
                .expect("a route is a string literal");
            rest[..rest.find('"').unwrap()].to_string()
        })
        .collect();
    assert!(paths.len() >= 150, "only {} routes found", paths.len());
    paths
}

/// A path with something in each of its parameters.
fn filled(route: &str) -> String {
    route
        .split('/')
        .map(|s| if s.starts_with('{') { "x" } else { s })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn every_route_answers_401_without_a_login() {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    let mut open = Vec::new();
    let mut asked = 0;
    for route in routes() {
        let path = filled(&route);
        // The router itself says which methods a path has: asked for one no
        // route has, it names them. So a path read wrongly fails here.
        let known = send(
            rig.addr,
            "BREW",
            &path,
            &[("Cookie", &cookie), ("Origin", &rig.origin())],
            "",
        )
        .await;
        assert_eq!(known.status, 405, "{route} is not a route: {}", known.body);
        let methods = known
            .header("allow")
            .expect("the methods it has")
            .to_string();
        for method in methods.split(',').map(str::trim) {
            let reply = send(rig.addr, method, &path, &[], "").await;
            asked += 1;
            if reply.status != 401 {
                open.push(format!("{method} {route}"));
            }
            assert!(
                !reply.head.to_lowercase().contains("set-cookie"),
                "{method} {route}"
            );
        }
    }
    assert!(asked > 180, "{asked} requests");
    open.sort();
    open.dedup();
    // The login call is open and refuses an empty body; the login page is what
    // `/` shows. `/ui/x` is no file of the login page, so it is not here.
    assert_eq!(open, ["GET /", "HEAD /", "POST /api/login"]);

    for unknown in [
        "/api/not-a-route",
        "/nothing",
        "/api/tasks/../status",
        "/%2f",
        "//api/status",
    ] {
        assert_eq!(
            send(rig.addr, "GET", unknown, &[], "").await.status,
            401,
            "{unknown}"
        );
    }
}

#[tokio::test]
async fn the_root_is_the_login_page_or_the_app_and_always_answers_200() {
    let rig = rig_with_password().await;
    let page = send(rig.addr, "GET", "/", &[], "").await;
    assert_eq!(page.status, 200);
    assert!(page.body.contains(r#"data-login="ask""#), "{}", page.body);
    assert!(!page.body.contains("js/app.js"));
    assert_eq!(page.header("cache-control"), Some("no-store"));
    assert!(page
        .header("content-security-policy")
        .unwrap()
        .contains("form-action 'self'"));
    for file in crate::ui::LOGIN_ASSETS {
        assert_eq!(
            send(rig.addr, "GET", &format!("/ui/{file}"), &[], "")
                .await
                .status,
            200,
            "{file}"
        );
    }
    assert_eq!(
        send(rig.addr, "GET", "/ui/js/app.js", &[], "").await.status,
        401
    );

    let cookie = rig.log_in().await;
    let app = rig.get("/", &cookie).await;
    assert_eq!(app.status, 200);
    assert!(app.body.contains("js/app.js"));
    assert_eq!(rig.get("/ui/js/app.js", &cookie).await.status, 200);
    assert_eq!(rig.get("/api/status", &cookie).await.status, 200);
}

#[tokio::test]
async fn no_address_and_no_proxy_header_stands_in_for_a_login() {
    // The listener is on loopback and so is the caller: with a password set,
    // neither lets anyone in.
    let rig = rig(true).await;
    rig.set_password(PASSWORD).await;
    for headers in [
        vec![],
        vec![("X-Forwarded-For", "127.0.0.1")],
        vec![("Tailscale-User-Login", "owner@example.com")],
        vec![
            ("X-Forwarded-User", "owner"),
            ("X-Real-IP", "127.0.0.1"),
            ("Forwarded", "for=127.0.0.1"),
        ],
        vec![("Authorization", "Bearer anything")],
        vec![("Host", "localhost")],
    ] {
        assert_eq!(
            send(rig.addr, "GET", "/api/status", &headers, "")
                .await
                .status,
            401,
            "{headers:?}"
        );
    }
}

// ------------------------------------------------------------- agents' tokens

fn envelope(request: Ask, token: Option<&str>) -> String {
    serde_json::to_string(&Envelope {
        request,
        token: token.map(str::to_string),
    })
    .unwrap()
}

#[tokio::test]
async fn an_agents_token_on_rpc_is_that_agent_and_never_the_owner() {
    let rig = rig_with_password().await;
    let task = rig.run_with("run-token").await;
    let rpc = |body: String| async move { send(rig.addr, "POST", "/api/rpc", &[], &body).await };

    assert_eq!(
        rpc(envelope(Ask::Status, Some("run-token"))).await.status,
        200,
        "reading is open to an agent"
    );
    let report = serde_json::from_value(
        serde_json::json!({"status": "running", "message": "on it", "token": "run-token"}),
    )
    .unwrap();
    let reply = rpc(envelope(
        Ask::TaskReport {
            id: task.id.clone(),
            report,
        },
        Some("run-token"),
    ))
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);

    // Its role holds: these are the owner's.
    for request in [
        Ask::AgentRole {
            id: "demo/shell".into(),
            role: None,
        },
        Ask::LoginStatus,
        Ask::LogoutEverywhere,
        Ask::LoginSetPassword {
            password: Password::new("an agent's password"),
        },
    ] {
        let reply = rpc(envelope(request.clone(), Some("run-token"))).await;
        assert_eq!(
            (reply.status, reply.json()["code"].as_str()),
            (403, Some("denied")),
            "{request:?}: {}",
            reply.body
        );
    }

    // Unknown is refused as unknown; absent, empty or unreadable is no login.
    let unknown = rpc(envelope(Ask::Status, Some("somebody-elses"))).await;
    assert_eq!(unknown.status, 403);
    assert!(
        unknown.body.contains("no agent Factory knows"),
        "{}",
        unknown.body
    );
    for body in [
        envelope(Ask::Status, None),
        envelope(Ask::Status, Some("")),
        r#"{"op":"status","token":7}"#.into(),
        "junk".into(),
    ] {
        let reply = rpc(body.clone()).await;
        assert_eq!(
            (reply.status, reply.json()["code"].as_str()),
            (401, Some("login_required")),
            "{body}: {}",
            reply.body
        );
        assert!(
            reply.body.contains("--url"),
            "the command line learns what to do: {}",
            reply.body
        );
    }
    // Two tokens are not a way to show one to the gate and none to the engine.
    let twice = r#"{"op":"status","token":"run-token","token":""}"#;
    assert_ne!(rpc(twice.into()).await.status, 200);
    // A token opens the routes that take one, and no other.
    assert_eq!(
        send(
            rig.addr,
            "POST",
            "/api/tasks",
            &[],
            r#"{"title":"x","instructions":"x","estimate_seconds":600,"token":"run-token"}"#
        )
        .await
        .status,
        401
    );
}

#[tokio::test]
async fn what_an_agent_is_refused_is_on_record_once_and_counted_after() {
    let rig = rig_with_password().await;
    rig.run_with("run-token").await;
    let refused = || async {
        let entries = rig.engine.l4.store.entries("factory:access", 100).await;
        entries.unwrap()
    };
    let rpc = |ask: Ask, token: &'static str| {
        let body = envelope(ask, Some(token));
        async move { send(rig.addr, "POST", "/api/rpc", &[], &body).await.status }
    };

    // Allowed, and refused for another reason than a right: nothing to record.
    assert_eq!(rpc(Ask::Status, "run-token").await, 200);
    let missing = Ask::TaskGet { id: "nothing-here".into() };
    assert_eq!(rpc(missing, "run-token").await, 404);
    assert_eq!(refused().await.len(), 0);

    // Over HTTP a made-up token stops at the door, over the socket in the engine.
    for id in ["one", "two", "three"] {
        let path = format!("/api/tasks/{id}/report");
        let report = r#"{"status":"done","token":"made-up-token"}"#;
        assert_eq!(send(rig.addr, "POST", &path, &[], report).await.status, 403);
        assert_eq!(rpc(Ask::Status, "made-up-token").await, 403);
        assert_eq!(rpc(Ask::LogoutEverywhere, "run-token").await, 403);
        let envelope = serde_json::from_str(&envelope(Ask::BackupRun, Some("made-up-token"))).unwrap();
        let answer = rig.engine.handle(envelope).await;
        assert!(matches!(answer, Response::Error { ref code, .. } if code == "denied"), "{answer:?}");
    }
    let first = refused().await;
    let of = |entries: &[factory_core::task::TaskEntry]| -> Vec<(String, String, Option<u64>)> {
        let mut found: Vec<_> = entries
            .iter()
            .map(|e| (e.kind.as_str(), e.data.as_ref().unwrap()))
            .inspect(|(kind, _)| assert_eq!(*kind, "refused"))
            .map(|(_, d)| {
                let text = |key: &str| d[key].as_str().unwrap().to_string();
                (text("who"), text("request"), d["count"].as_u64())
            })
            .collect();
        found.sort();
        found
    };
    let line = |who: &str, request: &str, count| (who.to_string(), request.to_string(), count);
    let agent = "shell (worker) in demo";
    assert_eq!(
        of(&first),
        [
            line("an unknown token", "/api/rpc", None),
            line("an unknown token", "/api/tasks/*/report", None),
            line("an unknown token", "backup.run", None),
            line(agent, "login.logout_everywhere", None),
        ]
    );

    rig.engine.flush_refusals().await;
    let counted: Vec<_> = of(&refused().await).into_iter().filter(|l| l.2.is_some()).collect();
    assert_eq!(
        counted,
        [
            line("an unknown token", "/api/rpc", Some(2)),
            line("an unknown token", "/api/tasks/*/report", Some(2)),
            line("an unknown token", "backup.run", Some(2)),
            line(agent, "login.logout_everywhere", Some(2)),
        ]
    );
    let everything = serde_json::to_string(&refused().await).unwrap();
    for token in ["made-up-token", "run-token"] {
        assert!(!everything.contains(token), "{everything}");
    }
}

#[tokio::test]
async fn an_expired_token_is_refused_not_treated_as_absent() {
    let rig = rig_with_password().await;
    let task = rig.run_with("run-token").await;
    let done = r#"{"status":"done","result":"finished","token":"run-token"}"#;
    let path = format!("/api/tasks/{}/report", task.id);
    assert_eq!(send(rig.addr, "POST", &path, &[], done).await.status, 200);
    let cookie = rig.log_in().await;
    for headers in [
        vec![],
        vec![
            ("Cookie", cookie.as_str()),
            ("Origin", rig.origin().leak() as &str),
        ],
    ] {
        let reply = send(
            rig.addr,
            "POST",
            "/api/rpc",
            &headers,
            &envelope(Ask::Status, Some("run-token")),
        )
        .await;
        assert_eq!(reply.status, 403, "with a login or without: {}", reply.body);
    }
}

#[tokio::test]
async fn the_routes_with_a_token_in_the_body_take_it_and_nothing_else() {
    let rig = rig_with_password().await;
    let task = rig.run_with("run-token").await;
    let other = rig.run_with("other-token").await;
    let body = |token: Option<&str>, mut fields: serde_json::Value| {
        if let Some(token) = token {
            fields["token"] = token.into();
        }
        fields.to_string()
    };
    let suggestion = serde_json::json!({"kind": "docs", "target": "a page", "summary": "stale"});
    let report = serde_json::json!({"status": "running", "message": "on it"});
    let page = serde_json::json!({"scope": "demo", "name": "board", "html": "<p>board</p>"});
    for (path, fields) in [
        (format!("/api/tasks/{}/report", task.id), report.clone()),
        (format!("/api/tasks/{}/suggest", task.id), suggestion),
        ("/api/pages/publish".to_string(), page),
    ] {
        let send = |token: Option<&'static str>| {
            let (path, body) = (path.clone(), body(token, fields.clone()));
            async move { send(rig.addr, "POST", &path, &[], &body).await }
        };
        assert_eq!(send(None).await.status, 401, "{path}");
        assert_eq!(send(Some("")).await.status, 401, "{path}");
        assert_eq!(send(Some("unknown")).await.status, 403, "{path}");
        let own = send(Some("run-token")).await;
        // Publishing needs a grant of its own, which this role may lack; what
        // matters is that the agent's role is what answers.
        assert!(
            own.status == 200 || own.json()["code"] == "denied",
            "{path}: {}",
            own.body
        );
    }
    let theirs = send(
        rig.addr,
        "POST",
        &format!("/api/tasks/{}/report", other.id),
        &[],
        &body(Some("run-token"), report),
    )
    .await;
    assert_eq!(
        theirs.status, 403,
        "one run's token does not report on another's: {}",
        theirs.body
    );
}

// ------------------------------------------------------ logins and their cookie

#[tokio::test]
async fn the_cookie_is_the_browsers_alone_and_secure_only_over_https() {
    let rig = rig_with_password().await;
    let plain = rig.try_password(PASSWORD).await;
    let cookie = plain.header("set-cookie").unwrap().to_string();
    for attribute in [
        "; HttpOnly",
        "; SameSite=Strict",
        "; Path=/",
        "; Max-Age=2592000",
    ] {
        assert!(cookie.contains(attribute), "{attribute} missing");
    }
    assert!(!cookie.contains("Secure"));

    let host = "factory.example.net";
    let body = serde_json::json!({ "password": PASSWORD }).to_string();
    let headers = [("Host", host), ("Origin", "https://factory.example.net")];
    let https = send(rig.addr, "POST", "/api/login", &headers, &body).await;
    let cookie = https.header("set-cookie").unwrap().to_string();
    assert!(cookie.starts_with("__Host-factory-") && cookie.ends_with("; Secure"));
    let cookie = cookie.split(';').next().unwrap().to_string();
    let reply = send(
        rig.addr,
        "GET",
        "/api/login",
        &[("Host", host), ("Cookie", &format!("other=1; {cookie}"))],
        "",
    )
    .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json()["data"]["login"]["sessions"], 2);
    assert!(reply.json()["data"]["login"]["expires_at"].is_string());
}

#[tokio::test]
async fn logging_out_ends_one_login_and_everywhere_ends_all() {
    let rig = rig_with_password().await;
    let (a, b, c) = (rig.log_in().await, rig.log_in().await, rig.log_in().await);
    let out = rig.post("/api/logout", &a, "").await;
    assert_eq!(out.status, 200);
    assert!(out.header("set-cookie").unwrap().contains("Max-Age=0"));
    assert_eq!(rig.get("/api/status", &a).await.status, 401);
    assert_eq!(rig.get("/api/status", &b).await.status, 200);
    assert_eq!(rig.post("/api/logout-everywhere", &b, "").await.status, 200);
    for cookie in [&b, &c] {
        assert_eq!(rig.get("/api/status", cookie).await.status, 401);
    }
}

#[tokio::test]
async fn a_new_password_ends_every_login_and_the_old_one() {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    rig.set_password("quite another password").await;
    assert_eq!(rig.get("/api/status", &cookie).await.status, 401);
    assert_eq!(rig.try_password(PASSWORD).await.status, 401);
    assert_eq!(rig.try_password("quite another password").await.status, 200);
}

#[tokio::test]
async fn the_password_changes_over_the_socket_alone() {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    let body = envelope(
        Ask::LoginSetPassword {
            password: Password::new("from an open browser"),
        },
        None,
    );
    let reply = rig.post("/api/rpc", &cookie, &body).await;
    assert_eq!(reply.status, 403, "{}", reply.body);
    assert_eq!(
        rig.post("/api/rpc", &cookie, &envelope(Ask::Status, None))
            .await
            .status,
        200,
        "a login is the owner there otherwise"
    );
    let short = rig
        .engine
        .handle_request(Ask::LoginSetPassword {
            password: Password::new("short"),
        })
        .await;
    assert!(
        matches!(short, Response::Error { ref code, .. } if code == "bad_request"),
        "{short:?}"
    );
    assert_eq!(
        rig.get("/api/status", &cookie).await.status,
        200,
        "a refused password changes nothing"
    );
}

#[tokio::test]
async fn a_login_outlives_the_daemon() {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    let restarted = engine_at(&rig.root);
    let addr = mount(&restarted, false).await;
    assert_eq!(
        send(addr, "GET", "/api/status", &[("Cookie", &cookie)], "")
            .await
            .status,
        200
    );
    assert_eq!(send(addr, "GET", "/api/status", &[], "").await.status, 401);
}

#[tokio::test]
async fn guessing_is_slowed_for_everyone_and_set_password_is_the_way_back() {
    let rig = rig_with_password().await;
    let open = rig.log_in().await;
    for _ in 0..5 {
        assert_eq!(rig.try_password("not the password").await.status, 401);
    }
    let reply = rig.try_password(PASSWORD).await;
    assert_eq!(reply.status, 429, "the right one is not looked at either");
    assert_eq!(reply.header("retry-after"), Some("1"));
    assert_eq!(
        rig.get("/api/status", &open).await.status,
        200,
        "a login that is open is not touched"
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        rig.try_password(PASSWORD).await.status,
        200,
        "after the wait it is"
    );

    for _ in 0..5 {
        rig.try_password("not the password").await;
    }
    rig.set_password("a way back in again").await;
    assert_eq!(rig.try_password("a way back in again").await.status, 200);
}

#[tokio::test]
async fn a_burst_of_guesses_is_held_to_the_same_count() {
    let rig = rig_with_password().await;
    let replies =
        futures_util::future::join_all((0..40).map(|_| rig.try_password("not the password"))).await;
    let checked = replies.iter().filter(|r| r.status == 401).count();
    assert!((5..=7).contains(&checked), "{checked} of 40 were checked");
}

#[tokio::test]
async fn the_journal_counts_a_flood_and_names_no_secret() {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    for _ in 0..30 {
        rig.try_password("a wrong guess").await;
    }
    assert_eq!(
        rig.journal()
            .await
            .iter()
            .filter(|e| e.kind == "login_failed")
            .count(),
        1
    );
    assert!(rig.engine.flush_failed_logins().await);
    rig.post("/api/logout", &cookie, "").await;
    let journal = rig.journal().await;
    let failed: Vec<_> = journal
        .iter()
        .filter(|e| e.kind == "login_failed")
        .collect();
    assert_eq!(failed.len(), 2, "{failed:?}");
    let data = failed
        .iter()
        .find_map(|e| e.data.as_ref().filter(|d| d["wrong"].is_number()))
        .unwrap();
    assert_eq!(
        data["wrong"].as_u64().unwrap() + data["unchecked"].as_u64().unwrap(),
        29
    );
    for kind in ["login_password_set", "login", "logout"] {
        assert!(journal.iter().any(|e| e.kind == kind), "{kind} missing");
    }
    let text = serde_json::to_string(&journal).unwrap();
    let secret = cookie.split_once('=').unwrap().1;
    for kept_out in [PASSWORD, "a wrong guess", secret, "127.0.0.1", "argon2"] {
        assert!(!text.contains(kept_out), "{kept_out} is in the journal");
    }
}

/// Everything logged on this thread, down to the server's own traces.
#[derive(Clone, Default)]
struct Log(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn the_log_names_neither_password_nor_session() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _here = tracing::subscriber::set_default(subscriber);
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    rig.try_password("a wrong guess").await;
    rig.get("/api/status", &cookie).await;
    // A disk that takes nothing is what makes this file log about a login.
    std::fs::remove_dir_all(rig.root.join(".factory/secrets")).unwrap();
    std::fs::write(rig.root.join(".factory/secrets"), "in the way").unwrap();
    let second = rig.log_in().await;
    assert_eq!(
        rig.get("/api/status", &second).await.status,
        200,
        "logged in all the same"
    );
    let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(
        text.contains("a login could not be written down"),
        "this listens to nothing: {text}"
    );
    for secret in [
        PASSWORD,
        "a wrong guess",
        cookie.split_once('=').unwrap().1,
        second.split_once('=').unwrap().1,
    ] {
        assert!(!text.contains(secret), "{secret} is in the log");
    }
}

// ---------------------------------------------------------- where a page is from

#[tokio::test]
async fn a_page_of_another_address_cannot_use_the_login() {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    let own = rig.origin();
    let other_port = format!("http://127.0.0.1:{}", rig.addr.port() ^ 1);
    for origin in ["http://evil.example", "null", other_port.as_str(), ""] {
        for (method, path) in [
            ("POST", "/api/backup/run"),
            ("DELETE", "/api/tasks/x"),
            ("POST", "/api/logout"),
        ] {
            let reply = send(
                rig.addr,
                method,
                path,
                &[("Cookie", &cookie), ("Origin", origin)],
                "",
            )
            .await;
            assert_eq!(reply.status, 403, "{method} {path} from {origin:?}");
        }
    }
    let unnamed = send(rig.addr, "POST", "/api/logout", &[("Cookie", &cookie)], "").await;
    assert_eq!(unnamed.status, 403, "a cookie needs an origin beside it");
    assert_eq!(
        rig.get("/api/status", &cookie).await.status,
        200,
        "none of them logged it out"
    );
    let reply = send(
        rig.addr,
        "POST",
        "/api/login",
        &[("Origin", "http://evil.example")],
        &format!(r#"{{"password":"{PASSWORD}"}}"#),
    )
    .await;
    assert_eq!(reply.status, 403);
    assert_eq!(
        send(
            rig.addr,
            "POST",
            "/api/logout",
            &[("Cookie", &cookie), ("Origin", &own)],
            ""
        )
        .await
        .status,
        200
    );
}

#[test]
fn an_origin_is_compared_whole() {
    for (origin, host, same) in [
        ("https://factory.example.net", "factory.example.net", true),
        (
            "https://factory.example.net",
            "factory.example.net:443",
            true,
        ),
        (
            "https://Factory.example.net:8443",
            "factory.example.net:8443",
            true,
        ),
        ("http://[::1]:8787", "[::1]:8787", true),
        ("http://localhost:8787", "localhost:8788", false),
        (
            "http://factory.example.net.evil.example",
            "factory.example.net",
            false,
        ),
        ("http://evil.example", "factory.example.net", false),
        ("file://", "", false),
        ("null", "null", false),
    ] {
        assert_eq!(same_origin(origin, Some(host)), same, "{origin} at {host}");
    }
    assert!(!same_origin("http://localhost", None));
    for (host, own) in [
        ("localhost:8787", true),
        ("127.0.0.1", true),
        ("[::1]:8787", true),
        ("[::1]", true),
        ("factory.example.net", false),
        ("127.0.0.1.evil.example:80", false),
        ("192.0.2.7:8787", false),
        ("", false),
    ] {
        assert_eq!(names_this_machine(host), own, "{host}");
    }
}

// -------------------------------------------------------------------- sockets

/// A WebSocket spoken by hand: the handshake's status, and the stream after it.
async fn upgrade(addr: SocketAddr, path: &str, headers: &[(&str, &str)]) -> (u16, TcpStream) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut head = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    );
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    stream
        .write_all(format!("{head}\r\n").as_bytes())
        .await
        .unwrap();
    let mut seen = Vec::new();
    while !seen.ends_with(b"\r\n\r\n") {
        seen.push(stream.read_u8().await.unwrap());
    }
    let status = String::from_utf8(seen)
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, stream)
}

/// Read frames until the server closes, and the code it closes with.
async fn close_code(mut stream: TcpStream) -> u16 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let opcode = stream.read_u8().await.unwrap() & 0x0f;
            let length = match stream.read_u8().await.unwrap() {
                126 => stream.read_u16().await.unwrap() as usize,
                127 => stream.read_u64().await.unwrap() as usize,
                short => short as usize,
            };
            let mut payload = vec![0; length];
            stream.read_exact(&mut payload).await.unwrap();
            if opcode == 8 {
                return u16::from_be_bytes([payload[0], payload[1]]);
            }
        }
    })
    .await
    .expect("the socket was never closed")
}

const SOCKETS: [&str; 2] = ["/ws", "/ws/term?kind=run&id=x"];

#[tokio::test]
async fn both_sockets_need_a_login_and_our_own_page() {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    let origin = rig.origin();
    for path in SOCKETS {
        assert_eq!(
            upgrade(rig.addr, path, &[("Origin", &origin)]).await.0,
            401,
            "{path}"
        );
        assert_eq!(
            upgrade(
                rig.addr,
                path,
                &[("Origin", &origin), ("Cookie", "factory-x=1")]
            )
            .await
            .0,
            401,
            "{path}"
        );
        for foreign in ["http://evil.example", "null"] {
            assert_eq!(
                upgrade(rig.addr, path, &[("Origin", foreign), ("Cookie", &cookie)])
                    .await
                    .0,
                403,
                "{path}"
            );
        }
        assert_eq!(
            upgrade(rig.addr, path, &[("Cookie", &cookie)]).await.0,
            403,
            "{path}"
        );
        assert_eq!(
            upgrade(rig.addr, path, &[("Origin", &origin), ("Cookie", &cookie)])
                .await
                .0,
            101,
            "{path}"
        );
    }
}

#[tokio::test]
async fn open_sockets_close_when_their_login_ends_and_no_other() {
    let rig = rig_with_password().await;
    let (mine, theirs) = (rig.log_in().await, rig.log_in().await);
    let origin = rig.origin();
    let open = |cookie: &str, path: &'static str| {
        let headers = [
            ("Origin".to_string(), origin.clone()),
            ("Cookie".to_string(), cookie.to_string()),
        ];
        async move {
            let headers: Vec<(&str, &str)> = headers
                .iter()
                .map(|(n, v)| (n.as_str(), v.as_str()))
                .collect();
            let (status, stream) = upgrade(rig.addr, path, &headers).await;
            assert_eq!(status, 101);
            stream
        }
    };
    let (events, terminal) = (open(&mine, SOCKETS[0]).await, open(&mine, SOCKETS[1]).await);
    let (other, another) = (
        open(&theirs, SOCKETS[0]).await,
        open(&theirs, SOCKETS[1]).await,
    );
    rig.post("/api/logout", &mine, "").await;
    assert_eq!(close_code(events).await, 4401);
    assert_eq!(close_code(terminal).await, 4401);
    let still = tokio::time::timeout(Duration::from_millis(600), close_code(other)).await;
    assert!(still.is_err(), "somebody else's login goes on");
    rig.set_password("quite another password").await;
    assert_eq!(close_code(another).await, 4401);
}

// ---------------------------------------------------------- no password is set

#[tokio::test]
async fn without_a_password_this_machine_is_let_in_and_its_name_is_checked() {
    let rig = rig(true).await;
    assert_eq!(
        send(rig.addr, "GET", "/api/status", &[], "").await.status,
        200
    );
    assert_eq!(
        send(
            rig.addr,
            "POST",
            "/api/rpc",
            &[],
            &envelope(Ask::Status, None)
        )
        .await
        .status,
        200
    );
    let page = send(rig.addr, "GET", "/", &[], "").await;
    assert!(page.body.contains("js/app.js"));
    assert_eq!(upgrade(rig.addr, "/ws", &[]).await.0, 101);

    // Through a proxy, or by a name another site pointed here.
    for host in ["factory.example.net", "rebound.example:8787"] {
        let origin = format!("http://{host}");
        let headers = [("Host", host), ("Origin", origin.as_str())];
        let reply = send(
            rig.addr,
            "POST",
            "/api/rpc",
            &headers,
            &envelope(Ask::Status, None),
        )
        .await;
        assert_eq!(
            (reply.status, reply.json()["code"].as_str()),
            (401, Some("no_password")),
            "{host}"
        );
        assert!(send(rig.addr, "GET", "/", &headers, "")
            .await
            .body
            .contains(r#"data-login="unset""#));
    }
    let foreign = [("Origin", "http://evil.example")];
    assert_eq!(
        send(rig.addr, "POST", "/api/backup/run", &foreign, "")
            .await
            .status,
        403
    );
    assert_eq!(
        upgrade(rig.addr, "/ws/term?kind=run&id=x", &foreign)
            .await
            .0,
        403
    );

    // Setting one closes what was open without it.
    let (_, socket) = upgrade(rig.addr, "/ws", &[]).await;
    rig.set_password(PASSWORD).await;
    assert_eq!(close_code(socket).await, 4401);
    assert_eq!(
        send(rig.addr, "GET", "/api/status", &[], "").await.status,
        401
    );
}

#[tokio::test]
async fn without_a_password_a_listener_past_loopback_answers_agents_only() {
    let rig = rig(false).await;
    rig.run_with("run-token").await;
    let page = send(rig.addr, "GET", "/", &[], "").await;
    assert_eq!(page.status, 200);
    assert!(
        page.body.contains(r#"data-login="unset""#)
            && page.body.contains("factory login set-password")
    );
    let reply = send(rig.addr, "GET", "/api/status", &[], "").await;
    assert_eq!(reply.status, 401);
    assert!(
        reply.body.contains("factory login set-password"),
        "{}",
        reply.body
    );
    let login = rig.try_password(PASSWORD).await;
    assert_eq!(
        (login.status, login.json()["code"].as_str()),
        (401, Some("no_password"))
    );
    assert_eq!(
        upgrade(rig.addr, "/ws", &[("Origin", &rig.origin())])
            .await
            .0,
        401
    );
    assert_eq!(
        send(
            rig.addr,
            "POST",
            "/api/rpc",
            &[],
            &envelope(Ask::Status, Some("run-token"))
        )
        .await
        .status,
        200
    );
}

// --------------------------------------------------------------------- pages

#[tokio::test]
async fn a_page_is_served_to_a_login_under_the_policy_that_keeps_it_from_using_one() -> Result<()> {
    let rig = rig_with_password().await;
    let cookie = rig.log_in().await;
    let body = r#"{"scope":"demo","name":"board","html":"<p>board</p>","data":{"n":1}}"#;
    let reply = rig.post("/api/pages/publish", &cookie, body).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let refused = send(rig.addr, "GET", "/pages/demo/board", &[], "").await;
    assert_eq!(refused.status, 401);
    assert!(refused
        .header("content-security-policy")
        .unwrap()
        .contains("sandbox allow-scripts"));
    let page = rig.get("/pages/demo/board", &cookie).await;
    assert_eq!((page.status, page.body.as_str()), (200, "<p>board</p>"));
    let csp = page.header("content-security-policy").unwrap();
    assert!(
        csp.contains("connect-src 'none'") && !csp.contains("allow-same-origin"),
        "{csp}"
    );
    assert!(page.header("set-cookie").is_none());
    let data = rig
        .get("/api/pages/data?scope=demo&name=board", &cookie)
        .await;
    assert_eq!(data.json()["data"]["content"]["data"]["n"], 1);
    Ok(())
}
