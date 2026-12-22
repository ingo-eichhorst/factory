//! L2 Environment, tab 2: the declared secrets catalogue (#244) -- each
//! entry's presence, whether it resolves, its expiry and who uses it, and
//! the one edit (its expiry, renew line and note) -- then the correction that
//! Factory injects no credentials, and the honest inventory of what an agent
//! can already reach because it runs as the daemon's owner. Reads the same
//! `/api/environment` answer `sandboxes.js` fetches -- see `loadEnvironment`
//! there. Never a value, here or anywhere below.

import { $, api, esc, state } from "./core.js";
import { inScope } from "./scopes.js";
import { relativeTo } from "./ui-model.js";
import {
  expiryClass, expiryShort, expiryText, formValues, metadataBody, presenceText, resolutionText, stateText, useText,
  validDate, visibleUndeclared,
} from "./secrets-model.js";
import { agentLink, pageHelp, pageTabs, scopeLink, timeText, toast } from "./ui.js";
import { disclose, stat } from "./infra-model.js";

// The one line always in view; the rest is behind the page's "?" (#403).
const TRUST_LINE = "Every agent runs as the daemon's owner and can reach every credential listed here " +
  "that is present. Factory injects none, and nothing here narrows that.";

const CORRECTION = "Factory injects no credentials into a session — the only environment it adds is six " +
  "FACTORY_* variables (scope, socket, binary, token, and a run's task id and attempt). That is not the same " +
  "as the agent having none: it runs as the owner, in the owner's home, and can already reach anything listed on this page.";

const BOUNDARY = "Values are never shown here. The well-known locations listed on this page are paths checked for existence, " +
  "nothing more. A declared secret's source is read only by the provisioner — to hand the value to the one " +
  "OpenShell provider that needs it, and to learn whether it resolves — and what this page shows of it is yes or " +
  "no. The only thing it can change is a declared secret's expiry, renew line and note, in the root config.";

// A fact about how the daemon runs its agents, not about the answer to any
// one request -- so it lives here rather than in the payload, and is still on
// screen when the fetch fails. That is the moment it matters most: a page that
// cannot list what is reachable must not also stop saying that everything is.
const REACHABILITY = "Every agent runs as the daemon's owner, in the owner's home, so every credential listed on this page " +
  "that is present is already reachable by every agent on this machine — Factory injects none of them, and " +
  "nothing here narrows what an agent can reach.";

/// Narrow the inventory to the rail's inclusive scope selection, the same way
/// `sandboxes.js` narrows its own rows.
///
/// A row with no scope is a credential in the owner's home. It belongs to no
/// scope and is reachable from every one of them, so it survives every
/// selection -- hiding it under a scope filter would have the page quietly
/// unsay the one thing this tab exists to say.
export function visibleCredentials(rows, contains = inScope) {
  return (rows || []).filter(row => !row.scope || contains(row.scope));
}

/// A home directory reads as `~`; the whole path stays in the tooltip.
export function homePath(path) {
  return String(path ?? "").replace(/^\/(Users|home)\/[^/]+/, "~");
}

function credentialRow(row) {
  const path = state.root ? relativeTo(row.path, state.root) : row.path;
  return `<tr>
    <td data-label="Integration">${esc(row.integration)}</td>
    <td data-label="Label">${esc(row.label)}</td>
    <td data-label="Path"><code title="${esc(row.path)}">${esc(homePath(path))}</code></td>
    <td data-label="Present">${row.present ? stat("warn", "present") : stat("none", "absent")}</td>
  </tr>`;
}

/// The tag classes the model speaks in, as dot tones.
const TONE = { ok: "ok", warn: "warn", bad: "bad" };

