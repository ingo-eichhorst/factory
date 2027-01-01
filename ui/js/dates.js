//! People-side composition: the Infrastructure location is navigation, not
//! permission for L1 to read L2/L4/L6. All surfaces share the read-only API.
import { $, api, esc, state } from "./core.js";
import { datesQuery, datesSummary, expiryText, stateText, dateTone, dependencyText, dependencyWarnings, sortEntries } from "./dates-model.js";
import { formatDay, formatRelative, formatTime } from "./ui-model.js";
import { layerLink, pageTabs, setHtml, timeText } from "./ui.js";
import { pageDetail } from "./detail.js";
import { stat } from "./infra-model.js";

let asked = 0;
let badgeAsked = 0;
let badgeReport;

export async function fetchDates(scope = null) {
  try {
    const report = (await api(datesQuery(scope))).report;
    return report && Array.isArray(report.entries) ? report : null;
  } catch { return null; }
}

export async function loadDateBadges() {
  const mine = ++badgeAsked;
  const report = await fetchDates();
  if (mine === badgeAsked) badgeReport = report;
}

export function certificateExpiry(card) {
  const entry = badgeReport?.entries.find(({ observation: item }) => item.source === "tls" &&
    item.affects?.some(dep => dep.scope === card.scope && dep.environment === card.name));
  if (!entry?.observation.expires_at) return null;
  return formatDay(entry.observation.expires_at) + (entry.observation.issue ? " (last known)" : "");
}

export function dateBadges(dependency) {
  if (badgeReport === null) return `<span class="tag sys-badge" data-tone="warn">dates unavailable</span>`;
  const entries = dependencyWarnings(badgeReport, dependency);
  return entries.map(entry => `<a class="tag sys-badge" data-tone="${dateTone(entry)}" href="${esc(entry.href)}" title="${esc(`${entry.observation.name}: ${expiryText(entry)} · ${entry.observation.renew}`)}">${esc(entry.observation.name)} · ${esc(stateText(entry))}${entry.milestone === "scheduled_run" ? " · scheduled risk" : ""}</a>`).join(" ");
}

export async function refreshDates() {
  const mine = ++asked;
  const scope = state.scope;
  if (state.datesScope !== scope) { state.dates = undefined; state.datesScope = scope; renderDates(); }
  const report = await fetchDates(scope);
  if (mine !== asked || scope !== state.scope) return;
  state.dates = report;
  renderDates();
}

/// When it runs out, for the row: how far off and the day, or the words for
/// a thing with no date.
function when(entry) {
  const item = entry.observation;
  if (!item.expires_at || item.no_expiry) return esc(expiryText(entry));
  // A certificate good until the year 4096 is not "in 755697d" to anybody,
  // and its day is noise: the years, with the exact date in the tooltip.
  const years = (Date.parse(item.expires_at) - Date.now()) / (365.25 * 86400000);
  if (years > 10) return `<time class="sub" datetime="${esc(item.expires_at)}" title="${esc(item.expires_at)}">in ${Math.round(years)} years</time>`;
  return `${esc(formatRelative(item.expires_at))} <span class="sub">${timeText(item.expires_at)}</span>`;
}

/// What wants a note beside the name.
const flagged = (entry) => entry.conflict || entry.observation.issue || (entry.scheduled_risks || []).length;

export function dateRow(entry) {
  const item = entry.observation;
  return `<div class="dates-entry" data-tone="${dateTone(entry)}">
    <span class="dates-state">${stat(dateTone(entry), stateText(entry))}</span>
    <span class="dates-name">${layerLink(["date", item.id], item.name)}${flagged(entry) ? ` <span class="tag warn">see note</span>` : ""}</span>
    <span class="dates-when">${when(entry)}</span></div>`;
}

