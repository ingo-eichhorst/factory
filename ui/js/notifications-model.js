//! The pure half of the Notifications page (#463): a message's state and story
//! in words, and the `notifications:` block as a form holds it. No DOM and no
//! clock of its own, so `ui/tests` can read every answer.
//!
//! A settled message has no words left. What it was is said from its kind and
//! its key here, never as an empty line and never as the key itself.
//!
//! The form edits a copy of the block, the **draft**. What was typed stays in it
//! as it was typed, also where it makes no sense yet; `blockOf` turns it into
//! what is sent, and the daemon is the one who says what is wrong with it. What
//! the block does not say stays unsaid: a default is shown, never written.

import { formatDay, formatTime } from "./ui-model.js";

export const CLASSES = [
  { id: "urgent", label: "Urgent", what: "Damage or a legal deadline is near." },
  { id: "question", label: "Question", what: "Work waits for you." },
  { id: "update", label: "Update", what: "Good to know, nothing to do." },
  { id: "report", label: "Report", what: "For the record." },
];

export const classLabel = (id) => CLASSES.find((c) => c.id === id)?.label || words(id);

const words = (id) => String(id ?? "").replace(/_/g, " ");

/// What a kind is called in a list and in a rule. An unknown one falls back to
/// its id with the underscores spaced.
const KINDS = {
  blocked: "Question from a run",
  approval: "Approval",
  failed_exhausted: "Failed, no retry left",
  suspected_stuck: "May be stuck",
  aging: "Running long",
  schedule_late: "Schedule late",
  schedule_missed: "Times missed",
  liveness_lost: "Session gone",
  harness_unhealthy: "Harness does not start",
  sandbox_not_ready: "Sandbox not ready",
  sandbox_image_stale: "Sandbox image stale",
  credential_expiring: "Credential expiring",
  triggered_signpost: "Signpost triggered",
  deadline: "Legal deadline",
  date: "Important date",
  server: "Server down",
  skill_proposal: "Skill change proposed",
  backup: "Backup",
  intake: "Intake",
  notify: "Text from an agent",
  bridge: "Message bridge",
  budget: "Budget",
};

export function kindLabel(kind) {
  return KINDS[kind] || words(kind).replace(/^./, (c) => c.toUpperCase());
}

const SOURCES = {
  operations: "Inbox",
  clock: "Reporting deadlines",
  dates: "Important dates",
  environments: "Server status",
  skills: "Skill changes",
  backup: "Backup",
  intake: "Intake",
  notify: "factory notify owner",
  bridge: "Message bridges",
  budget: "Budgets",
};

export const sourceLabel = (source) => SOURCES[source] || words(source);

// ------------------------------------------------------------ what it was

/// What follows the kind in a key, `liveness_lost:demo/radar`. A scope's or an
/// agent's name may hold anything but is never cut out of the middle.
const rest = (key) => String(key ?? "").slice(String(key ?? "").indexOf(":") + 1);

const REPORTS = { early_warning: "early warning", notification: "notification", final_report: "final report" };

/// What a message without its words was about. `item` still has its kind, its
/// key, its scope and who it came from.
function was({ kind, key, agent }) {
  const who = agent ? ` of ${agent}` : "";
  const named = rest(key);
  switch (kind) {
    case "blocked": return String(key).startsWith("rework:") ? "Rework that waited to be accepted" : `A question${agent ? ` from ${agent}` : ""}`;
    case "approval": return "A run that waited for approval";
    case "failed_exhausted": return `A run${who} that failed with no retry left`;
    case "suspected_stuck": return `A run${who} that seemed stuck`;
    case "aging": return `A run${who} that took longer than usual`;
    case "schedule_late": return "A scheduled run that was late";
    case "schedule_missed": return "A schedule that missed its times";
    case "liveness_lost": return `The session of ${agent || named} was gone`;
    case "harness_unhealthy": return `The harness ${agent || named} did not start`;
    case "sandbox_not_ready": return `The sandbox of ${agent || named} was not ready`;
    case "sandbox_image_stale": return `The sandbox image of ${agent || named} was out of date`;
    case "credential_expiring": return `The credential ${named} was about to expire`;
    case "deadline": {
      const parts = String(key).split(":");
      const report = REPORTS[parts.at(-2)];
      return `A CRA report${report ? ` (${report})` : ""} that was ${parts.at(-1) === "overdue" ? "overdue" : "nearly due"}`;
    }
    case "date": return String(key).endsWith(":expired") ? "Something that had expired" : "Something that was about to expire";
    case "server": return `${named} did not answer`;
    case "skill_proposal": return "A proposed change to a skill";
    case "backup": return named === "verify" ? "A backup that could not be read back" : "A backup that failed or was missing";
    case "intake": {
      const what = { received: "that nobody had looked at", decision: "that waited for a decision", security: "that might have been a security report" }[String(key).split(":").at(-1)];
      return `An item in the intake${what ? ` ${what}` : ""}`;
    }
    case "notify": return "A text from an agent";
    case "bridge": return `The message bridge of ${named} was silent or could not do its work`;
    // `budget:<scope id>:<month>:<percent>` (#471).
    case "budget": return `A budget that had used ${String(key).split(":").at(-1)}% of its limit`;
    default: return kindLabel(kind);
  }
}

