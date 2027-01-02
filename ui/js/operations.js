//! The L4 Process Operations tab (`#106`): how the line is running, read
//! from `GET /api/operations` -- the same report `factory stats` prints and
//! the Dashboard's Inbox reads its list from. `operations-model.js` holds
//! every pure shaping function this file draws from; this file only
//! fetches, renders and wires clicks, the split `scenarios.js` keeps.
//!
//! Four tabs (#415), exception first. Now: what changed since you last
//! looked, what needs a person and how work is flowing. Aging: which work is
//! running late while it is still running (Vacanti's Aging WIP). Health:
//! whether the last 7 or 30 days were healthy. Schedules. A normal day is
//! almost empty on the first.
//!
//! Rail semantics: one read. The daemon narrows the report to the selected
//! scope and every scope nested under it -- the subtree the rail means on
//! every other tab, and the one Policy and Scenarios read -- so a parent
//! scope shows its children's trouble and its health covers them too. The
//! charts' per-step and per-run detail is asked for (`detail=charts`); the
//! Inbox reads the same report without it.
//!
//! Every action goes through a confirmation in the app's own modal (never
//! `confirm()`), carries an optional reason -- a required one for an answer
//! -- and is journaled by the daemon with who asked and why. Nothing here
//! starts, stops or retries anything on its own: a picture, not a
//! controller (design §8).

import { $, api, esc, state } from "./core.js";
import { inScope, routeHref, scopeLabel, writeHash } from "./scopes.js";
import { scrim, closeModal, dropModal } from "./modal.js";
import { showLayer } from "./detail.js";
import {
  agentLink, closeList, findDeclared, fold, menu, narrow, onMenu, onMore, paged, scopeLink, setHtml, taskLink,
  timeText,
} from "./ui.js";
import { agentLayer, formatTime, pickTab, tabsHtml, taskLayer } from "./ui-model.js";
import { describeWorkflowOrigin } from "./workflows.js";
import {
  MULTIPLES,
  PACES,
  PACE_LABELS,
  STAGES,
  TILES,
  actionConsequence,
  actionLabel,
  actionReady,
  actionRequest,
  agingByScope,
  agingGeometry,
  attentionRows,
  basisText,
  blockedWorkflowNodes,
  bulkOffers,
  capGroups,
  bulkPreview,
  canBeRule,
  capacityText,
  cfdGeometry,
  dayLabel,
  failKindRows,
  figureText,
  flowBars,
  fmtAge,
  groupByReason,
  kindLabel,
  missedText,
  multipleGeometry,
  readSeen,
  scatterGeometry,
  scheduleActions,
  scheduleRows,
  seenKey,
  seenSnapshot,
  serverNow,
  sinceLastLooked,
  trend,
  workedNow,
  utcStamp,
} from "./operations-model.js";
import { choiceOf, pickHint, pickProblem } from "./choice-model.js";

// ------------------------------------------------------------------- state
//
// Module-private, like `scenarios.js`: nothing else reads it.

let report = null;       // the selected subtree's report, with the charts' detail
let reportError = null;
let receivedAt = 0;      // when `report` arrived, on this browser's clock
let reportScope = null;  // the rail selection `report` was asked for
let asked = 0;
let windowKey = "7d";    // "7d" | "30d"
let showScatter = false;
let showCfd = false;

// A long list shows its first `LIST_LIMIT` rows until asked for more.
export const LIST_LIMIT = 20;

const TABS = [
  { id: "now", label: "Now" },
  { id: "aging", label: "Aging" },
  { id: "health", label: "Health" },
  { id: "schedules", label: "Schedules" },
];
let tab = "now";
let scheduleFilter = "";

/// Which tab the URL names; the first one is not written.
export function operationsTail() { return tab === TABS[0].id ? [] : [tab]; }

export function readOperationsTail([name], again) {
  tab = pickTab(TABS, name);
  if (again) renderOperations();
}

// "Since you last looked": what this browser remembered when the tab was
// last left, read once as the tab is shown so every live refresh while it
// stays open is compared with the same moment.
let seenBaseline = null;
let visible = false;

function storageRead(scope) {
  try { return readSeen(localStorage.getItem(seenKey(scope))); } catch { return null; }
}

function storageWrite(scope, snapshot) {
  try { localStorage.setItem(seenKey(scope), JSON.stringify(snapshot)); } catch { /* private window */ }
}

/// Seconds since the report arrived -- what every age on the page adds to
/// the age the daemon measured.
function elapsed() {
  return receivedAt ? (Date.now() - receivedAt) / 1000 : 0;
}

/// Remember what is on screen as "last looked". Only once a report has
/// actually been seen -- a tab left before its first answer arrived has
/// shown nothing, and writing that would read as everything resolved.
function rememberSeen() {
  if (!report) return;
  storageWrite(reportScope, seenSnapshot(attentionRows(report, elapsed()), serverNow(report.generated_at, elapsed()), storageRead(reportScope)));
}

// ------------------------------------------------------------------ loading

export async function loadOperations() {
  const mine = ++asked;
  const scope = state.scope;
  const query = `window=${windowKey}&detail=charts${scope === null ? "" : `&scope=${encodeURIComponent(scope)}`}`;
  let answer = null;
  let error = null;
  try { answer = await api(`/api/operations?${query}`); } catch (e) { error = e.message; }
  if (mine !== asked) return;
  // The rail moved to another scope: what was seen under the old one is
  // that scope's handover, written down before this one is read.
  if (scope !== reportScope) {
    if (visible && report) rememberSeen();
    reportScope = scope;
    seenBaseline = storageRead(scope);
  }
  report = answer ? answer.report : null;
  reportError = error;
  receivedAt = Date.now();
  renderOperations();
}

/// `onShow`: read what this browser saw last, then fetch.
export function showOperations() {
  visible = true;
  reportScope = state.scope;
  seenBaseline = storageRead(reportScope);
  loadOperations();
}

/// The standing rules, for the answer dialog's checkbox (#463). Without them
/// -- no daemon that has them, or a policy file it cannot read -- there is no
/// checkbox, and an answer is an answer.
export async function loadRules() {
  try {
    state.rules = (await api("/api/rules")).rules || null;
  } catch {
    state.rules = null;
  }
}

