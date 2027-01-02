//! What a budget does to the work it covers, on a real dispatch over a
//! runtime that opens nothing and an observer that says what the test sets.
use super::*;
use factory_core::adapter::{
    AgentRuntime, Observer, RuntimeStatus, StartRequest, TaskStore, UpstreamOutput,
};
use factory_core::config::{Config, DaemonConfig, Factory, HarnessHealthConfig, Instance, Scope};
use factory_core::protocol::{Envelope, Payload, Request, Response};
use factory_core::run::NewRun;
use factory_core::task::{NewTask, RetryPolicy, Schedule, SessionRef, TaskReport};
use factory_core::usage::{
    HarnessUsage, RunUsage, SessionUsage, TokenCounts, UsageCost, UsageSnapshot, UsageState,
};
use factory_direction::budget;
use factory_kernel::CostGroupBy;
use factory_plugins::{Registry, SqliteStore};
use factory_process::owner_messages as om;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// What `demo` may use in a month; a run counts at its list price.
const HOLDS: &str = "version: 1\nscopes:\n  demo-id: { monthly_usd: 5, on_exceeded: hold }\n";
const REPORTS: &str = "version: 1\nscopes:\n  demo-id: { monthly_usd: 5 }\n";

/// Every session costs `cost` so far, or nobody knows.
#[derive(Default)]
struct Quiet {
    cost: Mutex<Option<f64>>,
    typed: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl AgentRuntime for Quiet {
    fn name(&self) -> &str {
        "quiet"
    }
    async fn start(&self, req: &StartRequest) -> Result<SessionRef> {
        Ok(SessionRef {
            runtime: "quiet".into(),
            handle: req.id.clone(),
            meta: Default::default(),
        })
    }
    async fn submit(&self, _: &SessionRef, text: &str) -> Result<()> {
        self.typed.lock().unwrap().push(text.to_string());
        Ok(())
    }
    fn takes_messages(&self, _: &SessionRef) -> bool {
        true
    }
    async fn status(&self, _: &SessionRef) -> Result<RuntimeStatus> {
        Ok(RuntimeStatus::Working)
    }
    async fn send_text(&self, _: &SessionRef, _: &str) -> Result<()> {
        Ok(())
    }
    async fn send_keys(&self, _: &SessionRef, _: &[String]) -> Result<()> {
        Ok(())
    }
    async fn read(&self, _: &SessionRef, _: u32) -> Result<String> {
        Ok(String::new())
    }
    async fn stop(&self, _: &SessionRef) -> Result<()> {
        Ok(())
    }
}

#[async_trait::async_trait]
impl Observer for Quiet {
    fn name(&self) -> &str {
        "quiet"
    }
    async fn usage(&self, session: &SessionRef) -> Result<Option<SessionUsage>> {
        Ok(self
            .cost
            .lock()
            .unwrap()
            .map(|usd| used(&session.handle, usd)))
    }
}

fn used(session: &str, usd: f64) -> SessionUsage {
    SessionUsage {
        schema: 1,
        handle: None,
        sampled_at: None,
        sessions: vec![HarnessUsage {
            session_id: session.into(),
            adapter: Some("shell".into()),
            model: Some("some-model".into()),
            tokens: TokenCounts {
                input: Some(1_000),
                output: Some(100),
                cache_read: Some(0),
                cache_write: Some(0),
            },
            cost: UsageCost {
                usd: Some(usd),
                pricing_source: Some("test".into()),
            },
            elapsed_seconds: None,
            active_seconds: None,
            subagents: Vec::new(),
            rate_limit: None,
            digest: None,
            unavailable: Default::default(),
        }],
    }
}

struct Rig {
    engine: Arc<Engine>,
    quiet: Arc<Quiet>,
    root: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// `demo`, `demo/child` below it and `other`, with `limits` as the file an
/// owner would write.
fn rig(limits: &str) -> Rig {
    let root = std::env::temp_dir().join(format!("factory-budget-hold-{}", uuid::Uuid::new_v4()));
    let scope = |id: &str, name: &str, path: &str| -> Scope {
        let path = root.join(path);
        std::fs::create_dir_all(&path).unwrap();
        let mut scope: Scope =
            serde_yaml_ng::from_str(&format!("id: {id}\nname: {name}\nruntime: quiet\n")).unwrap();
        scope.path = path;
        scope
    };
    let config = Config {
        instance: Instance {
            id: "test".into(),
            name: "test".into(),
        },
        daemon: DaemonConfig {
            power_assertion: false,
            session_observer: "quiet".into(),
            harness_health: HarnessHealthConfig {
                enabled: false,
                ..Default::default()
            },
            ..DaemonConfig::default()
        },
        scopes: vec![
            scope("demo-id", "demo", "demo"),
            scope("child-id", "child", "demo/child"),
            scope("other-id", "other", "other"),
        ],
        ..Default::default()
    };
    let quiet = Arc::new(Quiet::default());
    let mut registry = Registry::with_builtins();
    registry.add_runtime(quiet.clone(), "test");
    registry.add_observer(quiet.clone(), "test");
    let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
    let engine = Arc::new(Engine::new(
        Factory {
            root: root.clone(),
            config,
        },
        registry,
        store,
        PathBuf::from("factory"),
        Vec::new(),
    ));
    let rig = Rig {
        engine,
        quiet,
        root,
    };
    rig.limits(limits);
    rig
}

impl Rig {
    /// The owner writes the file. What was spent is read afresh, as it is
    /// half a minute later.
    fn limits(&self, text: &str) {
        let path = budget::catalogue_path(&self.root);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        self.half_a_minute_later();
    }

