//! The scheduler's two loops against something that never answers: a runtime
//! asked about a session, or a `git` on a busy disk. Whatever the watchdog is
//! stuck in, a task whose slot has come gets its run.

use crate::engine::{Due, Engine};
use crate::scheduler::{self, held, Pass, SLOW_PASS};
use async_trait::async_trait;
use chrono::Utc;
use factory_core::adapter::runtime::{AgentRuntime, RuntimeEventStream, RuntimeStatus, StartRequest};
use factory_core::agent::{AgentSession, AgentState, Lifetime};
use factory_core::config::{Config, DaemonConfig, Factory, HarnessHealthConfig, Instance, Scope, ScopeAgent};
use factory_core::error::Result;
use factory_core::protocol::{Request, Response};
use factory_core::role::Role;
use factory_core::run::{FailKind, Run, Trigger};
use factory_core::task::{NewTask, Schedule, SessionRef, Task, TaskPatch, TaskStatus};
use factory_plugins::registry::Registry;
use factory_plugins::SqliteStore;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Long enough for a machine with too much to do; what is waited for takes a
/// tick, which is a second here.
const PATIENCE: Duration = Duration::from_secs(30);

/// Opens sessions without doing anything, and stops answering questions about
/// them once it is `stuck`.
#[derive(Default)]
struct StuckRuntime {
    stuck: AtomicBool,
    asked_while_stuck: AtomicUsize,
}

