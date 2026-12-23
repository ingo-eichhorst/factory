//! L5 Improvement, tab 2: a live view over the knowledge vault Factory keeps
//! at `<root>/.factory/knowledge/`. Nothing here writes a page, and no page's
//! text or document's bytes ever reach this file -- the browser gets titles,
//! tags, links and file metadata, the same promise `knowledge.rs` keeps on
//! the wire. `loadKnowledge` fetches `/api/knowledge` into `state.knowledge`
//! (or `state.knowledgeError`, never both) on every show, the same
//! one-answer-two-notes shape `sandboxes.js` uses for L2. "Add documents" is
//! the one write path this page has, and it only ever copies a file in.
//!
//! The graph's layout, its local-graph neighbourhood, its filter rules and
//! its hash-tail id encoding are all pure functions imported from
//! `knowledge-graph.js`, which never touches `document` -- see that file's
//! own doc comment, and `ui/tests/improvement.test.js`, which exercises them
//! with no DOM at all.

import { pageDetail } from "./detail.js";
import { closeModal } from "./modal.js";
import { $, api, esc, state } from "./core.js";
import { hasSubScopes, layerHrefIn, parentScope, routeHref, writeHash } from "./scopes.js";
import {
  layoutGraph,
  nodeRadius,
  neighborhood,
  connectedNodeIds,
  isNodeDimmed,
  areaColorTokens,
  shouldShowAllLabels,
  unitsPerPixel,
  viewBoxPoint,
  zoomAt,
  panBy,
  nodeTail,
  readNodeTail,
  encodeToolbarFlags,
  decodeToolbarFlags,
  knowledgeSearchUrl,
  knowledgeUrl,
  visibleLabels,
} from "./knowledge-graph.js";
import { pageHelp, applyFilters, filterField, layerLink, onMore, pageTabs, paged, scopeLink, setHtml } from "./ui.js";

// Plain text, escaped where it is put into the page's help below.
const INDEX_NOTE = (root) =>
  `Factory adds files to ${root || "this vault"} only when you add or import them, and never edits or deletes ` +
  "one. The browser sees titles, tags, links and file metadata, never a page's text or a document's contents.";

const SCOPE_NOTE =
  "Every page and document belongs to a scope: the one its frontmatter names, else the one whose folder it " +
  "lies in, else, for a document, the one scope that uses it, else the instance root. A scope shows what it " +
  "and its sub-scopes own; its search also reads what the scopes above it own, never a sibling's.";

// ------------------------------------------------------------------- state
//
// Module state, not `state.knowledge` itself: these are facts about what
// this view is showing right now, not about the last fetch -- the same
// reason `workflows.js` keeps `current`/`selectedNode` of its own.

/// The id of the page, `tag:<name>`, document path or gap target shown in
/// the inspector, or `null` for none.
let selected = null;
/// Whether the reader chose `selected`, rather than the page's own default.
let picked = false;
/// The node the pointer or keyboard focus is currently over, for the
/// neighbour-highlight -- separate from `selected`, which persists.
let hovered = null;
/// What the graph was last built from -- the payload it was drawn for, and
/// every piece of toolbar state that changes which nodes are eligible to
/// draw at all. Compared field by field in `needsRebuild` so a plain
/// selection change (which never removes or adds a node, outside local-graph
/// mode) only updates highlighting rather than tearing the SVG down and
/// stealing focus from a keyboard user mid-selection.
let graphBuiltFor = null;
/// The node list and edge list the graph was last actually drawn with --
/// kept so hovering or searching can look a node's label and neighbours up
/// without recomputing either from the payload on every pointer move.
let currentNodes = new Map();
let currentEdges = [];

const toolbar = { tags: true, documents: true, orphans: true, gaps: true, local: false, depth: 2, sub: true };
let search = "";
/// The last provider search asked from the form above the graph: what was
/// asked, and either the answer (`provider`, `vault`, `hits`) or the error.
/// `null` when nothing has been asked, or it was cleared.
let asked = null;
const view = { scale: 1, tx: 0, ty: 0 };
let dragging = null;
let wired = false;

// ------------------------------------------------------------------- scopes

/// What `state.knowledge` answers (`loaded`), what was last asked (`asking`)
/// and the number of that fetch: only the newest may be drawn.
let loaded = null;
let asking = null;
let inflight = null;
let fetches = 0;

const ownOnly = () => state.scope !== null && !toolbar.sub && hasSubScopes(state.scope);
const viewUrl = () => knowledgeUrl(state.scope, ownOnly());

/// The answer for what is selected now, never one for another selection.
function shownData() {
  if (loaded !== null && loaded !== viewUrl()) return null;
  return state.knowledge;
}

/// Whether more than one scope is in view, which is when a list says whose
/// each row is.
function manyScopes() {
  if (state.scope === null) return (state.scopes || []).length > 1;
  return toolbar.sub && hasSubScopes(state.scope);
}

const outsideOf = (data, id) => (data?.outside || []).find((o) => o.id === id);

/// A page or document another scope holds: a link that opens it there, and
/// the scope by name.
function outsideLink(item, label) {
  const href = layerHrefIn(item.scope ?? null, ["knowledge", item.id]);
  const where = item.scope ? `in ${scopeLink(item.scope)}` : "in no scope";
  return `<a class="ref" href="${esc(href)}">${esc(label)}</a> <span class="sub">${where}</span>`;
}

const scopeCell = (name) => (name ? scopeLink(name) : "—");

// ----------------------------------------------------------------- hash tail
//
// The toolbar's state and the selection share the tail: `knowledgeTail`
// writes the toggles first (see `encodeToolbarFlags` in knowledge-graph.js),
// then the selection's own segments. A tail whose first segment does not
// match the flags shape (an old link, or none written yet) is read as no
// flags at all -- every toggle keeps its default, and the whole tail is the
// selection instead.

