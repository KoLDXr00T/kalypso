//! Changes (#29): real commits, pull requests and CI from GitHub, for the Changes page and the
//! contribution graph on Today.
//!
//! - **What is followed:** every repository linked to an agent in the namespace, plus any the user
//!   adds, each read with its GitHub account's token. Rows belong to the namespace.
//! - **Sync, every 60 s:** the default branch's commits (a year on the first sync, then only what
//!   is new), commits on `agent/*` branches that aren't on the default branch yet, and the latest
//!   pull requests with their CI and review state (checked for open ones).
//! - **Who wrote it, without guessing:** a commit is an agent's only when it carries a
//!   `KALYPSO-Agent:` trailer (agents' repositories add it on every commit, `repo.rs`), or when it
//!   is only on an `agent/<name>/` branch. A pull request is an agent's when its head is such a
//!   branch. Everything else is a person's.
//! - **Diffs on demand:** a commit's files and line counts are fetched when it is opened.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::github::{GhError, GitHub};
use crate::store::Db;
use crate::vault::Vault;

pub const POLL: std::time::Duration = std::time::Duration::from_secs(60);
/// How far back the first sync reads, and how long commits are kept.
pub const HISTORY_DAYS: i64 = 365;
const PAGES: usize = 10;
const AGENT_BRANCHES: usize = 30;
const PULLS: usize = 30;

// ---------- Who wrote it ----------

/// The agent named in a `KALYPSO-Agent:` trailer, if the message has one.
pub fn trailer_agent(message: &str) -> Option<String> {
    message.lines().rev().map(str::trim).find_map(|l| {
        let (k, v) = l.split_once(':')?;
        (k.trim().eq_ignore_ascii_case("KALYPSO-Agent") && !v.trim().is_empty()).then(|| v.trim().to_string())
    })
}

/// The agent whose branch this is: `agent/<name>/…`.
pub fn branch_agent(branch: &str) -> Option<String> {
    let rest = branch.strip_prefix("agent/")?;
    let name = rest.split('/').next().unwrap_or_default();
    (!name.is_empty()).then(|| name.to_string())
}

// ---------- What is followed ----------

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct FollowedRepo {
    pub repo: String,
    pub account_id: String,
    /// "agent" (linked to an agent here) or "you" (added on the Changes page).
    pub source: String,
    pub default_branch: Option<String>,
    pub synced_at: Option<String>,
    pub error: Option<String>,
}

