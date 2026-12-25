//! The web interface's login: one password, the owner's, and the logins made
//! with it.
//!
//! What is kept is one file, `.factory/secrets/login.json`, mode 0600: the
//! password as an Argon2id hash and each login as the SHA-256 of its secret, so
//! a copy of the file opens nothing. It is a file rather than rows in the
//! instance database because that database is dropped and rebuilt when its
//! version changes, which would quietly take the password off the interface.
//! The directory ignores itself in git, and a backup never copies a `secrets/`
//! directory.
//!
//! Who asks over HTTP is decided in `interfaces/login.rs`. This file knows
//! nothing of requests or cookies.

use argon2::password_hash::rand_core::{OsRng, RngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use chrono::{DateTime, Duration, Utc};
use factory_core::error::{FactoryError, Result};
use factory_core::protocol::{LoginReport, Password};
use factory_core::task::TaskEntry;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::time::Instant;

use crate::access::Caller;
use crate::engine::Engine;

/// The journal every login, failure and password change is recorded in -- not
/// a task, so a fixed id of its own, like the host's.
pub(crate) const LOGIN_JOURNAL: &str = "factory:login";
/// How long a login lasts without being used.
pub(crate) const SESSION_DAYS: i64 = 30;
/// How often a login in use is written down as used.
const RENEW_AFTER_MINUTES: i64 = 60;
/// Logins kept at once; the one unused for longest makes room.
const MAX_SESSIONS: usize = 500;
/// Failures after the first are counted for this long, then journaled as one.
const FAILURE_WINDOW: std::time::Duration = std::time::Duration::from_secs(600);
const FILE_VERSION: u32 = 1;

/// What proves a request over HTTP is the owner's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Access {
    /// No password is set, and the request came to a loopback listener from
    /// this machine: the interface as it was before it had a login.
    Open,
    /// A login, by the hash it is kept under.
    Session(String),
    /// Not the owner: an agent's token, which the engine checks again.
    Agent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Session {
    /// SHA-256 of the secret in the browser's cookie.
    sha256: String,
    created_at: DateTime<Utc>,
    renewed_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    /// The browser came over https, so its cookie is a `Secure` one.
    secure: bool,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    /// Tells this instance's cookie from another's on the same host: a cookie
    /// is not kept apart by port.
    cookie: String,
    password: String,
    password_changed_at: DateTime<Utc>,
    #[serde(default)]
    sessions: Vec<Session>,
}

#[derive(Clone)]
enum Stored {
    Unset,
    Set {
        hash: String,
        changed_at: DateTime<Utc>,
    },
    /// The file is there and says nothing usable. Not the same as unset: that
    /// would open the interface because a file was damaged.
    Unreadable(String),
}

#[derive(Clone)]
struct State {
    password: Stored,
    cookie: String,
    sessions: BTreeMap<String, Session>,
}

/// A login just made. `secret` goes to the browser and is kept nowhere.
pub(crate) struct NewSession {
    pub secret: String,
    pub secure: bool,
}

/// A login that was presented and holds.
pub(crate) struct Held {
    pub access: Access,
    pub secure: bool,
    /// It was written down as used, so the browser's cookie runs longer too.
    pub renewed: bool,
}

/// How one try at the password ended.
pub(crate) enum Attempt {
    In(NewSession),
    /// Not the password; and how long until the next one is looked at.
    Wrong(Option<std::time::Duration>),
    /// Not looked at: too many were wrong just now.
    Wait(std::time::Duration),
    /// There is no password to try, and why.
    Closed(String),
}

pub(crate) struct Login {
    dir: PathBuf,
    state: Mutex<State>,
    /// Moves whenever a login or the password ends, for the open sockets.
    changed: tokio::sync::watch::Sender<u64>,
    /// Held while a password is checked, so a burst is one check at a time.
    attempts: tokio::sync::Mutex<Attempts>,
    failures: Mutex<Failures>,
}

impl Login {
    pub(crate) fn load(factory_dir: &Path) -> Self {
        let dir = factory_dir.join("secrets");
        let state = match read(&dir.join("login.json")) {
            Ok(Some(file)) => State {
                password: Stored::Set {
                    hash: file.password,
                    changed_at: file.password_changed_at,
                },
                cookie: file.cookie,
                sessions: file
                    .sessions
                    .into_iter()
                    .map(|s| (s.sha256.clone(), s))
                    .collect(),
            },
            Ok(None) => State {
                password: Stored::Unset,
                cookie: random_hex(4),
                sessions: BTreeMap::new(),
            },
            Err(why) => {
                tracing::error!(
                    "the web interface's login file cannot be used ({why}); nobody can log in until \
                     `factory login set-password` writes a new one"
                );
                State {
                    password: Stored::Unreadable(why),
                    cookie: random_hex(4),
                    sessions: BTreeMap::new(),
                }
            }
        };
        Self {
            dir,
            state: Mutex::new(state),
            changed: tokio::sync::watch::channel(0).0,
            attempts: Default::default(),
            failures: Default::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the interface asks for a login at all.
    pub(crate) fn password_is_set(&self) -> bool {
        !matches!(self.state().password, Stored::Unset)
    }

    pub(crate) fn cookie_id(&self) -> String {
        self.state().cookie.clone()
    }

    pub(crate) fn report(&self) -> LoginReport {
        let state = self.state();
        let now = Utc::now();
        LoginReport {
            password_set: matches!(state.password, Stored::Set { .. }),
            password_changed_at: match &state.password {
                Stored::Set { changed_at, .. } => Some(*changed_at),
                _ => None,
            },
            sessions: state
                .sessions
                .values()
                .filter(|s| s.expires_at > now)
                .count(),
            expires_at: None,
            unreadable: match &state.password {
                Stored::Unreadable(why) => Some(why.clone()),
                _ => None,
            },
        }
    }

    /// When this access ends unless it is used again: `None` if it has ended,
    /// `Some(None)` if no clock ends it.
    pub(crate) fn holds(
        &self,
        access: &Access,
        now: DateTime<Utc>,
    ) -> Option<Option<DateTime<Utc>>> {
        let state = self.state();
        match access {
            Access::Open => matches!(state.password, Stored::Unset).then_some(None),
            Access::Session(id) => state
                .sessions
                .get(id)
                .map(|s| s.expires_at)
                .filter(|at| *at > now)
                .map(Some),
            Access::Agent => None,
        }
    }

    /// Resolves once `access` no longer holds: logged out here or everywhere,
    /// a new password, or thirty days without use.
    pub(crate) async fn ended(&self, access: &Access) {
        // The wall clock is looked at once a minute, because a timer stands
        // still while the machine sleeps.
        const LOOK: std::time::Duration = std::time::Duration::from_secs(60);
        let mut changed = self.changed.subscribe();
        loop {
            changed.borrow_and_update();
            let now = Utc::now();
            let Some(until) = self.holds(access, now) else {
                return;
            };
            let left = until
                .and_then(|at| (at - now).to_std().ok())
                .unwrap_or(LOOK);
            tokio::select! {
                _ = changed.changed() => {}
                _ = tokio::time::sleep(left.min(LOOK)) => {}
            }
        }
    }

    /// The login a browser's secret belongs to, if it still holds, counted as
    /// used.
    pub(crate) fn present(&self, secret: &str, now: DateTime<Utc>) -> Option<Held> {
        let id = digest(secret);
        let mut state = self.state();
        let session = state.sessions.get_mut(&id).filter(|s| s.expires_at > now)?;
        let secure = session.secure;
        let renewed = now - session.renewed_at >= Duration::minutes(RENEW_AFTER_MINUTES);
        if renewed {
            session.renewed_at = now;
            session.expires_at = now + Duration::days(SESSION_DAYS);
            if let Err(e) = self.write(&state) {
                tracing::warn!("a login in use could not be written down, so it may end early after a restart: {e}");
            }
        }
        Some(Held {
            access: Access::Session(id),
            secure,
            renewed,
        })
    }

    /// Make a login for whoever knew the password `verified` is the hash of.
    /// `None` when the password changed while theirs was being checked.
    fn start(&self, verified: &str, secure: bool, now: DateTime<Utc>) -> Option<NewSession> {
        let mut state = self.state();
        if !matches!(&state.password, Stored::Set { hash, .. } if hash == verified) {
            return None;
        }
        state.sessions.retain(|_, s| s.expires_at > now);
        while state.sessions.len() >= MAX_SESSIONS {
            let oldest = state
                .sessions
                .values()
                .min_by_key(|s| s.renewed_at)
                .map(|s| s.sha256.clone())?;
            state.sessions.remove(&oldest);
        }
        let secret = random_hex(32);
        let sha256 = digest(&secret);
        state.sessions.insert(
            sha256.clone(),
            Session {
                sha256,
                created_at: now,
                renewed_at: now,
                expires_at: now + Duration::days(SESSION_DAYS),
                secure,
            },
        );
        // A full disk is when the owner needs the interface most, so the login
        // holds in memory either way.
        if let Err(e) = self.write(&state) {
            tracing::warn!(
                "a login could not be written down, so it ends when the daemon restarts: {e}"
            );
        }
        drop(state);
        // A login that made room for this one has ended.
        self.moved();
        Some(NewSession { secret, secure })
    }

    /// End one login, or with `None` every one. How many ended.
    pub(crate) fn end(&self, id: Option<&str>) -> Result<usize> {
        let mut state = self.state();
        let before = state.sessions.len();
        match id {
            Some(id) => drop(state.sessions.remove(id)),
            None => state.sessions.clear(),
        }
        let ended = before - state.sessions.len();
        let written = if ended == 0 {
            Ok(())
        } else {
            self.write(&state)
        };
        drop(state);
        self.moved();
        written.map_err(|e| {
            FactoryError::Other(anyhow::anyhow!(
                "logged out, but the login file could not be written ({e}): after a restart of the daemon the login \
                 would hold again"
            ))
        })?;
        Ok(ended)
    }

    /// Replace the password, which ends every login. Nothing changes unless
    /// the file could be written.
    fn replace_password(&self, hash: String, now: DateTime<Utc>) -> Result<()> {
        let mut state = self.state();
        let next = State {
            password: Stored::Set {
                hash,
                changed_at: now,
            },
            cookie: state.cookie.clone(),
            sessions: BTreeMap::new(),
        };
        self.write(&next).map_err(|e| {
            FactoryError::Other(anyhow::anyhow!(
                "the password was not changed: writing {}: {e}",
                self.dir.join("login.json").display()
            ))
        })?;
        *state = next;
        drop(state);
        self.moved();
        Ok(())
    }

    fn moved(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn write(&self, state: &State) -> std::io::Result<()> {
        let Stored::Set { hash, changed_at } = &state.password else {
            return Ok(());
        };
        let file = File {
            version: FILE_VERSION,
            cookie: state.cookie.clone(),
            password: hash.clone(),
            password_changed_at: *changed_at,
            sessions: state.sessions.values().cloned().collect(),
        };
        write_private(&self.dir, &serde_json::to_vec_pretty(&file)?)
    }
}

/// `Ok(None)` when there is no file, which is what "no password set" means.
fn read(path: &Path) -> std::result::Result<Option<File>, String> {
    use std::os::unix::fs::PermissionsExt;
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    if std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o077 != 0) {
        tracing::warn!("{} was readable by other users; closing it", path.display());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("closing {} to other users: {e}", path.display()))?;
    }
    // The parser's own message can quote what it read, so it is not repeated.
    let file: File = serde_json::from_str(&text)
        .map_err(|_| format!("{} is not a login file", path.display()))?;
    if file.version != FILE_VERSION {
        return Err(format!(
            "{} is version {}, and this daemon reads {FILE_VERSION}",
            path.display(),
            file.version
        ));
    }
    if PasswordHash::new(&file.password).is_err() {
        return Err(format!("{} holds no password hash", path.display()));
    }
    Ok(Some(file))
}

/// Written whole beside the old one and renamed over it, never readable by
/// anyone else on the way.
fn write_private(dir: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        std::fs::write(&ignore, "*\n")?;
    }
    let staged = dir.join("login.json.new");
    let _ = std::fs::remove_file(&staged);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&staged, dir.join("login.json"))
}

