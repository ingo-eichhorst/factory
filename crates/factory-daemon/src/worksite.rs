//! What L4 tells the site plan (#413): how much is open in each scope, the
//! runs that are open or only just ended, which scope asked for each, and
//! which folders a run's worktree has changed. `site.rs` calls
//! `Engine::worksite` once per request and reads nothing of L4's itself.
//!
//! Everything is read live. Where nothing is on record the answer is absent --
//! no requester, no changes -- and never a guess: nothing here looks at a
//! terminal.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use factory_core::error::Result;
use factory_core::protocol::{ChangedFolder, RunChanges, SiteRun};
use factory_core::run::{Run, RunStatus, Trigger};
use factory_core::task::{Task, TaskEntry, TaskStatus};

use crate::engine::Engine;
use crate::l4_service::L4Service;
use crate::operations::RUN_REQUESTED_KIND;
use crate::site::{ROOT_FILES_AREA, SKIP};
use crate::worktree;

/// The journal kind written when an agent creates a task, so that a run nobody
/// asked for by hand can still be traced to the scope that wanted the work.
pub(crate) const CREATED_BY_KIND: &str = "created_by";

/// How long a run stays on the plan after it ended.
const ENDED_FOR: chrono::Duration = chrono::Duration::minutes(5);
/// All of git's work for one worktree. Past this the answer is "not recorded".
const GIT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long one worktree's answer stands. The page asks on every event.
const CHANGES_TTL: Duration = Duration::from_secs(10);
/// How many changed files are asked for their modification time. Every file
/// is counted; a checkout that changed more than this dates its folders from
/// the first of them.
const STAT_CAP: usize = 5_000;

/// Open work in one scope, as counts.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Open {
    pub active_runs: u32,
    pub blocked_runs: u32,
    pub queued_tasks: u32,
    pub live_agents: u32,
    pub failed_agents: u32,
}

pub(crate) struct Worksite {
    pub open: BTreeMap<String, Open>,
    pub runs: Vec<SiteRun>,
}

impl Engine {
    pub(crate) async fn worksite(&self) -> Result<Worksite> {
        self.l4_service().worksite().await
    }
}

