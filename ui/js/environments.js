//! Operations (#185, a Process tab since #431): the environments the systems
//! Factory builds run in, and in its Web analysis tab who visits the public
//! sites (`web-analysis.js`).
//! One answer from `/api/environments`, drawn as a card per environment in
//! promotion order -- its status, what release runs there, uptime against
//! its SLO, error budget, each check's last day and the four DORA keys --
//! then the deployment timeline and the release catalogue.
//!
//! Not Factory's own production line: that is the L4 Line tab
//! (`operations.js`, `/api/operations`). Promote creates a policy-gated
//! release workflow; the deployment still waits for an owner approval.
//!
//! Every formatter lives in `environments-model.js`, which the Node tests
//! import; this file only puts their answers on screen.

import { $, api, esc, state } from "./core.js";
import { applyFilters, filterField, layerLink, onMore, pageTabs, paged, scopeLink, timeText } from "./ui.js";
import { pageDetail } from "./detail.js";
import { formatDay, formatTime } from "./ui-model.js";
import { disclose, stat } from "./infra-model.js";
import { certificateExpiry, dateBadges, loadDateBadges } from "./dates.js";
import { scrim, dropModal, closeModal } from "./modal.js";
import { loadWebAnalysis, wireWebAnalysis } from "./web-analysis.js";
import { loadFunnel, wireFunnel } from "./funnel.js";
import {
  CONFIG_SNIPPET,
  MISSING,
  budgetLevel,
  budgetText,
  bucketTone,
  bucketHasIncident,
  deploymentRows,
  doraRows,
  environmentsFailure,
  environmentsQuery,
  fmtAgo,
  fmtPct,
  incidentText,
  lastCheckText,
  promotionChoices,
  recoveryStatus,
  releaseRows,
  releaseDetailQuery,
  releaseBuildHref,
  releaseRepositoryURL,
  releaseText,
  sloText,
  statusLabel,
  statusText,
  statusTone,
  scanQuery,
  serverScan,
  serverSummary,
  samplesSelection,
  samplesQuery,
  tierLabel,
  uptimeLevel,
  recipeReason,
} from "./environments-model.js";

// The rail can move while a request is in flight; only the newest answer
// is drawn.
let asked = 0;
const promoting = new Set();
let promotionNotice = null;
let sampleDetail = null;
let sampleAsked = 0;
const recovering = new Set();
let releaseDetail = null;
let releaseAsked = 0;

export async function loadReleaseDetail(scope, commit, deployment = null) {
  const report = state.environments;
  if (!report?.releases?.some(release => release.scope === scope && release.commit === commit)) return;
  const selectedScope = state.scope;
  const key = `${scope}/${commit}/${deployment || ""}`;
  const mine = ++releaseAsked;
  releaseDetail = { key, scope: selectedScope, loading: true };
  renderEnvironments();
  try {
    const { detail } = await api(releaseDetailQuery(scope, commit, deployment));
    if (mine === releaseAsked) releaseDetail = { key, scope: selectedScope, detail };
  } catch (error) {
    if (mine === releaseAsked) releaseDetail = { key, scope: selectedScope, error: error.message };
  }
  if (state.scope === selectedScope && mine === releaseAsked) renderEnvironments();
}

function releaseReference(changes, kind, number) {
  let label = `Reference #${number}`;
  let tail = `issues/${number}`;
  if (kind === "pull") { label = `PR #${number}`; tail = `pull/${number}`; }
  if (kind === "issue") label = `Issue reference #${number}`;
  const href = releaseRepositoryURL(changes, tail);
  if (!href) return esc(label);
  return `<a href="${esc(href)}" target="_blank" rel="noopener">${esc(label)}</a>`;
}

function releaseChangesHTML(changes) {
  if (!changes) return `<p class="sub">No Git comparison was captured on this older record.</p>`;
  if (changes.unavailable) return `<p class="sub">Git comparison unavailable: ${esc(changes.unavailable)}</p>`;
  const range = `${changes.base?.slice(0, 10) || MISSING} → ${changes.commit.slice(0, 10)}`;
  const compare = releaseRepositoryURL(changes, `compare/${encodeURIComponent(changes.base)}...${encodeURIComponent(changes.commit)}`);
  let heading = esc(range);
  if (compare) heading = `<a href="${esc(compare)}" target="_blank" rel="noopener">${heading}</a>`;
  const directionRows = (commits, direction) => commits.map(change => {
    const refs = [
      ...change.pull_requests.map(number => releaseReference(changes, "pull", number)),
      ...change.issues.map(number => releaseReference(changes, "issue", number)),
      ...change.references.map(number => releaseReference(changes, "reference", number)),
    ].join(" · ");
    return `<tr><td>${direction}</td><td class="mono">${esc(change.commit.slice(0, 10))}</td><td>${esc(change.subject)}</td><td>${refs || MISSING}</td></tr>`;
  }).join("");
  const removed = changes.removed_commits || [];
  const rows = directionRows(changes.commits, "Added to target history") + directionRows(removed, "Removed from target history");
  const limit = changes.truncated ? " · bounded list truncated at 200 commits per direction" : "";
  const diffstat = changes.diffstat ?? "direct file comparison not recorded";
  return `<h4>Captured changes · ${heading}</h4><p class="sub">${changes.commits.length} added / ${removed.length} removed listed commits${limit}. Reference kinds are inferred from commit messages, not GitHub issue state.</p>
    <p class="sub">Direct file comparison: ${esc(diffstat || "no file changes")}</p>
    <div class="bk-scroll"><table><thead><tr><th>Direction</th><th>Commit</th><th>Subject</th><th>References</th></tr></thead><tbody>${rows}</tbody></table></div>`;
}

