//! Activity: a filterable window over the events this page has seen since it
//! opened.
//!
//! The daemon answers "what is true now" (`/api/tasks`, `/api/agents`) and
//! "what happened on this task or run" (its entries), but not "what happened,
//! in order, across everything" -- there is a live `/ws` stream and no queryable
//! history behind it yet. So this is a tail, not an archive, and the banner
//! says so: a log with a silent hole at the bottom reads as complete when it
//! is not, which is worse than admitting the hole.

import { $, esc, state } from "./core.js";
import { inScope, writeHash } from "./scopes.js";
import { progress } from "./bench-model.js";
import { shortId, timeText, taskLink, scopeLink, agentLink } from "./ui.js";

const LIMIT = 500;
const PAGE = 20;
let showAll = false;
let log = [];
let kind = "all";
let q = "";

/// The filter as a URL says it, against the filter as the buttons say it. The
/// `data-k` values are event-type prefixes -- `task_`, `run_` -- which are the
/// right thing to match on and the wrong thing to read in a link.
const SLUGS = { all: "all", tasks: "task_", runs: "run_", agents: "agent_" };
/// When the socket actually opened, not when this view first happened to be
/// shown. app.js's boot() connects the socket once, before anyone can have
/// clicked anything, so an event can already be sitting in `log` by the time
/// a person opens this tab -- stamping "now" at that point would claim a
/// narrower window than what was really captured, which is the same kind of
/// overclaiming the banner exists to rule out.
let watchSince = null;

/// Called from app.js the moment the socket opens. Idempotent: a reconnect
/// re-opens the same socket, but the watch itself started at the first open,
/// not the latest one.
export function markWatching() {
  if (!watchSince) watchSince = new Date();
  updateNote();
}

function updateNote() {
  const el = $("activity-note");
  if (!el) return;
  el.innerHTML = watchSince
    ? `live since ${timeText(watchSince.toISOString())} · nothing earlier is shown`
    : "connecting…";
}

/// The filter for the URL: nothing while it is on the default, because a link
/// should not carry a segment that says "unfiltered".
export function activityFilter() {
  const slug = Object.keys(SLUGS).find(k => SLUGS[k] === kind);
  return slug && slug !== "all" ? [slug] : [];
}

/// Applied from the URL, which can arrive before `initActivity` has run -- the
/// view is wired the first time it is shown, and a link can name a filter on a
/// page that is still booting. Everything here reads the static markup and the
/// module's own state, so either order works.
export function setActivityFilter(slug) {
  kind = SLUGS[slug] || "all";
  syncFilterButtons();
  renderActivity();
}

function syncFilterButtons() {
  for (const b of $("activity-kind").querySelectorAll("button")) {
    b.classList.toggle("on", b.dataset.k === kind);
  }
}

export function initActivity() {
  updateNote();
  syncFilterButtons();
  for (const b of $("activity-kind").querySelectorAll("button")) {
    b.onclick = () => {
      kind = b.dataset.k;
      syncFilterButtons();
      writeHash();
      renderActivity();
    };
  }
  $("activity-q").oninput = (e) => {
    q = e.target.value.trim().toLowerCase();
    renderActivity();
  };
  renderActivity();
}

/// Called from app.js for every event the socket delivers, whether or not
/// this view is the one on screen -- the tail has to keep filling while
/// someone is looking at the site plan, or switching here would show a gap
/// starting from just now instead of from when the page opened.
export function recordEvent(ev) {
  const row = describe(ev);
  if (!row) return;
  // Kept separate from `describe`: the scope a row belongs to is read off
  // the raw event, not the rendered summary, so it has to be worked out here
  // regardless of which fields `describe` chose to put in `label`/`detail`.
  row.scope = scopeOf(ev);
  log.unshift(row);
  if (log.length > LIMIT) log.length = LIMIT;
  if (state.tab === "activity") renderActivity();
}

