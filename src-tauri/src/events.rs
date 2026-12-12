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
    spawn_agent_events(host.clone(), agents, gw.subscribe_blocks());
    spawn_inbox(host);
}

/// The core's background work for the life of the app: the container engine and its
/// sandbox events, monitoring, link health and Changes sync.
pub fn spawn_watchers<H: Host>(host: H) {
    // Prepares every namespace's network, follows sandbox events, and connects to an engine
    // started (or restarted) after KALYPSO, without a restart.
    spawn_engine_watcher(host.clone());
    spawn_metrics(host.clone());
    spawn_links(host.clone());
    spawn_changes(host.clone());
    spawn_prices(host);
}

/// Prices of other providers' models (#138), checked hourly and downloaded once a day.
fn spawn_prices<H: Host>(app: H) {
    tauri::async_runtime::spawn(async move {
        loop {
            let on = wants(&app, "refreshPrices");
            let gw = app.state().gateway.clone();
            gw.pricing.use_downloaded(on);
            if on {
                match gw.pricing.refresh().await {
                    Ok(Some(models)) => tracing::info!(models, "model prices refreshed"),
                    Ok(None) => {}
                    Err(e) => tracing::warn!(error = %e, "could not refresh model prices; the last ones stay"),
                }
            }
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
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

/// The container engine connected, went away or is being started; the payload is its kind,
/// "none" or "starting".
pub const ENGINE: &str = "core://engine";

/// Follow the container engine for the life of the app. Every few seconds: while one is
/// connected, check it still answers; while none is, look for one. When one connects, prepare
/// every namespace's network and watch its events. Either way, the sandboxes' stored status is
/// corrected (#197) and the UI told.
fn spawn_engine_watcher<H: Host>(app: H) {
    tauri::async_runtime::spawn(async move {
        let mut was: Option<bool> = None;
        let mut events: Option<tauri::async_runtime::JoinHandle<()>> = None;
        // Once per launch, so a machine you stop while KALYPSO is open stays stopped.
        let mut may_start_podman = true;
        loop {
            let state = app.state();
            let rt = &state.rt;
            let up = if rt.available() { !rt.disconnect_dead().await } else { rt.reconnect().await || rt.available() };
            if was != Some(up) {
                if let Some(e) = events.take() {
                    e.abort();
                }
                if up {
                    tracing::info!(runtime = %rt.kind(), "container engine connected");
                    for n in crate::ns::list(&state.db).unwrap_or_default() {
                        if let Err(e) = rt.ensure_network(&n.id).await {
                            tracing::warn!(ns = %n.id, error = %e, "could not prepare namespace network");
                        }
                    }
                    events = Some(spawn_sandbox_watcher(app.clone()));
                } else {
                    tracing::warn!("no container engine answers");
                }
                let mut hit = std::collections::BTreeSet::new();
                match crate::sandbox::reconcile(&state.db, rt).await {
                    Ok(changed) => changed.into_iter().for_each(|ev| {
                        emit_status(&app, &ev);
                        hit.insert(ev.ns);
                    }),
                    Err(e) => tracing::warn!(error = %e, "could not update sandbox statuses"),
                }
                // Sandboxes that kept running may hold secrets changed or revoked meanwhile.
                if up && was == Some(false) {
                    for n in crate::ns::list(&state.db).unwrap_or_default() {
                        crate::sandbox::redeliver_running(&state.db, &state.vault, rt, &n.id).await;
                    }
                }
                // Only when something was running: otherwise nothing stopped.
                if !up && was == Some(true) {
                    for ns in &hit {
                        state.inbox.notify(
                            ns,
                            crate::inbox::New {
                                kind: "engine",
                                title: "Sandboxes stopped".into(),
                                body: "Podman or Docker is no longer running. KALYPSO reconnects when it is back.".into(),
                                ..Default::default()
                            },
                        );
                    }
                }
                // At startup the UI reads the engine from `core_info`.
                if was.is_some() {
                    app.emit(ENGINE, rt.state());
                }
                was = Some(up);
            }
            if !up && may_start_podman {
                may_start_podman = false;
                if wants(&app, "startPodman") && crate::sandbox::oci::podman_machine_stopped().await {
                    tracing::info!("starting the Podman machine");
                    rt.set_starting(true);
                    app.emit(ENGINE, rt.state());
                    let started = crate::sandbox::oci::start_podman_machine().await;
                    rt.set_starting(false);
                    match started {
                        Ok(()) => continue, // connect now
                        Err(e) => {
                            tracing::warn!(error = %e, "could not start the Podman machine");
                            app.emit(ENGINE, rt.state());
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}

/// Follow the engine's event stream, reconnecting with backoff if it ends.
fn spawn_sandbox_watcher<H: Host>(app: H) -> tauri::async_runtime::JoinHandle<()> {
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
    })
}

fn emit_status<H: Host>(app: &H, ev: &SandboxStatusEvent) {
    app.emit(SANDBOX_STATUS, ev);
}

fn forward<H: Host>(app: &H, ev: SandboxStatusEvent) {
    match crate::sandbox::apply_event(&app.state().db, &ev) {
        Ok(true) => emit_status(app, &ev),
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
pub(crate) fn wants<H: Host>(app: &H, key: &str) -> bool {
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

/// A namespace's inbox changed (#104); the payload is the namespace.
pub const INBOX: &str = "inbox://changed";

/// Put what needs the user in the inbox: approvals, budget alerts, and agents that fail or finish.
fn spawn_inbox<H: Host>(app: H) {
    let s = app.state();
    let (inbox, gw, agents, db) = (s.inbox.clone(), s.gateway.clone(), s.agents.clone(), s.db.clone());
    use crate::inbox::New;
    /// Call `f` for everything `rx` receives, for the life of the app.
    fn each<T: Clone + Send + 'static>(mut rx: tokio::sync::broadcast::Receiver<T>, mut f: impl FnMut(T) + Send + 'static) {
        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(v) => f(v),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        });
    }
    each(inbox.subscribe(), move |ns| {
        app.emit(INBOX, &ns);
    });
    let (i, d) = (inbox.clone(), db.clone());
    each(gw.approvals.subscribe(), move |r| {
        let agent = crate::inbox::agent_named(&d, &r.ns, &r.source);
        i.notify(
            &r.ns,
            New {
                kind: "approval",
                title: format!("{} needs your approval", r.source),
                body: format!("{}\n{}: {}", r.action, r.policy, r.reason),
                agent_id: agent.as_deref(),
                approval: Some(&r.id),
            },
        );
    });
    let i = inbox.clone();
    each(gw.approvals.subscribe_settled(), move |id| i.settled(&id));
    let i = inbox.clone();
    each(gw.subscribe_alerts(), move |a| {
        i.notify(&a.ns, New { kind: "budget", title: "Budget".into(), body: a.message, ..Default::default() });
    });
    each(agents.subscribe(), move |u| {
        let failed = u.status.as_deref() == Some("failed");
        let done = u.event.as_ref().filter(|e| e.kind == "result");
        if !failed && done.is_none() {
            return;
        }
        let Ok(a) = crate::agent::get(&db, &u.ns, &u.agent_id) else { return };
        // You're in the conversation with kalypso when it answers.
        if !failed && a.master {
            return;
        }
        let (kind, title, body) = if failed {
            ("agent_failed", format!("{} failed", a.name), u.reason.unwrap_or_default())
        } else {
            ("agent_done", format!("{} finished", a.name), done.map(|e| e.text.clone()).unwrap_or_default())
        };
        inbox.notify(&u.ns, New { kind, title, body, agent_id: Some(&a.id), approval: None });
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
