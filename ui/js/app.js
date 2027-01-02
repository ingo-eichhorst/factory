//! The wiring: which view is showing, and what an event from the daemon means
//! for it. Every module below is a view or a piece of one; this is the only
//! file that knows about all of them.

import { $, api, state, connect, setTheme, currentTheme, toggleTheme, revealActive, TERMINAL } from "./core.js";
import { settle } from "./login-form.js";
import { initRail, writeHash, setRouter, readHash, applyRoute } from "./scopes.js";
import { dropModal } from "./modal.js";
import { applyLayer, layerNow } from "./detail.js";
import { LAYERS } from "./ui-model.js";
import { renderTasks, renderModal, loadJournal, retimeTerminal, applyTasksView, currentTasksView, setTasksView, loadTaskUsage } from "./tasks.js";
import { loadAgents, renderAgents, renderAgent, wireRoster, rosterTail, readRosterTail } from "./agents.js";
import { hideCard, loadOccupancy, renderOccupancy, wireOccupancy } from "./occupancy.js";
import { refresher } from "./refresh.js";
import { legacyAgentRoute, loadRuntimeConnections, renderRuntimeConnections, runtimeTabs } from "./agent-runtime.js";
import { loadRoles, rolesTabs, wireRoles } from "./roles.js";
import { openCreate } from "./task-form.js";
import { acceptWorkflowEvent, loadWorkflows, readWorkflowTail, renderWorkflows, wireWorkflows, workflowTail } from "./workflows.js";
import { dashboardTabs, inboxTabs, loadDashboard, renderDashboard, loadInbox, renderInbox, wireDashboard, isDashboardEditorOpen } from "./dashboard.js";
import { loadOperations, loadRules, showOperations, hideOperations, wireOperations, operationsTail, readOperationsTail } from "./operations.js";
import { loadNotifications, notificationsTail, wireNotifications } from "./notifications.js";
import { loadIntake, showIntake, hideIntake, refreshIntake, wireIntake } from "./intake.js";
import { touchesIntake } from "./intake-model.js";
import { taskUsageMoved } from "./usage-model.js";
import { initActivity, recordEvent, markWatching, renderActivity, activityFilter, setActivityFilter } from "./activity.js";
import { showSite, hideSite, refreshSite, siteMode, setSiteMode, loadFootprint } from "./site.js";
import { loadEnvironment, renderSandboxes, sandboxTabs } from "./sandboxes.js";
import { onSecretSaved, renderSecrets, secretTabs } from "./secrets.js";
import { dependencyTabs, loadDependencies, wireDependencies } from "./dependencies.js";
import { loadObservation, observationTail, wireObservation } from "./observation.js";
import { touchesSessions } from "./observation-model.js";
import { benchTail, loadBenchmarks, readBenchTail, renderBenchmarks, wireBenchmarkSegments } from "./benchmarks.js";
import { loadDatasets, openDataset, renderDatasetsSegment, wireDatasets } from "./datasets.js";
import { acceptBenchRunEvent, loadBenchRuns, openBenchRun, renderBenchRunsSegment } from "./bench-runs.js";
import { isNamed } from "./bench-model.js";
import { knowledgeTabs, loadKnowledge, knowledgeTail, readKnowledgeTail } from "./knowledge.js";
import { infrastructureTabs, loadInfrastructure, renderInfrastructure } from "./infrastructure.js";
import { refreshDoctor, renderDoctor, wireDoctor, doctorTabs } from "./doctor.js";
import { refreshBackup, renderBackup, wireBackup, backupTabs } from "./backup.js";
import { isBackupEvent } from "./backup-model.js";
import { refreshMac, renderMac, wireMac } from "./mac.js";
import { refreshDates, wireDates, loadDateBadges, dateTabs } from "./dates.js";
import { environmentTabs, refreshEnvironments, wireEnvironments } from "./environments.js";
import { isEnvironmentsEvent } from "./environments-model.js";
import { loadPolicy, policyRoute, reloadPolicy, wirePolicy } from "./policy.js";
import { goalsTabs, loadGoals, reloadGoals, wireGoals } from "./goals.js";
import { loadQuality, qualityTabs, wireQuality } from "./quality.js";
import { loadSuggestions, reloadSuggestions, wireSuggestions, suggestionsTail, readSuggestionsTail } from "./suggestions.js";
import { loadMetrics, wireMetrics } from "./metrics.js";
import { loadScenarios, reloadScenarios, scenarioTabs, wireScenarios } from "./scenarios.js";
import { budgetTabs, loadBudget, reloadBudget, wireBudget } from "./budget.js";
import { budgetEvent } from "./budget-model.js";
import { showPages, hidePages, loadPages, pagesTailNow, readPagesTailNow } from "./pages.js";

// ------------------------------------------------------------------ views
//
// Fifteen entries, not two: `showTab` used to toggle exactly two `hidden`
// containers and two button classes. It is a small registry now, but the
// rule is the same -- one view visible, one button lit, and whatever that
// view needs to start or stop doing while it is not the one on screen.
//
// `tail` is the rest of the URL, for the views that have somewhere further to
// be than themselves. `write` says what the view is showing, in segments; `read`
// puts a link's segments back. Both are the view's own vocabulary -- the router
// carries the array and never looks in it.
//
let activityStarted = false;

