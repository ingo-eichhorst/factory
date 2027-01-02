import test from "node:test";
import assert from "node:assert/strict";

import {
  rowLanes, rowStyle, laneStyle, concurrency, waitingShare, barOf, stateOf, cardOf, untrackedCard, planCard,
  blockLanes, sessionsOf, blockOffset, isStanding, groupRows, visibleGroups, stateClass, lifetimeBadge,
  uptimeBands, uptimeNote, uptimeMarks, standingNow, trackedShare, standingDetail, slotsLabel, sessionLabel,
  untrackedStretches, LEGEND, legendOf, fitsTitle,
  MIN_SPAN, MAX_SPAN, tickStep, tickTimes, liveView, resolveWindow, settle, isPreset, zoomAround, pan,
  panByPixels, wheelFactor, fractionAt, buttonAnchor, windowQuery, overlaps,
} from "../js/occupancy-model.js";

test("a row that never overlapped carries no lane geometry at all", () => {
  // Exactly the markup from before #120: no style on the row, none on a block.
  assert.equal(rowLanes({ lanes: 1 }), 1);
  assert.equal(rowStyle({ lanes: 1 }), "");
  assert.equal(laneStyle({ lane: 0 }), "");
  assert.equal(concurrency({ agent: "sh", live: 1 }), null);
  assert.equal(concurrency({ agent: "sh", live: 0 }), null);
});

test("a payload from a daemon without lanes is one lane", () => {
  assert.equal(rowLanes({}), 1);
  assert.equal(rowStyle({}), "");
  assert.equal(laneStyle({}), "");
  assert.equal(concurrency({ agent: "sh" }), null);
});

test("three concurrent runs stack into three lanes", () => {
  const row = { agent: "builder", lanes: 3, live: 3 };
  assert.equal(rowLanes(row), 3);
  assert.equal(rowStyle(row), ` style="--lanes:3"`);
  assert.deepEqual([0, 1, 2].map((lane) => laneStyle({ lane })), ["", "--lane:1;", "--lane:2;"]);
  assert.deepEqual(concurrency(row), { tag: "×3", title: "3 runs of builder are live at once" });
});

test("garbage in a lane field never becomes a style", () => {
  assert.equal(rowStyle({ lanes: "3;color:red" }), "");
  assert.equal(laneStyle({ lane: "1;color:red" }), "");
  assert.equal(laneStyle({ lane: -1 }), "");
});

// -- a run as a bar (#121, #476) ----------------------------------------------

const T0 = Date.parse("2026-09-25T16:20:39Z");
const iso = (secs) => new Date(T0 + secs * 1000).toISOString();
const span = (secs) => `${Math.round(secs)}s`;
const at = (secs) => T0 + secs * 1000;
const say = { words: span, when: (ms) => `@${(ms - T0) / 1000}` };
const rowsOf = (card) => Object.fromEntries(card.rows);

test("a bar ends where the run did, and an open one at now", () => {
  const run = { from: iso(0), to: iso(60), status: "done" };
  assert.deepEqual(barOf(run, at(90)), { from: at(0), to: at(60), waits: [], passed: null, outline: null });
  assert.equal(barOf({ from: iso(0), status: "running" }, at(90)).to, at(90));
  assert.equal(barOf({ from: iso(95), status: "pending" }, at(90)).to, at(95), "a clock a little behind makes no bar backwards");
});

test("its waits are inside it, whoever waited, and garbage draws nothing", () => {
  const wait = (status, from, to) => ({ status, from: iso(from), ...(to === undefined ? {} : { to: iso(to) }) });
  const ended = { from: iso(0), to: iso(279), status: "done", segments: [wait("blocked", 11, 300), wait("waiting", 2, 5)] };
  assert.deepEqual(barOf(ended, at(999)).waits, [{ from: at(11), to: at(279), open: false }, { from: at(2), to: at(5), open: false }]);
  const open = { from: iso(0), status: "running", segments: [wait("waiting", 5)] };
  assert.deepEqual(barOf(open, at(30)).waits, [{ from: at(5), to: at(30), open: true }]);
  const odd = { from: iso(0), to: iso(10), segments: [null, wait("running", 1, 2), wait("blocked", 5, 5)] };
  assert.deepEqual(barOf(odd, at(20)).waits, []);
});