/// `onHide`: this is now what was last looked at.
export function hideOperations() {
  if (visible) rememberSeen();
  visible = false;
}

// ------------------------------------------------------------------ render

export function renderOperations() {
  const host = $("ops");
  if (!host) return;
  const failed = $("ops-error");
  if (failed) { failed.textContent = reportError || ""; failed.hidden = !reportError; }
  const stamp = $("ops-generated");
  if (stamp) stamp.innerHTML = report ? `as of ${timeText(report.generated_at)}` : "";
  if (!report) {
    host.innerHTML = reportError ? "" : `<div class="empty">loading…</div>`;
    return;
  }
  const rows = attentionRows(report, elapsed());
  renderTabs(rows);
  const focus = focusedKey(host);
  // A live refetch redraws the whole page; a table twin someone opened stays
  // open across it (the scatter and the CFD keep their own flags, since
  // they are only drawn once opened).
  const openTables = new Set([...host.querySelectorAll("details.ops-table[open] > summary")].map((s) => s.textContent));
  const pane = (id, html) => `<div class="ops-pane" role="tabpanel" data-pane="${id}"${id === tab ? "" : " hidden"}>${html}</div>`;
  host.innerHTML = pane("now", `${sinceStripHtml()}${nowHtml(rows)}`) + pane("aging", agingHtml())
    + pane("health", healthHtml()) + pane("schedules", schedulesHtml());
  for (const s of host.querySelectorAll("details.ops-table > summary")) {
    if (openTables.has(s.textContent)) s.parentElement.open = true;
  }
  wire(host, rows);
  restoreFocus(host, focus);
}

function renderTabs(rows) {
  const late = scheduleRows(report.schedules).some((r) => r.state === "late" || r.state === "missed");
  const counts = { now: rows.length, aging: agingByScope(report.aging).reduce((n, g) => n + g.items.length, 0), schedules: (report.schedules || []).length };
  setHtml($("ops-tabs"), tabsHtml(TABS.map((t) => ({
    ...t,
    count: counts[t.id],
    dot: (t.id === "now" && rows.length && (rows.some((r) => r.tone === "fault") ? "bad" : "warn"))
      || (t.id === "schedules" && late && "warn"),
  })), tab, "Line"));
}

// --------------------------------------------------- since you last looked

function sinceStripHtml() {
  const finishedRuns = (report.health && report.health.current.finished_runs) || [];
  const d = sinceLastLooked(seenBaseline, attentionRows(report, elapsed()), finishedRuns, report.health && report.health.current.window.from);
  if (d.first) {
    return `<p class="ops-since">First look from this browser — changes are noted from the next visit.</p>`;
  }
  const part = (n, one, many) => `<b>${n}</b> ${n === 1 ? one : many}`;
  return `<p class="ops-since" title="Kept per scope selection, in this browser only; another browser or a private window starts fresh.">
    Since you last looked (${timeText(d.at)}): ${part(d.fresh, "new exception", "new exceptions")},
    ${part(d.resolved, "resolved", "resolved")}, ${part(d.finished, "run finished", "runs finished")}${d.beyondWindow ? ` <span class="sub">(finished counts only reach back ${esc(windowKey)})</span>` : ""}.</p>`;
}

// ----------------------------------------------------------- needs attention

/// A card's explanation behind a `?` beside its heading (#403): read on
/// hover or keyboard focus, out of the way otherwise. Also the Dashboard's.
export function hint(text) {
  return `<span class="hint" tabindex="0" role="note" aria-label="${esc(text)}">?<span class="hint-pop" aria-hidden="true">${esc(text)}</span></span>`;
}

/// The one row an exception is, on the Inbox and here (#403): a title line,
/// the reason folded to two lines, its age and what can be done about it.
/// `title`, `label`, `scope` and `reason` are text; the rest is markup.
export function itemRow({ cls, attrs = "", tone, title, titleHtml, label, flag = "", scope, scopeHtml, reason, reasonLines = 2, foldKey, extra = "", age, ageTitle, acts = "" }) {
  return `<div class="item ${cls}" ${attrs}>
    <span class="it-dot" style="background:var(--${esc(tone)})"></span>
    <div class="it-t">
      <div class="it-head"><b>${titleHtml ?? esc(title)}</b>${label ? ` — ${esc(label)}` : ""}${flag}${scope ? ` <span class="it-scope">${scopeHtml ?? esc(scope)}</span>` : ""}</div>
      ${reason ? `<div class="it-reason">${fold(reason, reasonLines, foldKey, { scope })}</div>` : ""}${extra}
    </div>
    <span class="it-age"${ageTitle ? ` title="${esc(ageTitle)}"` : ""}>${esc(age)}</span>
    ${acts ? `<div class="it-acts">${acts}</div>` : ""}
  </div>`;
}

/// Beside a blocked run whose question was answered: it is the agent's turn.
export const ANSWERED = `<span class="ops-suspect" title="The answer was given. The run stays blocked until its agent says it went on.">answered, waiting for the agent</span>`;

/// A question's options as rows to tick, or to choose one of (#463).
export function pickRows({ options, multi }, picked, name) {
  return options.map((text, i) => `<label class="checkrow"><input type="${multi ? "checkbox" : "radio"}" name="${esc(name)}" value="${i}"${picked.includes(i) ? " checked" : ""}><span>${esc(text)}</span></label>`).join("");
}

/// Rows that share a cause under one heading with their count; `row(item,
/// grouped)` draws each, without the label and reason the heading says once.
export function groupedRows(groups, row) {
  return groups.map((g) => {
    if (g.total === 1) return row(g.items[0], false);
    const first = g.items[0];
    return `<div class="item-group">
      <div class="group-head">
        <span class="it-dot" style="background:var(--${esc(first.tone)})"></span>
        <div class="it-t"><div class="it-head"><b>${g.total} × ${esc(first.label)}</b> <span class="it-scope">same reason</span></div>
          <div class="it-reason">${fold(first.reason, 2, `group:${g.key}`)}</div></div>
      </div>
      ${g.items.map((item) => row(item, true)).join("")}
    </div>`;
  }).join("");
}

/// The rarer actions, and cancel (which is scrap), sit in the row's menu --
/// as does everything after the first: a row has one button (#415).
const RARE = ["cancel", "skip_next", "pause_schedule", "mark_seen"];