function releaseBuildHTML(detail) {
  const build = detail.build;
  if (!build) return `<p class="sub">Build evidence: ${esc(detail.build_reason || "not recorded")}</p>`;
  const id = encodeURIComponent(build.run.id);
  const artifacts = build.artifacts.map(record => `<li>${esc(record.artifact.name)} · <code>${esc(record.artifact.sha256)}</code> · ${esc(String(record.artifact.size_bytes))} bytes</li>`).join("");
  return `<h4>Producing build</h4><p><a href="${esc(releaseBuildHref(build))}">Task/run and journal</a> · ${esc(build.scope)} · ${esc(build.run.status)}
    · <a href="/api/runs/${id}/provenance" target="_blank" rel="noopener">Artifact provenance</a>
    · <a href="/api/runs/${id}/attestations" target="_blank" rel="noopener">${build.attestations.length} recorded attestations</a></p><ul>${artifacts}</ul>`;
}

function releaseSbomsHTML(detail) {
  if (!detail.sboms.length) return `<p class="sub">SBOM evidence: ${esc(detail.sbom_reason || "not recorded")}</p>`;
  const links = detail.sboms.map(fact => {
    const query = new URLSearchParams({ scope: fact.scope });
    const href = `/api/dependencies/documents/${encodeURIComponent(fact.attachment.id)}?${query}`;
    return `<li><a href="${esc(href)}" target="_blank" rel="noopener">${esc(fact.attachment.filename)}</a> · ${esc(fact.version)} · ${esc(fact.scope)} · build lifecycle · ${timeText(fact.attachment.attached_at)}</li>`;
  }).join("");
  return `<h4>Matching build SBOMs</h4><ul>${links}</ul>`;
}

export function releaseDetailHTML() {
  if (!releaseDetail || releaseDetail.scope !== state.scope) return "";
  let body;
  if (releaseDetail.loading) body = `<p role="status">Loading release evidence…</p>`;
  else if (releaseDetail.error) body = `<p class="bk-bad" role="status">${esc(releaseDetail.error)}</p>`;
  else {
    const detail = releaseDetail.detail;
    body = `<p>${esc(detail.release.scope)} · ${esc(releaseText(detail.release))}</p>${releaseChangesHTML(detail.changes)}${releaseBuildHTML(detail)}${releaseSbomsHTML(detail)}`;
  }
  return body;
}

function effectivenessHTML(report) {
  const sections = report.environments.filter(card => card.effectiveness?.length).map(card => {
    const rows = card.effectiveness.map(period => {
      const values = doraRows(period.dora).slice(0, 4).map(row => `<td>${esc(row.value)}</td>`).join("");
      const observing = period.dora.observing_changes || 0;
      const note = observing ? `${observing} still observing; provisional CFR` : "";
      return `<tr><td title="${esc(period.from)} – ${esc(period.to)}">${esc(formatDay(period.from))} – ${esc(formatDay(period.to))}</td>${values}<td>${esc(note)}</td></tr>`;
    }).join("");
    return `<h4>${esc(card.name)}</h4><div class="bk-scroll"><table><thead><tr><th>Period (UTC)</th><th>Deploys/week</th><th>Lead time p50</th><th>Change failures</th><th>Restore p50</th><th>Coverage</th></tr></thead><tbody>${rows}</tbody></table></div>`;
  }).join("");
  if (!sections) return "";
  return `<section class="bk-section"><p class="sub">Nonoverlapping weekly cohorts; a final shorter period is normalised to deployments/week. Failure attribution uses the recorded one-hour horizon and stops at the next deployment, including a running one. Missing observations remain missing.</p>${sections}</section>`;
}

export async function recoverEnvironment(environment, reason) {
  const card = state.environments?.environments?.find(card => card.name === environment);
  if (!card?.recovery_ready || !reason.trim() || recovering.has(environment)) return;
  await submitOperation("recover", { environment, reason }, recovering, "Recovery");
}

async function submitOperation(endpoint, body, pending, action) {
  const environment = body.environment;
  const scope = state.scope;
  pending.add(environment);
  renderEnvironments();
  try {
    const { run } = await api(`/api/environments/${endpoint}`, { method: "POST", body: JSON.stringify(body) });
    promotionNotice = { scope, run, action };
  } catch (error) {
    promotionNotice = { scope, error: error.message };
  } finally {
    pending.delete(environment);
    if (state.scope === scope) await refreshEnvironments();
  }
}

