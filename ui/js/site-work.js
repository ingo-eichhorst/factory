//! What is going on in the site plan's buildings and on its streets (#413),
//! with no DOM and no three.js: which rooms a floor has, who stands where,
//! what waits and what is finished, which van drives which way, and the words
//! for all of it.
//!
//! Every answer comes from a fact the daemon served. Where there is none --
//! no worktree, no folder sizes, no attention list -- it says so and nothing
//! stands in for it.

import { nodeOf, route, lanePath, ROAD, SETBACK } from "./site-model.js";
import { notStarted } from "./pending-model.js";
import { kindLabel } from "./operations-model.js";

// -------------------------------------------------------------------- trouble

/// Waiting or late is amber; broken is red. Nothing else on the page is
/// either colour.
const WAITING = new Set(["blocked", "suspected_stuck", "aging", "schedule_late"]);
const WORDS = {
  blocked: "waits for you",
  failed_exhausted: "stuck",
  harness_unhealthy: "does not start",
};

/// The same for a count of them, one and several.
const SAID = {
  suspected_stuck: ["task may be stuck", "tasks may be stuck"],
  aging: ["task runs long", "tasks run long"],
  schedule_late: ["schedule is late", "schedules are late"],
  schedule_missed: ["schedule missed slots", "schedules missed slots"],
  liveness_lost: ["agent lost its session", "agents lost their sessions"],
  triggered_signpost: ["signpost is triggered", "signposts are triggered"],
  sandbox_not_ready: ["sandbox is not ready", "sandboxes are not ready"],
  sandbox_image_stale: ["sandbox image is stale", "sandbox images are stale"],
  credential_expiring: ["credential is expiring", "credentials are expiring"],
};

/// An age in whole units, spelled for reading at a glance: "17 min", "5 h".
export function ageText(secs) {
  if (!Number.isFinite(secs)) return "—";
  const s = Math.max(0, secs);
  // A number and its unit never break apart.
  const spelled = (n, unit) => `${Math.round(n)}\u00a0${unit}`;
  if (s < 90) return spelled(s, "s");
  if (s < 5400) return spelled(s / 60, "min");
  if (s < 36 * 3600) return spelled(s / 3600, "h");
  return spelled(s / 86400, "d");
}

export const toneOf = (row) => (WAITING.has(row.kind) ? "warn" : "fault");
/// A question that was answered waits for nobody: it is the agent's turn.
const ANSWERED = "answered, not picked up yet";
export const wordsOf = (row) => (row.answered_at ? ANSWERED : WORDS[row.kind] || kindLabel(row.kind));

/// The worst of a place's rows in a few words, and how many more there are.
export function troubleLine(rows) {
  const [first] = rows;
  const more = rows.length > 1 ? ` +${rows.length - 1}` : "";
  return `${wordsOf(first)}, ${ageText(first.age)}${more}`;
}

export const worstTone = (rows) => (rows.some((r) => toneOf(r) === "fault") ? "fault" : "warn");

/// `/api/site`'s runs with what only the attention report knows of them
/// (#492): when a blocked run's question was answered, and that a run takes
/// longer than expected.
export function withReport(runs, report) {
  const answered = new Map((report?.attention || []).filter((r) => r.run_id && r.answered_at).map((r) => [r.run_id, r.answered_at]));
  const notes = new Map((report?.aging?.items || []).filter((it) => it.run_id && it.note).map((it) => [it.run_id, it.note]));
  return runs.map((run) => ({ ...run, answered_at: answered.get(run.run_id), late: notes.get(run.run_id) }));
}

const isBlocked = (run) => !run.ended_at && run.status === "blocked";
const waitsForYou = (run) => isBlocked(run) && !run.answered_at;

// ---------------------------------------------------------------- the waiting

/// A scope's tasks as the plan shows them: crates for what is due or waiting
/// for a slot; what is not due and what nobody started are only numbers.
export function waitingOf(tasks, now) {
  const split = notStarted(tasks, now);
  return { crates: [...split.waiting, ...split.due], later: split.later.length, manual: split.manual.length };
}

