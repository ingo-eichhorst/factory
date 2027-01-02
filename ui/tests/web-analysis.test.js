import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  addDays, agreeing, borrowed, bounds, columns, comparisonRows, connection, countryName, csv, earlier, hours, inside, origins, percentText, problems,
  originOf, rangeOf, ranked, siteRows, snippet, sourceName, today, total, totals, trendText, weekdays,
} from "../js/web-analysis-model.js";
import { state } from "../js/core.js";

globalThis.document = { addEventListener() {}, getElementById: () => null };
const { loadWebAnalysis, webAnalysisHTML, wireWebAnalysis } = await import("../js/web-analysis.js");

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const day = (visits, more = {}) => ({ visits: { all: visits }, visitors: { all: visits }, views: { all: visits * 2 }, ...more });
const DAYS = {
  "2026-12-20": day(10, { ref: { "www.google.de": 4, "linkedin.com": 1, "blog.example": 2 }, hour: { 9: 10 }, country: { DE: 9, AT: 1 }, page: { "/": 15, "/privacy/": 5 } }),
  "2026-12-24": day(5, { ref: { "www.google.de": 1 }, hour: { 9: 2, 23: 3 }, country: { DE: 5 }, page: { "/": 10 }, skipped: { bot: 7, objection: 2 } }),
  "2026-12-26": day(1, { hour: { 0: 1 }, page: { "/": 2 } }),
};
const NOW = new Date("2026-12-26T10:00:00Z");
const REPORT = { scopes: [
  { scope: "ai-cards", generated_at: "2026-12-26T09:30:00Z", zone: "Europe/Berlin", collector: "https://count.example", sites: { "example.org": {
    days: DAYS, recent: [{ day: "2026-12-26", time: "00:12", country: "DE", ref: "<img src=x>", device: "phone", platform: "iOS" }],
    comparison: { with: "counter.dev", days: { "2026-12-24": { visits: [5, 6], views: [10, 10] }, "2026-12-25": { visits: [0, 0], views: [0, 0] } } },
  } } },
  { scope: "blog", sites: {}, reason: "web.json does not exist yet: nothing has been fetched" },
] };

function stub(ids) {
  const els = Object.fromEntries(ids.map((id) => [id, { innerHTML: "", hidden: false, listeners: {},
    addEventListener(type, fn) { (this.listeners[type] ??= []).push(fn); } }]));
  globalThis.document = { addEventListener() {}, getElementById: (id) => els[id] || null, activeElement: null };
  return els;
}

// ------------------------------------------------------------- the frame

