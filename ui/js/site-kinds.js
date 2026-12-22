//! The site plan's building models (#413): low, matte, parametric, all made
//! from the same few parts. Each kind has its own silhouette from the side and
//! its own outline from above, where the roof is off.
//!
//! A building stands on the footprint `site-model.js` gave it: `x` runs
//! across, `+z` is the front, the door is in the middle of it, and nothing
//! reaches outside. It comes back as four groups, so that it can be opened:
//! `walls` (lowered when open, columns with them), `fixtures` (floor, towers, columns -- always
//! whole), `roof` (off from above), each drawn with at most two materials
//! and one set of edges.

export const FLOOR = 0.4;
const BASE = 0.55;
const WALL = 0.16;

// ---------------------------------------------------------------- the batches

/// Everything that shares a material is one mesh: colour travels with the
/// vertex, so a whole building costs a handful of draw calls.
export class Batch {
  constructor(T) {
    this.T = T;
    this.solid = { p: [], n: [], c: [] };
    this.glass = { p: [], n: [], c: [] };
    this.lines = [];
  }

  add(geometry, color, { glass = false, edges = true } = {}) {
    const flat = geometry.index ? geometry.toNonIndexed() : geometry;
    const to = glass ? this.glass : this.solid;
    const p = flat.attributes.position.array, n = flat.attributes.normal.array;
    for (let i = 0; i < p.length; i += 3) {
      to.p.push(p[i], p[i + 1], p[i + 2]);
      to.n.push(n[i], n[i + 1], n[i + 2]);
      to.c.push(color.r, color.g, color.b);
    }
    if (edges) {
      const outline = new this.T.EdgesGeometry(flat, 30);
      const q = outline.attributes.position.array;
      for (let i = 0; i < q.length; i++) this.lines.push(q[i]);
      outline.dispose();
    }
    if (flat !== geometry) flat.dispose();
    geometry.dispose();
  }

  // Parts, each by the point it stands on.
  box(x, y, z, w, h, d, color, options) {
    const g = new this.T.BoxGeometry(w, h, d);
    g.translate(x, y + h / 2, z);
    this.add(g, color, options);
  }

  cylinder(x, y, z, r, h, color, { top = r, segments = 20, ...options } = {}) {
    const g = new this.T.CylinderGeometry(top, r, h, segments);
    g.translate(x, y + h / 2, z);
    this.add(g, color, options);
  }

  dome(x, y, z, r, color, options) {
    const g = new this.T.SphereGeometry(r, 20, 8, 0, Math.PI * 2, 0, Math.PI / 2);
    g.translate(x, y, z);
    this.add(g, color, options);
  }

  /// A solid of constant section: `section` is a list of `[across, up]`
  /// points, drawn out along z (`along: "z"`, the section seen from the
  /// front) or along x.
  extrude(section, x, y, z, length, color, { along = "z", ...options } = {}) {
    const shape = new this.T.Shape(section.map(([a, b]) => new this.T.Vector2(a, b)));
    const g = new this.T.ExtrudeGeometry(shape, { depth: length, bevelEnabled: false, curveSegments: 12 });
    g.translate(0, 0, -length / 2);
    if (along === "x") g.rotateY(Math.PI / 2);
    g.translate(x, y, z);
    this.add(g, color, options);
  }

  /// The meshes, in one group.
  build(materials, { cast = true, receive = true } = {}) {
    const T = this.T;
    const group = new T.Group();
    for (const [part, material] of [[this.solid, materials.matte], [this.glass, materials.glass]]) {
      if (!part.p.length) continue;
      const g = new T.BufferGeometry();
      g.setAttribute("position", new T.Float32BufferAttribute(part.p, 3));
      g.setAttribute("normal", new T.Float32BufferAttribute(part.n, 3));
      g.setAttribute("color", new T.Float32BufferAttribute(part.c, 3));
      const mesh = new T.Mesh(g, material);
      mesh.castShadow = cast;
      mesh.receiveShadow = receive;
      group.add(mesh);
    }
    if (this.lines.length) {
      const g = new T.BufferGeometry();
      g.setAttribute("position", new T.Float32BufferAttribute(this.lines, 3));
      group.add(new T.LineSegments(g, materials.edge));
    }
    return group;
  }
}

// ---------------------------------------------------------------- shared parts

