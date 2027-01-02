//! The task list and the task modal: its runs, its journal, and the terminal of
//! whichever run is selected.

import { $, esc, api, state, since, shortSpan, statusBadge, TERMINAL } from "./core.js";
import { inScope, scopeLabel, writeHash } from "./scopes.js";
import { openDetail, registerDetail } from "./detail.js";
import { terminalBlock, wireTerminal, setTerminal } from "./terminal.js";
import { openEdit } from "./task-form.js";
import { scheduleLabel, scheduleWords } from "./schedule.js";
import { describeWorkflowOrigin } from "./workflows.js";
import { entryKindLabel, entryTone } from "./operations-model.js";
import { originText } from "./estimate-model.js";
import { estimateComparisonView, newestRead, runUsageView, taskUsageLine } from "./usage-model.js";
import { boardColumn, matchesFilter, closedAt, standing, taskActions, relationLabel, failKindLabel, isDirect, createdFrom, CLOSE_REASONS, closeBody } from "./task-model.js";
import { agentLink, confirmDialog, fold, menu, onMenu, promptDialog, refLinks, relPath, scopeLink, setHtml, shortId, taskLink, timeText } from "./ui.js";
import { readTaskLayer, taskLayer } from "./ui-model.js";
import { notStartedNote, waitingLabel } from "./pending-model.js";
import { entryChoice, numbered, pickedLines, questionState } from "./choice-model.js";

export { scheduleLabel };

// -------------------------------------------------------------- the shape
// Kanban or table, remembered per browser the same way the theme is: a live
// value here, seeded once from `localStorage` and best-effort mirrored back
// to it. A browser that refuses storage still switches, it just forgets by
// the next visit.
const VIEW_KEY = "factory-tasks-view";
let tasksView = "board";
try { if (localStorage.getItem(VIEW_KEY) === "table") tasksView = "table"; }
catch (e) { /* private window */ }

export function currentTasksView() { return tasksView; }

/// Which container shows, and which button looks pressed. No data here --
/// that is `renderTasks`'s business, so this alone can run before the first
/// task ever loads.
export function applyTasksView(view) {
  tasksView = view === "table" ? "table" : "board";
  $("tasks-table").hidden = tasksView !== "table";
  $("kanban").hidden = tasksView !== "board";
  for (const b of $("tasks-view").querySelectorAll("button")) b.classList.toggle("on", b.dataset.view === tasksView);
}

export function setTasksView(view) {
  applyTasksView(view);
  try { localStorage.setItem(VIEW_KEY, tasksView); } catch (e) { /* private window */ }
  renderTasks();
}

/// A paused schedule, wherever a scheduled task is drawn (`#106`): the rule
/// is still there and shown, and nothing fires until someone resumes it --
/// a stopped line that reads as a running one is worse than no badge.
export function pausedTag(t) {
  return t.schedule && t.schedule_paused
    ? ` <span class="tag paused" title="schedule paused: nothing fires until it is resumed">paused</span>`
    : "";
}

// -------------------------------------------------------------- the board
// Columns are `TaskStatus`, with pending split by how it will start
// (`task-model.js`'s `boardColumn`). Blocked is first because it is the one
// column a person has to act on, and a failure goes there (#122). Manual
// means nothing will start it: there is no queue (`#124`). Closed holds only
// what was done or deliberately closed.
const KANBAN_COLUMNS = [
  { key: "blocked", label: "Blocked" },
  { key: "active", label: "In progress" },
  { key: "waiting", label: "Due and waiting" },
  { key: "scheduled", label: "Scheduled" },
  { key: "manual", label: "Manual" },
  { key: "closed", label: "Closed" },
];

/// A column shows this many and offers the rest (#415): a Closed column of
/// hundreds of cards is never put in the page unasked.
const PAGE = 10;
const shownAll = new Set();
let filter = "";

/// Why a task is where it is, when its status alone does not say (#122):
/// the failure it is blocked on and its last error, a retry in flight, or
/// how it was closed. Empty when there is nothing to add.
export function standingHtml(t) {
  const s = standing(t);
  if (!s) return "";
  const detail = s.detail ? fold(s.detail, 2, `standing:${t.id}`) : "";
  return `<div class="standing st-${esc(s.tone)}">${esc(s.text)}${detail}</div>`;
}

const ago = (iso) => timeText(iso, { relative: true });

