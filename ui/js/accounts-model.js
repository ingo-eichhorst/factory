//! Accounts on the Agent observation page (#470), the pure half: what a row
//! of `/api/observe/accounts` says, in words. A figure nobody gave reads
//! "unknown" and never 0 %, and an old one says how old it is.

import { agentLink, filterField, num, timeText } from "./ui.js";
import { esc } from "./core.js";
import { MISSING, spanText } from "./observation-model.js";
import { stat } from "./infra-model.js";
import { windowName } from "./pending-model.js";

const given = (value) => value !== null && value !== undefined;

/// Why a reading says nothing about now.
const STALE = {
  old: ["old", "Read too long ago to say anything about now"],
  reset: ["reset since", "The window was reset after this was read"],
};

/// One window: how full, until when, and how old that is. `at` is when the
/// daemon answered, `from` who said it, when that is not the same for all, and
/// `limit` the percentage from which on it is full.
function windowRow(window, at, from, limit) {
  const used = given(window.used_percent) ? `${num(window.used_percent, 0)} %` : "unknown";
  const width = given(window.used_percent) ? Math.min(100, Math.max(0, window.used_percent)) : 0;
  const [word, why] = STALE[window.state] || [];
  const parts = [];
  if (window.resets_at) parts.push(`${new Date(window.resets_at) > new Date(at) ? "resets" : "was reset"} ${timeText(window.resets_at)}`);
  parts.push(window.read_at ? `read ${esc(spanText(window.read_at, at))} ago` : "nobody said when it was read");
  if (from) parts.push(esc(from));
  return `<div class="acct-window" data-state="${esc(window.state)}" data-full="${given(window.used_percent) && window.used_percent >= limit}"><span class="acct-name">${esc(windowName(window.window_minutes))}</span>
    <span class="acct-bar" aria-hidden="true"><i style="width:${width}%"></i></span><strong>${used}</strong>
    ${word ? `<span class="tag" title="${esc(why)}">${esc(word)}</span>` : ""}<div class="sub">${parts.join(" · ")}</div></div>`;
}

const FROM = {
  observer: (observer) => `said by the session observer ${observer}`,
  usage: () => "last told to a run or a standing agent here",
};

export function windowsCell(row, report) {
  const all = row.windows || [];
  const said = (window) => FROM[window.from]?.(report.observer) || window.from || "";
  const same = all.every((window) => window.from === all[0].from);
  const windows = all.map((window) => windowRow(window, report.at, same ? "" : said(window), row.wait?.at_percent ?? 100)).join("");
  const from = all.length && same ? `<div class="sub">${esc(said(all[0]))}</div>` : "";
  const note = row.note ? `<div class="sub">${withCode(row.note)}</div>` : "";
  return windows + from + note;
}

/// The daemon's words, with what it puts in backticks set as code.
const withCode = (text) => esc(text).replace(/`([^`]+)`/g, "<code>$1</code>");

/// When new runs start before the reset, because nobody heard a newer figure.
function earlier(full) {
  return new Date(full.old_at) < new Date(full.until) ? `<div class="sub">or already ${timeText(full.old_at)}, if nobody hears a newer figure</div>` : "";
}

/// Whether new runs wait for the reset, and whether they do now.
export function waitCell(row) {
  if (!row.wait) return `<span class="sub" title="New runs start however full it is">off</span>`;
  const limit = `from ${num(row.wait.at_percent)} % on`;
  const waiting = `${row.wait.waiting} ${row.wait.waiting === 1 ? "task waits" : "tasks wait"}`;
  if (row.wait.full) return `${stat("wait", "new runs wait", limit)}<div class="sub">until ${timeText(row.wait.full.until)} · ${waiting}</div>${earlier(row.wait.full)}`;
  return `${stat("run", "on")}<div class="sub">${esc(limit)}${row.wait.waiting ? ` · ${waiting}` : ""}</div>`;
}

export function agentsCell(row) {
  const agents = row.agents || [];
  if (!agents.length) return `<span class="sub">${row.name ? "none declared" : MISSING}</span>`;
  return agents.map((a) => `<div>${agentLink(a.scope, a.agent, { label: `${a.scope}/${a.agent}` })}</div>`).join("");
}

export function accountRow(row, report) {
  const what = [row.vendor, row.plan, row.kind === "api-key" ? "paid by use" : ""].filter(Boolean).map(esc).join(" · ");
  const name = row.name ? `<strong>${esc(row.name)}</strong>` : `<strong><code>${esc(row.reference)}</code></strong> <span class="tag warn">not declared</span>`;
  const reference = row.name && row.reference ? `<div class="sub"><code>${esc(row.reference)}</code></div>` : "";
  return `<tr><td>${name}<div class="sub">${what}</div>${reference}</td>
    <td data-label="Windows">${windowsCell(row, report)}</td><td data-label="Used by">${agentsCell(row)}</td>
    <td data-label="Wait for the reset">${waitCell(row)}</td></tr>`;
}

/// The whole section. `answer` is `{ report }`, `{ error }` or not there yet.
export function accountsHTML(answer) {
  if (!answer) return `<div class="empty">Asking how full the accounts are…</div>`;
  const error = answer.error ? `<p class="env-note bad">${esc(answer.error)}</p>` : "";
  const report = answer.report;
  if (!report) return error;
  const missing = (report.missing || []).map((m) => `<p class="env-note">${esc(m.why)}</p>`).join("");
  const rows = report.accounts.map((row) => accountRow(row, report)).join("");
  const table = rows
    ? `${filterField("observation-accounts", report.accounts.length)}<table class="stack accounts"><thead><tr><th>Account</th><th>Windows</th><th>Used by</th><th>Wait for the reset</th></tr></thead><tbody>${rows}</tbody></table>`
    : `<div class="empty">No AI account is declared for these agents. Declare one under <code>infrastructure.providers</code> in the root config.</div>`;
  return error + table + missing;
}
