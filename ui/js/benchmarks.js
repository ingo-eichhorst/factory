//! L5 Improvement, tab 1: the Benchmarks shell -- the segmented control that
//! switches between Datasets, Runs and Configurations -- plus Configurations
//! itself, a line per configuration and the rest over the page (#415). `datasets.js` and `bench-runs.js` are the
//! other two segments; this file never imports either of them; app.js is the
//! one place that knows all three, the same way it already knows every other
//! view (see its own header comment).
//!
//! `loadBenchmarks` fetches `/api/benchmarks` into `state.benchmarks` (or
//! `state.benchmarksError`, never both) on every show, the one-answer shape
//! `sandboxes.js` uses for L2's fetch. `renderBenchmarks` also owns the
//! segmented control's own chrome -- which pane is visible, which button is
//! lit -- since that only ever touches `state.benchSegment` and the DOM, no
//! import of the other two segments required.

import { tabsHtml } from "./ui-model.js";
import { $, api, esc, state } from "./core.js";
import { inScope, writeHash } from "./scopes.js";
import { benchmarksTail, readBenchmarksTail, visibleDatasets, visibleRuns } from "./bench-model.js";
import { pageHelp, setHtml, agentLink, scopeLink, layerLink, onMore, paged } from "./ui.js";
import { pageDetail } from "./detail.js";

const NOTE =
  "A score without its configuration is not a measurement — the same model scores differently under a " +
  "different harness, tool surface or retry budget. A configuration is the disclosure a score needs. Every " +
  "configuration on this page is still unpinned: harness version, tool surface, context policy and retry budget are " +
  "not recorded, so a bench run's results group by configuration hash and are never averaged across configurations.";

/// The seven-field tuple a result would have to carry to be comparable. The
/// labels are exactly the strings the daemon writes into a configuration's
/// `missing` array (`crates/factory-core/src/benchmark.rs`), so that array is
/// the single source of truth for which rows below read "not recorded" --
/// nothing here re-decides it.
const TUPLE_LABELS = ["harness", "harness version", "model", "tool surface", "context policy", "retry budget", "sandbox"];

/// The value a recorded field holds today. Three of the seven ever carry
/// one; the other four (harness version, tool surface, context policy, retry
/// budget) have no source at all yet, so they have nothing to show even when
/// `missing` somehow did not list them.
function fieldValue(config, label) {
  switch (label) {
    case "harness":
      return config.harness;
    case "model":
      return config.model_source === "args" ? config.model : null;
    case "sandbox":
      return config.sandbox;
    default:
      return null;
  }
}

function fieldRow(config, label) {
  const recorded = !(config.missing || []).includes(label);
  const value = fieldValue(config, label);
  let shown;
  if (recorded && value !== null && value !== undefined && value !== "") {
    shown = esc(value);
    if (label === "model") shown += ` <span class="tag">from args</span>`;
  } else {
    shown = `<span class="not-recorded">not recorded</span>`;
  }
  return `<div class="bench-field"><dt>${esc(label)}</dt><dd>${shown}</dd></div>`;
}

/// The checklist under the list: what the code lacks today before any of
/// these configurations could carry a score, drawn from the issue's "Later
/// increments" list (v2's dataset/gate machinery, v3's context hash). Fixed
/// here rather than in the payload -- it is a fact about the code, not about
/// any one configuration, so it stays on screen even when the fetch fails.
const NEEDS = [
  "A run per attempt — only one run may be open per task today, so a case × configuration × attempt needs a task of its own.",
  "A retry loop — a retry budget of N means N runs in a row, and nothing starts them yet.",
  "A pinned fixture base commit — a worktree branches from whatever the scope's HEAD happens to be.",
  "Worktree cleanup — worktrees are never removed, and attempts would pile up under .factory/worktrees/.",
  "A typed gate verdict — exit status is free text today, not a schema.",
  "A configuration snapshot at dispatch — a result has to record the whole tuple it ran with.",
  "A context hash — the guide is regenerated on every call and never hashed (v3, after the above).",
];

/// Narrows configurations to the rail's inclusive scope selection, and each
/// kept configuration's own agent list the same way -- without mutating the
/// cached answer (`state.benchmarks`), so widening the selection again still
/// finds every agent a configuration ever declared.
export function visibleConfigurations(configs, contains = inScope) {
  return (configs || [])
    .map((c) => ({ ...c, agents: (c.agents || []).filter((a) => contains(a.scope)) }))
    .filter((c) => c.agents.length > 0);
}

