//! The chat's pure half: a small Markdown for what agents write, the rows a
//! conversation is drawn as, and what a message still on its way looks like.
//! Everything that comes from a conversation is escaped here, before any
//! markup of ours goes around it.

import { esc } from "./core.js";

// ---------------------------------------------------------------- Markdown

/// Bold, italics, code and links inside one line of `text`. Code and addresses
/// are set aside first, since what is in them is not markup, and put back once
/// the emphasis around them is done.
function inline(text) {
  const aside = [];
  const keep = (html) => `\uE000${aside.push(html) - 1}\uE001`;
  const linked = (href, label) => `<a href="${esc(href)}" target="_blank" rel="noopener noreferrer">${label}</a>`;
  const rest = String(text).replace(/[\uE000\uE001]/g, "")
    .replace(/(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)/g, (_, _ticks, code) => keep(`<code>${esc(code.replace(/^ (?=.*\S)| $/g, ""))}</code>`))
    // Only the web: a path in the repository leads nowhere from here, and
    // `javascript:` must not.
    .replace(/\[([^\]\n]+)\]\(([^)\s]+)\)/g, (_, label, href) => (/^https?:\/\//i.test(href) ? keep(linked(href, emphasis(esc(label)))) : label))
    .replace(/https?:\/\/[^\s<>()"'*\uE000]+[^\s<>()"'*.,;:!?\uE000]/g, (url) => keep(linked(url, esc(url))));
  let html = emphasis(esc(rest));
  // A link's label can hold code that was set aside before it.
  for (let n = 0; n < 3 && html.includes("\uE000"); n += 1) html = html.replace(/\uE000(\d+)\uE001/g, (_, at) => aside[at]);
  return html;
}

function emphasis(html) {
  return html
    .replace(/\*\*(?=\S)([^\n]*?\S)\*\*/g, "<b>$1</b>")
    .replace(/(^|[\s(])\*(?=[^\s*])([^*\n]*?[^\s*])\*(?=$|[\s).,;:!?])/g, "$1<i>$2</i>")
    .replace(/(^|[\s(])_(?=[^\s_])([^_\n]*?[^\s_])_(?=$|[\s).,;:!?])/g, "$1<i>$2</i>")
    .replace(/~~(?=\S)([^\n]*?\S)~~/g, "<s>$1</s>");
}

const ITEM = /^(\s*)([-*+]|\d{1,4}[.)])\s+(.*)$/;
const cells = (line) => line.trim().replace(/^\|/, "").replace(/\|$/, "").split(/(?<!\\)\|/).map((c) => c.trim().replace(/\\\|/g, "|"));
const isRule = (line) => /^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$/.test(line) && line.includes("|");

/// `items` as nested lists, by how far each is indented.
function listHtml(items) {
  let html = "", at = 0;
  const level = (indent) => {
    const tag = /\d/.test(items[at].mark) ? "ol" : "ul";
    const start = tag === "ol" ? parseInt(items[at].mark, 10) : 1;
    html += `<${tag}${start !== 1 ? ` start="${start}"` : ""}>`;
    while (at < items.length && items[at].indent >= indent) {
      html += `<li>${items[at].lines.map(inline).join("<br>")}`;
      at += 1;
      if (at < items.length && items[at].indent > indent + 1) level(items[at].indent);
      html += "</li>";
    }
    html += `</${tag}>`;
  };
  while (at < items.length) level(items[at].indent);
  return html;
}

/// The Markdown agents actually write -- headings, lists, tables, code,
/// quotes -- as HTML. Anything else stays the text it is. `depth`: how far a
/// quote in a quote still goes.
export function markdown(text, depth = 0) {
  const lines = String(text ?? "").replace(/\r\n?/g, "\n").split("\n");
  let html = "", i = 0;
  while (i < lines.length) {
    const line = lines[i];
    const fence = /^\s*(`{3,}|~{3,})/.exec(line);
    if (fence) {
      const body = [];
      for (i += 1; i < lines.length && !lines[i].trim().startsWith(fence[1]); i += 1) body.push(lines[i]);
      i += 1;
      html += `<pre><code>${esc(body.join("\n"))}</code></pre>`;
      continue;
    }
    if (!line.trim()) { i += 1; continue; }
    const heading = /^(#{1,6})\s+(.*?)\s*#*$/.exec(line);
    if (heading) { html += `<h4>${inline(heading[2])}</h4>`; i += 1; continue; }
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) { html += "<hr>"; i += 1; continue; }
    if (line.includes("|") && isRule(lines[i + 1] || "")) {
      const row = (tag, l) => `<tr>${cells(l).map((c) => `<${tag}>${inline(c)}</${tag}>`).join("")}</tr>`;
      html += `<div class="c-table"><table><thead>${row("th", line)}</thead><tbody>`;
      for (i += 2; i < lines.length && lines[i].includes("|") && lines[i].trim(); i += 1) html += row("td", lines[i]);
      html += "</tbody></table></div>";
      continue;
    }
    if (depth < 5 && /^\s*>/.test(line)) {
      const body = [];
      for (; i < lines.length && /^\s*>/.test(lines[i]); i += 1) body.push(lines[i].replace(/^\s*> ?/, ""));
      html += `<blockquote>${markdown(body.join("\n"), depth + 1)}</blockquote>`;
      continue;
    }
    if (ITEM.test(line)) {
      const items = [];
      while (i < lines.length) {
        const item = ITEM.exec(lines[i]);
        if (item) items.push({ indent: item[1].replace(/\t/g, "    ").length, mark: item[2], lines: [item[3]] });
        else if (lines[i].trim() && /^\s+/.test(lines[i])) items.at(-1).lines.push(lines[i].trim());
        // One empty line between two items is still one list.
        else if (!(lines[i].trim() === "" && ITEM.test(lines[i + 1] || ""))) break;
        i += 1;
      }
      html += listHtml(items);
      continue;
    }
    const body = [];
    for (; i < lines.length && lines[i].trim() && (!body.length || !startsBlock(lines, i)); i += 1) body.push(lines[i]);
    html += `<p>${body.map(inline).join("<br>")}</p>`;
  }
  return html;
}

function startsBlock(lines, i) {
  const line = lines[i];
  return /^\s*(`{3,}|~{3,})/.test(line) || /^#{1,6}\s/.test(line) || /^\s*>/.test(line) || ITEM.test(line)
    || (line.includes("|") && isRule(lines[i + 1] || ""));
}

// ------------------------------------------------------------ conversation

/// The messages as rows: each thing said is one, and what the agent did
/// between two of them is one row together. `key` names a row of steps across
/// redraws, so one the reader opened stays open.
export function chatRows(messages) {
  const rows = [];
  for (const m of messages || []) {
    if (m.from !== "tool") { rows.push({ kind: m.from, text: m.text, at: m.at }); continue; }
    const last = rows.at(-1);
    if (last?.kind === "steps") last.steps.push(m);
    else rows.push({ kind: "steps", key: `${m.at || ""}:${m.tool}:${m.text}`, steps: [m] });
  }
  return rows;
}

const same = (text) => String(text).replace(/\s+/g, " ").trim();

const persons = (messages) => (messages || []).filter((m) => m.from === "person");

/// What a message just sent is held against: how often the conversation has it
/// already.
export function sentNow(text, messages, now = Date.now()) {
  return { text, at: now, before: persons(messages).filter((m) => same(m.text) === same(text)).length };
}

/// The ones the conversation does not show yet. A harness writes a message
/// down when it takes it, so one sent while it works waits; one that never
/// appears (a command the harness keeps to itself) goes after a minute of an
/// idle agent.
export function stillWaiting(sent, messages, { activity, now = Date.now() } = {}) {
  return sent.filter((s) => persons(messages).filter((m) => same(m.text) === same(s.text)).length <= s.before
    && !(activity === "idle" && now - s.at > 60_000));
}

/// How long until the next look: often while something is happening.
export function pollAfter(activity, waiting) {
  return waiting || activity === "working" || activity === "blocked" ? 1500 : 3000;
}

/// What the box and its buttons say in each state.
export function composer(activity, up) {
  if (!up) return { note: "Not up, so nobody reads this. Start it first.", send: "Send", disabled: true };
  if (activity === "blocked") {
    return { note: "It is asking something. Answer with the keys; text you write goes to its screen without Enter.", send: "Type", keys: true };
  }
  if (activity === "working") return { note: "It is working. It reads your message as soon as it can.", send: "Send", interrupt: true };
  if (activity === "idle") return { note: "", send: "Send" };
  return { note: "It is not ready for a message.", send: "Send", disabled: true };
}

/// The keys a question on the screen is answered with.
export const ANSWER_KEYS = [
  ["ArrowUp", "↑", "Up"], ["ArrowDown", "↓", "Down"], ["ArrowLeft", "←", "Left"], ["ArrowRight", "→", "Right"],
  ["Tab", "Tab", "Tab"], [" ", "Space", "Space"], ["Enter", "Enter", "Enter"], ["Escape", "Esc", "Escape"],
];
