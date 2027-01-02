//! Mutations of the local, scope-owned Factory configuration.
//!
//! Discovery reads these files at startup. Roster edits use the same files as
//! their source of truth, replace one atomically, and then update the Engine's
//! configuration snapshot so the declaration is usable without a restart.

use factory_core::agent::Lifetime;
use factory_core::config::{
    refuse_bad_instances, refuse_misplaced_scope_roles, refuse_zero_max_sessions, AgentRef, Config, Factory, Scope, ScopeAgent,
    CONFIG_FILE, FACTORY_DIR,
};
use factory_core::dashboard::{DashboardConfig, Tile};
use factory_core::error::{FactoryError, Result};
use factory_core::role::{Role, RoleOrigin, RoleSpec};
use factory_process::owner_messages::config::Notifications;
use serde::Deserialize;
use serde_yaml_ng::{Mapping, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::engine::Engine;
use crate::roles::is_instance_root;

#[derive(Deserialize)]
struct ScopeFile {
    scope: Scope,
}

fn bad(message: impl Into<String>) -> FactoryError {
    FactoryError::BadRequest(message.into())
}

/// The file `scope` is declared in, to be edited. The instance root's is not
/// only a scope's own: the blocks the whole instance reads (`roles:`,
/// `dashboard:`, `infrastructure:`, `secrets:` and the rest of `Config`) sit
/// at its top level and belong there. Which of the two this is comes from the
/// scope the daemon discovered, never from what the file says.
fn read_document(factory: &Factory, scope: &Scope, path: &Path) -> Result<(String, Value, Scope)> {
    let text = fs::read_to_string(path).map_err(|error| {
        FactoryError::Other(anyhow::anyhow!(
            "reading scope config {}: {error}",
            path.display()
        ))
    })?;
    let document: Value = serde_yaml_ng::from_str(&text)
        .map_err(|error| bad(format!("parsing scope config {}: {error}", path.display())))?;
    // Discovery's `read_scope` refuses the other root-only blocks in a nested
    // file as well, when the daemon starts.
    if !is_instance_root(factory, scope) {
        refuse_misplaced_scope_roles(&document, path)?;
    }
    let parsed: ScopeFile = serde_yaml_ng::from_str(&text)
        .map_err(|error| bad(format!("parsing scope config {}: {error}", path.display())))?;
    Ok((text, document, parsed.scope))
}

fn mapping<'a>(value: &'a mut Value, what: &str, path: &Path) -> Result<&'a mut Mapping> {
    value.as_mapping_mut().ok_or_else(|| {
        bad(format!(
            "{what} in scope config {} must be a mapping",
            path.display()
        ))
    })
}

fn append_agent(document: &mut Value, agent: &ScopeAgent, path: &Path) -> Result<()> {
    let root = mapping(document, "the document", path)?;
    let scope_key = Value::String("scope".into());
    let scope = root.get_mut(&scope_key).ok_or_else(|| {
        bad(format!(
            "scope config {} has no scope block",
            path.display()
        ))
    })?;
    let scope = mapping(scope, "scope", path)?;
    let agents_key = Value::String("agents".into());
    let encoded = serde_yaml_ng::to_value(agent).map_err(|error| {
        FactoryError::Other(anyhow::anyhow!("encoding agent declaration: {error}"))
    })?;
    match scope.get_mut(&agents_key) {
        Some(Value::Sequence(agents)) => agents.push(encoded),
        // `agents:` with nothing, or only comments, under it.
        Some(value @ Value::Null) => *value = Value::Sequence(vec![encoded]),
        Some(_) => {
            return Err(bad(format!(
                "scope.agents in {} must be a list",
                path.display()
            )))
        }
        None => {
            scope.insert(agents_key, Value::Sequence(vec![encoded]));
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum AgentLocation {
    Singular,
    List(usize),
}

fn find_agent(scope: &Scope, name: &str) -> Option<(ScopeAgent, AgentLocation)> {
    if matches!(scope.agent, Some(AgentRef::Declared { .. })) {
        if let Some(agent) = scope.declared_agents().into_iter().next() {
            if agent.name() == name {
                return Some((agent, AgentLocation::Singular));
            }
        }
    }
    scope
        .agents
        .iter()
        .enumerate()
        .find(|(_, agent)| agent.name() == name)
        .map(|(index, agent)| (agent.clone(), AgentLocation::List(index)))
}

fn remove_agent(document: &mut Value, location: AgentLocation, path: &Path) -> Result<()> {
    let root = mapping(document, "the document", path)?;
    let scope = root.get_mut(Value::String("scope".into())).ok_or_else(|| {
        bad(format!(
            "scope config {} has no scope block",
            path.display()
        ))
    })?;
    let scope = mapping(scope, "scope", path)?;
    match location {
        AgentLocation::Singular => {
            scope.remove(Value::String("agent".into()));
        }
        AgentLocation::List(index) => {
            let key = Value::String("agents".into());
            let agents = scope
                .get_mut(&key)
                .and_then(Value::as_sequence_mut)
                .ok_or_else(|| bad(format!("scope.agents in {} must be a list", path.display())))?;
            if index >= agents.len() {
                return Err(bad(format!(
                    "scope.agents in {} changed while it was being edited",
                    path.display()
                )));
            }
            agents.remove(index);
            if agents.is_empty() {
                scope.remove(&key);
            }
        }
    }
    Ok(())
}

fn indentation(line: &str) -> Option<usize> {
    let prefix = line.len() - line.trim_start_matches(' ').len();
    (!line[prefix..].starts_with('\t')).then_some(prefix)
}

fn key_rest<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let line = line.trim_end_matches(['\r', '\n']);
    let content = line.trim_start_matches(' ');
    let rest = content.strip_prefix(key)?.strip_prefix(':')?;
    Some(rest)
}

fn insert_at(text: &str, offset: usize, addition: &str) -> String {
    // What is added ends its lines the way the file's own do.
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let addition = addition.replace('\n', eol);
    let mut out = String::with_capacity(text.len() + addition.len() + 1);
    out.push_str(&text[..offset]);
    if offset > 0 && !out.ends_with('\n') {
        out.push_str(eol);
    }
    out.push_str(&addition);
    out.push_str(&text[offset..]);
    out
}

fn rendered_item(agent: &ScopeAgent, indent: usize) -> Result<String> {
    let yaml = serde_yaml_ng::to_string(agent).map_err(|error| {
        FactoryError::Other(anyhow::anyhow!("encoding agent declaration: {error}"))
    })?;
    let mut lines = yaml.lines();
    let Some(first) = lines.next() else {
        return Err(FactoryError::Other(anyhow::anyhow!(
            "encoding agent declaration produced no YAML"
        )));
    };
    let mut out = format!("{}- {first}\n", " ".repeat(indent));
    for line in lines {
        out.push_str(&" ".repeat(indent + 2));
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

fn rendered_scope(scope: &Value, comment: &str, path: &Path) -> Result<String> {
    let yaml = serde_yaml_ng::to_string(scope).map_err(|error| {
        FactoryError::Other(anyhow::anyhow!(
            "encoding scope config {}: {error}",
            path.display()
        ))
    })?;
    let mut replacement = format!("scope:{comment}\n");
    for line in yaml.lines() {
        replacement.push_str("  ");
        replacement.push_str(line);
        replacement.push('\n');
    }
    Ok(replacement)
}

/// Add to an ordinary block-style `scope.agents` list without rewriting the
/// rest of a file a person owns. Flow-style scope declarations are uncommon
/// but valid; for those, only the one `scope:` line is expanded to a block.
fn edit_text(text: &str, document: &Value, agent: &ScopeAgent, path: &Path) -> Result<String> {
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        lines.push((offset, offset + line.len(), line));
        offset += line.len();
    }
    if offset < text.len() || text.is_empty() {
        lines.push((offset, text.len(), &text[offset..]));
    }

    let scope_index = lines
        .iter()
        .position(|(_, _, line)| indentation(line) == Some(0) && key_rest(line, "scope").is_some())
        .ok_or_else(|| {
            bad(format!(
                "scope config {} has no top-level scope block",
                path.display()
            ))
        })?;
    let scope_rest = key_rest(lines[scope_index].2, "scope").unwrap_or_default();
    let block_scope = scope_rest.trim().is_empty() || scope_rest.trim_start().starts_with('#');

    if !block_scope {
        let root = document.as_mapping().ok_or_else(|| {
            bad(format!(
                "the document in {} must be a mapping",
                path.display()
            ))
        })?;
        let scope = root.get(Value::String("scope".into())).ok_or_else(|| {
            bad(format!(
                "scope config {} has no scope block",
                path.display()
            ))
        })?;
        let comment = scope_rest
            .find('#')
            .map(|at| format!(" {}", scope_rest[at..].trim()))
            .unwrap_or_default();
        let replacement = rendered_scope(scope, &comment, path)?;
        let (start, end, _) = lines[scope_index];
        let mut out = String::with_capacity(text.len() + replacement.len());
        out.push_str(&text[..start]);
        out.push_str(&replacement);
        out.push_str(&text[end..]);
        return Ok(out);
    }

    let scope_end = block_end(&lines, scope_index, lines.len(), 0);
    let child_indent = lines[scope_index + 1..scope_end]
        .iter()
        .filter_map(|(_, _, line)| {
            let trimmed = line.trim();
            (!trimmed.is_empty() && !trimmed.starts_with('#'))
                .then(|| indentation(line))
                .flatten()
        })
        .min()
        .unwrap_or(2);
    let agents_index = lines[scope_index + 1..scope_end]
        .iter()
        .position(|(_, _, line)| {
            indentation(line) == Some(child_indent) && key_rest(line, "agents").is_some()
        })
        .map(|index| index + scope_index + 1);

    let Some(agents_index) = agents_index else {
        // Before whatever follows the scope block, comments included.
        let last = last_content(&lines, scope_index + 1, scope_end).unwrap_or(scope_index);
        let next = (last + 1..lines.len()).find(|index| {
            let line = lines[*index].2;
            !line.trim().is_empty() && indentation(line) == Some(0)
        });
        let at = offset_of(&lines, text, next.unwrap_or(lines.len()));
        let addition = format!(
            "{}agents:\n{}",
            " ".repeat(child_indent),
            rendered_item(agent, child_indent + 2)?
        );
        return Ok(insert_at(text, at, &addition));
    };

    let agents_rest = key_rest(lines[agents_index].2, "agents").unwrap_or_default();
    if !agents_rest.trim().is_empty() && !agents_rest.trim_start().starts_with('#') {
        // Expand an inline list locally, preserving every line outside it.
        let root = document.as_mapping().unwrap();
        let scope = root
            .get(Value::String("scope".into()))
            .and_then(Value::as_mapping)
            .unwrap();
        let agents = scope
            .get(Value::String("agents".into()))
            .and_then(Value::as_sequence)
            .ok_or_else(|| bad(format!("scope.agents in {} must be a list", path.display())))?;
        let comment = agents_rest
            .find('#')
            .map(|at| format!(" {}", agents_rest[at..].trim()))
            .unwrap_or_default();
        let mut replacement = format!("{}agents:{comment}\n", " ".repeat(child_indent));
        for value in agents {
            replacement.push_str(&rendered_value_item(value, child_indent + 2)?);
        }
        let (start, end, _) = lines[agents_index];
        let mut out = String::with_capacity(text.len() + replacement.len());
        out.push_str(&text[..start]);
        out.push_str(&replacement);
        out.push_str(&text[end..]);
        return Ok(out);
    }

    let list_end = list_end(&lines, agents_index, scope_end, child_indent);
    let item_indent = lines[agents_index + 1..list_end]
        .iter()
        .find_map(|(_, _, line)| {
            line.trim_start()
                .starts_with('-')
                .then(|| indentation(line))
                .flatten()
        });
    let last = last_content(&lines, agents_index + 1, list_end).unwrap_or(agents_index);
    let after = own_end(&lines, last, list_end, item_indent.unwrap_or(child_indent));
    let item = rendered_item(agent, item_indent.unwrap_or(child_indent + 2))?;
    Ok(insert_at(text, offset_of(&lines, text, after), &item))
}

/// Remove exactly one declaration while leaving sibling settings and agent
/// declarations byte-for-byte alone. A flow-style scope or inline list has no
/// independent line range to remove, so only that local value is expanded.
fn remove_text(
    text: &str,
    document: &Value,
    location: AgentLocation,
    path: &Path,
) -> Result<String> {
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        lines.push((offset, offset + line.len(), line));
        offset += line.len();
    }
    if offset < text.len() || text.is_empty() {
        lines.push((offset, text.len(), &text[offset..]));
    }

    let scope_index = lines
        .iter()
        .position(|(_, _, line)| indentation(line) == Some(0) && key_rest(line, "scope").is_some())
        .ok_or_else(|| {
            bad(format!(
                "scope config {} has no top-level scope block",
                path.display()
            ))
        })?;
    let scope_rest = key_rest(lines[scope_index].2, "scope").unwrap_or_default();
    let block_scope = scope_rest.trim().is_empty() || scope_rest.trim_start().starts_with('#');
    if !block_scope {
        let scope = document
            .as_mapping()
            .and_then(|root| root.get(Value::String("scope".into())))
            .ok_or_else(|| {
                bad(format!(
                    "scope config {} has no scope block",
                    path.display()
                ))
            })?;
        let comment = scope_rest
            .find('#')
            .map(|at| format!(" {}", scope_rest[at..].trim()))
            .unwrap_or_default();
        let replacement = rendered_scope(scope, &comment, path)?;
        let (start, end, _) = lines[scope_index];
        return Ok(format!("{}{}{}", &text[..start], replacement, &text[end..]));
    }

    let scope_end = block_end(&lines, scope_index, lines.len(), 0);
    let child_indent = lines[scope_index + 1..scope_end]
        .iter()
        .filter_map(|(_, _, line)| {
            let trimmed = line.trim();
            (!trimmed.is_empty() && !trimmed.starts_with('#'))
                .then(|| indentation(line))
                .flatten()
        })
        .min()
        .unwrap_or(2);
    let key = match location {
        AgentLocation::Singular => "agent",
        AgentLocation::List(_) => "agents",
    };
    let key_index = lines[scope_index + 1..scope_end]
        .iter()
        .position(|(_, _, line)| {
            indentation(line) == Some(child_indent) && key_rest(line, key).is_some()
        })
        .map(|index| index + scope_index + 1)
        .ok_or_else(|| bad(format!("scope.{key} is missing from {}", path.display())))?;

    let value_end = list_end(&lines, key_index, scope_end, child_indent);

    if matches!(location, AgentLocation::Singular) {
        let start = lines[key_index].0;
        let end = if value_end < lines.len() {
            lines[value_end].0
        } else {
            text.len()
        };
        return Ok(format!("{}{}", &text[..start], &text[end..]));
    }

    let AgentLocation::List(target) = location else {
        unreachable!()
    };
    let rest = key_rest(lines[key_index].2, "agents").unwrap_or_default();
    if !rest.trim().is_empty() && !rest.trim_start().starts_with('#') {
        let agents = document
            .as_mapping()
            .and_then(|root| root.get(Value::String("scope".into())))
            .and_then(Value::as_mapping)
            .and_then(|scope| scope.get(Value::String("agents".into())))
            .and_then(Value::as_sequence);
        let replacement = if let Some(agents) = agents {
            let comment = rest
                .find('#')
                .map(|at| format!(" {}", rest[at..].trim()))
                .unwrap_or_default();
            let mut rendered = format!("{}agents:{comment}\n", " ".repeat(child_indent));
            for value in agents {
                rendered.push_str(&rendered_value_item(value, child_indent + 2)?);
            }
            rendered
        } else {
            String::new()
        };
        let (start, end, _) = lines[key_index];
        return Ok(format!("{}{}{}", &text[..start], replacement, &text[end..]));
    }

    let item_indent = lines[key_index + 1..value_end]
        .iter()
        .find_map(|(_, _, line)| {
            line.trim_start()
                .starts_with('-')
                .then(|| indentation(line))
                .flatten()
        })
        .ok_or_else(|| {
            bad(format!(
                "scope.agents in {} has no list items",
                path.display()
            ))
        })?;
    let items: Vec<usize> = (key_index + 1..value_end)
        .filter(|index| {
            indentation(lines[*index].2) == Some(item_indent)
                && lines[*index].2.trim_start().starts_with('-')
        })
        .collect();
    let item = *items.get(target).ok_or_else(|| {
        bad(format!(
            "scope.agents in {} changed while it was being edited",
            path.display()
        ))
    })?;
    let next = items
        .iter()
        .copied()
        .find(|index| *index > item)
        .unwrap_or(value_end);
    // The item's own lines, and the blank ones after it. A comment further
    // left is about what follows, and stays.
    let own = own_end(
        &lines,
        last_content(&lines, item, next).unwrap_or(item),
        next,
        item_indent,
    );
    let after = if lines[own..next].iter().all(|line| line.2.trim().is_empty()) {
        next
    } else {
        own
    };
    let start = lines[item].0;
    let end = offset_of(&lines, text, after);
    if items.len() == 1 {
        let rest = key_rest(lines[key_index].2, "agents").unwrap_or_default();
        let comment = rest
            .find('#')
            .map(|at| format!(" {}", rest[at..].trim()))
            .unwrap_or_default();
        let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
        return Ok(format!(
            "{}{}agents: []{comment}{eol}{}{}",
            &text[..lines[key_index].0],
            " ".repeat(child_indent),
            &text[lines[key_index].1..start],
            &text[end..]
        ));
    }
    Ok(format!("{}{}", &text[..start], &text[end..]))
}

/// One YAML value as the block a key at `indent` opens: `key:` alone on its
/// line, the value's own lines two further in. For the declarations below
/// with no line of their own to edit.
fn rendered_block(key: &str, value: &Value, indent: usize) -> Result<String> {
    let yaml = serde_yaml_ng::to_string(value).map_err(|error| {
        FactoryError::Other(anyhow::anyhow!("encoding {key}: {error}"))
    })?;
    let mut out = format!("{}{key}:\n", " ".repeat(indent));
    for line in yaml.lines() {
        out.push_str(&" ".repeat(indent + 2));
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// One list item from a YAML value, every key it had and nothing it did not.
/// `rendered_item` goes through `ScopeAgent`, which would also write out the
/// defaults a person left unsaid.
fn rendered_value_item(value: &Value, indent: usize) -> Result<String> {
    let yaml = serde_yaml_ng::to_string(value).map_err(|error| {
        FactoryError::Other(anyhow::anyhow!("encoding agent declaration: {error}"))
    })?;
    let mut lines = yaml.lines();
    let first = lines.next().unwrap_or_default();
    let mut out = format!("{}- {first}\n", " ".repeat(indent));
    for line in lines {
        out.push_str(&" ".repeat(indent + 2));
        out.push_str(line);
        out.push('\n');
    }
    Ok(out)
}

/// `line` with its `key:` value replaced by `rendered`, keeping whatever came
/// before the key (an indent, or a list item's `- `) and a trailing comment.
fn with_value(line: &str, key: &str, rendered: &str) -> String {
    let key = format!("{key}:");
    let at = line.find(&key).unwrap_or(0);
    let rest = &line[at + key.len()..];
    let comment = rest
        .find(" #")
        .map(|hash| format!(" {}", rest[hash..].trim()))
        .unwrap_or_default();
    format!("{}{key} {rendered}{comment}\n", &line[..at])
}

/// Where a key the declaration does not have yet goes.
#[derive(Clone, Copy)]
enum NewKey {
    /// After the declaration's last line that says anything: `instances:`,
    /// `max_sessions:`.
    Last,
    /// Before its first key, the way a person writes `name:` (`#351`).
    First,
}

/// Set `key: rendered` on exactly one declaration (`instances:` for `#329`,
/// `name:` for `#351`), leaving every other line a person wrote -- comments,
/// the declaration's other keys, its siblings -- where it was. `rendered` is
/// the value as YAML. `expected` is the whole document once the change is
/// made, for the shapes with no line of their own to edit (a flow-style scope,
/// list or item), which are expanded from it the way `edit_text` and
/// `remove_text` expand one. The caller parses the result back and refuses it
/// unless it says exactly `expected`.
fn set_key_text(
    text: &str,
    expected: &Value,
    location: AgentLocation,
    key_name: &str,
    rendered: &str,
    new_key: NewKey,
    path: &Path,
) -> Result<String> {
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        lines.push((offset, offset + line.len(), line));
        offset += line.len();
    }
    if offset < text.len() {
        lines.push((offset, text.len(), &text[offset..]));
    }
    let replace = |from: usize, to: usize, with: &str| -> String {
        let start = lines[from].0;
        let end = lines.get(to).map(|line| line.0).unwrap_or(text.len());
        format!("{}{with}{}", &text[..start], &text[end..])
    };
    let scope_value = expected
        .as_mapping()
        .and_then(|root| root.get(Value::String("scope".into())))
        .ok_or_else(|| bad(format!("scope config {} has no scope block", path.display())))?;

    let scope_index = lines
        .iter()
        .position(|(_, _, line)| indentation(line) == Some(0) && key_rest(line, "scope").is_some())
        .ok_or_else(|| bad(format!("scope config {} has no top-level scope block", path.display())))?;
    let scope_rest = key_rest(lines[scope_index].2, "scope").unwrap_or_default();
    if !scope_rest.trim().is_empty() && !scope_rest.trim_start().starts_with('#') {
        let comment = scope_rest
            .find('#')
            .map(|at| format!(" {}", scope_rest[at..].trim()))
            .unwrap_or_default();
        return Ok(replace(scope_index, scope_index + 1, &rendered_scope(scope_value, &comment, path)?));
    }

    let scope_end = block_end(&lines, scope_index, lines.len(), 0);
    let child_indent = lines[scope_index + 1..scope_end]
        .iter()
        .filter_map(|(_, _, line)| is_content(line).then(|| indentation(line)).flatten())
        .min()
        .unwrap_or(2);
    let key = match location {
        AgentLocation::Singular => "agent",
        AgentLocation::List(_) => "agents",
    };
    let key_index = lines[scope_index + 1..scope_end]
        .iter()
        .position(|(_, _, line)| indentation(line) == Some(child_indent) && key_rest(line, key).is_some())
        .map(|index| index + scope_index + 1)
        .ok_or_else(|| bad(format!("scope.{key} is missing from {}", path.display())))?;
    let value_end = list_end(&lines, key_index, scope_end, child_indent);
    let key_value = scope_value
        .as_mapping()
        .and_then(|scope| scope.get(Value::String(key.into())))
        .ok_or_else(|| bad(format!("scope.{key} is missing from {}", path.display())))?;
    let inline = |rest: &str| !rest.trim().is_empty() && !rest.trim_start().starts_with('#');

    // The lines of the one mapping to edit, and the indent its keys sit at.
    // `first` is a list item's own `- ` line, whose first key shares it.
    let (from, to, key_indent, first) = match location {
        AgentLocation::Singular => {
            if inline(key_rest(lines[key_index].2, "agent").unwrap_or_default()) {
                return Ok(replace(key_index, key_index + 1, &rendered_block("agent", key_value, child_indent)?));
            }
            let indent = (key_index + 1..value_end)
                .find(|index| is_content(lines[*index].2))
                .and_then(|index| indentation(lines[index].2))
                .ok_or_else(|| bad(format!("scope.agent in {} has no keys", path.display())))?;
            (key_index + 1, value_end, indent, None)
        }
        AgentLocation::List(target) => {
            if inline(key_rest(lines[key_index].2, "agents").unwrap_or_default()) {
                return Ok(replace(key_index, key_index + 1, &rendered_block("agents", key_value, child_indent)?));
            }
            let item_indent = (key_index + 1..value_end)
                .find(|index| lines[*index].2.trim_start().starts_with('-'))
                .and_then(|index| indentation(lines[index].2))
                .ok_or_else(|| bad(format!("scope.agents in {} has no list items", path.display())))?;
            let items: Vec<usize> = (key_index + 1..value_end)
                .filter(|index| {
                    indentation(lines[*index].2) == Some(item_indent) && lines[*index].2.trim_start().starts_with('-')
                })
                .collect();
            let item = *items.get(target).ok_or_else(|| {
                bad(format!("scope.agents in {} changed while it was being edited", path.display()))
            })?;
            let next = items.iter().copied().find(|index| *index > item).unwrap_or(value_end);
            let after_dash = lines[item].2.trim_start()[1..].trim_start();
            if after_dash.starts_with('{') || after_dash.starts_with('[') {
                let value = key_value
                    .as_sequence()
                    .and_then(|items| items.get(target))
                    .ok_or_else(|| bad(format!("scope.agents in {} changed while it was being edited", path.display())))?;
                let end = last_content(&lines, item, next).map(|index| index + 1).unwrap_or(item + 1);
                return Ok(replace(item, end, &rendered_value_item(value, item_indent)?));
            }
            if after_dash.is_empty() || after_dash.starts_with('#') {
                let indent = (item + 1..next)
                    .find(|index| is_content(lines[*index].2))
                    .and_then(|index| indentation(lines[index].2))
                    .ok_or_else(|| bad(format!("scope.agents in {} has an empty item", path.display())))?;
                (item + 1, next, indent, None)
            } else {
                let line = lines[item].2;
                let indent = line.len() - line.trim_start().len() + (line.trim_start().len() - after_dash.len());
                (item + 1, next, indent, Some(item))
            }
        }
    };

    if let Some(item) = first {
        if after_dash_key(lines[item].2) == Some(key_name) {
            return Ok(replace(item, item + 1, &with_value(lines[item].2, key_name, rendered)));
        }
    }
    if let Some(index) = (from..to)
        .find(|index| indentation(lines[*index].2) == Some(key_indent) && key_rest(lines[*index].2, key_name).is_some())
    {
        return Ok(replace(index, index + 1, &with_value(lines[index].2, key_name, rendered)));
    }
    let addition = format!("{}{key_name}: {rendered}\n", " ".repeat(key_indent));
    match (new_key, first) {
        // A list item's first key shares its `- ` line: the new key takes
        // that place, and the key that was there moves down a line to sit
        // under it, its comment with it.
        (NewKey::First, Some(item)) => {
            let line = lines[item].2;
            let at = line.len() - line.trim_start()[1..].trim_start().len();
            let moved = format!("{}{key_name}: {rendered}\n{}{}", &line[..at], " ".repeat(key_indent), &line[at..]);
            Ok(replace(item, item + 1, &moved))
        }
        (NewKey::First, None) => {
            let first_key = (from..to).find(|index| is_content(lines[*index].2)).ok_or_else(|| {
                bad(format!("the declaration in {} has no keys", path.display()))
            })?;
            Ok(insert_at(text, lines[first_key].0, &addition))
        }
        // After the mapping's last line that says anything, so a comment or
        // blank line between it and the next entry stays between them.
        (NewKey::Last, _) => {
            let last = last_content(&lines, from, to).or(first).ok_or_else(|| {
                bad(format!("the declaration in {} has no keys", path.display()))
            })?;
            let at = lines.get(last + 1).map(|line| line.0).unwrap_or(text.len());
            Ok(insert_at(text, at, &addition))
        }
    }
}

/// The key a list item's own `- key: value` line opens, if it opens one.
fn after_dash_key(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix('-')?.trim_start();
    let (key, _) = rest.split_once(':')?;
    Some(key.trim())
}

/// The document as it should read once one declaration says `key: value`.
fn expected_with(document: &Value, location: AgentLocation, key: &str, value: Value, path: &Path) -> Result<Value> {
    let mut expected = document.clone();
    let root = mapping(&mut expected, "the document", path)?;
    let scope = root
        .get_mut(Value::String("scope".into()))
        .ok_or_else(|| bad(format!("scope config {} has no scope block", path.display())))?;
    let scope = mapping(scope, "scope", path)?;
    let declaration = match location {
        AgentLocation::Singular => scope.get_mut(Value::String("agent".into())),
        AgentLocation::List(index) => scope
            .get_mut(Value::String("agents".into()))
            .and_then(Value::as_sequence_mut)
            .and_then(|agents| agents.get_mut(index)),
    }
    .ok_or_else(|| bad(format!("the declaration in {} changed while it was being edited", path.display())))?;
    mapping(declaration, "an agent declaration", path)?.insert(Value::String(key.into()), value);
    Ok(expected)
}

/// One value as a YAML scalar, quoted only where YAML needs it: `reviewer`,
/// `Codex Builder`, and `'true'` for a name YAML would otherwise read as a bool.
fn yaml_scalar(value: &Value) -> Result<String> {
    serde_yaml_ng::to_string(value)
        .map(|yaml| yaml.trim_end().to_string())
        .map_err(|error| FactoryError::Other(anyhow::anyhow!("encoding {value:?}: {error}")))
}

/// `key: value` set on one declaration in the file, checked by parsing the
/// result back: it must say exactly what `expected_with` says or nothing is
/// written. Answers the new text.
fn edited_declaration(
    text: &str,
    document: &Value,
    location: AgentLocation,
    key: &str,
    value: Value,
    new_key: NewKey,
    path: &Path,
) -> Result<String> {
    let rendered = yaml_scalar(&value)?;
    let expected = expected_with(document, location, key, value, path)?;
    let serialized = set_key_text(text, &expected, location, key, &rendered, new_key, path)?;
    verified(serialized, &expected, path, || {
        format!("could not set {key} in {} without changing something else; set `{key}: {rendered}` there by hand", path.display())
    })
}

/// The edited text, if it parses back as exactly `expected`. A text edit that
/// guessed wrong about somebody's YAML is refused before it is written.
fn verified(serialized: String, expected: &Value, path: &Path, refusal: impl FnOnce() -> String) -> Result<String> {
    let reread: Value = serde_yaml_ng::from_str(&serialized)
        .map_err(|error| bad(format!("the edit of {} would not parse, so nothing was written: {error}", path.display())))?;
    if without_empty_agents(&reread) != without_empty_agents(expected) {
        return Err(bad(refusal()));
    }
    Ok(serialized)
}

/// `scope.agents: []` and no `agents:` at all declare the same thing: deleting
/// the last item leaves the first where `remove_agent` leaves the second.
fn without_empty_agents(document: &Value) -> Value {
    let mut document = document.clone();
    if let Some(scope) = document.get_mut("scope").and_then(Value::as_mapping_mut) {
        if scope
            .get("agents")
            .and_then(Value::as_sequence)
            .is_some_and(|agents| agents.is_empty())
        {
            scope.remove("agents");
        }
    }
    document
}

/// `daemon.orchestrator` names one of the root scope's agents, and a start
/// refuses a config where that scope no longer declares it. So an edit that
/// would take the declaration away from it is refused before it is written.
/// `after` is the scope as the edit would leave it, `name` the agent it took.
fn refuse_orphaned_orchestrator(factory: &Factory, after: &Scope, name: &str, path: &Path) -> Result<()> {
    let named = factory.config.daemon.orchestrator.as_ref().is_some_and(|orchestrator| orchestrator.agent == name);
    if !named
        || !is_instance_root(factory, after)
        || factory.config.refuse_undeclared_orchestrator(Some(after)).is_ok()
    {
        return Ok(());
    }
    Err(bad(format!(
        "{name:?} is the agent daemon.orchestrator names, and Factory would not start again without it. \
         Change both in {} by hand and restart Factory",
        path.display()
    )))
}

/// Replace `path` -- a config, or the orchestrator's policy file -- without
/// ever exposing a truncated or half-written one.
pub(crate) fn atomic_write(path: &Path, contents: &str) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        FactoryError::Other(anyhow::anyhow!(
            "scope config {} has no parent",
            path.display()
        ))
    })?;
    let temporary = parent.join(format!(".{CONFIG_FILE}.{}.tmp", uuid::Uuid::new_v4()));
    let permissions = fs::metadata(path)
        .map(|metadata| metadata.permissions())
        .map_err(|error| {
            FactoryError::Other(anyhow::anyhow!(
                "reading permissions for {}: {error}",
                path.display()
            ))
        })?;

    let written = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)?;
        file.set_permissions(permissions)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if let Err(error) = written {
        let _ = fs::remove_file(&temporary);
        return Err(FactoryError::Other(anyhow::anyhow!(
            "writing scope config {}: {error}",
            path.display()
        )));
    }
    Ok(())
}

