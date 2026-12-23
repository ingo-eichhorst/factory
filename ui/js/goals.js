//! The L6 Direction, Goals tab (GitHub issue `#99`, slice 3): vision,
//! mission and objectives as a live strategy map, a roadmap, an optional
//! orbit view and an accessible table -- never a policy engine, never a
//! process gate (design §8 holds here exactly as it does for the Policy
//! tab). `goals-model.js` holds every pure shaping function this file draws
//! from; this file only fetches, measures the DOM, draws, and wires clicks
//! -- the same split `policy.js` keeps, for the same reason: a Node test
//! needs no DOM to exercise the shaping logic.
//!
//! Rail semantics match Policy's: nothing selected fetches the whole
//! instance (`GET /api/goals`), a scope selected fetches
//! `GET /api/goals?scope=<name>` (that scope and its descendants) -- the
//! daemon narrows itself (`Engine::goals_report`).
//!
//! No poll: a goals read is cheap (two small YAML files, a handful of
//! already-cached metric computations) and changes only on a check-in,
//! which arrives as `goals_changed` (wired in `app.js`, the same way
//! `policy_changed` drives `reloadPolicy`).

import { $, api, esc, state } from "./core.js";
import { pageDetail } from "./detail.js";
import { fold, layerLink, pageTabs, scopeLink, setHtml, timeText } from "./ui.js";
import {
  bandBadgeClass,
  bandLabel,
  chartHeight,
  checkinBody,
  cycleOptionLabel,
  cycleProgress,
  danglingAlignsTo,
  dayText,
  dayTicks,
  defaultCycleId,
  exactUnitValue,
  findingLabel,
  findingsByKind,
  formatUnitValue,
  hasDirection,
  krPoints,
  krScoredCount,
  krSourceLink,
  lineChart,
  metricIdsForReport,
  metricUnavailableNote,
  nearestDay,
  normalizeViewMode,
  objectiveLayers,
  orbitLayout,
  percentText,
  progressLines,
  registryIndex,
  roadmapLanes,
  seriesIndex,
  seriesPoints,
  sinceText,
  tableRows,
  valueTicks,
} from "./goals-model.js";

// ------------------------------------------------------------------ state

/// Answers can arrive out of order when the rail or the cycle switcher moves
/// quickly; only the newest request is allowed to draw -- the same guard
/// `policy.js`'s `loadPolicy` uses for the same reason.
export const goalsTabs = pageTabs(["objectives", "strategy", "findings"], "Goals");

let asked = 0;

/// The segmented control's current segment, remembered per browser --
/// ephemeral UI state, not routed into the URL (the same choice `policy.js`'s
/// control-detail modal and `datasets.js`'s "Add case" form make: this file's
/// header comment is the one place that says so).
const VIEW_MODE_KEY = "factory-goals-view";
function readViewMode() {
  try {
    return normalizeViewMode(localStorage.getItem(VIEW_MODE_KEY));
  } catch (e) {
    return "map"; // a private window, or storage disabled -- start on the landing view
  }
}
function writeViewMode(mode) {
  try {
    localStorage.setItem(VIEW_MODE_KEY, mode);
  } catch (e) {
    /* private window */
  }
}
let viewMode = readViewMode();

/// The key result detail modal currently open, `{kr}` (a `"objective/kr"`
/// string) or `null` -- also ephemeral, like `policy.js`'s `openControl`.
let openKr = null;
let krAsked = 0;

// ------------------------------------------------------------------- load

export async function loadGoals() {
  const mine = ++asked;
  const params = new URLSearchParams();
  if (state.scope !== null) params.set("scope", state.scope);
  if (state.goalsCycle) params.set("cycle", state.goalsCycle);
  const query = params.toString() ? `?${params.toString()}` : "";
  try {
    const answer = await api(`/api/goals${query}`);
    if (mine !== asked) return;
    state.goals = answer.report;
    state.goalsError = null;
  } catch (e) {
    if (mine !== asked) return;
    state.goals = null;
    state.goalsMetrics = null;
    state.goalsError = e.message;
    renderGoals();
    return;
  }

  // A second, small fetch for the ids the report actually names -- the
  // registry (units) and every series there is (see `goals-model.js`'s
  // header comment on trends). Its own failure never hides the report
  // already in hand; the map just draws without units or trend lines for
  // this round.
  try {
    const ids = metricIdsForReport(state.goals);
    const metricsAnswer = ids.length ? await api(`/api/metrics?ids=${ids.map(encodeURIComponent).join(",")}`) : null;
    if (mine !== asked) return;
    state.goalsMetrics = metricsAnswer;
  } catch (e) {
    if (mine !== asked) return;
    state.goalsMetrics = null;
  }
  renderGoals();
}

/// `goals_changed` (a check-in recorded): the report's own key result can
/// change, and the open detail modal, if any, is showing exactly the thing
/// that just changed.
export function reloadGoals() {
  loadGoals();
  if (openKr && $("kr-body")) refreshKrDetail(krAsked);
}

export function wireGoals() {
  const refresh = $("goals-refresh");
  if (refresh) refresh.onclick = () => loadGoals();
  const select = $("goal-cycle-select");
  if (select) {
    select.onchange = () => {
      state.goalsCycle = select.value || null;
      loadGoals();
    };
  }
  const seg = $("goal-view-seg");
  if (seg) {
    for (const b of seg.querySelectorAll("button[data-view]")) {
      b.onclick = () => setViewMode(b.dataset.view);
    }
  }
}

