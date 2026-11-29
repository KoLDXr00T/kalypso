//! Agent sessions (#128): an agent's conversation, owned by KALYPSO instead of the sandbox it
//! ran in, in one provider-neutral message format.
//!
//! An agent has sessions; the open one (no `closed_at`) is its current conversation. Runners
//! load it over the gateway when they start and append each turn as it happens, so recreating
//! the sandbox, moving the agent or switching its model keeps the context. Each runtime adapts
//! the neutral messages to its own API on the way in and out (`runner/agent-sdk/session.mjs`).
//!
//! A `checkpoint` message is a compaction summary (#127): it stands for every message up to its
//! `covers` sequence number, so a resume starts from the last summary, not the whole history.
//! The full history stays here; only the prompt is compacted.
//!
//! Sessions are not transcripts: retention (#130) never prunes them. They go when their agent does.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::new_id;

/// One message's text is kept up to this many characters; runners clip tool output well before.
const MAX_TEXT: usize = 200_000;
/// Messages per append.
const MAX_BATCH: usize = 500;
/// A view (what a runner loads) holds at most this many messages after the last checkpoint.
const MAX_VIEW: usize = 4000;
pub const ROLES: &[&str] = &["user", "assistant", "tool", "checkpoint"];

/// A tool call an assistant message made.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub input: serde_json::Value,
}

/// One message in the neutral format. OpenAI's and Anthropic's shapes both map onto it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Position in the session, from 1. Given by the runner so a retried append is harmless.
    #[serde(default)]
    pub seq: i64,
    /// user, assistant, tool or checkpoint.
    pub role: String,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// For a tool result: the call it answers and the tool's name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_error: bool,
    /// For a checkpoint: the last sequence number its summary stands for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covers: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub input_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub output_tokens: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What a runner loads when it starts: the session and the messages to carry on from.
#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub session: String,
    /// The sequence number the next message gets.
    pub next_seq: i64,
    /// The runtime's own session id, when the last runtime that wrote to it left one.
    pub native_runtime: String,
    pub native_id: String,
    /// The latest checkpoint (if any), then every message after what it covers.
    pub messages: Vec<Message>,
    /// True when older messages were left out of `messages` to keep it bounded.
    pub truncated: bool,
}

/// A runner's append: new messages, and what it knows about the session now.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Append {
    pub session: String,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub native_runtime: Option<String>,
    #[serde(default)]
    pub native_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub context_window: Option<u64>,
}

/// An agent's current session, for the agent page.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct AgentSession {
    pub id: String,
    /// The agent whose session this one continued from, if it was a hand-off.
    pub continued_from: Option<String>,
    pub messages: u32,
    /// Compaction summaries in it (#127).
    pub checkpoints: u32,
    pub model: String,
    /// Tokens in the model's context at the last turn, and the model's window (0: unknown).
    #[ts(type = "number")]
    pub context_tokens: u64,
    #[ts(type = "number")]
    pub context_window: u64,
    pub created_at: String,
    pub updated_at: String,
}

fn clip(s: &str) -> String {
    if s.len() <= MAX_TEXT {
        return s.to_string();
    }
    let mut end = MAX_TEXT;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n… ({} more characters not kept)", &s[..end], s.len() - end)
}

