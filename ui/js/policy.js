//! The L6 Direction, Policy tab (ADR 0004): a control catalogue checked
//! against evidence Factory already has -- never a policy engine (design
//! §8's deferral stands; see `.specs/adr/0004-policy-controls.md` in the
//! Business Factory root repository). `policy-model.js` holds every pure
//! shaping function this file draws from; this file only fetches, renders,
//! and wires clicks -- the same split `roles.js` keeps, for the same reason:
//! a Node test needs no DOM to exercise the shaping logic.
//!
//! Two screens, one route. The list is every policy over the asked subtree
//! -- one per (scope, framework), a parent scope's being the aggregate of
//! its descendants' (#390) -- with what concerns the whole instance
//! (templates, scopes with no policy, findings) folded away beneath it. A
//! policy's own page, `#<scope>/dir/policy/<owner>/<framework>`, lists its
//! controls; a control opens the detail modal, where it is attested.
//!
//! Rail semantics: nothing selected fetches the whole instance
//! (`GET /api/policy`, whose `rollup` is the company-wide one); a scope
//! selected fetches `GET /api/policy?scope=<name>` (that scope and its
//! descendants) -- the daemon does the narrowing itself
//! (`Engine::policy_report`), the same pattern `roles.js`'s `loadRoles`
//! already follows for `GET /api/roles?scope=`. A policy left open whose
//! scope the new subtree does not hold falls back to the list.
//!
//! The CRA Art. 14 reporting clock sits in the folded section too: the
//! Inbox shows only its overdue and due-soon deadlines, so this is the one
//! page that lists every item on it.
//!
//! "Owner" actions -- Attest, Withdraw -- are shown unconditionally: the web
//! UI always runs as the owner (every agent shares the one socket; a person
//! at this page is never anyone else), the same reasoning `roles.js`'s own
//! header comment states for its guard-rail sentence.

import { $, api, esc, state } from "./core.js";
import { scrim, closeModal, dropModal } from "./modal.js";
import { routeHref, writeHash } from "./scopes.js";
import {
  applicabilityRows,
  attestBody,
  checkTarget,
  closingLinks,
  countParts,
  describeCheck,
  findingLabel,
  findingsByKind,
  groupSummary,
  kindLabel,
  policyClockRows,
  policyDetail,
  policyGroups,
  policyRows,
  policySummary,
  policyTail,
  readPolicyTail,
  refLinks,
  remediateAction,
  remediateBody,
  statusLabel,
  statusOf,
  taskHref,
  templateRows,
  unclaimedWorkflowEnforcement,
} from "./policy-model.js";
import { nowFromClock } from "./clock-model.js";
import { fold, timeText } from "./ui.js";

/// Answers can arrive out of order when the rail moves quickly; only the
/// newest request is allowed to draw -- the same guard `roles.js`'s
/// `loadRoles` uses for the same reason.
let asked = 0;

/// The last `/api/policy/clock` answer (`#157`/`#170` phase 2), fetched
/// alongside `/api/policy` under the same `asked` guard. `null` covers both
/// "not read" and "the read failed": either way the clock section just has
/// nothing to show -- it never blanks the rest of the tab, which still
/// draws off `state.policy` alone.
let clock = null;

/// The policy whose page is open, `{scope, framework}`, or `null` for the
/// list. Routed: the URL's tail names it (`policyTailNow`/`readPolicyTailNow`),
/// so back, forward and a pasted link all land on the same screen.
let selected = null;

/// The control detail modal currently open, `{scope, control}`, or `null`.
/// Not routed into the URL -- like `roles.js`'s edit form and
/// `datasets.js`'s "Add case"/"Run…", this is ephemeral UI state, not a
/// destination a link should be able to name; only the Tasks modal gets that
/// (`MODAL` in `app.js`).
let openControl = null;
let controlAsked = 0;

/// Frameworks a person has unfolded or folded by hand: a re-render keeps it.
const groupOpen = new Map();
/// A framework over this many scopes starts folded.
const GROUP_FOLD = 5;

// ------------------------------------------------------------------ badges

function statusBadge(kind) {
  return `<span class="badge s-${esc(kind)}">${esc(statusLabel(kind))}</span>`;
}