pub fn followed(db: &Db, ns: &str) -> Result<Vec<FollowedRepo>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT r.repo, r.account_id, r.source, s.default_branch, s.synced_at, s.error FROM (
               SELECT repo, MIN(repo_account) AS account_id, 'agent' AS source FROM agents
                WHERE ns = ?1 AND repo IS NOT NULL AND repo_account IS NOT NULL GROUP BY repo
               UNION ALL
               SELECT repo, account_id, 'you' FROM ns_repos WHERE ns = ?1
                 AND repo NOT IN (SELECT repo FROM agents WHERE ns = ?1 AND repo IS NOT NULL AND repo_account IS NOT NULL)
             ) r LEFT JOIN git_sync s ON s.ns = ?1 AND s.repo = r.repo ORDER BY r.repo",
        )?;
        let rows = st
            .query_map([ns], |r| {
                Ok(FollowedRepo {
                    repo: r.get(0)?,
                    account_id: r.get(1)?,
                    source: r.get(2)?,
                    default_branch: r.get(3)?,
                    synced_at: r.get(4)?,
                    error: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn valid_repo(repo: &str) -> bool {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    matches!(repo.split_once('/'), Some((o, n)) if ok(o) && ok(n))
}

/// Follow a repository with one of the namespace's GitHub accounts.
pub fn follow(db: &Db, ns: &str, repo: &str, account_id: &str) -> Result<()> {
    let repo = repo.trim();
    if !valid_repo(repo) {
        return Err(KalypsoError::Invalid("give the repository as owner/name".into()));
    }
    if !crate::github::for_ns(db, ns)?.iter().any(|a| a.id == account_id) {
        return Err(KalypsoError::Invalid("that GitHub account isn't available in this namespace".into()));
    }
    db.with(|c| {
        c.execute("INSERT OR REPLACE INTO ns_repos (ns, repo, account_id) VALUES (?1, ?2, ?3)", (ns, repo, account_id))?;
        Ok(())
    })?;
    db.audit(Some(ns), "user", "changes.follow", repo)
}

/// Stop following a repository you added, and forget what was read from it.
pub fn unfollow(db: &Db, ns: &str, repo: &str) -> Result<()> {
    db.with(|c| {
        let tx = c.unchecked_transaction()?;
        let n = tx.execute("DELETE FROM ns_repos WHERE ns = ?1 AND repo = ?2", (ns, repo))?;
        if n == 0 {
            return Err(KalypsoError::NotFound(format!("{repo} isn't followed here, or it's linked to an agent")));
        }
        for t in ["git_commits", "git_pulls", "git_sync"] {
            tx.execute(&format!("DELETE FROM {t} WHERE ns = ?1 AND repo = ?2"), (ns, repo))?;
        }
        tx.commit()?;
        Ok(())
    })?;
    db.audit(Some(ns), "user", "changes.unfollow", repo)
}

// ---------- Sync ----------

fn gh(e: GhError) -> KalypsoError {
    e.into()
}

fn s<'a>(v: &'a Value, path: &str) -> &'a str {
    v.pointer(path).and_then(Value::as_str).unwrap_or_default()
}

/// One commit as stored: who and how it was attributed.
struct Row {
    sha: String,
    message: String,
    author: String,
    agent: Option<String>,
    via: Option<&'static str>,
    branch: String,
    ts: String,
    html_url: String,
}

fn row_of(c: &Value, branch: &str, on_agent_branch: bool) -> Row {
    let message = s(c, "/commit/message").to_string();
    let author = Some(s(c, "/author/login")).filter(|a| !a.is_empty()).unwrap_or(s(c, "/commit/author/name")).to_string();
    let (agent, via) = match trailer_agent(&message) {
        Some(a) => (Some(a), Some("trailer")),
        None if on_agent_branch => (branch_agent(branch), Some("branch")),
        None => (None, None),
    };
    Row {
        sha: s(c, "/sha").to_string(),
        message,
        author,
        agent,
        via,
        branch: branch.to_string(),
        ts: s(c, "/commit/author/date").to_string(),
        html_url: s(c, "/html_url").to_string(),
    }
}

fn store(db: &Db, ns: &str, repo: &str, rows: &[Row], replace_branch: bool) -> Result<usize> {
    db.with(|c| {
        let tx = c.unchecked_transaction()?;
        let mut n = 0;
        for r in rows {
            if r.sha.is_empty() || r.ts.is_empty() {
                continue;
            }
            // A commit first seen on an agent branch moves to the default branch once merged; it
            // keeps its agent. One seen on the default branch first is never re-labelled.
            let sql = if replace_branch {
                "INSERT INTO git_commits (ns, repo, sha, message, author, agent, via, branch, ts, html_url) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
                 ON CONFLICT (ns, repo, sha) DO UPDATE SET branch = excluded.branch,
                   agent = COALESCE(excluded.agent, git_commits.agent), via = COALESCE(excluded.via, git_commits.via)"
            } else {
                "INSERT OR IGNORE INTO git_commits (ns, repo, sha, message, author, agent, via, branch, ts, html_url) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)"
            };
            n += tx.execute(sql, rusqlite::params![ns, repo, r.sha, r.message, r.author, r.agent, r.via, r.branch, r.ts, r.html_url])?;
        }
        tx.commit()?;
        Ok(n)
    })
}

/// CI from a commit's check runs: failing beats pending beats passing; none is "none".
fn ci_of(runs: &Value) -> &'static str {
    let runs = runs.get("check_runs").and_then(Value::as_array).cloned().unwrap_or_default();
    if runs.is_empty() {
        return "none";
    }
    if runs.iter().any(|r| matches!(s(r, "/conclusion"), "failure" | "cancelled" | "timed_out" | "action_required")) {
        "failing"
    } else if runs.iter().any(|r| s(r, "/status") != "completed") {
        "pending"
    } else {
        "passing"
    }
}

/// Review state from a pull request's reviews: each reviewer's latest counts.
fn review_of(reviews: &Value) -> &'static str {
    let mut latest: BTreeMap<String, String> = BTreeMap::new();
    for r in reviews.as_array().into_iter().flatten() {
        let state = s(r, "/state");
        if matches!(state, "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED") {
            latest.insert(s(r, "/user/login").to_string(), state.to_string());
        }
    }
    if latest.values().any(|v| v == "CHANGES_REQUESTED") {
        "changes"
    } else if latest.values().any(|v| v == "APPROVED") {
        "approved"
    } else {
        "waiting"
    }
}