    fn half_a_minute_later(&self) {
        self.engine.l4.budgets.spent.lock().unwrap().clear();
    }

    async fn task_with(&self, scope: &str, title: &str, with: impl FnOnce(&mut NewTask)) -> Task {
        let mut new = NewTask {
            title: title.into(),
            instructions: "true".into(),
            scope: Some(scope.into()),
            agent: Some("shell".into()),
            worktree: Some(false),
            ..Default::default()
        };
        with(&mut new);
        self.engine.l4_service().create(new).await.unwrap()
    }

    async fn task(&self, scope: &str, title: &str) -> Task {
        self.task_with(scope, title, |_| {}).await
    }

    /// Somebody starts it: the run there is then, if one may start.
    async fn start(&self, task: &Task) -> Option<Run> {
        self.engine
            .l4_service()
            .start_run(&task.id, Trigger::Manual)
            .await;
        self.active(task).await
    }

    /// A run that has read nothing yet and whose agent has reported in.
    async fn at_work(&self, task: &Task, trigger: Trigger) -> Run {
        *self.quiet.cost.lock().unwrap() = Some(0.0);
        self.engine.l4_service().start_run(&task.id, trigger).await;
        let run = self.active(task).await.expect("it starts");
        self.report(&run, RunStatus::Running).await;
        run
    }

    async fn active(&self, task: &Task) -> Option<Run> {
        self.engine.l4.store.active_run(&task.id).await.unwrap()
    }

    async fn stored(&self, task: &Task) -> Task {
        self.engine.l4.store.get(&task.id).await.unwrap().unwrap()
    }

    async fn waits(&self, task: &Task) -> Option<BudgetWait> {
        self.stored(task)
            .await
            .slot_wait
            .and_then(|wait| wait.budget)
    }

    async fn sweep(&self) {
        self.engine.l4_service().recheck_capacity().await;
    }

    /// The journal of a task, or of anything else that has one.
    async fn said(&self, id: &str, kind: &str) -> Vec<TaskEntry> {
        self.engine
            .l4
            .store
            .entries(id, 100)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == kind)
            .collect()
    }

    /// A finished run of `scope` that cost `usd`, or that nobody measured.
    async fn spent(&self, scope: &str, usd: Option<f64>) {
        let task = self.task(scope, "earlier work").await;
        let new = NewRun {
            task_id: task.id,
            trigger: Trigger::Manual,
            agent: "shell".into(),
            adapter: "claude-code".into(),
            runtime: "elsewhere".into(),
            token: "tok".into(),
            queued_at: None,
            scheduled_for: None,
        };
        let store = &self.engine.l4.store;
        let run = store.create_run(&new).await.unwrap();
        // As a real one leaves it: every later reading works the usage of
        // all of them out again, from what was read then.
        let mut usage = RunUsage::unknown("nobody measured it", 0);
        if let Some(usd) = usd {
            for (point, cost) in [(SnapshotPoint::Dispatch, 0.0), (SnapshotPoint::RunEnd, usd)] {
                let snapshot = UsageSnapshot {
                    run_id: run.id.clone(),
                    task_id: run.task_id.clone(),
                    point,
                    at: Utc::now(),
                    runtime: "elsewhere".into(),
                    usage: Some(used(&run.id, cost)),
                    unknown: None,
                };
                store.append_usage(&snapshot).await.unwrap();
            }
            (usage.state, usage.reason, usage.cost_usd) = (UsageState::Known, None, Some(usd));
        }
        let patch = RunPatch {
            status: Some(RunStatus::Done),
            ended_at: Some(Utc::now()),
            usage: Some(usage),
            ..Default::default()
        };
        store.update_run(&run.id, &patch).await.unwrap();
        self.half_a_minute_later();
    }

