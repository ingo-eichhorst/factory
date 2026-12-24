import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  agentChoices,
  attemptCounts,
  attemptsByCell,
  attemptState,
  benchmarksTail,
  filterTasksForPicker,
  goingLines,
  importFormat,
  isGitRevish,
  isNamed,
  isSlug,
  leftOut,
  matrixColumns,
  placeNumbers,
  planText,
  progress,
  rateText,
  readBenchmarksTail,
  runAgents,
  runScopes,
  scatterPoints,
  splitImportErrors,
  timeTicks,
  ungated,
  visibleDatasets,
  visibleRuns,
} from "../js/bench-model.js";
import { readBenchTail } from "../js/benchmarks.js";
import { state } from "../js/core.js";

const page = readFileSync(new URL("../index.html", import.meta.url), "utf8");
const app = readFileSync(new URL("../js/app.js", import.meta.url), "utf8");

// --------------------------------------------------------------- the segments

test("the Benchmarks page has Datasets, Runs and Configurations tabs, in that order", () => {
  assert.match(page, /<div id="bench-seg"><\/div>/);
  const view = readFileSync(new URL("../js/benchmarks.js", import.meta.url), "utf8");
  assert.match(view, /id: "datasets"[^\]]*id: "runs"[^\]]*id: "configurations"/);
});

test("each segment's pane exists, and only the default segment starts visible", () => {
  assert.match(page, /id="bench-pane-datasets">/);
  assert.match(page, /id="bench-pane-runs"\s+hidden>/);
  assert.match(page, /id="bench-pane-configurations"\s+hidden>/);
});

test("the datasets and bench-runs segments each carry their own error element, hidden by default", () => {
  assert.match(page, /id="datasets-error"[^>]*hidden/);
  assert.match(page, /id="bench-runs-error"[^>]*hidden/);
});

test("tab order is unchanged: Benchmarks still follows Secrets in LEVEL_VIEWS.imp", () => {
  assert.match(app, /imp: \["benchmarks", "knowledge", "quality", "suggestions", "metrics"\]/);
});

// ------------------------------------------------------------------- routing

test("benchmarksTail/readBenchmarksTail round-trip every segment", () => {
  assert.deepEqual(readBenchmarksTail(benchmarksTail("datasets", "registration", null)), {
    segment: "datasets",
    dataset: "registration",
    run: null,
  });
  assert.deepEqual(readBenchmarksTail(benchmarksTail("runs", null, "r1")), {
    segment: "runs",
    dataset: null,
    run: "r1",
  });
  assert.deepEqual(readBenchmarksTail(benchmarksTail("configurations", null, null)), {
    segment: "configurations",
    dataset: null,
    run: null,
  });
});

test("an empty tail defaults to the Datasets segment with nothing selected", () => {
  assert.deepEqual(readBenchmarksTail([]), { segment: "datasets", dataset: null, run: null });
  assert.deepEqual(readBenchmarksTail(undefined), { segment: "datasets", dataset: null, run: null });
});

test("a dataset legally named 'task' survives the tail round trip and the MODAL split", () => {
  for (const name of ["task", "operations-task", "task-2"]) {
    const tail = benchmarksTail("datasets", name, null);
    assert.ok(!tail.includes("task"), `tail for ${JSON.stringify(name)} must not contain a bare "task" segment`);
    assert.deepEqual(readBenchmarksTail(tail), { segment: "datasets", dataset: name, run: null });
  }
});

test("readBenchTail drops a cached dataset answer whose name no longer matches the tail", () => {
  // Back/forward is hash-driven, in-tab navigation -- the one path that
  // never runs `selectDataset` (that only fires from a click, and clears
  // the cached answer itself). Without this, `renderDatasetDetail` would
  // paint the *previous* selection's payload under the new name's header
  // until the new fetch resolves.
  state.benchDatasetName = "alpha";
  state.dataset = { dataset: { name: "alpha", revision: 1, cases: [] } };
  state.datasetError = null;

  readBenchTail(benchmarksTail("datasets", "beta", null));
  assert.equal(state.benchDatasetName, "beta");
  assert.equal(state.dataset, null, "the stale dataset answer for alpha must not survive a switch to beta");

  // Re-reading the same tail (a reload, or a same-name hash write) must not
  // discard a still-valid cached answer.
  state.dataset = { dataset: { name: "beta", revision: 1, cases: [] } };
  readBenchTail(benchmarksTail("datasets", "beta", null));
  assert.notEqual(state.dataset, null, "re-reading the same dataset name must keep the cached answer");
});

