//! What kalypso changed with `kx` (#146), and how to take each change back.
//!
//! Every change `kx` makes is recorded here with a one-line summary and, when it can be undone,
//! the steps that undo it: delete what was created, restore earlier values, recreate what was
//! removed, or flip an assignment back. Ask shows them as cards beside the conversation; Undo is
//! the user's own action, so it needs no approval, but it goes through the same functions as the
//! app's commands, with the same checks.
//!
//! Some changes can't be undone: a deleted sandbox (its files are gone), a secret the user added
//! (they remove it in Vault), a task that has moved on since. Those cards say why.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::supervisor::Supervisor;
use crate::agent::AgentPatch;
use crate::error::{KalypsoError, Result};
use crate::policy::{self, Spec};
use crate::sandbox::Runtime;
use crate::store::Db;
use crate::task::Board;
use crate::vault::{new_id, Vault};
use crate::{budget, mcp, ops, skills, task};

/// The steps that take one change back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Undo {
    DeleteSandbox {
        id: String,
    },
    StartSandbox {
        id: String,
    },
    StopSandbox {
        id: String,
    },
    DeleteRule {
        id: String,
    },
    /// Put an edited rule's fields back.
    RestoreRule {
        id: String,
        name: String,
        rule: String,
        enforcement: String,
        enabled: bool,
        spec: Spec,
    },
    /// Add a deleted rule again (it gets a new id).
    RecreateRule {
        name: String,
        rule: String,
        category: String,
        enforcement: String,
        applies_to: Option<Vec<String>>,
        enabled: bool,
        spec: Spec,
    },
    SetLimit {
        monthly_limit: i64,
        alert_at: f64,
    },
    RemoveCap {
        id: String,
    },
    RecreateCap {
        target: String,
        period: String,
        cap: i64,
        action: String,
        downgrade_to: Option<String>,
    },
    /// An agent's earlier settings (also its secrets, for grants and revokes).
    RestoreAgent {
        id: String,
        name: String,
        role: String,
        model: String,
        effort: String,
        command: String,
        max_turns: u32,
        sandbox_id: Option<String>,
        secrets: Vec<String>,
    },
    AssignSkill {
        skill_id: String,
        agent_id: String,
        on: bool,
    },
    AssignMcp {
        server_id: String,
        agent_id: String,
        on: bool,
    },
    DeleteTask {
        id: String,
    },
    MoveTask {
        id: String,
        status: String,
    },
    DeletePrompt {
        id: String,
    },
    AssignPrompt {
        prompt_id: String,
        agent_id: String,
        on: bool,
    },
}

impl Undo {
    /// The agent's settings as they are now, to restore after `kx` changes them.
    pub fn agent(a: &crate::agent::AgentRecord) -> Self {
        Undo::RestoreAgent {
            id: a.id.clone(),
            name: a.name.clone(),
            role: a.role.clone(),
            model: a.model.clone(),
            effort: a.effort.clone(),
            command: a.command.clone(),
            max_turns: a.max_turns,
            sandbox_id: a.sandbox_id.clone(),
            secrets: a.secrets.clone(),
        }
    }

    pub fn rule(p: &policy::Policy) -> Self {
        Undo::RestoreRule {
            id: p.id.clone(),
            name: p.name.clone(),
            rule: p.rule.clone(),
            enforcement: p.enforcement.clone(),
            enabled: p.enabled,
            spec: p.spec.clone(),
        }
    }

    pub fn recreate_rule(p: &policy::Policy) -> Self {
        Undo::RecreateRule {
            name: p.name.clone(),
            rule: p.rule.clone(),
            category: p.category.clone(),
            enforcement: p.enforcement.clone(),
            applies_to: p.applies_to.clone(),
            enabled: p.enabled,
            spec: p.spec.clone(),
        }
    }

    pub fn recreate_cap(r: &budget::BudgetRule) -> Self {
        Undo::RecreateCap {
            target: r.target.clone(),
            period: r.period.clone(),
            cap: r.cap,
            action: r.action.clone(),
            downgrade_to: r.downgrade_to.clone(),
        }
    }
}

