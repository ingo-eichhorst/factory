//! The site plan page (#413): one question at a glance -- what is being worked
//! on, where, and what is stuck.
//!
//! This module gathers the facts and owns the page around the drawing: the
//! view switch, the zoom buttons, the sentence and the strip, the drawer over
//! the drawing's edge and the text that stands in when nothing can be drawn. `site-model.js` decides where
//! everything stands, `site-work.js` what is going on there, `site-scene.js`
//! draws it from `site-kinds.js` and `site-inside.js`, and `site-panel.js`
//! says it in words.
//!
//! Where the facts come from:
//!   - `/api/agents`: the scopes, their paths and the agents they declare;
//!   - `/api/site`: how big each scope is, what its repository is made of,
//!     which building it is drawn as, the open runs with who asked for each,
//!     and every instance of every agent: what it does and where (#493);
//!   - `/api/operations`: the attention list, the same rows the Inbox shows,
//!     so the plan and the Inbox cannot disagree about what is wrong;
//!   - `state.tasks`: what has not started yet and what finished today.
//!
//! Nothing here reads a terminal or guesses a status.

import { $, esc, api, state } from "./core.js";
import { showLayer } from "./detail.js";
import { inScope, writeHash } from "./scopes.js";
import { inboxItems } from "./operations-model.js";
import { layoutSite, modelScopes, huesOf, joinAttention, stageAspect } from "./site-model.js";
import { createScene } from "./site-scene.js";
import {
  waitingOf, finishedToday, troubleLine, worstTone, roomList, vansOf, vanText, workingAt, ageText, foldersOf, namesOf,
  sentence, whereOf,
} from "./site-work.js";
import { stripHtml, drawerHtml, agentsHere, aboutHtml, siteAboutHtml, layerOfRow } from "./site-panel.js";
import { onMore, relPath, setHtml } from "./ui.js";
import { agentLayer, pickTab, tabsHtml, taskLayer } from "./ui-model.js";

/// Every scope's `/api/site` answer by name, and `null` until one has come.
let footprint = null;
let openRuns = [];         // `/api/site`'s runs, open and only just ended
let people = [];           // its instances, every one of every agent
const seen = new Map();    // ended run -> when this page first saw it
let ticking = null;
let report = null, reportAt = 0;
let scene = null;          // the drawing, once it has loaded
let sceneFailed = false;
let loading = null;        // the drawing being loaded
let model = null;          // { site, attention }
let selected = null;       // what is selected: `b:`, `y:` or `a:` and a name
/// The drawer: closed, the whole site, or the place with that key (#415). A
/// key starting `?:` is a name from the address, not yet found on the plan.
let at = null;
let chosenTab = null;      // the tab the reader picked, which the address names
let shownTab = null;       // the one on screen, settled once per opening
let opener = null;         // what had the focus before the drawer took it
let followed = null;       // the rail selection last applied
let landed = false;        // the address's own drawer has been applied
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
    people = site.value.footprint.instances || [];
  }
  if (operations.status === "fulfilled") {
    report = operations.value.report;
    reportAt = Date.now();
  }
  $("site-loading").hidden = true;
}

const age = (iso) => ageText((Date.now() - Date.parse(iso)) / 1000);
const tasksOf = (scope) => [...state.tasks.values()].filter((t) => t.scope === scope);
/// How often the facts are asked for again while anybody is up. Who moves is
/// announced, but only for as long as somebody has asked for the plan lately
/// (`workplaces.rs`); and ages go on.
const TICK_MS = 30000;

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
    const rows = rowsAt(b.id), runs = workingAt(people, b.id).length;
    place("building", b.id, b.id, `${b.id}, ${kindOf(b.id)} building${runs ? `, ${runs} working` : ""}`, rows, [rows.length, runs, b.w * b.h]);
  }
  for (const y of site.yards) {
    const rows = rowsAt(y.id), runs = workingAt(people, y.id).length;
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
      people: people.filter((one) => one.scope === name),
      staffed: !!scopeNamed(name)?.agents.some((a) => a.declared),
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
    onSelect: (key) => (key == null ? closeDrawer() : openDrawer(key)),
    onLabel: pressLabel,
    onVan: (run) => showLayer(taskLayer(run.task_id, run.run_id)),
    onAgent: openPerson,
    onCrowd: (key) => openDrawer(key, { tab: "agents" }),
  });
  scene = await loading;
  if (!scene) sceneFailed = true;
  else scene.setView(view, { animate: false });
}

