//! Made-up agents only. A host that stands in a log here must never come out.
use super::*;
use factory_kernel::{ObservedServiceAccess, ObservedTransport, SandboxServiceCapture};

fn now() -> DateTime<Utc> {
    "2027-03-31T12:00:00Z".parse().unwrap()
}

fn days_ago(days: i64) -> DateTime<Utc> {
    now() - TimeDelta::days(days)
}

fn outside(agent: &str, harness: &str, own: OwnLimits) -> Declared {
    Declared {
        scope: "demo".into(),
        agent: agent.into(),
        sandbox: Sandbox::None,
        limits: None,
        running: vec![Running {
            instances: vec![1],
            harness: harness.into(),
            own,
        }],
    }
}

fn boxed(agent: &str) -> Declared {
    Declared {
        sandbox: Sandbox::Openshell,
        limits: Some(SandboxLimits {
            host_entries: 2,
            uploads: true,
            folders: Some((1, 2)),
            credentials: 1,
        }),
        ..outside(
            agent,
            "claude-code",
            OwnLimits {
                files: OwnLimit::Off,
                tools: OwnLimit::Off,
            },
        )
    }
}

fn used(grant: Grant, held_days: i64, allowed: u64, refused: u64) -> GrantUse {
    GrantUse {
        grant: Some(grant),
        held_since: (held_days > 0).then(|| days_ago(held_days)),
        allowed,
        refused,
        last_allowed: (allowed > 0).then(|| days_ago(1)),
        last_refused: (refused > 0).then(|| days_ago(2)),
    }
}

fn uses(agent: &str, role_home: RoleHome, grants: Vec<GrantUse>) -> AgentGrantUse {
    AgentGrantUse {
        scope: "demo".into(),
        agent: agent.into(),
        role: "clerk".into(),
        role_home,
        watched_since: days_ago(60),
        grants,
    }
}

fn written() -> RoleHome {
    RoleHome::Written("the scope `demo`".into())
}

fn told(
    agents: &[Declared],
    grants: Vec<AgentGrantUse>,
    evidence: &[SandboxServiceEvidenceFact],
) -> AccessReport {
    let grants = GrantUseFact {
        from: days_ago(30),
        agents: grants,
    };
    report(Given {
        at: now(),
        agents,
        grants: &grants,
        evidence,
    })
}

fn access(target: &str, disposition: AccessDisposition, minute: i64) -> ObservedServiceAccess {
    ObservedServiceAccess {
        at: days_ago(1) + TimeDelta::minutes(minute),
        transport: ObservedTransport::Network,
        target: target.into(),
        disposition,
        process: Some("/usr/bin/curl".into()),
        policy: None,
        reason: None,
    }
}

fn capture(
    agent: &str,
    run: &str,
    days: i64,
    accesses: Vec<ObservedServiceAccess>,
) -> SandboxServiceCapture {
    SandboxServiceCapture {
        id: format!("{run}-{days}"),
        run_id: run.into(),
        task_id: "t".into(),
        agent: agent.into(),
        sandbox: "box".into(),
        captured_at: days_ago(days) + TimeDelta::hours(1),
        source: "openshell".into(),
        partial: true,
        accesses,
        issue: None,
    }
}

fn evidence(captures: Vec<SandboxServiceCapture>) -> SandboxServiceEvidenceFact {
    SandboxServiceEvidenceFact {
        scope: "demo".into(),
        captures,
        findings: Vec::new(),
    }
}

fn of(report: &AccessReport, area: Area) -> Vec<&AccessRow> {
    report.rows.iter().filter(|row| row.area == area).collect()
}

