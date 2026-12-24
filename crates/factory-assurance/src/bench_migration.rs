//! Folding the bench runs of an older Factory together. Every start used to
//! make a run of its own, and `bench compose` (#388) copied finished ones into
//! another so they could be read side by side; now a dataset@revision has one
//! run. Pure: `bench_store.rs` reads the rows, writes a copy of them, and puts
//! back what this returns in one transaction.
//!
//! Nothing is judged again and no evidence is dropped. Each old run becomes
//! one [`BenchAddition`] under its own id, every attempt keeps its task, run,
//! verdict and gate output, and one that must not count says why in
//! `left_out`. Only the copies `compose` made go, because their originals are
//! here too.

use crate::bench::{
    sort_attempts, BenchAddition, BenchAttempt, BenchNote, BenchRun, BenchRunStatus, LeftOut,
};
use crate::dataset::Case;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// `bench_runs.data` as an older Factory wrote it.
#[derive(Debug, Clone, Deserialize)]
pub struct OldRun {
    pub id: String,
    pub dataset: String,
    pub dataset_revision: u64,
    pub cases: Vec<Case>,
    pub case_bases: BTreeMap<String, String>,
    pub agents: Vec<String>,
    pub attempts_per_case: u32,
    pub concurrency: u32,
    pub status: BenchRunStatus,
    pub started_at: DateTime<Utc>,
    #[serde(default)]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub composed_from: Vec<String>,
    #[serde(default)]
    pub source_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `bench_attempts.data` as an older Factory wrote it. `source_run` is set on
/// a copy `compose` made, and names the run the original is in.
#[derive(Debug, Clone, Deserialize)]
pub struct OldAttempt {
    #[serde(flatten)]
    pub attempt: BenchAttempt,
    #[serde(default)]
    pub source_run: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoredRun {
    pub run: OldRun,
    pub updated_at: DateTime<Utc>,
    pub attempts: Vec<OldAttempt>,
    /// How many of its attempt rows did not decode.
    pub unreadable: usize,
}

/// One version's run, and what became of the rows it was made from.
#[derive(Debug, Clone)]
pub struct Merged {
    pub run: BenchRun,
    pub updated_at: DateTime<Utc>,
    /// The old runs now in it, its own id included when it kept one of theirs.
    pub folded: Vec<String>,
    /// The attempts `compose` had copied, whose originals are kept.
    pub copies: Vec<String>,
}

/// What an original and its copy have in common: the task, or for one that
/// never got a task, its place in the run.
fn identity(run: &str, attempt: &BenchAttempt) -> (String, String) {
    let which = attempt
        .task_id
        .clone()
        .unwrap_or_else(|| format!("{}/{}/#{}", attempt.case_id, attempt.agent, attempt.attempt));
    (run.to_string(), which)
}

/// Whether two texts of a case ask for the same work and judge it the same
/// way. Its title is only a label, and what its `base` meant is recorded per
/// attempt.
fn same_work(a: &Case, b: &Case) -> bool {
    a.scope == b.scope
        && a.instructions == b.instructions
        && a.reset == b.reset
        && a.gate == b.gate
        && a.timeout_seconds == b.timeout_seconds
}

/// Fold `old` into one run per dataset and revision. `existing` holds the runs
/// of versions that already have theirs, which only happens when an older
/// Factory ran on this database again after a first merge: they are added to,
/// and what they are frozen at stays.
pub fn fold(old: Vec<StoredRun>, existing: Vec<BenchRun>, now: DateTime<Utc>) -> Vec<Merged> {
    let (mut composed, mut own): (Vec<StoredRun>, Vec<StoredRun>) = old
        .into_iter()
        .partition(|s| !s.run.composed_from.is_empty());
    own.sort_by(|a, b| (a.run.started_at, &a.run.id).cmp(&(b.run.started_at, &b.run.id)));
    composed.sort_by(|a, b| (a.updated_at, &a.run.id).cmp(&(b.updated_at, &b.run.id)));

    let mut originals: BTreeSet<(String, String)> = own
        .iter()
        .flat_map(|s| s.attempts.iter().map(|a| identity(&s.run.id, &a.attempt)))
        .collect();
    originals.extend(
        existing
            .iter()
            .flat_map(|r| r.attempts.iter().map(|a| identity(&a.addition, a))),
    );

    let mut versions: BTreeMap<(String, u64), Version> = BTreeMap::new();
    for run in existing {
        let key = (run.dataset.clone(), run.dataset_revision);
        versions.entry(key).or_default().run = Some(run);
    }
    for stored in own {
        let excluded = left_out_on_purpose(&stored, &composed);
        let key = (stored.run.dataset.clone(), stored.run.dataset_revision);
        versions
            .entry(key)
            .or_default()
            .own
            .push((stored, excluded));
    }
    for stored in composed {
        let mut kept: BTreeMap<u64, Vec<BenchAttempt>> = BTreeMap::new();
        let mut copies = Vec::new();
        for copy in &stored.attempts {
            let source = copy.source_run.as_deref().unwrap_or(&stored.run.id);
            if originals.insert(identity(source, &copy.attempt)) {
                // Its original does not decode, so the copy is the record.
                let revision = stored.run.source_revisions.get(source);
                kept.entry(*revision.unwrap_or(&stored.run.dataset_revision))
                    .or_default()
                    .push(copy.attempt.clone());
            } else {
                copies.push(copy.attempt.id.clone());
            }
        }
        for (revision, attempts) in kept {
            let key = (stored.run.dataset.clone(), revision);
            versions
                .entry(key)
                .or_default()
                .kept_copies
                .push((stored.run.clone(), attempts));
        }
        let key = (stored.run.dataset.clone(), stored.run.dataset_revision);
        versions
            .entry(key)
            .or_default()
            .composed
            .push((stored, copies));
    }

    versions
        .into_values()
        .filter(|v| !v.own.is_empty() || !v.composed.is_empty() || !v.kept_copies.is_empty())
        .map(|v| v.merge(now))
        .collect()
}

/// The attempts of `stored` that `bench compose` left out, by id, with the
/// composed run that did. The newest one made from it decides: it is what was
/// read last. One with an undecodable row cannot say what it left out.
fn left_out_on_purpose(stored: &StoredRun, composed: &[StoredRun]) -> BTreeMap<String, String> {
    let Some(by) = composed
        .iter()
        .rev()
        .find(|c| c.unreadable == 0 && c.run.composed_from.contains(&stored.run.id))
    else {
        return BTreeMap::new();
    };
    let taken: BTreeSet<(String, String)> = by
        .attempts
        .iter()
        .filter_map(|c| Some(identity(c.source_run.as_deref()?, &c.attempt)))
        .collect();
    stored
        .attempts
        .iter()
        .filter(|a| !taken.contains(&identity(&stored.run.id, &a.attempt)))
        .map(|a| (a.attempt.id.clone(), by.run.id.clone()))
        .collect()
}

/// Everything there is of one dataset@revision.
#[derive(Default)]
struct Version {
    run: Option<BenchRun>,
    /// Oldest first, each with what `compose` left out of it.
    own: Vec<(StoredRun, BTreeMap<String, String>)>,
    /// Each with the copies that go.
    composed: Vec<(StoredRun, Vec<String>)>,
    /// Copies whose originals do not decode, with the run holding them.
    kept_copies: Vec<(OldRun, Vec<BenchAttempt>)>,
}

impl Version {
    fn merge(self, now: DateTime<Utc>) -> Merged {
        let first = self
            .own
            .first()
            .map(|(s, _)| &s.run)
            .or(self.composed.first().map(|(s, _)| &s.run))
            .or(self.kept_copies.first().map(|(run, _)| run));
        // The oldest run keeps its id, so most old links need no detour.
        let mut run = match (self.run, first) {
            (Some(run), _) => run,
            (None, Some(first)) => BenchRun {
                id: first.id.clone(),
                dataset: first.dataset.clone(),
                dataset_revision: first.dataset_revision,
                cases: Vec::new(),
                case_bases: BTreeMap::new(),
                revision_cases: BTreeMap::new(),
                additions: Vec::new(),
                status: BenchRunStatus::Done,
                attempts: Vec::new(),
                started_at: first.started_at,
                ended_at: None,
                merged_from: Vec::new(),
                notes: Vec::new(),
            },
            (None, None) => unreachable!("fold keeps only versions with an old run"),
        };

        let folded: Vec<String> = self
            .own
            .iter()
            .map(|(s, _)| s.run.id.clone())
            .chain(self.composed.iter().map(|(s, _)| s.run.id.clone()))
            .collect();
        let updated_at = self
            .own
            .iter()
            .map(|(s, _)| s.updated_at)
            .chain(self.composed.iter().map(|(s, _)| s.updated_at))
            .max()
            .unwrap_or(now);
        run.merged_from
            .extend(folded.iter().filter(|id| **id != run.id).cloned());

        freeze(&mut run, &self.own);
        let mut added: Vec<BenchAttempt> = Vec::new();
        for (stored, excluded) in self.own {
            let StoredRun {
                run: old, attempts, ..
            } = stored;
            for OldAttempt { mut attempt, .. } in attempts {
                attempt.addition = old.id.clone();
                attempt.base = old.case_bases.get(&attempt.case_id).cloned();
                attempt.left_out = excluded
                    .get(&attempt.id)
                    .map(|by| LeftOut::Excluded { by: by.clone() })
                    .or_else(|| {
                        let ran = old.cases.iter().find(|c| c.id == attempt.case_id);
                        incomparable(&run, &attempt, ran)
                    });
                added.push(attempt);
            }
            run.started_at = run.started_at.min(old.started_at);
            run.additions.push(BenchAddition {
                id: old.id,
                agents: old.agents,
                attempts_per_case: old.attempts_per_case,
                concurrency: old.concurrency,
                note: None,
                status: old.status,
                started_at: old.started_at,
                ended_at: old.ended_at,
            });
        }
        for (old, attempts) in self.kept_copies {
            let agents: BTreeSet<String> = attempts.iter().map(|a| a.agent.clone()).collect();
            for mut attempt in attempts {
                attempt.addition = old.id.clone();
                attempt.left_out = incomparable(&run, &attempt, None);
                added.push(attempt);
            }
            run.additions.push(BenchAddition {
                id: old.id,
                agents: agents.into_iter().collect(),
                attempts_per_case: old.attempts_per_case,
                concurrency: old.concurrency,
                note: None,
                status: BenchRunStatus::Done,
                started_at: old.started_at,
                ended_at: old.ended_at,
            });
        }
        run.additions
            .sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
        run.attempts.extend(added);
        mark_replaced(&mut run);
        sort_attempts(&mut run.attempts);

        let mut copies = Vec::new();
        for (stored, dropped) in self.composed {
            copies.extend(dropped);
            if let Some(text) = stored.run.note {
                run.notes.push(BenchNote {
                    from: stored.run.id,
                    at: stored.updated_at,
                    text,
                });
            }
        }
        run.refresh(now);
        Merged {
            run,
            updated_at,
            folded,
            copies,
        }
    }
}

/// Freeze every case at the newest run that has an answer about it, or is
/// still finding one. A run that was cancelled or failed before it judged a
/// case never stands in for the results of one that did.
fn freeze(run: &mut BenchRun, own: &[(StoredRun, BTreeMap<String, String>)]) {
    let ids = own
        .iter()
        .rev()
        .flat_map(|(s, _)| s.run.cases.iter().map(|c| c.id.as_str()));
    for id in ids {
        if run.cases.iter().any(|c| c.id == id) {
            continue;
        }
        let newest = || {
            own.iter()
                .rev()
                .filter(|(s, _)| s.run.cases.iter().any(|c| c.id == id))
        };
        let answered = newest().find(|(s, _)| {
            s.run.case_bases.contains_key(id)
                && s.attempts.iter().any(|a| {
                    a.attempt.case_id == id
                        && (a.attempt.is_judged() || a.attempt.verdict.is_none())
                })
        });
        let based = || newest().find(|(s, _)| s.run.case_bases.contains_key(id));
        let Some((chosen, _)) = answered.or_else(based).or_else(|| newest().next()) else {
            continue;
        };
        if let Some(case) = chosen.run.cases.iter().find(|c| c.id == id) {
            run.cases.push(case.clone());
        }
        if let Some(base) = chosen.run.case_bases.get(id) {
            run.case_bases.insert(id.to_string(), base.clone());
        }
    }
}

/// Why `attempt` says nothing about its version as frozen, if it does not.
/// One that has no base and no answer either never ran at all: it is simply
/// unjudged.
fn incomparable(run: &BenchRun, attempt: &BenchAttempt, ran: Option<&Case>) -> Option<LeftOut> {
    let frozen = run.case_bases.get(&attempt.case_id);
    if attempt.base.as_ref() != frozen && (attempt.base.is_some() || attempt.is_judged()) {
        return Some(LeftOut::OtherBase);
    }
    let case = run.cases.iter().find(|c| c.id == attempt.case_id);
    match (ran, case) {
        (Some(ran), Some(case)) if !same_work(ran, case) => Some(LeftOut::OtherCase),
        _ => None,
    }
}

/// An attempt that was never judged and whose configuration was judged on the
/// same case by a later run was replaced by it, exactly as a top-up replaces
/// one now: running the agent again was how to do that.
fn mark_replaced(run: &mut BenchRun) {
    let position: BTreeMap<&str, usize> = run
        .additions
        .iter()
        .enumerate()
        .map(|(at, a)| (a.id.as_str(), at))
        .collect();
    let at = |a: &BenchAttempt| position.get(a.addition.as_str()).copied();
    let marks: Vec<(usize, String)> = run
        .attempts
        .iter()
        .enumerate()
        .filter(|(_, a)| a.left_out.is_none() && a.verdict.is_some() && !a.is_judged())
        .filter_map(|(index, unjudged)| {
            let mut later: Vec<&BenchAttempt> = run
                .attempts
                .iter()
                .filter(|a| {
                    a.left_out.is_none()
                        && a.is_judged()
                        && a.case_id == unjudged.case_id
                        && at(a) > at(unjudged)
                        && match unjudged.config_hash() {
                            Some(hash) => a.config_hash() == Some(hash),
                            None => a.agent == unjudged.agent,
                        }
                })
                .collect();
            later.sort_by_key(|a| (at(a), a.attempt));
            let by = later
                .iter()
                .find(|a| a.attempt == unjudged.attempt)
                .or(later.first())?;
            Some((index, by.id.clone()))
        })
        .collect();
    for (index, by) in marks {
        run.attempts[index].left_out = Some(LeftOut::Replaced { by });
    }
}
