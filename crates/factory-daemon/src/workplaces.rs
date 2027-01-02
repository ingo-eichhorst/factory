//! Where everybody works, for the site plan (#493).
//!
//! L4 knows the open runs and the standing instances, L2 says what each
//! session is doing and in which folders (`ObservedSessionsFact`), and git
//! says what changed there. Whose a change is, is worked out by the pure
//! `factory_process::workplaces`.
//!
//! A loop of its own looks, so a page that asks gets what is in memory: git
//! is asked once for each checkout somebody worked in, however many sessions
//! are in it and however often the plan is asked for. Somebody who looks at
//! the plan is told when somebody has moved.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use factory_agents::agent::{AgentSession, AgentState, Lifetime};
use factory_core::error::Result;
use factory_core::event::Event;
use factory_core::protocol::{InstanceDoing, InstanceRun, SiteInstance};
use factory_core::run::{Run, RunStatus};
use factory_core::task::{SessionRef, Task};
use factory_kernel::session_observation::{ObservedSession, ObservedState, StateSince};
use factory_kernel::ObservedSessionsFact;
use factory_process::workplaces::{Doing, NoPlace, Seen, Subject, Who, Workplace, Workplaces};
use futures_util::StreamExt;

use crate::l4_service::L4Service;
use crate::l4_spawner::L4Spawner;
use crate::site::SKIP;
use crate::worksite::scope_changes;

/// How often to look while somebody has the plan open, and the least time
/// between two looks.
const WATCHED_EVERY: Duration = Duration::from_secs(10);
/// And while nobody has, so that a place is known when somebody comes.
const EVERY: Duration = Duration::from_secs(60);
/// How long after the plan was last asked for somebody still has it open.
const WATCHED_FOR: Duration = Duration::from_secs(45);
/// How many checkouts git is asked about at once.
const AT_ONCE: usize = 4;

/// What the looks found, and whether anybody wants to know.
#[derive(Default)]
pub(crate) struct WorkplacesState {
    /// One look at a time.
    looking: tokio::sync::Mutex<()>,
    memory: Arc<Mutex<Workplaces>>,
    /// As of the last look; `None` before the first.
    told: Mutex<Option<Arc<Told>>>,
    wanted_at: Mutex<Option<Instant>>,
    wanted: tokio::sync::Notify,
}

/// What one look found.
struct Told {
    at: Instant,
    doing: BTreeMap<Who, (ObservedState, Option<StateSince>)>,
    places: BTreeMap<Who, Found>,
}

#[derive(Clone)]
struct Found {
    place: Result<Workplace, NoPlace>,
    touched: Vec<String>,
}

impl Told {
    /// What the plan would draw otherwise than after `before`. Only looking
    /// again makes no difference.
    fn differs(&self, before: Option<&Told>) -> bool {
        let drawn = |told: &Told| {
            let places = told.places.iter().map(|(who, found)| {
                let place = found
                    .place
                    .as_ref()
                    .map(|place| (place.folder.clone(), place.last))
                    .map_err(|why| *why);
                (who.clone(), place, found.touched.clone())
            });
            (
                told.doing
                    .iter()
                    .map(|(who, doing)| (who.clone(), doing.0))
                    .collect::<Vec<_>>(),
                places.collect::<Vec<_>>(),
            )
        };
        before.is_none_or(|before| drawn(before) != drawn(self))
    }
}

fn held<T>(lock: &Mutex<T>) -> MutexGuard<'_, T> {
    lock.lock().unwrap_or_else(|p| p.into_inner())
}

/// A run's session, or the run itself while it has none.
fn who_of(run: &Run) -> Who {
    run.session
        .as_ref()
        .map(key)
        .unwrap_or_else(|| ("run".into(), run.id.clone()))
}

fn key(session: &SessionRef) -> Who {
    (session.runtime.clone(), session.handle.clone())
}

/// Look until `shutdown`.
pub(crate) async fn run(l4: L4Spawner, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    tokio::select! {
        _ = l4.follow_workplaces() => {}
        _ = shutdown.wait_for(|down| *down) => {}
    }
}

