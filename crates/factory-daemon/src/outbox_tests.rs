//! The outbox against a local fake Bot API, with real `curl` and a real
//! database (`#463`): what reaches the owner, when, on which channel, and
//! what is written down about it. Time is an argument; nothing here waits
//! for a clock. Runs go to a quiet fake runtime.

use crate::engine::Engine;
use crate::interfaces::telegram::engine_tests::{fresh_token, press, private_file, reply, wait_for, Call, FakeBotApi, QuietRuntime, OWNER};
use chrono::{DateTime, Duration, Utc};
use factory_core::choice::Choice;
use factory_core::config::{Config, Factory, Scope};
use factory_core::protocol::{Envelope, Notified, NotifyOutcome, Payload, Request, Response};
use factory_core::run::{BlockSource, NewRun, Run, RunPatch, RunStatus, Trigger};
use factory_core::task::{CronSchedule, NewTask, Schedule, SessionRef, Task, TaskEntry, TaskPatch};
use factory_plugins::{Registry, SqliteStore};
use factory_process::operations::Action;
use factory_process::owner_messages::sync::Gathered;
use factory_process::owner_messages::{self as om, Class, OwnerItem, OwnerMessage, State, OUTBOX_JOURNAL};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// The owner's phone, where an answer comes back from.
pub(crate) const PHONE: i64 = 4242424242;
/// A second channel that is never told what a sensitive scope says.
pub(crate) const SPARE: i64 = 5151515151;

