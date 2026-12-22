//! Process-level workflow list, canvas and task-node inspector.
//!
//! Every decision that does not need the DOM lives in `workflow-model.js`
//! and `workflow-graph.js`; this file only ever paints what those decide and
//! wires the interactions that decide it. Two render paths matter:
//! `renderEditor`/`renderCanvas` rebuild structure (a different workflow, a
//! node added or removed, a mode switch) and `paintStatuses` only updates
//! status-dependent attributes on elements that already exist -- the
//! `workflow_run_updated` socket event, which can arrive several times a
//! second while a run is live, only ever calls the latter, so it never
//! steals focus from a canvas node or an inspector field mid-edit.

import { $, api, esc, state } from "./core.js";
import { closeModal, dropModal, scrim } from "./modal.js";
import { inScope, writeHash } from "./scopes.js";
import { openTask } from "./tasks.js";
import {
  connectionError,
  edgeStatusClass,
  fitView,
  freePosition,
  isDrag,
  nodeStatusClass,
  nodeTitle,
  partGroups,
  reworkPath,
  reworkTargets,
  rootIds,
  topologicalSummary,
} from "./workflow-graph.js";
import {
  addEdge,
  applyWorkflowEvent,
  blankWorkflow,
  duplicateNode,
  editorButtons,
  exitsOf,
  newTaskNode,
  nodeInputUsage,
  openTaskAction,
  readWorkflowRouteTail,
  reworkBadge,
  reworkProblems,
  reworkRequestText,
  reworkSentence,
  roundLabel,
  roundRuns,
  runInputs,
  saveDraft,
  setInputField,
  supersededTasks,
  validate,
  workflowNodeKindLabel,
  workflowRouteTail,
} from "./workflow-model.js";
import { confirmDialog, menu, onMenu, setHtml, shortId, taskLink, timeText, whyDisabled } from "./ui.js";
import { tabsHtml } from "./ui-model.js";
import { pageDetail } from "./detail.js";

const uid = prefix =>
  `${prefix}-${globalThis.crypto?.randomUUID?.() || Math.random().toString(36).slice(2)}`;
const number = id => { const value = $(id).value.trim(); return value ? Number(value) : null; };

// -------------------------------------------------------------------- state
//
// `current` is the live, editable definition -- Design mode's only source of
// truth. `currentRun` is whichever run is selected, which Run mode draws
// from `currentRun.definition` (its immutable snapshot) instead: U4 is
// explicit that Design mode must never map a run's statuses onto nodes that
// may have changed since, so the two views never share a graph object.

let workflows = [];
let runs = [];
let current = null;
let currentRun = null;
let dirty = false;
let notice = null;
let mode = "design"; // "design" | "run"
let selectedNode = null;
let selectedEdge = null;
let connectFrom = null;
let view = { x: 40, y: 40, zoom: 1 };
/// The view follows the graph until a person zooms or pans; then it is theirs
/// until another workflow is opened.
let userView = false;
/// A fit is owed and is taken once the editor is laid out. While an opening is
/// still fetching (`opening`), neither the fit nor the graph is shown yet.
let fitWanted = false;
let opening = 0;
let unseen = false;
let saving = false;
let pendingLoads = 0; // R12: how many overlapping setBusy(true) calls have not yet matched setBusy(false)
let clientErrors = [];
let serverError = null;
let pendingDiscard = null; // a () => void to run if a dirty-switch is confirmed
let inspectorRenderedFor = null; // the selection key `renderInspector` last wrote values for
let wired = false;

function activeGraph() {
  return mode === "run" && currentRun ? currentRun.definition : current;
}

function overlayFor(nodeId) {
  return mode === "run" && currentRun ? currentRun.nodes.find(node => node.node_id === nodeId) : null;
}

function markDirty() {
  if (dirty) return;
  dirty = true;
  notice = null;
  renderButtons();
  $("workflow-dirty").hidden = false;
}

function clearDirty() {
  dirty = false;
  $("workflow-dirty").hidden = true;
}

/// R3/R4: everything that belongs to "a workflow is open" and nothing that
/// belongs to the app as a whole. Used wherever the open workflow stops
/// existing out from under the view -- scope filtering it out, deleting it,
/// or a `workflow_deleted` event naming it -- rather than a deliberate
/// navigation to something else that would set its own new state right
/// after. "Recent runs" and the selection are the open workflow's alone;
/// leaving either behind once nothing is open reads as if something still
/// were.
function closeWorkflow() {
  current = null; currentRun = null;
  selectedNode = null; selectedEdge = null; connectFrom = null;
  runs = []; inspectorRenderedFor = null;
  clearDirty();
}

// ---------------------------------------------------------------- overlays

/// Lend an element of the page to the overlay, ids, listeners and all, and take
/// it back when the box goes.
function lend(id, home, pane, view) {
  const el = $(id);
  if (!el) return;
  pane.append(el);
  view.el.onDrop = () => $(home)?.append(el);
}

/// A node of the open workflow: its fields, editing the draft as they are typed.
const nodeOverlay = pageDetail("node", "Workflow node", ([id], pane, view) => {
  const node = current && activeGraph().nodes.find((item) => item.id === id);
  if (!node) {
    view.head(esc(id), "");
    if (!pane.firstElementChild) pane.textContent = "loading…";
    return;
  }
  if (selectedNode !== id) focusNode(id);
  view.head(esc(node.task.title || "Untitled task"), mode === "run" ? "as the run had it · read only" : "changes are part of the draft until you save");
  if (!pane.querySelector?.("#workflow-node-fields")) { pane.textContent = ""; lend("workflow-node-fields", "workflow-properties", pane, view); }
});

/// One run of the open workflow; the canvas behind is painted with it.
const runOverlay = pageDetail("wfrun", "Workflow run", ([id], pane, view) => {
  if (currentRun?.id !== id && runs.some((run) => run.id === id)) selectRun(id);
  view.head(shortId(id), esc(current?.name || ""));
  if (currentRun?.id !== id) { if (!pane.firstElementChild) pane.textContent = "loading…"; return; }
  if (!pane.querySelector?.("#workflow-run-meta")) { pane.textContent = ""; lend("workflow-run-meta", "workflow-run-panel", pane, view); }
});

// ---------------------------------------------------------------- routing

export function workflowTail() {
  return current?.id ? workflowRouteTail(current.id, mode === "run" ? currentRun?.id : null) : [];
}

/// The router calls this without awaiting it (its `read` contract is
/// fire-and-forget everywhere else in the app too), but the tail it reads
/// only becomes true once `open`'s own `loadRuns` resolves. `showTab` writes
/// the hash again right after calling this, while `current` is still
/// whatever it was before -- for a fresh link that's `null`, so that write
/// would otherwise replace the very tail this function was just asked to
/// apply with an empty one. Settling here and correcting the hash
/// afterward (a correction, not a new navigation: `replace`) is what
/// `tasks.js`'s `openTask` already does for the same reason.
export async function readWorkflowTail(tail) {
  const { id, runId } = readWorkflowRouteTail(tail);
  if (!id) return;
  const found = workflows.find(workflow => workflow.id === id);
  if (found) await open(found, false, runId);
  else await loadWorkflows(id, runId);
  writeHash(true);
}

export async function loadWorkflows(wanted, wantedRun) {
  setBusy(true);
  try {
    workflows = (await api("/api/workflows")).workflows;
    if (wanted) {
      const found = workflows.find(workflow => workflow.id === wanted);
      if (found) await open(found, false, wantedRun);
    } else if (current?.id && !dirty) {
      const fresh = workflows.find(workflow => workflow.id === current.id);
      // A new object under the same selection key: the inspector's rows
      // must be rebuilt against it, not left bound to the one it replaces.
      if (fresh) { current = structuredClone(fresh); inspectorRenderedFor = null; }
    }
    renderWorkflows();
  } catch (error) { showServerError(error); }
  finally { setBusy(false); }
}