const VERDICTS = {
  compliant: ["pol-compliant", "compliant"],
  not_compliant: ["pol-not-compliant", "not compliant"],
  not_counted: ["pol-not-counted", "not counted"],
};

function verdictBadge(verdict) {
  const [cls, label] = VERDICTS[verdict] || VERDICTS.not_counted;
  return `<span class="badge ${cls}">${label}</span>`;
}

/// The list row's short form: only what is there, gaps first.
function countsLine(counts) {
  const parts = countParts(counts);
  return parts.length
    ? parts.map((p) => `<span class="pol-count s-${p.status}">${p.count} ${esc(statusLabel(p.status))}</span>`).join("")
    : `<span class="sub">no control picked</span>`;
}

// --------------------------------------------------------------------- list

function policyHref(policy) {
  const tail = policyTail(policy).map(encodeURIComponent).join("/");
  return `${routeHref(state.scope, "policy")}/${tail}`;
}

function listRow(policy, folded) {
  const counted = policy.countedTotal ? policy.counts : policy.bestPractice;
  const extra = [
    policy.countedTotal && policy.bestPracticeTotal ? `${policy.bestPracticeTotal} best practice, not counted` : "",
    policy.notSelected ? `${policy.notSelected} not selected` : "",
  ].filter(Boolean).join(" · ");
  return `<tr class="row pol-scope-row" data-policy-href="${esc(policyHref(policy))}" data-pol-group="${esc(policy.framework)}"${folded ? " hidden" : ""}>
    <td><a class="pol-name" href="${esc(policyHref(policy))}">${esc(policy.scope)}</a>
      ${extra ? `<span class="sub">${extra}</span>` : ""}</td>
    <td><div class="pol-counts pol-counts-inline">${countsLine(counted)}</div></td>
    <td>${verdictBadge(policy.verdict)}</td>
  </tr>`;
}

/// A framework's heading, then its scopes. More than a handful start folded,
/// with the count in the heading saying what is inside.
function groupRows(group) {
  const many = group.rows.length > GROUP_FOLD;
  const open = groupOpen.get(group.framework) ?? !many;
  const toggle = many
    ? `<button type="button" class="linklike pol-fold" data-pol-toggle="${esc(group.framework)}" aria-expanded="${open}">${open ? "Hide scopes" : `Show ${group.rows.length} scopes`}</button>` : "";
  return `<tr class="pol-group-row"><th colspan="3" scope="colgroup">
      <span class="pol-framework">${esc(group.title)}</span> <code class="id">${esc(group.framework)}</code>
      <span class="sub">${[group.kind ? esc(kindLabel(group.kind)) : "", esc(groupSummary(group))].filter(Boolean).join(" · ")}</span>
      ${toggle}
    </th></tr>${group.rows.map((row) => listRow(row, !open)).join("")}`;
}

// ------------------------------------------------------------------- detail

function controlRow(policy, row) {
  const gap = row.status === "open" || row.status === "stale";
  const links = gap ? closingLinks(policy.scope, row.reasons) : [];
  const why = row.status === "not_applicable" && row.rationale ? [row.rationale] : row.reasons;
  const whyText = why.join("\n");
  return `<tr>
    <td><button type="button" class="linklike" data-open-control="${esc(row.control)}" data-open-scope="${esc(policy.scope)}">
      <div class="title">${esc(row.title)}</div></button>
      <code class="id">${esc(row.control)}</code>
      ${row.kind === "best-practice" ? `<div class="sub">best practice, never counted</div>` : ""}</td>
    <td>${statusBadge(row.status)}</td>
    <td class="sub">${whyText ? fold(whyText, 2, `pol:${policy.scope}:${row.control}`) : ""}</td>
    <td>
      ${links.length ? `<div class="pol-links">${links.map((l) => `<a href="${esc(l.href)}">${esc(l.label)}</a>`).join("")}</div>` : ""}
      ${remediateHtml(row.control, policy.scope, remediateAction(row.status, row.openTask))}
    </td>
  </tr>`;
}

