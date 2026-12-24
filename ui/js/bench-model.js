//! Pure helpers shared by the Benchmarks tab's three segments -- Datasets,
//! Runs and the shell that switches between them and Configurations.
//!
//! `datasets.js` and `bench-runs.js` import `modal.js` (a scrim for their
//! forms and the Run… modal) and `tasks.js` (to open an attempt's task), and
//! `modal.js` touches `document` at import time (`document.addEventListener`
//! for Escape) -- a Node test has no DOM for that. So every function a test
//! needs lives here instead, importing nothing that is not itself safe to
//! import from Node: the same boundary `workflow-model.js`/`workflow-graph.js`
//! already keep for Workflows, and the reason `benchmarks.js` -- imported
//! directly by `improvement.test.js` -- must never import `datasets.js` or
//! `bench-runs.js` itself.

import { inScope } from "./scopes.js";
import { isSettled } from "./task-model.js";

// ------------------------------------------------------------------ routing
//
// `#<scope>/imp/benchmarks/datasets/<name>`, `.../runs/<id>` and
// `.../configurations` -- the segmented control's own tail, read and written
// the same way `workflowRouteTail`/`readWorkflowRouteTail` handle a workflow
// id and an optional run. A dataset name matches `[a-z0-9][a-z0-9-]*`, which
// legally spells `task` -- app.js's `splitTail` cuts a view's tail at the
// first segment equal to its `MODAL` marker ("task"), so a dataset actually
// named `task` needs the same escape `noteTail` uses in knowledge.js.

const RESERVED = "task";

function escSeg(s) {
  return s === RESERVED ? `${RESERVED}~` : s;
}

function unescSeg(s) {
  return s === `${RESERVED}~` ? RESERVED : s;
}

/// Pure: the current segment and selection to the tail segments that name
/// it. `dataset`/`run` are ignored for the segment they do not belong to, so
/// a caller can pass both selections unconditionally.
export function benchmarksTail(segment, dataset, run) {
  if (segment === "runs") return run ? ["runs", run] : ["runs"];
  if (segment === "configurations") return ["configurations"];
  return dataset ? ["datasets", escSeg(dataset)] : ["datasets"];
}

/// The inverse: a tail to `{segment, dataset, run}`. An empty tail, or one
/// naming neither "runs" nor "configurations", is the default -- Datasets is
/// first in the segmented control and the newer of the two front doors this
/// issue adds, so a bare `#scope/imp/benchmarks` link lands there rather than
/// on the unchanged Configurations cards.
export function readBenchmarksTail(tail) {
  const [seg, id] = tail || [];
  if (seg === "runs") return { segment: "runs", dataset: null, run: id || null };
  if (seg === "configurations") return { segment: "configurations", dataset: null, run: null };
  return { segment: "datasets", dataset: id ? unescSeg(id) : null, run: null };
}

// ----------------------------------------------------------------- datasets

/// How many of a dataset's cases have no gate and so run `unverified` --
/// `DatasetSummary` carries `cases` and `gated` but not this directly.
export function ungated(summary) {
  return Math.max(0, (summary && summary.cases || 0) - (summary && summary.gated || 0));
}

/// Narrows a dataset's cases to the rail's inclusive scope selection. The
/// dataset list itself stays company-wide (the issue is explicit about
/// that); this is for the case table of one selected dataset.
export function visibleCases(cases, contains = inScope) {
  return (cases || []).filter((c) => contains(c.scope));
}

const IMPORT_EXTENSIONS = { jsonl: "jsonl", json: "json", yaml: "yaml", yml: "yml", csv: "csv" };

/// The import format `factory_core::dataset::import` expects, read off a
/// file name's extension -- `.jsonl`, `.json`, `.yaml`/`.yml`, or `.csv`.
/// `null` for anything else, which the caller refuses before ever reading
/// the file.
export function importFormat(filename) {
  const m = /\.([^.]+)$/.exec(String(filename || "").toLowerCase());
  return (m && IMPORT_EXTENSIONS[m[1]]) || null;
}

/// The daemon refuses a bad import all-or-nothing, as one `BadRequest`
/// message joining every `ImportProblem::to_string()` with `"; "`
/// (`dataset.rs`'s importers, via `datasets.rs`) -- there is no structured
/// list on the wire, only this one string, so splitting it back into rows is
/// the whole of what a UI can do to name each line or row and field. Each
/// `ImportProblem`'s own `Display` already reads `line N, field: detail` or
/// `line N: detail`, so a row here already carries what the issue asks for.
export function splitImportErrors(message) {
  return String(message || "")
    .split("; ")
    .map((s) => s.trim())
    .filter(Boolean);
}