function actionButtons(row, actions) {
  // A phone has room for the line and its menu only.
  const first = narrow() ? undefined : actions.find((a) => !RARE.includes(a));
  const button = first
    ? `<button type="button" class="btn ops-act" data-act="${esc(first)}" data-key="${esc(row.key)}">${esc(actionLabel(first))}</button>` : "";
  const hidden = menu(actions.filter((a) => a !== first)
    .map((a) => ({ label: actionLabel(a), action: a, danger: a === "cancel", data: { key: row.key } })));
  return button + hidden;
}

/// Where a row leads: its run over this page, the agent it is about, or for a
/// signpost the tab that owns it.
function rowTarget(r) {
  if (r.task_id) return { layer: taskLayer(r.task_id, r.run_id) };
  if (r.kind === "liveness_lost") {
    return r.agent && findDeclared(r.scope, r.agent) ? { layer: agentLayer(r.scope, r.agent) } : { href: routeHref(state.scope, "roster") };
  }
  if (r.kind === "triggered_signpost") return { href: routeHref(state.scope, "scenarios") };
  return {};
}

function rowTitle(r, target) {
  const who = r.title || r.agent || "";
  if (r.task_id) return taskLink(r.task_id, r.run_id, { label: who, scope: r.scope });
  if (target.layer) return agentLink(r.scope, r.agent, { label: who });
  return target.href ? `<a class="ref" href="${esc(target.href)}">${esc(who || r.label)}</a>` : esc(who);
}

function attentionRowHtml(r, grouped) {
  const target = rowTarget(r);
  // A suspicion is a guess from a screen read or a quiet journal, and the
  // rule is it may be shown, never asserted -- so it is words beside the
  // kind, never a status badge, and never the status colour of `blocked`.
  const flag = r.suspicion
    ? ` <span class="ops-suspect" title="A screen read or a long silence — not a status the agent reported.">suspicion, not a status</span>`
    : r.observation ? ` <span class="ops-suspect">observation</span>`
      : r.answered_at ? ` ${ANSWERED}` : "";
  return itemRow({
    cls: "ops-row",
    attrs: `data-key="${esc(r.key)}"${target.layer ? ` data-open="${esc(JSON.stringify(target.layer))}"` : ""}`,
    tone: r.tone,
    titleHtml: rowTitle(r, target),
    label: grouped ? "" : r.label,
    flag,
    scope: r.scope,
    scopeHtml: scopeLink(r.scope),
    reason: grouped ? "" : r.reason,
    reasonLines: 1,
    foldKey: `ops:${r.key}`,
    extra: r.alsoLabels.length ? `<div class="it-scope">also ${esc(r.alsoLabels.join(", "))}${(r.also || []).includes("suspected_stuck") ? ` <span class="ops-suspect">(may be stuck is a suspicion, not a status)</span>` : ""}</div>` : "",
    age: fmtAge(r.age),
    ageTitle: `since ${r.since}`,
    acts: r.actions && r.actions.length ? actionButtons(r, r.actions) : "",
  });
}

function attentionHtml(rows) {
  const offers = bulkOffers(rows);
  const bulk = offers
    .map((p) => `<button type="button" class="btn ops-bulk" data-bulk="${esc(p.action)}">${esc(actionLabel(p.action))} all ${p.count}…</button>`)
    .join("");
  let body;
  if (!rows.length) {
    const seen = seenBaseline && seenBaseline.last_exception_at;
    body = `<div class="empty ops-calm">Nothing needs you.${seen
      ? ` <span class="sub">The last exception this browser saw began ${timeText(seen)}.</span>`
      : ""}</div>`;
  } else {
    const list = paged("ops", rows);
    body = `<div class="item-list">${groupedRows(capGroups(groupByReason(rows), list.rows.length), attentionRowHtml)}</div>${list.more}`;
  }
  return `<h3>Needs attention<span class="r">${rows.length}</span></h3>
    ${bulk ? `<div class="row-btns ops-bulkrow">${bulk}</div>` : ""}
    ${body}`;
}

/// What needs a person and how work is flowing are one box: the second says
/// what the first is holding up.
function nowHtml(rows) {
  return `<section class="dcard ops-card">${attentionHtml(rows)}${flowHtml()}</section>`;
}

// ------------------------------------------------------------------ flow now

function tableBlock(title, head, bodyRows) {
  if (!bodyRows.length) return "";
  return `<details class="ops-table"><summary>${esc(title)}</summary><div class="ops-tscroll"><table>
    <thead><tr>${head.map((h) => `<th>${esc(h)}</th>`).join("")}</tr></thead>
    <tbody>${bodyRows.map((r) => `<tr>${r.map((c) => `<td>${c}</td>`).join("")}</tr>`).join("")}</tbody>
  </table></div></details>`;
}

function figureCell(fig) {
  const text = figureText(fig, fmtAge);
  return fig && fig.reason ? `<span title="${esc(fig.reason)}">${esc(text)}${fig.value === null || fig.value === undefined ? "" : "*"}</span>` : esc(text);
}

const stack = (f) => `<div class="ops-stack" role="img" aria-label="${esc(STAGES.map((s) => `${f.wip[s]} ${s}`).join(", "))}">
    ${f.segments.map((s) => `<i class="st-${s.stage}" style="left:${s.x.toFixed(2)}%;width:${s.w.toFixed(2)}%" title="${s.n} ${esc(s.stage)}"></i>`).join("")}
  </div>`;

