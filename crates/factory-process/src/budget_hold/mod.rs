//! A budget that holds back new work (#471), and only when it says so.
//!
//! L6 owns the budgets; each comes here as a plain [`BudgetLimit`]. L4 reads
//! its own spend, decides at dispatch, and keeps who waits and what a person
//! released. Three rules, and every one of them is on the side of working:
//!
//! * Only what is known counts. A run nobody measured holds nothing.
//! * A run that is going finishes. Only a limit of its own stops one, and that
//!   too only for what it is known to have cost.
//! * A person's word goes first, for one task or for the whole budget.
pub mod store;

use crate::measurements::MeasurementProvider;
use crate::plan_price::{self, Accounts};
use crate::store::TaskStore;
use crate::task::{TaskFilter, TaskStatus};
use crate::usage::RunUsage;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use factory_kernel::{
    BudgetHold, BudgetHoldsFact, BudgetHoldsQuery, BudgetLimit, BudgetRelease, CostReport, CostRow,
    FactProvider, FactoryError, Month, Provide, Result, SpendQuery, L4,
};
use store::BudgetReleaseStore;

/// The part of a run's own limit at which its agent is told, once.
pub const WARN_RUN_AT: f64 = 0.8;

/// Whether `spent` is as much as a budget that holds lets through. A limit of
/// zero lets nothing through.
pub fn reached(limit: &BudgetLimit, spent: &CostRow) -> bool {
    limit.holds && spent.cost_usd.is_finite() && spent.cost_usd >= limit.monthly_usd
}

/// Whether a person released this budget, or this task from every budget.
pub fn release_for<'a>(
    releases: &'a [BudgetRelease],
    budget: &str,
    task: Option<&str>,
) -> Option<&'a BudgetRelease> {
    releases.iter().find(|release| {
        release.budget.as_deref() == Some(budget)
            || (task.is_some() && release.task.as_deref() == task)
    })
}

/// What a run has cost so far beside the tightest limit one run has.
#[derive(Debug, Clone, PartialEq)]
pub struct RunSpend {
    /// Whose limit it is.
    pub scope: String,
    pub limit_usd: f64,
    pub cost_usd: f64,
}

impl RunSpend {
    pub fn over(&self) -> bool {
        self.cost_usd > self.limit_usd
    }

    pub fn nearly(&self) -> bool {
        !self.over() && self.cost_usd >= self.limit_usd * WARN_RUN_AT
    }
}

/// A run beside the limit it has used most of. `None` while no limit is for
/// single runs, or while what the run cost is not known at the price each of
/// them counts.
pub fn run_spend(
    limits: &[BudgetLimit],
    usage: Option<&RunUsage>,
    account: Option<&str>,
    accounts: &Accounts,
) -> Option<RunSpend> {
    let usage = usage.filter(|usage| usage.is_known())?;
    limits
        .iter()
        .filter_map(|limit| {
            let limit_usd = limit.run_usd?;
            let cost_usd = plan_price::run(usage, account, limit.counts, accounts)
                .cost_usd
                .filter(|usd| usd.is_finite())?;
            Some(RunSpend {
                scope: limit.scope.clone(),
                limit_usd,
                cost_usd,
            })
        })
        .max_by(|a, b| (a.cost_usd / a.limit_usd).total_cmp(&(b.cost_usd / b.limit_usd)))
}

impl MeasurementProvider<'_> {
    /// What counts against `limit` in the month of `now`. Nothing was spent
    /// yet at the very first instant of a month, and nobody needs asking.
    pub async fn spent_of(&self, limit: &BudgetLimit, now: DateTime<Utc>) -> Result<CostRow> {
        let month = Month::at(now).map_err(FactoryError::BadRequest)?;
        if month.from == month.as_of {
            return Ok(CostRow::new("total", None));
        }
        let query = SpendQuery {
            scope: Some(limit.scope.clone()),
            from: Some(month.from),
            to: Some(month.as_of),
            counts: limit.counts,
            ..Default::default()
        };
        Ok(Provide::<CostReport>::get(self, &query).await?.total)
    }
}

/// L4's word on the budgets it is asked about, from its own stores.
pub struct Provider<'a> {
    pub spend: MeasurementProvider<'a>,
    pub tasks: &'a dyn TaskStore,
    pub releases: &'a BudgetReleaseStore,
}

impl FactProvider for Provider<'_> {
    type Level = L4;
}

