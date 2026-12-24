//! L5 Improvement, Benchmarks tab, Runs segment: one bench run per dataset
//! version, with every agent that was ever added to it -- a results table per
//! configuration, what is going right now, an attempts matrix of case ×
//! configuration, a small scatter of resolve rate against mean wall-clock,
//! and, folded away, the attempts that are not in the results. Live-updates on
//! the `bench_run_updated` socket event, the same way `workflows.js` follows
//! `workflow_run_updated`.
//!
//! A dataset is for one scope, and so is its run: the list has the runs of the
//! selected scope and of those below it (`visibleRuns`). A run itself is always
//! shown whole, with the daemon's own aggregation (`BenchRun::results`).
//!
//! Like `datasets.js`, this file freely imports `modal.js`/`tasks.js` and so
//! is never imported by a Node test; the pure shaping it renders from lives
//! in `bench-model.js`.

import { pageDetail } from "./detail.js";
import { $, api, esc, state, statusBadge } from "./core.js";
import { writeHash } from "./scopes.js";
import { openTask } from "./tasks.js";
import {
  attemptCounts,
  attemptState,
  attemptsByCell,
  counted,
  goingLines,
  isNamed,
  leftOut,
  matrixColumns,
  placeNumbers,
  progress,
  rateText,
  runAgents,
  runScopes,
  scatterPoints,
  timeTicks,
  visibleRuns,
} from "./bench-model.js";
import { confirmDialog, layerLink, menu, onMenu, onMore, pageHelp, paged, scopeLink, timeText, toast } from "./ui.js";
import { exactSpan, tickSpan } from "./ui-model.js";
import { renderBenchCount } from "./benchmarks.js";

const FIXED_NOTE =
  "A dataset has one run per version. An agent started later joins it, from the same cases and the same commits; " +
  "only a new version of the dataset starts empty. A score without its configuration is not a measurement. The " +
  "pass rate counts gated attempts only. An unverified attempt is the agent's own word: shown, never averaged in. " +
  "Cost and tokens are not recorded yet, and no configuration is pinned.";

const SCOPE_NOTE =
  "A dataset is for one scope, and so are its runs. The list has the runs of the selected scope and the scopes " +
  "below it.";

// ------------------------------------------------------------------ loading

/// Sets `state.benchRuns` (or `state.benchRunsError`, never both), settles
/// the selection against the fresh list, and loads the selected run's own
/// detail, if any -- the same "settle then correct" shape `loadDatasets`
/// uses in `datasets.js`.
export async function loadBenchRuns() {
  try {
    state.benchRuns = await api("/api/bench/runs");
    state.benchRunsError = null;
  } catch (error) {
    state.benchRuns = null;
    state.benchRunsError = error.message;
  }
  const list = state.benchRunsError ? [] : (state.benchRuns && state.benchRuns.runs) || [];
  if (state.layer?.kind !== "bench" && state.benchRunId && !list.some((r) => isNamed(r, state.benchRunId))) {
    state.benchRunId = null;
    state.benchRun = null;
    state.benchRunError = null;
    writeHash(true);
  }
  renderBenchRunsSegment();
  if (state.benchRunId) await loadBenchRunDetail(state.benchRunId);
}

/// A sequence number rather than a boolean busy flag: a live
/// `bench_run_updated` event can fire faster than one fetch settles, and the
/// point is to keep only the freshest answer, not to serialize every call.
let detailSeq = 0;

export async function loadBenchRunDetail(id) {
  const seq = ++detailSeq;
  try {
    const data = await api(`/api/bench/runs/${encodeURIComponent(id)}`);
    if (seq !== detailSeq) return;
    state.benchRun = data;
    state.benchRunError = null;
  } catch (error) {
    if (seq !== detailSeq) return;
    state.benchRun = null;
    state.benchRunError = error.message;
  }
  renderBenchRunsSegment();
}

/// A run over the page: results, attempts and the scatter.
const runOverlay = pageDetail("bench", "Benchmark run", async ([id], pane, view) => {
  if (pane.dataset.key === id) return;
  pane.dataset.key = id;
  if (state.benchRunId !== id || !isNamed(state.benchRun?.run, id)) {
    state.benchRunId = id;
    state.benchRun = null;
    state.benchRunError = null;
  }
  view.head(esc(id.slice(0, 8)), "");
  pane.innerHTML = "";
  pane.append($("tpl-bench-run").content.cloneNode(true));
  wireRunPane();
  renderBenchRunsSegment();
  await loadBenchRunDetail(id);
});

