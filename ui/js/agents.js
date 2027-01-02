//! The roster and the agent: one line per agent with what it is doing and one
//! button, and behind its name the agent itself in the detail overlay (#415)
//! -- now, its tasks, its setup and, for a standing one, its chat and its terminal. All the
//! actions live there, per standing instance (#330): its own Terminal, Connect
//! and Stop / Start, and a word before stopping one that somebody would lose
//! something by.

import { $, esc, api, state, since, statusBadge } from "./core.js";
import { inScope, scopeLabel, writeHash } from "./scopes.js";
import { readinessTag } from "./sandboxes.js";
import { dateBadges } from "./dates.js";
import { scrim, closeModal, dropModal } from "./modal.js";
import { terminalBlock, wireTerminal, setTerminal } from "./terminal.js";
import { showChat, stopChat } from "./chat.js";
import { openDetail, registerDetail, showLayer } from "./detail.js";
import { openCreate } from "./task-form.js";
import { agentConfigurePayload, agentDeletePayload } from "./agent-config.js";
import {
  canRename, canStart, isSpare, connectLines, findInstance, harnessChoices, harnessesOf, harnessPayload, harnessWarning,
  instanceActions, instanceDetail, instanceSummary, instancesOf, isLive, liveIds, modelChoices, OTHER_MODEL, primaryAction,
  renameNotice, renamePayload, rosterRows, rosterTab, ROSTER_TABS, rowState, runsOn, scalePayload, startInstancePayload,
  stopPrompt,
} from "./agents-model.js";
import { agentLayer, readAgentLayer, tabsHtml } from "./ui-model.js";
// The roster and the wiring open each other: the wiring builds the rail at
// boot, and this is the other place /api/agents is refetched, which is the
// only thing the rail's tree is made of. A cycle ES modules handle, because
// nothing here runs until a page is shown.
import { rebuildRail } from "./app.js";
import {
  agentLink, closeList, confirmDialog, findDeclared, menu, onMenu, onMore, paged, scopeLink, setHtml, taskLink,
  timeText, toast,
} from "./ui.js";
import { stat } from "./infra-model.js";

/// Which instances have their Connect panel open, by id; kept across the
/// re-renders an event causes, so a panel does not close under the reader.
const connectOpen = new Set();
/// A stop waiting on the person's word (#330): `{ key, ids, prompt }`, shown
/// in place where its Stop button was. One at a time.
let confirming = null;
/// What the last rename in each scope said (#351), by scope: shown at the top
/// of that scope until dismissed, so a workflow still naming the old agent is
/// not lost the moment the dialog closes.
const renamed = new Map();

export async function loadAgents() {
  try {
    const board = await api("/api/agents");
    state.scopes = board.scopes;
    state.roles = board.roles || [];
    // Only the scopes whose roles differ from the instance's are listed; the
    // rest have exactly `roles`. See `rolesFor`.
    state.scopeRoles = board.scope_roles || {};
    // Served once alongside the scopes now, not copied onto each of them --
    // see `Payload::Scopes` -- so `available` comes off the board itself.
    state.adapters = board.available;
    // A scope added or dropped in the config has to reach the rail, not just
    // the roster underneath it.
    rebuildRail();
    renderAgents();
    renderAgent();
  } catch (e) {
    $("agents").innerHTML = `<div class="err">${esc(e.message)}</div>`;
  }
}


/// The roles in effect in one scope -- exactly what `set_agent_role` will
/// accept for an agent there, so the picker never offers a role the daemon
/// then refuses.
export function rolesFor(scope) {
  return (state.scopeRoles && state.scopeRoles[scope]) || state.roles || [];
}

// ------------------------------------------------------------------ roster

let tab = "up";
let filter = "";

/// Which tab the URL names; the first one is not written.
export function rosterTail() { return tab === ROSTER_TABS[0].id ? [] : [tab]; }

export function readRosterTail([name], again) {
  tab = rosterTab(name);
  if (again) renderAgents();
}

function warnTags(a) {
  const tags = [];
  const only = instancesOf(a).length === 1 ? instancesOf(a)[0] : null;
  if (only?.attended) tags.push(seenTag(only));
  if (instancesOf(a).some((i) => i.surplus)) tags.push(`<span class="tag warn" title="Above the count: stopped once nobody is using it">draining</span>`);
  if (a.sandbox && a.sandbox !== "none" && a.sandbox !== "openshell") tags.push(`<span class="tag warn" title="declared, not enforced">${esc(a.sandbox)}</span>`);
  const ready = readinessTag(a).trim();
  if (ready && a.readiness?.state !== "ready") tags.push(ready);
  return tags.join(" ");
}

/// What it is doing now, in one line: its run, its sessions, or how many of
/// its instances are up.
function doingHtml(a) {
  const standing = a.lifetime !== "task";
  if (a.active.length) {
    const job = a.active.find((w) => w.status === "blocked") || a.active[0];
    const more = a.active.length > 1 ? ` <span class="sub">+${a.active.length - 1}</span>` : "";
    return `${taskLink(job.task_id, job.run_id, { label: job.task_title, scope: a.scope })} <span class="sub">${since(job.started_at)}</span>${more}`;
  }
  const summary = instanceSummary(a);
  // The state already says how many are up; only what is missing is added.
  if (summary?.several) return summary.up < summary.wanted ? `<span class="sub">${summary.wanted - summary.up} of ${summary.wanted} not up</span>` : "";
  const only = standing ? instancesOf(a)[0] : null;
  if (only) return `<span class="sub">${esc(instanceDetail(only))}</span>`;
  return standing && isLive(a) ? `<span class="sub">up and waiting${a.started_at ? " · " + since(a.started_at) : ""}</span>` : "";
}