/// The scope a task-keyed event happened in, read off `state.tasks` -- which
/// still has it, for `task_deleted`, because this runs before `app.js`
/// removes the entry. `undefined` for a task the snapshot never covered (a
/// very old event, or one that raced the initial load), or for an event with
/// no scope of its own (`daemon_started`); `renderActivity`'s filter treats
/// either as nothing to narrow, the way `inScope` fails open elsewhere for a
/// selection it cannot resolve yet.
function scopeOf(ev) {
  switch (ev.type) {
    case "task_created":
    case "task_updated":
      return ev.task.scope;
    case "task_deleted":
    case "task_entry":
      return state.tasks.get(ev.id)?.scope;
    case "run_started":
    case "run_updated":
      return state.tasks.get(ev.run.task_id)?.scope;
    case "agent_updated":
      return ev.agent.scope;
    case "agent_removed": {
      // `<scope>/<name>`, split on the *last* `/` -- a scope's own identity
      // can contain one now that it is a path, so only the agent's own name,
      // after it, is guaranteed to have none.
      const cut = ev.id.lastIndexOf("/");
      return cut < 0 ? undefined : ev.id.slice(0, cut);
    }
    case "agent_activity":
      return ev.scope;
    case "agent_configured":
      return ev.scope;
    case "agent_deleted":
      return ev.scope;
    case "agent_renamed":
      return ev.scope;
    case "roles_changed":
      return ev.scope;
    default:
      return undefined;
  }
}

/// The state a word is about, as one of the five state colours (`--st-*`).
const TONES = {
  pending: "queued", queued: "queued", idle: "queued",
  dispatching: "running", running: "running", verifying: "running", working: "running", ready: "running", starting: "running",
  blocked: "blocked", stopped: "queued",
  done: "done",
  failed: "failed", cancelled: "failed", error: "failed",
};

const plain = (word) => String(word ?? "").replace(/_/g, " ");

/// Journal notes name worktrees by their full path; inside the instance the
/// root says nothing.
function underRoot(text) {
  const root = String(state.root || "").replace(/\/+$/, "");
  return root ? text.split(`${root}/`).join("") : text;
}

/// A task named by its title when this page knows it, by a short id when not.
/// Markup.
function taskName(id) {
  const t = state.tasks.get(id);
  return taskLink(id, null, { label: t?.title || `task ${String(id).slice(0, 8)}` });
}

/// A name in an event, as the link to what it names (#415). `text` is what the
/// filter reads.
const scopeName = (name) => name && { text: name, html: scopeLink(name) };
const agentName = (scope, name) => name && { text: name, html: agentLink(scope, name) };
const taskTitle = (task) => task.title && { text: task.title, html: taskLink(task.id, null, { label: task.title }) };