test("an estimate is an outline ahead of the bar, and a mark on it once it is used up", () => {
  const run = { from: iso(0), status: "running", estimate_seconds: 100 };
  assert.deepEqual(barOf({ ...run, expected_end: iso(100) }, at(40)).outline, { from: at(40), to: at(100) });
  // Between two polls the clock walks past it.
  assert.equal(barOf({ ...run, expected_end: iso(100) }, at(120)).outline, null);
  const late = barOf({ ...run, passed_at: iso(100) }, at(150));
  assert.deepEqual([late.passed, late.outline], [at(100), null]);
  // Its agent gave a new one: both are true then.
  const again = barOf({ ...run, passed_at: iso(100), expected_end: iso(200) }, at(150));
  assert.deepEqual([again.passed, again.outline], [at(100), { from: at(150), to: at(200) }]);
  const done = barOf({ ...run, to: iso(130), status: "done", passed_at: iso(100), expected_end: iso(200) }, at(150));
  assert.deepEqual([done.passed, done.outline], [at(100), null], "nothing is expected of one that ended");
});

test("waiting for a person is one state, however the run says it", () => {
  const waiting = { status: "running", from: iso(0), segments: [{ status: "waiting", from: iso(5) }] };
  assert.equal(stateOf(waiting), "waits");
  assert.equal(stateOf({ status: "blocked", from: iso(0) }), "waits");
  assert.equal(stateOf({ ...waiting, segments: [{ status: "waiting", from: iso(5), to: iso(9) }] }), "running", "it was answered");
  assert.equal(stateOf({ ...waiting, to: iso(20), status: "cancelled" }), "cancelled", "it ended while it waited");
  assert.equal(stateOf({ status: "pending", from: iso(0) }), "pending");
});

test("the card of a standing agent's own task says what was worked, not what passed", () => {
  const own = { title: "Sort the post", trigger: "direct", from: iso(0), status: "running", estimate_seconds: 60, worked_seconds: 40,
    segments: [{ status: "waiting", from: iso(20), to: iso(50) }, { status: "waiting", from: iso(70) }], expected_end: iso(110), attempt: 1 };
  const card = cardOf(own, "helper", at(90), say);
  assert.equal(card.sub, "helper · from the chat · waits for you");
  assert.deepEqual(rowsOf(card), { Worked: "40s, estimated 60s", "Expected end": "@110, if it goes on now", "Waited for you": "50s", Time: "since @0" });
  const left = cardOf({ ...own, segments: [], idle_since: iso(30) }, "helper", at(90), say);
  assert.match(left.sub, /open, and nobody has worked on it since @30$/);
  const ended = cardOf({ ...own, to: iso(100), status: "done", result: "Three letters are left.", expected_end: undefined }, "helper", at(200), say);
  assert.deepEqual(rowsOf(ended), { Worked: "40s, estimated 60s", "Waited for you": "60s", Time: "@0 – @100", Result: "Three letters are left." });
});

test("the card of a task agent's run says how long it took, and makes nothing up", () => {
  const run = { title: "Build", trigger: "schedule", from: iso(0), status: "running", attempt: 2 };
  assert.deepEqual(rowsOf(cardOf(run, "sh", at(30), say)), { "So far": "30s", Time: "since @0", Attempt: "2" }, "no estimate, no claim about one");
  const late = { ...run, estimate_seconds: 20, passed_at: iso(20), attempt: 1 };
  assert.equal(rowsOf(cardOf(late, "sh", at(30), say))["So far"], "30s, estimated 20s, which is used up");
  const failed = cardOf({ ...late, to: iso(25), status: "failed", result: "no disk" }, "sh", at(30), say);
  assert.deepEqual(rowsOf(failed), { Took: "25s, estimated 20s", Time: "@0 – @25", Reason: "no disk" });
  assert.equal(failed.sub, "sh · on schedule · failed");
});

