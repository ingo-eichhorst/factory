//! The L5 Improvement Suggestions tab (`#275`): what agents flagged as
//! friction or an improvement idea while they worked, one line each in three
//! tabs, folded by target with a count and summed cost -- the prioritisation
//! signal the issue asks for. The whole text, and everything that can be done
//! with one, is in its overlay (#415). `suggestions-model.js` holds
//! every pure shaping function this file draws from; this file only
//! fetches, draws and wires clicks, the same split `quality.js` keeps.
//!
//! Nothing here acts on its own. A suggestion becomes work only when a
//! person presses "Create task" (or `factory suggestion task`) -- the one
//! write besides dismiss/done/ask. Dismiss and Ask ask for their text in
//! the app's own dialog first (#403).
//!
//! No poll: the report is read fresh on every load, like Quality/Goals/
//! Policy, and `app.js` refetches on a `suggestion_filed`-shaped event
//! (a task entry of kind `suggestion`) once that wiring exists there.

import { $, api, esc, state } from "./core.js";
import { writeHash } from "./scopes.js";
import { openDetail, registerDetail, showLayer } from "./detail.js";
import {
  canAsk,
  canDismiss,
  canDone,
  canTask,
  dismissBody,
  formatCost,
  formatTokens,
  groupSummaryLine,
  kindLabel,
  askBody,
  listPlan,
  stateCounts,
  stateLabel,
  suggestionById,
  SUGGESTION_TABS,
  suggestionTab,
  suggestionTaskHref,
  taskBody,
  validDismissReason,
  validQuestion,
} from "./suggestions-model.js";
import {
  agentLink, closeList, fold, layerLink, menu, onMenu, onMore, paged, promptDialog, refLinks, scopeLink, setHtml,
  shortId, taskLink, timeText,
} from "./ui.js";
import { tabsHtml, taskLayer } from "./ui-model.js";

let asked = 0;
let report = null;
let failure = null;

/// Ephemeral UI-only state: a person's place (tab, filter, how far the list
/// is open, a request still out) survives a redraw, but never a fetch error.
let kindFilter = "";
let tab = "open";
let query = "";
/// `"<action>:<id>"` -> `{phase:"pending"|"error", message?}`.
const pending = new Map();
/// The suggestion in the overlay: its id and the frame.
let open = null;

export async function loadSuggestions() {
  const mine = ++asked;
  const params = new URLSearchParams();
  if (state.scope !== null) params.set("scope", state.scope);
  if (kindFilter) params.set("kind", kindFilter);
  // The state is filtered here, not by the daemon: the tabs have to say how
  // many each holds.
  const search = params.toString();
  try {
    const answer = await api(search ? `/api/suggestions?${search}` : "/api/suggestions");
    if (mine !== asked) return;
    report = answer.report;
    failure = null;
  } catch (e) {
    if (mine !== asked) return;
    report = null;
    failure = e.message;
  }
  renderSuggestions();
  renderSuggestion();
}

export function reloadSuggestions() {
  void loadSuggestions();
}

/// Which tab the URL names; the first one is not written.
export function suggestionsTail() { return tab === SUGGESTION_TABS[0].id ? [] : [tab]; }

export function readSuggestionsTail([name], again) {
  tab = suggestionTab(name);
  if (again) renderSuggestions();
}

export function wireSuggestions() {
  const refresh = $("suggestions-refresh");
  if (refresh) refresh.onclick = () => void loadSuggestions();
  const kind = $("suggestions-kind");
  if (kind) kind.onchange = () => { kindFilter = kind.value; closeList(`sug:${tab}`); void loadSuggestions(); };
  const tabs = $("suggestions-tabs");
  if (tabs) tabs.onclick = (e) => {
    const button = e.target.closest("[data-tab]");
    if (!button) return;
    tab = button.dataset.tab;
    writeHash();
    renderSuggestions();
  };
  const q = $("suggestions-query");
  if (q) q.oninput = () => { query = q.value; closeList(`sug:${tab}`); renderSuggestions(); };
  const list = $("suggestions-groups");
  if (!list) return;
  onMore(list, renderSuggestions);
  list.onclick = (e) => {
    const button = e.target.closest?.("button");
    if (button) {
      if (button.dataset.sugGroupTask) void createImprovementTask(button.dataset.sugGroupTask.split(","));
      else if (button.dataset.sugTask) void createImprovementTask([button.dataset.sugTask]);
      return;
    }
    const row = e.target.closest?.("[data-sug-id]");
    if (row && !e.target.closest("a")) showLayer(["suggestion", row.dataset.sugId]);
  };
}

async function act(action, id) {
  if (action === "done") return markDone(id);
  if (action === "task") return createImprovementTask([id]);
  const title = suggestionById(report, id)?.summary || id;
  if (action === "dismiss") {
    const reason = await promptDialog({ title: `Dismiss "${title}"?`, label: "Why?", action: "Dismiss", required: true, danger: true });
    if (reason !== null) await confirmDismiss(id, reason);
  } else if (action === "ask") {
    const question = await promptDialog({ title: `Ask the agent about "${title}"`, label: "Follow-up question", action: "Ask", required: true });
    if (question !== null) await confirmAsk(id, question);
  }
}

