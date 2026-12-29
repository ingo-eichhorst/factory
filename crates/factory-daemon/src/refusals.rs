//! The record of what was refused to agents: a token nobody issued, and a
//! request a role or a run does not allow. A log of who did what is no use for
//! noticing an attack when it leaves out who tried and was stopped.
//!
//! The first refusal of one caller and one request is journaled as it happens.
//! The same one again is counted, and the count journaled when its window
//! closes, so an agent in a retry loop costs a line every ten minutes. No token
//! is ever written down, not even one nobody issued: it may be a mistyped real
//! one.
//!
//! What a browser without a login gets (401) is not here: every open tab asks
//! again after a log-out. Failed logins are in `crate::login`'s journal.

use factory_core::error::FactoryError;
use factory_core::protocol::Request;
use factory_core::task::TaskEntry;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::engine::Engine;

/// Not a task, so a fixed id of its own, like the login's.
pub(crate) const ACCESS_JOURNAL: &str = "factory:access";
const WINDOW: std::time::Duration = std::time::Duration::from_secs(600);
/// Who is named when the token belongs to nobody.
const UNKNOWN: &str = "an unknown token";

/// Repeats not journaled yet, by who asked and for what. Both sets are small:
/// the agents of the instance, and the requests of the protocol.
#[derive(Default)]
pub(crate) struct Refusals(Mutex<BTreeMap<(String, String), u64>>);

impl Refusals {
    fn open(&self) -> MutexGuard<'_, BTreeMap<(String, String), u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The request's name as the protocol spells it, and nothing of its content.
pub(crate) fn name_of(request: &Request) -> String {
    serde_json::to_value(request)
        .ok()
        .and_then(|v| v.get("op").and_then(|op| op.as_str()).map(String::from))
        .unwrap_or_else(|| "a request".into())
}

impl Engine {
    async fn journal_refusal(&self, who: &str, what: &str, message: String, data: serde_json::Value) {
        let entry = TaskEntry::new("access", "refused", message).with_data(data);
        if let Err(e) = self.l4.store.append_entry(ACCESS_JOURNAL, &entry).await {
            tracing::warn!("journaling that {who} was refused {what}: {e}");
        }
    }

    /// `who` is `Caller::describe`'s words, or None for a token that belongs to
    /// nobody. Anything but a refusal -- a task that is not there, a store that
    /// fails -- is not recorded.
    pub(crate) async fn note_refusal(self: &Arc<Self>, who: Option<String>, what: &str, why: &FactoryError) {
        let FactoryError::Denied(why) = why else {
            return;
        };
        let who = who.unwrap_or_else(|| UNKNOWN.into());
        let key = (who.clone(), what.to_string());
        {
            let mut open = self.shared.refusals.open();
            if let Some(count) = open.get_mut(&key) {
                *count += 1;
                return;
            }
            open.insert(key.clone(), 0);
        }
        self.journal_refusal(
            &who,
            what,
            format!("refused {who} {what}: {why}"),
            serde_json::json!({ "who": who, "request": what }),
        )
        .await;
        let engine = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(WINDOW).await;
                if !engine.close_refusals(&key).await {
                    break;
                }
            }
        });
    }

    /// Journal what one window counted. Whether there was anything; if not, the
    /// next refusal is a first one again.
    async fn close_refusals(&self, key: &(String, String)) -> bool {
        let count = {
            let mut open = self.shared.refusals.open();
            match open.get_mut(key).map(std::mem::take) {
                Some(count) if count > 0 => count,
                _ => {
                    open.remove(key);
                    return false;
                }
            }
        };
        let (who, what) = key;
        self.journal_refusal(
            who,
            what,
            format!("refused {who} {what} {count} more times"),
            serde_json::json!({ "who": who, "request": what, "count": count }),
        )
        .await;
        true
    }

    /// The daemon is going down: what is still counted goes into the journal.
    pub(crate) async fn flush_refusals(&self) {
        let open: Vec<_> = self.shared.refusals.open().keys().cloned().collect();
        for key in open {
            self.close_refusals(&key).await;
        }
    }
}