export function openBenchRun(id) { runOverlay.show(id); }

// ------------------------------------------------------------------ render

/// The first two agents and how many more: one run, one line (#415).
export function agentsShort(agents = []) {
  return agents.length > 2 ? `${agents.slice(0, 2).join(", ")} +${agents.length - 2}` : agents.join(", ");
}

function benchRunRow(r) {
  const { settled, total } = progress(r.attempts);
  const on = isNamed(r, state.benchRunId) ? ` aria-current="true"` : "";
  const agents = runAgents(r);
  const added = (r.additions || []).map((a) => a.started_at).sort().at(-1) || r.started_at;
  return `<tr class="row" data-id="${esc(r.id)}"${on}>
    <td>${layerLink(["bench", r.id], `${r.dataset}@${r.dataset_revision}`, { cls: "bench-name" })}</td>
    <td>${runScopes(r).map((s) => scopeLink(s)).join(", ")}</td>
    <td class="sub" title="${esc(agents.join(", "))}">${esc(agentsShort(agents))}</td>
    <td class="sub">${timeText(added, { relative: true })}</td>
    <td>${statusBadge(r.status)}</td>
    <td class="sub">${settled}/${total} settled</td>
  </tr>`;
}

function resultRow(r, i) {
  const rate = r.resolve_rate == null ? `<span class="sub">${rateText(r)}</span>` : rateText(r);
  const wall = r.mean_wall_clock_seconds == null ? `<span class="sub">—</span>` : exactSpan(r.mean_wall_clock_seconds);
  return `<tr data-point="${i + 1}">
    <td class="bench-n">${i + 1}</td>
    <td><div class="title">${esc((r.agents || []).join(", "))}</div><div class="sub">${esc(r.label)}</div></td>
    <td class="bench-rate">${rate}</td>
    <td>${esc(r.attempts)}<div class="sub">${esc(attemptCounts(r))}</div></td>
    <td class="bench-span">${wall}</td>
    <td class="sub">${r.added_at ? timeText(r.added_at, { relative: true }) : "—"}</td>
    <td class="sub bench-result-note">${esc(r.note || "")}</td>
  </tr>`;
}

function goingRow(line) {
  return `<li><b>${esc(line.agent)}</b>
    <span class="sub">${line.settled}/${line.total} settled · ${esc(line.concurrency)} at once · added ${timeText(line.started_at, { relative: true })}${line.note ? ` · ${esc(line.note)}` : ""}</span>
    <span class="sp"></span>
    <button type="button" class="btn" data-cancel-agent="${esc(line.agent)}">Cancel ${esc(line.agent)}</button></li>`;
}

function leftOutRow({ attempt, why }) {
  return `<tr>
    <td>${esc(attempt.case_id)}</td><td>${esc(attempt.agent)}</td><td>#${esc(attempt.attempt)}</td>
    <td>${chip(attempt)}</td><td class="sub">${esc(why)}</td>
    <td class="sub">${attempt.base ? `<code>${esc(attempt.base.slice(0, 7))}</code>` : "—"}</td>
  </tr>`;
}

/// A verdict chip: a plain `<span>` for an attempt with no task yet
/// (`pending`, or `skipped` before ever dispatching -- an unresolved base or
/// a missing agent), a clickable `<button>` -- the app's own task deep link,
/// `openTask` -- for every other state, since every attempt past `pending`
/// has a task behind it. `attemptState` needs the task itself to tell
/// `running` and `judging` apart, read from `state.tasks` -- the same map
/// the WebSocket snapshot already keeps current for every task, bench
/// attempts included.
function chip(attempt) {
  const task = attempt.task_id ? state.tasks.get(attempt.task_id) : undefined;
  const v = attemptState(attempt, task);
  const blocked = attempt.reported === "blocked" ? " — judged on a blocked report" : "";
  const why = blocked + (attempt.reason ? ` — ${attempt.reason}` : "");
  if (!attempt.task_id) {
    return `<span class="badge v-${esc(v)}" title="attempt ${esc(attempt.attempt)}${esc(why)}">${esc(v)}</span>`;
  }
  return `<button type="button" class="badge v-${esc(v)}" data-open-task="${esc(attempt.task_id)}"
    title="attempt ${esc(attempt.attempt)} — open its task${esc(why)}">${esc(v)}</button>`;
}

const CHART = { h: 270, left: 44, right: 24, top: 30, bottom: 34 };

