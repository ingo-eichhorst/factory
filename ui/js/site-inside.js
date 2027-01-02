//! What moves and changes in the site plan's model (#413): the floor of a
//! building or yard, the vans, and the markers over trouble. `site-work.js`
//! decides where everything is; this draws it from the same batches the
//! buildings are made of.

import { Batch } from "./site-kinds.js";
import { furnitureFor, NAME_STRIP } from "./site-work.js";

const FLOOR_Y = 0.08;
const LOW = 0.2;          // a room's wall: high enough to read, low enough to see over
const BIG = 1.3;          // people and furniture, against the floor they are on

/// A person, standing on `(x, z)`: what is worked at, not who.
function figure(batch, x, z, color, pal) {
  batch.cylinder(x, FLOOR_Y, z, 0.2 * BIG, 0.42 * BIG, color, { segments: 14 });
  batch.cylinder(x, FLOOR_Y + 0.42 * BIG, z, 0.1 * BIG, 0.08 * BIG, pal.paper, { segments: 10, edges: false });
  batch.dome(x, FLOOR_Y + 0.5 * BIG, z, 0.15 * BIG, color);
}

/// One that should be up and is not: no person, only the place it left.
function missing(batch, x, z, color, pal) {
  batch.cylinder(x, FLOOR_Y, z, 0.2 * BIG, 0.1, color, { segments: 14 });
  batch.cylinder(x, FLOOR_Y + 0.1, z, 0.1 * BIG, 0.02, pal.paper, { segments: 14, edges: false });
}

/// A place in a yard: a low kerb around it.
function marked(batch, r, pal) {
  const t = 0.05, edge = (x, z, w, d) => batch.box(x, FLOOR_Y - 0.01, z, w, 0.04, d, pal.stone, { edges: false });
  edge(r.x + r.w / 2, r.z + 0.06, r.w - 0.12, t);
  edge(r.x + r.w / 2, r.z + r.d - 0.06, r.w - 0.12, t);
  edge(r.x + 0.06, r.z + r.d / 2, t, r.d - 0.12);
  edge(r.x + r.w - 0.06, r.z + r.d / 2, t, r.d - 0.12);
}

/// Where nobody works at anything: a round table and two seats.
function table(batch, room, pal) {
  const x = room.x + Math.min(room.w - 0.5, 0.55), z = room.z + NAME_STRIP + 0.2;
  if (room.w < 1.6 || room.d < 1.5) return;
  batch.cylinder(x, FLOOR_Y, z, 0.24, 0.26, pal.timber, { segments: 14 });
  for (const off of [-0.38, 0.38]) batch.cylinder(x + off, FLOOR_Y, z, 0.1, 0.16, pal.stone, { segments: 10, edges: false });
}

function desk(batch, x, z, pal, lit) {
  batch.box(x, FLOOR_Y, z, 0.62 * BIG, 0.2 * BIG, 0.3 * BIG, pal.stone);
  batch.box(x, FLOOR_Y + 0.2 * BIG, z, 0.66 * BIG, 0.05, 0.34 * BIG, lit ? pal.lit : pal.paper, { glass: lit, edges: false });
  batch.box(x, FLOOR_Y + 0.2 * BIG + 0.05, z - 0.11, 0.3 * BIG, 0.2 * BIG, 0.04, pal.door, { edges: false });
  batch.box(x, FLOOR_Y, z + 0.36, 0.24, 0.16, 0.22, pal.zinc, { edges: false });
}

/// One piece of a room's furnishing, by what its folder likely holds.
function piece(batch, kind, x, z, pal) {
  if (kind === "desk") desk(batch, x, z, pal, false);
  else if (kind === "shelf") {
    batch.box(x, FLOOR_Y, z - 0.08, 0.72, 0.48, 0.2, pal.timber);
    for (const up of [0.12, 0.3]) batch.box(x, FLOOR_Y + up, z + 0.03, 0.62, 0.06, 0.04, pal.paper, { edges: false });
  } else {
    batch.box(x, FLOOR_Y, z, 0.66, 0.42, 0.5, pal.zinc);
    batch.box(x, FLOOR_Y + 0.42, z, 0.52, 0.07, 0.38, pal.stone, { edges: false });
  }
}

/// Two or three pieces a room, by its size, clear of the strip along its back
/// wall where the name lies; in a second row where the room is deep and narrow.
function furniture(batch, room, pal, figures) {
  if (room.common) return table(batch, room, pal);
  const kind = furnitureFor(room.name);
  const across = Math.floor((room.w - 0.25) / 0.95);
  // A desk reaches 0.22 behind its middle and its chair 0.47 in front.
  const first = NAME_STRIP + 0.25;
  const deep = Math.floor((room.d - first - 0.55) / 0.85) + 1;
  if (across < 1 || deep < 1) return;
  const want = room.w * room.d > 7 ? 3 : 2;
  const cols = Math.min(want, across);
  for (let i = 0; i < Math.min(want, across * deep); i++) {
    const row = Math.floor(i / cols);
    const x = room.x + 0.12 + (((i % cols) + 0.5) * (room.w - 0.24)) / cols, z = room.z + first + row * 0.85;
    // Nobody stands in a shelf, nor a desk of theirs (0.46 behind) in another.
    if (figures.some((f) => Math.abs(f.x - x) < 0.8 && Math.abs(f.z - 0.2 - z) < 0.6)) continue;
    piece(batch, kind, x, z, pal);
  }
}

