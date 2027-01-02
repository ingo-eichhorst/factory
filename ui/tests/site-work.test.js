import test from "node:test";
import assert from "node:assert/strict";

import { layoutSite, modelScopes, nodeOf, placeNote } from "../js/site-model.js";
import {
  toneOf, troubleLine, waitingOf, quietWaiting, finishedToday, roomList, roomFor, cutRooms, floorPlan, foldersOf, namesOf, peopleText,
  vansOf, poses, pointAt, endOf, sentence, vanText, whereOf, MAX_ROOMS, SPEED, VAN, ageText, workingAt, NAME_STRIP,
} from "../js/site-work.js";
import { inboxItems } from "../js/operations-model.js";
import { agentsHere, drawerHtml } from "../js/site-panel.js";
import { crowdIn, demoSite } from "./fixtures/site-demo.js";

const NOW = Date.parse("2030-03-04T14:00:00Z");
const layout = (d) => layoutSite(modelScopes(d.agents.scopes, d.tasks, (name) => d.shapes[name]));
const areasOf = (d, name) => d.site.scopes.find((s) => s.name === name).areas;
const peopleOf = (d, name) => d.site.instances.filter((one) => one.scope === name);
/// A floor of one scope of the demo.
const floorOf = (d, name, more = {}) => floorPlan({
  inner: INNER, areas: areasOf(d, name), people: peopleOf(d, name), staffed: true, waiting: nothing, done: 0, failed: 0, ...more,
});
const tasksOf = (d, name) => d.tasks.filter((t) => t.scope === name);
const nothing = { crates: [], later: 0, manual: 0 };
const INNER = { x0: -4, x1: 4, z0: -3, z1: 3 };

test("waiting on a person is amber, broken is red", () => {
  const rows = inboxItems(demoSite("trouble").operations);
  assert.equal(toneOf(rows.find((r) => r.kind === "blocked")), "warn");
  assert.equal(toneOf(rows.find((r) => r.kind === "failed_exhausted")), "fault");
  assert.equal(toneOf(rows.find((r) => r.kind === "harness_unhealthy")), "fault");
  assert.equal(troubleLine(rows.filter((r) => r.scope === "ledger")), "waits for you, 2\u00a0h");
});

test("41 pending of which 2 are due are two crates and two quiet lines", () => {
  const d = demoSite("quiet");
  const waiting = waitingOf(tasksOf(d, "meadowbrook"), NOW);
  assert.equal(waiting.crates.length, 2);
  assert.deepEqual(quietWaiting(waiting), ["27 not due yet", "12 waiting for someone to start them"]);
  assert.deepEqual(quietWaiting({ later: 0, manual: 1 }), ["1 waiting for someone to start it"]);
  assert.equal(waitingOf(tasksOf(d, "core"), NOW).crates.length, 0);
  assert.equal(finishedToday(tasksOf(d, "core"), NOW).length, 2);
  assert.equal(finishedToday(tasksOf(d, "core"), NOW + 3 * 86400000).length, 0);
});

test("thirty folders, one of them nearly everything, still give readable rooms", () => {
  const areas = [{ name: "(files)", size_bytes: 10 }, { name: ".github", size_bytes: 5 }, { name: "src", size_bytes: 98000 }];
  for (let i = 0; i < 27; i++) areas.push({ name: `a-very-long-folder-name-number-${i}`, size_bytes: 70 - i });
  const rooms = roomList(areas);
  assert.equal(rooms.length, MAX_ROOMS + 1);
  assert.equal(rooms.at(-1).name, "other");
  const cut = cutRooms(rooms, { x: 0, z: 0, w: 6, d: 4 });
  assert.equal(cut.length, rooms.length);
  const total = 24;
  for (const room of cut) {
    assert.ok(room.w > 0.5 && room.d > 0.5, `${room.name} is ${room.w} by ${room.d}`);
    assert.ok(room.x >= -1e-9 && room.z >= -1e-9 && room.x + room.w <= 6 + 1e-9 && room.z + room.d <= 4 + 1e-9);
  }
  assert.ok(Math.abs(cut.reduce((n, r) => n + r.w * r.d, 0) - total) < 1e-6);
  for (let i = 0; i < cut.length; i++) {
    for (let j = i + 1; j < cut.length; j++) {
      const a = cut[i], b = cut[j];
      assert.ok(!(a.x < b.x + b.w - 1e-9 && b.x < a.x + a.w - 1e-9 && a.z < b.z + b.d - 1e-9 && b.z < a.z + a.d - 1e-9));
    }
  }
  assert.equal(roomFor(rooms, "a-very-long-folder-name-number-26").name, "other");
  assert.equal(cutRooms(roomList([{ name: "src", size_bytes: 0 }]), { x: 0, z: 0, w: 2, d: 2 }).length, 1);
  assert.deepEqual(cutRooms(roomList([]), { x: 0, z: 0, w: 2, d: 2 }), []);
});

