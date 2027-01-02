//! A channel of kind `email` against a mail server of our own on 127.0.0.1,
//! with real `curl` and a real database (`#463`): what arrives, what is
//! never sent twice, and what is written down about it. The daily report's
//! tests (`outbox_report_tests.rs`) use the same rig. Time is an argument;
//! nothing here waits for a clock, and nothing leaves this machine.

use crate::engine::Engine;
use crate::interfaces::telegram::engine_tests::{fresh_token, private_file, FakeBotApi, QuietRuntime};
use chrono::{DateTime, Utc};
use factory_core::config::{Config, Factory, Scope};
use factory_core::protocol::{Envelope, NotifyOutcome, Payload, Request, Response};
use factory_core::task::TaskEntry;
use factory_environment::channel_queue::ClaimedMessage;
use factory_environment::mail::reading::{header, part};
use factory_kernel::DeliveryState;
use factory_plugins::{Registry, SqliteStore};
use factory_process::owner_messages::sync::Gathered;
use factory_process::owner_messages::{self as om, Class, OwnerItem, OwnerMessage, State, OUTBOX_JOURNAL};
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub(crate) const FROM: &str = "factory@markerdomain.example";
pub(crate) const TO: &str = "owner@markerdomain.example";
const USER: &str = "factory-login";
const PASSWORD: &str = "MARKERPASS";
/// `\0factory-login\0MARKERPASS` in base64: what `AUTH PLAIN` says.
const LOGIN: &str = "AGZhY3RvcnktbG9naW4ATUFSS0VSUEFTUw==";
const PHONE: i64 = 4242424242;

/// What the server does with a mail.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Takes,
    /// Takes it, says so, and is gone before the goodbye.
    TakesAndBreaksOff,
    /// Has all of it, and is gone without a word.
    BreaksOff,
    /// Has all of it, and says nothing until the other side is gone.
    Holds,
    RefusesTheAddress,
    RefusesTheText,
    RefusesTheLogin,
    HasNoLogin,
}

/// One mail the server had all of.
#[derive(Clone)]
pub(crate) struct Mail {
    pub(crate) login: Option<String>,
    pub(crate) envelope: (String, String),
    pub(crate) message: String,
}

impl Mail {
    pub(crate) fn subject(&self) -> String {
        header(&self.message, "Subject").unwrap()
    }
    pub(crate) fn text(&self) -> String {
        part(&self.message, "plain").unwrap()
    }
    pub(crate) fn html(&self) -> Option<String> {
        part(&self.message, "html")
    }
}

#[derive(Clone)]
pub(crate) struct FakeMailServer {
    port: u16,
    mode: Arc<Mutex<Mode>>,
    mails: Arc<Mutex<Vec<Mail>>>,
    /// The connections a mail is held on.
    held: Arc<Mutex<Vec<TcpStream>>>,
}

