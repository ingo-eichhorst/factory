//! What a start adds to a version's bench run. Pure: the daemon says which
//! agents were asked for and what each resolves to now, this says which
//! attempts are missing, which unjudged ones they replace, and what the run
//! looks like afterwards.
//!
//! `--attempts N` means N *judged* attempts per case for a configuration --
//! its `config_hash`, so two agents that run the very same thing share them,
//! and an agent whose model or arguments changed starts its own. An attempt
//! still going counts as one that will be judged, so starting twice in a row
//! never doubles anything.

use crate::bench::{
    case_digests, config_label, sort_attempts, BenchAddition, BenchAttempt, BenchRun,
    BenchRunStatus, ConfigSnapshot, LeftOut, Verdict,
};
use crate::dataset::{Case, Dataset};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// What a person asked for: `factory bench run`, `POST /api/bench/runs`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BenchStart {
    pub dataset: String,
    pub agents: Vec<String>,
    pub attempts: u32,
    pub concurrency: u32,
    /// Case ids. `None` is every case of the revision.
    pub cases: Option<Vec<String>>,
    pub note: Option<String>,
}

/// One case × agent of a start, with what the agent resolves to in the case's
/// scope right now, or why it does not.
#[derive(Debug, Clone)]
pub struct WantedCell {
    pub case_id: String,
    pub agent: String,
    pub config: Result<ConfigSnapshot, String>,
}

/// What one [`WantedCell`] still needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellPlan {
    pub case_id: String,
    pub agent: String,
    pub config: Option<ConfigSnapshot>,
    /// Why the agent does not resolve in the case's scope; its attempts will
    /// be `skipped`.
    pub unresolved: Option<String>,
    pub judged: u32,
    pub going: u32,
    pub missing: u32,
    /// The attempts that ended without being judged and give way to the
    /// missing ones. Empty when nothing is missing.
    pub replaces: Vec<String>,
}

/// One agent's part of a [`BenchPlan`], summed over its cases.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentPlan {
    pub agent: String,
    /// What it runs as; more than one when its cases' scopes declare it
    /// differently.
    pub configurations: Vec<String>,
    pub cases: u32,
    pub judged: u32,
    pub going: u32,
    pub missing: u32,
    pub replaces: u32,
    /// Why it does not resolve in some case's scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unresolved: Option<String>,
}

/// What a start would do, said before it is done.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BenchPlan {
    pub dataset: String,
    pub dataset_revision: u64,
    /// The version's bench run, when it has one already.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The judged attempts per case asked for.
    pub attempts: u32,
    /// Cases that would join the version with this start.
    pub new_cases: Vec<String>,
    pub agents: Vec<AgentPlan>,
    /// How many attempts would start.
    pub starts: u32,
    /// Why the start would be refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// What each cell is missing, given what `run` already holds.
pub fn plan_cells(run: &BenchRun, wanted: Vec<WantedCell>, attempts: u32) -> Vec<CellPlan> {
    // Two agents with one configuration share its attempts, also those this
    // very start is about to make.
    let mut planned: BTreeMap<(String, String), u32> = BTreeMap::new();
    wanted
        .into_iter()
        .map(|cell| {
            let (config, unresolved) = match cell.config {
                Ok(config) => (Some(config), None),
                Err(reason) => (None, Some(reason)),
            };
            let hash = config.as_ref().map(|c| c.config_hash.clone());
            let of_case = || {
                run.attempts
                    .iter()
                    .filter(|a| a.left_out.is_none() && a.case_id == cell.case_id)
            };
            // An attempt without a configuration never got as far as having
            // one, so only the agent's name says whose it was.
            let nameless = |a: &&BenchAttempt| a.config.is_none() && a.agent == cell.agent;
            let own = |a: &&BenchAttempt| {
                (hash.is_some() && a.config_hash() == hash.as_deref()) || nameless(a)
            };
            let judged = of_case().filter(own).filter(|a| a.is_judged()).count() as u32;
            let mut going = of_case()
                .filter(own)
                .filter(|a| a.verdict.is_none())
                .count() as u32;
            let whose = hash.clone().unwrap_or_else(|| cell.agent.clone());
            let key = (cell.case_id.clone(), whose);
            let earlier = planned.entry(key).or_default();
            going += *earlier;
            let missing = attempts.saturating_sub(judged + going);
            *earlier += missing;
            let replaces = if missing == 0 {
                Vec::new()
            } else {
                of_case()
                    .filter(own)
                    .filter(|a| a.verdict.is_some() && !a.is_judged())
                    .map(|a| a.id.clone())
                    .collect()
            };
            CellPlan {
                case_id: cell.case_id,
                agent: cell.agent,
                config,
                unresolved,
                judged,
                going,
                missing,
                replaces,
            }
        })
        .collect()
}

