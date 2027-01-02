//! Private scopes: what an agent from outside one is not shown, and cannot
//! act on.
//!
//! `scope.private: true` keeps a scope, with every scope below it, to its own
//! agents and the owner. It is a property of the scope and not of a role, so
//! it holds for an agent with every grant and the widest reach.
//!
//! Both halves go by the data rather than by a list of requests, so a request
//! or an answer added later is covered without anybody thinking of it here:
//! a request that names a private scope, or a task, run or agent of one, is
//! refused (`refuse_private`), and an answer about many scopes leaves out the
//! rows that belong to one (`shown_to`). What is left are the sums: a count
//! of the company's tasks still counts all of them.
//!
//! Like a role (`access.rs`), this holds an agent that goes through Factory
//! and keeps to its instructions. It is no wall: every agent runs as the same
//! user, and can read the same files.

use std::collections::BTreeSet;

use factory_core::error::{FactoryError, Result};
use factory_core::protocol::{AgentInstanceView, AgentView, Payload, Request, ScopeView};
use factory_kernel::ScopeTree;
use serde_json::{Map, Value};

use crate::access::Caller;
use crate::engine::Engine;

/// The scopes one caller is kept out of.
pub(crate) struct KeptFrom {
    names: BTreeSet<String>,
    tree: ScopeTree,
}

/// The keys that say which task or run a row is about, the most telling first:
/// a run carries its own id beside its task's.
const SUBJECT_KEYS: [&str; 4] = ["task_id", "task", "run_id", "run"];

/// What a request says rather than names: a path or an id in there is a word
/// in a sentence, and mentioning a private scope is not acting in it.
const WORDS: [&str; 15] = [
    "title", "instructions", "text", "message", "note", "reason", "summary", "detail", "description", "result", "error", "content", "evidence", "target",
    "describe",
];

impl KeptFrom {
    fn nothing(&self) -> bool {
        self.names.is_empty()
    }

    /// The private scope `named` means, if it means one. A name that could
    /// mean several is private when one of them is.
    pub(crate) fn scope(&self, named: &str) -> Option<&str> {
        if self.nothing() {
            return None;
        }
        if let Ok(node) = self.tree.scope(named) {
            return self.names.get(&node.name).map(String::as_str);
        }
        let leaf = |name: &str| name.rsplit('/').next() == Some(named);
        self.names.iter().find(|name| leaf(name)).map(String::as_str)
    }

    /// The private scope of something written `<scope>/<name>`: an agent, one
    /// of its instances, a page of the scope's knowledge.
    fn inside(&self, written: &str) -> Option<&str> {
        if written.contains(char::is_whitespace) {
            return None;
        }
        written.match_indices('/').find_map(|(at, _)| self.scope(&written[..at]))
    }

    pub(crate) fn refusal(scope: &str) -> FactoryError {
        FactoryError::Denied(format!("{scope} is private: only its own agents and the owner see its work or act in it"))
    }

    /// The private scope a request names outright, or the ids in it that may
    /// belong to one.
    fn named<'a>(&'a self, value: &Value, key: &str, ids: &mut BTreeSet<String>) -> Option<&'a str> {
        match value {
            Value::String(s) if key == "scope" => self.scope(s),
            Value::String(_) if WORDS.contains(&key) => None,
            Value::String(s) => self.inside(s).or_else(|| {
                if is_id(key, s) {
                    ids.insert(s.clone());
                }
                None
            }),
            Value::Array(items) => items.iter().find_map(|item| self.named(item, key, ids)),
            Value::Object(fields) => fields.iter().find_map(|(key, value)| self.named(value, key, ids)),
            _ => None,
        }
    }

    /// Whether a row belongs to a private scope: its own `scope` decides, and
    /// without one the task, run or agent it is about.
    fn owns(&self, row: &Map<String, Value>, ids: &BTreeSet<String>) -> bool {
        if let Some(scope) = row.get("scope").and_then(Value::as_str) {
            return self.scope(scope).is_some();
        }
        // A bench run has no scope but that of its cases, which share one.
        let cases = row.get("cases").and_then(Value::as_array);
        if cases.is_some_and(|cases| cases.iter().filter_map(|case| case.get("scope")?.as_str()).any(|s| self.scope(s).is_some())) {
            return true;
        }
        row.values().filter_map(Value::as_str).any(|s| ids.contains(s) || self.inside(s).is_some())
    }

    /// The same of one item in a list, which may also name its scope the way a
    /// list of scopes does, or be a pair around what it is about.
    fn owns_item(&self, list: &str, item: &Value, ids: &BTreeSet<String>) -> bool {
        match item {
            Value::String(s) => self.inside(s).is_some() || ids.contains(s),
            Value::Object(row) => {
                let own = |key: &str| row.get(key).and_then(Value::as_str);
                self.owns(row, ids)
                    // A sum grouped by scope is keyed by its name.
                    || own("key").is_some_and(|s| self.scope(s).is_some())
                    || (own("scope").is_none()
                        && (list.ends_with("scopes") && own("name").or(own("path")).is_some_and(|s| self.scope(s).is_some())
                            || row.values().filter_map(Value::as_object).any(|inner| self.owns(inner, ids))))
            }
            Value::Array(pair) => pair.iter().any(|part| match part {
                Value::String(s) => self.scope(s).is_some() || self.owns_item(list, part, ids),
                other => self.owns_item(list, other, ids),
            }),
            _ => false,
        }
    }

    /// Take out of `value` what belongs to a private scope. `gone` collects
    /// the names of what was taken out, for what refers to it.
    fn take_out(&self, key: &str, value: &mut Value, ids: &BTreeSet<String>, gone: &mut BTreeSet<String>) {
        match value {
            Value::Array(items) => {
                items.retain_mut(|item| {
                    if self.owns_item(key, item, ids) {
                        gone.extend(item.get("id").and_then(Value::as_str).map(str::to_string));
                        return false;
                    }
                    let lists = lists_in(item);
                    self.take_out(key, item, ids, gone);
                    lists == 0 || lists_in(item) > 0
                });
            }
            Value::Object(fields) => {
                fields.retain(|name, value| {
                    !(ids.contains(name)
                        || self.inside(name).is_some()
                        || (key.contains("scope") && self.scope(name).is_some())
                        || value.as_object().is_some_and(|inner| self.owns(inner, ids)))
                });
                fields.iter_mut().for_each(|(name, value)| self.take_out(name, value, ids, gone));
            }
            _ => {}
        }
    }
}

