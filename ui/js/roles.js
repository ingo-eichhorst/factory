//! The L3 Roles view: every role in effect in the selected scope -- what it is
//! for, what it may and may not do, how far that reaches, where it was
//! written, and who holds it. With All scopes selected, where roles are
//! written across the tree instead.
//!
//! Nothing here decides anything. `authorize` checks roles against the same
//! definitions `/api/roles` serves, and the grant phrases come from the daemon
//! too, so this page cannot drift into its own vocabulary. It says the rest out
//! loud, including that roles are guard-rails and not a security boundary --
//! that sentence is in the page's markup, so a failed fetch cannot remove it.

import { $, api, esc, state } from "./core.js";
import { scrim, closeModal, dropModal } from "./modal.js";
import { routeHref } from "./scopes.js";
import { pageDetail } from "./detail.js";
import { agentLink, confirmDialog, layerLink, menu, onMenu, pageHelp, pageTabs, setHtml, toast, whyDisabled } from "./ui.js";

/// Answers can arrive out of order when the rail moves quickly; only the
/// newest request is allowed to draw.
let asked = 0;

// ------------------------------------------------------------ pure helpers

/// A scope's Roles view, so a badge or a layer header can link straight to it.
export function rolesHref(scope) {
  return routeHref(scope, "roles");
}

function sameOrigin(a, b) {
  if (!a || !b || a.kind !== b.kind) return false;
  return a.kind !== "scope" || a.scope === b.scope;
}

function originName(origin) {
  if (!origin) return "";
  if (origin.kind === "builtin") return "built-in";
  if (origin.kind === "instance") return "instance";
  return origin.scope;
}

/// Where a role came from, relative to the scope being looked at. `writes` is
/// the layer that scope writes -- the board says which, so the page never has
/// to work out from paths whether it is looking at the instance root.
export function originBadge(role, writes) {
  const origin = role.origin || { kind: "builtin" };
  if (origin.kind === "builtin") {
    return { text: "built-in", cls: "builtin", here: false };
  }
  if (sameOrigin(origin, writes)) {
    const text = role.overrides && role.overrides.kind !== "builtin"
      ? `defined here · overrides ${originName(role.overrides)}`
      : "defined here";
    return { text, cls: "here", here: true };
  }
  if (origin.kind === "instance") {
    return { text: "instance", cls: "instance", here: false };
  }
  return { text: `inherited from ${origin.scope}`, cls: "inherited", here: false, link: origin.scope };
}

/// Reach in words, and the one rule grants cannot express.
export function reachText(reach, scope) {
  if (reach === "scope") {
    return `everything in ${scope || "its own scope"}, never past it`;
  }
  if (reach === "subtree") {
    return `everything in ${scope || "its own scope"} and every scope below it, never above or beside it`;
  }
  return "only its own work: tasks assigned to it, the run it holds, itself. " +
    "It may change what its task says, never whose it is";
}

/// A role's grants against the whole vocabulary, grouped as the daemon groups
/// them, so a grant a role lacks is shown missing rather than left out.
export function grantGroups(role, grants) {
  const held = new Set(role.grants || []);
  const groups = [];
  for (const grant of grants || []) {
    let group = groups.find(g => g.group === grant.group);
    if (!group) {
      group = { group: grant.group, items: [] };
      groups.push(group);
    }
    group.items.push({ name: grant.name, describe: grant.describe, allowed: held.has(grant.name) });
  }
  return groups;
}

/// The body `/api/roles` expects for a define. Throws a sentence a person can
/// act on; the daemon checks everything again.
export function roleDefinePayload(scope, values, replace) {
  const target = String(scope ?? "").trim();
  if (!target) throw new Error("Select one scope before defining a role in it.");
  const name = String(values.name ?? "").trim();
  if (!name) throw new Error("A role needs a name.");
  if (!/^[A-Za-z0-9_.-]+$/.test(name)) {
    throw new Error("A role name is letters, digits, -, _ and ., with no spaces.");
  }
  if (name === "worker" || name === "foreman" || name === "triager") {
    throw new Error(`${name} is built in and cannot be redefined.`);
  }
  const reach = String(values.reach ?? "own");
  if (!["own", "scope", "subtree"].includes(reach)) throw new Error("Choose own, scope or subtree reach.");
  const describe = String(values.describe ?? "").trim();
  const role = { grants: [...new Set(values.grants || [])], reach };
  if (describe) role.describe = describe;
  return { scope: target, name, role, replace: Boolean(replace) };
}

// ----------------------------------------------------------------- markup