/// Pass rate against mean time. A point carries the number its configuration
/// has in the results table, and the key below says which agent and model that
/// is, with both values.
function renderScatter(results) {
  const svg = $("bench-scatter");
  const caption = $("bench-scatter-caption");
  const key = $("bench-scatter-key");
  if (!svg) return;
  const points = scatterPoints(results);
  caption.textContent = points.length
    ? "Numbers are the rows of the results above. The pass rate counts gated attempts only; cost is not recorded and cannot be plotted."
    : "Nothing to plot yet — no configuration in this run has both a pass rate and a timed attempt.";
  svg.toggleAttribute("hidden", !points.length);
  key.innerHTML = points.map((p) => `<li data-point="${p.n}">
    <span class="bench-n">${p.n}</span>
    <span class="bench-key-name"><b>${esc(p.agents || p.label)}</b><span class="sub">${esc(p.label)}</span></span>
    <span class="bench-key-value">${(p.y * 100).toFixed(1)}%<span class="sub">${exactSpan(p.x)}</span></span></li>`).join("");
  if (!points.length) {
    svg.innerHTML = "";
    return;
  }
  const { h, left, right, top, bottom } = CHART;
  // Drawn at the width it has, so its text keeps its size on a phone.
  const w = Math.max(300, svg.clientWidth || 800);
  svg.setAttribute("viewBox", `0 0 ${w} ${h}`);
  const ticks = timeTicks(Math.max(...points.map((p) => p.x)));
  const px = (v) => left + (v / ticks.at(-1)) * (w - left - right);
  const py = (v) => h - bottom - v * (h - top - bottom);
  const grid = [0, 0.25, 0.5, 0.75, 1].map((v) => `<line x1="${left}" y1="${py(v)}" x2="${w - right}" y2="${py(v)}" class="bench-scatter-axis"></line>
    <text x="${left - 8}" y="${py(v) + 4}" text-anchor="end" class="bench-scatter-label">${v * 100}%</text>`).join("");
  const times = ticks.map((t) => `<line x1="${px(t)}" y1="${py(0)}" x2="${px(t)}" y2="${py(0) + 4}" class="bench-scatter-axis"></line>
    <text x="${px(t)}" y="${py(0) + 16}" text-anchor="middle" class="bench-scatter-label">${esc(tickSpan(t))}</text>`).join("");
  const names = `<text x="4" y="11" class="bench-scatter-label">Pass rate</text>
    <text x="${w - right}" y="${h - 4}" text-anchor="end" class="bench-scatter-label">Mean time per attempt</text>`;
  const placed = placeNumbers(points.map((p) => ({ ...p, px: px(p.x), py: py(p.y) })), { left: left + 2, right: w, top: 0, bottom: py(0) - 2 });
  const f = (v) => v.toFixed(1);
  // Leader lines first, so no dot is crossed by one.
  const leaders = placed.filter((p) => p.far)
    .map((p) => `<line data-point="${p.n}" x1="${f(p.px)}" y1="${f(p.py)}" x2="${f(p.lx)}" y2="${f(p.ly + (p.ly < p.py ? 6 : -6))}" class="bench-scatter-leader"></line>`).join("");
  const dots = placed.map((p) => `<g data-point="${p.n}">
      <title>${esc(`${p.n} · ${p.agents || p.label} — ${(p.y * 100).toFixed(1)}% · ${exactSpan(p.x)}`)}</title>
      <circle cx="${f(p.px)}" cy="${f(p.py)}" r="11" class="bench-scatter-hit"></circle>
      <circle cx="${f(p.px)}" cy="${f(p.py)}" r="5" class="bench-scatter-point"></circle>
      <text x="${f(p.lx)}" y="${f(p.ly + 4)}" text-anchor="middle" class="bench-scatter-n">${p.n}</text>
    </g>`).join("");
  svg.innerHTML = grid + times + names + leaders + dots;
}

