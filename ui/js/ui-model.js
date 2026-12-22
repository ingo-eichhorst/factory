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
function withoutGaps(text) {
  const parts = String(text ?? "").split(/(^(?:[ \t]*\r?\n)+|(?<=\n)(?:[ \t]*\r?\n)+|\s+$)/);
  return parts.map((part, i) => (i % 2 ? `<span class="fold-gap">${esc(part)}</span>` : esc(part))).join("");
}

/// A clamped block and its "Show more" button, hidden until `ui.js` has seen
/// that the text really overflows. An `open` one is drawn open.
export function foldHtml(text, lines, key, open) {
  const n = Math.max(1, Math.floor(Number(lines) || 2));
  return `<div class="fold${open ? " open" : ""}" data-fold-key="${esc(key)}">`
    + `<div class="fold-text" style="--fold:${n}">${withoutGaps(text)}</div>`
    + `<button type="button" class="fold-btn" aria-expanded="${open ? "true" : "false"}"${open ? "" : " hidden"}>${open ? "Show less" : "Show more"}</button></div>`;
}
