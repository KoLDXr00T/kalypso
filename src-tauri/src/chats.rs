//! Chats on the Ask page (#88). A chat is a stretch of the master agent's transcript: it begins
//! at `since` and runs until the next chat begins, so starting a chat never copies or moves
//! anything. Chats can be renamed, archived (hidden from the list) or deleted (with their part
//! of the transcript), and searched by title and by what was said in them.

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::new_id;

const MAX_TITLE: usize = 120;
/// How long a chat's preview (its first message) is in the list.
const PREVIEW: usize = 48;
/// Where the composer starts the list of attached files in a message (`Composer` in Conversation.tsx).
pub const ATTACHED: &str = "\n\nAttached files, in your sandbox";
/// Where the composer starts the context attached to a message (`CONTEXT` in chatStream.ts).
pub const CONTEXT: &str = "\n\nContext attached by the user:";

#[derive(Debug, Clone, Serialize, TS, PartialEq)]
#[ts(export)]
pub struct Chat {
    pub id: String,
    pub ns: String,
    /// The name you gave it; empty until renamed.
    pub title: String,
    /// The start of its first message, shown while it has no title; empty for a chat with no messages yet.
    pub preview: String,
    /// When it begins (UTC "YYYY-MM-DD HH:MM:SS", as transcript events are stamped); "" is the very start.
    pub since: String,
    pub archived: bool,
    pub created_at: String,
}

/// A chat from the browser storage chats were kept in before this table.
#[derive(Debug, Clone, Deserialize, TS)]
#[ts(export)]
pub struct ChatImport {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub since: String,
}

