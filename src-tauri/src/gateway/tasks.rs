//! kalypso's plans (#89), for the master agent only: delegated work as Board tasks.
//!
//! - `POST /_kalypso/plans`                      start a plan: `{ "title" }`
//! - `GET  /_kalypso/plans/{id}?wait=`           the plan and its tasks; `wait` holds the answer
//!   until every task has finished
//! - `POST /_kalypso/plans/{id}/tasks`           add a task: `{ "agent", "title", "brief", "after": [task ids] }`
//! - `GET  /_kalypso/tasks/{id}?wait=`           one task; `wait` holds it until it finishes
//! - `GET  /_kalypso/tasks/{id}/log?limit=`      what the agent did for it
//! - `POST /_kalypso/tasks/{id}/cancel|retry|reassign`  (`reassign` takes `{ "agent" }`)
//!
//! The Board does the work: it hands each task to its agent once the tasks it waits for are
//! done, retries a failure once, and skips tasks whose dependencies failed. Every change is
//! audited under the master agent's name.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use super::agents::{caller, error, fail, param};
use super::Gateway;
use crate::agent::{self, AgentRecord};
use crate::task::{self, Board, Plan, Task};

const MAX_WAIT: u64 = 1800;
const MAX_RESULT: usize = 6000;

#[allow(clippy::result_large_err)]
fn board(gw: &Gateway) -> Result<Arc<Board>, Response> {
    gw.board.get().cloned().ok_or_else(|| fail(StatusCode::SERVICE_UNAVAILABLE, "KALYPSO is still starting"))
}

fn finished(t: &Task) -> bool {
    matches!(t.status.as_str(), "done" | "failed" | "review")
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_RESULT {
        return s.to_string();
    }
    let mut end = MAX_RESULT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} more characters)", &s[..end], s.len() - end)
}

fn task_view(t: &Task, agents: &[AgentRecord]) -> Value {
    let name = agents.iter().find(|a| a.id == t.agent_id).map(|a| a.name.clone()).unwrap_or_default();
    json!({
        "id": t.id, "title": t.title, "agent": name, "status": t.status, "note": t.status_note,
        "result": clip(&t.result), "attempts": t.attempts, "after": t.depends_on,
        "seconds": t.seconds, "cost_usd": (t.cost_usd * 10_000.0).round() / 10_000.0,
    })
}

fn plan_view(p: &Plan, agents: &[AgentRecord]) -> Value {
    let open = p.tasks.iter().filter(|t| !finished(t)).count();
    json!({ "id": p.id, "title": p.title, "open": open, "tasks": p.tasks.iter().map(|t| task_view(t, agents)).collect::<Vec<_>>() })
}

fn agents_of(gw: &Gateway, ns: &str) -> Vec<AgentRecord> {
    agent::list(&gw.db, ns).unwrap_or_default()
}

/// Wait for the Board to change until `done()` holds or time runs out; returns true on time-out.
async fn until(board: &Board, ns: &str, secs: u64, mut done: impl FnMut() -> bool) -> bool {
    let mut rx = board.subscribe();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs.min(MAX_WAIT));
    loop {
        if done() {
            return false;
        }
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Err(_) => return true,
            Ok(Ok(changed)) if changed != ns => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => return true,
            Ok(_) => {}
        }
    }
}

#[derive(Deserialize)]
pub struct NewPlan {
    title: String,
}

pub async fn create_plan(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Json(req): Json<NewPlan>) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    match task::create_plan(&gw.db, &me.ns, &req.title) {
        Ok(p) => {
            let _ = gw.db.audit(Some(&me.ns), &me.name, "master.plan.create", &p.title);
            if let Some(b) = gw.board.get() {
                b.changed(&me.ns);
            }
            Json(plan_view(&p, &[])).into_response()
        }
        Err(e) => error(e),
    }
}

