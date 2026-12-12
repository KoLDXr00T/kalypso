//! The inbox (#104): everything that needs the user, stored, shown on one page, and sent on to
//! the channels a namespace set up (Slack, Discord, Teams, ntfy, or a signed webhook).
//!
//! A channel's address is a credential, so it lives in the vault (gateway scope: sandboxes never
//! get it) and never appears in an error. Secret values are taken out of a notification before it
//! is stored or sent. Channels only send; approvals are answered in KALYPSO.

use std::sync::Arc;
use std::time::Duration;

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::{new_id, Vault};

pub const KINDS: &[&str] = &["approval", "budget", "agent_failed", "agent_done", "engine"];
const CHANNELS: &[&str] = &["slack", "discord", "teams", "ntfy", "webhook"];
/// Notifications kept per namespace.
const KEEP: i64 = 1000;
/// Characters of a body that are kept and sent. Discord takes 2000 in all.
const MAX_BODY: usize = 1500;
/// Waits before the second, third and fourth try.
const RETRIES: &[Duration] = &[Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(60)];

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct Notification {
    #[ts(type = "number")]
    pub id: i64,
    pub ns: String,
    pub ts: String,
    /// "approval", "budget", "agent_failed", "agent_done" or "engine".
    pub kind: String,
    pub title: String,
    pub body: String,
    pub agent_id: Option<String>,
    /// The approval it is about, while that is still waiting for an answer.
    pub approval: Option<String>,
    pub read: bool,
}

#[derive(Debug, Clone, Default)]
pub struct New<'a> {
    pub kind: &'a str,
    pub title: String,
    pub body: String,
    pub agent_id: Option<&'a str>,
    pub approval: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Channel {
    pub id: String,
    pub ns: String,
    pub name: String,
    /// "slack", "discord", "teams", "ntfy" or "webhook".
    pub kind: String,
    pub kinds: Vec<String>,
    pub enabled: bool,
    pub last_ok: Option<String>,
    /// Why the last delivery failed; empty once one works.
    pub last_error: Option<String>,
    /// The secret a webhook's signature is made with, by name, for the receiver's side.
    pub signing_secret: Option<String>,
}

#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ChannelInput {
    #[serde(default)]
    #[ts(optional)]
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
    /// Absent keeps the saved address.
    #[serde(default)]
    #[ts(optional)]
    pub url: Option<String>,
    pub kinds: Vec<String>,
    pub enabled: bool,
}

fn secret_key(id: &str, what: &str) -> String {
    format!("NOTIFY_{}_{what}", id.to_ascii_uppercase().replace('-', "_"))
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    s.chars().take(n - 1).chain(['…']).collect()
}

pub struct Inbox {
    db: Arc<Db>,
    vault: Arc<Vault>,
    http: reqwest::Client,
    /// The namespace whose inbox or channels changed.
    changed: tokio::sync::broadcast::Sender<String>,
}

