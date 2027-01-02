//! herdr's socket API: one newline-delimited JSON request, one line of
//! answer. The runtime drives herdr through its CLI; what the CLI cannot do
//! (an action for a named pane, a subscription) goes through here.

use factory_core::error::{FactoryError, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::process::Command;

const ADAPTER: &str = "herdr";
/// How long herdr may take to answer. A server that hangs must not hang the
/// one loop that waits for its events.
const ANSWERS_WITHIN: Duration = Duration::from_secs(10);

pub(super) struct HerdrApi {
    bin: String,
    /// herdr's API socket, as `herdr status` reported it -- resolved on the
    /// first question and forgotten again if connecting to it fails, so a
    /// herdr restart is picked up without restarting the daemon.
    socket: Mutex<Option<PathBuf>>,
}

impl HerdrApi {
    pub(super) fn new(bin: impl Into<String>) -> Self {
        Self {
            bin: bin.into(),
            socket: Mutex::new(None),
        }
    }

    /// Talk to this socket rather than the one `herdr status` names.
    pub(super) fn set_socket(&self, socket: Option<PathBuf>) {
        *self.socket.lock().unwrap_or_else(|p| p.into_inner()) = socket;
    }

    pub(super) fn known_socket(&self) -> Option<PathBuf> {
        self.socket
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    async fn socket(&self) -> Result<PathBuf> {
        if let Some(path) = self.known_socket() {
            return Ok(path);
        }
        let refused = |why: String| FactoryError::adapter(ADAPTER, why);
        let mut status = Command::new(&self.bin);
        status.args(["status", "--json"]).kill_on_drop(true);
        let answer = tokio::time::timeout(ANSWERS_WITHIN, status.output())
            .await
            .map_err(|_| {
                let within = ANSWERS_WITHIN.as_secs();
                refused(format!(
                    "no answer from `{} status` within {within} s",
                    self.bin
                ))
            })?
            .map_err(|e| refused(format!("running `{} status`: {e}", self.bin)))?;
        let status: Value = serde_json::from_slice(&answer.stdout)
            .map_err(|e| refused(format!("unreadable output from `herdr status`: {e}")))?;
        let path = status
            .pointer("/server/socket")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| FactoryError::adapter(ADAPTER, "herdr status names no API socket"))?;
        self.set_socket(Some(path.clone()));
        Ok(path)
    }

    /// One request. A connection that fails forgets the cached socket, so
    /// the next call asks `herdr status` again.
    pub(super) async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let socket = self.socket().await?;
        ask(&socket, method, params)
            .await
            .map(|(result, _)| result)
            .map_err(|e| self.say(&socket, method, e))
    }

    /// Every pane there is, as herdr lists them.
    pub(super) async fn panes(&self) -> Result<Vec<Value>> {
        let listed = self.call("pane.list", json!({})).await?;
        match listed.get("panes").and_then(Value::as_array) {
            Some(panes) => Ok(panes.clone()),
            None => Err(FactoryError::adapter(
                ADAPTER,
                "herdr's pane list names no panes",
            )),
        }
    }

    /// Be told about `subscriptions` until the answer is dropped. `Ok(None)`
    /// when one of them names a pane that is gone by now: herdr refuses all of
    /// them for it, and the right answer is to look again at which there are.
    pub(super) async fn subscribe(
        &self,
        subscriptions: Vec<Value>,
    ) -> Result<Option<Subscription>> {
        const METHOD: &str = "events.subscribe";
        let socket = self.socket().await?;
        match ask(&socket, METHOD, json!({ "subscriptions": subscriptions })).await {
            Ok((_, (lines, write))) => Ok(Some(Subscription {
                lines,
                _write: write,
            })),
            Err(ApiError::Refused { code, .. }) if code == "pane_not_found" => Ok(None),
            Err(e) => Err(self.say(&socket, METHOD, e)),
        }
    }

    fn say(&self, socket: &Path, method: &str, error: ApiError) -> FactoryError {
        let why = match error {
            ApiError::Connect(e) => {
                self.set_socket(None);
                format!("cannot reach herdr's API socket {}: {e}", socket.display())
            }
            ApiError::Refused { code, message } => {
                format!("herdr refused `{method}`: {message} [{code}]")
            }
            ApiError::Other(e) => format!("herdr `{method}`: {e}"),
        };
        FactoryError::adapter(ADAPTER, why)
    }
}

/// An open subscription. herdr closes the connection when it is sent a second
/// request, so a subscription is never changed, only replaced.
pub(super) struct Subscription {
    lines: Lines<BufReader<OwnedReadHalf>>,
    /// herdr takes a closed write half for a client that left.
    _write: OwnedWriteHalf,
}

impl Subscription {
    /// The next event. `None` once the connection is over, whatever ended it.
    /// Dropping this future loses nothing.
    pub(super) async fn next(&mut self) -> Option<Value> {
        let line = self.lines.next_line().await.ok()??;
        // A line nobody can read is no reason to stop listening.
        Some(serde_json::from_str(&line).unwrap_or(Value::Null))
    }
}

enum ApiError {
    /// The socket was not there to talk to.
    Connect(std::io::Error),
    /// herdr answered, with an error.
    Refused {
        code: String,
        message: String,
    },
    Other(String),
}

type Connection = (Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf);

/// One request and its answer, with the connection they went over.
async fn ask(
    socket: &Path,
    method: &str,
    params: Value,
) -> std::result::Result<(Value, Connection), ApiError> {
    let asked = async {
        let mut connection = open(socket, method, params).await?;
        Ok((answer(&mut connection.0).await?, connection))
    };
    let late = || {
        Err(ApiError::Other(format!(
            "no answer within {} s",
            ANSWERS_WITHIN.as_secs()
        )))
    };
    tokio::time::timeout(ANSWERS_WITHIN, asked)
        .await
        .unwrap_or_else(|_| late())
}

async fn open(
    socket: &Path,
    method: &str,
    params: Value,
) -> std::result::Result<Connection, ApiError> {
    let stream = tokio::net::UnixStream::connect(socket)
        .await
        .map_err(ApiError::Connect)?;
    let (read, mut write) = stream.into_split();
    let request = json!({ "id": format!("factory:{method}"), "method": method, "params": params });
    let mut line = serde_json::to_vec(&request).map_err(|e| ApiError::Other(e.to_string()))?;
    line.push(b'\n');
    write
        .write_all(&line)
        .await
        .map_err(|e| ApiError::Other(e.to_string()))?;
    Ok((BufReader::new(read).lines(), write))
}

/// The one line that answers a request, unwrapped to its `result`.
async fn answer(
    lines: &mut Lines<BufReader<OwnedReadHalf>>,
) -> std::result::Result<Value, ApiError> {
    let line = lines
        .next_line()
        .await
        .map_err(|e| ApiError::Other(e.to_string()))?
        .ok_or_else(|| ApiError::Other("it closed the connection without an answer".into()))?;
    let value: Value = serde_json::from_str(line.trim())
        .map_err(|e| ApiError::Other(format!("unreadable answer: {e}")))?;
    if let Some(err) = value.get("error") {
        return Err(ApiError::Refused {
            code: err
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("error")
                .to_string(),
            message: err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        });
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one loop that waits for events asks this on every new connection.
    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn a_herdr_that_does_not_say_where_its_socket_is_holds_nobody_up() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("factory-herdr-api-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("herdr");
        std::fs::write(&bin, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let why = HerdrApi::new(bin.display().to_string())
            .panes()
            .await
            .unwrap_err()
            .to_string();
        assert!(why.contains("within 10 s"), "{why}");
        std::fs::remove_dir_all(dir).ok();
    }
}
