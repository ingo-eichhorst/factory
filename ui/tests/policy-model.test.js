import test from "node:test";
import assert from "node:assert/strict";

import {
  applicabilityRows,
  applicabilityRule,
  templateRows,
  attestBody,
  canRemediate,
  checkTarget,
  closingLinks,
  defaultKnowledgeTag,
  describeCheck,
  findingLabel,
  findingsByKind,
  frameworkCards,
  frameworkOf,
  frameworkTitle,
  countParts,
  policyDetail,
  policyRows,
  policySummary,
  policyTail,
  readPolicyTail,
  unclaimedWorkflowEnforcement,
  kindLabel,
  looksLikeExpiry,
  openTaskFor,
  policyClockRows,
  reasonCheckKinds,
  refLinks,
  remediateAction,
  remediateBody,
  statusLabel,
  statusOf,
  taskHref,
  policyGroups,
  groupSummary,
} from "../js/policy-model.js";

// A trimmed version of a real `GET /api/policy?scope=demo` answer, captured
// from a throwaway daemon running `examples/policies/cra.yaml` with the root
// declaring `policies: {frameworks: [cra]}` and `demo` tightening
// `cra/annex-i-2-1` to `14d` and marking `cra/annex-i-2-4` not applicable --
// not a shape invented by reading the Rust, but the JSON the daemon actually
// sent (`.report`, after `api()` unwraps `{status, data}`).
const report = {
  scope: "demo",
  rows: [
    {
      scope: "demo",
      statuses: [
        {
          control: "cra/annex-i-2-1",
          title: "Identify and document components (SBOM)",
          kind: "regulation",
          status: "open",
          reasons: [
            "knowledge: tag `control/cra/annex-i-2-1` not found",
            "attestation: none recorded",
            "task: unevaluated",
          ],
        },
        {
          control: "cra/annex-i-2-2",
          title: "Vulnerability handling procedure is documented",
          kind: "regulation",
          status: "attested",
          reasons: ["attestation: `2752b23a` by owner, valid until 2026-10-24 20:54:51 UTC"],
        },
        {
          control: "cra/annex-i-2-3",
          title: "Known exploitable vulnerabilities are tracked and remediated",
          kind: "regulation",
          status: "open",
          reasons: ["task: unevaluated", "attestation: none recorded"],
        },
        {
          control: "cra/annex-i-2-4",
          title: "Security updates are provided without undue delay",
          kind: "regulation",
          status: "not_applicable",
          reasons: [
            "marked not applicable at demo: demo scope ships no updates of its own; the root's process covers it",
          ],
        },
        {
          control: "cra/annex-i-2-5",
          title: "A coordinated vulnerability disclosure policy is published",
          kind: "regulation",
          status: "open",
          reasons: ["knowledge: tag `control/cra/annex-i-2-5` not found"],
        },
      ],
      rollup: [
        {
          framework: "cra",
          counts: { satisfied: 0, attested: 1, stale: 0, open: 3, not_applicable: 1 },
          best_practice: { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 },
          compliant: false,
        },
      ],
    },
  ],
  rollup: [
    {
      framework: "cra",
      counts: { satisfied: 0, attested: 1, stale: 0, open: 3, not_applicable: 1 },
      best_practice: { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 },
      compliant: false,
    },
  ],
  not_applicable: [
    {
      control: "cra/annex-i-2-4",
      scope: "demo",
      rationale: "demo scope ships no updates of its own; the root's process covers it",
    },
  ],
  findings: [
    { kind: "loosening_has_no_effect", subject: "demo", detail: "tightens cra/annex-i-2-9 to 30d, which is not shorter than the existing 7d" },
    { kind: "unknown_control", subject: "demo", detail: "tightens cra/annex-i-2-99, which is not an applicable control" },
  ],
  catalogues: [{ framework: "cra", title: "Cyber Resilience Act", kind: "regulation", controls: 5 }],
};

