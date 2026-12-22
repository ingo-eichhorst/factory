//! The occupancy chart. Draws what the daemon assembled and decides nothing:
//! the four layers -- runs, schedule, a standing session's uptime, liveness --
//! arrive already separated, and the only job here is to keep them visually
//! apart. Standing agents come first in each scope, marked as such (#331).
//!
//! The window it draws is the viewer's, not the answer's: `state.occView`
//! (see `occupancy-model.js` for its two shapes) is resolved against the
//! clock on every redraw, so a drag or a zoom moves the chart at once over
//! the data already loaded, and the daemon is asked for the new window only
//! once the gesture has settled.

import { $, esc, api, state, shortSpan } from "./core.js";
import { inScope, scopeLabel } from "./scopes.js";
import { openTask } from "./tasks.js";
import { pageHelp, relPath, agentLink, scopeLink } from "./ui.js";
import {
  rowStyle, laneStyle, blockOffset, sessionsOf, concurrency, blockedStretches, blockedNote, waitingShare,
  visibleGroups, stateClass, lifetimeBadge, uptimeBands, uptimeNote, uptimeMarks, standingUtil, slotsLabel,
  sessionLabel, isQuiet, fitStep,
  tickTimes, liveView, resolveWindow, settle, isPreset, zoomAround, panByPixels,
  wheelFactor, fractionAt, buttonAnchor, windowQuery, overlaps,
} from "./occupancy-model.js";

export { OCC_STEPS } from "./occupancy-model.js";

export function clockLabel(d, coarse) {
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  if (!coarse) return `${hh}:${mm}`;
  return d.getHours() === 0 ? `${d.getDate()}.${d.getMonth() + 1}.` : `${hh}:${mm}`;
}

const presetMinutes = () => Number($("occ-window").value);

/// The scope groups whose idle agents are unfolded.
const shownIdle = new Set();

const STANDING_KEY = "factory-occ-standing";

/// The "standing agents only" filter is a viewer's habit, so it is kept in
/// this browser -- and a browser that keeps nothing simply starts with it off.
function readStanding() {
  try { return localStorage.getItem(STANDING_KEY) === "1"; } catch { return false; }
}

function syncStanding() {
  const button = $("occ-standing");
  button.classList.toggle("on", !!state.occStanding);
  button.setAttribute("aria-pressed", state.occStanding ? "true" : "false");
}

/// The view, created on first use from the select, so the page opens on the
/// window it always has.
function view() {
  if (!state.occView) state.occView = liveView(presetMinutes());
  return state.occView;
}

// Only the newest request may draw: a poll that set off before a drag and
// lands after it would otherwise put the old window's data under the new.
let occSeq = 0;
let settleTimer = null;
let frame = 0;

export async function loadOccupancy() {
  // Mid-gesture nothing is fetched; the gesture's own settle will.
  if (state.occGesture) return;
  const now = Date.now();
  // A fixed window the clock has walked into starts following it.
  state.occView = settle(resolveWindow(view(), now), now);
  syncControls();
  const query = isPreset(state.occView, presetMinutes())
    ? `minutes=${presetMinutes()}`
    : windowQuery(resolveWindow(state.occView, now));
  const mine = ++occSeq;
  try {
    const occ = (await api(`/api/occupancy?${query}`)).occupancy;
    if (mine !== occSeq) return;
    state.occ = occ;
    renderOccupancy();
  } catch (e) {
    if (mine !== occSeq) return;
    $("occ").innerHTML = `<div class="err">${esc(e.message)}</div>`;
  }
}

/// Fetch once the wheel has stopped turning, not on every notch of it.
function fetchSoon() {
  clearTimeout(settleTimer);
  settleTimer = setTimeout(loadOccupancy, 250);
}

/// Redraw at most once a frame, from what is already loaded.
function drawSoon() {
  if (frame) return;
  frame = requestAnimationFrame(() => { frame = 0; renderOccupancy(); });
}

/// Replace the window with one derived from the one on screen, and redraw.
function moveView(change) {
  const now = Date.now();
  state.occView = settle(change(resolveWindow(view(), now), now), now);
  drawSoon();
  syncControls();
}

function syncControls() {
  const atPreset = isPreset(view(), presetMinutes());
  $("occ-now").disabled = atPreset;
  const range = $("occ-range");
  if (atPreset) { range.textContent = ""; return; }
  const win = resolveWindow(view(), Date.now());
  range.textContent = `${rangeLabel(new Date(win.from))} – ${rangeLabel(new Date(win.to))}${view().live ? " · following now" : ""}`;
}

