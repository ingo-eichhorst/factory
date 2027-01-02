//! No task without an estimate (#476): every way a task comes to be, and what happens to its estimate afterwards.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use factory_core::adapter::store::task_from_new;
use factory_core::protocol::{Payload, Request};
use factory_core::run::{NewRun, Run, RunPatch, RunStatus, Trigger};
use factory_core::task::{
    Estimate, EstimateFrom, NewTask, Schedule, Task, TaskPatch, TaskReport, TaskStatus, WorkflowOrigin,
};

use crate::agents::tests::{ask, recording_engine};
use crate::engine::Engine;
use crate::level_ownership_tests::{is_test_file, production_code};

fn engine() -> Arc<Engine> {
    recording_engine(
        "id: scope-id\nname: demo\npath: .\nruntime: stub\nagents:\n  - name: thinker\n    harness: pi\n  - name: script\n    harness: shell\n",
    )
    .0
}

fn new(title: &str) -> NewTask {
    NewTask { title: title.into(), scope: Some("demo".into()), agent: Some("thinker".into()), ..Default::default() }
}

fn from(task: &Task) -> EstimateFrom {
    assert!(task.effective_estimate().is_some(), "{} has no estimate", task.title);
    task.estimate_origin.as_ref().unwrap_or_else(|| panic!("{} does not say where its estimate came from", task.title)).from
}

/// A task as an older daemon stored it: with no estimate at all.
async fn stored(engine: &Engine, title: &str, change: impl FnOnce(&mut Task)) -> Task {
    let mut task = task_from_new(new(title), "demo".into(), "thinker".into(), "stub".into());
    change(&mut task);
    engine.l4.store.create(&task).await.unwrap()
}

async fn run_of(engine: &Engine, task: &Task, adapter: &str) -> Run {
    engine
        .l4
        .store
        .create_run(&NewRun {
            task_id: task.id.clone(),
            trigger: Trigger::Manual,
            agent: task.agent.clone(),
            adapter: adapter.into(),
            runtime: "stub".into(),
            token: format!("token-{}", task.id),
            queued_at: None,
            scheduled_for: None,
        })
        .await
        .unwrap()
}

async fn finished_run(engine: &Engine, task: &Task, seconds: i64) -> Run {
    let run = run_of(engine, task, "pi").await;
    let patch = RunPatch {
        status: Some(RunStatus::Done),
        ended_at: Some(run.started_at + chrono::Duration::seconds(seconds)),
        ..Default::default()
    };
    engine.l4.store.update_run(&run.id, &patch).await.unwrap()
}

async fn task(engine: &Engine, id: &str) -> Task {
    engine.l4.store.get(id).await.unwrap().unwrap()
}

#[tokio::test]
async fn a_task_somebody_asks_for_is_refused_without_an_estimate_and_the_answer_proposes_one() {
    let engine = engine();
    let refused = ask(&engine, Request::TaskCreate(new("no estimate"))).await.unwrap_err();
    assert!(refused.contains("--estimate") && refused.contains("estimate_seconds"), "names the option: {refused}");
    assert!(refused.contains("The table says 45 min to 2 h") && refused.contains("--estimate 83m"), "and a value: {refused}");
    let auto = NewTask { estimate_auto: true, ..new("auto without history") };
    assert!(ask(&engine, Request::TaskCreate(auto)).await.unwrap_err().contains("no finished task like this"));
    assert!(engine.l4.store.list(&Default::default()).await.unwrap().is_empty(), "nothing was stored");

    // Five finished tasks like it are enough for a proposal.
    for i in 0..5 {
        let done = stored(&engine, &format!("done {i}"), |_| {}).await;
        finished_run(&engine, &done, 1).await;
        let over = TaskPatch { status: Some(TaskStatus::Done), ..Default::default() };
        engine.l4.store.update(&done.id, &over).await.unwrap();
    }
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    let refused = ask(&engine, Request::TaskCreate(new("no estimate"))).await.unwrap_err();
    assert!(refused.contains("from 5 tasks") && refused.contains("--estimate 1s") && refused.contains("--estimate auto"), "{refused}");
    let query = |task: Option<String>| Request::EstimatePropose {
        task,
        scope: Some("demo".into()),
        agent: Some("thinker".into()),
        category: None,
    };
    let Payload::EstimateProposal { proposal } = ask(&engine, query(None)).await.unwrap() else { panic!() };
    assert_eq!((proposal.samples, proposal.estimate.unwrap().time.expected), (5, 1));
    // That another agent was quick says nothing about this one.
    let scripts = NewTask { agent: Some("script".into()), ..new("for the script") };
    let refused = ask(&engine, Request::TaskCreate(scripts.clone())).await.unwrap_err();
    assert!(refused.contains("The table says") && !refused.contains("from 5 tasks"), "{refused}");
    assert_eq!(from(&engine.l4_service().create(scripts).await.unwrap()), EstimateFrom::Table);

    let auto = NewTask { estimate_auto: true, ..new("auto") };
    let Payload::Task { task } = ask(&engine, Request::TaskCreate(auto)).await.unwrap() else { panic!() };
    assert_eq!(from(&task), EstimateFrom::History);
    assert_eq!(task.estimate_origin.as_ref().unwrap().samples, 5);

    let given = NewTask { estimate_seconds: Some(2400), ..new("given") };
    let Payload::Task { task } = ask(&engine, Request::TaskCreate(given)).await.unwrap() else { panic!() };
    assert_eq!(from(&task), EstimateFrom::Given);
    assert_eq!(task.estimate, Some(Estimate::about(2400)), "one number is a range around it");
    let by_agent = engine.l4_service().create_asked(NewTask { estimate_seconds: Some(60), ..new("an agent's") }, true).await.unwrap();
    assert!(by_agent.estimate_origin.unwrap().by_agent);
    assert!(engine.l4_service().create_asked(new("an agent's"), true).await.is_err());
}

