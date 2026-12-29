//! The one check in front of the http interface's router: over HTTP nobody is
//! the owner without a login.
//!
//! `guard` wraps the whole router, so a route added later is closed until it
//! is named here. What is open is what `is_open` lists. What takes an agent's
//! token instead of a login is what `takes_a_token` lists: those routes carry
//! the token in the body, which is read here, before the engine sees anything.
//!
//! No address is an exception, this machine's own included: a reverse proxy
//! connects from there, so it would open the interface to everyone behind the
//! proxy. No header a proxy adds is believed either, because anyone on the
//! network can send one.

use super::http::{page_headers, status_for, PUBLISH_BODY_LIMIT};
use crate::access::Caller;
use crate::engine::Engine;
use crate::login::{Access, Attempt, NewSession, SESSION_DAYS};
use axum::extract::{Extension, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response as AxumResponse};
use axum::{Json, Router};
use factory_core::protocol::{LoginReport, Password, Payload, Response};
use std::sync::Arc;

/// What a request without a login is told. The CLI prints it as it stands.
const LOG_IN: &str = "log in first: over HTTP Factory answers a browser that has logged in, or an agent with its token. \
                      On the machine itself the `factory` command needs neither when it uses the control socket: leave \
                      out --url and FACTORY_URL";
/// The same when there is no password to log in with.
const NO_PASSWORD: &str = "no password is set for this web interface, so it lets no browser in. On the machine that runs \
                           Factory, run: factory login set-password";

#[derive(Clone)]
struct Gate {
    engine: Arc<Engine>,
    /// The listener is bound to a loopback address.
    loopback: bool,
}

/// `router`, answering only who may ask.
pub(super) fn guard(router: Router, engine: Arc<Engine>, loopback: bool) -> Router {
    // Around the router rather than on it, so a path the router does not know
    // is refused like every other.
    Router::new()
        .fallback_service(router)
        .layer(axum::middleware::from_fn_with_state(
            Gate { engine, loopback },
            check,
        ))
}

/// The login page, its files and the login itself. `GET /` answers 200 either
/// way, because health checks ask it: with the login page or with the UI.
fn is_open(method: &Method, path: &str) -> bool {
    match path {
        "/" => matches!(*method, Method::GET | Method::HEAD),
        "/api/login" => *method == Method::POST,
        _ => {
            matches!(*method, Method::GET | Method::HEAD)
                && path
                    .strip_prefix("/ui/")
                    .is_some_and(|file| crate::ui::LOGIN_ASSETS.contains(&file))
        }
    }
}

/// The routes an agent may use with the token Factory gave it, and how large
/// a body each takes.
fn takes_a_token(method: &Method, path: &str) -> Option<usize> {
    if *method != Method::POST {
        return None;
    }
    let small = 2 * 1024 * 1024;
    match path.split('/').collect::<Vec<_>>()[..] {
        ["", "api", "rpc"] | ["", "api", "pages", "publish"] => Some(PUBLISH_BODY_LIMIT),
        ["", "api", "tasks", _, "report" | "suggest"] => Some(small),
        _ => None,
    }
}

/// The same routes without the id in them. Whoever knocks chooses that id, so
/// it must not decide how many lines the journal of refusals gets.
fn route_of(path: &str) -> String {
    match path.split('/').collect::<Vec<_>>()[..] {
        ["", "api", "tasks", _, last] => format!("/api/tasks/*/{last}"),
        _ => path.to_string(),
    }
}