function catalogueRow(row) {
  const presence = presenceText(row);
  const resolution = resolutionText(row);
  const uses = row.used_by || [];
  const users = uses.length
    ? disclose(`secret-uses:${row.name}`, `${uses.length} use${uses.length === 1 ? "" : "s"}`, uses.map(u => `<div>${esc(useText(u))}</div>`).join(""))
    : `<span class="sub">nothing names it</span>`;
  const renew = row.renew
    ? `<span class="sec-renew"><code title="${esc(row.renew)}">${esc(row.renew)}</code><button type="button" class="link-btn" data-copy="${esc(row.renew)}">Copy</button></span>`
    : `<span class="sub">none given</span>`;
  return `<tr>
    <td data-label="Secret"><b>${esc(row.name)}</b><div class="sub">${esc(row.kind)} · <code>${esc(row.source)}</code></div>${row.note ? `<div class="sub">${esc(row.note)}</div>` : ""}</td>
    <td data-label="Present">${stat(TONE[presence.cls], presence.text)}</td>
    <td data-label="Resolves">${stat(TONE[resolution.cls], resolution.text)}</td>
    <td data-label="Expiry">${stat(TONE[expiryClass(row.state)], stateText(row.state))}<div class="sub" title="${esc(expiryText(row))}">${esc(expiryShort(row))}</div></td>
    <td data-label="Renew">${renew}</td>
    <td data-label="Used by">${users}</td>
    <td><button class="btn" data-secret-edit="${esc(row.name)}">Edit</button></td>
  </tr>`;
}

function undeclaredRow(row) {
  const expiry = row.expires ? expiryShort(row) : "no expires: on the provider";
  return `<tr>
    <td data-label="Scope">${scopeLink(row.scope)}</td>
    <td data-label="Agent">${agentLink(row.scope, row.agent)}</td>
    <td data-label="Provider">${esc(row.provider)}</td>
    <td data-label="Source"><code>${esc(row.source)}</code></td>
    <td data-label="State">${stat("warn", "undeclared")}<div class="sub"${row.expires ? ` title="${esc(expiryText(row))}"` : ""}>${esc(expiry)}</div></td>
  </tr>`;
}

function changeRow(change) {
  return `<li><span class="sub">${timeText(change.at)}</span> ${esc(change.message)}</li>`;
}

function renderCatalogue() {
  const env = state.environmentError ? null : state.environment;
  const rows = env?.secrets || [];
  const body = $("secrets-catalogue");
  if (body) body.innerHTML = rows.map(catalogueRow).join("");
  for (const button of body?.querySelectorAll?.("[data-copy]") || []) {
    button.onclick = () => navigator.clipboard?.writeText(button.dataset.copy)
      .then(() => toast("Command copied", "ok"), () => toast("Could not copy the command", "warn"));
  }
  const empty = $("noCatalogue");
  if (empty) empty.hidden = rows.length !== 0 || !!state.environmentError;
  for (const button of document.querySelectorAll("[data-secret-edit]")) {
    button.onclick = () => {
      openSecretEditor(rows.find(r => r.name === button.dataset.secretEdit))
        .catch(error => console.warn("Secret editor failed", error));
    };
  }

  const undeclared = visibleUndeclared(env?.undeclared, inScope);
  const ubody = $("secrets-undeclared");
  if (ubody) ubody.innerHTML = undeclared.map(undeclaredRow).join("");
  const nothing = $("noUndeclared");
  if (nothing) nothing.hidden = undeclared.length !== 0;

  const changes = env?.secret_changes || [];
  const list = $("secrets-changes");
  if (list) list.innerHTML = changes.slice().reverse().map(changeRow).join("");
  const still = $("noSecretChanges");
  if (still) still.hidden = changes.length !== 0;

  secretTabs.apply($("secrets-tabs"), [
    { id: "declared", label: "Declared", count: rows.length, els: [$("secrets-declared-section")] },
    { id: "undeclared", label: "Undeclared", count: undeclared.length, dot: undeclared.length > 0, els: [$("secrets-undeclared-section")] },
    { id: "locations", label: "Locations", els: [$("secrets-locations-section")] },
    { id: "changes", label: "Changes", count: changes.length, els: [$("secrets-changes-section")] },
  ]);
}