/// The whole selection's work in flight as one bar; each scope behind a click.
function flowHtml() {
  const bars = flowBars(report.flow);
  const occ = routeHref(state.scope, "occupancy");
  if (!bars.length) return `<h3 class="ops-sub">Flow now<span class="r">The line is idle.</span></h3>`;
  const legend = STAGES.map((s) => `<span><i class="st-${s}"></i>${esc(s)}</span>`).join("");
  const rows = bars.map((f) => `<div class="ops-flow">
      <div class="ops-flow-top"><b>${scopeLink(f.scope)}</b><span class="sub">${f.total} in flight</span></div>
      ${stack(f)}
      <div class="ops-flow-stats">
        <span>queue <b>${f.queue_depth}</b></span>
        <span>wait p50 <b>${figureCell(f.wait_p50)}</b> · p95 <b>${figureCell(f.wait_p95)}</b></span>
        <span><a href="${esc(occ)}" title="Occupancy has the runs and sessions behind this">sessions ${esc(capacityText(f))}</a></span>
        <span${f.retrying ? ` class="warn"` : ""}>retrying <b>${f.retrying}</b></span>
      </div>
    </div>`).join("");
  const table = tableBlock("Flow as a table", ["Scope", ...STAGES, "Wait p50", "Wait p95", "Sessions", "Retrying"],
    bars.map((f) => [scopeLink(f.scope), ...STAGES.map((s) => String(f.wip[s])), figureCell(f.wait_p50), figureCell(f.wait_p95), esc(capacityText(f)), String(f.retrying)]));
  // A scope with no `max_sessions` of its own still reads "unknown" here
  // (`#179`): an agent's own cap is enforced at dispatch but is not summed
  // into one scope figure, so there is no single ceiling to draw a
  // percentage against even where a limit exists.
  const capacityNote = bars.some((f) => f.sessions_max !== undefined && f.sessions_max !== null)
    ? "Sessions counts a run still dispatching or already holding one; an approval hold with no session yet does not use one. An agent's own max_sessions is enforced but not summed into a scope figure, so a scope with only agent caps still shows no percentage here."
    : "Capacity is unknown here: no scope in view declares a scope-wide max_sessions, so no utilisation is drawn.";
  const total = bars.reduce((sum, f) => {
    for (const s of STAGES) sum.wip[s] = (sum.wip[s] || 0) + f.wip[s];
    sum.total += f.total; sum.queue += f.queue_depth; sum.retrying += f.retrying;
    return sum;
  }, { wip: {}, total: 0, queue: 0, retrying: 0 });
  let x = 0;
  total.segments = STAGES.map((s) => {
    const w = total.total ? (total.wip[s] / total.total) * 100 : 0;
    const seg = { stage: s, n: total.wip[s], x, w };
    x += w;
    return seg;
  }).filter((seg) => seg.n);
  return `<h3 class="ops-sub">Flow now${hint(`${capacityNote} A retrying task is failing with retries left — it is counted here and only reaches Needs attention once they run out. * A wait marked so leaves out runs from before queue waits were recorded.`)}<span class="r">waits over ${esc(windowKey)}</span></h3>
    <div class="chleg">${legend}</div>
    ${stack(total)}
    <div class="ops-flow-stats"><span><b>${total.total}</b> in flight</span><span>queue <b>${total.queue}</b></span><span${total.retrying ? ` class="warn"` : ""}>retrying <b>${total.retrying}</b></span></div>
    <details class="ops-table"><summary>By scope (${bars.length})</summary>${rows}</details>
    ${table}`;
}

// ------------------------------------------------------------------ aging WIP

/// A dot is a link to its run.
function dot(cls, d, title) {
  return taskLink(d.task_id, d.run_id, {
    label: "", cls, scope: d.scope,
    extra: `style="left:${d.cx.toFixed(2)}%;top:${d.cy.toFixed(1)}px" data-task="${esc(d.task_id)}"${d.run_id ? ` data-run="${esc(d.run_id)}"` : ""} title="${esc(title)}" aria-label="${esc(title)}"`,
  });
}

function agingChartHtml(group, elapsed) {
  const g = agingGeometry(group.items, group.lines, elapsed, { width: 100, height: 240 });
  const lines = g.lines.map((l) => `<line x1="0" x2="100" y1="${l.y.toFixed(1)}" y2="${l.y.toFixed(1)}" class="ops-pline ops-${l.name}"/>`).join("");
  const grid = g.ticks.map((t) => `<line x1="0" x2="100" y1="${t.y.toFixed(1)}" y2="${t.y.toFixed(1)}" class="ops-grid"/>`).join("");
  const cols = g.columns.slice(1).map((c) => `<line x1="${c.x}" x2="${c.x}" y1="0" y2="240" class="ops-grid"/>`).join("");
  const yLabels = g.ticks.map((t) => `<span style="top:${t.y.toFixed(1)}px">${esc(t.label)}</span>`).join("");
  const lineLabels = g.lines.map((l) => `<span class="ops-plabel" style="top:${l.labelY.toFixed(1)}px">${esc(l.name)} ${esc(fmtAge(l.v))}</span>`).join("");
  const dots = g.dots.map((d) => {
    const pace = d.pace ? PACE_LABELS[d.pace] : "no pace";
    const title = `${d.title} · ${d.stage} ${fmtAge(d.age)} · ${pace} (${basisText(d.basis)})${d.note ? ` · ${d.note}` : ""}`;
    return dot(`ops-dot ${d.paceClass}`, d, title);
  }).join("");
  const xLabels = g.columns.map((c) => `<span style="left:${c.cx}%">${esc(c.stage)}</span>`).join("");
  return `<div class="ops-aging">
    <div class="ops-aging-head"><b>${scopeLink(group.scope)}</b>
      <span class="sub">${group.lines ? `lines from ${group.lines.samples} finished runs` : "not enough history — fewer than 5 finished runs, so no lines"}</span></div>
    <div class="ops-plot-row">
      <div class="ops-yaxis">${yLabels}</div>
      <div class="ops-plot" style="height:240px">
        <svg viewBox="0 0 100 240" preserveAspectRatio="none" aria-hidden="true">${grid}${cols}${lines}</svg>
        ${lineLabels}${dots}
      </div>
    </div>
    <div class="ops-xaxis">${xLabels}</div>
  </div>`;
}

