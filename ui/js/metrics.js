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
import { fold, layerLink, onMore, paged, setHtml, timeText } from "./ui.js";
import { pageDetail } from "./detail.js";
import {
  betterLabel,
  consumerBounds,
  consumerKindLabel,
  consumerName,
  leadConsumers,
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
  sourceText,
  statusLabel,
} from "./metrics-model.js";

let asked = 0;
let answer = null;
let failure = null;
let listed = null;
let query = "";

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
  const view = $("view-metrics");
  if (view?.addEventListener) onMore(view, renderMetrics);
}

function chip(cls, label) {
  return `<span class="badge s-${esc(cls)}">${esc(label)}</span>`;
}

/// Where the number is measured, then the file or service that hands it over.
/// `full` is the overlay: the path, address or technical note is written out
/// there and only a tooltip in the list.
function sourceHtml(row, full = false) {
  const cell = sourceCell(row.source);
  const text = sourceText(row);
  const target = dependencyTarget(row.source);
  const label = target
    ? `<a href="${esc(routeHref(target.scope, "dependencies"))}" data-dep-scope="${esc(target.scope)}" data-dep-service="${esc(target.service)}">${esc(cell.label)}</a>`
    : esc(cell.label);
  const detail = text.how || cell.detail || "";
  const why = detail && (cell.bad || full) ? `<div class="sub">${esc(detail)}</div>` : "";
  const via = text.via ? `<div class="${cell.bad ? "bad" : text.from ? "sub" : ""}" title="${esc(detail)}">${text.from ? "via " : ""}${label}</div>` : "";
  return `${text.from ? `<div title="${esc(detail)}">${esc(text.from)}</div>` : ""}${via}${why}`;
}

/// A listed metric that nothing reads: a scope declared it, or Factory keeps
/// it of its own accord.
const unread = (row) => (row.source?.kind === "built_in" ? "nothing reads it yet" : "declared by the scope; nothing reads it yet");

/// Who reads the metric, by name and worst verdict first. What each holds it
/// to and why it says so is over the page, and so are the ones past the first
/// few.
export function consumersHtml(row) {
  if (!row.consumers.length) return `<span class="sub">${unread(row)}</span>`;
  const { lead, more } = leadConsumers(row.consumers);
  const items = lead.map((c) => {
    const where = [consumerKindLabel(c.kind), c.scope].filter(Boolean).join(" · ");
    return `<li title="${esc(consumerBounds(c))}">${chip(c.status, statusLabel(c.status))} <span>${consumerLink(c, c.id)}<div class="sub">${esc(where)}</div></span></li>`;
  }).join("");
  return `<ul class="metric-used">${items}</ul>${more ? layerLink(["metric", row.id], `${more} more`) : ""}`;
}

/// A reader, linked to where it is authored: a control and a key result open
/// over the page, a quality scenario is on its scope's Quality page (#415).
function consumerLink(c, name = consumerName(c)) {
  if (c.kind === "goal") return layerLink(["kr", c.id], name);
  if (c.kind === "policy" && c.scope) {
    const at = c.id.indexOf("/");
    return layerLink(["policy", c.scope, c.id.slice(0, at), c.id.slice(at + 1)], name);
  }
  if (c.kind === "quality" && c.scope) return `<a class="ref" href="${esc(routeHref(c.scope, "quality"))}">${esc(name)}</a>`;
  return esc(name);
}

export function consumerList(row) {
  if (!row.consumers.length) return `<p class="sub">${unread(row).replace(/^./, (c) => c.toUpperCase())}.</p>`;
  const items = row.consumers.map((c) => {
    const bounds = consumerBounds(c);
    const why = (c.reasons || []).join("; ");
    return `<li>${chip(c.status, statusLabel(c.status))} <span>${consumerLink(c)}${bounds ? ` <span class="sub">${esc(bounds)}</span>` : ""}${why ? `<div class="sub">${esc(why)}</div>` : ""}</span></li>`;
  }).join("");
  return `<ul class="metric-used">${items}</ul>`;
}

/// One metric over the page: its figure, what it measures, where it
/// comes from and every reader.
const metricOverlay = pageDetail("metric", "Metric", ([id], pane, view) => {
  if (!answer && !failure) { void loadMetrics(); return; }
  const row = shapeRows(answer).find((r) => r.id === id);
  view.head(esc(row?.title || id), `<code>${esc(id)}</code>`);
  if (!row) {
    setHtml(pane, `<p class="empty">${esc(failure || "No metric of this name is read here.")}</p>`);
    return;
  }
  setHtml(pane, `<p><span class="metric-figure${row.value === null ? " none" : ""}">${esc(formatValue(row.value, row.unit))}</span>${row.reason ? ` <span class="sub">${esc(row.reason)}</span>` : ""}</p>
    ${freshnessHtml(row)}
    ${row.description ? `<h3 class="m-h">What it measures</h3><p>${esc(row.description)}</p>` : ""}
    <h3 class="m-h">Where it comes from</h3>${sourceHtml(row, true)}
    <h3 class="m-h">Used by</h3>${consumerList(row)}`);
  wireServiceLinks(pane);
});

function wireServiceLinks(box) {
  for (const link of box.querySelectorAll?.("a[data-dep-service]") || []) {
    link.onclick = () => {
      state.dependenciesSegment = "services";
      state.dependenciesFocus = link.dataset.depService;
    };
  }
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
    <td class="metric-name">${layerLink(["metric", row.id], row.title)}${row.description ? `<div class="sub">${fold(row.description, 3, `metric:${row.id}`)}</div>` : ""}</td>
    <td class="metric-value"><span class="metric-figure${row.value === null ? " none" : ""}">${esc(value)}</span> ${better}${why ? `<div class="sub">${esc(why)}</div>` : ""}</td>
    <td>${freshnessHtml(row)}</td>
    <td class="metric-source">${sourceHtml(row)}</td>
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
    setHtml($("metrics-more"), "");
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
  const { rows: shown, more } = paged("metrics", rows);
  body.innerHTML = shown.map(rowHtml).join("");
  setHtml($("metrics-more"), more);
  if (empty) empty.hidden = !answer || rows.length !== 0;
  if (findings) {
    const list = answer?.findings || [];
    findings.innerHTML = list.length
      ? `<h3 class="dep-heading">scope.metrics findings</h3>${list
          .map((f) => `<div class="env-note bad"><code>${esc(f.subject)}</code> ${esc(f.detail)}</div>`)
          .join("")}`
      : "";
  }
  wireServiceLinks(body);
  metricOverlay.render();
}