const DAY = 86400000;
export function finishedToday(tasks, now) {
  return tasks
    .filter((t) => t.status === "done" && now - Date.parse(t.updated_at) < DAY)
    .sort((a, b) => Date.parse(b.updated_at) - Date.parse(a.updated_at));
}

/// The scope in one or two grey lines; the two kinds of "not started" as
/// `pending-model.js` tells them apart.
export function quietWaiting({ later, manual }) {
  return [
    later ? `${later} not due yet` : "",
    manual ? `${manual} waiting for someone to start ${manual === 1 ? "it" : "them"}` : "",
  ].filter(Boolean);
}

// ---------------------------------------------------------------------- rooms

export const MAX_ROOMS = 8;
const MIN_SHARE = 0.07;

/// The rooms of one floor: the eight largest folders and the rest together.
/// A folder a run changed that the walk does not know -- it exists only in the
/// run's worktree -- gets a small room of its own, or counts into "other".
export function roomList(areas, changed = []) {
  const sorted = (areas || []).slice().sort((a, b) => b.size_bytes - a.size_bytes || (a.name < b.name ? -1 : 1));
  const top = sorted.slice(0, MAX_ROOMS).map((a) => ({ name: a.name, bytes: a.size_bytes }));
  const rest = sorted.slice(MAX_ROOMS);
  if (rest.length) top.push({ name: "other", bytes: rest.reduce((n, a) => n + a.size_bytes, 0), folds: rest.map((a) => a.name) });
  const known = new Set(sorted.map((a) => a.name));
  for (const name of changed) {
    if (!known.has(name) && !rest.length && !top.some((r) => r.name === name)) top.push({ name, bytes: 0 });
  }
  return top;
}

/// Which room a changed folder is in.
export function roomFor(rooms, folder) {
  return rooms.find((r) => r.name === folder) || rooms.find((r) => r.name === "other") || null;
}

/// Cut `rect` into one piece per room, by size but never below a readable
/// share: the list is halved by weight and the longer side cut, again and
/// again.
export function cutRooms(rooms, rect) {
  const total = rooms.reduce((n, r) => n + r.bytes, 0);
  const weighed = rooms
    .map((r) => ({ ...r, weight: total ? Math.max(r.bytes / total, MIN_SHARE) : 1 }))
    .sort((a, b) => b.weight - a.weight || (a.name < b.name ? -1 : 1));
  const out = [];
  const cut = (list, { x, z, w, d }) => {
    if (list.length === 1) return out.push({ ...list[0], x, z, w, d });
    const sum = list.reduce((n, r) => n + r.weight, 0);
    let at = 1, run = list[0].weight;
    while (at < list.length - 1 && run + list[at].weight / 2 < sum / 2) run += list[at++].weight;
    const share = run / sum;
    // Names are written across, so rooms should rather be wide than deep.
    if (w >= d * 1.7) {
      cut(list.slice(0, at), { x, z, w: w * share, d });
      cut(list.slice(at), { x: x + w * share, z, w: w * (1 - share), d });
    } else {
      cut(list.slice(0, at), { x, z, w, d: d * share });
      cut(list.slice(at), { x, z: z + d * share, w, d: d * (1 - share) });
    }
  };
  if (weighed.length) cut(weighed, rect);
  return out;
}

/// Scenery only: what a folder of this name most likely holds.
export function furnitureFor(name) {
  if (/^(docs?|documentation|wiki|notes|reports?|spec|specs|templates|drafts|\.specs)$/i.test(name)) return "shelf";
  if (/^(data|assets|media|fixtures|images|static|public|vendor)$/i.test(name)) return "rack";
  return "desk";
}

// ------------------------------------------------------------------ occupants

const AT_WORK = new Set(["running", "blocked", "verifying"]);
const BUSY = new Set(["running", "verifying"]);

/// The one answer to "who is working" on this page, from `/api/site`'s runs:
/// the labels, the sentence, the figures and the list of agents all ask here,
/// so that they cannot contradict each other while another source catches up.
export function workingAt(runs, scope) {
  return new Set(runs.filter((r) => r.scope === scope && !r.ended_at && BUSY.has(r.status)).map((r) => r.agent));
}