test("Web analysis is a tab of Operations, with its own view, and is served", () => {
  assert.match(read("../index.html"), /<div class="bk-page" id="web-analysis" hidden><\/div>/);
  const environments = read("../js/environments.js");
  assert.match(environments, /pageTabs\(\["environments", "web", /);
  assert.match(environments, /tab\("environments", "Server status"/);
  assert.match(environments, /id: "web", label: "Web analysis", els: \[\$\("web-analysis"\)\]/);
  const served = read("../../crates/factory-daemon/src/ui.rs");
  assert.match(served, /"js\/web-analysis\.js"/);
  assert.match(served, /"js\/web-analysis-model\.js"/);
});

test("the tracking code is the collector's example", () => {
  const example = read("../../examples/web-analysis/snippet.html");
  const bare = (s) => s.replace(/<!--[\s\S]*?-->/g, "").replace(/^\s*\/\/.*$/gm, "").replace(/https:\/\/[^/']+(?=\/stats\/hit)/g, "").replace(/\s+/g, "");
  assert.equal(bare(snippet("https://count.example")), bare(example));
});

// ------------------------------------------------------------- the model

test("a range is whole days, with the same length before it where that was counted", () => {
  assert.equal(today("Europe/Berlin", new Date("2026-12-25T23:30:00Z")), "2026-12-26");
  assert.deepEqual(rangeOf("today", "2026-12-26", DAYS), { from: "2026-12-26", to: "2026-12-26", previous: { from: "2026-12-25", to: "2026-12-25" } });
  assert.deepEqual(rangeOf("yesterday", "2026-12-26", DAYS).from, "2026-12-25");
  assert.equal(rangeOf("7d", "2026-12-26", DAYS).previous, null, "days before the count began are not zero");
  assert.deepEqual([rangeOf("month", "2026-12-26", DAYS).from, rangeOf("year", "2026-12-26", DAYS).from], ["2026-12-01", "2026-01-01"]);
  assert.deepEqual(rangeOf("all", "2026-12-26", DAYS), { from: "2026-12-20", to: "2026-12-26", previous: null });
  assert.deepEqual(rangeOf("custom", "2026-12-26", DAYS, { from: "2026-12-24", to: "2026-12-20" }).to, "2026-12-24", "ends the wrong way round");
});

test("a custom range stays within the known days, whatever a field was given", () => {
  const custom = (from, to) => rangeOf("custom", "2026-12-26", DAYS, { from, to });
  assert.deepEqual(custom("0002-12-20", "2026-12-26"), { from: "2026-12-20", to: "2026-12-26", previous: null });
  assert.deepEqual([custom("2026-12-22", "9999-12-31").to, custom("0002-12-20", "0020-12-20").to, custom("9999-01-01", "9999-12-31").from], ["2026-12-26", "2026-12-20", "2026-12-26"]);
  const cut = custom("0002-12-20");
  assert.equal(columns(DAYS, cut.from, cut.to).length, 7);
  assert.deepEqual(bounds(DAYS, "2026-12-26"), { min: "2026-12-20", max: "2026-12-26" });
  assert.deepEqual(bounds({}, "2026-12-26"), { min: "2026-12-26", max: "2026-12-26" });
  assert.deepEqual(bounds(DAYS, "2026-12-19"), { min: "2026-12-19", max: "2026-12-19" }, "a clock behind the data");
  assert.deepEqual(["0002-12-20", "2026-12-24", "2027-01-01"].map((d) => inside(d, bounds(DAYS, "2026-12-26"))), ["2026-12-20", "2026-12-24", "2026-12-26"]);
});

test("totals, rankings and origins are sums over the days", () => {
  const sums = totals(DAYS, "2026-12-20", "2026-12-26");
  assert.deepEqual([total(sums, "visits"), total(sums, "views"), total(sums, "nothing")], [16, 32, 0]);
  assert.deepEqual(ranked(sums, "ref").map((r) => [r.value, r.count]), [["www.google.de", 5], ["blog.example", 2], ["linkedin.com", 1]]);
  assert.deepEqual(origins(sums).map((r) => [r.label, r.count]), [["Direct", 8], ["Search engines", 5], ["Social networks", 1], ["Other sites", 2]]);
  assert.equal(ranked(sums, "country", countryName)[0].label, "Germany");
  assert.equal(countryName("not a code"), "not a code");
});

test("an Android app is a source with a name", () => {
  assert.deepEqual([sourceName("com.linkedin.android"), originOf("com.linkedin.android")], ["LinkedIn app", "Social networks"]);
  assert.deepEqual([sourceName("com.google.android.googlequicksearchbox"), originOf("com.google.android.googlequicksearchbox")], ["Google app", "Search engines"]);
  assert.deepEqual([sourceName("constructor"), originOf("constructor")], ["constructor", "Other sites"]);
});

test("the chart has every day, and months once a range is long", () => {
  const days = columns(DAYS, "2026-12-20", "2026-12-26");
  assert.deepEqual(days.map((c) => c.visits), [10, 0, 0, 0, 5, 0, 1]);
  assert.deepEqual(columns(DAYS, "2026-01-01", "2026-12-26").slice(-2).map((c) => [c.key, c.visits]), [["2026-11", 0], ["2026-12", 16]]);
  assert.deepEqual(weekdays(DAYS, "2026-12-20", "2026-12-26").map((r) => r.count), [0, 0, 0, 5, 0, 1, 10]);
  const byHour = hours(totals(DAYS, "2026-12-20", "2026-12-26"));
  assert.deepEqual([byHour.length, byHour[0].count, byHour[9].count, byHour[23].count], [24, 1, 12, 3]);
});

test("a trend is a percentage only where one means something", () => {
  assert.equal(trendText(12, 10), "+20 %");
  assert.equal(trendText(7, 10), "-30 %");
  assert.equal(trendText(10, 10), "±0 %");
  assert.equal(trendText(3, 1), "1 before");
  assert.equal(trendText(3, null), null);
  assert.deepEqual([percentText(0), percentText(0.004), percentText(0.5)], ["0 %", "<1 %", "50 %"]);
});

test("visitors are not compared with a period that holds days they are unknown for", () => {
  const old = (visits) => ({ visits: { all: visits }, views: { all: visits * 2 } });
  const row = { days: { "2026-12-18": old(8), "2026-12-19": old(6), "2026-12-20": day(5), "2026-12-21": day(7) }, history: { source: "old.example", from: "2026-12-01", to: "2026-12-19" } };
  const all = (previous, from = row) => ["visits", "visitors", "views"].map((field) => earlier(from, previous, field));
  assert.deepEqual(all({ from: "2026-12-18", to: "2026-12-19" }), [14, null, 28], "only such days");
  assert.deepEqual(all({ from: "2026-12-19", to: "2026-12-20" }), [11, null, 22], "one of them is enough");
  assert.deepEqual(all({ from: "2026-12-20", to: "2026-12-21" }), [12, 12, 24]);
  assert.deepEqual(all({ from: "2026-12-18", to: "2026-12-19" }, { ...row, history: null }), [14, 0, 28], "nothing says they are unknown");
  assert.deepEqual(all(null), [null, null, null]);
});

test("the connection says connected, no visits yet, or not fetched", () => {
  const row = siteRows(REPORT)[0];
  assert.equal(connection(row, NOW).text, "connected");
  assert.equal(connection({ ...row, days: {} }, NOW).text, "connected, no visits yet");
  assert.equal(connection(row, Date.parse("2026-12-26T12:00:00Z")).tone, "bad");
  assert.deepEqual(problems(REPORT).map((p) => p.scope), ["blog"]);
});

test("a day agrees within ten percent, or two visits; a miss breaks the row", () => {
  const rows = comparisonRows({ days: { a: { visits: [100, 90] }, b: { visits: [100, 109] }, c: { visits: [1, 3] }, d: { visits: [0, 3] } } });
  assert.deepEqual(rows.map((r) => [r.day, r.agrees]), [["d", false], ["c", true], ["b", true], ["a", false]]);
  assert.deepEqual([agreeing(rows), agreeing(rows.slice(1)), agreeing([])], [0, 2, 0]);
});

test("the download holds every field, and no spreadsheet formula", () => {
  const text = csv({ "2026-12-26": { page: { '=HYPERLINK("x")': 1, "/a,b": 2 }, visits: { all: 3 } } }, "2026-12-26", "2026-12-26");
  assert.equal(text, 'day,field,value,count\n2026-12-26,page,"\'=HYPERLINK(""x"")",1\n2026-12-26,page,"/a,b",2\n2026-12-26,visits,all,3\n');
});

// -------------------------------------------------------------- the page

test("the page draws every part from one scoped read and escapes what visitors sent", async () => {
  const els = stub(["web-analysis"]);
  const requested = [];
  globalThis.fetch = async (path) => { requested.push(path); return { ok: true, json: async () => ({ status: "ok", data: { kind: "web_analysis", report: REPORT } }) }; };
  state.scope = "ai-cards";
  await loadWebAnalysis();
  state.scope = null;
  assert.deepEqual(requested, ["/api/web-analysis?scope=ai-cards"]);
  assert.ok(els["web-analysis"].innerHTML.includes("example.org"));
  const html = webAnalysisHTML(NOW);
  for (const words of ["connected", "Visits per day", "How visitors arrived", "Sources", "Countries", "Pages by views", "Entry pages", "Languages", "Devices",
    "Platforms", "Browsers", "Visits by weekday", "Visits by hour", "Latest visits", "Compared with counter.dev", "The last 2 full days agree.",
    "7 requests from bots, 2 requests from browsers that object", "nothing has been fetched", "Download CSV", "Tracking code"]) assert.ok(html.includes(words), words);
  assert.ok(html.includes("&lt;img src=x&gt;") && !html.includes("<img src=x>"));
  assert.match(html, /href="https:\/\/example\.org\/privacy\/" target="_blank" rel="noopener noreferrer"/);
});

test("days from an older service are said to be its own, and their visitors unknown, not zero", async () => {
  const history = { source: "old.example", from: "2026-12-01", to: "2026-12-20" };
  assert.equal(borrowed(null, "2026-12-01", "2026-12-26"), null);
  assert.equal(borrowed(history, "2026-12-21", "2026-12-26"), null);
  assert.equal(borrowed(history, "2026-11-01", "2026-11-30"), null);
  assert.deepEqual(borrowed(history, "2026-12-10", "2026-12-26"), { source: "old.example", to: "2026-12-20", since: "2026-12-21" });
  assert.equal(borrowed(history, "2026-12-10", "2026-12-20").since, null);

  const days = { "2026-12-20": { visits: { all: 10 }, views: { all: 12 } }, "2026-12-26": day(1) };
  const report = { scopes: [{ scope: "ai-cards", generated_at: "2026-12-26T09:30:00Z", zone: "Europe/Berlin", sites: { "example.org": { days, history } } }] };
  globalThis.fetch = async () => ({ ok: true, json: async () => ({ status: "ok", data: { report } }) });
  await loadWebAnalysis();
  const html = webAnalysisHTML(NOW);
  assert.match(html, /numbers of old\.example, which did not count visitors/);
  assert.match(html, /<dd>1<\/dd>\s*<span class="sub">only since [^<]*21/);
  assert.match(html, /10 visits, — visitors, 12 page views/);
});

test("a period is picked without asking again", async () => {
  const els = stub(["web-analysis"]);
  let asked = 0;
  globalThis.fetch = async () => { asked += 1; return { ok: true, json: async () => ({ status: "ok", data: { report: REPORT } }) }; };
  await loadWebAnalysis();
  wireWebAnalysis();
  const press = (range) => { for (const fn of els["web-analysis"].listeners.click) fn({ target: { closest: (q) => (q === "[data-range]" ? { dataset: { range } } : null) } }); };
  for (const range of ["all", "30d"]) {
    press(range);
    assert.ok(els["web-analysis"].innerHTML.includes(`data-range="${range}" aria-pressed="true"`), range);
  }
  assert.equal(asked, 1);
});

test("a week after the older service's last day compares visits and page views, not visitors", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: NOW });
  const els = stub(["web-analysis"]);
  const back = (n) => addDays("2026-12-26", -n);
  const days = Object.fromEntries(Array.from({ length: 30 }, (_, n) => [back(n), n < 7 ? day(12) : { visits: { all: 10 }, views: { all: 20 } }]));
  const report = { scopes: [{ scope: "ai-cards", generated_at: NOW.toISOString(), zone: "Europe/Berlin", sites: { "example.org": { days, history: { source: "old.example", from: back(29), to: back(7) } } } }] };
  globalThis.fetch = async () => ({ ok: true, json: async () => ({ status: "ok", data: { report } }) });
  await loadWebAnalysis();
  wireWebAnalysis();
  for (const fn of els["web-analysis"].listeners.click) fn({ target: { closest: (q) => (q === "[data-range]" ? { dataset: { range: "7d" } } : null) } });
  const figures = els["web-analysis"].innerHTML.match(/<dl class="wa-figs">[\s\S]*?<\/dl>/)[0];
  assert.match(figures, /Visits<\/dt><dd>84<\/dd><span class="sub">\+20 % against/);
  assert.match(figures, /Visitors<\/dt><dd>84<\/dd><\/div>/);
  assert.match(figures, /Page views<\/dt><dd>168<\/dd><span class="sub">\+20 % against/);
});

test("a date being typed draws nothing until it is a known day, and then only what is below it", async (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: NOW });
  const els = stub(["web-analysis", "wa-cut"]);
  const host = els["web-analysis"];
  const cut = els["wa-cut"];
  cut.dataset = { of: "ai-cards example.org" };
  let unfinished = false; // what `:invalid` finds: half a date, or a day outside min and max
  host.querySelector = () => (unfinished ? {} : null);
  globalThis.fetch = async () => ({ ok: true, json: async () => ({ status: "ok", data: { report: REPORT } }) });
  await loadWebAnalysis();
  wireWebAnalysis();
  for (const fn of host.listeners.click) fn({ target: { closest: (q) => (q === "[data-range]" ? { dataset: { range: "custom" } } : null) } });
  for (const end of ["from", "to"]) assert.ok(host.innerHTML.includes(`<input type="date" id="wa-${end}" min="2026-12-20" max="2026-12-26" value="">`), end);
  assert.match(host.innerHTML, /counted since 20 Dec</);

  const type = (value, valid) => { unfinished = !valid; for (const fn of host.listeners.change) fn({ target: { id: "wa-from", value, validity: { valid } } }); };
  host.innerHTML = "the fields";
  cut.innerHTML = "the chart";
  for (const value of ["", "0002-12-24", "0020-12-24", "0202-12-24"]) type(value, false);
  await loadWebAnalysis(); // new numbers arrive meanwhile
  assert.equal(host.innerHTML, "the fields");
  assert.equal(cut.innerHTML, "the chart");
  type("2026-12-24", true);
  assert.equal(host.innerHTML, "the fields");
  assert.match(cut.innerHTML, /title="24 Dec: 5 visits/);
  assert.doesNotMatch(cut.innerHTML, /title="2[0-3] Dec|type="date"/);

  // Another scope's page has other fields, whatever was left in these.
  cut.dataset.of = "blog other.example";
  unfinished = true;
  await loadWebAnalysis();
  assert.match(host.innerHTML, /id="wa-from"[^>]* value="2026-12-24"/);
  cut.dataset.of = "ai-cards example.org";
  for (const fn of host.listeners.click) fn({ target: { closest: (q) => (q === "[data-range]" ? { dataset: { range: "30d" } } : null) } });
});

test("nothing declared shows the config to write; a failed read says why", async () => {
  stub(["web-analysis"]);
  globalThis.fetch = async () => ({ ok: true, json: async () => ({ status: "ok", data: { report: { scopes: [] } } }) });
  await loadWebAnalysis();
  assert.match(webAnalysisHTML(NOW), /web_analysis:/);
  globalThis.fetch = async () => { throw new Error("daemon is gone"); };
  await loadWebAnalysis();
  assert.match(webAnalysisHTML(NOW), /daemon is gone/);
});
