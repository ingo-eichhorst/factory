//! `factory work` (#476): what a permanent agent does in its own conversation, as a task. The
//! session's own token says who is speaking, so there is nothing here to name another agent with.
//! Nothing any of it does ends or interrupts that conversation.
use crate::client::Client;
use crate::{parse_time, print};
use anyhow::Result;
use clap::{Subcommand, ValueEnum};
use factory_core::direct::{TurnEvent, WorkAnswer, WorkAsk, WorkCall};
use factory_core::protocol::{Payload, Request};
use std::time::Duration;

#[derive(Subcommand)]
pub(crate) enum WorkCmd {
    /// Say what you are about to do, and how long it will take. For anything
    /// that takes more than about two minutes; an answer needs no task.
    Start {
        /// A few words of your own. Not needed where only times are kept.
        title: Option<String>,
        /// Your working time, such as 40m or 1h30m, without waiting for an
        /// answer. Required.
        #[arg(long, value_name = "DURATION", value_parser = parse_time)]
        estimate: Option<u64>,
    },
    /// Something worth knowing happened, or the estimate changed.
    Progress {
        text: Option<String>,
        /// What you expect for the whole task now. The first estimate is kept
        /// beside it.
        #[arg(long, value_name = "DURATION", value_parser = parse_time)]
        estimate: Option<u64>,
    },
    /// You stop here until somebody answers. That time is not working time.
    Waiting {
        /// What for.
        text: Option<String>,
    },
    /// It is finished.
    Done {
        /// What came of it, in one or two lines.
        result: Option<String>,
    },
    /// You gave it up.
    Failed {
        /// Why.
        why: Option<String>,
    },
    /// Which task of yours is open.
    Status,
    /// Not for agents: what the harness's own hooks call when a turn begins,
    /// uses a tool or ends. Never fails, and passes on nothing of what the
    /// hook was handed.
    #[command(hide = true)]
    Turn {
        #[arg(long, value_enum)]
        event: TurnArg,
    },
}

impl WorkCmd {
    /// A harness's hook: it must not fail, whatever it cannot find.
    pub(crate) fn is_hook(&self) -> bool {
        matches!(self, Self::Turn { .. })
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum TurnArg {
    Prompt,
    Tool,
    Stop,
}

/// The longest a hook may hold up a turn.
const HOOK_PATIENCE: Duration = Duration::from_secs(2);

pub(crate) async fn run(client: Client, command: WorkCmd, json: bool) -> Result<()> {
    let call = match command {
        WorkCmd::Turn { event } => return turn(client, event).await,
        WorkCmd::Start { title, estimate } => WorkCall::Start { title, estimate_seconds: estimate },
        WorkCmd::Progress { text, estimate } => WorkCall::Progress { text, estimate_seconds: estimate },
        WorkCmd::Waiting { text } => WorkCall::Waiting { text },
        WorkCmd::Done { result } => WorkCall::Done { text: result },
        WorkCmd::Failed { why } => WorkCall::Failed { text: why },
        WorkCmd::Status => WorkCall::Status,
    };
    let payload = client.send(Request::Work(WorkAsk::from(call))).await?;
    print(&payload, json, |p| match p {
        Payload::Work { work } => Some(match &work.task {
            Some(id) => format!("{}  (task {id})", work.text),
            None => work.text.clone(),
        }),
        _ => None,
    })
}

/// A hook runs inside the agent's turn: whatever goes wrong here, the turn
/// goes on as if it had not been there.
async fn turn(client: Client, event: TurnArg) -> Result<()> {
    // Always read, so the harness never writes into a closed pipe.
    let of_a_helper = tokio::task::spawn_blocking(|| from_a_helper(std::io::stdin().lock()));
    let of_a_helper = tokio::time::timeout(HOOK_PATIENCE, of_a_helper).await;
    // A helper agent's tool calls are not this agent's turn, and a reminder
    // would land with the helper.
    let told = match of_a_helper {
        Ok(Ok(false)) => {
            let event = match event {
                TurnArg::Prompt => TurnEvent::Prompt,
                TurnArg::Tool => TurnEvent::Tool,
                TurnArg::Stop => TurnEvent::Stop,
            };
            let asked = client.send(Request::Work(WorkAsk::from(WorkCall::Turn { event })));
            tokio::time::timeout(HOOK_PATIENCE, asked).await.ok().and_then(|sent| sent.ok())
        }
        _ => None,
    };
    if let Some(Payload::Work { work }) = told {
        if let Some(line) = reminder(&work) {
            println!("{line}");
        }
    }
    // The reader may still sit on a pipe nobody closes; it must not hold the turn.
    std::process::exit(0)
}

/// What Claude Code adds to the conversation after a tool call, from a hook
/// that answers with this.
fn reminder(work: &WorkAnswer) -> Option<String> {
    let text = work.remind.as_ref()?;
    Some(
        serde_json::json!({
            "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": text }
        })
        .to_string(),
    )
}

/// Whether the hook fired inside a helper agent. Everything else in the
/// payload -- the prompt, a tool's input and output -- is skipped as it is
/// read and never held.
fn from_a_helper(payload: impl std::io::Read) -> bool {
    #[derive(serde::Deserialize)]
    struct Origin {
        #[serde(default)]
        agent_id: Option<serde::de::IgnoredAny>,
    }
    serde_json::from_reader::<_, Origin>(std::io::BufReader::new(payload)).is_ok_and(|o| o.agent_id.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reminder_is_what_claude_code_reads_and_nothing_else_is_printed() {
        assert_eq!(reminder(&WorkAnswer::default()), None);
        let work = WorkAnswer { remind: Some("open a task".into()), ..Default::default() };
        let line: serde_json::Value = serde_json::from_str(&reminder(&work).unwrap()).unwrap();
        assert_eq!(line["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        assert_eq!(line["hookSpecificOutput"]["additionalContext"], "open a task");
    }

    #[test]
    fn only_a_helper_agents_hook_is_told_apart() {
        let own = r#"{"session_id":"s","hook_event_name":"PostToolUse","tool_input":{"command":"ls"},"tool_response":"x"}"#;
        let helper = r#"{"session_id":"s","agent_id":"a1","agent_type":"Explore","tool_response":"x"}"#;
        assert!(!from_a_helper(own.as_bytes()));
        assert!(from_a_helper(helper.as_bytes()));
        assert!(!from_a_helper(&b"not json"[..]), "what cannot be read is the agent's own");
        assert!(!from_a_helper(&b""[..]));
    }
}