/// The agent's open session, creating one if it has none.
pub fn current(db: &Db, ns: &str, agent_id: &str) -> Result<String> {
    super::get(db, ns, agent_id)?;
    db.with(|c| {
        let open: Option<String> = c
            .query_row(
                "SELECT id FROM agent_sessions WHERE agent_id = ?1 AND closed_at IS NULL ORDER BY created_at DESC, rowid DESC LIMIT 1",
                [agent_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = open {
            return Ok(id);
        }
        let id = new_id("ses");
        c.execute("INSERT INTO agent_sessions (id, agent_id, ns) VALUES (?1, ?2, ?3)", (&id, agent_id, ns))?;
        Ok(id)
    })
}

fn session_of(db: &Db, ns: &str, agent_id: &str, session: &str) -> Result<()> {
    let owner: Option<(String, String)> = db.with(|c| {
        Ok(c.query_row("SELECT agent_id, ns FROM agent_sessions WHERE id = ?1", [session], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    })?;
    match owner {
        Some((a, n)) if a == agent_id && n == ns => Ok(()),
        _ => Err(KalypsoError::NotFound(format!("session {session} of this agent"))),
    }
}

fn message_row(r: &rusqlite::Row) -> rusqlite::Result<Message> {
    let calls: Option<String> = r.get(3)?;
    Ok(Message {
        seq: r.get(0)?,
        role: r.get(1)?,
        text: r.get(2)?,
        tool_calls: calls.and_then(|s| serde_json::from_str(&s).ok()),
        tool_call_id: r.get(4)?,
        name: r.get(5)?,
        is_error: r.get(6)?,
        covers: r.get(7)?,
        model: r.get(8)?,
        input_tokens: r.get::<_, i64>(9)?.max(0) as u64,
        output_tokens: r.get::<_, i64>(10)?.max(0) as u64,
    })
}

const MSG_COLS: &str = "seq, role, text, tool_calls, tool_call_id, name, is_error, covers, model, input_tokens, output_tokens";

/// A session's messages as a runner resumes them: the latest checkpoint, then what follows it.
fn messages_of(db: &Db, session: &str) -> Result<(Vec<Message>, bool)> {
    db.with(|c| {
        let checkpoint = c
            .query_row(
                &format!("SELECT {MSG_COLS} FROM agent_messages WHERE session_id = ?1 AND role = 'checkpoint' ORDER BY seq DESC LIMIT 1"),
                [session],
                message_row,
            )
            .optional()?;
        let from = checkpoint.as_ref().and_then(|m| m.covers).unwrap_or(0);
        let mut st = c.prepare(&format!(
            "SELECT {MSG_COLS} FROM agent_messages WHERE session_id = ?1 AND seq > ?2 AND role != 'checkpoint' ORDER BY seq DESC LIMIT ?3"
        ))?;
        let mut rest = st.query_map((session, from, MAX_VIEW as i64 + 1), message_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let truncated = rest.len() > MAX_VIEW;
        rest.truncate(MAX_VIEW);
        rest.reverse();
        Ok((checkpoint.into_iter().chain(rest).collect(), truncated))
    })
}

/// What the agent's runner carries on from.
pub fn view(db: &Db, ns: &str, agent_id: &str) -> Result<View> {
    let session = current(db, ns, agent_id)?;
    let (native_runtime, native_id, last): (String, String, i64) = db.with(|c| {
        Ok(c.query_row(
            "SELECT native_runtime, native_id, (SELECT COALESCE(MAX(seq), 0) FROM agent_messages WHERE session_id = s.id)
             FROM agent_sessions s WHERE id = ?1",
            [&session],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?)
    })?;
    let (messages, truncated) = messages_of(db, &session)?;
    Ok(View { session, next_seq: last + 1, native_runtime, native_id, messages, truncated })
}

fn check_message(m: &Message) -> Result<()> {
    if !ROLES.contains(&m.role.as_str()) {
        return Err(KalypsoError::Invalid(format!("unknown message role {}", m.role)));
    }
    if m.seq < 1 {
        return Err(KalypsoError::Invalid("message sequence numbers start at 1".into()));
    }
    if m.role == "checkpoint" && !m.covers.is_some_and(|c| c >= 0 && c < m.seq) {
        return Err(KalypsoError::Invalid("a checkpoint covers messages before it".into()));
    }
    Ok(())
}

/// Add a runner's turns to the session. A message whose `seq` is already there is skipped, so a
/// retried append doesn't duplicate anything. Returns the next sequence number.
pub fn append(db: &Db, ns: &str, agent_id: &str, a: &Append) -> Result<i64> {
    super::get(db, ns, agent_id)?;
    session_of(db, ns, agent_id, &a.session)?;
    if a.messages.len() > MAX_BATCH {
        return Err(KalypsoError::Invalid(format!("at most {MAX_BATCH} messages at a time")));
    }
    for m in &a.messages {
        check_message(m)?;
    }
    db.with(|c| {
        let tx = c.unchecked_transaction()?;
        for m in &a.messages {
            let calls = m.tool_calls.as_ref().map(|t| serde_json::to_string(t).unwrap_or_default());
            tx.execute(
                "INSERT OR IGNORE INTO agent_messages
                   (session_id, seq, role, text, tool_calls, tool_call_id, name, is_error, covers, model, input_tokens, output_tokens)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                rusqlite::params![
                    a.session,
                    m.seq,
                    m.role,
                    clip(&m.text),
                    calls,
                    m.tool_call_id,
                    m.name,
                    m.is_error,
                    m.covers,
                    m.model,
                    m.input_tokens as i64,
                    m.output_tokens as i64
                ],
            )?;
        }
        tx.execute(
            "UPDATE agent_sessions SET updated_at = CURRENT_TIMESTAMP,
               native_runtime = COALESCE(?2, native_runtime), native_id = COALESCE(?3, native_id), model = COALESCE(?4, model),
               context_tokens = COALESCE(?5, context_tokens), context_window = COALESCE(?6, context_window)
             WHERE id = ?1",
            rusqlite::params![
                a.session,
                a.native_runtime,
                a.native_id,
                a.model,
                a.context_tokens.map(|n| n as i64),
                a.context_window.map(|n| n as i64)
            ],
        )?;
        let next: i64 =
            tx.query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM agent_messages WHERE session_id = ?1", [&a.session], |r| r.get(0))?;
        tx.commit()?;
        Ok(next)
    })
}

fn close_open(db: &Db, agent_id: &str) -> Result<()> {
    db.with(|c| {
        c.execute("UPDATE agent_sessions SET closed_at = CURRENT_TIMESTAMP WHERE agent_id = ?1 AND closed_at IS NULL", [agent_id])?;
        Ok(())
    })
}

/// Start the agent on an empty session; the old one stays stored.
pub fn start_new(db: &Db, ns: &str, agent_id: &str) -> Result<String> {
    super::get(db, ns, agent_id)?;
    close_open(db, agent_id)?;
    current(db, ns, agent_id)
}

/// Hand-off: start the agent on a new session that carries on from another agent's current one
/// (its latest summary and what follows it), whatever model either of them uses.
pub fn continue_from(db: &Db, ns: &str, agent_id: &str, from_agent: &str) -> Result<String> {
    if agent_id == from_agent {
        return Err(KalypsoError::Invalid("an agent can't continue from itself; start a new session instead".into()));
    }
    let from = super::get(db, ns, from_agent)?;
    let source = view(db, ns, &from.id)?;
    if source.messages.is_empty() {
        return Err(KalypsoError::Invalid(format!("{} has no conversation to continue from yet", from.name)));
    }
    let id = start_new(db, ns, agent_id)?;
    db.with(|c| {
        c.execute("UPDATE agent_sessions SET parent_id = ?2 WHERE id = ?1", (&id, &source.session))?;
        Ok(())
    })?;
    // Renumbered from 1; a checkpoint keeps its summary and covers nothing before it here.
    let messages = source
        .messages
        .into_iter()
        .enumerate()
        .map(|(i, mut m)| {
            m.seq = i as i64 + 1;
            if m.role == "checkpoint" {
                m.covers = Some(0);
            }
            m
        })
        .collect::<Vec<_>>();
    for chunk in messages.chunks(MAX_BATCH) {
        append(db, ns, agent_id, &Append { session: id.clone(), messages: chunk.to_vec(), ..Default::default() })?;
    }
    db.audit(Some(ns), "user", "agent.session.continue", &from.name)?;
    Ok(id)
}

/// The agent's current session, if it has one, for the agent page.
pub fn info(db: &Db, ns: &str, agent_id: &str) -> Result<Option<AgentSession>> {
    super::get(db, ns, agent_id)?;
    db.with(|c| {
        Ok(c.query_row(
            "SELECT s.id, (SELECT a.name FROM agent_sessions p JOIN agents a ON a.id = p.agent_id WHERE p.id = s.parent_id),
               (SELECT count(*) FROM agent_messages WHERE session_id = s.id AND role != 'checkpoint'),
               (SELECT count(*) FROM agent_messages WHERE session_id = s.id AND role = 'checkpoint'),
               s.model, s.context_tokens, s.context_window, s.created_at, s.updated_at
             FROM agent_sessions s WHERE s.agent_id = ?1 AND s.closed_at IS NULL ORDER BY s.created_at DESC, s.rowid DESC LIMIT 1",
            [agent_id],
            |r| {
                Ok(AgentSession {
                    id: r.get(0)?,
                    continued_from: r.get(1)?,
                    messages: r.get(2)?,
                    checkpoints: r.get(3)?,
                    model: r.get(4)?,
                    context_tokens: r.get::<_, i64>(5)?.max(0) as u64,
                    context_window: r.get::<_, i64>(6)?.max(0) as u64,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            },
        )
        .optional()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{self, NewAgent};

    fn new_agent(name: &str, model: &str, runtime: &str) -> NewAgent {
        NewAgent {
            name: name.into(),
            role: None,
            runtime: runtime.into(),
            model: Some(model.into()),
            sandbox_id: None,
            command: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
            max_turns: None,
        }
    }

    fn setup_agent(db: &Db) -> String {
        agent::create(db, "work", new_agent("claude", "claude-haiku-5-5", "claude-sdk")).unwrap().id
    }

    fn setup() -> (Db, String, String) {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('work', 'work')", [])?)).unwrap();
        let a = setup_agent(&db);
        let b = agent::create(&db, "work", new_agent("local", "ollama/llama3.1", "openai-compat")).unwrap().id;
        (db, a, b)
    }

    fn msg(seq: i64, role: &str, text: &str) -> Message {
        Message {
            seq,
            role: role.into(),
            text: text.into(),
            tool_calls: None,
            tool_call_id: None,
            name: None,
            is_error: false,
            covers: None,
            model: String::new(),
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    #[test]
    fn turns_are_appended_once_and_loaded_back() {
        let (db, a, _) = setup();
        let v = view(&db, "work", &a).unwrap();
        assert_eq!((v.next_seq, v.messages.len()), (1, 0));
        let mut call = msg(2, "assistant", "Looking.");
        call.tool_calls = Some(vec![ToolCall { id: "c1".into(), name: "bash".into(), input: serde_json::json!({ "command": "ls" }) }]);
        let mut out = msg(3, "tool", "a.txt");
        out.tool_call_id = Some("c1".into());
        let batch = Append {
            session: v.session.clone(),
            messages: vec![msg(1, "user", "list the files"), call.clone(), out],
            native_runtime: Some("claude-sdk".into()),
            native_id: Some("sdk-1".into()),
            context_tokens: Some(1200),
            context_window: Some(200_000),
            ..Default::default()
        };
        assert_eq!(append(&db, "work", &a, &batch).unwrap(), 4);
        // A retry of the same batch changes nothing.
        assert_eq!(append(&db, "work", &a, &batch).unwrap(), 4);
        let v = view(&db, "work", &a).unwrap();
        assert_eq!(v.messages.len(), 3);
        assert_eq!(v.messages[1], call);
        assert_eq!((v.native_runtime.as_str(), v.native_id.as_str(), v.next_seq), ("claude-sdk", "sdk-1", 4));
        let i = info(&db, "work", &a).unwrap().unwrap();
        assert_eq!((i.messages, i.context_tokens, i.context_window), (3, 1200, 200_000));
    }

    #[test]
    fn a_checkpoint_replaces_what_it_covers() {
        let (db, a, _) = setup();
        let s = current(&db, "work", &a).unwrap();
        let mut msgs: Vec<Message> = (1..=6).map(|i| msg(i, if i % 2 == 1 { "user" } else { "assistant" }, &format!("m{i}"))).collect();
        let mut cp = msg(7, "checkpoint", "Summary of m1 to m4");
        cp.covers = Some(4);
        msgs.push(cp);
        msgs.push(msg(8, "user", "m8"));
        append(&db, "work", &a, &Append { session: s, messages: msgs, ..Default::default() }).unwrap();
        let v = view(&db, "work", &a).unwrap();
        let texts: Vec<&str> = v.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["Summary of m1 to m4", "m5", "m6", "m8"]);
        let i = info(&db, "work", &a).unwrap().unwrap();
        assert_eq!((i.messages, i.checkpoints), (7, 1));
    }

    #[test]
    fn bad_messages_and_foreign_sessions_are_refused() {
        let (db, a, b) = setup();
        let s = current(&db, "work", &a).unwrap();
        let bad = |m: Message| append(&db, "work", &a, &Append { session: s.clone(), messages: vec![m], ..Default::default() }).is_err();
        assert!(bad(msg(1, "system", "x")));
        assert!(bad(msg(0, "user", "x")));
        assert!(bad(msg(3, "checkpoint", "no covers")));
        // Agent b can't write into a's session.
        assert!(append(&db, "work", &b, &Append { session: s.clone(), messages: vec![msg(1, "user", "x")], ..Default::default() }).is_err());
        assert!(view(&db, "personal", &a).is_err());
    }

    #[test]
    fn a_new_session_starts_empty_and_a_hand_off_carries_the_context() {
        let (db, a, b) = setup();
        let s = current(&db, "work", &a).unwrap();
        let mut cp = msg(3, "checkpoint", "Goal: fix the build.");
        cp.covers = Some(2);
        let msgs = vec![msg(1, "user", "fix the build"), msg(2, "assistant", "on it"), cp, msg(4, "user", "and the tests")];
        append(&db, "work", &a, &Append { session: s.clone(), messages: msgs, ..Default::default() }).unwrap();

        // b (another model, another runtime) continues from a's summary.
        assert!(continue_from(&db, "work", &b, &b).is_err());
        let nb = continue_from(&db, "work", &b, &a).unwrap();
        let v = view(&db, "work", &b).unwrap();
        assert_eq!(v.session, nb);
        let texts: Vec<&str> = v.messages.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["Goal: fix the build.", "and the tests"]);
        assert_eq!(v.next_seq, 3);
        assert_eq!(info(&db, "work", &b).unwrap().unwrap().continued_from.as_deref(), Some("claude"));

        // a starts afresh; its old session is kept, not deleted.
        let fresh = start_new(&db, "work", &a).unwrap();
        assert_ne!(fresh, s);
        assert!(view(&db, "work", &a).unwrap().messages.is_empty());
        let kept: i64 =
            db.with(|c| Ok(c.query_row("SELECT count(*) FROM agent_messages WHERE session_id = ?1", [&s], |r| r.get(0))?)).unwrap();
        assert_eq!(kept, 4);
    }

    #[test]
    fn sessions_outlive_transcript_retention_and_go_with_their_agent() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("kalypso.db")).unwrap();
        db.with(|c| Ok(c.execute("INSERT INTO namespaces (id, name) VALUES ('work', 'work')", [])?)).unwrap();
        let a = setup_agent(&db);
        let s = current(&db, "work", &a).unwrap();
        append(&db, "work", &a, &Append { session: s, messages: vec![msg(1, "user", "remember me")], ..Default::default() }).unwrap();
        db.with(|c| {
            c.execute(
                "INSERT INTO agent_runs (id, agent_id, ns, attempt, ended_at) VALUES ('old', ?1, 'work', 1, datetime('now', '-400 days'))",
                [&a],
            )?;
            c.execute("INSERT INTO agent_events (run_id, kind, text) VALUES ('old', 'text', 'old')", [])?;
            // An old session is not a transcript either.
            c.execute(
                "UPDATE agent_sessions SET created_at = datetime('now', '-400 days'), updated_at = datetime('now', '-400 days')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.prune().unwrap().runs, 1);
        let count = |sql: &str| db.with(|c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?)).unwrap();
        assert_eq!(count("SELECT count(*) FROM agent_messages"), 1);
        assert_eq!(view(&db, "work", &a).unwrap().messages[0].text, "remember me");
        agent::delete(&db, "work", &a).unwrap();
        assert_eq!(count("SELECT count(*) FROM agent_sessions"), 0);
        assert_eq!(count("SELECT count(*) FROM agent_messages"), 0);
    }
}