impl Engine {
    /// Append one declaration to a scope's own config and make it immediately
    /// visible to the running daemon. The edit mutex keeps simultaneous roster
    /// submissions from both reading the same old file and losing one another.
    pub(crate) fn configure_agent(
        &self,
        scope_name: &str,
        mut agent: ScopeAgent,
    ) -> Result<(String, ScopeAgent)> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let current = factory.scope(scope_name)?.clone();
        let directory = factory.scope_path(&current.name)?;
        let path = directory.join(FACTORY_DIR).join(CONFIG_FILE);
        let (text, mut document, mut from_file) = read_document(&factory, &current, &path)?;

        // The path came from the discovered scope, and the identity in that
        // marker must still name the same scope. An external rename needs a
        // full rediscovery, not an edit applied under the old identity.
        if from_file.id != current.id || from_file.name != current.name {
            return Err(bad(format!(
                "scope config {} changed identity since startup; restart Factory before editing it",
                path.display()
            )));
        }
        from_file.path = current.path.clone();

        agent.harness = agent.harness.trim().to_string();
        if agent.harness.is_empty() {
            return Err(bad("an agent needs a harness"));
        }
        agent.name = match agent.name.take() {
            Some(name) if !name.trim().is_empty() => Some(name.trim().to_string()),
            _ => None,
        };
        let name = agent.name();
        // `#` is what a standing instance's id carries its number behind
        // (`scope/name#2`), so a name with one could be taken for another's.
        if name.contains('/') || name.contains('#') || name.chars().any(char::is_control) {
            return Err(bad(
                "an agent name cannot contain `/`, `#` or control characters",
            ));
        }
        self.shared.registry.agent(&agent.harness)?;
        let roles = factory.config.roles_for_scope(&from_file)?;
        if !roles.contains(&agent.role) {
            return Err(bad(format!(
                "no role named {:?} in {}. The roles available there are: {}",
                agent.role.as_str(),
                current.name,
                roles.names().join(", ")
            )));
        }
        if agent.harness == "shell" && !agent.args.is_empty() {
            return Err(bad(
                "the shell agent runs task instructions directly and cannot use CLI arguments",
            ));
        }
        // The same check the next start would make, made before the file is
        // written: a roster edit must never leave a config the daemon then
        // refuses to load.
        agent.provider = agent
            .provider
            .take()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        factory
            .config
            .infrastructure
            .refuse_unknown_provider(&from_file, &agent)?;
        factory_core::config::refuse_bad_openshell(&from_file, &agent)?;
        factory_core::config::refuse_zero_ack_timeout(&from_file, &agent)?;
        if agent.lifetime == Lifetime::Task && agent.autostart.is_some() {
            return Err(bad("a task agent cannot set autostart"));
        }
        if from_file
            .agents_with(&factory.config.daemon.foreman)
            .iter()
            .any(|declared| declared.name() == name)
        {
            return Err(bad(format!(
                "scope {:?} already declares an agent named {:?}",
                current.name, name
            )));
        }

        from_file.agents.push(agent.clone());
        refuse_bad_instances(&from_file)?;
        append_agent(&mut document, &agent, &path)?;
        let serialized = verified(
            edit_text(&text, &document, &agent, &path)?,
            &document,
            &path,
            || {
                format!("could not add {name:?} to {} without changing something else; add it there by hand", path.display())
            },
        )?;
        atomic_write(&path, &serialized)?;
        self.replace_scope(&current.id, from_file);
        Ok((current.name, agent))
    }

    /// Remove one declaration from a scope's own config and live snapshot.
    /// The caller reconciles standing sessions after the file is safely on
    /// disk, so a failed edit can never stop an agent it did not delete.
    pub(crate) fn delete_agent_declaration(
        &self,
        scope_name: &str,
        name: &str,
    ) -> Result<(String, ScopeAgent)> {
        if name.is_empty() {
            return Err(bad("an agent deletion needs a name"));
        }
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let current = factory.scope(scope_name)?.clone();
        let directory = factory.scope_path(&current.name)?;
        let path = directory.join(FACTORY_DIR).join(CONFIG_FILE);
        let (text, mut document, mut from_file) = read_document(&factory, &current, &path)?;
        if from_file.id != current.id || from_file.name != current.name {
            return Err(bad(format!(
                "scope config {} changed identity since startup; restart Factory before editing it",
                path.display()
            )));
        }
        from_file.path = current.path.clone();

        let (removed, location) = find_agent(&from_file, name).ok_or_else(|| {
            bad(format!(
                "scope {:?} has no local agent declaration named {:?}",
                current.name, name
            ))
        })?;
        remove_agent(&mut document, location, &path)?;
        match location {
            AgentLocation::Singular => from_file.agent = None,
            AgentLocation::List(index) => {
                from_file.agents.remove(index);
            }
        }
        refuse_orphaned_orchestrator(&factory, &from_file, name, &path)?;
        let serialized = verified(
            remove_text(&text, &document, location, &path)?,
            &document,
            &path,
            || {
                format!("could not remove {name:?} from {} without changing something else; remove it there by hand", path.display())
            },
        )?;
        atomic_write(&path, &serialized)?;
        self.replace_scope(&current.id, from_file);
        Ok((current.name, removed))
    }

    /// Rewrite one standing declaration's `instances:` in its scope's own
    /// config and make the new count live (`#329`). `factory agent scale`,
    /// `POST /api/agents/scale` and the roster's − / + all arrive here through
    /// `Request::AgentScale`; none of them writes the file itself. The count is
    /// absolute (`to`) or relative (`by`), resolved against the file under the
    /// edit lock, and checked exactly as a load would check it, before
    /// anything is written. An unchanged count writes nothing.
    ///
    /// Answers the canonical scope, the count before and the count now. The
    /// caller lines the sessions up with it afterwards, so a refused edit can
    /// never start or stop one.
    pub(crate) fn set_agent_instances(
        &self,
        scope_name: &str,
        name: &str,
        to: Option<u32>,
        by: Option<i64>,
    ) -> Result<(String, u32, u32)> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let current = factory.scope(scope_name)?.clone();
        let directory = factory.scope_path(&current.name)?;
        let path = directory.join(FACTORY_DIR).join(CONFIG_FILE);
        let (text, document, mut from_file) = read_document(&factory, &current, &path)?;
        if from_file.id != current.id || from_file.name != current.name {
            return Err(bad(format!(
                "scope config {} changed identity since startup; restart Factory before editing it",
                path.display()
            )));
        }
        from_file.path = current.path.clone();

        let (declared, location) = find_agent(&from_file, name).ok_or_else(|| {
            bad(format!(
                "scope {:?} has no local agent declaration named {:?} to scale",
                current.name, name
            ))
        })?;
        if !declared.lifetime.is_standing() {
            return Err(bad(format!(
                "{name:?} in {:?} is a task agent; only a standing agent (lifetime: permanent or temporary) keeps instances",
                current.name
            )));
        }
        let previous = declared.instance_count();
        let wanted = match (to, by) {
            (Some(n), None) => i64::from(n),
            (None, Some(delta)) => i64::from(previous) + delta,
            _ => return Err(bad("say how many instances: a count, or +n / -n")),
        };
        if wanted < 1 {
            return Err(bad(format!(
                "{name:?} would be left with {wanted} instances, which would keep nothing up; \
                 the least is 1, and `factory agent stop` takes one down"
            )));
        }
        let wanted = u32::try_from(wanted).map_err(|_| bad(format!("{wanted} instances is more than anyone means")))?;

        match location {
            AgentLocation::Singular => {
                if let Some(AgentRef::Declared { instances, .. }) = &mut from_file.agent {
                    *instances = Some(wanted);
                }
            }
            AgentLocation::List(index) => from_file.agents[index].instances = Some(wanted),
        }
        refuse_bad_instances(&from_file)?;
        if wanted == previous {
            return Ok((current.name, previous, wanted));
        }

        let serialized = edited_declaration(
            &text,
            &document,
            location,
            "instances",
            Value::Number(wanted.into()),
            NewKey::Last,
            &path,
        )?;
        atomic_write(&path, &serialized)?;
        self.replace_scope(&current.id, from_file);
        Ok((current.name, previous, wanted))
    }

    /// Rewrite one declaration's `max_sessions:` in its scope's own config and
    /// make the new limit live, the way `set_agent_instances` does its count.
    /// `factory agent max-sessions` arrives here through
    /// `Request::AgentMaxSessions`. Checked exactly as a load would check it,
    /// before anything is written. An unchanged limit writes nothing.
    ///
    /// Answers the canonical scope and the limit before. Admission reads the
    /// limit from the live snapshot, so nothing else has to be told.
    pub(crate) fn set_agent_max_sessions(
        &self,
        scope_name: &str,
        name: &str,
        max: u32,
    ) -> Result<(String, Option<u32>)> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let current = factory.scope(scope_name)?.clone();
        let directory = factory.scope_path(&current.name)?;
        let path = directory.join(FACTORY_DIR).join(CONFIG_FILE);
        let (text, document, mut from_file) = read_document(&factory, &current, &path)?;
        if from_file.id != current.id || from_file.name != current.name {
            return Err(bad(format!(
                "scope config {} changed identity since startup; restart Factory before editing it",
                path.display()
            )));
        }
        from_file.path = current.path.clone();

        let (declared, location) = find_agent(&from_file, name).ok_or_else(|| {
            bad(format!(
                "scope {:?} has no local agent declaration named {name:?} to limit",
                current.name
            ))
        })?;
        let previous = declared.max_sessions;
        match location {
            AgentLocation::Singular => {
                if let Some(AgentRef::Declared { max_sessions, .. }) = &mut from_file.agent {
                    *max_sessions = Some(max);
                }
            }
            AgentLocation::List(index) => from_file.agents[index].max_sessions = Some(max),
        }
        refuse_zero_max_sessions(&from_file)?;
        refuse_bad_instances(&from_file)?;
        if previous == Some(max) {
            return Ok((current.name, previous));
        }

        let serialized = edited_declaration(
            &text,
            &document,
            location,
            "max_sessions",
            Value::Number(max.into()),
            NewKey::Last,
            &path,
        )?;
        atomic_write(&path, &serialized)?;
        self.replace_scope(&current.id, from_file);
        Ok((current.name, previous))
    }

    /// Rename one declaration in its scope's own config (`#351`): its `name:`
    /// rewritten, or given one if it had none -- a nameless declaration is
    /// named after its harness -- and the new name made live. `factory agent
    /// rename`, `POST /api/agents/rename` and the roster's Rename all arrive
    /// here through `Request::AgentRename`; none of them writes the file
    /// itself. Only a declaration of this scope's own can be renamed, the
    /// rule the roster's Delete follows: an inherited or foreman agent is
    /// renamed where it is declared, or not at all.
    ///
    /// The new name is checked as `configure_agent` checks one, under the
    /// edit lock and before anything is written. An unchanged name writes
    /// nothing. With `write` false nothing is written either way: the same
    /// checks, answered, for a caller with more to check before it commits.
    pub(crate) fn rename_agent_declaration(
        &self,
        scope_name: &str,
        from: &str,
        to: &str,
        write: bool,
    ) -> Result<DeclarationRename> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let current = factory.scope(scope_name)?.clone();
        let directory = factory.scope_path(&current.name)?;
        let path = directory.join(FACTORY_DIR).join(CONFIG_FILE);
        let (text, document, mut from_file) = read_document(&factory, &current, &path)?;
        if from_file.id != current.id || from_file.name != current.name {
            return Err(bad(format!(
                "scope config {} changed identity since startup; restart Factory before editing it",
                path.display()
            )));
        }
        from_file.path = current.path.clone();

        let (declared, location) = find_agent(&from_file, from).ok_or_else(|| {
            bad(format!(
                "scope {:?} has no local agent declaration named {from:?} to rename; an inherited or \
                 foreman agent is renamed where it is declared, and a bare `agent: <harness>` names \
                 no agent to rename",
                current.name
            ))
        })?;
        let to = to.trim().to_string();
        if to.is_empty() {
            return Err(bad("an agent needs a name"));
        }
        if to.contains('/') || to.contains('#') || to.chars().any(char::is_control) {
            return Err(bad("an agent name cannot contain `/`, `#` or control characters"));
        }
        // The scope's own `agent:` resolves tasks created without one by its
        // harness, so a rename takes it away from them when that was its name.
        let default_harness = (matches!(location, AgentLocation::Singular) && from == declared.harness)
            .then(|| declared.harness.clone());
        let mut renamed = DeclarationRename {
            scope: current.name.clone(),
            from: from.to_string(),
            to: to.clone(),
            changed: false,
            default_harness,
        };
        if to == from {
            return Ok(renamed);
        }
        if from_file
            .agents_with(&factory.config.daemon.foreman)
            .iter()
            .any(|agent| agent.name() == to)
        {
            return Err(bad(format!(
                "scope {:?} already declares an agent named {to:?}",
                current.name
            )));
        }
        // A task naming no agent gets the scope's default: its own `agent:`'s
        // harness, or the instance's `default_agent` it inherits. The roster
        // shows that one as an agent of the scope even when nothing declares
        // it, and a declaration on another harness called that would take
        // every such task. One on that harness may be called after it again,
        // as a nameless declaration of it is. Stricter than `configure_agent`,
        // which does not ask.
        let default_agent = from_file
            .agent_adapter()
            .unwrap_or(&factory.config.daemon.default_agent);
        if to == default_agent && to != declared.harness {
            return Err(bad(format!(
                "{to:?} is scope {:?}'s default agent, the one a task naming no agent goes to; an agent \
                 renamed to it would take those tasks",
                current.name
            )));
        }
        match location {
            AgentLocation::Singular => {
                if let Some(AgentRef::Declared { name, .. }) = &mut from_file.agent {
                    *name = Some(to.clone());
                }
            }
            AgentLocation::List(index) => from_file.agents[index].name = Some(to.clone()),
        }
        refuse_bad_instances(&from_file)?;
        refuse_orphaned_orchestrator(&factory, &from_file, from, &path)?;
        renamed.changed = true;
        if !write {
            return Ok(renamed);
        }

        let serialized =
            edited_declaration(&text, &document, location, "name", Value::String(to), NewKey::First, &path)?;
        atomic_write(&path, &serialized)?;
        self.replace_scope(&current.id, from_file);
        Ok(renamed)
    }
}

