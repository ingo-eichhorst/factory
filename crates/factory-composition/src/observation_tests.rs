use super::*;
use factory_environment::observer::SessionHints;
use factory_kernel::session_usage::HarnessUsage;
use factory_kernel::ScopeNode;

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}

fn session(handle: &str) -> ObservedSession {
    ObservedSession {
        runtime: "herdr".into(),
        handle: handle.into(),
        harness: Some("claude".into()),
        state: ObservedState::Working,
        since: Some(StateSince {
            at: now(),
            at_least: true,
        }),
        cwd: Some("/acme/projects/demo".into()),
        programs_in: Vec::new(),
        owner: None,
        hints: None,
    }
}

fn labelled(handle: &str, system: &str, scope: &str, agent: &str) -> ObservedSession {
    let owner = SessionOwner {
        system: Some(system.into()),
        scope: Some(scope.into()),
        agent: Some(agent.into()),
        run: Some("r9".into()),
    };
    ObservedSession {
        owner: Some(owner),
        ..session(handle)
    }
}

fn record(handle: &str, agent: &str) -> Recorded {
    Recorded {
        session: SessionRef {
            runtime: "herdr".into(),
            handle: handle.into(),
            meta: Default::default(),
        },
        scope: "demo".into(),
        agent: agent.into(),
        instance: None,
        run: Some("r1".into()),
        task: Some("t1".into()),
        task_title: Some("Sort the shelves".into()),
        sandboxed: true,
    }
}

/// What a test gives; the rest is an instance with two scopes and one agent
/// in `demo`.
#[derive(Default)]
struct With {
    sessions: Option<Vec<ObservedSession>>,
    recorded: Vec<Recorded>,
    readings: BTreeMap<String, Reading>,
    asking: BTreeSet<String>,
    sees: Option<String>,
}

impl With {
    fn sessions(sessions: impl Into<Vec<ObservedSession>>) -> Self {
        Self {
            sessions: Some(sessions.into()),
            ..Self::default()
        }
    }

    fn report(self) -> ObservationReport {
        report(Given {
            at: now(),
            sessions: match self.sessions {
                Some(sessions) => Observed::known("herdr", sessions),
                None => Observed::unknown("none", "no session observer is configured"),
            },
            sees: self.sees,
            recorded: &self.recorded,
            declared: &[("demo".to_string(), "builder".to_string())].into(),
            folders: &[
                ("acme".into(), "/acme".into()),
                ("demo".into(), "/acme/projects/demo".into()),
            ],
            readings: &self.readings,
            asking: &self.asking,
        })
    }
}

fn used(usage: SessionUsage) -> Reading {
    Reading {
        at: now(),
        usage: Observed::known("usage.fixture", usage),
    }
}

/// One conversation, as the observer's contract has it on the wire.
fn entry(model: &str, tokens: Option<u64>, usd: Option<f64>) -> HarnessUsage {
    serde_json::from_value(serde_json::json!({
        "session_id": "s", "model": model,
        "tokens": { "input": tokens, "output": 0, "cache_read": 0, "cache_write": 0 },
        "cost": { "usd": usd },
    }))
    .unwrap()
}

#[test]
fn the_record_decides_whose_a_session_is_and_not_its_label() {
    let out = With {
        recorded: vec![record("p1", "reviewer")],
        ..With::sessions([labelled("p1", "factory", "demo", "builder")])
    }
    .report();
    let row = &out.live[0];
    assert_eq!(
        (row.agent.as_deref(), row.run.as_deref(), row.owner_from),
        (Some("reviewer"), Some("r1"), Some(OwnerFrom::Record))
    );
    assert_eq!(
        (row.task.as_deref(), row.sandboxed),
        (Some("t1"), Some(true))
    );
    assert!(out.unassigned.is_empty());
}

