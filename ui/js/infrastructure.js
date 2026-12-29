//! L1 Infrastructure: what everything runs on. One answer from
//! `/api/infrastructure`, drawn as a dependency picture read from the bottom
//! up -- the host, the daemon standing on it, and above that the AI accounts
//! the agents' harnesses pay through, with the agents that depend on each.
//!
//! Accounts are declared in the root config and never discovered: the daemon
//! opens no credential file to draw this page, and neither does the page. A
//! key's environment variable is shown by name; its value is never read.
//!
//! Every formatter lives in `infra-model.js`, which the Node tests import; this
//! file only puts their answers on screen.

import { $, api, esc, state } from "./core.js";
import { enter } from "./login-form.js";
import { inScope } from "./scopes.js";
import { agentLink, confirmDialog, findDeclared, pageTabs, scopeLink, taskLink, timeText, toast } from "./ui.js";
import { instancesOf } from "./agents-model.js";
import {
  MISSING,
  PROVIDERS_SNIPPET,
  disclose,
  stat,
  codexModelRows,
  codexVerdictLabel,
  daemonUptime,
  diskLevel,
  diskPercent,
  fact,
  fmtBytes,
  fmtInterfaces,
  fmtLoad,
  fmtRuntime,
  fmtUptime,
  groupAgentsByScope,
  harnessDetail,
  harnessStateLabel,
  infraFailure,
  isEmptyProviders,
  kindBadge,
  providerWindowView,
  sortHarnesses,
  visibleAgents,
} from "./infra-model.js";

// ------------------------------------------------------------------ fetching

/// Sets `state.infrastructure`, or `state.infrastructureError` with
/// `state.infrastructureUnavailable` saying whether the failure was only a
/// daemon too old to serve the endpoint. Renders nothing -- app.js does, in
/// `refreshInfrastructure`, the same split `loadEnvironment` keeps.
export async function loadInfrastructure() {
  const button = $("infrastructure-refresh");
  if (button) button.disabled = true;
  try {
    [state.infrastructure, state.login] = await Promise.all([
      api("/api/infrastructure"),
      api("/api/login").then((data) => data.login, () => null),
    ]);
    state.infrastructureError = null;
    state.infrastructureUnavailable = false;
  } catch (error) {
    state.infrastructure = null;
    state.infrastructureUnavailable = infraFailure(error) === "unavailable";
    state.infrastructureError = state.infrastructureUnavailable ? null : error.message;
  } finally {
    if (button) button.disabled = false;
  }
}

// ------------------------------------------------------------------ pieces

function row(label, value, mono) {
  const v = value === MISSING ? `<span class="infra-missing">${MISSING}</span>` : esc(value);
  return `<div class="infra-fact"><dt>${esc(label)}</dt><dd${mono ? ' class="mono"' : ""}>${v}</dd></div>`;
}

function diskBar(disk) {
  const pct = diskPercent(disk);
  if (pct === null) return row("Disk", MISSING);
  const used = fmtBytes(disk.total_bytes - disk.free_bytes);
  const total = fmtBytes(disk.total_bytes);
  const free = fmtBytes(disk.free_bytes);
  return `<div class="infra-fact infra-disk"><dt>Disk${disk.mount ? ` <code>${esc(disk.mount)}</code>` : ""}</dt>
    <dd>
      <div class="infra-meter" role="meter" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${pct}"
        aria-label="Disk ${pct}% used">
        <div class="infra-meter-fill" data-level="${diskLevel(pct)}" style="width:${pct}%"></div>
      </div>
      <div class="sub">${esc(used)} of ${esc(total)} used · ${esc(free)} free · ${pct}%</div>
    </dd>
  </div>`;
}

function hostCard(host) {
  const h = host || {};
  const title = h.hostname || "This machine";
  return `<article class="infra-card infra-host" aria-labelledby="infra-host-name">
    <header class="infra-card-head">
      <h3 id="infra-host-name">${esc(title)}</h3>
      <span class="tag">host</span>
    </header>
    <dl class="infra-facts">
      ${row("Chip", fact(h.chip))}
      ${row("Cores", fact(h.cores))}
      ${row("Memory", fmtBytes(h.memory_bytes))}
      ${row("Uptime", fmtUptime(h.uptime_seconds))}
      ${row("Load 1 · 5 · 15m", fmtLoad(h.load), true)}
      ${diskBar(h.disk)}
    </dl>
    ${disclose("infra-host", "Hardware and system", `<dl class="infra-facts">${row("Model", fact(h.model))}${row("OS", fact(h.os))}${row("Arch", fact(h.arch))}</dl>`)}
  </article>`;
}

