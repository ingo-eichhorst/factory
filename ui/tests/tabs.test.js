//! Every tab has something to show (#415): a definition names the elements it
//! hides, or its page draws again when the tab changes.

import { test } from "node:test";
import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";

const js = new URL("../js/", import.meta.url);
const sources = Object.fromEntries(readdirSync(js).filter((f) => f.endsWith(".js"))
  .map((f) => [f, readFileSync(new URL(f, js), "utf8")]));

/// Pages whose tabs are filled by drawing again, and where that is wired.
const REDRAWS = { dashboardTabs: /addEventListener\("ui-tab"/, inboxTabs: /addEventListener\("ui-tab"/ };

/// The text of the call starting at `open`, to its closing bracket.
function call(source, open) {
  let depth = 0;
  for (let i = open; i < source.length; i++) {
    if (source[i] === "(") depth++;
    else if (source[i] === ")" && --depth === 0) return source.slice(open, i + 1);
  }
  throw new Error("unbalanced call");
}

test("each tab definition names an element, or its page redraws on ui-tab", () => {
  const seen = new Set();
  for (const [file, source] of Object.entries(sources)) {
    for (const match of source.matchAll(/(\w+Tabs)\.apply\(/g)) {
      const name = match[1];
      const text = call(source, match.index + match[0].length - 1);
      seen.add(name);
      if (REDRAWS[name]) {
        assert.ok(Object.values(sources).some((s) => REDRAWS[name].test(s)), `${name} is never redrawn`);
        continue;
      }
      // A `tab("id", …)` helper stands for one definition and supplies `els`.
      if (text.includes("...tab(")) {
        assert.match(source, /const tab = [\s\S]{0,300}?els/, `${file}: tab() names no element`);
        continue;
      }
      for (const def of text.split(/\bid: /).slice(1)) {
        assert.match(def, /\bels: \[/, `${file}: the ${name} tab ${def.split(",")[0]} names no element`);
      }
    }
  }
  assert.ok(seen.size >= 18, `only ${seen.size} tab bars were found`);
});

// The boxes of a page are its sections. One tab holds one, or views of one
// that the page's own switch shows one at a time (Goals, Quality).
test("no tab holds two boxes", () => {
  const named = new Set();
  for (const source of Object.values(sources)) {
    for (const [, els] of source.matchAll(/\bels: \[([^\]]*)\]/g)) {
      for (const [, id] of els.matchAll(/\$\("([\w-]+)"\)/g)) named.add(id);
    }
  }
  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  const open = [];
  const boxes = new Map();
  for (const [, closing, tag, attributes] of html.replace(/<!--[\s\S]*?-->/g, "").matchAll(/<(\/?)(div|section)\b([^>]*)>/g)) {
    if (closing) { open.pop(); continue; }
    const id = /\bid="([^"]+)"/.exec(attributes)?.[1];
    if (tag === "section") {
      const tab = [...open, id].reverse().find((i) => named.has(i));
      if (tab && !/^(goal-objectives|qa-attributes)$/.test(tab)) boxes.set(tab, (boxes.get(tab) || 0) + 1);
    }
    open.push(id);
  }
  assert.ok(boxes.size > 5, "the walk found no boxes");
  assert.deepEqual([...boxes].filter(([, count]) => count > 1), []);
});