const VIEWS = {
  dashboard: { onShow: () => refresh.dashboard.now(), tail: dashboardTabs.tail() },
  // Scope pages (`#343`): polled lightly while shown, since a new version
  // arrives with a run's report rather than an event of its own.
  pages: { onShow: showPages, onHide: hidePages, tail: { write: pagesTailNow, read: readPagesTailNow } },
  // The daemon's attention list, every scope -- the same exceptions the
  // Line tab shows per scope (`#106`), so there is one list, filtered
  // two ways, and not two derivations that can disagree.
  inbox: { onShow: startInbox, onHide: stopAgentPoll, tail: inboxTabs.tail() },
  // What the owner was told on a channel (#463). The outbox writes a line into
  // its own journal for whatever it does, and that is the event (`onEvent`);
  // the poll is for a message bridge that fell silent, which announces nothing.
  notifications: { onShow: startNotifications, onHide: stopAgentPoll, tail: notificationsTail },
  // No poll: a policy read is cheap (catalogues on disk, the knowledge index,
  // the attestations store -- see `Request::Policy`'s doc comment) and
  // changes only when somebody attests or withdraws, which arrives as
  // `policy_changed` (`onEvent` below), the same no-poll rule `roles.js`
  // already follows for the same reason.
  // A policy's own page is the tab's tail (`#…/policy/<owner>/<framework>`):
  // the list and one policy's controls are one view, two screens.
  policy: { onShow: loadPolicy, tail: policyRoute },
  // Same reasoning as Policy: two small YAML files and a handful of already-
  // cached metric computations, re-read on every request, and a change only
  // ever arrives as `goals_changed` (a check-in), not on a clock.
  goals: { onShow: loadGoals, tail: goalsTabs.tail() },
  budget: { onShow: loadBudget, tail: budgetTabs.tail() },
  // Same again: the profiles are small YAML files re-read on every request,
  // and every value a scenario is judged on is already computed elsewhere.
  // What can change it arrives on the socket (`onEvent` below).
  quality: { onShow: loadQuality, tail: qualityTabs.tail() },
  // `#275`: same reasoning as Quality -- a small read, recomputed fresh on
  // every call, that changes only through an explicit action (file, task,
  // dismiss, done, ask), each of which reloads it itself.
  suggestions: { onShow: loadSuggestions, tail: { write: suggestionsTail, read: readSuggestionsTail } },
  // `#333`: one listing read per show, recomputed by the daemon; nothing
  // here changes on a clock, so no poll.
  metrics: { onShow: loadMetrics },
  // Not poll-free the same way: `loadScenarios` itself makes a second fetch
  // (`GET /api/metrics?ids=…`, for the titles a signpost strip needs) and
  // seeds the driver panel with one `POST /api/scenarios/whatif` call, so
  // this is a heavier `onShow` than its two neighbours -- still no poll,
  // since nothing here changes on a clock either.
  scenarios: { onShow: loadScenarios, tail: scenarioTabs.tail() },
  activity: {
    onShow: () => { if (!activityStarted) { initActivity(); activityStarted = true; } },
    tail: { write: activityFilter, read: ([f]) => setActivityFilter(f || "all") },
  },
  site: {
    onShow: startSite,
    onHide: stopSite,
    tail: { write: siteMode, read: setSiteMode },
  },
  tasks: { onShow: renderTasks }, // state.tasks is kept current; only drawn while shown
  workflows: {
    onShow: loadWorkflows,
    tail: { write: workflowTail, read: readWorkflowTail },
  },
  // No poll: every fact the report reads changes with a task, run, journal
  // or agent event, and `onEvent` refetches on those (`refresh.operations`).
  // `onHide` is where "since you last looked" is written down.
  // The L4 Line tab (`#106`): process operations, how Factory's own work is
  // running. Its view key was `operations` until `#185` gave that word to
  // the running systems (`environments` below); old links redirect.
  line: { onShow: showOperations, onHide: hideOperations, tail: { write: operationsTail, read: readOperationsTail } },
  // No poll either: an item changes only through a task event, and
  // `onEvent` refetches on the ones that touch intake (`touchesIntake`).
  intake: { onShow: showIntake, onHide: hideIntake },
  occupancy: {
    onShow: startOccupancy,
    onHide: () => { stopAgentPoll(); hideCard(); },
  },
  roster: { onShow: startRoster, onHide: stopAgentPoll, tail: { write: rosterTail, read: readRosterTail } },
  "agent-runtime": { onShow: startAgentRuntime, onHide: stopAgentPoll, tail: runtimeTabs.tail() },
  roles: { onShow: startRoles, onHide: stopAgentPoll, tail: rolesTabs.tail() },
  sandboxes: { onShow: startEnvironment, onHide: stopAgentPoll, tail: sandboxTabs.tail() },
  secrets: { onShow: startEnvironment, onHide: stopAgentPoll, tail: secretTabs.tail() },
  dependencies: { onShow: startDependencies, onHide: stopAgentPoll, tail: dependencyTabs.tail() },
  observation: { onShow: startObservation, onHide: stopAgentPoll, tail: observationTail },
  benchmarks: {
    onShow: startBenchmarks,
    onHide: stopAgentPoll,
    tail: {
      write: () => benchTail(),
      // `showTab` only calls `onShow` (`startBenchmarks`) when the page
      // itself changes; a tail change while Benchmarks is already showing
      // -- a typed hash, a rewritten link, a segment switched by app.js
      // itself -- lands here alone (`applyTail`'s else branch). Calling
      // `startBenchmarks` again is exactly what a fresh show would have
      // done, and every one of its loads already settles its own selection
      // and self-renders, so repeating it once more here is a correction,
      // never wasted work of a kind this app does not already tolerate
      // (see workflows.js's own note on `onShow` and `tail.read` overlapping).
      read: (tail) => {
        readBenchTail(tail);
        // The old address of a dataset or a run opens it over the list.
        const { benchDatasetName: name, benchRunId: run } = state;
        if (name) queueMicrotask(() => openDataset(name));
        if (run) queueMicrotask(() => openBenchRun(run));
        startBenchmarks();
      },
    },
  },
  knowledge: {
    onShow: startKnowledge,
    onHide: stopAgentPoll,
    tail: knowledgeTabs.tail({ write: knowledgeTail, read: readKnowledgeTail }),
  },
  infrastructure: { onShow: startInfrastructure, onHide: stopAgentPoll, tail: infrastructureTabs.tail() },
  // Operations (`#185`): the environments the systems Factory builds run
  // in. Polled -- a health check's answer arrives as a sample, not an event
  // -- and refetched on `deployment_updated` and
  // `environment_status_changed` (`onEvent` below).
  environments: { onShow: startEnvironments, onHide: stopAgentPoll, tail: environmentTabs.tail() },
  doctor: { onShow: startDoctor, onHide: stopAgentPoll, tail: doctorTabs.tail() },
  // Polled like Infrastructure -- the destination is a disk that can be
  // unplugged, which fires no event -- and refetched on every `backup_*`
  // event (`onEvent` below), which the daemon's own job publishes too.
  backup: { onShow: startBackup, onHide: stopAgentPoll, tail: backupTabs.tail() },
  // Not polled (`#260`): every read asks `sudo -n -l`, which the host may
  // log. Fetched when shown and on Refresh; a change answers with the
  // report itself.
  mac: { onShow: startMac, onHide: stopAgentPoll },
  dates: { onShow: startDates, onHide: stopAgentPoll, tail: dateTabs.tail() },
};