function notSelectedRow(row) {
  return `<tr>
    <td><div class="title">${esc(row.title)}</div><code class="id">${esc(row.control)}</code></td>
  </tr>`;
}

function detailHtml(policy) {
  const listHref = routeHref(state.scope, "policy");
  return `
    <a class="pol-back" href="${esc(listHref)}">← All policies</a>
    <div class="pol-detail-head">
      <h3>${esc(policy.title)}</h3>
      <code class="id">${esc(policy.framework)}</code>
      <span class="sp"></span>
      ${verdictBadge(policy.verdict)}
    </div>
    <div class="sub">${policy.kind ? `${esc(kindLabel(policy.kind))} · ` : ""}policy of <b>${esc(policy.scope)}</b></div>
    <div class="pol-counts">${countsLine(policy.counts)}</div>
    ${policy.bestPracticeTotal
      ? `<div class="sub pol-bp">best practice (shown, never counted)</div>
         <div class="pol-counts">${countsLine(policy.bestPractice)}</div>`
      : ""}

    <h3 class="pol-sub-head">Controls</h3>
    ${policy.controls.length
      ? `<table class="pol-controls">
          <thead><tr><th>Control</th><th>Status</th><th>Reasons</th><th>Close it</th></tr></thead>
          <tbody>${policy.controls.map((row) => controlRow(policy, row)).join("")}</tbody>
        </table>`
      : `<div class="empty">This policy picks no control yet.</div>`}

    ${policy.notSelected.length
      ? `<h3 class="pol-sub-head">Not selected</h3>
         <p class="sub pol-note">Template controls this policy neither picked nor marked n/a: listed so the Statement
           of Applicability accounts for the whole template, never counted.</p>
         <table class="pol-not-selected"><tbody>${policy.notSelected.map(notSelectedRow).join("")}</tbody></table>`
      : ""}

    ${policy.workflows.length
      ? `<h3 class="pol-sub-head">Workflow enforcement</h3>
         <p class="sub pol-note">Workflows in ${esc(policy.scope)} whose injected steps this policy's controls require.</p>
         ${workflowEnforcementHtml(policy.workflows, [])}`
      : ""}`;
}

// --------------------------------------------------------------------- more

function applicabilityRow(row) {
  return `<tr>
    <td><div class="title">${esc(row.title)}</div><code class="id">${esc(row.framework)}</code></td>
    <td>${row.covers.length ? row.covers.map(esc).join(", ") : `<span class="sub">no scope here</span>`}</td>
    <td>${row.noPolicy.length ? row.noPolicy.map(esc).join(", ") : `<span class="sub">—</span>`}</td>
  </tr>`;
}

function templateRow(row) {
  return `<tr>
    <td><div class="title">${esc(row.title)}</div><code class="id">${esc(row.template)}</code></td>
    <td>${esc(kindLabel(row.kind))}</td>
    <td>${esc(String(row.controls))}</td>
    <td>${row.usedBy.length ? row.usedBy.map(esc).join(", ") : `<span class="sub">no scope yet</span>`}</td>
  </tr>`;
}

function findingsHtml(findings) {
  const groups = findingsByKind(findings);
  return [...groups.entries()]
    .map(
      ([kind, rows]) => `
    <div class="pol-finding-group">
      <h4>${esc(findingLabel(kind))}</h4>
      <ul>${rows.map((f) => `<li><code>${esc(f.subject)}</code> — ${esc(f.detail)}</li>`).join("")}</ul>
    </div>`,
    )
    .join("");
}

function workflowEnforcementHtml(enforcement, workflowFindings) {
  const controls = enforcement.map((row) => `<li>
    <code>${esc(row.name)}</code> · ${esc(row.kind)} <b>${esc(row.step)}</b> on ${esc(row.node)}
    ${row.actor ? ` · ${esc(row.actor)}` : row.kind === "review" ? " · no independent functionary" : ""}
    ${(row.required_by || []).length ? ` · required by ${esc(row.required_by.join(", "))}` : ""}
  </li>`).join("");
  const findings = workflowFindings.map((row) => `<li class="fault">
    <code>${esc(row.name)}</code> · ${esc(row.detail)}
  </li>`).join("");
  return controls || findings ? `<ul class="pol-workflows">${controls}${findings}</ul>` : "";
}

