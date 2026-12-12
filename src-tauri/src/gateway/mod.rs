//! Model gateway: a local proxy every model request goes through.
//!
//! Callers present a KALYPSO virtual key. The gateway swaps it for the
//! namespace's real provider key (a `gateway`-scoped secret, never delivered to
//! sandboxes), streams the response back untouched, reads the token usage out of
//! it, prices it from `pricing.toml` and writes a `usage_events` row.
//!
//! Routes mirror each provider's SDK base URL: `/<provider>/<path>` is sent to
//! `<PROVIDER>_BASE_URL/<path>`. Anthropic and OpenAI have built-in base URLs;
//! any other OpenAI-compatible provider needs `<PROVIDER>_BASE_URL` set.

pub mod pricing;
pub mod usage;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use futures_util::StreamExt;
use rand::RngCore;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::Vault;
use pricing::Pricing;

pub mod agents;
pub mod cleanup;
pub mod git;
pub mod kx;
pub mod links;
pub mod loops;
pub mod secrets;
pub mod sessions;
pub mod tasks;
pub use secrets::{Grants, SecretGrant};
use usage::{Format, Meter, Usage};

/// Preferred port on 127.0.0.1; a free one is used if it is taken.
pub const DEFAULT_PORT: u16 = 47821;
/// The host name sandboxes use; the socket decides where it goes, not DNS.
pub const SANDBOX_URL: &str = "http://gateway.kalypso";
/// Where sandboxes find the gateway socket.
pub const SANDBOX_SOCKET_DIR: &str = "/run/kalypso/gateway";
const MAX_REQUEST: usize = 64 << 20;
/// The largest tool call that can be checked, far above what a model writes in one. The runner
/// takes a refused check as a no.
const MAX_CHECK: usize = 2 << 20;

static SOCKET_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Where sandboxes on VM-backed engines (Docker Desktop, Podman machine) reach the
/// gateway: they can't share a socket with the host, so a relay container in each
/// namespace forwards to this port on the host (see `sandbox::oci`).
pub const SANDBOX_PORT: u16 = 47822;
/// The URL sandboxes use when they go through the relay.
pub const RELAY_URL: &str = "http://gateway.kalypso:8080";
static SANDBOX_TCP: OnceLock<u16> = OnceLock::new();

/// The host port the sandbox listener got, once it listens.
pub fn sandbox_port() -> Option<u16> {
    SANDBOX_TCP.get().copied()
}

/// Host folder holding the gateway socket, once the gateway listens on one.
/// Sandbox providers mount it at [`SANDBOX_SOCKET_DIR`].
pub fn socket_dir() -> Option<&'static PathBuf> {
    SOCKET_DIR.get()
}

/// A known provider's usual address (see `providers`); others need `<PROVIDER>_BASE_URL`.
fn default_base(provider: &str) -> Option<&'static str> {
    crate::providers::preset(provider).map(|p| p.base_url)
}

use crate::providers::secret_prefix;

