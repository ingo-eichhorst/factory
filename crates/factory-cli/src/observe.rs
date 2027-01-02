//! `factory observe` (#468): the sessions on this host, as two lists. With
//! `--access` (#469): what is enforced for every agent, and what happened.
use chrono::{DateTime, Utc};
use factory_core::adapter::observer::ObservedState;
use factory_core::agent_access::{AccessReport, AccessRow, Area, Assessment, Enforcer, Happened, Source};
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

pub(crate) fn access_text(r: &AccessReport) -> String {
    let rows = r.rows.iter().map(|row| {
        let instances: String = row.instances.iter().map(|n| format!("#{n}")).collect();
        let area = match row.area {
            Area::Network => "network",
            Area::Files => "files",
            Area::Databases => "databases",
            Area::Secrets => "secrets",
            Area::Tools => "tools",
            Area::Grants => "grants",
        };
        let by = match row.by {
            Enforcer::Sandbox => "sandbox",
            Enforcer::Program => "own program",
            Enforcer::Factory => "factory",
            Enforcer::Nobody => "nobody",
        };
        vec![
            format!("{}/{}{instances}", row.scope, row.agent),
            area.into(),
            by.into(),
            happened(row),
            assessment(row.assessment).into(),
            row.what.clone(),
        ]
    });
    let mut out = table(&["AGENT", "AREA", "ENFORCED BY", "HAPPENED", "ASSESSMENT", "LIMIT"], rows.collect());
    if out.is_empty() {
        out.push_str("No agents.");
    }
    for row in &r.rows {
        if let Some(suggestion) = &row.suggestion {
            out.push_str(&format!("\n{}/{}: {suggestion}", row.scope, row.agent));
        }
    }
    for missing in &r.missing {
        out.push_str(&format!("\n{}", missing.why));
    }
    out.trim_end().to_string()
}

fn assessment(assessment: Assessment) -> &'static str {
    match assessment {
        Assessment::InOrder => "in order",
        Assessment::MoreThanNeeded => "more allowed than needed",
        Assessment::Unknown => "unknown",
        Assessment::AttemptRefused => "attempt refused: look at it",
        Assessment::Quiet => "quiet",
        Assessment::AttemptsNotSeen => "unknown, limit holds",
        Assessment::Gap => "gap",
        Assessment::OpenRisk => "open risk",
        Assessment::Blind => "blind",
    }
}

fn happened(row: &AccessRow) -> String {
    let said = match row.happened {
        Happened::Unknown => return "unknown".into(),
        Happened::No => "no".into(),
        Happened::Yes if row.count == Some(1) => "once".into(),
        Happened::Yes => format!("{} times", row.count.unwrap_or_default()),
    };
    let hosts = row.hosts.map(|n| format!(", {n} {}", if n == 1 { "host" } else { "hosts" })).unwrap_or_default();
    let source = match row.source {
        Some(Source::SandboxLog) => " (sandbox)",
        Some(Source::FactoryCheck) => " (factory)",
        None => "",
    };
    format!("{said}{hosts}{source}")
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

    #[test]
    fn access_says_who_limits_what_and_what_happened_in_one_line_each() {
        let report: AccessReport = serde_json::from_value(serde_json::json!({
            "at": "2027-01-02T10:00:00Z",
            "rows": [
                { "scope": "demo", "agent": "builder", "area": "network", "limit": "forbidden", "by": "sandbox", "what": "Every other host",
                  "happened": "yes", "source": "sandbox_log", "count": 11, "hosts": 1, "assessment": "attempt_refused" },
                { "scope": "demo", "agent": "keeper", "instances": [2, 3], "area": "tools", "limit": "nothing", "by": "nobody", "what": "pi runs without a limit of its own",
                  "happened": "unknown", "why": "no observer says it yet", "assessment": "blind" },
                { "scope": "demo", "agent": "keeper", "area": "grants", "limit": "allowed", "by": "factory", "what": "1 grant of the role `clerk`",
                  "happened": "yes", "source": "factory_check", "count": 1, "assessment": "in_order" },
                { "scope": "demo", "agent": "keeper", "area": "grants", "limit": "allowed", "by": "factory", "what": "1 grant of the role `clerk`",
                  "happened": "no", "source": "factory_check", "assessment": "more_than_needed", "suggestion": "Take it away." },
            ],
            "missing": [{ "what": "observer", "why": "Nobody says." }],
        }))
        .unwrap();
        let text = access_text(&report);
        let lines: Vec<String> = text.lines().map(|line| line.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
        assert_eq!(
            lines[1..],
            [
                "demo/builder network sandbox 11 times, 1 host (sandbox) attempt refused: look at it Every other host",
                "demo/keeper#2#3 tools nobody unknown blind pi runs without a limit of its own",
                "demo/keeper grants factory once (factory) in order 1 grant of the role `clerk`",
                "demo/keeper grants factory no (factory) more allowed than needed 1 grant of the role `clerk`",
                "",
                "demo/keeper: Take it away.",
                "Nobody says.",
            ]
        );
    }
}
