//! A full AI account and the work that would use it, on a real dispatch over
//! a runtime that opens nothing and an observer that says what the test sets.
//! Every account and address here is made up.
use super::*;
use crate::budget_hold::{HeldRun, Holder};
use chrono::{DateTime, TimeDelta};
use factory_core::accounts::{AccountRow, AccountsReport};
use factory_core::adapter::{AgentRuntime, Observer, RuntimeStatus, StartRequest, TaskStore};
use factory_core::config::{
    Config, DaemonConfig, Factory, HarnessHealthConfig, Infrastructure, Instance, Scope,
};
use factory_core::protocol::{Envelope, Payload, Request, Response};
use factory_core::run::{Run, Trigger};
use factory_core::task::{NewTask, PendingRetry, Schedule, SessionRef, SlotWait, TaskStatus};
use factory_environment::account_standings::reference;
use factory_kernel::session_observation::AccountStanding;
use factory_kernel::session_usage::SessionUsage;
use factory_kernel::{WindowState, L4};
use factory_plugins::{HarnessAgent, Registry, SqliteStore};
use factory_process::account_wait::LimitsFrom;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// What the observer calls the account: an address, as no observer should.
const ADDRESS: &str = "ada@example.org";
const NUMBER: &str = "47110815";

/// Waits from 95 % on, and is the account the observer calls `ADDRESS`.
fn waits() -> String {
    format!(
        "wait_at_percent: 95, observer_account: {}",
        reference(ADDRESS)
    )
}

#[derive(Default)]
struct Quiet {
    /// What the observer says of the accounts, or nothing.
    accounts: Mutex<Option<Vec<AccountStanding>>>,
    asked: AtomicU32,
    /// What each session is told of its account's limits.
    usage: Mutex<Option<SessionUsage>>,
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
    async fn submit(&self, _: &SessionRef, _: &str) -> Result<()> {
        Ok(())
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
    async fn usage(&self, _: &SessionRef) -> Result<Option<SessionUsage>> {
        Ok(self.usage.lock().unwrap().clone())
    }
    async fn accounts(&self) -> Result<Option<Vec<AccountStanding>>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        match &*self.accounts.lock().unwrap() {
            Some(accounts) => Ok(Some(accounts.clone())),
            None => Err(FactoryError::BadRequest(format!("no login for {ADDRESS}"))),
        }
    }
}

/// One answer about a session, read at `read`, of a window of five hours.
fn limits_of(used: f64, resets: DateTime<Utc>, read: DateTime<Utc>) -> SessionUsage {
    let window = json!({"window_minutes": 300, "used_percent": used, "resets_at": resets});
    let session =
        json!({"session_id": "s", "rate_limit": {"provider": "example", "windows": [window]}});
    SessionUsage::parse(
        &json!({"schema": 1, "sampled_at": read, "sessions": [session]}).to_string(),
    )
    .unwrap()
}