// ------------------------------------------------------------------- the URL
//
// The router owns `#<scope>/<page>`; everything after it is composed here,
// because this is the only file that knows what all the views are. A detail
// is not a property of one view -- a task or an agent opens over the
// dashboard, the roster, the occupancy chart and a hall on the site plan
// alike -- so it is a layer on any page (`detail.js`), after the view's own
// segments.

function viewTail(page) {
  const t = VIEWS[page] && VIEWS[page].tail;
  return t ? t.write() : [];
}

setRouter({
  pages: Object.keys(VIEWS),
  layers: LAYERS,
  // Links written while these three screens lived behind one Agents tab keep
  // working. The router consumes the old inner-view segment and writes the
  // equivalent peer page back into the hash.
  redirects: {
    agents: legacyAgentRoute,
    // `#185`: the L4 tab that was Operations is Line now, and "Operations"
    // means the running systems. A link to the old tab lands where it
    // always did.
    operations: (tail) => ({ page: "line", tail }),
  },
  tailOf: () => viewTail(state.tab),
  layerOf: layerNow,
});

/// The view's own segments and the layer's, split where the router found it.
const splitTail = (route) => (route ? [route.tail.slice(0, route.cut), route.tail.slice(route.cut)] : [[], []]);

/// A whole route onto the page: the view, what it was showing, and what is open
/// over it. Called only while the router is applying, so nothing written here
/// reaches the URL -- the router writes once, at the end, from what this left on
/// screen.
function applyTail(route) {
  const [view, layer] = splitTail(route);
  if (route.page !== state.tab) {
    showTab(route.page, view);
  } else {
    const t = VIEWS[route.page].tail;
    if (t) t.read(view, true);
  }
  applyLayer(layer);
}

// --------------------------------------------------------------- primary menu
//
// Dashboard is a peer of Factory's six decision levels in the first row. Its
// four operational views live together beneath it; the five implemented
// levels below it keep the view specific to each -- all six are live now.
// This single map drives the second row, menu switching and the hash
// fallback in `scopes.js`.
const LEVEL_VIEWS = {
  dash: ["dashboard", "pages", "site", "activity", "inbox", "notifications"],
  // Direction: intent, its resource limits, rules, then what-if outcomes.
  dir: ["goals", "budget", "policy", "scenarios"],
  // The work first, then how it is running. Intake sits beside Tasks: it
  // is the queue in front of them (`#119`). Operations closes the row: what
  // became of the work, running in public (`#431`; its facts are L1's).
  proc: ["tasks", "intake", "workflows", "line", "environments"],
  harn: ["occupancy", "roster", "agent-runtime", "roles"],
  env: ["sandboxes", "secrets", "dependencies", "observation"],
  // Quality closes the row: benchmarks and knowledge are how the work gets
  // better, quality attributes whether it has got good enough. Suggestions
  // (`#275`) follows: where the next round of "better" comes from. Metrics
  // (`#333`) closes it: the numbers every control, scenario and key result
  // above is judged against.
  imp: ["benchmarks", "knowledge", "quality", "suggestions", "metrics"],
  infra: ["infrastructure", "doctor", "backup", "mac", "dates"],
};

/// The live level that claims `tab`, for backfilling `state.level` before any
/// hash has been read -- `scopes.js` keeps the same lookup for the hash
/// itself, but it works from a copy of this map handed in through `initRail`,
/// not from this function.
function levelForTab(tab) {
  for (const level of Object.keys(LEVEL_VIEWS)) {
    if (LEVEL_VIEWS[level].includes(tab)) return level;
  }
  return null;
}

/// Light the selected level button and nothing else.
function renderLevels() {
  const row = $("levels");
  if (!row) return;
  for (const b of row.querySelectorAll(".lvl")) {
    b.classList.toggle("on", b.dataset.level === state.level);
  }
  revealActive(row);
}

/// Show only the second-row tabs that belong to the selected level. A
/// disabled level cannot reach this -- its buttons carry `disabled` and never
/// fire a click -- so `LEVEL_VIEWS` only ever needs the live levels.
function renderTabRow() {
  const views = LEVEL_VIEWS[state.level] || [];
  for (const k of Object.keys(VIEWS)) {
    $(`tab-${k}`).hidden = !views.includes(k);
  }
}

/// What clicking a level button does: light it, swap the second row to its
/// views, and land on the first of them if the tab on screen is not one --
/// the same rule a hash-driven level change follows in `rerender`.
function setLevel(level) {
  if (level === state.level || !LEVEL_VIEWS[level]) return;
  state.level = level;
  renderLevels();
  renderTabRow();
  const views = LEVEL_VIEWS[level];
  if (!views.includes(state.tab)) showTab(views[0]);
  else writeHash();
}

// ------------------------------------------------------------------- scope