function renderBenchRunDetail() {
  const el = $("bench-run-detail");
  if (!el) return;
  if (!state.benchRunId) {
    el.hidden = true;
    return;
  }
  el.hidden = false;

  // Guard against a stale answer even if one somehow survives the clear in
  // `readBenchTail` (an overlapping fetch from before the selection changed)
  // -- `detailSeq` only keeps the newest *call* winning, not the newest
  // *selection*, so a cached run is only ever trusted for the id it actually
  // answers.
  const data = state.benchRunError || !state.benchRun || !isNamed(state.benchRun.run, state.benchRunId)
    ? null
    : state.benchRun;
  if (!data) {
    $("bench-run-title").textContent = state.benchRunId;
    $("bench-run-status").textContent = state.benchRunError || "loading…";
    $("bench-results").innerHTML = "";
    $("bench-going").hidden = true;
    $("bench-run-notes").innerHTML = "";
    $("bench-left-out").hidden = true;
    $("bench-matrix-head").innerHTML = "<th>Case</th>";
    $("bench-matrix-body").innerHTML = "";
    $("no-bench-attempts").hidden = true;
    renderScatter([]);
    $("bench-scatter-caption").textContent = "";
    $("bench-run-cancel").hidden = true;
    $("bench-run-menu").innerHTML = "";
    return;
  }
  const { run, results } = data;
  $("bench-run-title").textContent = `${run.dataset}@${run.dataset_revision}`;
  const { settled, total } = progress(run.attempts);
  const merged = (run.merged_from || []).length;
  $("bench-run-status").innerHTML =
    `${statusBadge(run.status)} <span class="sub">${settled}/${total} settled · for ${runScopes(run).map((s) => scopeLink(s)).join(", ")}</span>${merged ? ` <span class="sub" title="${esc(run.merged_from.join(", "))}">· merged from ${merged + 1} earlier runs</span>` : ""}`;

  const going = goingLines(run);
  const agents = runAgents(run);
  $("bench-run-cancel").hidden = going.length < 2;
  // Only an agent that has finished has worktrees to give back.
  $("bench-run-menu").innerHTML = agents.length && agents.every((a) => stillGoing(run, a)) ? "" : menu(
    [{ label: "Remove worktrees…", action: "clean", danger: true }], { label: "Run actions" });

  $("bench-going").hidden = !going.length;
  $("bench-going-rows").innerHTML = going.map(goingRow).join("");
  for (const b of $("bench-going-rows").querySelectorAll("[data-cancel-agent]")) {
    b.onclick = () => cancelRun(state.benchRunId, b.dataset.cancelAgent);
  }

  $("bench-results").innerHTML = results.map(resultRow).join("");
  $("bench-run-notes").innerHTML = (run.notes || [])
    .map((n) => `<p class="sub">${timeText(n.at)}: ${esc(n.text)}</p>`).join("");

  const columns = matrixColumns(results);
  $("bench-matrix-head").innerHTML = `<th>Case</th>${columns.map((c) => `<th title="${esc(c.label)}">${esc(c.head)}</th>`).join("")}`;
  const cells = attemptsByCell(run.attempts);
  $("bench-matrix-body").innerHTML = run.cases
    .map(
      (c) => `<tr>
        <td><div class="title">${esc(c.id)}</div><div class="sub">${esc(c.title)}</div></td>
        ${columns
          .map((col) => {
            const attempts = (cells[c.id] && cells[c.id][col.config_hash]) || [];
            return `<td>${attempts.length ? attempts.map(chip).join(" ") : `<span class="sub">—</span>`}</td>`;
          })
          .join("")}
      </tr>`,
    )
    .join("");
  $("no-bench-attempts").hidden = counted(run.attempts).length !== 0;

  const aside = leftOut(run.attempts);
  $("bench-left-out").hidden = !aside.length;
  $("bench-left-out-count").textContent = `Not in the results (${aside.length})`;
  const page = paged("bench-left-out", aside);
  $("bench-left-out-rows").innerHTML = page.rows.map(leftOutRow).join("");
  $("bench-left-out-more").innerHTML = page.more;
  onMore($("bench-left-out-more"), renderBenchRunsSegment);

  for (const b of el.querySelectorAll("[data-open-task]")) {
    b.onclick = () => openTask(b.dataset.openTask);
  }

  renderScatter(results);
}

