//! Where policy requests are served. Like `datasets.rs`: the authored
//! catalogues under `<root>/.factory/policies/` are the source of truth for
//! *what* a control is (`factory_core::policy`, pure and tested on its
//! own), re-read on every request. L6 supplies resolved declarations,
//! receipts and budget intent; the physical L5 evidence service performs
//! every live lower check read. L6 owns report/detail/link composition;
//! only transport wiring and remaining commands stay here.
//!
//! The one piece of state this module owns is the attestations themselves,
//! kept in `PolicyStore` (`store.rs`), append-only.

mod clock;
mod store;
pub use store::PolicyStore;

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;

use chrono::Utc;
use factory_core::config::Factory;
#[cfg(test)]
use factory_core::config::Scope;
use factory_core::error::{FactoryError, Result};
use factory_core::policy::{Attestation, ControlRef};
#[cfg(test)]
use factory_core::policy;
use factory_core::policy_export;
#[cfg(test)]
use factory_core::checks::CheckSource;
use factory_core::protocol::{PolicyControlDetail, PolicyReport, WorkflowEnforcement, WorkflowEnforcementFinding};
use factory_core::reporting_clock::{self, ClockMark};
#[cfg(test)]
use factory_core::reporting_clock::ClockDeadlineState;
use factory_core::task::Task;
#[cfg(test)]
use factory_kernel::SecretsPresence;
#[cfg(test)]
use factory_kernel::L6;
#[cfg(test)]
use crate::facts::Facts;
use crate::facts::TaskInventoryQuery;
use factory_kernel::TaskInventoryFact;

use crate::access::Caller;
use crate::l6_service::L6Service;
#[cfg(test)]
use crate::engine::Engine;

#[cfg(test)]
use factory_assurance::evidence::{needs_backup_facts, needs_attested_facts};
#[cfg(test)]
use factory_kernel::{TaskFact, DaemonConfigFact};
#[cfg(test)]
use crate::facts::NamedQuery;


impl<'s> L6Service<'s> {
    /// Outside-only construction from the current raw declarations and own
    /// L6 receipt store. No resolved chain, status or callback enters L6.
    pub(crate) fn policy_intent_service(
        &self,
        snapshot: &Factory,
    ) -> factory_direction::policy_intent::Service<'s> {
        use factory_direction::policy_intent::Service;
        Service::new(
            snapshot.root.clone(),
            crate::intent::policy_configuration(snapshot),
            &self.state.policies,
        )
    }
    /// The authored budget caps a metric plan needs, as plain L5 input.
    pub(crate) async fn metric_quality_budgets(
        &self,
        snapshot: &Factory,
        plan: &factory_assurance::metrics_service::Plan,
    ) -> factory_assurance::metrics_service::QualityBudgets {
        crate::intent::Intent::of(snapshot).quality_budgets(plan).await
    }

    /// Own catalogue read plus the L5 knowledge-tag port. Both filesystem
    /// walks stay off the async executor; providers own their fact reads.
    #[cfg(test)]
    pub(crate) async fn load_policies_and_tags(
        &self,
    ) -> Result<(policy::Policies, BTreeSet<String>)> {
        let snapshot = self.wiring.snapshot();
        let provider = self.wiring.provider::<factory_kernel::KnowledgeTags>();
        self.policy_intent_service(&snapshot)
            .policies_with_tags(&provider)
            .await
    }

    /// Downward authored inputs only. Compliance is evaluated by L5, not
    /// obtained by asking for an upper-level Policy page.
    pub(crate) async fn metric_policy_inputs(
        &self,
        snapshot: &Factory,
        scope: Option<&str>,
    ) -> Result<factory_assurance::metrics_service::PolicyInputs> {
        self.policy_intent_service(snapshot)
            .metric_inputs(scope)
            .await
    }

    /// Historical request failure dependencies from the full Policy page.
    /// These decorations have no part in L5's computation. Keep their IO
    /// outside the service; no task page or workflow lint crosses into L5.
    pub(crate) async fn metric_policy_preflight(
        &self,
        snapshot: &Factory,
        scope: Option<&str>,
        has_rows: bool,
    ) -> Result<()> {
        if has_rows {
            self.wiring.facts()
                .get::<TaskInventoryFact>(&TaskInventoryQuery::All)
                .await?;
        }
        self.policy_workflow_enforcement(snapshot, scope).await?;
        Ok(())
    }

    /// Compatibility composition: L5 owns all live check-evidence gathering;
    /// L6 supplies only authored budget configuration.
    #[cfg(test)]
    pub(crate) async fn dataset_level_facts<S: CheckSource>(
        &self,
        per_scope_applied: &[(&Scope, Vec<S>)],
    ) -> Result<(
        BTreeMap<String, policy::GateFact>,
        Option<policy::DaemonFact>,
        BTreeMap<String, SecretsPresence>,
        Option<factory_core::backup::BackupFact>,
        Option<factory_core::budget::PolicyConfig>,
    )> {
        let targets: Vec<_> = per_scope_applied.iter().map(|(scope, applied)| (scope.name.as_str(), applied.as_slice())).collect();
        let shared = self.wiring.check_service(self.wiring.snapshot().scope_tree()).shared(&targets).await?;
        let budget = crate::intent::Intent::of(&self.wiring.snapshot())
            .budget_for(&per_scope_applied.iter().map(|(_, subjects)| subjects.as_slice()).collect::<Vec<_>>())
            .await?;
        Ok((shared.gates, shared.daemon, shared.credentials, shared.backup, budget))
    }

    async fn policy_workflow_enforcement(
        &self, snapshot: &Factory, scope: Option<&str>,
    ) -> Result<(Vec<WorkflowEnforcement>, Vec<WorkflowEnforcementFinding>)> {
        let blueprints = self.wiring.provider::<factory_kernel::WorkflowBlueprintFact>();
        let preview = self.wiring.provider::<factory_kernel::WorkflowPreviewFact>();
        self.policy_service(snapshot).workflow_enforcement(scope, &blueprints, &preview).await
    }

    pub(crate) fn policy_service(
        &self,
        snapshot: &Factory,
    ) -> factory_direction::policy_service::Service<'s> {
        factory_direction::policy_service::Service::new(self.policy_intent_service(snapshot))
    }

    /// Outside transport wiring; L6 owns the complete Policy read, including
    /// typed L5 previews at their historical final failure precedence.
    pub(crate) async fn policy_report(&self, scope: Option<&str>) -> Result<PolicyReport> {
        let snapshot = self.wiring.snapshot();
        let knowledge = self.wiring.provider::<factory_kernel::KnowledgeTags>();
        let checks = self.wiring.provider::<factory_kernel::CheckEvaluationFact>();
        let inventory = self.wiring.provider::<TaskInventoryFact>();
        let blueprints = self.wiring.provider::<factory_kernel::WorkflowBlueprintFact>();
        let preview = self.wiring.provider::<factory_kernel::WorkflowPreviewFact>();
        self
            .policy_service(&snapshot)
            .report_with_workflows(scope, &knowledge, &checks, &inventory, &blueprints, &preview)
            .await
    }

    /// Every template on disk and who picks from it (#390).
    pub(crate) async fn policy_templates(
        &self,
    ) -> Result<Vec<factory_core::protocol::TemplateSummary>> {
        let snapshot = self.wiring.snapshot();
        self.policy_service(&snapshot).templates().await
    }

    /// One template and each asked scope's selection from it (#390).
    pub(crate) async fn policy_template(
        &self,
        name: &str,
        scope: Option<&str>,
    ) -> Result<factory_core::protocol::TemplateView> {
        let snapshot = self.wiring.snapshot();
        self.policy_service(&snapshot).template(name, scope).await
    }

    pub(crate) async fn policy_control(
        &self,
        control: ControlRef,
        scope: &str,
    ) -> Result<PolicyControlDetail> {
        let snapshot = self.wiring.snapshot();
        let knowledge = self.wiring.provider::<factory_kernel::KnowledgeTags>();
        let checks = self.wiring.provider::<factory_kernel::CheckEvaluationFact>();
        let inventory = self.wiring.provider::<TaskInventoryFact>();
        self.policy_service(&snapshot)
            .detail(control, scope, &knowledge, &checks, &inventory)
            .await
    }

    /// Record an attestation: `Request::PolicyAttest`. Refuses empty
    /// evidence, a past or missing expiry, an unknown control, and a
    /// control that does not apply -- or is `n/a` -- at `scope`. With
    /// `clock` or `corrective` set (CRA Art. 14 reporting evidence), also
    /// refuses any control but `cra/art-14`, an
    /// unknown clock item, one whose own scope is not exactly `scope` (a
    /// subtree read would otherwise let a root-scope attestation cover a
    /// child's item), an excluded item, and a deadline that already has a
    /// live (unwithdrawn) submission. Corrective measures additionally refuse
    /// future availability and duplicate live anchors; a final submission
    /// requires an evidenced anchor. Expiry never erases either clock record.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn policy_attest(
        &self,
        caller: &Caller,
        control: ControlRef,
        scope: String,
        evidence: String,
        note: Option<String>,
        expires_at: chrono::DateTime<Utc>,
        clock: Option<ClockMark>,
        corrective: Option<reporting_clock::CorrectiveMeasureMark>,
    ) -> Result<Attestation> {
        let snapshot = self.wiring.snapshot();
        let knowledge = self.wiring.provider::<factory_kernel::KnowledgeTags>();
        let findings = self.wiring.provider::<factory_kernel::ExploitedFinding>();
        let reports = self.wiring.provider::<factory_kernel::ConfirmedSecurityReport>();
        self.policy_service(&snapshot)
            .attest(
                &caller_name(caller),
                control,
                scope,
                evidence,
                note,
                expires_at,
                clock,
                corrective,
                &knowledge,
                &findings,
                &reports,
            )
            .await
    }

    /// Outside wiring only; L6 owns validation and the append-only write.
    pub(crate) async fn policy_withdraw(
        &self,
        caller: &Caller,
        id: String,
        reason: Option<String>,
    ) -> Result<Attestation> {
        let snapshot = self.wiring.snapshot();
        self.policy_service(&snapshot)
            .withdraw(&caller_name(caller), id, reason)
            .await
    }

    /// Close a gap: `Request::PolicyRemediate`. Creates the task through the
    /// exact path `Request::TaskCreate` itself uses -- `Engine::create`, the
    /// same function that request's own dispatch arm calls -- so every
    /// validation it does (agent/runtime resolution, an empty title, a
    /// schedule/retry mismatch) and its `Event::TaskCreated` apply here too.
    /// Never routed through `self.handle_request(Request::TaskCreate(..))`,
    /// which would re-enter as the owner and launder whatever grant the
    /// real caller holds into full, unscoped task-creation authority.
    ///
    /// Refused outright when `control` is already `satisfied`, `attested`,
    /// or `n/a` at `scope` -- there is no gap to remediate. Otherwise,
    /// refused, naming the existing task, when a non-terminal task already
    /// carries the label `policy=<framework>/<id>` in `scope` -- an exact
    /// match against `control`'s own `framework/id` spelling, never a
    /// title guess the way `task`/`workflow` checks have to fall back to.
    pub(crate) async fn policy_remediate(&self, control: ControlRef, scope: String, agent: Option<String>) -> Result<Task> {
        let snapshot = self.wiring.snapshot();
        let scope = snapshot.scope(&scope)?.name.clone();
        // Reuses the same evaluation `Request::PolicyControl` itself
        // answers with -- status, reasons, refs, the catalogue's own
        // `remediation:` text -- rather than a second, parallel pass over
        // the catalogue and the evidence stores.
        let detail = self.policy_control(control.clone(), &scope).await?;

        let observer = crate::commands::CreationObserver(self.wiring.bus().clone());
        let receipt = self.wiring.direction(&observer)
            .policy(control, &scope, agent, &detail)
            .await?;
        self.wiring.task_snapshot(receipt.id).await
    }

    /// The non-terminal task in `scope` labelled `policy=<control>`, if one
    /// is open: what `policy_remediate` refuses a second task over, and what
    /// `policy_control` reports as `open_task` (`#98`). An exact match on
    /// the label, never a title guess.
    #[cfg(test)]
    pub(crate) async fn open_policy_task(&self, control: &ControlRef, scope: &str) -> Result<Option<TaskInventoryFact>> {
        let label = control.to_string();
        Ok(self.wiring.facts()
            .get::<TaskInventoryFact>(&TaskInventoryQuery::Exact(scope.to_string()))
            .await?
            .into_iter()
            .find(|t| open_policy_label(t) == Some(label.as_str())))
    }

    /// `Request::PolicyExport`'s data: `policy_report(scope)` plus, per row,
    /// every attestation recorded at that row's own scope -- the scope that
    /// owns the controls (#390), the same exact-scope rule the evaluation
    /// applies, kept here rather than folded into a status and discarded. An audit wants a control's *whole*
    /// attestation history at a scope (withdrawn and expired included), not
    /// only whichever one currently decides its status the way
    /// `ControlStatus.refs` does.
    pub(crate) async fn policy_export(&self, scope: Option<&str>) -> Result<policy_export::PolicyExport> {
        let snapshot = self.wiring.snapshot();
        let report = self.policy_report(scope).await?;
        let all_attestations = self.state.policies.all().await?;

        let mut attestations: BTreeMap<String, Vec<Attestation>> = BTreeMap::new();
        for row in &report.rows {
            let relevant: Vec<Attestation> = all_attestations
                .iter()
                .filter(|att| att.scope == row.scope)
                .cloned()
                .collect();
            attestations.insert(row.scope.clone(), relevant);
        }

        Ok(policy_export::PolicyExport {
            instance: snapshot.config.instance.name.clone(),
            scope: report.scope.clone(),
            produced_at: Utc::now(),
            report,
            attestations,
        })
    }

    /// `policy_export`, rendered as `format` (`"md"` or `"json"`; anything
    /// else is refused) -- the filename and body `Payload::PolicyExport`
    /// carries. Kept beside `policy_export` rather than in `engine.rs`'s
    /// dispatch, since the `http` interface's own export route needs the
    /// same two values without going through the ordinary `Payload`
    /// envelope (`interfaces/http.rs`'s `policy_export` handler builds a
    /// download response from them instead).
    pub(crate) async fn policy_export_render(&self, scope: Option<&str>, format: &str) -> Result<(String, String)> {
        let export = self.policy_export(scope).await?;
        let filename = policy_export::export_filename(&export, format);
        let body = match format {
            "md" => policy_export::export_markdown(&export),
            "json" => serde_json::to_string_pretty(&export)
                .map_err(|e| FactoryError::Other(anyhow::anyhow!("rendering policy export: {e}")))?,
            other => {
                return Err(FactoryError::BadRequest(format!(
                    "unknown export format {other:?}; expected \"md\" or \"json\""
                )));
            }
        };
        Ok((filename, body))
    }
}

