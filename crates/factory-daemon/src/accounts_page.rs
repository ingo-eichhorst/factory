//! Accounts on the Agent observation page (#470), and `factory observe
//! --accounts`.
//!
//! **Page (D5).** L1 declares an account, L2 says how it stands, and L4 what
//! runs and standing agents were last told and who waits for it. None of them
//! asks a level above it, so they are put together here; how is the pure
//! `factory_composition::accounts`.
use crate::engine::Engine;
use crate::facts::Facts;
use chrono::Utc;
use factory_core::accounts::{report, AccountAgent, AccountsReport, Given};
use factory_core::error::Result;
use factory_kernel::{AccountReadingsFact, AccountStandingsFact, People};
use std::collections::BTreeSet;

impl Engine {
    /// The AI accounts of the whole instance, or those that agents of `scope`
    /// and below use.
    pub(crate) async fn ai_accounts(&self, scope: Option<&str>) -> Result<AccountsReport> {
        let factory = self.factory_snapshot();
        let tree = factory.scope_tree();
        let (_, wanted) = tree.subtree_scopes(scope)?;
        let wanted: BTreeSet<&str> = wanted
            .into_iter()
            .map(|scope| scope.name.as_str())
            .collect();
        let scopes = &factory.config.scopes;
        let infrastructure = &factory.config.infrastructure;
        let mut agents = Vec::new();
        for scope in scopes
            .iter()
            .filter(|scope| wanted.contains(scope.name.as_str()))
        {
            for agent in scope.agents_with(&factory.config.daemon.foreman) {
                let Some((account, _)) = infrastructure.provider_for(&agent) else {
                    continue;
                };
                let named = AccountAgent {
                    scope: scope.name.clone(),
                    agent: agent.name(),
                    harness: agent.harness.clone(),
                };
                agents.push((account.name.clone(), named));
            }
        }
        let facts = Facts::<People>::new(self);
        let AccountStandingsFact(told) = facts.get::<AccountStandingsFact>(&()).await?;
        let last = facts.get::<AccountReadingsFact>(&()).await?;
        Ok(report(Given {
            at: Utc::now(),
            infrastructure,
            agents,
            whole: scopes
                .iter()
                .all(|scope| wanted.contains(scope.name.as_str())),
            told,
            last: &last.accounts,
        }))
    }
}