function agingHtml() {
  const groups = agingByScope(report.aging);
  const since = elapsed();
  const legend = PACES.map((p) => `<span><i class="pace-${p}"></i>${esc(PACE_LABELS[p])}</span>`).join("")
    + `<span><i class="pace-none"></i>no pace</span>`;
  const all = groups.flatMap((g) => g.items);
  const table = tableBlock("Aging WIP as a table", ["Task", "Scope", "Stage", "Age", "Worked", "Pace", "Judged"],
    all.map((it) => [taskLink(it.task_id, it.run_id, { label: it.title, scope: it.scope }), scopeLink(it.scope), esc(it.stage), esc(fmtAge(it.age_s + since)), esc(it.run_id ? fmtAge(workedNow(it, since)) : "—"), esc(it.pace ? PACE_LABELS[it.pace] : "—"), esc(basisText(it.basis))]));
  if (!groups.length) return `<section class="dcard ops-card ops-idle"><h3>Aging WIP<span class="r">Nothing is in progress.</span></h3></section>`;
  // The scopes with the most in progress first, four at a time: fifteen
  // charts in a column are not read (#415).
  // Late and still at work (#492): said here, beside the run, and not among
  // the problems.
  const late = all.filter((it) => it.note);
  const notes = late.length ? `<div class="stngrp">Later than expected, and still at work</div>
    ${late.map((it) => `<div class="ops-wf"><span>${taskLink(it.task_id, it.run_id, { label: it.title, scope: it.scope })}</span>
      <span class="sub">${scopeLink(it.scope)} · ${esc(it.note)}</span></div>`).join("")}` : "";
  const list = paged("aging", [...groups].sort((a, b) => b.items.length - a.items.length), 4);
  return `<section class="dcard ops-card">
    <h3>Aging WIP${hint("How long the work still in progress has taken against what past runs took, on a log scale; time a run was blocked does not count. Dashed lines are the scope's p50, p70, p85 and p95. A dot's colour is judged against its task's estimate when it has one, else the task's own history once it has five finished runs, else its agent's in this scope — hover a dot to see which. Click one to open its run.")}</h3>
    <div class="chleg">${legend}</div><div class="ops-aging-grid">${list.rows.map((g) => agingChartHtml(g, since)).join("")}</div>
    ${list.more}
    ${notes}
    ${table}
  </section>`;
}

// ------------------------------------------------------------------ health

function multipleHtml(m, cur, prev) {
  const g = multipleGeometry(cur.days, prev.days, m.of, { width: 100, height: 44 });
  const t = trend(cur[m.fig], prev[m.fig], m.better);
  const pts = (runs, cls) => runs.map((r) => r.length === 1
    ? `<circle cx="${r[0][0]}" cy="${r[0][1]}" r="1.4" class="${cls}"/>`
    : `<polyline points="${r.map((p) => p.join(",")).join(" ")}" class="${cls}"/>`).join("");
  const arrow = { up: "▲", down: "▼", flat: "→", none: "" }[t.dir];
  return `<div class="ops-mult">
    <div class="k">${esc(m.title)}</div>
    <div class="v">${esc(figureText(cur[m.fig], m.fmt))}<span class="d t-${t.tone}">${arrow ? `${arrow} ` : ""}prev ${esc(figureText(prev[m.fig], m.fmt))}</span></div>
    ${g.empty ? `<div class="ops-mult-empty">nothing finished</div>` : `<svg viewBox="0 0 100 44" preserveAspectRatio="none" role="img"
      aria-label="${esc(`${m.title} per day, this window against the one before`)}">${pts(g.previous, "ghost")}${pts(g.current, "cur")}</svg>`}
  </div>`;
}

function tileHtml(tl, cur, prev) {
  const t = trend(cur[tl.fig], prev[tl.fig], tl.better);
  const arrow = { up: "▲", down: "▼", flat: "→", none: "" }[t.dir];
  const reason = cur[tl.fig] && cur[tl.fig].reason;
  return `<div class="ops-mult"${reason ? ` title="${esc(reason)}"` : ""}>
    <div class="k">${esc(tl.title)}</div>
    <div class="v">${esc(figureText(cur[tl.fig], tl.fmt))}<span class="d t-${t.tone}">${arrow ? `${arrow} ` : ""}prev ${esc(figureText(prev[tl.fig], tl.fmt))}</span></div>
    ${reason ? `<div class="ops-mult-empty">${esc(reason)}</div>` : ""}
  </div>`;
}

function scatterHtml(cur) {
  const g = scatterGeometry(cur.finished_runs, cur.window, cur, { width: 100, height: 200 });
  if (g.empty) return `<div class="empty">No run ended done in this window.</div>`;
  const lines = g.lines.map((l) => `<line x1="0" x2="100" y1="${l.y.toFixed(1)}" y2="${l.y.toFixed(1)}" class="ops-pline ops-${l.name}"/>`).join("");
  const grid = g.ticks.map((t) => `<line x1="0" x2="100" y1="${t.y.toFixed(1)}" y2="${t.y.toFixed(1)}" class="ops-grid"/>`).join("");
  const yLabels = g.ticks.map((t) => `<span style="top:${t.y.toFixed(1)}px">${esc(t.label)}</span>`).join("");
  const lineLabels = g.lines.map((l) => `<span class="ops-plabel" style="top:${l.labelY.toFixed(1)}px">${esc(l.name)} ${esc(fmtAge(l.v))}</span>`).join("");
  const title = (d) => {
    const t = state.tasks.get(d.task_id);
    return `${t ? t.title : d.task_id.slice(0, 8)} · ${fmtAge(d.cycle_s)} · ended ${formatTime(d.ended_at)}`;
  };
  const dots = g.dots.map((d) => dot("ops-dot sm", d, title(d))).join("");
  const table = tableBlock("Scatter as a table", ["Task", "Ended", "Cycle time"],
    g.dots.map((d) => [taskLink(d.task_id, d.run_id), timeText(d.ended_at), esc(fmtAge(d.cycle_s))]));
  return `<div class="ops-plot-row">
      <div class="ops-yaxis">${yLabels}</div>
      <div class="ops-plot" style="height:200px">
        <svg viewBox="0 0 100 200" preserveAspectRatio="none" aria-hidden="true">${grid}${lines}</svg>
        ${lineLabels}${dots}
      </div>
    </div>
    <div class="ops-xaxis"><span style="left:0;transform:none">${esc(dayLabel(cur.window.from))}</span><span style="left:100%;transform:translateX(-100%)">now</span></div>
    <p class="dnote">One dot per finished run; dashed lines at p50 and p85.${cur.finished_runs.length >= 2000 ? " Only the newest 2000 are drawn." : ""}</p>
    ${table}`;
}