    async fn report(&self, run: &Run, status: RunStatus) {
        let report = TaskReport {
            artifacts: Vec::new(),
            status: Some(status),
            message: Some("which one?".into()),
            result: Some("ok".into()),
            send_to: None,
            error: None,
            choice: None,
            estimate_seconds: None,
            token: run.token.clone(),
        };
        self.engine
            .l4_service()
            .report(&run.task_id, report)
            .await
            .unwrap();
    }

    async fn ask(&self, request: Request, token: Option<&str>) -> Response {
        self.engine
            .handle(Envelope {
                request,
                token: token.map(str::to_string),
            })
            .await
    }

    /// The owner releases one or the other.
    async fn release(
        &self,
        scope: Option<&str>,
        task: Option<&Task>,
        reason: Option<&str>,
    ) -> std::result::Result<BudgetRelease, String> {
        let request = Request::BudgetRelease {
            scope: scope.map(Into::into),
            task: task.map(|t| t.id.clone()),
            reason: reason.map(Into::into),
        };
        match self.ask(request, None).await {
            Response::Ok {
                data: Payload::BudgetReleased { release },
            } => Ok(release),
            Response::Error { message, .. } => Err(message),
            other => panic!("{other:?}"),
        }
    }

    async fn of_demo(&self) -> budget::ScopeBudget {
        let report = self
            .engine
            .l6_service()
            .budget_report(None, CostGroupBy::Scope, Utc::now())
            .await
            .unwrap();
        report
            .budgets
            .into_iter()
            .find(|b| b.id == "demo-id")
            .unwrap()
    }

    /// The run after another look at what the running ones cost.
    async fn checked(&self, run: &Run, cost: Option<f64>) -> Run {
        *self.quiet.cost.lock().unwrap() = cost;
        let l4 = self.engine.l4_service();
        l4.check_run_cost(&l4.require_run(&run.id).await.unwrap())
            .await;
        l4.require_run(&run.id).await.unwrap()
    }
}

// ================================================================== the hold

#[tokio::test]
async fn a_budget_holds_new_work_at_its_limit_and_over_it_and_not_before() {
    for (usd, held) in [(4.99, false), (5.0, true), (5.01, true)] {
        let rig = rig(HOLDS);
        rig.spent("demo", Some(usd)).await;
        let task = rig.task("demo", "new work").await;
        assert_eq!(rig.start(&task).await.is_none(), held, "{usd}");
        assert_eq!(rig.waits(&task).await.is_some(), held, "{usd}");
    }
}

/// The file every instance has today.
#[tokio::test]
async fn a_budget_that_does_not_say_hold_holds_nothing_however_much_is_spent() {
    let rig = rig(REPORTS);
    rig.spent("demo", Some(500.0)).await;
    let task = rig.task("demo", "new work").await;
    assert!(rig.start(&task).await.is_some());
    assert!(rig.said(&task.id, "budget_held").await.is_empty());
    assert!(
        rig.engine.l4.budgets.spent.lock().unwrap().is_empty(),
        "what was spent is not even asked"
    );
    let card = rig.of_demo().await;
    assert_eq!(
        (card.on_exceeded, card.hold, card.step),
        (budget::OnExceeded::Report, None, None)
    );
}

#[tokio::test]
async fn a_held_task_says_which_budget_holds_it_since_when_and_until_when() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(6.0)).await;
    let task = rig.task("demo", "new work").await;
    let before = Utc::now();
    assert!(rig.start(&task).await.is_none());

    let stored = rig.stored(&task).await;
    assert_eq!(
        (stored.status, stored.runs),
        (TaskStatus::Pending, 0),
        "it waits, and nothing failed"
    );
    let wait = stored.slot_wait.clone().unwrap();
    let month = Month::at(Utc::now()).unwrap();
    assert_eq!(
        wait.budget,
        Some(BudgetWait {
            id: "demo-id".into(),
            scope: "demo".into(),
            until: month.until
        })
    );
    assert!(wait.since >= before && wait.since <= Utc::now());
    let said = rig.said(&task.id, "budget_held").await;
    assert_eq!(said.len(), 1);
    assert!(
        said[0].message.contains("budget of demo"),
        "{}",
        said[0].message
    );

    // The sweep asks again on every tick; it is the same wait, said once.
    rig.sweep().await;
    rig.sweep().await;
    assert_eq!(rig.stored(&task).await.slot_wait, Some(wait));
    assert_eq!(rig.said(&task.id, "budget_held").await.len(), 1);

    // Starting it by hand is refused with the reason and the way out.
    let request = Request::TaskRun {
        id: task.id.clone(),
        reason: None,
        continue_run: false,
        override_wait: false,
    };
    let Response::Error { message, .. } = rig.ask(request, None).await else {
        panic!("it must not start")
    };
    assert!(
        message.contains("held by the budget of demo since")
            && message.contains("factory budget release --task"),
        "{message}"
    );

    // And the budget says how many wait for it.
    let hold = rig.of_demo().await.hold.unwrap();
    assert_eq!(
        (hold.waiting, hold.until, hold.released),
        (1, month.until, None)
    );
}

