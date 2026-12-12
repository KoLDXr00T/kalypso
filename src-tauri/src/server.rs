//! The headless server (`kalypso-server`): the desktop app's commands over HTTP, so the UI
//! can run in a browser and KALYPSO in a container. `POST /api/{command}` takes the same
//! JSON arguments as Tauri's `invoke` and answers with the same JSON: the result on
//! success, the error (`{ code, message }`) otherwise. `GET /api/events` streams the core's
//! events (Server-Sent Events), each as `{ event, payload }`.

use std::convert::Infallible;
use std::path::Path as FsPath;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use tower_http::services::ServeDir;

use crate::ipc::{AppState, Core};

include!(concat!(env!("OUT_DIR"), "/server_dispatch.rs"));

/// The browser's session cookie, set by the sign-in page. It holds a session that expires,
/// signed with the token, never the token itself: a copied cookie stops working after
/// [`SESSION_DAYS`], and changing the token ends every session.
const COOKIE: &str = "kalypso_session";
const SESSION_DAYS: u64 = 7;

/// The running core, and its events on their way to every open browser. The server's
/// side of [`crate::events::Host`]; start its relays with [`crate::events::spawn_forwarders`].
#[derive(Clone)]
pub struct Hub {
    state: Arc<AppState>,
    events: broadcast::Sender<Arc<str>>,
}

impl Hub {
    pub fn new(state: Arc<AppState>) -> Self {
        let events = broadcast::channel(1024).0;
        // Commands that send their own events (terminal output) send them here too.
        let to = events.clone();
        state.events.connect(move |event, payload| send(&to, event, payload));
        Self { state, events }
    }
}

/// One event to every open browser, as `{ event, payload }`.
fn send<S: Serialize>(to: &broadcast::Sender<Arc<str>>, event: &str, payload: S) {
    #[derive(Serialize)]
    struct Frame<'a, S> {
        event: &'a str,
        payload: S,
    }
    match serde_json::to_string(&Frame { event, payload }) {
        Ok(data) => {
            let _ = to.send(data.into()); // No browser open: nobody to tell.
        }
        Err(e) => tracing::warn!(event, error = %e, "could not encode an event"),
    }
}

impl crate::events::Host for Hub {
    fn state(&self) -> &AppState {
        &self.state
    }

    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) {
        send(&self.events, event, payload);
    }

    /// No desktop here: alerts and approvals reach the browser as events.
    fn notify(&self, _title: String, _body: String) {}
}

#[derive(Clone)]
struct Server {
    hub: Hub,
    /// The secret every request must carry: it opens secrets and shells in sandboxes.
    token: Arc<str>,
    /// Browsers reach the server over HTTPS (a TLS proxy in front): the cookie is only sent there.
    secure: bool,
}

/// The server's routes over a running core. Every route but the sign-in page needs
/// `token` as `Authorization: Bearer <token>`, or the session cookie the sign-in page sets.
/// `secure`: browsers use HTTPS, so the cookie is marked `Secure`.
pub fn router(hub: Hub, token: impl Into<String>, secure: bool) -> Router {
    let server = Server { hub, token: token.into().into(), secure };
    Router::new()
        .route("/api/events", get(events))
        // Tauri's IPC has no size limit; leave room for imports and attachments.
        .route("/api/{cmd}", post(call).layer(DefaultBodyLimit::max(64 << 20)))
        .route_layer(middleware::from_fn_with_state(server.clone(), require_token))
        .route("/login", get(login_page).post(login))
        .with_state(server)
}

/// The UI (`npm run build` → `dist/`), with its page marked so it talks to this server over
/// HTTP (src/transport.ts). The files are public, like the source; everything the UI does
/// goes through the API and needs a session.
pub fn ui(dir: &FsPath) -> Router {
    let html = std::fs::read_to_string(dir.join("index.html")).ok().map(|h| mark(&h));
    let page = get(move || {
        let html = html.clone();
        async move {
            match html {
                Some(h) => Html(h).into_response(),
                None => {
                    (StatusCode::NOT_FOUND, "The UI isn't built: run `npm run build` and set KALYPSO_WEB_DIR to dist/.").into_response()
                }
            }
        }
    });
    Router::new().route("/", page.clone()).route("/index.html", page.clone()).fallback_service(ServeDir::new(dir).fallback(page))
}

/// Tell the page it's served by kalypso-server.
fn mark(html: &str) -> String {
    const META: &str = r#"<meta name="kalypso-transport" content="http">"#;
    match html.find("<head>") {
        Some(i) => format!("{}{META}{}", &html[..i + 6], &html[i + 6..]),
        None => format!("{META}{html}"),
    }
}

async fn call(State(s): State<Server>, Path(cmd): Path<String>, Json(args): Json<Value>) -> Reply {
    dispatch(&s.hub.state, &cmd, &Args(args)).await
}

/// Every core event from now on, for as long as the browser keeps the stream open.
async fn events(State(s): State<Server>) -> Sse<impl futures_util::Stream<Item = Result<Event, Infallible>>> {
    let rx = s.hub.events.subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(data) => return Some((Ok(Event::default().data(&*data)), rx)),
                // A browser that fell behind skips ahead; views reload on the next event.
                Err(broadcast::error::RecvError::Lagged(missed)) => tracing::debug!(missed, "a browser fell behind on events"),
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn require_token(State(s): State<Server>, req: Request, next: Next) -> Response {
    let ok = match presented(&req) {
        Some(Presented::Bearer(t)) => same(t, &s.token),
        Some(Presented::Session(c)) => session_valid(&s.token, c, now()),
        None => false,
    };
    if ok {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

enum Presented<'a> {
    Bearer(&'a str),
    Session(&'a str),
}

/// What a request carries: the token as a bearer header (scripts) or a session cookie (browsers).
fn presented(req: &Request) -> Option<Presented<'_>> {
    let h = req.headers();
    if let Some(t) = h.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")) {
        return Some(Presented::Bearer(t));
    }
    let cookies = h.get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';'));
    cookies.filter_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('=')).next().map(Presented::Session)
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// A session that ends at `until` (Unix seconds): `<until>.<HMAC of it under the token>`.
fn session(token: &str, until: u64) -> String {
    let mac = crate::egress::hmac(token.as_bytes(), format!("kalypso-session:{until}").as_bytes());
    format!("{until}.{}", mac.iter().map(|b| format!("{b:02x}")).collect::<String>())
}