async fn check(State(gate): State<Gate>, mut request: Request, next: Next) -> AxumResponse {
    let login = &gate.engine.shared.login;
    let path = request.uri().path().to_string();
    let host = host_of(request.headers(), request.uri());

    let mut renewed = None;
    let owner = if login.password_is_set() {
        let now = chrono::Utc::now();
        let id = login.cookie_id();
        secrets_in(request.headers(), &id).find_map(|secret| {
            let held = login.present(secret, now)?;
            if held.renewed {
                renewed = cookie(&id, secret, held.secure, SESSION_DAYS * 86_400);
            }
            Some(held.access)
        })
    } else {
        // As it was before there was a login, for a browser on this machine
        // that asked for this machine. Any other name in the address means the
        // request came through a proxy, or from a page of another site that
        // had its own name point here.
        (gate.loopback && host.as_deref().is_none_or(names_this_machine)).then_some(Access::Open)
    };

    let mut access = owner;
    if access.is_none() && !is_open(request.method(), &path) {
        let Some(limit) = takes_a_token(request.method(), &path) else {
            return refuse(login.password_is_set(), &path);
        };
        let (parts, body) = request.into_parts();
        let Ok(body) = axum::body::to_bytes(body, limit).await else {
            return answer(
                StatusCode::PAYLOAD_TOO_LARGE,
                "bad_request",
                "the request is too large",
            );
        };
        let Some(token) = token_in(&body) else {
            return refuse(login.password_is_set(), &path);
        };
        match Box::pin(gate.engine.caller_for(Some(&token))).await {
            Ok(Caller::Agent { .. }) => access = Some(Access::Agent),
            Ok(Caller::Owner) => return refuse(login.password_is_set(), &path),
            // Unknown or out of date is not the same as absent, and says so.
            Err(e) => {
                gate.engine.note_refusal(None, &route_of(&path), &e).await;
                let refusal = Response::error(e.code(), e.to_string());
                return (status_for(&refusal), Json(refusal)).into_response();
            }
        }
        request = Request::from_parts(parts, body.into());
    }

    // A cookie is sent whichever page asks, so the page has to be ours. A
    // browser always names it on these requests; one without a name is let
    // through only where no cookie speaks for it.
    let changes = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    if changes || path == "/ws" || path.starts_with("/ws/") {
        let ours = match request.headers().get(header::ORIGIN) {
            Some(origin) => origin
                .to_str()
                .is_ok_and(|origin| same_origin(origin, host.as_deref())),
            None => !matches!(access, Some(Access::Session(_))),
        };
        if !ours {
            return answer(
                StatusCode::FORBIDDEN,
                "denied",
                "this request comes from a page of another address. Behind a proxy, the proxy has to pass on the Host the \
                 browser asked for",
            );
        }
    }

    // `/` shows the login page to whoever has no access.
    if let Some(access) = access {
        request.extensions_mut().insert(access);
    }
    let mut response = next.run(request).await;
    if let Some(cookie) = renewed.filter(|_| !response.headers().contains_key(header::SET_COOKIE)) {
        response.headers_mut().append(header::SET_COOKIE, cookie);
    }
    response
}

fn answer(status: StatusCode, code: &str, message: &str) -> AxumResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        (status, Json(Response::error(code, message))),
    )
        .into_response()
}

fn refuse(password_set: bool, path: &str) -> AxumResponse {
    let (code, message) = if password_set {
        ("login_required", LOG_IN)
    } else {
        ("no_password", NO_PASSWORD)
    };
    if path.starts_with("/pages/") {
        // Shown in a frame, so in words, and under the page's own policy.
        return (
            StatusCode::UNAUTHORIZED,
            page_headers("text/plain; charset=utf-8"),
            message,
        )
            .into_response();
    }
    answer(StatusCode::UNAUTHORIZED, code, message)
}

/// What a handler of `takes_a_token` calls once it has read the body its own
/// way: whoever came with a token acts with a token.
pub(super) fn owner_or_token(access: &Access, token: &Option<String>) -> Option<AxumResponse> {
    (*access == Access::Agent && token.as_deref().unwrap_or_default().is_empty())
        .then(|| refuse(true, ""))
}

/// The token in a body, wherever the rest of it leads: only that field is read.
fn token_in(body: &[u8]) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Body {
        #[serde(default)]
        token: Option<String>,
    }
    serde_json::from_slice::<Body>(body)
        .ok()?
        .token
        .filter(|t| !t.is_empty())
}

// ------------------------------------------------------------------ addresses

/// The host and port the browser asked for.
fn host_of(headers: &HeaderMap, uri: &Uri) -> Option<String> {
    let named = headers
        .get(header::HOST)
        .map(|h| h.to_str().unwrap_or_default());
    named
        .or_else(|| uri.authority().map(|a| a.as_str()))
        .map(str::to_ascii_lowercase)
}

/// Whether an `Origin` is the address the request itself was sent to.
fn same_origin(origin: &str, host: Option<&str>) -> bool {
    let origin = origin.to_ascii_lowercase();
    let (Some((scheme, from)), Some(host)) = (origin.split_once("://"), host) else {
        return false;
    };
    // A browser leaves the scheme's own port out of both, a proxy may not.
    let port = match scheme {
        "http" => ":80",
        "https" => ":443",
        _ => return false,
    };
    !from.is_empty()
        && from.strip_suffix(port).unwrap_or(from) == host.strip_suffix(port).unwrap_or(host)
}

fn names_this_machine(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.contains(']') => name,
        _ => host,
    };
    let name = name.trim_start_matches('[').trim_end_matches(']');
    name == "localhost"
        || name
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

// -------------------------------------------------------------------- cookies

/// A cookie is not kept apart by port, so its name carries the instance's own
/// id. One made over https also has the prefix that makes a browser refuse it
/// from anywhere else.
fn cookie_name(id: &str, secure: bool) -> String {
    format!("{}factory-{id}", if secure { "__Host-" } else { "" })
}

fn cookie(id: &str, secret: &str, secure: bool, max_age: i64) -> Option<HeaderValue> {
    let name = cookie_name(id, secure);
    let secure = if secure { "; Secure" } else { "" };
    let mut value = HeaderValue::from_str(&format!(
        "{name}={secret}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}"
    ))
    .ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// Every secret the browser sent under this instance's names.
fn secrets_in<'a>(headers: &'a HeaderMap, id: &str) -> impl Iterator<Item = &'a str> {
    let names = [cookie_name(id, true), cookie_name(id, false)];
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(move |pair| {
            let (name, secret) = pair.trim().split_once('=')?;
            names.iter().any(|n| n == name).then_some(secret)
        })
}

