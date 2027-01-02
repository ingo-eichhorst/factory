import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  METRICS, abilities, blockOf, bridgeState, channelOf, differences, fallbackOf, figuresOf, framed, goesWithReport, isDirty, isUnanswered, keepMine, kindLabel,
  lastReport, moveRule, put, putFallback, putRepeat, putRoute, putSend, receive, refusal, repeatKind, repeatText, reportedAt, ruleText, sendKind,
  sendText, spanSeconds, spanText, starter, stateOf, story, takeTheirs, testResult, titleOf,
} from "../js/notifications-model.js";
import { formatDay, formatTime, LAYERS } from "../js/ui-model.js";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const NOW = new Date("2026-11-02T12:00:00Z");
const at = (iso) => formatTime(iso, NOW);

const item = (more = {}) => ({
  key: "blocked:run-1:abcd1234", kind: "blocked", source: "operations", class: "question", scope: "demo", title: "Deploy", text: "Which region?",
  href: "#demo/proc/tasks/task/t1", since: "2026-11-02T08:59:00Z", ...more,
});
const message = (more = {}) => ({
  id: "m1", item: item(more.item), class: "question", state: "waiting", created_at: "2026-11-02T09:00:00Z", digest: "d",
  ...Object.fromEntries(Object.entries(more).filter(([k]) => k !== "item")),
});
const settled = (by, more = {}) => message({ state: "settled", settled_by: by, settled_at: "2026-11-02T10:00:00Z", ...more, item: { title: "", text: "", ...more.item } });

// ------------------------------------------------------------- the frame

test("Notifications is a page of the Dashboard after the Inbox, with its own layer, and is served", () => {
  const index = read("../index.html");
  assert.match(index, /id="tab-inbox">Inbox<\/button>\s*<button id="tab-notifications">Notifications<\/button>/);
  assert.match(index, /<template data-help="notifications">/);
  const app = read("../js/app.js");
  assert.match(app, /dash: \[[^\]]*"inbox", "notifications"\]/);
  assert.match(app, /ev\.type === "task_entry" && ev\.id === "factory:outbox"\) refresh\.notifications\.soon\(\)/);
  assert.ok(LAYERS.includes("message"));
  const served = read("../../crates/factory-daemon/src/ui.rs");
  for (const file of ["notifications.js", "notifications-model.js"]) assert.ok(served.includes(`"js/${file}"`), file);
});

// -------------------------------------------------------- what it was about

test("a settled message says in words what it was about, never its key and never nothing", () => {
  const keys = {
    blocked: ["blocked:6f1c:abcd1234", "A question from radar"],
    approval: ["approval:6f1c", "A run that waited for approval"],
    failed_exhausted: ["failed_exhausted:6f1c", "A run of radar that failed with no retry left"],
    suspected_stuck: ["suspected_stuck:6f1c", "A run of radar that seemed stuck"],
    aging: ["aging:6f1c", "A run of radar that took longer than usual"],
    schedule_late: ["schedule_late:6f1c:2026-11-02T09:00Z", "A scheduled run that was late"],
    schedule_missed: ["schedule_missed:6f1c:2026-11-02", "A schedule that missed its times"],
    liveness_lost: ["liveness_lost:demo/radar", "The session of radar was gone"],
    harness_unhealthy: ["harness_unhealthy:codex", "The harness radar did not start"],
    sandbox_not_ready: ["sandbox_not_ready:demo/radar", "The sandbox of radar was not ready"],
    sandbox_image_stale: ["sandbox_image_stale:demo/radar", "The sandbox image of radar was out of date"],
    credential_expiring: ["credential_expiring:weather-key", "The credential weather-key was about to expire"],
    deadline: ["deadline:CVE-1:early_warning:overdue", "A CRA report (early warning) that was overdue"],
    date: ["date:domain:expired", "Something that had expired"],
    server: ["server:web:prod", "web:prod did not answer"],
    skill_proposal: ["skill_proposal:3", "A proposed change to a skill"],
    backup: ["backup:verify", "A backup that could not be read back"],
    intake: ["intake:t9:security", "An item in the intake that might have been a security report"],
    notify: ["notify:demo/1a2b", "A text from an agent"],
    bridge: ["bridge:mac", "The message bridge of mac was silent or could not do its work"],
    budget: ["budget:6f1c:2027-01:80", "A budget that had used 80% of its limit"],
  };
  for (const [kind, [key, said]] of Object.entries(keys)) {
    const title = titleOf(settled("source", { item: { kind, key, agent: "radar" } }));
    assert.equal(title, said);
    assert.doesNotMatch(title, /6f1c|_|^$/);
  }
  assert.equal(titleOf(settled("source", { item: { key: "rework:6f1c" } })), "Rework that waited to be accepted");
  assert.equal(titleOf(settled("source", { item: { kind: "of_tomorrow", key: "of_tomorrow:1" } })), "Of tomorrow");
  // The daemon's own list of kinds: each of them has a name here.
  const kinds = [...read("../../crates/factory-process/src/owner_messages/mod.rs").matchAll(/pub const KIND_\w+: &str = "(\w+)";/g)].map((m) => m[1]);
  assert.ok(kinds.length >= 9);
  for (const kind of kinds) assert.ok(keys[kind], `${kind} has no words`);
});