test("readBenchTail drops a cached run answer whose id no longer matches the tail", () => {
  state.benchRunId = "run-1";
  state.benchRun = { run: { id: "run-1" }, results: [] };
  state.benchRunError = null;

  readBenchTail(benchmarksTail("runs", null, "run-2"));
  assert.equal(state.benchRunId, "run-2");
  assert.equal(state.benchRun, null, "the stale run answer for run-1 must not survive a switch to run-2");

  state.benchRun = { run: { id: "run-2" }, results: [] };
  readBenchTail(benchmarksTail("runs", null, "run-2"));
  assert.notEqual(state.benchRun, null, "re-reading the same run id must keep the cached answer");
});

test("a note id containing 'task' survives app.js's own task-modal split unharmed", () => {
  // The same faithful copy of `splitTail` `improvement.test.js` uses for
  // knowledge.js's `noteTail` -- proving the escape keeps the router's
  // MODAL cut from ever firing on a dataset name, not just the round trip.
  const MODAL = "task";
  function splitTail(tail) {
    const cut = tail.indexOf(MODAL);
    return cut < 0 ? [tail, []] : [tail.slice(0, cut), tail.slice(cut + 1)];
  }
  for (const name of ["task", "operations-task"]) {
    const tail = benchmarksTail("datasets", name, null);
    const [view, modal] = splitTail(tail);
    assert.deepEqual(view, tail);
    assert.deepEqual(modal, []);
  }
});

// ------------------------------------------------------------------ datasets

test("ungated is cases minus gated, never negative", () => {
  assert.equal(ungated({ cases: 5, gated: 2 }), 3);
  assert.equal(ungated({ cases: 0, gated: 0 }), 0);
  assert.equal(ungated({}), 0);
});

const TREE = [
  { name: "company", path: "." },
  { name: "finance", path: "company/finance" },
  { name: "demo", path: "projects/demo" },
];

/// Runs `check` with the rail on `scope`.
function selected(scope, check) {
  const before = { scope: state.scope, scopes: state.scopes };
  Object.assign(state, { scope, scopes: TREE });
  try {
    check();
  } finally {
    Object.assign(state, before);
  }
}

test("a dataset shows in its own scope and above it, never in a sibling", () => {
  const datasets = [{ name: "books", scope: "finance" }, { name: "smoke", scope: "demo" }, { name: "nobodys" }];
  const names = () => visibleDatasets(datasets).map((d) => d.name);
  selected("finance", () => assert.deepEqual(names(), ["books"]));
  selected("demo", () => assert.deepEqual(names(), ["smoke"]));
  selected("company", () => assert.deepEqual(names(), ["books", "smoke"]));
  selected(null, () => assert.deepEqual(names(), ["books", "smoke", "nobodys"]));
});

test("a run belongs to the scope its cases ran in, however they spell it", () => {
  const run = (id, ...scopes) => ({ id, cases: scopes.map((scope, i) => ({ id: `c${i}`, scope })) });
  const runs = [run("books", "finance", "company/finance"), run("smoke", "demo"), run("old", "demo", "finance")];
  const ids = () => visibleRuns(runs).map((r) => r.id);
  selected("finance", () => {
    assert.deepEqual(runScopes(runs[0]), ["finance"]);
    assert.deepEqual(ids(), ["books", "old"], "a run from before this rule shows in each of its scopes");
  });
  selected("demo", () => assert.deepEqual(ids(), ["smoke", "old"]));
  selected(null, () => assert.deepEqual(ids(), ["books", "smoke", "old"]));
});

