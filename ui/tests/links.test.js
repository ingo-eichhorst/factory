// The addresses of the detail overlays and what counts as a GitHub
// reference (#415).
import test from "node:test";
import assert from "node:assert/strict";
import {
  agentLayer, githubRepo, pickTab, readAgentLayer, readTaskLayer, splitRefs, taskLayer,
} from "../js/ui-model.js";

test("an agent's address keeps its name, whatever it holds", () => {
  for (const name of ["Night Builder", "x/y#2", "v1.2", "100%"]) {
    const layer = agentLayer("shop", name, "terminal", 2);
    const hash = layer.map(encodeURIComponent).join("/");
    const [, ...args] = hash.split("/").map(decodeURIComponent);
    assert.deepEqual(readAgentLayer(args), { scope: "shop", name, tab: "terminal", instance: 2 });
  }
  assert.deepEqual(agentLayer("shop", "a", "now"), ["agent", "shop", "a"]);
});

test("a task's old addresses read as they did", () => {
  assert.deepEqual(readTaskLayer(["t1"]), { id: "t1", run: null, tab: "overview" });
  assert.deepEqual(readTaskLayer(["t1", "r1"]), { id: "t1", run: "r1", tab: "overview" });
  assert.deepEqual(readTaskLayer(["t1", "r1", "journal"]), { id: "t1", run: "r1", tab: "journal" });
  assert.deepEqual(taskLayer("t1", "r1", "overview"), ["task", "t1", "r1"]);
});

test("only the owner and the repository are taken from a remote", () => {
  assert.equal(githubRepo("https://someone:secret@github.com/acme/ledger.git"), "acme/ledger");
  assert.equal(githubRepo("git@github.com:acme/ledger.git"), "acme/ledger");
  assert.equal(githubRepo("https://example.com/acme/ledger.git"), null);
});

test("a reference is linked only when its repository is known", () => {
  const context = { scope: "shop", scopeNames: ["shop", "tide"], repos: new Map([["shop", "acme/shop"]]) };
  const hrefs = (text) => splitRefs(text, context).map((p) => p.href).filter(Boolean);
  assert.deepEqual(hrefs("see PR #44, acme/ledger#7 and https://github.com/a/b/pull/3."), [
    "https://github.com/acme/shop/issues/44",
    "https://github.com/acme/ledger/issues/7",
    "https://github.com/a/b/pull/3",
  ]);
  assert.deepEqual(hrefs("tide PR #9 has no known repository"), []);
});

test("an unknown tab falls back to the first", () => {
  const tabs = [{ id: "up" }, { id: "all" }];
  assert.equal(pickTab(tabs, "all"), "all");
  assert.equal(pickTab(tabs, "gone"), "up");
});