export function renderWorkflows() {
  if (current && !inScope(current.scope)) {
    closeWorkflow();
    // R4: `scopes.js`'s rail `select()` writes the hash *before* calling
    // back in here, so it wrote the outgoing scope's tail -- correct it now
    // that the workflow it named is actually closed. `replaceState` fires
    // no `hashchange`, so this cannot loop back into another rerender.
    writeHash(true);
  }
  const visible = workflows.filter(workflow => inScope(workflow.scope));
  $("workflow-list").innerHTML = visible.length ? visible.map(workflow => `
    <button class="workflow-list-item${current?.id === workflow.id ? " on" : ""}" data-id="${esc(workflow.id)}">
      <strong>${esc(workflow.name)}</strong><span>${esc(workflow.scope)} · r${workflow.revision}</span>
    </button>`).join("") : `<div class="empty">No workflows in this scope.</div>`;
  for (const button of $("workflow-list").querySelectorAll("[data-id]")) {
    button.onclick = () => guardDirty(() => open(workflows.find(workflow => workflow.id === button.dataset.id)));
  }
  $("workflow-empty-text").textContent = state.scope === null
    ? "Choose one scope on the left to create a workflow in it."
    : visible.length ? "Open one from the list, or create a new one." : "A workflow links tasks so each starts when the one before it is done.";
  whyDisabled($("workflow-new"), state.scope === null ? "Select one scope first" : "");
  renderEditor();
}

// ------------------------------------------------------- unsaved-change guard

/// U3: switching workflows or starting a new one while dirty must not
/// silently discard the edit. `proceed` runs immediately when there is
/// nothing to lose; otherwise an inline choice appears where errors do
/// (never a native `confirm()` -- see the delete button for the one
/// exception this app already made peace with).
function guardDirty(proceed) {
  if (!dirty) { proceed(); return; }
  pendingDiscard = proceed;
  renderProblems();
}

async function open(workflow, navigate = true, runId) {
  if (current?.id !== workflow.id) { userView = false; unseen = true; }
  current = structuredClone(workflow);
  inspectorRenderedFor = null; // re-opening the same workflow keeps the key
  currentRun = null;
  selectedNode = null; selectedEdge = null; connectFrom = null;
  clearDirty(); notice = null; clientErrors = []; serverError = null; pendingDiscard = null;
  mode = "design";
  fitWanted = !userView;
  // The canvas has its final size only once the whole editor is drawn (the
  // empty-state note still holds a grid column until then), and the runs can
  // change both the graph and the toolbar: fit after all of it (#403).
  opening += 1;
  try {
    renderWorkflows();
    await loadRuns(runId);
  } finally {
    opening -= 1;
    fitIfWanted();
  }
  if (navigate) writeHash();
}

function newWorkflow() {
  if (!state.scope) return;
  guardDirty(() => {
    current = blankWorkflow(state.scope);
    current.nodes.push(newTaskNode(state.scope));
    selectedNode = current.nodes[0].id;
    currentRun = null; mode = "design"; notice = null; clientErrors = []; serverError = null;
    runs = []; inspectorRenderedFor = null; // R3: a brand new workflow has no runs to inherit
    clearDirty();
    userView = false; fitWanted = true;
    renderWorkflows();
    writeHash();
  });
}

// -------------------------------------------------------------- structure

function renderEditor() {
  const has = !!current;
  // With nothing open there is nothing to edit: the page says so, instead of
  // showing every control greyed out (#403).
  $("workflow-shell").classList.toggle("wf-closed", !has);
  $("workflow-shell").classList.toggle("wf-running", has && mode === "run");
  $("workflow-empty").hidden = has;
  $("workflow-mode").hidden = !has;
  if (!has) setHtml($("workflow-mode"), "");
  $("workflow-node-fields").hidden = !has || !selectedNode;
  $("workflow-run-panel").hidden = !has || mode !== "run";
  if (!has) {
    for (const id of ["workflow-name", "workflow-description", "workflow-scope"]) $(id).value = "";
    $("workflow-nodes").innerHTML = ""; $("workflow-edges").innerHTML = "";
    $("workflow-summary").innerHTML = ""; $("workflow-edge-summary").innerHTML = "";
    $("workflow-revision").textContent = ""; $("workflow-run-status").innerHTML = "";
    $("workflow-inputs").innerHTML = ""; $("workflow-input-add").disabled = true;
    inspectorRenderedFor = null;
    renderButtons(); renderProblems(); renderRunsList();
    return;
  }
  $("workflow-revision").textContent = current.revision ? `definition revision ${current.revision}` : "not saved yet";
  renderModeTabs();
  $("workflow-canvas").classList.toggle("wf-run-mode", mode === "run");
  renderCanvas();
  renderInspector();
  renderSummary();
  renderRunPanel();
  renderButtons();
  renderProblems();
  renderRunsList();
  fitIfWanted();
  nodeOverlay.render();
  runOverlay.render();
}

/// Take the owed fit, if the canvas is there to be measured.
function fitIfWanted() {
  const canvas = $("workflow-canvas");
  if (!fitWanted || opening || !current || !canvas?.clientWidth) return;
  view = fitView(activeGraph().nodes, canvas.clientWidth, canvas.clientHeight);
  fitWanted = false; unseen = false;
  renderCanvas();
}

function runNode(id) { return overlayFor(id); }

function edgeHint() {
  if (mode === "run") return "Run mode shows what actually happened; it is read-only.";
  if (connectFrom) return `Click another card, or press Enter on one, to link from "${nodeTitleOf(connectFrom)}". Esc cancels.`;
  if (selectedEdge) return `A link is selected. Delete removes it, or use "Delete link".`;
  return `Click a card's "+" to link it to another. Click a link to select it, then Delete removes it.`;
}

function nodeTitleOf(id) {
  return activeGraph()?.nodes.find(node => node.id === id)?.task.title || id;
}

function renderCanvas() {
  const graph = activeGraph();
  const focused = document.activeElement?.dataset?.node;
  $("workflow-world").style.transform = `translate(${view.x}px,${view.y}px) scale(${view.zoom})`;
  // A graph not fitted yet is not shown, so it never jumps into place.
  $("workflow-world").style.visibility = unseen && (opening || fitWanted) ? "hidden" : "";
  $("workflow-zoom-reset").textContent = `${Math.round(view.zoom * 100)}%`;
  const roots = new Set(rootIds(graph.nodes, graph.edges));

  $("workflow-edges").setAttribute("viewBox", "0 0 2400 1600");
  $("workflow-edges").innerHTML = `<defs>
      <marker id="workflow-arrow" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" /></marker>
      <marker id="workflow-arrow-done" class="wf-edge-done" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" /></marker>
      <marker id="workflow-arrow-rework" class="wf-rework-marker" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" /></marker>
    </defs>` +
    // #235: each part's copy of its part workflow, boxed and named.
    partGroups(graph.nodes).map(group => `<g class="wf-part" data-part="${esc(group.part)}">
        <rect class="wf-part-box" x="${group.x}" y="${group.y}" width="${group.width}" height="${group.height}" rx="12"/>
        <text class="wf-part-label" x="${group.x + 12}" y="${group.y + 16}">part ${esc(group.part)}</text>
      </g>`).join("") +
    graph.edges.map(edge => {
      const from = graph.nodes.find(node => node.id === edge.from), to = graph.nodes.find(node => node.id === edge.to);
      if (!from || !to) return "";
      const x1 = from.position.x + 184, y1 = from.position.y + 42, x2 = to.position.x, y2 = to.position.y + 42;
      const bend = Math.max(45, Math.abs(x2 - x1) * .45);
      const d = `M${x1},${y1} C${x1 + bend},${y1} ${x2 - bend},${y2} ${x2},${y2}`;
      return `<g data-edge="${esc(edge.id)}">
          <path class="workflow-edge-hit" d="${d}"/>
          <path class="workflow-edge" data-id="${esc(edge.id)}" d="${d}" marker-end="url(#workflow-arrow)"/>
        </g>`;
    }).join("") +
    // Ordered conditional exits live on the node rather than in the DAG's
    // plain edges. Draw each separately and label it with order + condition.
    graph.nodes.flatMap(node => exitsOf(node).map((exit, index) => ({ node, exit, index })))
      .filter(({ exit }) => graph.nodes.some(item => item.id === exit.to))
      .map(({ node, exit, index }) => {
        const target = graph.nodes.find(item => item.id === exit.to);
        const id = `wf-exit-${node.id}-${index}`;
        const backward = reworkTargets(graph.nodes, graph.edges, node.id).some(item => item.id === exit.to);
        const d = backward ? reworkPath(node, target) : (() => {
          const x1 = node.position.x + 184, y1 = node.position.y + 42, x2 = target.position.x, y2 = target.position.y + 42;
          const bend = Math.max(45, Math.abs(x2 - x1) * .45);
          return `M${x1},${y1} C${x1 + bend},${y1} ${x2 - bend},${y2} ${x2},${y2}`;
        })();
        const condition = exit.check ? `check: ${exit.check}` : `agent: ${exit.agent}`;
        const rounds = exit.max_rounds ? ` · ${exit.max_rounds} rounds` : "";
        return `<path id="${esc(id)}" class="workflow-rework workflow-exit" data-exit-from="${esc(node.id)}" data-exit-index="${index}" d="${d}" marker-end="url(#workflow-arrow-rework)"/>
          <text class="workflow-exit-label"><textPath href="#${esc(id)}" startOffset="52%">${index + 1}. ${esc(condition + rounds)}</textPath></text>`;
      }).join("");

  $("workflow-nodes").innerHTML = graph.nodes.map(node => `
    <div class="workflow-node wf-k-${esc(node.kind || "task")}" data-node="${esc(node.id)}" tabindex="0" role="group"
      aria-label="${esc(node.task.title || "Untitled task")}${roots.has(node.id) ? ", start node" : ""}${exitsOf(node).length ? `, ${esc(reworkSentence(graph.nodes, node))}` : ""}"
      style="left:${node.position.x}px;top:${node.position.y}px">
      ${roots.has(node.id) ? `<span class="wf-start">START</span>` : ""}
      <span class="wf-port-in" aria-hidden="true"></span>
      <span class="workflow-node-kind">${esc(workflowNodeKindLabel(node))}</span>
      <strong>${esc(node.task.title || "Untitled task")}</strong>
      <span class="wf-line">${esc(node.task.scope || "")} · ${esc(node.task.agent || "default agent")}</span>
      ${exitsOf(node).length ? `<span class="wf-line wf-rework-line" title="${esc(reworkSentence(graph.nodes, node))}">${esc(reworkBadge(graph.nodes, node))}</span>` : ""}
      <span class="wf-badge-row"><span class="wf-badge" data-role="badge"></span><span class="wf-badge wf-round" data-role="round" hidden></span></span>
      <span class="wf-request" data-role="request" hidden></span>
      <button type="button" class="wf-open-task" data-role="open-task" hidden>Open task ↗</button>
      <span class="wf-earlier" data-role="earlier" hidden></span>
      <button type="button" class="wf-port-out" data-port="${esc(node.id)}" aria-label="Link from ${esc(node.task.title || "this node")}">+</button>
    </div>`).join("");
  for (const node of $("workflow-nodes").querySelectorAll("[data-node]")) wireNode(node);
  for (const group of $("workflow-edges").querySelectorAll("[data-edge]")) wireEdge(group);

  paintStatuses();
  $("workflow-hint").textContent = edgeHint();

  if (focused) $("workflow-nodes").querySelector(`[data-node="${CSS.escape(focused)}"]`)?.focus();
}

