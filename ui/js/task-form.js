//! Creating and editing a task. One set of fields, shared by both, so a task
//! made in the browser can say everything a task made on the command line can.

import { $, esc, api, state } from "./core.js";
import { scrim, closeModal, dropModal } from "./modal.js";
// The form and the task modal open each other: edit comes from the modal, and
// saving goes back to it. A cycle ES modules handle, because nothing here runs
// until a button is pressed.
import { openTask, renderTasks } from "./tasks.js";
import { parseSchedule, scheduleText, scheduleZone } from "./schedule.js";
import { boxText, originText, proposalText, readEstimate } from "./estimate-model.js";

// Kept importable from here for anything that already does.
export { parseSchedule, scheduleText };

export function openCreate(prefill) {
  dropModal();
  prefill = prefill || {};
  // One button, and it follows "When": Now runs what it creates (#403).
  const scheduled = !!(prefill.when ? prefill.when !== "now" : prefill.scheduleText || prefill.scheduleZone);
  scrim(`
    <header><div><h2>New task</h2></div><button class="x" id="c-close" aria-label="Close">&times;</button></header>
    <div class="body">
      ${taskFields(prefill)}
      <div class="err" id="c-err"></div>
      <div class="row-btns f-foot">
        <button class="btn primary" id="c-createrun"${scheduled ? " hidden" : ""}>Create and run</button>
        <button class="btn primary" id="c-create"${scheduled ? "" : " hidden"}>Create task</button>
      </div>
    </div>`, "narrow");
  $("c-close").onclick = closeModal;
  $("c-create").onclick = () => create(false);
  $("c-createrun").onclick = () => create(true);
  wireScopeAgent();
  wireWhen();
  proposeEstimate();
  $("c-title").focus();
}

/// Editing is the same fields, sent as a patch. A schedule set here has to be
/// rescheduled by the daemon, which is why this is a PATCH rather than a write
/// straight into the store.
export function openEdit(task) {
  dropModal();
  scrim(`
    <header><div><h2>Edit task</h2></div>
      <button class="x" id="c-close" aria-label="Close">&times;</button></header>
    <div class="body">
      ${taskFields({
        title: task.title,
        instructions: task.instructions,
        scope: task.scope,
        agent: task.agent,
        scheduleText: scheduleText(task.schedule),
        scheduleZone: scheduleZone(task.schedule),
        estimate_seconds: task.estimate_seconds,
        estimate: task.estimate,
        estimate_origin: task.estimate_origin,
        ack_timeout_seconds: task.ack_timeout_seconds,
        timeout_seconds: task.timeout_seconds,
        labelText: Object.entries(task.labels || {}).map(([k, v]) => `${k}=${v}`).join("\n"),
        worktree: task.worktree,
        knowledge_hints: task.knowledge_hints,
        editing: true,
        when: task.schedule ? "schedule" : "manual",
      })}
      <div class="err" id="c-err"></div>
      <div class="row-btns f-foot">
        <button class="btn primary" id="c-save">Save</button>
        <button class="btn" id="c-cancel">Cancel</button>
      </div>
    </div>`, "narrow");
  $("c-close").onclick = closeModal;
  $("c-cancel").onclick = () => openTask(task.id);
  $("c-save").onclick = async () => {
    $("c-err").textContent = "";
    try {
      const f = readTaskFields();
      await api(`/api/tasks/${task.id}`, {
        method: "PATCH",
        body: JSON.stringify({
          ...f,
          // `null` means "leave alone" on the wire, so going back to the
          // instance default and dropping a schedule say so explicitly.
          clear_schedule: f.schedule === null,
          clear_ack_timeout: f.ack_timeout_seconds === null,
          clear_timeout: f.timeout_seconds === null,
        }),
      });
      openTask(task.id);
    } catch (e) { showError(e.message); }
  };
  wireScopeAgent();
  wireWhen();
}

/// What a task in this scope can be given to: the agents the scope declares, by
/// name, and then any adapter that is not one of them. A scope's `assistant` and
/// its `scratch` are different agents even when both are pi -- naming the
/// harness would not tell them apart.
export function agentOptions(scopeName, selected) {
  const scope = state.scopes.find(s => s.name === scopeName);
  const out = [`<option value="">(scope default)</option>`];
  const named = new Set();
  if (scope) {
    for (const a of scope.agents) {
      named.add(a.name);
      const hint = a.adapter !== a.name ? ` — ${a.adapter}` : "";
      const life = a.lifetime !== "task" ? ` (${a.lifetime})` : "";
      out.push(`<option value="${esc(a.name)}" ${a.name === selected ? "selected" : ""}>${esc(a.name)}${esc(hint)}${esc(life)}</option>`);
    }
  }
  const rest = state.adapters.filter(a => !named.has(a));
  if (rest.length) {
    out.push(`<optgroup label="any adapter">${rest.map(a =>
      `<option value="${esc(a)}" ${a === selected ? "selected" : ""}>${esc(a)}</option>`).join("")}</optgroup>`);
  }
  return out.join("");
}

