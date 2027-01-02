//! The helpers every page shares (#403): page help, the app's own dialogs,
//! toasts, the `…` menu, and how times, numbers, ids, paths and long text are
//! shown. The pure half is `ui-model.js`.
//!
//! What returns a string returns **markup**, already escaped: put it in
//! `innerHTML`, never in `textContent`. Nothing here needs wiring -- the
//! clicks and keys are handled by listeners this module adds to the document
//! as it loads, so markup from these helpers works wherever it is drawn and
//! keeps working across re-renders.

import { $, api, esc, state } from "./core.js";
import { layerHref, scopeHref, writeHash } from "./scopes.js";
import {
  agentLayer, pickTab, tabsHtml, foldHtml, formatNum, menuHtml, MORE, moreHtml, refAnchor, refPartHtml, relativeTo, reposOf, shortIdHtml,
  splitRefs, taskLayer, timeHtml,
} from "./ui-model.js";

const doc = typeof document === "undefined" ? null : document;
const win = typeof window === "undefined" ? null : window;

// ------------------------------------------------------------------ values

/// `<time datetime title>` showing "22 Dec, 11:55" (with the year when it is
/// not this one), or "5m ago" with `{ relative: true }`. The exact ISO stamp
/// is the tooltip. "—" for no time.
export function timeText(iso, options) { return timeHtml(iso, options); }

/// At most `maxDigits` decimals; "—" for no number.
export function num(value, maxDigits = 2) { return esc(formatNum(value, maxDigits)); }

/// The first eight characters of `id`, as a click-to-copy button with the
/// whole id in its tooltip. The click goes no further, so it is safe inside a
/// clickable row or card.
export function shortId(id) { return shortIdHtml(id); }

/// `path` relative to the instance root (`state.root`); unchanged outside it.
export function relPath(path) { return esc(relativeTo(path, state.root)); }

/// The folded texts a person has opened, so a re-render leaves them open.
const openFolds = new Set();

/// `text` clamped to `lines` lines with "Show more"/"Show less", the button
/// shown only when the text really overflows. Which ones are open is
/// remembered by `key` (the text itself unless given -- pass one, such as a
/// run id, when the same text can appear twice or keeps growing).
export function fold(text, lines = 2, key, { scope } = {}) {
  const k = String(key ?? `${lines}:${text ?? ""}`);
  return foldHtml(text, lines, k, openFolds.has(k), (part) => refLinks(part, scope));
}

/// Disable `button` and say why, in words beside it (`#<id>-why`) that a
/// screen reader hears with the button. An empty `reason` enables it (#403).
export function whyDisabled(button, reason, title = "") {
  if (!button) return;
  button.disabled = !!reason;
  button.title = reason || title;
  const why = $(`${button.id}-why`);
  if (why) { why.textContent = reason; why.hidden = !reason; }
  if (reason && why) button.setAttribute?.("aria-describedby", why.id);
  else button.removeAttribute?.("aria-describedby");
}

// ------------------------------------------------------------------- links
//
// Everything that is named is a link (#415): a real `<a href>`, so a new
// browser tab and "copy link" work. A plain click opens it over the page that
// is already there (`detail.js`).

/// What the code list says each scope's repository is: `null` until asked,
/// which happens only once a text holds a reference.
let repos = null;
let asking = null;

function askRepos() {
  asking ||= api("/api/backup").then(
    (answer) => { repos = reposOf(answer?.report?.code); },
    () => { repos = new Map(); },
  ).then(upgradeRefs);
}

/// References drawn before the answer came become links where they stand.
function upgradeRefs() {
  for (const el of doc?.querySelectorAll?.(".gh-pending") || []) {
    const repo = repos?.get(el.dataset.scope);
    if (repo) el.outerHTML = refAnchor(`https://github.com/${repo}/issues/${el.dataset.n}`, el.textContent);
  }
}

