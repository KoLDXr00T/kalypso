//! GitLab accounts (#29): gitlab.com or a self-hosted instance, connected by pasting a
//! personal access token. Like GitHub tokens they are sealed with the master key and never
//! leave the core. Each namespace chooses which accounts it may use; the Changes page follows
//! projects with them.

use std::time::Duration;

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use ts_rs::TS;
use zeroize::Zeroizing;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::{new_id, Vault};

/// What a token must allow: reading the API (read_api, or api which includes it).
const NEEDS: [&str; 2] = ["read_api", "api"];

#[derive(Debug)]
pub enum GlError {
    Unauthorized,
    Other(String),
}

impl From<GlError> for KalypsoError {
    fn from(e: GlError) -> Self {
        match e {
            GlError::Unauthorized => {
                KalypsoError::Invalid("GitLab no longer accepts this account's token. Reconnect it in Settings → Accounts.".into())
            }
            GlError::Other(m) => KalypsoError::Invalid(m),
        }
    }
}

#[derive(Clone)]
pub struct GitLab {
    http: reqwest::Client,
}

impl Default for GitLab {
    fn default() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("KALYPSO/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client");
        Self { http }
    }
}

/// A project path for a URL: every `/` escaped, as GitLab's API wants for ids.
pub fn enc(path: &str) -> String {
    path.replace('%', "%25").replace('/', "%2F")
}

impl GitLab {
    /// A GET on `{host}/api/v4{path}` whose answer is JSON.
    pub(crate) async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        host: &str,
        token: &str,
        path: &str,
    ) -> std::result::Result<T, GlError> {
        let res = self
            .http
            .get(format!("{host}/api/v4{path}"))
            .header("private-token", token)
            .send()
            .await
            .map_err(|e| GlError::Other(format!("couldn't reach GitLab at {host}: {}", e.without_url())))?;
        match res.status() {
            StatusCode::UNAUTHORIZED => Err(GlError::Unauthorized),
            s if s.is_success() => {
                res.json().await.map_err(|e| GlError::Other(format!("GitLab sent something unexpected for {path}: {e}")))
            }
            s => Err(GlError::Other(format!("GitLab answered {s} for {path}"))),
        }
    }
}

/// The instance's address as stored: https only (http just for this machine), no trailing slash.
pub fn clean_host(host: &str) -> Result<String> {
    let h = host.trim().trim_end_matches('/');
    let h = if h.is_empty() {
        "https://gitlab.com".to_string()
    } else if h.contains("://") {
        h.to_string()
    } else {
        format!("https://{h}")
    };
    let url = reqwest::Url::parse(&h).map_err(|_| KalypsoError::Invalid(format!("{host} isn't a web address")))?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        return Err(KalypsoError::Invalid("Use the instance's https:// address.".into()));
    }
    if url.host_str().is_none() || url.query().is_some() || url.username() != "" {
        return Err(KalypsoError::Invalid(format!("{host} isn't a GitLab address")));
    }
    Ok(h)
}

/// The host part of an instance address, as used in followed repository keys (gitlab.com).
pub fn host_key(host: &str) -> String {
    let url = reqwest::Url::parse(host).ok();
    let name = url.as_ref().and_then(|u| u.host_str()).unwrap_or(host).to_string();
    match url.and_then(|u| u.port()) {
        Some(p) => format!("{name}:{p}"),
        None => name,
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, rename = "GitLabAccount")]
pub struct Account {
    pub id: String,
    pub label: String,
    /// https://gitlab.com, or a self-hosted instance.
    pub host: String,
    pub login: String,
    pub avatar_url: Option<String>,
    pub scopes: Vec<String>,
    /// "ok", or "reconnect" when GitLab no longer accepts the token.
    pub status: String,
    pub status_reason: Option<String>,
    pub checked_at: Option<String>,
    pub created_at: String,
    /// Namespaces allowed to use this account.
    pub namespaces: Vec<String>,
}

const COLS: &str = "id, label, host, login, avatar_url, scopes, status, status_reason, checked_at, created_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Account> {
    let scopes: String = r.get(5)?;
    Ok(Account {
        id: r.get(0)?,
        label: r.get(1)?,
        host: r.get(2)?,
        login: r.get(3)?,
        avatar_url: r.get(4)?,
        scopes: scopes.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
        status: r.get(6)?,
        status_reason: r.get(7)?,
        checked_at: r.get(8)?,
        created_at: r.get(9)?,
        namespaces: vec![],
    })
}