// A real `GET /api/policy/controls/cra/annex-i-2-1?scope=demo` answer's
// `.detail` -- `status` nested, unlike a row's own flattened `ControlStatus`.
const detail = {
  control: "cra/annex-i-2-1",
  title: "Identify and document components (SBOM)",
  kind: "regulation",
  checks: [
    { check: "knowledge" },
    { check: "attestation" },
    { check: "task", task: "sbom-export", max_age: "30d" },
  ],
  maps_to: [],
  max_age: "2w",
  status: {
    status: "open",
    reasons: [
      "knowledge: tag `control/cra/annex-i-2-1` not found",
      "attestation: none recorded",
      "task: unevaluated",
    ],
  },
  attestations: [],
};

test("statusOf normalises the flattened row shape and the nested detail shape alike", () => {
  assert.deepEqual(statusOf(report.rows[0].statuses[0]), {
    status: "open",
    reasons: [
      "knowledge: tag `control/cra/annex-i-2-1` not found",
      "attestation: none recorded",
      "task: unevaluated",
    ],
  });
  assert.deepEqual(statusOf(detail), detail.status);
});

test("statusLabel shortens the one status the wire spells with an underscore", () => {
  assert.equal(statusLabel("not_applicable"), "n/a");
  assert.equal(statusLabel("open"), "open");
  assert.equal(statusLabel("satisfied"), "satisfied");
});

test("kindLabel and frameworkTitle read the wire's own spellings", () => {
  assert.equal(kindLabel("best-practice"), "Best practice");
  assert.equal(kindLabel("regulation"), "Regulation");
  assert.equal(kindLabel("something-new"), "something-new");
  assert.equal(frameworkTitle(report.catalogues, "cra"), "Cyber Resilience Act");
  assert.equal(frameworkTitle(report.catalogues, "dsgvo"), "dsgvo", "an unloaded framework falls back to its id");
});

test("frameworkCards joins the rollup with the catalogue title and kind, and totals best_practice", () => {
  const cards = frameworkCards(report);
  assert.equal(cards.length, 1);
  assert.deepEqual(cards[0], {
    framework: "cra",
    title: "Cyber Resilience Act",
    kind: "regulation",
    counts: { satisfied: 0, attested: 1, stale: 0, open: 3, not_applicable: 1 },
    bestPractice: { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 },
    countedTotal: 5,
    bestPracticeTotal: 0,
    compliant: false,
  });
});

test("openTaskFor reads the daemon's framework/id key and falls back to null", () => {
  assert.equal(openTaskFor({ open_tasks: { "cra/a": "t1" } }, "cra/a"), "t1");
  assert.equal(openTaskFor({ open_tasks: { "cra/a": "t1" } }, "cra/b"), null);
  assert.equal(openTaskFor({ scope: "demo" }, "cra/a"), null);
  assert.equal(openTaskFor(null, "cra/a"), null);
});

test("findingsByKind groups by the wire's snake_case kind, and findingLabel translates it", () => {
  const groups = findingsByKind(report.findings);
  assert.deepEqual([...groups.keys()], ["loosening_has_no_effect", "unknown_control"]);
  assert.equal(groups.get("unknown_control").length, 1);
  assert.equal(findingLabel("unknown_control"), "Names a control its template does not define");
  assert.equal(findingLabel("unknown_daemon_fact"), "Names a daemon fact nothing recognizes");
  assert.equal(findingLabel("unknown_secrets_location"), "Names a secrets location nothing recognizes");
  assert.equal(findingLabel("a_future_kind"), "a_future_kind", "an unknown kind falls back to the raw string");
});

test("reasonCheckKinds reads the check-kind prefix direct_status writes, and ignores a maps_to reason", () => {
  assert.deepEqual(reasonCheckKinds(report.rows[0].statuses[0].reasons), ["knowledge", "attestation", "task"]);
  assert.deepEqual(reasonCheckKinds(["satisfied via cra/annex-i-2-2 (maps_to)"]), []);
  assert.deepEqual(reasonCheckKinds(["no evidence"]), []);
  assert.deepEqual(reasonCheckKinds(report.rows[0].statuses[3].reasons), [], "a not-applicable reason starts with 'marked', not a check kind");
});

