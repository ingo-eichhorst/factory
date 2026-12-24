//! L5 Improvement, Benchmarks tab, Datasets segment: build a dataset by
//! hand, from recorded tasks, or by bulk import, and start a bench run
//! against it. A dataset is for one scope: the list has those of the selected
//! scope and of the scopes below it (`visibleDatasets`), and everything done
//! from a dataset -- a new case, tasks to add, agents to run -- stays in it.
//!
//! `gate` and `reset` run as the owner inside the attempt's own worktree --
//! the same trust the `shell` agent already carries -- and this view says so
//! plainly, in `datasets-note`, which is set from a constant rather than the
//! fetch so it survives a failed one.
//!
//! This file freely imports `modal.js` (for `scrim`) and `tasks.js` (to open
//! a case's origin task) -- both touch `document`, directly or through
//! `document.addEventListener`, so nothing here is imported by a Node test.
//! Every pure function a test needs instead lives in `bench-model.js`, which
//! this file also imports.

import { pageDetail } from "./detail.js";
import { $, api, esc, state } from "./core.js";
import { writeHash } from "./scopes.js";
import { scrim, closeModal, dropModal } from "./modal.js";
import { openTask } from "./tasks.js";
import { renderBenchCount, setBenchSegment } from "./benchmarks.js";
import { loadBenchRuns, openBenchRun } from "./bench-runs.js";
import {
  agentChoices,
  filterTasksForPicker,
  importFormat,
  isGitRevish,
  isSlug,
  planText,
  splitImportErrors,
  ungated,
  visibleDatasets,
} from "./bench-model.js";
import { confirmDialog, menu, onMenu, pageHelp, toast, layerLink, scopeLink } from "./ui.js";

const NOTE_TEXT =
  "A dataset is for one scope: all its cases are that scope's work, and only that scope's agents run them. The list " +
  "has the datasets of the selected scope and the scopes below it. gate and reset run as shell commands, as the " +
  "owner, inside each attempt's own git worktree — the same trust the shell agent already carries.";

// ------------------------------------------------------------------ loading

/// Sets `state.datasets` (or `state.datasetsError`, never both), settles the
/// selection against the fresh list -- a deep link or a stale selection
/// naming a dataset that is gone is corrected rather than shown as an empty
/// detail panel -- and loads the selected dataset's own detail, if any.
export async function loadDatasets() {
  try {
    state.datasets = await api("/api/datasets");
    state.datasetsError = null;
  } catch (error) {
    state.datasets = null;
    state.datasetsError = error.message;
  }
  const list = state.datasetsError ? [] : (state.datasets && state.datasets.datasets) || [];
  // An open overlay says for itself that a name is unknown.
  if (state.layer?.kind !== "dataset" && state.benchDatasetName && !list.some((d) => d.name === state.benchDatasetName)) {
    state.benchDatasetName = null;
    state.dataset = null;
    state.datasetError = null;
    writeHash(true);
  }
  renderDatasetsSegment();
  if (state.benchDatasetName) await loadDataset(state.benchDatasetName);
}

export async function loadDataset(name) {
  try {
    state.dataset = await api(`/api/datasets/${encodeURIComponent(name)}`);
    state.datasetError = null;
  } catch (error) {
    state.dataset = null;
    state.datasetError = error.message;
  }
  renderDatasetsSegment();
}

/// A dataset over the page: its cases and what can be done with them.
const datasetOverlay = pageDetail("dataset", "Dataset", async ([name], pane, view) => {
  if (pane.dataset.key === name) return;
  pane.dataset.key = name;
  if (state.benchDatasetName !== name || state.dataset?.dataset.name !== name) {
    state.benchDatasetName = name;
    state.dataset = null;
    state.datasetError = null;
  }
  view.head(esc(name), "");
  pane.innerHTML = "";
  pane.append($("tpl-dataset").content.cloneNode(true));
  wireDatasetPane();
  renderDatasetsSegment();
  await loadDataset(name);
});

export function openDataset(name) { datasetOverlay.show(name); }

/// Closing a form that was opened from a dataset goes back to it.
function backTo(name) {
  closeModal();
  openDataset(name);
}

// ------------------------------------------------------------------ render

