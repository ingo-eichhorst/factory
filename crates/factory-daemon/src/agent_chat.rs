//! A standing agent as a chat (`ui/js/chat.js`): its conversation read from
//! the harness's own file, one message handed over the way a task is, and its
//! screen for the moments a chat has no words for -- a permission prompt, a
//! menu.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use factory_core::adapter::agent::{Agent, LiveConversation};
use factory_core::adapter::runtime::{AgentRuntime, RuntimeStatus};
use factory_core::agent::AgentSession;
use factory_core::chat::AgentChat;
use factory_core::error::{FactoryError, Result};
use factory_core::task::SessionRef;

use crate::l3_service::{L3Service, Presence};

/// An open page asks every second or two, and finding out which conversation
/// an agent is in starts a process or several. So the answer is kept: briefly
/// where it is quickly had, since `/clear` moves to another one, and longer
/// where only the runtime's usage names it, which can take seconds.
const QUICK: Duration = Duration::from_secs(5);
const SLOW: Duration = Duration::from_secs(30);

#[derive(Default)]
pub(crate) struct Chats {
    places: Mutex<HashMap<String, Place>>,
}

struct Place {
    until: Instant,
    /// The session it was found in: a restarted agent is asked again.
    session: SessionRef,
    conversation: In,
}

/// The conversation an agent is in.
#[derive(Clone)]
enum In {
    This(String),
    /// One that nothing has been said in yet, so there is no file of it.
    New,
    /// Neither the harness nor the runtime names it.
    Unnamed,
}

fn takes_a_message(status: RuntimeStatus) -> bool {
    matches!(status, RuntimeStatus::Idle | RuntimeStatus::Working)
}

