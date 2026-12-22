//! The site plan page (#413): one question at a glance -- what is being worked
//! on, where, and what is stuck.
//!
//! This module gathers the facts and owns the page around the drawing: the
//! view switch, the zoom buttons, the side panel and the text that stands in
//! when nothing can be drawn. `site-model.js` decides where everything stands,
//! `site-scene.js` draws it, `site-kinds.js` holds the building models.
//!
//! Where the facts come from:
//!   - `/api/agents`: the scopes, their paths and agents, and the runs those
//!     agents have in flight;
//!   - `/api/site`: how big each scope is, what its repository is made of,
//!     which building it is drawn as, and the open runs with who asked for
//!     each and which folders it has changed;
//!   - `/api/operations`: the attention list, the same rows the Inbox shows,
//!     so the plan and the Inbox cannot disagree about what is wrong;
//!   - `state.tasks`: what has not started yet.
//!
//! Nothing here reads a terminal or guesses a status.

import { $, esc, api, state, since, statusBadge } from "./core.js";
import { agentTags } from "./agents.js";
import { openTask } from "./tasks.js";
import { inScope, writeHash } from "./scopes.js";
import { fold, num, relPath } from "./ui.js";
import { inboxItems } from "./operations-model.js";
import { notStarted } from "./pending-model.js";
import { layoutSite, sizeOf, joinAttention } from "./site-model.js";
import { createScene } from "./site-scene.js";

/// Every scope's `/api/site` answer by name, and `null` until one has come.
let footprint = null;
let report = null, reportAt = 0;
let scene = null;          // the drawing, once it has loaded
let sceneFailed = false;
let loading = null;        // the drawing being loaded
let model = null;          // { site, attention }
let selected = null;       // the scope the panel is about
let followed = null;       // the rail selection last applied
let view = "above";
let wired = false;
let shown = false;

// ------------------------------------------------------------------- the facts

/// `/api/site` and the attention list together, so that the drawing shows one
/// moment. A failure keeps the last answer: a site drawn from a minute ago is
/// better than one that empties because a fetch lost a race with a reload.
export async function loadFootprint() {
  // The first walk of every scope can take many seconds, and a blank canvas
  // reads as a broken one (#403).
  if (!footprint) $("site-loading").hidden = false;
  const [site, operations] = await Promise.allSettled([api("/api/site"), api("/api/operations")]);
  if (site.status === "fulfilled") {
    footprint = new Map(site.value.footprint.scopes.map((s) => [s.name, s]));
  }
  if (operations.status === "fulfilled") {
    report = operations.value.report;
    reportAt = Date.now();
  }
  $("site-loading").hidden = true;
}

const tasksOf = (scope) => [...state.tasks.values()].filter((t) => t.scope === scope);

/// Lay the site out again from what is known now. Only scopes, their sizes and
/// whether they have anything of their own reach the layout.
function buildModel() {
  if (!footprint || !state.scopes.length) return null;
  const withTasks = new Set([...state.tasks.values()].map((t) => t.scope));
  const site = layoutSite(state.scopes.map((s) => ({
    name: s.name,
    path: s.path,
    own: s.agents.length > 0 || withTasks.has(s.name),
    size: sizeOf(footprint.get(s.name)?.shape),
  })));
  const rows = inboxItems(report, (Date.now() - reportAt) / 1000);
  return { site, attention: joinAttention(site, rows) };
}

// ----------------------------------------------------------------- the drawing

const working = (scope) => scope?.agents.reduce((n, a) => n + a.active.length, 0) || 0;
const scopeNamed = (name) => state.scopes.find((s) => s.name === name);
const kindOf = (name) => footprint.get(name)?.building?.kind || "office";

/// The labels, with what decides who gets the room: trouble first, then work,
/// then size.
function labelItems({ site, attention }) {
  const items = [];
  for (const b of site.buildings) {
    const trouble = attention.at.get(b.id)?.length || 0;
    const runs = working(scopeNamed(b.id));
    items.push({
      type: "building", id: b.id, text: b.id,
      aria: `${b.id}, ${kindOf(b.id)} building${runs ? `, ${runs} working` : ""}${trouble ? `, ${trouble} need attention` : ""}`,
      rank: [trouble, runs, b.w * b.h],
    });
  }
  for (const a of site.areas) {
    if (a.id == null) continue;
    const trouble = attention.within.get(a.id) || 0;
    items.push({
      type: "area", id: a.id, text: a.id,
      aria: `${a.id}, area${trouble ? `, ${trouble} need attention inside` : ""}`,
      rank: [trouble, working(scopeNamed(a.id)), a.w * a.h],
    });
  }
  return items;
}