/// `^[a-z0-9][a-z0-9-]*$` -- a dataset's `name` and a case's `id`, mirrored
/// from `factory_core::dataset::is_slug` for client-side form feedback. The
/// daemon is still the one source of truth; this only saves a round trip on
/// an obviously bad value.
export function isSlug(s) {
  return /^[a-z0-9][a-z0-9-]*$/.test(String(s || ""));
}

/// A conservative shape for a case's `base`, mirrored from
/// `factory_core::dataset::is_git_revish`: letters, digits, `.` `_` `/` `-`,
/// no leading `-` (which git would parse as a flag) and no `..` (a range,
/// where a single commit is meant). The daemon checks this again itself --
/// both when a case is written and, a second time, right before it ever
/// builds a `git` command line from it -- so this is client-side feedback
/// only, never the whole of the refusal.
export function isGitRevish(s) {
  const str = String(s || "");
  if (!str || str.includes("..")) return false;
  return /^[A-Za-z0-9][A-Za-z0-9._/-]*$/.test(str);
}

/// Every agent name the Run… modal can offer, from the configurations tab's
/// own inventory and the roster -- the issue asks for both. `bench.run` only
/// ever keeps the trailing agent name (it is resolved fresh in each case's
/// own scope), so this collects names, not scope-qualified paths.
export function agentChoices(configurations, scopes) {
  const names = new Set();
  for (const c of configurations || []) {
    for (const a of c.agents || []) names.add(a.agent);
  }
  for (const s of scopes || []) {
    for (const a of s.agents || []) names.add(a.name);
  }
  return [...names].sort();
}

/// The "From tasks" picker's own filter: recorded tasks narrowed by scope and
/// status, both optional, and always excluding a task a bench run itself
/// spawned (`bench_origin` set) -- generating a case from a benchmark
/// attempt's own task is circular, and every such task already has a more
/// direct route into a dataset (a case's `origin`, from Add case or Import).
/// Pure so the picker's matching logic can be tested without a fetch or a
/// DOM.
export function filterTasksForPicker(tasks, scope, status) {
  return (tasks || []).filter(
    (t) => !t.bench_origin && (!scope || t.scope === scope) && (!status || t.status === status),
  );
}

// --------------------------------------------------------------- bench runs

/// Whether `id` names this run: its own, or that of an older run folded into
/// it. Reports and links still quote those, and the daemon answers them with
/// the run they are in now.
export function isNamed(run, id) {
  return !!run && !!id && (run.id === id || (run.merged_from || []).includes(id));
}

/// Every agent ever added to a run, in the order each was first.
export function runAgents(run) {
  return [...new Set(((run && run.additions) || []).flatMap((a) => a.agents || []))];
}

/// The attempts that are in the results. The others -- replaced by a later
/// one, left out on purpose, or run from another commit -- stay readable
/// (`leftOut`).
export function counted(attempts) {
  return (attempts || []).filter((a) => !a.left_out);
}

const LEFT_OUT = {
  replaced: "replaced by a later attempt",
  excluded: "left out on purpose",
  other_base: "ran from another base commit",
  other_case: "ran another text of the case",
};

/// The attempts that are not in the results, each with why.
export function leftOut(attempts) {
  return (attempts || [])
    .filter((a) => a.left_out)
    .map((a) => ({ attempt: a, why: LEFT_OUT[a.left_out.reason] || a.left_out.reason }));
}

/// `settled/total` of the attempts that count, the same definition the CLI's
/// `bench_run_line` uses (`main.rs`), so the list and the daemon's own text
/// never disagree about what "settled" means.
export function progress(attempts) {
  const list = counted(attempts);
  return { settled: list.filter((a) => a.verdict != null).length, total: list.length };
}

/// pass/fail/unverified/skipped/cancelled/error come straight off the
/// verdict. Short of a verdict, an attempt with no task yet is `pending`;
/// one with a task is `running` or `judging` depending on whether that
/// task's own run has already settled.
///
/// Judging is asynchronous: `bench/engine.rs` queues a settled attempt for a
/// single background worker to run its gate (up to ten minutes), so
/// `BenchAttempt` itself carries nothing that distinguishes "still running"
/// from "settled, gate not back yet" -- `run_id`, `started_at` and the
/// verdict are all written together, once, when the worker finishes. The
/// one place that distinction is visible at all is the attempt's own task,
/// which the WebSocket snapshot already keeps current in `state.tasks`: a
/// settled task (`task-model.js`'s `isSettled`: closed, or blocked by a
/// failure since #122) with no verdict yet is judging: its run is over and
/// Factory is waiting on the gate, not the agent. `task` is the caller's
/// lookup (`state.tasks.get(attempt.task_id)`), passed in rather than read
/// here so this stays a pure function of its arguments; a bare status
/// string is read as the status of a task with no failure record.
export function attemptState(attempt, task) {
  if (attempt && attempt.verdict) return attempt.verdict;
  if (!attempt || !attempt.task_id) return "pending";
  const t = typeof task === "string" ? { status: task } : task;
  return isSettled(t) ? "judging" : "running";
}

