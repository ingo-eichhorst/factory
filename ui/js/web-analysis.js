//! Operations' Web analysis (#431): who visits the public sites. One answer
//! from `/api/web-analysis` holds every site's daily totals; the range, the
//! site and every ranking are cut from it here, so changing them asks nothing.
//!
//! It replaces counter.dev and shows what its dashboard showed, except screen
//! sizes: reading those queries the visitor's device, which needs consent.
//! Pages and referring hosts are text a visitor sent: always through `esc`.

import { $, api, esc, state } from "./core.js";
import { narrow, num, onMore, paged, scopeLink, setHtml, timeText, toast } from "./ui.js";
import { formatDay } from "./ui-model.js";
import { closeModal, dropModal, scrim } from "./modal.js";
import {
  CONFIG_SNIPPET,
  RANGES,
  agreeing,
  borrowed,
  bounds,
  columns,
  comparisonRows,
  connection,
  countryName,
  csv,
  earlier,
  hours,
  inside,
  origins,
  percentText,
  problems,
  rangeOf,
  ranked,
  siteRows,
  snippet,
  sourceName,
  today,
  total,
  totals,
  trendText,
  weekdays,
} from "./web-analysis-model.js";

let asked = 0;
let answer = null;  // { scope, report } or { scope, error }
let chosen = null;  // the picked site's name
let range = "30d";
let custom = {};

export async function loadWebAnalysis() {
  const mine = ++asked;
  const scope = state.scope;
  let next;
  try {
    const query = scope ? `?scope=${encodeURIComponent(scope)}` : "";
    next = { scope, report: (await api(`/api/web-analysis${query}`)).report };
  } catch (error) {
    next = { scope, error: error.message };
  }
  if (mine !== asked) return;
  answer = next;
  renderWebAnalysis();
}

function current() {
  const rows = siteRows(answer?.report);
  const row = rows.find((r) => r.site === chosen) || rows[0] || null;
  return { rows, row };
}

const siteKey = (row) => `${row.scope} ${row.site}`;

const monthText = (key) => new Intl.DateTimeFormat("en", { month: "short", year: "numeric", timeZone: "UTC" }).format(new Date(`${key}-01T00:00:00Z`));
const keyText = (key) => (key.length === 7 ? monthText(key) : formatDay(`${key}T12:00:00Z`));

// ------------------------------------------------------------------ pieces

function head({ rows, row }, day, now) {
  const picker = rows.length > 1
    ? `<label class="wa-site">Site <select id="wa-site">${rows.map((r) => `<option${r === row ? " selected" : ""}>${esc(r.site)}</option>`).join("")}</select></label>`
    : `<b class="wa-site">${esc(row.site)}</b>`;
  const link = connection(row, now.getTime());
  const known = bounds(row.days, day);
  const field = (end) => `<input type="date" id="wa-${end}" min="${esc(known.min)}" max="${known.max}" value="${esc(custom[end] ? inside(custom[end], known) : "")}">`;
  const own = range === "custom" ? `<label>From ${field("from")}</label>
    <label>to ${field("to")}</label><span>counted since ${esc(keyText(known.min))}</span>` : "";
  return `<div class="wa-head">${picker}
      <span class="stat" data-tone="${link.tone}"><i></i>${esc(link.text)}</span>
      <span class="sub">${scopeLink(row.scope)}${row.generated_at ? ` · as of ${timeText(row.generated_at)}` : ""}</span>
      <span class="sp"></span>
      <button type="button" class="btn" data-wa="csv">Download CSV</button>
      <button type="button" class="btn" data-wa="code">Tracking code</button></div>
    <div class="wa-range"><span class="seg" role="group" aria-label="Period">${RANGES.map(([id, label]) => `<button type="button" data-range="${id}" aria-pressed="${id === range}" class="${id === range ? "on" : ""}">${label}</button>`).join("")}</span>${own}</div>`;
}