/// An instance: a standing one on its agent's page, which says which run it is
/// carrying out, and a run in a session of its own as that run.
function openPerson(id) {
  const one = people.find((p) => p.id === id);
  if (!one) return;
  const run = one.instance == null && openRuns.find((r) => r.run_id === one.run_id);
  showLayer(run ? taskLayer(run.task_id, run.run_id) : agentLayer(one.scope, one.agent, "now", one.instance));
}

/// A label or the diamond on it. With one problem it opens what is stuck, and
/// the camera flies there behind it; otherwise it opens the place.
function pressLabel(key) {
  const rows = key[0] === "a" ? [] : model.attention.at.get(key.slice(2)) || [];
  const layer = rows.length === 1 ? layerOfRow(rows[0]) : null;
  if (!layer) return openDrawer(key);
  select(key, true);
  showLayer(layer);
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
}

function draw() {
  renderStrip();
  fitStage();
  model = buildModel();
  if (!model) return;
  renderText();
  // A link may name a place that is not on this plan.
  at = resolve(at);
  if (at && at !== "site" && !placeName(at)) at = null;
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
  renderDrawer();
}

/// The scope a drawer key names, when it is on the plan.
function placeName(key) {
  const name = key.slice(2);
  return keyFor(name) && scopeNamed(name) ? name : null;
}

/// A scope picked in the rail is brought into view, never filtered to: the
/// neighbours stay where they are.
function followRail() {
  // A link that opened on the drawer: the camera goes where it says, once
  // there is a plan to go to. It says more than the rail does.
  if (!landed && model && scene) {
    landed = true;
    if (at) {
      followed = state.scope;
      return select(at === "site" ? null : at, true);
    }
  }
  if (state.scope === followed) return;
  followed = state.scope;
  if (!state.scope) closeDrawer({ quiet: true });
  else {
    // An area picked in the rail shows the whole area, not only its yard.
    const area = model?.site.areas.some((a) => a.id === state.scope);
    const key = area ? `a:${state.scope}` : keyFor(state.scope);
    if (key) openDrawer(key, { quiet: true });
  }
}

/// Ring a place and, when asked, bring the camera to it.
function select(id, focus = false) {
  selected = id;
  // On a desk the drawer lies over the right edge; a phone's sheet is below.
  scene?.select(id, { focus, inset: at && window.innerWidth > 600 ? $("site-drawer").offsetWidth || 348 : 0 });
}

/// `quiet` is for what the page does by itself: it neither pushes an address
/// nor takes the focus. `tab` is the one to show, where that is asked for.
function openDrawer(key, { quiet = false, tab = null } = {}) {
  const was = at;
  if ((key ?? "site") !== at) chosenTab = shownTab = null;
  if (tab) chosenTab = shownTab = tab;
  at = key ?? "site";
  select(at === "site" ? null : at, true);
  renderDrawer();
  if (quiet) return writeHash(true);
  // Opened is a place to come back from; another one in the open drawer is not.
  writeHash(!!was);
  if (!was) {
    opener = document.activeElement;
    // The sheet takes the lower half of a phone: the drawing moves above it.
    if (window.innerWidth <= 600) $("site-wrap").scrollIntoView({ block: "start" });
    // The drawer itself: a ring on its close button would read as a choice.
    $("site-drawer").focus({ preventScroll: true });
  }
}

