//! The Board (#20): tasks handed to agents, moved along as the agents work.
//!
//! A task moves `queued → running → review → done`, or ends `failed`. The [`Board`] does the
//! moving: when an agent has a queued task it starts the agent if needed, hands it the brief
//! as a message once the agent is free, and when the agent answers puts the task in review
//! with what it said. A person approves (done) or requests changes, which queues it again
//! with their notes. One agent works on one task at a time; the rest wait in priority order.
//!
//! Time and cost add up over every attempt. Cost is what the gateway metered for the agent's
//! sandbox while the task ran, the same numbers the Spend page shows.

use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::supervisor::Supervisor;
use crate::agent::{self, AgentRecord};
use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::new_id;

const PRIORITIES: &[&str] = &["low", "normal", "high"];
const MAX_TITLE: usize = 200;
const MAX_DESCRIPTION: usize = 4_000;
const MAX_NOTE: usize = 4_000;
/// What is kept of the agent's answer for the reviewer.
const MAX_RESULT: usize = 8_000;
const MAX_VERIFY: usize = 1_000;
/// Most attempts a task may be given.
const MAX_ATTEMPTS: u32 = 10;
/// Attempts a task with a check gets when none are asked for: the first and two retries.
pub const CHECKED_ATTEMPTS: u32 = 3;
/// How long a check may run.
const CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);
/// The end of the check's output kept in the result, and in the notes for the next attempt.
const CHECK_RESULT_TAIL: usize = 2_000;
const CHECK_NOTE_TAIL: usize = 4_000;
/// A running task's note while its check runs.
const CHECKING: &str = "checking: ";
/// How review notes from a failed check start, so the brief can say who wrote them.
const CHECK_NOTE: &str = "The automatic check ";

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Task {
    pub id: String,
    pub ns: String,
    pub agent_id: String,
    pub title: String,
    /// The brief: what done looks like, links, constraints.
    pub description: String,
    /// "low", "normal" or "high".
    pub priority: String,
    /// "queued", "running", "review", "done" or "failed".
    pub status: String,
    /// Why it is where it is: the agent's closing line, an error, a reviewer's notes.
    pub status_note: String,
    /// What the agent said when it finished.
    pub result: String,
    /// Notes from the last "request changes", sent with the next attempt.
    pub review_note: String,
    pub attempts: u32,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// Over every attempt, including the one running now.
    pub seconds: u32,
    pub cost_usd: f64,
    /// The plan it belongs to ("" for tasks made on the Board).
    pub plan_id: String,
    /// Tasks that must be done before this one starts.
    pub depends_on: Vec<String>,
    /// "user" (made on the Board, reviewed by a person) or "kalypso" (delegated; done when answered).
    pub created_by: String,
    /// Attempts a failure may use before it stays failed.
    pub max_attempts: u32,
    /// The run and transcript line that handed it over; the answer comes after them.
    #[serde(skip)]
    #[ts(skip)]
    run_id: String,
    #[serde(skip)]
    #[ts(skip)]
    input_event: i64,
    /// Extra instructions sent while it ran; each one is answered before the task ends.
    pub steers: u32,
    /// A command run in the agent's sandbox when it says it's done; the task counts as done only
    /// when it exits 0. "" for none.
    pub verify: String,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct NewTask {
    pub agent_id: String,
    pub title: String,
    #[serde(default)]
    #[ts(optional)]
    pub description: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub priority: Option<String>,
    /// A command that must exit 0 before the task goes to review, such as `npm test`.
    #[serde(default)]
    #[ts(optional)]
    pub verify: Option<String>,
    /// Attempts before it stays failed; 3 when it has a check and this is left out, else 1.
    #[serde(default)]
    #[ts(optional)]
    pub max_attempts: Option<u32>,
}

#[derive(Debug, Clone, Default, Deserialize, TS)]
#[ts(export)]
pub struct TaskPatch {
    #[serde(default)]
    #[ts(optional)]
    pub title: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub description: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub agent_id: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub priority: Option<String>,
    /// "" removes the check.
    #[serde(default)]
    #[ts(optional)]
    pub verify: Option<String>,
    /// Attempts before it stays failed; 3 when it has a check and this is left out, else 1.
    #[serde(default)]
    #[ts(optional)]
    pub max_attempts: Option<u32>,
}

const SELECT: &str = "SELECT t.id, t.ns, t.agent_id, t.title, t.description, t.priority, t.status, t.status_note, t.result,
       t.review_note, t.attempts, t.created_at, t.started_at, t.finished_at,
       t.spent_secs + CASE WHEN t.status = 'running' AND t.started_at IS NOT NULL
         THEN CAST((julianday('now') - julianday(t.started_at)) * 86400 AS INTEGER) ELSE 0 END,
       t.spent_micros + CASE WHEN t.status = 'running' AND t.started_at IS NOT NULL
         THEN COALESCE((SELECT SUM(u.cost_micros) FROM usage_events u JOIN gateway_keys k ON k.id = u.key_id
                        WHERE k.sandbox_id = a.sandbox_id AND u.ts >= t.started_at), 0) ELSE 0 END,
       t.run_id, t.input_event, t.plan_id, t.depends_on, t.created_by, t.max_attempts, t.steers, t.verify
  FROM tasks t JOIN agents a ON a.id = t.agent_id";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: r.get(0)?,
        ns: r.get(1)?,
        agent_id: r.get(2)?,
        title: r.get(3)?,
        description: r.get(4)?,
        priority: r.get(5)?,
        status: r.get(6)?,
        status_note: r.get(7)?,
        result: r.get(8)?,
        review_note: r.get(9)?,
        attempts: r.get(10)?,
        created_at: r.get(11)?,
        started_at: r.get(12)?,
        finished_at: r.get(13)?,
        seconds: r.get::<_, i64>(14)?.max(0) as u32,
        cost_usd: r.get::<_, i64>(15)? as f64 / 1_000_000.0,
        run_id: r.get(16)?,
        input_event: r.get(17)?,
        plan_id: r.get(18)?,
        depends_on: r.get::<_, String>(19)?.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
        created_by: r.get(20)?,
        max_attempts: r.get::<_, i64>(21)?.max(1) as u32,
        steers: r.get::<_, i64>(22)?.max(0) as u32,
        verify: r.get(23)?,
    })
}

