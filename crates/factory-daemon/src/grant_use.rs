//! L3 keeps what agents do with the grants their role gives them (#469):
//! every request of an agent is counted once it was answered, and once an hour
//! it is noted which grants everybody holds.
//!
//! Nothing here can hold anything up. A count that could not be written is a
//! line in the log, and the request goes on as it was answered.
use crate::engine::Engine;
use crate::l3_service::{L3Service, ServiceProvider};
use chrono::{DateTime, Utc};
use factory_agents::grant_use::{counted_from, unused, AgentKey, GrantUseStore};
use factory_core::error::{FactoryError, Result};
use factory_core::role::{Grant, RoleOrigin};
use factory_kernel::{AgentGrantUse, GrantUse, GrantUseFact, RoleHome};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

/// How often it is noted who holds what. A grant given and taken away in
/// between is not seen, and its use is counted all the same.
const EVERY: Duration = Duration::from_secs(60 * 60);

pub(crate) async fn run(engine: Arc<Engine>, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let mut ticker = tokio::time::interval(EVERY);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            _ = shutdown.wait_for(|down| *down) => return,
        }
        if let Err(e) = engine.l3_service().note_held(Utc::now()).await {
            tracing::warn!("which grants the agents hold could not be noted: {e}");
        }
    }
}

impl Engine {
    /// Install the instance database's counters in place of the in-memory ones
    /// `Engine::new` starts with.
    pub fn with_grant_use_store(mut self, store: GrantUseStore) -> Self {
        self.l3.grant_use = store;
        self
    }
}

/// The role one declared agent works under, and what it gives.
struct Holding {
    role: String,
    home: RoleHome,
    grants: BTreeSet<Grant>,
}

impl L3Service<'_> {
    /// Count what `authorize` answered `scope`'s agent `name` about `grants`.
    /// An error that is not a refusal says nothing about its role.
    pub(crate) async fn count_answer(
        &self,
        scope: &str,
        name: &str,
        grants: Vec<Option<Grant>>,
        answer: &Result<()>,
    ) {
        let allowed = match answer {
            Ok(()) => true,
            Err(FactoryError::Denied(_)) => false,
            Err(_) => return,
        };
        // A task stored before scopes were named by their path still says the
        // bare name, and its agent is the one the scope declares now.
        let scope = self.wiring.snapshot().canonical_scope_name(scope);
        if let Err(e) = self
            .state
            .grant_use
            .count((scope, name.into()), grants, allowed, Utc::now())
            .await
        {
            tracing::warn!("a request could not be counted: {e}");
        }
    }

    pub(crate) async fn note_held(&self, at: DateTime<Utc>) -> Result<()> {
        let held = self
            .holdings()
            .await
            .into_iter()
            .map(|(agent, holding)| (agent, holding.grants))
            .collect();
        self.state.grant_use.hold(held, at).await
    }

    /// Every agent a scope declares, under the role that holds right now.
    async fn holdings(&self) -> BTreeMap<AgentKey, Holding> {
        let factory = self.wiring.snapshot();
        let mut out = BTreeMap::new();
        for scope in &factory.config.scopes {
            let roles = self.wiring.roles_for(&scope.name);
            for agent in scope.agents_with(&factory.config.daemon.foreman) {
                let role = self.effective_role(&scope.name, &agent.name()).await;
                let entry = roles.entry(&role);
                let home = match entry.map(|entry| &entry.origin) {
                    None => RoleHome::Nowhere,
                    Some(RoleOrigin::Builtin) => RoleHome::BuiltIn,
                    Some(RoleOrigin::Instance) => RoleHome::Written("the instance's config".into()),
                    Some(RoleOrigin::Scope { scope }) => {
                        RoleHome::Written(format!("the config of `{scope}`"))
                    }
                };
                let grants = Grant::ALL
                    .into_iter()
                    .filter(|grant| entry.is_some_and(|entry| entry.def.allows(*grant)))
                    .collect();
                out.insert(
                    (scope.name.clone(), agent.name()),
                    Holding {
                        role: role.as_str().to_string(),
                        home,
                        grants,
                    },
                );
            }
        }
        out
    }

    async fn grant_use(&self, now: DateTime<Utc>) -> Result<GrantUseFact> {
        let mut known = self.state.grant_use.known(now).await?;
        let agents = self.holdings().await.into_iter().map(|(key, holding)| {
            let watched_since = known.watched.get(&key).copied().unwrap_or(now);
            let mut lines: BTreeMap<Option<Grant>, GrantUse> = known
                .grants
                .remove(&key)
                .unwrap_or_default()
                .into_iter()
                .map(|line| (line.grant, line))
                .collect();
            // What it holds is what its role says now, not at the last look.
            for (grant, line) in &mut lines {
                if !grant.is_some_and(|grant| holding.grants.contains(&grant)) {
                    line.held_since = None;
                }
            }
            for grant in holding.grants {
                lines
                    .entry(Some(grant))
                    .or_insert_with(|| unused(Some(grant)))
                    .held_since
                    .get_or_insert(now);
            }
            let grants = lines
                .into_values()
                .filter(|line| line.held_since.is_some() || line.allowed + line.refused > 0)
                .collect();
            let (scope, agent) = key;
            AgentGrantUse {
                scope,
                agent,
                role: holding.role,
                role_home: holding.home,
                watched_since,
                grants,
            }
        });
        Ok(GrantUseFact {
            from: counted_from(now),
            agents: agents.collect(),
        })
    }
}

#[async_trait::async_trait]
impl factory_kernel::Provide<GrantUseFact> for ServiceProvider<'_> {
    type Query = ();
    type Value = GrantUseFact;
    type Error = FactoryError;
    async fn get(&self, _: &()) -> Result<GrantUseFact> {
        self.0.grant_use(Utc::now()).await
    }
}