/// What Factory creates itself has an estimate too, says where it came from, and is never refused for want of one.
#[tokio::test]
async fn whatever_factory_creates_itself_gets_an_estimate() {
    let engine = engine();
    let l4 = engine.l4_service();
    let origin = WorkflowOrigin { workflow_id: "w".into(), workflow_run_id: "r".into(), node_id: "n".into(), workspace: None };
    let bench = factory_core::bench::BenchOrigin {
        bench_run_id: "b".into(),
        case_id: "c".into(),
        agent: "thinker".into(),
        attempt: 1,
        base: None,
        reset: None,
    };
    let review = NewTask {
        labels: BTreeMap::from([(factory_process::creation::REVIEW_RUN_LABEL.to_string(), "r1".to_string())]),
        ..new("review")
    };
    let intake = serde_json::from_value(serde_json::json!({
        "stage": "received", "source": { "kind": "chat" }, "requester": "the owner", "received_at": chrono::Utc::now(),
    }))
    .unwrap();
    let made = [
        l4.create(new("remediation")).await.unwrap(),
        l4.create_decision(new("decide"), None).await.unwrap(),
        l4.create_intake_task(new("intake"), intake).await.unwrap(),
        l4.create_workflow_task(new("node"), origin, "t-node".into()).await.unwrap(),
        l4.create_bench_task(new("case"), bench, "t-case".into()).await.unwrap(),
        l4.create_review_task(review, None, "t-review".into()).await.unwrap(),
    ];
    for task in &made {
        assert_eq!(from(task), EstimateFrom::Table, "{}", task.title);
    }
    // The definition's own estimate wins over history and table.
    let defined = l4.create(NewTask { estimate_seconds: Some(300), ..new("defined") }).await.unwrap();
    assert_eq!((from(&defined), defined.estimate_seconds), (EstimateFrom::Given, Some(300)));
    assert!(made[1].estimate_seconds < made[0].estimate_seconds, "a decision is small work");
}

/// Every call that creates a task, by file. A new one fails here until somebody has decided what its estimate is: refused
/// without one when a person or an agent asks (`create_asked`), filled in when Factory makes it itself.
#[test]
fn every_call_that_creates_a_task_is_known() {
    const CALLS: [&str; 9] = [
        ".create(NewTask",
        ".create(new",
        ".create_asked(",
        ".create_decision(",
        ".create_intake_task(",
        ".create_workflow_task(",
        ".create_bench_task(",
        ".create_review_task(",
        ".submit(NewTask",
    ];
    let expected: BTreeMap<String, usize> = EXPECTED_CALLS.iter().map(|(file, n)| (file.to_string(), *n)).collect();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let (mut found, mut stores) = (BTreeMap::new(), Vec::new());
    for member in ["factory-process", "factory-assurance", "factory-direction", "factory-daemon"] {
        let src = root.join(member).join("src");
        let mut open = vec![src.clone()];
        while let Some(dir) = open.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    open.push(path);
                    continue;
                }
                let name = format!("{member}/{}", path.strip_prefix(&src).unwrap().display());
                if path.extension().is_none_or(|e| e != "rs") || is_test_file(&name) {
                    continue;
                }
                let code: String = production_code(&std::fs::read_to_string(&path).unwrap()).split_whitespace().collect();
                let calls: usize = CALLS.iter().map(|call| code.matches(call).count()).sum();
                if calls > 0 {
                    found.insert(name.clone(), calls);
                }
                if code.contains("store.create(&") || code.contains("store().create(&") {
                    stores.push(name);
                }
            }
        }
    }
    assert_eq!(found, expected, "a call that creates a task was added or went; see this test's comment");
    assert_eq!(stores, ["factory-process/creation.rs"], "only the creation function writes a new task to the store");
}

