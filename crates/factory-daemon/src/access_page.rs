//! Access on the Agent observation page (#469), and `factory observe
//! --access`.
//!
//! **Page (D5).** What limits an agent is declared at L2 and L3, what its role
//! let it do L3 counts, and what its sandbox saw L2 keeps. None of them asks a
//! level above it, so they are put together here; how is the pure
//! `factory_composition::agent_access`.
use crate::access::Caller;
use crate::engine::Engine;
use crate::facts::Facts;
use chrono::Utc;
use factory_core::agent::AgentSession;
use factory_core::agent_access::{report, AccessReport, Declared, Given, Running};
use factory_core::config::ScopeAgent;
use factory_core::error::Result;
use factory_core::protocol::Request;
use factory_kernel::{GrantUseFact, People, SandboxServiceEvidenceFact};
use std::collections::BTreeSet;

impl Engine {
    /// Count what `authorize` answered, for the agent that asked. The owner's
    /// requests and everybody's reads need no grant, so there is nothing to
    /// count.
    pub(crate) async fn count_answer(
        &self,
        caller: &Caller,
        request: &Request,
        answer: &Result<()>,
    ) {
        let Caller::Agent { scope, name, .. } = caller else {
            return;
        };
        let grants = Self::grants_needed(request);
        if !grants.is_empty() {
            self.l3_service()
                .count_answer(scope, name, grants, answer)
                .await;
        }
    }

    /// What is enforced for every agent of `scope` and below, or of the whole
    /// instance, and what happened.
    pub(crate) async fn agent_access(&self, scope: Option<&str>) -> Result<AccessReport> {
        let factory = self.factory_snapshot();
        let tree = factory.scope_tree();
        let (_, wanted) = tree.subtree_scopes(scope)?;
        let wanted: BTreeSet<&str> = wanted
            .into_iter()
            .map(|scope| scope.name.as_str())
            .collect();
        let standing = self.l3.agents.agents().await?;
        let agents: Vec<Declared> = factory
            .config
            .scopes
            .iter()
            .filter(|scope| wanted.contains(scope.name.as_str()))
            .flat_map(|scope| {
                let agents = scope.agents_with(&factory.config.daemon.foreman);
                agents
                    .into_iter()
                    .map(|agent| (scope.name.clone(), agent))
                    .collect::<Vec<_>>()
            })
            .map(|(scope, agent)| {
                let rows: Vec<&AgentSession> = standing
                    .iter()
                    .filter(|row| row.scope == scope && row.name == agent.name())
                    .collect();
                Declared {
                    running: self.running(&agent, &rows),
                    agent: agent.name(),
                    limits: agent
                        .openshell
                        .as_ref()
                        .filter(|_| agent.sandbox.is_enforced())
                        .map(|openshell| openshell.limits()),
                    sandbox: agent.sandbox,
                    scope,
                }
            })
            .collect();

        let facts = Facts::<People>::new(self);
        let grants = facts.get::<GrantUseFact>(&()).await?;
        // A scope's log is asked of its sandboxes while they are up, which
        // takes a moment. So only where there is one, and all at once.
        let boxed: BTreeSet<&String> = agents
            .iter()
            .filter(|agent| agent.limits.is_some())
            .map(|agent| &agent.scope)
            .collect();
        let evidence = futures_util::future::try_join_all(
            boxed
                .into_iter()
                .map(|scope| facts.get::<SandboxServiceEvidenceFact>(scope)),
        )
        .await?;
        Ok(report(Given {
            at: Utc::now(),
            agents: &agents,
            grants: &grants,
            evidence: &evidence,
        }))
    }

    /// Each way an agent runs in, and which of its instances do: one of them
    /// may have been given another program than its declaration names.
    fn running(&self, agent: &ScopeAgent, rows: &[&AgentSession]) -> Vec<Running> {
        let of = |instance: u32| {
            let chosen = rows
                .iter()
                .find(|row| row.instance == instance)
                .and_then(|row| row.assigned_harness.as_ref());
            let running = agent.running(chosen);
            let own = self
                .shared
                .registry
                .agent(&running.harness)
                .map(|adapter| adapter.own_limits(&running.args))
                .unwrap_or_default();
            (running.harness, own)
        };
        let mut instances: BTreeSet<u32> = BTreeSet::from([1]);
        if agent.lifetime.is_standing() {
            instances.extend(1..=agent.instance_count());
            instances.extend(
                rows.iter()
                    .filter(|row| row.state.is_live())
                    .map(|row| row.instance),
            );
        }
        let mut ways: Vec<Running> = Vec::new();
        for instance in instances {
            let (harness, own) = of(instance);
            match ways
                .iter_mut()
                .find(|way| way.harness == harness && way.own == own)
            {
                Some(way) => way.instances.push(instance),
                None => ways.push(Running {
                    instances: vec![instance],
                    harness,
                    own,
                }),
            }
        }
        ways
    }
}

#[cfg(test)]
#[path = "access_page_tests.rs"]
mod tests;