/// The nine cells of the issue's table, each by name.
#[test]
fn every_cell_of_the_table_has_its_assessment() {
    use Happened::{No, Unknown, Yes};
    for (limit, happened, expected) in [
        (Limit::Allowed, Yes, Assessment::InOrder),
        (Limit::Allowed, No, Assessment::MoreThanNeeded),
        (Limit::Allowed, Unknown, Assessment::Unknown),
        (Limit::Forbidden, Yes, Assessment::AttemptRefused),
        (Limit::Forbidden, No, Assessment::Quiet),
        (Limit::Forbidden, Unknown, Assessment::AttemptsNotSeen),
        (Limit::Nothing, Yes, Assessment::Gap),
        (Limit::Nothing, No, Assessment::OpenRisk),
        (Limit::Nothing, Unknown, Assessment::Blind),
    ] {
        assert_eq!(
            assess(limit, happened),
            expected,
            "{limit:?} and {happened:?}"
        );
    }
    for happened in [Yes, No, Unknown] {
        assert_eq!(
            assess(Limit::NotKnown, happened),
            Assessment::Unknown,
            "a limit nobody knows says nothing either way"
        );
    }
}

#[test]
fn outside_a_sandbox_nobody_limits_the_network_and_the_row_says_so() {
    let report = told(
        &[outside("keeper", "claude-code", OwnLimits::default())],
        vec![],
        &[],
    );
    let rows = of(&report, Area::Network);
    assert_eq!(rows.len(), 1);
    let row = rows[0];
    assert_eq!(
        (row.limit, row.by, row.happened),
        (Limit::Nothing, Enforcer::Nobody, Happened::Unknown)
    );
    assert_eq!(row.assessment, Assessment::Blind);
    assert!(!row.what.is_empty() && row.why.is_some(), "{row:?}");
}

#[test]
fn a_sandbox_that_is_only_declared_enforces_nothing() {
    let mut agent = outside("keeper", "pi", OwnLimits::default());
    agent.sandbox = Sandbox::Docker;
    let report = told(&[agent], vec![], &[]);
    let row = of(&report, Area::Network)[0];
    assert_eq!((row.limit, row.by), (Limit::Nothing, Enforcer::Nobody));
    assert!(
        row.what.contains("`sandbox: docker` is declared"),
        "{}",
        row.what
    );
}

#[test]
fn a_sandboxed_agent_shows_the_reached_and_the_refused_host_from_the_sandbox() {
    let seen = vec![
        access("api.example.test:443", AccessDisposition::Allowed, 1),
        access("api.example.test:443", AccessDisposition::Allowed, 2),
        access("elsewhere.example.test:443", AccessDisposition::Denied, 3),
        access("third.example.test:443", AccessDisposition::Blocked, 4),
    ];
    // The same log read twice while the run went on, and another agent's.
    let facts = [evidence(vec![
        capture("builder", "r1", 1, seen[..2].to_vec()),
        capture("builder", "r1", 0, seen.clone()),
        capture(
            "other",
            "r2",
            0,
            vec![access(
                "other.example.test:443",
                AccessDisposition::Denied,
                5,
            )],
        ),
    ])];
    let report = told(&[boxed("builder")], vec![], &facts);
    let rows = of(&report, Area::Network);
    assert_eq!(rows.len(), 2);
    let (allowed, refused) = (rows[0], rows[1]);
    assert_eq!(
        (allowed.limit, allowed.by, allowed.happened),
        (Limit::Allowed, Enforcer::Sandbox, Happened::Yes)
    );
    assert_eq!(
        (allowed.count, allowed.hosts, allowed.runs),
        (Some(2), Some(1), Some(1)),
        "an entry read twice is one"
    );
    assert_eq!(allowed.assessment, Assessment::InOrder);
    assert_eq!(
        (refused.limit, refused.by, refused.happened),
        (Limit::Forbidden, Enforcer::Sandbox, Happened::Yes)
    );
    assert_eq!((refused.count, refused.hosts), (Some(2), Some(2)));
    assert_eq!(refused.assessment, Assessment::AttemptRefused);
    assert_eq!(allowed.what, "Only 2 hosts and patterns in its policy, the hosts its credentials are for, Factory itself");
    for row in rows {
        assert_eq!(row.source, Some(Source::SandboxLog));
        assert!(row.since.is_some() && row.until.is_some());
    }
    let said = serde_json::to_string(&report).unwrap();
    for name in ["example.test", "/usr/bin/curl"] {
        assert!(!said.contains(name), "no name may come out: {said}");
    }
}