/// The folded-away section's own one-line summary, so a closed `<details>`
/// still says whether anything in it needs a look.
function moreSummary(parts) {
  const words = parts.filter(([n]) => n > 0).map(([n, one, many]) => `${n} ${n === 1 ? one : many}`);
  return words.length ? words.join(" · ") : "nothing";
}

// -------------------------------------------------------------- remediate
//
// One "Create task" button, in two places -- a gap row and the control-detail
// modal -- sharing one markup fragment and one click handler rather than two
// copies: both carry the same `data-remediate`/`data-remediate-scope` pair,
// and `wireRemediateButtons` is called once per place the markup lands
// (`renderPolicy` for the gap table, `wireControlBody` for the modal).
// Never `alert()`/`confirm()` -- a refusal (a control already satisfied, or
// a task already open) lands as inline text next to the button, the same
// restraint this page's Withdraw form already takes.
//
// When the report already names an open remediation task for the control
// (`open_tasks`/`open_task`, `#98`), the same cell holds a link to it
// instead of the button -- what a click would have been refused over. The
// daemon's refusal stays the guard for a task opened since the last load.

function remediateHtml(control, scope, action) {
  if (!action) return "";
  if (action.kind === "open") {
    return `<div class="pol-remediate" data-remediate-cell>
    <a class="pol-task-created" href="${esc(taskHref(scope, action.task))}">Task open →</a>
  </div>`;
  }
  return `<div class="pol-remediate" data-remediate-cell>
    <button type="button" class="btn" data-remediate="${esc(control)}" data-remediate-scope="${esc(scope)}">Create task</button>
  </div>`;
}

function wireRemediateButtons(root) {
  if (!root) return;
  for (const b of root.querySelectorAll("[data-remediate]")) {
    b.onclick = () => remediate(b);
  }
}

async function remediate(button) {
  const cell = button.closest("[data-remediate-cell]");
  const control = button.dataset.remediate;
  const scope = button.dataset.remediateScope;
  button.disabled = true;
  const existingError = cell.querySelector(".pol-remediate-err");
  if (existingError) existingError.remove();
  try {
    const answer = await api("/api/policy/remediate", {
      method: "POST",
      body: JSON.stringify(remediateBody(control, scope)),
    });
    const task = answer.task;
    cell.innerHTML = `<a class="pol-task-created" href="${esc(taskHref(scope, task.id))}" title="${esc(task.title)}">Task created →</a>`;
  } catch (e) {
    button.disabled = false;
    cell.insertAdjacentHTML("beforeend", `<div class="sub pol-remediate-err">${esc(e.message)}</div>`);
  }
}

// ------------------------------------------------------------ reporting clock

function clockTableRow(row) {
  if (row.excluded) {
    return `<tr>
      <td><a href="${esc(row.href)}">${esc(row.itemText)}</a></td>
      <td>${esc(row.scope)}</td>
      <td colspan="4" class="sub">excluded: ${esc(row.excluded)}</td>
    </tr>`;
  }
  return `<tr>
    <td><a href="${esc(row.href)}">${esc(row.itemText)}</a></td>
    <td>${esc(row.scope)}</td>
    <td>${esc(row.label)}</td>
    <td class="sub">${timeText(row.dueAt)}</td>
    <td><span class="badge s-${esc(row.state)}">${esc(row.stateLabel)}</span></td>
    <td class="sub">${esc(row.text)}${row.submission ? ` — ${esc(row.submission.by)}, ${timeText(row.submission.at)}` : ""}</td>
  </tr>`;
}

/// Drawn from `clock` alone, independent of the report: called before the
/// board's failed-fetch early return, so neither read's failure ever hides
/// the other's answer. Returns how many rows it drew, for the folded
/// section's summary line.
function renderClockSection() {
  const body = $("policy-clock");
  const emptyEl = $("policy-no-clock");
  const rows = clock ? policyClockRows(clock, nowFromClock(clock)) : [];
  if (body) body.innerHTML = rows.map(clockTableRow).join("");
  if (emptyEl) emptyEl.hidden = rows.length !== 0;
  return rows.length;
}

