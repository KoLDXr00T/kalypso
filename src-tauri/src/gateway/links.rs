//! Links between agents over the gateway (#23), on the sandbox socket and relay port.
//!
//! - `GET  /_kalypso/links`                   the agents this agent may message, and each link's state
//! - `POST /_kalypso/links/{agent}/message`   send one of them a message (`{"text", "wait"}`), the
//!   same way kalypso's `kx agent send` does
//!
//! An agent may message another only over a link the user made on the Links page. The agent is
//! the one in the key's sandbox, or the one named in `x-kalypso-agent` when several share it.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use super::agents::{deliver, error, fail};
use super::{resolve, token, Gateway};
use crate::agent::{self, AgentRecord};

#[allow(clippy::result_large_err)]
fn sender(gw: &Gateway, headers: &HeaderMap) -> Result<AgentRecord, Response> {
    let Some(tok) = token(headers) else { return Err(fail(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key")) };
    let (key_id, ns, _) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return Err(fail(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key")),
        Err(e) => return Err(error(e)),
    };
    let Ok(Some(sandbox)) = super::secrets::sandbox_of(&gw.db, &key_id) else {
        return Err(fail(StatusCode::FORBIDDEN, "links are for agents, from their sandbox"));
    };
    let here: Vec<AgentRecord> = agent::in_sandbox(&gw.db, &sandbox).unwrap_or_default().into_iter().filter(|a| a.ns == ns).collect();
    let named = headers.get("x-kalypso-agent").and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty());
    let me = match named {
        Some(id) => here.into_iter().find(|a| a.id == id),
        None if here.len() == 1 => here.into_iter().next(),
        None => None,
    };
    me.ok_or_else(|| fail(StatusCode::FORBIDDEN, "say which agent is asking (x-kalypso-agent)"))
}

/// `GET /_kalypso/links`: who this agent can message.
pub async fn list(State(gw): State<Arc<Gateway>>, headers: HeaderMap) -> Response {
    let me = match sender(&gw, &headers) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let all = agent::list(&gw.db, &me.ns).unwrap_or_default();
    match crate::links::reachable(&gw.db, &me.ns, &me.id) {
        Ok(r) => Json(
            r.into_iter()
                .filter_map(|(id, l)| all.iter().find(|a| a.id == id).map(|a| (a, l)))
                .map(|(a, l)| json!({ "name": a.name, "role": a.role, "status": a.status, "link": l.status, "reason": l.reason }))
                .collect::<Vec<_>>(),
        )
        .into_response(),
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
pub struct LinkMessage {
    text: String,
    #[serde(default)]
    wait: Option<u64>,
}

/// `POST /_kalypso/links/{agent}/message`: message a linked agent, and wait for its answer if asked.
pub async fn message(
    State(gw): State<Arc<Gateway>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(req): Json<LinkMessage>,
) -> Response {
    let me = match sender(&gw, &headers) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let Some(to) = agent::list(&gw.db, &me.ns).unwrap_or_default().into_iter().find(|a| a.name == name.trim() && a.id != me.id) else {
        return fail(StatusCode::NOT_FOUND, format!("there is no agent called {name}. See who you can reach with: kx link list"));
    };
    match crate::links::allows(&gw.db, &me.ns, &me.id, &to.id) {
        Ok(true) => {}
        Ok(false) => {
            return fail(
                StatusCode::FORBIDDEN,
                format!("there is no link from you to {}. The user adds links on the Links page; don't try another way.", to.name),
            )
        }
        Err(e) => return error(e),
    }
    let Some(sup) = gw.agents.get().cloned() else { return fail(StatusCode::SERVICE_UNAVAILABLE, "KALYPSO is still starting") };
    deliver(&gw, &sup, &me.name, &to, &req.text, req.wait.unwrap_or(0), "link.message").await
}
