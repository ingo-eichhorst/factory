import { largeSite } from "./fixtures/site-large.js";
import test from "node:test";
import assert from "node:assert/strict";

import {
  buildTree, layoutSite, modelScopes, huesOf, route, lanePath, joinAttention, placeLabels, sizeOf, nodeOf, ROAD, DRIVE, HEAD, greenery, stageAspect, STAGES, levelOf, siteCamera, projector, layoutLabels,
} from "../js/site-model.js";
import { demoSite } from "./fixtures/site-demo.js";

/// mulberry32: the same trees on every machine.
function random(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0;
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/// 1 to 40 scopes, nested up to four deep, of mixed sizes. Names share
/// prefixes on purpose (`s1`, `s11`), so ancestry by name would show.
function scopesFor(seed) {
  const rnd = random(seed);
  const count = 1 + Math.floor(rnd() * 40);
  const paths = [];
  const rooted = rnd() < 0.6;
  if (rooted) paths.push("/r");
  while (paths.length < count) {
    const parents = paths.filter((p) => p.split("/").length <= 5);
    const parent = parents.length && rnd() < 0.7 ? parents[Math.floor(rnd() * parents.length)] : rooted ? "/r" : "/r/g";
    paths.push(`${parent}/s${paths.length}`);
  }
  return paths.map((path, i) => ({
    name: `s${i}`,
    path,
    own: rnd() < 0.5,
    size: sizeOf({ width_tenths: 28 + Math.floor(rnd() * 78), floors: 1 + Math.floor(rnd() * 8) }),
  }));
}

const demoScopes = (d) => modelScopes(d.agents.scopes, d.tasks, (name) => d.shapes[name]);

const TREES = Array.from({ length: 250 }, (_, i) => scopesFor(i + 1));
// Coordinates are rounded to thousandths.
const E = 2e-3;
const overlap = (a, b) => a.x < b.x + b.w - E && b.x < a.x + a.w - E && a.y < b.y + b.h - E && b.y < a.y + a.h - E;
const inside = (a, b) => a.x >= b.x - E && a.y >= b.y - E && a.x + a.w <= b.x + b.w + E && a.y + a.h <= b.y + b.h + E;

function surface(site, edge) {
  const a = site.nodes.get(edge.a), b = site.nodes.get(edge.b);
  const half = (edge.kind === "road" ? ROAD : DRIVE) / 2;
  const flat = Math.abs(a.y - b.y) < E;
  return {
    x: Math.min(a.x, b.x) - (flat ? 0 : half),
    y: Math.min(a.y, b.y) - (flat ? half : 0),
    w: flat ? Math.abs(a.x - b.x) : half * 2,
    h: flat ? half * 2 : Math.abs(a.y - b.y),
  };
}

test("a scope with scopes below it is an area and every other one a building", () => {
  for (const scopes of TREES) {
    const site = layoutSite(scopes);
    const parts = (s) => s.path.split("/").filter(Boolean);
    const holds = (s) => scopes.some((o) => o !== s && parts(o).length > parts(s).length && parts(s).every((p, i) => parts(o)[i] === p));
    const areas = new Set(site.areas.map((a) => a.id));
    const buildings = new Set(site.buildings.map((b) => b.id));
    const yards = new Set(site.yards.map((y) => y.id));
    for (const s of scopes) {
      assert.equal(areas.has(s.name), holds(s), s.path);
      assert.equal(buildings.has(s.name), !holds(s), s.path);
      assert.equal(yards.has(s.name), holds(s) && s.own, s.path);
    }
  }
});

test("path components nest, name prefixes do not", () => {
  const tree = buildTree([{ name: "a", path: "/r/a" }, { name: "ab", path: "/r/ab" }, { name: "c", path: "/r/a/c" }]);
  assert.equal(tree.id, null);
  assert.deepEqual(tree.children.map((c) => c.id), ["a", "ab"]);
  assert.deepEqual(tree.children[0].children.map((c) => c.id), ["c"]);
});

test("nothing overlaps and every child stands inside its area", () => {
  for (const scopes of TREES) {
    const site = layoutSite(scopes);
    const solid = [...site.buildings, ...site.yards];
    solid.forEach((a, i) => solid.slice(i + 1).forEach((b) => assert.ok(!overlap(a, b), `${a.id} on ${b.id}`)));
    const rect = new Map(site.areas.map((a) => [a.id, a]));
    const walk = (node) => {
      const outer = rect.get(node.id);
      const within = [
        ...node.children.filter((c) => c.area).map((c) => rect.get(c.id)),
        ...node.children.filter((c) => !c.area).map((c) => site.buildings.find((b) => b.id === c.id)),
        ...(node.yard ? [site.yards.find((y) => y.id === node.id)] : []),
      ];
      within.forEach((inner, i) => {
        assert.ok(inside(inner, outer), `${inner.id} outside ${node.id}`);
        within.slice(i + 1).forEach((other) => assert.ok(!overlap(inner, other), `${inner.id} on ${other.id}`));
      });
      node.children.filter((c) => c.area).forEach(walk);
    };
    walk(site.tree);
  }
});

test("every door is reached from the main gate over streets", () => {
  for (const scopes of TREES) {
    const site = layoutSite(scopes);
    for (const s of scopes) {
      assert.notEqual(nodeOf(site, s.name), "main", s.name);
      const way = route(site, null, s.name);
      assert.ok(way.length >= 2, s.name);
      const door = site.nodes.get(nodeOf(site, s.name));
      assert.deepEqual(way[way.length - 1], { x: door.x, y: door.y });
      way.slice(1).forEach((p, i) => assert.ok(p.x === way[i].x || p.y === way[i].y, "streets run straight"));
    }
    // A tree of streets: connected, and no edge too many.
    assert.equal(site.edges.length, site.nodes.size - 1);
  }
});

test("no street runs through a building or a yard, or into a neighbouring area", () => {
  for (const scopes of TREES) {
    const site = layoutSite(scopes);
    const solid = [...site.buildings, ...site.yards];
    for (const edge of site.edges) {
      const road = surface(site, edge);
      for (const box of solid) assert.ok(!overlap(road, box), `a ${edge.kind} crosses ${box.id}`);
    }
  }
});

test("the layout depends on the scopes and their sizes and on nothing else", () => {
  for (const scopes of TREES.slice(0, 60)) {
    const plain = layoutSite(scopes);
    const busy = scopes
      .map((s) => ({ ...s, activity: { active_runs: 3 }, state: "blocked", tasks: 9 }))
      .reverse();
    assert.deepEqual(layoutSite(busy), plain);
  }
});

test("the site is packed: near the canvas shape and mostly used", () => {
  const site = layoutSite(demoScopes(demoSite("quiet")));
  const aspect = site.width / site.height;
  assert.ok(aspect > 1.15 && aspect < 2.1, `aspect ${aspect}`);
  const built = [...site.buildings, ...site.yards].reduce((sum, b) => sum + b.w * b.h, 0);
  assert.ok(built / (site.width * site.height) > 0.16, `built ${built / (site.width * site.height)}`);
});

test("two vehicles going opposite ways drive on different sides", () => {
  const site = layoutSite(TREES[11]);
  const [a, b] = site.buildings;
  const there = lanePath(route(site, a.id, b.id), 0.4);
  const back = lanePath(route(site, b.id, a.id), 0.4);
  assert.ok(there.length >= 2);
  for (const p of there) assert.ok(!back.some((q) => Math.abs(p.x - q.x) < E && Math.abs(p.y - q.y) < E));
  // Heading east, the right is south.
  assert.deepEqual(lanePath([{ x: 0, y: 0 }, { x: 4, y: 0 }], 0.5), [{ x: 0, y: 0.5 }, { x: 4, y: 0.5 }]);
  assert.deepEqual(lanePath([{ x: 0, y: 0 }, { x: 4, y: 0 }, { x: 4, y: 4 }], 0.5),
    [{ x: 0, y: 0.5 }, { x: 3.5, y: 0.5 }, { x: 3.5, y: 4 }]);
});

test("problems land on their scope and count in every area above it", () => {
  const site = layoutSite([
    { name: "root", path: "/r", own: true },
    { name: "group", path: "/r/g" },
    { name: "leaf", path: "/r/g/x" },
  ]);
  const rows = [{ scope: "leaf", key: 1 }, { scope: "root", key: 2 }, { key: 3 }, { scope: "gone", key: 4 }];
  const joined = joinAttention(site, rows);
  assert.deepEqual(joined.at.get("leaf").map((r) => r.key), [1]);
  assert.deepEqual([joined.within.get("group"), joined.within.get("root")], [1, 2]);
  assert.deepEqual(joined.elsewhere.map((r) => r.key), [3, 4]);
});

test("labels never overlap, and trouble wins the space", () => {
  const rnd = random(7);
  const items = Array.from({ length: 60 }, (_, i) => ({
    key: `l${i}`, x: rnd() * 600, y: rnd() * 400, w: 90, h: 20, rank: [i === 41 ? 1 : 0, 0, rnd()],
  }));
  items[41].x = items[2].x = 300;
  items[41].y = items[2].y = 200;
  const placed = placeLabels(items, { width: 600, height: 400 });
  assert.ok(placed.has("l41"));
  const boxes = [...placed.values()];
  boxes.forEach((a, i) => boxes.slice(i + 1).forEach((b) => {
    assert.ok(!(a.left < b.left + b.w && b.left < a.left + a.w && a.top < b.top + b.h && b.top < a.top + a.h));
  }));
});

test("the default harness listed for every scope gives no area a yard", () => {
  const demo = demoSite("quiet");
  assert.ok(demo.agents.scopes.every((s) => s.agents.some((a) => !a.declared && a.is_default)), "served as the daemon does");
  const site = layoutSite(demoScopes(demo));
  assert.deepEqual(site.yards.map((y) => y.id).sort(), ["field", "meadowbrook"]);
  const bare = [{ name: "r", path: "/r", agents: [{ declared: false }] }, { name: "a", path: "/r/a", agents: [] }];
  assert.equal(layoutSite(modelScopes(bare, [])).yards.length, 0);
  assert.equal(layoutSite(modelScopes(bare, [{ scope: "r" }])).yards.length, 1);
});

test("siblings never share a hue while there are enough, nor follow their own", () => {
  for (const scopes of TREES) {
    const hues = huesOf(scopes);
    const tree = buildTree(scopes);
    const order = new Map(scopes.map((s, i) => [s.name, i]));
    const visit = (node) => {
      const list = node.children.slice().sort((a, b) => order.get(a.id) - order.get(b.id)).map((c) => hues.get(c.id));
      list.forEach((hue, i) => {
        if (i) assert.notEqual(hue, list[i - 1]);
        assert.ok(hue >= 105 && hue < 315);
      });
      if (list.length <= 8) assert.equal(new Set(list).size, list.length);
      node.children.forEach(visit);
    };
    visit(tree);
  }
});

test("no street runs on past its last door or gate", () => {
  for (const scopes of TREES) {
    const site = layoutSite(scopes);
    const degree = new Map();
    for (const { a, b } of site.edges) for (const id of [a, b]) degree.set(id, (degree.get(id) || 0) + 1);
    for (const node of site.nodes.values()) {
      if (node.main || node.door != null) continue;
      assert.ok((degree.get(node.id) || 0) >= 2, `${node.id} leads nowhere`);
    }
  }
});

test("a problem's label is moved rather than dropped, and never for a place out of view", () => {
  const view = { width: 300, height: 200 };
  const item = (key, x, rank, insist) => ({ key, x, y: 100, w: 90, h: 20, rank, insist });
  const crowd = [0, 1, 2, 3, 4].map((i) => item(`p${i}`, 150, [2], true));
  const placed = placeLabels([...crowd, item("quiet", 150, [0], false), item("away", 400, [1], true), item("edge", 290, [3], true)], view);
  assert.ok(crowd.every((c) => placed.has(c.key)));
  // ...and none of them further than two label heights or so from its place.
  assert.ok(crowd.every((c) => Math.abs(placed.get(c.key).top - (c.y - c.h)) <= 2 * (c.h + 6)));
  assert.ok(!placed.has("away"));
  assert.ok(placed.get("edge").left + 90 <= view.width);
});

test("plants keep off streets, buildings, yards and the bands the names lie in", () => {
  for (const scopes of TREES.slice(0, 40)) {
    const site = layoutSite(scopes);
    const plants = greenery(site);
    assert.deepEqual(plants, greenery(site), "seeded");
    const roads = site.edges.map((e) => surface(site, e));
    const keepOff = [...site.buildings, ...site.yards, ...roads, ...site.areas.map((a) => ({ x: a.x, y: a.y, w: a.w, h: HEAD }))];
    for (const p of plants) {
      assert.ok(!keepOff.some((r) => p.x > r.x && p.x < r.x + r.w && p.y > r.y && p.y < r.y + r.h), `${p.kind} at ${p.x},${p.y}`);
    }
  }
});

test("a stage takes the nearest of a few shapes, and the site is laid out to it", () => {
  assert.equal(stageAspect(1.35), STAGES[1]);
  assert.equal(stageAspect(1.3), stageAspect(1.6));
  const scopes = demoScopes(demoSite("quiet"));
  const wide = layoutSite(scopes, { aspect: STAGES[2] }), tall = layoutSite(scopes, { aspect: STAGES[0] });
  assert.ok(wide.width / wide.height > tall.width / tall.height);
});

test("buildings cover a good share of the picture, whatever the tree", () => {
  const shares = TREES.map((scopes) => {
    const site = layoutSite(scopes, { aspect: STAGES[1] });
    // The stage the site is drawn on: its shape, holding the site and the road out.
    const fit = Math.max(site.width / STAGES[1], site.height + 1.8);
    return site.buildings.reduce((n, b) => n + b.w * b.h, 0) / (STAGES[1] * fit * fit);
  }).sort((a, b) => a - b);
  assert.ok(shares[shares.length >> 1] >= 0.33, `median ${shares[shares.length >> 1]}`);
});

test("every building and yard keeps its name, from above and from the side", () => {
  const d = largeSite(Date.parse("2026-12-22T12:00:00Z"));
  const figures = new Map(d.site.scopes.map((s) => [s.name, s]));
  const scopes = d.agents.scopes.map((s) => ({
    name: s.name, path: s.path, own: s.agents.some((a) => a.declared), size: sizeOf(figures.get(s.name).shape),
  }));
  const working = new Set(d.site.runs.map((r) => r.scope));
  const trouble = new Set(d.operations.attention.map((r) => r.scope));
  // The stage the page gives the drawing in a 1440x900 and a 1053x800 window.
  for (const [width, height] of [[886, 663], [811, 563]]) {
    const site = layoutSite(scopes, { aspect: stageAspect(width / height) });
    assert.equal(site.buildings.length, 11);
    assert.equal(site.yards.length, 2);
    // No text is measured here: a generous width per character stands in.
    const size = (text) => ({ w: text.length * 6.3 + 16, h: 19 });
    const places = new Map();
    const labels = [];
    const add = (type, box, text) => {
      const key = `${type}:${box.id}`, id = box.id;
      const area = type === "a" ? box : site.areas.find((a) => a.id === id);
      places.set(key, { type, id, box, y: levelOf(area || { depth: 2 }), height: type === "b" ? 2.5 : 0.5 });
      const why = trouble.has(id) && type !== "a" ? " · waits for you, 40 min" : working.has(id) && type === "b" ? " · working" : "";
      labels.push({ key, type, rank: [type !== "a" && trouble.has(id) ? 1 : 0, working.has(id) ? 1 : 0, box.w * box.h], ...size(text + why), narrow: size(id) });
    };
    for (const b of site.buildings) add("b", b, b.id);
    for (const y of site.yards) add("y", y, `${y.id} · yard`);
    for (const a of site.areas) if (a.id != null) add("a", a, a.id);
    for (const view of ["above", "side"]) {
      const camera = siteCamera(site, view, width, height);
      const placed = layoutLabels({
        site, labels, place: (key) => places.get(key), at: projector(camera, width, height),
        side: view === "side" ? 1 : 0, width, height,
      });
      const lost = labels.filter((l) => l.type !== "a" && !placed.has(l.key)).map((l) => l.key);
      assert.deepEqual(lost, [], `${view} at ${width}x${height}`);
      const boxes = [...placed.values()];
      for (const a of boxes) for (const b of boxes) {
        if (a === b) continue;
        assert.ok(a.left + a.w <= b.left || b.left + b.w <= a.left || a.top + a.h <= b.top || b.top + b.h <= a.top);
      }
    }
  }
});
