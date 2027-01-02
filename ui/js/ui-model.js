//! The pure half of the shared helpers in `ui.js` (#403): how a time, a
//! number, an id, a path and the small shared widgets are written. No DOM, so
//! `ui/tests` can read every answer. Every string that ends up as markup is
//! escaped here with `esc`.

import { esc } from "./core.js";

/// What stands for a value nobody has: never a zero, never blank.
export const NONE = "—";

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const two = (n) => String(n).padStart(2, "0");

/// A date for anything parseable, `null` otherwise -- `new Date(null)` is 1970.
function parse(iso) {
  if (iso === null || iso === undefined || iso === "") return null;
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? null : d;
}

/// "22 Dec, 11:55" in the reader's own time zone, with the year when it is not
/// the current one. Built by hand so it reads the same in every browser.
export function formatTime(iso, now = new Date()) {
  const d = parse(iso);
  if (!d) return NONE;
  const year = d.getFullYear() === now.getFullYear() ? "" : ` ${d.getFullYear()}`;
  return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}, ${two(d.getHours())}:${two(d.getMinutes())}`;
}

/// "just now", "5m ago", "in 3h", "12d ago".
export function formatRelative(iso, now = new Date()) {
  const d = parse(iso);
  if (!d) return NONE;
  const secs = (now.getTime() - d.getTime()) / 1000;
  const s = Math.abs(secs);
  if (s < 45) return "just now";
  const span = s < 3570 ? `${Math.max(1, Math.round(s / 60))}m`
    : s < 84600 ? `${Math.round(s / 3600)}h`
      : `${Math.round(s / 86400)}d`;
  return secs >= 0 ? `${span} ago` : `in ${span}`;
}

const units = (secs) => [[Math.floor(secs / 3600), "h"], [Math.floor((secs % 3600) / 60), "m"], [secs % 60, "s"]];

/// A length of time to the second: "45s", "1m 34s", "1h 02m 05s". For a
/// measurement that is compared with another; `shortSpan` rounds to minutes.
export function exactSpan(secs) {
  if (secs === null || secs === undefined || !Number.isFinite(Number(secs))) return NONE;
  const parts = units(Math.max(0, Math.round(secs)));
  const from = parts.findIndex(([n]) => n > 0);
  return parts.slice(from < 0 ? 2 : from).map(([n, unit], i) => `${i ? two(n) : n}${unit}`).join(" ");
}

/// A round length on an axis, without the parts that are nothing: "5m", "1h 30m".
export function tickSpan(secs) {
  return units(secs).filter(([n]) => n > 0).map(([n, unit]) => `${n}${unit}`).join(" ") || "0";
}

/// "24 Nov", with the year when it is not this one -- a period's edge, where
/// the hour says nothing (#415).
export function formatDay(iso, now = new Date()) {
  const d = parse(iso);
  if (!d) return NONE;
  const year = d.getFullYear() === now.getFullYear() ? "" : ` ${d.getFullYear()}`;
  return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}`;
}

/// A `<time>` with the exact stamp, as it arrived, in its tooltip.
export function timeHtml(iso, { relative = false } = {}, now = new Date()) {
  if (!parse(iso)) return NONE;
  const text = relative ? formatRelative(iso, now) : formatTime(iso, now);
  return `<time datetime="${esc(iso)}" title="${esc(iso)}">${esc(text)}</time>`;
}

/// At most `maxDigits` decimals, grouped thousands. A value too small to show
/// at that precision keeps two significant digits rather than reading as "0":
/// something is not nothing.
export function formatNum(value, maxDigits = 2) {
  if (value === null || value === undefined || value === "") return NONE;
  const n = Number(value);
  if (!Number.isFinite(n)) return NONE;
  const options = n !== 0 && Math.abs(n) < 10 ** -maxDigits
    ? { maximumSignificantDigits: 2 }
    : { maximumFractionDigits: maxDigits };
  const text = n.toLocaleString("en-GB", options);
  return text === "-0" ? "0" : text;
}

/// `path` as read from the instance `root`: relative inside it (the root
/// itself is "."), untouched outside it. Segment boundaries only, so
/// `/a/root-x` is not inside `/a/root`.
export function relativeTo(path, root) {
  const p = String(path ?? "");
  const r = String(root ?? "").replace(/\/+$/, "");
  if (!r) return p;
  if (p === r || p === `${r}/`) return ".";
  return p.startsWith(`${r}/`) ? p.slice(r.length + 1) : p;
}

/// The first eight characters, as a button that copies the whole id.
export function shortIdHtml(id) {
  if (!id) return NONE;
  const full = String(id);
  return `<button type="button" class="short-id" data-copy-id="${esc(full)}" title="${esc(full)} · click to copy" aria-label="Copy id ${esc(full)}">${esc(full.slice(0, 8))}</button>`;
}

