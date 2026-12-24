//! L5-owned live benchmark and knowledge fact reads.
//! The provider holds only its BenchStore and instance root, never a router.
use crate::bench::BenchRun;
use crate::bench_store::BenchStore;
use async_trait::async_trait;
use factory_kernel::{FactoryError, Result};
use factory_kernel::{GateCase, GateFact, KnowledgeTags, Provide};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};
pub struct Provider<'a> {
    bench: &'a BenchStore,
    root: PathBuf,
}

impl<'a> Provider<'a> {
    pub fn new(bench: &'a BenchStore, root: PathBuf) -> Self {
        Self { bench, root }
    }
}

#[async_trait]
impl Provide<factory_kernel::BenchResolutionFact> for Provider<'_> {
    type Query = String;
    type Value = Option<factory_kernel::BenchResolutionFact>;
    type Error = FactoryError;
    async fn get(&self, dataset: &String) -> Result<Self::Value> {
        let Some(run) = self.newest_judged_version(dataset).await? else {
            return Ok(None);
        };
        let judged = run.judged_configurations().into_iter().next();
        Ok(judged.map(|last| factory_kernel::BenchResolutionFact {
            dataset: dataset.clone(),
            dataset_revision: run.dataset_revision,
            run_id: run.id.clone(),
            configuration: last.result.label,
            agents: last.result.agents,
            started_at: last.result.added_at.unwrap_or(run.started_at),
            ended_at: last.judged_at,
            passed: last.result.pass,
            failed: last.result.fail,
        }))
    }
}