/// A route for every class, all to the phone, and the quiet hours.
const ROUTES: &str = "\
notifications:
  timezone: Europe/Berlin
  quiet_hours: { from: \"21:00\", until: \"08:00\" }
  link_base: https://factory.example.net
  sensitive: [private]
  routes:
    urgent: { channel: phone, fallback: spare, repeat: { every: 1h, max: 2 } }
    question: { channel: phone, repeat: { every: 24h, max: 3 } }
    update: { channel: phone }
";

pub(crate) fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

/// What the fake Bot API took for `chat`, as texts.
pub(crate) fn texts(calls: &[Call], chat: i64) -> Vec<String> {
    calls.iter().filter(|c| c.field("chat_id") == Some(chat.to_string())).map(Call::text).collect()
}

pub(crate) struct Rig {
    pub(crate) engine: Arc<Engine>,
    pub(crate) root: PathBuf,
    pub(crate) bot: FakeBotApi,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// An instance with the scopes `demo` and `private`, the channels `phone` and
/// `spare`, and `block` in its root config -- the file the daemon would read.
pub(crate) fn rig(block: &str) -> Rig {
    rig_with(block, |text| text)
}

/// The same with another root config: what `edit` makes of it.
pub(crate) fn rig_with(block: &str, edit: impl FnOnce(String) -> String) -> Rig {
    rig_changed(block, edit, |_, _| {})
}

/// [`rig_with`], with the config changed once it is read.
pub(crate) fn rig_changed(block: &str, edit: impl FnOnce(String) -> String, change: impl FnOnce(&std::path::Path, &mut Config)) -> Rig {
    let bot = FakeBotApi::start();
    let root = std::env::temp_dir().join(format!("factory-outbox-{}", uuid::Uuid::new_v4()));
    for dir in [".factory", "projects/demo", "projects/private"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    let token_file = root.join(".factory/bot-token");
    private_file(&token_file, &format!("{}\n", fresh_token()));
    let yesterday = (Utc::now() - Duration::days(1)).format("%Y-%m-%d");
    let text = format!(
        "version: 1\n\
         instance: {{ id: test, name: test }}\n\
         daemon: {{ power_assertion: false }}\n\
         # What the channels sign in with.\n\
         secrets:\n\
         - {{ name: bot-token, kind: token, source: {{ from: file, path: {} }}, expires: never }}\n\
         - {{ name: weather-key, kind: token, source: {{ from: file, path: {} }}, expires: {yesterday} }}\n\
         channels:\n\
         - {{ name: phone, kind: telegram, token: {{ secret: bot-token }}, chat: {{ from: command, run: 'printf {PHONE}' }}, api: '{}', inbound: {{ users: [{OWNER}], scope: demo, agent: shell }} }}\n\
         - {{ name: spare, kind: telegram, token: {{ secret: bot-token }}, chat: {{ from: command, run: 'printf {SPARE}' }}, api: '{}', sensitive: reduced }}\n\
         {block}\
         # Nothing below this line.\n",
        token_file.display(),
        token_file.display(),
        bot.api(),
        bot.api(),
    );
    let text = edit(text);
    std::fs::write(root.join(".factory/config.yaml"), &text).unwrap();
    let mut config: Config = serde_yaml_ng::from_str(&text).unwrap();
    for name in ["demo", "private"] {
        let scope: Scope = serde_yaml_ng::from_str(&format!("id: {name}-id\nname: {name}\npath: projects/{name}\nruntime: quiet\n")).unwrap();
        config.scopes.push(scope);
    }
    change(&root, &mut config);
    config.validate().unwrap();
    let database = root.join(".factory/factory.sqlite");
    let store: Arc<dyn factory_core::adapter::TaskStore> = Arc::new(SqliteStore::open(&database).unwrap());
    let mut registry = Registry::with_builtins();
    registry.add_runtime(Arc::new(QuietRuntime::default()), "test");
    let engine = Engine::new(Factory { root: root.clone(), config }, registry, store, PathBuf::from("/bin/factory"), Vec::new())
        .with_owner_message_store(om::store::OwnerMessageStore::open(&database).unwrap())
        .with_channel_queue(factory_environment::channel_queue::ChannelQueue::open(&database).unwrap());
    Rig { engine: Arc::new(engine), root, bot }
}

/// An item of a source this file invents: the outbox does not care which.
pub(crate) fn item(key: &str, class: Class, since: &str) -> OwnerItem {
    OwnerItem {
        key: key.into(),
        kind: om::KIND_SERVER.into(),
        source: om::SOURCE_ENVIRONMENTS.into(),
        class,
        severity: None,
        scope: Some("demo".into()),
        task_id: None,
        run_id: None,
        agent: None,
        title: format!("title of {key}"),
        text: format!("text of {key}"),
        href: "#demo/proc/environments".into(),
        since: at(since),
        asked: None,
        choice: None,
        actions: Vec::new(),
        recommendation: None,
        tried: None,
        why_owner: None,
        also_of: Vec::new(),
    }
}

async fn wait_for_entry(rig: &Rig, task: &Task, kind: &str) -> TaskEntry {
    for _ in 0..200 {
        if let Some(entry) = rig.journal(&task.id).await.into_iter().find(|e| e.kind == kind) {
            return entry;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("no {kind} entry: {:?}", rig.kinds(&task.id).await);
}

pub(crate) fn said(items: &[OwnerItem]) -> Gathered {
    Gathered { items: items.to_vec(), ..Default::default() }
}

impl Rig {
    pub(crate) async fn ask(&self, request: Request, token: Option<&str>) -> Response {
        self.engine.handle(Envelope { request, token: token.map(str::to_string) }).await
    }

    /// The same as the owner, and it has to work.
    pub(crate) async fn owner(&self, request: Request) -> Payload {
        match self.ask(request, None).await {
            Response::Ok { data } => data,
            other => panic!("{other:?}"),
        }
    }

    pub(crate) async fn pass(&self, items: &[OwnerItem], now: &str) {
        self.pass_at(items, at(now)).await;
    }

    pub(crate) async fn pass_at(&self, items: &[OwnerItem], now: DateTime<Utc>) {
        self.engine.l4_service().outbox_pass(said(items), now).await.unwrap();
    }

    /// What the worker does, at `now`.
    pub(crate) async fn look(&self, now: DateTime<Utc>) {
        let gathered = self.engine.owner_items(true, now).await;
        assert!(gathered.unread.is_empty(), "{:?}", gathered.unread);
        self.engine.l4_service().outbox_pass(gathered, now).await.unwrap();
    }

    pub(crate) fn phone(&self) -> Vec<String> {
        texts(&self.bot.sent(), PHONE)
    }

    pub(crate) fn spare(&self) -> Vec<String> {
        texts(&self.bot.sent(), SPARE)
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

    pub(crate) async fn journal(&self, id: &str) -> Vec<TaskEntry> {
        self.engine.l4.store.entries(id, 500).await.unwrap()
    }

    pub(crate) async fn kinds(&self, id: &str) -> Vec<String> {
        self.journal(id).await.into_iter().map(|e| e.kind).collect()
    }

    pub(crate) async fn task(&self, scope: &str, title: &str, change: impl FnOnce(&mut NewTask)) -> Task {
        let mut new = NewTask {
            title: title.into(),
            instructions: "true".into(),
            scope: Some(scope.into()),
            agent: Some("shell".into()),
            worktree: Some(false),
            estimate_seconds: Some(600),
            ..Default::default()
        };
        change(&mut new);
        match self.owner(Request::TaskCreate(new)).await {
            Payload::Task { task } => task,
            other => panic!("{other:?}"),
        }
    }

    pub(crate) async fn run(&self, task: &Task, token: &str, patch: RunPatch) -> Run {
        let store = &self.engine.l4.store;
        let run = NewRun {
            task_id: task.id.clone(),
            trigger: Trigger::Manual,
            agent: "shell".into(),
            adapter: "shell".into(),
            runtime: "quiet".into(),
            token: token.into(),
            queued_at: None,
            scheduled_for: None,
        };
        let run = store.create_run(&run).await.unwrap();
        store.update_run(&run.id, &patch).await.unwrap()
    }

    /// A run of `task` whose agent asked `question`.
    pub(crate) async fn asks(&self, task: &Task, question: &str) -> Run {
        self.asks_with(task, question, None).await
    }

    pub(crate) async fn asks_with(&self, task: &Task, question: &str, choice: Option<&Choice>) -> Run {
        let session = SessionRef { runtime: "quiet".into(), handle: uuid::Uuid::new_v4().to_string(), meta: Default::default() };
        let patch = RunPatch {
            status: Some(RunStatus::Blocked),
            session: Some(session),
            blocked_since: Some(Utc::now()),
            blocked_source: Some(BlockSource::Agent),
            ..Default::default()
        };
        let run = self.run(task, &format!("tok-{}", uuid::Uuid::new_v4()), patch).await;
        let mut said = TaskEntry::new("agent", "blocked", question).in_run(&run.id);
        if let Some(choice) = choice {
            said = said.with_data(serde_json::json!({ "choice": choice }));
        }
        self.engine.l4_service().entry(&task.id, said).await;
        run
    }

    /// The message `run`'s question went out as.
    pub(crate) async fn sent_as(&self, run: &Run) -> i64 {
        let sent = self.journal(&run.task_id).await.into_iter().rfind(|e| e.kind == crate::escalation::ESCALATION_SENT_KIND).expect("it was sent");
        sent.data.unwrap()["message_ids"][0].as_i64().unwrap()
    }

    /// The gateway that takes in what the owner writes on `phone`, until the
    /// guard is dropped.
    pub(crate) fn serve(&self) -> tokio::sync::watch::Sender<bool> {
        use factory_core::adapter::interface::Interface;
        let (stop, rx) = tokio::sync::watch::channel(false);
        let ctx = factory_core::adapter::interface::InterfaceContext {
            config: factory_core::config::InterfaceConfig { kind: "telegram".into(), settings: Default::default() },
            root: self.root.clone(),
            factory_dir: self.root.join(".factory"),
        };
        let engine = self.engine.clone();
        tokio::spawn(async move { Arc::new(crate::interfaces::telegram::TelegramInterface::new("phone")).serve(engine, ctx, rx).await });
        stop
    }

    pub(crate) async fn notify(&self, token: Option<&str>, text: &str, class: Option<Class>, key: Option<&str>) -> Result<Notified, String> {
        match self.ask(Request::NotifyOwner { text: text.into(), class, key: key.map(Into::into) }, token).await {
            Response::Ok { data: Payload::Notified { notified } } => Ok(notified),
            Response::Error { message, .. } => Err(message),
            other => panic!("{other:?}"),
        }
    }

    pub(crate) fn config_text(&self) -> String {
        std::fs::read_to_string(self.root.join(".factory/config.yaml")).unwrap()
    }
}

fn block(yaml: &str) -> om::config::Notifications {
    #[derive(serde::Deserialize)]
    struct File {
        notifications: om::config::Notifications,
    }
    serde_yaml_ng::from_str::<File>(yaml).unwrap().notifications
}

// =============================================================== acceptance 1

#[tokio::test]
async fn a_failed_run_an_approval_a_missed_schedule_and_a_credential_reach_the_owner() {
    let rig = rig(ROUTES);
    let now = Utc::now();

    let failed = rig.task("demo", "Nightly import", |_| {}).await;
    let patch = RunPatch { status: Some(RunStatus::Failed), error: Some("exit 3".into()), ended_at: Some(now), ..Default::default() };
    rig.run(&failed, "a", patch).await;
    let store = &rig.engine.l4.store;
    store.update(&failed.id, &TaskPatch { status: Some(factory_core::task::TaskStatus::Blocked), ..Default::default() }).await.unwrap();

    let held = rig.task("demo", "Release 2", |_| {}).await;
    let step = serde_json::from_value(serde_json::json!({ "step": "sign-off", "kind": "approval", "by": "owner" }));
    let patch = RunPatch {
        status: Some(RunStatus::Blocked),
        blocked_since: Some(now),
        blocked_source: Some(BlockSource::Verification),
        required_steps: Some(vec![step.unwrap()]),
        ..Default::default()
    };
    rig.run(&held, "b", patch).await;

    let missed = rig.task("demo", "Weekly report", |n| n.schedule = Some(Schedule::Cron(CronSchedule { expr: "0 9 * * 1".into(), timezone: None }))).await;
    let slot = now - Duration::hours(2);
    let skipped = TaskEntry::new("daemon", "schedule_skipped", "1 slot passed")
        .with_data(serde_json::json!({ "count": 1, "first": slot, "last": slot, "reason": "not_running" }));
    rig.engine.l4_service().entry(&missed.id, skipped).await;

    // Everything that goes at once, and then the update at its bundle time.
    rig.look(now).await;
    let due = rig.message("schedule_missed:").await.due_at.expect("an update waits for its bundle");
    rig.look(due.max(now)).await;

    let all = rig.phone().join("\n---\n");
    for part in ["Nightly import", "exit 3", "Release 2 (demo) is waiting for your approval", "weather-key", "Weekly report"] {
        assert!(all.contains(part), "{part:?} did not arrive: {all}");
    }

    // And no source is known where they are sent. Comments aside.
    let code = |text: &str| {
        let production = text.split("#[cfg(test)]").next().unwrap_or_default().to_string();
        production.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n")
    };
    let outbox = code(include_str!("outbox.rs"));
    for named in ["SOURCE_", "KIND_", "ExceptionKind", "credential", "schedule_", "failed_exhausted"] {
        let named_by = outbox.lines().filter(|l| l.contains(named) && !l.contains("ANSWER_KIND")).collect::<Vec<_>>();
        assert!(named_by.is_empty(), "the outbox knows a source by name: {named_by:?}");
    }
}

// =============================================================== acceptance 3

#[tokio::test]
async fn three_updates_between_two_bundle_times_are_one_message_and_none_is_none() {
    let rig = rig(ROUTES);
    // 10:00 to 12:00 in Berlin.
    let all = [item("a", Class::Update, "2026-11-02T09:00:00Z"), item("b", Class::Update, "2026-11-02T09:00:00Z"), item("c", Class::Update, "2026-11-02T09:00:00Z")];
    rig.pass(&all[..1], "2026-11-02T09:00:00Z").await;
    rig.pass(&all[..2], "2026-11-02T09:30:00Z").await;
    rig.pass(&all, "2026-11-02T10:30:00Z").await;
    assert!(rig.phone().is_empty());
    rig.pass(&all, "2026-11-02T11:00:00Z").await;
    let sent = rig.phone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(["title of a", "title of b", "title of c", "3 updates"].iter().all(|part| sent[0].contains(part)), "{}", sent[0]);
    // The next bundle time, and nothing new.
    rig.pass(&all, "2026-11-02T17:00:00Z").await;
    rig.pass(&all, "2026-11-03T11:00:00Z").await;
    assert_eq!(rig.phone().len(), 1);
}

#[tokio::test]
async fn what_is_settled_before_the_bundle_is_not_in_it() {
    let rig = rig(ROUTES);
    let all = [item("a", Class::Update, "2026-11-02T09:00:00Z"), item("b", Class::Update, "2026-11-02T09:00:00Z")];
    rig.pass(&all, "2026-11-02T09:00:00Z").await;
    rig.pass(&all[1..], "2026-11-02T10:00:00Z").await;
    rig.pass(&all[1..], "2026-11-02T11:00:00Z").await;
    let sent = rig.phone();
    assert!(sent.len() == 1 && sent[0].contains("title of b") && !sent[0].contains("title of a"), "{sent:?}");
}

// =============================================================== acceptance 8

#[tokio::test]
async fn at_night_the_urgent_arrives_and_the_question_waits_until_morning() {
    let rig = rig(ROUTES);
    let all = [item("u", Class::Urgent, "2026-11-02T22:00:00Z"), item("q", Class::Question, "2026-11-02T22:00:00Z")];
    // 23:00 in Berlin.
    rig.pass(&all, "2026-11-02T22:00:00Z").await;
    let sent = rig.phone();
    assert!(sent.len() == 1 && sent[0].contains("title of u"), "{sent:?}");
    rig.pass(&all[1..], "2026-11-03T06:59:00Z").await;
    assert_eq!(rig.phone().len(), 1);
    rig.pass(&all[1..], "2026-11-03T07:00:00Z").await;
    assert!(rig.phone()[1].contains("title of q"), "{:?}", rig.phone());
}

#[tokio::test]
async fn the_morning_is_the_wall_clocks_across_a_clock_change() {
    let rig = rig(ROUTES);
    // The night of 2027-03-28 is an hour shorter in Berlin: 08:00 is 06:00 UTC.
    let asked = [item("q", Class::Question, "2027-03-27T22:00:00Z")];
    rig.pass(&asked, "2027-03-27T22:00:00Z").await;
    rig.pass(&asked, "2027-03-28T05:59:00Z").await;
    assert!(rig.phone().is_empty());
    rig.pass(&asked, "2027-03-28T06:00:00Z").await;
    assert_eq!(rig.phone().len(), 1);
}

// =============================================== one message, reminders, unread

#[tokio::test]
async fn one_thing_is_one_message_however_often_it_is_seen_until_a_reminder_is_due() {
    let rig = rig(ROUTES);
    let mut asked = item("q", Class::Question, "2026-11-02T09:00:00Z");
    for minute in 0..30 {
        // What it says about itself may move.
        asked.text = format!("waiting for {minute} minutes");
        rig.pass(&[asked.clone()], &format!("2026-11-02T09:{minute:02}:00Z")).await;
    }
    assert_eq!(rig.phone().len(), 1);
    assert_eq!(rig.messages().await.len(), 1);
    assert_eq!(rig.kinds(OUTBOX_JOURNAL).await, ["owner_message_queued", "owner_message_sent"]);

    rig.pass(&[asked.clone()], "2026-11-03T09:00:00Z").await;
    let sent = rig.phone();
    assert!(sent.len() == 2 && sent[1].contains("Reminder 1"), "{sent:?}");

    // Settled: no reminder is left to come.
    rig.pass(&[], "2026-11-03T10:00:00Z").await;
    rig.pass(&[], "2026-11-05T10:00:00Z").await;
    assert_eq!(rig.phone().len(), 2);
    let settled = rig.message("q").await;
    assert_eq!((settled.state, settled.settled_by.as_deref(), settled.item.text.as_str()), (State::Settled, Some("source"), ""));
}

#[tokio::test]
async fn a_source_that_does_not_answer_settles_nothing() {
    let rig = rig(ROUTES);
    let asked = item("q", Class::Question, "2026-11-02T09:00:00Z");
    rig.pass(&[asked], "2026-11-02T09:00:00Z").await;
    let silent = Gathered { items: Vec::new(), unread: [om::SOURCE_ENVIRONMENTS.to_string()].into() };
    rig.engine.l4_service().outbox_pass(silent, at("2026-11-02T10:00:00Z")).await.unwrap();
    assert!(rig.message("q").await.is_open());
    rig.pass(&[], "2026-11-02T11:00:00Z").await;
    assert!(!rig.message("q").await.is_open(), "it answered, and it is over");
}

#[tokio::test]
async fn a_quick_look_says_which_sources_it_did_not_ask() {
    let rig = rig(ROUTES);
    let now = Utc::now();
    let quick = rig.engine.owner_items(false, now).await;
    assert!(quick.items.iter().all(|i| i.source == om::SOURCE_OPERATIONS || i.source == om::SOURCE_INTAKE));
    assert!([om::SOURCE_DATES, om::SOURCE_CLOCK, om::SOURCE_BACKUP].iter().all(|s| quick.unread.contains(*s)), "{:?}", quick.unread);
    // So what only a full look sees is still open after a quick one.
    rig.look(now).await;
    rig.engine.l4_service().outbox_pass(quick, now).await.unwrap();
    assert!(rig.message("date:secret:weather-key").await.is_open());
}

// ======================================================= fallback and retries

#[tokio::test]
async fn an_urgent_message_its_channel_refuses_arrives_on_the_fallback() {
    let rig = rig(ROUTES);
    rig.bot.close(&[PHONE]);
    let alarm = [item("u", Class::Urgent, "2026-11-02T22:00:00Z")];
    rig.pass(&alarm, "2026-11-02T22:00:00Z").await;
    let sent = rig.spare();
    assert!(sent.len() == 1 && sent[0].contains("title of u") && sent[0].contains("The channel phone did not work"), "{sent:?}");
    let message = rig.message("u").await;
    assert_eq!((message.state, message.channel.as_deref()), (State::Sent, Some("spare")));
    assert_eq!(rig.kinds(OUTBOX_JOURNAL).await, ["owner_message_queued", "owner_message_failed", "owner_message_sent"]);
    rig.pass(&alarm, "2026-11-02T22:01:00Z").await;
    assert_eq!(rig.spare().len(), 1, "it arrived: nothing to try again");
}

#[tokio::test]
async fn with_no_channel_left_it_is_tried_again_and_then_kept_as_failed() {
    let rig = rig(ROUTES);
    rig.bot.close(&[PHONE, SPARE]);
    let asked = [item("q", Class::Question, "2026-11-02T09:00:00Z")];
    let tries = |rig: &Rig| rig.phone().len();
    for (now, expected) in [("09:00", 1), ("09:00", 1), ("09:01", 2), ("09:05", 2), ("09:06", 3), ("09:21", 4), ("09:59", 4)] {
        rig.pass(&asked, &format!("2026-11-02T{now}:00Z")).await;
        assert_eq!(tries(&rig), expected, "at {now}");
    }
    let message = rig.message("q").await;
    assert_eq!((message.state, message.sends), (State::Failed, 0));
    assert!(message.error.as_deref().is_some_and(|e| e.contains("chat not found")), "{message:?}");

    // A change of the routes is a new chance, now.
    rig.bot.close(&[]);
    rig.owner(Request::NotificationsSet { notifications: Some(block(&ROUTES.replace("question: { channel: phone", "question: { channel: spare"))), replaces: None }).await;
    rig.pass(&asked, "2026-11-02T10:00:00Z").await;
    assert_eq!(rig.spare().len(), 1);
}

#[tokio::test]
async fn a_send_nobody_could_write_down_is_not_sent_twice() {
    let rig = rig(ROUTES);
    let ledger = factory_environment::channel_ledger::ChannelLedger::open(&rig.root.join(".factory/factory.sqlite"));
    drop(ledger);
    let asked = [item("q", Class::Question, "2026-11-02T09:00:00Z")];
    rig.pass(&asked, "2026-11-02T09:00:00Z").await;
    // The daemon went down between the send and its own note of it.
    let store = om::store::OwnerMessageStore::open(&rig.root.join(".factory/factory.sqlite")).unwrap();
    let mut message = store.open_by_key("q").await.unwrap().unwrap();
    (message.state, message.sends, message.rounds, message.tried_at, message.last_sent_at) = (State::Waiting, 0, 0, None, None);
    store.write(vec![message]).await.unwrap();
    rig.pass(&asked, "2026-11-02T09:01:00Z").await;
    assert_eq!(rig.phone().len(), 1, "the channel remembers what it sent");
    assert_eq!(rig.message("q").await.state, State::Sent);
}

// =============================================================== acceptance 7

#[tokio::test]
async fn one_change_moves_the_questions_to_another_channel_without_a_restart() {
    let rig = rig(ROUTES);
    rig.pass(&[item("one", Class::Question, "2026-11-02T09:00:00Z")], "2026-11-02T09:00:00Z").await;
    assert_eq!((rig.phone().len(), rig.spare().len()), (1, 0));

    let moved = block(&ROUTES.replace("question: { channel: phone", "question: { channel: spare"));
    let before = rig.config_text();
    match rig.owner(Request::NotificationsSet { notifications: Some(moved.clone()), replaces: None }).await {
        Payload::Notifications { notifications } => {
            assert_eq!(notifications.routes.iter().find(|r| r.class == Class::Question).unwrap().route.channel, "spare");
        }
        other => panic!("{other:?}"),
    }
    rig.pass(&[item("two", Class::Question, "2026-11-02T10:00:00Z")], "2026-11-02T10:00:00Z").await;
    assert_eq!((rig.phone().len(), rig.spare().len()), (1, 1));
    assert!(rig.spare()[0].contains("title of two"));

    // In the file: that block, and not a character around it.
    let after = rig.config_text();
    assert_eq!(serde_yaml_ng::from_str::<Config>(&after).unwrap().notifications, Some(moved));
    let around = |text: &str| {
        let (head, rest) = text.split_once("notifications:\n").unwrap();
        (head.to_string(), rest.lines().skip_while(|l| l.starts_with(' ')).collect::<Vec<_>>().join("\n"))
    };
    assert_eq!(around(&before), around(&after));
    assert!(after.contains("# What the channels sign in with.") && after.ends_with("# Nothing below this line.\n"), "{after}");
    assert!(rig.kinds(OUTBOX_JOURNAL).await.contains(&"notifications_changed".to_string()));
}

#[tokio::test]
async fn a_block_that_cannot_hold_is_refused_and_nothing_is_written() {
    let rig = rig(ROUTES);
    let before = rig.config_text();
    for (from, to, why) in [
        ("channel: phone, repeat: { every: 24h", "channel: pager, repeat: { every: 24h", "pager"),
        ("sensitive: [private]", "sensitive: [nowhere]", "nowhere"),
        ("Europe/Berlin", "Europe/Atlantis", "Atlantis"),
    ] {
        let request = Request::NotificationsSet { notifications: Some(block(&ROUTES.replace(from, to))), replaces: None };
        match rig.ask(request, None).await {
            Response::Error { message, .. } => assert!(message.contains(why), "{message}"),
            other => panic!("{to} was taken: {other:?}"),
        }
    }
    assert_eq!(rig.config_text(), before);
    assert_eq!(rig.engine.factory_snapshot().config.notifications, Some(block(ROUTES)));
}

#[tokio::test]
async fn taking_the_block_out_settles_what_waits_and_forgets_its_words() {
    let rig = rig(ROUTES);
    rig.pass(&[item("a", Class::Update, "2026-11-02T09:00:00Z")], "2026-11-02T09:00:00Z").await;
    rig.owner(Request::NotificationsSet { notifications: None, replaces: None }).await;
    assert!(!rig.config_text().contains("notifications:"), "{}", rig.config_text());
    let message = rig.message("a").await;
    assert_eq!((message.state, message.settled_by.as_deref(), message.item.title.as_str()), (State::Settled, Some("switched off"), ""));
    rig.pass(&[item("b", Class::Urgent, "2026-11-02T09:00:00Z")], "2026-11-02T12:00:00Z").await;
    assert!(rig.phone().is_empty());
    // Twice is once.
    let file = rig.config_text();
    rig.owner(Request::NotificationsSet { notifications: None, replaces: None }).await;
    assert_eq!(rig.config_text(), file);
}

// ================================================================= questions

#[tokio::test]
async fn a_question_is_asked_once_and_a_reply_answers_it() {
    let rig = rig(ROUTES);
    let task = rig.task("demo", "Deploy the site", |_| {}).await;
    let run = rig.asks(&task, "Which region?").await;
    let noon = Utc::now().date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc();
    rig.look(noon).await;
    rig.look(noon + Duration::minutes(5)).await;
    let asked: Vec<Call> = rig.bot.sent().into_iter().filter(|c| c.text().contains("Which region?")).collect();
    assert_eq!(asked.len(), 1, "{:?}", rig.phone());
    assert!(asked[0].text().contains("Deploy the site (demo) is waiting for your answer") && asked[0].text().contains("Reply to this message"));

    // The record a reply is looked up in says where it went, and not what.
    let sent = rig.journal(&task.id).await.into_iter().find(|e| e.kind == crate::escalation::ESCALATION_SENT_KIND).unwrap();
    assert!(!serde_json::to_string(&sent).unwrap().contains("region"), "{sent:?}");
    let id = sent.data.unwrap()["message_ids"][0].as_i64().unwrap();

    let _gateway = rig.serve();
    rig.bot.push(reply(1, 500, id, "eu-central"));
    wait_for("the confirmation", || rig.bot.sent().into_iter().find(|c| c.replies_to() == Some(500))).await;
    rig.look(noon + Duration::minutes(10)).await;
    let message = rig.message(&format!("blocked:{}", run.id)).await;
    assert_eq!((message.state, message.settled_by.as_deref()), (State::Answered, Some("the owner on phone")));
}

#[tokio::test]
async fn an_escalated_questions_options_are_buttons_that_answer_it() {
    let rig = rig(ROUTES);
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let run = rig.asks(&task, "merge as-is or suppress?").await;
    let options = serde_json::json!({ "reason": "Merging outside the rule is yours to decide.", "options": ["Merge as-is", "Suppress, then merge"] });
    let escalated = TaskEntry::new("daemon", crate::escalation::ORCHESTRATOR_ESCALATED_KIND, "handed on").in_run(&run.id).with_data(options);
    rig.engine.l4_service().entry(&task.id, escalated).await;
    rig.look(Utc::now().date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc()).await;

    let asked = rig.bot.sent().into_iter().find(|c| c.button("Merge as-is").is_some()).expect("the options are buttons");
    assert!(asked.text().contains("Why you: Merging outside the rule is yours to decide."), "{}", asked.text());
    let data = asked.button("Suppress, then merge").unwrap();
    assert_eq!(data, format!("ans:{}:1", run.id));
    assert!(asked.text().contains("1. Merge as-is\n2. Suppress, then merge") && asked.text().contains("Press a button"), "{}", asked.text());

    let _gateway = rig.serve();
    rig.bot.push(press(1, OWNER, &data, rig.sent_as(&run).await));
    let answer = wait_for_entry(&rig, &task, "answer").await.data.unwrap();
    assert_eq!((&answer["picked"], &answer["reason"]), (&serde_json::json!([1]), &"chose on phone".into()), "though the record of the send holds no option");
}

/// An answered question waits for nobody, though its run is blocked until the
/// agent goes on. What the daemon itself holds the same run for later does.
#[tokio::test]
async fn a_run_answered_once_is_still_reported_when_the_daemon_holds_it() {
    let rig = rig(ROUTES);
    let task = rig.task("demo", "Deploy the site", |_| {}).await;
    let run = rig.asks(&task, "Which region?").await;
    let answered = TaskEntry::new("owner", crate::operations::ANSWER_KIND, "answered by the owner").in_run(&run.id);
    rig.engine.l4_service().entry(&task.id, answered).await;
    let noon = Utc::now().date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc();
    rig.look(noon).await;
    assert!(rig.messages().await.iter().all(|m| m.item.run_id.as_deref() != Some(run.id.as_str())), "{:?}", rig.messages().await);

    let held = RunPatch { blocked_source: Some(BlockSource::Verification), ..Default::default() };
    rig.engine.l4.store.update_run(&run.id, &held).await.unwrap();
    rig.look(noon + Duration::minutes(1)).await;
    let message = rig.message(&format!("blocked:{}", run.id)).await;
    assert!(message.is_open() && !message.item.is_answerable(), "{message:?}");
}

/// Step 2's ticks work under a message the outbox sent, and a tick under one
/// that has been overtaken picks nothing.
#[tokio::test]
async fn a_question_with_several_answers_is_ticked_under_the_outboxs_message() {
    let rig = rig(ROUTES);
    let task = rig.task("demo", "Tidy up", |_| {}).await;
    let several = Choice { options: ["Docs", "Tests", "Version"].map(String::from).to_vec(), multi: true, min: Some(1), max: None };
    let run = rig.asks_with(&task, "Which of these?", Some(&several)).await;
    rig.look(Utc::now().date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc()).await;
    let asked = rig.bot.sent().into_iter().find(|c| c.text().contains("Which of these?")).unwrap();
    assert!(asked.text().contains("Tick at least 1 of them and press Send"), "{}", asked.text());
    assert_eq!(asked.button("☐ 1. Docs").unwrap(), format!("tick:{}:0:0", run.id));

    let _gateway = rig.serve();
    let message = rig.sent_as(&run).await;
    rig.bot.push(press(1, OWNER, &format!("tick:{}:0:0", run.id), message));
    rig.bot.push(press(2, OWNER, &format!("tick:{}:2:0", run.id), message));
    rig.bot.push(press(3, OWNER, &format!("tick:{}:send:0", run.id), message));
    let answer = wait_for_entry(&rig, &task, "answer").await.data.unwrap();
    assert_eq!(answer["picked"], serde_json::json!([0, 2]));

    // Asked again with other options: the old message's numbers mean
    // nothing under them.
    let other = Choice { options: ["Nothing", "Everything"].map(String::from).to_vec(), ..Default::default() };
    let data = serde_json::json!({ "choice": other });
    rig.engine.l4_service().entry(&task.id, TaskEntry::new("agent", "blocked", "Which of these?").in_run(&run.id).with_data(data)).await;
    let refused = rig.engine.l4_service().escalated_question("phone", Some(message), None).await;
    assert!(refused.err().unwrap().to_string().contains("asked another one since"));
}

/// The outbox speaks German here. A question out of a conversation does not
/// go through it: its text is English, and so are its buttons.
#[tokio::test]
async fn a_button_is_called_what_the_text_above_it_calls_it() {
    let rig = rig(&ROUTES.replace("notifications:\n", "notifications:\n  language: de\n"));
    let several = Choice { options: ["Docs", "Tests"].map(String::from).to_vec(), multi: true, ..Default::default() };
    let task = rig.task("demo", "Tidy up", |_| {}).await;
    rig.asks_with(&task, "Which of these?", Some(&several)).await;
    rig.look(Utc::now().date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc()).await;
    let chat = rig.task("demo", "A question", |new| new.labels = [(factory_environment::channels::LABEL_CHANNEL.to_string(), "phone".to_string())].into()).await;
    let run = rig.asks_with(&chat, "And which here?", Some(&several)).await;
    rig.engine.l4_service().escalate_to_owner(&run, "And which here?", None, Some(&several)).await.unwrap();

    let _gateway = rig.serve();
    let runs = [&rig.engine.l4.store.runs(&task.id, 1).await.unwrap()[0], &run];
    for (n, (run, asks, says, none, one)) in [
        (runs[0], "Which of these?", "drück „Senden“", "Senden: nichts davon", "Senden (1)"),
        (runs[1], "And which here?", "press Send", "Send: none of them", "Send (1)"),
    ]
    .into_iter()
    .enumerate()
    {
        let asked = rig.bot.sent().into_iter().find(|c| c.text().contains(asks)).unwrap();
        assert!(asked.text().contains(says) && asked.rows().last().unwrap().0 == none, "{}", asked.text());
        rig.bot.push(press(n as i64 + 1, OWNER, &asked.button("☐ 1. Docs").unwrap(), rig.sent_as(run).await));
        wait_for(one, || rig.bot.calls().into_iter().find(|c| c.rows().last().is_some_and(|(label, _)| label == one))).await;
    }
}

#[tokio::test]
async fn a_channel_marked_reduced_learns_of_a_sensitive_scope_only_that_something_waits() {
    let rig = rig(&ROUTES.replace("question: { channel: phone", "question: { channel: spare"));
    let mut secret = item("q", Class::Question, "2026-11-02T09:00:00Z");
    secret.scope = Some("private".into());
    secret.title = "Letter to the doctor".into();
    secret.choice = Choice::one_of(vec!["Send it".into(), "Keep it".into()]);
    secret.actions = vec![Action::Answer];
    secret.run_id = Some("no-such-run".into());
    let open = item("p", Class::Question, "2026-11-02T09:00:00Z");
    rig.pass(&[secret, open], "2026-11-02T09:00:00Z").await;
    let sent = rig.spare();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let all: String = rig.bot.sent().iter().map(|c| format!("{c:?}")).collect();
    assert!(!sent.join("\n").contains("doctor") && !all.contains("Send it"), "{sent:?}");
    assert!(sent.iter().any(|t| t.contains("A question is waiting in scope private.")), "{sent:?}");
    assert!(sent.iter().any(|t| t.contains("title of p")), "another scope is not reduced: {sent:?}");
}

#[tokio::test]
async fn a_question_the_orchestrator_is_deciding_is_not_the_owners_yet() {
    let rig = rig(ROUTES);
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let deciding = rig.task("demo", "Decide", |_| {}).await;
    let run = rig.asks(&task, "merge?").await;
    let asked = TaskEntry::new("daemon", crate::escalation::ORCHESTRATOR_ASKED_KIND, "asked")
        .in_run(&run.id)
        .with_data(serde_json::json!({ "decision_task": deciding.id }));
    rig.engine.l4_service().entry(&task.id, asked).await;
    let now = Utc::now();
    let key = format!("blocked:{}", run.id);
    let has = |g: &Gathered| g.items.iter().any(|i| i.key.starts_with(&key));
    assert!(!has(&rig.engine.owner_items(false, now).await));
    rig.engine.l4_service().entry(&task.id, TaskEntry::new("daemon", crate::escalation::ORCHESTRATOR_ESCALATED_KIND, "handed on").in_run(&run.id)).await;
    assert!(has(&rig.engine.owner_items(false, now).await));
}

// ============================================================ factory notify owner

#[tokio::test]
async fn a_run_with_the_approval_puts_its_result_into_the_outbox() {
    let rig = rig(ROUTES);
    let task = rig.task("demo", "Conference radar", |n| n.deliver = Some("owner".into())).await;
    rig.run(&task, "tok", RunPatch::default()).await;

    let queued = rig.notify(Some("tok"), "2 new calls for papers", None, Some("radar")).await.unwrap();
    assert_eq!((queued.outcome, queued.class), (NotifyOutcome::Queued, Some(Class::Update)));
    assert!(queued.due_at.is_some());
    // Another text for what has not gone yet takes its place.
    rig.notify(Some("tok"), "3 new calls for papers", None, Some("radar")).await.unwrap();
    rig.engine.l4_service().outbox_pass(said(&[]), queued.due_at.unwrap() + Duration::days(1)).await.unwrap();
    let sent = rig.phone();
    assert!(sent.len() == 1 && sent[0].contains("Conference radar (demo)") && sent[0].contains("3 new calls for papers"), "{sent:?}");
    let message = rig.message("notify:demo/radar").await;
    assert_eq!((message.state, message.settled_by.as_deref(), message.item.text.as_str()), (State::Settled, Some("delivered"), ""));
}

#[tokio::test]
async fn the_same_text_again_is_not_sent_again() {
    let rig = rig(ROUTES);
    let now = at("2026-11-02T09:00:00Z");
    let owner = crate::access::Caller::Owner;
    let l4 = rig.engine.l4_service();
    let send = |now| l4.notify_owner(&owner, "The printer is out of paper\nTray 2.".into(), Some(Class::Question), None, now);
    assert_eq!(send(now).await.unwrap().outcome, NotifyOutcome::Queued);
    assert_eq!(rig.message("notify:").await.item.href, "", "no page shows it, so nothing links to one");
    rig.pass(&[], "2026-11-02T09:00:00Z").await;
    assert_eq!(rig.phone().len(), 1);
    assert_eq!(send(now + Duration::hours(2)).await.unwrap().outcome, NotifyOutcome::Skipped);
    assert_eq!(send(now + Duration::hours(13)).await.unwrap().outcome, NotifyOutcome::Queued);
}

#[tokio::test]
async fn a_text_that_is_replaced_while_it_is_being_sent_goes_out_as_well() {
    let rig = rig(ROUTES);
    let now = at("2026-11-02T09:00:00Z");
    let owner = crate::access::Caller::Owner;
    let l4 = rig.engine.l4_service();
    let say = |text: &str| l4.notify_owner(&owner, text.into(), Some(Class::Question), Some("printer".into()), now);
    say("The printer is out of paper").await.unwrap();

    rig.bot.hold(true);
    let engine = rig.engine.clone();
    let sending = tokio::spawn(async move { engine.l4_service().outbox_pass(said(&[]), now).await });
    while rig.phone().is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    say("The printer is on fire").await.unwrap();
    rig.bot.hold(false);
    sending.await.unwrap().unwrap();

    let waiting = rig.message("notify:printer").await;
    assert_eq!((waiting.state, waiting.sends, waiting.item.title.as_str()), (State::Waiting, 0, "The printer is on fire"));
    rig.pass(&[], "2026-11-02T09:00:15Z").await;
    rig.pass(&[], "2026-11-02T09:00:30Z").await;
    let sent = rig.phone();
    assert!(sent.len() == 2 && sent[1].contains("on fire"), "{sent:?}");
    assert_eq!(rig.message("notify:printer").await.state, State::Settled);
}

#[tokio::test]
async fn what_a_run_may_not_do_is_refused_and_written_down() {
    let rig = rig(ROUTES);
    let without = rig.task("demo", "No approval", |_| {}).await;
    rig.run(&without, "tok-a", RunPatch::default()).await;
    assert!(rig.notify(Some("tok-a"), "hello", None, None).await.unwrap_err().contains("--deliver owner"));

    let with = rig.task("demo", "With approval", |n| n.deliver = Some("owner".into())).await;
    rig.run(&with, "tok-b", RunPatch::default()).await;
    assert!(rig.notify(Some("tok-b"), "WAKE UP", Some(Class::Urgent), None).await.unwrap_err().contains("urgent"));
    for id in [&without.id, &with.id] {
        assert!(rig.kinds(id).await.contains(&"notify_refused".to_string()));
    }
    assert!(rig.notify(Some("tok-b"), &"x".repeat(om::NOTIFY_LIMIT + 1), None, None).await.unwrap_err().contains("3000"));
    assert!(rig.notify(Some("tok-b"), "hello", None, Some("my dear friend")).await.unwrap_err().contains("key"));
    assert_eq!(rig.notify(None, "WAKE UP", Some(Class::Urgent), None).await.unwrap().class, Some(Class::Urgent), "the owner may");

    // Who waits for what, and where it goes, is for the owner alone.
    for request in [
        Request::Notifications,
        Request::NotificationsSet { notifications: None, replaces: None },
        Request::NotificationsPreview,
        Request::NotificationsTest { class: Class::Update, channel: None },
        Request::OwnerMessages { open_only: true, limit: None, show: None, class: None },
        Request::OwnerMessage { id: "m".into() },
        Request::NotificationsTested { delivery: "d".into() },
    ] {
        let said = format!("{request:?}");
        assert!(matches!(rig.ask(request, Some("tok-b")).await, Response::Error { .. }), "{said}");
    }
}

#[tokio::test]
async fn the_channel_called_owner_is_the_outbox() {
    let rig = rig(ROUTES);
    let notify = |files: Vec<String>| Request::Notify { channel: "owner".into(), text: "done".into(), files, reply_to: None, buttons: Vec::new() };
    match rig.owner(notify(Vec::new())).await {
        Payload::Notified { notified } => assert_eq!(notified.outcome, NotifyOutcome::Queued),
        other => panic!("{other:?}"),
    }
    assert!(matches!(rig.ask(notify(vec!["/tmp/x".into()]), None).await, Response::Error { .. }), "no files");
}

// ============================================================ preview and test

#[tokio::test]
async fn the_preview_is_what_the_next_bundle_will_say() {
    let rig = rig(ROUTES);
    let owner = crate::access::Caller::Owner;
    let l4 = rig.engine.l4_service();
    let now = at("2026-11-02T09:00:00Z");
    for text in ["The first", "The second"] {
        l4.notify_owner(&owner, text.into(), None, None, now).await.unwrap();
    }
    l4.notify_owner(&owner, "For the record".into(), Some(Class::Report), None, now).await.unwrap();
    let preview = l4.notifications_preview(now).await.unwrap();
    let next = preview.bundles.iter().find(|b| b.class == Class::Update).unwrap();
    assert_eq!((next.at, next.channel.as_str(), next.messages, next.texts.len()), (at("2026-11-02T11:00:00Z"), "phone", 2, 1));
    assert!(rig.phone().is_empty(), "looking sends nothing");
    assert!(!preview.report.built && preview.report.note.unwrap().contains("1 message(s)"));

    rig.pass(&[], "2026-11-02T11:00:00Z").await;
    assert_eq!(rig.phone(), next.texts);
}

#[tokio::test]
async fn a_test_goes_out_at_once_and_says_what_it_is() {
    let rig = rig(ROUTES);
    let test = || Request::NotificationsTest { class: Class::Update, channel: None };
    for _ in 0..2 {
        match rig.owner(test()).await {
            Payload::NotificationsTest { test } => assert!(test.sent && test.channel == "phone", "{test:?}"),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(rig.phone().len(), 2, "a second test is not a repeat");
    rig.bot.close(&[PHONE]);
    match rig.owner(test()).await {
        Payload::NotificationsTest { test } => assert!(!test.sent && test.error.unwrap().contains("chat not found")),
        other => panic!("{other:?}"),
    }
}

// =============================================================== acceptance 9

#[derive(Clone, Default)]
pub(crate) struct Log(pub(crate) Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A whole round -- queued, refused, sent on the fallback, listed, answered,
/// given up, routes changed -- and then every journal and the log, searched
/// for anything somebody wrote or for where it went.
#[tokio::test]
async fn neither_the_journal_nor_the_log_says_what_was_said_or_to_whom() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || writer.clone()).finish();
    // While there is one subscriber only, `tracing` asks the thread that first
    // comes past a line whether anybody listens, and keeps its answer: another
    // test there first would switch the line off for this one.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _here = tracing::subscriber::set_default(subscriber);

    let rig = rig(ROUTES);
    let task = rig.task("demo", "Radar", |n| n.deliver = Some("owner".into())).await;
    rig.run(&task, "tok", RunPatch::default()).await;
    let now = at("2026-11-02T09:00:00Z");
    let mut asked = item("q", Class::Question, "2026-11-02T09:00:00Z");
    asked.title = "MARKERTITLE".into();
    asked.text = "MARKERTEXT".into();
    asked.choice = Choice::one_of(vec!["MARKEROPTION".into(), "other".into()]);
    asked.why_owner = Some("MARKERREASON".into());
    let mut alarm = item("u", Class::Urgent, "2026-11-02T09:00:00Z");
    alarm.text = "MARKERALARM".into();

    rig.notify(Some("tok"), "MARKERRUN", Some(Class::Question), Some("radar")).await.unwrap();
    rig.engine.l4_service().notify_owner(&crate::access::Caller::Owner, "MARKEROWNER".into(), Some(Class::Question), None, now).await.unwrap();
    rig.bot.close(&[PHONE]);
    rig.pass(&[asked.clone(), alarm.clone()], "2026-11-02T09:00:00Z").await;
    rig.bot.close(&[]);
    rig.pass(&[asked.clone(), alarm], "2026-11-02T09:02:00Z").await;
    rig.owner(Request::NotificationsPreview).await;
    // What the Notifications page reads and tries, and the metrics over it.
    for message in rig.messages().await {
        let Payload::OwnerMessage { .. } = rig.owner(Request::OwnerMessage { id: message.id }).await else { panic!() };
    }
    rig.owner(Request::NotificationsTest { class: Class::Update, channel: Some("spare".into()) }).await;
    let metrics = rig.owner(Request::Metrics { ids: factory_assurance::owner_message_metrics::ids(), scope: None, window: None }).await;
    assert!(!serde_json::to_string(&metrics).unwrap().contains("MARKER"));
    rig.owner(Request::NotificationsSet { notifications: Some(block(ROUTES)), replaces: None }).await;
    rig.pass(&[], "2026-11-02T10:00:00Z").await;
    assert!(rig.phone().join("\n").contains("MARKERTEXT") && rig.spare().join("\n").contains("MARKERALARM"), "it was all sent");

    // A question of a run, whose own journal holds it in the agent's words:
    // the outbox's entries about it do not.
    let own = rig.task("demo", "Deploy", |_| {}).await;
    let run = rig.asks(&own, "MARKERQUESTION").await;
    let noon = Utc::now().date_naive().and_hms_opt(12, 0, 0).unwrap().and_utc();
    rig.look(noon).await;
    assert!(rig.phone().join("\n").contains("MARKERQUESTION"));
    let answered = TaskEntry::new("owner", crate::operations::ANSWER_KIND, "answered by the owner")
        .in_run(&run.id)
        .with_data(serde_json::json!({ "by": "the owner", "reason": "MARKERANSWER" }));
    rig.engine.l4_service().entry(&own.id, answered).await;
    let patch = RunPatch { status: Some(RunStatus::Done), ended_at: Some(Utc::now()), ..Default::default() };
    rig.engine.l4.store.update_run(&run.id, &patch).await.unwrap();
    rig.look(noon + Duration::minutes(1)).await;
    assert_eq!(rig.message(&format!("blocked:{}", run.id)).await.state, State::Answered);

    let mut written = serde_json::to_string(&rig.journal(OUTBOX_JOURNAL).await).unwrap();
    written.push_str(&serde_json::to_string(&rig.journal(&task.id).await).unwrap());
    written.push_str(&serde_json::to_string(&rig.journal(crate::notify::CHANNELS_JOURNAL).await).unwrap());
    let of_the_question = rig.journal(&own.id).await.into_iter().filter(|e| e.source == "daemon").collect::<Vec<_>>();
    assert!(of_the_question.iter().any(|e| e.kind == crate::escalation::ESCALATION_SENT_KIND));
    written.push_str(&serde_json::to_string(&of_the_question).unwrap());
    for kind in ["queued", "sent", "failed", "settled", "answered"] {
        assert!(written.contains(&format!("owner_message_{kind}")), "no {kind} entry: {written}");
    }
    let log = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(log.contains("a message to the owner was not sent"), "this listens to nothing: {log}");
    for (name, text) in [("the journal", &written), ("the log", &log)] {
        let (phone, spare) = (PHONE.to_string(), SPARE.to_string());
        for secret in ["MARKER", phone.as_str(), spare.as_str()] {
            let at = text.find(secret).map(|at| text[at.saturating_sub(200)..].chars().take(300).collect::<String>());
            assert!(at.is_none(), "{secret} is in {name}: {at:?}");
        }
    }
}

// ============================================================ without the block

#[tokio::test]
async fn without_the_block_there_is_no_outbox_and_nothing_is_sent_or_written() {
    let rig = rig("");
    let task = rig.task("demo", "Deploy", |_| {}).await;
    rig.asks(&task, "Which region?").await;
    let before = std::fs::read(rig.root.join(".factory/config.yaml")).unwrap();
    rig.look(Utc::now()).await;
    rig.engine.l4_service().outbox_off(Utc::now()).await.unwrap();
    assert!(rig.bot.calls().is_empty());
    assert!(rig.messages().await.is_empty());
    assert!(rig.journal(OUTBOX_JOURNAL).await.is_empty());
    assert!(!rig.kinds(&task.id).await.contains(&crate::escalation::ESCALATION_SENT_KIND.to_string()));
    assert_eq!(std::fs::read(rig.root.join(".factory/config.yaml")).unwrap(), before);

    assert!(rig.notify(None, "hello", None, None).await.unwrap_err().contains("no notifications: block"));
    let plain = Request::Notify { channel: "owner".into(), text: "hello".into(), files: Vec::new(), reply_to: None, buttons: Vec::new() };
    assert!(matches!(rig.ask(plain, None).await, Response::Error { message, .. } if message.contains("no channel \"owner\"")));
    let deliver = NewTask { title: "t".into(), scope: Some("demo".into()), agent: Some("shell".into()), deliver: Some("owner".into()), estimate_seconds: Some(600), ..Default::default() };
    assert!(matches!(rig.ask(Request::TaskCreate(deliver), None).await, Response::Error { message, .. } if message.contains("--deliver")));
    match rig.owner(Request::Notifications).await {
        Payload::Notifications { notifications } => assert!(notifications.notifications.is_none() && notifications.channels.len() == 2),
        other => panic!("{other:?}"),
    }
}

// ========================================================== the manager first

#[path = "outbox_manager_tests.rs"]
pub(crate) mod manager;