/// [`CellPlan`]s summed per agent, in the order the agents were asked for.
pub fn agent_plans(cells: &[CellPlan]) -> Vec<AgentPlan> {
    let mut plans: Vec<AgentPlan> = Vec::new();
    for cell in cells {
        let at = plans
            .iter()
            .position(|p| p.agent == cell.agent)
            .unwrap_or_else(|| {
                plans.push(AgentPlan {
                    agent: cell.agent.clone(),
                    ..Default::default()
                });
                plans.len() - 1
            });
        let plan = &mut plans[at];
        if let Some(label) = cell.config.as_ref().map(config_label) {
            if !plan.configurations.contains(&label) {
                plan.configurations.push(label);
            }
        }
        plan.cases += 1;
        plan.judged += cell.judged;
        plan.going += cell.going;
        plan.missing += cell.missing;
        plan.replaces += cell.replaces.len() as u32;
        if plan.unresolved.is_none() {
            plan.unresolved = cell.unresolved.clone();
        }
    }
    plans
}

/// Why a start with nothing to do is refused, and the way out.
pub fn nothing_missing(version: &str, attempts: u32, agents: &[AgentPlan]) -> String {
    let each: Vec<String> = agents
        .iter()
        .map(|a| {
            let going = match a.going {
                0 => String::new(),
                n => format!(", {n} still going"),
            };
            format!("{} has {} over {} case(s){going}", a.agent, a.judged, a.cases)
        })
        .collect();
    format!(
        "nothing is missing in {version}: {} judged attempt(s) per case were asked for, and {}. Ask for more attempts \
         per case, or start a new version of the dataset to run it again: any change to it raises its revision, and \
         so does a higher `revision:` in its file",
        attempts,
        each.join("; ")
    )
}

/// Why a start is refused whose dataset no longer reads as its version does.
pub fn changed_without_a_revision(version: &str, changes: &[String]) -> String {
    format!(
        "the cases of {version} are frozen since its bench run was created, and the dataset file now differs: {}. \
         The revision has to go up before the changed cases can run: raise `revision:` in the file, or undo the change",
        changes.join(", ")
    )
}

/// Why a start is refused some of whose agents could never be dispatched:
/// every attempt runs in a git worktree, and their sandbox takes none. `why`
/// is the sandbox's own reason, which begins "a git worktree".
pub fn worktree_not_carried(agents: &[String], why: &str) -> String {
    let names: Vec<String> = agents.iter().map(|a| format!("{a:?}")).collect();
    let (noun, them) = if agents.len() == 1 {
        ("agent", "it")
    } else {
        ("agents", "them")
    };
    format!(
        "{noun} {} cannot be benchmarked: every bench attempt runs in {why}. Start the run without {them}, or with an \
         agent that has no OpenShell sandbox. openshell.upload: none lifts this too, but an attempt then starts in an \
         empty directory, without the case's files",
        names.join(", ")
    )
}

