//! L1 Doctor: the installed Factory binaries against the newest scanned
//! Factory build. The daemon owns the current/behind/missing verdict.

import { $, api, esc, state } from "./core.js";
import { onMore, pageTabs, paged, shortId, timeText } from "./ui.js";
import { disclose, stat } from "./infra-model.js";
import { scanLabel, shapeFindings } from "./dependencies-model.js";
import { findingCard } from "./dependency-finding.js";
import {
  doctorFailure,
  findingSummary,
  gatewaySummary,
  identityText,
  imageFailureSummary,
  scanAge,
  statusSummary,
} from "./doctor-model.js";

export async function loadDoctor() {
  const button = $("doctor-refresh");
  if (button) button.disabled = true;
  try {
    state.doctor = (await api("/api/doctor")).report;
    state.doctorError = null;
    state.doctorUnavailable = false;
  } catch (error) {
    state.doctor = null;
    state.doctorUnavailable = doctorFailure(error) === "unavailable";
    state.doctorError = state.doctorUnavailable ? null : error.message;
  } finally {
    if (button) button.disabled = false;
  }
}

/// One build's evidence, a row of the evidence card.
function evidenceRow(title, document, now) {
  if (!document) return `<div class="doctor-row">
    <h4>${esc(title)}</h4>${stat("bad", "missing")}
    <p class="sub">No ${esc(title.toLowerCase())} SBOM has been attached for the factory scope.</p>
  </div>`;
  const scan = document.sbom;
  return `<div class="doctor-row">
    <h4>${esc(title)}</h4><span class="tag">${esc(document.state)}</span>
    <div class="doctor-identity">${esc(identityText(document))}</div>
    <div class="sub">${esc(scanAge(now, document))}</div>
    ${disclose(`doctor:${title}`, "Scan details", `<div class="sub">${esc(scanLabel(scan))}</div>
      <div class="sub">run ${shortId(scan.attachment.run_id)} · CycloneDX ${esc(scan.attachment.spec_version)}</div>`)}
  </div>`;
}

/// The OpenShell gateways sandboxed agents use (#234). Absent when no agent
/// declares `sandbox: openshell`.
function gatewayCard(row) {
  const g = gatewaySummary(row);
  const lines = [g.facts, g.started].filter(Boolean).map((text) => '<div class="sub">' + esc(text) + "</div>");
  if (g.detail) lines.push('<p class="infra-hint">' + esc(g.detail) + "</p>");
  return `<article class="infra-card doctor-evidence" data-level="${esc(g.level)}">
      <header class="infra-card-head"><h3>OpenShell gateway ${esc(g.name)}</h3>${stat(g.level, g.label)}</header>
      ${lines.join("")}
    </article>`;
}

function gatewaySection(rows) {
  if (!rows?.length) return "";
  const cards = rows.map(gatewayCard).join("");
  return `<section class="doctor-evidence-grid">${cards}</section>`;
}

function imageFailureSection(rows) {
  if (!rows?.length) return "";
  return `<section class="doctor-evidence-grid">${rows.map((row) => {
    const failure = imageFailureSummary(row);
    return `<article class="infra-card doctor-evidence" data-level="warn">
      <header class="infra-card-head"><h3>OpenShell image ${esc(failure.name)}</h3>${stat("warn", "stale image")}</header>
      <p class="infra-hint">Current image ${esc(failure.key)} failed to build: ${esc(failure.reason)}</p>
      <div class="sub">Failed ${timeText(failure.since)} · selected older image <code>${esc(failure.image)}</code></div>
      ${failure.command ? `<p class="infra-hint">Rebuild with <code>${esc(failure.command)}</code></p>` : ""}
    </article>`;
  }).join("")}</section>`;
}

export const doctorTabs = pageTabs(["factory", "gateway", "findings"], "Doctor");

export function renderDoctor() {
  const unavailable = $("doctor-unavailable");
  if (unavailable) unavailable.hidden = !state.doctorUnavailable;
  const error = $("doctor-error");
  if (error) {
    error.textContent = state.doctorError || "";
    error.hidden = !state.doctorError;
  }
  const page = $("doctor");
  if (!page) return;
  const report = state.doctor;
  page.hidden = !report;
  if (!report) {
    page.innerHTML = "";
    doctorTabs.apply($("doctor-tabs"), []);
    return;
  }
  const status = statusSummary(report.status);
  const findings = shapeFindings(report.findings);
  const counts = findingSummary(findings);
  const { rows: shown, more } = paged("doctor-findings", findings, 10);
  const gateway = gatewaySection(report.openshell) + imageFailureSection(report.openshell_image_failures);
  page.innerHTML = `<div id="doctor-pane-factory"><section class="infra-card doctor-hero" data-level="${esc(status.level)}">
      <header class="infra-card-head">${stat(status.level, status.label)}<span class="sub">Factory dependencies</span></header>
      <p class="infra-hint">${esc(status.detail)}</p>
      <div class="doctor-evidence-card">
        ${evidenceRow("Newest build", report.built, report.now)}
        ${evidenceRow("Installed binaries", report.running, report.now)}
      </div>
    </section></div>
    ${gateway ? `<div id="doctor-pane-gateway">${gateway}</div>` : ""}
    <div id="doctor-pane-findings"><section class="doctor-findings">
      <h3>Running findings <span class="sub">${counts.open} open · ${counts.assessed} assessed · ${counts.total} total</span></h3>
      ${findings.length ? `<div class="doctor-finding-list">${shown.map((f) => findingCard(f)).join("")}</div>${more}`
        : `<div class="empty">No findings in the newest running scan.</div>`}
    </section></div>`;
  const pane = (id) => page.querySelector?.(`#doctor-pane-${id}`);
  const stale = report.openshell_image_failures?.length || 0;
  doctorTabs.apply($("doctor-tabs"), [
    { id: "factory", label: "Factory", dot: status.level !== "ok", els: [pane("factory")] },
    ...(gateway ? [{ id: "gateway", label: "Gateway", dot: stale > 0 || report.openshell?.some((g) => gatewaySummary(g).level !== "ok"), els: [pane("gateway")] }] : []),
    { id: "findings", label: "Findings", count: counts.open, dot: counts.open > 0, els: [pane("findings")] },
  ]);
}

export async function refreshDoctor() {
  await loadDoctor();
  renderDoctor();
}

export function wireDoctor() {
  $("doctor-refresh").onclick = refreshDoctor;
  const page = $("doctor");
  if (page?.addEventListener) onMore(page, renderDoctor);
}