test("closingLinks points a knowledge reason at the exact tag node, not just the Knowledge tab", () => {
  const links = closingLinks("demo", report.rows[0].statuses[0].reasons);
  assert.deepEqual(
    links.map((l) => l.label),
    ["Knowledge", "Tasks"],
    "attestation has no link of its own -- it is closed by the Attest form, not a level",
  );
  assert.equal(links[0].href, "#demo/knowledge/tag%3Acontrol/cra/annex-i-2-1", "one hash segment per nodeTail segment, matching knowledgeTail's own encoding");
  assert.match(links[1].href, /^#demo\/tasks$/);
});

test("closingLinks points a daemon reason at L1 Infrastructure", () => {
  const links = closingLinks("demo", ["daemon: `power_assertion` does not hold"]);
  assert.deepEqual(links.map((l) => l.label), ["Infrastructure"]);
  assert.match(links[0].href, /^#demo\/infrastructure$/);
});

test("closingLinks points an attested reason at Tasks (#158)", () => {
  const links = closingLinks("demo", ["attested: feature/tests -- 1 of 1 run(s) within 1w did not pass: run r1 (task t1)"]);
  assert.deepEqual(links.map((l) => l.label), ["Tasks"]);
  assert.match(links[0].href, /^#demo\/tasks$/);
});

test("defaultKnowledgeTag matches ControlRef::default_tag's own construction", () => {
  assert.equal(defaultKnowledgeTag("cra/annex-i-2-1"), "control/cra/annex-i-2-1");
});

test("checkTarget is exact, from the Check itself, not parsed out of a reason", () => {
  const knowledge = checkTarget("demo", "cra/annex-i-2-1", { check: "knowledge" });
  assert.equal(knowledge.label, "Knowledge");
  assert.equal(knowledge.href, "#demo/knowledge/tag%3Acontrol/cra/annex-i-2-1", "no explicit tag falls back to the control's default");

  const tagged = checkTarget("demo", "cra/annex-i-2-1", { check: "knowledge", tag: "custom-tag" });
  assert.equal(tagged.href, "#demo/knowledge/tag%3Acustom-tag");

  assert.equal(checkTarget("demo", "cra/annex-i-2-1", { check: "attestation" }), null);
  const daemon = checkTarget("demo", "cra/annex-i-2-1", { check: "daemon", fact: "x" });
  assert.equal(daemon.label, "Infrastructure");
  assert.match(daemon.href, /^#demo\/infrastructure$/);
  assert.equal(checkTarget("demo", "cra/annex-i-2-1", { check: "gate", dataset: "d" }).label, "Benchmarks");
  assert.equal(checkTarget("demo", "cra/annex-i-2-1", { check: "dependencies" }).label, "Dependencies");
});

test("describeCheck matches the CLI's own describe_check, one line per check kind", () => {
  assert.equal(describeCheck({ check: "knowledge" }), "knowledge: default tag");
  assert.equal(describeCheck({ check: "knowledge", tag: "x" }), "knowledge: tag `x`");
  assert.equal(describeCheck({ check: "attestation" }), "attestation");
  assert.equal(describeCheck({ check: "task", task: "sbom-export", max_age: "30d" }), "task sbom-export (max_age 30d)");
  assert.equal(describeCheck({ check: "task", task: "sbom-export" }), "task sbom-export");
  assert.equal(describeCheck({ check: "gate", dataset: "d", case: "c", max_age: "7d" }), "gate d/c (max_age 7d)");
  assert.equal(describeCheck({ check: "roles", forbid: ["knowledge.write"] }), "roles: forbid knowledge.write");
  assert.equal(describeCheck({ check: "sandbox" }), "sandbox");
  assert.equal(describeCheck({ check: "secrets" }), "secrets");
  assert.equal(describeCheck({ check: "secrets", absent: ["anthropic", "scope_env"] }), "secrets: absent anthropic, scope_env");
  assert.equal(describeCheck({ check: "daemon", fact: "power_assertion" }), "daemon: power_assertion");
  assert.equal(
    describeCheck({ check: "dependencies", sbom_max_age: "30d", built_sbom: true, max_open: { critical: 0, high: 1 }, exploited_open: 0 }),
    "dependencies: SBOM max_age 30d, built SBOM required, critical <= 0, high <= 1, exploited <= 0",
  );
  assert.equal(
    describeCheck({ check: "attested", category: "feature", step: "tests", max_age: "1w" }),
    "attested: feature/tests (max_age 1w)",
  );
  // #278
  assert.equal(
    describeCheck({ check: "metric", metric: "reported.finance.beleg_coverage", above: 0.98, max_age: "35d" }),
    "metric: reported.finance.beleg_coverage >= 0.98 (max_age 35d)",
  );
  assert.equal(describeCheck({ check: "metric", metric: "fail_rate", below: 0.05 }), "metric: fail_rate <= 0.05");
});

test("looksLikeExpiry accepts policy::Duration's grammar and the two absolute forms, softly", () => {
  assert.equal(looksLikeExpiry("30d"), true);
  assert.equal(looksLikeExpiry("12w"), true);
  assert.equal(looksLikeExpiry("6h"), true);
  assert.equal(looksLikeExpiry("2027-01-01"), true);
  assert.equal(looksLikeExpiry("2027-01-01T00:00:00Z"), true);
  assert.equal(looksLikeExpiry(""), false);
  assert.equal(looksLikeExpiry("soon"), false);
});

test("canRemediate is true only for open and stale", () => {
  assert.equal(canRemediate("open"), true);
  assert.equal(canRemediate("stale"), true);
  assert.equal(canRemediate("satisfied"), false);
  assert.equal(canRemediate("attested"), false);
  assert.equal(canRemediate("not_applicable"), false);
});

test("remediateBody is the plain {control, scope} pair", () => {
  assert.deepEqual(remediateBody("cra/annex-i-2-1", "demo"), { control: "cra/annex-i-2-1", scope: "demo" });
});

test("remediateAction links an open task instead of offering Create task, and offers nothing without a gap", () => {
  assert.deepEqual(remediateAction("open", "task-1"), { kind: "open", task: "task-1" });
  assert.deepEqual(remediateAction("stale", "task-1"), { kind: "open", task: "task-1" });
  assert.deepEqual(remediateAction("open", null), { kind: "create" });
  assert.deepEqual(remediateAction("stale", undefined), { kind: "create" });
  // No gap, no action -- even if a task somehow still carries the label.
  assert.equal(remediateAction("satisfied", "task-1"), null);
  assert.equal(remediateAction("attested", null), null);
  assert.equal(remediateAction("not_applicable", null), null);
});

test("taskHref is refLinks' own task link, so the two cannot drift apart", () => {
  assert.equal(taskHref("demo", "task-1"), refLinks("demo", [{ kind: "task", id: "task-1" }])[0].href);
  assert.equal(taskHref("demo", "task-1"), "#demo/tasks/task/task-1");
});

test("refLinks opens the task modal for a lone task ref", () => {
  const links = refLinks("demo", [{ kind: "task", id: "task-1" }]);
  // No `/proc/` level segment: `routeHref` only inserts one once `initRail`
  // has told `scopes.js` which level owns which page (`levelForPage`),
  // which nothing in this Node test ever calls -- the same reason
  // `closingLinks`'s own tests above match `href` with a regex instead of
  // asserting the exact string.
  assert.deepEqual(links, [{ kind: "task", id: "task-1", label: "Task", href: "#demo/tasks/task/task-1" }]);
});

test("refLinks pairs a run ref with the sole task ref in the same list", () => {
  const links = refLinks("demo", [
    { kind: "task", id: "task-1" },
    { kind: "run", id: "run-1" },
  ]);
  assert.deepEqual(links, [
    { kind: "task", id: "task-1", label: "Task", href: "#demo/tasks/task/task-1" },
    { kind: "run", id: "run-1", label: "Run", href: "#demo/tasks/task/task-1/run-1" },
  ]);
});

test("refLinks drops a run ref when more than one task ref makes the pairing ambiguous", () => {
  const links = refLinks("demo", [
    { kind: "task", id: "task-1" },
    { kind: "task", id: "task-2" },
    { kind: "run", id: "run-1" },
  ]);
  assert.deepEqual(
    links.map((l) => l.kind),
    ["task", "task"],
    "both tasks still get a link; the ambiguous run does not",
  );
});

test("refLinks deep-links a bench_run and sends workflow_run to the Workflows view", () => {
  const links = refLinks("demo", [
    { kind: "bench_run", id: "bench-1" },
    { kind: "workflow_run", id: "wfrun-1" },
  ]);
  assert.deepEqual(links, [
    { kind: "bench_run", id: "bench-1", label: "Bench run", href: "#demo/benchmarks/runs/bench-1" },
    { kind: "workflow_run", id: "wfrun-1", label: "Workflow run", href: "#demo/workflows" },
  ]);
});

test("refLinks never links an attestation ref -- the modal's own table already shows it", () => {
  assert.deepEqual(refLinks("demo", [{ kind: "attestation", id: "att-1" }]), []);
});

// ------------------------------------------------------ reporting clock

test("attestBody refuses empty evidence or expiry with a sentence, and drops an empty note", () => {
  assert.throws(() => attestBody("cra/annex-i-2-1", "demo", { evidence: "", expires: "30d" }), /Evidence/);
  assert.throws(() => attestBody("cra/annex-i-2-1", "demo", { evidence: "x", expires: " " }), /Expiry/);
  assert.deepEqual(attestBody("cra/annex-i-2-1", "demo", { evidence: " https://x ", expires: "30d", note: "  " }), {
    control: "cra/annex-i-2-1",
    scope: "demo",
    evidence: "https://x",
    expires: "30d",
  });
  assert.deepEqual(attestBody("cra/annex-i-2-1", "demo", { evidence: "x", expires: "30d", note: " published " }), {
    control: "cra/annex-i-2-1",
    scope: "demo",
    evidence: "x",
    expires: "30d",
    note: "published",
  });
});

// #390: the shape `FrameworkApplicability` serializes to -- `no_policy`
// skipped when empty, exactly as serde does.
test("applicabilityRule ports FrameworkApplicability::describe word for word", () => {
  assert.equal(
    applicabilityRule({ framework: "cra", covers: ["irrlicht", "factory"], no_policy: ["projects"] }),
    "policy at irrlicht, factory; no policy at projects",
  );
  assert.equal(applicabilityRule({ framework: "cra", covers: ["company"] }), "policy at company");
});

test("applicabilityRows draws nothing for one owning scope alone, then names every framework", () => {
  const alone = { applicability: [{ framework: "cra", covers: ["company"] }] };
  assert.deepEqual(applicabilityRows(alone), []);
  assert.deepEqual(applicabilityRows({}), []);
  const report = {
    catalogues: [{ framework: "cra", title: "Cyber Resilience Act", kind: "regulation", controls: 3 }],
    applicability: [
      { framework: "cra", covers: ["irrlicht", "factory"], no_policy: ["projects"] },
      { framework: "dsgvo", covers: ["finance"] },
    ],
  };
  assert.deepEqual(applicabilityRows(report), [
    {
      framework: "cra",
      title: "Cyber Resilience Act",
      rule: "policy at irrlicht, factory; no policy at projects",
      covers: ["irrlicht", "factory"],
      noPolicy: ["projects"],
    },
    { framework: "dsgvo", title: "dsgvo", rule: "policy at finance", covers: ["finance"], noPolicy: [] },
  ]);
  assert.equal(findingLabel("legacy_policies"), "A policies: block Factory no longer reads");
  assert.equal(findingLabel("unknown_scope"), "unknown_scope", "a kind this build no longer has falls back to its raw spelling");
});

// ------------------------------------------------------- the list and detail

/// Two scopes under `projects`: alpha with a CRA policy, beta with CRA and
/// DSGVO, the second of which has picked nothing yet -- only unselected
/// template controls name it.
const subtree = {
  scope: "projects",
  rows: [
    {
      scope: "beta",
      statuses: [
        { control: "cra/annex-i-2-1", title: "SBOM", kind: "regulation", status: "satisfied", reasons: ["attestation: ok"] },
        { control: "cra/annex-i-2-4", title: "Updates", kind: "regulation", status: "not_applicable", reasons: ["marked not applicable at beta: nothing ships"] },
      ],
      rollup: [
        {
          framework: "cra",
          counts: { satisfied: 1, attested: 0, stale: 0, open: 0, not_applicable: 1 },
          best_practice: { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 },
          compliant: true,
        },
      ],
      not_selected: [
        { control: "dsgvo/art-5", title: "Principles" },
        { control: "cra/annex-i-2-5", title: "Disclosure policy" },
      ],
    },
    {
      scope: "alpha",
      statuses: [
        { control: "cra/annex-i-2-1", title: "SBOM", kind: "regulation", status: "open", reasons: ["task: no task named `sbom-export` in this scope"] },
        { control: "cra/annex-i-2-2", title: "Procedure", kind: "regulation", status: "stale", reasons: ["attestation: expired"] },
        { control: "cra/annex-i-1-2-d", title: "Access", kind: "regulation", status: "satisfied", reasons: [] },
        { control: "cra/house-1", title: "Pairing", kind: "best-practice", status: "open", reasons: [] },
      ],
      rollup: [
        {
          framework: "cra",
          counts: { satisfied: 1, attested: 0, stale: 1, open: 1, not_applicable: 0 },
          best_practice: { satisfied: 0, attested: 0, stale: 0, open: 1, not_applicable: 0 },
          compliant: false,
        },
      ],
      open_tasks: { "cra/annex-i-2-2": "task-7" },
    },
  ],
  rollup: [],
  not_applicable: [
    { control: "cra/annex-i-2-4", scope: "beta", rationale: "nothing ships" },
    { control: "cra/annex-i-2-4", scope: "alpha", rationale: "not this one" },
  ],
  findings: [],
  workflow_enforcement: [
    { workflow: "wf-1", name: "release", scope: "alpha", node: "publish", step: "review", kind: "review", required_by: ["cra/annex-i-2-1"] },
    { workflow: "wf-2", name: "deploy", scope: "beta", node: "ship", step: "gate", kind: "gate", required_by: ["iso27001/a-8-8"] },
  ],
  catalogues: [
    { framework: "cra", title: "Cyber Resilience Act", kind: "regulation", controls: 6 },
    { framework: "dsgvo", title: "DSGVO", kind: "regulation", controls: 0 },
  ],
  templates: [
    { template: "cra", title: "Cyber Resilience Act", kind: "regulation", controls: 12, used_by: ["alpha", "beta"] },
    { template: "iso27001", title: "ISO 27001", kind: "standard", controls: 20 },
  ],
};

test("frameworkOf reads ControlRef's own framework/id spelling", () => {
  assert.equal(frameworkOf("cra/annex-i-2-1"), "cra");
  assert.equal(frameworkOf("finance"), "finance");
});

test("policyRows is one entry per (scope, framework), a framework named only by unselected controls included", () => {
  const rows = policyRows(subtree);
  assert.deepEqual(
    rows.map((r) => [r.scope, r.framework, r.verdict, r.notSelected]),
    [
      ["alpha", "cra", "not_compliant", 0],
      ["beta", "cra", "compliant", 1],
      ["beta", "dsgvo", "not_counted", 1],
    ],
    "sorted by scope, then title; a policy that picked nothing is not counted, never compliant",
  );
  assert.equal(rows[0].title, "Cyber Resilience Act");
  assert.equal(rows[0].kind, "regulation");
  assert.equal(rows[0].countedTotal, 3);
  assert.equal(rows[0].bestPracticeTotal, 1);
  assert.deepEqual(rows[2].counts, { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 });
});

test("policyRows puts the selected scope's own policies first", () => {
  assert.deepEqual(policyRows(subtree, "beta").map((r) => r.scope), ["beta", "beta", "alpha"]);
});

test("a policy of best practice only is not counted, whatever its open controls", () => {
  const onlyBestPractice = {
    rows: [{
      scope: "root",
      statuses: [],
      rollup: [{
        framework: "house",
        counts: { satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 },
        best_practice: { satisfied: 0, attested: 0, stale: 0, open: 1, not_applicable: 0 },
        compliant: true,
      }],
    }],
  };
  assert.equal(policyRows(onlyBestPractice)[0].verdict, "not_counted");
});

test("countParts keeps the non-zero counts, gaps first", () => {
  assert.deepEqual(
    countParts({ satisfied: 2, attested: 0, stale: 1, open: 3, not_applicable: 1 }),
    [
      { status: "open", count: 3 },
      { status: "stale", count: 1 },
      { status: "satisfied", count: 2 },
      { status: "not_applicable", count: 1 },
    ],
  );
  assert.deepEqual(countParts({ satisfied: 0, attested: 0, stale: 0, open: 0, not_applicable: 0 }), []);
});

test("policySummary names the scopes only when there is more than one", () => {
  assert.equal(policySummary(policyRows(subtree)), "3 policies in 2 scopes");
  assert.equal(policySummary(policyRows(subtree).slice(0, 1)), "1 policy");
  assert.equal(policySummary([]), "0 policies");
});

test("policyTail and readPolicyTail round-trip a policy, and a short tail names none", () => {
  assert.deepEqual(policyTail({ scope: "alpha", framework: "cra" }), ["alpha", "cra"]);
  assert.deepEqual(policyTail(null), []);
  assert.deepEqual(readPolicyTail(["alpha", "cra"]), { scope: "alpha", framework: "cra" });
  assert.equal(readPolicyTail(["alpha"]), null);
  assert.equal(readPolicyTail([]), null);
});

test("policyDetail lists one policy's controls, gaps first, with its open task and its own scope's rationale", () => {
  const alpha = policyDetail(subtree, "alpha", "cra");
  assert.deepEqual(alpha.controls.map((c) => [c.control, c.status]), [
    ["cra/annex-i-2-1", "open"],
    ["cra/house-1", "open"],
    ["cra/annex-i-2-2", "stale"],
    ["cra/annex-i-1-2-d", "satisfied"],
  ]);
  assert.equal(alpha.controls.find((c) => c.control === "cra/annex-i-2-2").openTask, "task-7");
  assert.equal(alpha.controls[0].openTask, null);
  assert.deepEqual(alpha.workflows.map((w) => w.name), ["release"], "a workflow in alpha requiring a CRA control");
  assert.deepEqual(alpha.notSelected, []);

  const beta = policyDetail(subtree, "beta", "cra");
  assert.equal(beta.controls.at(-1).rationale, "nothing ships", "beta's own rationale, never alpha's");
  assert.deepEqual(beta.notSelected, [{ control: "cra/annex-i-2-5", title: "Disclosure policy" }]);
  assert.deepEqual(beta.workflows, [], "deploy requires an iso27001 control, not one of this policy's");

  const dsgvo = policyDetail(subtree, "beta", "dsgvo");
  assert.deepEqual(dsgvo.controls, []);
  assert.deepEqual(dsgvo.notSelected.map((c) => c.control), ["dsgvo/art-5"]);
});

test("policyDetail is null for a policy the report does not hold", () => {
  assert.equal(policyDetail(subtree, "gamma", "cra"), null);
  assert.equal(policyDetail(subtree, "alpha", "dsgvo"), null);
});

test("unclaimedWorkflowEnforcement keeps what no listed policy requires", () => {
  assert.deepEqual(unclaimedWorkflowEnforcement(subtree).map((w) => w.name), ["deploy"]);
});

test("templateRows lists every template and the scopes picking from it", () => {
  assert.deepEqual(templateRows(subtree), [
    { template: "cra", title: "Cyber Resilience Act", kind: "regulation", controls: 12, usedBy: ["alpha", "beta"] },
    { template: "iso27001", title: "ISO 27001", kind: "standard", controls: 20, usedBy: [] },
  ]);
});

test("policyClockRows flattens a report to a task link and a finding to Dependencies, one row per deadline (#157/#170 phase 2)", () => {
  const clock = {
    now: "2026-09-24T12:00:00Z",
    items: [
      {
        item: { kind: "report", item: "task-1" },
        scope: "demo",
        awareness_at: "2026-09-20T12:00:00Z",
        reported_now: true,
        deadlines: [
          { deadline: "early_warning", due_at: "2026-09-21T12:00:00Z", state: "met", submission: { attestation: "a1", at: "2026-09-21T00:00:00Z", by: "owner" } },
          { deadline: "notification", due_at: "2026-09-23T12:00:00Z", state: "overdue", submission: null },
        ],
      },
      {
        item: { kind: "finding", scope: "demo", vulnerability: "CVE-2026-1234" },
        scope: "demo",
        awareness_at: "2026-09-23T12:00:00Z",
        reported_now: false,
        excluded: "not_affected",
        deadlines: [],
      },
    ],
  };
  const rows = policyClockRows(clock, "2026-09-24T12:00:00Z");
  assert.equal(rows.length, 3, "two deadlines for the report, one row for the excluded finding");

  const [met, overdue, excluded] = rows;
  assert.equal(met.href, "#demo/tasks/task/task-1", "a report opens its own task");
  assert.equal(met.itemText, "report task-1");
  assert.equal(met.state, "met");
  assert.equal(met.submission.by, "owner");

  assert.equal(overdue.key, "report:task-1:notification");
  assert.equal(overdue.state, "overdue");
  assert.equal(overdue.submission, null);

  assert.equal(excluded.href, "#demo/dependencies", "a finding has no task of its own");
  assert.equal(excluded.itemText, "CVE-2026-1234");
  assert.equal(excluded.excluded, "not_affected");
  assert.equal(excluded.label, null, "no deadline of its own to show");
  assert.match(met.text, /awaiting corrective-measure evidence/);
  clock.items[0].corrective_measure = { available_at: "2026-09-22T12:00:00Z", evidence: "fix" };
  clock.items[0].deadlines.push({ deadline: "final_report", due_at: "2026-10-06T12:00:00Z", state: "due", submission: null });
  const updated = policyClockRows(clock, clock.now);
  assert.equal(updated.length, 4);
  assert.equal(updated[2].label, "14-day final report");
  assert.equal(updated[2].state, "due");
  assert.doesNotMatch(updated[0].text, /awaiting corrective-measure evidence/);
});

test("policyClockRows degrades to [] with no clock, same as clockRows itself", () => {
  assert.deepEqual(policyClockRows(null, "2026-09-24T12:00:00Z"), []);
});

test("policyGroups counts compliant scopes per framework without inventing a verdict (#403)", () => {
  const rows = [
    { framework: "b", title: "B", kind: null, scope: "one", verdict: "compliant" },
    { framework: "a", title: "A", kind: null, scope: "one", verdict: "not_counted" },
    { framework: "b", title: "B", kind: null, scope: "two", verdict: "not_compliant" },
  ];
  const groups = policyGroups(rows);
  assert.deepEqual(groups.map((g) => g.framework), ["a", "b"]);
  assert.equal(groupSummary(groups[0]), "1 scope · 0 compliant · 1 not counted");
  assert.equal(groupSummary(groups[1]), "2 scopes · 1 compliant");
});