function closeDrawer({ quiet = false } = {}) {
  if (!at) return select(null, true);
  const inside = $("site-drawer").contains(document.activeElement);
  at = null;
  select(null, true);
  renderDrawer();
  writeHash(quiet);
  if (inside) (opener?.isConnected ? opener : $("site-say"))?.focus({ preventScroll: true });
}

// ------------------------------------------------------ the strip and the drawer

function renderStrip() {
  if (!model) return;
  setHtml($("site-strip"), stripHtml(model.rows, model.known, keyFor));
  setHtml($("site-say"), esc(sentence(people, model.rows, model.known)));
  $("site-say").setAttribute("aria-expanded", String(at === "site"));
}

/// The scope and everything below it.
function scopesUnder(name) {
  const find = (node) => (node.id === name ? node : node.children.map(find).find(Boolean));
  const out = new Set();
  const walk = (node) => { if (node) { out.add(node.id); node.children.forEach(walk); } };
  walk(find(model.site.tree));
  return out;
}

const DRAWER_TABS = [
  { id: "work", label: "Work" },
  { id: "waiting", label: "Waiting" },
  { id: "done", label: "Done" },
  { id: "agents", label: "Agents" },
  { id: "about", label: "About" },
];

function renderDrawer() {
  const drawer = $("site-drawer");
  $("site-say").setAttribute("aria-expanded", String(at === "site"));
  drawer.hidden = !at || !model || at[0] === "?";
  if (drawer.hidden) return;
  const name = at === "site" ? null : at.slice(2);
  const scope = name && scopeNamed(name);
  const now = Date.now();
  const within = !name ? null : at[0] === "a" ? scopesUnder(name) : new Set([name]);
  const here = (other) => !within || within.has(other);
  const mine = people.filter((one) => here(one.scope));
  const names = namesOf(people);
  // The same rooms as on the floor, so that both say the same place.
  const rooms = new Map([...new Set(mine.map((one) => one.scope))].map((other) =>
    [other, roomList(footprint.get(other)?.areas, foldersOf(people.filter((one) => one.scope === other)))]));
  const named = mine.map((one) => ({
    one, name: names.get(one.id), note: whereOf(one, rooms.get(one.scope), now).note,
    run: openRuns.find((r) => r.run_id === one.run_id) || null,
  }));
  const tasks = [...state.tasks.values()].filter((t) => here(t.scope));
  const rows = model.rows.filter((r) => !name || (r.scope != null && here(r.scope)));
  const listed = new Set(rows.map((r) => r.task_id).filter(Boolean));
  const facts = {
    name,
    rows,
    // What needs attention is listed once, at the top.
    at: named.filter(({ one, run }) => ["starting", "working", "checking", "waiting"].includes(one.doing) && !(run && listed.has(run.task_id))),
    waiting: waitingOf(tasks, now),
    done: finishedToday(tasks, now),
    agents: agentsHere(state.scopes, named, within),
    keyFor,
    about: name ? aboutHtml(footprint.get(name), at[0] === "b") : siteAboutHtml(model.site),
  };
  const what = !name ? "The site" : at[0] === "b" ? `${kindOf(name)} building` : at[0] === "y" ? "Yard" : "Area";
  const path = scope ? relPath(scope.path) : "";
  setHtml($("site-head"), `<div class="d-what">${esc(what)}</div><h3>${esc(name || "Whole site")}</h3>
    ${path && path !== "." ? `<div class="sub">${path}</div>` : ""}`);
  const counts = { work: facts.rows.length + facts.at.length, waiting: facts.waiting.crates.length, done: facts.done.length, agents: facts.agents.length };
  // The first tab with something in it, decided when the drawer opens; after
  // that only the reader switches.
  const first = ["work", "waiting", "done", "agents"].find((id) => counts[id]) || "work";
  if (!shownTab && !state.tasksLoading) shownTab = first;
  const current = chosenTab || shownTab || first;
  setHtml($("site-tabs"), tabsHtml(DRAWER_TABS.map((t) => ({
    ...t, count: counts[t.id],
    dot: t.id === "work" && facts.rows.length ? (worstTone(facts.rows) === "fault" ? "bad" : "warn") : false,
  })), current, "This place"));
  setHtml($("site-rail"), drawerHtml(current, facts));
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
  for (const row of el.querySelectorAll("[data-scope]")) row.onclick = () => openDrawer(keyFor(row.dataset.scope));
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
  $("site-say").onclick = () => (at === "site" ? closeDrawer() : openDrawer("site"));
  $("site-close").onclick = () => closeDrawer();
  $("site-tabs").onclick = (e) => {
    const button = e.target.closest("[data-tab]");
    if (!button) return;
    chosenTab = shownTab = pickTab(DRAWER_TABS, button.dataset.tab);
    writeHash(true);
    renderDrawer();
  };
  onMore($("site-rail"), renderDrawer);
  // A link in the drawer or a chip opens over the plan (`detail.js`); the
  // camera flies to where it is, behind it.
  $("site-rail").addEventListener("click", (e) => {
    const where = e.target.closest("a[data-layer]") && e.target.closest("[data-go]");
    if (where) select(where.dataset.go, true);
  });
  $("site-strip").addEventListener("click", (e) => {
    if (e.target.closest("[data-more]")) { $("site-strip").classList.add("all"); fitStage(); return; }
    const chip = e.target.closest("[data-go]");
    if (!chip) return;
    if (chip.dataset.layer) select(chip.dataset.go, true);
    else openDrawer(chip.dataset.go);
  });
  // Escape closes the drawer, unless something lies over it.
  $("view-site").addEventListener("keydown", (e) => {
    if (e.key === "Escape" && at && !document.querySelector(".scrim, .dlg-scrim")) { e.preventDefault(); closeDrawer(); }
  });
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

/// Which view the URL names, and what the drawer is open on:
/// `at/<name>` for a building or an area, `…/yard` for a scope's yard, `…/area`
/// for an area whose name a building shares, `at/all` for the whole site, then
/// the tab the reader picked. From above with the drawer closed writes nothing.
export function siteMode() {
  const mode = view === "side" ? ["side"] : [];
  if (!at) return mode;
  if (at === "site") return [...mode, "at", "all", ...(chosenTab ? [chosenTab] : [])];
  const [kind, name] = [at[0], at.slice(2)];
  const suffix = kind === "y" ? ["yard"] : kind === "a" && model?.site.buildings.some((b) => b.id === name) ? ["area"] : [];
  return [...mode, "at", name, ...suffix, ...(chosenTab ? [chosenTab] : [])];
}

/// A `?:` key from the address, found on the plan once there is one.
function resolve(key) {
  if (key?.[0] !== "?" || !model) return key;
  const name = key.slice(2);
  return keyFor(name) && `${model.site.buildings.some((b) => b.id === name) ? "b" : "a"}:${name}`;
}

/// Applied from the URL. `render` was the old name of the view from the side.
export function setSiteMode(segments = []) {
  const cut = segments.indexOf("at");
  const [name, ...rest] = cut < 0 ? [] : segments.slice(cut + 1);
  const kind = ["yard", "area"].includes(rest[0]) ? rest.shift() : null;
  const next = !name ? null : name === "all" && !kind ? "site" : resolve(`${kind ? kind[0] : "?"}:${name}`);
  chosenTab = DRAWER_TABS.some((t) => t.id === rest[0]) ? rest[0] : null;
  setView(segments[0] === "side" || segments[0] === "render" ? "side" : "above");
  if (next === at) { if (model) renderDrawer(); return; }
  at = next;
  shownTab = null;
  if (!model) return;
  select(at && at !== "site" ? at : null, true);
  renderDrawer();
}

export async function showSite() {
  shown = true;
  wire();
  const none = !state.scopes.some((s) => inScope(s.name));
  $("site-empty").hidden = !none;
  $("site-say").hidden = none;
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
    if (document.hidden || people.every((one) => one.doing === "down")) return;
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
