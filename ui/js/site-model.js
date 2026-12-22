//! The site plan's geometry (#413), with no DOM and no three.js: which scopes
//! are areas and which are buildings, where each stands, where the streets
//! run, how a vehicle gets from one door to another, which labels may show at
//! once, and which problem belongs where.
//!
//! The plan is a flat map in grid units: `x` runs east, `y` runs south. Every
//! door and every gate faces south, onto a street that runs east from its
//! area's spine; the spine runs down the west side of the area to its gate.
//! The graph is therefore a tree, and a route is simply the way through it.
//!
//! Layout is a pure function of the scopes and their sizes. Nothing that
//! changes with work -- a run, a queued task, a problem -- is an input, so
//! work starting or ending moves nothing.

// ------------------------------------------------------------------- measures

/// Road widths. A road carries one lane each way; a driveway is one lane.
export const ROAD = 1.3;
export const DRIVE = 0.8;
const PAD = 0.55;       // area edge to what is inside it
/// The band at the north edge of an area where its name lies, and nothing else.
export const HEAD = 1.9;
const GAP = 0.6;        // between neighbours in a row, and between rows
export const SETBACK = 0.55;  // from a front door to the kerb
const EXIT = 1.8;       // the road outside the main gate
export const YARD = { w: 8.4, d: 6.4 };

/// A building's footprint and height from the shape the daemon serves. Both
/// grow with the repository, as `building.rs` decides; the floor is raised so
/// that the smallest building still has room to be read and, opened, to hold
/// something.
export function sizeOf(shape) {
  const tenths = shape && shape.width_tenths ? shape.width_tenths : 40;
  const floors = shape && shape.floors ? shape.floors : 2;
  // Buildings are what the picture is about: large against streets and gaps.
  const w = 6.2 + 0.82 * (tenths / 10);
  return { w: round(w), d: round(w * 0.76), floors };
}

const round = (v) => Math.round(v * 1000) / 1000;

// ----------------------------------------------------------------------- tree

/// The layout's input from `/api/agents` and the tasks. A scope has something
/// of its own -- which gives an area its yard -- when its config declares an
/// agent or it has tasks. The bare default harness `/api/agents` lists for
/// every scope (`declared: false`) is nobody (#413).
export function modelScopes(scopes, tasks, shapeOf = () => null) {
  const withTasks = new Set(tasks.map((t) => t.scope));
  return scopes.map((s) => ({
    name: s.name,
    path: s.path,
    own: s.agents.some((a) => a.declared) || withTasks.has(s.name),
    size: sizeOf(shapeOf(s.name)),
  }));
}

const partsOf = (path) => String(path || "").split("/").filter((p) => p && p !== ".");

const isBelow = (child, parent) =>
  child.length > parent.length && parent.every((part, i) => child[i] === part);

/// The scopes as they nest, by whole path components -- `a/bc` is not below
/// `a/b`. A scope with scopes below it is an area, one with none a building.
/// An area with agents or tasks of its own (`own`) gets a yard. When no one
/// scope holds all the others, the site itself is an unnamed area around them.
export function buildTree(scopes) {
  const nodes = scopes
    .map((s) => ({ id: s.name, parts: partsOf(s.path), own: !!s.own, size: s.size || sizeOf(null), children: [], parent: null }))
    .sort((a, b) => a.parts.length - b.parts.length || compare(a.id, b.id));
  const tops = [];
  nodes.forEach((node, i) => {
    let parent = null;
    for (let j = 0; j < i; j++) {
      const other = nodes[j];
      if (isBelow(node.parts, other.parts) && (!parent || other.parts.length > parent.parts.length)) parent = other;
    }
    node.parent = parent;
    (parent ? parent.children : tops).push(node);
  });
  const sorted = (list) => list.sort((a, b) => compare(a.id, b.id));
  nodes.forEach((n) => {
    sorted(n.children);
    n.area = n.children.length > 0;
    n.yard = n.area && n.own;
  });
  if (tops.length === 1 && tops[0].area) return tops[0];
  const root = { id: null, parts: [], children: sorted(tops), area: true, yard: false, parent: null };
  tops.forEach((t) => { t.parent = root; });
  return root;
}

