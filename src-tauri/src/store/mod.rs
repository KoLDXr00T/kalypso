pub mod data;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::Connection;
use serde::Serialize;
use ts_rs::TS;

use crate::error::{KalypsoError, Result};

tokio::task_local! {
    static ACTING: String;
}

/// Run `f` on the user's behalf as `actor`: the audit log names `actor` for everything the
/// shared services do in it. kalypso's `kx` routes run through this, so a change it makes
/// through the same functions the app uses is recorded as kalypso's.
pub async fn acting_as<F: std::future::Future>(actor: &str, f: F) -> F::Output {
    ACTING.scope(actor.to_string(), f).await
}

/// Migrations run in order; `PRAGMA user_version` records how many have been applied.
const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_init.sql"),
    include_str!("migrations/0002_gateway.sql"),
    include_str!("migrations/0003_budgets.sql"),
    include_str!("migrations/0004_policies.sql"),
    include_str!("migrations/0005_agents.sql"),
    include_str!("migrations/0006_agent_event_kinds.sql"),
    include_str!("migrations/0007_secret_grants.sql"),
    include_str!("migrations/0008_github_accounts.sql"),
    include_str!("migrations/0009_agent_repos.sql"),
    include_str!("migrations/0010_any_model_agents.sql"),
    include_str!("migrations/0011_master_agent.sql"),
    include_str!("migrations/0012_prompts_memory.sql"),
    include_str!("migrations/0013_tasks.sql"),
    include_str!("migrations/0014_agent_effort.sql"),
    include_str!("migrations/0015_agent_secrets.sql"),
    include_str!("migrations/0016_mcp_servers.sql"),
    include_str!("migrations/0017_skills.sql"),
    include_str!("migrations/0018_task_plans.sql"),
    include_str!("migrations/0019_task_steers.sql"),
    include_str!("migrations/0020_agent_crew.sql"),
    include_str!("migrations/0021_task_verify.sql"),
    include_str!("migrations/0022_chats.sql"),
    include_str!("migrations/0024_agent_sessions.sql"),
    include_str!("migrations/0025_kx_changes.sql"),
    include_str!("migrations/0026_metrics.sql"),
    include_str!("migrations/0028_cleanup_savings.sql"),
    include_str!("migrations/0029_memory_index.sql"),
    include_str!("migrations/0030_links.sql"),
    include_str!("migrations/0031_changes.sql"),
    include_str!("migrations/0032_gitlab.sql"),
    include_str!("migrations/0033_reasoning_tokens.sql"),
    include_str!("migrations/0034_block_unpriced.sql"),
    include_str!("migrations/0035_inbox.sql"),
];

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct AuditEntry {
    #[ts(type = "number")]
    pub id: i64,
    pub ns: Option<String>,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub ts: String,
}

pub struct Db {
    conn: Mutex<Connection>,
    /// The database file; `None` for the in-memory store used in tests.
    path: Option<PathBuf>,
}

impl Db {
    /// Open (and migrate) the store. A restore asked for in Settings is applied first, a
    /// database from a newer KALYPSO is refused, and a backup is taken before any migration.
    pub fn open(path: &Path) -> Result<Self> {
        data::apply_pending_restore(path)?;
        let conn = Connection::open(path)?;
        tune(&conn)?;
        let applied: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        if applied as usize > MIGRATIONS.len() {
            return Err(KalypsoError::Invalid(format!(
                "this database was written by a newer version of KALYPSO (schema {applied}, this app knows {}). Update KALYPSO to open it; nothing was changed.",
                MIGRATIONS.len()
            )));
        }
        if applied > 0 && (applied as usize) < MIGRATIONS.len() {
            data::backup_file(&conn, path, &format!("pre-v{}", MIGRATIONS.len()))?;
        }
        migrate(&conn)?;
        data::check_integrity(&conn)?;
        data::enable_incremental_vacuum(&conn)?;
        Ok(Self { conn: Mutex::new(conn), path: Some(path.to_path_buf()) })
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        tune(&conn)?;
        migrate(&conn)?;
        Ok(Self { conn: Mutex::new(conn), path: None })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Run `f` with exclusive access to the connection.
    pub fn with<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().expect("database mutex poisoned");
        f(&conn)
    }

    /// A stored setting, or `None` if it was never set.
    pub fn setting(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let raw: Option<String> = self.with(|c| {
            Ok(rusqlite::OptionalExtension::optional(c.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)))?)
        })?;
        raw.map(|s| serde_json::from_str(&s).map_err(|e| KalypsoError::Invalid(format!("setting {key} is corrupt: {e}")))).transpose()
    }

    pub fn set_setting(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        let key_ok = (1..=64).contains(&key.len()) && key.chars().all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c));
        if !key_ok {
            return Err(KalypsoError::Invalid("setting keys use letters, digits, '.', '-' and '_' (max 64)".into()));
        }
        let text = value.to_string();
        if text.len() > 64 * 1024 {
            return Err(KalypsoError::Invalid(format!("setting {key} is larger than 64 KB")));
        }
        self.with(|c| {
            c.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                (key, &text),
            )?;
            Ok(())
        })
    }

    /// Record an action. Inside [`acting_as`], actions the services record as the user's are
    /// recorded under the one acting for them (kalypso's `kx`, #146).
    pub fn audit(&self, ns: Option<&str>, actor: &str, action: &str, target: &str) -> Result<()> {
        let on_behalf = if actor == "user" { ACTING.try_with(|a| a.clone()).ok() } else { None };
        let actor = on_behalf.as_deref().unwrap_or(actor);
        self.with(|c| {
            c.execute("INSERT INTO audit_log (ns, actor, action, target) VALUES (?1, ?2, ?3, ?4)", (ns, actor, action, target))?;
            Ok(())
        })
    }

    /// Newest first. `ns` limits to one namespace (namespace deletions, which have
    /// no namespace, are always included); `action_prefix` filters like "secret.".
    pub fn audit_list(&self, ns: Option<&str>, action_prefix: Option<&str>, limit: u32) -> Result<Vec<AuditEntry>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT id, ns, actor, action, target, ts FROM audit_log
                 WHERE (?1 IS NULL OR ns = ?1 OR ns IS NULL) AND (?2 IS NULL OR action LIKE ?2 || '%')
                 ORDER BY id DESC LIMIT ?3",
            )?;
            let rows = st.query_map((ns, action_prefix, limit.min(1000)), |r| {
                Ok(AuditEntry { id: r.get(0)?, ns: r.get(1)?, actor: r.get(2)?, action: r.get(3)?, target: r.get(4)?, ts: r.get(5)? })
            })?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        })
    }
}

