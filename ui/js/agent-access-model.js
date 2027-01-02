//! Access on the Agent observation page (#469), the pure half: what a row of
//! `/api/observe/access` says, in words. What nobody saw reads "unknown" and
//! never "not used", and a limit nobody sets reads "nobody".

import { agentLink, filterField, fold, scopeLink, timeText } from "./ui.js";
import { esc } from "./core.js";
import { stat } from "./infra-model.js";

const AREAS = { network: "Network", files: "Files", databases: "Databases", secrets: "Secrets", tools: "Tools", grants: "Factory grants" };
const ENFORCERS = { sandbox: "sandbox", program: "its own program", factory: "Factory's role check", nobody: "nobody" };
const SOURCES = { sandbox_log: "sandbox log", factory_check: "Factory's own check" };

/// What to look at first, first. The words are the issue's table.
export const ASSESSMENTS = {
  gap: ["fault", "gap", "It happened, and nothing limits it"],
  attempt_refused: ["wait", "attempt refused: look at it", "Something was tried and refused"],
  more_than_needed: ["wait", "more allowed than needed", "Allowed, and not used in the whole time that was watched"],
  open_risk: ["wait", "open risk", "Nothing limits it, and it did not happen so far"],
  blind: ["none", "blind", "Nothing limits it, and nobody would see it"],
  unknown: ["none", "unknown", "Not enough is known to say"],
  attempts_not_seen: ["none", "unknown: the limit holds", "The limit holds, and attempts are not seen"],
  quiet: ["run", "quiet", "Refused if anybody tries, and nobody did"],
  in_order: ["run", "in order", "Allowed, limited and used"],
};

/// The daemon's words, with what it puts in backticks set as code.
const said = (text) => esc(text).replace(/`([^`]+)`/g, "<code>$1</code>");

const times = (n) => (n === 1 ? "once" : `${n} times`);

export function enforcedCell(row) {
  const by = ENFORCERS[row.by] || row.by;
  const who = row.by === "nobody" ? `<strong class="tag warn">${esc(by)}</strong>` : `<strong>${esc(by)}</strong>`;
  return `<span>${who}</span><div class="sub">${row.limit === "forbidden" ? "forbids: " : ""}${said(row.what)}</div>`;
}

/// What happened, how often and since when somebody has watched.
export function happenedCell(row) {
  const what = {
    yes: `${row.limit === "forbidden" ? "tried and refused" : "used"} ${times(row.count)}`,
    no: row.limit === "forbidden" ? "nothing was refused" : "not used",
  }[row.happened];
  const more = [];
  if (row.hosts) more.push(`${row.hosts} ${row.hosts === 1 ? "host" : "hosts"}`);
  if (row.runs) more.push(`logs of ${row.runs} ${row.runs === 1 ? "run" : "runs"}`);
  const parts = more.map(esc);
  if (row.since) parts.push(`watched since ${timeText(row.since)}`);
  return `<span>${esc(what || "unknown")}</span>${row.why ? `<div class="sub">${said(row.why)}</div>` : ""}
    ${parts.length ? `<div class="sub">${parts.join(" · ")}</div>` : ""}${grantsText(row)}`;
}

/// Which grants, the most used first. `null` is what only the owner may do.
function grantsText(row) {
  const lines = [...(row.grants || [])].sort((a, b) => b.count - a.count);
  if (!lines.length) return "";
  const text = lines.map((line) => `${line.grant || "what only the owner may do"}${line.count ? ` (${line.count})` : ""}`).join(", ");
  return `<div class="sub">${fold(text, 2, `access:${row.scope}/${row.agent}:${row.assessment}`)}</div>`;
}

export const sourceCell = (row) => (row.source ? esc(SOURCES[row.source] || row.source) : `<span class="sub">none</span>`);

export function assessmentCell(row) {
  const [tone, word, title] = ASSESSMENTS[row.assessment] || ASSESSMENTS.unknown;
  return `${stat(tone, word, title)}${row.suggestion ? `<div class="sub">${said(row.suggestion)}</div>` : ""}`;
}

export function accessRow(row) {
  const some = row.instances?.length ? `<div class="sub">instance ${row.instances.map((n) => `#${n}`).join(", ")}</div>` : "";
  return `<tr><td><strong>${agentLink(row.scope, row.agent)}</strong><div class="sub">${scopeLink(row.scope)}</div>${some}</td>
    <td data-label="Area">${esc(AREAS[row.area] || row.area)}</td><td data-label="Enforced">${enforcedCell(row)}</td>
    <td data-label="Happened">${happenedCell(row)}</td><td data-label="Source">${sourceCell(row)}</td>
    <td data-label="Assessment">${assessmentCell(row)}</td></tr>`;
}

/// The assessments there are, and how many rows each has.
function picker(rows, shown) {
  const options = Object.entries(ASSESSMENTS)
    .map(([id, [, word]]) => [id, word, rows.filter((row) => row.assessment === id).length])
    .filter(([id, , n]) => n || id === shown)
    .map(([id, word, n]) => `<option value="${id}"${id === shown ? " selected" : ""}>${esc(word)} (${n})</option>`);
  return `<label class="access-pick">Show <select id="access-assessment"><option value="">everything (${rows.length})</option>${options.join("")}</select></label>`;
}

/// The section, as markup. `shown` is one assessment, or empty for all.
export function accessHTML(answer, shown = "") {
  if (!answer) return `<div class="empty">Asking…</div>`;
  if (answer.error) return `<p class="env-note bad">${esc(answer.error)}</p>`;
  const { rows, missing = [], at } = answer.report;
  const notes = missing.map((m) => `<p class="env-note">${esc(m.why)}</p>`).join("");
  if (!rows.length) return `<div class="empty">No agents are declared here.</div>${notes}`;
  const on = rows.filter((row) => !shown || row.assessment === shown);
  return `<div class="access-tools">${picker(rows, shown)}${filterField("access", on.length)}<span class="sub">as of ${timeText(at)}</span></div>
    <table class="stack access"><thead><tr><th>Agent</th><th>Area</th><th>Enforced by</th><th>Happened</th><th>Source</th><th>Assessment</th></tr></thead>
    <tbody>${on.map(accessRow).join("")}</tbody></table>${notes}`;
}
