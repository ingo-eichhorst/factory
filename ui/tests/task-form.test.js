import test from "node:test";
import assert from "node:assert/strict";

// The new/edit dialog was regrouped (#403): what it sends for the same input
// must not move. The expected bodies below were written against the old form.
// `modal.js` and `ui.js` touch the document as they load, hence the stub.
const bare = { addEventListener() {}, getElementById: () => null, querySelectorAll: () => [], querySelector: () => null };
globalThis.document = bare;
const { create } = await import("../js/task-form.js");

/// The form's controls by id. `when` is the checked "When" radio.
function form(values, when) {
  const elements = {};
  const ids = ["c-title", "c-instructions", "c-scope", "c-agent", "c-worktree", "c-knowledge", "c-schedule", "c-timezone",
    "c-estimate-low", "c-estimate", "c-estimate-high", "c-estimate-cost-low", "c-estimate-cost", "c-estimate-cost-high",
    "c-ack", "c-timeout", "c-labels", "c-err"];
  for (const id of ids) elements[id] = { value: "", checked: false, textContent: "" };
  for (const [id, v] of Object.entries(values)) Object.assign(elements[id], typeof v === "boolean" ? { checked: v } : { value: v });
  globalThis.document = {
    ...bare,
    getElementById: (id) => elements[id] || null,
    querySelector: (q) => (q.includes("c-when") ? { value: when } : null),
  };
  return elements;
}

async function sent() {
  const calls = [];
  globalThis.fetch = async (path, opts) => {
    calls.push({ path, method: opts?.method, body: opts?.body });
    // Refused, so nothing past the request runs.
    return { json: async () => ({ status: "error", message: "stop" }) };
  };
  await create(false);
  return calls;
}

test("a manual task sends the same body", async () => {
  form({ "c-title": "  Fix it  ", "c-instructions": "line\n", "c-scope": "shop", "c-agent": "shop-shell", "c-worktree": true,
    "c-estimate": "40m" }, "manual");
  const [call] = await sent();
  assert.equal(call.path, "/api/tasks");
  assert.equal(call.method, "POST");
  assert.equal(call.body, JSON.stringify({
    title: "Fix it", instructions: "line\n", scope: "shop", agent: "shop-shell", schedule: null,
    estimate_seconds: 2400, estimate: null, ack_timeout_seconds: null, timeout_seconds: null, labels: {},
    knowledge_hints: false, worktree: true,
  }));
});

test("every field filled sends the same body", async () => {
  form({
    "c-title": "Weekly", "c-instructions": "go", "c-schedule": "0 9 * * 1", "c-timezone": "Europe/Berlin",
    "c-estimate-low": "10", "c-estimate": "20", "c-estimate-high": "30",
    "c-estimate-cost-low": "0.1", "c-estimate-cost": "0.2", "c-estimate-cost-high": "0.5",
    "c-ack": "60", "c-timeout": "600", "c-labels": "area=infra\n team = a=b \n", "c-knowledge": true,
  }, "schedule");
  const [call] = await sent();
  assert.equal(call.body, JSON.stringify({
    title: "Weekly", instructions: "go", scope: null, agent: null,
    schedule: { cron: { expr: "0 9 * * 1", timezone: "Europe/Berlin" } },
    estimate_seconds: 20,
    estimate: { time: { low: 10, expected: 20, high: 30 }, cost: { low: 0.1, expected: 0.2, high: 0.5 } },
    ack_timeout_seconds: 60, timeout_seconds: 600, labels: { area: "infra", team: "a=b" },
    knowledge_hints: true, worktree: false,
  }));
});

test("without an estimate nothing is sent, and the form says what is missing (#476)", async () => {
  const elements = form({ "c-title": "Fix it" }, "manual");
  assert.deepEqual(await sent(), []);
  assert.match(elements["c-err"].textContent, /how long this will take/);
});
