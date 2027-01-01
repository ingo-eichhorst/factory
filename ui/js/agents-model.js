//! The roster's standing-instance arithmetic (#329), kept away from the DOM:
//! how many instances a standing agent keeps, how many are up, which buttons
//! apply, and the one request the − / + controls send. Since #330 also what
//! each instance's own Terminal, Connect and Stop / Start do, and what the page
//! says before it stops one somebody would lose something by. Since #351 which
//! rows offer Rename, the name it sends, and what the page says afterwards.

const LIVE = new Set(["ready", "starting"]);

/// Every instance the daemon has on record for a roster row. A daemon from
/// before instances sends none; the row itself is then the one instance.
export function instancesOf(agent) {
  if (Array.isArray(agent?.instances) && agent.instances.length) return agent.instances;
  if (!agent || !agent.id) return [];
  return [{
    id: agent.id, instance: 1, state: agent.state, attach: agent.attach, error: agent.error,
    session: agent.session, started_at: agent.started_at,
  }];
}

/// `{ wanted, up, several, label }` for a standing agent; `null` for a task
/// agent, which keeps no standing session at all.
export function instanceSummary(agent) {
  if (!agent || agent.lifetime === "task") return null;
  const instances = instancesOf(agent);
  const wanted = Number.isInteger(agent.wanted) && agent.wanted > 0 ? agent.wanted : 1;
  const up = instances.filter(i => LIVE.has(i.state)).length;
  // A stopped one stays stopped until somebody starts it (#330): say so on the
  // count, not only on its own line.
  const stopped = instances.filter(i => i.state === "stopped").length;
  return {
    wanted,
    up,
    stopped,
    // One standing session is the row it always was: no count, no list.
    several: wanted > 1 || instances.length > 1,
    label: `instances ${up}/${wanted} up` + (stopped ? ` · stopped ${stopped} of ${instances.length}` : ""),
  };
}

/// Whether an instance is up: what decides between its Stop and its Start.
export function isLive(instance) {
  return LIVE.has(instance?.state);
}

/// The buttons one instance's line offers (#330). Terminal and Connect need a
/// live session; Connect also needs a command a shell can run -- a shell pane
/// has no named agent, and the daemon then sends neither.
export function instanceActions(instance) {
  const live = isLive(instance);
  return {
    terminal: live,
    connect: live && Boolean(instance.connect || instance.attach),
    stop: live,
    start: !live,
  };
}

/// What Connect shows, in order: Factory's own command, then the runtime's
/// line as the fallback. Both come from the daemon; nothing is assembled here.
export function connectLines(instance) {
  const lines = [];
  if (instance?.connect) lines.push({ label: "connect", command: instance.connect });
  if (instance?.attach) lines.push({ label: "herdr", command: instance.attach });
  return lines;
}