export function scopeOptions(selected) {
  // Someone looking at one scope is almost certainly making a task for it, so
  // the selection stands in for a prefill the caller did not give.
  const on = selected || state.scope;
  // `state.scopes` -- the `/api/agents` list -- not `state.scopeNames`:
  // this is the same locally configured list, but it also carries the agent
  // and worktree details the rest of this form uses. Ordinary grouping
  // directories never become options. Configured names are unique, so they
  // are both the labels and the submitted identities.
  return `<option value="">(first scope)</option>` + state.scopes.map(s =>
    `<option value="${esc(s.name)}" ${s.name === on ? "selected" : ""}>${esc(s.name)}</option>`).join("");
}

/// Whether a scope, as the Roster last reported it, can host a worktree
/// -- and if not, why. An unknown scope (not loaded yet, or named freehand)
/// is assumed capable rather than blocking the form on a question it cannot
/// yet answer.
function worktreeCapability(scopeName) {
  const scope = state.scopes.find(s => s.name === scopeName);
  if (!scope) return { capable: true, reason: null };
  return { capable: scope.worktree_capable !== false, reason: scope.worktree_reason || null };
}

/// The line under the checkbox: what it does, why it is disabled, or that
/// editing cannot move a task that is already running somewhere.
function worktreeHint(capable, reason, editing) {
  if (editing) return "Set when the task was created; its runs keep using it.";
  if (!capable) return `Disabled — ${esc(reason || "this scope cannot have one")}.`;
  return "A fresh git worktree and branch, made before each run. Nothing merges it for you.";
}

/// Whether an edited or prefilled task uses anything under "More options",
/// which then opens by itself so nothing set is out of sight.
export function usesMoreOptions(v) {
  return !!(v.knowledge_hints || v.ack_timeout_seconds != null || v.timeout_seconds != null || v.labelText);
}

/// "When" shows the schedule boxes only for a schedule, and the one button
/// follows it: a manual or scheduled task is not run by creating it.
function wireWhen() {
  for (const radio of document.querySelectorAll('input[name="c-when"]')) {
    radio.onchange = () => {
      $("c-when-schedule").hidden = radio.value !== "schedule";
      if ($("c-createrun")) {
        $("c-createrun").hidden = radio.value !== "now";
        $("c-create").hidden = radio.value === "now";
      }
      if (radio.value === "schedule") $("c-schedule").focus();
    };
  }
}

/// The estimate's boxes as the form last filled them in: a proposal, or the
/// edited task's own. What differs from it was typed.
let filled = null;
/// Counts the proposals asked for, so an answer for a scope no longer chosen
/// is dropped.
let asked = 0;

/// A task's estimate as the boxes show it.
function estimateBoxes(v) {
  const time = v.estimate?.time;
  const expected = time?.expected ?? v.estimate_seconds;
  // The range the daemon draws around one number is not shown as typed.
  const own = time && !(time.low === Math.max(1, Math.floor(expected / 2)) && time.high === expected + Math.floor(expected / 2));
  const cost = v.estimate?.cost;
  return {
    expected: boxText(expected), low: own ? boxText(time.low) : "", high: own ? boxText(time.high) : "",
    costLow: cost?.low ?? "", cost: cost?.expected ?? "", costHigh: cost?.high ?? "",
  };
}

const ESTIMATE_BOXES = { expected: "c-estimate", low: "c-estimate-low", high: "c-estimate-high",
  costLow: "c-estimate-cost-low", cost: "c-estimate-cost", costHigh: "c-estimate-cost-high" };

function readBoxes() {
  return Object.fromEntries(Object.entries(ESTIMATE_BOXES).map(([k, id]) => [k, $(id).value]));
}

/// What finished work like it usually takes, put into the box for a new task,
/// unless somebody typed there already. Confirming it is creating the task.
async function proposeEstimate() {
  if (!$("c-createrun")) return;
  const turn = ++asked;
  const q = new URLSearchParams({ scope: $("c-scope").value, agent: $("c-agent").value });
  let proposal = null;
  try {
    proposal = (await api(`/api/estimate?${q}`)).proposal;
  } catch { /* the box stays as it is, and creating says what is missing */ }
  if (turn !== asked || !$("c-createrun")) return;
  const boxes = readBoxes();
  const typed = Object.entries(boxes).some(([k, v]) => String(v).trim() !== String(filled?.[k] ?? "").trim());
  $("c-estimate-why").textContent = typed ? "" : proposalText(proposal);
  if (typed) return;
  const next = estimateBoxes({ estimate: proposal?.estimate });
  for (const [k, id] of Object.entries(ESTIMATE_BOXES)) $(id).value = next[k];
  filled = proposal?.estimate ? next : null;
}

