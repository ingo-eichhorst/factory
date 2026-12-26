// node --test examples/web-analysis/collector.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { Store, Visitors, agent, countryLookup, handler, language, siteOf } from "./collector.mjs";

const CHROME = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";
const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 26_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.1 Mobile/15E148 Safari/604.1";
const TOKEN = "test-token";
const SITE = "https://example.org";

async function running(t, { start = "2026-12-25T10:00:00Z", ...more } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "web-analysis-"));
  const state = { now: Date.parse(start) };
  const store = new Store(join(dir, "totals.sqlite"));
  const server = createServer(handler({
    sites: ["example.org", "second.example"], tokenHash: createHash("sha256").update(TOKEN).digest("hex"),
    store, country: (ip) => (ip === "203.0.113.7" ? "de" : null), now: () => state.now,
    later: (run, ms) => { state.timer = { run, at: state.now + ms }; }, ...more,
  }));
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  t.after(() => server.close());
  const base = `http://127.0.0.1:${server.address().port}`;
  const hit = (kind, { page = "/", from = "", ip = "203.0.113.7", ua = CHROME, origin = SITE, headers = {} } = {}) =>
    fetch(`${base}/stats/hit`, {
      method: "POST", body: new URLSearchParams({ kind, page, from }),
      headers: { Origin: origin, "User-Agent": ua, "X-Forwarded-For": ip, "Accept-Language": "de-DE,de;q=0.9", ...headers },
    });
  const totals = async (query = "") => (await (await fetch(`${base}/stats/export${query}`, { headers: { Authorization: `Bearer ${TOKEN}` } })).json()).sites;
  const arrive = async (more) => { await hit("view", more); state.now += 4500; return hit("visit", more); };
  return { base, dir, state, hit, arrive, totals };
}

test("an arrival counts one view, one visit and one visitor, with what the headers say", async (t) => {
  const { arrive, totals } = await running(t);
  const answer = await arrive({ page: "/faq?x=1#top", from: "www.google.com" });
  assert.equal(answer.status, 204);
  assert.equal(answer.headers.get("access-control-allow-origin"), SITE);
  const site = (await totals())["example.org"];
  assert.deepEqual(site.days["2026-12-25"], {
    browser: { Chrome: 1 }, country: { de: 1 }, device: { Computer: 1 }, hour: { 11: 1 }, lang: { German: 1 }, loc: { "/faq": 1 },
    page: { "/faq": 1 }, platform: { Windows: 1 }, ref: { "google.com": 1 }, views: { all: 1 }, visitors: { all: 1 }, visits: { all: 1 },
  });
  assert.deepEqual(site.recent, [{ day: "2026-12-25", time: "11:00", country: "de", ref: "google.com", device: "Computer", platform: "Windows" }]);
});

test("a reload is the same visit, a return after 30 minutes a new one of the same visitor", async (t) => {
  const { arrive, state, totals } = await running(t);
  await arrive();
  await arrive();
  state.now += 31 * 60_000;
  await arrive();
  const day = (await totals())["example.org"].days["2026-12-25"];
  assert.deepEqual([day.visits.all, day.visitors.all, day.views.all], [2, 1, 3]);
});

test("compare is totalled apart from visits, once per visit", async (t) => {
  const { arrive, hit, state, totals } = await running(t);
  await arrive({ from: "news.example" });
  await hit("compare", { from: "news.example" });
  await hit("compare", { from: "news.example" });
  await arrive({ ip: "198.51.100.8" }); // did not consent: a visit, nothing to compare
  await hit("compare", { ip: "198.51.100.9", from: "example.org" }); // came from the site itself
  let day = (await totals())["example.org"].days["2026-12-25"];
  assert.deepEqual([day.visits.all, day.compared.all, day.views.all], [2, 1, 2]);
  state.now += 31 * 60_000;
  await arrive();
  await hit("compare");
  day = (await totals())["example.org"].days["2026-12-25"];
  assert.deepEqual([day.visits.all, day.compared.all, day.visitors.all], [3, 2, 2]);
});

test("consent given after a long pause does not swallow the next visit", async (t) => {
  const { arrive, hit, state, totals } = await running(t);
  await arrive();
  state.now += 40 * 60_000;
  await hit("compare");
  state.now += 60_000;
  await arrive({ from: "news.example" });
  const day = (await totals())["example.org"].days["2026-12-25"];
  assert.deepEqual([day.visits.all, day.compared.all], [2, 1]);
});

test("an objection keeps compare out as well", async (t) => {
  const { hit, totals } = await running(t);
  await hit("compare", { headers: { "Sec-GPC": "1" } });
  assert.deepEqual((await totals())["example.org"].days["2026-12-25"], { skipped: { "objection compare": 1 } });
});