fn json(what: &impl serde::Serialize) -> Result<Value> {
    serde_json::to_value(what).map_err(|e| FactoryError::Other(e.into()))
}

/// Whether the string under `key` is the id of something.
fn is_id(key: &str, value: &str) -> bool {
    key == "id" || SUBJECT_KEYS.contains(&key) || uuid::Uuid::parse_str(value).is_ok()
}

/// The ids in an answer that say whose a row is, where its `scope` does not.
fn subjects(value: &Value, ids: &mut BTreeSet<String>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| match item {
            Value::String(s) if uuid::Uuid::parse_str(s).is_ok() => {
                ids.insert(s.clone());
            }
            other => subjects(other, ids),
        }),
        Value::Object(row) => {
            if !row.get("scope").is_some_and(Value::is_string) {
                let text = |key: &str| row.get(key).and_then(Value::as_str).map(str::to_string);
                match SUBJECT_KEYS.iter().find_map(|key| text(key)) {
                    Some(subject) => {
                        ids.insert(subject);
                    }
                    // Nothing says so outright: whatever in it is an id.
                    None => {
                        ids.extend(text("id"));
                        ids.extend(row.values().filter_map(Value::as_str).filter(|s| uuid::Uuid::parse_str(s).is_ok()).map(str::to_string));
                    }
                }
                ids.extend(row.keys().filter(|key| uuid::Uuid::parse_str(key).is_ok()).cloned());
            }
            row.values().for_each(|value| subjects(value, ids));
        }
        _ => {}
    }
}

/// How many lists a row has something in, if its lists are all there is to
/// it: a tag and the pages that carry it. One that has lost all of them was
/// about what was taken out.
fn lists_in(item: &Value) -> usize {
    let Some(row) = item.as_object().filter(|row| !row.contains_key("scope") && !row.contains_key("id")) else { return 0 };
    row.values().filter(|value| value.as_array().is_some_and(|list| !list.is_empty())).count()
}

/// Drop what refers to something that was taken out: its name in a list, a row
/// about it, and a row that had nothing but such names.
fn forget(value: &mut Value, gone: &BTreeSet<String>) {
    match value {
        Value::Array(items) => {
            items.retain_mut(|item| match item {
                Value::String(s) => !gone.contains(s),
                Value::Object(row)
                    if !row.contains_key("scope")
                        && !row.contains_key("id")
                        && row.values().filter_map(Value::as_str).any(|s| gone.contains(s)) =>
                {
                    false
                }
                other => {
                    let lists = lists_in(other);
                    forget(other, gone);
                    lists == 0 || lists_in(other) > 0
                }
            });
        }
        Value::Object(row) => row.values_mut().for_each(|value| forget(value, gone)),
        _ => {}
    }
}

/// A private scope as the roster shows it to an agent from outside: that it is
/// there, who is in it and whether they are up. Not what they work on, what
/// went wrong, or the way into their terminals.
fn outline(scope: &mut ScopeView) {
    for agent in &mut scope.agents {
        let AgentView { attach, session, error, active, instances, .. } = agent;
        (*attach, *session, *error) = (None, None, None);
        active.clear();
        for instance in instances {
            let AgentInstanceView { attach, session, error, connect, attended, .. } = instance;
            (*attach, *session, *error, *connect, *attended) = (None, None, None, None, None);
        }
    }
}

impl Engine {
    /// What `caller` is kept out of. Nothing, for the owner.
    pub(crate) fn kept_from(&self, caller: &Caller) -> KeptFrom {
        let Some(scope) = caller.scope() else {
            return KeptFrom { names: BTreeSet::new(), tree: ScopeTree::default() };
        };
        let factory = self.factory_snapshot();
        KeptFrom { names: factory.kept_from(Some(scope)), tree: factory.scope_tree() }
    }

    /// Refuse a request about a private scope its caller is not in.
    ///
    /// A restart is the exception: a harness is installed once for the whole
    /// host, and bringing every standing agent onto it is the instance's own
    /// upkeep (`authorize`).
    pub(crate) async fn refuse_private(&self, kept: &KeptFrom, request: &Request) -> Result<()> {
        if kept.nothing() || matches!(request, Request::AgentRestart { .. }) {
            return Ok(());
        }
        let mut ids = BTreeSet::new();
        if let Some(scope) = kept.named(&json(request)?, "", &mut ids) {
            return Err(KeptFrom::refusal(scope));
        }
        for id in ids {
            if let Some(scope) = self.scope_of(&id).await?.as_deref().and_then(|s| kept.scope(s)) {
                return Err(KeptFrom::refusal(scope));
            }
        }
        for scope in self.scopes_behind(request).await? {
            if let Some(scope) = kept.scope(&scope) {
                return Err(KeptFrom::refusal(scope));
            }
        }
        Ok(())
    }

