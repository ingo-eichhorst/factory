//! Operations' Funnel: where visitors of a public site stop on the way to its
//! goal. It reads the answer Web analysis reads, `/api/web-analysis`; the
//! steps in it are written by the scope's own fetch (`funnel-model.js`).

import { $, api, esc, state } from "./core.js";
import { num, scopeLink, setHtml, timeText } from "./ui.js";
import { formatDay } from "./ui-model.js";
import { percentText, problems, today } from "./web-analysis-model.js";
import { FEW, FUNNEL_SNIPPET, PERIODS, funnelRows, funnelSteps, losses, overall } from "./funnel-model.js";

let asked = 0;
let answer = null;  // { report } or { error }
let chosen = null;  // the picked site's name
let length = 30;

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

/// "42 % of “Created an account”", or why there is no share.
function shareHTML(row) {
  if (!row.base) return "";
  if (!row.compared) return "not counted yet";
  const base = `“${esc(row.base.label)}”`;
  if (!row.compared.of) return `nobody at ${base} yet`;
  const said = row.share > 1 ? `more than at ${base}: some came here directly` : `<b>${percentText(row.share)}</b> of ${base}`;
  return `${said}${row.sharedSince ? ` since ${esc(dayText(row.sharedSince))}` : ""}`;
}

/// `trendText` says "3 before" where a percentage would be noise.
const trendSaid = (trend) => (trend.endsWith(" before") ? `${trend.slice(0, -7)} in the period before` : `${trend} against the period before`);

function step(row, most) {
  const since = row.since && row.since !== row.sharedSince ? `counted since ${dayText(row.since)}` : "";
  const share = shareHTML(row);
  const parts = row.parts.filter((p) => p.count).map((p) => `${esc(p.label)}: ${num(p.count)}`).join(" · ");
  return `<li class="fn-step${row.branch ? " branch" : ""}">
    <div class="fn-top"><span class="fn-l" title="${esc(row.hint)}">${esc(row.label)}</span><b class="fn-n">${num(row.count)}</b></div>
    <div class="fn-bar"><i style="width:${most ? (row.count / most) * 100 : 0}%"></i></div>
    <div class="fn-sub">${[share, parts].filter(Boolean).map((html) => `<span>${html}</span>`).join("")}${[since, row.trend && trendSaid(row.trend)].filter(Boolean).map((text) => `<span class="fn-note">${esc(text)}</span>`).join("")}</div></li>`;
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
  const rows = funnelSteps(row.funnel, day, length);
  const most = Math.max(...rows.map((r) => r.count));
  const picker = found.length > 1
    ? `<label class="wa-site">Site <select id="fn-site">${found.map((r) => `<option${r === row ? " selected" : ""}>${esc(r.site)}</option>`).join("")}</select></label>`
    : `<b class="wa-site">${esc(row.site)}</b>`;
  return `${failed}<section class="bk-section wa fn"><div class="wa-head">${picker}
      <span class="sub">${scopeLink(row.scope)}${row.generated_at ? ` · as of ${timeText(row.generated_at)}` : ""}</span><span class="sp"></span>
      <span class="seg" role="group" aria-label="Period">${PERIODS.map(([days, label]) => `<button type="button" data-days="${days}" aria-pressed="${days === length}" class="${days === length ? "on" : ""}">${label}</button>`).join("")}</span></div>
    ${verdict(rows, overall(row.funnel, day, length))}
    <ol class="fn-steps">${rows.map((r) => step(r, most)).join("")}</ol>
    ${row.funnel.note ? `<p class="sub">${esc(row.funnel.note)}</p>` : ""}</section>`;
}

export function renderFunnel(options) {
  const host = $("funnel");
  if (host) setHtml(host, funnelHTML(), options);
}

export function wireFunnel() {
  const host = $("funnel");
  if (!host?.addEventListener) return;
  host.addEventListener("click", (e) => {
    const pick = e.target.closest?.("[data-days]");
    if (pick) { length = Number(pick.dataset.days); renderFunnel(); }
  });
  host.addEventListener("change", (e) => {
    if (e.target.id === "fn-site") { chosen = e.target.value; renderFunnel({ force: true }); }
  });
}
