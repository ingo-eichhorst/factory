import test from "node:test";
import assert from "node:assert/strict";
import { ANSWER_KEYS, chatRows, composer, markdown, pollAfter, sentNow, stillWaiting } from "../js/chat-model.js";
import { KEYS } from "../js/terminal.js";

test("nothing from a conversation becomes markup of its own", () => {
  assert.equal(markdown('<img src=x onerror="x()">'), "<p>&lt;img src=x onerror=&quot;x()&quot;&gt;</p>");
  assert.equal(markdown("`<b>`"), "<p><code>&lt;b&gt;</code></p>");
  assert.equal(markdown("```html\n<script>1</script>\n```"), "<pre><code>&lt;script&gt;1&lt;/script&gt;</code></pre>");
  assert.equal(markdown("[x](javascript:alert)"), "<p>x</p>", "only the web is linked");
  const sly = markdown('[x](https://a.b/"onmouseover="y)');
  assert.ok(!/"onmouseover/.test(sly), sly);
  for (const text of ["| <i>a</i> | b |\n|---|---|\n| <i>c</i> | d |", "- <i>a</i>", "> <i>a</i>", "# <i>a</i>", "**<i>a</i>**"]) {
    assert.ok(!markdown(text).includes("<i>"), text);
  }
});

test("what agents write reads as they meant it", () => {
  assert.equal(markdown("## Done\nIt **works** in `a_b_c`, *really*.\nsnake_case_name and 2 * 3 * 4"),
    "<h4>Done</h4><p>It <b>works</b> in <code>a_b_c</code>, <i>really</i>.<br>snake_case_name and 2 * 3 * 4</p>");
  assert.equal(markdown("**`.factory/`** and *`x`* and ``a`b`` \uE0000\uE001"),
    "<p><b><code>.factory/</code></b> and <i><code>x</code></i> and <code>a`b</code> 0</p>");
  assert.equal(markdown("[`a.rs`](https://y.org) [`b.rs`](src/b.rs)"),
    '<p><a href="https://y.org" target="_blank" rel="noopener noreferrer"><code>a.rs</code></a> <code>b.rs</code></p>');
  assert.equal(markdown("See https://x.org/a_b_c. Or [this](https://y.org/z)."),
    '<p>See <a href="https://x.org/a_b_c" target="_blank" rel="noopener noreferrer">https://x.org/a_b_c</a>. Or <a href="https://y.org/z" target="_blank" rel="noopener noreferrer">this</a>.</p>');
  assert.equal(markdown("1. one\n   more\n2. two\n   - deep\n   - deeper\n3. three\n\nafter"),
    "<ol><li>one<br>more</li><li>two<ul><li>deep</li><li>deeper</li></ul></li><li>three</li></ol><p>after</p>");
  assert.equal(markdown("text:\n- a\n\n- b"), "<p>text:</p><ul><li>a</li><li>b</li></ul>");
  assert.equal(markdown("3. go on"), '<ol start="3"><li>go on</li></ol>');
  assert.equal(markdown("| a | b |\n|---|:-:|\n| 1 | x \\| y |\nend"),
    '<div class="c-table"><table><thead><tr><th>a</th><th>b</th></tr></thead><tbody><tr><td>1</td><td>x | y</td></tr></tbody></table></div><p>end</p>');
  assert.equal(markdown("> said\n> twice\n\n---"), "<blockquote><p>said<br>twice</p></blockquote><hr>");
  assert.equal(markdown("```\nnever closed"), "<pre><code>never closed</code></pre>");
  assert.equal(markdown(null), "");
});

test("odd text ends, whatever it is", () => {
  const began = Date.now();
  for (const text of [">".repeat(40_000), "**a".repeat(13_000), "|".repeat(40_000), "- ".repeat(20_000), "`".repeat(40_000), " ".repeat(40_000), "[".repeat(40_000), "_a ".repeat(13_000), "#".repeat(40_000)]) {
    assert.equal(typeof markdown(text), "string");
  }
  assert.ok(Date.now() - began < 5000, `${Date.now() - began} ms`);
});

test("what was done between two things said is one row", () => {
  const tool = (text) => ({ from: "tool", tool: "Bash", text, at: "t" });
  const rows = chatRows([{ from: "person", text: "go" }, tool("a"), tool("b"), { from: "agent", text: "done" }, tool("c")]);
  assert.deepEqual(rows.map((r) => [r.kind, r.steps?.length]), [["person", undefined], ["steps", 2], ["agent", undefined], ["steps", 1]]);
  const more = chatRows([tool("a"), tool("b"), tool("c")]);
  assert.equal(more[0].key, rows[1].key, "a row that grew is still the same row");
  assert.deepEqual(chatRows(null), []);
});

test("a message stays on its way until the conversation has it once more", () => {
  const said = [{ from: "person", text: "go on" }, { from: "agent", text: "go on" }];
  const sent = [sentNow("go  on\n", said, 0)];
  assert.equal(stillWaiting(sent, said, { activity: "working", now: 600_000 }).length, 1, "the earlier one is not this one");
  assert.equal(stillWaiting(sent, said, { activity: "idle", now: 5_000 }).length, 1);
  assert.equal(stillWaiting(sent, said, { activity: "idle", now: 61_000 }).length, 0, "it will not come any more");
  assert.equal(stillWaiting(sent, [...said, { from: "person", text: "go on" }], { activity: "working", now: 1 }).length, 0);
});

test("the box says what a message does now", () => {
  assert.deepEqual(composer("idle", true), { note: "", send: "Send" });
  assert.equal(composer("working", true).interrupt, true);
  const asked = composer("blocked", true);
  assert.deepEqual([asked.send, asked.keys, asked.disabled], ["Type", true, undefined]);
  for (const [activity, up] of [["idle", false], ["unknown", true], ["starting", true]]) assert.equal(composer(activity, up).disabled, true, activity);
  for (const [key] of ANSWER_KEYS) assert.ok(KEYS[key] || key.length === 1, key);
  assert.ok(pollAfter("working", 0) < pollAfter("idle", 0));
  assert.equal(pollAfter("idle", 1), pollAfter("working", 0));
});
