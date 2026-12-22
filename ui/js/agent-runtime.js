//! The connection behind the agents: one adapter-neutral card per effective
//! runtime, with concrete details supplied by the adapter that owns them.

import { pageTabs, scopeLink } from "./ui.js";
import { $, api, esc, since, state } from "./core.js";
import { inScope } from "./scopes.js";
import { disclose, stat } from "./infra-model.js";

/// Turn links from the former Agents wrapper into the peer page that replaced
/// it. Anything after the old inner-view segment still belongs to that page.
export function legacyAgentRoute(tail) {
  const views = new Set(["occupancy", "roster", "agent-runtime", "roles"]);
  return views.has(tail[0])
    ? { page: tail[0], tail: tail.slice(1) }
    : { page: "occupancy", tail };
}

/// Keep one grouped connection card, but narrow the scope names written on it
/// to the rail's inclusive selection. `contains` is passed in so this remains
/// a small, testable shape rather than a second implementation of scope paths.
export function visibleRuntimeConnections(runtimes, contains = inScope) {
  return (runtimes || []).map(runtime => ({
    ...runtime,
    scopes: (runtime.scopes || []).filter(contains),
  })).filter(runtime => runtime.scopes.length > 0);
}

const STATE_NOTE = {
  healthy: "Connected and compatible.",
  stopped: "The runtime server is stopped. Start it outside Factory, then refresh.",
  unreachable: "Factory could not reach the configured runtime client or server.",
  incompatible: "The client and server protocols are incompatible. Install matching versions.",
  degraded: "Connected, but the runtime reports that its server needs a restart.",
  unsupported: "This runtime adapter does not report connection diagnostics.",
  error: "Factory could not obtain a valid connection diagnostic.",
};

function answer(value) {
  if (value === true) return "yes";
  if (value === false) return "no";
  return "not reported";
}

const STATE_TONE = { healthy: "ok", degraded: "warn", stopped: "bad", unreachable: "bad", incompatible: "bad", error: "bad" };

export function runtimeConnectionCard(runtime) {
  const stateName = runtime.state || "error";
  const capabilities = (runtime.capabilities || []).length
    ? runtime.capabilities.map(capability => `<span class="tag">${esc(capability)}</span>`).join(" ")
    : `<span class="sub">none reported</span>`;
  const row = (label, value) => `<div class="infra-fact"><dt>${label}</dt><dd>${value}</dd></div>`;
  const peerRow = (label, value) => value
    ? row(label, `<code>${esc(value.version)}</code> <span class="sub">protocol ${esc(value.protocol)}</span>`)
    : "";
  const endpoint = runtime.endpoint ? row("Endpoint", `<code>${esc(runtime.endpoint)}</code>`) : "";
  const session = runtime.session ? row("Session", `<code>${esc(runtime.session)}</code>`) : "";
  const error = runtime.error ? `<div class="err">${esc(runtime.error)}</div>` : "";
  const count = runtime.scopes.length;

  return `<article class="infra-card runtime-card" data-state="${esc(stateName)}">
    <header class="infra-card-head">
      <h3>${esc(runtime.runtime)}</h3>
      ${stat(STATE_TONE[stateName], stateName)}
      ${runtime.source !== "builtin" ? `<span class="tag">${esc(runtime.source)}</span>` : ""}
      <span class="sp"></span>
      <span class="sub">checked ${since(runtime.checked_at)} ago</span>
    </header>
    <p class="infra-hint">${esc(STATE_NOTE[stateName] || STATE_NOTE.error)} <span class="sub">${esc(runtime.description)}</span></p>
    ${error}
    <dl class="infra-facts">
      ${peerRow("Client", runtime.client)}${peerRow("Server", runtime.server)}
      ${row("Compatible", answer(runtime.compatible))}
      ${row("Restart needed", answer(runtime.restart_needed))}
      ${session}${endpoint}
      ${row("Capabilities", capabilities)}
    </dl>
    ${disclose(`runtime-scopes:${runtime.runtime}`, `${count} scope${count === 1 ? "" : "s"}`, runtime.scopes.map((name) => scopeLink(name)).join(" · "))}
  </article>`;
}

/// One tab to a runtime, once there are several (#415).
const runtimeIds = [];
export const runtimeTabs = pageTabs(runtimeIds, "Runtimes");

function tabRuntimes(runtimes) {
  runtimeIds.splice(0, runtimeIds.length, ...runtimes.map((r) => r.runtime));
  const cards = [...($("agent-runtime").children || [])];
  runtimeTabs.apply($("runtime-tabs"), runtimes.map((r, n) => ({
    id: r.runtime, label: r.runtime, dot: r.state !== "healthy", els: [cards[n]],
  })));
}

export function renderRuntimeConnections() {
  if (state.runtimeConnectionError) {
    tabRuntimes([]);
    $("agent-runtime").innerHTML = `<div class="err runtime-load-error">${esc(state.runtimeConnectionError)}</div>`;
    return;
  }
  const runtimes = visibleRuntimeConnections(state.runtimeConnections);
  $("agent-runtime").innerHTML = runtimes.length
    ? runtimes.map(runtimeConnectionCard).join("")
    : `<div class="empty">No runtime connection is used by this scope.</div>`;
  tabRuntimes(runtimes);
}

export async function loadRuntimeConnections() {
  const button = $("runtime-refresh");
  if (button) button.disabled = true;
  try {
    const answer = await api("/api/agent-runtime");
    state.runtimeConnections = answer.runtimes || [];
    state.runtimeConnectionError = null;
    renderRuntimeConnections();
  } catch (error) {
    // Do not let a scope re-render turn a failed refresh back into the last
    // green answer. The next successful probe replaces both facts together.
    state.runtimeConnectionError = error.message;
    renderRuntimeConnections();
  } finally {
    if (button) button.disabled = false;
  }
}