test("work without a task and a schedule's promise have cards of their own", () => {
  const session = { untracked: [{ from: iso(0), to: iso(150) }, { from: iso(200) }, { from: iso(9), to: iso(9) }] };
  const free = untrackedStretches(session, at(330));
  assert.deepEqual(free, [{ from: at(0), to: at(150), open: false }, { from: at(200), to: at(330), open: true }]);
  assert.deepEqual(untrackedStretches({}, at(1)), []);
  assert.deepEqual(rowsOf(untrackedCard(free[1], "helper", say)), { Time: "@200 – now", Worked: "130s" });
  const plan = { title: "Sweep", at: iso(60), estimate_seconds: 30, estimate_reason: "from 9 runs of its own" };
  assert.deepEqual(rowsOf(planCard(plan, "sh", say)), { Starts: "@60", Estimated: "30s (from 9 runs of its own)" });
  assert.equal(rowsOf(planCard({ ...plan, user_estimate: true }, "sh", say)).Estimated, "30s");
  assert.deepEqual(rowsOf(planCard({ title: "x", at: iso(60) }, "sh", say)), { Starts: "@60" });
});

test("the legend names what was drawn and nothing else", () => {
  assert.deepEqual(legendOf(new Set(["passed", "running"])).map(([kind]) => kind), ["running", "passed"]);
  assert.deepEqual(legendOf(new Set()), []);
  assert.equal(new Set(LEGEND.map(([kind]) => kind)).size, LEGEND.length);
  assert.deepEqual([fitsTitle(20), fitsTitle(80)], [false, true]);
});

test("the waiting share is of busy time, and absent without a wait", () => {
  assert.equal(waitingShare({ busy_seconds: 279 }), null);
  assert.equal(waitingShare({ busy_seconds: 279, blocked_seconds: 0 }), null);
  assert.equal(waitingShare({ busy_seconds: 0, blocked_seconds: 5 }), null);
  assert.deepEqual(waitingShare({ busy_seconds: 279, blocked_seconds: 268 }), {
    pct: 96, title: "96% of the busy time was spent blocked, waiting for a human",
  });
});

const MIN = 60000;
const HOUR = 60 * MIN;
const NOW = Date.UTC(2026, 8, 25, 12, 0, 0);

test("the preset is the daemon's default window: minutes back, a quarter ahead", () => {
  const view = liveView(720);
  assert.deepEqual(resolveWindow(view, NOW), { from: NOW - 12 * HOUR, to: NOW + 3 * HOUR });
  assert.equal(isPreset(view, 720), true);
  assert.equal(isPreset(view, 60), false, "a different preset is somewhere to go back to");
  assert.deepEqual(resolveWindow(liveView(1), NOW), { from: NOW - MIN, to: NOW + MIN }, "never nothing ahead");
});

test("a live view follows the clock; a fixed one stays where it was put", () => {
  const live = liveView(60);
  const later = NOW + 10 * MIN;
  assert.deepEqual(resolveWindow(live, later), { from: later - HOUR, to: later + 15 * MIN });
  const fixed = { live: false, from: NOW - 5 * HOUR, to: NOW - 4 * HOUR };
  assert.deepEqual(resolveWindow(fixed, later), { from: fixed.from, to: fixed.to });
});

test("a window with now in it settles live, one without settles fixed", () => {
  const across = { from: NOW - 2 * HOUR, to: NOW + HOUR };
  assert.deepEqual(settle(across, NOW), { live: true, before: 2 * HOUR, after: HOUR });
  const past = { from: NOW - 3 * HOUR, to: NOW - HOUR };
  assert.deepEqual(settle(past, NOW), { live: false, ...past });
  const future = { from: NOW + HOUR, to: NOW + 3 * HOUR };
  assert.deepEqual(settle(future, NOW), { live: false, ...future });
  // Settling the preset changes nothing, so a poll never nudges it.
  const preset = liveView(720);
  assert.deepEqual(settle(resolveWindow(preset, NOW), NOW), preset);
  // A fixed future window the clock walks into starts following.
  assert.equal(settle(resolveWindow({ live: false, ...future }, NOW + 2 * HOUR), NOW + 2 * HOUR).live, true);
});

test("zooming keeps the point under the cursor where it was", () => {
  const win = { from: 0, to: 10 * HOUR };
  for (const fraction of [0, 0.25, 0.5, 0.9, 1]) {
    for (const factor of [0.5, 2, 1.3]) {
      const anchor = win.from + fraction * (win.to - win.from);
      const z = zoomAround(win, factor, fraction);
      assert.equal(z.to - z.from, (win.to - win.from) * factor);
      assert.ok(Math.abs(z.from + fraction * (z.to - z.from) - anchor) < 1e-6, `${fraction} × ${factor}`);
    }
  }
});

