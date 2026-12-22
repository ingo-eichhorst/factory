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