/// What the rail does when the selection changes. Nothing is refetched: every
/// view already holds the whole answer and the scope only decides how much of it
/// is drawn. Re-render, never reload -- `loadAgents` rebuilds the rail, and a
/// reload here would send it straight round again.
function rerender(route) {
  // Back and forward move the level as well as the page and the scope
  // selection, and the level goes first: the second tab row is filtered by it,
  // and a page applied into a row that does not list it would be shown and
  // hidden in the same tick. `route.level` is only ever present when the change
  // came from the hash (a plain rail click carries none), and re-lighting the
  // row and re-filtering the second one is cheap enough to do unconditionally
  // rather than compare against what is already there.
  if (route && route.level) {
    state.level = route.level;
    renderLevels();
    renderTabRow();
  }
  // The rail hands the route over rather than reaching into the view, because
  // which view is showing is the page's business. A null `tail` is the rail
  // rebuilding itself, not a navigation: the URL already describes what is on
  // screen, and applying it again would re-open the task just closed.
  if (route && route.tail) applyTail(route);
  else if (route && route.page !== state.tab) showTab(route.page);
  // Unlike the other views, the dashboard's history cards are scoped on the
  // server (`/api/production` takes a scope), not just re-drawn narrower --
  // so a rail change has to refetch, not merely re-render.
  if (state.tab === "dashboard") { loadDashboard(); return; }
  // The Inbox is every scope's, whatever the rail says -- nothing to redo.
  if (state.tab === "inbox") { renderInbox(); return; }
  // So is what the owner was told.
  if (state.tab === "notifications") return;
  // The daemon narrows the page list to the selected subtree.
  if (state.tab === "pages") { void loadPages(); return; }
  // The daemon narrows the report to the selected subtree (`operations.js`'s
  // header), so a rail change refetches.
  if (state.tab === "line") { loadOperations().catch(error => console.warn("Line refresh failed", error)); return; }
  // And the environments report (`#185`), narrowed the same way.
  if (state.tab === "environments") { refreshEnvironments().catch(error => console.warn("Operations refresh failed", error)); return; }
  // So does the intake board: the daemon narrows it to the subtree.
  if (state.tab === "intake") { loadIntake(); return; }
  // Everything already in the tail is still there; a scope change only
  // changes how much of it is drawn, the same re-render `renderTasks` does
  // below for the tasks it already holds.
  if (state.tab === "activity") { renderActivity(); return; }
  if (state.tab === "site") { refreshSite(); return; }
  if (state.tab === "tasks") { renderTasks(); return; }
  if (state.tab === "workflows") { renderWorkflows(); return; }
  if (state.tab === "occupancy") renderOccupancy();
  else if (state.tab === "roster") renderAgents();
  else if (state.tab === "agent-runtime") renderRuntimeConnections();
  // Not a re-render: the roles in effect, and who holds them, are a
  // different answer in every scope, and the daemon is what resolves it.
  else if (state.tab === "roles") loadRoles();
  // Same reason: which controls apply and their status differ by scope --
  // the daemon folds the chain itself (`GET /api/policy?scope=`), so a rail
  // change refetches rather than narrowing what is already on screen.
  else if (state.tab === "policy") loadPolicy();
  // Same reason again: which objectives and roadmap items belong to a scope
  // is the daemon's own filter (`GET /api/goals?scope=`).
  else if (state.tab === "goals") loadGoals();
  else if (state.tab === "budget") void loadBudget();
  // Same reason again: which profiles bind a scope is its chain, folded by
  // the daemon (`GET /api/quality?scope=`).
  else if (state.tab === "quality") loadQuality();
  // Same reason again: `GET /api/suggestions?scope=` narrows to that
  // scope's own subtree (`#275`).
  else if (state.tab === "suggestions") void loadSuggestions();
  // `GET /api/metrics?scope=` lists what that subtree is measured by.
  else if (state.tab === "metrics") void loadMetrics();
  // Same reason again: `GET /api/scenarios?scope=` narrows the baseline and
  // every scenario's own policy delta to the asked subtree -- the one
  // exception is the driver panel's own `POST /api/scenarios/whatif`, which
  // carries no scope at all (`driverPanelHtml`'s own caption says so).
  else if (state.tab === "scenarios") loadScenarios();
  // Both L2 tabs answer to the rail. Secrets narrows only the rows that
  // belong to a scope: a credential in the owner's home belongs to none of
  // them and is reachable from all of them, so it survives every selection.
  else if (state.tab === "sandboxes") renderSandboxes();
  else if (state.tab === "secrets") renderSecrets();
  else if (state.tab === "dependencies") loadDependencies();
  else if (state.tab === "observation") loadObservation();
  else if (state.tab === "benchmarks") {
    // Every benchmark is for one scope, so the rail narrows all three lists.
    // They redraw from whatever they already hold -- no view here answers to
    // a scope-scoped fetch, unlike the dashboard above.
    renderBenchmarks();
    renderDatasetsSegment();
    renderBenchRunsSegment();
  }
  // What a scope knows is the daemon's own narrowing (`GET
  // /api/knowledge?scope=`), so a rail change refetches.
  else if (state.tab === "knowledge") void loadKnowledge();
  // The host, the daemon and the accounts are the whole instance's, whatever
  // the rail says; what narrows is the agents listed under each account and
  // under Unassigned -- the same split Secrets keeps for the home directory.
  else if (state.tab === "infrastructure") renderInfrastructure();
  else if (state.tab === "doctor") renderDoctor();
  // A backup is of the whole instance: no rail selection narrows it.
  else if (state.tab === "backup") renderBackup();
  // The host is the whole instance's, too.
  else if (state.tab === "mac") renderMac();
  else if (state.tab === "dates") refreshDates();
}

/// The rail is a view over `state.scopes`, so it is rebuilt wherever that is
/// refreshed -- here at boot and in `loadAgents`, which is the other place that
/// refetches /api/agents. Exported so that one does not have to know what the
/// rail has to be rebuilt with.
export function rebuildRail() {
  initRail(rerender, LEVEL_VIEWS);
}

// ------------------------------------------------------------------- tabs

/// `tail` is only passed when a link asked for one; a click on the tab itself
/// leaves the view showing whatever it was showing last. It is read before
/// `onShow` so the view starts up already pointed where the URL wants it,
/// instead of loading its default and then being moved.
function showTab(name, tail) {
  if (!VIEWS[name]) name = "dashboard";
  const prev = state.tab;
  if (prev !== name && VIEWS[prev] && VIEWS[prev].onHide) VIEWS[prev].onHide();
  state.tab = name;
  if (tail && VIEWS[name].tail) VIEWS[name].tail.read(tail, false);
  for (const k of Object.keys(VIEWS)) {
    $(`view-${k}`).hidden = k !== name;
    $(`tab-${k}`).classList.toggle("on", k === name);
  }
  VIEWS[name].onShow();
  revealActive($(`tab-${name}`).parentElement);
  // Last, not first: the hash is written from what is on screen, and until
  // `onShow` has run the view has not finished saying what that is.
  writeHash();
}

// Each live agent read gets its own cadence: the now-line, roster elapsed
// times, or the runtime connection.
function stopAgentPoll() {
  if (state.agentPoll) { clearInterval(state.agentPoll); state.agentPoll = null; }
}

