import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { state } from "../js/core.js";
import { readHash, setRouter } from "../js/scopes.js";

// `modal.js`, which the view opens its forms and detail in, listens for
// Escape on the document as it loads -- so there has to be one before the
// view is imported, the same requirement `roles.test.js` documents.
const bare = { addEventListener() {}, getElementById: () => null };
globalThis.document = bare;
const { loadPolicy, renderPolicy, policyTailNow, readPolicyTailNow } = await import("../js/policy.js");

const page = readFileSync(new URL("../index.html", import.meta.url), "utf8");
const wiring = readFileSync(new URL("../js/app.js", import.meta.url), "utf8");

test("L6 Direction is live: the level button carries no disabled/title, and the tab/view pair exists", () => {
  assert.doesNotMatch(page, /id="lv-dir"[^>]*disabled/);
  assert.doesNotMatch(page, /id="lv-dir"[^>]*title="Not built yet"/);
  assert.match(page, /id="tab-policy"[^>]*>Policy<\/button>/);
  assert.match(page, /id="view-policy"/);
  assert.match(page, /evidence is complete[\s\S]*never that anything is certified/);
  // Not anchored at the closing bracket: `dir` grows a trailing "scenarios"
  // (#100) after this pair.
  assert.match(wiring, /dir:\s*\["goals",\s*"budget",\s*"policy"/);
  assert.match(wiring, /policy:\s*\{\s*onShow:\s*loadPolicy,\s*tail:\s*\{\s*write:\s*policyTailNow,\s*read:\s*readPolicyTailNow\s*\}\s*\}/);
});

test("a policy_changed event and the refresh button both go through the same loader", () => {
  assert.match(wiring, /ev\.type === "policy_changed"/);
  assert.match(wiring, /reloadPolicy\(\)/);
});

test("a task carrying a policy= label appearing or changing status reloads the tab (#98)", () => {
  assert.match(wiring, /const policyTask = ev\.task && ev\.task\.labels && ev\.task\.labels\.policy;/);
  assert.match(
    wiring,
    /state\.tab === "policy" && \(\(ev\.type === "task_created" && policyTask\)[\s\S]*?ev\.type === "task_updated" && policyTask && \(!priorTask \|\| priorTask\.status !== ev\.task\.status\)[\s\S]*?ev\.type === "task_deleted"\)\)\s*\{\s*reloadPolicy\(\);/,
  );
});

test("workflow edits refresh the Policy enforcement preview", () => {
  assert.match(
    wiring,
    /state\.tab === "policy" && \["workflow_created", "workflow_updated", "workflow_deleted"\]\.includes\(ev\.type\)/,
  );
});

test("a link with a level segment and an old bare link both land on the Policy page", () => {
  setRouter({ pages: ["dashboard", "policy", "roles"], redirects: {} });

  globalThis.location = { hash: "#all/dir/policy" };
  assert.equal(readHash().page, "policy");
  delete globalThis.location;

  globalThis.location = { hash: "#all/policy" };
  assert.equal(readHash().page, "policy");
  delete globalThis.location;
});

test("the tab is a list and a detail, with the subtree's own sections folded away beneath the list", () => {
  assert.match(page, /<tbody id="policy-list"><\/tbody>/);
  assert.match(page, /<th>Policy<\/th><th>Scope<\/th><th>Controls<\/th><th>Status<\/th>/);
  assert.match(page, /<div id="policy-detail" hidden><\/div>/);
  assert.match(page, /<details class="pol-more" id="policy-more" hidden>/);
  const more = page.slice(page.indexOf('<details class="pol-more"'), page.indexOf("</details>", page.indexOf('<details class="pol-more"')));
  for (const id of ["policy-clock", "policy-applicability", "policy-templates", "policy-findings", "policy-workflow-enforcement"]) {
    assert.match(more, new RegExp(`id="${id}"`), `${id} sits inside the folded section`);
  }
  assert.doesNotMatch(page, /id="policy-cards"|id="policy-gaps"/);
});

function element(extra = {}) {
  return { innerHTML: "", textContent: "", hidden: false, querySelectorAll: () => [], ...extra };
}

const subtreeReport = {
  scope: "projects",
  rows: [
    {
      scope: "alpha",
      statuses: [
        {
          control: "cra/annex-i-2-1",
          title: "Identify and document components (SBOM)",
          kind: "regulation",
          status: "open",
          reasons: ["knowledge: tag `control/cra/annex-i-2-1` not found"],
        },
        {
          control: "cra/annex-i-2-3",
          title: "Known exploitable vulnerabilities are tracked and remediated",
          kind: "regulation",
          status: "open",
          reasons: ["attestation: none recorded"],
        },
        {
          control: "cra/annex-i-2-4",
          title: "Security updates are provided without undue delay",
          kind: "regulation",
          status: "not_applicable",
          reasons: ["marked not applicable at alpha: covered at the root"],
        },
      ],
      rollup: [{
        framework: "cra",
        counts: { satisfied: 0, attested: 0, stale: 0, open: 2, not_applicable: 1 },
        best_practice: { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 },
        compliant: false,
      }],
      not_selected: [{ control: "cra/annex-i-2-5", title: "A disclosure policy is published" }],
      open_tasks: { "cra/annex-i-2-3": "task-open-3" },
    },
    {
      scope: "beta",
      statuses: [
        { control: "dsgvo/art-5", title: "Principles", kind: "regulation", status: "satisfied", reasons: [] },
      ],
      rollup: [{
        framework: "dsgvo",
        counts: { satisfied: 1, attested: 0, stale: 0, open: 0, not_applicable: 0 },
        best_practice: { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 },
        compliant: true,
      }],
    },
  ],
  rollup: [],
  applicability: [{ framework: "cra", covers: ["alpha"], no_policy: ["beta", "gamma"] }],
  templates: [{ template: "cra", title: "Cyber Resilience Act", kind: "regulation", controls: 12, used_by: ["alpha"] }],
  not_applicable: [{ control: "cra/annex-i-2-4", scope: "alpha", rationale: "covered at the root" }],
  findings: [{ kind: "unknown_control", subject: "beta", detail: "names a control nothing defines" }],
  workflow_enforcement: [
    { workflow: "wf-1", name: "release", scope: "alpha", node: "publish", step: "review", kind: "review", required_by: ["cra/annex-i-2-1"] },
    { workflow: "wf-2", name: "deploy", scope: "beta", node: "ship", step: "gate", kind: "gate", required_by: ["iso27001/a-8-8"] },
  ],
  workflow_findings: [{ workflow: "wf-1", name: "release", scope: "alpha", detail: "review publish.review has no independent functionary" }],
  catalogues: [
    { framework: "cra", title: "Cyber Resilience Act", kind: "regulation", controls: 3 },
    { framework: "dsgvo", title: "Datenschutz-Grundverordnung", kind: "regulation", controls: 1 },
  ],
};

function answering(report) {
  const requested = [];
  globalThis.fetch = async (path) => {
    requested.push(path);
    return { status: 200, statusText: "OK", json: async () => ({ status: "ok", data: { kind: "policy", report } }) };
  };
  return requested;
}

test("the list draws one row per policy over the subtree", async () => {
  const elements = {
    "policy-scope-note": element(),
    "policy-error": element({ hidden: true }),
    "policy-export": { href: "" },
    "policy-count": element(),
    "policy-empty": element(),
    "policy-list-view": element({ hidden: true }),
    "policy-list-table": element({ hidden: true }),
    "policy-list": element(),
    "policy-detail": element(),
    "policy-more": element({ hidden: true }),
    "policy-more-count": element(),
    "policy-applicability": element(),
    "policy-applicability-section": element({ hidden: true }),
    "policy-templates": element(),
    "policy-no-templates": element(),
    "policy-findings": element(),
    "policy-no-findings": element(),
    "policy-workflow-enforcement": element(),
    "policy-workflow-section": element({ hidden: true }),
  };
  globalThis.document = { ...bare, getElementById: (id) => elements[id] || null };
  const requested = answering(subtreeReport);
  state.scope = "projects";
  readPolicyTailNow([], false);

  await loadPolicy();
  assert.deepEqual([...requested].sort(), ["/api/policy/clock?scope=projects", "/api/policy?scope=projects"]);
  assert.equal(elements["policy-count"].textContent, "2 policies in 2 scopes");
  assert.equal(elements["policy-list-view"].hidden, false);
  assert.equal(elements["policy-list-table"].hidden, false);
  assert.equal(elements["policy-empty"].hidden, true);
  assert.equal(elements["policy-detail"].hidden, true, "no policy open, no detail");
  const list = elements["policy-list"].innerHTML;
  assert.match(list, /href="#projects\/policy\/alpha\/cra"/, "a row links to its policy's own page");
  assert.match(list, /href="#projects\/policy\/beta\/dsgvo"/);
  assert.match(list, /2 open/);
  assert.match(list, /1 not selected/);
  assert.match(list, /not compliant/);
  assert.match(list, /pol-compliant">compliant/);
  assert.doesNotMatch(list, /annex-i-2-1/, "the list names policies, never their controls");

  assert.equal(elements["policy-more"].hidden, false);
  assert.equal(elements["policy-more-count"].textContent, "2 findings · 2 scopes miss a policy · 1 template");
  assert.match(elements["policy-applicability"].innerHTML, /beta, gamma/);
  assert.match(elements["policy-templates"].innerHTML, /Cyber Resilience Act/);
  assert.match(elements["policy-findings"].innerHTML, /names a control nothing defines/);
  const unclaimed = elements["policy-workflow-enforcement"].innerHTML;
  assert.match(unclaimed, /deploy/, "a workflow no listed policy requires stays visible here");
  assert.doesNotMatch(unclaimed, /review <b>review<\/b> on publish/, "... while one a policy requires moves to that policy's page");
  assert.match(unclaimed, /no independent functionary/);
  assert.equal(elements["policy-export"].href, "/api/policy/export?scope=projects");

  delete globalThis.fetch;
  globalThis.document = bare;
  state.scope = null;
});

test("a policy's own page lists its controls, gaps first, with its task link, rationale and unselected controls", async () => {
  const elements = {
    "policy-error": element({ hidden: true }),
    "policy-count": element(),
    "policy-list-view": element(),
    "policy-list": element(),
    "policy-detail": element({ hidden: true }),
    "policy-more": element({ hidden: true }),
  };
  globalThis.document = { ...bare, getElementById: (id) => elements[id] || null };
  answering(subtreeReport);
  state.scope = "projects";

  readPolicyTailNow(["alpha", "cra"], false);
  assert.deepEqual(policyTailNow(), ["alpha", "cra"], "the URL names the open policy");
  await loadPolicy();

  assert.equal(elements["policy-list-view"].hidden, true, "the list gives way to the detail");
  assert.equal(elements["policy-detail"].hidden, false);
  const detail = elements["policy-detail"].innerHTML;
  assert.match(detail, /href="#projects\/policy">← All policies/);
  assert.match(detail, /Cyber Resilience Act/);
  assert.match(detail, /policy of <b>alpha<\/b>/);
  assert.ok(detail.indexOf("cra/annex-i-2-1") < detail.indexOf("cra/annex-i-2-4"), "open controls before n/a");
  assert.match(detail, /data-open-control="cra\/annex-i-2-1"[^>]*data-open-scope="alpha"/, "a control opens the detail modal");
  assert.match(detail, /data-remediate="cra\/annex-i-2-1"[^>]*data-remediate-scope="alpha"/);
  assert.match(detail, /<a class="pol-task-created" href="#alpha\/tasks\/task\/task-open-3">Task open →<\/a>/);
  assert.doesNotMatch(detail, /data-remediate="cra\/annex-i-2-3"/, "#98: no second task beside an open one");
  assert.match(detail, /covered at the root/);
  assert.match(detail, />Knowledge</);
  assert.match(detail, /cra\/annex-i-2-5/, "the unselected template control is listed");
  assert.match(detail, /release<\/code> · review <b>review<\/b> on publish/, "the workflow this policy requires");

  delete globalThis.fetch;
  globalThis.document = bare;
  state.scope = null;
  readPolicyTailNow([], false);
});

test("a policy the new subtree does not hold falls back to the list, and the URL is corrected", async () => {
  const elements = {
    "policy-error": element({ hidden: true }),
    "policy-list-view": element({ hidden: true }),
    "policy-list-table": element({ hidden: true }),
    "policy-list": element(),
    "policy-detail": element(),
  };
  globalThis.document = { ...bare, getElementById: (id) => elements[id] || null };
  setRouter({ pages: ["dashboard", "policy"], redirects: {}, tailOf: () => policyTailNow() });
  const writes = [];
  globalThis.location = { hash: "#beta/policy/alpha/cra" };
  globalThis.history = { replaceState: (_s, _t, url) => writes.push(url) };
  state.tab = "policy";
  answering({ ...subtreeReport, scope: "beta", rows: [subtreeReport.rows[1]] });
  state.scope = "beta";

  readPolicyTailNow(["alpha", "cra"], false);
  await loadPolicy();
  assert.deepEqual(policyTailNow(), []);
  assert.equal(elements["policy-list-view"].hidden, false);
  assert.equal(elements["policy-detail"].hidden, true);
  assert.equal(writes.length, 1, "replaced, not pushed");
  assert.match(writes[0], /\/policy$/);

  delete globalThis.fetch;
  delete globalThis.location;
  delete globalThis.history;
  globalThis.document = bare;
  state.scope = null;
});

test("a failed fetch clears the last answer rather than leaving it stale", async () => {
  const elements = {
    "policy-error": element({ hidden: true }),
    "policy-list": element({ innerHTML: "<tr>old</tr>" }),
    "policy-detail": element({ innerHTML: "old" }),
    "policy-count": element({ textContent: "1 policy" }),
  };
  globalThis.document = { ...bare, getElementById: (id) => elements[id] || null };
  globalThis.fetch = async () => ({
    status: 400,
    statusText: "Bad Request",
    json: async () => ({ status: "error", message: "no such scope: gone" }),
  });
  await loadPolicy();
  assert.equal(elements["policy-error"].textContent, "no such scope: gone");
  assert.equal(elements["policy-error"].hidden, false);
  assert.equal(elements["policy-list"].innerHTML, "");
  assert.equal(elements["policy-detail"].innerHTML, "");
  assert.equal(elements["policy-count"].textContent, "");

  delete globalThis.fetch;
  globalThis.document = bare;
  renderPolicy(); // no throw with document stubbed back to the bare shim
});

test("the reporting clock section renders a deadline row and an excluded row, in the folded section, independent of the report (#157/#170 phase 2)", async () => {
  const elements = {
    "policy-error": { textContent: "", hidden: true },
    "policy-count": { textContent: "" },
    "policy-list": { innerHTML: "", querySelectorAll: () => [] },
    "policy-more": { hidden: true },
    "policy-more-count": { textContent: "" },
    "policy-clock": { innerHTML: "" },
    "policy-no-clock": { hidden: false },
  };
  globalThis.document = { ...bare, getElementById: (id) => elements[id] || null };

  const clock = {
    now: "2026-09-24T12:00:00Z",
    items: [
      {
        item: { kind: "report", item: "task-1" },
        scope: "demo",
        awareness_at: "2026-09-20T12:00:00Z",
        reported_now: true,
        deadlines: [{ deadline: "notification", due_at: "2026-09-23T12:00:00Z", state: "overdue", submission: null }],
      },
      {
        item: { kind: "finding", scope: "demo", vulnerability: "CVE-2026-1234" },
        scope: "demo",
        awareness_at: "2026-09-23T12:00:00Z",
        excluded: "not_affected",
        reported_now: false,
        deadlines: [],
      },
    ],
  };
  globalThis.fetch = async (path) => ({
    status: 200,
    statusText: "OK",
    json: async () => ({
      status: "ok",
      data: path.startsWith("/api/policy/clock")
        ? { kind: "policy_clock", clock }
        : { kind: "policy", report: { scope: "demo", rows: [], rollup: [], not_applicable: [], findings: [], catalogues: [] } },
    }),
  });
  state.scope = "demo";
  await loadPolicy();

  const html = elements["policy-clock"].innerHTML;
  assert.match(html, /report task-1/, "a report's own text is its short id, since it carries no title of its own");
  assert.match(html, /72h notification/);
  assert.match(html, /class="badge s-overdue">overdue</);
  assert.match(html, /overdue by/);
  assert.match(html, /CVE-2026-1234/);
  assert.match(html, /excluded: not_affected/);
  assert.equal(elements["policy-no-clock"].hidden, true, "two rows on screen -> the empty state is hidden");
  assert.equal(elements["policy-more-count"].textContent, "2 reporting deadlines", "the folded section says it holds them");

  globalThis.fetch = async () => { throw new Error("offline"); };
  await loadPolicy();
  assert.equal(elements["policy-clock"].innerHTML, "", "a failed clock read clears the last answer, same as the board itself");
  assert.equal(elements["policy-no-clock"].hidden, false);

  delete globalThis.fetch;
  globalThis.document = bare;
  state.scope = null;
});
