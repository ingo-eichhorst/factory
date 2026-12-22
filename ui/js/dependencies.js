//! L2 Environment, Dependencies: one selected scope's newest SBOM per
//! lifecycle, derived findings, and declared services.

import { $, api, esc, state } from "./core.js";
import { routeHref, writeHash } from "./scopes.js";
import { pageDetail } from "./detail.js";
import { onMore, pageTabs, paged, scopeLink, setHtml, shortId, timeText } from "./ui.js";
import { stat } from "./infra-model.js";
import { findingCard, findingRow } from "./dependency-finding.js";
import { observedCell, evidenceCards } from "./service-observations-model.js";
import {
  credentialState,
  findingCounts,
  scanLabel,
  serviceTarget,
  shapeFindings,
  visibleDocuments,
  visibleFindings,
} from "./dependencies-model.js";

export const dependencyTabs = pageTabs(["documents", "findings", "services", "enforcement"], "Dependencies");

/// A finding over the page, from a list on any tab or a link.
const findingOverlay = pageDetail("evidence", "Finding", async ([scope, id, ref], pane, view) => {
  if (state.dependencies === null && !state.dependenciesError) await loadDependencies();
  let report = state.dependencies;
  if (!report || state.scope !== scope) {
    try { report = (await api(`/api/dependencies?scope=${encodeURIComponent(scope)}`)).report; } catch { report = null; }
  }
  const finding = shapeFindings(visibleFindings(report?.findings, scope)).find((f) => f.id === id && f.affected.bom_ref === ref);
  view.head(esc(id), scopeLink(scope));
  setHtml(pane, finding ? findingCard(finding, { open: true }) : `<p class="empty">${report ? "This finding is no longer reported." : "The dependencies could not be read."}</p>`);
});

/// What each scope has, for the prompt shown when none is selected. Read once
/// per visit; `null` for a scope whose answer could not be read.
let overview = new Map();

async function loadOverview() {
  const names = (state.scopes || []).map((s) => s.name);
  const answers = await Promise.all(names.map(async (name) => {
    try {
      const { report } = await api(`/api/dependencies?scope=${encodeURIComponent(name)}`);
      return [name, report];
    } catch { return [name, null]; }
  }));
  overview = new Map(answers);
}

/// The scopes split into those with something to show and the rest. A scope
/// that could not be read is in neither: its data is unknown, not absent.
export function pickScopes(entries) {
  const out = { withData: [], empty: [], unread: [] };
  for (const [name, report] of entries) {
    if (!report) { out.unread.push(name); continue; }
    const parts = [
      [visibleDocuments(report.documents, name).length, "SBOM document"],
      [visibleFindings(report.findings, name).length, "finding"],
      [(report.services || []).length, "service"],
    ].filter(([n]) => n).map(([n, word]) => `${n} ${word}${n === 1 ? "" : "s"}`);
    if (parts.length) out.withData.push({ name, has: parts.join(" · ") });
    else out.empty.push(name);
  }
  return out;
}

function pickMarkup() {
  if (!overview.size) return `<p class="sub">Looking for scopes with dependency data…</p>`;
  const { withData, empty, unread } = pickScopes(overview);
  const links = withData.map(({ name, has }) =>
    `<li><a href="${esc(routeHref(name, "dependencies"))}">${esc(name)}</a><span class="sub">${esc(has)}</span></li>`).join("");
  return `<h3>Pick a scope</h3>
    <p class="sub">Dependencies are deliberately scoped to one product.</p>
    ${links ? `<ul>${links}</ul>` : `<p>No scope has an SBOM, a finding or a declared service yet.</p>`}
    ${empty.length ? `<p class="sub">Nothing recorded: ${empty.map(scopeLink).join(", ")}</p>` : ""}
    ${unread.length ? `<p class="sub">Could not be read: ${unread.map(scopeLink).join(", ")}</p>` : ""}`;
}

function documentCard(row) {
  const scan = row.sbom;
  const vulnerability = row.vulnerabilities;
  return `<article class="dep-doc">
    <div><strong>${esc(scan.attachment.filename)}</strong> <span class="tag">${esc(row.state)}</span></div>
    <div class="sub">${esc([scan.tool, scan.tool_version].filter(Boolean).join(" "))} · attempt ${esc(scan.attachment.attempt)} · ${timeText(scan.scan_time || scan.attachment.attached_at)}</div>
    <div class="sub">run ${shortId(scan.attachment.run_id)} · CycloneDX ${esc(scan.attachment.spec_version)}</div>
    <div>${vulnerability
      ? `findings <code>${esc(vulnerability.attachment.filename)}</code>`
      : `<span class="sub">no vulnerability document attached by this scan</span>`}</div>
  </article>`;
}