function recoveryModal(environment) {
  dropModal();
  scrim(`<header><h2>Recover ${esc(environment)}</h2><button class="x" id="sys-recovery-close">×</button></header>
    <div class="body"><p>Restart or repair the installed system, not deploy a new release. This creates a recovery workflow; its command still waits for owner approval.</p>
    <form id="sys-recovery-form"><label>Reason<textarea id="sys-recovery-reason" required maxlength="4000"></textarea></label>
    <button type="submit" class="btn primary">Create recovery workflow</button></form></div>`);
  $("sys-recovery-close").onclick = closeModal;
  $("sys-recovery-form").onsubmit = event => {
    event.preventDefault();
    const reason = $("sys-recovery-reason").value.trim();
    if (reason) { closeModal(); void recoverEnvironment(environment, reason); }
  };
  $("sys-recovery-reason").focus();
}

export async function loadEnvironmentSamples(environment, check, start = null, before = null) {
  if (!state.environments?.environments?.some(card => card.name === environment && card.checks.some(item => item.name === check))) return;
  const selection = before != null && sampleDetail ? sampleDetail.selection : samplesSelection(state.environments, environment, check, start);
  const scope = state.scope;
  const mine = ++sampleAsked;
  sampleDetail = { scope, selection, loading: true };
  renderEnvironments();
  try {
    const { page } = await api(samplesQuery(selection, scope, before));
    if (mine === sampleAsked) sampleDetail = { scope, selection, page };
  } catch (error) {
    if (mine === sampleAsked) sampleDetail = { scope, selection, error: error.message };
  }
  if (state.scope === scope && mine === sampleAsked) renderEnvironments();
}

export async function promoteEnvironment(environment, deployment) {
  const card = state.environments?.environments?.find(card => card.name === environment);
  if (!card?.promotion_ready || card.current?.id !== deployment || promoting.has(environment)) return;
  await submitOperation("promote", { environment, deployment }, promoting, "Promotion");
}

function promotionButton(choice) {
  return `<button type="button" class="btn" data-environment-promote="${esc(choice.source)}" data-deployment="${esc(choice.deployment)}"${promoting.has(choice.source) ? " disabled" : ""}>Promote to ${esc(choice.target)}</button>`;
}

function cardPromotion(card) {
  if (!card.promotes_to) return "";
  let action;
  if (card.promotion_ready && card.current) {
    action = promotionButton({ source: card.name, target: card.promotes_to, deployment: card.current.id });
  } else {
    action = `<span class="sub">${esc(recipeReason(card.promotion_reason) || "Promotion is not available on this daemon.")}</span>`;
  }
  return `<div class="sys-promotion">${action}<p class="sub">Creates a release workflow; deployment waits for owner approval.</p></div>`;
}

function promotionNoticeHTML() {
  if (!promotionNotice || promotionNotice.scope !== state.scope) return "";
  if (promotionNotice.error) return `<p class="sys-promotion-notice bk-bad" role="status">${esc(promotionNotice.error)}</p>`;
  const { run } = promotionNotice;
  const href = `#${encodeURIComponent(run.scope)}/proc/workflows/${encodeURIComponent(run.workflow_id)}/run/${encodeURIComponent(run.id)}`;
  if (promotionNotice.action === "Recovery") return `<p class="sys-promotion-notice" role="status">Recovery created. <a href="${href}">Open recovery workflow</a>. Command waits for owner approval.</p>`;
  return `<p class="sys-promotion-notice" role="status">Promotion created. <a href="${href}">Open release workflow</a>. Deployment waits for owner approval.</p>`;
}

// ------------------------------------------------------------------ fetching

/// Sets `state.environments`, or `state.environmentsError` with
/// `state.environmentsUnavailable` saying whether the failure was only a
/// daemon too old to serve the endpoint. Renders nothing.
export async function loadEnvironments() {
  const mine = ++asked;
  let report = null;
  let error = null;
  try {
    const scope = state.scope;
    report = (await api(`/api/environments${environmentsQuery(scope)}`)).report;
    const query = scanQuery(report, scope);
    if (query && mine === asked) report.scans = await api(query).catch(() => null);
  } catch (e) {
    error = e;
  }
  if (mine !== asked) return false;
  state.environments = report;
  state.environmentsUnavailable = !!error && environmentsFailure(error) === "unavailable";
  state.environmentsError = error && !state.environmentsUnavailable ? error.message : null;
  return true;
}

export async function refreshEnvironments() {
  const button = $("environments-refresh");
  if (button) button.disabled = true;
  try {
    const [loaded] = await Promise.all([loadEnvironments(), loadDateBadges()]);
    if (loaded) renderEnvironments();
    if (environmentTabs.current === "web") await loadWebAnalysis();
    if (environmentTabs.current === "funnel") await loadFunnel();
  } finally {
    if (button) button.disabled = false;
  }
}

// ------------------------------------------------------------------ pieces

function fact(label, value, level) {
  const v = value === MISSING ? `<span class="infra-missing">${MISSING}</span>` : esc(value);
  return `<div class="infra-fact"><dt>${esc(label)}</dt><dd${level && level !== "none" ? ` class="bk-${level}"` : ""}>${v}</dd></div>`;
}