/// What `rename_agent_declaration` found, and whether it changed the file.
#[derive(Debug, Clone)]
pub(crate) struct DeclarationRename {
    /// The scope's canonical name.
    pub(crate) scope: String,
    pub(crate) from: String,
    /// The new name, trimmed.
    pub(crate) to: String,
    /// False for an unchanged name, which writes nothing.
    pub(crate) changed: bool,
    /// The harness, when this is the scope's own `agent:` and was named
    /// after it: tasks created there without an agent name that harness, and
    /// stop reaching this declaration once it is called something else.
    pub(crate) default_harness: Option<String>,
}

// -- roles ------------------------------------------------------------------
//
// A role layer is one mapping in one file: `scope.roles` in a nested scope's
// own config, or the top-level `roles:` in the instance root's. Edits splice
// exactly one entry of that mapping and leave every other line a person wrote
// where it was, the same promise the agent edits above make. Every splice is
// parsed back before it is written, and refused unless the file then says
// exactly what was asked: a text edit that guessed wrong about somebody's
// YAML must fail loudly, never land.

/// Which of the two places a layer is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RoleFile {
    /// The instance root's config: top-level `roles:`.
    Root,
    /// A nested scope's own config: `scope.roles`.
    Scope,
}

/// Names an agent's `role:` is matched against exactly, typed by people into
/// YAML, into the CLI and into a URL. Kept to what never needs quoting.
fn valid_role_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn line_table(text: &str) -> Vec<(usize, usize, &str)> {
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        lines.push((offset, offset + line.len(), line));
        offset += line.len();
    }
    lines
}

/// A line that says something: not blank, and not only a comment.
fn is_content(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty() && !trimmed.starts_with('#')
}

fn offset_of(lines: &[(usize, usize, &str)], text: &str, index: usize) -> usize {
    lines.get(index).map(|(start, _, _)| *start).unwrap_or(text.len())
}

/// The last line in `from..to` that says something, if any does.
fn last_content(lines: &[(usize, usize, &str)], from: usize, to: usize) -> Option<usize> {
    (from..to).rev().find(|index| is_content(lines[*index].2))
}

/// The first line after `start`, before `to`, that says something at or left
/// of `indent` -- where the block `start` opens ends.
fn block_end(lines: &[(usize, usize, &str)], start: usize, to: usize, indent: usize) -> usize {
    (start + 1..to)
        .find(|index| {
            let line = lines[*index].2;
            is_content(line) && indentation(line).is_some_and(|at| at <= indent)
        })
        .unwrap_or(to)
}

/// Where the value of a list's (or mapping's) key line ends, before `to`. A
/// list may sit at its key's own indent (`agents:` then `- name: x` straight
/// below it); those lines are still the list's.
fn list_end(lines: &[(usize, usize, &str)], key: usize, to: usize, indent: usize) -> usize {
    (key + 1..to)
        .find(|index| {
            let line = lines[*index].2;
            is_content(line)
                && indentation(line).is_some_and(|at| {
                    at < indent || (at == indent && !line.trim_start().starts_with('-'))
                })
        })
        .unwrap_or(to)
}

/// The line after the last content line `last`, and after any comments below
/// it that are indented past `indent` and so still belong to it.
fn own_end(lines: &[(usize, usize, &str)], last: usize, to: usize, indent: usize) -> usize {
    let mut end = last + 1;
    for (index, (_, _, line)) in lines.iter().enumerate().take(to).skip(last + 1) {
        if line.trim().is_empty() {
            continue;
        }
        if !indentation(line).is_some_and(|at| at > indent) {
            break;
        }
        end = index + 1;
    }
    end
}

/// Whether `line` opens the mapping entry `name`, bare or quoted.
fn opens_entry(line: &str, name: &str) -> bool {
    [name.to_string(), format!("\"{name}\""), format!("'{name}'")]
        .iter()
        .any(|key| key_rest(line, key).is_some())
}

fn rendered_role(name: &str, spec: &RoleSpec, indent: usize) -> Result<String> {
    let yaml = serde_yaml_ng::to_string(&BTreeMap::from([(name, spec)])).map_err(|error| {
        FactoryError::Other(anyhow::anyhow!("encoding role {name:?}: {error}"))
    })?;
    let pad = " ".repeat(indent);
    Ok(yaml.lines().map(|line| format!("{pad}{line}\n")).collect())
}

fn rendered_roles(roles: &BTreeMap<String, RoleSpec>, indent: usize) -> Result<String> {
    let mut out = format!("{}roles:\n", " ".repeat(indent));
    for (name, spec) in roles {
        out.push_str(&rendered_role(name, spec, indent + 2)?);
    }
    Ok(out)
}

/// Set (`Some`) or remove (`None`) one entry of the `roles:` mapping that sits
/// at `indent` among `lines[from..to]`. `after` is the whole mapping once the
/// change is made, for the one case with no line of its own to edit: a
/// flow-style `roles: { … }`, which is expanded to a block.
#[allow(clippy::too_many_arguments)]
fn splice_roles_block(
    text: &str,
    lines: &[(usize, usize, &str)],
    from: usize,
    to: usize,
    indent: usize,
    name: &str,
    spec: Option<&RoleSpec>,
    after: &BTreeMap<String, RoleSpec>,
) -> Result<String> {
    let pad = " ".repeat(indent);
    let Some(roles_at) = (from..to).find(|index| {
        let line = lines[*index].2;
        indentation(line) == Some(indent) && key_rest(line, "roles").is_some()
    }) else {
        let Some(spec) = spec else {
            return Err(bad(format!("there is no roles block to remove {name:?} from")));
        };
        // No block yet: open one after the last thing this level says, so it
        // lands inside the scope rather than after a comment meant for
        // whatever follows it.
        let at = last_content(lines, from, to)
            .map(|index| offset_of(lines, text, index + 1))
            .unwrap_or_else(|| offset_of(lines, text, from));
        let addition = format!("{pad}roles:\n{}", rendered_role(name, spec, indent + 2)?);
        return Ok(insert_at(text, at, &addition));
    };

    let rest = key_rest(lines[roles_at].2, "roles").unwrap_or_default();
    if !rest.trim().is_empty() && !rest.trim_start().starts_with('#') {
        let replacement = if after.is_empty() {
            String::new()
        } else {
            rendered_roles(after, indent)?
        };
        let (start, end, _) = lines[roles_at];
        return Ok(format!("{}{}{}", &text[..start], replacement, &text[end..]));
    }

    let end = block_end(lines, roles_at, to, indent);
    let entry_indent = (roles_at + 1..end)
        .filter(|index| is_content(lines[*index].2))
        .filter_map(|index| indentation(lines[index].2))
        .min()
        .unwrap_or(indent + 2);
    let entry_at = (roles_at + 1..end).find(|index| {
        let line = lines[*index].2;
        indentation(line) == Some(entry_indent) && opens_entry(line, name)
    });

    match (entry_at, spec) {
        (Some(entry), Some(spec)) => {
            let entry_end = block_end(lines, entry, end, entry_indent);
            let last = last_content(lines, entry, entry_end).unwrap_or(entry);
            let start = offset_of(lines, text, entry);
            let stop = offset_of(lines, text, last + 1);
            Ok(format!(
                "{}{}{}",
                &text[..start],
                rendered_role(name, spec, entry_indent)?,
                &text[stop..]
            ))
        }
        (None, Some(spec)) => {
            let last = last_content(lines, roles_at, end).unwrap_or(roles_at);
            let at = offset_of(lines, text, last + 1);
            Ok(insert_at(text, at, &rendered_role(name, spec, entry_indent)?))
        }
        (Some(entry), None) => {
            // The last entry takes the block with it, rather than leaving a
            // `roles:` that parses as nothing at all.
            let (start, last) = if after.is_empty() {
                (roles_at, last_content(lines, roles_at, end).unwrap_or(roles_at))
            } else {
                let entry_end = block_end(lines, entry, end, entry_indent);
                (entry, last_content(lines, entry, entry_end).unwrap_or(entry))
            };
            let from = offset_of(lines, text, start);
            let stop = offset_of(lines, text, last + 1);
            Ok(format!("{}{}", &text[..from], &text[stop..]))
        }
        (None, None) => Err(bad(format!("there is no role named {name:?} here to remove"))),
    }
}

/// The file's text with one role set or removed, in whichever of the two
/// places `file` says the layer is written.
fn splice_role(
    text: &str,
    document: &Value,
    file: RoleFile,
    name: &str,
    spec: Option<&RoleSpec>,
    after: &BTreeMap<String, RoleSpec>,
    path: &Path,
) -> Result<String> {
    let lines = line_table(text);
    if file == RoleFile::Root {
        return splice_roles_block(text, &lines, 0, lines.len(), 0, name, spec, after);
    }

    let scope_index = lines
        .iter()
        .position(|(_, _, line)| indentation(line) == Some(0) && key_rest(line, "scope").is_some())
        .ok_or_else(|| {
            bad(format!(
                "scope config {} has no top-level scope block",
                path.display()
            ))
        })?;
    let scope_rest = key_rest(lines[scope_index].2, "scope").unwrap_or_default();
    let block_scope = scope_rest.trim().is_empty() || scope_rest.trim_start().starts_with('#');
    if !block_scope {
        // A flow-style scope has no line for its roles. Expand just that one
        // `scope:` line to a block, as adding an agent to one already does.
        let mut scope = document
            .as_mapping()
            .and_then(|root| root.get(Value::String("scope".into())))
            .cloned()
            .ok_or_else(|| bad(format!("scope config {} has no scope block", path.display())))?;
        let scope_map = mapping(&mut scope, "scope", path)?;
        let key = Value::String("roles".into());
        if after.is_empty() {
            scope_map.remove(&key);
        } else {
            let encoded = serde_yaml_ng::to_value(after).map_err(|error| {
                FactoryError::Other(anyhow::anyhow!("encoding roles: {error}"))
            })?;
            scope_map.insert(key, encoded);
        }
        let comment = scope_rest
            .find('#')
            .map(|at| format!(" {}", scope_rest[at..].trim()))
            .unwrap_or_default();
        let replacement = rendered_scope(&scope, &comment, path)?;
        let (start, end, _) = lines[scope_index];
        return Ok(format!("{}{}{}", &text[..start], replacement, &text[end..]));
    }

    let scope_end = lines
        .iter()
        .enumerate()
        .skip(scope_index + 1)
        .find(|(_, (_, _, line))| is_content(line) && indentation(line) == Some(0))
        .map(|(index, _)| index)
        .unwrap_or(lines.len());
    let child_indent = lines[scope_index + 1..scope_end]
        .iter()
        .filter(|(_, _, line)| is_content(line))
        .filter_map(|(_, _, line)| indentation(line))
        .min()
        .unwrap_or(2);
    splice_roles_block(
        text,
        &lines,
        scope_index + 1,
        scope_end,
        child_indent,
        name,
        spec,
        after,
    )
}

// -------------------------------------------------------- dashboard (`#160`)

/// Where a scope's `dashboard:` block belongs -- `splice_role`'s `RoleFile`,
/// for the one-value block a dashboard layout is rather than the per-name
/// mapping a `roles:` block is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DashboardFile {
    /// The instance root's own config: top-level `dashboard:`.
    Root,
    /// A nested scope's own config: `scope.dashboard`.
    Scope,
}

/// The `dashboard:` block's own rendering, indented to sit at `indent` --
/// `rendered_role`'s trick (wrap in a one-entry map so `serde_yaml_ng` names
/// the key), then pad every line of the body two further.
fn rendered_dashboard(config: &DashboardConfig, indent: usize) -> Result<String> {
    let yaml = serde_yaml_ng::to_string(&BTreeMap::from([("dashboard", config)]))
        .map_err(|error| FactoryError::Other(anyhow::anyhow!("encoding dashboard: {error}")))?;
    let pad = " ".repeat(indent);
    Ok(yaml.lines().map(|line| format!("{pad}{line}\n")).collect())
}

/// Set (`Some`) or remove (`None`) the whole `dashboard:` block that sits at
/// `indent` among `lines[from..to]`.
fn splice_dashboard_block(
    text: &str,
    lines: &[(usize, usize, &str)],
    from: usize,
    to: usize,
    indent: usize,
    spec: Option<&DashboardConfig>,
) -> Result<String> {
    let rendered = spec.map(|spec| rendered_dashboard(spec, indent)).transpose()?;
    splice_whole_block(text, lines, from, to, indent, "dashboard", rendered.as_deref())
}

/// Put `rendered` in the place of the whole `key:` block that sits at
/// `indent` among `lines[from..to]`, or with `None` take the block out.
/// Unlike `splice_roles_block`, there is no per-entry key to search for
/// inside it: the key names one value, replaced or removed whole, the same
/// way `Config::dashboard_for_scope` reads it -- so once the key's own line
/// is found, its whole span (`block_end`) is either replaced with the new
/// rendering or dropped entirely, never edited line by line.
fn splice_whole_block(
    text: &str,
    lines: &[(usize, usize, &str)],
    from: usize,
    to: usize,
    indent: usize,
    key: &str,
    rendered: Option<&str>,
) -> Result<String> {
    let Some(at) = (from..to).find(|index| {
        let line = lines[*index].2;
        indentation(line) == Some(indent) && key_rest(line, key).is_some()
    }) else {
        let Some(rendered) = rendered else {
            return Err(bad(format!("there is no {key} block here to remove")));
        };
        // No block yet: open one after the last thing this level says, so it
        // lands inside the scope rather than after a comment meant for
        // whatever follows it -- `splice_roles_block`'s same insert rule.
        let at = last_content(lines, from, to)
            .map(|index| offset_of(lines, text, index + 1))
            .unwrap_or_else(|| offset_of(lines, text, from));
        return Ok(insert_at(text, at, rendered));
    };

    let rest = key_rest(lines[at].2, key).unwrap_or_default();
    if !rest.trim().is_empty() && !rest.trim_start().starts_with('#') {
        // A flow-style or inline `dashboard: ...` -- one line to replace or
        // drop, the same as `splice_roles_block`'s flow-style `roles:` case.
        let (start, end, _) = lines[at];
        return Ok(format!("{}{}{}", &text[..start], rendered.unwrap_or_default(), &text[end..]));
    }

    let end = block_end(lines, at, to, indent);
    // Trim back to the last real content line, the same way
    // `splice_roles_block`'s own replace/remove branches do: `block_end`
    // stops at the next line that says something, which sweeps up a
    // trailing comment meant for whatever follows (`# the lead runs the
    // board` sitting right before `lead:`, in that file's own test) unless
    // it is handed back here first.
    let last = last_content(lines, at, end).unwrap_or(at);
    let start = offset_of(lines, text, at);
    let stop = offset_of(lines, text, last + 1);
    Ok(format!("{}{}{}", &text[..start], rendered.unwrap_or_default(), &text[stop..]))
}

/// The file's text with the scope's own `dashboard:` set or removed, in
/// whichever of the two places `file` says the layer is written --
/// `splice_role`'s own structure, minus the per-entry search a mapping needs.
fn splice_dashboard(
    text: &str,
    document: &Value,
    file: DashboardFile,
    spec: Option<&DashboardConfig>,
    path: &Path,
) -> Result<String> {
    let lines = line_table(text);
    if file == DashboardFile::Root {
        return splice_dashboard_block(text, &lines, 0, lines.len(), 0, spec);
    }

    let scope_index = lines
        .iter()
        .position(|(_, _, line)| indentation(line) == Some(0) && key_rest(line, "scope").is_some())
        .ok_or_else(|| bad(format!("scope config {} has no top-level scope block", path.display())))?;
    let scope_rest = key_rest(lines[scope_index].2, "scope").unwrap_or_default();
    let block_scope = scope_rest.trim().is_empty() || scope_rest.trim_start().starts_with('#');
    if !block_scope {
        // A flow-style scope has no line of its own for `dashboard:`. Expand
        // just that one `scope:` line to a block, as `splice_role` does.
        let mut scope = document
            .as_mapping()
            .and_then(|root| root.get(Value::String("scope".into())))
            .cloned()
            .ok_or_else(|| bad(format!("scope config {} has no scope block", path.display())))?;
        let scope_map = mapping(&mut scope, "scope", path)?;
        let key = Value::String("dashboard".into());
        match spec {
            None => {
                scope_map.remove(&key);
            }
            Some(spec) => {
                let encoded = serde_yaml_ng::to_value(spec)
                    .map_err(|error| FactoryError::Other(anyhow::anyhow!("encoding dashboard: {error}")))?;
                scope_map.insert(key, encoded);
            }
        }
        let comment = scope_rest
            .find('#')
            .map(|at| format!(" {}", scope_rest[at..].trim()))
            .unwrap_or_default();
        let replacement = rendered_scope(&scope, &comment, path)?;
        let (start, end, _) = lines[scope_index];
        return Ok(format!("{}{}{}", &text[..start], replacement, &text[end..]));
    }

    let scope_end = lines
        .iter()
        .enumerate()
        .skip(scope_index + 1)
        .find(|(_, (_, _, line))| is_content(line) && indentation(line) == Some(0))
        .map(|(index, _)| index)
        .unwrap_or(lines.len());
    let child_indent = lines[scope_index + 1..scope_end]
        .iter()
        .filter(|(_, _, line)| is_content(line))
        .filter_map(|(_, _, line)| indentation(line))
        .min()
        .unwrap_or(2);
    splice_dashboard_block(text, &lines, scope_index + 1, scope_end, child_indent, spec)
}

