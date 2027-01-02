//! L6 Budget shaping only. Verdicts belong to the daemon; no price guesses.
import { formatTime } from "./ui-model.js";
import { spendCounts, standingNotes } from "./usage-model.js";

export const GROUPS = [
  ["scope", "Scope"], ["agent", "Agent"], ["issue", "Issue"],
  ["workflow", "Workflow"], ["provider", "Provider account"],
];

export function budgetUrl(scope, group = "scope") {
  const q = new URLSearchParams({ group_by: group });
  if (scope) q.set("scope", scope);
  return `/api/budget?${q}`;
}

export function usd(value) {
  return typeof value === "number" && Number.isFinite(value)
    ? `${value < 0 ? "-" : ""}$${Math.abs(value).toFixed(2)}` : "unknown";
}

export function uncertainty(row, unattributed = 0) {
  const notes = [];
  if (row.runs_unknown) notes.push(`${row.runs_unknown} unmeasured`);
  if (row.runs_partial) notes.push(`${row.runs_partial} partial`);
  if (row.runs_cost_unknown) notes.push(`${row.runs_cost_unknown} without USD cost`);
  if (row.runs_tokens_incomplete) notes.push(`${row.runs_tokens_incomplete} with incomplete tokens`);
  notes.push(...standingNotes(row));
  if (row.standing?.tokens_incomplete) notes.push(`${row.standing.tokens_incomplete} standing with incomplete tokens`);
  if (unattributed) notes.push(`${unattributed} unattributed (scope unknown)`);
  return notes.join(" · ");
}

export function spendRows(report) {
  return (report?.rows || []).map(row => {
    const tokens = row.tokens || {};
    const tokenTotal = [tokens.input, tokens.output, tokens.cache_read, tokens.cache_write]
      .reduce((sum, count) => sum + (count || 0), 0);
    const { runs, agents, tasks, all, unknown, costed } = spendCounts(row);
    return { ...row,
      who: [`${runs}`, tasks && `${tasks} direct`, agents && `${agents} standing`].filter(Boolean).join(" + "),
      name: row.label ? `${row.label} (${row.key})` : row.key,
      cost: all > 0 && costed <= 0
        ? "unknown" : `${usd(row.cost_usd)} known`,
      tokenText: all > 0 && unknown >= all && !(agents && tokenTotal)
        ? "unknown" : `${tokenTotal.toLocaleString("en-US")} known`,
      uncertainty: uncertainty(row),
    };
  });
}

/// A scope with no limit in which nobody ran and no standing agent was read.
export function isIdle(raw) {
  return raw.monthly_usd == null && !spendCounts(raw.spent).all;
}

/// What a budget counts (#471). Every budget with a limit says it: work on a
/// subscription is not free, at whichever of the two prices.
export function countsText(counts) {
  return counts === "plan_price"
    ? "share of the plan price; work on an API key at its price"
    : "API list price, also for work on a subscription";
}

/// What follows from a limit that holds, and for how long: `tone` is `held`
/// while nothing new starts, `released` once a person let it go on, and ""
/// while there is room. `null` for a budget that only reports.
export function holdState(card) {
  const run = card.run_usd == null ? "" : ` One run may cost ${usd(card.run_usd)}; over that it is stopped.`;
  if (card.on_exceeded !== "hold") return run ? { tone: "", text: run.trim(), canRelease: false } : null;
  const hold = card.hold;
  if (!hold) return { tone: "", text: `Holds new runs once the limit is reached.${run}`, canRelease: false };
  if (hold.released) {
    const why = hold.released.reason ? `: ${hold.released.reason}` : "";
    return { tone: "released", text: `Released by ${hold.released.by} on ${formatTime(hold.released.at)} until ${formatTime(hold.until)}${why}.${run}`, canRelease: false };
  }
  const waiting = hold.waiting ? `${hold.waiting} task${hold.waiting === 1 ? " waits" : "s wait"}.` : "No task waits.";
  return { tone: "held", text: `No new run starts until ${formatTime(hold.until)}; what is running finishes. ${waiting}${run}`, canRelease: true };
}

export function budgetCard(card) {
  const a = card.assessment;
  const spent = card.spent || {};
  // Nothing measured is "unknown", never a known $0.00; part measured says so.
  const { all, unknown, costUnknown, partial } = spendCounts(spent);
  const unmeasured = unknown + costUnknown;
  const spentText = all > 0 && unmeasured >= all ? "unknown"
    : a.lower_bound ? `at least ${usd(spent.cost_usd)}`
    : unmeasured || partial ? `${usd(spent.cost_usd)} known` : usd(spent.cost_usd);
  return { ...card,
    spentText,
    spentNote: [a.lower_bound ? "A noticeable part of the usage is unknown, so this is a lower bound" : "", uncertainty(spent, card.unattributed_runs)].filter(Boolean).join(": "),
    countsText: countsText(card.counts),
    holdState: holdState(card),
    status: { within: "Within limit", over: "Over limit", unknown: "Unknown", unconfigured: "No limit" }[a.state] || "Unknown",
    limit: card.monthly_usd == null ? "not authored" : usd(card.monthly_usd),
    remaining: usd(a.remaining_usd),
    projected: usd(a.projected_month_usd),
    usedPercent: typeof a.used_fraction === "number" && Number.isFinite(a.used_fraction)
      ? Math.max(0, Math.min(100, a.used_fraction * 100)) : null,
    ancestorNote: card.relation === "ancestor" ? "Parent cap includes spending outside the selected subtree." : "",
  };
}

/// Observed daily burn-down uses frozen run usage assigned to its UTC start
/// day. Never draw an under-budget line if the amount remaining is unknown.
export function burnDown(card, month, width = 280, height = 80) {
  if (card.assessment.remaining_usd == null || !Number.isFinite(card.monthly_usd) || card.monthly_usd <= 0) return null;
  const from = Date.parse(month.from), until = Date.parse(month.until), now = Date.parse(month.as_of);
  if (![from, until, now].every(Number.isFinite) || until <= from) return null;
  const x = time => Math.max(0, Math.min(width, (time - from) / (until - from) * width));
  const max = Math.max(card.monthly_usd, card.spent.cost_usd, 1);
  const y = amount => height - Math.max(0, Math.min(height, amount / max * height));
  const points = [`0,${y(card.monthly_usd).toFixed(2)}`];
  let spent = 0;
  for (const day of card.daily || []) {
    const time = Math.min(Date.parse(`${day.day}T00:00:00Z`) + 86400000, now);
    if (!Number.isFinite(time)) continue;
    spent += day.spent.cost_usd;
    points.push(`${x(time).toFixed(2)},${y(card.monthly_usd - spent).toFixed(2)}`);
  }
  points.push(`${x(now).toFixed(2)},${y(card.assessment.remaining_usd).toFixed(2)}`);
  return { points: points.join(" "), planned: `0,${y(card.monthly_usd).toFixed(2)} ${width},${height}`, width, height };
}

export function budgetEvent(ev) {
  return ["task_created", "task_updated", "task_deleted", "run_created", "run_updated"].includes(ev.type);
}