function recoveryButton(card) {
  if (!card.recovery_ready) {
    const reason = card.recovery_reason;
    if (!reason) return "";
    const plain = recipeReason(reason);
    return `<p class="sub">${esc(plain === reason ? `Recovery: ${reason}` : plain)}</p>`;
  }
  const disabled = recovering.has(card.name) ? " disabled" : "";
  return `<p><button type="button" class="btn" data-environment-recover="${esc(card.name)}"${disabled}>Recover installed system</button></p>`;
}

function recoveriesHTML(report) {
  if (!report.recoveries?.length) return "";
  const rows = report.recoveries.map(action => {
    const status = recoveryStatus(action);
    let tone = "warn";
    if (status === "completed") tone = "ok";
    if (["failed", "cancelled"].includes(status)) tone = "bad";
    const href = `#${encodeURIComponent(action.scope)}/proc/workflows/${encodeURIComponent(action.workflow_id)}/run/${encodeURIComponent(action.workflow_run_id)}`;
    return `<tr><td>${esc(action.environment)}</td><td class="bk-${tone}">${esc(status)}</td><td>${esc(action.reason)}</td>
      <td>${esc(action.requested_by)} · ${timeText(action.requested_at)}</td>
      <td class="mono">${esc(action.expected_commit?.slice(0, 10) || MISSING)}</td>
      <td><a href="${href}">Workflow, approval and journal</a></td></tr>`;
  }).join("");
  return `<section class="bk-section"><h3>Recovery actions <span class="sub">restarts and repairs, not deployments · ${report.recoveries.length}</span></h3>
    <div class="bk-scroll"><table><thead><tr><th>Environment</th><th>Outcome</th><th>Reason</th><th>Requested</th><th>Expected installed release</th><th>Evidence</th></tr></thead><tbody>${rows}</tbody></table></div></section>`;
}

function scriptRecoveryHTML(report) {
  const journal = report.recovery_journal;
  if (!journal?.actions.length && !journal?.findings.length) return "";
  const observation = value => {
    if (value == null) return "not recorded";
    return value ? "passed" : "failed";
  };
  const rows = journal.actions.map(action => {
    const finish = action.finish;
    let result = "awaiting finish receipt; not a runtime status";
    let tone = "warn";
    if (finish) {
      result = `reported action exit ${finish.exit_code}`;
      if (finish.exit_code !== 0) tone = "bad";
      else if (finish.local_http === true && finish.network_routes === true) tone = "ok";
    }
    return `<tr><td>${esc(action.environment)} · ${esc(action.scope)}</td><td class="bk-${tone}">${esc(result)}</td>
      <td>${esc(action.reason)}<div class="sub">${esc(action.command)}</div></td>
      <td>${esc(action.actor)} · ${esc(action.source)}<div class="sub">${timeText(action.started_at)}</div></td>
      <td>LAN: ${esc(observation(finish?.local_http))}<br>Required routes: ${esc(observation(finish?.network_routes))}
        <div class="sub">${esc(finish?.detail || "")}</div></td><td class="mono">${esc(action.expected_commit?.slice(0, 10) || MISSING)}</td></tr>`;
  }).join("");
  return `<section class="bk-section"><h3>Standalone recovery journal <span class="sub">${journal.actions.length}</span></h3>
    <p class="sub">Operator/script receipts, not Factory runs or deployments. Script route probes are not declared health samples or SLA evidence. Installed commit is reported release metadata.</p>
    <div class="bk-scroll"><table><thead><tr><th>Environment</th><th>Receipt outcome</th><th>Action</th><th>Actor/source</th><th>Script observations</th><th>Installed metadata</th></tr></thead><tbody>${rows}</tbody></table></div>
    ${journal.findings.map(finding => `<p class="bk-warn">${esc(finding)}</p>`).join("")}</section>`;
}

export function samplesHTML() {
  const detail = sampleDetail;
  if (!detail || detail.scope !== state.scope) return "";
  let body;
  if (detail.loading) body = `<p role="status">Loading stored samples…</p>`;
  else if (detail.error) body = `<p class="bk-bad" role="status">${esc(detail.error)}</p>`;
  else {
    const rows = detail.page.samples.map(sample => {
      let outcome = "passed";
      let tone = "ok";
      if (sample.slow) { outcome = "slow"; tone = "warn"; }
      if (!sample.ok) { outcome = "failed"; tone = "bad"; }
      return `<tr><td>${timeText(sample.at)}</td><td class="bk-${tone}">${outcome}</td>
        <td>${esc(String(sample.latency_ms))}ms</td><td>${esc(sample.detail || MISSING)}</td></tr>`;
    }).join("");
    const older = detail.page.next_before ? `<button type="button" class="btn" data-samples-older>Older samples</button>` : "";
    body = `<p class="sub">${timeText(detail.selection.from)} — ${timeText(detail.selection.to)} · newest recorded first · ${detail.page.samples.length} samples</p>
      <div class="bk-scroll"><table><thead><tr><th>Time</th><th>Answer</th><th>Latency</th><th>Detail</th></tr></thead><tbody>${rows}</tbody></table></div>${older}`;
    if (!detail.page.samples.length) body = `<p>No stored samples in this window.</p>`;
  }
  return `<div class="sys-sample-detail">${body}</div>`;
}