fn session_valid(token: &str, cookie: &str, now: u64) -> bool {
    let Some(until) = cookie.split_once('.').and_then(|(u, _)| u.parse::<u64>().ok()) else { return false };
    until > now && same(cookie, &session(token, until))
}

#[derive(Deserialize)]
struct Login {
    token: String,
}

/// The sign-in page. The link the server prints carries the token after `#`, which browsers
/// never send, so it stays out of server and proxy logs; the page posts it, then drops it
/// from the address bar and history. Without one, it asks for the token.
async fn login_page() -> Html<&'static str> {
    Html(LOGIN_PAGE)
}

const LOGIN_PAGE: &str = r#"<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Sign in to KALYPSO</title>
<style>body{font:15px system-ui,sans-serif;background:#0b0b0e;color:#eee;display:grid;place-items:center;min-height:100vh;margin:0}form{display:grid;gap:10px;width:min(360px,90vw)}input,button{font:inherit;padding:9px 11px;border-radius:6px;border:1px solid #333;background:#16161b;color:inherit}button{background:#eee;color:#111;border:0;cursor:pointer}p{color:#999;margin:0}</style>
<form method="post" action="/login"><h2 style="margin:0">Sign in to KALYPSO</h2><p>Paste the token kalypso-server printed when it started.</p>
<input name="token" type="password" autocomplete="current-password" required autofocus><button>Sign in</button></form>
<script>const m=location.hash.match(/token=([\w-]+)/);history.replaceState(null,"","/login");if(m){const f=document.forms[0];f.token.value=m[1];f.submit()}</script>"#;

/// Trade the token for a session cookie that page scripts can't read and other sites can't
/// send, then open the app.
async fn login(State(s): State<Server>, Form(l): Form<Login>) -> Response {
    if !same(&l.token, &s.token) {
        return (StatusCode::UNAUTHORIZED, Html(LOGIN_PAGE.replace("Paste the token", "That token is wrong. Paste the token")))
            .into_response();
    }
    let max_age = SESSION_DAYS * 86_400;
    let secure = if s.secure { "; Secure" } else { "" };
    let cookie = format!("{COOKIE}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age}{secure}", session(&s.token, now() + max_age));
    (StatusCode::SEE_OTHER, [(header::SET_COOKIE, cookie), (header::LOCATION, "/".into())]).into_response()
}

/// Compare without stopping at the first difference, so timing doesn't reveal the token.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// A command's arguments, keyed as the UI sends them.
pub(crate) struct Args(Value);

impl Args {
    /// One argument, read the way Tauri reads it: a missing key is `None` for an optional
    /// argument and an error for any other.
    fn get<T: DeserializeOwned>(&self, key: &str, cmd: &str) -> Result<T, Reply> {
        let bad = |why: String| Reply::Fail(StatusCode::BAD_REQUEST, json!(format!("invalid args `{key}` for command `{cmd}`: {why}")));
        match self.0.get(key) {
            Some(v) => T::deserialize(v).map_err(|e| bad(e.to_string())),
            None => T::deserialize(&Value::Null).map_err(|_| bad(format!("command {cmd} missing required key {key}"))),
        }
    }
}

/// A command's answer: the JSON Tauri would hand the UI, with an HTTP status.
pub(crate) enum Reply {
    Ok(Value),
    Fail(StatusCode, Value),
}

impl Reply {
    fn value<T: Serialize>(v: T) -> Self {
        match serde_json::to_value(v) {
            Ok(v) => Self::Ok(v),
            Err(e) => Self::Fail(StatusCode::INTERNAL_SERVER_ERROR, json!(e.to_string())),
        }
    }

    fn result<T: Serialize, E: Serialize>(r: Result<T, E>) -> Self {
        match r {
            Ok(v) => Self::value(v),
            Err(e) => Self::Fail(StatusCode::BAD_REQUEST, serde_json::to_value(e).unwrap_or(Value::Null)),
        }
    }

    fn unknown(cmd: &str) -> Self {
        Self::Fail(StatusCode::NOT_FOUND, json!(format!("command {cmd} not found")))
    }

    fn unavailable(cmd: &str) -> Self {
        let message = format!("{cmd} is only available in the desktop app");
        Self::Fail(StatusCode::NOT_IMPLEMENTED, json!({ "code": "unavailable", "message": message }))
    }
}

impl IntoResponse for Reply {
    fn into_response(self) -> Response {
        match self {
            Self::Ok(v) => Json(v).into_response(),
            Self::Fail(status, v) => (status, Json(v)).into_response(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_expire_and_end_with_the_token() {
        let s = session("token-a", 1_000);
        assert!(session_valid("token-a", &s, 999));
        assert!(!session_valid("token-a", &s, 1_000), "expired");
        assert!(!session_valid("token-b", &s, 999), "the token changed");
        assert!(!session_valid("token-a", &s.replace("1000.", "9999."), 999), "a longer life can't be forged");
        assert!(!session_valid("token-a", "token-a", 0), "the token itself isn't a session");
    }
}
