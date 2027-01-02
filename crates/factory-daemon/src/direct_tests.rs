//! Direct work (#476) end to end over a recording runtime: what an agent says about its own work is a task, and nothing
//! that happens to that task reaches the conversation.

use crate::agents::tests::{ask, config_file, instance, recording_engine, recording_engine_over, StubRuntime};
use crate::engine::Engine;
use chrono::{DateTime, Duration, Utc};
use factory_core::adapter::runtime::RuntimeStatus;
use factory_core::direct::{TrackWork, TurnEvent, WorkAnswer, WorkCall, CLOSE_AFTER_HOURS, NEUTRAL_RESULT, NEUTRAL_TITLE};
use factory_core::occupancy::{Doing, OccupancyRow, OccupancySession, Tracking};
use factory_core::protocol::{Envelope, Payload, Request, Response};
use factory_core::run::{FailKind, NewRun, Run, RunStatus, Trigger};
use factory_core::task::{CronSchedule, EstimateFrom, NewTask, Schedule, Task, TaskPatch, TaskReport, TaskStatus};
use factory_plugins::SqliteStore;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const SCOPE: &str = "id: scope-id\nname: demo\npath: .\nruntime: stub\nagents:\n\
    - name: watcher\n  harness: pi\n  lifetime: permanent\n  role: foreman\n  instances: 2\n  max_sessions: 3\n\
    - name: private\n  harness: pi\n  lifetime: permanent\n  track_work: times\n\
    - name: silent\n  harness: pi\n  lifetime: permanent\n  track_work: off\n\
    - name: script\n  harness: shell\n";

struct Rig {
    engine: Arc<Engine>,
    stub: Arc<StubRuntime>,
    root: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

const SESSIONS: [(&str, &str, u32); 4] =
    [("demo/watcher", "watcher", 1), ("demo/watcher#2", "watcher", 2), ("demo/private", "private", 1), ("demo/silent", "silent", 1)];

async fn start_all(engine: &Arc<Engine>) {
    for (_, name, n) in SESSIONS {
        engine.l3_service().start_instance("demo", name, n).await.unwrap();
    }
}

/// Every permanent agent up, each in a session of its own.
async fn rig() -> Rig {
    let (engine, stub, root) = recording_engine(SCOPE);
    start_all(&engine).await;
    Rig { engine, stub, root }
}

fn start(title: &str, minutes: u64) -> WorkCall {
    WorkCall::Start { title: Some(title.into()), estimate_seconds: Some(minutes * 60) }
}
fn progress(text: &str) -> WorkCall {
    WorkCall::Progress { text: Some(text.into()), estimate_seconds: None }
}
fn waiting(text: &str) -> WorkCall {
    WorkCall::Waiting { text: Some(text.into()) }
}
fn done(text: &str) -> WorkCall {
    WorkCall::Done { text: Some(text.into()) }
}
fn failed(text: &str) -> WorkCall {
    WorkCall::Failed { text: Some(text.into()) }
}

impl Rig {
    /// `request` with the token of the session `id`, as its own shell sends it.
    async fn as_session(&self, id: &str, request: Request) -> Result<Payload, String> {
        let token = instance(&self.engine, id).await.token;
        assert!(token.is_some(), "{id} is up");
        self.send(token, request).await
    }

    async fn send(&self, token: Option<String>, request: Request) -> Result<Payload, String> {
        match self.engine.handle(Envelope { request, token }).await {
            Response::Ok { data } => Ok(data),
            Response::Error { message, .. } => Err(message),
        }
    }