/// What one declared (or running) agent is doing: working, waiting for a
/// person, answered and not yet on with it, not starting, up and free, or
/// started when there is work.
export function agentState(agent, scope, runs) {
  if (workingAt(runs, scope).has(agent.name)) return "working";
  const held = runs.filter((r) => r.scope === scope && r.agent === agent.name && isBlocked(r));
  if (held.length) return held.some(waitsForYou) ? "waits for you" : ANSWERED;
  if (agent.error || agent.state === "failed") return "does not start";
  return agent.lifetime !== "task" && agent.state === "ready" ? "free" : "starts when needed";
}

/// Where each open run of a scope is: in the room of the folder it changed
/// last, at the inspection gate while it is verified, at the front desk when
/// the place is not recorded or nothing is changed yet.
export function occupants(runs, rooms) {
  return runs
    .filter((r) => !r.ended_at && AT_WORK.has(r.status))
    .sort((a, b) => Date.parse(a.started_at) - Date.parse(b.started_at) || (a.run_id < b.run_id ? -1 : 1))
    .map((r) => {
      const folders = r.changes?.folders;
      const latest = folders?.[0]?.name;
      const room = latest ? roomFor(rooms, latest) : null;
      let place, note;
      if (r.status === "verifying") [place, note] = ["gate", "being checked"];
      else if (!r.changes) [place, note] = ["desk", "place not recorded"];
      else if (!latest) [place, note] = ["desk", "no changes yet"];
      else if (room) [place, note] = ["room", `in ${latest}`];
      else [place, note] = ["desk", `in ${latest}, which has no room`];
      return {
        run: r, place, note, room: place === "room" ? room.name : null,
        touched: (folders || []).slice(1, 4).map((f) => roomFor(rooms, f.name)?.name).filter((n) => n && n !== room?.name),
      };
    });
}

/// Standing agents that are up and have nothing to do.
export function readyAgents(scope, runs) {
  return (scope?.agents || []).filter((a) => a.declared && agentState(a, scope.name, runs) === "free");
}

// ------------------------------------------------------------------ the floor

const CRATES = 6;
/// The strip along a room's back wall that stays bare, for its name.
export const NAME_STRIP = 0.7;

