//! L6 owns the complete live monthly budget view. The host supplies only
//! current plain scope identities, root and the actual L4 fact capabilities:
//! spend, and what L4 does about a budget that holds (#471).
//! No precomputed spend or budget assessment, facade or callback enters here.
use crate::budget;
use chrono::{DateTime, Utc};
use factory_kernel::{
    resolve_scope, scope_ancestors, BudgetHold, BudgetHoldsFact, BudgetHoldsQuery, CostGroupBy,
    CostReport, CostRow, FactoryError, Facts, Provide, Result, ScopeIdentity, SpendPrice,
    SpendQuery, L6,
};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
}

impl ScopeIdentity for Scope {
    fn scope_name(&self) -> &str {
        &self.name
    }
    fn scope_path(&self) -> &Path {
        &self.path
    }
}
pub struct Service<'a, P, H> {
    root: PathBuf,
    scopes: Vec<Scope>,
    root_scope: Option<Scope>,
    spend: &'a P,
    holds: &'a H,
}
impl<'a, P, H> Service<'a, P, H> {
    pub fn new(
        root: PathBuf,
        scopes: Vec<Scope>,
        root_scope: Option<Scope>,
        spend: &'a P,
        holds: &'a H,
    ) -> Self {
        Self {
            root,
            scopes,
            root_scope,
            spend,
            holds,
        }
    }
}
impl<P, H> Service<'_, P, H>
where
    P: Provide<CostReport, Query = SpendQuery, Value = CostReport, Error = FactoryError>,
    H: Provide<
        BudgetHoldsFact,
        Query = BudgetHoldsQuery,
        Value = BudgetHoldsFact,
        Error = FactoryError,
    >,
{
    pub async fn report(
        &self,
        scope: Option<&str>,
        group_by: CostGroupBy,
        now: DateTime<Utc>,
    ) -> Result<budget::Report> {
        let catalogue = self.catalogue().await?;
        let month = budget::Month::at(now).map_err(FactoryError::BadRequest)?;
        let asked = scope
            .map(|name| resolve_scope(&self.scopes, name))
            .transpose()?;
        let mut scopes: Vec<&Scope> = self
            .scopes
            .iter()
            .filter(|candidate| {
                asked.is_none_or(|asked| {
                    candidate.path == asked.path
                        || scope_ancestors(&self.scopes, candidate)
                            .iter()
                            .any(|parent| parent.path == asked.path)
                        || (catalogue.scopes.contains_key(&candidate.id)
                            && scope_ancestors(&self.scopes, asked)
                                .iter()
                                .any(|parent| parent.path == candidate.path))
                })
            })
            .collect();
        if let Some(asked) = asked {
            if !scopes.iter().any(|s| s.id == asked.id) {
                scopes.push(asked);
            }
        } else if let Some(root) = self.root_scope.as_ref() {
            if !scopes.iter().any(|s| s.id == root.id) {
                scopes.push(root);
            }
        }
        scopes.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.id.cmp(&b.id)));
        let spend = self
            .month_spend(
                asked.map(|s| s.name.clone()),
                group_by,
                SpendPrice::ApiPrice,
                &month,
            )
            .await?;
        let exempt: Vec<String> = catalogue.exempt_tasks.iter().cloned().collect();
        let held = self.holds_on(&catalogue, &scopes, exempt, now).await?;
        let holds = held.holds;
        let mut budgets = Vec::new();
        for target in scopes {
            let authored = catalogue.scopes.get(&target.id);
            let counts = authored.map(|b| b.counts).unwrap_or_default();
            let is_selected = spend.scope.as_deref() == Some(&target.name);
            let scoped = if is_selected && group_by == CostGroupBy::Scope && counts.is_api() {
                spend.clone()
            } else {
                self.month_spend(
                    Some(target.name.clone()),
                    CostGroupBy::Scope,
                    counts,
                    &month,
                )
                .await?
            };
            let relation = match asked {
                Some(asked) if target.path == asked.path => "selected",
                Some(asked)
                    if scope_ancestors(&self.scopes, asked)
                        .iter()
                        .any(|parent| parent.path == target.path) =>
                {
                    "ancestor"
                }
                Some(_) => "descendant",
                None => "instance",
            };
            budgets.push(card(target, relation, authored, scoped, &month, &holds));
        }
        let mut findings: Vec<String> = catalogue.scopes.keys().filter(|id| !self.scopes.iter().any(|s| &s.id == *id)
            && !self.root_scope.as_ref().is_some_and(|s| &s.id == *id)
            && !asked.is_some_and(|s| &s.id == *id))
            .map(|id| format!("Budget scope id {id:?} is not a configured scope; authored intent was preserved")).collect();
        findings.extend(held.unknown_tasks.iter().map(|id| {
            format!("exempt_tasks names {id:?}, and no task has that id, so it exempts nothing; `factory task show` prints a task's full id")
        }));
        Ok(budget::Report {
            catalogue: budget::catalogue_path(&self.root).display().to_string(),
            month,
            group_by,
            spend,
            budgets,
            findings,
        })
    }

    /// The budgets whose owner is to hear that they reached a step: one it
    /// names, or the limit of one that holds. Nothing else is read for them,
    /// so an instance with no such budget pays for reading one file.
    pub async fn reached(&self, now: DateTime<Utc>) -> Result<Vec<budget::Reached>> {
        let catalogue = self.catalogue().await?;
        let month = budget::Month::at(now).map_err(FactoryError::BadRequest)?;
        let root = self
            .root_scope
            .iter()
            .filter(|root| !self.scopes.iter().any(|s| s.id == root.id));
        let asks = |s: &&Scope| {
            catalogue
                .scopes
                .get(&s.id)
                .is_some_and(budget::MonthlyLimit::has_steps)
        };
        let scopes: Vec<&Scope> = self.scopes.iter().chain(root).filter(asks).collect();
        let holds = self
            .holds_on(&catalogue, &scopes, Vec::new(), now)
            .await?
            .holds;
        let mut reached = Vec::new();
        for target in scopes {
            let authored = &catalogue.scopes[&target.id];
            let spent = self
                .month_spend(
                    Some(target.name.clone()),
                    CostGroupBy::Scope,
                    authored.counts,
                    &month,
                )
                .await?;
            let budget = card(target, "instance", Some(authored), spent, &month, &holds);
            if let Some(step) = budget.step {
                reached.push(budget::Reached {
                    step,
                    named: authored.warn_at.contains(&step),
                    month: month.name(),
                    budget,
                });
            }
        }
        Ok(reached)
    }

    async fn catalogue(&self) -> Result<budget::Catalogue> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || budget::load(&root))
            .await
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("budget catalogue read: {e}")))?
            .map_err(FactoryError::BadRequest)
    }

    /// What L4 does about those of `scopes` whose budget holds, and which of
    /// the `exempt` ids it has no task for. Most budgets do not hold, and then
    /// nobody is asked.
    async fn holds_on(
        &self,
        catalogue: &budget::Catalogue,
        scopes: &[&Scope],
        exempt: Vec<String>,
        now: DateTime<Utc>,
    ) -> Result<BudgetHoldsFact> {
        let limits: Vec<_> = scopes
            .iter()
            .filter_map(|s| {
                Some(
                    catalogue
                        .scopes
                        .get(&s.id)?
                        .as_input(s.id.clone(), s.name.clone()),
                )
            })
            .filter(|limit| limit.holds)
            .collect();
        if limits.is_empty() && exempt.is_empty() {
            return Ok(BudgetHoldsFact::default());
        }
        let query = BudgetHoldsQuery {
            limits,
            exempt_tasks: exempt,
            now: Some(now),
        };
        Facts::<L6>::new()
            .get::<BudgetHoldsFact, _>(self.holds, &query)
            .await
    }

    /// At the exact first instant of a month the logical window is empty.
    /// This is known empty spend, not a failed/missing observation.
    pub async fn month_spend(
        &self,
        scope: Option<String>,
        group_by: CostGroupBy,
        counts: SpendPrice,
        month: &budget::Month,
    ) -> Result<CostReport> {
        if month.from == month.as_of {
            return Ok(CostReport {
                basis: factory_kernel::SpendBasis::Started,
                finished: None,
                group_by,
                from: month.from,
                to: month.as_of,
                scope,
                rows: Vec::new(),
                total: CostRow::new("total", None),
                unattributed_runs: 0,
                daily: Vec::new(),
            });
        }
        Facts::<L6>::new()
            .get::<CostReport, _>(
                self.spend,
                &SpendQuery {
                    scope,
                    from: Some(month.from),
                    to: Some(month.as_of),
                    group_by,
                    counts,
                    ..Default::default()
                },
            )
            .await
    }
}