fn random_hex(bytes: usize) -> String {
    let mut random = vec![0u8; bytes];
    OsRng.fill_bytes(&mut random);
    random.iter().map(|b| format!("{b:02x}")).collect()
}

fn digest(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 64 MiB and three passes: RFC 9106's second recommended setting, on one lane.
fn argon2() -> Argon2<'static> {
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(64 * 1024, 3, 1, None).expect("fixed parameters"),
    )
}

fn hash_password(password: &Password) -> Result<String> {
    argon2()
        .hash_password(
            password.reveal().as_bytes(),
            &SaltString::generate(&mut OsRng),
        )
        .map(|hash| hash.to_string())
        .map_err(|e| FactoryError::Other(anyhow::anyhow!("hashing the password: {e}")))
}

fn matches(password: &Password, hash: &str) -> bool {
    password.reveal().len() <= Password::MAX_BYTES
        && PasswordHash::new(hash).is_ok_and(|hash| {
            argon2()
                .verify_password(password.reveal().as_bytes(), &hash)
                .is_ok()
        })
}

// --------------------------------------------------------------- slowing down

/// Wrong passwords in a row, over the whole instance: behind a proxy every
/// address looks alike, so none is told apart. A wait is never longer than a
/// minute and a quiet quarter of an hour forgets, so nobody is locked out for
/// good. A login that is already open never comes through here.
#[derive(Default)]
struct Attempts {
    failed: u32,
    last: Option<Instant>,
}