/// The one button that fits, for the row and for the head of the overlay.
function primaryButton(scope, a) {
  const only = a.lifetime !== "task" && !instanceSummary(a)?.several ? instancesOf(a)[0] : null;
  const primary = primaryAction(a);
  if (primary === "term") return `<button class="btn" data-act="term" data-id="${esc(only ? only.id : a.id || "")}">Terminal</button>`;
  if (primary === "start") {
    return only
      ? `<button class="btn" data-act="start" data-scope="${esc(scope)}" data-name="${esc(a.name)}" data-instance="${esc(String(only.instance))}">Start</button>`
      : `<button class="btn" data-act="start" data-scope="${esc(scope)}" data-name="${esc(a.name)}" ${canStart(a) ? "" : "disabled"}>Start</button>`;
  }
  // The agent's own name, which is what a task resolves: its harness would be
  // a different agent, or the bare adapter, once they differ.
  return `<button class="btn" data-act="task" data-scope="${esc(scope)}" data-agent="${esc(a.name)}">Start task…</button>`;
}

function agentRow(a) {
  const status = rowState(a);
  const summary = instanceSummary(a);
  return `<tr class="row" data-open="${esc(JSON.stringify(agentLayer(a.scope, a.name)))}">
    <td class="ag-state">${summary?.several ? stat(summary.up ? "ok" : "none", `${summary.up} up`) : stat(status.tone, status.word)}</td>
    <td class="ag-name">${agentLink(a.scope, a.name)} ${warnTags(a)}</td>
    <td class="ag-scope">${scopeLink(a.scope)}</td>
    <td class="ag-role${a.role === "worker" ? " quiet" : ""}">${esc(a.role || "worker")}</td>
    <td class="ag-doing"><div>${doingHtml(a)}</div></td>
    <td class="ag-acts">${primaryButton(a.scope, a)}</td>
  </tr>`;
}

function agentTable(rows) {
  return `<section><table class="agent-rows">
    <thead><tr><th>State</th><th>Agent</th><th>Scope</th><th class="ag-role">Role</th><th>Doing</th><th></th></tr></thead>
    <tbody>${rows.map(agentRow).join("")}</tbody></table></section>`;
}

export function renderAgents() {
  if (state.tab !== "roster") return;
  const scopes = state.scopes.filter((s) => inScope(s.name));
  const all = rosterRows(scopes, "all");
  const counts = Object.fromEntries(ROSTER_TABS.map((t) => [t.id, rosterRows(scopes, t.id).filter((a) => !isSpare(a)).length]));
  const failing = all.some((a) => ["bad"].includes(rowState(a).tone));
  setHtml($("roster-tabs"), tabsHtml(ROSTER_TABS.map((t) => ({ ...t, count: counts[t.id], dot: t.id === "all" && failing ? "bad" : false })), tab, "Roster"));
  const found = rosterRows(scopes, tab, filter);
  // A search finds anything; otherwise the undeclared defaults wait at the end.
  const spare = filter ? [] : found.filter(isSpare);
  const rows = found.filter((a) => !spare.includes(a));
  const search = $("roster-filter");
  if (search) search.hidden = !filter && counts[tab] <= 20;
  const create = $("roster-new");
  if (create) create.hidden = !state.scope;
  const list = paged(`roster:${tab}`, rows);
  const nothing = filter ? `No agent matches “${esc(filter.trim())}”.`
    : !all.length ? (state.scope ? `No agents in ${esc(scopeLabel())}.` : "This instance has no configured scopes.")
      : tab === "up" ? "No agent is up or working." : "No agents here.";
  setHtml($("agents"), [...renamed.keys()].filter(inScope).map(renamedBlock).join("")
    + (rows.length ? agentTable(list.rows) + list.more : `<div class="empty">${nothing}</div>`)
    + (spare.length ? `<button type="button" class="kb-more spare-toggle" aria-expanded="${spareOpen}" data-spare>${spare.length} undeclared default agent${spare.length === 1 ? "" : "s"}</button>${spareOpen ? agentTable(spare) : ""}` : ""));
}

export function wireRoster() {
  const host = $("view-roster");
  $("roster-tabs").onclick = (e) => {
    const button = e.target.closest("[data-tab]");
    if (!button) return;
    tab = button.dataset.tab;
    writeHash();
    renderAgents();
  };
  $("roster-filter").oninput = (e) => { filter = e.target.value; closeList(`roster:${tab}`); renderAgents(); };
  $("roster-new").onclick = () => openAgentCreate(state.scope);
  onMore(host, renderAgents);
  host.addEventListener("click", (e) => {
    if (e.target.closest("[data-spare]")) { spareOpen = !spareOpen; return renderAgents(); }
    return actOn(e) || openRow(e);
  });
}

/// A click on a `[data-act]` button; `true` when there was one.
function actOn(e) {
  const el = e.target.closest("button[data-act]");
  if (!el) return false;
  agentAction(el);
  return true;
}

/// A row opens what it is about, wherever no link or button of its own was hit.
function openRow(e) {
  const row = e.target.closest("tr[data-open]");
  if (row && !e.target.closest("a, button, input, select, label")) showLayer(JSON.parse(row.dataset.open));
}

// --------------------------------------------------------------- the agent

/// Whether the undeclared defaults are shown.
let spareOpen = false;

/// The overlay while an agent is in it: whose, and what is looked at.
let open = null;

const PANE = { now: "Now", tasks: "Tasks", setup: "Setup", chat: "Chat", terminal: "Terminal" };
/// The ones that are about one instance, which their address then names.
const OF_ONE = ["now", "chat", "terminal"];