/// Connection settings for a local, single-writer store under WAL.
fn tune(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "busy_timeout", 5000)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

fn migrate(conn: &Connection) -> Result<()> {
    let applied: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(applied as usize) {
        // A migration that rebuilds a referenced table runs with foreign keys off (they can't be
        // turned off inside a transaction), then must leave no broken reference behind.
        let fk_off = sql.starts_with("-- kalypso: foreign_keys off");
        if fk_off {
            conn.pragma_update(None, "foreign_keys", "OFF")?;
        }
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        if fk_off {
            let broken: i64 = tx.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0))?;
            if broken > 0 {
                return Err(KalypsoError::Invalid(format!("migration {} would leave {broken} broken references", i + 1)));
            }
        }
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
        if fk_off {
            conn.pragma_update(None, "foreign_keys", "ON")?;
        }
        tracing::info!(version = i + 1, "applied migration");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_once_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        Db::open(&path).unwrap();
        let db = Db::open(&path).unwrap();
        let v: i64 = db.with(|c| Ok(c.pragma_query_value(None, "user_version", |r| r.get(0))?)).unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }

    #[test]
    fn rebuilding_agents_keeps_their_runs_and_events() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // Up to just before the rebuild, with an agent that has a run and an event.
        let before = MIGRATIONS.iter().position(|m| m.contains("agents_new")).unwrap();
        for sql in &MIGRATIONS[..before] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", before as i64).unwrap();
        conn.execute_batch(
            "INSERT INTO namespaces (id, name) VALUES ('work','work');
             INSERT INTO agents (id, ns, name, runtime) VALUES ('ag1','work','scout','claude-sdk');
             INSERT INTO agent_runs (id, agent_id, ns, attempt) VALUES ('run1','ag1','work',1);
             INSERT INTO agent_events (run_id, kind, text) VALUES ('run1','output','hello');",
        )
        .unwrap();
        migrate(&conn).unwrap();
        let count = |t: &str| conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!((count("agents"), count("agent_runs"), count("agent_events")), (1, 1, 1));
        let fk: i64 = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0)).unwrap();
        assert_eq!(fk, 1, "foreign keys are back on");
        conn.execute(
            "INSERT INTO agents (id, ns, name, runtime, model) VALUES ('ag2','work','local','openai-compat','ollama/llama3.1')",
            [],
        )
        .unwrap();
        // Deleting an agent still cascades to its runs.
        conn.execute("DELETE FROM agents WHERE id = 'ag1'", []).unwrap();
        assert_eq!(count("agent_runs"), 0);
    }

    #[test]
    fn audit_list_filters_and_orders() {
        let db = Db::open_in_memory().unwrap();
        db.audit(Some("work"), "user", "secret.set", "A").unwrap();
        db.audit(Some("lab"), "user", "secret.reveal", "B").unwrap();
        db.audit(Some("work"), "user", "sandbox.create", "box").unwrap();
        db.audit(None, "user", "namespace.delete", "old").unwrap();

        let all = db.audit_list(None, None, 50).unwrap();
        assert_eq!(all.iter().map(|e| e.target.as_str()).collect::<Vec<_>>(), ["old", "box", "B", "A"]);
        let work = db.audit_list(Some("work"), None, 50).unwrap();
        assert_eq!(work.iter().map(|e| e.target.as_str()).collect::<Vec<_>>(), ["old", "box", "A"]);
        let secrets = db.audit_list(Some("work"), Some("secret."), 50).unwrap();
        assert_eq!(secrets.len(), 1);
        assert_eq!(db.audit_list(None, None, 2).unwrap().len(), 2);
    }

    #[test]
    fn settings_roundtrip_and_validation() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.setting("appearance").unwrap(), None);
        let v = serde_json::json!({ "theme": "custom", "accent": "#5b2aaa", "size": "large" });
        db.set_setting("appearance", &v).unwrap();
        db.set_setting("appearance", &serde_json::json!({ "theme": "white" })).unwrap();
        assert_eq!(db.setting("appearance").unwrap(), Some(serde_json::json!({ "theme": "white" })));
        assert_eq!(db.set_setting("bad key!", &v).unwrap_err().code(), "invalid");
        assert_eq!(db.set_setting("big", &serde_json::json!("x".repeat(70_000))).unwrap_err().code(), "invalid");
    }

    #[test]
    fn audit_rows_are_written() {
        let db = Db::open_in_memory().unwrap();
        db.audit(Some("work"), "user", "secret.reveal", "s-1").unwrap();
        let n: i64 = db.with(|c| Ok(c.query_row("SELECT count(*) FROM audit_log", [], |r| r.get(0))?)).unwrap();
        assert_eq!(n, 1);
    }
}
