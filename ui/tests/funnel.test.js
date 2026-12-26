import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { funnelRows, funnelSteps, losses, overall } from "../js/funnel-model.js";
import { state } from "../js/core.js";

globalThis.document = { addEventListener() {}, getElementById: () => null };
const { loadFunnel, funnelHTML, wireFunnel } = await import("../js/funnel.js");

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const NOW = "2026-12-30";
const FUNNEL = { steps: [
  { id: "site", label: "Website opened", since: "2026-12-27", days: { "2026-12-27": 40, "2026-12-30": 60 } },
  { id: "click", label: "Went on", since: "2026-12-27", days: { "2026-12-28": 20 }, parts: [{ label: "Shop", days: { "2026-12-28": 15 } }, { label: "App", days: {} }] },
  { id: "account", label: "Created an account", days: { "2026-10-01": 100, "2026-12-26": 3, "2026-12-29": 12 } },
  { id: "started", of: "account", label: "Started the free part", days: { "2026-10-01": 50, "2026-12-29": 6 } },
  { id: "finished", of: "started", label: "Finished it", days: { "2026-12-29": 3 } },
  { id: "paid", label: "Paid", days: { "2026-12-29": 1, "2026-12-26": 1 } },
] };
const REPORT = { scopes: [
  { scope: "shop", generated_at: "2026-12-30T09:30:00Z", zone: "Europe/Berlin", sites: { "example.org": { days: {}, funnel: FUNNEL }, "plain.example": { days: {} } } },
  { scope: "blog", sites: {}, reason: "web.json does not exist yet" },
] };
const byId = (rows) => Object.fromEntries(rows.map((r) => [r.id, r]));

function stub(ids) {
  const els = Object.fromEntries(ids.map((id) => [id, { innerHTML: "", hidden: false, listeners: {},
    addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); } }]));
  globalThis.document = { addEventListener() {}, getElementById: (id) => els[id] || null, activeElement: null };
  return els;
}

test("Funnel is a tab of Operations, with its own view, and is served", () => {
  assert.match(read("../index.html"), /<div class="bk-page" id="funnel" hidden><\/div>/);
  const environments = read("../js/environments.js");
  assert.match(environments, /id: "funnel", label: "Funnel", els: \[\$\("funnel"\)\]/);
  assert.match(environments, /event\.detail === "funnel"/);
  const served = read("../../crates/factory-daemon/src/ui.rs");
  assert.match(served, /"js\/funnel\.js"/);
  assert.match(served, /"js\/funnel-model\.js"/);
});

test("only sites that carry steps have a funnel", () => {
  assert.deepEqual(funnelRows(REPORT).map((r) => [r.scope, r.site]), [["shop", "example.org"]]);
  assert.deepEqual(funnelRows(null), []);
});

test("a step is measured against the step before it, a branch against the one it names", () => {
  const rows = byId(funnelSteps(FUNNEL, NOW, 30));
  assert.equal(rows.site.base, null);
  assert.deepEqual([rows.click.base.id, rows.account.base.id, rows.started.base.id, rows.finished.base.id, rows.paid.base.id], ["site", "click", "account", "started", "account"]);
  assert.equal(rows.click.share, 0.2);
  assert.deepEqual([rows.started.branch, rows.paid.branch], [true, false]);
  assert.deepEqual(rows.click.parts, [{ label: "Shop", count: 15 }, { label: "App", count: 0 }]);
});

test("a share only covers the days both steps were counted", () => {
  const rows = byId(funnelSteps(FUNNEL, NOW, 30));
  assert.equal(rows.account.count, 15); // the whole period ...
  assert.deepEqual(rows.account.compared, { of: 20, n: 12 }); // ... but held against the clicks since the 27th
  assert.equal(rows.account.sharedSince, "2026-12-27");
  assert.equal(rows.click.since, "2026-12-27");
  assert.deepEqual([rows.paid.compared, rows.paid.sharedSince, rows.paid.since], [{ of: 15, n: 2 }, null, null]);
  assert.equal(byId(funnelSteps(FUNNEL, "2026-12-26", 30)).click.compared, null, "not counted yet is no zero");
});

test("a trend needs a period before that was counted", () => {
  const rows = byId(funnelSteps(FUNNEL, NOW, 90));
  assert.equal(rows.click.trend, null);
  assert.equal(byId(funnelSteps(FUNNEL, "2026-12-30", 60)).account.trend, "-85 %");
});

test("losses are on the main path, the worst first, and not said on a handful of visitors", () => {
  assert.deepEqual(losses(funnelSteps(FUNNEL, NOW, 30)).map((r) => r.id), ["paid", "click", "account"]);
  const few = { steps: [{ id: "a", label: "A", days: { [NOW]: 9 } }, { id: "b", label: "B", days: {} }] };
  assert.deepEqual(losses(funnelSteps(few, NOW, 30)), []);
  const more = { steps: [{ id: "a", label: "A", days: { [NOW]: 20 } }, { id: "b", label: "B", days: { [NOW]: 30 } }] };
  assert.deepEqual(losses(funnelSteps(more, NOW, 30)), [], "nobody is lost where more arrive");
});

test("first to last covers the days every step of the path was counted", () => {
  assert.deepEqual(overall(FUNNEL, NOW, 30), { from: "Website opened", to: "Paid", of: 100, n: 1, start: "2026-12-27" });
  assert.equal(overall(FUNNEL, "2026-12-26", 30), null);
});

test("the page draws every step from one scoped read, and a period is picked without asking again", async () => {
  const els = stub(["funnel"]);
  const paths = [];
  globalThis.fetch = async (path) => { paths.push(path); return { ok: true, json: async () => ({ status: "ok", data: { report: REPORT } }) }; };
  state.scope = "shop";
  wireFunnel();
  await loadFunnel();
  assert.deepEqual(paths, ["/api/web-analysis?scope=shop"]);
  const html = funnelHTML(new Date("2026-12-30T10:00:00Z"));
  for (const { label } of FUNNEL.steps) assert.ok(html.includes(label), label);
  assert.match(html, /Most are lost before <b>Paid<\/b>: 13 of 15/);
  assert.match(html, /Then before <b>Went on<\/b>: 80 of 100\./);
  assert.match(html, /<b>20 %<\/b> of “Website opened” since 27 Dec/);
  assert.match(html, /Shop: 15/);
  assert.doesNotMatch(html, /App: 0/);
  assert.match(html, /web\.json does not exist yet/);
  const pick = { dataset: { days: "365" } };
  els.funnel.listeners.click[0]({ target: { closest: (s) => (s === "[data-days]" ? pick : null) } });
  assert.match(funnelHTML(new Date("2026-12-30T10:00:00Z")), /data-days="365" aria-pressed="true"/);
  assert.equal(paths.length, 1);
});

test("labels are escaped; nothing to show says what to write; a failed read says why", async () => {
  const answer = (report) => { globalThis.fetch = async () => ({ ok: true, json: async () => ({ status: "ok", data: { report } }) }); };
  answer({ scopes: [{ scope: "shop", sites: { "example.org": { funnel: { note: "<i>", steps: [{ id: "a", label: "<img src=x>", days: {} }] } } } }] });
  await loadFunnel();
  assert.doesNotMatch(funnelHTML(), /<img|<i>/);
  answer({ scopes: [] });
  await loadFunnel();
  assert.match(funnelHTML(), /No site here has a funnel/);
  globalThis.fetch = async () => { throw new Error("daemon is gone"); };
  await loadFunnel();
  assert.match(funnelHTML(), /env-note bad.*daemon is gone/);
});