function parts(text, scope) {
  if (!String(text ?? "").includes("#") && !String(text ?? "").includes("github.com/")) return [{ text: String(text ?? "") }];
  const agents = new Set((state.scopes || []).flatMap((s) => (s.agents || []).map((a) => `${s.name}/${a.name}`)));
  const out = splitRefs(text, { scope, repos, scopeNames: (state.scopes || []).map((s) => s.name), notRefs: agents });
  if (out.some((p) => p.pending)) askRepos();
  return out;
}

/// `text` escaped, with its GitHub references as links that open in a new tab.
/// `scope` is the repository a bare `#12` belongs to.
export function refLinks(text, scope) {
  return parts(text, scope).map(refPartHtml).join("");
}

function linkAttrs(layer) {
  return `href="${esc(layerHref(layer))}" data-layer="${esc(JSON.stringify(layer))}"`;
}

/// A link to a layer around `label`. A GitHub reference inside the label is
/// its own link beside it, never a link in a link. `extra` is more attributes.
export function layerLink(layer, label, { scope, cls = "ref", extra = "" } = {}) {
  let first = true;
  return parts(label, scope).map((p) => {
    if (p.ref) return refPartHtml(p);
    // One stop for the keyboard, however many pieces the label fell into.
    const again = first ? "" : ' tabindex="-1"';
    first = false;
    return `<a class="${cls}" ${linkAttrs(layer)}${again}${extra ? ` ${extra}` : ""}>${esc(p.text)}</a>`;
  }).join("");
}

/// The roster row of an agent, or `null` when there is none by that name.
export function findDeclared(scope, name) {
  return (state.scopes || []).find((s) => s.name === scope)?.agents.find((a) => a.name === name) || null;
}

/// An agent that no longer exists is plain text.
export function agentLink(scope, name, { label, tab, instance, ...options } = {}) {
  const text = label ?? name;
  return findDeclared(scope, name) ? layerLink(agentLayer(scope, name, tab, instance), text, options) : esc(text);
}

/// `task` is the task or its id. A deleted task is plain text once the list
/// is here to say so.
export function taskLink(task, run, { label, scope, ...options } = {}) {
  const id = typeof task === "string" ? task : task?.id;
  const known = state.tasks.get(id) || (typeof task === "object" ? task : null);
  const text = label ?? known?.title ?? String(id ?? "").slice(0, 8);
  const where = scope ?? known?.scope;
  if (!id || (!known && !state.tasksLoading && state.tasks.size)) return refLinks(text, where);
  return layerLink(taskLayer(id, run), text, { scope: where, ...options });
}

/// Picks the scope in the rail. An unknown name is plain text.
export function scopeLink(name, { label } = {}) {
  const text = label ?? name;
  return (state.scopes || []).some((s) => s.name === name)
    ? `<a class="ref" href="${esc(scopeHref(name))}" data-scope-link="${esc(name)}">${esc(text)}</a>`
    : esc(text);
}

// ------------------------------------------------------------------- drawing

const drawn = new WeakMap();

const STOPS = "a[href], button, input, select, textarea, summary, [tabindex]";

/// Write `html` into `el` only when it says something new, keeping the focus
/// and the scroll positions: a live update must not disturb a reader (#415).
/// While somebody types or picks inside `el` it is left alone, unless `force`.
export function setHtml(el, html, { force = false } = {}) {
  if (!el || (!force && drawn.get(el) === html)) return false;
  const active = doc?.activeElement;
  const inside = !!active && !!el.contains?.(active) && active !== el;
  if (inside && !force && /^(INPUT|TEXTAREA|SELECT)$/.test(active.tagName)) return false;
  const at = inside ? [...el.querySelectorAll(STOPS)].indexOf(active) : -1;
  const href = inside ? active.getAttribute?.("href") : null;
  const scrolled = [...(el.querySelectorAll?.("[data-keep-scroll]") || [])].map((n) => [n.dataset.keepScroll, n.scrollTop, n.scrollLeft]);
  const top = el.scrollTop;
  drawn.set(el, html);
  el.innerHTML = html;
  if (top) el.scrollTop = top;
  for (const [key, y, x] of scrolled) {
    const n = el.querySelector(`[data-keep-scroll="${CSS.escape(key)}"]`);
    if (n) { n.scrollTop = y; n.scrollLeft = x; }
  }
  if (inside) {
    const same = href && el.querySelector(`a[href="${CSS.escape(href)}"]`);
    (same || el.querySelectorAll(STOPS)[at])?.focus({ preventScroll: true });
  }
  return true;
}