/// One change, as Ask shows it.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct KxChange {
    pub id: String,
    pub ns: String,
    /// The `kx` action, like `sandbox.create`.
    pub action: String,
    /// What changed, in a line: "Created sandbox web (internet)".
    pub summary: String,
    /// Whether Undo is offered.
    pub undoable: bool,
    /// Why it can't be undone, when it can't.
    pub why_not: String,
    /// UTC "YYYY-MM-DD HH:MM:SS".
    pub created_at: String,
    /// When it was undone; empty if it wasn't.
    pub undone_at: String,
}

/// Record a change. `undo` is None when it can't be taken back, with `why_not` saying why.
pub fn record(db: &Db, ns: &str, action: &str, summary: &str, undo: Option<Undo>, why_not: &str) -> Result<String> {
    let id = new_id("kxc");
    let undo = match undo {
        Some(u) => Some(serde_json::to_string(&u).map_err(|e| KalypsoError::Invalid(e.to_string()))?),
        None => None,
    };
    db.with(|c| {
        c.execute(
            "INSERT INTO kx_changes (id, ns, action, summary, undo, why_not) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, ns, action, summary, undo, why_not],
        )?;
        Ok(())
    })?;
    Ok(id)
}

/// The changes made since `since` (UTC "YYYY-MM-DD HH:MM:SS"; "" for all), oldest first.
pub fn list(db: &Db, ns: &str, since: &str) -> Result<Vec<KxChange>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT id, ns, action, summary, undo IS NOT NULL, why_not, created_at, COALESCE(undone_at, '')
               FROM kx_changes WHERE ns = ?1 AND created_at >= ?2 ORDER BY created_at, rowid",
        )?;
        let rows = st
            .query_map((ns, since), |r| {
                Ok(KxChange {
                    id: r.get(0)?,
                    ns: r.get(1)?,
                    action: r.get(2)?,
                    summary: r.get(3)?,
                    undoable: r.get(4)?,
                    why_not: r.get(5)?,
                    created_at: r.get(6)?,
                    undone_at: r.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn stored(db: &Db, ns: &str, id: &str) -> Result<(Option<Undo>, bool)> {
    db.with(|c| {
        let row: Option<(Option<String>, Option<String>)> = rusqlite::OptionalExtension::optional(c.query_row(
            "SELECT undo, undone_at FROM kx_changes WHERE ns = ?1 AND id = ?2",
            (ns, id),
            |r| Ok((r.get(0)?, r.get(1)?)),
        ))?;
        let Some((undo, undone)) = row else { return Err(KalypsoError::NotFound(format!("change {id}"))) };
        let undo = undo.and_then(|u| serde_json::from_str(&u).ok());
        Ok((undo, undone.is_some()))
    })
}

/// Everything undoing needs: the same parts the app's commands use.
pub struct Ctx<'a> {
    pub db: &'a Db,
    pub vault: &'a Vault,
    pub rt: &'a Runtime,
    pub sup: &'a Supervisor,
    pub board: &'a Board,
}

/// Take a change back, as the user. Once undone it stays undone.
pub async fn undo(cx: &Ctx<'_>, ns: &str, id: &str) -> Result<KxChange> {
    let (steps, undone) = stored(cx.db, ns, id)?;
    if undone {
        return Err(KalypsoError::Conflict("this change was already undone".into()));
    }
    let Some(steps) = steps else { return Err(KalypsoError::Conflict("this change can't be undone".into())) };
    apply(cx, ns, steps).await?;
    cx.db.with(|c| {
        c.execute("UPDATE kx_changes SET undone_at = CURRENT_TIMESTAMP WHERE ns = ?1 AND id = ?2", (ns, id))?;
        Ok(())
    })?;
    cx.db.audit(Some(ns), "user", "kx.undo", id)?;
    list(cx.db, ns, "")?.into_iter().find(|c| c.id == id).ok_or_else(|| KalypsoError::NotFound(format!("change {id}")))
}

async fn apply(cx: &Ctx<'_>, ns: &str, steps: Undo) -> Result<()> {
    let db = cx.db;
    match steps {
        Undo::DeleteSandbox { id } => ops::sandbox_delete(db, cx.rt, cx.sup, ns, &id).await,
        Undo::StartSandbox { id } => ops::sandbox_start(db, cx.vault, cx.rt, ns, &id).await.map(|_| ()),
        Undo::StopSandbox { id } => ops::sandbox_stop(db, cx.rt, cx.sup, ns, &id).await.map(|_| ()),
        Undo::DeleteRule { id } => policy::delete(db, ns, &id),
        Undo::RestoreRule { id, name, rule, enforcement, enabled, spec } => {
            let patch = policy::PolicyPatch {
                name: Some(name),
                rule: Some(rule),
                enforcement: Some(enforcement),
                enabled: Some(enabled),
                spec: Some(spec),
            };
            policy::update(db, ns, &id, patch).map(|_| ())
        }
        Undo::RecreateRule { name, rule, category, enforcement, applies_to, enabled, spec } => {
            let new = policy::NewPolicy { name, rule, category, enforcement, applies_to, spec, everywhere: None };
            let p = policy::create(db, ns, new)?;
            if !enabled {
                policy::update(db, ns, &p.id, policy::PolicyPatch { enabled: Some(false), ..Default::default() })?;
            }
            Ok(())
        }
        Undo::SetLimit { monthly_limit, alert_at } => budget::set(db, ns, monthly_limit, alert_at).map(|_| ()),
        Undo::RemoveCap { id } => budget::delete_rule(db, ns, &id),
        Undo::RecreateCap { target, period, cap, action, downgrade_to } => {
            budget::create_rule(db, ns, budget::NewBudgetRule { target, period, cap, action, downgrade_to }).map(|_| ())
        }
        Undo::RestoreAgent { id, name, role, model, effort, command, max_turns, sandbox_id, secrets } => {
            let patch = AgentPatch {
                name: Some(name),
                role: Some(role),
                model: Some(model),
                effort: Some(effort),
                command: Some(command),
                max_turns: Some(max_turns),
                sandbox_id,
                secrets: Some(secrets),
                ..Default::default()
            };
            let a = ops::agent_update(db, cx.vault, cx.rt, ns, &id, patch).await?;
            cx.sup.announce(ns, &a.id);
            Ok(())
        }
        Undo::AssignSkill { skill_id, agent_id, on } => skills::assign(db, ns, &skill_id, &agent_id, on).map(|_| ()),
        Undo::AssignMcp { server_id, agent_id, on } => mcp::assign(db, ns, &server_id, &agent_id, on).map(|_| ()),
        Undo::DeleteTask { id } => {
            let t = task::get(db, ns, &id)?;
            if t.status == "running" {
                return Err(KalypsoError::Conflict(format!("\"{}\" is running now; stop it on the Board first", t.title)));
            }
            task::delete(db, ns, &id)
        }
        Undo::MoveTask { id, status } => ops::task_move(db, cx.board, ns, &id, &status).await.map(|_| ()),
        Undo::DeletePrompt { id } => crate::prompts::delete(db, ns, &id),
        Undo::AssignPrompt { prompt_id, agent_id, on } => crate::prompts::assign(db, ns, &prompt_id, &agent_id, on),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_round_trip_and_changes_list_in_order() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
        let steps = Undo::SetLimit { monthly_limit: 5_000_000, alert_at: 0.8 };
        let a = record(&db, "work", "budget.limit", "Monthly limit $5.00 to $50.00", Some(steps.clone()), "").unwrap();
        let b = record(&db, "work", "sandbox.delete", "Deleted sandbox old", None, "its files are gone").unwrap();
        record(&db, "lab", "rule.add", "Added rule x", Some(Undo::DeleteRule { id: "p1".into() }), "").unwrap();

        let all = list(&db, "work", "").unwrap();
        assert_eq!(all.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), [a.as_str(), b.as_str()]);
        assert!(all[0].undoable && !all[1].undoable);
        assert_eq!(all[1].why_not, "its files are gone");
        assert_eq!(stored(&db, "work", &a).unwrap(), (Some(steps), false));
        assert!(stored(&db, "lab", &a).is_err(), "another namespace's change");
        assert!(list(&db, "work", "2999-01-01 00:00:00").unwrap().is_empty());
    }
}