/// Status-dependent DOM only: class names, badge text, edge colour, the
/// open-task button's visibility, the run-status chip and the run panel.
/// Called after every structural render and on every `workflow_run_updated`
/// -- it never rebuilds an element, so it never steals focus or a caret.
export function paintStatuses(options = {}) {
  if (!current && !options.graph) return;
  const graph = options.graph || activeGraph();
  const nodeRoot = options.nodeRoot || $("workflow-nodes");
  const executionFor = options.executionFor || runNode;
  const selected = Object.hasOwn(options, "selectedNode") ? options.selectedNode : selectedNode;
  const connecting = Object.hasOwn(options, "connectFrom") ? options.connectFrom : connectFrom;
  for (const node of graph.nodes) {
    const el = nodeRoot?.querySelector(`[data-node="${CSS.escape(node.id)}"]`);
    if (!el) continue;
    const execution = executionFor(node.id);
    const status = execution?.status || "unstarted";
    el.className = `workflow-node wf-k-${node.kind || "task"} ${nodeStatusClass(status)}`;
    if (selected === node.id) el.classList.add("selected");
    if (connecting === node.id) el.classList.add("wf-connecting");
    const badge = el.querySelector('[data-role="badge"]');
    if (badge) {
      badge.className = `wf-badge ${nodeStatusClass(status)}`;
      badge.textContent = execution?.routed_to ? `${status} → ${execution.routed_to}` : status;
      if (status === "skipped_by_route" && execution?.skip_reason) badge.title = execution.skip_reason;
    }
    const openBtn = el.querySelector('[data-role="open-task"]');
    if (openBtn) {
      const action = openTaskAction(execution, openTask);
      openBtn.hidden = !action;
      if (action) { openBtn.dataset.task = execution.task_id; openBtn.onclick = event => { event.stopPropagation(); action(); }; }
    }
    paintRound(el, execution, graph.nodes);
  }
  if (options.nodesOnly) return;
  for (const edge of graph.edges) {
    const from = graph.nodes.find(node => node.id === edge.from);
    const status = from ? (runNode(from.id)?.status || "unstarted") : "unstarted";
    const path = $("workflow-edges")?.querySelector(`path.workflow-edge[data-id="${CSS.escape(edge.id)}"]`);
    if (!path) continue;
    const cls = ["workflow-edge", edgeStatusClass(status)];
    if (selectedEdge === edge.id) cls.push("wf-selected");
    path.setAttribute("class", cls.filter(Boolean).join(" "));
    path.setAttribute("marker-end", status === "done" ? "url(#workflow-arrow-done)" : "url(#workflow-arrow)");
  }
  paintReworks(graph);
  paintSummaryStatuses();
  renderRunStatusChip();
}

/// `#143`: a node run's rework state -- its round, who sent work back to it,
/// and links to the tasks earlier rounds spawned -- on a card or a summary
/// row alike, so the two always say the same thing. Design mode has no
/// `execution`, which empties all three. The earlier-task links are the only
/// thing here that rebuilds an element, and only when the ids change, so a
/// focused link survives a burst of run updates.
function paintRound(el, execution, nodes) {
  const round = el.querySelector('[data-role="round"]');
  if (round) { const label = roundLabel(execution); round.hidden = !label; round.textContent = label; }
  const request = el.querySelector('[data-role="request"]');
  if (request) { const text = reworkRequestText(execution, nodes); request.hidden = !text; request.textContent = text; }
  const earlier = el.querySelector('[data-role="earlier"]');
  if (!earlier) return;
  const ids = supersededTasks(execution);
  const runs = roundRuns(execution);
  const key = JSON.stringify({ ids, runs });
  if (earlier.dataset.ids !== key) {
    earlier.dataset.ids = key;
    const legacyButtons = ids.map(id => `<button type="button" class="wf-open-task" data-earlier-task="${esc(id)}">task ${esc(id.slice(0, 8))} ↗</button>`).join(" ");
    const runButtons = runs.map(run => `<button type="button" class="wf-open-task" data-round-run="${esc(run.runId)}" data-round-task="${esc(run.taskId)}">${esc(run.label)} ↗</button>`).join(" ");
    earlier.innerHTML = (ids.length ? `legacy tasks: ${legacyButtons} ` : "")
      + (runs.length > 1 ? `runs: ${runButtons}` : "");
    for (const button of earlier.querySelectorAll("[data-earlier-task]")) {
      button.onclick = event => { event.stopPropagation(); void openTask(button.dataset.earlierTask); };
    }
    for (const button of earlier.querySelectorAll("[data-round-run]")) {
      button.onclick = event => { event.stopPropagation(); void openTask(button.dataset.roundTask, button.dataset.roundRun); };
    }
  }
  earlier.hidden = !ids.length && runs.length < 2;
}

/// Each rework curve, drawn to the cards' rendered heights -- which a run can
/// change (an "Open task" link appears), so this is repainted with the
/// statuses rather than once with the structure.
function paintReworks(graph) {
  const height = id => $("workflow-nodes").querySelector(`[data-node="${CSS.escape(id)}"]`)?.offsetHeight || undefined;
  for (const path of $("workflow-edges")?.querySelectorAll("path[data-exit-from]") || []) {
    const from = graph.nodes.find(node => node.id === path.dataset.exitFrom);
    const exit = from && exitsOf(from)[Number(path.dataset.exitIndex)];
    const to = exit && graph.nodes.find(node => node.id === exit.to);
    if (!to) continue;
    if (reworkTargets(graph.nodes, graph.edges, from.id).some(node => node.id === to.id)) {
    path.setAttribute("d", reworkPath(from, to, height(from.id), height(to.id)));
    }
    path.classList.toggle("wf-rework-used", (runNode(from.id)?.round || 0) > 0);
  }
}

