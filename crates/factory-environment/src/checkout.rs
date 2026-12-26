//! The host checkout a sandboxed run is uploaded from: brought level with its
//! upstream before the upload and again after the run (`openshell.fast_forward`),
//! and held still while it is being read.
//!
//! Never forced, and never a reason not to start a run: whatever stands in the
//! way is an `Err` with the reason, for the run's journal, and the checkout is
//! left exactly as it was.

use crate::sandbox_runtime::clean;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::{OwnedRwLockReadGuard, RwLock};

/// A question git answers from the disk.
const LOCAL: Duration = Duration::from_secs(30);
/// How long a git told to stop gets to take its lock files with it.
const GRACE: Duration = Duration::from_secs(5);

/// How long one fast-forward may take, and what git may start on the side.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Pace {
    /// Everything that needs the network, together.
    fetch: Duration,
    /// The merge: local, since what it writes was fetched before it.
    merge: Duration,
    /// Whether git may leave its housekeeping running afterwards. It repacks
    /// `.git`, so not when `.git` is about to be read.
    maintenance: bool,
}

/// A dispatch is waiting. A fetch that takes longer than this is left to the
/// one after the run.
pub(crate) const BEFORE_UPLOAD: Pace =
    Pace { fetch: Duration::from_secs(60), merge: LOCAL, maintenance: false };
/// Nobody is waiting.
pub(crate) const AFTER_RUN: Pace =
    Pace { fetch: Duration::from_secs(10 * 60), merge: LOCAL, maintenance: true };

/// One lock per checkout. Uploads share it and a fast-forward has it alone,
/// so no sandbox is given half of one commit and half of the next, or a
/// `.git` whose branches name objects it was read too early to contain.
static CHECKOUTS: Mutex<BTreeMap<PathBuf, Weak<RwLock<()>>>> = Mutex::new(BTreeMap::new());

