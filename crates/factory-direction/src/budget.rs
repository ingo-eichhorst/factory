//! L6 authored budget intent and pure monthly assessments (#164).
//! Spend is an L4 fact; neither this catalogue nor its views invent prices
//! or derive a limit from a provider plan. No aggregate store is maintained.
use factory_kernel::{BudgetLimit, CostGroupBy, CostReport, CostRow, SpendPrice};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const MAX_CATALOGUE_BYTES: u64 = 1024 * 1024;

pub fn default_group_by() -> CostGroupBy {
    CostGroupBy::Scope
}

/// What follows when a budget reaches its limit (#471).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnExceeded {
    /// It is said, and nothing follows.
    #[default]
    Report,
    /// No new run starts in its scopes until the month is over, the limit is
    /// raised, or a person releases it. Runs that are going finish.
    Hold,
}

impl OnExceeded {
    fn is_report(&self) -> bool {
        *self == Self::Report
    }
}

/// One scope's budget. Everything but the amount is opt-in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonthlyLimit {
    pub monthly_usd: f64,
    #[serde(default, skip_serializing_if = "OnExceeded::is_report")]
    pub on_exceeded: OnExceeded,
    #[serde(default, skip_serializing_if = "SpendPrice::is_api")]
    pub counts: SpendPrice,
    /// The percentages of the limit at which the owner is told, once each.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub warn_at: BTreeSet<u32>,
    /// The most one run may cost before it is stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_usd: Option<f64>,
}

impl MonthlyLimit {
    /// Whether anybody is to hear of it before they look.
    pub fn has_steps(&self) -> bool {
        self.on_exceeded == OnExceeded::Hold || !self.warn_at.is_empty()
    }

