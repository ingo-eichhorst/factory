import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { GROUPS, budgetUrl, usd, uncertainty, spendRows, budgetCard, countsText, holdState, isIdle, burnDown, budgetEvent } from "../js/budget-model.js";

const month = { from: "2026-10-01T00:00:00Z", until: "2026-11-01T00:00:00Z", as_of: "2026-10-16T12:00:00Z" };
const row = { key: "scope=work", runs: 1, runs_unknown: 0, runs_partial: 0, runs_cost_unknown: 0,
  runs_tokens_incomplete: 0, tokens: { input: 100, output: 20, cache_read: 30, cache_write: 5 }, cost_usd: 25 };
const card = { scope: "work", id: "stable-id", relation: "selected", monthly_usd: 50, spent: row,
  daily: [{ day: "2026-10-02", spent: {cost_usd: 25} }],
  assessment: {state: "within", remaining_usd: 25, projected_month_usd: 50, used_fraction: 0.5 } };

test("Budget exposes all requested groupings and encodes the scope rail", () => {
  assert.deepEqual(GROUPS.map(g => g[0]), ["scope", "agent", "issue", "workflow", "provider"]);
  assert.equal(budgetUrl(null), "/api/budget?group_by=scope");
  const parsed = new URL(budgetUrl("work & sibling", "workflow"), "http://example");
  assert.equal(parsed.searchParams.get("scope"), "work & sibling");
  assert.equal(parsed.searchParams.get("group_by"), "workflow");
});

test("Unknown is never formatted as free, even when known sums are zero", () => {
  assert.equal(usd(null), "unknown"); assert.equal(usd(NaN), "unknown");
  assert.equal(usd(0), "$0.00");
  const unknown = {...row, runs_unknown: 1, cost_usd: 0};
  const shaped = spendRows({rows: [unknown]})[0];
  assert.equal(shaped.cost, "unknown"); assert.equal(shaped.tokenText, "unknown");
  assert.match(shaped.uncertainty, /unmeasured/);
  assert.match(uncertainty({...row, runs_partial: 1, runs_cost_unknown: 1, runs_tokens_incomplete: 1}, 2), /partial.*without USD.*incomplete tokens.*unattributed/);
  assert.equal(spendRows({rows: [row]})[0].tokenText, "155 known");
});

test("Cards use server verdicts, distinguish absent from zero, and warn about ancestor caps", () => {
  assert.equal(budgetCard(card).status, "Within limit");
  assert.equal(budgetCard(card).usedPercent, 50);
  assert.equal(budgetCard({...card, monthly_usd: null}).limit, "not authored");
  assert.equal(budgetCard({...card, monthly_usd: 0}).limit, "$0.00");
  const unknown = budgetCard({...card, assessment: {state: "unknown"}});
  assert.equal(unknown.remaining, "unknown"); assert.equal(unknown.usedPercent, null);
  assert.match(budgetCard({...card, relation: "ancestor"}).ancestorNote, /outside the selected subtree/);
  assert.equal(budgetCard({...card, assessment: {state: "over", used_fraction: 3}}).usedPercent, 100);
});

test("A figure with a noticeable unknown part is a lower bound, and every budget says what it counts (#471)", () => {
  const least = budgetCard({...card, spent: {...row, runs: 4, runs_unknown: 2}, assessment: {...card.assessment, lower_bound: true}});
  assert.equal(least.spentText, "at least $25.00");
  assert.match(least.spentNote, /lower bound: 2 unmeasured/);
  assert.match(budgetCard(card).countsText, /^API list price, also for work on a subscription/, "an older daemon says nothing");
  assert.match(countsText("plan_price"), /^share of the plan price/);
});

