//! L2's other way out (`#463`): one mail to a channel of kind `email`.
//!
//! As with a bot, the login and both addresses are read from their sources
//! when a send needs them and reach `curl` on its stdin, never on a command
//! line; whatever `curl` says on failure is redacted before it leaves here.
//! What is special to mail is how it can go wrong: a server that had the
//! whole mail and then broke off may have taken it. That one counts as sent
//! (`Receipt::Unconfirmed`) and is written into the repeat ledger like one
//! that was confirmed, so nobody gets it twice.

use crate::channels::{curl, read, refused, Staging};
use crate::l2_service::L2Service;
use chrono::Utc;
use factory_core::error::{FactoryError, Result};
use factory_core::secrets::SecretDecl;
use factory_environment::channel_ledger::SentRecord;
use factory_environment::channels::{self as ch, ChannelDecl, Outgoing, Receipt};
use factory_environment::mail::{self, Mail, Outcome, Server};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// How long `curl` may take for one mail, and for the connection alone.
const SEND_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How much longer it is waited for: `curl` gives a server that stopped
/// answering two minutes of its own, whatever it was told to take at most.
const GRACE: Duration = Duration::from_secs(150);

impl L2Service<'_> {
    /// `deliver`, for a channel of kind `email`.
    pub(crate) async fn deliver_mail(&self, channel: &ChannelDecl, outgoing: Outgoing, catalogue: &[SecretDecl]) -> Result<Receipt> {
        if !outgoing.files.is_empty() || outgoing.reply_to.is_some() || !outgoing.buttons.is_empty() {
            return Err(refused(format!("the channel {} is a mail address: it takes a text, no file, no reply and no buttons", channel.name)));
        }
        let digest = outgoing.digest(&[]);
        let mailing = self.state.channels.mailing(&channel.name);
        let _one = mailing.lock().await;
        if let Some(before) = self.went_before(&channel.name, &digest).await? {
            return Ok(before);
        }

        let server = Server::parse(channel.smtp.as_deref().unwrap_or_default()).map_err(refused)?;
        let from = read(channel, channel.from.as_ref(), "from", catalogue).await?;
        let to = read(channel, channel.to.as_ref(), "to", catalogue).await?;
        let (from, to) = (from.trim(), to.trim());
        let login = match (&channel.user, &channel.password) {
            (Some(user), Some(password)) => {
                Some((read(channel, Some(user), "user", catalogue).await?, read(channel, Some(password), "password", catalogue).await?))
            }
            _ => None,
        };
        let login = login.as_ref().map(|(user, password)| (user.trim(), password.trim()));
        let hidden = [from, to, login.map_or("", |l| l.0), login.map_or("", |l| l.1)];
        let failed = |why: String| FactoryError::adapter(format!("channel {}", channel.name), ch::redact(&why, &hidden));

        // The same send tried again is the same mail to whoever reads it.
        let named = outgoing.nonce.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let first = outgoing.text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
        let message = mail::compose(&Mail {
            from,
            to,
            subject: outgoing.subject.as_deref().unwrap_or(first),
            text: &outgoing.text,
            html: outgoing.html.as_deref(),
            id: &ch::sha256_hex(format!("{}\u{0}{named}", channel.name).as_bytes())[..32],
            date: Utc::now(),
        })
        .map_err(failed)?;
        let staging = Staging::new().map_err(failed)?;
        let file = staging.write("mail", message.as_bytes()).map_err(failed)?;
        let config = mail::curl_config(&server, login, from, to, &file).map_err(failed)?;
        let confirmed = match hand_in(&config, message.len(), SEND_TIMEOUT, GRACE).await.map_err(failed)? {
            Outcome::Taken => true,
            Outcome::Unconfirmed => false,
            Outcome::Failed(why) => return Err(failed(format!("{why}; nothing was sent"))),
        };
        drop(staging);

        let id = uuid::Uuid::new_v4().to_string();
        self.remember(SentRecord {
            id: id.clone(),
            channel: channel.name.clone(),
            digest,
            run: outgoing.run.clone(),
            task: outgoing.task.clone(),
            sent_at: Utc::now(),
            messages: 1,
            documents: 0,
            bytes: message.len() as u64,
        })
        .await;
        Ok(if confirmed { Receipt::Sent { id, messages: Vec::new(), documents: Vec::new() } } else { Receipt::Unconfirmed { id } })
    }
}

/// `curl` with `config` on its stdin, and what its error output says became
/// of the `bytes` it was to hand in.
async fn hand_in(config: &str, bytes: usize, limit: Duration, grace: Duration) -> std::result::Result<Outcome, String> {
    let curl = curl().ok_or("curl is not on the daemon's PATH")?;
    let staging = Staging::new()?;
    // A file, and not a pipe: what it said so far is there when it is ended.
    let said = staging.write("said", b"")?;
    let errors = std::fs::OpenOptions::new().append(true).open(&said).map_err(|e| format!("could not stage its output: {e}"))?;
    let mut child = tokio::process::Command::new(&curl)
        // `-q` comes first or does nothing: no ~/.curlrc may add to this.
        .args(["-q", "--silent", "--show-error", "--proto", "=smtp,smtps", "--connect-timeout"])
        .arg(CONNECT_TIMEOUT.as_secs().to_string())
        .arg("--max-time")
        .arg(limit.as_secs().to_string())
        .args(["--write-out", mail::WRITE_OUT, "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(errors)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("could not start curl: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("curl has no stdin")?;
    stdin.write_all(config.as_bytes()).await.map_err(|e| format!("could not hand curl its request: {e}"))?;
    drop(stdin);
    let ended = match tokio::time::timeout(limit + grace, child.wait()).await {
        Ok(status) => {
            status.map_err(|e| format!("curl failed: {e}"))?;
            true
        }
        Err(_) => {
            let _ = child.kill().await;
            false
        }
    };
    let said = std::fs::read(&said).unwrap_or_default();
    Ok(mail::outcome(&String::from_utf8_lossy(&said), bytes, ended))
}