/// One line that says what a message is about, whether or not it still has its
/// words.
export function titleOf(message) {
  const item = message.item || {};
  return (item.title || "").trim() || firstLine(item.text) || was(item);
}

function firstLine(text) {
  const line = String(text || "").split("\n").map((l) => l.trim()).find(Boolean) || "";
  return line.length > 120 ? `${line.slice(0, 119)}…` : line;
}

export const hasWords = (message) => !!(message.item?.title || message.item?.text);

// --------------------------------------------------------------- its state

export const isOpen = (message) => !message.settled_at;

/// When it was first reported. `created_at` moves on when the manager's turn
/// ends, since the first send is timed from there. The daemon sorts the list
/// by the same (`REPORTED` in `owner_messages/store.rs`).
export function reportedAt(message) {
  const since = message.manager?.since;
  return since && since < message.created_at ? since : message.created_at;
}

/// "once", "twice", "3 times".
const times = (n) => (n === 1 ? "once" : n === 2 ? "twice" : `${n} times`);

/// Seconds of `30s`, `5m`, `2h`, `28d`; `null` for anything else.
export function spanSeconds(text) {
  const m = /^\s*(\d+)([smhd])\s*$/.exec(String(text ?? ""));
  const n = m ? Number(m[1]) * { s: 1, m: 60, h: 3600, d: 86400 }[m[2]] : 0;
  return n > 0 && Number.isSafeInteger(n) ? n : null;
}

/// "30 minutes" of `30m`; what cannot be read stays as it was written.
export function spanText(text) {
  const m = /^\s*(\d+)([smhd])\s*$/.exec(String(text ?? ""));
  if (!m) return String(text ?? "");
  const unit = { s: "second", m: "minute", h: "hour", d: "day" }[m[2]];
  return `${Number(m[1])} ${unit}${Number(m[1]) === 1 ? "" : "s"}`;
}

const later = (iso, secs) => new Date(new Date(iso).getTime() + secs * 1000).toISOString();

const BECAUSE = {
  time_up: "the manager did not decide in time",
  ended: "the manager's task ended without a word about it",
  no_manager: "there was no manager for it",
};

const WHY = {
  money: "it costs money",
  people: "it reaches people outside",
  legal: "it is a legal matter",
  secret: "it needs a secret the manager does not have",
  irreversible: "it cannot be undone",
  sensitive: "it touches what only you may see",
  preference: "it is a matter of taste",
};

/// Who settled it, or why it is settled, as `settled_by` says it.
function settledBy(by) {
  switch (by) {
    case "source": return { label: "Over", text: "What it was about is over." };
    case "manager": return { label: "Settled by the manager", text: "The manager dealt with it." };
    case "delivered": return { label: "Arrived", text: "It arrived, and there was nothing to do about it." };
    case "sent": return { label: "Sent", text: "It was sent, and there was nothing to do about it." };
    case "sent, not confirmed": return { label: "Sent, not confirmed", text: "It was sent, but nothing confirmed that it arrived." };
    case "expired": return { label: "Expired", text: "It was not sent in time, and is no longer current." };
    case "switched off": return { label: "Not sent", text: "The notifications were switched off." };
    default: return by ? { label: "Answered", text: `Answered by ${by}.` } : { label: "Settled", text: "" };
  }
}

/// It reached a channel: whatever came after that, the owner has had it.
const wasSent = (message) => !!message.first_sent_at || message.sends > 0;

/// What a message that reached a channel has behind it: read, or sent.
function arrived({ channel, read_at: read, last_sent_at: sent }, now) {
  const when = read || sent;
  const text = [channel && `On ${channel}`, when && `at ${formatTime(when, now)}`].filter(Boolean).join(" ");
  return { label: read ? "Read" : "Sent", text: text ? `${text}.` : "" };
}

/// A message that is over: what became of it, and not only what ended it.
function settledState(message, now) {
  const { settled_by: by, state, manager, read_at: read } = message;
  const ended = { "switched off": "The notifications were switched off since.", expired: "It is no longer current." }[by];
  const byManager = manager?.outcome?.decision === "answered";
  if (byManager || state === "answered" || message.answered_at) {
    // Who answered, unless the daemon's word for what came later stands there.
    const who = settledBy(by).label === "Answered" ? `By ${by}.` : "";
    return { label: "Answered", text: byManager ? "By the manager." : ended || who };
  }
  if (ended && manager?.outcome?.decision === "settled") return settledBy("manager");
  if (ended && wasSent(message)) {
    const { label, text } = arrived(message, now);
    return { label, text: `${text} ${ended}`.trim() };
  }
  return by === "delivered" && read ? arrived(message, now) : settledBy(by);
}