/// An error about a box inside "More options" is no use with the box shut.
function showError(message) {
  $("c-err").textContent = message;
  if (/range|cost|labels/.test(message) && $("c-more")) $("c-more").open = true;
}

/// The fields a task carries beyond its title. Shared by create and edit so the
/// two cannot drift into offering different things -- except the worktree
/// checkbox, which edit shows but cannot move: a task's worktree setting is
/// fixed at creation, the same as its id.
export function taskFields(v) {
  v = v || {};
  const editing = v.editing === true;
  // Which scope the agent list is for has to be the one the scope select shows,
  // selection included, or the form offers agents that scope never declared.
  const scope = v.scope || state.scope || (state.scopes[0] && state.scopes[0].name);
  const { capable, reason } = worktreeCapability(scope);
  const checked = capable && v.worktree !== false;
  const disabled = editing || !capable;
  const shown = estimateBoxes(v);
  filled = editing ? shown : null;
  const when = v.when || (v.scheduleText || v.scheduleZone ? "schedule" : editing ? "manual" : "now");
  const choice = (key, label) => `<label><input type="radio" name="c-when" value="${key}"${when === key ? " checked" : ""}><span>${label}</span></label>`;
  return `
    <label for="c-title">Title</label>
    <input id="c-title" placeholder="What should happen" value="${esc(v.title || "")}">
    <label for="c-instructions">Instructions</label>
    <textarea id="c-instructions" rows="6" placeholder="What the agent is being asked to do">${esc(v.instructions || "")}</textarea>
    <div class="grid2">
      <div><label for="c-scope">Scope</label>
        <select id="c-scope">${scopeOptions(v.scope)}</select></div>
      <div><label for="c-agent">Agent</label>
        <select id="c-agent">${agentOptions(scope, v.agent)}</select></div>
    </div>
    <span class="f-label" id="c-when-label">When</span>
    <div class="choice" role="radiogroup" aria-labelledby="c-when-label">
      ${editing ? "" : choice("now", "Now")}${choice("manual", "Manually")}${choice("schedule", "On a schedule")}
    </div>
    <div class="grid2" id="c-when-schedule"${when === "schedule" ? "" : " hidden"}>
      <div><label for="c-schedule">Schedule</label>
        <input id="c-schedule" placeholder="every 5m  ·  0 9 * * 1-5" value="${esc(v.scheduleText || "")}"></div>
      <div><label for="c-timezone">Timezone <span class="hint">cron only · blank = UTC</span></label>
        <input id="c-timezone" placeholder="Europe/Berlin" value="${esc(v.scheduleZone || "")}"></div>
    </div>
    <label for="c-estimate">Estimate <span class="hint">how long one run takes · 40m · 1h30m</span></label>
    <input id="c-estimate" placeholder="40m" value="${esc(shown.expected)}" aria-describedby="c-estimate-why">
    <div class="sub" id="c-estimate-why" role="status">${esc(editing ? originText(v.estimate_origin) : "")}</div>
    <details class="more" id="c-more"${usesMoreOptions(v) ? " open" : ""}>
    <summary>More options</summary>
    <label for="c-worktree">Worktree</label>
    <div class="checkrow">
      <input type="checkbox" id="c-worktree" data-editing="${editing ? "1" : "0"}"
        ${checked ? "checked" : ""} ${disabled ? "disabled" : ""}>
      <span>Work in its own git worktree</span>
    </div>
    <div class="sub" id="c-worktree-sub">${worktreeHint(capable, reason, editing)}</div>
    <label for="c-knowledge">Knowledge</label>
    <div class="checkrow">
      <input type="checkbox" id="c-knowledge" ${v.knowledge_hints ? "checked" : ""}>
      <span>Hand each run the knowledge pages that match this task</span>
    </div>
    <div class="sub">Searched when a run starts, from the title and instructions. The agent gets paths, not page text.</div>
    <label>Estimated range <span class="hint">low · high · optional</span></label>
    <div class="grid2">
      <input id="c-estimate-low" aria-label="Low duration estimate" placeholder="at least" value="${esc(shown.low)}">
      <input id="c-estimate-high" aria-label="High duration estimate" placeholder="at most" value="${esc(shown.high)}">
    </div>
    <label>Estimated API-equivalent cost <span class="hint">low · expected · high USD · optional</span></label>
    <div class="grid3">
      <input id="c-estimate-cost-low" aria-label="Low cost estimate" type="number" min="0" step="0.01" placeholder="low" value="${shown.costLow}">
      <input id="c-estimate-cost" aria-label="Expected cost estimate" type="number" min="0" step="0.01" placeholder="expected" value="${shown.cost}">
      <input id="c-estimate-cost-high" aria-label="High cost estimate" type="number" min="0" step="0.01" placeholder="high" value="${shown.costHigh}">
    </div>
    <div class="grid2">
      <div><label for="c-ack">Acknowledge within <span class="hint">seconds</span></label>
        <input id="c-ack" type="number" min="1" placeholder="instance default" value="${v.ack_timeout_seconds ?? ""}"></div>
      <div><label for="c-timeout">Run timeout <span class="hint">seconds</span></label>
        <input id="c-timeout" type="number" min="1" placeholder="instance default" value="${v.timeout_seconds ?? ""}"></div>
    </div>
    <label for="c-labels">Labels <span class="hint">key=value, one per line</span></label>
    <textarea id="c-labels" class="short" placeholder="area=infra">${esc(v.labelText || "")}</textarea>
    </details>`;
}

