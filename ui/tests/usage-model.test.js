import test from "node:test";
import assert from "node:assert/strict";

import { readFileSync } from "node:fs";
import { estimateComparisonView, fmtDuration, fmtUsd, fmtTokens, totalTokens, runUsageView, taskUsageLine, costFigure, spendWho, taskUsageMoved, newestRead } from "../js/usage-model.js";

const app = readFileSync(new URL("../js/app.js", import.meta.url), "utf8");
const tasks = readFileSync(new URL("../js/tasks.js", import.meta.url), "utf8");

test("an unknown count is a question mark and a tiny cost is not free", () => {
  assert.equal(fmtTokens(null), "?");
  assert.equal(fmtTokens(61_000), "61.0k");
  assert.equal(fmtTokens(1_250_000), "1.3M");
  assert.equal(fmtUsd(0.001), "<$0.01");
  assert.equal(fmtUsd(2.7), "$2.70");
  assert.equal(fmtUsd(null), "?");
  assert.equal(totalTokens({ input: 1, output: 2, cache_read: 3, cache_write: null }), null);
  assert.equal(totalTokens({ input: 1, output: 2, cache_read: 3, cache_write: 4 }), 10);
});

test("a run with no usage, unknown usage and measured usage each read honestly", () => {
  assert.equal(runUsageView(null).tone, "none");
  const unknown = runUsageView({ state: "unknown", reason: "the herdr runtime has no source for usage" });
  assert.equal(unknown.tone, "unknown");
  assert.match(unknown.headline, /no source for usage/);

  const known = runUsageView({
    state: "known", partial: true,
    tokens: { input: 61000, output: 900, cache_read: null, cache_write: 0 },
    cost_usd: 2.7, pricing_sources: ["litellm@x"], models: ["gpt-5"], sessions: 1,
    as_of: "2026-09-25T12:00:00Z", as_of_point: "turn_ended", notes: ["tokens.cache_read is unknown for session s1"],
  });
  assert.equal(known.tone, "known");
  assert.equal(known.headline, "at least ? tokens · $2.70", "one unknown type makes the total unknown");
  assert.ok(known.lines[0].includes("? cache read"));
  assert.ok(known.lines.includes("as of turn ended"));
  assert.deepEqual(known.notes, ["tokens.cache_read is unknown for session s1"]);
});

test("a script's run says it used no model rather than listing zero tokens", () => {
  const view = runUsageView({
    state: "known", no_model: true, cost_usd: 0, sessions: 0,
    tokens: { input: 0, output: 0, cache_read: 0, cache_write: 0 },
    plan_share_unknown: "run has no provider-account binding", as_of_point: "run_end",
  });
  assert.deepEqual(view, { tone: "known", headline: "$0.00 · no model used", lines: [], notes: [] });
});

test("a task's line says which runs are not in its sum", () => {
  assert.equal(taskUsageLine(null), null);
  assert.equal(taskUsageLine({ runs: 0 }), null);
  const line = taskUsageLine({
    runs: 3, runs_unknown: 1, runs_cost_unknown: 0, runs_partial: 1,
    tokens: { input: 1000, output: 500, cache_read: 0, cache_write: 0 }, cost_usd: 0.42,
  });
  assert.equal(line, "All 3 runs: 1.5k tokens · $0.42 (not in the sum: 1 unmeasured, 1 partial)");
  assert.equal(taskUsageLine({ runs: 2, runs_unknown: 2, tokens: {}, cost_usd: 0 }), "All 2 runs: usage unknown");
  assert.equal(
    taskUsageLine({ runs: 1, runs_unknown: 0, runs_cost_unknown: 1, tokens: { input: 10 }, cost_usd: 0 }),
    "All 1 run: 10 tokens · ? (not in the sum: 1 without a cost)",
    "tokens but no measured cost is ?, not free"
  );
});

test("estimate comparisons keep ratio, range verdict, and unknown actual honest", () => {
  assert.equal(fmtDuration(5400), "1.5h");
  const outside = estimateComparisonView({ low: 60, expected: 120, high: 180, actual: 240, actual_over_expected: 2, within_range: false });
  assert.equal(outside.tone, "outside");
  assert.match(outside.label, /2\.00× expected/);
  assert.equal(outside.percent, 100);
  const unknown = estimateComparisonView({ low: 1, expected: 2, high: 3, actual: null, actual_over_expected: null, within_range: null }, "cost");
  assert.equal(unknown.tone, "unknown");
  assert.match(unknown.label, /actual unknown/);
});

