//! L6's authored limits and L4's spend, via HTTP. The limits are read-only
//! here; the one thing a person does is release a budget that holds (#471).
import { $, api, esc, state } from "./core.js";
import { GROUPS, budgetUrl, budgetCard, isIdle, spendRows, usd, uncertainty, burnDown } from "./budget-model.js";
import { spendWho } from "./usage-model.js";
import { pageHelp, promptDialog, timeText, toast, pageTabs, scopeLink } from "./ui.js";

let asked = 0;
let group = "scope";
let refreshTimer = null;

/// The scopes whose burn-down is open, so a refresh leaves them open.
const openCharts = new Set();

function chartHtml(raw, month) {
  const chart = burnDown(raw, month);
  return chart ? `<svg class="budget-burn" viewBox="0 0 ${chart.width} ${chart.height}" role="img" aria-label="Observed remaining budget by UTC run-start day versus a linear monthly plan"><polyline class="budget-plan" points="${chart.planned}"/><polyline class="budget-observed" points="${chart.points}"/></svg><p class="sub">Solid: observed remaining (floored at $0); dashed: linear plan.</p>` : "";
}

/// One scope, one row. A scope with no limit says so once: it has no
/// remainder or pace to be unknown about, so those are dashes (#403).
const findScope = (name) => state.scopes.some((s) => s.name === name);
export const budgetTabs = pageTabs(["limits", "spend"], "Budget");

function rowHtml(raw, month) {
  const c = budgetCard(raw);
  const state = c.assessment.state;
  const limited = c.monthly_usd != null;
  const chart = limited ? chartHtml(raw, month) : "";
  const open = openCharts.has(c.id);
  const mark = c.holdState?.tone === "held" ? '<span class="badge s-failed">Holds new runs</span>'
    : state === "over" ? '<span class="badge s-failed">Over limit</span>'
    : limited && state === "unknown" ? '<span class="badge s-blocked">Unknown</span>' : "";
  const bar = c.usedPercent == null ? "" : `<progress max="100" value="${c.usedPercent}" aria-label="Monthly budget used"></progress>`;
  const why = limited && state !== "within" && c.assessment.reason ? `<div class="sub">${esc(c.assessment.reason)}</div>` : "";
  const counts = limited ? `<div class="sub">Counts: ${esc(c.countsText)}</div>` : "";
  const hold = c.holdState ? `<div class="sub budget-hold${c.holdState.tone ? ` is-${c.holdState.tone}` : ""}">${esc(c.holdState.text)}${
    c.holdState.canRelease ? ` <button type="button" class="linklike" data-budget-release="${esc(c.scope)}">Release…</button>` : ""}</div>` : "";
  const ancestor = c.ancestorNote ? `<div class="sub">${esc(c.ancestorNote)}</div>` : "";
  const toggle = chart ? `<button type="button" class="linklike budget-trend" data-budget-trend="${esc(c.id)}" aria-expanded="${open}">Burn-down</button>` : "";
  const num = (label, text) => `<td class="num" data-label="${label}">${text}</td>`;
  const row = `<tr class="budget-row budget-${esc(state)}">
    <td class="budget-scope"><span class="title" title="${esc(c.id)}">${scopeLink(c.scope)}</span> ${mark}
      ${c.path === "." ? "" : `<div class="sub">${esc(c.path)}</div>`}${why}${hold}${counts}${ancestor}</td>
    <td class="num" data-label="Spent"${c.spentNote ? ` title="${esc(c.spentNote)}"` : ""}>${esc(c.spentText)}</td>
    ${num("Limit", limited ? esc(c.limit) : '<span class="muted">no limit</span>')}
    ${num("Remaining", limited ? esc(c.remaining) : "—")}
    ${num("Month-end pace", limited ? esc(c.projected) : "—")}
    <td class="budget-used">${bar}${toggle}</td>
  </tr>`;
  return chart ? `${row}<tr class="budget-chart" data-budget-chart="${esc(c.id)}"${open ? "" : " hidden"}><td colspan="6">${chart}</td></tr>` : row;
}

function budgetTableHtml(budgets, month) {
  if (!budgets.length) return '<p class="empty">No configured scopes.</p>';
  // A scope with neither a limit nor any spend is said in one line (#415).
  const idle = budgets.filter(isIdle);
  const quiet = idle.length
    ? `<p class="sub budget-idle">No limit and no spend: ${idle.map((c) => scopeLink(c.scope)).join(", ")}</p>` : "";
  const busy = budgets.filter((c) => !idle.includes(c));
  if (!busy.length) return quiet;
  return `<table class="budget-table"><thead><tr><th>Scope</th><th class="num">Spent</th><th class="num">Limit</th><th class="num">Remaining</th><th class="num">Month-end pace</th><th><span class="vh">Used</span></th></tr></thead><tbody>${busy.map(c => rowHtml(c, month)).join("")}</tbody></table>${quiet}`;
}