test("A budget that holds says so, and is released only while it does (#471)", () => {
  assert.equal(holdState(card), null, "it only reports");
  assert.match(holdState({...card, run_usd: 2}).text, /^One run may cost \$2\.00/);
  const holds = {...card, on_exceeded: "hold"};
  assert.deepEqual([holdState(holds).tone, holdState(holds).canRelease], ["", false]);
  const hold = {id: "stable-id", waiting: 1, until: "2026-11-01T00:00:00Z"};
  const held = holdState({...holds, hold});
  assert.deepEqual([held.tone, held.canRelease], ["held", true]);
  assert.match(held.text, /No new run starts until .*what is running finishes\. 1 task waits\./);
  assert.match(holdState({...holds, hold: {...hold, waiting: 0}}).text, /No task waits/);
  const released = holdState({...holds, hold: {...hold, released: {by: "the owner", at: "2026-10-16T12:00:00Z", reason: "a deadline"}}});
  assert.deepEqual([released.tone, released.canRelease], ["released", false]);
  assert.match(released.text, /^Released by the owner on .*: a deadline\./);
});

test("Burn-down uses recorded daily spend, not an invented history or price", () => {
  const chart = burnDown(card, month, 310, 80);
  assert.equal(chart.points, "0,0.00 20.00,40.00 155.00,40.00");
  assert.equal(chart.planned, "0,0.00 310,80");
  assert.equal(burnDown({...card, assessment: {state: "unknown"}}, month), null);
  assert.equal(burnDown({...card, monthly_usd: 0}, month), null);
  assert.equal(burnDown(card, {...month, until: "not a date"}), null);
});

test("Only spend-changing events refresh; no default dashboard Budget fetch", () => {
  assert.equal(budgetEvent({type: "run_updated"}), true);
  assert.equal(budgetEvent({type: "task_deleted"}), true);
  assert.equal(budgetEvent({type: "agent_activity"}), false);
  const app = readFileSync(new URL("../js/app.js", import.meta.url), "utf8");
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  assert.match(app, /budget: \{ onShow: loadBudget, tail: budgetTabs\.tail\(\) \}/);
  assert.match(app, /dir: \["goals", "budget", "policy", "scenarios"\]/);
  assert.match(app, /state.tab === "budget" && budgetEvent/);
  assert.match(html, /id="tab-budget" hidden/);
  assert.match(html, /id="view-budget" hidden/);
  assert.match(html, /never sum them/);
});

test("Spent says unknown when nothing was measured, and how much is known otherwise (#403)", () => {
  assert.equal(budgetCard({...card, spent: {...row, runs_unknown: 1, cost_usd: 0}}).spentText, "unknown");
  assert.equal(budgetCard({...card, spent: {...row, runs: 3, runs_unknown: 1}}).spentText, "$25.00 known");
  assert.equal(budgetCard({...card, spent: {...row, runs: 0, cost_usd: 0}}).spentText, "$0.00");
  assert.equal(budgetCard(card).spentText, "$25.00");
  assert.match(budgetCard({...card, spent: {...row, runs_partial: 1}}).spentNote, /partial/);
});

test("A standing agent's spend is known, unknown or a lower bound beside the runs' (#467)", () => {
  const own = {...row, runs: 0, standing: {agents: 1, unknown: 0, partial: 0, tokens_incomplete: 0, cost_usd: 25}};
  const shaped = spendRows({rows: [own, row]});
  assert.deepEqual(shaped.map(r => [r.who, r.cost]), [["0 + 1 standing", "$25.00 known"], ["1", "$25.00 known"]]);
  const unread = {...row, runs: 0, cost_usd: 0, tokens: {}, standing: {agents: 1, unknown: 1, partial: 0, tokens_incomplete: 1}};
  const [silent] = spendRows({rows: [unread]});
  assert.deepEqual([silent.cost, silent.tokenText], ["unknown", "unknown"]);
  assert.match(silent.uncertainty, /1 standing unmeasured.*1 standing with incomplete tokens/);
  assert.equal(budgetCard({...card, spent: unread}).spentText, "unknown");
  assert.equal(budgetCard({...card, spent: {...row, standing: {agents: 1, partial: 1}}}).spentText, "$25.00 known");
  const unlimited = {...card, monthly_usd: null};
  assert.equal(isIdle({...unlimited, spent: own}), false, "spend without a run is spend");
  assert.equal(isIdle({...unlimited, spent: {...row, runs: 0}}), true);
  assert.equal(isIdle({...card, spent: {...row, runs: 0}}), false, "it has a limit");
});