/// Where a message stands: `{ label, tone, text }`, all plain text. `label` is
/// the state in two or three words, `text` goes on from it: since when, until
/// when, and what comes next. `block` is the block in effect, for how long the
/// manager has.
export function stateOf(message, block, now = new Date()) {
  const at = (iso) => formatTime(iso, now);
  const { state, channel, manager, sends = 0, attempts = 0, error, due_at: due, on_its_way: way } = message;
  const outcome = manager?.outcome;
  const on = (name) => (name ? ` on ${name}` : "");
  const On = (name) => (name ? `On ${name} ` : "");
  const had = wasSent(message);

  if (!isOpen(message)) return { ...settledState(message, now), tone: "none" };
  // Nothing more is sent for what the manager dealt with, though its source
  // still reports it: it is not with the manager any more (#463).
  if (outcome?.decision === "settled") {
    return { label: "Settled by the manager", tone: "ok", text: `${outcome.reason ? `${sentence(outcome.reason)} ` : ""}It stays here until what it is about is over.` };
  }
  if (state === "answered" || outcome?.decision === "answered") {
    const by = outcome?.decision === "answered" ? "the manager" : message.settled_by;
    return { label: "Answered", tone: "ok", text: `${by ? `By ${by}. ` : ""}It stays here until what it is about has moved on.` };
  }
  if (state === "with_manager") {
    const end = managerUntil(message, block);
    const until = end && at(end);
    return manager?.task_id
      ? { label: "With the manager", tone: "run", text: until ? `Until ${until}. What it does not settle comes to you then.` : "What it does not settle comes to you." }
      : { label: "For the manager", tone: "run", text: `Collected, and handed over with the next ones.${until ? ` It comes to you at ${until} at the latest.` : ""}` };
  }

  // A bridge has it: in its queue, gone, or given back.
  const again = sends > 0 && due ? ` Said again at ${at(due)} if it is still open.` : "";
  if (way?.leg === "queued") {
    return { label: "With the bridge", tone: "run", text: `Of ${way.channel}, since ${at(way.at)}.${due ? ` At ${at(due)} the fallback takes over.` : ""}` };
  }
  if (way?.leg === "bounced") {
    return { label: had ? "Reminder not sent yet" : "Not sent yet", tone: "warn", text: `It did not go${on(way.channel)}${error ? `: ${error}` : ""}.${due ? " The fallback is next." : ""}` };
  }
  if (attempts > 0 && state !== "failed") {
    return { label: "Trying again", tone: "warn", text: `${had ? "The reminder was tried" : "Tried"} ${times(attempts)}${due ? `, next try ${at(due)}` : ""}${error ? `: ${error}` : ""}` };
  }
  // One that came back after it was over is "sent" to the daemon, read or not.
  const seen = state === "sent" && !error && message.read_at && !(new Date(message.read_at) < new Date(message.last_sent_at));
  switch (seen ? "read" : state) {
    case "waiting":
      if (!due && goesWithReport(message.class, block)) {
        return { label: "Waiting", tone: "none", text: block && !block.daily_report ? "Kept and listed here: there is no daily report it could go with." : "Waits for the daily report." };
      }
      if (!due) return { label: "Waiting", tone: "none", text: "Waits for its time." };
      return { label: "Waiting", tone: "none", text: new Date(due) <= now ? "Goes now." : `Goes at ${at(due)}.` };
    case "sent":
      // It went, and the channel broke off before it said that it took it.
      if (error) return { label: "Sent, not confirmed", tone: "warn", text: `${On(channel)}at ${at(message.last_sent_at)}: ${sentence(error)}${again}` };
      return { label: "Sent", tone: "ok", text: `${On(channel)}at ${at(message.last_sent_at)}.${again}` };
    case "delivered": return { label: "Delivered", tone: "ok", text: `${On(channel)}at ${at(message.last_sent_at)}.${again}` };
    case "read": return { label: "Read", tone: "ok", text: `${On(channel)}${message.read_at ? `at ${at(message.read_at)}` : ""}${isUnanswered(message) ? ", not answered yet" : ""}.` };
    case "failed": {
      const why = `${error ? `: ${error}` : ""}.${due ? ` Tried again at ${at(due)}.` : ""}`;
      if (!had) return { label: "Not sent", tone: "bad", text: `Every try failed${why}` };
      const { label, text } = arrived(message, now);
      return { label, tone: "warn", text: `${text} The reminder did not go${why}`.trim() };
    }
    default: return { label: words(state), tone: "none", text: "" };
  }
}