const compare = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

// ----------------------------------------------------------------------- hues

/// The accents a building can have. The warm third of the wheel is left out:
/// amber and red say "trouble" on this page and nothing else does.
export const HUES = [108, 135, 162, 189, 216, 243, 270, 297];

function hash(text) {
  let h = 2166136261;
  for (const c of String(text)) h = Math.imul(h ^ c.codePointAt(0), 16777619);
  return h >>> 0;
}

/// One accent per scope, from its name, stepping on to the next free one among
/// its siblings in declared order, so that neighbours never wear the same.
export function huesOf(scopes) {
  const tree = buildTree(scopes);
  const order = new Map(scopes.map((s, i) => [s.name, i]));
  const out = new Map();
  const visit = (node) => {
    let used = new Set(), previous = null;
    for (const child of node.children.slice().sort((a, b) => order.get(a.id) - order.get(b.id))) {
      if (used.size === HUES.length) used = new Set([previous]);
      let slot = hash(child.id) % HUES.length;
      while (used.has(slot)) slot = (slot + 1) % HUES.length;
      used.add(slot);
      previous = slot;
      out.set(child.id, HUES[slot]);
      visit(child);
    }
  };
  if (tree.id != null) out.set(tree.id, HUES[hash(tree.id) % HUES.length]);
  visit(tree);
  return out;
}

// --------------------------------------------------------------------- layout

/// The shapes an inner area is offered in.
const SHAPES = [1.45, 0.8, 1.1, 1.9, 2.8];

/// The shapes the whole site is laid out for. A stage takes the nearest, so
/// that resizing a window does not keep moving the buildings.
export const STAGES = [0.9, 1.45, 2.1];
export const stageAspect = (aspect) => STAGES.reduce((a, b) =>
  (Math.abs(Math.log(b / aspect)) < Math.abs(Math.log(a / aspect)) ? b : a));

/// Pack one area so that it comes close to `aspect`. Each inner area can be
/// had in several shapes; they are tried one at a time, keeping what makes
/// this area better. `memo` holds each area's shapes once.
function pack(node, aspect, memo, extra = 0) {
  const fixed = [];
  if (node.yard) fixed.push({ kind: "yard", node, w: YARD.w, d: YARD.d, door: YARD.w / 2 });
  const inner = [];
  for (const child of node.children) {
    if (child.area) {
      let shapes = memo.get(child);
      if (!shapes) {
        shapes = SHAPES.map((shape) => {
          const p = pack(child, shape, memo);
          return { kind: "area", node: child, w: p.w, d: p.h, door: p.spine, inner: p };
        });
        memo.set(child, shapes);
      }
      inner.push(shapes);
    } else {
      fixed.push({ kind: "building", node: child, w: child.size.w, d: child.size.d, door: child.size.w / 2 });
    }
  }
  let best = null;
  const attempt = (chosen) => {
    const packed = packItems([...fixed, ...chosen], aspect, extra);
    if (best && packed.score >= best.score - 1e-9) return false;
    best = packed;
    return true;
  };
  // Up to three inner areas, every combination of their shapes can be tried:
  // two often only fit together when both change. Beyond that, one at a time.
  if (inner.length <= 3) {
    const combine = (chosen) => {
      if (chosen.length === inner.length) return attempt(chosen);
      for (const shape of inner[chosen.length]) combine([...chosen, shape]);
    };
    combine([]);
    return best;
  }
  const chosen = inner.map((shapes) => shapes[0]);
  attempt(chosen);
  for (let pass = 0; pass < 2; pass++) {
    inner.forEach((shapes, i) => {
      for (const shape of shapes) {
        const was = chosen[i];
        if (shape === was) continue;
        chosen[i] = shape;
        if (!attempt(chosen)) chosen[i] = was;
      }
    });
  }
  return best;
}

