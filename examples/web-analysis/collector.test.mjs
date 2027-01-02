// node --test examples/web-analysis/collector.test.mjs
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { connect } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { Store, Visitors, agent, countryLookup, handler, language, siteOf } from "./collector.mjs";

const CHROME = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";
const IPHONE = "Mozilla/5.0 (iPhone; CPU iPhone OS 26_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.1 Mobile/15E148 Safari/604.1";
const TOKEN = "test-token";
const SITE = "https://example.org";

async function running(t, more = {}) {
  const dir = mkdtempSync(join(tmpdir(), "web-analysis-"));
  const state = { now: Date.parse("2026-12-25T10:00:00Z") };
  const store = new Store(join(dir, "totals.sqlite"));
  const listener = handler({
    sites: ["example.org", "second.example"], steps: ["click", "click_shop", "offers"], tokenHash: createHash("sha256").update(TOKEN).digest("hex"),
    store, country: (ip) => (ip === "203.0.113.7" ? "de" : null), now: () => state.now, ...more,
  });
  const server = createServer(listener);
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
  t.after(() => server.close());
  const base = `http://127.0.0.1:${server.address().port}`;
  // The bytes as they are: `fetch` tidies an address before it sends it. An error
  // the listener lets out fails the test, as it would end the service.
  const raw = (bytes) => new Promise((done) => {
    let said = "";
    const socket = connect(server.address().port, "127.0.0.1", () => socket.write(bytes, "latin1"));
    socket.on("data", (part) => { said += part; }).on("error", () => {}).on("close", () => done(Number(said.split(" ")[1]) || "no answer"));
    socket.setTimeout(3000, () => socket.destroy());
  });
  // Sends the start of a request and hangs up once the listener has it.
  const cut = (bytes) => new Promise((done) => {
    server.once("connection", (socket) => socket.once("close", () => setImmediate(done)));
    server.once("request", () => setImmediate(() => socket.resetAndDestroy()));
    const socket = connect(server.address().port, "127.0.0.1", () => socket.write(bytes, "latin1")).on("error", () => {});
  });
  const hit = (kind, { page = "/", from = "", step = [], ip = "203.0.113.7", ua = CHROME, origin = SITE, headers = {} } = {}) =>
    fetch(`${base}/stats/hit`, {
      method: "POST", body: new URLSearchParams([["kind", kind], ["page", page], ["from", from], ...step.map((name) => ["step", name])]),
      headers: { Origin: origin, "User-Agent": ua, "X-Forwarded-For": ip, "Accept-Language": "de-DE,de;q=0.9", ...headers },
    });
  const totals = async (query = "") => (await (await fetch(`${base}/stats/export${query}`, { headers: { Authorization: `Bearer ${TOKEN}` } })).json()).sites;
  const arrive = async (more) => { await hit("view", more); state.now += 4500; return hit("visit", more); };
  return { base, dir, state, store, raw, cut, hit, arrive, totals, forget: listener.forget };
}