/// What one sync read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Synced {
    pub commits: usize,
    pub pulls: usize,
}

/// Read one repository from GitHub into the namespace's tables.
pub async fn sync_repo(db: &Db, hub: &GitHub, token: &str, ns: &str, repo: &str) -> Result<Synced> {
    let info: Value = hub.get_json(token, &format!("/repos/{repo}")).await.map_err(gh)?;
    let default = s(&info, "/default_branch").to_string();
    if default.is_empty() {
        return Err(KalypsoError::Invalid(format!("GitHub didn't say {repo}'s default branch")));
    }
    let newest: Option<String> = db.with(|c| {
        Ok(c.query_row("SELECT MAX(ts) FROM git_commits WHERE ns = ?1 AND repo = ?2 AND branch = ?3", (ns, repo, &default), |r| r.get(0))?)
    })?;
    let since =
        newest.unwrap_or_else(|| (chrono::Utc::now() - chrono::Duration::days(HISTORY_DAYS)).format("%Y-%m-%dT%H:%M:%SZ").to_string());
    let mut out = Synced::default();

    // The default branch, newest first, a page at a time.
    for page in 1..=PAGES {
        let list: Vec<Value> = hub
            .get_json(token, &format!("/repos/{repo}/commits?sha={default}&since={since}&per_page=100&page={page}"))
            .await
            .map_err(gh)?;
        let rows: Vec<Row> = list.iter().map(|c| row_of(c, &default, false)).collect();
        out.commits += store(db, ns, repo, &rows, true)?;
        if list.len() < 100 {
            break;
        }
    }

    // Agent branches: what they have that the default branch doesn't yet.
    let branches: Vec<Value> = hub.get_json(token, &format!("/repos/{repo}/branches?per_page=100")).await.map_err(gh)?;
    for b in branches.iter().map(|b| s(b, "/name")).filter(|n| n.starts_with("agent/")).take(AGENT_BRANCHES) {
        let cmp: Value = match hub.get_json(token, &format!("/repos/{repo}/compare/{default}...{b}")).await {
            Ok(v) => v,
            Err(GhError::Unauthorized) => return Err(gh(GhError::Unauthorized)),
            Err(_) => continue,
        };
        let rows: Vec<Row> = cmp.get("commits").and_then(Value::as_array).into_iter().flatten().map(|c| row_of(c, b, true)).collect();
        out.commits += store(db, ns, repo, &rows, false)?;
    }

    // The latest pull requests; CI and reviews for the open ones.
    let pulls: Vec<Value> =
        hub.get_json(token, &format!("/repos/{repo}/pulls?state=all&sort=updated&direction=desc&per_page={PULLS}")).await.map_err(gh)?;
    for p in &pulls {
        let number = p.get("number").and_then(Value::as_u64).unwrap_or(0);
        let head = s(p, "/head/ref").to_string();
        let sha = s(p, "/head/sha").to_string();
        let state = if !s(p, "/merged_at").is_empty() {
            "merged"
        } else if s(p, "/state") == "closed" {
            "closed"
        } else {
            "open"
        };
        let (ci, review) = if state == "open" {
            let runs: Value =
                hub.get_json(token, &format!("/repos/{repo}/commits/{sha}/check-runs?per_page=50")).await.unwrap_or(Value::Null);
            let reviews: Value =
                hub.get_json(token, &format!("/repos/{repo}/pulls/{number}/reviews?per_page=100")).await.unwrap_or(Value::Null);
            (ci_of(&runs), review_of(&reviews))
        } else {
            ("none", "waiting")
        };
        db.with(|c| {
            c.execute(
                "INSERT INTO git_pulls (ns, repo, number, title, author, agent, branch, head_sha, state, draft, ci, review, html_url, updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
                 ON CONFLICT (ns, repo, number) DO UPDATE SET title = excluded.title, agent = excluded.agent, branch = excluded.branch,
                   head_sha = excluded.head_sha, state = excluded.state, draft = excluded.draft, ci = excluded.ci, review = excluded.review,
                   html_url = excluded.html_url, updated_at = excluded.updated_at",
                rusqlite::params![
                    ns,
                    repo,
                    number as i64,
                    s(p, "/title"),
                    s(p, "/user/login"),
                    branch_agent(&head),
                    head,
                    sha,
                    state,
                    p.get("draft").and_then(Value::as_bool).unwrap_or(false),
                    ci,
                    review,
                    s(p, "/html_url"),
                    s(p, "/updated_at")
                ],
            )?;
            Ok(())
        })?;
        out.pulls += 1;
    }

    db.with(|c| {
        c.execute(
            "INSERT INTO git_sync (ns, repo, default_branch, synced_at, error) VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP, NULL)
             ON CONFLICT (ns, repo) DO UPDATE SET default_branch = excluded.default_branch, synced_at = excluded.synced_at, error = NULL",
            (ns, repo, &default),
        )?;
        Ok(())
    })?;
    Ok(out)
}

