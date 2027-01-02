//! Accounts on the Agent observation page (#470), over made-up accounts.
import test from "node:test";
import assert from "node:assert/strict";

globalThis.document = { addEventListener() {}, getElementById: () => null };
const { accountRow, accountsHTML, waitCell } = await import("../js/accounts-model.js");
const { notStartedNote, windowName } = await import("../js/pending-model.js");
const { taskActions } = await import("../js/task-model.js");
const { nowLine } = await import("../js/tasks.js");
const { loadSection, observationTabs } = await import("../js/observation.js");

const AT = "2027-01-02T10:00:00Z";
const week = { window_minutes: 10080, used_percent: 41.6, resets_at: "2027-01-05T10:00:00Z", read_at: "2027-01-02T09:57:00Z", state: "current", from: "usage" };
const short = { ...week, window_minutes: 300, used_percent: 100, resets_at: "2027-01-02T12:00:00Z" };
const plan = { name: "example-plan", vendor: "example", plan: "Max", kind: "subscription", agents: [{ scope: "demo", agent: "builder", harness: "h" }], windows: [short, week] };
const report = (...accounts) => ({ at: AT, observer: "stub", accounts });
const words = (html) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();
const has = (html, parts) => { for (const part of parts) assert.ok(words(html).includes(part), `${part} in: ${words(html)}`); };
const row = (more) => accountRow({ ...plan, ...more }, report());

test("a window says how full it is, when it is reset and how old that is", () => {
  has(row(), ["example-plan example · Max", "5 hours 100 % resets", "7 days 42 % resets", "read 3m ago", "last told to a run or a standing agent here", "demo/builder"]);
  const from = (window) => ({ ...window, from: "observer" });
  has(row({ windows: [from(short), from(week)] }), ["said by the session observer stub"]);
  assert.deepEqual(row().match(/data-full="\w+"/g), ['data-full="true"', 'data-full="false"']);
  assert.match(row({ wait: { at_percent: 40, waiting: 0 }, windows: [week] }), /data-full="true"/, "full is where new runs wait");
  has(row({ windows: [short, from(week)] }), ["read 3m ago · last told to a run or a standing agent here 7 days", "read 3m ago · said by the session observer stub"]);
});

test("an old reading and one from before the reset say so, and nothing unknown reads 0 %", () => {
  has(row({ windows: [{ ...week, state: "old", read_at: "2027-01-01T10:00:00Z" }] }), ["42 % old", "read 1d ago"]);
  has(row({ windows: [{ ...short, state: "reset", resets_at: "2027-01-02T09:00:00Z" }] }), ["100 % reset since was reset"]);
  const unknown = row({ windows: [{ window_minutes: 300, state: "unknown" }] });
  has(unknown, ["5 hours unknown", "nobody said when it was read"]);
  assert.ok(!/\b0 %/.test(words(unknown)));
});

test("an account nobody declared is listed as such, with what to do", () => {
  const html = accountRow({ reference: "account-0a1b2c", vendor: "example", note: "Seen and not declared. Give `it` a <name>." }, report());
  has(html, ["account-0a1b2c not declared", "Seen and not declared.", "&lt;name&gt;"]);
  assert.match(html, /<code>it<\/code>/);
});

test("waiting is off unless somebody set it, and says until when and how many wait", () => {
  assert.equal(words(waitCell(plan)), "off");
  assert.equal(words(waitCell({ wait: { at_percent: 95, waiting: 0 } })), "on from 95 % on");
  const now = { at_percent: 95, waiting: 1, full: { until: short.resets_at, used_percent: 100 } };
  has(waitCell({ wait: now }), ["new runs wait until", "1 task waits"]);
  has(waitCell({ wait: { ...now, waiting: 2 } }), ["2 tasks wait"]);
  assert.ok(!words(waitCell({ wait: now })).includes("newer figure"));
  has(waitCell({ wait: { ...now, full: { ...now.full, old_at: AT } } }), ["or already", "if nobody hears a newer figure"]);
});

test("a window is named by its length", () => {
  assert.deepEqual([300, 60, 10080, 1440, 90, null].map(windowName), ["5 hours", "1 hour", "7 days", "1 day", "90 minutes", "window"]);
});

test("the section says what it cannot know, and keeps the rows beside an error", () => {
  has(accountsHTML(null), ["Asking"]);
  has(accountsHTML({ report: { ...report(plan), missing: [{ what: "accounts", why: "No observer <says>." }] } }), ["example-plan", "No observer &lt;says&gt;."]);
  has(accountsHTML({ report: report() }), ["No AI account is declared"]);
  has(accountsHTML({ error: "no <answer>", report: report(plan) }), ["no &lt;answer&gt;", "example-plan"]);
});

test("a task that waits for a reset says why and until when, and a person can start it anyway", () => {
  const account = { account: "example-plan", window_minutes: 300, used_percent: 97.2, until: "2027-01-02T12:00:00Z" };
  const task = { id: "t1", status: "pending", slot_wait: { agent: "builder", scope: "demo", since: AT, account } };
  const note = notStartedNote(task);
  for (const part of ["example-plan is at 97 % of its 5 hours", "starts by itself after the reset on 2 Jan", "anyway"]) assert.ok(note.includes(part), note);
  assert.ok(!note.includes("newer figure"), "its reading holds until the reset");
  const week = { ...account, window_minutes: 10080, until: "2027-01-06T12:00:00Z", old_at: "2027-01-03T10:00:00Z" };
  assert.match(notStartedNote({ ...task, slot_wait: { ...task.slot_wait, account: week } }), /after the reset on 6 Jan.*, or already on 3 Jan.* if nobody hears a newer figure/);
  const { run, anyway, release } = taskActions(task, null);
  assert.deepEqual([run, anyway, release], [false, true, false]);
  assert.equal(taskActions({ ...task, slot_wait: { agent: "builder" } }, null).anyway, false);
  assert.equal(taskActions(task, { id: "r" }).anyway, false, "it runs");
});

test("the card of a held retry and of a held part names the account", () => {
  const account = { account: "example-plan", window_minutes: 300, used_percent: 97.2, until: "2027-01-02T12:00:00Z" };
  const held = { id: "t1", status: "pending", slot_wait: { agent: "builder", scope: "demo", since: AT, account } };
  const retry = { failure: { kind: "session_gone", attempt: 1 }, pending_retry: { attempts: 1, resume_at: AT } };
  for (const task of [held, { ...held, ...retry }, { ...held, depends_on: ["t0"] }]) {
    has(nowLine(task, "waiting").html, ["Waits until 2 Jan", "example-plan at 97 %"]);
  }
  has(nowLine({ ...held, ...retry, slot_wait: undefined }, "waiting").html, ["retry"]);
});

test("its tab asks the daemon for the accounts, and only while it is open", async () => {
  const asked = [];
  globalThis.fetch = async (url) => {
    asked.push(String(url));
    return new Response(JSON.stringify({ status: "ok", data: { kind: "ai_accounts", report: report() } }), { status: 200, headers: { "content-type": "application/json" } });
  };
  observationTabs.open("live");
  await loadSection();
  observationTabs.open("accounts");
  await loadSection();
  await loadSection();
  assert.deepEqual(asked.map((url) => url.replace(/^.*\/api/, "/api")), ["/api/observe/accounts"]);
  observationTabs.open("live");
});
