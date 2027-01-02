//! `factory observe` (#468): the sessions on this host, as two lists.
use chrono::{DateTime, Utc};
use factory_core::adapter::observer::ObservedState;
use factory_core::observation::{ObservationReport, OwnerFrom, SessionRow};

const UNKNOWN: &str = "?";

pub(crate) fn text(r: &ObservationReport) -> String {
    let live = r.live.iter().map(|row| {
        let instance = row
            .instance
            .filter(|n| *n > 1)
            .map(|n| format!("#{n}"))
            .unwrap_or_default();
        let hint = if row.owner_from == Some(OwnerFrom::Label) {
            " (by its label)"
        } else {
            ""
        };
        let agent = format!("{}/{}{instance}{hint}", word(&row.scope), word(&row.agent));
        let run = row
            .run
            .as_deref()
            .map(|id| id.chars().take(8).collect())
            .unwrap_or_else(|| "-".into());
        let sandbox = match row.sandboxed {
            Some(true) => "yes",
            Some(false) => "no",
            None => UNKNOWN,
        };
        [vec![agent, run, sandbox.into()], figures(row, r.at)].concat()
    });
    let unassigned = r.unassigned.iter().map(|row| {
        [
            vec![row.handle.clone(), word(&row.folder)],
            figures(row, r.at),
        ]
        .concat()
    });
    let mut out = format!("Live: {}\n", r.live.len());
    out.push_str(&table(
        &[
            "AGENT", "RUN", "SANDBOX", "STATE", "MODEL", "TOKENS", "COST", "QUOTA", "FROM",
        ],
        live.collect(),
    ));
    out.push_str(&format!(
        "\nUnassigned, of no agent Factory knows: {}\n",
        r.unassigned.len()
    ));
    out.push_str(&table(
        &[
            "SESSION", "FOLDER", "STATE", "MODEL", "TOKENS", "COST", "QUOTA", "FROM",
        ],
        unassigned.collect(),
    ));
    for missing in &r.missing {
        out.push_str(&format!("\n{}", missing.why));
    }
    out.trim_end().to_string()
}

fn word(value: &Option<String>) -> String {
    value.clone().unwrap_or_else(|| UNKNOWN.into())
}

/// From the state to who said so, the same in both lists.
fn figures(row: &SessionRow, now: DateTime<Utc>) -> Vec<String> {
    let state = match row.state {
        ObservedState::Working => "working",
        ObservedState::Idle => "idle",
        ObservedState::Blocked => "blocked",
        ObservedState::Unknown => UNKNOWN,
    };
    let since = row.since.map(|since| {
        let more = if since.at_least { "over " } else { "" };
        format!(
            " {more}{}",
            crate::duration((now - since.at).num_seconds().max(0) as u64)
        )
    });
    let reason = row.reason.as_ref().map(|reason| format!(" ({reason})"));
    let more = |what: &str| {
        if row.at_least.iter().any(|at_least| at_least == what) {
            ">"
        } else {
            ""
        }
    };
    let known = |value: Option<String>| value.unwrap_or_else(|| UNKNOWN.into());
    let mut said: Vec<&str> = row.from.values().map(String::as_str).collect();
    said.sort_unstable();
    said.dedup();
    vec![
        format!(
            "{state}{}{}",
            since.unwrap_or_default(),
            reason.unwrap_or_default()
        ),
        known((!row.models.is_empty()).then(|| row.models.join(", "))),
        known(
            row.tokens
                .map(|n| format!("{}{}", more("tokens"), crate::fmt_tokens(n))),
        ),
        known(
            row.cost_usd
                .map(|usd| format!("{}{}", more("cost"), crate::fmt_usd(usd))),
        ),
        known(row.quota_used_percent.map(|used| format!("{used:.0}%"))),
        if said.is_empty() {
            "-".into()
        } else {
            said.join(", ")
        },
    ]
}

fn table(head: &[&str], rows: Vec<Vec<String>>) -> String {
    if rows.is_empty() {
        return String::new();
    }
    let all: Vec<Vec<String>> = std::iter::once(head.iter().map(|h| h.to_string()).collect())
        .chain(rows)
        .collect();
    let width = |column: usize| {
        all.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    };
    let widths: Vec<usize> = (0..head.len()).map(width).collect();
    let line = |row: &Vec<String>| {
        let cells: Vec<String> = row
            .iter()
            .zip(&widths)
            .map(|(cell, width)| format!("{cell:<width$}"))
            .collect();
        format!("  {}\n", cells.join("  ").trim_end())
    };
    all.iter().map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_lists_say_what_is_known_what_is_not_and_who_said_it() {
        let report: ObservationReport = serde_json::from_value(serde_json::json!({
            "at": "2027-01-02T10:00:00Z", "observer": "herdr",
            "live": [
                { "runtime": "herdr", "handle": "w1:p1", "scope": "demo", "agent": "builder", "run": "0123456789ab", "owner_from": "record",
                  "state": "blocked", "reason": "permission_prompt", "since": { "at": "2027-01-02T09:58:00Z" }, "models": ["m-large"],
                  "tokens": 61000, "cost_usd": 1.5, "at_least": ["cost"], "quota_used_percent": 41.6, "sandboxed": true,
                  "from": { "state": "irrlicht", "cost": "irrlicht", "tokens": "usage.fixture" } },
                { "runtime": "herdr", "handle": "w1:p2", "scope": "demo", "agent": "helper", "instance": 2, "owner_from": "label", "state": "unknown" },
            ],
            "unassigned": [{ "runtime": "herdr", "handle": "w2:p1", "folder": "/work/shelf", "state": "idle",
                "since": { "at": "2027-01-02T09:00:00Z", "at_least": true }, "from": { "state": "herdr" } }],
            "missing": [{ "what": "elsewhere", "why": "Only some are seen." }],
        }))
        .unwrap();
        let text = text(&report);
        let line = |with: &str| {
            text.lines()
                .find(|line| line.contains(with))
                .unwrap()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(line("demo/builder"), format!("demo/builder 01234567 yes blocked {} (permission_prompt) m-large {} >{} 42% irrlicht, usage.fixture", crate::duration(120), crate::fmt_tokens(61000), crate::fmt_usd(1.5)));
        assert_eq!(
            line("demo/helper"),
            "demo/helper#2 (by its label) - ? ? ? ? ? ? -"
        );
        assert_eq!(
            line("w2:p1"),
            format!(
                "w2:p1 /work/shelf idle over {} ? ? ? ? herdr",
                crate::duration(3600)
            )
        );
        assert!(text.ends_with("Only some are seen."));
    }
}