impl FakeMailServer {
    pub(crate) fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self { port: listener.local_addr().unwrap().port(), mode: Arc::new(Mutex::new(Mode::Takes)), mails: Default::default(), held: Default::default() };
        let here = server.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let here = here.clone();
                std::thread::spawn(move || {
                    let _ = here.serve(&stream);
                    let _ = stream.shutdown(Shutdown::Both);
                });
            }
        });
        server
    }

    pub(crate) fn mode(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }

    /// End the connections that [`Mode::Holds`] holds.
    pub(crate) fn hang_up(&self) {
        for stream in self.held.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub(crate) fn mails(&self) -> Vec<Mail> {
        self.mails.lock().unwrap().clone()
    }

    fn serve(&self, stream: &TcpStream) -> std::io::Result<()> {
        let mut lines = BufReader::new(stream.try_clone()?);
        let mut out = stream.try_clone()?;
        let mut say = |line: &str| out.write_all(format!("{line}\r\n").as_bytes());
        let mut next = || {
            let mut line = Vec::new();
            lines.read_until(b'\n', &mut line).map(|n| (n > 0).then(|| String::from_utf8_lossy(&line).into_owned()))
        };
        let mut mail = Mail { login: None, envelope: Default::default(), message: String::new() };
        let address = |line: &str| line.split(['<', '>']).nth(1).unwrap_or_default().to_string();
        say("220 fake ESMTP")?;
        while let Some(line) = next()? {
            let mode = *self.mode.lock().unwrap();
            let line = line.trim_end();
            match line.split([' ', ':']).next().unwrap_or_default().to_ascii_uppercase().as_str() {
                "EHLO" if mode == Mode::HasNoLogin => say("250 fake")?,
                "EHLO" => say("250-fake\r\n250 AUTH PLAIN")?,
                "AUTH" => {
                    say("334 ")?;
                    mail.login = next()?.map(|l| l.trim_end().to_string());
                    say(if mode == Mode::RefusesTheLogin { "535 5.7.8 factory-login is not known here" } else { "235 welcome" })?;
                }
                "MAIL" => (mail.envelope.0, _) = (address(line), say("250 ok")?),
                "RCPT" if mode == Mode::RefusesTheAddress => say(&format!("550 5.1.1 <{}> is not here", address(line)))?,
                "RCPT" => (mail.envelope.1, _) = (address(line), say("250 ok")?),
                "DATA" if mode == Mode::RefusesTheText => say("554 5.7.1 no")?,
                "DATA" => {
                    say("354 go on")?;
                    loop {
                        match next()? {
                            None => return Ok(()),
                            Some(line) if line == ".\r\n" => break,
                            Some(line) => mail.message.push_str(line.strip_prefix('.').unwrap_or(&line)),
                        }
                    }
                    if mode == Mode::Holds {
                        self.held.lock().unwrap().push(stream.try_clone()?);
                    }
                    self.mails.lock().unwrap().push(mail.clone());
                    match mode {
                        Mode::BreaksOff => return Ok(()),
                        Mode::Holds => return next().map(|_| ()),
                        _ => say("250 2.0.0 queued")?,
                    }
                    if mode == Mode::TakesAndBreaksOff {
                        return Ok(());
                    }
                }
                "QUIT" => return say("221 bye"),
                _ => say("500 what")?,
            }
        }
        Ok(())
    }
}

pub(crate) fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

