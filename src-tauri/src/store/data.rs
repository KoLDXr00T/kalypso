//! Keeping the store healthy (#130): backups, restore, retention and integrity.
//!
//! Backups are `VACUUM INTO` copies in `backups/` next to the database: consistent while the app
//! runs, compacted, and as sealed as the live file (vault values stay encrypted). A restore is
//! scheduled from Settings and applied the next time the store opens, after a safety copy of
//! what it replaces.

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde::Serialize;
use ts_rs::TS;

use super::Db;
use crate::error::{KalypsoError, Result};

/// Daily and manual backups kept, newest first.
const KEEP_REGULAR: usize = 7;
/// Copies taken before a migration or a restore.
const KEEP_SAFETY: usize = 3;
pub const DEFAULT_RETENTION_DAYS: u32 = 30;
const RETENTION_KEY: &str = "data.retention_days";
/// Spend history outlives transcripts: monthly budgets and Spend need a year of it.
const USAGE_KEEP_DAYS: u32 = 400;
const AUDIT_KEEP_DAYS: u32 = 365;

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct BackupInfo {
    pub name: String,
    /// "daily", "manual", "pre-v<N>" (before a migration) or "before-restore".
    pub kind: String,
    #[ts(type = "number")]
    pub size: u64,
    /// "YYYY-MM-DD HH:MM:SS", UTC.
    pub created: String,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct DataInfo {
    pub path: String,
    #[ts(type = "number")]
    pub size: u64,
    /// Days transcripts are kept; 0 keeps them forever.
    pub retention_days: u32,
    pub backups: Vec<BackupInfo>,
    /// The backup that will be restored at the next start, if one was chosen.
    pub restore_pending: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct PruneReport {
    #[ts(type = "number")]
    pub runs: u64,
    #[ts(type = "number")]
    pub events: u64,
    #[ts(type = "number")]
    pub freed: u64,
}

pub fn backups_dir(db_path: &Path) -> PathBuf {
    db_path.parent().unwrap_or_else(|| Path::new(".")).join("backups")
}

fn marker(db_path: &Path) -> PathBuf {
    db_path.with_extension("restore")
}

fn sidecar(db_path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", db_path.display()))
}

fn stamp(conn: &Connection, modifier: &str) -> Result<String> {
    Ok(conn.query_row("SELECT strftime('%Y%m%d-%H%M%S', 'now', ?1)", [modifier], |r| r.get(0))?)
}

/// `kalypso-<kind>-<YYYYMMDD>-<HHMMSS>.db` → (kind, stamp).
fn parse_name(name: &str) -> Option<(String, String)> {
    let core = name.strip_prefix("kalypso-")?.strip_suffix(".db")?;
    let mut parts = core.rsplitn(3, '-');
    let time = parts.next()?;
    let date = parts.next()?;
    let kind = parts.next()?;
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    (digits(date, 8) && digits(time, 6) && !kind.is_empty()).then(|| (kind.to_string(), format!("{date}-{time}")))
}

fn info_for(path: &Path) -> Option<BackupInfo> {
    let name = path.file_name()?.to_str()?.to_string();
    let (kind, st) = parse_name(&name)?;
    let size = fs::metadata(path).ok()?.len();
    let created = format!("{}-{}-{} {}:{}:{}", &st[0..4], &st[4..6], &st[6..8], &st[9..11], &st[11..13], &st[13..15]);
    Some(BackupInfo { name, kind, size, created })
}

/// Newest first.
fn list_backups(dir: &Path) -> Vec<BackupInfo> {
    let mut out: Vec<BackupInfo> = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| info_for(&e.path())).collect();
    out.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.name.cmp(&a.name)));
    out
}

fn is_regular(kind: &str) -> bool {
    kind == "daily" || kind == "manual"
}

fn prune_backups(dir: &Path) -> Result<()> {
    let all = list_backups(dir);
    let regular = all.iter().filter(|b| is_regular(&b.kind)).skip(KEEP_REGULAR);
    let safety = all.iter().filter(|b| !is_regular(&b.kind)).skip(KEEP_SAFETY);
    for b in regular.chain(safety) {
        fs::remove_file(dir.join(&b.name))?;
    }
    Ok(())
}