function setViewMode(mode) {
  const next = normalizeViewMode(mode);
  if (next === viewMode) return;
  viewMode = next;
  writeViewMode(viewMode);
  renderGoals();
}

// ------------------------------------------------------------------ render

export function renderGoals() {
  const note = $("goals-scope-note");
  if (note) {
    note.textContent = state.scope === null
      ? "No scope selected: this is the whole instance's strategy."
      : `${state.scope} and every scope below it.`;
  }
  const failed = $("goals-error");
  if (failed) {
    failed.textContent = state.goalsError || "";
    failed.hidden = !state.goalsError;
  }

  const report = state.goalsError ? null : state.goals;
  const empty = $("goals-empty");
  const body = $("goals-body");
  if (!report || !hasDirection(report)) {
    if (empty) empty.hidden = !report; // a fetch error already says why; do not also claim nothing is authored
    if (body) body.hidden = true;
    return;
  }
  if (empty) empty.hidden = true;
  if (body) body.hidden = false;

  renderHeader(report);
  renderSegControl();
  renderMap(report);
  renderRoadmap(report);
  renderOrbit(report);
  renderTable(report);
  renderFindings(report.findings);
  const findings = (report.findings || []).length;
  goalsTabs.apply($("goals-tabs"), [
    { id: "objectives", label: "Objectives", els: [$("goal-view-seg"), $("goal-objectives")] },
    { id: "strategy", label: "Strategy", els: [$("goal-strategy")] },
    { id: "findings", label: "Findings", count: findings, dot: findings > 0, els: [$("goal-findings-section")] },
  ]);
  objectiveDetail.render();
}

// -------------------------------------------------------------- header

function renderHeader(report) {
  const d = report.direction;
  const visionEl = $("goal-vision");
  if (visionEl) visionEl.textContent = d.vision;
  const missionEl = $("goal-mission");
  if (missionEl) missionEl.textContent = d.mission;
  const valuesEl = $("goal-values");
  // The principles are one quiet line, unfolded on request (#403).
  if (valuesEl) valuesEl.innerHTML = (d.values || []).length ? fold(d.values.join(" · "), 1, "goal-values") : "";

  const select = $("goal-cycle-select");
  if (select) {
    const selected = state.goalsCycle || (report.report ? report.report.cycle_id : defaultCycleId(report.cycles));
    select.innerHTML = (report.cycles || [])
      .map((c) => `<option value="${esc(c.id)}"${c.id === selected ? " selected" : ""}>${esc(cycleOptionLabel(c))}</option>`)
      .join("");
  }

  const noteEl = $("goals-cycle-note");
  const cycleSummary = report.report && (report.cycles || []).find((c) => c.id === report.report.cycle_id);
  if (noteEl) {
    noteEl.textContent = cycleSummary ? `${cycleSummary.from} – ${cycleSummary.to}` : report.report ? "" : "no cycle to show";
  }

  const progressEl = $("goal-progress");
  if (progressEl) progressEl.innerHTML = report.report ? progressBarHtml(cycleProgress(report.report), krScoredCount(report.report)) : "";
}

/// `progress.scorePct` (the mean of every objective's own score -- see
/// `cycleProgress`'s header comment) is the one "score" this whole tab ever
/// shows, so the cycle switcher and this bar can never read two different
/// numbers for the same cycle again. `counted` ("n of m KRs scored") is a
/// plain count, not another score, and is labelled as one on purpose.
function progressBarHtml(progress, counted) {
  if (!progress) return "";
  const fill = progress.scorePct === null ? 0 : progress.scorePct;
  const scoreLabel = progress.score === null ? "not scored yet" : `${percentText(progress.score, 1)} score`;
  const countedLabel = `${counted.scored} of ${counted.total} KRs scored`;
  return `<div class="goal-bar-label"><span>${esc(scoreLabel)}</span><span>${progress.elapsedPct}% of the cycle elapsed</span></div>
    <div class="goal-bar" role="img" aria-label="${esc(scoreLabel)}, ${progress.elapsedPct}% of the cycle elapsed">
      <div class="goal-bar-fill" style="width:${fill}%"></div>
      <div class="goal-bar-marker" style="left:${progress.elapsedPct}%" title="expected by now"></div>
    </div>
    <div class="sub goal-bar-counted">${esc(countedLabel)}</div>`;
}

// --------------------------------------------------------- segmented control

function renderSegControl() {
  const seg = $("goal-view-seg");
  if (seg) {
    for (const b of seg.querySelectorAll("button[data-view]")) {
      const on = b.dataset.view === viewMode;
      b.classList.toggle("on", on);
      b.setAttribute("aria-selected", on ? "true" : "false");
    }
  }
  for (const name of ["map", "roadmap", "orbit", "table"]) {
    const section = $(`goal-view-${name}`);
    if (section) section.hidden = name !== viewMode;
  }
}

// ------------------------------------------------------------------- map

const BAND_COLOR = { green: "var(--run)", yellow: "var(--wait)", red: "var(--fault)" };
function bandColorVar(band) {
  return BAND_COLOR[band] || "var(--idle)";
}

