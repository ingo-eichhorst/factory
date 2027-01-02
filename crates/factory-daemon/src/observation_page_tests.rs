//! Over the stub runtime, which is its own observer: no herdr, and sessions
//! that were never there.
use crate::agents::tests::{recording_engine, StubRuntime};
use crate::engine::Engine;
use crate::l3_service::Asker;
use chrono::Utc;
use factory_core::adapter::observer::{ObservedSession, ObservedState, SessionOwner};
use factory_core::observation::OwnerFrom;
use factory_core::run::Trigger;
use factory_core::task::{NewTask, SessionRef};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

const SCOPE: &str = "name: demo\npath: .\nruntime: stub\nagents:\n  - name: builder\n    harness: configured\n  - name: keeper\n    harness: configured\n    lifetime: permanent\n    instances: 2\n";

fn seen(handle: &str, owner: Option<(&str, &str)>) -> ObservedSession {
    let owner = owner.map(|(scope, agent)| SessionOwner {
        system: Some(SessionOwner::FACTORY.into()),
        scope: Some(scope.into()),
        agent: Some(agent.into()),
        run: None,
    });
    ObservedSession {
        runtime: "stub".into(),
        handle: handle.into(),
        harness: Some("pi".into()),
        state: ObservedState::Working,
        since: None,
        cwd: None,
        programs_in: Vec::new(),
        owner,
        hints: None,
    }
}

async fn running() -> (Arc<Engine>, Arc<StubRuntime>, PathBuf, String) {
    let (engine, stub, root) = recording_engine(SCOPE);
    let new = NewTask {
        title: "Sort the shelves".into(),
        instructions: "true".into(),
        scope: Some("demo".into()),
        agent: Some("builder".into()),
        worktree: Some(false),
        ..Default::default()
    };
    let task = engine.l4_service().create(new).await.unwrap();
    engine
        .l4_service()
        .start_run(&task.id, Trigger::Manual)
        .await;
    let run = engine
        .l4
        .store
        .active_run(&task.id)
        .await
        .unwrap()
        .expect("the run is going");
    (
        engine,
        stub,
        root,
        run.session.expect("and has a session").handle,
    )
}