fn standing(account: &str, used: f64, resets: DateTime<Utc>) -> AccountStanding {
    AccountStanding {
        account: account.into(),
        provider: Some("example".into()),
        plan_type: Some(format!("plan of {account}")),
        windows: limits_of(used, resets, Utc::now())
            .sessions
            .remove(0)
            .rate_limit
            .unwrap()
            .windows,
        read_at: Some(Utc::now()),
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

fn in_minutes(minutes: i64) -> DateTime<Utc> {
    Utc::now() + TimeDelta::minutes(minutes)
}

/// `demo` with two agents on `plan` and one on no account, and `other` with
/// one on `plan`. `account` is what its declaration says besides.
fn rig(account: &str) -> Rig {
    let root = std::env::temp_dir().join(format!("factory-account-hold-{}", uuid::Uuid::new_v4()));
    let agents = "agents: [{name: worker, harness: configured, max_sessions: 1}, {name: second, harness: configured}, {name: script, harness: shell}]";
    let scopes = ["demo", "other"].map(|name| {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        let mut scope: Scope = serde_yaml_ng::from_str(&format!(
            "id: {name}-id\nname: {name}\nruntime: quiet\n{agents}\n"
        ))
        .unwrap();
        scope.path = path;
        scope
    });
    let infrastructure: Infrastructure = serde_yaml_ng::from_str(&format!(
        "providers: [{{name: plan, vendor: example, kind: subscription, harnesses: [configured], {account}}}]"
    ))
    .unwrap();
    infrastructure.validate().unwrap();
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
        scopes: scopes.to_vec(),
        infrastructure,
        ..Default::default()
    };
    let quiet = Arc::new(Quiet::default());
    let mut registry = Registry::with_builtins();
    registry.add_agent(
        Arc::new(HarnessAgent::new("configured", "true", "a test agent")),
        "test",
    );
    registry.add_runtime(quiet.clone(), "test");
    registry.add_observer(quiet.clone(), "test");
    let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
    let engine = Engine::new(
        Factory {
            root: root.clone(),
            config,
        },
        registry,
        store,
        PathBuf::from("factory"),
        Vec::new(),
    );
    Rig {
        engine: Arc::new(engine),
        quiet,
        root,
    }
}

impl Rig {
    fn observer_says(&self, used: f64, resets: DateTime<Utc>) {
        *self.quiet.accounts.lock().unwrap() = Some(vec![standing(ADDRESS, used, resets)]);
    }

    async fn task_with(&self, agent: &str, with: impl FnOnce(&mut NewTask)) -> Task {
        let mut new = NewTask {
            title: "work".into(),
            instructions: "true".into(),
            scope: Some("demo".into()),
            agent: Some(agent.into()),
            worktree: Some(false),
            estimate_seconds: Some(600),
            ..Default::default()
        };
        with(&mut new);
        self.engine.l4_service().create(new).await.unwrap()
    }

    async fn task(&self, agent: &str) -> Task {
        self.task_with(agent, |_| {}).await
    }

    async fn start(&self, task: &Task) -> Option<Run> {
        self.engine
            .l4_service()
            .start_run(&task.id, Trigger::Manual)
            .await;
        self.active(task).await
    }

    /// A slot of its schedule was a second ago, and with `retry` it is one
    /// that a retry stands in front of.
    async fn slot_has_come(&self, task: &Task, retry: Option<u32>) -> DateTime<Utc> {
        let slot = Utc::now() - TimeDelta::seconds(1);
        let due = TaskPatch {
            next_run_at: Some(slot),
            pending_retry: retry.map(|attempts| PendingRetry {
                attempts,
                resume_at: slot,
            }),
            ..Default::default()
        };
        self.engine.l4.store.update(&task.id, &due).await.unwrap();
        slot
    }

    /// What a run of an account of `plan` was told at `read`.
    fn was_told(&self, used: f64, resets: DateTime<Utc>, read: DateTime<Utc>) {
        let usage = limits_of(used, resets, read);
        let known = &self.engine.l4.account_limits;
        known.note(Some("plan"), "configured", Some(&usage), read);
    }

    async fn sweep(&self) {
        self.engine.l4_service().recheck_capacity().await;
    }

    async fn active(&self, task: &Task) -> Option<Run> {
        self.engine.l4.store.active_run(&task.id).await.unwrap()
    }

    async fn stored(&self, task: &Task) -> Task {
        self.engine.l4.store.get(&task.id).await.unwrap().unwrap()
    }

    async fn wait(&self, task: &Task) -> Option<SlotWait> {
        self.stored(task).await.slot_wait
    }

    async fn said(&self, task: &Task, kind: &str) -> Vec<String> {
        let entries = self.engine.l4.store.entries(&task.id, 100).await.unwrap();
        entries
            .into_iter()
            .filter(|e| e.kind == kind)
            .map(|e| e.message)
            .collect()
    }

    async fn run_request(
        &self,
        task: &Task,
        anyway: bool,
        caller: &crate::access::Caller,
    ) -> Result<Payload> {
        let request = Request::TaskRun {
            id: task.id.clone(),
            reason: anyway.then(|| "it is urgent".into()),
            continue_run: false,
            override_wait: anyway,
        };
        self.engine.dispatch_request(caller, request).await
    }

    async fn report(&self, scope: Option<&str>) -> AccountsReport {
        let request = Request::ObserveAccounts {
            scope: scope.map(Into::into),
        };
        match self.engine.handle(Envelope::from(request)).await {
            Response::Ok {
                data: Payload::AiAccounts { report },
            } => report,
            other => panic!("{other:?}"),
        }
    }

    async fn plan(&self) -> AccountRow {
        let named = |row: &AccountRow| row.name.as_deref() == Some("plan");
        self.report(None)
            .await
            .accounts
            .into_iter()
            .find(named)
            .unwrap()
    }
}

/// The issue's own words: a test observer at 100 % and a reset in the near
/// future, a due task waits, shows the reason, and starts after the reset.
#[tokio::test]
async fn a_due_task_waits_for_the_reset_says_why_and_starts_after_it() {
    let rig = rig(&waits());
    let reset = Utc::now() + TimeDelta::seconds(4);
    rig.observer_says(100.0, reset);
    let every = Schedule::Every { seconds: 3600 };
    let task = rig
        .task_with("worker", |new| new.schedule = Some(every))
        .await;
    let slot = rig.slot_has_come(&task, None).await;
    assert_eq!(
        rig.engine.l4.store.due(Utc::now()).await.unwrap().len(),
        1,
        "its slot has come"
    );
    let asked = crate::engine::Due {
        queued_at: Utc::now(),
        scheduled_for: Some(slot),
    };
    rig.engine
        .l4_service()
        .start_run_due(&task.id, Trigger::Schedule, asked)
        .await;

    let stored = rig.stored(&task).await;
    assert_eq!(
        (stored.status, stored.runs),
        (TaskStatus::Pending, 0),
        "it waits, and nothing failed"
    );
    let wait = stored.slot_wait.unwrap();
    let hold = AccountHold {
        account: "plan".into(),
        window_minutes: Some(300),
        used_percent: 100.0,
        until: reset,
        old_at: wait.account.as_ref().unwrap().old_at,
    };
    assert_eq!(
        (wait.account.as_ref(), &wait.budget, wait.for_a_slot()),
        (Some(&hold), &None, false)
    );
    let said = rig.said(&task, "account_held").await;
    assert!(
        said[0].contains("the AI account plan: 100 % of its 5-hour window are used"),
        "{said:?}"
    );
    let row = rig.plan().await.wait.unwrap();
    assert_eq!((row.waiting, row.full), (1, Some(hold)));

    // Every tick asks again. It is the same wait, said once, and the observer
    // is not started each time.
    rig.sweep().await;
    rig.sweep().await;
    assert_eq!(rig.wait(&task).await, Some(wait));
    assert_eq!(rig.said(&task, "account_held").await.len(), 1);
    assert_eq!(rig.quiet.asked.load(Ordering::SeqCst), 1);

    // No run was told, so after a restart only the wait itself knows.
    let known = factory_process::account_wait::KnownLimits::default();
    let store = rig.engine.l4.store.as_ref();
    let windows = known.of(store, "plan", Utc::now()).await.unwrap();
    assert_eq!(windows[0].used_percent, Some(100.0));
    assert_eq!(windows[0].state(Utc::now()), WindowState::Current);

    tokio::time::sleep((reset - Utc::now()).to_std().unwrap_or_default()).await;
    rig.sweep().await;
    let run = rig.active(&task).await.expect("the window was reset");
    assert_eq!(
        (run.trigger, run.queued_at),
        (Trigger::Schedule, Some(asked.queued_at)),
        "as it was asked for"
    );
    let stored = rig.stored(&task).await;
    assert_eq!(stored.slot_wait, None);
    assert!(
        stored.next_run_at.unwrap() > Utc::now(),
        "the slot it waited in is this run"
    );
    assert_eq!(rig.said(&task, "account_slots_passed").await.len(), 1);
    assert_eq!(rig.plan().await.wait.unwrap().full, None);
}

/// What every instance has today: nothing waits, and nobody is even asked.
#[tokio::test]
async fn with_the_switch_off_a_full_account_holds_nothing_and_no_observer_is_asked() {
    let rig = rig("plan: Max");
    rig.observer_says(100.0, in_minutes(60));
    *rig.quiet.usage.lock().unwrap() = Some(limits_of(100.0, in_minutes(60), Utc::now()));
    let first = rig.task("worker").await;
    assert!(rig.start(&first).await.is_some());
    let second = rig.task("second").await;
    assert!(
        rig.start(&second).await.is_some(),
        "though the first was told it is full"
    );
    assert_eq!(rig.quiet.asked.load(Ordering::SeqCst), 0);
    assert_eq!(rig.wait(&second).await, None);
}

#[tokio::test]
async fn it_holds_from_the_percentage_on_and_only_who_uses_the_account() {
    for (used, held) in [(94.9, false), (95.0, true), (95.1, true)] {
        let rig = rig(&waits());
        rig.observer_says(used, in_minutes(60));
        let task = rig.task("worker").await;
        assert_eq!(rig.start(&task).await.is_none(), held, "{used}");
        let script = rig.task("script").await;
        assert!(rig.start(&script).await.is_some(), "it makes no model call");
    }
}

#[tokio::test]
async fn nothing_waits_for_what_is_unknown_old_or_of_an_account_nobody_matched() {
    // An observer that fails, one that does not know the account, one whose
    // reading is hours old, and one that names no moment of its reading.
    let full = standing(ADDRESS, 100.0, in_minutes(60));
    let old = AccountStanding {
        read_at: Some(in_minutes(-301)),
        ..full.clone()
    };
    let undated = AccountStanding {
        read_at: None,
        ..full.clone()
    };
    let stranger = AccountStanding {
        account: "somebody".into(),
        ..full.clone()
    };
    for told in [
        None,
        Some(vec![stranger]),
        Some(vec![old]),
        Some(vec![undated]),
    ] {
        let rig = rig(&waits());
        *rig.quiet.accounts.lock().unwrap() = told.clone();
        let task = rig.task("worker").await;
        assert!(rig.start(&task).await.is_some(), "{told:?}");
    }
    // Seen, and no declared account says that it is this one.
    let rig = rig("wait_at_percent: 95");
    *rig.quiet.accounts.lock().unwrap() = Some(vec![full]);
    let task = rig.task("worker").await;
    assert!(rig.start(&task).await.is_some());
}

/// Before any observer knows accounts: what a run was told counts for the
/// next one, until the window is reset.
#[tokio::test]
async fn without_an_observer_the_last_limits_a_run_was_told_count() {
    let rig = rig("wait_at_percent: 95");
    *rig.quiet.usage.lock().unwrap() = Some(limits_of(97.0, in_minutes(30), Utc::now()));
    let first = rig.task("worker").await;
    assert!(
        rig.start(&first).await.is_some(),
        "nobody knows anything yet"
    );
    let second = rig.task("second").await;
    assert!(rig.start(&second).await.is_none());
    assert_eq!(
        rig.wait(&second)
            .await
            .unwrap()
            .account
            .unwrap()
            .used_percent,
        97.0
    );
    assert!(rig.active(&first).await.is_some(), "what runs goes on");
    let row = rig.plan().await;
    assert_eq!(
        (row.windows[0].from, row.windows[0].state),
        (LimitsFrom::Usage, WindowState::Current)
    );

    // A daemon that starts again reads it back from the runs.
    let known = factory_process::account_wait::KnownLimits::default();
    let windows = known
        .of(rig.engine.l4.store.as_ref(), "plan", Utc::now())
        .await
        .unwrap();
    assert_eq!(windows[0].used_percent, Some(97.0));
}

#[tokio::test]
async fn a_person_can_start_it_anyway_and_an_agent_cannot() {
    let rig = rig(&waits());
    rig.observer_says(100.0, in_minutes(60));
    let task = rig.task("worker").await;
    assert!(rig.start(&task).await.is_none());
    let owner = crate::access::Caller::Owner;
    let refused = rig
        .run_request(&task, false, &owner)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("AI account plan") && refused.contains("--override-wait"),
        "{refused}"
    );
    let agent = crate::access::Caller::Agent {
        scope: "demo".into(),
        name: "second".into(),
        role: factory_core::role::Role::new("manager"),
        run_id: None,
    };
    assert!(matches!(
        rig.run_request(&task, true, &agent).await,
        Err(FactoryError::Denied(_))
    ));
    let resume = Request::TaskRun {
        id: task.id.clone(),
        reason: Some("it is urgent".into()),
        continue_run: true,
        override_wait: true,
    };
    let refused = rig.engine.dispatch_request(&owner, resume).await;
    assert!(refused.unwrap_err().to_string().contains("--continue"));
    assert!(rig.active(&task).await.is_none());

    rig.engine.spawn_capacity_release_worker();
    rig.run_request(&task, true, &owner).await.unwrap();
    let started = async {
        while rig.active(&task).await.is_none() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), started)
        .await
        .expect("it starts");
    let said = rig.said(&task, "account_overridden").await;
    assert!(said[0].contains("by the owner: it is urgent"), "{said:?}");
    // For this one start: the next task waits as before.
    let next = rig.task("second").await;
    assert!(rig.start(&next).await.is_none());
}