function figures(sums, row, previous, old) {
  const one = (field, label, hint) => {
    const n = total(sums, field);
    // Visits of days without visitors: their sum would read as next to nobody.
    if (old && field === "visitors") return `<div class="wa-fig"><dt title="${esc(hint)}">${label}</dt><dd>${old.since ? num(n) : "—"}</dd>
      <span class="sub">${old.since ? `only since ${esc(keyText(old.since))}` : "not known"}</span></div>`;
    const trend = trendText(n, earlier(row, previous, field));
    return `<div class="wa-fig"><dt title="${esc(hint)}">${label}</dt><dd>${num(n)}</dd>${trend ? `<span class="sub">${esc(trend)} against the period before</span>` : ""}</div>`;
  };
  return `<dl class="wa-figs">${one("visits", "Visits", "Arrivals from another site, or from none, that stayed 4.5 seconds")}
    ${one("visitors", "Visitors", "Different visitors, counted once a day: over several days a returning visitor counts once for each")}
    ${one("views", "Page views", "Every page load")}</dl>`;
}

/// Thin columns on one axis: `{ n, label, words }` each, `n: null` where nothing
/// was counted yet. The whole column is the hover target, its numbers in
/// `title`; a table next to it says the same.
export function plot(cols, title, labels) {
  const top = Math.max(1, ...cols.map((c) => c.n));
  const half = top >= 4 ? Math.round(top / 2) : null;
  const every = Math.max(1, Math.ceil(cols.length / (narrow() ? Math.ceil(labels / 2) : labels)));
  return `<div class="ops-plot-row"><div class="ops-yaxis"><span style="top:0">${num(top)}</span>${half ? `<span style="top:${100 - (half / top) * 100}%">${num(half)}</span>` : ""}<span style="top:100%">0</span></div>
      <div class="wa-plot" role="img" aria-label="${esc(title)}; the numbers are in the table below">
        ${cols.map((c) => `<span class="wa-col${c.n === null ? " off" : ""}" title="${esc(c.words)}"><i style="height:${(c.n / top) * 100}%"></i></span>`).join("")}</div></div>
    <div class="ops-xaxis">${cols.map((c, i) => (i % every ? "" : `<span style="left:${((i + 0.5) / cols.length) * 100}%">${esc(c.label)}</span>`)).join("")}</div>`;
}

export const asTable = (headings, rows) => `<details class="ops-table"><summary>As a table</summary><div class="ops-tscroll"><table><thead><tr>${headings.map((h) => `<th>${h}</th>`).join("")}</tr></thead>
      <tbody>${rows.map((r) => `<tr>${r.map((c) => `<td>${esc(c)}</td>`).join("")}</tr>`).join("")}</tbody></table></div></details>`;

/// Visits per day, or per month over a long range. Visits without a visitor
/// come from a service that did not count visitors.
function chart(cols) {
  const visitors = (c) => (c.visits && !c.visitors ? "—" : num(c.visitors));
  const unit = cols[0]?.key.length === 7 ? "Month" : "Day";
  const title = `Visits per ${unit.toLowerCase()}`;
  return `<h4>${title}</h4>${plot(cols.map((c) => ({ n: c.visits, label: keyText(c.key),
    words: `${keyText(c.key)}: ${c.visits} visits, ${visitors(c)} visitors, ${c.views} page views` })), title, 8)}
    ${asTable([unit, "Visits", "Visitors", "Page views"], [...cols].reverse().map((c) => [keyText(c.key), num(c.visits), visitors(c), num(c.views)]))}`;
}

function hourChart(rows) {
  return `<div class="wa-hours"><h4>Visits by hour</h4>${plot(rows.map((r) => ({ n: r.count, label: r.label, words: `${r.label}: ${r.count} visits, ${percentText(r.share)}` })), "Visits by hour of the day", 8)}
    ${asTable(["Hour", "Visits"], rows.map((r) => [r.label, num(r.count)]))}</div>`;
}

/// One ranking: label, a bar for the share, the count and the share itself.
export function list(id, title, rows, { link, note, all = false } = {}) {
  const most = Math.max(...rows.map((r) => r.count), 1);
  const { rows: shown, more } = all ? { rows, more: "" } : paged(`wa-${id}`, rows, 8);
  const body = shown.map((r) => {
    const label = link ? link(r) : esc(r.label);
    return `<li title="${esc(`${r.label}: ${r.count}, ${percentText(r.share)}`)}"><span class="wa-l">${label}</span><span class="wa-n">${num(r.count)}<small>${percentText(r.share)}</small></span><i style="width:${(r.count / most) * 100}%"></i></li>`;
  }).join("");
  return `<div class="wa-list"><h4>${esc(title)}</h4>${rows.some((r) => r.count) ? `<ul>${body}</ul>${more}` : `<p class="sub">None in this period.</p>`}${note ? `<p class="sub">${esc(note)}</p>` : ""}</div>`;
}