/// Everything inside one building or yard, in its own coordinates (`x` east,
/// `z` south, origin at its centre). Work goes left to right: goods in, the
/// rooms, goods out; the front desk, the ready area and the inspection gate
/// run along the door wall.
export function floorPlan({ inner, yard = false, areas, areasKnown = true, runs, scope, waiting, done, failed }) {
  const { x0, x1, z0, z1 } = inner;
  const w = x1 - x0, d = z1 - z0;
  // Narrow lanes: goods in, goods out, and the front desk along the door.
  const side = Math.min(0.95, w * 0.12), front = Math.min(1.0, d * 0.17);
  const rect = { x: x0 + side, z: z0, w: w - side * 2, d: d - front };
  const changed = runs.flatMap((r) => (r.changes?.folders || []).map((f) => f.name));
  const rooms = yard || !areasKnown ? [] : cutRooms(roomList(areas, changed), rect);
  const standing = scope?.agents.filter((a) => a.declared) || [];
  const at = occupants(runs, rooms);
  const frontZ = z1 - front / 2;
  const plan = {
    yard, rooms, figures: [], links: [], desks: [], notes: [],
    crates: [], parcels: [], failed: [],
    gate: { x: x1 - side - 0.35, z: frontZ },
    front: { x: (x0 + x1) / 2, z: frontZ },
  };

  if (yard) {
    // An area's own work in the open: a desk each, no rooms.
    const n = standing.length, cols = Math.max(1, Math.ceil(Math.sqrt(n * 1.6))), rows = Math.ceil(n / cols);
    standing.forEach((agent, i) => {
      plan.desks.push({
        agent: agent.name,
        x: rect.x + ((i % cols) + 0.5) * (rect.w / cols),
        z: rect.z + (Math.floor(i / cols) + 0.5) * (rect.d / Math.max(1, rows)),
      });
    });
  }

  const inPlace = new Map();
  for (const one of at) {
    const desk = yard && plan.desks.find((s) => s.agent === one.run.agent);
    const room = one.room && rooms.find((r) => r.name === one.room);
    const key = one.place === "gate" ? "gate" : desk ? `desk:${desk.agent}` : room ? `room:${room.name}` : "front";
    const base = one.place === "gate" ? plan.gate : desk ? { x: desk.x, z: desk.z + 0.3 }
      // Far enough from the back wall that its desk leaves the name's strip free.
      : room ? { x: room.x + room.w / 2, z: Math.min(room.z + room.d - 0.3, Math.max(room.z + room.d / 2, room.z + NAME_STRIP + 0.68)) } : plan.front;
    const list = inPlace.get(key) || [];
    list.push(one);
    inPlace.set(key, list);
    plan.figures.push({ ...one, key, base, slot: list.length - 1, tone: waitsForYou(one.run) ? "warn" : null });
  }
  // Those who share a spot stand side by side, and are named together.
  for (const figure of plan.figures) {
    const count = inPlace.get(figure.key).length;
    figure.x = figure.base.x + (figure.slot - (count - 1) / 2) * Math.min(0.42, 1.6 / count);
    figure.z = figure.base.z;
    delete figure.base;
    for (const name of figure.touched) {
      const room = rooms.find((r) => r.name === name);
      if (room) plan.links.push({ from: [figure.x, figure.z], to: [room.x + room.w / 2, room.z + room.d / 2] });
    }
  }
  for (const [key, list] of inPlace) {
    const figures = plan.figures.filter((f) => f.key === key);
    plan.notes.push({
      type: "who",
      x: figures.reduce((n, f) => n + f.x, 0) / figures.length,
      z: figures[0].z,
      text: list.map((o) => o.run.agent).join(", "),
      agents: list.map((o) => o.run.agent),
    });
  }

  // Up and free: at its desk in a yard, else in the ready area by the door.
  readyAgents(scope, runs).forEach((agent, i) => {
    const desk = plan.desks.find((s) => s.agent === agent.name);
    const at = desk ? { x: desk.x, z: desk.z + 0.3 } : { x: x0 + side + 0.3 + i * 0.4, z: frontZ };
    plan.figures.push({ ready: true, agent: agent.name, ...at });
    if (!desk) plan.notes.push({ type: "goods", x: at.x, z: at.z + 0.2, text: `${agent.name}, free`, agents: [agent.name] });
  });

  for (let i = 0; i < Math.min(CRATES, waiting.crates.length); i++) {
    plan.crates.push({ x: x0 + side / 2 + (i % 2 ? 0.24 : -0.24) * Math.min(1, side), z: z0 + 0.4 + Math.floor(i / 2) * 0.54 });
  }
  for (let i = 0; i < Math.min(CRATES, done); i++) {
    plan.parcels.push({ x: x1 - side / 2 + (i % 2 ? 0.22 : -0.22) * Math.min(1, side), z: z0 + 0.35 + Math.floor(i / 2) * 0.46 });
  }
  // The red bay sits at the front of goods out.
  for (let i = 0; i < Math.min(3, failed); i++) plan.failed.push({ x: x1 - side / 2, z: z1 - 0.35 - i * 0.45 });

  for (const room of rooms) plan.notes.push({ type: "room", x: room.x + 0.1, z: room.z + 0.1, w: room.w, d: room.d, text: room.name });
  if (!yard && !areasKnown) plan.notes.push({ type: "room", x: rect.x + 0.1, z: rect.z + 0.1, w: rect.w, d: rect.d, text: "folders not read" });
  const under = (pile) => Math.max(...pile.map((p) => p.z)) + 0.3;
  if (waiting.crates.length) plan.notes.push({ type: "goods", x: x0 + side / 2, z: under(plan.crates), text: `${waiting.crates.length} to start` });
  if (done) plan.notes.push({ type: "goods", x: x1 - side / 2, z: under(plan.parcels), text: `${done} done` });
  return plan;
}

// ----------------------------------------------------------------------- vans

export const SPEED = 4.5;       // grid units a second
const DWELL = 2;                // seconds a shuttle stands at either end
export const VAN = 1.55;        // a van and the space behind it
/// How far short of the door a van halts: on the street, beside the drive, so
/// that it covers no door.
const HALT = SETBACK + ROAD / 2 + VAN * 0.45;