impl L4Service<'_> {
    pub(crate) async fn follow_workplaces(&self) {
        let state = &self.state.workplaces;
        loop {
            self.look_at_workplaces().await;
            tokio::time::sleep(WATCHED_EVERY).await;
            if !self.is_plan_watched() {
                let _ = tokio::time::timeout(EVERY - WATCHED_EVERY, state.wanted.notified()).await;
            }
        }
    }

    fn is_plan_watched(&self) -> bool {
        held(&self.state.workplaces.wanted_at).is_some_and(|at| at.elapsed() < WATCHED_FOR)
    }

    /// What the last look found, for somebody who draws the plan. Only the
    /// very first one waits for it.
    async fn told(&self) -> Arc<Told> {
        let state = &self.state.workplaces;
        *held(&state.wanted_at) = Some(Instant::now());
        let told = held(&state.told).clone();
        if let Some(told) = told {
            if told.at.elapsed() > WATCHED_EVERY {
                state.wanted.notify_one();
            }
            return told;
        }
        let _one = state.looking.lock().await;
        let told = held(&state.told).clone();
        match told {
            Some(told) => told,
            None => self.look_now().await,
        }
    }

    /// Look once, and say so on the bus when the plan has changed for
    /// somebody who has it open.
    pub(crate) async fn look_at_workplaces(&self) {
        let _one = self.state.workplaces.looking.lock().await;
        let before = held(&self.state.workplaces.told).clone();
        let told = self.look_now().await;
        if self.is_plan_watched() && told.differs(before.as_deref()) {
            self.wiring
                .bus()
                .publish(Event::SessionsObserved { at: Utc::now() });
        }
    }

    async fn look_now(&self) -> Arc<Told> {
        let observed = match self.wiring.facts().get::<ObservedSessionsFact>(&()).await {
            Ok(ObservedSessionsFact(told)) => told.value,
            Err(_) => None,
        };
        let (subjects, launched) = match self.subjects().await {
            Ok(known) => known,
            Err(e) => {
                tracing::warn!("the open runs and agents could not be read for the site plan: {e}");
                Default::default()
            }
        };
        let doing = observed
            .iter()
            .flatten()
            .map(|session| {
                (
                    (session.runtime.clone(), session.handle.clone()),
                    session.doing(),
                )
            })
            .collect();

        // Many small questions to the disk.
        let memory = self.state.workplaces.memory.clone();
        let whose: Vec<Who> = subjects.iter().map(|subject| subject.who.clone()).collect();
        let asked = tokio::task::spawn_blocking(move || {
            let seen = observed.map(|sessions| {
                let mut seen: Vec<Seen> = sessions.iter().map(seen).collect();
                for run in launched {
                    match seen.iter_mut().find(|one| one.who == run.who) {
                        // Not every harness can be read, but the run is going.
                        Some(one) if one.doing == Doing::Unknown => {
                            (one.doing, one.since) = (run.doing, run.since)
                        }
                        Some(_) => {}
                        // A run nobody sees is where it was started.
                        None => seen.push(run),
                    }
                }
                seen
            });
            held(&memory).look(seen.as_deref(), &subjects, SKIP, Utc::now())
        })
        .await
        .unwrap_or_default();
        futures_util::stream::iter(asked)
            .for_each_concurrent(AT_ONCE, |asked| async move {
                if let Some(folders) = scope_changes(&asked.question).await {
                    held(&self.state.workplaces.memory).answer(&asked, &folders);
                }
            })
            .await;

        let places = {
            let memory = held(&self.state.workplaces.memory);
            let found = |who: &Who| Found {
                place: memory.place(who),
                touched: memory.touched(who),
            };
            whose
                .into_iter()
                .map(|who| (who.clone(), found(&who)))
                .collect()
        };
        let told = Arc::new(Told {
            at: Instant::now(),
            doing,
            places,
        });
        *held(&self.state.workplaces.told) = Some(told.clone());
        told
    }

    /// Everybody whose place is wanted, and for each run where and when it
    /// was started.
    async fn subjects(&self) -> Result<(Vec<Subject>, Vec<Seen>)> {
        let factory = self.wiring.snapshot();
        let folder = |scope: &str| {
            let path = factory.scope_path(scope).ok()?;
            Some(path.canonicalize().unwrap_or(path))
        };
        let real = |path: &str| {
            Path::new(path)
                .canonicalize()
                .unwrap_or_else(|_| PathBuf::from(path))
        };
        let (mut subjects, mut launched) = (Vec::new(), Vec::new());
        for run in self.state.store.active_runs().await? {
            let Some(task) = self.state.store.get(&run.task_id).await? else {
                continue;
            };
            let Some(scope) = folder(&task.scope) else {
                continue;
            };
            let who = who_of(&run);
            let worktree = run
                .worktree_path
                .as_deref()
                .map(real)
                .zip(run.worktree_branch.clone());
            launched.push(Seen {
                who: who.clone(),
                folder: Some(
                    worktree
                        .as_ref()
                        .map_or_else(|| scope.clone(), |(root, _)| root.clone()),
                ),
                programs: Vec::new(),
                doing: if run.status == RunStatus::Blocked {
                    Doing::Unknown
                } else {
                    Doing::Working
                },
                since: Some(run.started_at),
            });
            subjects.push(Subject {
                who,
                scope,
                worktree,
            });
        }
        for agent in self.state.store.agents().await? {
            let Some(session) = agent.session.as_ref().filter(|_| agent.state.is_live()) else {
                continue;
            };
            let Some(scope) = folder(&agent.scope) else {
                continue;
            };
            // A run carried out in this very session is there already.
            if subjects.iter().all(|known| known.who != key(session)) {
                subjects.push(Subject {
                    who: key(session),
                    scope,
                    worktree: None,
                });
            }
        }
        Ok((subjects, launched))
    }

    /// Every instance of every agent, each once: the open `runs`, and the
    /// standing instances in `agents`. An instance's own work has no session;
    /// it names the instance instead.
    pub(crate) async fn instances(
        &self,
        runs: &[(&Run, &Task)],
        agents: &[AgentSession],
    ) -> Vec<SiteInstance> {
        let told = self.told().await;
        let factory = self.wiring.snapshot();
        let autostart = |agent: &AgentSession| {
            let scope = factory
                .config
                .scopes
                .iter()
                .find(|scope| scope.name == agent.scope);
            let declared = scope
                .map(|scope| scope.agents_with(&factory.config.daemon.foreman))
                .unwrap_or_default();
            let own = declared
                .into_iter()
                .find(|declared| declared.name() == agent.name);
            own.map_or(agent.lifetime == Lifetime::Permanent, |declared| {
                declared.autostart()
            })
        };
        let mut out = Vec::new();
        let mut taken: Vec<Who> = Vec::new();
        for agent in agents {
            let who = agent
                .session
                .as_ref()
                .filter(|_| agent.state.is_live())
                .map(key);
            let open = runs.iter().find(|(run, _)| match &run.direct {
                Some(direct) => direct.subject == agent.id,
                None => Some(who_of(run)) == who,
            });
            let asked = open
                .and_then(|(run, _)| run.direct.as_ref())
                .and_then(|direct| direct.waiting_since());
            // What a dispatched run does is for the run to say.
            let run = open.map(|(run, _)| *run).filter(|run| !run.is_direct());
            let (seen, since) = who
                .as_ref()
                .and_then(|who| told.doing.get(who))
                .copied()
                .unwrap_or_default();
            let doing = match (agent.state, run) {
                (_, Some(run)) => doing_of(run),
                (AgentState::Starting, _) => InstanceDoing::Starting,
                (AgentState::Ready, _) if asked.is_some() && seen != ObservedState::Working => {
                    InstanceDoing::Waiting
                }
                (AgentState::Ready, _) => match seen {
                    ObservedState::Working => InstanceDoing::Working,
                    ObservedState::Idle => InstanceDoing::Resting,
                    ObservedState::Blocked => InstanceDoing::Waiting,
                    ObservedState::Unknown => InstanceDoing::Up,
                },
                // No longer wanted, and not there.
                _ if !agent.declared => continue,
                (AgentState::Gone, _) if agent.error.is_some() => InstanceDoing::Failed,
                (AgentState::Gone, _) if autostart(agent) => InstanceDoing::Lost,
                _ => InstanceDoing::Down,
            };
            let since = match run {
                Some(run) => Some(StateSince {
                    at: run.started_at,
                    at_least: false,
                }),
                None if doing == InstanceDoing::Waiting => asked
                    .map(|at| StateSince {
                        at,
                        at_least: false,
                    })
                    .or(since),
                None => since,
            };
            let instance = SiteInstance {
                id: agent.id.clone(),
                scope: factory.canonical_scope_name(&agent.scope),
                agent: agent.name.clone(),
                instance: Some(agent.instance),
                run: open.map(|(run, task)| carried_out(run, task)),
                doing,
                since,
                // One left stopped by a restart that went wrong says so too.
                error: agent
                    .error
                    .clone()
                    .filter(|_| matches!(doing, InstanceDoing::Failed | InstanceDoing::Down)),
                place: None,
                no_place: None,
                touched: Vec::new(),
            };
            out.push(match &who {
                Some(who) => told.placed(instance, who),
                None => instance,
            });
            taken.extend(who);
        }
        for (run, task) in runs
            .iter()
            .filter(|(run, _)| !run.is_direct() && !taken.contains(&who_of(run)))
        {
            let instance = SiteInstance {
                id: run.id.clone(),
                scope: factory.canonical_scope_name(&task.scope),
                agent: run.agent.clone(),
                instance: None,
                run: Some(carried_out(run, task)),
                doing: doing_of(run),
                since: Some(StateSince {
                    at: run.started_at,
                    at_least: false,
                }),
                error: None,
                place: None,
                no_place: None,
                touched: Vec::new(),
            };
            out.push(told.placed(instance, &who_of(run)));
        }
        out
    }
}