impl Attempts {
    const FREE: u32 = 5;
    const LONGEST: std::time::Duration = std::time::Duration::from_secs(60);
    const FORGET: std::time::Duration = std::time::Duration::from_secs(900);

    /// What is left of the wait, if the next try has to wait.
    fn wait(&mut self, now: Instant) -> Option<std::time::Duration> {
        let last = self.last?;
        if now.duration_since(last) >= Self::FORGET {
            *self = Self::default();
            return None;
        }
        let over = self.failed.checked_sub(Self::FREE)?;
        let wait = std::time::Duration::from_secs(1u64 << over.min(6)).min(Self::LONGEST);
        wait.checked_sub(now.duration_since(last))
            .filter(|left| !left.is_zero())
    }

    fn failed(&mut self, now: Instant) {
        self.failed = self.failed.saturating_add(1);
        self.last = Some(now);
    }
}

/// Failures not journaled yet, while a window is open.
#[derive(Default)]
struct Failures {
    counting: bool,
    wrong: u64,
    unchecked: u64,
}

impl Failures {
    /// The entry for what was counted, and a fresh count.
    fn take(&mut self) -> Option<(String, serde_json::Value)> {
        let (wrong, unchecked) = (
            std::mem::take(&mut self.wrong),
            std::mem::take(&mut self.unchecked),
        );
        (wrong + unchecked > 0).then(|| {
            (
                format!("{} more failed logins: {wrong} with a wrong password, {unchecked} refused unchecked", wrong + unchecked),
                serde_json::json!({ "wrong": wrong, "unchecked": unchecked }),
            )
        })
    }
}