function latest(row) {
  if (!row.recent.length) return "";
  const { rows, more } = paged("wa-recent", row.recent, 10);
  return `<div class="wa-wide"><h4>Latest visits <span class="sub">the last ${row.recent.length}, whatever the period</span></h4>
    <div class="ops-tscroll"><table><thead><tr><th>Date</th><th>Time</th><th>From</th><th>Country</th><th>Device</th><th>Platform</th></tr></thead><tbody>${rows.map((v) => `<tr>
      <td class="bk-nowrap">${esc(formatDay(`${v.day}T12:00:00Z`))}</td><td class="mono">${esc(v.time)}</td><td>${v.ref ? esc(sourceName(v.ref)) : "direct"}</td>
      <td>${v.country ? esc(countryName(v.country)) : "—"}</td><td>${esc(v.device || "—")}</td><td>${esc(v.platform || "—")}</td></tr>`).join("")}</tbody></table></div>${more}</div>`;
}

function comparison(row) {
  if (!row.comparison) return "";
  const rows = comparisonRows(row.comparison);
  const same = agreeing(rows);
  const service = row.comparison.with || "the other service";
  let said = "No full day has been counted by both yet.";
  if (rows.length) said = same ? `The last ${same} full ${same === 1 ? "day agrees" : "days agree"}.` : "The last full day does not agree.";
  return `<div class="wa-wide"><h4>Compared with ${esc(service)}</h4>
    <p>${esc(said)} <span class="sub">A day agrees when visits differ by no more than 10 %, or by two on a quiet day.</span></p>
    ${rows.length ? `<div class="ops-tscroll"><table><thead><tr><th>Day</th><th>Visits here</th><th>Visits at ${esc(service)}</th><th>Page views here / there</th><th></th></tr></thead><tbody>${rows.slice(0, 14).map((r) => `<tr>
      <td>${esc(formatDay(`${r.day}T12:00:00Z`))}</td><td>${num(r.ours)}</td><td>${num(r.theirs)}</td><td>${r.views ? `${num(r.views[0])} / ${num(r.views[1])}` : "—"}</td>
      <td><span class="stat" data-tone="${r.agrees ? "ok" : "warn"}"><i></i>${r.agrees ? "agrees" : "differs"}</span></td></tr>`).join("")}</tbody></table></div>` : ""}</div>`;
}

function skippedText(sums) {
  const n = (word) => Object.entries(sums.skipped || {}).filter(([k]) => k.startsWith(word)).reduce((a, [, c]) => a + c, 0);
  const parts = [[n("bot"), "from bots"], [n("objection"), "from browsers that object to being counted"]].filter(([c]) => c);
  return parts.length ? `Left out in this period: ${parts.map(([c, what]) => `${c} requests ${what}`).join(", ")}.` : "";
}

const empty = () => `<div class="empty"><p>No scope here declares a file with visitor totals.</p>
  <p class="sub">A collector on a public server counts the visits (<code>examples/web-analysis</code>), the scope's own tooling fetches the totals, and Factory reads the file.</p><pre>${esc(CONFIG_SNIPPET)}</pre></div>`;

// -------------------------------------------------------------------- the view

export function webAnalysisHTML(now = new Date()) {
  if (!answer) return `<p class="sub" role="status">Loading visits…</p>`;
  if (answer.error) return `<p class="env-note bad" role="status">${esc(answer.error)}</p>`;
  const failed = problems(answer.report).map((p) => `<p class="env-note bad">${scopeLink(p.scope)}: ${esc(p.reason)}</p>`).join("");
  const found = current();
  const { row } = found;
  if (!row) return failed || empty();
  const day = today(row.zone, now);
  return `${failed}<section class="bk-section wa">${head(found, day, now)}<div id="wa-cut" data-of="${esc(siteKey(row))}">${cutHTML(row, day)}</div></section>`;
}