fn failed(db: &Db, ns: &str, repo: &str, e: &str) {
    let _ = db.with(|c| {
        c.execute(
            "INSERT INTO git_sync (ns, repo, error) VALUES (?1, ?2, ?3) ON CONFLICT (ns, repo) DO UPDATE SET error = excluded.error",
            (ns, repo, e),
        )?;
        Ok(())
    });
}

/// Sync every repository the namespace follows. Errors are kept per repository, for the page.
pub async fn sync_ns(db: &Db, vault: &Vault, hub: &GitHub, ns: &str) {
    for f in followed(db, ns).unwrap_or_default() {
        let token = match crate::github::token(db, vault, hub, &f.account_id).await {
            Ok(t) => t,
            Err(e) => {
                failed(db, ns, &f.repo, &e.to_string());
                continue;
            }
        };
        if let Err(e) = sync_repo(db, hub, &token, ns, &f.repo).await {
            failed(db, ns, &f.repo, &e.to_string());
        }
    }
}

// ---------- Reading ----------

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct GitCommit {
    pub repo: String,
    pub sha: String,
    /// The first line.
    pub title: String,
    pub author: String,
    /// The agent that made it, when its trailer or its agent branch says so.
    pub agent: Option<String>,
    /// "trailer" or "branch".
    pub via: Option<String>,
    pub branch: String,
    pub ts: String,
    pub additions: Option<u32>,
    pub deletions: Option<u32>,
    pub html_url: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct GitPull {
    pub repo: String,
    #[ts(type = "number")]
    pub number: i64,
    pub title: String,
    pub author: String,
    pub agent: Option<String>,
    pub branch: String,
    /// "open", "closed" or "merged".
    pub state: String,
    pub draft: bool,
    /// "passing", "failing", "pending" or "none".
    pub ci: String,
    /// "approved", "changes" or "waiting".
    pub review: String,
    pub html_url: String,
    pub updated_at: String,
}

/// Commits per day for the contribution graph, split by who made them.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ContributionDay {
    /// "YYYY-MM-DD"
    pub day: String,
    pub people: u32,
    pub agents: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Changes {
    pub repos: Vec<FollowedRepo>,
    /// The last `days` days, newest first.
    pub commits: Vec<GitCommit>,
    pub pulls: Vec<GitPull>,
    /// The last year, days with commits only.
    pub contributions: Vec<ContributionDay>,
}

pub fn overview(db: &Db, ns: &str, days: u32) -> Result<Changes> {
    let repos = followed(db, ns)?;
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT repo, sha, message, author, agent, via, branch, ts, additions, deletions, html_url FROM git_commits
              WHERE ns = ?1 AND ts >= strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?2) ORDER BY ts DESC LIMIT 500",
        )?;
        let commits = st
            .query_map(rusqlite::params![ns, format!("-{days} days")], |r| {
                let message: String = r.get(2)?;
                Ok(GitCommit {
                    repo: r.get(0)?,
                    sha: r.get(1)?,
                    title: message.lines().next().unwrap_or_default().to_string(),
                    author: r.get(3)?,
                    agent: r.get(4)?,
                    via: r.get(5)?,
                    branch: r.get(6)?,
                    ts: r.get(7)?,
                    additions: r.get::<_, Option<i64>>(8)?.map(|n| n.max(0) as u32),
                    deletions: r.get::<_, Option<i64>>(9)?.map(|n| n.max(0) as u32),
                    html_url: r.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut st = c.prepare(
            "SELECT repo, number, title, author, agent, branch, state, draft, ci, review, html_url, updated_at FROM git_pulls
              WHERE ns = ?1 ORDER BY (state = 'open') DESC, updated_at DESC LIMIT 60",
        )?;
        let pulls = st
            .query_map([ns], |r| {
                Ok(GitPull {
                    repo: r.get(0)?,
                    number: r.get(1)?,
                    title: r.get(2)?,
                    author: r.get(3)?,
                    agent: r.get(4)?,
                    branch: r.get(5)?,
                    state: r.get(6)?,
                    draft: r.get(7)?,
                    ci: r.get(8)?,
                    review: r.get(9)?,
                    html_url: r.get(10)?,
                    updated_at: r.get(11)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut st = c.prepare(
            "SELECT substr(ts, 1, 10) AS day, SUM(agent IS NULL), SUM(agent IS NOT NULL) FROM git_commits
              WHERE ns = ?1 AND ts >= strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-365 days') GROUP BY day ORDER BY day",
        )?;
        let contributions = st
            .query_map([ns], |r| {
                Ok(ContributionDay { day: r.get(0)?, people: r.get::<_, i64>(1)? as u32, agents: r.get::<_, i64>(2)? as u32 })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Changes { repos, commits, pulls, contributions })
    })
}

/// One file a commit changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ChangedFile {
    pub filename: String,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
    /// The diff, when GitHub sends one (not for binary or very large files).
    pub patch: Option<String>,
}

/// A commit's files and line counts, fetched when it is opened; the counts are kept.
pub async fn commit_files(db: &Db, vault: &Vault, hub: &GitHub, ns: &str, repo: &str, sha: &str) -> Result<Vec<ChangedFile>> {
    let f = followed(db, ns)?
        .into_iter()
        .find(|f| f.repo == repo)
        .ok_or_else(|| KalypsoError::NotFound(format!("{repo} isn't followed here")))?;
    let token = crate::github::token(db, vault, hub, &f.account_id).await?;
    let c: Value = hub.get_json(&token, &format!("/repos/{repo}/commits/{sha}")).await.map_err(gh)?;
    let files: Vec<ChangedFile> = c
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|f| ChangedFile {
            filename: s(f, "/filename").to_string(),
            status: s(f, "/status").to_string(),
            additions: f.get("additions").and_then(Value::as_u64).unwrap_or(0) as u32,
            deletions: f.get("deletions").and_then(Value::as_u64).unwrap_or(0) as u32,
            patch: f.get("patch").and_then(Value::as_str).map(str::to_string),
        })
        .collect();
    let (add, del) = (c.pointer("/stats/additions").and_then(Value::as_i64), c.pointer("/stats/deletions").and_then(Value::as_i64));
    db.with(|conn| {
        conn.execute(
            "UPDATE git_commits SET additions = ?4, deletions = ?5 WHERE ns = ?1 AND repo = ?2 AND sha = ?3",
            rusqlite::params![ns, repo, sha, add, del],
        )?;
        Ok(())
    })?;
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::Json;
    use serde_json::json;

    #[test]
    fn attribution_comes_from_the_trailer_or_the_branch_only() {
        assert_eq!(trailer_agent("Fix the flaky test\n\nKALYPSO-Agent: scout"), Some("scout".into()));
        assert_eq!(trailer_agent("fix\n\nkalypso-agent:  coder \nSigned-off-by: x"), Some("coder".into()));
        assert_eq!(trailer_agent("Mention KALYPSO-Agent in prose: no"), None);
        assert_eq!(trailer_agent("plain"), None);
        assert_eq!(branch_agent("agent/scout/fix-tests"), Some("scout".into()));
        assert_eq!(branch_agent("feature/agent/scout"), None);
        assert_eq!(branch_agent("agent/"), None);
    }

    #[test]
    fn ci_and_reviews_add_up() {
        assert_eq!(ci_of(&json!({"check_runs": []})), "none");
        assert_eq!(ci_of(&json!({"check_runs": [{"status":"completed","conclusion":"success"},{"status":"in_progress"}]})), "pending");
        assert_eq!(ci_of(&json!({"check_runs": [{"status":"completed","conclusion":"failure"},{"status":"in_progress"}]})), "failing");
        assert_eq!(
            ci_of(&json!({"check_runs": [{"status":"completed","conclusion":"success"},{"status":"completed","conclusion":"skipped"}]})),
            "passing"
        );
        let r = json!([
            {"user":{"login":"ana"},"state":"CHANGES_REQUESTED"},
            {"user":{"login":"ana"},"state":"APPROVED"},
            {"user":{"login":"bo"},"state":"COMMENTED"}
        ]);
        assert_eq!(review_of(&r), "approved", "ana's latest review counts");
        assert_eq!(review_of(&json!([{"user":{"login":"bo"},"state":"CHANGES_REQUESTED"}])), "changes");
        assert_eq!(review_of(&Value::Null), "waiting");
    }

    /// A small GitHub: one repository with a person's commit and an agent's merged commit on main,
    /// an agent branch with one commit not merged yet, and an open pull request from it.
    async fn fake_github() -> String {
        let now = chrono::Utc::now();
        let at = |d: i64| (now - chrono::Duration::days(d)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let commit = |sha: &str, msg: &str, login: &str, d: i64| {
            json!({"sha": sha, "html_url": format!("https://github.com/acme/web/commit/{sha}"), "author": {"login": login},
                   "commit": {"message": msg, "author": {"name": login, "date": at(d)}}})
        };
        let main = vec![commit("c1", "Fix the README", "ana", 3), commit("c2", "Retry webhooks\n\nKALYPSO-Agent: scout", "kalypso-bot", 2)];
        let ahead = json!({"commits": [commit("c3", "Add rate limiting", "kalypso-bot", 1)]});
        let app = axum::Router::new()
            .route("/repos/acme/web", get(|| async { Json(json!({"default_branch": "main"})) }))
            .route("/repos/acme/web/commits", get(move || { let m = main.clone(); async move { Json(Value::Array(m)) } }))
            .route("/repos/acme/web/branches", get(|| async { Json(json!([{"name":"main"},{"name":"agent/coder/rate-limit"},{"name":"feature/x"}])) }))
            .route("/repos/acme/web/compare/{*spec}", get(move || { let a = ahead.clone(); async move { Json(a) } }))
            .route(
                "/repos/acme/web/pulls",
                get(|| async {
                    Json(json!([{"number": 7, "title": "Add rate limiting", "user": {"login": "kalypso-bot"}, "state": "open", "draft": false,
                       "merged_at": null, "head": {"ref": "agent/coder/rate-limit", "sha": "c3"}, "html_url": "https://github.com/acme/web/pull/7",
                       "updated_at": "2026-12-04T10:00:00Z"}]))
                }),
            )
            .route("/repos/acme/web/commits/{sha}/check-runs", get(|| async { Json(json!({"check_runs": [{"status":"completed","conclusion":"failure"}]})) }))
            .route("/repos/acme/web/pulls/{n}/reviews", get(|| async { Json(json!([])) }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        addr
    }

    #[tokio::test]
    async fn a_sync_reads_commits_branches_and_pulls_and_splits_people_from_agents() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
        let hub = GitHub::new(&fake_github().await, "https://github.com");
        let got = sync_repo(&db, &hub, "t", "work", "acme/web").await.unwrap();
        assert_eq!(got, Synced { commits: 3, pulls: 1 });

        let ch = overview(&db, "work", 14).unwrap();
        let by = |sha: &str| ch.commits.iter().find(|c| c.sha == sha).unwrap().clone();
        assert_eq!((by("c1").agent, by("c1").via), (None, None), "a person's commit");
        assert_eq!(
            (by("c2").agent.as_deref(), by("c2").via.as_deref(), by("c2").branch.as_str()),
            (Some("scout"), Some("trailer"), "main")
        );
        assert_eq!((by("c3").agent.as_deref(), by("c3").via.as_deref()), (Some("coder"), Some("branch")), "only on an agent branch");
        assert_eq!(ch.pulls.len(), 1);
        let p = &ch.pulls[0];
        assert_eq!((p.agent.as_deref(), p.state.as_str(), p.ci.as_str(), p.review.as_str()), (Some("coder"), "open", "failing", "waiting"));
        let people: u32 = ch.contributions.iter().map(|d| d.people).sum();
        let agents: u32 = ch.contributions.iter().map(|d| d.agents).sum();
        assert_eq!((people, agents), (1, 2));

        // A second sync doesn't double anything, and another namespace sees none of it.
        sync_repo(&db, &hub, "t", "work", "acme/web").await.unwrap();
        assert_eq!(overview(&db, "work", 14).unwrap().commits.len(), 3);
        assert!(overview(&db, "lab", 14).unwrap().commits.is_empty());
    }

    #[test]
    fn following_needs_a_valid_name_and_an_account_of_this_namespace() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
        assert!(follow(&db, "work", "not a repo", "acct").is_err());
        assert!(follow(&db, "work", "acme/web", "nobody").is_err());
        assert!(unfollow(&db, "work", "acme/web").is_err());
        assert!(followed(&db, "work").unwrap().is_empty());
    }
}