/// `document` with `dashboard`/`scope.dashboard` set to `spec` (or removed),
/// as a `Value` rather than text -- what the freshly spliced and reparsed
/// file is compared against below, so the parse-back check catches *any*
/// stray change the splice made, not only ones that happen to show up in the
/// one field `Config`/`ScopeFile` decode back out of it.
fn expected_document(document: &Value, file: DashboardFile, spec: Option<&DashboardConfig>, path: &Path) -> Result<Value> {
    let mut expected = document.clone();
    let target = match file {
        DashboardFile::Root => mapping(&mut expected, "the document", path)?,
        DashboardFile::Scope => {
            let root = mapping(&mut expected, "the document", path)?;
            let scope = root
                .get_mut(Value::String("scope".into()))
                .ok_or_else(|| bad(format!("scope config {} has no scope block", path.display())))?;
            mapping(scope, "scope", path)?
        }
    };
    let key = Value::String("dashboard".into());
    match spec {
        Some(spec) => {
            let encoded = serde_yaml_ng::to_value(spec)
                .map_err(|error| FactoryError::Other(anyhow::anyhow!("encoding dashboard: {error}")))?;
            target.insert(key, encoded);
        }
        None => {
            target.remove(&key);
        }
    }
    Ok(expected)
}

impl Engine {
    /// Write one role into a scope's own config and make it hold from the
    /// next request. `replace` must say whether the file already defines it:
    /// creating over a definition, or editing one that is not there, is a
    /// mistake about which scope the page is looking at, not a request to
    /// guess.
    pub(crate) async fn define_role(
        &self,
        scope_name: &str,
        name: &str,
        mut spec: RoleSpec,
        replace: bool,
    ) -> Result<(String, String)> {
        let name = name.trim().to_string();
        if !valid_role_name(&name) {
            return Err(bad(
                "a role name is letters, digits, `-`, `_` and `.`, and cannot be empty",
            ));
        }
        if name == Role::WORKER || name == Role::FOREMAN || name == Role::TRIAGER {
            return Err(bad(format!(
                "{name:?} is a built-in role and cannot be redefined at any level"
            )));
        }
        spec.describe = spec
            .describe
            .map(|describe| describe.trim().to_string())
            .filter(|describe| !describe.is_empty());
        spec.grants = spec
            .grants
            .into_iter()
            .map(|grant| grant.trim().to_string())
            .filter(|grant| !grant.is_empty())
            .collect();
        let given = self.given_roles().await?;
        let scope = self.edit_role_layer(scope_name, &name, Some(spec), &given, |_, current, before, _| {
            match (before.contains_key(&name), replace) {
                (true, false) => Err(bad(format!(
                    "{} already defines {name:?}; edit that definition instead",
                    current.name
                ))),
                (false, true) => Err(bad(format!(
                    "{} defines no role named {name:?} of its own to edit. \
                     An inherited role is overridden by defining it here",
                    current.name
                ))),
                _ => Ok(()),
            }
        })?;
        Ok((scope, name))
    }

    /// Remove one role from a scope's own config. Refused while any agent --
    /// in this scope or below it, declared or given -- still resolves the
    /// name to this definition, and the refusal names every one of them.
    pub(crate) async fn delete_role(&self, scope_name: &str, name: &str) -> Result<(String, String)> {
        let name = name.trim().to_string();
        if name == Role::WORKER || name == Role::FOREMAN || name == Role::TRIAGER {
            return Err(bad(format!("{name:?} is a built-in role and cannot be deleted")));
        }
        let given = self.given_roles().await?;
        let scope = self.edit_role_layer(scope_name, &name, None, &given, |factory, current, before, origin| {
            if !before.contains_key(&name) {
                return Err(bad(format!(
                    "{} defines no role named {name:?} of its own. \
                     An inherited role is removed where it is defined",
                    current.name
                )));
            }
            let dependents = self.l3_service().dependents_of(factory, origin, &Role::new(name.clone()), &given)?;
            if !dependents.is_empty() {
                return Err(bad(format!(
                    "{name:?} is still held by {}. Give them another role first",
                    dependents.join(", ")
                )));
            }
            Ok(())
        })?;
        Ok((scope, name))
    }

    /// Every role somebody gave a standing agent, by agent id. Read before a
    /// role edit takes the configuration lock, which is a plain mutex and
    /// cannot be held across the store's await.
    /// A given role is the declaration's, kept on instance 1's row; the other
    /// instances only wear it (`#329`), so they are not holders of their own.
    async fn given_roles(&self) -> Result<HashMap<String, Role>> {
        Ok(self
            .l4.store
            .agents()
            .await?
            .into_iter()
            .filter(|agent| agent.instance == 1)
            .filter_map(|agent| agent.assigned_role.map(|role| (agent.id, role)))
            .collect())
    }

    /// Set or remove one role in the layer `scope_name` writes, after `check`
    /// has had its say about the layer as it stands. The whole instance is
    /// validated with the change applied before a byte is written: no agent,
    /// declared or given, may be left on a role nothing in its chain defines.
    fn edit_role_layer(
        &self,
        scope_name: &str,
        name: &str,
        spec: Option<RoleSpec>,
        given: &HashMap<String, Role>,
        check: impl FnOnce(
            &Factory,
            &Scope,
            &BTreeMap<String, RoleSpec>,
            &RoleOrigin,
        ) -> Result<()>,
    ) -> Result<String> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let current = factory.scope(scope_name)?.clone();
        // The instance root writes its roles at the top of its own file; every
        // other scope writes them under its `scope:` block.
        let origin = crate::roles::layer_written_by(&factory, &current);
        let file = match origin {
            RoleOrigin::Instance => RoleFile::Root,
            _ => RoleFile::Scope,
        };
        let path = match file {
            RoleFile::Root => factory.factory_dir().join(CONFIG_FILE),
            RoleFile::Scope => factory
                .scope_path(&current.name)?
                .join(FACTORY_DIR)
                .join(CONFIG_FILE),
        };

        let text = fs::read_to_string(&path).map_err(|error| {
            FactoryError::Other(anyhow::anyhow!("reading {}: {error}", path.display()))
        })?;
        let document: Value = serde_yaml_ng::from_str(&text)
            .map_err(|error| bad(format!("parsing {}: {error}", path.display())))?;
        let mut from_file = None;
        let before = match file {
            RoleFile::Root => {
                let config: Config = serde_yaml_ng::from_str(&text)
                    .map_err(|error| bad(format!("parsing {}: {error}", path.display())))?;
                config.roles
            }
            RoleFile::Scope => {
                let (_, _, mut scope) = read_document(&factory, &current, &path)?;
                if scope.id != current.id || scope.name != current.name {
                    return Err(bad(format!(
                        "scope config {} changed identity since startup; restart Factory before editing it",
                        path.display()
                    )));
                }
                scope.path = current.path.clone();
                let roles = scope.roles.clone();
                from_file = Some(scope);
                roles
            }
        };

        check(&factory, &current, &before, &origin)?;

        let mut after = before.clone();
        match &spec {
            Some(spec) => {
                after.insert(name.to_string(), spec.clone());
            }
            None => {
                after.remove(name);
            }
        }

        // The instance as it would be, checked whole.
        let mut candidate = factory.clone();
        match (&file, &mut from_file) {
            (RoleFile::Root, _) => candidate.config.roles = after.clone(),
            (RoleFile::Scope, Some(scope)) => {
                scope.roles = after.clone();
                if let Some(slot) = candidate.config.scopes.iter_mut().find(|s| s.id == current.id) {
                    *slot = scope.clone();
                }
            }
            (RoleFile::Scope, None) => unreachable!("a scope layer was read from its file"),
        }
        candidate.config.validate()?;
        for (id, role) in given {
            let Some((scope, agent)) = id.rsplit_once('/') else { continue };
            // A row whose scope has gone is swept by the next reconcile. No edit
            // here can change what it may do, and it must not refuse every role
            // write in the instance until then.
            if candidate.scope(scope).is_err() {
                continue;
            }
            if !candidate.roles_for(scope)?.contains(role) {
                return Err(bad(format!(
                    "{agent} in {scope} was given the role {:?}, which nothing in {scope} would define after this change. \
                     Give it another role first",
                    role.as_str()
                )));
            }
        }

        let serialized = splice_role(&text, &document, file, name, spec.as_ref(), &after, &path)?;
        let written: BTreeMap<String, RoleSpec> = match file {
            RoleFile::Root => serde_yaml_ng::from_str::<Config>(&serialized).map(|c| c.roles),
            RoleFile::Scope => serde_yaml_ng::from_str::<ScopeFile>(&serialized).map(|f| f.scope.roles),
        }
        .map_err(|error| {
            FactoryError::Other(anyhow::anyhow!(
                "could not edit the roles in {} without breaking it ({error}); nothing was written",
                path.display()
            ))
        })?;
        if written != after {
            return Err(FactoryError::Other(anyhow::anyhow!(
                "could not edit the roles in {} without changing more than {name:?}; nothing was written",
                path.display()
            )));
        }
        atomic_write(&path, &serialized)?;

        match (file, from_file) {
            (RoleFile::Root, _) => self.replace_instance_roles(after),
            (RoleFile::Scope, Some(scope)) => self.replace_scope(&current.id, scope),
            (RoleFile::Scope, None) => unreachable!("a scope layer was read from its file"),
        }
        Ok(current.name)
    }
}

impl Engine {
    /// Save `scope_name`'s own dashboard layout whole and make it hold from
    /// the next request -- `edit_role_layer`, for the one-value `dashboard:`
    /// block instead of a `roles:` mapping (`#160`).
    pub(crate) fn set_dashboard(&self, scope_name: &str, tiles: Vec<Tile>) -> Result<String> {
        self.edit_dashboard_layer(scope_name, Some(DashboardConfig { tiles }))
    }

    /// Remove `scope_name`'s own `dashboard:` block, revealing whatever it
    /// was overriding. Refused when the scope writes no block of its own.
    pub(crate) fn reset_dashboard(&self, scope_name: &str) -> Result<String> {
        self.edit_dashboard_layer(scope_name, None)
    }

    /// Set (`Some`) or remove (`None`) `scope_name`'s own dashboard layer,
    /// after the same sequence `edit_role_layer` follows: take the edit
    /// lock, read the one file this layer writes, build the instance as it
    /// would be with the change applied, validate it whole, splice only the
    /// `dashboard:` block, parse the result back and refuse if anything but
    /// that block moved, then write atomically and update the live
    /// snapshot. No `given`/dependents check -- a layout cannot orphan an
    /// agent's role the way removing a role definition could, so there is
    /// nothing else here to guard.
    fn edit_dashboard_layer(&self, scope_name: &str, spec: Option<DashboardConfig>) -> Result<String> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let current = factory.scope(scope_name)?.clone();
        // The instance root writes its dashboard at the top of its own file;
        // every other scope writes it under its `scope:` block -- the same
        // split `edit_role_layer` makes for a role layer.
        let origin = crate::roles::layer_written_by(&factory, &current);
        let file = match origin {
            RoleOrigin::Instance => DashboardFile::Root,
            _ => DashboardFile::Scope,
        };
        let path = match file {
            DashboardFile::Root => factory.factory_dir().join(CONFIG_FILE),
            DashboardFile::Scope => factory
                .scope_path(&current.name)?
                .join(FACTORY_DIR)
                .join(CONFIG_FILE),
        };

        let text = fs::read_to_string(&path).map_err(|error| {
            FactoryError::Other(anyhow::anyhow!("reading {}: {error}", path.display()))
        })?;
        let document: Value = serde_yaml_ng::from_str(&text)
            .map_err(|error| bad(format!("parsing {}: {error}", path.display())))?;

        let mut from_file = None;
        let before = match file {
            DashboardFile::Root => {
                let config: Config = serde_yaml_ng::from_str(&text)
                    .map_err(|error| bad(format!("parsing {}: {error}", path.display())))?;
                config.dashboard
            }
            DashboardFile::Scope => {
                let (_, _, mut scope) = read_document(&factory, &current, &path)?;
                if scope.id != current.id || scope.name != current.name {
                    return Err(bad(format!(
                        "scope config {} changed identity since startup; restart Factory before editing it",
                        path.display()
                    )));
                }
                scope.path = current.path.clone();
                let dashboard = scope.dashboard.clone();
                from_file = Some(scope);
                dashboard
            }
        };

        if spec.is_none() && before.is_none() {
            let hint = match factory.dashboard_for(Some(&current.name))? {
                (_, Some(source)) => format!(" It currently shows {source:?}'s layout."),
                (_, None) => " It currently shows the built-in default.".to_string(),
            };
            return Err(bad(format!(
                "{} defines no dashboard of its own to reset. An inherited layout is removed where \
                 it is defined.{hint}",
                current.name
            )));
        }

        // The instance as it would be, checked whole -- unknown metrics,
        // empty tiles and bad sizes are refused here, naming the block and
        // the tile (`DashboardConfig::validate`), before a byte is written.
        let mut candidate = factory.clone();
        match (&file, &mut from_file) {
            (DashboardFile::Root, _) => candidate.config.dashboard = spec.clone(),
            (DashboardFile::Scope, Some(scope)) => {
                scope.dashboard = spec.clone();
                if let Some(slot) = candidate.config.scopes.iter_mut().find(|s| s.id == current.id) {
                    *slot = scope.clone();
                }
            }
            (DashboardFile::Scope, None) => unreachable!("a scope layer was read from its file"),
        }
        candidate.config.validate()?;

        let serialized = splice_dashboard(&text, &document, file, spec.as_ref(), &path)?;
        let written: Value = serde_yaml_ng::from_str(&serialized).map_err(|error| {
            FactoryError::Other(anyhow::anyhow!(
                "could not edit the dashboard in {} without breaking it ({error}); nothing was written",
                path.display()
            ))
        })?;
        let expected = expected_document(&document, file, spec.as_ref(), &path)?;
        if written != expected {
            return Err(FactoryError::Other(anyhow::anyhow!(
                "could not edit the dashboard in {} without changing more than its own dashboard block; \
                 nothing was written",
                path.display()
            )));
        }
        atomic_write(&path, &serialized)?;

        match (file, from_file) {
            (DashboardFile::Root, _) => self.replace_instance_dashboard(spec),
            (DashboardFile::Scope, Some(scope)) => self.replace_scope(&current.id, scope),
            (DashboardFile::Scope, None) => unreachable!("a scope layer was read from its file"),
        }
        Ok(current.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use factory_core::config::{Instance as InstanceInfo, Sandbox};
    use factory_core::role::Role;
    use factory_plugins::registry::Registry;
    use factory_plugins::SqliteStore;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str, yaml: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "factory-agent-config-{tag}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(root.join(FACTORY_DIR)).unwrap();
            fs::write(root.join(FACTORY_DIR).join(CONFIG_FILE), yaml).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn agent(name: &str) -> ScopeAgent {
        ScopeAgent {
            name: Some(name.into()),
            harness: "pi".into(),
            lifetime: Lifetime::Temporary,
            role: Role::worker(),
            autostart: Some(false),
            args: vec!["--model".into(), "local model".into()],
            sandbox: Sandbox::None,
            openshell: None,
            provider: None,
            max_sessions: None,
            instances: None,
            ack_timeout_seconds: None,
            track_work: None,
        }
    }

    fn engine(scratch: &Scratch) -> Arc<Engine> {
        engine_with(scratch, Default::default())
    }

    fn engine_with(scratch: &Scratch, infrastructure: factory_core::config::Infrastructure) -> Arc<Engine> {
        let scope: Scope = serde_yaml_ng::from_str("id: scope-id\nname: demo\n").unwrap();
        let factory = Factory {
            root: scratch.0.clone(),
            config: Config {
                instance: InstanceInfo {
                    id: "i".into(),
                    name: "test".into(),
                },
                scopes: vec![scope],
                infrastructure,
                ..Default::default()
            },
        };
        Arc::new(Engine::new(
            factory,
            Registry::with_builtins(),
            Arc::new(SqliteStore::in_memory().unwrap()),
            PathBuf::from("factory"),
            vec![],
        ))
    }

    #[test]
    fn adding_an_agent_preserves_unrelated_data_and_updates_the_live_snapshot() {
        let scratch = Scratch::new(
            "preserve",
            "# file owner note\nversion: 1\nruntime:\n  # keep this provider note\n  provider: local\nscope:\n  id: scope-id\n  name: demo\n  runtime: herdr\n",
        );
        let engine = engine(&scratch);

        let (scope, saved) = engine.configure_agent("demo", agent("reviewer")).unwrap();

        assert_eq!(scope, "demo");
        assert_eq!(saved.args, vec!["--model", "local model"]);
        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(text.contains("# file owner note"));
        assert!(text.contains("# keep this provider note"));
        let yaml: Value = serde_yaml_ng::from_str(&text).unwrap();
        assert_eq!(yaml["runtime"]["provider"].as_str(), Some("local"));
        assert_eq!(yaml["scope"]["runtime"].as_str(), Some("herdr"));
        assert_eq!(
            yaml["scope"]["agents"][0]["name"].as_str(),
            Some("reviewer")
        );
        assert_eq!(
            engine.resolve_agent("demo", "reviewer").unwrap().1,
            "pi",
            "the running daemon uses the saved declaration"
        );
    }

    /// `configure_agent` hands the whole `ScopeAgent` to `serde_yaml_ng`
    /// (`append_agent`/`rendered_item`), so a new field needs nothing named
    /// here to be written -- but the default has to stay invisible, per
    /// `Sandbox::is_none`, or every agent added from now on grows a
    /// `sandbox: none` line nobody asked for.
    #[test]
    fn a_default_sandbox_is_never_written_into_the_file() {
        let scratch = Scratch::new(
            "sandbox-default",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n",
        );
        let engine = engine(&scratch);

        engine.configure_agent("demo", agent("reviewer")).unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(
            !text.contains("sandbox"),
            "the default sandbox never appears in the file: {text}"
        );
    }

    #[test]
    fn a_declared_sandbox_is_written_and_reloaded() {
        let scratch = Scratch::new(
            "sandbox-declared",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n",
        );
        let engine = engine(&scratch);
        let mut boxed = agent("boxed");
        boxed.sandbox = Sandbox::Docker;

        engine.configure_agent("demo", boxed).unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(text.contains("sandbox: docker"), "{text}");
        let reloaded: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
        assert_eq!(
            reloaded.scope.declared_agents()[0].sandbox,
            Sandbox::Docker,
            "the file round-trips back into the same value"
        );
    }

    fn one_provider() -> factory_core::config::Infrastructure {
        serde_yaml_ng::from_str(
            "providers:\n  - name: openrouter\n    vendor: openrouter\n    kind: api-key\n    env: OPENROUTER_API_KEY\n",
        )
        .unwrap()
    }

    /// The roster must never write a declaration the next start refuses:
    /// an undeclared provider is turned away before the file is touched.
    #[test]
    fn an_undeclared_provider_is_refused_with_the_file_untouched() {
        let scratch = Scratch::new("provider-unknown", "version: 1\nscope:\n  id: scope-id\n  name: demo\n");
        let engine = engine_with(&scratch, one_provider());
        let path = scratch.0.join(FACTORY_DIR).join(CONFIG_FILE);
        let before = fs::read(&path).unwrap();
        let mut typo = agent("lab");
        typo.provider = Some("openruter".into());

        let e = engine.configure_agent("demo", typo).unwrap_err().to_string();
        assert!(e.contains("openruter") && e.contains("openrouter"), "{e}");
        assert_eq!(fs::read(path).unwrap(), before);
    }

    #[test]
    fn a_declared_provider_is_written_and_reloaded() {
        let scratch = Scratch::new("provider-declared", "version: 1\nscope:\n  id: scope-id\n  name: demo\n");
        let engine = engine_with(&scratch, one_provider());
        let mut lab = agent("lab");
        lab.provider = Some(" openrouter ".into());

        engine.configure_agent("demo", lab).unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(text.contains("provider: openrouter"), "{text}");
        let reloaded: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
        assert_eq!(reloaded.scope.declared_agents()[0].provider.as_deref(), Some("openrouter"));
    }

    /// The roster edits the root scope through this same reader, and the
    /// root's file is where `infrastructure:` lives -- a provider block must
    /// never make that file uneditable.
    #[test]
    fn the_root_file_with_its_providers_stays_editable() {
        let scratch = Scratch::new(
            "provider-root",
            "version: 1\ninstance: { id: i, name: test }\n\
             infrastructure:\n  providers:\n    - name: openrouter\n      vendor: openrouter\n      kind: api-key\n\
             scope:\n  id: scope-id\n  name: demo\n",
        );
        let engine = engine_with(&scratch, one_provider());
        let mut lab = agent("lab");
        lab.provider = Some("openrouter".into());

        engine.configure_agent("demo", lab).unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(text.contains("infrastructure:\n  providers:"), "left where it was: {text}");
        assert!(text.contains("provider: openrouter"), "{text}");
    }

    #[test]
    fn a_rejected_agent_leaves_the_file_byte_for_byte_unchanged() {
        let yaml =
            "version: 1\nruntime: { provider: local }\nscope: { id: scope-id, name: demo }\n";
        let scratch = Scratch::new("atomic", yaml);
        let engine = engine(&scratch);
        let path = scratch.0.join(FACTORY_DIR).join(CONFIG_FILE);
        let before = fs::read(&path).unwrap();
        let mut invalid = agent("bad");
        invalid.harness = "missing-adapter".into();

        assert!(engine.configure_agent("demo", invalid).is_err());
        assert_eq!(fs::read(path).unwrap(), before);
    }

    /// `#385`: an agent added from the roster keeps its own
    /// acknowledgement timeout on disk and in the live snapshot, and a zero
    /// is refused before the file is touched -- the same refusal a load
    /// would make, so the edit cannot leave a config the daemon will not start.
    #[test]
    fn an_added_agent_keeps_its_ack_timeout_and_a_zero_is_refused_before_writing() {
        let yaml = "version: 1\nscope: { id: scope-id, name: demo }\n";
        let scratch = Scratch::new("ack-timeout", yaml);
        let engine = engine(&scratch);
        let path = scratch.0.join(FACTORY_DIR).join(CONFIG_FILE);
        let before = fs::read(&path).unwrap();

        let zero = ScopeAgent {
            ack_timeout_seconds: Some(0),
            ..agent("local")
        };
        let error = engine
            .configure_agent("demo", zero)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ack_timeout_seconds: 0"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);

        let local = ScopeAgent {
            ack_timeout_seconds: Some(600),
            ..agent("local")
        };
        engine.configure_agent("demo", local).unwrap();
        let yaml: Value = serde_yaml_ng::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            yaml["scope"]["agents"][0]["ack_timeout_seconds"].as_u64(),
            Some(600)
        );
        let (_, _, declared) = engine.resolve_agent("demo", "local").unwrap();
        assert_eq!(declared.unwrap().ack_timeout_seconds, Some(600));
    }