impl Inbox {
    pub fn new(db: Arc<Db>, vault: Arc<Vault>) -> Arc<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            // An address is used as it was given; it can't hand the message on elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client builds");
        Arc::new(Self { db, vault, http, changed: tokio::sync::broadcast::channel(64).0 })
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.changed.subscribe()
    }

    /// Store a notification and send it to the channels that take its kind.
    pub fn notify(self: &Arc<Self>, ns: &str, new: New<'_>) {
        let n = match self.store(ns, new) {
            Ok(n) => n,
            Err(e) => return tracing::error!(error = %e, ns, "could not store a notification"),
        };
        let _ = self.changed.send(ns.into());
        if n.read {
            return; // muted
        }
        let channels = self.channels(ns).unwrap_or_default();
        for c in channels.into_iter().filter(|c| c.enabled && c.kinds.contains(&n.kind)) {
            let (me, n) = (self.clone(), n.clone());
            tokio::spawn(async move {
                let _ = me.deliver(&c, &n, RETRIES).await;
            });
        }
    }

    fn store(&self, ns: &str, new: New<'_>) -> Result<Notification> {
        let (mut title, mut body) = (new.title, new.body);
        match self.vault.values_for_scan(&self.db, ns) {
            Ok(secrets) => {
                title = crate::policy::hide_secrets(&title, &secrets);
                body = crate::policy::hide_secrets(&body, &secrets);
            }
            // Can't tell whether it holds one, so leave the text out.
            Err(_) => (title, body) = ("KALYPSO needs you".into(), "Open KALYPSO to see why.".into()),
        }
        // A muted agent still shows in the inbox, as read. Approvals always get through: the
        // agent is standing still until they are answered.
        let muted = new.kind != "approval" && new.agent_id.is_some_and(|a| self.muted_until(a).is_some());
        let id = self.db.with(|c| {
            c.execute(
                "INSERT INTO notifications (ns, kind, title, body, agent_id, approval, read_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, CASE WHEN ?7 THEN CURRENT_TIMESTAMP END)",
                rusqlite::params![ns, new.kind, clip(&title, 200), clip(&body, MAX_BODY), new.agent_id, new.approval, muted],
            )?;
            let id = c.last_insert_rowid();
            c.execute(
                "DELETE FROM notifications WHERE ns = ?1 AND id <= (SELECT id FROM notifications WHERE ns = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)",
                (ns, KEEP),
            )?;
            Ok(id)
        })?;
        self.db.with(|c| Ok(c.query_row(&format!("{SELECT} WHERE id = ?1"), [id], row)?))
    }

    pub fn list(&self, ns: &str, limit: u32) -> Result<Vec<Notification>> {
        self.db.with(|c| {
            let mut st = c.prepare(&format!("{SELECT} WHERE ns = ?1 ORDER BY id DESC LIMIT ?2"))?;
            let rows = st.query_map((ns, limit.min(KEEP as u32)), row)?.collect::<rusqlite::Result<_>>()?;
            Ok(rows)
        })
    }

    pub fn unread(&self, ns: &str) -> Result<u32> {
        self.db.with(|c| Ok(c.query_row("SELECT count(*) FROM notifications WHERE ns = ?1 AND read_at IS NULL", [ns], |r| r.get(0))?))
    }

    /// Mark one notification read or unread, or all of them read.
    pub fn mark(&self, ns: &str, id: Option<i64>, read: bool) -> Result<()> {
        self.db.with(|c| {
            c.execute(
                "UPDATE notifications SET read_at = CASE WHEN ?3 THEN COALESCE(read_at, CURRENT_TIMESTAMP) END WHERE ns = ?1 AND (?2 IS NULL OR id = ?2)",
                (ns, id, read),
            )?;
            Ok(())
        })?;
        let _ = self.changed.send(ns.into());
        Ok(())
    }

    /// An approval stopped waiting: its notification is done with.
    pub fn settled(&self, approval: &str) {
        self.settle("approval = ?1", approval);
    }

    /// Approvals don't outlive KALYPSO, so none from the last session is still waiting.
    pub fn reset_after_restart(&self) {
        self.settle("approval IS NOT NULL AND ?1 = ''", "");
    }

    fn settle(&self, which: &str, arg: &str) {
        let done = self.db.with(|c| {
            let mut st = c.prepare(&format!(
                "UPDATE notifications SET approval = NULL, read_at = COALESCE(read_at, CURRENT_TIMESTAMP) WHERE {which} RETURNING ns"
            ))?;
            let ns = st.query_map([arg], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(ns)
        });
        match done {
            Ok(all) => all.into_iter().for_each(|ns| drop(self.changed.send(ns))),
            Err(e) => tracing::warn!(error = %e, "could not settle a notification"),
        }
    }

    // ---------- Muting ----------

    /// Until when an agent is muted, in seconds since 1970; `None` when it isn't.
    pub fn muted_until(&self, agent_id: &str) -> Option<i64> {
        let until = self.db.setting(&format!("mute.{agent_id}")).ok()??.as_i64()?;
        (until > chrono::Utc::now().timestamp()).then_some(until)
    }

    /// Mute an agent for a while; 0 minutes unmutes it.
    pub fn mute(&self, ns: &str, agent_id: &str, minutes: u32) -> Result<()> {
        crate::agent::get(&self.db, ns, agent_id)?;
        let until = chrono::Utc::now().timestamp() + i64::from(minutes.min(7 * 24 * 60)) * 60;
        self.db.set_setting(&format!("mute.{agent_id}"), &until.into())
    }

    // ---------- Channels ----------

    pub fn channels(&self, ns: &str) -> Result<Vec<Channel>> {
        self.db.with(|c| {
            let mut st = c.prepare(
                "SELECT id, ns, name, kind, kinds, enabled, last_ok, last_error FROM notify_channels WHERE ns = ?1 ORDER BY name, id",
            )?;
            let rows = st.query_map([ns], |r| {
                let (id, kind): (String, String) = (r.get(0)?, r.get(3)?);
                Ok(Channel {
                    signing_secret: (kind == "webhook").then(|| secret_key(&id, "SIGNING")),
                    id,
                    ns: r.get(1)?,
                    name: r.get(2)?,
                    kind,
                    kinds: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
                    enabled: r.get(5)?,
                    last_ok: r.get(6)?,
                    last_error: r.get(7)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
    }

    fn channel(&self, ns: &str, id: &str) -> Result<Channel> {
        self.channels(ns)?.into_iter().find(|c| c.id == id).ok_or_else(|| KalypsoError::NotFound(format!("channel {id}")))
    }

    pub fn save_channel(&self, ns: &str, input: ChannelInput) -> Result<Channel> {
        let name = input.name.trim();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(KalypsoError::Invalid("name the channel (at most 60 characters)".into()));
        }
        if !CHANNELS.contains(&input.kind.as_str()) {
            return Err(KalypsoError::Invalid(format!("unknown channel {}", input.kind)));
        }
        if let Some(k) = input.kinds.iter().find(|k| !KINDS.contains(&k.as_str())) {
            return Err(KalypsoError::Invalid(format!("unknown notification kind {k}")));
        }
        let saved = input.id.as_deref().map(|id| self.channel(ns, id)).transpose()?;
        if saved.as_ref().is_some_and(|s| s.kind != input.kind) {
            return Err(KalypsoError::Invalid("add a new channel to send somewhere else".into()));
        }
        let url = input.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
        match url {
            Some(u) => check_url(&input.kind, u)?,
            None if saved.is_none() => return Err(KalypsoError::Invalid("paste the channel's address".into())),
            None => {}
        }
        let id = saved.map(|s| s.id).unwrap_or_else(|| new_id("ch"));
        if let Some(u) = url {
            self.vault.set(&self.db, ns, &secret_key(&id, "URL"), u, "gateway")?;
        }
        if input.kind == "webhook" && input.id.is_none() {
            use rand::RngCore;
            let mut b = [0u8; 32];
            rand::rngs::OsRng.fill_bytes(&mut b);
            self.vault.set(&self.db, ns, &secret_key(&id, "SIGNING"), &hex(&b), "gateway")?;
        }
        self.db.with(|c| {
            c.execute(
                "INSERT INTO notify_channels (id, ns, name, kind, kinds, enabled) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (id) DO UPDATE SET name = excluded.name, kinds = excluded.kinds, enabled = excluded.enabled",
                (&id, ns, name, &input.kind, serde_json::json!(input.kinds).to_string(), input.enabled),
            )?;
            Ok(())
        })?;
        self.db.audit(Some(ns), "user", "notify.channel.save", name)?;
        self.channel(ns, &id)
    }

    pub fn delete_channel(&self, ns: &str, id: &str) -> Result<()> {
        let ch = self.channel(ns, id)?;
        for what in ["URL", "SIGNING"] {
            let key = secret_key(id, what);
            if let Some(s) = self.vault.list(&self.db, ns)?.into_iter().find(|s| s.key == key) {
                self.vault.delete(&self.db, ns, &s.id)?;
            }
        }
        self.db.with(|c| Ok(c.execute("DELETE FROM notify_channels WHERE id = ?1", [id])?))?;
        self.db.audit(Some(ns), "user", "notify.channel.delete", &ch.name)
    }

    /// Send a test message now, once, and say how it went.
    pub async fn test_channel(&self, ns: &str, id: &str) -> Result<()> {
        let n = Notification {
            id: 0,
            ns: ns.into(),
            ts: chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            kind: "test".into(),
            title: "KALYPSO is connected".into(),
            body: format!("Notifications from {ns} will show up here."),
            agent_id: None,
            approval: None,
            read: false,
        };
        self.deliver(&self.channel(ns, id)?, &n, &[]).await
    }

    async fn deliver(&self, ch: &Channel, n: &Notification, retries: &[Duration]) -> Result<()> {
        let mut waits = retries.iter();
        let sent = loop {
            match self.send(ch, n).await {
                Ok(()) => break Ok(()),
                Err((why, again)) => match waits.next().filter(|_| again) {
                    Some(w) => tokio::time::sleep(*w).await,
                    None => break Err(why),
                },
            }
        };
        let noted = self.db.with(|c| {
            match &sent {
                Ok(()) => c.execute("UPDATE notify_channels SET last_ok = CURRENT_TIMESTAMP, last_error = NULL WHERE id = ?1", [&ch.id])?,
                Err(e) => c.execute("UPDATE notify_channels SET last_error = ?2 WHERE id = ?1", [&ch.id, e])?,
            };
            Ok(())
        });
        if let Err(e) = noted {
            tracing::warn!(error = %e, "could not record a delivery");
        }
        let _ = self.changed.send(ch.ns.clone());
        sent.map_err(|e| {
            tracing::warn!(channel = %ch.name, error = %e, "could not deliver a notification");
            KalypsoError::Runtime(format!("{}: {e}", ch.name))
        })
    }

    /// One try. An error says why, without the address, and whether trying again could help.
    async fn send(&self, ch: &Channel, n: &Notification) -> std::result::Result<(), (String, bool)> {
        let secret = |what: &str| {
            let found = self.vault.lookup(&self.db, &ch.ns, &secret_key(&ch.id, what)).map_err(|e| (e.to_string(), false))?;
            found.ok_or_else(|| ("its address is no longer in the vault; edit the channel and paste it again".to_string(), false))
        };
        let req = self.http.post(secret("URL")?);
        let req = match ch.kind.as_str() {
            "ntfy" => req.body(format!("{}\n{}", n.title, n.body)),
            "webhook" => {
                let body = payload(&ch.kind, n).to_string();
                let at = chrono::Utc::now().timestamp().to_string();
                let sig = crate::egress::hmac(secret("SIGNING")?.as_bytes(), format!("{at}.{body}").as_bytes());
                req.header("content-type", "application/json")
                    .header("x-kalypso-timestamp", at)
                    .header("x-kalypso-signature", format!("sha256={}", hex(&sig)))
                    .body(body)
            }
            kind => req.json(&payload(kind, n)),
        };
        let res = req
            .send()
            .await
            .map_err(|e| (if e.is_timeout() { "no answer within 15 seconds" } else { "couldn't be reached" }.to_string(), true))?;
        match res.status().as_u16() {
            200..=299 => Ok(()),
            s @ (401 | 403 | 404 | 410) => Err((format!("refused it ({s}); its address may have been revoked"), false)),
            s => Err((format!("answered {s}"), s == 429 || s >= 500)),
        }
    }
}

const SELECT: &str = "SELECT id, ns, ts, kind, title, body, agent_id, approval, read_at IS NOT NULL FROM notifications";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Notification> {
    Ok(Notification {
        id: r.get(0)?,
        ns: r.get(1)?,
        ts: r.get(2)?,
        kind: r.get(3)?,
        title: r.get(4)?,
        body: r.get(5)?,
        agent_id: r.get(6)?,
        approval: r.get(7)?,
        read: r.get(8)?,
    })
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The hosted services are https only. A webhook or ntfy server may be on your own network.
fn check_url(kind: &str, url: &str) -> Result<()> {
    let own = ["webhook", "ntfy"].contains(&kind);
    let Ok(u) = reqwest::Url::parse(url) else { return Err(KalypsoError::Invalid("that isn't a web address".into())) };
    if u.host_str().is_none() || !(u.scheme() == "https" || (own && u.scheme() == "http")) {
        return Err(KalypsoError::Invalid(format!("the address must start with https://{}", if own { " or http://" } else { "" })));
    }
    // Hosted services only at their own domains.
    let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
    let under = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    let service = match kind {
        "slack" => Some(("Slack", under("slack.com"))),
        "discord" => Some(("Discord", under("discord.com") || under("discordapp.com"))),
        "teams" => Some(("Teams", under("office.com") || under("office365.com") || under("logic.azure.com") || under("powerplatform.com"))),
        _ => None,
    };
    if let Some((name, false)) = service {
        return Err(KalypsoError::Invalid(format!("that isn't a {name} address")));
    }
    // Never cloud metadata or other link-local addresses: nothing to notify there, and they
    // can hand out credentials. Loopback and private addresses stay allowed for your own receiver.
    let link_local = match host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => (ip.segments()[0] & 0xffc0) == 0xfe80 || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_link_local()),
        Err(_) => host == "metadata.google.internal",
    };
    if link_local {
        return Err(KalypsoError::Invalid("notifications can't go to link-local or cloud metadata addresses".into()));
    }
    Ok(())
}

/// What each service expects. An agent can choose the words in a notification, so they are never
/// read as markup that could mention people or disguise a link.
fn payload(kind: &str, n: &Notification) -> serde_json::Value {
    use serde_json::json;
    match kind {
        "slack" => {
            let plain = |s: &str| json!({ "type": "plain_text", "text": s, "emoji": false });
            json!({
                "text": n.title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"),
                "blocks": [
                    { "type": "section", "text": plain(&n.title) },
                    { "type": "section", "text": plain(if n.body.is_empty() { "-" } else { &n.body }) },
                    { "type": "context", "elements": [plain(&format!("KALYPSO, {}", n.ns))] },
                ],
            })
        }
        "discord" => {
            // Nothing can end this code block early.
            let body = n.body.replace("```", "'''");
            json!({ "content": format!("{} ({})\n```\n{body}\n```", n.title.replace('`', "'"), n.ns), "allowed_mentions": { "parse": [] }, "flags": 4 })
        }
        "teams" => {
            let text =
                |s: &str, weight: &str| json!({ "type": "RichTextBlock", "inlines": [{ "type": "TextRun", "text": s, "weight": weight }] });
            json!({ "type": "message", "attachments": [{
                "contentType": "application/vnd.microsoft.card.adaptive",
                "content": {
                    "$schema": "http://adaptivecards.io/schemas/adaptive-card.json", "type": "AdaptiveCard", "version": "1.4",
                    "body": [text(&n.title, "Bolder"), text(&n.body, "Default"), text(&format!("KALYPSO, {}", n.ns), "Lighter")],
                },
            }] })
        }
        _ => json!({ "id": n.id, "namespace": n.ns, "kind": n.kind, "title": n.title, "body": n.body, "agent": n.agent_id, "time": n.ts }),
    }
}

/// The agent a gateway key's sandbox runs, when there is exactly one.
pub fn agent_named(db: &Db, ns: &str, sandbox_name: &str) -> Option<String> {
    let id: Option<String> = db
        .with(|c| Ok(c.query_row("SELECT id FROM sandboxes WHERE ns = ?1 AND name = ?2", (ns, sandbox_name), |r| r.get(0)).optional()?))
        .ok()??;
    let agents = crate::agent::in_sandbox(db, &id?).ok()?;
    (agents.len() == 1).then(|| agents[0].id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, StatusCode};
    use std::sync::Mutex;

    type Got = Arc<Mutex<Vec<(HeaderMap, String)>>>;

    fn inbox() -> Arc<Inbox> {
        let db = Arc::new(Db::open_in_memory().unwrap());
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');")?)).unwrap();
        let vault = Arc::new(Vault::ephemeral());
        vault.create_ns_key(&db, "work").unwrap();
        vault.create_ns_key(&db, "lab").unwrap();
        Inbox::new(db, vault)
    }

    /// Answers with each of `answers` in turn, then 200.
    async fn receiver(answers: &[u16]) -> (String, Got) {
        let got: Got = Default::default();
        let (seen, answers) = (got.clone(), answers.to_vec());
        let app = axum::Router::new().fallback(move |headers: HeaderMap, body: String| {
            let mut s = seen.lock().unwrap();
            let code = answers.get(s.len()).copied().unwrap_or(200);
            s.push((headers, body));
            async move { StatusCode::from_u16(code).unwrap() }
        });
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/hook/s3cret-path", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        (url, got)
    }

    fn webhook(url: &str, kinds: &[&str]) -> ChannelInput {
        ChannelInput {
            id: None,
            name: "hook".into(),
            kind: "webhook".into(),
            url: Some(url.into()),
            kinds: kinds.iter().map(|k| k.to_string()).collect(),
            enabled: true,
        }
    }

    async fn until(what: impl Fn() -> bool) {
        for _ in 0..200 {
            if what() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never happened");
    }

    #[tokio::test]
    async fn kept_per_namespace_read_and_settled() {
        let i = inbox();
        i.notify("work", New { kind: "approval", title: "Approve?".into(), approval: Some("ap-1"), ..Default::default() });
        i.notify("work", New { kind: "budget", title: "80%".into(), ..Default::default() });
        assert_eq!((i.unread("work").unwrap(), i.unread("lab").unwrap()), (2, 0));
        i.settled("ap-1");
        let all = i.list("work", 10).unwrap();
        assert_eq!((all[1].approval.as_deref(), all[1].read, all[0].read), (None, true, false));
        i.mark("lab", None, true).unwrap();
        assert_eq!(i.unread("work").unwrap(), 1, "another namespace's inbox is its own");
        i.mark("work", Some(all[0].id), true).unwrap();
        assert_eq!(i.unread("work").unwrap(), 0);
        i.notify("work", New { kind: "approval", title: "Old".into(), approval: Some("ap-2"), ..Default::default() });
        i.reset_after_restart();
        assert!(i.list("work", 10).unwrap().iter().all(|n| n.approval.is_none() && n.read));
    }

    #[tokio::test]
    async fn a_webhook_gets_signed_json_for_its_kinds_only_and_no_secret() {
        let i = inbox();
        let (url, got) = receiver(&[]).await;
        i.vault.set(&i.db, "work", "API", "hunter2-value", "namespace").unwrap();
        let ch = i.save_channel("work", webhook(&url, &["agent_failed"])).unwrap();
        i.notify("work", New { kind: "budget", title: "not this one".into(), ..Default::default() });
        i.notify("lab", New { kind: "agent_failed", title: "nor another namespace's".into(), ..Default::default() });
        i.notify(
            "work",
            New { kind: "agent_failed", title: "scout failed".into(), body: "curl -H hunter2-value".into(), ..Default::default() },
        );
        until(|| i.channels("work").unwrap()[0].last_ok.is_some()).await;
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1);
        let (headers, body) = &got[0];
        assert!(body.contains("scout failed") && !body.contains("hunter2"), "{body}");
        assert!(!i.list("work", 1).unwrap()[0].body.contains("hunter2"));
        let key = i.vault.lookup(&i.db, "work", ch.signing_secret.as_deref().unwrap()).unwrap().unwrap();
        let at = headers["x-kalypso-timestamp"].to_str().unwrap();
        let want = format!("sha256={}", hex(&crate::egress::hmac(key.as_bytes(), format!("{at}.{body}").as_bytes())));
        assert_eq!(headers["x-kalypso-signature"].to_str().unwrap(), want);
    }

    #[tokio::test]
    async fn deliveries_are_retried_and_failures_shown_without_the_address() {
        let i = inbox();
        let n = New { kind: "budget", title: "t".into(), ..Default::default() };
        let n = i.store("work", n).unwrap();
        let (url, got) = receiver(&[500, 429]).await;
        let ch = i.save_channel("work", webhook(&url, &[])).unwrap();
        i.deliver(&ch, &n, &[Duration::ZERO; 3]).await.unwrap();
        assert_eq!(got.lock().unwrap().len(), 3);

        let (url, got) = receiver(&[404]).await;
        i.save_channel("work", ChannelInput { id: Some(ch.id.clone()), ..webhook(&url, &[]) }).unwrap();
        let e = i.deliver(&ch, &n, &[Duration::ZERO; 3]).await.unwrap_err().to_string();
        assert!(e.contains("revoked") && !e.contains("s3cret"), "{e}");
        assert_eq!(got.lock().unwrap().len(), 1, "a revoked address isn't tried again");
        assert!(i.channels("work").unwrap()[0].last_error.is_some());

        i.save_channel("work", ChannelInput { id: Some(ch.id.clone()), ..webhook("http://127.0.0.1:1/s3cret", &[]) }).unwrap();
        let e = i.test_channel("work", &ch.id).await.unwrap_err().to_string();
        assert!(e.contains("couldn't be reached") && !e.contains("s3cret"), "{e}");

        i.delete_channel("work", &ch.id).unwrap();
        assert!(i.vault.list(&i.db, "work").unwrap().is_empty(), "its secrets go with it");
    }

    #[test]
    fn addresses_and_channels_are_checked() {
        for (kind, url, ok) in [
            ("slack", "https://hooks.slack.com/x", true),
            ("slack", "http://hooks.slack.com/x", false),
            ("ntfy", "http://192.168.1.5/topic", true),
            ("webhook", "file:///etc/passwd", false),
            ("slack", "https://evil.example/hooks.slack.com", false),
            ("discord", "https://discord.com/api/webhooks/1/x", true),
            ("webhook", "http://169.254.169.254/latest/meta-data", false),
            ("webhook", "http://[fe80::1]/x", false),
            ("webhook", "http://metadata.google.internal/x", false),
            ("webhook", "http://127.0.0.1:9000/hook", true),
        ] {
            assert_eq!(check_url(kind, url).is_ok(), ok, "{kind} {url}");
        }
        let i = inbox();
        assert!(i.save_channel("work", ChannelInput { url: None, ..webhook("", &[]) }).is_err());
        assert!(i.save_channel("work", webhook("https://x.example", &["nope"])).is_err());
    }

    #[test]
    fn an_agents_words_stay_words() {
        let n = Notification {
            id: 1,
            ns: "work".into(),
            ts: String::new(),
            kind: "approval".into(),
            title: "<!channel> @everyone".into(),
            body: "``` @here [x](https://evil.example)".into(),
            agent_id: None,
            approval: None,
            read: false,
        };
        let slack = payload("slack", &n);
        assert_eq!(slack["text"], "&lt;!channel&gt; @everyone");
        assert_eq!(slack["blocks"][0]["text"]["type"], "plain_text");
        let discord = payload("discord", &n);
        assert_eq!(discord["allowed_mentions"]["parse"], serde_json::json!([]));
        assert_eq!(discord["content"].as_str().unwrap().matches("```").count(), 2);
    }

    #[tokio::test]
    async fn a_muted_agent_is_quiet_except_for_approvals() {
        let i = inbox();
        i.db.set_setting("mute.a1", &(chrono::Utc::now().timestamp() + 60).into()).unwrap();
        i.notify("work", New { kind: "agent_failed", title: "x".into(), agent_id: Some("a1"), ..Default::default() });
        assert_eq!(i.unread("work").unwrap(), 0);
        i.notify("work", New { kind: "approval", title: "x".into(), agent_id: Some("a1"), approval: Some("p"), ..Default::default() });
        assert_eq!(i.unread("work").unwrap(), 1);
        i.db.set_setting("mute.a1", &0.into()).unwrap();
        assert!(i.muted_until("a1").is_none());
    }
}