// ------------------------------------------------------------------- board

/// Every element the board writes, cleared when there is no report to draw
/// -- a failed fetch never leaves the last answer standing.
function clearBoard() {
  for (const id of ["policy-list", "policy-detail", "policy-applicability", "policy-templates", "policy-findings", "policy-workflow-enforcement"]) {
    const el = $(id);
    if (el) el.innerHTML = "";
  }
  for (const [id, text] of [["policy-count", ""], ["policy-more-count", ""]]) {
    const el = $(id);
    if (el) el.textContent = text;
  }
  for (const id of ["policy-empty", "policy-list-table", "policy-more", "policy-detail"]) {
    const el = $(id);
    if (el) el.hidden = true;
  }
}

export function renderPolicy() {
  const note = $("policy-scope-note");
  if (note) {
    note.textContent = state.scope === null
      ? "No scope selected: every policy in the instance."
      : `The policies of ${state.scope} and of every scope below it.`;
  }
  const failed = $("policy-error");
  if (failed) {
    failed.textContent = state.policyError || "";
    failed.hidden = !state.policyError;
  }
  // Set unconditionally, before the failed-fetch early return below -- a
  // stale `href` from before a fetch failed would otherwise silently keep
  // pointing at the last scope that loaded rather than the one now
  // selected.
  const exportLink = $("policy-export");
  if (exportLink) {
    const query = state.scope === null ? "" : `?scope=${encodeURIComponent(state.scope)}`;
    exportLink.href = `/api/policy/export${query}`;
  }

  const report = state.policyError ? null : state.policy;
  clearBoard();
  const deadlines = renderClockSection();
  if (!report) return;

  const rows = policyRows(report, state.scope);
  const countEl = $("policy-count");
  if (countEl) countEl.textContent = policySummary(rows);

  const detail = selected && policyDetail(report, selected.scope, selected.framework);
  const listView = $("policy-list-view");
  if (listView) listView.hidden = !!detail;
  if (detail) {
    renderDetail(detail);
    return;
  }

  const emptyEl = $("policy-empty");
  if (emptyEl) emptyEl.hidden = rows.length !== 0;
  const table = $("policy-list-table");
  if (table) table.hidden = rows.length === 0;
  const listBody = $("policy-list");
  if (listBody) {
    listBody.innerHTML = policyGroups(rows).map(groupRows).join("");
    for (const b of listBody.querySelectorAll("[data-pol-toggle]")) {
      b.onclick = () => {
        groupOpen.set(b.dataset.polToggle, b.getAttribute("aria-expanded") !== "true");
        renderPolicy();
      };
    }
    for (const tr of listBody.querySelectorAll("[data-policy-href]")) {
      // The title is the link; the rest of the row follows it, so the whole
      // row is the target without a second, competing navigation.
      tr.onclick = (e) => {
        if (e.target.closest("a")) return;
        location.hash = tr.dataset.policyHref;
      };
    }
  }
  renderMore(report, deadlines);
}

function renderDetail(detail) {
  const el = $("policy-detail");
  if (!el) return;
  el.hidden = false;
  el.innerHTML = detailHtml(detail);
  for (const b of el.querySelectorAll("[data-open-control]")) {
    b.onclick = () => openControlDetail(b.dataset.openScope, b.dataset.openControl);
  }
  wireRemediateButtons(el);
}

