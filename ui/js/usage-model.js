//! What a run used, and what a task's runs used together (#117) -- pure
//! shaping for the task modal's usage block, and (`costFigure`, #162) the
//! dashboard's `cost` tile, one bar row per `/api/costs` group. A count the
//! runtime could not observe is `?`, and a run it could not measure says
//! why; nothing here ever turns an unknown into a zero.

/// Dollars to the cent; a non-zero amount under a cent says so rather than
/// reading as free.
export function fmtUsd(v) {
  if (v === null || v === undefined || !Number.isFinite(v)) return "?";
  if (v > 0 && v < 0.005) return "<$0.01";
  return `$${v.toFixed(2)}`;
}

export function fmtTokens(n) {
  if (n === null || n === undefined || !Number.isFinite(n)) return "?";
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}k`;
  return String(n);
}

/// What of a run the open task's usage answer is derived from (#117): its
/// usage, and the status, end, original estimate and re-estimate that
/// decide whether a comparison is final and what it is compared with.
export function usageProjectionKey(run) {
  if (!run) return "null";
  return JSON.stringify([
    run.usage ?? null,
    run.status ?? null,
    run.ended_at ?? null,
    run.original_estimate ?? null,
    run.re_estimate ?? null,
  ]);
}

/// Whether a run event changed anything the open task's usage answer is
/// read from -- a run turning terminal with its usage unchanged included,
/// since that is what makes its comparison final.
export function taskUsageMoved(before, after) {
  return usageProjectionKey(before) !== usageProjectionKey(after);
}

/// Numbered reads where only the newest call's answer may be kept: two
/// run events close together start two reads, and the earlier one landing
/// last would otherwise put the older answer back. `next()` hands out a
/// check that stays true only while no later read has been started.
export function newestRead() {
  let latest = 0;
  return {
    next() {
      const mine = ++latest;
      return () => mine === latest;
    },
  };
}

export function fmtDuration(seconds) {
  if (seconds === null || seconds === undefined || !Number.isFinite(seconds)) return "?";
  if (seconds < 60) return `${Math.round(seconds)}s`;
  if (seconds < 3600) return `${Math.round(seconds / 60)}m`;
  return `${Math.round(seconds / 360) / 10}h`;
}

export function estimateComparisonView(comparison, unit = "time") {
  if (!comparison) return null;
  const value = unit === "cost" ? fmtUsd : fmtDuration;
  const actual = comparison.actual === null || comparison.actual === undefined ? "actual unknown" : value(comparison.actual);
  const ratio = comparison.actual_over_expected === null || comparison.actual_over_expected === undefined
    ? "ratio unknown"
    : `${comparison.actual_over_expected.toFixed(2)}× expected`;
  return {
    tone: comparison.within_range === null || comparison.within_range === undefined
      ? "unknown"
      : (comparison.within_range ? "within" : "outside"),
    label: `${value(comparison.low)}–${value(comparison.high)} · expected ${value(comparison.expected)} · actual ${actual} · ${ratio}`,
    percent: comparison.actual === null || comparison.actual === undefined || comparison.high <= 0
      ? null
      : Math.min(100, Math.max(0, comparison.actual / comparison.high * 100)),
  };
}

/// Every token type summed, or `null` if any one is unknown -- the same
/// rule as `TokenCounts::total` on the server.
export function totalTokens(tokens) {
  const t = tokens || {};
  const parts = [t.input, t.output, t.cache_read, t.cache_write];
  if (parts.some((p) => p === null || p === undefined)) return null;
  return parts.reduce((a, b) => a + b, 0);
}

/// A run's `usage` as lines for the modal: `{ tone, headline, lines, notes }`.
/// `tone` is `none` (no usage on record -- a run from before #117, or one
/// still coming up), `unknown` or `known`.
export function runUsageView(usage) {
  if (!usage) {
    return { tone: "none", headline: "no usage recorded for this run", lines: [], notes: [] };
  }
  if (usage.state !== "known") {
    return {
      tone: "unknown",
      headline: `unknown — ${usage.reason || "no reason recorded"}`,
      lines: [],
      notes: [],
    };
  }
  // A script: the agent starts no model and none was seen running.
  if (usage.no_model) return { tone: "known", headline: "$0.00 · no model used", lines: [], notes: [] };
  const t = usage.tokens || {};
  const atLeast = usage.partial ? "at least " : "";
  const cost = usage.cost_usd === null || usage.cost_usd === undefined ? "cost unknown" : fmtUsd(usage.cost_usd);
  const lines = [
    `${fmtTokens(t.input)} in · ${fmtTokens(t.output)} out · ${fmtTokens(t.cache_read)} cache read · ${fmtTokens(t.cache_write)} cache write`,
  ];
  if (usage.pricing_sources && usage.pricing_sources.length) lines.push(`priced by ${usage.pricing_sources.join(", ")}`);
  if (usage.elapsed_seconds !== null && usage.elapsed_seconds !== undefined) {
    lines.push(`${fmtDuration(usage.elapsed_seconds)} runtime elapsed · ${fmtDuration(usage.active_seconds)} active`);
  }
  for (const share of usage.plan_share || []) {
    const window = share.window_minutes === 300 ? "5-hour" : (share.window_minutes === 10080 ? "weekly" : `${share.window_minutes}-minute`);
    lines.push(`${share.used_percent.toFixed(2)}% of ${share.provider_account} ${window} · ${share.attribution}`);
  }
  if (usage.plan_share_unknown) lines.push(`plan share unknown — ${usage.plan_share_unknown}`);
  if (usage.models && usage.models.length) {
    lines.push(`${usage.models.join(", ")} · ${usage.sessions} harness session${usage.sessions === 1 ? "" : "s"}`);
  }
  if (usage.as_of) lines.push(`as of ${usage.as_of_point ? usage.as_of_point.replace("_", " ") : "the last reading"}`);
  return {
    tone: "known",
    headline: `${atLeast}${fmtTokens(totalTokens(t))} tokens · ${cost}`,
    lines,
    notes: usage.notes || [],
  };
}

/// Who is in a row's sums: its runs, and beside them the standing agents (#467)
/// and the tasks those opened for their own work (#476), whose own counters sit
/// in `standing` and `direct`. What such a task used without a reading of its
/// own (`unread`) is among the agents', so no sum is short by it.
export function spendCounts(row) {
  const standing = row?.standing || {};
  const direct = row?.direct || {};
  const runs = row?.runs || 0;
  const agents = standing.agents || 0;
  const tasks = direct.tasks || 0;
  const all = runs + agents + tasks;
  const unknown = (row?.runs_unknown || 0) + (standing.unknown || 0);
  const unread = direct.unknown || 0;
  const costUnknown = (row?.runs_cost_unknown || 0) + (direct.cost_unknown || 0);
  const partial = (row?.runs_partial || 0) + (standing.partial || 0) + (direct.partial || 0);
  return { runs, agents, tasks, all, unknown, unread, costUnknown, partial, costed: all - unknown - unread - costUnknown };
}

/// `3 runs`, `2 standing agents`, `4 direct tasks`, or what of it there is.
export function spendWho(row) {
  const { runs, agents, tasks, all } = spendCounts(row);
  const many = (n, what) => `${n} ${what}${n === 1 ? "" : "s"}`;
  const who = [runs || !all ? many(runs, "run") : null, tasks ? many(tasks, "direct task") : null, agents ? many(agents, "standing agent") : null];
  return who.filter(Boolean).join(" and ");
}

/// What the standing agents' part of a sum is missing, as notes.
export function standingNotes(row) {
  const standing = row?.standing || {};
  const direct = row?.direct || {};
  const notes = [];
  if (direct.unknown) notes.push(`${direct.unknown} direct not measured on their own`);
  if (direct.cost_unknown) notes.push(`${direct.cost_unknown} direct without a price`);
  if (direct.partial) notes.push(`${direct.partial} direct partial`);
  if (standing.unknown) notes.push(`${standing.unknown} standing unmeasured`);
  if (standing.partial) notes.push(`${standing.partial} standing partial`);
  return notes;
}

/// One line for a task's sum over its runs (`GET /api/tasks/{id}/usage`'s
/// `total`), or a cost report's, saying how much is not fully in it. `null`
/// with nobody in it.
export function taskUsageLine(total) {
  const counts = spendCounts(total);
  if (!counts.all) return null;
  const runs = spendWho(total);
  const missing = [];
  if (total.runs_unknown) missing.push(`${total.runs_unknown} unmeasured`);
  if (total.runs_cost_unknown) missing.push(`${total.runs_cost_unknown} without a cost`);
  if (total.runs_partial) missing.push(`${total.runs_partial} partial`);
  missing.push(...standingNotes(total));
  const tokens = total.tokens || {};
  const sum = (tokens.input || 0) + (tokens.output || 0) + (tokens.cache_read || 0) + (tokens.cache_write || 0);
  if (counts.unknown + counts.unread === counts.all && !sum) return `All ${runs}: usage unknown`;
  // A sum over nothing costed is not $0.00.
  return `All ${runs}: ${fmtTokens(sum)} tokens · ${counts.costed ? fmtUsd(total.cost_usd) : "?"}${missing.length ? ` (not in the sum: ${missing.join(", ")})` : ""}`;
}

/// A row's (or a report's own `total`'s) cost figure alone -- the same
/// distinction `taskUsageLine`'s sentence draws, honest about how much of
/// it is actually measured, but just the number: for a compact display
/// (the dashboard's `cost` tile, one bar row per `/api/costs` group) where
/// the missing-runs breakdown `taskUsageLine` lists would not fit.
/// `hasCost` is `false` whenever `text` is not a real measured figure --
/// `cost_usd` in that case is `0` only because nothing costed contributed
/// to the sum, never because the group truly cost nothing, and a caller
/// must not draw a bar proportional to it (`dashboard.js`'s `costTile`).
/// A row where every run's usage is unknown reads `"unknown"`, never a
/// manufactured `$0.00`; one where some runs are unmeasured, uncosted, or
/// still partial reads the same figure `taskUsageLine` would sum, prefixed
/// `≥` -- a lower bound, not the whole story.
export function costFigure(row) {
  const { all, unknown, unread, costUnknown, partial, costed } = spendCounts(row);
  if (!all) return { text: "—", hasCost: false };
  if (unknown + unread === all) return { text: "unknown", hasCost: false };
  if (costed === 0) return { text: "?", hasCost: false };
  const bounded = unknown > 0 || costUnknown > 0 || partial > 0;
  return { text: `${bounded ? "≥ " : ""}${fmtUsd(row.cost_usd)}`, hasCost: true };
}