#[test]
fn what_a_sandbox_log_does_not_have_is_unknown_and_never_unused() {
    let row_of = |facts: &[SandboxServiceEvidenceFact], n: usize| {
        of(&told(&[boxed("builder")], vec![], facts), Area::Network)[n].clone()
    };

    let never = row_of(&[], 0);
    assert_eq!(
        (never.happened, never.assessment, never.source),
        (Happened::Unknown, Assessment::Unknown, None)
    );
    assert!(never.why.unwrap().contains("no sandbox log"));

    let only_allowed = [evidence(vec![capture(
        "builder",
        "r1",
        0,
        vec![access("a.example.test:443", AccessDisposition::Allowed, 1)],
    )])];
    let refused = row_of(&only_allowed, 1);
    assert_eq!(
        (refused.happened, refused.assessment),
        (Happened::Unknown, Assessment::AttemptsNotSeen)
    );
    assert!(refused.why.unwrap().contains("not complete"));

    let mut broken = capture("builder", "r1", 0, vec![]);
    broken.issue = Some("the log could not be read".into());
    assert_eq!(
        row_of(&[evidence(vec![broken])], 0).why.as_deref(),
        Some("the log could not be read")
    );

    let old = [evidence(vec![capture(
        "builder",
        "r1",
        31,
        vec![access("a.example.test:443", AccessDisposition::Allowed, 1)],
    )])];
    assert_eq!(
        row_of(&old, 0).happened,
        Happened::Unknown,
        "older than the days that count"
    );
}

#[test]
fn what_no_observer_says_stays_unknown_for_every_agent() {
    let agents = [
        boxed("builder"),
        outside(
            "keeper",
            "pi",
            OwnLimits {
                files: OwnLimit::Off,
                tools: OwnLimit::Off,
            },
        ),
    ];
    let report = told(&agents, vec![], &[]);
    for area in [Area::Files, Area::Databases, Area::Secrets, Area::Tools] {
        let rows = of(&report, area);
        assert_eq!(rows.len(), 2, "{area:?}");
        for row in rows {
            assert_eq!(row.happened, Happened::Unknown, "{row:?}");
            assert!(
                row.why.is_some() && row.source.is_none() && row.suggestion.is_none(),
                "{row:?}"
            );
        }
    }
    let by = |area, n: usize| {
        (
            of(&report, area)[n].limit,
            of(&report, area)[n].by,
            of(&report, area)[n].assessment,
        )
    };
    for area in [Area::Files, Area::Databases, Area::Secrets] {
        assert_eq!(
            by(area, 0),
            (Limit::Allowed, Enforcer::Sandbox, Assessment::Unknown),
            "{area:?}"
        );
        assert_eq!(
            by(area, 1),
            (Limit::Nothing, Enforcer::Nobody, Assessment::Blind),
            "{area:?}"
        );
    }
    assert_eq!(
        by(Area::Tools, 0),
        (Limit::Nothing, Enforcer::Nobody, Assessment::Blind),
        "a sandbox limits no tool"
    );
    assert!(
        report.missing.iter().any(|m| m.what == "observer"),
        "{:?}",
        report.missing
    );
}

#[test]
fn a_programs_own_mode_is_named_and_an_unsaid_one_is_not_called_nobody() {
    let plan = OwnLimits {
        files: OwnLimit::Mode("plan"),
        tools: OwnLimit::Mode("plan"),
    };
    let report = told(
        &[
            outside("reader", "claude-code", plan),
            outside("other", "claude-code", OwnLimits::default()),
        ],
        vec![],
        &[],
    );
    let rows = of(&report, Area::Tools);
    assert_eq!(
        (rows[0].limit, rows[0].by),
        (Limit::Allowed, Enforcer::Program)
    );
    assert!(rows[0].what.contains("`plan`"), "{}", rows[0].what);
    assert_eq!(
        (rows[1].limit, rows[1].by, rows[1].assessment),
        (Limit::NotKnown, Enforcer::Program, Assessment::Unknown)
    );
}