export function renderSuggestions() {
  const failed = $("suggestions-error");
  if (failed) {
    failed.textContent = failure || "";
    failed.hidden = !failure;
  }
  const empty = $("suggestions-empty");
  const list = $("suggestions-groups");
  const counts = stateCounts(report?.suggestions);
  const total = report?.suggestions.length || 0;
  const held = { open: counts.open, tasked: counts.tasked, closed: counts.done + counts.dismissed };
  setHtml($("suggestions-tabs"), tabsHtml(SUGGESTION_TABS.map((t) => ({ ...t, count: report ? held[t.id] : undefined })), tab, "Suggestions"));
  if (empty) empty.hidden = !report ? !!failure : total > 0;
  if (!list) return;
  if (!report || !total) {
    setHtml(list, "");
    return;
  }
  const filter = SUGGESTION_TABS.find((t) => t.id === tab).filter;
  const all = listPlan(report, { query, filter, all: true });
  const page = paged(`sug:${tab}`, Array(all.total));
  const plan = listPlan(report, { query, filter, limit: page.rows.length });
  const rows = plan.groups.map(groupHtml).join("");
  const nothing = query ? "Nothing matches this filter."
    : tab === "open" ? "Nothing is waiting for a decision." : tab === "tasked" ? "Nothing has a task yet." : "Nothing is closed yet.";
  setHtml(list, (rows ? `<section class="sug-list">${rows}</section>` : `<p class="empty">${nothing}</p>`) + page.more);
}

/// A target only one suggestion names needs no heading of its own: its row
/// says it. Two or more share one, with the count, the cost and one button.
function groupHtml({ group, rows, size, taskable }) {
  if (group.ids.length < 2 && size < 2) return rows.map((s) => rowHtml(s, true)).join("");
  const task = taskable.length > 1
    ? `<button type="button" class="btn" data-sug-group-task="${esc(taskable.join(","))}">Create one task for ${taskable.length}</button>` : "";
  return `<div class="sug-group">
      <span class="sug-target">${esc(group.target)}</span>
      <span class="sub">${esc(kindLabel(group.kind))} · ${esc(groupSummaryLine(group))}</span>
      <span class="sp"></span>${task}
    </div>${rows.map((s) => rowHtml(s, false)).join("")}`;
}

function entryOf(id) {
  return ["dismiss", "ask", "task", "done"].map((a) => pending.get(`${a}:${id}`)).find(Boolean);
}

/// One line: what it says, who filed it and when, and one button.
function rowHtml(s, alone) {
  const entry = entryOf(s.id);
  const busy = entry?.phase === "pending";
  const facts = [
    alone ? `<span class="sug-target">${esc(s.target)}</span>` : "",
    agentLink(s.scope, s.agent, { label: `${s.scope}/${s.agent}` }),
    timeText(s.filed_at, { relative: true }),
    s.state === "dismissed" || s.state === "done" ? esc(stateLabel(s.state)) : "",
  ].filter(Boolean).join(" · ");
  return `<article class="sug-row" data-sug-id="${esc(s.id)}">
    <div class="sug-title" title="${esc(s.summary)}">${layerLink(["suggestion", s.id], s.summary, { scope: s.scope })}</div>
    <div class="sub sug-meta">${facts}</div>
    <div class="sug-actions">${s.improvement_task_id
    ? `<a class="btn" href="${esc(suggestionTaskHref(s.scope, s.improvement_task_id))}" data-layer="${esc(JSON.stringify(taskLayer(s.improvement_task_id)))}">Open task</a>`
    : canTask(s) ? `<button type="button" class="btn" data-sug-task="${esc(s.id)}"${busy ? " disabled" : ""}>Create task</button>` : ""}</div>
    ${entry?.phase === "error" ? `<div class="sub sug-err">${esc(entry.message)}</div>` : ""}
  </article>`;
}

// ---------------------------------------------------------- one suggestion

function openSuggestion([id]) {
  const view = openDetail({ kind: "suggestion", what: "Suggestion", panes: [{ id: "one", label: "Suggestion" }], args: () => [id] });
  open = { id, view };
  view.el.addEventListener?.("click", (e) => {
    const button = e.target.closest("button[data-sug-act]");
    if (button) void act(button.dataset.sugAct, id);
  });
  onMenu(view.el, (action) => void act(action, id));
  renderSuggestion();
  if (!report) void loadSuggestions();
}

registerDetail("suggestion", {
  open: openSuggestion,
  apply: ([id]) => open?.id === id && !!open.view.el.isConnected,
});