function holders(role, scope) {
  if (!role.held_by || !role.held_by.length) return `<span class="sub">nobody</span>`;
  return role.held_by.map(h =>
    `<span class="role-holder">${agentLink(scope, h.name)}${h.given ? ` <span class="tag" title="given with factory agent role, not declared in the config">given</span>` : ""}</span>`
  ).join("");
}

function badge(role, writes) {
  const b = originBadge(role, writes);
  const text = esc(b.text);
  return b.link
    ? `<a class="role-origin ro-${b.cls}" href="${rolesHref(b.link)}" title="open the scope that defines it">${text}</a>`
    : `<span class="role-origin ro-${b.cls}">${text}</span>`;
}

/// What a role is for, in a few words: its description up to the first colon
/// or stop, so "runs a scope: creates the work in it…" reads "Runs a scope".
export function roleHeadline(role) {
  const lead = String(role.describe || "").split(/[:;.]/)[0].trim();
  return lead ? lead[0].toUpperCase() + lead.slice(1) : "No description";
}

function marks(groups, allowed) {
  return groups.map(g => {
    const items = g.items.filter(i => i.allowed === allowed);
    if (!items.length) return "";
    return `<div class="role-grants">
      <span class="role-group">${esc(g.group)}</span>
      <span class="role-marks">${items.map(i =>
        `<span class="grant ${allowed ? "yes" : "no"}" title="${esc(i.name)}"><span aria-hidden="true">${allowed ? "✓" : "✗"}</span> ${esc(i.describe)}<span class="vh">${allowed ? " (may)" : " (may not)"}</span></span>`
      ).join("")}</span>
    </div>`;
  }).join("");
}

/// What a role's row and its overlay offer the owner.
function roleActions(role, opts) {
  const b = originBadge(role, opts.writes);
  if (!opts.actions || b.cls === "builtin") return [];
  return b.here
    ? [{ act: "edit", label: "Edit…" }, { act: "delete", label: "Delete", danger: true }]
    : [{ act: "override", label: "Override here" }];
}

const grantCounts = (role, grants) => {
  const all = grantGroups(role, grants).flatMap(g => g.items);
  const held = all.filter(i => i.allowed).length;
  return { held, missing: all.length - held };
};

/// One role, one row: a line saying what it may do. What it is granted and who
/// holds it open over the page (#415). `opts.scope` is the scope it is being
/// shown for (null for the tree), `opts.writes` the layer that scope writes,
/// and `opts.actions` whether to offer the owner's buttons at all.
export function roleCard(role, grants, opts = {}) {
  const b = originBadge(role, opts.writes);
  const { held } = grantCounts(role, grants);
  const offered = roleActions(role, opts);
  const actions = offered.length > 1
    ? menu(offered.map(a => ({ label: a.label, action: a.act, data: { roleAct: a.act, name: role.name }, danger: a.danger })), { label: `Actions for the role ${role.name}` })
    : offered.map(a => `<button class="btn" data-role-act="${a.act}" data-name="${esc(role.name)}">${esc(a.label)}</button>`).join("");
  const count = opts.scope && role.held_by ? role.held_by.length : null;
  return `<article class="role-card ${b.here ? "here" : ""} ${b.cls === "inherited" || b.cls === "instance" ? "inherited" : ""}" data-role="${esc(role.name)}">
    <div class="role-row">${layerLink(["role", role.name], role.name, { cls: "role-name" })}
      <span class="role-line">${esc(roleHeadline(role))}: ${held} permission${held === 1 ? "" : "s"}</span>
      ${count === null ? "" : `<span class="sub">${count ? `${count} holder${count === 1 ? "" : "s"}` : "nobody holds it"}</span>`}</div>
    <span class="role-side">${badge(role, opts.writes)}${actions}</span>
  </article>`;
}

/// Everything about one role.
export function roleBody(role, grants, opts = {}) {
  const groups = grantGroups(role, grants);
  const { held, missing } = grantCounts(role, grants);
  return `<p class="role-describe">${esc(role.describe)}</p>
    ${held ? marks(groups, true) : `<div class="sub">Nothing is granted.</div>`}
    <div class="role-grants"><span class="role-group">Reach</span><span>${esc(reachText(role.reach, opts.scope))}</span></div>
    ${opts.scope ? `<div class="role-grants"><span class="role-group">Held by</span><span class="role-holders">${holders(role, opts.scope)}</span></div>` : ""}
    ${missing ? `<h3 class="pol-sub-head">Not granted (${missing})</h3>${marks(groups, false)}` : ""}`;
}

