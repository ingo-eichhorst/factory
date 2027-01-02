//! Over the stub runtime, which is its own observer, and real git checkouts:
//! no herdr, and sessions that were never there.
use super::*;
use crate::agents::tests::{recording_engine, StubRuntime};
use crate::engine::Engine;
use crate::l3_service::Asker;
use factory_core::direct::WorkCall;
use factory_core::protocol::{Envelope, Request, Response};
use factory_core::run::{RunPatch, Trigger};
use factory_core::task::NewTask;

const SCOPE: &str = "name: demo\npath: .\nruntime: stub\nagents:\n  - name: builder\n    harness: configured\n    max_sessions: 4\n  - name: keeper\n    harness: configured\n    lifetime: permanent\n    instances: 3\n";

fn run_git(dir: &Path, args: &[&str]) {
    let done = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}");
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The instance's own folder is the scope, and a repository.
async fn up() -> (Arc<Engine>, Arc<StubRuntime>, PathBuf) {
    let (engine, stub, root) = recording_engine(SCOPE);
    let root = root.canonicalize().unwrap();
    write(&root, ".gitignore", ".factory/\n");
    write(&root, "src/a.rs", "a");
    write(&root, "docs/a.md", "a");
    run_git(&root, &["init", "-q", "-b", "main"]);
    run_git(&root, &["add", "."]);
    run_git(&root, &["commit", "-qm", "base"]);
    engine.l3_service().reconcile_agents().await;
    (engine, stub, root)
}

async fn handle(engine: &Engine, id: &str) -> String {
    let agents = engine.l4.store.agents().await.unwrap();
    agents
        .into_iter()
        .find(|agent| agent.id == id)
        .unwrap()
        .session
        .expect("it is up")
        .handle
}

/// A session in `folder` that has been in its state since ten minutes ago.
fn session(handle: &str, state: ObservedState, folder: &Path) -> ObservedSession {
    ObservedSession {
        runtime: "stub".into(),
        handle: handle.into(),
        harness: Some("pi".into()),
        state,
        since: Some(StateSince {
            at: Utc::now() - chrono::TimeDelta::minutes(10),
            at_least: true,
        }),
        cwd: Some(folder.to_string_lossy().into_owned()),
        programs_in: Vec::new(),
        owner: None,
        hints: None,
    }
}

/// The plan as a page would get it after another look.
async fn plan(engine: &Engine) -> Vec<SiteInstance> {
    engine.l4_service().look_at_workplaces().await;
    engine.site_footprint().await.unwrap().instances
}

fn of<'a>(plan: &'a [SiteInstance], id: &str) -> &'a SiteInstance {
    plan.iter()
        .find(|one| one.id == id)
        .unwrap_or_else(|| panic!("{id} is not in {plan:?}"))
}

fn stands(one: &SiteInstance) -> Option<(&str, bool)> {
    one.place
        .as_ref()
        .map(|place| (place.folder.as_str(), place.last))
}