#[async_trait]
impl AgentRuntime for StuckRuntime {
    fn name(&self) -> &str {
        "stuck"
    }
    async fn start(&self, req: &StartRequest) -> Result<SessionRef> {
        Ok(SessionRef { runtime: "stuck".into(), handle: req.id.clone(), meta: Default::default() })
    }
    async fn submit(&self, _session: &SessionRef, _text: &str) -> Result<()> {
        Ok(())
    }
    async fn status(&self, _session: &SessionRef) -> Result<RuntimeStatus> {
        if self.stuck.load(Ordering::SeqCst) {
            self.asked_while_stuck.fetch_add(1, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
        Ok(RuntimeStatus::Gone)
    }
    async fn send_text(&self, _session: &SessionRef, _text: &str) -> Result<()> {
        Ok(())
    }
    async fn send_keys(&self, _session: &SessionRef, _keys: &[String]) -> Result<()> {
        Ok(())
    }
    async fn read(&self, _session: &SessionRef, _lines: u32) -> Result<String> {
        Ok(String::new())
    }
    async fn stop(&self, _session: &SessionRef) -> Result<()> {
        Ok(())
    }
    async fn watch(&self) -> Result<Option<RuntimeEventStream>> {
        Ok(None)
    }
}

struct Rig {
    engine: Arc<Engine>,
    runtime: Arc<StuckRuntime>,
    scope: PathBuf,
    /// Ends the loops with the test.
    loops: Option<(tokio::sync::watch::Sender<bool>, tokio::task::JoinHandle<()>)>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some((_, loops)) = self.loops.take() {
            loops.abort();
        }
        std::fs::remove_dir_all(self.engine.factory_snapshot().root.clone()).ok();
        std::fs::remove_dir_all(&self.scope).ok();
    }
}

impl Rig {
    async fn new() -> Self {
        let dir = |what: &str| {
            let dir = std::env::temp_dir().join(format!("factory-scheduler-{what}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };
        let scope = dir("scope");
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "factory@example.com"],
            &["config", "user.name", "factory"],
            &["commit", "-q", "--allow-empty", "-m", "base"],
        ] {
            git(&scope, args).await;
        }
        let keeper: ScopeAgent = serde_json::from_value(serde_json::json!({
            "name": "keeper", "harness": "shell", "lifetime": "permanent",
        }))
        .unwrap();
        let config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            daemon: DaemonConfig {
                tick_seconds: 1,
                power_assertion: false,
                harness_health: HarnessHealthConfig { enabled: false, ..Default::default() },
                ..DaemonConfig::default()
            },
            scopes: vec![Scope {
                id: "scope-id".into(),
                name: "demo".into(),
                path: scope.clone(),
                agents: vec![keeper],
                runtime: Some("stuck".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut registry = Registry::with_builtins();
        let runtime = Arc::new(StuckRuntime::default());
        registry.add_runtime(runtime.clone(), "test");
        let factory = Factory { root: dir("root"), config };
        let store = Arc::new(SqliteStore::in_memory().unwrap());
        let engine = Arc::new(Engine::new(factory, registry, store, PathBuf::from("factory"), Vec::new()));
        Self { engine, runtime, scope, loops: None }
    }

    async fn task(&self, title: &str, worktree: bool, schedule: Option<Schedule>) -> Task {
        self.engine
            .l4_service()
            .create(NewTask {
                title: title.into(),
                instructions: "true".into(),
                scope: Some("demo".into()),
                agent: Some("shell".into()),
                worktree: Some(worktree),
                schedule,
                ..Default::default()
            })
            .await
            .unwrap()
    }

    /// Hourly, so that whatever fires it here is the slot the test moved.
    async fn hourly(&self) -> Task {
        self.task("hourly", false, Some(Schedule::Every { seconds: 3600 })).await
    }

    async fn start(&self, task: &Task) -> Run {
        self.engine.l4_service().dispatch(&task.id, Trigger::Manual, Due::now(), None).await.unwrap()
    }

    /// A task that is done and still has its worktree, as one is left when
    /// the daemon stops between closing a task and releasing its tree.
    async fn closed_with_a_worktree(&self) -> PathBuf {
        let task = self.task("finished", true, None).await;
        let run = self.start(&task).await;
        self.engine.l4_service().fail_run(&run.id, FailKind::AckTimeout, "over").await;
        let done = TaskPatch { status: Some(TaskStatus::Done), ..Default::default() };
        self.engine.l4.store.update(&task.id, &done).await.unwrap();
        let tree = PathBuf::from(run.worktree_path.unwrap());
        assert!(tree.exists());
        tree
    }

    fn run_the_loops(&mut self) {
        let (stop, stopped) = tokio::sync::watch::channel(false);
        self.loops = Some((stop, tokio::spawn(scheduler::run(self.engine.clone(), stopped))));
    }

    /// From here on the runtime says nothing about any session.
    fn stick(&self) {
        self.runtime.stuck.store(true, Ordering::SeqCst);
    }

    fn asked(&self) -> usize {
        self.runtime.asked_while_stuck.load(Ordering::SeqCst)
    }

    async fn until_somebody_is_stuck(&self) {
        until("something to wait for the runtime", || async { self.asked() > 0 }).await;
    }

    /// `task`'s slot comes now, and it has its run, on a session of its own,
    /// while whatever was stuck still is.
    async fn fires(&self, task: &Task) -> Run {
        let slot = Utc::now() - chrono::Duration::seconds(1);
        let due = TaskPatch { next_run_at: Some(slot), ..Default::default() };
        self.engine.l4.store.update(&task.id, &due).await.unwrap();
        until("the due task to be started", || async { self.runs(task).await.iter().any(|run| run.session.is_some()) }).await;
        let run = self.runs(task).await.remove(0);
        assert_eq!(run.trigger, Trigger::Schedule);
        assert_eq!(run.scheduled_for, Some(slot));
        run
    }

    async fn runs(&self, task: &Task) -> Vec<Run> {
        self.engine.l4.store.runs(&task.id, 10).await.unwrap()
    }
}

async fn until<F: std::future::Future<Output = bool>>(what: &str, mut happened: impl FnMut() -> F) {
    let started = std::time::Instant::now();
    while !happened().await {
        assert!(started.elapsed() < PATIENCE, "waited {PATIENCE:?} for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn git(dir: &Path, args: &[&str]) {
    let done = tokio::process::Command::new("git").arg("-C").arg(dir).args(args).output().await.unwrap();
    assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
}

#[tokio::test]
async fn a_due_task_fires_once_while_the_look_at_the_running_runs_hangs() {
    let mut rig = Rig::new().await;
    let hourly = rig.hourly().await;
    let busy = rig.task("busy", false, None).await;
    rig.start(&busy).await;
    rig.stick();
    rig.run_the_loops();
    rig.until_somebody_is_stuck().await;

    rig.fires(&hourly).await;

    // Three ticks on: one firing for the slot, and the pass that hangs is
    // still the only one -- no second was started beside it.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(rig.runs(&hourly).await.len(), 1, "a slot fires once");
    assert!(rig.engine.l4.store.get(&hourly.id).await.unwrap().unwrap().next_run_at.unwrap() > Utc::now());
    assert_eq!(rig.asked(), 1, "a pass of the watchdog never overlaps with itself");
}

#[tokio::test]
async fn a_due_task_fires_while_the_supervision_of_standing_agents_hangs() {
    let mut rig = Rig::new().await;
    let hourly = rig.hourly().await;
    let mut keeper = AgentSession::new("demo", "keeper", "shell", "stuck", Lifetime::Permanent, Role::worker());
    keeper.state = AgentState::Ready;
    keeper.declared = true;
    keeper.session = Some(SessionRef { runtime: "stuck".into(), handle: "keeper".into(), meta: Default::default() });
    rig.engine.l4.store.put_agent(&keeper).await.unwrap();
    rig.stick();
    rig.run_the_loops();
    rig.until_somebody_is_stuck().await;

    rig.fires(&hourly).await;
}

/// The sweep has to know that a session is gone before it takes its worktree
/// away, and every dispatch needs the lock that keeps the two apart.
#[tokio::test]
async fn a_due_task_fires_while_the_workspace_sweep_waits_for_a_runtime() {
    let mut rig = Rig::new().await;
    let hourly = rig.hourly().await;
    let tree = rig.closed_with_a_worktree().await;
    rig.stick();
    rig.run_the_loops();
    rig.until_somebody_is_stuck().await;

    rig.fires(&hourly).await;
    assert!(tree.exists(), "nobody has said that its session is gone");
}

/// The same, for the other thing the sweep asks: whether the tree is clean.
#[cfg(unix)]
#[tokio::test]
async fn a_due_task_fires_while_the_workspace_sweep_waits_for_git() {
    use std::os::unix::fs::PermissionsExt;
    let mut rig = Rig::new().await;
    let hourly = rig.hourly().await;
    let tree = rig.closed_with_a_worktree().await;
    // `git status` asks this hook what changed, and waits for its answer --
    // twice, when the first is no. It ends with the test's repository.
    let [asked, answer, hook] = ["asked", "answer", "slow-disk"].map(|name| rig.scope.join(".git").join(name));
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n: > '{0}'\nwhile [ -e '{0}' ] && [ ! -e '{1}' ]; do sleep 0.1; done\nexit 1\n",
            asked.display(),
            answer.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    git(&rig.scope, &["config", "core.fsmonitor", hook.to_str().unwrap()]).await;
    rig.run_the_loops();
    until("git to ask its hook", || async { asked.exists() }).await;

    rig.fires(&hourly).await;
    assert!(tree.exists(), "git is still at it");

    // And once git answers, the tree goes: a slow sweep is late, not lost.
    std::fs::write(&answer, "").unwrap();
    until("the worktree to be released", || async { !tree.exists() }).await;
}

/// Closing a task sweeps too, and it is asked for while the schedule is held.
#[tokio::test]
async fn a_due_task_fires_while_a_task_somebody_closes_waits_for_the_sweep() {
    let mut rig = Rig::new().await;
    let hourly = rig.hourly().await;
    rig.closed_with_a_worktree().await;
    let unwanted = rig.task("unwanted", false, None).await;
    rig.stick();
    let closing = tokio::spawn({
        let (engine, id) = (rig.engine.clone(), unwanted.id.clone());
        async move {
            let reason = factory_core::task::CloseReason::NotPlanned;
            engine.handle_request(Request::TaskClose { id, reason, duplicate_of: None, note: None }).await
        }
    });
    rig.until_somebody_is_stuck().await;
    rig.run_the_loops();

    rig.fires(&hourly).await;
    let closed: Option<Response> = if closing.is_finished() { closing.await.ok() } else { closing.abort(); None };
    assert!(!matches!(closed, Some(Response::Error { .. })), "{closed:?}");
    assert_eq!(rig.engine.l4.store.get(&unwanted.id).await.unwrap().unwrap().status, TaskStatus::Cancelled);
}

/// The loops no longer take turns, so a run can end while its task is looked
/// at: a slot that came while the run was going must not fire in between, and
/// again after the retry.
#[tokio::test]
async fn a_failed_run_is_not_due_until_its_retry_is_settled() {
    let rig = Rig::new().await;
    let hourly = rig.hourly().await;
    let retry = factory_core::task::RetryPolicy::Backoff { max_attempts: 1, backoff_seconds: 600 };
    rig.engine.l4.store.update(&hourly.id, &TaskPatch { retry: Some(retry), ..Default::default() }).await.unwrap();
    let run = rig.start(&hourly).await;
    let missed = Utc::now() - chrono::Duration::seconds(1);
    rig.engine.l4.store.update(&hourly.id, &TaskPatch { next_run_at: Some(missed), ..Default::default() }).await.unwrap();

    // The loop is in the middle of firing something.
    let firing = rig.engine.l4.schedule_lock.lock().await;
    let failing = tokio::spawn({
        let (engine, id) = (rig.engine.clone(), run.id.clone());
        async move { engine.l4_service().fail_run(&id, FailKind::SessionGone, "gone").await }
    });
    until("the run to have failed", || async { rig.runs(&hourly).await[0].status.is_terminal() }).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rig.engine.l4_service().due_now().await.unwrap().is_empty(), "its slot would fire now and after the retry");
    let seen = rig.engine.l4.store.get(&hourly.id).await.unwrap().unwrap();
    assert!(seen.failure.is_none() && seen.pending_retry.is_none(), "the task changed while something was firing");
    drop(firing);
    failing.await.unwrap();

    let task = rig.engine.l4.store.get(&hourly.id).await.unwrap().unwrap();
    assert_eq!(task.pending_retry.map(|retry| retry.resume_at), Some(missed));
    assert!(task.next_run_at.unwrap() > Utc::now() + chrono::Duration::seconds(500), "the retry, and then the slot");
}

fn text(log: &crate::outbox_tests::Log) -> String {
    String::from_utf8(log.0.lock().unwrap().clone()).unwrap()
}

/// Everything logged on this thread while `_here` lives.
fn listen() -> (crate::outbox_tests::Log, (tracing::Dispatch, tracing::subscriber::DefaultGuard)) {
    let log = crate::outbox_tests::Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
    // See `outbox_tests` for why a second one has to exist.
    let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    (log, (second, tracing::subscriber::set_default(subscriber)))
}

/// `pass` as if its present step had taken `secs`.
fn spend(pass: &mut Pass, secs: u64) {
    pass.began -= Duration::from_secs(secs);
    held(&pass.steps).since -= Duration::from_secs(secs);
}

#[tokio::test]
async fn a_slow_pass_is_logged_with_its_slowest_step() {
    let (log, _here) = listen();
    let mut pass = Pass::begin("the watchdog", "quick", SLOW_PASS);
    for _ in 0..3 {
        pass.step("taken once per run");
        spend(&mut pass, 30);
        pass.step("quick");
    }
    pass.step("the longest at a stretch");
    spend(&mut pass, 60);
    drop(pass);
    let said = text(&log);
    assert!(said.contains("a pass of the watchdog took 150s"), "{said}");
    assert!(said.contains(r#"slowest_step="taken once per run" step_secs=90"#), "{said}");
}

#[tokio::test]
async fn a_pass_that_hangs_is_logged_while_it_hangs_and_a_quick_one_never() {
    let (log, _here) = listen();
    let quick = Pass::begin("firing what is due", "due tasks", Duration::from_secs(60));
    quick.step("dependency-released tasks");
    drop(quick);
    assert_eq!(text(&log), "");

    let _hangs = {
        let pass = Pass::begin("the watchdog", "workspaces of closed tasks", Duration::from_millis(50));
        pass.step("standing agents");
        pass
    };
    until("the log to say where it hangs", || async { text(&log).contains(r#"step="standing agents""#) }).await;
    assert!(text(&log).contains("a pass of the watchdog is still going"), "{}", text(&log));
}