test("the next day the same visitor is new, because the secret behind the key is gone", async (t) => {
  const { arrive, state, totals } = await running(t);
  await arrive();
  state.now += 24 * 3600_000;
  await arrive();
  const days = (await totals())["example.org"].days;
  assert.deepEqual(Object.keys(days), ["2026-12-25", "2026-12-26"]);
  assert.equal(days["2026-12-26"].visitors.all, 1);
});

/** A service one visitor came to, whose timer runs when `until` passes its time. */
async function visited(t, more) {
  const visitors = new Visitors();
  const service = await running(t, { visitors, ...more });
  const { state } = service;
  const until = (moment) => {
    while (state.timer.at <= Date.parse(moment)) { state.now = state.timer.at; state.timer.run(); }
    state.now = Date.parse(moment);
  };
  await service.hit("visit");
  const secret = Buffer.from(visitors.secret);
  const kept = () => ({ keys: visitors.seen.size, secret: secret.equals(visitors.secret) });
  return { ...service, until, kept };
}

test("secret and keys are gone at midnight without any request", async (t) => {
  const { until, kept } = await visited(t);
  until("2026-12-25T22:59:59.999Z");
  assert.deepEqual(kept(), { keys: 1, secret: true });
  until("2026-12-25T23:00:00Z");
  assert.deepEqual(kept(), { keys: 0, secret: false });
});

test("secret and keys are gone at midnight when only bots and objections follow", async (t) => {
  const { hit, until, kept, totals } = await visited(t);
  until("2026-12-25T23:00:01Z");
  await hit("view", { ua: "curl/8.7" });
  await hit("view", { headers: { "Sec-GPC": "1" } });
  assert.deepEqual(kept(), { keys: 0, secret: false });
  assert.deepEqual((await totals())["example.org"].days["2026-12-26"], { skipped: { "bot view": 1, "objection view": 1 } });
});

for (const [what, zone, start, last, end] of [
  ["the day of 23 hours", "Europe/Berlin", "2027-03-27T23:00:00Z", "2027-03-28T21:59:59.999Z", "2027-03-28T22:00:00Z"],
  ["the day of 25 hours", "Europe/Berlin", "2026-10-24T22:00:00Z", "2026-10-25T22:59:59.999Z", "2026-10-25T23:00:00Z"],
  ["a day in another zone", "Asia/Kolkata", "2026-12-24T18:30:00Z", "2026-12-25T18:29:59.999Z", "2026-12-25T18:30:00Z"],
]) {
  test(`secret and keys last to the end of ${what} and no longer`, async (t) => {
    const { until, kept } = await visited(t, { zone, start });
    until(last);
    assert.deepEqual(kept(), { keys: 1, secret: true });
    until(end);
    assert.deepEqual(kept(), { keys: 0, secret: false });
  });
}

test("a hit just after midnight counts the visitor anew, also when the timer is late", async (t) => {
  for (const late of [false, true]) {
    await t.test(late ? "late" : "on time", async (t) => {
      const { hit, until, kept, state, totals } = await visited(t, { start: "2026-12-25T22:59:50Z" });
      if (late) state.now = Date.parse("2026-12-25T23:00:00.001Z");
      else until("2026-12-25T23:00:00.001Z");
      await hit("visit");
      assert.deepEqual(kept(), { keys: 1, secret: false });
      const { days } = (await totals())["example.org"];
      assert.deepEqual(Object.values(days).map((day) => [day.visits.all, day.visitors.all]), [[1, 1], [1, 1]]);
    });
  }
});

test("the service sets the timer itself", async () => {
  const visitors = new Visitors();
  const ahead = Date.parse("2026-12-25T22:59:59.900Z") - Date.now();
  handler({ sites: [], tokenHash: "0".repeat(64), store: null, visitors, now: () => Date.now() + ahead });
  assert.equal(visitors.day, "2026-12-25");
  for (let i = 0; i < 100 && visitors.day === "2026-12-25"; i++) await new Promise((done) => setTimeout(done, 50));
  assert.equal(visitors.day, "2026-12-26");
});

test("the timer does not keep the process alive", () => {
  const code = `import { handler } from ${JSON.stringify(new URL("./collector.mjs", import.meta.url).href)};
    handler({ sites: [], tokenHash: "0".repeat(64), store: null });`;
  assert.equal(spawnSync(process.execPath, ["--input-type=module", "-e", code], { timeout: 10_000 }).status, 0);
});

test("bots and visitors who object are not counted, only how many were left out", async (t) => {
  const { hit, totals } = await running(t);
  await hit("visit", { ua: "Mozilla/5.0 (compatible; Googlebot/2.1)" });
  await hit("visit", { headers: { DNT: "1" } });
  await hit("view", { headers: { "Sec-GPC": "1" } });
  assert.deepEqual((await totals())["example.org"].days["2026-12-25"], { skipped: { "bot visit": 1, "objection view": 1, "objection visit": 1 } });
});