/// A run without a worktree of Factory's.
async fn run_of(engine: &Arc<Engine>, agent: &str) -> Run {
    let new = NewTask {
        title: "Sort the shelves".into(),
        instructions: "true".into(),
        scope: Some("demo".into()),
        agent: Some(agent.into()),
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
    engine
        .l4
        .store
        .update_run(
            &run.id,
            &RunPatch {
                status: Some(RunStatus::Running),
                ..Default::default()
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn three_instances_are_three_with_their_states_and_one_stopped_on_purpose_is_down() {
    let (engine, stub, root) = up().await;
    let (one, two) = (
        handle(&engine, "demo/keeper").await,
        handle(&engine, "demo/keeper#2").await,
    );
    *stub.observed.lock().unwrap() = vec![
        session(&one, ObservedState::Working, &root),
        session(&two, ObservedState::Idle, &root.join("docs")),
    ];
    let mut third = engine
        .l4
        .store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|agent| agent.instance == 3)
        .unwrap();
    (third.state, third.session, third.error) = (
        AgentState::Gone,
        None,
        Some("the harness would not start".into()),
    );
    engine.l3.agents.put_agent(&third).await.unwrap();

    let now = plan(&engine).await;
    let said: Vec<_> = now
        .iter()
        .map(|one| (one.id.as_str(), one.instance, one.doing))
        .collect();
    assert_eq!(
        said,
        [
            ("demo/keeper", Some(1), InstanceDoing::Working),
            ("demo/keeper#2", Some(2), InstanceDoing::Resting),
            ("demo/keeper#3", Some(3), InstanceDoing::Failed),
        ]
    );
    assert_eq!(
        (stands(&now[0]), now[0].no_place),
        (None, Some(NoPlace::NoneSeen))
    );
    assert_eq!(
        stands(&now[1]),
        Some(("docs", false)),
        "the folder it is in"
    );
    assert!(now[0].since.unwrap().at_least);
    assert_eq!(now[2].error.as_deref(), Some("the harness would not start"));
    assert_eq!(
        (stands(&now[2]), now[2].no_place),
        (None, None),
        "it is nowhere, which is no gap"
    );

    third.error = None;
    engine.l3.agents.put_agent(&third).await.unwrap();
    engine
        .l3_service()
        .stop_agent(
            "demo/keeper#2",
            &Asker {
                by: "the owner".into(),
                source: "owner",
            },
        )
        .await
        .unwrap();
    let now = plan(&engine).await;
    assert_eq!(of(&now, "demo/keeper#3").doing, InstanceDoing::Lost);
    assert_eq!(of(&now, "demo/keeper#2").doing, InstanceDoing::Down);

    // A restart that could not see its session go leaves it stopped, and why.
    let mut second = engine
        .l4
        .store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|agent| agent.instance == 2)
        .unwrap();
    second.error = Some("a restart could not see its session go".into());
    engine.l3.agents.put_agent(&second).await.unwrap();
    let now = plan(&engine).await;
    let one = of(&now, "demo/keeper#2");
    assert_eq!(
        (one.doing, one.error.as_deref()),
        (InstanceDoing::Down, second.error.as_deref())
    );
}

/// The agent made the worktree itself, and its own folder never moves.
#[tokio::test]
async fn a_run_without_factorys_worktree_stands_where_it_changed_something_last() {
    let (engine, stub, root) = up().await;
    let run = run_of(&engine, "builder").await;
    let handle = run.session.clone().unwrap().handle;
    let tree = root.parent().unwrap().join(format!(
        "{}-tree",
        root.file_name().unwrap().to_string_lossy()
    ));
    run_git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "mine",
            tree.to_str().unwrap(),
        ],
    );
    let there = ObservedSession {
        programs_in: vec![tree.to_string_lossy().into_owned()],
        ..session(&handle, ObservedState::Working, &root)
    };
    *stub.observed.lock().unwrap() = vec![there.clone()];
    assert_eq!(stands(of(&plan(&engine).await, &run.id)), None);
    write(&tree, "src/new.rs", "new");
    let now = plan(&engine).await;
    let one = of(&now, &run.id);
    assert_eq!(
        (stands(one), one.agent.as_str(), one.instance),
        (Some(("src", false)), "builder", None)
    );
    assert_eq!(
        (one.run.as_ref().map(|open| open.run_id.as_str()), one.doing),
        (Some(run.id.as_str()), InstanceDoing::Working)
    );

    // No program is left there, and the next change is in another folder.
    *stub.observed.lock().unwrap() = vec![ObservedSession {
        programs_in: Vec::new(),
        ..there
    }];
    tokio::time::sleep(Duration::from_millis(20)).await;
    write(&tree, "docs/new.md", "new");
    run_git(&tree, &["add", "."]);
    run_git(&tree, &["commit", "-qm", "both"]);
    let now = plan(&engine).await;
    assert_eq!(stands(of(&now, &run.id)), Some(("docs", false)));
    assert_eq!(of(&now, &run.id).touched, ["src"]);
    std::fs::remove_dir_all(&tree).ok();
}

/// Not every harness says what it is doing, and nobody looked between the
/// worktree and the change. But the run is going, and it made the worktree.
#[tokio::test]
async fn a_run_whose_harness_says_nothing_has_its_own_worktree_from_the_start() {
    let (engine, stub, root) = up().await;
    let run = run_of(&engine, "builder").await;
    let handle = run.session.clone().unwrap().handle;
    *stub.observed.lock().unwrap() = vec![session(&handle, ObservedState::Unknown, &root)];
    assert_eq!(stands(of(&plan(&engine).await, &run.id)), None);
    let tree = root.parent().unwrap().join(format!(
        "{}-tree",
        root.file_name().unwrap().to_string_lossy()
    ));
    run_git(
        &root,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "mine",
            tree.to_str().unwrap(),
        ],
    );
    write(&tree, "src/new.rs", "new");
    let there = vec![tree.to_string_lossy().into_owned()];
    *stub.observed.lock().unwrap() = vec![ObservedSession {
        programs_in: there,
        ..session(&handle, ObservedState::Unknown, &root)
    }];
    assert_eq!(
        stands(of(&plan(&engine).await, &run.id)),
        Some(("src", false))
    );
    std::fs::remove_dir_all(&tree).ok();
}

#[tokio::test]
async fn an_instance_moves_to_what_it_changes_and_stays_there_when_it_is_done() {
    let (engine, stub, root) = up().await;
    let keeper = handle(&engine, "demo/keeper").await;
    *stub.observed.lock().unwrap() = vec![session(&keeper, ObservedState::Working, &root)];
    let mut told = engine.shared.bus.subscribe();
    assert_eq!(stands(of(&plan(&engine).await, "demo/keeper")), None);
    write(&root, "docs/a.md", "changed");
    while told.try_recv().is_ok() {}
    assert_eq!(
        stands(of(&plan(&engine).await, "demo/keeper")),
        Some(("docs", false))
    );
    let moved = std::iter::from_fn(|| told.try_recv().ok())
        .any(|event| matches!(event, Event::SessionsObserved { .. }));
    assert!(moved, "the plan is open, so it is told at once");

    // It commits and rests. Its place is the last one known, and nobody asks
    // git again for somebody who rests.
    run_git(&root, &["commit", "-qam", "done"]);
    let rests = ObservedSession {
        since: Some(StateSince {
            at: Utc::now(),
            at_least: false,
        }),
        ..session(&keeper, ObservedState::Idle, &root)
    };
    *stub.observed.lock().unwrap() = vec![rests];
    let now = plan(&engine).await;
    let one = of(&now, "demo/keeper");
    assert_eq!(
        (stands(one), one.doing),
        (Some(("docs", true)), InstanceDoing::Resting)
    );
    assert!(one.place.as_ref().unwrap().at.is_some(), "with its age");
}