function wireNode(element) {
  // No card-level `onclick`: R1 found that Chrome dispatches a zero-distance
  // `pointermove` right after `setPointerCapture` on an ordinary click, so a
  // naive "moved -> drag" flag misreads every click as a drag and
  // `onpointerup` re-renders the canvas before the browser gets to dispatch
  // `click` -- which then has nowhere to land. `onpointerup` below is the
  // single path for both a click (select/link) and a drag (move); there is
  // no fallback relying on `click` finding this element afterward.
  element.onkeydown = event => {
    // Enter/Space select (or, mid-connect, complete a link) in either mode
    // -- Run mode is read-only about the *definition*, not about which node
    // is selected to inspect. Everything below this is a mutation, so it
    // stays behind the mode check.
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      activateNode(element.dataset.node);
      return;
    }
    if (mode === "run") return;
    if (event.key === "Delete" || event.key === "Backspace") {
      event.preventDefault();
      deleteNode(element.dataset.node); // R2: the focused card, not `selectedNode`
      return;
    }
    if (event.key === "Escape") { event.preventDefault(); cancelConnect(); return; }
    const delta = event.shiftKey ? 20 : 5;
    const move = { ArrowLeft: [-delta, 0], ArrowRight: [delta, 0], ArrowUp: [0, -delta], ArrowDown: [0, delta] }[event.key];
    if (!move) return;
    event.preventDefault();
    const node = current.nodes.find(item => item.id === element.dataset.node);
    node.position.x += move[0]; node.position.y += move[1];
    markDirty();
    renderCanvas();
    $("workflow-nodes").querySelector(`[data-node="${CSS.escape(node.id)}"]`)?.focus();
  };
  // R2/R5: landing keyboard focus on a card selects it in either mode --
  // `focusin` bubbles from the port/open-task buttons inside the card too,
  // `focus` would not.
  // `onfocusin` is not a real IDL event handler property (unlike `onfocus`,
  // `focusin`/`focusout` were never added to `GlobalEventHandlers`) --
  // assigning to it silently does nothing, so this has to be
  // `addEventListener`. Confirmed the hard way: `element.onfocusin = ...`
  // never fired even though focus genuinely moved.
  element.addEventListener("focusin", () => focusNode(element.dataset.node));
  const port = element.querySelector("[data-port]");
  if (port) {
    port.onclick = event => {
      event.stopPropagation();
      if (mode === "run") return;
      connectFrom = element.dataset.node;
      selectedEdge = null;
      renderCanvas();
    };
  }
  element.onpointerdown = event => {
    // Checked, and must stay, before `setPointerCapture`: capturing the
    // pointer on the card first would swallow the port/open-task button's
    // own click. The port itself is hidden in Run mode (see app.css), so
    // this exclusion only ever matters in Design mode.
    if (event.button !== 0 || event.target.closest('[data-role="open-task"], [data-port], [data-earlier-task], [data-round-run]')) return;
    // Run mode never repositions a node -- there is nothing to drag -- but
    // a click there still selects it (R5), so pointer handling stays wired
    // rather than bailing out the way keyboard movement does.
    const node = mode === "run" ? null : current.nodes.find(item => item.id === element.dataset.node);
    const start = { x: event.clientX, y: event.clientY };
    const origin = node ? { x: node.position.x, y: node.position.y } : null;
    let dragging = false;
    element.setPointerCapture(event.pointerId);
    element.onpointermove = move => {
      if (!node) return;
      const at = { x: move.clientX, y: move.clientY };
      if (!dragging && !isDrag(start, at)) return; // R1: a real drag, not the incidental pointermove
      dragging = true;
      node.position.x = Math.round(origin.x + (at.x - start.x) / view.zoom);
      node.position.y = Math.round(origin.y + (at.y - start.y) / view.zoom);
      element.style.left = `${node.position.x}px`;
      element.style.top = `${node.position.y}px`;
    };
    element.onpointerup = () => {
      element.onpointermove = null;
      if (dragging) { markDirty(); renderCanvas(); return; }
      activateNode(element.dataset.node);
    };
  };
}

function wireEdge(group) {
  const id = group.dataset.edge;
  group.querySelector(".workflow-edge-hit").onclick = event => {
    event.stopPropagation();
    if (mode === "run") return;
    selectedEdge = selectedEdge === id ? null : id;
    connectFrom = null;
    paintStatuses();
    $("workflow-hint").textContent = edgeHint();
    renderButtons(); // R6: the toolbar's "Delete link" tracks selectedEdge too
  };
}

/// Landing on `id` selects it, without rebuilding the canvas (R2): a full
/// `renderEditor()` here would replace the very element that just received
/// focus. `paintStatuses` (class names only) plus `renderInspector` is
/// enough, since nothing else about the structure changed. The
/// `selectedNode === id` guard is load-bearing, not an optimisation: without
/// it, tabbing across a card that is already selected would re-render the
/// inspector on every focus event and fight whatever is being typed there.
function focusNode(id) {
  if (selectedNode === id) return;
  selectedNode = id; selectedEdge = null;
  paintStatuses();
  renderInspector();
  renderButtons();
}

/// A click or an explicit Enter/Space -- as opposed to focus merely landing
/// somewhere while tabbing through. While connecting, this is what
/// completes (or refuses) the link; `completeConnect` alone decides whether
/// that moves the selection, since a refused link must leave it exactly as
/// it was (see `completeConnect`'s own comment).
function activateNode(id) {
  if (connectFrom) { completeConnect(id); return; }
  focusNode(id);
  nodeOverlay.show(id);
}

/// Selecting from the accessible summary (U8) rather than the card itself:
/// nothing there already has DOM focus on the card, so it is moved there
/// explicitly once the selection (or a completed connection) has settled.
function selectFromSummary(id) {
  $("workflow-nodes").querySelector(`[data-node="${CSS.escape(id)}"]`)?.focus();
  activateNode(id);
}

function completeConnect(toId) {
  const fromId = connectFrom;
  connectFrom = null;
  if (!fromId) return;
  const error = connectionError(current.nodes, current.edges, fromId, toId);
  if (error) { clientErrors = [{ message: error }]; renderCanvas(); renderProblems(); return; }
  current.edges = addEdge(current.edges, uid("edge"), fromId, toId);
  clientErrors = reworkProblems(current); // a new link may be what a rework was missing
  markDirty();
  selectedNode = toId;
  renderEditor();
}

function cancelConnect() {
  if (!connectFrom) return;
  connectFrom = null;
  renderCanvas();
}

// -------------------------------------------------------------- inspector

function renderInspector() {
  const readOnly = mode === "run";
  // R5: Run mode reads the run's own immutable snapshot -- `activeGraph()`,
  // the same source `renderCanvas` draws from -- never the live `current`,
  // which may have been renamed/re-shaped by edits or later revisions since
  // this run started.
  const graph = activeGraph();
  const node = graph.nodes.find(item => item.id === selectedNode);
  $("workflow-node-fields").hidden = !node;
  const key = `${mode}:${graph.id}:${selectedNode || ""}:${graph.revision}:${currentRun?.id || ""}`;
  const selectionChanged = key !== inspectorRenderedFor;
  for (const id of ["workflow-name", "workflow-description", "workflow-node-title", "workflow-node-instructions", "workflow-node-agent", "workflow-node-worktree", "workflow-node-session", "workflow-node-estimate", "workflow-node-ack", "workflow-node-timeout", "workflow-node-blocked"]) {
    $(id).disabled = readOnly;
  }
  $("workflow-scope").value = graph.scope;
  // Both depend on more than the selection -- the links, the other nodes'
  // titles, the declared inputs -- so they are redrawn on every call, not
  // only when the selection changes.
  if (node) renderReworkField(node, graph, readOnly);
  renderNodeUses();
  if (!selectionChanged) return;
  inspectorRenderedFor = key;
  $("workflow-name").value = graph.name;
  $("workflow-description").value = graph.description || "";
  renderInputs();
  if (!node) return;
  const agents = state.scopes.find(scope => scope.name === graph.scope)?.agents || [];
  const options = agents.map(agent => agent.name);
  // U10: an agent set through the API (an adapter name like `shell`) that is
  // not among the scope's declared agents must stay selectable, not vanish
  // into null the moment any other field is edited.
  if (node.task.agent && !options.includes(node.task.agent)) options.push(node.task.agent);
  $("workflow-node-agent").innerHTML = `<option value="">Default agent</option>` +
    options.map(name => `<option value="${esc(name)}">${esc(name)}</option>`).join("");
  $("workflow-node-scope").value = node.task.scope || graph.scope;
  $("workflow-node-title").value = node.task.title || "";
  $("workflow-node-instructions").value = node.task.instructions || "";
  $("workflow-node-agent").value = node.task.agent || "";
  $("workflow-node-worktree").checked = node.task.worktree !== false;
  $("workflow-node-session").value = node.session || "resume";
  $("workflow-node-estimate").value = node.task.estimate_seconds ?? "";
  $("workflow-node-ack").value = node.task.ack_timeout_seconds ?? "";
  $("workflow-node-timeout").value = node.task.timeout_seconds ?? "";
  $("workflow-node-blocked").value = node.task.blocked_timeout_seconds ?? "";
}