/// A hall says two things, and only one of them announces itself. What Factory
/// is doing arrives as events and redraws the site the moment it changes; how
/// big a scope is changes when somebody commits, which fires no event Factory
/// will ever hear. So the site also ticks, slowly: without it, a page left
/// open on a quiet instance would keep drawing a hall at the size it was when
/// the tab was opened. The daemon caches the walk, so a tick that finds
/// nothing new costs a query, and `update` keeps the scene standing.
const SITE_TICK_MS = 60000;

function startSite() {
  refresh.site.now(true);
  stopSite();
  state.sitePoll = setInterval(refresh.site.soon, SITE_TICK_MS);
}

function stopSite() {
  if (state.sitePoll) { clearInterval(state.sitePoll); state.sitePoll = null; }
  hideSite();
}

function startOccupancy() {
  stopAgentPoll();
  refresh.occupancy.now();
  state.agentPoll = setInterval(refresh.occupancy.soon, 10000);
}

function startRoster() {
  stopAgentPoll();
  refresh.agents.now();
  const badges = async () => { await loadDateBadges(); renderAgents(); };
  badges();
  state.agentPoll = setInterval(badges, 10000);
}

/// No poll: roles change only when somebody writes one or gives one, and
/// both of those arrive as events.
function startRoles() {
  stopAgentPoll();
  loadRoles();
}

function startAgentRuntime() {
  stopAgentPoll();
  loadRuntimeConnections();
  state.agentPoll = setInterval(loadRuntimeConnections, 30000);
}

/// Both L2 tabs read one answer, so both `onShow` handlers point here rather
/// than each fetching their own: `loadEnvironment` only sets state, and this
/// is the one place -- app.js, which already knows every view -- that renders
/// both of them from it.
async function refreshEnvironment() {
  await Promise.all([loadEnvironment(), loadDateBadges()]);
  renderSandboxes();
  renderSecrets();
}

function startEnvironment() {
  stopAgentPoll();
  refreshEnvironment();
  state.agentPoll = setInterval(refreshEnvironment, 30000);
}

function startDependencies() {
  stopAgentPoll();
  refresh.dependencies.now();
  state.agentPoll = setInterval(refresh.dependencies.soon, 30000);
}

/// The poll is also what tells the daemon that somebody still looks (`#468`).
function startObservation() {
  stopAgentPoll();
  refresh.observation.now();
  state.agentPoll = setInterval(refresh.observation.soon, 30000);
}

// L5's two tabs each read their own answer and neither needs a poll: a
// configuration only changes when someone edits `config.yaml`, and the wiki
// only changes when someone edits a file, so a fetch on show plus Refresh is
// the whole story -- `stopAgentPoll` still runs, to clear a poll left running
// by whichever view was on screen before.
//
// Benchmarks now has three segments, and each fetches its own answer:
// configurations and the dataset list are cheap enough to load
// unconditionally, so switching segments in-tab is instant; bench runs are
// fetched only once the Runs segment is actually the one showing, whether
// that came from a click (`onBenchSegmentSwitch`) or straight off the hash on
// boot or reload. `loadDatasets`/`loadBenchRuns` each settle their own
// selection against the fresh answer and load its detail, so a deep link to
// one dataset or run needs nothing further here.
function startBenchmarks() {
  stopAgentPoll();
  loadBenchmarks();
  loadDatasets();
  if (state.benchSegment === "runs") loadBenchRuns();
}

/// Fired when the segmented control switches to a segment this file has not
/// loaded yet -- `benchmarks.js` cannot import `datasets.js`/`bench-runs.js`
/// itself (see its header comment), so it hands the switch back here, the one
/// file that already knows every view.
function onBenchSegmentSwitch(seg) {
  if (seg === "datasets" && !state.datasets) loadDatasets();
  if (seg === "runs" && !state.benchRuns) loadBenchRuns();
}

function startKnowledge() {
  stopAgentPoll();
  loadKnowledge();
}

/// L1 reads one answer and renders one view from it, on the same thirty
/// seconds the L2 tabs poll at: the host's uptime, load and free disk move
/// without any event to announce it, and the daemon collects them fresh on
/// every request rather than caching them.
async function refreshInfrastructure() {
  await loadInfrastructure();
  renderInfrastructure();
}

function startInfrastructure() {
  stopAgentPoll();
  refreshInfrastructure();
  state.agentPoll = setInterval(refreshInfrastructure, 30000);
}

function startEnvironments() {
  stopAgentPoll();
  refreshEnvironments().catch(error => console.warn("Operations refresh failed", error));
  state.agentPoll = setInterval(refreshEnvironments, 30000);
}

function startDoctor() {
  stopAgentPoll();
  refresh.doctor.now();
  state.agentPoll = setInterval(refresh.doctor.soon, 30000);
}

function startBackup() {
  stopAgentPoll();
  refreshBackup();
  state.agentPoll = setInterval(refreshBackup, 30000);
}

function startMac() {
  stopAgentPoll();
  refreshMac().catch(error => {
    state.macError = `Could not refresh Mac: ${error.message}`;
    const failed = $("mac-error");
    if (failed) {
      failed.textContent = state.macError;
      failed.hidden = false;
    }
  });
}

function startDates() {
  stopAgentPoll();
  refreshDates();
  state.agentPoll = setInterval(refreshDates, 30000);
}

function startInbox() {
  stopAgentPoll();
  loadRules();
  loadInbox();
  state.agentPoll = setInterval(loadInbox, 30000);
}

function startNotifications() {
  stopAgentPoll();
  refresh.notifications.now();
  state.agentPoll = setInterval(refresh.notifications.soon, 30000);
}

// ---------------------------------------------------------------------- boot