#[tokio::test]
async fn usage_nobody_knows_holds_nothing_and_the_figure_says_it_is_a_lower_bound() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(4.0)).await;
    assert!(!rig.of_demo().await.assessment.lower_bound);
    for _ in 0..20 {
        rig.spent("demo", None).await;
    }
    assert!(rig
        .start(&rig.task("demo", "new work").await)
        .await
        .is_some());
    let card = rig.of_demo().await;
    assert!(card.assessment.lower_bound);
    assert_eq!(card.hold, None);
}

#[tokio::test]
async fn a_run_that_is_going_when_the_limit_is_reached_finishes() {
    let rig = rig(HOLDS);
    let going = rig.task("demo", "going").await;
    let run = rig.start(&going).await.expect("nothing was spent yet");
    rig.spent("demo", Some(9.0)).await;
    assert!(rig
        .start(&rig.task("demo", "new work").await)
        .await
        .is_none());

    rig.sweep().await;
    rig.engine.l4_service().check_run_costs().await;
    assert_eq!(rig.active(&going).await.map(|r| r.id), Some(run.id.clone()));
    rig.report(&run, RunStatus::Done).await;
    assert_eq!(
        rig.engine
            .l4_service()
            .require_run(&run.id)
            .await
            .unwrap()
            .status,
        RunStatus::Done
    );
}

#[tokio::test]
async fn an_exempted_task_starts_and_what_it_costs_still_counts() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(9.0)).await;
    let backup = rig.task("demo", "backup").await;
    rig.limits(&format!("{HOLDS}exempt_tasks: [{}]\n", backup.id));
    let run = rig.start(&backup).await;
    assert!(run.is_some());
    assert!(
        rig.start(&rig.task("demo", "new work").await)
            .await
            .is_none(),
        "only the one it names"
    );
    assert!(rig.of_demo().await.spent.runs >= 2);
}

#[tokio::test]
async fn a_budget_covers_the_scopes_below_it_and_no_other() {
    let rig = rig(HOLDS);
    rig.spent("child", Some(6.0)).await;
    for (scope, held) in [("demo", true), ("child", true), ("other", false)] {
        let task = rig.task(scope, "new work").await;
        assert_eq!(rig.start(&task).await.is_none(), held, "{scope}");
        assert_eq!(
            rig.waits(&task).await.map(|wait| wait.scope),
            held.then(|| "demo".to_string()),
            "{scope}"
        );
    }
}

/// Without it a run that waits for a verdict or an answer would never finish,
/// and what the owner just decided would not be done.
#[tokio::test]
async fn what_serves_work_that_is_going_is_not_held() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(9.0)).await;
    let task = rig.task("demo", "small").await;
    // Only Factory itself may set these, so not when the task is created.
    let gate = |label: Option<&str>| {
        let mut task = task.clone();
        task.labels
            .extend(label.map(|name| (name.to_string(), "x".to_string())));
        let service = rig.engine.l4_service();
        async move { service.budget_gate(&task).await }
    };
    for label in [
        REVIEW_STEP_LABEL,
        CARRIES_OUT,
        DECISION_LABELS[0],
        DECISION_LABELS[1],
    ] {
        assert!(gate(Some(label)).await.is_ok(), "{label}");
    }
    assert!(gate(Some("goal")).await.is_err());
    assert!(gate(None).await.is_err());
}

/// It exists already, and a person has just said that it may go.
#[tokio::test]
async fn a_run_that_only_waited_for_its_approval_goes_on() {
    let rig = rig(HOLDS);
    let task = rig.task("demo", "approved").await;
    let new = NewRun {
        task_id: task.id.clone(),
        trigger: Trigger::Manual,
        agent: "shell".into(),
        adapter: "shell".into(),
        runtime: "quiet".into(),
        token: "tok".into(),
        queued_at: None,
        scheduled_for: None,
    };
    let store = &rig.engine.l4.store;
    let waiting = store.create_run(&new).await.unwrap();
    let step = serde_json::json!({ "step": "sign-off", "kind": "approval", "by": "owner" });
    let held = RunPatch {
        status: Some(RunStatus::Blocked),
        blocked_source: Some(factory_core::run::BlockSource::Verification),
        required_steps: Some(vec![serde_json::from_value(step).unwrap()]),
        ..Default::default()
    };
    store.update_run(&waiting.id, &held).await.unwrap();
    rig.spent("demo", Some(9.0)).await;
    let request = Request::RunApprove {
        id: waiting.id.clone(),
        reason: "looks right".into(),
    };
    let Response::Ok {
        data: Payload::Run { run },
    } = rig.ask(request, None).await
    else {
        panic!("it is not new work")
    };
    assert_eq!((&run.id, run.status), (&waiting.id, RunStatus::Dispatching));
    assert!(run.session.is_some(), "and it was launched");
    assert_eq!(rig.waits(&task).await, None);
}