function strip(check, card) {
  const cells = (check.strip || []).map(b => {
    const tone = bucketTone(b);
    const incident = bucketHasIncident(b, check, card.incidents);
    const result = b.ok || b.failed ? `${b.ok} ok (${b.slow || 0} slow), ${b.failed} failed` : "no checks";
    const title = `${formatTime(b.start)} · ${result}${incident ? " · incident" : ""} · view samples`;
    return `<button type="button" class="sys-slot" data-tone="${tone}" data-incident="${incident}" data-samples-environment="${esc(card.name)}" data-check="${esc(check.name)}" data-start="${esc(b.start)}" title="${esc(title)}" aria-label="${esc(title)}"></button>`;
  }).join("");
  const label = `${check.name}: the last 24 hours in half-hour slots; select a slot to view samples`;
  return `<div class="sys-strip" role="group" aria-label="${esc(label)}">${cells}</div>`;
}

function checks(card, now) {
  if (!card.checks.length) {
    return card.declared
      ? `<p class="sys-none">No checks declared: nothing says whether it is up.</p>`
      : `<p class="sys-none">Not declared in any scope's config: a deployment named it, so it has no checks or SLO.</p>`;
  }
  return `<div class="sys-checks">${card.checks.map(c => `
    <div class="sys-check">
      <div class="sys-check-head">
        <span class="sys-dot" data-tone="${c.last ? (c.last.ok ? (c.last.slow ? "warn" : "ok") : "bad") : "none"}"></span>
        <span class="sys-check-name">${esc(c.name)}</span>
        <span class="tag">${esc(c.kind)}</span>
        <span class="sub mono" title="${esc(c.target)}">${esc(c.target)}</span>
      </div>
      ${strip(c, card)}
      <div class="sub">${esc(lastCheckText(c, now))} · every ${esc(String(c.every_seconds))}s${c.slow_after_ms ? ` · slow above ${esc(String(c.slow_after_ms))}ms` : ""}</div>
      <button type="button" class="link-btn sys-samples-link" data-samples-environment="${esc(card.name)}" data-check="${esc(c.name)}">View latest samples</button>
    </div>`).join("")}</div>`;
}

function incidentList(card, now) {
  if (!card.incidents.length) return `<p class="sub">No incident in the SLO window.</p>`;
  return `<ul class="sys-incidents">${card.incidents.map(i =>
    `<li class="${i.ended_at ? "" : "bk-bad"}">${esc(incidentText(i, now))}</li>`).join("")}</ul>`;
}

function incidents(card) {
  if (!card.incidents.length) return "";
  const open = card.incidents.filter(i => !i.ended_at).length;
  const label = `${card.incidents.length} incident${card.incidents.length === 1 ? "" : "s"}${open ? `, ${open} open` : ""}`;
  return `<p>${layerLink(["incidents", card.name], label, { cls: open ? "bk-bad" : "" })}</p>`;
}

function serverDetails(c, now) {
  const scan = serverScan(c, state.environments.scans, now);
  const pages = c.pages_deployment;
  const deployment = pages ? `${formatTime(pages.at)} · ${pages.sha.slice(0, 7)}` : MISSING;
  return [
    c.url?.startsWith("https://") ? fact("Certificate expires", certificateExpiry(c) || MISSING) : "",
    c.github_pages ? fact("Last GitHub Pages deployment", deployment) : "",
    scan ? fact("Last server scan", scan.age) + fact("Updates", scan.updates) + fact("Critical findings", scan.critical) : "",
  ].join("");
}

function card(c, now) {
  const tone = statusTone(c.status);
  const current = c.current
    ? `${releaseText(c.current.release)} · ${fmtAgo(now, c.current.finished_at || c.current.started_at)}`
    : MISSING;
  const running = c.running
    ? `<p class="env-note warn">Deploying ${esc(releaseText(c.running.release))} since ${esc(fmtAgo(now, c.running.started_at))}.</p>`
    : "";
  const link = c.url ? `<a class="sub sys-url" href="${esc(c.url)}" target="_blank" rel="noopener">${esc(c.url)}</a>` : "";
  return `<article class="infra-card sys-card" data-tone="${tone}" aria-labelledby="sys-${esc(c.name)}">
    <header class="infra-card-head">
      <span class="sys-dot" data-tone="${tone}"></span>
      <h3 id="sys-${esc(c.name)}">${esc(c.name)}</h3>
      ${dateBadges({ scope: c.scope, environment: c.name })}
      <span class="tag">${esc(tierLabel(c.tier))}</span>
      ${c.promotes_to ? `<span class="sub">promotes to ${esc(c.promotes_to)}</span>` : ""}
      <span class="sub">${scopeLink(c.scope)}</span>
      ${link}
    </header>
    <p class="sys-status">${stat(tone, statusText(c, now), statusLabel(c.status))}</p>
    ${cardPromotion(c)}
    ${recoveryButton(c)}
    ${running}
    <dl class="infra-facts">
      ${serverDetails(c, now)}
      ${c.current || (!c.github_pages && !c.server_metrics) ? fact("Running", current) : ""}
      ${fact("SLO", sloText(c.slo), c.slo ? null : "none")}
      ${fact("Uptime 24h", fmtPct(c.uptime_24h), uptimeLevel(c.uptime_24h, c.slo))}
      ${fact("Uptime 7d", fmtPct(c.uptime_7d), uptimeLevel(c.uptime_7d, c.slo))}
      ${fact(`Uptime, SLO window (${c.slo ? c.slo.window_days : 28}d)`, fmtPct(c.uptime_window), uptimeLevel(c.uptime_window, c.slo))}
      ${fact("Error budget", budgetText(c.error_budget), budgetLevel(c.error_budget))}
      ${fact("Last check", c.last_check ? fmtAgo(now, c.last_check) : MISSING)}
    </dl>
    ${checks(c, now)}
    ${incidents(c)}
    ${c.current || (!c.github_pages && !c.server_metrics) ? `<p>${layerLink(["delivery", c.name], "Delivery metrics (DORA)")}</p>` : ""}
  </article>`;
}

