//! What moves and changes in the site plan's model (#413): the floor of a
//! building or yard, the vans, and the markers over trouble. `site-work.js`
//! decides where everything is; this draws it from the same batches the
//! buildings are made of.

import { Batch } from "./site-kinds.js";
import { furnitureFor } from "./site-work.js";

const FLOOR_Y = 0.08;
const LOW = 0.2;          // a room's wall: high enough to read, low enough to see over

/// A person, standing on `(x, z)`: what is worked at, not who.
function figure(batch, x, z, color, pal) {
  batch.cylinder(x, FLOOR_Y, z, 0.2, 0.42, color, { segments: 14 });
  batch.cylinder(x, FLOOR_Y + 0.42, z, 0.1, 0.08, pal.paper, { segments: 10, edges: false });
  batch.dome(x, FLOOR_Y + 0.5, z, 0.15, color);
}

function desk(batch, x, z, pal, lit) {
  batch.box(x, FLOOR_Y, z, 0.62, 0.2, 0.3, pal.stone);
  batch.box(x, FLOOR_Y + 0.2, z, 0.66, 0.04, 0.34, lit ? pal.lit : pal.paper, { glass: lit, edges: false });
  batch.box(x, FLOOR_Y + 0.24, z - 0.09, 0.26, 0.17, 0.03, pal.door, { edges: false });
}

/// Scenery along a room's back wall, as much as fits.
function furniture(batch, room, pal) {
  const kind = furnitureFor(room.name);
  const usable = room.w - 0.3;
  const n = Math.floor(usable / (kind === "desk" ? 1.0 : 0.62));
  if (room.d < 0.75) return;
  for (let i = 0; i < Math.min(4, n); i++) {
    const x = room.x + 0.15 + ((i + 0.5) * usable) / Math.min(4, n);
    const z = room.z + 0.34;
    if (kind === "desk") desk(batch, x, z, pal, false);
    else if (kind === "shelf") {
      batch.box(x, FLOOR_Y, z - 0.08, 0.5, 0.34, 0.16, pal.timber);
      batch.box(x, FLOOR_Y + 0.12, z, 0.44, 0.04, 0.03, pal.paper, { edges: false });
      batch.box(x, FLOOR_Y + 0.24, z, 0.44, 0.04, 0.03, pal.paper, { edges: false });
    } else {
      batch.box(x, FLOOR_Y, z, 0.44, 0.3, 0.34, pal.zinc);
      batch.box(x, FLOOR_Y + 0.3, z, 0.36, 0.05, 0.26, pal.stone, { edges: false });
    }
  }
}

/// One floor as a group, in the building's own coordinates. `look` carries the
/// accent and the two trouble colours.
export function floorGroup(T, plan, pal, materials, look) {
  const batch = new Batch(T);
  for (const r of plan.rooms) {
    const t = 0.05;
    const wall = (x, z, w, d) => batch.box(x, FLOOR_Y - 0.01, z, w, LOW, d, pal.wall, { edges: false });
    wall(r.x + r.w / 2, r.z + t / 2, r.w, t);
    wall(r.x + t / 2, r.z + r.d / 2, t, r.d);
    wall(r.x + r.w - t / 2, r.z + r.d / 2, t, r.d);
    // The front wall of a room has its doorway.
    const door = Math.min(0.6, r.w * 0.5), half = (r.w - door) / 2;
    wall(r.x + half / 2, r.z + r.d - t / 2, half, t);
    wall(r.x + r.w - half / 2, r.z + r.d - t / 2, half, t);
    furniture(batch, r, pal);
  }
  for (const s of plan.desks) desk(batch, s.x, s.z, pal, plan.figures.some((f) => f.key === `desk:${s.agent}`));
  for (const f of plan.figures) {
    if (f.ready) {
      figure(batch, f.x, f.z, pal.zinc, pal);
      continue;
    }
    if (!plan.yard || f.place === "gate") desk(batch, f.x, f.z - 0.34, pal, true);
    // A lit disc under whoever is at work, so it is found at a glance.
    batch.cylinder(f.x, FLOOR_Y - 0.01, f.z, 0.44, 0.02, f.tone ? look.warn : pal.lit, { glass: true, edges: false });
    figure(batch, f.x, f.z, f.tone ? look.warn : look.accent, pal);
  }
  for (const { from, to } of plan.links) {
    const length = Math.hypot(to[0] - from[0], to[1] - from[1]);
    const g = new T.BoxGeometry(length, 0.015, 0.045);
    g.rotateY(-Math.atan2(to[1] - from[1], to[0] - from[0]));
    g.translate((from[0] + to[0]) / 2, FLOOR_Y + LOW, (from[1] + to[1]) / 2);
    batch.add(g, look.accent, { glass: true, edges: false });
    batch.cylinder(to[0], FLOOR_Y + LOW - 0.02, to[1], 0.09, 0.04, look.accent, { glass: true, edges: false });
  }
  // The inspection gate: two posts and a beam.
  if (plan.figures.some((f) => f.place === "gate")) {
    const { x, z } = plan.gate;
    for (const side of [-0.42, 0.42]) batch.box(x + side, FLOOR_Y, z, 0.08, 0.8, 0.08, pal.door);
    batch.box(x, FLOOR_Y + 0.8, z, 0.94, 0.09, 0.1, look.accent);
  }
  for (const c of plan.crates) {
    batch.box(c.x, FLOOR_Y, c.z, 0.42, 0.34, 0.42, pal.timber);
    batch.box(c.x, FLOOR_Y + 0.34, c.z, 0.42, 0.012, 0.07, pal.door, { edges: false });
  }
  for (const p of plan.parcels) {
    batch.box(p.x, FLOOR_Y, p.z, 0.38, 0.22, 0.34, pal.paper);
    batch.box(p.x, FLOOR_Y + 0.22, p.z, 0.08, 0.012, 0.34, look.accent, { edges: false });
  }
  if (plan.failed.length) {
    const xs = plan.failed.map((c) => c.x), zs = plan.failed.map((c) => c.z);
    batch.box(xs[0], FLOOR_Y - 0.02, (Math.min(...zs) + Math.max(...zs)) / 2, 0.6, 0.02, Math.max(...zs) - Math.min(...zs) + 0.55, look.fault, { glass: true, edges: false });
    for (const c of plan.failed) batch.box(c.x, FLOOR_Y, c.z, 0.44, 0.4, 0.44, look.fault, { glass: true });
  }
  return batch.build(materials, { cast: false });
}