// ===================================================== how a hold comes to an end

#[tokio::test]
async fn a_raised_limit_starts_what_waited_with_the_time_it_had_waited() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(6.0)).await;
    let task = rig.task("demo", "new work").await;
    rig.start(&task).await;
    let queued_at = rig.stored(&task).await.slot_wait.unwrap().queued_at;
    rig.limits("version: 1\nscopes:\n  demo-id: { monthly_usd: 50, on_exceeded: hold }\n");
    rig.sweep().await;
    let run = rig.active(&task).await.expect("there is room again");
    assert_eq!(
        (run.queued_at, run.trigger),
        (Some(queued_at), Trigger::Manual)
    );
    assert_eq!(rig.stored(&task).await.slot_wait, None);
}

#[tokio::test]
async fn a_limits_file_nobody_can_read_starts_new_work_and_changes_nothing_for_what_waits() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(6.0)).await;
    let waiting = rig.task("demo", "waiting").await;
    rig.start(&waiting).await;
    rig.limits("version: 1\nscopes: [\n");
    assert!(
        rig.start(&rig.task("demo", "new work").await)
            .await
            .is_some(),
        "a typo holds nothing"
    );
    rig.sweep().await;
    assert!(
        rig.active(&waiting).await.is_none(),
        "nor does it release anything"
    );
    assert_eq!(rig.said(&waiting.id, "budget_held").await.len(), 1);

    // But no longer than the hold was for.
    let mut wait = rig.stored(&waiting).await.slot_wait.unwrap();
    wait.budget.as_mut().unwrap().until = Utc::now() - chrono::Duration::seconds(1);
    rig.engine
        .l4
        .store
        .update(
            &waiting.id,
            &TaskPatch {
                slot_wait: Some(wait),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    rig.sweep().await;
    assert!(rig.active(&waiting).await.is_some());
}

#[tokio::test]
async fn a_person_releases_one_task_and_only_that_one_starts() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(6.0)).await;
    let (one, two) = (rig.task("demo", "one").await, rig.task("demo", "two").await);
    rig.start(&one).await;
    rig.start(&two).await;
    let release = rig
        .release(None, Some(&one), Some(" it is urgent "))
        .await
        .unwrap();
    rig.sweep().await;
    assert!(rig.active(&one).await.is_some());
    assert!(rig.active(&two).await.is_none());

    assert_eq!(
        (release.budget.as_deref(), release.task.as_deref()),
        (None, Some(one.id.as_str()))
    );
    assert_eq!(
        (release.by.as_str(), release.reason.as_deref()),
        ("the owner", Some("it is urgent"))
    );
    assert_eq!(release.until, Month::at(Utc::now()).unwrap().until);
    let said = rig.said(&one.id, "budget_released").await;
    assert_eq!(said.len(), 1);
    assert!(
        said[0].message.contains("by the owner: it is urgent"),
        "{}",
        said[0].message
    );
    // Asked twice, it is one release, and the budget itself still holds.
    assert_eq!(rig.release(None, Some(&one), None).await.unwrap(), release);
    assert_eq!(rig.said(&one.id, "budget_released").await.len(), 1);
    assert_eq!(rig.of_demo().await.hold.unwrap().released, None);
}

