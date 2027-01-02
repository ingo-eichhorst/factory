//! The words beside the site plan (#413): the strip of problems above the
//! drawing and the drawer over its edge, as markup. Everything that is named
//! is a link (#415): a task opens the task and an agent the agent, over the
//! plan; `data-go` also says where the camera flies behind it.
//!
//! Everything here is also said by the drawing; this is where it can be read,
//! and reached from the keyboard.

import { esc, statusBadge } from "./core.js";
import { agentLink, fold, num, paged, scopeLink, taskLink, timeText } from "./ui.js";
import { layerHref as layerHrefOf } from "./scopes.js";
import { agentLayer, taskLayer } from "./ui-model.js";
import { toneOf, wordsOf, quietWaiting, ageText, agentState } from "./site-work.js";

/// The layer a problem is about: the task that is stuck, or the agent when it
/// is about an agent. `null` when it names neither.
export const layerOfRow = (r) => (r.task_id ? taskLayer(r.task_id, r.run_id) : r.agent && r.scope ? agentLayer(r.scope, r.agent) : null);

const fly = (key) => (key ? ` data-go="${esc(key)}"` : "");

/// Worst first, as the Inbox orders them: the worst few and how many more
/// there are, until asked.
export function stripHtml(rows, known, keyFor) {
  if (!known) return `<span class="calm">The attention list could not be read, so what is stuck is not known.</span>`;
  if (!rows.length) return "";
  const chips = rows.map((r) => {
    const layer = layerOfRow(r);
    const body = `<span class="where">${esc(r.scope || r.agent || "the site")}</span> ${esc(wordsOf(r))} · ${ageText(r.age)}
    ${r.title ? `<span class="what">${esc(r.title)}</span>` : ""}`;
    const cls = `chip ${toneOf(r)}`;
    // A chip is one link: whatever its title names is read on the task.
    return layer
      ? `<a class="${cls}" href="${esc(layerHrefOf(layer))}" data-layer="${esc(JSON.stringify(layer))}"${fly(keyFor(r.scope))}>${body}</a>`
      : `<button type="button" class="${cls}"${fly(keyFor(r.scope))}>${body}</button>`;
  }).join("");
  // Four fit on a desk, two on a phone; the rest wait behind one button.
  return rows.length > 2
    ? `${chips}<button type="button" class="chip more${rows.length > 4 ? "" : " narrow-only"}" data-more><span class="wide">${num(rows.length - 4)} more</span><span class="narrow">${num(rows.length - 2)} more</span></button>`
    : chips;
}

const section = (title, body) => (body ? `<div class="sd-sec"><h4>${title}</h4>${body}</div>` : "");
const none = (text) => `<p class="sub">${esc(text)}</p>`;
const row = (key, top, sub, tone = "") => `<div class="job ${tone}"${fly(key)}>
  <span class="jt">${top}</span>${sub ? `<span class="sub">${sub}</span>` : ""}</div>`;

/// The task's own title as the link, or the agent's name, or the words alone.
function problemTitle(r) {
  if (r.task_id) return taskLink(r.task_id, r.run_id, { label: r.title || wordsOf(r), scope: r.scope });
  if (r.agent) return agentLink(r.scope, r.agent, { label: r.title || r.agent });
  return esc(r.title || wordsOf(r));
}

const taskRow = (t, keyFor, sub) => row(keyFor(t.scope), taskLink(t.id ?? t.task_id, t.run_id, { label: t.title ?? t.task_title, scope: t.scope }), sub);

