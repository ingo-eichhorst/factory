//! The Notifications page (#463): what the owner was told and how that went,
//! what goes out next, where each class goes and when, and the standing rules.
//!
//! The daemon decides everything here. The page shows its answers, and the one
//! thing it sends is the whole `notifications:` block a person edited, with the
//! version they began from: a change by somebody else in between is refused
//! there and shown here, never overwritten. Nothing is answered here either;
//! the Inbox does that.
//!
//! What is typed into the form is written into the draft on every key, and the
//! form is redrawn only from it: a live update, a refusal or a look at another
//! tab loses nothing.

import { $, api, esc, state } from "./core.js";
import { routeHref, writeHash } from "./scopes.js";
import { confirmDialog, fold, layerLink, onMore, pageTabs, relPath, scopeLink, setHtml, shortId, taskLink, timeText, toast, agentLink } from "./ui.js";
import { moreHtml } from "./ui-model.js";
import { pageDetail } from "./detail.js";
import { formatUnitValue } from "./goals-model.js";
import {
  CLASSES, MATCH, METRICS,
  abilities, blockOf, bridgeState, channelKind, channelOf, classLabel, clone, differences, fallbackOf, figuresOf, framed, get, goesWithReport, hasWords,
  isDirty, isOpen, isUnanswered, keepMine, kindLabel, lastReport, listText, moveRule, newRule, put, putFallback, putRepeat, putRoute, putSend, quietText, receive, refusal,
  repeatKind, repeatText, reportedAt, ruleText, sendKind, sendText, sourceLabel, spanText, starter, stateOf, story, takeTheirs,
  testResult, titleOf,
} from "./notifications-model.js";

const TABS = ["messages", "next", "settings", "rules"];
/// How many messages a page of them has, and how many more each press adds.
const PAGE = 30;
/// The numbers move slowly and are worked out anew on every read.
const METRICS_MS = 60_000;

let asked = 0;
let form = null;        // what `receive` made of the daemon's answers
let failure = null;     // the block could not be read
let refused = null;     // what the last save was refused with
let saving = false;
let list = null;        // { messages, total } or { error }
let shows = "all";
let shownClass = "";
let limit = PAGE;
let preview = null;     // { preview } or { error }
let rules = null;       // { rules } or { error }
let figures = null;     // { values, at }
const tests = new Map(); // class, or REPORT -> { tone, text }
/// The daily report's place among the settings, and among the tests.
const REPORT = "daily_report";

/// The page's part of the address: the tab, and for the messages which of them.
export const notificationTabs = pageTabs(TABS, "Notifications");
export const notificationsTail = notificationTabs.tail({
  write: () => (notificationTabs.current === "messages" ? [shows === "all" && !shownClass ? "" : shows, shownClass].filter(Boolean) : []),
  read: ([show, cls], again) => {
    if (notificationTabs.current === "messages") {
      shows = ["open", "settled"].includes(show) ? show : "all";
      shownClass = CLASSES.some((c) => c.id === cls) ? cls : "";
      limit = PAGE;
    }
    if (again) void loadNotifications();
  },
});

// --------------------------------------------------------------- loading

async function attempt(load) {
  try { return await load(); } catch (e) { return { error: e.message }; }
}

/// Read the block, and what the tab on screen shows. The message that is open
/// over whatever page is read again too.
export async function loadNotifications() {
  const mine = ++asked;
  const tab = notificationTabs.current;
  const onPage = state.tab === "notifications";
  const view = attempt(async () => (await api("/api/notifications")).notifications);
  const part = onPage ? loadTab(tab) : null;
  const open = storyOpen() ? readStory(storyOpen()) : null;
  const answer = await view;
  if (mine !== asked) return;
  if (answer.error) failure = answer.error;
  else { failure = null; form = receive(form, answer); }
  render();
  await Promise.all([part, open]);
  if (mine !== asked) return;
  render();
}

async function loadTab(tab) {
  if (tab === "messages") {
    const query = `/api/owner-messages?show=${shows}${shownClass ? `&class=${shownClass}` : ""}&limit=${limit}`;
    const [answer] = await Promise.all([attempt(() => api(query)), loadFigures()]);
    list = answer;
  }
  if (tab === "next") preview = await attempt(() => api("/api/notifications/preview"));
  if (tab === "rules") rules = await attempt(async () => ({ rules: (await api("/api/rules")).rules }));
}

/// Extra: without them the page says everything else.
async function loadFigures() {
  if (figures && Date.now() - figures.at < METRICS_MS) return;
  const answer = await attempt(() => api(`/api/metrics?ids=${METRICS.map((m) => m.id).join(",")}`));
  figures = answer.error ? null : { values: figuresOf(answer), at: Date.now() };
}

// ------------------------------------------------------------- the frame

function render() {
  storyOverlay.render();
  if (state.tab !== "notifications") return;
  const error = $("notif-error");
  if (error) { error.textContent = failure ? `The settings could not be read: ${failure}` : ""; error.hidden = !failure; }
  const sub = $("notif-sub");
  if (sub) sub.textContent = !form ? "" : form.base.block ? "on" : "off";
  notificationTabs.apply($("notif-tabs"), [
    { id: "messages", label: "Messages", els: [$("notif-messages")] },
    { id: "next", label: "Next", els: [$("notif-next")] },
    { id: "settings", label: "Settings", dot: changed() ? "warn" : undefined, els: [$("notif-settings")] },
    { id: "rules", label: "Standing rules", els: [$("notif-rules")] },
  ]);
  setHtml($("notif-messages"), messagesHtml());
  // Two hosts: a bundle that changed does not reload the report somebody reads.
  setHtml($("notif-bundles"), bundlesHtml());
  setHtml($("notif-report"), reportHtml());
  setHtml($("notif-rules"), rulesHtml());
  drawSettings();
}

