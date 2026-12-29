//! Operations' Funnel: where visitors of a public site stop on the way to its
//! goal, when they came to each step, and who they are. It reads the answer Web
//! analysis reads, `/api/web-analysis`; the steps in it are written by the
//! scope's own fetch (`funnel-model.js`).

import { $, api, esc, state } from "./core.js";
import { num, onMore, scopeLink, setHtml, timeText } from "./ui.js";
import { formatDay } from "./ui-model.js";
import { asTable, list, plot } from "./web-analysis.js";
import { addDays, countryName, origins, percentText, problems, ranked, sourceName, today, total, totals } from "./web-analysis-model.js";
import { FEW, FUNNEL_SNIPPET, PERIODS, chains, everyStep, funnelRows, funnelSteps, histograms, losses, overall, shape } from "./funnel-model.js";

let asked = 0;
let answer = null;  // { report } or { error }
let chosen = null;  // the picked site's name
let period = 30;    // days, or "every": since the day every step was counted

export async function loadFunnel() {
  const mine = ++asked;
  const scope = state.scope;
  let next;
  try {
    next = { report: (await api(`/api/web-analysis${scope ? `?scope=${encodeURIComponent(scope)}` : ""}`)).report };
  } catch (error) {
    next = { error: error.message };
  }
  if (mine !== asked) return;
  answer = next;
  renderFunnel();
}

const dayText = (day) => formatDay(`${day}T12:00:00Z`);

/// "42 % of the step before", or why there is no share. A step held against an
/// earlier one names it.
function shareHTML(row, before) {
  if (!row.base) return "";
  if (!row.compared) return "not counted yet";
  const base = row.base.id === before?.id ? "the step before" : `“${esc(row.base.label)}”`;
  const { of, n } = row.compared;
  if (!of) return `nobody at ${base} yet`;
  let said = `<b>${percentText(row.share)}</b> of ${base}`;
  if (row.share > 1) said = `more than at ${base}: some came here directly`;
  else if (of < FEW) said = `${num(n)} of ${num(of)} at ${base}`;
  return `${said}${row.sharedSince ? ` since ${esc(dayText(row.sharedSince))}` : ""}`;
}

/// `trendText` says "3 before" where a percentage would be noise.
const trendSaid = (trend) => (trend.endsWith(" before") ? `${trend.slice(0, -7)} in the period before` : `${trend} against the period before`);

/// One step: what it is, its piece of the funnel, its number. The piece narrows
/// to the width of the step after it. A branch does not repeat what the main
/// path says about the step it leaves from.
function stage(row, before, next) {
  const since = row.since && row.since !== row.sharedSince ? `counted since ${dayText(row.since)}` : "";
  const parts = row.repeated ? "" : row.parts.filter((p) => p.count).map((p) => `${esc(p.label)}: ${num(p.count)}`).join(" · ");
  const said = [before && shareHTML(row, before), parts].filter(Boolean).map((html) => `<span>${html}</span>`);
  const notes = [since, !row.repeated && row.trend && trendSaid(row.trend)].filter(Boolean).map((text) => `<span class="fn-note">${esc(text)}</span>`);
  const narrows = next && !(row.open && next.width === row.width);
  const [top, foot] = [row.width * 100, (next ? next.width : row.width) * 100];
  const taper = `${50 - top / 2},0 ${50 + top / 2},0 ${50 + foot / 2},10 ${50 - foot / 2},10`;
  return `<li class="fn-stage${row.open ? " open" : ""}">
    <div class="fn-what"><span class="fn-l" title="${esc(row.hint)}">${esc(row.label)}</span>
      <div class="fn-sub">${[...said, ...notes].join("")}</div></div>
    <div class="fn-shape" title="${esc(`${row.label}: ${row.count}`)}"><i style="width:${top}%"></i>${narrows ? `<svg viewBox="0 0 100 10" preserveAspectRatio="none" aria-hidden="true"><polygon points="${taper}"/></svg>` : ""}</div>
    <b class="fn-n">${num(row.count)}</b></li>`;
}

function funnelShape(chain, title, branch) {
  const rows = shape(chain);
  rows[0].repeated = branch;
  return `<div class="fn-funnel"><h4>${title}</h4><ol>${rows.map((r, i) => stage(r, rows[i - 1], rows[i + 1])).join("")}</ol>
    ${rows.some((r) => r.open) ? `<p class="sub">Dashed: not counted over the whole period, so its number is not drawn to scale.</p>` : ""}</div>`;
}

const funnels = (rows) => `<div class="fn-funnels">${chains(rows).map((chain, i) => funnelShape(chain, i
  ? `From “${esc(chain[0].label)}” to “${esc(chain.at(-1).label)}”` : `The way to “${esc(chain.at(-1).label)}”`, i > 0)).join("")}</div>`;

const monthText = (day) => new Intl.DateTimeFormat("en", { month: "short", year: "numeric", timeZone: "UTC" }).format(new Date(`${day}T00:00:00Z`));