// -------------------------------------------------------------------- lists

/// How far each long list has been opened, by its key.
const opened = new Map();

/// The first 20 of `rows` (or as many as were asked for) and the button that
/// shows the next ones. A click redraws through `onMore`.
export function paged(key, rows, step = narrow() ? 10 : MORE) {
  const shown = rows.slice(0, opened.get(key) || step);
  return { rows: shown, more: moreHtml(key, shown.length, rows.length, step) };
}

/// A phone: lists start shorter and rows keep one button's worth of room.
export function narrow() { return !!globalThis.matchMedia?.("(max-width: 600px)").matches; }

/// Start a list again, as when its filter changes.
export function closeList(key) { opened.delete(key); }

/// `handler(key)` when "Show more" inside `root` is pressed.
export function onMore(root, handler) {
  root?.addEventListener?.("click", (e) => {
    const button = e.target.closest?.("[data-more-rows]");
    if (!button) return;
    const key = button.dataset.moreRows;
    const step = Number(button.dataset.step) || MORE;
    opened.set(key, (opened.get(key) || step) + step);
    handler(key);
  });
}

// ------------------------------------------------------------ long tables

/// The filter each long table was last given: it outlives a redraw.
const filtered = new Map();

/// A filter field for a table of `n` rows, once that is more than a screen
/// (#415). Put it right before the table; `applyFilter` after each draw.
export function filterField(key, n) {
  return n > 20
    ? `<input type="search" class="tfilter" data-filter="${esc(key)}" value="${esc(filtered.get(key) || "")}" placeholder="Filter ${n} rows" aria-label="Filter the table">` : "";
}

export function applyFilter(input) {
  const text = input.value.trim().toLowerCase();
  filtered.set(input.dataset.filter, input.value);
  const next = input.nextElementSibling || input.parentElement?.nextElementSibling;
  const table = next?.matches("table") ? next : next?.querySelector("table");
  // Rows a long list holds back are searched too.
  table?.classList.toggle("filtering", !!text);
  for (const row of table?.querySelectorAll("tbody tr") || []) {
    row.hidden = !!text && !row.textContent.toLowerCase().includes(text);
  }
}

export function applyFilters(root) {
  for (const input of root?.querySelectorAll?.(".tfilter") || []) applyFilter(input);
}

doc?.addEventListener?.("input", (e) => { if (e.target.matches?.(".tfilter")) applyFilter(e.target); });

// ------------------------------------------------------------- a page's tabs

/// A page's sections as tabs (#415): `ids` in order, the first the default and
/// not written in the address. The view calls `apply` with what each tab holds
/// every time it has drawn; the others are only hidden, so what a view keeps in
/// them stays as it was.
export function pageTabs(ids, label) {
  let current = ids[0];
  let last = null;
  const show = () => {
    if (!last) return;
    const [bar, defs] = last;
    // A tab named by the address may have nothing to hold today.
    const shown = pickTab(defs, current);
    setHtml(bar, defs.length > 1 ? tabsHtml(defs, shown, label) : "");
    for (const def of defs) for (const el of def.els || []) el?.classList?.toggle("tab-off", def.id !== shown);
  };
  return {
    get current() { return current; },
    /// Switch, without a new address: for a link or an address that names it.
    open(id) { current = pickTab(ids.map((id) => ({ id })), id); show(); },
    apply(bar, defs) {
      if (!bar) return;
      last = [bar, defs];
      bar.onclick = (e) => {
        const button = e.target.closest("[data-tab]");
        if (!button) return;
        current = button.dataset.tab;
        writeHash();
        show();
        bar.dispatchEvent(new CustomEvent("ui-tab", { detail: current, bubbles: true }));
      };
      show();
    },
    /// The view's part of the address: the tab, then whatever `own` adds.
    tail(own) {
      return {
        write: () => [...(current === ids[0] ? [] : [current]), ...(own?.write() || [])],
        read: (segments, again) => {
          const rest = [...segments];
          // `ids` that are only known once data is in are taken as written.
          current = !ids.length || ids.includes(rest[0]) ? rest.shift() : ids[0];
          own?.read(rest, again);
          if (again) show();
        },
      };
    },
  };
}