    #[test]
    fn duplicate_effective_names_are_rejected() {
        let scratch = Scratch::new(
            "duplicate",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - harness: pi\n",
        );
        let engine = engine(&scratch);
        let duplicate = ScopeAgent {
            name: None,
            ..agent("ignored")
        };

        let error = engine
            .configure_agent("demo", duplicate)
            .unwrap_err()
            .to_string();
        assert!(error.contains("already declares"), "{error}");
    }

    #[test]
    fn an_existing_agent_list_is_extended_without_moving_other_scope_fields() {
        let scratch = Scratch::new(
            "existing",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - name: first\n      harness: codex\n  # the store stays below the roster\n  task_store: sqlite\n",
        );
        let engine = engine(&scratch);

        engine.configure_agent("demo", agent("second")).unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(text.contains("# the store stays below the roster"));
        assert!(text.find("name: first").unwrap() < text.find("name: second").unwrap());
        assert!(text.find("name: second").unwrap() < text.find("task_store: sqlite").unwrap());
    }

    const HEAD: &str = "version: 1\nscope:\n  id: scope-id\n  name: demo\n";

    /// A list may sit level with its key; the new item goes after the last
    /// one, at the same indent, and no other byte moves.
    #[test]
    fn adding_to_a_level_list_appends_after_the_last_item() {
        for (tag, before, after) in [
            ("last", "  agents:\n  - harness: shell\n    name: a-shell\n", ""),
            ("followed", "  agents:\n  - harness: shell\n    name: a-shell\n", "  runtime: herdr\n"),
            ("trailing-comments", "  agents: # roster\n  # the first\n  - harness: shell\n    name: a-shell\n    # part of the item\n", "\n  # about the runtime\n  runtime: herdr\n"),
            ("between", "  agents:\n  - harness: shell\n\n# at column 0\n  - harness: pi\n    name: a-pi\n", "# after the scope\n"),
            ("indented", "  agents:\n    - harness: shell\n      name: a-shell\n", "  # about the runtime\n  runtime: herdr\n"),
        ] {
            let scratch = Scratch::new(&format!("level-add-{tag}"), &format!("{HEAD}{before}{after}"));
            let engine = engine(&scratch);
            engine.configure_agent("demo", agent("new-one")).unwrap_or_else(|e| panic!("{tag}: {e}"));
            let pad = if tag == "indented" { 4 } else { 2 };
            let item = rendered_item(&agent("new-one"), pad).unwrap();
            assert_eq!(file_text(&scratch), format!("{HEAD}{before}{item}{after}"), "{tag}");
        }
    }

    #[test]
    fn adding_to_a_level_list_keeps_crlf() {
        let before = format!("{HEAD}  agents:\n  - harness: shell\n    name: a-shell\n")
            .replace('\n', "\r\n");
        let scratch = Scratch::new("level-add-crlf", &before);
        engine(&scratch)
            .configure_agent("demo", agent("new-one"))
            .unwrap();
        let item = rendered_item(&agent("new-one"), 2)
            .unwrap()
            .replace('\n', "\r\n");
        assert_eq!(file_text(&scratch), format!("{before}{item}"));
    }

    #[test]
    fn adding_to_a_list_holding_only_comments_goes_below_them() {
        let before = format!("{HEAD}  agents:\n    # nobody yet\n");
        let after = "  # about the runtime\n  runtime: herdr\n";
        let scratch = Scratch::new("add-comments-only", &format!("{before}{after}"));
        engine(&scratch)
            .configure_agent("demo", agent("new-one"))
            .unwrap();
        let item = rendered_item(&agent("new-one"), 4).unwrap();
        assert_eq!(file_text(&scratch), format!("{before}{item}{after}"));
    }

    /// An inline list is expanded with what a person wrote and nothing more.
    #[test]
    fn expanding_an_inline_list_adds_no_defaults_and_keeps_its_comment() {
        let scratch = Scratch::new(
            "add-inline",
            &format!("{HEAD}  agents: [{{ harness: shell }}] # roster\n"),
        );
        engine(&scratch)
            .configure_agent("demo", agent("new-one"))
            .unwrap();
        let item = rendered_item(&agent("new-one"), 4).unwrap();
        assert_eq!(
            file_text(&scratch),
            format!("{HEAD}  agents: # roster\n    - harness: shell\n{item}")
        );
    }

    const LEVEL: [&str; 3] = [
        "  # first\n  - harness: shell\n    name: one\n    # part of one\n",
        "  # second\n  - harness: pi\n    name: two\n\n",
        "  # third\n  - harness: codex\n    name: three\n",
    ];
    const TAIL: &str = "  # about the runtime\n  runtime: herdr\n";

    #[test]
    fn deleting_from_a_level_list_removes_only_that_item() {
        let [one, two, three] = LEVEL;
        let before = format!("{HEAD}  agents:\n{one}{two}{three}{TAIL}");
        for (name, gone) in [
            (
                "one",
                "  - harness: shell\n    name: one\n    # part of one\n",
            ),
            ("two", "  - harness: pi\n    name: two\n"),
            ("three", "  - harness: codex\n    name: three\n"),
        ] {
            let scratch = Scratch::new(&format!("level-delete-{name}"), &before);
            let engine = engine(&scratch);
            engine
                .delete_agent_declaration("demo", name)
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(file_text(&scratch), before.replace(gone, ""), "{name}");
            assert!(engine.resolve_agent("demo", name).is_err());
        }
    }

    #[test]
    fn deleting_the_only_item_of_a_level_list_keeps_the_comments_around_it() {
        let scratch = Scratch::new(
            "level-delete-only",
            &format!(
                "{HEAD}  agents: # roster\n  # first\n  - harness: shell\n    name: one\n{TAIL}"
            ),
        );
        engine(&scratch)
            .delete_agent_declaration("demo", "one")
            .unwrap();
        assert_eq!(
            file_text(&scratch),
            format!("{HEAD}  agents: [] # roster\n  # first\n{TAIL}")
        );
    }

    #[test]
    fn scaling_and_renaming_a_level_list_change_one_line() {
        let before = format!(
            "{HEAD}  agents:\n  - harness: shell\n    name: one\n    lifetime: permanent\n# at column 0\n  - harness: pi\n    name: two\n    lifetime: permanent\n{TAIL}"
        );
        let scratch = Scratch::new("level-scale-rename", &before);
        let engine = engine(&scratch);

        engine
            .set_agent_instances("demo", "two", Some(2), None)
            .unwrap();
        let scaled = before.replace(
            "name: two\n    lifetime: permanent\n",
            "name: two\n    lifetime: permanent\n    instances: 2\n",
        );
        assert_eq!(file_text(&scratch), scaled);

        engine
            .rename_agent_declaration("demo", "two", "lead", true)
            .unwrap();
        assert_eq!(
            file_text(&scratch),
            scaled.replace("name: two", "name: lead")
        );
    }

    #[tokio::test]
    async fn a_role_and_a_dashboard_are_written_beside_a_level_list() {
        let before = format!("{HEAD}  agents:\n  - harness: shell\n    name: one\n");
        let scratch = Scratch::new("level-splicers", &before);
        let engine = engine(&scratch);
        let lines = line_table(&before);
        let text = splice_roles_block(
            &before,
            &lines,
            4,
            lines.len(),
            2,
            "scribe",
            Some(&spec("writes", &[], "scope")),
            &BTreeMap::new(),
        )
        .unwrap();
        let parsed: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
        assert!(
            parsed.scope.roles.contains_key("scribe") && parsed.scope.agents.len() == 1,
            "{text}"
        );
        engine
            .set_dashboard("demo", vec![view_tile("inbox", "s")])
            .unwrap();
        assert!(
            file_text(&scratch).starts_with(&before),
            "{}",
            file_text(&scratch)
        );
    }

    /// An edit the splicer gets wrong is refused: here a multi-line flow list,
    /// whose key line is all there is to replace.
    #[test]
    fn an_edit_that_would_break_the_file_is_refused_and_changes_nothing() {
        let yaml = format!("{HEAD}  agents: [\n    {{ name: one, harness: pi }},\n    {{ name: two, harness: pi }}\n    ]\n");
        let scratch = Scratch::new("edit-refused", &yaml);
        let engine = engine(&scratch);

        let e = engine
            .configure_agent("demo", agent("new-one"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("nothing was written"), "{e}");
        let e = engine
            .delete_agent_declaration("demo", "one")
            .unwrap_err()
            .to_string();
        assert!(e.contains("nothing was written"), "{e}");

        assert_eq!(file_text(&scratch), yaml);
        let live = engine
            .factory_snapshot()
            .scope("demo")
            .unwrap()
            .declared_agents();
        assert!(live.is_empty(), "the live snapshot is untouched: {live:?}");
    }

    /// Text that parses but says something else is refused too.
    #[test]
    fn an_edit_that_would_change_something_else_is_refused() {
        let expected: Value = serde_yaml_ng::from_str("scope: { name: demo }").unwrap();
        let e = verified(
            "scope: { name: other }\n".into(),
            &expected,
            Path::new("x"),
            || "differs".into(),
        );
        assert!(e.unwrap_err().to_string().contains("differs"));
    }

    #[test]
    fn deleting_an_agent_removes_only_that_list_item_and_updates_the_snapshot() {
        let scratch = Scratch::new(
            "delete-list",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - name: first\n      harness: codex\n    - name: second\n      harness: pi\n  # keep this scope note\n  task_store: sqlite\n",
        );
        let engine = engine(&scratch);

        let (scope, removed) = engine.delete_agent_declaration("demo", "first").unwrap();

        assert_eq!(scope, "demo");
        assert_eq!(removed.name(), "first");
        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(!text.contains("name: first"));
        assert!(text.contains("name: second"));
        assert!(text.contains("# keep this scope note"));
        assert!(text.contains("task_store: sqlite"));
        assert!(engine.resolve_agent("demo", "first").is_err());
        assert_eq!(engine.resolve_agent("demo", "second").unwrap().1, "pi");
    }

    #[test]
    fn deleting_the_only_list_agent_leaves_valid_yaml() {
        let scratch = Scratch::new(
            "delete-only",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - name: only\n      harness: pi\n  runtime: herdr\n",
        );
        let engine = engine(&scratch);

        engine.delete_agent_declaration("demo", "only").unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        let parsed: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
        assert!(parsed.scope.agents.is_empty());
        assert!(text.contains("runtime: herdr"));
    }

    #[test]
    fn deleting_a_singular_declaration_keeps_the_rest_of_the_scope() {
        let scratch = Scratch::new(
            "delete-singular",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agent:\n    name: lead\n    harness: pi\n    lifetime: permanent\n  runtime: herdr\n",
        );
        let engine = engine(&scratch);

        engine.delete_agent_declaration("demo", "lead").unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        let parsed: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
        assert!(parsed.scope.agent.is_none());
        assert!(text.contains("runtime: herdr"));
    }

    fn file_text(scratch: &Scratch) -> String {
        fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap()
    }

    /// `#329`: a scale changes the one `instances:` line, or adds it, and
    /// leaves every other byte a person wrote where it was.
    #[test]
    fn scaling_writes_one_line_and_leaves_comments_and_siblings_alone() {
        let before = "version: 1\n# owned by a person\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    # the one we talk to\n    - name: claude\n      harness: claude-code\n      lifetime: permanent   # keep it up\n      max_sessions: 5\n\n    - name: other\n      harness: pi\n      lifetime: temporary\n  runtime: herdr\n";
        let scratch = Scratch::new("scale-list", before);
        let engine = engine(&scratch);

        assert_eq!(engine.set_agent_instances("demo", "claude", Some(3), None).unwrap(), ("demo".into(), 1, 3));
        assert_eq!(file_text(&scratch), before.replace("      max_sessions: 5\n\n", "      max_sessions: 5\n      instances: 3\n\n"));
        assert_eq!(engine.factory_snapshot().scope("demo").unwrap().declared_agents()[0].instances, Some(3), "live");

        // The line that is there now is changed in place, comment and all.
        let with_comment = file_text(&scratch).replace("      instances: 3\n", "      instances: 3  # three of them\n");
        fs::write(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE), &with_comment).unwrap();
        assert_eq!(engine.set_agent_instances("demo", "claude", None, Some(-1)).unwrap(), ("demo".into(), 3, 2));
        assert_eq!(file_text(&scratch), with_comment.replace("instances: 3  # three of them", "instances: 2 # three of them"));

        // The last item of the list, which runs into the next scope key.
        engine.set_agent_instances("demo", "other", Some(2), None).unwrap();
        assert!(file_text(&scratch).ends_with("      lifetime: temporary\n      instances: 2\n  runtime: herdr\n"), "{}", file_text(&scratch));
    }

