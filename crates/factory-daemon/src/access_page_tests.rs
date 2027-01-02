//! Made-up agents over the stub runtime. The sandbox's log is a real one's
//! text, read by the code that reads it after a real run.
use crate::access::Caller;
use crate::agents::tests::recording_engine;
use crate::engine::Engine;
use chrono::{TimeDelta, Utc};
use factory_core::agent_access::{
    AccessReport, AccessRow, Area, Assessment, Enforcer, Happened, Limit, Source,
};
use factory_core::intake::Decision;
use factory_core::protocol::{Envelope, Payload, Request, Response};
use factory_core::role::{Grant, Role};
use factory_core::task::NewTask;
use factory_environment::sandbox_runtime::Teardown;
use factory_environment::service_observations::{collect, save, CaptureContext};
use std::path::Path;
use std::sync::Arc;

const SCOPE: &str = r#"
name: demo
path: .
runtime: stub
roles:
  clerk:
    grants: [task.edit, task.run, intake.decide]
    reach: scope
agents:
  - name: builder
    harness: configured
    role: clerk
    sandbox: openshell
    openshell:
      providers: [a-made-up-provider]
      policy:
        network_policies:
          the-one-host:
            endpoints: [{ host: api.example.test, port: 443 }]
  - name: keeper
    harness: configured
    role: clerk
    lifetime: permanent
    instances: 2
"#;

fn agent(name: &str) -> Caller {
    Caller::Agent {
        scope: "demo".into(),
        name: name.into(),
        role: Role::new("clerk"),
        run_id: None,
    }
}

async fn access(engine: &Arc<Engine>) -> AccessReport {
    match engine
        .handle(Envelope::from(Request::ObserveAccess { scope: None }))
        .await
    {
        Response::Ok {
            data: Payload::AgentAccess { report },
        } => report,
        other => panic!("{other:?}"),
    }
}

fn of<'a>(report: &'a AccessReport, agent: &str, area: Area) -> Vec<&'a AccessRow> {
    report
        .rows
        .iter()
        .filter(|row| row.agent == agent && row.area == area)
        .collect()
}

/// What is counted for `agent`: the grant, how often it was let through and
/// how often refused.
async fn counted(engine: &Arc<Engine>, agent: &str) -> Vec<(Option<Grant>, u64, u64)> {
    let mut known = engine.l3.grant_use.known(Utc::now()).await.unwrap();
    let lines = known
        .grants
        .remove(&("demo".into(), agent.into()))
        .unwrap_or_default();
    lines
        .iter()
        .filter(|line| line.allowed + line.refused > 0)
        .map(|line| (line.grant, line.allowed, line.refused))
        .collect()
}

fn run_it(id: &str) -> Request {
    Request::TaskRun {
        id: id.into(),
        override_wait: false,
        reason: None,
        continue_run: false,
    }
}

/// A run's log as the sandbox prints it, one host reached and one refused,
/// taken and kept as it is at the end of a run.
async fn a_finished_run(root: &Path) {
    let run = "aaaabbbb-run";
    let at = (Utc::now() - TimeDelta::minutes(5)).timestamp();
    let logs = format!(
        "[{at}.100] [sandbox] [OCSF ] [ocsf] NET:OPEN [INFO] ALLOWED /usr/bin/curl(58) -> api.example.test:443 [policy:the-one-host engine:opa]\n\
         [{at}.200] [sandbox] [OCSF ] [ocsf] NET:OPEN [MED] DENIED /usr/bin/curl(64) -> elsewhere.example.test:443 [policy:- engine:opa] [reason:no matching policy]\n"
    );
    std::fs::write(root.join("sandbox-log"), logs).unwrap();
    let cli = root.join("openshell");
    let labels = serde_json::json!({ "labels": { "factory.instance": "i", "factory.run": run } });
    let script = format!("case \"$1 $2\" in\n'sandbox get') printf '%s\\n' '{labels}' ;;\n'logs factory-aaaabbbb') /bin/cat '{}/sandbox-log' ;;\nesac\n", root.display());
    std::fs::write(&cli, script).unwrap();
    let base = vec!["/bin/sh".to_string(), cli.display().to_string()];
    let state_dir = root.join(".factory/openshell").join(run);
    let teardown = Teardown {
        sandbox: "factory-aaaabbbb".into(),
        cwd: root.into(),
        download: None,
        download_dir: state_dir.join("download"),
        state_dir,
        fast_forward: false,
        delete: [
            base.clone(),
            ["sandbox", "delete", "factory-aaaabbbb"]
                .map(String::from)
                .to_vec(),
        ]
        .concat(),
        service_evidence: None,
        task: String::new(),
        workdir: String::new(),
        preserve_download: None,
        usage_read: None,
    };
    let context = CaptureContext {
        root: root.into(),
        instance: "i".into(),
        scope: "demo".into(),
        agent: "builder".into(),
        task: "task".into(),
        run: run.into(),
        base,
    };
    let capture = collect(&context, &teardown).await;
    assert_eq!((capture.accesses.len(), &capture.issue), (2, &None));
    save(&context, &teardown, &capture).unwrap();
}