async function boot() {
  settle();
  // Before anything loads, so a returning visitor never sees the other shape
  // flash up first.
  applyTasksView(currentTasksView());

  // The task list is by far the biggest thing this page reads, and most views
  // do not need it: nothing below waits for it (#403).
  state.tasksLoading = true;
  keepChromeHeight();

  await Promise.all([loadInstance(), loadScopes()]);

  // /api/agents is the only endpoint that carries a scope's path, so the tree
  // cannot be built before it has answered. The rail reads the hash on the way
  // up, which is why the selection is in place before anything below draws.
  rebuildRail();

  // The head already applied the theme; this puts its name on the switch.
  setTheme(currentTheme());
  $("theme").onclick = () => toggleTheme();

  for (const k of Object.keys(VIEWS)) {
    $(`tab-${k}`).onclick = () => showTab(k);
  }
  // Only Dashboard and the five live levels reach here with a working click --
  // Every level is live, so every button gets a handler.
  for (const b of $("levels").querySelectorAll(".lvl")) {
    b.onclick = () => setLevel(b.dataset.level);
  }
  for (const b of $("tasks-view").querySelectorAll("button")) {
    b.onclick = () => setTasksView(b.dataset.view);
  }
  $("runtime-refresh").onclick = () => loadRuntimeConnections();
  wireRoles();
  wireRoster();
  wirePolicy();
  wireGoals();
  wireBudget();
  wireQuality();
  wireSuggestions();
  wireMetrics();
  wireScenarios();
  $("environment-refresh").onclick = () => refreshEnvironment();
  $("secrets-refresh").onclick = () => refreshEnvironment();
  onSecretSaved(() => refreshEnvironment().catch(error => console.warn("Environment refresh failed", error)));
  wireDependencies();
  wireObservation();
  $("benchmarks-refresh").onclick = () => {
    loadBenchmarks();
    loadDatasets();
    if (state.benchSegment === "runs") loadBenchRuns();
  };
  wireBenchmarkSegments(onBenchSegmentSwitch);
  wireDatasets();
  $("knowledge-refresh").onclick = () => loadKnowledge();
  $("infrastructure-refresh").onclick = () => refreshInfrastructure();
  wireDoctor();
  wireBackup();
  wireMac();
  wireDates();
  wireEnvironments();
  wireOccupancy();
  $("newTask").onclick = () => openCreate();
  wireDashboard();
  wireWorkflows();
  wireOperations();
  loadRules(); // the dashboard and the Line page answer questions too
  wireIntake();
  wireNotifications();
  // A page in a background browser tab skips its refetches; coming back is
  // when it catches up, once.
  document.addEventListener("visibilitychange", () => { if (!document.hidden) refreshOnScreen(); });

  // The hash is the boot route. Read here rather than in `initRail`, which runs
  // before any of the wiring above: a view cannot be shown until it can work.
  // `showTab` unconditionally, even for the dashboard the page already has on
  // screen, because a view that is never shown is never loaded either.
  const route = readHash();
  // The level first, and before the route is applied: the second tab row is
  // filtered by it, so a page shown while the level still says otherwise would
  // land in a row that hides it. `initRail` has already taken the level off the
  // hash if it named one; this backfills the case where it did not, which is
  // every hash written before levels existed.
  if (!state.level) state.level = levelForTab(route ? route.page : state.tab);
  renderLevels();
  renderTabRow();
  const [view, layer] = splitTail(route);
  applyRoute(() => {
    showTab(route ? route.page : "dashboard", view);
    applyLayer(layer);
  });

  // The socket sends the whole task list as it connects, then every event
  // after it, so that is where the list comes from. Asking over HTTP as well
  // would read it twice; it is only the way through when no socket opens.
  connect({ snapshot: tasksArrived, event: onEvent, open: markWatching });
  setTimeout(async () => {
    if (!state.tasksLoading) return;
    try {
      const tasks = (await api("/api/tasks")).tasks;
      // A snapshot that got here first is the newer of the two.
      if (state.tasksLoading) tasksArrived(tasks);
    } catch { /* the websocket snapshot will fill it in */ }
  }, SNAPSHOT_WAIT_MS);
}

const SNAPSHOT_WAIT_MS = 3000;

/// The whole task list, on connect and again after a lag: replace what was
/// there and redraw whatever on screen reads it.
function tasksArrived(tasks) {
  state.tasks = new Map(tasks.map(t => [t.id, t]));
  state.tasksLoading = false;
  renderTasks();
  if (state.tab === "dashboard") renderDashboard();
  if (state.tab === "site") refreshSite();
  // A task opened from a link before the list was here is filled in now.
  if (state.open) { renderModal(); retimeTerminal(); }
  renderAgent();
  refresh.operations.soon();
}

async function loadInstance() {
  try {
    const info = (await api("/api/status")).status;
    $("instance").textContent = info.instance;
    // Where it lives is a tooltip's worth, not a header's (#403).
    $("instance").title = info.root || "";
    state.scopeNames = info.scopes || [];
    // A scope's served path is absolute, and the rail wants it the way the
    // config wrote it. This is the only endpoint that says where the instance
    // is, and it answers before the rail is built. Unanswered leaves the paths
    // whole, which draws a deeper tree but never a wrong one.
    state.root = info.root || "";
  } catch (e) {
    $("instance").textContent = e.message;
    $("instance").title = e.message;
  }
}

async function loadScopes() {
  try {
    // `available` is served once, alongside the scopes rather than copied
    // onto each of them -- see `Payload::Scopes` -- so it is read from the
    // board itself, not from `scopes[0]` any more.
    const board = await api("/api/agents");
    state.scopes = board.scopes;
    state.adapters = board.available;
  } catch { state.scopes = []; }
}

/// The scope list sticks under the header, whose height depends on the
/// window: publish it as `--chrome-h`, and keep the lit tabs in view.
function keepChromeHeight() {
  const chrome = document.querySelector?.(".chrome");
  if (!chrome || typeof ResizeObserver === "undefined") return;
  new ResizeObserver(() => {
    document.documentElement.style.setProperty("--chrome-h", `${chrome.offsetHeight}px`);
    for (const row of [$("levels"), chrome.querySelector(".tabs"), $("rail")]) revealActive(row);
  }).observe(chrome);
}

boot();

// ------------------------------------------------------------------- events

