//! What work cost at the price of the plan it ran on (#471).
//!
//! An account is either paid by use, and its work cost what the API asks for
//! it, or it is a subscription, and its work cost the part of the plan it
//! used. That part is what the provider's weekly window says: a run that took
//! 10% of a week's use cost 10% of a week's price. The weekly window and not
//! the shorter one, because the shorter one fills up many times in a week and
//! nobody pays for it again each time.
//!
//! What has no such figure is unknown, never free and never at list price: an
//! account nobody gave a price, a run no account is known for, a share that
//! could not be told apart from another run's. Standing agents have no share
//! at all, so on a subscription theirs is always unknown.
use crate::standing_usage::{Gaps, StandingUsage};
use crate::usage::{RunUsage, TokenCounts};
use factory_kernel::SpendPrice;
use std::borrow::Cow;
use std::collections::BTreeMap;

/// The window whose use is the plan's price.
const WEEK_MINUTES: u32 = 7 * 24 * 60;
/// The weeks in an average month of 365.25 / 12 days.
const WEEKS_A_MONTH: f64 = 365.25 / 12.0 / 7.0;

/// How one AI account is paid for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Billing {
    /// By use, at the API's price.
    Key,
    /// By the month, whatever is used. `None` when nobody said how much.
    Plan { monthly_usd: Option<f64> },
}

/// Every account the instance declares, by its name.
pub type Accounts = BTreeMap<String, Billing>;

/// A run's use with its cost at `counts`. Everything else stays as measured.
pub fn run<'a>(
    usage: &'a RunUsage,
    account: Option<&str>,
    counts: SpendPrice,
    accounts: &Accounts,
) -> Cow<'a, RunUsage> {
    if counts.is_api() || usage.no_model {
        return Cow::Borrowed(usage);
    }
    let (cost_usd, gaps) = match account.and_then(|name| accounts.get(name)) {
        Some(Billing::Key) => return Cow::Borrowed(usage),
        Some(Billing::Plan {
            monthly_usd: Some(monthly),
        }) => of_the_plan(usage, *monthly),
        Some(Billing::Plan { monthly_usd: None }) | None => (None, false),
    };
    let pricing_sources = match (cost_usd, account) {
        (Some(_), Some(name)) => vec![format!("plan price of {name}, worked out by Factory")],
        _ => Vec::new(),
    };
    Cow::Owned(RunUsage {
        cost_usd,
        partial: usage.partial || gaps,
        pricing_sources,
        ..usage.clone()
    })
}

/// The part of the plan a run used, in dollars, and whether some of it could
/// not be told.
fn of_the_plan(usage: &RunUsage, monthly_usd: f64) -> (Option<f64>, bool) {
    let weekly = |minutes: Option<u32>| minutes.is_none_or(|minutes| minutes == WEEK_MINUTES);
    let gaps = usage
        .plan_share_unknowns
        .iter()
        .any(|gap| weekly(gap.window_minutes));
    let mut weeks = usage
        .plan_share
        .iter()
        .filter(|share| weekly(Some(share.window_minutes)))
        .peekable();
    if weeks.peek().is_some() {
        let percent: f64 = weeks.map(|share| share.used_percent).sum();
        return (Some(percent / 100.0 * monthly_usd / WEEKS_A_MONTH), gaps);
    }
    if gaps {
        return (None, false);
    }
    // The week did not move while the run went, in the steps the provider
    // counts in. That is nothing used, unless a shorter window did move.
    (
        Some(0.0),
        !usage.plan_share.is_empty() || !usage.plan_share_unknowns.is_empty(),
    )
}