test("zoom is clamped to the daemon's bounds, on both ends", () => {
  const win = { from: NOW - HOUR, to: NOW };
  const tight = zoomAround(win, 0.001, 0.5);
  assert.equal(tight.to - tight.from, MIN_SPAN);
  assert.equal((tight.from + tight.to) / 2, NOW - HOUR / 2, "clamped around the same point");
  const wide = zoomAround(win, 1e6, 1);
  assert.equal(wide.to - wide.from, MAX_SPAN);
  assert.equal(wide.to, NOW, "the right edge is the anchor, so it stays");
  // An anchor off the ends is held to them rather than flinging the window.
  assert.deepEqual(zoomAround(win, 2, 7), zoomAround(win, 2, 1));
  assert.deepEqual(zoomAround(win, 2, NaN), zoomAround(win, 2, 0.5));
});

test("a pan moves both edges and never the width", () => {
  const win = { from: NOW - HOUR, to: NOW };
  assert.deepEqual(pan(win, -30 * MIN), { from: NOW - 90 * MIN, to: NOW - 30 * MIN });
  // Dragging right by a quarter of the track shows a quarter of the window earlier.
  assert.deepEqual(panByPixels(win, 250, 1000), { from: NOW - 75 * MIN, to: NOW - 15 * MIN });
  assert.deepEqual(panByPixels(win, -500, 1000), { from: NOW - 30 * MIN, to: NOW + 30 * MIN });
  assert.equal(panByPixels(win, 100, 0), win, "a track with no width moves nothing");
});

test("a live window dragged off now becomes fixed, and zoomed around now stays live", () => {
  const live = liveView(60);
  const dragged = settle(panByPixels(resolveWindow(live, NOW), 1000, 800), NOW);
  assert.equal(dragged.live, false, "the whole hour and a quarter behind: now is off the right edge");
  const nudged = settle(panByPixels(resolveWindow(live, NOW), 100, 1000), NOW);
  assert.equal(nudged.live, true, "a small drag still has now in it, so it keeps following");
  assert.equal(nudged.before + nudged.after, 75 * MIN);
  const win = resolveWindow(live, NOW);
  const zoomed = settle(zoomAround(win, 0.5, buttonAnchor(win, NOW)), NOW);
  assert.equal(zoomed.live, true);
  assert.equal(zoomed.before, 30 * MIN);
  assert.equal(buttonAnchor({ from: NOW - 2 * HOUR, to: NOW - HOUR }, NOW), 0.5, "off-window: the middle");
});

test("a wheel zooms by its delta, a pinch more strongly, and one event only so far", () => {
  assert.ok(wheelFactor(100) > 1, "down is out");
  assert.ok(wheelFactor(-100) < 1, "up is in");
  assert.equal(wheelFactor(0), 1);
  assert.ok(Math.abs(wheelFactor(100) * wheelFactor(-100) - 1) < 1e-9, "in and out again is where it started");
  assert.ok(wheelFactor(10, 0, true) > wheelFactor(10, 0, false));
  assert.equal(wheelFactor(3, 1), wheelFactor(48, 0), "lines are sixteen pixels");
  assert.equal(wheelFactor(1e5), 2);
  assert.equal(wheelFactor(-1e5), 0.5);
});

test("the cursor's fraction is clamped to the track", () => {
  assert.equal(fractionAt(150, 100, 200), 0.25);
  assert.equal(fractionAt(50, 100, 200), 0);
  assert.equal(fractionAt(400, 100, 200), 1);
  assert.equal(fractionAt(150, 100, 0), 0.5);
});

test("the query sends both edges in UTC, with nothing a query string would mangle", () => {
  const q = windowQuery({ from: NOW - HOUR, to: NOW + 0.4 });
  assert.equal(q, "from=2026-09-25T11%3A00%3A00.000Z&to=2026-09-25T12%3A00%3A00.000Z");
  assert.ok(!q.includes("+"));
});