export function lengthOf(path) {
  let total = 0;
  for (let i = 1; i < path.length; i++) total += Math.hypot(path[i].x - path[i - 1].x, path[i].y - path[i - 1].y);
  return total;
}

/// The point `s` units along a path and the direction of travel there.
export function pointAt(path, s) {
  let left = Math.max(0, s);
  for (let i = 1; i < path.length; i++) {
    const a = path[i - 1], b = path[i];
    const leg = Math.hypot(b.x - a.x, b.y - a.y);
    if (leg && (left <= leg || i === path.length - 1)) {
      const t = Math.min(1, left / leg);
      return { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t, dx: (b.x - a.x) / leg, dy: (b.y - a.y) / leg };
    }
    left -= leg;
  }
  return { ...path[0], dx: 0, dy: -1 };
}

/// A small round on the street before the building's own door, for work it
/// gave itself. It ends beside the drive, where the van parks.
function forecourt(site, scope) {
  const door = site.nodes.get(nodeOf(site, scope));
  const x = door.x, street = door.y + SETBACK + ROAD / 2, off = ROAD / 4;
  const at = (dx, dy) => ({ x: x + dx, y: street + dy });
  return [at(-1.3, -off), at(-2.4, -off), at(-2.4, off), at(1.1, off), at(1.1, -off), at(-1.3, -off)];
}

/// One van per open run, and one for a run that only just ended, on its way
/// back. `seen` remembers when this page first saw a run ended, which is when
/// its trip back starts.
export function vansOf(site, runs, now, seen) {
  const vans = [];
  for (const run of runs) {
    const to = nodeOf(site, run.scope);
    if (to === "main") continue;
    const self = run.requested_by != null && nodeOf(site, run.requested_by) === to;
    const out = self ? forecourt(site, run.scope) : lanePath(route(site, run.requested_by ?? null, run.scope));
    if (out.length < 2) continue;
    const back = self ? out : lanePath(route(site, run.scope, run.requested_by ?? null));
    const van = {
      run, self, out, back, length: lengthOf(out), backLength: lengthOf(back),
      from: self ? run.scope : run.requested_by ?? null, to: run.scope,
    };
    if (run.ended_at) {
      if (!seen.has(run.run_id)) seen.set(run.run_id, now);
      van.ended = seen.get(run.run_id);
      van.failed = run.status === "failed";
      van.state = "leaving";
    } else {
      seen.delete(run.run_id);
      van.state = run.status === "blocked" ? (run.answered_at ? "answered" : "waiting")
        : run.status === "running" || run.status === "verifying" ? "working" : "arriving";
    }
    vans.push(van);
  }
  return vans.sort((a, b) => Date.parse(a.run.started_at) - Date.parse(b.run.started_at) || (a.run.run_id < b.run.run_id ? -1 : 1));
}

/// Where the trip out ends.
export const endOf = (van) => (van.self ? van.length : Math.max(0, van.length - HALT));

/// Nothing is going on in these: the van stands at the door.
const PARKED = new Set(["waiting", "answered"]);

/// Where one van is at `now`. `moving` is whether it will be somewhere else a
/// frame later. `still` (reduced motion) parks every van at its door and
/// leaves out the trip back.
function place(van, now, still, queued, space) {
  const end = endOf(van);
  const atDoor = () => ({ path: van.out, s: end - queued * space, moving: false });
  if (van.state === "leaving") {
    const s = ((now - van.ended) / 1000) * SPEED;
    return still || s >= van.backLength ? null : { path: van.back, s, moving: true };
  }
  if (still || PARKED.has(van.state)) return atDoor();
  const age = Math.max(0, (now - Date.parse(van.run.started_at)) / 1000);
  const trip = end / SPEED;
  if (van.state === "arriving") return age < trip ? { path: van.out, s: age * SPEED, moving: true } : atDoor();
  if (van.self) return { path: van.out, s: (age * SPEED * 0.5) % van.length, moving: true };
  const back = van.backLength / SPEED;
  const t = age % (trip + back + DWELL * 2);
  if (t < trip) return { path: van.out, s: t * SPEED, moving: true };
  if (t < trip + DWELL) return { path: van.out, s: end, moving: true, halted: true };
  if (t < trip + DWELL + back) return { path: van.back, s: (t - trip - DWELL) * SPEED, moving: true };
  return { path: van.back, s: van.backLength, moving: true, halted: true };
}