const one = (id, more) => ({ id, scope: "s", agent: id, doing: "working", ...more });

test("an instance stands where it works, and without a place the reason is said", () => {
  const rooms = roomList([{ name: "src", size_bytes: 9 }, { name: "docs", size_bytes: 1 }]);
  const now = Date.parse("2030-01-01T01:00:00Z");
  const at = (more) => { const { place, room, note } = whereOf(one("a", more), rooms, now); return [place, room, note]; };
  assert.deepEqual(at({ place: { folder: "docs" } }), ["room", "docs", "in docs"]);
  assert.deepEqual(at({ doing: "resting", place: { folder: "docs", at: "2030-01-01T00:48:00Z", last: true } }),
    ["room", "docs", "last in docs, 12\u00a0min ago"], "free is where it last worked, not at the door");
  assert.deepEqual(at({ no_place: "nothing_changed" }), ["common", null, "nothing changed yet"]);
  assert.deepEqual(at({ no_place: "shared" }), ["common", null, "others work in the same folder, so whose change it was is not known"]);
  assert.deepEqual(at({ doing: "failed" }), ["common", null, ""]);
  assert.deepEqual(at({ doing: "starting", no_place: "not_observed" }), ["desk", null, "at the front desk"]);
  assert.deepEqual(at({ doing: "starting", place: { folder: "src" } }), ["room", "src", "in src"], "it is at work already");
  assert.deepEqual(at({ doing: "checking", place: { folder: "src" } }), ["gate", null, "at the inspection gate"]);
  // A folder only the worktree has gets a room of its own.
  const fresh = one("b", { place: { folder: "brand-new" }, touched: ["src"] });
  assert.ok(roomList([{ name: "src", size_bytes: 9 }], foldersOf([fresh])).some((r) => r.name === "brand-new"));
});

test("two instances of one agent are told apart", () => {
  const run = (id, minute) => one(id, { agent: "builder", run: { run_id: id }, since: { at: `2030-01-01T00:0${minute}:00Z` } });
  const names = namesOf([
    one("s/keeper", { agent: "keeper", instance: 1 }), one("s/keeper#2", { agent: "keeper", instance: 2 }),
    one("r0", { agent: "keeper", run: { run_id: "r0" } }), run("r2", 2), run("r1", 1), one("r3", { agent: "writer", run: { run_id: "r3" } }),
    one("r4", { agent: "writer", scope: "elsewhere", run: { run_id: "r4" } }),
  ]);
  assert.deepEqual([...names.values()], ["keeper", "keeper #2", "keeper · run", "builder · run 2", "builder · run 1", "writer", "writer"]);
});

test("two in one room are two figures, both named", () => {
  const plan = floorOf(demoSite("busy"), "core", { done: 2 });
  const inSrc = plan.figures.filter((f) => f.key === "room:src");
  assert.equal(inSrc.length, 2);
  assert.notEqual(inSrc[0].x, inSrc[1].x);
  assert.ok(plan.notes.some((n) => n.type === "who" && n.text === "builder, reviewer"));
  assert.equal(plan.parcels.length, 2);
});

test("working, free and failed are three figures with three looks, and one stopped on purpose is none", () => {
  const people = [
    one("s/keeper", { agent: "keeper", instance: 1, place: { folder: "src" } }),
    one("s/keeper#2", { agent: "keeper", instance: 2, doing: "resting", place: { folder: "src", last: true } }),
    one("s/keeper#3", { agent: "keeper", instance: 3, doing: "failed", error: "no" }),
    one("s/keeper#4", { agent: "keeper", instance: 4, doing: "down" }),
  ];
  const plan = floorPlan({ inner: INNER, areas: [{ name: "src", size_bytes: 9 }], people, staffed: true, waiting: nothing, done: 0, failed: 0 });
  assert.deepEqual(plan.figures.map((f) => [f.id, f.key, f.tone, f.idle]), [
    ["s/keeper", "room:src", null, false], ["s/keeper#2", "room:src", null, true], ["s/keeper#3", "common", "fault", false],
  ]);
  assert.deepEqual(plan.notes.filter((n) => n.type === "who").map((n) => n.text), ["keeper · free: keeper #2", "not up: keeper #3"]);
  assert.equal(workingAt(people, "s").length, 1);
});