/// `#143`: the workflow's declared inputs, one editable row each. Rebuilt
/// only when the list itself changes (or the workflow does) -- a keystroke
/// writes straight into `current.inputs`, so the caret stays where it is.
/// A rename does not rewrite `{{old}}` in any node's text; `validate` names
/// the placeholder left behind instead, rather than editing instructions
/// behind anyone's back.
function renderInputs() {
  const graph = activeGraph();
  const readOnly = mode === "run";
  const inputs = graph.inputs ?? [];
  $("workflow-input-add").disabled = readOnly;
  $("workflow-input-add").hidden = readOnly;
  $("workflow-inputs").innerHTML = inputs.length ? inputs.map((input, i) => `
    <div class="wf-input-row" data-input="${i}">
      <label>Name<input type="text" data-field="name" value="${esc(input.name)}" spellcheck="false"${readOnly ? " disabled" : ""}></label>
      <label>Description<input type="text" data-field="description" value="${esc(input.description || "")}"${readOnly ? " disabled" : ""}></label>
      ${readOnly ? "" : `<button type="button" class="wf-input-remove" data-remove-input="${i}" aria-label="Remove input ${esc(input.name || i + 1)}">Remove</button>`}
    </div>`).join("") : `<p class="wf-uses">None — a run starts with nothing to fill in.</p>`;
  if (readOnly) return;
  // Only the index is captured: `current` is looked up when the key is
  // pressed, so a reload that replaced it since cannot swallow the edit.
  for (const row of $("workflow-inputs").querySelectorAll("[data-input]")) {
    const index = Number(row.dataset.input);
    for (const field of row.querySelectorAll("[data-field]")) {
      field.oninput = () => {
        if (!setInputField(current, index, field.dataset.field, field.value)) return;
        markDirty(); renderNodeUses();
      };
    }
  }
  for (const button of $("workflow-inputs").querySelectorAll("[data-remove-input]")) {
    button.onclick = () => {
      current.inputs.splice(Number(button.dataset.removeInput), 1);
      markDirty(); renderInputs(); renderNodeUses();
      $("workflow-input-add").focus();
    };
  }
}

function addInput() {
  if (mode === "run" || !current) return;
  current.inputs = [...(current.inputs ?? []), { name: "", description: "" }];
  markDirty(); renderInputs();
  $("workflow-inputs").querySelector(`[data-input="${current.inputs.length - 1}"] [data-field="name"]`)?.focus();
}

/// Under Instructions: which inputs the selected node's text uses, with any
/// the workflow does not declare marked -- the hint that `{{issue}}` is an
/// input rather than literal braces.
function renderNodeUses() {
  const graph = activeGraph();
  const node = graph?.nodes.find(item => item.id === selectedNode);
  const { used, undeclared } = node ? nodeInputUsage(node, graph.inputs) : { used: [], undeclared: [] };
  const list = used.map(name => undeclared.includes(name)
    ? `<span class="wf-undeclared">{{${esc(name)}}} (not declared)</span>`
    : `<code>{{${esc(name)}}}</code>`).join(", ");
  const html = !used.length ? ""
    : graph.inputs?.length ? `Uses ${list}`
    : `${list} stay${used.length === 1 ? "s" : ""} as written — this workflow declares no inputs`;
  // Written only when it changes: the line is `aria-live`, and this runs on
  // every keystroke in every inspector field.
  // Compared with what was last written rather than with `innerHTML`, which
  // the browser re-serializes and so need not read back the same.
  const line = $("workflow-node-inputs");
  if (line.dataset.html !== html) { line.dataset.html = html; line.innerHTML = html; }
}

/// The Rework group: where the selected node may send its work back to --
/// its ancestor task nodes, which change with every link -- and how often.
/// A target that is no longer valid stays shown, named as what it now is,
/// rather than silently reading as "none": the model still carries it, and
/// `reworkProblems` says what is wrong with it.
function renderReworkField(node, graph, readOnly) {
  const gate = ["gate", "review", "approval"].includes(node.kind);
  const exits = exitsOf(node);
  const targets = graph.nodes.filter(item => item.id !== node.id);
  $("workflow-node-exits-list").innerHTML = exits.length ? exits.map((exit, index) => {
    const backward = reworkTargets(graph.nodes, graph.edges, node.id).some(item => item.id === exit.to);
    const options = targets.map(target => `<option value="${esc(target.id)}"${target.id === exit.to ? " selected" : ""}>${esc(target.task.title || target.id)}</option>`).join("");
    const kind = exit.check != null ? "check" : "agent";
    const rule = exit.check ?? exit.agent ?? "";
    return `<div class="wf-exit-row" data-exit="${index}">
      <strong>${index + 1}</strong>
      <label>To<select data-exit-field="to"${readOnly || gate ? " disabled" : ""}>${options}</select></label>
      <label>Condition<select data-exit-field="kind"${readOnly || gate ? " disabled" : ""}>
        <option value="check"${kind === "check" ? " selected" : ""}>check command</option>
        <option value="agent"${kind === "agent" ? " selected" : ""}>agent choice</option>
      </select></label>
      <label>${kind === "check" ? "Command" : "Rule"}<textarea rows="2" data-exit-field="rule"${readOnly || gate ? " disabled" : ""}>${esc(rule)}</textarea></label>
      ${backward ? `<label>Max rounds<input type="number" min="1" step="1" data-exit-field="max_rounds" value="${esc(exit.max_rounds ?? "")}"${readOnly || gate ? " disabled" : ""}></label>` : ""}
      ${readOnly || gate ? "" : `<span class="wf-exit-actions"><button type="button" data-exit-up="${index}"${index === 0 ? " disabled" : ""}>↑</button><button type="button" data-exit-down="${index}"${index === exits.length - 1 ? " disabled" : ""}>↓</button><button type="button" data-exit-remove="${index}">Remove</button></span>`}
    </div>`;
  }).join("") : `<p class="wf-uses">None — plain edges are the default.</p>`;
  $("workflow-node-exit-add").hidden = readOnly;
  $("workflow-node-exit-add").disabled = gate;
  $("workflow-node-rework-note").textContent = gate
    ? "A gate cannot declare exits; only a task node can."
    : "Checked top to bottom; the first match wins. No match follows every plain edge.";
  if (readOnly || gate) return;
  for (const row of $("workflow-node-exits-list").querySelectorAll("[data-exit]")) {
    const index = Number(row.dataset.exit);
    for (const field of row.querySelectorAll("[data-exit-field]")) {
      const event = field.tagName === "SELECT" ? "onchange" : "oninput";
      field[event] = () => readExit(index, row);
    }
  }
  for (const button of $("workflow-node-exits-list").querySelectorAll("[data-exit-remove]")) button.onclick = () => editExitList(Number(button.dataset.exitRemove), "remove");
  for (const button of $("workflow-node-exits-list").querySelectorAll("[data-exit-up]")) button.onclick = () => editExitList(Number(button.dataset.exitUp), "up");
  for (const button of $("workflow-node-exits-list").querySelectorAll("[data-exit-down]")) button.onclick = () => editExitList(Number(button.dataset.exitDown), "down");
}

/// The Rework fields into the model. Not part of `readEditor`: that runs on
/// every keystroke in any field, and a select whose options no longer hold
/// the stored target would read back as "none" and quietly drop it.
function readExit(index, row) {
  if (mode === "run") return;
  const node = current.nodes.find(item => item.id === selectedNode);
  if (!node) return;
  node.exits = exitsOf(node).map(exit => ({ ...exit })); delete node.rework;
  const exit = node.exits[index];
  if (!exit) return;
  const get = field => row.querySelector(`[data-exit-field="${field}"]`);
  exit.to = get("to")?.value || "";
  const kind = get("kind")?.value || "check";
  const rule = get("rule")?.value || "";
  exit.check = kind === "check" ? rule : undefined;
  exit.agent = kind === "agent" ? rule : undefined;
  const max = get("max_rounds");
  exit.max_rounds = max ? (max.value.trim() ? Number(max.value) : 0) : undefined;
  markDirty();
  clientErrors = reworkProblems(current);
  renderCanvas(); renderSummary(); renderProblems();
}

