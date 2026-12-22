//! The site plan page (#413): one question at a glance -- what is being worked
//! on, where, and what is stuck.
//!
//! This module gathers the facts and owns the page around the drawing: the
//! view switch, the zoom buttons, the strip, the side panel and the text that
//! stands in when nothing can be drawn. `site-model.js` decides where
//! everything stands, `site-work.js` what is going on there, `site-scene.js`
//! draws it from `site-kinds.js` and `site-inside.js`, and `site-panel.js`
//! says it in words.
//!
//! Where the facts come from:
//!   - `/api/agents`: the scopes, their paths and agents, and the runs those
//!     agents have in flight;
//!   - `/api/site`: how big each scope is, what its repository is made of,
//!     which building it is drawn as, and the open runs with who asked for
//!     each and which folders it has changed;
//!   - `/api/operations`: the attention list, the same rows the Inbox shows,
//!     so the plan and the Inbox cannot disagree about what is wrong;
//!   - `state.tasks`: what has not started yet and what finished today.
//!
//! Nothing here reads a terminal or guesses a status.

import { $, esc, api, state } from "./core.js";
import { openTask } from "./tasks.js";
import { inScope, writeHash } from "./scopes.js";
import { inboxItems } from "./operations-model.js";
import { layoutSite, modelScopes, huesOf, joinAttention, stageAspect } from "./site-model.js";
import { createScene } from "./site-scene.js";
import {
  waitingOf, finishedToday, troubleLine, worstTone, roomList, occupants, vansOf, vanText, workingAt, ageText,
} from "./site-work.js";
import { stripHtml, summaryHtml, placeHtml, aboutHtml } from "./site-panel.js";

/// Every scope's `/api/site` answer by name, and `null` until one has come.
let footprint = null;
let openRuns = [];         // `/api/site`'s runs, open and only just ended
const seen = new Map();    // ended run -> when this page first saw it
let ticking = null;
let report = null, reportAt = 0;
let scene = null;          // the drawing, once it has loaded
let sceneFailed = false;
let loading = null;        // the drawing being loaded
let model = null;          // { site, attention }
let selected = null;       // what is selected: `b:`, `y:` or `a:` and a name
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
    openRuns = site.value.footprint.runs || [];
  }
  if (operations.status === "fulfilled") {
    report = operations.value.report;
    reportAt = Date.now();
  }
  $("site-loading").hidden = true;
}

const age = (iso) => ageText((Date.now() - Date.parse(iso)) / 1000);
const tasksOf = (scope) => [...state.tasks.values()].filter((t) => t.scope === scope);
/// How often the facts are asked for again while something runs: an agent
/// moving to another folder announces itself to nobody.
const TICK_MS = 10000;

/// Lay the site out again from what is known now. Only scopes, their sizes and
/// whether they have anything of their own reach the layout.
function buildModel() {
  if (!footprint || !state.scopes.length) return null;
  const scopes = modelScopes(state.scopes, [...state.tasks.values()], (name) => footprint.get(name)?.shape);
  const stage = $("site-stage");
  const aspect = stage.clientWidth ? stageAspect(stage.clientWidth / stage.clientHeight) : undefined;
  const site = layoutSite(scopes, { aspect });
  const rows = inboxItems(report, (Date.now() - reportAt) / 1000);
  return { site, rows, known: report != null, hues: huesOf(scopes), attention: joinAttention(site, rows) };
}

// ----------------------------------------------------------------- the drawing

const scopeNamed = (name) => state.scopes.find((s) => s.name === name);
const kindOf = (name) => footprint.get(name)?.building?.kind || "office";

/// The key of the place a scope is shown at, or null when it is not on the plan.
function keyFor(name) {
  if (name == null || !model) return null;
  if (model.site.buildings.some((b) => b.id === name)) return `b:${name}`;
  if (model.site.yards.some((y) => y.id === name)) return `y:${name}`;
  return model.site.areas.some((a) => a.id === name) ? `a:${name}` : null;
}