// ---------- Virtual keys ----------

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct GatewayKey {
    pub id: String,
    pub ns: String,
    pub sandbox_id: Option<String>,
    pub label: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

/// A new key and its secret value, which is shown once and stored only as a hash.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct MintedKey {
    pub key: GatewayKey,
    pub token: String,
}

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn new_token() -> String {
    let mut b = [0u8; 24];
    rand::rngs::OsRng.fill_bytes(&mut b);
    format!("kx_{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>())
}

pub fn mint(db: &Db, ns: &str, sandbox_id: Option<&str>, label: &str) -> Result<MintedKey> {
    let label = label.trim();
    if label.is_empty() || label.len() > 64 {
        return Err(KalypsoError::Invalid("key labels are 1 to 64 characters".into()));
    }
    let token = new_token();
    let id = crate::vault::new_id("gk");
    db.with(|c| {
        c.execute(
            "INSERT INTO gateway_keys (id, ns, sandbox_id, label, hash) VALUES (?1, ?2, ?3, ?4, ?5)",
            (&id, ns, sandbox_id, label, hash(&token)),
        )?;
        Ok(())
    })?;
    db.audit(Some(ns), if sandbox_id.is_some() { "kalypso" } else { "user" }, "gateway.key.create", label)?;
    let key = list_keys(db, ns)?.into_iter().find(|k| k.id == id).ok_or_else(|| KalypsoError::NotFound(id))?;
    Ok(MintedKey { key, token })
}

/// A fresh key for a sandbox, revoking the ones it had. Called on every secret delivery.
pub fn mint_for_sandbox(db: &Db, ns: &str, sandbox_id: &str, name: &str) -> Result<String> {
    db.with(|c| {
        c.execute(
            "UPDATE gateway_keys SET revoked_at = CURRENT_TIMESTAMP WHERE ns = ?1 AND sandbox_id = ?2 AND revoked_at IS NULL",
            (ns, sandbox_id),
        )?;
        Ok(())
    })?;
    Ok(mint(db, ns, Some(sandbox_id), name)?.token)
}

pub fn list_keys(db: &Db, ns: &str) -> Result<Vec<GatewayKey>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT id, ns, sandbox_id, label, created_at, revoked_at FROM gateway_keys WHERE ns = ?1 ORDER BY created_at DESC, id",
        )?;
        let rows = st.query_map([ns], |r| {
            Ok(GatewayKey {
                id: r.get(0)?,
                ns: r.get(1)?,
                sandbox_id: r.get(2)?,
                label: r.get(3)?,
                created_at: r.get(4)?,
                revoked_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    })
}

pub fn revoke_key(db: &Db, ns: &str, id: &str) -> Result<()> {
    let n = db.with(|c| {
        Ok(c.execute("UPDATE gateway_keys SET revoked_at = COALESCE(revoked_at, CURRENT_TIMESTAMP) WHERE id = ?1 AND ns = ?2", (id, ns))?)
    })?;
    if n == 0 {
        return Err(KalypsoError::NotFound(format!("gateway key {id} in {ns}")));
    }
    db.audit(Some(ns), "user", "gateway.key.revoke", id)
}

/// Who a token belongs to: (key id, namespace, label).
fn resolve(db: &Db, token: &str) -> Result<Option<(String, String, String)>> {
    db.with(|c| {
        Ok(c.query_row("SELECT id, ns, label FROM gateway_keys WHERE hash = ?1 AND revoked_at IS NULL", [hash(token)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?)
    })
}

// ---------- Usage ----------

/// Sent to the UI after every metered request.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct UsageEvent {
    pub ns: String,
    pub source: String,
    pub provider: String,
    pub model: String,
    pub status: u16,
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub cache_write: u64,
    #[ts(type = "number")]
    pub cache_read: u64,
    /// Output tokens spent thinking (part of `output_tokens`).
    #[ts(type = "number")]
    pub reasoning_tokens: u64,
    /// Millionths of a US dollar; `null` when the model has no price.
    #[ts(type = "number | null")]
    pub cost_micros: Option<i64>,
    #[ts(type = "number")]
    pub latency_ms: u64,
}

fn record(db: &Db, key_id: &str, stream: bool, ev: &UsageEvent) -> Result<()> {
    db.with(|c| {
        c.execute(
            "INSERT INTO usage_events (ns, key_id, source, provider, model, status, stream, input_tokens, output_tokens,
               cache_write, cache_read, cost_micros, priced, latency_ms, reasoning_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            rusqlite::params![
                ev.ns,
                key_id,
                ev.source,
                ev.provider,
                ev.model,
                ev.status,
                stream,
                ev.input_tokens as i64,
                ev.output_tokens as i64,
                ev.cache_write as i64,
                ev.cache_read as i64,
                ev.cost_micros.unwrap_or(0),
                ev.cost_micros.is_some(),
                ev.latency_ms as i64,
                ev.reasoning_tokens as i64,
            ],
        )?;
        Ok(())
    })
}

#[derive(Debug, Clone, Default, Serialize, TS)]
#[ts(export)]
pub struct UsageTotals {
    #[ts(type = "number")]
    pub requests: i64,
    #[ts(type = "number")]
    pub errors: i64,
    #[ts(type = "number")]
    pub input_tokens: i64,
    #[ts(type = "number")]
    pub output_tokens: i64,
    #[ts(type = "number")]
    pub cache_write: i64,
    #[ts(type = "number")]
    pub cache_read: i64,
    #[ts(type = "number")]
    pub cost_micros: i64,
    /// Output tokens spent thinking (part of `output_tokens`).
    #[ts(type = "number")]
    pub reasoning_tokens: i64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct UsageGroup {
    /// A day (YYYY-MM-DD), a model, or a source, depending on the list.
    pub name: String,
    pub totals: UsageTotals,
}

/// Spend for one source on one day, for stacked charts.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct UsageCell {
    pub day: String,
    pub source: String,
    #[ts(type = "number")]
    pub cost_micros: i64,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct UsageSummary {
    pub days: u32,
    pub totals: UsageTotals,
    pub by_day: Vec<UsageGroup>,
    pub by_model: Vec<UsageGroup>,
    pub by_source: Vec<UsageGroup>,
    pub by_day_source: Vec<UsageCell>,
    /// Models that were used but have no price in pricing.toml.
    pub unpriced: Vec<String>,
}

const TOTALS: &str = "count(*), sum(status >= 400), coalesce(sum(input_tokens), 0), coalesce(sum(output_tokens), 0),
    coalesce(sum(cache_write), 0), coalesce(sum(cache_read), 0), coalesce(sum(cost_micros), 0), coalesce(sum(reasoning_tokens), 0)";

fn totals(r: &rusqlite::Row, at: usize) -> rusqlite::Result<UsageTotals> {
    Ok(UsageTotals {
        requests: r.get(at)?,
        errors: r.get::<_, Option<i64>>(at + 1)?.unwrap_or(0),
        input_tokens: r.get(at + 2)?,
        output_tokens: r.get(at + 3)?,
        cache_write: r.get(at + 4)?,
        cache_read: r.get(at + 5)?,
        cost_micros: r.get(at + 6)?,
        reasoning_tokens: r.get(at + 7)?,
    })
}

/// Spend over the last `days` days, for one namespace or (with `None`) all of them.
pub fn summary(db: &Db, ns: Option<&str>, days: u32) -> Result<UsageSummary> {
    let days = days.clamp(1, 366);
    let since = format!("-{} days", days - 1);
    let filter = "(?1 IS NULL OR ns = ?1) AND ts >= date('now', ?2)";
    db.with(|c| {
        let total = c.query_row(&format!("SELECT {TOTALS} FROM usage_events WHERE {filter}"), (ns, &since), |r| totals(r, 0))?;
        let group = |expr: &str, order: &str| -> Result<Vec<UsageGroup>> {
            let sql = format!("SELECT {expr}, {TOTALS} FROM usage_events WHERE {filter} GROUP BY 1 ORDER BY {order}");
            let mut st = c.prepare(&sql)?;
            let rows = st.query_map((ns, &since), |r| Ok(UsageGroup { name: r.get(0)?, totals: totals(r, 1)? }))?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        };
        let by_day = group("date(ts)", "1")?;
        let by_model = group("model", "8 DESC, 2 DESC")?;
        let by_source = group("source", "8 DESC, 2 DESC")?;
        let mut st =
            c.prepare(&format!("SELECT date(ts), source, sum(cost_micros) FROM usage_events WHERE {filter} GROUP BY 1, 2 ORDER BY 1, 2"))?;
        let by_day_source = st
            .query_map((ns, &since), |r| Ok(UsageCell { day: r.get(0)?, source: r.get(1)?, cost_micros: r.get(2)? }))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut st = c.prepare(&format!(
            "SELECT DISTINCT model FROM usage_events WHERE {filter} AND priced = 0 AND (input_tokens + output_tokens) > 0 ORDER BY 1"
        ))?;
        let unpriced = st.query_map((ns, &since), |r| r.get(0))?.collect::<std::result::Result<Vec<String>, _>>()?;
        Ok(UsageSummary { days, totals: total, by_day, by_model, by_source, by_day_source, unpriced })
    })
}

// ---------- Server ----------

pub struct Gateway {
    pub(crate) db: Arc<Db>,
    vault: Arc<Vault>,
    pub pricing: Pricing,
    http: reqwest::Client,
    addr: Mutex<Option<SocketAddr>>,
    events: tokio::sync::broadcast::Sender<UsageEvent>,
    alerts: tokio::sync::broadcast::Sender<BudgetAlert>,
    pub approvals: crate::policy::Approvals,
    approval_timeout: std::time::Duration,
    /// The namespace whose policy log just changed.
    policy_log: tokio::sync::broadcast::Sender<String>,
    /// Requests refused for budget, so the supervisor can pause the agents behind them.
    blocks: tokio::sync::broadcast::Sender<BudgetBlocked>,
    /// On-request secret grants in flight (#87).
    pub grants: Grants,
    /// The container engine, for running approved secret commands in sandboxes.
    rt: OnceLock<crate::sandbox::Runtime>,
    /// GitHub, for git credentials and the API proxy (#100). Tests point it at a fake.
    github: OnceLock<crate::github::GitHub>,
    /// The agent supervisor, for the master agent's requests (`agents`).
    pub(crate) agents: OnceLock<Arc<crate::agent::supervisor::Supervisor>>,
    /// The Board, for the master agent's plans and tasks (`tasks`, #89).
    pub(crate) board: OnceLock<Arc<crate::task::Board>>,
    /// Closes what the app window holds open on a sandbox (port forwards, terminals) when
    /// kalypso stops or deletes it (`kx`, #146).
    sandbox_gone: OnceLock<SandboxGone>,
    /// Agents sending the same tool call over and over (#131).
    loops: loops::LoopGuard,
    /// The policy judge's answers so far (`judge`).
    verdicts: Mutex<std::collections::HashMap<Vec<u8>, Option<String>>>,
}

/// Called with (namespace, sandbox id) after a sandbox is stopped or deleted.
pub type SandboxGone = Box<dyn Fn(&str, &str) + Send + Sync>;

/// Secrets shorter than this aren't looked for: too likely to match ordinary text.
const MIN_SECRET: usize = 6;

/// Replace every secret value in a model request with a note naming it. Values are looked for
/// as they are and as they appear inside a JSON string (quotes, backslashes and newlines escaped).
/// Returns the cleaned body and the names of the secrets that were found.
pub(crate) fn redact_secrets(body: &[u8], secrets: &[(String, String)]) -> (Vec<u8>, Vec<String>) {
    let mut out = body.to_vec();
    let mut hidden = Vec::new();
    for (name, value) in secrets.iter().filter(|(_, v)| v.trim().len() >= MIN_SECRET) {
        let note = format!("[secret {name} hidden by KALYPSO]");
        let escaped = serde_json::to_string(value).unwrap_or_default();
        let escaped = escaped.trim_matches('"').to_string();
        let mut found = false;
        for needle in [value.as_str(), value.trim(), escaped.as_str()] {
            if needle.len() < MIN_SECRET {
                continue;
            }
            let replaced = replace_all(&out, needle.as_bytes(), note.as_bytes());
            if replaced.len() != out.len() || replaced != out {
                found = true;
                out = replaced;
            }
        }
        if found {
            hidden.push(name.clone());
        }
    }
    (out, hidden)
}

fn replace_all(hay: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    if needle.is_empty() || hay.len() < needle.len() {
        return hay.to_vec();
    }
    let mut out = Vec::with_capacity(hay.len());
    let mut i = 0;
    while i < hay.len() {
        if hay[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

/// Whether a model request opens a conversation: nothing the model said is in it yet. Both the
/// Anthropic and the OpenAI formats carry the history in `messages`, the Responses API in `input`;
/// a request without either is treated as a new conversation.
pub(crate) fn starts_conversation(body: &serde_json::Value) -> bool {
    let said = |m: &serde_json::Value| {
        m.get("role").and_then(|r| r.as_str()) == Some("assistant")
            || matches!(m.get("type").and_then(|t| t.as_str()), Some("reasoning" | "function_call"))
    };
    !["messages", "input"].iter().filter_map(|k| body.get(*k)?.as_array()).flatten().any(said)
}

/// A model request the gateway refused because a budget was reached.
#[derive(Debug, Clone)]
pub struct BudgetBlocked {
    pub ns: String,
    pub key_id: String,
    pub reason: String,
    /// A namespace-wide limit: pause every agent in the namespace.
    pub namespace: bool,
}

/// A budget notification for the user.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct BudgetAlert {
    pub ns: String,
    pub message: String,
}

/// Where the gateway listens, for the UI and for local tools.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct GatewayInfo {
    pub url: Option<String>,
    pub sandbox_url: Option<String>,
    pub pricing_path: Option<String>,
}

impl Gateway {
    pub fn new(db: Arc<Db>, vault: Arc<Vault>, pricing: Pricing) -> Arc<Self> {
        let http = reqwest::Client::builder().connect_timeout(std::time::Duration::from_secs(15)).build().expect("HTTP client builds");
        Arc::new(Self {
            db,
            vault,
            pricing,
            http,
            addr: Mutex::new(None),
            events: tokio::sync::broadcast::channel(256).0,
            alerts: tokio::sync::broadcast::channel(64).0,
            approvals: Default::default(),
            approval_timeout: crate::policy::APPROVAL_TIMEOUT,
            policy_log: tokio::sync::broadcast::channel(64).0,
            blocks: tokio::sync::broadcast::channel(64).0,
            grants: Grants::default(),
            rt: OnceLock::new(),
            github: OnceLock::new(),
            agents: OnceLock::new(),
            board: OnceLock::new(),
            sandbox_gone: OnceLock::new(),
            loops: Default::default(),
            verdicts: Default::default(),
        })
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<UsageEvent> {
        self.events.subscribe()
    }

    pub fn subscribe_alerts(&self) -> tokio::sync::broadcast::Receiver<BudgetAlert> {
        self.alerts.subscribe()
    }

    /// The user's approval wait from Settings (1 to 60 minutes), or the default.
    fn approval_wait(&self) -> std::time::Duration {
        let minutes = self.db.setting("preferences").ok().flatten().and_then(|p| p.get("approvalTimeoutMin").and_then(|v| v.as_u64()));
        match minutes {
            Some(m @ 1..=60) => std::time::Duration::from_secs(m * 60),
            _ => self.approval_timeout,
        }
    }

    pub fn subscribe_blocks(&self) -> tokio::sync::broadcast::Receiver<BudgetBlocked> {
        self.blocks.subscribe()
    }

    /// The container engine, so approved secret commands can run in sandboxes (#87).
    /// Use this GitHub (a fake one, in tests) for git credentials and the API proxy.
    pub fn set_github(&self, gh: crate::github::GitHub) {
        let _ = self.github.set(gh);
    }

    pub(crate) fn github(&self) -> crate::github::GitHub {
        self.github.get().cloned().unwrap_or_default()
    }

    pub fn set_agents(&self, agents: Arc<crate::agent::supervisor::Supervisor>) {
        let _ = self.agents.set(agents);
    }

    pub fn set_board(&self, board: Arc<crate::task::Board>) {
        let _ = self.board.set(board);
    }

    pub fn set_sandbox_gone(&self, f: SandboxGone) {
        let _ = self.sandbox_gone.set(f);
    }

    pub(crate) fn sandbox_gone(&self, ns: &str, id: &str) {
        if let Some(f) = self.sandbox_gone.get() {
            f(ns, id);
        }
    }

    pub fn set_runtime(&self, rt: crate::sandbox::Runtime) {
        let _ = self.rt.set(rt);
    }

    fn runtime(&self) -> Option<crate::sandbox::Runtime> {
        self.rt.get().cloned()
    }

    pub fn subscribe_policy_log(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.policy_log.subscribe()
    }

    pub fn info(&self) -> GatewayInfo {
        GatewayInfo {
            url: self.addr.lock().unwrap().map(|a| format!("http://{a}")),
            sandbox_url: socket_dir().map(|_| SANDBOX_URL.to_string()),
            pricing_path: self.pricing.path().map(|p| p.display().to_string()),
        }
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/health", get(|| async { "ok" }))
            // "_" can't start a provider name, so this never shadows a provider route.
            .route("/_kalypso/policy/check", post(policy_check).layer(DefaultBodyLimit::max(MAX_CHECK)))
            .fallback(proxy)
            .layer(DefaultBodyLimit::max(MAX_REQUEST))
            .with_state(self.clone())
    }

    /// Listen on 127.0.0.1, on [`DEFAULT_PORT`] when it is free.
    pub async fn listen_tcp(self: &Arc<Self>, port: u16) -> std::io::Result<SocketAddr> {
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => l,
            Err(e) if port != 0 => {
                tracing::warn!(port, error = %e, "gateway port is taken, using a free one");
                tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?
            }
            Err(e) => return Err(e),
        };
        let addr = listener.local_addr()?;
        *self.addr.lock().unwrap() = Some(addr);
        let app = self.router();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::error!(error = %e, "gateway stopped");
            }
        });
        tracing::info!(%addr, "model gateway listening");
        Ok(addr)
    }

    /// What sandboxes reach: everything the TCP port serves, plus the secret gateway (#87),
    /// which is never on the TCP port tools on the host use.
    fn sandbox_router(self: &Arc<Self>) -> Router {
        Router::new()
            .route("/_kalypso/secrets/run", post(secrets::run))
            .route("/_kalypso/git/credential", post(git::credential))
            .route("/_kalypso/github/{*path}", axum::routing::any(git::api))
            .route("/_kalypso/agents", get(agents::list).post(agents::create))
            .route("/_kalypso/agents/{name}", get(agents::show).delete(agents::remove))
            .route("/_kalypso/agents/{name}/{action}", post(agents::act))
            .route("/_kalypso/plans", post(tasks::create_plan))
            .route("/_kalypso/plans/{id}", get(tasks::show_plan))
            .route("/_kalypso/plans/{id}/tasks", post(tasks::create_task))
            .route("/_kalypso/plans/{id}/steer", post(tasks::steer_plan))
            .route("/_kalypso/plans/{id}/stop", post(tasks::stop_plan))
            .route("/_kalypso/tasks/{id}", get(tasks::show_task))
            .route("/_kalypso/tasks/{id}/log", get(tasks::task_log))
            .route("/_kalypso/tasks/{id}/{action}", post(tasks::act))
            .route("/_kalypso/memory", get(agents::memories).post(agents::remember))
            .route("/_kalypso/memory/recall", get(agents::recall))
            .route("/_kalypso/memory/{id}", post(agents::update_memory).delete(agents::forget_memory))
            .route("/_kalypso/links", get(links::list))
            .route("/_kalypso/links/{name}/message", post(links::message))
            .route("/_kalypso/kx", get(kx::actions))
            .route("/_kalypso/kx/{action}", post(kx::run))
            .layer(DefaultBodyLimit::max(64 << 10))
            .with_state(self.clone())
            // A turn's tool results can be large; the session store clips each message.
            .merge(
                Router::new()
                    .route("/_kalypso/sessions/{agent}", get(sessions::load))
                    .route("/_kalypso/sessions/{agent}/messages", post(sessions::append))
                    .layer(DefaultBodyLimit::max(16 << 20))
                    .with_state(self.clone()),
            )
            .merge(self.router())
    }

    /// Listen for sandboxes on a host port, for engines that run in a VM and can't mount
    /// the socket. Loopback only: Docker Desktop and Podman machine forward the relay's
    /// `host-gateway` connections to it. `KALYPSO_SANDBOX_GATEWAY_BIND` overrides the
    /// address, for tests on engines that can't reach host loopback.
    pub async fn listen_sandbox_tcp(self: &Arc<Self>) -> std::io::Result<SocketAddr> {
        let listener = match std::env::var("KALYPSO_SANDBOX_GATEWAY_BIND") {
            Ok(bind) => tokio::net::TcpListener::bind(bind).await?,
            Err(_) => match tokio::net::TcpListener::bind(("127.0.0.1", SANDBOX_PORT)).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!(port = SANDBOX_PORT, error = %e, "sandbox gateway port is taken, using a free one");
                    tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?
                }
            },
        };
        let addr = listener.local_addr()?;
        let _ = SANDBOX_TCP.set(addr.port());
        let app = self.sandbox_router();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::error!(error = %e, "sandbox gateway listener stopped");
            }
        });
        tracing::info!(%addr, "sandbox gateway listening (for engines that run in a VM)");
        Ok(addr)
    }

    /// Also listen on `<dir>/gateway.sock`, the socket sandboxes get mounted.
    #[cfg(unix)]
    pub async fn listen_unix(self: &Arc<Self>, dir: PathBuf) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        // Open to every user: agents run as non-root users inside sandboxes, which
        // rootless engines map to other host uids. The virtual key is the access check,
        // as it is on the TCP port.
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))?;
        let path = dir.join("gateway.sock");
        let _ = std::fs::remove_file(&path); // left over from the last run
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
        let _ = SOCKET_DIR.set(dir);
        let app = self.sandbox_router();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                tracing::error!(error = %e, "gateway socket stopped");
            }
        });
        tracing::info!(path = %path.display(), "model gateway socket ready");
        Ok(())
    }
}

