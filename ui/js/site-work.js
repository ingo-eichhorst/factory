//! What is going on in the site plan's buildings and on its streets (#413),
//! with no DOM and no three.js: which rooms a floor has, who stands where,
//! what waits and what is finished, which van drives which way, and the words
//! for all of it.
//!
//! Every answer comes from a fact the daemon served. Where there is none --
//! no place, no folder sizes, no attention list -- it says so and nothing
//! stands in for it.

import { nodeOf, route, lanePath, ROAD, SETBACK } from "./site-model.js";
import { notStarted } from "./pending-model.js";
import { kindLabel } from "./operations-model.js";

// -------------------------------------------------------------------- trouble

/// Waiting on a person is amber; broken is red. Nothing else on the page is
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
export const wordsOf = (row) => WORDS[row.kind] || kindLabel(row.kind);

/// The worst of a place's rows in a few words, and how many more there are.
export function troubleLine(rows) {
  const [first] = rows;
  const more = rows.length > 1 ? ` +${rows.length - 1}` : "";
  return `${wordsOf(first)}, ${ageText(first.age)}${more}`;
}

export const worstTone = (rows) => (rows.some((r) => toneOf(r) === "fault") ? "fault" : "warn");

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
/// Where those are whose place is not known (#493): inside, and no folder. It
/// is there whenever a scope has agents, so that no room moves when one comes
/// in. A folder may have the same name, so it is found by `common`.
export const COMMON = { name: "common room", common: true, bytes: 0, share: 0.14 };

/// The rooms of one floor: the eight largest folders and the rest together.
/// A folder somebody works in that the walk does not know -- it exists only in
/// their worktree -- gets a small room of its own, or counts into "other".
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

/// Which room a folder is in.
export function roomFor(rooms, folder) {
  const named = (name) => rooms.find((r) => r.name === name && !r.common);
  return named(folder) || named("other") || null;
}