pub async fn show_plan(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>, RawQuery(q): RawQuery) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let b = match board(&gw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if let Err(e) = task::plan(&gw.db, &me.ns, &id) {
        return error(e);
    }
    let mut timed_out = false;
    if let Some(secs) = param(q.as_deref(), "wait") {
        let (db, ns) = (gw.db.clone(), me.ns.clone());
        timed_out = until(&b, &me.ns, secs, || task::plan(&db, &ns, &id).map(|p| p.tasks.iter().all(finished)).unwrap_or(true)).await;
    }
    match task::plan(&gw.db, &me.ns, &id) {
        Ok(p) => {
            let mut v = plan_view(&p, &agents_of(&gw, &me.ns));
            v["timed_out"] = json!(timed_out);
            Json(v).into_response()
        }
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
pub struct NewTask {
    agent: String,
    title: String,
    #[serde(default)]
    brief: String,
    #[serde(default)]
    after: Vec<String>,
}

pub async fn create_task(
    State(gw): State<Arc<Gateway>>,
    headers: HeaderMap,
    Path(plan_id): Path<String>,
    Json(req): Json<NewTask>,
) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let b = match board(&gw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let agents = agents_of(&gw, &me.ns);
    let Some(worker) = agents.iter().find(|a| a.name == req.agent.trim() && !a.master) else {
        return fail(
            StatusCode::NOT_FOUND,
            format!("there is no agent called {}. Create it first with: kx-agent create", req.agent.trim()),
        );
    };
    match task::create_delegated(&gw.db, &me.ns, &plan_id, &worker.id, &req.title, &req.brief, &req.after) {
        Ok(t) => {
            let _ = gw.db.audit(Some(&me.ns), &me.name, "master.task.create", &t.title);
            b.changed(&me.ns);
            let (b2, ns, agent_id) = (b.clone(), me.ns.clone(), worker.id.clone());
            tokio::spawn(async move { b2.pump(&ns, &agent_id).await });
            Json(task_view(&t, &agents)).into_response()
        }
        Err(e) => error(e),
    }
}

pub async fn show_task(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>, RawQuery(q): RawQuery) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let b = match board(&gw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    if let Err(e) = task::get(&gw.db, &me.ns, &id) {
        return error(e);
    }
    let mut timed_out = false;
    if let Some(secs) = param(q.as_deref(), "wait") {
        let (db, ns) = (gw.db.clone(), me.ns.clone());
        timed_out = until(&b, &me.ns, secs, || task::get(&db, &ns, &id).map(|t| finished(&t)).unwrap_or(true)).await;
    }
    match task::get(&gw.db, &me.ns, &id) {
        Ok(t) => {
            let mut v = task_view(&t, &agents_of(&gw, &me.ns));
            v["timed_out"] = json!(timed_out);
            Json(v).into_response()
        }
        Err(e) => error(e),
    }
}

pub async fn task_log(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>, RawQuery(q): RawQuery) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let limit = param(q.as_deref(), "limit").unwrap_or(40).clamp(1, 200) as u32;
    match task::activity(&gw.db, &me.ns, &id, limit) {
        Ok(events) => Json(events.iter().map(|e| json!({ "kind": e.kind, "text": clip(&e.text) })).collect::<Vec<_>>()).into_response(),
        Err(e) => error(e),
    }
}

#[derive(Deserialize, Default)]
struct Reassign {
    #[serde(default)]
    agent: String,
}

pub async fn act(
    State(gw): State<Arc<Gateway>>,
    headers: HeaderMap,
    Path((id, action)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let (me, sup) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let b = match board(&gw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let ns = me.ns.clone();
    let t = match task::get(&gw.db, &ns, &id) {
        Ok(t) => t,
        Err(e) => return error(e),
    };
    if t.created_by != "kalypso" {
        return fail(StatusCode::FORBIDDEN, "that task was made on the Board by the user; leave it to them");
    }
    let agents = agents_of(&gw, &ns);
    let result = match action.as_str() {
        "cancel" => {
            let was_running = t.status == "running";
            let r = task::cancel(&gw.db, &ns, &id, &me.name);
            if was_running {
                // The agent's turn for this task is no longer wanted.
                let _ = sup.stop(&ns, &t.agent_id, &format!("task cancelled by {}", me.name)).await;
            }
            r
        }
        "retry" => task::retry(&gw.db, &ns, &id, &me.name),
        "reassign" => {
            let req: Reassign = serde_json::from_slice(&body).unwrap_or_default();
            let Some(to) = agents.iter().find(|a| a.name == req.agent.trim() && !a.master) else {
                return fail(StatusCode::NOT_FOUND, format!("there is no agent called {}", req.agent.trim()));
            };
            if t.status == "running" {
                return fail(StatusCode::CONFLICT, "the task is running; cancel it first, then reassign and retry");
            }
            task::update(&gw.db, &ns, &id, task::TaskPatch { agent_id: Some(to.id.clone()), ..Default::default() }).and_then(|_| {
                if matches!(t.status.as_str(), "failed" | "done") {
                    task::retry(&gw.db, &ns, &id, &me.name)
                } else {
                    task::get(&gw.db, &ns, &id)
                }
            })
        }
        other => return fail(StatusCode::NOT_FOUND, format!("unknown action {other}")),
    };
    match result {
        Ok(t) => {
            let _ = gw.db.audit(Some(&ns), &me.name, &format!("master.task.{action}"), &t.title);
            b.changed(&ns);
            let (b2, ns2, agent_id) = (b.clone(), ns.clone(), t.agent_id.clone());
            tokio::spawn(async move {
                b2.pump(&ns2, &agent_id).await;
                b2.pump_waiting(&ns2).await;
            });
            Json(task_view(&t, &agents)).into_response()
        }
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
pub struct Steer {
    text: String,
}

/// `POST /_kalypso/plans/{id}/steer`: pass the user's new instructions on to the plan's steps.
pub async fn steer_plan(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>, Json(req): Json<Steer>) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let b = match board(&gw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match b.steer(&me.ns, &id, &req.text, "the user").await {
        Ok((running, waiting)) => {
            let _ = gw.db.audit(Some(&me.ns), &me.name, "master.plan.steer", &id);
            Json(json!({ "running": running, "waiting": waiting })).into_response()
        }
        Err(e) => error(e),
    }
}

/// `POST /_kalypso/plans/{id}/stop`: cancel every step that hasn't finished.
pub async fn stop_plan(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let (me, _) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let b = match board(&gw) {
        Ok(b) => b,
        Err(r) => return r,
    };
    match b.stop_plan(&me.ns, &id, &me.name).await {
        Ok(n) => {
            let _ = gw.db.audit(Some(&me.ns), &me.name, "master.plan.stop", &id);
            Json(json!({ "stopped": n })).into_response()
        }
        Err(e) => error(e),
    }
}