/// Everything that concerns the subtree rather than one policy, folded away
/// beneath the list: the reporting clock, scopes with no policy for a
/// framework another scope uses, the templates on disk, every finding, and
/// the workflow enforcement no listed policy claims.
function renderMore(report, deadlines) {
  const applicability = applicabilityRows(report);
  const templates = templateRows(report);
  const findings = report.findings || [];
  const enforcement = unclaimedWorkflowEnforcement(report);
  const workflowFindings = report.workflow_findings || [];
  // Distinct scopes, not (scope, framework) pairs: a scope missing two
  // frameworks is one scope to look at.
  const noPolicy = new Set(applicability.flatMap((a) => a.noPolicy)).size;

  const more = $("policy-more");
  if (more) more.hidden = false;
  const count = $("policy-more-count");
  if (count) {
    count.textContent = moreSummary([
      [findings.length + workflowFindings.length, "finding", "findings"],
      [deadlines, "reporting deadline", "reporting deadlines"],
      [noPolicy, "scope misses a policy", "scopes miss a policy"],
      [templates.length, "template", "templates"],
    ]);
  }

  const applicabilityEl = $("policy-applicability");
  if (applicabilityEl) applicabilityEl.innerHTML = applicability.map(applicabilityRow).join("");
  const applicabilitySection = $("policy-applicability-section");
  if (applicabilitySection) applicabilitySection.hidden = applicability.length === 0;

  const templatesBody = $("policy-templates");
  if (templatesBody) templatesBody.innerHTML = templates.map(templateRow).join("");
  const noTemplates = $("policy-no-templates");
  if (noTemplates) noTemplates.hidden = templates.length !== 0;

  const findingsEl = $("policy-findings");
  if (findingsEl) findingsEl.innerHTML = findingsHtml(findings);
  const noFindings = $("policy-no-findings");
  if (noFindings) noFindings.hidden = findings.length !== 0;

  const workflowEl = $("policy-workflow-enforcement");
  if (workflowEl) workflowEl.innerHTML = workflowEnforcementHtml(enforcement, workflowFindings);
  const workflowSection = $("policy-workflow-section");
  if (workflowSection) workflowSection.hidden = enforcement.length === 0 && workflowFindings.length === 0;
}

async function fetchPolicyReport(query) {
  try {
    return { report: (await api(`/api/policy${query}`)).report, error: null };
  } catch (e) {
    return { report: null, error: e.message };
  }
}

/// Never throws: a failed or missing clock read (an older daemon predating
/// `#157`, say) just leaves `clock` `null`, and `renderClockSection` shows
/// its own empty state -- it never blocks `state.policy` from loading or
/// rendering.
async function fetchClock(query) {
  try {
    return (await api(`/api/policy/clock${query}`)).clock;
  } catch {
    return null;
  }
}

export async function loadPolicy() {
  const mine = ++asked;
  const query = state.scope === null ? "" : `?scope=${encodeURIComponent(state.scope)}`;
  const [{ report, error }, clockResult] = await Promise.all([fetchPolicyReport(query), fetchClock(query)]);
  if (mine !== asked) return;
  state.policy = report;
  state.policyError = error;
  clock = clockResult;
  // A policy page whose policy this answer does not hold -- the rail moved
  // to a subtree without its scope, or the file is gone -- falls back to the
  // list, and the URL says so (a correction, not a new navigation).
  if (report && selected && !policyDetail(report, selected.scope, selected.framework)) {
    selected = null;
    writeHash(true);
  }
  renderPolicy();
}

/// The router's two halves of the tail (`VIEWS.policy.tail` in `app.js`):
/// what this tab is showing, and a link's segments put back. `again` is the
/// router saying the tab is already on screen with a report loaded, so the
/// new selection is drawn at once; otherwise `onShow`'s load draws it.
export function policyTailNow() {
  return policyTail(selected);
}

export function readPolicyTailNow(tail, again) {
  selected = readPolicyTail(tail);
  if (again) renderPolicy();
}

/// `policy_changed` (an attestation recorded or withdrawn, anywhere in the
/// tree): the board's own rollup can change even when the control named is
/// not the one on screen, and the open control modal, if any, is showing
/// exactly the thing that just changed.
export function reloadPolicy() {
  loadPolicy();
  if (openControl && $("cd-body")) refreshControlDetail(controlAsked);
}

export function wirePolicy() {
  const button = $("policy-refresh");
  if (button) button.onclick = () => loadPolicy();
}

// ----------------------------------------------------------- control detail

function checksHtml(scope, control, checks) {
  return `<ul class="pol-checks">${(checks || [])
    .map((c) => {
      const target = checkTarget(scope, control, c);
      return `<li>${esc(describeCheck(c))}${target ? ` — <a href="${esc(target.href)}">${esc(target.label)}</a>` : ""}</li>`;
    })
    .join("")}</ul>`;
}

