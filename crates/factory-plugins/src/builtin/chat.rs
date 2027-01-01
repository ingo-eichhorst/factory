//! What each built-in harness writes of a conversation, read as a chat: where
//! the file of one conversation is, and what one line of it says.

use factory_core::adapter::agent::Transcript;
use factory_core::chat::{ChatMessage, Speaker};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The file `conversation` is written to, under the harness's own home.
pub(super) fn transcript(harness: &str, home: &Path, conversation: &str) -> Option<Transcript> {
    // A name from the runtime or the harness, but it ends up in a path.
    let plain = !conversation.is_empty() && !conversation.contains(['/', '\\']) && !conversation.starts_with('.');
    let (path, entry): (_, fn(&Value) -> Vec<ChatMessage>) = match harness {
        "claude" if plain => {
            let name = format!("{conversation}.jsonl");
            (newest(folders(&home.join("projects")).into_iter().map(|p| p.join(&name)))?, claude_entry)
        }
        "codex" if plain => {
            let ending = format!("-{conversation}.jsonl");
            (newest(files_below(&home.join("sessions"), 3).into_iter().filter(|p| name_ends(p, &ending)))?, codex_entry)
        }
        // The runtime names a pi session by its file, `<timestamp>_<id>`; a
        // restart and pi itself by the id alone.
        "pi" if plain => {
            let (whole, ending) = (format!("{conversation}.jsonl"), format!("_{conversation}.jsonl"));
            let found = files_below(&home.join("agent/sessions"), 1)
                .into_iter()
                .filter(|p| name_ends(p, &ending) || p.file_name().is_some_and(|n| n == whole.as_str()));
            (newest(found)?, pi_entry)
        }
        // herdr names it by its path. Only one of pi's own files, whatever
        // the path says; and pi writes it with its first answer, not before.
        "pi" => {
            let (path, folder) = (PathBuf::from(conversation), home.join("agent/sessions"));
            let own = path.extension().is_some_and(|e| e == "jsonl")
                && path.starts_with(&folder)
                && !path.components().any(|part| part == std::path::Component::ParentDir);
            if !own {
                return None;
            }
            (path, pi_entry)
        }
        _ => return None,
    };
    Some(Transcript { path, entry })
}

fn folders(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|all| all.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect()).unwrap_or_default()
}

fn files_below(dir: &Path, depth: u8) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .map(|entry| entry.path())
        .flat_map(|path| match path.is_dir() {
            true if depth > 0 => files_below(&path, depth - 1),
            true => Vec::new(),
            false => vec![path],
        })
        .collect()
}

fn name_ends(path: &Path, ending: &str) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.ends_with(ending))
}

/// A conversation continued from another folder can be in two.
fn newest(paths: impl Iterator<Item = PathBuf>) -> Option<PathBuf> {
    paths
        .filter_map(|path| Some((std::fs::metadata(&path).ok()?.modified().ok()?, path)))
        .max()
        .map(|(_, path)| path)
}

// ------------------------------------------------------------------ entries

/// An answer longer than this is cut: the terminal still has all of it.
const LONGEST: usize = 40_000;
/// A step is one line.
const STEP: usize = 160;

fn cut(text: &str, longest: usize) -> String {
    match text.char_indices().nth(longest) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

fn message(from: Speaker, text: &str, at: &Value) -> Option<ChatMessage> {
    let text = text.trim();
    (!text.is_empty()).then(|| ChatMessage { from, text: cut(text, LONGEST), at: at.as_str().map(String::from), tool: None })
}

/// One line about a tool call: what the call itself says it is for, else the
/// first thing in it that names something.
fn step(tool: &str, input: &Value, at: &Value) -> ChatMessage {
    const TELLING: [&str; 9] = ["description", "command", "cmd", "file_path", "path", "pattern", "query", "url", "prompt"];
    let told = TELLING
        .iter()
        .find_map(|key| input.get(key).and_then(Value::as_str))
        .or_else(|| input.as_str())
        .or_else(|| input.as_object().and_then(|all| all.values().find_map(Value::as_str)))
        .unwrap_or_default();
    // A comment for another program (`<!-- … -->`) is not for the reader.
    let told = told.split("<!--").next().unwrap_or_default();
    let line = told.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    ChatMessage { from: Speaker::Tool, text: cut(line, STEP), at: at.as_str().map(String::from), tool: Some(cut(tool, 60)) }
}

/// The text of `{type, text}` blocks, or of a plain string.
fn block_text(content: &Value, kinds: &[&str]) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str() {
                Some("image" | "input_image") => Some("[image]"),
                Some(kind) if kinds.contains(&kind) => block["text"].as_str(),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// What is between `<tag>` and `</tag>`, the first time.
fn inside<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, rest) = text.split_once(&format!("<{tag}>"))?;
    Some(rest.split_once(&format!("</{tag}>")).map_or(rest, |(inner, _)| inner).trim())
}

