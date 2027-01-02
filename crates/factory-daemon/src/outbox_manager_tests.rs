//! The manager before the owner (`outbox_manager.rs`, `#463`), on the rig of
//! the outbox's tests: a fake Bot API for the phone, a real database, a
//! policy file of the test's own. Nobody plays the manager but the test: what
//! a decision task says is read, and what it decides is sent in for it.

use super::*;
use crate::escalation::{DECISION_KIND, ORCHESTRATOR_ASKED_KIND};
use crate::outbox_manager::{CARRIES_OUT, DECIDES_BATCH, DECIDES_ITEMS};
use factory_core::config::OrchestratorConfig;
use factory_core::protocol::{Decision, StandingRules};
use factory_core::task::TaskStatus;
use factory_process::owner_messages::manager::short_id;
use factory_process::owner_messages::{Outcome, Undecided, Why};
use std::collections::{BTreeMap, BTreeSet};

/// [`ROUTES`] without quiet hours, and the manager first. A bundle of updates
/// goes every hour, so that what the phone gets of them is no matter of the
/// time of day.
const MANAGED: &str = "\
notifications:
  link_base: https://factory.example.net
  sensitive: [secretive]
  manager_first: { max_wait: 1h, batch: 15m }
  routes:
    urgent: { channel: phone, fallback: spare, repeat: { every: 1h, max: 2 } }
    question: { channel: phone, repeat: { every: 24h, max: 3 } }
    update: { channel: phone, send: { every: 1h } }
";

const POLICY: &str = "# What the manager decides\n\nRestart what is down.  \n- never buy anything";

fn orchestrator() -> OrchestratorConfig {
    OrchestratorConfig {
        enabled: true,
        agent: "boss".into(),
        policy: Some("policy.md".into()),
        max_decisions_per_task: 3,
        exclude: vec!["private".into()],
    }
}

/// An instance with an orchestrator, `boss`, that is not told of `private`,
/// nor of `vault` nested in it. `secretive` it may know, a channel may not.
fn managed() -> Rig {
    managed_with(MANAGED)
}

pub(crate) fn managed_with(block: &str) -> Rig {
    rig_changed(block, |text| text, |root, config| {
        std::fs::write(root.join("policy.md"), POLICY).unwrap();
        // Expired, it is a message of its own, and these tests count them.
        config.secrets.retain(|s| s.name != "weather-key");
        config.daemon.orchestrator = Some(orchestrator());
        let scope = |name: &str, path: &str, more: &str| -> Scope {
            std::fs::create_dir_all(root.join(path)).unwrap();
            let mut scope: Scope = serde_yaml_ng::from_str(&format!("id: {name}-id\nname: {name}\nruntime: quiet\n{more}")).unwrap();
            scope.path = root.join(path);
            scope
        };
        for known in &mut config.scopes {
            known.path = root.join(&known.path);
        }
        let top = scope("top", "", "agents:\n- { name: boss, harness: shell }\n");
        config.scope = Some(top.clone());
        config.scopes.extend([top, scope("vault", "projects/private/vault", ""), scope("secretive", "projects/secretive", "")]);
    })
}

/// A time of one working day that begins as the tests do: 09:00 is now. A
/// decision is made at the time it is sent in, which no test can choose.
fn clock(time: &str) -> String {
    static NINE: std::sync::OnceLock<DateTime<Utc>> = std::sync::OnceLock::new();
    let (hours, minutes) = time.split_once(':').unwrap();
    let past_nine = Duration::hours(hours.parse::<i64>().unwrap() - 9) + Duration::minutes(minutes.parse().unwrap());
    (*NINE.get_or_init(Utc::now) + past_nine).to_rfc3339()
}

pub(crate) fn escalate(reason: &str) -> Decision {
    Decision::Escalate {
        reason: reason.into(),
        options: Vec::new(),
        choice: None,
        item: None,
        tried: Some("restarted it twice".into()),
        why: Some(Why::Money),
        recommend: Some("buy the larger plan".into()),
    }
}

pub(crate) fn settle(item: Option<&str>, reason: &str) -> Decision {
    Decision::Settle { reason: reason.into(), item: item.map(Into::into) }
}

impl Rig {
    /// The manager's decision tasks, oldest first.
    pub(crate) async fn deciders(&self) -> Vec<Task> {
        let mut tasks: Vec<Task> = self.tasks().await.into_iter().filter(|t| t.title.starts_with("Decide: ")).collect();
        tasks.sort_by_key(|t| t.created_at);
        tasks
    }

    pub(crate) async fn decider(&self) -> Task {
        let mut tasks = self.deciders().await;
        assert_eq!(tasks.len(), 1, "{:?}", tasks.iter().map(|t| &t.title).collect::<Vec<_>>());
        tasks.remove(0)
    }

    pub(crate) async fn tasks(&self) -> Vec<Task> {
        self.engine.l4.store.list(&Default::default()).await.unwrap()
    }

    pub(crate) async fn decides(&self, task: &Task, decision: Decision) -> Result<String, String> {
        match self.ask(Request::DecisionResolve { id: task.id.clone(), decision }, None).await {
            Response::Ok { data: Payload::Text { text } } => Ok(text),
            Response::Error { message, .. } => Err(message),
            other => panic!("{other:?}"),
        }
    }

    /// The decision task's run ends, as `status`.
    async fn ends(&self, decider: &Task, status: RunStatus) -> Run {
        let run = self.run(decider, &format!("tok-{}", uuid::Uuid::new_v4()), RunPatch { status: Some(status), ended_at: Some(Utc::now()), ..Default::default() }).await;
        self.engine.l4_service().settle_decision(&run).await;
        run
    }

    pub(crate) async fn says(&self, id: &str, text: &str, picked: &[usize], always: bool) -> Result<String, String> {
        let request = Request::OwnerMessageAnswer { id: id.into(), text: text.into(), picked: picked.to_vec(), always };
        match self.ask(request, None).await {
            Response::Ok { data: Payload::Text { text } } => Ok(text),
            Response::Error { message, .. } => Err(message),
            other => panic!("{other:?}"),
        }
    }

    async fn rules(&self) -> StandingRules {
        match self.owner(Request::Rules).await {
            Payload::Rules { rules } => rules,
            other => panic!("{other:?}"),
        }
    }

    fn policy(&self) -> String {
        std::fs::read_to_string(self.root.join("policy.md")).unwrap()
    }

    pub(crate) fn without_orchestrator(&self) {
        self.engine.shared.factory.write().unwrap().config.daemon.orchestrator = None;
    }

    async fn decisions(&self, task: &Task) -> Vec<serde_json::Value> {
        self.journal(&task.id).await.into_iter().filter(|e| e.kind == DECISION_KIND).map(|e| e.data.unwrap()).collect()
    }
}

// =============================================================== acceptance 4