const EXPECTED_CALLS: [(&str, usize); 10] = [
    ("factory-assurance/remediation.rs", 1),
    ("factory-daemon/escalation.rs", 1),
    ("factory-daemon/intake.rs", 3),
    ("factory-daemon/l4_port.rs", 1),
    ("factory-daemon/l5_spawner.rs", 1),
    ("factory-daemon/outbox_manager.rs", 2),
    ("factory-daemon/router/l4.rs", 1), // the one a person or an agent asks through
    ("factory-daemon/verification.rs", 1),
    ("factory-daemon/waiting.rs", 2),
    ("factory-daemon/workflows/engine.rs", 1),
];

#[tokio::test]
async fn open_tasks_without_an_estimate_are_filled_once_and_finished_ones_are_left_alone() {
    let engine = engine();
    let open = stored(&engine, "open", |_| {}).await;
    let blocked = stored(&engine, "blocked", |t| t.status = TaskStatus::Blocked).await;
    let scheduled = stored(&engine, "scheduled", |t| t.schedule = Some(Schedule::Every { seconds: 3600 })).await;
    for seconds in [100, 200, 300, 200, 200] {
        finished_run(&engine, &scheduled, seconds).await;
    }
    let done = stored(&engine, "done", |t| t.status = TaskStatus::Done).await;
    let had = stored(&engine, "had one", |t| t.estimate_seconds = Some(900)).await;

    assert_eq!(engine.l4_service().fill_open_estimates().await, 3);
    for id in [&open.id, &blocked.id] {
        let task = task(&engine, id).await;
        assert_eq!(from(&task), EstimateFrom::Table);
        assert!(task.estimate_origin.unwrap().filled, "marked as filled in");
    }
    let followed = task(&engine, &scheduled.id).await;
    assert_eq!((from(&followed), followed.estimate_seconds), (EstimateFrom::History, Some(200)));
    assert_eq!(task(&engine, &done.id).await.estimate, None, "a finished task is not touched");
    let had = task(&engine, &had.id).await;
    assert_eq!((had.estimate_seconds, had.estimate_origin), (Some(900), None));
    let said = engine.l4.store.entries(&open.id, 10).await.unwrap();
    assert!(said.iter().any(|e| e.kind == "estimate"), "{said:?}");
    assert_eq!(engine.l4_service().fill_open_estimates().await, 0, "once");
}

#[tokio::test]
async fn a_scheduled_task_follows_its_own_runs_unless_a_person_set_its_estimate() {
    let engine = engine();
    let scheduled = |title: &str| NewTask { schedule: Some(Schedule::Every { seconds: 3600 }), ..new(title) };
    let follows = engine.l4_service().create(scheduled("follows")).await.unwrap();
    let fixed = NewTask { estimate_seconds: Some(900), ..scheduled("fixed") };
    let fixed = engine.l4_service().create_asked(fixed, false).await.unwrap();
    let agents = NewTask { estimate_seconds: Some(900), ..scheduled("an agent's") };
    let agents = engine.l4_service().create_asked(agents, true).await.unwrap();
    for scheduled in [&follows, &fixed, &agents] {
        for seconds in [100, 120, 110] {
            let run = finished_run(&engine, scheduled, seconds).await;
            engine.l4_service().follow_own_runs(&run).await;
        }
    }
    for id in [&follows.id, &agents.id] {
        let now = task(&engine, id).await;
        let origin = now.estimate_origin.unwrap();
        assert_eq!((now.estimate_seconds, origin.from, origin.samples), (Some(110), EstimateFrom::History, 3));
        assert!(origin.reason.unwrap().contains("3 runs of its own"));
    }
    assert_eq!(task(&engine, &fixed.id).await.estimate_seconds, Some(900), "a person's value stays");
}

async fn reported(engine: &Engine, run: &Run, estimate: Option<u64>) -> Result<Run, String> {
    let said = serde_json::json!({ "status": "running", "estimate_seconds": estimate, "token": run.token });
    let report: TaskReport = serde_json::from_value(said).unwrap();
    engine.l4_service().report(&run.task_id, report).await.map_err(|e| e.to_string())
}

/// The run as a dispatch leaves it, for a task made by `create`.
async fn dispatched(engine: &Engine, title: &str, agent: &str, adapter: &str) -> Run {
    let task = engine.l4_service().create(NewTask { agent: Some(agent.into()), ..new(title) }).await.unwrap();
    let run = run_of(engine, &task, adapter).await;
    let (original_estimate, estimate_origin) = engine.l4_service().estimate_at_dispatch(&task).await;
    let patch = RunPatch { original_estimate, estimate_origin, ..Default::default() };
    let updated = engine.l4.store.update_run(&run.id, &patch).await.unwrap();
    Run { token: run.token, ..updated }
}

