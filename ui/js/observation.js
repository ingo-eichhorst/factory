//! L2 Environment, Agent observation (#468): every agent session on this host,
//! whose it is and what it does and uses. One answer from `/api/observe`; the
//! daemon puts it together, this only draws it.
//!
//! An open page is what makes the daemon ask sessions what they used and say
//! that something changed, so nothing is fetched while nobody looks.

import { $, api, esc, state } from "./core.js";
import { agentLink, applyFilters, filterField, pageTabs, relPath, scopeLink, setHtml, taskLink } from "./ui.js";
import {
  claimsText, costCell, countsText, modelCell, quotaCell, sandboxCell, sourceCell, stateCell, tokensCell,
} from "./observation-model.js";

export const observationTabs = pageTabs(["live", "unassigned"], "Agent observation");

let asked = 0;
let answer = null; // { report } or { error }

export async function loadObservation() {
  const mine = ++asked;
  const query = state.scope ? `?scope=${encodeURIComponent(state.scope)}` : "";
  let next;
  try {
    next = { report: (await api(`/api/observe${query}`)).report };
  } catch (error) {
    next = { error: error.message };
  }
  // A later question, for another scope perhaps, has its own answer.
  if (mine !== asked) return;
  answer = next;
  renderObservation();
}

const HEADS = { state: "State", model: "Model", tokens: "Tokens", cost: "Cost", quota: "Quota", source: "Said by" };
const figures = (row, at) => [
  ["state", stateCell(row, at)], ["model", modelCell(row)], ["tokens", tokensCell(row)], ["cost", costCell(row)],
  ["quota", quotaCell(row)],
];
const cell = ([what, html]) => `<td data-label="${HEADS[what]}">${html}</td>`;

function agentCell(row) {
  const name = row.instance > 1 ? `${row.agent} #${row.instance}` : row.agent;
  const hint = row.owner_from === "label"
    ? `<div class="sub" title="Factory has no record of this session. Any program on this host can write such a label.">by its label only</div>` : "";
  return `<strong>${agentLink(row.scope, row.agent, { label: name })}</strong><div class="sub">${scopeLink(row.scope)}</div>${hint}`;
}

function workCell(row) {
  if (row.task) return `${taskLink(row.task, row.run, { label: row.task_title, scope: row.scope })}<div class="sub">run <code>${esc(row.run.slice(0, 8))}</code></div>`;
  if (row.run) return `run <code>${esc(row.run.slice(0, 8))}</code>`;
  return `<span class="sub">${row.instance ? "standing agent" : "no run"}</span>`;
}

export function liveRow(row, at) {
  return `<tr><td>${agentCell(row)}</td><td data-label="Run">${workCell(row)}</td>${figures(row, at).map(cell).join("")}
    <td data-label="Sandbox">${sandboxCell(row)}</td>${cell(["source", sourceCell(row)])}</tr>`;
}

export function unassignedRow(row, at) {
  const claims = claimsText(row.claims);
  return `<tr><td><strong>${esc(row.harness || "no agent seen")}</strong><div class="sub"><code>${esc(row.handle)}</code></div>
      ${claims ? `<div class="sub" title="No agent by that name is declared here">says: ${esc(claims)}</div>` : ""}</td>
    <td data-label="Folder">${row.folder ? `<code>${relPath(row.folder)}</code>` : "—"}${row.scope ? `<div class="sub">in ${scopeLink(row.scope)}</div>` : ""}</td>
    ${figures(row, at).map(cell).join("")}${cell(["source", sourceCell(row)])}</tr>`;
}

const table = (key, heads, rows) => `${filterField(key, rows.length)}<table class="stack"><thead><tr>${heads.map((h) => `<th>${h}</th>`).join("")}</tr></thead>
  <tbody>${rows.join("")}</tbody></table>`;

/// The two lists and what they cannot say, as markup.
export function observationHTML(report) {
  const figureHeads = ["state", "model", "tokens", "cost", "quota"].map((what) => HEADS[what]);
  const live = report.live.length
    ? table("observation-live", ["Agent", "Run", ...figureHeads, "Sandbox", HEADS.source], report.live.map((row) => liveRow(row, report.at)))
    : `<div class="empty">No agent Factory knows has a session right now.</div>`;
  const unassigned = report.unassigned.length
    ? table("observation-unassigned", ["Session", "Folder", ...figureHeads, HEADS.source], report.unassigned.map((row) => unassignedRow(row, report.at)))
    : `<div class="empty">Every session seen belongs to an agent Factory knows.</div>`;
  const missing = (report.missing || []).map((m) => `<p class="env-note${m.what === "sessions" ? " warn" : ""}">${esc(m.why)}</p>`).join("");
  return { live, unassigned, missing };
}

export function renderObservation() {
  const error = $("observation-error");
  error.textContent = answer?.error || "";
  error.hidden = !answer?.error;
  const report = answer?.report;
  $("observation-counts").textContent = countsText(report);
  const html = report ? observationHTML(report) : { live: "", unassigned: "", missing: "" };
  for (const part of ["live", "unassigned", "missing"]) setHtml($(`observation-${part}`), html[part]);
  applyFilters($("view-observation"));
  observationTabs.apply($("observation-tabs"), [
    { id: "live", label: "Live", count: report?.live.length, els: [$("observation-live")] },
    { id: "unassigned", label: "Unassigned", count: report?.unassigned.length, els: [$("observation-unassigned")] },
  ]);
}

export function wireObservation() {
  $("observation-refresh").onclick = loadObservation;
}