test("an arrival counts one view, one visit and one visitor, with what the headers say", async (t) => {
  const { arrive, totals } = await running(t);
  const answer = await arrive({ page: "/faq?x=1#top", from: "www.google.com" });
  assert.equal(answer.status, 204);
  assert.equal(answer.headers.get("access-control-allow-origin"), SITE);
  const site = (await totals())["example.org"];
  assert.deepEqual(site.days["2026-12-25"], {
    browser: { Chrome: 1 }, country: { de: 1 }, device: { Computer: 1 }, hour: { 11: 1 }, lang: { German: 1 }, loc: { "/faq": 1 },
    page: { "/faq": 1 }, platform: { Windows: 1 }, ref: { "google.com": 1 }, viewers: { all: 1 }, views: { all: 1 }, visitors: { all: 1 }, visits: { all: 1 },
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

test("a step is totalled once per visitor and day, and leaves visits alone", async (t) => {
  const { hit, state, totals } = await running(t);
  await hit("view");
  await hit("view", { page: "/faq" });
  assert.equal((await hit("step", { step: ["click", "click_shop"] })).status, 204);
  await hit("step", { step: ["click", "click"] });
  await hit("step", { step: ["click"], ip: "198.51.100.8" });
  await hit("step", { step: ["offers"], page: "" }); // from the site's own server, which has no page
  let days = (await totals())["example.org"].days;
  assert.deepEqual(days["2026-12-25"], { page: { "/": 1, "/faq": 1 }, step: { click: 2, click_shop: 1, offers: 1 }, viewers: { all: 1 }, views: { all: 2 } });
  state.now += 24 * 3600_000;
  await hit("step", { step: ["click"] });
  days = (await totals())["example.org"].days;
  assert.deepEqual(days["2026-12-26"], { step: { click: 1 } });
});

test("a step nobody declared, a bot's and an objecting visitor's are not counted", async (t) => {
  const { hit, totals } = await running(t);
  assert.equal((await hit("step", { step: ["anything"] })).status, 400);
  assert.equal((await hit("step", { step: ["click", "anything"] })).status, 400);
  assert.equal((await hit("step")).status, 400);
  await hit("step", { step: ["click"], ua: "curl/8.7" });
  await hit("step", { step: ["click"], headers: { DNT: "1" } });
  assert.deepEqual((await totals())["example.org"].days["2026-12-25"], { skipped: { "bot step": 1, "objection step": 1 } });
});

test("the keys are gone at midnight without waiting for the next visitor", () => {
  const visitors = new Visitors();
  const key = visitors.key("example.org", "2026-12-25", "203.0.113.7", CHROME);
  visitors.touch(key, 0);
  const { secret } = visitors;
  visitors.turn("2026-12-25");
  assert.equal(visitors.seen.size, 1);
  visitors.turn("2026-12-26");
  assert.equal(visitors.seen.size, 0);
  assert.notDeepEqual(visitors.secret, secret);
});

test("the service's own clock ends the day", async (t) => {
  const { hit, state, totals, forget } = await running(t);
  await hit("view");
  forget();
  await hit("view");
  assert.equal((await totals())["example.org"].days["2026-12-25"].viewers.all, 1);
  state.now += 24 * 3600_000;
  forget();
  await hit("view");
  assert.equal((await totals())["example.org"].days["2026-12-26"].viewers.all, 1);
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

test("bots and visitors who object are not counted, only how many were left out", async (t) => {
  const { hit, totals } = await running(t);
  await hit("visit", { ua: "Mozilla/5.0 (compatible; Googlebot/2.1)" });
  await hit("visit", { headers: { DNT: "1" } });
  await hit("view", { headers: { "Sec-GPC": "1" } });
  assert.deepEqual((await totals())["example.org"].days["2026-12-25"], { skipped: { "bot visit": 1, "objection view": 1, "objection visit": 1 } });
});

test("local requests and translations never produce visits, even with a matching site configured", async (t) => {
  const { hit, totals } = await running(t);
  for (const ip of ["127.0.0.1", "::1", "::ffff:127.0.0.1", ""]) {
    assert.equal((await hit("view", { ip })).status, 204);
  }
  assert.deepEqual((await totals())["example.org"].days, {});
  for (const host of ["localhost", "example-org.translate.goog", "translate.googleusercontent.com"]) {
    assert.equal(siteOf("https://" + host, [host]), null);
  }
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

test("no request ends the service, however broken its address, headers or body", async (t) => {
  const { raw, hit, totals } = await running(t);
  const ends = "Host: x\r\nConnection: close\r\n";
  for (const target of ["//", "///", "//:99999999/../stats/hit", "//[", "//%", "/\\\\", "http://[/", "http://a:99999/"]) {
    assert.equal(await raw(`GET ${target} HTTP/1.1\r\n${ends}\r\n`), 400, `GET ${target}`);
    assert.equal(await raw(`POST ${target} HTTP/1.1\r\n${ends}Origin: ${SITE}\r\nContent-Length: 0\r\n\r\n`), 400, `POST ${target}`);
  }
  const post = (headers, body = "kind=view&page=/") => raw(`POST /stats/hit HTTP/1.1\r\n${ends}${headers}Content-Length: ${body.length}\r\n\r\n${body}`);
  const who = `User-Agent: ${CHROME}\r\nX-Forwarded-For: 203.0.113.7\r\n`;
  for (const origin of ["", "null", "http://[", "https://", `${SITE}, ${SITE}`]) assert.equal(await post(`${who}Origin: ${origin}\r\n`), 403, origin);
  assert.equal(await post(`${who}Origin: ${SITE}/\xff\r\n`), 204);
  for (const ip of ["", ",,,", "203.0.113.7:80", "[::1]"]) assert.equal(await post(`User-Agent: ${CHROME}\r\nX-Forwarded-For: ${ip}\r\nOrigin: ${SITE}\r\n`), 204, ip);
  assert.equal(await post(`${who}Origin: ${SITE}\r\nAccept-Language: xx-\xff;q=\r\n`, "kind=visit&page=/%ff%&from=%00..&from"), 204);
  assert.equal(await post(`${who}Origin: ${SITE}\r\n`, "%"), 400);
  const key = `Authorization: Bearer ${TOKEN}\r\n`;
  for (const query of ["from=%00%ff&to=9999-99-99%0a", "from&from=&&&=??", "from=0000-00-00&to=%F0"]) {
    assert.equal(await raw(`GET /stats/export?${query} HTTP/1.1\r\n${ends}${key}\r\n`), 200, query);
  }
  assert.equal(await raw(`GET /stats/export HTTP/1.1\r\n${ends}Authorization: Bearer \xff\r\n\r\n`), 401);
  assert.equal((await hit("view")).status, 204);
  assert.deepEqual((await totals())["example.org"].days["2026-12-25"].views, { all: 2 });
});

test("a sender who hangs up half way does not end the service either", async (t) => {
  const { base, cut, totals } = await running(t);
  for (const [path, origin] of [["/stats/hit", SITE], ["/stats/hit", "https://evil.example"], ["/anything", SITE]]) {
    await cut(`POST ${path} HTTP/1.1\r\nHost: x\r\nOrigin: ${origin}\r\nUser-Agent: ${CHROME}\r\nX-Forwarded-For: 203.0.113.7\r\nContent-Length: 500\r\n\r\nkind=view&page=/`);
  }
  assert.equal((await fetch(`${base}/stats/health`)).status, 200);
  assert.deepEqual((await totals())["example.org"].days, {});
});

test("a database that fails is a 500, and neither the address nor the request is logged", async (t) => {
  const { base, store, hit } = await running(t);
  const said = t.mock.method(console, "error", () => {});
  store.export = store.count = () => { throw Object.assign(new Error("locked: 203.0.113.7 /secret-page"), { code: "ERR_SQLITE_ERROR" }); };
  assert.equal((await fetch(`${base}/stats/export`, { headers: { Authorization: `Bearer ${TOKEN}` } })).status, 500);
  assert.equal((await hit("view", { page: "/secret-page" })).status, 500);
  assert.deepEqual(said.mock.calls.map((call) => call.arguments), [["request failed: ERR_SQLITE_ERROR"], ["request failed: ERR_SQLITE_ERROR"]]);
  assert.equal((await fetch(`${base}/stats/health`)).status, 200);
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

test("crawlers that run a page's scripts are bots, whatever browser they name", () => {
  const chrome = "AppleWebKit/537.36 (KHTML, like Gecko) Chrome/149.0.0.0";
  for (const bot of [
    `Mozilla/5.0 (Linux; Android 6.0.1; Nexus 5X Build/MMB29P) ${chrome} Mobile Safari/537.36 (compatible; Google-InspectionTool/1.0;)`,
    `Mozilla/5.0 (Linux; Android 6.0.1; Nexus 5X Build/MMB29P) ${chrome} Mobile Safari/537.36 (compatible; GoogleOther)`,
    "GoogleOther-Image/1.0",
    `Mozilla/5.0 (X11; Linux x86_64) ${chrome} Safari/537.36 GTmetrix`,
    "facebookexternalhit/1.1 (+http://www.facebook.com/externalhit_uatext.php)",
    "Mozilla/5.0 AppleWebKit/537.36 (KHTML, like Gecko; compatible; Googlebot/2.1; +http://www.google.com/bot.html) Chrome/149.0.0.0 Safari/537.36",
    "AdsBot-Google (+http://www.google.com/adsbot.html)", "Mozilla/5.0 (compatible; my_bot_2)",
  ]) assert.equal(agent(bot), null, bot);
});

test("no browser a person uses is taken for a bot", () => {
  const ios = "AppleWebKit/605.1.15 (KHTML, like Gecko)";
  const android = "AppleWebKit/537.36 (KHTML, like Gecko)";
  for (const [ua, browser, device] of [
    [CHROME, "Chrome", "Computer"], [IPHONE, "Safari", "Phone"],
    [`Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) ${ios} Version/26.1 Safari/605.1.15`, "Safari", "Computer"],
    ["Mozilla/5.0 (X11; Linux x86_64; rv:146.0) Gecko/20100101 Firefox/146.0", "Firefox", "Computer"],
    ["Mozilla/5.0 (Android 15; Mobile; rv:146.0) Gecko/146.0 Firefox/146.0", "Firefox", "Phone"],
    [`Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) ${ios} FxiOS/146.0 Mobile/15E148 Safari/605.1.15`, "Firefox", "Phone"],
    [`Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) ${ios} CriOS/143.0.7499.92 Mobile/15E148 Safari/604.1`, "Chrome", "Phone"],
    [`${CHROME} Edg/143.0.0.0`, "Edge", "Computer"],
    [`Mozilla/5.0 (Linux; Android 10; HD1913) ${android} Chrome/143.0.7499.52 Mobile Safari/537.36 EdgA/143.0.3650.66`, "Edge", "Phone"],
    [`Mozilla/5.0 (Linux; Android 10; K) ${android} SamsungBrowser/29.0 Chrome/136.0.0.0 Mobile Safari/537.36`, "Samsung", "Phone"],
    // Opened from a post inside Facebook or Instagram.
    [`Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) ${ios} Mobile/22H20 [FBAN/FBIOS;FBAV/542.0.0.44.92;FBBV/838274639;FBDV/iPhone14,5;FBMD/iPhone;FBSN/iOS;FBSV/18.7;FBSS/3;FBID/phone;FBLC/de_DE;FBOP/5;FBRV/840127301]`, "Unknown", "Phone"],
    [`Mozilla/5.0 (Linux; Android 15; SM-S921B Build/AP3A.240905.015.A2; wv) ${android} Version/4.0 Chrome/143.0.7499.52 Mobile Safari/537.36 [FB_IAB/FB4A;FBAV/542.0.0.46.151;IABMV/1;]`, "Chrome", "Phone"],
    [`Mozilla/5.0 (iPhone; CPU iPhone OS 18_7 like Mac OS X) ${ios} Mobile/22H20 Instagram 410.0.0.29.70 (iPhone14,5; iOS 18_7; de_DE; de; scale=3.00; 1170x2532; 838274639; IABMV/1)`, "Unknown", "Phone"],
    [`Mozilla/5.0 (Linux; Android 15; SM-S921B Build/AP3A.240905.015.A2; wv) ${android} Version/4.0 Chrome/143.0.7499.52 Mobile Safari/537.36 Instagram 410.0.0.53.71 Android (35/15; 480dpi; 1080x2116; samsung; SM-S921B; e1s; s5e9945; de_DE; 838274639; IABMV/1)`, "Chrome", "Phone"],
    // Cubot's phones, as their makers write them.
    [`Mozilla/5.0 (Linux; Android 6.0; CUBOT_NOTE_S Build/MRA58K) ${android} Chrome/106.0.0.0 Mobile Safari/537.36`, "Chrome", "Phone"],
    [`Mozilla/5.0 (Linux; Android 13; CUBOT KINGKONG) ${android} Chrome/143.0.0.0 Mobile Safari/537.36`, "Chrome", "Phone"],
  ]) {
    const who = agent(ua);
    assert.ok(who, ua);
    assert.deepEqual([who.browser, who.device], [browser, device], ua);
  }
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
