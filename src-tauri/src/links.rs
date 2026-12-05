//! Links (#23): what lets one agent message another, or a reachability watch on an address
//! outside this machine.
//!
//! - **Agent to agent:** messages go through KALYPSO, the same way kalypso's own `kx agent send`
//!   does: the target is started if needed, gets the message, and the sender can wait for its
//!   answer. A link is one-way unless `two_way`. Without a link, an agent can't message another.
//! - **Remote:** a `host:port` KALYPSO checks it can reach. Nothing is sent there.
//! - **Heartbeat:** every 10 s each link is checked and its status, latency and the reason it is
//!   down are written, so a broken link shows within about 20 s. Agent links are up when both
//!   agents' sandboxes are running; remote links when a TCP connection opens.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::new_id;

pub const HEARTBEAT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const KINDS: &[&str] = &["direct", "tunnel", "relay"];
const PROTOCOLS: &[&str] = &["a2a", "mcp", "http", "grpc"];

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Link {
    pub id: String,
    pub ns: String,
    pub from_agent: String,
    /// The other agent, for an agent-to-agent link.
    pub to_agent: Option<String>,
    /// `host:port`, for a link to somewhere outside this machine.
    pub remote: Option<String>,
    pub kind: String,
    pub protocol: String,
    pub two_way: bool,
    /// "up", "down" or "unknown" (not checked yet).
    pub status: String,
    pub latency_ms: Option<u32>,
    /// Why it is down.
    pub reason: String,
    pub checked_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct NewLink {
    pub from_agent: String,
    #[serde(default)]
    #[ts(optional)]
    pub to_agent: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub remote: Option<String>,
    pub kind: String,
    pub protocol: String,
    #[serde(default = "yes")]
    pub two_way: bool,
}

fn yes() -> bool {
    true
}

const COLS: &str = "id, ns, from_agent, to_agent, remote, kind, protocol, two_way, status, latency_ms, reason, checked_at, created_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Link> {
    Ok(Link {
        id: r.get(0)?,
        ns: r.get(1)?,
        from_agent: r.get(2)?,
        to_agent: r.get(3)?,
        remote: r.get(4)?,
        kind: r.get(5)?,
        protocol: r.get(6)?,
        two_way: r.get(7)?,
        status: r.get(8)?,
        latency_ms: r.get::<_, Option<i64>>(9)?.map(|n| n.max(0) as u32),
        reason: r.get(10)?,
        checked_at: r.get(11)?,
        created_at: r.get(12)?,
    })
}

