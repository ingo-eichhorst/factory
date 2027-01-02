//! Agent observation (#468), over made-up sessions.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { state } from "../js/core.js";
import {
  claimsText, costCell, countsText, modelCell, quotaCell, sandboxCell, sources, spanText, stateCell, tokensCell, touchesSessions,
} from "../js/observation-model.js";

globalThis.document = { addEventListener() {}, getElementById: () => null };
const { liveRow, loadObservation, observationHTML, unassignedRow } = await import("../js/observation.js");

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const AT = "2027-01-02T10:00:00Z";
const LIVE = {
  runtime: "herdr", handle: "w1:p1", scope: "demo", agent: "builder", run: "0123456789", task: "t1", task_title: "Sort the shelves",
  owner_from: "record", harness: "claude", state: "blocked", reason: "permission_prompt", since: { at: "2027-01-02T09:55:00Z" },
  models: ["m-large"], tokens: 61000, cost_usd: 1.5, at_least: ["cost"], quota_used_percent: 41.6, sandboxed: true,
  from: { state: "irrlicht", cost: "irrlicht", quota: "irrlicht", tokens: "usage.fixture", model: "usage.fixture" },
};
const BY_HAND = {
  runtime: "herdr", handle: "w2:p1", harness: "codex", folder: "/work/<shelf>", state: "idle", since: { at: "2027-01-02T08:40:00Z", at_least: true },
  from: { state: "herdr" }, unknown: { cost: "no usage plugin is linked", model: "no usage plugin is linked" },
  claims: { system: "factory", scope: "demo", agent: "gone", run: "abcdef0123" },
};
const REPORT = { at: AT, observer: "herdr", live: [LIVE], unassigned: [BY_HAND], missing: [{ what: "hints", why: "No session carries <labels>." }] };
const words = (html) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();

test("the tab is in Environment, has its own view and is served", () => {
  const page = read("../index.html");
  assert.match(page, /id="tab-observation"[^>]*>Agent observation<\/button>/);
  assert.match(page, /id="view-observation"/);
  assert.match(read("../js/app.js"), /env: \[[^\]]*"observation"\]/);
  const served = read("../../crates/factory-daemon/src/ui.rs");
  for (const file of ["observation.js", "observation-model.js", "agent-access-model.js"]) assert.ok(served.includes(`"js/${file}"`), file);
});

test("a live row names agent, run, state with its reason and time, and who said each figure", () => {
  state.scopes = [{ name: "demo", path: "demo", agents: [{ name: "builder" }] }];
  const text = words(liveRow(LIVE, AT));
  for (const part of ["builder", "demo", "Sort the shelves", "run 01234567", "waiting for an answer", "permission_prompt · for 5m",
    "m-large", "61.0k", "≥ $1.50", "42% used", "sandbox", "irrlicht: state, cost, quota", "usage.fixture: model, tokens"]) {
    assert.ok(text.includes(part), `${part} in: ${text}`);
  }
  assert.match(liveRow(LIVE, AT), /<a class="ref"[^>]*data-layer="[^"]*agent/, "the agent is a link");
  assert.match(liveRow(LIVE, AT), /<a class="ref"[^>]*data-layer="[^"]*task/, "and so is its run");
  assert.ok(!text.includes("by its label"));
  const hint = words(liveRow({ ...LIVE, owner_from: "label", task: undefined, sandboxed: undefined, instance: 2 }, AT));
  assert.ok(hint.includes("builder #2") && hint.includes("by its label only"), hint);
});

test("an unassigned row has its folder, what its labels claim, and no markup of its own", () => {
  const html = unassignedRow(BY_HAND, AT);
  assert.ok(!html.includes("<shelf>"));
  const text = words(html);
  for (const part of ["codex", "w2:p1", "/work/&lt;shelf&gt;", "says: factory · demo/gone · run abcdef01", "idle", "for at least 1h 20m"]) {
    assert.ok(text.includes(part), `${part} in: ${text}`);
  }
});

test("what is not known is a dash with its reason, never a zero", () => {
  for (const [cell, reason] of [[costCell, "no usage plugin is linked"], [modelCell, "no usage plugin is linked"], [tokensCell, "not known"], [quotaCell, "not known"]]) {
    assert.equal(words(cell(BY_HAND)), "—");
    assert.ok(cell(BY_HAND).includes(`title="${reason}"`));
  }
  assert.equal(words(costCell({ cost_usd: 0 })), "$0.00", "a real zero stays one");
  assert.equal(words(tokensCell({ tokens: 0 })), "0");
  assert.equal(words(sandboxCell(BY_HAND)), "—");
  assert.equal(words(sandboxCell({ sandboxed: false })), "no");
  assert.equal(words(stateCell({ state: "something new" }, AT)), "unknown");
  assert.deepEqual(sources({}), []);
});

test("lengths, claims and counts read as words", () => {
  const span = (secs) => spanText(AT, new Date(new Date(AT).getTime() + secs * 1000).toISOString());
  assert.deepEqual([5, 300, 3600, 12000, 86400, 180000].map(span), ["5s", "5m", "1h", "3h 20m", "1d", "2d 2h"]);
  assert.equal(span(-20), "0s", "a clock that is ahead");
  assert.equal(claimsText(null), "");
  assert.equal(claimsText({ scope: "demo" }), "demo");
  assert.equal(countsText(REPORT), "1 live · 1 waiting · 1 unassigned");
  assert.equal(countsText(null), "");
});

test("both lists say when they are empty, and what is missing is said", () => {
  const html = observationHTML({ ...REPORT, live: [], unassigned: [] });
  assert.match(html.live, /No agent Factory knows has a session/);
  assert.match(html.unassigned, /Every session seen belongs to an agent/);
  assert.match(html.missing, /No session carries &lt;labels&gt;\./);
});

test("only an event that can move a session asks again", () => {
  for (const ev of [{ type: "sessions_observed" }, { type: "run_started" }, { type: "agent_updated" }, { type: "run_updated", run: { status: "done" } }]) {
    assert.ok(touchesSessions(ev), ev.type);
  }
  for (const ev of [{ type: "run_updated", run: { status: "running" } }, { type: "task_entry" }, { type: "agent_activity" }]) {
    assert.ok(!touchesSessions(ev), ev.type);
  }
});

test("an answer for the scope before is not drawn over the newer one", async () => {
  const els = {};
  const element = () => ({ innerHTML: "", textContent: "", hidden: false, querySelectorAll: () => [], classList: { toggle() {} } });
  globalThis.document = { addEventListener() {}, getElementById: (id) => (els[id] ??= element()), activeElement: null };
  const waiting = [];
  globalThis.fetch = (url) => new Promise((resolve) => waiting.push({ url, resolve }));
  const respond = (n, report) => waiting[n].resolve({ ok: true, status: 200, json: async () => ({ ok: true, data: { report } }), text: async () => "" });
  state.scope = "demo";
  const first = loadObservation();
  state.scope = null;
  const second = loadObservation();
  respond(1, { ...REPORT, live: [LIVE, LIVE] });
  await second;
  const drawn = els["observation-counts"].textContent;
  respond(0, { ...REPORT, live: [] });
  await first;
  assert.deepEqual(waiting.map((w) => w.url), ["/api/observe?scope=demo", "/api/observe"]);
  assert.equal(els["observation-counts"].textContent, drawn, "the late one is dropped");
  assert.match(drawn, /^2 live/);
});