fn rows(db: &Db, ns: &str) -> Result<Vec<Chat>> {
    db.with(|c| {
        let mut st =
            c.prepare("SELECT id, ns, title, since, archived, created_at FROM chats WHERE ns = ?1 ORDER BY since, created_at, rowid")?;
        let rows = st
            .query_map([ns], |r| {
                Ok(Chat {
                    id: r.get(0)?,
                    ns: r.get(1)?,
                    title: r.get(2)?,
                    preview: String::new(),
                    since: r.get(3)?,
                    archived: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// The master agent's transcript lines of these kinds, as (time, text), oldest first.
fn master_lines(db: &Db, ns: &str, kinds: &str, like: Option<&str>) -> Result<Vec<(String, String)>> {
    let Some(m) = crate::agent::master::get(db, ns)? else { return Ok(vec![]) };
    db.with(|c| {
        let sql = format!(
            "SELECT e.ts, substr(e.text, 1, 400) FROM agent_events e JOIN agent_runs r ON r.id = e.run_id
             WHERE r.agent_id = ?1 AND e.kind IN ({kinds}) AND (?2 IS NULL OR e.text LIKE ?2 ESCAPE '\\') ORDER BY e.id"
        );
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map((&m.id, like), |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// Which chat a moment belongs to: the last one that began at or before it.
fn chat_at(chats: &[Chat], ts: &str) -> Option<usize> {
    chats.iter().rposition(|c| c.since.as_str() <= ts)
}

/// A message as a one-line preview: its first line, without the list of attached files.
pub fn preview_of(text: &str) -> String {
    let text = text.split(ATTACHED).next().unwrap_or_default();
    let text = text.split(CONTEXT).next().unwrap_or_default().trim();
    let line = text.lines().next().unwrap_or_default().trim();
    if line.chars().count() > PREVIEW {
        format!("{}…", line.chars().take(PREVIEW - 2).collect::<String>().trim_end())
    } else {
        line.to_string()
    }
}

/// The namespace's chats, oldest first, archived ones too. There is always at least one.
pub fn list(db: &Db, ns: &str) -> Result<Vec<Chat>> {
    let mut chats = rows(db, ns)?;
    if chats.is_empty() {
        db.with(|c| Ok(c.execute("INSERT INTO chats (id, ns, since) VALUES (?1, ?2, '')", (new_id("chat"), ns))?))?;
        chats = rows(db, ns)?;
    }
    for (ts, text) in master_lines(db, ns, "'input'", None)? {
        if let Some(i) = chat_at(&chats, &ts) {
            if chats[i].preview.is_empty() {
                chats[i].preview = preview_of(&text);
            }
        }
    }
    Ok(chats)
}

fn get(db: &Db, ns: &str, id: &str) -> Result<Chat> {
    list(db, ns)?.into_iter().find(|c| c.id == id).ok_or_else(|| KalypsoError::NotFound(format!("chat {id}")))
}

/// A new chat that begins now.
pub fn create(db: &Db, ns: &str) -> Result<Chat> {
    let id = new_id("chat");
    db.with(|c| {
        // Never before the newest chat, even if the clock went back.
        let newest: Option<String> = c.query_row("SELECT max(since) FROM chats WHERE ns = ?1", [ns], |r| r.get(0)).optional()?.flatten();
        c.execute(
            "INSERT INTO chats (id, ns, since) VALUES (?1, ?2, max(strftime('%Y-%m-%d %H:%M:%S', 'now'), coalesce(?3, '')))",
            (&id, ns, newest),
        )?;
        Ok(())
    })?;
    get(db, ns, &id)
}

pub fn rename(db: &Db, ns: &str, id: &str, title: &str) -> Result<Chat> {
    let title = title.trim();
    if title.chars().count() > MAX_TITLE {
        return Err(KalypsoError::Invalid(format!("a chat's name is at most {MAX_TITLE} characters")));
    }
    let n = db.with(|c| Ok(c.execute("UPDATE chats SET title = ?3 WHERE ns = ?1 AND id = ?2", (ns, id, title))?))?;
    if n == 0 {
        return Err(KalypsoError::NotFound(format!("chat {id}")));
    }
    get(db, ns, id)
}

pub fn archive(db: &Db, ns: &str, id: &str, archived: bool) -> Result<Chat> {
    let n = db.with(|c| Ok(c.execute("UPDATE chats SET archived = ?3 WHERE ns = ?1 AND id = ?2", (ns, id, archived))?))?;
    if n == 0 {
        return Err(KalypsoError::NotFound(format!("chat {id}")));
    }
    get(db, ns, id)
}

/// Whether this is the newest chat: the one the master agent's conversation continues in.
pub fn is_newest(db: &Db, ns: &str, id: &str) -> Result<bool> {
    Ok(rows(db, ns)?.last().is_some_and(|c| c.id == id))
}

/// Delete a chat and its part of the master agent's transcript. The newest chat can't be
/// deleted while the conversation goes on in it: start a new chat first (`ipc::chat_delete` does).
pub fn delete(db: &Db, ns: &str, id: &str) -> Result<()> {
    let chats = rows(db, ns)?;
    let i = chats.iter().position(|c| c.id == id).ok_or_else(|| KalypsoError::NotFound(format!("chat {id}")))?;
    if i == chats.len() - 1 {
        return Err(KalypsoError::Conflict("this is the current chat; start a new one before deleting it".into()));
    }
    let (since, until) = (chats[i].since.clone(), chats[i + 1].since.clone());
    let master = crate::agent::master::get(db, ns)?.map(|m| m.id);
    db.with(|c| {
        let tx = c.unchecked_transaction()?;
        if let Some(m) = &master {
            tx.execute(
                "DELETE FROM agent_events WHERE ts >= ?2 AND ts < ?3 AND run_id IN (SELECT id FROM agent_runs WHERE agent_id = ?1)",
                (m, &since, &until),
            )?;
        }
        tx.execute("DELETE FROM chats WHERE ns = ?1 AND id = ?2", (ns, id))?;
        // The next chat takes over the deleted one's start, so nothing before it goes missing.
        tx.execute("UPDATE chats SET since = ?3 WHERE ns = ?1 AND id = ?2", (ns, &chats[i + 1].id, &since))?;
        tx.commit()?;
        Ok(())
    })?;
    db.audit(Some(ns), "user", "chat.delete", id)
}

fn valid_since(s: &str) -> bool {
    let b = s.as_bytes();
    s.is_empty()
        || (b.len() == 19
            && b.iter().enumerate().all(|(i, c)| match i {
                4 | 7 => *c == b'-',
                10 => *c == b' ',
                13 | 16 => *c == b':',
                _ => c.is_ascii_digit(),
            }))
}

/// Bring in the chats this namespace kept in the browser's storage. Only once: a namespace that
/// already has chats here keeps them. Returns how many were brought in.
pub fn import(db: &Db, ns: &str, chats: &[ChatImport]) -> Result<usize> {
    let mut keep: Vec<&ChatImport> = chats.iter().filter(|c| valid_since(&c.since)).take(1000).collect();
    keep.sort_by(|a, b| a.since.cmp(&b.since));
    keep.dedup_by(|a, b| a.since == b.since);
    if keep.is_empty() {
        return Ok(0);
    }
    db.with(|c| {
        let tx = c.unchecked_transaction()?;
        let have: i64 = tx.query_row("SELECT count(*) FROM chats WHERE ns = ?1", [ns], |r| r.get(0))?;
        if have > 0 {
            return Ok(0);
        }
        for k in &keep {
            let title: String = k.title.trim().chars().take(MAX_TITLE).collect();
            tx.execute("INSERT INTO chats (id, ns, title, since) VALUES (?1, ?2, ?3, ?4)", (new_id("chat"), ns, title, &k.since))?;
        }
        tx.commit()?;
        Ok(keep.len())
    })
}

/// The ids of the chats whose name, or anything said in them, contains `query` (any case).
pub fn search(db: &Db, ns: &str, query: &str) -> Result<Vec<String>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(list(db, ns)?.into_iter().map(|c| c.id).collect());
    }
    let chats = list(db, ns)?;
    let lower = q.to_lowercase();
    let mut hit = vec![false; chats.len()];
    for (i, c) in chats.iter().enumerate() {
        hit[i] = c.title.to_lowercase().contains(&lower) || c.preview.to_lowercase().contains(&lower);
    }
    let like = format!("%{}%", q.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    for (ts, _) in master_lines(db, ns, "'input', 'text', 'result'", Some(&like))? {
        if let Some(i) = chat_at(&chats, &ts) {
            hit[i] = true;
        }
    }
    Ok(chats.into_iter().zip(hit).filter(|(_, h)| *h).map(|(c, _)| c.id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A namespace with a master agent that has one run.
    fn setup() -> (Db, String) {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
        let m = crate::agent::create(
            &db,
            "work",
            crate::agent::NewAgent {
                name: "kalypso".into(),
                role: None,
                runtime: "command".into(),
                model: None,
                sandbox_id: None,
                command: Some("true".into()),
                max_turns: None,
                restart: None,
                max_restarts: None,
                repo: None,
                repo_account: None,
                effort: None,
            },
        )
        .unwrap();
        db.with(|c| Ok(c.execute("UPDATE agents SET master = 1 WHERE id = ?1", [&m.id])?)).unwrap();
        let run = crate::agent::begin_run(&db, "work", &m.id, 1).unwrap();
        (db, run)
    }

    fn say(db: &Db, run: &str, ts: &str, kind: &str, text: &str) {
        db.with(|c| Ok(c.execute("INSERT INTO agent_events (run_id, ts, kind, text) VALUES (?1, ?2, ?3, ?4)", (run, ts, kind, text))?))
            .unwrap();
    }

    fn at(db: &Db, since: &str) -> String {
        let id = new_id("chat");
        db.with(|c| Ok(c.execute("INSERT INTO chats (id, ns, since) VALUES (?1, 'work', ?2)", (&id, since))?)).unwrap();
        id
    }

    #[test]
    fn there_is_always_a_chat_and_new_ones_begin_now() {
        let (db, _) = setup();
        let first = list(&db, "work").unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].since, "");
        assert_eq!(list(&db, "work").unwrap(), first, "listing again doesn't add another");
        let next = create(&db, "work").unwrap();
        assert!(valid_since(&next.since) && !next.since.is_empty());
        assert_eq!(list(&db, "work").unwrap().last().unwrap().id, next.id);
    }

    #[test]
    fn previews_leave_out_attached_context() {
        let msg = format!("Why does this fail?{CONTEXT}\n<context kind=\"terminal\" label=\"box\">\nerror\n</context>");
        assert_eq!(preview_of(&msg), "Why does this fail?");
    }

    #[test]
    fn previews_rename_and_archive() {
        let (db, run) = setup();
        let a = at(&db, "");
        let b = at(&db, "2026-11-20 10:00:00");
        say(&db, &run, "2026-11-19 09:00:00", "input", "Fix the flaky login test\n\nmore");
        say(&db, &run, "2026-11-20 10:00:05", "input", &format!("Look at this{ATTACHED} (read them…):\n- /work/attachments/x.png"));
        let chats = list(&db, "work").unwrap();
        assert_eq!(chats[0].preview, "Fix the flaky login test");
        assert_eq!(chats[1].preview, "Look at this");
        assert_eq!(rename(&db, "work", &a, "  Login  ").unwrap().title, "Login");
        assert!(rename(&db, "work", &a, &"x".repeat(200)).is_err());
        assert!(archive(&db, "work", &b, true).unwrap().archived);
        assert!(!archive(&db, "work", &b, false).unwrap().archived);
        assert!(matches!(rename(&db, "other", &a, "x"), Err(KalypsoError::NotFound(_))), "another namespace's chat isn't reachable");
        assert_eq!(preview_of(&"word ".repeat(30)).chars().count(), PREVIEW - 1);
    }

    #[test]
    fn search_finds_titles_and_what_was_said() {
        let (db, run) = setup();
        let a = at(&db, "");
        let b = at(&db, "2026-11-20 10:00:00");
        say(&db, &run, "2026-11-19 09:00:00", "input", "Fix the login test");
        say(&db, &run, "2026-11-19 09:00:09", "text", "The redirect raced the check: 100% now");
        say(&db, &run, "2026-11-20 10:00:05", "input", "Write the release notes");
        rename(&db, "work", &b, "Release").unwrap();
        assert_eq!(search(&db, "work", "REDIRECT").unwrap(), std::slice::from_ref(&a));
        assert_eq!(search(&db, "work", "release").unwrap(), std::slice::from_ref(&b));
        assert_eq!(search(&db, "work", "100%").unwrap(), std::slice::from_ref(&a), "% is matched literally");
        assert!(search(&db, "work", "1_0").unwrap().is_empty(), "_ is matched literally");
        assert_eq!(search(&db, "work", " ").unwrap().len(), 2);
    }

    #[test]
    fn deleting_removes_its_part_of_the_transcript() {
        let (db, run) = setup();
        let a = at(&db, "");
        let b = at(&db, "2026-11-20 10:00:00");
        let c = at(&db, "2026-11-21 10:00:00");
        say(&db, &run, "2026-11-19 09:00:00", "input", "first");
        say(&db, &run, "2026-11-20 10:00:05", "input", "second");
        say(&db, &run, "2026-11-21 10:00:05", "input", "third");
        assert!(matches!(delete(&db, "work", &c), Err(KalypsoError::Conflict(_))), "the current chat stays");
        assert!(is_newest(&db, "work", &c).unwrap() && !is_newest(&db, "work", &b).unwrap());
        delete(&db, "work", &b).unwrap();
        let left: Vec<String> = db
            .with(|x| {
                Ok(x.prepare("SELECT text FROM agent_events ORDER BY id")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        assert_eq!(left, ["first", "third"]);
        let chats = list(&db, "work").unwrap();
        assert_eq!(chats.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [a.as_str(), c.as_str()]);
        assert_eq!(chats[1].since, "2026-11-20 10:00:00", "the next chat takes over its start");
        // The first chat: the next one then starts at the very beginning.
        delete(&db, "work", &a).unwrap();
        let chats = list(&db, "work").unwrap();
        assert_eq!((chats.len(), chats[0].since.as_str(), chats[0].preview.as_str()), (1, "", "third"));
    }

    #[test]
    fn browser_chats_are_imported_once() {
        let (db, _) = setup();
        let old = |title: &str, since: &str| ChatImport { title: title.into(), since: since.into() };
        let n = import(
            &db,
            "work",
            &[old("", ""), old("Later", "2026-11-20 10:00:00"), old("bad", "yesterday"), old("dup", "2026-11-20 10:00:00")],
        )
        .unwrap();
        assert_eq!(n, 2);
        let chats = list(&db, "work").unwrap();
        assert_eq!(
            chats.iter().map(|c| (c.title.as_str(), c.since.as_str())).collect::<Vec<_>>(),
            [("", ""), ("Later", "2026-11-20 10:00:00")]
        );
        assert_eq!(import(&db, "work", &[old("again", "")]).unwrap(), 0, "only once");
        assert_eq!(list(&db, "work").unwrap().len(), 2);
    }
}