const changed = () => !!form && isDirty(form.draft, form.base.block);
const block = () => form?.base.block || null;

// -------------------------------------------------------------- messages

const stat = ({ tone, label }, more = "") => `<span class="stat${more}" data-tone="${esc(tone)}"><i></i>${esc(label)}</span>`;
const classTag = (cls) => `<span class="tag notif-class" data-class="${esc(cls)}">${esc(classLabel(cls))}</span>`;
const fragment = (href) => (/^#/.test(href || "") ? href : "");

function figuresHtml() {
  if (!figures) return "";
  const shown = METRICS.map(({ id, label, one }) => {
    const value = figures.values.get(id);
    if (!value) return "";
    const text = formatUnitValue(value.value, value.unit);
    return `<a class="ref" href="${esc(`${routeHref(null, "metrics")}/metric/${encodeURIComponent(id)}`)}" title="${esc([value.title, value.reason].filter(Boolean).join(": "))}"><b>${esc(text)}</b> ${esc(value.value === 1 && one ? one : label)}</a>`;
  }).filter(Boolean);
  return shown.length ? `<p class="notif-figures">${shown.join("")}</p>` : "";
}

function messageRow(message, now) {
  const { item } = message;
  const where = stateOf(message, block(), now);
  const times = [
    `reported ${timeText(reportedAt(message))}`,
    message.first_sent_at && `sent ${timeText(message.first_sent_at)}`,
    message.read_at && `read ${timeText(message.read_at)}`,
    message.answered_at && `answered ${timeText(message.answered_at)}`,
    message.settled_at && message.settled_at !== message.answered_at && `settled ${timeText(message.settled_at)}`,
  ].filter(Boolean);
  const title = layerLink(["message", message.id], titleOf(message), { scope: item.scope });
  return `<li class="notif-row${isOpen(message) ? "" : " over"}">
    ${classTag(message.class)}
    <div class="notif-what"><div class="title${hasWords(message) ? "" : " was"}">${title}</div>
      <div class="notif-where">${stat(where)} <span>${esc(where.text)}</span></div>
      <div class="sub">${[esc(kindLabel(item.kind)), item.scope && scopeLink(item.scope), ...times].filter(Boolean).join(" · ")}</div></div>
    ${isUnanswered(message) ? `<a class="btn" href="${esc(routeHref(item.scope || null, "inbox"))}">Answer in the Inbox</a>` : ""}</li>`;
}

function messagesHtml() {
  const seg = [["all", "All"], ["open", "Open"], ["settled", "Settled"]].map(([id, label]) =>
    `<button type="button" data-shows="${id}" class="${id === shows ? "on" : ""}" aria-pressed="${id === shows}">${label}</button>`).join("");
  const classes = `<option value="">every class</option>${CLASSES.map((c) => `<option value="${c.id}"${c.id === shownClass ? " selected" : ""}>${c.label}</option>`).join("")}`;
  const tools = `<div class="notif-tools"><span class="seg" role="group" aria-label="Which messages">${seg}</span>
    <label>Class <select id="notif-class">${classes}</select></label>
    ${list && !list.error ? `<span class="sub">${list.total} ${list.total === 1 ? "message" : "messages"}</span>` : ""}</div>`;
  const now = new Date();
  let body = `<div class="empty">loading…</div>`;
  if (list?.error) body = `<p class="empty">${esc(list.error)}</p>`;
  else if (list?.messages.length) {
    body = `<ul class="notif-list">${list.messages.map((m) => messageRow(m, now)).join("")}</ul>${moreHtml("notif", list.messages.length, list.total, PAGE)}`;
  } else if (list) {
    body = `<p class="empty">${shows === "all" && !shownClass ? "Nothing was sent yet. Whatever needs you will be listed here." : "None of these."}</p>`;
  }
  return `${offHtml()}${figuresHtml()}${tools}<section>${body}</section>`;
}

// ---------------------------------------------------- one message's story

let told = null; // { id, message, sends } or { id, error }
const storyOpen = () => (state.layer?.kind === "message" ? state.layer.args()[0] : null);

async function readStory(id) {
  const answer = await attempt(() => api(`/api/owner-messages/${encodeURIComponent(id)}`));
  if (storyOpen() === id) told = { id, ...answer };
}

const storyOverlay = pageDetail("message", "Message", ([id], pane, view) => {
  if (told?.id !== id) {
    told = { id };
    view.head("…", "");
    setHtml(pane, `<div class="empty">loading…</div>`);
    void loadNotifications();
    return;
  }
  if (told.error) { view.head("Message", ""); setHtml(pane, `<p class="empty">${esc(told.error)}</p>`); return; }
  if (!told.message) return;
  const { message, sends } = told;
  view.head(esc(titleOf(message)), `${classTag(message.class)} ${esc(kindLabel(message.item.kind))}`);
  setHtml(pane, storyHtml(message, sends, block()));
});

const aside = (label, text, scope) => (text ? `<dt>${label}</dt><dd>${fold(text, 6, undefined, { scope })}</dd>` : "");

export function storyHtml(message, sends, inEffect, now = new Date()) {
  const { item } = message;
  const where = stateOf(message, inEffect, now);
  const source = fragment(item.href);
  const options = item.choice?.options || [];
  const words = hasWords(message)
    ? `${item.text ? `<div class="notif-text">${esc(item.text)}</div>` : ""}
      ${options.length ? `<p class="sub">It offers ${options.length === 1 ? "one answer" : `${options.length} answers`}${item.choice.multi ? ", several may be picked" : ""}:</p><ol class="notif-options">${options.map((o) => `<li>${esc(o)}</li>`).join("")}</ol>` : ""}
      <dl class="notif-facts">${aside("Recommended", item.recommendation, item.scope)}${aside("Tried already", item.tried, item.scope)}${aside("Why it is yours", item.why_owner, item.scope)}</dl>`
    : `<p class="sub">What it said is not kept once it is settled.</p>`;
  const steps = story(message, sends, inEffect, now).map((s) => `<li class="${s.next ? "next" : ""}"${s.tone ? ` data-tone="${esc(s.tone)}"` : ""}>
      <span class="notif-at">${s.next ? "Next" : timeText(s.at)}</span>
      <div>${esc(s.text)}${s.task ? ` · ${taskLink(s.task, undefined, { label: "its task" })}` : ""}${s.detail ? `<div class="sub">${esc(s.detail)}</div>` : ""}</div></li>`).join("");
  const acts = [
    isUnanswered(message) && `<a class="btn primary" href="${esc(routeHref(item.scope || null, "inbox"))}">Answer in the Inbox</a>`,
    source && `<a class="btn" href="${esc(source)}">Open what it is about</a>`,
  ].filter(Boolean).join("");
  return `<p class="notif-where">${stat(where)} <span>${esc(where.text)}</span></p>
    ${acts ? `<div class="row-btns">${acts}</div>` : ""}
    <h3>What it said</h3>${words}
    <h3>What happened</h3><ol class="notif-story">${steps}</ol>
    <h3>Where it comes from</h3>
    <dl class="notif-facts"><dt>Source</dt><dd>${esc(sourceLabel(item.source))}</dd>
      ${item.scope ? `<dt>Scope</dt><dd>${scopeLink(item.scope)}</dd>` : ""}
      ${item.agent ? `<dt>Agent</dt><dd>${agentLink(item.scope, item.agent)}</dd>` : ""}
      ${item.task_id ? `<dt>Task</dt><dd>${taskLink(item.task_id, item.run_id, { scope: item.scope })}</dd>` : ""}
      <dt>Since</dt><dd>${timeText(item.since)}</dd>
      <dt>Id</dt><dd>${shortId(message.id)}</dd></dl>`;
}

// ------------------------------------------------------------------ next

function bundlesHtml() {
  if (form && !block()) return offHtml();
  if (!preview) return `<div class="empty">loading…</div>`;
  if (preview.error) return `<section><p class="empty">${esc(preview.error)}</p></section>`;
  const { bundles } = preview.preview;
  const cards = bundles.map((b) => `<section class="notif-next"><h3>${classTag(b.class)} ${b.messages ? `${b.messages} ${b.messages === 1 ? "message" : "messages"}, ${timeText(b.at)} on ${esc(b.channel)}` : `nothing waits; next time ${timeText(b.at)} on ${esc(b.channel)}`}</h3>
      ${b.texts.map((t) => `<div class="notif-text">${esc(t)}</div>`).join("")}</section>`).join("");
  return `<p class="sub notif-lead">What is collected, as it would read if it went now. What goes at once is not collected, so it is not here.</p>
    ${cards || `<section class="notif-next"><p class="empty">Nothing is collected for set times: each message goes at once or with the daily report.</p></section>`}`;
}

/// The next daily report as it would read now: for a mail its page and its
/// text, for a chat the text, which is all that goes there.
function reportHtml() {
  const report = preview?.preview?.report;
  if (!report || (form && !block())) return "";
  if (!report.built) {
    const kept = report.waiting ? ` ${report.waiting === 1 ? "One message is" : `${report.waiting} messages are`} kept for it and listed under Messages.` : "";
    return `<section class="notif-next"><h3>The daily report</h3><p>There is none: it has no channel and no time yet.${kept}</p>
      <p><button type="button" class="btn" data-do="to-report">Set it up</button></p></section>`;
  }
  const kind = form?.view.channels.find((c) => c.name === report.channel)?.kind;
  const last = lastReport(report.last);
  const text = `<div class="notif-text" tabindex="0" role="region" aria-label="The report as plain text" data-keep-scroll="report">${esc(report.text)}</div>`;
  // No `allow-` at all: no script, no form, no window, and an origin of its own.
  const letter = kind === "email"
    ? `<dl class="notif-facts"><dt>Subject</dt><dd>${esc(report.subject)}</dd></dl>
      <div class="notif-letter"><figure><figcaption>As the mail looks</figcaption><iframe class="notif-mail" sandbox="" title="The report as the mail looks" srcdoc="${esc(framed(report.html || ""))}"></iframe></figure>
        <figure><figcaption>As its plain text</figcaption>${text}</figure></div>
      <p class="sub">The links work in the mail, not in this preview.</p>`
    : `<p class="sub">${esc(channelKind(kind || "a chat"))} gets it as this text. A mail has more room, and every section whole.</p>${text}`;
  return `<section class="notif-next notif-report"><h3>The daily report, ${timeText(report.at)} on ${esc(report.channel)}</h3>
    ${last ? `<p class="notif-where">${stat({ tone: last.tone, label: last.text }, " notif-said")}</p>` : ""}${letter}</section>`;
}

// ---------------------------------------------------------------- rules

function rulesHtml() {
  if (!rules) return `<div class="empty">loading…</div>`;
  if (rules.error) return `<section><p class="empty">${esc(rules.error)}</p></section>`;
  const { policy, rules: all, kept_out: out = [] } = rules.rules;
  const lead = policy
    ? `They are in <code>${relPath(policy)}</code>, which the manager reads before it asks you. A rule is made from an answer, in the Inbox or on a channel, not here.`
    : "There is no manager with a policy file, so there is nowhere to keep a rule.";
  const rows = all.map((r) => `<li class="notif-row"><div class="notif-what"><div class="title">${esc(r.answer)}</div>
      <div class="notif-where">whenever it asks: ${esc(r.asked)}</div>
      <div class="sub">since ${esc(r.date)}${r.scope ? ` · ${scopeLink(r.scope)}` : " · the whole instance"}</div></div>
      <button type="button" class="btn danger" data-withdraw="${esc(r.id)}">Withdraw</button></li>`).join("");
  return `<p class="sub notif-lead">${lead}${out.length ? ` The manager is kept out of ${out.map(esc).join(", ")}, so an answer there makes none.` : ""}</p>
    <section>${rows ? `<ul class="notif-list">${rows}</ul>` : `<p class="empty">No standing rules. When you answer a question with “always”, it becomes one.</p>`}</section>`;
}

async function withdraw(id) {
  const rule = rules?.rules?.rules.find((r) => r.id === id);
  if (!rule) return;
  const sure = await confirmDialog({
    title: "Withdraw this rule?",
    body: `“${rule.answer}” no longer answers “${rule.asked}”. The next time it comes up, you are asked again.`,
    action: "Withdraw", danger: true,
  });
  if (!sure) return;
  const answer = await attempt(() => api(`/api/rules/${encodeURIComponent(id)}`, { method: "DELETE" }));
  toast(answer?.error ? `Not withdrawn: ${answer.error}` : "Withdrawn.", answer?.error ? "bad" : "ok");
  await loadNotifications();
}

// ------------------------------------------------------------------- off

/// Without a block: what this is, and a start. Nothing is on before a save.
function offHtml() {
  if (!form || form.base.block || form.draft) return "";
  const { channels } = form.view;
  const what = `<p>Notifications are off. Switched on, Factory tells you on a channel of yours what needs you, each thing once: the urgent at once, questions outside your quiet hours, the rest in one list at set times.</p>`;
  const start = channels.length
    ? `<div class="notif-start"><label>Questions go to <select data-first>${channels.map((c) => `<option value="${esc(c.name)}">${esc(c.name)} (${esc(channelKind(c.kind))})</option>`).join("")}</select></label>
        <button type="button" class="btn primary" data-do="start">Set them up</button></div><p class="sub">Nothing is switched on before you save.</p>`
    : `<p class="sub">This instance has no channel yet. Declare one under <code>channels:</code> in its <code>.factory/config.yaml</code> and restart the daemon.</p>`;
  return `<section class="notif-off">${what}${start}</section>`;
}

// -------------------------------------------------------------- settings

const idOf = (field) => `nf-${field}`;

/// One setting: its label, its control, what was refused about it, and a hint.
/// `field` is the path in the block, which is how a refusal finds it.
function field(name, label, control, hint = "") {
  const bad = refused?.field === name ? refused.text : "";
  return `<div class="nf${bad ? " bad" : ""}"><label for="${esc(idOf(name))}">${label}</label>${control}${bad ? `<p class="err" id="${esc(idOf(name))}-err">${esc(bad)}</p>` : ""}${hint ? `<p class="sub">${hint}</p>` : ""}</div>`;
}

const marks = (name) => (refused?.field === name ? ` aria-invalid="true" aria-describedby="${esc(idOf(name))}-err"` : "");
const attrs = (data) => Object.entries(data).map(([k, v]) => ` data-${k}="${esc(v)}"`).join("");

function textBox(name, value, data, placeholder = "", more = "") {
  return `<input type="text" id="${esc(idOf(name))}" value="${esc(value ?? "")}" placeholder="${esc(placeholder)}" autocomplete="off" spellcheck="false"${attrs(data)}${marks(name)}${more}>`;
}

/// `options` are `[value, label]`; a value that is not among them, such as a
/// channel that was taken out of the config, stays and says what it is.
function pick(name, value, options, data) {
  const known = options.some(([v]) => v === (value ?? ""));
  const all = known ? options : [...options, [value, `${value} (not there)`]];
  return `<select id="${esc(idOf(name))}"${attrs(data)}${marks(name)}>${all.map(([v, label]) => `<option value="${esc(v)}"${v === (value ?? "") ? " selected" : ""}>${esc(label)}</option>`).join("")}</select>`;
}

const tick = (name, on, label, data) =>
  `<div class="checkrow"><input type="checkbox" id="${esc(idOf(name))}"${on ? " checked" : ""}${attrs(data)}><label for="${esc(idOf(name))}">${label}</label></div>`;

const channelOptions = () => form.view.channels.map((c) => [c.name, `${c.name} (${channelKind(c.kind)})`]);

function classCard({ id, label, what }) {
  const { draft } = form;
  const own = draft.routes?.[id];
  const normal = form.view.choices.defaults.find((d) => d.class === id) || {};
  const at = (key) => `routes.${id}.${key}`;
  const channel = channelOf(draft, id), fallback = fallbackOf(draft, id);
  const borrowed = id !== "question" && !own;
  const channels = channelOptions();
  const form_ = sendKind(own?.send);
  const again = repeatKind(own?.repeat);
  const late = ["urgent", "question"].includes(id) ? [] : [["daily_report", "with the daily report"]];
  const reference = (name) => form.view.channels.find((c) => c.name === name);
  // Only a channel with a bridge is ever waited for; what is set is shown.
  const waits = fallback && (reference(channel)?.bridge || own?.fallback_after !== undefined || refused?.field === at("fallback_after"));
  const withReport = goesWithReport(id, draft)
    ? draft.daily_report ? `On ${esc(draft.daily_report.channel)}, with the report, and not on the channel above.` : "There is no daily report yet, so these are only kept and listed here."
    : "";
  return `<section class="notif-card" aria-labelledby="nc-${id}"><h3 id="nc-${id}">${classTag(id)} <span class="sub">${what}</span></h3><div class="nf-grid">
    ${field(at("channel"), "Channel", pick(at("channel"), own?.channel ?? "", [...(id === "question" ? (own?.channel ? [] : [["", "pick one"]]) : [["", `like questions (${channelOf(draft, "question") || "none"})`]]), ...channels], { route: id, key: "channel" }))}
    ${field(at("fallback"), "If that does not work", pick(at("fallback"), borrowed ? "" : own?.fallback || "-", [...(borrowed ? [["", `like questions (${fallback || "nothing else"})`]] : []), ["-", "nothing else"], ...channels.filter(([c]) => c !== channel || c === own?.fallback)], { route: id, key: "fallback" }))}
    ${waits ? field(at("fallback_after"), "Wait for its bridge", textBox(at("fallback_after"), own?.fallback_after, { route: id, key: "fallback_after" }, normal.fallback_after), `When the message bridge of ${esc(channel)} has not sent it by then, ${esc(fallback)} does. Default: ${esc(spanText(normal.fallback_after))}.`) : ""}
    ${field(at("send"), "When", `${pick(at("send"), form_, [["", `default: ${sendText(normal.send)}`], ["now", "at once"], ["at", "at set times"], ["every", "every so often"], ...late], { route: id, key: "send", part: "form" })}
      ${form_ === "at" ? textBox(`${at("send")}.at`, listText(own.send.at), { route: id, key: "send", part: "at" }, "12:00, 18:00", ` aria-label="${label}: at these times"`) : ""}
      ${form_ === "every" ? textBox(`${at("send")}.every`, own.send.every, { route: id, key: "send", part: "every" }, "4h", ` aria-label="${label}: how often"`) : ""}`,
    form_ === "at" ? "Times of day, such as 12:00, 18:00." : form_ === "every" ? "Counted from midnight: 30m, 4h." : withReport)}
    ${field(at("quiet_hours"), "In the quiet hours", pick(at("quiet_hours"), own?.quiet_hours ?? "", [["", `default: ${quietText(normal.quiet_hours)}`], ["respect", quietText("respect")], ["ignore", quietText("ignore")]], { route: id, key: "quiet_hours" }))}
    ${field(at("repeat"), "Said again while it is open", `${pick(at("repeat"), again, [["", `default: ${repeatText(normal.repeat)}`], ["never", "never"], ["on", "until you read or answer it"]], { route: id, key: "repeat", part: "form" })}
      ${again === "on" ? `<span class="nf-pair">every ${textBox(`${at("repeat")}.every`, own.repeat.every, { route: id, key: "repeat", part: "every" }, "24h", ` aria-label="${label}: said again after"`)} at most ${textBox(`${at("repeat")}.max`, own.repeat.max, { route: id, key: "repeat", part: "max" }, "3", ` inputmode="numeric" aria-label="${label}: how many times at most"`)} times</span>` : ""}`)}
    </div>${testsHtml(id, [channel, fallback])}</section>`;
}

/// "Send a test on ..." for each of `channels` that is there, and what came of
/// the last one. `place` is a class or the daily report.
function testsHtml(place, channels) {
  const why = !form.base.block ? "Save first." : "";
  const there = channels.filter((c, i) => c && channels.indexOf(c) === i && form.view.channels.some((known) => known.name === c));
  const buttons = there.map((c) => `<button type="button" class="btn" data-test="${place}" data-channel="${esc(c)}"${why ? ` disabled title="${why}"` : ""}>Send a test on ${esc(c)}</button>`).join("");
  return `<div class="notif-test"><div class="row-btns">${buttons}</div>${why && buttons ? `<span class="sub">Save first: a test goes out as the saved settings say.</span>` : ""}
      <span role="status" data-said="${place}">${saidHtml(place)}</span></div>`;
}

const saidHtml = (place) => {
  const test = tests.get(place);
  return test ? stat({ tone: test.tone, label: test.text }, " notif-said") : "";
};

function timesHtml() {
  const { draft, view } = form;
  const quiet = draft.quiet_hours;
  const here = globalThis.location?.origin || "";
  return `<section class="notif-card"><h3>Times, language and links</h3><div class="nf-grid">
    <div class="nf${refused?.field === "quiet_hours" ? " bad" : ""}">${tick("quiet_hours", !!quiet, "Quiet hours", { toggle: "quiet_hours" })}
      ${quiet ? `<span class="nf-pair">from ${textBox("quiet_hours.from", quiet.from, { path: "quiet_hours.from" }, "21:00", ` aria-label="Quiet from"`)} until ${textBox("quiet_hours.until", quiet.until, { path: "quiet_hours.until" }, "08:00", ` aria-label="Quiet until"`)}</span>` : ""}
      ${refused?.field === "quiet_hours" ? `<p class="err" id="nf-quiet_hours-err">${esc(refused.text)}</p>` : ""}
      <p class="sub">${quiet ? "What respects them waits until they are over." : "Without them a message may come at any hour."}</p></div>
    ${field("timezone", "Timezone", textBox("timezone", draft.timezone, { path: "timezone" }, "UTC", ` list="notif-zones"`), "Every time of day here is read in it. Default: UTC.")}
    ${field("language", "Language", pick("language", draft.language || "en", [["en", "English"], ["de", "German"]], { path: "language" }), "Of Factory's own words. What an agent wrote stays as it is.")}
    ${field("link_base", "Address in links", textBox("link_base", draft.link_base, { path: "link_base" }, "https://factory.example.net"), `Without it no message has a link.${!draft.link_base && here ? ` <button type="button" class="linklike" data-do="here">Use ${esc(here)}</button>` : ""}`)}
    ${field("burst", "Singly up to", textBox("burst", draft.burst, { path: "burst" }, String(view.choices.burst), ` inputmode="numeric"`), `More messages than this due at once go as one list. Default: ${view.choices.burst}.`)}
  </div></section>`;
}

function managerHtml() {
  const { draft, view } = form;
  const first = draft.manager_first;
  const { manager, batch } = view.choices;
  return `<section class="notif-card"><h3>The manager first</h3>
    ${tick("manager_first", !!first, `The manager${manager && manager !== "manager" ? ` (${esc(manager)})` : ""} gets every message first that is not urgent`, { toggle: "manager_first" })}
    <p class="sub">It settles what it can, and you hear of the rest with what it tried and recommends. Default: everything comes to you directly.${manager ? "" : " This instance has no manager (<code>daemon.orchestrator</code>), so this does nothing yet."}</p>
    ${first ? `<div class="nf-grid">${field("manager_first.max_wait", "It has", textBox("manager_first.max_wait", first.max_wait, { path: "manager_first.max_wait" }, "30m"), "Then it comes to you anyway.")}
      ${field("manager_first.batch", "Updates are collected for", textBox("manager_first.batch", first.batch, { path: "manager_first.batch" }, batch), `And handed to it together. Default: ${esc(spanText(batch))}, or half of a shorter wait.`)}</div>` : ""}</section>`;
}

function dailyHtml() {
  const { draft, base, view } = form;
  const daily = draft.daily_report;
  const isMail = view.channels.find((c) => c.name === daily?.channel)?.kind === "email";
  return `<section class="notif-card"><h3>The daily report</h3>
    ${tick(REPORT, !!daily, "Send a daily report", { toggle: REPORT })}
    <p class="sub">What needs you, what the manager decided, what failed, what was finished, the deadlines ahead and the cost. It comes on a quiet day too: when it is missing, something is wrong.</p>
    ${daily ? `<div class="nf-grid">${field("daily_report.channel", "Channel", pick("daily_report.channel", daily.channel, channelOptions(), { path: "daily_report.channel" }), isMail ? "As a mail, with every section whole." : "As a text. What is too long for a chat is counted; a mail has all of it.")}
      ${field("daily_report.at", "At", textBox("daily_report.at", daily.at, { path: "daily_report.at" }, "07:30"), "Once a day, also in the quiet hours. The first one comes at the next such time.")}</div>
      ${testsHtml(REPORT, [daily.channel])}${base.block?.daily_report ? `<p><button type="button" class="linklike" data-do="to-next">See the next one as it would read</button></p>` : ""}` : ""}</section>`;
}

function sensitiveHtml() {
  const { draft, view } = form;
  const own = draft.sensitive;
  const normal = view.choices.sensitive || [];
  const names = [...new Set([...(state.scopes || []).map((s) => s.name), ...(own || [])])];
  const bad = refused?.field === "sensitive" ? `<p class="err" id="nf-sensitive-err">${esc(refused.text)}</p>` : "";
  return `<section class="notif-card"><h3>Sensitive scopes</h3>
    <p class="sub">A channel declared with <code>sensitive: reduced</code> is told of them only that something waits. Scopes below them count too.</p>
    ${tick("sensitive", !own, `Default: the scopes the manager is kept out of (${normal.length ? normal.map(esc).join(", ") : "none"})`, { toggle: "sensitive" })}
    ${own ? `<div class="notif-scopes" role="group" aria-label="Sensitive scopes">${names.map((n) => tick(`sensitive.${n}`, own.includes(n), esc(n), { sensitive: n })).join("")}</div>` : ""}${bad}</section>`;
}

function rulesForm() {
  const { draft, view } = form;
  const all = draft.rules || [];
  const scopes = (state.scopes || []).map((s) => [s.name, s.name]);
  const options = { kind: view.choices.kinds.map((k) => [k, kindLabel(k)]), source: view.choices.sources.map((s) => [s, sourceLabel(s)]), scope: scopes };
  const labels = { kind: "Kind", scope: "Scope", source: "Source" };
  const rows = all.map((rule, n) => {
    const at = `rules.${n}`;
    const bad = refused?.field === at ? `<p class="err" id="nf-${at}-err">${esc(refused.text)}</p>` : "";
    return `<li class="notif-rule${bad ? " bad" : ""}" aria-label="Rule ${n + 1}: ${esc(ruleText(rule))}"><span class="notif-n">${n + 1}</span>
      ${MATCH.map((key) => `<label>${labels[key]}${pick(`${at}.${key}`, rule.match?.[key] ?? "", [["", "any"], ...options[key]], { rule: n, match: key })}</label>`).join("")}
      <label>is ${pick(`${at}.class`, rule.class, CLASSES.map((c) => [c.id, c.label]), { rule: n, match: "class" })}</label>
      <span class="row-btns"><button type="button" class="btn icon" id="nf-${at}-up" data-move="-1" data-rule="${n}" aria-label="Move rule ${n + 1} up"${n ? "" : " disabled"}>↑</button>
        <button type="button" class="btn icon" id="nf-${at}-down" data-move="1" data-rule="${n}" aria-label="Move rule ${n + 1} down"${n < all.length - 1 ? "" : " disabled"}>↓</button>
        <button type="button" class="btn danger" data-do="remove-rule" data-rule="${n}" aria-label="Remove rule ${n + 1}">Remove</button></span>${bad}</li>`;
  }).join("");
  return `<section class="notif-card"><h3>Rules</h3><p class="sub">What matches a rule gets its class instead of its usual one. The first that matches decides; everything a rule names must match.</p>
    ${rows ? `<ol class="notif-rules">${rows}</ol>` : `<p class="sub">None: every kind has its usual class.</p>`}
    <button type="button" class="btn" id="nf-add-rule" data-do="add-rule">Add a rule</button></section>`;
}

function channelsHtml(now) {
  const rows = form.view.channels.map((c) => {
    const bridge = bridgeState(c, now);
    return `<li><b>${esc(c.name)}</b> <span class="tag notif-kind">${esc(channelKind(c.kind))}</span> <span>${esc(abilities(c).join(" · "))}</span>${bridge ? ` ${stat({ tone: bridge.tone, label: bridge.text })}` : ""}</li>`;
  }).join("");
  return `<section class="notif-card"><h3>Channels</h3><ul class="notif-channels">${rows}</ul>
    <p class="sub">They are declared under <code>channels:</code> in the instance's <code>.factory/config.yaml</code>, not here.</p></section>`;
}

/// What was refused about no setting in particular stands above the form.
const refusedHtml = () => (refused && !refused.field && !form.theirs ? `<p class="env-note bad" role="alert">${esc(refused.text)}</p>` : "");

/// What somebody else did meanwhile. It stands with Save, which waits for the
/// answer: the form above is never redrawn under somebody who types in it.
function theirsHtml() {
  if (!form.theirs) return "";
  const { block: now } = form.theirs;
  const parts = differences(form.base.block, now);
  return `<div class="env-note warn" role="alert"><b>These settings were changed elsewhere while you were editing${now ? "" : ": the notifications were switched off"}.</b>
      ${now && parts.length ? `Changed there: ${esc(parts.join(", "))}.` : ""} Nothing of yours is saved or lost.
      <div class="row-btns"><button type="button" class="btn" data-do="theirs">Drop mine, show theirs</button><button type="button" class="btn" data-do="mine">Go on with mine</button></div></div>`;
}

function settingsHtml(now = new Date()) {
  if (!form) return failure ? "" : `<div class="empty">loading…</div>`;
  if (!form.draft) return offHtml();
  return `${refusedHtml()}
    <div class="notif-cards">${CLASSES.map(classCard).join("")}</div>
    ${channelsHtml(now)}${timesHtml()}${managerHtml()}${dailyHtml()}${sensitiveHtml()}${rulesForm()}
    ${form.base.block ? `<section class="notif-card"><h3>Switch off</h3><p class="sub">No message goes to you any more, on any channel, and these settings leave the config file.</p>
      <button type="button" class="btn danger" data-do="off">Switch notifications off</button></section>` : ""}`;
}

const zones = () => {
  try { return Intl.supportedValuesOf("timeZone"); } catch { return []; }
};

/// The bar is a host of its own: it says "unsaved" on every key, and the form
/// under it is not redrawn for that.
function drawBar() {
  const dirty = changed();
  const html = !form?.draft ? "" : `${theirsHtml()}<div class="notif-bar${dirty ? " on" : ""}"><span role="status">${saving ? "Saving…" : dirty ? (form.base.block ? "Changes that are not saved" : "Not switched on yet") : "Saved"}</span>
    <button type="button" class="btn" data-do="discard"${dirty && !saving ? "" : " disabled"}>Discard</button>
    <button type="button" class="btn primary" data-do="save"${dirty && !saving && !form.theirs ? "" : " disabled"}>Save</button></div>`;
  setHtml($("notif-save"), html);
}

function drawSettings({ force = false } = {}) {
  setHtml($("notif-form"), settingsHtml(), { force });
  drawBar();
}

/// Redraw after a choice, and put the focus where the person is.
function redraw(focus) {
  drawSettings({ force: true });
  // A rule is refused as a whole.
  if (focus) ($(idOf(focus)) || $(idOf(`${focus}.kind`)) || $(idOf(`${focus}.from`)))?.focus();
}

// ------------------------------------------------------------- what is done

/// A setting was typed or picked: into the draft with it.
function edit(el) {
  const { draft } = form;
  const d = el.dataset;
  const value = el.value;
  // Another choice is not what was refused. A text keeps what was said about
  // it in sight while it is corrected.
  if (el.type !== "text" && refused?.field && el.id.startsWith(idOf(refused.field))) refused = null;
  if (d.route) {
    if (d.key === "send") putSend(draft, d.route, d.part, value);
    else if (d.key === "repeat") putRepeat(draft, d.route, d.part, value);
    else if (d.key === "fallback") { if (value) putFallback(draft, d.route, value === "-" ? "" : value); }
    else putRoute(draft, d.route, d.key, value);
  } else if (d.path) {
    const path = d.path.split(".");
    // A half-typed pair stays a pair: an empty half is the daemon's to refuse.
    if (path.length > 1 && !(path[0] === "manager_first" && path[1] === "batch")) get(draft, path.slice(0, -1))[path.at(-1)] = value;
    else put(draft, path, value);
  } else if (d.rule !== undefined) {
    const rule = draft.rules[Number(d.rule)];
    if (d.match === "class") rule.class = value;
    else rule.match = { ...rule.match, [d.match]: value };
  } else if (d.sensitive !== undefined) {
    draft.sensitive = el.checked ? [...draft.sensitive, d.sensitive] : draft.sensitive.filter((s) => s !== d.sensitive);
  } else if (d.toggle) toggle(d.toggle, el.checked);
}

function toggle(what, on) {
  const { draft, view } = form;
  const fresh = {
    quiet_hours: { from: "21:00", until: "08:00" },
    manager_first: { max_wait: "30m" },
    daily_report: { channel: view.channels.find((c) => c.kind === "email")?.name || channelOf(draft, "report"), at: "07:30" },
  };
  if (what === "sensitive") {
    if (on) delete draft.sensitive;
    else draft.sensitive = [...(view.choices.sensitive || [])];
  } else if (on) draft[what] = form.base.block?.[what] ? clone(form.base.block[what]) : fresh[what];
  else delete draft[what];
}

async function save(notifications) {
  saving = true;
  refused = null;
  // What a test said was about the settings as they were. One that is sent
  // while this is on its way keeps its answer.
  tests.clear();
  drawBar();
  const answer = await attempt(async () => (await api("/api/notifications", {
    method: "PUT", body: JSON.stringify({ notifications, replaces: form.base.version }),
  })).notifications);
  saving = false;
  if (!answer.error) {
    const base = { version: answer.version, block: answer.notifications || null };
    // What was typed while it was on its way is not in it, and stays.
    const typed = notifications && isDirty(form.draft, notifications);
    form = { view: answer, base, draft: typed ? form.draft : clone(base.block), theirs: null };
    toast(notifications ? "Saved. It holds from the next message on." : "Notifications are off.", "ok");
    render();
    void loadNotifications();
    return;
  }
  refused = refusal(answer.error);
  if (refused.conflict) {
    refused = null;
    await loadNotifications();
    // The daemon's answer names it; nothing that arrived says what it is.
    if (!form.theirs) refused = { field: null, text: answer.error };
  }
  render();
  redraw(refused?.field);
  if (!refused?.field) $("notif-form")?.querySelector?.('[role="alert"]')?.scrollIntoView?.({ block: "nearest" });
}

async function switchOff() {
  const sure = await confirmDialog({
    title: "Switch notifications off?",
    body: "From now on Factory sends you nothing, on any channel. What still waits to be sent is dropped, and these settings are taken out of the config file. What needs you stays in the Inbox.",
    action: "Switch off", danger: true,
  });
  if (sure) await save(null);
}

const TEST_WAIT_MS = 3000;
const TEST_TRIES = 40;

async function sendTest(place, channel) {
  const mine = { tone: "run", text: `Sending on ${channel}…` };
  // Into its own place: the form around it may be in somebody's hands by now.
  const say = (result) => {
    Object.assign(mine, result);
    if (tests.get(place) === mine) setHtml($("notif-form")?.querySelector(`[data-said="${place}"]`), saidHtml(place));
  };
  tests.set(place, mine);
  drawSettings({ force: true });
  const cls = place === REPORT ? "report" : place;
  const answer = await attempt(async () => (await api("/api/notifications/test", { method: "POST", body: JSON.stringify({ class: cls, channel }) })).test);
  if (answer.error && !answer.channel) return say({ tone: "bad", text: answer.error });
  let result = testResult(answer, null);
  say(result);
  // A channel with a bridge says later what became of it.
  for (let n = 0; result.wait && answer.delivery && n < TEST_TRIES && tests.get(place) === mine; n += 1) {
    await new Promise((r) => { setTimeout(r, TEST_WAIT_MS); });
    const delivery = await attempt(async () => (await api(`/api/notifications/test/${encodeURIComponent(answer.delivery)}`)).delivery || {});
    result = testResult(answer, delivery.error && !delivery.state ? null : delivery);
    say(result);
  }
}

function act(what, button) {
  const n = Number(button.dataset.rule);
  const { draft } = form;
  switch (what) {
    case "start": {
      form = { ...form, draft: starter(button.closest(".notif-off").querySelector("[data-first]").value) };
      notificationTabs.open("settings");
      render();
      $(idOf("routes.question.channel"))?.focus();
      return;
    }
    case "save": void save(blockOf(draft)); return;
    case "discard": form = takeTheirs(form); refused = null; render(); redraw(); return;
    case "theirs": form = takeTheirs(form); refused = null; render(); redraw(); return;
    case "mine": form = keepMine(form); refused = null; render(); redraw(); return;
    case "off": void switchOff(); return;
    case "here": draft.link_base = globalThis.location.origin; redraw("link_base"); return;
    case "to-next": openTab("next"); return;
    case "to-report": openTab("settings"); $(idOf(REPORT))?.focus(); return;
    case "add-rule": draft.rules = [...(draft.rules || []), newRule()]; redraw(`rules.${draft.rules.length - 1}.kind`); return;
    case "remove-rule": draft.rules = draft.rules.filter((_, i) => i !== n); refused = null; redraw("add-rule"); return;
    default:
  }
}

/// Another tab of this page, from a button on it: an address of its own, as if
/// it was picked above.
function openTab(tab) {
  notificationTabs.open(tab);
  writeHash();
  render();
  void loadNotifications();
}

export function wireNotifications() {
  const view = $("view-notifications");
  if (!view?.addEventListener) return;
  const options = $("notif-zones");
  if (options) options.innerHTML = zones().map((z) => `<option value="${esc(z)}">`).join("");
  view.addEventListener("ui-tab", () => void loadNotifications());
  view.addEventListener("click", (e) => {
    const button = e.target.closest("button");
    if (!button || button.disabled) return;
    const d = button.dataset;
    if (d.do) act(d.do, button);
    else if (d.test) void sendTest(d.test, d.channel);
    else if (d.withdraw) void withdraw(d.withdraw);
    else if (d.shows) narrowTo({ show: d.shows });
    else if (d.move) {
      const from = Number(d.rule), by = Number(d.move);
      form.draft.rules = moveRule(form.draft.rules, from, by);
      refused = null;
      redraw();
      // On the rule that moved, and on a button that still does something.
      const to = from + by, last = form.draft.rules.length - 1;
      $(`nf-rules.${to}-${by < 0 ? (to ? "up" : "down") : to < last ? "down" : "up"}`)?.focus();
    }
  });
  view.addEventListener("input", (e) => {
    if (e.target.type !== "text" || !form?.draft) return;
    edit(e.target);
    drawBar();
  });
  view.addEventListener("change", (e) => {
    if (e.target.id === "notif-class") { narrowTo({ cls: e.target.value }); return; }
    if (e.target.type === "text" || !form?.draft) return;
    edit(e.target);
    const focus = e.target.id;
    drawSettings({ force: true });
    $(focus)?.focus();
  });
  onMore(view, (key) => { if (key === "notif") { limit += PAGE; void loadNotifications(); } });
  const again = $("notif-refresh");
  if (again) again.onclick = () => { figures = null; void loadNotifications(); };
}

function narrowTo({ show = shows, cls = shownClass }) {
  shows = show;
  shownClass = cls;
  limit = PAGE;
  writeHash();
  render();
  void loadNotifications();
}
