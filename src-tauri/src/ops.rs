//! Operations that span several services, shared by the app's commands (`ipc`) and kalypso's
//! `kx` routes (`gateway::kx`, #146), so a change made from Ask takes exactly the path a click
//! in the app takes: the same validation, the same side effects, the same audit entries.
//!
//! Port forwards and terminals belong to the app window; callers close those themselves.

use crate::agent::supervisor::Supervisor;
use crate::agent::{self, AgentPatch, AgentRecord};
use crate::error::Result;
use crate::sandbox::{self, Runtime, SandboxRecord};
use crate::store::Db;
use crate::task::{self, Board, NewTask, Task};
use crate::vault::{SecretMeta, Vault};

pub async fn sandbox_start(db: &Db, vault: &Vault, rt: &Runtime, ns: &str, id: &str) -> Result<SandboxRecord> {
    let rec = sandbox::start(db, rt, ns, id).await?;
    // The secrets folder is in memory, so it is empty after every (re)start.
    sandbox::deliver_secrets(db, vault, rt, ns, id).await?;
    Ok(rec)
}

pub async fn sandbox_stop(db: &Db, rt: &Runtime, agents: &Supervisor, ns: &str, id: &str) -> Result<SandboxRecord> {
    // Agents first, so their exit isn't mistaken for a crash and restarted.
    agents.stop_sandbox(ns, id, "its sandbox was stopped").await;
    sandbox::stop(db, rt, ns, id).await
}

pub async fn sandbox_delete(db: &Db, rt: &Runtime, agents: &Supervisor, ns: &str, id: &str) -> Result<()> {
    agents.stop_sandbox(ns, id, "its sandbox was deleted").await;
    sandbox::remove(db, rt, ns, id).await
}

/// Changes apply from the agent's next start.
pub async fn agent_update(db: &Db, vault: &Vault, rt: &Runtime, ns: &str, id: &str, patch: AgentPatch) -> Result<AgentRecord> {
    // New grants, or a move to another sandbox, change which secrets running sandboxes hold.
    let regrant = patch.secrets.is_some() || patch.sandbox_id.is_some();
    let a = agent::update(db, ns, id, patch)?;
    if regrant {
        sandbox::redeliver_running(db, vault, rt, ns).await;
    }
    Ok(a)
}

pub async fn agent_delete(db: &Db, agents: &Supervisor, ns: &str, id: &str) -> Result<()> {
    agents.stop(ns, id, "deleted").await?;
    agent::delete(db, ns, id)
}

pub async fn secret_set(db: &Db, vault: &Vault, rt: &Runtime, ns: &str, key: &str, value: &str, scope: &str) -> Result<SecretMeta> {
    let meta = vault.set(db, ns, key, value, scope)?;
    sandbox::redeliver_running(db, vault, rt, ns).await;
    Ok(meta)
}

/// Every Board change wakes the agent the task belongs to, so queued work starts.
async fn after_task_change(board: &Board, t: &Task) {
    board.changed(&t.ns);
    board.pump(&t.ns, &t.agent_id).await;
}

pub async fn task_create(db: &Db, board: &Board, ns: &str, new: NewTask) -> Result<Task> {
    let t = task::create(db, ns, new)?;
    after_task_change(board, &t).await;
    task::get(db, ns, &t.id)
}

pub async fn task_move(db: &Db, board: &Board, ns: &str, id: &str, status: &str) -> Result<Task> {
    let t = task::move_to(db, ns, id, status)?;
    after_task_change(board, &t).await;
    task::get(db, ns, id)
}
