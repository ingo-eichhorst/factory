import test from "node:test";
import assert from "node:assert/strict";

import { joinAttention, layoutSite, modelScopes, nodeOf } from "../js/site-model.js";
import {
  toneOf, troubleLine, waitingOf, quietWaiting, finishedToday, roomList, roomFor, cutRooms, occupants, floorPlan,
  vansOf, poses, pointAt, endOf, sentence, vanText, MAX_ROOMS, SPEED, VAN, ageText, workingAt, agentState, NAME_STRIP, withReport,
} from "../js/site-work.js";
import { attentionRows, inboxItems } from "../js/operations-model.js";
import { demoSite } from "./fixtures/site-demo.js";

const NOW = Date.parse("2030-03-04T14:00:00Z");
const layout = (d) => layoutSite(modelScopes(d.agents.scopes, d.tasks, (name) => d.shapes[name]));
const areasOf = (d, name) => d.site.scopes.find((s) => s.name === name).areas;
const scopeOf = (d, name) => d.agents.scopes.find((s) => s.name === name);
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

test("an agent stands where its run last changed something, or says why not", () => {
  const rooms = roomList([{ name: "src", size_bytes: 9 }, { name: "docs", size_bytes: 1 }]);
  const run = (id, extra) => ({ run_id: id, status: "running", agent: id, started_at: "2030-01-01T00:00:00Z", ...extra });
  const [a, b, c, d, e] = occupants([
    run("a", { changes: { folders: [{ name: "docs" }, { name: "src" }] } }),
    run("b"),
    run("c", { changes: { folders: [] } }),
    run("d", { status: "verifying", changes: { folders: [{ name: "src" }] } }),
    run("e", { changes: { folders: [{ name: "brand-new" }] } }),
    run("f", { ended_at: "2030-01-01T00:01:00Z", status: "done" }),
    run("g", { status: "dispatching" }),
  ], rooms);
  assert.deepEqual([a.room, a.note, a.touched], ["docs", "in docs", ["src"]]);
  assert.deepEqual([b.place, b.note], ["desk", "place not recorded"]);
  assert.deepEqual([c.place, c.note], ["desk", "no changes yet"]);
  assert.deepEqual([d.place, d.note], ["gate", "being checked"]);
  assert.equal(e.note, "in brand-new, which has no room");
  // A folder only the worktree has gets a room of its own.
  assert.ok(roomList([{ name: "src", size_bytes: 9 }], ["brand-new"]).some((r) => r.name === "brand-new"));
});

test("two runs in one room are two figures, both named", () => {
  const d = demoSite("busy");
  const plan = floorPlan({
    inner: INNER, areas: areasOf(d, "core"), runs: d.site.runs.filter((r) => r.scope === "core"),
    scope: scopeOf(d, "core"), waiting: nothing, done: 2, failed: 0,
  });
  const inSrc = plan.figures.filter((f) => f.room === "src");
  assert.equal(inSrc.length, 2);
  assert.notEqual(inSrc[0].x, inSrc[1].x);
  assert.ok(plan.notes.some((n) => n.type === "who" && n.text === "builder, reviewer"));
  assert.equal(plan.parcels.length, 2);
});

test("a yard has desks for its own agents and no rooms", () => {
  const d = demoSite("trouble");
  const plan = floorPlan({
    inner: INNER, yard: true, areas: areasOf(d, "meadowbrook"), runs: [], scope: scopeOf(d, "meadowbrook"),
    waiting: waitingOf(tasksOf(d, "meadowbrook"), NOW), done: 1, failed: 1,
  });
  assert.deepEqual(plan.rooms, []);
  assert.equal(plan.desks.length, 6, "the undeclared default harness is nobody");
  assert.equal(plan.crates.length, 2);
  assert.equal(plan.failed.length, 1);
  const [free] = plan.figures.filter((f) => f.ready);
  assert.equal(free.agent, "foreman");
  assert.equal(free.x, plan.desks.find((s) => s.agent === "foreman").x, "it sits at its desk");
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
  assert.equal(sentence(busy.site.runs, inboxItems(busy.operations)),
    "5 agents are working. 1 task waits for you, 2 tasks are stuck, 1 agent does not start.");
  assert.equal(sentence([], []), "Nobody is working. Nothing is stuck.");
  assert.equal(sentence([], [], false), "Nobody is working. What is stuck could not be read.");
});