function datasetRow(d) {
  const on = d.name === state.benchDatasetName ? ` aria-current="true"` : "";
  return `<tr class="row" data-name="${esc(d.name)}"${on}>
    <td>${layerLink(["dataset", d.name], d.name, { cls: "bench-name" })}${d.description ? `<div class="sub bench-desc">${esc(d.description)}</div>` : ""}</td>
    <td>${d.scope ? scopeLink(d.scope) : "—"}</td>
    <td>${esc(d.cases)}</td>
    <td>${esc(d.gated)} of ${esc(d.cases)}${ungated(d) ? ` <span class="sub">· ${esc(ungated(d))} unverified</span>` : ""}</td>
    <td>${esc(d.revision)}</td>
  </tr>`;
}

function findingsBlock(findings) {
  if (!findings || !findings.length) return "";
  return `<div class="bench-findings">
    <h4>Findings</h4>
    <ul>${findings.map((f) => `<li>${f.case ? `<code>${esc(f.case)}</code> — ` : ""}${esc(f.detail)}</li>`).join("")}</ul>
  </div>`;
}

function caseRow(c) {
  const origin = c.origin
    ? `<button type="button" class="linklike" data-open-task="${esc(c.origin.task)}">${esc(c.origin.task.slice(0, 8))}</button>
       <span class="sub">${esc(c.origin.outcome)}</span>`
    : `<span class="sub">—</span>`;
  return `<tr>
    <td><div class="title">${esc(c.title)}</div><code class="sub">${esc(c.id)}</code></td>
    <td>${esc(c.base || "scope HEAD")}</td>
    <td>${c.gate ? `<span title="${esc(c.gate)}">✓</span>` : `<span class="sub">unverified</span>`}</td>
    <td>${c.reset ? `<span title="${esc(c.reset)}">✓</span>` : `<span class="sub">—</span>`}</td>
    <td>${origin}</td>
    <td class="bench-actions">${menu([{ label: "Delete case…", action: "delete-case", data: { id: c.id }, danger: true }], { label: `Actions for ${c.id}` })}</td>
  </tr>`;
}

function renderDatasetDetail() {
  const el = $("dataset-detail");
  if (!el) return;
  if (!state.benchDatasetName) {
    el.hidden = true;
    return;
  }
  el.hidden = false;

  // Guard against a stale answer even if one somehow survives the clear in
  // `readBenchTail` (an overlapping `loadDataset` from before the selection
  // changed, say) -- a cached dataset is only ever trusted for the name it
  // actually names.
  const data = state.datasetError || !state.dataset || state.dataset.dataset.name !== state.benchDatasetName
    ? null
    : state.dataset;
  if (!data) {
    $("dataset-detail-revision").textContent = state.datasetError || "loading…";
    $("dataset-description").textContent = "";
    $("dataset-description").hidden = true;
    $("dataset-findings").innerHTML = "";
    $("dataset-cases").innerHTML = "";
    $("no-cases").hidden = true;
    return;
  }
  const { dataset, findings } = data;
  $("dataset-detail-revision").innerHTML = `${dataset.scope ? `for ${scopeLink(dataset.scope)} · ` : ""}revision ${esc(dataset.revision)}`;
  // `.env-note` always carries a border and a background -- an empty one is
  // still a visible, empty box, so hide it outright rather than leaving it
  // showing nothing between the header and the case table.
  $("dataset-description").textContent = dataset.description || "";
  $("dataset-description").hidden = !dataset.description;
  $("dataset-findings").innerHTML = findingsBlock(findings);

  $("dataset-cases").innerHTML = dataset.cases.map(caseRow).join("");
  $("no-cases").hidden = dataset.cases.length !== 0;
  for (const b of $("dataset-cases").querySelectorAll("[data-open-task]")) {
    b.onclick = () => openTask(b.dataset.openTask);
  }
}

export function renderDatasetsSegment() {
  if (state.benchSegment === "datasets") pageHelp("benchmarks", `<p>${esc(NOTE_TEXT)}</p>`);
  const failed = $("datasets-error");
  if (failed) {
    failed.textContent = state.datasetsError || "";
    failed.hidden = !state.datasetsError;
  }

  const list = visibleDatasets(state.datasetsError ? [] : (state.datasets && state.datasets.datasets) || []);
  const rows = $("dataset-rows");
  if (rows) {
    rows.innerHTML = list.map(datasetRow).join("");
    for (const tr of rows.querySelectorAll("tr[data-name]")) {
      tr.onclick = (e) => { if (!e.target.closest("a")) openDataset(tr.dataset.name); };
    }
  }
  renderBenchCount();
  const empty = $("no-datasets");
  if (empty) {
    empty.hidden = list.length !== 0 || !!state.datasetsError;
    empty.textContent = `No datasets${state.scope === null ? "" : ` for ${state.scope}`} yet.`;
  }

  renderDatasetDetail();
}