/// An error in the shape the caller's SDK expects, so it surfaces a readable message.
fn fail(format: Format, status: StatusCode, message: &str) -> Response {
    let kind = match status {
        StatusCode::UNAUTHORIZED => "authentication_error",
        StatusCode::PAYMENT_REQUIRED => "budget_exceeded",
        _ => "invalid_request_error",
    };
    let body = match format {
        Format::Anthropic => serde_json::json!({ "type": "error", "error": { "type": kind, "message": message } }),
        Format::OpenAi => serde_json::json!({ "error": { "message": message, "type": kind, "code": status.as_u16() } }),
    };
    (status, axum::Json(body)).into_response()
}

fn token(headers: &HeaderMap) -> Option<&str> {
    if let Some(v) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        return Some(v.trim());
    }
    let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")).map(str::trim)
}

/// Headers that describe this hop or carry the caller's key; never forwarded.
fn hop_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "transfer-encoding"
            | "te"
            | "trailer"
            | "upgrade"
            | "content-length"
            | "authorization"
            | "x-api-key"
            | "accept-encoding"
            | "proxy-authorization"
    )
}

struct Call {
    gw: Arc<Gateway>,
    key_id: String,
    ns: String,
    source: String,
    provider: String,
    model: String,
    stream: bool,
    started: Instant,
}

