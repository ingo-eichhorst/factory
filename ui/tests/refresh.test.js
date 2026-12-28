// The guard every tab's event-driven refetch goes through (`js/refresh.js`),
// and the whole page under a burst of events: the page is booted for real, on
// a document that answers everything and a socket and `fetch` of the test's own.

import { beforeEach, mock, test } from "node:test";
import assert from "node:assert/strict";
import { state } from "../js/core.js";
import { refresher, REFRESH_MS } from "../js/refresh.js";

/// An element that has every property, every method and no children.
function element() {
  const own = Object.create(null);
  const node = new Proxy(function () {}, {
    get(_, key) {
      if (key in own) return own[key];
      if (key === Symbol.iterator) return () => [][Symbol.iterator]();
      if (key === Symbol.toPrimitive) return () => "";
      if (key === "then") return undefined;
      if (key === "length" || key.toString().endsWith("Width") || key.toString().endsWith("Height")) return 0;
      if (key === "querySelectorAll") return () => [];
      return (own[key] = element());
    },
    set(_, key, value) { own[key] = value; return true; },
    has: () => true,
    apply: () => element(),
  });
  return node;
}

const settle = async () => { for (let i = 0; i < 50; i++) await Promise.resolve(); };

const elements = new Map();
const listeners = new Map();
let socket = null;
let fetched = [];
let pending = [];
let slow = false;

globalThis.document = Object.assign(Object.create(null), {
  hidden: false,
  documentElement: element(),
  body: element(),
  activeElement: null,
  getElementById(id) { if (!elements.has(id)) elements.set(id, element()); return elements.get(id); },
  querySelector: () => element(),
  querySelectorAll: () => [],
  createElement: () => element(),
  createElementNS: () => element(),
  addEventListener: (type, fn) => listeners.set(type, [...(listeners.get(type) || []), fn]),
  removeEventListener() {},
  dispatchEvent() {},
});
globalThis.window = globalThis;
globalThis.addEventListener = () => {};
globalThis.removeEventListener = () => {};
globalThis.location = { protocol: "http:", host: "test", hash: "#all/occupancy", pathname: "/", search: "" };
globalThis.history = { replaceState() {}, pushState() {}, state: null };
globalThis.localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
globalThis.requestAnimationFrame = () => 0;
globalThis.cancelAnimationFrame = () => {};
globalThis.matchMedia = () => ({ matches: false, addEventListener() {} });
globalThis.getComputedStyle = () => ({ getPropertyValue: () => "" });
for (const name of ["ResizeObserver", "IntersectionObserver", "MutationObserver"]) {
  globalThis[name] = class { observe() {} disconnect() {} unobserve() {} };
}
globalThis.WebSocket = class { constructor() { socket = this; } };
globalThis.fetch = (path) => {
  fetched.push(path.split("?")[0]);
  const answer = { json: async () => ({ status: "ok", data: answers(path) }) };
  return slow ? new Promise((resolve) => pending.push(() => resolve(answer))) : Promise.resolve(answer);
};

function answers(path) {
  if (path.startsWith("/api/occupancy")) {
    return { occupancy: { from: new Date(0).toISOString(), to: new Date(1).toISOString(), scopes: [], lanes: [], agents: [], runs: [] } };
  }
  if (path.startsWith("/api/status")) return { status: { instance: "test", root: "/" } };
  return { scopes: [], roles: [], available: [], tasks: [] };
}

const count = (path) => fetched.filter((p) => p === path).length;
const say = (event) => socket.onmessage({ data: JSON.stringify({ status: "ok", data: { kind: "event", event } }) });
const run = { id: "r1", task_id: "t1", status: "running" };

mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: Date.parse("2026-12-28T00:00:00Z") });
// A view this bare document cannot draw is not what is under test.
mock.method(console, "warn", () => {});
await import("../js/app.js");
await settle();

beforeEach(async () => {
  slow = false;
  document.hidden = false;
  for (const answer of pending.splice(0)) answer();
  await settle();
  mock.timers.tick(5000);
  await settle();
  fetched = [];
});

test("the page came up on the Occupancy tab, listening", () => {
  assert.equal(state.tab, "occupancy");
  assert.ok(socket?.onmessage);
});

test("a burst of run events is one refetch of the occupancy chart", async () => {
  for (let i = 0; i < 860; i++) say({ type: "run_updated", run });
  mock.timers.tick(5000);
  await settle();
  assert.equal(count("/api/occupancy"), 1);
  assert.equal(count("/api/agents"), 0, "no agent is open");
});

test("with an agent open over the chart, the same burst is one read of the agents too", async (t) => {
  state.layer = { kind: "agent", args: () => [] };
  t.after(() => { state.layer = null; });
  for (let i = 0; i < 860; i++) say({ type: "run_updated", run });
  mock.timers.tick(5000);
  await settle();
  assert.equal(count("/api/occupancy"), 1);
  assert.equal(count("/api/agents"), 1);
});

test("no second read of the chart while one is still being answered", async () => {
  slow = true;
  for (let second = 0; second < 60; second++) {
    say({ type: "run_updated", run });
    mock.timers.tick(1000);
    await settle();
  }
  assert.equal(count("/api/occupancy"), 1);
  slow = false;
  pending.shift()();
  await settle();
  mock.timers.tick(5000);
  await settle();
  assert.equal(count("/api/occupancy"), 2, "what happened meanwhile is read once, afterwards");
});

test("an agent being busy does not refetch the chart", async () => {
  // Under the chart's own ten-second poll.
  for (let i = 0; i < 100; i++) say({ type: "agent_activity", subject: "a/b", scope: "a", agent: "b", status: "working" });
  mock.timers.tick(1500);
  await settle();
  assert.equal(count("/api/occupancy"), 0);
});

test("a hidden page reads nothing, and catches up once when it is seen again", async () => {
  document.hidden = true;
  for (let second = 0; second < 60; second++) {
    say({ type: "run_updated", run });
    mock.timers.tick(1000);
    await settle();
  }
  assert.equal(count("/api/occupancy"), 0);
  document.hidden = false;
  for (const fn of listeners.get("visibilitychange")) fn();
  mock.timers.tick(5000);
  await settle();
  assert.equal(count("/api/occupancy"), 1);
});

test("a steady stream still refreshes, once per interval", async () => {
  let loads = 0;
  const view = refresher(async () => { loads += 1; }, { wanted: () => true });
  for (let ms = 0; ms < REFRESH_MS * 4; ms += 100) {
    view.soon();
    mock.timers.tick(100);
    await settle();
  }
  assert.equal(loads, 4);
});

test("a view that is not on screen is not read, even one left during the wait", async () => {
  let loads = 0;
  let shown = false;
  const view = refresher(async () => { loads += 1; }, { wanted: () => shown });
  view.soon();
  mock.timers.tick(REFRESH_MS);
  shown = true;
  view.soon();
  shown = false;
  mock.timers.tick(REFRESH_MS);
  await settle();
  assert.equal(loads, 0);
});

test("opening a view loads it at once, and a load that fails does not stop the next", async () => {
  let loads = 0;
  const view = refresher(async () => { loads += 1; throw new Error("no"); }, { wanted: () => true });
  await view.now();
  assert.equal(loads, 1);
  view.soon();
  mock.timers.tick(REFRESH_MS);
  await settle();
  assert.equal(loads, 2);
});