/// The labels, with what decides who gets the room: trouble first, then work,
/// then size. A problem is said in words on its label, and so is work, so
/// that a busy site and a quiet one differ at a glance.
function labelItems({ site, attention }) {
  const items = [];
  const place = (type, id, text, what, rows, rank) => items.push({
    key: `${type[0]}:${id}`, type, rank,
    // A phone has room for the name alone; colour and the strip say why.
    short: id,
    text: rows.length ? `${text} · ${troubleLine(rows)}`
      : rank[1] ? `${text} · ${rank[1] > 1 ? `${rank[1]} ` : ""}working` : text,
    tone: rows.length ? worstTone(rows) : rank[1] ? "busy" : null,
    aria: `${what}${rows.length ? `, ${troubleLine(rows)}` : ""}`,
  });
  const rowsAt = (id) => attention.at.get(id) || [];
  for (const b of site.buildings) {
    const rows = rowsAt(b.id), runs = workingAt(openRuns, b.id).size;
    place("building", b.id, b.id, `${b.id}, ${kindOf(b.id)} building${runs ? `, ${runs} working` : ""}`, rows, [rows.length, runs, b.w * b.h]);
  }
  for (const y of site.yards) {
    const rows = rowsAt(y.id), runs = workingAt(openRuns, y.id).size;
    place("yard", y.id, `${y.id} · yard`, `${y.id}, yard: the area's own work${runs ? `, ${runs} working` : ""}`, rows, [rows.length, runs, y.w * y.h]);
  }
  for (const a of site.areas) {
    if (a.id == null) continue;
    // What is in the area's own yard is said there, not twice.
    const own = site.yards.some((y) => y.id === a.id) ? [] : rowsAt(a.id);
    const inside = (attention.within.get(a.id) || 0);
    items.push({
      key: `a:${a.id}`, type: "area", tone: null, rank: [inside, 0, a.w * a.h],
      short: a.id,
      text: inside ? `${a.id} · ${inside} ${inside === 1 ? "problem" : "problems"}` : a.id,
      aria: `${a.id}, area${inside ? `, ${inside} need attention inside` : ""}${own.length ? `, ${troubleLine(own)}` : ""}`,
    });
  }
  return items;
}

/// What is inside each building and yard.
function floorInputs({ site, attention }) {
  const now = Date.now();
  const out = new Map();
  const floor = (key, name, yard) => {
    const tasks = tasksOf(name), figures = footprint.get(name);
    out.set(key, {
      yard,
      areas: figures?.areas || [],
      areasKnown: !!figures?.metrics.known,
      runs: openRuns.filter((r) => r.scope === name),
      scope: scopeNamed(name),
      waiting: waitingOf(tasks, now),
      done: finishedToday(tasks, now).length,
      failed: (attention.at.get(name) || []).filter((r) => r.kind === "failed_exhausted").length,
    });
  };
  site.buildings.forEach((b) => floor(`b:${b.id}`, b.id, false));
  site.yards.forEach((y) => floor(`y:${y.id}`, y.id, true));
  return out;
}

function vanList({ site }) {
  return vansOf(site, openRuns, Date.now(), seen).map((van) => ({ ...van, text: vanText(van, age(van.run.started_at)) }));
}

async function ensureScene() {
  if (scene || sceneFailed) return;
  loading ||= createScene({
    canvas: $("site-cv"), labels: $("site-labels"),
    onSelect: (key) => select(key, true),
    onVan: (run) => openTask(run.task_id, run.run_id),
  });
  scene = await loading;
  if (!scene) sceneFailed = true;
  else scene.setView(view, { animate: false });
}

/// The drawing takes the height the window has left below the strip. The
/// words beside it scroll within the same height.
function fitStage() {
  const stage = $("site-stage");
  if (stage.hidden) return;
  const phone = window.innerWidth <= 600;
  const top = stage.getBoundingClientRect().top + window.scrollY;
  const height = phone ? 300 : Math.max(460, Math.floor(window.innerHeight - top - 16));
  stage.style.height = `${height}px`;
  $("site-rail").style.maxHeight = window.innerWidth <= 1180 ? "" : `${height}px`;
}

function draw() {
  renderStrip();
  fitStage();
  model = buildModel();
  if (!model) return;
  renderText();
  if (scene) {
    const trouble = new Map();
    for (const [name, rows] of model.attention.at) trouble.set(keyFor(name), worstTone(rows));
    scene.setData({
      site: model.site,
      kinds: new Map(model.site.buildings.map((b) => [b.id, kindOf(b.id)])),
      hues: model.hues,
      labels: labelItems(model),
      floors: floorInputs(model),
      trouble,
      vans: vanList(model),
    });
    scene.select(selected);
  }
  renderStrip();
  fitStage();
  renderRail();
}

/// A scope picked in the rail is brought into view, never filtered to: the
/// neighbours stay where they are.
function followRail() {
  if (state.scope === followed) return;
  followed = state.scope;
  if (!state.scope) select(null, true);
  else {
    // An area picked in the rail shows the whole area, not only its yard.
    const area = model?.site.areas.some((a) => a.id === state.scope);
    const key = area ? `a:${state.scope}` : keyFor(state.scope);
    if (key) select(key, true);
  }
}

