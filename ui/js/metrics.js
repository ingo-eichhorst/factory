//! The L5 Improvement Metrics tab (`#333`): every metric the selected scope
//! is measured by -- its value or `None` and why, how fresh it is against the
//! strictest consumer's `max_age`, where it comes from, and every policy
//! control, quality scenario and key result that reads it, with each one's
//! own verdict. `metrics-model.js` holds every pure shaping function this
//! file draws from; this file only fetches, draws and wires clicks.
//!
//! No poll: one `GET /api/metrics?scope=` per load, recomputed fresh by the
//! daemon (a service-backed source is asked once per load, never cached),
//! and `app.js` refetches when the rail selection changes.

import { $, api, esc, state } from "./core.js";
import { routeHref } from "./scopes.js";
import { timeText } from "./ui.js";
import {
  betterLabel,
  consumerBounds,
  consumerName,
  consumerSummary,
  countLine,
  dependencyTarget,
  filterRows,
  formatValue,
  freshnessClass,
  freshnessLabel,
  listingScope,
  metricsUrl,
  shapeRows,
  sourceCell,
  statusLabel,
} from "./metrics-model.js";

let asked = 0;
let answer = null;
let failure = null;
let listed = null;
let query = "";
/// Metrics whose consumers a person has unfolded, so a redraw keeps them so.
const openRows = new Set();

export async function loadMetrics() {
  const mine = ++asked;
  const scope = listingScope(state.scope, state.scopes, state.root);
  listed = scope;
  if (!scope) {
    answer = null;
    failure = null;
    renderMetrics();
    return;
  }
  try {
    const got = await api(metricsUrl(scope));
    if (mine !== asked) return;
    answer = got;
    failure = null;
  } catch (e) {
    if (mine !== asked) return;
    answer = null;
    failure = e.message;
  }
  renderMetrics();
}

export function wireMetrics() {
  const refresh = $("metrics-refresh");
  if (refresh) refresh.onclick = () => void loadMetrics();
  const q = $("metrics-query");
  if (q) q.oninput = () => { query = q.value; renderMetrics(); };
}

function chip(cls, label) {
  return `<span class="badge s-${esc(cls)}">${esc(label)}</span>`;
}

function sourceHtml(source) {
  const cell = sourceCell(source);
  const target = dependencyTarget(source);
  const label = target
    ? `<a href="${esc(routeHref(target.scope, "dependencies"))}" data-dep-scope="${esc(target.scope)}" data-dep-service="${esc(target.service)}">${esc(cell.label)}</a>`
    : esc(cell.label);
  // Only a refusal is worth a line of its own; an address or a path is not.
  const why = cell.bad && cell.detail ? `<div class="sub">${esc(cell.detail)}</div>` : "";
  return `<div class="${cell.bad ? "bad" : ""}" title="${esc(cell.detail || "")}">${label}</div>${why}`;
}

/// Who reads the metric, folded to their verdicts.
function consumersHtml(row) {
  const { consumers } = row;
  if (!consumers.length) return `<span class="sub">declared by the scope; nothing reads it yet</span>`;
  const items = consumers
    .map((c) => {
      const bounds = consumerBounds(c);
      const why = (c.reasons || []).join("; ");
      return `<li title="${esc(why)}">${chip(c.status, statusLabel(c.status))} <span>${esc(consumerName(c))}${bounds ? ` <span class="sub">${esc(bounds)}</span>` : ""}</span></li>`;
    })
    .join("");
  const summary = consumerSummary(consumers).map((s) => chip(s.status, s.text)).join(" ");
  return `<details class="metric-used" data-metric="${esc(row.id)}"${openRows.has(row.id) ? " open" : ""}><summary>${summary}</summary><ul>${items}</ul></details>`;
}

/// One short line: a badge only when the value is not simply current, then how
/// old it is. The limit and the exact time are the tooltip.
function freshnessHtml(row) {
  const loud = row.freshness === "stale" || row.freshness === "no_data"
    ? `${chip(freshnessClass(row.freshness), freshnessLabel(row.freshness))} ` : "";
  const tip = [freshnessLabel(row.freshness), row.maxAge ? `max_age ${row.maxAge}` : "", row.asOf ? `as of ${row.asOf}` : ""].filter(Boolean).join(" · ");
  return `<div class="metric-fresh" title="${esc(tip)}">${loud}${row.asOf ? timeText(row.asOf, { relative: true }) : ""}</div>`;
}

function rowHtml(row) {
  const value = formatValue(row.value, row.unit);
  // A refused source already explains itself under Source.
  const why = row.value === null && row.reason && row.reason !== row.source?.reason ? row.reason : "";
  const better = row.better ? `<span class="metric-better" title="${esc(betterLabel(row.better))}">${row.better === "higher" ? "↑" : "↓"}</span>` : "";
  return `<tr>
    <td class="metric-name"><span class="title" title="${esc(row.id)}">${esc(row.title)}</span></td>
    <td class="metric-value"><span class="metric-figure${row.value === null ? " none" : ""}">${esc(value)}</span> ${better}${why ? `<div class="sub">${esc(why)}</div>` : ""}</td>
    <td>${freshnessHtml(row)}</td>
    <td class="metric-source">${sourceHtml(row.source)}</td>
    <td class="metric-consumers">${consumersHtml(row)}</td>
  </tr>`;
}

export function renderMetrics() {
  const note = $("metrics-note");
  const error = $("metrics-error");
  const body = $("metrics-rows");
  const empty = $("metrics-empty");
  const count = $("metrics-count");
  const findings = $("metrics-findings");
  if (!body) return;
  if (error) {
    error.textContent = failure || "";
    error.hidden = !failure;
  }
  if (!listed) {
    if (note) note.textContent = "No scope sits on the instance root. Select one scope in the rail.";
    body.innerHTML = "";
    if (count) count.textContent = "";
    if (empty) empty.hidden = true;
    if (findings) findings.innerHTML = "";
    return;
  }
  if (note) {
    // Key results are the instance root's own, so only its listing has them.
    const atRoot = listed === listingScope(null, state.scopes, state.root);
    note.textContent = `Scope ${listed} and everything below it: what its applicable controls, bound quality scenarios${atRoot ? ", current key results" : ""} and its own declarations read.`;
  }
  const rows = filterRows(shapeRows(answer), query);
  if (count) count.textContent = answer ? countLine(rows) : "";
  body.innerHTML = rows.map(rowHtml).join("");
  if (empty) empty.hidden = !answer || rows.length !== 0;
  if (findings) {
    const list = answer?.findings || [];
    findings.innerHTML = list.length
      ? `<h3 class="dep-heading">scope.metrics findings</h3>${list
          .map((f) => `<div class="env-note bad"><code>${esc(f.subject)}</code> ${esc(f.detail)}</div>`)
          .join("")}`
      : "";
  }
  for (const d of body.querySelectorAll("details[data-metric]")) {
    d.ontoggle = () => { if (d.open) openRows.add(d.dataset.metric); else openRows.delete(d.dataset.metric); };
  }
  for (const link of body.querySelectorAll("a[data-dep-service]")) {
    link.onclick = () => {
      state.dependenciesSegment = "services";
      state.dependenciesFocus = link.dataset.depService;
    };
  }
}