/// The one line of a card that says what matters about it now: its age, its
/// schedule in words, or why it failed.
export function nowLine(t, column) {
  const s = standing(t);
  if (column === "blocked") {
    // One line on the card; the whole text is in its title and in the task.
    const why = s ? (s.detail ? `${s.text}: ${s.detail}` : s.text) : t.error;
    if (why) return { tone: s ? "fault" : "wait", html: esc(why), title: why };
    return { tone: "wait", html: `Waiting for an answer · ${ago(t.updated_at)}` };
  }
  if (column === "active") {
    if (isDirect(t)) return s ? { tone: s.tone, html: esc(s.text) } : { html: `In its own conversation · started ${ago(t.last_run_at)}` };
    const verb = t.status === "dispatching" ? "Starting" : t.status === "verifying" ? "Verifying" : "Running";
    return { html: `${verb} · started ${ago(t.last_run_at)}` };
  }
  if (column === "waiting") {
    if (t.slot_wait?.budget) return { tone: "wait", html: `Held by the budget of ${esc(t.slot_wait.budget.scope)} since ${ago(t.slot_wait.since)}` };
    const account = t.slot_wait?.account;
    if (account) return { tone: "wait", html: `Waits until ${timeText(account.until)}: ${esc(account.account)} at ${Math.round(account.used_percent)} %`, title: notStartedNote(t) };
    if (s) return { tone: "wait", html: esc(s.text) };
    // Standing instances hold every slot, so no slot opens until somebody acts.
    if (t.slot_wait?.stuck) return { tone: "fault", html: `No slot will open by itself: ${esc(t.slot_wait.stuck)}`, title: t.slot_wait.stuck };
    if (t.slot_wait) return { tone: "wait", html: `Waiting for a free slot since ${ago(t.slot_wait.since)}` };
    return { tone: "wait", html: `Due ${ago(t.next_run_at)}` };
  }
  if (column === "scheduled") {
    const held = waitingLabel(t, state.tasks) || (!t.schedule && s?.text);
    if (held) return { html: esc(held) };
    const next = t.next_run_at && !t.schedule_paused ? ` · next ${timeText(t.next_run_at)}` : "";
    return { html: `${esc(scheduleWords(t.schedule))}${next}${pausedTag(t)}` };
  }
  if (column === "closed") {
    const text = s ? s.text : "completed";
    return { tone: "closed", html: `${esc(text)} · ${timeText(closedAt(t))}`, title: s?.detail };
  }
  return { html: t.runs ? `${t.runs} run${t.runs === 1 ? "" : "s"} · last ${ago(t.last_run_at)}` : `Created ${ago(t.created_at)}` };
}

/// Title, where it lives, and what matters now. The column already says the
/// status, and the id is in the task's own dialog.
function taskCard(t, column) {
  const relation = relationLabel(t, state.tasks);
  const where = [t.scope, t.agent, relation].filter(Boolean).join(" · ");
  const links = [t.scope && scopeLink(t.scope), t.agent && agentLink(t.scope, t.agent), relation && esc(relation)].filter(Boolean).join(" · ");
  const now = nowLine(t, column);
  return `
    <div class="kbc" data-id="${esc(t.id)}" tabindex="0" role="button">
      <div class="title" title="${esc(t.title)}">${esc(t.title)}</div>
      <div class="kbc-meta" title="${esc(where)}">${links}</div>
      <div class="kbc-now${now.tone ? ` t-${now.tone}` : ""}"${now.title ? ` title="${esc(now.title)}"` : ""}>${now.html}</div>
    </div>`;
}

function moreButton(key, total) {
  if (total <= PAGE || shownAll.has(key)) return "";
  return `<button type="button" class="kb-more" data-more="${key}">Show ${total - PAGE} more</button>`;
}

const capped = (key, list) => (shownAll.has(key) ? list : list.slice(0, PAGE));

function renderBoard(rows) {
  const byCol = new Map(KANBAN_COLUMNS.map(c => [c.key, []]));
  const now = Date.now();
  // An item still in intake (`#119`) is not work on the line yet: it has
  // no run and cannot start one, and it has a board of its own. Left in,
  // `boardColumn` would file it under Closed.
  for (const t of rows) if (t.status !== "intake") byCol.get(boardColumn(t, now)).push(t);
  byCol.get("closed").sort((a, b) => closedAt(b).localeCompare(closedAt(a)));
  const board = $("kanban");
  // The columns scroll by themselves, so a re-render has to put each one back.
  const places = new Map([...board.querySelectorAll(".kbcol")].map(c => [c.dataset.col, c.querySelector(".kbcol-body")?.scrollTop || 0]));
  const left = board.scrollLeft || 0;
  board.innerHTML = KANBAN_COLUMNS.map(c => {
    const items = byCol.get(c.key);
    return `
      <div class="kbcol" data-col="${c.key}">
        <div class="kbcol-head"><span class="kb-dot"></span><span>${esc(c.label)}</span><span class="kbcol-count">${items.length}</span></div>
        <div class="kbcol-body">${items.length
          ? capped(c.key, items).map(task => taskCard(task, c.key)).join("") + moreButton(c.key, items.length)
          : `<div class="kbcol-empty">Nothing here</div>`}</div>
      </div>`;
  }).join("");
  for (const c of board.querySelectorAll(".kbcol")) {
    const body = c.querySelector(".kbcol-body");
    if (body) body.scrollTop = places.get(c.dataset.col) || 0;
  }
  board.scrollLeft = left;
  for (const el of board.querySelectorAll(".kbc")) {
    // A link on the card goes where it says, not to the task.
    el.onclick = (e) => { if (!e.target.closest("a")) openTask(el.dataset.id); };
    el.onkeydown = (e) => { if (!e.target.closest("a") && (e.key === "Enter" || e.key === " ")) { e.preventDefault(); openTask(el.dataset.id); } };
  }
  for (const b of board.querySelectorAll("[data-more]")) b.onclick = () => { shownAll.add(b.dataset.more); renderTasks(); };
  watchBoardEdges(board);
}