#[test]
fn instances_that_run_differently_have_a_row_each_and_alike_ones_share_one() {
    let mut agent = outside(
        "keeper",
        "claude-code",
        OwnLimits {
            files: OwnLimit::Mode("auto"),
            tools: OwnLimit::Mode("auto"),
        },
    );
    agent.running[0].instances = vec![1, 3];
    agent.running.push(Running {
        instances: vec![2],
        harness: "pi".into(),
        own: OwnLimits {
            files: OwnLimit::Off,
            tools: OwnLimit::Off,
        },
    });
    let report = told(&[agent.clone()], vec![], &[]);
    let tools = of(&report, Area::Tools);
    assert_eq!(
        tools
            .iter()
            .map(|row| (row.instances.clone(), row.by))
            .collect::<Vec<_>>(),
        [(vec![1, 3], Enforcer::Program), (vec![2], Enforcer::Nobody)]
    );
    assert_eq!(of(&report, Area::Network).len(), 1);

    agent.running.truncate(1);
    let report = told(&[agent], vec![], &[]);
    assert!(
        of(&report, Area::Tools)[0].instances.is_empty(),
        "nothing to tell apart"
    );
}

#[test]
fn grants_that_were_used_and_not_used_and_refused_are_three_rows() {
    let lines = vec![
        used(Grant::TaskEdit, 60, 5, 0),
        used(Grant::TaskReport, 60, 7, 2),
        used(Grant::DeployPublish, 60, 0, 0),
        used(Grant::TaskDelete, 0, 0, 3),
        GrantUse {
            grant: None,
            refused: 1,
            last_refused: Some(days_ago(4)),
            ..used(Grant::TaskRun, 0, 0, 0)
        },
    ];
    let report = told(
        &[outside("clerk", "pi", OwnLimits::default())],
        vec![uses("clerk", written(), lines)],
        &[],
    );
    let rows = of(&report, Area::Grants);
    assert_eq!(
        rows.iter()
            .map(|row| (row.limit, row.happened, row.assessment, row.count))
            .collect::<Vec<_>>(),
        [
            (Limit::Allowed, Happened::Yes, Assessment::InOrder, Some(12)),
            (
                Limit::Allowed,
                Happened::No,
                Assessment::MoreThanNeeded,
                None
            ),
            (
                Limit::Forbidden,
                Happened::Yes,
                Assessment::AttemptRefused,
                Some(6)
            ),
        ]
    );
    for row in &rows {
        assert_eq!(
            (row.by, row.source),
            (Enforcer::Factory, Some(Source::FactoryCheck))
        );
        assert_eq!(
            row.since,
            Some(days_ago(30)),
            "counted from there, though it was watched longer"
        );
    }
    let suggestion = rows[1].suggestion.as_deref().unwrap();
    for part in [
        "deploy.publish",
        "30 days",
        "take it away",
        "the scope `demo`",
    ] {
        assert!(suggestion.contains(part), "{part}: {suggestion}");
    }
    let refused: Vec<_> = rows[2]
        .grants
        .iter()
        .map(|line| (line.grant, line.count))
        .collect();
    assert_eq!(
        refused,
        [
            (Some(Grant::TaskReport), 2),
            (Some(Grant::TaskDelete), 3),
            (None, 1)
        ]
    );
}