function select(id, focus = false) {
  selected = id;
  scene?.select(id, { focus });
  renderRail();
}

// ------------------------------------------------------ the strip and the panel

/// Every click in a list of rows: to a place, or to a task.
function wireRows(el) {
  el.onclick = (e) => {
    if (e.target.closest("[data-more]")) { el.classList.add("all"); fitStage(); return; }
    const row = e.target.closest("[data-go], [data-task]");
    if (!row) return;
    if (row.dataset.go) select(row.dataset.go, true);
    else openTask(row.dataset.task, row.dataset.run);
  };
}

/// Only rewritten when it says something else, so that a tick of the clock
/// takes neither the focus nor the scroll position away.
function setHtml(el, html) {
  if (el.dataset.html === html) return;
  const focused = el.contains(document.activeElement) ? [...el.querySelectorAll("button, summary")].indexOf(document.activeElement) : -1;
  el.dataset.html = html;
  el.innerHTML = html;
  wireRows(el);
  if (focused >= 0) el.querySelectorAll("button, summary")[focused]?.focus();
}

function renderStrip() {
  if (model) setHtml($("site-strip"), stripHtml(model.rows, model.known, keyFor));
}

/// The scope and everything below it.
function scopesUnder(name) {
  const find = (node) => (node.id === name ? node : node.children.map(find).find(Boolean));
  const out = new Set();
  const walk = (node) => { if (node) { out.add(node.id); node.children.forEach(walk); } };
  walk(find(model.site.tree));
  return out;
}

function renderRail() {
  if (!model) return;
  const el = $("site-rail");
  const name = selected?.slice(2);
  const scope = selected == null ? null : scopeNamed(name);
  const now = Date.now();
  const within = !scope ? null : selected[0] === "a" ? scopesUnder(name) : new Set([name]);
  const here = (other) => !within || within.has(other);
  const runs = openRuns.filter((r) => here(r.scope));
  const tasks = [...state.tasks.values()].filter((t) => here(t.scope));
  const at = runs.flatMap((r) => occupants([r], roomList(footprint.get(r.scope)?.areas, (r.changes?.folders || []).map((f) => f.name))));
  const rows = model.rows.filter((r) => !scope || (r.scope != null && here(r.scope)));
  const facts = { runs, rows, known: model.known, at, waiting: waitingOf(tasks, now), done: finishedToday(tasks, now), keyFor };
  const open = el.querySelector("details.about")?.open && el.dataset.scope === name;
  if (!scope) {
    setHtml(el, summaryHtml(facts));
  } else {
    const what = selected[0] === "b" ? `${kindOf(name)} building` : selected[0] === "y" ? "yard" : "area";
    setHtml(el, placeHtml({ ...facts, scope, what, open: openRuns, about: aboutHtml(footprint.get(name), selected[0] === "b") }));
  }
  el.dataset.scope = name || "";
  if (open) el.querySelector("details.about").open = true;
}

/// What the page says when it cannot draw: the problems and the buildings, in
/// words, and why there is no picture.
function renderText() {
  const el = $("site-text");
  el.hidden = !sceneFailed;
  $("site-stage").hidden = sceneFailed;
  $("site-tools").hidden = sceneFailed;
  if (!sceneFailed) return;
  const nest = (node) => node.children.map((c) => `<li><button type="button" class="link-btn" data-scope="${esc(c.id)}">${esc(c.id)}</button>
    <span class="sub">${c.area ? "area" : `${esc(kindOf(c.id))} building`}</span>${c.children.length ? `<ul>${nest(c)}</ul>` : ""}</li>`).join("");
  el.innerHTML = `<p class="sub">This browser cannot draw the site: it needs WebGL. Here it is in words.</p>
    <h3>Areas and buildings</h3><ul>${nest(model.site.tree)}</ul>`;
  for (const row of el.querySelectorAll("[data-scope]")) row.onclick = () => select(keyFor(row.dataset.scope));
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
  // A new window shape may want the site laid out another way; asked once the
  // dragging of its edge has paused.
  let settle = 0;
  window.addEventListener("resize", () => {
    clearTimeout(settle);
    settle = setTimeout(refreshSite, 150);
  });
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
  scene?.start();
  draw();
  followRail();
  ticking ||= setInterval(async () => {
    if (document.hidden || !openRuns.length) return;
    await loadFootprint();
    refreshSite();
  }, TICK_MS);
}

export function hideSite() {
  shown = false;
  clearInterval(ticking);
  ticking = null;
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