// ------------------------------------------------------------------- toast

/// Say something without taking the page away. `tone`: "info" (default),
/// "ok", "warn" or "bad". A warning or a failure stays until dismissed; the
/// rest leave by themselves.
export function toast(message, tone = "info") {
  const host = doc && $("toasts");
  if (!host) return;
  const el = doc.createElement("div");
  el.className = `toast ${["ok", "warn", "bad"].includes(tone) ? tone : "info"}`;
  el.innerHTML = `<span>${esc(message)}</span><button type="button" class="toast-x" aria-label="Dismiss">×</button>`;
  el.querySelector("button").onclick = () => el.remove();
  host.appendChild(el);
  if (tone !== "warn" && tone !== "bad") setTimeout(() => el.remove(), 5000);
}

// ----------------------------------------------------------------- dialogs

/// Open dialogs, the newest last. Only the newest one is listening.
const dialogs = [];
let dialogSeq = 0;

function openDialog({ title, body, label, action, danger, required }, prompting) {
  return new Promise((resolve) => {
    const id = `dlg-${++dialogSeq}`;
    const back = doc.activeElement;
    // Not `.scrim`: `modal.js` removes those, and a dialog sits above a modal
    // without closing it.
    const el = doc.createElement("div");
    el.className = "dlg-scrim";
    el.innerHTML = `<form class="dlg" role="${prompting ? "dialog" : "alertdialog"}" aria-modal="true" aria-labelledby="${id}-t" novalidate>
      <h2 id="${id}-t">${esc(title)}</h2>
      ${body ? `<p id="${id}-b">${esc(body)}</p>` : ""}
      ${prompting ? `<label for="${id}-i">${esc(label || title)}</label><input id="${id}-i" type="text" autocomplete="off"${required ? ' aria-required="true"' : ""}>` : ""}
      <div class="dlg-btns">
        <button type="button" class="btn" data-dlg="cancel">Cancel</button>
        <button type="submit" class="btn primary${danger ? " danger" : ""}">${esc(action || "OK")}</button>
      </div>
    </form>`;
    const form = el.querySelector("form");
    if (body) form.setAttribute("aria-describedby", `${id}-b`);
    const input = prompting ? el.querySelector("input") : null;
    const go = el.querySelector('[type="submit"]');
    const cancel = el.querySelector('[data-dlg="cancel"]');
    const entry = {
      el,
      close(ok) {
        const at = dialogs.indexOf(entry);
        if (at < 0) return;
        dialogs.splice(at, 1);
        el.remove();
        back?.focus?.();
        resolve(prompting ? (ok ? input.value.trim() : null) : ok);
      },
    };
    const check = () => { if (input && required) go.disabled = !input.value.trim(); };
    if (input) input.oninput = check;
    check();
    form.onsubmit = (e) => { e.preventDefault(); if (!go.disabled) entry.close(true); };
    cancel.onclick = () => entry.close(false);
    el.onmousedown = (e) => { if (e.target === el) e.preventDefault(); };
    el.onclick = (e) => { if (e.target === el) entry.close(false); };
    closeMenu();
    closeHelp();
    dialogs.push(entry);
    doc.body.appendChild(el);
    // A destructive question opens on the way out of it.
    (input || (danger ? cancel : go)).focus();
  });
}

/// The app's own `confirm()`: resolves `true` for `action`, `false` for
/// Cancel, Escape or a click outside. `danger` makes the button red and puts
/// the focus on Cancel.
export function confirmDialog({ title, body, action = "OK", danger = false }) {
  return openDialog({ title, body, action, danger }, false);
}