test("an open message is named by its own words, a text without a title by its first line", () => {
  assert.equal(titleOf(message()), "Deploy");
  assert.equal(titleOf(message({ item: { title: "", text: "\nThe import is through.\nAll of it." } })), "The import is through.");
});

// ------------------------------------------------------------- its state

test("where a message is now, in words", () => {
  const block = { manager_first: { max_wait: "30m" }, daily_report: { channel: "mail", at: "07:30" } };
  const say = (more) => stateOf(message(more), block, NOW);
  assert.deepEqual(say({ state: "with_manager", manager: { since: "2026-11-02T11:45:00Z", task_id: "t", asked_at: "2026-11-02T11:45:02Z" } }),
    { label: "With the manager", tone: "run", text: `Until ${at("2026-11-02T12:15:00Z")}. What it does not settle comes to you then.` });
  assert.equal(say({ state: "with_manager", manager: { since: "2026-11-02T11:45:00Z" } }).text, `Collected, and handed over with the next ones. It comes to you at ${at("2026-11-02T12:15:00Z")} at the latest.`);
  assert.equal(say({ due_at: "2026-11-02T17:00:00Z" }).text, `Goes at ${at("2026-11-02T17:00:00Z")}.`);
  assert.equal(say({ class: "report" }).text, "Waits for the daily report.");
  assert.match(stateOf(message({ class: "report" }), {}, NOW).text, /^Kept and listed here: there is no daily report/);
  assert.equal(say({ attempts: 2, due_at: "2026-11-02T12:05:00Z", error: "chat not found" }).text, `Tried twice, next try ${at("2026-11-02T12:05:00Z")}: chat not found`);
  const way = { channel: "mac", leg: "queued", at: "2026-11-02T11:58:00Z" };
  assert.equal(say({ on_its_way: way, due_at: "2026-11-02T12:08:00Z" }).text, `Of mac, since ${at(way.at)}. At ${at("2026-11-02T12:08:00Z")} the fallback takes over.`);
  assert.equal(say({ state: "sent", sends: 1, channel: "phone", last_sent_at: "2026-11-02T11:00:00Z", due_at: "2026-11-02T13:00:00Z" }).text,
    `On phone at ${at("2026-11-02T11:00:00Z")}. Said again at ${at("2026-11-02T13:00:00Z")} if it is still open.`);
  const seen = { state: "read", sends: 1, channel: "mac", read_at: "2026-11-02T11:03:00Z" };
  assert.equal(say(seen).text, `On mac at ${at("2026-11-02T11:03:00Z")}.`, "nothing to answer");
  assert.equal(say({ ...seen, item: { actions: ["answer"] } }).text, `On mac at ${at("2026-11-02T11:03:00Z")}, not answered yet.`);
  assert.deepEqual(say({ state: "failed", error: "chat not found" }), { label: "Not sent", tone: "bad", text: "Every try failed: chat not found." });
  assert.deepEqual(say({ state: "sent", sends: 1, channel: "mail", last_sent_at: "2026-11-02T11:00:00Z", error: "mail did not confirm it; it may not have arrived" }),
    { label: "Sent, not confirmed", tone: "warn", text: `On mail at ${at("2026-11-02T11:00:00Z")}: mail did not confirm it; it may not have arrived.` });
});

// "Not sent" is for what did not reach anybody: a reminder that failed, or an
// outbox that was switched off, takes nothing back.
test("what the owner has had is never called not sent", () => {
  const had = { sends: 1, channel: "phone", first_sent_at: "2026-11-02T09:01:00Z", last_sent_at: "2026-11-02T09:01:00Z" };
  const read = { ...had, channel: "mac", read_at: "2026-11-02T09:20:00Z" };
  const off = (more) => stateOf(settled("switched off", more), null, NOW);
  assert.deepEqual(off(had), { label: "Sent", tone: "none", text: `On phone at ${at("2026-11-02T09:01:00Z")}. The notifications were switched off since.` });
  assert.deepEqual(off(read), { label: "Read", tone: "none", text: `On mac at ${at("2026-11-02T09:20:00Z")}. The notifications were switched off since.` });
  assert.deepEqual(off({}), { label: "Not sent", tone: "none", text: "The notifications were switched off." });
  assert.equal(off({ sends: 1 }).label, "Sent", "one from before its time was written down");
  assert.deepEqual(off({ ...read, answered_at: "2026-11-02T09:30:00Z" }), { label: "Answered", tone: "none", text: "The notifications were switched off since." });
  assert.deepEqual(stateOf(settled("source", { ...read, answered_at: "2026-11-02T09:30:00Z" }), null, NOW), { label: "Answered", tone: "none", text: "" }, "nobody is called source");
  assert.equal(off({ manager: { since: "2026-11-02T09:00:00Z", outcome: { decision: "settled", at: "2026-11-02T09:10:00Z" } } }).label, "Settled by the manager");
  const last = (more) => story(settled("switched off", more), [], null, NOW).at(-1).text;
  assert.deepEqual([last(had), last({ ...read, answered_at: "2026-11-02T09:30:00Z" })], Array(2).fill("The notifications were switched off"));

  const expired = stateOf(settled("expired", { ...had, item: { kind: "notify" } }), null, NOW);
  assert.deepEqual([expired.label, expired.text], ["Sent", `On phone at ${at("2026-11-02T09:01:00Z")}. It is no longer current.`]);
  assert.equal(stateOf(settled("delivered", read), null, NOW).label, "Read");

  const open = (more) => stateOf(message(more), null, NOW);
  const failed = open({ ...read, state: "failed", error: "chat not found" });
  assert.deepEqual([failed.label, failed.tone, failed.text], ["Read", "warn", `On mac at ${at("2026-11-02T09:20:00Z")}. The reminder did not go: chat not found.`]);
  assert.equal(open({ ...had, state: "sent", on_its_way: { channel: "mac", leg: "bounced", at: "2026-11-02T11:00:00Z" } }).label, "Reminder not sent yet");
  assert.equal(open({ ...read, state: "sent" }).label, "Read", "it was switched off and on again");
  assert.equal(open({ ...read, state: "sent", last_sent_at: "2026-11-02T10:00:00Z" }).label, "Sent", "a reminder nobody has read");
  assert.match(open({ ...had, state: "sent", attempts: 1, error: "chat not found" }).text, /^The reminder was tried once: chat not found/);
});

