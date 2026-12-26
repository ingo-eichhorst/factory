//! Funnel, the pure half: how many visitors reach each step on the way to a
//! goal, cut out of a site's daily totals. The steps come with the document
//! `/api/web-analysis` hands over, because only the scope knows them:
//!
//!   sites[name].funnel = { goal?, steps: [{ id, label, hint?, since?, of?,
//!     days: { "2026-12-26": 3 }, parts?: [{ label, days }] }] }
//!
//! `since` is a step's first counted day: before it there is no number, not a
//! zero. A step with `of` hangs beside the main path and is measured against
//! the step it names; every other step against the main step before it.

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

/// One row per step for the `length` days up to `now`. `share` compares a step
/// with its base over the days both were counted, so a step that is counted
/// since last week is not held against a year of the one before it.
export function funnelSteps(funnel, now, length) {
  const from = addDays(now, 1 - length);
  const before = { from: addDays(from, -length), to: addDays(from, -1) };
  const byId = new Map(funnel.steps.map((s) => [s.id, s]));
  let main = null;
  return funnel.steps.map((step) => {
    const base = step.of ? byId.get(step.of) || null : main;
    if (!step.of) main = step;
    const count = sum(step.days, from, now);
    const start = later(from, step.since, base?.since);
    const pair = base && start <= now ? { of: sum(base.days, start, now), n: sum(step.days, start, now) } : null;
    const known = (day) => !step.since || step.since <= day;
    return {
      id: step.id, label: step.label, hint: step.hint || "", branch: !!step.of, count,
      base: base && { id: base.id, label: base.label },
      compared: pair,
      share: pair?.of ? pair.n / pair.of : null,
      // The day the count began, where the period is older than that.
      since: known(from) ? null : step.since,
      sharedSince: pair && start > from ? start : null,
      trend: known(before.from) ? trendText(count, sum(step.days, before.from, before.to)) : null,
      parts: (step.parts || []).map((p) => ({ label: p.label, count: sum(p.days, from, now) })),
    };
  });
}

/// The step of the main path most visitors do not take, null while a base is
/// too small to say so or nobody is lost.
export function biggestLoss(rows) {
  const sure = rows.filter((r) => !r.branch && r.share !== null && r.compared.of >= FEW && r.share < 1);
  return sure.sort((a, b) => a.share - b.share)[0] || null;
}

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