test("ticks get finer as the window narrows and coarser as it widens", () => {
  assert.equal(tickStep(5 * MIN), 1);
  assert.equal(tickStep(30 * MIN), 5);
  assert.equal(tickStep(HOUR), 15, "the one-hour preset is ticked as it was");
  assert.equal(tickStep(12 * HOUR), 60);
  assert.equal(tickStep(7 * 24 * HOUR), 1440, "so is the seven-day one");
  assert.equal(tickStep(30 * 24 * HOUR), 2880);
  for (const span of [5 * MIN, HOUR, 24 * HOUR, 30 * 24 * HOUR]) {
    const ticks = span / (tickStep(span) * MIN);
    assert.ok(ticks >= 3 && ticks <= 24, `${span / MIN} minutes gives ${ticks} ticks`);
  }
});

test("only what reaches into the window is drawn", () => {
  const win = { from: 100, to: 200 };
  assert.equal(overlaps(50, 99, win), false);
  assert.equal(overlaps(50, 100, win), true);
  assert.equal(overlaps(150, 160, win), true);
  assert.equal(overlaps(200, 300, win), true);
  assert.equal(overlaps(201, 300, win), false);
});

test("ticks fall on round times of the local clock, not of UTC", () => {
  const day = 24 * HOUR;
  const from = Date.UTC(2026, 8, 24, 12);
  const to = Date.UTC(2026, 8, 27, 12);
  assert.deepEqual(tickTimes(from, to, day), [Date.UTC(2026, 8, 25), Date.UTC(2026, 8, 26), Date.UTC(2026, 8, 27)]);
  // Two hours ahead of UTC: local midnight is 22:00 UTC the day before.
  assert.deepEqual(tickTimes(from, to, day, 2 * HOUR), [
    Date.UTC(2026, 8, 24, 22), Date.UTC(2026, 8, 25, 22), Date.UTC(2026, 8, 26, 22),
  ]);
  // A tick exactly on an edge is kept; an hourly step is the same either way.
  assert.deepEqual(tickTimes(NOW, NOW + 2 * HOUR, HOUR, 2 * HOUR), [NOW, NOW + HOUR, NOW + 2 * HOUR]);
  // Five-and-a-half hours ahead (India): hourly ticks land on the half hour in UTC.
  assert.equal(tickTimes(NOW, NOW + 2 * HOUR, HOUR, 5.5 * HOUR)[0], NOW + 30 * MIN);
});

// -- standing agents (#331) ---------------------------------------------------

const UP_HOUR = 3600;
const standingRow = (extra = {}) => ({
  agent: "business-factory-claude", adapter: "claude-code", lifetime: "permanent", role: "worker", state: "ready",
  blocks: [], planned: [], busy_seconds: 0, blocked_seconds: 0, lanes: 1, live: 0,
  sessions: [{ subject: "company/business-factory-claude", uptime: [{ from: iso(-7200) }], spans: [] }],
  up_seconds: UP_HOUR, slots: { in_use: 1, max: 5 },
  ...extra,
});
const taskRow = (agent, extra = {}) => ({
  agent, adapter: "codex", lifetime: "task", role: "worker", state: "task",
  blocks: [], planned: [], busy_seconds: 0, blocked_seconds: 0, lanes: 1, live: 0, ...extra,
});

test("a standing agent says what it does now, and a wait comes first", () => {
  const sessions = (...doing) => ({ sessions: doing.map((d, i) => ({ subject: `s/a#${i + 1}`, uptime: [], spans: [], ...(d ? { doing: d } : {}) })) });
  const said = (extra) => { const { text, short, tone } = standingNow(standingRow(extra)); return [text, short, tone]; };
  assert.deepEqual(said({}), ["ready", "ready", "ready"]);
  assert.deepEqual(said(sessions("working")), ["working", "working", "working"]);
  assert.deepEqual(said(sessions("working", "working", null)), ["2 working", "2 working", "working"]);
  assert.deepEqual(said(sessions("waiting")), ["waits for you", "waits", "waits"]);
  assert.deepEqual(said(sessions("waiting", "working")), ["waits for you", "waits", "waits"]);
  assert.equal(standingNow(standingRow(sessions("waiting", "working"))).title, "2 sessions: 1 waiting for you, 1 working");
  assert.deepEqual(said({ ...sessions("working"), state: "gone" }), ["gone", "gone", "gone"], "what is not up does nothing");
  assert.equal(standingNow(taskRow("codex")), null, "a task row keeps its busy share");
});