function deployments(report) {
  const rows = deploymentRows(report);
  if (!rows.length) {
    return `<section class="bk-section"><h3>Deployments</h3><div class="empty">No deployment recorded yet.
      <code>factory deploy start</code> and <code>factory deploy finish</code> record one.</div></section>`;
  }
  const { rows: shown, more } = paged("deployments", rows);
  const body = rows.map((r, at) => `<tr class="${r.standsOut ? "sys-failed" : ""}${at < shown.length ? "" : " over"}">
      <td class="bk-nowrap">${esc(r.environment)}</td>
      <td><button type="button" class="link-btn mono" data-release-scope="${esc(r.scope)}" data-release-commit="${esc(r.commit)}" data-release-deployment="${esc(r.id)}" title="changes and evidence">${esc(r.release)}</button>${r.previous ? `<div class="sub mono">was ${esc(r.previous)}</div>` : ""}</td>
      <td><span class="tag sys-badge" data-tone="${r.tone}">${esc(r.status)}</span>${deploymentMirrorHTML(report.deployment_mirrors?.[r.id])}</td>
      <td class="bk-nowrap">${esc(r.duration)}</td>
      <td>${esc(r.who)}</td>
      <td class="bk-nowrap">${timeText(report.deployments[at].started_at)}</td>
      <td class="bk-${r.verification.level}">${esc(r.verification.text)}${r.reason ? `<div class="sub">${esc(r.reason)}</div>` : ""}</td>
    </tr>`).join("");
  return `<section class="bk-section"><h3>Deployments <span class="sub">running first, then newest</span></h3>
    ${filterField("deployments", rows.length)}<div class="bk-scroll"><table>
      <thead><tr><th>Environment</th><th>Release</th><th>Status</th><th>Duration</th><th>Who</th><th>Started</th><th>Verification</th></tr></thead>
      <tbody>${body}</tbody>
    </table></div>${more}</section>`;
}

const publishingMirrors = new Set();
let mirrorNotice = null;

function deploymentMirrorHTML(offer) {
  if (!offer) return "";
  const { plan, receipt } = offer;
  const current = receipt?.phase === "published" && receipt.plan.approval === plan.approval;
  const link = `https://github.com/${plan.repository}/deployments`;
  const status = current ? "Published" : "Awaiting explicit approval";
  const pending = publishingMirrors.has(plan.deployment);
  const disabled = pending ? " disabled" : "";
  let review = "";
  if (!current) review = `<button type="button" class="btn" data-deployment-publish="${esc(plan.deployment)}"${disabled}>Review mirror plan</button>`;
  const error = receipt?.error ? `<p class="bk-bad">${esc(receipt.error)}</p>` : "";
  return `<div class="sub">GitHub: <a href="${esc(link)}" target="_blank" rel="noopener">${esc(plan.repository)}</a> · ${status}
    ${error}${review}</div>`;
}

export async function publishDeployment(id, approval) {
  if (publishingMirrors.has(id)) return;
  const scope = state.scope;
  publishingMirrors.add(id);
  try {
    const { receipt } = await api(`/api/deployments/${encodeURIComponent(id)}/publish`, {
      method: "POST", body: JSON.stringify({ approval }),
    });
    mirrorNotice = { scope, message: receipt.error || `GitHub mirror ${receipt.phase}` };
  } catch (error) { mirrorNotice = { scope, message: error.message }; }
  finally {
    publishingMirrors.delete(id);
    if (state.scope === scope) await refreshEnvironments();
  }
}