test("a yard has the same places as a building, and one for those whose place is not known", () => {
  const d = demoSite("trouble");
  const yard = (people) => floorOf(d, "meadowbrook", { yard: true, people, waiting: waitingOf(tasksOf(d, "meadowbrook"), NOW), done: 1, failed: 1 });
  const plan = yard(peopleOf(d, "meadowbrook"));
  assert.ok(plan.rooms.some((r) => r.name === "src") && plan.rooms.some((r) => r.common));
  assert.equal(plan.crates.length, 2);
  assert.equal(plan.failed.length, 1);
  const [foreman] = plan.figures;
  assert.deepEqual([foreman.id, foreman.key, foreman.idle], ["meadowbrook/foreman", "room:docs", true]);
  assert.deepEqual(yard([]).rooms, plan.rooms, "nobody moves a wall by coming in");
  const nobody = floorPlan({ inner: INNER, areas: [], areasKnown: false, people: [], staffed: false, waiting: nothing, done: 0, failed: 0 });
  assert.deepEqual(nobody.notes.map((n) => n.text), ["folders not read"]);
});

test("where not everybody fits, a room shows some and says how many more", () => {
  const people = Array.from({ length: 12 }, (_, i) => one(`s/hand#${i + 1}`, {
    agent: "hand", instance: i + 1, doing: i === 11 ? "waiting" : i % 2 ? "working" : "resting", place: { folder: "src" },
  }));
  const plan = floorPlan({ inner: INNER, areas: [{ name: "src", size_bytes: 9 }], people, staffed: true, waiting: nothing, done: 0, failed: 0 });
  const [note] = plan.notes.filter((n) => n.type === "who");
  assert.equal(plan.figures.length, 5);
  assert.deepEqual([note.count, note.more], [12, 7]);
  assert.equal(plan.figures[0].id, "s/hand#12", "who waits for you is never among the rest");
  assert.equal(note.first.name, "hand #12", "nor left out where there is room for one name");
  assert.match(peopleText(note), /\+7$/);
  const room = plan.rooms.find((r) => r.name === "src");
  assert.ok(plan.figures.every((f) => f.x > room.x + 0.2 && f.x < room.x + room.w - 0.2), "nobody stands in a wall");
});

test("thirty instances in one scope: every name that is shown can be read", () => {
  const d = demoSite("busy");
  const areas = areasOf(d, "core"), people = crowdIn("core", areas.map((a) => a.name), 30);
  for (const scale of [22, 40, 90]) {
    const plan = floorPlan({ inner: { x0: -4.8, x1: 4.8, z0: -4, z1: 4 }, areas, people, staffed: true, waiting: nothing, done: 0, failed: 0 });
    assert.equal(plan.notes.reduce((n, note) => n + (note.count || 0), 0), 30, "nobody is left out of the counts");
    const taken = [], shown = [];
    for (const note of plan.notes.filter((n) => n.type !== "goods").sort((a, b) => (a.type === "who" ? 0 : 1) - (b.type === "who" ? 0 : 1))) {
      const text = { all: note.text, first: `${note.first?.name} +${note.count - 1}`, count: String(note.count), "": note.text };
      const spots = (form) => [1, 19, -24].map((dy) => {
        const w = text[form].length * 6.4 + 10, left = note.x * scale - w / 2, top = note.z * scale + dy;
        return { left, top, right: left + w, bottom: top + 16 };
      });
      const spot = placeNote(note.type === "who" ? ["all", "first", "count"] : [""], spots, taken);
      if (spot) shown.push({ note, ...spot });
    }
    for (const a of shown) for (const b of shown) {
      if (a !== b) assert.ok(a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top, `${a.note.text} covers ${b.note.text} at ${scale}`);
    }
    const who = plan.notes.filter((n) => n.type === "who").length;
    if (scale > 30) assert.equal(shown.filter((s) => s.note.type === "who").length, who, `every place says who is there at ${scale}`);
  }
});