/// The page's sections; the search stays above them (#415).
export const knowledgeTabs = pageTabs(["graph", "pages", "tags", "documents", "gaps", "findings"], "Knowledge");

/// `at/…` is what the graph has selected. A bare node is how a page, tag,
/// document or gap was linked to before details opened over the page, so such
/// a link still opens it.
export function knowledgeTail() {
  const node = picked ? nodeTail(selected) : [];
  return [encodeToolbarFlags(toolbar), ...(node.length ? ["at", ...node] : [])];
}

export function readKnowledgeTail(segments) {
  let rest = segments || [];
  const decoded = decodeToolbarFlags(rest[0]);
  if (decoded) {
    Object.assign(toolbar, decoded);
    rest = rest.slice(1);
  }
  const inGraph = rest[0] === "at";
  const node = readNodeTail(inGraph ? rest.slice(1) : rest);
  if (inGraph) {
    selected = node;
    picked = !!node;
  } else if (node) {
    selected = node;
    queueMicrotask(() => knowledgeOverlay.show(node));
  }
  renderKnowledge();
}

// ------------------------------------------------------------- graph building

function fileNameOf(path) {
  const i = String(path).lastIndexOf("/");
  return i < 0 ? path : path.slice(i + 1);
}

function areaOf(pageId) {
  const i = pageId.indexOf("/");
  return i < 0 ? "" : pageId.slice(0, i);
}

/// Every node the payload could draw, before the toolbar's toggles narrow
/// it -- a page for every page, and a tag/document/gap node only when its
/// toggle is on. The Orphans toggle is not applied here: it is decided by
/// `activeGraph` below, from the edges actually drawn, not from a node's
/// kind or its own fields (see `connectedNodeIds` in knowledge-graph.js).
function buildNodes(data) {
  const areaTokens = areaColorTokens((data.pages || []).map((p) => areaOf(p.id)));
  const nodes = [];
  for (const p of data.pages || []) {
    const area = areaOf(p.id);
    nodes.push({
      id: p.id,
      kind: "page",
      label: p.title,
      r: nodeRadius((p.backlinks || []).length),
      area,
      areaToken: areaTokens.get(area) || null,
    });
  }
  if (toolbar.tags) {
    for (const t of data.tags || []) nodes.push({ id: `tag:${t.name}`, kind: "tag", label: `#${t.name}`, r: 9 });
  }
  if (toolbar.documents) {
    for (const d of data.documents || []) {
      nodes.push({ id: d.id, kind: "document", label: fileNameOf(d.id), r: 9 });
    }
  }
  if (toolbar.gaps) {
    for (const g of data.gaps || []) nodes.push({ id: g.target, kind: "gap", label: g.target, r: 9 });
  }
  return nodes;
}

/// Every edge the payload names -- page to page, page to tag, page to
/// document, page to gap -- regardless of the toolbar. `layoutGraph` and
/// the renderer both only ever draw an edge whose two ends are both in the
/// node list they were given, so an edge into a toggled-off kind simply
/// never appears without this list needing to know about toggles at all.
function buildEdges(data) {
  const edges = [];
  for (const p of data.pages || []) {
    for (const t of p.links || []) edges.push([p.id, t, false]);
    for (const t of p.gaps || []) edges.push([p.id, t, true]);
    for (const t of p.tags || []) edges.push([p.id, `tag:${t}`, false]);
    for (const d of p.documents || []) edges.push([p.id, d, false]);
  }
  return edges;
}

/// The node and edge lists actually eligible to draw right now: every node
/// the kind toggles keep, then narrowed by Orphans (a node left with no
/// neighbour once the kind toggles already ran is what that toggle hides --
/// see `connectedNodeIds`), then further narrowed to the selected node's
/// neighbourhood when local-graph mode is on.
function activeGraph(data) {
  let nodes = buildNodes(data);
  const edges = buildEdges(data);
  if (!toolbar.orphans) {
    const connected = connectedNodeIds(
      nodes.map((n) => n.id),
      edges.map(([a, b]) => [a, b]),
    );
    nodes = nodes.filter((n) => connected.has(n.id));
  }
  if (!toolbar.local || !selected) return { nodes, edges };
  const scope = neighborhood(
    selected,
    edges.map(([a, b]) => [a, b]),
    toolbar.depth,
  );
  return { nodes: nodes.filter((n) => scope.has(n.id)), edges };
}

function needsRebuild(data) {
  const b = graphBuiltFor;
  if (!b || b.data !== data) return true;
  if (b.tags !== toolbar.tags || b.documents !== toolbar.documents) return true;
  if (b.orphans !== toolbar.orphans || b.gaps !== toolbar.gaps) return true;
  if (b.local !== toolbar.local || b.depth !== toolbar.depth) return true;
  if (toolbar.local && b.selected !== selected) return true;
  return false;
}

// -------------------------------------------------------------------- draw

function truncateLabel(s, max = 20) {
  const str = String(s ?? "");
  return str.length > max ? `${str.slice(0, max - 1)}…` : str;
}

/// A ring drawn behind every node's own shape, invisible until `.know-node`
/// carries `.selected` (see app.css) -- a fill/stroke recolour alone is not
/// reliably distinct on a tag/document/gap node (`.know-node.selected`'s
/// colours apply to any shape, but with dimming no longer marking everything
/// *else* around the selection, that recolour is the only cue left, and it
/// has to work regardless of the node's own kind or area colour).
function selectionRing(r) {
  return `<circle class="know-select-ring" r="${r + 5}"></circle>`;
}

function shapeFor(n) {
  const r = n.r;
  const ring = selectionRing(r);
  if (n.kind === "tag") return `${ring}<polygon points="0,${-r} ${r},0 0,${r} ${-r},0"></polygon>`;
  if (n.kind === "document") return `${ring}<rect x="${-r}" y="${-r}" width="${2 * r}" height="${2 * r}" rx="2"></rect>`;
  return `${ring}<circle r="${r}"></circle>`; // page and gap are both circles
}