/// Roles against grants, compact, for comparing them at a glance.
export function roleMatrix(roles, grants) {
  if (!roles.length) return "";
  const head = (grants || []).map(g => `<th title="${esc(g.describe)}"><span>${esc(g.name)}</span></th>`).join("");
  const body = roles.map(r => {
    const held = new Set(r.grants || []);
    return `<tr><th scope="row">${esc(r.name)}</th>${(grants || []).map(g =>
      `<td class="${held.has(g.name) ? "yes" : "no"}">${held.has(g.name) ? "✓" : "·"}</td>`).join("")}
      <td class="reach">${esc(r.reach)}</td></tr>`;
  }).join("");
  return `<div class="role-matrix"><table>
    <thead><tr><th></th>${head}<th>reach</th></tr></thead>
    <tbody>${body}</tbody>
  </table></div>`;
}

/// What a scope layer adds, and what it replaces.
function layerRole(role) {
  const verb = role.overrides && role.overrides.kind !== "builtin"
    ? `replaces ${esc(originName(role.overrides))}'s`
    : "adds";
  return `<li><span class="role-verb">${verb}</span> <strong>${esc(role.name)}</strong>
    <span class="sub">${esc(role.describe)} · ${esc((role.grants || []).join(", ") || "no grants")} · ${esc(role.reach)} reach</span></li>`;
}