test("what the manager settled is not with the manager any more, though its source still reports it", () => {
  const done = message({ state: "with_manager", manager: { since: "2026-11-02T11:00:00Z", outcome: { decision: "settled", at: "2026-11-02T11:20:00Z", reason: "restarted it, it answers again" } } });
  const { label, text, tone } = stateOf(done, { manager_first: { max_wait: "30m" } }, NOW);
  assert.deepEqual([label, tone], ["Settled by the manager", "ok"]);
  assert.match(text, /^restarted it, it answers again\. It stays here until/);
  assert.ok(!isUnanswered({ ...done, item: { ...done.item, actions: ["answer"] } }));
  const answered = stateOf({ ...done, manager: { ...done.manager, outcome: { decision: "answered", at: "2026-11-02T11:20:00Z" } } }, null, NOW);
  assert.deepEqual([answered.label, answered.text.startsWith("By the manager.")], ["Answered", true]);
});

test("what was answered stays in the list until it has moved on, and is not asked again", () => {
  const rejected = message({ state: "answered", settled_by: "the owner on phone", answered_at: "2026-11-02T11:00:00Z", item: { kind: "approval", actions: ["approve"] } });
  assert.equal(stateOf(rejected, null, NOW).text, "By the owner on phone. It stays here until what it is about has moved on.");
  assert.ok(!isUnanswered(rejected));
  assert.ok(isUnanswered(message({ state: "sent", item: { actions: ["approve"] } })));
  assert.ok(isUnanswered(message({ state: "with_manager", manager: { since: "2026-11-02T11:45:00Z" }, item: { actions: ["answer"] } })), "nobody has to wait for the manager");
  assert.ok(!isUnanswered(message({ state: "sent" })), "nothing to say about it");
});

test("why a message is settled is said for every word the daemon has for it", () => {
  for (const [by, label] of [["source", "Over"], ["manager", "Settled by the manager"], ["delivered", "Arrived"], ["sent", "Sent"],
    ["expired", "Expired"], ["switched off", "Not sent"]]) {
    const said = stateOf(settled(by), null, NOW);
    assert.equal(said.label, label);
    assert.match(said.text, /\.$/);
  }
  // An answered one stays answered when it is over.
  const answered = (by, more) => stateOf(settled(by, { state: "answered", ...more }), null, NOW);
  assert.deepEqual(answered("the owner on phone"), { label: "Answered", tone: "none", text: "By the owner on phone." });
  assert.equal(answered("manager", { manager: { outcome: { decision: "answered", at: "2026-11-02T09:30:00Z" } } }).text, "By the manager.");
});

test("reported is when it was first seen, also after the manager's turn moved its time", () => {
  assert.equal(reportedAt(message({ created_at: "2026-11-02T10:00:00Z", manager: { since: "2026-11-02T09:30:00Z" } })), "2026-11-02T09:30:00Z");
  assert.equal(reportedAt(message({ manager: { since: "2026-11-02T09:30:00Z" } })), "2026-11-02T09:00:00Z");
});

