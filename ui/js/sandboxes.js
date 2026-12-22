//! L2 Environment, tab 1: where a declared agent's runs execute. `secrets.js`
//! is the other tab over the same `/api/environment` answer; `loadEnvironment`
//! lives here because the sandbox rows are this endpoint's primary content,
//! but it only fetches and sets state -- app.js renders both tabs from it, the
//! same way it is the one file that already knows every view there is.

import { $, api, esc, state } from "./core.js";
import { inScope } from "./scopes.js";
import { dateBadges } from "./dates.js";
import { agentLink, applyFilters, filterField, pageHelp, pageTabs, scopeLink } from "./ui.js";
import { stat } from "./infra-model.js";

/// Narrow the sandbox rows to the rail's inclusive scope selection, the same
/// way `agent-runtime.js` narrows its own scope list.
export function visibleSandboxes(rows, contains = inScope) {
  return (rows || []).filter(row => contains(row.scope));
}

/// The tag beside a row's sandbox value: what dispatch actually does with
/// it. `openshell` is enforced -- the run starts inside the sandbox or not at
/// all (#218); `docker` and `srt` are still only what a declaration says.
export function sandboxTag(row) {
  if (!row?.sandbox || row.sandbox === "none") return "";
  return row.enforced
    ? ` <span class="tag ok">enforced</span>`
    : ` <span class="tag warn">declared, not enforced</span>`;
}

/// Whether a `sandbox: openshell` agent's prerequisites are in place ahead
/// of any run (#234): `ready`, `preparing`, or `needs` the one thing named.
/// An openshell row the daemon has not judged yet says so; any other row
/// has nothing to say.
const READINESS_TONE = { ready: "ok", needs: "bad", preparing: "warn" };

export function readinessTag(row) {
  if (row?.sandbox !== "openshell") return "";
  const r = row.readiness;
  if (!r) return ` <span class="tag">checking</span>`;
  const tone = READINESS_TONE[r.state] || "warn";
  const title = r.thing ? ' title="' + esc(r.thing) + '"' : "";
  return ` <span class="tag sys-badge" data-tone="${tone}"${title}>${esc(r.state)}</span>`;
}

/// The line under a row that is not ready: what it needs and the command
/// that supplies it, or what the daemon is doing about it. Notes ride along
/// for a ready row -- an image rebuilding, an expiry ahead.
export function readinessDetail(readiness) {
  if (!readiness) return "";
  const lines = [];
  if (readiness.state === "needs" && readiness.thing) lines.push(`needs ${esc(readiness.thing)}`);
  if (readiness.state === "preparing" && readiness.thing) lines.push(esc(readiness.thing));
  if (readiness.command) lines.push(`<code>${esc(readiness.command)}</code>`);
  for (const note of readiness.notes || []) lines.push(esc(note));
  for (const e of readiness.expiring || []) {
    const when = e.days_left < 0
      ? "expired on " + esc(e.expires)
      : "expires on " + esc(e.expires) + " (" + esc(String(e.days_left)) + " days)";
    lines.push(esc(e.provider) + "'s credential " + when);
  }
  return lines.map(line => `<div class="sub">${line}</div>`).join("");
}

/// Scope by scope, and within one the agents that share every setting on one
/// entry, so a scope, its path and a setting are each written once.
export function groupSandboxes(rows) {
  const scopes = new Map();
  for (const row of rows || []) {
    if (!scopes.has(row.scope)) scopes.set(row.scope, { scope: row.scope, path: row.scope_path, sets: new Map() });
    const sets = scopes.get(row.scope).sets;
    const key = JSON.stringify([row.sandbox, !!row.enforced, row.runtime, row.lifetime, !!row.worktree_capable, row.readiness || null]);
    if (!sets.has(key)) sets.set(key, []);
    sets.get(key).push(row);
  }
  return [...scopes.values()].map(({ scope, path, sets }) => ({ scope, path, sets: [...sets.values()] }));
}

/// What a set's sandbox means, said out: no sandbox is not a setting that is
/// merely empty, it is an agent with the run of this Mac.
function sandboxState(row) {
  if (!row.sandbox || row.sandbox === "none") {
    return stat("warn", "No sandbox") + ` <span class="sub">runs on this Mac without limits</span>`;
  }
  return stat(row.enforced ? "ok" : "warn", row.sandbox) + sandboxTag(row) + readinessTag(row);
}

