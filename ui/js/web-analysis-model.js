//! Web analysis (#431), the pure half: a site's daily totals cut to a range,
//! summed, ranked and put into words. The document is the collector's
//! (`examples/web-analysis`), handed over by `/api/web-analysis`:
//!
//!   sites[name] = { days: { "2026-12-26": { visits: {all: 3}, ref: {…}, … } },
//!                   recent: [{ day, time, country, ref, device, platform }],
//!                   history?: { source, from, to },
//!                   comparison?: { with, days: { "2026-12-26": { visits: [ours, theirs], views: [ours, theirs] } } } }
//!
//! Everything in it that a visitor sent -- pages, referring hosts -- is text to
//! be escaped by whoever draws it.

export const RANGES = [
  ["today", "Today"], ["yesterday", "Yesterday"], ["7d", "7 days"], ["30d", "30 days"],
  ["month", "Month"], ["year", "Year"], ["all", "All"], ["custom", "Custom"],
];

/// Data this old was not fetched when it should have been.
export const STALE_MS = 2 * 3600_000;

const DAY = 86400_000;
const at = (day) => Date.parse(`${day}T00:00:00Z`);
const iso = (ms) => new Date(ms).toISOString().slice(0, 10);
export const addDays = (day, n) => iso(at(day) + n * DAY);
const span = (from, to) => Math.round((at(to) - at(from)) / DAY) + 1;

/// Today in the zone the document's days are cut in.
export function today(zone, now = new Date()) {
  try { return new Intl.DateTimeFormat("sv-SE", { timeZone: zone || "UTC", dateStyle: "short" }).format(now); }
  catch { return now.toISOString().slice(0, 10); }
}

/// Every site of the report, one row each, in name order.
export function siteRows(report) {
  return (report?.scopes || []).flatMap((s) => Object.entries(s.sites || {}).map(([site, data]) => ({
    scope: s.scope, site, zone: s.zone, collector: s.collector || null, generated_at: s.generated_at,
    days: data?.days || {}, recent: data?.recent || [], comparison: data?.comparison || null, history: data?.history || null,
  }))).sort((a, b) => a.site.localeCompare(b.site));
}

/// Scopes that declare a file nothing could be read from.
export const problems = (report) => (report?.scopes || []).filter((s) => s.reason).map((s) => ({ scope: s.scope, reason: s.reason }));

/// The days a custom range can name: the first known one to today.
export function bounds(days, now) {
  const first = Object.keys(days).sort()[0];
  return { min: first && first < now ? first : now, max: now };
}

/// `day`, or the nearest one within `bounds`. A year typed digit by digit is
/// 0002 first, and a chart from there would have 24,000 columns.
export const inside = (day, { min, max }) => (day < min ? min : day > max ? max : day);

/// `{ from, to, previous }`, whole days, both ends included. `previous` is the
/// period of the same length before it, null where there is none to compare.
export function rangeOf(range, now, days, custom = {}) {
  const first = Object.keys(days).sort()[0] || now;
  let from = now;
  let to = now;
  if (range === "yesterday") from = to = addDays(now, -1);
  else if (range === "7d") from = addDays(now, -6);
  else if (range === "30d") from = addDays(now, -29);
  else if (range === "month") from = `${now.slice(0, 8)}01`;
  else if (range === "year") from = `${now.slice(0, 5)}01-01`;
  else if (range === "all") from = first;
  else if (range === "custom") {
    const known = bounds(days, now);
    [from, to] = [custom.from || addDays(now, -6), custom.to || now].map((day) => inside(day, known)).sort();
  }
  const length = span(from, to);
  const before = { from: addDays(from, -length), to: addDays(from, -1) };
  // Days before the count began are not zero visits.
  return { from, to, previous: range !== "all" && before.from >= first ? before : null };
}

const within = (days, from, to) => Object.keys(days).filter((d) => d >= from && d <= to).sort();

/// Field to value to count, summed over a range.
export function totals(days, from, to) {
  const out = {};
  for (const day of within(days, from, to)) {
    for (const [field, values] of Object.entries(days[day])) {
      const sum = (out[field] ??= {});
      for (const [value, n] of Object.entries(values)) sum[value] = (sum[value] || 0) + n;
    }
  }
  return out;
}

export const total = (sums, field) => sums[field]?.all || 0;