/// `attested_by`/`Withdrawal.by`: the owner speaks as `"owner"`, an agent as
/// its own name -- not `scope/name`, since an attestation's `scope` field
/// already says where it was recorded for.
/// Who a request is recorded as coming from, in words fit for an audit
/// trail -- shared with `goals/mod.rs`'s check-ins, the same "who" a
/// `CheckIn.by`/`Attestation.attested_by` both want.
pub(crate) fn caller_name(caller: &Caller) -> String {
    match caller {
        Caller::Owner => "owner".to_string(),
        Caller::Agent { name, .. } => name.clone(),
    }
}

/// A task's `policy=` label while it is still open -- `None` once it is
/// terminal, or when it carries no such label. The one predicate
/// `policy_report`'s `open_tasks` and `open_policy_task` both read, so the
/// tab's "Task open" and the remediation refusal can never disagree.
#[cfg(test)]
use factory_direction::remediation::open_policy_label;

#[cfg(test)]
mod tests {
    //! The engine-level report and write paths, on a temporary instance --
    //! not `policy::` itself (covered on its own in `factory-core`) and not
    //! `PolicyStore` (covered in `store.rs`), but the two glued together the
    //! way a real request sees them: the catalogues and the knowledge vault
    //! on disk, a real scope tree, and the store behind `Engine`.

    use super::*;
    use factory_core::config::ForemanConfig;
    use chrono::DateTime;
    use factory_core::adapter::store::task_from_new;
    use factory_core::adapter::TaskStore;
    use factory_core::config::{Config, DaemonConfig, Factory, Instance, InterfaceConfig, Scope};
    use factory_core::control_plan::{
        AttestationVerdict, RequiredStep, StepAttestation, StepKind, GATE_ACTOR,
    };
    use factory_core::dependencies::AttachmentKind;
    use factory_core::policy::{ControlRef, ControlStatus, StatusKind};
    use factory_core::protocol::Payload;
    use factory_core::run::{NewRun, RunPatch, RunStatus, Trigger};
    use factory_core::task::NewTask;
    use factory_plugins::{Registry, SqliteStore};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// A scope at `path` named `name`, declaring `policies` inline --
    /// mirrors `factory_core::config`'s own `scope_with_policies` test
    /// helper. Names and paths deliberately differ so a test that gets the
    /// tree wrong by name rather than by path fails loudly.
    fn scope_at(id: &str, name: &str, path: &str, policies_yaml: &str) -> Scope {
        let mut yaml = format!("id: {id}\nname: {name}\n");
        if !policies_yaml.is_empty() {
            yaml.push_str(&format!("policies:\n{policies_yaml}"));
        }
        let mut scope: Scope = serde_yaml_ng::from_str(&yaml).unwrap();
        scope.path = PathBuf::from(path);
        scope
    }

    /// `<root>/<scope_path>/.factory/policies/<framework>.yaml` -- a scope's
    /// own policy (#390). Nothing is inherited, so a fixture that wants a
    /// framework in several scopes writes it into each.
    fn write_policy(root: &std::path::Path, scope_path: &str, framework: &str, yaml: &str) {
        let dir = factory_core::policy::scope_policies_dir(root, std::path::Path::new(scope_path));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{framework}.yaml")), yaml).unwrap();
    }

    /// `company` (`.`) is root and commits the instance to `cra` for every
    /// scope, via the top-level `policies:` every chain always prepends.
    /// `engineering` (`projects`) adds nothing of its own; `demo-app`
    /// (`projects/demo`), below it, marks control `c` not applicable.
    /// `sibling` (`other`) sits outside `projects` entirely, to prove a
    /// scope query never reaches sideways.
    ///
    /// The catalogue: `a` is a `knowledge` check whose tag the vault
    /// carries (so it is `satisfied` everywhere), `b` is an `attestation`
    /// check (so it starts `open` everywhere), `c` is a `knowledge` check
    /// whose tag nothing carries (so it is `open` wherever it still
    /// applies, and `not_applicable` at `demo-app` alone), and `d`/`e`/`f`
    /// are `task`/`workflow`/`gate` checks naming a task, workflow and
    /// dataset no test creates by default (so they start `open` everywhere
    /// too -- see the tests below, which create one in the real store).
    fn test_engine() -> Arc<Engine> {
        let root = std::env::temp_dir().join(format!("factory-policies-test-{}", uuid::Uuid::new_v4()));
        let cra = "framework: cra\n\
             title: Cyber Resilience Act\n\
             kind: regulation\n\
             controls:\n\
             \x20\x20- id: a\n\x20\x20\x20\x20title: Control A\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: knowledge\n\
             \x20\x20- id: b\n\x20\x20\x20\x20title: Control B\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: attestation\n\
             \x20\x20- id: c\n\x20\x20\x20\x20title: Control C\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: knowledge\n\
             \x20\x20- id: d\n\x20\x20\x20\x20title: Control D\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: task\n\x20\x20\x20\x20\x20\x20\x20\x20task: sbom export\n\x20\x20\x20\x20\x20\x20\x20\x20max_age: 7d\n\
             \x20\x20- id: e\n\x20\x20\x20\x20title: Control E\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: workflow\n\x20\x20\x20\x20\x20\x20\x20\x20workflow: release train\n\x20\x20\x20\x20\x20\x20\x20\x20max_age: 7d\n\
             \x20\x20- id: f\n\x20\x20\x20\x20title: Control F\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: gate\n\x20\x20\x20\x20\x20\x20\x20\x20dataset: smoke\n\x20\x20\x20\x20\x20\x20\x20\x20max_age: 7d\n";
        // Every scope owns the same CRA policy (#390); `demo-app`'s marks
        // `c` not applicable in its own file.
        for path in [".", "projects", "other"] {
            write_policy(&root, path, "cra", cra);
        }
        write_policy(
            &root,
            "projects/demo",
            "cra",
            &cra.replace(
                "\x20\x20- id: c\n",
                "\x20\x20- id: c\n\x20\x20\x20\x20not_applicable: \"we ship no hardware\"\n",
            ),
        );

        std::fs::create_dir_all(root.join(".factory/knowledge")).unwrap();
        std::fs::write(
            root.join(".factory/knowledge/page.md"),
            "---\ntags: [control/cra/a]\n---\n# Page\n",
        )
        .unwrap();

        let mut config = Config {
            instance: Instance {
                id: "test".into(),
                name: "test".into(),
            },
            ..Default::default()
        };
        config.scopes = vec![
            scope_at("company-id", "company", ".", ""),
            scope_at("engineering-id", "engineering", "projects", ""),
            scope_at("demo-app-id", "demo-app", "projects/demo", ""),
            scope_at("sibling-id", "sibling", "other", ""),
        ];

        let factory = Factory { root, config };
        let registry = Registry::with_builtins();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        Arc::new(Engine::new(factory, registry, store, PathBuf::from("factory"), Vec::new()))
    }

    fn by_id(statuses: &[ControlStatus]) -> BTreeMap<&str, &ControlStatus> {
        statuses.iter().map(|s| (s.control.id.as_str(), s)).collect()
    }