// -------------------------------------------------------------------- forms

/// The selected scope stands in for a choice not made yet; with all scopes in
/// view there is nothing to guess from, so one has to be picked.
function scopeOptions() {
  if (!(state.scopes || []).length) return `<option value="">(no scopes configured)</option>`;
  const none = state.scope === null ? `<option value="">Choose a scope…</option>` : "";
  return none + state.scopes.map((s) =>
    `<option value="${esc(s.name)}"${s.name === state.scope ? " selected" : ""}>${esc(s.name)}</option>`).join("");
}

/// The scope of the open dataset, or null for a file that does not say.
const ownScope = (name) => (state.dataset?.dataset.name === name && state.dataset.dataset.scope) || null;

function openNewDatasetForm() {
  dropModal();
  scrim(`
    <header><div><h2>New dataset</h2></div><button class="x" id="ds-close">&times;</button></header>
    <div class="body">
      <label for="ds-name">Name</label>
      <input id="ds-name" placeholder="registration">
      <label for="ds-scope">Scope <span class="sub" style="text-transform:none">every case in it is this scope's work</span></label>
      <select id="ds-scope">${scopeOptions()}</select>
      <label for="ds-description">Description <span class="sub" style="text-transform:none">optional</span></label>
      <textarea id="ds-description" rows="3"></textarea>
      <div class="err" id="ds-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="ds-create">Create</button>
      </div>
    </div>`);
  $("ds-close").onclick = closeModal;
  $("ds-create").onclick = async () => {
    $("ds-err").textContent = "";
    const name = $("ds-name").value.trim();
    if (!isSlug(name)) {
      $("ds-err").textContent = `name ${JSON.stringify(name)} must match [a-z0-9][a-z0-9-]*`;
      return;
    }
    const scope = $("ds-scope").value;
    if (!scope) {
      $("ds-err").textContent = "choose the scope this dataset is for";
      return;
    }
    try {
      await api("/api/datasets", {
        method: "POST",
        body: JSON.stringify({ name, scope, description: $("ds-description").value.trim() || null }),
      });
      closeModal();
      await loadDatasets();
      openDataset(name);
    } catch (e) {
      $("ds-err").textContent = e.message;
    }
  };
  $("ds-name").focus();
}

function openAddCaseForm(datasetName) {
  const own = ownScope(datasetName);
  dropModal();
  scrim(`
    <header><div><h2>Add case</h2><code class="id">${esc(datasetName)}</code>${own ? ` <span class="sub">for ${esc(own)}</span>` : ""}</div>
      <button class="x" id="ac-close">&times;</button></header>
    <div class="body">
      <div class="grid2">
        <div><label for="ac-id">Case id</label><input id="ac-id" placeholder="add-scope"></div>
        <div><label for="ac-title">Title</label><input id="ac-title" placeholder="Register a new scope"></div>
      </div>
      ${own ? "" : `<label for="ac-scope">Scope</label><select id="ac-scope">${scopeOptions()}</select>`}
      <label for="ac-instructions">Instructions</label>
      <textarea id="ac-instructions" rows="6"></textarea>
      <div class="grid2">
        <div><label for="ac-base">Base commit <span class="sub" style="text-transform:none">optional — absent means scope HEAD</span></label>
          <input id="ac-base"></div>
        <div><label for="ac-timeout">Timeout (seconds) <span class="sub" style="text-transform:none">optional</span></label>
          <input id="ac-timeout" type="number" min="1"></div>
      </div>
      <label for="ac-reset">Reset command <span class="sub" style="text-transform:none">optional — runs in the attempt worktree before the agent starts</span></label>
      <input id="ac-reset" placeholder="./scripts/reset.sh">
      <label for="ac-gate">Gate command <span class="sub" style="text-transform:none">optional — its exit status is the verdict; absent runs unverified</span></label>
      <input id="ac-gate" placeholder="./scripts/check.sh">
      <div class="err" id="ac-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="ac-add">Add case</button>
      </div>
    </div>`);
  $("ac-close").onclick = () => backTo(datasetName);
  $("ac-add").onclick = async () => {
    $("ac-err").textContent = "";
    const id = $("ac-id").value.trim();
    if (!isSlug(id)) {
      $("ac-err").textContent = `id ${JSON.stringify(id)} must match [a-z0-9][a-z0-9-]*`;
      return;
    }
    const base = $("ac-base").value.trim() || null;
    if (base && !isGitRevish(base)) {
      $("ac-err").textContent =
        `base ${JSON.stringify(base)} is not a safe git revision (letters, digits, . _ / -, no leading -, no ..)`;
      return;
    }
    const c = {
      id,
      title: $("ac-title").value.trim(),
      scope: own || $("ac-scope").value,
      instructions: $("ac-instructions").value,
      base,
      reset: $("ac-reset").value.trim() || null,
      gate: $("ac-gate").value.trim() || null,
      timeout_seconds: $("ac-timeout").value.trim() ? parseInt($("ac-timeout").value, 10) : null,
    };
    try {
      await api(`/api/datasets/${encodeURIComponent(datasetName)}/cases`, {
        method: "POST",
        body: JSON.stringify({ cases: [c] }),
      });
      backTo(datasetName);
      await loadDatasets();
    } catch (e) {
      $("ac-err").textContent = e.message;
    }
  };
  $("ac-id").focus();
}