/// What a range holds of the days an older service counted (`history`), which
/// knew visits but no visitors. Null when it holds none of them; `since` is the
/// first day visitors are known for, null when the whole range is older.
export function borrowed(history, from, to) {
  if (!history || from > history.to || to < history.from) return null;
  return { source: history.source, to: history.to, since: to > history.to ? addDays(history.to, 1) : null };
}

/// What a field came to in the period before, null where that is not known: there
/// is no such period, or one of its days is the older service's and the field is
/// visitors. A sum without those days would be too low to compare with.
export function earlier(row, previous, field) {
  if (!previous || (field === "visitors" && borrowed(row.history, previous.from, previous.to))) return null;
  return total(totals(row.days, previous.from, previous.to), field);
}

/// The chart's columns: a day each, months once there are more than 92 days.
/// A day without an entry had no visits.
export function columns(days, from, to) {
  const monthly = span(from, to) > 92;
  const out = new Map();
  for (let day = from; day <= to; day = addDays(day, 1)) {
    const key = monthly ? day.slice(0, 7) : day;
    const one = out.get(key) || { key, visits: 0, visitors: 0, views: 0 };
    for (const field of ["visits", "visitors", "views"]) one[field] += days[day]?.[field]?.all || 0;
    out.set(key, one);
  }
  return [...out.values()];
}

/// Rows by count, largest first, with their share of the field's sum.
export function ranked(sums, field, name = (v) => v) {
  const entries = Object.entries(sums[field] || {});
  const sum = entries.reduce((n, [, count]) => n + count, 0);
  return entries.map(([value, count]) => ({ value, label: name(value), count, share: sum ? count / sum : 0 }))
    .sort((a, b) => b.count - a.count || String(a.label).localeCompare(String(b.label)));
}

const names = (type) => { try { return new Intl.DisplayNames(["en"], { type }); } catch { return null; } };
const regions = names("region");
export function countryName(code) {
  try { return regions?.of(String(code).toUpperCase()) || code; } catch { return code; }
}

const WEEKDAYS = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

/// Visits by weekday, Monday first, all seven.
export function weekdays(days, from, to) {
  const count = Array(7).fill(0);
  for (const day of within(days, from, to)) count[(new Date(at(day)).getUTCDay() + 6) % 7] += days[day].visits?.all || 0;
  const sum = count.reduce((a, b) => a + b, 0);
  return WEEKDAYS.map((label, i) => ({ value: label, label, count: count[i], share: sum ? count[i] / sum : 0 }));
}

/// Visits by hour of the day, all 24.
export function hours(sums) {
  const sum = Object.values(sums.hour || {}).reduce((a, b) => a + b, 0);
  return Array.from({ length: 24 }, (_, h) => {
    const count = sums.hour?.[h] || 0;
    return { value: String(h), label: `${String(h).padStart(2, "0")}:00`, count, share: sum ? count / sum : 0 };
  });
}

// ------------------------------------------------------- where visits come from

const SEARCH = /(^|\.)(google|bing|duckduckgo|ecosia|qwant|startpage|yahoo|yandex|baidu|brave|kagi|naver|seznam|ask|aol|metager|mojeek)\.[a-z.]+$/;
const SOCIAL = /(^|\.)(facebook\.com|fb\.com|instagram\.com|linkedin\.com|lnkd\.in|twitter\.com|t\.co|x\.com|reddit\.com|youtube\.com|youtu\.be|pinterest\.[a-z.]+|tiktok\.com|xing\.com|whatsapp\.com|wa\.me|telegram\.org|t\.me|threads\.(net|com)|bsky\.app|mastodon\.[a-z.]+|discord\.com|tumblr\.com|medium\.com|substack\.com|news\.ycombinator\.com|meetup\.com|slack\.com|quora\.com|twitch\.tv|vk\.com)$/;

/// Android apps name their package where a browser names a host.
const APPS = {
  "com.google.android.googlequicksearchbox": ["Google app", "Search engines"],
  "com.linkedin.android": ["LinkedIn app", "Social networks"],
  "com.facebook.katana": ["Facebook app", "Social networks"],
  "com.instagram.android": ["Instagram app", "Social networks"],
  "com.twitter.android": ["X app", "Social networks"],
  "com.reddit.frontpage": ["Reddit app", "Social networks"],
  "com.slack": ["Slack app", "Social networks"],
  "org.telegram.messenger": ["Telegram app", "Social networks"],
  "com.google.android.gm": ["Gmail app", "Other sites"],
};
const app = (host) => (Object.hasOwn(APPS, host) ? APPS[host] : null);