#[tokio::test]
async fn a_person_releases_a_budget_and_everything_it_held_starts() {
    let rig = rig(HOLDS);
    rig.engine.spawn_capacity_release_worker();
    rig.spent("demo", Some(6.0)).await;
    let (one, two) = (
        rig.task("demo", "one").await,
        rig.task("child", "two").await,
    );
    rig.start(&one).await;
    rig.start(&two).await;
    let release = rig.release(Some("demo"), None, None).await.unwrap();
    // The release itself wakes them; no tick is needed.
    tokio::time::timeout(Duration::from_secs(10), async {
        while rig.active(&one).await.is_none() || rig.active(&two).await.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both start");
    assert!(
        rig.start(&rig.task("demo", "three").await).await.is_some(),
        "and so does what comes after"
    );

    assert_eq!(
        rig.of_demo().await.hold.unwrap().released.as_ref(),
        Some(&release)
    );
    let said = rig.said(BUDGETS_JOURNAL, "budget_released").await;
    assert_eq!(said.len(), 1);
    assert!(
        said[0].message.contains("budget of demo") && said[0].message.contains("the owner"),
        "{}",
        said[0].message
    );
}

#[tokio::test]
async fn only_the_owner_releases_and_only_what_something_can_hold() {
    let rig = rig(HOLDS);
    let task = rig.task("demo", "going").await;
    let run = rig.start(&task).await.unwrap();
    for (scope, id) in [(Some("demo"), None), (None, Some(task.id.clone()))] {
        let request = Request::BudgetRelease {
            scope: scope.map(Into::into),
            task: id,
            reason: None,
        };
        assert!(
            matches!(
                rig.ask(request, run.token.as_deref()).await,
                Response::Error { .. }
            ),
            "an agent's run may not"
        );
    }
    assert!(rig
        .engine
        .l4
        .budgets
        .releases
        .active(Utc::now())
        .await
        .unwrap()
        .is_empty());

    assert!(rig
        .release(None, None, None)
        .await
        .unwrap_err()
        .contains("one task or the budget"));
    assert!(rig
        .release(Some("demo"), Some(&task), None)
        .await
        .unwrap_err()
        .contains("one task or the budget"));
    assert!(rig
        .release(Some("child"), None, None)
        .await
        .unwrap_err()
        .contains("no budget of its own"));
    let free = rig.task("other", "free").await;
    assert!(rig
        .release(None, Some(&free), None)
        .await
        .unwrap_err()
        .contains("no budget can hold"));
    rig.limits(REPORTS);
    assert!(rig
        .release(Some("demo"), None, None)
        .await
        .unwrap_err()
        .contains("only reports"));
}

/// An answer that needs a new attempt would be lost to the wait.
#[tokio::test]
async fn an_answer_to_a_question_is_refused_while_held_and_the_question_stays_open() {
    let rig = rig(HOLDS);
    let task = rig.task("demo", "asks").await;
    let run = rig.start(&task).await.unwrap();
    rig.report(&run, RunStatus::Blocked).await;
    rig.spent("demo", Some(9.0)).await;
    let service = rig.engine.l4_service();
    service
        .fail_run(&run.id, FailKind::BlockedTimeout, "nobody answered")
        .await;
    let request = Request::TaskAnswer {
        id: task.id.clone(),
        text: "the first".into(),
        picked: Vec::new(),
        asked: None,
        reason: None,
        always: false,
    };
    let Response::Error { message, .. } = rig.ask(request, None).await else {
        panic!("held")
    };
    assert!(message.contains("budget of demo"), "{message}");
    assert!(rig.active(&task).await.is_none());
    assert_eq!(
        rig.waits(&task).await,
        None,
        "nothing waits with a lost answer"
    );
}

/// Whoever brings a note along gets the refusal instead of a wait, because a
/// wait would keep the run and lose the note.
#[tokio::test]
async fn a_run_with_a_note_is_refused_while_held_and_waits_for_nothing() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(9.0)).await;
    let task = rig.task("demo", "asked about").await;
    let note = UpstreamOutput {
        node_id: "ask".into(),
        task_id: task.id.clone(),
        title: "a question".into(),
        result: Some("which one?".into()),
    };
    let refused = crate::l4_port::L4Port(rig.engine.l4_service())
        .dispatch_with(&task.id, Trigger::Manual, Due::now(), None, vec![note])
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("budget of demo"), "{refused}");
    assert!(rig.active(&task).await.is_none());
    assert_eq!(rig.waits(&task).await, None);
}

#[tokio::test]
async fn a_held_continuation_goes_on_with_the_attempt_it_was_asked_for() {
    let rig = rig(HOLDS);
    let task = rig.task("demo", "interrupted").await;
    let first = rig.start(&task).await.unwrap();
    let service = rig.engine.l4_service();
    service
        .fail_run(&first.id, FailKind::SessionGone, "gone")
        .await;
    rig.spent("demo", Some(9.0)).await;
    let first = service.require_run(&first.id).await.unwrap();
    service
        .start_run_due_continue(&task.id, Due::now(), first.clone())
        .await;
    let wait = rig.stored(&task).await.slot_wait.expect("it is held");
    assert_eq!(wait.continue_from.as_ref(), Some(&first.id));
    rig.sweep().await;
    assert_eq!(rig.stored(&task).await.slot_wait, Some(wait));

    rig.release(None, Some(&task), None).await.unwrap();
    rig.sweep().await;
    let second = rig.active(&task).await.expect("released");
    assert_eq!((second.attempt, second.continued_from), (2, Some(first.id)));
}