/// Rows of buildings, yard and inner areas, each row on its own street.
/// `extra` is what stands below the packed rectangle (the road out), and
/// `aspect` is asked of the two together.
function packItems(items, aspect, extra = 0) {
  // Deepest first: the rows then pack tightly, and the big buildings stand at
  // the back, where they hide nothing from the side.
  items.sort((a, b) => b.d - a.d || b.w - a.w || compare(a.node.id || "", b.node.id || ""));

  const spine = PAD + ROAD / 2;
  const x0 = PAD + ROAD + GAP;
  let best = null;
  // Rows alone, or with the one or two deepest things standing beside them at
  // the east end, as tall as several rows: without that, one large inner area
  // leaves an empty field beside itself.
  for (let tall = 0; tall <= Math.min(2, items.length - 1); tall++) {
    const beside = items.slice(0, tall), rest = items.slice(tall);
    const widest = Math.max(...rest.map((i) => i.w));
    const total = rest.reduce((sum, i) => sum + i.w + GAP, -GAP);
    const widths = new Set([widest]);
    let running = -GAP;
    for (const item of rest) {
      running += item.w + GAP;
      widths.add(Math.max(widest, running));
    }
    for (let n = 1; n <= 8; n++) widths.add(Math.max(widest, total / n));
    for (const limit of [...widths].sort((a, b) => a - b)) {
      const packed = arrange(rows(rest, limit), beside, x0);
      // Rows that reach the spine read better than a column beside them, so
      // the column has to earn its place.
      // What counts is how large the site is drawn on a stage of this shape:
      // the smaller of the two fits.
      const fit = Math.max(packed.w / aspect, packed.h + extra);
      packed.score = fit * Math.sqrt(packed.w * (packed.h + extra)) * (1 + 0.02 * tall);
      if (!best || packed.score < best.score - 1e-9) best = packed;
    }
  }
  return { ...best, spine };
}

/// First fit: a small building fills the gap an earlier row left.
function rows(items, limit) {
  const out = [];
  for (const item of items) {
    let row = out.find((r) => r.width + GAP + item.w <= limit + 1e-6);
    if (!row) out.push(row = { width: -GAP, depth: 0, items: [] });
    row.items.push(item);
    row.width += GAP + item.w;
    row.depth = Math.max(row.depth, item.d);
  }
  return out;
}

/// Coordinates for rows, and for the things standing beside them. Those share
/// the last row's street, so their fronts line up with its; when they are
/// deeper than all the rows together, the rows spread out to the same depth.
function arrange(list, beside, x0) {
  const rowStep = SETBACK + ROAD + GAP;
  const stacked = list.reduce((sum, row) => sum + row.depth, 0) + rowStep * (list.length - 1);
  const height = Math.max(stacked, ...beside.map((i) => i.d));
  const slack = (height - stacked) / list.length;
  const wide = Math.max(...list.map((r) => r.width));
  let y = PAD + HEAD;
  const placed = list.map((row) => {
    y += slack;
    const bottom = y + row.depth;
    const street = bottom + SETBACK + ROAD / 2;
    let x = x0;
    const at = row.items.map((item) => {
      const p = { item, x, y: bottom - item.d };
      x += item.w + GAP;
      return p;
    });
    y = bottom + rowStep;
    return { at, bottom, street };
  });
  let x = x0 + wide + GAP;
  const last = placed[placed.length - 1];
  for (const item of beside) {
    last.at.push({ item, x, y: last.bottom - item.d });
    x += item.w + GAP;
  }
  return { w: x - GAP + PAD, h: last.street + ROAD / 2 + PAD, rows: placed };
}