test("the story is everything that happened, in order, and what comes next", () => {
  const told = story(message({
    state: "sent", sends: 2, channel: "spare", due_at: "2026-11-02T14:00:00Z", created_at: "2026-11-02T09:30:00Z",
    manager: { since: "2026-11-02T09:00:00Z", task_id: "decide", asked_at: "2026-11-02T09:01:00Z",
      outcome: { decision: "escalated", at: "2026-11-02T09:30:00Z", reason: "it is your money", why: "money" } },
    given_up: ["2026-11-02T10:30:00Z"],
  }), [
    { id: "s2", channel: "spare", message_ids: ["m1", "m2"], reminder: 1, at: "2026-11-02T11:00:00Z", state: "sent", instead_of: "phone" },
    { id: "s3", channel: "phone", message_ids: ["m1", "m2"], reminder: 1, at: "2026-11-02T11:00:00Z", state: "failed" },
    { id: "s1", channel: "mac", message_ids: ["m1"], reminder: 0, at: "2026-11-02T09:31:00Z", state: "failed", late_at: "2026-11-02T09:41:00Z", left_at: "2026-11-02T09:45:00Z" },
  ], null, NOW);
  assert.deepEqual(told.map((s) => s.text), [
    "Reported by: Inbox",
    "The manager got it",
    "The manager left it to you: it costs money",
    "On mac: did not go",
    "The bridge of mac had kept it too long",
    "Given up: every try had failed",
    "Reminder 1 on phone: did not go",
    "Reminder 1 on spare: sent",
    `Said again at ${at("2026-11-02T14:00:00Z")} if it is still open.`,
  ]);
  assert.equal(told[1].task, "decide");
  assert.equal(told[7].detail, "In place of phone, which did not take it, in one list with 1 more.");
  assert.deepEqual([told[8].next, told[8].at], [true, "2026-11-02T14:00:00Z"]);

  // Until when the bridge has it is known before it is over.
  const way = { channel: "mac", leg: "queued", at: "2026-11-02T11:58:00Z" };
  const queued = [{ id: "s1", channel: "mac", message_ids: ["m1"], at: "2026-11-02T11:58:00Z", state: "queued", late_at: "2026-11-02T12:08:00Z" }];
  const waits = (now) => story(message({ on_its_way: way, due_at: "2026-11-02T12:08:00Z" }), queued, null, now).map((s) => s.text);
  assert.deepEqual(waits(NOW).slice(1), ["On mac: handed to the bridge, which has not sent it yet", `At ${at("2026-11-02T12:08:00Z")} the fallback takes over, unless the bridge has sent it.`]);
  assert.ok(waits(new Date("2026-11-02T12:09:00Z")).includes("The bridge of mac had kept it too long"));
  const turn = story(message({ state: "with_manager", manager: { since: "2026-11-02T11:45:00Z" } }), [], { manager_first: { max_wait: "30m" } }, NOW);
  assert.equal(turn.at(-1).text, `It comes to you at ${at("2026-11-02T12:15:00Z")} unless the manager settles it.`);

  const over = story(settled("the owner on phone", { state: "answered", answered_at: "2026-11-02T09:50:00Z" }));
  assert.deepEqual(over.map((s) => s.text), ["Reported by: Inbox", "Answered by the owner on phone", "What it was about is over"]);
  assert.ok(!over.some((s) => s.next), "nothing comes after it");

  // The report is no send of the outbox's own, and still it arrived.
  const reported = story(settled("delivered", { class: "report", sends: 1, channel: "mail", first_sent_at: "2026-11-02T06:30:00Z", item: { kind: "notify", source: "notify" } }));
  assert.equal(reported[0].text, "On mail: sent with the daily report");
});

// ------------------------------------------------------ the daily report

test("what became of the last report is said in the page's own words", () => {
  const say = (state, more = {}) => lastReport({ day: "2026-11-01", state, channel: "mail", ...more }, NOW);
  const day = formatDay("2026-11-01T12:00:00", NOW);
  assert.equal(lastReport(undefined, NOW), null);
  assert.deepEqual(say("failed", { error: "550 no such mailbox" }), { tone: "bad", text: `The report of ${day} did not go: 550 no such mailbox. The next one covers its time too.` });
  assert.equal(say("waiting").text, `The report of ${day} did not go yet, and is tried again.`);
  assert.equal(say("unconfirmed").text, `Nobody knows whether the report of ${day} arrived.`);
  assert.equal(say("queued", { channel: "mac" }).text, `The report of ${day} still waits for the message bridge of mac.`);
});

test("a class goes with the report by default only when it is for the record", () => {
  assert.deepEqual(["report", "update"].map((cls) => goesWithReport(cls, { routes: {} })), [true, false]);
  assert.deepEqual(["report", "update"].map((cls) => goesWithReport(cls, { routes: { report: { send: "now" }, update: { send: "daily_report" } } })), [false, true]);
});

// ------------------------------------------------------------- the figures

test("the line of figures asks for metrics there are, and knows a day's rate", async () => {
  const defined = read("../../crates/factory-assurance/src/owner_message_metrics.rs");
  for (const { id } of METRICS) assert.ok(defined.includes(`"${id.split(".")[0]}"`), id);
  const figures = figuresOf({ registry: [{ id: "a", title: "A", unit: "per_day" }], values: [{ id: "a", value: 0.5, reason: "over 4 days" }, { id: "b", value: null }] });
  assert.deepEqual(figures.get("a"), { value: 0.5, unit: "per_day", title: "A", reason: "over 4 days" });
  assert.equal(figures.get("b").unit, null);
  const { formatUnitValue, exactUnitValue } = await import("../js/goals-model.js");
  assert.equal(formatUnitValue(0.5, "per_day"), "0.5/day");
  assert.equal(exactUnitValue(0.25, "per_day"), "0.25/day");
});

// ------------------------------------------------------------ the settings

test("spans, times and repeats are said as a person says them", () => {
  assert.deepEqual(["30s", "5m", "2h", "28d", "soon", "0m", ""].map(spanSeconds), [30, 300, 7200, 2419200, null, null, null]);
  assert.deepEqual([spanText("1h"), spanText("30m"), spanText("soon")], ["1 hour", "30 minutes", "soon"]);
  assert.deepEqual([sendText("now"), sendText("daily_report"), sendText({ at: ["12:00", "18:00"] }), sendText({ every: "4h" })],
    ["at once", "with the daily report", "at 12:00 and 18:00", "every 4 hours"]);
  assert.deepEqual([repeatText(null), repeatText({ every: "1h", max: 3 }), repeatText({ every: "24h", max: 1 }), repeatText({ every: "1h", max: 0 })],
    ["never", "every hour, 3 times", "every 24 hours, once", "never"]);
  assert.deepEqual([sendKind(undefined), sendKind("now"), sendKind({ at: "12" }), sendKind({ every: "4h" })], ["", "now", "at", "every"]);
  assert.deepEqual([repeatKind(undefined), repeatKind({ every: "1h", max: 0 }), repeatKind({ every: "1h", max: "" }), repeatKind({ every: "1h", max: 3 })], ["", "never", "on", "on"]);
});