/// Cut `rect` into one piece per room, by size but never below a readable
/// share: the list is halved by weight and the longer side cut, again and
/// again.
export function cutRooms(rooms, rect) {
  const total = rooms.reduce((n, r) => n + r.bytes, 0);
  const weighed = rooms
    .map((r) => ({ ...r, weight: total ? Math.max(r.bytes / total, r.share || MIN_SHARE) : 1 }))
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

// ------------------------------------------------------------------ everybody

/// What an instance is doing, in words. `/api/site` says it once for everybody
/// (#493), and the figures, the labels, the sentence and the panel all read it
/// there, so that they cannot contradict each other.
export const DOING = {
  starting: "starting", working: "working", checking: "being checked", waiting: "waits for you", resting: "free",
  up: "up", failed: "does not start", lost: "lost its session", down: "not running",
};
const BUSY = new Set(["working", "checking"]);
const NOT_UP = new Set(["failed", "lost"]);
/// Who is named and drawn first where not everybody fits.
const ORDER = ["failed", "lost", "waiting", "starting", "working", "checking", "up", "resting", "down"];
const orderOf = (one) => ORDER.indexOf(one.doing);

/// The one answer to "who is working" on this page.
export const workingAt = (instances, scope) => instances.filter((one) => one.scope === scope && BUSY.has(one.doing));

/// Everybody by id with what they are called: the agent's name, and where its
/// scope has more than one of them, which one it is.
export function namesOf(instances) {
  const groups = new Map();
  for (const one of instances) {
    const key = JSON.stringify([one.scope, one.agent]);
    groups.set(key, [...(groups.get(key) || []), one]);
  }
  const names = new Map();
  for (const group of groups.values()) {
    const runs = group.filter((one) => one.instance == null)
      .sort((a, b) => Date.parse(a.since?.at) - Date.parse(b.since?.at) || (a.id < b.id ? -1 : 1));
    for (const one of group) {
      const of = one.instance != null ? (one.instance > 1 ? ` #${one.instance}` : "")
        : group.length === 1 ? "" : ` · run${runs.length > 1 ? ` ${runs.indexOf(one) + 1}` : ""}`;
      names.set(one.id, `${one.agent}${of}`);
    }
  }
  return names;
}

const NO_PLACE = {
  nothing_changed: "nothing changed yet",
  none_seen: "no change of its own seen yet",
  shared: "others work in the same folder, so whose change it was is not known",
  not_observed: "where it works is not known",
};

/// Where one instance is, and that in words: at the front desk until it has
/// taken up its work, at the inspection gate while that is checked, else in
/// the room of the folder it works in. Without one it is in the common room.
export function whereOf(one, rooms, now = Date.now()) {
  if (one.doing === "starting" && !one.place) return { place: "desk", room: null, note: "at the front desk" };
  if (one.doing === "checking") return { place: "gate", room: null, note: "at the inspection gate" };
  const at = one.place;
  const room = at ? roomFor(rooms, at.folder) : null;
  const note = !at ? NO_PLACE[one.no_place] || ""
    : !at.last ? `in ${at.folder}`
      : `last in ${at.folder}${at.at ? `, ${ageText((now - Date.parse(at.at)) / 1000)} ago` : ""}`;
  return { place: room ? "room" : "common", room: room?.name ?? null, note };
}

/// Every folder somebody works in or has changed.
export const foldersOf = (instances) => instances.flatMap((one) => [...(one.place ? [one.place.folder] : []), ...(one.touched || [])]);

/// The words of a note over those who share a place: `{say, people}` parts,
/// and how many are not named.
export function peopleText(note) {
  const parts = note.parts.map(({ say, people }) => `${say ? `${say}: ` : ""}${people.map((p) => p.name).join(", ")}`);
  return `${parts.join(" · ")}${note.more ? ` +${note.more}` : ""}`;
}

// ------------------------------------------------------------------ the floor

const CRATES = 6;
/// The strip along a room's back wall that stays bare, for its name.
export const NAME_STRIP = 0.7;
/// How close two figures stand, and how many one place shows at most.
const APART = 0.55;
const SHOWN = 5;

/// Everything inside one building or yard, in its own coordinates (`x` east,
/// `z` south, origin at its centre). Work goes left to right: goods in, the
/// rooms, goods out; the front desk and the inspection gate run along the door
/// wall. `people` is every instance here, `staffed` whether any agent is
/// declared. A yard has the same places as a building, without walls.
export function floorPlan({ inner, yard = false, areas, areasKnown = true, people = [], staffed = false, waiting, done, failed }) {
  const { x0, x1, z0, z1 } = inner;
  const w = x1 - x0, d = z1 - z0;
  // Narrow lanes: goods in, goods out, and the front desk along the door.
  const side = Math.min(0.95, w * 0.12), front = Math.min(1.0, d * 0.17);
  const rect = { x: x0 + side, z: z0, w: w - side * 2, d: d - front };
  const here = people.filter((one) => one.doing !== "down");
  const rooms = cutRooms([
    ...(areasKnown ? roomList(areas, foldersOf(here)) : []),
    ...(staffed || here.length ? [COMMON] : []),
  ], rect);
  const frontZ = z1 - front / 2;
  const plan = {
    yard, rooms, figures: [], links: [], notes: [], crates: [], parcels: [], failed: [],
    gate: { x: x1 - side - 0.35, z: frontZ },
    front: { x: (x0 + x1) / 2, z: frontZ },
  };

  // Everybody by the place they share.
  const names = namesOf(people);
  const places = new Map();
  for (const one of here) {
    const { place, room } = whereOf(one, rooms);
    const key = place === "room" ? `room:${room}` : place;
    places.set(key, [...(places.get(key) || []), one]);
  }
  for (const [key, all] of places) {
    const room = key === "common" ? rooms.find((r) => r.common) : key.startsWith("room:") ? rooms.find((r) => !r.common && `room:${r.name}` === key) : null;
    const base = key === "gate" ? plan.gate : !room ? plan.front
      // Far enough from the back wall that a desk leaves the name's strip free.
      : { x: room.x + room.w / 2, z: Math.min(room.z + room.d - 0.3, Math.max(room.z + room.d / 2, room.z + NAME_STRIP + 0.68)) };
    // As many as stand side by side there, those first who need a look.
    const wide = key === "gate" ? 1.2 : room ? room.w : rect.w - 2.4;
    const fits = Math.max(1, Math.min(SHOWN, Math.floor((wide - 0.1) / APART)));
    const sorted = all.slice().sort((a, b) => orderOf(a) - orderOf(b) || (a.id < b.id ? -1 : 1));
    const shown = sorted.slice(0, fits);
    shown.forEach((one, i) => {
      const figure = {
        id: one.id, key, doing: one.doing,
        tone: NOT_UP.has(one.doing) ? "fault" : one.doing === "waiting" ? "warn" : null,
        idle: one.doing === "resting" || one.doing === "up",
        x: base.x + (i - (shown.length - 1) / 2) * APART, z: base.z,
      };
      plan.figures.push(figure);
      const touched = new Set((one.touched || []).slice(0, 3).map((name) => roomFor(rooms, name)).filter((r) => r && r !== room));
      for (const other of touched) plan.links.push({ from: [figure.x, figure.z], to: [other.x + other.w / 2, other.z + other.d / 2] });
    });
    // Named together: who is at it, then who is free, then who is not up.
    const person = (one) => ({ id: one.id, name: names.get(one.id), doing: one.doing });
    const part = (say, list) => (list.length ? [{ say, people: list.map(person) }] : []);
    const idle = shown.filter((one) => one.doing === "resting"), off = shown.filter((one) => NOT_UP.has(one.doing));
    const note = {
      type: "who", key, x: base.x, z: base.z, w: room?.w ?? 2, count: all.length, more: all.length - shown.length, first: person(shown[0]),
      parts: [...part("", shown.filter((one) => !idle.includes(one) && !off.includes(one))), ...part("free", idle), ...part("not up", off)],
    };
    plan.notes.push({ ...note, text: peopleText(note) });
  }

  for (let i = 0; i < Math.min(CRATES, waiting.crates.length); i++) {
    plan.crates.push({ x: x0 + side / 2 + (i % 2 ? 0.24 : -0.24) * Math.min(1, side), z: z0 + 0.4 + Math.floor(i / 2) * 0.54 });
  }
  for (let i = 0; i < Math.min(CRATES, done); i++) {
    plan.parcels.push({ x: x1 - side / 2 + (i % 2 ? 0.22 : -0.22) * Math.min(1, side), z: z0 + 0.35 + Math.floor(i / 2) * 0.46 });
  }
  // The red bay sits at the front of goods out.
  for (let i = 0; i < Math.min(3, failed); i++) plan.failed.push({ x: x1 - side / 2, z: z1 - 0.35 - i * 0.45 });

  for (const room of rooms) plan.notes.push({ type: "room", x: room.x + 0.1, z: room.z + 0.1, w: room.w, d: room.d, text: areasKnown || !room.common ? room.name : "folders not read" });
  if (!areasKnown && !rooms.length) plan.notes.push({ type: "room", x: rect.x + 0.1, z: rect.z + 0.1, w: rect.w, d: rect.d, text: "folders not read" });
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
      van.state = run.status === "blocked" ? "waiting" : run.status === "running" || run.status === "verifying" ? "working" : "arriving";
    }
    vans.push(van);
  }
  return vans.sort((a, b) => Date.parse(a.run.started_at) - Date.parse(b.run.started_at) || (a.run.run_id < b.run.run_id ? -1 : 1));
}

