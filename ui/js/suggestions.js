//! The L5 Improvement Suggestions tab (`#275`): what agents flagged as
//! friction or an improvement idea while they worked, newest first,
//! filterable, folded by target with a count and summed cost -- the
//! prioritisation signal the issue asks for. `suggestions-model.js` holds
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
  suggestionRunHref,
  suggestionTaskHref,
  taskBody,
  validDismissReason,
  validQuestion,
} from "./suggestions-model.js";
import { fold, menu, onMenu, promptDialog, shortId, timeText } from "./ui.js";

let asked = 0;
let report = null;
let failure = null;

/// Ephemeral UI-only state: a person's place (filter, "Show all", a request
/// still out) survives a redraw, but never a fetch error.
let kindFilter = "";
let stateFilter = "";
let query = "";
let showAll = false;
/// `"<action>:<id>"` -> `{phase:"pending"|"error", message?}`.
const pending = new Map();

export async function loadSuggestions() {
  const mine = ++asked;
  const params = new URLSearchParams();
  if (state.scope !== null) params.set("scope", state.scope);
  if (kindFilter) params.set("kind", kindFilter);
  // The state is filtered here, not by the daemon: the filter has to say how
  // many it is holding back.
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
}

export function reloadSuggestions() {
  void loadSuggestions();
}