/// Four walls on a rectangle, with a gap for the door in the front one and a
/// coping in the building's colour, which is what draws its outline from above.
function walls(k, x, z, w, d, h, { door = 0, color = k.pal.wall } = {}) {
  const { walls: s } = k;
  const run = (cx, cz, sw, sd) => {
    s.box(cx, 0, cz, sw, h, sd, color);
    s.box(cx, h, cz, sw + 0.03, 0.09, sd + 0.03, k.accent, { edges: false });
  };
  run(x, z - d / 2 + WALL / 2, w, WALL);
  run(x - w / 2 + WALL / 2, z, WALL, d - WALL * 2);
  run(x + w / 2 - WALL / 2, z, WALL, d - WALL * 2);
  if (!door) return run(x, z + d / 2 - WALL / 2, w, WALL);
  const side = (w - door) / 2;
  run(x - door / 2 - side / 2, z + d / 2 - WALL / 2, side, WALL);
  run(x + door / 2 + side / 2, z + d / 2 - WALL / 2, side, WALL);
  // The lintel, and the leaf of the door set back under it.
  const head = Math.min(0.75, h * 0.75);
  s.box(x, head, z + d / 2 - WALL / 2, door, h - head, WALL, color);
  s.box(x, 0, z + d / 2 - WALL * 1.5, door * 0.9, head, 0.05, k.pal.door);
}

/// Rows of windows on the four faces. Which are lit is settled by the
/// building's own seed, so an evening does not twinkle from redraw to redraw.
function windows(k, x, z, w, d, floors, { door = 0, front = true, from = 0 } = {}) {
  const pane = (px, py, pz, pw, pd) => {
    const lit = k.pal.evening && k.random() < 0.34;
    k.walls.box(px, py, pz, pw, FLOOR * 0.52, pd, lit ? k.pal.lit : k.pal.pane, { glass: lit, edges: false });
  };
  for (let f = from; f < floors; f++) {
    const y = BASE * 0.45 + f * FLOOR;
    const across = Math.max(2, Math.floor(w / 1.15));
    for (let i = 0; i < across; i++) {
      const px = x - w / 2 + ((i + 0.5) * w) / across;
      pane(px, y, z - d / 2 - 0.005, w / across * 0.5, 0.03);
      if (front && !(door && f === 0 && Math.abs(px - x) < door)) pane(px, y, z + d / 2 + 0.005, w / across * 0.5, 0.03);
    }
    const deep = Math.max(1, Math.floor(d / 1.3));
    for (let i = 0; i < deep; i++) {
      const pz = z - d / 2 + ((i + 0.5) * d) / deep;
      pane(x - w / 2 - 0.005, y, pz, 0.03, d / deep * 0.45);
      pane(x + w / 2 + 0.005, y, pz, 0.03, d / deep * 0.45);
    }
  }
}

function floor(k, x, z, w, d) {
  k.fixtures.box(x, 0, z, w - 0.02, 0.07, d - 0.02, k.floorColor, { edges: false });
}

/// A plain hall: floor, walls, windows. What most kinds start from.
function hall(k, x, z, w, d, h, floors, { door = 1.1, panes = true } = {}) {
  floor(k, x, z, w, d);
  walls(k, x, z, w, d, h, { door });
  if (panes) windows(k, x, z, w, d, floors, { door });
}

function flatRoof(k, x, z, w, d, y, { over = 0.12, lip = 0.16, color = k.accent } = {}) {
  const r = k.roof;
  r.box(x, y, z, w + over * 2, 0.14, d + over * 2, color);
  if (!lip) return;
  for (const [cx, cz, sw, sd] of [[x, z - d / 2 - over + 0.06, w + over * 2, 0.12], [x, z + d / 2 + over - 0.06, w + over * 2, 0.12],
    [x - w / 2 - over + 0.06, z, 0.12, d + over * 2 - 0.24], [x + w / 2 + over - 0.06, z, 0.12, d + over * 2 - 0.24]]) {
    r.box(cx, y + 0.14, cz, sw, lip, sd, k.pal.wall);
  }
}