function credentialCell(name, credential) {
  if (!name) return "—";
  const tone = credential === "present" ? "warn" : "none";
  return `<code>${esc(name)}</code> ${stat(tone, credential)}`;
}

function serviceRow(row, evidence) {
  const credential = credentialState(row);
  const scope = (row.agents || []).length ? row.agents.join(", ") : "every declared agent";
  const access = [row.effects, row.direction].filter(Boolean).join(" / ") || "—";
  const focused = state.dependenciesFocus === row.name;
  return `<tr id="dependency-service-${esc(row.name)}"${focused ? ' class="focus"' : ""}>
    <td><strong>${esc(row.name)}</strong><div class="sub">${esc(scope)}</div></td>
    <td>${esc(row.transport)}</td>
    <td><code>${esc(serviceTarget(row))}</code></td>
    <td>${esc(access)}</td>
    <td>${(row.data || []).map((d) => `<span class="tag">${esc(d)}</span>`).join(" ") || "—"}</td>
    <td>${credentialCell(row.credential, credential)}</td>
    <td>${observedCell(row, evidence)}</td>
  </tr>`;
}

export function renderDependencies() {
  if (state.dependenciesSegment) {
    dependencyTabs.open(state.dependenciesSegment);
    state.dependenciesSegment = null;
    writeHash(true);
  }
  const note = $("dependencies-note");
  const error = $("dependencies-error");
  const selected = state.scope;
  // Without a scope there is nothing to head: one prompt, no empty sections.
  const pick = $("dependencies-pick");
  pick.hidden = !!selected;
  $("dependencies-panes").hidden = !selected;
  if (!selected) {
    note.textContent = "";
    $("dependencies-counts").textContent = "";
    error.hidden = true;
    pick.innerHTML = pickMarkup();
    return;
  }
  note.textContent = "";
  error.textContent = state.dependenciesError || "";
  error.hidden = !state.dependenciesError;
  const report = state.dependenciesError ? null : state.dependencies;

  const documents = visibleDocuments(report?.documents, selected);
  $("dependencies-documents").innerHTML = documents.map(documentCard).join("");
  $("no-dependency-documents").hidden = documents.length !== 0 || !!state.dependenciesError;

  const findings = shapeFindings(visibleFindings(report?.findings, selected));
  const counts = findingCounts(findings);
  $("dependencies-counts").textContent = `${counts.open} open · ${counts.assessed} assessed · ${counts.resolved} resolved · ${counts.stale} stale`;
  const shown = paged("dependency-findings", findings);
  setHtml($("dependencies-findings"), shown.rows.map((f) => findingRow(f, selected)).join("") + shown.more);
  $("no-dependency-findings").hidden = findings.length !== 0 || !!state.dependenciesError;

  const services = report?.services || [];
  $("dependencies-services").innerHTML = services.map((service) => serviceRow(service, report?.service_evidence)).join("");
  $("dependencies-observations").innerHTML = evidenceCards(report?.service_evidence);
  $("no-dependency-services").hidden = services.length !== 0 || !!state.dependenciesError;
  dependencyTabs.apply($("dependencies-tabs"), [
    { id: "documents", label: "Documents", count: documents.length, els: [$("dependencies-pane-documents")] },
    { id: "findings", label: "Findings", count: findings.length, dot: counts.open > 0, els: [$("dependencies-pane-findings")] },
    { id: "services", label: "Services", count: services.length, els: [$("dependencies-pane-services")] },
    { id: "enforcement", label: "Enforcement", els: [$("dependencies-pane-enforcement")] },
  ]);
  findingOverlay.render();
  // A link that named one service (`#333`'s Metrics tab) lands on its row,
  // once: the highlight lasts until the next redraw, not every later visit.
  if (state.dependenciesFocus) {
    const row = document.getElementById(`dependency-service-${state.dependenciesFocus}`);
    if (row) {
      row.scrollIntoView({ block: "center" });
      state.dependenciesFocus = null;
    }
  }
}

export async function loadDependencies() {
  if (!state.scope) {
    state.dependencies = null;
    state.dependenciesError = null;
    renderDependencies();
    await loadOverview();
    if (!state.scope) renderDependencies();
    return;
  }
  const refresh = $("dependencies-refresh");
  if (refresh) refresh.disabled = true;
  try {
    const answer = await api(`/api/dependencies?scope=${encodeURIComponent(state.scope)}`);
    state.dependencies = answer.report;
    state.dependenciesError = null;
  } catch (error) {
    state.dependencies = null;
    state.dependenciesError = error.message;
  } finally {
    if (refresh) refresh.disabled = false;
  }
  renderDependencies();
}

export function wireDependencies() {
  $("dependencies-refresh").onclick = loadDependencies;
  onMore($("dependencies-findings"), renderDependencies);
}