    /// The scopes of what a request names by a name of its own: a dataset, a
    /// bench run, a sign-off, a key result. Their grants are the instance's
    /// (`in_root_scope`), so no reach is held against the scope they are
    /// about. What does not exist is refused where it always was.
    async fn scopes_behind(&self, request: &Request) -> Result<Vec<String>> {
        let dataset = |name: &str| -> Vec<String> {
            let Ok((dataset, _)) = self.l5_service().dataset_view(name) else { return Vec::new() };
            dataset.scope.into_iter().chain(dataset.cases.into_iter().map(|case| case.scope)).collect()
        };
        Ok(match request {
            Request::Dataset { name }
            | Request::DatasetAddCases { name, .. }
            | Request::DatasetImport { name, .. }
            | Request::DatasetFromTasks { name, .. }
            | Request::DatasetDeleteCase { name, .. }
            | Request::DatasetDelete { name }
            | Request::BenchRunStart { dataset: name, .. }
            | Request::BenchRunPlan { dataset: name, .. }
            | Request::BenchRuns { dataset: Some(name) } => dataset(name),
            Request::BenchRunGet { id } | Request::BenchRunCancel { id, .. } | Request::BenchRunClean { id, .. } => {
                let run = self.l5.bench.get_run(id).await?;
                run.into_iter().flat_map(|run| run.cases).map(|case| case.scope).collect()
            }
            Request::PolicyWithdraw { id, .. } => self.l6.policies.get(id).await?.into_iter().map(|a| a.scope).collect(),
            Request::GoalsCheckIn { kr, .. } => {
                let dir = factory_core::goals::goals_dir(&self.factory_snapshot().root);
                let catalogue = factory_core::goals::load(&dir);
                let objectives = catalogue.cycles.into_iter().flat_map(|cycle| cycle.objectives);
                objectives.filter(|o| o.id == kr.objective).filter_map(|o| o.scope).collect()
            }
            // A text, which no filter can take a row out of: whoever may not
            // see all of it exports a narrower scope.
            Request::PolicyExport { scope, .. } => {
                let (_, below) = self.factory_snapshot().subtree_scopes(scope.as_deref())?;
                below.into_iter().map(|scope| scope.name).collect()
            }
            _ => Vec::new(),
        })
    }

    /// The scope of the task, run, workflow or workflow run `id` names.
    async fn scope_of(&self, id: &str) -> Result<Option<String>> {
        if let Some(task) = self.l4.store.get(id).await? {
            return Ok(Some(task.scope));
        }
        if let Some(run) = self.l4.store.get_run(id).await? {
            return Ok(self.l4.store.get(&run.task_id).await?.map(|task| task.scope));
        }
        if let Some(workflow) = self.l4.workflows.get_definition(id).await? {
            return Ok(Some(workflow.scope));
        }
        Ok(self.l4.workflows.get_run(id).await?.map(|run| run.scope))
    }