export function dateBody(entry) {
  const item = entry.observation;
  const declared = entry.conflict ? `<p class="env-note warn">Conflicting declaration: ${esc(entry.declared_no_expiry ? "no expiry" : entry.declared_expires_at)}. Observed metadata wins.</p>` : "";
  const risk = (entry.scheduled_risks || []).map(run => `<li>${esc(`${run.scope}/${run.agent}: ${run.title} at ${formatTime(run.next_run_at)}`)}</li>`).join("");
  return `<p class="sub">${esc(item.kind)} · ${esc(item.basis)} · ${esc(item.source)}</p>
    <p class="sub">${esc(item.detail)}${item.observed_at ? ` · observed ${timeText(item.observed_at)}` : ""}</p>
    ${item.issue ? `<p class="env-note warn">${esc(item.issue)}${item.expires_at ? " · expiry shown is last known, not a successful fresh observation" : ""}</p>` : ""}${declared}
    <dl class="infra-facts"><div class="infra-fact"><dt>Depends</dt><dd>${esc(dependencyText(entry))}</dd></div>
    <div class="infra-fact"><dt>Renew</dt><dd>${esc(item.renew)}</dd></div>
    <div class="infra-fact"><dt>Owner</dt><dd>${esc(item.owner)}</dd></div>
    <div class="infra-fact"><dt>Lead</dt><dd>${esc(String(item.lead_seconds / 86400))} days</dd></div></dl>
    ${risk ? `<p class="env-note warn">Will lapse before a scheduled run. The warning does not block or change its schedule.</p><ul>${risk}</ul>` : ""}
    ${["policy_attestation", "cra_deadline"].includes(item.source) ? `<a href="${esc(entry.href)}">Open native policy / CRA clock</a>` : ""}`;
}

export const dateTabs = pageTabs(["due", "all"], "Important dates");

const dateOverlay = pageDetail("date", "Important date", ([id], pane, view) => {
  if (state.dates === undefined) { refreshDates(); return; }
  const entry = state.dates?.entries.find(e => e.observation.id === id);
  view.head(esc(entry?.observation.name || id), entry ? `${stat(dateTone(entry), stateText(entry))}${entry.observation.expires_at ? ` ${when(entry)}` : ""}` : "");
  setHtml(pane, entry ? dateBody(entry) : `<p class="empty">${state.dates ? "No date of this name is known for this selection." : "Important dates are not available right now."}</p>`);
});

export function renderDates() {
  const host = $("dates");
  if (!host) return;
  const report = state.dates;
  if (!report) {
    dateTabs.apply($("dates-tabs"), []);
    host.innerHTML = report === undefined ? `<p>Loading important dates…</p>`
      : `<p class="err">Important dates are not available right now. No expiry state is inferred.</p>`;
    dateOverlay.render();
    return;
  }
  const summary = datesSummary(report);
  const next = report.next_expiry ? timeText(report.next_expiry) : esc(summary.next);
  const issues = (report.observation_issues || []).map(issue => `<li>${stat("warn", "warning")}<span>${esc(issue)}</span></li>`).join("");
  const entries = sortEntries(report.entries);
  const due = entries.filter(e => dateTone(e) !== "ok" || flagged(e));
  const list = (id, rows, none) => `<div id="dates-pane-${id}">${rows.length ? `<div class="dates-list">${rows.map(dateRow).join("")}</div>` : `<p class="empty">${none}</p>`}</div>`;
  host.innerHTML = `<p class="dates-summary">${esc(summary.counts)} · next expiry: ${next}</p>
    ${issues ? `<ul class="bk-warnings infra-card">${issues}</ul>` : ""}
    ${entries.length ? list("due", due, "Nothing is due.") + list("all", entries, "") : `<p class="empty">No important dates known for this selection.</p>`}`;
  const pane = (id) => host.querySelector?.(`#dates-pane-${id}`);
  dateTabs.apply($("dates-tabs"), entries.length ? [
    { id: "due", label: "Due", count: due.length, dot: due.some(e => dateTone(e) === "bad"), els: [pane("due")] },
    { id: "all", label: "All", count: entries.length, els: [pane("all")] },
  ] : []);
  dateOverlay.render();
}

export function wireDates() {
  const button = $("dates-refresh");
  if (button) button.onclick = refreshDates;
}