/// Whether messages of `cls` go with the daily report, as `block` says.
export const goesWithReport = (cls, block) => (sendKind(block?.routes?.[cls]?.send) || (cls === "report" ? "daily_report" : "")) === "daily_report";

/// Until when the manager has a message before it is the owner's anyway.
function managerUntil({ manager }, block) {
  const wait = spanSeconds(block?.manager_first?.max_wait);
  return wait && manager?.since ? later(manager.since, wait) : null;
}

/// `text` as a sentence of its own.
function sentence(text) {
  const t = String(text).trim();
  return /[.!?…]$/.test(t) ? t : `${t}.`;
}

/// The owner can still say something about it, and has not. Also while the
/// manager has it: nobody has to wait for that.
export function isUnanswered(message) {
  const decided = ["settled", "answered"].includes(message.manager?.outcome?.decision);
  return isOpen(message) && !decided && message.state !== "answered"
    && ["answer", "approve", "accept_rework"].some((a) => (message.item?.actions || []).includes(a));
}

// --------------------------------------------------------------- its story

const SEND_STATES = {
  queued: { text: "handed to the bridge, which has not sent it yet", tone: "run" },
  sent: { text: "sent", tone: "ok" },
  unconfirmed: { text: "sent, nothing confirmed that it arrived", tone: "warn" },
  delivered: { text: "sent, arrived", tone: "ok" },
  read: { text: "sent, arrived, read", tone: "ok" },
  failed: { text: "did not go", tone: "bad" },
};

/// Everything that happened to a message and what comes next, oldest first:
/// `{ at, text, tone?, detail?, task? }`. Whoever draws it decides how a time
/// looks. A `next` entry is the one that has not happened.
export function story(message, sends = [], block = null, now = new Date()) {
  const out = [];
  const add = (at, text, more = {}) => { if (at) out.push({ at, text, ...more }); };
  const { manager, item = {} } = message;
  add(reportedAt(message), `Reported by: ${sourceLabel(item.source)}`);
  if (manager) {
    const outcome = manager.outcome;
    if (manager.asked_at) add(manager.asked_at, "The manager got it", { task: manager.task_id });
    else if (!outcome) add(manager.since, "Collected for the manager");
    if (outcome?.decision === "settled") add(outcome.at, "The manager settled it", { tone: "ok", detail: outcome.reason });
    if (outcome?.decision === "answered") add(outcome.at, "The manager answered it", { tone: "ok" });
    if (outcome?.decision === "escalated") add(outcome.at, `The manager left it to you${WHY[outcome.why] ? `: ${WHY[outcome.why]}` : ""}`, { detail: outcome.reason });
    if (outcome?.decision === "undecided") add(outcome.at, `It came to you: ${BECAUSE[outcome.because] || words(outcome.because)}`);
  }
  // What went with the daily report is no send of the outbox's own.
  if (!sends.length && message.first_sent_at) {
    add(message.first_sent_at, `On ${message.channel || "a channel"}: sent${["urgent", "question"].includes(message.class) ? "" : " with the daily report"}`, { tone: "ok" });
  }
  // What stood in for another happened in the same moment, and after it.
  for (const send of [...sends].sort((a, b) => !!a.instead_of - !!b.instead_of)) {
    const what = send.reminder ? `Reminder ${send.reminder} on ${send.channel}` : `On ${send.channel}`;
    const { text, tone } = SEND_STATES[send.state] || { text: words(send.state), tone: "none" };
    const others = (send.message_ids || []).length - 1;
    const notes = [
      send.instead_of && `in place of ${send.instead_of}, which did not take it`,
      others > 0 && `in one list with ${others} more`,
    ].filter(Boolean);
    add(send.at, `${what}: ${text}`, { tone, detail: notes.length ? sentence(notes.join(", ").replace(/^./, (c) => c.toUpperCase())) : undefined });
    // `late_at` is written down beforehand: until when the bridge has it.
    const left = send.left_at || (send.state === "queued" ? now : null);
    if (send.late_at && left && new Date(left) > new Date(send.late_at)) add(send.late_at, `The bridge of ${send.channel} had kept it too long`, { tone: "warn" });
  }
  for (const at of message.given_up || []) add(at, "Given up: every try had failed", { tone: "bad", detail: message.error });
  add(message.read_at, "Read");
  // The manager's answer is in its turn already.
  if (manager?.outcome?.decision !== "answered") add(message.answered_at, `Answered by ${answerer(message.settled_by)}`, { tone: "ok" });
  if (message.settled_at && message.settled_at !== message.answered_at) add(message.settled_at, endOf(message));
  out.sort((a, b) => new Date(a.at) - new Date(b.at));
  if (isOpen(message)) out.push({ next: true, at: message.due_at || null, text: nextOf(message, block, now) });
  return out;
}

