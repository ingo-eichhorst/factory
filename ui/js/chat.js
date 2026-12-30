//! A standing agent as a chat: what the terminal shows, readable on a phone
//! and with a box a phone can type into. The daemon reads the conversation
//! from the harness's own file; a message goes in as one, with Enter. What a
//! conversation file does not have -- a permission prompt, a menu -- is shown
//! as the screen it is on, with the keys that answer it.

import { $, esc, api } from "./core.js";
import { KEYS, renderFrame } from "./terminal.js";
import { setHtml, timeText, toast } from "./ui.js";
import { ANSWER_KEYS, chatRows, composer, markdown, pollAfter, sentNow, stillWaiting } from "./chat-model.js";

const PAGE = 40;

/// The chat on screen, or `null`.
let chat = null;
/// What was typed and not sent, by instance: closing the overlay or looking at
/// another instance loses nothing.
const drafts = new Map();

/// Draws the frame once and points it at instance `id`. Asked again with the
/// same, it changes nothing: the agent overlay calls it on every refresh.
export function showChat(pane, id, up) {
  if (chat && chat.id === id && chat.up === up && chat.log.isConnected) return;
  stopChat();
  if (!$("c-log")) {
    pane.innerHTML = `<div class="c-log" id="c-log" tabindex="0" aria-label="Conversation"></div>
      <div class="c-ask" id="c-ask" hidden></div>
      <form class="c-form" id="c-form" data-live>
        <div class="c-note" id="c-note"></div>
        <div class="c-row">
          <textarea id="c-text" rows="1" aria-label="Message" placeholder="Message" autocapitalize="sentences"></textarea>
          <button type="button" class="btn" id="c-stop" title="Press Escape in its session" hidden>Interrupt</button>
          <button type="submit" class="btn primary" id="c-send">Send</button>
        </div>
      </form>`;
    wire();
  }
  chat = {
    id, up, log: $("c-log"), limit: PAGE, version: null, messages: null, more: false, problem: "", screen: null,
    activity: "", sent: [], open: new Set(), timer: null, first: true,
  };
  $("c-text").value = drafts.get(id) || "";
  grow();
  setHtml($("c-log"), `<p class="empty">${up ? "Loading…" : "Not up, so there is no conversation. Start it to talk to it."}</p>`, { force: true });
  drawForm();
  if (up) look();
}

export function stopChat() {
  if (chat?.timer) clearTimeout(chat.timer);
  chat = null;
}

async function look() {
  const here = chat;
  if (!here) return;
  if (here.timer) { clearTimeout(here.timer); here.timer = null; }
  if (!here.log.isConnected) return stopChat();
  if (!document.hidden) {
    try {
      const { chat: news } = await api("/api/agents/chat", {
        method: "POST", body: JSON.stringify({ id: here.id, known: here.version, limit: here.limit }),
      });
      if (chat !== here) return;
      here.activity = news.activity;
      here.problem = news.problem || "";
      here.screen = news.screen || null;
      if (news.messages) { here.version = news.version; here.messages = news.messages; here.more = news.more; }
      here.sent = stillWaiting(here.sent, here.messages, { activity: here.activity });
      draw();
    } catch (e) {
      if (chat !== here) return;
      $("c-note").textContent = e.message;
    }
  }
  // One that `look` was called for meanwhile has set its own.
  if (chat === here && !here.timer) here.timer = setTimeout(look, pollAfter(here.activity, here.sent.length));
}

// -------------------------------------------------------------------- draw

function stepsHtml(row) {
  const line = (s) => `<li><b>${esc(s.tool)}</b> ${esc(s.text)}</li>`;
  const last = row.steps.at(-1);
  return `<details class="c-steps" data-key="${esc(row.key)}" ${chat.open.has(row.key) ? "open" : ""}>
    <summary>${row.steps.length === 1 ? "1 step" : `${row.steps.length} steps`} · <b>${esc(last.tool)}</b> ${esc(last.text)}</summary>
    <ul>${row.steps.map(line).join("")}</ul></details>`;
}

function rowHtml(row) {
  if (row.kind === "steps") return stepsHtml(row);
  const at = row.at ? `<div class="c-at">${timeText(row.at)}</div>` : "";
  return row.kind === "person"
    ? `<div class="c-msg c-me"><div class="c-said">${esc(row.text)}</div>${at}</div>`
    : `<div class="c-msg"><div class="c-said">${markdown(row.text)}</div>${at}</div>`;
}

/// Is the reader at the end, and so to be kept there?
const atEnd = (log) => log.scrollHeight - log.scrollTop - log.clientHeight < 60;

function draw() {
  const { log, messages, more, sent, activity, problem } = chat;
  const rows = chatRows(messages);
  const html = `${more ? `<button type="button" class="btn c-more" id="c-more">Earlier messages</button>` : ""}
    ${rows.map(rowHtml).join("")}
    ${!rows.length && !sent.length ? `<p class="empty">${esc(problem || "Nothing said yet.")}</p>` : ""}
    ${sent.map((s) => `<div class="c-msg c-me c-wait"><div class="c-said">${esc(s.text)}</div><div class="c-at">sent, not read yet</div></div>`).join("")}
    ${activity === "working" ? `<div class="c-busy" role="status">working…</div>` : ""}`;
  // At the end it follows what is said; further up it stays where the reader is.
  const follow = chat.first || atEnd(log), hold = follow ? null : holding(log);
  drawForm();
  const drawn = setHtml(log, html);
  if (follow) log.scrollTop = log.scrollHeight;
  else if (drawn) hold();
  chat.first = false;
}