/// A small trend without axes, on its own scale. Days are placed by date and
/// the line breaks where one is missing; a lone day is a zero-length line
/// whose round cap draws a dot, since `preserveAspectRatio="none"` would
/// stretch a `<circle>`.
function sparklineSvg(points, color, extraClass) {
  // One value is not a trend, and "no history yet" under every figure is noise.
  if (points.length < 2) return "";
  const values = points.map((p) => p.value);
  const scale = [Math.min(...values), Math.max(...values)];
  const chart = lineChart([{ points }], (p) => p.value, scale, { width: 100, height: 26, left: 2, right: 2, top: 2, bottom: 2 });
  return `<svg class="goal-spark${extraClass ? ` ${extraClass}` : ""}" viewBox="0 0 100 26" preserveAspectRatio="none" style="--c:${color}" aria-hidden="true">
    ${chart.lines[0].runs.map((run) => `<polyline points="${pointsAttr(run.length > 1 ? run : [run[0], run[0]])}"></polyline>`).join("")}
  </svg>`;
}
const pointsAttr = (run) => run.map((p) => `${p.x},${p.y}`).join(" ");

const krTrend = (kr) => krPoints(kr, state.goals.checkins, seriesIndex(state.goalsMetrics || {}));

/// A metric's own daily series, read straight off `/api/metrics`' `series`,
/// never invented for a metric with none.
function metricSparkSvg(metricId, color, extraClass) {
  return sparklineSvg(seriesPoints(seriesIndex(state.goalsMetrics || {})[metricId]), color, extraClass);
}

function metricUnit(metric) {
  const def = metric ? registryIndex(state.goalsMetrics || {})[metric] : null;
  return def ? def.unit : null;
}

// ----------------------------------------------------------------- charts
//
// One drawing for both charts (#99): the progress of every key result above
// the objectives, and one key result's own values in its overlay. The model
// lays it out (`lineChart`); this part measures the host, writes the SVG and
// follows the pointer and the keyboard. A chart is a slider over its days, so
// the arrow keys read one day after another and a screen reader speaks each.

/// What each chart host shows: `{ spec, chart, width, day }`.
const charts = new WeakMap();
const resized = typeof ResizeObserver === "function"
  ? new ResizeObserver((entries) => {
    for (const { target } of entries) {
      const held = charts.get(target);
      // Its own drawing changes only the height; a hidden tab has no width.
      if (held && target.clientWidth && target.clientWidth !== held.width) drawChart(target);
    }
  })
  : null;

/// Show `spec` in `host`: `{ label, lines, of, ticks, tickText, target,
/// valueText }`. `lines` are the model's (`points`, `color`, and `n` and
/// `title` when there is more than one to tell apart), `of(point)` the number
/// drawn, `target` a `{ value, text }` drawn as a dashed line.
function showChart(host, spec) {
  if (!host) return;
  const held = charts.get(host);
  charts.set(host, { spec, chart: null, width: 0, day: held ? held.day : null });
  if (!held) wireChart(host);
  drawChart(host);
}

function drawChart(host) {
  const held = charts.get(host);
  const width = host.clientWidth ?? 640;
  if (!held || !width) return; // hidden: the observer draws it once it shows
  const { spec } = held;
  const named = spec.lines.length > 1;
  const ticks = spec.ticks;
  const height = chartHeight(spec.lines.length);
  const chart = lineChart(spec.lines, spec.of, ticks, {
    width, height,
    left: Math.max(...ticks.map((t) => spec.tickText(t).length)) * 7 + 10,
    right: 26, top: 20, bottom: 24,
  });
  held.chart = chart;
  held.width = width;
  if (!chart) return;
  const { x0, x1, y0 } = chart.plot;
  const newestYear = new Date(chart.last * 86400000).getUTCFullYear();
  const ty = chart.y(spec.target.value);
  // No grid line under the target's own line or through its label.
  const grid = ticks.map((t) => `${chart.y(t) <= ty && chart.y(t) > ty - 18 ? "" : `<line class="goal-chart-grid" x1="${x0}" x2="${x1}" y1="${chart.y(t)}" y2="${chart.y(t)}"></line>`}
    <text class="goal-chart-tick" x="${x0 - 8}" y="${chart.y(t)}" dy="0.32em" text-anchor="end">${esc(spec.tickText(t))}</text>`).join("");
  const dates = dayTicks(chart.first, chart.last, Math.max(2, Math.floor((x1 - x0) / 84))).map((day) => `<line class="goal-chart-grid" x1="${chart.x(day)}" x2="${chart.x(day)}" y1="${y0}" y2="${y0 + 4}"></line>
    <text class="goal-chart-tick" x="${chart.x(day)}" y="${y0 + 17}" text-anchor="middle">${esc(dayText(day, newestYear))}</text>`).join("");
  const lines = chart.lines.map((line, i) => {
    if (!line.runs.length) return "";
    const { end } = line;
    return `<g class="goal-line" data-line="${i}" style="--c:${spec.lines[i].color}">
      ${line.runs.map((run) => (run.length > 1 ? `<polyline points="${pointsAttr(run)}"></polyline>` : `<circle cx="${run[0].x}" cy="${run[0].y}" r="3.5"></circle>`)).join("")}
      <circle cx="${end.x}" cy="${end.y}" r="3.5"></circle>
      ${named ? `<path d="M${end.x + 5} ${end.y}L${end.labelX - 2} ${end.labelY}"></path>
      <text class="goal-line-n" x="${end.labelX}" y="${end.labelY}" dy="0.34em">${spec.lines[i].n}</text>` : ""}
    </g>`;
  }).join("");
  setHtml(host, `<div class="goal-chart-plot" role="slider" tabindex="0" aria-label="${esc(spec.label)}"
      aria-valuemin="0" aria-valuemax="${chart.days.length - 1}" aria-valuenow="${chart.days.length - 1}" aria-valuetext="${esc(readDay(spec, chart.last))}">
    <svg width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" aria-hidden="true">
      ${grid}${dates}
      <line class="goal-chart-target" x1="${x0}" x2="${x1}" y1="${ty}" y2="${ty}"></line>
      ${lines}
      <text class="goal-chart-target-text" x="${x0 + 2}" y="${ty - 6}">${esc(spec.target.text)}</text>
      <g class="goal-chart-at" hidden></g>
    </svg>
    <div class="goal-chart-tip" hidden></div>
  </div>`);
  if (held.day !== null) readAt(host, held.day);
}