/// What ended it, as the last line of its story.
function endOf(message) {
  const by = message.settled_by;
  const { text } = settledBy(by);
  if (by === "switched off") return text.replace(/\.$/, "");
  if (message.answered_at) return "What it was about is over";
  if (by === "expired" && wasSent(message)) return "It was no longer current";
  return text.replace(/\.$/, "") || "Settled";
}

/// What comes next for an open message.
function nextOf(message, block, now) {
  const decided = ["settled", "answered"].includes(message.manager?.outcome?.decision);
  const way = message.on_its_way?.leg;
  const over = decided || message.state === "answered";
  if (!over && message.state === "with_manager") {
    const until = managerUntil(message, block);
    return `It comes to you${until ? ` at ${formatTime(until, now)}` : ""} unless the manager settles it.`;
  }
  if (!over && way === "queued") {
    return message.due_at ? `At ${formatTime(message.due_at, now)} the fallback takes over, unless the bridge has sent it.` : "The bridge sends it when it next asks.";
  }
  const moving = message.state === "waiting" || message.attempts > 0 || way === "bounced";
  if (moving && !over) return stateOf(message, block, now).text;
  if (message.due_at && !decided) return `Said again at ${formatTime(message.due_at, now)} if it is still open.`;
  return "Nothing more is sent. It stays here until what it is about is over.";
}

const answerer = (by) => (!by || ["source", "manager", "delivered", "sent", "expired", "switched off"].includes(by) ? "you" : by);

// --------------------------------------------------------- the daily report

/// The report before the next one, while the owner does not have it:
/// `{ tone, text }`, or `null`.
export function lastReport(last, now = new Date()) {
  if (!last) return null;
  const of = `the report of ${formatDay(`${last.day}T12:00:00`, now)}`;
  const Of = of.replace(/^t/, "T");
  const why = last.error ? `: ${sentence(last.error)}` : ".";
  switch (last.state) {
    case "waiting": return { tone: "warn", text: `${Of} did not go yet, and is tried again${why}` };
    case "failed": return { tone: "bad", text: `${Of} did not go${why} The next one covers its time too.` };
    case "unconfirmed": return { tone: "warn", text: `Nobody knows whether ${of} arrived${why}` };
    case "queued": return { tone: "run", text: `${Of} still waits for the message bridge${last.channel ? ` of ${last.channel}` : ""}.` };
    default: return null;
  }
}

/// A mail's page for a frame that may do nothing: its links open a window,
/// which the frame is not allowed, instead of leading the frame itself away.
export const framed = (html) => {
  const base = `<base target="_blank">`;
  return /<head>/i.test(html) ? html.replace(/<head>/i, (head) => head + base) : base + html;
};

// ------------------------------------------------------- the metrics shown

/// The few numbers that say whether it works, in the order they are read.
export const METRICS = [
  { id: "owner_messages_per_day.question", label: "questions that reached you" },
  { id: "owner_manager_share", label: "settled by the manager" },
  { id: "owner_answer_time_p50", label: "until you answer" },
  { id: "owner_delivery_gaps", label: "gaps in the delivery", one: "gap in the delivery" },
];

/// id -> `{ value, unit, title, reason }` of what `/api/metrics?ids=` answers.
export function figuresOf(answer) {
  const known = new Map((answer?.registry || []).map((d) => [d.id, d]));
  return new Map((answer?.values || []).map((v) => [v.id, { value: v.value, reason: v.reason, title: known.get(v.id)?.title || v.id, unit: known.get(v.id)?.unit || null }]));
}

// ============================================================ the settings

/// The block a first setup starts from: everything default, on one channel.
export function starter(channel) {
  return { language: "en", routes: { question: { channel } } };
}

export const clone = (value) => (value === undefined ? undefined : JSON.parse(JSON.stringify(value)));

export function get(draft, path) {
  return path.reduce((at, key) => (at === null || at === undefined ? undefined : at[key]), draft);
}

const isEmpty = (v) => v === undefined || v === null || v === "";

/// `value` at `path` of the draft; an empty one takes the setting out, and with
/// it what would be left empty around it. Mutates and returns the draft.
export function put(draft, path, value) {
  const [key, ...more] = path;
  if (!more.length) {
    if (isEmpty(value)) delete draft[key];
    else draft[key] = value;
    return draft;
  }
  const inner = draft[key];
  if (isEmpty(inner) || typeof inner !== "object") {
    if (isEmpty(value)) return draft;
    draft[key] = {};
  }
  put(draft[key], more, value);
  if (!Array.isArray(draft[key]) && !Object.keys(draft[key]).length) delete draft[key];
  return draft;
}