export function wireSuggestions() {
  const refresh = $("suggestions-refresh");
  if (refresh) refresh.onclick = () => void loadSuggestions();
  const kind = $("suggestions-kind");
  if (kind) kind.onchange = () => { kindFilter = kind.value; showAll = false; void loadSuggestions(); };
  const st = $("suggestions-state");
  if (st) st.onchange = () => { stateFilter = st.value; showAll = false; renderSuggestions(); };
  const q = $("suggestions-query");
  if (q) q.oninput = () => { query = q.value; renderSuggestions(); };
  const list = $("suggestions-groups");
  if (!list) return;
  list.onclick = (e) => {
    const t = e.target.closest?.("button");
    if (!t) return;
    if (t.dataset.sugGroupTask) void createImprovementTask(t.dataset.sugGroupTask.split(","));
    else if (t.dataset.sugTask) void createImprovementTask([t.dataset.sugTask]);
    else if (t.dataset.sugMore !== undefined) { showAll = true; renderSuggestions(); }
    else if (t.dataset.sugClosed !== undefined) {
      stateFilter = "all";
      if (st) st.value = "all";
      renderSuggestions();
    }
  };
  onMenu(list, (action, data) => void act(action, data.id));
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

/// The state filter's own options, each saying how many it holds.
function filterOptions(counts) {
  const active = counts.open + counts.tasked;
  const all = active + counts.done + counts.dismissed;
  return [["", `Open and tasked (${active})`], ...["open", "tasked", "dismissed", "done"].map((s) => [s, `${stateLabel(s)} (${counts[s]})`]), ["all", `All (${all})`]]
    .map(([value, label]) => `<option value="${value}"${value === stateFilter ? " selected" : ""}>${label}</option>`)
    .join("");
}

/// What the list shows by default: what is open and what already has a task.
function countText({ open, tasked }) {
  return tasked ? `${open} open · ${tasked} with a task` : `${open} open`;
}

export function renderSuggestions() {
  const failed = $("suggestions-error");
  if (failed) {
    failed.textContent = failure || "";
    failed.hidden = !failure;
  }
  const empty = $("suggestions-empty");
  const list = $("suggestions-groups");
  const count = $("suggestions-count");
  const counts = stateCounts(report?.suggestions);
  const total = report?.suggestions.length || 0;
  if (count) count.textContent = report ? countText(counts) : "";
  const filter = $("suggestions-state");
  if (filter && report) filter.innerHTML = filterOptions(counts);
  if (empty) empty.hidden = !report ? !!failure : total > 0;
  if (!list) return;
  if (!report || !total) {
    list.innerHTML = "";
    return;
  }
  const plan = listPlan(report, { query, filter: stateFilter, all: showAll });
  const closed = counts.done + counts.dismissed;
  const rows = plan.groups.map(groupHtml).join("");
  const more = plan.hidden ? `<button type="button" class="btn" data-sug-more>Show all (${plan.total})</button>` : "";
  const held = !stateFilter && closed
    ? `<button type="button" class="linklike" data-sug-closed>Show ${closed} dismissed or done</button>` : "";
  list.innerHTML = (rows ? `<section class="sug-list">${rows}</section>` : '<p class="empty">Nothing matches this filter.</p>')
    + (more || held ? `<div class="sug-foot">${more}${held}</div>` : "");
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

function rowHtml(s, alone) {
  const entry = ["dismiss", "ask", "task", "done"].map((a) => pending.get(`${a}:${s.id}`)).find(Boolean);
  const busy = entry?.phase === "pending";
  // A row that has its task leads there; another one is a rare wish (#403).
  const live = canTask(s) && s.improvement_task_id;
  const meta = [
    alone ? `<span class="sug-target">${esc(s.target)}</span> (${esc(kindLabel(s.kind))})` : "",
    `<a href="${esc(suggestionRunHref(s.scope, s.task_id, s.run_id))}">${esc(s.scope)}/${esc(s.agent)}</a>`,
    timeText(s.filed_at, { relative: true }),
    s.wasted_tokens ? `~${esc(formatTokens(s.wasted_tokens))} tokens claimed` : "",
    esc(formatCost(s.usage?.cost_usd) || ""),
    shortId(s.id),
    s.improvement_task_id && !live ? `<a href="${esc(suggestionTaskHref(s.scope, s.improvement_task_id))}">improvement task →</a>` : "",
  ].filter(Boolean).join(" · ");
  const items = [
    canDone(s) && { label: "Mark done", action: "done", data: { id: s.id }, disabled: busy },
    live && { label: "Create another task", action: "task", data: { id: s.id }, disabled: busy },
    canAsk(s) && { label: "Ask the agent…", action: "ask", data: { id: s.id }, disabled: busy },
    canDismiss(s) && { label: "Dismiss…", action: "dismiss", data: { id: s.id }, danger: true, disabled: busy },
  ].filter(Boolean);
  const ask = s.ask
    ? fold(`Asked: ${s.ask.question}\n${s.ask.answer ? `Answered: ${s.ask.answer}` : "Waiting on the resumed run…"}`, 2, `ask:${s.id}`) : "";
  return `<article class="sug-row" data-sug-id="${esc(s.id)}">
    <span class="badge sug-state sug-${esc(s.state)}">${esc(stateLabel(s.state))}</span>
    <div class="sug-main">
      <div class="sug-title" title="${esc(s.summary)}">${esc(s.summary)}</div>
      ${s.detail ? fold(s.detail, 2, `sug:${s.id}`) : ""}
      ${s.dismiss_reason ? fold(`Dismissed: ${s.dismiss_reason}`, 2, `why:${s.id}`) : ""}
      ${ask}
      <div class="sub sug-meta">${meta}</div>
      ${entry?.phase === "error" ? `<div class="sub sug-err">${esc(entry.message)}</div>` : ""}
    </div>
    <div class="sug-actions">
      ${live ? `<a class="btn" href="${esc(suggestionTaskHref(s.scope, s.improvement_task_id))}">Open task</a>` : ""}
      ${canTask(s) && !live ? `<button type="button" class="btn" data-sug-task="${esc(s.id)}"${busy ? " disabled" : ""}>Create task</button>` : ""}
      ${items.length ? menu(items, { label: `More actions for ${s.summary}` }) : ""}
    </div>
  </article>`;
}

export async function createImprovementTask(ids) {
  pending.set(`task:${ids[0]}`, { phase: "pending" });
  renderSuggestions();
  try {
    await api("/api/suggestions/task", { method: "POST", body: JSON.stringify(taskBody(ids)) });
    for (const id of ids) pending.delete(`task:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`task:${ids[0]}`, { phase: "error", message: e.message });
    renderSuggestions();
  }
}

export async function confirmDismiss(id, reason) {
  if (!validDismissReason(reason)) {
    pending.set(`dismiss:${id}`, { phase: "error", message: "give a reason before dismissing it" });
    renderSuggestions();
    return;
  }
  pending.set(`dismiss:${id}`, { phase: "pending" });
  renderSuggestions();
  try {
    await api(`/api/suggestions/${id}/dismiss`, { method: "POST", body: JSON.stringify(dismissBody(reason)) });
    pending.delete(`dismiss:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`dismiss:${id}`, { phase: "error", message: e.message });
    renderSuggestions();
  }
}

export async function markDone(id) {
  pending.set(`done:${id}`, { phase: "pending" });
  renderSuggestions();
  try {
    await api(`/api/suggestions/${id}/done`, { method: "POST", body: "{}" });
    pending.delete(`done:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`done:${id}`, { phase: "error", message: e.message });
    renderSuggestions();
  }
}

export async function confirmAsk(id, question) {
  if (!validQuestion(question)) {
    pending.set(`ask:${id}`, { phase: "error", message: "ask something before sending it" });
    renderSuggestions();
    return;
  }
  pending.set(`ask:${id}`, { phase: "pending" });
  renderSuggestions();
  try {
    await api(`/api/suggestions/${id}/ask`, { method: "POST", body: JSON.stringify(askBody(question)) });
    pending.delete(`ask:${id}`);
    await loadSuggestions();
  } catch (e) {
    pending.set(`ask:${id}`, { phase: "error", message: e.message });
    renderSuggestions();
  }
}