/// "Anyway" is about the account. It does not jump the queue for a slot, and
/// it is not forgotten there.
#[tokio::test]
async fn started_anyway_it_still_waits_its_turn_for_a_slot_and_keeps_the_word() {
    let rig = rig("wait_at_percent: 95");
    let running = rig.task("worker").await;
    let first = rig.start(&running).await.expect("there is room");
    rig.was_told(100.0, in_minutes(60), Utc::now());
    let every = Schedule::Every { seconds: 3600 };
    let task = rig
        .task_with("worker", |new| new.schedule = Some(every))
        .await;
    assert!(rig.start(&task).await.is_none());
    rig.slot_has_come(&task, None).await;
    let hold = rig
        .wait(&task)
        .await
        .unwrap()
        .account
        .expect("the account first");

    let asked = Asked::new(&crate::access::Caller::Owner, None);
    rig.engine
        .l4_service()
        .start_despite(&rig.stored(&task).await, &hold, asked)
        .await
        .unwrap();
    rig.sweep().await;
    let wait = rig
        .wait(&task)
        .await
        .expect("the agent has one session, and it is taken");
    assert!(wait.for_a_slot());
    assert_eq!(wait.despite_account.as_deref(), Some("plan"));
    assert_eq!(rig.said(&task, "capacity_held").await.len(), 1);
    let next = rig.stored(&task).await.next_run_at.unwrap();
    assert!(
        next > Utc::now(),
        "what passed while it was held is this run"
    );

    rig.engine
        .l4_service()
        .fail_run(&first.id, factory_core::run::FailKind::SessionGone, "gone")
        .await;
    rig.sweep().await;
    assert!(
        rig.active(&task).await.is_some(),
        "the slot is free, and the word still counts"
    );
    assert_eq!(rig.wait(&task).await, None);
}

