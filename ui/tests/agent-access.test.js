//! Access on the Agent observation page (#469), over made-up agents.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { state } from "../js/core.js";

globalThis.document = { addEventListener() {}, getElementById: () => null };
const { ASSESSMENTS, accessHTML, accessRow } = await import("../js/agent-access-model.js");
const { loadSection, observationTabs, observationTail } = await import("../js/observation.js");

const AT = "2027-01-02T10:00:00Z";
const row = (more) => ({ scope: "demo", agent: "builder", area: "network", limit: "allowed", by: "sandbox", what: "1 host and Factory itself", happened: "unknown", assessment: "unknown", ...more });
const REACHED = row({ happened: "yes", source: "sandbox_log", count: 1, hosts: 1, runs: 1, since: "2027-01-01T10:00:00Z", assessment: "in_order" });
const REFUSED = row({ limit: "forbidden", what: "Every other host", happened: "yes", source: "sandbox_log", count: 3, hosts: 2, runs: 1, assessment: "attempt_refused" });
const OUTSIDE = row({ agent: "keeper", limit: "nothing", by: "nobody", what: "Nothing that Factory knows of", why: "nobody watches it", assessment: "blind" });
const UNUSED = row({
  agent: "keeper", area: "grants", by: "factory", what: "2 grants of the role `clerk`", happened: "no", source: "factory_check", assessment: "more_than_needed",
  grants: [{ grant: "task.run", count: 0 }, { grant: "task.edit", count: 0 }], suggestion: "task.edit, task.run: not used in 30 days.",
});
const words = (html) => html.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();
const has = (html, parts) => { for (const part of parts) assert.ok(words(html).includes(part), `${part} in: ${words(html)}`); };
const report = (rows) => ({ report: { at: AT, rows, missing: [{ what: "log", why: "A log is never <complete>." }] } });

test("a sandboxed agent shows the host it reached and the one it was refused, each from the sandbox", () => {
  has(accessRow(REACHED), ["builder", "Network", "sandbox", "used once", "1 host · logs of 1 run · watched since", "sandbox log", "in order"]);
  has(accessRow(REFUSED), ["forbids: Every other host", "tried and refused 3 times", "2 hosts", "attempt refused: look at it"]);
});

test("outside a sandbox the limit reads nobody and the rest unknown, never unused", () => {
  const html = accessRow(OUTSIDE);
  has(html, ["keeper", "nobody", "Nothing that Factory knows of", "unknown", "nobody watches it", "none", "blind"]);
  assert.ok(!/not used/.test(html));
  assert.match(html, /<strong class="tag warn">nobody</);
});

test("grants are named with how often, and a suggestion has its evidence beside it", () => {
  has(accessRow(UNUSED), ["Factory grants", "Factory's role check", "not used", "task.run, task.edit", "more allowed than needed", "not used in 30 days"]);
  const refused = row({ area: "grants", by: "factory", limit: "forbidden", happened: "yes", count: 4, assessment: "attempt_refused", grants: [{ count: 1 }, { grant: "task.delete", count: 3 }] });
  has(accessRow(refused), ["task.delete (3), what only the owner may do (1)"]);
  has(accessRow({ ...refused, happened: "no", grants: [], assessment: "quiet" }), ["nothing was refused", "quiet"]);
  assert.match(accessRow(UNUSED), /2 grants of the role <code>clerk<\/code>/);
});

test("every assessment of the daemon has its words", () => {
  for (const id of ["in_order", "more_than_needed", "unknown", "attempt_refused", "quiet", "attempts_not_seen", "gap", "open_risk", "blind"]) {
    has(accessRow(row({ assessment: id })), [ASSESSMENTS[id][1]]);
  }
});

test("instances that run differently are told apart", () => {
  has(accessRow({ ...OUTSIDE, instances: [1, 3] }), ["instance #1, #3"]);
});

test("the section can show one assessment, counts each, and says what limits it", () => {
  const all = accessHTML(report([REACHED, REFUSED, OUTSIDE, UNUSED]));
  has(all, ["everything (4)", "blind (1)", "in order (1)", "A log is never &lt;complete&gt;."]);
  assert.equal(all.match(/<tr><td>/g).length, 4);
  assert.ok(!all.includes(`value="gap"`), "an assessment nobody has is not offered");
  const one = accessHTML(report([REACHED, REFUSED, OUTSIDE, UNUSED]), "blind");
  assert.equal(one.match(/<tr><td>/g).length, 1);
  assert.match(one, /value="blind" selected/);
  has(accessHTML(report([REACHED]), "blind"), ["blind (0)"]);
  has(accessHTML(report([])), ["No agents are declared here."]);
  has(accessHTML({ error: "no such <scope>" }), ["no such &lt;scope&gt;"]);
  has(accessHTML(null), ["Asking…"]);
});

test("what an agent's scope or name says is never markup", () => {
  const html = accessRow(row({ agent: "<b>", scope: "<i>", what: "<u>", why: "<s>" }));
  for (const tag of ["<b>", "<i>", "<u>", "<s>"]) assert.ok(!html.includes(tag), tag);
});

test("it is asked for only while it is open, and at most once a minute for one scope", async () => {
  const asked = [];
  globalThis.fetch = async (url) => {
    asked.push(String(url));
    const body = JSON.stringify({ status: "ok", data: { kind: "agent_access", report: { at: AT, rows: [] } } });
    return new Response(body, { status: 200, headers: { "content-type": "application/json" } });
  };
  state.scope = "";
  observationTabs.open("live");
  await loadSection();
  assert.equal(asked.length, 0, "another tab is open");
  observationTabs.open("access");
  await loadSection();
  await loadSection();
  assert.equal(asked.length, 1);
  await loadSection({ again: true });
  state.scope = "projects/demo";
  await loadSection();
  assert.equal(asked.length, 3);
  assert.match(asked[2], /\/api\/observe\/access\?scope=projects%2Fdemo$/);
  state.scope = "library";
  observationTail.read(["access"], true);
  assert.equal(asked.length, 4, "Back, Forward and a link open it without a click");
  observationTail.read([], true);
  assert.equal(observationTabs.current, "live");
  assert.deepEqual(observationTail.write(), []);
  state.scope = "";
});

test("the section is on the page and its notes do not mix with the sessions'", () => {
  const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
  assert.match(read("../index.html"), /<section id="observation-access" class="tab-off"><\/section>/);
  assert.match(read("../app.css"), /#view-observation:has\(#observation-access:not\(\.tab-off\), #observation-accounts:not\(\.tab-off\)\) #observation-missing/);
});