test("under it is how much of its work belongs to a task, or why there is no such figure", () => {
  const share = (extra) => trackedShare(standingRow({ track: "full", ...extra }), span);
  assert.equal(share({}), null, "it did not work in this window");
  const some = share({ working_seconds: 300, tracked_seconds: 200 });
  assert.deepEqual([some.pct, some.text, some.title], [67, "67% tracked", "200s of the 300s it worked in this window belong to a task."]);
  assert.match(share({ working_seconds: 300, track: "times" }).title, /no titles and no texts/);
  assert.equal(share({ working_seconds: 300, track: "off" }).text, "not tracked");
  assert.match(share({ working_seconds: 300, track: "unable" }).title, /claude-code cannot tell Factory/);
  assert.equal(trackedShare(taskRow("codex"), span), null);
});

test("how long it was up, its own runs and its slots are behind that", () => {
  assert.equal(standingDetail(standingRow({ busy_seconds: 720, up_seconds: 1800 }), UP_HOUR),
    "up 50% of the window; its task runs held it 20% of the window; holds 1 of its 5 sessions (max_sessions), as admission counts them");
  assert.match(standingDetail(standingRow({ up_seconds: 0 }), UP_HOUR), /^no uptime recorded in this window/);
  assert.match(standingDetail(standingRow(), 0), /^holds 1/, "a window wholly ahead has no share");
});

test("permanent and temporary rows are marked; a task row is not", () => {
  assert.equal(isStanding(standingRow()), true);
  assert.equal(isStanding(standingRow({ lifetime: "temporary" })), true);
  assert.equal(isStanding(taskRow("codex")), false);
  assert.equal(lifetimeBadge(standingRow()).text, "permanent");
  assert.equal(lifetimeBadge(standingRow()).short, "perm");
  assert.equal(lifetimeBadge(standingRow({ lifetime: "temporary" })).text, "temporary");
  assert.equal(lifetimeBadge(standingRow({ lifetime: "temporary" })).short, "temp");
  assert.equal(lifetimeBadge(taskRow("codex")), null);
});

test("the state dot is one of a standing agent's four states, and nothing else", () => {
  assert.deepEqual(["ready", "starting", "gone", "stopped"].map((state) => stateClass(standingRow({ state }))),
    ["ready", "starting", "gone", "stopped"]);
  assert.equal(stateClass(taskRow("codex")), "");
  assert.equal(stateClass(standingRow({ state: "ready\" onclick=\"x" })), "");
});

test("the slots a row holds read like factory status", () => {
  assert.deepEqual(slotsLabel(standingRow()), {
    text: "1/5", title: "holds 1 of its 5 sessions (max_sessions), as admission counts them", full: false,
  });
  // Two runs of the same name beside the standing session.
  assert.equal(slotsLabel(standingRow({ slots: { in_use: 3, max: 5 } })).text, "3/5");
  assert.equal(slotsLabel(standingRow({ slots: { in_use: 5, max: 5 } })).full, true);
  assert.equal(slotsLabel(standingRow({ slots: { in_use: 1 } })).text, "1 slot", "no cap");
  assert.equal(slotsLabel(standingRow({ slots: { in_use: 0 }, state: "stopped" })).text, "0 slots");
  assert.equal(slotsLabel(standingRow({ slots: { in_use: 0, max: 5 }, state: "stopped" })).text, "0/5");
  assert.equal(slotsLabel(taskRow("codex", { slots: { in_use: 0, max: 2 } })), null, "a task agent holding nothing");
  assert.equal(slotsLabel(taskRow("codex", { slots: { in_use: 2, max: 2 } })).text, "2/2");
  assert.equal(slotsLabel(standingRow({ slots: undefined })), null, "an older daemon");
});

test("standing rows come first, and the filter keeps only them with the scope selection", () => {
  const scopes = [
    { name: "company", path: ".", rows: [taskRow("codex"), standingRow(), taskRow("pi")] },
    { name: "projects/x", path: "projects/x", rows: [taskRow("shell")] },
    { name: "projects/y", path: "projects/y", rows: [standingRow({ agent: "finance-assistant" })] },
  ];
  const names = (groups) => groups.map((g) => [g.scope.name, g.standing.map((r) => r.agent), g.task.map((r) => r.agent)]);
  assert.deepEqual(names(visibleGroups(scopes, null, false)), [
    ["company", ["business-factory-claude"], ["codex", "pi"]],
    ["projects/x", [], ["shell"]],
    ["projects/y", ["finance-assistant"], []],
  ]);
  assert.deepEqual(names(visibleGroups(scopes, null, true)), [
    ["company", ["business-factory-claude"], []],
    ["projects/y", ["finance-assistant"], []],
  ], "a scope with no standing agent is left out");
  const onlyX = (name) => name === "projects/x";
  assert.deepEqual(names(visibleGroups(scopes, onlyX, false)), [["projects/x", [], ["shell"]]]);
  assert.deepEqual(visibleGroups(scopes, onlyX, true), [], "the selection has none");
  assert.deepEqual(groupRows(undefined), { standing: [], task: [] });
});