function rangeLabel(d) {
  return `${d.getDate()}.${d.getMonth() + 1}. ${clockLabel(d, false)}`;
}

/// Back to the select's window, following now.
export function resetOccupancyView() {
  state.occView = liveView(presetMinutes());
  syncControls();
  renderOccupancy();
  loadOccupancy();
}

/// The horizontal extent every track shares: the axis is laid out with
/// exactly the tracks' margins, and unlike a track it is always there.
function trackExtent() {
  const axis = $("occ").querySelector(".occ-axis");
  if (!axis) return null;
  const r = axis.getBoundingClientRect();
  return r.width > 0 ? { left: r.left, width: r.width } : null;
}

/// Whether an event is over the part of the chart that moves: the axis or
/// the body, between the label column and the utilisation column.
function overTracks(e, ext) {
  if (!ext || !e.target.closest(".occ-axis, .occ-body")) return false;
  return e.clientX >= ext.left && e.clientX <= ext.left + ext.width;
}

export function wireOccupancy() {
  $("occ-window").onchange = () => resetOccupancyView();
  state.occStanding = readStanding();
  syncStanding();
  $("occ-standing").onclick = () => {
    state.occStanding = !state.occStanding;
    try { localStorage.setItem(STANDING_KEY, state.occStanding ? "1" : "0"); } catch { /* private window */ }
    syncStanding();
    renderOccupancy();
  };
  $("occ-now").onclick = () => resetOccupancyView();
  const zoomButton = (factor) => () => {
    moveView((win, now) => zoomAround(win, factor, buttonAnchor(win, now)));
    fetchSoon();
  };
  $("occ-zoom-in").onclick = zoomButton(0.5);
  $("occ-zoom-out").onclick = zoomButton(2);

  const el = $("occ");
  el.addEventListener("wheel", (e) => {
    const ext = trackExtent();
    if (!state.occ || !overTracks(e, ext)) return;
    e.preventDefault();
    if (Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
      // A sideways swipe on a trackpad, or shift and the wheel: a pan.
      const dx = e.deltaMode === 1 ? e.deltaX * 16 : e.deltaX;
      moveView((win) => panByPixels(win, -dx, ext.width));
    } else {
      const f = fractionAt(e.clientX, ext.left, ext.width);
      moveView((win) => zoomAround(win, wheelFactor(e.deltaY, e.deltaMode, e.ctrlKey), f));
    }
    fetchSoon();
  }, { passive: false });

  // Pointers down on the tracks, by id: one is a drag, two are a pinch.
  const down = new Map();
  let dragged = false;
  let last = null;

  const gesture = () => {
    const pts = [...down.values()];
    const ext = trackExtent();
    if (!ext || pts.length === 0) return null;
    if (pts.length === 1) return { x: pts[0].x, dist: 0, ext };
    const [a, b] = pts;
    return { x: (a.x + b.x) / 2, dist: Math.abs(a.x - b.x), ext };
  };

  el.addEventListener("pointerdown", (e) => {
    if (e.pointerType === "mouse" && e.button !== 0) return;
    if (!state.occ || !overTracks(e, trackExtent()) || down.size >= 2) return;
    down.set(e.pointerId, { x: e.clientX, x0: e.clientX });
    last = gesture();
  });

  el.addEventListener("pointermove", (e) => {
    const p = down.get(e.pointerId);
    if (!p) return;
    p.x = e.clientX;
    // A click that wobbles a pixel is still a click on a block.
    if (!state.occGesture) {
      if (down.size < 2 && Math.abs(p.x - p.x0) < 4) return;
      state.occGesture = true;
      dragged = true;
      el.classList.add("panning");
      for (const id of down.keys()) {
        try { el.setPointerCapture(id); } catch { /* already released */ }
      }
    }
    const now = gesture();
    if (!now || !last) { last = now; return; }
    moveView((win) => {
      let next = panByPixels(win, now.x - last.x, now.ext.width);
      if (now.dist > 0 && last.dist > 0) {
        next = zoomAround(next, last.dist / now.dist, fractionAt(now.x, now.ext.left, now.ext.width));
      }
      return next;
    });
    last = now;
  });

  const lift = (e) => {
    if (!down.delete(e.pointerId)) return;
    last = gesture();
    if (down.size > 0) return;
    if (state.occGesture) {
      state.occGesture = false;
      el.classList.remove("panning");
      loadOccupancy();
    }
  };
  el.addEventListener("pointerup", lift);
  el.addEventListener("pointercancel", lift);
  el.addEventListener("lostpointercapture", lift);

  // The click that ends a drag lands on whatever block is under the pointer.
  // It is the end of a gesture, not a request to open that task.
  el.addEventListener("click", (e) => {
    if (!dragged) return;
    dragged = false;
    e.stopPropagation();
    e.preventDefault();
  }, true);
  el.addEventListener("pointerdown", () => { dragged = false; }, true);

  syncControls();
}

