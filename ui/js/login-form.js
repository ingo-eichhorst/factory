//! The login form, and what follows a login. The login page shows it on its
//! own, and an open page shows it over itself when its login has ended. It
//! imports nothing: before a login the daemon serves only the login page's own
//! files.

/// A real form with a name in it, so a password manager knows what to fill and
/// what to save it under. There is one user, so the name is never asked for.
/// Should the script fail, `post` keeps the password out of the address.
export function formHtml() {
  return `<form class="login-form" method="post" action="/api/login">
    <input class="login-name" name="username" type="text" value="owner" autocomplete="username" readonly tabindex="-1" aria-hidden="true">
    <label for="login-password">Password</label>
    <input id="login-password" name="password" type="password" autocomplete="current-password" required>
    <p class="login-err" role="alert" hidden></p>
    <button class="btn primary" type="submit">Log in</button>
  </form>`;
}

/// Send one password: `{ in: true }`, or what to say and how many seconds to
/// wait before the next.
export async function sendPassword(password, send = fetch) {
  let res, body;
  try {
    res = await send("/api/login", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ password }),
    });
    body = await res.json().catch(() => null);
  } catch {
    return { in: false, message: "Factory does not answer. Try again in a moment.", wait: 0 };
  }
  if (res.ok) return { in: true };
  return {
    in: false,
    message: body?.message || `The login failed (${res.status}).`,
    wait: Number(res.headers.get("retry-after")) || 0,
  };
}

/// Make `form` log in and call `done` once it has. A refused password is
/// cleared: the next one is typed or filled whole.
export function wireForm(form, done, send = sendPassword) {
  const field = form.querySelector("#login-password");
  const button = form.querySelector("button");
  const error = form.querySelector(".login-err");
  form.onsubmit = async (e) => {
    e.preventDefault();
    if (button.disabled) return;
    button.disabled = true;
    const answer = await send(field.value);
    if (answer.in) return done();
    error.textContent = answer.message;
    error.hidden = false;
    field.value = "";
    field.focus();
    setTimeout(() => { button.disabled = false; }, answer.wait * 1000);
  };
  field.focus();
}

/// Whether this browser has a login that holds.
export async function loggedIn(ask = fetch) {
  try {
    return (await ask("/api/login", { cache: "no-store" })).ok;
  } catch {
    return false;
  }
}

const MARK = "?at=";

/// Load `/` again with the page that was asked for, which is in the hash.
/// Not a reload: a page opened by a link on another site stays that site's
/// over a reload, and the browser goes on holding the cookie back. Asking for
/// an address of its own is this site's request. `settle` takes the mark off.
export function freshAddress(hash, now = Date.now()) {
  return `/${MARK}${now.toString(36)}${hash}`;
}

export function enter() {
  location.replace(freshAddress(location.hash));
}

/// Put the plain address back, and say whether `enter` had led here.
export function settle() {
  if (!location.search.startsWith(MARK)) return false;
  history.replaceState(history.state, "", location.pathname + location.hash);
  return true;
}
