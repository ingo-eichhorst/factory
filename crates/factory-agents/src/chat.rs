//! A harness's own conversation, read as a chat: what a person said, what the
//! agent answered, and one line for each thing it did in between. For a page
//! that is no use as a terminal -- a phone has no arrow keys, and a grid of
//! 200 columns does not fit on it.
//!
//! Nothing is kept: the file the harness writes is read from its end each
//! time, so what the page shows is what the harness itself would resume.

use crate::runtime::Screen;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    Person,
    Agent,
    /// Something the agent did: `text` is one line about it.
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub from: Speaker,
    pub text: String,
    /// As the harness wrote it: RFC 3339.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// The tool's name, for `Speaker::Tool`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

/// One standing agent as a chat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChat {
    pub id: String,
    /// What its runtime says it is doing: `idle`, `working`, `blocked`, …
    pub activity: String,
    /// Names what `messages` was read from. Sent back as `known`, it saves
    /// reading and sending the same again.
    pub version: String,
    /// `None`: nothing new since `known`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<ChatMessage>>,
    /// Whether something was said before the first of these.
    #[serde(default)]
    pub more: bool,
    /// Why there is no conversation to show, when there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Its screen, while a message would not reach it: a permission prompt or
    /// a menu is on the screen and in no conversation file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen: Option<Screen>,
}

/// Where a conversation is written, and how one line of it reads.
#[derive(Debug, Clone)]
pub struct Transcript {
    pub path: PathBuf,
    /// The messages in one entry: none for the bookkeeping that is most of
    /// these files, several for an answer that also used tools.
    pub entry: fn(&Value) -> Vec<ChatMessage>,
}

/// The first look at the end of a file. A conversation of days is many
/// megabytes, nearly all of it tool output nobody sees here.
const FIRST_LOOK: u64 = 1024 * 1024;
const LAST_LOOK: u64 = 64 * 1024 * 1024;

impl Transcript {
    /// Changes whenever something is written.
    pub fn version(&self) -> std::io::Result<String> {
        let meta = std::fs::metadata(&self.path)?;
        let at = meta.modified()?.duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        Ok(format!("{}-{}", meta.len(), at.as_millis()))
    }

    /// The last `limit` things said, with what was done between them, oldest
    /// first; and whether there is more before them.
    pub fn tail(&self, limit: usize) -> std::io::Result<(Vec<ChatMessage>, bool)> {
        let mut file = std::fs::File::open(&self.path)?;
        let len = file.metadata()?.len();
        let mut look = FIRST_LOOK;
        loop {
            let start = len.saturating_sub(look);
            file.seek(SeekFrom::Start(start))?;
            let mut bytes = Vec::new();
            (&mut file).take(len - start).read_to_end(&mut bytes)?;
            let text = String::from_utf8_lossy(&bytes);
            // Looking into the middle of a file starts in the middle of a line.
            let text = if start == 0 { &text[..] } else { text.split_once('\n').map_or("", |(_, rest)| rest) };
            let mut messages: Vec<ChatMessage> = text
                .lines()
                // The last line may still be on its way to the disk.
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .flat_map(|entry| (self.entry)(&entry))
                .collect();
            let said = messages.iter().filter(|m| m.from != Speaker::Tool).count();
            if said < limit && start > 0 && look < LAST_LOOK {
                look *= 4;
                continue;
            }
            let mut skip = said.saturating_sub(limit);
            let cut = if skip == 0 {
                0
            } else {
                messages
                    .iter()
                    .position(|m| {
                        if m.from != Speaker::Tool {
                            if skip == 0 {
                                return true;
                            }
                            skip -= 1;
                        }
                        false
                    })
                    .unwrap_or(0)
            };
            messages.drain(..cut);
            return Ok((messages, cut > 0 || start > 0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(entry: &Value) -> Vec<ChatMessage> {
        let from = match entry["from"].as_str() {
            Some("person") => Speaker::Person,
            Some("agent") => Speaker::Agent,
            Some("tool") => Speaker::Tool,
            _ => return Vec::new(),
        };
        vec![ChatMessage { from, text: entry["text"].as_str().unwrap_or_default().into(), at: None, tool: None }]
    }

    fn written(name: &str, lines: &str) -> Transcript {
        let path = std::env::temp_dir().join(format!("factory-chat-{name}-{}.jsonl", std::process::id()));
        std::fs::write(&path, lines).unwrap();
        Transcript { path, entry: said }
    }

    fn texts(messages: &[ChatMessage]) -> Vec<&str> {
        messages.iter().map(|m| m.text.as_str()).collect()
    }

    #[test]
    fn the_last_things_said_come_with_what_was_done_between_them() {
        let t = written(
            "tail",
            "{\"from\":\"person\",\"text\":\"a\"}\n{\"from\":\"tool\",\"text\":\"t1\"}\nnot json\n{\"other\":1}\n\
             {\"from\":\"agent\",\"text\":\"b\"}\n{\"from\":\"tool\",\"text\":\"t2\"}\n{\"from\":\"agent\",\"text\":\"c\"}\n{\"from\":\"ag",
        );
        let (all, more) = t.tail(10).unwrap();
        assert_eq!((texts(&all), more), (vec!["a", "t1", "b", "t2", "c"], false), "a half-written last line is not there yet");
        let (last, more) = t.tail(2).unwrap();
        assert_eq!((texts(&last), more), (vec!["b", "t2", "c"], true));
        assert_eq!(t.tail(3).unwrap().1, false, "nothing before the first");
        std::fs::remove_file(&t.path).unwrap();
    }

    #[test]
    fn a_long_file_is_read_from_its_end_and_further_back_when_that_says_too_little() {
        let noise = format!("{{\"other\":\"{}\"}}\n", "ä".repeat(600_000));
        let t = written(
            "long",
            &format!("{{\"from\":\"person\",\"text\":\"first\"}}\n{noise}{noise}{{\"from\":\"agent\",\"text\":\"last\"}}\n"),
        );
        assert_eq!(t.tail(1).map(|(m, more)| (m[0].text.clone(), more)).unwrap(), ("last".into(), true));
        let (both, more) = t.tail(2).unwrap();
        assert_eq!((texts(&both), more), (vec!["first", "last"], false));
        let before = t.version().unwrap();
        std::fs::write(&t.path, "{\"from\":\"person\",\"text\":\"new\"}\n").unwrap();
        assert_ne!(t.version().unwrap(), before);
        std::fs::remove_file(&t.path).unwrap();
    }
}