#[async_trait]
impl Provide<KnowledgeTags> for Provider<'_> {
    type Query = ();
    type Value = KnowledgeTags;
    type Error = FactoryError;
    async fn get(&self, _: &()) -> Result<Self::Value> {
        let root = self.root.clone();
        tokio::task::spawn_blocking(move || KnowledgeTags {
            tags: crate::knowledge::index(&root)
                .tags
                .into_iter()
                .map(|t| t.name)
                .collect(),
        })
        .await
        .map_err(|e| FactoryError::Other(anyhow::anyhow!("knowledge index: {e}")))
    }
}
impl factory_kernel::FactProvider for Provider<'_> {
    type Level = factory_kernel::L5;
}
impl Provider<'_> {
    /// The run of the newest version of `dataset` that has at least one
    /// finished configuration. A version somebody only just started says
    /// nothing yet, so the one before it still answers.
    async fn newest_judged_version(&self, dataset: &str) -> Result<Option<BenchRun>> {
        for revision in self.bench.revisions(dataset).await? {
            if let Some(run) = self.bench.version(dataset, revision).await? {
                if !run.judged_configurations().is_empty() {
                    return Ok(Some(run));
                }
            }
        }
        Ok(None)
    }

    /// One fact per finished configuration of that version, the one judged
    /// last first. Every case of the version is in each, so a configuration
    /// that skipped one has no verdict there rather than not mentioning it.
    async fn gate_facts_for(&self, dataset: &str) -> Result<Vec<GateFact>> {
        let Some(run) = self.newest_judged_version(dataset).await? else {
            return Ok(Vec::new());
        };
        Ok(run
            .judged_configurations()
            .into_iter()
            .map(|configuration| GateFact {
                run_id: run.id.clone(),
                ended_at: configuration.judged_at,
                cases: run
                    .cases
                    .iter()
                    .map(|case| GateCase {
                        id: case.id.clone(),
                        gated: case.gate.is_some(),
                        verdicts: configuration
                            .attempts
                            .iter()
                            .filter(|a| a.case_id == case.id)
                            .filter_map(|a| a.verdict)
                            .collect(),
                    })
                    .collect(),
                configuration: configuration.result.label,
                agents: configuration.result.agents,
            })
            .collect())
    }
}
#[async_trait]
impl Provide<GateFact> for Provider<'_> {
    type Query = BTreeSet<String>;
    type Value = BTreeMap<String, Vec<GateFact>>;
    type Error = FactoryError;
    async fn get(&self, names: &Self::Query) -> Result<Self::Value> {
        let mut gates = BTreeMap::new();
        for name in names {
            let facts = self.gate_facts_for(name).await?;
            if !facts.is_empty() {
                gates.insert(name.clone(), facts);
            }
        }
        Ok(gates)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bench::{derive_config, BenchAttempt, Verdict};
    use crate::dataset::Dataset;
    use chrono::{DateTime, Utc};
    use factory_kernel::{BenchResolutionFact, Facts, L6};

    fn at(minute: i64) -> DateTime<Utc> {
        "2026-11-01T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::minutes(minute)
    }

    fn attempt(
        id: &str,
        case: &str,
        agent: &str,
        verdict: Option<Verdict>,
        minute: i64,
    ) -> BenchAttempt {
        let mut attempt = BenchAttempt::pending(id.into(), case.into(), agent.into(), 1);
        attempt.config = Some(derive_config(
            "shell",
            &["--model".into(), format!("model-of-{agent}")],
            "none",
        ));
        attempt.verdict = verdict;
        attempt.ended_at = verdict.map(|_| at(minute));
        attempt
    }

    /// demo@`revision`: one gated case, one without a gate.
    async fn seed(store: &BenchStore, revision: u64, attempts: Vec<BenchAttempt>) -> BenchRun {
        let mut dataset = Dataset::new("demo", None);
        dataset.revision = revision;
        dataset.cases = serde_json::from_value(serde_json::json!([
            {"id": "gated", "title": "g", "scope": "s", "gate": "true"},
            {"id": "ungated", "title": "u", "scope": "s"},
        ]))
        .unwrap();
        let mut run = BenchRun::of_version(format!("run-{revision}"), &dataset, at(0));
        run.freeze(&dataset, &dataset.cases, &BTreeMap::new());
        store.put_run_with(&run, &attempts).await.unwrap();
        run
    }

    async fn resolution(provider: &Provider<'_>) -> Option<BenchResolutionFact> {
        Facts::<L6>::new()
            .get::<BenchResolutionFact, _>(provider, &"demo".into())
            .await
            .unwrap()
    }

    async fn gates(provider: &Provider<'_>) -> Vec<GateFact> {
        let names = ["demo".to_string(), "missing".to_string()].into();
        let mut found = Facts::<L6>::new()
            .get::<GateFact, _>(provider, &names)
            .await
            .unwrap();
        assert!(!found.contains_key("missing"));
        found.remove("demo").unwrap_or_default()
    }

    /// Averaging several models says nothing about any of them.
    #[tokio::test]
    async fn the_readers_take_the_configuration_judged_last_not_a_sum_over_all() {
        let store = BenchStore::in_memory().unwrap();
        let provider = Provider::new(&store, std::env::temp_dir());
        assert!(resolution(&provider).await.is_none());
        assert!(gates(&provider).await.is_empty());

        let run = seed(
            &store,
            1,
            vec![
                attempt("a1", "gated", "good", Some(Verdict::Pass), 5),
                attempt("a2", "ungated", "good", Some(Verdict::Unverified), 6),
                attempt("b1", "gated", "bad", Some(Verdict::Fail), 9),
            ],
        )
        .await;
        let last = resolution(&provider).await.unwrap();
        assert_eq!((last.run_id.as_str(), last.dataset_revision), ("run-1", 1));
        assert_eq!(
            (last.passed, last.failed, last.agents.as_slice()),
            (0, 1, &["bad".to_string()][..])
        );
        assert!(
            last.configuration.contains("model-of-bad"),
            "{}",
            last.configuration
        );
        assert_eq!(last.ended_at, Some(at(9)));

        let facts = gates(&provider).await;
        let read: Vec<_> = facts
            .iter()
            .map(|f| {
                (
                    f.agents[0].as_str(),
                    f.cases[0].verdicts.clone(),
                    f.cases[1].verdicts.len(),
                )
            })
            .collect();
        assert_eq!(
            read,
            [
                ("bad", vec![Verdict::Fail], 0),
                ("good", vec![Verdict::Pass], 1)
            ]
        );
        assert!(facts[0].cases[0].gated && !facts[0].cases[1].gated);

        // One provider sees what is judged after its last read.
        store
            .put_attempt(
                &run.id,
                &attempt("c1", "gated", "late", Some(Verdict::Pass), 20),
            )
            .await
            .unwrap();
        assert_eq!(resolution(&provider).await.unwrap().agents, ["late"]);
        assert_eq!(gates(&provider).await.len(), 3);
    }

    #[tokio::test]
    async fn a_newer_version_answers_from_its_first_finished_configuration_on() {
        let store = BenchStore::in_memory().unwrap();
        let provider = Provider::new(&store, std::env::temp_dir());
        seed(
            &store,
            1,
            vec![attempt("a1", "gated", "x", Some(Verdict::Pass), 5)],
        )
        .await;
        let newer = seed(&store, 2, vec![attempt("b1", "gated", "x", None, 0)]).await;
        assert_eq!(
            resolution(&provider).await.unwrap().run_id,
            "run-1",
            "nothing of @2 is finished"
        );
        assert_eq!(gates(&provider).await[0].run_id, "run-1");
        store
            .put_attempt(
                &newer.id,
                &attempt("b1", "gated", "x", Some(Verdict::Fail), 7),
            )
            .await
            .unwrap();
        assert_eq!(resolution(&provider).await.unwrap().run_id, "run-2");
        // Judged again later or not, an older version never comes back.
        store
            .put_attempt(
                "run-1",
                &attempt("a2", "gated", "y", Some(Verdict::Pass), 90),
            )
            .await
            .unwrap();
        assert_eq!(gates(&provider).await[0].run_id, "run-2");
    }

    #[tokio::test]
    async fn knowledge_tags_are_read_live_from_the_instance_vault_not_a_cached_snapshot() {
        let root = std::env::temp_dir().join(format!("factory-l5-tags-{}", uuid::Uuid::new_v4()));
        let store = BenchStore::in_memory().unwrap();
        let provider = Provider::new(&store, root.clone());
        assert!(Provide::<KnowledgeTags>::get(&provider, &())
            .await
            .unwrap()
            .tags
            .is_empty());
        let vault = root.join(".factory/knowledge");
        std::fs::create_dir_all(&vault).unwrap();
        let page = vault.join("control.md");
        std::fs::write(
            &page,
            "---\ntitle: Evidence\ntags: [control/demo/one]\n---\nprivate body\n",
        )
        .unwrap();
        let first = Facts::<L6>::new()
            .get::<KnowledgeTags, _>(&provider, &())
            .await
            .unwrap();
        assert!(first.tags.contains("control/demo/one"));
        assert!(!serde_json::to_string(&first)
            .unwrap()
            .contains("private body"));
        std::fs::write(
            &page,
            "---\ntitle: Evidence\ntags: [control/demo/two]\n---\nprivate body\n",
        )
        .unwrap();
        let second = Provide::<KnowledgeTags>::get(&provider, &()).await.unwrap();
        assert!(!second.tags.contains("control/demo/one"));
        assert!(second.tags.contains("control/demo/two"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