function ariaLabelFor(n) {
  switch (n.kind) {
    case "tag":
      return `Tag: ${n.label}`;
    case "document":
      return `Document: ${n.label}`;
    case "gap":
      return `Gap: ${n.label}, linked but never written`;
    default:
      return `Page: ${n.label}`;
  }
}

function styleFor(n) {
  if (n.kind !== "page" || !n.areaToken) return "";
  return ` style="--node-fill: var(${n.areaToken}); --node-stroke: var(${n.areaToken});"`;
}

function buildGraphSvg(data) {
  const svg = $("knowledge-graph");
  if (!svg) return;
  const { nodes, edges } = activeGraph(data);
  const width = 640;
  const height = 420;
  const pos = layoutGraph(
    nodes.map((n) => ({ id: n.id, r: n.r })),
    edges.map(([a, b]) => [a, b]),
    { width, height },
  );
  currentNodes = new Map(nodes.map((n) => [n.id, n]));
  currentEdges = edges.filter(([a, b]) => pos[a] && pos[b]);

  const edgeSvg = currentEdges
    .map(([a, b, dashed]) => {
      const pa = pos[a];
      const pb = pos[b];
      return `<line class="know-edge${dashed ? " gap" : ""}" data-from="${esc(a)}" data-to="${esc(b)}"
        x1="${pa.x.toFixed(1)}" y1="${pa.y.toFixed(1)}" x2="${pb.x.toFixed(1)}" y2="${pb.y.toFixed(1)}"></line>`;
    })
    .join("");

  const ids = Object.keys(pos);
  const nodeSvg = ids
    .map((id) => {
      const n = currentNodes.get(id);
      const p = pos[id];
      return `<g class="know-node ${n.kind}" data-id="${esc(id)}" tabindex="0" role="button"
          aria-label="${esc(ariaLabelFor(n))}" transform="translate(${p.x.toFixed(1)},${p.y.toFixed(1)})"${styleFor(n)}>
        ${shapeFor(n)}
      </g>`;
    })
    .join("");

  // Labels are their own layer, drawn last so a dashed edge crossing a node
  // or a neighbouring node's circle can never paint over a label. Each also
  // carries a halo (`.know-label` in app.css) for the same reason where a
  // label still crosses an edge that runs behind it.
  const labelSvg = ids
    .map((id) => {
      const n = currentNodes.get(id);
      const p = pos[id];
      return `<text class="know-label" data-id="${esc(id)}"
          x="${p.x.toFixed(1)}" y="${(p.y + n.r + 12).toFixed(1)}" data-y="${p.y.toFixed(1)}" text-anchor="middle">${esc(truncateLabel(n.label))}</text>`;
    })
    .join("");

  svg.innerHTML =
    `<g class="know-view">` +
    `<g class="know-edges">${edgeSvg}</g><g class="know-nodes">${nodeSvg}</g><g class="know-labels">${labelSvg}</g>` +
    `</g>`;
  applyViewTransform();
  for (const g of svg.querySelectorAll(".know-node")) {
    g.onclick = () => selectNode(g.dataset.id);
    g.onkeydown = (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault(); // " " scrolls the page otherwise -- the node is not a link
        selectNode(g.dataset.id);
      }
    };
    g.onmouseenter = () => setHovered(g.dataset.id);
    g.onmouseleave = () => setHovered(null);
    g.onfocus = () => setHovered(g.dataset.id);
    g.onblur = () => setHovered(null);
  }
  updateGraphHighlight();
}

function setHovered(id) {
  if (hovered === id) return;
  hovered = id;
  updateGraphHighlight();
}

/// Selection, hover-neighbour highlighting, label visibility and the
/// search dim, all in one pass over the graph that is already on screen --
/// called after every rebuild, and on its own whenever only one of those
/// changed. Neighbour highlighting and dimming both follow hover/keyboard
/// focus alone, never the persistent selection -- see `isNodeDimmed` in
/// knowledge-graph.js for why. The selection is still marked (`.selected`,
/// styled in app.css to stand out on its own) and its edges/label lit, just
/// never by dimming everything else around it.
function updateGraphHighlight() {
  const svg = $("knowledge-graph");
  if (!svg) return;
  const focus = hovered;
  const neighbours = focus ? neighborhood(focus, currentEdges.map(([a, b]) => [a, b]), 1) : new Set();
  const query = search;
  const hits = asked && asked.hits ? new Set(asked.hits.map((h) => h.page)) : null;
  const showAllLabels = shouldShowAllLabels(currentNodes.size, view.scale);

  for (const g of svg.querySelectorAll(".know-node")) {
    const id = g.dataset.id;
    const node = currentNodes.get(id);
    g.classList.toggle("selected", id === selected);
    g.classList.toggle("dim", !!node && isNodeDimmed(node, query, focus, neighbours, hits));
  }
  // The text keeps one size on screen however the graph is scaled or zoomed:
  // `u` is that screen pixel in the graph's own units.
  const rect = svg.getBoundingClientRect?.();
  const u = rect?.width && rect?.height ? unitsPerPixel(VIEW_BOX, rect) / view.scale : 1;
  const size = LABEL_PX * u;
  svg.style.setProperty?.("--know-label", `${size.toFixed(2)}px`);
  const labels = [...svg.querySelectorAll(".know-label")];
  // A large vault still names its hubs when zoomed out.
  const hubs = new Set([...currentNodes.values()].sort((a, b) => b.r - a.r).slice(0, HUB_LABELS).map((n) => n.id));
  const candidates = [];
  for (const t of labels) {
    const id = t.dataset.id;
    const related = id === focus || neighbours.has(id);
    if (!(id === selected || id === hovered || related || showAllLabels || hubs.has(id))) continue;
    const node = currentNodes.get(id);
    const y = Number(t.dataset.y) + (node ? node.r : 0) + size;
    t.setAttribute("y", y.toFixed(1));
    candidates.push({
      id, x: Number(t.getAttribute("x")), y, h: size,
      w: t.textContent.length * size * 0.55,
      priority: (related ? 100 : 0) + (node ? node.r : 0) + (node?.kind === "page" ? 20 : 0),
      forced: id === selected || id === hovered,
    });
  }
  const shown = visibleLabels(candidates);
  for (const t of labels) {
    t.classList.toggle("selected", t.dataset.id === selected);
    t.style.display = shown.has(t.dataset.id) ? "" : "none";
  }
  for (const line of svg.querySelectorAll(".know-edge")) {
    const touches = line.dataset.from === focus || line.dataset.to === focus;
    line.classList.toggle("selected", line.dataset.from === selected || line.dataset.to === selected);
    line.classList.toggle("dim", !!focus && !touches);
  }
}