/// An instance with the scopes `demo` and `private`, a mail channel `mail`
/// and a Telegram one, `phone`.
pub(crate) struct Rig {
    pub(crate) engine: Arc<Engine>,
    pub(crate) root: PathBuf,
    pub(crate) server: FakeMailServer,
    pub(crate) bot: FakeBotApi,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `mail` is what else the mail channel says; `block` is the root config's
/// `notifications:`.
pub(crate) fn rig(mail: &str, block: &str) -> Rig {
    let (server, bot) = (FakeMailServer::start(), FakeBotApi::start());
    let root = std::env::temp_dir().join(format!("factory-mail-{}", uuid::Uuid::new_v4()));
    for dir in [".factory", "projects/demo", "projects/private"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    private_file(&root.join(".factory/bot-token"), &format!("{}\n", fresh_token()));
    private_file(&root.join(".factory/mail-password"), &format!("{PASSWORD}\n"));
    let file = |name: &str| root.join(".factory").join(name).display().to_string();
    let text = format!(
        "version: 1\n\
         instance: {{ id: test, name: test }}\n\
         daemon: {{ power_assertion: false }}\n\
         secrets:\n\
         - {{ name: bot-token, kind: token, source: {{ from: file, path: {} }}, expires: never }}\n\
         - {{ name: mail-password, kind: password, source: {{ from: file, path: {} }}, expires: never }}\n\
         channels:\n\
         - {{ name: mail, kind: email, smtp: 'smtp://127.0.0.1:{}', user: {{ from: command, run: 'printf {USER}' }}, password: {{ secret: mail-password }}, \
         from: {{ from: command, run: 'printf {FROM}' }}, to: {{ from: command, run: 'printf {TO}' }}{mail} }}\n\
         - {{ name: phone, kind: telegram, token: {{ secret: bot-token }}, chat: {{ from: command, run: 'printf {PHONE}' }}, api: '{}' }}\n\
         {block}",
        file("bot-token"),
        file("mail-password"),
        server.port,
        bot.api(),
    );
    std::fs::write(root.join(".factory/config.yaml"), &text).unwrap();
    let engine = engine(&root);
    Rig { engine, root, server, bot }
}

/// The daemon as it would start on what is in `root`.
fn engine(root: &std::path::Path) -> Arc<Engine> {
    let text = std::fs::read_to_string(root.join(".factory/config.yaml")).unwrap();
    let mut config: Config = serde_yaml_ng::from_str(&text).unwrap();
    for name in ["demo", "private"] {
        let scope: Scope = serde_yaml_ng::from_str(&format!("id: {name}-id\nname: {name}\npath: projects/{name}\nruntime: quiet\n")).unwrap();
        config.scopes.push(scope);
    }
    config.validate().unwrap();
    let database = root.join(".factory/factory.sqlite");
    let store: Arc<dyn factory_core::adapter::TaskStore> = Arc::new(SqliteStore::open(&database).unwrap());
    let mut registry = Registry::with_builtins();
    registry.add_runtime(Arc::new(QuietRuntime::default()), "test");
    let engine = Engine::new(Factory { root: root.to_path_buf(), config }, registry, store, PathBuf::from("/bin/factory"), Vec::new())
        .with_channel_ledger(factory_environment::channel_ledger::ChannelLedger::open(&database).unwrap())
        .with_owner_message_store(om::store::OwnerMessageStore::open(&database).unwrap())
        .with_channel_queue(factory_environment::channel_queue::ChannelQueue::open(&database).unwrap());
    Arc::new(engine)
}

impl Rig {
    /// The daemon went down and is up again.
    pub(crate) fn restart(&mut self) {
        self.engine = engine(&self.root);
    }

    pub(crate) async fn owner(&self, request: Request) -> Payload {
        match self.engine.handle(Envelope { request, token: None }).await {
            Response::Ok { data } => data,
            other => panic!("{other:?}"),
        }
    }

    pub(crate) async fn pass(&self, items: &[OwnerItem], now: &str) {
        self.engine.l4_service().outbox_pass(Gathered { items: items.to_vec(), ..Default::default() }, at(now)).await.unwrap();
    }

    pub(crate) async fn messages(&self) -> Vec<OwnerMessage> {
        match self.owner(Request::OwnerMessages { open_only: false, limit: None, show: None, class: None }).await {
            Payload::OwnerMessages { messages, .. } => messages,
            other => panic!("{other:?}"),
        }
    }

    pub(crate) async fn message(&self, key: &str) -> OwnerMessage {
        self.messages().await.into_iter().find(|m| m.item.key.starts_with(key)).unwrap_or_else(|| panic!("no message {key}"))
    }

    pub(crate) async fn outbox_journal(&self) -> Vec<TaskEntry> {
        self.engine.l4.store.entries(OUTBOX_JOURNAL, 500).await.unwrap()
    }

    /// Everything Factory wrote down outside the rows that are the owner's
    /// to read: the whole journal, as text.
    pub(crate) fn journal_text(&self) -> String {
        let conn = rusqlite::Connection::open(self.root.join(".factory/factory.sqlite")).unwrap();
        let mut query = conn.prepare("SELECT task_id || ' ' || data FROM task_entries").unwrap();
        let rows: Vec<String> = query.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        rows.join("\n")
    }
}

/// The channel `mac`, which a bridge carries: in front of a block, where the
/// channels are.
pub(crate) const MAC: &str = "- { name: mac, kind: imessage, to: { from: command, run: 'printf owner@example.com' } }\n";

/// That bridge.
impl Rig {
    /// The next message for it.
    pub(crate) async fn claim(&self) -> Option<ClaimedMessage> {
        match self.owner(Request::ChannelClaim { channel: "mac".into(), bridge: "b1".into(), problem: None }).await {
            Payload::ChannelClaimed { claim } => claim.message,
            other => panic!("{other:?}"),
        }
    }

    pub(crate) async fn carried(&self, message: &ClaimedMessage, state: DeliveryState) {
        let error = (state == DeliveryState::Failed).then(|| "the send command ended with exit status 1".to_string());
        self.owner(Request::ChannelReport { channel: "mac".into(), id: message.id.clone(), state, channel_id: Some("guid-1".into()), error }).await;
    }
}

/// An item of a source this file invents.
pub(crate) fn item(key: &str, class: Class, scope: &str) -> OwnerItem {
    OwnerItem {
        key: key.into(),
        kind: om::KIND_SERVER.into(),
        source: om::SOURCE_ENVIRONMENTS.into(),
        class,
        severity: None,
        scope: Some(scope.into()),
        task_id: None,
        run_id: None,
        agent: None,
        title: format!("Größe of {key}"),
        text: format!("text of {key}\n.\n..and dots"),
        href: format!("#{scope}/proc/environments"),
        since: at("2026-11-02T09:00:00Z"),
        asked: None,
        choice: None,
        actions: Vec::new(),
        recommendation: None,
        tried: None,
        why_owner: None,
        also_of: Vec::new(),
    }
}

const ROUTES: &str = "\
notifications:
  timezone: Europe/Berlin
  language: de
  sensitive: [private]
  routes:
    urgent: { channel: phone, fallback: mail }
    question: { channel: mail }
";

#[tokio::test]
async fn a_message_arrives_as_a_mail_with_a_subject_that_says_what_it_is() {
    let rig = rig("", ROUTES);
    rig.pass(&[item("q", Class::Question, "demo")], "2026-11-02T09:00:00Z").await;
    let [mail] = rig.server.mails().try_into().unwrap_or_else(|m: Vec<_>| panic!("{} mails", m.len()));
    assert_eq!(mail.login.as_deref(), Some(LOGIN));
    assert_eq!(mail.envelope, (FROM.to_string(), TO.to_string()));
    assert_eq!(header(&mail.message, "From").unwrap(), format!("Factory <{FROM}>"));
    assert_eq!(header(&mail.message, "To").unwrap(), format!("<{TO}>"));
    for name in ["Date", "Message-ID", "MIME-Version"] {
        assert!(header(&mail.message, name).is_some(), "{name}: {}", mail.message);
    }
    assert_eq!(mail.subject(), "Braucht dich: Größe of q (demo)");
    let text = mail.text();
    assert!(text.contains("Größe of q") && text.contains("text of q\n.\n..and dots"), "{text}");
    assert_eq!(mail.html(), None, "an outbox message has the one body");
    let message = rig.message("q").await;
    assert_eq!((message.state, message.sends, message.channel.as_deref(), message.error), (State::Sent, 1, Some("mail"), None));
}

#[tokio::test]
async fn as_the_fallback_it_says_what_the_other_channel_would_have() {
    let rig = rig("", ROUTES);
    rig.pass(&[item("first", Class::Urgent, "demo")], "2026-11-02T09:00:00Z").await;
    assert!(rig.server.mails().is_empty());
    rig.bot.close(&[PHONE]);
    rig.pass(&[item("first", Class::Urgent, "demo"), item("u", Class::Urgent, "demo")], "2026-11-02T09:01:00Z").await;
    let mails = rig.server.mails();
    assert_eq!(mails.len(), 1);
    assert_eq!(mails[0].subject(), "Dringend: Größe of u (demo)");
    assert!(mails[0].text().contains("text of u") && mails[0].text().contains("phone"), "it says what it stands in for: {}", mails[0].text());
}

/// A channel with a bridge takes everything and says later that it did not
/// go: the mail comes after that, and not with the send.
#[tokio::test]
async fn as_the_fallback_of_a_bridge_it_comes_when_the_bridge_is_silent_or_could_not_send() {
    let routes = ROUTES.replace("question: { channel: mail }", "question: { channel: mac, fallback: mail, fallback_after: 10m }");
    for bounced in [false, true] {
        let rig = rig("", &format!("{MAC}{routes}"));
        let asks = [item("q", Class::Question, "demo"), item("secret", Class::Question, "private")];
        rig.pass(&asks, "2026-11-02T09:00:00Z").await;
        if bounced {
            while let Some(message) = rig.claim().await {
                rig.carried(&message, DeliveryState::Failed).await;
            }
        } else {
            rig.pass(&asks, "2026-11-02T09:09:00Z").await;
            assert!(rig.server.mails().is_empty());
        }
        for now in ["2026-11-02T09:10:00Z", "2026-11-02T09:11:00Z"] {
            rig.pass(&asks, now).await;
        }
        let mut mails = rig.server.mails();
        mails.sort_by_key(|m| m.text().contains("private"));
        assert_eq!(mails.len(), 2, "each of them once");
        assert_eq!(mails[0].subject(), "Braucht dich: Größe of q (demo)");
        let text = mails[0].text();
        assert!(text.contains("text of q\n.\n..and dots") && text.contains("Der Kanal mac hat nicht funktioniert"), "{text}");
        // The Mac may have its words, a mail only its number.
        assert!(!mails[1].message.contains("secret") && !mails[1].subject().contains("secret"), "{}", mails[1].text());
        assert_eq!(rig.claim().await, None, "the bridge does not send it as well");
        let message = rig.message("q").await;
        assert_eq!((message.state, message.channel.as_deref(), message.sends), (State::Sent, Some("mail"), 1));
    }
}

/// The server has the mail and says nothing: until it does, whatever is
/// behind it in the same pass waits.
#[tokio::test]
async fn what_is_urgent_does_not_wait_behind_a_mail() {
    let rig = rig("", &ROUTES.replace("channel: phone, fallback: mail", "channel: phone"));
    rig.server.mode(Mode::Holds);
    let (engine, now) = (rig.engine.clone(), at("2026-11-02T09:00:00Z"));
    let items = vec![item("q", Class::Question, "demo"), item("u", Class::Urgent, "demo")];
    let pass = tokio::spawn(async move { engine.l4_service().outbox_pass(Gathered { items, ..Default::default() }, now).await });
    while rig.server.mails().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert!(!pass.is_finished());
    assert_eq!(rig.bot.sent().len(), 1, "the urgent one went before it");
    pass.abort();
}

#[tokio::test]
async fn of_a_sensitive_scope_a_mail_says_only_that_something_waits() {
    let question = item("q", Class::Question, "private");
    let reduced = rig("", ROUTES);
    reduced.pass(std::slice::from_ref(&question), "2026-11-02T09:00:00Z").await;
    let mail = reduced.server.mails().remove(0);
    for words in ["Größe", "text of q"] {
        assert!(!mail.subject().contains(words) && !mail.text().contains(words), "{}\n{}", mail.subject(), mail.text());
    }
    assert!(mail.subject().contains("private"), "{}", mail.subject());
    let full = rig(", sensitive: full", ROUTES);
    full.pass(&[question], "2026-11-02T09:00:00Z").await;
    assert!(full.server.mails()[0].text().contains("text of q"));
}

/// What a server took is not sent again, whatever became of the connection,
/// and what nobody knows is said.
#[tokio::test]
async fn a_mail_the_server_had_all_of_is_not_sent_twice() {
    for (mode, known) in [(Mode::TakesAndBreaksOff, true), (Mode::BreaksOff, false)] {
        let mut rig = rig("", ROUTES);
        rig.server.mode(mode);
        let items = [item("q", Class::Question, "demo")];
        rig.pass(&items, "2026-11-02T09:00:00Z").await;
        let message = rig.message("q").await;
        assert_eq!((message.state, message.attempts), (State::Sent, 0));
        assert_eq!(message.error.is_some(), !known, "{:?}", message.error);
        rig.server.mode(Mode::Takes);
        for now in ["2026-11-02T09:02:00Z", "2026-11-02T10:00:00Z"] {
            rig.pass(&items, now).await;
        }
        rig.restart();
        rig.pass(&items, "2026-11-02T11:00:00Z").await;
        assert_eq!(rig.server.mails().len(), 1);
        let sent = rig.outbox_journal().await.into_iter().filter(|e| e.kind == "owner_message_sent").collect::<Vec<_>>();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].data.as_ref().unwrap().get("unconfirmed").is_some(), !known);
    }
}