/// The whole site: areas, buildings, yards and the street graph.
export function layoutSite(scopes, { aspect = STAGES[1] } = {}) {
  const tree = buildTree(scopes);
  const site = { tree, areas: [], buildings: [], yards: [], nodes: new Map(), edges: [], width: 0, height: 0 };
  if (!tree.children.length) return site;

  const best = pack(tree, aspect, new Map(), EXIT);
  site.width = round(best.w);
  site.height = round(best.h);

  const node = (id, x, y, extra = {}) => {
    site.nodes.set(id, { id, x: round(x), y: round(y), ...extra });
    return id;
  };
  const edge = (a, b, kind, owner) => site.edges.push({ a, b, kind, owner });
  let junction = 0;

  const place = (area, packed, ox, oy, depth) => {
    const spineX = ox + packed.spine;
    const rect = { id: area.id, x: round(ox), y: round(oy), w: round(packed.w), h: round(packed.h), depth };
    site.areas.push(rect);
    const gate = node(`gate:${area.id ?? ""}`, spineX, oy + packed.h, { gate: area.id });
    let previous = null;
    for (const row of packed.rows) {
      const streetY = oy + row.street;
      const corner = node(`j${junction++}`, spineX, streetY);
      if (previous) edge(previous, corner, "road", area.id);
      previous = corner;
      let along = corner;
      for (const { item, x, y } of row.at) {
        const doorX = ox + x + item.door;
        const onStreet = node(`j${junction++}`, doorX, streetY);
        edge(along, onStreet, "road", area.id);
        along = onStreet;
        if (item.kind === "area") {
          const innerGate = place(item.node, item.inner, ox + x, oy + y, depth + 1);
          edge(innerGate, onStreet, "road", area.id);
          continue;
        }
        const door = node(`door:${item.node.id}`, doorX, oy + row.bottom, { door: item.node.id });
        edge(door, onStreet, "drive", area.id);
        const box = { id: item.node.id, x: round(ox + x), y: round(oy + y), w: round(item.w), h: round(item.d), door };
        if (item.kind === "yard") site.yards.push(box);
        else site.buildings.push({ ...box, floors: item.node.size.floors });
      }
      // A street goes no further than its last door or gate, and is rounded
      // off there.
      site.nodes.get(along).end = true;
    }
    edge(previous, gate, "road", area.id);
    return gate;
  };

  const gate = place(tree, best, 0, 0, 0);
  const at = site.nodes.get(gate);
  node("main", at.x, at.y + EXIT, { main: true });
  edge(gate, "main", "road", tree.id);
  return site;
}

// ------------------------------------------------------------------- greenery

const PLANT = 0.55;     // a tree's crown, and the room it keeps around it
const PLANTS = 420;

/// A number in [0, 1) that is always the same for the same place.
const chance = (x, y, salt) => (hash(`${salt}:${Math.round(x * 10)}:${Math.round(y * 10)}`) % 1000) / 1000;

/// Everything a plant must stay off, each with the room it needs.
function obstacles(site) {
  const out = [];
  const grow = (x, y, w, h, m) => out.push({ x0: x - m, y0: y - m, x1: x + w + m, y1: y + h + m });
  for (const b of [...site.buildings, ...site.yards]) grow(b.x, b.y, b.w, b.h, PLANT + 0.1);
  for (const a of site.areas) {
    // The band its name lies in, and its four kerbs.
    grow(a.x, a.y, a.w, HEAD, 0.1);
    for (const [x, y, w, h] of [[a.x, a.y, a.w, 0], [a.x, a.y + a.h, a.w, 0], [a.x, a.y, 0, a.h], [a.x + a.w, a.y, 0, a.h]]) grow(x, y, w, h, PLANT);
  }
  for (const e of site.edges) {
    const a = site.nodes.get(e.a), b = site.nodes.get(e.b);
    const half = (e.kind === "road" ? ROAD : DRIVE) / 2;
    grow(Math.min(a.x, b.x), Math.min(a.y, b.y), Math.abs(a.x - b.x), Math.abs(a.y - b.y), half + PLANT);
  }
  return out;
}

