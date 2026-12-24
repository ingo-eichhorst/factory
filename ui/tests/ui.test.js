import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { state } from "../js/core.js";
import { exactSpan, foldHtml, formatNum, formatRelative, formatTime, menuHtml, menuKey, relativeTo, shortIdHtml, tickSpan, timeHtml } from "../js/ui-model.js";
// No document here at all: importing the module must not need one.
import { fold, menu, num, relPath, shortId, timeText, toast } from "../js/ui.js";

const page = readFileSync(new URL("../index.html", import.meta.url), "utf8");
const css = readFileSync(new URL("../app.css", import.meta.url), "utf8");

// Local parts in, local parts out: the same answer in every time zone.
const at = (y, m, d, h, min) => new Date(y, m - 1, d, h, min).toISOString();
const NOW = new Date(2026, 11, 22, 12, 0);

test("a time is short and local, and names the year only when it is not this one", () => {
  assert.equal(formatTime(at(2026, 12, 22, 11, 55), NOW), "22 Dec, 11:55");
  assert.equal(formatTime(at(2025, 1, 3, 4, 5), NOW), "3 Jan 2025, 04:05");
  for (const none of [null, undefined, "", "not a date"]) assert.equal(formatTime(none, NOW), "—");
});

test("a relative time reads both ways", () => {
  assert.equal(formatRelative(at(2026, 12, 22, 12, 0), NOW), "just now");
  assert.equal(formatRelative(at(2026, 12, 22, 11, 55), NOW), "5m ago");
  assert.equal(formatRelative(at(2026, 12, 22, 15, 0), NOW), "in 3h");
  assert.equal(formatRelative(at(2026, 12, 10, 12, 0), NOW), "12d ago");
});

test("a measured time is exact to the second", () => {
  const spans = [[0, "0s"], [59.4, "59s"], [59.6, "1m 00s"], [94.4, "1m 34s"], [120, "2m 00s"], [1289.83, "21m 30s"], [3725, "1h 02m 05s"], [3600, "1h 00m 00s"]];
  for (const [secs, text] of spans) assert.equal(exactSpan(secs), text);
  for (const none of [null, undefined, NaN]) assert.equal(exactSpan(none), "—");
  assert.deepEqual([0, 30, 300, 5400, 3600].map(tickSpan), ["0", "30s", "5m", "1h 30m", "1h"]);
});

test("the exact stamp stays in the tooltip", () => {
  const iso = "2026-12-22T10:55:32.485570Z";
  const html = timeHtml(iso, {}, NOW);
  assert.match(html, new RegExp(`<time datetime="${iso}" title="${iso}">`));
  assert.match(timeText(iso, { relative: true }), /title="2026-12-22T10:55:32\.485570Z"/);
  assert.equal(timeText(null), "—");
});

test("numbers are rounded, and something small is never shown as nothing", () => {
  assert.equal(formatNum(0.0971230215827339), "0.1");
  assert.equal(formatNum(1234.5678), "1,234.57");
  assert.equal(formatNum(0.0012345), "0.0012");
  assert.equal(formatNum(3, 0), "3");
  assert.equal(formatNum(0), "0");
  for (const none of [null, undefined, "", NaN, Infinity]) assert.equal(num(none), "—");
});

test("a path is read from the instance root, on segment boundaries", () => {
  assert.equal(relativeTo("/a/root/projects/x", "/a/root"), "projects/x");
  assert.equal(relativeTo("/a/root", "/a/root/"), ".");
  assert.equal(relativeTo("/a/root-x/y", "/a/root"), "/a/root-x/y");
  assert.equal(relativeTo("/a/b", ""), "/a/b");
  state.root = "/a/root";
  assert.equal(relPath("/a/root/<b>"), "&lt;b&gt;");
});

