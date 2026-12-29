//! Funnel, the pure half: how many visitors reach each step on the way to a
//! goal, cut out of a site's daily totals. The steps come with the document
//! `/api/web-analysis` hands over, because only the scope knows them:
//!
//!   sites[name].funnel = { goal?, steps: [{ id, label, hint?, since?, of?,
//!     days: { "2026-12-26": 3 }, parts?: [{ label, days }] }] }
//!
//! `since` is a step's first counted day: before it there is no number, not a
//! zero. A step with `of` hangs beside the main path and is measured against
//! the step it names; every other step against the main step before it, or an
//! earlier one while too few came to that.

import { addDays, trendText } from "./web-analysis-model.js";

export const PERIODS = [[7, "7 days"], [30, "30 days"], [90, "90 days"], [365, "1 year"]];

/// Below this a share says more about chance than about the step.
export const FEW = 10;

export const funnelRows = (report) => (report?.scopes || []).flatMap((s) => Object.entries(s.sites || {})
  .filter(([, data]) => data?.funnel?.steps?.length)
  .map(([site, data]) => ({ scope: s.scope, site, zone: s.zone, generated_at: s.generated_at, funnel: data.funnel, days: data.days || {} })))
  .sort((a, b) => a.site.localeCompare(b.site));

const sum = (days, from, to) => Object.entries(days || {}).reduce((n, [day, count]) => (day >= from && day <= to ? n + count : n), 0);
const later = (...days) => days.filter(Boolean).sort().at(-1);
const span = (from, to) => Math.round((Date.parse(to) - Date.parse(from)) / 86400_000) + 1;

/// How many days ago the last step of the main path began to be counted: the
/// longest period that holds a number for every step.
export function everyStep(funnel, now) {
  const start = later(...funnel.steps.filter((s) => !s.of).map((s) => s.since));
  return start && start <= now ? { start, length: span(start, now) } : null;
}

/// What a step is held against: the nearest one before it that enough visitors
/// reached on the days both were counted, else the nearest anybody reached.
function pairOf(step, bases, from, now) {
  const pairs = bases.map((base) => {
    const start = later(from, step.since, base.since);
    return { base, start, compared: start <= now ? { of: sum(base.days, start, now), n: sum(step.days, start, now) } : null };
  });
  return pairs.find((p) => p.compared?.of >= FEW) || pairs.find((p) => p.compared?.of) || pairs[0] || null;
}

/// One row per step for the `length` days up to `now`. `share` compares a step
/// with its base over the days both were counted, so a step that is counted
/// since last week is not held against a year of the one before it.
export function funnelSteps(funnel, now, length) {
  const from = addDays(now, 1 - length);
  const before = { from: addDays(from, -length), to: addDays(from, -1) };
  const byId = new Map(funnel.steps.map((s) => [s.id, s]));
  const main = [];
  return funnel.steps.map((step) => {
    const named = step.of && byId.get(step.of);
    const pair = pairOf(step, step.of ? [named].filter(Boolean) : main, from, now);
    if (!step.of) main.unshift(step);
    const count = sum(step.days, from, now);
    const known = (day) => !step.since || step.since <= day;
    return {
      id: step.id, label: step.label, hint: step.hint || "", branch: !!step.of, of: step.of || null, count,
      base: pair && { id: pair.base.id, label: pair.base.label },
      compared: pair?.compared || null,
      share: pair?.compared?.of ? pair.compared.n / pair.compared.of : null,
      // The day the count began, where the period is older than that.
      since: known(from) ? null : step.since,
      sharedSince: pair?.compared && pair.start > from ? pair.start : null,
      trend: known(before.from) ? trendText(count, sum(step.days, before.from, before.to)) : null,
      parts: (step.parts || []).map((p) => ({ label: p.label, count: sum(p.days, from, now) })),
    };
  });
}

/// The funnels to draw: the main path, then each path that branches off it,
/// headed by the step it leaves from.
export function chains(rows) {
  const main = rows.filter((r) => !r.branch);
  const onward = (id) => rows.filter((r) => r.of === id);
  const follow = (row) => [row, ...onward(row.id).slice(0, 1).flatMap(follow)];
  return [main, ...main.flatMap((r) => onward(r.id).map((first) => [r, ...follow(first)]))].filter((c) => c.length > 1);
}

/// How wide each step of one funnel is, 0 to 1 of its widest. A step that was
/// not counted over the whole period has no width of its own (`open`): it takes
/// that of its neighbour, because its number says nothing beside a full one.
/// Where no step was counted for all of it, those counted longest are the scale.
export function shape(rows) {
  const first = rows.some((r) => !r.since) ? null : rows.map((r) => r.since).sort()[0];
  const full = (r) => !r.since || r.since === first;
  const most = Math.max(...rows.filter(full).map((r) => r.count), 0);
  const own = (r) => (most ? r.count / most : 0);
  let width = own(rows.find(full));
  return rows.map((r) => {
    if (full(r)) width = own(r);
    return { ...r, open: !full(r), width };
  });
}

/// Every step's histogram over one set of bins: a day each, seven days once
/// there are more than 31, calendar months once there are more than 92. Bins of
/// seven days are counted back from today, so that the newest one is whole.
/// A bin from before the step was counted has no number.
export function histograms(funnel, now, length) {
  const from = addDays(now, 1 - length);
  const bins = [];
  if (length > 92) {
    for (let day = from; day <= now;) {
      const next = `${addDays(`${day.slice(0, 7)}-28`, 4).slice(0, 7)}-01`;
      bins.push({ from: day, to: next <= now ? addDays(next, -1) : now });
      day = next;
    }
  } else {
    const wide = length > 31 ? 7 : 1;
    for (let to = now; to >= from; to = addDays(to, -wide)) bins.unshift({ from: later(from, addDays(to, 1 - wide)), to });
  }
  const unit = length > 92 ? "month" : length > 31 ? "7 days" : "day";
  return { unit, bins, steps: funnel.steps.map((s) => ({
    id: s.id, label: s.label, hint: s.hint || "",
    counts: bins.map((b) => (s.since && b.to < s.since ? null : sum(s.days, b.from, b.to))),
  })) };
}

/// The steps of the main path fewest take, the worst first. Without those whose
/// base is too small to say so and those where nobody is lost.
export const losses = (rows) => rows
  .filter((r) => !r.branch && r.share !== null && r.compared.of >= FEW && r.share < 1)
  .sort((a, b) => a.share - b.share);

/// First to last step of the main path, over the days both were counted.
export function overall(funnel, now, length) {
  const path = funnel.steps.filter((s) => !s.of);
  const [first, last] = [path[0], path.at(-1)];
  const start = later(addDays(now, 1 - length), ...path.map((s) => s.since));
  if (!last || first === last || start > now) return null;
  const of = sum(first.days, start, now);
  return { from: first.label, to: last.label, of, n: sum(last.days, start, now), start };
}

export const FUNNEL_SNIPPET = `# in the file the scope names under web_analysis:, per site
"funnel": { "steps": [
  { "id": "site",  "label": "Website opened", "since": "2027-01-01", "days": { "2027-01-01": 40 } },
  { "id": "click", "label": "Went to the shop", "since": "2027-01-01", "days": { "2027-01-01": 9 } },
  { "id": "paid",  "label": "Paid", "days": { "2027-01-01": 1 } }
] }`;