    #[test]
    fn scaling_reaches_every_spelling_of_a_declaration() {
        for (tag, yaml) in [
            ("singular", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agent:\n    name: claude\n    harness: claude-code\n    lifetime: permanent\n  runtime: herdr\n"),
            ("first-key", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n  - instances: 1\n    name: claude\n    harness: claude-code\n    lifetime: permanent\n"),
            ("flow-item", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - { name: claude, harness: claude-code, lifetime: permanent }\n    - name: other\n      harness: pi\n"),
            ("inline-list", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents: [{ name: claude, harness: claude-code, lifetime: permanent }]\n  runtime: herdr\n"),
            ("flow-scope", "version: 1\nscope: { id: scope-id, name: demo, agents: [{ name: claude, harness: claude-code, lifetime: permanent }] }\n"),
        ] {
            let scratch = Scratch::new(&format!("scale-{tag}"), yaml);
            let engine = engine(&scratch);
            engine.set_agent_instances("demo", "claude", Some(2), None).unwrap_or_else(|e| panic!("{tag}: {e}"));
            let text = file_text(&scratch);
            let parsed: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
            let declared = parsed.scope.declared_agents();
            let claude = declared.iter().find(|a| a.name() == "claude").unwrap();
            assert_eq!(claude.instances, Some(2), "{tag}: {text}");
            assert_eq!(claude.lifetime, Lifetime::Permanent, "{tag}");
            if tag == "flow-item" {
                assert!(text.ends_with("    - name: other\n      harness: pi\n"), "the sibling is untouched: {text}");
            }
            if tag == "singular" {
                assert!(text.contains("    lifetime: permanent\n    instances: 2\n  runtime: herdr\n"), "{text}");
            }
        }
    }

    #[test]
    fn a_refused_scale_leaves_the_file_byte_for_byte_unchanged() {
        let yaml = "version: 1\nscope:\n  id: scope-id\n  name: demo\n  max_sessions: 2\n  agents:\n    - name: claude\n      harness: claude-code\n      lifetime: permanent\n    - name: reviewer\n      harness: pi\n";
        let scratch = Scratch::new("scale-refused", yaml);
        let engine = engine(&scratch);
        for (name, to, by, words) in [
            ("claude", Some(3), None, "the scope's max_sessions is 2"),
            ("claude", Some(0), None, "keep nothing up"),
            ("claude", None, None, "say how many"),
            ("reviewer", Some(2), None, "task agent"),
            ("foreman", Some(2), None, "no local agent declaration"),
        ] {
            let e = engine.set_agent_instances("demo", name, to, by).unwrap_err().to_string();
            assert!(e.contains(words), "{name}: {e}");
        }
        assert_eq!(file_text(&scratch), yaml);
    }

    #[test]
    fn a_new_session_limit_writes_one_line_and_is_live_in_every_spelling() {
        let before = "version: 1\n# owned by a person\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    # the one we talk to\n    - name: claude\n      harness: claude-code\n      lifetime: permanent\n      max_sessions: 2   # one for runs\n      instances: 2\n\n    - name: other\n      harness: pi\n  runtime: herdr\n";
        let scratch = Scratch::new("limit-list", before);
        let engine = engine(&scratch);
        let live = |index: usize| engine.factory_snapshot().scope("demo").unwrap().declared_agents()[index].max_sessions;

        assert_eq!(engine.set_agent_max_sessions("demo", "claude", 3).unwrap(), ("demo".into(), Some(2)));
        let after = before.replace("max_sessions: 2   # one for runs", "max_sessions: 3 # one for runs");
        assert_eq!(file_text(&scratch), after);
        assert_eq!(live(0), Some(3), "live");
        // A task agent has a limit too, and gains the line when it had none.
        assert_eq!(engine.set_agent_max_sessions("demo", "other", 1).unwrap(), ("demo".into(), None));
        let after = after.replace("      harness: pi\n", "      harness: pi\n      max_sessions: 1\n");
        assert_eq!(file_text(&scratch), after);
        assert_eq!(live(1), Some(1));

        // What a load refuses is refused before anything is written, and the
        // same limit again writes nothing.
        for (name, max, words) in [
            ("claude", 1, "instances: 2 but max_sessions: 1"),
            ("other", 0, "would never run anything"),
            ("foreman", 2, "no local agent declaration"),
        ] {
            let e = engine.set_agent_max_sessions("demo", name, max).unwrap_err().to_string();
            assert!(e.contains(words), "{name}: {e}");
        }
        assert_eq!(engine.set_agent_max_sessions("demo", "claude", 3).unwrap(), ("demo".into(), Some(3)));
        assert_eq!(file_text(&scratch), after);
        assert_eq!((live(0), live(1)), (Some(3), Some(1)));

        let singular = Scratch::new("limit-singular", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agent:\n    harness: codex\n  runtime: herdr\n");
        let engine = self::engine(&singular);
        engine.set_agent_max_sessions("demo", "codex", 2).unwrap();
        assert!(file_text(&singular).contains("  agent:\n    harness: codex\n    max_sessions: 2\n  runtime: herdr\n"), "{}", file_text(&singular));
        assert_eq!(engine.factory_snapshot().scope("demo").unwrap().declared_agents()[0].max_sessions, Some(2));
    }

    #[test]
    fn a_new_declaration_is_checked_for_instances_and_a_hash_in_its_name() {
        let scratch = Scratch::new("configure-instances", "version: 1\nscope:\n  id: scope-id\n  name: demo\n");
        let engine = engine(&scratch);
        let mut too_many = agent("claude");
        too_many.max_sessions = Some(1);
        too_many.instances = Some(2);
        let e = engine.configure_agent("demo", too_many).unwrap_err().to_string();
        assert!(e.contains("instances: 2 but max_sessions: 1"), "{e}");
        let e = engine.configure_agent("demo", agent("claude#2")).unwrap_err().to_string();
        assert!(e.contains('#'), "{e}");
        assert_eq!(file_text(&scratch), "version: 1\nscope:\n  id: scope-id\n  name: demo\n");
        let mut two = agent("claude");
        two.instances = Some(2);
        engine.configure_agent("demo", two).unwrap();
        assert!(file_text(&scratch).contains("instances: 2"), "{}", file_text(&scratch));
    }

    /// `#351`: a rename changes the one `name:` line, comment and all, and
    /// the running daemon resolves the new name at once.
    #[test]
    fn renaming_writes_one_line_and_leaves_comments_and_siblings_alone() {
        let before = "version: 1\n# owned by a person\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    # the one we talk to\n    - name: claude   # renamed often\n      harness: claude-code\n      lifetime: permanent\n\n    - name: other\n      harness: pi\n  runtime: herdr\n";
        let scratch = Scratch::new("rename-list", before);
        let engine = engine(&scratch);

        let renamed = engine.rename_agent_declaration("demo", "claude", "  Lead Reviewer ", true).unwrap();
        assert!(renamed.changed);
        assert_eq!((renamed.scope.as_str(), renamed.from.as_str(), renamed.to.as_str()), ("demo", "claude", "Lead Reviewer"));
        assert_eq!(renamed.default_harness, None);
        assert_eq!(
            file_text(&scratch),
            before.replace("    - name: claude   # renamed often\n", "    - name: Lead Reviewer # renamed often\n")
        );
        assert_eq!(engine.resolve_agent("demo", "Lead Reviewer").unwrap().1, "claude-code", "live without a restart");
        assert!(engine.resolve_agent("demo", "claude").is_err(), "the old name resolves to nothing now");

        // A name YAML would read as something else is quoted.
        engine.rename_agent_declaration("demo", "other", "true", true).unwrap();
        assert!(file_text(&scratch).contains("    - name: 'true'\n      harness: pi\n"), "{}", file_text(&scratch));
        assert_eq!(engine.resolve_agent("demo", "true").unwrap().1, "pi");
    }

    /// A declaration named after its harness gains `name:` as its first key,
    /// the way a person would write it; nothing else moves.
    #[test]
    fn renaming_a_nameless_declaration_gives_it_a_name() {
        let before = "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - harness: codex   # the reviewer\n      lifetime: permanent\n    -\n      # no name either\n      harness: pi\n  runtime: herdr\n";
        let scratch = Scratch::new("rename-nameless", before);
        let engine = engine(&scratch);

        engine.rename_agent_declaration("demo", "codex", "reviewer", true).unwrap();
        engine.rename_agent_declaration("demo", "pi", "scratch", true).unwrap();
        assert_eq!(
            file_text(&scratch),
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - name: reviewer\n      harness: codex   # the reviewer\n      lifetime: permanent\n    -\n      # no name either\n      name: scratch\n      harness: pi\n  runtime: herdr\n"
        );
        let names: Vec<String> = engine.factory_snapshot().scope("demo").unwrap().declared_agents().iter().map(|a| a.name()).collect();
        assert_eq!(names, ["reviewer", "scratch"]);
    }

    #[test]
    fn renaming_reaches_every_spelling_of_a_declaration() {
        for (tag, yaml, from) in [
            ("singular", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agent:\n    harness: claude-code\n    lifetime: permanent\n  runtime: herdr\n", "claude-code"),
            ("first-key", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n  - name: claude\n    harness: claude-code\n", "claude"),
            ("flow-item", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - { harness: claude-code, lifetime: permanent }\n    - name: other\n      harness: pi\n", "claude-code"),
            ("inline-list", "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents: [{ name: claude, harness: claude-code }]\n  runtime: herdr\n", "claude"),
            ("flow-scope", "version: 1\nscope: { id: scope-id, name: demo, agents: [{ name: claude, harness: claude-code }] }\n", "claude"),
        ] {
            let scratch = Scratch::new(&format!("rename-{tag}"), yaml);
            let engine = engine(&scratch);
            let renamed = engine.rename_agent_declaration("demo", from, "lead", true).unwrap_or_else(|e| panic!("{tag}: {e}"));
            let text = file_text(&scratch);
            let parsed: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
            let declared = parsed.scope.declared_agents();
            let lead = declared.iter().find(|a| a.name() == "lead").unwrap_or_else(|| panic!("{tag}: {text}"));
            assert_eq!(lead.harness, "claude-code", "{tag}");
            assert_eq!(declared.len(), if tag == "flow-item" { 2 } else { 1 }, "{tag}: {text}");
            if tag == "singular" {
                assert!(text.contains("  agent:\n    name: lead\n    harness: claude-code\n"), "{text}");
                // The scope's own `agent:` resolves its tasks by harness: the
                // answer says that this one no longer catches them.
                assert_eq!(renamed.default_harness.as_deref(), Some("claude-code"));
            } else {
                assert_eq!(renamed.default_harness, None, "{tag}");
            }
            if tag == "flow-item" {
                assert!(text.ends_with("    - name: other\n      harness: pi\n"), "the sibling is untouched: {text}");
            }
        }
    }

    /// The checks `configure_agent` makes of a new name, made before anything
    /// is written: nothing is, for any of them.
    #[test]
    fn a_refused_rename_leaves_the_file_byte_for_byte_unchanged() {
        let yaml = "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agent: claude-code\n  agents:\n    - name: claude\n      harness: claude-code\n      lifetime: permanent\n    - harness: pi\n";
        let scratch = Scratch::new("rename-refused", yaml);
        let engine = engine(&scratch);
        engine.shared.factory.write().unwrap().config.daemon.foreman.enabled = true;
        for (from, to, words) in [
            ("claude", "   ", "needs a name"),
            ("claude", "a/b", "cannot contain"),
            ("claude", "claude#2", "cannot contain"),
            ("claude", "two\nlines", "cannot contain"),
            ("claude", "tab\there", "cannot contain"),
            ("claude", "pi", "already declares an agent named \"pi\""),
            ("pi", " claude ", "already declares an agent named \"claude\""),
            ("claude", "foreman", "already declares an agent named \"foreman\""),
            ("pi", "claude-code", "default agent"),
            ("foreman", "boss", "no local agent declaration named \"foreman\""),
            ("claude-code", "main", "no local agent declaration"),
            ("nobody", "x", "no local agent declaration"),
        ] {
            let e = engine.rename_agent_declaration("demo", from, to, true).unwrap_err().to_string();
            assert!(e.contains(words), "{from} -> {to:?}: {e}");
        }
        assert_eq!(file_text(&scratch), yaml);
    }

    /// The default agent a task naming no agent goes to is an agent of the
    /// scope even when nothing declares it: inherited from the instance, or
    /// the harness of the scope's own `agent:`. A declaration on another
    /// harness may not take its name; one on that harness may take it back.
    #[test]
    fn a_rename_never_takes_the_default_from_tasks_that_name_no_agent() {
        let inherits = "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - name: lead\n      harness: pi\n";
        let scratch = Scratch::new("rename-inherited-default", inherits);
        let inheriting = engine(&scratch);
        let e = inheriting.rename_agent_declaration("demo", "lead", "claude-code", true).unwrap_err().to_string();
        assert!(e.contains("default agent"), "{e}");
        assert_eq!(file_text(&scratch), inherits);

        let own = "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agent:\n    name: scratch\n    harness: pi\n  agents:\n    - name: helper\n      harness: shell\n";
        let scratch = Scratch::new("rename-own-default", own);
        let owning = engine(&scratch);
        let e = owning.rename_agent_declaration("demo", "helper", "pi", true).unwrap_err().to_string();
        assert!(e.contains("default agent"), "{e}");
        assert_eq!(file_text(&scratch), own);
        owning.rename_agent_declaration("demo", "scratch", "pi", true).unwrap();
        assert_eq!(file_text(&scratch), own.replace("name: scratch", "name: pi"));

        let nameless = "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - harness: claude-code\n";
        let scratch = Scratch::new("rename-default-back", nameless);
        let listed = engine(&scratch);
        listed.rename_agent_declaration("demo", "claude-code", "lead", true).unwrap();
        listed.rename_agent_declaration("demo", "lead", "claude-code", true).unwrap();
        assert_eq!(file_text(&scratch), nameless.replace("    - harness", "    - name: claude-code\n      harness"));
    }

    #[test]
    fn an_unchanged_name_or_a_check_alone_writes_nothing() {
        let yaml = "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - name: claude\n      harness: claude-code\n";
        let scratch = Scratch::new("rename-unchanged", yaml);
        let engine = engine(&scratch);
        let path = scratch.0.join(FACTORY_DIR).join(CONFIG_FILE);
        let modified = fs::metadata(&path).unwrap().modified().unwrap();

        let same = engine.rename_agent_declaration("demo", "claude", " claude ", true).unwrap();
        assert!(!same.changed);
        let checked = engine.rename_agent_declaration("demo", "claude", "lead", false).unwrap();
        assert!(checked.changed, "the check says it would change");
        assert_eq!(file_text(&scratch), yaml);
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        assert!(engine.resolve_agent("demo", "lead").is_err(), "a check makes nothing live");
    }

    #[test]
    fn deletion_handles_inline_agent_lists_without_rewriting_siblings() {
        let scratch = Scratch::new(
            "delete-inline",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents: [{ name: first, harness: codex }, { name: second, harness: pi }]\nruntime: { provider: local }\n",
        );
        let engine = engine(&scratch);

        engine.delete_agent_declaration("demo", "first").unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        let parsed: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
        assert_eq!(parsed.scope.agents.len(), 1);
        assert_eq!(parsed.scope.agents[0].name(), "second");
        assert!(text.contains("runtime: { provider: local }"));
    }

    #[test]
    fn deletion_handles_a_flow_style_scope() {
        let scratch = Scratch::new(
            "delete-flow",
            "version: 1\nscope: { id: scope-id, name: demo, agents: [{ name: reviewer, harness: pi }] }\nruntime: { provider: local }\n",
        );
        let engine = engine(&scratch);

        engine.delete_agent_declaration("demo", "reviewer").unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        let parsed: ScopeFile = serde_yaml_ng::from_str(&text).unwrap();
        assert!(parsed.scope.agents.is_empty());
        assert!(text.contains("runtime: { provider: local }"));
    }

    #[test]
    fn a_flow_style_scope_expands_without_rewriting_sibling_blocks() {
        let scratch = Scratch::new(
            "flow",
            "version: 1\n# scope identity\nscope: { id: scope-id, name: demo }\n# runtime belongs to another manager\nruntime: { provider: local }\n",
        );
        let engine = engine(&scratch);

        engine.configure_agent("demo", agent("reviewer")).unwrap();

        let text = fs::read_to_string(scratch.0.join(FACTORY_DIR).join(CONFIG_FILE)).unwrap();
        assert!(text.contains("# scope identity"));
        assert!(text.contains("# runtime belongs to another manager"));
        assert!(text.contains("runtime: { provider: local }"));
        let yaml: Value = serde_yaml_ng::from_str(&text).unwrap();
        assert_eq!(
            yaml["scope"]["agents"][0]["name"].as_str(),
            Some("reviewer")
        );
    }

    #[tokio::test]
    async fn the_request_returns_ok_and_announces_the_new_declaration() {
        use factory_core::event::Event;
        use factory_core::protocol::{Payload, Request, Response};

        let scratch = Scratch::new(
            "request",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n",
        );
        let engine = engine(&scratch);
        let mut events = engine.shared.bus.subscribe();

        let response = engine
            .handle_request(Request::AgentConfigure {
                scope: "demo".into(),
                agent: agent("reviewer"),
            })
            .await;

        assert!(matches!(response, Response::Ok { data: Payload::Ok }));
        assert!(matches!(
            events.recv().await.unwrap(),
            Event::AgentConfigured { scope, name }
                if scope == "demo" && name == "reviewer"
        ));
    }

    #[tokio::test]
    async fn the_delete_request_removes_and_announces_the_declaration() {
        use factory_core::event::Event;
        use factory_core::protocol::{Payload, Request, Response};

        let scratch = Scratch::new(
            "delete-request",
            "version: 1\nscope:\n  id: scope-id\n  name: demo\n  agents:\n    - name: reviewer\n      harness: pi\n",
        );
        let engine = engine(&scratch);
        let mut events = engine.shared.bus.subscribe();

        let response = engine
            .handle_request(Request::AgentDelete {
                scope: "demo".into(),
                name: "reviewer".into(),
            })
            .await;

        assert!(matches!(
            response,
            Response::Ok {
                data: Payload::Deleted { deleted: true }
            }
        ));
        assert!(matches!(
            events.recv().await.unwrap(),
            Event::AgentDeleted { scope, name }
                if scope == "demo" && name == "reviewer"
        ));
    }

    // -- roles ----------------------------------------------------------------

    /// A real instance on disk -- the root's config and each nested scope's,
    /// at their paths -- loaded the way the daemon loads one, through
    /// discovery, so the scope list and its paths are the real ones.
    struct Instance(PathBuf);

    impl Instance {
        fn new(tag: &str, root: &str, scopes: &[(&str, &str)]) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "factory-roles-{tag}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            fs::create_dir_all(dir.join(FACTORY_DIR)).unwrap();
            fs::write(dir.join(FACTORY_DIR).join(CONFIG_FILE), root).unwrap();
            for (rel, yaml) in scopes {
                let at = dir.join(rel).join(FACTORY_DIR);
                fs::create_dir_all(&at).unwrap();
                fs::write(at.join(CONFIG_FILE), yaml).unwrap();
            }
            Self(dir)
        }

        fn engine(&self) -> Arc<Engine> {
            let mut factory = Factory::load(&self.0).unwrap();
            crate::discovery::apply(&mut factory).unwrap();
            factory.config.validate().unwrap();
            Arc::new(Engine::new(
                factory,
                Registry::with_builtins(),
                Arc::new(SqliteStore::in_memory().unwrap()),
                PathBuf::from("factory"),
                vec![],
            ))
        }

        fn file(&self, rel: &str) -> PathBuf {
            self.0.join(rel).join(FACTORY_DIR).join(CONFIG_FILE)
        }

        fn text(&self, rel: &str) -> String {
            fs::read_to_string(self.file(rel)).unwrap()
        }

        fn yaml(&self, rel: &str) -> Value {
            serde_yaml_ng::from_str(&self.text(rel)).unwrap()
        }
    }

    impl Drop for Instance {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const ROOT: &str = "version: 1\ninstance: { id: i, name: test }\n";

    fn spec(describe: &str, grants: &[&str], reach: &str) -> RoleSpec {
        serde_yaml_ng::from_str(&format!(
            "describe: {describe}\ngrants: [{}]\nreach: {reach}\n",
            grants.join(", ")
        ))
        .unwrap()
    }

    fn grants(yaml: &Value, rel_role: &str) -> Vec<String> {
        yaml["scope"]["roles"][rel_role]["grants"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|g| g.as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn defining_a_role_writes_scope_roles_and_leaves_every_other_line_alone() {
        let instance = Instance::new(
            "define",
            ROOT,
            &[(
                "projects",
                "# owner note\nversion: 1\nscope:\n  id: p\n  name: projects\n  # the runtime stays put\n  runtime: herdr\n# runtime belongs to another manager\nruntime:\n  provider: local\n",
            )],
        );
        let engine = instance.engine();

        engine
            .define_role("projects", "reviewer", spec("works its own tasks", &["task.edit", "task.report"], "own"), false)
            .await
            .unwrap();

        let text = instance.text("projects");
        for kept in ["# owner note", "# the runtime stays put", "runtime: herdr", "# runtime belongs to another manager"] {
            assert!(text.contains(kept), "{kept:?} is gone from:\n{text}");
        }
        assert!(
            text.find("roles:").unwrap() < text.find("# runtime belongs to another manager").unwrap(),
            "the block lands inside the scope, not after a comment meant for what follows:\n{text}"
        );
        let yaml = instance.yaml("projects");
        assert_eq!(grants(&yaml, "reviewer"), ["task.edit", "task.report"]);
        assert_eq!(yaml["scope"]["roles"]["reviewer"]["reach"].as_str(), Some("own"));
        assert_eq!(yaml["runtime"]["provider"].as_str(), Some("local"));
        assert!(
            engine.roles_for("projects").contains(&Role::new("reviewer")),
            "the running daemon has it from the next request"
        );
    }

    #[tokio::test]
    async fn editing_replaces_the_whole_definition_and_leaves_its_neighbours() {
        let instance = Instance::new(
            "edit",
            ROOT,
            &[(
                "projects",
                "version: 1\nscope:\n  id: p\n  name: projects\n  roles:\n    reviewer:\n      describe: works its own tasks\n      grants: [task.edit, task.report]\n      reach: own\n    # the lead runs the board\n    lead:\n      grants: [task.run]\n      reach: scope\n  task_store: sqlite\n",
            )],
        );
        let engine = instance.engine();

        let exists = engine
            .define_role("projects", "reviewer", spec("x", &["task.create"], "own"), false)
            .await
            .unwrap_err()
            .to_string();
        assert!(exists.contains("already defines"), "{exists}");
        let missing = engine
            .define_role("projects", "ghost", spec("x", &["task.create"], "own"), true)
            .await
            .unwrap_err()
            .to_string();
        assert!(missing.contains("defines no role"), "{missing}");

        engine
            .define_role("projects", "reviewer", spec("reviews, and opens follow-ups", &["task.create"], "scope"), true)
            .await
            .unwrap();

        let text = instance.text("projects");
        assert!(text.contains("# the lead runs the board"), "{text}");
        assert!(text.contains("task_store: sqlite"), "{text}");
        let yaml = instance.yaml("projects");
        assert_eq!(grants(&yaml, "reviewer"), ["task.create"], "replaced, never merged");
        assert_eq!(yaml["scope"]["roles"]["reviewer"]["reach"].as_str(), Some("scope"));
        assert_eq!(grants(&yaml, "lead"), ["task.run"]);
    }

    #[tokio::test]
    async fn defining_a_subtree_role_writes_the_reach_as_it_reads() {
        // `#376`: the Roles view and `/api/roles` define through here.
        let instance = Instance::new("subtree", ROOT, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();
        engine
            .define_role("projects", "supervisor", spec("runs the project scopes under it", &["task.run"], "subtree"), false)
            .await
            .unwrap();
        let yaml = instance.yaml("projects");
        assert_eq!(yaml["scope"]["roles"]["supervisor"]["reach"].as_str(), Some("subtree"));
        let roles = engine.roles_for("projects");
        assert_eq!(roles.get(&Role::new("supervisor")).unwrap().reach, factory_core::role::Reach::Subtree);
    }

    #[tokio::test]
    async fn deleting_removes_one_entry_and_the_last_one_takes_the_block() {
        let instance = Instance::new(
            "delete",
            ROOT,
            &[(
                "projects",
                "version: 1\nscope:\n  id: p\n  name: projects\n  roles:\n    reviewer:\n      grants: [task.report]\n    lead:\n      grants: [task.run]\n  runtime: herdr\n",
            )],
        );
        let engine = instance.engine();

        engine.delete_role("projects", "reviewer").await.unwrap();
        let yaml = instance.yaml("projects");
        assert!(yaml["scope"]["roles"].get("reviewer").is_none());
        assert_eq!(grants(&yaml, "lead"), ["task.run"]);

        engine.delete_role("projects", "lead").await.unwrap();
        let text = instance.text("projects");
        assert!(!text.contains("roles"), "no empty block is left behind:\n{text}");
        assert!(text.contains("runtime: herdr"), "{text}");
        assert!(!engine.roles_for("projects").contains(&Role::new("lead")));
    }

    #[tokio::test]
    async fn a_role_still_in_use_is_not_deleted_and_every_holder_is_named() {
        let parent = "version: 1\nscope:\n  id: p\n  name: projects\n  roles:\n    reviewer:\n      grants: [task.report]\n";
        let instance = Instance::new(
            "in-use",
            ROOT,
            &[
                ("projects", parent),
                (
                    "projects/demo",
                    "version: 1\nscope:\n  id: d\n  name: demo\n  agents:\n    - name: critic\n      harness: pi\n      role: reviewer\n",
                ),
            ],
        );
        let engine = instance.engine();
        let watcher = factory_core::agent::AgentSession::new(
            "demo", "watcher", "pi", "herdr", Lifetime::Permanent, Role::worker(),
        );
        engine.l4.store.put_agent(&watcher).await.unwrap();
        engine.l3_service().set_agent_role("demo/watcher", Some(Role::new("reviewer"))).await.unwrap();

        let error = engine.delete_role("projects", "reviewer").await.unwrap_err().to_string();
        assert!(error.contains("critic in demo"), "{error}");
        assert!(error.contains("watcher"), "a given role counts too: {error}");
        assert_eq!(instance.text("projects"), parent, "nothing was written");
    }

    #[tokio::test]
    async fn a_parent_definition_nobody_resolves_to_can_go_while_an_override_below_is_held() {
        let instance = Instance::new(
            "override",
            ROOT,
            &[
                ("projects", "version: 1\nscope:\n  id: p\n  name: projects\n  roles:\n    reviewer:\n      grants: [task.report]\n"),
                (
                    "projects/demo",
                    "version: 1\nscope:\n  id: d\n  name: demo\n  roles:\n    reviewer:\n      grants: [task.create]\n  agents:\n    - name: critic\n      harness: pi\n      role: reviewer\n",
                ),
            ],
        );
        let engine = instance.engine();

        let held = engine.delete_role("demo", "reviewer").await.unwrap_err().to_string();
        assert!(held.contains("critic in demo"), "critic resolves to demo's own: {held}");

        engine.delete_role("projects", "reviewer").await.unwrap();
        let roles = engine.roles_for("demo");
        let entry = roles.entry(&Role::new("reviewer")).unwrap();
        assert_eq!(entry.origin, RoleOrigin::Scope { scope: "demo".into() });
        assert_eq!(entry.overrides, None, "nothing above it to replace any more");
    }

    #[tokio::test]
    async fn an_agent_row_left_behind_by_a_gone_scope_does_not_block_role_writes() {
        let instance = Instance::new("stale", ROOT, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();
        let mut stale = factory_core::agent::AgentSession::new(
            "vanished", "ghost", "pi", "herdr", Lifetime::Permanent, Role::worker(),
        );
        stale.assigned_role = Some(Role::new("reviewer"));
        engine.l4.store.put_agent(&stale).await.unwrap();

        engine
            .define_role("projects", "lead", spec("runs the board", &["task.run"], "scope"), false)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn the_three_that_ship_are_refused_at_every_level() {
        let instance = Instance::new("presets", ROOT, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();
        for name in ["worker", "foreman", "triager"] {
            let defined = engine
                .define_role("projects", name, spec("wider", &["task.create"], "scope"), false)
                .await
                .unwrap_err()
                .to_string();
            assert!(defined.contains("built-in"), "{defined}");
            let deleted = engine.delete_role("projects", name).await.unwrap_err().to_string();
            assert!(deleted.contains("built-in"), "{deleted}");
        }
    }

    #[tokio::test]
    async fn a_bad_role_is_refused_with_the_file_untouched() {
        let yaml = "version: 1\nscope:\n  id: p\n  name: projects\n";
        let instance = Instance::new("bad", ROOT, &[("projects", yaml)]);
        let engine = instance.engine();

        let error = engine
            .define_role("projects", "approver", spec("x", &["task.approve"], "own"), false)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("task.approve"), "{error}");
        let error = engine
            .define_role("projects", "has space", spec("x", &["task.report"], "own"), false)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("role name"), "{error}");
        assert_eq!(instance.text("projects"), yaml);
    }

    #[tokio::test]
    async fn the_instance_root_writes_its_top_level_roles() {
        let root = "version: 1\ninstance: { id: i, name: test }\nscope:\n  id: root\n  name: company\n# daemon settings follow\ndaemon:\n  tick_seconds: 5\n";
        let instance = Instance::new("root", root, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();

        engine
            .define_role("company", "runner", spec("starts what is on the board", &["task.run", "task.cancel"], "scope"), false)
            .await
            .unwrap();

        let text = instance.text("");
        assert!(text.contains("# daemon settings follow"), "{text}");
        let yaml = instance.yaml("");
        assert!(yaml["roles"]["runner"].is_mapping(), "{text}");
        assert!(yaml["scope"].get("roles").is_none(), "never scope.roles on the root:\n{text}");
        assert_eq!(yaml["daemon"]["tick_seconds"].as_u64(), Some(5));
        let everywhere = engine.roles_for("projects");
        assert_eq!(everywhere.entry(&Role::new("runner")).unwrap().origin, RoleOrigin::Instance);
    }

    #[tokio::test]
    async fn a_flow_style_scope_is_expanded_to_hold_its_roles() {
        let instance = Instance::new(
            "flow",
            ROOT,
            &[("projects", "version: 1\n# identity\nscope: { id: p, name: projects }\nruntime: { provider: local }\n")],
        );
        let engine = instance.engine();

        engine
            .define_role("projects", "reviewer", spec("works its own tasks", &["task.report"], "own"), false)
            .await
            .unwrap();

        let text = instance.text("projects");
        assert!(text.contains("# identity"), "{text}");
        assert!(text.contains("runtime: { provider: local }"), "{text}");
        assert_eq!(grants(&instance.yaml("projects"), "reviewer"), ["task.report"]);
    }

    #[tokio::test]
    async fn the_role_requests_answer_and_announce_the_change() {
        use factory_core::event::Event;
        use factory_core::protocol::{Payload, Request, Response};

        let instance = Instance::new("request", ROOT, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();
        let mut events = engine.shared.bus.subscribe();

        let response = engine
            .handle_request(Request::RoleDefine {
                scope: "projects".into(),
                name: "reviewer".into(),
                role: spec("works its own tasks", &["task.report"], "own"),
                replace: false,
            })
            .await;
        assert!(matches!(response, Response::Ok { data: Payload::Ok }), "{response:?}");
        assert!(matches!(
            events.recv().await.unwrap(),
            Event::RolesChanged { scope, name } if scope == "projects" && name == "reviewer"
        ));

        let response = engine
            .handle_request(Request::RoleDelete { scope: "projects".into(), name: "reviewer".into() })
            .await;
        assert!(matches!(response, Response::Ok { data: Payload::Deleted { deleted: true } }), "{response:?}");
    }

    // -- dashboard (`#160`) ----------------------------------------------------

    #[test]
    fn setting_the_dashboard_writes_scope_dashboard_and_leaves_every_other_line_alone() {
        let instance = Instance::new(
            "set",
            ROOT,
            &[(
                "projects",
                "# owner note\nversion: 1\nscope:\n  id: p\n  name: projects\n  # the runtime stays put\n  runtime: herdr\n# runtime belongs to another manager\nruntime:\n  provider: local\n",
            )],
        );
        let engine = instance.engine();

        engine
            .set_dashboard("projects", vec![tile_yaml("throughput_week", "s")])
            .unwrap();

        let text = instance.text("projects");
        for kept in ["# owner note", "# the runtime stays put", "runtime: herdr", "# runtime belongs to another manager"] {
            assert!(text.contains(kept), "{kept:?} is gone from:\n{text}");
        }
        assert!(
            text.find("dashboard:").unwrap() < text.find("# runtime belongs to another manager").unwrap(),
            "the block lands inside the scope, not after a comment meant for what follows:\n{text}"
        );
        let yaml = instance.yaml("projects");
        assert_eq!(yaml["scope"]["dashboard"]["tiles"][0]["metric"].as_str(), Some("throughput_week"));
        assert_eq!(yaml["runtime"]["provider"].as_str(), Some("local"));
        let (resolved, source) = engine.dashboard_for(Some("projects")).unwrap();
        assert_eq!(source, Some("projects".to_string()), "the running daemon has it from the next request");
        assert_eq!(resolved.unwrap().tiles[0].metric.as_ref().unwrap().as_str(), "throughput_week");
    }

    /// A tile shaped like the metric-tile fixtures in `dashboard.rs`'s own
    /// tests, spelled once here so every write test can just name a metric.
    fn tile_yaml(metric: &str, size: &str) -> factory_core::dashboard::Tile {
        serde_yaml_ng::from_str(&format!("metric: {metric}\nsize: {size}\n")).unwrap()
    }

    fn view_tile(view: &str, size: &str) -> factory_core::dashboard::Tile {
        serde_yaml_ng::from_str(&format!("view: {view}\nsize: {size}\n")).unwrap()
    }

    #[test]
    fn setting_replaces_the_whole_block_and_leaves_its_neighbours() {
        let instance = Instance::new(
            "replace",
            ROOT,
            &[(
                "projects",
                "version: 1\nscope:\n  id: p\n  name: projects\n  dashboard:\n    tiles:\n      - { metric: throughput_week, size: s }\n  # the store stays below the layout\n  task_store: sqlite\n",
            )],
        );
        let engine = instance.engine();

        engine.set_dashboard("projects", vec![view_tile("kpis", "m")]).unwrap();

        let text = instance.text("projects");
        assert!(text.contains("# the store stays below the layout"), "{text}");
        assert!(text.contains("task_store: sqlite"), "{text}");
        let yaml = instance.yaml("projects");
        assert!(yaml["scope"]["dashboard"]["tiles"][0].get("metric").is_none(), "replaced, never merged");
        assert_eq!(yaml["scope"]["dashboard"]["tiles"][0]["view"].as_str(), Some("kpis"));
        assert_eq!(yaml["scope"]["dashboard"]["tiles"].as_sequence().unwrap().len(), 1);
    }

    #[test]
    fn resetting_removes_the_whole_block_and_leaves_its_neighbours() {
        let instance = Instance::new(
            "reset",
            ROOT,
            &[(
                "projects",
                "version: 1\nscope:\n  id: p\n  name: projects\n  dashboard:\n    tiles:\n      - { metric: throughput_week, size: s }\n  runtime: herdr\n",
            )],
        );
        let engine = instance.engine();

        engine.reset_dashboard("projects").unwrap();

        let text = instance.text("projects");
        assert!(!text.contains("dashboard"), "no empty block is left behind:\n{text}");
        assert!(text.contains("runtime: herdr"), "{text}");
        let (resolved, source) = engine.dashboard_for(Some("projects")).unwrap();
        assert!(resolved.is_none(), "nothing anywhere in the chain names one any more");
        assert_eq!(source, None);
    }

    #[test]
    fn resetting_with_no_block_of_its_own_is_refused_and_names_where_it_currently_resolves_from() {
        let instance = Instance::new(
            "reset-refused",
            "version: 1\ninstance: { id: i, name: test }\nscope:\n  id: root\n  name: company\ndashboard:\n  tiles:\n    - { metric: throughput_week, size: s }\n",
            &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")],
        );
        let engine = instance.engine();
        let path = instance.file("projects");
        let before = fs::read(&path).unwrap();

        let error = engine.reset_dashboard("projects").unwrap_err().to_string();
        assert!(error.contains("defines no dashboard of its own"), "{error}");
        assert!(error.contains("company"), "names where it currently resolves from: {error}");
        assert_eq!(fs::read(path).unwrap(), before, "nothing was written");
    }

    #[test]
    fn an_invalid_tile_is_refused_with_the_file_untouched() {
        let instance = Instance::new("bad", ROOT, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();

        let error = engine
            .set_dashboard("projects", vec![tile_yaml("not_a_metric", "s")])
            .unwrap_err()
            .to_string();
        assert!(error.contains("not_a_metric"), "{error}");
        assert!(error.contains("dashboard.tiles[0].metric"), "names the block and the tile: {error}");

        let error = engine.set_dashboard("projects", vec![]).unwrap_err().to_string();
        assert!(error.contains("at least one tile"), "{error}");

        assert_eq!(
            instance.text("projects"),
            "version: 1\nscope:\n  id: p\n  name: projects\n",
            "nothing was written"
        );
    }

    #[test]
    fn the_instance_root_writes_its_top_level_dashboard() {
        let root = "version: 1\ninstance: { id: i, name: test }\nscope:\n  id: root\n  name: company\n# daemon settings follow\ndaemon:\n  tick_seconds: 5\n";
        let instance = Instance::new("root", root, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();

        engine.set_dashboard("company", vec![tile_yaml("throughput_week", "s")]).unwrap();

        let text = instance.text("");
        assert!(text.contains("# daemon settings follow"), "{text}");
        let yaml = instance.yaml("");
        assert!(yaml["dashboard"]["tiles"][0].is_mapping(), "{text}");
        assert!(yaml["scope"].get("dashboard").is_none(), "never scope.dashboard on the root:\n{text}");
        assert_eq!(yaml["daemon"]["tick_seconds"].as_u64(), Some(5));
        let (resolved, source) = engine.dashboard_for(Some("projects")).unwrap();
        assert_eq!(source, Some("company".to_string()), "the root's own block is the top of every chain");
        assert_eq!(resolved.unwrap().tiles[0].metric.as_ref().unwrap().as_str(), "throughput_week");
    }

    #[test]
    fn a_flow_style_scope_is_expanded_to_hold_its_dashboard() {
        let instance = Instance::new(
            "flow",
            ROOT,
            &[("projects", "version: 1\n# identity\nscope: { id: p, name: projects }\nruntime: { provider: local }\n")],
        );
        let engine = instance.engine();

        engine.set_dashboard("projects", vec![tile_yaml("throughput_week", "s")]).unwrap();

        let text = instance.text("projects");
        assert!(text.contains("# identity"), "{text}");
        assert!(text.contains("runtime: { provider: local }"), "{text}");
        assert_eq!(
            instance.yaml("projects")["scope"]["dashboard"]["tiles"][0]["metric"].as_str(),
            Some("throughput_week")
        );
    }

    #[test]
    fn saving_at_a_nested_scope_updates_only_its_own_subtree_live() {
        let instance = Instance::new(
            "tree",
            "version: 1\ninstance: { id: i, name: test }\nscope:\n  id: root\n  name: company\ndashboard:\n  tiles:\n    - { metric: throughput_week, size: s }\n",
            &[
                ("demo", "version: 1\nscope:\n  id: d\n  name: demo\n"),
                ("demo/child", "version: 1\nscope:\n  id: c\n  name: child\n"),
                ("sibling", "version: 1\nscope:\n  id: s\n  name: sibling\n"),
            ],
        );
        let engine = instance.engine();

        engine.set_dashboard("demo", vec![view_tile("kpis", "m")]).unwrap();

        // The child, below demo on disk, resolves demo's freshly saved
        // layout without a restart.
        let (resolved, source) = engine.dashboard_for(Some("child")).unwrap();
        assert_eq!(source, Some("demo".to_string()));
        assert_eq!(resolved.unwrap().tiles[0].view, Some(factory_core::dashboard::ViewId::Kpis));

        // The sibling, not below demo, still resolves the root's own,
        // untouched by the write.
        let (resolved, source) = engine.dashboard_for(Some("sibling")).unwrap();
        assert_eq!(source, Some("company".to_string()));
        assert_eq!(resolved.unwrap().tiles[0].metric.as_ref().unwrap().as_str(), "throughput_week");

        // The root itself is untouched too.
        let (resolved, source) = engine.dashboard_for(Some("company")).unwrap();
        assert_eq!(source, Some("company".to_string()));
        assert_eq!(resolved.unwrap().tiles[0].metric.as_ref().unwrap().as_str(), "throughput_week");
    }

    #[tokio::test]
    async fn the_dashboard_requests_answer_and_announce_the_change() {
        use factory_core::event::Event;
        use factory_core::protocol::{Payload, Request, Response};

        let instance = Instance::new("request", ROOT, &[("projects", "version: 1\nscope:\n  id: p\n  name: projects\n")]);
        let engine = instance.engine();
        let mut events = engine.shared.bus.subscribe();

        let response = engine
            .handle_request(Request::DashboardSet {
                scope: "projects".into(),
                tiles: vec![tile_yaml("throughput_week", "s")],
            })
            .await;
        match response {
            Response::Ok { data: Payload::Dashboard { tiles, source, .. } } => {
                assert_eq!(source, Some("projects".into()));
                assert_eq!(tiles.unwrap()[0].metric.as_ref().unwrap().as_str(), "throughput_week");
            }
            other => panic!("wrong response: {other:?}"),
        }
        assert!(matches!(
            events.recv().await.unwrap(),
            Event::DashboardChanged { scope } if scope == "projects"
        ));

        let response = engine
            .handle_request(Request::DashboardReset { scope: "projects".into() })
            .await;
        match response {
            Response::Ok { data: Payload::Dashboard { tiles, source, .. } } => {
                assert!(tiles.is_none(), "nothing overrides it any more");
                assert_eq!(source, None);
            }
            other => panic!("wrong response: {other:?}"),
        }
        assert!(matches!(
            events.recv().await.unwrap(),
            Event::DashboardChanged { scope } if scope == "projects"
        ));
    }

    #[test]
    fn an_unknown_scope_is_refused() {
        let instance = Instance::new("unknown", ROOT, &[]);
        let engine = instance.engine();
        assert!(engine.set_dashboard("nope", vec![tile_yaml("throughput_week", "s")]).is_err());
        assert!(engine.reset_dashboard("nope").is_err());
    }

    // -- the root scope's roster ----------------------------------------------

    /// An instance root the way a person keeps one: the scope in the middle,
    /// every block only the root's file reads around it, and comments between.
    const FULL_ROOT: &str = "\
# The company's Factory.
version: 1
instance:
  id: i   # never change this
  name: test

daemon:
  tick_seconds: 5
  orchestrator:
    agent: decider

# What an agent here may be.
roles:
  ops:
    describe: runs the board   # not the owner
    grants: [task.run, task.cancel]
    reach: scope

scope:
  id: root
  name: company
  # The two that are always there.
  agents:
    - name: decider
      harness: pi
      lifetime: temporary   # started by hand
      autostart: false
    # Watches the board.
    - name: watcher
      harness: pi
      role: ops
      lifetime: permanent
      instances: 1   # one is enough
      autostart: false

# The owner's front page.
dashboard:
  tiles:
    - { metric: throughput_week, size: s }

quality: []
policies: {}

infrastructure:
  # Whose account pays.
  providers:
    - name: openrouter
      vendor: openrouter
      kind: api-key

secrets:
  - name: bot-token   # the owner's bot
    kind: token
    source: { from: file, path: ~/secrets/bot-token }

channels:
  - name: owner
    kind: telegram
    token: { secret: bot-token }
    chat: { secret: bot-token }

renewals: []
# the end
";

    const NESTED: &str = "version: 1\nscope:\n  id: p\n  name: projects\n";

    /// The snapshot's instance-wide blocks, which no roster edit may touch.
    fn instance_blocks(engine: &Engine) -> Value {
        let mut config = serde_yaml_ng::to_value(&engine.factory_snapshot().config).unwrap();
        config.as_mapping_mut().unwrap().remove("scope");
        config
    }

    /// Runs one roster edit against `FULL_ROOT` and holds it to exactly
    /// `expected`: the file, the settings the daemon runs on, and the next
    /// start reading the same agents the running daemon now has.
    fn edits_the_root(tag: &str, expected: &str, edit: impl FnOnce(&Engine)) {
        let instance = Instance::new(tag, FULL_ROOT, &[("projects", NESTED)]);
        let engine = instance.engine();
        let before = instance_blocks(&engine);

        edit(&engine);

        assert_eq!(instance.text(""), expected);
        assert_eq!(instance_blocks(&engine), before, "the running daemon keeps its settings");
        assert!(engine.roles_for("projects").contains(&Role::new("ops")));
        let agents = |engine: &Engine| {
            let config = engine.factory_snapshot().config;
            let declared = |scope: &Scope| serde_yaml_ng::to_value(scope.declared_agents()).unwrap();
            let own = declared(config.scope.as_ref().unwrap());
            let listed = declared(config.scopes.iter().find(|s| s.id == "root").unwrap());
            assert_eq!(own, listed, "both copies of the root scope");
            own
        };
        assert_eq!(agents(&instance.engine()), agents(&engine), "a restart changes nothing");
    }

    #[test]
    fn adding_to_the_root_scope_changes_only_the_agent_list() {
        let expected = FULL_ROOT.replace(
            "      instances: 1   # one is enough\n      autostart: false\n",
            "      instances: 1   # one is enough\n      autostart: false\n    - name: second\n      harness: pi\n      \
             lifetime: permanent\n      role: ops\n      provider: openrouter\n",
        );
        edits_the_root("root-add", &expected, |engine| {
            let mut second = agent("second");
            second.lifetime = Lifetime::Permanent;
            second.role = Role::new("ops");
            second.autostart = None;
            second.args = vec![];
            second.provider = Some("openrouter".into());
            engine.configure_agent("company", second).unwrap();
            assert_eq!(engine.resolve_agent("company", "second").unwrap().1, "pi");
        });
    }

    #[test]
    fn renaming_in_the_root_scope_changes_only_the_name() {
        let expected = FULL_ROOT.replace("- name: watcher", "- name: lookout");
        edits_the_root("root-rename", &expected, |engine| {
            assert!(engine.rename_agent_declaration("company", "watcher", "lookout", false).unwrap().changed);
            engine.rename_agent_declaration("company", "watcher", "lookout", true).unwrap();
        });
    }

    #[test]
    fn scaling_in_the_root_scope_changes_only_the_count() {
        let expected = FULL_ROOT.replace("instances: 1   # one is enough", "instances: 3 # one is enough");
        edits_the_root("root-scale", &expected, |engine| {
            assert_eq!(engine.set_agent_instances("company", "watcher", Some(3), None).unwrap().2, 3);
        });
    }

    #[test]
    fn deleting_from_the_root_scope_removes_only_the_declaration() {
        let start = FULL_ROOT.find("    - name: watcher").unwrap();
        let end = FULL_ROOT.find("\n# The owner's front page.").unwrap();
        let expected = format!("{}{}", &FULL_ROOT[..start], &FULL_ROOT[end..]);
        edits_the_root("root-delete", &expected, |engine| {
            engine.delete_agent_declaration("company", "watcher").unwrap();
        });
    }

    /// A nested scope's top-level `roles:` is still refused, by every edit
    /// that reads its file. Its own `instance:` block does not make it a root:
    /// which file is the root's is the daemon's to say.
    #[tokio::test]
    async fn a_nested_scope_with_top_level_roles_is_refused_by_every_edit() {
        let own = "version: 1\nscope:\n  id: p\n  name: projects\n  agents:\n    - name: watcher\n      harness: pi\n      lifetime: temporary\n      autostart: false\n";
        let instance = Instance::new("nested-roles", FULL_ROOT, &[("projects", own)]);
        let engine = instance.engine();
        let written = format!("instance: {{ id: i, name: test }}\nroles:\n  ops: {{ grants: [task.run], reach: scope }}\n{own}");
        fs::write(instance.file("projects"), &written).unwrap();

        let refusals = [
            engine.configure_agent("projects", agent("second")).unwrap_err(),
            engine.rename_agent_declaration("projects", "watcher", "lookout", true).unwrap_err(),
            engine.set_agent_instances("projects", "watcher", Some(2), None).unwrap_err(),
            engine.delete_agent_declaration("projects", "watcher").unwrap_err(),
            engine.define_role("projects", "runner", spec("runs", &["task.run"], "scope"), false).await.unwrap_err(),
            engine.set_dashboard("projects", vec![tile_yaml("throughput_week", "s")]).unwrap_err(),
        ];
        for refusal in refusals {
            let refusal = refusal.to_string();
            assert!(
                refusal.ends_with(
                    "has a top-level `roles:` block, which a scope's own file does not read. Move it under `scope.roles`"
                ),
                "{refusal}"
            );
        }
        assert_eq!(instance.text("projects"), written);
    }

    /// The snapshot holds the root scope twice, and an instance-wide edit is
    /// checked against both: an agent the roster took away must not keep
    /// holding its role in the one nobody updated.
    #[tokio::test]
    async fn a_role_goes_once_the_root_agent_that_held_it_is_deleted() {
        let instance = Instance::new("root-role-freed", FULL_ROOT, &[]);
        let engine = instance.engine();
        let held = engine.delete_role("company", "ops").await.unwrap_err().to_string();
        assert!(held.contains("watcher"), "{held}");

        engine.delete_agent_declaration("company", "watcher").unwrap();
        engine.delete_role("company", "ops").await.unwrap();

        assert!(!instance.text("").contains("ops:"));
        instance.engine();
    }

    /// `daemon.orchestrator` is a root-only setting that names a root agent: a
    /// start refuses a file where it is gone, so no edit may leave one.
    #[test]
    fn the_orchestrators_declaration_cannot_be_taken_from_the_root() {
        let instance = Instance::new("root-orchestrator", FULL_ROOT, &[]);
        let engine = instance.engine();

        for refusal in [
            engine.rename_agent_declaration("company", "decider", "judge", false).unwrap_err(),
            engine.rename_agent_declaration("company", "decider", "judge", true).unwrap_err(),
            engine.delete_agent_declaration("company", "decider").unwrap_err(),
        ] {
            let refusal = refusal.to_string();
            assert!(refusal.contains("\"decider\" is the agent daemon.orchestrator names"), "{refusal}");
        }
        assert_eq!(instance.text(""), FULL_ROOT);

        let off = FULL_ROOT.replace("    agent: decider\n", "    agent: decider\n    enabled: false\n");
        let instance = Instance::new("root-orchestrator-off", &off, &[]);
        instance.engine().delete_agent_declaration("company", "decider").unwrap();
        instance.engine();
    }
}

// ============================================== the secrets catalogue (#244)
//
// The one write into `secrets:`: an entry's `expires`, `renew` and `note`,
// in the instance root's config. Never its `source`, never a value -- there
// is no value anywhere in this file to write. The same sequence as the
// dashboard's: take the edit lock, read the file, check the instance as it
// would be, splice only those keys of that one entry, parse the result back
// and refuse unless exactly that changed, write atomically, then update the
// live snapshot.

/// The keys a metadata write owns, in the order they are written.
const SECRET_METADATA_KEYS: [&str; 3] = ["expires", "renew", "note"];

/// `metadata` as the three `(key, value)` pairs it writes; `None` removes.
fn secret_metadata_values(metadata: &factory_core::secrets::SecretMetadata) -> [(&'static str, Option<String>); 3] {
    [
        ("expires", metadata.expires.map(|e| e.to_string())),
        ("renew", metadata.renew.clone()),
        ("note", metadata.note.clone()),
    ]
}

/// One plain YAML scalar for `value`, quoted only when YAML would otherwise
/// read it as something else. A date and `never` are written bare.
fn secret_scalar(key: &str, value: &str) -> Result<String> {
    if key == "expires" {
        return Ok(value.to_string());
    }
    let rendered = serde_yaml_ng::to_string(&Value::String(value.to_string()))
        .map_err(|error| FactoryError::Other(anyhow::anyhow!("encoding a secret's {key}: {error}")))?;
    let rendered = rendered.trim_end_matches('\n');
    if rendered.contains('\n') {
        return Err(bad(format!("a secret's {key} is one line")));
    }
    Ok(rendered.to_string())
}

/// The document with entry `index` of `secrets:` carrying `metadata` --
/// what the spliced file must parse back to, exactly.
fn expected_secret_document(
    document: &Value,
    index: usize,
    metadata: &factory_core::secrets::SecretMetadata,
    path: &Path,
) -> Result<Value> {
    let mut expected = document.clone();
    let entry = mapping(&mut expected, "the document", path)?
        .get_mut(Value::String("secrets".into()))
        .and_then(Value::as_sequence_mut)
        .and_then(|entries| entries.get_mut(index))
        .ok_or_else(|| bad(format!("{} has no secrets: entry {index}", path.display())))?;
    let entry = mapping(entry, "a secrets: entry", path)?;
    for (key, value) in secret_metadata_values(metadata) {
        let key = Value::String(key.into());
        match value {
            Some(value) => {
                entry.insert(key, Value::String(value));
            }
            None => {
                entry.remove(&key);
            }
        }
    }
    Ok(expected)
}

/// The `secrets:` block's lines: the key's own line, and the first line
/// after the block. A sequence may sit at the key's own indentation
/// (`secrets:\n- name: x`), so a `-` line at column 0 is still inside.
fn secrets_block(lines: &[(usize, usize, &str)]) -> Option<(usize, usize)> {
    let at = lines
        .iter()
        .position(|(_, _, line)| indentation(line) == Some(0) && key_rest(line, "secrets").is_some())?;
    let end = (at + 1..lines.len())
        .find(|index| {
            let line = lines[*index].2;
            is_content(line) && indentation(line) == Some(0) && !line.starts_with('-')
        })
        .unwrap_or(lines.len());
    Some((at, end))
}

/// Where each entry of the block starts: the `-` lines at the block's
/// shallowest dash indentation.
fn secret_item_starts(lines: &[(usize, usize, &str)], from: usize, to: usize) -> Vec<usize> {
    let dash = |line: &str| {
        let trimmed = line.trim_start_matches(' ');
        is_content(line) && (trimmed.starts_with("- ") || trimmed.trim_end() == "-")
    };
    let Some(indent) = (from..to).filter(|i| dash(lines[*i].2)).filter_map(|i| indentation(lines[i].2)).min() else {
        return Vec::new();
    };
    (from..to).filter(|i| dash(lines[*i].2) && indentation(lines[*i].2) == Some(indent)).collect()
}

/// The file's text with entry `index` (named `name`) of the root's
/// `secrets:` carrying `metadata` and nothing else changed. A block-style
/// entry has just those keys' lines replaced, removed or added, so every
/// comment and every other line stays as written; a flow-style entry, or
/// one whose first line is one of those keys, is rewritten whole as a block.
fn splice_secret_metadata(
    text: &str,
    document: &Value,
    index: usize,
    name: &str,
    metadata: &factory_core::secrets::SecretMetadata,
    path: &Path,
) -> Result<String> {
    let lines = line_table(text);
    let (at, end) = secrets_block(&lines).ok_or_else(|| bad(format!("{} has no top-level secrets: block", path.display())))?;
    let rest = key_rest(lines[at].2, "secrets").unwrap_or_default();
    let flow_block = !rest.trim().is_empty() && !rest.trim_start().starts_with('#');
    let starts = if flow_block { Vec::new() } else { secret_item_starts(&lines, at + 1, end) };
    let Some(&start) = starts.get(index) else {
        // `secrets: [ ... ]` on one line: rewrite the block, once.
        return rewrite_secrets_block(text, &lines, at, end, document, index, metadata, path);
    };
    let item_end = starts.get(index + 1).copied().unwrap_or(end);
    let item_end = last_content(&lines, start, item_end).map(|last| last + 1).unwrap_or(item_end);
    let first = lines[start].2;
    let dash_indent = indentation(first).unwrap_or(0);
    let after_dash = first.trim_start_matches(' ').trim_start_matches('-').trim_start_matches(' ');
    let key_indent = dash_indent + (first.trim_start_matches(' ').len() - after_dash.len());

    // Which entry this is was settled by its index; its text must agree.
    if !(opens_entry(after_dash, "name") && key_rest(after_dash, "name").is_some_and(|v| v.trim().trim_matches(['"', '\'']) == name))
        && !(start + 1..item_end).any(|i| {
            indentation(lines[i].2) == Some(key_indent)
                && key_rest(lines[i].2, "name").is_some_and(|v| v.trim().trim_matches(['"', '\'']) == name)
        })
    {
        return rewrite_secret_item(text, &lines, start, item_end, dash_indent, document, index, metadata, path);
    }
    if after_dash.starts_with('{') || SECRET_METADATA_KEYS.iter().any(|key| key_rest(after_dash, key).is_some()) {
        return rewrite_secret_item(text, &lines, start, item_end, dash_indent, document, index, metadata, path);
    }

    let pad = " ".repeat(key_indent);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut missing = String::new();
    for (key, value) in secret_metadata_values(metadata) {
        let found = (start + 1..item_end).find(|i| indentation(lines[*i].2) == Some(key_indent) && key_rest(lines[*i].2, key).is_some());
        let replacement = match &value {
            Some(value) => format!("{pad}{key}: {}\n", secret_scalar(key, value)?),
            None => String::new(),
        };
        match found {
            Some(line) => {
                let stop = block_end(&lines, line, item_end, key_indent);
                let stop = last_content(&lines, line, stop).map(|last| last + 1).unwrap_or(stop);
                let replacement = keep_expires_comment(key, lines[line].2, replacement);
                edits.push((offset_of(&lines, text, line), offset_of(&lines, text, stop), replacement));
            }
            None => missing.push_str(&replacement),
        }
    }
    if !missing.is_empty() {
        let at = offset_of(&lines, text, item_end);
        edits.push((at, at, missing));
    }
    edits.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    let mut out = text.to_string();
    for (from, to, replacement) in edits {
        if from == to {
            out = insert_at(&out, from, &replacement);
        } else {
            out.replace_range(from..to, &replacement);
        }
    }
    Ok(out)
}

/// A changed `expires:` keeps the comment written after it (`expires:
/// 2027-10-04  # a year after setup-token`). Only there: a date or `never`
/// has no `#` of its own, while a renew line or a note may.
fn keep_expires_comment(key: &str, old_line: &str, replacement: String) -> String {
    if key != "expires" || replacement.is_empty() {
        return replacement;
    }
    let rest = key_rest(old_line, key).unwrap_or_default();
    match rest.find(" #") {
        Some(at) => format!("{}  {}\n", replacement.trim_end_matches('\n'), rest[at..].trim()),
        None => replacement,
    }
}

/// The expected entry, rendered as a block sequence item at `indent`.
fn rendered_secret_item(document: &Value, index: usize, metadata: &factory_core::secrets::SecretMetadata, indent: usize, path: &Path) -> Result<String> {
    let expected = expected_secret_document(document, index, metadata, path)?;
    let entry = expected
        .get("secrets")
        .and_then(|s| s.get(index))
        .cloned()
        .ok_or_else(|| bad(format!("{} has no secrets: entry {index}", path.display())))?;
    let yaml = serde_yaml_ng::to_string(&vec![entry])
        .map_err(|error| FactoryError::Other(anyhow::anyhow!("encoding a secrets: entry: {error}")))?;
    let pad = " ".repeat(indent);
    Ok(yaml.lines().map(|line| format!("{pad}{line}\n")).collect())
}

#[allow(clippy::too_many_arguments)]
fn rewrite_secret_item(
    text: &str,
    lines: &[(usize, usize, &str)],
    start: usize,
    end: usize,
    indent: usize,
    document: &Value,
    index: usize,
    metadata: &factory_core::secrets::SecretMetadata,
    path: &Path,
) -> Result<String> {
    let rendered = rendered_secret_item(document, index, metadata, indent, path)?;
    let from = offset_of(lines, text, start);
    let to = offset_of(lines, text, end);
    Ok(format!("{}{}{}", &text[..from], rendered, &text[to..]))
}

#[allow(clippy::too_many_arguments)]
fn rewrite_secrets_block(
    text: &str,
    lines: &[(usize, usize, &str)],
    at: usize,
    end: usize,
    document: &Value,
    index: usize,
    metadata: &factory_core::secrets::SecretMetadata,
    path: &Path,
) -> Result<String> {
    let expected = expected_secret_document(document, index, metadata, path)?;
    let secrets = expected
        .get("secrets")
        .cloned()
        .ok_or_else(|| bad(format!("{} has no secrets: block", path.display())))?;
    let yaml = serde_yaml_ng::to_string(&BTreeMap::from([("secrets", secrets)]))
        .map_err(|error| FactoryError::Other(anyhow::anyhow!("encoding secrets: {error}")))?;
    let stop = last_content(lines, at, end).map(|last| last + 1).unwrap_or(end);
    let from = offset_of(lines, text, at);
    let to = offset_of(lines, text, stop);
    Ok(format!("{}{}{}", &text[..from], yaml, &text[to..]))
}

/// A catalogue with every entry's metadata cleared: what must match between
/// the file and the running daemon before a metadata write may go ahead.
fn without_metadata(secrets: &[factory_core::secrets::SecretDecl]) -> Vec<factory_core::secrets::SecretDecl> {
    secrets
        .iter()
        .cloned()
        .map(|mut s| {
            s.expires = None;
            s.renew = None;
            s.note = None;
            s
        })
        .collect()
}

impl Engine {
    /// Write a declared secret's metadata into the instance root's config
    /// and make it hold from the next request. Answers what the entry said
    /// before, and whether anything changed (an unchanged write writes and
    /// journals nothing).
    pub(crate) fn write_secret_metadata(
        &self,
        name: &str,
        metadata: &factory_core::secrets::SecretMetadata,
    ) -> Result<(factory_core::secrets::SecretMetadata, bool)> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let path = factory.factory_dir().join(CONFIG_FILE);
        let text = fs::read_to_string(&path)
            .map_err(|error| FactoryError::Other(anyhow::anyhow!("reading {}: {error}", path.display())))?;
        let document: Value =
            serde_yaml_ng::from_str(&text).map_err(|error| bad(format!("parsing {}: {error}", path.display())))?;
        let file: Config =
            serde_yaml_ng::from_str(&text).map_err(|error| bad(format!("parsing {}: {error}", path.display())))?;
        let Some(index) = factory.config.secrets.iter().position(|s| s.name == name) else {
            let declared: Vec<&str> = factory.config.secrets.iter().map(|s| s.name.as_str()).collect();
            return Err(bad(format!(
                "no secret {name:?} is declared in the instance root's secrets: (it declares: {})",
                if declared.is_empty() { "nothing".to_string() } else { declared.join(", ") }
            )));
        };
        if without_metadata(&file.secrets) != without_metadata(&factory.config.secrets) {
            return Err(bad(format!(
                "the secrets: in {} changed since the daemon read it; restart Factory before editing a secret from here",
                path.display()
            )));
        }
        let before = file.secrets[index].metadata();
        if before == *metadata {
            return Ok((before, false));
        }
        let mut after = factory.config.secrets.clone();
        after[index].expires = metadata.expires;
        after[index].renew = metadata.renew.clone();
        after[index].note = metadata.note.clone();

        // The instance as it would be, checked whole: a provider's own
        // `expires:` that would now disagree with the secret's is refused
        // here, before a byte is written.
        let mut candidate = factory.clone();
        candidate.config.secrets = after.clone();
        candidate.config.validate()?;

        let serialized = splice_secret_metadata(&text, &document, index, name, metadata, &path)?;
        let written: Value = serde_yaml_ng::from_str(&serialized).map_err(|error| {
            FactoryError::Other(anyhow::anyhow!(
                "could not edit the secret {name} in {} without breaking it ({error}); nothing was written",
                path.display()
            ))
        })?;
        let reparsed: Option<Config> = serde_yaml_ng::from_str(&serialized).ok();
        if written != expected_secret_document(&document, index, metadata, &path)?
            || reparsed.map(|c| c.secrets) != Some(after.clone())
        {
            return Err(FactoryError::Other(anyhow::anyhow!(
                "could not edit the secret {name} in {} without changing more than its expires, renew and note; \
                 nothing was written",
                path.display()
            )));
        }
        atomic_write(&path, &serialized)?;
        self.replace_instance_secrets(after);
        Ok((before, true))
    }
}

// -------------------------------------------------- notifications (`#463`)

impl Engine {
    /// Write the whole `notifications:` block into the instance root's own
    /// config, or take it out, and make it hold from the next send on. The
    /// instance as it would be is checked first and nothing but that block
    /// moves, like a dashboard's. Taking out what is not there changes
    /// nothing. With `replaces`, the version of the block the writer began
    /// from, a block that somebody else has changed since is left alone --
    /// also one that was edited in the file and is not in effect yet.
    pub(crate) fn write_notifications(&self, notifications: Option<Notifications>, replaces: Option<&str>) -> Result<()> {
        let _edit = self
            .shared.configuration_edit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let factory = self.factory_snapshot();
        let in_effect = crate::outbox_page::version(factory.config.notifications.as_ref());
        if replaces.is_some_and(|version| version != in_effect) {
            return Err(bad("notifications: was changed by somebody else meanwhile; nothing was written"));
        }
        let mut candidate = factory.clone();
        candidate.config.notifications = notifications.clone();
        candidate.config.validate()?;
        let path = factory.factory_dir().join(CONFIG_FILE);
        let text = fs::read_to_string(&path)
            .map_err(|error| FactoryError::Other(anyhow::anyhow!("reading {}: {error}", path.display())))?;
        let document: Value =
            serde_yaml_ng::from_str(&text).map_err(|error| bad(format!("parsing {}: {error}", path.display())))?;

        let encoding = |error: serde_yaml_ng::Error| FactoryError::Other(anyhow::anyhow!("encoding notifications: {error}"));
        let key = Value::String("notifications".into());
        if replaces.is_some() {
            let written = document.get(&key).cloned().unwrap_or_default();
            let written = serde_yaml_ng::from_value::<Option<Notifications>>(written).ok();
            if written.as_ref().map(|block| crate::outbox_page::version(block.as_ref())) != Some(in_effect) {
                return Err(bad(format!(
                    "notifications: in {} is not the one in effect: the file was edited since the daemon started. Restart the daemon to use it, \
                     then change it here; nothing was written",
                    path.display()
                )));
            }
        }
        let mut expected = document.clone();
        let block = mapping(&mut expected, "the document", &path)?;
        let was_there = block.contains_key(&key);
        let rendered = match &notifications {
            Some(spec) => {
                block.insert(key, serde_yaml_ng::to_value(spec).map_err(encoding)?);
                Some(serde_yaml_ng::to_string(&BTreeMap::from([("notifications", spec)])).map_err(encoding)?)
            }
            None => {
                block.remove(&key);
                None
            }
        };
        if was_there || rendered.is_some() {
            let lines = line_table(&text);
            let serialized = splice_whole_block(&text, &lines, 0, lines.len(), 0, "notifications", rendered.as_deref())?;
            if serde_yaml_ng::from_str::<Value>(&serialized).ok().as_ref() != Some(&expected) {
                return Err(FactoryError::Other(anyhow::anyhow!(
                    "could not edit notifications: in {} without changing more than that block; nothing was written",
                    path.display()
                )));
            }
            atomic_write(&path, &serialized)?;
        }
        self.replace_instance_notifications(notifications);
        Ok(())
    }
}

#[cfg(test)]
mod secret_splice_tests {
    use super::*;
    use factory_core::secrets::{Expiry, SecretMetadata};

    const ROOT: &str = "\
version: 1
instance: { id: abc, name: test }
# The two credentials the curator needs.
secrets:
  # Claude's token, renewed yearly.
  - name: claude-oauth-token
    kind: token
    source: { from: file, path: ~/.config/factory/secrets/claude-oauth-token }
    expires: 2027-10-04   # a year after setup-token
    renew: \"claude setup-token, then (umask 077; cat > ~/.config/factory/secrets/claude-oauth-token)\"
  - name: github-gh-login
    kind: token
    source: { from: command, run: \"gh auth token\" }
    expires: never

# Who runs here.
roles: {}
";

    fn splice(text: &str, index: usize, name: &str, metadata: &SecretMetadata) -> String {
        let document: Value = serde_yaml_ng::from_str(text).unwrap();
        let out = splice_secret_metadata(text, &document, index, name, metadata, Path::new("config.yaml")).unwrap();
        let written: Value = serde_yaml_ng::from_str(&out).unwrap();
        assert_eq!(written, expected_secret_document(&document, index, metadata, Path::new("config.yaml")).unwrap(), "{out}");
        out
    }

    #[test]
    fn only_the_three_keys_of_the_one_entry_move_and_every_comment_stays() {
        let m = SecretMetadata {
            expires: Some(Expiry::On(chrono::NaiveDate::from_ymd_opt(2026, 10, 20).unwrap())),
            renew: None,
            note: Some("rotated by hand: see #244".into()),
        };
        let out = splice(ROOT, 0, "claude-oauth-token", &m);
        assert!(out.contains("    expires: 2026-10-20  # a year after setup-token\n"), "the comment stays: {out}");
        assert!(!out.contains("renew: \"claude setup-token"), "renew removed: {out}");
        assert!(out.contains("    note: 'rotated by hand: see #244'\n") || out.contains("    note: rotated by hand: see #244\n"), "{out}");
        for kept in ["# The two credentials", "# Claude's token, renewed yearly.", "# Who runs here.", "source: { from: file, path: ~/.config/factory/secrets/claude-oauth-token }", "source: { from: command, run: \"gh auth token\" }"] {
            assert!(out.contains(kept), "{kept} lost: {out}");
        }
        // The other entry, and the note lands inside this one.
        let second = splice(&out, 1, "github-gh-login", &SecretMetadata { expires: Some(Expiry::Never), renew: Some("gh auth login".into()), note: None });
        assert!(second.contains("    expires: never\n    renew: gh auth login\n\n# Who runs here."), "{second}");
    }

    #[test]
    fn a_dash_at_column_zero_and_a_flow_entry_are_both_edited() {
        let text = "secrets:\n- name: a\n  kind: token\n  source: { from: env, name: A }\n- { name: b, kind: token, source: { from: env, name: B } }\nroles: {}\n";
        let out = splice(text, 0, "a", &SecretMetadata { expires: Some(Expiry::Never), ..Default::default() });
        assert!(out.starts_with("secrets:\n- name: a\n  kind: token\n  source: { from: env, name: A }\n  expires: never\n- { name: b"), "{out}");
        let out = splice(&out, 1, "b", &SecretMetadata { renew: Some("rotate b".into()), ..Default::default() });
        assert!(out.contains("- name: b\n") && out.contains("renew: rotate b\n") && out.ends_with("roles: {}\n"), "{out}");
        let flow = "secrets: [{ name: a, kind: token, source: { from: env, name: A } }]\nroles: {}\n";
        let out = splice(flow, 0, "a", &SecretMetadata { note: Some("n".into()), ..Default::default() });
        assert!(out.contains("note: n") && out.ends_with("roles: {}\n"), "{out}");
    }
}