/// A histogram per step over the same days, each on a scale of its own: a
/// thousand visitors would flatten three purchases.
function byTime(funnel, day, length) {
  const { unit, bins, steps } = histograms(funnel, day, length);
  const name = (b) => {
    if (unit === "month") return monthText(b.from);
    return b.from === b.to ? dayText(b.to) : `${dayText(b.from)} – ${dayText(b.to)}`;
  };
  const short = (b) => (unit === "month" ? monthText(b.from) : dayText(b.from));
  const one = (s) => {
    const all = s.counts.reduce((a, b) => a + b, 0);
    return `<div class="fn-hist"><h4 title="${esc(s.hint || s.label)}"><span>${esc(s.label)}</span><span class="sub">${num(all)}</span></h4>
      ${plot(bins.map((b, i) => ({ n: s.counts[i], label: short(b), words: `${name(b)}: ${s.counts[i] ?? "not counted yet"}` })), `${s.label} per ${unit}`, 3)}</div>`;
  };
  return `<h3>Per ${unit} <span class="sub">each step on its own scale${steps.some((s) => s.counts.includes(null)) ? "; grey: not counted yet" : ""}</span></h3>
    <div class="fn-hists">${steps.map(one).join("")}</div>
    ${asTable(["Period", ...steps.map((s) => esc(s.label))], bins.map((b, i) => [name(b), ...steps.map((s) => (s.counts[i] === null ? "—" : num(s.counts[i])))]).reverse())}`;
}

/// Who opened the site: the visit counter's totals over the same period.
function visitors(row, day, length) {
  const from = addDays(day, 1 - length);
  const first = Object.keys(row.days).sort()[0];
  const sums = totals(row.days, from, day);
  const visits = total(sums, "visits");
  const said = `${num(visits)} ${visits === 1 ? "visit" : "visits"}${first > from ? ` since ${dayText(first)}, when the count began` : ""}`;
  return `<h3>Where visitors come from <span class="sub">${esc(said)}</span></h3>
    <div class="wa-grid">${list("fn-origins", "How they arrived", origins(sums), { all: true })}
      ${list("fn-ref", "Sources", ranked(sums, "ref", sourceName))}
      ${list("fn-country", "Countries", ranked(sums, "country", countryName))}</div>
    <h3>What they use</h3>
    <div class="wa-grid">${list("fn-device", "Devices", ranked(sums, "device"))}
      ${list("fn-platform", "Platforms", ranked(sums, "platform"))}
      ${list("fn-browser", "Browsers", ranked(sums, "browser"))}</div>`;
}

function verdict(rows, whole) {
  const [loss, next] = losses(rows);
  const lines = [];
  const gone = (r) => `${num(r.compared.of - r.compared.n)} of ${num(r.compared.of)}`;
  if (loss) lines.push(`Most are lost before <b>${esc(loss.label)}</b>: ${gone(loss)} at “${esc(loss.base.label)}” do not get there.`);
  if (next) lines.push(`Then before <b>${esc(next.label)}</b>: ${gone(next)}.`);
  if (!loss) lines.push(`Too few visitors yet to say where most are lost: a step needs at least ${FEW}.`);
  if (whole?.of) lines.push(`From “${esc(whole.from)}” to “${esc(whole.to)}”: ${num(whole.n)} of ${num(whole.of)} since ${esc(dayText(whole.start))}.`);
  return `<p class="fn-verdict">${lines.join(" ")}</p>`;
}

const empty = () => `<div class="empty"><p>No site here has a funnel.</p>
  <p class="sub">The scope's own tooling writes the steps on the way to the site's goal, with a number per day, into the file it writes for Web analysis.</p><pre>${esc(FUNNEL_SNIPPET)}</pre></div>`;

export function funnelHTML(now = new Date()) {
  if (!answer) return `<p class="sub" role="status">Loading the funnel…</p>`;
  if (answer.error) return `<p class="env-note bad" role="status">${esc(answer.error)}</p>`;
  const failed = problems(answer.report).map((p) => `<p class="env-note bad">${scopeLink(p.scope)}: ${esc(p.reason)}</p>`).join("");
  const found = funnelRows(answer.report);
  const row = found.find((r) => r.site === chosen) || found[0];
  if (!row) return failed || empty();
  const day = today(row.zone, now);
  const every = everyStep(row.funnel, day);
  const length = period === "every" ? every?.length || 30 : period;
  const rows = funnelSteps(row.funnel, day, length);
  const periods = every && every.length < 365 ? [["every", `Since ${dayText(every.start)}`, "The first day every step was counted"], ...PERIODS] : PERIODS;
  const pressed = periods.some(([id]) => id === period) ? period : length;
  const picker = found.length > 1
    ? `<label class="wa-site">Site <select id="fn-site">${found.map((r) => `<option${r === row ? " selected" : ""}>${esc(r.site)}</option>`).join("")}</select></label>`
    : `<b class="wa-site">${esc(row.site)}</b>`;
  return `${failed}<section class="bk-section wa fn"><div class="wa-head">${picker}
      <span class="sub">${scopeLink(row.scope)}${row.generated_at ? ` · as of ${timeText(row.generated_at)}` : ""}</span><span class="sp"></span>
      <span class="seg" role="group" aria-label="Period">${periods.map(([days, label, hint = ""]) => `<button type="button" data-days="${days}" title="${esc(hint)}" aria-pressed="${days === pressed}" class="${days === pressed ? "on" : ""}">${esc(label)}</button>`).join("")}</span></div>
    ${verdict(rows, overall(row.funnel, day, length))}
    ${funnels(rows)}
    ${row.funnel.note ? `<p class="sub">${esc(row.funnel.note)}</p>` : ""}
    ${byTime(row.funnel, day, length)}
    ${visitors(row, day, length)}</section>`;
}

export function renderFunnel(options) {
  const host = $("funnel");
  if (host) setHtml(host, funnelHTML(), options);
}

export function wireFunnel() {
  const host = $("funnel");
  if (!host?.addEventListener) return;
  onMore(host, () => renderFunnel());
  host.addEventListener("click", (e) => {
    const pick = e.target.closest?.("[data-days]");
    if (pick) { period = Number(pick.dataset.days) || "every"; renderFunnel(); }
  });
  host.addEventListener("change", (e) => {
    if (e.target.id === "fn-site") { chosen = e.target.value; renderFunnel({ force: true }); }
  });
}
