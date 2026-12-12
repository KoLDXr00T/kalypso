//! The headless server (`kalypso-server`): the commands the desktop app calls over Tauri
//! IPC, served over HTTP so the UI can run in a browser. Each test makes the same calls
//! through Tauri's IPC layer and through the server, and expects the same answers.
//!
//! Not built on Windows, for the same reason as tests/ipc.rs.
#![cfg(not(windows))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;

use kalypso_lib::gateway::{pricing::Pricing, Gateway};
use kalypso_lib::{ipc::AppState, register, sandbox::Runtime, store::Db, vault::Vault};
use serde_json::{json, Value};
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{get_ipc_response, mock_builder, MockRuntime, INVOKE_KEY};
use tauri::webview::InvokeRequest;
use tauri::{Manager, WebviewWindow, WebviewWindowBuilder};

const TOKEN: &str = "test-token";

/// A fresh core: in-memory store, throwaway vault, no container engine.
fn state() -> AppState {
    let db = Arc::new(Db::open_in_memory().unwrap());
    let vault = Arc::new(Vault::ephemeral());
    let gateway = Gateway::new(db.clone(), vault.clone(), Pricing::builtin());
    let agents = kalypso_lib::agent::supervisor::Supervisor::new(db.clone(), vault.clone(), Runtime::none());
    let board = kalypso_lib::task::Board::new(db.clone(), agents.clone());
    let inbox = kalypso_lib::inbox::Inbox::new(db.clone(), vault.clone());
    AppState {
        db,
        vault,
        rt: Runtime::none(),
        forwards: Default::default(),
        gateway,
        terminals: Default::default(),
        agents,
        board,
        github: Default::default(),
        gitlab: Default::default(),
        events: Default::default(),
        inbox,
    }
}

/// The desktop path: the real handlers behind Tauri's IPC layer.
struct Desktop(WebviewWindow<MockRuntime>);

impl Desktop {
    fn new() -> Self {
        let app = register(mock_builder()).build(tauri::generate_context!()).unwrap();
        app.manage(state());
        Self(WebviewWindowBuilder::new(&app, "main", Default::default()).build().unwrap())
    }

    fn call(&self, cmd: &str, args: Value) -> Result<Value, Value> {
        get_ipc_response(
            &self.0,
            InvokeRequest {
                cmd: cmd.into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: "tauri://localhost".parse().unwrap(),
                body: InvokeBody::Json(args),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.to_string(),
            },
        )
        .map(|b| b.deserialize::<Value>().unwrap())
    }
}

/// The browser path: the server on a free loopback port, called over real HTTP.
struct Browser {
    rt: tokio::runtime::Runtime,
    url: String,
    http: reqwest::Client,
}

impl Browser {
    fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        let url = rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            // As kalypso-server starts: core events relayed to browsers, then the routes.
            let hub = kalypso_lib::server::Hub::new(Arc::new(state()));
            kalypso_lib::events::spawn_forwarders(hub.clone());
            let app = kalypso_lib::server::router(hub, TOKEN, false);
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            format!("http://{addr}")
        });
        Self { rt, url, http: reqwest::Client::new() }
    }

    fn call(&self, cmd: &str, args: Value) -> Result<Value, Value> {
        self.rt.block_on(async {
            let res = self.http.post(format!("{}/api/{cmd}", self.url)).bearer_auth(TOKEN).json(&args).send().await.unwrap();
            let ok = res.status().is_success();
            let body: Value = res.json().await.unwrap();
            if ok {
                Ok(body)
            } else {
                Err(body)
            }
        })
    }

    /// The status of a bare call, with one header of our choosing (if any).
    fn status(&self, cmd: &str, header: Option<(&str, &str)>) -> u16 {
        self.rt.block_on(async {
            let mut req = self.http.post(format!("{}/api/{cmd}", self.url)).json(&json!({}));
            if let Some((name, value)) = header {
                req = req.header(name, value);
            }
            req.send().await.unwrap().status().as_u16()
        })
    }

    /// Subscribe to the event stream, as the UI does when it loads.
    fn events(&self) -> Events {
        let res = self.rt.block_on(self.http.get(format!("{}/api/events", self.url)).bearer_auth(TOKEN).send()).unwrap();
        assert_eq!(res.status(), 200);
        let (tx, rx) = std::sync::mpsc::channel();
        self.rt.spawn(async move {
            let mut body = res.bytes_stream();
            let mut buf = String::new();
            while let Some(Ok(chunk)) = body.next().await {
                buf.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(end) = buf.find("\n\n") {
                    let frame: String = buf.drain(..end + 2).collect();
                    for data in frame.lines().filter_map(|l| l.strip_prefix("data:")) {
                        if let Ok(v) = serde_json::from_str::<Value>(data.trim_start()) {
                            let _ = tx.send(v);
                        }
                    }
                }
            }
        });
        Events(rx)
    }

    /// The status of opening the event stream with one header of our choosing (if any).
    fn events_status(&self, header: Option<(&str, &str)>) -> u16 {
        self.rt.block_on(async {
            let mut req = self.http.get(format!("{}/api/events", self.url));
            if let Some((name, value)) = header {
                req = req.header(name, value);
            }
            req.send().await.unwrap().status().as_u16()
        })
    }

    /// Open the sign-in link with `token`: its status and the cookie it sets, if any.
    fn login(&self, token: &str) -> (u16, Option<String>) {
        self.rt.block_on(async {
            let http = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
            let res = http.post(format!("{}/login", self.url)).form(&[("token", token)]).send().await.unwrap();
            let cookie = res.headers().get("set-cookie").map(|v| v.to_str().unwrap().to_string());
            (res.status().as_u16(), cookie)
        })
    }
}