function agentRow(a) {
  return `<li>${scopeLink(a.scope)} / ${agentLink(a.scope, a.agent)} <span class="sub">${esc(a.lifetime)}${a.declared === false ? " · synthesized" : ""}</span></li>`;
}

/// What names one configuration in an address: the daemon groups them by
/// these four, and sends no id of its own.
export function configKey(config) {
  let hash = 2166136261;
  for (const ch of JSON.stringify([config.harness, config.model, config.flags, config.sandbox])) {
    hash = Math.imul(hash ^ ch.codePointAt(0), 16777619) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

const pinnedTag = (config) => (config.pinned
  ? `<span class="tag">pinned</span>`
  : `<span class="tag">unpinned — recorded, excluded</span>`);

const agentCount = (config) => `${(config.agents || []).length} agent${(config.agents || []).length === 1 ? "" : "s"}`;

/// One configuration, one line: harness, model, sandbox and who declares it.
export function configRow(config) {
  const model = config.model_source === "args" && config.model ? config.model : "harness default model";
  return `<li>${layerLink(["config", configKey(config)], config.harness, { cls: "bench-name" })}
    <span class="sub">${esc(model)} · sandbox ${esc(config.sandbox)} · ${agentCount(config)}</span>
    ${pinnedTag(config)}</li>`;
}

/// Everything about one configuration.
export function configBody(config) {
  const flags = (config.flags || []).length
    ? config.flags.map((f) => `<code>${esc(f)}</code>`).join(" ")
    : `<span class="sub">no flags recorded</span>`;
  return `<div class="bench-flags">${flags}</div>
    <p class="sub">Sandbox is declared, not enforced.</p>
    <h3 class="m-h">Every field, recorded or not</h3>
    <dl class="bench-fields">${TUPLE_LABELS.map((l) => fieldRow(config, l)).join("")}</dl>
    <h3 class="m-h">Declared by ${agentCount(config)}</h3>
    <ul class="bench-agents">${(config.agents || []).map(agentRow).join("")}</ul>`;
}

const configOverlay = pageDetail("config", "Configuration", async ([key], pane, view) => {
  if (!state.benchmarks && !state.benchmarksError) await loadBenchmarks();
  const config = visibleConfigurations(state.benchmarks?.configurations).find((c) => configKey(c) === key);
  if (!config) {
    view.head("Configuration", "");
    setHtml(pane, `<p class="empty">${esc(state.benchmarksError || "No configuration of this kind is declared here.")}</p>`);
    return;
  }
  view.head(esc(config.harness), pinnedTag(config));
  setHtml(pane, configBody(config));
});

// ------------------------------------------------------------------ segments

/// The tail this view writes, for `app.js`'s router -- which segment is
/// showing, and the selection within it.
export function benchTail() {
  // A chosen dataset or run is a layer of the address, not part of the view's.
  return benchmarksTail(state.benchSegment, null, null);
}

/// The inverse, applied from a hash on boot, reload or back/forward. Sets
/// state only; `app.js`'s `startBenchmarks` (the view's `onShow`) is what
/// actually fetches whatever the selection now names, the same order
/// `workflows.js`'s `readWorkflowTail` and `knowledge.js`'s
/// `readKnowledgeTail` already run in.
///
/// A hash change is the one path that never runs `selectDataset`/
/// `selectBenchRun` (those fire only from a click), so it is also the one
/// path that can leave `state.dataset`/`state.benchRun` holding a *previous*
/// selection's payload while a new id is already live in `state` -- back and
/// forward between `datasets/<name>` and `runs/<id>` in one tab hits this
/// every time. Drop the stale cached answer whenever the id actually
/// changes, the same guard `renderDatasetDetail`/`renderBenchRunDetail` also
/// check before trusting it.
export function readBenchTail(tail) {
  const { segment, dataset, run } = readBenchmarksTail(tail);
  state.benchSegment = segment;
  if (dataset !== state.benchDatasetName) {
    state.dataset = null;
    state.datasetError = null;
  }
  if (run !== state.benchRunId) {
    state.benchRun = null;
    state.benchRunError = null;
  }
  state.benchDatasetName = dataset;
  state.benchRunId = run;
}

/// The count beside the title is of whatever the segment lists, so it is
/// repainted by whichever of the three just drew (#403).
export function renderBenchCount() {
  const el = $("benchmarks-count");
  if (!el) return;
  const n = (list, one) => `${list.length} ${one}${list.length === 1 ? "" : "s"}`;
  const seg = state.benchSegment || "datasets";
  let text = "";
  if (seg === "datasets" && state.datasets) text = n(visibleDatasets(state.datasets.datasets), "dataset");
  if (seg === "runs" && state.benchRuns) text = n(visibleRuns(state.benchRuns.runs), "run");
  if (seg === "configurations" && state.benchmarks && !state.benchmarksError) {
    const configs = visibleConfigurations(state.benchmarks.configurations || []);
    text = `${n(configs, "configuration")} · ${configs.filter((c) => c.pinned).length} pinned`;
  }
  el.textContent = text;
}

/// Show only the one segment's pane, and light its button. Cheap and
/// idempotent -- called on every render, including ones that changed no
/// segment at all, since it never touches anything outside this module.
function renderSegmentChrome() {
  const seg = state.benchSegment || "datasets";
  const bar = $("bench-seg");
  if (bar) {
    setHtml(bar, tabsHtml([{ id: "datasets", label: "Datasets" }, { id: "runs", label: "Runs" }, { id: "configurations", label: "Configurations" }], seg, "Benchmarks"));
  }
  const panes = { datasets: "bench-pane-datasets", runs: "bench-pane-runs", configurations: "bench-pane-configurations" };
  for (const [key, id] of Object.entries(panes)) {
    const el = $(id);
    if (el) el.hidden = key !== seg;
  }
  const add = $("dataset-new");
  if (add) add.hidden = seg !== "datasets";
  const run = $("bench-new-run");
  if (run) run.hidden = seg !== "runs";
  renderBenchCount();
}

/// Switches the visible segment: updates state, repaints the chrome, and
/// writes the hash. It never fetches -- a segment's own data is loaded
/// eagerly by `startBenchmarks` on show and lazily by `app.js`'s
/// `selectBenchSegment` the first time a segment is switched to, since this
/// file must not import `datasets.js`/`bench-runs.js` to do that itself (see
/// this file's header comment).
export function setBenchSegment(seg) {
  if (!["datasets", "runs", "configurations"].includes(seg) || seg === state.benchSegment) return false;
  state.benchSegment = seg;
  renderSegmentChrome();
  writeHash();
  return true;
}

export function wireBenchmarkSegments(onSwitch) {
  const bar = $("bench-seg");
  if (!bar) return;
  bar.onclick = (e) => {
    const button = e.target.closest("[data-tab]");
    if (!button) return;
    const changed = setBenchSegment(button.dataset.tab);
    if (changed && onSwitch) onSwitch(button.dataset.tab);
  };
}

export function renderBenchmarks() {
  renderSegmentChrome();

  if (state.benchSegment === "configurations") pageHelp("benchmarks", `<p>${esc(NOTE)}</p>`);

  const failed = $("benchmarks-error");
  if (failed) {
    failed.textContent = state.benchmarksError || "";
    failed.hidden = !state.benchmarksError;
  }

  const needs = $("benchmarks-needs");
  if (needs) needs.innerHTML = NEEDS.map((n) => `<li>${esc(n)}</li>`).join("");

  const all = state.benchmarksError ? [] : (state.benchmarks && state.benchmarks.configurations) || [];
  const configs = state.benchmarksError ? [] : visibleConfigurations(all);

  renderBenchCount();

  const cards = $("benchmarks-cards");
  if (cards) {
    const page = paged("configurations", configs);
    cards.innerHTML = configs.length ? `<ul class="bench-configs">${page.rows.map(configRow).join("")}</ul>${page.more}` : "";
    onMore(cards, renderBenchmarks);
  }

  const empty = $("noBenchmarks");
  if (empty) empty.hidden = configs.length !== 0 || !!state.benchmarksError;
}

/// Sets `state.benchmarks` (or `state.benchmarksError`, never both). Called
/// on every show and from the Refresh button -- no polling, the same as L2:
/// the configuration list only changes when someone edits `config.yaml`.
export async function loadBenchmarks() {
  const btn = $("benchmarks-refresh");
  if (btn) btn.disabled = true;
  try {
    state.benchmarks = await api("/api/benchmarks");
    state.benchmarksError = null;
  } catch (error) {
    state.benchmarks = null;
    state.benchmarksError = error.message;
  } finally {
    if (btn) btn.disabled = false;
  }
  renderBenchmarks();
}