/// The one write: a declared secret's expiry, renew line and note. Nothing
/// here can carry a value.
async function openSecretEditor(row) {
  if (!row) return;
  // Loaded when first used: the module wires a document-wide key handler as
  // it loads, and this one stays importable where there is no document.
  const { closeModal, dropModal, scrim } = await import("./modal.js");
  const v = formValues(row);
  dropModal();
  scrim(`<header><div><h2>${esc(row.name)}</h2><code class="id">${esc(row.source)}</code></div>
      <button class="x" id="se-close">&times;</button></header>
    <div class="body">
      <p class="sub">Metadata only, written to the instance root's <code>secrets:</code> and journaled. The value stays where it is.</p>
      <label for="se-date">Expires</label>
      <input id="se-date" type="date" value="${esc(v.date)}" ${v.never ? "disabled" : ""}>
      <label class="checkrow"><input id="se-never" type="checkbox" ${v.never ? "checked" : ""}> never expires</label>
      <label for="se-renew">Renew <span class="sub" style="text-transform:none">one line, often a command</span></label>
      <input id="se-renew" value="${esc(v.renew)}">
      <label for="se-note">Note <span class="sub" style="text-transform:none">optional</span></label>
      <input id="se-note" value="${esc(v.note)}">
      <div class="err" id="se-err"></div>
      <div class="row-btns" style="margin-top:16px">
        <button class="btn primary" id="se-save">Save</button>
        <button class="btn" id="se-cancel">Cancel</button>
      </div>
    </div>`);
  $("se-close").onclick = closeModal;
  $("se-cancel").onclick = closeModal;
  $("se-never").onchange = () => { $("se-date").disabled = $("se-never").checked; };
  $("se-save").onclick = () => saveSecret(row.name, closeModal);
}

async function saveSecret(name, closeModal) {
  const form = {
    never: $("se-never").checked,
    date: $("se-date").value,
    renew: $("se-renew").value,
    note: $("se-note").value,
  };
  const err = $("se-err");
  if (!form.never && !validDate(form.date)) {
    err.textContent = "expires is a date (YYYY-MM-DD), or tick never";
    return;
  }
  err.textContent = "";
  $("se-save").disabled = true;
  try {
    const answer = await api(`/api/secrets/${encodeURIComponent(name)}`, {
      method: "PUT",
      body: JSON.stringify(metadataBody(form)),
    });
    closeModal();
    if (Array.isArray(state.environment?.secrets)) {
      state.environment.secrets = state.environment.secrets.map(r => (r.name === name ? answer.secret : r));
    }
    renderSecrets();
    if (refreshAfterSave) refreshAfterSave();
  } catch (e) {
    err.textContent = e.message;
    $("se-save").disabled = false;
  }
}

let refreshAfterSave = null;

/// What to call after a save, so the journal line and the rest of the page
/// come back from the daemon (app.js's `refreshEnvironment`).
export function onSecretSaved(fn) {
  refreshAfterSave = fn;
}

export const secretTabs = pageTabs(["declared", "undeclared", "locations", "changes"], "Secrets");

export function renderSecrets() {
  const reach = $("secrets-reach");
  if (reach) reach.textContent = TRUST_LINE;
  pageHelp("secrets", [REACHABILITY, CORRECTION, BOUNDARY].map(t => `<p>${esc(t)}</p>`).join(""));
  const failed = $("secrets-error");
  if (failed) {
    failed.textContent = state.environmentError || "";
    failed.hidden = !state.environmentError;
  }

  const body = $("secrets");
  if (!body) return;
  const rows = state.environmentError
    ? []
    : visibleCredentials(state.environment && state.environment.credentials);
  // What is there is the risk and is listed; what is not is one folded line.
  body.innerHTML = rows.filter(r => r.present).map(credentialRow).join("");
  const absent = rows.filter(r => !r.present);
  const rest = $("secrets-absent");
  if (rest) {
    rest.innerHTML = absent.length
      ? disclose("secrets-absent", `${absent.length} location${absent.length === 1 ? "" : "s"} with nothing there`,
        `<table class="stack"><tbody>${absent.map(credentialRow).join("")}</tbody></table>`)
      : "";
  }
  const empty = $("noSecrets");
  if (empty) empty.hidden = rows.length !== 0 || !!state.environmentError;
  renderCatalogue();
}
