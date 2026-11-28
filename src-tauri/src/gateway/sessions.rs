//! Agent sessions over the gateway (#128), on the sandbox socket and relay port only. A runner
//! loads its agent's session when it starts and appends each turn as it goes, so the
//! conversation lives in KALYPSO and survives the sandbox.
//!
//! - `GET  /_kalypso/sessions/{agent}`           the current session: the latest checkpoint and
//!   what follows it (see `agent::session::View`)
//! - `POST /_kalypso/sessions/{agent}/messages`  append turns (`agent::session::Append`)
//!
//! The caller's gateway key must belong to the sandbox the agent is assigned to.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use super::agents::{error, fail};
use super::{resolve, token, Gateway};
use crate::agent::{self, session};

/// The agent `id`, if the request's key belongs to the sandbox it runs in: (namespace, agent id).
#[allow(clippy::result_large_err)]
fn owner(gw: &Gateway, headers: &HeaderMap, id: &str) -> Result<(String, String), Response> {
    let Some(tok) = token(headers) else { return Err(fail(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key")) };
    let (key_id, ns, _) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return Err(fail(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key")),
        Err(e) => return Err(error(e)),
    };
    let sandbox = match super::secrets::sandbox_of(&gw.db, &key_id) {
        Ok(Some(sb)) => sb,
        _ => return Err(fail(StatusCode::FORBIDDEN, "only an agent's own sandbox can use its session")),
    };
    match agent::get(&gw.db, &ns, id) {
        Ok(a) if a.sandbox_id.as_deref() == Some(sandbox.as_str()) => Ok((ns, a.id)),
        _ => Err(fail(StatusCode::NOT_FOUND, "no such agent in this sandbox")),
    }
}

pub async fn load(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let (ns, id) = match owner(&gw, &headers, &id) {
        Ok(o) => o,
        Err(r) => return r,
    };
    match session::view(&gw.db, &ns, &id) {
        Ok(v) => Json(v).into_response(),
        Err(e) => error(e),
    }
}

pub async fn append(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>, body: axum::body::Bytes) -> Response {
    let (ns, id) = match owner(&gw, &headers, &id) {
        Ok(o) => o,
        Err(r) => return r,
    };
    let req: session::Append = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return fail(StatusCode::BAD_REQUEST, format!("expected {{session, messages}}: {e}")),
    };
    match session::append(&gw.db, &ns, &id, &req) {
        Ok(next) => Json(json!({ "next_seq": next })).into_response(),
        Err(e) => error(e),
    }
}