/// The sweep may still be asking how full the account is when a person starts
/// the task anyway.
#[tokio::test]
async fn what_was_started_meanwhile_is_not_made_to_wait_again() {
    let rig = rig(&waits());
    let task = rig.task("worker").await;
    let run = rig.start(&task).await.expect("nobody knows anything yet");
    let now = Utc::now();
    let late = HeldRun {
        trigger: Trigger::Manual,
        due: crate::engine::Due::retry(now),
        continue_from: None,
        closure: None,
        runs: 0,
    };
    let hold = AccountHold {
        account: "plan".into(),
        window_minutes: Some(300),
        used_percent: 100.0,
        until: in_minutes(60),
        old_at: in_minutes(300),
    };
    let l4 = rig.engine.l4_service();
    l4.wait_for(&task.id, late, Holder::Account(hold), "full".into())
        .await;
    let stored = rig.stored(&task).await;
    assert_ne!(stored.status, TaskStatus::Pending);
    assert_eq!(stored.slot_wait, None);
    assert_eq!(rig.active(&task).await.unwrap().id, run.id);
}

/// A day is as long as a reading of a week's window holds, and a newer one
/// makes it longer without a word in the journal.
#[tokio::test]
async fn a_wait_for_a_long_window_says_how_long_its_reading_holds_and_keeps_up_with_it() {
    let rig = rig("wait_at_percent: 95");
    let told = |used: f64, read: i64| {
        let mut usage = limits_of(used, in_minutes(4 * 1440), in_minutes(read));
        let limit = usage.sessions[0].rate_limit.as_mut().unwrap();
        limit.windows[0].window_minutes = Some(10_080);
        let known = &rig.engine.l4.account_limits;
        known.note(Some("plan"), "configured", Some(&usage), in_minutes(read));
    };
    told(97.0, -300);
    let task = rig.task("worker").await;
    assert!(
        rig.start(&task).await.is_none(),
        "five hours are not old for a week"
    );
    let hours = |hold: AccountHold| (hold.old_at - Utc::now()).num_minutes() / 60;
    let account = |wait: Option<SlotWait>| wait.unwrap().account.unwrap();
    assert_eq!(hours(account(rig.wait(&task).await)), 18);
    let said = rig.said(&task, "account_held").await;
    assert!(said[0].contains("or already at"), "{said:?}");

    told(98.0, 0);
    rig.sweep().await;
    assert_eq!(hours(account(rig.wait(&task).await)), 23);
    assert_eq!(rig.said(&task, "account_held").await.len(), 1);
}