function mirrorApprovalModal(id) {
  const offer = state.environments?.deployment_mirrors?.[id];
  if (!offer) return;
  const plan = structuredClone(offer.plan);
  dropModal();
  scrim(`<header><h2>Approve GitHub deployment mirror</h2><button class="x" id="sys-mirror-close">×</button></header>
    <div class="body"><p>Publish <code>${esc(plan.commit)}</code> to <strong>${esc(plan.repository)}</strong>, environment ${esc(plan.environment)},
      reported status ${esc(plan.state)}; recorded verification: ${esc(plan.verified == null ? "unknown/not recorded" : String(plan.verified))}.</p>
    <p>This creates GitHub deployment events with task <code>factory:mirror</code>. Repository integrations may react to those events. Check their automation before approving. Factory does not build, deploy, merge or automatically inactivate other GitHub deployments.</p>
    <form id="sys-mirror-form"><button type="submit" class="btn primary">Approve this exact outbound write</button></form></div>`);
  $("sys-mirror-close").onclick = closeModal;
  $("sys-mirror-form").onsubmit = event => {
    event.preventDefault(); closeModal(); void publishDeployment(id, plan.approval);
  };
}

function releases(report) {
  const rows = releaseRows(report);
  if (!rows.length) return "";
  const { rows: shown, more } = paged("releases", rows);
  const body = rows.map((r, index) => `<tr${index < shown.length ? "" : ' class="over"'}>
      <td class="mono"><button type="button" class="link-btn" data-release-scope="${esc(r.scope)}" data-release-commit="${esc(r.fullCommit)}" title="changes and evidence">${esc(r.fullCommit.slice(0, 10))}</button>${r.dirty ? ` <span class="tag warn">dirty</span>` : ""}</td>
      <td>${r.name ? esc(r.name) : `<span class="infra-missing">${MISSING}</span>`}</td>
      <td>${scopeLink(r.scope)}</td>
      <td class="bk-nowrap">${timeText(report.releases[index].first_seen)}</td>
      <td>${r.runningOn.length ? r.runningOn.map(e => `<span class="tag sys-badge" data-tone="ok">${esc(e)}</span>`).join(" ") : `<span class="sub">not running anywhere</span>`}</td>
      <td class="bk-nowrap">${r.deployments}${r.failed ? ` <span class="bk-bad">(${r.failed} failed)</span>` : ""}</td>
      <td>${esc(r.effectiveness)}</td>
      <td>${promotionChoices(report, report.releases[index]).map(promotionButton).join(" ")}</td>
    </tr>`).join("");
  return `<section class="bk-section"><h3>Releases <span class="sub">newest first</span></h3>
    ${filterField("releases", rows.length)}<div class="bk-scroll"><table>
      <thead><tr><th>Commit</th><th>Version</th><th>Scope</th><th>First seen</th><th>Running on</th><th>Deployments</th><th>Change failures (28d)</th><th>Promote</th></tr></thead>
      <tbody>${body}</tbody>
    </table></div>${more}</section>`;
}

function empty() {
  return `<article class="infra-card infra-empty">
    <header class="infra-card-head"><h3>No environments declared</h3></header>
    <p class="infra-hint">An environment is where a scope's own system runs — staging, production, a review
      environment. Declare them in the scope's <code>.factory/config.yaml</code> and restart the daemon; Factory then
      runs their health checks, and every deployment recorded against them shows up here:</p>
    ${disclose("sys-snippet", "Show the config block", `<pre class="infra-snippet"><code>${esc(CONFIG_SNIPPET)}</code></pre>`)}
  </article>`;
}

// ------------------------------------------------------------------ the view

export const environmentTabs = pageTabs(["environments", "web", "funnel", "deployments", "releases", "effectiveness", "recovery"], "Operations");

/// The evidence behind one deployment or release, over the page.
const releaseOverlay = pageDetail("release", "Release evidence", async ([scope, commit, deployment], pane, view) => {
  const key = `${scope}/${commit}/${deployment || ""}`;
  if (!state.environments) {
    await loadEnvironments();
    renderEnvironments();
    return;
  }
  view.head(esc(commit.slice(0, 10)), scopeLink(scope));
  if (pane.dataset.key !== key) {
    pane.dataset.key = key;
    releaseDetail = null;
    await loadReleaseDetail(scope, commit, deployment || null);
  }
  pane.innerHTML = releaseDetail?.key === key ? releaseDetailHTML() : `<p class="empty">No release of this commit is recorded here.</p>`;
});

/// One environment's four delivery keys.
pageDetail("delivery", "Delivery metrics", async ([environment], pane, view) => {
  if (!state.environments) {
    await loadEnvironments();
    renderEnvironments();
    return;
  }
  const found = state.environments.environments.find(card => card.name === environment);
  view.head(esc(environment), "DORA keys");
  pane.innerHTML = found
    ? `<dl class="infra-facts sys-dora" aria-label="DORA keys">${doraRows(found.dora).map(r => fact(r.label, r.value)).join("")}</dl>`
    : `<p class="empty">No environment of this name is here.</p>`;
});

