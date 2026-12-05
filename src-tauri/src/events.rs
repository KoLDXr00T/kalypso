//! Pushes changes from the core to the UI, so views update without polling: as Tauri
//! events in the desktop app, over the event stream in the headless server (`server.rs`).
//! Event names are part of the IPC contract.

use std::time::Duration;

use futures_util::StreamExt;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};

use crate::ipc::AppState;
use crate::sandbox::SandboxStatusEvent;

/// Where the core's events go: the desktop app's window, or the headless server's browsers.
pub trait Host: Clone + Send + Sync + 'static {
    /// The running core.
    fn state(&self) -> &AppState;
    /// Send `event` to every open view.
    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S);
    /// A desktop notification, where there is a desktop to show it on.
    fn notify(&self, title: String, body: String);
}

impl<R: tauri::Runtime> Host for AppHandle<R> {
    fn state(&self) -> &AppState {
        Manager::state::<AppState>(self).inner()
    }

    fn emit<S: Serialize + Clone>(&self, event: &str, payload: S) {
        if let Err(e) = Emitter::emit(self, event, payload) {
            tracing::debug!(event, error = %e, "could not emit");
        }
    }

    fn notify(&self, title: String, body: String) {
        use tauri_plugin_notification::NotificationExt;
        if let Err(e) = self.notification().builder().title(title).body(body).show() {
            tracing::warn!(error = %e, "could not show a desktop notification");
        }
    }
}

/// How a command reaches every open view, since it isn't handed a [`Host`]: connected once
/// at start to the desktop window or the server's browsers. Until then events go nowhere.
#[derive(Default, Clone)]
pub struct Sink(std::sync::Arc<std::sync::OnceLock<Deliver>>);

type Deliver = Box<dyn Fn(&str, serde_json::Value) + Send + Sync>;

impl Sink {
    pub fn connect(&self, to: impl Fn(&str, serde_json::Value) + Send + Sync + 'static) {
        let _ = self.0.set(Box::new(to));
    }

    pub fn emit(&self, event: &str, payload: impl Serialize) {
        if let Some(to) = self.0.get() {
            match serde_json::to_value(payload) {
                Ok(v) => to(event, v),
                Err(e) => tracing::warn!(event, error = %e, "could not encode an event"),
            }
        }
    }
}

/// Relay the core's live changes to the UI: usage, budget alerts, policy decisions and
/// approvals, the Board and agents (which also pauses agents a budget blocks).
pub fn spawn_forwarders<H: Host>(host: H) {
    let s = host.state();
    let (gw, board, agents) = (s.gateway.clone(), s.board.clone(), s.agents.clone());
    spawn_usage_events(host.clone(), gw.subscribe());
    spawn_budget_alerts(host.clone(), gw.subscribe_alerts());
    spawn_policy_events(host.clone(), gw.approvals.subscribe(), gw.subscribe_policy_log());
    spawn_approval_settled(host.clone(), gw.approvals.subscribe_settled());
    spawn_task_events(host.clone(), board.subscribe());
    spawn_agent_events(host, agents, gw.subscribe_blocks());
}

/// The core's background work for the life of the app: the container engine and its
/// sandbox events, monitoring, link health and Changes sync.
pub fn spawn_watchers<H: Host>(host: H) {
    spawn_sandbox_watcher(host.clone());
    // No engine yet (Podman or Docker not running, or started after KALYPSO): keep looking,
    // and connect as soon as one answers, without a restart.
    spawn_engine_watcher(host.clone());
    spawn_metrics(host.clone());
    spawn_links(host.clone());
    spawn_changes(host);
}

pub const SANDBOX_STATUS: &str = "sandbox://status";
pub const USAGE: &str = "usage://event";
pub const BUDGET_ALERT: &str = "budget://alert";
pub const POLICY_APPROVAL: &str = "policy://approval";
pub const POLICY_LOG: &str = "policy://log";
/// An approval stopped waiting (answered anywhere, or timed out); the payload is its id.
pub const POLICY_SETTLED: &str = "policy://settled";
pub const AGENT_UPDATE: &str = "agent://update";
/// Part of a reply still being written (`AgentDelta`); never stored.
pub const AGENT_DELTA: &str = "agent://delta";
/// A namespace's Board changed (src/task.rs); the payload is the namespace.
pub const TASK_CHANGED: &str = "task://changed";