fn with_namespaces(db: &Db, mut a: Account) -> Result<Account> {
    a.namespaces = db.with(|c| {
        let mut st = c.prepare("SELECT ns FROM ns_gitlab_accounts WHERE account_id = ?1 ORDER BY ns")?;
        let v = st.query_map([&a.id], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?;
        Ok(v)
    })?;
    Ok(a)
}

pub fn list(db: &Db) -> Result<Vec<Account>> {
    let all = db.with(|c| {
        let mut st = c.prepare(&format!("SELECT {COLS} FROM gitlab_accounts ORDER BY created_at, label"))?;
        let v = st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(v)
    })?;
    all.into_iter().map(|a| with_namespaces(db, a)).collect()
}

pub fn get(db: &Db, id: &str) -> Result<Account> {
    let a = db.with(|c| {
        c.query_row(&format!("SELECT {COLS} FROM gitlab_accounts WHERE id = ?1"), [id], row)
            .map_err(|_| KalypsoError::NotFound(format!("GitLab account {id}")))
    })?;
    with_namespaces(db, a)
}

/// Accounts a namespace may use.
pub fn for_ns(db: &Db, ns: &str) -> Result<Vec<Account>> {
    Ok(list(db)?.into_iter().filter(|a| a.namespaces.iter().any(|n| n == ns)).collect())
}

#[derive(Deserialize)]
struct Me {
    username: String,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct TokenInfo {
    #[serde(default)]
    scopes: Vec<String>,
}

/// Who a token belongs to and what it may do. A token that can't read the API is refused now,
/// rather than failing at the first sync.
async fn whoami(gl: &GitLab, host: &str, token: &str) -> Result<(Me, Vec<String>)> {
    let me: Me = gl.get_json(host, token, "/user").await.map_err(|e| match e {
        GlError::Unauthorized => KalypsoError::Invalid(format!("{host} didn't accept that token.")),
        e => e.into(),
    })?;
    // Older instances don't have this endpoint; then the first sync tells.
    let scopes = gl.get_json::<TokenInfo>(host, token, "/personal_access_tokens/self").await.map(|t| t.scopes).unwrap_or_default();
    if !scopes.is_empty() && !scopes.iter().any(|s| NEEDS.contains(&s.as_str())) {
        return Err(KalypsoError::Invalid(format!(
            "That token can't read the API. Give it the read_api scope (it has {}).",
            scopes.join(", ")
        )));
    }
    Ok((me, scopes))
}

/// Connect an account from a token: check it with the instance, then store it. With `replace`,
/// the token goes to that existing account instead (Reconnect), which must be the same login.
#[allow(clippy::too_many_arguments)]
pub async fn connect(
    db: &Db,
    vault: &Vault,
    gl: &GitLab,
    host: &str,
    label: &str,
    token: &str,
    namespaces: &[String],
    replace: Option<&str>,
) -> Result<Account> {
    let token = token.trim();
    if token.is_empty() {
        return Err(KalypsoError::Invalid("Paste a personal access token.".into()));
    }
    let host = match replace {
        Some(id) => get(db, id)?.host,
        None => clean_host(host)?,
    };
    let (me, scopes) = whoami(gl, &host, token).await?;
    let (tok, tok_n) = vault.seal_user(token)?;
    let now = chrono::Utc::now().to_rfc3339();
    let id = match replace {
        Some(id) => {
            let old = get(db, id)?;
            if !old.login.eq_ignore_ascii_case(&me.username) {
                return Err(KalypsoError::Invalid(format!(
                    "That token belongs to {}, not {}. Connect it as a new account instead.",
                    me.username, old.login
                )));
            }
            db.with(|c| {
                c.execute(
                    "UPDATE gitlab_accounts SET token=?2, token_nonce=?3, scopes=?4, avatar_url=?5, status='ok', status_reason=NULL, checked_at=?6 WHERE id=?1",
                    rusqlite::params![id, tok, tok_n, scopes.join(","), me.avatar_url, now],
                )?;
                Ok(())
            })?;
            db.audit(None, "user", "gitlab.reconnect", &format!("{}@{}", me.username, host_key(&host)))?;
            id.to_string()
        }
        None => {
            let id = new_id("gla");
            let label = if label.trim().is_empty() { me.username.clone() } else { label.trim().to_string() };
            db.with(|c| {
                c.execute(
                    "INSERT INTO gitlab_accounts (id, label, host, login, avatar_url, token, token_nonce, scopes, checked_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![id, label, host, me.username, me.avatar_url, tok, tok_n, scopes.join(","), now],
                )?;
                Ok(())
            })?;
            db.audit(None, "user", "gitlab.connect", &format!("{}@{}", me.username, host_key(&host)))?;
            set_namespaces(db, &id, namespaces)?;
            id
        }
    };
    get(db, &id)
}

pub fn rename(db: &Db, id: &str, label: &str) -> Result<Account> {
    let label = label.trim();
    if label.is_empty() || label.len() > 40 {
        return Err(KalypsoError::Invalid("Give the account a name of 1 to 40 characters.".into()));
    }
    db.with(|c| Ok(c.execute("UPDATE gitlab_accounts SET label = ?2 WHERE id = ?1", [id, label])?))?;
    get(db, id)
}

pub fn set_namespaces(db: &Db, id: &str, namespaces: &[String]) -> Result<()> {
    db.with(|c| {
        c.execute("DELETE FROM ns_gitlab_accounts WHERE account_id = ?1", [id])?;
        for ns in namespaces {
            c.execute(
                "INSERT OR IGNORE INTO ns_gitlab_accounts (ns, account_id) SELECT ?1, ?2 WHERE EXISTS (SELECT 1 FROM namespaces WHERE id = ?1)",
                [ns, id],
            )?;
        }
        // A namespace that can no longer use the account stops following its projects.
        c.execute("DELETE FROM ns_gitlab_repos WHERE account_id = ?1 AND ns NOT IN (SELECT ns FROM ns_gitlab_accounts WHERE account_id = ?1)", [id])?;
        Ok(())
    })?;
    db.audit(None, "user", "gitlab.namespaces", &format!("{id}: {}", namespaces.join(", ")))
}

pub fn remove(db: &Db, id: &str) -> Result<()> {
    let a = get(db, id)?;
    db.with(|c| Ok(c.execute("DELETE FROM gitlab_accounts WHERE id = ?1", [id])?))?;
    db.audit(None, "user", "gitlab.disconnect", &format!("{}@{}", a.login, host_key(&a.host)))
}

pub(crate) fn mark_reconnect(db: &Db, id: &str, reason: &str) {
    let _ = db.with(|c| {
        Ok(c.execute(
            "UPDATE gitlab_accounts SET status='reconnect', status_reason=?2, checked_at=?3 WHERE id=?1",
            [id, reason, &chrono::Utc::now().to_rfc3339()],
        )?)
    });
}

/// The account's instance and token. Only the core ever holds the token; it's wiped when dropped.
pub fn token(db: &Db, vault: &Vault, id: &str) -> Result<(String, Zeroizing<String>)> {
    let (host, ct, n, status): (String, Vec<u8>, Vec<u8>, String) = db.with(|c| {
        c.query_row("SELECT host, token, token_nonce, status FROM gitlab_accounts WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .map_err(|_| KalypsoError::NotFound(format!("GitLab account {id}")))
    })?;
    if status == "reconnect" {
        return Err(KalypsoError::Invalid("This GitLab account needs reconnecting (Settings → Accounts).".into()));
    }
    Ok((host, vault.open_user(&ct, &n)?))
}

/// Check an account with its instance; a refused token marks it "reconnect".
pub async fn check(db: &Db, vault: &Vault, gl: &GitLab, id: &str) -> Result<Account> {
    let (host, tok) = match token(db, vault, id) {
        Ok(t) => t,
        Err(_) => return get(db, id),
    };
    match gl.get_json::<Me>(&host, &tok, "/user").await {
        Ok(me) => {
            db.with(|c| {
                c.execute(
                    "UPDATE gitlab_accounts SET avatar_url=?2, status='ok', status_reason=NULL, checked_at=?3 WHERE id=?1",
                    rusqlite::params![id, me.avatar_url, chrono::Utc::now().to_rfc3339()],
                )?;
                Ok(())
            })?;
        }
        Err(GlError::Unauthorized) => mark_reconnect(db, id, "GitLab no longer accepts the token."),
        Err(_) => {}
    }
    get(db, id)
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export, rename = "GitLabProject")]
pub struct Project {
    /// group/sub/project
    pub path: String,
    pub private: bool,
    pub default_branch: Option<String>,
    pub description: Option<String>,
}

/// Projects an account is a member of, for the follow picker.
pub async fn projects(db: &Db, vault: &Vault, gl: &GitLab, ns: &str, account_id: &str, query: &str) -> Result<Vec<Project>> {
    if !for_ns(db, ns)?.iter().any(|a| a.id == account_id) {
        return Err(KalypsoError::Invalid("that GitLab account isn't available in this namespace".into()));
    }
    let (host, tok) = token(db, vault, account_id)?;
    let q: String = query.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ')).take(60).collect();
    let list: Vec<serde_json::Value> = gl
        .get_json(
            &host,
            &tok,
            &format!("/projects?membership=true&simple=true&order_by=last_activity_at&per_page=30&search={}", q.trim().replace(' ', "+")),
        )
        .await?;
    Ok(list
        .iter()
        .map(|p| Project {
            path: p.get("path_with_namespace").and_then(|v| v.as_str()).unwrap_or_default().to_string(),
            private: p.get("visibility").and_then(|v| v.as_str()).is_some_and(|v| v != "public"),
            default_branch: p.get("default_branch").and_then(|v| v.as_str()).map(str::to_string),
            description: p.get("description").and_then(|v| v.as_str()).filter(|d| !d.is_empty()).map(str::to_string),
        })
        .filter(|p| !p.path.is_empty())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_cleaned_and_https_only() {
        assert_eq!(clean_host("").unwrap(), "https://gitlab.com");
        assert_eq!(clean_host("gitlab.example.org/").unwrap(), "https://gitlab.example.org");
        assert_eq!(clean_host("https://git.acme.dev:8443").unwrap(), "https://git.acme.dev:8443");
        assert_eq!(clean_host("http://127.0.0.1:9000").unwrap(), "http://127.0.0.1:9000");
        assert!(clean_host("http://gitlab.example.org").is_err());
        assert!(clean_host("https://user@gitlab.com").is_err());
        assert_eq!(host_key("https://gitlab.com"), "gitlab.com");
        assert_eq!(host_key("https://git.acme.dev:8443"), "git.acme.dev:8443");
        assert_eq!(enc("group/sub/project"), "group%2Fsub%2Fproject");
    }
}