function editExitList(index, action) {
  if (mode === "run") return;
  const node = current.nodes.find(item => item.id === selectedNode);
  if (!node) return;
  node.exits = exitsOf(node).map(exit => ({ ...exit })); delete node.rework;
  if (action === "remove") node.exits.splice(index, 1);
  if (action === "up" && index > 0) [node.exits[index - 1], node.exits[index]] = [node.exits[index], node.exits[index - 1]];
  if (action === "down" && index + 1 < node.exits.length) [node.exits[index + 1], node.exits[index]] = [node.exits[index], node.exits[index + 1]];
  markDirty(); clientErrors = reworkProblems(current);
  renderCanvas(); renderSummary(); renderReworkField(node, current, false); renderProblems();
}

function addExit() {
  if (mode === "run") return;
  const node = current.nodes.find(item => item.id === selectedNode);
  if (!node || ["gate", "review", "approval"].includes(node.kind)) return;
  node.exits = exitsOf(node).map(exit => ({ ...exit })); delete node.rework;
  const target = current.edges.find(edge => edge.from === node.id)?.to
    || reworkTargets(current.nodes, current.edges, node.id)[0]?.id
    || current.nodes.find(item => item.id !== node.id)?.id
    || "";
  node.exits.push({ to: target, check: "true" });
  markDirty(); clientErrors = reworkProblems(current);
  renderCanvas(); renderSummary(); renderReworkField(node, current, false); renderProblems();
}

/// The model only, never `.trim()` -- trimming happens once, on save
/// (`save()`), so a trailing space typed a moment ago does not vanish out
/// from under the cursor while it is still being typed (U2).
function readEditor() {
  current.name = $("workflow-name").value;
  current.description = $("workflow-description").value;
  const node = current.nodes.find(item => item.id === selectedNode);
  if (node) {
    node.task.title = $("workflow-node-title").value;
    node.task.instructions = $("workflow-node-instructions").value;
    node.task.scope = current.scope;
    node.task.agent = $("workflow-node-agent").value || null;
    node.task.worktree = $("workflow-node-worktree").checked;
    node.session = $("workflow-node-session").value;
    node.task.estimate_seconds = number("workflow-node-estimate");
    node.task.ack_timeout_seconds = number("workflow-node-ack");
    node.task.timeout_seconds = number("workflow-node-timeout");
    node.task.blocked_timeout_seconds = number("workflow-node-blocked");
  }
}

function renderRunPanel() {
  if (mode !== "run" || !currentRun) { $("workflow-run-meta").innerHTML = ""; return; }
  const failed = currentRun.nodes.find(node => node.node_id === currentRun.failure_node_id);
  const failedTitle = failed && currentRun.definition.nodes.find(node => node.id === failed.node_id)?.task.title;
  const inputs = runInputs(currentRun);
  $("workflow-run-meta").innerHTML = `<dl>
      <dt>Run</dt><dd>${shortId(currentRun.id)}</dd>
      <dt>Status</dt><dd><span class="wf-badge ${nodeStatusClass(currentRun.status)}">${esc(currentRun.status)}</span></dd>
      <dt>Revision</dt><dd>${esc(currentRun.revision)}</dd>
      ${currentRun.failure_node_id ? `<dt>Failed node</dt><dd>${esc(failedTitle || currentRun.failure_node_id)}</dd>` : ""}
      ${currentRun.error ? `<dt>Error</dt><dd>${esc(currentRun.error)}</dd>` : ""}
    </dl>
    <h3>Steps</h3>
    <ul class="wf-steps">${currentRun.nodes.map(step => {
      const title = currentRun.definition.nodes.find(node => node.id === step.node_id)?.task.title || step.node_id;
      return `<li><span class="wf-badge ${nodeStatusClass(step.status)}">${esc(step.status)}</span> ${step.task_id ? taskLink(step.task_id, null, { label: title }) : esc(title)}</li>`;
    }).join("")}</ul>${inputs.length ? `
    <h3 id="workflow-run-inputs-h">Inputs</h3>
    <dl aria-labelledby="workflow-run-inputs-h">
      ${inputs.map(([name, value]) => `<dt>${esc(name)}</dt><dd>${esc(value)}</dd>`).join("")}
    </dl>` : ""}`;
}

// ------------------------------------------------------------------ summary

function renderSummary() {
  const graph = activeGraph();
  const summary = topologicalSummary(graph);
  if (summary.error) {
    $("workflow-summary").innerHTML = `<li class="err">${esc(summary.error)}</li>`;
  } else {
    $("workflow-summary").innerHTML = summary.nodes.map(item => {
      const node = graph.nodes.find(n => n.id === item.id);
      const after = item.after.length ? item.after.map(id => esc(graph.nodes.find(n => n.id === id)?.task.title || id)).join(", ") : "start";
      return `<li data-summary-node="${esc(item.id)}">
          <button type="button" data-select-node="${esc(item.id)}">${esc(node.task.title || item.id)}</button>
          <span class="wf-badge" data-role="badge"></span>
          <span class="wf-badge wf-round" data-role="round" hidden></span>
          <span> after ${esc(after)}</span>
          <span class="wf-request" data-role="request" hidden></span>
          <button type="button" class="wf-open-task" data-role="open-task" hidden>Open task ↗</button>
          <span class="wf-earlier" data-role="earlier" hidden></span>
        </li>`;
    }).join("");
  }
  $("workflow-edge-summary").innerHTML = graph.edges.map(edge => {
    const from = esc(graph.nodes.find(n => n.id === edge.from)?.task.title || edge.from);
    const to = esc(graph.nodes.find(n => n.id === edge.to)?.task.title || edge.to);
    return `<li data-summary-edge="${esc(edge.id)}">${from} → ${to}
        <button type="button" class="wf-edge-remove" data-remove-edge="${esc(edge.id)}"${mode === "run" ? " hidden" : ""}>Delete link</button>
      </li>`;
  }).join("") + graph.nodes.filter(node => exitsOf(node).length).map(node => `
      <li data-summary-rework="${esc(node.id)}">${esc(nodeTitle(graph.nodes, node.id))} ${esc(reworkSentence(graph.nodes, node))}</li>`).join("");
  for (const button of $("workflow-summary").querySelectorAll("[data-select-node]")) {
    button.onclick = () => selectFromSummary(button.dataset.selectNode);
  }
  for (const button of $("workflow-edge-summary").querySelectorAll("[data-remove-edge]")) {
    button.onclick = () => deleteEdge(button.dataset.removeEdge);
  }
  paintSummaryStatuses();
}

function paintSummaryStatuses() {
  for (const li of $("workflow-summary")?.querySelectorAll("[data-summary-node]") || []) {
    const id = li.dataset.summaryNode;
    const execution = runNode(id);
    const status = execution?.status || "unstarted";
    const badge = li.querySelector('[data-role="badge"]');
    if (badge) { badge.className = `wf-badge ${nodeStatusClass(status)}`; badge.textContent = status; }
    const openBtn = li.querySelector('[data-role="open-task"]');
    if (openBtn) {
      const action = openTaskAction(execution, openTask);
      openBtn.hidden = !action;
      if (action) openBtn.onclick = action;
    }
    paintRound(li, execution, activeGraph().nodes);
  }
}

// --------------------------------------------------------- buttons/errors

/// Design and, once there is one to look at, Runs.
function renderModeTabs() {
  setHtml($("workflow-mode"), currentRun
    ? tabsHtml([{ id: "design", label: "Design" }, { id: "run", label: "Runs", count: runs.length || undefined }], mode, "Workflow")
    : "");
}

function renderButtons() {
  const buttons = editorButtons({
    hasWorkflow: !!current, hasId: !!current?.id, dirty, saving, run: currentRun, mode,
  });
  $("workflow-save").disabled = buttons.save.disabled;
  $("workflow-save").classList.toggle("loading", buttons.save.loading);
  $("workflow-run").disabled = buttons.run.disabled;
  $("workflow-run").title = buttons.run.hint;
  $("workflow-cancel").disabled = buttons.cancel.disabled;
  const has = !!current;
  const design = has && mode !== "run";
  // Only what applies to what is open and selected is on screen (#403), and
  // one button is primary: Save while there is something to save, else Run.
  const toSave = design && (dirty || !current.id);
  $("workflow-save").hidden = !design;
  $("workflow-run").hidden = !design || !buttons.cancel.disabled;
  $("workflow-cancel").hidden = !has || buttons.cancel.disabled;
  $("workflow-save").classList.toggle("primary", toSave);
  $("workflow-run").classList.toggle("primary", !toSave);
  $("workflow-new").classList.toggle("primary", !has);
  setMenu("workflow-more", current?.id ? [{ label: "Delete workflow", action: "delete", danger: true }] : []);
  $("workflow-add-node").hidden = !design;
  $("workflow-connect").hidden = !design || !selectedNode || !!selectedEdge;
  $("workflow-delete-edge").hidden = !design || !selectedEdge;
  setMenu("workflow-node-more", design && selectedNode && !selectedEdge
    ? [{ label: "Duplicate node", action: "duplicate" }, { label: "Delete node", action: "delete-node", danger: true }] : []);
  for (const id of ["workflow-zoom-in", "workflow-zoom-out", "workflow-zoom-reset", "workflow-fit"]) {
    $(id).disabled = !has;
  }
}