async function ensureScene() {
  if (scene || sceneFailed) return;
  loading ||= createScene({ canvas: $("site-cv"), labels: $("site-labels"), onSelect: (id) => select(id, true) });
  scene = await loading;
  if (!scene) sceneFailed = true;
  else scene.setView(view, { animate: false });
}

function draw() {
  model = buildModel();
  if (!model) return;
  renderText();
  if (scene) {
    scene.setData({
      site: model.site,
      kinds: new Map(model.site.buildings.map((b) => [b.id, kindOf(b.id)])),
      labels: labelItems(model),
    });
    scene.select(selected);
  }
  renderRail();
}

/// A scope picked in the rail is brought into view, never filtered to: the
/// neighbours stay where they are.
function followRail() {
  if (state.scope === followed) return;
  followed = state.scope;
  const known = !state.scope || scopeNamed(state.scope);
  if (known) select(state.scope, true);
}

function select(id, focus = false) {
  selected = id;
  scene?.select(id, { focus });
  renderRail();
}

// ------------------------------------------------------------------- the panel

const count = (n, one, many) => `${num(n)} ${n === 1 ? one : many || `${one}s`}`;
const bytes = (b) => (b >= 1048576 ? `${num(b / 1048576, 1)} MB` : `${num(b / 1024, 0)} KB`);
const job = (taskId, runId, status, title, note = "") => `
  <button type="button" class="job" data-task="${esc(taskId)}"${runId ? ` data-run="${esc(runId)}"` : ""}>
    ${statusBadge(status)} <span class="jt" title="${esc(title)}">${esc(title)}</span>${note ? `<span class="sub">${note}</span>` : ""}
  </button>`;

function about(name) {
  const f = footprint?.get(name);
  if (!f) return "";
  const m = f.metrics, b = f.building;
  const from = { config: "named in the scope's config", contents: "picked from its files", unknown: "nothing to pick from" }[b.from];
  const size = m.known
    ? `${count(m.files, "file")} · ${count(m.directories, "folder")} · ${bytes(m.bytes)}${m.truncated ? " — counted to the walk's limit, so at least this much" : ""}`
    : "Size not recorded: the directory could not be read.";
  return `<details class="about"><summary>About this building</summary>
    <div class="sub">${esc(b.kind)}: ${from}.</div>
    ${b.note ? `<div class="sub warn">${esc(b.note)}</div>` : ""}
    <div class="sub">${size}</div></details>`;
}

function renderRail() {
  const el = $("site-rail");
  const scope = selected == null ? null : scopeNamed(selected);
  if (!scope) {
    el.innerHTML = `<div class="empty">Select a building or an area.</div>`;
    return;
  }
  const open = el.querySelector("details.about")?.open && el.dataset.scope === scope.name;
  const area = model?.site.areas.some((a) => a.id === scope.name);
  const waiting = notStarted(tasksOf(scope.name), Date.now());
  const soon = [...waiting.waiting, ...waiting.due];
  const active = scope.agents.flatMap((a) => a.active.map((run) => ({ agent: a.name, run })));
  const path = relPath(scope.path);

  let html = `<div class="scope"><div class="head"><h3>${esc(scope.name)}</h3>
    <span class="sub">${area ? "area" : `${esc(footprint.get(scope.name)?.building?.kind || "office")} building`}${path && path !== "." ? ` · ${path}` : ""}</span></div>`;
  if (active.length) {
    html += `<div class="agent"><div class="line"><span class="nm">Working now</span></div><div class="work">${active
      .map(({ agent, run }) => job(run.task_id, run.run_id, run.status, run.task_title, `${esc(agent)} · ${since(run.started_at)}`))
      .join("")}</div></div>`;
  }
  if (soon.length || waiting.later.length || waiting.manual.length) {
    const rest = [
      waiting.later.length ? `${num(waiting.later.length)} scheduled for later` : "",
      waiting.manual.length ? `${num(waiting.manual.length)} nobody started` : "",
    ].filter(Boolean).join(" · ");
    html += `<div class="agent"><div class="line"><span class="nm">Waiting to start</span></div>
      <div class="work">${soon.slice(0, 8).map((t) => job(t.id, null, t.status, t.title)).join("")}</div>
      ${soon.length > 8 ? `<div class="sub">and ${num(soon.length - 8)} more</div>` : ""}
      ${rest ? `<div class="sub">${rest}</div>` : ""}</div>`;
  }
  if (scope.agents.length) {
    html += `<div class="agent"><div class="line"><span class="nm">Agents</span></div>${scope.agents.map((a) => `
      <div class="line"><span>${esc(a.name)}</span>${a.lifetime !== "task" ? statusBadge(a.state) : ""}${agentTags(a)}</div>
      ${a.error ? `<div class="err">${fold(a.error)}</div>` : ""}`).join("")}</div>`;
  }
  html += `<div class="agent">${about(scope.name)}</div></div>`;
  el.innerHTML = html;
  el.dataset.scope = scope.name;
  if (open) el.querySelector("details.about").open = true;
  for (const row of el.querySelectorAll("[data-task]")) row.onclick = () => openTask(row.dataset.task, row.dataset.run);
}