#[tokio::test]
async fn a_send_from_before_the_daemon_went_down_is_known_by_its_number() {
    let mut rig = rig("", ROUTES);
    let outgoing = || factory_environment::channels::Outgoing { subject: Some("s".into()), ..crate::outbox::plain("mail", "hello".into(), "one".into()) };
    rig.engine.l4_service().hand_down(outgoing()).await.unwrap();
    rig.restart();
    let again = rig.engine.l4_service().hand_down(outgoing()).await.unwrap();
    assert!(matches!(again, factory_environment::channels::Receipt::Repeat { .. }), "{again:?}");
    assert_eq!(rig.server.mails().len(), 1);
}

#[tokio::test]
async fn a_mail_that_was_refused_is_tried_again_and_the_reason_names_nobody() {
    for (mode, says) in [
        (Mode::RefusesTheAddress, "550"),
        (Mode::RefusesTheText, "554"),
        (Mode::RefusesTheLogin, "Login denied"),
    ] {
        let rig = rig("", ROUTES);
        rig.server.mode(mode);
        let items = [item("q", Class::Question, "demo")];
        rig.pass(&items, "2026-11-02T09:00:00Z").await;
        let message = rig.message("q").await;
        let error = message.error.clone().unwrap();
        assert_eq!((message.state, message.attempts), (State::Waiting, 1), "{error}");
        assert!(error.contains(says) && error.contains("nothing was sent"), "{error}");
        for hidden in [TO, FROM, "markerdomain", USER, PASSWORD, LOGIN] {
            assert!(!error.contains(hidden), "{hidden} in {error}");
        }
        rig.server.mode(Mode::Takes);
        rig.pass(&items, "2026-11-02T09:01:00Z").await;
        assert_eq!(rig.server.mails().len(), 1, "{says}");
        assert_eq!(rig.message("q").await.state, State::Sent);
    }
}