/// A `…` menu written only when what it offers changes, so an open one is not
/// redrawn under the pointer on every status event.
function setMenu(id, items) {
  const host = $(id);
  const html = menu(items);
  if (host.dataset.html === html) return;
  host.dataset.html = html;
  host.innerHTML = html;
}

/// Client validation errors, server errors and the dirty-switch confirmation
/// all render in the same place, near the toolbar (U12) -- offending nodes
/// get highlighted on the canvas too.
function renderProblems() {
  const box = $("workflow-error");
  const highlighted = new Set();
  if (pendingDiscard) {
    box.innerHTML = `You have unsaved changes. <button type="button" class="btn" id="wf-discard">Discard and continue</button> <button type="button" class="btn" id="wf-keep-editing">Keep editing</button>`;
    box.hidden = false;
    $("wf-discard").onclick = () => { const go = pendingDiscard; pendingDiscard = null; renderProblems(); go(); };
    $("wf-keep-editing").onclick = () => { pendingDiscard = null; renderProblems(); };
  } else {
    const messages = [...clientErrors, ...(serverError ? [{ message: serverError }] : [])];
    for (const error of clientErrors) if (error.nodeId) highlighted.add(error.nodeId);
    box.innerHTML = messages.map(error => esc(error.message)).join("<br>");
    box.hidden = messages.length === 0;
  }
  for (const el of $("workflow-nodes")?.querySelectorAll("[data-node]") || []) {
    el.classList.toggle("wf-invalid", highlighted.has(el.dataset.node));
  }
  $("workflow-notice").hidden = !notice;
  $("workflow-notice").textContent = notice || "";
}

function showServerError(error) { serverError = error?.message || String(error); renderProblems(); }

/// R12: `loadWorkflows` can legitimately overlap itself -- `showTab` calls
/// both the router's `tail.read` and the view's plain `onShow` on the same
/// navigation, and both call `loadWorkflows`. A plain boolean here let
/// whichever of the two finished first re-enable Save/Run while the other
/// was still in flight (confirmed: instrumenting `disabled` across a fresh
/// reload showed it flip false then true again within about a
/// millisecond). Counting keeps `saving` true until every overlapping call
/// has finished, not just the fastest one.
function setBusy(busy) {
  pendingLoads += busy ? 1 : -1;
  saving = pendingLoads > 0;
  renderButtons();
}

// -------------------------------------------------------------- run list

async function loadRuns(selectRunId) {
  if (!current?.id) { runs = []; renderRunsList(); return; }
  try {
    runs = (await api(`/api/workflows/${current.id}/runs?limit=20`)).runs;
    const picked = selectRunId ? runs.find(run => run.id === selectRunId) : runs[0];
    if (picked) { currentRun = picked; if (selectRunId) mode = "run"; }
    renderEditor();
  } catch (error) { showServerError(error); }
}

function renderRunsList() {
  $("workflow-runs").innerHTML = runs.length ? runs.map(run => `
    <button type="button" class="wf-run-item${currentRun?.id === run.id ? " on" : ""}" data-run="${esc(run.id)}">
      <span class="wf-badge ${nodeStatusClass(run.status)}">${esc(run.status)}</span> · r${esc(run.revision)}
      <span class="sub">${timeText(run.created_at)}</span>
    </button>`).join("") : `<div class="empty">No runs yet.</div>`;
  for (const button of $("workflow-runs").querySelectorAll("[data-run]")) {
    button.onclick = () => { selectRun(button.dataset.run); runOverlay.show(button.dataset.run); };
  }
}

function selectRun(id) {
  const run = runs.find(item => item.id === id);
  if (!run) return;
  currentRun = run;
  mode = "run";
  fitWanted = !userView; // another run may be another graph
  renderEditor();
  writeHash();
}

function renderRunStatusChip() {
  $("workflow-run-status").innerHTML = currentRun
    ? `run ${esc(currentRun.id.slice(0, 8))} · r${esc(currentRun.revision)} · <span class="wf-badge ${nodeStatusClass(currentRun.status)}">${esc(currentRun.status)}</span>`
    : "not run yet";
}

/// R9: a task's workflow provenance, for the task modal. Best-effort from
/// the workflow definitions this view has already cached -- exactly the
/// "falling back to the ids if the definition has been deleted" case, since
/// a workflow this cache has never heard of (the Workflows tab has never
/// been opened this session, not only a delete) reads the same way. Kept
/// synchronous and small, in the modal's own style, rather than adding a
/// fetch to its render path for a definition most sessions already have.
export function describeWorkflowOrigin(origin) {
  const workflow = workflows.find(item => item.id === origin.workflow_id);
  const node = workflow?.nodes.find(item => item.id === origin.node_id);
  const workflowLabel = workflow ? workflow.name : origin.workflow_id;
  const nodeLabel = node ? (node.task.title || origin.node_id) : origin.node_id;
  const scope = workflow ? workflow.scope : "all";
  const href = `#${encodeURIComponent(scope)}/proc/workflows/` +
    `${encodeURIComponent(origin.workflow_id)}/run/${encodeURIComponent(origin.workflow_run_id)}`;
  return { label: `${workflowLabel} › ${nodeLabel} · run ${origin.workflow_run_id.slice(0, 8)}`, href };
}

// ---------------------------------------------------------------- actions

async function save() {
  readEditor();
  // R7: trimmed once, here, on save -- never while typing (U2), and this
  // was missing for node titles (only the workflow's own name was trimmed),
  // which is how a trailing space in a title survived into the saved draft.
  current.name = current.name.trim();
  current.description = current.description.trim();
  for (const node of current.nodes) node.task.title = node.task.title.trim();
  for (const input of current.inputs ?? []) { input.name = input.name.trim(); input.description = (input.description || "").trim(); }
  const errors = validate(current);
  clientErrors = errors; serverError = null;
  // The rows show the trimmed names too, not what was typed before Save.
  if (errors.length) { renderCanvas(); renderInputs(); renderProblems(); return; }
  setBusy(true);
  const draft = saveDraft(current);
  try {
    const answer = current.id ? await api(`/api/workflows/${current.id}`, { method: "PATCH", body: JSON.stringify(draft) })
      : await api("/api/workflows", { method: "POST", body: JSON.stringify(draft) });
    current = structuredClone(answer.workflow);
    const index = workflows.findIndex(workflow => workflow.id === current.id);
    if (index < 0) workflows.unshift(structuredClone(current)); else workflows[index] = structuredClone(current);
    clearDirty(); notice = null;
    renderWorkflows(); writeHash(true);
  } catch (error) { showServerError(error); }
  finally { setBusy(false); }
}

/// A workflow that declares inputs (#140) asks for them before it starts;
/// one that declares none starts straight away, as it always has.
function askInputs(inputs) {
  if (!inputs?.length) return Promise.resolve({});
  return new Promise((resolve) => {
    dropModal();
    scrim(`
      <header><div><h2>Start ${esc(current.name)}</h2></div><button class="x" id="wi-close" aria-label="Close">&times;</button></header>
      <div class="body">
        ${inputs.map((input, i) => `
          <label for="wi-${i}">${esc(input.name)}${input.description ? ` <span class="hint">${esc(input.description)}</span>` : ""}</label>
          <input id="wi-${i}">`).join("")}
        <div class="err" id="wi-err"></div>
        <div class="row-btns f-foot"><button class="btn primary" id="wi-start">Start</button></div>
      </div>`, "narrow");
    const cancel = () => { closeModal(); resolve(null); };
    $("wi-close").onclick = cancel;
    $("wi-start").onclick = () => {
      const values = Object.fromEntries(inputs.map((input, i) => [input.name, $(`wi-${i}`).value.trim()]));
      const missing = inputs.filter(input => !values[input.name]).map(input => input.name);
      if (missing.length) { $("wi-err").textContent = `needs ${missing.join(", ")}`; return; }
      closeModal(); resolve(values);
    };
    $("wi-0").focus();
  });
}

async function run() {
  if (!current?.id) return;
  const inputs = await askInputs(current.inputs);
  if (inputs === null) return;
  setBusy(true); serverError = null;
  try {
    currentRun = (await api(`/api/workflows/${current.id}/run`, { method: "POST", body: JSON.stringify({ inputs }) })).run;
    mode = "run";
    await loadRuns(currentRun.id);
    writeHash();
  } catch (error) { showServerError(error); }
  finally { setBusy(false); }
}