/// The shadow on the board's edge that says there is more to scroll to.
function markBoardEdges(board) {
  const wrap = board.parentElement;
  if (!wrap?.classList) return;
  wrap.classList.toggle("more-left", board.scrollLeft > 1);
  wrap.classList.toggle("more-right", board.scrollLeft + board.clientWidth < board.scrollWidth - 1);
}

function watchBoardEdges(board) {
  markBoardEdges(board);
  if (board.dataset?.watched || !board.addEventListener) return;
  board.dataset.watched = "1";
  board.addEventListener("scroll", () => markBoardEdges(board), { passive: true });
  if (globalThis.ResizeObserver) new ResizeObserver(() => markBoardEdges(board)).observe(board);
}

/// How a task starts, in words: by what it waits for, its schedule, a person,
/// or the agent's own hand.
function howItStarts(t) {
  if (isDirect(t)) return "direct work";
  return waitingLabel(t, state.tasks) || (t.schedule ? scheduleWords(t.schedule) : "manual");
}

function tableRow(t) {
  const relation = relationLabel(t, state.tasks);
  const when = howItStarts(t);
  return `
    <tr class="row" data-id="${esc(t.id)}" tabindex="0">
      <td><div class="title clamp2" title="${esc(t.title)}">${esc(t.title)}</div>
          <div class="sub">${esc(relation ? `${relation} · ${when}` : when)}${pausedTag(t)}</div></td>
      <td class="t-status">${statusBadge(t.status)}${standingHtml(t)}</td>
      <td class="sub">${t.runs || 0}</td>
      <td class="sub t-nowrap">${esc(t.scope)}</td>
      <td class="sub t-nowrap">${esc(t.agent)}</td>
    </tr>`;
}

export function renderTasks() {
  // Not while another view is up (#403): a board of hundreds of cards nobody
  // can see is work for nothing. Showing the tab draws it.
  if (state.tab !== "tasks") return;
  const search = $("tasks-filter");
  if (search) search.oninput = () => { filter = search.value; renderTasks(); };
  if (state.tasksLoading) {
    $("noTasks").hidden = false;
    $("noTasks").textContent = "Loading tasks…";
    $("tasks").innerHTML = "";
    $("kanban").innerHTML = "";
    return;
  }
  // The selection is applied here and not by asking the daemon for one scope:
  // the socket sends the whole task list again on connect and after a lag, and
  // replaces `state.tasks` with it. A fetched subset would be flooded away.
  const scoped = [...state.tasks.values()]
    .filter(t => inScope(t.scope))
    .sort((a, b) => b.created_at.localeCompare(a.created_at));
  const rows = scoped.filter(t => matchesFilter(t, filter));
  $("noTasks").hidden = rows.length > 0;
  // Empty under a selection is a fact about the scope, not about the instance.
  $("noTasks").textContent = scoped.length ? `No tasks match “${filter.trim()}”.`
    : state.scope ? `No tasks in ${scopeLabel()}.` : "Nothing here yet.";
  $("tasks").innerHTML = capped("table", rows).map(tableRow).join("")
    + (moreButton("table", rows.length) ? `<tr><td colspan="5">${moreButton("table", rows.length)}</td></tr>` : "");
  for (const tr of $("tasks").querySelectorAll("tr.row")) {
    tr.onclick = () => openTask(tr.dataset.id);
    tr.onkeydown = (e) => { if (e.key === "Enter") openTask(tr.dataset.id); };
  }
  for (const b of $("tasks").querySelectorAll("[data-more]")) b.onclick = () => { shownAll.add(b.dataset.more); renderTasks(); };

  renderBoard(rows);
  // Six empty columns say less than one sentence: with nothing to show, the
  // board steps aside for the same "Nothing here yet." the table already has.
  if (tasksView === "board") $("kanban").hidden = rows.length === 0;
  else $("tasks-table").hidden = rows.length === 0;
}

// ---------------------------------------------------------------- the task

/// The journal of the open task, and whether all of it was asked for.
let journal = [];
/// The overlay itself, while a task is in it.
let view = null;
/// Which run the terminal was last pointed at, so an event does not restart it.
let pointed = "";
const journalAll = new Set();
/// How many journal lines show before "Show all": enough to see how a run
/// ended without the dialog becoming the log.
const JOURNAL_FOLD = 8;

