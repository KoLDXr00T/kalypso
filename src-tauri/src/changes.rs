//! Changes (#29): real commits, pull requests and CI from GitHub and GitLab, for the Changes page
//! and the contribution graph on Today.
//!
//! - **What is followed:** every repository linked to an agent in the namespace, plus any the user
//!   adds, each read with its GitHub or GitLab account's token. Rows belong to the namespace. A
//!   GitLab project is keyed by its instance and path (gitlab.com/group/project), a GitHub one by
//!   owner/name, so the two never collide.
//! - **Sync, every 60 s:** the default branch's commits (a year on the first sync, then only what
//!   is new), commits on `agent/*` branches that aren't on the default branch yet, and the latest
//!   pull requests with their CI and review state (checked for open ones).
//! - **Who wrote it, without guessing:** a commit is an agent's only when it carries a
//!   `KALYPSO-Agent:` trailer (agents' repositories add it on every commit, `repo.rs`), or when it
//!   is only on an `agent/<name>/` branch. A pull request is an agent's when its head is such a
//!   branch. Everything else is a person's.
//! - **Diffs on demand:** a commit's files and line counts are fetched when it is opened.
//! - **Polling, not webhooks:** a desktop app has no public address for GitHub or GitLab to call;
//!   webhooks wait for the relay (#32).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::github::{GhError, GitHub};
use crate::gitlab::{enc, GitLab, GlError};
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
    /// "github" or "gitlab".
    pub provider: String,
    pub default_branch: Option<String>,
    pub synced_at: Option<String>,
    pub error: Option<String>,
}

pub fn followed(db: &Db, ns: &str) -> Result<Vec<FollowedRepo>> {
    db.with(|c| {
        let mut st = c.prepare(
            "SELECT r.repo, r.account_id, r.source, r.provider, s.default_branch, s.synced_at, s.error FROM (
               SELECT repo, MIN(repo_account) AS account_id, 'agent' AS source, 'github' AS provider FROM agents
                WHERE ns = ?1 AND repo IS NOT NULL AND repo_account IS NOT NULL GROUP BY repo
               UNION ALL
               SELECT repo, account_id, 'you', 'github' FROM ns_repos WHERE ns = ?1
                 AND repo NOT IN (SELECT repo FROM agents WHERE ns = ?1 AND repo IS NOT NULL AND repo_account IS NOT NULL)
               UNION ALL
               SELECT repo, account_id, 'you', 'gitlab' FROM ns_gitlab_repos WHERE ns = ?1
             ) r LEFT JOIN git_sync s ON s.ns = ?1 AND s.repo = r.repo ORDER BY r.repo",
        )?;
        let rows = st
            .query_map([ns], |r| {
                Ok(FollowedRepo {
                    repo: r.get(0)?,
                    account_id: r.get(1)?,
                    source: r.get(2)?,
                    provider: r.get(3)?,
                    default_branch: r.get(4)?,
                    synced_at: r.get(5)?,
                    error: r.get(6)?,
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

/// A GitLab project path: group/…/project, two levels or more.
fn valid_project(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    parts.len() >= 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && !p.starts_with('.') && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
}

/// Follow a repository with one of the namespace's GitHub or GitLab accounts. A GitLab project is
/// given by its path (group/project); it's stored under its instance (gitlab.com/group/project).
pub fn follow(db: &Db, ns: &str, repo: &str, account_id: &str) -> Result<()> {
    let repo = repo.trim().trim_matches('/');
    if let Some(a) = crate::gitlab::for_ns(db, ns)?.into_iter().find(|a| a.id == account_id) {
        if !valid_project(repo) {
            return Err(KalypsoError::Invalid("give the project as group/name".into()));
        }
        let key = format!("{}/{repo}", crate::gitlab::host_key(&a.host));
        db.with(|c| {
            c.execute("INSERT OR REPLACE INTO ns_gitlab_repos (ns, repo, account_id) VALUES (?1, ?2, ?3)", (ns, &key, account_id))?;
            Ok(())
        })?;
        return db.audit(Some(ns), "user", "changes.follow", &key);
    }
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
        let n = tx.execute("DELETE FROM ns_repos WHERE ns = ?1 AND repo = ?2", (ns, repo))?
            + tx.execute("DELETE FROM ns_gitlab_repos WHERE ns = ?1 AND repo = ?2", (ns, repo))?;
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
    let since = since_for(db, ns, repo, &default)?;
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
        let pull = Pull {
            number,
            title: s(p, "/title"),
            author: s(p, "/user/login"),
            branch: &head,
            sha: &sha,
            state,
            draft: p.get("draft").and_then(Value::as_bool).unwrap_or(false),
            ci,
            review,
            url: s(p, "/html_url"),
            updated_at: s(p, "/updated_at"),
        };
        store_pull(db, ns, repo, &pull)?;
        out.pulls += 1;
    }
    synced(db, ns, repo, &default)?;
    Ok(out)
}

/// A pull (or merge) request as stored.
struct Pull<'a> {
    number: u64,
    title: &'a str,
    author: &'a str,
    branch: &'a str,
    sha: &'a str,
    state: &'a str,
    draft: bool,
    ci: &'a str,
    review: &'a str,
    url: &'a str,
    updated_at: &'a str,
}

fn store_pull(db: &Db, ns: &str, repo: &str, p: &Pull) -> Result<()> {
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
                p.number as i64,
                p.title,
                p.author,
                branch_agent(p.branch),
                p.branch,
                p.sha,
                p.state,
                p.draft,
                p.ci,
                p.review,
                p.url,
                p.updated_at
            ],
        )?;
        Ok(())
    })
}

