import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

/// An element that keeps what was registered on it, and nothing else of a page.
function element(id) {
  const listeners = {};
  return {
    id, listeners, innerHTML: "", value: "60", dataset: {}, style: {}, hidden: false, clientWidth: 0,
    classList: { toggle() {}, add() {}, remove() {}, contains: () => false },
    setAttribute() {}, appendChild() {}, querySelector: () => null, querySelectorAll: () => [],
    closest(selectors) { return selectors.split(",").some((s) => s.trim() === `#${id}`) ? this : null; },
    addEventListener(type, fn) { (listeners[type] ??= []).push(fn); },
    fire(type, event) { for (const fn of listeners[type] || []) fn({ preventDefault() {}, pointerType: "touch", ...event }); },
  };
}

const els = {};
const page = element("page");
globalThis.document = Object.assign(page, {
  documentElement: { clientWidth: 390, clientHeight: 800, dataset: {} },
  body: { appendChild: (el) => { els[el.id] = el; } },
  createElement: () => element("occ-card"),
  getElementById: (id) => (id === "occ-card" ? els[id] || null : (els[id] ??= element(id))),
});
globalThis.window = element("window");
globalThis.localStorage = { getItem: () => null, setItem() {} };

const { state } = await import("../js/core.js");
const { hideCard, renderOccupancy, wireOccupancy } = await import("../js/occupancy.js");

const now = Date.now();
const iso = (minutes) => new Date(now + minutes * 60000).toISOString();
const block = { run_id: "r1", task_id: "t1", title: "Sort the post", status: "done", trigger: "direct", attempt: 1, from: iso(-20), to: iso(-10), segments: [], estimate_seconds: 900, worked_seconds: 600 };
const row = {
  agent: "helper", adapter: "pi", lifetime: "permanent", role: "worker", state: "ready", track: "full", blocks: [], planned: [],
  sessions: [{ subject: "demo/helper", uptime: [{ from: iso(-50), to: null }], spans: [], blocks: [block], untracked: [] }],
  up_seconds: 3000, busy_seconds: 0, blocked_seconds: 0, working_seconds: 600, tracked_seconds: 600, lanes: 1, live: 0,
};
state.occ = { from: iso(-60), to: iso(15), now: iso(0), scopes: [{ name: "demo", path: "demo", rows: [row] }] };

test("a card opened by a tap is taken away by one beside it, and with the chart", () => {
  wireOccupancy();
  renderOccupancy();
  const key = els.occ.innerHTML.match(/data-card="([^"]+)" tabindex/)?.[1];
  assert.ok(key, "the bar has a card");
  const bar = { dataset: { card: key }, getBoundingClientRect: () => ({ left: 10, bottom: 40, top: 20 }), closest: (s) => (s === "[data-card]" || s.includes("#occ,") ? bar : null) };
  const tap = (target) => { page.fire("pointerdown", { target }); els.occ.fire("pointerdown", { target, pointerId: 1 }); els.occ.fire("click", { target }); };
  tap(bar);
  const card = els["occ-card"];
  assert.equal(card.hidden, false);
  assert.match(card.innerHTML, /Sort the post[\s\S]*Open the task/);
  page.fire("pointerdown", { target: card });
  assert.equal(card.hidden, false, "its own button can be reached");
  page.fire("pointerdown", { target: element("tab-tasks") });
  assert.equal(card.hidden, true);

  tap(bar);
  assert.equal(card.hidden, false);
  hideCard();
  assert.equal(card.hidden, true);
  // Back, or a key: the page itself says that the chart is left.
  const app = readFileSync(new URL("../js/app.js", import.meta.url), "utf8");
  assert.match(app, /occupancy: \{\s*onShow: startOccupancy,\s*onHide: \(\) => \{ stopAgentPoll\(\); hideCard\(\); \}/);
});