const PANES = [
  { id: "overview", label: "Overview" },
  { id: "terminal", label: "Terminal" },
  { id: "journal", label: "Journal" },
  { id: "runs", label: "Runs and usage" },
  { id: "details", label: "Details" },
];

/// A task is a place, and it opens over whichever view you were on -- the list,
/// the dashboard's history, the roster, the occupancy chart, a hall on the site
/// plan. So the URL is written by the overlay rather than at each of those call
/// sites, and pushed: Back is how you close it.
export async function openTask(id, runId, tab) {
  journal = [];
  pointed = "";
  const frame = openDetail({
    kind: "task", what: "Task", panes: PANES, tab,
    args: () => taskLayer(state.open, state.run, view?.tab || tab).slice(1),
    init: () => { view = null; state.open = id; state.run = runId || null; },
  });
  view = frame;

  setHtml($("m-actions"), `
    <button class="btn" id="m-run">Run</button>
    <button class="btn primary" id="m-release" hidden>Release…</button>
    <button class="btn" id="m-anyway" hidden>Start anyway…</button>
    <button class="btn" id="m-cancel">Cancel run</button>
    <button class="btn" id="m-reopen">Reopen</button>
    <button class="btn" id="m-edit">Edit</button>
    <span id="m-more"></span>`);
  $("m-top").innerHTML = `
    <div class="close-form" id="m-close-form" hidden>
      <div class="grid2">
        <div><label for="m-close-reason">Close as</label>
          <select id="m-close-reason">${CLOSE_REASONS.map(r => `<option value="${r.key}">${esc(r.label)}</option>`).join("")}</select></div>
        <div id="m-dup-wrap" hidden><label for="m-close-dup">Duplicate of</label>
          <input id="m-close-dup" placeholder="task id"></div>
      </div>
      <label for="m-close-note">Note</label>
      <input id="m-close-note" placeholder="why, in a few words (journaled with your name)">
      <div class="row-btns">
        <button class="btn" id="m-close-go">Close task</button>
        <button class="btn quiet" id="m-close-back">Never mind</button>
      </div>
    </div>
    <div class="err" id="m-err"></div>`;
  frame.pane("overview").innerHTML = `<div id="m-meta"></div>`;
  frame.pane("terminal").innerHTML = `<div id="m-terminal">${terminalBlock("Terminal")}</div><p class="empty" id="m-noterm" hidden></p>`;
  frame.pane("journal").innerHTML = `<div class="journal" id="m-journal"></div>`;
  frame.pane("runs").innerHTML = `<div class="runs" id="m-runs"></div><div id="m-usage"></div>`;
  frame.pane("details").innerHTML = `<dl class="d-facts" id="m-details"></dl>`;

  $("m-run").onclick = () => act(`/api/tasks/${state.open}/run`);
  $("m-release").onclick = async () => {
    const task = state.tasks.get(state.open);
    if (!task) return;
    const reason = await promptDialog({ title: `Release “${task.title}” for the rest of the month?`, label: "Why (optional, recorded)", action: "Release" });
    if (reason !== null && state.open === task.id) act("/api/budget/release", "POST", { task: task.id, reason: reason || null });
  };
  $("m-anyway").onclick = async () => {
    const task = state.tasks.get(state.open);
    if (!task) return;
    const reason = await promptDialog({ title: `Start “${task.title}” although its account is full?`, label: "Why (optional, recorded)", action: "Start anyway" });
    if (reason !== null && state.open === task.id) act(`/api/tasks/${task.id}/run`, "POST", { override_wait: true, reason: reason || null });
  };
  $("m-cancel").onclick = () => act(`/api/tasks/${state.open}/cancel`);
  $("m-close-back").onclick = () => { $("m-close-form").hidden = true; };
  $("m-close-reason").onchange = () => { $("m-dup-wrap").hidden = $("m-close-reason").value !== "duplicate"; };
  $("m-close-go").onclick = async () => {
    const body = closeBody($("m-close-reason").value, $("m-close-dup").value, $("m-close-note").value);
    if (await act(`/api/tasks/${state.open}/close`, "POST", body)) $("m-close-form").hidden = true;
  };
  $("m-reopen").onclick = () => act(`/api/tasks/${state.open}/reopen`);
  const edit = () => { const task = state.tasks.get(state.open); if (task) openEdit(task); };
  $("m-edit").onclick = edit;
  onMenu($("m-actions"), async (action) => {
    if (action === "close") { $("m-close-form").hidden = false; $("m-close-reason").focus(); return; }
    if (action === "edit") return edit();
    const task = state.tasks.get(state.open);
    if (action !== "delete" || !task) return;
    const sure = await confirmDialog({ title: `Delete “${task.title}”?`, body: "This cannot be undone.", action: "Delete", danger: true });
    if (sure && state.open === task.id) act(`/api/tasks/${task.id}`, "DELETE");
  });
  wireTerminal();
  renderModal();

  await loadRuns();
  // Another task may have been opened while this one was read.
  if (view !== frame || state.open !== id) return;
  // `loadRuns` picks the newest run when the link did not name one, so the URL
  // only now knows what is on screen. A correction, not a move: replace.
  writeHash(true);
  renderModal();
  await loadJournal();
  if (view !== frame) return;
  retimeTerminal();
}