impl Engine {
    async fn journal_login(&self, kind: &str, message: String, data: serde_json::Value) {
        let entry = TaskEntry::new("login", kind, message).with_data(data);
        if let Err(e) = self.l4.store.append_entry(LOGIN_JOURNAL, &entry).await {
            tracing::warn!("journaling a {kind} of the web interface: {e}");
        }
    }

    /// One try at the password, from the web interface.
    pub(crate) async fn try_login(
        self: &Arc<Self>,
        password: Password,
        secure: bool,
    ) -> Result<Attempt> {
        // In a task of its own: a caller that hangs up does not get a check
        // that nobody counted.
        let engine = self.clone();
        tokio::spawn(async move { engine.check_password(password, secure).await })
            .await
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("checking the password: {e}")))?
    }

    async fn check_password(self: &Arc<Self>, password: Password, secure: bool) -> Result<Attempt> {
        let login = &self.shared.login;
        let mut attempts = login.attempts.lock().await;
        let stored = login.state().password.clone();
        let hash = match stored {
            Stored::Set { hash, .. } => hash,
            Stored::Unset => {
                return Ok(Attempt::Closed(
                    "no password is set for this web interface".into(),
                ))
            }
            Stored::Unreadable(why) => return Ok(Attempt::Closed(why)),
        };
        if let Some(wait) = attempts.wait(Instant::now()) {
            drop(attempts);
            self.note_failed_login(false).await;
            return Ok(Attempt::Wait(wait));
        }
        let verified = hash.clone();
        let right = tokio::task::spawn_blocking(move || matches(&password, &hash))
            .await
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("checking the password: {e}")))?;
        let new = if right {
            login.start(&verified, secure, Utc::now())
        } else {
            None
        };
        let Some(new) = new else {
            let now = Instant::now();
            attempts.failed(now);
            let wait = attempts.wait(now);
            drop(attempts);
            self.note_failed_login(true).await;
            return Ok(Attempt::Wrong(wait));
        };
        *attempts = Attempts::default();
        drop(attempts);
        self.journal_login(
            "login",
            "logged in to the web interface".into(),
            serde_json::json!({ "https": secure }),
        )
        .await;
        Ok(Attempt::In(new))
    }

    /// The first failure is journaled as it happens; the ones after it are
    /// counted, and the count is journaled when its window closes.
    async fn note_failed_login(self: &Arc<Self>, checked: bool) {
        {
            let mut failures = self.failures();
            if failures.counting {
                if checked {
                    failures.wrong += 1
                } else {
                    failures.unchecked += 1
                }
                return;
            }
            failures.counting = true;
        }
        self.journal_login(
            "login_failed",
            "a login to the web interface failed".into(),
            serde_json::json!({}),
        )
        .await;
        let engine = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(FAILURE_WINDOW).await;
                if !engine.flush_failed_logins().await {
                    break;
                }
            }
        });
    }

    fn failures(&self) -> MutexGuard<'_, Failures> {
        self.shared
            .login
            .failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Journal what was counted. Whether there was anything; if not, the next
    /// failure is a first one again.
    pub(crate) async fn flush_failed_logins(&self) -> bool {
        let counted = {
            let mut failures = self.failures();
            let counted = failures.take();
            failures.counting = counted.is_some();
            counted
        };
        let Some((message, data)) = counted else {
            return false;
        };
        self.journal_login("login_failed", message, data).await;
        true
    }

    /// `Request::LoginSetPassword`.
    pub(crate) async fn set_login_password(
        &self,
        caller: &Caller,
        password: Password,
    ) -> Result<LoginReport> {
        if let Some(why) = password.refusal() {
            return Err(FactoryError::BadRequest(why));
        }
        let hash = tokio::task::spawn_blocking(move || hash_password(&password))
            .await
            .map_err(|e| FactoryError::Other(anyhow::anyhow!("hashing the password: {e}")))??;
        let login = &self.shared.login;
        // Taken first, so a check of the old password is over, and cleared
        // after: this is the way back in when the waits have grown.
        let mut attempts = login.attempts.lock().await;
        login.replace_password(hash, Utc::now())?;
        *attempts = Attempts::default();
        drop(attempts);
        let by = caller.describe();
        self.journal_login(
            "login_password_set",
            format!("the web interface's password was set by {by}; every login ended"),
            serde_json::json!({ "by": by }),
        )
        .await;
        Ok(login.report())
    }

    /// `Request::LogoutEverywhere`.
    pub(crate) async fn logout_everywhere(&self, caller: &Caller) -> Result<LoginReport> {
        let ended = self.shared.login.end(None)?;
        let by = caller.describe();
        self.journal_login(
            "logout_everywhere",
            format!("logged out of the web interface everywhere by {by}: {ended} ended"),
            serde_json::json!({ "by": by, "ended": ended }),
        )
        .await;
        Ok(self.shared.login.report())
    }

    /// One browser logs out.
    pub(crate) async fn logout(&self, access: &Access) -> Result<()> {
        let Access::Session(id) = access else {
            return Ok(());
        };
        if self.shared.login.end(Some(id))? > 0 {
            self.journal_login(
                "logout",
                "logged out of the web interface".into(),
                serde_json::json!({}),
            )
            .await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("factory-login-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn file(&self) -> PathBuf {
            self.0.join("secrets/login.json")
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A hash that is cheap to make: what is tested here is not Argon2.
    fn cheap(password: &str) -> String {
        Argon2::new(
            Algorithm::Argon2id,
            Version::V0x13,
            Params::new(8, 1, 1, None).unwrap(),
        )
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .unwrap()
        .to_string()
    }

    fn with_password(dir: &Dir) -> (Login, String) {
        let login = Login::load(&dir.0);
        let hash = cheap("correct horse battery");
        login.replace_password(hash.clone(), Utc::now()).unwrap();
        (login, hash)
    }

    #[test]
    fn the_file_is_the_owners_alone_and_holds_neither_password_nor_session() {
        let dir = Dir::new();
        let (login, hash) = with_password(&dir);
        let secret = login.start(&hash, false, Utc::now()).unwrap().secret;
        assert_eq!(secret.len(), 64, "256 bits, in hex");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.file()), 0o600);
        assert_eq!(mode(dir.file().parent().unwrap()), 0o700);
        let text = std::fs::read_to_string(dir.file()).unwrap();
        assert!(text.contains("$argon2id$"), "{text}");
        assert!(
            !text.contains(&secret) && !text.contains("correct horse"),
            "{text}"
        );
        assert_eq!(
            std::fs::read_to_string(dir.0.join("secrets/.gitignore")).unwrap(),
            "*\n"
        );

        // Opened up behind the daemon's back, it is closed again.
        std::fs::set_permissions(dir.file(), std::fs::Permissions::from_mode(0o644)).unwrap();
        let again = Login::load(&dir.0);
        assert_eq!(mode(&dir.file()), 0o600);
        assert!(
            again.present(&secret, Utc::now()).is_some(),
            "a login outlives the daemon"
        );
    }

    #[test]
    fn the_password_is_hashed_with_argon2id_and_only_it_matches() {
        let password = Password::new("correct horse battery");
        let hash = hash_password(&password).unwrap();
        assert!(
            hash.starts_with("$argon2id$v=19$m=65536,t=3,p=1$"),
            "{hash}"
        );
        assert!(matches(&password, &hash));
        assert!(!matches(&Password::new("correct horse batterz"), &hash));
        assert!(!matches(
            &Password::new("x".repeat(Password::MAX_BYTES + 1)),
            &hash
        ));
        assert_eq!(format!("{password:?}"), "Password(hidden)");
    }

    #[test]
    fn a_damaged_file_closes_the_interface_rather_than_opening_it() {
        let dir = Dir::new();
        with_password(&dir);
        for broken in [
            "",
            "{}",
            "not json",
            r#"{"version":9,"cookie":"a","password":"x","password_changed_at":"2026-01-01T00:00:00Z"}"#,
        ] {
            std::fs::write(dir.file(), broken).unwrap();
            let login = Login::load(&dir.0);
            assert!(
                login.password_is_set(),
                "{broken:?} must not read as no password"
            );
            assert!(login.holds(&Access::Open, Utc::now()).is_none());
            assert!(login.report().unreadable.is_some());
            login
                .replace_password(cheap("a new one entirely"), Utc::now())
                .unwrap();
            assert!(
                Login::load(&dir.0).report().password_set,
                "a new password writes a whole file again"
            );
        }
    }

    #[test]
    fn a_login_lasts_thirty_days_from_its_last_use() {
        let dir = Dir::new();
        let (login, hash) = with_password(&dir);
        let start = Utc::now();
        let secret = login.start(&hash, true, start).unwrap().secret;
        assert!(
            !login
                .present(&secret, start + Duration::minutes(5))
                .unwrap()
                .renewed,
            "not written on every request"
        );
        let used = login.present(&secret, start + Duration::days(20)).unwrap();
        assert!(used.renewed && used.secure);
        assert!(
            login.present(&secret, start + Duration::days(49)).is_some(),
            "thirty days from day twenty"
        );
        let again = Login::load(&dir.0);
        assert!(
            again.present(&secret, start + Duration::days(78)).is_some(),
            "the renewal was written down"
        );
        assert!(
            again
                .present(&secret, start + Duration::days(109))
                .is_none(),
            "unused for more than thirty days"
        );
        assert!(login.present("something else", start).is_none());
    }

    #[test]
    fn a_new_password_and_log_out_everywhere_end_every_login_and_one_log_out_only_its_own() {
        let dir = Dir::new();
        let (login, hash) = with_password(&dir);
        let now = Utc::now();
        let [a, b, c] = std::array::from_fn(|_| login.start(&hash, false, now).unwrap().secret);
        assert_eq!(login.end(Some(&digest(&a))).unwrap(), 1);
        assert!(login.present(&a, now).is_none());
        assert!(login.present(&b, now).is_some());
        assert_eq!(login.end(None).unwrap(), 2);
        assert!(login.present(&c, now).is_none());
        let d = login.start(&hash, false, now).unwrap().secret;
        login
            .replace_password(cheap("another password"), now)
            .unwrap();
        assert!(login.present(&d, now).is_none());
        assert!(
            login.start(&hash, false, now).is_none(),
            "checked against the old password, too late"
        );
        assert_eq!(Login::load(&dir.0).report().sessions, 0);
    }

    #[test]
    fn the_number_of_logins_is_bounded() {
        let dir = Dir::new();
        let (login, hash) = with_password(&dir);
        let now = Utc::now();
        {
            let mut state = login.state();
            for n in 0..MAX_SESSIONS {
                let at = now + Duration::seconds(n as i64);
                let sha256 = format!("{n}");
                state.sessions.insert(
                    sha256.clone(),
                    Session {
                        sha256,
                        created_at: at,
                        renewed_at: at,
                        expires_at: at + Duration::days(1),
                        secure: false,
                    },
                );
            }
        }
        login.start(&hash, false, now).unwrap();
        let state = login.state();
        assert_eq!(state.sessions.len(), MAX_SESSIONS);
        assert!(
            !state.sessions.contains_key("0"),
            "the one unused for longest made room"
        );
    }

    #[tokio::test]
    async fn whoever_waits_on_a_login_hears_that_it_ended() {
        let dir = Dir::new();
        let (login, hash) = with_password(&dir);
        let secret = login.start(&hash, false, Utc::now()).unwrap().secret;
        let access = login.present(&secret, Utc::now()).unwrap().access;
        let soon = std::time::Duration::from_millis(50);
        assert!(
            tokio::time::timeout(soon, login.ended(&access))
                .await
                .is_err(),
            "it holds"
        );
        let (_, ended) = tokio::join!(
            async {
                tokio::time::sleep(soon).await;
                login.end(None).unwrap();
            },
            tokio::time::timeout(std::time::Duration::from_secs(5), login.ended(&access)),
        );
        ended.expect("told at once");

        // Expiry needs nobody to say so.
        let old = Utc::now() - Duration::days(SESSION_DAYS) + Duration::milliseconds(200);
        let secret = login.start(&hash, false, old).unwrap().secret;
        let access = Access::Session(digest(&secret));
        tokio::time::timeout(std::time::Duration::from_secs(5), login.ended(&access))
            .await
            .expect("it ran out");
    }

    #[test]
    fn guessing_slows_down_to_one_a_minute_and_a_quiet_spell_forgets() {
        let mut attempts = Attempts::default();
        let mut now = Instant::now();
        let mut waits = Vec::new();
        for _ in 0..14 {
            assert!(attempts.wait(now).is_none());
            attempts.failed(now);
            let wait = attempts.wait(now).unwrap_or_default();
            waits.push(wait.as_secs());
            now += wait;
        }
        assert_eq!(waits, [0, 0, 0, 0, 1, 2, 4, 8, 16, 32, 60, 60, 60, 60]);
        attempts.failed(now);
        assert!(attempts
            .wait(now + std::time::Duration::from_secs(30))
            .is_some());
        assert!(attempts.wait(now + Attempts::FORGET).is_none());
        attempts.failed(now + Attempts::FORGET);
        assert!(
            attempts.wait(now + Attempts::FORGET).is_none(),
            "it starts over"
        );
    }
}