// No `failed`: a task whose run failed is `blocked` on it since #122.
const TASK_STATUSES = ["pending", "dispatching", "running", "blocked", "verifying", "done", "cancelled"];

function openFromTasksPicker(datasetName) {
  const own = ownScope(datasetName);
  dropModal();
  const scopeNames = own ? [own] : state.scopeNames || [];
  scrim(`
    <header><div><h2>From tasks</h2><code class="id">${esc(datasetName)}</code></div>
      <button class="x" id="ft-close">&times;</button></header>
    <div class="body">
      <div class="grid2">
        <div><label for="ft-scope">Scope</label>
          <select id="ft-scope"${own ? " disabled" : ""}>${own ? "" : `<option value="">(any)</option>`}${scopeNames.map((s) => `<option value="${esc(s)}">${esc(s)}</option>`).join("")}</select></div>
        <div><label for="ft-status">Status</label>
          <select id="ft-status"><option value="">(any)</option>${TASK_STATUSES.map((s) => `<option value="${s}">${s}</option>`).join("")}</select></div>
      </div>
      <label>Tasks <span class="sub" style="text-transform:none">recorded runs carry no configuration and no gate — a generated case starts unverified</span></label>
      <div id="ft-list" class="picker-list"></div>
      <div class="err" id="ft-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="ft-add">Add selected</button>
      </div>
    </div>`);
  $("ft-close").onclick = () => backTo(datasetName);

  function renderList() {
    const rows = filterTasksForPicker(
      [...state.tasks.values()],
      $("ft-scope").value || null,
      $("ft-status").value || null,
    ).sort((a, b) => b.created_at.localeCompare(a.created_at));
    $("ft-list").innerHTML = rows.length
      ? rows
          .map(
            (t) => `<label class="checkrow">
              <input type="checkbox" value="${esc(t.id)}">
              <span>${esc(t.title)} <span class="sub">${own ? "" : `${esc(t.scope)} · `}${esc(t.status)}</span></span>
            </label>`,
          )
          .join("")
      : `<div class="sub">No tasks match.</div>`;
  }
  $("ft-scope").onchange = renderList;
  $("ft-status").onchange = renderList;
  renderList();

  $("ft-add").onclick = async () => {
    $("ft-err").textContent = "";
    const ids = [...$("ft-list").querySelectorAll("input:checked")].map((i) => i.value);
    if (!ids.length) {
      $("ft-err").textContent = "select at least one task";
      return;
    }
    try {
      await api(`/api/datasets/${encodeURIComponent(datasetName)}/from-tasks`, {
        method: "POST",
        body: JSON.stringify({ task_ids: ids }),
      });
      backTo(datasetName);
      await loadDatasets();
    } catch (e) {
      $("ft-err").textContent = e.message;
    }
  };
}