/// Point the open task at one of its runs.
function chooseRun(id) {
  state.run = id;
  writeHash();
  renderModal(); void loadJournal(); retimeTerminal();
}

registerDetail("task", {
  open: (args) => { const t = readTaskLayer(args); void openTask(t.id, t.run, t.tab); },
  apply: (args) => {
    const t = readTaskLayer(args);
    if (t.id !== state.open || !view) return false;
    view.show(t.tab);
    if (t.run && t.run !== state.run) chooseRun(t.run);
    return true;
  },
});

/// One of the modal's actions. `true` when the daemon took it.
export async function act(path, method, body) {
  method = method || "POST";
  $("m-err").textContent = "";
  try {
    await api(path, body === undefined ? { method } : { method, body: JSON.stringify(body) });
    return true;
  } catch (e) {
    $("m-err").textContent = e.message;
    return false;
  }
}

export async function loadRuns() {
  try {
    state.runs = (await api(`/api/tasks/${state.open}/runs?limit=50`)).runs;
    if (!state.run || !state.runs.some(r => r.id === state.run)) {
      state.run = state.runs.length ? state.runs[0].id : null;
    }
  } catch { state.runs = []; }
  await loadTaskUsage();
}

/// The open task's usage summed over every run (#117) -- read from the
/// daemon rather than re-added here, so the modal and `factory task show`
/// can never disagree about what counts. A daemon without the endpoint
/// leaves it blank.
const taskUsageReads = newestRead();

export async function loadTaskUsage() {
  const open = state.open;
  const current = taskUsageReads.next();
  try {
    const usage = (await api(`/api/tasks/${open}/usage`)).usage;
    if (state.open === open && current()) state.taskUsage = usage;
  } catch { if (current()) state.taskUsage = null; }
}

/// A run's usage block: tokens, cost and what they rest on, or why there
/// is none. See `usage-model.js`.
function comparisonHtml(label, comparison, unit) {
  const view = estimateComparisonView(comparison, unit);
  if (!view) return "";
  const meter = view.percent === null ? "" : `<div class="estimate-meter"><span style="width:${view.percent}%"></span></div>`;
  return `<div class="estimate-actual" data-tone="${view.tone}"><div class="sub">${esc(label)}: ${esc(view.label)}</div>${meter}</div>`;
}

function usageHtml(usage, entry) {
  const v = runUsageView(usage);
  let h = `<div class="usage usage-${v.tone}"><div${v.tone === "known" ? "" : ` class="sub"`}>${esc(v.headline)}</div>`;
  for (const line of v.lines) h += `<div class="sub">${esc(line)}</div>`;
  for (const note of v.notes) h += `<div class="sub warn">${esc(note)}</div>`;
  h += comparisonHtml("Original time estimate", entry?.time_comparison, "time");
  h += comparisonHtml("Original cost estimate", entry?.cost_comparison, "cost");
  if (entry?.re_estimate) {
    const re = entry.re_estimate;
    const parts = [];
    if (re.time) parts.push(`${re.time.low}s–${re.time.high}s (median ${re.time.expected}s)`);
    if (re.active_seconds) parts.push(`${re.active_seconds.low}s–${re.active_seconds.high}s active`);
    if (re.cost) parts.push(`$${re.cost.low.toFixed(2)}–$${re.cost.high.toFixed(2)} cost`);
    const detail = re.reason || `${parts.join(" · ")} · ${re.sample_count} samples`;
    h += `<div class="sub">First-turn re-estimate: ${esc(detail)}</div>`;
  }
  return h + `</div>`;
}

/// Point the terminal at whichever run is selected. Lives here and not in
/// terminal.js: which run that is, is the modal's business.
export function retimeTerminal() {
  if (!state.open || !$("m-terminal")) return;
  const r = selectedRun();
  const waiting = waitingLabel(state.tasks.get(state.open), state.tasks);
  // A run held for approval has no session yet: there is nothing to stream.
  const held = r && !r.session && !r.last_session;
  $("m-terminal").hidden = !r || held;
  $("m-noterm").hidden = !!r && !held;
  const own = isDirect(state.tasks.get(state.open));
  $("m-noterm").textContent = own ? "This is work in the agent's own conversation. Its terminal is on the agent's page."
    : held ? "This run has no session yet, so there is no terminal."
    : waiting ? `No run yet: ${waiting}. Starts automatically when released.`
    : "No run yet, so there is no terminal. Press Run to start one.";
  const live = r ? !TERMINAL.includes(r.status) : false;
  // The same run in the same state keeps its stream: an event must not cut it.
  const at = `${r?.id || ""}:${live}:${held}`;
  if (at === pointed && r) return;
  pointed = at;
  setTerminal("run", r && !held ? r.id : null, live);
}