/// Its upstream is done, so it no longer waits for that.
#[tokio::test]
async fn a_task_its_upstream_released_waits_for_the_account_alone() {
    let rig = rig(&waits());
    rig.observer_says(100.0, in_minutes(60));
    let first = rig.task("script").await;
    let after = vec![first.id.clone()];
    let task = rig.task_with("worker", |new| new.after = Some(after)).await;
    let l4 = rig.engine.l4_service();
    l4.start_run(&task.id, Trigger::Dependency).await;
    assert_eq!(rig.wait(&task).await, None, "it is not released yet");
    let done = TaskPatch {
        status: Some(TaskStatus::Done),
        ..Default::default()
    };
    rig.engine.l4.store.update(&first.id, &done).await.unwrap();
    l4.start_run(&task.id, Trigger::Dependency).await;
    let stored = rig.stored(&task).await;
    assert!(stored.slot_wait.unwrap().account.is_some());
    assert!(stored.after.is_none());
}

/// A retry puts the slot it stood in front of back when it is over, and that
/// one has passed.
#[tokio::test]
async fn a_retry_that_was_held_does_not_bring_a_passed_slot_back() {
    let rig = rig("wait_at_percent: 95");
    let every = Schedule::Every { seconds: 3600 };
    let task = rig
        .task_with("worker", |new| new.schedule = Some(every))
        .await;
    rig.was_told(100.0, in_minutes(60), Utc::now());
    assert!(rig.start(&task).await.is_none());
    rig.slot_has_come(&task, Some(1)).await;
    let hold = Holder::of(&rig.wait(&task).await.unwrap()).unwrap();
    rig.engine
        .l4_service()
        .pass_held_slots(&task.id, &hold)
        .await;
    let stored = rig.stored(&task).await;
    let next = stored.next_run_at.unwrap();
    assert!(next > Utc::now());
    assert_eq!(stored.pending_retry.unwrap().resume_at, next);

    // One that is still to come stays where it was.
    let ahead = in_minutes(7);
    let retry = PendingRetry {
        attempts: 1,
        resume_at: ahead,
    };
    let due = TaskPatch {
        next_run_at: Some(in_minutes(-1)),
        pending_retry: Some(retry),
        ..Default::default()
    };
    rig.engine.l4.store.update(&task.id, &due).await.unwrap();
    rig.engine
        .l4_service()
        .pass_held_slots(&task.id, &hold)
        .await;
    let stored = rig.stored(&task).await;
    assert_eq!(stored.next_run_at, Some(ahead));
    assert_eq!(stored.pending_retry.unwrap().resume_at, ahead);
    assert_eq!(rig.said(&task, "account_slots_passed").await.len(), 1);
}

