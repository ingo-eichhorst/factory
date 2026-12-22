//! The words beside the site plan (#413): the strip of problems above the
//! drawing and the panel next to it, as markup. Each row says what a click
//! does: `data-go` flies to a place, `data-task` opens a task.
//!
//! Everything here is also said by the drawing; this is where it can be read,
//! and reached from the keyboard.

import { esc, statusBadge } from "./core.js";
import { fold, num, relPath, timeText } from "./ui.js";
import { sentence, toneOf, wordsOf, quietWaiting, ageText, agentState } from "./site-work.js";

const go = (key, task) => (key ? ` data-go="${esc(key)}"` : task ? ` data-task="${esc(task)}"` : " disabled");

/// Worst first, as the Inbox orders them. A phone shows the two worst and how
/// many more there are, until asked.
export function stripHtml(rows, known, keyFor) {
  if (!known) return `<span class="calm">The attention list could not be read, so what is stuck is not known.</span>`;
  if (!rows.length) return `<span class="calm">Nothing is stuck</span>`;
  const chips = rows.map((r) => `<button type="button" class="chip ${toneOf(r)}"${go(keyFor(r.scope), r.task_id)}>
    <span class="where">${esc(r.scope || r.agent || "the site")}</span> ${esc(wordsOf(r))} · ${ageText(r.age)}
    ${r.title ? `<span class="what">${esc(r.title)}</span>` : ""}</button>`).join("");
  return rows.length > 2 ? `${chips}<button type="button" class="chip more" data-more>${num(rows.length - 2)} more</button>` : chips;
}

const section = (title, body) => (body ? `<div class="agent"><div class="line"><span class="nm">${title}</span></div>${body}</div>` : "");

const row = (attrs, top, sub, tone = "") => `<button type="button" class="job ${tone}"${attrs}>
  <span class="jt">${top}</span>${sub ? `<span class="sub">${sub}</span>` : ""}</button>`;

/// One place's problems, each with the reason the agent or the daemon gave.
/// The reason folds on its own, outside the row's button.
const attention = (rows, keyFor) => section("Needs attention", rows.map((r) => `${row(
  go(keyFor(r.scope), r.task_id),
  `${esc(r.title || r.agent || wordsOf(r))}`,
  `${esc(wordsOf(r))} · ${ageText(r.age)}`,
  toneOf(r),
)}${r.reason ? `<div class="why ${toneOf(r)}">${fold(r.reason, 3, `why:${r.key}`)}</div>` : ""}`).join(""));

/// `open` is what a click does: fly there from the summary, open the task once
/// there.
const working = (list, open) => section("Working now", list.map(({ run, note }) => row(
  open(run),
  `${esc(run.task_title)}`,
  `${statusBadge(run.status)} ${esc(run.agent)} · ${esc(run.scope)}, ${esc(note)} · ${ageText((Date.now() - Date.parse(run.started_at)) / 1000)}`,
)).join(""));

const more = (n, shown) => (n > shown ? `<div class="sub">and ${num(n - shown)} more</div>` : "");
const grey = (lines) => lines.map((line) => `<div class="sub">${esc(line)}</div>`).join("");

const finished = (tasks, open) => section("Finished today", tasks.slice(0, 5).map((t) => row(
  open(t), esc(t.title), `${esc(t.scope)} · ${timeText(t.updated_at)}`,
)).join("") + more(tasks.length, 5));

/// Nothing selected: the whole site. Its problems are the strip's, above the
/// drawing, so here only the sentence counts them.
export function summaryHtml({ runs, rows, known, at, waiting, done, keyFor }) {
  const due = waiting.crates.slice(0, 6).map((t) => row(go(keyFor(t.scope), t.id), esc(t.title), `${esc(t.scope)} · to start`)).join("");
  return `<div class="scope">
    <p class="say">${esc(sentence(runs, rows, known))}</p>
    ${working(at, (run) => go(keyFor(run.scope), run.task_id))}
    ${section("Waiting", due + more(waiting.crates.length, 6) + grey(quietWaiting(waiting)))}
    ${finished(done, (t) => go(keyFor(t.scope), t.id))}
  </div>`;
}

const task = (t) => go(null, t.id ?? t.task_id);

/// One building, yard or area. `what` says which; the rest is that place's.
export function placeHtml({ scope, what, runs, rows, known, at, waiting, done, about, keyFor, open }) {
  const path = relPath(scope.path);
  // The bare default harness is shown only while it is actually working.
  const agents = scope.agents.filter((a) => a.declared || open.some((r) => r.scope === scope.name && r.agent === a.name && !r.ended_at));
  const due = waiting.crates.slice(0, 8).map((t) => row(task(t), esc(t.title), `${statusBadge(t.status)} to start`)).join("");
  return `<div class="scope"><div class="head"><h3>${esc(scope.name)}</h3>
      <span class="sub">${esc(what)}${path && path !== "." ? ` · ${path}` : ""}</span></div>
    <p class="say">${esc(sentence(runs, rows, known))}</p>
    ${attention(rows, (name) => (name === scope.name ? null : keyFor(name)))}
    ${working(at, (run) => go(null, run.task_id))}
    ${section("Waiting", due + more(waiting.crates.length, 8) + grey(quietWaiting(waiting)))}
    ${finished(done, task)}
    ${section("Agents", agents.length ? `<ul class="hands">${agents.map((a) => {
      const does = agentState(a, scope.name, open);
      return `<li><span>${esc(a.name)}</span><span class="sub${does === "does not start" ? " down" : ""}">${does}</span>${a.error ? `<div class="err">${fold(a.error)}</div>` : ""}</li>`;
    }).join("")}</ul>` : "")}
    <div class="agent">${about}</div></div>`;
}

const count = (n, one) => `${num(n)} ${n === 1 ? one : `${one}s`}`;
const bytes = (b) => (b >= 1048576 ? `${num(b / 1048576, 1)} MB` : `${num(b / 1024, 0)} KB`);

export function aboutHtml(figures, rooms) {
  if (!figures) return "";
  const m = figures.metrics, b = figures.building;
  const from = { config: "named in the scope's config", contents: "picked from its files", unknown: "nothing to pick from" }[b.from];
  const size = m.known
    ? `${count(m.files, "file")} · ${count(m.directories, "folder")} · ${bytes(m.bytes)}${m.truncated ? " — counted to the walk's limit, so at least this much" : ""}`
    : "Size not recorded: the directory could not be read.";
  return `<details class="about"><summary>About this building</summary>
    <div class="sub">${esc(b.kind)}: ${from}.</div>
    ${b.note ? `<div class="sub warn">${esc(b.note)}</div>` : ""}
    <div class="sub">${size}</div>
    ${rooms ? `<div class="sub">Rooms are its largest folders; their sizes are only roughly to scale.</div>` : ""}</details>`;
}
