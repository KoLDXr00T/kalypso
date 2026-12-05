//! Agent management for the master agent (`agent::master`), on the sandbox socket and relay
//! port only. The caller must be a sandbox that holds its namespace's master agent; it can
//! then list, create, start, message, wait for, stop and delete the namespace's other agents.
//! Everything it does is audited under its own name, and it can never act on itself.
//!
//! - `GET    /_kalypso/agents`                      the other agents
//! - `POST   /_kalypso/agents`                      create one, in its own sandbox (`max_turns`
//!   per task defaults to [`master::WORKER_TURNS`]; at most [`master::MAX_WORKERS`] of its own)
//! - `GET    /_kalypso/agents/{name}?limit=&wait=`  its state and recent transcript; `wait` holds
//!   the answer until its newest message has been answered
//! - `POST   /_kalypso/agents/{name}/start|stop`
//! - `POST   /_kalypso/agents/{name}/message`       send a message (starting it if needed) and,
//!   with `wait`, return the answer to that message, not to one queued before it
//! - `DELETE /_kalypso/agents/{name}`
//! - `GET    /_kalypso/memory`                      what the master remembers, with ids
//! - `POST   /_kalypso/memory`                      save a fact (if the user allows memory)
//! - `POST   /_kalypso/memory/{id}` | `DELETE /_kalypso/memory/{id}`  correct or drop one
//!
//! Its plans and their tasks on the Board are in `gateway::tasks`.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{resolve, token, Gateway};
use crate::agent::supervisor::{AgentUpdate, Supervisor};
use crate::agent::{self, master, AgentRecord, Answer, NewAgent};
use crate::error::KalypsoError;

/// Longest a request may wait for an agent's answer; the master can ask again.
const MAX_WAIT: u64 = 1800;
const MAX_TEXT: usize = 6000;

pub(super) fn fail(status: StatusCode, msg: impl std::fmt::Display) -> Response {
    (status, Json(json!({ "error": msg.to_string() }))).into_response()
}