/// A task row's util column: a percentage of the time it was asked about,
/// `—` for a window wholly ahead of now, else `idle`. A standing row has its
/// own (`standingUtil`): it never says `idle` for an agent that is up.
function utilisation(r, ahead, elapsed) {
  if (ahead) return "—";
  if (r.busy_seconds > 0) return `${Math.min(100, Math.round((r.busy_seconds / elapsed) * 100))}%`;
  return "idle";
}

export function renderOccupancy() {
  const occ = state.occ;
  if (!occ) return;
  // The daemon's `now` is where the record stops. The line is drawn at the
  // wall clock so it keeps moving between polls instead of sitting still.
  const now = Math.max(new Date(occ.now).getTime(), Date.now());
  const win = resolveWindow(view(), now);
  const { from, to } = win;
  // Open runs are drawn up to now, and a window that ends before now stops
  // them at its edge.
  const end = Math.min(now, to);
  const span = Math.max(1, to - from);
  const pct = (t) => ((new Date(t).getTime() - from) / span) * 100;
  const clamp = (v) => Math.max(0, Math.min(100, v));
  // The track's width, from the chart's own: the label and figure columns are
  // the same custom properties the stylesheet lays the rows out with.
  const host = $("occ");
  const css = typeof getComputedStyle === "function" ? getComputedStyle(host) : null;
  const columns = css ? (parseFloat(css.getPropertyValue("--lab")) || 0) + (parseFloat(css.getPropertyValue("--util")) || 0) : 0;
  const stepMin = fitStep(span, (host.clientWidth || 0) - columns - 32);
  const coarse = stepMin >= 120;

  // Ticks on round clock times, not on the window's ragged edges.
  let ticks = "";
  const shift = -new Date(from).getTimezoneOffset() * 60000;
  for (const t of tickTimes(from, to, stepMin * 60000, shift)) {
    ticks += `<span style="left:${((t - from) / span * 100).toFixed(3)}%">${clockLabel(new Date(t), coarse)}</span>`;
  }

  // Utilisation is the answer's, over the window it was asked for --
  // not whatever the view has been dragged to since.
  const asked = new Date(occ.from).getTime();
  const ahead = asked > now;
  const elapsed = Math.max(1, (Math.min(now, new Date(occ.to).getTime()) - asked) / 1000);
  // Uptime was summed up to the answer's own now; its share is taken over
  // the same stretch, so an agent up all window reads 100%, not 99.
  const answered = Math.max(1, (Math.min(new Date(occ.now).getTime(), new Date(occ.to).getTime()) - asked) / 1000);
  const when = (ms) => new Date(ms).toLocaleString();

  const renderRow = (r, sc) => {
    const parts = [];

    // A standing agent's sessions, one lane each, at the top of the row: the
    // uptime band, the liveness strip on it, and a mark where each stretch
    // ended. Its runs -- other sessions of the same name -- go below.
    sessionsOf(r).forEach((session, i) => {
      const lane = i > 0 ? `--lane:${i};` : "";
      const name = sessionLabel(r, session, i);
      const prefix = name ? `${name} — ` : "";
      const bands = uptimeBands(session, end);
      for (const b of bands) {
        if (!overlaps(b.from, b.to, win)) continue;
        const l = clamp(pct(b.from));
        const w = clamp(pct(b.to)) - l;
        if (w <= 0) continue;
        parts.push(`<div class="up" style="${lane}left:${l.toFixed(3)}%;width:${w.toFixed(3)}%"
          title="${esc(prefix + uptimeNote(b, when, shortSpan, asked))}"></div>`);
      }
      for (const sp of session.spans || []) {
        const l = clamp(pct(sp.from));
        const w = clamp(pct(sp.to || occ.now)) - l;
        if (w <= 0) continue;
        parts.push(`<div class="liv ${esc(sp.status)}" style="${lane}left:${l.toFixed(3)}%;width:${w.toFixed(3)}%"
          title="${esc(prefix)}runtime saw: ${esc(sp.status)}"></div>`);
      }
      for (const m of uptimeMarks(bands)) {
        if (m.at < from || m.at > to) continue;
        parts.push(`<div class="up-end ${esc(m.kind)}" style="${lane}left:${clamp(pct(m.at)).toFixed(3)}%"
          title="${esc(`${prefix}${m.kind} at ${when(m.at)}: ${m.title}`)}"></div>`);
      }
    });

    // Runs of one agent that overlap are stacked, one lane each, as the
    // daemon packed them, below any standing session's lanes.
    const offset = blockOffset(r);
    for (const b of r.blocks) {
      const bEnd = b.to ? new Date(b.to).getTime() : end;
      const l = clamp(pct(b.from));
      const lane = laneStyle(b, offset);
      if (b.estimate_seconds) {
        const expected = new Date(new Date(b.from).getTime() + b.estimate_seconds * 1000);
        const ew = clamp(pct(expected)) - l;
        if (ew > 0) {
          parts.push(`<div class="blk estimate${ew < 6 ? " tiny" : ""}"
            data-task="${esc(b.task_id)}"
            style="${lane}left:${l.toFixed(3)}%;width:${Math.min(Math.max(0.4, ew), 100 - l).toFixed(3)}%"
            title="estimated: ${esc(b.title)} — user estimate ${shortSpan(b.estimate_seconds)}, expected until ${esc(expected.toLocaleString())}">${ew < 6 ? "" : esc(b.title)}</div>`);
        }
      }
      if (!overlaps(new Date(b.from).getTime(), bEnd, win)) continue;
      const w = Math.max(0.25, clamp(pct(b.to || end)) - l);
      const secs = ((b.to ? new Date(b.to) : new Date(end)) - new Date(b.from)) / 1000;
      const waits = blockedStretches(b, end);
      const note = blockedNote(waits, shortSpan);
      parts.push(`<div class="blk run ${esc(b.status)}${w < 6 ? " tiny" : ""}"
        data-task="${esc(b.task_id)}" data-run="${esc(b.run_id)}"
        style="${lane}left:${l.toFixed(3)}%;width:${w.toFixed(3)}%"
        title="${esc(b.title)} — attempt ${b.attempt}, ${esc(b.trigger)}, ${esc(b.status)}, ${shortSpan(secs)}${note ? ` · ${note}` : ""}">${w < 6 ? "" : esc(b.title)}</div>`);
      // The time it spent waiting on a human, laid over the bar in the run's
      // own lane. The bar keeps the colour of how the run ended; this is
      // what it waited on along the way, which the run record forgets.
      for (const s of waits) {
        const sl = clamp(pct(s.from));
        const sw = clamp(pct(s.to)) - sl;
        if (sw <= 0) continue;
        parts.push(`<div class="blk seg blocked" data-task="${esc(b.task_id)}" data-run="${esc(b.run_id)}"
          style="${lane}left:${sl.toFixed(3)}%;width:${Math.max(0.25, sw).toFixed(3)}%"
          title="${esc(b.title)} — blocked ${shortSpan(s.seconds)} waiting for a human"></div>`);
      }
    }

    const planLane = laneStyle({ lane: 0 }, offset);
    for (const p of r.planned) {
      const at = new Date(p.at).getTime();
      if (!overlaps(at, at + (p.estimate_seconds || 0) * 1000, win)) continue;
      const l = clamp(pct(p.at));
      // A task that has never finished gives nothing to measure. Draw a
      // marker and say so, rather than inventing a width.
      const w = p.estimate_seconds ? Math.max(0.4, (p.estimate_seconds * 1000) / span * 100) : 0.5;
      const why = p.user_estimate
        ? "user estimate"
        : (p.samples
          ? `median of ${p.samples} finished run${p.samples === 1 ? "" : "s"}`
          : "no estimate and no finished run to measure");
      parts.push(`<div class="blk plan${p.estimate_seconds ? "" : " noeta"}${w < 6 ? " tiny" : ""}"
        data-task="${esc(p.task_id)}"
        style="${planLane}left:${l.toFixed(3)}%;width:${Math.min(w, 100 - l).toFixed(3)}%"
        title="scheduled: ${esc(p.title)} — ${why}">${w < 6 ? "" : esc(p.title)}</div>`);
    }

    const slots = slotsLabel(r);
    const slotsHtml = slots
      ? `<span class="occ-slots${slots.full ? " full" : ""}" title="${esc(slots.title)}">${esc(slots.text)}</span>`
      : "";
    const standing = standingUtil(r, ahead ? 0 : answered);
    let util;
    if (standing) {
      // Up share and state first; the slots it holds and any runs' share under it.
      const runs = standing.runs !== null
        ? `<span title="runs of ${esc(r.agent)} held it ${standing.runs}% of the window">runs ${standing.runs}%</span>`
        : "";
      const under = [slotsHtml, runs].filter(Boolean).join(" · ");
      // The state is on the label's dot too; a narrow screen keeps only that.
      const head = standing.up
        ? `${esc(standing.up)}<span class="occ-state"> · ${esc(standing.state)}</span>`
        : esc(standing.state);
      util = `<span class="occ-up ${stateClass(r)}" title="${esc(standing.title)}">${head}</span>${under ? `<span class="occ-util2">${under}</span>` : ""}`;
    } else {
      const busy = utilisation(r, ahead, elapsed);
      // Blocked time stays inside busy time (#121 leaves that call open); the
      // share of it spent waiting is marked on the figure, not taken off it.
      const wait = waitingShare(r);
      const shown = wait ? `<span class="occ-wait" title="${esc(wait.title)}">${busy}</span>` : busy;
      const conc = concurrency(r);
      const line = conc
        ? `<span class="occ-conc" title="${esc(conc.title)}">${esc(conc.tag)}</span> ${shown}`
        : shown;
      util = `<span>${line}</span>${slotsHtml ? `<span class="occ-util2">${slotsHtml}</span>` : ""}`;
    }

    const badge = lifetimeBadge(r);
    const label = badge
      ? `<span class="occ-lab std${r.blocks.length || sessionsOf(r).length ? "" : " free"}"
          title="${esc(r.agent)} — ${esc(r.adapter || "no adapter")}, ${esc(r.lifetime)}, ${esc(r.role)}, ${esc(r.state)} now">
          <i class="occ-dot ${stateClass(r)}" aria-label="${esc(r.state)}"></i><b>${agentLink(sc.name, r.agent)}</b><span class="occ-badge ${esc(r.lifetime)}" title="${esc(badge.title)}"><span class="long">${esc(badge.text)}</span><span class="short">${esc(badge.short)}</span></span>
        </span>`
      : `<span class="occ-lab${r.blocks.length ? "" : " free"}"
          title="${esc(r.agent)} — ${esc(r.adapter || "no adapter")}, ${esc(r.lifetime)}, ${esc(r.role)}">
          <b>${agentLink(sc.name, r.agent)}</b> <span class="h">${esc(r.adapter && r.adapter !== r.agent ? r.adapter : r.lifetime)}</span>
        </span>`;

    return `<div class="occ-row${badge ? " std" : ""}"${rowStyle(r)}>
      ${label}
      <span class="occ-track">${parts.join("")}</span>
      <span class="occ-util">${util}</span>
    </div>`;
  };

  // Only the rows are narrowed. The window, its ticks and the now line are the
  // same clock whichever scope is being looked at, so they are left above.
  const standingOnly = !!state.occStanding;
  const body = visibleGroups(occ.scopes, inScope, standingOnly).map(({ scope: sc, standing, task }) => {
    // Rows with nothing in them fold into one line, unless asked for.
    const busy = task.filter((r) => !isQuiet(r));
    const quiet = task.filter(isQuiet);
    const open = shownIdle.has(sc.name);
    const button = `<button type="button" class="occ-idle" data-idle="${esc(sc.name)}" aria-expanded="${open}">${quiet.length} idle agent${quiet.length === 1 ? "" : "s"}</button>`;
    const idle = quiet.length ? button + (open ? quiet.map((r) => renderRow(r, sc)).join("") : "") : "";
    // A scope with standing agents says which rows are which; one without
    // looks the way it always did.
    const rows = (standing.length
      ? `<div class="occ-sub">standing</div>${standing.map((r) => renderRow(r, sc)).join("")}`
        + (busy.length ? `<div class="occ-sub">task agents</div>${busy.map((r) => renderRow(r, sc)).join("")}` : "")
      : busy.map((r) => renderRow(r, sc)).join("")) + idle;
    // Nothing in the window: the scope is one line that opens (#415).
    const still = !standing.length && !busy.length && quiet.length;
    if (still) {
      return `<div class="occ-grp occ-still" title="${relPath(sc.path)}">${scopeLink(sc.name)} ${button}</div>
      ${open ? quiet.map((r) => renderRow(r, sc)).join("") : ""}`;
    }
    return `<div class="occ-grp" title="${relPath(sc.path)}">${scopeLink(sc.name)}</div>
      ${rows || `<div class="occ-row"><span class="occ-lab free">no agents</span><span class="occ-track"></span><span class="occ-util"></span></div>`}`;
  }).join("");

  // Off the window, there is no now line: pinned to an edge it would claim a
  // moment that is not there.
  const nowLeft = ((now - from) / span) * 100;
  const nowLine = nowLeft >= 0 && nowLeft <= 100
    ? `<div class="occ-now" style="left:calc(var(--lab) + (100% - var(--lab) - var(--util)) * ${(nowLeft / 100).toFixed(4)})"><b>now</b></div>`
    : "";
  // An empty chart under a selection is a fact about the scope. Falling through
  // to the instance line would claim something about the daemon that is false.
  const nothing = standingOnly
    ? (state.scope ? `No standing agents in ${esc(scopeLabel())}.` : "This instance has no standing agents.")
    : (state.scope ? `No agents in ${esc(scopeLabel())}.` : "This instance has no configured scopes.");
  const since = occ.liveness_since
    ? `Liveness has been recorded since ${new Date(occ.liveness_since).toLocaleString()}.`
    : `No liveness recorded yet — the strip stays empty until the daemon has seen an agent change state.`;

  const key = (style, label) => `<span><i style="${style}"></i>${label}</span>`;
  // What explains the chart sits behind the "?"; the key for the everyday
  // colours stays under it.
  pageHelp("occupancy", `<p><b>Two kinds of fact.</b> A block is a run: Factory started it and the agent reported back.
    A standing agent's band says its session was there at all, and the thin strip on it is only what the runtime saw
    on the screen, which is a guess about a terminal, not a claim about work. Both come from the liveness record.
    ${esc(since)} herdr keeps no history of its own, so nothing before that exists, and while the daemon is down
    nothing watches a session: a daemon restart reads as a session that went away and came back.</p>
    <p class="occ-legend">${[
      key("background:var(--st-done);box-shadow:inset 0 -3px 0 var(--st-blocked)", "waited on a human"),
      key("border:1px dotted var(--st-running);height:6px", "estimated duration"),
      key("width:3px;background:var(--wait)", "went away, came back"),
      key("width:3px;background:var(--fault)", "gone"),
      key("width:3px;background:var(--ink-2)", "stopped by a person"),
      key("background:var(--st-running);opacity:.6;height:4px", "runtime saw it busy"),
    ].join("")}</p>`);

  host.innerHTML = `
    <div class="occ-axis">${ticks}</div>
    <div class="occ-body">${body || `<div class="empty">${nothing}</div>`}
      ${nowLine}
    </div>
    <div class="occ-legend">${[
      key("background:var(--st-done)", "finished"),
      key("background:var(--st-running)", "running"),
      key("background:var(--st-blocked)", "blocked"),
      key("background:var(--st-failed)", "failed"),
      key("border:1px dashed var(--st-queued);height:6px", "scheduled"),
      key("background:var(--run-wash);box-shadow:inset 0 0 0 1px var(--run)", "session up"),
    ].join("")}</div>`;

  for (const button of host.querySelectorAll?.("[data-idle]") || []) {
    button.onclick = () => {
      const name = button.dataset.idle;
      if (!shownIdle.delete(name)) shownIdle.add(name);
      renderOccupancy();
    };
  }
  for (const el of $("occ").querySelectorAll(".blk[data-run]")) {
    el.onclick = () => openTask(el.dataset.task, el.dataset.run);
  }
  for (const el of $("occ").querySelectorAll(".blk.plan")) {
    el.onclick = () => openTask(el.dataset.task);
  }
  for (const el of $("occ").querySelectorAll(".blk.estimate")) {
    el.onclick = () => openTask(el.dataset.task);
  }
}