test("run usage says when plan share was apportioned or unavailable", () => {
  const base = {
    state: "known", tokens: { input: 1, output: 1, cache_read: 0, cache_write: 0 }, cost_usd: 0.1,
    elapsed_seconds: 80, active_seconds: 40, sessions: 1, notes: [],
    plan_share: [{ provider_account: "claude-max", window_minutes: 300, used_percent: 1.25, attribution: "apportioned" }],
  };
  assert.match(runUsageView(base).lines.join(" "), /1\.25% of claude-max 5-hour · apportioned/);
  assert.match(runUsageView({ ...base, plan_share: [], plan_share_unknown: "no baseline" }).lines.join(" "), /unknown — no baseline/);
});

test("a run turning terminal with its usage unchanged re-reads the task's usage", () => {
  // The run-end reading is published while the run is still running; the
  // terminal update that follows carries the same usage. Its comparison
  // only becomes final at the second event, so that one must re-read too.
  const usage = { state: "known", cost_usd: 0.3, as_of_point: "run_end" };
  const reading = { id: "r1", status: "running", usage };
  const terminal = { ...reading, status: "done", ended_at: "2026-09-26T12:00:00Z" };
  assert.equal(taskUsageMoved(reading, terminal), true);
  assert.equal(taskUsageMoved(terminal, { ...terminal }), false, "an identical echo does not");
});

test("a newly journaled re-estimate re-reads the task's usage", () => {
  const run = { id: "r1", status: "running", usage: { state: "known" } };
  const reEstimated = { ...run, re_estimate: { sample_count: 2, time: { low: 1, expected: 2, high: 3 } } };
  assert.equal(taskUsageMoved(run, reEstimated), true);
  assert.equal(taskUsageMoved(run, { ...run, original_estimate: { time: { low: 1, expected: 1, high: 1 } } }), true);
  assert.equal(taskUsageMoved(null, run), true, "a new run is in the task's answer");
  assert.equal(taskUsageMoved(run, { ...run, session: { handle: "w1:p2" } }), false, "anything else does not");
});

test("only the newest task-usage read may land", () => {
  const reads = newestRead();
  const first = reads.next();
  const second = reads.next();
  assert.equal(first(), false, "the earlier read resolving last is dropped");
  assert.equal(second(), true);
  assert.match(app, /taskUsageMoved\(i >= 0 \? state\.runs\[i\] : null, ev\.run\)/);
  assert.match(tasks, /state\.open === open && current\(\)/);
});

test("costFigure: a row whose runs are all usage-unknown reads 'unknown', with no bar to draw -- never a measured-looking $0.00", () => {
  const allUnknown = { key: "demo", runs: 4, runs_unknown: 4, runs_partial: 0, runs_cost_unknown: 0, cost_usd: 0.0, tokens: {} };
  assert.deepEqual(costFigure(allUnknown), { text: "unknown", hasCost: false });
});

test("costFigure: no runs at all reads a bare dash, also with no bar", () => {
  assert.deepEqual(costFigure({ runs: 0 }), { text: "—", hasCost: false });
  assert.deepEqual(costFigure(null), { text: "—", hasCost: false });
});

test("costFigure: every run costed, none missing, reads the plain figure with no lower-bound prefix and a real bar", () => {
  const full = { key: "demo", runs: 3, runs_unknown: 0, runs_partial: 0, runs_cost_unknown: 0, cost_usd: 9.5, tokens: {} };
  assert.deepEqual(costFigure(full), { text: "$9.50", hasCost: true });
});