/// Blocked, it waits for a person, and no wait is left that would keep them
/// from running it.
#[tokio::test]
async fn a_held_task_that_cannot_start_after_the_wait_waits_for_nothing_else() {
    let rig = rig(&waits());
    let reset = Utc::now() + TimeDelta::seconds(2);
    rig.observer_says(100.0, reset);
    let task = rig.task("worker").await;
    assert!(rig.start(&task).await.is_none());
    std::fs::remove_dir_all(rig.root.join("demo")).unwrap();
    tokio::time::sleep((reset - Utc::now()).to_std().unwrap_or_default()).await;
    rig.sweep().await;
    let stored = rig.stored(&task).await;
    assert_eq!(stored.status, TaskStatus::Blocked);
    assert_eq!(stored.slot_wait, None);
}

/// A review of a run that is going, and what the owner decided.
#[tokio::test]
async fn what_running_work_needs_is_not_held() {
    let rig = rig(&waits());
    rig.observer_says(100.0, in_minutes(60));
    for label in [
        factory_process::creation::REVIEW_STEP_LABEL,
        crate::outbox_manager::CARRIES_OUT,
    ] {
        let mut task = rig.task("second").await;
        assert!(rig
            .engine
            .l4_service()
            .account_gate(&task, Some("plan"))
            .await
            .is_err());
        task.labels.insert(label.to_string(), "x".into());
        assert!(
            rig.engine
                .l4_service()
                .account_gate(&task, Some("plan"))
                .await
                .is_ok(),
            "{label}"
        );
    }
}