/// What is asked for and refused takes a moment, and the task may be closed
/// in it. The close counts.
#[tokio::test]
async fn a_task_closed_while_it_is_being_held_stays_closed() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(9.0)).await;
    let task = rig.task("demo", "not needed").await;
    let service = rig.engine.l4_service();
    let close = || async {
        let asked = crate::operations::Asked::new(&crate::access::Caller::Owner, None);
        let reason = factory_core::task::CloseReason::NotPlanned;
        service
            .close_task(&task.id, reason, None, &asked)
            .await
            .unwrap();
    };
    close().await;
    let budget = BudgetWait {
        id: "demo-id".into(),
        scope: "demo".into(),
        until: Month::at(Utc::now()).unwrap().until,
    };
    let asked = HeldRun {
        trigger: Trigger::Schedule,
        due: Due::now(),
        continue_from: None,
        closure: None,
        runs: 0,
    };
    service
        .wait_for(&task.id, asked, Holder::Budget(budget), "held".into())
        .await;
    let stored = rig.stored(&task).await;
    assert!(stored.closure.is_some());
    assert_eq!(stored.slot_wait, None);
    assert!(rig.said(&task.id, "budget_held").await.is_empty());

    // Started on purpose after that, it is asked for like any other.
    assert!(rig.start(&task).await.is_none());
    assert!(rig.waits(&task).await.is_some());
    // And a close ends the wait for good.
    close().await;
    rig.limits(REPORTS);
    rig.sweep().await;
    assert!(rig.active(&task).await.is_none());
}

/// A nightly task held for a week is one run afterwards, not one and the next
/// one right behind it.
#[tokio::test]
async fn the_slots_that_pass_during_a_hold_are_one_run() {
    let rig = rig(HOLDS);
    rig.spent("demo", Some(9.0)).await;
    let task = rig
        .task_with("demo", "every hour", |new| {
            new.schedule = Some(Schedule::Every { seconds: 3600 });
        })
        .await;
    let service = rig.engine.l4_service();
    let slot = Utc::now() - chrono::Duration::minutes(190);
    service
        .start_run_due(&task.id, Trigger::Schedule, Due::slot(slot))
        .await;
    assert!(rig.waits(&task).await.is_some());
    let next = TaskPatch {
        next_run_at: Some(slot + chrono::Duration::hours(1)),
        ..Default::default()
    };
    rig.engine.l4.store.update(&task.id, &next).await.unwrap();
    assert!(
        service.due_now().await.unwrap().is_empty(),
        "its slots fire nothing meanwhile"
    );

    rig.release(None, Some(&task), None).await.unwrap();
    rig.sweep().await;
    let run = rig.active(&task).await.expect("released");
    assert_eq!(
        (run.trigger, run.scheduled_for),
        (Trigger::Schedule, Some(slot)),
        "the slot it was held for"
    );
    assert!(rig.stored(&task).await.next_run_at.unwrap() > Utc::now());
    let said = rig.said(&task.id, "budget_slots_passed").await;
    assert_eq!(said.len(), 1);
    assert!(
        said[0].message.starts_with("3 slots between"),
        "{}",
        said[0].message
    );
    rig.report(&run, RunStatus::Done).await;
    assert!(service.due_now().await.unwrap().is_empty());
}

/// Not knowing what a person released is no reason to hold work either.
#[tokio::test]
async fn releases_nobody_can_read_hold_nothing() {
    let mut rig = rig(HOLDS);
    let path = rig.root.join("releases.sqlite");
    let store = BudgetReleaseStore::open(&path).unwrap();
    Arc::get_mut(&mut rig.engine).unwrap().l4.budgets = BudgetState::new(store);
    rig.spent("demo", Some(9.0)).await;
    let task = rig.task("demo", "new work").await;
    assert!(rig.start(&task).await.is_none());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TABLE budget_releases")
        .unwrap();
    rig.sweep().await;
    assert!(rig.active(&task).await.is_some());
}

// ============================================================ what one run may cost

const PER_RUN: &str = "version: 1\nscopes:\n  demo-id: { monthly_usd: 500, run_usd: 2 }\n";