impl Call {
    fn finish(&self, status: u16, usage: Option<Usage>, model: Option<String>) {
        let u = usage.unwrap_or_default();
        let model = model.unwrap_or_else(|| self.model.clone());
        let cost = if usage.is_some() { self.gw.pricing.table().cost_micros(&model, &u) } else { Some(0) };
        let ev = UsageEvent {
            ns: self.ns.clone(),
            source: self.source.clone(),
            provider: self.provider.clone(),
            model,
            status,
            input_tokens: u.input,
            output_tokens: u.output,
            cache_write: u.cache_write_5m + u.cache_write_1h,
            cache_read: u.cache_read,
            reasoning_tokens: u.reasoning,
            cost_micros: cost,
            latency_ms: self.started.elapsed().as_millis() as u64,
        };
        if let Err(e) = record(&self.gw.db, &self.key_id, self.stream, &ev) {
            tracing::error!(error = %e, "could not record model usage");
        }
        let _ = self.gw.events.send(ev);
    }
}

/// Records the call when the response body is finished or abandoned.
struct Metered {
    call: Call,
    status: u16,
    meter: Option<Meter>,
}

impl Drop for Metered {
    fn drop(&mut self) {
        let (usage, model) = self.meter.take().map(Meter::finish).unwrap_or((None, None));
        self.call.finish(self.status, usage, model);
    }
}

