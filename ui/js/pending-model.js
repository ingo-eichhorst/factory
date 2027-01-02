//! Pending tasks for what they are (`#124`): created and not started. Most
//! have no queue behind them and no capacity to wait on -- the daemon only
//! ever starts a scheduled slot that has come due (or a queued retry), and
//! an unscheduled task sits in `pending` until someone runs it. The
//! exception is a task holding a `slot_wait` (`#179`): a declared
//! `max_sessions` limit is already spent, or a budget that holds is (`#471`),
//! or its AI account is full until the next reset (`#470`), and the daemon itself is holding
//! it rather than waiting on a schedule or a person. So the one
//! pile the dashboard used to call "Queued" is four different things, and
//! this splits them. Pure: no DOM, no state, the clock passed in.

import { formatTime } from "./ui-model.js";

/// Due and not dispatched -- exactly what Operations' `flow.queue_depth`
/// counts (`factory-core/src/operations.rs`): pending, scheduled, the
/// schedule not paused, its slot already here, and not already claimed by a
/// capacity wait (`#179`) -- that one is `waiting`, not `due`, however late
/// its own slot has grown. Keep the two in step; a dashboard and an
/// Operations page that disagree about the queue is the bug this file
/// exists to fix.
export function isDue(t, now) {
  return (
    t.status === "pending" &&
    t.after == null &&
    !t.slot_wait &&
    !!t.schedule &&
    !t.schedule_paused &&
    !!t.next_run_at &&
    Date.parse(t.next_run_at) <= now
  );
}

/// Every pending task, in the one bucket it belongs to:
/// - `waiting`: held on a declared `max_sessions` limit (`#179`) -- the
///   daemon already tried to dispatch it and is waiting for a slot, not for
///   a schedule or a person. Checked first: a scheduled task can be both
///   "its slot has come" and "already waiting", and the wait is the more
///   specific -- and more urgent -- of the two.
/// - `due`: its slot has come and the scheduler will fire it -- the queue.
/// - `later`: waiting on upstream, scheduled with its slot not here yet,
///   or paused. Upstream waits take precedence over stale capacity metadata.
/// - `manual`: no schedule, so nothing will ever start it but a person (or
///   an agent) calling `task run`.
export function notStarted(tasks, now) {
  const out = { waiting: [], due: [], later: [], manual: [] };
  for (const t of tasks) {
    if (t.status !== "pending") continue;
    if (t.after != null) out.later.push(t);
    else if (t.slot_wait) out.waiting.push(t);
    else if (!t.schedule) out.manual.push(t);
    else if (isDue(t, now)) out.due.push(t);
    else out.later.push(t);
  }
  return out;
}

/// "The AI account x is at 97 % of its 5 hours": why new runs wait (#470).
export function accountWords(account) {
  return `The AI account ${account.account} is at ${Math.round(account.used_percent)} % of its ${windowName(account.window_minutes)}`;
}

/// "5 hours", "7 days", "90 minutes": how long a window of a plan is.
export function windowName(minutes) {
  if (!minutes) return "window";
  const [n, unit] = minutes % 1440 === 0 ? [minutes / 1440, "day"] : minutes % 60 === 0 ? [minutes / 60, "hour"] : [minutes, "minute"];
  return `${n} ${unit}${n === 1 ? "" : "s"}`;
}

/// What the task modal says about a task nobody has started, or null for any
/// other task. The point is the first one: a manual task that reads as
/// "waiting its turn" waits forever.
export function waitingLabel(t, tasks) {
  if (t?.after == null) return null;
  const parents = t.after.map(id => tasks?.get?.(id)?.title || id);
  const label = parents.length ? `waiting on ${parents.join(", ")}` : "waiting for workflow release";
  return t.after_condition ? `${label}; ${t.after_condition}` : label;
}

export function notStartedNote(t, tasks) {
  if (!t || t.status !== "pending") return null;
  if (t.after != null) {
    return `${waitingLabel(t, tasks)}. Starts automatically when released. Running early requires \`factory task run ${t.id} --override-wait --reason "…"\`, recorded in the journal.`;
  }
  const budget = t.slot_wait?.budget;
  if (budget) {
    return `Held by the budget of ${budget.scope} since ${formatTime(t.slot_wait.since)}. It starts by itself on ${formatTime(budget.until)}, or as soon as the limit is raised or a person releases the task or the budget.`;
  }
  const account = t.slot_wait?.account;
  if (account) {
    const earlier = Date.parse(account.old_at) < Date.parse(account.until) ? `, or already on ${formatTime(account.old_at)} if nobody hears a newer figure by then` : "";
    return `${accountWords(account)}, so this has waited since ${formatTime(t.slot_wait.since)}. It starts by itself after the reset on ${formatTime(account.until)}${earlier}. A person can start it anyway.`;
  }
  if (t.slot_wait?.stuck) {
    return `Waiting for a slot since ${formatTime(t.slot_wait.since)}, and this will not clear by itself: ${t.slot_wait.stuck}.`;
  }
  if (t.slot_wait) {
    return `Waiting for a slot: ${t.slot_wait.agent} already has \`max_sessions\` in use, since ${formatTime(t.slot_wait.since)}. It starts as soon as one opens.`;
  }
  if (!t.schedule) {
    return `Created, not dispatched. Nothing starts this task on its own — press Run, or \`factory task run ${t.id}\`.`;
  }
  if (t.schedule_paused) {
    return "Not dispatched: its schedule is paused, so nothing fires until it is resumed. Run starts it now.";
  }
  return "Not dispatched until its schedule fires. Run starts it now.";
}
