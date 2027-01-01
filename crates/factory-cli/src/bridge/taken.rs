//! What a bridge keeps across its restarts, in a file somebody else reads:
//! the owner's assistant answers in the same conversation, and must not
//! answer what Factory took. So there are ids in it and never a word, and its
//! format is in the README.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

const VERSION: u32 = 1;
/// How many taken messages are remembered.
const TAKEN: usize = 500;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Kept {
    pub version: u32,
    pub channel: String,
    /// Names this bridge to the daemon, the same after every restart.
    pub bridge: String,
    /// Every message of the owner's up to this ROWID has been looked at. What
    /// of them is not in `taken` is not Factory's.
    pub looked_until: i64,
    /// When that was last true: a bridge that runs writes it twice a minute.
    pub looked_at: DateTime<Utc>,
    /// The messages Factory took, oldest first.
    #[serde(default)]
    pub taken: Vec<Taken>,
    /// Messages that were sent and have not been found in the database yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unnamed: Vec<Unnamed>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Taken {
    pub rowid: i64,
    pub guid: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unnamed {
    /// The daemon's id of it.
    pub id: String,
    /// SHA-256 of its words: enough to know it again.
    pub sha256: String,
    pub sent_at: DateTime<Utc>,
}

/// The file, and the lock that makes this its one writer.
pub struct TakenFile {
    path: PathBuf,
    _lock: File,
    pub kept: Kept,
    /// As it is on disk.
    written: Option<Kept>,
}

impl TakenFile {
    /// `newest` is where a first start begins: what was written before there
    /// was a bridge is not for it.
    pub fn open(path: &Path, channel: &str, newest: i64, now: DateTime<Utc>) -> Result<Self> {
        let shown = path.display();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("{}", dir.display()))?;
        }
        let lock = path.with_extension("lock");
        let lock = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(&lock).with_context(|| format!("{}", lock.display()))?;
        if lock.try_lock().is_err() {
            bail!("another bridge is running with {shown}; one is enough");
        }
        let kept = match std::fs::read(path) {
            Ok(bytes) => Some(serde_json::from_slice::<Kept>(&bytes).with_context(|| format!("{shown} is not a bridge's file; move it away to start anew"))?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("{shown}")),
        };
        if let Some(kept) = &kept {
            if kept.version != VERSION || kept.channel != channel {
                bail!("{shown} is of version {} and for the channel {}; give this bridge a file of its own with --taken-file", kept.version, kept.channel);
            }
        }
        let written = kept.clone();
        let kept = kept.unwrap_or_else(|| Kept {
            version: VERSION,
            channel: channel.to_string(),
            bridge: uuid::Uuid::new_v4().to_string(),
            looked_until: newest,
            looked_at: now,
            taken: Vec::new(),
            unnamed: Vec::new(),
        });
        let mut file = Self { path: path.to_path_buf(), _lock: lock, kept, written };
        file.save()?;
        Ok(file)
    }

    /// Write it when something in it is new. A reader finds the old one or
    /// the new one, never half of it.
    pub fn save(&mut self) -> Result<()> {
        let kept = &mut self.kept;
        let over = kept.taken.len().saturating_sub(TAKEN);
        kept.taken.drain(..over);
        if self.written.as_ref() == Some(&*kept) {
            return Ok(());
        }
        let new = self.path.with_extension("new");
        let mut file = OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(&new).with_context(|| format!("{}", new.display()))?;
        file.write_all(serde_json::to_string_pretty(kept)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&new, &self.path).with_context(|| format!("{}", self.path.display()))?;
        self.written = Some(kept.clone());
        Ok(())
    }
}