    /// `answer` as `caller` may see it: without what belongs to a private
    /// scope the caller is not in, and refused when that is all it was.
    pub(crate) async fn shown_to(&self, caller: &Caller, answer: Payload) -> Result<Payload> {
        let kept = self.kept_from(caller);
        if kept.nothing() {
            return Ok(answer);
        }
        if let Payload::Scopes { mut scopes, available, roles, scope_roles } = answer {
            scopes.iter_mut().filter(|scope| kept.scope(&scope.name).is_some()).for_each(outline);
            return Ok(Payload::Scopes { scopes, available, roles, scope_roles });
        }

        let mut shown = json(&answer)?;
        drop(answer);
        let mut named = BTreeSet::new();
        subjects(&shown, &mut named);
        let mut ids = BTreeSet::new();
        for id in named {
            if self.scope_of(&id).await?.is_some_and(|scope| kept.scope(&scope).is_some()) {
                ids.insert(id);
            }
        }

        let all_of_it = || FactoryError::Denied("that belongs to a private scope: only its own agents and the owner see it".into());
        if shown.as_object().is_some_and(|whole| kept.owns(whole, &ids)) {
            return Err(all_of_it());
        }
        let mut gone = BTreeSet::new();
        kept.take_out("", &mut shown, &ids, &mut gone);
        if !gone.is_empty() {
            forget(&mut shown, &gone);
        }
        // What was asked for and cannot be left out is taken out of its place
        // above, and an answer with a hole in it is none.
        serde_json::from_value(shown).map_err(|_| all_of_it())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use factory_core::adapter::TaskStore;
    use factory_core::config::{Config, Factory};
    use factory_core::event::Event;
    use factory_core::protocol::Response;
    use factory_core::role::Role;
    use factory_core::run::{NewRun, Trigger};
    use factory_core::task::{NewTask, Task, TaskEntry, TaskPatch};
    use factory_plugins::{Registry, SqliteStore};
    use serde_json::json;

    use super::*;

    /// Stands in every text of the private scope that its agents would mind.
    const SECRET: &str = "CANARY-7f3a";
    const OPEN: &str = "OPEN-41bc";

    /// `hq` on the root, `shop` and the private `vault` below it, and
    /// `vault-inner` below that. Everything that can be seeded is, twice: once
    /// in `shop` with `OPEN` in it, once in the private scopes with `SECRET`.
    struct World {
        engine: Arc<Engine>,
        root: PathBuf,
        secret: Seeded,
        inner: Seeded,
        open: Seeded,
    }

    impl Drop for World {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.root).ok();
        }
    }

    #[derive(Clone)]
    struct Seeded {
        task: Task,
        run: String,
        workflow: String,
    }

    async fn world() -> World {
        let root = std::env::temp_dir().join(format!("factory-private-test-{}", uuid::Uuid::new_v4()));
        for dir in ["projects/shop", "projects/vault/inner", ".factory/knowledge", ".factory/goals"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let config: Config = serde_yaml_ng::from_str(
            "instance: {id: i, name: test}\n\
             daemon: {power_assertion: false, orchestrator: {enabled: true, agent: lead}}\n\
             scope: {id: hq-id, name: hq, path: ., agents: [{name: lead, harness: shell, role: everything}]}\n\
             roles:\n  everything: {grants: [\"*\"], reach: subtree}\n\
             scopes:\n\
             - {id: hq-id, name: hq, path: ., agents: [{name: lead, harness: shell, role: everything}]}\n\
             - {id: shop-id, name: shop, path: projects/shop, agents: [{name: clerk, harness: shell}]}\n\
             - {id: vault-id, name: vault, path: projects/vault, private: true, agents: [{name: keeper, harness: shell}]}\n\
             - {id: inner-id, name: vault-inner, path: projects/vault/inner, agents: [{name: keeper, harness: shell}]}\n",
        )
        .unwrap();
        config.validate().unwrap();
        let store: Arc<dyn TaskStore> = Arc::new(SqliteStore::in_memory().unwrap());
        let factory = Factory { root: root.clone(), config };
        let engine = Arc::new(Engine::new(factory, Registry::with_builtins(), store, PathBuf::from("factory"), vec![]));
        let secret = seed(&engine, &root, "vault", "projects/vault", "keeper", SECRET).await;
        let inner = seed(&engine, &root, "vault-inner", "projects/vault/inner", "keeper", SECRET).await;
        let open = seed(&engine, &root, "shop", "projects/shop", "clerk", OPEN).await;
        std::fs::write(
            root.join(".factory/goals/now.yaml"),
            format!(
                "cycle: {{ id: now, from: 2020-01-01, to: 2099-12-31 }}\nobjectives:\n{}{}",
                objective("vault", SECRET),
                objective("shop", OPEN)
            ),
        )
        .unwrap();
        World { engine, root, secret, inner, open }
    }

    fn objective(scope: &str, mark: &str) -> String {
        format!(
            "  - id: {scope}-goal\n    title: {mark} goal\n    scope: {scope}\n    key_results:\n    \
             - {{id: kr, title: {mark} result, kind: committed, manual: true, baseline: 0, target: 1}}\n"
        )
    }

    async fn owner(engine: &Arc<Engine>, asked: Value) -> Payload {
        match engine.handle_request(request(&asked)).await {
            Response::Ok { data } => data,
            Response::Error { code, message } => panic!("the owner was refused {asked}: {code} {message}"),
        }
    }

    async fn seed(engine: &Arc<Engine>, root: &std::path::Path, scope: &str, folder: &str, agent: &str, mark: &str) -> Seeded {
        let store = &engine.l4.store;
        let new = NewTask {
            title: format!("{mark} title"),
            instructions: format!("{mark} instructions"),
            scope: Some(scope.into()),
            agent: Some(agent.into()),
            estimate_seconds: Some(600),
            ..Default::default()
        };
        let Payload::Task { task } = owner(engine, op("task.create", serde_json::to_value(new).unwrap())).await else { panic!() };
        let run = store
            .create_run(&NewRun {
                task_id: task.id.clone(),
                trigger: Trigger::Manual,
                agent: agent.into(),
                adapter: "shell".into(),
                runtime: "herdr".into(),
                token: format!("run-of-{scope}"),
                queued_at: None,
                scheduled_for: None,
            })
            .await
            .unwrap()
            .id;
        let patch: TaskPatch = serde_json::from_value(json!({"result": format!("{mark} result")})).unwrap();
        store.update(&task.id, &patch).await.unwrap();
        let mut entry = TaskEntry::new("agent", "progress", format!("{mark} progress"));
        entry.run_id = Some(run.clone());
        store.append_entry(&task.id, &entry).await.unwrap();
        store.append_entry(&task.id, &TaskEntry::new("daemon", "note", format!("{mark} note"))).await.unwrap();

        let suggestion = factory_assurance::suggestion::Filing {
            run_id: run.clone(),
            task_id: task.id.clone(),
            scope: scope.into(),
            agent: agent.into(),
            harness: "shell".into(),
            session_id: None,
            usage: None,
            kind: factory_assurance::suggestion::SuggestionKind::Capability,
            target: format!("{mark} target"),
            summary: format!("{mark} summary"),
            detail: Some(format!("{mark} detail")),
            wasted_tokens: Some(7),
        };
        engine.l5.suggestions.put(&suggestion.file(format!("suggestion-{scope}"), chrono::Utc::now())).await.unwrap();

        let flow = json!({"name": format!("{mark} flow"), "description": mark, "scope": scope, "nodes": [
            {"id": "one", "task": {"title": format!("{mark} step"), "instructions": mark, "agent": agent, "scope": scope, "estimate_seconds": 600}}
        ], "edges": []});
        let Payload::Workflow { workflow } = owner(engine, op("workflow.create", flow)).await else { panic!() };

        owner(engine, json!({"op": "dataset.create", "name": format!("{scope}-set"), "description": format!("{mark} set"), "scope": scope})).await;
        let case = json!({"id": "a", "title": format!("{mark} case"), "scope": scope, "instructions": mark});
        owner(engine, json!({"op": "dataset.add_cases", "name": format!("{scope}-set"), "cases": [case]})).await;
        let bench = json!({"id": format!("bench-{scope}"), "dataset": format!("{scope}-set"), "dataset_revision": 1, "cases": [case],
            "case_bases": {}, "additions": [], "status": "done", "attempts": [], "started_at": "2026-12-01T00:00:00Z"});
        engine.l5.bench.put_run(&serde_json::from_value(bench).unwrap()).await.unwrap();

        let signed = json!({"id": format!("signed-{scope}"), "control": "cra/a", "scope": scope, "evidence": mark, "note": mark,
            "attested_by": "owner", "attested_at": "2026-12-01T00:00:00Z", "expires_at": "2099-12-01T00:00:00Z"});
        engine.l6.policies.append_attestation(&serde_json::from_value(signed).unwrap()).await.unwrap();

        let page = root.join(".factory/knowledge").join(folder);
        std::fs::create_dir_all(&page).unwrap();
        std::fs::write(page.join(format!("{scope}-page.md")), format!("---\ntitle: {mark} page\ntags: [{mark}-tag, everyone]\n---\n[[{mark} missing]]\n")).unwrap();
        std::fs::write(page.join(format!("{mark}-{scope}.pdf")), "x").unwrap();
        Seeded { task, run, workflow: workflow.id }
    }

    fn op(name: &str, mut fields: Value) -> Value {
        fields["op"] = json!(name);
        fields
    }

    /// A request from its name and its fields side by side.
    fn request(flat: &Value) -> Request {
        let mut fields = flat.as_object().unwrap().clone();
        let op = fields.remove("op").unwrap();
        let alone = fields.is_empty().then(|| json!({"op": op}));
        let asked = [alone, Some(json!({"op": op, "params": fields}))].into_iter().flatten();
        let mut read = asked.map(serde_json::from_value::<Request>);
        read.find_map(|request| request.ok()).unwrap_or_else(|| panic!("no such request: {flat}"))
    }

    fn agent(scope: &str, name: &str, role: &str) -> Caller {
        Caller::Agent { scope: scope.into(), name: name.into(), role: Role::new(role), run_id: None }
    }

    /// What `caller` gets to read: the answer as text, or the refusal.
    async fn read(engine: &Arc<Engine>, caller: &Caller, asked: &Value) -> std::result::Result<String, String> {
        let request = request(asked);
        engine.check(caller, &request).await.map_err(|e| e.to_string())?;
        let answer = Box::pin(engine.dispatch_request(caller, request)).await.map_err(|e| e.to_string())?;
        let answer = engine.shown_to(caller, answer).await.map_err(|e| e.to_string())?;
        Ok(serde_json::to_string(&answer).unwrap())
    }

    /// Every read a role is not needed for, about everything there is where it
    /// can be asked that way.
    fn wide_reads() -> Vec<Value> {
        let mut reads: Vec<Value> = [
            "status", "adapters", "runtime.connections", "agents", "occupancy", "production", "site.footprint", "environment", "observe",
            "observe.access", "doctor", "infrastructure", "host.power_mode", "important-dates", "backup", "environments", "web_analysis", "knowledge",
            "benchmarks", "datasets", "bench.runs", "policy", "policy.clock", "policy.templates", "metrics", "dashboard", "goals", "quality",
            "suggestions", "scenarios", "scenario.whatif", "signposts", "intake.board", "intake.security_reports", "task.list", "workflow.list",
            "workflow_run.list", "pages", "role.list", "skill.list", "skill.proposals", "skill.archived",
        ]
        .map(|name| json!({"op": name}))
        .into();
        reads.push(json!({"op": "occupancy", "minutes": 1440}));
        reads.push(json!({"op": "knowledge.search", "text": "page"}));
        reads.push(json!({"op": "knowledge.search", "text": "everyone", "tags": ["everyone"]}));
        reads.push(json!({"op": "operations", "window": "7d", "detail": true}));
        for group in ["scope", "agent", "task", "issue", "provider", "workflow"] {
            reads.push(json!({"op": "costs", "group_by": group}));
            reads.push(json!({"op": "budget", "group_by": group}));
        }
        reads
    }

    /// Every read about one thing of a scope.
    fn narrow_reads(scope: &str, agent: &str, seeded: &Seeded) -> Vec<Value> {
        let (task, run) = (&seeded.task.id, &seeded.run);
        let mut reads: Vec<Value> = ["get", "entries", "output", "usage"].map(|what| json!({"op": format!("task.{what}"), "id": task})).into();
        reads.extend(["get", "entries", "output", "usage", "screen", "attestations", "provenance"].map(|what| json!({"op": format!("run.{what}"), "id": run})));
        reads.extend(["output", "screen", "attach"].map(|what| json!({"op": format!("agent.{what}"), "id": format!("{scope}/{agent}")})));
        reads.extend(
            ["dependencies", "dependencies.vex", "memory.show", "policy", "policy.clock", "metrics", "dashboard", "goals", "quality", "suggestions",
             "scenarios", "intake.board", "task.list", "workflow.list", "workflow_run.list", "pages", "role.list", "skill.list", "skill.proposals",
             "observe", "observe.access", "environments", "web_analysis", "important-dates", "knowledge"]
                .map(|name| json!({"op": name, "scope": scope})),
        );
        reads.extend([
            json!({"op": "run.list", "task_id": task}),
            json!({"op": "estimate.propose", "task": task}),
            json!({"op": "estimate.propose", "scope": scope, "agent": agent}),
            json!({"op": "suggestion.get", "id": format!("suggestion-{scope}")}),
            json!({"op": "workflow.get", "id": seeded.workflow}),
            json!({"op": "workflow.lint", "workflow": seeded.workflow}),
            json!({"op": "dataset", "name": format!("{scope}-set")}),
            json!({"op": "bench.runs", "dataset": format!("{scope}-set")}),
            json!({"op": "bench.run_get", "id": format!("bench-{scope}")}),
            json!({"op": "bench.plan", "dataset": format!("{scope}-set"), "agents": [format!("{scope}/{agent}")]}),
            json!({"op": "policy.control", "control": "cra/a", "scope": scope}),
            json!({"op": "policy.export", "scope": scope, "format": "md"}),
            json!({"op": "page.get", "scope": scope, "name": "x"}),
            json!({"op": "page.content", "scope": scope, "name": "x"}),
            json!({"op": "knowledge.search", "scope": scope, "text": "page"}),
        ]);
        reads
    }

    /// Rows the world above has none of, each told by something else.
    #[tokio::test]
    async fn a_row_is_told_by_its_scope_its_task_its_run_its_agent_or_what_it_holds() {
        let w = world().await;
        let kept = w.engine.kept_from(&outsiders()[0]);
        let (task, run) = (&w.secret.task.id, &w.secret.run);
        let hidden = [
            json!({"id": "finding-1", "subject": task}),
            json!({"run_id": run, "note": "x"}),
            json!({"agent": "vault/keeper#2"}),
            json!({"scope": "projects/vault"}),
            json!({"about": {"task_id": task}}),
            json!(["vault", 3]),
            json!({"name": "a group", "rows": [{"scope": "vault-inner"}]}),
        ];
        let seen = [
            json!({"id": "finding-1", "subject": w.open.task.id}),
            json!({"scope": "shop", "text": "about vault/keeper"}),
            json!({"text": "vault is private"}),
            json!(["shop", 3]),
            json!({"name": "a group", "rows": [{"scope": "shop"}]}),
            json!({"name": "an empty group", "rows": []}),
        ];
        let mut rows = json!({"rows": hidden.iter().chain(&seen).collect::<Vec<_>>()});
        let (mut named, mut ids) = (BTreeSet::new(), BTreeSet::new());
        subjects(&rows, &mut named);
        for id in named {
            if w.engine.scope_of(&id).await.unwrap().is_some_and(|scope| kept.scope(&scope).is_some()) {
                ids.insert(id);
            }
        }
        kept.take_out("", &mut rows, &ids, &mut BTreeSet::new());
        assert_eq!(rows, json!({"rows": seen}));
    }

    fn outsiders() -> [Caller; 2] {
        [agent("hq", "lead", "everything"), agent("shop", "clerk", "worker")]
    }

    fn count(text: &str, mark: &str) -> usize {
        text.to_lowercase().matches(&mark.to_lowercase()).count()
    }

    /// The point of the whole file. Nobody has to have thought of a request:
    /// whatever it answers, the mark of the private scope is not in it.
    #[tokio::test]
    async fn no_read_shows_an_agent_from_outside_anything_of_a_private_scope() {
        let w = world().await;
        let mut reads = wide_reads();
        reads.extend(narrow_reads("vault", "keeper", &w.secret));
        reads.extend(narrow_reads("vault-inner", "keeper", &w.inner));
        let ids = [&w.secret.task.id, &w.secret.run, &w.secret.workflow, &w.inner.task.id, &w.inner.run, &w.inner.workflow];

        let mut told = BTreeSet::new();
        let mut wrong = Vec::new();
        for request in &reads {
            if read(&w.engine, &Caller::Owner, request).await.is_ok_and(|text| count(&text, SECRET) > 0) {
                told.insert(request["op"].as_str().unwrap().to_string());
            }
            for caller in outsiders() {
                let text = match read(&w.engine, &caller, request).await {
                    Ok(text) | Err(text) => text,
                };
                if count(&text, SECRET) > 0 || ids.iter().any(|id| text.contains(id.as_str())) {
                    wrong.push(format!("{} reads {request}: {text:.1500}", caller.describe()));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
        // And there was something to find.
        for op in [
            "task.list", "task.get", "task.entries", "run.entries", "workflow.list", "workflow.get", "suggestions", "suggestion.get", "datasets",
            "dataset", "bench.runs", "bench.run_get", "goals", "knowledge", "knowledge.search", "operations", "occupancy", "costs",
            "site.footprint",
        ] {
            assert!(told.contains(op), "{op} tells the owner of it, so it is a test of this: {told:?}");
        }
    }

    /// What is taken out is the private scope and nothing else.
    #[tokio::test]
    async fn everything_else_reads_as_before() {
        let w = world().await;
        let mut reads = wide_reads();
        reads.extend(narrow_reads("shop", "clerk", &w.open));
        let mut wrong = Vec::new();
        for request in &reads {
            let owners = read(&w.engine, &Caller::Owner, request).await;
            for caller in outsiders() {
                match (&owners, read(&w.engine, &caller, request).await) {
                    (Ok(all), Ok(shown)) if count(&shown, OPEN) == count(all, OPEN) => {}
                    (Err(_), Err(_)) => {}
                    (all, shown) => wrong.push(format!("{} reads {request}: {shown:.1500?}\n  and the owner {all:.1500?}", caller.describe())),
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[tokio::test]
    async fn the_agents_of_a_private_scope_see_all_of_it() {
        let w = world().await;
        let mut reads = wide_reads();
        reads.extend(narrow_reads("vault", "keeper", &w.secret));
        reads.extend(narrow_reads("vault-inner", "keeper", &w.inner));
        let mut wrong = Vec::new();
        for request in &reads {
            let owners = read(&w.engine, &Caller::Owner, request).await;
            for caller in [agent("vault", "keeper", "worker"), agent("vault-inner", "keeper", "worker")] {
                let shown = read(&w.engine, &caller, request).await;
                let told = |answer: &std::result::Result<String, String>| answer.as_ref().map(|text| count(text, SECRET)).ok();
                if told(&shown) != told(&owners) {
                    wrong.push(format!("{} reads {request}: {shown:.1500?}", caller.describe()));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    /// The list above is only as good as it is long: a read added to
    /// `access.rs` is added here, or this fails.
    #[tokio::test]
    async fn every_read_there_is_is_tried_above() {
        let w = world().await;
        let tried: BTreeSet<String> = wide_reads()
            .into_iter()
            .chain(narrow_reads("vault", "keeper", &w.secret))
            .map(|asked| {
                format!("{:?}", request(&asked)).split(|c: char| !c.is_alphanumeric()).next().unwrap().to_string()
            })
            .collect();
        let source = include_str!("access.rs");
        let from = source.find("            Request::Status\n").unwrap();
        let to = from + source[from..].find("=> return Needs::Nothing").unwrap();
        let listed: BTreeSet<String> = source[from..to]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(|line| line.split("Request::").skip(1))
            .map(|rest| rest.split(|c: char| !c.is_alphanumeric()).next().unwrap().to_string())
            .collect();
        assert!(listed.len() > 60, "{listed:?}");
        // Each is refused by what it names, as the writes below are, or is
        // about the host or the caller's own session and not about a scope.
        // The events have a test of their own.
        let named = ["DependencyDocument", "DeployMirrorPlan", "EnvironmentSamples", "HarnessModels", "PolicyTemplate", "ReleaseDetail", "SkillProposal",
            "Subscribe", "Work", "WorkflowRunGet"];
        let missing: Vec<&String> = listed.iter().filter(|name| !tried.contains(*name) && !named.contains(&name.as_str())).collect();
        assert!(missing.is_empty(), "not tried: {missing:?}");
    }

    #[tokio::test]
    async fn no_role_acts_in_a_private_scope_from_outside() {
        let w = world().await;
        let (task, run) = (&w.secret.task.id, &w.secret.run);
        let asked = [
            json!({"op": "task.create", "title": "x", "scope": "vault"}),
            json!({"op": "task.create", "title": "x", "scope": "vault-inner"}),
            json!({"op": "task.create", "title": "x", "scope": "inner"}),
            json!({"op": "task.create", "title": "x", "scope": "shop", "after": [task]}),
            json!({"op": "task.update", "id": task, "patch": {"title": "x"}}),
            json!({"op": "task.run", "id": task}),
            json!({"op": "task.cancel", "id": task}),
            json!({"op": "task.delete", "id": task}),
            json!({"op": "task.close", "id": task, "reason": "completed"}),
            json!({"op": "task.answer", "id": task, "text": "yes"}),
            json!({"op": "run.answer", "id": run, "text": "yes", "reason": "x"}),
            json!({"op": "run.approve", "id": run, "reason": "x"}),
            json!({"op": "agent.start", "scope": "vault", "name": "keeper"}),
            json!({"op": "agent.stop", "id": "vault/keeper"}),
            json!({"op": "agent.input", "id": "vault/keeper#2", "text": "x"}),
            json!({"op": "agent.input", "id": "vault-inner/keeper", "text": "x"}),
            json!({"op": "agent.scale", "scope": "vault", "name": "keeper", "instances": 3}),
            json!({"op": "workflow.create", "name": "x", "scope": "vault"}),
            json!({"op": "workflow.delete", "id": w.secret.workflow}),
            json!({"op": "workflow.run", "id": w.secret.workflow}),
            json!({"op": "suggestion.dismiss", "id": "suggestion-vault", "reason": "x"}),
            json!({"op": "dataset.from_tasks", "name": "new", "task_ids": [task]}),
            json!({"op": "dataset.delete", "name": "vault-set"}),
            json!({"op": "bench.run", "dataset": "vault-set", "agents": ["shop/clerk"]}),
            json!({"op": "bench.run", "dataset": "shop-set", "agents": ["vault/keeper"]}),
            json!({"op": "bench.cancel", "id": "bench-vault"}),
            json!({"op": "policy.withdraw", "id": "signed-vault"}),
            json!({"op": "goals.checkin", "kr": "vault-goal/kr", "value": 1.0, "confidence": 5}),
            json!({"op": "intake.add", "title": "x", "instructions": "x", "scope": "vault"}),
            json!({"op": "knowledge.add", "scope": "vault", "sources": []}),
            json!({"op": "policy.export", "format": "md"}),
        ];
        let lead = agent("hq", "lead", "everything");
        let mut wrong = Vec::new();
        for asked in asked {
            let request = request(&asked);
            match w.engine.check(&lead, &request).await {
                Err(refused) if refused.to_string().contains("is private") && !refused.to_string().contains(SECRET) => {}
                other => wrong.push(format!("{request:?}: {other:?}")),
            }
            assert!(w.engine.check(&Caller::Owner, &request).await.is_ok());
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));

        // The same role, wherever it is not private.
        for asked in [
            json!({"op": "task.create", "title": "x", "scope": "shop"}),
            json!({"op": "task.create", "title": "vault/keeper", "instructions": w.secret.task.id, "scope": "shop"}),
            json!({"op": "task.answer", "id": w.open.task.id, "text": "yes"}),
            json!({"op": "task.cancel", "id": w.open.task.id}),
            json!({"op": "agent.input", "id": "shop/clerk", "text": "x"}),
            json!({"op": "workflow.run", "id": w.open.workflow}),
            json!({"op": "dataset.delete", "name": "shop-set"}),
            json!({"op": "goals.checkin", "kr": "shop-goal/kr", "value": 1.0, "confidence": 5}),
            json!({"op": "policy.withdraw", "id": "signed-shop"}),
        ] {
            let request = request(&asked);
            let asked = w.engine.check(&lead, &request).await;
            assert!(asked.is_ok(), "{request:?}: {asked:?}");
        }

        // And the scope's own agents, as far as their role goes.
        let inside = agent("vault", "keeper", "foreman");
        let cancel = |id: &str| request(&json!({"op": "task.cancel", "id": id}));
        assert!(w.engine.check(&inside, &cancel(task)).await.is_ok());
        assert!(w.engine.check(&inside, &cancel(&w.open.task.id)).await.is_err());
    }

    #[tokio::test]
    async fn bringing_every_agent_onto_a_new_harness_reaches_the_private_ones_too() {
        let w = world().await;
        w.engine.l4.store.put_agent(&standing("vault", "keeper")).await.unwrap();
        let restart = request(&json!({"op": "agent.restart", "id": "vault/keeper"}));
        assert!(w.engine.check(&agent("hq", "lead", "everything"), &restart).await.is_ok());
        assert!(w.engine.check(&agent("shop", "clerk", "everything"), &restart).await.is_err(), "only the instance's own scope");
    }

    fn standing(scope: &str, name: &str) -> factory_core::agent::AgentSession {
        serde_json::from_value(json!({
            "id": format!("{scope}/{name}"), "name": name, "scope": scope, "agent": "shell", "runtime": "herdr", "lifetime": "permanent",
            "role": "worker", "state": "gone", "error": format!("{SECRET} went wrong"), "started_at": "2026-12-01T00:00:00Z",
            "last_seen_at": "2026-12-01T00:00:00Z"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn the_roster_says_who_is_in_a_private_scope_and_not_what_they_do() {
        let w = world().await;
        w.engine.l4.store.put_agent(&standing("vault", "keeper")).await.unwrap();
        let agents = json!({"op": "agents"});
        let all = read(&w.engine, &Caller::Owner, &agents).await.unwrap();
        assert!(all.contains(SECRET));
        let shown = read(&w.engine, &agent("shop", "clerk", "worker"), &agents).await.unwrap();
        assert!(!shown.contains(SECRET), "{shown}");
        let shown: Value = serde_json::from_str(&shown).unwrap();
        let all: Value = serde_json::from_str(&all).unwrap();
        let named = |rows: &Value, name: &str| rows.as_array().unwrap().iter().find(|row| row["name"] == name).unwrap().clone();
        let vault = named(&shown["scopes"], "vault");
        assert_eq!(vault["private"], json!(true));
        let (keeper, owners) = (named(&vault["agents"], "keeper"), named(&named(&all["scopes"], "vault")["agents"], "keeper"));
        for what in ["state", "harness", "role", "lifetime"] {
            assert_eq!(keeper[what], owners[what], "{what}");
        }
        assert_eq!(named(&shown["scopes"], "vault-inner")["private"], json!(true), "with the scope above it");
        assert!(named(&shown["scopes"], "shop").get("private").is_none());
    }

    #[tokio::test]
    async fn an_event_about_a_private_scope_reaches_its_own_agents_alone() {
        let w = world().await;
        let run = |id: String| {
            let store = w.engine.l4.store.clone();
            async move { store.get_run(&id).await.unwrap().unwrap() }
        };
        let entry = TaskEntry::new("agent", "progress", SECRET);
        let hidden = [
            Event::TaskUpdated { task: w.secret.task.clone() },
            Event::RunUpdated { run: run(w.secret.run.clone()).await },
            Event::TaskEntry { id: w.inner.task.id.clone(), entry: entry.clone() },
            Event::AgentUpdated { agent: standing("vault", "keeper") },
            Event::AgentRemoved { id: "vault/keeper".into() },
            Event::DashboardChanged { scope: "vault".into() },
        ];
        let shown = [
            Event::TaskUpdated { task: w.open.task.clone() },
            Event::RunUpdated { run: run(w.open.run.clone()).await },
            Event::TaskEntry { id: w.open.task.id.clone(), entry },
            Event::DashboardChanged { scope: "shop".into() },
            Event::SessionsObserved { at: chrono::Utc::now() },
        ];
        let inside = agent("vault", "keeper", "worker");
        for event in hidden {
            for caller in outsiders() {
                let passed = w.engine.shown_to(&caller, Payload::Event { event: event.clone() }).await;
                assert!(passed.is_err(), "{}: {event:?}", caller.describe());
            }
            assert!(w.engine.shown_to(&inside, Payload::Event { event: event.clone() }).await.is_ok(), "{event:?}");
        }
        for event in shown {
            for caller in outsiders() {
                let passed = w.engine.shown_to(&caller, Payload::Event { event: event.clone() }).await;
                assert!(passed.is_ok(), "{}: {event:?}", caller.describe());
            }
        }
    }

    #[tokio::test]
    async fn a_private_scope_is_kept_from_the_orchestrator_and_one_without_a_mark_is_not() {
        let w = world().await;
        let factory = w.engine.factory_snapshot();
        assert_eq!(factory.kept_from_orchestrator(), ["vault", "vault-inner"]);
        assert!(factory.kept_from(Some("vault-inner")).is_empty(), "below it is inside");
        assert_eq!(factory.kept_from(None).len(), 2);
    }
}