test("two standing sessions of one agent are two lanes, its runs below them", () => {
  const two = standingRow({
    sessions: [
      { subject: "company/business-factory-claude", uptime: [{ from: iso(0) }], spans: [] },
      { subject: "company/business-factory-claude#2", uptime: [{ from: iso(60) }], spans: [] },
    ],
  });
  assert.equal(sessionsOf(two).length, 2);
  assert.equal(rowLanes(two), 2, "no run: the sessions are the whole row");
  assert.equal(rowStyle(two), ` style="--lanes:2"`);
  assert.equal(sessionLabel(two, two.sessions[1], 1), "business-factory-claude#2");
  assert.equal(sessionLabel(standingRow(), standingRow().sessions[0], 0), "", "one session needs no name");

  const busy = { ...two, blocks: [{ lane: 0 }, { lane: 1 }], lanes: 2 };
  assert.equal(blockOffset(busy), 2);
  assert.equal(rowLanes(busy), 4);
  assert.deepEqual(busy.blocks.map((b) => laneStyle(b, blockOffset(busy))), ["--lane:2;", "--lane:3;"]);
  // A plan on a standing row sits in the first lane under its sessions.
  assert.equal(rowLanes({ ...standingRow(), planned: [{}] }), 2);
  assert.equal(laneStyle({ lane: 0 }, 1), "--lane:1;");
});

test("a row without sessions keeps the geometry it always had", () => {
  assert.equal(blockLanes({ lanes: 3 }), 3);
  assert.equal(rowLanes(taskRow("codex", { lanes: 3 })), 3);
  assert.equal(rowLanes(standingRow({ sessions: [] })), 1);
  assert.equal(blockOffset(taskRow("codex")), 0);
  assert.equal(laneStyle({ lane: 1 }, 0), "--lane:1;");
  assert.equal(laneStyle({ lane: 0 }, "2;color:red"), "", "garbage in an offset never becomes a style");
});

test("uptime is drawn as bands that end where the record says, open ones at now", () => {
  const now = T0 + 3600e3;
  const session = {
    uptime: [
      { from: iso(0), to: iso(600), ended: "restarted" },
      { from: iso(660), to: iso(1200), ended: "stopped" },
      { from: iso(1500) },
      { from: iso(1600), to: iso(1600), ended: "gone" },
    ],
  };
  const bands = uptimeBands(session, now);
  assert.deepEqual(bands, [
    { from: T0, to: T0 + 600e3, ended: "restarted" },
    { from: T0 + 660e3, to: T0 + 1200e3, ended: "stopped" },
    { from: T0 + 1500e3, to: now, ended: null },
  ], "a stretch that held nothing is not drawn");
  assert.deepEqual(uptimeMarks(bands).map((m) => [m.at, m.kind]), [[T0 + 600e3, "restarted"], [T0 + 1200e3, "stopped"]]);
  assert.equal(uptimeMarks(bands)[1].title, "stopped by a person");
  const when = (ms) => `@${(ms - T0) / 1000}`;
  assert.equal(uptimeNote(bands[0], when, span), "up @0 – @600 (600s), then went away and came back up");
  assert.equal(uptimeNote(bands[2], when, span), "up since @1500 (2100s), and up now");
  // Opened at the window's edge: it was up before it.
  assert.equal(uptimeNote(bands[0], when, span, T0), "up from before this window – @600 (600s of it in view), then went away and came back up");
  assert.equal(uptimeNote(bands[2], when, span, T0 + 1500e3), "up since before this window (2100s of it in view), and up now");
  assert.deepEqual(uptimeBands({}, now), [], "an older daemon sends none");
});
