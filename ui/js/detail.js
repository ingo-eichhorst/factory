//! The detail overlay (#415): one frame for a task, an agent or a suggestion,
//! on top of `modal.js`. It has a head (what it is, name, state, two buttons
//! and a menu), tabs when there is more than one box, and it is a place: its
//! address is a layer on whatever page is under it, so Back closes it and a
//! reload brings it back.
//!
//! A module that owns a kind registers it here; this file knows none of them.
//! It also hears the clicks on every link `ui.js` draws.

import { $, state } from "./core.js";
import { select, writeHash } from "./scopes.js";
import { dismissModal, dropModal, scrim, closeModal } from "./modal.js";
import { setHtml } from "./ui.js";
import { pickTab, tabsHtml } from "./ui-model.js";

const kinds = new Map();

/// `open(args)` shows a layer of this kind. `apply(args)` may move an overlay
/// of this kind that is already up, and returns `false` when `args` name
/// something else.
export function registerDetail(kind, { open, apply }) {
  kinds.set(kind, { open, apply });
}

/// Open a layer by its segments: `["agent", scope, name]`.
export function showLayer([kind, ...args]) {
  const known = kinds.get(kind);
  if (!known) return;
  if (state.layer?.kind === kind && known.apply?.(args)) { writeHash(); return; }
  known.open(args);
}

/// What the URL says is open, put on screen. Nothing to say closes whatever is.
export function applyLayer(layer) {
  const [kind, ...args] = layer;
  const known = kinds.get(kind);
  if (!known) {
    if (document.querySelector?.(".scrim")) dismissModal();
    return;
  }
  // Back and forward land here on every step; opening again what is open would
  // fetch it anew and cut the terminal off mid-stream.
  if (state.layer?.kind === kind && known.apply?.(args)) return;
  known.open(args);
}

/// The plain kind of detail: one pane, drawn from what its view holds.
/// `draw(args, pane, view)` runs on opening and on every `render()`; it fetches
/// what it lacks, since a link can open it over any page. `focus` for one that
/// takes typing, `closed` to forget what it was about.
export function pageDetail(kind, what, draw, { closed } = {}) {
  let open = null;
  const live = () => open && state.layer?.kind === kind && open.view?.el.isConnected !== false;
  const render = () => { if (live()) draw(open.args, open.view.pane("one"), open.view); };
  registerDetail(kind, {
    open(args) {
      const view = openDetail({
        kind, what, panes: [{ id: "one", label: what }], args: () => open.args,
        init: () => { open = { args, view: null }; },
      });
      open.view = view;
      render();
    },
    apply: (args) => live() && args.join("/") === open.args.join("/"),
  });
  return { render, show: (...args) => showLayer([kind, ...args.filter((a) => a !== undefined && a !== null)]), get args() { return live() ? open.args : null; }, closed };
}

/// The segments of what is open, for the URL.
export function layerNow() {
  return state.layer ? [state.layer.kind, ...state.layer.args()] : [];
}

/// Hold on to the tallest the box has been. `100%` keeps a window that got
/// smaller from being overrun.
function neverShrink(box) {
  if (!box || typeof ResizeObserver !== "function") return;
  let tallest = 0;
  new ResizeObserver(() => {
    const height = box.offsetHeight;
    if (height <= tallest) return;
    tallest = height;
    box.style.minHeight = `min(${tallest}px, 100%)`;
  }).observe(box);
}

/// The frame itself. `tabs` lists the panes, `[{ id, label }]`; one pane draws
/// no tab row. The caller fills the parts and calls `tabs` again as counts
/// change; `onTab(id)` follows the reader.
export function openDetail({ kind, args, init, what, panes, tab, onTab }) {
  dropModal();
  // What `args` reads has to be there before the address is written, and
  // dropping the last overlay has just cleared it.
  init?.();
  state.layer = { kind, args };
  writeHash();
  const el = scrim(`
    <header class="d-head">
      <div class="d-titles">
        <div class="d-what">${what}</div>
        <h2 id="m-title">…</h2>
        <div class="sub" id="m-sub"></div>
      </div>
      <div class="d-acts" id="m-actions"></div>
      <button class="x" id="m-close" aria-label="Close">&times;</button>
    </header>
    <div class="d-tabs" id="m-tabs"></div>
    <div class="d-top" id="m-top"></div>
    <div class="d-body">${panes.map((p) => `<div class="d-pane" role="tabpanel" id="pane-${p.id}" aria-label="${p.label}" tabindex="-1" hidden></div>`).join("")}</div>`, "detail");
  el.classList?.add("detail-scrim");
  neverShrink(el.querySelector?.(".modal"));
  el.querySelector?.(".modal")?.setAttribute("aria-labelledby", "m-title");
  $("m-close").onclick = closeModal;

  let current = pickTab(panes, tab);
  let list = panes;
  const view = {
    el,
    get tab() { return current; },
    pane: (id) => $(`pane-${id}`),
    head(title, sub) { setHtml($("m-title"), title); setHtml($("m-sub"), sub); },
    tabs(next) {
      list = next;
      if (list.length > 1) setHtml($("m-tabs"), tabsHtml(list, current, what));
    },
    show(id) {
      current = pickTab(panes, id);
      for (const p of panes) { const pane = $(`pane-${p.id}`); if (pane) pane.hidden = p.id !== current; }
      view.tabs(list);
    },
  };
  if ($("m-tabs")) $("m-tabs").onclick = (e) => {
    const button = e.target.closest("[data-tab]");
    if (!button || button.dataset.tab === current) return;
    view.show(button.dataset.tab);
    onTab?.(current);
    // Looking at another box of the same thing is not another place to go back to.
    writeHash(true);
  };
  view.show(current);
  return view;
}

/// A plain click on a link to a detail or a scope opens it here; with a
/// modifier or the middle button the browser does what it does with any link.
function follow(e) {
  if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
  const link = e.target.closest?.("a[data-layer], a[data-scope-link]");
  if (!link) return;
  e.preventDefault();
  if (link.dataset.layer) showLayer(JSON.parse(link.dataset.layer));
  else {
    if (document.querySelector(".scrim")) closeModal();
    select(link.dataset.scopeLink);
  }
}

// Capture, so the address is followed before a row under the link reacts.
if (typeof document !== "undefined") document.addEventListener?.("click", follow, true);