impl L3Service<'_> {
    pub async fn agent_chat(&self, id: &str, known: Option<&str>, limit: usize) -> Result<AgentChat> {
        let agent = self.require_agent(id).await?;
        let Some(session) = &agent.session else {
            return Err(FactoryError::BadRequest(format!("{id} is not up")));
        };
        self.state.attention.touch(&agent.id);
        let registry = self.wiring.registry();
        let runtime = registry.runtime(&session.runtime)?;
        let status = runtime.status(session).await.unwrap_or(RuntimeStatus::Unknown);
        let mut chat = AgentChat {
            id: agent.id.clone(),
            activity: status.as_str().to_string(),
            version: String::new(),
            messages: None,
            more: false,
            problem: None,
            screen: None,
        };
        match registry.agent(&agent.agent) {
            Ok(adapter) => self.read_chat(&agent, session, runtime.as_ref(), adapter.as_ref(), known, limit, &mut chat).await,
            Err(e) => chat.problem = Some(e.to_string()),
        }
        if chat.problem.is_some() || !takes_a_message(status) {
            chat.screen = runtime.screen(session).await.unwrap_or_default();
        }
        Ok(chat)
    }

    #[allow(clippy::too_many_arguments)]
    async fn read_chat(
        &self,
        agent: &AgentSession,
        session: &SessionRef,
        runtime: &dyn AgentRuntime,
        adapter: &dyn Agent,
        known: Option<&str>,
        limit: usize,
        chat: &mut AgentChat,
    ) {
        let found = self.chat_of(agent, session, runtime, adapter).await;
        let file = match &found {
            In::This(conversation) => adapter.transcript(conversation).map(|file| (conversation.clone(), file)),
            In::New | In::Unnamed => None,
        };
        let Some((conversation, transcript)) = file else {
            chat.version = "none".into();
            chat.messages = Some(Vec::new());
            chat.problem = match found {
                In::New => None,
                In::Unnamed => Some(format!("{} does not say which conversation it is in, so here is its screen.", agent.agent)),
                In::This(_) => Some(format!("Factory finds no conversation of {} it can read, so here is its screen.", agent.agent)),
            };
            return;
        };
        let known = known.map(String::from);
        // Megabytes of JSON, so off the threads that answer everybody else.
        let read = tokio::task::spawn_blocking(move || {
            let version = format!("{conversation}:{limit}:{}", transcript.version()?);
            if known.as_deref() == Some(version.as_str()) {
                return Ok((version, None));
            }
            Ok::<_, std::io::Error>((version, Some(transcript.tail(limit)?)))
        })
        .await;
        match read {
            Ok(Ok((version, tail))) => {
                chat.version = version;
                if let Some((messages, more)) = tail {
                    chat.messages = Some(messages);
                    chat.more = more;
                }
            }
            // The harness has named it and not written to it yet.
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                chat.version = "none".into();
                chat.messages = Some(Vec::new());
            }
            Ok(Err(e)) => chat.problem = Some(format!("The conversation could not be read: {e}")),
            Err(e) => chat.problem = Some(format!("The conversation could not be read: {e}")),
        }
    }

    /// The conversation this instance is in now: from the harness by process,
    /// else from the runtime, else from its usage, else the one last noted on
    /// the instance's row.
    async fn chat_of(&self, agent: &AgentSession, session: &SessionRef, runtime: &dyn AgentRuntime, adapter: &dyn Agent) -> In {
        {
            let places = self.state.chats.places.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(place) = places.get(&agent.id).filter(|p| p.until > Instant::now() && p.session == *session) {
                return place.conversation.clone();
            }
        }
        let processes = runtime.processes(session).await.unwrap_or_default();
        let (conversation, keep) = match processes.iter().find_map(|p| adapter.live_conversation(p.pid)) {
            Some(LiveConversation::In(id)) => (In::This(id), QUICK),
            Some(LiveConversation::Empty(_)) => (In::New, QUICK),
            None => if let Some(id) = runtime.conversation(session).await.ok().flatten() {
                (In::This(id), QUICK)
            } else {
                let usage = runtime.usage(session).await.ok().flatten();
                let named = usage.and_then(|usage| usage.session_for_adapter(&agent.agent).map(String::from));
                (named.or_else(|| agent.conversation.clone()).map_or(In::Unnamed, In::This), SLOW)
            }
        };
        let place = Place { until: Instant::now() + keep, session: session.clone(), conversation: conversation.clone() };
        self.state.chats.places.lock().unwrap_or_else(|p| p.into_inner()).insert(agent.id.clone(), place);
        conversation
    }

    /// One message, submitted as a task is: the runtime presses Enter.
    pub async fn agent_say(&self, id: &str, text: &str) -> Result<()> {
        let refuse = |why: String| Err(FactoryError::BadRequest(why));
        let text = text.trim();
        if text.is_empty() {
            return refuse("there is nothing to say".into());
        }
        let agent = self.require_agent(id).await?;
        let Some(session) = &agent.session else {
            return refuse(format!("{id} is not up"));
        };
        let runtime = self.wiring.registry().runtime(&session.runtime)?;
        if !runtime.takes_messages(session) {
            return refuse(format!("{id} has no agent in its session to talk to"));
        }
        // Enter on a permission prompt is an answer nobody gave.
        let status = runtime.status(session).await?;
        if !takes_a_message(status) {
            return refuse(match status {
                RuntimeStatus::Blocked => format!("{id} is asking something on its screen. Answer that first, then send this."),
                other => format!("{id} is {} and takes no message now", other.as_str()),
            });
        }
        self.state.attention.saw(&agent.id, Presence::Typed);
        // The runtime's own command line would read a leading dash as a flag.
        let text = if text.starts_with('-') { format!(" {text}") } else { text.to_string() };
        runtime.submit(session, &text).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::tests::{chat_file, recording_engine};
    use factory_core::chat::Speaker;

    const KEEPER: &str = "name: demo\npath: .\nruntime: stub\nagents:\n  - name: keeper\n    harness: bypid\n    lifetime: permanent\n";

    #[tokio::test]
    async fn a_chat_is_read_from_the_conversation_the_agent_is_in_and_only_when_it_moved() {
        let (engine, stub, root) = recording_engine(KEEPER);
        engine.l3_service().reconcile_agents().await;
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        stub.set_processes("demo/keeper", &[4242]);
        let file = chat_file("by-pid");
        std::fs::write(&file, "{\"person\":\"hello\"}\n{\"agent\":\"hi\"}\n").unwrap();

        let chat = engine.l3_service().agent_chat("demo/keeper", None, 40).await.unwrap();
        let said: Vec<_> = chat.messages.as_ref().unwrap().iter().map(|m| (m.from, m.text.as_str())).collect();
        assert_eq!(said, [(Speaker::Person, "hello"), (Speaker::Agent, "hi")]);
        assert_eq!((chat.activity.as_str(), chat.more, &chat.problem), ("idle", false, &None));

        let again = engine.l3_service().agent_chat("demo/keeper#1", Some(&chat.version), 40).await.unwrap();
        assert_eq!((again.messages, again.version), (None, chat.version.clone()), "nothing new");
        let fewer = engine.l3_service().agent_chat("demo/keeper", Some(&chat.version), 1).await.unwrap();
        assert_eq!((fewer.messages.unwrap().len(), fewer.more), (1, true), "another length is another answer");
        std::fs::write(&file, "{\"person\":\"hello\"}\n{\"agent\":\"hi\"}\n{\"person\":\"more\"}\n").unwrap();
        let moved = engine.l3_service().agent_chat("demo/keeper", Some(&chat.version), 40).await.unwrap();
        assert_eq!(moved.messages.unwrap().len(), 3);

        std::fs::remove_file(&file).unwrap();
        let gone = engine.l3_service().agent_chat("demo/keeper", None, 40).await.unwrap();
        assert!(gone.problem.is_some() && gone.messages.unwrap().is_empty());
        assert!(engine.l3_service().agent_chat("demo/nobody", None, 40).await.is_err());

        for (pids, stuck) in [(&[5150][..], false), (&[17][..], true)] {
            // What was found is kept for a few seconds.
            engine.l3_service().state.chats.places.lock().unwrap().clear();
            stub.set_processes("demo/keeper", pids);
            let chat = engine.l3_service().agent_chat("demo/keeper", None, 40).await.unwrap();
            assert_eq!((chat.messages.unwrap().len(), chat.problem.is_some()), (0, stuck), "{pids:?}");
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[tokio::test]
    async fn a_message_is_submitted_unless_it_would_answer_a_question() {
        let (engine, stub, root) = recording_engine(KEEPER);
        engine.l3_service().reconcile_agents().await;
        let say = |text: &'static str| {
            let engine = engine.clone();
            async move { engine.l3_service().agent_say("demo/keeper", text).await.map_err(|e| e.to_string()) }
        };
        for (status, taken) in [
            (RuntimeStatus::Idle, true),
            (RuntimeStatus::Working, true),
            (RuntimeStatus::Blocked, false),
            (RuntimeStatus::Unknown, false),
            (RuntimeStatus::Gone, false),
        ] {
            stub.set_status("demo/keeper", status);
            assert_eq!(say("go on").await.is_ok(), taken, "{}", status.as_str());
        }
        stub.set_status("demo/keeper", RuntimeStatus::Blocked);
        assert!(say("yes").await.unwrap_err().contains("asking something"));
        stub.set_status("demo/keeper", RuntimeStatus::Idle);
        assert!(say(" \n ").await.is_err());
        say("- first\n- second\n").await.unwrap();
        assert_eq!(stub.said(), ["go on", "go on", " - first\n- second"]);
        std::fs::remove_dir_all(root).ok();
    }
}