pub(super) fn error(e: KalypsoError) -> Response {
    let status = match &e {
        KalypsoError::NotFound(_) => StatusCode::NOT_FOUND,
        KalypsoError::Invalid(_) => StatusCode::BAD_REQUEST,
        KalypsoError::Conflict(_) => StatusCode::CONFLICT,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    fail(status, e)
}

/// Who is asking: the master agent behind the request's gateway key, and the supervisor.
#[allow(clippy::result_large_err)]
pub(super) fn caller(gw: &Gateway, headers: &HeaderMap) -> Result<(AgentRecord, Arc<Supervisor>), Response> {
    let Some(tok) = token(headers) else { return Err(fail(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key")) };
    let (key_id, ns, _) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return Err(fail(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key")),
        Err(e) => return Err(error(e)),
    };
    let sandbox = match super::secrets::sandbox_of(&gw.db, &key_id) {
        Ok(Some(sb)) => sb,
        _ => return Err(fail(StatusCode::FORBIDDEN, "only the master agent can manage agents")),
    };
    let me = agent::in_sandbox(&gw.db, &sandbox).unwrap_or_default().into_iter().find(|a| a.master && a.ns == ns);
    let Some(me) = me else { return Err(fail(StatusCode::FORBIDDEN, "only the namespace's master agent can manage agents")) };
    let Some(sup) = gw.agents.get().cloned() else { return Err(fail(StatusCode::SERVICE_UNAVAILABLE, "KALYPSO is still starting")) };
    Ok((me, sup))
}

/// The namespace's agent called `name`, never the master itself.
#[allow(clippy::result_large_err)]
pub(super) fn worker(gw: &Gateway, me: &AgentRecord, name: &str) -> Result<AgentRecord, Response> {
    match agent::list(&gw.db, &me.ns) {
        Ok(all) => all
            .into_iter()
            .find(|a| a.name == name && !a.master)
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no agent called {name}. See them with: kx agent list"))),
        Err(e) => Err(error(e)),
    }
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_TEXT {
        return s.to_string();
    }
    let mut end = MAX_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} more characters)", &s[..end], s.len() - end)
}

fn view(a: &AgentRecord) -> Value {
    json!({ "name": a.name, "role": a.role, "model": a.model, "runtime": a.runtime, "status": a.status, "reason": a.status_reason, "repo": a.repo })
}

pub async fn list(State(gw): State<Arc<Gateway>>, headers: HeaderMap) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    match agent::list(&gw.db, &me.ns) {
        Ok(all) => Json(all.iter().filter(|a| !a.master).map(view).collect::<Vec<_>>()).into_response(),
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
pub struct Create {
    name: String,
    role: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    task: Option<String>,
    /// Reasoning effort: low for lookups and summaries, medium for routine work, high for hard problems.
    #[serde(default)]
    effort: Option<String>,
    /// Model turns per task; [`master::WORKER_TURNS`] when not given.
    #[serde(default)]
    max_turns: Option<u32>,
}

pub async fn create(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Json(req): Json<Create>) -> Response {
    let (me, sup) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let ns = me.ns.clone();
    let Some(rt) = gw.rt.get() else { return fail(StatusCode::SERVICE_UNAVAILABLE, "no container engine is connected") };
    let existing = match agent::list(&gw.db, &ns) {
        Ok(a) => a,
        Err(e) => return error(e),
    };
    // Only the agents it made count: the user's own agents are theirs, whatever their number.
    if master::own_workers(&existing) >= master::MAX_WORKERS {
        return fail(
            StatusCode::CONFLICT,
            format!(
                "you already made {} agents, the most you may have. Reuse one, or delete one of yours whose work is finished.",
                master::MAX_WORKERS
            ),
        );
    }
    let max_turns = req.max_turns.unwrap_or(master::WORKER_TURNS);
    if !(1..=master::MAX_WORKER_TURNS).contains(&max_turns) {
        return fail(StatusCode::BAD_REQUEST, format!("--max-turns must be between 1 and {}", master::MAX_WORKER_TURNS));
    }
    let name = req.name.trim().to_string();
    // The same model as the master unless told otherwise, on the runtime that model needs.
    let model = req.model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).unwrap_or_else(|| me.model.clone());
    let runtime = if model.contains('/') { "openai-compat" } else { "claude-sdk" };
    let repo = req.repo.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    let repo_account = if repo.is_some() {
        match crate::github::for_ns(&gw.db, &ns).unwrap_or_default().into_iter().next() {
            Some(a) => Some(a.id),
            None => return fail(StatusCode::BAD_REQUEST, "this namespace has no GitHub account connected, so agents can't be linked to a repository. Ask the user to connect one in Settings."),
        }
    } else {
        None
    };
    let sandbox_id = match master::sandbox_named(&gw.db, rt, &ns, &name).await {
        Ok(id) => id,
        Err(e) => return error(e),
    };
    let task = req.task.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    let new = NewAgent {
        name: name.clone(),
        role: Some(req.role),
        runtime: runtime.into(),
        model: Some(model),
        sandbox_id: Some(sandbox_id),
        command: task.clone(),
        max_turns: Some(max_turns),
        restart: Some("on-failure".into()),
        max_restarts: None,
        repo,
        repo_account,
        effort: req.effort.map(|e| e.trim().to_string()).filter(|e| !e.is_empty()),
    };
    let created = match agent::create_by(&gw.db, &ns, new, "kalypso") {
        Ok(a) => a,
        Err(e) => return error(e),
    };
    let _ = gw.db.audit(Some(&ns), &me.name, "master.agent.create", &name);
    sup.announce(&ns, &created.id);
    if task.is_some() {
        return match sup.start(&ns, &created.id).await {
            Ok(a) => Json(view(&a)).into_response(),
            Err(e) => fail(StatusCode::BAD_GATEWAY, format!("{name} was created but didn't start: {e}")),
        };
    }
    Json(view(&created)).into_response()
}

/// `limit` and `wait` from the query string.
pub(super) fn param(query: Option<&str>, key: &str) -> Option<u64> {
    query?.split('&').find_map(|kv| kv.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
}

pub async fn show(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(name): Path<String>, RawQuery(q): RawQuery) -> Response {
    let (me, sup) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let a = match worker(&gw, &me, &name) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if let Some(secs) = param(q.as_deref(), "wait") {
        let rx = sup.subscribe();
        // Already answered or never started: answer from the transcript instead of waiting.
        let pending = if a.status == "running" { agent::pending_input(&gw.db, &a) } else { None };
        let Some((run_id, input)) = pending else {
            return Json(outcome(&gw, &a, last_reply(&gw, &a), false)).into_response();
        };
        let ahead = agent::answers_ahead(&gw.db, &run_id, input);
        let (reply, timed_out) = until_answered(&gw, &sup, rx, &a, &run_id, input, ahead, secs).await;
        return Json(outcome(&gw, &a, reply, timed_out)).into_response();
    }
    let mut v = view(&a);
    v["log"] = json!(recent(&gw, &a, param(q.as_deref(), "limit").unwrap_or(30).clamp(1, 200) as u32));
    Json(v).into_response()
}

#[derive(Deserialize)]
pub struct Message {
    text: String,
    /// Seconds to wait for the answer; 0 returns as soon as the message is delivered.
    #[serde(default)]
    wait: Option<u64>,
}

pub async fn act(
    State(gw): State<Arc<Gateway>>,
    headers: HeaderMap,
    Path((name, action)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let (me, sup) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let a = match worker(&gw, &me, &name) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let ns = me.ns.clone();
    match action.as_str() {
        "start" => {
            if sup.is_live(&a.id) {
                return Json(view(&a)).into_response();
            }
            let _ = gw.db.audit(Some(&ns), &me.name, "master.agent.start", &name);
            match sup.start(&ns, &a.id).await {
                Ok(a) => Json(view(&a)).into_response(),
                Err(e) => error(e),
            }
        }
        "stop" => {
            let _ = gw.db.audit(Some(&ns), &me.name, "master.agent.stop", &name);
            match sup.stop(&ns, &a.id, &format!("stopped by {}", me.name)).await {
                Ok(a) => Json(view(&a)).into_response(),
                Err(e) => error(e),
            }
        }
        "message" => {
            let msg: Message = match serde_json::from_slice(&body) {
                Ok(m) => m,
                Err(e) => return fail(StatusCode::BAD_REQUEST, format!("expected {{\"text\": \"...\"}}: {e}")),
            };
            deliver(&gw, &sup, &me.name, &a, &msg.text, msg.wait.unwrap_or(0), "master.agent.message").await
        }
        other => fail(StatusCode::NOT_FOUND, format!("unknown action {other}")),
    }
}

pub async fn remove(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(name): Path<String>) -> Response {
    let (me, sup) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let a = match worker(&gw, &me, &name) {
        Ok(a) => a,
        Err(r) => return r,
    };
    // Deleting asks the user first (#146): its conversation and runs go with it.
    if let Err(r) = super::kx::ask(&gw, &me, &format!("delete agent {name}"), "it stops, and its conversation and runs are removed").await {
        return r;
    }
    let _ = gw.db.audit(Some(&me.ns), &me.name, "master.agent.delete", &name);
    match crate::store::acting_as(&me.name, crate::ops::agent_delete(&gw.db, &sup, &me.ns, &a.id)).await {
        Ok(()) => {
            sup.announce(&me.ns, &a.id);
            Json(json!({ "deleted": name })).into_response()
        }
        Err(e) => error(e),
    }
}

/// Wait until the agent has answered the message on line `input` of `run_id` (after the answers
/// to `ahead` messages queued before it), it stops, or time runs out. Every check reads the
/// transcript, so a burst of lines the listener missed changes nothing.
/// Send `text` to agent `a` for `sender` (starting it if needed) and, when `wait` > 0, wait up
/// to that many seconds for its answer. kalypso's `kx agent send` and linked agents (#23) both
/// come through here.
pub(super) async fn deliver(
    gw: &Arc<Gateway>,
    sup: &Arc<Supervisor>,
    sender: &str,
    a: &AgentRecord,
    text: &str,
    wait: u64,
    audit: &str,
) -> Response {
    let (ns, name) = (a.ns.clone(), a.name.clone());
    let text = text.trim();
    if text.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "the message is empty");
    }
    if a.status == "paused" {
        return fail(StatusCode::CONFLICT, format!("{name} is paused ({}). The user has to resume it.", a.status_reason));
    }
    // Listen before sending, so a fast answer isn't missed.
    let rx = sup.subscribe();
    if !sup.is_live(&a.id) {
        if let Err(e) = sup.start(&ns, &a.id).await {
            return fail(StatusCode::BAD_GATEWAY, format!("{name} didn't start: {e}"));
        }
    }
    let _ = gw.db.audit(Some(&ns), sender, audit, &name);
    // The agent may still be on earlier messages (a `--wait 0`, a wait that ran out): it
    // answers them in order, so the answer to this one comes after theirs.
    let (run_id, input) = match sup.send_tracked(&ns, &a.id, text).await {
        Ok(sent) => sent,
        Err(e) => return error(e),
    };
    let ahead = agent::answers_ahead(&gw.db, &run_id, input);
    if wait == 0 {
        let queued = if ahead > 0 { format!("it answers {ahead} earlier message(s) first") } else { String::new() };
        return Json(json!({ "name": name, "status": "running", "reason": queued, "reply": "", "delivered": true })).into_response();
    }
    let (reply, timed_out) = until_answered(gw, sup, rx, a, &run_id, input, ahead, wait).await;
    Json(outcome(gw, a, reply, timed_out)).into_response()
}

#[allow(clippy::too_many_arguments)]
async fn until_answered(
    gw: &Gateway,
    sup: &Supervisor,
    mut rx: tokio::sync::broadcast::Receiver<AgentUpdate>,
    a: &AgentRecord,
    run_id: &str,
    input: i64,
    ahead: usize,
    secs: u64,
) -> (Answer, bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs.min(MAX_WAIT));
    loop {
        let answer = agent::answer_to(&gw.db, &a.ns, run_id, input, ahead).unwrap_or_default();
        if answer.ended.is_some() {
            return (answer, false);
        }
        // It stopped, was paused, or restarted into a new run that never got the message.
        let now = agent::get(&gw.db, &a.ns, &a.id).unwrap_or_else(|_| a.clone());
        let same_run = agent::latest_run(&gw.db, a).is_some_and(|r| r.id == run_id && r.ended_at.is_none());
        if !sup.is_live(&a.id) || !same_run || matches!(now.status.as_str(), "stopped" | "failed" | "paused") {
            return (answer, false);
        }
        // Until something about this agent changes.
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Err(_) => return (agent::answer_to(&gw.db, &a.ns, run_id, input, ahead).unwrap_or_default(), true),
                Ok(Ok(u)) if u.agent_id != a.id => continue,
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => break,
                Ok(Err(_)) => return (answer, false),
            }
        }
    }
}