const BLOCK = {
  language: "en", timezone: "Europe/Berlin",
  routes: { question: { channel: "phone", fallback: "spare", fallback_after: "20m" }, urgent: { channel: "phone", repeat: { every: "1h", max: 2 } } },
  rules: [{ match: { kind: "aging" }, class: "report" }],
};
const draft = () => JSON.parse(JSON.stringify(BLOCK));

test("a setting that is taken out is not written as its default", () => {
  const d = draft();
  put(d, ["timezone"], "");
  put(d, ["quiet_hours", "from"], "21:00");
  put(d, ["quiet_hours", "from"], "");
  assert.ok(!("timezone" in d) && !("quiet_hours" in d));
  putRoute(d, "urgent", "quiet_hours", "respect");
  putRoute(d, "urgent", "quiet_hours", "");
  putRepeat(d, "urgent", "form", "");
  assert.deepEqual(d.routes.urgent, { channel: "phone" });
});

test("a class without a route of its own keeps what it borrowed when it gets one", () => {
  const d = draft();
  assert.deepEqual([channelOf(d, "update"), fallbackOf(d, "update"), fallbackOf(d, "urgent")], ["phone", "spare", ""]);
  putSend(d, "update", "form", "at");
  assert.deepEqual(d.routes.update, { channel: "phone", fallback: "spare", fallback_after: "20m", send: { at: "12:00, 18:00" } });
  putFallback(d, "update", "");
  assert.deepEqual(d.routes.update, { channel: "phone", send: { at: "12:00, 18:00" } });
  putRoute(d, "update", "channel", "");
  assert.ok(!("update" in d.routes), "like questions again");
  putRoute(d, "report", "quiet_hours", "");
  assert.ok(!("report" in d.routes), "nothing was said, nothing is written");
  putFallback(d, "report", "");
  assert.deepEqual(d.routes.report, { channel: "phone" }, "no fallback where questions have one is a route of its own");
});

test("what was typed is sent as the daemon reads it, and what makes no sense as it was typed", () => {
  const d = draft();
  putSend(d, "update", "form", "at");
  putSend(d, "update", "at", " 9:00;18:00 ");
  putRepeat(d, "question", "form", "on");
  putRepeat(d, "question", "max", "5");
  putRepeat(d, "urgent", "max", "many");
  put(d, ["burst"], "4");
  put(d, ["link_base"], " https://factory.example.net ");
  d.rules.push({ match: { kind: "", scope: "demo", source: "" }, class: "urgent" });
  const block = blockOf(d);
  assert.deepEqual(block.routes.update.send, { at: ["9:00", "18:00"] });
  assert.deepEqual(block.routes.question.repeat, { every: "24h", max: 5 });
  assert.equal(block.routes.urgent.repeat.max, "many");
  assert.deepEqual([block.burst, block.link_base], [4, "https://factory.example.net"]);
  assert.deepEqual(block.rules[1], { match: { scope: "demo" }, class: "urgent" });
  // What is typed is still there as it was typed.
  assert.equal(d.routes.update.send.at, " 9:00;18:00 ");
  d.rules = [];
  assert.ok(!("rules" in blockOf(d)));
});

test("a part this page does not know goes back as it came", () => {
  const d = { ...draft(), of_tomorrow: { a: [1, 2] } };
  put(d, ["language"], "de");
  assert.deepEqual(blockOf(d), { ...BLOCK, language: "de", of_tomorrow: { a: [1, 2] } });
});

test("a form is changed when saving it would change something", () => {
  assert.ok(!isDirty(draft(), BLOCK));
  const d = draft();
  put(d, ["timezone"], "UTC");
  assert.ok(isDirty(d, BLOCK));
  put(d, ["timezone"], "Europe/Berlin");
  assert.ok(!isDirty(d, BLOCK), "whatever the order of the keys");
  assert.ok(isDirty(starter("phone"), null));
  assert.ok(!isDirty(null, null));
});

const view = (version, notifications, more = {}) => ({ version, notifications, channels: [], ...more });

test("an answer that arrives under a half-filled form leaves what is in it, and says that somebody else was there", () => {
  let form = receive(null, view("v1", BLOCK));
  assert.deepEqual([form.draft, form.base.version, form.theirs], [BLOCK, "v1", null]);
  put(form.draft, ["timezone"], "UTC");

  // The same block again: a bridge fell silent, nothing else.
  form = receive(form, view("v1", BLOCK, { channels: [{ name: "mac" }] }));
  assert.deepEqual([form.draft.timezone, form.theirs, form.view.channels.length], ["UTC", null, 1]);

  const theirs = { ...draft(), language: "de" };
  form = receive(form, view("v2", theirs));
  assert.deepEqual([form.draft.timezone, form.base.version, form.theirs.version], ["UTC", "v1", "v2"]);
  const mine = keepMine(form);
  assert.deepEqual([mine.draft.timezone, mine.base.version, mine.theirs], ["UTC", "v2", null]);
  assert.deepEqual([takeTheirs(form).draft.language, takeTheirs(form).draft.timezone], ["de", "Europe/Berlin"]);

  // Nothing was typed: the new one is simply shown.
  const clean = receive(receive(null, view("v1", BLOCK)), view("v2", theirs));
  assert.deepEqual([clean.draft, clean.theirs], [theirs, null]);
});