/// Every line's point on `day`, as `[line, point]`.
const onDay = (spec, day) => spec.lines.flatMap((line) => line.points.filter((p) => p.day === day).map((p) => [line, p]));

/// One day in words, for a screen reader.
function readDay(spec, day) {
  return `${dayText(day)}: ${onDay(spec, day).map(([line, p]) => (line.n ? `${line.title} ${spec.valueText(p)}` : spec.valueText(p))).join(", ")}`;
}

/// Mark one day and name its values; `null` puts the mark away.
function readAt(host, day) {
  const held = charts.get(host);
  const plot = host.querySelector?.(".goal-chart-plot");
  if (!held?.chart || !plot) return;
  const { chart, spec } = held;
  const at = chart.days.indexOf(day);
  held.day = at < 0 ? null : day;
  const mark = plot.querySelector(".goal-chart-at");
  const tip = plot.querySelector(".goal-chart-tip");
  mark.toggleAttribute("hidden", at < 0);
  tip.hidden = at < 0;
  if (at < 0) return;
  plot.setAttribute("aria-valuenow", at);
  plot.setAttribute("aria-valuetext", readDay(spec, day));
  const x = chart.x(day);
  const here = onDay(spec, day);
  mark.innerHTML = `<line x1="${x}" x2="${x}" y1="${chart.plot.y1}" y2="${chart.plot.y0}"></line>
    ${here.map(([line, p]) => `<circle cx="${x}" cy="${chart.y(spec.of(p))}" r="4.5" style="--c:${line.color}"></circle>`).join("")}`;
  tip.innerHTML = `<div class="sub">${esc(dayText(day))}</div>
    ${here.map(([line, p]) => `<div class="goal-tip-row"><b>${esc(spec.valueText(p))}</b>${line.n ? `<span class="goal-key" style="--c:${line.color}"></span><span>${line.n} ${esc(line.title)}</span>` : ""}</div>`).join("")}`;
  // Beside the day, on whichever side has the room.
  const room = held.width - x > tip.offsetWidth + 16;
  tip.style.left = `${Math.max(0, room ? x + 12 : x - tip.offsetWidth - 12)}px`;
}

function wireChart(host) {
  resized?.observe(host);
  if (!host.addEventListener) return;
  const point = (e) => {
    const chart = charts.get(host).chart;
    const svg = host.querySelector("svg");
    if (chart && svg && e.target.closest?.(".goal-chart-plot")) readAt(host, nearestDay(chart, e.clientX - svg.getBoundingClientRect().left));
  };
  host.addEventListener("pointermove", point);
  host.addEventListener("pointerdown", point);
  // The pointer leaving gives the mark back to the keyboard, if it is here.
  host.addEventListener("pointerleave", () => { if (!host.querySelector(".goal-chart-plot:focus-visible")) readAt(host, null); });
  host.addEventListener("focusin", (e) => {
    const { chart, day } = charts.get(host);
    if (chart && day === null && e.target.matches(".goal-chart-plot")) readAt(host, chart.last);
  });
  host.addEventListener("focusout", () => readAt(host, null));
  host.addEventListener("keydown", (e) => {
    const { chart, day } = charts.get(host);
    const step = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1, Home: -Infinity, End: Infinity }[e.key];
    if (!chart || step === undefined || !e.target.matches(".goal-chart-plot")) return;
    e.preventDefault();
    const last = chart.days.length - 1;
    const from = day === null ? last : chart.days.indexOf(day);
    readAt(host, chart.days[Math.min(last, Math.max(0, from + step))]);
  });
}

/// The chart above the objectives: every key result as the share of its
/// target reached, so goals with different units compare. The legend carries
/// each line's number, its colour and where it stands, and opens it.
function renderProgressChart(report) {
  const box = $("goal-trend");
  if (!box) return;
  const lines = progressLines(report, seriesIndex(state.goalsMetrics || {}));
  box.hidden = !lines.length;
  const any = lines.some((l) => l.points.length);
  const chart = $("goal-trend-chart");
  if (chart) chart.hidden = !any;
  if (any) {
    showChart(chart, {
      label: "Progress of every key result by day",
      lines,
      of: (p) => p.score,
      ticks: [0, 0.25, 0.5, 0.75, 1],
      tickText: (t) => `${t * 100}%`,
      target: { value: 1, text: "target reached" },
      valueText: (p) => percentText(p.score),
    });
  }
  setHtml($("goal-trend-legend"), any
    ? lines.map((l, i) => `<li data-line="${i}"><span class="goal-key${l.points.length ? "" : " none"}" style="--c:${l.color}"></span><span class="goal-key-n">${l.n}</span>
        <span>${layerLink(["kr", l.kr], l.title)} <span class="sub">${esc(scoreText(l.score))} · ${esc(sinceText(l.points, l.score !== null))}</span></span></li>`).join("")
    : `<li class="sub">No past values recorded for any key result yet.</li>`);
}