impl L4Service<'_> {
    async fn worksite(&self) -> Result<Worksite> {
        let factory = self.wiring.snapshot();
        let tasks = self.state.store.list(&Default::default()).await?;
        let by_id: HashMap<&str, &Task> = tasks.iter().map(|t| (t.id.as_str(), t)).collect();
        let mut open: BTreeMap<String, Open> = BTreeMap::new();

        let active = self.state.store.active_runs().await?;
        for run in &active {
            // The task is gone: the run has no hall to stand in.
            let Some(task) = by_id.get(run.task_id.as_str()) else {
                continue;
            };
            let counts = open
                .entry(factory.canonical_scope_name(&task.scope))
                .or_default();
            counts.active_runs += 1;
            if run.status == RunStatus::Blocked {
                counts.blocked_runs += 1;
            }
        }
        for task in tasks.iter().filter(|t| t.status == TaskStatus::Pending) {
            open.entry(factory.canonical_scope_name(&task.scope))
                .or_default()
                .queued_tasks += 1;
        }
        for agent in self.state.store.agents().await? {
            let counts = open
                .entry(factory.canonical_scope_name(&agent.scope))
                .or_default();
            if agent.state.is_live() {
                counts.live_agents += 1;
            } else if agent.declared && agent.error.is_some() {
                counts.failed_agents += 1;
            }
        }

        // Open runs first, then the ones that ended a moment ago.
        let now = Utc::now();
        let open_ids: HashSet<String> = active.iter().map(|r| r.id.clone()).collect();
        let mut ended = self.state.store.runs_between(now - ENDED_FOR, now).await?;
        ended.retain(|r| {
            !open_ids.contains(&r.id) && r.ended_at.is_some_and(|at| at >= now - ENDED_FOR)
        });
        self.state
            .changes
            .lock()
            .unwrap()
            .retain(|id, _| open_ids.contains(id));

        let changes = futures_util::future::join_all(active.iter().map(|run| {
            let scope_path = by_id
                .get(run.task_id.as_str())
                .and_then(|task| factory.scope_path(&task.scope).ok());
            self.run_changes(run, scope_path)
        }))
        .await;

        let mut runs = Vec::new();
        let ended_changes = ended.iter().map(|_| None);
        for (run, changes) in active
            .iter()
            .zip(changes)
            .chain(ended.iter().zip(ended_changes))
        {
            let Some(task) = by_id.get(run.task_id.as_str()) else {
                continue;
            };
            let own = self.state.store.task_own_entries(&task.id, 200).await?;
            runs.push(SiteRun {
                run_id: run.id.clone(),
                task_id: task.id.clone(),
                task_title: task.title.clone(),
                scope: factory.canonical_scope_name(&task.scope),
                agent: run.agent.clone(),
                status: run.status,
                trigger: run.trigger.as_str().to_string(),
                started_at: run.started_at,
                ended_at: run.ended_at,
                requested_by: requester(run, task, &own, &by_id)
                    .map(|scope| factory.canonical_scope_name(&scope)),
                changes,
            });
        }
        Ok(Worksite { open, runs })
    }

    /// The folders one open run has changed, from the cache when it is fresh.
    async fn run_changes(&self, run: &Run, scope_path: Option<PathBuf>) -> Option<RunChanges> {
        let root = PathBuf::from(run.worktree_path.as_deref()?);
        let branch = run.worktree_branch.as_deref()?;
        if let Some((at, changes)) = self.state.changes.lock().unwrap().get(&run.id) {
            if at.elapsed() < CHANGES_TTL {
                return changes.clone();
            }
        }
        let scope_path = scope_path?;
        let changes = tokio::time::timeout(GIT_TIMEOUT, async {
            let prefix = worktree::scope_prefix(&scope_path).await.ok()?;
            worktree_changes(&root, branch, &prefix).await
        })
        .await
        .ok()
        .flatten();
        self.state
            .changes
            .lock()
            .unwrap()
            .insert(run.id.clone(), (Instant::now(), changes.clone()));
        changes
    }
}

/// The scope that asked for this run. A person, a schedule and a retry answer
/// `None`: on the plan they all come in through the main gate.
fn requester(
    run: &Run,
    task: &Task,
    own: &[TaskEntry],
    tasks: &HashMap<&str, &Task>,
) -> Option<String> {
    let text =
        |entry: &TaskEntry, key: &str| entry.data.as_ref()?.get(key)?.as_str().map(str::to_string);
    // `run_requested` carries the run's `queued_at`, which is what ties the
    // ask to this run rather than to an earlier attempt.
    let asked = run.queued_at.and_then(|queued| {
        own.iter().rev().find(|e| {
            e.kind == RUN_REQUESTED_KIND
                && text(e, "queued_at").and_then(|at| at.parse::<DateTime<Utc>>().ok())
                    == Some(queued)
        })
    });
    if let Some(entry) = asked {
        if entry.source != "agent" {
            return None;
        }
        // Entries from before `by_scope` say it only in words:
        // `<agent> (<role>) in <scope>`.
        return text(entry, "by_scope").or_else(|| {
            text(entry, "by")
                .and_then(|by| by.split_once(") in ").map(|(_, scope)| scope.to_string()))
        });
    }
    match run.trigger {
        Trigger::Dependency | Trigger::Workflow => task
            .depends_on
            .iter()
            .chain(task.after.iter().flatten())
            .filter_map(|id| tasks.get(id.as_str()))
            // The one that finished last is the one that let this go.
            .max_by_key(|upstream| upstream.updated_at)
            .map(|upstream| upstream.scope.clone()),
        Trigger::Agent | Trigger::Manual => own
            .iter()
            .find(|e| e.kind == CREATED_BY_KIND)
            .and_then(|e| text(e, "by_scope")),
        // Nobody sent for direct work: it was typed into a conversation.
        Trigger::Schedule | Trigger::Retry | Trigger::Bench | Trigger::Direct => None,
    }
}