#[tokio::test]
async fn what_the_manager_settles_never_reaches_the_phone() {
    let rig = managed();
    let down = item("server:shop", Class::Question, &clock("09:00"));
    let items = std::slice::from_ref(&down);
    rig.pass(items, &clock("09:00")).await;
    let message = rig.message("server:shop").await;
    assert_eq!(message.state, State::WithManager);

    // It is told what is the matter, and how to end it.
    let decider = rig.decider().await;
    assert_eq!((decider.agent.as_str(), decider.scope.as_str(), decider.labels[DECIDES_ITEMS].as_str()), ("boss", "top", message.id.as_str()));
    let id = short_id(&message.id);
    let since = message.item.since.format("%Y-%m-%d %H:%M").to_string();
    for part in [id, "server", "demo", &since, "title of server:shop", "text of server:shop", "#demo/proc/environments", "policy.md"] {
        assert!(decider.instructions.contains(part), "{part}: {}", decider.instructions);
    }
    assert!(decider.instructions.contains(&format!("factory decision settle {id} --reason")), "{}", decider.instructions);

    // A label somebody else puts on a task hands it nothing.
    let forged = rig.task("demo", "Mine", |n| n.labels = decider.labels.clone()).await;
    assert!(rig.decides(&forged, settle(Some(id), "gone")).await.unwrap_err().contains("not deciding"));

    assert!(rig.decides(&decider, settle(Some(id), " ")).await.unwrap_err().contains("needs its reason"));
    rig.decides(&decider, settle(Some(id), "restarted it, it answers again")).await.unwrap();
    assert!(rig.decides(&decider, settle(Some(id), "again")).await.unwrap_err().contains("decided already"));

    // Nobody had begun on the decision task, and nobody need any more.
    assert!(rig.engine.l4.store.get(&decider.id).await.unwrap().unwrap().status.is_terminal());

    // Its source goes on reporting it for three days: no message, no
    // reminder, no second decision task.
    for hour in 0..72 {
        rig.engine.l4_service().outbox_pass(said(items), at(&clock("09:05")) + Duration::hours(hour)).await.unwrap();
    }
    assert!(rig.phone().is_empty() && rig.spare().is_empty(), "{:?}", rig.phone());
    rig.decider().await;
    let message = rig.message("server:shop").await;
    assert!(message.is_open() && matches!(message.outcome(), Some(Outcome::Settled { reason, .. }) if reason.starts_with("restarted it")), "{message:?}");

    // And it is on the record: what, which, how and why.
    let recorded = rig.decisions(&decider).await;
    let expected = serde_json::json!([{
        "decision": "settle", "reason": "restarted it, it answers again",
        "items": [{ "id": message.id, "key": "server:shop", "kind": "server", "scope": "demo", "task_id": null }],
    }]);
    assert_eq!(serde_json::Value::from(recorded), expected);

    rig.engine.l4_service().outbox_pass(said(&[]), at(&clock("09:05")) + Duration::hours(80)).await.unwrap();
    let message = rig.message("server:shop").await;
    assert_eq!((message.state, message.settled_by.as_deref()), (State::Settled, Some("manager")));
}

// =============================================================== acceptance 5

#[tokio::test]
async fn with_the_manager_stopped_it_reaches_the_owner_after_max_wait() {
    let rig = managed();
    let items = [item("server:shop", Class::Question, &clock("09:00"))];
    for time in ["09:00", "09:30", "09:59"] {
        rig.pass(&items, &clock(time)).await;
        assert!(rig.phone().is_empty(), "{time}: {:?}", rig.phone());
    }
    let decider = rig.decider().await;
    rig.pass(&items, &clock("10:00")).await;
    let sent = rig.phone();
    assert!(sent.len() == 1 && sent[0].contains("title of server:shop") && sent[0].contains("The manager had it first and did not decide in time"), "{sent:?}");
    // What nobody works on is not left for the manager to find later.
    let closed = rig.engine.l4.store.get(&decider.id).await.unwrap().unwrap();
    assert!(closed.status.is_terminal(), "{:?}", closed.status);

    // Back, it decides what it was asked an hour ago: too late, and dropped.
    assert!(rig.decides(&decider, settle(None, "all good")).await.unwrap().contains("dropped"));
    assert_eq!(rig.decisions(&decider).await[0]["stale"], true);
    let message = rig.message("server:shop").await;
    assert!(matches!(message.outcome(), Some(Outcome::Undecided { because: Undecided::TimeUp, .. })), "{message:?}");
    for hour in 1..30 {
        rig.engine.l4_service().outbox_pass(said(&items), at(&clock("10:00")) + Duration::hours(hour)).await.unwrap();
    }
    assert_eq!(rig.phone().len(), 2, "asked once, and reminded of a day later: {:?}", rig.phone());
    rig.decider().await;
}

// ============================================================ who gets it when

#[tokio::test]
async fn the_urgent_goes_to_both_at_once() {
    let rig = managed();
    let items = [item("server:shop", Class::Urgent, &clock("03:00"))];
    rig.pass(&items, &clock("03:00")).await;
    assert_eq!(rig.phone().len(), 1);
    let decider = rig.decider().await;
    assert!(decider.instructions.contains("The owner has been told already"), "{}", decider.instructions);
    // Settled, it is not reminded of.
    rig.decides(&decider, settle(None, "restarted it")).await.unwrap();
    rig.pass(&items, &clock("04:30")).await;
    assert_eq!(rig.phone().len(), 1, "{:?}", rig.phone());
}

/// The same without a word from the manager: what is urgent is not held back,
/// and not called undecided before it is.
#[tokio::test]
async fn the_urgent_is_reminded_of_while_the_manager_is_silent() {
    let rig = managed();
    let items = [item("server:shop", Class::Urgent, &clock("03:00"))];
    rig.pass(&items, &clock("03:00")).await;
    rig.pass(&items, &clock("04:00")).await;
    let sent = rig.phone();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(!sent[0].contains("did not decide"), "{sent:?}");
}

#[tokio::test]
async fn a_busy_day_makes_one_decision_task_per_batch_and_never_two_at_once() {
    let rig = managed();
    let start = at(&clock("09:00"));
    let (mut items, mut made) = (Vec::new(), BTreeSet::new());
    let mut open_for = 0;
    for minute in 0..180 {
        if minute % 4 == 0 && items.len() < 30 {
            items.push(item(&format!("done:{minute}"), Class::Update, &clock("09:00")));
        }
        let now = start + Duration::minutes(minute);
        rig.engine.l4_service().outbox_pass(said(&items), now).await.unwrap();
        let open: Vec<Task> = rig.deciders().await.into_iter().filter(|t| !t.is_settled()).collect();
        assert!(open.len() <= 1, "two at once after {minute} minutes");
        for task in open {
            made.insert(task.id.clone());
            assert!(task.labels.contains_key(DECIDES_BATCH));
            // It works on the second one for longer than a batch.
            open_for += 1;
            if open_for < if made.len() == 2 { 20 } else { 3 } {
                continue;
            }
            open_for = 0;
            let ids: Vec<String> = task.labels[DECIDES_ITEMS].split(',').map(String::from).collect();
            for id in &ids {
                rig.decides(&task, settle(Some(short_id(id)), "nothing to do")).await.unwrap();
            }
            rig.ends(&task, RunStatus::Done).await;
            let done = TaskPatch { status: Some(TaskStatus::Done), ..Default::default() };
            rig.engine.l4.store.update(&task.id, &done).await.unwrap();
        }
    }
    assert!(made.len() <= 180 / 15, "{} decision tasks", made.len());
    assert!(rig.phone().is_empty(), "{:?}", rig.phone());
    let messages = rig.messages().await;
    assert!(messages.len() == 30 && messages.iter().all(|m| matches!(m.outcome(), Some(Outcome::Settled { .. }))), "each was decided once");
}

#[tokio::test]
async fn an_excluded_scopes_words_are_in_no_decision_task() {
    let rig = managed();
    let marked = |key: &str, class: Class, scope: &str| {
        let mut item = item(key, class, &clock("09:00"));
        item.title = format!("MARKER {key}");
        item.text = "MARKER".into();
        item.scope = Some(scope.into());
        item
    };
    let mut quotes = marked("quotes", Class::Update, "demo");
    quotes.also_of = vec!["vault".into()];
    let items = [
        marked("a", Class::Question, "private"),
        marked("b", Class::Question, "vault"),
        marked("c", Class::Urgent, "private"),
        marked("d", Class::Update, "vault"),
        quotes,
        item("open", Class::Update, &clock("09:00")),
        item("question", Class::Question, &clock("09:00")),
    ];
    for time in ["09:00", "09:15", "09:20", "10:30"] {
        rig.pass(&items, &clock(time)).await;
    }
    // A real question too, which goes by the run's journal and its screen.
    let task = rig.task("private", "MARKER task", |_| {}).await;
    rig.asks(&task, "MARKER question?").await;
    rig.look(Utc::now()).await;
    let deciders = rig.deciders().await;
    assert_eq!(deciders.len(), 2, "the two that may be known");
    for task in deciders {
        assert!(!serde_json::to_string(&task).unwrap().contains("MARKER"), "{task:?}");
        assert!(!serde_json::to_string(&rig.journal(&task.id).await).unwrap().contains("MARKER"));
    }
    assert_eq!(rig.phone().iter().filter(|t| t.contains("MARKER a")).count(), 1, "the owner had it at once: {:?}", rig.phone());
}

