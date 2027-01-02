//! Process-owned providers. Ambiguous names never acquire run history.
use crate::engine::Engine;

pub(super) fn blueprint_provider(engine: &Engine) -> factory_process::workflow_blueprints::Provider<'_> {
    factory_process::workflow_blueprints::Provider {tasks: engine.l4.store.as_ref(), workflows: &engine.l4.workflows}
}

pub(super) fn mirror_provider(engine: &Engine) -> factory_process::workflow_store::WorkflowStore {
    engine.l4.workflows.clone()
}

pub(super) fn provenance_provider(
    engine: &Engine,
) -> factory_process::facts::ProvenanceProvider<'_> {
    factory_process::facts::ProvenanceProvider::new(engine.l4.store.as_ref(), &engine.l4.run_evidence)
}

pub(super) fn provider(engine: &Engine) -> factory_process::facts::Provider<'_> {
    let snapshot = engine.factory_snapshot();
    factory_process::facts::Provider::new(
        engine.l4.store.as_ref(),
        &engine.l4.workflows,
        snapshot.scope_tree(),
        snapshot.root,
    )
}

pub(crate) async fn import_recovery_journal(engine: &Engine) -> Vec<String> {
    provider(engine).import_recovery_journal().await
}

/// `#343`: the page store read fresh from the instance's `.factory/pages/`,
/// with the declarations and scope identities captured for this read. A read
/// needs no lock: versions and the `current` pointer are written by rename.
pub(super) fn pages_provider(engine: &Engine) -> factory_process::pages::Provider {
    let snapshot = engine.factory_snapshot();
    factory_process::pages::Provider::new(
        factory_process::pages::PageStore::new(&snapshot.factory_dir()),
        snapshot.scope_tree(),
        snapshot.config.page_declarations(),
    )
}

pub(super) fn owner_messages_provider(engine: &Engine) -> factory_process::owner_messages::counts::Provider {
    engine.owner_message_counts()
}

/// Capture current scope identities for each read; no hub enters the owner.
pub(super) fn measurement_provider(
    engine: &Engine,
) -> factory_process::measurements::MeasurementProvider<'_> {
    crate::costs::measurement_provider(&engine.l4, &engine.factory_snapshot())
}

/// What L4 does about the budgets that hold (#471).
pub(super) fn budget_holds_provider(engine: &Engine) -> factory_process::budget_hold::Provider<'_> {
    engine.budget_holds()
}

/// The accounts' limits as L4 was last told (#470).
pub(super) fn account_readings_provider(engine: &Engine) -> factory_process::account_wait::Provider<'_> {
    engine.account_readings()
}