/// The inheritance itself, for All scopes: Factory's roles and the instance's
/// once, then every scope that writes roles, nested under the nearest scope
/// above it that also does.
export function layerTree(board) {
  const layers = board.layers || [];
  const builtin = layers.find(l => l.origin.kind === "builtin");
  const instance = layers.find(l => l.origin.kind === "instance");
  const scoped = layers.filter(l => l.origin.kind === "scope");

  const children = (parent) => scoped.filter(l => (l.parent || null) === parent);
  const branch = (parent, depth) => children(parent).map(l => `
    <section class="role-layer" style="--d:${depth}">
      <h3><a href="${rolesHref(l.origin.scope)}">${esc(l.origin.scope)}</a></h3>
      <ul>${l.roles.map(layerRole).join("")}</ul>
    </section>
    ${branch(l.origin.scope, depth + 1)}`).join("");

  const cards = (layer) => (layer ? layer.roles : []).map(r => roleCard(r, board.grants, {})).join("");
  const tree = branch(null, 0);
  const every = board.roles?.length ? board.roles : [...(builtin?.roles || []), ...(instance?.roles || [])];
  return sections(`<div class="role-cards">${cards(builtin)}</div>`, `
    <h3 class="role-section">Instance</h3>
    ${instance && instance.roles.length
      ? `<div class="role-cards">${cards(instance)}</div>`
      : `<div class="empty">The instance root's config defines no roles of its own.</div>`}
    <h3 class="role-section">Scopes</h3>
    ${tree || `<div class="empty">No scope defines roles of its own. Every scope has exactly the built-in and instance roles.</div>`}`,
  roleMatrix(every, board.grants));
}

export const rolesTabs = pageTabs(["builtin", "own", "who"], "Roles");

/// The page's three tabs, the others drawn and hidden.
function sections(builtin, own, who) {
  const panel = (id, html) => `<div class="role-panel${rolesTabs.current === id ? "" : " tab-off"}" data-panel="${id}">${html}</div>`;
  return panel("builtin", builtin) + panel("own", own) + panel("who", who);
}

/// Scopes below the selected one that write roles, so its view is not taken
/// for the whole tree.
function descendants(board) {
  const selected = state.scopes.find(s => s.name === board.scope);
  if (!selected) return "";
  const base = String(selected.path || "").replace(/\/+$/, "");
  const below = (board.layers || []).filter(l =>
    l.origin.kind === "scope" && l.origin.scope !== board.scope &&
    l.path && base && l.path.startsWith(`${base}/`));
  if (!below.length) return "";
  return `<div class="env-note role-below">Scopes below ${esc(board.scope)} add or override roles of their own:
    ${below.map(l => `<a href="${rolesHref(l.origin.scope)}">${esc(l.origin.scope)}</a>
      <span class="sub">(${l.roles.map(r => esc(r.name)).join(", ")})</span>`).join(" · ")}</div>`;
}

// ------------------------------------------------------------------- view

export function renderRoles() {
  drawRoles();
  const panel = (id) => $("roles")?.querySelector?.(`[data-panel="${id}"]`);
  rolesTabs.apply($("roles-tabs"), [
    { id: "builtin", label: "Built in", els: [panel("builtin")] },
    { id: "own", label: "Own", els: [panel("own")] },
    { id: "who", label: "Who has which", els: [panel("who")] },
  ]);
  roleOverlay.render();
}

/// The board's role of this name, as the page shows it.
function shownRole(name) {
  const board = state.roleBoard;
  if (!board) return null;
  if (board.scope) return (board.roles || []).find(r => r.name === name);
  return (board.layers || []).filter(l => l.origin.kind !== "scope").flatMap(l => l.roles).find(r => r.name === name);
}

const roleOverlay = pageDetail("role", "Role", async ([name], pane, view) => {
  if (!state.roleBoard) await loadRoles();
  const board = state.roleBoard;
  const role = shownRole(name);
  const actions = view.el.querySelector("#m-actions");
  if (!role) {
    view.head(esc(name), "");
    if (actions) actions.innerHTML = "";
    setHtml(pane, `<p class="empty">${board ? "No role of this name here." : esc(state.roleBoardError || "The roles could not be read.")}</p>`);
    return;
  }
  const opts = { scope: board.scope, writes: board.writes, actions: !!board.scope };
  view.head(esc(role.name), `${esc(roleHeadline(role))} · ${badge(role, board.writes)}`);
  if (actions) {
    setHtml(actions, roleActions(role, opts).map(a => `<button type="button" class="btn${a.danger ? " danger" : ""}" data-overlay-act="${a.act}">${esc(a.label)}</button>`).join(""));
    actions.onclick = (e) => {
      const button = e.target.closest("[data-overlay-act]");
      if (button) roleAction(button.dataset.overlayAct, role.name, { overlay: true });
    };
  }
  setHtml(pane, roleBody(role, board.grants, opts));
});

function drawRoles() {
  const el = $("roles");
  if (!el) return;
  const newButton = $("roles-new");
  if (newButton) {
    whyDisabled(newButton, state.scope === null ? "Select one scope first" : "", `Define a role in ${state.scope}`);
  }
  if (state.roleBoardError) {
    el.innerHTML = `<div class="err runtime-load-error">${esc(state.roleBoardError)}</div>`;
    return;
  }
  const board = state.roleBoard;
  if (!board) { el.innerHTML = `<div class="empty">loading…</div>`; return; }

  if (!board.scope) {
    el.innerHTML = layerTree(board);
    return;
  }

  const roles = board.roles || [];
  // Defined here first, then inherited, then what ships -- the order a person
  // editing this scope cares about.
  const rank = r => {
    const b = originBadge(r, board.writes);
    return b.here ? 0 : b.cls === "builtin" ? 2 : 1;
  };
  const ordered = [...roles].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
  const read = `<p class="role-read">Every role may read the board: tasks, runs, agents and workflows. Open one to see what else.</p>`;
  const cards = (list) => `<div class="role-cards">${list.map(r => roleCard(r, board.grants, {
    scope: board.scope, writes: board.writes, actions: true,
  })).join("")}</div>`;
  const shipped = ordered.filter(r => rank(r) === 2);
  const own = ordered.filter(r => rank(r) !== 2);
  el.innerHTML = sections(read + cards(shipped),
    descendants(board) + (own.length ? cards(own) : `<div class="empty">${esc(board.scope)} has no roles beyond the built-in ones.</div>`),
    roleMatrix(ordered, board.grants));
  wireMenu(el);

  for (const button of el.querySelectorAll("[data-role-act]")) {
    button.onclick = () => roleAction(button.dataset.roleAct, button.dataset.name);
  }
}

/// Edit and Delete sit in a role's menu; the choice goes where the buttons go.
let menuWired = null;
function wireMenu(el) {
  if (menuWired === el || !el.addEventListener) return;
  menuWired = el;
  onMenu(el, (action, data) => roleAction(action, data.name));
}

export async function loadRoles() {
  const mine = ++asked;
  const query = state.scope === null ? "" : `?scope=${encodeURIComponent(state.scope)}`;
  try {
    const answer = await api(`/api/roles${query}`);
    if (mine !== asked) return;
    state.roleBoard = answer.board;
    state.roleBoardError = null;
  } catch (e) {
    if (mine !== asked) return;
    state.roleBoard = null;
    state.roleBoardError = e.message;
  }
  renderRoles();
}

export function wireRoles() {
  $("roles-refresh").onclick = () => loadRoles();
  $("roles-new").onclick = () => openRoleForm("new");
}

// ---------------------------------------------------- the owner's changes

function findRole(name) {
  return (state.roleBoard?.roles || []).find(r => r.name === name);
}

async function roleAction(act, name, { overlay = false } = {}) {
  if (act === "edit") return openRoleForm("edit", findRole(name));
  if (act === "override") return openRoleForm("override", findRole(name));
  if (act === "delete") {
    const scope = state.roleBoard?.scope;
    if (!scope) return;
    const sure = await confirmDialog({
      title: `Delete the role ${name} from ${scope}?`,
      body: "Agents below it that inherit a definition from further up keep that one.",
      action: "Delete role", danger: true,
    });
    if (!sure) return;
    try {
      await api("/api/roles", { method: "DELETE", body: JSON.stringify({ scope, name }) });
      // Its own page has nothing left to show (#415).
      if (overlay) closeModal();
    } catch (e) {
      toast(e.message, "bad");
    }
    loadRoles();
  }
}

/// New role…, Edit, or Override here. Grants and reach are picked, never
/// typed: the daemon's own list is the only list.
export function openRoleForm(mode, role) {
  const board = state.roleBoard;
  const scope = board?.scope;
  if (!board || !scope || state.scope !== scope) return;
  dropModal();
  const held = new Set(role ? role.grants : []);
  const groups = grantGroups({ grants: [] }, board.grants).map(g => `
    <fieldset class="role-pick">
      <legend>${esc(g.group)}</legend>
      ${g.items.map(i => `<label class="checkrow" title="${esc(i.name)}"><input type="checkbox" name="rf-grant" value="${esc(i.name)}" ${held.has(i.name) ? "checked" : ""}>
        <span>${esc(i.describe)} <code class="id">${esc(i.name)}</code></span></label>`).join("")}
    </fieldset>`).join("");
  const reach = role ? role.reach : "own";
  const title = mode === "edit" ? "Edit role" : mode === "override" ? "Override role" : "New role";
  const note = mode === "override"
    ? `<p class="env-note">This copies ${esc(role.name)} from ${esc(originName(role.origin))} into ${esc(scope)}. Saving replaces the inherited definition here and in every scope below, whole; ${esc(originName(role.origin))} keeps its own.</p>`
    : "";

  scrim(`
    <header><div><h2>${title}</h2><code class="id">${esc(scope)}</code></div>
      <button class="x" id="rf-close">&times;</button></header>
    <div class="body">
      ${note}
      <label for="rf-name">Name</label>
      <input id="rf-name" value="${esc(role ? role.name : "")}" placeholder="reviewer" ${role ? "disabled" : ""}>
      <label for="rf-describe">What it is for</label>
      <input id="rf-describe" value="${esc(role && mode !== "new" ? role.describe : "")}" placeholder="works its own tasks and says what it found">
      <label>What it may do</label>
      <div class="role-picks">${groups}</div>
      <label>Reach</label>
      <label class="checkrow"><input type="radio" name="rf-reach" value="own" ${reach === "own" ? "checked" : ""}>
        <span>own — ${esc(reachText("own"))}</span></label>
      <label class="checkrow"><input type="radio" name="rf-reach" value="scope" ${reach === "scope" ? "checked" : ""}>
        <span>scope — ${esc(reachText("scope", scope))}</span></label>
      <label class="checkrow"><input type="radio" name="rf-reach" value="subtree" ${reach === "subtree" ? "checked" : ""}>
        <span>subtree — ${esc(reachText("subtree", scope))}</span></label>
      <p class="sub role-form-note">A change holds from each agent's next request. A guide already in a running session is not rewritten.</p>
      <div class="err" id="rf-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="rf-save">${mode === "edit" ? "Save" : mode === "override" ? "Override here" : "Create role"}</button>
        <button class="btn" id="rf-cancel">Cancel</button>
      </div>
    </div>`);
  $("rf-close").onclick = closeModal;
  $("rf-cancel").onclick = closeModal;
  $("rf-save").onclick = () => saveRole(scope, mode);
  (role ? $("rf-describe") : $("rf-name")).focus();
}

async function saveRole(scope, mode) {
  const button = $("rf-save");
  $("rf-err").textContent = "";
  try {
    const payload = roleDefinePayload(scope, {
      name: $("rf-name").value,
      describe: $("rf-describe").value,
      grants: [...document.querySelectorAll('input[name="rf-grant"]:checked')].map(i => i.value),
      reach: (document.querySelector('input[name="rf-reach"]:checked') || {}).value,
    }, mode === "edit");
    button.disabled = true;
    await api("/api/roles", { method: "POST", body: JSON.stringify(payload) });
    closeModal();
    await loadRoles();
  } catch (e) {
    button.disabled = false;
    $("rf-err").textContent = e.message;
  }
}