/// A class without a route of its own goes where questions go, fallback and
/// all. Its first setting of its own writes that down, so that nothing else
/// about it changes.
function ownRoute(draft, cls) {
  const routes = (draft.routes ??= {});
  if (!routes[cls]) {
    const { channel, fallback, fallback_after } = routes.question || {};
    routes[cls] = clone({ channel, fallback, fallback_after });
  }
  return routes[cls];
}

/// A setting of one class's route, whole: `repeat` and `send` are replaced, not
/// mixed. Taking out the channel takes the route out.
export function putRoute(draft, cls, key, value) {
  if (key === "channel" && isEmpty(value) && cls !== "question") {
    delete draft.routes?.[cls];
  } else if (!isEmpty(value)) {
    ownRoute(draft, cls)[key] = value;
  } else if (draft.routes?.[cls]) {
    delete draft.routes[cls][key];
  }
  return draft;
}

/// The channel that steps in; "" for none, which a class that borrowed one
/// from questions has to say with a route of its own.
export function putFallback(draft, cls, value) {
  const route = ownRoute(draft, cls);
  if (isEmpty(value)) { delete route.fallback; delete route.fallback_after; }
  else route.fallback = value;
  return draft;
}

/// `send:` by its form, or what is typed for that form.
export function putSend(draft, cls, part, value) {
  const fresh = { at: { at: "12:00, 18:00" }, every: { every: "4h" } };
  return putRoute(draft, cls, "send", part === "form" ? fresh[value] || value : { [part]: value });
}

/// Which form of `repeat:` a value has: "" for the default.
export const repeatKind = (repeat) => (!repeat ? "" : Number(repeat.max) === 0 && repeat.max !== "" ? "never" : "on");

export function putRepeat(draft, cls, part, value) {
  const now = draft.routes?.[cls]?.repeat;
  if (part !== "form") return putRoute(draft, cls, "repeat", { ...now, [part]: value });
  const every = now?.every || (cls === "urgent" ? "1h" : "24h");
  return putRoute(draft, cls, "repeat", value === "on" ? { every, max: 3 } : value === "never" ? { every, max: 0 } : "");
}

/// The channel a class goes out on as the draft stands.
export const channelOf = (draft, cls) => draft?.routes?.[cls]?.channel || draft?.routes?.question?.channel || "";

/// The fallback as the draft stands: a class without a route of its own borrows
/// that too.
export const fallbackOf = (draft, cls) => (draft?.routes?.[cls] || draft?.routes?.question)?.fallback || "";

/// Which form of `send:` a value has: "" for the default.
export function sendKind(send) {
  if (isEmpty(send)) return "";
  if (typeof send === "string") return send;
  return send.at !== undefined ? "at" : "every";
}

export const listText = (v) => (Array.isArray(v) ? v.join(", ") : String(v ?? ""));

/// "at once", "at 12:00 and 18:00", "every 4 hours", "with the daily report".
export function sendText(send) {
  switch (sendKind(send)) {
    case "now": return "at once";
    case "daily_report": return "with the daily report";
    case "at": {
      const at = Array.isArray(send.at) ? send.at : listText(send.at).split(/[\s,;]+/).filter(Boolean);
      return `at ${at.length > 1 ? `${at.slice(0, -1).join(", ")} and ${at.at(-1)}` : at[0] || "no time"}`;
    }
    case "every": return `every ${spanText(send.every)}`;
    default: return "";
  }
}

/// "never", "every hour, 3 times".
export function repeatText(repeat) {
  if (!repeat || Number(repeat.max) === 0) return "never";
  const every = spanText(repeat.every).replace(/^1 /, "");
  return `every ${every}, ${Number(repeat.max) === 1 ? "once" : `${repeat.max} times`}`;
}

export const quietText = (quiet) => (quiet === "ignore" ? "goes out all the same" : "waits until they are over");

const number = (v) => (typeof v === "string" && /^\s*\d+\s*$/.test(v) ? Number(v) : v);
const trimmed = (v) => (typeof v === "string" ? v.trim() : v);