test("what somebody else changed is named", () => {
  const theirs = draft();
  theirs.routes.question.channel = "spare";
  theirs.rules = [];
  assert.deepEqual(differences(BLOCK, theirs), ["how question messages go out", "the rules"]);
});

test("rules are moved, and say what they look at", () => {
  assert.deepEqual(moveRule(["a", "b", "c"], 2, -1), ["a", "c", "b"]);
  assert.deepEqual(moveRule(["a", "b", "c"], 0, -1), ["a", "b", "c"]);
  assert.equal(ruleText({ match: { kind: "failed_exhausted", scope: "demo" } }), "Failed, no retry left, in demo and below");
  assert.match(ruleText({ match: {} }), /pick/);
  assert.equal(kindLabel("server"), "Server down");
});

/// The daemon's own words: `outbox_page_tests.rs` holds it to the same file.
test("a refusal stands at the setting it is about", () => {
  const cases = JSON.parse(read("fixtures/notification-refusals.json"));
  assert.ok(cases.length > 20);
  for (const { what, says, field } of cases) {
    const read = refusal(says);
    assert.equal(read.field, field, `${what}: ${says}`);
    assert.ok(read.text && !/invalid|^notifications|expected u\d|line \d+ column/.test(read.text), read.text);
  }
  const text = (what) => refusal(cases.find((c) => c.what === what).says).text;
  assert.equal(text("a number in words"), '"many" is not a whole number');
  assert.equal(text("no channel for questions"), "channel is missing");
  assert.match(text("a timezone nobody knows"), /^"Europe\/Atlantis" is not a timezone/);
});

test("a refusal about no setting stands above the form, and somebody else's change is told apart", () => {
  const edited = refusal("invalid request: notifications: in /x/config.yaml is not the one in effect: the file was edited since the daemon started. Restart the daemon to use it");
  assert.deepEqual([edited.field, edited.conflict], [null, undefined]);
  assert.match(edited.text, /^in \/x\/config\.yaml/);
  assert.ok(refusal("invalid request: notifications: was changed by somebody else meanwhile; nothing was written").conflict);
  assert.deepEqual(refusal("500 Internal Server Error"), { field: null, text: "500 Internal Server Error" });
});

// ------------------------------------------------------- channels and tests

test("a channel says what it can do and whether its bridge is there", () => {
  assert.deepEqual(abilities({ inbound: true, buttons: true, files: true, sensitive: "full" }), ["takes replies", "buttons", "files"]);
  assert.deepEqual(abilities({ inbound: false, sensitive: "reduced" }), ["no replies", "told nothing of sensitive scopes"]);
  const bridge = (more) => bridgeState({ bridge: { channel: "mac", quiet_since: "2026-11-02T11:59:00Z", waiting: 0, ...more } }, NOW);
  assert.equal(bridgeState({}, NOW), null);
  assert.deepEqual(bridge(), { tone: "ok", text: "its bridge is there" });
  assert.match(bridge({ quiet_since: "2026-11-02T11:54:00Z", waiting: 2 }).text, /^no bridge: .*, 2 waiting for it$/);
  assert.equal(bridge({ quiet_since: "2026-11-02T11:54:00Z" }).tone, "ok", "nobody waits for it yet");
  assert.equal(bridge({ problem: "cannot_read" }).tone, "bad");
});

test("a test says what came of it, and with a bridge what came of it since", () => {
  assert.deepEqual(testResult({ channel: "phone", sent: true }), { tone: "ok", text: "Sent on phone. Look whether it is there." });
  assert.equal(testResult({ channel: "phone", sent: false, error: "chat not found" }).text, "It did not go on phone: chat not found");
  const queued = { channel: "mac", sent: false, queued: true, delivery: "d1" };
  const steps = [null, { state: "sent" }, { state: "delivered" }, { state: "read" }, { state: "failed", error: "exit status 1" }].map((d) => testResult(queued, d));
  assert.deepEqual(steps.map((s) => [s.tone, !!s.wait]), [["run", true], ["ok", true], ["ok", false], ["ok", false], ["bad", false]]);
  assert.match(steps[4].text, /exit status 1/);
});

// ---------------------------------------------------------------- the page

const HOSTS = ["notif-messages", "notif-next", "notif-bundles", "notif-report", "notif-form", "notif-save", "notif-rules", "notif-settings", "notif-tabs", "notif-error", "notif-sub"];
function stub() {
  const els = Object.fromEntries(HOSTS.map((id) => [id, { innerHTML: "", textContent: "", hidden: false, classList: { toggle() {} } }]));
  globalThis.document = { addEventListener() {}, getElementById: (id) => els[id] || null, querySelector: () => null, activeElement: null };
  return els;
}
stub();
const { state } = await import("../js/core.js");
const { loadNotifications, notificationTabs, storyHtml } = await import("../js/notifications.js");