function cfdHtml(cur) {
  const g = cfdGeometry(cur.days, { width: 100, height: 180 });
  if (g.empty) return `<div class="empty">Nothing moved through the line in this window.</div>`;
  const bands = g.bands.map((b) => `<polygon points="${b.points}" class="cfd-${b.id}"><title>${esc(b.label)}</title></polygon>`).join("");
  const legend = g.bands.map((b) => `<span><i class="cfd-${b.id}"></i>${esc(b.label)}</span>`).join("");
  const table = tableBlock("Cumulative flow as a table", ["Step ending", "Finished (cum.)", "In progress", "Waiting"],
    g.stacks.map((s) => [timeText(s.to), String(s.done), String(s.progress - s.done), String(s.waiting - s.progress)]));
  return `<div class="chleg">${legend}</div>
    <div class="ops-plot-row"><div class="ops-yaxis"><span style="top:6px">${g.max}</span><span style="top:174px">0</span></div>
      <div class="ops-plot" style="height:180px"><svg viewBox="0 0 100 180" preserveAspectRatio="none" role="img"
        aria-label="Cumulative flow: finished, in progress and waiting at the end of each day of the window">${bands}</svg></div></div>
    <div class="ops-xaxis"><span style="left:0;transform:none">${esc(dayLabel(cur.window.from))}</span><span style="left:100%;transform:translateX(-100%)">now</span></div>
    <p class="dnote">Finished counts from the window's start.${hint("Waiting is the runs that were queued and not yet started at each day's end, and at the last point, now, the queue itself — tasks due and not yet dispatched.")}</p>
    ${table}`;
}

function healthHtml() {
  const seg = `<span class="seg" id="ops-window">${["7d", "30d"].map((w) => `<button type="button" data-w="${w}" class="${w === windowKey ? "on" : ""}">${w}</button>`).join("")}</span>`;
  const cur = report.health.current;
  const prev = report.health.previous;
  const recorded = report.recorded_since
    ? `Queue waits and fail kinds are recorded from ${formatTime(report.recorded_since)} on; a figure over a window reaching back before that says so rather than reading the missing runs as zeros.`
    : `No run records queue waits or fail kinds yet; those figures read "unknown", never zero.`;
  const head = `<h3>Process health${hint(recorded)}<span class="r">vs the ${esc(windowKey)} before</span>${seg}</h3>`;
  const kinds = failKindRows(cur);
  const kindHtml = kinds.length
    ? kinds.map((k) => `<div class="stn"><span class="nm">${esc(k.label)}</span><span class="track"><i style="width:${k.w.toFixed(1)}%;background:var(--fault)"></i></span><span class="c">${k.n}</span></div>`).join("")
    : `<div class="empty">Nothing failed or was cancelled in this window.</div>`;
  const multTable = tableBlock("Health as a table", ["Figure", esc(windowKey), `previous ${esc(windowKey)}`],
    [...MULTIPLES, ...TILES].map((m) => [esc(m.title), esc(figureText(cur[m.fig], m.fmt)), esc(figureText(prev[m.fig], m.fmt))]));
  return `<section class="dcard ops-card">
    ${head}
    <div class="ops-mults">${MULTIPLES.map((m) => multipleHtml(m, cur, prev)).join("")}${TILES.map((t) => tileHtml(t, cur, prev)).join("")}</div>
    <div class="chleg"><span><i class="l-cur"></i>this ${esc(windowKey)}</span><span><i class="l-ghost"></i>the ${esc(windowKey)} before</span>
      <span>${cur.finished} finished · ${cur.interventions} intervention${cur.interventions === 1 ? "" : "s"} by a person · ${cur.missed_slots || 0} slot${cur.missed_slots === 1 ? "" : "s"} missed by schedules (${prev.missed_slots || 0} before)</span></div>
    ${multTable}
    <div class="stngrp">Failed or cancelled, by why</div>
    ${kindHtml}
    <details class="ops-more" id="ops-scatter"${showScatter ? " open" : ""}><summary>Cycle-time scatter</summary>${showScatter ? scatterHtml(cur) : ""}</details>
    <details class="ops-more" id="ops-cfd"${showCfd ? " open" : ""}><summary>Cumulative flow</summary>${showCfd ? cfdHtml(cur) : ""}</details>
  </section>`;
}

// --------------------------------------------------------------- schedules

function schedulesHtml() {
  const all = scheduleRows(report.schedules);
  const q = scheduleFilter.trim().toLowerCase();
  const rows = q ? all.filter((r) => [r.title, r.scope, r.state, r.schedule].some((v) => String(v || "").toLowerCase().includes(q))) : all;
  const nodes = blockedWorkflowNodes([...state.tasks.values()], inScope);
  const list = paged("sched", rows);
  const filter = all.length > LIST_LIMIT || q
    ? `<input type="search" id="ops-sched-filter" class="list-filter" placeholder="Filter by task, scope, state" aria-label="Filter schedules" value="${esc(scheduleFilter)}">` : "";
  const body = rows.length ? `<div class="ops-tscroll"><table class="ops-sched">
      <thead><tr><th>Task</th><th>State</th><th>Schedule</th><th>Next</th><th></th></tr></thead>
      <tbody>${list.rows.map((r) => {
        const row = { ...r, key: `sched|${r.task_id}` };
        const late = r.last_late_s !== undefined && r.last_late_s !== null ? `last start ${fmtAge(r.last_late_s)} after its slot` : "";
        // One whose slots were missed longer ago than the window still says so.
        const extra = [missedText(r.missed, formatTime) || (r.skipped ? `${r.skipped} slot${r.skipped === 1 ? "" : "s"} missed` : ""), r.retrying ? "a retry fires first" : ""].filter(Boolean).join(" · ");
        return `<tr class="row" data-open="${esc(JSON.stringify(taskLayer(r.task_id)))}">
          <td>${taskLink(r.task_id, null, { label: r.title, scope: r.scope })} <span class="sub">${scopeLink(r.scope)}</span></td>
          <td><span class="ops-state st-${esc(r.state)}" title="${esc([extra, late].filter(Boolean).join(" · "))}">${esc(r.state)}</span>${extra ? ` <span class="sub">${esc(extra)}</span>` : ""}</td>
          <td title="${esc(r.zone)}">${esc(r.schedule)}</td>
          <td class="mono">${timeText(r.next_run_at)}</td>
          <td><div class="ops-acts">${actionButtons(row, scheduleActions(r))}</div></td>
        </tr>`;
      }).join("")}</tbody></table></div>${list.more}`
    : q ? `<div class="empty">No schedule matches “${esc(scheduleFilter.trim())}”.</div>`
      : `<div class="empty">No scheduled tasks${state.scope === null ? "" : ` in ${esc(scopeLabel())}`}.</div>`;
  const wf = nodes.length ? `<div class="stngrp">Blocked workflow nodes · holding back their run</div>
    ${nodes.map((t) => { const o = describeWorkflowOrigin(t.workflow_origin); return `<div class="ops-wf"><span>${taskLink(t)}</span>
      <span class="sub">${scopeLink(t.scope)} · <a href="${esc(o.href)}">${esc(o.label)}</a></span></div>`; }).join("")}` : "";
  return `<section class="dcard ops-card">
    <h3>Schedules${hint("Late, missed and paused first. Missed means it has not worked on time since; what it missed in the health window stays beside it. Times are yours; the cron's own zone is in each schedule's tooltip.")}${filter}</h3>
    ${body}
    ${wf}
  </section>`;
}