function openImportForm(datasetName) {
  dropModal();
  scrim(`
    <header><div><h2>Import</h2><code class="id">${esc(datasetName)}</code></div>
      <button class="x" id="im-close">&times;</button></header>
    <div class="body">
      <label for="im-file">File <span class="sub" style="text-transform:none">.jsonl, .json, .yaml, .yml or .csv</span></label>
      <input id="im-file" type="file" accept=".jsonl,.json,.yaml,.yml,.csv">
      <div class="checkrow"><input type="checkbox" id="im-replace"><span>Replace every existing case, instead of appending</span></div>
      <div class="err" id="im-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="im-run">Import</button>
      </div>
    </div>`);
  $("im-close").onclick = () => backTo(datasetName);
  $("im-run").onclick = async () => {
    $("im-err").innerHTML = "";
    const file = $("im-file").files[0];
    if (!file) {
      $("im-err").textContent = "choose a file";
      return;
    }
    const format = importFormat(file.name);
    if (!format) {
      $("im-err").textContent = `unrecognised extension on "${file.name}" — use .jsonl, .json, .yaml, .yml or .csv`;
      return;
    }
    try {
      const content = await file.text();
      await api(`/api/datasets/${encodeURIComponent(datasetName)}/import`, {
        method: "POST",
        body: JSON.stringify({ format, content, replace: $("im-replace").checked }),
      });
      backTo(datasetName);
      await loadDatasets();
    } catch (e) {
      // All-or-nothing: the daemon joins every problem into one message,
      // one line/row and field apiece -- split it back into rows rather
      // than showing the whole join as a single run-on sentence.
      $("im-err").innerHTML = splitImportErrors(e.message)
        .map((row) => `<div>${esc(row)}</div>`)
        .join("");
    }
  };
}

function openRunModal(datasetName, cases) {
  const own = ownScope(datasetName);
  dropModal();
  const configurations = (state.benchmarks && state.benchmarks.configurations) || [];
  const { declared, adapters } = agentChoices(configurations, state.scopes, own, state.adapters);
  const agentRow = (a) => `<label class="checkrow"><input type="checkbox" value="${esc(a)}"><span>${esc(a)}</span></label>`;
  scrim(`
    <header><div><h2>Run…</h2><code class="id">${esc(datasetName)}</code></div>
      <button class="x" id="rm-close">&times;</button></header>
    <div class="body">
      <label>Agents${own ? ` <span class="sub" style="text-transform:none">of ${esc(own)}</span>` : ""}</label>
      <div id="rm-agents" class="picker-list">
        ${declared.length ? declared.map(agentRow).join("") : `<div class="sub">No agents declared${own ? ` in ${esc(own)}` : ""} yet.</div>`}
        ${adapters.length ? `<div class="sub bench-adapters">Any adapter, with its own defaults</div>${adapters.map(agentRow).join("")}` : ""}
      </div>
      <div class="grid2">
        <div><label for="rm-attempts">Judged attempts per case</label><input id="rm-attempts" type="number" min="1" max="10" value="1"></div>
        <div><label for="rm-concurrency">Concurrency</label><input id="rm-concurrency" type="number" min="1" value="1"></div>
      </div>
      <label>Cases <span class="sub" style="text-transform:none">none checked = every case</span></label>
      <div id="rm-cases" class="picker-list">
        ${cases.length ? cases.map((c) => `<label class="checkrow"><input type="checkbox" value="${esc(c.id)}"><span>${esc(c.id)} — ${esc(c.title)}</span></label>`).join("") : `<div class="sub">No cases yet.</div>`}
      </div>
      <label for="rm-note">Note <span class="sub" style="text-transform:none">optional, kept with this start</span></label>
      <input id="rm-note" type="text">
      <div class="bench-plan" id="rm-plan" aria-live="polite"></div>
      <div class="err" id="rm-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="rm-start" disabled>Start</button>
      </div>
    </div>`);
  $("rm-close").onclick = () => backTo(datasetName);
  const chosen = () => {
    const picked = (id) => [...$(id).querySelectorAll("input:checked")].map((i) => i.value);
    const cases = picked("rm-cases");
    return {
      dataset: datasetName,
      agents: picked("rm-agents"),
      attempts: Math.min(10, Math.max(1, parseInt($("rm-attempts").value, 10) || 1)),
      cases: cases.length ? cases : null,
    };
  };
  // What a start would do, asked again whenever the choice changes; only the
  // newest answer counts.
  let asked = 0;
  const showPlan = async () => {
    const mine = ++asked;
    const start = $("rm-start");
    start.disabled = true;
    const body = chosen();
    if (!body.agents.length) {
      $("rm-plan").textContent = "Choose at least one agent to see what would start.";
      return;
    }
    let plan;
    try {
      ({ plan } = await api("/api/bench/plan", { method: "POST", body: JSON.stringify(body) }));
    } catch (e) {
      plan = { error: e.message };
    }
    if (mine !== asked || !$("rm-plan")) return;
    if (plan.error) {
      $("rm-plan").textContent = plan.error;
      return;
    }
    const { headline, agents: lines, refusal } = planText(plan);
    $("rm-plan").innerHTML = `<div>${esc(headline)}</div>
      ${lines.length ? `<ul>${lines.map((l) => `<li><b>${esc(l.agent)}</b> ${esc(l.text)}</li>`).join("")}</ul>` : ""}
      ${refusal ? `<div class="bad">${esc(refusal)}</div>` : ""}`;
    start.disabled = !!refusal;
    start.textContent = plan.starts ? `Start ${plan.starts} attempt${plan.starts === 1 ? "" : "s"}` : "Start";
  };
  for (const id of ["rm-agents", "rm-cases", "rm-attempts"]) $(id).addEventListener("change", showPlan);
  showPlan();
  $("rm-start").onclick = async () => {
    $("rm-err").textContent = "";
    const concurrency = Math.max(1, parseInt($("rm-concurrency").value, 10) || 1);
    try {
      const { run } = await api("/api/bench/runs", {
        method: "POST",
        body: JSON.stringify({ ...chosen(), concurrency, note: $("rm-note").value.trim() || null }),
      });
      closeModal();
      setBenchSegment("runs");
      await loadBenchRuns();
      openBenchRun(run.id);
    } catch (e) {
      $("rm-err").textContent = e.message;
    }
  };
}