export function selectedRun() { return state.runs.find(r => r.id === state.run) || null; }

/// The failure, result or reason for the standing, said once at the top of
/// the dialog: `{ tone, head, body }`, or `null` when there is nothing to
/// say. The selected run's own words come first; the task's standing speaks
/// for a task with none.
export function outcomeOf(t, run, asked = "", answered = false) {
  const s = standing(t);
  const error = run?.error?.trim() || "";
  const result = run?.result?.trim() || "";
  if (error || result) {
    const body = !error ? result : result.includes(error) ? result : [error, result].filter(Boolean).join("\n\n");
    if (run.status === "failed" || error) {
      const kind = t.failure?.run_id === run.id ? `: ${failKindLabel(t.failure.kind)}` : "";
      return { tone: "fault", head: `Attempt ${run.attempt} failed${kind}`, body };
    }
    return { tone: s?.tone === "closed" ? "closed" : "done", head: s?.tone === "closed" ? `Result · ${s.text}` : "Result", body };
  }
  if (s) return { tone: s.tone, head: s.text, body: s.detail || "" };
  if (t.status === "blocked") return { tone: "wait", head: answered ? "Answered, waiting for the agent" : "Waiting for an answer", body: t.error || asked };
  return null;
}

/// The agent's own question stays on Overview until it goes on (#415), with
/// what it offers to pick from and then what was picked (#463): the daemon
/// records them in the journal, not on the task.
function outcomeNow(t, run) {
  const asked = questionState(journal, run?.id);
  if (!asked) return outcomeOf(t, run);
  const offers = asked.choice ? numbered(asked.choice.options).join("\n") : "";
  const then = asked.answered ? (asked.picked ? `Picked: ${asked.picked.join(", ") || "none of them"}` : "") : "";
  return outcomeOf(t, run, [asked.question, offers, then].filter(Boolean).join("\n\n"), asked.answered);
}

function capitalised(text) { return text ? text[0].toUpperCase() + text.slice(1) : text; }