/// Queued first, highest priority first, oldest first.
pub fn list(db: &Db, ns: &str) -> Result<Vec<Task>> {
    db.with(|c| {
        let mut st = c.prepare(&format!(
            "{SELECT} WHERE t.ns = ?1
             ORDER BY CASE t.priority WHEN 'high' THEN 0 WHEN 'normal' THEN 1 ELSE 2 END, t.created_at, t.rowid"
        ))?;
        let rows = st.query_map([ns], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn get(db: &Db, ns: &str, id: &str) -> Result<Task> {
    db.with(|c| Ok(c.query_row(&format!("{SELECT} WHERE t.ns = ?1 AND t.id = ?2"), [ns, id], row).optional()?))?
        .ok_or_else(|| KalypsoError::NotFound(format!("task {id}")))
}

fn worker(db: &Db, ns: &str, agent_id: &str) -> Result<AgentRecord> {
    let a = agent::get(db, ns, agent_id)?;
    if a.master {
        return Err(KalypsoError::Invalid(format!("{} works from Ask, not the Board; give the task to one of your agents", a.name)));
    }
    Ok(a)
}

fn check_text(title: &str, description: &str) -> Result<()> {
    if title.trim().is_empty() {
        return Err(KalypsoError::Invalid("give the task a title".into()));
    }
    if title.chars().count() > MAX_TITLE {
        return Err(KalypsoError::Invalid(format!("keep the title under {MAX_TITLE} characters")));
    }
    if description.chars().count() > MAX_DESCRIPTION {
        return Err(KalypsoError::Invalid(format!("keep the description under {MAX_DESCRIPTION} characters")));
    }
    Ok(())
}

fn check_priority(p: &str) -> Result<()> {
    if PRIORITIES.contains(&p) {
        Ok(())
    } else {
        Err(KalypsoError::Invalid(format!("priority must be one of {}", PRIORITIES.join(", "))))
    }
}

fn check_verify(verify: &str) -> Result<()> {
    if verify.chars().count() > MAX_VERIFY {
        return Err(KalypsoError::Invalid(format!("keep the check command under {MAX_VERIFY} characters")));
    }
    Ok(())
}

fn check_attempts(n: u32) -> Result<()> {
    if (1..=MAX_ATTEMPTS).contains(&n) {
        Ok(())
    } else {
        Err(KalypsoError::Invalid(format!("max attempts must be between 1 and {MAX_ATTEMPTS}")))
    }
}

pub fn create(db: &Db, ns: &str, new: NewTask) -> Result<Task> {
    worker(db, ns, &new.agent_id)?;
    let description = new.description.unwrap_or_default();
    check_text(&new.title, &description)?;
    let priority = new.priority.unwrap_or_else(|| "normal".into());
    check_priority(&priority)?;
    let verify = new.verify.unwrap_or_default().trim().to_string();
    check_verify(&verify)?;
    let max_attempts = new.max_attempts.unwrap_or(if verify.is_empty() { 1 } else { CHECKED_ATTEMPTS });
    check_attempts(max_attempts)?;
    let id = new_id("task");
    db.with(|c| {
        c.execute(
            "INSERT INTO tasks (id, ns, agent_id, title, description, priority, verify, max_attempts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (&id, ns, &new.agent_id, new.title.trim(), description.trim(), &priority, &verify, max_attempts),
        )?;
        Ok(())
    })?;
    get(db, ns, &id)
}

pub fn update(db: &Db, ns: &str, id: &str, p: TaskPatch) -> Result<Task> {
    let t = get(db, ns, id)?;
    let title = p.title.unwrap_or(t.title.clone());
    let description = p.description.unwrap_or(t.description.clone());
    check_text(&title, &description)?;
    let priority = p.priority.unwrap_or(t.priority.clone());
    check_priority(&priority)?;
    let agent_id = p.agent_id.unwrap_or(t.agent_id.clone());
    if agent_id != t.agent_id {
        if t.status == "running" {
            return Err(KalypsoError::Invalid("the task is running; move it back to queued before giving it to another agent".into()));
        }
        worker(db, ns, &agent_id)?;
    }
    let verify = p.verify.map(|v| v.trim().to_string()).unwrap_or(t.verify.clone());
    check_verify(&verify)?;
    // A task that gets a check gets retries with it, unless it says how many.
    let max_attempts = match p.max_attempts {
        Some(n) => n,
        None if t.verify.is_empty() && !verify.is_empty() => t.max_attempts.max(CHECKED_ATTEMPTS),
        None => t.max_attempts,
    };
    check_attempts(max_attempts)?;
    db.with(|c| {
        c.execute(
            "UPDATE tasks SET title = ?3, description = ?4, priority = ?5, agent_id = ?6, verify = ?7, max_attempts = ?8
             WHERE ns = ?1 AND id = ?2",
            (ns, id, title.trim(), description.trim(), &priority, &agent_id, &verify, max_attempts),
        )?;
        Ok(())
    })?;
    get(db, ns, id)
}

pub fn delete(db: &Db, ns: &str, id: &str) -> Result<()> {
    get(db, ns, id)?;
    db.with(|c| Ok(c.execute("DELETE FROM tasks WHERE ns = ?1 AND id = ?2", [ns, id])?))?;
    Ok(())
}

// ---------- kalypso's plans (#89) ----------

/// A delegated piece of work gets this many attempts: the first, and one automatic retry.
pub const DELEGATED_ATTEMPTS: u32 = 2;
/// Most tasks one plan may hold.
const MAX_PLAN_TASKS: usize = 12;

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct Plan {
    pub id: String,
    pub ns: String,
    pub title: String,
    pub created_at: String,
    /// In the order they were created.
    pub tasks: Vec<Task>,
}

pub fn create_plan(db: &Db, ns: &str, title: &str) -> Result<Plan> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > MAX_TITLE {
        return Err(KalypsoError::Invalid(format!("give the plan a title under {MAX_TITLE} characters")));
    }
    let id = new_id("plan");
    db.with(|c| Ok(c.execute("INSERT INTO task_plans (id, ns, title) VALUES (?1, ?2, ?3)", (&id, ns, title))?))?;
    plan(db, ns, &id)
}

pub fn plan(db: &Db, ns: &str, id: &str) -> Result<Plan> {
    let (title, created_at): (String, String) = db
        .with(|c| {
            Ok(c.query_row("SELECT title, created_at FROM task_plans WHERE ns = ?1 AND id = ?2", [ns, id], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?)
        })?
        .ok_or_else(|| KalypsoError::NotFound(format!("plan {id}")))?;
    let tasks = db.with(|c| {
        let mut st = c.prepare(&format!("{SELECT} WHERE t.ns = ?1 AND t.plan_id = ?2 ORDER BY t.created_at, t.rowid"))?;
        let rows = st.query_map([ns, id], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    Ok(Plan { id: id.to_string(), ns: ns.to_string(), title, created_at, tasks })
}

/// kalypso's plans made since `since` ("YYYY-MM-DD HH:MM:SS", UTC), newest last.
pub fn plans_since(db: &Db, ns: &str, since: &str) -> Result<Vec<Plan>> {
    let ids: Vec<String> = db.with(|c| {
        let mut st = c.prepare("SELECT id FROM task_plans WHERE ns = ?1 AND created_at >= ?2 ORDER BY created_at, rowid")?;
        let rows = st.query_map([ns, since], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    ids.iter().map(|id| plan(db, ns, id)).collect()
}

/// kalypso's plans in `ns` with steps still queued or running, oldest first.
pub fn open_plans(db: &Db, ns: &str) -> Result<Vec<String>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT p.id FROM task_plans p WHERE p.ns = ?1 AND p.created_by = 'kalypso'
               AND EXISTS (SELECT 1 FROM tasks t WHERE t.plan_id = p.id AND t.status IN ('queued', 'running'))
             ORDER BY p.created_at, p.rowid",
        )?;
        let rows = st.query_map([ns], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(rows)
    })
}

/// A piece of delegated work: done when the agent answers, retried once on failure, and
/// started only after `after` are done.
pub fn create_delegated(db: &Db, ns: &str, plan_id: &str, agent_id: &str, title: &str, brief: &str, after: &[String]) -> Result<Task> {
    worker(db, ns, agent_id)?;
    check_text(title, brief)?;
    let p = plan(db, ns, plan_id)?;
    if p.tasks.len() >= MAX_PLAN_TASKS {
        return Err(KalypsoError::Invalid(format!("a plan can hold up to {MAX_PLAN_TASKS} tasks; start a new plan for the rest")));
    }
    for dep in after {
        if !p.tasks.iter().any(|t| &t.id == dep) {
            return Err(KalypsoError::Invalid(format!("{dep} is not a task in this plan, so nothing can wait for it")));
        }
    }
    let id = new_id("task");
    db.with(|c| {
        c.execute(
            "INSERT INTO tasks (id, ns, agent_id, title, description, plan_id, depends_on, created_by, max_attempts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'kalypso', ?8)",
            (&id, ns, agent_id, title.trim(), brief.trim(), plan_id, after.join(","), DELEGATED_ATTEMPTS),
        )?;
        Ok(())
    })?;
    get(db, ns, &id)
}

/// What the agent did for this task's latest attempt: the brief it got, its tool calls,
/// what it said and how it ended. Empty until the task has been handed over.
pub fn activity(db: &Db, ns: &str, id: &str, limit: u32) -> Result<Vec<agent::AgentEvent>> {
    let t = get(db, ns, id)?;
    if t.run_id.is_empty() {
        return Ok(vec![]);
    }
    let mut events = agent::events(db, ns, &t.run_id, t.input_event - 1, 2000)?;
    // Up to the end of that turn: the agent may have moved on to other work since.
    if let Some(end) = events.iter().position(|e| e.kind == "result" || e.kind == "error") {
        events.truncate(end + 1);
    }
    let skip = events.len().saturating_sub(limit as usize);
    Ok(events.split_off(skip))
}

/// Stop waiting for a task. A running one ends with its agent's current turn ignored.
pub fn cancel(db: &Db, ns: &str, id: &str, by: &str) -> Result<Task> {
    let t = get(db, ns, id)?;
    if matches!(t.status.as_str(), "done" | "failed") {
        return Ok(t);
    }
    finish(db, &t, "failed", &format!("cancelled by {by}"), &t.result)?;
    get(db, ns, id)
}

/// Run a failed (or finished) task again, with a fresh allowance of attempts.
pub fn retry(db: &Db, ns: &str, id: &str, by: &str) -> Result<Task> {
    let t = get(db, ns, id)?;
    if matches!(t.status.as_str(), "queued" | "running") {
        return Ok(t);
    }
    db.with(|c| {
        c.execute(
            "UPDATE tasks SET status = 'queued', status_note = ?3, finished_at = NULL, max_attempts = attempts + ?4
             WHERE ns = ?1 AND id = ?2",
            (ns, id, format!("retry asked by {by}"), t.max_attempts.max(1)),
        )?;
        Ok(())
    })?;
    get(db, ns, id)
}

/// Moved by hand on the board. Only the Board starts tasks, so nothing moves into running;
/// moving a running task elsewhere leaves the agent's answer unused.
pub fn move_to(db: &Db, ns: &str, id: &str, status: &str) -> Result<Task> {
    let t = get(db, ns, id)?;
    match status {
        "running" => return Err(KalypsoError::Invalid("tasks start when their agent picks them up; queue it instead".into())),
        "queued" | "review" | "done" | "failed" => {}
        _ => return Err(KalypsoError::Invalid(format!("unknown status {status}"))),
    }
    if t.status == status {
        return Ok(t);
    }
    close_attempt(db, &t)?;
    db.with(|c| {
        c.execute(
            "UPDATE tasks SET status = ?3, status_note = 'moved by you',
               finished_at = CASE WHEN ?3 = 'queued' THEN NULL ELSE COALESCE(finished_at, CURRENT_TIMESTAMP) END
             WHERE ns = ?1 AND id = ?2",
            (ns, id, status),
        )?;
        Ok(())
    })?;
    get(db, ns, id)
}

/// Approve (done), or request changes: back to queued with the notes for the next attempt.
pub fn review(db: &Db, ns: &str, id: &str, approve: bool, note: &str) -> Result<Task> {
    let t = get(db, ns, id)?;
    if t.status != "review" {
        return Err(KalypsoError::Invalid(format!("the task is {}, not in review", t.status)));
    }
    let note = note.trim();
    if note.chars().count() > MAX_NOTE {
        return Err(KalypsoError::Invalid(format!("keep the notes under {MAX_NOTE} characters")));
    }
    if approve {
        db.with(|c| {
            c.execute("UPDATE tasks SET status = 'done', status_note = 'approved' WHERE ns = ?1 AND id = ?2", [ns, id])?;
            Ok(())
        })?;
    } else {
        if note.is_empty() {
            return Err(KalypsoError::Invalid("say what should change, so the agent knows".into()));
        }
        db.with(|c| {
            c.execute(
                "UPDATE tasks SET status = 'queued', status_note = 'changes requested', review_note = ?3, finished_at = NULL
                 WHERE ns = ?1 AND id = ?2",
                (ns, id, note),
            )?;
            Ok(())
        })?;
    }
    get(db, ns, id)
}

/// Tasks that were running when KALYPSO quit lost their agent (agents restart stopped).
pub fn reset_after_restart(db: &Db) -> Result<usize> {
    let running: Vec<Task> = db.with(|c| {
        let mut st = c.prepare(&format!("{SELECT} WHERE t.status = 'running'"))?;
        let rows = st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    for t in &running {
        finish(db, t, "failed", "KALYPSO closed while it was running; queue it again to retry", "")?;
    }
    Ok(running.len())
}

/// Add the time and cost of the attempt that is ending to the totals.
fn close_attempt(db: &Db, t: &Task) -> Result<()> {
    if t.status != "running" {
        return Ok(());
    }
    db.with(|c| {
        c.execute(
            "UPDATE tasks SET
               spent_secs = spent_secs + CAST((julianday('now') - julianday(started_at)) * 86400 AS INTEGER),
               spent_micros = spent_micros + COALESCE((SELECT SUM(u.cost_micros) FROM usage_events u
                   JOIN gateway_keys k ON k.id = u.key_id JOIN agents a ON a.sandbox_id = k.sandbox_id
                  WHERE a.id = tasks.agent_id AND u.ts >= tasks.started_at), 0)
             WHERE id = ?1 AND started_at IS NOT NULL",
            [&t.id],
        )?;
        Ok(())
    })
}

fn finish(db: &Db, t: &Task, status: &str, note: &str, result: &str) -> Result<()> {
    close_attempt(db, t)?;
    db.with(|c| {
        c.execute(
            "UPDATE tasks SET status = ?2, status_note = ?3, result = ?4, finished_at = CURRENT_TIMESTAMP WHERE id = ?1",
            (&t.id, status, note, clip(result, MAX_RESULT)),
        )?;
        Ok(())
    })
}

/// Record how an attempt ended (see [`settle`]); returns where the task landed.
fn land(db: &Db, t: &Task, status: &'static str, note: String, said: &str) -> Result<&'static str> {
    let (status, note) = settle(t, status, note);
    if status == "queued" {
        requeue(db, t, &note, said)?;
    } else {
        finish(db, t, status, &note, said)?;
    }
    Ok(status)
}

/// An attempt failed with attempts left: back to the queue, keeping why.
fn requeue(db: &Db, t: &Task, note: &str, result: &str) -> Result<()> {
    close_attempt(db, t)?;
    db.with(|c| {
        c.execute(
            "UPDATE tasks SET status = 'queued', status_note = ?2, result = ?3, finished_at = NULL WHERE id = ?1",
            (&t.id, note, clip(result, MAX_RESULT)),
        )?;
        Ok(())
    })
}

/// The last `max` bytes or so of `s`.
fn tail(s: &str, max: usize) -> String {
    let s = s.trim_end();
    if s.len() <= max {
        return s.to_string();
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &s[start..])
}

fn clip(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// What the agent is told.
fn brief(t: &Task) -> String {
    let mut b = format!("New task from the Board: {}\n", t.title);
    if !t.description.is_empty() {
        b.push_str(&format!("\n{}\n", t.description));
    }
    if t.review_note.starts_with(CHECK_NOTE) {
        b.push_str(&format!("\nYou worked on this before. {}\n", t.review_note));
    } else if !t.review_note.is_empty() {
        b.push_str(&format!("\nYou worked on this before. The reviewer asked for these changes:\n{}\n", t.review_note));
    }
    if !t.verify.is_empty() {
        b.push_str(&format!("\nWhen you think you're done, run `{}`. The task only counts as done when it exits 0.\n", t.verify));
    }
    b.push_str("\nWork on it until it is done. Then reply with a short summary of what you did and anything the reviewer should check.");
    b
}

/// What the Board should do next for one agent.
#[derive(Debug, PartialEq)]
enum Step {
    Nothing,
    /// The agent is stopped and has work waiting.
    Start(Task),
    /// The agent is free: hand it this task.
    Hand(Task),
    /// The running task ended: (task, new status, note, what the agent said).
    Finish(Task, &'static str, String, String),
    /// The agent says it's done: run the task's check before it moves on (task, what it said).
    Check(Task, String),
}

fn next_step(db: &Db, a: &AgentRecord, live: bool) -> Result<Step> {
    let all = list(db, &a.ns)?;
    let tasks: Vec<Task> = all.iter().filter(|t| t.agent_id == a.id).cloned().collect();

    if let Some(t) = tasks.iter().find(|t| t.status == "running") {
        // Its check is running; the Board comes back to it when the check ends.
        if t.status_note.starts_with(CHECKING) {
            return Ok(Step::Nothing);
        }
        let events =
            if t.run_id.is_empty() { vec![] } else { agent::events(db, &a.ns, &t.run_id, t.input_event, 2000).unwrap_or_default() };
        let said = events.iter().filter(|e| e.kind == "text").map(|e| e.text.as_str()).collect::<Vec<_>>().join("\n\n");
        // Each steering message is a turn of its own: the task ends with the answer to the last one.
        let ends: Vec<&agent::AgentEvent> = events.iter().filter(|e| e.kind == "result" || e.kind == "error").collect();
        if let Some(end) = ends.get(t.steers as usize).copied() {
            return Ok(if end.kind == "result" && !t.verify.is_empty() {
                Step::Check(t.clone(), said)
            } else if end.kind == "result" {
                Step::Finish(t.clone(), "review", end.text.clone(), said)
            } else {
                Step::Finish(t.clone(), "failed", end.text.clone(), said)
            });
        }
        // The run that had it is over, and nothing answered.
        let current = agent::runs(db, &a.ns, &a.id, 1)?.into_iter().next();
        let run_over = current.as_ref().is_none_or(|r| r.id != t.run_id || r.ended_at.is_some());
        if run_over && matches!(a.status.as_str(), "stopped" | "failed") {
            // A command agent that exits cleanly has done its work.
            let ok = a.status == "stopped" && a.status_reason.contains("exited normally");
            let output = events.iter().filter(|e| e.kind == "output").map(|e| e.text.as_str()).collect::<Vec<_>>().join("\n");
            let note = if a.status_reason.is_empty() { format!("{} stopped", a.name) } else { format!("{}: {}", a.name, a.status_reason) };
            let said = if said.is_empty() { output } else { said };
            if ok && !t.verify.is_empty() {
                return Ok(Step::Check(t.clone(), said));
            }
            return Ok(Step::Finish(t.clone(), if ok { "review" } else { "failed" }, note, said));
        }
        return Ok(Step::Nothing);
    }

    // The next queued task whose dependencies are done. One whose dependency failed is skipped.
    for t in tasks.iter().filter(|t| t.status == "queued") {
        let deps: Vec<&Task> = t.depends_on.iter().filter_map(|d| all.iter().find(|x| &x.id == d)).collect();
        if let Some(bad) = deps.iter().find(|d| d.status == "failed") {
            return Ok(Step::Finish(t.clone(), "failed", format!("skipped: \"{}\" didn't finish", bad.title), String::new()));
        }
        if deps.iter().any(|d| d.status != "done") {
            continue;
        }
        return Ok(match a.status.as_str() {
            "paused" => Step::Nothing,
            "stopped" | "failed" if !live => Step::Start(t.clone()),
            "running" if live && !agent::busy(db, a) => Step::Hand(t.clone()),
            _ => Step::Nothing,
        });
    }
    Ok(Step::Nothing)
}

/// How a finished attempt lands: kalypso's tasks skip review (kalypso merges the results), and
/// a failure with attempts left goes back in the queue with the reason.
fn settle(t: &Task, status: &'static str, note: String) -> (&'static str, String) {
    if status == "review" && t.created_by == "kalypso" {
        return ("done", note);
    }
    if status == "failed" && t.status == "running" && t.attempts < t.max_attempts {
        return ("queued", format!("retrying after: {note}"));
    }
    (status, note)
}

// ---------- task checks (#162) ----------

/// How a task's check ended.
#[derive(Debug, Clone, PartialEq)]
enum CheckRun {
    /// It ran to the end: exit code and output (stdout and stderr).
    Exited(i64, String),
    /// It ran past [`CHECK_TIMEOUT`].
    TimedOut,
    /// It couldn't be run at all (no engine, the sandbox is gone).
    Broken(String),
}

/// Run the task's check in its agent's sandbox, the way the agent runs its own commands:
/// in the repository when the agent has one, else in /work. Never on the host.
async fn run_check(db: &Db, rt: &crate::sandbox::Runtime, t: &Task, timeout: std::time::Duration) -> CheckRun {
    let target = (|| {
        let a = agent::get(db, &t.ns, &t.agent_id)?;
        let sandbox_id =
            a.sandbox_id.clone().ok_or_else(|| KalypsoError::Invalid(format!("{} has no sandbox to run the check in", a.name)))?;
        let sb = crate::sandbox::get(db, &t.ns, &sandbox_id)?;
        Ok::<_, KalypsoError>((a, rt.provider(&sb.runtime)?, sb.id))
    })();
    let (a, provider, sandbox_id) = match target {
        Ok(x) => x,
        Err(e) => return CheckRun::Broken(e.to_string()),
    };
    let (env, cwd) = agent::runtime::with_repo(Vec::new(), &a);
    // The command and directory are arguments, so they need no quoting.
    let mut cmd: Vec<&str> = vec!["env"];
    cmd.extend(env.iter().map(String::as_str));
    cmd.extend(["/bin/sh", "-c", "cd \"$1\" && exec /bin/sh -c \"$2\"", "kalypso-check", &cwd, &t.verify]);
    match tokio::time::timeout(timeout, provider.exec(&t.ns, &sandbox_id, &cmd, false)).await {
        Err(_) => CheckRun::TimedOut,
        Ok(Err(e)) => CheckRun::Broken(e.to_string()),
        Ok(Ok((code, out))) => CheckRun::Exited(code, out),
    }
}

/// What the agent said, then how the check went and the end of its output.
fn with_check(said: &str, verify: &str, how: &str, output: &str) -> String {
    let out = tail(output, CHECK_RESULT_TAIL);
    let block = if out.is_empty() { String::new() } else { format!("\n```\n{out}\n```") };
    let check = format!("\n\n**Check** `{verify}`: {how}{block}");
    let room = MAX_RESULT.saturating_sub(check.len() + 8);
    format!("{}{check}", clip(said.trim(), room))
}

/// Record how the check of `t` (as it was when the check started) ended. Returns where the
/// task landed, or None when the check no longer counts: the task was cancelled, moved or
/// handed out again meanwhile, or was steered and has a new answer to give first.
fn check_done(db: &Db, t: &Task, run: CheckRun, said: &str) -> Result<Option<&'static str>> {
    let cur = get(db, &t.ns, &t.id)?;
    if cur.status != "running" || cur.run_id != t.run_id || !cur.status_note.starts_with(CHECKING) {
        return Ok(None);
    }
    if cur.steers != t.steers {
        // Steered while the check ran: check again once it has answered.
        db.with(|c| Ok(c.execute("UPDATE tasks SET status_note = '' WHERE id = ?1", [&cur.id])?))?;
        return Ok(None);
    }
    let t = &cur;
    let (how, code, output) = match &run {
        CheckRun::Exited(0, out) => {
            let result = with_check(said, &t.verify, "passed", out);
            return land(db, t, "review", "check passed".into(), &result).map(Some);
        }
        CheckRun::Exited(n, out) => (format!("failed (exit {n})"), format!("exit {n}"), out.as_str()),
        CheckRun::TimedOut => {
            let mins = CHECK_TIMEOUT.as_secs() / 60;
            (format!("timed out after {mins} minutes"), format!("timed out after {mins} minutes"), "")
        }
        CheckRun::Broken(e) => {
            // Another attempt by the agent wouldn't help: say why it couldn't run.
            let result = with_check(said, &t.verify, "couldn't run", e);
            finish(db, t, "failed", &format!("couldn't run the check: {e}"), &result)?;
            return Ok(Some("failed"));
        }
    };
    let result = with_check(said, &t.verify, &how, output);
    // The same retry rule, and the same attempts, as any other failure.
    if settle(t, "failed", String::new()).0 == "queued" {
        let last = tail(output, CHECK_NOTE_TAIL);
        let note = format!(
            "{CHECK_NOTE}`{}` failed ({code}). Last output:\n{}\nBefore changing anything, write two or three lines on why it failed and what you'll do differently. Don't edit or delete tests to make the check pass; if a test is wrong, say so in your summary.",
            t.verify,
            if last.is_empty() { "(none)" } else { &last },
        );
        requeue(db, t, &format!("check failed, retrying ({}/{})", t.attempts + 1, t.max_attempts), &result)?;
        db.with(|c| Ok(c.execute("UPDATE tasks SET review_note = ?2 WHERE id = ?1", (&t.id, &note))?))?;
        return Ok(Some("queued"));
    }
    let n = t.attempts;
    finish(db, t, "failed", &format!("check failed after {n} attempt{}", if n == 1 { "" } else { "s" }), &result)?;
    Ok(Some("failed"))
}

/// Moves tasks along as agents work, and tells the UI when the board changed.
pub struct Board {
    db: Arc<Db>,
    sup: Arc<Supervisor>,
    changes: tokio::sync::broadcast::Sender<String>,
    lock: tokio::sync::Mutex<()>,
    /// Set when a task ended, so tasks waiting on it (for other agents) get a look.
    finished: std::sync::atomic::AtomicBool,
    /// Itself, for the checks it runs in the background.
    me: std::sync::Weak<Board>,
}

impl Board {
    pub fn new(db: Arc<Db>, sup: Arc<Supervisor>) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            db,
            sup,
            changes: tokio::sync::broadcast::channel(64).0,
            lock: Default::default(),
            finished: Default::default(),
            me: me.clone(),
        })
    }

    /// Run a task's check without holding the Board, then record how it went and move on.
    /// Boxed as `Send` by hand: it pumps the Board, which spawns checks, and the compiler
    /// can't prove that cycle `Send` on its own.
    fn check(self: Arc<Self>, t: Task, said: String) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(async move { self.check_inner(t, said).await })
    }

    async fn check_inner(self: Arc<Self>, t: Task, said: String) {
        let run = run_check(&self.db, self.sup.runtime(), &t, CHECK_TIMEOUT).await;
        let landed = {
            let _one_at_a_time = self.lock.lock().await;
            check_done(&self.db, &t, run, &said)
        };
        match landed {
            Ok(Some(_)) => self.finished.store(true, std::sync::atomic::Ordering::Relaxed),
            Ok(None) => {}
            Err(e) => tracing::error!(error = %e, task = %t.id, "could not record the task's check"),
        }
        self.changed(&t.ns);
        self.pump(&t.ns, &t.agent_id).await;
        self.follow_up(&t.ns).await;
    }

    /// Every agent in `ns` with queued work: a dependency may have just been met.
    pub async fn pump_waiting(&self, ns: &str) {
        let Ok(all) = list(&self.db, ns) else { return };
        let mut agents: Vec<String> = all.iter().filter(|t| t.status == "queued").map(|t| t.agent_id.clone()).collect();
        agents.dedup();
        agents.sort();
        agents.dedup();
        for id in agents {
            self.pump(ns, &id).await;
        }
    }

    /// Pass new instructions on to a plan (#90): running steps get them as a message (and the
    /// task then ends with the answer to it), waiting steps get them added to their brief.
    /// Returns (running, waiting) steps reached.
    pub async fn steer(&self, ns: &str, plan_id: &str, text: &str, by: &str) -> Result<(u32, u32)> {
        let text = text.trim();
        if text.is_empty() {
            return Err(KalypsoError::Invalid("say what should change".into()));
        }
        if text.chars().count() > MAX_NOTE {
            return Err(KalypsoError::Invalid(format!("keep it under {MAX_NOTE} characters")));
        }
        let p = plan(&self.db, ns, plan_id)?;
        let (mut running, mut waiting) = (0, 0);
        for t in &p.tasks {
            match t.status.as_str() {
                "running" => {
                    let msg = format!("Update from {by} while you work on \"{}\":\n{text}\n\nTake this into account, then reply with your summary as before.", t.title);
                    self.sup.send(ns, &t.agent_id, &msg).await?;
                    self.db.with(|c| Ok(c.execute("UPDATE tasks SET steers = steers + 1 WHERE id = ?1", [&t.id])?))?;
                    running += 1;
                }
                "queued" => {
                    let brief = clip(&format!("{}\n\nUpdate from {by}: {text}", t.description), MAX_DESCRIPTION);
                    self.db.with(|c| Ok(c.execute("UPDATE tasks SET description = ?2 WHERE id = ?1", (&t.id, brief.trim()))?))?;
                    waiting += 1;
                }
                _ => {}
            }
        }
        self.changed(ns);
        Ok((running, waiting))
    }

    /// Stop a whole plan: every step not finished is cancelled, and agents working on one stop.
    pub async fn stop_plan(&self, ns: &str, plan_id: &str, by: &str) -> Result<u32> {
        let p = plan(&self.db, ns, plan_id)?;
        let mut stopped = 0;
        for t in p.tasks.iter().filter(|t| matches!(t.status.as_str(), "queued" | "running")) {
            cancel(&self.db, ns, &t.id, by)?;
            if t.status == "running" {
                let _ = self.sup.stop(ns, &t.agent_id, &format!("plan stopped by {by}")).await;
            }
            stopped += 1;
        }
        self.changed(ns);
        Ok(stopped)
    }

    /// After a pump: if a task ended, give the tasks that may have been waiting on it a look.
    async fn follow_up(&self, ns: &str) {
        for _ in 0..4 {
            if !self.finished.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            self.pump_waiting(ns).await;
        }
    }

    /// Namespaces whose board changed.
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.changes.subscribe()
    }

    pub fn changed(&self, ns: &str) {
        let _ = self.changes.send(ns.to_string());
    }

    /// Follow the supervisor: every status change and every answer may move a task.
    pub fn spawn(self: &Arc<Self>) {
        let me = self.clone();
        let mut updates = self.sup.subscribe();
        tauri::async_runtime::spawn(async move {
            loop {
                match updates.recv().await {
                    Ok(u) => {
                        let ends_turn = u.event.as_ref().is_some_and(|e| e.kind == "result" || e.kind == "error");
                        if u.status.is_some() || ends_turn {
                            me.pump(&u.ns, &u.agent_id).await;
                            me.follow_up(&u.ns).await;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => return,
                }
            }
        });
    }

    /// Move one agent's tasks along as far as they can go right now.
    pub async fn pump(&self, ns: &str, agent_id: &str) {
        let _one_at_a_time = self.lock.lock().await;
        // A few steps at most: finish one task, then hand over the next.
        for _ in 0..3 {
            let Ok(a) = agent::get(&self.db, ns, agent_id) else { return };
            let step = match next_step(&self.db, &a, self.sup.is_live(&a.id)) {
                Ok(s) => s,
                Err(e) => {
                    tracing::error!(error = %e, agent = %a.name, "could not check the agent's tasks");
                    return;
                }
            };
            let done = self.apply(&a, step).await;
            if done {
                return;
            }
        }
    }

    /// Returns true when there is nothing more to do now.
    async fn apply(&self, a: &AgentRecord, step: Step) -> bool {
        let ns = a.ns.as_str();
        match step {
            Step::Nothing => true,
            Step::Finish(t, status, note, said) => {
                if let Err(e) = land(&self.db, &t, status, note, &said) {
                    tracing::error!(error = %e, task = %t.id, "could not finish task");
                    return true;
                }
                self.finished.store(true, std::sync::atomic::Ordering::Relaxed);
                self.changed(ns);
                false
            }
            Step::Check(t, said) => {
                let note = clip(&format!("{CHECKING}{}", t.verify), MAX_NOTE);
                if let Err(e) = self.db.with(|c| Ok(c.execute("UPDATE tasks SET status_note = ?2 WHERE id = ?1", (&t.id, &note))?)) {
                    tracing::error!(error = %e, task = %t.id, "could not start the task's check");
                    return true;
                }
                let t = Task { status_note: note, ..t };
                if let Some(me) = self.me.upgrade() {
                    tauri::async_runtime::spawn(me.check(t, said));
                }
                self.changed(ns);
                true
            }
            Step::Start(t) => {
                // Starting is asynchronous: the agent's "running" update brings us back here.
                if let Err(e) = self.sup.start(ns, &a.id).await {
                    let note = format!("{} couldn't start: {e}", a.name);
                    let _ = finish(&self.db, &t, "failed", &note, "");
                    self.changed(ns);
                }
                true
            }
            Step::Hand(t) => {
                match self.sup.send_tracked(ns, &a.id, &brief(&t)).await {
                    Ok((run_id, event)) => {
                        let r = self.db.with(|c| {
                            c.execute(
                                "UPDATE tasks SET status = 'running', status_note = '', run_id = ?2, input_event = ?3, steers = 0,
                                   attempts = attempts + 1, started_at = CURRENT_TIMESTAMP, finished_at = NULL
                                 WHERE id = ?1",
                                (&t.id, &run_id, event),
                            )?;
                            Ok(())
                        });
                        if let Err(e) = r {
                            tracing::error!(error = %e, task = %t.id, "could not mark task running");
                        }
                    }
                    Err(e) => {
                        let _ = finish(&self.db, &t, "failed", &format!("couldn't hand it to {}: {e}", a.name), "");
                    }
                }
                self.changed(ns);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::NewAgent;

    fn db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');
                 INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-1','work','box','fake','alpine',1,512,'isolated');",
            )?)
        })
        .unwrap();
        db
    }

    fn worker_agent(db: &Db, name: &str) -> AgentRecord {
        let new = NewAgent {
            name: name.into(),
            role: None,
            runtime: "command".into(),
            model: None,
            sandbox_id: Some("sb-1".into()),
            command: Some("sh agent.sh".into()),
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        };
        agent::create(db, "work", new).unwrap()
    }

    fn task(db: &Db, agent: &str, title: &str, priority: &str) -> Task {
        let new = NewTask {
            agent_id: agent.into(),
            title: title.into(),
            description: Some("Make it so.".into()),
            priority: Some(priority.into()),
            verify: None,
            max_attempts: None,
        };
        create(db, "work", new).unwrap()
    }

    fn status(db: &Db, a: &AgentRecord, s: &str, reason: &str) -> AgentRecord {
        agent::set_status(db, &a.id, s, reason).unwrap();
        agent::get(db, "work", &a.id).unwrap()
    }

    /// Hand a task over the way the Board does: a run, an input line, the task marked running.
    fn hand(db: &Db, a: &AgentRecord, t: &Task) -> String {
        let run = agent::begin_run(db, "work", &a.id, 1).unwrap();
        let input = agent::add_event(db, &run, "input", &brief(t)).unwrap();
        db.with(|c| {
            c.execute(
                "UPDATE tasks SET status = 'running', run_id = ?2, input_event = ?3, attempts = attempts + 1, started_at = CURRENT_TIMESTAMP WHERE id = ?1",
                (&t.id, &run, input),
            )?;
            Ok(())
        })
        .unwrap();
        run
    }

    #[test]
    fn creating_checks_the_task_and_its_agent() {
        let db = db();
        let a = worker_agent(&db, "coder");
        let t = task(&db, &a.id, "  Fix the flaky login test ", "high");
        assert_eq!((t.title.as_str(), t.status.as_str(), t.priority.as_str()), ("Fix the flaky login test", "queued", "high"));

        let bad = |title: &str, priority: &str| {
            create(
                &db,
                "work",
                NewTask {
                    agent_id: a.id.clone(),
                    title: title.into(),
                    description: None,
                    priority: Some(priority.into()),
                    verify: None,
                    max_attempts: None,
                },
            )
        };
        assert!(bad(" ", "normal").unwrap_err().to_string().contains("title"));
        assert!(bad("ok", "urgent").unwrap_err().to_string().contains("priority"));
        assert!(bad(&"x".repeat(MAX_TITLE + 1), "normal").is_err());

        // The master agent works from Ask.
        let m = worker_agent(&db, "kalypso");
        db.with(|c| Ok(c.execute("UPDATE agents SET master = 1 WHERE id = ?1", [&m.id])?)).unwrap();
        let err = create(
            &db,
            "work",
            NewTask { agent_id: m.id.clone(), title: "x".into(), description: None, priority: None, verify: None, max_attempts: None },
        )
        .unwrap_err();
        assert!(err.to_string().contains("Ask"), "{err}");

        // Another namespace can't see it.
        assert!(get(&db, "lab", &t.id).is_err());
    }

    #[test]
    fn queued_work_starts_the_agent_then_goes_to_it_in_priority_order() {
        let db = db();
        let a = worker_agent(&db, "coder");
        let low = task(&db, &a.id, "Tidy the README", "low");
        let high = task(&db, &a.id, "Fix the outage", "high");

        // Stopped: start it. Starting or paused: wait.
        assert_eq!(next_step(&db, &a, false).unwrap(), Step::Start(get(&db, "work", &high.id).unwrap()));
        let starting = status(&db, &a, "starting", "");
        assert_eq!(next_step(&db, &starting, false).unwrap(), Step::Nothing);
        let paused = status(&db, &a, "paused", "by you");
        assert_eq!(next_step(&db, &paused, true).unwrap(), Step::Nothing);

        // Running and free: the high-priority task goes first.
        let running = status(&db, &a, "running", "");
        let Step::Hand(first) = next_step(&db, &running, true).unwrap() else { panic!("expected a hand-over") };
        assert_eq!(first.id, high.id);
        hand(&db, &running, &first);

        // While it works on that, the low one waits.
        assert_eq!(next_step(&db, &running, true).unwrap(), Step::Nothing);
        assert_eq!(get(&db, "work", &low.id).unwrap().status, "queued");
    }

    #[test]
    fn the_answer_moves_the_task_to_review_or_failed() {
        let db = db();
        let a = worker_agent(&db, "coder");
        let a = status(&db, &a, "running", "");
        let t = task(&db, &a.id, "Fix the flaky login test", "normal");
        let run = hand(&db, &a, &t);
        agent::add_event(&db, &run, "text", "It now waits for the redirect. 20 of 20 runs pass.").unwrap();
        assert_eq!(next_step(&db, &a, true).unwrap(), Step::Nothing, "no result yet");
        agent::add_event(&db, &run, "result", "Done · 9 turns").unwrap();

        let Step::Finish(ft, to, note, said) = next_step(&db, &a, true).unwrap() else { panic!("expected a finish") };
        assert_eq!((to, note.as_str()), ("review", "Done · 9 turns"));
        assert!(said.contains("20 of 20"));
        finish(&db, &ft, to, &note, &said).unwrap();
        let reviewed = get(&db, "work", &t.id).unwrap();
        assert_eq!((reviewed.status.as_str(), reviewed.attempts), ("review", 1));
        assert!(reviewed.finished_at.is_some());

        // An error ends it as failed.
        let t2 = task(&db, &a.id, "Upgrade the SDK", "normal");
        let run2 = hand(&db, &a, &t2);
        agent::add_event(&db, &run2, "error", "The model provider refused the key").unwrap();
        let Step::Finish(_, to, note, _) = next_step(&db, &a, true).unwrap() else { panic!("expected a finish") };
        assert_eq!((to, note.as_str()), ("failed", "The model provider refused the key"));
    }

    #[test]
    fn an_agent_that_stops_mid_task_fails_it() {
        let db = db();
        let a = worker_agent(&db, "coder");
        let a = status(&db, &a, "running", "");
        let t = task(&db, &a.id, "Long job", "normal");
        let run = hand(&db, &a, &t);
        agent::end_run(&db, &run, Some(137), "crashed", "exit 137", 1).unwrap();
        let gone = status(&db, &a, "failed", "gave up after 3 restarts");
        let Step::Finish(_, to, note, _) = next_step(&db, &gone, false).unwrap() else { panic!("expected a finish") };
        assert_eq!(to, "failed");
        assert!(note.contains("gave up after 3 restarts"), "{note}");
    }

    #[test]
    fn review_approves_or_sends_back_with_notes() {
        let db = db();
        let a = worker_agent(&db, "coder");
        let t = task(&db, &a.id, "Write the changelog", "normal");
        assert!(review(&db, "work", &t.id, true, "").unwrap_err().to_string().contains("not in review"));

        db.with(|c| Ok(c.execute("UPDATE tasks SET status = 'review' WHERE id = ?1", [&t.id])?)).unwrap();
        assert!(review(&db, "work", &t.id, false, "  ").unwrap_err().to_string().contains("what should change"));
        let back = review(&db, "work", &t.id, false, "Mention the MIT licence").unwrap();
        assert_eq!((back.status.as_str(), back.review_note.as_str()), ("queued", "Mention the MIT licence"));
        assert!(brief(&back).contains("The reviewer asked for these changes:\nMention the MIT licence"));

        db.with(|c| Ok(c.execute("UPDATE tasks SET status = 'review' WHERE id = ?1", [&t.id])?)).unwrap();
        assert_eq!(review(&db, "work", &t.id, true, "").unwrap().status, "done");
    }

    #[test]
    fn moving_by_hand_never_starts_a_task_and_restarts_fail_running_ones() {
        let db = db();
        let a = worker_agent(&db, "coder");
        let t = task(&db, &a.id, "Anything", "normal");
        assert!(move_to(&db, "work", &t.id, "running").is_err());
        assert_eq!(move_to(&db, "work", &t.id, "done").unwrap().status, "done");
        let again = move_to(&db, "work", &t.id, "queued").unwrap();
        assert_eq!((again.status.as_str(), again.finished_at.as_deref()), ("queued", None));

        let a = status(&db, &a, "running", "");
        hand(&db, &a, &again);
        assert_eq!(reset_after_restart(&db).unwrap(), 1);
        let failed = get(&db, "work", &t.id).unwrap();
        assert_eq!(failed.status, "failed");
        assert!(failed.status_note.contains("KALYPSO closed"));

        // Deleting its agent deletes it.
        agent::delete(&db, "work", &a.id).unwrap();
        assert!(list(&db, "work").unwrap().is_empty());
    }

    // ---------- kalypso's plans (#89) ----------

    /// The agent answers its current task; the Board records how it landed.
    fn answer(db: &Db, a: &AgentRecord, run: &str, kind: &str, text: &str) -> &'static str {
        agent::add_event(db, run, "text", text).unwrap();
        agent::add_event(db, run, kind, text).unwrap();
        let Step::Finish(t, to, note, said) = next_step(db, a, true).unwrap() else { panic!("expected a finish") };
        land(db, &t, to, note, &said).unwrap()
    }

    #[test]
    fn two_independent_steps_go_to_two_agents_at_once_and_end_done() {
        let db = db();
        let api = status(&db, &worker_agent(&db, "api"), "running", "");
        let docs = status(&db, &worker_agent(&db, "docs"), "running", "");
        let p = create_plan(&db, "work", "Add rate limiting and update the docs").unwrap();
        let t1 = create_delegated(&db, "work", &p.id, &api.id, "Add rate limiting", "Limit /login to 5 a minute", &[]).unwrap();
        let t2 = create_delegated(&db, "work", &p.id, &docs.id, "Document the limit", "Say what the limit is", &[]).unwrap();
        assert_eq!((t1.created_by.as_str(), t1.max_attempts), ("kalypso", DELEGATED_ATTEMPTS));
        assert!(t2.depends_on.is_empty(), "independent steps wait for nothing");

        // Both start straight away, each on its own agent.
        let Step::Hand(h1) = next_step(&db, &api, true).unwrap() else { panic!("api should get its step") };
        let Step::Hand(h2) = next_step(&db, &docs, true).unwrap() else { panic!("docs should get its step") };
        let (r1, r2) = (hand(&db, &api, &h1), hand(&db, &docs, &h2));

        // Answers make them done, not "review": kalypso merges the results.
        assert_eq!(answer(&db, &api, &r1, "result", "Added a limiter"), "done");
        assert_eq!(answer(&db, &docs, &r2, "result", "Updated README"), "done");
        let p = plan(&db, "work", &p.id).unwrap();
        assert!(p.tasks.iter().all(|t| t.status == "done"));
        assert!(p.tasks[0].result.contains("Added a limiter"));

        // What each agent did is there to read for its task.
        let log = activity(&db, "work", &t1.id, 50).unwrap();
        assert_eq!(log.first().map(|e| e.kind.as_str()), Some("input"));
        assert_eq!(log.last().map(|e| e.kind.as_str()), Some("result"));
    }

    #[test]
    fn a_step_waits_for_the_one_it_depends_on() {
        let db = db();
        let api = status(&db, &worker_agent(&db, "api"), "running", "");
        let docs = status(&db, &worker_agent(&db, "docs"), "running", "");
        let p = create_plan(&db, "work", "Ship the limiter").unwrap();
        let first = create_delegated(&db, "work", &p.id, &api.id, "Add rate limiting", "", &[]).unwrap();
        let second = create_delegated(&db, "work", &p.id, &docs.id, "Document it", "", std::slice::from_ref(&first.id)).unwrap();
        assert_eq!(second.depends_on, vec![first.id.clone()]);

        // docs is free, but its step waits.
        assert_eq!(next_step(&db, &docs, true).unwrap(), Step::Nothing);
        let Step::Hand(h) = next_step(&db, &api, true).unwrap() else { panic!() };
        let run = hand(&db, &api, &h);
        assert_eq!(next_step(&db, &docs, true).unwrap(), Step::Nothing, "still running");
        answer(&db, &api, &run, "result", "Done");

        // Now it can start.
        let Step::Hand(h2) = next_step(&db, &docs, true).unwrap() else { panic!("the dependent step should start") };
        assert_eq!(h2.id, second.id);
    }

    #[test]
    fn a_failed_step_is_retried_once_then_reported_and_its_dependents_skipped() {
        let db = db();
        let api = status(&db, &worker_agent(&db, "api"), "running", "");
        let docs = status(&db, &worker_agent(&db, "docs"), "running", "");
        let p = create_plan(&db, "work", "Ship the limiter").unwrap();
        let first = create_delegated(&db, "work", &p.id, &api.id, "Add rate limiting", "", &[]).unwrap();
        let second = create_delegated(&db, "work", &p.id, &docs.id, "Document it", "", std::slice::from_ref(&first.id)).unwrap();

        // First attempt fails: back in the queue, with the reason.
        let Step::Hand(h) = next_step(&db, &api, true).unwrap() else { panic!() };
        let run = hand(&db, &api, &h);
        assert_eq!(answer(&db, &api, &run, "error", "tests don't compile"), "queued");
        let again = get(&db, "work", &first.id).unwrap();
        assert!(again.status_note.contains("retrying after: tests don't compile"), "{}", again.status_note);

        // Second attempt fails too: it stays failed.
        let Step::Hand(h) = next_step(&db, &api, true).unwrap() else { panic!("the retry should be handed over") };
        let run = hand(&db, &api, &h);
        assert_eq!(answer(&db, &api, &run, "error", "still broken"), "failed");
        assert_eq!(get(&db, "work", &first.id).unwrap().attempts, 2);

        // The step that waited on it is skipped, saying why.
        let Step::Finish(t, to, note, said) = next_step(&db, &docs, true).unwrap() else { panic!("expected a skip") };
        assert_eq!(land(&db, &t, to, note, &said).unwrap(), "failed");
        assert!(get(&db, "work", &second.id).unwrap().status_note.contains("Add rate limiting"));

        // Retry gives it a fresh attempt; cancel stops waiting.
        assert_eq!(retry(&db, "work", &first.id, "kalypso").unwrap().status, "queued");
        let c = cancel(&db, "work", &first.id, "kalypso").unwrap();
        assert_eq!((c.status.as_str(), c.status_note.as_str()), ("failed", "cancelled by kalypso"));
    }

    #[test]
    fn board_tasks_made_by_people_still_go_to_review() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "coder"), "running", "");
        let t = task(&db, &a.id, "Fix it", "normal");
        let run = hand(&db, &a, &t);
        assert_eq!(answer(&db, &a, &run, "result", "Fixed"), "review");
        // And a person's task isn't retried automatically.
        let t2 = task(&db, &a.id, "Break it", "normal");
        let run2 = hand(&db, &a, &t2);
        assert_eq!(answer(&db, &a, &run2, "error", "nope"), "failed");
    }

    #[test]
    fn a_steered_step_ends_with_the_answer_to_the_last_message() {
        let db = db();
        let api = status(&db, &worker_agent(&db, "api"), "running", "");
        let p = create_plan(&db, "work", "Store sessions").unwrap();
        let t = create_delegated(&db, "work", &p.id, &api.id, "Pick a database", "", &[]).unwrap();
        let Step::Hand(h) = next_step(&db, &api, true).unwrap() else { panic!() };
        let run = hand(&db, &api, &h);
        // The user steers while it works: the message is queued behind the current turn.
        db.with(|c| Ok(c.execute("UPDATE tasks SET steers = steers + 1 WHERE id = ?1", [&t.id])?)).unwrap();
        agent::add_event(&db, &run, "input", "Update from you: use Postgres, not SQLite").unwrap();
        // The first turn's answer doesn't end it...
        agent::add_event(&db, &run, "result", "Chose SQLite").unwrap();
        assert_eq!(next_step(&db, &api, true).unwrap(), Step::Nothing, "waits for the steered turn");
        // ...the answer to the steering message does.
        assert_eq!(answer(&db, &api, &run, "result", "Switched to Postgres"), "done");
        assert_eq!(get(&db, "work", &t.id).unwrap().status_note, "Switched to Postgres");
    }

    #[test]
    fn plans_check_their_steps() {
        let db = db();
        let a = worker_agent(&db, "api");
        assert!(create_plan(&db, "work", " ").is_err());
        let p = create_plan(&db, "work", "A plan").unwrap();
        let other = create_plan(&db, "work", "Another").unwrap();
        let t = create_delegated(&db, "work", &other.id, &a.id, "Elsewhere", "", &[]).unwrap();
        // A dependency must be a step of the same plan.
        let err = create_delegated(&db, "work", &p.id, &a.id, "Step", "", std::slice::from_ref(&t.id)).unwrap_err();
        assert!(err.to_string().contains("not a task in this plan"), "{err}");
        assert!(create_delegated(&db, "work", "plan-nope", &a.id, "Step", "", &[]).is_err());
        assert_eq!(plans_since(&db, "work", "2000-01-01 00:00:00").unwrap().len(), 2);
    }

    // ---------- task checks (#162) ----------

    /// A sandbox engine whose commands exit with these codes, in order.
    fn engine(exits: &[(i64, &str)]) -> (Arc<crate::sandbox::tests::FakeProvider>, crate::sandbox::Runtime) {
        let fake = Arc::new(crate::sandbox::tests::FakeProvider::default());
        fake.exits.lock().unwrap().extend(exits.iter().map(|(c, o)| (*c, o.to_string())));
        (fake.clone(), crate::sandbox::Runtime::with(vec![fake]))
    }

    fn checked_task(db: &Db, agent: &str, verify: &str, max_attempts: Option<u32>) -> Task {
        let new = NewTask {
            agent_id: agent.into(),
            title: "Fix the flaky login test".into(),
            description: Some("Make it pass.".into()),
            priority: None,
            verify: Some(verify.into()),
            max_attempts,
        };
        create(db, "work", new).unwrap()
    }

    /// What the Board does for a Check step: mark it checking, run the check, record it.
    async fn run_step(db: &Db, rt: &crate::sandbox::Runtime, step: Step) -> Option<&'static str> {
        let Step::Check(t, said) = step else { panic!("expected a check, got {step:?}") };
        let note = format!("{CHECKING}{}", t.verify);
        db.with(|c| Ok(c.execute("UPDATE tasks SET status_note = ?2 WHERE id = ?1", (&t.id, &note))?)).unwrap();
        let t = Task { status_note: note, ..t };
        let run = run_check(db, rt, &t, CHECK_TIMEOUT).await;
        check_done(db, &t, run, &said).unwrap()
    }

    /// The agent answers its current task; the step that follows.
    fn answered(db: &Db, a: &AgentRecord, run: &str, kind: &str, text: &str) -> Step {
        agent::add_event(db, run, "text", text).unwrap();
        agent::add_event(db, run, kind, text).unwrap();
        next_step(db, a, true).unwrap()
    }

    #[test]
    fn a_check_command_brings_retries_and_goes_in_the_brief() {
        let db = db();
        let a = worker_agent(&db, "coder");
        let plain = task(&db, &a.id, "Plain", "normal");
        assert_eq!((plain.verify.as_str(), plain.max_attempts), ("", 1));
        assert!(!brief(&plain).contains("exits 0"));

        let t = checked_task(&db, &a.id, "  npm test ", None);
        assert_eq!((t.verify.as_str(), t.max_attempts), ("npm test", CHECKED_ATTEMPTS));
        assert!(brief(&t).contains("When you think you're done, run `npm test`. The task only counts as done when it exits 0."));
        assert_eq!(checked_task(&db, &a.id, "npm test", Some(5)).max_attempts, 5);
        assert!(create(
            &db,
            "work",
            NewTask {
                verify: Some("x".into()),
                max_attempts: Some(0),
                ..NewTask { agent_id: a.id.clone(), title: "t".into(), description: None, priority: None, verify: None, max_attempts: None }
            }
        )
        .is_err());

        // Adding a check later brings the retries too; an explicit number wins; "" removes it.
        let p = update(&db, "work", &plain.id, TaskPatch { verify: Some("cargo test".into()), ..Default::default() }).unwrap();
        assert_eq!((p.verify.as_str(), p.max_attempts), ("cargo test", CHECKED_ATTEMPTS));
        let p = update(&db, "work", &plain.id, TaskPatch { max_attempts: Some(2), ..Default::default() }).unwrap();
        assert_eq!(p.max_attempts, 2);
        let p = update(&db, "work", &plain.id, TaskPatch { verify: Some(" ".into()), ..Default::default() }).unwrap();
        assert_eq!(p.verify, "");
        assert!(update(&db, "work", &plain.id, TaskPatch { verify: Some("x".repeat(MAX_VERIFY + 1)), ..Default::default() }).is_err());
    }

    #[test]
    fn a_run_stopped_at_its_limit_fails_or_is_retried_once_for_a_plan_step() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "coder"), "running", "");
        // The runtime turns {"t":"result","ok":false} into an error event, keeping the text.
        let t = task(&db, &a.id, "Big job", "normal");
        let run = hand(&db, &a, &t);
        assert_eq!(answer(&db, &a, &run, "error", "Stopped at its limit of 40 turns · 40 turns"), "failed");
        let failed = get(&db, "work", &t.id).unwrap();
        assert_eq!(failed.status_note, "Stopped at its limit of 40 turns · 40 turns");

        // Even with a check, it never gets checked or reviewed.
        let c = checked_task(&db, &a.id, "npm test", Some(1));
        let run = hand(&db, &a, &c);
        assert_eq!(answer(&db, &a, &run, "error", "Stopped at its budget"), "failed");

        // kalypso's plan step gets its one retry.
        let p = create_plan(&db, "work", "Plan").unwrap();
        let s = create_delegated(&db, "work", &p.id, &a.id, "Step", "", &[]).unwrap();
        let run = hand(&db, &a, &s);
        assert_eq!(answer(&db, &a, &run, "error", "Stopped at its limit of 40 turns"), "queued");
        assert!(get(&db, "work", &s.id).unwrap().status_note.contains("Stopped at its limit"));
    }

    #[tokio::test]
    async fn no_check_goes_to_review_as_before() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "coder"), "running", "");
        let (fake, _) = engine(&[]);
        let t = task(&db, &a.id, "Fix it", "normal");
        let run = hand(&db, &a, &t);
        let Step::Finish(ft, to, note, said) = answered(&db, &a, &run, "result", "Fixed") else { panic!("expected a finish") };
        assert_eq!(land(&db, &ft, to, note, &said).unwrap(), "review");
        let t = get(&db, "work", &t.id).unwrap();
        assert_eq!((t.status_note.as_str(), t.result.as_str()), ("Fixed", "Fixed"));
        assert!(fake.execs.lock().unwrap().is_empty(), "nothing ran");
    }

    #[tokio::test]
    async fn a_passing_check_sends_it_to_review_with_the_output() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "coder"), "running", "");
        let (fake, rt) = engine(&[(0, "Tests: 42 passed\n")]);
        let t = checked_task(&db, &a.id, "npm test", None);
        let run = hand(&db, &a, &t);
        let step = answered(&db, &a, &run, "result", "Fixed the race");
        // While it runs the task stays running, and the Board waits for it.
        let Step::Check(..) = &step else { panic!("expected a check") };
        assert_eq!(run_step(&db, &rt, step).await, Some("review"));
        let t = get(&db, "work", &t.id).unwrap();
        assert_eq!((t.status.as_str(), t.status_note.as_str()), ("review", "check passed"));
        assert!(t.result.contains("Fixed the race") && t.result.contains("Tests: 42 passed"), "{}", t.result);

        // Run in the agent's sandbox, from /work (no repository), with the command as an argument.
        let cmd = fake.execs.lock().unwrap()[0].clone();
        assert_eq!(cmd[cmd.len() - 2..], ["/work".to_string(), "npm test".to_string()]);
        assert_eq!(cmd[0], "env");
    }

    #[tokio::test]
    async fn the_board_waits_while_the_check_runs() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "coder"), "running", "");
        let t = checked_task(&db, &a.id, "npm test", None);
        let other = task(&db, &a.id, "Next", "normal");
        let run = hand(&db, &a, &t);
        answered(&db, &a, &run, "result", "Done");
        db.with(|c| Ok(c.execute("UPDATE tasks SET status_note = 'checking: npm test' WHERE id = ?1", [&t.id])?)).unwrap();
        assert_eq!(next_step(&db, &a, true).unwrap(), Step::Nothing);
        assert_eq!(get(&db, "work", &other.id).unwrap().status, "queued");
        // Moved by hand meanwhile: the check's outcome is dropped.
        let checking = get(&db, "work", &t.id).unwrap();
        move_to(&db, "work", &t.id, "queued").unwrap();
        assert_eq!(check_done(&db, &checking, CheckRun::Exited(0, String::new()), "Done").unwrap(), None);
        assert_eq!(get(&db, "work", &t.id).unwrap().status, "queued");
    }

    #[tokio::test]
    async fn a_passing_check_finishes_a_plan_step() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "api"), "running", "");
        let (_, rt) = engine(&[(0, "ok")]);
        let p = create_plan(&db, "work", "Plan").unwrap();
        let s = create_delegated(&db, "work", &p.id, &a.id, "Step", "", &[]).unwrap();
        update(&db, "work", &s.id, TaskPatch { verify: Some("make check".into()), ..Default::default() }).unwrap();
        let run = hand(&db, &a, &get(&db, "work", &s.id).unwrap());
        let step = answered(&db, &a, &run, "result", "Built it");
        assert_eq!(run_step(&db, &rt, step).await, Some("done"));
        assert_eq!(get(&db, "work", &s.id).unwrap().status_note, "check passed");
    }

    #[tokio::test]
    async fn a_failing_check_requeues_with_notes_then_fails_at_the_limit() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "coder"), "running", "");
        let (_, rt) = engine(&[(1, "FAIL login.test.ts\nexpected 200, got 500"), (2, "still red")]);
        let t = checked_task(&db, &a.id, "npm test", Some(2));

        // First attempt: the check fails, so it goes back with the output and a reflection asked for.
        let run = hand(&db, &a, &t);
        let step = answered(&db, &a, &run, "result", "Fixed");
        assert_eq!(run_step(&db, &rt, step).await, Some("queued"));
        let again = get(&db, "work", &t.id).unwrap();
        assert_eq!((again.status.as_str(), again.status_note.as_str(), again.attempts), ("queued", "check failed, retrying (2/2)", 1));
        assert!(
            again.review_note.starts_with("The automatic check `npm test` failed (exit 1). Last output:\nFAIL login.test.ts"),
            "{}",
            again.review_note
        );
        assert!(again.review_note.contains("Don't edit or delete tests"));
        assert!(again.result.contains("expected 200, got 500"));
        // The next attempt is told why.
        let b = brief(&again);
        assert!(
            b.contains("You worked on this before. The automatic check `npm test` failed (exit 1)") && !b.contains("The reviewer asked"),
            "{b}"
        );

        // Second attempt: attempts go up by one, and at the limit it stays failed.
        let Step::Hand(h) = next_step(&db, &a, true).unwrap() else { panic!("the retry should be handed over") };
        let run = hand(&db, &a, &h);
        let step = answered(&db, &a, &run, "result", "Fixed for real");
        assert_eq!(run_step(&db, &rt, step).await, Some("failed"));
        let failed = get(&db, "work", &t.id).unwrap();
        assert_eq!((failed.status.as_str(), failed.status_note.as_str(), failed.attempts), ("failed", "check failed after 2 attempts", 2));
        assert!(failed.result.contains("still red"));

        // A check that runs too long fails the same way; one that can't run fails at once.
        let t2 = checked_task(&db, &a.id, "sleep 9999", Some(1));
        let run = hand(&db, &a, &t2);
        let Step::Check(c, said) = answered(&db, &a, &run, "result", "Done") else { panic!() };
        db.with(|x| Ok(x.execute("UPDATE tasks SET status_note = 'checking: sleep 9999' WHERE id = ?1", [&c.id])?)).unwrap();
        let c = get(&db, "work", &c.id).unwrap();
        assert_eq!(check_done(&db, &c, CheckRun::TimedOut, &said).unwrap(), Some("failed"));
        assert!(get(&db, "work", &t2.id).unwrap().result.contains("timed out after 10 minutes"));
    }

    #[tokio::test]
    async fn a_steered_task_is_checked_after_its_last_answer() {
        let db = db();
        let a = status(&db, &worker_agent(&db, "api"), "running", "");
        let (fake, rt) = engine(&[(0, "ok")]);
        let t = checked_task(&db, &a.id, "npm test", None);
        let run = hand(&db, &a, &t);
        db.with(|c| Ok(c.execute("UPDATE tasks SET steers = 1 WHERE id = ?1", [&t.id])?)).unwrap();
        agent::add_event(&db, &run, "input", "Update from you: use Postgres").unwrap();
        // The answer to the first turn is not the end: no check yet.
        agent::add_event(&db, &run, "result", "Chose SQLite").unwrap();
        assert_eq!(next_step(&db, &a, true).unwrap(), Step::Nothing);
        assert!(fake.execs.lock().unwrap().is_empty());
        // The answer to the steering message is.
        let step = answered(&db, &a, &run, "result", "Switched to Postgres");
        let Step::Check(..) = &step else { panic!("expected a check") };
        assert_eq!(run_step(&db, &rt, step).await, Some("review"));

        // Steered while its check ran: that check doesn't count, and the next answer is checked.
        let t2 = checked_task(&db, &a.id, "npm test", None);
        let run = hand(&db, &a, &t2);
        let Step::Check(c, said) = answered(&db, &a, &run, "result", "Done") else { panic!() };
        db.with(|x| Ok(x.execute("UPDATE tasks SET status_note = 'checking: npm test' WHERE id = ?1", [&c.id])?)).unwrap();
        let checking = get(&db, "work", &c.id).unwrap();
        db.with(|x| Ok(x.execute("UPDATE tasks SET steers = 1 WHERE id = ?1", [&c.id])?)).unwrap();
        assert_eq!(check_done(&db, &checking, CheckRun::Exited(0, String::new()), &said).unwrap(), None);
        assert_eq!(next_step(&db, &a, true).unwrap(), Step::Nothing, "waits for the steered answer");
        let Step::Check(..) = answered(&db, &a, &run, "result", "Done again") else { panic!("expected a check") };
    }

    #[test]
    fn check_output_is_kept_short() {
        assert_eq!(tail("abc", 10), "abc");
        assert_eq!(tail("0123456789", 4), "…6789");
        let r = with_check(&"x".repeat(20_000), "npm test", "passed", &"y".repeat(10_000));
        assert!(r.len() <= MAX_RESULT + 8 && r.contains("**Check** `npm test`: passed") && r.ends_with("y\n```"), "{}", r.len());
    }
}