/// Everything below the period, which is all a date changes.
function cutHTML(row, day) {
  const cut = rangeOf(range, day, row.days, custom);
  const sums = totals(row.days, cut.from, cut.to);
  const old = borrowed(row.history, cut.from, cut.to);
  const page = (r) => `<a class="ref" href="${esc(`https://${row.site}${r.value.startsWith("/") ? r.value : "/"}`)}" target="_blank" rel="noopener noreferrer">${esc(r.label)}</a>`;
  const skipped = skippedText(sums);
  return `${figures(sums, row, cut.previous, old)}
    ${old ? `<p class="sub">Up to ${esc(keyText(old.to))} these are the numbers of ${esc(old.source)}, which did not count visitors.</p>` : ""}
    ${chart(columns(row.days, cut.from, cut.to))}
    <div class="wa-grid">
      ${list("origins", "How visitors arrived", origins(sums), { all: true })}
      ${list("ref", "Sources", ranked(sums, "ref", sourceName))}
      ${list("country", "Countries", ranked(sums, "country", countryName))}
      ${list("page", "Pages by views", ranked(sums, "page"), { link: page })}
      ${list("loc", "Entry pages", ranked(sums, "loc"), { link: page })}
      ${list("lang", "Languages", ranked(sums, "lang"))}
      ${list("device", "Devices", ranked(sums, "device"))}
      ${list("platform", "Platforms", ranked(sums, "platform"))}
      ${list("browser", "Browsers", ranked(sums, "browser"))}
      ${list("weekday", "Visits by weekday", weekdays(row.days, cut.from, cut.to), { all: true })}
      ${hourChart(hours(sums))}
    </div>
    ${latest(row)}${comparison(row)}${skipped ? `<p class="sub">${esc(skipped)}</p>` : ""}`;
}

/// What the dates cut, drawn on its own: a date field that is drawn again forgets
/// the digits typed so far. Null unless the page is this site's.
function cutElement(row) {
  const el = $("wa-cut");
  return row && el?.dataset.of === siteKey(row) ? el : null;
}

function renderCut() {
  const { row } = current();
  if (row) setHtml(cutElement(row), cutHTML(row, today(row.zone)));
}

/// `setHtml` leaves a field alone while it has the focus. Half a date, or one
/// outside the known days, stays after that as well.
export function renderWebAnalysis(options) {
  const host = $("web-analysis");
  if (!host) return;
  const unfinished = range === "custom" && !options?.force && cutElement(current().row) && host.querySelector("input[type=date]:invalid");
  if (!unfinished) setHtml(host, webAnalysisHTML(), options);
  renderCut();
}

function download(row) {
  const cut = rangeOf(range, today(row.zone), row.days, custom);
  const url = URL.createObjectURL(new Blob([csv(row.days, cut.from, cut.to)], { type: "text/csv;charset=utf-8" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = `${row.site}_${cut.from}_${cut.to}.csv`;
  a.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

function trackingCode(row) {
  const code = snippet(row.collector || "https://COLLECTOR");
  dropModal();
  scrim(`<header><h2>Tracking code</h2><button class="x" id="wa-code-close" aria-label="Close">×</button></header>
    <div class="body"><p>Put this into every page that should be counted. It stores nothing in the browser.</p><pre class="wa-code">${esc(code)}</pre>
    <p class="sub">The collector counts only the sites it is told to. Add a new site to <code>WEB_ANALYSIS_SITES</code> on its server, and describe the count in the site's privacy notice first.</p>
    <button type="button" class="btn primary" id="wa-code-copy">Copy</button></div>`);
  $("wa-code-close").onclick = closeModal;
  $("wa-code-copy").onclick = async () => {
    try { await navigator.clipboard.writeText(code); toast("Copied", "ok"); }
    catch { toast("The browser did not allow copying. Select the text instead.", "warn"); }
  };
}

export function wireWebAnalysis() {
  const host = $("web-analysis");
  if (!host?.addEventListener) return;
  onMore(host, () => renderWebAnalysis());
  host.addEventListener("click", (e) => {
    const pick = e.target.closest?.("[data-range]");
    const act = e.target.closest?.("[data-wa]");
    const { row } = current();
    if (pick) { range = pick.dataset.range; renderWebAnalysis(); }
    else if (act && row) (act.dataset.wa === "csv" ? download : trackingCode)(row);
  });
  host.addEventListener("change", (e) => {
    const end = { "wa-from": "from", "wa-to": "to" }[e.target.id];
    if (e.target.id === "wa-site") {
      chosen = e.target.value;
      renderWebAnalysis({ force: true });
    } else if (end && e.target.validity.valid) {
      // Chrome sends this for every digit: the year is 0002 before it is 2026, and
      // the 15th is the 1st before it. At that moment the field may not even have
      // the focus, because the cursor is on its way from the day to the month.
      custom = { ...custom, [end]: e.target.value };
      renderCut();
    }
  });
}