function detailsHtml(t, r) {
  const rows = [["Id", shortId(t.id)], ["Scope", scopeLink(t.scope)], ["Agent", `${agentLink(t.scope, t.agent)} on ${esc(t.runtime)}`],
    ["Schedule", isDirect(t) ? "none: the agent opened it for its own work" : `${esc(scheduleLabel(t.schedule))}${t.schedule_paused ? " (paused)" : ""}`]];
  if (t.next_run_at && !t.schedule_paused) rows.push(["Next run", timeText(t.next_run_at)]);
  if (t.estimate?.time) rows.push(["Estimate", `${shortSpan(t.estimate.time.low)}–${shortSpan(t.estimate.time.high)} (expected ${shortSpan(t.estimate.time.expected)})${t.estimate_origin ? ` · ${originText(t.estimate_origin)}` : ""}`]);
  else if (t.estimate_seconds) rows.push(["Estimate", shortSpan(t.estimate_seconds)]);
  if (t.ack_timeout_seconds) rows.push(["Acknowledge within", `${t.ack_timeout_seconds}s`]);
  if (t.timeout_seconds) rows.push(["Run timeout", `${t.timeout_seconds}s`]);
  const from = createdFrom(t, state.tasks);
  if (from) rows.push(["Created during", taskLink(t.created_from, null, { label: from })]);
  if (!isDirect(t)) rows.push(["Worktree", t.worktree ? "its own git worktree" : "none"]);
  if (t.knowledge_hints) rows.push(["Knowledge", "knowledge hints"]);
  if (t.deliver) rows.push(["Delivers", `its result to ${esc(t.deliver)} (owner-approved)`]);
  const labels = Object.entries(t.labels || {});
  if (labels.length) rows.push(["Labels", labels.map(([k, v]) => `<span class="tag">${esc(k)}=${esc(v)}</span>`).join(" ")]);
  if (t.workflow_origin) {
    // R9: this task's provenance, when a workflow spawned it -- linking
    // back to the run that did, falling back to bare ids if that
    // definition is not one this view has ever cached (deleted, or the
    // Workflows tab simply has not been opened this session).
    const origin = describeWorkflowOrigin(t.workflow_origin);
    rows.push(["Workflow", `<a href="${esc(origin.href)}">${esc(origin.label)}</a>`]);
  }
  // Where this attempt worked, for a person who wants to go and look.
  if (r?.worktree_branch) rows.push(["Branch", `<code>${esc(r.worktree_branch)}</code>`]);
  if (r?.worktree_path) rows.push(["Path", `<code title="${esc(r.worktree_path)}">${relPath(r.worktree_path)}</code>`]);
  return rows.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${v}</dd>`).join("");
}

export function renderModal() {
  if (!state.open || !view || !$("m-meta")) return;
  const t = state.tasks.get(state.open);
  if (!t) {
    // Said once the list is here: until then it may only not have arrived.
    if (!state.tasksLoading) view.head("No such task", `It was deleted, or the link is from another instance.`);
    for (const id of ["m-run", "m-release", "m-anyway", "m-cancel", "m-reopen", "m-edit"]) $(id).hidden = true;
    return;
  }
  view.head(`${refLinks(t.title, t.scope)} ${statusBadge(t.status)}`,
    `${scopeLink(t.scope)} · ${agentLink(t.scope, t.agent)} · ${esc(isDirect(t) ? "direct work, in its own conversation" : waitingLabel(t, state.tasks) || scheduleWords(t.schedule))}${pausedTag(t)}`);

  const active = state.runs.find(r => !TERMINAL.includes(r.status));
  const can = taskActions(t, active);
  // Run or Cancel, whichever applies, is the one primary button; beside it
  // Reopen where that applies, else Edit. The rest is in the menu.
  $("m-run").hidden = can.cancel || can.release || can.anyway || isDirect(t);
  $("m-release").hidden = !can.release;
  $("m-anyway").hidden = !can.anyway;
  $("m-run").disabled = !can.run;
  $("m-run").className = "btn primary";
  $("m-cancel").hidden = !can.cancel;
  $("m-cancel").disabled = !can.cancel;
  $("m-cancel").className = "btn primary";
  $("m-cancel").textContent = isDirect(t) ? "Close task" : "Cancel run";
  $("m-cancel").title = isDirect(t) ? "Ends the task only. The agent's conversation goes on." : "";
  $("m-reopen").hidden = !can.reopen;
  $("m-edit").hidden = can.reopen;
  const items = [can.reopen && { label: "Edit", action: "edit" }, can.close && { label: "Close…", action: "close" }, { label: "Delete", action: "delete", danger: true }];
  setHtml($("m-more"), menu(items.filter(Boolean)));
  if (!can.close) $("m-close-form").hidden = true;

  const r = selectedRun();
  const outcome = outcomeNow(t, r);
  let meta = outcome ? `<div class="outcome o-${esc(outcome.tone)}"><div class="o-head">${esc(capitalised(outcome.head))}</div>${
    outcome.body ? fold(outcome.body, 6, `outcome:${r?.id || t.id}`, { scope: t.scope }) : ""}</div>` : "";
  const idle = notStartedNote(t, state.tasks);
  if (idle) meta += `<p class="m-note">${esc(idle)}</p>`;
  if (active) meta += `<p class="m-note">${statusBadge(active.status)} Attempt ${active.attempt} on ${agentLink(t.scope, t.agent)}, started ${timeText(active.started_at, { relative: true })}</p>`;
  if (t.instructions) meta += `<h3 class="m-h">Instructions</h3><div class="m-text">${fold(t.instructions, 8, `instructions:${t.id}`, { scope: t.scope })}</div>`;
  setHtml($("m-meta"), meta);

  const usageEntry = state.taskUsage?.runs?.find(entry => entry.run_id === r?.id);
  const total = state.taskUsage && state.taskUsage.task_id === t.id ? taskUsageLine(state.taskUsage.total) : null;
  setHtml($("m-usage"), r ? `<h3 class="m-h">Usage</h3>${usageHtml(r.usage, usageEntry)}${total ? `<div class="sub">${esc(total)}</div>` : ""}` : "");
  setHtml($("m-details"), detailsHtml(t, r));

  const shown = journalAll.has(`runs:${t.id}`) ? state.runs : state.runs.slice(0, 20);
  setHtml($("m-runs"), state.runs.length ? shown.map(run => {
    const secs = run.ended_at
      ? shortSpan(Math.round((new Date(run.ended_at) - new Date(run.started_at)) / 1000))
      : since(run.started_at);
    return `<button class="${run.id === state.run ? "on" : ""}" data-run="${esc(run.id)}" aria-pressed="${run.id === state.run}">
      ${statusBadge(run.status)} <span>Attempt ${run.attempt}</span>
      <span class="sub">${esc(run.trigger)} · ${timeText(run.started_at)} · ${secs}</span>
    </button>`;
  }).join("") + (shown.length < state.runs.length ? `<button type="button" class="kb-more" id="m-runs-all">Show all (${state.runs.length})</button>` : "")
    : `<div class="sub">Not run yet.</div>`);

  $("m-runs").onclick = (e) => {
    const run = e.target.closest("button[data-run]");
    if (run) chooseRun(run.dataset.run);
    else if (e.target.closest("#m-runs-all")) { journalAll.add(`runs:${t.id}`); renderModal(); }
  };
  // The journal leaves out what the block above already says.
  if (journal.length) renderJournal();
  else view.tabs(tabsNow());
}

/// The tab row's counts, and the dot where something waits for a person.
function tabsNow() {
  const t = state.tasks.get(state.open);
  return PANES.map((p) => ({
    ...p,
    count: p.id === "journal" ? (journal.length || undefined) : p.id === "runs" ? (state.runs.length || undefined) : undefined,
    dot: p.id === "overview" && t?.status === "blocked",
  }));
}

/// A journal message with the instance root taken off the paths in it: the
/// same forty characters in front of every worktree say nothing.
const insideRoot = (message) => (state.root ? (message || "").split(`${state.root.replace(/\/+$/, "")}/`).join("") : message);

/// The text the outcome block already shows, taken out of a journal line.
export function withoutShown(message, shown) {
  const text = shown?.trim() || "";
  if (text.length < 12 || !message) return message;
  const [first] = text.split("\n\n");
  let out = message.split(text).join("(see above)");
  if (first.length >= 12) out = out.split(first).join("(see above)");
  return out;
}

/// One journal line. `owner` is a person acting through Factory -- the
/// Operations actions and `--reason` on the CLI (`#106`) -- and is marked
/// apart from the daemon and the agent, since "who did this" is the point
/// of those entries. The message already carries who asked and why; an
/// answer's own text is never in it, and the line says so.
function entryHtml(e, shown, scope) {
  const tone = entryTone(e);
  // What an answer picked is on the record; what somebody typed never is.
  const picked = e.kind === "answer" ? pickedLines(e, journal) : null;
  const offers = ["blocked", "orchestrator_escalated"].includes(e.kind) ? numbered(entryChoice(e)?.options) : [];
  const note = picked ? `<div class="sub">Picked: ${esc(picked.join(", ") || "none of them")}</div>`
    : offers.length ? `<div class="sub">Offers ${esc(offers.join(", "))}</div>`
      : e.kind === "answer" ? `<div class="sub">What was typed is not recorded — only that someone answered, and why.</div>` : "";
  return `
        <div class="entry${tone ? ` e-${tone}` : ""}">
          <div class="when">${timeText(e.at)} · <span class="who" data-source="${esc(e.source)}">${esc(e.source)}</span> · ${esc(entryKindLabel(e.kind))}</div>
          ${fold(withoutShown(insideRoot(e.message), shown), 2, `entry:${e.id || e.at}`, { scope })}${note}
        </div>`;
}

function renderJournal() {
  const host = $("m-journal");
  const t = state.tasks.get(state.open);
  if (!host) return;
  view?.tabs(tabsNow());
  if (!journal.length) { setHtml(host, `<div class="entry sub">No entries yet.</div>`); return; }
  const shown = t ? outcomeNow(t, selectedRun())?.body : "";
  const newest = journal.slice().reverse();
  const all = journalAll.has(state.open);
  setHtml(host, (all ? newest : newest.slice(0, JOURNAL_FOLD)).map(e => entryHtml(e, shown, t?.scope)).join("")
    + (!all && newest.length > JOURNAL_FOLD ? `<button type="button" class="kb-more" id="m-journal-all">Show all (${newest.length})</button>` : ""));
  host.onclick = (e) => { if (e.target.closest("#m-journal-all")) { journalAll.add(state.open); renderJournal(); } };
}

export async function loadJournal() {
  if (!$("m-journal")) return;
  try {
    let entries;
    if (state.run) {
      // A run's own lines, and the task's lines that belong to no run --
      // a schedule paused or resumed, a slot skipped, a run asked for before
      // it existed. Without the second read those never show once the task
      // has run, since a run is always selected then.
      // `task_only` reads those alone, so a chatty run elsewhere in the
      // task's journal cannot crowd them out of the newest two hundred.
      const [run, task] = await Promise.all([
        api(`/api/runs/${state.run}/entries?limit=200`),
        api(`/api/tasks/${state.open}/entries?limit=200&task_only=true`).catch(() => ({ entries: [] })),
      ]);
      entries = [...run.entries, ...(task.entries || []).filter(e => !e.run_id)]
        .sort((a, b) => Date.parse(a.at) - Date.parse(b.at));
    } else {
      entries = (await api(`/api/tasks/${state.open}/entries?limit=200`)).entries;
    }
    journal = entries;
    renderJournal();
    // The question to show on Overview came with these lines.
    if (state.tasks.get(state.open)?.status === "blocked") renderModal();
  } catch (e) {
    $("m-journal").innerHTML = `<div class="err">${esc(e.message)}</div>`;
  }
}
