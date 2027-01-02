//! The vocabulary every page shares: the DOM helpers, the client state, the
//! HTTP call and the socket. Nothing here knows that a task or roster
//! page exists -- `connect` hands events back to whoever wired it up.

import { formHtml, wireForm } from "./login-form.js";

export const $ = (id) => document.getElementById(id);
export const esc = (s) => String(s ?? "").replace(/[&<>"]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c]));
export const TERMINAL = ["done", "failed", "cancelled"];

/// Bring the lit item of a row that scrolls sideways (the areas, the view
/// tabs, the scope list on a phone) into view, without moving the page.
export function revealActive(row) {
  const on = row?.querySelector?.(".on, [aria-current=true]");
  if (!on?.getBoundingClientRect) return;
  const box = row.getBoundingClientRect();
  const at = on.getBoundingClientRect();
  if (!box.width) return;
  if (at.left < box.left) row.scrollLeft -= box.left - at.left + 16;
  else if (at.right > box.right) row.scrollLeft += at.right - box.right + 16;
}

export const state = {
  roles: [],           // the roles that hold in every scope
  scopeRoles: {},      // scope name -> its roles, where they differ from `roles`
  roleBoard: null,     // the last /api/roles answer, for the Roles view
  roleBoardError: null,
  tab: "dashboard",
  tasks: new Map(),
  tasksLoading: false,  // true from boot until the first task list arrives (#403): views say "loading", never "none"
  scopes: [],          // configured scopes, each with its agents
  adapters: [],        // every agent adapter name, for the create form
  scopeNames: [],
  root: "",            // the instance root, so the rail can read a scope path
                       // as the config wrote it and not as the disk spells it
  scope: null,         // the rail's selection, by name; null is every scope
  level: null,         // the selected primary menu key ("dash", "proc", "harn", …);
                       // null until boot derives it from the tab, or a hash
                       // names one -- app.js's LEVEL_VIEWS is the one place
                       // that says which
  layer: null,         // `{ kind, args() }` of the overlay that is open (#415), for the URL
  open: null,          // task id shown in the modal
  runs: [],            // runs of the open task
  run: null,           // selected run id
  term: null,          // {kind:'run'|'agent', id} the terminal is showing
  poll: null,          // terminal poll timer, for a transcript that is not live
  termSocket: null,    // the live terminal's socket, while one is open
  agentPoll: null,
  runtimeConnections: [], // one diagnostic per effective runtime connection
  runtimeConnectionError: null,
  sitePoll: null,        // the site view's slow tick, for the half of it no event announces
  occ: null,              // the occupancy answer, as the daemon assembled it
  occStanding: false,     // the occupancy chart's "standing agents only" filter (#331)
  environment: null,      // last /api/environment answer: { sandboxes, credentials }
  environmentError: null,
  dependencies: null,       // selected scope's /api/dependencies report
  dependenciesError: null,
  dependenciesSegment: null,  // the tab a link asked for
  dependenciesFocus: null,  // a service row to highlight, when a link (the Metrics tab's, #333) asked for one
  infrastructure: null,   // last /api/infrastructure answer: { host, daemon, providers, unassigned }
  infrastructureError: null,
  login: null,            // last /api/login answer's `login`, for the Infrastructure page
  infrastructureUnavailable: false, // the daemon predates the endpoint (a bare 404), not a fault
  doctor: null,           // last /api/doctor answer's report
  doctorError: null,
  doctorUnavailable: false,
  backup: null,           // last /api/backup answer's report -- see backup::BackupReport
  backupError: null,
  backupUnavailable: false, // the daemon predates the endpoint (a bare 404), not a fault
  mac: null,              // last /api/host/power-mode answer's report -- see PowerModeReport (#260)
  macError: null,
  macUnavailable: false,  // the daemon predates the endpoint (a bare 404), not a fault
  macBusy: null,          // the mode being set right now, while its POST is in flight
  rules: null,            // last /api/rules answer's `rules`: the standing rules, and for whom there can be none (#463)
  environments: null,     // last /api/environments answer's report -- see environments::EnvironmentsReport
  environmentsError: null,
  environmentsUnavailable: false, // the daemon predates the endpoint (a bare 404), not a fault
  benchmarks: null,       // last /api/benchmarks answer: { configurations }
  benchmarksError: null,
  knowledge: null,        // last /api/knowledge answer: { root, present, notes, gaps, pages, findings }
  knowledgeError: null,
  policy: null,           // last /api/policy answer's report -- see PolicyReport in protocol.rs
  policyError: null,

  // L6 Direction, Goals tab (#99 slice 3) -- see GoalsReport in protocol.rs.
  goals: null,             // last /api/goals answer's report
  goalsError: null,
  goalsCycle: null,        // the cycle id the rail/switcher asked for; null defers to the daemon's own default (the current cycle)
  goalsMetrics: null,      // last /api/metrics?ids=... answer: { values, series, registry } -- registry (unit) and series, for the ids goals-model.js's metricIdsForReport names

  // L5 Improvement, Benchmarks tab -- three segments over one shared state
  // object, the same pattern `sandboxes.js`/`secrets.js` already share for
  // L2's two tabs. `benchSegment` is which of the three is showing;
  // `benchDatasetName`/`benchRunId` are the selection within it, kept here
  // rather than module-private so datasets.js and bench-runs.js can read and
  // write the selection without importing one another.
  benchSegment: "datasets",   // "datasets" | "runs" | "configurations"
  benchDatasetName: null,     // selected dataset, when benchSegment === "datasets"
  benchRunId: null,           // selected bench run id, when benchSegment === "runs"
  datasets: null,             // last /api/datasets answer: { root, datasets }
  datasetsError: null,
  dataset: null,              // last /api/datasets/{name} answer: { dataset, findings }
  datasetError: null,
  benchRuns: null,            // last /api/bench/runs answer: { runs }
  benchRunsError: null,
  benchRun: null,             // last /api/bench/runs/{id} answer: { run, results }
  benchRunError: null,
};


// ---------------------------------------------------------------- transport

export async function api(path, opts) {
  let answer = asking ? null : await send(path, opts);
  if (!answer || answer.res.status === 401) answer = await sendAfterLogin(path, opts);
  const { res, body } = answer;
  if (!body) throw new Error(`${res.status} ${res.statusText}`);
  if (body.status === "error") throw new Error(body.message);
  return body.data;
}

async function send(path, opts) {
  const res = await fetch(path, { headers: { "content-type": "application/json" }, ...opts });
  return { res, body: await res.json().catch(() => null) };
}

/// The login on screen, while there is one.
let asking = null;
/// What waits for it, once each: a page that polls asks for the same thing
/// again and again.
const waiting = new Map();
const MOST_WAITING = 200;
const STILL_MEANT_MS = 5 * 60 * 1000;

/// The login ended while this page was open. The daemon refused the request
/// before it did anything, so it is sent again after the login, and whoever
/// asked gets an answer rather than an error. Something pressed long before
/// the login is not: it may no longer be meant.
function sendAfterLogin(path, opts) {
  const method = opts?.method || "GET";
  const key = opts?.body && typeof opts.body !== "string" ? Symbol(path) : `${method} ${path} ${opts?.body || ""}`;
  if (waiting.has(key)) return waiting.get(key);
  if (waiting.size >= MOST_WAITING) return Promise.reject(new Error("Log in to go on"));
  const since = Date.now();
  const answer = (async () => {
    for (;;) {
      await loginAgain();
      if (method !== "GET" && Date.now() - since > STILL_MEANT_MS) {
        throw new Error("The login had ended, so nothing was sent. Do it again if you still want it.");
      }
      const again = await send(path, opts);
      if (again.res.status !== 401) return again;
    }
  })().finally(() => waiting.delete(key));
  waiting.set(key, answer);
  return answer;
}

/// Ask for the password over the page as it stands, so nothing typed into it
/// is lost. Resolves once somebody logged in.
export function loginAgain() {
  asking ??= new Promise((resolve) => {
    const back = document.activeElement;
    const box = document.createElement("dialog");
    box.className = "login-over";
    box.setAttribute("aria-label", "Log in");
    box.innerHTML = `<div class="login"><h1>Factory</h1><p>Your login has ended. Log in to go on where you were.</p>${formHtml()}</div>`;
    // There is nothing behind it to go back to without a login.
    box.oncancel = (e) => e.preventDefault();
    // Its keys are its own: the page's Escape would close what lies under it.
    box.onkeydown = (e) => { e.stopPropagation(); if (e.key === "Escape") e.preventDefault(); };
    document.body.appendChild(box);
    box.showModal();
    wireForm(box.querySelector("form"), () => {
      box.close();
      box.remove();
      asking = null;
      if (back?.isConnected) back.focus?.();
      resolve();
    });
  });
  return asking;
}

/// The code the daemon closes a socket with when its login has ended.
const LOGIN_ENDED = 4401;

/// Before a socket is opened again: is it the login that ended? A daemon that
/// does not answer at all is not, and is simply tried again.
export async function beforeReconnect(code) {
  if (code === LOGIN_ENDED) return loginAgain();
  const status = await fetch("/api/login", { cache: "no-store" }).then((res) => res.status, () => 0);
  if (status === 401) await loginAgain();
}

/// The socket, and nothing about what is on it. `handlers.snapshot` gets the
/// task list the daemon sends on connect, `handlers.event` every event after,
/// and the optional `handlers.open` fires the moment the socket is live --
/// which is the true start of "what this page has seen", for anything that
/// needs to say so honestly rather than counting from when its own view
/// happened to first be shown.
export function connect(handlers) {
  const ws = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`);
  ws.onopen = () => {
    $("dot").classList.add("live"); $("conn").textContent = "live";
    if (handlers.open) handlers.open();
  };
  ws.onclose = (e) => {
    $("dot").classList.remove("live"); $("conn").textContent = "reconnecting";
    setTimeout(async () => { await beforeReconnect(e.code); connect(handlers); }, e.code === LOGIN_ENDED ? 0 : 1500);
  };
  ws.onmessage = (m) => {
    let msg; try { msg = JSON.parse(m.data); } catch { return; }
    if (msg.status !== "ok") return;
    const d = msg.data;
    if (d.kind === "tasks") handlers.snapshot(d.tasks);
    else if (d.kind === "event") handlers.event(d.event);
  };
}

// -------------------------------------------------------------- the theme

/// Two named themes, remembered per browser. The choice is applied by a
/// script in the page head before the first paint; all this does is
/// change it and write it down. A browser that refuses storage still gets a
/// working switch, it just forgets by the next visit.
/// Each theme, and what pressing the switch would do from it.
const THEMES = { "foundry-dark": "Switch to light theme", "foundry-light": "Switch to dark theme" };

export function currentTheme() {
  const t = document.documentElement.dataset.theme;
  return THEMES[t] ? t : "foundry-dark";
}

export function setTheme(name) {
  const theme = THEMES[name] ? name : "foundry-dark";
  document.documentElement.dataset.theme = theme;
  try { localStorage.setItem("factory-theme", theme); } catch (e) { /* private window */ }
  const button = $("theme");
  // The switch is an icon (CSS picks which by theme); its name is the action.
  if (button) { button.setAttribute?.("aria-label", THEMES[theme]); button.title = THEMES[theme]; }
  // The site plan reads its palette through CSS custom properties and caches
  // it, so a switch has to tell it to read them again --
  // otherwise a scene already on screen keeps the colours it booted with.
  document.dispatchEvent(new CustomEvent("factory:theme"));
}

export function toggleTheme() {
  setTheme(currentTheme() === "foundry-dark" ? "foundry-light" : "foundry-dark");
}

// ------------------------------------------------------------ shared shapes

export function statusBadge(s) { return `<span class="badge s-${esc(s)}">${esc(s)}</span>`; }

export function since(iso) {
  const secs = Math.max(0, Math.round((Date.now() - new Date(iso).getTime()) / 1000));
  if (secs < 90) return `${secs}s`;
  if (secs < 5400) return `${Math.round(secs / 60)}m`;
  return `${Math.round(secs / 3600)}h`;
}

export function shortSpan(secs) {
  if (secs < 60) return `${Math.round(secs)}s`;
  if (secs < 5400) return `${Math.round(secs / 60)}m`;
  return `${(secs / 3600).toFixed(secs < 36000 ? 1 : 0)}h`;
}