/// Remembers the row at the top of what is seen, and puts it back there after
/// a redraw that added or dropped rows above it. Rows have no name of their
/// own, so it is the same words at about the same distance from the end.
function holding(log) {
  const rows = () => [...log.querySelectorAll(".c-msg, .c-steps")];
  const top = log.getBoundingClientRect().top, all = rows();
  const at = all.findIndex((row) => row.getBoundingClientRect().bottom > top);
  if (at < 0) return () => {};
  const words = all[at].textContent, offset = all[at].getBoundingClientRect().top - top, fromEnd = all.length - at;
  return () => {
    const now = rows(), off = (i) => Math.abs(now.length - i - fromEnd);
    const same = now.map((row, i) => i).filter((i) => now[i].textContent === words).sort((a, b) => off(a) - off(b))[0];
    if (same !== undefined) log.scrollTop += now[same].getBoundingClientRect().top - top - offset;
  };
}

function drawForm() {
  const says = composer(chat.activity || (chat.up ? "idle" : ""), chat.up);
  $("c-note").textContent = says.note;
  $("c-send").textContent = says.send;
  $("c-send").disabled = Boolean(says.disabled) || Boolean(chat.sending);
  $("c-stop").hidden = !says.interrupt;
  const ask = $("c-ask");
  ask.hidden = !chat.screen;
  if (!chat.screen) return setHtml(ask, "");
  const shown = setHtml(ask, `<pre class="term" id="c-screen" style="--cols:${Number(chat.screen.cols) || 80}">${renderFrame(chat.screen.frame)}</pre>
    ${says.keys ? `<div class="c-keys" role="group" aria-label="Keys">${ANSWER_KEYS.map(([key, label, name]) =>
      `<button type="button" class="btn" data-key="${esc(key)}" aria-label="${name}">${label}</button>`).join("")}</div>` : ""}`);
  // The question is at the foot of the screen.
  if (shown) $("c-screen").scrollTop = $("c-screen").scrollHeight;
}

// -------------------------------------------------------------------- type

/// As tall as what is in it, up to what the stylesheet allows.
function grow() {
  const box = $("c-text"), log = $("c-log"), end = atEnd(log);
  box.style.height = "auto";
  if (box.value) box.style.height = `${box.scrollHeight + 2}px`;
  if (end) log.scrollTop = log.scrollHeight;
}

const raw = (text) => api("/api/agents/input", { method: "POST", body: JSON.stringify({ id: chat.id, text }) });

/// Looks again soon after something was typed, rather than at the next turn.
function soon() {
  if (!chat) return;
  if (chat.timer) clearTimeout(chat.timer);
  chat.timer = setTimeout(look, 300);
}

async function send() {
  const here = chat, box = $("c-text"), text = box.value;
  if (!here || !text.trim() || here.sending || $("c-send").disabled) return;
  here.sending = true;
  drawForm();
  try {
    if (here.activity === "blocked") await raw(text);
    else {
      await api("/api/agents/say", { method: "POST", body: JSON.stringify({ id: here.id, text }) });
      here.sent.push(sentNow(text, here.messages));
    }
    // What was typed while it was on its way is kept.
    const rest = box.value.startsWith(text) ? box.value.slice(text.length) : box.value;
    drafts.set(here.id, rest);
    if (chat === here) { box.value = rest; grow(); here.first = true; draw(); }
  } catch (e) {
    toast(e.message, "bad");
  }
  here.sending = false;
  if (chat === here) { drawForm(); soon(); }
}

function wire() {
  const box = $("c-text");
  box.oninput = () => { if (chat) drafts.set(chat.id, box.value); grow(); };
  // With a real keyboard Enter sends and Shift+Enter is a new line; on a
  // phone Enter is the only new line there is.
  box.onkeydown = (e) => {
    if (e.key !== "Enter" || e.shiftKey || e.isComposing || globalThis.matchMedia?.("(pointer: coarse)").matches) return;
    e.preventDefault();
    send();
  };
  $("c-form").onsubmit = (e) => { e.preventDefault(); send(); };
  const press = (key) => raw(KEYS[key] || key).then(soon, (e) => toast(e.message, "bad"));
  $("c-stop").onclick = () => press("Escape");
  $("c-ask").onclick = (e) => {
    const key = e.target.closest("[data-key]")?.dataset.key;
    if (key) press(key);
  };
  $("c-log").onclick = (e) => {
    if (!e.target.closest("#c-more") || !chat) return;
    chat.limit += PAGE;
    look();
  };
  $("c-log").addEventListener("toggle", (e) => {
    const key = e.target.dataset?.key;
    if (key && chat) chat.open[e.target.open ? "add" : "delete"](key);
  }, true);
}

/// A phone's keyboard covers the page instead of making it smaller, and the
/// box to type into is at the bottom. So the overlay takes the part that is
/// still to be seen.
function fit() {
  const view = globalThis.visualViewport, scrim = chat?.log.closest(".scrim");
  if (!scrim) return;
  const covered = window.innerHeight - view.height > 80 && view.scale < 1.05;
  scrim.style.height = covered ? `${view.height}px` : "";
  scrim.style.top = covered ? `${view.offsetTop}px` : "";
  scrim.style.bottom = covered ? "auto" : "";
  scrim.classList.toggle("typing", covered);
  if (!covered) return;
  for (const el of [chat.log, $("c-screen")]) if (el) el.scrollTop = el.scrollHeight;
}
globalThis.visualViewport?.addEventListener("resize", fit);
globalThis.visualViewport?.addEventListener("scroll", fit);
globalThis.document?.addEventListener?.("visibilitychange", () => { if (!document.hidden && chat?.up) look(); });