/// A pitched roof with its gable to the front.
function gable(k, x, z, w, d, y, rise, { over = 0.14, color = k.accent } = {}) {
  k.roof.extrude([[-w / 2, 0], [w / 2, 0], [0, rise]], x, y, z, d - 0.02, k.pal.wall);
  const slope = Math.hypot(w / 2 + over, rise * (1 + (2 * over) / w));
  const angle = Math.atan2(rise, w / 2);
  for (const side of [-1, 1]) {
    const g = new k.T.BoxGeometry(slope, 0.1, d + over * 2);
    g.rotateZ(-side * angle);
    g.translate(x + side * (w / 2 + over) / 2, y + rise / 2 + 0.05 - rise * over / w, z);
    k.roof.add(g, color);
  }
}

function columns(k, z, w, count, h, r = 0.11) {
  for (let i = 0; i < count; i++) {
    const x = -w / 2 + r * 2 + (i * (w - r * 4)) / (count - 1);
    k.walls.box(x, 0, z, r * 3, 0.1, r * 3, k.pal.stone);
    k.walls.cylinder(x, 0.1, z, r, h - 0.1, k.pal.stone, { segments: 10 });
  }
}

// ------------------------------------------------------------------- the kinds

/// Each returns the height of its highest point, for the label above it.
const KINDS = {
  /// Compiled code: sawtooth roof and a chimney at the back corner.
  works(k, w, d, h, floors) {
    const body = w * 0.82, x = -(w - body) / 2;
    // The door stays in the middle of the footprint.
    floor(k, x, 0, body, d);
    walls(k, x, 0, body, d, h, { door: 0 });
    windows(k, x, 0, body, d, floors, { door: 1.3 });
    k.walls.box(0, 0, d / 2 + 0.01, 1.2, Math.min(0.85, h * 0.8), 0.05, k.pal.door);
    const teeth = Math.max(3, Math.round(body / 2));
    const step = body / teeth;
    for (let i = 0; i < teeth; i++) {
      const left = x - body / 2 + i * step;
      k.roof.extrude([[0, 0], [step, 0], [0, step * 0.55]], left, h + 0.09, 0, d, k.accent);
      k.roof.box(left + 0.02, h + 0.13, 0, 0.03, step * 0.4, d * 0.86, k.pal.evening && i % 2 === 0 ? k.pal.lit : k.pal.pane,
        { glass: k.pal.evening && i % 2 === 0, edges: false });
    }
    const cx = w / 2 - (w - body) / 2, cz = -d / 2 + (w - body) / 2 + 0.1;
    const tall = h + 2.3;
    const r = Math.min(0.42, (w - body) / 2 - 0.04);
    k.fixtures.cylinder(cx, 0, cz, r, tall, k.pal.stone, { top: r * 0.78 });
    k.fixtures.cylinder(cx, tall - 0.35, cz, r * 0.86, 0.22, k.accent, { top: r * 0.84 });
    return tall;
  },

  /// Web: a glass front under a flat roof that overhangs it, a deck before it.
  studio(k, w, d, h) {
    const inner = d - 0.9, z = -0.45, width = w - 0.7;
    floor(k, 0, z, width, inner);
    walls(k, 0, z, width, inner, h, { door: width - 0.5 });
    // The glazing fills the door gap, mullion by mullion.
    const span = width - 0.5, n = Math.max(3, Math.round(span / 0.9));
    const front = z + inner / 2 - WALL / 2;
    for (let i = 0; i < n; i++) {
      const px = -span / 2 + ((i + 0.5) * span) / n;
      k.walls.box(px, 0.08, front, span / n - 0.08, h - 0.16, 0.06, k.pal.evening ? k.pal.lit : k.pal.glass, { glass: k.pal.evening });
    }
    k.fixtures.box(0, 0, d / 2 - 0.45, width, 0.11, 0.86, k.pal.deck);
    for (const px of [-width / 2 + 0.12, width / 2 - 0.12]) k.walls.cylinder(px, 0, d / 2 - 0.12, 0.06, h + 0.09, k.pal.stone);
    flatRoof(k, 0, 0, width + 0.36, d - 0.32, h + 0.09, { over: 0.16, lip: 0 });
    k.roof.box(0, h + 0.23, -0.1, width * 0.62, 0.12, d * 0.4, k.pal.wall);
    return h + 0.5;
  },

  /// Scripts: a gable, two big doors and a lean-to at the side.
  workshop(k, w, d, h) {
    const body = w - 1.5, shed = 0.72;
    floor(k, 0, 0, body, d);
    walls(k, 0, 0, body, d, h, { door: 0 });
    windows(k, 0, 0, body, d, 1, { front: false });
    const door = Math.min(1.1, body * 0.3), head = Math.min(1.15, h * 0.9);
    for (const side of [-1, 1]) {
      k.walls.box(side * (door / 2 + 0.05), 0, d / 2 + 0.02, door, head, 0.06, k.accentDeep);
      k.walls.box(side * (door / 2 + 0.05), head, d / 2 + 0.03, door + 0.1, 0.07, 0.08, k.pal.stone);
    }
    gable(k, 0, 0, body, d, h + 0.09, Math.min(1.5, body * 0.3));
    const x = -w / 2 + shed / 2 + 0.02;
    k.fixtures.box(x, 0, -d * 0.12, shed, h * 0.5, d * 0.66, k.pal.stone);
    k.fixtures.box(x, h * 0.5, -d * 0.12, shed + 0.04, 0.09, d * 0.66 + 0.04, k.accent);
    for (let i = 0; i < 3; i++) k.fixtures.cylinder(w / 2 - 0.36, 0, d / 2 - 0.45 - i * 0.55, 0.22, 0.42, k.accentDeep, { segments: 10 });
    return h + 1.6;
  },

  /// Documents: columns across the front under a low pitched roof.
  library(k, w, d, h, floors) {
    const inner = d - 1.0, z = -0.5;
    hall(k, 0, z, w - 0.3, inner, h, floors);
    k.fixtures.box(0, 0, d / 2 - 0.5, w - 0.1, 0.1, 0.96, k.pal.stone);
    columns(k, d / 2 - 0.3, w - 0.4, Math.max(4, Math.round(w / 1.2) | 0) & ~1, h + 0.09);
    k.roof.box(0, h + 0.09, 0, w - 0.1, 0.16, d - 0.08, k.pal.wall);
    gable(k, 0, 0, w - 0.3, d - 0.2, h + 0.25, Math.min(1.0, w * 0.13), { over: 0.1 });
    return h + 1.35;
  },

  /// Data and media: a barrel roof and two silos beside it.
  warehouse(k, w, d, h) {
    const r = Math.min(0.66, w * 0.09), body = w - r * 4 - 0.5;
    const x = -w / 2 + body / 2;
    floor(k, x, 0, body, d);
    walls(k, x, 0, body, d, h, { door: 0 });
    windows(k, x, 0, body, d, 1, { front: false });
    k.walls.box(0, 0, d / 2 + 0.02, Math.min(1.6, body * 0.4), Math.min(1.0, h * 0.8), 0.06, k.pal.door);
    const arc = [];
    for (let i = 0; i <= 12; i++) {
      const a = Math.PI * (1 - i / 12);
      arc.push([Math.cos(a) * body / 2, Math.sin(a) * Math.min(1.35, body * 0.28)]);
    }
    k.roof.extrude(arc, x, h + 0.09, 0, d + 0.1, k.accent);
    const tall = h + 1.2;
    const sx = w / 2 - r - 0.08;
    for (const [px, pz] of [[sx, -d / 2 + r + 0.08], [sx - r * 0.9, -d / 2 + r * 3 + 0.2]]) {
      k.fixtures.cylinder(px, 0, pz, r, tall, k.pal.stone);
      k.fixtures.cylinder(px, tall * 0.62, pz, r + 0.02, 0.14, k.accentDeep);
      k.fixtures.dome(px, tall, pz, r, k.accent);
    }
    return Math.max(tall + r, h + 1.5);
  },

  /// Mixed: an L-shaped block with a flat roof and plant on it.
  office(k, w, d, h, floors) {
    const back = d * 0.62, z = -d / 2 + back / 2;
    const wing = Math.min(w * 0.36, 2.8), wx = w / 2 - wing / 2, wd = d - back;
    hall(k, 0, z, w - 0.1, back, h, floors, { door: 1.0 });
    floor(k, wx - 0.05, d / 2 - wd / 2, wing, wd);
    walls(k, wx - 0.05, d / 2 - wd / 2 - WALL / 2, wing, wd + WALL, h * 0.66);
    windows(k, wx - 0.05, d / 2 - wd / 2, wing, wd, Math.max(1, Math.floor(floors * 0.6)));
    k.fixtures.box(0, Math.min(0.85, h * 0.8), z + back / 2 + 0.28, 1.5, 0.08, 0.55, k.accentDeep);
    flatRoof(k, 0, z, w - 0.1, back, h + 0.09, { over: 0.02 });
    flatRoof(k, wx - 0.05, d / 2 - wd / 2, wing, wd, h * 0.66 + 0.09, { over: 0.02 });
    k.roof.box(-w * 0.2, h + 0.23, z, 1.0, 0.38, 0.8, k.pal.stone);
    k.roof.box(w * 0.08, h + 0.23, z - 0.2, 0.55, 0.24, 0.55, k.pal.stone);
    return h + 0.75;
  },

  /// Money: stone steps, heavy columns under a pediment, a vault at the back.
  bank(k, w, d, h, floors) {
    const tall = h + 0.35, inner = d - 1.4, z = -d / 2 + inner / 2;
    floor(k, 0, z, w - 0.5, inner);
    walls(k, 0, z, w - 0.5, inner, tall, { door: 1.0, color: k.pal.stone });
    windows(k, 0, z, w - 0.5, inner, floors, { front: false });
    for (let i = 0; i < 3; i++) k.fixtures.box(0, 0, d / 2 - 0.7 - i * 0.04, w - 0.1 - i * 0.3, 0.07 * (i + 1), 1.36 - i * 0.34, k.pal.stone);
    columns(k, d / 2 - 0.55, w - 0.7, 4, tall + 0.05, 0.19);
    k.fixtures.cylinder(0, 0.07, z - inner * 0.16, Math.min(0.8, inner * 0.24), 0.55, k.accentDeep, { segments: 24 });
    k.fixtures.cylinder(0, 0.62, z - inner * 0.16, 0.2, 0.09, k.pal.stone);
    k.roof.box(0, tall + 0.09, -0.05, w - 0.3, 0.28, d - 0.4, k.pal.stone);
    k.roof.extrude([[-(w - 0.3) / 2, 0], [(w - 0.3) / 2, 0], [0, 0.95]], 0, tall + 0.37, d / 2 - 0.55, 0.6, k.pal.stone);
    k.roof.box(0, tall + 0.37, -0.45, w - 0.9, 0.2, d - 1.6, k.accent);
    return tall + 1.4;
  },

  /// Research: a glass dome on a flat roof, a tank and two flues.
  laboratory(k, w, d, h, floors) {
    const body = w - 1.5, x = -0.0;
    hall(k, x, 0, body, d, h, floors);
    flatRoof(k, x, 0, body, d, h + 0.09, { over: 0.02 });
    const r = Math.min(body, d) * 0.3;
    k.roof.cylinder(x - body * 0.12, h + 0.23, 0, r, 0.18, k.pal.stone);
    k.roof.dome(x - body * 0.12, h + 0.41, 0, r * 0.94, k.pal.evening ? k.pal.lit : k.pal.glass, { glass: k.pal.evening });
    for (let i = 0; i < 2; i++) k.roof.cylinder(body * 0.3, h + 0.23, -d * 0.22 + i * 0.55, 0.14, 0.85, k.accentDeep, { segments: 10 });
    const tx = -w / 2 + 0.4;
    k.fixtures.cylinder(tx, 0, -d * 0.18, 0.36, h * 0.85, k.pal.stone);
    k.fixtures.dome(tx, h * 0.85, -d * 0.18, 0.36, k.accent);
    k.fixtures.box(w / 2 - 0.4, 0, d * 0.12, 0.66, 0.6, d * 0.45, k.pal.stone);
    k.fixtures.box(w / 2 - 0.4, 0.6, d * 0.12, 0.7, 0.08, d * 0.45 + 0.04, k.accent);
    return h + 0.45 + r;
  },

  /// Watching: a round tower with a slit dome, and a low wing to the door.
  observatory(k, w, d, h) {
    const r = Math.min(d / 2 - 0.08, w * 0.3);
    const cx = -w / 2 + r + 0.08, low = Math.min(h, 1.0);
    const tall = h + 0.55;
    k.fixtures.cylinder(cx, 0, 0, r, 0.07, k.floorColor, { segments: 32, edges: false });
    // A ring wall: the drum is open inside when the dome is off.
    const ring = new k.T.Shape();
    ring.absarc(0, 0, r, 0, Math.PI * 2, false);
    const hole = new k.T.Path();
    hole.absarc(0, 0, r - WALL, 0, Math.PI * 2, true);
    ring.holes.push(hole);
    const drum = new k.T.ExtrudeGeometry(ring, { depth: tall, bevelEnabled: false, curveSegments: 16 });
    drum.rotateX(-Math.PI / 2);
    drum.translate(cx, 0, 0);
    k.walls.add(drum, k.pal.wall);
    k.fixtures.cylinder(cx, 0, 0, r * 0.18, 0.8, k.accentDeep);
    const right = w / 2 - 0.05, left = cx + r - 0.2;
    const x = (left + right) / 2, len = right - left;
    hall(k, x, d * 0.1, len, d * 0.66, low, 1, { door: 0 });
    k.walls.box(Math.max(0, left + 0.6), 0, d * 0.43 + 0.02, 0.8, low * 0.75, 0.05, k.pal.door);
    flatRoof(k, x, d * 0.1, len, d * 0.66, low + 0.09, { over: 0.02, lip: 0 });
    k.roof.cylinder(cx, tall, 0, r + 0.08, 0.16, k.pal.stone, { segments: 32 });
    k.roof.dome(cx, tall + 0.16, 0, r, k.accent);
    const slit = new k.T.TorusGeometry(r + 0.005, 0.11, 4, 20, Math.PI * 0.55);
    slit.rotateY(-Math.PI / 2);
    slit.translate(cx, tall + 0.16, 0);
    k.roof.add(slit, k.pal.door, { edges: false });
    return tall + 0.2 + r;
  },

  /// Uptime: a tall banded tower with a lantern, and the keeper's house.
  lighthouse(k, w, d, h) {
    const r = Math.min(0.8, d * 0.26), cx = -w / 2 + r + 0.3, cz = -d * 0.08;
    const tall = h + 2.8, bands = 5;
    k.fixtures.cylinder(cx, 0, cz, r + 0.25, 0.14, k.pal.stone, { segments: 24 });
    for (let i = 0; i < bands; i++) {
      const at = (j) => r * (1 - 0.38 * (j / bands));
      k.fixtures.cylinder(cx, 0.14 + (i * tall) / bands, cz, at(i), tall / bands, i % 2 ? k.accent : k.pal.wall, { top: at(i + 1) });
    }
    k.roof.cylinder(cx, tall + 0.14, cz, r * 0.86, 0.1, k.pal.stone);
    k.roof.cylinder(cx, tall + 0.24, cz, r * 0.48, 0.5, k.pal.evening ? k.pal.lit : k.pal.glass, { glass: k.pal.evening, segments: 8 });
    k.roof.cylinder(cx, tall + 0.74, cz, r * 0.62, 0.42, k.accentDeep, { top: 0.04, segments: 12 });
    const low = Math.min(h, 0.95), house = w / 2 - (cx + r + 0.3), x = w / 2 - house / 2 - 0.08;
    hall(k, x, d * 0.08, house, d * 0.68, low, 1, { door: 0 });
    k.walls.box(Math.max(0, x - house / 2 + 0.5), 0, d * 0.42 + 0.02, 0.75, low * 0.75, 0.05, k.pal.door);
    gable(k, x, d * 0.08, house, d * 0.68, low + 0.09, 0.6);
    return tall + 1.2;
  },

  /// Print: a long shed with skylights, a loading dock and rolls of paper.
  printshop(k, w, d, h) {
    const inner = d - 1.15, z = -d / 2 + inner / 2, low = Math.max(0.95, h * 0.78);
    floor(k, 0, z, w - 0.2, inner);
    walls(k, 0, z, w - 0.2, inner, low, { door: 1.0 });
    windows(k, 0, z, w - 0.2, inner, 1, { door: 1.2 });
    flatRoof(k, 0, z, w - 0.2, inner, low + 0.09, { over: 0.04, lip: 0 });
    const n = 3;
    for (let i = 0; i < n; i++) {
      const x = -w / 2 + ((i + 0.5) * w) / n;
      k.roof.extrude([[-inner * 0.36, 0], [inner * 0.36, 0], [0, 0.55]], x, low + 0.23, z, 0.9, k.pal.evening ? k.pal.lit : k.pal.glass,
        { along: "x", glass: k.pal.evening });
    }
    k.fixtures.box(-w * 0.27, 0, d / 2 - 0.55, w * 0.34, 0.24, 1.05, k.pal.stone);
    for (let i = 0; i < 3; i++) {
      const roll = new k.T.CylinderGeometry(0.34, 0.34, 0.75, 16);
      roll.rotateX(Math.PI / 2);
      roll.translate(w * 0.17 + i * 0.74, 0.34, d / 2 - 0.55);
      k.fixtures.add(roll, k.pal.paper);
      const core = new k.T.CylinderGeometry(0.1, 0.1, 0.78, 10);
      core.rotateX(Math.PI / 2);
      core.translate(w * 0.17 + i * 0.74, 0.34, d / 2 - 0.55);
      k.fixtures.add(core, k.accentDeep, { edges: false });
    }
    return low + 0.85;
  },

  /// People: a hipped roof, a veranda with tables, a flag.
  clubhouse(k, w, d, h) {
    const inner = d * 0.6, z = -d / 2 + inner / 2 + 0.05, width = w - 1.0, low = Math.min(h, 1.25);
    hall(k, -0.0, z, width, inner, low, 1);
    const deck = d - inner - 0.1;
    k.fixtures.box(0, 0, d / 2 - deck / 2, w - 0.2, 0.14, deck, k.pal.deck);
    for (const x of [-width / 2, -width / 6, width / 6, width / 2]) k.fixtures.cylinder(x, 0.14, z + inner / 2 + 0.42, 0.05, low - 0.05, k.pal.stone);
    for (const x of [-width * 0.32, width * 0.32]) {
      k.fixtures.cylinder(x, 0.14, d / 2 - 0.42, 0.07, 0.28, k.accentDeep);
      k.fixtures.cylinder(x, 0.42, d / 2 - 0.42, 0.3, 0.05, k.pal.paper);
    }
    k.roof.box(0, low + 0.09, z + 0.28, width + 0.24, 0.08, inner + 0.6, k.accent);
    const hip = new k.T.CylinderGeometry(0.28, Math.SQRT1_2, 0.95, 4, 1);
    hip.rotateY(Math.PI / 4);
    hip.scale(width + 0.1, 1, inner + 0.1);
    hip.translate(0, low + 0.17 + 0.475, z);
    const faceted = hip.toNonIndexed();
    faceted.computeVertexNormals();
    hip.dispose();
    k.roof.add(faceted, k.accent);
    const px = w / 2 - 0.2;
    k.fixtures.cylinder(px, 0, -d / 2 + 0.3, 0.045, low + 2.2, k.pal.stone, { segments: 8 });
    k.fixtures.box(px - 0.34, low + 1.75, -d / 2 + 0.3, 0.62, 0.4, 0.04, k.accent);
    return low + 2.2;
  },
};