/// What an event means for what is on screen. This is the one place that knows
/// every view, which is why it lives in the wiring and not in the transport.
function onEvent(ev) {
  // Read before the switch below overwrites it: the Quality tab reloads on a
  // `quality=` task's status *changing*, not on every progress update.
  const priorTask = ev.task ? state.tasks.get(ev.task.id) : null;
  recordEvent(ev);
  if (ev.type.startsWith("workflow_")) acceptWorkflowEvent(ev);

  switch (ev.type) {
    case "task_created":
    case "task_updated":
      state.tasks.set(ev.task.id, ev.task);
      renderTasks();
      if (state.open === ev.task.id) renderModal();
      renderAgent();
      if (state.tab === "dashboard") renderDashboard();
      // Judging is asynchronous: a bench attempt's task settles (this
      // event) well before its gate finishes and `bench_run_updated`
      // delivers the verdict. Without this, the selected run's matrix would
      // sit on "running" the whole time the gate is out, rather than
      // showing "judging" the moment the task itself is actually done.
      if (state.tab === "benchmarks" && ev.task.bench_origin && isNamed(state.benchRun?.run, ev.task.bench_origin.bench_run_id)) {
        renderBenchRunsSegment();
      }
      break;
    case "task_deleted":
      state.tasks.delete(ev.id);
      renderTasks();
      if (state.open === ev.id) { dropModal(); writeHash(true); }
      if (state.tab === "dashboard") renderDashboard();
      break;
    case "task_entry":
      if (state.open === ev.id) loadJournal();
      break;
    case "run_started":
    case "run_updated":
      if (state.open === ev.run.task_id) {
        const i = state.runs.findIndex(r => r.id === ev.run.id);
        // A new usage reading moves the task's sum too (#117), and so does
        // a run turning terminal, or gaining its re-estimate, with its usage
        // unchanged -- the comparisons read those. Re-read only then, not
        // on every flicker of something else.
        const usageMoved = taskUsageMoved(i >= 0 ? state.runs[i] : null, ev.run);
        if (i >= 0) state.runs[i] = ev.run; else state.runs.unshift(ev.run);
        if (usageMoved) loadTaskUsage().then(renderModal);
        // A new run is the one worth watching.
        if (ev.type === "run_started") state.run = ev.run.id;
        renderModal();
        retimeTerminal();
      }
      break;
    case "bench_run_updated":
      acceptBenchRunEvent(ev.run);
      break;
  }
  // Occupancy and roster are reads over runs and standing agents; either can
  // change out from under them without a task event at all.
  if (ev.type.startsWith("run_") || ev.type.startsWith("agent_")) {
    // An agent being busy is not a run or a session: the chart's own poll
    // picks it up, and `agent_activity` fires several times a minute.
    if (ev.type !== "agent_activity") refresh.occupancy.soon();
    refresh.agents.soon();
  }
  // A role written or removed changes what every scope below it has, and a
  // role given or a declaration changed changes who holds what. Not
  // `agent_activity`, which is a runtime saying an agent is busy, several
  // times a minute.
  if (ev.type === "roles_changed" || ev.type === "agent_updated" || ev.type === "agent_removed"
      || ev.type === "agent_configured" || ev.type === "agent_deleted" || ev.type === "agent_renamed") {
    if (state.tab === "roles") loadRoles();
    else if (ev.type === "roles_changed") refresh.agents.soon();
  }
  // The site draws queued work too -- the crates at a hall's door, and the
  // floors its scope's load lights -- so a task arriving, being taken or being
  // deleted changes what it shows even when no run has started yet. Not
  // `task_entry`, which is one event per line an agent writes: the journal
  // says nothing about how full a hall is.
  if (ev.type.startsWith("run_") || ev.type.startsWith("agent_")
      || ev.type === "task_created" || ev.type === "task_updated" || ev.type === "task_deleted"
      // Somebody works, rests or moved to another folder (#493).
      || ev.type === "sessions_observed") {
    refresh.site.soon();
  }
  // A run reaching a terminal state is the one event that can change what
  // `/api/production` answers -- the dashboard's history cards refetch on it
  // rather than waiting for the window or scope to change.
  if (ev.type === "run_updated") refresh.dashboard.soon();
  // A dashboard layout was saved or reset, here or from another session
  // (`#160`). Skipped while Customise is open on this page: a saver's own
  // submit already refreshes locally and closes the editor before this
  // could fire for it, so a refetch arriving here is always someone else's
  // change, and it must never clobber a draft in progress.
  if (ev.type === "dashboard_changed" && state.tab === "dashboard" && !isDashboardEditorOpen()) loadDashboard();
  // An attestation recorded or withdrawn, published on both -- see
  // `Event::PolicyChanged`. Reload whenever the tab is open, not only when
  // the scope it names is the one on screen: an ancestor's attestation can
  // change a descendant's rollup too, and `reloadPolicy` also refreshes the
  // control detail modal, if one happens to be open.
  if (ev.type === "policy_changed" && state.tab === "policy") reloadPolicy();
  // The same event carries a reporting-clock submission too (`Attestation.
  // clock`, `#157`/`#170` phase 2): the Inbox's own overdue/due-soon rows
  // (`inboxClockRows`, `clock-model.js`) can flip to `met` right under a
  // person, so it reloads the same way -- `loadInbox` re-reads both
  // `/api/operations` and `/api/policy/clock` together. Intake is not
  // wired here: its board reloads on a task event, and a clock submission
  // alone touches neither.
  if (ev.type === "policy_changed" && state.tab === "inbox") {
    loadInbox().catch(error => console.warn("could not refresh the Inbox after a policy change", error));
  }
  // And a task carrying a `policy=` label appearing, changing status or going
  // away, which is `open_tasks` changing under a gap's "Create task"/"Task
  // open" (#98) -- the same rule, and the same restraint, as the Quality
  // tab's `quality=` label below.
  const policyTask = ev.task && ev.task.labels && ev.task.labels.policy;
  if (state.tab === "policy" && ((ev.type === "task_created" && policyTask)
      || (ev.type === "task_updated" && policyTask && (!priorTask || priorTask.status !== ev.task.status))
      || ev.type === "task_deleted")) {
    reloadPolicy();
  }
  if (state.tab === "policy" && ["workflow_created", "workflow_updated", "workflow_deleted"].includes(ev.type)) {
    reloadPolicy();
  }
  // A check-in recorded against a manual key result -- see `Event::GoalsChanged`.
  // Reload whenever the tab is open: `reloadGoals` also refreshes the key
  // result detail modal, if one happens to be open on the checked-in key
  // result.
  if (ev.type === "goals_changed" && state.tab === "goals") reloadGoals();
  if (state.tab === "budget" && budgetEvent(ev)) reloadBudget();
  // A backup taken (by a person or the schedule), failed or verified.
  if (isBackupEvent(ev) && state.tab === "backup") refreshBackup();
  if (ev.type === "important_dates_updated" || ev.type === "policy_changed") {
    if (state.tab === "dates") refreshDates();
    if (state.tab === "dashboard") loadDashboard();
    if (state.tab === "inbox") loadInbox();
    if (state.tab === "roster") loadDateBadges().then(renderAgents);
    if (state.tab === "sandboxes" || state.tab === "secrets") refreshEnvironment().catch(error => console.warn("Environment refresh failed", error));
    if (state.tab === "environments") refreshEnvironments();
  }
  // A deployment began or ended, or an environment's status changed.
  if (ev.type === "environment_status_changed" && state.tab === "inbox") refresh.operations.soon();
  if (isEnvironmentsEvent(ev) && state.tab === "environments") refreshEnvironments().catch(error => console.warn("Operations refresh failed", error));
  if (ev.type === "task_entry" || ev.type === "run_updated") refresh.doctor.soon();
  // A scenario's own policy delta and goal-scenario probabilities are read
  // off the same live evidence and check-ins those two events already name;
  // `reloadScenarios` is a full reload (the forecast itself is a Monte Carlo
  // draw the daemon has to recompute, not a client-side re-render), so this
  // deliberately does not also answer to `run_updated`/`task_created` --
  // Refresh covers those, the same restraint the Scenarios tab's own `onShow`
  // comment explains.
  if ((ev.type === "policy_changed" || ev.type === "goals_changed") && state.tab === "scenarios") reloadScenarios();
  // Three things move the Quality tab, and only while it is open:
  // `quality_changed` (a profile or a chain changed -- noticed on some read,
  // see `Event::QualityChanged`); a run reaching a terminal state, which is
  // when a fitness function's verdict lands and a production metric moves
  // (not every `run_updated` -- a run reporting progress changes nothing a
  // scenario reads); and a task carrying a `quality=` label appearing,
  // changing status or going away, which is `open_tasks` changing under a
  // scenario's "Create task" -- not every `task_updated` it sends, most of
  // which are progress. A deleted task's event carries only its id, so any
  // deletion reloads -- rare enough not to be worth telling apart.
  const qualityTask = ev.task && ev.task.labels && ev.task.labels.quality;
  if (state.tab === "quality" && (ev.type === "quality_changed"
      || (ev.type === "run_updated" && TERMINAL.includes(ev.run.status))
      || (ev.type === "task_created" && qualityTask)
      || (ev.type === "task_updated" && qualityTask && (!priorTask || priorTask.status !== ev.task.status))
      || ev.type === "task_deleted")) {
    refresh.quality.soon();
  }
  // Every fact `/api/operations` reads arrives as one of these (PR #113 adds
  // no event of its own). Not `agent_activity`, a runtime saying an agent is
  // busy several times a minute, which changes nothing the report says.
  if ((ev.type.startsWith("task_") || ev.type.startsWith("run_") || ev.type.startsWith("agent_")) && ev.type !== "agent_activity") {
    refresh.operations.soon();
  }
  // What the outbox did: a message sent, settled, handed to the manager, or
  // the settings changed (#463).
  if (ev.type === "task_entry" && ev.id === "factory:outbox") refresh.notifications.soon();
  // An item handed in, triaged, decided or deleted; a triage run moving.
  if (touchesIntake(ev)) refreshIntake();
  if (ev.type === "task_entry" || ev.type === "run_updated") refresh.dependencies.soon();
  if (touchesSessions(ev)) refresh.observation.soon();
  // `#275`: a fresh filing from any run, anywhere -- `file_suggestion`
  // journals it as a `task_entry` of kind `suggestion`. Dismiss/done/ask/
  // task-creation redraw themselves from their own response, the same
  // self-contained way Quality's "Create task" does, so they need no
  // event of their own.
  if (state.tab === "suggestions" && ev.type === "task_entry" && ev.entry?.kind === "suggestion") {
    reloadSuggestions();
  }
}