function openAgentLayer(args) {
  const at = readAgentLayer(args);
  const a = findDeclared(at.scope, at.name);
  const panes = (a ? (a.lifetime === "task" ? ["now", "tasks", "setup"] : ["now", "tasks", "setup", "chat", "terminal"]) : ["now"])
    .map((id) => ({ id, label: PANE[id] }));
  const view = openDetail({
    init: () => { open = { ...at, view: null, pointed: "", timer: null }; },
    kind: "agent", what: "Agent", panes, tab: at.tab,
    args: () => agentLayer(open.scope, open.name, open.view?.tab || open.tab, OF_ONE.includes(open.view?.tab) ? open.instance : null).slice(1),
    onTab: () => renderAgent(),
  });
  open.view = view;
  const here = open;
  view.el.addEventListener?.("click", (e) => actOn(e) || openRow(e));
  view.el.addEventListener?.("change", (e) => {
    const picker = e.target.closest("select[data-act]");
    if (!picker) return;
    picker.blur();
    agentAction(picker);
  });
  onMenu(view.el, (action, data) => agentAction({ dataset: { ...data, act: action } }));
  onMore(view.el, () => renderAgent());
  renderAgent();
  // Ages move and a session can die with no event to say so.
  here.timer = setInterval(() => {
    if (open !== here || !here.view.el.isConnected) return clearInterval(here.timer);
    loadAgents();
  }, 10000);
}

registerDetail("agent", {
  open: openAgentLayer,
  apply: (args) => {
    const at = readAgentLayer(args);
    if (!open?.view.el.isConnected || at.scope !== open.scope || at.name !== open.name) return false;
    if (at.instance) open.instance = at.instance;
    open.view.show(at.tab);
    renderAgent();
    return true;
  },
});

/// Everything the agent overlay says, from the roster's newest answer. Parts
/// that did not change are left as they stand.
export function renderAgent() {
  if (!open || state.layer?.kind !== "agent" || !open.view.el.isConnected) return;
  const { view, scope, name } = open;
  const a = findDeclared(scope, name);
  if (!a) {
    view.head(esc(name), `${scopeLink(scope)}`);
    setHtml($("m-actions"), "");
    setHtml(view.pane("now"), `<p class="empty">No agent by this name is declared in ${esc(scope)} any more.</p>`);
    view.show("now");
    return;
  }
  const status = rowState(a);
  const standing = a.lifetime !== "task";
  const instances = standing ? instancesOf(a) : [];
  const several = Boolean(instanceSummary(a)?.several);
  const only = !several ? instances[0] : null;
  // Several instances are said as the roster says them: how many are up.
  const many = instanceSummary(a);
  view.head(`${esc(a.name)} ${many?.several ? stat(many.up ? "ok" : "none", `${many.up} up`) : stat(status.tone, status.word)}`,
    `${scopeLink(scope)} · ${esc(harnessesOf(a).join(", "))} · ${standing ? esc(a.lifetime) : "starts with its tasks"}`);

  const primary = primaryAction(a);
  const items = [];
  if (only) items.push(...instanceItems(scope, a, only, primary).filter((i) => i.action !== "term"));
  else if (standing) {
    items.push({ label: "Start", action: "start", data: { scope, name }, disabled: !canStart(a) });
    items.push({ label: "Stop", action: "stop", data: { ids: liveIds(a).join(" ") }, disabled: !liveIds(a).length });
  }
  // The overlay names whose it is, so no scope has to be picked first (#415).
  if (canRename(a, scope, scope)) {
    items.push({ label: "Rename…", action: "rename", data: { scope, name } });
    items.push({ label: "Delete", action: "delete", data: { scope, name }, danger: true });
  }
  setHtml($("m-actions"), `${primary === "task" ? "" : `<button class="btn" data-act="task" data-scope="${esc(scope)}" data-agent="${esc(name)}">Start task…</button>`}
    ${primaryButton(scope, a)}${menu(items, { label: `More actions for ${a.name}` })}`);

  const tasks = [...state.tasks.values()].filter((t) => t.scope === scope && t.agent === name)
    .sort((x, y) => String(y.last_run_at || y.updated_at).localeCompare(String(x.last_run_at || x.updated_at)));
  const tabs = view.pane("terminal") ? ["now", "tasks", "setup", "chat", "terminal"] : ["now", "tasks", "setup"];
  view.tabs(tabs.map((id) => ({
    id, label: PANE[id], count: id === "tasks" ? tasks.length : undefined,
    dot: id === "now" && (a.error || a.active.some((w) => w.status === "blocked")) ? (a.error ? "bad" : "warn") : false,
  })));

  setHtml(view.pane("now"), nowHtml(scope, a, instances, several, tasks));
  setHtml(view.pane("tasks"), tasksHtml(tasks));
  setHtml(view.pane("setup"), setupHtml(scope, a, standing, instances));
  if (view.tab === "terminal") renderAgentTerminal(scope, a, instances);
  if (view.tab === "chat") renderAgentChat(a, instances);
  else stopChat();
}

const facts = (rows) => `<dl class="d-facts">${rows.filter((r) => r && r[1] !== "").map(([k, v]) => `<dt>${esc(k)}</dt><dd>${v}</dd>`).join("")}</dl>`;