/// The answer to the agent's newest message (or what it said in its run if it got none).
fn last_reply(gw: &Gateway, a: &AgentRecord) -> Answer {
    let Some(run) = agent::latest_run(&gw.db, a) else { return Answer::default() };
    if let Some(input) = agent::last_input(&gw.db, &run.id) {
        let ahead = agent::answers_ahead(&gw.db, &run.id, input);
        return agent::answer_to(&gw.db, &a.ns, &run.id, input, ahead).unwrap_or_default();
    }
    let mut reply = Answer::default();
    for e in agent::latest_events(&gw.db, a) {
        match e.kind.as_str() {
            "text" => reply.texts.push(e.text),
            "result" | "error" => reply.ended = Some((e.kind, e.text)),
            _ => {}
        }
    }
    reply
}

fn outcome(gw: &Gateway, a: &AgentRecord, reply: Answer, timed_out: bool) -> Value {
    let now = agent::get(&gw.db, &a.ns, &a.id).unwrap_or_else(|_| a.clone());
    let mut v = json!({ "name": now.name, "status": now.status, "reason": now.status_reason, "reply": clip(&reply.texts.join("\n\n")), "timed_out": timed_out });
    if let Some((kind, text)) = reply.ended {
        v[kind.as_str()] = json!(text);
    }
    v
}