    /// The highest step `spent` has reached, in percent of the limit. One
    /// that holds always has a step at the limit itself: work that stops
    /// starting is never only to be found by looking.
    pub fn step(&self, spent: f64) -> Option<u32> {
        let at_the_limit = (self.on_exceeded == OnExceeded::Hold).then_some(100);
        let reached =
            |step: &u32| spent.is_finite() && spent >= self.monthly_usd * f64::from(*step) / 100.0;
        self.warn_at
            .iter()
            .copied()
            .chain(at_the_limit)
            .filter(reached)
            .max()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalogue {
    pub version: u32,
    #[serde(default, deserialize_with = "unique_scopes")]
    pub scopes: BTreeMap<String, MonthlyLimit>,
    /// Ids of tasks no budget holds or stops, such as the backup. What they
    /// use still counts.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub exempt_tasks: BTreeSet<String>,
}

impl Default for Catalogue {
    fn default() -> Self {
        Self {
            version: 1,
            scopes: BTreeMap::new(),
            exempt_tasks: BTreeSet::new(),
        }
    }
}

fn unique_scopes<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<String, MonthlyLimit>, D::Error> {
    struct Unique;
    impl<'de> serde::de::Visitor<'de> for Unique {
        type Value = BTreeMap<String, MonthlyLimit>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("unique scope ids mapped to monthly USD limits")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(
            self,
            mut map: M,
        ) -> Result<Self::Value, M::Error> {
            let mut out = BTreeMap::new();
            while let Some((id, limit)) = map.next_entry::<String, MonthlyLimit>()? {
                if out.insert(id.clone(), limit).is_some() {
                    return Err(serde::de::Error::custom(format!(
                        "duplicate budget scope id {id:?}"
                    )));
                }
            }
            Ok(out)
        }
    }
    d.deserialize_map(Unique)
}

impl Catalogue {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let value: Self = serde_yaml_ng::from_str(raw).map_err(|e| e.to_string())?;
        if value.version != 1 {
            return Err(format!(
                "unsupported budget catalogue version {}",
                value.version
            ));
        }
        for (id, limit) in &value.scopes {
            if id.is_empty() || id.trim() != id {
                return Err("budget scope ids must be nonempty and unpadded".into());
            }
            if !limit.monthly_usd.is_finite() || limit.monthly_usd < 0.0 {
                return Err(format!(
                    "scope {id:?}: monthly_usd must be finite and nonnegative"
                ));
            }
            if limit
                .run_usd
                .is_some_and(|usd| !usd.is_finite() || usd <= 0.0)
            {
                return Err(format!(
                    "scope {id:?}: run_usd must be finite and above zero"
                ));
            }
            if limit
                .warn_at
                .iter()
                .any(|percent| !(1..=MAX_PERCENT).contains(percent))
            {
                return Err(format!(
                    "scope {id:?}: warn_at takes percentages from 1 to {MAX_PERCENT}"
                ));
            }
        }
        if value
            .exempt_tasks
            .iter()
            .any(|id| id.is_empty() || id.trim() != id)
        {
            return Err("exempt_tasks takes task ids, nonempty and unpadded".into());
        }
        Ok(value)
    }

    /// The budgets that can hold or stop `task`, out of those of the scopes in
    /// `chain` (id and name, the root first): L4's input, with no spend and no
    /// verdict in it. None for a task that is exempt.
    pub fn limits_on(
        &self,
        task: &str,
        chain: impl IntoIterator<Item = (String, String)>,
    ) -> Vec<BudgetLimit> {
        if self.exempt_tasks.contains(task) {
            return Vec::new();
        }
        chain
            .into_iter()
            .filter_map(|(id, scope)| self.scopes.get(&id).map(|limit| limit.as_input(id, scope)))
            .filter(|limit| limit.holds || limit.run_usd.is_some())
            .collect()
    }
}

/// Far enough past the limit to still tell one overrun from another.
const MAX_PERCENT: u32 = 1000;

impl MonthlyLimit {
    pub fn as_input(&self, id: String, scope: String) -> BudgetLimit {
        BudgetLimit {
            id,
            scope,
            monthly_usd: self.monthly_usd,
            counts: self.counts,
            holds: self.on_exceeded == OnExceeded::Hold,
            run_usd: self.run_usd,
        }
    }
}

pub fn budgets_dir(root: &Path) -> PathBuf {
    root.join(".factory/budgets")
}
pub fn catalogue_path(root: &Path) -> PathBuf {
    budgets_dir(root).join("limits.yaml")
}

/// Re-read authored intent, never create it. Missing means no limit;
/// malformed, oversized, symlink or special-file intent is never ignored.
pub fn load(root: &Path) -> Result<Catalogue, String> {
    use std::io::Read;
    let path = catalogue_path(root);
    let metadata = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Catalogue::default()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
        Ok(metadata) => metadata,
    };
    if !metadata.is_file() || metadata.len() > MAX_CATALOGUE_BYTES {
        return Err(format!(
            "{}: expected a regular catalogue file of at most 1 MiB",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .and_then(|file| file.take(MAX_CATALOGUE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_CATALOGUE_BYTES {
        return Err(format!("{}: catalogue exceeds 1 MiB", path.display()));
    }
    let raw = std::str::from_utf8(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    Catalogue::parse(raw).map_err(|e| format!("{}: {e}", path.display()))
}

pub use factory_assurance::budget::{assess, Assessment, Month, State};
pub use factory_kernel::{BudgetHold, BudgetRelease};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScopeBudget {
    pub id: String,
    pub scope: String,
    pub path: String,
    /// Parent cards can include spending outside the selected subtree.
    pub relation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_usd: Option<f64>,
    pub spent: CostRow,
    pub unattributed_runs: u32,
    pub daily: Vec<factory_kernel::DailySpend>,
    pub assessment: Assessment,
    /// What `spent` was counted at. Every budget says it: work on a
    /// subscription is not free, whichever it is (#471).
    #[serde(default)]
    pub counts: SpendPrice,
    #[serde(default, skip_serializing_if = "OnExceeded::is_report")]
    pub on_exceeded: OnExceeded,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_usd: Option<f64>,
    /// The highest of its steps the known spend has reached, in percent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<u32>,
    /// What L4 does about it, once it has reached a limit that holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<BudgetHold>,
}

/// A budget that has reached one of its steps.
#[derive(Debug, Clone, PartialEq)]
pub struct Reached {
    pub budget: ScopeBudget,
    /// In percent of the limit; the highest one reached.
    pub step: u32,
    /// The budget names this step. The limit of one that holds is a step
    /// unnamed, too.
    pub named: bool,
    /// `2027-01`.
    pub month: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub catalogue: String,
    pub month: Month,
    pub group_by: CostGroupBy,
    /// Exactly the selected scope's spend; never a sum of overlapping caps.
    pub spend: CostReport,
    pub budgets: Vec<ScopeBudget>,
    pub findings: Vec<String>,
}

/// Authored intent passed down as configuration alongside unchanged L4
/// spend facts. This is not a new L6-produced live fact or status read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub catalogue: Option<Catalogue>,
    pub error: Option<String>,
}

/// Project applicable authored limits into L5's command vocabulary. There
/// is no spend read or assessment here; ids remain L6 catalogue identities.
pub fn check_intent(config: &PolicyConfig, chain: impl IntoIterator<Item = (String, String)>) -> factory_assurance::evidence::BudgetIntent {
    let mut intent = factory_assurance::evidence::BudgetIntent { caps: Vec::new(), error: config.error.clone() };
    if intent.error.is_some() { return intent; }
    let Some(catalogue) = &config.catalogue else {
        intent.error = Some("authored monthly budget configuration was not resolved".into());
        return intent;
    };
    for (id, scope) in chain {
        if let Some(limit) = catalogue.scopes.get(&id) {
            intent.caps.push(factory_assurance::evidence::BudgetCap {
                scope,
                monthly_usd: limit.monthly_usd,
                counts: limit.counts,
            });
        }
    }
    intent
}

pub use factory_assurance::budget::{within, PolicyCap, PolicyInput};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn check_intent_echoes_only_authored_caps_in_the_supplied_scope_chain() {
        let catalogue = Catalogue::parse("version: 1\nscopes:\n  parent-id: {monthly_usd: 50}\n  child-id: {monthly_usd: 20}\n  sibling-id: {monthly_usd: 90}\n").unwrap();
        let chain = || [("parent-id".into(), "renamed-parent".into()), ("missing-id".into(), "middle".into()), ("child-id".into(), "child".into())];
        let config = PolicyConfig { catalogue: Some(catalogue), error: None };
        let intent = check_intent(&config, chain());
        assert_eq!(
            intent.caps,
            [("renamed-parent", 50.0).into(), ("child", 20.0).into()]
        );
        assert_eq!(intent.error, None);
        let absent = check_intent(&PolicyConfig::default(), chain());
        assert!(absent.caps.is_empty());
        assert_eq!(absent.error.as_deref(), Some("authored monthly budget configuration was not resolved"));
        let invalid = check_intent(&PolicyConfig { error: Some("authored error".into()), ..config }, chain());
        assert!(invalid.caps.is_empty());
        assert_eq!(invalid.error.as_deref(), Some("authored error"));
    }
    #[test]
    fn authored_limits_are_strict_finite_and_unique_with_no_inferred_default() {
        assert!(Catalogue::default().scopes.is_empty());
        let c = Catalogue::parse("version: 1\nscopes:\n  stable-id: {monthly_usd: 50}\n").unwrap();
        assert_eq!(c.scopes["stable-id"].monthly_usd, 50.0);
        assert_eq!(
            Catalogue::parse(&serde_yaml_ng::to_string(&c).unwrap()).unwrap(),
            c
        );
        for raw in [
            "version: 2",
            "version: 1\nunknown: 1",
            "version: 1\nscopes: {s: {monthly_usd: -1}}",
            "version: 1\nscopes: {s: {monthly_usd: .nan}}",
            "version: 1\nscopes: {s: {monthly_usd: .inf}}",
            "version: 1\nscopes: {s: {monthly_usd: 1, guessed: 2}}",
            "version: 1\nscopes:\n  s: {monthly_usd: 1}\n  s: {monthly_usd: 2}",
            "version: 1\nscopes: {s: {monthly_usd: 1, on_exceeded: stop}}",
            "version: 1\nscopes: {s: {monthly_usd: 1, counts: tokens}}",
            "version: 1\nscopes: {s: {monthly_usd: 1, warn_at: [0]}}",
            "version: 1\nscopes: {s: {monthly_usd: 1, warn_at: [1001]}}",
            "version: 1\nscopes: {s: {monthly_usd: 1, run_usd: 0}}",
            "version: 1\nscopes: {s: {monthly_usd: 1, run_usd: .inf}}",
            "version: 1\nexempt_tasks: ['']",
        ] {
            assert!(Catalogue::parse(raw).is_err(), "{raw}");
        }
        assert!(Catalogue::parse("version: 1\nscopes: {s: {monthly_usd: 0}}").is_ok());
    }
    #[test]
    fn a_catalogue_of_before_says_the_same_and_asks_for_nothing_new() {
        let raw = "version: 1\nscopes:\n  stable-id: {monthly_usd: 50}\n";
        let c = Catalogue::parse(raw).unwrap();
        let limit = &c.scopes["stable-id"];
        assert_eq!(
            (limit.on_exceeded, limit.counts, limit.run_usd),
            (OnExceeded::Report, SpendPrice::ApiPrice, None)
        );
        assert!(limit.warn_at.is_empty() && c.exempt_tasks.is_empty());
        assert_eq!(
            limit.step(1000.0),
            None,
            "nobody is told of a limit that did not ask for it"
        );
        assert!(
            c.limits_on("any", [("stable-id".into(), "work".into())])
                .is_empty(),
            "nothing holds and nothing stops"
        );
        // What is written back has no key the file did not have.
        assert_eq!(
            serde_json::to_value(&c).unwrap(),
            serde_json::json!({"version": 1, "scopes": {"stable-id": {"monthly_usd": 50.0}}})
        );
    }

    #[test]
    fn what_was_opted_into_reaches_l4_root_first_and_never_for_an_exempt_task() {
        let c = Catalogue::parse(
            "version: 1\nexempt_tasks: [backup]\nscopes:\n  top: {monthly_usd: 50, on_exceeded: hold, counts: plan_price}\n  \
             mid: {monthly_usd: 20}\n  low: {monthly_usd: 5, run_usd: 2}\n  other: {monthly_usd: 1, on_exceeded: hold}\n",
        )
        .unwrap();
        let chain = || ["top", "mid", "low"].map(|id| (id.to_string(), format!("scope-{id}")));
        let limits = c.limits_on("work", chain());
        assert_eq!(
            limits
                .iter()
                .map(|l| (l.scope.as_str(), l.holds, l.run_usd))
                .collect::<Vec<_>>(),
            [("scope-top", true, None), ("scope-low", false, Some(2.0))]
        );
        assert_eq!(limits[0].counts, SpendPrice::PlanPrice);
        assert!(c.limits_on("backup", chain()).is_empty());
    }

    #[test]
    fn a_step_is_the_highest_reached_and_a_limit_that_holds_always_has_one() {
        let c = Catalogue::parse("version: 1\nscopes:\n  a: {monthly_usd: 50, warn_at: [100, 80, 120]}\n  b: {monthly_usd: 50, on_exceeded: hold}\n  z: {monthly_usd: 0, on_exceeded: hold}\n").unwrap();
        let step = |id: &str, spent| c.scopes[id].step(spent);
        assert_eq!(
            [39.99, 40.0, 50.0, 59.0, 61.0].map(|usd| step("a", usd)),
            [None, Some(80), Some(100), Some(100), Some(120)]
        );
        assert_eq!([49.99, 50.0].map(|usd| step("b", usd)), [None, Some(100)]);
        assert_eq!(
            step("z", 0.0),
            Some(100),
            "a limit of zero is reached with nothing spent"
        );
        assert_eq!(step("a", f64::NAN), None);
    }

    #[test]
    fn file_reads_do_not_create_intent_and_bad_intent_is_not_treated_as_absent() {
        let root = std::env::temp_dir().join(format!("factory-budget-{}", uuid::Uuid::new_v4()));
        assert!(load(&root).unwrap().scopes.is_empty());
        assert!(!root.exists());
        std::fs::create_dir_all(budgets_dir(&root)).unwrap();
        std::fs::write(
            catalogue_path(&root),
            "version: 1\nscopes: {s: {monthly_usd: -1}}",
        )
        .unwrap();
        let error = load(&root).unwrap_err();
        assert!(error.contains("limits.yaml") && error.contains("nonnegative"));
        std::fs::write(
            catalogue_path(&root),
            vec![b' '; MAX_CATALOGUE_BYTES as usize + 1],
        )
        .unwrap();
        assert!(load(&root).unwrap_err().contains("1 MiB"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