    /// `#278`: a policy control's `check: metric` on a scope's own
    /// `reported.<source>.<metric>` id is judged by the real
    /// `scope.metrics` -> `reported` -> `metrics_service` path -- met,
    /// not_met, stale and no_data all the way through, not a synthetic
    /// `Evidence`. A dedicated one-scope engine, not `test_engine()`'s
    /// shared fixture, since this declares its own metrics source --
    /// mirrors `quality::tests::a_reported_metric_measure_reads_met_not_met_stale_and_no_data_exactly_like_a_built_in_metric`,
    /// for a policy control instead of a quality scenario. Every outcome
    /// but `met` reads `open`: ADR 0004's status vocabulary has no bucket
    /// of its own for "used to be current" or "found but wrong".
    #[tokio::test]
    async fn a_metric_check_reads_met_not_met_stale_and_no_data_through_the_real_reported_metrics_path()
    {
        let root = std::env::temp_dir()
            .join(format!("factory-policy-reported-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(
            root.join(".factory/policies/gobd.yaml"),
            "framework: gobd\ntitle: GoBD\nkind: regulation\ncontrols:\n\
             \x20\x20- id: belegprinzip\n\x20\x20\x20\x20title: Belegprinzip\n\x20\x20\x20\x20evidence:\n\
             \x20\x20\x20\x20\x20\x20- check: metric\n\x20\x20\x20\x20\x20\x20\x20\x20metric: reported.finance.beleg_coverage\n\
             \x20\x20\x20\x20\x20\x20\x20\x20above: 0.98\n\x20\x20\x20\x20\x20\x20\x20\x20max_age: 35d\n",
        )
        .unwrap();

        let mut finance = scope_at("finance-id", "finance", ".", "");
        finance.metrics = Some(factory_core::config::ScopeMetricsDeclaration {
            source: Some(factory_core::config::ScopeMetricsSource {
                id: Some("finance".into()),
                file: Some("metrics.json".into()),
                ..Default::default()
            }),
            declare: vec![factory_core::config::ScopeMetricsDeclared {
                id: Some("beleg_coverage".into()),
                title: Some("Beleg coverage".into()),
                unit: Some("ratio".into()),
                better: Some("higher".into()),
                ..Default::default()
            }],
        });
        let config = Config {
            instance: Instance {
                id: "test".into(),
                name: "test".into(),
            },
            scope: Some(finance.clone()),
            scopes: vec![finance],
            ..Default::default()
        };
        let registry = Registry::with_builtins();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        let engine = Arc::new(Engine::new(
            Factory {
                root: root.clone(),
                config,
            },
            registry,
            store,
            PathBuf::from("factory"),
            Vec::new(),
        ));

        let write_fixture = |as_of: &str, value_json: &str| {
            std::fs::write(
                root.join("metrics.json"),
                format!(r#"{{"as_of":"{as_of}","metrics":[{{"id":"beleg_coverage","value":{value_json}}}]}}"#),
            )
            .unwrap();
        };
        let control = ControlRef::new("gobd", "belegprinzip");
        let status_of = |report: &factory_core::protocol::PolicyReport| {
            report
                .rows
                .iter()
                .find(|r| r.scope == "finance")
                .unwrap()
                .statuses
                .iter()
                .find(|s| s.control == control)
                .unwrap()
                .status
                .kind()
        };

        // no_data: the scope's own tooling has not written the file yet.
        let report = engine.policy_report(None).await.unwrap();
        assert_eq!(
            status_of(&report),
            StatusKind::Open,
            "no file yet reads open, never a pass"
        );

        // met: 0.99 is above the 0.98 bound, fresh -- satisfied, closing the control.
        write_fixture(&Utc::now().to_rfc3339(), "0.99");
        let report = engine.policy_report(None).await.unwrap();
        assert_eq!(status_of(&report), StatusKind::Satisfied);

        // not_met: 0.5 is below the bound.
        write_fixture(&Utc::now().to_rfc3339(), "0.5");
        let report = engine.policy_report(None).await.unwrap();
        assert_eq!(
            status_of(&report),
            StatusKind::Open,
            "not_met reads open -- there is no status of its own for it"
        );

        // stale: a met value older than the control's own 35d max_age.
        let old = (Utc::now() - chrono::Duration::days(40)).to_rfc3339();
        write_fixture(&old, "0.99");
        let report = engine.policy_report(None).await.unwrap();
        assert_eq!(
            status_of(&report),
            StatusKind::Open,
            "stale reads open too, never Status::Stale, for a metric check"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// `#278` phase 2: a `reported.*` id belongs to its declaring scope --
    /// a root-declared control naming `reported.finance.x` reads
    /// `satisfied` for `finance` itself and for `company` (the root,
    /// whose subtree includes `finance`), but `open` -- with phase 1's own
    /// "outside the selected subtree" reason -- for `sibling`, which has
    /// nothing to do with finance's number. Overclaiming a sibling's
    /// evidence from an unrelated scope's reported metric is exactly the
    /// direction ADR 0004 forbids.
    #[tokio::test]
    async fn a_metric_check_applies_phase_1s_scope_coverage_per_evaluated_scope() {
        let root = std::env::temp_dir()
            .join(format!("factory-policy-reported-coverage-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(
            root.join(".factory/policies/gobd.yaml"),
            "framework: gobd\ntitle: GoBD\nkind: regulation\ncontrols:\n\
             \x20\x20- id: belegprinzip\n\x20\x20\x20\x20title: Belegprinzip\n\x20\x20\x20\x20evidence:\n\
             \x20\x20\x20\x20\x20\x20- check: metric\n\x20\x20\x20\x20\x20\x20\x20\x20metric: reported.finance.beleg_coverage\n\
             \x20\x20\x20\x20\x20\x20\x20\x20above: 0.98\n",
        )
        .unwrap();
        std::fs::write(
            root.join("metrics.json"),
            r#"{"as_of":"2026-10-05T09:00:00Z","metrics":[{"id":"beleg_coverage","value":0.99}]}"#,
        )
        .unwrap();

        let company = scope_at("company-id", "company", ".", "");
        let mut finance = scope_at("finance-id", "finance", "finance", "");
        finance.metrics = Some(factory_core::config::ScopeMetricsDeclaration {
            source: Some(factory_core::config::ScopeMetricsSource {
                id: Some("finance".into()),
                file: Some("../metrics.json".into()),
                ..Default::default()
            }),
            declare: vec![factory_core::config::ScopeMetricsDeclared {
                id: Some("beleg_coverage".into()),
                title: Some("Beleg coverage".into()),
                unit: Some("ratio".into()),
                better: Some("higher".into()),
                ..Default::default()
            }],
        });
        let sibling = scope_at("sibling-id", "sibling", "sibling", "");
        let config = Config {
            instance: Instance {
                id: "test".into(),
                name: "test".into(),
            },
            scope: Some(company.clone()),
            scopes: vec![company, finance, sibling],
            ..Default::default()
        };
        // Each scope owns the same policy naming finance's metric (#390).
        let gobd = std::fs::read_to_string(root.join(".factory/policies/gobd.yaml")).unwrap();
        for path in ["finance", "sibling"] {
            write_policy(&root, path, "gobd", &gobd);
        }
        let registry = Registry::with_builtins();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        let engine = Arc::new(Engine::new(
            Factory {
                root: root.clone(),
                config,
            },
            registry,
            store,
            PathBuf::from("factory"),
            Vec::new(),
        ));

        let control = ControlRef::new("gobd", "belegprinzip");
        let report = engine.policy_report(None).await.unwrap();
        let status_at = |scope: &str| {
            report
                .rows
                .iter()
                .find(|r| r.scope == scope)
                .unwrap()
                .statuses
                .iter()
                .find(|s| s.control == control)
                .unwrap()
                .status
                .clone()
        };

        assert_eq!(
            status_at("finance").kind(),
            StatusKind::Satisfied,
            "finance is its own declaring scope"
        );
        assert_eq!(
            status_at("company").kind(),
            StatusKind::Satisfied,
            "finance is inside the root's own subtree"
        );
        let sibling_status = status_at("sibling");
        assert_eq!(
            sibling_status.kind(),
            StatusKind::Open,
            "sibling has nothing to do with finance's own reported number"
        );
        assert!(
            sibling_status
                .reasons()
                .iter()
                .any(|r| r.contains("outside the selected subtree")),
            "{sibling_status:?}"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn a_scope_query_covers_the_asked_scope_and_its_descendants_only() {
        let engine = test_engine();

        let whole = engine.policy_report(None).await.unwrap();
        let scopes: std::collections::BTreeSet<&str> = whole.rows.iter().map(|r| r.scope.as_str()).collect();
        assert_eq!(
            scopes,
            std::collections::BTreeSet::from(["company", "engineering", "demo-app", "sibling"]),
            "cra applies everywhere via the root's top-level policies:, so every scope gets a row"
        );

        let narrowed = engine.policy_report(Some("engineering")).await.unwrap();
        let scopes: std::collections::BTreeSet<&str> =
            narrowed.rows.iter().map(|r| r.scope.as_str()).collect();
        assert_eq!(
            scopes,
            std::collections::BTreeSet::from(["engineering", "demo-app"]),
            "excludes company (an ancestor) and sibling (not under projects at all)"
        );
    }

    #[tokio::test]
    async fn statuses_reflect_the_knowledge_tag_and_the_declared_not_applicable() {
        let engine = test_engine();
        let report = engine.policy_report(Some("engineering")).await.unwrap();

        let engineering = &report.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses;
        let e = by_id(engineering);
        assert_eq!(e["a"].status.kind(), StatusKind::Satisfied, "the vault carries a's tag");
        assert_eq!(e["b"].status.kind(), StatusKind::Open, "no attestation yet");
        assert_eq!(e["c"].status.kind(), StatusKind::Open, "not marked n/a at engineering itself");

        let demo_app = &report.rows.iter().find(|r| r.scope == "demo-app").unwrap().statuses;
        let d = by_id(demo_app);
        assert_eq!(d["c"].status.kind(), StatusKind::NotApplicable);

        assert_eq!(report.not_applicable.len(), 1);
        assert_eq!(report.not_applicable[0].control, "cra/c".parse().unwrap());
        assert_eq!(report.not_applicable[0].scope, "demo-app");

        // The subtree rollup takes the worst across scopes: c is open for
        // real at engineering even though demo-app opts out of it, so the
        // n/a scope must not paper over the one that still answers for it.
        let cra = report.rollup.iter().find(|r| r.framework == "cra").unwrap();
        assert!(!cra.compliant, "b is open everywhere and c is open at engineering");
    }

    #[tokio::test]
    async fn attesting_and_withdrawing_moves_a_controls_status_and_stops_at_its_own_scope() {
        let engine = test_engine();
        let owner = Caller::Owner;

        let attestation = engine
            .policy_attest(
                &owner,
                "cra/b".parse().unwrap(),
                "demo-app".to_string(),
                "https://example.com/policy".to_string(),
                None,
                Utc::now() + chrono::Duration::days(30),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(attestation.attested_by, "owner");
        assert_eq!(attestation.scope, "demo-app");

        let report = engine.policy_report(None).await.unwrap();
        let demo_app = by_id(&report.rows.iter().find(|r| r.scope == "demo-app").unwrap().statuses);
        assert_eq!(demo_app["b"].status.kind(), StatusKind::Attested);

        let engineering = by_id(&report.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses);
        assert_eq!(
            engineering["b"].status.kind(),
            StatusKind::Open,
            "an attestation recorded at a descendant does not reach its ancestor"
        );

        let withdrawn = engine
            .policy_withdraw(&owner, attestation.id.clone(), Some("superseded".to_string()))
            .await
            .unwrap();
        assert!(withdrawn.withdrawn.is_some());

        let report = engine.policy_report(Some("demo-app")).await.unwrap();
        let demo_app = by_id(&report.rows.iter().find(|r| r.scope == "demo-app").unwrap().statuses);
        assert_eq!(demo_app["b"].status.kind(), StatusKind::Open, "withdrawn, so back to open");

        let err = engine
            .policy_withdraw(&owner, attestation.id.clone(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already withdrawn"), "{err}");
    }

    #[tokio::test]
    async fn policy_attest_refuses_empty_evidence_past_expiry_and_a_control_that_does_not_apply() {
        let engine = test_engine();
        let owner = Caller::Owner;

        let err = engine
            .policy_attest(
                &owner,
                "cra/b".parse().unwrap(),
                "demo-app".to_string(),
                "".to_string(),
                None,
                Utc::now() + chrono::Duration::days(1),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("evidence"), "{err}");

        let err = engine
            .policy_attest(
                &owner,
                "cra/b".parse().unwrap(),
                "demo-app".to_string(),
                "https://example.com".to_string(),
                None,
                Utc::now() - chrono::Duration::days(1),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("future"), "{err}");

        let err = engine
            .policy_attest(
                &owner,
                "cra/zzz".parse().unwrap(),
                "demo-app".to_string(),
                "https://example.com".to_string(),
                None,
                Utc::now() + chrono::Duration::days(1),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("is not a control of \"demo-app\"'s cra policy"),
            "{err}"
        );

        // `c` is marked not applicable at demo-app -- attesting it there is
        // refused too, even though the control itself exists and applies
        // elsewhere in the tree.
        let err = engine
            .policy_attest(
                &owner,
                "cra/c".parse().unwrap(),
                "demo-app".to_string(),
                "https://example.com".to_string(),
                None,
                Utc::now() + chrono::Duration::days(1),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not applicable"), "{err}");
    }

    #[tokio::test]
    async fn policy_control_carries_full_history_including_a_withdrawn_attestation() {
        let engine = test_engine();
        let owner = Caller::Owner;

        let first = engine
            .policy_attest(
                &owner,
                "cra/b".parse().unwrap(),
                "demo-app".to_string(),
                "https://one.example.com".to_string(),
                None,
                Utc::now() + chrono::Duration::days(30),
                None,
                None,
            )
            .await
            .unwrap();
        engine.policy_withdraw(&owner, first.id.clone(), None).await.unwrap();
        engine
            .policy_attest(
                &owner,
                "cra/b".parse().unwrap(),
                "demo-app".to_string(),
                "https://two.example.com".to_string(),
                None,
                Utc::now() + chrono::Duration::days(30),
                None,
                None,
            )
            .await
            .unwrap();

        let detail = engine.policy_control("cra/b".parse().unwrap(), "demo-app").await.unwrap();
        assert_eq!(detail.control, "cra/b".parse().unwrap());
        assert_eq!(detail.attestations.len(), 2, "both attestations, including the withdrawn one");
        assert!(detail.attestations.iter().any(|a| a.id == first.id && a.withdrawn.is_some()));
        assert_eq!(detail.status.kind(), StatusKind::Attested, "the second, unwithdrawn one still covers it");
    }

    /// `#81`, through the real store: `d`'s `task` check names `sbom export`
    /// by title. With no such task at all it is `open`; once one exists in
    /// `engineering` with a fresh `done` run, `resolve_task_and_workflow_facts`
    /// resolves it, `evaluate` calls it `satisfied`, and both
    /// `policy_report` and `policy_control` carry a `refs` entry pointing at
    /// the task and the run -- not just the pure `factory_core::policy`
    /// logic (covered on its own), but the whole path from a real
    /// `TaskStore` through the engine.
    #[tokio::test]
    async fn a_task_check_resolves_against_a_real_task_and_run_in_the_store() {
        let engine = test_engine();

        let before = engine.policy_report(Some("engineering")).await.unwrap();
        let before_engineering = by_id(&before.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses);
        assert_eq!(
            before_engineering["d"].status.kind(),
            StatusKind::Open,
            "no task named `sbom export` exists yet"
        );

        let new_task = factory_core::adapter::store::task_from_new(
            factory_core::task::NewTask {
                title: "sbom export".to_string(),
                ..Default::default()
            },
            "engineering".to_string(),
            "assistant".to_string(),
            "shell".to_string(),
        );
        let task = engine.l4.store.create(&new_task).await.unwrap();
        let run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Manual,
                agent: "assistant".to_string(),
                adapter: "shell".to_string(),
                runtime: "shell".to_string(),
                token: "test-token".to_string(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Done),
                    ended_at: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();

        // The whole tree, so `sibling` (which `Some("engineering")` would
        // exclude) is in the same report to compare against.
        let report = engine.policy_report(None).await.unwrap();
        let engineering = by_id(&report.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses);
        assert_eq!(engineering["d"].status.kind(), StatusKind::Satisfied, "{:?}", engineering["d"].status);
        assert!(engineering["d"].refs.iter().any(|r| r.id == task.id));
        assert!(engineering["d"].refs.iter().any(|r| r.id == run.id));

        // A sibling scope's own task list never satisfies `engineering`'s
        // check -- `task` is resolved per evaluated scope, not instance-wide.
        let sibling = by_id(&report.rows.iter().find(|r| r.scope == "sibling").unwrap().statuses);
        assert_eq!(sibling["d"].status.kind(), StatusKind::Open);

        let detail = engine.policy_control("cra/d".parse().unwrap(), "engineering").await.unwrap();
        assert_eq!(detail.status.kind(), StatusKind::Satisfied);
        assert!(detail.refs.iter().any(|r| r.id == task.id));
    }

    /// The same, for `e`'s `workflow` check, through the real
    /// `WorkflowStore` `Engine::new` already gives a test engine.
    #[tokio::test]
    async fn a_workflow_check_resolves_against_a_real_workflow_and_run_in_the_store() {
        let engine = test_engine();

        let before = engine.policy_report(Some("engineering")).await.unwrap();
        let before_engineering = by_id(&before.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses);
        assert_eq!(before_engineering["e"].status.kind(), StatusKind::Open, "no workflow named `release train` exists yet");

        let draft = factory_core::workflow::WorkflowDraft {
            name: "release train".to_string(),
            description: "ships things".to_string(),
            scope: "engineering".to_string(),
            ..Default::default()
        };
        let definition = factory_core::workflow::WorkflowDefinition::from_draft(draft);
        engine.l4.workflows.put_definition(&definition).await.unwrap();

        let mut run = factory_core::workflow::WorkflowRun::new(definition, factory_core::workflow::WorkflowActor::Owner);
        run.status = factory_core::workflow::WorkflowRunStatus::Done;
        engine.l4.workflows.put_run(&run).await.unwrap();

        let report = engine.policy_report(Some("engineering")).await.unwrap();
        let engineering = by_id(&report.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses);
        assert_eq!(engineering["e"].status.kind(), StatusKind::Satisfied, "{:?}", engineering["e"].status);
        assert!(engineering["e"].refs.iter().any(|r| r.id == run.id));
    }

    /// The same, for `f`'s `gate` check, through the real `BenchStore` --
    /// `evidence.gates` is resolved once per report (`gate_facts_for`), not
    /// once per scope, so this also exercises that a scope that never named
    /// `smoke` still gets a status for it once `engineering` does.
    #[tokio::test]
    async fn a_gate_check_resolves_against_a_real_bench_run_in_the_store() {
        let engine = test_engine();

        let before = engine.policy_report(Some("engineering")).await.unwrap();
        let before_engineering = by_id(&before.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses);
        assert_eq!(before_engineering["f"].status.kind(), StatusKind::Open, "no settled bench run of `smoke` exists yet");

        let case = factory_core::dataset::Case {
            id: "case-1".to_string(),
            title: "Case 1".to_string(),
            scope: "engineering".to_string(),
            instructions: String::new(),
            base: None,
            reset: None,
            gate: Some("exit 0".to_string()),
            timeout_seconds: None,
            origin: None,
        };
        let run = factory_core::bench::BenchRun {
            id: "bench-1".to_string(),
            dataset: "smoke".to_string(),
            dataset_revision: 1,
            cases: vec![case],
            case_bases: BTreeMap::new(),
            agents: vec!["assistant".to_string()],
            attempts_per_case: 1,
            concurrency: 1,
            status: factory_core::bench::BenchRunStatus::Done,
            attempts: Vec::new(),
            started_at: Utc::now() - chrono::Duration::hours(1),
            ended_at: Some(Utc::now()),
            composed_from: Vec::new(),
            source_revisions: Default::default(),
            note: None,
        };
        engine.l5.bench.put_run(&run).await.unwrap();
        let mut attempt =
            factory_core::bench::BenchAttempt::pending("attempt-1".to_string(), "case-1".to_string(), "assistant".to_string(), 1);
        attempt.verdict = Some(factory_core::bench::Verdict::Pass);
        engine.l5.bench.put_attempt(&run.id, &attempt).await.unwrap();

        let report = engine.policy_report(None).await.unwrap();
        let engineering = by_id(&report.rows.iter().find(|r| r.scope == "engineering").unwrap().statuses);
        assert_eq!(engineering["f"].status.kind(), StatusKind::Satisfied, "{:?}", engineering["f"].status);
        assert!(engineering["f"].refs.iter().any(|r| r.id == "bench-1"));

        // `demo-app` names the same dataset -- the shared `gates` resolution
        // (`gate_facts_for`, called once for the whole report) must answer
        // it too, not just the scope that happened to trigger the lookup.
        let demo_app = by_id(&report.rows.iter().find(|r| r.scope == "demo-app").unwrap().statuses);
        assert_eq!(demo_app["f"].status.kind(), StatusKind::Satisfied, "{:?}", demo_app["f"].status);
    }

    // -- roles / sandbox / secrets / daemon ----------------------------------

    /// A second small instance, just for `roles`/`sandbox`/`secrets`/`daemon`:
    /// `root` (the instance root -- named exactly `root` so `ForemanConfig`'s
    /// own default `exclude: ["root"]` keeps it foreman-free) and `team`
    /// (`projects/team`), which declares one `worker` agent with
    /// `sandbox: docker`. `daemon.foreman` is turned on, so `team` also gets
    /// a synthesised foreman -- hard-coded `Sandbox::None` -- proving both
    /// halves of the documented choice to count it in `Scope::agents_with`:
    /// it holds `policy.attest` (the `foreman` preset's grants are
    /// `Grant::ALL`), so `g` (forbidding it) goes `open` at `team` even
    /// though the one agent someone actually *declared* holds nothing of the
    /// kind; and it is the reason `h` (sandbox) still finds something
    /// missing at `team` even though `worker` itself has one.
    ///
    /// `root`'s own `.env` is created on disk so `i` (secrets, default
    /// `absent: [scope_env]`) is `open` there and `satisfied` at `team`,
    /// which has none -- both branches in one engine, and neither reads a
    /// home-directory credential a developer's machine might or might not
    /// have.
    fn l123_test_engine() -> Arc<Engine> {
        let root = std::env::temp_dir().join(format!("factory-policies-l123-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(
            root.join(".factory/policies/house.yaml"),
            "framework: house\n\
             title: House rules\n\
             kind: best-practice\n\
             controls:\n\
             \x20\x20- id: g\n\x20\x20\x20\x20title: No role may attest\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: roles\n\x20\x20\x20\x20\x20\x20\x20\x20forbid: [policy.attest]\n\
             \x20\x20- id: h\n\x20\x20\x20\x20title: Every agent is sandboxed\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: sandbox\n\
             \x20\x20- id: i\n\x20\x20\x20\x20title: No plaintext .env\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: secrets\n\
             \x20\x20- id: j\n\x20\x20\x20\x20title: Power assertion is held\n\x20\x20\x20\x20evidence:\n\x20\x20\x20\x20\x20\x20- check: daemon\n\x20\x20\x20\x20\x20\x20\x20\x20fact: power_assertion\n",
        )
        .unwrap();
        std::fs::write(root.join(".env"), "SECRET=shh\n").unwrap();

        let mut config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            daemon: DaemonConfig {
                foreman: ForemanConfig { enabled: true, ..ForemanConfig::default() },
                ..DaemonConfig::default()
            },
            ..Default::default()
        };
        let house = std::fs::read_to_string(root.join(".factory/policies/house.yaml")).unwrap();
        write_policy(&root, "projects/team", "house", &house);
        let root_scope = scope_at("root-id", "root", ".", "");
        let mut team_scope: Scope = serde_yaml_ng::from_str(
            "id: team-id\nname: team\nagents:\n  - name: worker\n    harness: shell\n    role: worker\n    sandbox: docker\n",
        )
        .unwrap();
        team_scope.path = PathBuf::from("projects/team");
        config.scopes = vec![root_scope, team_scope];

        let factory = Factory { root, config };
        let registry = Registry::with_builtins();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        Arc::new(Engine::new(factory, registry, store, PathBuf::from("factory"), Vec::new()))
    }

    #[tokio::test]
    async fn fact_ports_read_secret_presence_live_and_keep_scopes_separate() {
        let engine = l123_test_engine();
        let facts = Facts::<L6>::new(&engine);
        let scopes = ["root".to_string(), "team".to_string()].into_iter().collect();
        let before = facts.get::<SecretsPresence>(&scopes).await.unwrap();
        assert_eq!(before["root"].get("scope_env"), Some(&true));
        assert_eq!(before["team"].get("scope_env"), Some(&false));
        // Only this test's throwaway .env, never the real instance.
        std::fs::remove_file(engine.factory_snapshot().root.join(".env")).unwrap();
        let after = facts.get::<SecretsPresence>(&scopes).await.unwrap();
        assert_eq!(after["root"].get("scope_env"), Some(&false), "not cached");
        assert!(facts.get::<SecretsPresence>(&BTreeSet::new()).await.unwrap().is_empty());
        assert!(facts.get::<SecretsPresence>(&["missing".into()].into_iter().collect()).await.is_err());
    }

    #[tokio::test]
    async fn knowledge_tag_port_observes_file_changes_without_an_event_or_cache() {
        let engine = test_engine();
        let facts = Facts::<L6>::new(&engine);
        assert!(facts.get::<factory_kernel::KnowledgeTags>(&()).await.unwrap().tags.contains("control/cra/a"));
        std::fs::write(engine.factory_snapshot().root.join(".factory/knowledge/page.md"),
            "---\ntags: [control/cra/changed]\n---\n# Updated\n").unwrap();
        let tags = facts.get::<factory_kernel::KnowledgeTags>(&()).await.unwrap().tags;
        assert!(tags.contains("control/cra/changed"));
        assert!(!tags.contains("control/cra/a"));
    }

    #[tokio::test]
    async fn task_fact_port_preserves_id_priority_ambiguity_and_exact_scope() {
        let engine = test_engine();
        let mut ids = Vec::new();
        for scope in ["engineering", "engineering", "sibling"] {
            let task = task_from_new(NewTask { title: "shared".into(), ..Default::default() },
                scope.into(), "shell".into(), "quiet".into());
            ids.push(engine.l4.store.create(&task).await.unwrap().id);
        }
        let facts = Facts::<L6>::new(&engine).get::<TaskFact>(&NamedQuery {
            scope: "engineering".into(),
            names: ["shared".into(), ids[0].clone(), "absent".into()].into_iter().collect(),
        }).await.unwrap();
        assert_eq!(facts["shared"].len(), 2);
        assert!(facts["shared"].iter().all(|t| t.runs.is_empty() && t.id != ids[2]));
        assert_eq!(facts[&ids[0]].len(), 1);
        assert_eq!(facts[&ids[0]][0].id, ids[0]);
        assert!(facts["absent"].is_empty());
        assert!(Facts::<L6>::new(&engine).get::<TaskFact>(&NamedQuery {
            scope: "missing".into(), names: ["shared".into()].into_iter().collect(),
        }).await.is_err());
    }

    #[tokio::test]
    async fn task_inventory_port_preserves_order_scopes_and_live_metadata() {
        use factory_core::task::{TaskFilter, TaskPatch, TaskStatus};
        let engine = test_engine();
        let mut ids = Vec::new();
        for (i, scope) in ["engineering", "demo-app", "sibling", "engineering"].iter().enumerate() {
            let mut task = task_from_new(NewTask {
                title: "same title".into(),
                instructions: "must not leak into the inventory fact".into(),
                labels: BTreeMap::from([("policy".into(), "cra/b".into())]),
                ..Default::default()
            }, scope.to_string(), "shell".into(), "quiet".into());
            task.created_at = Utc::now() + chrono::Duration::seconds(i as i64);
            ids.push(engine.l4.store.create(&task).await.unwrap().id);
        }
        let facts = Facts::<L6>::new(&engine);
        let all = facts.get::<TaskInventoryFact>(&TaskInventoryQuery::All).await.unwrap();
        let stored = engine.l4.store.list(&TaskFilter::default()).await.unwrap();
        assert_eq!(all.iter().map(|t| &t.id).collect::<Vec<_>>(), stored.iter().map(|t| &t.id).collect::<Vec<_>>());
        assert!(all.iter().all(|t| t.open && t.labels["policy"] == "cra/b"));
        let json = serde_json::to_value(&all).unwrap();
        for row in json.as_array().unwrap() {
            assert!(row.get("instructions").is_none() && row.get("runs").is_none());
        }

        let exact = facts.get::<TaskInventoryFact>(&TaskInventoryQuery::Exact("engineering".into())).await.unwrap();
        assert_eq!(exact.iter().map(|t| &t.id).collect::<Vec<_>>(), vec![&ids[3], &ids[0]]);
        assert_eq!(engine.open_policy_task(&"cra/b".parse().unwrap(), "engineering").await.unwrap().unwrap().id, ids[3]);
        // Exact never adds children; Members never guesses ancestry from names.
        let members = facts.get::<TaskInventoryFact>(&TaskInventoryQuery::Members(
            ["engineering".into(), "demo-app".into()].into_iter().collect()
        )).await.unwrap();
        assert_eq!(members.iter().map(|t| &t.id).collect::<Vec<_>>(), vec![&ids[3], &ids[1], &ids[0]]);
        assert!(facts.get::<TaskInventoryFact>(&TaskInventoryQuery::Members(BTreeSet::new())).await.unwrap().is_empty());
        assert!(facts.get::<TaskInventoryFact>(&TaskInventoryQuery::Exact("missing".into())).await.is_err());
        assert!(facts.get::<TaskInventoryFact>(&TaskInventoryQuery::Members(["missing".into()].into_iter().collect())).await.is_err());

        engine.l4.store.update(&ids[3], &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).await.unwrap();
        assert_eq!(engine.open_policy_task(&"cra/b".parse().unwrap(), "engineering").await.unwrap().unwrap().id, ids[0]);
        engine.l4.store.update(&ids[0], &TaskPatch {
            status: Some(TaskStatus::Blocked),
            labels: Some(BTreeMap::from([("goal".into(), "ship/kr1".into())])),
            ..Default::default()
        }).await.unwrap();
        let after = facts.get::<TaskInventoryFact>(&TaskInventoryQuery::Exact("engineering".into())).await.unwrap();
        assert!(!after[0].open);
        assert!(after[1].open && after[1].labels["goal"] == "ship/kr1");
        assert!(engine.open_policy_task(&"cra/b".parse().unwrap(), "engineering").await.unwrap().is_none());
        // L5 names its real identity on the adjacent upward read, not L6.
        assert_eq!(Facts::<factory_kernel::L5>::new(&engine).get::<TaskInventoryFact>(
            &TaskInventoryQuery::Exact("engineering".into())
        ).await.unwrap(), after);
    }

    #[tokio::test]
    async fn task_inventory_open_flag_follows_all_authoritative_task_statuses() {
        use factory_core::task::TaskStatus;
        let engine = test_engine();
        for status in [TaskStatus::Intake, TaskStatus::Pending, TaskStatus::Dispatching,
            TaskStatus::Running, TaskStatus::Blocked, TaskStatus::Verifying,
            TaskStatus::Failed, TaskStatus::Done, TaskStatus::Cancelled] {
            let mut task = task_from_new(NewTask { title: status.as_str().into(), ..Default::default() },
                "engineering".into(), "shell".into(), "quiet".into());
            task.status = status;
            engine.l4.store.create(&task).await.unwrap();
        }
        let rows = Facts::<L6>::new(&engine).get::<TaskInventoryFact>(
            &TaskInventoryQuery::Exact("engineering".into())
        ).await.unwrap();
        assert_eq!(rows.len(), 9);
        for row in rows {
            assert_eq!(row.open, !matches!(row.title.as_str(), "done" | "cancelled"), "{}", row.title);
        }
    }

    /// A bare-bones engine for the F8 mutation test below (`#193`, phase 1):
    /// no policy catalogue at all -- `infrastructure()` and `daemon_facts()`
    /// need none -- just an interfaces list the caller sets directly.
    fn engine_with_interfaces(interfaces: Vec<InterfaceConfig>) -> Arc<Engine> {
        let root = std::env::temp_dir().join(format!("factory-policies-f8-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            daemon: DaemonConfig { interfaces, ..DaemonConfig::default() },
            ..Default::default()
        };
        let factory = Factory { root, config };
        let registry = Registry::with_builtins();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        Arc::new(Engine::new(factory, registry, store, PathBuf::from("factory"), Vec::new()))
    }

    fn http_interface(bind: Option<&str>) -> InterfaceConfig {
        let mut settings = BTreeMap::new();
        if let Some(bind) = bind {
            settings.insert("bind".to_string(), serde_yaml_ng::Value::String(bind.to_string()));
        }
        InterfaceConfig { kind: "http".into(), settings }
    }

    #[tokio::test]
    async fn roles_is_satisfied_with_no_agent_and_open_once_a_synthesised_foreman_holds_the_forbidden_grant() {
        let engine = l123_test_engine();
        let report = engine.policy_report(None).await.unwrap();

        let root = by_id(&report.rows.iter().find(|r| r.scope == "root").unwrap().statuses);
        assert_eq!(root["g"].status.kind(), StatusKind::Satisfied, "{:?}", root["g"].status);
        assert!(root["g"].status.reasons().iter().any(|r| r.contains("no agent declared")), "{:?}", root["g"].status);

        let team = by_id(&report.rows.iter().find(|r| r.scope == "team").unwrap().statuses);
        assert_eq!(team["g"].status.kind(), StatusKind::Open, "{:?}", team["g"].status);
        assert!(
            team["g"].status.reasons().iter().any(|r| r.contains("foreman") && r.contains("policy.attest")),
            "the synthesised foreman, not the declared worker, is what holds it: {:?}",
            team["g"].status
        );
    }

    #[tokio::test]
    async fn sandbox_is_open_at_a_scope_whose_only_gap_is_its_synthesised_foreman() {
        let engine = l123_test_engine();
        let report = engine.policy_report(None).await.unwrap();

        let root = by_id(&report.rows.iter().find(|r| r.scope == "root").unwrap().statuses);
        assert_eq!(root["h"].status.kind(), StatusKind::Satisfied, "{:?}", root["h"].status);

        let team = by_id(&report.rows.iter().find(|r| r.scope == "team").unwrap().statuses);
        assert_eq!(team["h"].status.kind(), StatusKind::Open, "{:?}", team["h"].status);
        assert!(
            team["h"].status.reasons().iter().any(|r| r.contains("foreman")),
            "worker declares docker; only the synthesised foreman is missing one: {:?}",
            team["h"].status
        );
    }

    #[tokio::test]
    async fn secrets_reads_each_scopes_own_env_never_a_sibling_scopes() {
        let engine = l123_test_engine();
        let report = engine.policy_report(None).await.unwrap();

        let root = by_id(&report.rows.iter().find(|r| r.scope == "root").unwrap().statuses);
        assert_eq!(root["i"].status.kind(), StatusKind::Open, "{:?}", root["i"].status);
        assert!(root["i"].status.reasons().iter().any(|r| r.contains("scope_env")), "{:?}", root["i"].status);

        let team = by_id(&report.rows.iter().find(|r| r.scope == "team").unwrap().statuses);
        assert_eq!(team["i"].status.kind(), StatusKind::Satisfied, "team has no .env of its own: {:?}", team["i"].status);
    }

    #[tokio::test]
    async fn daemon_reads_the_same_fact_for_every_scope() {
        let engine = l123_test_engine();
        let report = engine.policy_report(None).await.unwrap();

        for scope in ["root", "team"] {
            let statuses = by_id(&report.rows.iter().find(|r| r.scope == scope).unwrap().statuses);
            assert_eq!(
                statuses["j"].status.kind(),
                StatusKind::Satisfied,
                "power_assertion defaults to true: {:?} ({scope})",
                statuses["j"].status
            );
        }
    }

    #[tokio::test]
    async fn daemon_facts_reads_the_default_http_bind_as_loopback_only() {
        let engine = l123_test_engine();
        let facts = Facts::<L6>::new(&engine).get::<DaemonConfigFact>(&()).await.unwrap();
        assert!(facts.foreman_enabled);
        assert_eq!(facts.http_loopback_only, Some(true), "the default bind, 127.0.0.1:8787, is loopback");
        assert!(facts.power_assertion);
    }

    /// `#193`, phase 1, F8's mutation test: `daemon_facts`'s
    /// `http_loopback_only` must equal "all HTTP binds in
    /// `infrastructure().interfaces` are loopback" over four configs -- no
    /// `http` interface at all, an explicit loopback bind, a wide-open
    /// `0.0.0.0` bind, and a bare hostname that cannot be parsed as a socket
    /// address. Checking against both an oracle computed straight from
    /// `infrastructure()`'s own output *and* a hardcoded expectation catches
    /// either side silently going back to deriving the bind on its own --
    /// two derivations that drifted the same wrong way would still agree
    /// with each other, but not with the hardcoded value.
    #[tokio::test]
    async fn http_loopback_only_matches_infrastructures_own_interfaces_over_four_configs() {
        async fn check(interfaces: Vec<InterfaceConfig>, want: Option<bool>) {
            let engine = engine_with_interfaces(interfaces);

            let Payload::Infrastructure { daemon, .. } = engine.infrastructure().await else {
                panic!("not an infrastructure payload");
            };
            let oracle: Option<bool> = {
                let http_binds: Vec<&str> =
                    daemon.interfaces.iter().filter(|i| i.kind == "http").filter_map(|i| i.bind.as_deref()).collect();
                if http_binds.is_empty() {
                    Some(true)
                } else {
                    http_binds
                        .iter()
                        .map(|bind| bind.parse::<std::net::SocketAddr>().map(|addr| addr.ip().is_loopback()))
                        .collect::<std::result::Result<Vec<bool>, _>>()
                        .ok()
                        .map(|loopback| loopback.iter().all(|l| *l))
                }
            };
            assert_eq!(oracle, want, "the oracle itself must match the fixed expectation for this config");
            assert_eq!(
                Facts::<L6>::new(&engine).get::<DaemonConfigFact>(&()).await.unwrap().http_loopback_only,
                oracle,
                "policy's http_loopback_only must equal infrastructure()'s own interfaces"
            );
        }

        check(vec![], Some(true)).await;
        check(vec![http_interface(Some("127.0.0.1:9000"))], Some(true)).await;
        check(vec![http_interface(Some("0.0.0.0:8787"))], Some(false)).await;
        check(vec![http_interface(Some("example.internal:8787"))], None).await;
    }

    /// `#154`: `dataset_level_facts` never gathers the backup fact when no
    /// scope's applicable controls name a `backup_*` fact -- `house.yaml`'s
    /// `j` names only `power_assertion`. The positive side (a catalogue that
    /// does name one gathers it, and correctly) is `backup::tests`'
    /// `backup_and_verify_satisfy_a_backup_verified_control_and_leave_backup_offsite_open`,
    /// which would see `art-32-restore` stuck at "not resolved" rather than
    /// `Satisfied` if the gather were ever skipped there.
    #[tokio::test]
    async fn dataset_level_facts_never_gathers_the_backup_fact_when_no_check_names_one() {
        let engine = l123_test_engine();
        let snapshot = engine.factory_snapshot();
        let (policies, _tags) = engine.load_policies_and_tags().await.unwrap();
        let applied = policies.applied("root");
        assert!(!needs_backup_facts(&applied), "house.yaml names no backup_* fact");

        let root_scope = snapshot.config.scopes.iter().find(|s| s.name == "root").unwrap();
        let per_scope_applied = vec![(root_scope, applied)];
        let (_, _, _, backup_fact, _) = engine.dataset_level_facts(&per_scope_applied).await.unwrap();
        assert!(backup_fact.is_none(), "no check here names a backup_* fact, so it must never be gathered");
    }

    // -- policy_remediate / policy_export (#83) ------------------------------

    #[tokio::test]
    async fn policy_remediate_creates_a_labeled_task_from_the_controls_own_reasons() {
        let engine = test_engine();
        let task = engine
            .policy_remediate("cra/b".parse().unwrap(), "engineering".to_string(), None)
            .await
            .unwrap();
        assert_eq!(task.scope, "engineering");
        assert_eq!(task.labels.get("policy").map(String::as_str), Some("cra/b"));
        assert_eq!(task.title, "Close cra/b: Control B");
        assert!(task.instructions.contains("Missing evidence:"), "{}", task.instructions);
        assert!(task.instructions.contains("attestation: none recorded"), "{}", task.instructions);
        assert!(
            task.instructions.contains("Any one of these checks passing closes cra/b:"),
            "{}",
            task.instructions
        );
    }

    #[tokio::test]
    async fn policy_remediate_honours_an_explicit_agent() {
        // `test_engine`'s scopes declare no agents of their own, so the one
        // name guaranteed to resolve (`resolve_agent`'s own adapter
        // fallback) is a builtin adapter's -- `shell`, the same one the
        // rest of this file's tasks use.
        let engine = test_engine();
        let task = engine
            .policy_remediate("cra/b".parse().unwrap(), "engineering".to_string(), Some("shell".to_string()))
            .await
            .unwrap();
        assert_eq!(task.agent, "shell");
    }

    #[tokio::test]
    async fn policy_remediate_refuses_a_second_call_naming_the_open_task_and_creates_no_duplicate() {
        let engine = test_engine();
        let first = engine
            .policy_remediate("cra/b".parse().unwrap(), "engineering".to_string(), None)
            .await
            .unwrap();

        let err = engine
            .policy_remediate("cra/b".parse().unwrap(), "engineering".to_string(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains(&first.id), "{err}");
        assert!(err.to_string().contains("already open"), "{err}");

        let tasks = engine
            .l4.store
            .list(&factory_core::task::TaskFilter {
                scope: Some("engineering".to_string()),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            tasks
                .iter()
                .filter(|t| t.labels.get("policy").map(String::as_str) == Some("cra/b"))
                .count(),
            1,
            "the refusal must never create a second task"
        );
    }

    /// `#122`: a failed remediation task is blocked, not closed, so it is
    /// still the open one and no duplicate is made.
    #[tokio::test]
    async fn policy_remediate_treats_a_failed_remediation_task_as_still_open() {
        let engine = test_engine();
        let first = engine
            .policy_remediate("cra/b".parse().unwrap(), "engineering".to_string(), None)
            .await
            .unwrap();
        engine.fail_task_for_test(&first.id, factory_core::run::FailKind::SessionGone).await;

        let err = engine
            .policy_remediate("cra/b".parse().unwrap(), "engineering".to_string(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already open") && err.to_string().contains(&first.id), "{err}");
    }

    #[tokio::test]
    async fn the_report_and_the_control_detail_name_the_open_remediation_task_until_it_ends() {
        // #98: after a reload the tab reads this, not a task list, to offer
        // "Task open" instead of "Create task".
        let engine = test_engine();
        let control: ControlRef = "cra/b".parse().unwrap();

        let before = engine.policy_report(None).await.unwrap();
        assert!(before.rows.iter().all(|r| r.open_tasks.is_empty()), "nothing open yet");
        assert_eq!(engine.policy_control(control.clone(), "engineering").await.unwrap().open_task, None);

        let task = engine.policy_remediate(control.clone(), "engineering".to_string(), None).await.unwrap();

        let report = engine.policy_report(None).await.unwrap();
        let row = |scope: &str| report.rows.iter().find(|r| r.scope == scope).unwrap().open_tasks.clone();
        assert_eq!(row("engineering").get("cra/b"), Some(&task.id));
        assert_eq!(row("engineering").len(), 1, "only the control the task is labelled for");
        // Scoped to exactly the task's own scope, like the refusal: an
        // ancestor or a descendant still has its own gap to close.
        assert!(row("company").is_empty(), "{:?}", row("company"));
        assert!(row("demo-app").is_empty(), "{:?}", row("demo-app"));
        assert!(row("sibling").is_empty(), "{:?}", row("sibling"));

        let narrowed = engine.policy_report(Some("engineering")).await.unwrap();
        assert_eq!(
            narrowed.rows.iter().find(|r| r.scope == "engineering").unwrap().open_tasks.get("cra/b"),
            Some(&task.id),
            "a scope query carries it too"
        );
        assert_eq!(
            engine.policy_control(control.clone(), "engineering").await.unwrap().open_task,
            Some(task.id.clone())
        );
        assert_eq!(engine.policy_control(control.clone(), "company").await.unwrap().open_task, None);

        // Once the task is terminal it is no longer open: the tab offers
        // "Create task" again, and the daemon lets it.
        engine
            .l4.store
            .update(
                &task.id,
                &factory_core::task::TaskPatch {
                    status: Some(factory_core::task::TaskStatus::Done),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let after = engine.policy_report(None).await.unwrap();
        assert!(after.rows.iter().all(|r| r.open_tasks.is_empty()), "a done task is not open");
        assert_eq!(engine.policy_control(control.clone(), "engineering").await.unwrap().open_task, None);
        engine.policy_remediate(control, "engineering".to_string(), None).await.unwrap();
    }

    #[tokio::test]
    async fn the_report_leaves_open_tasks_out_of_the_wire_when_there_are_none() {
        let engine = test_engine();
        let report = engine.policy_report(None).await.unwrap();
        let json = serde_json::to_value(&report).unwrap();
        assert!(json["rows"][0].get("open_tasks").is_none(), "{json}");
    }

    #[tokio::test]
    async fn policy_remediate_refuses_for_satisfied_attested_and_not_applicable_controls() {
        let engine = test_engine();
        let owner = Caller::Owner;

        let err = engine
            .policy_remediate("cra/a".parse().unwrap(), "engineering".to_string(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already satisfied"), "{err}");

        engine
            .policy_attest(
                &owner,
                "cra/b".parse().unwrap(),
                "demo-app".to_string(),
                "https://example.com".to_string(),
                None,
                Utc::now() + chrono::Duration::days(30),
                None,
                None,
            )
            .await
            .unwrap();
        let err = engine
            .policy_remediate("cra/b".parse().unwrap(), "demo-app".to_string(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already attested"), "{err}");

        let err = engine
            .policy_remediate("cra/c".parse().unwrap(), "demo-app".to_string(), None)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not applicable"), "{err}");
    }

    #[tokio::test]
    async fn policy_export_carries_each_owning_scopes_own_attestation_history_and_never_an_ancestors(
    ) {
        let engine = test_engine();
        let owner = Caller::Owner;
        for (scope, evidence) in [
            ("company", "https://example.com/company"),
            ("engineering", "https://example.com/engineering"),
        ] {
            engine
                .policy_attest(
                    &owner,
                    "cra/b".parse().unwrap(),
                    scope.to_string(),
                    evidence.to_string(),
                    None,
                    Utc::now() + chrono::Duration::days(30),
                    None,
                    None,
                )
                .await
                .unwrap();
        }

        let export = engine.policy_export(Some("engineering")).await.unwrap();
        assert_eq!(export.scope.as_deref(), Some("engineering"));
        let engineering_atts = export.attestations.get("engineering").expect("engineering has an entry");
        assert!(
            engineering_atts.iter().all(|a| a.scope == "engineering")
                && engineering_atts.len() == 1,
            "only the owning scope's own history (#390): {engineering_atts:?}"
        );
        assert!(
            export.attestations.get("demo-app").unwrap().is_empty(),
            "nothing is inherited down the tree"
        );

        let (filename, body) = engine.policy_export_render(Some("engineering"), "md").await.unwrap();
        assert!(filename.starts_with("policy-engineering-"), "{filename}");
        assert!(body.contains("cra/b"), "{body}");
        assert!(body.contains("https://example.com/engineering"), "{body}");
        assert!(!body.contains("https://example.com/company"), "{body}");

        let (_, json) = engine.policy_export_render(Some("engineering"), "json").await.unwrap();
        assert!(json.contains("\"instance\""), "{json}");

        let err = engine.policy_export_render(Some("engineering"), "yaml").await.unwrap_err();
        assert!(err.to_string().contains("unknown export format"), "{err}");
    }

    // ------------------------------------------------ the reporting clock

    /// Writes one dependency document straight to disk in the exact layout
    /// `dependencies::write_attachment` itself produces -- there is no
    /// active run to attach through in these tests, and the daemon's write
    /// path (`Engine::attach_dependency`) needs one.
    fn write_dep_doc(
        root: &std::path::Path,
        scope: &str,
        run_id: &str,
        kind: factory_core::dependencies::AttachmentKind,
        bytes: &[u8],
        attached_at: chrono::DateTime<Utc>,
        id: &str,
    ) {
        let dir = root.join(".factory/dependencies").join(scope).join(run_id);
        std::fs::create_dir_all(&dir).unwrap();
        let filename = format!("{id}.cdx.json");
        std::fs::write(dir.join(&filename), bytes).unwrap();
        let attachment = factory_core::dependencies::Attachment {
            id: id.to_string(),
            kind,
            scope: scope.to_string(),
            run_id: run_id.to_string(),
            task_id: "t1".to_string(),
            attempt: 1,
            attached_at,
            filename,
            spec_version: "1.6".to_string(),
            states: match kind {
                factory_core::dependencies::AttachmentKind::Sbom => {
                    vec![factory_core::dependencies::LifecycleState::Built]
                }
                factory_core::dependencies::AttachmentKind::Vulnerabilities => Vec::new(),
            },
        };
        std::fs::write(
            dir.join(format!("{id}.meta.json")),
            serde_json::to_vec_pretty(&attachment).unwrap(),
        )
        .unwrap();
    }

    /// A single-scope (`demo`) instance whose only control is `cra/art-14`,
    /// backed by a real `PolicyStore` file at `db` -- so a second `Engine`
    /// built over the same `root`/`db` is what a restart looks like, the
    /// same pattern `intake.rs`'s own restart test uses.
    fn clock_engine(root: &std::path::Path, db: &std::path::Path) -> Arc<Engine> {
        // The tests author the CRA policy at the root's own directory; the
        // root is no scope here, so `demo` owns a copy of it (#390).
        if let Ok(read) = std::fs::read_dir(root.join(".factory/policies")) {
            for entry in read.flatten().filter(|e| e.path().is_file()) {
                let framework = entry
                    .path()
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                write_policy(
                    root,
                    "demo",
                    &framework,
                    &std::fs::read_to_string(entry.path()).unwrap(),
                );
            }
        }
        let config = Config {
            instance: Instance { id: "test".into(), name: "test".into() },
            scopes: vec![scope_at("demo-id", "demo", "demo", "")],
            ..Default::default()
        };
        let factory = Factory { root: root.to_path_buf(), config };
        let registry = Registry::with_builtins();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        let policies = PolicyStore::open(db).unwrap();
        Arc::new(Engine::new(factory, registry, store, PathBuf::from("factory"), Vec::new()).with_policy_store(policies))
    }

    #[tokio::test]
    async fn policy_attest_with_clock_refuses_the_wrong_control_an_unknown_item_and_an_excluded_one() {
        let root = std::env::temp_dir().join(format!("factory-policies-clock-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(
            root.join(".factory/policies/cra.yaml"),
            "framework: cra\ntitle: Cyber Resilience Act\nkind: regulation\ncontrols:\n  - id: art-14\n    title: Reporting\n    evidence:\n      - check: attestation\n",
        )
        .unwrap();

        let now = Utc::now();
        let sbom = br#"{"bomFormat":"CycloneDX","specVersion":"1.6","metadata":{"lifecycles":[{"phase":"build"}]},"components":[{"type":"library","name":"demo-lib","version":"1.2.3","bom-ref":"pkg:cargo/demo-lib@1.2.3"}]}"#;
        let sighting = br#"{"bomFormat":"CycloneDX","specVersion":"1.6","vulnerabilities":[{"id":"CVE-2026-8888","affects":[{"ref":"pkg:cargo/demo-lib@1.2.3"}],"properties":[{"name":"factory:kev","value":"true"}]}]}"#;
        let excluded = br#"{"bomFormat":"CycloneDX","specVersion":"1.6","vulnerabilities":[{"id":"CVE-2026-8888","affects":[{"ref":"pkg:cargo/demo-lib@1.2.3"}],"properties":[{"name":"factory:kev","value":"true"}],"analysis":{"state":"not_affected"}}]}"#;
        write_dep_doc(&root, "demo", "r1", AttachmentKind::Sbom, sbom, now - chrono::Duration::hours(2), "s1");
        write_dep_doc(&root, "demo", "r1", AttachmentKind::Vulnerabilities, sighting, now - chrono::Duration::hours(2), "v1");
        write_dep_doc(&root, "demo", "r2", AttachmentKind::Sbom, sbom, now - chrono::Duration::minutes(5), "s2");
        write_dep_doc(&root, "demo", "r2", AttachmentKind::Vulnerabilities, excluded, now - chrono::Duration::minutes(5), "v2");

        let db = root.join("policies.sqlite");
        let engine = clock_engine(&root, &db);
        let owner = Caller::Owner;
        let item = reporting_clock::ClockItemRef::Finding { scope: "demo".into(), vulnerability: "CVE-2026-8888".into() };
        let mark = |item: reporting_clock::ClockItemRef| ClockMark { item, deadline: reporting_clock::ClockDeadlineKind::EarlyWarning };

        let err = engine
            .policy_attest(
                &owner,
                "cra/other".parse().unwrap(),
                "demo".to_string(),
                "https://example.com/notice".to_string(),
                None,
                now + chrono::Duration::weeks(520),
                Some(mark(item.clone())),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("cra/art-14"), "{err}");

        let unknown = reporting_clock::ClockItemRef::Finding { scope: "demo".into(), vulnerability: "CVE-0000-0000".into() };
        let err = engine
            .policy_attest(
                &owner,
                "cra/art-14".parse().unwrap(),
                "demo".to_string(),
                "https://example.com/notice".to_string(),
                None,
                now + chrono::Duration::weeks(520),
                Some(mark(unknown)),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not a reporting-clock item"), "{err}");

        // CVE-2026-8888's newest built document reports it `not_affected` --
        // excluded, so there is nothing left to attest.
        let err = engine
            .policy_attest(
                &owner,
                "cra/art-14".parse().unwrap(),
                "demo".to_string(),
                "https://example.com/notice".to_string(),
                None,
                now + chrono::Duration::weeks(520),
                Some(mark(item)),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("excluded"), "{err}");
    }

    #[tokio::test]
    async fn a_valid_clock_submission_flips_the_deadline_to_met_refuses_a_duplicate_and_survives_a_restart() {
        let root = std::env::temp_dir().join(format!("factory-policies-clock-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(
            root.join(".factory/policies/cra.yaml"),
            "framework: cra\ntitle: Cyber Resilience Act\nkind: regulation\ncontrols:\n  - id: art-14\n    title: Reporting\n    evidence:\n      - check: attestation\n",
        )
        .unwrap();

        let now = Utc::now();
        let sbom = br#"{"bomFormat":"CycloneDX","specVersion":"1.6","metadata":{"lifecycles":[{"phase":"build"}]},"components":[{"type":"library","name":"demo-lib","version":"1.2.3","bom-ref":"pkg:cargo/demo-lib@1.2.3"}]}"#;
        let vulns = br#"{"bomFormat":"CycloneDX","specVersion":"1.6","vulnerabilities":[{"id":"CVE-2026-9999","affects":[{"ref":"pkg:cargo/demo-lib@1.2.3"}],"properties":[{"name":"factory:kev","value":"true"}]}]}"#;
        write_dep_doc(&root, "demo", "r1", AttachmentKind::Sbom, sbom, now - chrono::Duration::hours(1), "s1");
        write_dep_doc(&root, "demo", "r1", AttachmentKind::Vulnerabilities, vulns, now - chrono::Duration::hours(1), "v1");

        let db = root.join("policies.sqlite");
        let engine = clock_engine(&root, &db);
        let owner = Caller::Owner;
        let item = reporting_clock::ClockItemRef::Finding { scope: "demo".into(), vulnerability: "CVE-2026-9999".into() };

        let attestation = engine
            .policy_attest(
                &owner,
                "cra/art-14".parse().unwrap(),
                "demo".to_string(),
                "https://example.com/notice".to_string(),
                None,
                now + chrono::Duration::weeks(520),
                Some(ClockMark { item: item.clone(), deadline: reporting_clock::ClockDeadlineKind::EarlyWarning }),
                None,
            )
            .await
            .unwrap();
        assert_eq!(attestation.clock.as_ref().unwrap().item, item);

        let clock = engine.policy_clock(Some("demo")).await.unwrap();
        let found = clock.items.iter().find(|i| i.item == item).unwrap();
        assert_eq!(found.deadlines[0].state, ClockDeadlineState::Met);

        // A second submission against the same (item, deadline) is refused
        // while the first one is still live.
        let err = engine
            .policy_attest(
                &owner,
                "cra/art-14".parse().unwrap(),
                "demo".to_string(),
                "https://example.com/again".to_string(),
                None,
                now + chrono::Duration::weeks(520),
                Some(ClockMark { item: item.clone(), deadline: reporting_clock::ClockDeadlineKind::EarlyWarning }),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already has a live submission"), "{err}");

        // A fresh `Engine` over the same `root` and the same `PolicyStore`
        // file -- what a restart looks like -- still reads `met`.
        let restarted = clock_engine(&root, &db);
        let clock = restarted.policy_clock(Some("demo")).await.unwrap();
        let found = clock.items.iter().find(|i| i.item == item).unwrap();
        assert_eq!(found.deadlines[0].state, ClockDeadlineState::Met);
    }

    #[tokio::test]
    async fn corrective_measure_requires_valid_evidence_and_survives_restart_with_final_report() {
        use reporting_clock::{ClockDeadlineKind, ClockItemRef, CorrectiveMeasureMark};
        let root = std::env::temp_dir().join(format!("factory-clock-measure-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(root.join(".factory/policies/cra.yaml"),
            "framework: cra\ntitle: CRA\nkind: regulation\ncontrols:\n  - id: art-14\n    title: Reporting\n    evidence:\n      - check: attestation\n").unwrap();
        let now = Utc::now();
        let sbom = br#"{"bomFormat":"CycloneDX","specVersion":"1.6","metadata":{"lifecycles":[{"phase":"build"}]},"components":[{"type":"library","name":"demo-lib","version":"1.2.3","bom-ref":"pkg:cargo/demo-lib@1.2.3"}]}"#;
        let vulns = br#"{"bomFormat":"CycloneDX","specVersion":"1.6","vulnerabilities":[{"id":"CVE-2026-9999","affects":[{"ref":"pkg:cargo/demo-lib@1.2.3"}],"properties":[{"name":"factory:kev","value":"true"}]}]}"#;
        write_dep_doc(&root, "demo", "r1", AttachmentKind::Sbom, sbom, now - chrono::Duration::days(10), "s1");
        write_dep_doc(&root, "demo", "r1", AttachmentKind::Vulnerabilities, vulns, now - chrono::Duration::days(10), "v1");
        let db = root.join("policies.sqlite");
        let engine = clock_engine(&root, &db);
        let owner = Caller::Owner;
        let item = ClockItemRef::Finding { scope: "demo".into(), vulnerability: "CVE-2026-9999".into() };
        let control = reporting_clock::art_14();
        let available = now - chrono::Duration::days(2);
        let mark = CorrectiveMeasureMark { item: item.clone(), available_at: available };
        let expiry = now + chrono::Duration::weeks(520);
        let final_mark = ClockMark { item: item.clone(), deadline: ClockDeadlineKind::FinalReport };
        let error = engine.policy_attest(&owner, control.clone(), "demo".into(), "notice".into(), None, expiry, Some(final_mark.clone()), None).await.unwrap_err();
        assert!(error.to_string().contains("before submitting the final report"), "{error}");
        for (bad, expected) in [
            (CorrectiveMeasureMark { available_at: now + chrono::Duration::days(1), ..mark.clone() }, "future"),
            (CorrectiveMeasureMark { item: ClockItemRef::Report { item: "unknown".into() }, ..mark.clone() }, "not a reporting-clock item"),
        ] {
            let error = engine.policy_attest(&owner, control.clone(), "demo".into(), "fix".into(), None, expiry, None, Some(bad)).await.unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
        let error = engine.policy_attest(&owner, control.clone(), "demo".into(), "".into(), None, expiry, None, Some(mark.clone())).await.unwrap_err();
        assert!(error.to_string().contains("evidence must not be empty"));
        let error = engine.policy_attest(&owner, control.clone(), "demo".into(), "fix".into(), None, expiry, Some(final_mark.clone()), Some(mark.clone())).await.unwrap_err();
        assert!(error.to_string().contains("not both"));
        let anchor = engine.policy_attest(&owner, control.clone(), "demo".into(), "https://example.com/fix".into(), None, expiry, None, Some(mark.clone())).await.unwrap();
        assert!(anchor.clock.is_none());
        let error = engine.policy_attest(&owner, control.clone(), "demo".into(), "fix".into(), None, expiry, None, Some(mark.clone())).await.unwrap_err();
        assert!(error.to_string().contains("already has a live corrective-measure"));
        let clock = engine.policy_clock(Some("demo")).await.unwrap();
        assert_eq!(clock.items[0].deadlines[2].due_at, available + chrono::Duration::days(14));
        let detail = engine.policy_control(control.clone(), "demo").await.unwrap();
        assert_eq!(detail.status.kind(), policy::StatusKind::Open, "measure is not whole-control compliance");
        let submission = engine.policy_attest(&owner, control.clone(), "demo".into(), "notice".into(), None, expiry, Some(final_mark), None).await.unwrap();
        let restarted = clock_engine(&root, &db);
        let clock = restarted.policy_clock(Some("demo")).await.unwrap();
        assert_eq!(clock.items[0].corrective_measure.as_ref().unwrap().attestation, anchor.id);
        assert_eq!(clock.items[0].deadlines[2].state, ClockDeadlineState::Met);
        assert_eq!(clock.items[0].deadlines[2].submission.as_ref().unwrap().attestation, submission.id);
        restarted.policy_withdraw(&owner, anchor.id, Some("incorrect evidence".into())).await.unwrap();
        let clock = restarted.policy_clock(Some("demo")).await.unwrap();
        assert_eq!(clock.items[0].deadlines.len(), 2);
        assert!(clock.items[0].corrective_measure.is_none());
        restarted.policy_attest(&owner, control, "demo".into(), "replacement evidence".into(), None, expiry, None, Some(mark)).await.unwrap();
        assert_eq!(restarted.policy_clock(Some("demo")).await.unwrap().items[0].deadlines[2].state, ClockDeadlineState::Met);
    }

    // -- attested (#158) ------------------------------------------------

    #[tokio::test]
    async fn needs_attested_facts_is_false_for_a_catalogue_with_no_attested_check() {
        let engine = test_engine();
        let (policies, _tags) = engine.load_policies_and_tags().await.unwrap();
        let applied = policies.applied("company");
        assert!(
            !needs_attested_facts(&applied),
            "cra.yaml here names no attested check"
        );
    }

    /// A single scope, one control with an `attested` check (`category:
    /// feature`, `step: tests`, `max_age: 7d`) -- everything else this
    /// module's evidence gathering could name is left out, so the only
    /// thing that can move the control off `open` is the run this test
    /// builds directly through the store.
    fn attested_test_engine() -> Arc<Engine> {
        let root = std::env::temp_dir().join(format!(
            "factory-policies-attested-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(
            root.join(".factory/policies/house.yaml"),
            "framework: house\n\
             title: House rules\n\
             kind: best-practice\n\
             controls:\n\
             \x20\x20- id: tested\n\x20\x20\x20\x20title: Feature work passes tests\n\x20\x20\x20\x20evidence:\n\
             \x20\x20\x20\x20\x20\x20- check: attested\n\x20\x20\x20\x20\x20\x20\x20\x20category: feature\n\x20\x20\x20\x20\x20\x20\x20\x20step: tests\n\x20\x20\x20\x20\x20\x20\x20\x20max_age: 7d\n",
        )
        .unwrap();

        let config = Config {
            instance: Instance {
                id: "test".into(),
                name: "test".into(),
            },
            scopes: vec![scope_at("demo-id", "demo", ".", "")],
            ..Default::default()
        };
        let factory = Factory { root, config };
        let registry = Registry::with_builtins();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        Arc::new(Engine::new(
            factory,
            registry,
            store,
            PathBuf::from("factory"),
            Vec::new(),
        ))
    }

    /// A finished `feature`-category run in `scope`, held to one gate step
    /// (`tests`), attested by `GATE_ACTOR` with `verdict`, both dated
    /// `ended_at` -- built directly through the store and `PolicyStore`,
    /// bypassing dispatch and verification entirely: this module's own
    /// evidence gathering is what is under test, not the verifier.
    async fn attested_feature_run(
        engine: &Arc<Engine>,
        scope: &str,
        ended_at: DateTime<Utc>,
        verdict: AttestationVerdict,
    ) -> factory_core::run::Run {
        let new = NewTask {
            title: "add the thing".into(),
            instructions: "true".into(),
            scope: Some(scope.to_string()),
            agent: Some("shell".into()),
            runtime: Some("quiet".into()),
            worktree: Some(false),
            category: Some("feature".into()),
            ..Default::default()
        };
        let task = task_from_new(new, scope.to_string(), "shell".into(), "quiet".into());
        let task = engine.l4.store.create(&task).await.unwrap();
        let run = engine
            .l4.store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Manual,
                agent: "shell".into(),
                adapter: "shell".into(),
                runtime: "quiet".into(),
                token: "tok".into(),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        let required = vec![RequiredStep {
            step: "tests".into(),
            kind: StepKind::Gate,
            command: Some("true".into()),
            timeout_seconds: None,
            required_by: Vec::new(),
            node_id: None,
            actor: None,
            by: None,
        }];
        let run = engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Done),
                    ended_at: Some(ended_at),
                    required_steps: Some(required),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let attestation = StepAttestation {
            id: uuid::Uuid::new_v4().to_string(),
            run_id: run.id.clone(),
            task_id: task.id.clone(),
            scope: scope.to_string(),
            category: "feature".to_string(),
            step: "tests".to_string(),
            kind: StepKind::Gate,
            actor: GATE_ACTOR.to_string(),
            verdict,
            required_by: Vec::new(),
            command: Some("true".to_string()),
            exit_code: Some(if verdict == AttestationVerdict::Pass {
                0
            } else {
                1
            }),
            output: None,
            dir: "/tmp".to_string(),
            commit: None,
            dirty: None,
            node_id: None,
            at: ended_at,
            findings: None,
            round: 0,
            worktree_digest: None,
        };
        engine
            .l4.run_evidence
            .append_step_attestation(&attestation)
            .await
            .unwrap();
        run
    }

    #[tokio::test]
    async fn policy_report_and_policy_control_agree_on_an_attested_control_through_satisfied_stale_and_open(
    ) {
        let engine = attested_test_engine();
        let control = ControlRef::new("house", "tested");
        let now = Utc::now();

        // A run an hour old: well within the 7d `max_age` -- satisfied.
        let run = attested_feature_run(
            &engine,
            "demo",
            now - chrono::Duration::hours(1),
            AttestationVerdict::Pass,
        )
        .await;
        let report = engine.policy_report(Some("demo")).await.unwrap();
        assert_eq!(
            report.rows[0].statuses[0].status.kind(),
            StatusKind::Satisfied
        );
        let detail = engine
            .policy_control(control.clone(), "demo")
            .await
            .unwrap();
        assert_eq!(detail.status.kind(), StatusKind::Satisfied);

        // Moved back through a `RunPatch` to 10 days: outside 7d, inside
        // 2*7d -- stale, not open.
        engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch {
                    ended_at: Some(now - chrono::Duration::days(10)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let report = engine.policy_report(Some("demo")).await.unwrap();
        assert_eq!(report.rows[0].statuses[0].status.kind(), StatusKind::Stale);
        let detail = engine
            .policy_control(control.clone(), "demo")
            .await
            .unwrap();
        assert_eq!(detail.status.kind(), StatusKind::Stale);

        // Moved back further, past 2*7d -- open.
        engine
            .l4.store
            .update_run(
                &run.id,
                &RunPatch {
                    ended_at: Some(now - chrono::Duration::days(20)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let report = engine.policy_report(Some("demo")).await.unwrap();
        assert_eq!(report.rows[0].statuses[0].status.kind(), StatusKind::Open);
        let detail = engine.policy_control(control, "demo").await.unwrap();
        assert_eq!(detail.status.kind(), StatusKind::Open);
    }

    #[tokio::test]
    async fn policy_report_and_policy_control_agree_that_a_failed_gate_stays_open() {
        let engine = attested_test_engine();
        let control = ControlRef::new("house", "tested");
        let now = Utc::now();
        attested_feature_run(
            &engine,
            "demo",
            now - chrono::Duration::hours(1),
            AttestationVerdict::Fail,
        )
        .await;

        let report = engine.policy_report(Some("demo")).await.unwrap();
        assert_eq!(report.rows[0].statuses[0].status.kind(), StatusKind::Open);
        let detail = engine.policy_control(control, "demo").await.unwrap();
        assert_eq!(detail.status.kind(), StatusKind::Open);
    }

    // -- scope-owned policies and the subtree aggregate (#390) -------------

    /// `projects` (organizational: no policy, no agent) groups `irrlicht`,
    /// `factory` and `factory-other` -- the last a lookalike path beside
    /// `projects/factory`, never below it. Each project picks the CRA
    /// template's `sbom` control and binds it to its own task; `irrlicht`
    /// marks `hw` n/a and also owns an ISO 27001 policy whose `a-8-8` the
    /// CRA control `maps_to`.
    fn projects_engine() -> Arc<Engine> {
        let root =
            std::env::temp_dir().join(format!("factory-policies-390-{}", uuid::Uuid::new_v4()));
        let templates = factory_core::policy::templates_dir(&root);
        std::fs::create_dir_all(&templates).unwrap();
        std::fs::write(
            templates.join("cra.yaml"),
            "template: cra\ntitle: Cyber Resilience Act\nkind: regulation\ncontrols:\n\
             \x20 - {id: sbom, title: SBOM, maps_to: [iso27001/a-8-8], remediation: Export an SBOM}\n\
             \x20 - {id: hw, title: Hardware}\n",
        )
        .unwrap();
        std::fs::write(
            templates.join("iso27001.yaml"),
            "template: iso27001\ntitle: ISO/IEC 27001\nkind: standard\ncontrols:\n  - {id: a-8-8, title: Technical vulnerabilities}\n",
        )
        .unwrap();
        let cra = |task: &str, hw: &str| {
            format!(
                "framework: cra\ntemplate: cra\ncontrols:\n  - {{id: sbom, evidence: [{{check: task, task: {task}}}]}}\n{hw}"
            )
        };
        write_policy(
            &root,
            "projects/irrlicht",
            "cra",
            &cra(
                "irrlicht-sbom",
                "  - {id: hw, not_applicable: No hardware ships}\n",
            ),
        );
        write_policy(&root, "projects/factory", "cra", &cra("factory-sbom", ""));
        write_policy(
            &root,
            "projects/factory-other",
            "cra",
            &cra("factory-sbom", ""),
        );
        write_policy(
            &root,
            "projects/irrlicht",
            "iso27001",
            "framework: iso27001\ntemplate: iso27001\ncontrols: [{id: a-8-8, evidence: [{check: attestation}]}]\n",
        );
        let mut config = Config {
            instance: Instance {
                id: "test".into(),
                name: "test".into(),
            },
            ..Default::default()
        };
        config.scopes = vec![
            scope_at("company-id", "company", ".", ""),
            scope_at("projects-id", "projects", "projects", ""),
            scope_at("irrlicht-id", "irrlicht", "projects/irrlicht", ""),
            scope_at("factory-id", "factory", "projects/factory", ""),
            scope_at(
                "factory-other-id",
                "factory-other",
                "projects/factory-other",
                "",
            ),
        ];
        let factory = Factory { root, config };
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        Arc::new(Engine::new(
            factory,
            Registry::with_builtins(),
            store,
            PathBuf::from("factory"),
            Vec::new(),
        ))
    }

    /// A task titled `title` in `scope` whose only run finished `done` now.
    async fn done_task(engine: &Engine, scope: &str, title: &str) -> String {
        let task = engine
            .l4
            .store
            .create(&task_from_new(
                factory_core::task::NewTask {
                    title: title.to_string(),
                    ..Default::default()
                },
                scope.to_string(),
                "assistant".to_string(),
                "shell".to_string(),
            ))
            .await
            .unwrap();
        let run = engine
            .l4
            .store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Manual,
                agent: "assistant".to_string(),
                adapter: "shell".to_string(),
                runtime: "shell".to_string(),
                token: format!("token-{title}-{scope}"),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap();
        engine
            .l4
            .store
            .update_run(
                &run.id,
                &RunPatch {
                    status: Some(RunStatus::Done),
                    ended_at: Some(Utc::now()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        task.id
    }

    fn status_in(
        report: &factory_core::protocol::PolicyReport,
        scope: &str,
        control: &str,
    ) -> StatusKind {
        report
            .rows
            .iter()
            .find(|r| r.scope == scope)
            .unwrap_or_else(|| panic!("no row for {scope}: {:?}", report.rows))
            .statuses
            .iter()
            .find(|s| s.control.to_string() == control)
            .unwrap_or_else(|| panic!("no {control} at {scope}"))
            .status
            .kind()
    }

    #[tokio::test]
    async fn two_projects_bind_the_same_template_control_to_their_own_tasks_and_the_parent_aggregates(
    ) {
        let engine = projects_engine();
        let irrlicht_task = done_task(&engine, "irrlicht", "irrlicht-sbom").await;
        // `factory`'s task title, but in the wrong scope: never its evidence.
        done_task(&engine, "irrlicht", "factory-sbom").await;

        let report = engine.policy_report(Some("projects")).await.unwrap();
        assert_eq!(
            report
                .rows
                .iter()
                .map(|r| r.scope.as_str())
                .collect::<Vec<_>>(),
            ["irrlicht", "factory", "factory-other"],
            "an organizational scope with no policy shows its children's aggregate"
        );
        assert_eq!(
            status_in(&report, "irrlicht", "cra/sbom"),
            StatusKind::Satisfied
        );
        assert!(report.rows[0]
            .statuses
            .iter()
            .any(|s| s.refs.iter().any(|r| r.id == irrlicht_task)));
        assert_eq!(status_in(&report, "factory", "cra/sbom"), StatusKind::Open);
        let cra = report.rollup.iter().find(|r| r.framework == "cra").unwrap();
        assert_eq!(
            (
                cra.counts.satisfied,
                cra.counts.open,
                cra.counts.not_applicable
            ),
            (1, 2, 1)
        );
        assert!(
            !cra.compliant,
            "one child open: the parent is not compliant"
        );
        let applicability = report
            .applicability
            .iter()
            .find(|a| a.framework == "cra")
            .unwrap();
        assert_eq!(
            applicability.covers,
            ["irrlicht", "factory", "factory-other"]
        );
        assert_eq!(
            applicability.no_policy,
            ["projects"],
            "listed, never counted"
        );
        assert_eq!(
            report.rows[1]
                .not_selected
                .iter()
                .map(|c| c.control.to_string())
                .collect::<Vec<_>>(),
            ["cra/hw"]
        );

        // `compliance.cra` / `open_controls.cra` at `projects` are this same
        // aggregate rollup.
        let ids = [
            factory_core::metrics::MetricId::new("compliance.cra").unwrap(),
            factory_core::metrics::MetricId::new("open_controls.cra").unwrap(),
        ];
        let metrics = engine
            .metrics_for(&ids, Utc::now(), Some("projects"), None)
            .await
            .unwrap();
        let value = |id: &str| {
            metrics
                .values
                .iter()
                .find(|v| v.id.as_str() == id)
                .unwrap()
                .value
        };
        let counted = cra.counts.satisfied
            + cra.counts.attested
            + cra.counts.stale
            + cra.counts.open
            + cra.counts.not_applicable;
        assert_eq!(
            value("open_controls.cra"),
            Some((cra.counts.open + cra.counts.stale) as f64)
        );
        assert_eq!(
            value("compliance.cra"),
            Some(
                (cra.counts.satisfied + cra.counts.attested + cra.counts.not_applicable) as f64
                    / counted as f64
            )
        );

        // `projects/factory` never aggregates the lookalike beside it.
        let factory = engine
            .policy_report(Some("projects/factory"))
            .await
            .unwrap();
        assert_eq!(
            factory
                .rows
                .iter()
                .map(|r| r.scope.as_str())
                .collect::<Vec<_>>(),
            ["factory"]
        );

        // `irrlicht` alone is compliant; its own metric agrees with its board.
        let irrlicht = engine.policy_report(Some("irrlicht")).await.unwrap();
        assert!(
            irrlicht
                .rollup
                .iter()
                .find(|r| r.framework == "cra")
                .unwrap()
                .compliant
        );

        // The guide names a scope's own frameworks, never a descendant's.
        assert_eq!(engine.policy_frameworks("irrlicht"), ["cra", "iso27001"]);
        assert!(engine.policy_frameworks("projects").is_empty());
    }

    #[tokio::test]
    async fn maps_to_evidence_counts_within_its_scope_and_never_across_scopes() {
        let engine = projects_engine();
        let owner = Caller::Owner;
        let expiry = Utc::now() + chrono::Duration::days(30);
        engine
            .policy_attest(
                &owner,
                "iso27001/a-8-8".parse().unwrap(),
                "irrlicht".into(),
                "https://example.com/scan".into(),
                None,
                expiry,
                None,
                None,
            )
            .await
            .unwrap();
        let report = engine.policy_report(Some("projects")).await.unwrap();
        assert_eq!(
            status_in(&report, "irrlicht", "iso27001/a-8-8"),
            StatusKind::Attested
        );
        assert_eq!(
            status_in(&report, "irrlicht", "cra/sbom"),
            StatusKind::Attested,
            "iso27001/a-8-8 in irrlicht satisfies cra/sbom in irrlicht"
        );
        assert_eq!(
            status_in(&report, "factory", "cra/sbom"),
            StatusKind::Open,
            "and never cra/sbom in factory"
        );

        // An ancestor's attestation never covers a policy it does not own.
        let refused = engine
            .policy_attest(
                &owner,
                "cra/sbom".parse().unwrap(),
                "projects".into(),
                "x".into(),
                None,
                expiry,
                None,
                None,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("\"projects\" has no cra policy of its own"),
            "{refused}"
        );
        assert!(
            refused.contains("belongs to irrlicht, factory, factory-other"),
            "{refused}"
        );
    }

    #[tokio::test]
    async fn show_remediate_export_and_templates_resolve_in_the_owning_scope() {
        let engine = projects_engine();
        let refused = engine
            .policy_control("cra/sbom".parse().unwrap(), "projects")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("belongs to irrlicht, factory, factory-other"),
            "{refused}"
        );
        let detail = engine
            .policy_control("cra/sbom".parse().unwrap(), "factory")
            .await
            .unwrap();
        assert_eq!(detail.title, "SBOM", "the template's title");
        assert_eq!(detail.remediation.as_deref(), Some("Export an SBOM"));
        assert_eq!(detail.maps_to, ["iso27001/a-8-8".parse().unwrap()]);

        assert!(engine
            .policy_remediate("cra/sbom".parse().unwrap(), "projects".to_string(), None)
            .await
            .is_err());
        let task = engine
            .policy_remediate("cra/sbom".parse().unwrap(), "factory".to_string(), None)
            .await
            .unwrap();
        assert_eq!(task.scope, "factory", "the task lands in the owning scope");
        assert!(
            task.instructions.starts_with("Export an SBOM"),
            "{}",
            task.instructions
        );
        assert!(engine
            .policy_remediate("cra/hw".parse().unwrap(), "factory".to_string(), None)
            .await
            .unwrap_err()
            .to_string()
            .contains("cra/hw is not selected at \"factory\""));

        let (_, body) = engine
            .policy_export_render(Some("projects"), "md")
            .await
            .unwrap();
        let soa = &body[body.find("## Statement of Applicability").expect(&body)..];
        assert!(soa.contains("### irrlicht"), "{soa}");
        assert!(
            soa.contains("- cra/hw -- Hardware: n/a -- No hardware ships"),
            "{soa}"
        );
        assert!(soa.contains("- cra/hw -- Hardware: not selected"), "{soa}");
        assert!(soa.contains("- cra/sbom -- SBOM: selected (open)"), "{soa}");
        assert!(
            body.contains("policy at irrlicht, factory, factory-other; no policy at projects"),
            "{body}"
        );

        let view = engine
            .policy_template("cra", Some("irrlicht"))
            .await
            .unwrap();
        assert_eq!(
            view.scopes[0]
                .controls
                .iter()
                .map(|c| (c.id.as_str(), c.selection))
                .collect::<Vec<_>>(),
            [
                ("sbom", factory_core::protocol::Selection::Selected),
                ("hw", factory_core::protocol::Selection::NotApplicable)
            ]
        );
        let all = engine.policy_template("cra", None).await.unwrap();
        assert_eq!(all.scopes.len(), 3);
    }

    /// #390, through the daemon's own start sequence (`main.rs`'s `run`):
    /// `Factory::load`, discovery, `validate` -- a config still carrying the
    /// central `policies:` shapes starts, the root scope owns the root's
    /// policy file, and every legacy block is a finding.
    #[tokio::test]
    async fn a_legacy_config_starts_through_the_real_loader_and_names_every_legacy_block() {
        let root = std::env::temp_dir().join(format!(
            "factory-policies-legacy-start-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(root.join(".factory/policies")).unwrap();
        std::fs::write(
            root.join(".factory/config.yaml"),
            "version: 1\ninstance:\n  id: inst\n  name: inst\n\
             scope:\n  id: company-id\n  name: company\n\
             policies:\n  frameworks:\n    - name: cra\n      except: [finance]\n    - name: finance\n      scopes: [finance]\n  \
             tighten:\n    cra/a: {max_age: 7d}\n  not_applicable:\n    - {control: cra/b, rationale: unused}\n",
        )
        .unwrap();
        std::fs::write(
            root.join(".factory/policies/cra.yaml"),
            "framework: cra\ntitle: CRA\nkind: regulation\ncontrols: [{id: a, title: A, evidence: [{check: attestation}]}]\n",
        )
        .unwrap();
        for (dir, yaml) in [
            ("finance", "version: 1\nscope:\n  id: finance-id\n  name: finance\n  policies:\n    frameworks: [{name: gobd, except: [finance]}]\n"),
            ("projects/web", "version: 1\nscope: {id: web-id, name: web}\npolicies:\n  frameworks: [cra]\n"),
        ] {
            std::fs::create_dir_all(root.join(dir).join(".factory")).unwrap();
            std::fs::write(root.join(dir).join(".factory/config.yaml"), yaml).unwrap();
        }

        let mut factory = Factory::load(&root).unwrap();
        crate::discovery::apply(&mut factory).unwrap();
        factory.config.validate().unwrap();
        crate::backup::validate_config(&factory).unwrap();
        assert_eq!(
            factory
                .config
                .scopes
                .iter()
                .filter(|s| s.path == std::path::Path::new("."))
                .count(),
            1,
            "discovery places the root scope exactly once"
        );

        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        let engine = Arc::new(Engine::new(
            factory,
            Registry::with_builtins(),
            store,
            PathBuf::from("factory"),
            Vec::new(),
        ));
        let report = engine.policy_report(None).await.unwrap();
        assert_eq!(
            report
                .rows
                .iter()
                .map(|r| r.scope.as_str())
                .collect::<Vec<_>>(),
            ["company"],
            "the root's own policy file is the root scope's"
        );
        let mut legacy: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.kind == policy::FindingKind::LegacyPolicies)
            .map(|f| f.subject.as_str())
            .collect();
        legacy.sort();
        assert_eq!(
            legacy,
            ["company", "finance", "web"],
            "{:?}",
            report.findings
        );
        assert!(
            report
                .findings
                .iter()
                .all(|f| f.kind != policy::FindingKind::NoOwningScope),
            "{:?}",
            report.findings
        );
        assert_eq!(engine.policy_frameworks("company"), ["cra"]);
        assert!(
            engine.policy_frameworks("web").is_empty(),
            "a legacy block binds nothing"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[tokio::test]
    async fn a_legacy_policies_block_is_a_finding_and_every_policy_read_still_answers() {
        let base = projects_engine();
        let mut factory = base.factory_snapshot();
        factory.config.policies = serde_yaml_ng::from_str(
            "frameworks: [{name: cra, except: [factory]}]\ntighten: {cra/sbom: {max_age: 1d}}\n",
        )
        .unwrap();
        factory.config.scopes[3].policies =
            serde_yaml_ng::from_str("frameworks: [ai-act]").unwrap();
        let engine = Arc::new(Engine::new(
            factory,
            Registry::with_builtins(),
            base.l4.store.clone(),
            PathBuf::from("factory"),
            Vec::new(),
        ));
        let report = engine.policy_report(None).await.unwrap();
        let legacy: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.kind == policy::FindingKind::LegacyPolicies)
            .map(|f| f.subject.as_str())
            .collect();
        assert_eq!(legacy, ["factory", "test"], "{:?}", report.findings);
        assert_eq!(
            status_in(&report, "factory", "cra/sbom"),
            StatusKind::Open,
            "a legacy exclusion excludes nothing"
        );
        let subtree = engine.policy_report(Some("irrlicht")).await.unwrap();
        assert!(
            subtree
                .findings
                .iter()
                .all(|f| f.kind != policy::FindingKind::LegacyPolicies),
            "a scope's own board names only the legacy blocks in its subtree"
        );
    }

    #[tokio::test]
    async fn physical_policy_inputs_use_new_raw_declarations_after_scope_rename_and_move() {
        let engine = test_engine();
        let first = engine
            .metric_policy_inputs(&engine.factory_snapshot(), Some("demo-app"))
            .await
            .unwrap();
        assert_eq!(first.scopes.len(), 1);
        assert_eq!(first.scopes[0].scope.name, "demo-app");
        assert!(first.scopes[0]
            .subjects
            .iter()
            .find(|s| s.control.id == "c")
            .unwrap()
            .not_applicable
            .is_some());
        {
            let mut child = engine.factory_snapshot().scope("demo-app").unwrap().clone();
            child.name = "renamed".into();
            child.path = "elsewhere/demo".into();
            // The moved scope's own policy is whatever its new directory
            // holds (#390): a 3d window on `a`, no `n/a`.
            let root = engine.factory_snapshot().root.clone();
            write_policy(
                &root,
                "elsewhere/demo",
                "cra",
                "framework: cra\ntitle: CRA\nkind: regulation\ncontrols:\n  - {id: a, title: A, max_age: 3d, evidence: [{check: knowledge}]}\n  - {id: c, title: C, evidence: [{check: knowledge}]}\n",
            );
            engine.replace_scope("demo-app-id", child);
        }
        let snapshot = engine.factory_snapshot();
        let next = engine
            .metric_policy_inputs(&snapshot, Some("elsewhere/demo"))
            .await
            .unwrap();
        assert_eq!(next.scopes.len(), 1);
        assert_eq!(next.scopes[0].scope.name, "renamed");
        assert_eq!(
            next.scopes[0].subjects[0].max_age,
            Some("3d".parse().unwrap())
        );
        assert!(next.scopes[0]
            .subjects
            .iter()
            .all(|s| s.not_applicable.is_none()));
        let old = match engine
            .metric_policy_inputs(&snapshot, Some("demo-app"))
            .await
        {
            Err(e) => e,
            Ok(_) => panic!("removed scope accepted"),
        };
        assert_eq!(old.code(), "no_such_scope");
        let parent = engine
            .metric_policy_inputs(&snapshot, Some("engineering"))
            .await
            .unwrap();
        assert_eq!(
            parent.scopes.len(),
            1,
            "moved child must no longer appear under the old parent"
        );
        assert_eq!(parent.scopes[0].scope.name, "engineering");
        let (policies, tags) = engine.load_policies_and_tags().await.unwrap();
        assert!(tags.contains("control/cra/a"));
        assert_eq!(policies.applied("company").len(), 6);
    }
}
