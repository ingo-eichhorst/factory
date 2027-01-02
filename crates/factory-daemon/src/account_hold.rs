//! New runs that wait for the reset of an AI account's window (#470).
//!
//! The declaration of an account says from how full on (`wait_at_percent`),
//! and says nothing by default. Here L4 asks at dispatch, before a run exists,
//! how full the account is: L2's word on it, or what L4's own runs and standing
//! agents were last told. Which of the two counts and what makes a window full
//! is pure, in `factory_process::account_wait`.
//!
//! Nothing here may stop work by being broken or behind: what cannot be read,
//! is not known or is old holds nothing. A standing agent that is up is never
//! touched, whatever it uses.
use chrono::Utc;
use factory_core::config::Provider as Account;
use factory_core::error::{FactoryError, Result};
use factory_core::task::{Task, TaskEntry, TaskPatch};
use factory_kernel::{AccountHold, AccountStandingsFact};
use factory_process::account_wait::{self, full, limits};

use crate::budget_hold::serves_going_work;
use crate::engine::Engine;
use crate::l4_service::L4Service;
use crate::operations::Asked;

impl Engine {
    /// What answers for the limits runs and standing agents were last told.
    pub(crate) fn account_readings(&self) -> account_wait::Provider<'_> {
        account_wait::Provider {
            known: &self.l4.account_limits,
            tasks: self.l4.store.as_ref(),
        }
    }
}

impl L4Service<'_> {
    /// Before a run exists: refuse to start one on `account` while a window of
    /// it is as full as its declaration allows. `start_run` makes a wait of the
    /// refusal, and the reset ends it. What runs already, what Factory itself
    /// starts for that, and what a person said to start anyway is not held.
    pub(crate) async fn account_gate(&self, task: &Task, account: Option<&str>) -> Result<()> {
        let factory = self.wiring.snapshot();
        let declared = account.and_then(|name| factory.config.infrastructure.provider(name));
        let Some((account, at_percent)) = declared.and_then(|a| Some((a, a.wait_at_percent?)))
        else {
            return Ok(());
        };
        let wait = task.slot_wait.as_ref();
        let anyway = wait.and_then(|wait| wait.despite_account.as_ref());
        if anyway == Some(&account.name) || serves_going_work(task) {
            return Ok(());
        }
        match self.full_window(account, at_percent).await {
            Some(hold) => Err(FactoryError::AccountHeld(hold)),
            None => Ok(()),
        }
    }

    async fn full_window(&self, account: &Account, at_percent: f64) -> Option<AccountHold> {
        let told = match &account.observer_account {
            // An observer that says nothing is a reason less to wait.
            Some(reference) => match self.wiring.facts().get::<AccountStandingsFact>(&()).await {
                Ok(AccountStandingsFact(told)) => {
                    let mut all = told.value.into_iter().flatten();
                    all.find(|seen| seen.account == *reference)
                }
                Err(_) => None,
            },
            None => None,
        };
        let now = Utc::now();
        let store = self.state.store.as_ref();
        let last = match self
            .state
            .account_limits
            .of(store, &account.name, now)
            .await
        {
            Ok(last) => last,
            Err(e) => {
                tracing::warn!(
                    account = account.name,
                    "what runs were told of its limits cannot be read: {e}"
                );
                Vec::new()
            }
        };
        full(
            &account.name,
            at_percent,
            &limits(told.as_ref(), last, now),
            now,
        )
    }

    /// A person starts a task that waits for `hold` anyway. It counts for this
    /// one start, also when the task then waits for a slot or a budget.
    pub(crate) async fn start_despite(
        &self,
        task: &Task,
        hold: &AccountHold,
        asked: Asked,
    ) -> Result<()> {
        // The lock the wait was written under: it may have been closed or
        // started since.
        let slot = self.state.schedule_lock.lock().await;
        let now = self.require(&task.id).await?;
        let Some(mut wait) = now.slot_wait.filter(|wait| {
            wait.account
                .as_ref()
                .is_some_and(|a| a.account == hold.account)
        }) else {
            return Err(FactoryError::BadRequest(
                "this task does not wait for an account any more".into(),
            ));
        };
        wait.despite_account = Some(hold.account.clone());
        let patch = TaskPatch {
            slot_wait: Some(wait),
            ..Default::default()
        };
        self.state.store.update(&task.id, &patch).await?;
        drop(slot);
        let said = format!(
            "to be started although {} of the {} of {} are used, {}",
            hold.used(),
            factory_kernel::window_name(hold.window_minutes),
            hold.account,
            asked.words()
        );
        let data = serde_json::json!({ "account": hold.account, "until": hold.until });
        let entry: TaskEntry = asked.entry("account_overridden", said, data);
        self.entry(&task.id, entry).await;
        Ok(())
    }
}

#[cfg(test)]
#[path = "account_hold_tests.rs"]
mod tests;