function daemonCard(daemon) {
  const d = daemon || {};
  const store = d.store || null;
  const storeText = store
    ? [fact(store.kind), fact(store.path), fmtBytes(store.size_bytes)].join(" · ")
    : MISSING;
  return `<article class="infra-card infra-daemon" aria-labelledby="infra-daemon-name">
    <header class="infra-card-head">
      <h3 id="infra-daemon-name">factory-daemon</h3>
      <span class="tag">daemon</span>
      ${d.version ? `<span class="sub">v${esc(d.version)}</span>` : ""}
    </header>
    <dl class="infra-facts">
      ${row("PID", fact(d.pid), true)}
      ${row("Uptime", fmtUptime(daemonUptime(d.started_at)))}
      ${row("Runtime", fmtRuntime(daemon))}
    </dl>
    ${disclose("infra-daemon", "Paths and interfaces", `<dl class="infra-facts">${row("Root", fact(d.root), true)}${row("Store", storeText, true)}${row("Socket", fact(d.socket), true)}${row("Interfaces", fmtInterfaces(d.interfaces), true)}</dl>`)}
  </article>`;
}

/// The login of this web interface, and the way out of it.
export function loginCard(login) {
  if (!login) return "";
  const body = login.password_set
    ? `<dl class="infra-facts">
        <div class="infra-fact"><dt>Password set</dt><dd>${timeText(login.password_changed_at, { relative: true })}</dd></div>
        ${row("Open logins", fact(login.sessions))}
        ${login.expires_at ? `<div class="infra-fact"><dt>This one ends</dt><dd>${timeText(login.expires_at)}
          <span class="sub">unless it is used</span></dd></div>` : ""}
      </dl>
      <div class="infra-login-acts">
        <button class="btn" type="button" data-logout="here">Log out</button>
        <button class="btn danger" type="button" data-logout="everywhere">Log out everywhere</button>
      </div>`
    : `<p class="infra-hint">Whoever can use this machine can use this page, and with it every agent's terminal. Set a
        password on the machine: <code>factory login set-password</code></p>`;
  return `<article class="infra-card infra-login"${login.password_set ? "" : ' data-tone="warn"'} aria-labelledby="infra-login-name">
    <header class="infra-card-head">
      <h3 id="infra-login-name">Login</h3>
      <span class="tag${login.password_set ? "" : " warn"}">${login.password_set ? "web interface" : "no password"}</span>
    </header>
    ${body}
  </article>`;
}

async function logOut(where) {
  const everywhere = where === "everywhere";
  if (everywhere && !(await confirmDialog({
    title: "Log out everywhere?",
    body: "Every browser has to log in again, this one too.",
    action: "Log out everywhere",
    danger: true,
  }))) return;
  try {
    await api(everywhere ? "/api/logout-everywhere" : "/api/logout", { method: "POST" });
    enter();
  } catch (error) {
    toast(error.message, "bad");
  }
}

function agentItem(a) {
  const via = a.via === "agent"
    ? ` <span class="tag role" title="the agent's own provider: chose this account">own</span>`
    : "";
  // The account is the declaration's; an instance put on another harness calls
  // that one's.
  const elsewhere = instancesOf(findDeclared(a.scope, a.agent)).filter((i) => i.harness && i.harness !== a.harness)
    .map((i) => ` <span class="sub">#${esc(String(i.instance))} on ${esc(i.harness)}</span>`).join("");
  return `<li>${agentLink(a.scope, a.agent)}
    <span class="sub">${esc(a.harness)}</span>${via}${elsewhere}</li>`;
}

function agentGroups(agents) {
  return groupAgentsByScope(agents).map(g => `<div class="infra-scope">
      <div class="infra-scope-name">${scopeLink(g.scope)}</div>
      <ul>${g.agents.map(agentItem).join("")}</ul>
    </div>`).join("");
}