/// The overlay's chart: one key result in its own unit, its target a line.
function showKrChart(kr) {
  const points = krTrend(kr);
  if (!points.length) return;
  const unit = metricUnit(kr.metric);
  const values = points.map((p) => p.value);
  const text = (v) => exactUnitValue(v, unit);
  showChart($("kr-chart"), {
    label: `${kr.title}, by day`,
    lines: [{ points, color: "var(--signal)" }],
    of: (p) => p.value,
    // From where it started to where it should be, and whatever lies outside.
    ticks: valueTicks(Math.min(kr.baseline, kr.target, ...values), Math.max(kr.baseline, kr.target, ...values)),
    tickText: text,
    target: { value: kr.target, text: `target ${text(kr.target)}` },
    valueText: (p) => text(p.value),
  });
}

/// One key result, one row: what it is, where it stands against its target,
/// a bar of its score and the band. The metric id is in the tooltips (#403).
/// An unscored row has a dashed empty track, never a bar at 0.
function krRowHtml(kr) {
  const unit = metricUnit(kr.metric);
  const values = `${formatUnitValue(kr.value, unit)} → ${formatUnitValue(kr.target, unit)}`;
  const link = krSourceLink(kr, state.scope);
  const source = kr.manual
    ? `<span class="goal-kr-source sub">manual</span>`
    : link
      ? `<a class="goal-kr-source" href="${esc(link.href)}" title="${esc(kr.metric)}" data-stop-card>${esc(link.label)} →</a>`
      : `<span class="goal-kr-source sub"></span>`;
  const meta = [
    kr.kind,
    kr.onPace === false ? "behind pace" : "",
    kr.confidence !== null && kr.confidence !== undefined ? `confidence ${kr.confidence}/10` : "",
  ].filter(Boolean).join(" · ");
  const scored = kr.score !== null && kr.score !== undefined;
  const percent = scored ? percentText(kr.score) : "—";
  const bar = scored
    ? `<span class="goal-kr-bar" role="img" aria-label="score ${esc(percent)}"><span style="width:${(Math.max(0, Math.min(1, kr.score)) * 100).toFixed(1)}%;background:${bandColorVar(kr.band)}"></span></span>`
    : `<span class="goal-kr-bar unscored" role="img" aria-label="not scored"></span>`;
  return `<div class="goal-kr" data-kr="${esc(kr.kr)}" role="button" tabindex="0">
    <div class="goal-kr-main"><div class="goal-kr-title">${esc(kr.title)}</div><div class="sub">${esc(meta)}</div></div>
    <div class="goal-kr-values" title="${esc(kr.metric || "")}">${esc(values)}</div>
    <div class="goal-kr-progress">${bar}<span class="sub">${esc(percent)}</span></div>
    <span class="badge ${bandBadgeClass(kr.band)}">${esc(bandLabel(kr.band))}</span>
    ${source}
    ${sparklineSvg(krTrend(kr), bandColorVar(kr.band))}
  </div>`;
}

const scoreText = (score) => (score === null || score === undefined ? "not scored" : percentText(score));

/// What an objective hangs under, in words; said when it is outside this view.
function alignNote(o, objectivesOnScreen) {
  const dangling = danglingAlignsTo(objectivesOnScreen).find((d) => d.objective === o.objective);
  if (dangling) return `<span class="goal-dangling">aligns to ${esc(dangling.alignsTo)} — outside this scope</span>`;
  const parent = o.alignsTo ?? o.aligns_to;
  const supports = parent ? objectivesOnScreen.find((x) => x.objective === parent) : null;
  return supports ? `supports ${esc(supports.title)}` : "";
}

/// One objective, one row: its key results are behind it (#415).
function objectiveHtml(o, objectivesOnScreen) {
  const n = (o.key_results || []).length;
  return `<article class="goal-obj" data-objective="${esc(o.objective)}">
    <header class="goal-obj-head">
      <h4>${layerLink(["objective", o.objective], o.title)}</h4>
      ${o.scope ? `<span class="goal-chip">${scopeLink(o.scope)}</span>` : ""}
      <span class="sub">${[alignNote(o, objectivesOnScreen), `${n} key result${n === 1 ? "" : "s"}`].filter(Boolean).join(" · ")}</span>
      <span class="goal-obj-score">${esc(scoreText(o.score))}</span>
    </header>
  </article>`;
}