function renderSuggestion() {
  if (!open || state.layer?.kind !== "suggestion" || !open.view.el.isConnected) return;
  const { view, id } = open;
  const s = suggestionById(report, id);
  if (!s) {
    if (report || failure) {
      view.head("No such suggestion", "");
      setHtml(view.pane("one"), `<p class="empty">${failure ? esc(failure) : "It is not in the selected scope, or no longer filed."}</p>`);
    }
    return;
  }
  const entry = entryOf(id);
  const busy = entry?.phase === "pending" ? " disabled" : "";
  view.head(`${refLinks(s.summary, s.scope)} <span class="badge sug-state sug-${esc(s.state)}">${esc(stateLabel(s.state))}</span>`,
    `${esc(kindLabel(s.kind))} · ${esc(s.target)}`);
  const task = s.improvement_task_id;
  const items = [
    task && canTask(s) && { label: "Create another task", action: "task" },
    canAsk(s) && { label: "Ask the agent…", action: "ask" },
    canDismiss(s) && { label: "Dismiss…", action: "dismiss", danger: true },
  ].filter(Boolean);
  setHtml($("m-actions"), `${canDone(s) ? `<button type="button" class="btn" data-sug-act="done"${busy}>Mark done</button>` : ""}
    ${!task && canTask(s) ? `<button type="button" class="btn primary" data-sug-act="task"${busy}>Create task</button>` : ""}
    ${menu(items, { label: `More actions for ${s.summary}` })}`);
  const rows = [
    ["Filed by", `${agentLink(s.scope, s.agent)} in ${scopeLink(s.scope)} · ${timeText(s.filed_at)}`],
    ["While", taskLink(s.task_id, s.run_id, { label: state.tasks.get(s.task_id)?.title || "the run that filed it", scope: s.scope })],
    task && ["Improvement task", taskLink(task, null, { label: state.tasks.get(task)?.title || "open it", scope: s.scope })],
    s.wasted_tokens && ["Wasted", `~${esc(formatTokens(s.wasted_tokens))} tokens claimed`],
    s.usage?.cost_usd !== undefined && s.usage?.cost_usd !== null && ["Run cost", esc(formatCost(s.usage.cost_usd))],
    ["Id", shortId(s.id)],
  ].filter(Boolean);
  setHtml(view.pane("one"), `
    ${entry?.phase === "error" ? `<div class="err">${esc(entry.message)}</div>` : ""}
    ${s.detail ? `<div class="m-text">${fold(s.detail, 14, `sug:${s.id}`, { scope: s.scope })}</div>` : ""}
    ${s.dismiss_reason ? `<h3 class="m-h">Dismissed</h3>${fold(s.dismiss_reason, 6, `why:${s.id}`, { scope: s.scope })}` : ""}
    ${s.ask ? `<h3 class="m-h">Asked</h3>${fold(`${s.ask.question}\n\n${s.ask.answer ? `Answered: ${s.ask.answer}` : "Waiting on the resumed run…"}`, 8, `ask:${s.id}`, { scope: s.scope })}` : ""}
    <dl class="d-facts">${rows.map(([k, v]) => `<dt>${k}</dt><dd>${v}</dd>`).join("")}</dl>`);
}

export async function createImprovementTask(ids) {
  pending.set(`task:${ids[0]}`, { phase: "pending" });
  redraw();
  try {
    await api("/api/suggestions/task", { method: "POST", body: JSON.stringify(taskBody(ids)) });
    for (const id of ids) pending.delete(`task:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`task:${ids[0]}`, { phase: "error", message: e.message });
    redraw();
  }
}

export async function confirmDismiss(id, reason) {
  if (!validDismissReason(reason)) {
    pending.set(`dismiss:${id}`, { phase: "error", message: "give a reason before dismissing it" });
    redraw();
    return;
  }
  pending.set(`dismiss:${id}`, { phase: "pending" });
  redraw();
  try {
    await api(`/api/suggestions/${id}/dismiss`, { method: "POST", body: JSON.stringify(dismissBody(reason)) });
    pending.delete(`dismiss:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`dismiss:${id}`, { phase: "error", message: e.message });
    redraw();
  }
}

export async function markDone(id) {
  pending.set(`done:${id}`, { phase: "pending" });
  redraw();
  try {
    await api(`/api/suggestions/${id}/done`, { method: "POST", body: "{}" });
    pending.delete(`done:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`done:${id}`, { phase: "error", message: e.message });
    redraw();
  }
}

export async function confirmAsk(id, question) {
  if (!validQuestion(question)) {
    pending.set(`ask:${id}`, { phase: "error", message: "ask something before sending it" });
    redraw();
    return;
  }
  pending.set(`ask:${id}`, { phase: "pending" });
  redraw();
  try {
    await api(`/api/suggestions/${id}/ask`, { method: "POST", body: JSON.stringify(askBody(question)) });
    pending.delete(`ask:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`ask:${id}`, { phase: "error", message: e.message });
    redraw();
  }
}

function redraw() {
  renderSuggestions();
  renderSuggestion();
}