#[tokio::test]
async fn a_run_is_warned_once_near_its_limit_and_stopped_over_it_and_not_tried_again() {
    let rig = rig(PER_RUN);
    let task = rig
        .task_with("demo", "long work", |new| {
            new.retry = Some(RetryPolicy::Backoff {
                max_attempts: 3,
                backoff_seconds: 1,
            });
            new.schedule = Some(Schedule::Every { seconds: 3600 });
        })
        .await;
    let run = rig.at_work(&task, Trigger::Schedule).await;
    rig.quiet.typed.lock().unwrap().clear();

    assert_eq!(rig.checked(&run, Some(1.59)).await.cost_warned_at, None);
    assert!(rig.quiet.typed.lock().unwrap().is_empty());
    for cost in [1.6, 1.8, 2.0] {
        let run = rig.checked(&run, Some(cost)).await;
        assert_eq!(
            (run.status, run.cost_warned_at.is_some()),
            (RunStatus::Running, true),
            "{cost}"
        );
    }
    let typed = rig.quiet.typed.lock().unwrap().clone();
    assert_eq!(typed.len(), 1, "{typed:?}");
    assert!(typed[0].contains("$2.00"), "{typed:?}");
    assert_eq!(rig.said(&task.id, "cost_warning").await.len(), 1);

    let run = rig.checked(&run, Some(2.01)).await;
    assert_eq!(
        (run.status, run.fail_kind),
        (RunStatus::Failed, Some(FailKind::CostLimit))
    );
    let error = run.error.unwrap();
    assert!(
        error.contains("$2.01") && error.contains("$2.00 the budget of demo lets one run cost"),
        "{error}"
    );
    let stored = rig.stored(&task).await;
    assert_eq!(
        (stored.status, stored.runs, stored.pending_retry.is_some()),
        (TaskStatus::Blocked, 1, false),
        "no retry"
    );
}

#[tokio::test]
async fn a_run_nobody_can_price_is_never_stopped_and_neither_is_an_exempted_one() {
    let rig = rig(PER_RUN);
    let task = rig.task("demo", "unknown").await;
    let unknown = rig.at_work(&task, Trigger::Manual).await;
    assert_eq!(rig.checked(&unknown, None).await.status, RunStatus::Running);

    let exempt = rig.task("demo", "backup").await;
    rig.limits(&format!("{PER_RUN}exempt_tasks: [{}]\n", exempt.id));
    let run = rig.at_work(&exempt, Trigger::Manual).await;
    let run = rig.checked(&run, Some(40.0)).await;
    assert_eq!((run.status, run.cost_warned_at), (RunStatus::Running, None));

    // With no limit for single runs, nobody is even asked.
    rig.limits(HOLDS);
    let snapshots = rig
        .engine
        .l4
        .store
        .usage_snapshots(&run.id)
        .await
        .unwrap()
        .len();
    rig.checked(&run, Some(41.0)).await;
    assert_eq!(
        rig.engine
            .l4
            .store
            .usage_snapshots(&run.id)
            .await
            .unwrap()
            .len(),
        snapshots
    );
}

// =============================================================== the owner's messages

#[tokio::test]
async fn the_owner_hears_of_each_step_once_and_a_hold_is_a_question_until_it_is_released() {
    let rig = rig("version: 1\nscopes:\n  demo-id: { monthly_usd: 10, on_exceeded: hold, warn_at: [50, 80] }\n");
    let now = Utc::now();
    let month = now.format("%Y-%m");
    let heard = || async {
        let items = rig.engine.owner_items(true, Utc::now()).await.items;
        items
            .into_iter()
            .filter(|i| i.source == om::SOURCE_BUDGET)
            .map(|i| (i.key, i.class, i.text))
            .collect::<Vec<_>>()
    };
    rig.spent("demo", Some(4.9)).await;
    assert_eq!(heard().await, []);
    rig.spent("demo", Some(0.2)).await;
    let half = heard().await;
    assert_eq!(half.len(), 1);
    assert_eq!(
        (half[0].0.as_str(), half[0].1),
        (
            format!("budget:demo-id:{month}:50").as_str(),
            om::Class::Update
        )
    );
    rig.spent("demo", Some(0.2)).await;
    assert_eq!(
        heard().await,
        half,
        "nothing in it moves with what is spent"
    );

    rig.spent("demo", Some(6.0)).await;
    let held = heard().await;
    assert_eq!((held.len(), held[0].1), (1, om::Class::Question));
    assert_eq!(held[0].0, format!("budget:demo-id:{month}:100"));
    assert!(
        held[0].2.contains("No new run starts in demo"),
        "{}",
        held[0].2
    );
    rig.release(Some("demo"), None, None).await.unwrap();
    assert_eq!(heard().await, [], "answered");
    // A quick look does not ask, and says so.
    assert!(rig
        .engine
        .owner_items(false, now)
        .await
        .unread
        .contains(om::SOURCE_BUDGET));
}