/// Issue #492: a question that was answered is the agent's to pick up, and
/// every place on the page says so.
test("an answered question waits for nobody", () => {
  const d = demoSite("trouble");
  const question = d.operations.attention.find((e) => e.kind === "blocked");
  question.answered_at = new Date(NOW - 60000).toISOString();
  const rows = inboxItems(d.operations);
  const runs = withReport(d.site.runs, d.operations);
  assert.equal(sentence(runs, rows),
    "5 agents are working. 1 answer is not picked up yet, 2 tasks are stuck, 1 agent does not start.");
  assert.equal(troubleLine(rows.filter((r) => r.scope === "ledger")), "answered, not picked up yet, 2\u00a0h");

  const held = runs.find((r) => r.run_id === question.run_id);
  assert.equal(agentState({ name: held.agent, declared: true, state: "ready" }, held.scope, runs), "answered, not picked up yet");
  const [van] = vansOf(layout(d), [held], NOW, new Map());
  assert.equal(van.state, "answered");
  assert.match(vanText(van, "2 h"), /answered, not picked up yet/);
  assert.equal(poses([van], NOW)[0].moving, false, "nobody is at work on it");
  const inside = floorPlan({ inner: INNER, areas: areasOf(d, held.scope), runs: [held], scope: scopeOf(d, held.scope), waiting: nothing, done: 0, failed: 0 });
  assert.equal(inside.figures[0].tone, null);
  // Without the answer it waits for a person, in all of them.
  const [asked] = withReport([held], { attention: [] });
  assert.equal(vansOf(layout(d), [asked], NOW, new Map())[0].state, "waiting");
  assert.equal(floorPlan({ inner: INNER, areas: [], runs: [asked], scope: scopeOf(d, held.scope), waiting: nothing, done: 0, failed: 0 }).figures[0].tone, "warn");
});

/// Issue #492: one report, one number of problems, wherever it is counted.
test("the strip, the signs, the sentence, the Inbox and Operations count the same entries", () => {
  const d = demoSite("trouble");
  const now = new Date(NOW).toISOString();
  const more = (kind, scope, extra) => ({ kind, severity: "medium", scope, since: now, age_s: 60, actions: [], reason: "", ...extra });
  d.operations.attention.push(
    more("schedule_missed", "handbook", { task_id: "t-missed", title: "Rebuild the index" }),
    more("suspected_stuck", "core", { task_id: "t-quiet", run_id: "r-quiet", title: "Sort the parcels", also: ["aging"] }),
  );
  // Late and at work: said beside its run, and no problem anywhere.
  const late = d.site.runs.find((r) => r.status === "running");
  d.operations.aging.items = [{ run_id: late.run_id, task_id: late.task_id, title: late.task_title, scope: late.scope, stage: "running", age_s: 9000, worked_s: 9000, note: "running for 2.5h, past the high bound of its estimate (2h)" }];

  const rows = inboxItems(d.operations);
  const count = d.operations.attention.length;
  assert.equal(rows.length, count, "the Inbox, and the strip above the plan");
  assert.equal(attentionRows(d.operations).length, count, "Operations");
  const signs = joinAttention(layout(d), rows);
  const onPlaces = [...signs.at.values()].flat().length;
  assert.equal(onPlaces + signs.elsewhere.length, count, "the signs on the places");
  assert.equal(signs.within.get("meadowbrook") + signs.elsewhere.length, count, "the area that holds them all");
  const said = sentence(d.site.runs, rows).split(". ")[1].match(/\d+/g).map(Number);
  assert.equal(said.reduce((a, b) => a + b, 0), count, "the sentence");

  const shown = withReport(d.site.runs, d.operations);
  assert.match(shown.find((r) => r.run_id === late.run_id).late, /past the high bound/);
  assert.equal(shown.filter((r) => r.late).length, 1);
});

test("ages are whole units, spelled", () => {
  assert.deepEqual([40, 17 * 60, 5.2 * 3600, 3 * 86400, undefined].map(ageText), ["40\u00a0s", "17\u00a0min", "5\u00a0h", "3\u00a0d", "—"]);
});

test("who is working comes from the site's runs alone", () => {
  // `active` says the opposite on purpose: nothing on this page reads it.
  const scope = { name: "s", agents: [] };
  const agent = (name, more) => ({ name, declared: true, lifetime: "permanent", state: "ready", active: [], ...more });
  const runs = [{ scope: "s", agent: "a", status: "running" }, { scope: "s", agent: "b", status: "blocked" }, { scope: "t", agent: "c", status: "running" }];
  assert.deepEqual([...workingAt(runs, "s")], ["a"]);
  assert.equal(agentState(agent("a"), scope.name, runs), "working");
  assert.equal(agentState(agent("b"), scope.name, runs), "waits for you");
  assert.equal(agentState(agent("c", { active: ["x"] }), scope.name, runs), "free");
  assert.equal(agentState(agent("d", { lifetime: "task" }), scope.name, runs), "starts when needed");
  assert.equal(agentState(agent("e", { state: "failed" }), scope.name, runs), "does not start");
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
  const plan = floorPlan({ inner: INNER, areas: areasOf(d, "core"), runs: d.site.runs.filter((r) => r.scope === "core"), scope: scopeOf(d, "core"), waiting: nothing, done: 0, failed: 0 });
  for (const f of plan.figures.filter((f) => f.key?.startsWith("room:"))) {
    const room = plan.rooms.find((r) => `room:${r.name}` === f.key);
    if (room.d >= 1.7) assert.ok(f.z - 0.68 >= room.z + NAME_STRIP - 1e-9);
  }
});