/// What is going right now, a line per addition and agent: who, since when,
/// how far, and at what concurrency. Cancelling is per agent, so a line is
/// exactly what its button stops.
export function goingLines(run) {
  const attempts = (run && run.attempts) || [];
  return ((run && run.additions) || [])
    .filter((a) => a.status === "running")
    .flatMap((addition) => (addition.agents || []).map((agent) => {
      const own = attempts.filter((a) => a.addition === addition.id && a.agent === agent);
      return {
        agent,
        started_at: addition.started_at,
        concurrency: addition.concurrency,
        note: addition.note || "",
        settled: own.filter((a) => a.verdict != null).length,
        total: own.length,
      };
    }))
    .filter((line) => line.settled < line.total);
}

/// A configuration's pass rate, or why it has none: its attempts had no gate
/// to pass, or none of them was judged yet.
export function rateText(result) {
  if (result.resolve_rate != null) return `${(result.resolve_rate * 100).toFixed(1)}%`;
  return result.unverified ? "not gated" : "—";
}

/// `16 pass · 2 fail · 1 error`: what became of a configuration's attempts,
/// naming only what there is.
export function attemptCounts(result) {
  const parts = ["pass", "fail", "unverified", "error", "skipped", "cancelled"]
    .filter((k) => result[k]).map((k) => `${result[k]} ${k}`);
  if (result.going) parts.push(`${result.going} going`);
  return parts.join(" · ") || "none";
}

/// One column per result row, in the order the daemon already sorted them
/// (`bench::BenchRun::results`, best first) -- the results table and the
/// attempts matrix share this array so the two can never disagree about
/// which configurations exist or in what order. A column is headed by its
/// agents, which is what a person calls it, unless two would read the same.
export function matrixColumns(results) {
  const names = (results || []).map((r) => (r.agents || []).join(", "));
  return (results || []).map((r, i) => ({
    config_hash: r.config_hash,
    label: r.label,
    head: names[i] && names.indexOf(names[i]) === names.lastIndexOf(names[i]) ? names[i] : r.label,
  }));
}

/// The counted attempts grouped by case id, then by `config_hash` -- an
/// attempt whose agent never resolved a configuration lands under the
/// empty-string hash, the same row the results table gives it. Plain nested
/// objects rather than a `Map`, so a test can assert on it with `deepEqual`.
export function attemptsByCell(attempts) {
  const byCase = {};
  for (const a of counted(attempts)) {
    const hash = (a.config && a.config.config_hash) || "";
    if (!byCase[a.case_id]) byCase[a.case_id] = {};
    if (!byCase[a.case_id][hash]) byCase[a.case_id][hash] = [];
    byCase[a.case_id][hash].push(a);
  }
  return byCase;
}

/// Resolve rate against mean wall-clock, one point per configuration that
/// has both -- a configuration with nothing gated (`resolve_rate: null`) or
/// no attempt that ever reported a wall-clock time draws no point rather
/// than a fabricated zero.
export function scatterPoints(results) {
  return (results || [])
    .filter((r) => r.resolve_rate != null && r.mean_wall_clock_seconds != null)
    .map((r) => ({
      x: r.mean_wall_clock_seconds,
      y: r.resolve_rate,
      label: r.label,
      config_hash: r.config_hash,
    }));
}

// ------------------------------------------------------------ before a start

const count = (n, one) => `${n} ${one}${n === 1 ? "" : "s"}`;

/// What `POST /api/bench/plan` answered, in the words the Run… dialog says
/// before anything starts: whether this adds to the version's run or creates
/// it, and what each agent is missing.
export function planText(plan) {
  if (!plan) return { headline: "", agents: [], refusal: "" };
  const version = `${plan.dataset}@${plan.dataset_revision}`;
  const headline = plan.run_id
    ? `Adds to the bench run of ${version}.`
    : `${version} has not run yet. This creates its bench run and freezes its cases.`;
  const agents = (plan.agents || []).map((a) => {
    const parts = [];
    if (a.missing) parts.push(`starts ${count(a.missing, "attempt")}`);
    if (a.judged) parts.push(`${a.judged} judged already`);
    if (a.going) parts.push(`${a.going} still going`);
    if (a.replaces) parts.push(`replaces ${a.replaces} never judged`);
    if (!a.missing) parts.unshift("nothing missing");
    if (a.unresolved) parts.push(`some will be skipped: ${a.unresolved}`);
    return { agent: a.agent, text: parts.join(", "), missing: a.missing };
  });
  const fresh = plan.run_id && (plan.new_cases || []).length
    ? ` ${count(plan.new_cases.length, "case")} joins it: ${plan.new_cases.join(", ")}.`.replace(/cases joins/, "cases join")
    : "";
  return { headline: headline + fresh, agents, refusal: plan.refusal || "" };
}