/// Copy the live database into `backups/`, then keep only the most recent copies.
pub(super) fn backup_file(conn: &Connection, db_path: &Path, kind: &str) -> Result<BackupInfo> {
    let dir = backups_dir(db_path);
    fs::create_dir_all(&dir)?;
    let dest = dir.join(format!("kalypso-{kind}-{}.db", stamp(conn, "+0 seconds")?));
    if dest.exists() {
        fs::remove_file(&dest)?;
    }
    conn.execute("VACUUM INTO ?1", [dest.to_string_lossy()])?;
    let info = info_for(&dest).ok_or_else(|| KalypsoError::Invalid("the backup was written but can't be read back".into()))?;
    prune_backups(&dir)?;
    tracing::info!(backup = %info.name, "database backed up");
    Ok(info)
}

/// A restore chosen in Settings: take a safety copy of the current database, then put the
/// backup in its place. Runs before the store opens, so nothing holds the file.
pub(super) fn apply_pending_restore(db_path: &Path) -> Result<()> {
    let m = marker(db_path);
    let Ok(name) = fs::read_to_string(&m) else { return Ok(()) };
    let name = name.trim().to_string();
    let src = backups_dir(db_path).join(&name);
    if parse_name(&name).is_none() || !src.is_file() {
        tracing::warn!(backup = %name, "restore skipped: the backup is gone");
        fs::remove_file(&m)?;
        return Ok(());
    }
    if db_path.exists() {
        let conn = Connection::open(db_path)?;
        backup_file(&conn, db_path, "before-restore")?;
    }
    fs::copy(&src, db_path)?;
    for suffix in ["-wal", "-shm"] {
        let p = sidecar(db_path, suffix);
        if p.exists() {
            fs::remove_file(p)?;
        }
    }
    fs::remove_file(&m)?;
    tracing::info!(backup = %name, "database restored");
    Ok(())
}

pub(super) fn check_integrity(conn: &Connection) -> Result<()> {
    let result: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if result != "ok" {
        return Err(KalypsoError::Invalid(format!(
            "the database failed its integrity check ({result}). Restore a backup from the backups folder next to it."
        )));
    }
    Ok(())
}

/// Let deletions shrink the file. Turning this on for an existing database needs one VACUUM.
pub(super) fn enable_incremental_vacuum(conn: &Connection) -> Result<()> {
    let mode: i64 = conn.pragma_query_value(None, "auto_vacuum", |r| r.get(0))?;
    if mode != 2 {
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        conn.execute_batch("VACUUM")?;
    }
    Ok(())
}

fn file_size(conn: &Connection) -> Result<u64> {
    let pages: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
    Ok((pages * size).max(0) as u64)
}

impl Db {
    fn require_path(&self) -> Result<&Path> {
        self.path().ok_or_else(|| KalypsoError::Invalid("this store has no file to back up".into()))
    }

    pub fn retention_days(&self) -> Result<u32> {
        Ok(self.setting(RETENTION_KEY)?.and_then(|v| v.as_u64()).map(|d| d as u32).unwrap_or(DEFAULT_RETENTION_DAYS))
    }

    /// 0 keeps transcripts forever; otherwise between 7 days and 10 years.
    pub fn set_retention_days(&self, days: u32) -> Result<()> {
        if days != 0 && !(7..=3650).contains(&days) {
            return Err(KalypsoError::Invalid("keep transcripts for 7 to 3650 days, or 0 to keep them forever".into()));
        }
        self.set_setting(RETENTION_KEY, &serde_json::json!(days))
    }

    pub fn data_info(&self) -> Result<DataInfo> {
        let path = self.require_path()?;
        let size = self.with(file_size)?;
        let pending = fs::read_to_string(marker(path)).ok().map(|s| s.trim().to_string());
        Ok(DataInfo {
            path: path.display().to_string(),
            size,
            retention_days: self.retention_days()?,
            backups: list_backups(&backups_dir(path)),
            restore_pending: pending,
        })
    }

    pub fn backup_now(&self) -> Result<BackupInfo> {
        let path = self.require_path()?.to_path_buf();
        self.with(|c| backup_file(c, &path, "manual"))
    }

    /// A daily copy, unless a daily or manual one was made in the last 24 hours.
    pub fn daily_backup_if_due(&self) -> Result<Option<BackupInfo>> {
        let Some(path) = self.path().map(Path::to_path_buf) else { return Ok(None) };
        self.with(|c| {
            let cutoff = stamp(c, "-1 day")?;
            let recent = list_backups(&backups_dir(&path))
                .into_iter()
                .any(|b| is_regular(&b.kind) && parse_name(&b.name).is_some_and(|(_, st)| st > cutoff));
            if recent {
                Ok(None)
            } else {
                backup_file(c, &path, "daily").map(Some)
            }
        })
    }