/// The newest `limit` lines of its newest run.
fn recent(gw: &Gateway, a: &AgentRecord, limit: u32) -> Vec<Value> {
    let Some(run) = agent::latest_run(&gw.db, a) else { return vec![] };
    let events = agent::tail_events(&gw.db, &run.id, limit).unwrap_or_default();
    events.iter().map(|e| json!({ "kind": e.kind, "text": clip(&e.text) })).collect()
}

// ---------- Memory, for every agent (#129) ----------

/// The agent behind a memory request: the one in the key's sandbox, or the one named in the
/// `x-kalypso-agent` header when several share it. Memory must be on.
#[allow(clippy::result_large_err)]
fn member(gw: &Gateway, headers: &HeaderMap) -> Result<AgentRecord, Response> {
    let Some(tok) = token(headers) else { return Err(fail(StatusCode::UNAUTHORIZED, "missing KALYPSO gateway key")) };
    let (key_id, ns, _) = match resolve(&gw.db, tok) {
        Ok(Some(k)) => k,
        Ok(None) => return Err(fail(StatusCode::UNAUTHORIZED, "unknown or revoked KALYPSO gateway key")),
        Err(e) => return Err(error(e)),
    };
    let Ok(Some(sandbox)) = super::secrets::sandbox_of(&gw.db, &key_id) else {
        return Err(fail(StatusCode::FORBIDDEN, "memory is for agents, from their sandbox"));
    };
    let here: Vec<AgentRecord> = agent::in_sandbox(&gw.db, &sandbox).unwrap_or_default().into_iter().filter(|a| a.ns == ns).collect();
    let named = headers.get("x-kalypso-agent").and_then(|v| v.to_str().ok()).map(str::trim).filter(|s| !s.is_empty());
    let me = match named {
        Some(id) => here.into_iter().find(|a| a.id == id),
        None if here.len() == 1 => here.into_iter().next(),
        None => None,
    };
    let Some(me) = me else { return Err(fail(StatusCode::FORBIDDEN, "say which agent is asking (x-kalypso-agent)")) };
    match crate::prompts::memory_on(&gw.db, &me.ns) {
        Ok(true) => Ok(me),
        Ok(false) => Err(fail(StatusCode::FORBIDDEN, "the user has turned memory off; don't save or look anything up")),
        Err(e) => Err(error(e)),
    }
}

