import test from "node:test";
import assert from "node:assert/strict";

// Opening a workflow from the closed state must fit the canvas as it is once
// the editor is drawn (#403). The stand-in below lays out like the grid does:
// while the empty-state note is still there, the canvas is squeezed.
const elements = new Map();
function element(id) {
  const classes = new Set();
  const el = {
    id, style: {}, dataset: {}, hidden: false, disabled: false, value: "", textContent: "", innerHTML: "", title: "",
    classList: {
      add: (c) => classes.add(c), remove: (c) => classes.delete(c), contains: (c) => classes.has(c),
      toggle: (c, on = !classes.has(c)) => { if (on) classes.add(c); else classes.delete(c); return on; },
    },
    setAttribute() {}, removeAttribute() {}, addEventListener() {}, focus() {},
    querySelector: () => null, querySelectorAll: () => [],
  };
  if (id === "workflow-canvas") {
    const laidOut = () => $("workflow-empty").hidden;
    Object.defineProperties(el, {
      clientWidth: { get: () => (laidOut() ? 431 : 228) },
      clientHeight: { get: () => (laidOut() ? 488 : 260) },
    });
  }
  return el;
}
function $(id) {
  if (!elements.has(id)) elements.set(id, element(id));
  return elements.get(id);
}
globalThis.document = { addEventListener() {}, getElementById: $, querySelectorAll: () => [], querySelector: () => null, activeElement: null };
globalThis.CSS = { escape: String };

const node = (id, x, y) => ({ id, position: { x, y }, task: { title: id, instructions: "", scope: "shop" } });
const workflow = (id) => ({ id, name: id, scope: "shop", revision: 1, inputs: [], edges: [], nodes: [node("a", 0, 0), node("b", 600, 300)] });
globalThis.fetch = async (path) => ({
  ok: true, status: 200,
  json: async () => ({ status: "ok", data: path.includes("/runs") ? { runs: [] } : { workflows: [workflow("qa"), workflow("other")] } }),
});

const { loadWorkflows, wireWorkflows } = await import("../js/workflows.js");
const { fitView } = await import("../js/workflow-graph.js");

const transform = () => $("workflow-world").style.transform;
const fitted = (w, h) => { const v = fitView(workflow("qa").nodes, w, h); return `translate(${v.x}px,${v.y}px) scale(${v.zoom})`; };

test("an opened workflow is fitted to the laid-out canvas, and a chosen zoom is kept while it stays open (#403)", async () => {
  await loadWorkflows("qa");
  assert.equal(transform(), fitted(431, 488));
  assert.notEqual(transform(), fitted(228, 260));
  assert.equal($("workflow-world").style.visibility, "", "shown once fitted");

  wireWorkflows();
  $("workflow-canvas").onwheel({ preventDefault() {}, deltaY: -1 });
  const chosen = transform();
  assert.notEqual(chosen, fitted(431, 488));
  await loadWorkflows("qa");
  assert.equal(transform(), chosen, "re-opening the open workflow keeps the person's zoom");

  await loadWorkflows("other");
  assert.equal(transform(), fitted(431, 488), "another workflow is fitted again");
});