#[tokio::test]
async fn a_sandboxed_agent_shows_both_hosts_and_one_outside_shows_nobody() {
    let (engine, _, root) = recording_engine(SCOPE);
    a_finished_run(&root).await;
    let report = access(&engine).await;

    let network = of(&report, "builder", Area::Network);
    let said: Vec<_> = network
        .iter()
        .map(|row| {
            (
                row.limit,
                row.happened,
                row.count,
                row.hosts,
                row.assessment,
            )
        })
        .collect();
    assert_eq!(
        said,
        [
            (
                Limit::Allowed,
                Happened::Yes,
                Some(1),
                Some(1),
                Assessment::InOrder
            ),
            (
                Limit::Forbidden,
                Happened::Yes,
                Some(1),
                Some(1),
                Assessment::AttemptRefused
            ),
        ]
    );
    assert!(network
        .iter()
        .all(|row| row.by == Enforcer::Sandbox && row.source == Some(Source::SandboxLog)));

    let outside = of(&report, "keeper", Area::Network);
    assert_eq!(
        outside
            .iter()
            .map(|row| (row.limit, row.by, row.assessment))
            .collect::<Vec<_>>(),
        [(Limit::Nothing, Enforcer::Nobody, Assessment::Blind)]
    );

    let said = serde_json::to_string(&report).unwrap();
    for name in ["example.test", "the-one-host", "a-made-up-provider"] {
        assert!(!said.contains(name), "{name} came out: {said}");
    }
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn an_instance_given_another_program_has_a_row_of_its_own() {
    let (engine, _, root) = recording_engine(SCOPE);
    let mut second = factory_core::agent::AgentSession {
        instance: 2,
        ..engine
            .l3_service()
            .start_instance("demo", "keeper", 1)
            .await
            .unwrap()
    };
    second.id = "demo/keeper#2".into();
    second.assigned_harness = Some(factory_agents::roster::HarnessChoice {
        harness: "claude-code".into(),
        model: None,
    });
    engine.l3.agents.put_agent(&second).await.unwrap();
    let report = access(&engine).await;
    let tools = of(&report, "keeper", Area::Tools);
    assert_eq!(
        tools
            .iter()
            .map(|row| (row.instances.clone(), row.limit))
            .collect::<Vec<_>>(),
        [(vec![1], Limit::Nothing), (vec![2], Limit::NotKnown)]
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn each_answer_to_an_agent_is_counted_once_for_every_grant_it_needed() {
    let (engine, _, root) = recording_engine(SCOPE);
    let keeper = agent("keeper");
    for _ in 0..2 {
        engine
            .authorize(&keeper, &run_it("no-such-task"))
            .await
            .unwrap();
    }
    engine
        .authorize(
            &keeper,
            &Request::TaskDelete {
                id: "no-such-task".into(),
            },
        )
        .await
        .unwrap_err();
    engine
        .authorize(&keeper, &Request::Rules)
        .await
        .unwrap_err();
    // Neither a read nor anything the owner does is anybody's use of a grant.
    engine
        .authorize(&keeper, &Request::ObserveAccess { scope: None })
        .await
        .unwrap();
    engine
        .authorize(&Caller::Owner, &run_it("no-such-task"))
        .await
        .unwrap();
    engine
        .check(&keeper, &run_it("no-such-task"))
        .await
        .unwrap();
    assert_eq!(
        counted(&engine, "keeper").await,
        [
            (None, 0, 1),
            (Some(Grant::TaskDelete), 0, 1),
            (Some(Grant::TaskRun), 2, 0)
        ]
    );
    assert_eq!(counted(&engine, "builder").await, []);

    let release = |run| Request::IntakeDecide {
        id: "no-such-item".into(),
        decision: Decision::Ready { run },
    };
    engine
        .authorize(&agent("builder"), &release(false))
        .await
        .unwrap();
    engine
        .authorize(&agent("builder"), &release(true))
        .await
        .unwrap();
    assert_eq!(
        counted(&engine, "builder").await,
        [
            (Some(Grant::TaskRun), 1, 0),
            (Some(Grant::IntakeDecide), 2, 0)
        ]
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn a_workflow_an_agent_starts_is_one_use_however_often_its_steps_are_looked_at_again() {
    let (engine, _, root) =
        recording_engine(&SCOPE.replace("task.edit,", "task.edit, task.create,"));
    let step = NewTask {
        title: "Sort the shelves".into(),
        scope: Some("demo".into()),
        ..Default::default()
    };
    let l4 = engine.l4_service();
    l4.authorize_workflow_spawn(&agent("keeper"), &step)
        .await
        .unwrap();
    for _ in 0..3 {
        l4.recheck_workflow_spawn(&agent("keeper"), &step)
            .await
            .unwrap();
    }
    assert_eq!(
        counted(&engine, "keeper").await,
        [
            (Some(Grant::TaskCreate), 1, 0),
            (Some(Grant::TaskRun), 1, 0)
        ]
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn a_task_that_still_says_its_scopes_old_name_counts_for_the_agent_of_today() {
    let (engine, _, root) = recording_engine(&SCOPE.replace(
        "name: demo\npath: .",
        "name: projects/demo\npath: projects/demo",
    ));
    engine
        .authorize(&agent("keeper"), &run_it("no-such-task"))
        .await
        .unwrap();
    let known = engine.l3.grant_use.known(Utc::now()).await.unwrap();
    assert_eq!(
        known.grants.keys().collect::<Vec<_>>(),
        [&("projects/demo".to_string(), "keeper".to_string())]
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn a_grant_that_was_used_and_then_taken_away_is_still_told() {
    let (engine, _, root) = recording_engine(SCOPE);
    let agent_of = |fact: factory_kernel::GrantUseFact| {
        fact.agents
            .into_iter()
            .find(|uses| uses.agent == "keeper")
            .unwrap()
    };
    engine
        .l3
        .grant_use
        .count(
            ("demo".into(), "keeper".into()),
            vec![Some(Grant::TaskCreate)],
            true,
            Utc::now(),
        )
        .await
        .unwrap();
    let uses = agent_of(
        crate::facts::Facts::<factory_kernel::People>::new(&engine)
            .get::<factory_kernel::GrantUseFact>(&())
            .await
            .unwrap(),
    );
    let create = uses
        .grants
        .iter()
        .find(|line| line.grant == Some(Grant::TaskCreate))
        .expect("it is in the fact");
    assert_eq!((create.allowed, create.held_since), (1, None));
    let report = access(&engine).await;
    assert!(
        of(&report, "keeper", Area::Grants).iter().all(|row| row
            .grants
            .iter()
            .all(|line| line.grant != Some(Grant::TaskCreate))),
        "no row lists a right it does not have"
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn a_request_with_the_agents_token_shows_on_the_page() {
    let (engine, _, root) = recording_engine(SCOPE);
    engine
        .l3_service()
        .start_instance("demo", "keeper", 1)
        .await
        .unwrap();
    let token = engine
        .l3
        .agents
        .get_agent("demo/keeper")
        .await
        .unwrap()
        .unwrap()
        .token;
    assert!(token.is_some());
    let refused = engine
        .handle(Envelope {
            request: Request::TaskDelete {
                id: "no-such-task".into(),
            },
            token,
        })
        .await;
    assert!(matches!(refused, Response::Error { .. }), "{refused:?}");
    let report = access(&engine).await;
    let rows = of(&report, "keeper", Area::Grants);
    let (early, refused) = (rows[0], rows[1]);
    assert_eq!(
        (early.limit, early.happened, early.grants.len()),
        (Limit::Allowed, Happened::Unknown, 3),
        "{early:?}"
    );
    assert!(
        early.suggestion.is_none(),
        "nobody has watched for long enough"
    );
    assert_eq!(
        (refused.limit, refused.count, refused.assessment),
        (Limit::Forbidden, Some(1), Assessment::AttemptRefused)
    );
    assert_eq!(refused.grants[0].grant, Some(Grant::TaskDelete));
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn a_grant_nobody_used_in_thirty_days_is_suggested_and_stays_where_it_is() {
    let (engine, _, root) = recording_engine(SCOPE);
    // The daemon looks once an hour; twice a day is often enough here.
    for hours in (0..=31 * 24).rev().step_by(12) {
        engine
            .l3_service()
            .note_held(Utc::now() - TimeDelta::hours(hours))
            .await
            .unwrap();
    }
    engine
        .authorize(&agent("keeper"), &run_it("no-such-task"))
        .await
        .unwrap();
    let report = access(&engine).await;
    let rows = of(&report, "keeper", Area::Grants);
    assert_eq!(
        rows.iter().map(|row| row.assessment).collect::<Vec<_>>(),
        [
            Assessment::InOrder,
            Assessment::MoreThanNeeded,
            Assessment::Quiet
        ]
    );
    let suggestion = rows[1].suggestion.as_deref().unwrap();
    assert!(
        suggestion.contains("intake.decide")
            && suggestion.contains("task.edit")
            && !suggestion.contains("task.run"),
        "{suggestion}"
    );
    let clerk = engine.roles_for("demo");
    assert!(
        clerk
            .get(&Role::new("clerk"))
            .unwrap()
            .allows(Grant::TaskEdit),
        "nothing is taken away"
    );
    std::fs::remove_dir_all(root).ok();
}

#[tokio::test]
async fn a_scope_nobody_declares_is_refused_and_every_agent_may_read() {
    let (engine, _, root) = recording_engine(SCOPE);
    assert!(engine.agent_access(Some("elsewhere")).await.is_err());
    engine
        .authorize(
            &agent("keeper"),
            &Request::ObserveAccess {
                scope: Some("demo".into()),
            },
        )
        .await
        .unwrap();
    std::fs::remove_dir_all(root).ok();
}