    /// Restore `name` the next time KALYPSO starts. The current data is copied aside first.
    pub fn schedule_restore(&self, name: &str) -> Result<()> {
        let path = self.require_path()?;
        if parse_name(name).is_none() || name.contains(['/', '\\']) || !backups_dir(path).join(name).is_file() {
            return Err(KalypsoError::NotFound(format!("backup {name}")));
        }
        fs::write(marker(path), name)?;
        Ok(())
    }

    pub fn cancel_restore(&self) -> Result<()> {
        let m = marker(self.require_path()?);
        if m.exists() {
            fs::remove_file(m)?;
        }
        Ok(())
    }

    /// Remove finished runs (with their transcripts) and rule logs older than the retention
    /// period, spend history older than about 13 months, the audit log after a year and monitoring
    /// buckets after 30 days; then
    /// give the freed pages back to the file system.
    pub fn prune(&self) -> Result<PruneReport> {
        let days = self.retention_days()?;
        self.with(|c| {
            let before = file_size(c)?;
            let (mut runs, mut events) = (0u64, 0u64);
            if days > 0 {
                let cutoff = format!("-{days} days");
                events = c.query_row(
                    "SELECT count(*) FROM agent_events WHERE run_id IN
                       (SELECT id FROM agent_runs WHERE ended_at IS NOT NULL AND ended_at < datetime('now', ?1))",
                    [&cutoff],
                    |r| r.get::<_, i64>(0),
                )? as u64;
                runs = c.execute("DELETE FROM agent_runs WHERE ended_at IS NOT NULL AND ended_at < datetime('now', ?1)", [&cutoff])? as u64;
                c.execute("DELETE FROM policy_events WHERE ts < datetime('now', ?1)", [&cutoff])?;
            }
            c.execute("DELETE FROM usage_events WHERE ts < datetime('now', ?1)", [format!("-{USAGE_KEEP_DAYS} days")])?;
            c.execute("DELETE FROM audit_log WHERE ts < datetime('now', ?1)", [format!("-{AUDIT_KEEP_DAYS} days")])?;
            // Monitoring buckets (#21) are kept 30 days whatever the transcript setting.
            let oldest = crate::metrics::now_minute() - crate::metrics::RETENTION_DAYS * 1440;
            c.execute("DELETE FROM metrics WHERE minute < ?1", [oldest])?;
            // Changes (#29) shows a year of commits; a little more keeps the graph's first week whole.
            c.execute("DELETE FROM git_commits WHERE ts < strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-380 days')", [])?;
            // incremental_vacuum frees one page per step: step it to the end.
            {
                let mut st = c.prepare("PRAGMA incremental_vacuum")?;
                let mut rows = st.query([])?;
                while rows.next()?.is_some() {}
            }
            let after = file_size(c)?;
            Ok(PruneReport { runs, events, freed: before.saturating_sub(after) })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db() -> (tempfile::TempDir, PathBuf, Db) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kalypso.db");
        let db = Db::open(&path).unwrap();
        (dir, path, db)
    }

    #[test]
    fn names_round_trip() {
        assert_eq!(parse_name("kalypso-daily-20261123-101500.db"), Some(("daily".into(), "20261123-101500".into())));
        assert_eq!(parse_name("kalypso-pre-v18-20261123-101500.db"), Some(("pre-v18".into(), "20261123-101500".into())));
        assert_eq!(parse_name("kalypso-before-restore-20261123-101500.db").unwrap().0, "before-restore");
        assert_eq!(parse_name("kalypso-daily-2026-101500.db"), None);
        assert_eq!(parse_name("../kalypso-daily-20261123-101500.db.db"), None);
    }

    #[test]
    fn refuses_a_database_from_a_newer_version() {
        let (_dir, path, db) = temp_db();
        db.with(|c| Ok(c.pragma_update(None, "user_version", 999)?)).unwrap();
        drop(db);
        let err = Db::open(&path).err().expect("must refuse");
        assert!(err.to_string().contains("newer version"), "{err}");
    }

    #[test]
    fn backs_up_before_a_migration() {
        // A database one migration behind, whatever the last migration is.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kalypso.db");
        {
            let conn = Connection::open(&path).unwrap();
            let all = super::super::MIGRATIONS;
            for sql in &all[..all.len() - 1] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", (all.len() - 1) as i64).unwrap();
        }
        let db = Db::open(&path).unwrap();
        let want = format!("pre-v{}", super::super::MIGRATIONS.len());
        assert!(db.data_info().unwrap().backups.iter().any(|b| b.kind == want), "a copy was taken before migrating");
        // A fresh open with nothing to migrate takes no copy.
        let before = db.data_info().unwrap().backups.len();
        drop(db);
        assert_eq!(Db::open(&path).unwrap().data_info().unwrap().backups.len(), before);
    }

    #[test]
    fn restore_brings_back_the_earlier_state() {
        let (_dir, path, db) = temp_db();
        db.set_setting("marker", &serde_json::json!("before")).unwrap();
        let b = db.backup_now().unwrap();
        db.set_setting("marker", &serde_json::json!("after")).unwrap();
        db.schedule_restore(&b.name).unwrap();
        assert_eq!(db.data_info().unwrap().restore_pending.as_deref(), Some(b.name.as_str()));
        drop(db);
        let db = Db::open(&path).unwrap();
        assert_eq!(db.setting("marker").unwrap(), Some(serde_json::json!("before")));
        let info = db.data_info().unwrap();
        assert_eq!(info.restore_pending, None);
        assert!(info.backups.iter().any(|b| b.kind == "before-restore"), "a safety copy was taken");
    }

    #[test]
    fn restore_refuses_unknown_or_escaping_names() {
        let (_dir, _path, db) = temp_db();
        assert!(db.schedule_restore("kalypso-manual-20260101-000000.db").is_err());
        assert!(db.schedule_restore("../kalypso.db").is_err());
    }

    #[test]
    fn keeps_a_bounded_number_of_backups() {
        let (_dir, path, db) = temp_db();
        let dir = backups_dir(&path);
        fs::create_dir_all(&dir).unwrap();
        for i in 0..10 {
            fs::write(dir.join(format!("kalypso-daily-202601{:02}-000000.db", i + 1)), b"x").unwrap();
        }
        db.backup_now().unwrap();
        let regular = list_backups(&dir).into_iter().filter(|b| is_regular(&b.kind)).count();
        assert_eq!(regular, KEEP_REGULAR);
        assert!(list_backups(&dir)[0].kind == "manual", "the newest is kept");
    }

    #[test]
    fn daily_backup_runs_once_a_day() {
        let (_dir, _path, db) = temp_db();
        assert!(db.daily_backup_if_due().unwrap().is_some());
        assert!(db.daily_backup_if_due().unwrap().is_none());
    }

    #[test]
    fn retention_removes_old_runs_and_shrinks_the_file() {
        let (_dir, _path, db) = temp_db();
        let big = "x".repeat(4000);
        db.with(|c| {
            c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work');
                 INSERT INTO agents (id, ns, name, runtime) VALUES ('ag1','work','scout','claude-sdk');
                 INSERT INTO agent_runs (id, agent_id, ns, attempt, ended_at) VALUES ('old','ag1','work',1, datetime('now','-90 days'));
                 INSERT INTO agent_runs (id, agent_id, ns, attempt, ended_at) VALUES ('new','ag1','work',2, datetime('now','-1 day'));
                 INSERT INTO agent_runs (id, agent_id, ns, attempt) VALUES ('live','ag1','work',3);",
            )?;
            for _ in 0..400 {
                c.execute("INSERT INTO agent_events (run_id, kind, text) VALUES ('old','text',?1)", [&big])?;
            }
            c.execute("INSERT INTO agent_events (run_id, kind, text) VALUES ('new','text','keep')", [])?;
            Ok(())
        })
        .unwrap();
        let report = db.prune().unwrap();
        assert_eq!((report.runs, report.events), (1, 400));
        assert!(report.freed > 1_000_000, "freed {}", report.freed);
        let left: Vec<String> = db
            .with(|c| {
                let mut st = c.prepare("SELECT id FROM agent_runs ORDER BY id")?;
                let rows = st.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
            })
            .unwrap();
        assert_eq!(left, ["live", "new"]);
    }

    #[test]
    fn retention_zero_keeps_everything_and_bounds_are_checked() {
        let (_dir, _path, db) = temp_db();
        assert_eq!(db.retention_days().unwrap(), DEFAULT_RETENTION_DAYS);
        db.set_retention_days(0).unwrap();
        assert_eq!(db.prune().unwrap().runs, 0);
        assert!(db.set_retention_days(3).is_err());
        assert!(db.set_retention_days(90).is_ok());
    }
}
