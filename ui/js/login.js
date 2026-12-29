//! The login page. The daemon serves it at `/` to whoever has not logged in,
//! so the address, hash included, is the one the person opened.

import { enter, formHtml, loggedIn, settle, wireForm } from "./login-form.js";

const entered = settle();
document.getElementById("login-again").onclick = enter;

if (document.body.dataset.login === "ask") {
  // A link on another site opens this page even with a login: the browser
  // leaves the cookie out of that one request. Asked from here it sends it.
  // Once only, or a browser that never sends it would go round for ever.
  if (!entered && await loggedIn()) enter();
  else {
    const host = document.getElementById("login-ask");
    host.innerHTML = formHtml();
    wireForm(host.querySelector("form"), enter);
  }
}