#[test]
fn a_grant_held_for_too_short_is_unknown_and_suggests_nothing() {
    for (held, expected) in [(29, Assessment::Unknown), (30, Assessment::MoreThanNeeded)] {
        let report = told(
            &[outside("clerk", "pi", OwnLimits::default())],
            vec![uses(
                "clerk",
                written(),
                vec![used(Grant::TaskRun, held, 0, 0)],
            )],
            &[],
        );
        let row = of(&report, Area::Grants)[0];
        assert_eq!(row.assessment, expected, "held for {held} days");
        assert_eq!(
            row.suggestion.is_some(),
            expected == Assessment::MoreThanNeeded
        );
        assert_eq!(row.why.is_some(), expected == Assessment::Unknown);
    }
}

#[test]
fn nobody_refused_is_quiet_because_factory_sees_every_request() {
    let report = told(
        &[outside("clerk", "pi", OwnLimits::default())],
        vec![uses(
            "clerk",
            written(),
            vec![used(Grant::TaskRun, 60, 1, 0)],
        )],
        &[],
    );
    let row = of(&report, Area::Grants)[1];
    assert_eq!(
        (row.limit, row.happened, row.assessment, row.count),
        (Limit::Forbidden, Happened::No, Assessment::Quiet, None)
    );
}

#[test]
fn a_suggestion_says_what_stands_in_its_way() {
    let agents = [
        outside("clerk", "pi", OwnLimits::default()),
        outside("second", "pi", OwnLimits::default()),
    ];
    let suggestion = |home: RoleHome, second_used: u64| {
        let grants = vec![
            uses(
                "clerk",
                home.clone(),
                vec![
                    used(Grant::TaskRun, 60, 0, 0),
                    used(Grant::TaskEdit, 60, 0, 0),
                ],
            ),
            uses(
                "second",
                home,
                vec![used(Grant::TaskRun, 60, second_used, 0)],
            ),
        ];
        of(&told(&agents, grants, &[]), Area::Grants)[0]
            .suggestion
            .clone()
            .unwrap()
    };
    assert!(suggestion(RoleHome::BuiltIn, 0).contains("is built in and stays as it is"));
    let shared = suggestion(written(), 4);
    assert!(
        shared.contains("Other agents with the role `clerk` used task.run,"),
        "{shared}"
    );
    let alone = suggestion(written(), 0);
    assert!(
        alone.contains("gives them, written in the scope `demo`"),
        "{alone}"
    );
    assert!(alone.contains("asked Factory for nothing else"), "{alone}");
}

#[test]
fn a_suggestion_about_many_grants_names_the_first_and_counts_the_rest() {
    let of_first = |n: usize| {
        let lines = Grant::ALL
            .into_iter()
            .take(n)
            .map(|grant| used(grant, 60, 0, 0))
            .collect();
        let report = told(
            &[outside("clerk", "pi", OwnLimits::default())],
            vec![uses("clerk", written(), lines)],
            &[],
        );
        let row = of(&report, Area::Grants)[0];
        assert_eq!(row.grants.len(), n, "the row has them all");
        row.suggestion.clone().unwrap()
    };
    assert!(of_first(5).starts_with(
        "task.create, task.edit, task.delete, task.run, task.cancel not used in 30 days"
    ));
    assert!(of_first(32)
        .starts_with("task.create, task.edit, task.delete and 29 more not used in 30 days"));
}

#[test]
fn an_agent_whose_role_is_defined_nowhere_is_refused_everything() {
    let report = told(
        &[outside("clerk", "pi", OwnLimits::default())],
        vec![uses(
            "clerk",
            RoleHome::Nowhere,
            vec![used(Grant::TaskEdit, 0, 0, 1)],
        )],
        &[],
    );
    let rows = of(&report, Area::Grants);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].what.contains("no role `clerk` is defined"),
        "{}",
        rows[0].what
    );
}

#[test]
fn an_instance_without_agents_has_nothing_to_say() {
    assert_eq!(
        told(&[], vec![], &[]),
        AccessReport {
            at: now(),
            rows: vec![],
            missing: vec![]
        }
    );
}