function attestationRow(a) {
  const w = a.withdrawn;
  return `<tr class="${w ? "pol-withdrawn" : ""}">
    <td>${esc(a.attested_by)}</td>
    <td>${esc(a.evidence)}${a.note ? `<div class="sub">${esc(a.note)}</div>` : ""}</td>
    <td class="sub">${timeText(a.attested_at)}</td>
    <td class="sub">${timeText(a.expires_at)}</td>
    <td>${w
      ? `<span class="sub" title="${esc(w.reason || "")}">withdrawn by ${esc(w.by)}</span>`
      : `<button type="button" class="btn danger" data-withdraw="${esc(a.id)}">Withdraw</button>`}</td>
  </tr>`;
}

function attestFormHtml() {
  return `
    <h3 class="pol-sub-head">Attest</h3>
    <label for="cd-evidence">Evidence <span class="sub" style="text-transform:none">a pointer — a document, a ticket, a page — not the evidence itself</span></label>
    <input id="cd-evidence" placeholder="https://…">
    <label for="cd-expires">Expires <span class="sub" style="text-transform:none">30d, 12w, a date (2027-01-01), or a full timestamp</span></label>
    <input id="cd-expires" value="365d">
    <label for="cd-note">Note <span class="sub" style="text-transform:none">optional</span></label>
    <input id="cd-note">
    <div class="err" id="cd-err"></div>
    <div class="row-btns" style="margin-top:10px">
      <button class="btn primary" id="cd-attest">Record attestation</button>
    </div>`;
}

/// `refLinks`' own hrefs, direct from `detail.refs`' ids -- alongside the
/// reasons list, not folded into it: a reason is prose, a ref is a pointer,
/// and `refLinks` (unlike `closingLinks`, which has to parse a reason's own
/// text) never needs to.
function refsHtml(scope, refs) {
  const links = refLinks(scope, refs);
  if (!links.length) return "";
  return `<div class="pol-links">${links
    .map((l) => `<a href="${esc(l.href)}">${esc(l.label)} <code class="id">${esc(l.id)}</code></a>`)
    .join("")}</div>`;
}

function controlBodyHtml(detail) {
  const s = statusOf(detail);
  const na = detail.not_applicable;
  return `
    <div class="pol-detail-status">
      ${statusBadge(s.status)}
      ${detail.max_age ? `<span class="sub">max_age ${esc(detail.max_age)}</span>` : ""}
    </div>
    <ul class="pol-reasons">${s.reasons.map((r) => `<li>${esc(r)}</li>`).join("")}</ul>
    ${refsHtml(openControl.scope, detail.refs)}
    ${na ? `<p class="env-note warn">Not applicable at ${esc(na.scope)}: ${esc(na.rationale)}</p>` : ""}
    ${detail.maps_to && detail.maps_to.length
      ? `<p class="sub">maps_to: ${detail.maps_to.map(esc).join(", ")}</p>`
      : ""}
    ${detail.remediation ? `<p class="sub">${esc(detail.remediation.trim())}</p>` : ""}
    ${remediateHtml(detail.control, openControl.scope, remediateAction(s.status, detail.open_task))}

    <h3 class="pol-sub-head">Evidence</h3>
    ${checksHtml(openControl.scope, detail.control, detail.checks)}

    <h3 class="pol-sub-head">Attestations</h3>
    ${(detail.attestations || []).length
      ? `<table class="pol-attestations">
          <thead><tr><th>By</th><th>Evidence</th><th>Attested</th><th>Expires</th><th></th></tr></thead>
          <tbody>${detail.attestations.map(attestationRow).join("")}</tbody>
        </table>`
      : `<div class="empty">No attestations recorded.</div>`}

    ${na
      ? `<p class="sub">Not applicable here — the server refuses an attestation for a control marked n/a.</p>`
      : attestFormHtml()}`;
}

function wireControlBody(detail) {
  const body = $("cd-body");
  if (!body) return;
  for (const b of body.querySelectorAll("[data-withdraw]")) {
    b.onclick = () => openWithdrawForm(b.dataset.withdraw);
  }
  const attestButton = $("cd-attest");
  if (attestButton) attestButton.onclick = () => submitAttest(detail.control);
  wireRemediateButtons(body);
}