/// One table, one line per set of agents that share a scope's setting.
function sandboxTable(key, sets, head, cells, empty = "None.") {
  if (!sets.length) return `<div class="empty">${empty}</div>`;
  return `${filterField(key, sets.length)}<table class="sb-table"><thead><tr><th>Scope</th><th>Agents</th>${head}</tr></thead>
    <tbody>${sets.map((rows) => `<tr>
      <td data-label="Scope">${scopeLink(rows[0].scope)}</td>
      <td data-label="Agents">${rows.map((r) => `<span class="sb-agent">${agentLink(r.scope, r.agent)}${r.harness !== r.agent ? ` <span class="sub">${esc(r.harness)}</span>` : ""} ${dateBadges({ scope: r.scope, agent: r.agent })}</span>`).join(" ")}</td>
      ${cells(rows[0], rows)}
    </tr>`).join("")}</tbody></table>`;
}

const howText = (row) => `${row.runtime} · ${row.lifetime} · ${row.worktree_capable ? "own worktree possible" : "no worktree"}`;
const how = (row, rows = [row]) => `<td data-label="Runtime" class="sub">${[...new Set(rows.map(howText))].map(esc).join("<br>")}</td>`;

export const sandboxTabs = pageTabs(["sandboxed", "unsandboxed", "evidence"], "Sandboxes");

export function renderSandboxes() {
  // True whether or not the fetch worked, so an error goes in an element of
  // its own rather than over the top of it.
  pageHelp("sandboxes", `<p>${esc(
      "A row with no sandbox runs on this Mac, in this folder, with no limits. “openshell” is enforced: each task run " +
      "starts inside its own NVIDIA OpenShell sandbox under the policy the scope's config declares, and fails rather than " +
      "start on the host. “docker” and “srt” are still declared only — they change nothing about how the agent starts.")}</p>`);
  const failed = $("sandboxes-error");
  if (failed) {
    failed.textContent = state.environmentError || "";
    failed.hidden = !state.environmentError;
  }
  const body = $("sandboxes");
  if (!body) return;
  const rows = state.environmentError ? [] : visibleSandboxes(state.environment && state.environment.sandboxes);
  const sets = groupSandboxes(rows).flatMap((group) => group.sets);
  const off = (set) => !set[0].sandbox || set[0].sandbox === "none";
  const on = sets.filter((set) => !off(set));
  // Without a sandbox there is no setting to tell sets apart: a row a scope (#415).
  const byScope = new Map();
  for (const row of sets.filter(off).flat()) byScope.set(row.scope, [...(byScope.get(row.scope) || []), row]);
  const unlimited = [...byScope.values()];
  const judged = on.filter((set) => set[0].readiness);
  const agents = (list) => list.reduce((n, set) => n + set.length, 0);
  const panel = (id, html) => `<div class="tab-panel${sandboxTabs.current === id ? "" : " tab-off"}" data-panel="${id}">${html}</div>`;
  body.innerHTML = rows.length ? [
    panel("sandboxed", sandboxTable("sandboxed", on, "<th>Sandbox</th><th>Runtime</th>",
      (row) => `<td data-label="Sandbox">${sandboxState(row)}</td>${how(row)}`,
      `No agent here has a sandbox: all ${agents(unlimited)} run on this Mac without limits.`)),
    panel("unsandboxed", unlimited.length
      ? `<p class="sub">These run on this Mac without limits.</p>${sandboxTable("unsandboxed", unlimited, "<th>Runtime</th>", how)}`
      : `<div class="empty">Every agent here has a sandbox declared.</div>`),
    panel("evidence", judged.length
      ? sandboxTable("evidence", judged, "<th>Readiness</th>",
        (row) => `<td data-label="Readiness">${readinessTag(row)}${readinessDetail(row.readiness)}</td>`)
      : `<div class="empty">No sandbox prerequisite has been judged here.</div>`),
  ].join("") : "";
  applyFilters(body);
  sandboxTabs.apply($("sandboxes-tabs"), [
    { id: "sandboxed", label: "Sandboxed", count: agents(on), els: [body.querySelector?.('[data-panel="sandboxed"]')] },
    { id: "unsandboxed", label: "Not sandboxed", count: agents(unlimited), els: [body.querySelector?.('[data-panel="unsandboxed"]')] },
    { id: "evidence", label: "Evidence", count: judged.length, els: [body.querySelector?.('[data-panel="evidence"]')] },
  ]);
  const empty = $("noSandboxes");
  if (empty) empty.hidden = rows.length !== 0 || !!state.environmentError;
}

/// The one fetch behind both tabs. Sets `state.environment` (or
/// `state.environmentError`, never both) and nothing else -- app.js renders
/// both views from whichever it finds, in `refreshEnvironment`.
export async function loadEnvironment() {
  const buttons = [$("environment-refresh"), $("secrets-refresh")].filter(Boolean);
  for (const b of buttons) b.disabled = true;
  try {
    state.environment = await api("/api/environment");
    state.environmentError = null;
  } catch (error) {
    state.environment = null;
    state.environmentError = error.message;
  } finally {
    for (const b of buttons) b.disabled = false;
  }
}
