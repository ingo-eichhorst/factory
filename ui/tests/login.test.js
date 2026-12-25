import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { formHtml, freshAddress, loggedIn, sendPassword, wireForm } from "../js/login-form.js";

const answer = (status, body, headers = {}) => ({
  ok: status < 300, status, headers: new Headers(headers), json: async () => body,
});

test("the form is one a password manager knows", () => {
  const html = formHtml();
  assert.match(html, /<form [^>]*method="post"/, "never a GET, which would put the password into the address");
  assert.match(html, /type="password" autocomplete="current-password"/);
  assert.match(html, /autocomplete="username"/);
});

test("the login page loads only what is served without a login", () => {
  const page = readFileSync(new URL("../login.html", import.meta.url), "utf8");
  assert.doesNotMatch(page, /js\/(app|core)\.js/);
  assert.doesNotMatch(page, /<script>/, "no inline script for the CSP to refuse");
  for (const file of ["login.js", "login-form.js"]) {
    const source = readFileSync(new URL(`../js/${file}`, import.meta.url), "utf8");
    for (const [, from] of source.matchAll(/^import .* from "(.*)";$/gm)) assert.equal(from, "./login-form.js");
  }
});

test("a password is posted as JSON and the answer says what to do next", async () => {
  let sent;
  const ok = await sendPassword("it's \"this\"", async (path, opts) => { sent = { path, ...opts }; return answer(200, { status: "ok" }); });
  assert.deepEqual(ok, { in: true });
  assert.equal(sent.path, "/api/login");
  assert.equal(sent.method, "POST");
  assert.deepEqual(JSON.parse(sent.body), { password: "it's \"this\"" });

  const slow = await sendPassword("x", async () => answer(429, { status: "error", message: "Try again in 8 s." }, { "retry-after": "8" }));
  assert.deepEqual(slow, { in: false, message: "Try again in 8 s.", wait: 8 });
  const gone = await sendPassword("x", async () => { throw new TypeError("network"); });
  assert.equal(gone.in, false);
  assert.match(gone.message, /does not answer/);
});

function fakeForm() {
  const parts = {
    "#login-password": { value: "wrong", focused: 0, focus() { this.focused += 1; } },
    button: { disabled: false },
    ".login-err": { hidden: true, textContent: "" },
  };
  return { parts, querySelector: (q) => parts[q] };
}

test("a wrong password is cleared, said and waited for; the right one goes on", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const form = fakeForm();
  const { "#login-password": field, button, ".login-err": error } = form.parts;
  let done = 0;
  const answers = [{ in: false, message: "That is not the password.", wait: 2 }, { in: true }];
  wireForm(form, () => { done += 1; }, async () => answers.shift());
  const press = () => form.onsubmit({ preventDefault() {} });

  await press();
  assert.equal(field.value, "");
  assert.equal(error.textContent, "That is not the password.");
  assert.equal(error.hidden, false);
  await press();
  assert.equal(answers.length, 1, "nothing is sent during the wait");
  t.mock.timers.tick(2000);
  await press();
  assert.equal(done, 1);
});

test("after a login the page asked for is loaded anew, at an address not used before", () => {
  const first = freshAddress("#ai-cards/dir/policy", 1000), second = freshAddress("#ai-cards/dir/policy", 1001);
  assert.match(first, /^\/\?at=\w+#ai-cards\/dir\/policy$/);
  assert.notEqual(first, second, "the same address with a hash is no request at all");
});

test("a login is only believed when the daemon says so", async () => {
  assert.equal(await loggedIn(async () => answer(200, {})), true);
  assert.equal(await loggedIn(async () => answer(401, {})), false);
  assert.equal(await loggedIn(async () => { throw new TypeError("network"); }), false);
});

test("the login card offers both ways out, or says how to set a password", async () => {
  const { loginCard } = await import("../js/infrastructure.js");
  const card = loginCard({ password_set: true, password_changed_at: "2026-12-01T10:00:00Z", sessions: 2, expires_at: "2027-01-01T10:00:00Z" });
  assert.match(card, /data-logout="here"/);
  assert.match(card, /data-logout="everywhere"/);
  const none = loginCard({ password_set: false, sessions: 0 });
  assert.match(none, /factory login set-password/);
  assert.doesNotMatch(none, /data-logout/);
  assert.equal(loginCard(null), "", "a daemon without a login");
});

// ------------------------------------------------- a login that ended under a page

/// A document with just enough of a <dialog> for `loginAgain`.
function page() {
  const dialogs = [];
  globalThis.document = {
    activeElement: null,
    body: { appendChild: (el) => dialogs.push(el) },
    createElement: () => {
      const form = fakeForm();
      return {
        form, setAttribute() {}, showModal() { this.open = true; }, close() { this.open = false; },
        remove() { dialogs.splice(dialogs.indexOf(this), 1); }, querySelector: () => form,
      };
    },
  };
  return dialogs;
}

const tick = () => new Promise((resolve) => setImmediate(resolve));

test("a page whose login ended asks once and then gets the answers it was waiting for", async () => {
  const dialogs = page();
  const { api } = await import("../js/core.js");
  let open = false;
  const calls = [];
  globalThis.fetch = async (path, opts) => {
    calls.push(`${opts?.method || "GET"} ${path}`);
    if (path === "/api/login") { open = true; return answer(200, { status: "ok" }); }
    return open ? answer(200, { status: "ok", data: { path } }) : answer(401, { status: "error", code: "login_required", message: "log in first" });
  };
  const asked = [
    api("/api/tasks"),
    api("/api/tasks", { method: "POST", body: '{"title":"typed"}' }),
  ];
  await tick();
  // What polls goes on asking while the login is on screen: nothing is sent.
  const sent = calls.length;
  asked.push(api("/api/tasks"), api("/api/tasks"), api("/api/agents"));
  await tick();
  assert.equal(calls.length, sent);
  assert.equal(dialogs.length, 1, "one login, however much waits for it");

  await dialogs[0].form.onsubmit({ preventDefault() {} });
  assert.deepEqual((await Promise.all(asked)).map((d) => d.path), ["/api/tasks", "/api/tasks", "/api/tasks", "/api/tasks", "/api/agents"]);
  assert.equal(dialogs.length, 0);
  const after = calls.slice(calls.indexOf("POST /api/login") + 1);
  assert.deepEqual(after.sort(), ["GET /api/agents", "GET /api/tasks", "POST /api/tasks"], "each once");
});

test("something pressed long before the login is not done after it", async (t) => {
  const dialogs = page();
  const { api } = await import("../js/core.js");
  t.mock.timers.enable({ apis: ["Date"], now: 0 });
  const calls = [];
  globalThis.fetch = async (path, opts) => {
    calls.push(`${opts?.method || "GET"} ${path}`);
    return path === "/api/login" ? answer(200, { status: "ok" }) : answer(401, { status: "error", message: "log in first" });
  };
  const pressed = api("/api/tasks/1/run", { method: "POST" });
  pressed.catch(() => {});
  await tick();
  t.mock.timers.setTime(6 * 60 * 1000);
  await dialogs[0].form.onsubmit({ preventDefault() {} });
  await assert.rejects(pressed, /nothing was sent/);
  assert.equal(calls.filter((c) => c.endsWith("/run")).length, 1);
});