const choices = {
  defaults: [
    { class: "urgent", channel: "", fallback_after: "10m", send: "now", quiet_hours: "ignore", repeat: { every: "1h", max: 3 } },
    { class: "question", channel: "", fallback_after: "10m", send: "now", quiet_hours: "respect" },
    { class: "update", channel: "", fallback_after: "10m", send: { at: ["12:00", "18:00"] }, quiet_hours: "respect" },
    { class: "report", channel: "", fallback_after: "10m", send: "daily_report", quiet_hours: "respect" },
  ],
  burst: 3, batch: "15m", kinds: ["aging", "server"], sources: ["operations"], sensitive: ["private"],
};
const CHANNELS = [{ name: "phone", kind: "telegram", inbound: true, buttons: true, files: true, sensitive: "full" }, { name: "spare", kind: "telegram", inbound: false, sensitive: "reduced" }, { name: "post", kind: "email", inbound: false, sensitive: "reduced" }];

/// The page over made-up answers of the daemon.
async function shown(tab, { block = BLOCK, version = "v1", messages = [], more = {} } = {}) {
  const els = stub();
  state.tab = "notifications";
  state.scopes = [{ name: "demo", path: "projects/demo", agents: [] }];
  state.tasks = new Map();
  const asked = [];
  const answers = {
    "/api/notifications": { notifications: { notifications: block, version, routes: [], channels: CHANNELS, sensitive: [], without_effect: [], choices } },
    "/api/owner-messages": { messages, total: messages.length },
    "/api/metrics": { registry: [], values: [] },
    "/api/rules": { rules: { policy: "/x/company/policy.md", kept_out: ["private"], rules: [{ id: "ab12", date: "2026-11-01", scope: "demo", asked: "May I <b>deploy</b>?", answer: "yes, at night" }] } },
    "/api/notifications/preview": { preview: { at: "2026-11-02T12:00:00Z", bundles: [{ class: "update", at: "2026-11-02T17:00:00Z", channel: "phone", messages: 2, texts: ["ℹ️ 2 updates\n<script>"] }], report: { built: false, waiting: 2, note: "there is no daily report: the block has no daily_report:; 2 message(s) are kept for it and listed by `factory notifications list`" } } },
    ...more,
  };
  globalThis.fetch = async (path) => {
    asked.push(path);
    const answer = answers[path.split("?")[0]];
    return { status: answer ? 200 : 400, json: async () => (answer ? { status: "ok", data: answer } : { status: "error", message: `no ${path}` }) };
  };
  notificationTabs.open(tab);
  await loadNotifications();
  return { els, asked };
}

test("the list says for each message what it is, where it is and where to answer, and nothing in it is markup", async () => {
  const { els, asked } = await shown("messages", { messages: [
    message({ id: "m1", state: "sent", sends: 1, channel: "phone", first_sent_at: "2026-11-02T09:00:10Z", last_sent_at: "2026-11-02T09:00:10Z", item: { title: "<img src=x>", actions: ["answer"] } }),
    settled("source", { id: "m2", class: "update", item: { kind: "server", key: "server:web" } }),
  ] });
  const html = els["notif-messages"].innerHTML;
  assert.ok(html.includes("&lt;img src=x&gt;") && !html.includes("<img"));
  assert.match(html, /web did not answer/);
  // The layer's segment comes from index.html, which is not here.
  assert.match(html, /<a class="btn" href="#demo\/inbox">Answer in the Inbox<\/a>/);
  assert.equal(html.match(/Answer in the Inbox/g).length, 1, "nobody answers what is settled");
  assert.ok(!html.includes("<textarea"), "no second place to answer");
  assert.ok(asked.some((p) => p.startsWith("/api/owner-messages?show=all&limit=")));
});

test("the whole of a settled message says that its words are not kept, and links to what it was about", () => {
  const html = storyHtml(settled("source"), [], null, NOW);
  assert.match(html, /not kept once it is settled/);
  assert.match(html, /href="#demo\/proc\/tasks\/task\/t1">Open what it is about/);
  assert.ok(!storyHtml(settled("source", { item: { href: "javascript:alert(1)" } }), [], null, NOW).includes("javascript:"));
});

test("the form shows what the block does not say as the default, and lists the channels with what they can do", async () => {
  const { els } = await shown("settings");
  const html = els["notif-form"].innerHTML;
  assert.match(html, /<option value="" selected>default: at 12:00 and 18:00<\/option>/);
  assert.match(html, /<option value="" selected>default: never<\/option>/);
  assert.match(html, /<option value="" selected>like questions \(phone\)<\/option>/);
  assert.match(html, /takes replies · buttons · files/);
  assert.match(html, /data-key="fallback_after"/, "a wait that is set is shown, bridge or not");
  assert.equal(html.match(/data-key="fallback_after"/g).length, 1, "and is not offered where no bridge is");
  assert.match(html, /told nothing of sensitive scopes/);
  assert.match(html, /config\.yaml/);
  assert.match(html, /Default: the scopes the manager is kept out of \(private\)/);
  assert.match(html, /nothing yet: pick|Running long/);
  assert.match(els["notif-save"].innerHTML, /data-do="save" disabled>/, "nothing was changed");
});