/// Labels are this many screen pixels tall at every width and zoom.
const LABEL_PX = 11;
const HUB_LABELS = 12;

/// The fixed viewBox `buildGraphSvg` draws into -- fixed regardless of the
/// SVG element's actual rendered size, which is what makes "the viewport
/// centre" a constant point in this space rather than something to look up
/// from the DOM on every zoom.
const VIEW_BOX = { width: 640, height: 420 };

function applyViewTransform() {
  const svg = $("knowledge-graph");
  const g = svg && svg.querySelector(".know-view");
  if (g) g.setAttribute("transform", `translate(${view.tx},${view.ty}) scale(${view.scale})`);
}

/// Zooms around `anchor` (viewBox-space; defaults to the viewport centre,
/// what the toolbar's +/- buttons use) so the content under it stays put --
/// see `zoomAt` in knowledge-graph.js for the math and why it replaced a
/// version that always zoomed around the origin instead.
function zoomBy(factor, anchor) {
  const next = zoomAt(view, factor, anchor || { x: VIEW_BOX.width / 2, y: VIEW_BOX.height / 2 });
  view.scale = next.scale;
  view.tx = next.tx;
  view.ty = next.ty;
  applyViewTransform();
  updateGraphHighlight(); // the label-by-zoom threshold may have just crossed
}

function zoomFit() {
  view.scale = 1;
  view.tx = 0;
  view.ty = 0;
  applyViewTransform();
  updateGraphHighlight();
}

function wireGraphInteraction() {
  const svg = $("knowledge-graph");
  if (!svg) return;
  svg.addEventListener(
    "wheel",
    (e) => {
      e.preventDefault();
      const rect = svg.getBoundingClientRect();
      const anchor = viewBoxPoint(VIEW_BOX, rect, e.clientX, e.clientY);
      zoomBy(e.deltaY < 0 ? 1.15 : 1 / 1.15, anchor);
    },
    { passive: false },
  );
  svg.addEventListener("mouseleave", () => setHovered(null));
  svg.addEventListener("mousedown", (e) => {
    if (e.target.closest(".know-node")) return; // dragging a node is not panning
    dragging = { x: e.clientX, y: e.clientY, tx: view.tx, ty: view.ty };
    svg.classList.add("panning");
  });
  window.addEventListener("mousemove", (e) => {
    if (!dragging) return;
    const rect = svg.getBoundingClientRect();
    if (!rect.width || !rect.height) return;
    const ppu = unitsPerPixel(VIEW_BOX, rect);
    const next = panBy({ tx: dragging.tx, ty: dragging.ty }, e.clientX - dragging.x, e.clientY - dragging.y, ppu);
    view.tx = next.tx;
    view.ty = next.ty;
    applyViewTransform();
  });
  window.addEventListener("mouseup", () => {
    if (dragging) {
      dragging = null;
      svg.classList.remove("panning");
    }
  });
}

// --------------------------------------------------------------- inspector

/// One entry of an inspector list: it selects `id` here, or, for what another
/// scope holds, opens it there.
function goto(id, label, data) {
  const other = outsideOf(data, id);
  if (other) return outsideLink(other, label);
  return `<button type="button" class="linklike" data-goto="${esc(id)}">${esc(label)}</button>`;
}

function pageTitle(id, data) {
  const p = (data.pages || []).find((x) => x.id === id) || outsideOf(data, id);
  return p ? p.title : id;
}

function pointsAtList(page, data) {
  const resolved = (page.links || []).map((id) => `<li>${goto(id, pageTitle(id, data), data)}</li>`);
  const gaps = (page.gaps || []).map(
    (id) => `<li>${goto(id, id, data)} <span class="tag warn">unwritten</span></li>`,
  );
  return resolved.concat(gaps).join("") || `<li class="sub">Nothing.</li>`;
}

function pointedAtByList(ids, data) {
  const items = (ids || []).map((id) => `<li>${goto(id, pageTitle(id, data), data)}</li>`).join("");
  return items || `<li class="sub">Nothing.</li>`;
}