function nowHtml(scope, a, instances, several, tasks) {
  const only = !several ? instances[0] : null;
  const working = a.active.map((w) => `<li>${statusBadge(w.status)} <span class="d-name">${taskLink(w.task_id, w.run_id, { label: w.task_title, scope })}</span>
    <span class="sub">${esc(w.trigger)} · since ${timeText(w.started_at)}</span></li>`).join("");
  const blocked = tasks.filter((t) => t.status === "blocked" && !a.active.some((w) => w.task_id === t.id));
  const waits = blocked.slice(0, 5).map((t) => `<li>${statusBadge(t.status)} <span class="d-name">${taskLink(t)}</span></li>`).join("");
  const pending = tasks.filter((t) => t.status === "pending").length;
  const rows = [];
  if (only) rows.push(["Session", esc(instanceDetail(only)) || esc(only.state || "unknown")]);
  else if (!instances.length && isLive(a)) rows.push(["Session", `up and waiting${a.started_at ? " · " + since(a.started_at) : ""}`]);
  if (pending) rows.push(["Queued", `${pending} task${pending === 1 ? "" : "s"} not started`]);
  const lines = several ? `<h3 class="m-h">Instances</h3>${scalerHtml(scope, a)}<div class="instances">${instances.map((i) => `
    <div class="instance${i.instance === open.instance ? " on" : ""}">
      <div class="line">
        <span class="sub" title="${esc(i.id)}">#${esc(String(i.instance))}</span>
        ${instanceState(i)}
        ${i.surplus ? `<span class="tag warn" title="Above the count: stopped once nobody is using it">draining</span>` : ""}
        ${seenTag(i)}
        <span class="sub ag-doing">${esc(instanceDetail(i))}</span>
        ${instanceButtons(scope, a, i)}
      </div>
      ${i.error ? `<div class="err">${esc(i.error)}</div>` : ""}
      ${instanceExtras(i)}
    </div>`).join("")}</div>` : "";
  // A Stop over more than one instance waits here.
  const rowConfirm = confirming && several && confirming.ids.length > 1 && confirming.key === liveIds(a).join(" ")
    ? confirmBlock(confirming) : "";
  return `${a.error && !several ? `<div class="err">${esc(a.error)}</div>` : ""}
    ${only ? instanceExtras(only) : ""}${rowConfirm}
    <h3 class="m-h">Working on</h3>${working ? `<ul class="d-list">${working}</ul>` : `<p class="sub">Nothing right now.</p>`}
    ${waits ? `<h3 class="m-h">Waiting for you</h3><ul class="d-list">${waits}</ul>` : ""}
    ${rows.length ? facts(rows) : ""}${lines}`;
}

function tasksHtml(tasks) {
  if (!tasks.length) return `<p class="empty">${state.tasksLoading ? "Loading tasks…" : "No tasks for this agent yet."}</p>`;
  const list = paged(`agent:${open.scope}/${open.name}`, tasks);
  return `<ul class="d-list">${list.rows.map((t) => `<li>${statusBadge(t.status)} <span class="d-name">${taskLink(t)}</span>
    <span class="sub">${t.last_run_at ? timeText(t.last_run_at, { relative: true }) : "never run"}</span></li>`).join("")}</ul>${list.more}`;
}

/// The count, and − / + where the declaration is this scope's own to rewrite:
/// the scale goes into its config, like Delete does.
function scalerHtml(scope, a, labelled = true) {
  const summary = instanceSummary(a);
  if (!summary || !(summary.several || a.deletable)) return "";
  return `<span class="scaler" title="Standing sessions kept up: instances in the scope's config">
    <span class="sub">${esc(labelled ? summary.label : summary.label.replace(/^instances /, ""))}</span>
    ${a.deletable ? `
      <button class="btn" data-act="scale" data-by="-1" data-scope="${esc(scope)}" data-name="${esc(a.name)}" data-wanted="${summary.wanted}" ${summary.wanted > 1 ? "" : "disabled"} title="One fewer" aria-label="One instance fewer">−</button>
      <button class="btn" data-act="scale" data-by="1" data-scope="${esc(scope)}" data-name="${esc(a.name)}" data-wanted="${summary.wanted}" title="One more" aria-label="One instance more">+</button>` : ""}
  </span>`;
}