impl Told {
    fn placed(&self, instance: SiteInstance, who: &Who) -> SiteInstance {
        // One that came up since the last look was not seen yet.
        let found = self.places.get(who).cloned();
        let found = found.unwrap_or(Found {
            place: Err(NoPlace::NotObserved),
            touched: Vec::new(),
        });
        let (place, no_place) = match found.place {
            Ok(place) => (Some(place), None),
            Err(why) => (None, Some(why)),
        };
        SiteInstance {
            place,
            no_place,
            touched: found.touched,
            ..instance
        }
    }
}

fn carried_out(run: &Run, task: &Task) -> InstanceRun {
    InstanceRun {
        run_id: run.id.clone(),
        task_id: task.id.clone(),
        task_title: task.title.clone(),
        status: run.status,
    }
}

fn doing_of(run: &Run) -> InstanceDoing {
    match run.status {
        RunStatus::Dispatching => InstanceDoing::Starting,
        RunStatus::Blocked => InstanceDoing::Waiting,
        RunStatus::Verifying => InstanceDoing::Checking,
        _ => InstanceDoing::Working,
    }
}

fn seen(session: &ObservedSession) -> Seen {
    let (state, since) = session.doing();
    let since: Option<DateTime<Utc>> = since.map(|since| since.at);
    Seen {
        who: (session.runtime.clone(), session.handle.clone()),
        folder: session.cwd.as_ref().map(PathBuf::from),
        programs: session.programs_in.iter().map(PathBuf::from).collect(),
        doing: match state {
            ObservedState::Working => Doing::Working,
            ObservedState::Idle | ObservedState::Blocked => Doing::Resting,
            ObservedState::Unknown => Doing::Unknown,
        },
        since,
    }
}

#[cfg(test)]
#[path = "workplaces_tests.rs"]
mod tests;