fn without<'a>(text: &'a str, tag: &str) -> String {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = String::new();
    let mut rest: &'a str = text;
    while let Some((before, after)) = rest.split_once(&open) {
        out.push_str(before);
        rest = after.split_once(&close).map_or("", |(_, after)| after);
    }
    out + rest
}

/// The text with `<tag …>` and `</tag …>` themselves taken out: Claude Code
/// puts them around what was pasted.
fn unwrapped(text: &str, tag: &str) -> String {
    let mut out = text.to_string();
    for open in [format!("<{tag}"), format!("</{tag}")] {
        while let Some(at) = out.find(&open) {
            let end = out[at..].find('>').map_or(out.len(), |n| at + n + 1);
            out.replace_range(at..end, "");
        }
    }
    out
}

/// What a person typed, out of what Claude Code writes into the same place on
/// its own: reminders, command output and notices of finished work.
fn claude_typed(text: &str) -> Option<String> {
    let text = unwrapped(&without(text, "system-reminder"), "pasted_content");
    let text = text.trim();
    if let Some(name) = inside(text, "command-name") {
        return Some(format!("{name} {}", inside(text, "command-args").unwrap_or_default()).trim().to_string());
    }
    if let Some(command) = inside(text, "bash-input") {
        return Some(format!("! {command}"));
    }
    let own = ["<local-command-", "<bash-stdout>", "<bash-stderr>", "<task-notification>"];
    (!own.iter().any(|tag| text.starts_with(tag))).then(|| text.to_string())
}