/// One event in plain words: `label` and `text` are what is read and
/// filtered, `detail` is markup, `tone` the state it is about.
function describe(ev) {
  const at = new Date();
  const row = (kind, label, detail, status, text) => ({
    at, kind, label, detail, tone: TONES[status] || "", text: text ?? detail,
  });
  const say = (kind, label, parts, status) => {
    const named = parts.filter(Boolean).map((p) => (typeof p === "object" ? p : { text: String(p), html: esc(underRoot(String(p))) }));
    return row(kind, label, named.map((p) => p.html).join(" · "), status, underRoot(named.map((p) => p.text).join(" · ")));
  };
  switch (ev.type) {
    case "task_created":
      return say("task_", "Task created", [scopeName(ev.task.scope), taskTitle(ev.task)]);
    case "task_updated":
      return say("task_", `Task ${plain(ev.task.status)}`, [scopeName(ev.task.scope), taskTitle(ev.task)], ev.task.status);
    case "task_deleted":
      return row("task_", "Task deleted", taskName(ev.id), "", ev.id);
    case "task_entry":
      return say("task_", "Note", [ev.entry.source, plain(ev.entry.kind), ev.entry.message]);
    case "run_started":
    case "run_updated": {
      const title = state.tasks.get(ev.run.task_id)?.title;
      const label = ev.type === "run_started" ? "Run started" : `Run ${plain(ev.run.status)}`;
      const tail = `attempt ${ev.run.attempt}${ev.type === "run_started" ? ` · ${plain(ev.run.trigger)}` : ""}`;
      return row("run_", label, `${taskName(ev.run.task_id)} · ${esc(tail)}`,
        ev.type === "run_started" ? "running" : ev.run.status, `${title || ev.run.task_id} · ${tail}`);
    }
    // A bench run has no single scope of its own -- its cases can span
    // several -- so `scopeOf`'s default (`undefined`, narrowed by nothing)
    // is the honest answer for it, the same as for `daemon_started`.
    case "bench_run_updated": {
      const { settled, total } = progress(ev.run.attempts);
      return say("run_", `Bench run ${plain(ev.run.status)}`,
        [`${ev.run.dataset}@${ev.run.dataset_revision}`, `${settled}/${total} settled`], ev.run.status);
    }
    case "agent_updated":
      return say("agent_", `Agent ${plain(ev.agent.state)}`, [scopeName(ev.agent.scope), agentName(ev.agent.scope, ev.agent.name)], ev.agent.state);
    case "agent_removed":
      return say("agent_", "Agent removed", [ev.id]);
    case "agent_configured":
      return say("agent_", "Agent configured", [scopeName(ev.scope), agentName(ev.scope, ev.name)]);
    case "agent_deleted":
      return say("agent_", "Agent deleted", [`${ev.scope}/${ev.name}`]);
    case "agent_renamed":
      return say("agent_", "Agent renamed", [scopeName(ev.scope), `${ev.from} →`, agentName(ev.scope, ev.to)]);
    case "roles_changed":
      return say("agent_", "Role changed", [`${ev.name} in ${ev.scope}`]);
    case "agent_activity":
      return say("runtime_", `${ev.agent} ${plain(ev.status)}`, [scopeName(ev.scope), agentName(ev.scope, ev.agent), ev.subject], ev.status);
    case "daemon_started":
      return say("all", "Daemon started", [ev.instance]);
    default:
      return null;
  }
}

export function renderActivity() {
  const tbody = $("activity-rows");
  const empty = $("activity-empty");
  if (!tbody) return;
  const rows = log.filter((r) => {
    if (kind !== "all" && r.kind !== kind) return false;
    // Same narrowing every other view applies -- `tasks.js`, `agents.js`,
    // `dashboard.js`, `occupancy.js`, `site.js`. `r.scope == null` is an
    // event with no scope of its own (`daemon_started`) or one this page
    // never learned the scope of; either way there is nothing to narrow.
    if (r.scope != null && !inScope(r.scope)) return false;
    if (!q) return true;
    return (r.label + " " + r.text).toLowerCase().includes(q);
  });
  $("activity-count").textContent = log.length ? `${rows.length} of ${log.length} seen` : "";
  empty.hidden = rows.length > 0;
  empty.textContent = log.length
    ? "No events match."
    : "Nothing yet. This shows live events only: what happens while this page is open.";
  const shown = showAll ? rows : rows.slice(0, PAGE);
  tbody.innerHTML = shown.map((r) => `
    <tr>
      <td class="act-time">${timeText(r.at.toISOString())}</td>
      <td class="act-event"><span class="act-dot${r.tone ? ` ${r.tone}` : ""}"></span>${esc(r.label)}</td>
      <td class="act-detail">${r.detail}</td>
    </tr>`).join("");
  const more = $("activity-more");
  if (!more) return;
  more.hidden = showAll || rows.length <= PAGE;
  more.textContent = `Show all (${rows.length})`;
  more.onclick = () => { showAll = true; renderActivity(); };
}