fn memory_view(m: &crate::memory::Memory) -> Value {
    json!({ "id": m.id, "about": m.summary, "text": m.text, "scope": m.scope, "source": m.source, "updated": m.updated_at })
}

/// `GET /_kalypso/memory`: every memory the agent can see, newest first.
pub async fn memories(State(gw): State<Arc<Gateway>>, headers: HeaderMap) -> Response {
    let me = match member(&gw, &headers) {
        Ok(m) => m,
        Err(r) => return r,
    };
    match crate::memory::list(&gw.db, &me.ns, crate::memory::Viewer::Agent(&me.id), None, None) {
        Ok(m) => Json(m.iter().map(memory_view).collect::<Vec<_>>()).into_response(),
        Err(e) => error(e),
    }
}

/// `GET /_kalypso/memory/recall?q=…`: memories matching the words (or the one with that id), best first.
pub async fn recall(State(gw): State<Arc<Gateway>>, headers: HeaderMap, RawQuery(q): RawQuery) -> Response {
    let me = match member(&gw, &headers) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let query = q.as_deref().unwrap_or("").split('&').find_map(|kv| kv.strip_prefix("q=")).map(decode).unwrap_or_default();
    match crate::memory::recall(&gw.db, &me.ns, crate::memory::Viewer::Agent(&me.id), &query, 8) {
        Ok(m) => Json(m.iter().map(memory_view).collect::<Vec<_>>()).into_response(),
        Err(e) => error(e),
    }
}

/// A query-string value: `+` is a space, `%XX` a byte.
fn decode(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |j: usize| b.get(j).and_then(|c| (*c as char).to_digit(16));
        match (b[i], hex(i + 1), hex(i + 2)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b'+', _, _) => {
                out.push(b' ');
                i += 1;
            }
            (c, _, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[derive(Deserialize)]
pub struct Remember {
    text: String,
    #[serde(default)]
    about: Option<String>,
    #[serde(default)]
    private: bool,
}

/// `POST /_kalypso/memory`: save a lasting fact (or update the one that says nearly the same).
pub async fn remember(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Json(req): Json<Remember>) -> Response {
    let me = match member(&gw, &headers) {
        Ok(m) => m,
        Err(r) => return r,
    };
    match crate::memory::remember(&gw.db, &me.ns, Some((&me.id, &me.name)), &req.text, req.about.as_deref(), req.private) {
        Ok(s) => {
            Json(json!({ "id": s.memory.id, "about": s.memory.summary, "scope": s.memory.scope, "updated": s.updated })).into_response()
        }
        Err(e) => error(e),
    }
}

/// `POST /_kalypso/memory/{id}`: correct a memory the agent can see.
pub async fn update_memory(
    State(gw): State<Arc<Gateway>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(req): Json<Remember>,
) -> Response {
    let me = match member(&gw, &headers) {
        Ok(m) => m,
        Err(r) => return r,
    };
    match crate::memory::edit(&gw.db, &me.ns, crate::memory::Viewer::Agent(&me.id), &id, &req.text, req.about.as_deref(), &me.name) {
        Ok(m) => Json(json!({ "updated": m.id, "about": m.summary })).into_response(),
        Err(e) => error(e),
    }
}

/// `DELETE /_kalypso/memory/{id}`: drop a memory that no longer holds.
pub async fn forget_memory(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let me = match member(&gw, &headers) {
        Ok(m) => m,
        Err(r) => return r,
    };
    match crate::memory::forget(&gw.db, &me.ns, crate::memory::Viewer::Agent(&me.id), &id, &me.name) {
        Ok(()) => Json(json!({ "forgot": id })).into_response(),
        Err(e) => error(e),
    }
}