/// Changing the scope changes which agents exist, so the second select is
/// rebuilt rather than left showing an agent the new scope has never heard of.
/// It can also change whether a worktree is possible at all, so the checkbox
/// is re-read the same way.
export function wireScopeAgent() {
  const scope = $("c-scope");
  if (!scope) return;
  scope.onchange = () => {
    const fallback = scope.value || (state.scopes[0] && state.scopes[0].name);
    $("c-agent").innerHTML = agentOptions(fallback, null);
    refreshWorktreeField(fallback);
    proposeEstimate();
  };
  $("c-agent").onchange = proposeEstimate;
}

function refreshWorktreeField(scopeName) {
  const box = $("c-worktree");
  if (!box) return;
  const editing = box.dataset.editing === "1";
  const { capable, reason } = worktreeCapability(scopeName);
  box.disabled = editing || !capable;
  if (!capable) box.checked = false;
  else if (!editing) box.checked = true;
  const sub = $("c-worktree-sub");
  if (sub) sub.innerHTML = worktreeHint(capable, reason, editing);
}

export function readTaskFields() {
  const labels = {};
  for (const line of $("c-labels").value.split("\n")) {
    const s = line.trim();
    if (!s) continue;
    const i = s.indexOf("=");
    if (i < 1) throw new Error(`labels look like key=value, not "${s}"`);
    labels[s.slice(0, i).trim()] = s.slice(i + 1).trim();
  }
  const num = (id) => {
    const v = $(id).value.trim();
    return v ? parseInt(v, 10) : null;
  };
  const estimate = readEstimate(readBoxes(), filled, !$("c-createrun"));
  // A schedule typed and then set aside is not sent: "When" decides.
  const when = document.querySelector?.('input[name="c-when"]:checked')?.value;
  const planned = !when || when === "schedule";
  if (when === "schedule" && !$("c-schedule").value.trim() && !$("c-timezone").value.trim()) {
    throw new Error("Write the schedule, or choose Manually.");
  }
  return {
    title: $("c-title").value.trim(),
    instructions: $("c-instructions").value,
    scope: $("c-scope").value || null,
    agent: $("c-agent").value || null,
    schedule: planned ? parseSchedule($("c-schedule").value, $("c-timezone").value) : null,
    ...estimate,
    ack_timeout_seconds: num("c-ack"),
    timeout_seconds: num("c-timeout"),
    labels,
    // Sent either way: a create reads false as off, and an edit that
    // unticks the box has to say so -- absent would mean "leave alone".
    knowledge_hints: $("c-knowledge").checked,
  };
}

export async function create(andRun) {
  $("c-err").textContent = "";
  try {
    const box = $("c-worktree");
    const data = await api("/api/tasks", {
      method: "POST",
      body: JSON.stringify({
        ...readTaskFields(),
        // Sent explicitly either way, not left absent: absent would mean
        // "on" to the daemon too, which is wrong the moment the scope itself
        // cannot have one and the box is unchecked because of it.
        worktree: box ? box.checked : true,
      }),
    });
    const task = data.task;
    state.tasks.set(task.id, task);
    renderTasks();
    if (andRun) await api(`/api/tasks/${task.id}/run`, { method: "POST" });
    openTask(task.id);
  } catch (e) {
    showError(e.message);
  }
}