/// The scope is excluded while its message waits to be handed over.
#[tokio::test]
async fn a_scope_excluded_meanwhile_is_taken_back_from_the_manager() {
    let rig = managed();
    let items = [item("server:shop", Class::Update, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    rig.engine.shared.factory.write().unwrap().config.daemon.orchestrator.as_mut().unwrap().exclude.push("demo".into());
    rig.pass(&items, &clock("09:20")).await;
    assert!(rig.deciders().await.is_empty());
    assert!(matches!(rig.message("server").await.outcome(), Some(Outcome::Undecided { because: Undecided::NoManager, .. })));
}

#[tokio::test]
async fn without_an_orchestrator_what_waited_for_it_is_the_owners() {
    let rig = managed();
    let items = [item("server:shop", Class::Question, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    assert!(rig.phone().is_empty());
    rig.without_orchestrator();
    rig.pass(&items, &clock("09:01")).await;
    let sent = rig.phone();
    assert!(sent.len() == 1 && !sent[0].contains("did not decide"), "nobody was there to decide: {sent:?}");
    // And what is new goes to the owner at once.
    rig.pass(&[items[0].clone(), item("server:app", Class::Question, &clock("09:02"))], &clock("09:02")).await;
    assert_eq!(rig.phone().len(), 2);
}

#[tokio::test]
async fn without_manager_first_nothing_is_put_to_the_manager() {
    let rig = managed_with(&MANAGED.replace("  manager_first: { max_wait: 1h, batch: 15m }\n", ""));
    rig.pass(&[item("a", Class::Question, &clock("09:00")), item("b", Class::Update, &clock("09:00"))], &clock("09:00")).await;
    assert!(rig.deciders().await.is_empty());
    assert_eq!(rig.phone().len(), 1);

    // A question goes to it as it did, and comes back with a reason alone.
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let run = rig.asks(&task, "merge?").await;
    let id = rig.engine.l4_service().on_blocked(&run.id).await.expect("today's decision task");
    let decider = rig.decider().await;
    assert!(decider.id == id && !decider.labels.contains_key(DECIDES_ITEMS) && !decider.instructions.contains("--tried"), "{}", decider.instructions);
    let plain = Decision::Escalate { reason: "yours".into(), options: Vec::new(), choice: None, item: None, tried: None, why: None, recommend: None };
    rig.decides(&decider, plain).await.unwrap();
    rig.look(Utc::now()).await;
    assert!(rig.phone().iter().any(|t| t.contains("merge?") && t.contains("Why you: yours")), "{:?}", rig.phone());
}

/// What is not the manager's at all: what somebody wrote to the owner, its
/// own decision tasks, what its own agent asks, a chat, a benchmark.
#[tokio::test]
async fn some_things_are_the_owners_alone() {
    let rig = managed();
    rig.notify(None, "the radar is ready", Some(Class::Question), None).await.unwrap();
    let mut bridge = item("bridge", Class::Question, &clock("09:00"));
    bridge.source = om::SOURCE_BRIDGE.into();
    let mut budget = item("budget", Class::Question, &clock("09:00"));
    budget.source = om::SOURCE_BUDGET.into();
    let mut decider_failed = item("failed_exhausted:x", Class::Question, &clock("09:00"));
    let label = |key: &str| std::collections::BTreeMap::from([(key.to_string(), "x".to_string())]);
    decider_failed.task_id = Some(rig.task("top", "An old one", |n| n.labels = label(DECIDES_ITEMS)).await.id);
    let attempt = NewTask { title: "bench".into(), scope: Some("demo".into()), agent: Some("shell".into()), worktree: Some(false), ..Default::default() };
    let origin = factory_core::bench::BenchOrigin { bench_run_id: "b".into(), case_id: "c".into(), agent: "shell".into(), attempt: 1, ..Default::default() };
    let mut benched = item("failed_exhausted:y", Class::Question, &clock("09:00"));
    benched.task_id = Some(
        rig.engine
            .l4_service()
            .create_bench_task(attempt, origin, uuid::Uuid::new_v4().to_string())
            .await
            .unwrap()
            .id,
    );
    rig.pass(&[bridge, budget, decider_failed, benched], &clock("09:00"))
        .await;
    assert!(rig.deciders().await.is_empty());

    let chat = rig.task("demo", "A chat", |n| n.labels = label(factory_environment::channels::LABEL_CHANNEL)).await;
    rig.asks(&chat, "And now?").await;
    let own = rig.task("top", "Tidy the vault", |n| n.agent = Some("boss".into())).await;
    rig.asks(&own, "May I delete it?").await;
    for run in rig.engine.l4.store.runs(&own.id, 1).await.unwrap() {
        assert_eq!(rig.engine.l4_service().on_blocked(&run.id).await, None);
    }
    rig.look(Utc::now()).await;
    assert!(rig.deciders().await.is_empty(), "{:?}", rig.deciders().await);
    assert!(rig.phone().iter().any(|t| t.contains("May I delete it?")), "{:?}", rig.phone());
}

// ========================================================= what it may decide

#[tokio::test]
async fn several_updates_are_decided_one_by_one_by_the_start_of_their_ids() {
    let rig = managed();
    let items = [item("done:a", Class::Update, &clock("09:00")), item("done:b", Class::Update, &clock("09:01")), item("done:c", Class::Report, &clock("09:02"))];
    rig.pass(&items, &clock("09:02")).await;
    assert!(rig.deciders().await.is_empty(), "collected first");
    rig.pass(&items, &clock("09:17")).await;
    let decider = rig.decider().await;
    assert_eq!(decider.title, "Decide: 3 updates");
    let id = |m: OwnerMessage| m.id;
    let (a, b) = (id(rig.message("done:a").await), id(rig.message("done:b").await));

    assert!(rig.decides(&decider, settle(None, "fine")).await.unwrap_err().contains("say which one"));
    assert!(rig.decides(&decider, settle(Some("zzzz"), "fine")).await.unwrap_err().contains("is not in this decision task"));
    let answer = Decision::Answer { text: "yes".into(), reason: "r".into(), picked: Vec::new() };
    assert!(rig.decides(&decider, answer).await.is_err());
    rig.decides(&decider, settle(Some(short_id(&a)), "fine")).await.unwrap();
    let Decision::Escalate { reason, options, choice, tried, why, recommend, .. } = escalate("the plan is too small") else { unreachable!() };
    let of_b = Decision::Escalate { reason, options, choice, item: Some(short_id(&b).into()), tried, why, recommend };
    rig.decides(&decider, of_b).await.unwrap();

    // The third it said nothing about.
    rig.ends(&decider, RunStatus::Done).await;
    assert!(matches!(rig.message("done:c").await.outcome(), Some(Outcome::Undecided { because: Undecided::Ended, .. })));
    let later = Utc::now() + Duration::hours(2);
    rig.engine.l4_service().outbox_pass(said(&items), later).await.unwrap();
    let all = rig.phone().join("\n");
    assert!(!all.contains("title of done:a") && all.contains("title of done:b"), "{all}");
}

#[tokio::test]
async fn an_escalation_says_what_was_tried_why_the_owner_and_what_it_would_do() {
    let rig = managed();
    let items = [item("server:shop", Class::Question, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    let decider = rig.decider().await;
    let bare = Decision::Escalate { reason: "too small".into(), options: Vec::new(), choice: None, item: None, tried: None, why: None, recommend: None };
    let refused = rig.decides(&decider, bare).await.unwrap_err();
    for part in ["--tried", "--why", "money", "--recommend"] {
        assert!(refused.contains(part), "{part}: {refused}");
    }
    assert!(!refused.contains("--reason"), "it gave one: {refused}");

    let mut good = escalate("The server is too small for the load.");
    if let Decision::Escalate { choice, .. } = &mut good {
        *choice = Choice::one_of(vec!["Buy it".into(), "Leave it".into()]);
    }
    rig.decides(&decider, good).await.unwrap();
    rig.pass(&items, &clock("09:05")).await;
    let sent = rig.phone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    for part in ["it costs money", "too small for the load", "restarted it twice", "buy the larger plan", "1. Buy it", "2. Leave it"] {
        assert!(sent[0].contains(part), "{part}: {}", sent[0]);
    }
    let item = rig.message("server:shop").await.item;
    assert_eq!((item.tried.as_deref(), item.recommendation.as_deref()), (Some("restarted it twice"), Some("buy the larger plan")));
    assert!(item.choice.is_some(), "kept, though the source knows nothing of it");
}

/// Its run failed, or ended without a word: the owner is told at once, not
/// after `max_wait`, and the failed decision task is no message of its own.
#[tokio::test]
async fn a_decision_task_that_ends_without_deciding_leaves_it_to_the_owner() {
    let rig = managed();
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    rig.asks(&task, "merge?").await;
    let now = Utc::now();
    rig.look(now).await;
    let decider = rig.decider().await;
    let store = &rig.engine.l4.store;
    store.update(&decider.id, &TaskPatch { status: Some(TaskStatus::Blocked), ..Default::default() }).await.unwrap();
    rig.ends(&decider, RunStatus::Failed).await;
    rig.look(now + Duration::minutes(1)).await;
    let sent = rig.phone();
    assert!(sent.len() == 1 && sent[0].contains("merge?") && sent[0].contains("ended without deciding"), "{sent:?}");
    assert!(rig.messages().await.iter().all(|m| m.item.task_id.as_deref() != Some(decider.id.as_str())), "{:?}", rig.messages().await);
    rig.decider().await;
}

/// The thing is over while the manager has it: its decision task goes with
/// it, unless a run of it is at work.
#[tokio::test]
async fn what_its_source_settles_is_not_waited_for_any_more() {
    let rig = managed();
    rig.pass(&[item("server:shop", Class::Question, &clock("09:00"))], &clock("09:00")).await;
    let decider = rig.decider().await;
    rig.pass(&[], &clock("09:10")).await;
    let closed = rig.engine.l4.store.get(&decider.id).await.unwrap().unwrap();
    assert!(closed.status.is_terminal());
    assert!(rig.phone().is_empty());

    // Back within the hour, it was never looked at: it is asked now.
    rig.pass(&[item("server:shop", Class::Question, &clock("09:00"))], &clock("09:20")).await;
    assert_eq!(rig.deciders().await.len(), 2);

    // At work, it is left alone, and may say that it was its doing.
    let second = rig.deciders().await.remove(1);
    rig.run(&second, "tok", RunPatch { status: Some(RunStatus::Running), ..Default::default() }).await;
    rig.pass(&[], &clock("09:25")).await;
    assert!(!rig.engine.l4.store.get(&second.id).await.unwrap().unwrap().status.is_terminal());
    rig.decides(&second, settle(None, "I restarted it")).await.unwrap();
    let message = rig.message("server:shop").await;
    assert_eq!((message.state, message.settled_by.as_deref()), (State::Settled, Some("manager")));
}

// ================================================================= a restart

#[tokio::test]
async fn a_daemon_that_restarts_asks_nothing_twice_and_starts_what_was_not_started() {
    let rig = managed();
    let items = [item("server:shop", Class::Question, &clock("09:00")), item("done:a", Class::Update, &clock("09:00"))];
    let start = rig.engine.l4_service().outbox_pass(said(&items), at(&clock("09:00"))).await.unwrap();
    let decider = rig.decider().await;
    assert_eq!(start, vec![decider.id.clone()], "for the caller to start");
    // It stopped before it did. Nothing of this is in memory.
    assert!(rig.engine.l4_service().outbox_pass(said(&items), at(&clock("09:00")) + Duration::seconds(30)).await.unwrap().is_empty());
    let start = rig.engine.l4_service().outbox_pass(said(&items), at(&clock("09:01"))).await.unwrap();
    assert_eq!(start, vec![decider.id.clone()]);
    rig.decider().await;

    // It stopped between writing down the turn and making its task.
    let store = rig.engine.l4.outbox.store.clone();
    let mut message = rig.message("done:a").await;
    message.manager.as_mut().unwrap().task_id = Some("never-made".into());
    store.write(vec![message]).await.unwrap();
    rig.pass(&items, &clock("09:20")).await;
    assert!(matches!(rig.message("done:a").await.outcome(), Some(Outcome::Undecided { because: Undecided::Ended, .. })));
    rig.decider().await;
}

// ================================================================= questions

#[tokio::test]
async fn a_blocked_runs_question_is_answered_by_the_manager_and_the_owner_hears_nothing() {
    let rig = managed();
    let task = rig.task("demo", "PR 2097", |n| n.instructions = "Merge only when it is clean.".into()).await;
    let run = rig.asks(&task, "merge as it is?").await;
    assert_eq!(rig.engine.l4_service().on_blocked(&run.id).await, None, "the outbox gives the turn");
    let now = Utc::now();
    rig.look(now).await;
    rig.look(now + Duration::minutes(2)).await;
    let decider = rig.decider().await;
    let message = rig.message("blocked:").await;
    assert_eq!((decider.labels[DECIDES_ITEMS].as_str(), decider.labels[crate::escalation::DECIDES_RUN].as_str()), (message.id.as_str(), run.id.as_str()));
    for part in ["merge as it is?", "Merge only when it is clean.", "--tried", "--why", "--recommend"] {
        assert!(decider.instructions.contains(part), "{part}: {}", decider.instructions);
    }
    assert!(rig.decides(&decider, settle(None, "no matter")).await.unwrap_err().contains("waiting for a word"));
    let answer = Decision::Answer { text: "merge it".into(), reason: "it is clean".into(), picked: Vec::new() };
    let said = rig.decides(&decider, answer).await.unwrap();
    assert!(said.contains("typed into attempt 1"), "{said}");
    let kinds = rig.kinds(&task.id).await;
    for kind in [ORCHESTRATOR_ASKED_KIND, crate::escalation::ORCHESTRATOR_DECIDED_KIND, "answer"] {
        assert!(kinds.iter().any(|k| k == kind), "{kind}: {kinds:?}");
    }
    rig.look(now + Duration::hours(3)).await;
    assert!(rig.phone().is_empty(), "{:?}", rig.phone());
    let recorded = rig.decisions(&decider).await.remove(0);
    assert_eq!((&recorded["decision"], &recorded["items"][0]["task_id"]), (&"answer".into(), &task.id.clone().into()));
}

/// The options the manager offers are buttons, and what the owner answers is
/// typed into the run -- by the message, and with the numbers it showed.
#[tokio::test]
async fn an_escalated_question_is_one_message_and_its_answer_arrives() {
    let rig = managed();
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let run = rig.asks(&task, "merge as it is?").await;
    let now = Utc::now();
    rig.look(now).await;
    let before = rig.message("blocked:").await.id;
    let mut decision = escalate("It goes against the rule.");
    if let Decision::Escalate { choice, .. } = &mut decision {
        *choice = Choice::one_of(vec!["Merge as it is".into(), "Wait".into()]);
    }
    rig.decides(&rig.decider().await, decision).await.unwrap();
    for minute in [1, 2, 90] {
        rig.look(now + Duration::minutes(minute)).await;
    }
    let asked: Vec<Call> = rig.bot.sent().into_iter().filter(|c| c.button("Wait").is_some()).collect();
    assert_eq!((asked.len(), rig.phone().len()), (1, 1), "{:?}", rig.phone());
    assert_eq!(rig.message("blocked:").await.id, before, "its options are another question's, and it is the same message");

    let _gateway = rig.serve();
    rig.bot.push(press(1, OWNER, &asked[0].button("Wait").unwrap(), rig.sent_as(&run).await));
    let answer = wait_for_entry(&rig, &task, "answer").await.data.unwrap();
    assert_eq!(answer["picked"], serde_json::json!([1]));
}

/// The agent says it again in other words, with nobody having answered: the
/// owner has the first wording, the manager has had its say.
#[tokio::test]
async fn a_question_put_in_other_words_is_not_the_managers_again() {
    let rig = managed();
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let run = rig.asks(&task, "merge as it is?").await;
    let now = Utc::now();
    rig.look(now).await;
    rig.decides(&rig.decider().await, escalate("It goes against the rule.")).await.unwrap();
    rig.look(now + Duration::minutes(1)).await;
    rig.engine.l4_service().entry(&task.id, TaskEntry::new("agent", "blocked", "Shall I merge it now?").in_run(&run.id)).await;
    rig.look(now + Duration::minutes(2)).await;
    rig.decider().await;
    let last = rig.phone().pop().unwrap();
    assert!(last.contains("Shall I merge it now?") && last.contains("It goes against the rule."), "{last}");

    // Answered, the next question is a new one.
    let answered = TaskEntry::new("owner", crate::operations::ANSWER_KIND, "answered by the owner").in_run(&run.id);
    rig.engine.l4_service().entry(&task.id, answered).await;
    rig.engine.l4_service().entry(&task.id, TaskEntry::new("agent", "blocked", "And the tag?").in_run(&run.id)).await;
    rig.look(now + Duration::minutes(3)).await;
    assert_eq!(rig.deciders().await.len(), 2);
}

/// A new attempt that comes to the same point asks nobody anew: the message
/// the owner has is about it, and a reply to it answers the run that waits.
#[tokio::test]
async fn a_new_attempt_with_the_same_question_goes_on_under_the_first_message() {
    let rig = managed();
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let first = rig.asks(&task, "merge as it is?").await;
    let now = Utc::now();
    rig.look(now).await;
    rig.decides(&rig.decider().await, escalate("It goes against the rule.")).await.unwrap();
    rig.look(now + Duration::minutes(1)).await;
    let (message, sent_as) = (rig.message("blocked:").await, rig.sent_as(&first).await);
    assert_eq!(rig.phone().len(), 1);

    let lost = RunPatch { status: Some(RunStatus::Cancelled), ended_at: Some(Utc::now()), ..Default::default() };
    rig.engine.l4.store.update_run(&first.id, &lost).await.unwrap();
    rig.look(now + Duration::minutes(5)).await;
    let second = rig.asks(&task, "merge as it is?").await;
    rig.look(now + Duration::hours(3)).await;
    assert_eq!(rig.phone().len(), 1, "{:?}", rig.phone());
    rig.decider().await;
    let going_on = rig.message(&format!("blocked:{}", second.id)).await;
    assert_eq!((going_on.id.as_str(), going_on.sends, going_on.is_open()), (message.id.as_str(), 1, true));
    assert_eq!(going_on.item.why_owner.as_deref(), Some("It goes against the rule."), "its words are back");

    let _gateway = rig.serve();
    rig.bot.push(reply(1, 500, sent_as, "yes, merge it"));
    let answer = wait_for_entry(&rig, &task, "answer").await;
    assert_eq!(answer.run_id.as_deref(), Some(second.id.as_str()));
}

/// A run that fails while it waits for its answer is the question that is
/// there already, not a second message.
#[tokio::test]
async fn a_run_that_goes_down_with_its_question_open_is_the_same_message() {
    let rig = managed();
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let run = rig.asks(&task, "merge as it is?").await;
    let now = Utc::now();
    rig.look(now).await;
    rig.decides(&rig.decider().await, escalate("It goes against the rule.")).await.unwrap();
    rig.look(now + Duration::minutes(1)).await;
    rig.engine.l4_service().fail_run(&run.id, factory_core::run::FailKind::BlockedTimeout, "nobody answered").await;
    rig.look(now + Duration::minutes(2)).await;
    let about: Vec<OwnerMessage> = rig.messages().await.into_iter().filter(|m| m.item.task_id.as_deref() == Some(task.id.as_str())).collect();
    assert_eq!(about.len(), 1, "{about:?}");
    assert!(about[0].is_open() && about[0].item.kind == "failed_exhausted", "{:?}", about[0]);
    assert_eq!(rig.phone().len(), 1, "{:?}", rig.phone());
    rig.decider().await;
}

// ============================================================ the owner's word

#[tokio::test]
async fn what_the_owner_decides_becomes_one_task_and_nothing_more_is_sent() {
    let rig = managed();
    let items = [item("server:shop", Class::Question, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    let mut decision = escalate("The server is too small.");
    if let Decision::Escalate { choice, .. } = &mut decision {
        *choice = Choice::one_of(vec!["Buy it".into(), "Leave it".into()]);
    }
    rig.decides(&rig.decider().await, decision).await.unwrap();
    rig.pass(&items, &clock("09:05")).await;
    let message = rig.message("server:shop").await;
    let id = short_id(&message.id).to_string();
    assert!(rig.says(&id, "", &[7], false).await.is_err(), "it offers no eighth");
    assert!(rig.says("", "yes", &[], false).await.is_err());

    let line = rig.says(&id, "but the yearly plan", &[0], false).await.unwrap();
    assert!(line.contains("1 taken") && line.contains("carries it out"), "{line}");
    let carried: Vec<Task> = rig.tasks().await.into_iter().filter(|t| t.labels.contains_key(CARRIES_OUT)).collect();
    assert_eq!(carried.len(), 1);
    assert_eq!((carried[0].agent.as_str(), carried[0].labels[CARRIES_OUT].as_str()), ("boss", message.id.as_str()));
    for part in ["The owner has decided", "Buy it", "but the yearly plan", "title of server:shop", "buy the larger plan"] {
        assert!(carried[0].instructions.contains(part), "{part}: {}", carried[0].instructions);
    }
    assert!(rig.says(&id, "no, leave it", &[], false).await.unwrap_err().contains("answered already"));

    for hour in 1..80 {
        rig.engine.l4_service().outbox_pass(said(&items), at(&clock("09:05")) + Duration::hours(hour)).await.unwrap();
    }
    assert_eq!(rig.phone().len(), 1, "{:?}", rig.phone());
    let message = rig.message("server:shop").await;
    assert_eq!((message.state, message.settled_by.as_deref(), message.is_open()), (State::Answered, Some("the owner"), true));
    rig.engine.l4_service().outbox_pass(said(&[]), at(&clock("09:05")) + Duration::hours(90)).await.unwrap();
    assert_eq!(rig.message("server:shop").await.settled_by.as_deref(), Some("the owner"));
}

/// The manager still has it: what it says afterwards is too late.
#[tokio::test]
async fn the_owner_may_answer_before_the_manager_has() {
    let rig = managed();
    let items = [item("server:shop", Class::Question, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    let decider = rig.decider().await;
    rig.says(&rig.message("server:shop").await.id, "switch it off", &[], false).await.unwrap();
    assert!(rig.engine.l4.store.get(&decider.id).await.unwrap().unwrap().status.is_terminal(), "there is nothing left to decide");
    assert!(rig.decides(&decider, settle(None, "restarted it")).await.unwrap().contains("dropped"));
    rig.pass(&items, &clock("10:30")).await;
    assert_eq!(rig.message("server:shop").await.state, State::Answered);
    assert!(rig.phone().is_empty());
}

#[tokio::test]
async fn an_answer_to_a_message_goes_where_it_belongs_or_is_refused() {
    let rig = managed();
    // A run's question: into its session, as `factory task answer` does.
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    let run = rig.asks(&task, "merge?").await;
    rig.look(Utc::now()).await;
    let said = rig.says(&rig.message(&format!("blocked:{}", run.id)).await.id, "yes", &[], false).await.unwrap();
    assert!(said.contains("typed into attempt 1"), "{said}");
    assert!(rig.tasks().await.iter().all(|t| !t.labels.contains_key(CARRIES_OUT)));

    let mut approval = item("approval", Class::Question, &clock("09:00"));
    approval.actions = vec![Action::Approve, Action::Reject];
    approval.run_id = Some("r-1".into());
    let mut private = item("private", Class::Question, &clock("09:00"));
    private.scope = Some("vault".into());
    let items = [approval, private, item("open", Class::Question, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    let refused = rig.says(&rig.message("approval").await.id, "yes", &[], false).await.unwrap_err();
    assert!(refused.contains("factory run approve r-1"), "{refused}");
    let refused = rig.says(&rig.message("private").await.id, "yes", &[], false).await.unwrap_err();
    assert!(refused.contains("kept from the orchestrator"), "{refused}");
    rig.without_orchestrator();
    let refused = rig.says(&rig.message("open").await.id, "yes", &[], false).await.unwrap_err();
    assert!(refused.contains("no orchestrator"), "{refused}");
}

/// A run's token answers nothing for the owner, and makes no rule.
#[tokio::test]
async fn only_the_owner_answers_and_makes_rules() {
    let rig = managed();
    rig.pass(&[item("server:shop", Class::Question, &clock("09:00"))], &clock("09:00")).await;
    let task = rig.task("top", "Busy", |n| n.agent = Some("boss".into())).await;
    rig.run(&task, "tok", RunPatch::default()).await;
    let id = rig.message("server:shop").await.id;
    for request in [
        Request::OwnerMessageAnswer { id, text: "yes".into(), picked: Vec::new(), always: false },
        Request::Rules,
        Request::RuleWithdraw { id: "aaaa".into() },
        Request::TaskAnswer { id: task.id.clone(), text: "yes".into(), picked: Vec::new(), asked: None, reason: None, always: true },
    ] {
        assert!(matches!(rig.ask(request.clone(), Some("tok")).await, Response::Error { .. }), "{request:?}");
    }
    assert_eq!(rig.policy(), POLICY);
}

// ============================================================= standing rules

#[tokio::test]
async fn always_writes_a_rule_and_leaves_the_rest_of_the_policy_alone() {
    let rig = managed();
    let task = rig.task("demo", "PR 2097", |_| {}).await;
    rig.asks(&task, "merge when only the lint is red?").await;
    let request = Request::TaskAnswer { id: task.id.clone(), text: "yes, merge it".into(), picked: Vec::new(), asked: None, reason: None, always: true };
    let Payload::Text { text } = rig.owner(request).await else { panic!("a line") };
    assert!(text.contains("always so from now on"), "{text}");
    rig.pass(&[item("server:shop", Class::Question, &clock("09:00"))], &clock("09:00")).await;
    rig.says(&rig.message("server:shop").await.id, "restart it", &[], true).await.unwrap();

    let rules = rig.rules().await;
    assert!(rules.policy.as_deref().unwrap().ends_with("policy.md"));
    assert_eq!(rules.kept_out, ["private", "vault", "secretive"]);
    let all: Vec<(&str, &str)> = rules.rules.iter().map(|r| (r.asked.as_str(), r.answer.as_str())).collect();
    assert_eq!(all, [("PR 2097: merge when only the lint is red?", "yes, merge it"), ("title of server:shop: text of server:shop", "restart it")]);
    assert!(rig.policy().starts_with(POLICY), "{}", rig.policy());

    // A change of the owner's own around the section stays as it is.
    let edited = format!("{}\nMy own last line, no break", rig.policy());
    std::fs::write(rig.root.join("policy.md"), &edited).unwrap();
    let first = rules.rules[0].clone();
    rig.owner(Request::RuleWithdraw { id: first.id[..5].into() }).await;
    let after = rig.policy();
    assert!(after.starts_with(POLICY) && after.ends_with("My own last line, no break") && !after.contains("lint is red"), "{after}");
    assert_eq!(rig.rules().await.rules, rules.rules[1..]);
    assert!(matches!(rig.ask(Request::RuleWithdraw { id: first.id }, None).await, Response::Error { .. }));
}

#[tokio::test]
async fn no_rule_is_made_of_an_excluded_or_sensitive_scope_and_then_nothing_is_answered() {
    let rig = managed();
    for scope in ["private", "secretive"] {
        let task = rig.task(scope, "Letter", |_| {}).await;
        let run = rig.asks(&task, "send it?").await;
        let request = Request::TaskAnswer { id: task.id.clone(), text: "yes".into(), picked: Vec::new(), asked: None, reason: None, always: true };
        assert!(matches!(rig.ask(request, None).await, Response::Error { message, .. } if message.contains("no standing rule")), "{scope}");
        assert!(rig.engine.l4_service().waiting_question(&run.id).await.unwrap().is_some(), "still open");
    }
    let mut vault = item("v", Class::Question, &clock("09:00"));
    vault.scope = Some("vault".into());
    rig.pass(&[vault], &clock("09:00")).await;
    assert!(rig.says(&rig.message("v").await.id, "yes", &[], true).await.unwrap_err().contains("no standing rule"));
    assert_eq!(rig.policy(), POLICY);

    // Without a file there is nowhere to write one, and the list says so.
    rig.engine.shared.factory.write().unwrap().config.daemon.orchestrator.as_mut().unwrap().policy = None;
    assert_eq!(rig.rules().await.policy, None);
}

/// The link stays a link: replacing it would leave the file it leads to, the
/// one the manager reads elsewhere, without the rule.
#[tokio::test]
async fn a_policy_behind_a_link_is_written_where_it_is() {
    let rig = managed();
    let real = rig.root.join("projects/real-policy.md");
    std::fs::rename(rig.root.join("policy.md"), &real).unwrap();
    std::os::unix::fs::symlink(&real, rig.root.join("policy.md")).unwrap();
    rig.pass(&[item("server:shop", Class::Question, &clock("09:00"))], &clock("09:00")).await;
    rig.says(&rig.message("server:shop").await.id, "restart it", &[], true).await.unwrap();
    assert!(std::fs::symlink_metadata(rig.root.join("policy.md")).unwrap().is_symlink());
    assert!(std::fs::read_to_string(&real).unwrap().contains("always: restart it"));
}

// =============================================================== acceptance 9

/// The manager's round and the owner's word, and then the outbox's journal and
/// the log: who decided what, and nothing of what was said.
#[tokio::test]
async fn what_the_manager_and_the_owner_said_is_not_in_the_outboxs_journal_or_the_log() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || writer.clone()).finish();
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _here = tracing::subscriber::set_default(subscriber);

    let rig = managed();
    let marked = |key: &str| {
        let mut item = item(key, Class::Question, &clock("09:00"));
        item.title = "MARKERTITLE".into();
        item.text = "MARKERTEXT".into();
        item
    };
    let items = [marked("a"), marked("b"), marked("c")];
    rig.pass(&items, &clock("09:00")).await;
    for decider in rig.deciders().await {
        let of = decider.labels[DECIDES_ITEMS].clone();
        if of == rig.message("a").await.id {
            rig.decides(&decider, settle(None, "MARKERSETTLED")).await.unwrap();
        } else if of == rig.message("b").await.id {
            let Decision::Escalate { options, choice, item, why, .. } = escalate("") else { unreachable!() };
            let words = Decision::Escalate { reason: "MARKERREASON".into(), options, choice, item, tried: Some("MARKERTRIED".into()), why, recommend: Some("MARKERADVICE".into()) };
            rig.decides(&decider, words).await.unwrap();
        }
    }
    rig.pass(&items, &clock("10:05")).await;
    assert!(rig.phone().join("\n").contains("MARKERREASON"));
    rig.says(&rig.message("b").await.id, "MARKERANSWER", &[], true).await.unwrap();
    let rule = rig.rules().await.rules.remove(0);
    rig.owner(Request::RuleWithdraw { id: rule.id }).await;

    let written = serde_json::to_string(&rig.journal(OUTBOX_JOURNAL).await).unwrap();
    for part in ["owner_message_to_manager", "owner_message_decided", "settled", "escalated", "time_up", "owner_message_answered", "standing_rule_added", "standing_rule_withdrawn"] {
        assert!(written.contains(part), "no {part}: {written}");
    }
    let log = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    for (name, text) in [("the journal", &written), ("the log", &log)] {
        for secret in ["MARKER", &PHONE.to_string()] {
            let at = text.find(secret).map(|at| text[at.saturating_sub(200)..].chars().take(300).collect::<String>());
            assert!(at.is_none(), "{secret} is in {name}: {at:?}");
        }
    }
}

// =========================================================== the daily report

/// [`MANAGED`] with a report to `channel`, due now: the last was a day ago.
async fn reporting(channel: &str) -> Rig {
    let sensitive = MANAGED.replace("sensitive: [secretive]", "sensitive: [secretive, private]");
    let rig = managed_with(&format!("{sensitive}  daily_report: {{ channel: {channel}, at: \"07:30\" }}\n"));
    rig.engine.send_daily_report(Utc::now() - Duration::days(1)).await.unwrap();
    rig
}

/// What a report says under `title`.
fn under<'r>(report: &'r str, title: &str) -> &'r str {
    let (_, rest) = report.split_once(&format!("\n{title}\n")).unwrap_or_else(|| panic!("no {title} in\n{report}"));
    rest.split("\n\n\n").next().unwrap_or_default().trim()
}

const NEEDS: &str = "WHAT NEEDS YOU";
const DECIDED: &str = "WHAT THE MANAGER DECIDED FOR YOU";

impl Rig {
    /// The report of `days` from now, as the phone has it.
    async fn report_in(&self, days: i64) -> String {
        self.engine.send_daily_report(Utc::now() + Duration::days(days)).await.unwrap();
        self.phone().into_iter().rfind(|text| text.contains(NEEDS)).expect("a report")
    }

    /// The manager's decision on the message `key` of `decider`.
    async fn about(&self, decider: &Task, key: &str, mut decision: Decision) {
        let id = self.message(key).await.id;
        match &mut decision {
            Decision::Escalate { item, .. } | Decision::Settle { item, .. } => *item = Some(id),
            Decision::Answer { .. } => unreachable!("only a question is answered"),
        }
        self.decides(decider, decision).await.unwrap();
    }
}

/// What the manager's prompt promises: "What you settle never reaches the
/// owner's phone; the owner reads your reason in the daily report."
#[tokio::test]
async fn the_report_says_what_was_settled_and_why_and_counts_what_the_manager_still_has() {
    let rig = reporting("phone").await;
    let new = |key: &str, class| item(key, class, &clock("09:00"));
    let mut items = vec![new("server:shop", Class::Update), new("slow:r1", Class::Report), new("slow:r2", Class::Report), new("server:mail", Class::Update)];
    rig.pass(&items, &clock("09:00")).await;
    rig.pass(&items, &clock("09:15")).await;
    let decider = rig.decider().await;
    assert!(decider.instructions.contains("the owner reads your reason in the daily report"), "{}", decider.instructions);
    rig.about(&decider, "server:shop", settle(None, "It answers again.")).await;
    rig.about(&decider, "slow:r1", settle(None, "It takes that long every Sunday.")).await;
    rig.about(&decider, "slow:r2", escalate("It runs on the large machine.")).await;
    items.push(new("server:old", Class::Question));
    rig.pass(&items, &clock("09:20")).await;

    let report = rig.report_in(0).await;
    let decided = under(&report, DECIDED);
    assert_eq!(decided.matches("• ").count(), 2, "{decided}");
    for (title, why) in [("server:shop", "It answers again."), ("slow:r1", "It takes that long every Sunday.")] {
        assert!(decided.contains(&format!("• title of {title} (demo)\n  Dealt with.\n  Why: {why}\n")), "{decided}");
    }
    // Of class `report` and settled: it is above, and for nobody a second time.
    assert!(!report.contains("FOR THE RECORD") && report.matches("title of slow:r1").count() == 1, "{report}");
    let needs = under(&report, NEEDS);
    assert!(needs.starts_with("• title of slow:r2 (demo)\n") && needs.contains("Recommended: buy the larger plan"), "{needs}");
    assert!(needs.ends_with("\n\n2 things are with the manager. What is not settled there comes to you.") && needs.matches("• ").count() == 1, "{needs}");
    assert!(!report.contains("server:mail") && !report.contains("server:old") && !report.contains("Decide:"), "{report}");

    // The next one: a decision is told once, what needs the owner until it is
    // over, and nothing went back to the manager.
    let next = rig.report_in(1).await;
    assert_eq!(under(&next, DECIDED), "Nothing.");
    assert!(under(&next, NEEDS).contains("title of slow:r2") && !next.contains("FOR THE RECORD"), "{next}");
    rig.pass(&items, &clock("09:35")).await;
    assert_eq!(rig.deciders().await.len(), 2, "the batch and the question");
}

#[tokio::test]
async fn what_the_owner_answered_and_the_manager_carried_out_is_in_the_report_once() {
    let rig = reporting("phone").await;
    let items = [item("server:shop", Class::Question, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    rig.decides(&rig.decider().await, escalate("It is too small.")).await.unwrap();
    rig.pass(&items, &clock("09:05")).await;
    rig.says(&rig.message("server:shop").await.id, "switch it off", &[], false).await.unwrap();
    let carried = rig.tasks().await.into_iter().find(|t| t.labels.contains_key(CARRIES_OUT)).unwrap();
    let done = RunPatch { status: Some(RunStatus::Done), ended_at: Some(Utc::now()), result: Some("It is off.".into()), ..Default::default() };
    rig.run(&carried, "carries", done).await;
    // Its source goes on reporting it.
    rig.pass(&items, &clock("09:10")).await;
    assert!(rig.message("server:shop").await.is_open());

    let report = rig.report_in(0).await;
    assert_eq!(report.matches("title of server:shop").count(), 1, "{report}");
    assert!(under(&report, "WHAT WAS FINISHED").contains("• Carry out: title of server:shop\n"), "{report}");
    assert_eq!((under(&report, NEEDS), under(&report, DECIDED)), ("Nothing.", "Nothing."));
}

/// A run that failed stays failed. Where somebody has said what becomes of
/// it, the report does not call it an open thing.
#[tokio::test]
async fn a_failure_the_manager_or_the_owner_dealt_with_is_not_open_in_the_report() {
    let rig = reporting("phone").await;
    let now = Utc::now();
    let mut runs = Vec::new();
    for title in ["Import", "Translate", "Shrink"] {
        let task = rig.task("demo", title, |_| {}).await;
        let run = rig.run(&task, title, RunPatch { status: Some(RunStatus::Running), ..Default::default() }).await;
        rig.engine.l4_service().fail_run(&run.id, factory_core::run::FailKind::AgentFailed, "exit 1").await;
        runs.push(format!("failed_exhausted:{}", run.id));
    }
    rig.look(now).await;
    for (decider, decision) in [(0, settle(None, "The service was away.")), (1, escalate("It costs money."))] {
        let id = rig.message(&runs[decider]).await.id;
        let decider = rig.deciders().await.into_iter().find(|t| t.labels[DECIDES_ITEMS] == id).unwrap();
        rig.decides(&decider, decision).await.unwrap();
    }
    rig.says(&rig.message(&runs[1]).await.id, "use the other one", &[], false).await.unwrap();
    rig.look(now + Duration::minutes(1)).await;

    let report = rig.report_in(0).await;
    let stands = |title: &str| {
        let (_, entry) = under(&report, "WHAT FAILED").split_once(&format!("• {title} (demo)\n")).unwrap();
        entry.lines().nth(1).unwrap().trim().to_string()
    };
    assert_eq!(stands("Shrink"), "Not fixed, and no further run is planned.");
    assert_eq!(stands("Import"), "The manager has dealt with it.");
    assert_eq!(stands("Translate"), "You have decided what is to be done.");
    assert_eq!(under(&report, NEEDS), "Nothing.\n\n1 thing is with the manager. What is not settled there comes to you.");
}

/// The owner was quicker, and the decision task failed on top of it.
#[tokio::test]
async fn a_decision_that_came_too_late_is_none_and_the_managers_own_failure_is_a_line() {
    let rig = reporting("phone").await;
    rig.pass(&[item("server:shop", Class::Question, &clock("09:00"))], &clock("09:00")).await;
    let decider = rig.decider().await;
    rig.says(&rig.message("server:shop").await.id, "switch it off", &[], false).await.unwrap();
    assert!(rig.decides(&decider, settle(None, "I restarted it.")).await.unwrap().contains("dropped"));
    rig.ends(&decider, RunStatus::Failed).await;
    let report = rig.report_in(0).await;
    assert_eq!(under(&report, DECIDED), "Nothing.\n\n1 run of the manager failed. What was left undecided came to you.");
    assert_eq!(under(&report, "WHAT FAILED"), "Nothing.");
    assert!(!report.contains("I restarted it.") && !report.contains("Decide:"), "{report}");
}

/// On a channel whose provider reads along. Of `private` the manager is told
/// nothing either.
#[tokio::test]
async fn a_sensitive_or_excluded_scope_is_only_counted_in_the_report() {
    let rig = reporting("spare").await;
    let of = |key: &str, scope: &str, class| OwnerItem { scope: Some(scope.into()), ..item(key, class, &clock("09:00")) };
    let quotes = OwnerItem { also_of: vec!["secretive".into()], ..of("date:key", "demo", Class::Update) };
    let items = [of("server:vault", "secretive", Class::Update), quotes, of("server:shop", "demo", Class::Update), of("server:home", "private", Class::Question)];
    rig.pass(&items, &clock("09:00")).await;
    rig.pass(&items, &clock("09:15")).await;
    let decider = rig.decider().await;
    rig.about(&decider, "server:vault", settle(None, "Acme has paid.")).await;
    rig.about(&decider, "date:key", settle(None, "Acme has the new key.")).await;
    rig.about(&decider, "server:shop", settle(None, "It answers again.")).await;

    rig.engine.send_daily_report(Utc::now()).await.unwrap();
    let report = rig.spare().into_iter().rfind(|text| text.contains(NEEDS)).unwrap();
    let decided = under(&report, DECIDED);
    assert!(decided.contains("• title of server:shop (demo)\n  Dealt with.\n  Why: It answers again.\n") && decided.contains("• secretive: 2 decisions\n"), "{decided}");
    assert!(under(&report, NEEDS).starts_with("• private: 1 thing is waiting\n"), "{report}");
    for words in ["Acme", "server:vault", "date:key", "server:home"] {
        assert!(!report.contains(words), "{words} in\n{report}");
    }
}

/// A run that takes longer than its like is for the record. One of the
/// manager's that decides something is not: what it was given is the owner's
/// after `max_wait`.
#[tokio::test]
async fn a_decision_that_takes_long_is_nothing_for_the_owner() {
    let rig = managed();
    let of = |label: &str| BTreeMap::from([(label.to_string(), "x".to_string())]);
    let (batch, question) = (of(DECIDES_ITEMS), of(crate::escalation::DECIDES_RUN));
    for (title, labels) in [("Nightly import", BTreeMap::new()), ("Decide: 3 updates", batch), ("Decide: PR 2097", question)] {
        // Nobody gave it an estimate, so its like is what its finished runs took.
        let new = NewTask { title: title.into(), scope: Some("demo".into()), agent: Some("shell".into()), worktree: Some(false), labels, ..Default::default() };
        let task = rig.engine.l4_service().create(new).await.unwrap();
        let store = &rig.engine.l4.store;
        for n in 0..factory_core::operations::MIN_HISTORY {
            let run = rig.run(&task, &format!("{title} {n}"), Default::default()).await;
            let quick = RunPatch { status: Some(RunStatus::Done), ended_at: Some(run.started_at), ..Default::default() };
            store.update_run(&run.id, &quick).await.unwrap();
        }
        rig.run(&task, title, RunPatch { status: Some(RunStatus::Running), ..Default::default() }).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let found = rig.engine.owner_items(false, Utc::now()).await.items;
    let old: Vec<&str> = found.iter().filter(|i| i.kind == "aging").map(|i| i.title.as_str()).collect();
    assert_eq!(old, ["Nightly import"]);
}

/// What no run asked, with its ticks: the button is German as the text that
/// names it, before a tick and after it.
#[tokio::test]
async fn the_buttons_of_what_the_manager_escalated_speak_the_outboxs_language() {
    let rig = managed_with(&MANAGED.replace("notifications:\n", "notifications:\n  language: de\n"));
    let items = [item("server:shop", Class::Question, &clock("09:00"))];
    rig.pass(&items, &clock("09:00")).await;
    let mut decision = escalate("Es kostet mehr.");
    if let Decision::Escalate { choice, .. } = &mut decision {
        *choice = Some(Choice { options: vec!["Neu starten".into(), "Größer kaufen".into()], multi: true, ..Default::default() });
    }
    rig.decides(&rig.decider().await, decision).await.unwrap();
    rig.pass(&items, &clock("09:05")).await;
    let asked = rig.bot.sent().into_iter().find(|c| c.button("☐ 1. Neu starten").is_some()).unwrap();
    assert!(asked.text().contains("drück „Senden“") && asked.rows().last().unwrap().0 == "Senden: nichts davon", "{}", asked.text());

    let _gateway = rig.serve();
    let sends = rig.engine.l4.outbox.store.sends("phone", Utc::now() - Duration::days(1)).await.unwrap();
    let sent_as = sends[0].channel_ids[0].parse().unwrap();
    rig.bot.push(press(1, OWNER, &asked.button("☐ 1. Neu starten").unwrap(), sent_as));
    wait_for("the tick", || rig.bot.calls().into_iter().find(|c| c.rows().last().is_some_and(|(label, _)| label == "Senden (1)"))).await;
}
