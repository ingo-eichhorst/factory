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
import { accountsHTML } from "./accounts-model.js";
import { accessHTML } from "./agent-access-model.js";

export const observationTabs = pageTabs(["live", "unassigned", "access", "accounts"], "Agent observation");

/// The sections that are answered by themselves, while their tab is open, and
/// how old what each shows may be. For Access the daemon asks the sandboxes
/// that are up for their logs, and for Accounts an observer, which both take a
/// moment, so they are asked less often than the sessions.
const KEPT = 60_000;
const SECTIONS = {
  access: { asked: 0, held: null, html: (answer) => accessHTML(answer, accessShown) },
  accounts: { asked: 0, held: null, html: accountsHTML },
};
let accessShown = ""; // one assessment, or every row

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

/// The page's part of the address. Back and Forward change the tab without a
/// click, and a section is asked for only once it is open.
export const observationTail = observationTabs.tail({ write: () => [], read: (_, again) => { if (again) void loadSection(); } });

/// Ask for the section on screen, if it is one of them and what is there is
/// not fresh. `held` is { scope, when } with { report } or { error }.
export async function loadSection({ again = false } = {}) {
  const scope = state.scope || "";
  const name = observationTabs.current;
  const section = SECTIONS[name];
  if (!section) return;
  const { held } = section;
  if (!again && held?.scope === scope && Date.now() - held.when < KEPT) return;
  const mine = ++section.asked;
  // What is there stays until there is something newer, for the same scope.
  section.held = { ...(held?.scope === scope ? held : {}), scope, when: Date.now() };
  renderSection(name);
  let next;
  try {
    next = { report: (await api(`/api/observe/${name}${scope ? `?scope=${encodeURIComponent(scope)}` : ""}`)).report };
  } catch (error) {
    next = { error: error.message };
  }
  if (mine !== section.asked) return;
  section.held = { ...next, scope, when: Date.now() };
  renderSection(name);
}

function renderSection(name, options) {
  const { held, html } = SECTIONS[name];
  const element = $(`observation-${name}`);
  setHtml(element, html(held?.report || held?.error ? held : null), options);
  applyFilters(element);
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
    { id: "access", label: "Access", els: [$("observation-access")] },
    { id: "accounts", label: "Accounts", els: [$("observation-accounts")] },
  ]);
  void loadSection();
}

export function wireObservation() {
  $("observation-refresh").onclick = () => {
    void loadObservation();
    void loadSection({ again: true });
  };
  $("observation-tabs").addEventListener("ui-tab", () => void loadSection());
  $("observation-access").addEventListener("change", (event) => {
    if (event.target.id !== "access-assessment") return;
    accessShown = event.target.value;
    renderSection("access", { force: true }); // the picker itself is in it, and has the focus
  });
}
