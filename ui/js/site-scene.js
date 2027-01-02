//! The site plan's one drawing (#413): a three.js model on a table, looked at
//! from above with the roofs off, or from the side with them on. It draws what
//! `site.js` hands it and reads nothing itself.
//!
//! Frames are drawn only while something is moving: the camera, a roof, a
//! drag, or a van. Labels are real buttons laid over the canvas, so their text is sharp
//! and the keyboard and a screen reader reach every building and area.
//!
//! three.js is vendored (`ui/vendor/three.min.js`, r128) and loaded on first
//! use; a browser without WebGL gets `null` from `createScene` and the page
//! says why.

import {
  ROAD, DRIVE, greenery, levelOf, VIEWS, frameCamera, siteCamera, layoutLabels, placeNote,
} from "./site-model.js";
import { Batch, building } from "./site-kinds.js";
import { DOING, floorPlan, poses } from "./site-work.js";
import { floorGroup, vanGroup, frameGroup, sizeFrame, plants } from "./site-inside.js";

const STILL = () => !!window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
const TRAVEL_MS = 750;
/// Screen widths, in pixels: the frames of trouble and selection, and the
/// least a van is long.
const FRAME_PX = 2.5;
const VAN_PX = 19;

async function loadThree() {
  if (window.THREE) return window.THREE;
  await new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = "/ui/vendor/three.min.js";
    script.onload = resolve;
    script.onerror = () => reject(new Error("three.js did not load"));
    document.head.appendChild(script);
  });
  return window.THREE;
}

/// The theme's colours for the model, read from the page's custom properties.
function readPalette(T) {
  const style = getComputedStyle(document.documentElement);
  const text = (name) => style.getPropertyValue(`--site-${name}`).trim();
  const colour = (name) => new T.Color(text(name)).convertSRGBToLinear();
  const number = (name) => Number.parseFloat(text(name));
  const pal = { evening: text("evening") === "1" };
  for (const name of ["table", "ground", "area1", "area2", "area3", "kerb", "road", "line", "drive", "yard",
    "wall", "stone", "door", "pane", "glass", "zinc", "slate", "timber", "copper", "lit", "deck", "deckfloor", "paper", "edge", "mark", "warn", "fault", "leaf", "pine", "sky", "bounce", "sun"]) pal[name] = colour(name);
  for (const name of ["saturation", "accent", "floor", "sun-strength", "sky-strength", "edge-strength"]) pal[name] = number(name);
  return pal;
}