/// `30s`, `12m`, `3h 5m`, `2d 4h`: how long ago `iso` was, as of `now` (ms).
export function ago(iso, now = Date.now()) {
  const secs = Math.max(0, Math.round((now - new Date(iso).getTime()) / 1000));
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m`;
  if (secs < 86400) return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
  return `${Math.floor(secs / 86400)}d ${Math.floor((secs % 86400) / 3600)}h`;
}

/// The words after an instance's state: how long it has been up and what its
/// runtime last said it was doing, or who stopped it and when.
export function instanceDetail(instance, now = Date.now()) {
  const parts = [];
  if (instance.state === "stopped" && instance.stopped_by) {
    parts.push(`stopped by ${instance.stopped_by}` + (instance.stopped_at ? ` ${ago(instance.stopped_at, now)} ago` : ""));
  }
  if (isLive(instance) && instance.started_at) parts.push(`up ${ago(instance.started_at, now)}`);
  if (isLive(instance) && instance.activity) parts.push(instance.activity);
  return parts.join(" · ");
}

/// The body of `POST /api/agents/start` for one instance's Start.
export function startInstancePayload(scope, name, instance) {
  const n = Number(instance);
  if (!Number.isInteger(n) || n < 1) throw new Error("Instances are counted from 1.");
  return { scope: String(scope ?? ""), name: String(name ?? ""), instance: n };
}

/// What the page asks before stopping, from `/api/agents/stop-check` answers:
/// `null` when nobody would lose anything, otherwise a title and one line per
/// instance naming who is attached or what it is in the middle of.
export function stopPrompt(checks) {
  const costly = (checks || []).filter(c => c && c.live && Array.isArray(c.reasons) && c.reasons.length);
  if (!costly.length) return null;
  const all = (checks || []).filter(c => c && c.live);
  return {
    title: all.length > 1 ? `Stop ${all.length} instances?` : `Stop ${costly[0].id}?`,
    lines: costly.map(c => `${c.id}: ${c.reasons.map(r => r.detail).join("; ")}`),
  };
}

/// One instance by its id, wherever the roster has it: the scope, the agent
/// row and the instance itself. A daemon from before instances is matched on
/// the row's own id.
export function findInstance(scopes, id) {
  for (const scope of scopes || []) {
    for (const agent of scope.agents || []) {
      const instance = instancesOf(agent).find(i => i.id === id);
      if (instance) return { scope: scope.name, agent, instance };
    }
  }
  return null;
}

/// The ids Stop takes down: every live instance, highest first.
export function liveIds(agent) {
  return instancesOf(agent)
    .filter(i => LIVE.has(i.state) && i.id)
    .sort((a, b) => b.instance - a.instance)
    .map(i => i.id);
}

/// Whether Start has anything to do: fewer instances up than wanted.
export function canStart(agent) {
  const summary = instanceSummary(agent);
  return Boolean(summary) && summary.up < summary.wanted;
}

/// The body of `POST /api/agents/scale` for one click of − (-1) or + (+1).
/// Relative, so two people pressing + at once get two more rather than one.
export function scalePayload(scope, name, by, wanted) {
  const target = String(scope ?? "").trim();
  const agent = String(name ?? "");
  if (!target || !agent) throw new Error("Choose a standing agent to scale.");
  const step = Number(by);
  if (!Number.isInteger(step) || step === 0) throw new Error("Scale by a whole number of instances.");
  if (Number.isInteger(wanted) && wanted + step < 1) {
    throw new Error("A standing agent keeps at least one instance; Stop takes it down.");
  }
  return { scope: target, name: agent, by: step };
}

/// What one instance runs on, in words: `codex · gpt-6-sol`. An older daemon
/// says nothing per instance, and then it is the declaration's.
export function runsOn(instance, agent) {
  const own = Boolean(instance?.harness);
  const harness = own ? instance.harness : String(agent?.adapter || "");
  const model = (own ? instance.model : agent?.model) || "";
  return { harness, model, chosen: Boolean(instance?.harness_chosen), text: `${harness} · ${model || "its default model"}` };
}

/// Every harness an agent is on: its instances', or what it declares.
export function harnessesOf(agent) {
  const names = instancesOf(agent).map((i) => i.harness).filter(Boolean);
  return [...new Set(names.length ? names : [agent?.adapter].filter(Boolean))];
}

/// The harnesses a standing instance can be put on. `shell` runs commands and
/// talks to no model, which the daemon refuses as well.
export function harnessChoices(adapters, current) {
  const names = (adapters || []).filter((name) => name !== "shell");
  return current && !names.includes(current) ? [current, ...names] : names;
}

/// Picking this in the list of models opens a field to type one. No model is
/// called that: a name that starts with a dash is refused.
export const OTHER_MODEL = "-other";

/// The model `<select>`: the harness's default, what it listed, and a name to
/// type. The one in use is offered even when the harness does not list it.
export function modelChoices(models, current) {
  const listed = models || [];
  const names = current && !listed.includes(current) ? [current, ...listed] : listed;
  return [
    { value: "", label: "Default of the harness" },
    ...names.map((name) => ({ value: name, label: name })),
    { value: OTHER_MODEL, label: "Other…" },
  ];
}

/// The body of `POST /api/agents/harness`. `force` says the person has read
/// what it would interrupt.
export function harnessPayload(id, { harness, model, typed }, force = false) {
  const name = String(harness ?? "").trim();
  if (!id || !name) throw new Error("Choose a harness.");
  const chosen = (model === OTHER_MODEL ? String(typed ?? "") : String(model ?? "")).trim();
  if (model === OTHER_MODEL && !chosen) throw new Error("Type the model's name.");
  if (chosen.startsWith("-")) throw new Error("A model's name does not start with a dash.");
  return { id, harness: name, ...(chosen ? { model: chosen } : {}), ...(force ? { force: true } : {}) };
}

/// What the page says before it switches an instance: that its session is lost,
/// and what it is in the middle of (from `/api/agents/stop-check`). One that is
/// not up loses nothing. `busy` is what `force` has to stand for.
export function harnessWarning(instance, check) {
  if (!isLive(instance)) return { lines: ["It is not up: it starts on these the next time it is started."], busy: false };
  const reasons = check?.live && Array.isArray(check.reasons) ? check.reasons.map((r) => r.detail) : [];
  return {
    title: "Its session data is lost.",
    lines: ["It starts a new session and knows nothing of the conversation so far.",
      ...(reasons.length ? [`Right now: ${reasons.join("; ")}.`] : [])],
    busy: reasons.length > 0,
  };
}

/// Whether a roster row offers Rename (#351): exactly when it offers Delete --
/// a declaration in this scope's own config, with that scope selected. An
/// inherited or foreman agent is renamed where it is declared, or not at all.
export function canRename(agent, selectedScope, scopeName) {
  return Boolean(agent && agent.deletable) && selectedScope === scopeName;
}

/// The body of `POST /api/agents/rename`, checked as the daemon checks a new
/// name -- trimmed, not empty, no `/`, `#` or control character -- so the
/// dialog can say so before asking. `null` when the name is unchanged: there
/// is nothing to send.
export function renamePayload(scope, from, to) {
  const target = String(scope ?? "").trim();
  if (!target) throw new Error("Select one scope before renaming an agent.");
  const current = String(from ?? "");
  if (!current) throw new Error("Choose an agent declaration to rename.");
  const name = String(to ?? "").trim();
  if (!name) throw new Error("An agent needs a name.");
  if (/[/#\u0000-\u001f\u007f-\u009f]/.test(name)) {
    throw new Error("An agent name cannot contain /, # or control characters.");
  }
  if (name === current) return null;
  return { scope: target, from: current, to: name };
}

/// What the roster says after a rename, from its answer: a title and one line
/// per thing a person may want to act on -- above all the workflows that still
/// name the old agent, which nothing rewrites. `null` when nothing changed.
export function renameNotice(rename) {
  if (!rename || !rename.changed) return null;
  const lines = [];
  const tasks = (rename.tasks || []).length;
  if (tasks) lines.push(`${tasks} waiting task${tasks === 1 ? "" : "s"} moved to ${rename.to}.`);
  const started = (rename.sessions && rename.sessions.started) || [];
  if (started.length) lines.push(`Starting again as ${started.join(", ")}.`);
  const named = [...(rename.files || []), ...(rename.workflows || [])];
  for (const what of named) lines.push(`Still names ${rename.from}, not rewritten: ${what}`);
  for (const note of rename.notes || []) lines.push(note);
  return { title: `${rename.from} is now ${rename.to}`, lines, stale: named.length > 0 };
}

// -- one compact row per agent (#403) -----------------------------------------

const TONES = { ready: "ok", starting: "warn", gone: "bad", failed: "bad", error: "bad" };
const WORK_TONES = { running: "run", dispatching: "run", verifying: "run", blocked: "wait", pending: "none", failed: "bad", done: "ok" };

/// The dot and word a row leads with: what its newest work is doing, else its
/// session's state, else -- for a task agent, which keeps none -- `idle`.
export function rowState(agent) {
  const jobs = agent?.active || [];
  if (jobs.length) {
    const job = jobs.find((j) => j.status === "blocked") || jobs[0];
    return { word: job.status, tone: WORK_TONES[job.status] || "none" };
  }
  if (!agent || agent.lifetime === "task") return { word: "idle", tone: "none" };
  const word = agent.state || "unknown";
  return { word, tone: TONES[word] || "none" };
}

/// The one button a row shows: a standing session that is up is opened, one
/// that is down is started, and everything else is given work. With several
/// instances each has its own line and buttons, so the row only offers work.
export function primaryAction(agent) {
  if (!agent || agent.lifetime === "task") return "task";
  if (instanceSummary(agent)?.several) return "task";
  const [only] = instancesOf(agent);
  if (only) return isLive(only) ? "term" : "start";
  return LIVE.has(agent.state) ? "term" : "start";
}

// -- the roster's tabs (#415) ------------------------------------------------

export const ROSTER_TABS = [
  { id: "up", label: "Up" },
  { id: "demand", label: "On demand" },
  { id: "all", label: "All" },
];

export function rosterTab(name) {
  return ROSTER_TABS.some((t) => t.id === name) ? name : ROSTER_TABS[0].id;
}

/// What needs a look comes first: waiting or failed, then at work, then up.
function rosterRank(agent) {
  const { tone } = rowState(agent);
  if (tone === "bad" || tone === "wait") return 0;
  if (agent.active?.length) return 1;
  return instancesOf(agent).some(isLive) || isLive(agent) ? 2 : 3;
}

/// A bare default adapter nobody declared, with nothing going on (#415).
export function isSpare(a) {
  return a.declared === false && !a.active?.length && !instancesOf(a).some(isLive) && !isLive(a);
}

/// Every agent of `scopes` in one tab, each with its scope's name, narrowed by
/// `text` over name, scope, harness and role. Up is what is working or has a
/// session; on demand is what starts with a task.
export function rosterRows(scopes, tab, text = "") {
  const q = text.trim().toLowerCase();
  return (scopes || []).flatMap((s) => (s.agents || []).map((a) => ({ ...a, scope: s.name })))
    .filter((a) => tab === "all" || (tab === "demand" ? a.lifetime === "task" : rosterRank(a) < 3 && (a.lifetime !== "task" || a.active?.length)))
    .filter((a) => !q || [a.name, a.scope, a.adapter, a.role, ...harnessesOf(a)].some((v) => String(v || "").toLowerCase().includes(q)))
    .map((a, i) => ({ a, i, rank: rosterRank(a) }))
    .sort((x, y) => x.rank - y.rank || x.i - y.i)
    .map(({ a }) => a);
}