/// One environment's trouble: its incidents, or a check's stored samples.
const healthOverlay = pageDetail("incidents", "Health", async ([environment, check, start], pane, view) => {
  if (!state.environments) {
    await loadEnvironments();
    renderEnvironments();
    return;
  }
  const found = state.environments.environments.find(card => card.name === environment);
  view.head(esc(environment), esc(check ? `check ${check} · health samples` : "incidents in the SLO window"));
  if (!found) {
    pane.innerHTML = `<p class="empty">No environment of this name is here.</p>`;
    return;
  }
  pane.onclick = handle;
  if (!check) {
    pane.innerHTML = incidentList(found, state.environments.generated_at);
    return;
  }
  const key = `${environment}/${check}/${start || ""}`;
  if (pane.dataset.key !== key) {
    pane.dataset.key = key;
    sampleDetail = null;
    await loadEnvironmentSamples(environment, check, start || null);
  }
  pane.innerHTML = samplesHTML();
});

export function renderEnvironments() {
  const unavailable = $("environments-unavailable");
  if (unavailable) unavailable.hidden = !state.environmentsUnavailable;
  const failed = $("environments-error");
  if (failed) {
    failed.textContent = state.environmentsError || "";
    failed.hidden = !state.environmentsError;
  }
  const stamp = $("environments-generated");
  const report = state.environments;
  if (stamp) stamp.textContent = report ? `as of ${formatTime(report.generated_at)}` : "";
  const page = $("environments");
  if (!page) return;
  const web = $("web-analysis");
  if (web) web.hidden = !report;
  const funnel = $("funnel");
  if (funnel) funnel.hidden = !report;
  if (!report) {
    page.innerHTML = "";
    page.hidden = true;
    return;
  }
  page.hidden = false;
  const now = report.generated_at;
  const summary = serverSummary(report.environments, report.scans, now);
  const attention = summary.attention.length ? esc(summary.attention.join(", ")) : "None";
  const cards = report.environments.length
    ? `<p class="env-note ${summary.attention.length ? "warn" : ""}"><strong>${summary.up} of ${report.environments.length} up</strong> · ${summary.down} down · ${summary.unknown} unknown · Needs attention: ${attention}</p>
      <div class="sys-cards">${report.environments.map(c => card(c, now)).join("")}</div>`
    : empty();
  const mirrorMessage = mirrorNotice?.scope === state.scope ? `<p role="status">${esc(mirrorNotice.message)}</p>` : "";
  const panes = {
    environments: cards,
    deployments: deployments(report),
    releases: releases(report),
    effectiveness: effectivenessHTML(report),
    recovery: recoveriesHTML(report) + scriptRecoveryHTML(report),
  };
  page.innerHTML = [promotionNoticeHTML(), mirrorMessage, `<div id="sys-tabs"></div>`,
    ...Object.entries(panes).map(([id, html]) => `<div id="sys-pane-${id}">${html}</div>`)].join("");
  const pane = (id) => page.querySelector?.(`#sys-pane-${id}`);
  const needsAttention = summary.attention.length;
  const tab = (id, label, more = {}) => (panes[id] ? [{ id, label, ...more, els: [pane(id)] }] : []);
  environmentTabs.apply(page.querySelector?.("#sys-tabs"), [
    ...tab("environments", "Server status", { count: needsAttention || undefined, dot: needsAttention > 0 }),
    { id: "web", label: "Web analysis", els: [$("web-analysis")] },
    { id: "funnel", label: "Funnel", els: [$("funnel")] },
    ...tab("deployments", "Deployments", { dot: report.environments.some(c => c.running) }),
    ...tab("releases", "Releases"),
    ...tab("effectiveness", "Effectiveness"),
    ...tab("recovery", "Recovery"),
  ]);
  applyFilters(page);
  releaseOverlay.render();
  healthOverlay.render();
}

/// The buttons the page draws, and the overlay's "Older samples".
function handle(event) {
  const actions = [
    ["[data-environment-promote]", button => { void promoteEnvironment(button.dataset.environmentPromote, button.dataset.deployment); }],
    ["[data-environment-recover]", button => recoveryModal(button.dataset.environmentRecover)],
    ["[data-deployment-publish]", button => mirrorApprovalModal(button.dataset.deploymentPublish)],
    ["[data-samples-environment]", button => healthOverlay.show(button.dataset.samplesEnvironment, button.dataset.check, button.dataset.start || null)],
    ["[data-samples-older]", () => {
      if (sampleDetail?.page?.next_before) void loadEnvironmentSamples(sampleDetail.selection.environment, sampleDetail.selection.check, null, sampleDetail.page.next_before);
    }],
    ["[data-release-commit]", button => releaseOverlay.show(button.dataset.releaseScope, button.dataset.releaseCommit, button.dataset.releaseDeployment || null)],
  ];
  for (const [selector, action] of actions) {
    const button = event.target.closest?.(selector);
    if (!button || button.disabled) continue;
    action(button);
    return;
  }
}

export function wireEnvironments() {
  const refresh = $("environments-refresh");
  if (refresh) refresh.onclick = () => { void refreshEnvironments(); };
  const page = $("environments");
  if (!page) return;
  page.onclick = handle;
  if (page.addEventListener) {
    onMore(page, renderEnvironments);
    // Its data is only asked for while somebody looks at it.
    page.addEventListener("ui-tab", event => {
      if (event.detail === "web") void loadWebAnalysis();
      if (event.detail === "funnel") void loadFunnel();
    });
  }
  wireWebAnalysis();
  wireFunnel();
}