test("costFigure: some runs unmeasured, uncosted or partial reads a lower bound, prefixed ≥, still with a bar (it is a real, if partial, figure)", () => {
  const partiallyUnmeasured = { key: "demo", runs: 4, runs_unknown: 1, runs_partial: 0, runs_cost_unknown: 0, cost_usd: 6.0, tokens: {} };
  assert.deepEqual(costFigure(partiallyUnmeasured), { text: "≥ $6.00", hasCost: true });

  const someUncosted = { key: "demo", runs: 4, runs_unknown: 0, runs_partial: 0, runs_cost_unknown: 2, cost_usd: 3.25, tokens: {} };
  assert.deepEqual(costFigure(someUncosted), { text: "≥ $3.25", hasCost: true });

  const somePartial = { key: "demo", runs: 2, runs_unknown: 0, runs_partial: 1, runs_cost_unknown: 0, cost_usd: 1.1, tokens: {} };
  assert.deepEqual(costFigure(somePartial), { text: "≥ $1.10", hasCost: true });
});

test("costFigure: nothing costed but not every run is usage-unknown (all excluded some other way) reads ?, with no bar", () => {
  const nothingCosted = { key: "demo", runs: 2, runs_unknown: 0, runs_partial: 0, runs_cost_unknown: 2, cost_usd: 0, tokens: { input: 10 } };
  assert.deepEqual(costFigure(nothingCosted), { text: "?", hasCost: false });
});

test("standing agents are in the figure and in the count, and a gap of theirs bounds it like a run's (#467)", () => {
  const none = { runs: 0, runs_unknown: 0, runs_partial: 0, runs_cost_unknown: 0, tokens: {}, cost_usd: 0 };
  const standing = (over) => ({ ...none, tokens: { input: 1200 }, cost_usd: 2, standing: { agents: 1, unknown: 0, partial: 0, cost_usd: 2, ...over } });
  assert.deepEqual(costFigure(standing()), { text: "$2.00", hasCost: true });
  assert.deepEqual(costFigure(standing({ partial: 1 })), { text: "≥ $2.00", hasCost: true });
  assert.deepEqual(costFigure({ ...none, standing: { agents: 2, unknown: 2 } }), { text: "unknown", hasCost: false });
  assert.deepEqual(costFigure({ ...standing(), runs: 1, runs_unknown: 1 }), { text: "≥ $2.00", hasCost: true });

  assert.equal(taskUsageLine(standing()), "All 1 standing agent: 1.2k tokens · $2.00");
  assert.equal(
    taskUsageLine({ ...standing({ agents: 2, unknown: 1, partial: 1 }), runs: 3 }),
    "All 3 runs and 2 standing agents: 1.2k tokens · $2.00 (not in the sum: 1 standing unmeasured, 1 standing partial)"
  );
  assert.equal(taskUsageLine({ ...none, standing: { agents: 1, unknown: 1 } }), "All 1 standing agent: usage unknown");
  assert.equal(taskUsageLine(none), null);
});

test("a standing agent's own tasks are named beside the runs, and one without a reading leaves no gap (#476)", () => {
  const row = (direct, over = {}) => ({ runs: 0, cost_usd: 2, tokens: { input: 1200 }, direct: { tasks: 1, unknown: 0, partial: 0, cost_usd: 2, ...direct }, ...over });
  assert.equal(spendWho(row()), "1 direct task");
  assert.equal(spendWho(row({ tasks: 2 }, { runs: 3, standing: { agents: 1 } })), "3 runs and 2 direct tasks and 1 standing agent");
  assert.deepEqual(costFigure(row()), { text: "$2.00", hasCost: true });
  assert.deepEqual(costFigure(row({ partial: 1 })), { text: "≥ $2.00", hasCost: true });
  // Its tokens were read and have no price: that cost is in no sum.
  const priceless = row({ cost_unknown: 1, cost_usd: 0 }, { cost_usd: 0 });
  assert.deepEqual(costFigure(priceless), { text: "?", hasCost: false });
  assert.deepEqual(costFigure(row({ tasks: 2, cost_unknown: 1 })), { text: "≥ $2.00", hasCost: true });
  assert.match(taskUsageLine(priceless), /\? \(not in the sum: 1 direct without a price\)/);
  // What it used is the agent's then, which is in the sum.
  const beside = row({ unknown: 1, cost_usd: 0 }, { standing: { agents: 1, unknown: 0, partial: 0, cost_usd: 2 } });
  assert.deepEqual(costFigure(beside), { text: "$2.00", hasCost: true });
  assert.equal(taskUsageLine(row({ unknown: 1, cost_usd: 0 }, { cost_usd: 0, tokens: {} })), "All 1 direct task: usage unknown");
});
