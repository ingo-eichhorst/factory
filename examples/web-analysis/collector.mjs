// Counts visits to public sites and keeps nothing but totals.
//
// One small HTTP service for a public server, behind a reverse proxy that sets
// X-Forwarded-For. A measured page reports to it (snippet.html); Factory
// fetches the totals with a token. It never calls Factory.
//
//   POST /stats/hit      from a measured page: kind=view|visit|compare, page, from
//                        or kind=step, step=<name> once or more
//   GET  /stats/export   the totals, for the holder of the token
//   GET  /stats/health   200 while it runs
//
// What it does with an IP address: it looks up the country and builds a key
// from the address and the browser's name, to count a visitor once a day. The
// key is an HMAC with a random secret that exists only in memory and is thrown
// away at midnight, together with the keys. Neither the address nor the key is
// written to disk or to a log.
//
// A step is something a visitor did on the way to a goal, such as opening the
// purchase page: a name from WEB_ANALYSIS_STEPS, totalled once per visitor and
// day. A server behind the site may report one for its visitor; it passes on the
// visitor's address, User-Agent and objection, and the site as `Origin`.
//
// A visit is counted as counter.dev counts it: an arrival from another site
// (or none) that stayed 4.5 seconds, once per session. counter.dev marks the
// session in the browser's sessionStorage; this one stores nothing there, so a
// session here is a visitor's activity without a pause of 30 minutes.
//
// `compare` is for a page that loads the service being replaced only after
// consent: the page sends it when that service counts, and it is totalled apart,
// once per session. All visits could never agree with the visits of those who
// consented.
import { createHash, createHmac, randomBytes, timingSafeEqual } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { isIP } from "node:net";
import { DatabaseSync } from "node:sqlite";
import { pathToFileURL } from "node:url";

const SESSION_MS = 30 * 60_000;
const MAX_BODY = 2048;
const MAX_VALUES = 200;      // different values of one field on one day; the rest is "Other"
const MAX_VISITORS = 50_000; // keys held in memory
const HITS_PER_MINUTE = 60;  // of one visitor
const RECENT = 30;

// ------------------------------------------------------------ the request

// Facebook's and Instagram's in-app browsers are visitors: they say FBAN, FBAV or
// Instagram, never facebookexternalhit. So are Cubot's phones ("CUBOT_NOTE_S").
const BOT = /(?<!cu)bot(?![a-z0-9])|google-inspectiontool|googleother|gtmetrix|facebookexternalhit|crawl|spider|slurp|headless|lighthouse|pagespeed|preview|monitor|uptime|scrap|curl|wget|python|go-http|java\/|okhttp|axios|node-fetch|undici|phantom|selenium|playwright|puppeteer/i;