test("no list or count of the page forgets the scope", () => {
  const read = (file) => readFileSync(new URL(`../js/${file}`, import.meta.url), "utf8");
  assert.match(read("datasets.js"), /const list = visibleDatasets\(state\.datasetsError/);
  assert.match(read("bench-runs.js"), /const list = visibleRuns\(state\.benchRunsError/);
  assert.match(read("benchmarks.js"), /n\(visibleDatasets\(.*"dataset"\)/);
  assert.match(read("benchmarks.js"), /n\(visibleRuns\(.*"run"\)/);
  assert.match(page, /<th>Name<\/th><th>Scope<\/th>/);
  assert.match(page, /<th>Dataset version<\/th><th>Scope<\/th>/);
});

test("importFormat reads jsonl/json/yaml/yml/csv and refuses everything else", () => {
  assert.equal(importFormat("cases.jsonl"), "jsonl");
  assert.equal(importFormat("CASES.JSON"), "json");
  assert.equal(importFormat("cases.yaml"), "yaml");
  assert.equal(importFormat("cases.yml"), "yml");
  assert.equal(importFormat("cases.csv"), "csv");
  assert.equal(importFormat("cases.txt"), null);
  assert.equal(importFormat("cases"), null);
  assert.equal(importFormat(""), null);
});

test("splitImportErrors turns the daemon's one joined message back into rows", () => {
  const message = "line 2, id: duplicate id \"a\"; line 3, scope: scope is required";
  assert.deepEqual(splitImportErrors(message), [
    'line 2, id: duplicate id "a"',
    "line 3, scope: scope is required",
  ]);
  assert.deepEqual(splitImportErrors(""), []);
  assert.deepEqual(splitImportErrors(null), []);
});

test("isSlug matches the daemon's own dataset-name and case-id pattern", () => {
  assert.ok(isSlug("registration"));
  assert.ok(isSlug("add-scope-2"));
  assert.ok(!isSlug("Bad Name"));
  assert.ok(!isSlug(""));
  assert.ok(!isSlug("-leading"));
});

test("agentChoices offers a dataset's scope its own agents, then the adapters", () => {
  const configurations = [{ agents: [{ scope: "finance", agent: "bookkeeper" }, { scope: "demo", agent: "builder" }] }];
  const scopes = [
    { name: "finance", agents: [{ name: "bookkeeper" }, { name: "auditor" }] },
    { name: "demo", agents: [{ name: "builder" }] },
  ];
  assert.deepEqual(agentChoices(configurations, scopes, "finance", ["shell", "auditor"]), {
    declared: ["auditor", "bookkeeper"],
    adapters: ["shell"],
  });
  assert.deepEqual(agentChoices(configurations, scopes, null, []).declared, ["auditor", "bookkeeper", "builder"]);
  assert.deepEqual(agentChoices(null, null), { declared: [], adapters: [] });
});

test("filterTasksForPicker narrows by scope and status, both optional", () => {
  const tasks = [
    { id: "1", scope: "demo", status: "done" },
    { id: "2", scope: "demo", status: "failed" },
    { id: "3", scope: "other", status: "done" },
  ];
  assert.deepEqual(filterTasksForPicker(tasks, "demo", null).map((t) => t.id), ["1", "2"]);
  assert.deepEqual(filterTasksForPicker(tasks, null, "done").map((t) => t.id), ["1", "3"]);
  assert.deepEqual(filterTasksForPicker(tasks, "demo", "done").map((t) => t.id), ["1"]);
  assert.deepEqual(filterTasksForPicker(tasks, null, null).map((t) => t.id), ["1", "2", "3"]);
});

test("filterTasksForPicker always excludes a task a bench run itself spawned", () => {
  // Generating a case from a benchmark attempt's own task is circular -- and
  // every attempt task already has a more direct way into a dataset (a
  // case's `origin`, from Add case or Import).
  const tasks = [
    { id: "1", scope: "demo", status: "done" },
    { id: "2", scope: "demo", status: "done", bench_origin: { bench_run_id: "r1", case_id: "c1" } },
  ];
  assert.deepEqual(filterTasksForPicker(tasks, null, null).map((t) => t.id), ["1"]);
  assert.deepEqual(filterTasksForPicker(tasks, "demo", "done").map((t) => t.id), ["1"]);
});

// ---------------------------------------------------------------- bench runs

test("progress counts settled attempts the same way the CLI's bench_run_line does", () => {
  const attempts = [{ verdict: "pass" }, { verdict: null }, { verdict: "fail" }];
  assert.deepEqual(progress(attempts), { settled: 2, total: 3 });
  assert.deepEqual(progress([]), { settled: 0, total: 0 });
  assert.deepEqual(progress(undefined), { settled: 0, total: 0 });
});

test("attemptState reads the verdict when there is one, else running, judging or pending", () => {
  assert.equal(attemptState({ verdict: "pass" }), "pass");
  assert.equal(attemptState({ verdict: "unverified" }), "unverified");
  assert.equal(attemptState({ verdict: null, task_id: "t1" }), "running");
  assert.equal(attemptState({ verdict: null, task_id: "t1" }, "running"), "running");
  assert.equal(attemptState({ verdict: null, task_id: null }), "pending");
});

test("attemptState reads judging off the task's own status, since BenchAttempt has no signal of its own for it", () => {
  // Judging happens on a background worker after the task's run has
  // settled (bench/engine.rs), so `verdict`/`run_id` arrive together, once,
  // only when the gate finishes -- the task's own terminal status is the
  // one thing that says "settled, gate not back yet" in the meantime.
  for (const status of ["done", "failed", "cancelled"]) {
    assert.equal(attemptState({ verdict: null, task_id: "t1" }, status), "judging");
  }
  for (const status of ["pending", "dispatching", "running", "blocked", undefined]) {
    assert.equal(attemptState({ verdict: null, task_id: "t1" }, status), "running");
  }
});

test("isGitRevish matches the daemon's own conservative base shape", () => {
  assert.ok(isGitRevish("3f9c2e1"));
  assert.ok(isGitRevish("origin/main"));
  assert.ok(isGitRevish("feature/x-1"));
  assert.ok(!isGitRevish("--detach"));
  assert.ok(!isGitRevish("a..b"));
  assert.ok(!isGitRevish(""));
  assert.ok(!isGitRevish(null));
});

test("matrixColumns mirrors the results order verbatim, so the table and the matrix never disagree", () => {
  const results = [
    { config_hash: "h1", label: "claude-code · opus", agents: ["careful"] },
    { config_hash: "", label: "(no configuration -- the agent never resolved)", agents: [] },
  ];
  assert.deepEqual(matrixColumns(results), [
    { config_hash: "h1", label: "claude-code · opus", head: "careful" },
    {
      config_hash: "",
      label: "(no configuration -- the agent never resolved)",
      head: "(no configuration -- the agent never resolved)",
    },
  ]);
});

test("matrixColumns tells two configurations of one agent apart by what they are", () => {
  const results = [
    { config_hash: "h1", label: "pi · large", agents: ["solver"] },
    { config_hash: "h2", label: "pi · small", agents: ["solver"] },
    { config_hash: "h3", label: "pi · other", agents: ["checker"] },
  ];
  assert.deepEqual(matrixColumns(results).map((c) => c.head), ["pi · large", "pi · small", "checker"]);
});

test("an attempt that was left out is in no count and no cell, and says why it is not", () => {
  const attempts = [
    { id: "1", case_id: "a", verdict: "error", left_out: { reason: "replaced", by: "3" } },
    { id: "2", case_id: "a", verdict: "pass", left_out: { reason: "other_base" } },
    { id: "3", case_id: "a", verdict: "pass", config: { config_hash: "h" } },
    { id: "4", case_id: "a", verdict: "pass", left_out: { reason: "something-newer" } },
  ];
  assert.deepEqual(progress(attempts), { settled: 1, total: 1 });
  assert.deepEqual(attemptsByCell(attempts), { a: { h: [attempts[2]] } });
  assert.deepEqual(leftOut(attempts).map((l) => [l.attempt.id, l.why]), [
    ["1", "replaced by a later attempt"],
    ["2", "ran from another base commit"],
    ["4", "something-newer"],
  ]);
});

test("a run answers to its own id and to every run folded into it", () => {
  const run = { id: "new", merged_from: ["old-1", "old-2"] };
  assert.ok(isNamed(run, "new") && isNamed(run, "old-2"));
  assert.ok(!isNamed(run, "other") && !isNamed(run, null) && !isNamed(null, "new"));
  assert.ok(isNamed({ id: "new" }, "new"), "a run nothing was folded into carries no list");
});

test("runAgents lists every agent once, in the order each was first added", () => {
  const run = { additions: [{ agents: ["b", "a"] }, { agents: ["a", "c"] }] };
  assert.deepEqual(runAgents(run), ["b", "a", "c"]);
  assert.deepEqual(runAgents(null), []);
});

test("goingLines has a line per agent that is going, which is what its cancel stops", () => {
  const run = {
    additions: [
      { id: "one", agents: ["done"], status: "done", started_at: "t0", concurrency: 1 },
      { id: "two", agents: ["slow", "quick"], status: "running", started_at: "t1", concurrency: 2, note: "local" },
    ],
    attempts: [
      { addition: "one", agent: "done", verdict: "pass" },
      { addition: "two", agent: "slow", verdict: "pass" },
      { addition: "two", agent: "slow", verdict: null },
      { addition: "two", agent: "quick", verdict: "fail" },
    ],
  };
  assert.deepEqual(goingLines(run), [
    { agent: "slow", started_at: "t1", concurrency: 2, note: "local", settled: 1, total: 2 },
  ]);
  assert.deepEqual(goingLines(null), []);
});

test("attemptCounts names only what there is", () => {
  assert.equal(attemptCounts({ pass: 16, fail: 2, unverified: 0, error: 1, going: 3 }), "16 pass · 2 fail · 1 error · 3 going");
  assert.equal(attemptCounts({}), "none");
});

test("rateText says not gated only of attempts that ran without a gate", () => {
  assert.equal(rateText({ resolve_rate: 11 / 12 }), "91.7%");
  assert.equal(rateText({ resolve_rate: 0 }), "0.0%");
  assert.equal(rateText({ resolve_rate: null, unverified: 2 }), "not gated");
  assert.equal(rateText({ resolve_rate: null, unverified: 0, going: 12 }), "—");
});

test("planText says before a start whether it adds to a version and what is missing", () => {
  const plan = {
    dataset: "demo",
    dataset_revision: 4,
    run_id: "r",
    new_cases: ["late", "later"],
    agents: [
      { agent: "a", missing: 2, judged: 1, going: 0, replaces: 1 },
      { agent: "b", missing: 0, judged: 3, going: 0, replaces: 0 },
    ],
  };
  assert.deepEqual(planText(plan), {
    headline: "Adds to the bench run of demo@4. 2 cases join it: late, later.",
    agents: [
      { agent: "a", text: "starts 2 attempts, 1 judged already, replaces 1 never judged", missing: 2 },
      { agent: "b", text: "nothing missing, 3 judged already", missing: 0 },
    ],
    refusal: "",
  });
  const first = planText({ ...plan, run_id: null, agents: [], refusal: "no room" });
  assert.match(first.headline, /^demo@4 has not run yet\. This creates its bench run/);
  assert.equal(first.refusal, "no room");
  assert.equal(planText(null).headline, "");
});

test("the bench page has no compose left and asks for the plan before it starts", () => {
  const js = (name) => readFileSync(new URL(`../js/${name}.js`, import.meta.url), "utf8");
  for (const name of ["bench-runs", "bench-model", "datasets"]) assert.doesNotMatch(js(name), /compose/i, name);
  assert.match(js("datasets"), /\/api\/bench\/plan/);
  // The dialog opens the run it started; it used to call this without importing it.
  assert.match(js("datasets"), /import \{[^}]*\bopenBenchRun\b[^}]*\} from "\.\/bench-runs\.js"/);
});

test("attemptsByCell groups by case id then config_hash, folding a missing config to the empty hash", () => {
  const attempts = [
    { case_id: "a", attempt: 1, config: { config_hash: "h1" } },
    { case_id: "a", attempt: 2, config: { config_hash: "h1" } },
    { case_id: "a", attempt: 1, config: { config_hash: "h2" } },
    { case_id: "b", attempt: 1, config: null },
  ];
  const cells = attemptsByCell(attempts);
  assert.equal(cells.a.h1.length, 2);
  assert.equal(cells.a.h2.length, 1);
  assert.equal(cells.b[""].length, 1);
});

test("scatterPoints only plots configurations with both a resolve rate and a mean wall-clock", () => {
  const results = [
    { config_hash: "h0", label: "z", resolve_rate: null, mean_wall_clock_seconds: 5 },
    { config_hash: "h1", label: "a", agents: ["x", "y"], resolve_rate: 0.5, mean_wall_clock_seconds: 120 },
    { config_hash: "h2", label: "b", resolve_rate: null, mean_wall_clock_seconds: 60 },
    { config_hash: "h3", label: "c", resolve_rate: 1, mean_wall_clock_seconds: null },
  ];
  const points = scatterPoints(results);
  assert.equal(points.length, 1);
  assert.deepEqual(points[0], { n: 2, x: 120, y: 0.5, agents: "x, y", label: "a", config_hash: "h1" }, "numbered as in the table");
});

test("timeTicks are round, few, and reach past the slowest configuration", () => {
  assert.deepEqual(timeTicks(94.4), [0, 30, 60, 90, 120]);
  assert.deepEqual(timeTicks(1289.8), [0, 300, 600, 900, 1200, 1500]);
  assert.deepEqual(timeTicks(0), [0, 1]);
  for (const max of [0.4, 7, 61, 3599, 40000, 900000]) {
    const ticks = timeTicks(max);
    assert.ok(ticks.at(-1) >= max && ticks.length <= 6, `${max}: ${ticks}`);
  }
});

test("every point keeps a readable number, however close the points are", () => {
  const box = { left: 46, right: 800, top: 0, bottom: 234 };
  // Ten configurations as a real run had them: six of them at 100%, two only
  // twelve units apart, and a pair on the very same spot.
  const at = [[92, 30], [104, 30], [138, 30], [172, 30], [238, 30], [244, 30], [244, 30], [712, 46], [236, 53], [404, 90]];
  const placed = placeNumbers(at.map(([px, py], i) => ({ n: i + 1, px, py })), box);
  assert.deepEqual(placed.map((p) => p.n), at.map((_, i) => i + 1));
  placed.forEach((p, i) => {
    assert.ok(p.lx - 8 >= box.left && p.lx + 8 <= box.right && p.ly - 6 >= box.top && p.ly + 6 <= box.bottom, `${p.n} is inside`);
    placed.slice(i + 1).forEach((q) =>
      assert.ok(Math.abs(p.lx - q.lx) >= 16 || Math.abs(p.ly - q.ly) >= 13, `${p.n} and ${q.n} do not overlap`));
    at.forEach(([x, y], j) => assert.ok(i === j || Math.abs(x - p.lx) >= 10 || Math.abs(y - p.ly) >= 10, `${p.n} is off point ${j + 1}`));
  });
  assert.equal(placed[0].far, false, "one with room needs no line back to it");
});

test("the chart's points, its key and the results table share one number", () => {
  const view = readFileSync(new URL("../js/bench-runs.js", import.meta.url), "utf8");
  assert.match(view, /<tr data-point="\$\{i \+ 1\}">/);
  assert.match(view, /<li data-point="\$\{p\.n\}">/);
  assert.match(view, /<g data-point="\$\{p\.n\}">/);
  assert.match(page, /id="bench-scatter-key"/);
  assert.doesNotMatch(view, /shortSpan/, "a mean time is never rounded to minutes");
});