test("other sites, localhost and broken requests are refused", async (t) => {
  const { base, hit, totals } = await running(t);
  assert.equal((await hit("view", { origin: "https://evil.example" })).status, 403);
  assert.equal((await hit("view", { origin: "http://localhost:4000" })).status, 403);
  assert.equal((await hit("view", { origin: "null" })).status, 403);
  assert.equal((await hit("nonsense")).status, 400);
  assert.equal((await hit("view", { page: "javascript:alert(1)" })).status, 400);
  assert.equal((await fetch(`${base}/stats/hit`, { method: "POST", body: "x".repeat(5000), headers: { Origin: SITE } })).status, 413);
  assert.equal((await fetch(`${base}/anything`)).status, 404);
  assert.deepEqual((await totals())["example.org"].days, {});
});

test("one sender cannot flood the totals", async (t) => {
  const { hit, totals } = await running(t);
  const answers = [];
  for (let i = 0; i < 70; i++) answers.push((await hit("view", { page: `/p${i}` })).status);
  assert.equal(answers.filter((status) => status === 429).length, 10);
  assert.equal((await totals())["example.org"].days["2026-12-25"].views.all, 60);
});

test("a field keeps at most 200 values a day, the rest is Other", async (t) => {
  const { hit, totals } = await running(t);
  for (let i = 0; i < 205; i++) await hit("view", { page: `/p${i}`, ip: `198.51.100.${i}` });
  const { page } = (await totals())["example.org"].days["2026-12-25"];
  assert.equal(page.Other, 5);
  assert.equal(Object.keys(page).length, 201);
});

test("the totals need the token and can be narrowed to days", async (t) => {
  const { base, arrive, totals } = await running(t);
  await arrive();
  assert.equal((await fetch(`${base}/stats/export`)).status, 401);
  assert.equal((await fetch(`${base}/stats/export`, { headers: { Authorization: "Bearer wrong" } })).status, 401);
  assert.deepEqual((await totals("?from=2026-12-26"))["example.org"].days, {});
  assert.equal((await fetch(`${base}/stats/health`)).status, 200);
});

test("no address and no key reaches the disk", async (t) => {
  const { arrive, dir, totals } = await running(t);
  await arrive({ ip: "198.51.100.23" });
  const files = readdirSync(dir).map((name) => readFileSync(join(dir, name)).toString("latin1")).join("");
  assert.ok(!files.includes("198.51.100.23"));
  assert.ok(!files.includes("Mozilla/5.0"));
  assert.doesNotMatch(JSON.stringify(await totals()), /198\.51|Mozilla/);
});

test("browser, platform and device from the User-Agent", () => {
  assert.deepEqual(agent(IPHONE), { browser: "Safari", platform: "iPhone", device: "Phone" });
  assert.deepEqual(agent("Mozilla/5.0 (Linux; Android 16; SM-X910) AppleWebKit/537.36 Chrome/143.0 Safari/537.36"), { browser: "Chrome", platform: "Android", device: "Tablet" });
  assert.deepEqual(agent("Mozilla/5.0 (Linux; Android 15; CUBOT P80) AppleWebKit/537.36 Chrome/143.0 Mobile Safari/537.36"), { browser: "Chrome", platform: "Android", device: "Phone" });
  assert.deepEqual(agent(`${CHROME} Edg/143.0`), { browser: "Edge", platform: "Windows", device: "Computer" });
  for (const bot of ["", "curl/8.7", "Mozilla/5.0 HeadlessChrome/143", "facebookexternalhit bot/1", "PetalBot;"]) assert.equal(agent(bot), null, bot);
});

test("the site comes from the Origin header, the language from the first tag", () => {
  assert.equal(siteOf("https://www.example.org", ["example.org"]), "example.org");
  assert.equal(siteOf("https://example-org.translate.goog", ["example.org"]), null);
  assert.equal(language("en-GB,en;q=0.8"), "English");
  assert.equal(language("*"), null);
  assert.equal(language(undefined), null);
});

test("the country trie is walked bit by bit, for IPv4 and IPv6", () => {
  // One node: a leading 0 bit is Germany (56), a leading 1 bit is unknown (0).
  const dir = mkdtempSync(join(tmpdir(), "web-analysis-geo-"));
  const node = Buffer.alloc(6);
  node.writeUIntLE(0xffff00 + 56, 0, 3);
  node.writeUIntLE(0xffff00, 3, 3);
  writeFileSync(join(dir, "v4"), node);
  writeFileSync(join(dir, "v6"), node);
  const country = countryLookup({ v4: join(dir, "v4"), v6: join(dir, "v6") });
  assert.deepEqual(["91.11.0.1", "::ffff:91.11.0.1", "2003:c0::1", "200.1.1.1", "nonsense"].map(country), ["de", "de", "de", null, null]);
  assert.equal(countryLookup({ v4: join(dir, "missing"), v6: join(dir, "missing") })("91.11.0.1"), null);
});