async function refreshControlDetail(mine) {
  if (!openControl) return;
  const { scope, control } = openControl;
  const body = $("cd-body");
  if (!body) return; // the modal was closed while a fetch was in flight
  const [framework, id] = control.split("/");
  try {
    const answer = await api(
      `/api/policy/controls/${encodeURIComponent(framework)}/${encodeURIComponent(id)}?scope=${encodeURIComponent(scope)}`,
    );
    if (mine !== controlAsked || !openControl || !$("cd-body")) return;
    const title = $("cd-title");
    if (title) title.textContent = answer.detail.title;
    $("cd-body").innerHTML = controlBodyHtml(answer.detail);
    wireControlBody(answer.detail);
  } catch (e) {
    if (mine !== controlAsked || !openControl || !$("cd-body")) return;
    $("cd-body").innerHTML = `<div class="err">${esc(e.message)}</div>`;
  }
}

async function openControlDetail(scope, control) {
  dropModal();
  openControl = { scope, control };
  const mine = ++controlAsked;
  scrim(`
    <header><div><h2 id="cd-title">${esc(control)}</h2><code class="id">${esc(scope)}</code></div>
      <button class="x" id="cd-close">&times;</button></header>
    <div class="body" id="cd-body"><div class="empty">loading…</div></div>`);
  $("cd-close").onclick = () => { openControl = null; closeModal(); };
  await refreshControlDetail(mine);
}

async function submitAttest(control) {
  if (!openControl) return;
  const err = $("cd-err");
  if (err) err.textContent = "";
  const button = $("cd-attest");
  try {
    const body = attestBody(control, openControl.scope, {
      evidence: $("cd-evidence").value,
      expires: $("cd-expires").value,
      note: $("cd-note").value,
    });
    if (button) button.disabled = true;
    await api("/api/policy/attestations", { method: "POST", body: JSON.stringify(body) });
    await refreshControlDetail(controlAsked);
    await loadPolicy();
  } catch (e) {
    if (err) err.textContent = e.message;
    const b = $("cd-attest");
    if (b) b.disabled = false;
  }
}

/// A reason textarea and a confirm button, standing in for `confirm()` --
/// this page never uses it or `alert()`, even though a couple of older
/// views still do; every error here lands in `#wd-err` instead. Replaces the
/// control detail modal rather than stacking over it (`dropModal()` first,
/// the same rule every other form in this app follows), and "Cancel"/the
/// close button both return to it rather than leaving the page with nothing
/// open.
function openWithdrawForm(id) {
  if (!openControl) return;
  const { scope, control } = openControl;
  dropModal();
  scrim(`
    <header><div><h2>Withdraw attestation</h2><code class="id">${esc(id)}</code></div>
      <button class="x" id="wd-close">&times;</button></header>
    <div class="body">
      <p class="env-note">Append-only, like the rest of the store: this writes a new row that references
        the attestation above and never touches it — the audit trail keeps both.</p>
      <label for="wd-reason">Reason <span class="sub" style="text-transform:none">optional</span></label>
      <textarea id="wd-reason" rows="3"></textarea>
      <div class="err" id="wd-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn danger" id="wd-confirm">Withdraw</button>
        <button class="btn" id="wd-cancel">Cancel</button>
      </div>
    </div>`);
  const back = () => openControlDetail(scope, control);
  $("wd-close").onclick = back;
  $("wd-cancel").onclick = back;
  $("wd-confirm").onclick = async () => {
    const err = $("wd-err");
    if (err) err.textContent = "";
    const button = $("wd-confirm");
    if (button) button.disabled = true;
    const reason = $("wd-reason").value.trim();
    const query = reason ? `?reason=${encodeURIComponent(reason)}` : "";
    try {
      await api(`/api/policy/attestations/${encodeURIComponent(id)}/withdraw${query}`, { method: "POST" });
      await loadPolicy();
      await back();
    } catch (e) {
      if (err) err.textContent = e.message;
      if (button) button.disabled = false;
    }
  };
}