/// Core events as a browser receives them: `{ event, payload }`.
struct Events(std::sync::mpsc::Receiver<Value>);

impl Events {
    /// The payload of the next `name` event, waiting a few seconds at most.
    fn wait_for(&self, name: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let ev = self.0.recv_timeout(left).unwrap_or_else(|_| panic!("no {name} event within 5 s"));
            if ev["event"] == name {
                return ev["payload"].clone();
            }
        }
    }
}

#[test]
fn a_command_answers_over_http_as_it_does_over_ipc() {
    let (desktop, browser) = (Desktop::new(), Browser::new());
    let want = desktop.call("core_info", json!({})).unwrap();
    assert_eq!(want["runtime"], "none");
    assert_eq!(browser.call("core_info", json!({})), Ok(want));
}

#[test]
fn arguments_and_errors_arrive_as_they_do_over_ipc() {
    let (desktop, browser) = (Desktop::new(), Browser::new());
    let calls = [
        ("ns_create", json!({ "id": "work", "description": "Client agents" })),
        // Multi-word arguments are camelCase on the wire, as in src/backend.ts.
        ("budget_set", json!({ "ns": "work", "monthlyLimit": 25_000_000, "alertAt": 0.8 })),
        ("secret_set", json!({ "ns": "work", "key": "API_KEY", "value": "s3cret", "scope": "agent" })),
        ("secret_list", json!({ "ns": "work" })),
        // A domain error: { code, message }.
        ("secret_list", json!({ "ns": "nope" })),
        // A malformed call: Tauri's argument error.
        ("budget_set", json!({ "ns": "work", "alertAt": 0.8 })),
        // An optional argument may be left out.
        ("agent_events", json!({ "ns": "work", "runId": "r-none" })),
    ];
    for (cmd, args) in calls {
        let want = desktop.call(cmd, args.clone());
        let got = browser.call(cmd, args.clone());
        // Ids and timestamps are made fresh on each side; compare everything else.
        assert_eq!(scrub(got), scrub(want), "{cmd} {args}");
    }
    let err = browser.call("secret_list", json!({ "ns": "nope" })).unwrap_err();
    assert_eq!(err["code"], "not_found");
}

/// Drop the values that differ between two runs of the same calls.
fn scrub(r: Result<Value, Value>) -> Result<Value, Value> {
    fn go(v: Value) -> Value {
        match v {
            Value::Object(m) => m
                .into_iter()
                .map(|(k, v)| if matches!(k.as_str(), "id" | "created_at" | "updated_at") { (k, Value::Null) } else { (k, go(v)) })
                .collect(),
            Value::Array(a) => a.into_iter().map(go).collect(),
            v => v,
        }
    }
    r.map(go).map_err(go)
}

#[test]
fn calls_without_the_token_are_refused() {
    let browser = Browser::new();
    assert_eq!(browser.status("core_info", None), 401);
    assert_eq!(browser.status("core_info", Some(("authorization", "Bearer wrong-token"))), 401);
    assert_eq!(browser.status("core_info", Some(("authorization", &format!("Bearer {TOKEN}x")))), 401);
    assert_eq!(browser.status("core_info", Some(("cookie", "kalypso_session=wrong-token"))), 401);
    assert_eq!(browser.status("core_info", Some(("authorization", &format!("Bearer {TOKEN}")))), 200);
    assert_eq!(browser.events_status(None), 401);
    assert_eq!(browser.events_status(Some(("cookie", "kalypso_session=wrong-token"))), 401);
}

#[test]
fn the_sign_in_link_gives_a_browser_a_session_cookie() {
    let browser = Browser::new();
    let (status, cookie) = browser.login(TOKEN);
    assert_eq!(status, 303);
    let cookie = cookie.expect("a session cookie");
    // Scripts in the page can't read it, and other sites can't send it.
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"), "{cookie}");
    let pair = cookie.split(';').next().unwrap();
    assert!(!pair.contains(TOKEN), "the cookie isn't the token: {pair}");
    assert_eq!(browser.status("core_info", Some(("cookie", pair))), 200);
    // The token as a cookie is no session.
    assert_eq!(browser.status("core_info", Some(("cookie", &format!("kalypso_session={TOKEN}")))), 401);

    assert_eq!(browser.login("wrong-token"), (401, None));
}

#[test]
fn core_events_reach_the_browser() {
    let browser = Browser::new();
    let events = browser.events();
    browser.call("ns_create", json!({ "id": "work", "description": "" })).unwrap();
    let agent = json!({ "name": "coder", "runtime": "command", "command": "sh agent.sh" });
    let a = browser.call("agent_create", json!({ "ns": "work", "agent": agent })).unwrap();
    browser.call("task_create", json!({ "ns": "work", "task": { "agent_id": a["id"], "title": "Fix the login test" } })).unwrap();
    // The Board changed in `work` (src/backend.ts: onTaskChanged's payload is the namespace).
    assert_eq!(events.wait_for("task://changed"), json!("work"));
}

#[test]
fn terminals_open_over_http_as_they_do_over_ipc() {
    let (desktop, browser) = (Desktop::new(), Browser::new());
    let calls = [
        ("ns_create", json!({ "id": "lab", "description": "" })),
        ("term_open", json!({ "ns": "lab", "sandboxId": "sb-gone", "pane": "p1", "rows": 24, "cols": 80 })),
    ];
    for (cmd, args) in calls {
        assert_eq!(scrub(browser.call(cmd, args.clone())), scrub(desktop.call(cmd, args.clone())), "{cmd} {args}");
    }
}
