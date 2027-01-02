import test from "node:test";
import assert from "node:assert/strict";

import { state } from "../js/core.js";
import { loadMetrics, consumerList, consumersHtml } from "../js/metrics.js";

const IDS = ["metrics-note", "metrics-error", "metrics-rows", "metrics-empty", "metrics-count", "metrics-findings"];

function fakeDom() {
  const elements = Object.fromEntries(
    IDS.map((id) => [id, { textContent: "", hidden: false, innerHTML: "", querySelectorAll: () => [] }]),
  );
  globalThis.document = { getElementById: (id) => elements[id] || null };
  return elements;
}

function answer(data) {
  return async (path) => {
    answer.asked = path;
    return { status: 200, statusText: "OK", json: async () => ({ status: "ok", data }) };
  };
}

test("loadMetrics asks for the selected scope's listing and draws one row per metric, with source and consumers", async () => {
  const elements = fakeDom();
  globalThis.fetch = answer({
    kind: "metrics",
    values: [{ id: "reported.finance.bookings_without_beleg", value: 2, as_of: "2026-10-20T09:00:00Z" }],
    registry: [{ id: "reported.finance.bookings_without_beleg", title: "Bookings without Beleg", unit: "count", better: "lower" }],
    rows: [
      {
        id: "reported.finance.bookings_without_beleg",
        source: { kind: "service", source: "finance", scope: "finance", service: "fava", endpoint: "127.0.0.1:8793", path: "/m", url: "http://127.0.0.1:8793/m" },
        freshness: "fresh",
        max_age: "1w",
        consumers: [{ kind: "policy", id: "gobd/belegprinzip", scope: "finance", status: "not_met", below: 0 }],
      },
    ],
    findings: [{ kind: "no_loopback_endpoint", subject: "other/src", detail: "no loopback endpoint" }],
  });
  try {
    state.scope = "finance";
    await loadMetrics();
    assert.equal(answer.asked, "/api/metrics?scope=finance");
    const html = elements["metrics-rows"].innerHTML;
    assert.match(html, /Bookings without Beleg/);
    assert.match(html, /service · fava/);
    assert.match(html, /data-dep-service="fava"/);
    assert.match(html, /data-layer="[^"]*metric[^"]*reported\.finance/, "the row opens the metric");
    assert.match(consumerList({ consumers: [{ kind: "policy", id: "gobd/belegprinzip", scope: "finance", status: "not_met" }] }), /control gobd\/belegprinzip @ finance/);
    assert.match(html, /s-not_met/);
    assert.equal(elements["metrics-count"].textContent, "1 metric");
    assert.equal(elements["metrics-empty"].hidden, true);
    assert.equal(elements["metrics-error"].hidden, true);
    assert.match(elements["metrics-findings"].innerHTML, /no loopback endpoint/);
  } finally {
    delete globalThis.fetch;
    delete globalThis.document;
    state.scope = null;
  }
});

test("Used by names each reader in the list, linked to its control, and the rest open the metric", () => {
  const policy = (id, status) => ({ kind: "policy", id, scope: "shop", status, below: 0 });
  const row = { id: "reported.shop.vulns", consumers: [policy("cra/updates", "met"), policy("cra/no-known", "not_met")] };
  const html = consumersHtml(row);
  assert.match(html, />cra\/no-known<.*>cra\/updates</s, "both by name, the open one first");
  assert.match(html, /policy\/shop\/cra\/no-known"/, "a link to that control");
  assert.match(html, /control · shop/);
  assert.doesNotMatch(html, /more</);
  const many = consumersHtml({ ...row, consumers: [...row.consumers, policy("a/b", "met"), policy("<i>/c", "met"), policy("d/e", "met")] });
  assert.match(many, /metric\/reported\.shop\.vulns"[^>]*>2 more</);
  assert.doesNotMatch(consumersHtml({ id: "x", consumers: [policy("<i>/c", "met")] }), /<i>/);
});

test("a row says what it measures and where the number comes from, escaped", async () => {
  const elements = fakeDom();
  globalThis.fetch = answer({
    kind: "metrics",
    values: [{ id: "reported.shop.vulns", value: 3, as_of: "2026-12-22T09:00:00Z" }],
    registry: [{ id: "reported.shop.vulns", title: "Known vulnerabilities", description: "Counts <advisories> once.", source: "OSV database", unit: "count", better: "lower" }],
    rows: [{ id: "reported.shop.vulns", source: { kind: "file", source: "shop", scope: "shop", path: "/inst/shop/metrics.json" }, freshness: "fresh", consumers: [] }],
  });
  try {
    state.scope = "shop";
    await loadMetrics();
    const html = elements["metrics-rows"].innerHTML;
    assert.match(html, /Counts &lt;advisories&gt; once\./);
    assert.match(html, /OSV database<\/div>.*via file · shop/s, "the origin first, the file that carries it second");
    assert.match(html, /title="\/inst\/shop\/metrics\.json"/);
  } finally {
    delete globalThis.fetch;
    delete globalThis.document;
    state.scope = null;
  }
});

test("with every scope selected and no root scope, nothing is asked and the note says to select one", async () => {
  const elements = fakeDom();
  let asked = false;
  globalThis.fetch = async () => { asked = true; return { json: async () => null }; };
  try {
    state.scope = null;
    state.scopes = [{ name: "finance", path: "/inst/projects/finance" }];
    state.root = "/inst";
    await loadMetrics();
    assert.equal(asked, false);
    assert.match(elements["metrics-note"].textContent, /Select one scope/);
    assert.equal(elements["metrics-rows"].innerHTML, "");
  } finally {
    delete globalThis.fetch;
    delete globalThis.document;
    state.scopes = [];
    state.root = "";
  }
});

test("a failed read shows the daemon's message and draws nothing", async () => {
  const elements = fakeDom();
  globalThis.fetch = async () => ({ status: 404, statusText: "Not Found", json: async () => ({ status: "error", message: "no such scope: gone" }) });
  try {
    state.scope = "gone";
    await loadMetrics();
    assert.equal(elements["metrics-error"].hidden, false);
    assert.match(elements["metrics-error"].textContent, /no such scope/);
    assert.equal(elements["metrics-rows"].innerHTML, "");
    assert.equal(elements["metrics-empty"].hidden, true);
  } finally {
    delete globalThis.fetch;
    delete globalThis.document;
    state.scope = null;
  }
});

test("a metric nothing reads is the scope's own only where the scope declared it", () => {
  assert.match(consumersHtml({ source: { kind: "built_in" }, consumers: [] }), />nothing reads it yet</);
  assert.match(consumerList({ source: { kind: "built_in" }, consumers: [] }), />Nothing reads it yet\.</);
  assert.match(consumersHtml({ source: { kind: "file" }, consumers: [] }), />declared by the scope; nothing reads it yet</);
});
