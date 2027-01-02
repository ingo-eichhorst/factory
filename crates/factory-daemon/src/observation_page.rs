//! The Agent observation page (#468), and `factory observe`.
//!
//! **Page (D5).** L2 knows which sessions there are, L3 and L4 know which of
//! them they started, and none of them asks a level above it. So they are put
//! together here, at the entry point; how is the pure
//! `factory_composition::observation`.
use crate::engine::Engine;
use crate::facts::Facts;
use chrono::Utc;
use factory_core::error::Result;
use factory_core::observation::{report, Given, ObservationReport, Recorded};
use factory_core::task::SessionRef;
use factory_environment::observed_sessions::Reading;
use factory_environment::sandbox_runtime::META_KEY;
use factory_kernel::{ObservedSessionsFact, People};
use std::collections::{BTreeMap, BTreeSet};

impl Engine {
    /// Every session on this host, or those of `scope` and below. Usage that
    /// is not known yet is asked for meanwhile, or waited for with `wait`.
    pub(crate) async fn observation(
        &self,
        scope: Option<&str>,
        wait: bool,
    ) -> Result<ObservationReport> {
        let factory = self.factory_snapshot();
        let tree = factory.scope_tree();
        tree.subtree_scopes(scope)?;
        let memory = self.l2_service().observer_provider().memory;
        memory.looked(Utc::now());
        let sees = self
            .shared
            .registry
            .observer(&factory.config.daemon.session_observer)
            .ok();
        let sees = sees.and_then(|observer| observer.sees().map(String::from));
        let ObservedSessionsFact(sessions) = Facts::<People>::new(self)
            .get::<ObservedSessionsFact>(&())
            .await?;
        let recorded = self.recorded_sessions().await?;
        let declared: BTreeSet<(String, String)> = factory
            .config
            .scopes
            .iter()
            .flat_map(|scope| {
                let agents = scope.agents_with(&factory.config.daemon.foreman);
                agents
                    .into_iter()
                    .map(|agent| (scope.name.clone(), agent.name()))
            })
            .collect();
        // A session's folder comes without links in it.
        let folders: Vec<_> = factory
            .config
            .scopes
            .iter()
            .map(|scope| {
                let path = factory.root.join(&scope.path);
                (scope.name.clone(), path.canonicalize().unwrap_or(path))
            })
            .collect();

        let draw = || {
            let seen = sessions.value.as_deref().unwrap_or_default();
            let readings: BTreeMap<String, Reading> = seen
                .iter()
                .filter_map(|session| Some((session.handle.clone(), memory.reading(session)?)))
                .collect();
            report(Given {
                at: Utc::now(),
                sessions: sessions.clone(),
                sees: sees.clone(),
                recorded: &recorded,
                declared: &declared,
                folders: &folders,
                readings: &readings,
                asking: &memory.out(seen),
            })
            .narrow(&tree, scope)
        };
        // Only the sessions this answer shows are asked, and only those in
        // which somebody saw an agent.
        let first = draw()?;
        let asked = first
            .live
            .iter()
            .chain(&first.unassigned)
            .filter(|row| row.harness.is_some())
            .map(|row| {
                // Where a sandbox keeps its figures is on the record's own session.
                let known = recorded
                    .iter()
                    .map(|r| &r.session)
                    .find(|s| s.runtime == row.runtime && s.handle == row.handle);
                known.cloned().unwrap_or_else(|| SessionRef {
                    runtime: row.runtime.clone(),
                    handle: row.handle.clone(),
                    meta: Default::default(),
                })
            });
        let asking = self.l2_service().ask_usage(asked.collect());
        if wait {
            asking.await;
        } else {
            tokio::spawn(asking);
        }
        draw()
    }

    /// The sessions Factory started and has not seen end: the open runs' and
    /// the standing agents'.
    async fn recorded_sessions(&self) -> Result<Vec<Recorded>> {
        let mut recorded = Vec::new();
        for run in self.l4.store.active_runs().await? {
            let Some(session) = run.session else { continue };
            let Some(task) = self.l4.store.get(&run.task_id).await? else {
                continue;
            };
            recorded.push(Recorded {
                sandboxed: session.meta.contains_key(META_KEY),
                session,
                scope: task.scope,
                agent: run.agent,
                instance: None,
                run: Some(run.id),
                task: Some(task.id),
                task_title: Some(task.title),
            });
        }
        for agent in self.l3.agents.agents().await? {
            let Some(session) = agent.session.filter(|_| agent.state.is_live()) else {
                continue;
            };
            recorded.push(Recorded {
                sandboxed: session.meta.contains_key(META_KEY),
                session,
                scope: agent.scope,
                agent: agent.name,
                instance: Some(agent.instance),
                run: None,
                task: None,
                task_title: None,
            });
        }
        Ok(recorded)
    }
}

#[cfg(test)]
#[path = "observation_page_tests.rs"]
mod tests;