/// The North Star as a large figure with its reason, and its inputs beside it
/// as plain figures. Each reads its title from the metrics registry (the bare
/// id before that has answered) and keeps the id in the tooltip.
function northStarRowHtml(report) {
  if (!report.north_star) return "";
  const registry = registryIndex(state.goalsMetrics || {});
  const def = registry[report.north_star.metric];
  const note = metricUnavailableNote(report.north_star.value);
  const value = note ? note : formatUnitValue(report.north_star.value.value, def ? def.unit : null);
  const inputs = (report.inputs || [])
    .map((i) => {
      const d = registry[i.metric];
      const n = metricUnavailableNote(i.value);
      const v = n ? n : formatUnitValue(i.value.value, d ? d.unit : null);
      return `<div class="goal-input" title="${esc(i.metric)}">
        <div class="goal-input-title">${esc(d ? d.title : i.metric)}</div>
        <div class="goal-input-value">${esc(v)}</div>
        ${metricSparkSvg(i.metric, "var(--signal-ink)")}
      </div>`;
    })
    .join("");
  return `<div class="goal-northstar">
    <div class="goal-ns-hero" title="${esc(report.north_star.metric)}">
      <div class="sub">North star · ${esc(def ? def.title : report.north_star.metric)}</div>
      <div class="goal-ns-value">${esc(value)}</div>
      ${metricSparkSvg(report.north_star.metric, "var(--signal)", "goal-ns-spark")}
      <div class="goal-ns-why">${fold(report.north_star.why, 2, "goal-why")}</div>
    </div>
    ${inputs ? `<div class="goal-inputs">${inputs}</div>` : ""}
  </div>`;
}

function renderMap(report) {
  const mapEl = $("goal-map");
  if (!mapEl) return;
  const objectives = (report.report && report.report.objectives) || [];
  // Parents before the objectives that support them.
  const ordered = objectiveLayers(objectives).flat();
  mapEl.innerHTML = ordered.map((o) => objectiveHtml(o, objectives)).join("");
  renderProgressChart(report);
  const star = $("goal-northstar");
  if (star) star.innerHTML = northStarRowHtml(report);
}

function wireMapClicks(root) {
  for (const el of root.querySelectorAll("[data-kr]")) {
    el.onclick = () => openKrDetail(el.dataset.kr);
    el.onkeydown = (e) => {
      if (e.target !== el) return;
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        openKrDetail(el.dataset.kr);
      }
    };
  }
  for (const a of root.querySelectorAll("[data-stop-card]")) {
    a.onclick = (e) => e.stopPropagation();
  }
}

// --------------------------------------------------------------- roadmap

function roadmapCardHtml(item) {
  const progressLabel = item.progress === null ? "" : `<span class="badge">${esc(percentText(item.progress))}</span>`;
  return `<article class="goal-roadmap-card">
    <div class="goal-roadmap-card-head"><h4>${esc(item.title)}</h4>${progressLabel}</div>
    ${item.orphan
      ? `<div class="sub goal-orphan">no objective linked — a finding below</div>`
      : `<div class="sub">${item.objectives.map((o) => esc(o.title)).join(", ")}</div>`}
    ${item.why ? `<p class="sub">${esc(item.why)}</p>` : ""}
    ${item.scope ? `<div class="sub">scope: ${esc(item.scope)}</div>` : ""}
  </article>`;
}

function renderRoadmap(report) {
  const el = $("goal-roadmap");
  if (!el) return;
  const lanes = roadmapLanes(report.roadmap, (report.report && report.report.objectives) || []);
  el.innerHTML = ["now", "next", "later"]
    .map(
      (lane) => `<div class="goal-lane" data-lane="${lane}">
        <div class="goal-lane-head">${lane}<span class="goal-lane-count">${lanes[lane].length}</span></div>
        <div class="goal-lane-body">${lanes[lane].length ? lanes[lane].map(roadmapCardHtml).join("") : `<div class="empty">Nothing here.</div>`}</div>
      </div>`,
    )
    .join("");
}

// ----------------------------------------------------------------- orbit