/// The app's own `prompt()`: resolves the trimmed text, or `null` when
/// cancelled. With `required`, the action stays disabled until there is text.
export function promptDialog({ title, label, action = "OK", required = false, danger = false }) {
  return openDialog({ title, label, action, required, danger }, true);
}

/// Keep Tab inside the dialog on top.
function trapTab(e) {
  const top = dialogs[dialogs.length - 1].el;
  const stops = [...top.querySelectorAll("button, input, textarea, select, a[href]")].filter((n) => !n.disabled);
  if (!stops.length) return;
  const first = stops[0], last = stops[stops.length - 1];
  const inside = top.contains(doc.activeElement);
  if (e.shiftKey && (!inside || doc.activeElement === first)) { e.preventDefault(); last.focus(); }
  else if (!e.shiftKey && (!inside || doc.activeElement === last)) { e.preventDefault(); first.focus(); }
}

// --------------------------------------------------------------- page help

let helpView = null; // the view whose help is open

function helpParts(viewId) {
  const view = doc && $(String(viewId).startsWith("view-") ? viewId : `view-${viewId}`);
  const bar = view?.querySelector?.(".bar");
  return { view, bar, button: bar?.querySelector(".help-btn"), pop: bar?.querySelector(".help-pop") };
}

/// Put a `?` beside a view's title that opens `html` in a popover. `viewId` is
/// the view's name ("budget") or its element id ("view-budget"). `html` is
/// trusted markup: escape whatever in it came from data. Call it again to
/// change the text; an empty `html` takes the button away.
export function pageHelp(viewId, html) {
  const { bar, button, pop } = helpParts(viewId);
  const title = bar?.querySelector("h2");
  if (!title) return;
  if (!html) { button?.remove(); pop?.remove(); return; }
  if (pop) {
    // Unchanged text is left alone: views re-render while it is being read.
    if (pop.dataset.html !== html) { pop.dataset.html = html; pop.innerHTML = html; }
    return;
  }
  const name = String(viewId).replace(/^view-/, "");
  const b = doc.createElement("button");
  b.type = "button";
  b.className = "help-btn";
  b.textContent = "?";
  b.title = "About this page";
  b.setAttribute("aria-label", "About this page");
  b.setAttribute("aria-expanded", "false");
  b.setAttribute("aria-controls", `help-${name}`);
  const p = doc.createElement("div");
  p.className = "help-pop";
  p.id = `help-${name}`;
  p.hidden = true;
  p.tabIndex = -1;
  p.setAttribute("role", "dialog");
  p.setAttribute("aria-label", "About this page");
  p.dataset.html = html;
  p.innerHTML = html;
  title.after(b, p);
  b.onclick = () => {
    const opening = p.hidden;
    closeHelp();
    if (!opening) return;
    p.hidden = false;
    b.setAttribute("aria-expanded", "true");
    helpView = name;
    p.focus();
  };
}

function closeHelp(refocus) {
  if (!helpView) return;
  const { button, pop } = helpParts(helpView);
  helpView = null;
  if (pop) pop.hidden = true;
  button?.setAttribute("aria-expanded", "false");
  if (refocus) button?.focus();
}

// -------------------------------------------------------------------- menu

/// The open menu, by what it offers, so a re-render under it re-opens it.
let openMenu = null; // { key, el }

/// Markup for a `…` button holding `items`: `{ label, action, data, danger,
/// disabled, title }`. `data` becomes `data-*` attributes (`{ id }` →
/// `data-id`). Listen for a choice with `onMenu`. The click itself goes no
/// further, so a menu is safe inside a clickable row or card.
export function menu(items, options) { return menuHtml(items, options); }

/// `handler(action, data, menuElement)` for a choice made in any menu inside
/// `root`. `data` is the item's `data-*` as an object. Add it once, to an
/// element that survives the view's re-renders.
export function onMenu(root, handler) {
  root.addEventListener("ui-menu", (e) => handler(e.detail.action, e.detail.data, e.target));
}