function providerCard(p) {
  const all = p.agents || [];
  const shown = visibleAgents(all, inScope);
  const kind = kindBadge(p.kind);
  const agents = shown.length
    ? agentGroups(shown)
    : `<div class="idle">${all.length ? "No agent in the selected scope uses it." : "No agent uses it yet."}</div>`;
  const windows = (p.windows || []).map(window => {
    const view = providerWindowView(window);
    const meter = view.percent === null
      ? `<div class="infra-window-empty">unknown</div>`
      : `<div class="infra-meter" role="meter" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${view.percent}" aria-label="${esc(view.name)} ${view.percent}% used"><div class="infra-meter-fill" data-level="${view.percent >= 90 ? "full" : (view.percent >= 75 ? "warn" : "ok")}" style="width:${view.percent}%"></div></div>`;
    return `<div class="infra-window" data-tone="${view.tone}"><div><strong>${esc(view.name)}</strong><span class="sub">${esc(view.detail)}</span></div>${meter}</div>`;
  }).join("");
  const usage = windows || (p.usage_unknown ? `<div class="infra-window" data-tone="unknown"><span class="sub">Usage unknown — ${esc(p.usage_unknown)}</span></div>` : "");
  const active = (p.active_runs || []).length
    ? `<div class="infra-active"><span class="sub">Active now</span><ul>${p.active_runs.map(r => `<li>${scopeLink(r.scope)}/${agentLink(r.scope, r.agent)}${r.instance ? ` · <code>${esc(r.instance)}</code>` : ""}</li>`).join("")}</ul></div>`
    : "";
  return `<article class="infra-card infra-provider" data-kind="${esc(p.kind)}">
    <header class="infra-card-head">
      <h3>${esc(p.name)}</h3>
      <span class="tag infra-kind" data-kind="${esc(p.kind)}">${esc(kind)}</span>
      <span class="sub">${esc(fact(p.vendor))}</span>
    </header>
    <dl class="infra-facts">
      ${p.plan ? row("Plan", p.plan) : ""}
      ${p.env
        ? `<div class="infra-fact"><dt>Key in</dt><dd><code>${esc(p.env)}</code>
            <span class="sub">the variable's name; its value is never read</span></dd></div>`
        : ""}
      <div class="infra-fact"><dt>Agents</dt><dd class="sub">${all.length}</dd></div>
    </dl>
    ${usage}
    ${active}
    <div class="infra-agents">${agents}</div>
  </article>`;
}

function unassignedBlock(rows) {
  const shown = visibleAgents(rows, inScope);
  if (!shown.length) return "";
  return `<article class="infra-card infra-unassigned">
    <header class="infra-card-head">
      <h3>Unassigned</h3>
      <span class="tag warn">${shown.length} agent${shown.length === 1 ? "" : "s"}</span>
    </header>
    <p class="infra-hint">These agents run a model harness, but no provider claims them. Declare one under
      <code>infrastructure.providers</code> in the root <code>.factory/config.yaml</code>, or give the agent a
      <code>provider:</code> of its own.</p>
    <div class="infra-agents">${agentGroups(shown)}</div>
  </article>`;
}

const HARNESS_TONE = { healthy: "ok", unhealthy: "bad" };

function harnessCard(h) {
  const held = h.held || [];
  const heldList = held.length
    ? `<div class="infra-fact"><dt>Held</dt><dd>${held.length} task${held.length === 1 ? "" : "s"} blocked before a run
        <span class="sub">${held.map(t => taskLink(t.task_id, null, { label: t.title || t.task_id })).join(" · ")}</span></dd></div>`
    : "";
  const bad = h.state === "unhealthy";
  // What needs a person stays in view; the evidence of a healthy check folds.
  const why = bad
    ? `${row("Why", harnessDetail(h))}${h.repair
      ? `<div class="infra-fact"><dt>Repair</dt><dd><code>${esc(h.repair)}</code>
          <span class="sub">run by a person: it swaps in a fresh, signature-checked copy</span></dd></div>`
      : ""}`
    : "";
  return `<article class="infra-card infra-harness" data-state="${esc(h.state)}">
    <header class="infra-card-head">
      <h3>${esc(h.harness)}</h3>
      ${stat(HARNESS_TONE[h.state], harnessStateLabel(h.state))}
    </header>
    ${why || heldList ? `<dl class="infra-facts">${why}${heldList}</dl>` : ""}
    ${disclose(`infra-harness:${h.harness}`, "Check details", `<dl class="infra-facts">
      ${row("Binary", fact(h.binary), true)}
      ${bad ? "" : row("Answered", harnessDetail(h))}
      ${h.auto_repair ? row("Automatic repair", h.auto_repair) : ""}
    </dl>`)}
  </article>`;
}

function harnesses(rows) {
  const list = sortHarnesses(rows);
  if (!list.length) return "";
  return `<div class="infra-providers">${list.map(harnessCard).join("")}</div>`;
}

/// Which model each codex agent will ask for, and whether the backend serves
/// it to the installed client (#340) -- L1's last observation, never fetched
/// to draw the page.
function codexModels(models) {
  const view = codexModelRows(models);
  if (!view) return "";
  const lines = view.rows.map(r => `<div class="infra-fact" data-served="${esc(String(r.served))}">
      <dt>${esc(r.who)}</dt>
      <dd><code>${esc(r.model)}</code> <span class="tag" data-served="${esc(String(r.served))}">${esc(codexVerdictLabel(r.served))}</span>
        ${r.source ? `<span class="sub">${esc(r.source)}</span>` : ""}
        ${r.note ? `<span class="sub">${esc(r.note)}</span>` : ""}</dd>
    </div>`).join("");
  return `<div class="infra-providers"><article class="infra-card infra-codex-models" data-unserved="${view.unserved}">
    <header class="infra-card-head">
      <h3>codex ${esc(view.version)}</h3>
      <span class="sub">${view.observedAt ? `list fetched ${timeText(view.observedAt, { relative: true })}` : "no list yet"}</span>
    </header>
    <dl class="infra-facts">
      ${lines}
      ${view.issue ? row("Issue", view.issue) : ""}
    </dl>
    ${view.served ? disclose("infra-codex-served", "Models the backend serves", esc(view.served)) : ""}
  </article></div>`;
}

function emptyProviders() {
  return `<article class="infra-card infra-empty">
    <header class="infra-card-head"><h3>No AI accounts declared</h3></header>
    <p class="infra-hint">Factory never looks for accounts in credential files — it only knows the ones the
      root config declares. Add a block like this to <code>.factory/config.yaml</code> and every agent on
      those harnesses is shown against its account here:</p>
    ${disclose("infra-providers-snippet", "Show the config block", `<pre class="infra-snippet"><code>${esc(PROVIDERS_SNIPPET)}</code></pre>`)}
  </article>`;
}

/// One tab's cards; the tab names them, so the pane only says what they are.
function layer(id, label, sub, body) {
  return `<section class="infra-layer" id="infra-pane-${id}" aria-label="${esc(label)}">
    <p class="sub infra-layer-note">${esc(sub)}</p>
    ${body}
  </section>`;
}

export const infrastructureTabs = pageTabs(["accounts", "models", "harnesses", "daemon"], "Infrastructure");

// ------------------------------------------------------------------ the view

export function renderInfrastructure() {
  const unavailable = $("infrastructure-unavailable");
  if (unavailable) unavailable.hidden = !state.infrastructureUnavailable;
  const failed = $("infrastructure-error");
  if (failed) {
    failed.textContent = state.infrastructureError || "";
    failed.hidden = !state.infrastructureError;
  }
  const stack = $("infrastructure");
  if (!stack) return;
  const data = state.infrastructure;
  if (!data) {
    stack.innerHTML = "";
    stack.hidden = true;
    infrastructureTabs.apply($("infrastructure-tabs"), []);
    return;
  }
  stack.hidden = false;

  const providers = isEmptyProviders(data)
    ? emptyProviders()
    : `<div class="infra-providers">${data.providers.map(providerCard).join("")}</div>`;
  const accounts = providers + unassignedBlock(data.unassigned);

  const programs = harnesses(data.harnesses);
  const models = codexModels(data.codex_models);
  stack.innerHTML = [
    layer("accounts", "AI accounts", "what the agents' harnesses pay through", accounts),
    ...(models ? [layer("models", "Codex models", "what the backend serves to the installed client", models)] : []),
    ...(programs
      ? [layer("harnesses", "Harnesses", "checked with --version before a dispatch", programs)]
      : []),
    layer("daemon", "Daemon and Mac", "Factory, its store, and the machine underneath",
      `<div class="infra-providers">${daemonCard(data.daemon)}${loginCard(state.login)}${hostCard(data.host)}</div>`),
  ].join("");
  for (const button of stack.querySelectorAll?.("[data-logout]") || []) button.onclick = () => logOut(button.dataset.logout);

  const pane = (id) => stack.querySelector?.(`#infra-pane-${id}`);
  const unassigned = visibleAgents(data.unassigned, inScope).length;
  const sick = (data.harnesses || []).filter((h) => h.state === "unhealthy").length;
  const unserved = codexModelRows(data.codex_models)?.unserved || 0;
  infrastructureTabs.apply($("infrastructure-tabs"), [
    { id: "accounts", label: "Accounts", count: unassigned || undefined, dot: unassigned > 0, els: [pane("accounts")] },
    ...(models ? [{ id: "models", label: "Models", dot: Number(unserved) > 0, els: [pane("models")] }] : []),
    ...(programs ? [{ id: "harnesses", label: "Harnesses", count: sick || undefined, dot: sick > 0, els: [pane("harnesses")] }] : []),
    { id: "daemon", label: "Daemon and Mac", els: [pane("daemon")] },
  ]);
}