/// A data key as an attribute name: `taskId` and `task-id` both write
/// `data-task-id`. Anything that is not a plain name is dropped.
function dataAttrs(data) {
  return Object.entries(data || {}).map(([key, value]) => {
    const name = key.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
    if (!/^[a-z][a-z0-9-]*$/.test(name) || name === "action" || value === undefined || value === null) return "";
    return ` data-${name}="${esc(value)}"`;
  }).join("");
}

/// What tells one menu from another across a re-render: what it offers, and on
/// what. Labels are left out so a menu survives its own wording changing.
export function menuKey(items) {
  return JSON.stringify((items || []).map((i) => [i.action, i.data || null]));
}

/// The `…` button and its (closed) list. See `menu` in `ui.js`.
export function menuHtml(items, { label = "More actions" } = {}) {
  const list = (items || []).filter(Boolean);
  if (!list.length) return "";
  const rows = list.map((i) => `<button type="button" role="menuitem" tabindex="-1" class="menu-item${i.danger ? " danger" : ""}" data-action="${esc(i.action)}"${dataAttrs(i.data)}${i.title ? ` title="${esc(i.title)}"` : ""}${i.disabled ? " disabled" : ""}>${esc(i.label)}</button>`).join("");
  return `<span class="menu" data-menu-key="${esc(menuKey(list))}">`
    + `<button type="button" class="menu-btn" aria-haspopup="menu" aria-expanded="false" aria-label="${esc(label)}" title="${esc(label)}">…</button>`
    + `<span class="menu-list" role="menu" hidden>${rows}</span></span>`;
}

/// `text` as markup whose blank lines take no room while the fold is closed:
/// a clamp that ends on one would show a lone "…". Only hidden, never removed,
/// so the opened text is the original to the character (#403).
function withoutGaps(text, format) {
  const parts = String(text ?? "").split(/(^(?:[ \t]*\r?\n)+|(?<=\n)(?:[ \t]*\r?\n)+|\s+$)/);
  return parts.map((part, i) => (i % 2 ? `<span class="fold-gap">${esc(part)}</span>` : format(part))).join("");
}

/// A clamped block and its "Show more" button, hidden until `ui.js` has seen
/// that the text really overflows. An `open` one is drawn open.
export function foldHtml(text, lines, key, open, format = esc) {
  const n = Math.max(1, Math.floor(Number(lines) || 2));
  return `<div class="fold${open ? " open" : ""}" data-fold-key="${esc(key)}">`
    + `<div class="fold-text" style="--fold:${n}">${withoutGaps(text, format)}</div>`
    + `<button type="button" class="fold-btn" aria-expanded="${open ? "true" : "false"}"${open ? "" : " hidden"}>${open ? "Show less" : "Show more"}</button></div>`;
}

// ---------------------------------------------------------------- addresses

/// The kinds of thing that open over any page, each an address of its own:
/// `…/task/<id>[/<run>][/<tab>]`, `…/agent/<scope>/<name>[/<tab>[/<n>]]`,
/// `…/suggestion/<id>` (#415).
export const LAYERS = [
  "task", "agent", "suggestion", "objective", "kr", "skill", "policy", "scenario", "metric", "knowledge", "bench", "dataset", "config",
  "evidence", "incidents", "role", "date", "delivery", "node", "wfrun", "release", "message",
];

const TASK_TABS = ["terminal", "journal", "runs", "details"];

/// A task layer's segments read back. A run id is never a tab name.
export function readTaskLayer([id, ...rest] = []) {
  const tab = TASK_TABS.includes(rest.at(-1)) ? rest.pop() : "overview";
  return { id, run: rest[0] || null, tab };
}

export function taskLayer(id, run, tab) {
  return ["task", id, ...(run ? [run] : []), ...(tab && tab !== "overview" ? [tab] : [])];
}

/// An agent is its scope and its name, whatever characters they hold; `tab`
/// and the instance number only say what is looked at.
export function readAgentLayer([scope, name, tab, instance] = []) {
  return { scope, name, tab: tab || "now", instance: Number(instance) || null };
}

export function agentLayer(scope, name, tab, instance) {
  const at = tab && (tab !== "now" || instance) ? [tab, ...(instance ? [String(instance)] : [])] : [];
  return ["agent", scope, name, ...at];
}

// --------------------------------------------------------- GitHub references

/// `owner/repo` of a git remote that is on github.com, else `null`. Only those
/// two are ever taken from the address: whatever credentials it carries stay
/// behind.
export function githubRepo(remote) {
  const m = /^(?:https?:\/\/|ssh:\/\/|git:\/\/)?(?:[^/@\s]+(?::[^/@\s]*)?@)?(?:www\.)?github\.com[/:]([\w.-]+)\/([\w.-]+?)(?:\.git)?\/?$/i.exec(String(remote || "").trim());
  return m ? `${m[1]}/${m[2]}` : null;
}