#[tokio::test]
async fn no_address_and_no_number_of_an_account_is_in_the_answer_the_journal_or_the_task() {
    let rig = rig(&waits());
    *rig.quiet.accounts.lock().unwrap() = Some(vec![
        standing(ADDRESS, 100.0, in_minutes(60)),
        standing(NUMBER, 10.0, in_minutes(60)),
    ]);
    let task = rig.task("worker").await;
    assert!(rig.start(&task).await.is_none());
    let report = rig.report(None).await;
    assert_eq!(report.accounts.len(), 2);
    let seen = &report.accounts[1];
    assert_eq!(
        (&seen.name, seen.reference.as_deref()),
        (&None, Some(reference(NUMBER).as_str()))
    );
    let entries = rig.engine.l4.store.entries(&task.id, 100).await.unwrap();
    let all = serde_json::to_string(&(&report, rig.stored(&task).await, entries)).unwrap();
    assert!(!all.contains(ADDRESS) && !all.contains(NUMBER), "{all}");

    // And not in the reason of an observer that fails either.
    let failing = self::rig(&waits());
    let report = serde_json::to_string(&failing.report(None).await).unwrap();
    assert!(
        report.contains("no login for …") && !report.contains(ADDRESS),
        "{report}"
    );
}

#[tokio::test]
async fn a_scope_shows_the_accounts_its_own_agents_use() {
    let rig = rig(&waits());
    *rig.quiet.accounts.lock().unwrap() = Some(vec![standing(NUMBER, 10.0, in_minutes(60))]);
    let whole = rig.report(None).await;
    assert_eq!(
        (whole.accounts.len(), whole.accounts[0].agents.len()),
        (2, 4),
        "and the one nobody declared"
    );
    let part = rig.report(Some("other")).await;
    assert_eq!(part.accounts.len(), 1);
    let agents: Vec<_> = part.accounts[0]
        .agents
        .iter()
        .map(|a| (a.scope.as_str(), a.agent.as_str()))
        .collect();
    assert_eq!(agents, [("other", "worker"), ("other", "second")]);
    let unknown = Request::ObserveAccounts {
        scope: Some("nowhere".into()),
    };
    assert!(matches!(
        rig.engine.handle(Envelope::from(unknown)).await,
        Response::Error { .. }
    ));
}

/// L4 reads L2's fact itself, as the level it is.
#[tokio::test]
async fn the_gate_reads_the_observer_through_the_ladder() {
    let rig = rig(&waits());
    rig.observer_says(50.0, in_minutes(60));
    let AccountStandingsFact(told) = crate::facts::Facts::<L4>::new(&rig.engine)
        .get::<AccountStandingsFact>(&())
        .await
        .unwrap();
    assert_eq!(told.value.unwrap()[0].account, reference(ADDRESS));
}