function placeMenu(el) {
  const button = el.querySelector(".menu-btn");
  const list = el.querySelector(".menu-list");
  button.setAttribute("aria-expanded", "true");
  list.hidden = false;
  // Fixed, so no scrolling box around it can clip it.
  const at = button.getBoundingClientRect();
  const size = list.getBoundingClientRect();
  const below = at.bottom + 4 + size.height <= win.innerHeight;
  list.style.top = `${Math.max(8, below ? at.bottom + 4 : at.top - 4 - size.height)}px`;
  // Ending under the button, or starting there when that would leave the page.
  const left = at.right - size.width >= 8 ? at.right - size.width : at.left;
  list.style.left = `${Math.max(8, Math.min(left, win.innerWidth - size.width - 8))}px`;
}

function closeMenu(refocus) {
  if (!openMenu) return;
  const { el } = openMenu;
  openMenu = null;
  const button = el.querySelector(".menu-btn");
  const list = el.querySelector(".menu-list");
  if (list) list.hidden = true;
  button?.setAttribute("aria-expanded", "false");
  if (refocus) button?.focus();
}

function toggleMenu(el) {
  const was = openMenu?.el === el;
  closeMenu();
  closeHelp();
  if (was) return;
  openMenu = { key: el.dataset.menuKey, el };
  placeMenu(el);
  el.querySelector(".menu-item:not([disabled])")?.focus();
}

function menuKeys(e) {
  const items = [...openMenu.el.querySelectorAll(".menu-item:not([disabled])")];
  const at = items.indexOf(doc.activeElement);
  const to = e.key === "ArrowDown" ? at + 1 : e.key === "ArrowUp" ? at - 1
    : e.key === "Home" ? 0 : e.key === "End" ? items.length - 1 : null;
  if (to === null || !items.length) return;
  e.preventDefault();
  items[(to + items.length) % items.length].focus();
}

// ------------------------------------------------------------------ copying

async function copy(text) {
  try {
    await win.navigator.clipboard.writeText(text);
    return true;
  } catch {
    // Served over plain http on a LAN address there is no clipboard API.
    const area = doc.createElement("textarea");
    area.value = text;
    doc.body.appendChild(area);
    area.select();
    let done = false;
    try { done = doc.execCommand("copy"); } catch { /* refused */ }
    area.remove();
    return done;
  }
}

// -------------------------------------------------------------- the wiring

/// Measure every folded text: the button shows only where something is cut.
function fitFold(text) {
  const box = text.parentElement;
  const button = box?.querySelector(".fold-btn");
  if (!button || box.classList.contains("open") || !text.clientHeight) return;
  button.hidden = text.scrollHeight <= text.clientHeight + 1;
}