export const sourceName = (host) => app(host)?.[0] || host;
export const originOf = (host) => app(host)?.[1] || (SEARCH.test(host) ? "Search engines" : SOCIAL.test(host) ? "Social networks" : "Other sites");

/// Direct, search, social, other: always all four, so a zero is said.
export function origins(sums) {
  const visits = total(sums, "visits");
  const count = { Direct: visits, "Search engines": 0, "Social networks": 0, "Other sites": 0 };
  for (const [host, n] of Object.entries(sums.ref || {})) {
    count[originOf(host)] += n;
    count.Direct -= n;
  }
  count.Direct = Math.max(0, count.Direct);
  return Object.entries(count).map(([label, n]) => ({ value: label, label, count: n, share: visits ? n / visits : 0 }));
}

// ------------------------------------------------------------------ in words

/// `+12 %`, `-30 %`, `±0 %`. Null without a period before it; below five visits
/// then, a percentage would be noise, so the number itself is said.
export function trendText(now, before) {
  if (before === null || before === undefined) return null;
  if (before < 5) return `${before} before`;
  const percent = Math.round((now / before - 1) * 100);
  return `${percent > 0 ? "+" : percent === 0 ? "±" : ""}${percent} %`;
}

export const percentText = (share) => (share > 0 && share < 0.01 ? "<1 %" : `${Math.round(share * 100)} %`);

/// "connected", "no data yet" or "not fetched": what counter.dev calls the
/// connection status.
export function connection(row, now = Date.now()) {
  const age = row.generated_at ? now - Date.parse(row.generated_at) : Infinity;
  if (age > STALE_MS) return { tone: "bad", text: "not fetched for over two hours" };
  return Object.keys(row.days).length ? { tone: "ok", text: "connected" } : { tone: "none", text: "connected, no visits yet" };
}

/// The older service's numbers beside ours, newest first. A day agrees when
/// visits are within 10 % of each other, or within two on a quiet day.
export function comparisonRows(comparison) {
  return Object.entries(comparison?.days || {}).sort(([a], [b]) => b.localeCompare(a)).map(([day, pair]) => {
    const [ours, theirs] = pair.visits;
    return { day, ours, theirs, views: pair.views || null, agrees: Math.abs(ours - theirs) <= Math.max(2, theirs * 0.1) };
  });
}

/// How many of the newest days agree without a break.
export function agreeing(rows) {
  const miss = rows.findIndex((r) => !r.agrees);
  return miss < 0 ? rows.length : miss;
}

// ------------------------------------------------------------------ taking it out

/// A field starting with one of these is a formula to a spreadsheet, and pages
/// and referring hosts are whatever a visitor sent.
const cell = (v) => {
  const text = String(v);
  const safe = /^[=+\-@\t\r]/.test(text) ? `'${text}` : text;
  return /[",\n\r]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
};

/// One line per day, field and value: everything in the range.
export function csv(days, from, to) {
  const lines = ["day,field,value,count"];
  for (const day of within(days, from, to)) {
    for (const field of Object.keys(days[day]).sort()) {
      for (const [value, count] of Object.entries(days[day][field])) lines.push([day, field, value, count].map(cell).join(","));
    }
  }
  return `${lines.join("\n")}\n`;
}

/// What a page of the site carries: `examples/web-analysis/snippet.html`.
export const snippet = (collector) => `<script>
  (function () {
    if (navigator.doNotTrack === "1" || navigator.globalPrivacyControl) return;
    var from = '';
    try { from = new URL(document.referrer).host; } catch (e) {}
    function send(kind) {
      fetch('${collector}/stats/hit', {
        method: 'POST', credentials: 'omit', keepalive: true, referrerPolicy: 'origin',
        body: new URLSearchParams({ kind: kind, page: location.pathname, from: from })
      }).catch(function () {});
    }
    send('view');
    if (from !== location.host) setTimeout(function () { send('visit'); }, 4500);
  })();
</script>`;

export const CONFIG_SNIPPET = `# the scope's .factory/config.yaml
scope:
  web_analysis:
    file: .factory/metrics/web-analysis.json   # written by the scope's own fetch`;