fn card(
    target: &Scope,
    relation: &str,
    authored: Option<&budget::MonthlyLimit>,
    scoped: CostReport,
    month: &budget::Month,
    holds: &[BudgetHold],
) -> budget::ScopeBudget {
    let limit = authored.map(|b| b.monthly_usd);
    budget::ScopeBudget {
        id: target.id.clone(),
        scope: target.name.clone(),
        path: target.path.display().to_string(),
        relation: relation.into(),
        monthly_usd: limit,
        assessment: budget::assess(limit, &scoped.total, scoped.unattributed_runs, month),
        counts: authored.map(|b| b.counts).unwrap_or_default(),
        on_exceeded: authored.map(|b| b.on_exceeded).unwrap_or_default(),
        run_usd: authored.and_then(|b| b.run_usd),
        step: authored.and_then(|b| b.step(scoped.total.cost_usd)),
        hold: holds.iter().find(|hold| hold.id == target.id).cloned(),
        spent: scoped.total,
        unattributed_runs: scoped.unattributed_runs,
        daily: scoped.daily,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_kernel::{FactProvider, SpendBasis, L4};
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    };

    #[derive(Default)]
    struct Spend {
        calls: Mutex<Vec<SpendQuery>>,
        value: AtomicUsize,
        fail: AtomicBool,
    }
    impl FactProvider for Spend {
        type Level = L4;
    }
    #[async_trait::async_trait]
    impl Provide<CostReport> for Spend {
        type Query = SpendQuery;
        type Value = CostReport;
        type Error = FactoryError;
        async fn get(&self, query: &SpendQuery) -> Result<CostReport> {
            self.calls.lock().unwrap().push(query.clone());
            if self.fail.load(Ordering::SeqCst) {
                return Err(FactoryError::BadRequest("spend unavailable".into()));
            }
            assert_eq!(query.basis, SpendBasis::Started);
            Ok(CostReport {
                basis: query.basis,
                finished: None,
                group_by: query.group_by,
                from: query.from.unwrap(),
                to: query.to.unwrap(),
                scope: query.scope.clone(),
                rows: Vec::new(),
                total: CostRow {
                    runs: 1,
                    cost_usd: self.value.load(Ordering::SeqCst) as f64,
                    ..Default::default()
                },
                unattributed_runs: 0,
                daily: Vec::new(),
            })
        }
    }
    /// Answers what it was given of the budgets it is asked about.
    #[derive(Default)]
    struct Holds {
        asked: Mutex<Vec<BudgetHoldsQuery>>,
        holds: Vec<factory_kernel::BudgetHold>,
    }
    impl FactProvider for Holds {
        type Level = L4;
    }
    #[async_trait::async_trait]
    impl Provide<BudgetHoldsFact> for Holds {
        type Query = BudgetHoldsQuery;
        type Value = BudgetHoldsFact;
        type Error = FactoryError;
        async fn get(&self, query: &BudgetHoldsQuery) -> Result<BudgetHoldsFact> {
            self.asked.lock().unwrap().push(query.clone());
            Ok(BudgetHoldsFact {
                holds: self.holds.clone(),
                unknown_tasks: query
                    .exempt_tasks
                    .iter()
                    .filter(|id| *id != "known")
                    .cloned()
                    .collect(),
            })
        }
    }
    struct Root(PathBuf);
    impl Root {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("factory-budget-owner-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(budget::budgets_dir(&path)).unwrap();
            Self(path)
        }
        fn limits(&self, raw: &str) {
            std::fs::write(budget::catalogue_path(&self.0), raw).unwrap();
        }
    }
    impl Drop for Root {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }
    fn scope(id: &str, name: &str, path: &str) -> Scope {
        Scope {
            id: id.into(),
            name: name.into(),
            path: path.into(),
        }
    }
    fn scopes() -> Vec<Scope> {
        vec![
            scope("root", "company", "."),
            scope("work", "work", "projects/work"),
            scope("child", "child", "projects/work/deep"),
            scope("fake", "work/fake", "projects/work-other"),
        ]
    }
    fn now() -> DateTime<Utc> {
        "2026-10-16T12:00:00Z".parse().unwrap()
    }
    fn service<'a>(root: &Root, spend: &'a Spend) -> Service<'a, Spend, Holds> {
        static NONE: Holds = Holds {
            asked: Mutex::new(Vec::new()),
            holds: Vec::new(),
        };
        holding(root, spend, &NONE)
    }
    fn holding<'a>(root: &Root, spend: &'a Spend, holds: &'a Holds) -> Service<'a, Spend, Holds> {
        Service::new(
            root.0.clone(),
            scopes(),
            Some(scope("root", "company", ".")),
            spend,
            holds,
        )
    }

    #[tokio::test]
    async fn each_budget_says_what_it_counts_and_only_one_that_holds_is_asked_about() {
        let root = Root::new();
        let spend = Spend::default();
        spend.value.store(10, Ordering::SeqCst);
        let hold = factory_kernel::BudgetHold {
            id: "work".into(),
            waiting: 2,
            until: "2026-11-01T00:00:00Z".parse().unwrap(),
            released: None,
        };
        let holds = Holds {
            holds: vec![hold.clone()],
            ..Default::default()
        };
        root.limits(
            "version: 1\nscopes:\n  root: {monthly_usd: 50}\n  work: {monthly_usd: 10, on_exceeded: hold, counts: plan_price}\n  \
             child: {monthly_usd: 20, warn_at: [50], run_usd: 3}\n",
        );
        let report = holding(&root, &spend, &holds)
            .report(Some("work"), CostGroupBy::Scope, now())
            .await
            .unwrap();
        let card = |id: &str| report.budgets.iter().find(|b| b.id == id).unwrap();
        assert_eq!(
            (
                card("work").counts,
                card("work").step,
                card("work").hold.as_ref()
            ),
            (SpendPrice::PlanPrice, Some(100), Some(&hold))
        );
        assert_eq!(
            (
                card("child").counts,
                card("child").step,
                card("child").run_usd
            ),
            (SpendPrice::ApiPrice, Some(50), Some(3.0))
        );
        assert_eq!(
            (card("root").step, card("root").hold.is_none()),
            (None, true)
        );
        let reached = holding(&root, &spend, &holds).reached(now()).await.unwrap();
        let steps: Vec<_> = reached
            .iter()
            .map(|r| (r.budget.id.as_str(), r.step, r.named, r.month.as_str()))
            .collect();
        assert_eq!(
            steps,
            [
                ("work", 100, false, "2026-10"),
                ("child", 50, true, "2026-10")
            ],
            "the root's asks for none"
        );
        assert_eq!(reached[0].budget.hold, Some(hold.clone()));
        assert_eq!(
            spend.calls.lock().unwrap().split_off(4).len(),
            2,
            "and is not even read"
        );
        let asked = holds.asked.lock().unwrap();
        assert_eq!(asked.len(), 2);
        assert_eq!(
            (
                asked[0].limits.len(),
                asked[0].limits[0].id.as_str(),
                asked[0].now
            ),
            (1, "work", Some(now()))
        );
        // What is shown beside the budgets is at list price, and a budget
        // that counts something else has a read of its own.
        let calls = spend.calls.lock().unwrap();
        let seen: Vec<_> = calls
            .iter()
            .map(|q| (q.scope.as_deref().unwrap(), q.counts))
            .collect();
        assert_eq!(
            seen,
            [
                ("work", SpendPrice::ApiPrice),
                ("company", SpendPrice::ApiPrice),
                ("work", SpendPrice::PlanPrice),
                ("child", SpendPrice::ApiPrice)
            ]
        );
    }

    /// Somebody who writes half an id down is not to find out from a backup
    /// that did not run.
    #[tokio::test]
    async fn an_exempted_id_no_task_has_is_a_finding_even_while_nothing_holds() {
        let root = Root::new();
        let (spend, holds) = (Spend::default(), Holds::default());
        root.limits("version: 1\nscopes: {work: {monthly_usd: 10}}\nexempt_tasks: [known, 4f2a]\n");
        let owner = holding(&root, &spend, &holds);
        let report = owner
            .report(None, CostGroupBy::Scope, now())
            .await
            .unwrap();
        assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
        assert!(
            report.findings[0].contains("\"4f2a\"") && report.findings[0].contains("exempts nothing"),
            "{}",
            report.findings[0]
        );
        // The owner's messages say nothing of it, and so nobody is asked.
        assert!(owner.reached(now()).await.unwrap().is_empty());
        assert_eq!(holds.asked.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn live_budget_reads_exact_scope_subtrees_and_independent_ancestor_caps() {
        let root = Root::new();
        let spend = Spend::default();
        root.limits("version: 1\nscopes: {root: {monthly_usd: 50}, work: {monthly_usd: 10}, child: {monthly_usd: 20}}\n");
        spend.value.store(3, Ordering::SeqCst);
        let report = service(&root, &spend)
            .report(Some("projects/work"), CostGroupBy::Scope, now())
            .await
            .unwrap();
        assert_eq!(report.spend.scope.as_deref(), Some("work"));
        assert_eq!(
            report.spend.total.cost_usd, 3.0,
            "overlapping budgets never sum into spend"
        );
        assert_eq!(
            report
                .budgets
                .iter()
                .map(|b| (b.scope.as_str(), b.relation.as_str()))
                .collect::<Vec<_>>(),
            [
                ("company", "ancestor"),
                ("work", "selected"),
                ("child", "descendant")
            ]
        );
        assert_eq!(
            report
                .budgets
                .iter()
                .map(|b| b.monthly_usd)
                .collect::<Vec<_>>(),
            [Some(50.0), Some(10.0), Some(20.0)]
        );
        let calls = spend.calls.lock().unwrap();
        assert_eq!(
            calls.iter().map(|q| q.scope.as_deref()).collect::<Vec<_>>(),
            [Some("work"), Some("company"), Some("child")]
        );
        for q in calls.iter() {
            assert_eq!(q.from, Some(report.month.from));
            assert_eq!(q.to, Some(report.month.as_of));
        }
    }

    #[tokio::test]
    async fn authored_intent_and_lower_spend_are_reread_without_a_status_cache() {
        let root = Root::new();
        let spend = Spend::default();
        root.limits("version: 1\nscopes: {work: {monthly_usd: 10}, removed: {monthly_usd: 90}}\n");
        let owner = service(&root, &spend);
        let first = owner
            .report(Some("work"), CostGroupBy::Scope, now())
            .await
            .unwrap();
        assert_eq!(first.budgets[0].monthly_usd, Some(10.0));
        assert_eq!(first.findings, ["Budget scope id \"removed\" is not a configured scope; authored intent was preserved"]);
        root.limits("version: 1\nscopes: {work: {monthly_usd: 20}}\n");
        spend.value.store(7, Ordering::SeqCst);
        let next = owner
            .report(Some("work"), CostGroupBy::Scope, now())
            .await
            .unwrap();
        assert_eq!(next.budgets[0].monthly_usd, Some(20.0));
        assert_eq!(next.spend.total.cost_usd, 7.0);
        assert!(next.findings.is_empty());
        spend.fail.store(true, Ordering::SeqCst);
        assert!(owner
            .report(Some("work"), CostGroupBy::Scope, now())
            .await
            .unwrap_err()
            .to_string()
            .contains("spend unavailable"));
        spend.fail.store(false, Ordering::SeqCst);
        assert!(owner
            .report(Some("work"), CostGroupBy::Scope, now())
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn exact_month_start_is_known_empty_and_never_calls_even_a_failing_provider() {
        let root = Root::new();
        let spend = Spend::default();
        spend.fail.store(true, Ordering::SeqCst);
        root.limits("version: 1\nscopes: {work: {monthly_usd: 0}}\n");
        let midnight = "2026-10-01T00:00:00Z".parse().unwrap();
        for group in [
            CostGroupBy::Scope,
            CostGroupBy::Task,
            CostGroupBy::Agent,
            CostGroupBy::Issue,
            CostGroupBy::Provider,
            CostGroupBy::Workflow,
        ] {
            let report = service(&root, &spend)
                .report(Some("work"), group, midnight)
                .await
                .unwrap();
            assert_eq!(report.spend.group_by, group);
            assert_eq!(report.spend.from, report.spend.to);
            assert_eq!(report.spend.total, CostRow::new("total", None));
            assert_eq!(report.spend.unattributed_runs, 0);
            assert!(report.spend.rows.is_empty() && report.spend.daily.is_empty());
        }
        assert!(spend.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn invalid_intent_and_unknown_or_ambiguous_scopes_fail_before_spend_is_read() {
        let root = Root::new();
        let spend = Spend::default();
        root.limits("version: 1\nscopes: {work: {monthly_usd: -1}}\n");
        assert!(service(&root, &spend)
            .report(Some("work"), CostGroupBy::Scope, now())
            .await
            .is_err());
        root.limits("version: 1\nscopes: {}\n");
        assert!(matches!(
            service(&root, &spend)
                .report(Some("missing"), CostGroupBy::Scope, now())
                .await,
            Err(FactoryError::NoSuchScope(_))
        ));
        let holds = Holds::default();
        let owner = Service::new(
            root.0.clone(),
            vec![
                scope("a", "a/work", "a/work"),
                scope("b", "b/work", "b/work"),
            ],
            None,
            &spend,
            &holds,
        );
        assert!(owner
            .report(Some("work"), CostGroupBy::Scope, now())
            .await
            .unwrap_err()
            .to_string()
            .contains("could mean any of"));
        assert!(spend.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unregistered_root_card_and_grouped_spend_preserve_existing_selection_rules() {
        let root = Root::new();
        let spend = Spend::default();
        root.limits("version: 1\nscopes: {root-only: {monthly_usd: 50}}\n");
        let holds = Holds::default();
        let owner = Service::new(
            root.0.clone(),
            vec![scope("work", "work", "projects/work")],
            Some(scope("root-only", "company", ".")),
            &spend,
            &holds,
        );
        let all = owner.report(None, CostGroupBy::Agent, now()).await.unwrap();
        assert_eq!(all.spend.scope, None);
        assert_eq!(all.spend.group_by, CostGroupBy::Agent);
        assert_eq!(
            all.budgets
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>(),
            ["root-only", "work"]
        );
        assert!(all.findings.is_empty());
        let calls = spend.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .map(|q| (q.scope.as_deref(), q.group_by))
                .collect::<Vec<_>>(),
            [
                (None, CostGroupBy::Agent),
                (Some("company"), CostGroupBy::Scope),
                (Some("work"), CostGroupBy::Scope)
            ]
        );
    }
}
