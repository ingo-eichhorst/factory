//! Estimates in words and back (#476), and what the task form sends for one.
//! Pure: the form reads its boxes and hands the texts over.

const UNITS = { "": 1, s: 1, sec: 1, secs: 1, second: 1, seconds: 1, m: 60, min: 60, mins: 60, minute: 60, minutes: 60,
  h: 3600, hr: 3600, hrs: 3600, hour: 3600, hours: 3600 };

/// `40m`, `1h30m`, `1 h 20 min`, or plain seconds: what the CLI reads too.
/// `null` for anything else.
export function parseDuration(text) {
  const clean = String(text ?? "").replace(/\s+/g, "").toLowerCase();
  if (!/^(\d+[a-z]*)+$/.test(clean)) return null;
  let total = 0;
  for (const [, n, unit] of clean.matchAll(/(\d+)([a-z]*)/g)) {
    if (!(unit in UNITS)) return null;
    total += Number(n) * UNITS[unit];
  }
  return Number.isSafeInteger(total) ? total : null;
}

/// `45 s`, `50 min`, `1 h 20 min`: how the daemon says it.
export function durationWords(seconds) {
  if (!Number.isFinite(seconds)) return "";
  if (seconds < 60) return `${Math.round(seconds)} s`;
  const minutes = Math.round(seconds / 60);
  const [h, m] = [Math.floor(minutes / 60), minutes % 60];
  return h === 0 ? `${m} min` : m === 0 ? `${h} h` : `${h} h ${m} min`;
}

/// A time as a box shows it: words where they say exactly this many seconds,
/// plain seconds where they would round.
export function boxText(seconds) {
  if (seconds === null || seconds === undefined) return "";
  const words = durationWords(seconds);
  return parseDuration(words) === seconds ? words : String(seconds);
}

/// The line under the box: where the value in it comes from, or why there is
/// none.
export function proposalText(proposal) {
  if (!proposal) return "";
  return proposal.estimate
    ? `${sentence(proposal.reason)} Change it if this one is different.`
    : `${sentence(proposal.reason)} Say how long you think it takes.`;
}

function sentence(text) {
  return text ? `${text[0].toUpperCase()}${text.slice(1)}.` : "";
}

/// Where a task's estimate came from, for its details.
export function originText(origin) {
  if (!origin) return "";
  const from = origin.from === "given" ? (origin.by_agent ? "given by an agent" : "given") : origin.reason || origin.from;
  return origin.filled ? `${from}; filled in, it had none` : from;
}

/// What the form sends. `boxes` are the six texts; `before` is the time box as
/// the form filled it in: the proposal on a new task, the task's own on an edit.
/// An untouched proposal is taken as it is, and an untouched edit sends nothing,
/// so that saving another field does not turn the estimate into one somebody gave.
export function readEstimate(boxes, before, editing) {
  const text = (v) => String(v ?? "").trim();
  const untouched = (...keys) => before && keys.every((k) => text(boxes[k]) === text(before[k]));
  const same = untouched("expected", "low", "high", "costLow", "cost", "costHigh");
  const nothing = { estimate_seconds: null, estimate: null };
  // A finished task from before every task had one is edited without one.
  if (same && editing) return nothing;
  if (same && text(boxes.expected)) return { ...nothing, estimate_auto: true };
  // Somebody corrects the time and never opened the range behind it: the range
  // was the old value's, and the daemon makes one around the new. So was a
  // proposal's cost; a task's own stays.
  boxes = { ...boxes };
  if (!untouched("expected") && untouched("low", "high")) boxes.low = boxes.high = "";
  if (!editing && !untouched("expected") && untouched("costLow", "cost", "costHigh")) boxes.costLow = boxes.cost = boxes.costHigh = "";
  const range = ["low", "high"].some((k) => text(boxes[k]));
  if (!text(boxes.expected)) {
    throw new Error("Say how long this will take, such as 40m: every task has an estimate.");
  }
  const time = {};
  for (const k of ["low", "expected", "high"]) {
    time[k] = text(boxes[k]) ? parseDuration(boxes[k]) : null;
    if (text(boxes[k]) && !time[k]) throw new Error(`The estimate "${text(boxes[k])}" is not a time; write 45s, 40m or 1h30m.`);
  }
  if (range && (time.low === null || time.high === null)) throw new Error("An estimated range needs both its low and its high value.");
  if (range && !(time.low <= time.expected && time.expected <= time.high)) {
    throw new Error("The estimated range must be ordered low <= expected <= high.");
  }
  const costs = ["costLow", "cost", "costHigh"].map((k) => (text(boxes[k]) ? Number(text(boxes[k])) : null));
  if (costs.some((v) => v !== null) && costs.some((v) => v === null)) {
    throw new Error("cost estimate needs low, expected, and high values");
  }
  if (costs[0] !== null && !(0 <= costs[0] && costs[0] <= costs[1] && costs[1] <= costs[2])) {
    throw new Error("cost estimate must be ordered 0 <= low <= expected <= high");
  }
  // One number alone: the daemon makes the range around it.
  if (!range && costs[0] === null) return { estimate_seconds: time.expected, estimate: null };
  const around = range ? time : { low: Math.max(1, Math.floor(time.expected / 2)), expected: time.expected, high: time.expected + Math.floor(time.expected / 2) };
  return {
    estimate_seconds: time.expected,
    estimate: {
      time: { low: around.low, expected: around.expected, high: around.high },
      ...(costs[0] === null ? {} : { cost: { low: costs[0], expected: costs[1], high: costs[2] } }),
    },
  };
}
