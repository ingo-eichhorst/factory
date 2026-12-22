// A task's schedule, between the wire and the task form. Pure, so it can be
// tested without a page.
//
// On the wire a cron schedule with no timezone is the bare expression,
// `{cron: "0 7 * * 1"}`, exactly as before timezones existed; one that names
// a timezone is `{cron: {expr, timezone}}`. Both are read here, and the bare
// form is the one written whenever there is no timezone to carry.

function cronParts(s) {
  if (!s || !s.cron) return null;
  if (typeof s.cron === "string") return { expr: s.cron, timezone: "" };
  return { expr: s.cron.expr || "", timezone: s.cron.timezone || "" };
}

/// What goes back in the form's schedule box.
export function scheduleText(s) {
  if (!s) return "";
  const cron = cronParts(s);
  if (cron) return cron.expr;
  if (s.every) return `every ${s.every.seconds}s`;
  return "";
}

/// What goes back in the form's timezone box. Blank is UTC.
export function scheduleZone(s) {
  return cronParts(s)?.timezone || "";
}

/// How a schedule reads in a list: `cron 0 9 * * 1 (Europe/Berlin)`.
export function scheduleLabel(s) {
  if (!s) return "manual";
  const cron = cronParts(s);
  if (cron) return cron.timezone ? `cron ${cron.expr} (${cron.timezone})` : `cron ${cron.expr}`;
  if (s.every) return `every ${s.every.seconds}s`;
  return "scheduled";
}

const WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

/// The common shapes of a five-field cron expression in words, or `null` for
/// anything else: a wrong sentence would be worse than the expression.
function cronWords(expr) {
  const f = expr.trim().split(/\s+/);
  if (f.length !== 5) return null;
  const [min, hour, day, month, weekday] = f;
  const n = (v, max) => (/^\d{1,2}$/.test(v) && Number(v) <= max ? Number(v) : null);
  if (month !== "*") return null;
  const step = min.match(/^\*\/(\d+)$/);
  if (step && hour === "*" && day === "*" && weekday === "*") return `every ${step[1]} minutes`;
  if (n(min, 59) === null) return null;
  if (hour === "*" && day === "*" && weekday === "*") return `hourly at :${min.padStart(2, "0")}`;
  if (n(hour, 23) === null) return null;
  const at = `at ${hour.padStart(2, "0")}:${min.padStart(2, "0")}`;
  if (day === "*" && weekday === "*") return `daily ${at}`;
  if (day === "*" && weekday === "1-5") return `weekdays ${at}`;
  if (day === "*" && n(weekday, 7) !== null) return `${WEEKDAYS[Number(weekday) % 7]}s ${at}`;
  if (weekday === "*" && n(day, 31) !== null) return `monthly on day ${Number(day)} ${at}`;
  return null;
}

/// How a schedule reads on a card (#403): "Mondays at 09:00 (Europe/Berlin)".
/// A cron schedule without a timezone is UTC, and says so.
export function scheduleWords(s) {
  if (!s) return "manual";
  const cron = cronParts(s);
  if (cron) {
    const words = cronWords(cron.expr);
    if (!words) return scheduleLabel(s);
    return `${words} (${cron.timezone || "UTC"})`;
  }
  if (s.every) {
    const secs = s.every.seconds;
    const [n, unit] = secs % 86400 === 0 ? [secs / 86400, "day"] : secs % 3600 === 0 ? [secs / 3600, "hour"]
      : secs % 60 === 0 ? [secs / 60, "minute"] : [secs, "second"];
    return n === 1 ? `every ${unit}` : `every ${n} ${unit}s`;
  }
  return "scheduled";
}

/// The form's two boxes back into a schedule. Whether the timezone is a
/// real one is the daemon's to say, where every way of setting a schedule
/// is checked alike; an interval with one is refused here, because no
/// timezone changes an interval and the box would only mislead.
export function parseSchedule(text, zone = "") {
  const v = text.trim();
  const timezone = (zone || "").trim();
  if (!v) {
    if (timezone) throw new Error("A timezone needs a cron schedule to go with it.");
    return null;
  }
  const m = v.match(/^every\s+(\d+)\s*(s|sec|secs|seconds|m|min|mins|minutes|h|hrs?|hours?)?$/i);
  if (m) {
    if (timezone) throw new Error("An `every` schedule is an interval, and no timezone changes it; leave the timezone blank.");
    const n = parseInt(m[1], 10);
    const u = (m[2] || "s").toLowerCase();
    const mult = u.startsWith("h") ? 3600 : (u.startsWith("m") ? 60 : 1);
    return { every: { seconds: n * mult } };
  }
  const expr = v.replace(/^cron\s+/i, "");
  return timezone ? { cron: { expr, timezone } } : { cron: expr };
}