test("without a block the page says what it is and offers a start, and no form", async () => {
  // Another instance: what the page held of the last one is not it.
  const { els } = await shown("settings", { block: null, version: "none" });
  assert.match(els["notif-form"].innerHTML, /Notifications are off/);
  assert.match(els["notif-form"].innerHTML, /Nothing is switched on before you save/);
  assert.match(els["notif-form"].innerHTML, /<option value="phone">phone \(Telegram\)<\/option>/);
  assert.equal(els["notif-save"].innerHTML, "");
  const { els: next } = await shown("next", { block: null, version: "none" });
  assert.match(next["notif-bundles"].innerHTML, /Notifications are off/);
  assert.equal(next["notif-report"].innerHTML, "");
});

test("what goes next is shown as it would read, and the standing rules with their file", async () => {
  const { els } = await shown("next");
  assert.match(els["notif-bundles"].innerHTML, /2 messages, .* on phone/);
  assert.ok(els["notif-bundles"].innerHTML.includes("&lt;script&gt;"));
  const { els: rules } = await shown("rules");
  assert.match(rules["notif-rules"].innerHTML, /company\/policy\.md/);
  assert.match(rules["notif-rules"].innerHTML, /yes, at night/);
  assert.ok(rules["notif-rules"].innerHTML.includes("&lt;b&gt;deploy"));
  assert.match(rules["notif-rules"].innerHTML, /data-withdraw="ab12"/);
  assert.match(rules["notif-rules"].innerHTML, /made from an answer/);
});

const LETTER = { built: true, waiting: 1, at: "2026-11-03T06:30:00Z", channel: "post", subject: "Daily report 3 Nov: <2> need you", text: "Since yesterday 07:30: 2 need you.\n<b>", html: `<!DOCTYPE html><html><head><title>x</title></head><body><a href="https://x.test/">"2" need you</a></body></html>`,
  note: "the last report, of 2026-11-02, was not sent: 550 no such mailbox", last: { day: "2026-11-02", state: "failed", channel: "post", error: "550 no such mailbox" } };
const preview = (report) => ({ "/api/notifications/preview": { preview: { at: "2026-11-02T12:00:00Z", bundles: [], report } } });

test("the daily report is shown as the mail looks, in a frame that may do nothing, beside its text", async () => {
  const { els } = await shown("next", { more: preview(LETTER) });
  const html = els["notif-report"].innerHTML;
  const frame = /<iframe [^>]*>/.exec(html)[0];
  assert.match(frame, / sandbox="" /);
  assert.ok(!/allow/.test(frame.replace(/srcdoc="[^"]*"/, "")), frame);
  assert.ok(frame.includes(`srcdoc="&lt;!DOCTYPE html&gt;`) && frame.includes("&quot;2&quot; need you"), "the whole letter, as a value");
  assert.match(framed(LETTER.html), /<head><base target="_blank"><title>/, "a link does not lead the frame away");
  assert.ok(html.includes("Daily report 3 Nov: &lt;2&gt; need you") && html.includes("2 need you.\n&lt;b&gt;"));
  assert.match(html, /The daily report, <time[^>]*>[^<]*<\/time> on post/);
});

test("on a chat the report is its text, and nothing is shown that does not go there", async () => {
  const { els } = await shown("next", { more: preview({ ...LETTER, channel: "phone" }) });
  const html = els["notif-report"].innerHTML;
  assert.ok(!html.includes("<iframe") && !html.includes("Subject") && html.includes("2 need you."));
  assert.match(html, /^[^]*Telegram gets it as this text/);
});

// The daemon's own notes are for a terminal.
test("the page says in its own words that there is no report, or what became of the last", async () => {
  const { els } = await shown("next");
  const none = els["notif-report"].innerHTML;
  assert.match(none, /There is none: it has no channel and no time yet\. 2 messages are kept for it/);
  assert.match(none, /data-do="to-report">Set it up/);
  const { els: late } = await shown("next", { more: preview(LETTER) });
  assert.match(late["notif-report"].innerHTML, /did not go: 550 no such mailbox\. The next one covers its time too\./);
  for (const html of [none, late["notif-report"].innerHTML]) assert.doesNotMatch(html, /`|daily_report:|message\(s\)|was not sent/);
});

test("the report's settings name its channel and time, try that channel out, and say where its messages go", async () => {
  const without = (await shown("settings", { version: "v2" })).els["notif-form"].innerHTML;
  assert.match(without, /id="nf-daily_report" data-toggle/);
  assert.match(without, /There is no daily report yet, so these are only kept/);
  assert.ok(!without.includes("nf-daily_report.at"));
  const block = { ...BLOCK, daily_report: { channel: "post", at: "07:30" } };
  const html = (await shown("settings", { block, version: "v3" })).els["notif-form"].innerHTML;
  assert.match(html, /<option value="post" selected>post \(E-mail\)<\/option>/);
  assert.match(html, /id="nf-daily_report\.at" value="07:30"/);
  assert.match(html, /data-test="daily_report" data-channel="post">Send a test on post/);
  assert.match(html, /On post, with the report, and not on the channel above/);
  assert.match(html, /data-do="to-next"/);
});

test("a part that cannot be read says why, and the rest of the page stands", async () => {
  const { els } = await shown("rules", { more: { "/api/rules": undefined } });
  assert.match(els["notif-rules"].innerHTML, /no \/api\/rules/);
  const { els: none } = await shown("messages", { more: { "/api/notifications": undefined } });
  assert.match(none["notif-error"].textContent, /could not be read/);
});