/// Follow the container engine's event stream for the life of the app,
/// reconnecting with backoff if the engine restarts.
/// Emitted when a container engine connects after KALYPSO started.
pub const ENGINE: &str = "core://engine";

/// While no container engine is connected, look for one every few seconds. When one answers,
/// prepare every namespace's network, start watching sandbox events and tell the UI.
fn spawn_engine_watcher<H: Host>(app: H) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state();
            if state.rt.available() {
                return;
            }
            if state.rt.reconnect().await {
                let kind = state.rt.kind();
                tracing::info!(runtime = %kind, "container engine connected");
                for n in crate::ns::list(&state.db).unwrap_or_default() {
                    if let Err(e) = state.rt.ensure_network(&n.id).await {
                        tracing::warn!(ns = %n.id, error = %e, "could not prepare namespace network");
                    }
                }
                spawn_sandbox_watcher(app.clone());
                app.emit(ENGINE, &kind);
                return;
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

fn spawn_sandbox_watcher<H: Host>(app: H) {
    tauri::async_runtime::spawn(async move {
        let mut backoff = Duration::from_secs(1);
        loop {
            let stream = match app.state().rt.watch() {
                Ok(s) => s,
                Err(_) => return, // No runtime: nothing to watch.
            };
            tracing::info!("watching sandbox events");
            let mut stream = Box::pin(stream);
            while let Some(ev) = stream.next().await {
                backoff = Duration::from_secs(1);
                forward(&app, ev);
            }
            tracing::warn!(retry_in = ?backoff, "sandbox event stream ended");
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }
    });
}

fn forward<H: Host>(app: &H, ev: SandboxStatusEvent) {
    match crate::sandbox::apply_event(&app.state().db, &ev) {
        Ok(true) => app.emit(SANDBOX_STATUS, &ev),
        Ok(false) => {} // Already known, or a sandbox this database no longer has.
        Err(e) => tracing::warn!(error = %e, "could not record sandbox status"),
    }
}

/// Tell the UI about every metered model request, so spend updates live.
fn spawn_usage_events<H: Host>(app: H, mut rx: tokio::sync::broadcast::Receiver<crate::gateway::UsageEvent>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) => app.emit(USAGE, &ev),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// Budget alerts become desktop notifications, and an event so open views refresh.
fn spawn_budget_alerts<H: Host>(app: H, mut rx: tokio::sync::broadcast::Receiver<crate::gateway::BudgetAlert>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(alert) => {
                    tracing::info!(ns = %alert.ns, message = %alert.message, "budget alert");
                    if wants(&app, "notifyBudget") {
                        app.notify(format!("KALYPSO budget, {}", alert.ns), alert.message.clone());
                    }
                    app.emit(BUDGET_ALERT, &alert);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// A call waiting for approval becomes a desktop notification and an in-app prompt;
/// every logged decision tells open views to refresh.
fn spawn_policy_events<H: Host>(
    app: H,
    mut approvals: tokio::sync::broadcast::Receiver<crate::policy::ApprovalRequest>,
    mut log: tokio::sync::broadcast::Receiver<String>,
) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match approvals.recv().await {
                Ok(req) => {
                    let body = format!("{} wants to run {}. Open KALYPSO to approve or deny.", req.source, req.action);
                    if wants(&handle, "notifyApprovals") {
                        handle.notify(format!("Approval needed: {}", req.policy), body);
                    }
                    handle.emit(POLICY_APPROVAL, &req);
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match log.recv().await {
                Ok(ns) => app.emit(POLICY_LOG, &ns),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// A desktop-notification switch from the user's preferences (Settings → Preferences). On unless turned off.
fn wants<H: Host>(app: &H, key: &str) -> bool {
    let prefs = app.state().db.setting("preferences").ok().flatten();
    prefs.as_ref().and_then(|p| p.get(key)).and_then(|v| v.as_bool()).unwrap_or(true)
}

/// Agent status changes and transcript lines go to the UI; budget blocks from the
/// gateway pause the agents in the blocked sandbox.
fn spawn_agent_events<H: Host>(
    app: H,
    agents: std::sync::Arc<crate::agent::supervisor::Supervisor>,
    mut blocks: tokio::sync::broadcast::Receiver<crate::gateway::BudgetBlocked>,
) {
    let mut updates = agents.subscribe();
    let mut deltas = agents.subscribe_deltas();
    let live = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match deltas.recv().await {
                Ok(d) => live.emit(AGENT_DELTA, &d),
                // A missed piece only shows late: the full text replaces it when it's stored.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match updates.recv().await {
                Ok(u) => app.emit(AGENT_UPDATE, &u),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match blocks.recv().await {
                Ok(b) => agents.on_budget_block(&b.ns, &b.key_id, &b.reason, b.namespace).await,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// Tell the UI which namespace's Board changed.
fn spawn_task_events<H: Host>(app: H, mut changes: tokio::sync::broadcast::Receiver<String>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(ns) => app.emit(TASK_CHANGED, &ns),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// Tell every window when an approval stops waiting, so the chat and the app-wide prompt agree.
fn spawn_approval_settled<H: Host>(app: H, mut settled: tokio::sync::broadcast::Receiver<String>) {
    tauri::async_runtime::spawn(async move {
        loop {
            match settled.recv().await {
                Ok(id) => app.emit(POLICY_SETTLED, &id),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return,
            }
        }
    });
}

/// The current minute's numbers per namespace (`MetricsTick`), every 2 s (#21).
pub const METRICS_TICK: &str = "metrics://tick";

/// Monitoring (#21): catch up on gateway usage since the last run, then keep the store current.
/// Gauges (agents, sandboxes, CPU, memory) are sampled every 15 s; the current minute is rolled
/// up and sent to the UI every 2 s. Sampling waits on the engine (about a second per sandbox),
/// so it runs on its own and never holds up the ticks.
fn spawn_metrics<H: Host>(app: H) {
    let db = app.state().db.clone();
    if let Err(e) = crate::metrics::backfill(&db) {
        tracing::warn!(error = %e, "could not catch up on monitoring");
    }
    let sampler = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let state = sampler.state();
            let minute = crate::metrics::now_minute();
            for (ns, values) in crate::metrics::states(&state.db).unwrap_or_default() {
                let _ = crate::metrics::record(&state.db, &ns, minute, &values);
                if state.rt.available() {
                    if let Some(load) = crate::metrics::sandbox_load(&state.db, &state.rt, &ns).await {
                        let _ = crate::metrics::record(&state.db, &ns, minute, &load);
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
    tauri::async_runtime::spawn(async move {
        loop {
            match crate::metrics::ticks(&db) {
                Ok(ticks) => {
                    for t in ticks {
                        app.emit(METRICS_TICK, &t);
                    }
                }
                Err(e) => tracing::warn!(error = %e, "could not read this minute's numbers"),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

/// A namespace's links changed state (#23); the payload is the namespace.
pub const LINKS_CHANGED: &str = "links://changed";

/// Check every link every 10 s and tell the UI when one goes up or down (#23).
fn spawn_links<H: Host>(app: H) {
    tauri::async_runtime::spawn(async move {
        loop {
            let db = app.state().db.clone();
            let mut changed = std::collections::BTreeSet::new();
            for link in crate::links::all(&db).unwrap_or_default() {
                let c = crate::links::check(&db, &link).await;
                if crate::links::record(&db, &link, &c).unwrap_or(false) {
                    changed.insert(link.ns.clone());
                }
            }
            for ns in changed {
                app.emit(LINKS_CHANGED, &ns);
            }
            tokio::time::sleep(crate::links::HEARTBEAT).await;
        }
    });
}

/// A namespace's Changes were synced (#29); the payload is the namespace.
pub const CHANGES_SYNCED: &str = "changes://synced";

/// Sync every namespace's followed repositories from GitHub every 60 s (#29).
fn spawn_changes<H: Host>(app: H) {
    tauri::async_runtime::spawn(async move {
        loop {
            let state = app.state();
            for n in crate::ns::list(&state.db).unwrap_or_default() {
                if crate::changes::followed(&state.db, &n.id).map(|f| f.is_empty()).unwrap_or(true) {
                    continue;
                }
                crate::changes::sync_ns(&state.db, &state.vault, &state.github, &state.gitlab, &n.id).await;
                app.emit(CHANGES_SYNCED, &n.id);
            }
            tokio::time::sleep(crate::changes::POLL).await;
        }
    });
}