fn synced(db: &Db, ns: &str, repo: &str, default: &str) -> Result<()> {
    db.with(|c| {
        c.execute(
            "INSERT INTO git_sync (ns, repo, default_branch, synced_at, error) VALUES (?1, ?2, ?3, CURRENT_TIMESTAMP, NULL)
             ON CONFLICT (ns, repo) DO UPDATE SET default_branch = excluded.default_branch, synced_at = excluded.synced_at, error = NULL",
            (ns, repo, default),
        )?;
        Ok(())
    })
}

fn since_for(db: &Db, ns: &str, repo: &str, branch: &str) -> Result<String> {
    let newest: Option<String> = db.with(|c| {
        Ok(c.query_row("SELECT MAX(ts) FROM git_commits WHERE ns = ?1 AND repo = ?2 AND branch = ?3", (ns, repo, branch), |r| r.get(0))?)
    })?;
    Ok(newest.unwrap_or_else(|| (chrono::Utc::now() - chrono::Duration::days(HISTORY_DAYS)).format("%Y-%m-%dT%H:%M:%SZ").to_string()))
}

// ---------- GitLab ----------

fn gl(e: GlError) -> KalypsoError {
    e.into()
}

/// The project path inside a followed GitLab key (gitlab.com/group/project → group/project).
fn project_of(repo: &str) -> &str {
    repo.split_once('/').map(|(_, p)| p).unwrap_or(repo)
}

fn gl_row(c: &Value, branch: &str, on_agent_branch: bool) -> Row {
    let message = s(c, "/message").to_string();
    let (agent, via) = match trailer_agent(&message) {
        Some(a) => (Some(a), Some("trailer")),
        None if on_agent_branch => (branch_agent(branch), Some("branch")),
        None => (None, None),
    };
    Row {
        sha: s(c, "/id").to_string(),
        message,
        author: s(c, "/author_name").to_string(),
        agent,
        via,
        branch: branch.to_string(),
        ts: s(c, "/authored_date").to_string(),
        html_url: s(c, "/web_url").to_string(),
    }
}

/// CI from a merge request's head pipeline.
fn gl_ci(mr: &Value) -> &'static str {
    match s(mr, "/head_pipeline/status") {
        "" => "none",
        "success" | "skipped" => "passing",
        "failed" | "canceled" => "failing",
        _ => "pending",
    }
}

/// Review state: changes requested beats approved beats waiting.
fn gl_review(mr: &Value, approvals: &Value) -> &'static str {
    if s(mr, "/detailed_merge_status") == "requested_changes" {
        "changes"
    } else if approvals.get("approved_by").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
        "approved"
    } else {
        "waiting"
    }
}