/// `factory notify mail`: the channel by its name, past the outbox.
#[tokio::test]
async fn a_text_sent_to_the_channel_by_name_is_a_mail_and_a_file_is_refused() {
    let rig = rig("", "");
    let send = |text: &str, files: Vec<String>| Request::Notify { channel: "mail".into(), text: text.into(), files, reply_to: None, buttons: Vec::new() };
    let notified = |payload| match payload {
        Payload::Notified { notified } => notified,
        other => panic!("{other:?}"),
    };
    let first = notified(rig.owner(send("The first line\nand the second", Vec::new())).await);
    assert_eq!((first.outcome, first.messages, first.unconfirmed), (NotifyOutcome::Sent, 1, false));
    let mails = rig.server.mails();
    assert_eq!((mails[0].subject().as_str(), mails[0].text().as_str()), ("The first line", "The first line\nand the second"));
    let again = notified(rig.owner(send("The first line\nand the second", Vec::new())).await);
    assert_eq!(again.outcome, NotifyOutcome::Skipped);
    rig.server.mode(Mode::BreaksOff);
    assert!(notified(rig.owner(send("Another", Vec::new())).await).unconfirmed);

    std::fs::write(rig.root.join("projects/demo/a.txt"), "a file").unwrap();
    let file = rig.root.join("projects/demo/a.txt").display().to_string();
    let refused = rig.engine.handle(Envelope { request: send("with a file", vec![file]), token: None }).await;
    assert!(matches!(&refused, Response::Error { message, .. } if message.contains("no file")), "{refused:?}");
    assert_eq!(rig.server.mails().len(), 2);
}

/// A server that offers no login where one is configured gets none, and the
/// mail is its to refuse.
#[tokio::test]
async fn a_server_without_a_login_is_sent_no_password() {
    let rig = rig("", ROUTES);
    rig.server.mode(Mode::HasNoLogin);
    rig.pass(&[item("q", Class::Question, "demo")], "2026-11-02T09:00:00Z").await;
    assert!(rig.server.mails().iter().all(|m| m.login.is_none()));
}