/// The block the draft stands for: what was typed, as the daemon reads it. What
/// it cannot make anything of goes through as it was typed, and the daemon says
/// what is wrong with it.
export function blockOf(draft) {
  if (!draft) return null;
  const block = clone(draft);
  for (const key of ["timezone", "link_base"]) if (key in block) put(block, [key], trimmed(block[key]));
  if ("burst" in block) block.burst = number(block.burst);
  for (const route of Object.values(block.routes || {})) {
    if (!route) continue;
    if (route.fallback_after !== undefined) route.fallback_after = trimmed(route.fallback_after);
    if (route.send && typeof route.send === "object") {
      if (typeof route.send.at === "string") route.send.at = route.send.at.split(/[\s,;]+/).filter(Boolean);
      if (typeof route.send.every === "string") route.send.every = trimmed(route.send.every);
    }
    if (route.repeat) route.repeat = { ...route.repeat, max: number(route.repeat.max) };
  }
  // A rule's "any" is what it does not say.
  for (const rule of block.rules || []) {
    rule.match = Object.fromEntries(Object.entries(rule.match || {}).filter(([, v]) => !isEmpty(v)));
  }
  if (block.rules && !block.rules.length) delete block.rules;
  return block;
}

const canonical = (v) => (Array.isArray(v) ? v.map(canonical)
  : v && typeof v === "object" ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, canonical(v[k])])) : v);
const same = (a, b) => JSON.stringify(canonical(a ?? null)) === JSON.stringify(canonical(b ?? null));

/// Whether saving the draft would change anything.
export const isDirty = (draft, base) => !same(blockOf(draft), base);

/// What the page holds of the block: `view` is the daemon's last answer,
/// `base` the block and its version the draft began from, `theirs` a newer
/// answer that came while there were changes here.
///
/// An answer that arrives under a changed form never touches what is in it.
export function receive(form, view) {
  const base = { version: view.version, block: view.notifications || null };
  if (form && isDirty(form.draft, form.base.block) && form.base.version !== view.version) {
    return { ...form, view, theirs: base };
  }
  if (form && form.base.version === view.version) return { ...form, view, theirs: null };
  return { view, base, draft: clone(base.block), theirs: null };
}

/// Go on with the changes made here, over what somebody else wrote.
export const keepMine = (form) => ({ ...form, base: form.theirs || form.base, theirs: null });

/// Drop them and take what is in effect.
export const takeTheirs = (form) => {
  const base = form.theirs || form.base;
  return { ...form, base, draft: clone(base.block), theirs: null };
};

const PARTS = {
  language: "the language",
  timezone: "the timezone",
  quiet_hours: "the quiet hours",
  link_base: "the link address",
  sensitive: "the sensitive scopes",
  burst: "when several go as one list",
  manager_first: "the manager's turn",
  rules: "the rules",
  daily_report: "the daily report",
};

/// What differs between two blocks, in words: for somebody who has to choose
/// between their own changes and another's.
export function differences(a, b) {
  const out = CLASSES.filter((c) => !same(a?.routes?.[c.id], b?.routes?.[c.id])).map((c) => `how ${c.label.toLowerCase()} messages go out`);
  for (const [key, label] of Object.entries(PARTS)) if (!same(a?.[key], b?.[key])) out.push(label);
  return out;
}

// ------------------------------------------------------------------- rules

export const MATCH = ["kind", "scope", "source"];

/// `rules` with the one at `from` moved by `by` places; unchanged at an end.
export function moveRule(rules, from, by) {
  const to = from + by;
  if (to < 0 || to >= rules.length) return rules;
  const next = [...rules];
  next.splice(to, 0, ...next.splice(from, 1));
  return next;
}

export const newRule = () => ({ match: {}, class: "update" });

/// "Failed, no retry left in demo", or what a rule without a match says.
export function ruleText({ match = {} }) {
  const parts = [match.kind && kindLabel(match.kind), match.source && `from ${sourceLabel(match.source)}`, match.scope && `in ${match.scope} and below`].filter(Boolean);
  return parts.join(", ") || "nothing yet: pick a kind, a scope or a source";
}

// ---------------------------------------------------------------- refusals

/// The daemon's refusal of a block, and the setting it is about: a path in the
/// block such as `routes.question.send` or `rules.1`, or `null` where it names
/// none. `conflict` is somebody else's change in between.
///
/// Two voices say what is wrong: reading the block, which names the path it got
/// to, and `Notifications::check`, which begins with the setting. Both are held
/// to `ui/tests/fixtures/notification-refusals.json` from the Rust side too.
export function refusal(message) {
  const { text, ...rest } = readRefusal(message);
  return { ...rest, text: plain(text) };
}

const INVALID = /^(?:invalid|bad) (?:request|configuration|config): /i;

/// What the reader of the block says in its own terms, in the form's.
function plain(text) {
  const number = /^invalid type: string ("[^"]*"), expected u\d+$/.exec(text) || /^invalid value: (?:integer|floating point) `?(-?[\d.]+)`?, expected u\d+$/.exec(text);
  if (number) return `${number[1]} is not a whole number`;
  const missing = /^missing field `(\w+)`$/.exec(text);
  if (missing) return `${missing[1]} is missing`;
  return text.replace(INVALID, "");
}