/// What each standing instance runs on, and the way to change it.
function runsOnHtml(a, instances) {
  const several = instances.length > 1;
  return instances.map((i) => {
    const on = runsOn(i, a);
    return `<div class="runs-on">${several ? `<span class="sub">#${esc(String(i.instance))}</span>` : ""}
      <span>${esc(on.text)}</span>
      ${on.chosen ? `<span class="tag" title="Chosen for this instance. The config says ${esc(runsOn(null, a).text)}">chosen here</span>` : ""}
      ${i.surplus ? "" : `<button class="btn" data-act="harness" data-id="${esc(i.id)}" aria-label="Change harness and model of ${esc(i.id)}">Change…</button>`}</div>`;
  }).join("");
}

function setupHtml(scope, a, standing, instances) {
  const role = standing && a.id
    ? `<select class="rolepick" data-act="role" data-id="${esc(a.id)}" title="What this agent is allowed to do" aria-label="Role of ${esc(a.name)}">
        ${rolesFor(scope).map((r) => `<option value="${esc(r.name)}" ${r.name === a.role ? "selected" : ""} title="${esc(r.describe)}">${esc(r.name)}</option>`).join("")}
        ${a.assigned_role ? `<option value="">use the config's</option>` : ""}
      </select>`
    : esc(a.role || "worker");
  const connect = instances.filter(isLive).flatMap((i) => connectLines(i)).map((l) => `
    <div class="attach"><span class="sub">${esc(l.label)}</span><code>${esc(l.command)}</code>
      <button class="btn" data-act="copy" data-copy="${esc(l.command)}">Copy</button></div>`).join("");
  const badges = dateBadges({ scope, agent: a.name });
  return `${facts([
    ["Scope", scopeLink(scope)],
    instances.length ? ["Runs on", runsOnHtml(a, instances)] : ["Runs on", esc(runsOn(null, a).text)],
    ["Role", role],
    ["Lifetime", standing ? `${esc(a.lifetime)}${a.autostart ? " · starts with the daemon" : ""}` : "task"],
    ["Instances", standing ? scalerHtml(scope, a, false) : ""],
    ["Sandbox", a.sandbox && a.sandbox !== "none" ? `${esc(a.sandbox)} ${readinessTag(a)}` : "none"],
    ["Notes", agentNotes(a)],
    ["Important dates", badges],
  ])}
    ${connect ? `<h3 class="m-h">Connect</h3>${connect}` : ""}
    ${renamedBlock(scope)}
    ${a.description ? `<p class="m-note">${esc(a.description)}</p>` : ""}`;
}

/// What else is worth knowing about the declaration.
function agentNotes(a) {
  const notes = [];
  if (a.assigned_role) notes.push(`<span title="given with factory agent role, not declared in the config">role given by hand</span>`);
  if (a.is_default) notes.push("the scope's default");
  if (a.source && a.source !== "builtin" && a.source !== "missing") notes.push("plugin");
  if (!a.declared) notes.push(`<span title="the bare harness: nothing in the config declares it">undeclared</span>`);
  return notes.join(" · ");
}

/// The instance the chat or the terminal is of: the one asked for, else one
/// that is up.
function shownInstance(instances) {
  return instances.find((i) => i.instance === open.instance) || instances.find(isLive) || instances[0];
}

/// `act` is what a press on another instance does.
function instancePicker(instances, id, act) {
  return instances.length > 1 ? `<div class="seg" role="group" aria-label="Instance">${instances.map((i) =>
    `<button type="button" data-act="${act}" data-id="${esc(i.id)}" class="${i.id === id ? "on" : ""}" aria-pressed="${i.id === id}">#${esc(String(i.instance))}</button>`).join("")}</div>` : "";
}

/// Its chat, likewise: `showChat` leaves one that is already up alone.
function renderAgentChat(a, instances) {
  const pane = open.view.pane("chat");
  const instance = shownInstance(instances);
  if (!$("a-chat")) pane.innerHTML = `<div id="a-chat-instances"></div><div class="c-chat" id="a-chat"></div>`;
  if (instance) open.instance = instance.instance;
  const id = instance?.id || a.id;
  setHtml($("a-chat-instances"), instancePicker(instances, id, "chat"));
  showChat($("a-chat"), id, instance ? isLive(instance) : isLive(a));
}

/// The terminal of one instance, built once so that an update leaves the
/// stream and what is on it alone.
function renderAgentTerminal(scope, a, instances) {
  const pane = open.view.pane("terminal");
  const instance = shownInstance(instances);
  const id = instance?.id || a.id;
  if (!$("t-term")) {
    pane.innerHTML = `<div class="a-bar"><div id="a-instances"></div>
      <button class="btn" id="a-stop">Stop</button><button class="btn" id="a-restart">Restart</button></div>
      <div class="err" id="a-err"></div><div id="a-confirm"></div>
      ${terminalBlock("Terminal")}`;
    wireTerminal();
    wireTerminalButtons();
  }
  if (instance) open.instance = instance.instance;
  setHtml($("a-instances"), instancePicker(instances, id, "term"));
  const live = instance ? isLive(instance) : isLive(a);
  $("a-stop").disabled = !live;
  const at = `${id}:${live}`;
  if (at === open.pointed) return;
  open.pointed = at;
  if (id && live) setTerminal("agent", id, true);
  else setTerminal("agent", null, false, "Not up, so there is no terminal. Start it to watch it.");
}

function wireTerminalButtons() {
  const current = () => findInstance(state.scopes, `${state.term?.id || ""}`) || null;
  const stop = async (id) => {
    await api("/api/agents/stop", { method: "POST", body: JSON.stringify({ id }) });
    loadAgents();
  };
  const fail = (e) => { $("a-err").textContent = e.message; };
  $("a-stop").onclick = async () => {
    const id = state.term?.id;
    if (!id) return;
    try {
      const prompt = await stopCost([id]);
      if (!prompt) return await stop(id);
      $("a-confirm").innerHTML = confirmBlock({ prompt });
      $("a-confirm").onclick = (e) => {
        const act = e.target.closest("button[data-act]")?.dataset.act;
        if (!act) return;
        // This confirmation is the pane's own; the roster's is not waiting.
        e.stopPropagation();
        $("a-confirm").innerHTML = "";
        if (act === "stop-confirm") stop(id).catch(fail);
      };
    } catch (e) { fail(e); }
  };
  // This instance only: stopped and brought back by its own number.
  $("a-restart").onclick = async () => {
    const found = current();
    if (!found) return;
    const id = found.instance.id;
    try {
      await api("/api/agents/stop", { method: "POST", body: JSON.stringify({ id }) });
      await api("/api/agents/start", {
        method: "POST",
        body: JSON.stringify(startInstancePayload(found.scope, found.agent.name, found.instance.instance)),
      });
      loadAgents();
      setTerminal("agent", id, true);
    } catch (e) { fail(e); }
  };
}

export async function agentAction(el) {
  const act = el.dataset.act;
  try {
    if (act === "start") {
      el.disabled = true;
      // One instance's Start names it; the row's starts every instance it keeps.
      const body = el.dataset.instance
        ? startInstancePayload(el.dataset.scope, el.dataset.name, el.dataset.instance)
        : { scope: el.dataset.scope, name: el.dataset.name };
      await api("/api/agents/start", { method: "POST", body: JSON.stringify(body) });
    } else if (act === "stop") {
      el.disabled = true;
      const ids = (el.dataset.ids || "").split(" ").filter(Boolean);
      // Asked first, stopped only if nobody would lose anything -- otherwise
      // the page says who or what, and waits for the person's word.
      const prompt = await stopCost(ids);
      if (prompt) {
        confirming = { key: el.dataset.ids, ids, prompt };
        // Asked where the agent is: the roster's Stop opens it first.
        const found = findInstance(state.scopes, ids[0]);
        if (found && state.layer?.kind !== "agent") showLayer(agentLayer(found.scope, found.agent.name));
        else open?.view.show("now");
        renderAgents();
        renderAgent();
        return;
      }
      await stopAll(ids);
    } else if (act === "stop-confirm") {
      const ids = confirming ? confirming.ids : [];
      confirming = null;
      el.disabled = true;
      await stopAll(ids);
    } else if (act === "stop-cancel") {
      confirming = null;
      renderAgents();
      renderAgent();
      return;
    } else if (act === "connect") {
      const id = el.dataset.id;
      if (connectOpen.has(id)) {
        connectOpen.delete(id);
      } else {
        connectOpen.add(id);
        // Shown and copied in one press: the first line is the one to paste.
        const found = findInstance(state.scopes, id);
        const first = found && connectLines(found.instance)[0];
        if (first) await navigator.clipboard?.writeText(first.command).catch(() => {});
      }
      renderAgents();
      renderAgent();
      return;
    } else if (act === "scale") {
      const payload = scalePayload(el.dataset.scope, el.dataset.name, Number(el.dataset.by), Number(el.dataset.wanted));
      el.disabled = true;
      const answer = await api("/api/agents/scale", { method: "POST", body: JSON.stringify(payload) });
      // Never forced: what a scale-down could not stop is said, not hidden.
      const scale = answer && answer.scale;
      if (scale && scale.kept && scale.kept.length) {
        toast(scale.kept.map(k => `${k.id} is still up: ${keptWords(k.why)}. It stops once it is idle.`).join("\n"), "warn");
      }
      if (scale && scale.warning) toast(`Scaled, but ${scale.warning}.`, "warn");
    } else if (act === "role") {
      el.disabled = true;
      await api("/api/agents/role", { method: "POST", body: JSON.stringify({ id: el.dataset.id, role: el.value }) });
    } else if (act === "term") {
      return openAgent(el.dataset.id);
    } else if (act === "chat") {
      return openAgent(el.dataset.id, "chat");
    } else if (act === "task") {
      return openCreate({ scope: el.dataset.scope, agent: el.dataset.agent });
    } else if (act === "configure") {
      return openAgentCreate(el.dataset.scope);
    } else if (act === "harness") {
      return openHarness(el.dataset.id);
    } else if (act === "rename") {
      return openRename(el.dataset.scope, el.dataset.name);
    } else if (act === "rename-dismiss") {
      renamed.delete(el.dataset.scope);
      renderAgents();
      renderAgent();
      return;
    } else if (act === "delete") {
      const payload = agentDeletePayload(el.dataset.scope, el.dataset.name);
      const sure = await confirmDialog({
        title: `Delete ${payload.name} from ${payload.scope}?`,
        body: "Any standing session will be stopped.",
        action: "Delete agent", danger: true,
      });
      if (!sure) return;
      el.disabled = true;
      await api("/api/agents/configure", {
        method: "DELETE",
        body: JSON.stringify(payload),
      });
      // What the overlay showed is gone.
      if (state.layer?.kind === "agent") closeModal();
    } else if (act === "copy") {
      await navigator.clipboard.writeText(el.dataset.copy).catch(() => {});
      const was = el.textContent; el.textContent = "Copied"; setTimeout(() => { el.textContent = was; }, 1200);
      return;
    }
  } catch (e) {
    toast(e.message, "bad");
  }
  loadAgents();
}

/// One instance's Connect and Stop / Start as menu items (#330), plus its
/// Terminal when the row's button is something else.
function instanceItems(scope, agent, instance, primary) {
  const can = instanceActions(instance);
  const why = can.connect
    ? "Show and copy the command that attaches a terminal to it"
    : (isLive(instance) ? "A shell pane has no named agent to attach to: use Terminal" : "Not up");
  return [
    primary === "term" ? null : { label: "Terminal", action: "term", data: { id: instance.id }, disabled: !can.terminal },
    { label: "Connect", action: "connect", data: { id: instance.id }, disabled: !can.connect, title: why },
    can.stop
      ? { label: "Stop", action: "stop", data: { ids: instance.id } }
      : primary === "start" ? null
        : { label: "Start", action: "start", data: { scope, name: agent.name, instance: String(instance.instance) } },
  ].filter(Boolean);
}

/// One instance's line, when there is more than one: the one button that fits
/// its state, and the rest behind the menu.
function instanceButtons(scope, agent, instance) {
  const up = isLive(instance);
  const button = up
    ? `<button class="btn" data-act="term" data-id="${esc(instance.id)}">Terminal</button>`
    : `<button class="btn" data-act="start" data-scope="${esc(scope)}" data-name="${esc(agent.name)}" data-instance="${esc(String(instance.instance))}">Start</button>`;
  const items = instanceItems(scope, agent, instance, up ? "term" : "start");
  return `<span class="ag-acts">${button}${menu(items, { label: `More actions for ${instance.id}` })}</span>`;
}

function instanceState(instance) {
  return stat(rowState({ lifetime: "permanent", state: instance.state }).tone, instance.state || "unknown");
}

/// A person seen at it within the last minute, said on its line.
function seenTag(instance) {
  return instance.attended ? `<span class="tag warn" title="${esc(instance.attended)}">attended</span>` : "";
}

/// What opens under one instance: its Connect panel, and a stop waiting on a
/// confirmation, if either is.
function instanceExtras(instance) {
  let out = "";
  if (connectOpen.has(instance.id)) {
    const lines = connectLines(instance);
    out += `<div class="connect">${lines.map(l => `
      <div class="attach"><span class="sub">${esc(l.label)}</span><code>${esc(l.command)}</code>
        <button class="btn" data-act="copy" data-copy="${esc(l.command)}">Copy</button></div>`).join("")
      || `<div class="sub">Nothing to attach with.</div>`}</div>`;
  }
  if (confirming && confirming.key === instance.id) out += confirmBlock(confirming);
  return out;
}

/// The page's own confirmation (never `window.confirm`): what stopping would
/// cost, line by line, and the two ways out.
function confirmBlock(pending) {
  return `<div class="confirm-stop">
    <b>${esc(pending.prompt.title)}</b>
    ${pending.prompt.lines.map(l => `<div>${esc(l)}</div>`).join("")}
    <div class="row-btns">
      <button class="btn danger" data-act="stop-confirm">Stop anyway</button>
      <button class="btn" data-act="stop-cancel">Keep it running</button>
    </div>
  </div>`;
}

/// What stopping these instances would cost, asked of the daemon now; `null`
/// when nothing.
async function stopCost(ids) {
  const checks = [];
  for (const id of ids) {
    const answer = await api("/api/agents/stop-check", { method: "POST", body: JSON.stringify({ id }) });
    if (answer && answer.check) checks.push(answer.check);
  }
  return stopPrompt(checks);
}

async function stopAll(ids) {
  for (const id of ids) {
    await api("/api/agents/stop", { method: "POST", body: JSON.stringify({ id }) });
  }
}

/// The last rename's answer in one scope, until it is dismissed.
function renamedBlock(scope) {
  const notice = renamed.get(scope);
  if (!notice) return "";
  return `<div class="renamed${notice.stale ? " stale" : ""}">
    <b>${esc(notice.title)}</b>
    ${notice.lines.map(l => `<div>${esc(l)}</div>`).join("")}
    <div class="row-btns"><button class="btn" data-act="rename-dismiss" data-scope="${esc(scope)}">Dismiss</button></div>
  </div>`;
}

/// Rename one declaration (#351): the current name, the new one, and the
/// daemon's answer in place if it refuses -- a duplicate, a run in flight.
export function openRename(scope, name) {
  const fromAgent = state.layer?.kind === "agent" && readAgentLayer(state.layer.args()).scope === scope;
  if (!scope || (state.scope !== scope && !fromAgent)) return;
  dropModal();
  scrim(`
    <header><div><h2>Rename agent</h2><code class="id">${esc(scope)}</code></div>
      <button class="x" id="rn-close">&times;</button></header>
    <div class="body">
      <label>Current name</label>
      <div><code>${esc(name)}</code></div>
      <label for="rn-name">New name</label>
      <input id="rn-name" value="${esc(name)}">
      <div class="sub">Its config's <code>name:</code> is rewritten, tasks still waiting for it move to the new
        name and its idle standing sessions start again under it. Workflows that name it are listed, not rewritten.</div>
      <div class="err" id="rn-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="rn-save">Rename</button>
        <button class="btn" id="rn-cancel">Cancel</button>
      </div>
    </div>`);
  $("rn-close").onclick = closeModal;
  $("rn-cancel").onclick = closeModal;
  $("rn-save").onclick = () => renameAgent(scope, name, fromAgent);
  $("rn-name").onkeydown = (e) => { if (e.key === "Enter") renameAgent(scope, name, fromAgent); };
  $("rn-name").select();
}

async function renameAgent(scope, name, reopen) {
  const button = $("rn-save");
  $("rn-err").textContent = "";
  try {
    const payload = renamePayload(scope, name, $("rn-name").value);
    if (!payload) return closeModal();
    button.disabled = true;
    const answer = await api("/api/agents/rename", { method: "POST", body: JSON.stringify(payload) });
    const notice = renameNotice(answer && answer.rename);
    if (notice) renamed.set(scope, notice);
    closeModal();
    await loadAgents();
    // Back to the agent, under its new name, with what the rename said.
    if (reopen) showLayer(agentLayer(scope, payload.to, "setup"));
  } catch (e) {
    button.disabled = false;
    $("rn-err").textContent = e.message;
  }
}

/// Put one instance on another harness or model: the two pickers, what it
/// costs, and the daemon's answer in place if it refuses. The models are asked
/// of the harness when it is picked.
export function openHarness(id) {
  const found = findInstance(state.scopes, id);
  if (!found) return;
  const { scope, agent, instance } = found;
  const now = runsOn(instance, agent), config = runsOn(null, agent);
  // The refused button's second meaning: said what it interrupts, go ahead.
  let warning = harnessWarning(instance, null);
  dropModal();
  scrim(`
    <header><div><h2>Harness and model</h2><code class="id">${esc(id)}</code></div>
      <button class="x" id="hm-close">&times;</button></header>
    <div class="body">
      <label for="hm-harness">Harness</label>
      <select id="hm-harness">${harnessChoices(state.adapters, now.harness).map((name) =>
        `<option value="${esc(name)}" ${name === now.harness ? "selected" : ""}>${esc(name)}</option>`).join("")}</select>
      <label for="hm-model">Model</label>
      <select id="hm-model"></select>
      <input id="hm-typed" style="margin-top:8px" aria-label="Model name" placeholder="as its --model takes it" hidden>
      <div class="sub" id="hm-note"></div>
      <div class="confirm-stop" id="hm-warn"></div>
      <p class="m-note">Only this instance changes. Tasks started for ${esc(agent.name)} keep running on the config's
        ${esc(config.text)}. On another harness than the config's, the config's other arguments are left out.</p>
      <div class="err" id="hm-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="hm-save"></button>
        ${now.chosen ? `<button class="btn" id="hm-config" title="${esc(config.text)}">Back to the config's</button>` : ""}
        <button class="btn" id="hm-cancel">Cancel</button>
      </div>
    </div>`);
  const back = () => showLayer(agentLayer(scope, agent.name, "setup"));
  const here = $("hm-save");
  const gone = () => $("hm-save") !== here;

  const warn = () => {
    $("hm-warn").innerHTML = `${warning.title ? `<b>${esc(warning.title)}</b>` : ""}${warning.lines.map((l) => `<div>${esc(l)}</div>`).join("")}`;
    here.textContent = !isLive(instance) ? "Save" : warning.busy ? "Switch anyway" : "Switch and restart";
    here.classList.toggle("danger", warning.busy);
  };
  const check = async () => {
    if (!isLive(instance)) return;
    const answer = await api("/api/agents/stop-check", { method: "POST", body: JSON.stringify({ id }) });
    if (gone()) return;
    warning = harnessWarning(instance, answer?.check);
    warn();
  };
  const typed = () => { $("hm-typed").hidden = $("hm-model").value !== OTHER_MODEL; };
  const fill = (models, current) => {
    $("hm-model").innerHTML = modelChoices(models, current).map((m) =>
      `<option value="${esc(m.value)}" ${m.value === current ? "selected" : ""}>${esc(m.label)}</option>`).join("");
    typed();
  };
  const list = async () => {
    const harness = $("hm-harness").value;
    const current = harness === now.harness ? now.model : harness === config.harness ? config.model : "";
    fill([], current);
    $("hm-note").textContent = "Asking it for its models…";
    let models = [], note = "";
    try {
      const answer = await api(`/api/harness-models?harness=${encodeURIComponent(harness)}`);
      models = answer.models.models;
      note = answer.models.note || "";
    } catch (e) { note = e.message; }
    // Another one was picked meanwhile: its own answer fills the list.
    if (gone() || $("hm-harness").value !== harness) return;
    const picked = $("hm-model").value;
    fill(models, current);
    if (picked !== current) { $("hm-model").value = picked; typed(); }
    $("hm-note").textContent = note;
  };
  const send = async (payload) => {
    $("hm-err").textContent = "";
    const buttons = [here, $("hm-config")].filter(Boolean);
    buttons.forEach((b) => { b.disabled = true; });
    try {
      const { chosen } = await api("/api/agents/harness", { method: "POST", body: JSON.stringify(payload) });
      if (!chosen.changed) toast("It already runs on that. Nothing was changed.");
      await loadAgents();
      if (!gone()) { closeModal(); back(); }
    } catch (e) {
      if (gone()) return toast(e.message, "bad");
      buttons.forEach((b) => { b.disabled = false; });
      $("hm-err").textContent = e.message;
      // It may have become busy since: say so, and offer to go ahead.
      check().catch(() => {});
    }
  };

  $("hm-close").onclick = $("hm-cancel").onclick = () => { closeModal(); back(); };
  $("hm-harness").onchange = list;
  $("hm-model").onchange = () => { typed(); if (!$("hm-typed").hidden) $("hm-typed").focus(); };
  here.onclick = () => {
    try {
      send(harnessPayload(id, { harness: $("hm-harness").value, model: $("hm-model").value, typed: $("hm-typed").value }, warning.busy));
    } catch (e) { $("hm-err").textContent = e.message; }
  };
  if ($("hm-config")) $("hm-config").onclick = () => send({ id, ...(warning.busy ? { force: true } : {}) });
  warn();
  check().catch(() => {});
  list();
}

function keptWords(why) {
  return { working: "it is working", blocked: "it is waiting on an answer", attached: "a person is attached to it", wanted: "its agent was scaled up again" }[why] || why;
}

export function openAgentCreate(scope) {
  if (!scope || state.scope !== scope) return;
  dropModal();
  const adapters = state.adapters.map(adapter =>
    `<option value="${esc(adapter)}">${esc(adapter)}</option>`).join("");
  const roles = rolesFor(scope).map(role =>
    `<option value="${esc(role.name)}" ${role.name === "worker" ? "selected" : ""} title="${esc(role.describe)}">${esc(role.name)}</option>`).join("");
  scrim(`
    <header><div><h2>New agent</h2><code class="id">${esc(scope)}</code></div>
      <button class="x" id="na-close">&times;</button></header>
    <div class="body">
      <div class="grid2">
        <div><label for="na-name">Name <span class="sub" style="text-transform:none">(blank = harness)</span></label>
          <input id="na-name" placeholder="reviewer"></div>
        <div><label for="na-harness">Harness</label>
          <select id="na-harness">${adapters}</select></div>
      </div>
      <div class="grid2">
        <div><label for="na-lifetime">Lifetime</label>
          <select id="na-lifetime">
            <option value="task">task</option>
            <option value="temporary">temporary</option>
            <option value="permanent">permanent</option>
          </select></div>
        <div><label for="na-role">Role</label>
          <select id="na-role">${roles}</select></div>
      </div>
      <label for="na-sandbox">Sandbox <span class="sub" style="text-transform:none">(docker and srt are declared only; openshell is enforced and set in the scope's config file)</span></label>
      <select id="na-sandbox">
        <option value="none" selected>none</option>
        <option value="docker">docker</option>
        <option value="srt">srt</option>
      </select>
      <label for="na-autostart">Autostart</label>
      <div class="checkrow">
        <input type="checkbox" id="na-autostart" disabled>
        <span id="na-autostart-note">Task agents start with their tasks.</span>
      </div>
      <label for="na-args">CLI arguments <span class="sub" style="text-transform:none">(one argument per line, in order)</span></label>
      <textarea id="na-args" placeholder="--model&#10;opus"></textarea>
      <div class="err" id="na-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="na-create">Create agent</button>
        <button class="btn" id="na-cancel">Cancel</button>
      </div>
    </div>`);
  $("na-close").onclick = closeModal;
  $("na-cancel").onclick = closeModal;
  $("na-lifetime").onchange = syncAgentAutostart;
  $("na-create").onclick = () => createAgent(scope);
  $("na-name").focus();
}

function syncAgentAutostart() {
  const lifetime = $("na-lifetime").value;
  const autostart = $("na-autostart");
  autostart.disabled = lifetime === "task";
  autostart.checked = lifetime === "permanent";
  $("na-autostart-note").textContent = lifetime === "task"
    ? "Task agents start with their tasks."
    : lifetime === "permanent"
      ? "Start now and restart it if its session disappears."
      : "Start it only when somebody asks.";
}

async function createAgent(scope) {
  const button = $("na-create");
  $("na-err").textContent = "";
  try {
    const payload = agentConfigurePayload(scope, {
      name: $("na-name").value,
      harness: $("na-harness").value,
      lifetime: $("na-lifetime").value,
      role: $("na-role").value,
      sandbox: $("na-sandbox").value,
      autostart: $("na-autostart").checked,
      arguments: $("na-args").value,
    });
    button.disabled = true;
    await api("/api/agents/configure", {
      method: "POST",
      body: JSON.stringify(payload),
    });
    closeModal();
    await loadAgents();
  } catch (e) {
    button.disabled = false;
    $("na-err").textContent = e.message;
  }
}

/// One instance's terminal (#330) or chat: the agent's overlay, on that instance.
export function openAgent(id, tab = "terminal") {
  const found = findInstance(state.scopes, id);
  if (found) showLayer(agentLayer(found.scope, found.agent.name, tab, found.instance.instance));
}