async function cancel() {
  if (!currentRun || currentRun.status !== "running") return;
  setBusy(true);
  try { currentRun = (await api(`/api/workflow-runs/${currentRun.id}/cancel`, { method: "POST" })).run; renderEditor(); }
  catch (error) { showServerError(error); }
  finally { setBusy(false); }
}

async function removeWorkflow() {
  if (!current?.id) return;
  // What is asked about is what is deleted, whatever an event loads meanwhile.
  const { id, name } = current;
  const sure = await confirmDialog({
    title: `Delete workflow "${name}"?`, body: "Run history and spawned tasks remain.", action: "Delete workflow", danger: true,
  });
  if (!sure) return;
  try {
    await api(`/api/workflows/${id}`, { method: "DELETE" });
    workflows = workflows.filter(workflow => workflow.id !== id);
    if (current?.id === id) closeWorkflow();
    renderWorkflows(); writeHash();
  } catch (error) { showServerError(error); }
}

function addNode() {
  if (mode === "run") return;
  const near = selectedNode && current.nodes.find(item => item.id === selectedNode);
  const at = freePosition(current.nodes, near ? near.position.x + 40 : 80, near ? near.position.y + 40 : 80);
  const node = newTaskNode(current.scope, at.x, at.y);
  current.nodes.push(node);
  selectedNode = node.id; selectedEdge = null;
  markDirty();
  renderEditor();
}

function duplicate() {
  if (mode === "run" || !selectedNode) return;
  const copy = duplicateNode(current.nodes, selectedNode);
  if (!copy) return;
  current.nodes.push(copy);
  selectedNode = copy.id;
  markDirty();
  renderEditor();
}

/// R2: deletes `id` -- defaulting to `selectedNode` for the toolbar button,
/// which has no card of its own to target -- rather than always trusting
/// `selectedNode`, which a keyboard user's focus can otherwise outrun (Tab
/// moves focus without necessarily going through `selectedNode` first).
function deleteNode(id = selectedNode) {
  if (mode === "run" || !id) return;
  current.nodes = current.nodes.filter(node => node.id !== id);
  current.edges = current.edges.filter(edge => edge.from !== id && edge.to !== id);
  if (selectedNode === id) selectedNode = null;
  selectedEdge = null; connectFrom = null;
  // A rework that pointed at it, or through it, is shown broken now rather
  // than at Save -- and left as it is, for its owner to repoint or remove.
  clientErrors = reworkProblems(current);
  markDirty();
  renderEditor();
  $("workflow-canvas").focus();
}

function deleteEdge(id) {
  if (mode === "run") return;
  current.edges = current.edges.filter(edge => edge.id !== id);
  if (selectedEdge === id) selectedEdge = null;
  clientErrors = reworkProblems(current);
  markDirty();
  renderEditor();
}

function chooseView() { userView = true; fitWanted = false; unseen = false; }

function zoomBy(factor) {
  if (!current) return;
  chooseView();
  view.zoom = Math.max(.25, Math.min(2, view.zoom * factor));
  renderCanvas();
}

function zoomReset() {
  if (!current) return;
  chooseView();
  view.zoom = 1;
  renderCanvas();
}

function fitToContent() {
  if (!current) return;
  const graph = activeGraph();
  const canvas = $("workflow-canvas");
  view = fitView(graph.nodes, canvas.clientWidth || 800, canvas.clientHeight || 500);
  userView = false; fitWanted = false; unseen = false;
  renderCanvas();
}

function setMode(next) {
  if (next === mode || !current) return;
  mode = next;
  selectedNode = null; selectedEdge = null; connectFrom = null;
  inspectorRenderedFor = null;
  fitWanted = !userView;
  renderEditor();
  writeHash();
}

// ------------------------------------------------------------------ events

export function acceptWorkflowEvent(event) {
  if (event.type === "workflow_run_updated") {
    applyRunEvent(event.run);
    return;
  }
  const wasOpen = event.type === "workflow_deleted" && current?.id === event.id;
  const next = applyWorkflowEvent({ workflows, current, currentRun, dirty }, event);
  workflows = next.workflows;
  if (next.notice) notice = next.notice;
  const currentChanged = next.current !== current;
  current = next.current;
  currentRun = next.currentRun;
  if (wasOpen) {
    // R3/R4: someone else's delete (or this tab's own delete, echoed back)
    // closes the workflow exactly as `removeWorkflow` does -- clearing
    // "Recent runs" and correcting the route tail, not just `current`.
    closeWorkflow();
    mode = "design";
    writeHash(true);
  }
  renderWorkflows();
  if (currentChanged) renderProblems();
}

function applyRunEvent(run) {
  if (current?.id !== run.workflow_id) return;
  const index = runs.findIndex(item => item.id === run.id);
  if (index < 0) runs.unshift(run); else runs[index] = run;
  renderRunsList();
  if (!currentRun) queueMicrotask(renderModeTabs);
  if (!currentRun || currentRun.id === run.id) {
    const firstSighting = !currentRun;
    currentRun = run;
    if (mode === "run") {
      if (firstSighting) renderCanvas(); else paintStatuses();
      renderRunPanel();
    } else {
      renderRunStatusChip();
    }
    renderButtons();
  } else {
    renderRunStatusChip();
  }
}

export function wireWorkflows() {
  if (wired) return; wired = true;
  $("workflow-new").onclick = newWorkflow;
  $("workflow-save").onclick = save;
  $("workflow-run").onclick = run;
  $("workflow-cancel").onclick = cancel;
  onMenu($("workflow-more"), (action) => { if (action === "delete") removeWorkflow(); });
  onMenu($("workflow-node-more"), (action) => { if (action === "duplicate") duplicate(); if (action === "delete-node") deleteNode(); });
  $("workflow-add-node").onclick = addNode;
  $("workflow-delete-edge").onclick = () => selectedEdge && deleteEdge(selectedEdge);
  $("workflow-input-add").onclick = addInput;
  $("workflow-node-exit-add").onclick = addExit;
  $("workflow-connect").onclick = () => { if (selectedNode && mode !== "run") { connectFrom = selectedNode; renderCanvas(); } };
  $("workflow-zoom-in").onclick = () => zoomBy(1.2);
  $("workflow-zoom-out").onclick = () => zoomBy(1 / 1.2);
  $("workflow-zoom-reset").onclick = zoomReset;
  $("workflow-fit").onclick = fitToContent;
  $("workflow-mode").onclick = (event) => {
    const tab = event.target.closest("[data-tab]");
    if (tab) setMode(tab.dataset.tab);
  };
  for (const id of ["workflow-name", "workflow-description", "workflow-node-title", "workflow-node-instructions", "workflow-node-agent", "workflow-node-worktree", "workflow-node-session", "workflow-node-estimate", "workflow-node-ack", "workflow-node-timeout", "workflow-node-blocked"]) {
    $(id).oninput = () => { readEditor(); markDirty(); renderCanvas(); renderSummary(); renderNodeUses(); nodeOverlay.render(); };
  }
  const canvas = $("workflow-canvas");
  canvas.onkeydown = event => {
    if (event.key === "Escape") { cancelConnect(); if (selectedEdge) { selectedEdge = null; paintStatuses(); renderButtons(); } }
    if ((event.key === "Delete" || event.key === "Backspace") && selectedEdge) { event.preventDefault(); deleteEdge(selectedEdge); }
  };
  canvas.onwheel = event => {
    event.preventDefault();
    chooseView();
    view.zoom = Math.max(.25, Math.min(2, view.zoom * (event.deltaY > 0 ? .9 : 1.1)));
    renderCanvas();
  };
  canvas.onpointerdown = event => {
    if (event.target.closest?.(".workflow-node, [data-edge]")) return;
    const start = { x: event.clientX, y: event.clientY, vx: view.x, vy: view.y };
    let dragging = false;
    canvas.setPointerCapture(event.pointerId);
    canvas.onpointermove = move => {
      const at = { x: move.clientX, y: move.clientY };
      if (!dragging && !isDrag(start, at)) return; // R1: the same incidental pointermove, on the background
      dragging = true;
      chooseView();
      view.x = start.vx + at.x - start.x; view.y = start.vy + at.y - start.y; renderCanvas();
    };
    canvas.onpointerup = () => {
      canvas.onpointermove = null;
      if (!dragging) { selectedEdge = null; paintStatuses(); $("workflow-hint").textContent = edgeHint(); renderButtons(); }
    };
  };
}