/// One floor as a group, in the building's own coordinates. `look` carries the
/// accent and the two trouble colours.
export function floorGroup(T, plan, pal, materials, look) {
  const batch = new Batch(T);
  for (const r of plan.rooms) {
    if (plan.yard) {
      // The same places in the open: a kerb around each, and nothing to hide
      // behind.
      marked(batch, r, pal);
      furniture(batch, r, pal, plan.figures);
      continue;
    }
    const t = 0.05;
    const wall = (x, z, w, d) => batch.box(x, FLOOR_Y - 0.01, z, w, LOW, d, pal.wall, { edges: false });
    wall(r.x + r.w / 2, r.z + t / 2, r.w, t);
    wall(r.x + t / 2, r.z + r.d / 2, t, r.d);
    wall(r.x + r.w - t / 2, r.z + r.d / 2, t, r.d);
    // The front wall of a room has its doorway.
    const door = Math.min(0.6, r.w * 0.5), half = (r.w - door) / 2;
    wall(r.x + half / 2, r.z + r.d - t / 2, half, t);
    wall(r.x + r.w - half / 2, r.z + r.d - t / 2, half, t);
    furniture(batch, r, pal, plan.figures);
  }
  for (const f of plan.figures) {
    // Up and at rest: no desk, no light, and grey.
    if (f.idle) {
      figure(batch, f.x, f.z, pal.zinc, pal);
      continue;
    }
    const color = f.tone ? look[f.tone] : look.accent;
    // A lit disc under whoever is at work or in trouble, so it is found at a
    // glance.
    batch.cylinder(f.x, FLOOR_Y - 0.01, f.z, f.tone === "fault" ? 0.36 : 0.56, 0.02, f.tone ? color : pal.lit, { glass: true, edges: false });
    if (f.tone === "fault") missing(batch, f.x, f.z, color, pal);
    else {
      desk(batch, f.x, f.z - 0.46, pal, true);
      figure(batch, f.x, f.z, color, pal);
    }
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
  if (plan.figures.some((f) => f.key === "gate")) {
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

/// A frame on the ground around a place, `x0..x1` by `z0..z1` from its centre:
/// the mark of trouble, or of the selection. Its bars are one unit thick and
/// are scaled by `sizeFrame`, so that they are as wide on the screen at every
/// zoom.
export function frameGroup(T, { w, d }, color) {
  const group = new T.Group();
  const material = new T.MeshBasicMaterial({ color: color.clone() });
  group.userData.material = material;
  group.userData.bars = [];
  for (const [x, z, along] of [[0, -d / 2, w], [0, d / 2, w], [-w / 2, 0, 0], [w / 2, 0, 0]]) {
    const bar = new T.Mesh(new T.BoxGeometry(1, 0.05, 1), material);
    bar.position.set(x, 0.06, z);
    group.add(bar);
    group.userData.bars.push({ bar, along, across: along ? 0 : d });
  }
  return group;
}

/// Make a frame's bars `x` wide where they run north-south and `z` where they
/// run east-west: from the side the two are foreshortened differently.
export function sizeFrame(group, x, z) {
  for (const { bar, along, across } of group.userData.bars) {
    bar.scale.set(along ? along + x : x, 1, along ? z : across);
  }
}

/// The trees and hedges `site-model.js` placed, each shape drawn once however
/// many stand. Muted, and never a colour that says something.
export function plants(T, list, pal, materials, levelAt) {
  const group = new T.Group();
  const shape = (geometry, up, color) => {
    geometry.translate(0, up, 0);
    return { geometry, material: new T.MeshStandardMaterial({ color: color.clone(), roughness: 1, flatShading: true }) };
  };
  const trunk = () => shape(new T.CylinderGeometry(0.07, 0.09, 0.3, 5), 0.15, pal.timber);
  const kinds = {
    tree: [trunk(), shape(new T.IcosahedronGeometry(0.46, 0), 0.62, pal.leaf)],
    pine: [trunk(), shape(new T.ConeGeometry(0.4, 1.0, 7), 0.74, pal.pine)],
    bush: [shape(new T.IcosahedronGeometry(0.3, 0), 0.17, pal.leaf)],
    hedge: [shape(new T.BoxGeometry(0.72, 0.28, 0.26), 0.14, pal.pine)],
  };
  const at = new T.Matrix4(), turn = new T.Quaternion(), size = new T.Vector3(), point = new T.Vector3();
  for (const [kind, parts] of Object.entries(kinds)) {
    const here = list.filter((p) => p.kind === kind);
    if (!here.length) continue;
    for (const { geometry, material } of parts) {
      const mesh = new T.InstancedMesh(geometry, material, here.length);
      here.forEach((p, i) => {
        point.set(p.x, levelAt(p.x, p.y), p.y);
        size.setScalar(p.size);
        mesh.setMatrixAt(i, at.compose(point, turn, size));
      });
      mesh.castShadow = true;
      mesh.receiveShadow = true;
      group.add(mesh);
    }
  }
  return group;
}
