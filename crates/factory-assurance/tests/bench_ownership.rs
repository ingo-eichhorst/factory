//! The L5 owner must work without importing the upper configuration facade.
use factory_assurance::{
    bench::{
        config_hash, derive_config, plan_cells, BenchAddition, BenchOrigin, BenchRun,
        BenchRunStatus, Verdict, WantedCell,
    },
    bench_store::BenchStore,
    benchmark::{configurations, ConfigurationInput, ConfiguredAgent},
    dataset::Dataset,
};

fn input(scope: &str, agent: &str, secret: &str) -> ConfigurationInput {
    ConfigurationInput::new(
        "shell".into(),
        vec![
            "--model".into(),
            "model".into(),
            "--api-key".into(),
            secret.into(),
        ],
        "none".into(),
        ConfiguredAgent {
            scope: scope.into(),
            agent: agent.into(),
            lifetime: "task".into(),
            declared: true,
        },
    )
}

#[test]
fn redacted_collision_never_combines_different_configuration_arguments() {
    let configs = configurations(&[
        input("demo", "a", "first-secret"),
        input("demo", "b", "second-secret"),
    ]);
    assert_eq!(
        configs.len(),
        2,
        "full arguments, not rendered flags, are the grouping key"
    );
    assert_eq!(configs[0].flags, configs[1].flags);
    let json = serde_json::to_string(&configs).unwrap();
    assert!(!json.contains("first-secret") && !json.contains("second-secret"));
    assert_ne!(
        config_hash("shell", &["first-secret".into()], "none"),
        config_hash("shell", &["second-secret".into()], "none")
    );
}

#[test]
fn grouping_retains_scope_metadata_and_is_stable_for_reordered_inputs() {
    let first = configurations(&[input("z", "b", "same"), input("a", "a", "same")]);
    let second = configurations(&[input("a", "a", "same"), input("z", "b", "same")]);
    assert_eq!(first, second);
    assert_eq!(first.len(), 1);
    assert_eq!(
        first[0]
            .agents
            .iter()
            .map(|a| a.scope.as_str())
            .collect::<Vec<_>>(),
        ["a", "z"]
    );
    assert_eq!(first[0].model.as_deref(), Some("model"));
    assert_eq!(first[0].model_source.as_deref(), Some("args"));
    assert!(!first[0].pinned);
}

#[test]
fn the_benchmark_owner_preserves_and_decodes_l4s_opaque_legacy_reference() {
    let origin = BenchOrigin {
        bench_run_id: "r".into(),
        case_id: "c".into(),
        agent: "a".into(),
        attempt: 2,
        ..Default::default()
    };
    let reference: factory_process::origin::OriginRef = origin.clone().into();
    assert_eq!(
        serde_json::to_value(&reference).unwrap(),
        serde_json::to_value(&origin).unwrap()
    );
    assert_eq!(BenchOrigin::try_from(&reference).unwrap(), origin);
    assert!(
        BenchOrigin::try_from(&factory_process::origin::OriginRef::opaque("unsupported")).is_err()
    );
    let snapshot = derive_config("shell", &["--api-key".into(), "private".into()], "none");
    assert!(!serde_json::to_string(&snapshot)
        .unwrap()
        .contains("private"));
}

/// One start after another is the L5 owner's own work -- the plan, the store
/// write and the results table, from the assurance crate alone.
#[tokio::test]
async fn the_benchmark_owner_adds_an_agent_to_a_version_without_the_upper_facade() {
    let store = BenchStore::in_memory().unwrap();
    let mut dataset = Dataset::new("demo", None);
    dataset.cases =
        serde_json::from_value(serde_json::json!([{"id": "c1", "title": "c1", "scope": "s"}]))
            .unwrap();
    let now = chrono::Utc::now();
    for (id, agent, verdict) in [("one", "x", Verdict::Fail), ("two", "y", Verdict::Pass)] {
        let mut run = store
            .version("demo", 0)
            .await
            .unwrap()
            .unwrap_or_else(|| BenchRun::of_version("run".into(), &dataset, now));
        run.freeze(&dataset, &dataset.cases, &Default::default());
        let config = derive_config("shell", &["--model".into(), agent.into()], "none");
        let wanted = vec![WantedCell {
            case_id: "c1".into(),
            agent: agent.into(),
            config: Ok(config),
        }];
        let cells = plan_cells(&run, wanted, 1);
        let addition = BenchAddition {
            id: id.into(),
            agents: vec![agent.into()],
            attempts_per_case: 1,
            concurrency: 1,
            note: None,
            status: BenchRunStatus::Running,
            started_at: now,
            ended_at: None,
        };
        let mut started = run.add(addition, &cells, &Default::default(), now, || {
            format!("{id}-a1")
        });
        started[0].verdict = Some(verdict);
        store.put_run_with(&run, &started).await.unwrap();
    }
    let run = store.get_run("run").await.unwrap().unwrap();
    assert_eq!(run.agents(), ["x", "y"]);
    let rates: Vec<_> = run
        .results()
        .iter()
        .map(|r| (r.agents[0].clone(), r.resolve_rate))
        .collect();
    assert_eq!(
        rates,
        [("y".to_string(), Some(1.0)), ("x".to_string(), Some(0.0))]
    );
}