/// What the page says when it cannot draw: the problems and the buildings, in
/// words, and why there is no picture.
function renderText() {
  const el = $("site-text");
  el.hidden = !sceneFailed;
  $("site-stage").hidden = sceneFailed;
  $("site-tools").hidden = sceneFailed;
  if (!sceneFailed) return;
  const problems = [...model.attention.at.values()].flat().concat(model.attention.elsewhere);
  const nest = (node) => node.children.map((c) => `<li><button type="button" class="link-btn" data-scope="${esc(c.id)}">${esc(c.id)}</button>
    <span class="sub">${c.area ? "area" : `${esc(kindOf(c.id))} building`}</span>${c.children.length ? `<ul>${nest(c)}</ul>` : ""}</li>`).join("");
  el.innerHTML = `<p class="sub">This browser cannot draw the site: it needs WebGL. Here it is in words.</p>
    <h3>Needs attention</h3>${problems.length
      ? `<ul>${problems.map((p) => `<li>${esc(p.scope || "")} — ${esc(p.label)}: ${esc(p.title || p.agent || "")}</li>`).join("")}</ul>`
      : `<p class="sub">Nothing is stuck.</p>`}
    <h3>Areas and buildings</h3><ul>${nest(model.site.tree)}</ul>`;
  for (const row of el.querySelectorAll("[data-scope]")) row.onclick = () => select(row.dataset.scope);
}

// ------------------------------------------------------------------- lifecycle

function wire() {
  if (wired) return;
  wired = true;
  $("site-view").addEventListener("click", (e) => {
    const button = e.target.closest("button[data-view]");
    if (!button) return;
    setView(button.dataset.view);
    writeHash();
  });
  $("site-zin").onclick = () => scene?.zoom(1.3);
  $("site-zout").onclick = () => scene?.zoom(1 / 1.3);
  $("site-zfit").onclick = () => scene?.fit();
  document.addEventListener("factory:theme", () => scene?.repaint());
}

function setView(next) {
  view = next;
  for (const button of $("site-view").querySelectorAll("button")) {
    button.classList.toggle("on", button.dataset.view === view);
    button.setAttribute("aria-pressed", String(button.dataset.view === view));
  }
  scene?.setView(view);
}

/// Which view the URL names. From above is the ordinary one and writes nothing.
export function siteMode() {
  return view === "side" ? ["side"] : [];
}

/// Applied from the URL. `render` was the old name of the view from the side.
export function setSiteMode(name) {
  setView(name === "side" || name === "render" ? "side" : "above");
}

export async function showSite() {
  shown = true;
  wire();
  const none = !state.scopes.some((s) => inScope(s.name));
  $("site-empty").hidden = !none;
  $("site-wrap").hidden = none;
  if (none) {
    $("site-empty").textContent = "This instance has no scopes to put on the plan. Add a scope block to a directory's .factory/config.yaml and restart the daemon.";
    return;
  }
  if (!footprint) await loadFootprint();
  await ensureScene();
  if (!shown) return;
  draw();
  followRail();
}

export function hideSite() {
  shown = false;
  scene?.stop();
}

/// Called from app.js whenever a task, run or agent changes while the plan is
/// on screen, and when the rail selection does.
export function refreshSite() {
  if (!shown || !footprint) return;
  draw();
  followRail();
}

/// What a frame costs, for measuring.
export function siteStats() {
  return scene?.stats();
}