/// One tab of the drawer, for one place or the whole site. `name` is the
/// place's scope, `null` for the site.
export function drawerHtml(tab, { name, runs, rows, at, waiting, done, agents, open, keyFor, about }) {
  const here = (other) => (other === name ? "" : `${scopeLink(other)} · `);
  if (tab === "work") {
    const trouble = rows.map((r) => `${row(keyFor(r.scope), problemTitle(r), `${r.scope && r.scope !== name ? `${scopeLink(r.scope)} · ` : ""}${esc(wordsOf(r))} · ${ageText(r.age)}`, toneOf(r))}${
      // The reason folds on its own, outside the row's link.
      r.reason ? `<div class="why ${toneOf(r)}">${fold(r.reason, 3, `why:${r.key}`, { scope: r.scope })}</div>` : ""}`).join("");
    const working = at.map(({ run, note }) => row(keyFor(run.scope),
      taskLink(run.task_id, run.run_id, { label: run.task_title, scope: run.scope }),
      `${statusBadge(run.status)} ${agentLink(run.scope, run.agent)} · ${here(run.scope)}${esc(note)} · ${ageText((Date.now() - Date.parse(run.started_at)) / 1000)}${run.late ? `<br>${esc(run.late)}` : ""}`)).join("");
    return section("Needs attention", trouble) + (section("Working now", working) || (trouble ? "" : none("Nothing is running here.")));
  }
  if (tab === "waiting") {
    const list = paged(`site:waiting:${name}`, waiting.crates);
    const due = list.rows.map((t) => taskRow(t, keyFor, `${here(t.scope)}${statusBadge(t.status)} to start`)).join("");
    const quiet = quietWaiting(waiting).map(none).join("");
    return due || quiet ? due + list.more + quiet : none("Nothing is waiting to start.");
  }
  if (tab === "done") {
    const list = paged(`site:done:${name}`, done);
    return done.length ? list.rows.map((t) => taskRow(t, keyFor, `${here(t.scope)}${timeText(t.updated_at)}`)).join("") + list.more
      : none("Nothing finished today.");
  }
  if (tab === "agents") {
    const list = paged(`site:agents:${name}`, agents);
    const items = list.rows.map(({ agent, scope }) => {
      const does = agentState(agent, scope, open);
      return `<li><span>${agentLink(scope, agent.name)} <span class="sub">${scope === name ? "" : scopeLink(scope)}</span></span><span class="sub${does === "does not start" ? " down" : ""}">${does}</span>${agent.error ? `<div class="err">${fold(agent.error)}</div>` : ""}</li>`;
    }).join("");
    return items ? `<ul class="hands">${items}</ul>${list.more}` : none("No agents are declared here.");
  }
  return about;
}

/// The order agents are listed in: what needs a look, then who is at work.
export function agentsHere(scopes, open, within) {
  const rank = { "does not start": 0, "waits for you": 1, "answered, not picked up yet": 2, working: 3, free: 4, "starts when needed": 5 };
  return scopes.filter((s) => !within || within.has(s.name))
    // The bare default harness is shown only while it is actually working.
    .flatMap((s) => s.agents
      .filter((a) => a.declared || open.some((r) => r.scope === s.name && r.agent === a.name && !r.ended_at))
      .map((agent) => ({ agent, scope: s.name })))
    .sort((a, b) => rank[agentState(a.agent, a.scope, open)] - rank[agentState(b.agent, b.scope, open)]);
}

const count = (n, one) => `${num(n)} ${n === 1 ? one : `${one}s`}`;
const bytes = (b) => (b >= 1048576 ? `${num(b / 1048576, 1)} MB` : `${num(b / 1024, 0)} KB`);

export function aboutHtml(figures, rooms) {
  if (!figures) return none("Nothing has been read about this place yet.");
  const m = figures.metrics, b = figures.building;
  const from = { config: "named in the scope's config", contents: "picked from its files", unknown: "nothing to pick from" }[b.from];
  const size = m.known
    ? `${count(m.files, "file")} · ${count(m.directories, "folder")} · ${bytes(m.bytes)}${m.truncated ? " — counted to the walk's limit, so at least this much" : ""}`
    : "Size not recorded: the directory could not be read.";
  return `<div class="about">
    <div class="sub">${esc(b.kind)}: ${from}.</div>
    ${b.note ? `<div class="sub warn">${esc(b.note)}</div>` : ""}
    <div class="sub">${size}</div>
    ${rooms ? `<div class="sub">Rooms are its largest folders; their sizes are only roughly to scale.</div>` : ""}</div>`;
}

/// The whole site in numbers.
export function siteAboutHtml(site) {
  return `<div class="about"><div class="sub">${[count(site.areas.filter((a) => a.id != null).length, "area"), count(site.buildings.length, "building"), count(site.yards.length, "yard")].join(" · ")}</div>
    <div class="sub">Pick a building, a yard or an area on the drawing for its own.</div></div>`;
}