/// `git` in a worktree, taking no lock an agent working there could trip over.
/// `None` on any failure.
async fn git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = tokio::process::Command::new("git")
        .arg("--no-optional-locks")
        .args(["-c", "core.fsmonitor=false"])
        .arg("-C")
        .arg(root)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        // A timed-out question is not left running.
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    output.status.success().then_some(output.stdout)
}

/// The commit a run's own changes are counted from. Normally where its branch
/// was cut. An agent that merges the default branch in, or rebases onto it,
/// moves past that: everything others landed would count as the run's work,
/// so then the merge base with the default branch is taken instead.
async fn diff_base(root: &Path, branch: &str) -> Option<String> {
    // The oldest reflog entry of the branch is the commit it was created at.
    let reference = format!("refs/heads/{branch}");
    let log = git(root, &["reflog", "show", "--format=%H", &reference]).await?;
    let cut = String::from_utf8(log).ok()?.lines().last()?.to_string();
    let Some(shared) = shared_with_default(root).await else {
        return Some(cut);
    };
    let newer = shared != cut && is_ancestor(root, &cut, &shared).await;
    Some(if newer || !is_ancestor(root, &cut, "HEAD").await {
        shared
    } else {
        cut
    })
}

async fn is_ancestor(root: &Path, older: &str, newer: &str) -> bool {
    git(root, &["merge-base", "--is-ancestor", older, newer])
        .await
        .is_some()
}

/// The merge base of HEAD and the remote's default branch. A repository with
/// no remote has only its local `main` or `master` to compare with.
async fn shared_with_default(root: &Path) -> Option<String> {
    for name in [
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
        "refs/remotes/origin/master",
        "refs/heads/main",
        "refs/heads/master",
    ] {
        if let Some(out) = git(root, &["merge-base", "HEAD", name]).await {
            return Some(String::from_utf8(out).ok()?.trim().to_string());
        }
    }
    None
}

/// What a worktree changed since `diff_base`: committed, uncommitted and
/// untracked (not ignored), under the scope's own folder only.
async fn worktree_changes(root: &Path, branch: &str, prefix: &Path) -> Option<RunChanges> {
    let base = diff_base(root, branch).await?;
    let spec = if prefix.as_os_str().is_empty() {
        ".".to_string()
    } else {
        prefix.to_string_lossy().into_owned()
    };
    // `-z`: names as they are on disk, never quoted. A rename is listed once,
    // under its new name.
    let mut names = git(
        root,
        &["diff", "--name-only", "-z", "-M", &base, "--", &spec],
    )
    .await?;
    names.extend(
        git(
            root,
            &[
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                &spec,
            ],
        )
        .await?,
    );

    let root = root.to_path_buf();
    let prefix = prefix.to_path_buf();
    tokio::task::spawn_blocking(move || folders_of(&root, &prefix, &names))
        .await
        .ok()
}