#[test]
fn a_label_alone_makes_a_session_live_only_for_an_agent_that_is_declared() {
    let out = With::sessions([
        labelled("p1", "factory", "demo", "builder"),
        labelled("p2", "factory", "demo", "nobody"),
        labelled("p3", "other", "demo", "builder"),
        session("p4"),
    ])
    .report();
    assert_eq!(
        out.live
            .iter()
            .map(|r| r.handle.as_str())
            .collect::<Vec<_>>(),
        ["p1"]
    );
    assert_eq!(
        (out.live[0].owner_from, out.live[0].sandboxed),
        (Some(OwnerFrom::Label), None),
        "the row says it is a hint"
    );
    let unassigned: Vec<_> = out
        .unassigned
        .iter()
        .map(|r| (r.handle.as_str(), r.claims.is_some()))
        .collect();
    assert_eq!(unassigned, [("p2", true), ("p3", true), ("p4", false)]);
}

#[test]
fn an_unassigned_session_is_found_under_the_deepest_scope_it_works_in() {
    let deep = session("p1");
    let root = ObservedSession {
        cwd: Some("/acme/projects/demo-two".into()),
        ..session("p2")
    };
    let outside = ObservedSession {
        cwd: Some("/elsewhere".into()),
        ..session("p3")
    };
    let out = With::sessions([deep, root, outside]).report();
    let scope = |handle: &str| {
        out.unassigned
            .iter()
            .find(|r| r.handle == handle)
            .unwrap()
            .scope
            .clone()
    };
    assert_eq!(
        (scope("p1").as_deref(), scope("p2").as_deref(), scope("p3")),
        (Some("demo"), Some("acme"), None)
    );

    let node = |name: &str, path: &str| ScopeNode {
        name: name.into(),
        path: path.into(),
    };
    let tree = ScopeTree {
        scopes: vec![node("acme", "."), node("demo", "projects/demo")],
    };
    let shown = |scope: Option<&str>| out.clone().narrow(&tree, scope).unwrap().unassigned.len();
    assert_eq!(
        (shown(None), shown(Some("acme")), shown(Some("demo"))),
        (3, 2, 1)
    );
    assert!(out.clone().narrow(&tree, Some("gone")).is_err());
}

#[test]
fn irrlichts_labels_come_first_and_each_figure_says_who_said_it() {
    let hints = SessionHints {
        by: "irrlicht".into(),
        state: Some(ObservedState::Blocked),
        reason: Some("permission_prompt".into()),
        since: Some(now()),
        cost_usd: Some(2.0),
        quota_used_percent: Some(40.0),
        ..Default::default()
    };
    let with = With {
        readings: [(
            "p1".to_string(),
            used(SessionUsage {
                sessions: vec![entry("m-large", Some(500), Some(1.0))],
                ..SessionUsage::nothing()
            }),
        )]
        .into(),
        ..With::sessions([ObservedSession {
            hints: Some(hints),
            ..session("p1")
        }])
    };
    let out = with.report();
    let row = &out.unassigned[0];
    assert_eq!(
        (row.state, row.reason.as_deref()),
        (ObservedState::Blocked, Some("permission_prompt"))
    );
    assert_eq!(
        row.since,
        Some(StateSince {
            at: now(),
            at_least: false
        })
    );
    assert_eq!(
        (row.cost_usd, row.tokens, row.quota_used_percent),
        (Some(2.0), Some(500), Some(40.0))
    );
    let from = |what: &str| row.from[what].as_str();
    assert_eq!(
        (
            from("state"),
            from("cost"),
            from("quota"),
            from("tokens"),
            from("model")
        ),
        (
            "irrlicht",
            "irrlicht",
            "irrlicht",
            "usage.fixture",
            "usage.fixture"
        )
    );
    assert!(
        !out.missing.iter().any(|m| m.what == "hints"),
        "one session has them"
    );
}

#[test]
fn a_sum_with_an_unknown_part_is_at_least_that_and_never_zero() {
    let read = |entries: Vec<HarnessUsage>| {
        let readings = [(
            "p1".to_string(),
            used(SessionUsage {
                sessions: entries,
                ..SessionUsage::nothing()
            }),
        )]
        .into();
        With {
            readings,
            ..With::sessions([session("p1")])
        }
        .report()
        .unassigned
        .remove(0)
    };
    let row = read(vec![
        entry("a", Some(100), Some(1.0)),
        entry("b", None, None),
        entry("a", Some(1), None),
    ]);
    assert_eq!(
        (row.tokens, row.cost_usd, row.models),
        (Some(101), Some(1.0), vec!["a".to_string(), "b".into()])
    );
    assert_eq!(row.at_least, ["tokens", "cost"]);
    let row = read(vec![serde_json::from_value(
        serde_json::json!({ "session_id": "s" }),
    )
    .unwrap()]);
    assert_eq!((row.tokens, row.cost_usd), (None, None));
    assert_eq!(row.unknown["cost"], "nothing was reported");
    assert!(row.at_least.is_empty());
}