fn lock_of(cwd: &Path) -> Arc<RwLock<()>> {
    let key = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let mut locks = CHECKOUTS.lock().unwrap_or_else(|p| p.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(RwLock::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

/// Hold `cwd` still while it is uploaded. Waits for a fast-forward another
/// run has under way, for as long as one before an upload can take; past that
/// the upload goes ahead without the hold rather than keep the run waiting.
pub(crate) async fn hold(cwd: &Path) -> Option<OwnedRwLockReadGuard<()>> {
    let longest = BEFORE_UPLOAD.fetch + BEFORE_UPLOAD.merge;
    tokio::time::timeout(longest, lock_of(cwd).read_owned()).await.ok()
}

/// The commit `cwd` is at, in full. `None` when it is not a git checkout.
pub(crate) async fn head(cwd: &Path) -> Option<String> {
    let git = Git { cwd, pace: &BEFORE_UPLOAD };
    git.ask("reading HEAD", &["rev-parse", "--verify", "--quiet", "HEAD"]).await.ok()
}

/// `git fetch` then `git merge --ff-only` to the branch's upstream. `Ok` says
/// where the checkout is now, `Err` why it was not moved. Never waits for
/// another run that is using the checkout: one being uploaded from it levelled
/// it just before, and one moving it is doing this very thing.
pub(crate) async fn fast_forward(cwd: &Path, pace: &Pace) -> Result<String, String> {
    let lock = lock_of(cwd);
    let moved = match lock.try_write() {
        Ok(_alone) => catch_up(&Git { cwd, pace }).await,
        Err(_) => Err("another run is being uploaded from this checkout, or is fast-forwarding it".into()),
    };
    moved.map_err(|reason| format!("not fast-forwarded: {reason}"))
}

async fn catch_up(git: &Git<'_>) -> Result<String, String> {
    let place = git.cwd.display();
    let branch = git.ask("no branch is checked out", &["symbolic-ref", "HEAD"]).await?;
    // Asked before the fetch: a run's own branch has no upstream, and there
    // is nothing to go to the network for.
    let remote = git
        .ask("reading the upstream", &["for-each-ref", "--format=%(upstream:remotename)", &branch])
        .await?;
    if remote.is_empty() {
        return Err(format!("{} has no upstream", branch.trim_start_matches("refs/heads/")));
    }
    let deadline = tokio::time::Instant::now() + git.pace.fetch;
    git.run("git fetch failed", &["fetch", "--quiet"], None, git.pace.fetch).await?;

    let before = git.ask("reading HEAD", &["rev-parse", "--verify", "HEAD"]).await?;
    let target = git.ask("reading the upstream", &["rev-parse", "--verify", "@{u}^{commit}"]).await?;
    if before != target {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        fetch_missing_files(git, &remote, &before, &target, left).await?;
    }
    let merged = git
        .run("git merge failed", &["merge", "--quiet", "--ff-only", &target], None, git.pace.merge)
        .await;
    let after = git.ask("reading HEAD", &["rev-parse", "--verify", "HEAD"]).await?;
    let at = git.ask("reading HEAD", &["rev-parse", "--short", "HEAD"]).await?;
    match merged {
        // A hook of the repository's own can fail or hang after the move.
        Err(reason) if after != before => Ok(format!("fast-forwarded {place} to its upstream ({at}), but {reason}")),
        Err(reason) => Err(reason),
        Ok(_) if after != before => Ok(format!("fast-forwarded {place} to its upstream ({at})")),
        Ok(_) => Ok(format!("{place} is already level with its upstream ({at})")),
    }
}

/// In a partial clone (`--filter=blob:none`) the fetch brings commits without
/// the files in them, and the merge asks the remote for those itself -- after
/// it has deleted the files the new commit drops. Cut off there, by the
/// network or by a deadline, it leaves the checkout with files missing. So
/// what the merge will write is fetched first, in one request, and the merge
/// needs nothing but the disk. A complete clone is missing nothing and asks
/// for nothing.
async fn fetch_missing_files(git: &Git<'_>, remote: &str, before: &str, target: &str, left: Duration) -> Result<(), String> {
    let what = "listing the files to fetch";
    let changed = git
        .ask(what, &["diff-tree", "-r", "-z", "--no-renames", "--diff-filter=d", before, target])
        .await?;
    // `:<mode> <mode> <old> <new> <status>`, then the path, each NUL-ended.
    // A submodule (160000) is a commit of another repository.
    let mut fields = changed.split('\0');
    let mut files: Vec<(&str, &str)> = Vec::new();
    while let (Some(meta), Some(path)) = (fields.next(), fields.next()) {
        let words: Vec<&str> = meta.split(' ').collect();
        if let [_, mode, _, object, _] = words[..] {
            if mode != "160000" {
                files.push((object, path));
            }
        }
    }
    let lines = |objects: &mut dyn Iterator<Item = &str>| objects.map(|o| format!("{o}\n")).collect::<String>();
    let known = git
        .run(what, &["cat-file", "--batch-check"], Some(lines(&mut files.iter().map(|(object, _)| *object))), LOCAL)
        .await?;
    let missing: std::collections::BTreeSet<&str> =
        known.lines().filter_map(|line| line.strip_suffix(" missing")).collect();
    files.retain(|(object, _)| missing.contains(object));
    if files.is_empty() {
        return Ok(());
    }
    // A sparse checkout writes only what is inside it, and the rest can be
    // most of the repository.
    if git.ask(what, &["config", "--type=bool", "--get", "core.sparseCheckout"]).await.is_ok_and(|v| v == "true") {
        let paths: String = files.iter().map(|(_, path)| format!("{path}\0")).collect();
        let inside = git.run(what, &["sparse-checkout", "check-rules", "-z"], Some(paths), LOCAL).await?;
        let inside: std::collections::BTreeSet<&str> = inside.split('\0').collect();
        files.retain(|(_, path)| inside.contains(path));
    }
    if files.is_empty() {
        return Ok(());
    }
    // How git itself fetches what a partial clone lacks.
    git.run(
        "fetching the new commit's files failed",
        &[
            "-c", "fetch.negotiationAlgorithm=noop", "fetch", "--quiet", "--no-tags", "--no-write-fetch-head",
            "--recurse-submodules=no", "--filter=blob:none", "--stdin", remote,
        ],
        Some(lines(&mut files.iter().map(|(object, _)| *object))),
        left,
    )
    .await
    .map(|_| ())
}

struct Git<'a> {
    cwd: &'a Path,
    pace: &'a Pace,
}

impl Git<'_> {
    /// One short answer off the disk.
    async fn ask(&self, what: &str, args: &[&str]) -> Result<String, String> {
        self.run(what, args, None, LOCAL).await.map(|out| out.trim().to_string())
    }

    /// One git command in a process group of its own, with a deadline. Its
    /// stdout, or a reason that starts with `what`.
    async fn run(&self, what: &str, args: &[&str], input: Option<String>, limit: Duration) -> Result<String, String> {
        let mut command = Command::new("git");
        command.arg("-C").arg(self.cwd);
        if !self.pace.maintenance {
            command.args(["-c", "maintenance.auto=false"]);
        }
        let mut child = command
            .args(args)
            // Nobody is there to type a password.
            .env("GIT_TERMINAL_PROMPT", "0")
            // Asking which objects are missing must not fetch them one by one.
            .envs((args.first() == Some(&"cat-file")).then_some(("GIT_NO_LAZY_FETCH", "1")))
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{what}: could not run git: {e}"))?;
        let mut group = Group(child.id().and_then(|id| i32::try_from(id).ok()));
        let stdin = child.stdin.take();
        let work = async {
            let feed = async {
                if let (Some(mut stdin), Some(input)) = (stdin, input) {
                    // A git that stopped reading says why on stderr.
                    let _ = stdin.write_all(input.as_bytes()).await;
                }
            };
            tokio::join!(feed, child.wait_with_output()).1
        };
        tokio::pin!(work);
        let Ok(output) = tokio::time::timeout(limit, &mut work).await else {
            group.signal(libc::SIGTERM);
            if tokio::time::timeout(GRACE, &mut work).await.is_err() {
                group.signal(libc::SIGKILL);
                let _ = tokio::time::timeout(GRACE, &mut work).await;
            }
            group.0 = None;
            return Err(format!("{what}: it did not finish within {}s", limit.as_secs()));
        };
        group.0 = None;
        let output = output.map_err(|e| format!("{what}: {e}"))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        let reason = clean(&String::from_utf8_lossy(&output.stderr));
        Err(if reason.is_empty() { format!("{what} ({})", output.status) } else { format!("{what}: {reason}") })
    }
}

/// A running git and everything it started: the transport helper, the
/// unpacker, a hook. Asked to stop with SIGTERM, on which git removes the
/// lock files it holds; SIGKILL, which is all `kill_on_drop` has, leaves an
/// `index.lock` that every later git command in the checkout fails on. Asked
/// on drop too, so a dispatch that is given up leaves nothing behind either.
struct Group(Option<i32>);

impl Group {
    fn signal(&self, signal: i32) {
        if let Some(pid) = self.0 {
            // SAFETY: the process group created for this exact child.
            unsafe {
                libc::killpg(pid, signal);
            }
        }
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(libc::SIGTERM);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sh(cwd: &Path, script: &str) -> String {
        let out = std::process::Command::new("/bin/sh")
            .args(["-ec", script])
            .current_dir(cwd)
            .envs([
                ("GIT_AUTHOR_NAME", "a"), ("GIT_AUTHOR_EMAIL", "a@example.com"),
                ("GIT_COMMITTER_NAME", "a"), ("GIT_COMMITTER_EMAIL", "a@example.com"),
            ])
            .output()
            .unwrap();
        assert!(out.status.success(), "{script}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// An upstream one commit ahead of `host`, a clone made with `clone`'s
    /// extra words. The new commit changes `in/kept`, adds `in/new`, drops
    /// `in/dropped` and changes `out/side`.
    fn behind(clone: &str) -> (Dir, PathBuf) {
        let dir = Dir(std::env::temp_dir().join(format!("factory-checkout-{}", uuid::Uuid::new_v4())));
        std::fs::create_dir_all(&dir.0).unwrap();
        sh(&dir.0, &format!(
            "git init -q --bare -b main origin.git
             git -C origin.git config uploadpack.allowFilter true
             git -C origin.git config uploadpack.allowAnySHA1InWant true
             git init -q -b main work && cd work && git remote add origin ../origin.git
             mkdir in out && echo 1 > in/kept && echo 1 > in/dropped && echo 1 > out/side
             git add . && git commit -q -m one && git push -q origin main && cd ..
             git clone -q {clone} \"file://$PWD/origin.git\" host
             cd work && echo 2 > in/kept && echo new > in/new && git rm -q in/dropped && echo side > out/side
             git add . && git commit -q -m two && git push -q origin main"
        ));
        let host = dir.0.join("host");
        (dir, host)
    }

    /// Runs `script` in place of the remote's `git-upload-pack`. Read by `sh`
    /// rather than executed: macOS can hold a new executable back for longer
    /// than these tests' deadlines.
    fn remote_runs(dir: &Dir, host: &Path, script: &str) {
        let path = dir.0.join("upload-pack");
        std::fs::write(&path, format!("{script}\n")).unwrap();
        sh(host, &format!("git config remote.origin.uploadpack \"sh '{}'\"", path.display()));
    }

    fn locks(host: &Path) -> String {
        sh(host, "find .git -name '*.lock'")
    }

    /// Whether the process whose id a test's script wrote to `file` is gone.
    async fn gone(file: &Path) -> bool {
        let pid = std::fs::read_to_string(file).expect("the script ran").trim().parse::<i32>().unwrap();
        for _ in 0..100 {
            // SAFETY: signal 0 only asks whether the process exists.
            if unsafe { libc::kill(pid, 0) } != 0 {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn a_clean_checkout_moves_to_its_upstream_and_a_diverged_one_is_refused() {
        let (dir, host) = behind("");
        for pace in [BEFORE_UPLOAD, AFTER_RUN] {
            let note = fast_forward(&host, &pace).await.unwrap();
            assert!(note.starts_with("fast-forwarded") || note.contains("already level"), "{note}");
        }
        assert_eq!(sh(&host, "git rev-parse HEAD"), sh(&dir.0, "git -C work rev-parse HEAD"));
        assert_eq!(head(&host).await.unwrap(), sh(&host, "git rev-parse HEAD"));
        sh(&host, "git commit -q --allow-empty -m local");
        sh(&dir.0, "cd work && git commit -q --allow-empty -m three && git push -q origin main");
        let before = sh(&host, "git rev-parse HEAD");
        let reason = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap_err();
        assert!(reason.starts_with("not fast-forwarded: git merge failed: "), "{reason}");
        assert_eq!(sh(&host, "git rev-parse HEAD"), before);
    }

    /// A change the upstream also makes is refused; one it does not make is
    /// kept, and moves along.
    #[tokio::test]
    async fn uncommitted_changes_are_never_overwritten() {
        let (_dir, host) = behind("");
        sh(&host, "echo mine > in/kept");
        let reason = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap_err();
        assert!(reason.contains("local changes"), "{reason}");
        assert_eq!(sh(&host, "cat in/kept"), "mine");
        assert!(host.join("in/dropped").exists());
        sh(&host, "git checkout -q -- in/kept && echo note > untracked");
        assert!(fast_forward(&host, &BEFORE_UPLOAD).await.is_ok());
        assert_eq!(sh(&host, "cat untracked"), "note");
    }

    #[tokio::test]
    async fn without_an_upstream_the_network_is_not_asked() {
        let (dir, host) = behind("");
        remote_runs(&dir, &host, &format!("echo asked > '{}'; exit 1", dir.0.join("asked").display()));
        sh(&host, "git checkout -q -b own");
        let reason = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap_err();
        assert_eq!(reason, "not fast-forwarded: own has no upstream");
        sh(&host, "git checkout -q --detach");
        let reason = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap_err();
        assert!(reason.contains("no branch is checked out"), "{reason}");
        assert!(!dir.0.join("asked").exists());
        let reason = fast_forward(&dir.0, &BEFORE_UPLOAD).await.unwrap_err();
        assert!(reason.contains("not a git repository"), "{reason}");
        assert_eq!(head(&dir.0).await, None);
    }

    #[tokio::test]
    async fn a_held_git_lock_is_a_reason_and_is_left_alone() {
        let (_dir, host) = behind("");
        std::fs::write(host.join(".git/index.lock"), "").unwrap();
        let reason = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap_err();
        assert!(reason.contains("index.lock"), "{reason}");
        assert!(host.join(".git/index.lock").exists(), "somebody else's lock is not ours to remove");
    }

    /// A fetch that hangs is given up at its deadline, with everything it
    /// started.
    #[tokio::test]
    async fn a_fetch_past_its_deadline_leaves_no_process_and_no_lock() {
        let (dir, host) = behind("");
        let pid = dir.0.join("pid");
        remote_runs(&dir, &host, &format!("echo $$ > '{}'; exec sleep 600", pid.display()));
        let pace = Pace { fetch: Duration::from_secs(2), ..BEFORE_UPLOAD };
        let reason = fast_forward(&host, &pace).await.unwrap_err();
        assert!(reason.contains("git fetch failed: it did not finish within 2s"), "{reason}");
        assert!(gone(&pid).await, "the remote helper went with it");
        assert_eq!(locks(&host), "");
    }

    /// The merge holds `index.lock` while it writes files. Killed outright it
    /// would leave the lock, and every later git command would fail on it.
    #[tokio::test]
    async fn a_merge_past_its_deadline_leaves_no_process_and_no_lock() {
        let (dir, host) = behind("");
        let pid = dir.0.join("pid");
        sh(&host, &format!(
            "echo 'in/new filter=slow' > .git/info/attributes
             git config filter.slow.smudge \"echo \\$\\$ > '{}'; exec sleep 600\"",
            pid.display()
        ));
        let pace = Pace { merge: Duration::from_secs(2), ..BEFORE_UPLOAD };
        let reason = fast_forward(&host, &pace).await.unwrap_err();
        assert!(reason.contains("git merge failed: it did not finish within 2s"), "{reason}");
        assert!(gone(&pid).await, "the filter went with it");
        assert_eq!(locks(&host), "");
    }

    /// The remote answers the fetch and then goes away. The merge would have
    /// deleted `in/dropped` before finding that out.
    #[tokio::test]
    async fn a_partial_clone_whose_files_cannot_be_fetched_is_left_whole() {
        let (dir, host) = behind("--filter=blob:none");
        remote_runs(&dir, &host, &format!(
            "if [ -e '{once}' ]; then echo 'the remote is gone' >&2; exit 1; fi\ntouch '{once}'\nexec git-upload-pack \"$@\"",
            once = dir.0.join("once").display()
        ));
        let before = sh(&host, "git rev-parse HEAD");
        let reason = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap_err();
        assert!(reason.contains("fetching the new commit's files failed"), "{reason}");
        assert_eq!(sh(&host, "git rev-parse HEAD"), before);
        assert_eq!(sh(&host, "git status --porcelain"), "", "no file is missing");
    }

    /// What is inside the sparse checkout comes along, and what is outside is
    /// not downloaded for nothing.
    #[tokio::test]
    async fn a_sparse_partial_clone_gets_the_new_files_inside_it_and_no_others() {
        let (dir, host) = behind("--filter=blob:none --sparse");
        sh(&host, "git sparse-checkout set in");
        let note = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap();
        assert!(note.starts_with("fast-forwarded"), "{note}");
        assert_eq!(sh(&host, "cat in/kept in/new"), "2\nnew");
        assert!(!host.join("in/dropped").exists() && !host.join("out").exists());
        let side = sh(&dir.0, "git -C work rev-parse HEAD:out/side");
        let known = sh(&host, &format!("echo {side} | GIT_NO_LAZY_FETCH=1 git cat-file --batch-check"));
        assert_eq!(known, format!("{side} missing"));
    }

    /// A second run in the same checkout: it does not move the tree under an
    /// upload, and an upload waits for a move to finish.
    #[tokio::test]
    async fn an_upload_and_a_fast_forward_never_overlap() {
        let (_dir, host) = behind("");
        let before = sh(&host, "git rev-parse HEAD");
        let first = hold(&host).await.unwrap();
        let second = hold(&host).await.expect("two uploads share the checkout");
        let reason = fast_forward(&host, &BEFORE_UPLOAD).await.unwrap_err();
        assert!(reason.contains("another run"), "{reason}");
        assert_eq!(sh(&host, "git rev-parse HEAD"), before);
        drop((first, second));

        let lock = lock_of(&host);
        let moving = lock.write().await;
        assert!(tokio::time::timeout(Duration::from_millis(100), hold(&host)).await.is_err(), "waits for the move");
        drop(moving);
        assert!(hold(&host).await.is_some());
    }
}