fn claude_entry(entry: &Value) -> Vec<ChatMessage> {
    let yes = |key: &str| entry[key].as_bool() == Some(true);
    if yes("isSidechain") || yes("isMeta") || yes("isCompactSummary") {
        return Vec::new();
    }
    let at = &entry["timestamp"];
    let by_a_person = |origin: &Value| origin["kind"].as_str().is_none_or(|kind| kind == "human");
    match entry["type"].as_str() {
        Some("user") if by_a_person(&entry["origin"]) => claude_typed(&block_text(&entry["message"]["content"], &["text"]))
            .and_then(|text| message(Speaker::Person, &text, at))
            .into_iter()
            .collect(),
        // Typed while it was working, and handed over in the middle of a turn.
        Some("attachment") if entry["attachment"]["type"] == "queued_command" && by_a_person(&entry["attachment"]["origin"]) => {
            claude_typed(&block_text(&entry["attachment"]["prompt"], &["text"]))
                .and_then(|text| message(Speaker::Person, &text, at))
                .into_iter()
                .collect()
        }
        Some("assistant") => entry["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => message(Speaker::Agent, block["text"].as_str()?, at),
                // What it says on its way, which its terminal shows as text
                // too. Thinking under any other name stays where it is.
                "thinking" if entry["thinkingDisplay"] == "updates" => message(Speaker::Agent, block["thinking"].as_str()?, at),
                "tool_use" => {
                    let (tool, input) = (block["name"].as_str()?, &block["input"]);
                    match tool {
                        "AskUserQuestion" => message(Speaker::Agent, &questions(input), at),
                        "ExitPlanMode" => message(Speaker::Agent, input["plan"].as_str().unwrap_or("The plan is ready."), at),
                        _ => Some(step(tool, input, at)),
                    }
                }
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// A question with its answers, as it would be asked in a chat.
fn questions(input: &Value) -> String {
    let all = input["questions"].as_array().into_iter().flatten();
    all.map(|q| {
        let options = q["options"].as_array().into_iter().flatten().enumerate().map(|(n, option)| {
            let about = option["description"].as_str().map(|d| format!(": {d}")).unwrap_or_default();
            format!("\n{}. **{}**{about}", n + 1, option["label"].as_str().unwrap_or_default())
        });
        format!("{}\n{}", q["question"].as_str().unwrap_or_default(), options.collect::<String>())
    })
    .collect::<Vec<_>>()
    .join("\n\n")
}

fn codex_entry(entry: &Value) -> Vec<ChatMessage> {
    let (at, payload) = (&entry["timestamp"], &entry["payload"]);
    let item = &payload["item"];
    let found = match (entry["type"].as_str(), payload["type"].as_str()) {
        // The turn as it was typed. The same turn's `response_item` carries
        // the instructions and the environment codex adds to it.
        (Some("event_msg"), Some("item_completed")) if item["type"] == "UserMessage" => {
            message(Speaker::Person, &block_text(&item["content"], &["text", "input_text"]), at)
        }
        (Some("event_msg"), Some("user_message")) => message(Speaker::Person, payload["message"].as_str().unwrap_or_default(), at),
        (Some("response_item"), Some("message")) if payload["role"] == "assistant" => {
            message(Speaker::Agent, &block_text(&payload["content"], &["output_text", "text"]), at)
        }
        (Some("response_item"), Some("function_call")) => {
            let arguments = payload["arguments"].as_str().and_then(|text| serde_json::from_str(text).ok()).unwrap_or(Value::Null);
            Some(step(payload["name"].as_str().unwrap_or("tool"), &arguments, at))
        }
        (Some("response_item"), Some("custom_tool_call")) => Some(step(payload["name"].as_str().unwrap_or("tool"), &payload["input"], at)),
        _ => None,
    };
    found.into_iter().collect()
}

fn pi_entry(entry: &Value) -> Vec<ChatMessage> {
    if entry["type"] != "message" {
        return Vec::new();
    }
    let (at, said) = (&entry["timestamp"], &entry["message"]);
    match said["role"].as_str() {
        Some("user") => message(Speaker::Person, &block_text(&said["content"], &["text"]), at).into_iter().collect(),
        Some("bashExecution") => message(Speaker::Person, &format!("! {}", said["command"].as_str().unwrap_or_default()), at).into_iter().collect(),
        Some("assistant") => said["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|block| match block["type"].as_str()? {
                "text" => message(Speaker::Agent, block["text"].as_str()?, at),
                "toolCall" => Some(step(block["name"].as_str()?, &block["arguments"], at)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn told(entry: fn(&Value) -> Vec<ChatMessage>, value: Value) -> Vec<(Speaker, String)> {
        entry(&value).into_iter().map(|m| (m.from, m.tool.map(|t| format!("{t}: ")).unwrap_or_default() + &m.text)).collect()
    }
    fn typed(text: &str) -> Vec<(Speaker, String)> {
        told(claude_entry, json!({"type": "user", "message": {"role": "user", "content": text}}))
    }
    fn person(text: &str) -> Vec<(Speaker, String)> {
        vec![(Speaker::Person, text.into())]
    }

    #[test]
    fn claude_shows_what_a_person_typed_and_nothing_it_wrote_there_itself() {
        assert_eq!(typed("hello"), person("hello"));
        assert_eq!(typed("<system-reminder>\nrules\n</system-reminder>\nhello <b>"), person("hello <b>"));
        assert_eq!(typed("<command-name>/clear</command-name>\n<command-message>clear</command-message>\n<command-args></command-args>"), person("/clear"));
        assert_eq!(typed("see\n<pasted_content id=\"a1\">\nx < y\n</pasted_content id=\"a1\">"), person("see\n\nx < y"));
        assert_eq!(typed("<bash-input> ls -l</bash-input>"), person("! ls -l"));
        for own in ["<bash-stdout>x</bash-stdout>", "<local-command-stdout></local-command-stdout>", "<task-notification>\nx", "<system-reminder>only</system-reminder>"] {
            assert_eq!(typed(own), vec![], "{own}");
        }
        let noted = |extra: Value| {
            let mut entry = json!({"type": "user", "message": {"content": [{"type": "text", "text": "hi"}, {"type": "image"}]}});
            entry.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            told(claude_entry, entry)
        };
        assert_eq!(noted(json!({"origin": {"kind": "human"}})), person("hi\n[image]"));
        for other in [json!({"origin": {"kind": "task-notification"}}), json!({"isMeta": true}), json!({"isSidechain": true}), json!({"isCompactSummary": true})] {
            assert_eq!(noted(other.clone()), vec![], "{other}");
        }
        let result = json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "output"}]}});
        assert_eq!(told(claude_entry, result), vec![]);
        let queued = |origin: &str| json!({"type": "attachment", "attachment": {"type": "queued_command", "prompt": "and this", "origin": {"kind": origin}}});
        assert_eq!(told(claude_entry, queued("human")), person("and this"));
        assert_eq!(told(claude_entry, queued("task-notification")), vec![]);
    }

    #[test]
    fn claude_answers_are_text_steps_and_questions_in_their_order() {
        let entry = json!({"type": "assistant", "timestamp": "2026-12-30T20:00:00Z", "message": {"content": [
            {"type": "thinking", "thinking": "hm"},
            {"type": "text", "text": "I look."},
            {"type": "tool_use", "name": "Bash", "input": {"command": "ls", "description": "List files <!-- {\"marker\":1} -->"}},
            {"type": "tool_use", "name": "Read", "input": {"file_path": "/a/b.rs"}},
            {"type": "tool_use", "name": "AskUserQuestion", "input": {"questions": [{"question": "Which?", "options": [{"label": "A", "description": "the first"}, {"label": "B"}]}]}},
        ]}});
        assert_eq!(claude_entry(&entry)[0].at.as_deref(), Some("2026-12-30T20:00:00Z"));
        assert_eq!(told(claude_entry, entry), vec![
            (Speaker::Agent, "I look.".into()),
            (Speaker::Tool, "Bash: List files".into()),
            (Speaker::Tool, "Read: /a/b.rs".into()),
            (Speaker::Agent, "Which?\n\n1. **A**: the first\n2. **B**".into()),
        ]);
    }

    #[test]
    fn claude_says_what_it_reports_on_its_way_and_not_what_it_thinks() {
        let thought = |display: Value, text: &str| {
            told(claude_entry, json!({"type": "assistant", "thinkingDisplay": display, "message": {"content": [{"type": "thinking", "thinking": text}]}}))
        };
        assert_eq!(thought(json!("updates"), "Half done.\n"), vec![(Speaker::Agent, "Half done.".into())]);
        assert_eq!(thought(json!("updates"), ""), vec![]);
        for display in [json!("summarized"), Value::Null] {
            assert_eq!(thought(display.clone(), "hm"), vec![], "{display}");
        }
    }

    #[test]
    fn codex_and_pi_say_each_thing_once() {
        let codex = |kind: &str, payload: Value| told(codex_entry, json!({"type": kind, "payload": payload}));
        assert_eq!(codex("event_msg", json!({"type": "item_completed", "item": {"type": "UserMessage", "content": [{"type": "text", "text": "go"}]}})), person("go"));
        assert_eq!(codex("response_item", json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>"}]})), vec![]);
        assert_eq!(codex("event_msg", json!({"type": "item_completed", "item": {"type": "AgentMessage", "content": [{"type": "Text", "text": "done"}]}})), vec![]);
        assert_eq!(codex("response_item", json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "done"}]})), vec![(Speaker::Agent, "done".into())]);
        assert_eq!(codex("response_item", json!({"type": "function_call", "name": "shell", "arguments": "{\"cmd\":\"ls\"}"})), vec![(Speaker::Tool, "shell: ls".into())]);
        assert_eq!(codex("response_item", json!({"type": "custom_tool_call", "name": "exec", "input": "\n  first line\nsecond"})), vec![(Speaker::Tool, "exec: first line".into())]);

        let pi = |message: Value| told(pi_entry, json!({"type": "message", "message": message}));
        assert_eq!(pi(json!({"role": "user", "content": [{"type": "text", "text": "go"}]})), person("go"));
        assert_eq!(pi(json!({"role": "system", "content": "rules"})), vec![]);
        assert_eq!(pi(json!({"role": "toolResult", "content": [{"type": "text", "text": "output"}]})), vec![]);
        assert_eq!(
            pi(json!({"role": "assistant", "content": [{"type": "thinking", "thinking": "hm"}, {"type": "text", "text": "ok"}, {"type": "toolCall", "name": "bash", "arguments": {"command": "ls"}}]})),
            vec![(Speaker::Agent, "ok".into()), (Speaker::Tool, "bash: ls".into())],
        );
    }

    #[test]
    fn each_harness_finds_its_file_by_the_name_it_is_known_under() {
        let root = std::env::temp_dir().join(format!("factory-chat-files-{}", std::process::id()));
        let (id, stamp) = ("01234567-89ab-7cde-8f01-23456789abcd", "2026-01-02T03-04-05-678Z");
        let write = |path: &str| {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{}\n").unwrap();
            path
        };
        let claude = write(&format!("claude/projects/-a/{id}.jsonl"));
        let codex = write(&format!("codex/sessions/2026/12/30/rollout-2026-12-30T04-45-15-{id}.jsonl"));
        let pi = write(&format!("pi/agent/sessions/--a--/{stamp}_{id}.jsonl"));
        let found = |harness: &str, name: &str| transcript(harness, &root.join(harness), name).map(|t| t.path);
        assert_eq!(found("claude", id), Some(claude.clone()));
        assert_eq!(found("codex", id), Some(codex));
        assert_eq!(found("pi", id), Some(pi.clone()));
        assert_eq!(found("pi", &format!("{stamp}_{id}")), Some(pi.clone()));
        assert_eq!(found("pi", pi.to_str().unwrap()), Some(pi));
        for harness in ["claude", "codex", "pi", "opencode"] {
            for name in ["", "other", "../projects/-a/x", ".."] {
                assert_eq!(found(harness, name), None, "{harness} {name}");
            }
        }
        for elsewhere in [root.join("x.jsonl"), root.join("pi/agent/sessions/../../x.jsonl"), root.join("pi/agent/sessions/--a--/x.txt")] {
            assert_eq!(found("pi", elsewhere.to_str().unwrap()), None, "{}", elsewhere.display());
        }
        assert_eq!(found("claude", claude.to_str().unwrap()), None, "only pi names a conversation by its path");
        std::fs::remove_dir_all(&root).unwrap();
    }
}