/** Browser, platform and device from the User-Agent, under counter.dev's names. */
export function agent(ua) {
  if (!ua || BOT.test(ua)) return null;
  const has = (pattern) => pattern.test(ua);
  let platform = "Unknown";
  if (has(/iPhone|iPod/)) platform = "iPhone";
  else if (has(/iPad/)) platform = "iPad";
  else if (has(/Android/)) platform = "Android";
  else if (has(/Windows/)) platform = "Windows";
  else if (has(/Macintosh|Mac OS X/)) platform = "Mac";
  else if (has(/Linux|X11|CrOS/)) platform = "Linux";
  let browser = "Unknown";
  if (has(/Edg(e|A|iOS)?\//)) browser = "Edge";
  else if (has(/OPR\/|Opera|OPiOS/)) browser = "Opera";
  else if (has(/SamsungBrowser/)) browser = "Samsung";
  else if (has(/Firefox|FxiOS/)) browser = "Firefox";
  else if (has(/Chrome|CriOS|Chromium/)) browser = "Chrome";
  else if (has(/Safari/)) browser = "Safari";
  else if (has(/MSIE|Trident/)) browser = "IE";
  let device = "Computer";
  if (platform === "iPad" || has(/Tablet/) || (platform === "Android" && !has(/Mobile/))) device = "Tablet";
  else if (platform === "iPhone" || has(/Mobile/)) device = "Phone";
  return { browser, platform, device };
}

const languages = new Intl.DisplayNames(["en"], { type: "language" });

export function language(header) {
  const tag = /^\s*([a-z]{2,3})\b/i.exec(header || "")?.[1]?.toLowerCase();
  if (!tag) return null;
  try {
    const name = languages.of(tag);
    return name === tag ? null : name;
  } catch { return null; }
}

/** "aidevelopercards.com" from an Origin header, null when it is not a page we measure. */
export function siteOf(origin, sites) {
  let host;
  try {
    const url = new URL(origin);
    if (!["http:", "https:"].includes(url.protocol)) return null;
    host = url.hostname.replace(/^www\./, "");
  } catch { return null; }
  if (host === "localhost" || host.endsWith(".localhost") || isIP(host.replace(/^\[|\]$/g, ""))) return null;
  if (/(^|\.)(translate\.goog|translate\.googleusercontent\.com|translate\.google\.com|translate\.yandex\.com)$/.test(host)) return null;
  return sites.includes(host) ? host : null;
}

const cleanPage = (page) => {
  const path = String(page || "").split(/[?#]/)[0];
  return path.startsWith("/") && !/[\u0000-\u001f\u007f]/.test(path) ? path.slice(0, 256) : null;
};
const cleanHost = (host) => (/^[a-z0-9.-]{1,253}(:\d+)?$/i.test(host || "") && host.includes(".") ? host.toLowerCase().replace(/:\d+$/, "").replace(/^www\./, "") : null);

// ------------------------------------------------------------- the country
//
// The country edition of the GeoIP format, as Ubuntu's `geoip-database` ships
// it: a binary trie with two little-endian 24-bit records per node. A record
// from 0xFFFF00 up is a country's index in the library's list.

const COUNTRY = 0xffff00;
const CODES = ("-- AP EU AD AE AF AG AI AL AM CW AO AQ AR AS AT AU AW AZ BA BB BD BE BF BG BH BI BJ BM BN BO BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CX CY CZ DE DJ DK DM DO DZ " +
  "EC EE EG EH ER ES ET FI FJ FK FM FO FR SX GA GB GD GE GF GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IN IO IQ IR IS IT JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY " +
  "MA MC MD MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR ST SV SY SZ " +
  "TC TD TF TG TH TJ TK TM TN TO TL TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT RS ZA ZM ME ZW A1 A2 O1 AX GG IM JE BL MF BQ SS O1").split(" ");

function bits(ip) {
  if (isIP(ip) === 4) return ip.split(".").map((n) => Number(n).toString(2).padStart(8, "0")).join("");
  const [head, tail] = ip.split("%")[0].split("::");
  const groups = (part) => (part ? part.split(":") : []).flatMap((g) => {
    if (!g.includes(".")) return [parseInt(g, 16)];
    const [a, b, c, d] = g.split(".").map(Number);
    return [a * 256 + b, c * 256 + d];
  });
  const left = groups(head);
  const right = tail === undefined ? [] : groups(tail);
  return [...left, ...Array(8 - left.length - right.length).fill(0), ...right].map((n) => n.toString(2).padStart(16, "0")).join("");
}

export function countryLookup(files) {
  const read = (path) => { try { return readFileSync(path); } catch { return null; } };
  const tries = { 4: read(files.v4), 6: read(files.v6) };
  return (ip) => {
    const mapped = /^::ffff:(\d+\.\d+\.\d+\.\d+)$/i.exec(ip)?.[1] || ip;
    const trie = tries[isIP(mapped)];
    if (!trie) return null;
    let node = 0;
    for (const bit of bits(mapped)) {
      const at = node * 6 + (bit === "1" ? 3 : 0);
      if (at + 3 > trie.length) return null;
      node = trie.readUIntLE(at, 3);
      if (node >= COUNTRY) {
        const code = CODES[node - COUNTRY];
        return code && /^[A-Z]{2}$/.test(code) && !["AP", "EU"].includes(code) ? code.toLowerCase() : null;
      }
    }
    return null;
  };
}

// -------------------------------------------------------------- the totals

export class Store {
  constructor(path) {
    this.db = new DatabaseSync(path);
    this.db.exec(`PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 2000;
      CREATE TABLE IF NOT EXISTS totals (site TEXT, day TEXT, field TEXT, value TEXT, count INTEGER NOT NULL, PRIMARY KEY (site, day, field, value)) WITHOUT ROWID;
      CREATE TABLE IF NOT EXISTS recent (id INTEGER PRIMARY KEY, site TEXT, day TEXT, time TEXT, country TEXT, ref TEXT, device TEXT, platform TEXT);`);
    this.known = this.db.prepare("SELECT 1 FROM totals WHERE site = ? AND day = ? AND field = ? AND value = ?");
    this.values = this.db.prepare("SELECT count(*) AS n FROM totals WHERE site = ? AND day = ? AND field = ?");
    this.add = this.db.prepare("INSERT INTO totals VALUES (?, ?, ?, ?, 1) ON CONFLICT DO UPDATE SET count = count + 1");
  }

  count(site, day, fields) {
    for (const [field, raw] of Object.entries(fields)) {
      if (raw === null || raw === undefined || raw === "") continue;
      let value = String(raw);
      if (!this.known.get(site, day, field, value) && this.values.get(site, day, field).n >= MAX_VALUES) value = "Other";
      this.add.run(site, day, field, value);
    }
  }

  remember(site, day, time, visit) {
    this.db.prepare("INSERT INTO recent (site, day, time, country, ref, device, platform) VALUES (?, ?, ?, ?, ?, ?, ?)")
      .run(site, day, time, visit.country, visit.ref, visit.device, visit.platform);
    this.db.prepare("DELETE FROM recent WHERE site = ? AND id NOT IN (SELECT id FROM recent WHERE site = ? ORDER BY id DESC LIMIT ?)").run(site, site, RECENT);
  }

  export(sites, from, to) {
    const out = Object.fromEntries(sites.map((site) => [site, { days: {}, recent: [] }]));
    const rows = this.db.prepare("SELECT * FROM totals WHERE day >= ? AND day <= ? ORDER BY day, field, count DESC").all(from, to);
    for (const { site, day, field, value, count } of rows) {
      if (!out[site]) continue;
      const fields = (out[site].days[day] ??= {});
      (fields[field] ??= {})[value] = count;
    }
    for (const site of sites) {
      out[site].recent = this.db.prepare("SELECT day, time, country, ref, device, platform FROM recent WHERE site = ? ORDER BY id DESC").all(site);
    }
    return out;
  }
}

/** Visitors of the current day, in memory only. */
export class Visitors {
  constructor() { this.day = null; }

  /** Forgets everybody when the day is over. */
  turn(day) {
    if (day === this.day) return;
    this.day = day;
    this.secret = randomBytes(32);
    this.seen = new Map();
  }

  key(site, day, ip, ua) {
    this.turn(day);
    return createHmac("sha256", this.secret).update(`${site}\n${ip}\n${ua}`).digest("base64url");
  }

  /** The visitor's record, null when there are too many or one sends too much. */
  touch(key, now) {
    let one = this.seen.get(key);
    if (!one) {
      if (this.seen.size >= MAX_VISITORS) return null;
      this.seen.set(key, one = { viewed: false, visited: false, counted: false, compared: false, steps: new Set(), session: 0, minute: 0, hits: 0 });
    }
    const minute = Math.floor(now / 60_000);
    if (one.minute !== minute) Object.assign(one, { minute, hits: 0 });
    return ++one.hits > HITS_PER_MINUTE ? null : one;
  }
}

// ------------------------------------------------------------- the service

export function clock(zone) {
  const format = new Intl.DateTimeFormat("sv-SE", { timeZone: zone, dateStyle: "short", timeStyle: "medium" });
  return (now) => {
    const [day, time] = format.format(now).split(" ");
    return { day, time: time.slice(0, 5), hour: String(Number(time.slice(0, 2))) };
  };
}

export function handler({ sites, steps = [], tokenHash, store, country = () => null, zone = "Europe/Berlin", now = Date.now }) {
  const at = clock(zone);
  const visitors = new Visitors();
  const wanted = Buffer.from(tokenHash, "hex");
  if (wanted.length !== 32) throw new Error("the token's SHA-256 must be 64 hex digits");

  function hit(site, headers, form) {
    const moment = now();
    const { day, time, hour } = at(moment);
    const kind = form.get("kind");
    const page = cleanPage(form.get("page"));
    const named = form.getAll("step");
    if (kind === "step" ? !named.length || !named.every((name) => steps.includes(name)) : !["view", "visit", "compare"].includes(kind) || !page) return 400;
    const ua = headers["user-agent"] || "";
    const who = agent(ua);
    if (!who) { store.count(site, day, { skipped: `bot ${kind}` }); return 204; }
    // A browser's objection (Art. 21(5) GDPR): not counted as a visitor, only as an objection.
    if (headers.dnt === "1" || headers["sec-gpc"] === "1") { store.count(site, day, { skipped: `objection ${kind}` }); return 204; }
    const ip = (headers["x-forwarded-for"] || "").split(",").at(-1).trim();
    if (!isIP(ip) || ip === "::1" || /^(?:::ffff:)?127\./i.test(ip)) return 204;
    const one = visitors.touch(visitors.key(site, day, ip, ua), moment);
    if (!one) return 429;

    if (kind === "step") {
      for (const name of new Set(named)) {
        if (one.steps.has(name)) continue;
        one.steps.add(name);
        store.count(site, day, { step: name });
      }
      return 204;
    }

    const active = moment - one.session < SESSION_MS;
    one.session = moment;
    if (kind === "view") {
      // The page load of an arrival opens the session its visit is counted in.
      if (!active) one.counted = one.compared = false;
      store.count(site, day, { views: "all", viewers: one.viewed ? null : "all", page });
      one.viewed = true;
      return 204;
    }
    const mark = kind === "visit" ? "counted" : "compared";
    if (active && one[mark]) return 204;
    const ref = cleanHost(form.get("from"));
    if (ref === site) return 204;
    if (!active) one.counted = one.compared = false;
    one[mark] = true;
    if (kind === "compare") { store.count(site, day, { compared: "all" }); return 204; }
    const visit = { ...who, ref, country: country(ip), lang: language(headers["accept-language"]) };
    store.count(site, day, { visits: "all", visitors: one.visited ? null : "all", hour, loc: page, ...visit });
    one.visited = true;
    store.remember(site, day, time, visit);
    return 204;
  }

  const allowed = (header) => {
    const token = /^Bearer (.+)$/.exec(header || "")?.[1];
    return !!token && timingSafeEqual(createHash("sha256").update(token).digest(), wanted);
  };

  // An error thrown in a listener ends the process, so none may leave it, whatever
  // a request holds or the database does. Its text can hold the request: only its
  // name is logged.
  const guarded = (answer, work) => {
    try { work(); }
    catch (error) { console.error(`request failed: ${error.code || error.name}`); answer(500); }
  };

  const listener = (request, response) => {
    const answer = (status, body, headers = {}) => {
      response.writeHead(status, { "Cache-Control": "no-store", ...(body ? { "Content-Type": "application/json" } : {}), ...headers });
      response.end(body ? JSON.stringify(body) : undefined);
    };
    guarded(answer, () => respond(request, answer));
  };

  function respond(request, answer) {
    const url = URL.parse(request.url, "http://collector");
    if (!url) return answer(400, { error: "not an address" }); // `GET //`
    if (request.method === "GET" && url.pathname === "/stats/health") return answer(200, { ok: true });
    if (request.method === "GET" && url.pathname === "/stats/export") {
      if (!allowed(request.headers.authorization)) return answer(401, { error: "token required" });
      const day = (name, fallback) => (/^\d{4}-\d{2}-\d{2}$/.test(url.searchParams.get(name) || "") ? url.searchParams.get(name) : fallback);
      return answer(200, { version: 1, generated_at: new Date(now()).toISOString(), zone, sites: store.export(sites, day("from", "0000-00-00"), day("to", "9999-99-99")) });
    }
    if (request.method !== "POST" || url.pathname !== "/stats/hit") return answer(404, { error: "not found" });

    const site = siteOf(request.headers.origin, sites);
    if (!site) { request.resume(); return answer(403, { error: "not a measured site" }); }
    const cors = { "Access-Control-Allow-Origin": request.headers.origin, Vary: "Origin" };
    let body = "";
    let over = false;
    request.setEncoding("utf8");
    request.on("data", (part) => { over ||= body.length + part.length > MAX_BODY; if (!over) body += part; });
    request.on("error", () => {});
    request.on("end", () => guarded(answer, () => answer(over ? 413 : hit(site, request.headers, new URLSearchParams(body)), null, cors)));
  }

  // Without it the keys of the last visitor would stay until the next one comes.
  listener.forget = () => visitors.turn(at(now()).day);
  return listener;
}

if (import.meta.url === pathToFileURL(process.argv[1] || "").href) {
  const env = process.env;
  const sites = (env.WEB_ANALYSIS_SITES || "").split(/[\s,]+/).filter(Boolean);
  if (!sites.length || !env.WEB_ANALYSIS_TOKEN_SHA256 || !env.WEB_ANALYSIS_DB) {
    console.error("WEB_ANALYSIS_SITES, WEB_ANALYSIS_TOKEN_SHA256 and WEB_ANALYSIS_DB are needed");
    process.exit(2);
  }
  const geo = env.WEB_ANALYSIS_GEOIP || "/usr/share/GeoIP";
  const steps = (env.WEB_ANALYSIS_STEPS || "").split(/[\s,]+/).filter(Boolean);
  const listener = handler({
    sites, steps, tokenHash: env.WEB_ANALYSIS_TOKEN_SHA256, zone: env.WEB_ANALYSIS_ZONE || "Europe/Berlin",
    store: new Store(env.WEB_ANALYSIS_DB), country: countryLookup({ v4: `${geo}/GeoIP.dat`, v6: `${geo}/GeoIPv6.dat` }),
  });
  setInterval(listener.forget, 30_000).unref();
  const server = createServer({ requestTimeout: 10_000, headersTimeout: 10_000, maxHeaderSize: 8192 }, listener);
  const port = Number(env.WEB_ANALYSIS_PORT || 3110);
  server.listen(port, "127.0.0.1", () => console.log(`web-analysis on 127.0.0.1:${port} for ${sites.join(", ")}`));
  for (const signal of ["SIGTERM", "SIGINT"]) process.on(signal, () => server.close(() => process.exit(0)));
}
