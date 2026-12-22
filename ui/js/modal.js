//! One modal at a time, and the two ways out of it. Everything the pages open
//! -- a task, an agent's terminal, the create form -- is a `scrim` over the
//! page, so closing is one rule in one place.

import { confirmDialog } from "./ui.js";
import { $, state } from "./core.js";
import { writeHash } from "./scopes.js";
import { stopTerminal } from "./terminal.js";

/// What had the focus before the first of a chain of modals, so closing can
/// hand it back, as the app's own dialogs do (#403).
let opener = null;

/// The element again, or its stand-in when the page redrew the row or button
/// in the meantime.
function remember(el) {
  if (!el?.focus || el === document.body || el.closest?.(".scrim")) return;
  const href = el.getAttribute?.("href");
  const id = el.id ? `#${CSS.escape(el.id)}` : el.dataset?.id ? `${el.tagName}[data-id="${CSS.escape(el.dataset.id)}"]`
    : href ? `a[href="${CSS.escape(href)}"]` : null;
  opener = { el, id };
}

function handBack() {
  const back = opener;
  opener = null;
  if (!back) return;
  const el = back.el.isConnected ? back.el : back.id && document.querySelector?.(back.id);
  el?.focus?.();
}

/// `kind` adds a class to the box: `narrow` for a form (#403).
export function scrim(inner, kind) {
  remember(document.activeElement);
  const el = document.createElement("div");
  el.className = "scrim";
  el.innerHTML = `<div class="modal${kind ? ` ${kind}` : ""}" role="dialog" aria-modal="true">${inner}</div>`;
  el.onclick = (e) => { if (e.target === el) requestClose(); };
  // What a person typed, not what a form was filled with when it was drawn.
  el.typed = new Set();
  el.addEventListener?.("input", (e) => { if (losable(e.target)) el.typed.add(e.target); });
  document.body.appendChild(el);
  // A modal whose caller focuses no field still takes the keyboard, or it
  // stays on the page underneath.
  queueMicrotask(() => {
    const box = el.querySelector?.(".modal");
    if (!box || !el.isConnected || el.contains(document.activeElement) || document.querySelector(".dlg-scrim")) return;
    box.tabIndex = -1;
    box.focus();
  });
  return el;
}

/// Tear the modal down and leave the URL alone. For the places that put another
/// modal up in the same breath -- opening a task over a task, the edit form over
/// the task it edits -- where a URL written in between would name a page nobody
/// was ever on and cost a Back press to get past.
export function dropModal() {
  // `onDrop` takes back what a page lent the box.
  for (const el of document.querySelectorAll(".scrim")) { el.onDrop?.(); el.remove(); }
  state.open = null; state.runs = []; state.run = null;
  state.layer = null;
  stopTerminal();
  state.term = null;
}

/// Closing is a navigation: an open task is in the URL, so shutting it has to
/// come back out of the URL. Harmless over a modal that was never routed -- the
/// hash comes out the same and nothing is written.
export function closeModal() {
  const open = document.querySelector?.(".scrim");
  dropModal();
  writeHash();
  if (open) handBack();
}

const NOT_TEXT = ["checkbox", "radio", "range", "button", "submit", "file", "search"];

/// Is this a field whose text closing would lose? `data-live` marks fields that
/// write into a draft as they are typed, so nothing is lost with those.
function losable(field) {
  return field.matches?.("textarea, input") && !NOT_TEXT.includes(field.type) && field.id !== "t-term"
    && !field.readOnly && !field.closest("[data-live]");
}

/// Has something been typed into a field of `box` that is still there?
function typedInto(box) {
  return [...(box?.typed || [])].some((field) => field.isConnected && field.value !== "");
}

/// A click beside the box or Escape: easy to do by accident, so what was typed
/// is only thrown away on a yes (#415).
export async function requestClose() {
  const box = [...(document.querySelectorAll?.(".scrim") || [])].at(-1);
  if (typedInto(box) && !(await confirmDialog({ title: "Discard what you typed?", action: "Discard", danger: true }))) return;
  closeModal();
}

/// Closed by the URL (Back), which needs no writing.
export function dismissModal() {
  const open = document.querySelector?.(".scrim");
  dropModal();
  if (open) handBack();
}

const TABBABLE = "a[href], button, input, select, textarea, summary, [tabindex]";

/// Tab stays inside the modal on top (#415). A terminal that took the key for
/// the agent has already said so.
function trapTab(e) {
  if (e.defaultPrevented || document.querySelector?.(".dlg-scrim")) return;
  const box = [...(document.querySelectorAll?.(".scrim") || [])].at(-1);
  if (!box) return;
  const stops = [...box.querySelectorAll(TABBABLE)].filter((n) => !n.disabled && n.tabIndex >= 0 && n.getClientRects().length);
  if (!stops.length) return;
  const first = stops[0], last = stops.at(-1);
  const inside = box.contains(document.activeElement);
  if (e.shiftKey && (!inside || document.activeElement === first || document.activeElement === box.querySelector(".modal"))) { e.preventDefault(); last.focus(); }
  else if (!e.shiftKey && (!inside || document.activeElement === last)) { e.preventDefault(); first.focus(); }
}

// Guarded so a view that opens overlays still loads where there is no page.
globalThis.document?.addEventListener?.("keydown", (e) => {
  // Escape closes the modal -- unless the terminal input has focus, where it is
  // a key the agent is waiting for.
  if (e.key === "Tab") return trapTab(e);
  if (e.key !== "Escape") return;
  if (document.activeElement && document.activeElement.id === "t-term") return;
  // A dialog over the modal takes its own Escape.
  if (document.querySelector?.(".dlg-scrim")) return;
  requestClose();
});

/// The terminal plus the row that types into it. Same markup for a task run and