function readRefusal(message) {
  const text = String(message || "").replace(INVALID, "");
  if (/^notifications: was changed by somebody else/.test(text)) return { field: null, text, conflict: true };
  const read = /^(?:Failed to deserialize[^:]*: )?notifications\.([^:\s]+): ([\s\S]*)$/.exec(text);
  if (read) return { field: fieldOf(read[1].replace(/\[(\d+)\]/g, ".$1").replace(/\.\?$/, ""), read[2]), text: read[2].replace(/ at line \d+ column \d+$/, "") };
  const said = text.replace(/^notifications: /, "");
  const rule = /^rules, number (\d+):? ([\s\S]*)$/.exec(said);
  if (rule) return { field: `rules.${Number(rule[1]) - 1}`, text: rule[2] };
  const named = /^(routes\.\w+(?:\.\w+)?|manager_first\.\w+|[a-z_]+)(:? )([\s\S]*)$/.exec(said);
  if (named && (KNOWN.has(named[1].split(".")[0]))) {
    return { field: fieldOf(named[1], named[3]), text: named[2] === ": " ? named[3] : said };
  }
  return { field: null, text: said };
}

const KNOWN = new Set(["routes", "manager_first", ...Object.keys(PARTS)]);

/// The path of a control the form has for what `path` is about.
function fieldOf(path, text) {
  const parts = path.split(".");
  if (parts[0] === "routes") {
    const [, cls, key] = parts;
    if (!cls) return "routes.question.channel";
    if (key) return `routes.${cls}.${key}`;
    return `routes.${cls}.${/fallback/.test(text) ? "fallback" : "channel"}`;
  }
  if (parts[0] === "rules") return parts.slice(0, 2).join(".");
  if (parts[0] === "manager_first") return `manager_first.${parts[1] || "max_wait"}`;
  if (parts[0] === "daily_report") return `daily_report.${parts[1] || (/`at`/.test(text) ? "at" : "channel")}`;
  return parts[0];
}

// ---------------------------------------------------------------- channels

/// A channel's kind as its maker writes it.
const CHANNEL_KINDS = { telegram: "Telegram", imessage: "iMessage", email: "E-mail" };
export const channelKind = (kind) => CHANNEL_KINDS[kind] || words(kind);

/// What a channel can do, in words.
export function abilities(channel) {
  return [
    channel.inbound ? "takes replies" : "no replies",
    channel.buttons && "buttons",
    channel.files && "files",
    channel.sensitive === "reduced" && "told nothing of sensitive scopes",
  ].filter(Boolean);
}

/// How long a bridge may be silent before the daemon says so (`owner_items.rs`).
const SILENT_MS = 15 * 60 * 1000;
const SILENT_WAITED_FOR_MS = 5 * 60 * 1000;

const PROBLEMS = { cannot_read: "cannot read the app's messages: nothing is known to arrive, and no reply is seen", cannot_send: "the app takes nothing from it" };

/// The program that carries a channel's messages: `{ tone, text }`, or `null`
/// for a channel that needs none.
export function bridgeState(channel, now = new Date()) {
  const bridge = channel.bridge;
  if (!bridge) return null;
  const silent = now - new Date(bridge.quiet_since) > (bridge.waiting ? SILENT_WAITED_FOR_MS : SILENT_MS);
  const waits = bridge.waiting ? `, ${bridge.waiting} waiting for it` : "";
  if (silent) return { tone: "bad", text: `no bridge: nothing heard of it since ${formatTime(bridge.quiet_since, now)}${waits}` };
  if (bridge.problem) return { tone: "bad", text: `its bridge ${PROBLEMS[bridge.problem] || words(bridge.problem)}${waits}` };
  return { tone: "ok", text: `its bridge is there${waits}` };
}

// ------------------------------------------------------------------- tests

/// What came of a test, from the answer and, for a channel with a bridge, from
/// what the bridge said since: `{ tone, text, wait }`. `wait` is worth asking
/// again.
export function testResult(test, delivery) {
  const where = test.channel;
  if (!test.queued) {
    return test.sent
      ? { tone: test.error ? "warn" : "ok", text: test.error ? `Sent on ${where}: ${test.error}` : `Sent on ${where}. Look whether it is there.` }
      : { tone: "bad", text: `It did not go on ${where}: ${test.error || "no reason was given"}` };
  }
  switch (delivery?.state) {
    case "read": return { tone: "ok", text: `Read on ${where}.` };
    case "delivered": return { tone: "ok", text: `Arrived on ${where}.` };
    case "sent": return { tone: "ok", text: `Sent on ${where}; not confirmed yet.`, wait: true };
    case "failed": return { tone: "bad", text: `It did not go on ${where}: ${delivery.error || "no reason was given"}` };
    default: return { tone: "run", text: `The message bridge of ${where} has it and has not sent it yet.`, wait: true };
  }
}