fn folders_of(root: &Path, prefix: &Path, names: &[u8]) -> RunChanges {
    let mut seen: HashSet<&[u8]> = HashSet::new();
    let mut folders: BTreeMap<String, (u64, Option<DateTime<Utc>>)> = BTreeMap::new();
    let mut asked = 0usize;
    for name in names.split(|b| *b == 0).filter(|name| !name.is_empty()) {
        if !seen.insert(name) {
            continue;
        }
        let path = PathBuf::from(String::from_utf8_lossy(name).into_owned());
        let Ok(inside) = path.strip_prefix(prefix) else {
            continue;
        };
        let mut parts = inside.components();
        let Some(first) = parts.next() else { continue };
        let first = first.as_os_str().to_string_lossy().into_owned();
        if SKIP.iter().any(|skipped| first == *skipped) {
            continue;
        }
        let folder = if parts.next().is_some() {
            first
        } else {
            ROOT_FILES_AREA.to_string()
        };
        let entry = folders.entry(folder).or_default();
        entry.0 += 1;
        if asked < STAT_CAP {
            asked += 1;
            let modified = std::fs::symlink_metadata(root.join(&path))
                .and_then(|m| m.modified())
                .ok();
            entry.1 = entry.1.max(modified.map(DateTime::<Utc>::from));
        }
    }
    let mut folders: Vec<ChangedFolder> = folders
        .into_iter()
        .map(|(name, (files, changed_at))| ChangedFolder {
            name,
            files,
            changed_at,
        })
        .collect();
    folders.sort_by(|a, b| {
        b.changed_at
            .cmp(&a.changed_at)
            .then_with(|| a.name.cmp(&b.name))
    });
    RunChanges { folders }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
            .args(args)
            .output()
            .unwrap()
            .status;
        assert!(status.success(), "git {args:?}");
    }

    fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Committed, renamed, uncommitted and untracked files of a scope that is
    /// a subfolder of its repository; ignored files and the neighbours of the
    /// scope are left out.
    #[tokio::test]
    async fn a_worktree_says_which_folders_it_changed() {
        let base = std::env::temp_dir().join(format!("factory-worksite-{}", uuid::Uuid::new_v4()));
        let repo = base.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, ".gitignore", "*.log\n");
        write(&repo, "app/src/a.rs", "a");
        write(
            &repo,
            "app/docs/old name.md",
            "a document long enough to be seen as the same one",
        );
        write(&repo, "app/web/w.js", "w");
        write(&repo, "other/o.rs", "o");
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-qm", "base"]);
        let tree = base.join("tree");
        run_git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "task",
                tree.to_str().unwrap(),
            ],
        );

        let prefix = Path::new("app");
        let quiet = worktree_changes(&tree, "task", prefix).await.unwrap();
        assert_eq!(
            quiet.folders,
            vec![],
            "nothing changed is an answer, not unknown"
        );

        run_git(
            &tree,
            &["mv", "app/docs/old name.md", "app/docs/new \"name\".md"],
        );
        run_git(&tree, &["commit", "-qm", "rename"]);
        write(&tree, "app/src/a.rs", "changed");
        write(&tree, "app/tests/new.rs", "new");
        write(&tree, "app/readme.md", "loose");
        write(&tree, "app/web/ignored.log", "x");
        write(&tree, "other/o.rs", "changed");

        let changes = worktree_changes(&tree, "task", prefix).await.unwrap();
        let mut got: Vec<(&str, u64)> = changes
            .folders
            .iter()
            .map(|f| (f.name.as_str(), f.files))
            .collect();
        got.sort();
        assert_eq!(
            got,
            vec![("(files)", 1), ("docs", 1), ("src", 1), ("tests", 1)]
        );
        assert!(changes.folders.iter().all(|f| f.changed_at.is_some()));

        assert!(worktree_changes(&tree, "no-such-branch", prefix)
            .await
            .is_none());
        assert!(worktree_changes(&base.join("gone"), "task", prefix)
            .await
            .is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    fn task(id: &str, scope: &str, extra: serde_json::Value) -> Task {
        let mut value = serde_json::json!({
            "id": id, "title": id, "instructions": "", "scope": scope, "agent": "shell", "runtime": "herdr",
            "status": "running", "created_at": "2030-01-01T00:00:00Z", "updated_at": "2030-01-01T00:00:00Z",
        });
        value
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(value).unwrap()
    }

    fn run(trigger: &str) -> Run {
        serde_json::from_value(serde_json::json!({
            "id": "r", "task_id": "t", "attempt": 1, "status": "running", "trigger": trigger, "agent": "shell",
            "runtime": "herdr", "started_at": "2030-01-01T00:00:00Z", "queued_at": "2030-01-01T00:00:00Z",
        }))
        .unwrap()
    }

    fn asked(source: &str, data: serde_json::Value) -> TaskEntry {
        TaskEntry::new(source, RUN_REQUESTED_KIND, "run requested").with_data(data)
    }

    #[test]
    fn who_asked_is_read_from_the_record_and_otherwise_left_unknown() {
        let upstream = task("up", "research", serde_json::json!({}));
        let t = task("t", "build", serde_json::json!({ "depends_on": ["up"] }));
        let tasks: HashMap<&str, &Task> = [("up", &upstream), ("t", &t)].into();
        let ask = |trigger: &str, own: &[TaskEntry]| requester(&run(trigger), &t, own, &tasks);
        let at = "2030-01-01T00:00:00Z";

        let new = asked(
            "agent",
            serde_json::json!({ "queued_at": at, "by_scope": "sales" }),
        );
        assert_eq!(ask("manual", &[new]).as_deref(), Some("sales"));
        let old = asked(
            "agent",
            serde_json::json!({ "queued_at": at, "by": "bot (worker) in company/sales" }),
        );
        assert_eq!(ask("manual", &[old]).as_deref(), Some("company/sales"));
        let owner = asked("owner", serde_json::json!({ "queued_at": at }));
        let creator = TaskEntry::new("agent", CREATED_BY_KIND, "c")
            .with_data(serde_json::json!({ "by_scope": "ops" }));
        assert_eq!(
            ask("manual", &[creator.clone(), owner]),
            None,
            "a person asked, whoever wrote the task"
        );
        // An ask for another attempt does not count for this one.
        let other = asked(
            "agent",
            serde_json::json!({ "queued_at": "2029-01-01T00:00:00Z", "by_scope": "x" }),
        );
        assert_eq!(
            ask("manual", &[other, creator.clone()]).as_deref(),
            Some("ops")
        );
        assert_eq!(ask("dependency", &[]).as_deref(), Some("research"));
        assert_eq!(ask("workflow", &[]).as_deref(), Some("research"));
        assert_eq!(ask("schedule", &[creator]), None);
        assert_eq!(ask("manual", &[]), None);
    }

    /// A run that merges the default branch in, or rebases onto it, has not
    /// thereby changed everything others landed there.
    #[tokio::test]
    async fn a_merge_or_rebase_of_the_default_branch_is_not_the_runs_work() {
        for how in ["merge", "rebase"] {
            let base = std::env::temp_dir().join(format!("factory-worksite-{}", uuid::Uuid::new_v4()));
            let origin = base.join("origin");
            std::fs::create_dir_all(&origin).unwrap();
            run_git(&origin, &["init", "-q", "-b", "main"]);
            write(&origin, "src/a.rs", "a");
            run_git(&origin, &["add", "."]);
            run_git(&origin, &["commit", "-qm", "base"]);
            let repo = base.join("repo");
            run_git(&base, &["clone", "-q", origin.to_str().unwrap(), "repo"]);
            run_git(&repo, &["config", "user.email", "t@example.com"]);
            run_git(&repo, &["config", "user.name", "t"]);
            let tree = base.join("tree");
            run_git(&repo, &["worktree", "add", "-q", "-b", "task", tree.to_str().unwrap()]);
            write(&tree, "mine/m.rs", "mine");
            run_git(&tree, &["add", "."]);
            run_git(&tree, &["commit", "-qm", "mine"]);
            write(&origin, "theirs/t.rs", "theirs");
            run_git(&origin, &["add", "."]);
            run_git(&origin, &["commit", "-qm", "theirs"]);
            run_git(&repo, &["fetch", "-q"]);

            let names = |changes: RunChanges| {
                changes.folders.into_iter().map(|f| f.name).collect::<Vec<_>>()
            };
            // Fetched but not taken in: still only the run's own.
            let before = worktree_changes(&tree, "task", Path::new("")).await.unwrap();
            assert_eq!(names(before), ["mine"], "{how}");
            if how == "merge" {
                run_git(&tree, &["merge", "-q", "--no-edit", "origin/main"]);
            } else {
                run_git(&tree, &["rebase", "-q", "origin/main"]);
            }
            let after = worktree_changes(&tree, "task", Path::new("")).await.unwrap();
            assert_eq!(names(after), ["mine"], "{how}");
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}
