//! Agent observation (#468), the pure half: what a row of `/api/observe` says,
//! in words. Nothing here turns an unknown into a zero, and every figure can
//! say who said it.

import { esc } from "./core.js";
import { fmtTokens, fmtUsd } from "./usage-model.js";
import { stat } from "./infra-model.js";

export const MISSING = "—";

const STATES = {
  working: ["run", "working"],
  blocked: ["wait", "waiting for an answer"],
  idle: ["none", "idle"],
  unknown: ["none", "unknown"],
};

/// "42s", "5m", "3h 20m", "2d 4h": how long something has been so.
export function spanText(from, to) {
  const secs = Math.max(0, Math.round((new Date(to) - new Date(from)) / 1000));
  if (!Number.isFinite(secs)) return "";
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return mins % 60 ? `${hours}h ${mins % 60}m` : `${hours}h`;
  return hours % 24 ? `${Math.floor(hours / 24)}d ${hours % 24}h` : `${hours / 24}d`;
}

/// The state, why, and for how long. `at` is when the answer was given.
export function stateCell(row, at) {
  const [tone, word] = STATES[row.state] || STATES.unknown;
  const lines = [stat(tone, word, row.unknown?.state)];
  const more = [];
  if (row.reason) more.push(`<code>${esc(row.reason)}</code>`);
  if (row.since) {
    const span = `${row.since.at_least ? "for at least" : "for"} ${spanText(row.since.at, at)}`;
    more.push(`<time datetime="${esc(row.since.at)}" title="${esc(`since ${row.since.at}`)}">${esc(span)}</time>`);
  }
  if (more.length) lines.push(`<div class="sub">${more.join(" · ")}</div>`);
  return lines.join("");
}

/// A figure, or a dash that says why there is none.
function figure(row, what, text) {
  if (text === null) return `<span class="sub" title="${esc(row.unknown?.[what] || "not known")}">${MISSING}</span>`;
  const more = (row.at_least || []).includes(what);
  return `<span${more ? ' title="At least: part of it is not known"' : ""}>${more ? "≥ " : ""}${esc(text)}</span>`;
}

const given = (value) => value !== null && value !== undefined;

export const modelCell = (row) => figure(row, "model", row.models?.length ? row.models.join(", ") : null);
export const tokensCell = (row) => figure(row, "tokens", given(row.tokens) ? fmtTokens(row.tokens) : null);
export const costCell = (row) => figure(row, "cost", given(row.cost_usd) ? fmtUsd(row.cost_usd) : null);

export function quotaCell(row) {
  const used = figure(row, "quota", given(row.quota_used_percent) ? `${Math.round(row.quota_used_percent)}% used` : null);
  if (!given(row.quota_used_percent) || !row.quota_resets_at) return used;
  return `${used}<div class="sub">resets <time datetime="${esc(row.quota_resets_at)}" title="${esc(row.quota_resets_at)}">${esc(resetText(row.quota_resets_at))}</time></div>`;
}

function resetText(iso, now = Date.now()) {
  const left = new Date(iso).getTime() - now;
  return left > 0 ? `in ${spanText(now, iso)}` : "now";
}

/// `null` is a session Factory did not start: nobody here can tell.
export function sandboxCell(row) {
  if (row.sandboxed === true) return `<span class="tag ok">sandbox</span>`;
  if (row.sandboxed === false) return "no";
  return `<span class="sub" title="Factory did not start this session">${MISSING}</span>`;
}

/// Who said what, the speaker first: "irrlicht: state, cost".
export function sources(row) {
  const by = new Map();
  for (const what of ["state", "model", "tokens", "cost", "quota"]) {
    const who = row.from?.[what];
    if (who) by.set(who, [...(by.get(who) || []), what]);
  }
  return [...by].map(([who, what]) => `${who}: ${what.join(", ")}`);
}

export function sourceCell(row) {
  const lines = sources(row);
  return lines.length ? lines.map((line) => `<div class="sub">${esc(line)}</div>`).join("") : `<span class="sub">${MISSING}</span>`;
}

/// What the labels of a session nobody here knows say of whose it is.
export function claimsText(claims) {
  if (!claims) return "";
  const where = [claims.scope, claims.agent].filter(Boolean).join("/");
  return [claims.system, where, claims.run && `run ${claims.run.slice(0, 8)}`].filter(Boolean).join(" · ");
}

/// The counts beside the page's name.
export function countsText(report) {
  if (!report) return "";
  const working = report.live.filter((row) => row.state === "working").length;
  const waiting = report.live.filter((row) => row.state === "blocked").length;
  return [`${report.live.length} live`, working && `${working} working`, waiting && `${waiting} waiting`, `${report.unassigned.length} unassigned`]
    .filter(Boolean).join(" · ");
}

/// Whether an event can have changed which sessions are whose.
export function touchesSessions(ev) {
  return ev.type === "sessions_observed" || ev.type === "run_started" || ev.type === "agent_updated" || ev.type === "agent_removed"
    || (ev.type === "run_updated" && ["done", "failed", "cancelled"].includes(ev.run?.status));
}