test("the panel lists every instance, and who starts when needed", () => {
  const d = demoSite("crowd");
  const names = namesOf(d.site.instances);
  // A standing instance at a task of its own is listed with it, and waits also
  // while that task is running.
  const own = d.site.instances.filter((each) => each.instance != null && each.run);
  const facts = { rows: [], at: own.map((each) => ({ one: each, name: each.agent, note: "" })), waiting: { crates: [] }, done: [], agents: [], keyFor: () => null };
  const doing = drawerHtml("work", facts);
  assert.match(doing, /Compare two calendars/);
  assert.match(doing, /waits for you · .*scout/);
  assert.match(doing, /working · .*steward/);
  assert.doesNotMatch(doing, /without a task/);
  const named = d.site.instances.map((each) => ({ one: each, name: names.get(each.id), note: whereOf(each, []).note }));
  const rows = agentsHere(d.agents.scopes, named, null);
  assert.equal(rows.filter((r) => r.one).length, d.site.instances.length);
  assert.deepEqual([rows[0].one.doing, rows[1].one.doing, rows.at(-1).one.doing], ["failed", "lost", "down"]);
  assert.ok(rows.some((r) => !r.one && r.scope === "field" && r.name === "lead"));
  const core = named.filter(({ one: o }) => o.scope === "core");
  const html = drawerHtml("agents", { name: "core", agents: agentsHere(d.agents.scopes, core, new Set(["core"])), keyFor: () => null });
  for (const word of ["builder #2", "last in src", "working", "free", "no change of its own seen yet"]) assert.ok(html.includes(word), word);
  const work = drawerHtml("work", { name: "core", rows: [], at: named.filter(({ one: o }) => o.id === "core/builder"), keyFor: () => null });
  assert.match(work, /working, without a task/);
});

test("a van per open run, from whoever asked, and one trip back", () => {
  const d = demoSite("trouble");
  const site = layout(d);
  const seen = new Map();
  const vans = vansOf(site, d.site.runs, NOW, seen);
  assert.equal(vans.length, d.site.runs.length);
  const by = new Map(vans.map((v) => [v.run.run_id, v]));
  assert.equal(by.get("run-2").from, "brand");
  assert.equal(by.get("run-3").from, null, "a schedule comes through the main gate");
  assert.equal(by.get("run-4").self, true);
  assert.equal(by.get("run-5").state, "waiting");
  assert.match(vanText(by.get("run-2"), "12m"), /builder · New checkout page · from brand to storefront · working · since 12m/);
  assert.match(vanText(by.get("run-3"), "51m"), /from the main gate to datalake/);
  const end = by.get("run-3").out.at(-1), door = site.nodes.get(nodeOf(site, "datalake"));
  assert.ok(Math.hypot(end.x - door.x, end.y - door.y) < 0.7);

  const ended = [{ ...d.site.runs[0], status: "failed", ended_at: "2030-03-04T13:59:00Z" }];
  const [leaving] = vansOf(site, ended, NOW, seen);
  assert.deepEqual([leaving.state, leaving.failed], ["leaving", true]);
  assert.equal(poses([leaving], NOW + 1000).length, 1, "it drives back");
  assert.equal(poses([leaving], NOW + (leaving.backLength / SPEED) * 1000 + 100).length, 0, "and is gone");
  assert.equal(poses([leaving], NOW + 1000, true).length, 0, "reduced motion: no trip");
});

test("vans at one door queue, and none sits in another going the same way", () => {
  const d = demoSite("busy");
  const site = layout(d);
  const runs = Array.from({ length: 4 }, (_, i) => ({ ...d.site.runs[0], run_id: `w${i}`, status: "blocked" }));
  const parked = poses(vansOf(site, runs, NOW, new Map()), NOW);
  assert.equal(parked.length, 4);
  assert.ok(parked.every((p) => !p.moving));
  for (let i = 0; i < parked.length; i++) {
    for (let j = i + 1; j < parked.length; j++) {
      assert.ok(Math.hypot(parked[i].x - parked[j].x, parked[i].y - parked[j].y) >= VAN * 0.9);
    }
  }
  const vans = vansOf(site, d.site.runs, NOW, new Map());
  for (let t = 0; t < 60000; t += 700) {
    const list = poses(vans, NOW + t);
    for (let i = 0; i < list.length; i++) {
      for (let j = i + 1; j < list.length; j++) {
        const a = list[i], b = list[j];
        if (a.dx * b.dx + a.dy * b.dy > 0.5 && Math.hypot(a.x - b.x, a.y - b.y) < 0.5) {
          assert.fail(`${a.van.run.run_id} sits in ${b.van.run.run_id} at ${t}`);
        }
      }
    }
  }
  const still = poses(vans, NOW + 5000, true);
  assert.ok(still.every((p) => !p.moving), "reduced motion: every van stands at its door");
});