pub fn list(db: &Db, ns: &str) -> Result<Vec<Link>> {
    db.with(|c| {
        let mut st = c.prepare(&format!("SELECT {COLS} FROM connections WHERE ns = ?1 ORDER BY created_at, rowid"))?;
        let rows = st.query_map([ns], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn all(db: &Db) -> Result<Vec<Link>> {
    db.with(|c| {
        let mut st = c.prepare(&format!("SELECT {COLS} FROM connections ORDER BY ns, created_at"))?;
        let rows = st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

pub fn get(db: &Db, ns: &str, id: &str) -> Result<Link> {
    list(db, ns)?.into_iter().find(|l| l.id == id).ok_or_else(|| KalypsoError::NotFound(format!("link {id}")))
}

/// `host:port` with a port that fits.
fn valid_remote(r: &str) -> bool {
    match r.rsplit_once(':') {
        Some((host, port)) => !host.is_empty() && !host.contains(char::is_whitespace) && port.parse::<u16>().is_ok_and(|p| p > 0),
        None => false,
    }
}

pub fn create(db: &Db, ns: &str, new: NewLink) -> Result<Link> {
    if !KINDS.contains(&new.kind.as_str()) {
        return Err(KalypsoError::Invalid(format!("unknown link kind {}", new.kind)));
    }
    if !PROTOCOLS.contains(&new.protocol.as_str()) {
        return Err(KalypsoError::Invalid(format!("unknown protocol {}", new.protocol)));
    }
    // Both agents must be in this namespace.
    crate::agent::get(db, ns, &new.from_agent)?;
    let remote = new.remote.map(|r| r.trim().to_string()).filter(|r| !r.is_empty());
    match (&new.to_agent, &remote) {
        (Some(to), None) => {
            crate::agent::get(db, ns, to)?;
            if *to == new.from_agent {
                return Err(KalypsoError::Invalid("an agent doesn't need a link to itself".into()));
            }
            let taken = list(db, ns)?.into_iter().any(|l| {
                l.to_agent.as_deref() == Some(to) && l.from_agent == new.from_agent
                    || l.to_agent.as_deref() == Some(new.from_agent.as_str()) && l.from_agent == *to
            });
            if taken {
                return Err(KalypsoError::Conflict("these two agents are already linked".into()));
            }
        }
        (None, Some(r)) if valid_remote(r) => {}
        (None, Some(_)) => return Err(KalypsoError::Invalid("give the address as host:port, like api.example.com:443".into())),
        _ => return Err(KalypsoError::Invalid("link to another agent or to an address, not both".into())),
    }
    let id = new_id("link");
    db.with(|c| {
        c.execute(
            "INSERT INTO connections (id, ns, from_agent, to_agent, remote, kind, protocol, two_way) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![id, ns, new.from_agent, new.to_agent, remote, new.kind, new.protocol, new.two_way],
        )?;
        Ok(())
    })?;
    let l = get(db, ns, &id)?;
    db.audit(Some(ns), "user", "link.create", &l.id)?;
    Ok(l)
}

pub fn delete(db: &Db, ns: &str, id: &str) -> Result<()> {
    let n = db.with(|c| Ok(c.execute("DELETE FROM connections WHERE ns = ?1 AND id = ?2", (ns, id))?))?;
    if n == 0 {
        return Err(KalypsoError::NotFound(format!("link {id}")));
    }
    db.audit(Some(ns), "user", "link.delete", id)
}

/// Whether `from` may message `to`: a link from it, or a two-way link from the other side.
pub fn allows(db: &Db, ns: &str, from: &str, to: &str) -> Result<bool> {
    Ok(list(db, ns)?.into_iter().any(|l| {
        (l.from_agent == from && l.to_agent.as_deref() == Some(to))
            || (l.two_way && l.from_agent == to && l.to_agent.as_deref() == Some(from))
    }))
}

/// The agents `me` can message, with the link that allows it.
pub fn reachable(db: &Db, ns: &str, me: &str) -> Result<Vec<(String, Link)>> {
    Ok(list(db, ns)?
        .into_iter()
        .filter_map(|l| match l.to_agent.clone() {
            Some(to) if l.from_agent == me => Some((to, l)),
            Some(to) if l.two_way && to == me => Some((l.from_agent.clone(), l)),
            _ => None,
        })
        .collect())
}

/// How a check went.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub up: bool,
    pub latency_ms: Option<u32>,
    pub reason: String,
}

/// Check one link: both agents' sandboxes running, or a TCP connection to the remote address.
pub async fn check(db: &Db, link: &Link) -> Check {
    if let Some(remote) = &link.remote {
        let started = Instant::now();
        return match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(remote.as_str())).await {
            Ok(Ok(_)) => Check { up: true, latency_ms: Some(started.elapsed().as_millis() as u32), reason: String::new() },
            Ok(Err(e)) => Check { up: false, latency_ms: None, reason: format!("can't reach {remote}: {e}") },
            Err(_) => {
                Check { up: false, latency_ms: None, reason: format!("{remote} didn't answer within {} s", CONNECT_TIMEOUT.as_secs()) }
            }
        };
    }
    let started = Instant::now();
    let mut down = Vec::new();
    for id in [Some(link.from_agent.as_str()), link.to_agent.as_deref()].into_iter().flatten() {
        let Ok(a) = crate::agent::get(db, &link.ns, id) else {
            down.push("an agent was removed".to_string());
            continue;
        };
        let running = a.sandbox_id.as_deref().and_then(|sb| crate::sandbox::get(db, &link.ns, sb).ok()).map(|sb| sb.status == "running");
        match running {
            Some(true) => {}
            Some(false) => down.push(format!("{}'s sandbox is stopped", a.name)),
            None => down.push(format!("{} has no sandbox", a.name)),
        }
    }
    if down.is_empty() {
        Check { up: true, latency_ms: Some(started.elapsed().as_millis().max(1) as u32), reason: String::new() }
    } else {
        Check { up: false, latency_ms: None, reason: down.join("; ") }
    }
}

/// Write a check's outcome. Returns whether the status changed.
pub fn record(db: &Db, link: &Link, c: &Check) -> Result<bool> {
    let status = if c.up { "up" } else { "down" };
    db.with(|conn| {
        conn.execute(
            "UPDATE connections SET status = ?2, latency_ms = ?3, reason = ?4, checked_at = CURRENT_TIMESTAMP WHERE id = ?1",
            rusqlite::params![link.id, status, c.latency_ms.map(|n| n as i64), c.reason],
        )?;
        Ok(())
    })?;
    Ok(link.status != status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');
                 INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network, status) VALUES
                   ('sb-1','work','one','docker','img',1,512,'namespace','running'), ('sb-2','work','two','docker','img',1,512,'namespace','stopped');
                 INSERT INTO agents (id, ns, name, runtime, sandbox_id) VALUES
                   ('a1','work','scout','command','sb-1'), ('a2','work','coder','command','sb-2'), ('a3','work','writer','command','sb-1'),
                   ('l1','lab','other','command',NULL);",
            )?)
        })
        .unwrap();
        db
    }

    fn link(from: &str, to: &str, two_way: bool) -> NewLink {
        NewLink { from_agent: from.into(), to_agent: Some(to.into()), remote: None, kind: "relay".into(), protocol: "a2a".into(), two_way }
    }

    #[test]
    fn links_decide_who_may_message_whom() {
        let db = db();
        create(&db, "work", link("a1", "a2", false)).unwrap();
        create(&db, "work", link("a3", "a1", true)).unwrap();
        assert!(allows(&db, "work", "a1", "a2").unwrap());
        assert!(!allows(&db, "work", "a2", "a1").unwrap(), "one-way");
        assert!(allows(&db, "work", "a1", "a3").unwrap() && allows(&db, "work", "a3", "a1").unwrap(), "two-way");
        assert!(!allows(&db, "work", "a2", "a3").unwrap());
        let mine: Vec<String> = reachable(&db, "work", "a1").unwrap().into_iter().map(|(to, _)| to).collect();
        assert_eq!(mine, ["a2", "a3"]);
        // Not twice, not to itself, not across namespaces, not to nowhere.
        assert!(create(&db, "work", link("a2", "a1", true)).is_err());
        assert!(create(&db, "work", link("a1", "a1", true)).is_err());
        assert!(create(&db, "work", link("a1", "l1", true)).is_err());
        assert!(create(&db, "lab", link("a1", "a2", true)).is_err());
        let bad = NewLink { to_agent: None, remote: Some("no-port".into()), ..link("a1", "a2", true) };
        assert!(create(&db, "work", bad).is_err());
        let id = list(&db, "work").unwrap()[0].id.clone();
        assert!(delete(&db, "lab", &id).is_err());
        delete(&db, "work", &id).unwrap();
        assert!(!allows(&db, "work", "a1", "a2").unwrap());
    }

    #[tokio::test]
    async fn a_link_is_down_with_a_reason_and_up_when_both_run() {
        let db = db();
        let down = create(&db, "work", link("a1", "a2", true)).unwrap();
        let c = check(&db, &down).await;
        assert!(!c.up && c.reason.contains("coder's sandbox is stopped"), "{c:?}");
        assert!(record(&db, &down, &c).unwrap(), "unknown to down is a change");
        let up = create(&db, "work", link("a1", "a3", true)).unwrap();
        let c = check(&db, &up).await;
        assert!(c.up && c.latency_ms.is_some());
        record(&db, &up, &c).unwrap();
        let l = get(&db, "work", &up.id).unwrap();
        assert_eq!((l.status.as_str(), l.checked_at.is_some()), ("up", true));
        assert!(!record(&db, &l, &c).unwrap(), "no change the second time");
    }

    #[tokio::test]
    async fn a_remote_link_is_checked_by_connecting() {
        let db = db();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let open = NewLink { to_agent: None, remote: Some(addr.clone()), ..link("a1", "a2", true) };
        let l = create(&db, "work", open).unwrap();
        assert!(check(&db, &l).await.up);
        drop(listener);
        let c = check(&db, &l).await;
        assert!(!c.up && c.reason.contains(&addr), "{c:?}");
    }
}