// --------------------------------------------------------------------- routes

/// `GET /api/login` -- the state of the login, and of the one that asks. A 401
/// tells an open page that its login has ended.
pub(super) async fn status(
    State(engine): State<Arc<Engine>>,
    Extension(access): Extension<Access>,
) -> AxumResponse {
    let login = &engine.shared.login;
    let report = LoginReport {
        expires_at: login.holds(&access, chrono::Utc::now()).flatten(),
        ..login.report()
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(Response::ok(Payload::Login { login: report })),
    )
        .into_response()
}

#[derive(serde::Deserialize)]
pub(super) struct LoginBody {
    password: Password,
}

/// `POST /api/login` -- `{password}`. JSON only, which a form on another site
/// cannot send.
pub(super) async fn login(
    State(engine): State<Arc<Engine>>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> AxumResponse {
    // The browser says how it came here itself: the origin it names is the
    // address in its own bar, whatever a proxy made of the connection.
    let secure = headers
        .get(header::ORIGIN)
        .is_some_and(|origin| origin.as_bytes().starts_with(b"https://"));
    let wait_words =
        |wait: std::time::Duration| format!("Try again in {} s.", wait.as_secs().max(1));
    let (status, code, message, wait) = match engine.try_login(body.password, secure).await {
        Ok(Attempt::In(NewSession { secret, secure })) => {
            let id = engine.shared.login.cookie_id();
            let Some(cookie) = cookie(&id, &secret, secure, SESSION_DAYS * 86_400) else {
                return answer(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "the login could not be answered",
                );
            };
            let body = Json(Response::ok(Payload::Ok));
            return (
                [
                    (header::SET_COOKIE, cookie),
                    (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                ],
                body,
            )
                .into_response();
        }
        Ok(Attempt::Wrong(wait)) => {
            let more = wait
                .map(|w| format!(" {}", wait_words(w)))
                .unwrap_or_default();
            (
                StatusCode::UNAUTHORIZED,
                "wrong_password",
                format!("That is not the password.{more}"),
                wait,
            )
        }
        Ok(Attempt::Wait(wait)) => {
            let message = format!(
                "Too many wrong passwords, so this one was not checked. {}",
                wait_words(wait)
            );
            (
                StatusCode::TOO_MANY_REQUESTS,
                "slow_down",
                message,
                Some(wait),
            )
        }
        Ok(Attempt::Closed(why)) => {
            let message = format!("Nobody can log in: {why}. On the machine that runs Factory, run: factory login set-password");
            (StatusCode::UNAUTHORIZED, "no_password", message, None)
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            e.to_string(),
            None,
        ),
    };
    let mut refusal = answer(status, code, &message);
    if let Some(wait) = wait {
        refusal
            .headers_mut()
            .insert(header::RETRY_AFTER, wait.as_secs().max(1).into());
    }
    refusal
}

/// `POST /api/logout` -- end the login that asks.
pub(super) async fn logout(
    State(engine): State<Arc<Engine>>,
    headers: HeaderMap,
    Extension(access): Extension<Access>,
) -> AxumResponse {
    ended(&engine, &headers, engine.logout(&access).await)
}

/// `POST /api/logout-everywhere` -- end every login, this one included.
pub(super) async fn logout_everywhere(
    State(engine): State<Arc<Engine>>,
    headers: HeaderMap,
) -> AxumResponse {
    ended(
        &engine,
        &headers,
        engine.logout_everywhere(&Caller::Owner).await.map(|_| ()),
    )
}

fn ended(
    engine: &Engine,
    headers: &HeaderMap,
    result: factory_core::error::Result<()>,
) -> AxumResponse {
    let mut response = match result {
        Ok(()) => (StatusCode::OK, Json(Response::ok(Payload::Ok))).into_response(),
        Err(e) => answer(StatusCode::INTERNAL_SERVER_ERROR, e.code(), &e.to_string()),
    };
    let id = engine.shared.login.cookie_id();
    for secure in [true, false] {
        // Only the one this browser sent: it would refuse to drop a `Secure`
        // one over plain http anyway.
        let name = cookie_name(&id, secure);
        let sent = headers.get_all(header::COOKIE).iter().any(|v| {
            v.to_str().is_ok_and(|v| {
                v.split(';')
                    .any(|p| p.trim().split('=').next() == Some(&name))
            })
        });
        if let Some(gone) = cookie(&id, "", secure, 0).filter(|_| sent) {
            response.headers_mut().append(header::SET_COOKIE, gone);
        }
    }
    response
}

#[cfg(test)]
#[path = "login_tests.rs"]
mod tests;