/// A standing agent's booked use with its cost at `counts`.
pub fn standing<'a>(
    used: &'a StandingUsage,
    counts: SpendPrice,
    accounts: &Accounts,
) -> Cow<'a, StandingUsage> {
    let account = used
        .provider_account
        .as_ref()
        .and_then(|name| accounts.get(name));
    let nothing = |tokens: &TokenCounts| {
        [
            tokens.input,
            tokens.output,
            tokens.cache_read,
            tokens.cache_write,
        ]
        .into_iter()
        .flatten()
        .all(|count| count == 0)
    };
    let free = used.cost_usd.unwrap_or(0.0) == 0.0 && nothing(&used.tokens);
    if counts.is_api() || free || account == Some(&Billing::Key) {
        return Cow::Borrowed(used);
    }
    let mut priced = used.clone();
    priced.cost_usd = None;
    priced.pricing_sources.clear();
    // Lost, not open: no later reading brings a share of the plan.
    priced.lost = Gaps {
        cost: true,
        ..priced.lost
    };
    Cow::Owned(priced)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{PlanShare, PlanShareAttribution, PlanShareUnknown, UsageState};

    fn accounts() -> Accounts {
        BTreeMap::from([
            (
                "plan".to_string(),
                Billing::Plan {
                    monthly_usd: Some(WEEKS_A_MONTH * 50.0),
                },
            ),
            ("unpriced".to_string(), Billing::Plan { monthly_usd: None }),
            ("key".to_string(), Billing::Key),
        ])
    }
    /// Nobody works out a share for a standing agent, so at the plan's price
    /// what it used on a subscription is unknown, and never free.
    #[test]
    fn a_standing_agent_on_a_subscription_is_unknown_at_the_plans_price() {
        let used = |account: Option<&str>, usd: Option<f64>| -> StandingUsage {
            serde_json::from_value(serde_json::json!({
                "agent": "work/one", "scope": "work", "name": "one", "provider_account": account, "source": "test",
                "hour": "2027-01-02T00:00:00Z", "at": "2027-01-02T00:10:00Z", "tokens": { "input": usd.map(|_| 10) }, "cost_usd": usd }))
            .unwrap()
        };
        let at_plan = |account, usd| {
            let used = used(account, usd);
            let priced = standing(&used, SpendPrice::PlanPrice, &accounts()).into_owned();
            (priced.cost_usd, priced.lost.cost)
        };
        assert_eq!(at_plan(Some("plan"), Some(3.0)), (None, true));
        assert_eq!(at_plan(Some("unpriced"), Some(3.0)), (None, true));
        assert_eq!(
            at_plan(None, Some(3.0)),
            (None, true),
            "nobody knows who pays"
        );
        assert_eq!(at_plan(Some("key"), Some(3.0)), (Some(3.0), false));
        assert_eq!(
            at_plan(Some("plan"), None),
            (None, false),
            "it used nothing"
        );
        let same = used(Some("plan"), Some(3.0));
        assert_eq!(*standing(&same, SpendPrice::ApiPrice, &accounts()), same);
    }

    fn usage(shares: &[(u32, f64)], gaps: &[Option<u32>]) -> RunUsage {
        let at = "2027-01-02T00:00:00Z".parse().unwrap();
        RunUsage {
            state: UsageState::Known,
            reason: None,
            cost_usd: Some(7.0),
            pricing_sources: vec!["list".into()],
            plan_share: shares
                .iter()
                .map(|(window_minutes, used_percent)| PlanShare {
                    provider_account: "plan".into(),
                    provider: None,
                    plan_type: None,
                    window_minutes: *window_minutes,
                    resets_at: "x".into(),
                    used_percent: *used_percent,
                    attribution: PlanShareAttribution::Direct,
                    attribution_quality: None,
                    as_of: at,
                })
                .collect(),
            plan_share_unknowns: gaps
                .iter()
                .map(|window_minutes| PlanShareUnknown {
                    provider_account: None,
                    window_minutes: *window_minutes,
                    resets_at: None,
                    from: None,
                    to: None,
                    reason: "made up".into(),
                })
                .collect(),
            ..RunUsage::unknown("", 2)
        }
    }
    /// Cost and partial, at the plan's price: a week of it is $50.
    fn cost(usage: &RunUsage, account: Option<&str>) -> (Option<f64>, bool) {
        let priced = run(usage, account, SpendPrice::PlanPrice, &accounts());
        (
            priced.cost_usd.map(|usd| (usd * 1e6).round() / 1e6),
            priced.partial,
        )
    }

    #[test]
    fn a_run_on_a_subscription_costs_its_part_of_the_week() {
        let used = usage(
            &[(WEEK_MINUTES, 10.0), (300, 60.0), (WEEK_MINUTES, 2.0)],
            &[],
        );
        assert_eq!(
            cost(&used, Some("plan")),
            (Some(6.0), false),
            "the shorter window is not paid again"
        );
        assert_eq!(
            run(&used, Some("plan"), SpendPrice::PlanPrice, &accounts()).pricing_sources,
            ["plan price of plan, worked out by Factory"]
        );
        assert_eq!(
            cost(
                &usage(&[(WEEK_MINUTES, 10.0)], &[Some(WEEK_MINUTES)]),
                Some("plan")
            ),
            (Some(5.0), true)
        );
        assert_eq!(
            cost(&usage(&[(WEEK_MINUTES, 10.0)], &[Some(300)]), Some("plan")),
            (Some(5.0), false)
        );
        assert_eq!(
            cost(&usage(&[], &[]), Some("plan")),
            (Some(0.0), false),
            "a week that did not move"
        );
        assert_eq!(
            cost(&usage(&[(300, 4.0)], &[]), Some("plan")),
            (Some(0.0), true),
            "a little was used"
        );
    }

    #[test]
    fn what_has_no_plan_figure_is_unknown_and_never_at_list_price() {
        let gap = usage(&[], &[Some(WEEK_MINUTES)]);
        assert_eq!(cost(&gap, Some("plan")).0, None);
        assert_eq!(cost(&usage(&[], &[None]), Some("plan")).0, None);
        let used = usage(&[(WEEK_MINUTES, 10.0)], &[]);
        for account in [Some("unpriced"), Some("gone"), None] {
            assert_eq!(cost(&used, account).0, None, "{account:?}");
        }
        assert_eq!(
            cost(&used, Some("key")),
            (Some(7.0), false),
            "a key is paid by use"
        );
        assert_eq!(
            *run(&gap, None, SpendPrice::ApiPrice, &accounts()),
            gap,
            "the list price asks for no account"
        );
        let script = RunUsage {
            no_model: true,
            cost_usd: Some(0.0),
            ..usage(&[], &[None])
        };
        assert_eq!(
            cost(&script, None),
            (Some(0.0), false),
            "a script starts no model"
        );
    }
}