export function renderBenchRunsSegment() {
  if (state.benchSegment === "runs") pageHelp("benchmarks", `<p>${esc(FIXED_NOTE)}</p><p>${esc(SCOPE_NOTE)}</p>`);

  const failed = $("bench-runs-error");
  if (failed) {
    failed.textContent = state.benchRunsError || "";
    failed.hidden = !state.benchRunsError;
  }

  const list = visibleRuns(state.benchRunsError ? [] : (state.benchRuns && state.benchRuns.runs) || []);
  const rows = $("bench-run-rows");
  if (rows) {
    const page = paged("bench-runs", list);
    rows.innerHTML = page.rows.map(benchRunRow).join("");
    for (const tr of rows.querySelectorAll("tr[data-id]")) {
      tr.onclick = (e) => { if (!e.target.closest("a")) openBenchRun(tr.dataset.id); };
    }
  }
  const more = $("bench-runs-more");
  if (more) {
    more.innerHTML = list.length ? paged("bench-runs", list).more : "";
    onMore(more, renderBenchRunsSegment);
  }
  renderBenchCount();
  const empty = $("no-bench-runs");
  if (empty) {
    empty.hidden = list.length !== 0 || !!state.benchRunsError;
    empty.textContent = `No bench runs${state.scope === null ? "" : ` for ${state.scope}`} yet. Start one from a dataset.`;
  }

  renderBenchRunDetail();
}

// ------------------------------------------------------------------ actions

const stillGoing = (run, agent) => (run.attempts || []).some((a) => a.agent === agent && a.verdict == null);

async function cancelRun(id, agent) {
  const sure = await confirmDialog({
    title: agent ? `Cancel ${agent}?` : "Cancel everything going in this run?",
    body: agent
      ? "Its attempts still in flight are cancelled. Other agents run on, and what it finished stays in the results."
      : "Every attempt still in flight is cancelled. Finished results stay.",
    action: agent ? `Cancel ${agent}` : "Cancel all", danger: true,
  });
  if (!sure) return;
  const only = agent ? `?agent=${encodeURIComponent(agent)}` : "";
  try {
    await api(`/api/bench/runs/${encodeURIComponent(id)}/cancel${only}`, { method: "POST" });
    await loadBenchRunDetail(id);
    await loadBenchRuns();
  } catch (e) {
    toast(e.message, "bad");
  }
}

async function cleanRun(id) {
  const run = state.benchRun?.run;
  const going = run ? runAgents(run).filter((a) => stillGoing(run, a)) : [];
  const sure = await confirmDialog({
    title: "Remove this run's worktrees and branches?",
    body: `${going.length ? `Kept, because still going: ${going.join(", ")}. ` : ""}The results stay. This cannot be undone.`,
    action: "Remove", danger: true,
  });
  if (!sure) return;
  try {
    await api(`/api/bench/runs/${encodeURIComponent(id)}/clean`, { method: "POST" });
    toast("Worktrees removed");
    await loadBenchRunDetail(id);
  } catch (e) {
    toast(e.message, "bad");
  }
}

function wireRunPane() {
  $("bench-run-cancel").onclick = () => {
    if (state.benchRunId) cancelRun(state.benchRunId);
  };
  onMenu($("bench-run-detail"), (action) => {
    if (action === "clean" && state.benchRunId) cleanRun(state.benchRunId);
  });
  // A point, its line in the key and its row of the results are one thing:
  // pointing at any of them marks all three.
  const pane = $("bench-run-detail");
  let on = null;
  pane.onmouseover = (e) => {
    const n = e.target.closest("[data-point]")?.dataset.point ?? null;
    if (n === on) return;
    on = n;
    for (const el of pane.querySelectorAll("[data-point]")) el.classList.toggle("on", el.dataset.point === n);
  };
  pane.onmouseleave = () => pane.onmouseover({ target: pane });
  if (typeof ResizeObserver !== "function") return;
  let width = 0;
  // A frame later: drawing can change the height that is being observed.
  new ResizeObserver(() => requestAnimationFrame(() => {
    if (pane.clientWidth === width) return;
    width = pane.clientWidth;
    if (isNamed(state.benchRun?.run, state.benchRunId)) renderScatter(state.benchRun.results);
  })).observe(pane);
}

// ------------------------------------------------------------------ events

/// `Event::BenchRunUpdated` carries only the run, never `results` -- unlike
/// the response to a direct fetch, which pairs the run with
/// `BenchRun::results`' own output (`Payload::BenchRun`). So the list updates
/// straight from the event, cheaply, but the selected run's results are
/// refetched rather than re-derived here, the same call `loadBenchRunDetail`
/// already makes -- see this file's header for why that beats porting
/// the aggregation into JS.
export function acceptBenchRunEvent(run) {
  if (state.benchRuns && state.benchRuns.runs) {
    const list = state.benchRuns.runs;
    const i = list.findIndex((r) => r.id === run.id);
    if (i >= 0) list[i] = run;
    else list.unshift(run);
  }
  renderBenchRunsSegment();
  if (isNamed(run, state.benchRunId)) loadBenchRunDetail(state.benchRunId);
}