/// Read one GitLab project into the namespace's tables, the same way as a GitHub repository.
pub async fn sync_gitlab_repo(db: &Db, gl_api: &GitLab, host: &str, token: &str, ns: &str, repo: &str) -> Result<Synced> {
    let id = enc(project_of(repo));
    let info: Value = gl_api.get_json(host, token, &format!("/projects/{id}")).await.map_err(gl)?;
    let default = s(&info, "/default_branch").to_string();
    if default.is_empty() {
        return Err(KalypsoError::Invalid(format!("GitLab didn't say {repo}'s default branch (is it empty?)")));
    }
    let since = since_for(db, ns, repo, &default)?;
    let mut out = Synced::default();

    for page in 1..=PAGES {
        let list: Vec<Value> = gl_api
            .get_json(
                host,
                token,
                &format!("/projects/{id}/repository/commits?ref_name={}&since={since}&per_page=100&page={page}", enc(&default)),
            )
            .await
            .map_err(gl)?;
        let rows: Vec<Row> = list.iter().map(|c| gl_row(c, &default, false)).collect();
        out.commits += store(db, ns, repo, &rows, true)?;
        if list.len() < 100 {
            break;
        }
    }

    let branches: Vec<Value> =
        gl_api.get_json(host, token, &format!("/projects/{id}/repository/branches?search=%5Eagent%2F&per_page=100")).await.map_err(gl)?;
    for b in branches.iter().map(|b| s(b, "/name")).filter(|n| n.starts_with("agent/")).take(AGENT_BRANCHES) {
        let cmp: Value =
            match gl_api.get_json(host, token, &format!("/projects/{id}/repository/compare?from={}&to={}", enc(&default), enc(b))).await {
                Ok(v) => v,
                Err(GlError::Unauthorized) => return Err(gl(GlError::Unauthorized)),
                Err(_) => continue,
            };
        let rows: Vec<Row> = cmp.get("commits").and_then(Value::as_array).into_iter().flatten().map(|c| gl_row(c, b, true)).collect();
        out.commits += store(db, ns, repo, &rows, false)?;
    }

    let mrs: Vec<Value> = gl_api
        .get_json(host, token, &format!("/projects/{id}/merge_requests?state=all&order_by=updated_at&sort=desc&per_page={PULLS}"))
        .await
        .map_err(gl)?;
    for m in &mrs {
        let iid = m.get("iid").and_then(Value::as_u64).unwrap_or(0);
        let state = match s(m, "/state") {
            "merged" => "merged",
            "closed" | "locked" => "closed",
            _ => "open",
        };
        let (ci, review) = if state == "open" {
            // The list leaves out the pipeline; the single request has it.
            let full: Value = gl_api.get_json(host, token, &format!("/projects/{id}/merge_requests/{iid}")).await.unwrap_or(Value::Null);
            let approvals: Value =
                gl_api.get_json(host, token, &format!("/projects/{id}/merge_requests/{iid}/approvals")).await.unwrap_or(Value::Null);
            (gl_ci(&full), gl_review(&full, &approvals))
        } else {
            ("none", "waiting")
        };
        let pull = Pull {
            number: iid,
            title: s(m, "/title"),
            author: s(m, "/author/username"),
            branch: s(m, "/source_branch"),
            sha: s(m, "/sha"),
            state,
            draft: m.get("draft").and_then(Value::as_bool).unwrap_or(false),
            ci,
            review,
            url: s(m, "/web_url"),
            updated_at: s(m, "/updated_at"),
        };
        store_pull(db, ns, repo, &pull)?;
        out.pulls += 1;
    }
    synced(db, ns, repo, &default)?;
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
pub async fn sync_ns(db: &Db, vault: &Vault, hub: &GitHub, gl_api: &GitLab, ns: &str) {
    for f in followed(db, ns).unwrap_or_default() {
        if f.provider == "gitlab" {
            let r = match crate::gitlab::token(db, vault, &f.account_id) {
                Ok((host, tok)) => sync_gitlab_repo(db, gl_api, &host, &tok, ns, &f.repo).await,
                Err(e) => Err(e),
            };
            if let Err(e) = r {
                if e.to_string().contains("no longer accepts") {
                    crate::gitlab::mark_reconnect(db, &f.account_id, "GitLab no longer accepts the token.");
                }
                failed(db, ns, &f.repo, &e.to_string());
            }
            continue;
        }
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
pub async fn commit_files(
    db: &Db,
    vault: &Vault,
    hub: &GitHub,
    gl_api: &GitLab,
    ns: &str,
    repo: &str,
    sha: &str,
) -> Result<Vec<ChangedFile>> {
    let f = followed(db, ns)?
        .into_iter()
        .find(|f| f.repo == repo)
        .ok_or_else(|| KalypsoError::NotFound(format!("{repo} isn't followed here")))?;
    if f.provider == "gitlab" {
        return gitlab_commit_files(db, vault, gl_api, ns, &f, sha).await;
    }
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

async fn gitlab_commit_files(db: &Db, vault: &Vault, gl_api: &GitLab, ns: &str, f: &FollowedRepo, sha: &str) -> Result<Vec<ChangedFile>> {
    if !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(KalypsoError::Invalid("not a commit id".into()));
    }
    let (host, tok) = crate::gitlab::token(db, vault, &f.account_id)?;
    let id = enc(project_of(&f.repo));
    let diffs: Vec<Value> =
        gl_api.get_json(&host, &tok, &format!("/projects/{id}/repository/commits/{sha}/diff?per_page=100")).await.map_err(gl)?;
    // GitLab sends the diff but not line counts; count them from it.
    let count = |patch: &str, sign: char| {
        patch.lines().filter(|l| l.starts_with(sign) && !l.starts_with(&format!("{sign}{sign}{sign}"))).count() as u32
    };
    let files: Vec<ChangedFile> = diffs
        .iter()
        .map(|d| {
            let patch = d.get("diff").and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_string);
            let status = if d.get("new_file").and_then(Value::as_bool) == Some(true) {
                "added"
            } else if d.get("deleted_file").and_then(Value::as_bool) == Some(true) {
                "removed"
            } else if d.get("renamed_file").and_then(Value::as_bool) == Some(true) {
                "renamed"
            } else {
                "modified"
            };
            ChangedFile {
                filename: s(d, "/new_path").to_string(),
                status: status.to_string(),
                additions: patch.as_deref().map(|p| count(p, '+')).unwrap_or(0),
                deletions: patch.as_deref().map(|p| count(p, '-')).unwrap_or(0),
                patch,
            }
        })
        .collect();
    let (add, del) = (files.iter().map(|f| f.additions as i64).sum::<i64>(), files.iter().map(|f| f.deletions as i64).sum::<i64>());
    db.with(|conn| {
        conn.execute(
            "UPDATE git_commits SET additions = ?4, deletions = ?5 WHERE ns = ?1 AND repo = ?2 AND sha = ?3",
            rusqlite::params![ns, f.repo, sha, add, del],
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

    /// The same story on a small GitLab: a person's and an agent's commit on main, an agent
    /// branch one commit ahead, and an open merge request from it with a failed pipeline.
    async fn fake_gitlab() -> String {
        let now = chrono::Utc::now();
        let at = |d: i64| (now - chrono::Duration::days(d)).format("%Y-%m-%dT%H:%M:%S.000+00:00").to_string();
        let commit = |sha: &str, msg: &str, name: &str, d: i64| json!({"id": sha, "message": msg, "author_name": name, "authored_date": at(d), "web_url": format!("https://gitlab.com/acme/web/-/commit/{sha}")});
        let main = vec![commit("d1", "Fix the README", "Ana", 3), commit("d2", "Retry webhooks\n\nKALYPSO-Agent: scout", "kalypso", 2)];
        let ahead = json!({"commits": [commit("d3", "Add rate limiting", "kalypso", 1)]});
        let mr = json!({"iid": 4, "title": "Add rate limiting", "author": {"username": "kalypso"}, "state": "opened", "draft": false,
                        "source_branch": "agent/coder/rate-limit", "sha": "d3", "web_url": "https://gitlab.com/acme/web/-/merge_requests/4",
                        "updated_at": "2026-12-04T10:00:00Z"});
        let (mr1, mr2) = (mr.clone(), mr);
        let app = axum::Router::new()
            .route("/api/v4/projects/{id}", get(|| async { Json(json!({"default_branch": "main"})) }))
            .route(
                "/api/v4/projects/{id}/repository/commits",
                get(move || {
                    let m = main.clone();
                    async move { Json(Value::Array(m)) }
                }),
            )
            .route("/api/v4/projects/{id}/repository/branches", get(|| async { Json(json!([{"name":"agent/coder/rate-limit"}])) }))
            .route(
                "/api/v4/projects/{id}/repository/compare",
                get(move || {
                    let a = ahead.clone();
                    async move { Json(a) }
                }),
            )
            .route(
                "/api/v4/projects/{id}/merge_requests",
                get(move || {
                    let m = mr1.clone();
                    async move { Json(json!([m])) }
                }),
            )
            .route(
                "/api/v4/projects/{id}/merge_requests/{iid}",
                get(move || {
                    let mut m = mr2.clone();
                    m["head_pipeline"] = json!({"status": "failed"});
                    async move { Json(m) }
                }),
            )
            .route(
                "/api/v4/projects/{id}/merge_requests/{iid}/approvals",
                get(|| async { Json(json!({"approved_by": [{"user": {"username": "bo"}}]})) }),
            )
            .route(
                "/api/v4/projects/{id}/repository/commits/{sha}/diff",
                get(|| async {
                    Json(json!([{"new_path": "src/limit.rs", "new_file": true, "diff": "@@ -0,0 +1,2 @@\n+fn a() {}\n+fn b() {}\n"}]))
                }),
            );
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = format!("http://{}", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        addr
    }

    #[tokio::test]
    async fn a_gitlab_project_syncs_like_a_github_repository() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
        let host = fake_gitlab().await;
        let api = GitLab::default();
        let got = sync_gitlab_repo(&db, &api, &host, "t", "work", "gitlab.com/acme/web").await.unwrap();
        assert_eq!(got, Synced { commits: 3, pulls: 1 });

        let ch = overview(&db, "work", 14).unwrap();
        let by = |sha: &str| ch.commits.iter().find(|c| c.sha == sha).unwrap().clone();
        assert_eq!((by("d1").agent, by("d1").author.as_str()), (None, "Ana"));
        assert_eq!((by("d2").agent.as_deref(), by("d2").via.as_deref()), (Some("scout"), Some("trailer")));
        assert_eq!((by("d3").agent.as_deref(), by("d3").via.as_deref()), (Some("coder"), Some("branch")));
        let p = &ch.pulls[0];
        assert_eq!(
            (p.number, p.agent.as_deref(), p.state.as_str(), p.ci.as_str(), p.review.as_str()),
            (4, Some("coder"), "open", "failing", "approved")
        );

        // A second sync adds nothing.
        sync_gitlab_repo(&db, &api, &host, "t", "work", "gitlab.com/acme/web").await.unwrap();
        assert_eq!(overview(&db, "work", 14).unwrap().commits.len(), 3);
        assert_eq!(gl_review(&json!({"detailed_merge_status": "requested_changes"}), &json!({"approved_by": [{}]})), "changes");
        assert_eq!(gl_ci(&json!({"head_pipeline": {"status": "running"}})), "pending");
        assert_eq!(gl_ci(&json!({})), "none");
    }

    #[test]
    fn a_gitlab_project_is_followed_under_its_instance() {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');
                 INSERT INTO gitlab_accounts (id, label, host, login, token, token_nonce) VALUES ('gla-1', 'me', 'https://git.acme.dev', 'me', x'00', x'00');
                 INSERT INTO ns_gitlab_accounts (ns, account_id) VALUES ('work', 'gla-1');",
            )?)
        })
        .unwrap();
        assert!(follow(&db, "work", "acme", "gla-1").is_err(), "needs group/project");
        assert!(follow(&db, "lab", "acme/web", "gla-1").is_err(), "not this namespace's account");
        follow(&db, "work", "acme/platform/web", "gla-1").unwrap();
        let f = followed(&db, "work").unwrap();
        assert_eq!((f[0].repo.as_str(), f[0].provider.as_str(), f[0].source.as_str()), ("git.acme.dev/acme/platform/web", "gitlab", "you"));
        assert_eq!(project_of(&f[0].repo), "acme/platform/web");
        // Taking the account away from the namespace stops following its projects.
        crate::gitlab::set_namespaces(&db, "gla-1", &[]).unwrap();
        assert!(followed(&db, "work").unwrap().is_empty());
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