/// Every van's pose, no two on top of each other: those parked at one door
/// queue up behind each other, and a van that would sit in another going the
/// same way holds back.
export function poses(vans, now, still = false, scale = 1) {
  const space = VAN * scale;
  const queues = new Map();
  const out = [];
  const placed = [];
  const order = vans.slice().sort((a, b) => (PARKED.has(a.state) ? 0 : 1) - (PARKED.has(b.state) ? 0 : 1));
  for (const van of order) {
    const parks = still || PARKED.has(van.state) || (van.state === "arriving" && (now - Date.parse(van.run.started_at)) / 1000 >= endOf(van) / SPEED);
    let queued = 0;
    if (parks && van.state !== "leaving") {
      queued = queues.get(van.to) || 0;
      queues.set(van.to, queued + 1);
    }
    const spot = place(van, now, still, queued, space);
    if (!spot) continue;
    let s = spot.s, p = pointAt(spot.path, s);
    // Vans keep their distance whatever way they face -- round a corner, or
    // halted nose to nose from two sides. Only two driving past each other in
    // opposite lanes may come close.
    const halted = !spot.moving || spot.halted;
    const inTheWay = (q) => Math.hypot(q.x - p.x, q.y - p.y) < space * 0.95 &&
      (halted || q.halted || q.dx * p.dx + q.dy * p.dy > -0.5);
    for (let i = 0; i < 60 && s > 0 && placed.some(inTheWay); i++) {
      s -= 0.2;
      p = pointAt(spot.path, s);
    }
    placed.push({ ...p, halted });
    out.push({ van, ...p, moving: spot.moving });
  }
  return out;
}

/// What a van's label says.
export function vanText(van, sinceText) {
  const { run } = van;
  const from = van.self ? `${run.scope} itself` : van.from ?? "the main gate";
  const what = van.state === "leaving" ? (van.failed ? "failed, going back" : "done, going back")
    : van.state === "waiting" ? "waiting for you" : van.state === "answered" ? ANSWERED : van.state === "arriving" ? "on its way" : "working";
  return `${run.agent} · ${run.task_title} · from ${from} to ${run.scope} · ${what} · since ${sinceText}`;
}

// ---------------------------------------------------------------------- words

const count = (n, one, many) => `${n} ${n === 1 ? one : many}`;

/// The whole site, or one place, in a sentence or two.
export function sentence(runs, rows, known = true) {
  const working = [...new Set(runs.map((r) => r.scope))].reduce((n, scope) => n + workingAt(runs, scope).size, 0);
  const first = working ? `${count(working, "agent is", "agents are")} working.` : "Nobody is working.";
  if (!known) return `${first} What is stuck could not be read.`;
  const blocked = rows.filter((r) => r.kind === "blocked");
  const answered = blocked.filter((r) => r.answered_at).length, waits = blocked.length - answered;
  const down = rows.filter((r) => r.kind === "harness_unhealthy").length;
  const stuck = rows.filter((r) => r.kind === "failed_exhausted").length;
  // Everything else is named too, as the strip names it (#415).
  const rest = new Map();
  for (const r of rows) {
    if (!["blocked", "harness_unhealthy", "failed_exhausted"].includes(r.kind)) rest.set(r.kind, (rest.get(r.kind) || 0) + 1);
  }
  const parts = [
    waits ? count(waits, "task waits for you", "tasks wait for you") : "",
    answered ? count(answered, "answer is not picked up yet", "answers are not picked up yet") : "",
    stuck ? count(stuck, "task is stuck", "tasks are stuck") : "",
    down ? count(down, "agent does not start", "agents do not start") : "",
    ...[...rest].map(([kind, n]) => (SAID[kind] ? count(n, ...SAID[kind]) : `${n} × ${kindLabel(kind)}`)),
  ].filter(Boolean);
  return `${first} ${parts.length ? `${parts.join(", ")}.` : "Nothing is stuck."}`;
}