// ------------------------------------------------------------------ focus
//
// A live refetch redraws everything, which would drop keyboard focus onto
// the page. What had focus is named by stable data attributes -- the
// exception's key, the action, the run -- and found again afterwards.

const FOCUS_ATTRS = ["key", "act", "run", "task", "bulk", "w"];

function focusedKey(host) {
  const el = typeof document !== "undefined" ? document.activeElement : null;
  if (!el || !host.contains || !host.contains(el)) return null;
  const attrs = FOCUS_ATTRS.filter((a) => el.dataset && el.dataset[a] !== undefined).map((a) => [a, el.dataset[a]]);
  return attrs.length ? { cls: el.classList[0], attrs } : null;
}

function restoreFocus(host, focus) {
  if (!focus) return;
  const q = (v) => (typeof CSS !== "undefined" && CSS.escape ? CSS.escape(v) : String(v).replace(/["\\]/g, "\\$&"));
  const selector = `.${focus.cls}` + focus.attrs.map(([a, v]) => `[data-${a}="${q(v)}"]`).join("");
  const el = host.querySelector && host.querySelector(selector);
  if (el && el.focus) el.focus({ preventScroll: true });
}

// ------------------------------------------------------------------ wiring

/// The rows the last render wired, for a choice made in one of their menus.
let menuRows = new Map();

/// The slot a row's schedule is next due -- what "skip next" names, so the
/// daemon can refuse it if the schedule moved on. The report's schedule row
/// first, as that is what the page drew; the task list otherwise.
function nextSlotOf(taskId) {
  const row = ((report && report.schedules) || []).find((s) => s.task_id === taskId);
  if (row && row.next_run_at) return row.next_run_at;
  const t = state.tasks.get(taskId);
  return t ? t.next_run_at : undefined;
}

function wire(host, rows) {
  const byKey = new Map(rows.map((r) => [r.key, { ...r, next_run_at: r.task_id ? nextSlotOf(r.task_id) : undefined }]));
  for (const r of scheduleRows(report.schedules)) byKey.set(`sched|${r.task_id}`, { ...r, key: `sched|${r.task_id}` });

  for (const el of host.querySelectorAll(".ops-row, .ops-sched tr.row")) {
    if (!el.dataset.open) continue;
    el.onclick = (e) => { if (!e.target.closest("button, a, input")) showLayer(JSON.parse(el.dataset.open)); };
  }
  const search = $("ops-sched-filter");
  if (search) search.oninput = () => {
    scheduleFilter = search.value;
    closeList("sched");
    const at = search.selectionStart;
    renderOperations();
    const again = $("ops-sched-filter");
    again?.focus();
    again?.setSelectionRange(at, at);
  };
  for (const b of host.querySelectorAll(".ops-act")) {
    b.onclick = (e) => {
      e.stopPropagation();
      const row = byKey.get(b.dataset.key);
      if (row) openActionDialog(b.dataset.act, row);
    };
  }
  menuRows = byKey;
  for (const b of host.querySelectorAll(".ops-bulk")) {
    b.onclick = () => openBulkDialog(bulkPreview(rows, b.dataset.bulk));
  }
  const seg = $("ops-window");
  if (seg) {
    for (const b of seg.querySelectorAll("button")) {
      b.onclick = () => {
        if (b.dataset.w === windowKey) return;
        windowKey = b.dataset.w;
        loadOperations();
      };
    }
  }
  // Drawn only once opened: the scatter can be two thousand buttons, and
  // most visits never look at it.
  const scatter = $("ops-scatter");
  if (scatter) scatter.ontoggle = () => { if (scatter.open !== showScatter) { showScatter = scatter.open; renderOperations(); } };
  const cfd = $("ops-cfd");
  if (cfd) cfd.ontoggle = () => { if (cfd.open !== showCfd) { showCfd = cfd.open; renderOperations(); } };
}

// ----------------------------------------------------------------- actions

/// One action, confirmed. The reason is optional except for an answer; the
/// daemon journals it with who asked. A refusal -- a run that is no longer
/// blocked, a skip while a retry is pending, a task already running --
/// comes back as the daemon's own sentence and stays in the dialog, so the
/// person sees why rather than a dialog that simply closed. `ticked`: what a
/// question's row had picked already.
export function openActionDialog(action, row, onDone = loadOperations, ticked = []) {
  dropModal();
  const needsText = action === "answer";
  // What the question offers (#463): picked here, with the text as a note;
  // or the text alone, as the answer to any other question.
  const choice = needsText ? choiceOf(row) : null;
  const mayAlways = needsText && canBeRule(state.rules, row);
  const reasonNote = needsText
    ? "optional — journaled as an intervention, with who answered"
    : "optional — journaled with who asked";
  scrim(`
    <header><div><h2>${esc(actionLabel(action))}</h2><code class="id">${esc(row.title || row.task_id || "")}</code></div>
      <button class="x" id="oa-close" aria-label="Close">&times;</button></header>
    <div class="body">
      <p class="env-note">${esc(actionConsequence(action, row))}</p>
      ${row.reason && needsText ? `<label>What it said</label><pre>${esc(row.reason)}</pre>` : ""}
      ${choice ? `<fieldset class="picks" id="oa-picks"><legend>${esc(pickHint(choice))}</legend>${pickRows(choice, ticked, "oa-pick")}</fieldset>` : ""}
      ${needsText ? `<label for="oa-text">${choice ? "Note, or an answer in your own words" : "Answer"} <span class="sub" style="text-transform:none">goes to the agent, never into the record</span></label>
        <textarea id="oa-text" rows="3"></textarea>` : ""}
      <label for="oa-reason">Reason <span class="sub" style="text-transform:none">${esc(reasonNote)}</span></label>
      <textarea id="oa-reason" rows="2"></textarea>
      ${mayAlways ? `<label class="checkrow"><input type="checkbox" id="oa-always"><span>Always do it this way — your answer becomes a standing rule for the orchestrator, in its policy file</span></label>` : ""}
      <div class="err" id="oa-err" role="alert"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn ${action === "cancel" ? "danger" : "primary"}" id="oa-confirm">${esc(actionLabel(action))}</button>
        <button class="btn" id="oa-cancel">Back</button>
      </div>
    </div>`);
  // Nothing ticked is never sent as "none of them" from here: the button
  // does not say so, as the Inbox's own does.
  const picked = () => [...($("oa-picks")?.querySelectorAll("input:checked") || [])].map((box) => Number(box.value));
  const values = () => ({ reason: $("oa-reason").value, text: needsText ? $("oa-text").value : "", ...(choice && picked().length ? { picked: picked() } : {}), ...(mayAlways && $("oa-always").checked ? { always: true } : {}) });
  const go = $("oa-confirm");
  // While a request is out the button stays off, whatever is typed: an
  // answer sent twice is typed into the agent's session twice.
  let inFlight = false;
  const sync = () => {
    const problem = choice && picked().length ? pickProblem(choice, picked()) : "";
    if (choice) $("oa-err").textContent = problem;
    go.disabled = inFlight || !!problem || !actionReady(action, values());
  };
  for (const id of ["oa-reason", "oa-text"]) { const el = $(id); if (el) el.oninput = sync; }
  if (choice) $("oa-picks").onchange = sync;
  sync();
  $("oa-close").onclick = closeModal;
  $("oa-cancel").onclick = closeModal;
  (choice ? $("oa-picks").querySelector("input") : needsText ? $("oa-text") : $("oa-reason")).focus();
  go.onclick = async () => {
    const req = actionRequest(action, row, values());
    if (!req) return;
    if (inFlight) return;
    inFlight = true;
    sync();
    $("oa-err").textContent = "";
    try {
      await api(req.path, { method: req.method, body: JSON.stringify(req.body) });
      closeModal();
      onDone();
    } catch (e) {
      inFlight = false;
      sync();
      $("oa-err").textContent = e.message;
    }
  };
}

/// Bulk run again or cancel: a preview of every row it would touch, with
/// the count, before anything is sent; then one request per row, in turn,
/// each row saying how it went -- a refusal of one never hides the rest.
function openBulkDialog(preview) {
  dropModal();
  const label = actionLabel(preview.action);
  scrim(`
    <header><div><h2>${esc(label)} · ${preview.count} task${preview.count === 1 ? "" : "s"}</h2>
      <span class="sub">every row below, and nothing else</span></div>
      <button class="x" id="ob-close" aria-label="Close">&times;</button></header>
    <div class="body">
      <p class="env-note">${esc(preview.action === "run_again"
        ? `Starts a new attempt of each of these ${preview.count} tasks. Each spends a model call.`
        : `Cancels the running attempt of each of these ${preview.count} tasks. Each counts as scrap.`)}</p>
      <div class="ops-tscroll"><table><thead><tr><th>Task</th><th>Scope</th><th>Why it is here</th><th>Outcome</th></tr></thead>
        <tbody>${preview.rows.map((r, i) => `<tr><td>${esc(r.title || r.task_id)}</td><td class="sub">${esc(r.scope || "")}</td>
          <td class="sub">${esc(kindLabel(r.kind))} · ${esc(fmtAge(r.age))}</td><td class="sub" id="ob-out-${i}">—</td></tr>`).join("")}</tbody></table></div>
      <label for="ob-reason">Reason <span class="sub" style="text-transform:none">optional — journaled on each task</span></label>
      <textarea id="ob-reason" rows="2"></textarea>
      <div class="err" id="ob-err" role="alert"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn ${preview.action === "cancel" ? "danger" : "primary"}" id="ob-confirm">${esc(label)} ${preview.count}</button>
        <button class="btn" id="ob-cancel">Back</button>
      </div>
    </div>`);
  $("ob-close").onclick = closeModal;
  $("ob-cancel").onclick = closeModal;
  let inFlight = false;
  $("ob-confirm").onclick = async () => {
    if (inFlight) return;
    inFlight = true;
    const button = $("ob-confirm");
    button.disabled = true;
    const reason = $("ob-reason").value;
    let failed = 0;
    for (const [i, row] of preview.rows.entries()) {
      const req = actionRequest(preview.action, row, { reason });
      const out = $(`ob-out-${i}`);
      try {
        await api(req.path, { method: req.method, body: JSON.stringify(req.body) });
        if (out) out.textContent = "sent";
      } catch (e) {
        failed += 1;
        if (out) { out.textContent = e.message; out.classList.add("bad"); }
      }
    }
    $("ob-err").textContent = failed ? `${failed} of ${preview.count} refused — the reason is on each row.` : "";
    button.hidden = true;
    $("ob-cancel").textContent = "Close";
    loadOperations();
  };
}

export function wireOperations() {
  const tabs = $("ops-tabs");
  if (tabs) tabs.onclick = (e) => {
    const button = e.target.closest("[data-tab]");
    if (!button) return;
    tab = button.dataset.tab;
    writeHash();
    renderOperations();
  };
  const host = $("ops");
  onMore(host, renderOperations);
  if (host) onMenu(host, (action, data) => {
    const row = menuRows.get(data.key);
    if (row) openActionDialog(action, row);
  });
  const refresh = $("ops-refresh");
  if (refresh) refresh.onclick = () => loadOperations();
  // Leaving the page is also leaving the tab.
  addEventListener("pagehide", () => { if (visible) rememberSeen(); });
}