#[async_trait]
impl Provide<BudgetHoldsFact> for Provider<'_> {
    type Query = BudgetHoldsQuery;
    type Value = BudgetHoldsFact;
    type Error = FactoryError;
    async fn get(&self, query: &BudgetHoldsQuery) -> Result<BudgetHoldsFact> {
        let now = query.now.unwrap_or_else(Utc::now);
        let until = Month::at(now).map_err(FactoryError::BadRequest)?.until;
        let releases = self.releases.active(now).await?;
        let pending = TaskFilter {
            status: Some(TaskStatus::Pending),
            ..Default::default()
        };
        let waits: Vec<String> = self
            .tasks
            .list(&pending)
            .await?
            .into_iter()
            .filter_map(|task| Some(task.slot_wait?.budget?.id))
            .collect();
        let mut holds = Vec::new();
        for limit in &query.limits {
            if reached(limit, &self.spend.spent_of(limit, now).await?) {
                holds.push(BudgetHold {
                    id: limit.id.clone(),
                    waiting: waits
                        .iter()
                        .filter(|id| **id == limit.id)
                        .count()
                        .min(u32::MAX as usize) as u32,
                    until,
                    released: release_for(&releases, &limit.id, None).cloned(),
                });
            }
        }
        let mut unknown_tasks = Vec::new();
        for id in &query.exempt_tasks {
            if self.tasks.get(id).await?.is_none() {
                unknown_tasks.push(id.clone());
            }
        }
        Ok(BudgetHoldsFact {
            holds,
            unknown_tasks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::UsageState;
    use factory_kernel::SpendPrice;

    fn limit(monthly_usd: f64, run_usd: Option<f64>) -> BudgetLimit {
        BudgetLimit {
            id: "b".into(),
            scope: "work".into(),
            monthly_usd,
            counts: SpendPrice::ApiPrice,
            holds: true,
            run_usd,
        }
    }
    fn spent(cost_usd: f64) -> CostRow {
        CostRow {
            cost_usd,
            ..CostRow::new("total", None)
        }
    }
    fn measured(cost_usd: Option<f64>) -> RunUsage {
        RunUsage {
            state: UsageState::Known,
            reason: None,
            cost_usd,
            ..RunUsage::unknown("", 2)
        }
    }

    #[test]
    fn a_limit_is_reached_at_the_limit_and_only_by_what_is_known() {
        assert_eq!(
            [9.99, 10.0, 10.01].map(|usd| reached(&limit(10.0, None), &spent(usd))),
            [false, true, true]
        );
        assert!(reached(&limit(0.0, None), &spent(0.0)), "zero is a limit");
        assert!(
            !reached(
                &BudgetLimit {
                    holds: false,
                    ..limit(10.0, None)
                },
                &spent(50.0)
            ),
            "it only reports"
        );
        let unknown = CostRow {
            runs: 40,
            runs_unknown: 30,
            runs_cost_unknown: 5,
            ..spent(9.0)
        };
        assert!(
            !reached(&limit(10.0, None), &unknown),
            "what nobody measured holds nothing"
        );
        assert!(!reached(&limit(10.0, None), &spent(f64::NAN)));
    }

    #[test]
    fn a_release_is_for_its_own_budget_or_its_own_task() {
        let at = "2027-01-02T00:00:00Z".parse().unwrap();
        let release = |budget: Option<&str>, task: Option<&str>| BudgetRelease {
            id: "r".into(),
            budget: budget.map(Into::into),
            task: task.map(Into::into),
            until: at,
            by: "owner".into(),
            reason: None,
            at,
        };
        let releases = [release(Some("b"), None), release(None, Some("t"))];
        assert!(release_for(&releases, "b", Some("other")).is_some());
        assert!(release_for(&releases, "c", Some("t")).is_some());
        assert!(release_for(&releases, "c", Some("other")).is_none());
        // The task's release says nothing about the budget.
        assert!(release_for(&releases, "c", None).is_none());
    }

    #[test]
    fn one_run_is_held_against_the_limit_it_has_used_most_of() {
        let accounts = Accounts::new();
        let limits = [
            limit(100.0, Some(8.0)),
            limit(100.0, Some(2.0)),
            limit(100.0, None),
        ];
        let run = |usd| run_spend(&limits, Some(&measured(usd)), None, &accounts);
        assert_eq!(run(Some(1.0)).unwrap().limit_usd, 2.0);
        let states = [1.59, 1.6, 2.0, 2.01].map(|usd| {
            run(Some(usd))
                .map(|spend| (spend.nearly(), spend.over()))
                .unwrap()
        });
        assert_eq!(
            states,
            [(false, false), (true, false), (true, false), (false, true)]
        );
        assert_eq!(run(None), None, "a run nobody could price is never over");
        assert_eq!(run_spend(&limits, None, None, &accounts), None);
        assert_eq!(
            run_spend(&limits, Some(&RunUsage::unknown("x", 1)), None, &accounts),
            None
        );
        assert_eq!(
            run_spend(&limits[2..], Some(&measured(Some(99.0))), None, &accounts),
            None
        );
        // At the plan's price, a run whose account nobody knows is unknown.
        let plan = [BudgetLimit {
            counts: SpendPrice::PlanPrice,
            ..limit(100.0, Some(1.0))
        }];
        assert_eq!(
            run_spend(&plan, Some(&measured(Some(50.0))), None, &accounts),
            None
        );
    }
}