/// Where the trip out ends.
export const endOf = (van) => (van.self ? van.length : Math.max(0, van.length - HALT));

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
  if (still || van.state === "waiting") return atDoor();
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
  const order = vans.slice().sort((a, b) => (a.state === "waiting" ? 0 : 1) - (b.state === "waiting" ? 0 : 1));
  for (const van of order) {
    const parks = still || van.state === "waiting" || (van.state === "arriving" && (now - Date.parse(van.run.started_at)) / 1000 >= endOf(van) / SPEED);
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
    : van.state === "waiting" ? "waiting for you" : van.state === "arriving" ? "on its way" : "working";
  return `${run.agent} · ${run.task_title} · from ${from} to ${run.scope} · ${what} · since ${sinceText}`;
}

// ---------------------------------------------------------------------- words

const count = (n, one, many) => `${n} ${n === 1 ? one : many}`;

/// The whole site, or one place, in a sentence or two.
export function sentence(instances, rows, known = true) {
  const working = instances.filter((one) => BUSY.has(one.doing)).length;
  // A question in a standing agent's own conversation is in no list of problems.
  const asks = instances.filter((one) => one.doing === "waiting" && one.instance != null && one.run?.status !== "blocked").length;
  const first = `${working ? `${count(working, "agent is", "agents are")} working` : "Nobody is working"}${
    asks ? `, ${count(asks, "waits for you in its own conversation", "wait for you in their own conversations")}` : ""}.`;
  if (!known) return `${first} What is stuck could not be read.`;
  const waits = rows.filter((r) => r.kind === "blocked").length;
  const down = rows.filter((r) => r.kind === "harness_unhealthy").length;
  const stuck = rows.filter((r) => r.kind === "failed_exhausted").length;
  // Everything else is named too, as the strip names it (#415).
  const rest = new Map();
  for (const r of rows) {
    if (!["blocked", "harness_unhealthy", "failed_exhausted"].includes(r.kind)) rest.set(r.kind, (rest.get(r.kind) || 0) + 1);
  }
  const parts = [
    waits ? count(waits, "task waits for you", "tasks wait for you") : "",
    stuck ? count(stuck, "task is stuck", "tasks are stuck") : "",
    down ? count(down, "agent does not start", "agents do not start") : "",
    ...[...rest].map(([kind, n]) => (SAID[kind] ? count(n, ...SAID[kind]) : `${n} × ${kindLabel(kind)}`)),
  ].filter(Boolean);
  return `${first} ${parts.length ? `${parts.join(", ")}.` : "Nothing is stuck."}`;
}