test("a point along a path, and the way it heads", () => {
  const path = [{ x: 0, y: 0 }, { x: 2, y: 0 }, { x: 2, y: 3 }];
  assert.deepEqual(pointAt(path, 1), { x: 1, y: 0, dx: 1, dy: 0 });
  assert.deepEqual(pointAt(path, 3), { x: 2, y: 1, dx: 0, dy: 1 });
  assert.equal(pointAt(path, 99).y, 3);
});

test("the site in a sentence", () => {
  const busy = demoSite("trouble");
  assert.equal(sentence(busy.site.instances, inboxItems(busy.operations)),
    "5 agents are working. 1 task waits for you, 2 tasks are stuck, 1 agent does not start.");
  assert.equal(sentence([], []), "Nobody is working. Nothing is stuck.");
  const asks = { scope: "core", agent: "keeper", instance: 1, doing: "waiting" };
  assert.equal(sentence([asks], []), "Nobody is working, 1 waits for you in its own conversation. Nothing is stuck.");
  assert.equal(sentence([{ ...asks, run: { status: "blocked" } }], []), "Nobody is working. Nothing is stuck.", "that one is the Inbox's");
  assert.equal(sentence([], [], false), "Nobody is working. What is stuck could not be read.");
});

test("ages are whole units, spelled", () => {
  assert.deepEqual([40, 17 * 60, 5.2 * 3600, 3 * 86400, undefined].map(ageText), ["40\u00a0s", "17\u00a0min", "5\u00a0h", "3\u00a0d", "—"]);
});

test("a van halts on the street, short of the door", () => {
  const d = demoSite("busy");
  const site = layout(d);
  const [van] = vansOf(site, d.site.runs.filter((r) => r.scope === "storefront"), NOW, new Map());
  const door = site.nodes.get("door:storefront");
  const at = pointAt(van.out, endOf(van));
  assert.ok(Math.hypot(at.x - door.x, at.y - door.y) > VAN * 0.4);
});

test("vans of one place keep a gap, halted from two sides and at the screen's minimum size", () => {
  const d = demoSite("busy");
  const site = layout(d);
  const from = ["core", "ledger", "brand", null, "uptime", "storefront"];
  const runs = from.map((requested_by, i) => ({
    run_id: `r${i}`, scope: "storefront", agent: "a", status: i % 2 ? "blocked" : "running", requested_by,
    started_at: new Date(NOW - 600000 - i * 1000).toISOString(),
  }));
  const vans = vansOf(site, runs, NOW, new Map());
  for (const scale of [1, 2.2]) {
    for (let t = 0; t < 40; t += 0.5) {
      const list = poses(vans, NOW + t * 1000, false, scale);
      const halted = list.filter((p) => p.van.state === "waiting");
      for (const a of halted) {
        for (const b of halted) {
          if (a !== b) assert.ok(Math.hypot(a.x - b.x, a.y - b.y) >= VAN * scale * 0.9, `${a.van.run.run_id} ${b.van.run.run_id} at ${scale}`);
        }
      }
    }
    const still = poses(vans, NOW, true, scale);
    for (const a of still) for (const b of still) if (a !== b) assert.ok(Math.hypot(a.x - b.x, a.y - b.y) >= VAN * scale * 0.9);
  }
});

test("a room's name has a bare strip: no figure's desk reaches into it", () => {
  const d = demoSite("busy");
  const plan = floorOf(d, "core");
  for (const f of plan.figures.filter((f) => f.key?.startsWith("room:"))) {
    const room = plan.rooms.find((r) => `room:${r.name}` === f.key);
    if (room.d >= 1.7) assert.ok(f.z - 0.68 >= room.z + NAME_STRIP - 1e-9);
  }
});