/// Trees and hedge pieces for what stays empty: seeded by the place itself,
/// never on a street, a door, a building or the band an area's name lies in.
export function greenery(site) {
  const taken = obstacles(site);
  const free = (x, y) => !taken.some((o) => x > o.x0 && x < o.x1 && y > o.y0 && y < o.y1);
  const out = [];
  for (let gy = 0.7; gy < site.height - 0.4; gy += 1.25) {
    for (let gx = 0.7; gx < site.width - 0.4; gx += 1.25) {
      const x = round(gx + (chance(gx, gy, "x") - 0.5) * 0.5), y = round(gy + (chance(gx, gy, "y") - 0.5) * 0.5);
      if (chance(gx, gy, "any") > 0.62 || !free(x, y)) continue;
      const kind = chance(gx, gy, "kind") < 0.22 ? "bush" : chance(gx, gy, "kind") < 0.6 ? "pine" : "tree";
      out.push({ x, y, kind, size: round(0.75 + chance(gx, gy, "size") * 0.5) });
    }
  }
  // Hedges along the south side of the streets, between the driveways.
  for (const e of site.edges) {
    if (e.kind !== "road") continue;
    const a = site.nodes.get(e.a), b = site.nodes.get(e.b);
    if (Math.abs(a.y - b.y) > 0.002) continue;
    const y = round(a.y + ROAD / 2 + 0.42);
    for (let x = Math.min(a.x, b.x) + 1; x < Math.max(a.x, b.x) - 0.6; x += 0.8) {
      const clear = !taken.some((o) => x > o.x0 && x < o.x1 && y > o.y0 + PLANT - 0.2 && y < o.y1 - PLANT + 0.2);
      if (clear) out.push({ x: round(x), y, kind: "hedge", size: 1 });
    }
  }
  return out.slice(0, PLANTS);
}

// --------------------------------------------------------------------- routes

/// The street node a scope is reached at: its door, or an area's yard door,
/// or an area's gate. `null` -- a person, a schedule -- is the main gate.
export function nodeOf(site, scope) {
  if (scope == null) return "main";
  if (site.nodes.has(`door:${scope}`)) return `door:${scope}`;
  if (site.nodes.has(`gate:${scope}`)) return `gate:${scope}`;
  return "main";
}

/// The points from one scope to another over the streets.
export function route(site, from, to) {
  const start = nodeOf(site, from);
  const goal = nodeOf(site, to);
  if (!site.nodes.has(start) || !site.nodes.has(goal)) return [];
  const next = new Map();
  for (const { a, b } of site.edges) {
    if (!next.has(a)) next.set(a, []);
    if (!next.has(b)) next.set(b, []);
    next.get(a).push(b);
    next.get(b).push(a);
  }
  const came = new Map([[start, null]]);
  const queue = [start];
  while (queue.length && !came.has(goal)) {
    const here = queue.shift();
    for (const there of next.get(here) || []) {
      if (came.has(there)) continue;
      came.set(there, here);
      queue.push(there);
    }
  }
  if (!came.has(goal)) return [];
  const points = [];
  for (let id = goal; id !== null; id = came.get(id)) {
    const n = site.nodes.get(id);
    points.unshift({ x: n.x, y: n.y });
  }
  return points;
}

/// The same way, driven on the right: each stretch moved `offset` to the right
/// of the direction of travel, so two vehicles going opposite ways pass. All
/// streets run east-west or north-south, which makes a corner just the two
/// shifted coordinates.
export function lanePath(points, offset = ROAD / 4) {
  const legs = [];
  for (let i = 1; i < points.length; i++) {
    const a = points[i - 1], b = points[i];
    const dx = Math.sign(round(b.x - a.x)), dy = Math.sign(round(b.y - a.y));
    if (!dx && !dy) continue;
    const last = legs[legs.length - 1];
    if (last && last.dx === dx && last.dy === dy) last.to = b;
    else legs.push({ dx, dy, from: a, to: b });
  }
  if (!legs.length) return [];
  // x grows east, y south: the right of (dx, dy) is (-dy, dx).
  const shift = (leg, p) => ({ x: round(p.x - leg.dy * offset), y: round(p.y + leg.dx * offset) });
  const out = [shift(legs[0], legs[0].from)];
  for (let i = 1; i < legs.length; i++) {
    const a = legs[i - 1], b = legs[i];
    if (a.dx === -b.dx && a.dy === -b.dy) {
      out.push(shift(a, a.to), shift(b, b.from));
    } else {
      const p = shift(a, a.to), q = shift(b, b.from);
      out.push(a.dx ? { x: q.x, y: p.y } : { x: p.x, y: q.y });
    }
  }
  const last = legs[legs.length - 1];
  out.push(shift(last, last.to));
  return out;
}