/// One van, its nose along `+x`: a cab, a load bed in the colour of where it
/// is going, and a flat shadow of its own so that driving changes no shadow
/// map.
export function vanGroup(T, pal, materials, look, { color, waiting, parcel, self }) {
  const batch = new Batch(T);
  const size = self ? 0.95 : 1.25;
  batch.box(0, 0.02, 0, 1.08 * size, 0.012, 0.6 * size, pal.edge, { glass: true, edges: false });
  batch.box(-0.14 * size, 0.14, 0, 0.66 * size, 0.42 * size, 0.5 * size, color);
  batch.box(0.36 * size, 0.14, 0, 0.3 * size, 0.3 * size, 0.48 * size, pal.paper);
  batch.box(0.47 * size, 0.29, 0, 0.09 * size, 0.13 * size, 0.42 * size, pal.pane, { edges: false });
  for (const x of [-0.32, 0.32]) {
    for (const z of [-0.26, 0.26]) {
      const wheel = new T.CylinderGeometry(0.11, 0.11, 0.08, 10);
      wheel.rotateX(Math.PI / 2);
      wheel.translate(x * size, 0.11, z * size);
      batch.add(wheel, pal.door, { edges: false });
    }
  }
  if (parcel) batch.box(-0.14 * size, 0.14 + 0.42 * size, 0, 0.3, 0.2, 0.3, parcel === "failed" ? look.fault : pal.timber);
  if (pal.evening) for (const z of [-0.16, 0.16]) batch.box(0.52 * size, 0.2, z * size, 0.02, 0.07, 0.09, pal.lit, { glass: true, edges: false });
  if (waiting) batch.box(-0.14 * size, 0.62 * size + 0.2, 0, 0.22, 0.22, 0.22, look.warn, { glass: true });
  return batch.build(materials, { cast: false, receive: false });
}

/// The marker over a place with a problem: a mast, a diamond and a frame on
/// the ground, all unlit so that they are the same colour day and evening.
/// A place where work is going on has the frame alone, thinner and unmarked.
export function markerGroup(T, { box, top }, color, { beacon: marked = true } = {}) {
  const group = new T.Group();
  const material = new T.MeshBasicMaterial({ color: color.clone() });
  const add = (geometry, x, y, z, to = group) => {
    const mesh = new T.Mesh(geometry, material);
    mesh.position.set(x, y, z);
    to.add(mesh);
    return mesh;
  };
  group.userData.material = material;
  const m = 0.34, t = marked ? 0.3 : 0.16;
  const w = box.w + m * 2, d = box.h + m * 2;
  add(new T.BoxGeometry(w + t, 0.06, t), 0, 0.06, -d / 2);
  add(new T.BoxGeometry(w + t, 0.06, t), 0, 0.06, d / 2);
  add(new T.BoxGeometry(t, 0.06, d), -w / 2, 0.06, 0);
  add(new T.BoxGeometry(t, 0.06, d), w / 2, 0.06, 0);
  if (!marked) return group;
  // The beacon is scaled with the zoom, so it has its own group.
  const beacon = new T.Group();
  add(new T.CylinderGeometry(0.06, 0.06, 1.1, 8), 0, 0.55, 0, beacon);
  add(new T.OctahedronGeometry(0.72), 0, 1.75, 0, beacon).scale.y = 1.2;
  // Off centre: from above it stands on a corner, not over the floor.
  beacon.position.set(box.w / 2 - 0.2, top, -box.h / 2 + 0.2);
  group.add(beacon);
  group.userData.beacon = beacon;
  return group;
}