export async function createScene({ canvas, labels, onSelect, onLabel = onSelect, onVan, onAgent, onCrowd }) {
  let T, renderer;
  try {
    T = await loadThree();
    renderer = new T.WebGLRenderer({ canvas, antialias: true });
    if (!renderer.getContext()) throw new Error("no WebGL context");
  } catch (e) {
    console.warn("[factory] the site plan's drawing is unavailable:", e);
    return null;
  }
  renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
  renderer.outputEncoding = T.sRGBEncoding;
  renderer.shadowMap.enabled = true;
  renderer.shadowMap.type = T.PCFSoftShadowMap;
  // The model stands still between changes, and so do its shadows.
  renderer.shadowMap.autoUpdate = false;

  const scene = new T.Scene();
  const camera = new T.PerspectiveCamera(30, 1, 1, 1000);
  const hemisphere = new T.HemisphereLight(0xffffff, 0x888888, 0.6);
  const sun = new T.DirectionalLight(0xffffff, 0.6);
  sun.castShadow = true;
  sun.shadow.mapSize.set(2048, 2048);
  sun.shadow.bias = -0.0004;
  sun.shadow.normalBias = 0.03;
  sun.shadow.radius = 3;
  scene.add(hemisphere, sun, sun.target);
  const raycaster = new T.Raycaster();

  let pal = null, materials = null, data = null;
  let world = null, ring = null;
  let buildings = new Map();    // id -> { group, parts, open, box }
  let picks = [];               // meshes a click can name
  let tags = new Map();         // label key -> { el, place, rank, size }
  let vanScale = 1;             // how much larger than built the vans are drawn
  let floors = new Map();       // place key -> { group, plan, notes }
  let markers = new Map();      // place key -> marker group
  const vans = new Map();       // run id -> { group, sig, el, crate }
  let view = "above", side = 0; // `side`: 0 from above, 1 from the side
  let cam = { tx: 0, tz: 0, span: 30, ...VIEWS.above };
  let tween = null, raf = 0, selected = null, hovered = null;
  let width = 1, height = 1, moved = false;
  let running = true;           // false while the page is off screen
  let drawn = 0;                // frames so far, for `stats`
  let covered = 0;              // how much of the right edge the drawer is over

  // ------------------------------------------------------------------ building

  function clear() {
    if (!world) return;
    // Geometry always; materials too where a part brought its own -- the
    // shared three live until the next palette.
    const shared = new Set(Object.values(materials || {}));
    world.traverse((o) => {
      o.geometry?.dispose();
      if (o.material && !shared.has(o.material)) o.material.dispose();
      if (o.isInstancedMesh) o.dispose();
    });
    scene.remove(world);
    world = null;
  }

  function makeMaterials() {
    materials?.matte.dispose();
    materials?.glass.dispose();
    materials?.edge.dispose();
    materials = {
      matte: new T.MeshStandardMaterial({ vertexColors: true, roughness: 1, metalness: 0, polygonOffset: true, polygonOffsetFactor: 1, polygonOffsetUnits: 1 }),
      glass: new T.MeshBasicMaterial({ vertexColors: true, polygonOffset: true, polygonOffsetFactor: 1, polygonOffsetUnits: 1 }),
      edge: new T.LineBasicMaterial({ color: pal.edge.clone().convertLinearToSRGB(), transparent: true, opacity: pal["edge-strength"] }),
    };
  }

  /// The ground, the areas on it, their kerbs, the streets and the gates, as
  /// one batch: it never moves. Each level of nesting lies a step higher.
  function ground(site) {
    const batch = new Batch(T);
    const flat = (x, z, w, d, y, color, options) => batch.box(x, y - 0.3, z, w, 0.3, d, color, options);
    const tints = [pal.ground, pal.area1, pal.area2, pal.area3];
    const areas = new Map(site.areas.map((a) => [a.id, a]));
    for (const a of site.areas) {
      const y = levelOf(a);
      flat(a.x + a.w / 2, a.y + a.h / 2, a.w, a.h, y, tints[Math.min(a.depth, tints.length - 1)], { edges: false });
      const gate = site.nodes.get(`gate:${a.id ?? ""}`);
      const gap = ROAD + 0.5;
      const kerb = (x, z, w, d) => batch.box(x, y, z, w, 0.14, d, pal.kerb);
      const t = 0.16;
      kerb(a.x + a.w / 2, a.y + t / 2, a.w, t);
      kerb(a.x + t / 2, a.y + a.h / 2, t, a.h - t * 2);
      kerb(a.x + a.w - t / 2, a.y + a.h / 2, t, a.h - t * 2);
      const left = gate.x - gap / 2 - a.x, right = a.x + a.w - gate.x - gap / 2;
      kerb(a.x + left / 2, a.y + a.h - t / 2, left, t);
      kerb(a.x + a.w - right / 2, a.y + a.h - t / 2, right, t);
      const main = a.depth === 0;
      if (main) batch.box(gate.x, y + 1.15, a.y + a.h - t / 2, gap + 0.4, 0.16, 0.2, pal.stone);
      for (const s of [-1, 1]) batch.box(gate.x + s * (gap / 2 + 0.06), y, a.y + a.h - t / 2, 0.28, main ? 1.15 : 0.62, 0.28, pal.stone);
    }
    // Streets: a kerb strip, the asphalt over it, the centre line on top --
    // three heights a hair apart, so nothing flickers against anything else.
    for (const edge of site.edges) {
      const a = site.nodes.get(edge.a), b = site.nodes.get(edge.b);
      const owner = areas.get(edge.owner);
      const y = levelOf(owner) + (a.main || b.main ? -0.005 : 0);
      const road = edge.kind === "road";
      const wide = road ? ROAD : DRIVE;
      const flatRun = Math.abs(a.y - b.y) < 0.002;
      const length = Math.abs(flatRun ? b.x - a.x : b.y - a.y);
      // A strip reaches half its width past each end to close the corners,
      // but not past a street's end, which is rounded off instead.
      const first = flatRun ? (a.x < b.x ? a : b) : (a.y < b.y ? a : b);
      const second = first === a ? b : a;
      const strip = (w, grow, h, color) => {
        const before = first.end ? 0 : grow / 2, after = second.end ? 0 : grow / 2;
        const mid = (flatRun ? (a.x + b.x) / 2 : (a.y + b.y) / 2) + (after - before) / 2;
        flat(flatRun ? mid : a.x, flatRun ? a.y : mid, flatRun ? length + before + after : w, flatRun ? w : length + before + after, h, color, { edges: false });
      };
      if (road) {
        strip(wide + 0.28, wide + 0.28, y + 0.012, pal.kerb);
        strip(wide, wide, y + 0.022, pal.road);
      } else {
        strip(wide, 0, y + 0.008, pal.drive);
      }
    }
    for (const edge of site.edges) {
      if (edge.kind !== "road") continue;
      const a = site.nodes.get(edge.a), b = site.nodes.get(edge.b);
      const y = levelOf(areas.get(edge.owner)) + 0.028;
      const flatRun = Math.abs(a.y - b.y) < 0.002;
      const from = flatRun ? Math.min(a.x, b.x) : Math.min(a.y, b.y);
      const to = flatRun ? Math.max(a.x, b.x) : Math.max(a.y, b.y);
      for (let at = from + ROAD / 2 + 0.15; at + 0.45 < to - ROAD / 2; at += 0.9) {
        flat(flatRun ? at + 0.22 : a.x, flatRun ? a.y : at + 0.22, flatRun ? 0.45 : 0.08, flatRun ? 0.08 : 0.45, y, pal.line, { edges: false });
      }
    }
    // A street ends rounded off, never cut off in nothing.
    for (const node of site.nodes.values()) {
      if (!node.end) continue;
      const owner = areas.get(site.edges.find((e) => e.kind === "road" && (e.a === node.id || e.b === node.id)).owner);
      const y = levelOf(owner);
      batch.cylinder(node.x, y - 0.3, node.y, ROAD / 2 + 0.14, 0.311, pal.kerb, { edges: false, segments: 28 });
      batch.cylinder(node.x, y - 0.3, node.y, ROAD / 2, 0.3215, pal.road, { edges: false, segments: 28 });
    }
    // The road on past the main gate, out of the picture: it must not be
    // seen to stop.
    const main = site.nodes.get("main");
    if (main) {
      flat(main.x, main.y + 300, ROAD + 0.28, 600, 0.012, pal.kerb, { edges: false });
      flat(main.x, main.y + 300, ROAD, 600, 0.022, pal.road, { edges: false });
      for (let at = main.y; at < main.y + 40; at += 0.9) flat(main.x, at, 0.08, 0.45, 0.028, pal.line, { edges: false });
    }
    // Lamps along the south kerb of the main street and west of its spine,
    // where no driveway crosses.
    for (const edge of site.edges) {
      if (edge.kind !== "road" || edge.owner !== site.tree.id) continue;
      const a = site.nodes.get(edge.a), b = site.nodes.get(edge.b);
      const flatRun = Math.abs(a.y - b.y) < 0.002;
      const from = Math.min(flatRun ? a.x : a.y, flatRun ? b.x : b.y), to = Math.max(flatRun ? a.x : a.y, flatRun ? b.x : b.y);
      const y = levelOf(areas.get(edge.owner));
      for (let at = from + 1.6; at < to - 0.8; at += 4.6) {
        const x = flatRun ? at : a.x - ROAD / 2 - 0.3, z = flatRun ? a.y + ROAD / 2 + 0.3 : at;
        batch.box(x, y, z, 0.07, 0.95, 0.07, pal.stone, { edges: false });
        batch.box(x, y + 0.95, z, 0.2, 0.12, 0.2, pal.evening ? pal.lit : pal.paper, { glass: pal.evening, edges: false });
      }
    }
    // Yards: a paved plot with posts, open to the sky.
    for (const yard of site.yards) {
      const y = levelOf(areas.get(yard.id));
      flat(yard.x + yard.w / 2, yard.y + yard.h / 2, yard.w, yard.h, y + 0.015, pal.yard);
      for (let x = yard.x + 0.1; x <= yard.x + yard.w - 0.05; x += (yard.w - 0.2) / 4) {
        batch.box(x, y, yard.y + 0.1, 0.12, 0.42, 0.12, pal.stone);
      }
      for (const x of [yard.x + 0.1, yard.x + yard.w - 0.1]) {
        for (let i = 1; i < 4; i++) batch.box(x, y, yard.y + 0.1 + (i * (yard.h - 0.2)) / 3, 0.12, 0.42, 0.12, pal.stone);
      }
      batch.box(yard.x + yard.w / 2, y + 0.3, yard.y + 0.1, yard.w - 0.2, 0.05, 0.05, pal.stone, { edges: false });
    }
    const group = batch.build(materials, { cast: true });
    const table = new T.Mesh(new T.PlaneGeometry(2000, 2000), new T.MeshStandardMaterial({ color: pal.table, roughness: 1 }));
    table.rotation.x = -Math.PI / 2;
    table.position.y = -0.32;
    table.receiveShadow = true;
    group.add(table);
    group.add(plants(T, greenery(site), pal, materials, levelAt));
    return group;
  }

  function pickBox(id, x, y, z, w, h, d, priority, into = picks) {
    const mesh = new T.Mesh(new T.BoxGeometry(w, h, d), new T.MeshBasicMaterial({ visible: false }));
    mesh.position.set(x, y + h / 2, z);
    mesh.userData = { id, priority };
    into.push(mesh);
    world.add(mesh);
  }

  const unpick = (floor) => floor?.picks?.forEach((mesh) => { mesh.geometry.dispose(); mesh.material.dispose(); mesh.parent?.remove(mesh); });

  /// The note on a floor: its words, and each instance it names as a button.
  /// Who is there is said at three lengths, of which the longest that fits is
  /// shown: everybody, the first and how many more, or only how many.
  function noteElement(note, key, scope) {
    const el = document.createElement("span");
    el.className = `site-note ${note.type}`;
    if (note.type !== "who") {
      el.textContent = note.text;
      el.setAttribute("aria-hidden", "true");
    } else {
      const button = (text, label, press, tone) => {
        const b = document.createElement("button");
        b.type = "button";
        b.textContent = text;
        b.className = tone || "";
        b.setAttribute("aria-label", label);
        b.addEventListener("click", press);
        return b;
      };
      const tone = { waiting: "warn", failed: "fault", lost: "fault" };
      const person = (p) => button(p.name, `${p.name}, ${DOING[p.doing]}, in ${scope}`, () => onAgent?.(p.id), tone[p.doing]);
      const more = (text) => button(text, `All ${note.count} agents here, in ${scope}`, () => onCrowd?.(key));
      const form = (name, ...parts) => {
        const span = document.createElement("span");
        span.className = `form ${name}`;
        span.append(...parts);
        el.appendChild(span);
      };
      const all = [];
      note.parts.forEach(({ say, people }, i) => {
        if (i) all.push(" · ");
        if (say) all.push(`${say}: `);
        people.forEach((p, j) => all.push(...(j ? [", "] : []), person(p)));
      });
      if (note.more) all.push(" ", more(`+${note.more}`));
      form("all", ...all);
      if (note.count > 1) {
        form("first", person(note.first), " ", more(`+${note.count - 1}`));
        form("count", more(String(note.count)));
      }
      el.dataset.form = "all";
    }
    el.hidden = true;
    labels.appendChild(el);
    return el;
  }

  function rebuild() {
    clear();
    pal = readPalette(T);
    makeMaterials();
    scene.background = pal.table.clone().convertLinearToSRGB();
    hemisphere.color.copy(pal.sky);
    hemisphere.groundColor.copy(pal.bounce);
    hemisphere.intensity = pal["sky-strength"];
    sun.color.copy(pal.sun);
    sun.intensity = pal["sun-strength"];
    const { site } = data;
    const cx = site.width / 2, cz = site.height / 2;
    const reach = Math.max(site.width, site.height) * 0.62 + 4;
    // A high sun: short shadows, which read as height and not as a second wall.
    sun.position.set(cx - reach * 0.32, reach * 1.15, cz + reach * 0.3);
    sun.target.position.set(cx, 0, cz);
    Object.assign(sun.shadow.camera, { left: -reach, right: reach, top: reach, bottom: -reach, near: 1, far: reach * 3 });
    sun.shadow.camera.updateProjectionMatrix();

    world = new T.Group();
    picks = [];
    buildings = new Map();
    world.add(ground(site));
    const levels = new Map();
    const nest = (node, depth) => {
      levels.set(node.id, depth);
      node.children.forEach((c) => nest(c, depth + (c.area ? 1 : 0)));
    };
    nest(site.tree, 0);
    const areas = new Map(site.areas.map((a) => [a.id, a]));
    const parentArea = new Map();
    const own = (node) => node.children.forEach((c) => { parentArea.set(c.id, node.id); own(c); });
    own(site.tree);

    for (const b of site.buildings) {
      const y = levelOf(areas.get(parentArea.get(b.id)));
      const parts = building(T, { id: b.id, kind: data.kinds.get(b.id), w: b.w, d: b.h, floors: b.floors }, pal, materials, data.hues.get(b.id));
      const group = new T.Group();
      group.position.set(b.x + b.w / 2, y, b.y + b.h / 2);
      group.add(parts.walls, parts.fixtures, parts.roof);
      world.add(group);
      const open = buildings.get(b.id)?.open || (selected === `b:${b.id}` && view === "side" ? 1 : 0);
      buildings.set(b.id, { group, parts, open, low: 0, box: b, y });
      pickBox(`b:${b.id}`, b.x + b.w / 2, y, b.y + b.h / 2, b.w, parts.height, b.h, 2);
    }
    for (const yard of site.yards) pickBox(`y:${yard.id}`, yard.x + yard.w / 2, levelOf(areas.get(yard.id)), yard.y + yard.h / 2, yard.w, 0.4, yard.h, 1);
    for (const a of site.areas) if (a.id != null) pickBox(`a:${a.id}`, a.x + a.w / 2, levelOf(a) - 0.3, a.y + a.h / 2, a.w, 0.3, a.h, 0);

    for (const floor of floors.values()) { floor.notes.forEach((note) => note.el.remove()); unpick(floor); }
    floors = new Map();
    markers = new Map();
    // The vans and their buttons outlive a rebuild; their meshes do not.
    for (const van of vans.values()) van.sig = null;
    ring = new T.Group();
    scene.add(world);
    furnish(true);
    makeLabels();
    drawRing();
    renderer.shadowMap.needsUpdate = true;
  }

  // ---------------------------------------------------------- what is going on

  const drop = (group) => {
    group.traverse((o) => o.geometry?.dispose());
    group.userData.material?.dispose();
    group.parent?.remove(group);
  };

  /// The colour of the area a point of the plan lies in decides how high it is.
  function levelAt(x, z) {
    let level = 0.02;
    for (const a of data.site.areas) {
      if (x >= a.x && x <= a.x + a.w && z >= a.y && z <= a.y + a.h) level = Math.max(level, levelOf(a));
    }
    return level;
  }

  /// Floors, markers and vans, from the newest facts. A floor is drawn again
  /// only when its own plan changed.
  function furnish(fresh = false) {
    const look = (hue) => ({
      accent: new T.Color().setHSL((hue ?? 216) / 360, pal.saturation, pal.accent).convertSRGBToLinear(),
      warn: pal.warn, fault: pal.fault,
    });
    const next = new Map();
    for (const [key, input] of data.floors) {
      const place = placeOf(key);
      if (!place) continue;
      const { box, type, id } = place;
      const b = buildings.get(id);
      const inner = type === "b" ? b.parts.inner : { x0: -box.w / 2 + 0.3, x1: box.w / 2 - 0.3, z0: -box.h / 2 + 0.3, z1: box.h / 2 - 0.2 };
      const plan = floorPlan({ ...input, inner });
      const sig = JSON.stringify(plan);
      let floor = floors.get(key);
      if (fresh || !floor || floor.sig !== sig) {
        if (floor) drop(floor.group);
        for (const note of floor?.notes || []) note.el.remove();
        unpick(floor);
        const group = floorGroup(T, plan, pal, materials, look(data.hues.get(id)));
        group.position.set(box.x + box.w / 2, place.y + (type === "y" ? 0 : 0.02), box.y + box.h / 2);
        world.add(group);
        const notes = plan.notes.map((note) => ({ ...note, el: noteElement(note, key, id) }));
        // Each figure can be pressed: it is the instance standing there.
        const figures = [];
        for (const f of plan.figures) {
          pickBox(`f:${f.id}`, group.position.x + f.x, group.position.y, group.position.z + f.z, 0.5, 0.9, 0.5, 3, figures);
        }
        floor = { group, sig, notes, key, picks: figures };
      }
      next.set(key, floor);
    }
    for (const [key, floor] of floors) {
      if (next.has(key)) continue;
      drop(floor.group);
      floor.notes.forEach((note) => note.el.remove());
      unpick(floor);
    }
    floors = next;

    markers.forEach(drop);
    markers = new Map();
    for (const [key, tone] of data.trouble) {
      const place = placeOf(key);
      if (!place) continue;
      markers.set(key, framed(place, pal[tone]));
    }

    const open = new Set(data.vans.map((v) => v.run.run_id));
    for (const [id, van] of vans) if (!open.has(id)) removeVan(id, van);
    for (const van of data.vans) {
      const id = van.run.run_id;
      const scope = van.run.scope;
      const parcel = van.state === "leaving" ? (van.failed ? "failed" : "done") : null;
      const sig = `${data.hues.get(scope)}|${van.state === "waiting"}|${parcel}|${van.self}`;
      let entry = vans.get(id);
      if (!entry) {
        const el = document.createElement("button");
        el.type = "button";
        el.className = "site-van";
        el.appendChild(document.createElement("span"));
        el.addEventListener("click", () => onVan(entry.van.run));
        labels.appendChild(el);
        entry = { el };
        vans.set(id, entry);
      }
      entry.van = van;
      entry.el.setAttribute("aria-label", van.text);
      entry.el.firstChild.textContent = van.text;
      entry.el.classList.toggle("waiting", van.state === "waiting");
      if (entry.sig !== sig) {
        if (entry.group) drop(entry.group);
        entry.sig = sig;
        entry.group = vanGroup(T, pal, materials, look(data.hues.get(scope)), {
          color: look(data.hues.get(scope)).accent, waiting: van.state === "waiting", parcel, self: van.self,
        });
        world.add(entry.group);
        // A failed run leaves a red crate at the door.
        if (van.failed) {
          const door = data.site.nodes.get(`door:${scope}`) || van.out[van.out.length - 1];
          const crate = new Batch(T);
          crate.box(door.x + 0.55, levelAt(door.x, door.y), door.y + 0.25, 0.38, 0.36, 0.38, pal.fault);
          const mesh = crate.build(materials, { cast: false });
          entry.group.userData.crate = mesh;
          world.add(mesh);
        }
      }
    }
  }

  function removeVan(id, entry) {
    if (entry.group) {
      if (entry.group.userData.crate) drop(entry.group.userData.crate);
      drop(entry.group);
    }
    entry.el.remove();
    vans.delete(id);
  }

  /// Put the vans where they are now. Says whether any of them is driving.
  function drive() {
    const still = STILL();
    const now = Date.now();
    // Long enough to be seen at full site; hardly wider, to keep to the lane.
    vanScale = Math.max(1, Math.min(2.2, (VAN_PX * pixel()) / 1.35));
    const list = poses(data.vans, now, still, vanScale);
    const here = new Set();
    let moving = false;
    for (const pose of list) {
      const entry = vans.get(pose.van.run.run_id);
      if (!entry?.group) continue;
      here.add(pose.van.run.run_id);
      moving ||= pose.moving;
      entry.group.visible = true;
      entry.group.position.set(pose.x, levelAt(pose.x, pose.y) + 0.02, pose.y);
      entry.group.rotation.y = -Math.atan2(pose.dy, pose.dx);
      entry.group.scale.set(vanScale, Math.min(1.25, vanScale), Math.min(1.12, vanScale));
      entry.x = pose.x;
      entry.z = pose.y;
    }
    for (const [id, entry] of vans) {
      if (here.has(id)) continue;
      // Its trip back is over (or is not driven): only a red crate stays.
      if (entry.group) entry.group.visible = false;
      entry.x = null;
    }
    return moving && running && !document.hidden;
  }

  function layVans() {
    for (const entry of vans.values()) {
      entry.el.hidden = entry.x == null;
      if (entry.x == null) continue;
      const at = screen(entry.x, levelAt(entry.x, entry.z) + 0.35, entry.z);
      const x = Math.round(at.x - 12), y = Math.round(at.y - 12);
      entry.el.style.transform = `translate(${x}px, ${y}px)`;
      // The words open towards the middle of the drawing.
      entry.el.classList.toggle("left", at.x > width * 0.6);
      entry.el.classList.toggle("below", at.y < 60);
    }
  }

  /// Room names, who is where and what waits, for floors that are big enough
  /// on screen to be read and can be seen into. Who is there is placed first,
  /// then the room names, then the counts, and none over another: what finds
  /// no room is shorter, or left to the figures and the drawer.
  function layNotes() {
    const taken = [...pinned];
    const order = [...floors].sort(([a], [b]) => (b === selected ? 1 : 0) - (a === selected ? 1 : 0));
    for (const [key, floor] of order) {
      const place = placeOf(key);
      if (!place) continue;
      const { box, y, type, id } = place;
      const open = key === selected;
      const seen = type !== "b" || side < 0.3 || buildings.get(id).open > 0.6;
      const big = seen ? screen(box.x + box.w, y, box.y + box.h / 2).x - screen(box.x, y, box.y + box.h / 2).x : 0;
      const cx = box.x + box.w / 2, cz = box.y + box.h / 2;
      const at = (x, z) => screen(cx + x, y + 0.2, cz + z);
      const rank = { who: 0, room: 1, goods: 2 };
      for (const note of floor.notes.slice().sort((a, b) => rank[a.type] - rank[b.type])) {
        const room = note.type === "room" ? (note.w / box.w) * big : 0;
        // Elsewhere, a room too narrow for a few letters says nothing.
        const show = seen && (open || (big >= (note.type === "room" ? 230 : 150) && (note.type !== "room" || room >= 40)));
        note.el.hidden = !show;
        if (!show) continue;
        if (note.type === "room") note.el.style.maxWidth = `${Math.max(34, Math.round(room - 4))}px`;
        const spotsOf = (form) => {
          const { w, h } = sizeOf(note, form);
          const spot = (left, top) => ({ left, top, right: left + w, bottom: top + h });
          if (note.type === "room") {
            // Centred on the bare strip along the back wall, from one end of it
            // or the middle: the wall runs slantwise from the side. The front
            // corners are the doorway's.
            const x0 = note.x - 0.06, x1 = note.x + note.w - 0.14, back = note.z + 0.04, front = note.z + note.d - 0.4;
            const unit = Math.max(1, at(x0 + 1, back).x - at(x0, back).x);
            const inset = Math.min((w / 2 + 2) / unit, (x1 - x0) / 2);
            return [[x0 + inset, back], [x1 - inset, back], [(x0 + x1) / 2, back], [x0 + inset, front], [x1 - inset, front]]
              .map(([x, z]) => at(x, z)).map((p) => spot(p.x - w / 2, p.y - h / 2));
          }
          const p = at(note.x, note.z + (note.type === "who" ? 0.35 : 0));
          const lifts = [1, h + 3, -h - 8, 2 * h + 5, -2 * h - 10];
          const asides = note.type === "who" ? [0, -w / 3, w / 3] : [0];
          return lifts.flatMap((dy) => asides.map((dx) => spot(p.x - w / 2 + dx, p.y + dy)));
        };
        // Everybody's name only where it is about as wide as the room they are
        // in: a longer one seems to belong to the next.
        const widest = Math.max((note.w / box.w) * big * (open ? 1.5 : 1.15), open ? 190 : 120);
        const all = note.type === "who" && (note.count < 2 || sizeOf(note, "all").w <= widest);
        const forms = note.type !== "who" ? [""] : [...(all ? ["all"] : []), ...(note.count > 1 ? ["first", "count"] : [])];
        const best = placeNote(forms, spotsOf, taken);
        if (!best) {
          note.el.hidden = true;
          continue;
        }
        if (best.form && note.el.dataset.form !== best.form) note.el.dataset.form = best.form;
        note.el.style.transform = `translate(${Math.round(best.left)}px, ${Math.round(best.top)}px)`;
      }
    }
  }

  /// How large a note is in one of its forms. Asked once: it lays the page
  /// out anew, and this is every frame. A room's name is cut to its room.
  function sizeOf(note, form) {
    const known = note.sizes?.[form];
    if (known) return known;
    if (form) note.el.dataset.form = form;
    const size = { w: note.el.offsetWidth, h: note.el.offsetHeight };
    if (note.type !== "room") note.sizes = { ...note.sizes, [form]: size };
    return size;
  }

  /// What a selection key (`b:` building, `y:` yard, `a:` area) stands on.
  function placeOf(key) {
    if (key == null) return null;
    const type = key[0], id = key.slice(2);
    if (type === "b") {
      const b = buildings.get(id);
      return b && { type, id, box: b.box, y: b.y, top: b.parts.top, height: b.parts.height };
    }
    const box = (type === "y" ? data.site.yards : data.site.areas).find((p) => p.id === id);
    if (!box) return null;
    const area = type === "a" ? box : data.site.areas.find((a) => a.id === id);
    return { type, id, box, y: levelOf(area), top: type === "y" ? 1 : 2, height: 0.5 };
  }

  /// A frame on the ground around a place.
  function framed(place, color) {
    const { box, type } = place;
    const m = type === "a" ? -0.12 : 0.26;
    const group = frameGroup(T, { w: box.w + m * 2, d: box.h + m * 2 }, color);
    group.position.set(box.x + box.w / 2, place.y + (type === "a" ? 0.12 : 0), box.y + box.h / 2);
    world.add(group);
    return group;
  }

  function drawRing() {
    if (!ring) return;
    drop(ring);
    const place = placeOf(selected);
    // A place in trouble already has its frame, in the colour that matters.
    ring = place && !markers.has(selected) ? framed(place, pal.mark) : new T.Group();
    if (!ring.parent) world.add(ring);
  }

  /// The world units one screen pixel spans where the camera looks.
  const pixel = () => cam.span / height;

  function sizeFrames() {
    const x = FRAME_PX * pixel(), z = x / Math.max(0.3, Math.cos(cam.pol));
    for (const marker of markers.values()) sizeFrame(marker, x, z);
    if (ring?.userData.bars) sizeFrame(ring, x, z);
  }

  // -------------------------------------------------------------------- labels

  function makeLabels() {
    const keep = new Map();
    for (const item of data.labels) {
      const key = item.key;
      let tag = tags.get(key);
      if (!tag) {
        const el = document.createElement("button");
        el.type = "button";
        el.addEventListener("click", () => onLabel(key));
        const show = (on) => { hovered = on ? key : hovered === key ? null : hovered; stale = true; request(); };
        el.addEventListener("pointerenter", () => show(true));
        el.addEventListener("pointerleave", () => show(false));
        el.addEventListener("focus", () => show(true));
        el.addEventListener("blur", () => show(false));
        labels.appendChild(el);
        tag = { el };
      }
      tags.delete(key);
      const place = placeOf(key);
      if (!place) { tag.el.remove(); continue; }
      tag.type = item.type;
      tag.rank = item.rank;
      tag.el.className = `site-label ${item.type}${selected === key ? " on" : ""}${item.tone ? ` ${item.tone}` : ""}`;
      const text = width < 500 ? item.short : item.text;
      if (tag.text !== text || tag.short !== item.short) {
        tag.text = text;
        tag.short = item.short;
        tag.el.textContent = text;
        tag.size = tag.bare = null;
      }
      if (tag.tone !== item.tone) {
        tag.tone = item.tone;
        tag.size = tag.bare = null;
      }
      tag.el.setAttribute("aria-label", item.aria);
      tag.el.title = item.aria;
      keep.set(key, tag);
    }
    for (const tag of tags.values()) tag.el.remove();
    tags = keep;
  }

  const point = new T.Vector3();
  function screen(x, y, z) {
    point.set(x, y, z).project(camera);
    return { x: ((point.x + 1) / 2) * width, y: ((1 - point.y) / 2) * height };
  }

  /// What a label names, with how far that place is open or stepped down.
  function standing(key) {
    const place = placeOf(key);
    if (!place || place.type !== "b") return place;
    const b = buildings.get(place.id);
    return { ...place, open: b.open, low: b.low };
  }

  function measure(tag, text) {
    const shown = tag.el.textContent;
    tag.el.textContent = text;
    const size = { w: tag.el.offsetWidth, h: tag.el.offsetHeight };
    tag.el.textContent = shown;
    return size;
  }

  let pinned = [];   // where the places' labels are, which notes keep clear of

  function layLabels() {
    const labels = [];
    for (const [key, tag] of tags) {
      tag.size ||= measure(tag, tag.text);
      tag.bare ||= measure(tag, tag.short);
      labels.push({ key, type: tag.type, rank: tag.rank, ...tag.size, narrow: tag.bare });
    }
    const placed = layoutLabels({
      site: data.site, labels, place: standing, at: screen, side, width, height, selected, hovered,
    });
    pinned = [...placed.values()].map((b) => ({ left: b.left, top: b.top, right: b.left + b.w, bottom: b.top + b.h }));
    for (const [key, tag] of tags) {
      const box = placed.get(key);
      tag.el.classList.toggle("lost", !box);
      if (!box) continue;
      const text = box.narrow ? tag.short : tag.text;
      if (tag.el.textContent !== text) tag.el.textContent = text;
      tag.el.style.transform = `translate(${Math.round(box.left)}px, ${Math.round(box.top + box.mark)}px)`;
    }
  }

  // -------------------------------------------------------------------- camera

  const tan = (fov) => Math.tan((fov * Math.PI) / 360);

  /// Put the camera where `cam` says: `span` world units fill the canvas's
  /// height at the target, whatever the lens.
  function aim(c = cam) {
    const distance = c.span / (2 * tan(c.fov));
    camera.fov = c.fov;
    camera.aspect = width / height;
    camera.near = Math.max(1, distance * 0.4);
    camera.far = distance * 2.5 + 200;
    camera.position.set(
      c.tx + distance * Math.sin(c.pol) * Math.sin(c.az),
      distance * Math.cos(c.pol),
      c.tz + distance * Math.sin(c.pol) * Math.cos(c.az),
    );
    camera.up.set(0, 1, 0);
    camera.lookAt(c.tx, 0, c.tz);
    camera.updateProjectionMatrix();
    camera.updateMatrixWorld();
  }

  const frameSite = (kind) => siteCamera(data.site, kind, width, height);

  /// From above a selected building takes under half the canvas, so that its
  /// street and neighbours stay in view. From the side it is opened and looked
  /// into: it fills most of the picture, framed by its lowered walls, not by a
  /// chimney. An area fills the canvas either way.
  function frameOf(kind, key) {
    const place = placeOf(key);
    if (!place) return frameSite(kind);
    const { x, y, w, h } = place.box;
    const opened = kind === "side" && place.type !== "a";
    const top = opened ? 1.4 : kind === "side" ? place.height : 0.2;
    const margin = place.type === "a" ? undefined : opened ? { x: 0.74, y: 0.74 } : { x: 0.56, y: 0.56 };
    return frameCamera(opened ? "open" : kind, { x0: x, z0: y, x1: x + w, z1: y + h, top }, width, height, margin);
  }

  /// The same camera with its target moved, so that the place stands in the
  /// middle of what a drawer over the right edge leaves open (#415).
  function beside(key, inset) {
    const framing = () => (key == null ? frameSite(view) : frameOf(view, key));
    if (!inset || inset >= width / 2) return framing();
    const full = width;
    width = full - inset;
    const to = framing();
    width = full;
    const by = (inset / 2) * (to.span / height);
    return { ...to, tx: to.tx + Math.cos(to.az) * by, tz: to.tz - Math.sin(to.az) * by };
  }

  function travel(to, sideTo = view === "side" ? 1 : 0) {
    if (STILL()) {
      cam = to;
      side = sideTo;
      tween = null;
      renderer.shadowMap.needsUpdate = true;
    } else {
      tween = { from: { ...cam }, to, side: [side, sideTo], at: null };
    }
    request();
  }

  // ------------------------------------------------------------------- drawing

  function request() {
    if (!raf && world && running) raf = requestAnimationFrame(tick);
  }
  document.addEventListener("visibilitychange", () => { if (!document.hidden) request(); });

  let last = 0;
  function tick(now) {
    raf = 0;
    const dt = Math.min(0.05, last ? (now - last) / 1000 : 0.016);
    last = now;
    let again = false;
    if (tween) {
      tween.at ??= now;
      const t = Math.min(1, (now - tween.at) / TRAVEL_MS);
      const e = t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2;
      const mix = (a, b) => a + (b - a) * e;
      for (const k of ["tx", "tz", "span", "pol", "az", "fov"]) cam[k] = mix(tween.from[k], tween.to[k]);
      if (side !== tween.side[1]) renderer.shadowMap.needsUpdate = true;
      side = mix(tween.side[0], tween.side[1]);
      if (t >= 1) tween = null;
      else again = true;
    }
    for (const [id, b] of buildings) {
      const goal = selected === `b:${id}` && view === "side" ? 1 : 0;
      if (b.open !== goal) {
        b.open = STILL() ? goal : Math.max(0, Math.min(1, b.open + Math.sign(goal - b.open) * dt * 2.6));
        renderer.shadowMap.needsUpdate = true;
        again = again || b.open !== goal;
      }
      const low = inTheWay(b) ? 1 : 0;
      if (b.low !== low) {
        b.low = STILL() ? low : Math.max(0, Math.min(1, b.low + Math.sign(low - b.low) * dt * 2.6));
        renderer.shadowMap.needsUpdate = true;
        again = again || b.low !== low;
      }
      pose(b);
    }
    for (const [key, floor] of floors) {
      const b = key[0] === "b" && buildings.get(key.slice(2));
      // Under a roof there is nothing to draw.
      floor.group.visible = !b || side < 0.35 || b.open > 0.02;
    }
    sizeFrames();
    const driving = data && drive();
    // While only vans move, the labels stay where they are.
    const eye = `${cam.tx},${cam.tz},${cam.span},${cam.pol},${cam.az},${width},${height},${side}`;
    draw(!driving || eye !== lastEye || again || stale);
    lastEye = eye;
    stale = false;
    if (again || driving) request();
    else last = 0;
  }
  let lastEye = "", stale = true;

  /// Whether a building stands between the camera and the place that is
  /// opened from the side, and so has to step down to its floor plate.
  function inTheWay(b) {
    const place = view === "side" && selected && selected[0] !== "a" ? placeOf(selected) : null;
    if (!place || selected === `b:${b.box.id}`) return false;
    const at = place.box;
    const front = b.box.y - (at.y + at.h);
    return front > -0.2 && front < b.parts.height * 1.2 + 1.5 && b.box.x < at.x + at.w + 2.5 && at.x - 2.5 < b.box.x + b.box.w;
  }

  /// The roof lifts away as the camera goes overhead, and off the open
  /// building; the open one's walls come down so the floor shows.
  function pose(b) {
    const eased = b.open * b.open * (3 - 2 * b.open);
    b.group.scale.y = 1 - 0.88 * b.low;
    b.parts.roof.visible = side > 0.35 && eased < 0.97 && b.low < 0.5;
    b.parts.roof.position.y = (1 - side) * 2.5 + eased * 2.5;
    b.parts.walls.scale.y = 1 - 0.68 * eased;
  }

  function draw(relabel = true) {
    drawn++;
    aim();
    renderer.render(scene, camera);
    if (relabel) {
      layLabels();
      layNotes();
    }
    layVans();
  }

  // --------------------------------------------------------------------- input

  const plane = new T.Plane(new T.Vector3(0, 1, 0), 0);
  function ray(x, y) {
    raycaster.setFromCamera({ x: (x / width) * 2 - 1, y: 1 - (y / height) * 2 }, camera);
    return raycaster.ray;
  }
  function onGround(x, y) {
    const hit = new T.Vector3();
    return ray(x, y).intersectPlane(plane, hit) ? hit : null;
  }
  function pickAt(x, y) {
    ray(x, y);
    // Only the figures of a floor that is drawn can be hit.
    const standing = [...floors.values()].filter((floor) => floor.group.visible).flatMap((floor) => floor.picks || []);
    const hits = raycaster.intersectObjects([...picks, ...standing], false);
    hits.sort((a, b) => b.object.userData.priority - a.object.userData.priority || a.distance - b.distance);
    return hits.length ? hits[0].object.userData.id : null;
  }

  function held(c) {
    const { site } = data;
    c.tx = Math.max(0, Math.min(site.width, c.tx));
    c.tz = Math.max(0, Math.min(site.height + 2, c.tz));
    return c;
  }

  function pan(from, to) {
    aim();
    const a = onGround(from.x, from.y), b = onGround(to.x, to.y);
    if (!a || !b) return;
    cam.tx += a.x - b.x;
    cam.tz += a.z - b.z;
    held(cam);
  }

  function zoom(factor, at) {
    if (!data) return;
    tween = null;
    side = view === "side" ? 1 : 0;
    moved = true;
    const widest = frameSite(view).span * 1.25;
    const span = Math.max(7, Math.min(widest, cam.span / factor));
    const before = at && (aim(), onGround(at.x, at.y));
    const share = span / cam.span;
    cam.span = span;
    // What was under the pointer stays under it.
    if (before) {
      cam.tx = before.x + (cam.tx - before.x) * share;
      cam.tz = before.z + (cam.tz - before.z) * share;
      held(cam);
    }
    request();
  }

  function orbit(dx, dy) {
    cam.az -= dx * 0.006;
    cam.pol = Math.max(0.35, Math.min(1.3, cam.pol - dy * 0.005));
  }

  const pointers = new Map();
  let travelled = 0, pinch = 0;
  const local = (e) => {
    const box = canvas.getBoundingClientRect();
    return { x: e.clientX - box.left, y: e.clientY - box.top };
  };
  canvas.addEventListener("contextmenu", (e) => e.preventDefault());
  canvas.addEventListener("pointerdown", (e) => {
    pointers.set(e.pointerId, { ...local(e), pan: e.button !== 0 || e.shiftKey });
    canvas.setPointerCapture(e.pointerId);
    travelled = 0;
    pinch = 0;
    tween = null;
    side = view === "side" ? 1 : 0;
  });
  canvas.addEventListener("pointermove", (e) => {
    const here = local(e);
    const was = pointers.get(e.pointerId);
    if (!was) {
      const key = pickAt(here.x, here.y);
      canvas.style.cursor = key == null ? "" : "pointer";
      if (key !== hovered) { hovered = key; stale = true; request(); }
      return;
    }
    travelled += Math.abs(here.x - was.x) + Math.abs(here.y - was.y);
    pointers.set(e.pointerId, { ...here, pan: was.pan });
    if (travelled < 4) return;
    moved = true;
    canvas.classList.add("drag");
    if (pointers.size === 2) {
      const [a, b] = [...pointers.values()];
      const spread = Math.hypot(a.x - b.x, a.y - b.y);
      if (pinch) zoom(spread / pinch, { x: (a.x + b.x) / 2, y: (a.y + b.y) / 2 });
      pinch = spread;
      pan(was, here);
    } else if (view === "above" || was.pan) {
      pan(was, here);
    } else {
      orbit(here.x - was.x, here.y - was.y);
    }
    request();
  });
  const release = (e) => {
    if (!pointers.delete(e.pointerId)) return;
    pinch = 0;
    canvas.classList.remove("drag");
    if (e.type === "pointerup" && travelled < 4) {
      const here = local(e);
      const key = pickAt(here.x, here.y);
      if (key?.startsWith("f:")) onAgent?.(key.slice(2));
      else onSelect(key);
    }
  };
  canvas.addEventListener("pointerup", release);
  canvas.addEventListener("pointercancel", release);
  canvas.addEventListener("wheel", (e) => {
    e.preventDefault();
    zoom(Math.exp(-e.deltaY * 0.0015), local(e));
  }, { passive: false });
  canvas.addEventListener("keydown", (e) => {
    const step = { ArrowLeft: [-40, 0], ArrowRight: [40, 0], ArrowUp: [0, -40], ArrowDown: [0, 40] }[e.key];
    if (step) {
      if (view === "side" && e.shiftKey) orbit(step[0], step[1]);
      else pan({ x: width / 2 + step[0], y: height / 2 + step[1] }, { x: width / 2, y: height / 2 });
      moved = true;
      request();
    } else if (e.key === "+" || e.key === "=") zoom(1.25);
    else if (e.key === "-") zoom(0.8);
    else if (e.key === "0") api.fit();
    else if (e.key === "Escape") onSelect(null);
    else return;
    e.preventDefault();
  });

  function resize() {
    const w = canvas.clientWidth, h = canvas.clientHeight;
    if (!w || !h || (w === width && h === height)) return;
    width = w;
    height = h;
    renderer.setSize(w, h, false);
    // A view nobody has moved keeps the whole site in it.
    if (data && !moved) cam = selected == null ? frameSite(view) : frameOf(view, selected);
    request();
  }
  new ResizeObserver(resize).observe(canvas);
  document.fonts?.ready.then(() => {
    tags.forEach((tag) => { tag.size = tag.bare = null; });
    floors.forEach((floor) => floor.notes.forEach((note) => { note.sizes = null; }));
    request();
  });

  // ----------------------------------------------------------------------- api

  let signature = "";
  const api = {
    /// New facts. The model is only rebuilt when something it is made of
    /// changed; a run starting just relabels it.
    setData(next) {
      const sig = JSON.stringify([next.site.areas, next.site.buildings, next.site.yards, [...next.kinds], [...next.hues]]);
      const first = !data;
      data = next;
      resize();
      if (sig !== signature) {
        signature = sig;
        rebuild();
        if (first) {
          side = view === "side" ? 1 : 0;
          cam = selected == null ? frameSite(view) : frameOf(view, selected);
        }
      } else {
        furnish();
        makeLabels();
      }
      stale = true;
      request();
    },
    setView(next, { animate = true } = {}) {
      if (next === view) return;
      view = next;
      if (!data) return;
      moved = false;
      const to = selected == null ? frameSite(view) : frameOf(view, selected);
      if (animate) travel(to);
      else { cam = to; side = view === "side" ? 1 : 0; renderer.shadowMap.needsUpdate = true; request(); }
    },
    /// Select a scope (or nothing) and, when asked, bring the camera to it.
    select(id, { focus = false, inset = 0 } = {}) {
      // A drawer opening or closing over the same place moves it too.
      const changed = id !== selected || inset !== covered;
      selected = id;
      if (!data) return;
      for (const [key, tag] of tags) tag.el.classList.toggle("on", key === id);
      drawRing();
      stale = true;
      if (focus && changed) {
        moved = false;
        covered = inset;
        travel(beside(id, inset));
      } else request();
    },
    zoom,
    fit() {
      if (!data) return;
      moved = false;
      travel(beside(null, covered));
    },
    repaint() {
      if (!data) return;
      rebuild();
      request();
    },
    stop() {
      running = false;
      cancelAnimationFrame(raf);
      raf = 0;
    },
    start() {
      running = true;
      stale = true;
      request();
    },
    /// For measuring: what one frame costs, how many were drawn, and where the
    /// camera is.
    stats(frames = 30) {
      const gl = renderer.getContext();
      const pixel = new Uint8Array(4);
      renderer.info.autoReset = true;
      const from = performance.now();
      for (let i = 0; i < frames; i++) {
        renderer.render(scene, camera);
        gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
      }
      const ms = (performance.now() - from) / frames;
      return {
        frameMs: Math.round(ms * 100) / 100, calls: renderer.info.render.calls, triangles: renderer.info.render.triangles,
        drawn, view, selected, camera: { ...cam },
        // What the graphics card holds, to see that a rebuild leaves nothing.
        geometries: renderer.info.memory.geometries, buttons: labels.childElementCount,
      };
    },
  };
  return api;
}