function tagListFor(names, data) {
  const items = (names || []).map((n) => `<li>${goto(`tag:${n}`, `#${n}`, data)}</li>`).join("");
  return items || `<li class="sub">None.</li>`;
}

function documentListFor(ids, data) {
  const items = (ids || []).map((id) => `<li>${goto(id, fileNameOf(id), data)}</li>`).join("");
  return items || `<li class="sub">None.</li>`;
}

function formatBytes(n) {
  const v = Number(n) || 0;
  if (v < 1024) return `${v} B`;
  if (v < 1024 * 1024) return `${(v / 1024).toFixed(1)} KiB`;
  return `${(v / (1024 * 1024)).toFixed(1)} MiB`;
}

function renderPageInspector(page, data) {
  return `
    <h3>${esc(page.title)}</h3>
    <dl class="know-facts">
      <div><dt>Id</dt><dd><code>${esc(page.id)}</code></dd></div>
      <div><dt>Scope</dt><dd>${scopeCell(page.scope)}</dd></div>
      <div><dt>Area</dt><dd>${esc(page.area || "—")}</dd></div>
      <div><dt>Status</dt><dd>${esc(page.status || "—")}</dd></div>
      <div><dt>Updated</dt><dd>${esc(page.updated || "—")}</dd></div>
      <div><dt>Sources</dt><dd>${esc(page.sources)}</dd></div>
    </dl>
    <h4>Tags</h4>
    <ul class="know-linklist">${tagListFor(page.tags, data)}</ul>
    <h4>Documents</h4>
    <ul class="know-linklist">${documentListFor(page.documents, data)}</ul>
    <h4>Points at</h4>
    <ul class="know-linklist">${pointsAtList(page, data)}</ul>
    <h4>Pointed at by</h4>
    <ul class="know-linklist">${pointedAtByList(page.backlinks, data)}</ul>`;
}

function renderTagInspector(tag, data) {
  return `
    <h3>#${esc(tag.name)}</h3>
    <h4>Pages</h4>
    <ul class="know-linklist">${pointedAtByList(tag.pages, data)}</ul>`;
}

function renderDocumentInspector(doc, data) {
  return `
    <h3>${esc(fileNameOf(doc.id))}</h3>
    <dl class="know-facts">
      <div><dt>Path</dt><dd><code>${esc(doc.id)}</code></dd></div>
      <div><dt>Scope</dt><dd>${scopeCell(doc.scope)}</dd></div>
      <div><dt>Type</dt><dd>${esc(doc.ext || "—")}</dd></div>
      <div><dt>Size</dt><dd>${esc(formatBytes(doc.bytes))}</dd></div>
    </dl>
    <h4>Referenced by</h4>
    <ul class="know-linklist">${pointedAtByList(doc.referenced_by, data)}</ul>`;
}

function renderGapInspector(target, data) {
  const gap = (data.gaps || []).find((g) => g.target === target);
  return `
    <h3><code>${esc(target)}</code></h3>
    <p class="sub">Linked but never written.</p>
    <h4>Pointed at by</h4>
    <ul class="know-linklist">${pointedAtByList(gap ? gap.from : [], data)}</ul>`;
}

/// What is known about one node, as markup; its `data-goto` buttons lead on.
function nodeHtml(id, data) {
  const page = (data.pages || []).find((p) => p.id === id);
  const tag = id.startsWith("tag:") ? (data.tags || []).find((t) => `tag:${t.name}` === id) : null;
  const doc = (data.documents || []).find((d) => d.id === id);
  if (page) return renderPageInspector(page, data);
  if (tag) return renderTagInspector(tag, data);
  if (doc) return renderDocumentInspector(doc, data);
  return renderGapInspector(id, data); // whatever is left is a gap
}

function renderInspector(data) {
  const el = $("knowledge-inspector");
  if (!el) return;
  if (!selected) {
    el.innerHTML = `<p class="sub">Select a page, tag, document or gap in the graph to inspect it.</p>`;
    return;
  }
  el.innerHTML = nodeHtml(selected, data);
  for (const b of el.querySelectorAll("[data-goto]")) b.onclick = () => selectNode(b.dataset.goto);
}

function selectNode(id) {
  if (id === selected) return;
  selected = id;
  picked = true;
  renderKnowledge();
  writeHash();
}

function nodeLink(id, label, data = shownData()) {
  const other = outsideOf(data, id);
  return other ? outsideLink(other, label) : layerLink(["knowledge", id], label);
}

/// A page, tag, document or gap over the page.
const knowledgeOverlay = pageDetail("knowledge", "Knowledge", async ([id], pane, view) => {
  if (asking === viewUrl() && inflight) await inflight;
  else if (loaded !== viewUrl() || (!state.knowledge && !state.knowledgeError)) await loadKnowledge();
  const data = shownData();
  if (!data?.present || !knownId(data, id)) {
    view.head(esc(id), "");
    setHtml(pane, `<p class="empty">${data ? elsewhereHtml(data, id) : esc(state.knowledgeError || "loading…")}</p>`);
    return;
  }
  const page = (data.pages || []).find((p) => p.id === id);
  view.head(esc(page ? page.title : id.replace(/^tag:/, "#")), "");
  const actions = view.el.querySelector("#m-actions");
  if (actions) {
    setHtml(actions, `<button type="button" class="btn" data-in-graph>Show in graph</button>`);
    actions.onclick = (e) => {
      if (!e.target.closest("[data-in-graph]")) return;
      closeModal();
      knowledgeTabs.open("graph");
      selected = null;
      selectNode(id);
    };
  }
  // The box's head already names it.
  setHtml(pane, nodeHtml(id, data).replace(/<h3>[\s\S]*?<\/h3>/, ""));
  for (const b of pane.querySelectorAll?.("[data-goto]") || []) b.onclick = () => knowledgeOverlay.show(b.dataset.goto);
});

// ------------------------------------------------------------ provider search

/// The ranked answer under the form: each page with why it matched, and a
/// button that selects it in the graph. Paths and reasons only -- the same
/// answer an agent gets from `factory knowledge search`.
function renderResults() {
  const el = $("knowledge-results");
  const clear = $("knowledge-ask-clear");
  if (clear) clear.hidden = !asked;
  if (!el) return;
  el.hidden = !asked;
  if (!asked) {
    el.innerHTML = "";
    return;
  }
  if (asked.error) {
    el.innerHTML = `<p class="env-note bad">${esc(asked.error)}</p>`;
    return;
  }
  const head = `<p class="sub">${asked.hits.length} page${asked.hits.length === 1 ? "" : "s"} for
    <strong>${esc(asked.text)}</strong>, ranked by the <code>${esc(asked.provider)}</code> provider.</p>`;
  if (!asked.hits.length) {
    el.innerHTML = `${head}<p class="sub">Nothing matched. This provider reads tags, titles and links — not a page's text.</p>`;
    return;
  }
  el.innerHTML = `${head}<ol class="know-hits">${asked.hits.map(hitRow).join("")}</ol>`;
}

/// A hit may come from a scope above the one in view; it opens where it is.
function hitRow(h) {
  const data = shownData();
  const inView = (data?.pages || []).some((p) => p.id === h.page);
  const link = inView || !h.scope
    ? nodeLink(h.page, h.title, data)
    : outsideLink({ id: h.page, scope: h.scope }, h.title);
  const scope = (inView || !h.scope) && h.scope ? ` <span class="sub">in ${scopeLink(h.scope)}</span>` : "";
  return `<li>${link}${scope} <code>${esc(h.page)}</code>
    <div class="sub">${esc(h.why)}</div></li>`;
}

async function ask(text) {
  // The answer dims the graph from here on, not the text as typed.
  search = "";
  if (!text.trim()) {
    asked = null;
  } else {
    const scope = state.scope;
    let answer;
    try {
      const data = await api(knowledgeSearchUrl(text, 20, scope));
      answer = { text: text.trim(), scope, provider: data.provider, vault: data.vault, hits: data.hits || [] };
    } catch (error) {
      answer = { text: text.trim(), scope, error: error.message };
    }
    // Another scope has been chosen since: this answer is not for it.
    if (scope !== state.scope) return;
    asked = answer;
  }
  renderResults();
  updateGraphHighlight();
}

function wireAsk() {
  const form = $("knowledge-ask");
  if (!form) return;
  const field = $("knowledge-ask-text");
  // Typing narrows the picture at once; Enter asks the provider, as an agent would.
  if (field) {
    field.oninput = () => {
      search = field.value.trim().toLowerCase();
      if (!search && asked) ask("");
      else updateGraphHighlight();
    };
  }
  form.onsubmit = (e) => {
    e.preventDefault();
    ask($("knowledge-ask-text").value);
  };
  const clear = $("knowledge-ask-clear");
  if (clear) {
    clear.onclick = () => {
      $("knowledge-ask-text").value = "";
      ask("");
    };
  }
}

// -------------------------------------------------------- gaps, findings, tables

function pageRow(p, over = false) {
  return `<tr${over ? ' class="over"' : ""}>
    <td><div class="title" title="${esc(p.id)}">${nodeLink(p.id, p.title)}</div>${p.area ? `<div class="sub">${esc(p.area)}</div>` : ""}</td>
    ${manyScopes() ? `<td>${scopeCell(p.scope)}</td>` : ""}
    <td>${esc(p.status || "—")}</td>
    <td>${(p.backlinks || []).length}</td>
    <td>${(p.links || []).length}</td>
    <td>${(p.tags || []).length}</td>
  </tr>`;
}

function tagRow(t) {
  return `<tr>
    <td>${nodeLink(`tag:${t.name}`, `#${t.name}`)}</td>
    <td>${(t.pages || []).length}</td>
  </tr>`;
}

function documentRow(d) {
  return `<tr>
    <td>${nodeLink(d.id, d.id)}</td>
    ${manyScopes() ? `<td>${scopeCell(d.scope)}</td>` : ""}
    <td>${esc(d.ext || "—")}</td>
    <td>${esc(formatBytes(d.bytes))}</td>
    <td>${(d.referenced_by || []).length}</td>
  </tr>`;
}

function gapRow(g) {
  return `<tr>
    <td>${nodeLink(g.target, g.target)}</td>
    <td>${(g.from || []).length} — ${(g.from || []).map((id) => nodeLink(id, id)).join(", ")}</td>
  </tr>`;
}

function findingsByKind(findings) {
  const groups = new Map();
  for (const f of findings || []) {
    if (!groups.has(f.kind)) groups.set(f.kind, []);
    groups.get(f.kind).push(f);
  }
  return groups;
}

/// The daemon's wire `kind` strings are `snake_case` identifiers meant for
/// code, not a heading -- shown raw they read as `SECRET_SOURCE`,
/// `MISSING_SOURCE`. This is the one place that translates each of the
/// seven kinds `knowledge.rs` can emit into the label the issue names for
/// it; a kind this map has never heard of (a future eighth finding) falls
/// back to the raw string rather than hiding it.
const FINDING_LABELS = {
  unsourced: "Unsourced pages",
  secret_source: "Sources under data/secrets/",
  missing_source: "Sources not found",
  incomplete_frontmatter: "Incomplete frontmatter",
  orphan: "Orphans — nothing connects here",
  ambiguous_link: "Ambiguous links",
  truncated: "Walk truncated",
};

export function findingLabel(kind) {
  return FINDING_LABELS[kind] || kind;
}

function renderFindings(findings) {
  const el = $("knowledge-findings");
  if (!el) return;
  const groups = findingsByKind(findings);
  el.innerHTML = [...groups.entries()]
    .map(
      ([kind, rows]) => `
    <div class="know-finding-group">
      <h4>${esc(findingLabel(kind))}</h4>
      <ul>${rows.map((r) => `<li>${nodeLink(r.note, r.note)} — ${esc(r.detail)}</li>`).join("")}</ul>
    </div>`,
    )
    .join("");
}

// ------------------------------------------------------------ add documents

/// Where a browser-uploaded file lands by default, the same rule
/// `factory knowledge add` uses on the CLI: the vault root for a `.md` file,
/// `documents/` for everything else.
function defaultUploadTarget(name) {
  return name.toLowerCase().endsWith(".md") ? name : `documents/${name}`;
}

let moreWired = false;
function onMoreOnce() {
  const view = $("view-knowledge");
  if (moreWired || !view?.addEventListener) return;
  moreWired = true;
  onMore(view, renderKnowledge);
}

function wireUpload() {
  const input = $("knowledge-upload");
  if (!input) return;
  input.onchange = async () => {
    const files = Array.from(input.files || []);
    input.value = ""; // the same file can be picked again later
    if (!files.length) return;
    // The scope selected when the files were chosen, whatever the rail says
    // by the time each one is sent.
    const into = state.scope === null ? "" : `&scope=${encodeURIComponent(state.scope)}`;
    const errors = [];
    for (const file of files) {
      const target = defaultUploadTarget(file.name);
      try {
        await api(`/api/knowledge/files?path=${encodeURIComponent(target)}${into}&overwrite=false`, {
          method: "PUT",
          headers: {},
          body: file,
        });
      } catch (error) {
        errors.push(`${file.name}: ${error.message}`);
      }
    }
    const errEl = $("knowledge-upload-errors");
    if (errEl) {
      errEl.textContent = errors.join("\n");
      errEl.hidden = errors.length === 0;
    }
    loadKnowledge();
  };
}

// -------------------------------------------------------------------- wiring

/// Every control this view added beyond v1's Refresh button (which app.js
/// already wires at boot). Wired lazily, the first time this view actually
/// renders, so app.js never has to know these elements exist.
function wireToolbarOnce() {
  onMoreOnce();
  if (wired) return;
  wired = true;

  const bindToggle = (id, key) => {
    const el = $(id);
    if (!el) return;
    el.checked = toolbar[key];
    el.onchange = () => {
      toolbar[key] = el.checked;
      writeHash();
      renderKnowledge();
    };
  };
  bindToggle("knowledge-toggle-tags", "tags");
  bindToggle("knowledge-toggle-documents", "documents");
  bindToggle("knowledge-toggle-orphans", "orphans");
  bindToggle("knowledge-toggle-gaps", "gaps");
  bindToggle("knowledge-local", "local");

  const subEl = $("knowledge-toggle-subscopes");
  if (subEl) {
    subEl.onchange = () => {
      toolbar.sub = subEl.checked;
      writeHash();
      loadKnowledge();
    };
  }

  const depthEl = $("knowledge-depth");
  if (depthEl) {
    depthEl.value = String(toolbar.depth);
    depthEl.onchange = () => {
      toolbar.depth = Number(depthEl.value) || 2;
      writeHash();
      renderKnowledge();
    };
  }

  const zoomIn = $("knowledge-zoom-in");
  if (zoomIn) zoomIn.onclick = () => zoomBy(1.25);
  const zoomOut = $("knowledge-zoom-out");
  if (zoomOut) zoomOut.onclick = () => zoomBy(1 / 1.25);
  const zoomFitBtn = $("knowledge-zoom-fit");
  if (zoomFitBtn) zoomFitBtn.onclick = () => zoomFit();

  wireGraphInteraction();
  wireUpload();
  wireAsk();
}

// ------------------------------------------------------------------- render

export function renderKnowledge() {
  wireToolbarOnce();

  pageHelp("knowledge", `<p>${esc(SCOPE_NOTE)}</p><p>${esc(INDEX_NOTE(state.knowledge && state.knowledge.root))}</p>`);

  const failed = $("knowledge-error");
  if (failed) {
    failed.textContent = state.knowledgeError || "";
    failed.hidden = !state.knowledgeError;
  }

  const data = state.knowledgeError ? null : shownData();
  const present = !!(data && data.present);

  const subWrap = $("knowledge-subscopes-wrap");
  if (subWrap) subWrap.hidden = state.scope === null || !hasSubScopes(state.scope);
  const subBox = $("knowledge-toggle-subscopes");
  if (subBox) subBox.checked = toolbar.sub;
  for (const id of ["knowledge-pages-scope-col", "knowledge-documents-scope-col"]) {
    const column = $(id);
    if (column) column.hidden = !manyScopes();
  }
  const where = $("knowledge-add-where");
  if (where) where.textContent = state.scope === null ? "the vault" : `${state.scope}'s folder of the vault`;
  const none = $("knowledge-scope-empty");
  if (none) {
    const empty = present && state.scope !== null && !(data.pages || []).length && !(data.documents || []).length;
    none.hidden = !empty;
    setHtml(none, empty ? emptyScopeHtml(state.scope) : "");
  }

  const empty = $("knowledge-empty");
  if (empty) {
    empty.hidden = !(data && data.present === false);
    if (data && data.present === false) {
      empty.textContent = data.legacy
        ? `No vault at ${data.root}. Found the old wiki at ${data.legacy} — bring it in with: factory knowledge import ${data.legacy}`
        : `No vault at ${data.root}. Start one with: factory knowledge import <dir>`;
    }
  }

  const shell = $("knowledge-shell");
  if (shell) shell.hidden = !present;
  const askForm = $("knowledge-ask");
  if (askForm) askForm.hidden = !present;
  if (!present || (asked && asked.scope !== state.scope)) asked = null;
  renderResults();

  const count = $("knowledge-count");
  if (count) {
    if (present) {
      const pages = data.pages || [];
      const links = pages.reduce((n, p) => n + (p.links || []).length, 0);
      const gaps = (data.gaps || []).length;
      count.textContent = `${pages.length} page${pages.length === 1 ? "" : "s"} · ${links} link${links === 1 ? "" : "s"} · ${gaps} gap${gaps === 1 ? "" : "s"}`;
    } else {
      count.textContent = "";
    }
  }

  if (present) {
    if (needsRebuild(data)) {
      buildGraphSvg(data);
      graphBuiltFor = { data, ...toolbar, selected };
    } else {
      updateGraphHighlight();
    }
    renderInspector(data);
  } else {
    const svg = $("knowledge-graph");
    if (svg) svg.innerHTML = "";
    graphBuiltFor = null;
    currentNodes = new Map();
    currentEdges = [];
    const inspector = $("knowledge-inspector");
    if (inspector) inspector.innerHTML = "";
  }

  const pages = present ? data.pages || [] : [];
  const pagesBody = $("knowledge-pages");
  const { rows: shownPages, more } = paged("knowledge-pages", pages);
  const moreSlot = $("knowledge-pages-more");
  if (moreSlot) moreSlot.innerHTML = more;
  filterSlot("knowledge-pages-filter", "knowledge-pages", pages.length);
  if (pagesBody) pagesBody.innerHTML = pages.map((p, n) => pageRow(p, n >= shownPages.length)).join("");
  const noPages = $("knowledge-no-pages");
  if (noPages) noPages.hidden = !present || pages.length !== 0;

  const tags = present ? data.tags || [] : [];
  const tagsBody = $("knowledge-tags");
  filterSlot("knowledge-tags-filter", "knowledge-tags", tags.length);
  if (tagsBody) tagsBody.innerHTML = tags.map(tagRow).join("");
  const noTags = $("knowledge-no-tags");
  if (noTags) noTags.hidden = !present || tags.length !== 0;

  const documents = present ? data.documents || [] : [];
  const documentsBody = $("knowledge-documents");
  filterSlot("knowledge-documents-filter", "knowledge-documents", documents.length);
  if (documentsBody) documentsBody.innerHTML = documents.map(documentRow).join("");
  const noDocuments = $("knowledge-no-documents");
  if (noDocuments) noDocuments.hidden = !present || documents.length !== 0;

  const gaps = present ? data.gaps || [] : [];
  const gapsBody = $("knowledge-gaps");
  filterSlot("knowledge-gaps-filter", "knowledge-gaps", gaps.length);
  if (gapsBody) gapsBody.innerHTML = gaps.map(gapRow).join("");
  const noGaps = $("knowledge-no-gaps");
  if (noGaps) noGaps.hidden = !present || gaps.length !== 0;

  renderFindings(present ? data.findings : []);
  const noFindings = $("knowledge-no-findings");
  if (noFindings) noFindings.hidden = !present || (data.findings || []).length !== 0;

  const faults = present ? (data.findings || []).length : 0;
  applyFilters($("view-knowledge"));
  knowledgeTabs.apply($("knowledge-tabs"), present ? [
    { id: "graph", label: "Graph", els: [$("knowledge-shell")] },
    { id: "pages", label: "Pages", count: pages.length, els: [$("knowledge-pane-pages")] },
    { id: "tags", label: "Tags", count: tags.length, els: [$("knowledge-pane-tags")] },
    { id: "documents", label: "Documents", count: documents.length, els: [$("knowledge-pane-documents")] },
    { id: "gaps", label: "Gaps", count: gaps.length, els: [$("knowledge-pane-gaps")] },
    { id: "findings", label: "Findings", count: faults, dot: faults > 0, els: [$("knowledge-pane-findings")] },
  ] : []);
  knowledgeOverlay.render();
}

/// What an empty scope says, and where else there may be something to read.
export function emptyScopeHtml(scope) {
  const parent = parentScope(scope);
  const link = `<a class="ref" href="${esc(routeHref(parent, "knowledge"))}">${
    parent ? `Knowledge of ${esc(parent)}` : "Knowledge of all scopes"
  }</a>`;
  return `${esc(scope)} has no knowledge yet. ${link}`;
}

/// What a box says about a name the view does not hold: where it is, when the
/// answer names it, and else, with a scope selected, where to look.
export function elsewhereHtml(data, id) {
  const other = outsideOf(data, id);
  if (other) return `Held outside this view: ${outsideLink(other, other.title)}`;
  if (state.scope === null) return "Nothing of this name is in the knowledge base.";
  const all = layerHrefIn(null, ["knowledge", id]);
  return `${esc(state.scope)} has nothing of this name in view. <a class="ref" href="${esc(all)}">Look in all scopes</a>`;
}

/// The filter field of a long table, redrawn only when its row count changes
/// so that typing in it is never interrupted.
function filterSlot(slot, key, n) {
  const el = $(slot);
  if (el && el.dataset?.rows !== String(n)) {
    if (el.dataset) el.dataset.rows = String(n);
    el.innerHTML = filterField(key, n);
  }
}

/// The page with the most backlinks, or `null` when there are none to choose
/// from. A tie falls to whichever page the reduce visits first; since the
/// payload sorts pages by id, that is the alphabetically first of the tied
/// ids, which is at least a stable and repeatable answer.
function defaultPage(data) {
  const pages = data.pages || [];
  if (!pages.length) return null;
  return pages.reduce((best, p) => ((p.backlinks || []).length > (best.backlinks || []).length ? p : best)).id;
}

function knownId(data, id) {
  return (
    (data.pages || []).some((p) => p.id === id) ||
    (data.tags || []).some((t) => `tag:${t.name}` === id) ||
    (data.documents || []).some((d) => d.id === id) ||
    (data.gaps || []).some((g) => g.target === id)
  );
}

/// Called after every fetch: drops a selection the new answer does not know
/// about, fills in the default when there is none, and corrects the hash to
/// match -- a replace, never a push, the same "settle then correct" shape
/// `workflows.js`'s `readWorkflowTail` uses for the same reason.
function settleSelection() {
  const data = state.knowledgeError ? null : shownData();
  if (!data || !data.present) return;
  if (selected && !knownId(data, selected)) selected = null;
  if (selected === null) selected = defaultPage(data);
  writeHash(true);
}

/// Sets `state.knowledge` (or `state.knowledgeError`, never both) for what is
/// selected, settles the selection against the fresh answer, and renders.
/// Called on every show, on a scope change and from the Refresh button -- no
/// polling, the same as L2. An answer a later call has overtaken is dropped.
export function loadKnowledge() {
  const url = viewUrl();
  const fetch = ++fetches;
  asking = url;
  const btn = $("knowledge-refresh");
  if (btn) btn.disabled = true;
  inflight = (async () => {
    let data = null;
    let failed = null;
    try {
      data = await api(url);
    } catch (error) {
      failed = error.message;
    }
    if (fetch !== fetches) return;
    inflight = null;
    loaded = url;
    state.knowledge = data;
    state.knowledgeError = failed;
    if (btn) btn.disabled = false;
    settleSelection();
    renderKnowledge();
  })();
  return inflight;
}