// ------------------------------------------------------------------ delete

async function deleteCase(name, id) {
  const sure = await confirmDialog({ title: `Delete case "${id}" from "${name}"?`, action: "Delete case", danger: true });
  if (!sure) return;
  try {
    await api(`/api/datasets/${encodeURIComponent(name)}/cases/${encodeURIComponent(id)}`, { method: "DELETE" });
    await loadDatasets();
  } catch (e) {
    toast(e.message, "bad");
  }
}

async function deleteDataset(name) {
  if (!name) return;
  const sure = await confirmDialog({
    title: `Delete dataset "${name}"?`, body: "This cannot be undone.", action: "Delete dataset", danger: true,
  });
  if (!sure) return;
  try {
    await api(`/api/datasets/${encodeURIComponent(name)}`, { method: "DELETE" });
    state.benchDatasetName = null;
    state.dataset = null;
    state.datasetError = null;
    closeModal();
    await loadDatasets();
  } catch (e) {
    toast(e.message, "bad");
  }
}

/// "New run…" on the Runs segment. A run is always of a dataset, so it opens
/// the run dialog for the chosen (or only) one, and otherwise goes to pick one.
async function newRun() {
  const list = visibleDatasets(state.datasets?.datasets);
  const chosen = list.find((d) => d.name === state.benchDatasetName);
  const name = (chosen || (list.length === 1 ? list[0] : null))?.name;
  if (name) {
    state.benchDatasetName = name;
    await loadDataset(name);
    if (state.dataset) return openRunModal(name, state.dataset.dataset.cases);
  }
  setBenchSegment("datasets");
  await loadDatasets();
  toast("Choose a dataset, then Run…");
}

// -------------------------------------------------------------------- wire

export function wireDatasets() {
  $("dataset-new").onclick = () => openNewDatasetForm();
  $("bench-new-run").onclick = () => newRun();
}

function wireDatasetPane() {
  $("dataset-add-case").onclick = () => {
    if (state.benchDatasetName) openAddCaseForm(state.benchDatasetName);
  };
  $("dataset-menu").innerHTML = menu([
    { label: "Add from tasks…", action: "from-tasks" },
    { label: "Import…", action: "import" },
    { label: "Delete dataset…", action: "delete-dataset", danger: true },
  ], { label: "Dataset actions" });
  onMenu($("dataset-detail"), (action, data) => {
    const name = state.benchDatasetName;
    if (!name) return;
    if (action === "delete-case") deleteCase(name, data.id);
    else if (action === "delete-dataset") deleteDataset(name);
    else if (action === "from-tasks") openFromTasksPicker(name);
    else if (action === "import") openImportForm(name);
  });
  $("dataset-run").onclick = () => {
    if (!state.benchDatasetName || !state.dataset) return;
    openRunModal(state.benchDatasetName, state.dataset.dataset.cases);
  };
}
