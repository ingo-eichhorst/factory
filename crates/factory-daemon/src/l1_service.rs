//! L1 Infrastructure's service (#193 phase 6, slice S5a): running environments.
//!
//! It owns access to `L1State`'s environment store and deployment lock, and its
//! backup store and lock. It serves deployment recording (`deploy_start`/
//! `deploy_finish`), post-deploy verification, the health-check loop's sample intake,
//! release records and their Git evidence, the sample page, and the backup job (report,
//! run, verify, restore, and the L1 backup facts provider). The bodies live in
//! `environments/` and `backup/`.
//!
//! It reaches the rest of the daemon only through `Wiring<'a, L1>`: the configuration
//! snapshot and the bus. L1 is the lowest level, so no provider can be built there.
//!
//! Page or service (D5), module by module (S5a):
//! - `environments/mod.rs`, `releases.rs` (`enrich_release`), `checks.rs`: service.
//! - `environments/report.rs` (the Operations page, release detail, and the caller
//!   -> actor lookup for `deploy_start`): **page**. It composes L1 history with L4's
//!   pending operations and the producers' build/SBOM facts.
//! - `environments/promotion.rs`, `recovery.rs`: **composition at the router** (D2). A
//!   promotion or recovery reads L1 history, validates a deploy agent (L3's roster and
//!   roles) and creates and starts an L4 workflow; L1 never starts L4 work.
//!   `settle_run_deployments`/`reconcile_run_deployments` list L4 runs and call L1.
//! - `github_deployments.rs`: an **L4** outbound mirror. It reads L1's
//!   `DeploymentPublicationFact` as a reader (`Facts<L4>`) and records its receipts in
//!   L4's workflow store; its busy lock moved to `L4State` with it.
//! - `doctor.rs`: **page** (L1's Doctor tab composes L2's dependency report and gateway
//!   rows), filed with the router.
//!
//! S5b:
//! - `backup/`: service (`archive.rs`, `repos.rs` are plain helpers).
//! - `host_power.rs`: L1 (the `HostPower` runner, lock and reading, no `Engine`).
//!   `host_power/page.rs`: **page**. The Mac tab pairs L1's reading with the journal of
//!   changes, which lives in L4's task store, so it is `impl Engine` beside the router.
//! - `power.rs`: L1's sleep assertion. It has no `Engine` coupling; dispatch acquires and
//!   releases it from L4 code in `engine.rs`, which becomes the L2 -> L1 host command in S8c.
//! - `renewals/mod.rs`: **page**. Important Dates composes L1's and L2's expiry caches,
//!   L6's policy attestations and clock, and the notify hook. The observation job writes
//!   both L1's and L2's caches. `renewals/probes.rs` (pure probes) stays L1.
use crate::engine::Engine;
use crate::facts::Wiring;
use crate::state::L1State;
use factory_kernel::L1;

pub(crate) struct L1Service<'a> {
    pub(crate) state: &'a L1State,
    pub(crate) wiring: Wiring<'a, L1>,
}

impl Engine {
    pub(crate) fn l1_service(&self) -> L1Service<'_> {
        L1Service {
            state: &self.l1,
            wiring: Wiring::new(self),
        }
    }
}

impl<'s> L1Service<'s> {
    /// L1's own backup facts, over its own store and lock: a same-level read is a
    /// plain call here, never a `Facts` lookup. `facts::infrastructure_backup`
    /// hands the same provider to upper readers.
    pub(crate) fn backup_provider(&self) -> factory_infrastructure::backup_facts::Provider<'s> {
        let snapshot = self.wiring.snapshot();
        factory_infrastructure::backup_facts::Provider {
            store: &self.state.backups,
            busy: &self.state.backup_busy,
            root: snapshot.root.clone(),
            instance: snapshot.config.instance.name.clone(),
            config: snapshot.config.infrastructure.backup.clone(),
            booted_at: self.wiring.booted_at(),
        }
    }

    /// L1's Codex model list (`#340`), over its own cache, with the codex agents
    /// declared right now. `facts::l1` hands the same provider to upper readers.
    pub(crate) fn codex_models_provider(&self) -> factory_infrastructure::codex_models::Provider<'s> {
        factory_infrastructure::codex_models::Provider {
            cache: &self.state.codex_models,
            agents: crate::codex_models::codex_agents(&self.wiring.snapshot()),
        }
    }

    /// The Codex model fact as the Infrastructure page shows it: a same-level
    /// read of L1's own provider. Never fetches anything.
    pub(crate) async fn codex_models(&self) -> Option<factory_kernel::CodexModelsFact> {
        use factory_kernel::Provide;
        let provider = self.codex_models_provider();
        if provider.agents.is_empty() {
            return None;
        }
        Provide::<factory_kernel::CodexModelsFact>::get(&provider, &()).await.ok()
    }

    pub(crate) fn web_traffic_provider(&self) -> factory_infrastructure::web_analysis::Provider {
        let snapshot = self.wiring.snapshot();
        factory_infrastructure::web_analysis::Provider {
            root: snapshot.root.clone(),
            scopes: snapshot.scope_tree(),
            declarations: snapshot
                .config
                .scopes
                .iter()
                .filter_map(|s| Some((s.name.clone(), s.web_analysis.clone()?)))
                .collect(),
        }
    }

    /// The visitor totals (`#431`) of the public sites a scope and everything
    /// below it declare: the declared files, read fresh. L1 keeps no copy.
    pub(crate) fn web_analysis(
        &self,
        scope: Option<&str>,
    ) -> factory_core::error::Result<factory_infrastructure::web_analysis::WebAnalysisReport> {
        self.web_traffic_provider().report(scope)
    }
}

