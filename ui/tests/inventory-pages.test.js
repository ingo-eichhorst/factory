// The pure parts of the Agent, Environment and Infrastructure pages (#403).
import test from "node:test";
import assert from "node:assert/strict";

import { fitStep, isQuiet } from "../js/occupancy-model.js";
import { primaryAction, rowState } from "../js/agents-model.js";
import { groupSandboxes } from "../js/sandboxes.js";
import { homePath } from "../js/secrets.js";
import { pickScopes } from "../js/dependencies.js";
import { disclose, stat } from "../js/infra-model.js";
import { sortEntries } from "../js/dates-model.js";

// `modal.js`, which the roles view opens its form in, listens on the document
// as it loads -- so there has to be one before the view is imported.
globalThis.document = { addEventListener() {}, getElementById: () => null };
const { roleHeadline } = await import("../js/roles.js");

test("an agent row with nothing on it folds; a standing one never does", () => {
  const row = { lifetime: "task", blocks: [], planned: [], sessions: [], live: false, slots: [] };
  assert.equal(isQuiet(row), true);
  assert.equal(isQuiet({ ...row, lifetime: "permanent" }), false);
  assert.equal(isQuiet({ ...row, blocks: [{}] }), false);
});

test("a narrow chart takes fewer ticks, so their labels do not overlap", () => {
  const day = 24 * 3600 * 1000;
  assert.ok(fitStep(day, 200) > fitStep(day, 2000));
  assert.ok((fitStep(day, 200) * 60000 / day) * 200 >= 52); // steps are minutes
});

test("a roster row says one state and offers the one action that fits it", () => {
  assert.equal(rowState({ lifetime: "task", state: "task", active: [] }).word, "idle");
  const busy = { lifetime: "task", state: "task", active: [{ status: "running" }, { status: "blocked" }] };
  assert.equal(rowState(busy).word, "blocked");
  assert.equal(primaryAction({ lifetime: "task", state: "task", active: [] }), "task");
});

test("a role's headline is the start of its description", () => {
  assert.equal(roleHeadline({ describe: "runs a scope: creates the work" }), "Runs a scope");
});

test("agents with the same sandbox settings share a line, within their scope", () => {
  const row = (scope, agent, sandbox = "none") =>
    ({ scope, agent, sandbox, enforced: false, runtime: "herdr", lifetime: "task", worktree_capable: true, readiness: null });
  const groups = groupSandboxes([row("a", "x"), row("a", "y"), row("a", "z", "docker"), row("b", "x")]);
  assert.equal(groups.length, 2);
  const [first] = groups;
  assert.equal(JSON.stringify(first).includes('"y"'), true);
});

test("a home directory is written as ~", () => {
  assert.equal(homePath("/Users/someone/.netrc"), "~/.netrc");
  assert.equal(homePath("/etc/hosts"), "/etc/hosts");
});

test("the dependency prompt never calls an unread scope empty", () => {
  const picked = pickScopes([["a", null], ["b", { documents: [], findings: [] }]]);
  assert.deepEqual(picked, { withData: [], empty: ["b"], unread: ["a"] });
});

test("a state is a dot and a word, and every part is escaped", () => {
  assert.match(stat("bad", "<b>"), /data-tone="bad".*&lt;b&gt;/);
  assert.doesNotMatch(disclose("k\"<", "s", "body"), /data-disc="k"</);
});

test("important dates: overdue, then unknown, then the soonest", () => {
  const entry = (name, state, expires_at) => ({ state, observation: { name, expires_at } });
  const sorted = sortEntries([
    entry("never", "ok", null),
    entry("late", "ok", "2030-01-01T00:00:00Z"),
    entry("unknown", "unknown", null),
    entry("soon", "ok", "2027-01-01T00:00:00Z"),
    entry("overdue", "overdue", "2020-01-01T00:00:00Z"),
  ]).map(e => e.observation.name);
  assert.deepEqual(sorted, ["overdue", "unknown", "soon", "late", "never"]);
});