#[tokio::test]
async fn two_at_work_in_one_checkout_are_put_nowhere_wrong() {
    let (engine, stub, root) = up().await;
    let (one, two) = (
        handle(&engine, "demo/keeper").await,
        handle(&engine, "demo/keeper#2").await,
    );
    *stub.observed.lock().unwrap() = vec![
        session(&one, ObservedState::Working, &root),
        session(&two, ObservedState::Working, &root),
    ];
    plan(&engine).await;
    write(&root, "src/a.rs", "changed");
    let now = plan(&engine).await;
    for id in ["demo/keeper", "demo/keeper#2"] {
        assert_eq!(
            (stands(of(&now, id)), of(&now, id).no_place),
            (None, Some(NoPlace::Shared))
        );
    }
}

/// A run carried out in the standing instance's own session.
#[tokio::test]
async fn an_instance_that_carries_out_a_run_is_there_once() {
    let (engine, _stub, _root) = up().await;
    let run = run_of(&engine, "keeper").await;
    let mut keeper = engine
        .l4
        .store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|agent| agent.instance == 1)
        .unwrap();
    keeper.session = run.session.clone();
    engine.l3.agents.put_agent(&keeper).await.unwrap();
    let now = plan(&engine).await;
    let with_run: Vec<_> = now.iter().filter(|one| one.run.is_some()).collect();
    assert_eq!(with_run.len(), 1);
    assert_eq!(
        (with_run[0].id.as_str(), with_run[0].doing),
        ("demo/keeper", InstanceDoing::Working)
    );
    assert_eq!(now.len(), 3, "and nobody is there twice");
}

/// What a standing instance does for itself is a task too (#476), without a
/// session of its own: the plan shows the instance, and names the task.
#[tokio::test]
async fn an_instance_at_its_own_work_is_there_once_with_that_task() {
    let (engine, stub, root) = up().await;
    let keeper = handle(&engine, "demo/keeper#2").await;
    let token = engine
        .l4
        .store
        .agents()
        .await
        .unwrap()
        .into_iter()
        .find(|agent| agent.instance == 2)
        .unwrap()
        .token;
    let say = |call: WorkCall| {
        engine.handle(Envelope {
            request: Request::Work(call.into()),
            token: token.clone(),
        })
    };
    let begun = say(WorkCall::Start {
        title: Some("Sort the shelves".into()),
        estimate_seconds: Some(600),
    })
    .await;
    assert!(matches!(begun, Response::Ok { .. }), "{begun:?}");

    *stub.observed.lock().unwrap() = vec![session(&keeper, ObservedState::Working, &root)];
    let now = plan(&engine).await;
    assert_eq!(now.len(), 3, "nobody is there twice");
    let one = of(&now, "demo/keeper#2");
    assert_eq!(
        (one.run.as_ref().unwrap().task_title.as_str(), one.doing),
        ("Sort the shelves", InstanceDoing::Working)
    );
    assert!(now.iter().filter(|one| one.run.is_some()).count() == 1);
    assert!(
        engine.site_footprint().await.unwrap().runs.is_empty(),
        "nobody sent for it, so no van comes"
    );

    // It asked its person something in the conversation, and its turn is over.
    say(WorkCall::Waiting {
        text: Some("which shelf first?".into()),
    })
    .await;
    *stub.observed.lock().unwrap() = vec![session(&keeper, ObservedState::Idle, &root)];
    let now = plan(&engine).await;
    let one = of(&now, "demo/keeper#2");
    assert_eq!(one.doing, InstanceDoing::Waiting);
    assert!(
        !one.since.unwrap().at_least,
        "since it asked, which is known"
    );
}

/// Without an answer about the sessions, everybody is still there.
#[tokio::test]
async fn nobody_vanishes_when_the_observer_says_nothing() {
    let (engine, stub, root) = up().await;
    let keeper = handle(&engine, "demo/keeper").await;
    *stub.observed.lock().unwrap() =
        vec![session(&keeper, ObservedState::Idle, &root.join("docs"))];
    assert_eq!(
        stands(of(&plan(&engine).await, "demo/keeper")),
        Some(("docs", false))
    );
    stub.sessions_hidden
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let now = plan(&engine).await;
    assert_eq!(now.len(), 3);
    let one = of(&now, "demo/keeper");
    assert_eq!(
        (stands(one), one.doing),
        (Some(("docs", true)), InstanceDoing::Up)
    );
}