function spendTableHtml(rows) {
  if (!rows.length) return '<p class="empty">No run started and no standing agent was read in this month-to-date window.</p>';
  const body = rows.map(r => `<tr><td>${group === "scope" && findScope(r.name) ? scopeLink(r.name) : esc(r.name)}</td><td>${esc(r.who)}</td><td>${esc(r.cost)}</td><td>${esc(r.tokenText)}</td><td>${esc(r.uncertainty) || "—"}</td></tr>`).join("");
  return `<table><thead><tr><th>Group</th><th>Runs</th><th>USD</th><th>Tokens</th><th>Uncertainty</th></tr></thead><tbody>${body}</tbody></table>`;
}

function render(report) {
  const month = report.month;
  $("budget-month").innerHTML = `${esc(month.from.slice(0, 7))} UTC · as of ${timeText(month.as_of)}`;
  pageHelp("budget", `<p>${esc("USD · UTC calendar months · runs assigned to their start day, standing agents to when they were read. Each limit covers its subtree. Parent and child rows overlap; never sum them. Month-end pace is a linear estimate, not a guarantee. Limits are hand-authored; here they can only be released.")}</p>`
    + `<p>A limit only reports unless it says <code>on_exceeded: hold</code>. Then no new run starts in its scopes once it is reached. What nobody measured never holds.</p>`
    + `<p>Authored limits: <code>${esc(report.catalogue)}</code>. Missing means no limit; provider plan allowances are not budgets.</p>`);
  $("budget-findings").textContent = report.findings.join(" · ");
  $("budget-findings").hidden = report.findings.length === 0;
  $("budget-cards").innerHTML = budgetTableHtml(report.budgets, month);
  const total = report.spend.total;
  $("budget-spend-note").textContent = `${state.scope || "Whole instance"} · ${spendWho(total)} · ${usd(total.cost_usd)} known. ${uncertainty(total, report.spend.unattributed_runs)}`;
  const rows = spendRows(report.spend);
  $("budget-spend").innerHTML = spendTableHtml(rows);
  const over = report.budgets.filter((c) => c.assessment.state === "over").length;
  budgetTabs.apply($("budget-tabs"), [
    { id: "limits", label: "Limits", dot: over ? "bad" : false, els: [$("budget-findings"), $("budget-cards")] },
    { id: "spend", label: "Spend", els: [$("budget-spend-head"), $("budget-spend-note"), $("budget-spend")] },
  ]);
}

export async function loadBudget() {
  const ticket = ++asked;
  $("budget-error").hidden = true;
  // A failed/new scope read must not leave the previous scope's safe verdict.
  $("budget-body").hidden = true;
  $("budget-loading").hidden = false;
  try {
    const data = await api(budgetUrl(state.scope, group));
    if (ticket !== asked) return;
    render(data.report);
    $("budget-body").hidden = false;
  } catch (e) {
    if (ticket !== asked) return;
    $("budget-error").textContent = e.message;
    $("budget-error").hidden = false;
  } finally {
    if (ticket === asked) $("budget-loading").hidden = true;
  }
}

export function reloadBudget() {
  if (refreshTimer !== null) return;
  refreshTimer = setTimeout(() => {
    refreshTimer = null;
    if (state.tab === "budget") void loadBudget();
  }, 1500);
}

async function releaseBudget(scope) {
  const reason = await promptDialog({ title: `Release the budget of ${scope} for the rest of the month?`, label: "Why (optional, recorded)", action: "Release" });
  if (reason === null) return;
  try {
    await api("/api/budget/release", { method: "POST", body: JSON.stringify({ scope, reason: reason || null }) });
  } catch (e) {
    toast(e.message);
    return;
  }
  toast(`Released the budget of ${scope}.`);
  void loadBudget();
}

export function wireBudget() {
  $("budget-group").innerHTML = GROUPS.map(([id, name]) => `<option value="${id}">${name}</option>`).join("");
  $("budget-group").onchange = () => { group = $("budget-group").value; void loadBudget(); };
  $("budget-refresh").onclick = () => loadBudget();
  $("budget-cards").onclick = (e) => {
    const release = e.target.closest?.("[data-budget-release]");
    if (release) return void releaseBudget(release.dataset.budgetRelease);
    const button = e.target.closest?.("[data-budget-trend]");
    if (!button) return;
    const id = button.dataset.budgetTrend;
    const open = !openCharts.has(id);
    if (open) openCharts.add(id); else openCharts.delete(id);
    button.setAttribute("aria-expanded", String(open));
    button.closest("tr").nextElementSibling.hidden = !open;
  };
}