impl BenchRun {
    /// The still empty run of `dataset` at the revision it has now.
    pub fn of_version(id: String, dataset: &Dataset, now: DateTime<Utc>) -> Self {
        Self {
            id,
            dataset: dataset.name.clone(),
            dataset_revision: dataset.revision,
            cases: Vec::new(),
            case_bases: BTreeMap::new(),
            revision_cases: BTreeMap::new(),
            additions: Vec::new(),
            status: BenchRunStatus::Done,
            attempts: Vec::new(),
            started_at: now,
            ended_at: None,
            merged_from: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// Freeze what `cases` are and where they start from. One that is frozen
    /// already keeps both, whatever `bases` says.
    pub fn freeze(&mut self, dataset: &Dataset, cases: &[Case], bases: &BTreeMap<String, String>) {
        if self.revision_cases.is_empty() {
            self.revision_cases = case_digests(&dataset.cases);
        }
        for case in cases {
            if !self.cases.iter().any(|c| c.id == case.id) {
                self.cases.push(case.clone());
            }
            if let Some(base) = bases.get(&case.id) {
                self.case_bases
                    .entry(case.id.clone())
                    .or_insert_with(|| base.clone());
            }
        }
    }

    /// Add one start: its attempts for every cell that is missing some, and
    /// the marks on the unjudged ones they replace. `unresolved_bases` names
    /// the cases whose base commit does not exist, with the reason; their
    /// attempts are `skipped` right here and never dispatched.
    ///
    /// Returns every attempt that is new or changed, which is all the caller
    /// has to write: nothing else in the run is touched.
    pub fn add(
        &mut self,
        addition: BenchAddition,
        cells: &[CellPlan],
        unresolved_bases: &BTreeMap<String, String>,
        now: DateTime<Utc>,
        mut new_id: impl FnMut() -> String,
    ) -> Vec<BenchAttempt> {
        let mut changed = Vec::new();
        for cell in cells {
            let last = self
                .attempts
                .iter()
                .filter(|a| a.case_id == cell.case_id && a.agent == cell.agent)
                .map(|a| a.attempt)
                .max()
                .unwrap_or(0);
            let started: Vec<BenchAttempt> = (1..=cell.missing)
                .map(|n| {
                    let mut attempt = BenchAttempt::pending(
                        new_id(),
                        cell.case_id.clone(),
                        cell.agent.clone(),
                        last + n,
                    );
                    attempt.addition = addition.id.clone();
                    attempt.base = self.case_bases.get(&cell.case_id).cloned();
                    attempt.config = cell.config.clone();
                    if let Some(reason) = unresolved_bases.get(&cell.case_id) {
                        attempt.verdict = Some(Verdict::Skipped);
                        attempt.reason = Some(reason.clone());
                        attempt.started_at = Some(now);
                        attempt.ended_at = Some(now);
                    }
                    attempt
                })
                .collect();
            if let Some(newest) = started.last() {
                for (n, id) in cell.replaces.iter().enumerate() {
                    let by = started.get(n).unwrap_or(newest).id.clone();
                    if let Some(old) = self.attempts.iter_mut().find(|a| &a.id == id) {
                        old.left_out = Some(LeftOut::Replaced { by });
                        changed.push(old.clone());
                    }
                }
            }
            changed.extend(started.iter().cloned());
            self.attempts.extend(started);
        }
        sort_attempts(&mut self.attempts);
        self.additions.push(addition);
        self.refresh(now);
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::derive_config;

    fn now() -> DateTime<Utc> {
        "2026-11-01T10:00:00Z".parse().unwrap()
    }

    fn config(model: &str) -> ConfigSnapshot {
        derive_config("shell", &["--model".into(), model.into()], "none")
    }

    fn dataset(cases: &[&str]) -> Dataset {
        let mut dataset = Dataset::new("demo", None);
        dataset.revision = 2;
        dataset.cases = cases
            .iter()
            .map(|id| {
                serde_json::from_value(serde_json::json!({"id": id, "title": id, "scope": "demo"}))
                    .unwrap()
            })
            .collect();
        dataset
    }

    fn run(cases: &[&str]) -> BenchRun {
        let dataset = dataset(cases);
        let mut run = BenchRun::of_version("run".into(), &dataset, now());
        let bases = cases
            .iter()
            .map(|id| (id.to_string(), "c0ffee".to_string()))
            .collect();
        run.freeze(&dataset, &dataset.cases, &bases);
        run
    }

    /// `agent` runs `model` at every case.
    fn wanted(cases: &[&str], agent: &str, model: &str) -> Vec<WantedCell> {
        cases
            .iter()
            .map(|case| WantedCell {
                case_id: case.to_string(),
                agent: agent.into(),
                config: Ok(config(model)),
            })
            .collect()
    }

    fn add(
        run: &mut BenchRun,
        id: &str,
        wanted: Vec<WantedCell>,
        attempts: u32,
    ) -> Vec<BenchAttempt> {
        let cells = plan_cells(run, wanted, attempts);
        let mut n = 0;
        let addition = BenchAddition {
            id: id.into(),
            agents: agent_plans(&cells).into_iter().map(|a| a.agent).collect(),
            attempts_per_case: attempts,
            concurrency: 1,
            note: None,
            status: BenchRunStatus::Running,
            started_at: now(),
            ended_at: None,
        };
        run.add(addition, &cells, &BTreeMap::new(), now(), || {
            n += 1;
            format!("{id}-{n}")
        })
    }

    fn judge(run: &mut BenchRun, verdicts: &[Verdict]) {
        let going = run.attempts.iter_mut().filter(|a| a.verdict.is_none());
        for (attempt, verdict) in going.zip(verdicts) {
            attempt.verdict = Some(*verdict);
        }
        run.refresh(now());
    }

    #[test]
    fn a_top_up_starts_only_what_is_missing_and_replaces_what_was_never_judged() {
        let mut run = run(&["a"]);
        add(&mut run, "one", wanted(&["a"], "x", "m"), 3);
        judge(
            &mut run,
            &[Verdict::Pass, Verdict::Error, Verdict::Cancelled],
        );

        let changed = add(&mut run, "two", wanted(&["a"], "x", "m"), 3);
        let started: Vec<_> = changed.iter().filter(|a| a.is_pending()).collect();
        assert_eq!(started.len(), 2, "one of three was judged");
        assert_eq!(
            started.iter().map(|a| a.attempt).collect::<Vec<_>>(),
            [4, 5],
            "numbers go on"
        );
        assert!(started
            .iter()
            .all(|a| a.addition == "two" && a.base.as_deref() == Some("c0ffee")));
        let replaced: Vec<_> = run
            .attempts
            .iter()
            .filter_map(|a| Some((a.id.as_str(), a.left_out.clone()?)))
            .collect();
        assert_eq!(
            replaced,
            [
                ("one-2", LeftOut::Replaced { by: "two-1".into() }),
                ("one-3", LeftOut::Replaced { by: "two-2".into() })
            ]
        );
        assert_eq!(
            changed.len(),
            4,
            "and the judged one is not even written again"
        );
    }

    #[test]
    fn a_complete_configuration_has_nothing_missing_and_the_refusal_names_the_way_out() {
        let mut run = run(&["a", "b"]);
        add(&mut run, "one", wanted(&["a", "b"], "x", "m"), 1);
        // Already while it is going: starting it twice doubles nothing.
        assert!(plan_cells(&run, wanted(&["a", "b"], "x", "m"), 1)
            .iter()
            .all(|c| c.missing == 0));
        judge(&mut run, &[Verdict::Fail, Verdict::Unverified]);
        let cells = plan_cells(&run, wanted(&["a", "b"], "x", "m"), 1);
        assert!(cells.iter().all(|c| c.missing == 0), "{cells:?}");
        let message = nothing_missing("demo@2", 1, &agent_plans(&cells));
        assert!(
            message.contains("nothing is missing in demo@2") && message.contains("x has 2 over 2 case(s)"),
            "{message}"
        );
        assert!(message.contains("new version"), "{message}");
    }

    #[test]
    fn a_sandbox_that_takes_no_worktree_is_refused_by_name_with_advice_a_bench_run_can_follow() {
        let one = worktree_not_carried(&["boxed".into()], "a git worktree, which it cannot carry");
        assert!(
            one.starts_with("agent \"boxed\" cannot be benchmarked: every bench attempt runs in a git worktree, which"),
            "{one}"
        );
        assert!(
            one.contains("without it") && !one.contains("--no-worktree"),
            "{one}"
        );
        let two = worktree_not_carried(&["boxed".into(), "crated".into()], "a git worktree");
        assert!(
            two.starts_with("agents \"boxed\", \"crated\" cannot") && two.contains("without them"),
            "{two}"
        );
    }

    #[test]
    fn a_changed_configuration_of_the_same_agent_starts_its_own_row() {
        let mut run = run(&["a"]);
        add(&mut run, "one", wanted(&["a"], "x", "old-model"), 1);
        judge(&mut run, &[Verdict::Error]);
        add(&mut run, "two", wanted(&["a"], "x", "new-model"), 1);
        judge(&mut run, &[Verdict::Pass]);
        assert_eq!(run.results().len(), 2);
        assert!(
            run.attempts.iter().all(|a| a.left_out.is_none()),
            "another configuration's error is not its to replace"
        );
    }

    #[test]
    fn two_agents_with_one_configuration_share_its_attempts() {
        let run = run(&["a"]);
        let mut both = wanted(&["a"], "x", "m");
        both.extend(wanted(&["a"], "y", "m"));
        let missing: Vec<_> = plan_cells(&run, both, 2)
            .iter()
            .map(|c| c.missing)
            .collect();
        assert_eq!(missing, [2, 0]);
    }

    #[test]
    fn an_attempt_left_out_of_the_results_does_not_count_as_done() {
        let mut run = run(&["a"]);
        add(&mut run, "one", wanted(&["a"], "x", "m"), 1);
        judge(&mut run, &[Verdict::Pass]);
        run.attempts[0].left_out = Some(LeftOut::OtherBase);
        assert_eq!(plan_cells(&run, wanted(&["a"], "x", "m"), 1)[0].missing, 1);
    }

    #[test]
    fn what_never_got_a_configuration_is_replaced_by_the_agent_that_was_asked_for() {
        let mut run = run(&["a"]);
        let unknown = vec![WantedCell {
            case_id: "a".into(),
            agent: "x".into(),
            config: Err("no such agent".into()),
        }];
        add(&mut run, "one", unknown, 1);
        judge(&mut run, &[Verdict::Skipped]);
        add(&mut run, "two", wanted(&["a"], "y", "m"), 1);
        assert!(
            run.attempts[0].left_out.is_none(),
            "y does not stand in for x"
        );
        add(&mut run, "three", wanted(&["a"], "x", "m2"), 1);
        assert_eq!(
            run.attempts[0].left_out,
            Some(LeftOut::Replaced {
                by: "three-1".into()
            })
        );
    }

    #[test]
    fn a_case_without_a_base_is_skipped_in_place_and_tried_again_by_the_next_start() {
        let mut run = run(&["a"]);
        run.case_bases.clear();
        let cells = plan_cells(&run, wanted(&["a"], "x", "m"), 1);
        let addition = BenchAddition {
            id: "one".into(),
            agents: vec!["x".into()],
            attempts_per_case: 1,
            concurrency: 1,
            note: None,
            status: BenchRunStatus::Running,
            started_at: now(),
            ended_at: None,
        };
        let unresolved = BTreeMap::from([("a".to_string(), "no such commit".to_string())]);
        run.add(addition, &cells, &unresolved, now(), || "one-1".into());
        assert_eq!(run.attempts[0].verdict, Some(Verdict::Skipped));
        assert_eq!(run.status, BenchRunStatus::Done);
        assert_eq!(
            plan_cells(&run, wanted(&["a"], "x", "m"), 1)[0].replaces,
            ["one-1"]
        );
    }

    #[test]
    fn freezing_again_keeps_the_first_text_and_base_of_a_case() {
        let mut run = run(&["a"]);
        let mut later = dataset(&["a", "b"]);
        later.cases[0].instructions = "changed".into();
        let bases = ["a", "b"]
            .map(|id| (id.to_string(), "newer".to_string()))
            .into();
        run.freeze(&later, &later.cases, &bases);
        assert_eq!(run.cases[0].instructions, "");
        assert_eq!(run.case_bases["a"], "c0ffee");
        assert_eq!(run.case_bases["b"], "newer");
    }
}