// ------------------------------------------------------------------ attention

/// Put the attention list's rows where they happened. `rows` are the Inbox's
/// own, already in its order (worst first); a row with no scope on the plan is
/// `elsewhere`, for the strip only. `within` counts each area's rows,
/// everything below it included.
export function joinAttention(site, rows) {
  const at = new Map(), within = new Map(), elsewhere = [];
  const nodes = new Map();
  const visit = (node) => {
    if (node.id != null) nodes.set(node.id, node);
    node.children.forEach(visit);
  };
  visit(site.tree);
  for (const row of rows) {
    const node = row.scope != null ? nodes.get(row.scope) : null;
    if (!node) { elsewhere.push(row); continue; }
    if (!at.has(node.id)) at.set(node.id, []);
    at.get(node.id).push(row);
    for (let n = node; n && n.id != null; n = n.parent) {
      if (n.area) within.set(n.id, (within.get(n.id) || 0) + 1);
    }
  }
  return { at, within, elsewhere };
}

// --------------------------------------------------------------------- labels

/// Which labels can be shown together. Each item is `{key, x, y, w, h, rank}`
/// with `(x, y)` the point it names, in screen pixels; the label sits centred
/// just above it, or failing that one label-height higher. `rank` is compared
/// part by part, higher first -- trouble, then work, then size. What does not
/// fit is left out; zooming in makes room. An item that `insist`s -- a
/// problem -- is also tried further off and to either side before it is; one
/// that is `fixed` -- an area's name, in its own band -- only slides along it.
export function placeLabels(items, view) {
  const order = items.slice().sort((a, b) => {
    for (let i = 0; i < Math.max(a.rank.length, b.rank.length); i++) {
      const d = (b.rank[i] || 0) - (a.rank[i] || 0);
      if (d) return d;
    }
    return compare(a.key, b.key);
  });
  const taken = [];
  const placed = new Map();
  for (const item of order) {
    const step = item.h + 4;
    const near = item.fixed ? [[0, 0], [item.w * 0.6, 0], [item.w * 1.2, 0]] : [[0, 0], [0, step], [0, -(item.h + 6)]];
    // Never far from its place: a label that drifts names the wrong one.
    const far = item.insist ? [[0, 2 * step]].concat(
      [0, 1, -1].flatMap((n) => [[item.w / 2 + 6, n * step], [-item.w / 2 - 6, n * step], [item.w + 6, n * step], [-item.w - 6, n * step]])) : [];
    for (const [aside, lift] of near.concat(far)) {
      // A problem near the edge is slid into the picture, not dropped.
      const at = item.x - item.w / 2 + aside;
      const left = item.insist && item.x >= 0 && item.x <= view.width ? Math.max(0, Math.min(view.width - item.w, at)) : at;
      const box = { left, top: item.y - item.h - lift, w: item.w, h: item.h };
      if (box.left < 0 || box.top < 0 || box.left + box.w > view.width || box.top + box.h > view.height) continue;
      if (taken.some((t) => overlaps(t, box, 3))) continue;
      taken.push(box);
      placed.set(item.key, box);
      break;
    }
  }
  return placed;
}

function overlaps(a, b, margin) {
  return a.left < b.left + b.w + margin && b.left < a.left + a.w + margin &&
    a.top < b.top + b.h + margin && b.top < a.top + a.h + margin;
}