/// Every view that refetches on events, each through the one guard in
/// `refresh.js`: at most one read per interval, never two of the same at
/// once, none while nobody can see it. The unscoped `/api/operations` walks
/// sixty days of runs and the journal of every open one, and
/// `/api/occupancy` holds the daemon up while it reads, which is why it waits
/// longer than the others.
const OCCUPANCY_REFRESH_MS = 5000;
const onTab = (...tabs) => () => tabs.includes(state.tab);
const refresh = {
  operations: refresher(() => state.tab === "line" ? loadOperations() : loadInbox(), { wanted: onTab("line", "inbox") }),
  occupancy: refresher(loadOccupancy, { wanted: onTab("occupancy"), every: OCCUPANCY_REFRESH_MS }),
  agents: refresher(loadAgents, { wanted: () => state.tab === "roster" || state.layer?.kind === "agent" }),
  dashboard: refresher(loadDashboard, { wanted: onTab("dashboard") }),
  site: refresher(refreshScopesThenSite, { wanted: onTab("site") }),
  doctor: refresher(refreshDoctor, { wanted: onTab("doctor") }),
  dependencies: refresher(loadDependencies, { wanted: onTab("dependencies") }),
  observation: refresher(loadObservation, { wanted: onTab("observation") }),
  quality: refresher(loadQuality, { wanted: onTab("quality") }),
  notifications: refresher(loadNotifications, { wanted: () => state.tab === "notifications" || state.layer?.kind === "message" }),
};

/// Catch up, once, on what a page in a background browser tab skipped.
function refreshOnScreen() {
  for (const view of Object.values(refresh)) view.soon();
}

/// The site's halls are built from `state.scopes`, which only the Roster view
/// otherwise keeps current, and from `/api/site`, which is the only thing that
/// knows how big each scope is and how much of it is working. Both, together,
/// in one wait: the figures outside a hall and the lights on it are the same
/// fact seen twice, and fetching them a moment apart is how they come to
/// disagree. The daemon caches the walk behind `/api/site`, so asking again on
/// every event costs a query rather than a tree walk.
///
/// `opening` also runs the first-load path (footprint fetch, camera fit).
async function refreshScopesThenSite(opening) {
  try {
    const [agents] = await Promise.all([api("/api/agents"), loadFootprint()]);
    state.scopes = agents.scopes;
  } catch { /* keep drawing with what we had */ }
  if (opening) showSite(); else refreshSite();
}