test("a short id keeps the whole one to copy", () => {
  const html = shortId("ecaf208d-4477-4926-99d9-253566000000");
  assert.match(html, />ecaf208d<\/button>$/);
  assert.match(html, /data-copy-id="ecaf208d-4477-4926-99d9-253566000000"/);
  assert.match(shortIdHtml(`"><img>`), /data-copy-id="&quot;&gt;&lt;img&gt;"/);
  assert.equal(shortId(""), "—");
});

test("a menu carries its items' action and data, escaped, and can be told from another", () => {
  const items = [
    { label: "Edit <it>", action: "edit", data: { taskId: `a"b`, "bad name": "x" } },
    false,
    { label: "Delete", action: "delete", danger: true, disabled: true, title: "Not while running" },
  ];
  const html = menu(items);
  assert.match(html, /aria-haspopup="menu" aria-expanded="false" aria-label="More actions"/);
  assert.match(html, /data-action="edit" data-task-id="a&quot;b">Edit &lt;it&gt;</);
  assert.doesNotMatch(html, /data-bad/);
  assert.match(html, /class="menu-item danger" data-action="delete" title="Not while running" disabled/);
  assert.equal(menuHtml([]), "");
  assert.notEqual(menuKey(items.filter(Boolean)), menuKey([{ action: "edit", data: { taskId: "other" } }]));
});

test("blank lines take no room in a closed fold, and none of the text is lost (#403)", () => {
  const text = "\n\nfirst\n\n\n  \nsecond\r\n\r\nthird <b>\n\n";
  const html = foldHtml(text, 2, "k", false);
  const drawn = html.match(/<div class="fold-text"[^>]*>([\s\S]*?)<\/div>/)[1];
  const unescaped = (s) => s.replaceAll("&lt;", "<").replaceAll("&gt;", ">");
  // What the opened fold shows: every character, hidden spans included.
  assert.equal(unescaped(drawn.replace(/<\/?span[^>]*>/g, "")), text);
  // What the closed one shows: the hidden spans gone.
  assert.equal(unescaped(drawn.replace(/<span class="fold-gap">[\s\S]*?<\/span>/g, "")), "first\nsecond\r\nthird <b>");
  assert.ok(!foldHtml("one\ntwo", 2, "k", false).includes("fold-gap"), "single line breaks stay");
});

test("a fold starts closed with its button hidden until the page finds an overflow", () => {
  const html = fold("<script>", 3);
  assert.match(html, /style="--fold:3">&lt;script&gt;<\/div>/);
  assert.match(html, /aria-expanded="false" hidden>Show more/);
  assert.match(foldHtml("x", 2, "k", true), /class="fold open" data-fold-key="k".*>Show less</);
});

test("a toast with no page to show it on is not an error", () => {
  toast("nothing to see");
});

test("the page has a live region for toasts and a theme switch named for its action", () => {
  assert.match(page, /<div id="toasts" role="status" aria-live="polite"><\/div>/);
  assert.match(page, /id="theme" type="button" aria-label="Switch to light theme"/);
});

test("nothing asks through the browser's own dialogs", () => {
  const dir = new URL("../js/", import.meta.url);
  for (const name of ["agents", "bench-runs", "datasets", "roles", "workflows", "dashboard"]) {
    const code = readFileSync(new URL(`${name}.js`, dir), "utf8").replace(/^\s*\/\/.*$/gm, "");
    assert.doesNotMatch(code, /(?<![.\w])(alert|confirm|prompt)\(|window\.(alert|confirm|prompt)\(/, name);
  }
});

test("no stylesheet text is set below the type scale", () => {
  // Rules that set `fill` draw SVG text, which the scale does not cover.
  for (const [, selector, body] of css.matchAll(/([^{}]*)\{([^{}]*)\}/g)) {
    if (/fill\s*:|ring-text/.test(selector + body)) continue;
    for (const [, px] of body.matchAll(/font(?:-size)?:[^;]*?\b([0-9.]+)px/g)) {
      assert.ok(Number(px) >= 11, `${selector.trim()} sets ${px}px`);
    }
  }
});