function renderOrbit(report) {
  const el = $("goal-orbit");
  if (!el) return;
  const objectives = (report.report && report.report.objectives) || [];
  const layout = orbitLayout(objectives, { width: 640, height: 640 });
  if (layout.tooMany) {
    el.innerHTML = `<div class="empty">The orbit view is a showpiece, readable to about 20 key results — this cycle has
      ${layout.totalKrs}. Use the Map or Table view instead.</div>`;
    return;
  }
  if (!objectives.length) {
    el.innerHTML = `<div class="empty">Nothing to draw yet.</div>`;
    return;
  }
  const edges = layout.edges
    .map((e) => {
      const from = layout.nodes.find((n) => n.id === e.from);
      const to = layout.nodes.find((n) => n.id === e.to);
      if (!from || !to) return "";
      return `<line class="goal-orbit-edge" x1="${from.x}" y1="${from.y}" x2="${to.x}" y2="${to.y}"></line>`;
    })
    .join("");
  const nodes = layout.nodes
    .map((n) => {
      if (n.kind === "objective") {
        // The objective's own score as an arc around its node.
        const r = 18;
        const circ = 2 * Math.PI * r;
        const score = typeof n.score === "number" ? Math.max(0, Math.min(1, n.score)) : 0;
        return `<g class="goal-orbit-node" transform="translate(${n.x},${n.y})">
          <circle r="${r}" class="goal-orbit-obj"></circle>
          <circle r="${r}" class="goal-orbit-obj-arc" stroke-dasharray="${(circ * score).toFixed(1)} ${circ.toFixed(1)}"
            transform="rotate(-90)"></circle>
          <text class="goal-orbit-score" dy="0.32em">${typeof n.score === "number" ? esc(percentText(n.score)) : "—"}</text>
          <text class="goal-orbit-label" y="32">${esc(truncate(n.title, 26))}</text>
          <title>${esc(n.title)}</title>
        </g>`;
      }
      // KR labels sit outside the ring, anchored away from the centre.
      const lx = n.x + 14 * Math.cos(n.angle);
      const ly = n.y + 14 * Math.sin(n.angle);
      const anchor = Math.cos(n.angle) > 0.2 ? "start" : Math.cos(n.angle) < -0.2 ? "end" : "middle";
      return `<g class="goal-orbit-kr-g">
        <circle class="goal-orbit-kr" data-kr="${esc(n.id)}" tabindex="0" role="button" aria-label="${esc(n.title)}"
          cx="${n.x}" cy="${n.y}" r="8" fill="${bandColorVar(n.band)}"
          stroke="${n.krKind === "aspirational" ? bandColorVar(n.band) : "none"}"
          stroke-dasharray="${n.krKind === "aspirational" ? "2 2" : "none"}"><title>${esc(n.title)}</title></circle>
        <text class="goal-orbit-kr-label" x="${lx.toFixed(1)}" y="${ly.toFixed(1)}" dy="0.32em" text-anchor="${anchor}">${esc(truncate(n.title, 20))}</text>
      </g>`;
    })
    .join("");
  el.innerHTML = `<svg class="goal-orbit-svg" viewBox="0 0 640 640" role="img" aria-label="Radial strategy map">
    <circle class="goal-orbit-guide" cx="${layout.cx}" cy="${layout.cy}" r="${(640 * 0.28).toFixed(1)}"></circle>
    <circle class="goal-orbit-guide" cx="${layout.cx}" cy="${layout.cy}" r="${(640 * 0.46).toFixed(1)}"></circle>
    ${layout.nodes.filter((n) => n.kind === "objective").map((n) =>
      `<line class="goal-orbit-spoke" x1="${layout.cx}" y1="${layout.cy}" x2="${n.x}" y2="${n.y}"></line>`).join("")}
    <circle class="goal-orbit-halo" cx="${layout.cx}" cy="${layout.cy}" r="30"></circle>
    <circle class="goal-orbit-centre" cx="${layout.cx}" cy="${layout.cy}" r="14"></circle>
    <text class="goal-orbit-centre-label" x="${layout.cx}" y="${layout.cy + 46}" text-anchor="middle">vision</text>
    ${edges}
    ${nodes}
  </svg>`;
  for (const c of el.querySelectorAll("[data-kr]")) {
    c.onclick = () => openKrDetail(c.dataset.kr);
    c.onkeydown = (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        openKrDetail(c.dataset.kr);
      }
    };
  }
}

function truncate(s, n) {
  return s.length > n ? `${s.slice(0, n - 1)}…` : s;
}

// ----------------------------------------------------------------- table

function tableRowHtml(row) {
  const unit = metricUnit(row.metric);
  return `<tr class="row" data-kr="${esc(row.kr)}">
    <td>${esc(row.objectiveTitle)}</td>
    <td><div class="title" title="${esc(row.kr)}">${esc(row.title)}</div></td>
    <td>${esc(row.kind)}${row.manual ? " · manual" : ""}</td>
    <td>${esc(formatUnitValue(row.value, unit))}</td>
    <td>${esc(formatUnitValue(row.target, unit))}</td>
    <td>${row.score === null || row.score === undefined ? "—" : esc(percentText(row.score))}</td>
    <td><span class="badge ${bandBadgeClass(row.band)}">${esc(bandLabel(row.band))}</span></td>
    <td class="sub">${esc(row.source)}</td>
  </tr>`;
}

function renderTable(report) {
  const body = $("goal-table");
  if (!body) return;
  const rows = tableRows(report);
  body.innerHTML = rows.map(tableRowHtml).join("");
  for (const tr of body.querySelectorAll("tr[data-kr]")) {
    tr.onclick = () => openKrDetail(tr.dataset.kr);
  }
}

// -------------------------------------------------------------- findings

function findingsHtml(findings) {
  const groups = findingsByKind(findings);
  return [...groups.entries()]
    .map(
      ([kind, rows]) => `<div class="pol-finding-group">
        <h4>${esc(findingLabel(kind))}</h4>
        <ul>${rows.map((f) => `<li><code>${esc(f.subject)}</code> — ${esc(f.detail)}</li>`).join("")}</ul>
      </div>`,
    )
    .join("");
}

function renderFindings(findings) {
  const el = $("goal-findings");
  if (el) el.innerHTML = findingsHtml(findings);
  const empty = $("goal-no-findings");
  if (empty) empty.hidden = (findings || []).length !== 0;

}

// ----------------------------------------------------------- detail modal

function findKr(krRef) {
  const objectives = (state.goals && state.goals.report && state.goals.report.objectives) || [];
  for (const o of objectives) {
    const kr = (o.key_results || []).find((k) => k.kr === krRef);
    if (kr) return { objective: o, kr };
  }
  return null;
}