#[tokio::test]
async fn an_agent_confirms_a_table_value_with_its_own_and_both_are_kept() {
    let engine = engine();
    let run = dispatched(&engine, "table", "thinker", "pi").await;
    assert!(crate::estimates::told(&run).unwrap().confirm, "the contract asks for its own");
    let refused = reported(&engine, &run, None).await.unwrap_err();
    assert!(refused.contains("--estimate"), "{refused}");
    let after = reported(&engine, &run, Some(2400)).await.unwrap();
    assert_eq!(after.status, RunStatus::Running);
    assert_eq!(after.agent_estimate, Some(Estimate::about(2400)));
    assert_eq!(after.original_estimate, run.original_estimate, "the first value is kept beside it");
    let later = reported(&engine, &run, Some(9000)).await.unwrap();
    assert_eq!(later.agent_estimate, Some(Estimate::about(2400)), "the first of its own is the one that is measured");
}

#[tokio::test]
async fn a_run_never_fails_over_its_estimate() {
    let engine = engine();
    // Asked once. An agent that does not understand may go on without, or not answer at all: the report that was refused
    // counts, so no watchdog takes the run for one nobody took on.
    let run = dispatched(&engine, "stubborn", "thinker", "pi").await;
    reported(&engine, &run, None).await.unwrap_err();
    assert_eq!(engine.l4.store.get_run(&run.id).await.unwrap().unwrap().status, RunStatus::Running);
    assert_eq!(reported(&engine, &run, None).await.unwrap().status, RunStatus::Running);
    // A script has nothing to say, and is never asked.
    let run = dispatched(&engine, "script", "script", "shell").await;
    assert_eq!(reported(&engine, &run, None).await.unwrap().status, RunStatus::Running);
}

/// A forecast is made before the work, so one that comes with the result is none.
#[tokio::test]
async fn an_estimate_after_the_first_report_is_not_taken() {
    let engine = engine();
    let given = engine.l4_service().create(NewTask { estimate_seconds: Some(600), ..new("given") }).await.unwrap();
    let run = run_of(&engine, &given, "pi").await;
    assert_eq!(reported(&engine, &run, None).await.unwrap().agent_estimate, None, "nobody asks where there is a value");
    let late = reported(&engine, &run, Some(3000)).await.unwrap();
    assert_eq!(late.agent_estimate, None);
    let journal = engine.l4.store.entries(&given.id, 50).await.unwrap();
    assert!(journal.iter().any(|e| e.kind == "estimate" && e.message.contains("after the first report")), "and says so");
}

#[tokio::test]
async fn an_estimate_can_be_changed_but_not_taken_away() {
    let engine = engine();
    let made = engine.l4_service().create(new("edited")).await.unwrap();
    let edit = |patch: TaskPatch| Request::TaskUpdate { id: made.id.clone(), patch, reason: None };
    let refused = ask(&engine, edit(TaskPatch { clear_estimate: true, ..Default::default() })).await.unwrap_err();
    assert!(refused.contains("always has an estimate"), "{refused}");
    assert!(ask(&engine, edit(TaskPatch { estimate_auto: true, ..Default::default() })).await.is_err(), "no history to go back to");
    ask(&engine, edit(TaskPatch { title: Some("renamed".into()), ..Default::default() })).await.unwrap();
    assert_eq!(from(&task(&engine, &made.id).await), EstimateFrom::Table, "another edit leaves it alone");
    ask(&engine, edit(TaskPatch { estimate_seconds: Some(600), ..Default::default() })).await.unwrap();
    let changed = task(&engine, &made.id).await;
    assert_eq!((from(&changed), changed.estimate), (EstimateFrom::Given, Some(Estimate::about(600))));
    // Where a value came from is the daemon's to say.
    let forged = TaskPatch {
        estimate_seconds: Some(700),
        estimate_origin: Some(factory_process::estimates::from_table(3).origin),
        ..Default::default()
    };
    ask(&engine, edit(forged)).await.unwrap();
    assert_eq!(from(&task(&engine, &made.id).await), EstimateFrom::Given);
}

#[tokio::test]
async fn a_task_from_before_is_given_its_estimate_when_it_is_dispatched() {
    let engine = engine();
    let old = stored(&engine, "old", |_| {}).await;
    let (estimate, origin) = engine.l4_service().estimate_at_dispatch(&old).await;
    assert!(estimate.is_some() && origin.unwrap().filled);
    assert_eq!(task(&engine, &old.id).await.estimate, estimate, "and keeps it");
}
