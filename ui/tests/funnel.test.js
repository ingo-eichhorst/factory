import test, { mock } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { chains, everyStep, funnelRows, funnelSteps, histograms, losses, overall, shape } from "../js/funnel-model.js";
import { state } from "../js/core.js";

globalThis.document = { addEventListener() {}, getElementById: () => null };
const { loadFunnel, funnelHTML, wireFunnel } = await import("../js/funnel.js");

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const NOW = "2026-12-30";
// A day is written with its year once that is not the clock's own.
mock.timers.enable({ apis: ["Date"], now: Date.parse(`${NOW}T10:00:00Z`) });
const FUNNEL = { steps: [
  { id: "site", label: "Website opened", since: "2026-12-27", days: { "2026-12-27": 40, "2026-12-30": 60 } },
  { id: "click", label: "Went on", since: "2026-12-27", days: { "2026-12-28": 20 }, parts: [{ label: "Shop", days: { "2026-12-28": 15 } }, { label: "App", days: {} }] },
  { id: "account", label: "Created an account", days: { "2026-10-01": 100, "2026-12-26": 3, "2026-12-29": 12 } },
  { id: "started", of: "account", label: "Started the free part", days: { "2026-10-01": 50, "2026-12-29": 6 } },
  { id: "finished", of: "started", label: "Finished it", days: { "2026-12-29": 3 } },
  { id: "paid", label: "Paid", days: { "2026-12-29": 1, "2026-12-26": 1 } },
] };
const VISITS = { "2026-12-29": { visits: { all: 4 }, ref: { "com.linkedin.android": 1, "<b>.example": 1 }, country: { de: 3, at: 1 }, device: { Phone: 3, Computer: 1 }, platform: { iPhone: 3, Mac: 1 }, browser: { Safari: 4 } } };
const REPORT = { scopes: [
  { scope: "shop", generated_at: "2026-12-30T09:30:00Z", zone: "Europe/Berlin", sites: { "example.org": { days: VISITS, funnel: FUNNEL }, "plain.example": { days: {} } } },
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
  // Its address is a tab's address: a link to it opens it, and Refresh reads it again.
  assert.match(environments, /pageTabs\(\["environments", "web", "funnel", /);
  assert.match(environments, /environmentTabs\.current === "funnel"\) await loadFunnel\(\)/);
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

test("a step too few came to is no base: the one before it is", () => {
  const steps = [{ id: "a", label: "A", days: { [NOW]: 30 } }, { id: "b", label: "B", since: NOW, days: { [NOW]: 2 } }, { id: "c", label: "C", days: { "2026-12-20": 12, [NOW]: 1 } }];
  const c = byId(funnelSteps({ steps }, NOW, 30)).c;
  assert.deepEqual([c.base.id, c.compared], ["a", { of: 30, n: 13 }]);
  const quiet = byId(funnelSteps({ steps: steps.map((s) => ({ ...s, days: s.id === "a" ? {} : s.days })) }, NOW, 30)).c;
  assert.deepEqual([quiet.base.id, quiet.compared], ["b", { of: 2, n: 1 }], "better a small base than an empty one");
});

test("each path is a funnel of its own, a branch headed by the step it leaves from", () => {
  const ids = (steps) => chains(funnelSteps({ steps }, NOW, 30)).map((c) => c.map((r) => r.id));
  assert.deepEqual(ids(FUNNEL.steps), [["site", "click", "account", "paid"], ["account", "started", "finished"]]);
  assert.deepEqual(ids(FUNNEL.steps.slice(0, 1)), [], "one step is no funnel");
});

test("a step not counted over the whole period is not drawn to scale", () => {
  const [main, branch] = chains(funnelSteps(FUNNEL, NOW, 30));
  assert.deepEqual(shape(main).map((r) => [r.id, r.open, r.width]), [["site", true, 1], ["click", true, 1], ["account", false, 1], ["paid", false, 2 / 15]]);
  assert.deepEqual(shape(branch).map((r) => r.width), [1, 6 / 15, 3 / 15]);
  const every = everyStep(FUNNEL, NOW);
  assert.deepEqual(every, { start: "2026-12-27", length: 4 });
  assert.deepEqual(shape(chains(funnelSteps(FUNNEL, NOW, every.length))[0]).map((r) => [r.open, r.width]), [[false, 1], [false, 0.2], [false, 0.12], [false, 0.01]]);
  assert.equal(everyStep({ steps: [{ id: "a", label: "A", days: {} }] }, NOW), null);
  const late = [{ id: "a", since: NOW, count: 0 }, { id: "b", since: NOW, count: 0 }];
  assert.deepEqual(shape(late).map((r) => [r.open, r.width]), [[false, 0], [false, 0]], "all new and nobody yet: no division by zero");
});

test("a histogram is days, then seven days, then months, and says what was not counted", () => {
  const of = (length) => histograms(FUNNEL, NOW, length);
  const days = of(7);
  assert.deepEqual([days.unit, days.bins.length, days.bins[0], days.bins.at(-1)], ["day", 7, { from: "2026-12-24", to: "2026-12-24" }, { from: NOW, to: NOW }]);
  assert.deepEqual(days.steps[0].counts, [null, null, null, 40, 0, 0, 60]);
  assert.deepEqual(days.steps[2].counts, [0, 0, 3, 0, 0, 12, 0]);
  const weeks = of(90);
  assert.deepEqual([weeks.unit, weeks.bins.length, weeks.bins[0], weeks.bins.at(-1)], ["7 days", 13, { from: "2026-10-02", to: "2026-10-07" }, { from: "2026-12-24", to: NOW }]);
  const months = of(365);
  assert.deepEqual([months.unit, months.bins.length, months.bins[0], months.bins[2], months.bins.at(-1)],
    ["month", 13, { from: "2025-12-31", to: "2025-12-31" }, { from: "2026-02-01", to: "2026-02-28" }, { from: "2026-12-01", to: NOW }]);
  for (const length of [7, 90, 365]) {
    const { steps } = of(length);
    assert.deepEqual(steps.map((s) => s.counts.reduce((a, b) => a + b, 0)), funnelSteps(FUNNEL, NOW, length).map((r) => r.count), `${length} days add up`);
  }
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
  assert.match(html, /<b>20 %<\/b> of the step before since 27 Dec/);
  assert.match(html, /From “Created an account” to “Finished it”/);
  assert.match(html, /Dashed: not counted over the whole period/);
  assert.match(html, /title="27 Dec: 40"/);
  assert.match(html, /class="wa-col off" title="26 Dec: not counted yet"/);
  for (const words of ["Per day", "4 visits since 29 Dec, when the count began", "LinkedIn app", "Germany", "Devices", "Platforms", "Browsers", "&lt;b&gt;.example"]) assert.ok(html.includes(words), words);
  assert.match(html, /Shop: 15/);
  assert.doesNotMatch(html, /App: 0/);
  assert.match(html, /web\.json does not exist yet/);
  for (const days of ["365", "every"]) {
    for (const fn of els.funnel.listeners.click) fn({ target: { closest: (s) => (s === "[data-days]" ? { dataset: { days } } : null) } });
    assert.match(funnelHTML(new Date("2026-12-30T10:00:00Z")), new RegExp(`data-days="${days}" title="[^"]*" aria-pressed="true"`));
  }
  assert.doesNotMatch(funnelHTML(new Date("2026-12-30T10:00:00Z")), /Dashed:|not counted yet/, "every step was counted since then");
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