function krDetailBodyHtml(objective, kr) {
  const unit = metricUnit(kr.metric);
  const points = krTrend(kr);
  const link = krSourceLink(kr, state.scope);
  const history = (state.goals.checkins && state.goals.checkins[kr.kr]) || [];
  return `
    <p class="sub">${esc(objective.title)}</p>
    <div class="goal-kr-detail-status">
      <span class="badge ${bandBadgeClass(kr.band)}">${esc(bandLabel(kr.band))}</span>
      <span class="sub">${esc(kr.kind)}</span>
      <span class="sub">value ${esc(formatUnitValue(kr.value, unit))} / target ${esc(formatUnitValue(kr.target, unit))}</span>
    </div>
    <p class="sub">${esc(kr.source)}</p>
    ${(kr.reasons || []).length ? `<ul class="pol-reasons">${kr.reasons.map((r) => `<li>${esc(r)}</li>`).join("")}</ul>` : ""}
    ${link ? `<p><a href="${esc(link.href)}">${esc(link.label)} →</a></p>` : kr.manual ? "" : `<p class="sub">no linked evidence view for this metric yet</p>`}
    <h3 class="pol-sub-head">Over time</h3>
    <p class="sub goal-since">${esc(sentence(sinceText(points, kr.score !== null && kr.score !== undefined)))}</p>
    ${points.length ? `<div class="goal-chart" id="kr-chart"></div>` : ""}

    ${kr.manual
      ? `<h3 class="pol-sub-head">Check-in history</h3>
         ${history.length
           ? `<table class="pol-attestations"><thead><tr><th>Value</th><th>Confidence</th><th>By</th><th>When</th><th>Note</th></tr></thead>
              <tbody>${[...history].reverse().map(checkinRowHtml).join("")}</tbody></table>`
           : `<div class="empty">No check-ins yet.</div>`}
         <h3 class="pol-sub-head">Check in</h3>
         ${checkinFormHtml()}`
      : ""}`;
}

const sentence = (text) => `${text[0].toUpperCase()}${text.slice(1)}.`;

function checkinRowHtml(c) {
  return `<tr>
    <td>${esc(c.value)}</td>
    <td>${esc(c.confidence)}/10</td>
    <td>${esc(c.by)}</td>
    <td class="sub">${timeText(c.at)}</td>
    <td class="sub">${esc(c.note || "")}</td>
  </tr>`;
}

function checkinFormHtml() {
  return `
    <label for="kr-value">Value</label>
    <input id="kr-value" type="number" step="any">
    <label for="kr-confidence">Confidence <span class="sub" style="text-transform:none">0 (no evidence) to 10 (certain)</span></label>
    <input id="kr-confidence" type="range" min="0" max="10" step="1" value="5">
    <div class="sub" id="kr-confidence-value">5 / 10</div>
    <label for="kr-note">Note <span class="sub" style="text-transform:none">optional</span></label>
    <input id="kr-note">
    <div class="err" id="kr-err"></div>
    <div class="row-btns" style="margin-top:10px">
      <button class="btn primary" id="kr-checkin">Check in</button>
    </div>`;
}

function wireKrDetail(kr) {
  const confidence = $("kr-confidence");
  const confidenceValue = $("kr-confidence-value");
  if (confidence && confidenceValue) {
    confidence.oninput = () => { confidenceValue.textContent = `${confidence.value} / 10`; };
  }
  const button = $("kr-checkin");
  if (button) button.onclick = () => submitCheckin(kr.kr);
}

async function refreshKrDetail(mine, pane, view) {
  if (!openKr) return;
  const body = $("kr-body");
  if (!body) return; // the overlay was closed while a fetch was in flight
  const found = findKr(openKr.kr);
  if (mine !== krAsked || !openKr || !$("kr-body")) return;
  if (!found) {
    body.innerHTML = `<div class="empty">This key result is no longer in the asked cycle.</div>`;
    return;
  }
  view?.head(esc(found.kr.title), esc(found.kr.kr));
  body.innerHTML = krDetailBodyHtml(found.objective, found.kr);
  showKrChart(found.kr);
  wireKrDetail(found.kr);
}

function openKrDetail(krRef) { krDetail.show(krRef); }

const krDetail = pageDetail("kr", "Key result", async ([ref], pane, view) => {
  if (openKr?.kr !== ref) {
    openKr = { kr: ref };
    view.head(esc(ref), "");
    setHtml(pane, `<div id="kr-body"><p class="empty">loading…</p></div>`);
  }
  if (!state.goals) await loadGoals();
  await refreshKrDetail(++krAsked, pane, view);
});

/// An objective: its key results, each of which opens in turn.
const objectiveDetail = pageDetail("objective", "Objective", async ([id], pane, view) => {
  if (!state.goals) await loadGoals();
  const objectives = state.goals?.report?.objectives || [];
  const o = objectives.find((x) => x.objective === id);
  if (!o) {
    view.head(esc(id), "");
    setHtml(pane, `<p class="empty">This objective is not in the cycle shown.</p>`);
    return;
  }
  view.head(esc(o.title), [o.scope ? scopeLink(o.scope) : "", alignNote(o, objectives), esc(scoreText(o.score))].filter(Boolean).join(" · "));
  setHtml(pane, `<div class="goal-krs">${(o.key_results || []).map(krRowHtml).join("")}</div>`);
  wireMapClicks(pane);
});

async function submitCheckin(krRef) {
  const err = $("kr-err");
  if (err) err.textContent = "";
  const button = $("kr-checkin");
  try {
    const body = checkinBody(krRef, {
      value: $("kr-value").value,
      confidence: $("kr-confidence").value,
      note: $("kr-note").value,
    });
    if (button) button.disabled = true;
    await api("/api/goals/checkins", { method: "POST", body: JSON.stringify(body) });
    // `goals_changed` will also arrive over the socket and reload the whole
    // report; this refetches right away so the person who just typed it
    // does not wait on that round trip to see their own check-in land.
    await loadGoals();
    krDetail.render();
  } catch (e) {
    if (err) err.textContent = e.message;
    const b = $("kr-checkin");
    if (b) b.disabled = false;
  }
}