/// One listener set for everything above. Capture phase, so a click on an id,
/// a menu or "Show more" never also opens the row it sits in, and Escape
/// closes what is on top before `modal.js` hears of it.
function wire() {
  doc.addEventListener("click", (e) => {
    const t = e.target.closest ? e.target : null;
    if (!t) return;
    const id = t.closest(".short-id");
    const foldButton = t.closest(".fold-btn");
    const menuButton = t.closest(".menu-btn");
    const item = t.closest(".menu-item");
    if (id) {
      e.preventDefault(); e.stopPropagation();
      copy(id.dataset.copyId).then((ok) => toast(ok ? "Id copied" : `Could not copy. The id is ${id.dataset.copyId}`, ok ? "ok" : "warn"));
    } else if (foldButton) {
      e.preventDefault(); e.stopPropagation();
      const box = foldButton.parentElement;
      const open = box.classList.toggle("open");
      if (open) openFolds.add(box.dataset.foldKey); else openFolds.delete(box.dataset.foldKey);
      foldButton.textContent = open ? "Show less" : "Show more";
      foldButton.setAttribute("aria-expanded", String(open));
    } else if (menuButton) {
      e.preventDefault(); e.stopPropagation();
      toggleMenu(menuButton.parentElement);
    } else if (item) {
      e.preventDefault(); e.stopPropagation();
      const root = item.closest(".menu");
      const { action, ...data } = item.dataset;
      closeMenu(true);
      root.dispatchEvent(new CustomEvent("ui-menu", { bubbles: true, detail: { action, data } }));
    } else if (openMenu && !t.closest(".menu-list")) {
      closeMenu();
    }
    if (helpView && !t.closest(".help-pop, .help-btn")) closeHelp();
  }, true);

  // Arrow keys move along a row of tabs and open the one they land on.
  doc.addEventListener("keydown", (e) => {
    const tab = e.target.closest?.('[role="tab"]');
    const step = { ArrowLeft: -1, ArrowRight: 1, Home: -Infinity, End: Infinity }[e.key];
    if (!tab || step === undefined) return;
    const row = [...tab.parentElement.querySelectorAll('[role="tab"]')];
    const at = Math.abs(step) === Infinity ? (step < 0 ? 0 : row.length - 1) : (row.indexOf(tab) + step + row.length) % row.length;
    e.preventDefault();
    const next = row[at].dataset.tab;
    const list = tab.parentElement;
    row[at].click();
    // The row is redrawn by its owner: find the tab again.
    (list.isConnected ? list : doc).querySelector(`[role="tab"][data-tab="${CSS.escape(next)}"]`)?.focus();
  });

  win.addEventListener("keydown", (e) => {
    if (dialogs.length) {
      if (e.key === "Tab") trapTab(e);
      if (e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); dialogs[dialogs.length - 1].close(false); }
      return;
    }
    // A card or row that opens on Enter must not also open when the key was
    // meant for a helper's own button inside it.
    if ((e.key === "Enter" || e.key === " ") && e.target.closest?.(".short-id, .menu-btn, .menu-item, .fold-btn")) e.stopPropagation();
    if (openMenu) {
      if (e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); closeMenu(true); }
      else if (e.key === "Tab") closeMenu(true);
      else menuKeys(e);
      return;
    }
    if (helpView && e.key === "Escape") { e.preventDefault(); e.stopImmediatePropagation(); closeHelp(true); }
  }, true);

  doc.addEventListener("focusin", (e) => {
    const top = dialogs[dialogs.length - 1];
    if (top && !top.el.contains(e.target)) top.el.querySelector("input, button")?.focus();
  });
  // Leaving the page takes its questions with it, unanswered.
  win.addEventListener("hashchange", () => {
    for (const d of [...dialogs].reverse()) d.close(false);
    closeMenu();
    closeHelp();
  });
  // A fixed list would hang in the air once the page moves under it.
  win.addEventListener("scroll", (e) => { if (openMenu && !openMenu.el.contains(e.target)) closeMenu(); }, true);
  win.addEventListener("resize", () => closeMenu());

  // The explanations written in index.html go behind their view's "?".
  for (const t of doc.querySelectorAll?.("template[data-help]") || []) pageHelp(t.dataset.help, t.innerHTML.trim());

  if (!doc.body || !win.MutationObserver || !win.ResizeObserver) return;
  // Fires for a text that has just become visible as well as one that was
  // resized, so a fold drawn in a hidden view is measured when shown.
  const sizes = new win.ResizeObserver((entries) => entries.forEach((entry) => fitFold(entry.target)));
  const watched = new WeakSet();
  new win.MutationObserver(() => {
    for (const text of doc.querySelectorAll(".fold-text")) {
      if (watched.has(text)) { fitFold(text); continue; }
      watched.add(text);
      sizes.observe(text);
    }
    if (openMenu && !openMenu.el.isConnected) {
      const again = [...doc.querySelectorAll(".menu")].find((m) => m.dataset.menuKey === openMenu.key);
      openMenu = again ? { key: openMenu.key, el: again } : null;
      if (again) { placeMenu(again); again.querySelector(".menu-item:not([disabled])")?.focus(); }
    }
  }).observe(doc.body, { childList: true, subtree: true });
}

// A test importing a view has a stub for a document, or none at all.
if (doc?.addEventListener && win?.addEventListener) wire();