/// scope name -> `owner/repo`, from the code list `/api/backup` serves.
export function reposOf(code) {
  const out = new Map();
  for (const row of code || []) {
    const repo = githubRepo(row.remote_url);
    if (repo) for (const scope of row.scopes || []) out.set(scope, repo);
  }
  return out;
}

const escapeRe = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");

/// What in a text may be a GitHub reference: a full address, `owner/repo#12`,
/// or `#12` with `PR`, `issue` or a scope's name in front.
function refPattern(scopeNames) {
  const names = [...(scopeNames || [])].sort((a, b) => b.length - a.length).map(escapeRe).join("|");
  const scope = names ? `(?:(?<![\\w/.-])(?<scope>${names})[ \\t]+)?` : "";
  return new RegExp(
    "(?<url>https?://(?:www\\.)?github\\.com/[\\w.-]+/[\\w.-]+(?:/[^\\s<>\"'`)\\]]*)?)"
    + "|(?<![\\w/.#-])(?<full>[A-Za-z\\d][\\w-]*/[\\w.-]+)#(?<fn>\\d+)(?![\\w-])"
    + `|${scope}(?:\\b(?:PR|pull request|issue)[ \\t]+)?(?<![\\w&/#])#(?<n>\\d{1,7})(?![\\w-])`,
    "gi",
  );
}

/// `text` cut into plain stretches and references. A reference has the address
/// it opens; one whose repository is not known yet has `pending`, and one
/// whose scope has no github.com repository is left as text. `notRefs` are the
/// `scope/agent` instance names that look like `owner/repo#2` and are not.
export function splitRefs(text, { scope, repos, scopeNames, notRefs } = {}) {
  const source = String(text ?? "");
  const out = [];
  let last = 0;
  for (const m of source.matchAll(refPattern(scopeNames))) {
    const g = m.groups;
    let token = m[0], href = null, pending = null;
    if (g.url) {
      token = g.url.replace(/[.,;:!?]+$/, "");
      href = token;
    } else if (g.full) {
      if (notRefs?.has(g.full)) continue;
      href = `https://github.com/${g.full}/issues/${g.fn}`;
    } else {
      const named = g.scope && [...(scopeNames || [])].find((s) => s.toLowerCase() === g.scope.toLowerCase());
      const owner = named || scope;
      if (!owner) continue;
      if (!repos) pending = { scope: owner, number: g.n };
      else if (repos.has(owner)) href = `https://github.com/${repos.get(owner)}/issues/${g.n}`;
      else continue;
    }
    if (m.index > last) out.push({ text: source.slice(last, m.index) });
    out.push({ text: token, href, pending, ref: true });
    last = m.index + token.length;
  }
  if (last < source.length) out.push({ text: source.slice(last) });
  return out;
}

export function refAnchor(href, text) {
  return `<a class="gh" href="${esc(href)}" target="_blank" rel="noopener noreferrer">${esc(text)}</a>`;
}

/// The markup of one piece of `splitRefs`.
export function refPartHtml(part) {
  if (part.href) return refAnchor(part.href, part.text);
  if (part.pending) return `<span class="gh-pending" data-scope="${esc(part.pending.scope)}" data-n="${esc(part.pending.number)}">${esc(part.text)}</span>`;
  return esc(part.text);
}

// --------------------------------------------------------------------- tabs

/// The tab a URL names, or the first one: the default.
export function pickTab(tabs, wanted) {
  return tabs.some((t) => t.id === wanted) ? wanted : tabs[0]?.id;
}

/// The row of tabs: `{ id, label, count, dot }`, a count where one is known and
/// a dot where something in it needs attention.
export function tabsHtml(tabs, current, label) {
  return `<div class="ptabs" role="tablist" aria-label="${esc(label || "Sections")}">${tabs.map((t) => {
    const on = t.id === current;
    const count = t.count === undefined || t.count === null ? "" : ` <span class="pt-n">${esc(t.count)}</span>`;
    const dot = t.dot ? `<span class="pt-dot pt-${esc(t.dot === true ? "warn" : t.dot)}" aria-label="needs attention" role="img"></span>` : "";
    // A tab with nothing in it today stays, but stands back (#415).
    const none = t.count === 0 || t.count === "0" ? ` class="pt-none"` : "";
    return `<button type="button" role="tab"${none} id="pt-${esc(t.id)}" data-tab="${esc(t.id)}" aria-selected="${on}" tabindex="${on ? 0 : -1}">${esc(t.label)}${count}${dot}</button>`;
  }).join("")}</div>`;
}

// -------------------------------------------------------------------- lists

/// How many rows a list opens with, and how many more each press adds.
export const MORE = 20;

export function moreHtml(key, shown, total, step = MORE) {
  const rest = total - shown;
  return rest > 0 ? `<button type="button" class="btn show-all" data-more-rows="${esc(key)}" data-step="${step}">Show ${Math.min(step, rest)} more <span class="pt-n">of ${total}</span></button>` : "";
}