#[test]
fn the_fullest_window_that_still_runs_is_the_quota() {
    let window = |used: f64, resets: i64| serde_json::json!({ "used_percent": used, "resets_at": (now() + chrono::TimeDelta::hours(resets)).to_rfc3339() });
    let mut limited = entry("a", Some(1), Some(1.0));
    let windows = [window(20.0, 3), window(70.0, 48), window(99.0, -1)];
    limited.rate_limit =
        Some(serde_json::from_value(serde_json::json!({ "windows": windows })).unwrap());
    let readings = [(
        "p1".to_string(),
        used(SessionUsage {
            sessions: vec![limited],
            ..SessionUsage::nothing()
        }),
    )]
    .into();
    let row = With {
        readings,
        ..With::sessions([session("p1")])
    }
    .report()
    .unassigned
    .remove(0);
    assert_eq!(
        (row.quota_used_percent, row.quota_resets_at),
        (Some(70.0), Some(now() + chrono::TimeDelta::hours(48)))
    );
}

#[test]
fn what_is_missing_is_said_with_its_reason() {
    let why = Reading {
        at: now(),
        usage: Observed::unknown("herdr", "no usage plugin is linked"),
    };
    let out = With {
        readings: [("p1".to_string(), why.clone()), ("p2".to_string(), why)].into(),
        asking: ["p3".to_string()].into(),
        sees: Some("sessions in herdr's panes".into()),
        ..With::sessions([
            session("p1"),
            session("p2"),
            session("p3"),
            ObservedSession {
                harness: None,
                ..session("p4")
            },
        ])
    }
    .report();
    assert_eq!(
        out.missing
            .iter()
            .map(|m| m.what.as_str())
            .collect::<Vec<_>>(),
        ["elsewhere", "hints", "usage"]
    );
    assert!(out.missing[2].why.contains("no usage plugin is linked"));
    let unknown: Vec<_> = out
        .unassigned
        .iter()
        .map(|r| r.unknown["cost"].as_str())
        .collect();
    assert_eq!(
        unknown,
        [
            "no usage plugin is linked",
            "no usage plugin is linked",
            "it is being asked",
            "no agent was seen in it"
        ]
    );
}

#[test]
fn usage_is_not_called_unknown_where_a_label_says_it() {
    let missing = |hints: SessionHints| {
        let why = Reading {
            at: now(),
            usage: Observed::unknown("herdr", "no usage plugin is linked"),
        };
        let out = With {
            readings: [("p1".to_string(), why)].into(),
            ..With::sessions([ObservedSession {
                hints: Some(hints),
                ..session("p1")
            }])
        }
        .report();
        out.missing.into_iter().map(|m| m.why).collect::<Vec<_>>()
    };
    let by = || SessionHints {
        by: "irrlicht".into(),
        ..Default::default()
    };
    assert_eq!(
        missing(SessionHints {
            cost_usd: Some(1.0),
            ..by()
        }),
        ["Model, tokens, cost and quota are unknown where no label says them: no usage plugin is linked."]
    );
    assert_eq!(
        missing(SessionHints {
            state: Some(ObservedState::Idle),
            ..by()
        }),
        ["Model, tokens, cost and quota are unknown: no usage plugin is linked."]
    );
}

#[test]
fn without_an_observer_factorys_own_sessions_are_still_listed() {
    let out = With {
        recorded: vec![record("p1", "builder")],
        ..With::default()
    }
    .report();
    assert_eq!(
        (out.live.len(), out.unassigned.len(), out.live[0].state),
        (1, 0, ObservedState::Unknown)
    );
    assert_eq!(
        out.live[0].unknown["state"],
        "no session observer is configured"
    );
    assert_eq!(out.missing.len(), 1);
    assert!(out.missing[0]
        .why
        .contains("no session observer is configured"));
}
