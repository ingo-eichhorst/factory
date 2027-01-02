//! The AI accounts behind the agents, as the Agent observation page shows them
//! (#470): how full each is, when it is reset, how old that is, who uses it,
//! and whether new runs wait for it.
//!
//! The root config declares an account, L2 says what the session observer knows
//! of it, and L4 what runs and standing agents were last told. Which of the two
//! counts is `factory_process::account_wait`'s to say, the same as at dispatch.
//! One pure function over plain values, which names no address and no number of
//! an account: a declared one goes by its declared name, any other by the digest
//! L2 made of the observer's reference.

use crate::config::{Infrastructure, Provider, ProviderKind};
use crate::observation::Missing;
use chrono::{DateTime, Utc};
use factory_kernel::session_observation::AccountStanding;
pub use factory_kernel::{window_name, AccountHold, AccountWindow, WindowState};
use factory_kernel::{AccountReadings, Observed};
use factory_process::account_wait::{full, limits, LimitsFrom};
use serde::{Deserialize, Serialize};

/// The whole answer: the declared accounts in their order, then the ones that
/// were only seen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountsReport {
    pub at: DateTime<Utc>,
    /// The session observer asked.
    pub observer: String,
    pub accounts: Vec<AccountRow>,
    /// What this answer cannot say, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<Missing>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountRow {
    /// Its declared name. `None` when it was seen and nobody declared it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What Factory calls the observer's reference to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ProviderKind>,
    /// As declared, or as the observer names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AccountAgent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowRow>,
    /// Who said `windows`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<LimitsFrom>,
    /// Why there are none, or what to do about the row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Set when new runs wait for its reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<WaitRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountAgent {
    pub scope: String,
    pub agent: String,
    pub harness: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowRow {
    #[serde(flatten)]
    pub window: AccountWindow,
    pub state: WindowState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitRow {
    /// From how many percent on new runs wait.
    pub at_percent: f64,
    /// The window that holds them now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<AccountHold>,
    pub waiting: u32,
}

/// What `report` puts together. Plain values: nothing in it asks anybody.
pub struct Given<'a> {
    pub at: DateTime<Utc>,
    pub infrastructure: &'a Infrastructure,
    /// Every agent of the scopes asked about, and the account it is on.
    pub agents: Vec<(String, AccountAgent)>,
    /// Whether that is the whole instance. A part of it shows only the
    /// accounts its own agents use.
    pub whole: bool,
    pub told: Observed<Vec<AccountStanding>>,
    pub last: &'a [AccountReadings],
}

pub fn report(given: Given) -> AccountsReport {
    let seen = given.told.value.as_deref().unwrap_or_default();
    let declared = &given.infrastructure.providers;
    let mut accounts: Vec<AccountRow> = declared
        .iter()
        .map(|provider| declared_row(provider, seen, &given))
        .filter(|row| given.whole || !row.agents.is_empty())
        .collect();
    if given.whole {
        let known = |standing: &&AccountStanding| {
            declared
                .iter()
                .any(|provider| provider.observer_account.as_deref() == Some(&standing.account))
        };
        accounts.extend(
            seen.iter()
                .filter(|standing| !known(standing))
                .map(|standing| seen_row(standing, &given)),
        );
    }
    let mut missing = Vec::new();
    if let Some(why) = &given.told.unknown {
        missing.push(Missing {
            what: "accounts".into(),
            why: format!(
                "No observer says how whole accounts stand ({why}). Shown is what runs and standing agents here were last told, so use elsewhere on an account shows only once one of them hears of it, and an account nobody declared is not listed."
            ),
        });
    }
    AccountsReport {
        at: given.at,
        observer: given.told.source,
        accounts,
        missing,
    }
}

fn declared_row(provider: &Provider, seen: &[AccountStanding], given: &Given) -> AccountRow {
    let agents = given
        .agents
        .iter()
        .filter(|(account, _)| *account == provider.name)
        .map(|(_, agent)| agent.clone());
    let told = provider
        .observer_account
        .as_ref()
        .and_then(|name| seen.iter().find(|s| s.account == *name));
    let readings = given.last.iter().find(|r| r.account == provider.name);
    let limits = limits(
        told,
        readings.map(|r| r.windows.clone()).unwrap_or_default(),
        given.at,
    );
    let note = match (provider.kind, &limits, &provider.observer_account) {
        (_, Some(_), _) => None,
        (ProviderKind::ApiKey, ..) => Some("Paid by use, so there is no window to fill.".into()),
        (_, None, Some(name)) if told.is_none() && given.told.value.is_some() => {
            Some(format!("Declared and never seen: the observer knows no account {name}, and no run or standing agent was told its limits."))
        }
        (_, None, _) => Some("Declared and never seen: no run or standing agent was told its limits so far.".into()),
    };
    let (from, windows) =
        limits.map_or((None, Vec::new()), |(from, windows)| (Some(from), windows));
    AccountRow {
        name: Some(provider.name.clone()),
        reference: provider.observer_account.clone(),
        vendor: Some(provider.vendor.clone()),
        kind: Some(provider.kind),
        plan: provider
            .plan
            .clone()
            .or_else(|| told.and_then(|told| told.plan_type.clone())),
        agents: agents.collect(),
        wait: provider.wait_at_percent.map(|at_percent| WaitRow {
            at_percent,
            full: full(&provider.name, at_percent, &windows, given.at),
            waiting: readings.map_or(0, |r| r.waiting),
        }),
        windows: rows(windows, given.at),
        from,
        note,
    }
}

fn seen_row(standing: &AccountStanding, given: &Given) -> AccountRow {
    let windows = limits(Some(standing), Vec::new(), given.at)
        .map(|(_, windows)| windows)
        .unwrap_or_default();
    // Which one it is only a person can say, so this is a hint and no match.
    let mut alike = given.infrastructure.providers.iter().filter(|provider| {
        let vendor = standing.provider.as_deref().unwrap_or_default();
        provider.kind == ProviderKind::Subscription
            && provider.observer_account.is_none()
            && provider.vendor.eq_ignore_ascii_case(vendor)
    });
    let it = match (alike.next(), alike.next()) {
        (Some(only), None) => format!("If it is {}", only.name),
        _ => "If it is one of the declared ones".into(),
    };
    AccountRow {
        name: None,
        reference: Some(standing.account.clone()),
        vendor: standing.provider.clone(),
        kind: None,
        plan: standing.plan_type.clone(),
        agents: Vec::new(),
        from: (!windows.is_empty()).then_some(LimitsFrom::Observer),
        windows: rows(windows, given.at),
        note: Some(format!(
            "Seen and not declared. {it}, give that one `observer_account: {}` in `infrastructure.providers`.",
            standing.account
        )),
        wait: None,
    }
}

/// The shorter window first.
fn rows(mut windows: Vec<AccountWindow>, now: DateTime<Utc>) -> Vec<WindowRow> {
    windows.sort_by_key(|window| window.window_minutes.unwrap_or(u32::MAX));
    windows
        .into_iter()
        .map(|window| WindowRow {
            state: window.state(now),
            window,
        })
        .collect()
}

#[cfg(test)]
#[path = "accounts_tests.rs"]
mod tests;