#[tokio::test]
async fn a_run_says_on_its_session_whose_it_is_until_it_ends() {
    let (engine, stub, root, handle) = running().await;
    let run = engine.l4.store.active_runs().await.unwrap().remove(0);
    assert_eq!(
        stub.labels_on(&handle),
        [
            "owner_agent=builder".to_string(),
            format!("owner_run={}", run.id),
            "owner_scope=demo".into(),
            "owner_system=factory".into()
        ]
    );
    engine.l4_service().close_session(&run).await;
    assert_eq!(
        stub.labels_on(&handle),
        [
            "owner_agent=builder",
            "owner_scope=demo",
            "owner_system=factory"
        ],
        "the run is over"
    );
    assert_eq!(stub.stopped_handles(), [handle]);
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn a_session_that_takes_no_labels_starts_as_well() {
    let (engine, stub, root) = recording_engine(SCOPE);
    stub.label_failing.store(true, Ordering::SeqCst);
    let agent = engine
        .l3_service()
        .start_instance("demo", "keeper", 1)
        .await
        .unwrap();
    assert_eq!(agent.state, factory_core::agent::AgentState::Ready);
    assert_eq!(stub.label_writes.load(Ordering::SeqCst), 1);
    // Nobody wrote them, so the supervisor tries again, and then leaves it.
    stub.label_failing.store(false, Ordering::SeqCst);
    let handle = agent.session.unwrap().handle;
    for _ in 0..2 {
        let mut old = engine
            .l3
            .agents
            .get_agent("demo/keeper")
            .await
            .unwrap()
            .unwrap();
        old.last_seen_at -= chrono::TimeDelta::minutes(2);
        engine.l3.agents.put_agent(&old).await.unwrap();
        engine.l3_service().supervise_agents().await;
        assert_eq!(
            stub.labels_on(&handle),
            [
                "owner_agent=keeper",
                "owner_scope=demo",
                "owner_system=factory"
            ]
        );
    }
    assert_eq!(
        stub.label_writes.load(Ordering::SeqCst),
        2,
        "once it is written it is not written again"
    );
    // The stub gives the next session the same handle, as herdr may.
    engine
        .l3_service()
        .stop_agent(
            "demo/keeper",
            &Asker {
                by: "the owner".into(),
                source: "owner",
            },
        )
        .await
        .unwrap();
    engine
        .l3_service()
        .start_instance("demo", "keeper", 1)
        .await
        .unwrap();
    assert_eq!(
        stub.label_writes.load(Ordering::SeqCst),
        3,
        "a new session in the same place is a new one"
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn the_page_puts_together_what_each_level_knows() {
    let (engine, stub, root, handle) = running().await;
    engine
        .l3_service()
        .start_agent("demo", "keeper")
        .await
        .unwrap();
    let second = StubRuntime::handle("demo/keeper#2");
    *stub.observed.lock().unwrap() = vec![
        // Its label names somebody else; the record does not.
        seen(&handle, Some(("demo", "keeper"))),
        seen(&second, None),
        seen("taken-over", Some(("demo", "builder"))),
        seen("by-hand", None),
        seen("stranger", Some(("demo", "nobody"))),
    ];
    let report = engine.observation(None, true).await.unwrap();
    let live: Vec<_> = report
        .live
        .iter()
        .map(|r| {
            (
                r.handle.as_str(),
                r.agent.as_deref().unwrap(),
                r.instance,
                r.owner_from.unwrap(),
            )
        })
        .collect();
    assert_eq!(
        live,
        [
            ("taken-over", "builder", None, OwnerFrom::Label),
            (handle.as_str(), "builder", None, OwnerFrom::Record),
            (second.as_str(), "keeper", Some(2), OwnerFrom::Record),
        ]
    );
    let run = &report.live[1];
    assert_eq!(
        (
            run.task_title.as_deref(),
            run.sandboxed,
            run.since.map(|s| s.at_least)
        ),
        (Some("Sort the shelves"), Some(false), Some(true))
    );
    assert_eq!(
        report
            .unassigned
            .iter()
            .map(|r| r.handle.as_str())
            .collect::<Vec<_>>(),
        ["by-hand", "stranger"]
    );
    assert!(
        engine.observation(Some("gone"), false).await.is_err(),
        "an unknown scope is refused, not empty"
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn usage_is_asked_once_a_minute_and_only_for_who_looks() {
    let (engine, stub, root, handle) = running().await;
    *stub.observed.lock().unwrap() = vec![
        seen(&handle, None),
        seen("by-hand", None),
        ObservedSession {
            harness: None,
            ..seen("a-shell", None)
        },
    ];
    stub.set_usage_of_others(
        factory_core::usage::SessionUsage::parse(
            r#"{"schema":1,"sessions":[{"session_id":"s","model":"m-large","tokens":{"input":5,"output":1,"cache_read":0,"cache_write":0},"cost":{"usd":0.5}}]}"#,
        )
        .unwrap(),
    );
    let before = stub.usage_asked.load(Ordering::SeqCst);
    let asked = || stub.usage_asked.load(Ordering::SeqCst) - before;
    let report = engine.observation(None, true).await.unwrap();
    assert_eq!(
        (
            report.live[0].cost_usd,
            report.live[0].tokens,
            report.live[0].models.join(",")
        ),
        (Some(0.5), Some(6), "m-large".into())
    );
    assert_eq!(asked(), 2, "a session without an agent is not asked");
    for _ in 0..3 {
        engine.observation(None, true).await.unwrap();
    }
    assert_eq!(asked(), 2, "what is known is not asked again");
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn whoever_waits_also_waits_for_what_an_open_page_asked() {
    let (engine, stub, root, handle) = running().await;
    *stub.observed.lock().unwrap() = vec![seen(&handle, None)];
    engine.observation(None, true).await.unwrap();
    // An open page has just asked, a minute later.
    let memory = engine.l2_service().observer_provider().memory;
    let session = SessionRef {
        runtime: "stub".into(),
        handle: handle.clone(),
        meta: Default::default(),
    };
    let later = Utc::now() + chrono::TimeDelta::minutes(2);
    let question = memory.due(&[session], later).remove(0);
    let mut waiting = std::pin::pin!(engine.observation(None, true));
    let early = tokio::time::timeout(std::time::Duration::from_millis(300), &mut waiting).await;
    assert!(early.is_err(), "the answer is not there yet");
    question.answer(
        factory_kernel::Observed::known(
            "stub",
            factory_core::usage::SessionUsage::parse(
                r#"{"schema":1,"sessions":[{"session_id":"s","model":"m-large","tokens":{"input":5,"output":1,"cache_read":0,"cache_write":0},"cost":{"usd":0.5}}]}"#,
            )
            .unwrap(),
        ),
        later,
    );
    assert_eq!(waiting.await.unwrap().live[0].cost_usd, Some(0.5));
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn without_an_observer_the_page_still_answers_and_says_what_is_missing() {
    let (engine, _stub, root, handle) = running().await;
    engine
        .shared
        .factory
        .write()
        .unwrap()
        .config
        .daemon
        .session_observer = "none".into();
    let report = engine.observation(None, true).await.unwrap();
    assert_eq!(
        (report.live[0].handle.as_str(), report.live[0].state),
        (handle.as_str(), ObservedState::Unknown)
    );
    assert_eq!(
        report
            .missing
            .iter()
            .map(|m| m.what.as_str())
            .collect::<Vec<_>>(),
        ["sessions"]
    );
    std::fs::remove_dir_all(root).ok();
}