/// The answer to a policy check. `deny` comes with the reason to show the agent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[ts(export)]
pub struct PolicyDecision {
    /// "allow" or "deny".
    pub decision: String,
    pub policy: Option<String>,
    pub reason: Option<String>,
    /// Warn-level policies the call tripped; it still goes ahead.
    pub warnings: Vec<String>,
}

/// `POST /_kalypso/policy/check` with a [`crate::policy::ToolCall`]: an agent runtime asks
/// before each tool call. Approve-level policies hold the response until the user answers.
async fn policy_check(State(gw): State<Arc<Gateway>>, headers: HeaderMap, body: axum::body::Bytes) -> Response {
    use crate::policy;
    let err = |status: StatusCode, msg: &str| (status, axum::Json(serde_json::json!({ "error": msg }))).into_response();
    let Some(tok) = token(&headers) else { return err(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key") };
    let (key_id, ns, source) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return err(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key"),
        Err(e) => return err(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let call: policy::ToolCall = match serde_json::from_slice(&body) {
        Ok(c) => c,
        Err(e) => return err(StatusCode::BAD_REQUEST, &format!("expected a tool call: {e}")),
    };
    // Stuck in a loop (#131): refuse, and pause the agents behind this key.
    let raw: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    if let Some(n) = gw.loops.see(&key_id, &raw) {
        let why = loops::reason(&raw, n);
        tracing::warn!(ns = %ns, source = %source, "{why}");
        if let Some(sup) = gw.agents.get().cloned() {
            let (ns, key_id, why) = (ns.clone(), key_id.clone(), why.clone());
            tokio::spawn(async move { sup.pause_key(&ns, &key_id, &why).await });
        }
        return axum::Json(PolicyDecision { decision: "deny".into(), policy: None, reason: Some(why), warnings: vec![] }).into_response();
    }
    match decide(&gw, &key_id, &ns, &source, &call, None).await {
        Ok(warnings) => axum::Json(PolicyDecision { decision: "allow".into(), policy: None, reason: None, warnings }).into_response(),
        Err(denied) => axum::Json(denied).into_response(),
    }
}

/// What the judge's calls are called on the Spend page.
pub const JUDGE_SOURCE: &str = "policy judge";
/// Verdicts kept before starting over. One is a hash and a short reason.
const MAX_VERDICTS: usize = 4096;

/// Judge `call` against plain-language `rules`, in order (#91). Each request is metered under the
/// caller's key like any model call and refused once the budget is reached. A verdict holds for
/// the key's life (one run of a sandbox), so a retried call isn't paid for twice; failures are
/// never kept.
async fn judge(
    gw: &Arc<Gateway>,
    key_id: &str,
    ns: &str,
    rules: &[&str],
    call: &crate::policy::ToolCall,
) -> Vec<std::result::Result<Option<String>, String>> {
    use crate::policy;
    let all = |why: String| vec![Err(why); rules.len()];
    let judge = match policy::find_judge(&gw.db, &gw.vault, ns) {
        Ok(j) => j,
        Err(e) => return all(e.to_string()),
    };
    let call_json = serde_json::to_string(call).unwrap_or_default();
    let id = |rule: &str| hash(&serde_json::json!([key_id, judge.provider, judge.model, rule, call_json]).to_string());
    let known: Vec<_> = {
        let kept = gw.verdicts.lock().unwrap();
        rules.iter().map(|r| kept.get(&id(r)).cloned()).collect()
    };
    if known.iter().all(Option::is_some) {
        return known.into_iter().flatten().map(Ok).collect();
    }

    let budget = match crate::budget::check(&gw.db, ns, key_id) {
        Ok(b) => b,
        Err(e) => return all(e.to_string()),
    };
    for message in budget.alerts {
        let _ = gw.alerts.send(BudgetAlert { ns: ns.into(), message });
    }
    if let Some(why) = budget.block.or_else(|| unpriced(gw, ns, &judge.model)) {
        return all(why);
    }
    let judging = rules.iter().zip(known).map(|(rule, known)| {
        let judge = &judge;
        async move {
            if let Some(v) = known {
                return Ok(v);
            }
            let metered = Call {
                gw: gw.clone(),
                key_id: key_id.into(),
                ns: ns.into(),
                source: JUDGE_SOURCE.into(),
                provider: judge.provider.clone(),
                model: judge.model.clone(),
                stream: false,
                started: Instant::now(),
            };
            let judged = policy::judge_text(rule, call, &gw.http, judge).await;
            let mut meter = Meter::new(if judge.provider == "anthropic" { Format::Anthropic } else { Format::OpenAi }, false);
            meter.feed(&judged.body);
            let (usage, model) = meter.finish();
            metered.finish(judged.status, usage, model);
            judged.verdict.map_err(|e| e.to_string())
        }
    });
    let verdicts = futures_util::future::join_all(judging).await;
    let mut kept = gw.verdicts.lock().unwrap();
    if kept.len() > MAX_VERDICTS {
        kept.clear();
    }
    for (rule, v) in rules.iter().zip(&verdicts) {
        if let Ok(v) = v {
            kept.insert(id(rule), v.clone());
        }
    }
    verdicts
}

/// Fill in why the judge can't run when the only reasons are the gateway's: the namespace's
/// budget is used up, or its model has no price while unpriced models are refused. The judge
/// fails closed, so either one blocks every call a plain-language rule covers.
pub fn judge_status_now(gw: &Gateway, ns: &str, mut st: crate::policy::JudgeStatus) -> crate::policy::JudgeStatus {
    if st.problem.is_some() || st.using.is_empty() {
        return st;
    }
    let model = st.using.rsplit_once('/').map_or(st.using.as_str(), |(_, m)| m).to_string();
    // No key id: only namespace-wide limits apply to the judge's own calls.
    let blocked = crate::budget::check(&gw.db, ns, "").ok().and_then(|b| b.block);
    st.problem = blocked.or_else(|| unpriced(gw, ns, &model));
    st
}

/// Why `model` is refused for having no price, if it is: it counts as $0, so with a limit set
/// it could spend past it unseen.
fn unpriced(gw: &Gateway, ns: &str, model: &str) -> Option<String> {
    let b = crate::budget::get(&gw.db, ns).ok()?;
    (b.block_unpriced && b.monthly_limit > 0 && gw.pricing.table().find(model).is_none()).then(|| {
        format!("{model} has no known price, and this namespace refuses unpriced models while a budget is set. Add its price to pricing.toml, or allow unpriced models on the Spend page.")
    })
}

/// What to do when no policy matches: ask the user anyway, under this synthetic policy.
/// Secret requests (#87) use it, so nothing runs with a secret without a yes.
pub(crate) struct DefaultAsk {
    pub policy_id: String,
    pub name: String,
    pub rule: String,
    pub reason: String,
}

/// Run `call` past the namespace's policies, asking the user where needed.
/// `Ok(warnings)` to go ahead, `Err(decision)` to refuse.
pub(crate) async fn decide(
    gw: &Arc<Gateway>,
    key_id: &str,
    ns: &str,
    source: &str,
    call: &crate::policy::ToolCall,
    default_ask: Option<DefaultAsk>,
) -> std::result::Result<Vec<String>, PolicyDecision> {
    use crate::policy::{self, Answer};
    let (key_id, ns, source) = (key_id.to_string(), ns.to_string(), source.to_string());
    let internal = |e: &dyn std::fmt::Display| PolicyDecision {
        decision: "deny".into(),
        policy: None,
        reason: Some(format!("KALYPSO could not check this call: {e}")),
        warnings: vec![],
    };
    let policies = match policy::applicable(&gw.db, &ns, &key_id) {
        Ok(p) => p,
        Err(e) => return Err(internal(&e)),
    };
    // For the leak check, and to keep values out of logs, prompts and notifications. Without them
    // neither can be done: fail closed.
    let secrets = match gw.vault.values_for_scan(&gw.db, &ns) {
        Ok(s) => s,
        Err(e) => return Err(internal(&e)),
    };
    let action = policy::describe(call, &secrets);
    let detail = policy::describe_whole(call, &secrets);
    let log = |p: &policy::Policy, outcome: &str| {
        if let Err(e) = policy::log(&gw.db, &ns, p, &source, &action, outcome) {
            tracing::error!(error = %e, "could not record a policy decision");
        }
        let _ = gw.policy_log.send(ns.clone());
    };
    let deny = |p: &policy::Policy, reason: String| PolicyDecision {
        decision: "deny".into(),
        policy: Some(p.name.clone()),
        reason: Some(reason),
        warnings: vec![],
    };

    let mut hits = policy::evaluate(&policies, call, &secrets);

    // Text policies go to the LLM judge (#30), all at once. It fails closed
    // (ARCHITECTURE §4.12): a rule that can't be judged counts as tripped.
    let text: Vec<&policy::Policy> = policies.iter().filter(|p| p.enabled && p.spec == policy::Spec::Text).collect();
    if !text.is_empty() {
        let rules: Vec<&str> = text.iter().map(|p| p.rule.as_str()).collect();
        let verdicts = judge(gw, &key_id, &ns, &rules, call).await;
        for (p, verdict) in text.into_iter().zip(verdicts) {
            let reason = match verdict {
                Ok(None) => continue,
                Ok(Some(reason)) => reason,
                Err(e) => {
                    tracing::warn!(error = %e, policy = %p.name, "policy judge failed");
                    format!("policy judge unavailable ({e})")
                }
            };
            hits.push(policy::Hit { policy: p.clone(), reason });
        }
        hits.sort_by_key(|h| policy::rank(&h.policy.enforcement));
    }

    if let Some(h) = hits.iter().find(|h| h.policy.enforcement == "block") {
        log(&h.policy, "blocked");
        return Err(deny(&h.policy, format!("Blocked by policy \"{}\": {}. {}", h.policy.name, h.reason, h.policy.rule)));
    }
    for h in hits.iter().filter(|h| h.policy.enforcement == "approve") {
        if policy::granted(&gw.db, &key_id, &h.policy.id).unwrap_or(false) {
            continue;
        }
        if detail.len() > policy::MAX_DETAIL {
            log(&h.policy, "blocked");
            return Err(deny(
                &h.policy,
                format!(
                    "Policy \"{}\" needs the user's approval, and this call is too long for them to read. Do it in smaller steps.",
                    h.policy.name
                ),
            ));
        }
        log(&h.policy, "asked");
        let req = policy::ApprovalRequest {
            id: crate::vault::new_id("ap"),
            ns: ns.clone(),
            policy_id: h.policy.id.clone(),
            policy: h.policy.name.clone(),
            rule: h.policy.rule.clone(),
            reason: h.reason.clone(),
            source: source.clone(),
            action: action.clone(),
            detail: detail.clone(),
        };
        match gw.approvals.ask(req, gw.approval_wait()).await {
            Answer::Approved { remember } => {
                log(&h.policy, "approved");
                if remember {
                    let _ = policy::grant(&gw.db, &key_id, &h.policy.id);
                }
            }
            Answer::Denied => {
                log(&h.policy, "denied");
                return Err(deny(&h.policy, format!("Denied by the user (policy \"{}\": {}).", h.policy.name, h.reason)));
            }
            Answer::TimedOut => {
                log(&h.policy, "denied");
                return Err(deny(&h.policy, format!("No answer in time, so denied (policy \"{}\": {}).", h.policy.name, h.reason)));
            }
        }
    }
    // Nothing decided it: secret requests still need a yes.
    if let Some(d) = default_ask {
        if hits.is_empty() && !policy::granted(&gw.db, &key_id, &d.policy_id).unwrap_or(false) {
            let synthetic = policy::Policy {
                id: d.policy_id.clone(),
                ns: ns.clone(),
                name: d.name.clone(),
                rule: d.rule.clone(),
                category: "secrets".into(),
                enforcement: "approve".into(),
                applies_to: None,
                enabled: true,
                spec: policy::Spec::Text,
            };
            log(&synthetic, "asked");
            let req = policy::ApprovalRequest {
                id: crate::vault::new_id("ap"),
                ns: ns.clone(),
                policy_id: d.policy_id.clone(),
                policy: d.name.clone(),
                rule: d.rule.clone(),
                reason: d.reason.clone(),
                source: source.clone(),
                action: action.clone(),
                detail: detail.clone(),
            };
            match gw.approvals.ask(req, gw.approval_wait()).await {
                Answer::Approved { remember } => {
                    log(&synthetic, "approved");
                    if remember {
                        let _ = policy::grant(&gw.db, &key_id, &d.policy_id);
                    }
                }
                Answer::Denied => {
                    log(&synthetic, "denied");
                    return Err(deny(&synthetic, "Denied by the user.".into()));
                }
                Answer::TimedOut => {
                    log(&synthetic, "denied");
                    return Err(deny(&synthetic, "No answer in time, so denied.".into()));
                }
            }
        }
    }
    let mut warnings = Vec::new();
    for h in hits.iter().filter(|h| h.policy.enforcement == "warn") {
        log(&h.policy, "warned");
        warnings.push(format!("{}: {}", h.policy.name, h.reason));
    }
    Ok(warnings)
}

async fn proxy(State(gw): State<Arc<Gateway>>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let path = parts.uri.path().trim_start_matches('/');
    let (provider, rest) = path.split_once('/').unwrap_or((path, ""));
    let format = if provider == "anthropic" { Format::Anthropic } else { Format::OpenAi };
    let provider_ok =
        (1..=32).contains(&provider.len()) && provider.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !provider_ok {
        return fail(format, StatusCode::NOT_FOUND, "use /<provider>/<path>, for example /anthropic/v1/messages");
    }

    let Some(tok) = token(&parts.headers) else {
        return fail(format, StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key (x-api-key or Authorization: Bearer)");
    };
    let (key_id, ns, source) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return fail(format, StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key"),
        Err(e) => return fail(format, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };

    // Budgets: refuse, switch model, or notify, before anything is spent.
    let decision = match crate::budget::check(&gw.db, &ns, &key_id) {
        Ok(d) => d,
        Err(e) => return fail(format, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    for message in decision.alerts {
        let _ = gw.alerts.send(BudgetAlert { ns: ns.clone(), message });
    }

    let prefix = secret_prefix(provider);
    let lookup = |key: String| gw.vault.lookup(&gw.db, &ns, &key);
    let base = match lookup(format!("{prefix}_BASE_URL")) {
        Ok(Some(b)) => b,
        Ok(None) => match default_base(provider) {
            Some(b) => b.to_string(),
            None => {
                let msg = format!("no {prefix}_BASE_URL secret in namespace {ns}");
                return fail(format, StatusCode::BAD_REQUEST, &msg);
            }
        },
        Err(e) => return fail(format, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return fail(format, StatusCode::BAD_REQUEST, &format!("{prefix}_BASE_URL must start with http:// or https://"));
    }
    let api_key = match lookup(format!("{prefix}_API_KEY")) {
        Ok(k) => k,
        Err(e) => return fail(format, StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    if api_key.is_none() && crate::providers::preset(provider).is_some_and(|p| p.needs_key) {
        let msg = format!("no {prefix}_API_KEY secret in namespace {ns}; add it with the gateway scope");
        return fail(format, StatusCode::UNAUTHORIZED, &msg);
    }

    let mut bytes = match axum::body::to_bytes(body, MAX_REQUEST).await {
        Ok(b) => b,
        Err(_) => return fail(format, StatusCode::PAYLOAD_TOO_LARGE, "request body is larger than 64 MB"),
    };
    // A secret granted to one command (#87) must never reach a model provider.
    if let Some(name) = gw.grants.leak_in(&ns, &bytes) {
        let _ = gw.db.audit(Some(&ns), &source, "secret.leak_blocked", &format!("{name} in a request to {provider}"));
        return fail(
            format,
            StatusCode::FORBIDDEN,
            &format!("blocked: this request contains the value of the secret {name}, which is only for the command it was granted to"),
        );
    }
    // Secrets sandboxes can read (for every agent, or for chosen ones) never go to a model
    // provider either: if an agent read one into its conversation, the value is replaced here.
    match gw.vault.delivered_values(&gw.db, &ns) {
        Ok(values) if !values.is_empty() => {
            let (clean, hidden) = redact_secrets(&bytes, &values);
            if !hidden.is_empty() {
                let _ = gw.db.audit(Some(&ns), &source, "secret.redacted", &format!("{} in a request to {provider}", hidden.join(", ")));
                bytes = clean.into();
            }
        }
        Ok(_) => {}
        // Can't check: fail closed rather than risk sending a secret out.
        Err(e) => {
            return fail(format, StatusCode::INTERNAL_SERVER_ERROR, &format!("KALYPSO could not check this request for secrets: {e}"))
        }
    }
    let mut model = String::from("unknown");
    let mut stream = false;
    if let Ok(mut json) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        if let Some(m) = json.get("model").and_then(|m| m.as_str()) {
            model = m.to_string();
        }
        stream = json.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
        let mut changed = false;
        // A downgrade starts with the next conversation. Switching models inside one would re-write
        // the whole history to a new cache at the new model's price and drop its thinking, so a
        // conversation already under way keeps its model until it ends.
        if let (Some(to), true) = (&decision.downgrade, json.get("model").is_some()) {
            if starts_conversation(&json) {
                json["model"] = serde_json::Value::String(to.clone());
                model = to.clone();
                changed = true;
            } else {
                tracing::debug!(ns = %ns, to = %to, "budget downgrade waits for the next conversation");
            }
        }
        // Tool output cleanup (#131): tidy tool results before they reach the model.
        let settings = cleanup::settings(&gw.db, &ns);
        let saved = cleanup::clean_request(&mut json, &settings);
        if saved.total() > 0 {
            cleanup::record(&gw.db, &ns, &saved);
            changed = true;
        }
        // Chat Completions streams only report usage when asked to.
        if stream && format == Format::OpenAi && rest.ends_with("chat/completions") {
            json["stream_options"]["include_usage"] = serde_json::Value::Bool(true);
            changed = true;
        }
        if changed {
            bytes = serde_json::to_vec(&json).unwrap_or_default().into();
        }
    }

    let mut url = format!("{}/{}", base.trim_end_matches('/'), rest);
    if let Some(q) = parts.uri.query() {
        url.push('?');
        url.push_str(q);
    }
    let mut headers = reqwest::header::HeaderMap::new();
    for (name, value) in &parts.headers {
        if !hop_header(name) {
            headers.append(name.clone(), value.clone());
        }
    }
    if let Some(k) = &api_key {
        let (name, value) = match format {
            Format::Anthropic => (HeaderName::from_static("x-api-key"), HeaderValue::from_str(k)),
            Format::OpenAi => (header::AUTHORIZATION, HeaderValue::from_str(&format!("Bearer {k}"))),
        };
        match value {
            Ok(v) => {
                headers.insert(name, v);
            }
            Err(_) => return fail(format, StatusCode::BAD_REQUEST, &format!("{prefix}_API_KEY is not a valid header value")),
        }
    }

    let call = Call { gw: gw.clone(), key_id, ns, source, provider: provider.to_string(), model, stream, started: Instant::now() };
    if let Some(msg) = decision.block {
        let _ = gw.blocks.send(BudgetBlocked {
            ns: call.ns.clone(),
            key_id: call.key_id.clone(),
            reason: msg.clone(),
            namespace: decision.block_namespace,
        });
        call.finish(402, None, None);
        return fail(format, StatusCode::PAYMENT_REQUIRED, &msg);
    }
    if let Some(msg) = unpriced(&gw, &call.ns, &call.model) {
        call.finish(402, None, None);
        return fail(format, StatusCode::PAYMENT_REQUIRED, &msg);
    }
    let upstream = match gw.http.request(parts.method.clone(), &url).headers(headers).body(bytes).send().await {
        Ok(r) => r,
        Err(e) => {
            call.finish(502, None, None);
            let msg = format!("could not reach {provider}: {e}");
            return fail(format, StatusCode::BAD_GATEWAY, &msg);
        }
    };

    let status = upstream.status();
    let sse =
        upstream.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|ct| ct.starts_with("text/event-stream"));
    let mut builder = Response::builder().status(status);
    for (name, value) in upstream.headers() {
        if !hop_header(name) {
            builder = builder.header(name, value);
        }
    }
    let mut metered = Metered { call, status: status.as_u16(), meter: Some(Meter::new(format, sse)) };
    let body = upstream.bytes_stream().map(move |chunk| {
        if let (Ok(b), Some(m)) = (&chunk, metered.meter.as_mut()) {
            m.feed(b);
        }
        chunk
    });
    builder.body(Body::from_stream(body)).unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

#[cfg(test)]
mod tests;