/// Test-only forwarders so the existing tests keep calling `engine.<method>`.
#[cfg(test)]
mod test_forwarders {
    use crate::engine::Engine;
    use factory_core::environments::{
        DeployFinish, Deployment, DeployVerification, ReleaseAdd, ReleaseFacts, SamplePage, SampleQuery,
    };
    use factory_core::backup::{BackupReport, BackupTrigger, Restoration, Snapshot, Verification};
    use factory_core::error::Result;
    use std::path::PathBuf;

    impl Engine {
        pub(crate) async fn backup_report(&self) -> Result<BackupReport> {
            self.l1_service().backup_report().await
        }
        pub(crate) async fn backup_run(&self, trigger: BackupTrigger, by: String) -> Result<Snapshot> {
            self.l1_service().backup_run(trigger, by).await
        }
        pub(crate) async fn backup_verify(
            &self,
            snapshot: Option<String>,
            identity: Option<PathBuf>,
            by: String,
        ) -> Result<Verification> {
            self.l1_service().backup_verify(snapshot, identity, by).await
        }
        pub(crate) async fn backup_restore(
            &self,
            snapshot: String,
            into: PathBuf,
            identity: Option<PathBuf>,
        ) -> Result<Restoration> {
            self.l1_service().backup_restore(snapshot, into, identity).await
        }
        pub(crate) async fn deploy_finish(&self, req: DeployFinish) -> Result<Deployment> {
            self.l1_service().deploy_finish(req).await
        }
        pub(crate) async fn release_add(&self, req: ReleaseAdd) -> Result<(String, ReleaseFacts)> {
            self.l1_service().release_add(req).await
        }
        pub(crate) async fn check_environment(&self, environment: &str) -> Result<DeployVerification> {
            self.l1_service().check_environment(environment).await
        }
        pub(crate) async fn environment_samples(&self, query: SampleQuery) -> Result<SamplePage> {
            self.l1_service().environment_samples(query).await
        }
    }
}

#[cfg(test)]
mod web_analysis_tests {
    use crate::engine::Engine;
    use factory_core::config::{Config, Factory, Instance, Scope};
    use factory_infrastructure::web_analysis::WebAnalysisDecl;
    use factory_plugins::{Registry, SqliteStore};
    use std::path::PathBuf;
    use std::sync::Arc;

    fn scope(name: &str, file: Option<&str>) -> Scope {
        Scope {
            name: name.rsplit('/').next().unwrap().into(),
            path: PathBuf::from(name),
            web_analysis: file.map(|f| WebAnalysisDecl { file: Some(f.into()) }),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_scope_shows_its_own_and_its_childrens_sites() {
        let root = std::env::temp_dir().join(format!("factory-l1-web-analysis-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("projects/site/blog")).unwrap();
        let document = r#"{"version":1,"generated_at":"2026-12-26T10:00:00Z","sites":{"example.org":{"days":{}}}}"#;
        std::fs::write(root.join("projects/site/blog/web.json"), document).unwrap();
        let config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            scopes: vec![
                scope("projects/site", Some("missing.json")),
                scope("projects/site/blog", Some("web.json")),
                scope("projects/plain", None),
            ],
            ..Default::default()
        };
        let engine = Arc::new(Engine::new(
            Factory { root: root.clone(), config },
            Registry::with_builtins(),
            Arc::new(SqliteStore::in_memory().unwrap()),
            PathBuf::from("/bin/factory"),
            Vec::new(),
        ));
        let rows = |scope: Option<&str>| engine.l1_service().web_analysis(scope).unwrap().scopes;
        let names = |scope| rows(scope).into_iter().map(|r| r.scope).collect::<Vec<_>>();
        assert_eq!(names(None), ["site", "blog"], "a scope that declares nothing has no row");
        assert_eq!(names(Some("site")), ["site", "blog"]);
        assert_eq!(names(Some("blog")), ["blog"]);
        let now = "2026-12-29T00:30:00Z".parse().unwrap();
        let ids =
            ["web_visitors", "web_page_views"].map(|id| factory_kernel::MetricId::new(id).unwrap());
        let file = root.join("projects/site/blog/web.json");
        std::fs::write(
            &file,
            r#"{"version":1,"generated_at":"2026-12-29T00:15:00Z","zone":"Europe/Berlin",
            "sites":{"example.org":{"days":{"2026-12-28":{"visitors":{"all":2},"views":{"all":8}},
                "2026-12-29":{"visitors":{"all":1},"views":{"all":3}}}}}}"#,
        )
        .unwrap();
        let day = Some(factory_core::metrics::MetricsWindow::Day);
        let metrics = engine
            .metrics_for(&ids, now, Some("blog"), day)
            .await
            .unwrap();
        assert_eq!(
            metrics.values.iter().map(|v| v.value).collect::<Vec<_>>(),
            [Some(2.0), Some(8.0)]
        );
        assert_eq!(metrics.series[0].points.len(), 1);
        let parent = engine
            .metrics_for(&ids, now, Some("site"), day)
            .await
            .unwrap();
        assert!(parent
            .values
            .iter()
            .all(|v| v.value.is_none() && v.reason.is_some()));
        let stale = engine
            .metrics_for(&ids, now + chrono::Duration::hours(3), Some("blog"), day)
            .await
            .unwrap();
        assert!(stale.values.iter().all(|v| v.value.is_none()));
        assert!(names(Some("plain")).is_empty());
        assert!(rows(Some("site"))[0].reason.is_some() && rows(Some("blog"))[0].sites.contains_key("example.org"));
        assert!(engine.l1_service().web_analysis(Some("nowhere")).is_err());
        std::fs::remove_dir_all(root).ok();
    }
}