export const KIND_NAMES = Object.keys(KINDS);

/// The accent hue of a scope, from its name. The warm third of the wheel is
/// left out: amber and red say "trouble" on this page and nothing else does.
export function hueOf(id) {
  let hash = 2166136261;
  for (const c of String(id)) hash = Math.imul(hash ^ c.codePointAt(0), 16777619);
  return 105 + ((hash >>> 0) % 210);
}

/// One building as groups ready to place. `pal` carries the theme's colours,
/// already linear.
export function building(T, { id, kind, w, d, floors }, pal, materials, hue = hueOf(id)) {
  let seed = hueOf(id) * 2654435761;
  const k = {
    T, pal,
    accent: new T.Color().setHSL(hue / 360, pal.saturation, pal.accent).convertSRGBToLinear(),
    accentDeep: new T.Color().setHSL(hue / 360, pal.saturation, pal.accent - 0.14).convertSRGBToLinear(),
    floorColor: new T.Color().setHSL(hue / 360, pal.saturation * 0.7, pal.floor).convertSRGBToLinear(),
    walls: new Batch(T), fixtures: new Batch(T), roof: new Batch(T),
    random: () => ((seed = (Math.imul(seed, 48271) + 1) >>> 0) / 4294967296),
  };
  const h = BASE + Math.max(1, floors) * FLOOR;
  const top = (KINDS[kind] || KINDS.office)(k, w, d, h, floors);
  return {
    walls: k.walls.build(materials),
    fixtures: k.fixtures.build(materials),
    roof: k.roof.build(materials),
    top, height: h,
  };
}
