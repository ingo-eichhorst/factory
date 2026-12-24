//! Requests served by L5 Improvement. The arms are moved verbatim from the single
//! `dispatch_request` match; `Request::level` decides which file a request lands in.
use crate::engine::*;
use super::misrouted;
use factory_core::bench::{BenchRun, BenchStart};

/// `[<scope>/]<agent>` down to its agent: what matters is the one that
/// resolves in each case's own scope, not the scope a person happened to find
/// it under in the Configurations roster. One named twice is one.
fn trailing_names(agents: Vec<String>) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for agent in &agents {
        let name = agent.rsplit('/').next().unwrap_or(agent);
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

fn bench_run_payload(run: BenchRun) -> Payload {
    let results = run.results();
    Payload::BenchRun { run, results }
}

impl Engine {
    pub(super) async fn route_l5(
        self: &Arc<Self>,
        caller: &crate::access::Caller,
        req: Request,
    ) -> Result<Payload> {
        match req {
            Request::Knowledge(view) => {
                let factory_core::protocol::KnowledgeView { scope, own } = view.unwrap_or_default();
                let (root, scopes) = {
                    let factory = self.factory_snapshot();
                    let scopes = factory.scope_tree().scopes;
                    (factory.root, scopes)
                };
                let view = scope
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| factory_core::knowledge::view_of(&scopes, s, own))
                    .transpose()
                    .map_err(|e| FactoryError::BadRequest(e.to_string()))?;
                let (index, outside) = tokio::task::spawn_blocking(move || {
                    let mut index = factory_core::knowledge::index(&root);
                    factory_core::knowledge::assign_owners(&mut index, &root, &scopes);
                    match view {
                        Some(view) => factory_core::knowledge::narrow(index, &view),
                        None => (index, Vec::new()),
                    }
                })
                .await
                .map_err(|e| FactoryError::Other(anyhow::anyhow!("knowledge walk: {e}")))?;
                Ok(Payload::Knowledge {
                    root: index.root,
                    present: index.present,
                    legacy: index.legacy,
                    pages: index.pages,
                    tags: index.tags,
                    documents: index.documents,
                    gaps: index.gaps,
                    findings: index.findings,
                    outside,
                })
            }
            Request::KnowledgeSearch { text, tags, scope, limit } => {
                let (root, provider_name, scopes) = {
                    let factory = self.factory_snapshot();
                    let scopes = factory.scope_tree().scopes;
                    (factory.root, factory.config.daemon.knowledge_provider, scopes)
                };
                let provider = self.shared.registry.knowledge(&provider_name)?;
                let query = factory_core::adapter::KnowledgeQuery {
                    text,
                    tags,
                    scope: scope.filter(|s| !s.trim().is_empty()),
                    pages: None,
                    limit: limit
                        .unwrap_or(factory_core::adapter::knowledge::DEFAULT_SEARCH_LIMIT)
                        .min(factory_core::adapter::knowledge::MAX_SEARCH_LIMIT),
                };
                if query.text.trim().is_empty() && query.tags.is_empty() {
                    return Err(FactoryError::BadRequest(
                        "nothing to search for: give some text, a tag, or both".into(),
                    ));
                }
                let hits = factory_core::adapter::knowledge::search_scoped(provider.as_ref(), &root, scopes, query).await?;
                Ok(Payload::KnowledgeHits {
                    provider: provider_name,
                    vault: factory_core::knowledge::vault_root(&root).display().to_string(),
                    hits,
                })
            }
            Request::KnowledgeImport { source, scope, into, overwrite } => {
                let (root, base) = self.knowledge_base_folder(scope.as_deref())?;
                let source = PathBuf::from(source);
                let result = tokio::task::spawn_blocking(move || {
                    factory_core::knowledge::import_under(&root, &base, &source, into.as_deref(), overwrite)
                })
                .await
                .map_err(|e| FactoryError::Other(anyhow::anyhow!("knowledge import: {e}")))?
                .map_err(FactoryError::BadRequest)?;
                self.knowledge_changed(&result.copied).await;
                Ok(knowledge_write_payload(result))
            }
            Request::KnowledgeAdd { sources, scope, into, overwrite } => {
                let (root, base) = self.knowledge_base_folder(scope.as_deref())?;
                let sources: Vec<PathBuf> = sources.into_iter().map(PathBuf::from).collect();
                let result = tokio::task::spawn_blocking(move || {
                    factory_core::knowledge::add_under(&root, &base, &sources, into.as_deref(), overwrite)
                })
                .await
                .map_err(|e| FactoryError::Other(anyhow::anyhow!("knowledge add: {e}")))?;
                self.knowledge_changed(&result.copied).await;
                Ok(knowledge_write_payload(result))
            }
            Request::KnowledgeWriteFile { path, scope, overwrite, bytes } => {
                let (root, base) = self.knowledge_base_folder(scope.as_deref())?;
                let path = factory_core::knowledge::under_folder(&base, &path).map_err(FactoryError::BadRequest)?;
                let written = tokio::task::spawn_blocking(move || {
                    factory_core::knowledge::write_bytes(&root, &path, overwrite, &bytes)
                })
                .await
                .map_err(|e| FactoryError::Other(anyhow::anyhow!("knowledge write: {e}")))?
                .map_err(FactoryError::BadRequest)?;
                self.knowledge_changed(std::slice::from_ref(&written)).await;
                Ok(knowledge_write_payload(factory_core::knowledge::WriteResult {
                    copied: vec![written],
                    ..Default::default()
                }))
            }
            Request::Benchmarks => {
                let factory = self.factory_snapshot();
                let configurations =
                    factory_core::benchmark::configurations(&factory.config.scopes, &factory.config.daemon.foreman);
                Ok(Payload::Benchmarks { configurations })
            }
            Request::Datasets => Ok(Payload::Datasets {
                root: self.factory_snapshot().datasets_dir().display().to_string(),
                datasets: self.l5_service().dataset_summaries()?,
            }),
            Request::Dataset { name } => {
                let (dataset, findings) = self.l5_service().dataset_view(&name)?;
                Ok(Payload::Dataset { dataset, findings })
            }
            Request::DatasetCreate { name, description } => {
                let dataset = self.l5_service().dataset_create(&name, description).await?;
                let findings = factory_core::dataset::findings(&dataset, &self.l5_service().known_scope_names());
                Ok(Payload::Dataset { dataset, findings })
            }
            Request::DatasetAddCases { name, cases } => {
                let dataset = self.l5_service().dataset_add_cases(&name, cases).await?;
                let findings = factory_core::dataset::findings(&dataset, &self.l5_service().known_scope_names());
                Ok(Payload::Dataset { dataset, findings })
            }
            Request::DatasetImport { name, format, content, replace } => {
                let dataset = self.l5_service().dataset_import(&name, &format, &content, replace).await?;
                let findings = factory_core::dataset::findings(&dataset, &self.l5_service().known_scope_names());
                Ok(Payload::Dataset { dataset, findings })
            }
            Request::DatasetFromTasks { name, task_ids } => {
                let dataset = self.l5_service().dataset_from_tasks(&name, task_ids).await?;
                let findings = factory_core::dataset::findings(&dataset, &self.l5_service().known_scope_names());
                Ok(Payload::Dataset { dataset, findings })
            }
            Request::DatasetDeleteCase { name, id } => {
                let dataset = self.l5_service().dataset_delete_case(&name, &id).await?;
                let findings = factory_core::dataset::findings(&dataset, &self.l5_service().known_scope_names());
                Ok(Payload::Dataset { dataset, findings })
            }
            Request::DatasetDelete { name } => Ok(Payload::Deleted {
                deleted: self.l5_service().dataset_delete(&name).await?,
            }),
            Request::BenchRunStart {
                dataset,
                agents,
                attempts,
                concurrency,
                cases,
                note,
            } => {
                let run = self
                    .start_bench_run(BenchStart {
                        dataset,
                        agents: trailing_names(agents),
                        attempts: attempts.unwrap_or(1),
                        concurrency: concurrency.unwrap_or(1),
                        cases,
                        note,
                    })
                    .await?;
                Ok(bench_run_payload(run))
            }
            Request::BenchRunPlan {
                dataset,
                agents,
                attempts,
                cases,
            } => Ok(Payload::BenchPlan {
                plan: self
                    .l5_service()
                    .plan_bench_run(BenchStart {
                        dataset,
                        agents: trailing_names(agents),
                        attempts: attempts.unwrap_or(1),
                        cases,
                        ..Default::default()
                    })
                    .await?,
            }),
            Request::BenchRuns { dataset } => Ok(Payload::BenchRuns {
                runs: self.l5.bench.runs(dataset.as_deref(), 200).await?,
            }),
            Request::BenchRunGet { id } => {
                let run = self.l5.bench.get_run(&id).await?.ok_or_else(|| {
                    FactoryError::BadRequest(format!("no such bench run: {id:?}"))
                })?;
                Ok(bench_run_payload(run))
            }
            Request::BenchRunCancel { id, agent } => {
                Ok(bench_run_payload(self.l5_service().cancel_bench_run(&id, agent.as_deref()).await?))
            }
            Request::BenchRunClean { id, agent } => {
                Ok(bench_run_payload(self.l5_service().clean_bench_run(&id, agent.as_deref()).await?))
            }
            Request::Metrics { ids, scope, window } => {
                let now = Utc::now();
                // `#333`: no ids with a scope is the Metrics tab's listing.
                if let (true, Some(scope)) = (ids.is_empty(), scope.as_deref()) {
                    let (metrics, rows) = self.metrics_listing(scope, now, window).await?;
                    return Ok(Payload::Metrics {
                        values: metrics.values,
                        series: metrics.series,
                        registry: metrics.registry,
                        findings: metrics.findings,
                        rows,
                    });
                }
                let ids = if ids.is_empty() { self.default_metric_ids().await } else { ids };
                let metrics = self.metrics_for(&ids, now, scope.as_deref(), window).await?;
                Ok(Payload::Metrics {
                    values: metrics.values,
                    series: metrics.series,
                    registry: metrics.registry,
                    findings: metrics.findings,
                    rows: Vec::new(),
                })
            }
            Request::Signposts => Ok(Payload::Signposts {
                fact: self.signposts_fact(chrono::Utc::now(), true).await?,
            }),
            // `Event::QualityChanged`, when due, is published inside
            // `quality_report` itself -- it is a read that notices, not a write.
            Request::Quality { scope } => Ok(Payload::Quality {
                report: self.quality_report(scope.as_deref()).await?,
            }),
            // No event of its own: a created task already fired
            // `Event::TaskCreated` inside `Engine::create`, and answering an
            // already-open one changes nothing -- `PolicyRemediate`'s rule.
            Request::QualityRemediate { scope, attribute, scenario, agent } => Ok(Payload::QualityRemediate {
                result: self.quality_remediate(scope, attribute, scenario, agent).await?,
            }),
            // `#275`. No event of its own: filing publishes through
            // `Event::TaskEntry` (`Engine::entry`, inside `file_suggestion`)
            // like any other journaled report.
            Request::TaskSuggest { id, suggestion } => Ok(Payload::Suggestion {
                suggestion: self.l5_service().file_suggestion(&id, suggestion).await?,
            }),
            Request::Suggestions { scope, kind, target, state } => Ok(Payload::Suggestions {
                report: self.l5_service().suggestions_report(scope.as_deref(), kind, target, state).await?,
            }),
            Request::SuggestionGet { id } => Ok(Payload::Suggestion {
                suggestion: self.l5_service().suggestion_get(&id).await?,
            }),
            // No event of its own: the created task already fired
            // `Event::TaskCreated` inside `Engine::create`, the same rule
            // `PolicyRemediate`/`QualityRemediate` follow.
            Request::SuggestionTask { ids } => Ok(Payload::SuggestionTask {
                task: self.l5_service().suggestion_task(caller, ids).await?,
            }),
            Request::SuggestionDismiss { id, reason } => Ok(Payload::Suggestion {
                suggestion: self.l5_service().suggestion_dismiss(caller, &id, reason).await?,
            }),
            Request::SuggestionDone { id } => Ok(Payload::Suggestion {
                suggestion: self.l5_service().suggestion_done(caller, &id).await?,
            }),
            Request::SuggestionAsk { id, question } => Ok(Payload::Suggestion {
                suggestion: Box::pin(self.l5_service().suggestion_ask(caller, &id, question)).await?,
            }),
            other => Err(misrouted(other.level())),
        }
    }
}