    async fn say(&self, id: &str, call: WorkCall) -> Result<WorkAnswer, String> {
        match self.as_session(id, Request::Work(call.into())).await? {
            Payload::Work { work } => Ok(work),
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    /// Open work in `id`'s session, as its task's id.
    async fn open(&self, id: &str, title: &str) -> String {
        self.say(id, start(title, 40)).await.unwrap().task.expect("a task")
    }

    async fn owner(&self, request: Request) -> Result<Payload, String> {
        ask(&self.engine, request).await
    }

    async fn task(&self, id: &str) -> Task {
        self.engine.l4.store.get(id).await.unwrap().unwrap()
    }

    async fn run(&self, task: &str) -> Run {
        self.engine.l4.store.runs(task, 1).await.unwrap().remove(0)
    }

    async fn kinds(&self, task: &str) -> Vec<String> {
        self.engine.l4.store.entries(task, 100).await.unwrap().into_iter().map(|e| e.kind).collect()
    }

    /// What the harness of `id` was seen doing, `ago` before now.
    async fn seen(&self, id: &str, status: RuntimeStatus, at: DateTime<Utc>) {
        let (_, name, _) = SESSIONS.into_iter().find(|(s, ..)| *s == id).unwrap();
        let change = factory_core::occupancy::StatusChange { subject: id.into(), scope: "demo".into(), agent: name.into(), status, at };
        self.engine.l4.store.append_status(&change).await.unwrap();
    }

    /// The agent's row of the chart, as the page asks for it.
    async fn chart(&self, agent: &str) -> OccupancyRow {
        let Ok(Payload::Occupancy { occupancy }) = self.owner(Request::Occupancy { minutes: Some(60), from: None, to: None }).await else {
            panic!("no chart")
        };
        let rows = occupancy.scopes.into_iter().flat_map(|scope| scope.rows);
        rows.into_iter().find(|row| row.agent == agent).unwrap_or_else(|| panic!("no row for {agent}"))
    }

    /// The conversation is untouched: no session stopped or started, nothing typed, and the agent still there.
    async fn conversation_goes_on(&self, after: &str) {
        assert_eq!(self.stub.stopped_handles(), Vec::<String>::new(), "a session was closed after {after}");
        assert_eq!(self.stub.started_ids().len(), SESSIONS.len(), "a session was started after {after}");
        assert_eq!(self.stub.said(), Vec::<String>::new(), "something was typed after {after}");
        for (id, ..) in SESSIONS {
            let agent = instance(&self.engine, id).await;
            assert!(agent.state.is_live() && agent.session.is_some() && agent.token.is_some(), "{id} after {after}: {agent:?}");
        }
    }
}

#[tokio::test]
async fn an_agents_own_work_is_a_task_with_one_run_bound_to_its_session() {
    let rig = rig().await;
    let said = rig.say("demo/watcher", start("Sort the inbox rules", 40)).await.unwrap();
    let id = said.task.clone().unwrap();
    let (task, run) = (rig.task(&id).await, rig.run(&id).await);
    assert_eq!((task.title.as_str(), task.status, task.agent.as_str()), ("Sort the inbox rules", TaskStatus::Running, "watcher"));
    assert_eq!(task.direct.as_ref().unwrap().subject, "demo/watcher");
    assert_eq!((task.estimate_seconds, task.estimate_origin.as_ref().unwrap().from), (Some(2400), EstimateFrom::Given));
    assert!(!task.worktree, "no folder of its own");
    assert_eq!((run.trigger, run.status), (Trigger::Direct, RunStatus::Running));
    assert!(run.session.is_none() && run.worktree_path.is_none(), "no session of its own");
    assert_eq!(run.original_estimate.as_ref().unwrap().time.expected, 2400);

    // Waiting is visible on the task and keeps it running.
    rig.say("demo/watcher", progress("read the rules")).await.unwrap();
    rig.say("demo/watcher", waiting("Which of the two lists is the right one?")).await.unwrap();
    let task = rig.task(&id).await;
    assert_eq!(task.status, TaskStatus::Running);
    assert!(task.direct.as_ref().unwrap().waiting_since.is_some());
    // Going on ends the wait, and a second estimate is kept beside the first.
    let again = WorkCall::Progress { text: None, estimate_seconds: Some(3600) };
    rig.say("demo/watcher", again).await.unwrap();
    assert!(rig.task(&id).await.direct.unwrap().waiting_since.is_none());
    rig.say("demo/watcher", done("12 rules sorted")).await.unwrap();

    let (task, run) = (rig.task(&id).await, rig.run(&id).await);
    assert_eq!((task.status, task.result.as_deref()), (TaskStatus::Done, Some("12 rules sorted")));
    assert_eq!(run.status, RunStatus::Done);
    assert!(run.token.is_none());
    assert_eq!(run.original_estimate.as_ref().unwrap().time.expected, 2400, "the first one is measured");
    assert_eq!(run.agent_estimate.as_ref().unwrap().time.expected, 3600);
    let direct = run.direct.as_ref().unwrap();
    assert!(direct.worked_seconds.is_some() && direct.waits.len() == 1 && direct.waits[0].to.is_some());
    let kinds = rig.kinds(&id).await;
    for kind in ["running", "waiting", "working", "done"] {
        assert!(kinds.contains(&kind.to_string()), "{kind} in {kinds:?}");
    }
    rig.conversation_goes_on("done").await;

    // The next start says how the last ones turned out.
    let next = rig.say("demo/watcher", start("Another", 10)).await.unwrap();
    assert!(next.text.contains("open: Another"), "{}", next.text);
}

#[tokio::test]
async fn a_start_needs_an_estimate_and_a_session_has_one_task_at_a_time() {
    let rig = rig().await;
    let refused = rig.say("demo/watcher", WorkCall::Start { title: Some("No idea".into()), estimate_seconds: None }).await.unwrap_err();
    assert!(refused.contains("--estimate 40m") && refused.contains("working time"), "{refused}");
    assert!(rig.say("demo/watcher", WorkCall::Start { title: None, estimate_seconds: Some(60) }).await.is_err(), "and a title");
    for seconds in [u64::MAX, i64::MAX as u64] {
        let call = WorkCall::Start { title: Some("For ever".into()), estimate_seconds: Some(seconds) };
        assert!(rig.say("demo/watcher", call).await.unwrap_err().contains("at most a year"));
    }
    assert!(rig.engine.l4.store.list(&Default::default()).await.unwrap().is_empty(), "nothing was stored");

    rig.open("demo/watcher", "First").await;
    let refused = rig.say("demo/watcher", start("Second", 5)).await.unwrap_err();
    assert!(refused.contains("\"First\" is still open") && refused.contains("factory work done"), "{refused}");
    // The other session of the same agent has a task of its own.
    let other = rig.open("demo/watcher#2", "In the second session").await;
    assert_eq!(rig.run(&other).await.direct.unwrap().subject, "demo/watcher#2");
    rig.say("demo/watcher#2", done("ok")).await.unwrap();
    assert!(rig.say("demo/watcher", WorkCall::Status).await.unwrap().text.contains("First"), "only its own was closed");
    assert!(rig.say("demo/watcher#2", progress("more")).await.unwrap_err().contains("no open task"));
    // Work that is not tracked opens no task.
    assert!(rig.say("demo/silent", start("Secret", 5)).await.unwrap_err().contains("track_work: off"));
}

/// Nobody speaks for a session but itself: not the owner, not a task run of the same agent, and no field of the request.
#[tokio::test]
async fn only_the_session_itself_says_what_it_works_on() {
    let rig = rig().await;
    assert!(rig.owner(Request::Work(start("Mine", 5).into())).await.unwrap_err().contains("permanent agent"));
    let new = NewTask { title: "a run".into(), scope: Some("demo".into()), agent: Some("watcher".into()), ..Default::default() };
    let task = rig.engine.l4_service().create(new).await.unwrap();
    let run = NewRun {
        task_id: task.id.clone(),
        trigger: Trigger::Manual,
        agent: "watcher".into(),
        adapter: "pi".into(),
        runtime: "stub".into(),
        token: "a-runs-token".into(),
        queued_at: None,
        scheduled_for: None,
    };
    rig.engine.l4.store.create_run(&run).await.unwrap();
    assert!(rig.send(Some("a-runs-token".into()), Request::Work(start("Mine", 5).into())).await.is_err());
    // `by` is the daemon's to fill in, so one on the wire is not read.
    let wire = serde_json::json!({"op": "work", "params": {"say": "start", "title": "T", "estimate_seconds": 60, "by": "demo/watcher"}});
    let Request::Work(read) = serde_json::from_value::<Request>(wire).unwrap() else { panic!() };
    assert_eq!(read.by, None);
    assert!(rig.owner(Request::Work(read)).await.is_err());
}

#[tokio::test]
async fn no_way_to_end_it_touches_the_conversation() {
    let rig = rig().await;

    let id = rig.open("demo/watcher", "ends done").await;
    rig.say("demo/watcher", done("fine")).await.unwrap();
    assert_eq!(rig.task(&id).await.status, TaskStatus::Done);
    rig.conversation_goes_on("done").await;

    let id = rig.open("demo/watcher", "ends failed").await;
    rig.say("demo/watcher", failed("the page does not load")).await.unwrap();
    let (task, run) = (rig.task(&id).await, rig.run(&id).await);
    assert_eq!((run.status, run.fail_kind), (RunStatus::Failed, Some(FailKind::AgentFailed)));
    assert_eq!((task.status, task.error.as_deref()), (TaskStatus::Cancelled, Some("the page does not load")));
    assert!(task.failure.is_none(), "over, not an open item for somebody to look at");
    rig.conversation_goes_on("failed").await;

    // A person presses Cancel.
    let id = rig.open("demo/watcher", "is cancelled").await;
    rig.owner(Request::TaskCancel { id: id.clone(), reason: None, run: None }).await.unwrap();
    assert_eq!(rig.run(&id).await.fail_kind, Some(FailKind::CancelledByPerson));
    assert_eq!(rig.task(&id).await.status, TaskStatus::Cancelled);
    rig.conversation_goes_on("cancel").await;
    assert!(rig.say("demo/watcher", done("too late")).await.unwrap_err().contains("no open task"));
    assert_eq!(rig.task(&id).await.status, TaskStatus::Cancelled, "a late report changes nothing");

    let id = rig.open("demo/watcher", "is deleted").await;
    rig.owner(Request::TaskDelete { id: id.clone() }).await.unwrap();
    assert!(rig.engine.l4.store.get(&id).await.unwrap().is_none());
    rig.conversation_goes_on("delete").await;
    rig.open("demo/watcher", "and the session can go on").await;

    // The run-failing paths of the daemon, which are for sessions it opened.
    let run = rig.engine.l4_service().open_direct("demo/watcher").await.unwrap().unwrap();
    rig.engine.l4_service().fail_run(&run.id, FailKind::SessionGone, "gone").await;
    rig.engine.l4_service().close_session(&run).await;
    assert_eq!(rig.run(&run.task_id).await.status, RunStatus::Running);
    rig.conversation_goes_on("a failing daemon").await;
}

/// The scheduler with every patience at a second, and then a new daemon over the same database.
#[tokio::test]
async fn no_watchdog_and_no_restart_ends_it() {
    let (engine, stub, root) = recording_engine(SCOPE);
    start_all(&engine).await;
    for (id, ..) in SESSIONS {
        stub.set_status(id, RuntimeStatus::Idle);
    }
    {
        let mut factory = engine.shared.factory.write().unwrap();
        let daemon = &mut factory.config.daemon;
        (daemon.tick_seconds, daemon.ack_timeout_seconds, daemon.task_timeout_seconds) = (1, 1, 1);
        daemon.blocked_timeout_seconds = 1;
    }
    let rig = Rig { engine, stub, root };
    let working = rig.open("demo/watcher", "goes on").await;
    let waits = rig.open("demo/watcher#2", "waits").await;
    rig.say("demo/watcher#2", waiting("yes or no?")).await.unwrap();

    let (stop, stopped) = tokio::sync::watch::channel(false);
    let ticking = tokio::spawn(crate::scheduler::run(rig.engine.clone(), stopped));
    tokio::time::sleep(std::time::Duration::from_millis(3500)).await;
    stop.send(true).unwrap();
    ticking.await.unwrap();
    for id in [&working, &waits] {
        let (task, run) = (rig.task(id).await, rig.run(id).await);
        assert_eq!((task.status, run.status, run.timeout_warned_at), (TaskStatus::Running, RunStatus::Running, None), "{}", task.title);
    }
    rig.conversation_goes_on("three ticks past every limit").await;

    // A harness that says a turn ended says nothing about the task either.
    rig.say("demo/watcher", WorkCall::Turn { event: TurnEvent::Stop }).await.unwrap();
    assert_eq!(rig.task(&working).await.status, TaskStatus::Running);
}

#[tokio::test]
async fn it_survives_a_restart_of_the_daemon_and_of_the_agent() {
    let root = std::env::temp_dir().join(format!("factory-direct-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let (stub, store) = (Arc::new(StubRuntime::new()), Arc::new(SqliteStore::in_memory().unwrap()));
    let before = recording_engine_over(SCOPE, &root, stub.clone(), store.clone());
    start_all(&before).await;
    for (id, ..) in SESSIONS {
        stub.set_status(id, RuntimeStatus::Idle);
    }
    let first = Rig { engine: before, stub: stub.clone(), root: root.clone() };
    let id = first.open("demo/watcher", "outlives the daemon").await;
    first.engine.l4_service().close_liveness().await;

    let engine = recording_engine_over(SCOPE, &root, stub.clone(), store);
    engine.l3_service().reconcile_agents().await;
    engine.l4_service().settle_direct_orphans().await;
    engine.l4_service().tend_direct_work(Utc::now() + Duration::minutes(1)).await;
    let rig = Rig { engine, stub, root };
    assert_eq!(rig.run(&id).await.status, RunStatus::Running);
    rig.conversation_goes_on("a restart of the daemon").await;

    // The agent comes up again under the same name, with a new token: still its task.
    let asker = crate::l3_service::Asker { by: "the owner".into(), source: "owner" };
    rig.engine.l3_service().restart_asked("demo/watcher", true, &asker).await.unwrap();
    assert_eq!(rig.run(&id).await.status, RunStatus::Running);
    rig.say("demo/watcher", done("finished after all")).await.unwrap();
    assert_eq!(rig.task(&id).await.status, TaskStatus::Done);

    // An end that reached the run and not the task yet: the task gets what was reported, not a cancel.
    let under_way = TaskPatch { status: Some(TaskStatus::Running), ..Default::default() };
    let half = rig.open("demo/watcher", "half written").await;
    rig.say("demo/watcher", done("x")).await.unwrap();
    rig.engine.l4.store.update(&half, &under_way).await.unwrap();
    rig.engine.l4_service().settle_direct_orphans().await;
    let task = rig.task(&half).await;
    assert_eq!((task.status, task.result.as_deref()), (TaskStatus::Done, Some("x")));

    // A start that never got as far as a run is closed: nobody else would.
    let new = NewTask { title: "never begun".into(), scope: Some("demo".into()), estimate_seconds: Some(60), ..Default::default() };
    let mark = factory_core::direct::DirectMark::working("demo/watcher");
    let begun = rig.engine.l4_service().create_direct(new, mark).await.unwrap();
    assert_eq!(rig.task(&begun.id).await.status, TaskStatus::Running);
    rig.engine.l4_service().settle_direct_orphans().await;
    assert_eq!(rig.task(&begun.id).await.status, TaskStatus::Cancelled);
}

/// After a day in which nobody worked on it, it is closed without a result -- at the moment it was last worked on, and
/// never while it waits for an answer.
#[tokio::test]
async fn work_nobody_closes_is_closed_after_a_day_without_any() {
    let rig = rig().await;
    let left = rig.open("demo/watcher", "left behind").await;
    let waits = rig.open("demo/watcher#2", "waits").await;
    rig.say("demo/watcher#2", waiting("yes or no?")).await.unwrap();
    let now = Utc::now();
    rig.seen("demo/watcher", RuntimeStatus::Working, now).await;
    rig.seen("demo/watcher", RuntimeStatus::Idle, now + Duration::minutes(7)).await;

    rig.engine.l4_service().tend_direct_work(now + Duration::hours(CLOSE_AFTER_HOURS - 1)).await;
    assert_eq!(rig.run(&left).await.status, RunStatus::Running);
    rig.engine.l4_service().tend_direct_work(now + Duration::hours(CLOSE_AFTER_HOURS + 1)).await;
    let (task, run) = (rig.task(&left).await, rig.run(&left).await);
    assert_eq!((run.status, run.fail_kind), (RunStatus::Cancelled, Some(FailKind::NoResultReported)));
    assert_eq!((task.status, task.result), (TaskStatus::Cancelled, None), "no result is guessed");
    let worked = run.ended_at.unwrap() - now;
    assert!((6..=8).contains(&worked.num_minutes()), "it ended when it was last worked on: {worked}");
    assert_eq!(rig.run(&waits).await.status, RunStatus::Running, "a question may take a weekend");
    rig.conversation_goes_on("a day").await;
}

/// A question nobody is left to answer: its agent was stopped or taken out. Its session may come back, so not at once.
#[tokio::test]
async fn a_question_whose_session_is_gone_for_a_day_is_closed() {
    let rig = rig().await;
    let now = Utc::now();
    let mut asked = Vec::new();
    for id in ["demo/watcher", "demo/watcher#2"] {
        asked.push(rig.open(id, "asks").await);
        rig.say(id, waiting("yes or no?")).await.unwrap();
        // The record alone is not enough: a daemon on its way out writes the same.
        rig.seen(id, RuntimeStatus::Gone, now + Duration::minutes(1)).await;
    }
    rig.owner(Request::AgentStop { id: "demo/watcher#2".into() }).await.unwrap();
    let status = |task: String| { let rig = &rig; async move { rig.run(&task).await.status } };
    rig.engine.l4_service().tend_direct_work(now + Duration::hours(CLOSE_AFTER_HOURS - 1)).await;
    assert_eq!(status(asked[1].clone()).await, RunStatus::Running);
    rig.engine.l4_service().tend_direct_work(now + Duration::hours(CLOSE_AFTER_HOURS + 1)).await;
    assert_eq!(status(asked[1].clone()).await, RunStatus::Cancelled);
    assert_eq!(status(asked[0].clone()).await, RunStatus::Running, "its session is up");
}

/// The answer to a question arrives in the conversation, where the daemon only sees that work goes on.
#[tokio::test]
async fn a_wait_ends_when_the_agent_works_again() {
    let rig = rig().await;
    let task = &rig;
    let waits = |id: String| async move { task.task(&id).await.direct.unwrap().waiting_since.is_some() };

    // With a hook: the person typed something.
    let id = rig.open("demo/watcher", "asks").await;
    rig.say("demo/watcher", waiting("yes or no?")).await.unwrap();
    rig.say("demo/watcher", WorkCall::Turn { event: TurnEvent::Stop }).await.unwrap();
    assert!(waits(id.clone()).await, "the end of the turn that asked is no answer");
    rig.say("demo/watcher", WorkCall::Turn { event: TurnEvent::Prompt }).await.unwrap();
    assert!(!waits(id).await);

    // Without one: a new stretch of work after a quiet moment.
    let id = rig.open("demo/watcher#2", "asks too").await;
    let now = Utc::now();
    rig.seen("demo/watcher#2", RuntimeStatus::Working, now - Duration::minutes(1)).await;
    rig.say("demo/watcher#2", waiting("yes or no?")).await.unwrap();
    rig.engine.l4_service().tend_direct_work(now + Duration::seconds(1)).await;
    assert!(waits(id.clone()).await, "the stretch in which it asked is no answer");
    rig.seen("demo/watcher#2", RuntimeStatus::Idle, now + Duration::seconds(5)).await;
    rig.engine.l4_service().tend_direct_work(now + Duration::seconds(6)).await;
    rig.seen("demo/watcher#2", RuntimeStatus::Working, now + Duration::minutes(10)).await;
    rig.engine.l4_service().tend_direct_work(now + Duration::minutes(10) + Duration::seconds(5)).await;
    assert!(!waits(id.clone()).await);
    let direct = rig.run(&id).await.direct.unwrap();
    let waited = direct.waits[0].to.unwrap() - direct.waits[0].from;
    assert!((9..=10).contains(&waited.num_minutes()), "until it was seen working again: {waited}");
}

/// Without hooks, as above, with an answer that came faster than the daemon looks, and once more across a restart: all it
/// has is the record.
#[tokio::test]
async fn a_quick_answer_ends_a_wait_as_well() {
    let rig = rig().await;
    let (id, now) = (rig.open("demo/watcher", "asks").await, Utc::now());
    rig.seen("demo/watcher", RuntimeStatus::Working, now - Duration::minutes(1)).await;
    rig.say("demo/watcher", waiting("yes or no?")).await.unwrap();
    for (status, seconds) in [(RuntimeStatus::Idle, 4), (RuntimeStatus::Gone, 8), (RuntimeStatus::Working, 12)] {
        rig.seen("demo/watcher", status, now + Duration::seconds(seconds)).await;
    }
    rig.engine.l4_service().tend_direct_work(now + Duration::seconds(20)).await;
    assert!(rig.task(&id).await.direct.unwrap().waiting_since.is_some(), "it may be the turn that asked");
    rig.engine.l4_service().tend_direct_work(now + Duration::seconds(140)).await;
    let waits = rig.run(&id).await.direct.unwrap().waits;
    assert!((waits[0].to.expect("answered") - now).num_seconds() <= 12, "{waits:?}");
}

/// The harness says which tool was used right after `factory work waiting` ran in it. In the first turn after a restart
/// nothing else is known of the turn yet.
#[tokio::test]
async fn the_hook_of_its_own_call_does_not_answer_a_question() {
    let rig = rig().await;
    let id = rig.open("demo/watcher", "asks").await;
    rig.engine.l4.direct.forget_turns();
    rig.say("demo/watcher", waiting("yes or no?")).await.unwrap();
    for event in [TurnEvent::Tool, TurnEvent::Stop] {
        rig.say("demo/watcher", WorkCall::Turn { event }).await.unwrap();
        assert!(rig.task(&id).await.direct.unwrap().waiting_since.is_some(), "{event:?}");
    }
    // The next turn, which nobody typed for, goes on with the work.
    rig.say("demo/watcher", WorkCall::Turn { event: TurnEvent::Tool }).await.unwrap();
    assert!(rig.task(&id).await.direct.unwrap().waiting_since.is_none());
}

/// Once in a turn, after two minutes, and only where there is something to open.
#[tokio::test]
async fn an_agent_that_opens_nothing_is_reminded_once_in_a_turn() {
    let rig = rig().await;
    let l4 = rig.engine.l4_service();
    let turn = |id: &'static str, event, seconds: i64| {
        let rig = &rig;
        async move {
            let agent = instance(&rig.engine, id).await;
            let tracking = rig.engine.l4_service().tracking_of("demo", &agent.name);
            let at = Utc::now() + Duration::seconds(seconds);
            rig.engine.l4_service().turn(&agent, tracking, event, at).await.remind
        }
    };
    use TurnEvent::{Prompt, Stop, Tool};
    assert_eq!(turn("demo/watcher", Prompt, 0).await, None);
    assert_eq!(turn("demo/watcher", Tool, 60).await, None, "a quick answer needs no task");
    let said = turn("demo/watcher", Tool, 130).await.expect("reminded");
    assert!(said.contains("work start") && said.contains("--estimate"), "{said}");
    assert_eq!(turn("demo/watcher", Tool, 600).await, None, "once in a turn");
    assert_eq!(turn("demo/watcher", Stop, 610).await, None);
    // A turn nobody typed for counts from its first tool call.
    assert_eq!(turn("demo/watcher", Tool, 700).await, None);
    assert!(turn("demo/watcher", Tool, 830).await.is_some());

    // A turn that had a task for most of its time has worked without one only since.
    turn("demo/watcher", Prompt, -600).await;
    rig.open("demo/watcher", "quickly done").await;
    rig.say("demo/watcher", done("x")).await.unwrap();
    assert_eq!(turn("demo/watcher", Tool, 30).await, None, "it has just closed its task");
    assert!(turn("demo/watcher", Tool, 130).await.is_some());

    // Not with an open task, and not where nothing is tracked. With times only, the times still need one.
    rig.open("demo/watcher#2", "open").await;
    for id in ["demo/watcher#2", "demo/silent", "demo/private"] {
        turn(id, Prompt, 0).await;
        assert_eq!(turn(id, Tool, 200).await.is_some(), id == "demo/private", "{id}");
    }
    assert!(l4.open_direct("demo/watcher").await.unwrap().is_none(), "and nothing is invented");
}

#[tokio::test]
async fn it_takes_no_slot_and_raises_nothing_for_the_owner() {
    let rig = rig().await;
    rig.engine.shared.factory.write().unwrap().config.daemon.orchestrator = Some(factory_core::config::OrchestratorConfig {
        enabled: true,
        agent: "script".into(),
        policy: None,
        max_decisions_per_task: 3,
        exclude: Vec::new(),
    });
    let in_use = || async { rig.engine.l4_service().capacity_for("demo", "watcher", Some(3)).await.unwrap().in_use };
    let before = in_use().await;
    let id = rig.open("demo/watcher", "asks").await;
    assert_eq!(in_use().await, before, "the session is the agent's one slot");

    rig.say("demo/watcher", waiting("yes or no?")).await.unwrap();
    let run = rig.run(&id).await;
    assert_eq!(rig.engine.l4_service().on_blocked(&run.id).await, None, "nobody is asked to decide it");
    for (title, last) in [("asks", None), ("fails", Some(failed("no access"))), ("is left", None)] {
        if title == "fails" {
            rig.say("demo/watcher", failed("no access")).await.unwrap();
            rig.open("demo/watcher", title).await;
        }
        if let Some(call) = last {
            rig.say("demo/watcher", call).await.unwrap();
            rig.open("demo/watcher", "is left").await;
        }
        let gathered = rig.engine.owner_items(false, Utc::now() + Duration::hours(3)).await;
        let about: Vec<_> = gathered.items.iter().filter(|i| format!("{i:?}").contains("watcher") || i.title.contains(title)).collect();
        assert!(about.is_empty(), "after {title}: {about:?}");
    }
    rig.engine.l4_service().tend_direct_work(Utc::now() + Duration::hours(CLOSE_AFTER_HOURS + 1)).await;
    let gathered = rig.engine.owner_items(false, Utc::now() + Duration::hours(30)).await;
    assert!(!gathered.items.iter().any(|i| format!("{i:?}").contains("is left")), "{:?}", gathered.items);
    let tasks = rig.engine.l4.store.list(&Default::default()).await.unwrap();
    assert!(tasks.iter().all(|t| t.direct.is_some()), "no decision task was made: {tasks:?}");
}

/// Nothing starts it again, hands it to another session or puts words into it.
#[tokio::test]
async fn what_would_run_it_is_refused() {
    let rig = rig().await;
    let id = rig.open("demo/watcher", "direct").await;
    let schedule = || Schedule::Cron(CronSchedule { expr: "0 9 * * *".into(), timezone: None });
    // Even with the run's own token, which nobody is given.
    let token = rig.run(&id).await.token;
    let report = || TaskReport {
        estimate_seconds: None,
        artifacts: Vec::new(),
        status: Some(RunStatus::Done),
        message: None,
        result: Some("x".into()),
        send_to: None,
        error: None,
        choice: None,
        token: token.clone(),
    };
    let edit = |patch: TaskPatch| Request::TaskUpdate { id: id.clone(), patch, reason: None };
    let answer = Request::TaskAnswer { id: id.clone(), text: "yes".into(), picked: Vec::new(), asked: None, reason: None, always: false };
    for request in [
        Request::TaskRun { id: id.clone(), reason: None, continue_run: false, override_wait: false },
        edit(TaskPatch { schedule: Some(schedule()), ..Default::default() }),
        edit(TaskPatch { agent: Some("script".into()), ..Default::default() }),
        edit(TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }),
        answer,
        Request::TaskReport { id: id.clone(), report: report() },
    ] {
        let name = format!("{request:?}").chars().take(40).collect::<String>();
        let refused = rig.owner(request).await.unwrap_err();
        assert!(refused.contains("direct work of demo/watcher"), "{name}: {refused}");
    }
    // The mark that says whose it is cannot be taken off or put on.
    rig.owner(edit(TaskPatch { title: Some("a better name".into()), ..Default::default() })).await.unwrap();
    let task = rig.task(&id).await;
    assert!(task.title == "a better name" && task.direct.is_some());

    // Its name is what the work is kept under.
    let file = config_file(&rig.root);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let declared: String = SCOPE.lines().filter(|line| !line.starts_with("path:")).map(|line| format!("  {line}\n")).collect();
    std::fs::write(file, format!("version: 1\nscope:\n{declared}")).unwrap();
    let rename = Request::AgentRename { scope: "demo".into(), from: "watcher".into(), to: "guard".into() };
    let refused = rig.owner(rename).await.unwrap_err();
    assert!(refused.contains("in flight"), "{refused}");

    rig.say("demo/watcher", done("ok")).await.unwrap();
    let again = Request::TaskReopen { id: id.clone(), reason: None };
    assert!(rig.owner(again).await.unwrap_err().contains("direct work"));
    assert!(rig.engine.l4_service().dispatch(&id, Trigger::Manual, crate::engine::Due::now(), None).await.is_err(), "the last line");
    rig.conversation_goes_on("everything refused").await;
}

#[tokio::test]
async fn a_task_it_creates_meanwhile_points_back_to_it() {
    let rig = rig().await;
    let create = |title: &str| {
        Request::TaskCreate(NewTask {
            title: title.into(),
            scope: Some("demo".into()),
            agent: Some("script".into()),
            estimate_seconds: Some(60),
            ..Default::default()
        })
    };
    let made = |payload| match payload {
        Payload::Task { task } => task,
        other => panic!("{other:?}"),
    };
    let id = rig.open("demo/watcher", "plans the week").await;
    let task: Task = made(rig.as_session("demo/watcher", create("for somebody else")).await.unwrap());
    assert_eq!(task.created_from.as_deref(), Some(id.as_str()));
    assert!(task.direct.is_none() && task.status == TaskStatus::Pending, "an ordinary task");
    rig.say("demo/watcher", done("planned")).await.unwrap();
    let later: Task = made(rig.as_session("demo/watcher", create("later")).await.unwrap());
    assert_eq!(later.created_from, None);
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// With `track_work: times`, every word the agent sends is gone before anything is kept: looked for in the database's
/// own files, in every read a page or a program makes, in the events and in the log.
#[tokio::test]
async fn with_times_only_no_word_is_kept_anywhere() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || writer.clone()).finish();
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _here = tracing::subscriber::set_default(subscriber);

    let root = std::env::temp_dir().join(format!("factory-direct-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let db = root.join("words.sqlite");
    let stub = Arc::new(StubRuntime::new());
    let engine = recording_engine_over(SCOPE, &root, stub.clone(), Arc::new(SqliteStore::open(&db).unwrap()));
    start_all(&engine).await;
    let mut events = engine.shared.bus.subscribe();
    let rig = Rig { engine, stub, root: root.clone() };
    let (private, mut seen) = ("demo/private", String::new());

    let id = rig.open(private, "MARKERTITLE").await;
    // What was agreed when it was opened holds: a looser setting later lets nothing through for it.
    rig.engine.shared.factory.write().unwrap().config.scopes[0].agents[1].track_work = Some(TrackWork::Full);
    for call in [progress("MARKERPROGRESS"), waiting("MARKERQUESTION"), progress("MARKERAGAIN"), done("MARKERRESULT")] {
        seen += &format!("{:?}", rig.say(private, call).await.unwrap());
    }
    rig.engine.shared.factory.write().unwrap().config.scopes[0].agents[1].track_work = Some(TrackWork::Times);
    let second = rig.open(private, "MARKERSECOND").await;
    // The agent, a person and a refusal.
    seen += &rig.say(private, start("MARKERREFUSED", 5)).await.unwrap_err();
    let edit = TaskPatch { title: Some("MARKEREDIT".into()), ..Default::default() };
    seen += &rig.owner(Request::TaskUpdate { id: second.clone(), patch: edit, reason: None }).await.unwrap_err();
    seen += &format!("{:?}", rig.say(private, failed("MARKERERROR")).await.unwrap());
    seen += &rig.say(private, done("MARKERLATE")).await.unwrap_err();
    seen += &rig.owner(Request::Work(start("MARKEROWNER", 5).into())).await.unwrap_err();

    let run = rig.run(&id).await;
    assert_eq!(rig.task(&id).await.title, NEUTRAL_TITLE);
    assert_eq!(run.result.as_deref(), Some(NEUTRAL_RESULT));
    assert!(run.direct.as_ref().unwrap().waits.len() == 1, "the times are all there");
    for request in [
        Request::TaskGet { id: id.clone() },
        Request::TaskList(Default::default()),
        Request::TaskEntries { id: id.clone(), limit: None, task_only: false },
        Request::TaskOutput { id: id.clone(), lines: None },
        Request::RunGet { id: run.id.clone() },
        Request::RunEntries { id: run.id.clone(), limit: None },
        Request::Work(WorkCall::Status.into()),
    ] {
        seen += &match rig.owner(request).await {
            Ok(payload) => serde_json::to_string(&payload).unwrap(),
            Err(said) => said,
        };
    }
    seen += &serde_json::to_string(&rig.engine.occupancy(Some(60), None, None).await.unwrap()).unwrap();
    let mut heard = 0;
    while let Ok(event) = events.try_recv() {
        seen += &serde_json::to_string(&event).unwrap();
        heard += 1;
    }
    assert!(heard > 8, "the events were listened to: {heard}");
    assert!(seen.contains(NEUTRAL_TITLE) && !seen.contains("MARKER"), "{seen}");
    for entry in std::fs::read_dir(&root).unwrap().flatten() {
        if entry.file_name().to_string_lossy().starts_with("words.sqlite") {
            let bytes = std::fs::read(entry.path()).unwrap();
            assert!(!bytes.windows(6).any(|w| w == b"MARKER"), "in {:?}", entry.file_name());
        }
    }
    let log = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(!log.contains("MARKER"), "{log}");

    // The same words do arrive where the whole of it is kept, so the search above can find them.
    let open = rig.open("demo/watcher", "MARKERTITLE").await;
    assert_eq!(rig.task(&open).await.title, "MARKERTITLE");
}

/// Each step of a task of its own is on the chart, in the lane of the session it happened in.
#[tokio::test]
async fn the_chart_follows_it_step_by_step_in_its_sessions_lane() {
    let rig = rig().await;
    let lane = |row: &OccupancyRow, subject: &str| -> OccupancySession {
        row.sessions.iter().find(|s| s.subject == subject).unwrap_or_else(|| panic!("no lane for {subject}: {row:?}")).clone()
    };
    let (first, second) = ("demo/watcher", "demo/watcher#2");
    rig.seen(first, RuntimeStatus::Working, Utc::now() - Duration::minutes(10)).await;
    let before = lane(&rig.chart("watcher").await, first);
    assert_eq!((before.doing, before.blocks.len(), before.untracked.len()), (Some(Doing::Working), 0, 1));
    assert!(before.untracked[0].to.is_none(), "work without a task, and it goes on");

    let id = rig.open(first, "Sort the post").await;
    let row = rig.chart("watcher").await;
    let now = lane(&row, first);
    let bar = &now.blocks[0];
    assert_eq!((bar.title.as_str(), bar.status.as_str(), bar.trigger.as_str()), ("Sort the post", "running", "direct"));
    assert_eq!((bar.task_id.as_str(), bar.estimate_seconds, bar.to), (id.as_str(), Some(2400), None));
    let left = bar.expected_end.unwrap() - Utc::now();
    assert!((39..=40).contains(&left.num_minutes()), "{left}");
    assert!(now.untracked[0].to.is_some(), "from here on it is the task's");
    assert!(row.blocks.is_empty() && row.busy_seconds == 0 && row.live == 0, "it is no run beside the conversation");
    assert_eq!(row.slots.as_ref().unwrap().in_use, 2, "the two sessions, and nothing for the task");

    rig.say(first, waiting("Which pile?")).await.unwrap();
    let now = lane(&rig.chart("watcher").await, first);
    assert_eq!((now.doing, now.blocks[0].segments[0].status.as_str(), now.blocks[0].segments[0].to), (Some(Doing::Waiting), "waiting", None));

    // The other session of the same agent has its own.
    rig.open(second, "Write the list").await;
    let row = rig.chart("watcher").await;
    assert_eq!(lane(&row, second).blocks.iter().map(|b| b.title.as_str()).collect::<Vec<_>>(), ["Write the list"]);
    assert_eq!(lane(&row, first).blocks.len(), 1);

    rig.say(first, progress("the left one")).await.unwrap();
    let now = lane(&rig.chart("watcher").await, first);
    assert_eq!((now.doing, now.blocks[0].segments[0].to.is_some()), (Some(Doing::Working), true));

    rig.say(first, done("Three letters are left.")).await.unwrap();
    let row = rig.chart("watcher").await;
    let bar = lane(&row, first).blocks.remove(0);
    assert_eq!((bar.status.as_str(), bar.result.as_deref()), ("done", Some("Three letters are left.")));
    assert!(bar.to.is_some() && bar.worked_seconds.is_some() && bar.expected_end.is_none());
    assert_eq!(row.track, Some(Tracking::Full));
    assert!(row.working_seconds >= 600 && row.tracked_seconds < 60, "ten minutes before it had no task: {row:?}");
}

/// What may not be kept is not on the chart either, and an agent nobody tracks is not held to having tasks.
/// An agent taken out of the configuration with a task open: the row it is left with measures that task as before.
#[tokio::test]
async fn an_agent_nobody_declares_any_more_has_not_worked_all_the_time() {
    let rig = rig().await;
    rig.seen("demo/watcher", RuntimeStatus::Idle, Utc::now() - Duration::minutes(10)).await;
    rig.open("demo/watcher", "Sort the post").await;
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert_eq!(rig.chart("watcher").await.sessions[0].blocks[0].worked_seconds, Some(0));
    for scope in &mut rig.engine.shared.factory.write().unwrap().config.scopes {
        scope.agents.retain(|agent| agent.name() != "watcher");
    }
    let row = rig.chart("watcher").await;
    assert_eq!((row.state.as_str(), row.blocks.len(), row.blocks[0].worked_seconds), ("undeclared", 1, Some(0)));
}

#[tokio::test]
async fn the_chart_says_no_more_of_it_than_is_kept() {
    let rig = rig().await;
    rig.seen("demo/silent", RuntimeStatus::Working, Utc::now() - Duration::minutes(10)).await;
    let silent = rig.chart("silent").await;
    assert_eq!((silent.track, silent.working_seconds), (Some(Tracking::Off), 0));
    assert!(silent.sessions[0].untracked.is_empty() && silent.sessions[0].blocks.is_empty(), "{silent:?}");
    assert_eq!(silent.sessions[0].doing, Some(Doing::Working), "that it is busy is known anyway");

    rig.open("demo/private", "Answer the notary").await;
    rig.say("demo/private", done("He agreed.")).await.unwrap();
    let private = rig.chart("private").await;
    let bar = &private.sessions[0].blocks[0];
    assert_eq!((private.track, bar.title.as_str(), bar.result.as_deref()), (Some(Tracking::Times), NEUTRAL_TITLE, None));
}

/// The figures have it on its own, and in none of the others.
#[tokio::test]
async fn it_has_figures_of_its_own_and_is_in_no_other() {
    let rig = rig().await;
    let figures = |scope: Option<&str>| {
        let (engine, scope) = (rig.engine.clone(), scope.map(String::from));
        async move {
            let report = ask(&engine, Request::Operations { scope, window: Default::default(), detail: false }).await;
            let Ok(Payload::Operations { report }) = report else { panic!("{report:?}") };
            report
        }
    };
    let metric = |id: &'static str| {
        let engine = rig.engine.clone();
        async move {
            let ids = vec![factory_core::metrics::MetricId::new(id).unwrap()];
            let Ok(Payload::Metrics { values, .. }) = ask(&engine, Request::Metrics { ids, scope: None, window: None }).await else { panic!("{id}") };
            values[0].clone()
        }
    };
    assert!(figures(None).await.direct.is_empty());
    let none = metric("tracked_work_share").await;
    assert!(none.value.is_none() && none.reason.as_deref().unwrap().contains("was seen working"), "{none:?}");

    let ago = |minutes| Utc::now() - Duration::minutes(minutes);
    rig.seen("demo/watcher", RuntimeStatus::Working, ago(30)).await;
    rig.seen("demo/watcher", RuntimeStatus::Idle, ago(20)).await;
    // Nobody's lapse: its work is not to have tasks.
    rig.seen("demo/silent", RuntimeStatus::Working, ago(30)).await;
    rig.open("demo/watcher", "Sort the post").await;
    rig.say("demo/watcher", done("Sorted.")).await.unwrap();
    rig.open("demo/watcher#2", "Write the list").await;
    rig.say("demo/watcher#2", waiting("Which one?")).await.unwrap();

    let report = figures(Some("demo")).await;
    let direct = &report.direct;
    assert_eq!((direct.open, direct.waiting, direct.done, direct.failed), (1, 1, 1, 0));
    assert_eq!((direct.estimated, direct.within_estimate), (1, 0), "done in no time, against forty minutes");
    assert!((590..=610).contains(&direct.untracked_seconds), "{direct:?}");
    assert_eq!(report.health.current.finished, 0, "no run finished");
    assert!(report.aging.items.is_empty() && report.flow.iter().all(|flow| flow.sessions_in_use == 0), "{report:?}");

    assert_eq!(metric("estimate_accuracy.direct").await.value, Some(0.0));
    assert!(metric("tracked_work_share").await.value.is_some_and(|share| share < 0.1));
    for id in ["estimate_accuracy", "throughput_week", "agent_hours", "tokens_per_run"] {
        assert!(metric(id).await.value.unwrap_or(0.0) == 0.0, "{id} has it in it");
    }
}

/// A budget (#471) holds new runs and stops one that costs too much. Work in an agent's own conversation is neither: it
/// counts, and nothing ends or refuses it.
#[tokio::test]
async fn a_budget_counts_it_and_neither_holds_nor_stops_it() {
    use factory_core::run::RunPatch;
    use factory_core::usage::{RunUsage, UsageState};
    use factory_kernel::{CostReport, Provide, SpendPrice, SpendQuery};

    let rig = rig().await;
    let limits = rig.root.join(".factory/budgets/limits.yaml");
    std::fs::create_dir_all(limits.parent().unwrap()).unwrap();
    std::fs::write(limits, "version: 1\nscopes: {scope-id: {monthly_usd: 10, on_exceeded: hold, run_usd: 1}}\n").unwrap();

    let own = rig.open("demo/watcher", "costs a lot").await;
    let mut usage = RunUsage::unknown("replaced below", 0);
    (usage.state, usage.reason, usage.cost_usd) = (UsageState::Known, None, Some(50.0));
    let patch = RunPatch { usage: Some(usage), ..Default::default() };
    rig.engine.l4.store.update_run(&rig.run(&own).await.id, &patch).await.unwrap();

    let l4 = rig.engine.l4_service();
    l4.check_run_costs().await;
    l4.check_run_cost(&rig.run(&own).await).await;
    let run = rig.run(&own).await;
    assert_eq!((run.status, run.fail_kind, run.cost_warned_at), (RunStatus::Running, None, None));

    // The budget is used up by it: a dispatched task waits, and the next conversation does not.
    let new = NewTask { title: "dispatched".into(), scope: Some("demo".into()), agent: Some("script".into()), instructions: "true".into(), estimate_seconds: Some(60), ..Default::default() };
    let task = match rig.owner(Request::TaskCreate(new)).await.unwrap() {
        Payload::Task { task } => task,
        other => panic!("unexpected answer: {other:?}"),
    };
    l4.start_run(&task.id, Trigger::Manual).await;
    assert!(rig.task(&task.id).await.slot_wait.is_some_and(|wait| wait.budget.is_some()), "the budget holds dispatched work");
    rig.open("demo/watcher#2", "starts all the same").await;
    rig.conversation_goes_on("a budget was used up").await;

    // At list price it has its cost; at the plan's price nobody knows it, and it is not free.
    for (counts, usd, unknown) in [(SpendPrice::ApiPrice, 50.0, 0), (SpendPrice::PlanPrice, 0.0, 1)] {
        let query = SpendQuery { counts, ..Default::default() };
        let costs = crate::costs::measurement_provider(&rig.engine.l4, &rig.engine.factory_snapshot());
        let total = Provide::<CostReport>::get(&costs, &query).await.unwrap().total;
        assert_eq!((total.cost_usd, total.direct.cost_unknown, total.runs), (usd, unknown, 0), "{counts:?}");
    }
}
