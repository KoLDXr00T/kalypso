//! Agent memory (#129): what agents learn and keep across runs, local to KALYPSO.
//!
//! - **Scopes:** `namespace` memories are shared by every agent in the namespace; `agent`
//!   memories are private to the agent that saved them. The user sees and edits all of them.
//! - **Small at start:** a run isn't given every memory. It gets an index: a one-line abstract
//!   and an id per memory, the most relevant to its task first, capped in size. The agent recalls
//!   the full text when it needs it (`kx memory recall QUERY|ID`).
//! - **Recall:** SQLite's full-text index (FTS5, BM25 ranking), which finds exact names, paths and
//!   error codes. Semantic search with a local embedding model is the next step (#129).
//! - **Clean writes:** saving something close to a memory the agent can already see updates that
//!   memory instead of adding a near-copy (the Mem0 pattern), so the store stays short.

use serde::Serialize;
use ts_rs::TS;

use crate::error::{KalypsoError, Result};
use crate::store::Db;
use crate::vault::new_id;

pub const MAX_TEXT: usize = 2_000;
const MAX_ABSTRACT: usize = 120;
/// How alike two memories must be (shared words) for a save to update rather than add.
const SAME: f64 = 0.7;
/// The index a run starts with: at most this many entries and characters.
const INDEX_ENTRIES: usize = 30;
const INDEX_CHARS: usize = 3_000;

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct Memory {
    pub id: String,
    pub text: String,
    /// One line, for the index agents start with.
    #[serde(rename = "abstract")]
    #[ts(rename = "abstract")]
    pub summary: String,
    /// "namespace" (every agent) or "agent" (only the agent that saved it).
    pub scope: String,
    /// The owner of an agent memory.
    pub agent_id: Option<String>,
    /// "you", or the agent that saved it.
    pub source: String,
    pub created_at: String,
    pub updated_at: String,
    /// Times an agent recalled it.
    pub recalled: u32,
}

const COLS: &str =
    "m.id, m.text, m.abstract, m.scope, m.agent_id, m.source, m.created_at, COALESCE(m.updated_at, m.created_at), m.recalled";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Memory> {
    Ok(Memory {
        id: r.get(0)?,
        text: r.get(1)?,
        summary: r.get(2)?,
        scope: r.get(3)?,
        agent_id: r.get(4)?,
        source: r.get(5)?,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
        recalled: r.get::<_, i64>(8)?.max(0) as u32,
    })
}

/// Who is asking: the user sees everything; an agent sees namespace memories and its own.
#[derive(Debug, Clone, Copy)]
pub enum Viewer<'a> {
    User,
    Agent(&'a str),
}

impl Viewer<'_> {
    /// SQL condition on `m` for what this viewer may see, with its one parameter.
    fn sees(&self) -> (&'static str, String) {
        match self {
            Viewer::User => ("1 = 1 OR ?9 = ''", String::new()),
            Viewer::Agent(id) => ("(m.scope = 'namespace' OR m.agent_id = ?9)", id.to_string()),
        }
    }
}

/// One line from a memory: its first sentence or line, shortened.
pub fn abstract_of(text: &str) -> String {
    let line = text.trim().lines().next().unwrap_or_default().trim();
    let end = line.find(". ").map(|i| i + 1).unwrap_or(line.len());
    let s = &line[..end];
    if s.chars().count() > MAX_ABSTRACT {
        format!("{}…", s.chars().take(MAX_ABSTRACT - 1).collect::<String>().trim_end())
    } else {
        s.to_string()
    }
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '/'))
        .map(|w| w.trim_matches(|c: char| c == '.' || c == '-' || c == '/').to_lowercase())
        .filter(|w| w.chars().count() > 1)
        .collect()
}

/// An FTS5 query matching any of the words, each quoted so punctuation in names is literal.
fn fts_query(text: &str) -> Option<String> {
    let mut seen = std::collections::BTreeSet::new();
    let terms: Vec<String> =
        words(text).into_iter().filter(|w| seen.insert(w.clone())).take(32).map(|w| format!("\"{}\"", w.replace('"', ""))).collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" OR "))
    }
}

/// How alike two texts are: shared words over all words.
fn similarity(a: &str, b: &str) -> f64 {
    let (a, b): (std::collections::HashSet<String>, std::collections::HashSet<String>) =
        (words(a).into_iter().collect(), words(b).into_iter().collect());
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    a.intersection(&b).count() as f64 / a.union(&b).count() as f64
}

fn check_text(text: &str) -> Result<&str> {
    let text = text.trim();
    if text.is_empty() {
        return Err(KalypsoError::Invalid("the memory is empty".into()));
    }
    if text.len() > MAX_TEXT {
        return Err(KalypsoError::Invalid(format!("a memory is at most {MAX_TEXT} characters; keep it to one fact")));
    }
    Ok(text)
}

/// Every memory the viewer may see, newest first; `scope` and `agent` narrow it for the Memory page.
pub fn list(db: &Db, ns: &str, viewer: Viewer, scope: Option<&str>, agent: Option<&str>) -> Result<Vec<Memory>> {
    let (sees, me) = viewer.sees();
    db.with(|c| {
        let sql = format!(
            "SELECT {COLS} FROM memories m WHERE m.ns = ?1 AND ({sees}) AND (?2 IS NULL OR m.scope = ?2) AND (?3 IS NULL OR m.agent_id = ?3)
             ORDER BY COALESCE(m.updated_at, m.created_at) DESC, m.rowid DESC"
        )
        .replace("?9", "?4");
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map(rusqlite::params![ns, scope, agent, me], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

fn get(db: &Db, ns: &str, viewer: Viewer, id: &str) -> Result<Memory> {
    list(db, ns, viewer, None, None)?.into_iter().find(|m| m.id == id).ok_or_else(|| KalypsoError::NotFound(format!("memory {id}")))
}

/// Memories matching `query` (BM25 over text and abstract), best first; an id returns that memory.
/// Each one found counts as recalled.
pub fn recall(db: &Db, ns: &str, viewer: Viewer, query: &str, limit: usize) -> Result<Vec<Memory>> {
    let q = query.trim();
    let found = if q.starts_with("me-") && !q.contains(' ') { vec![get(db, ns, viewer, q)?] } else { search(db, ns, viewer, q, limit)? };
    if matches!(viewer, Viewer::Agent(_)) {
        db.with(|c| {
            for m in &found {
                c.execute("UPDATE memories SET recalled = recalled + 1 WHERE id = ?1", [&m.id])?;
            }
            Ok(())
        })?;
    }
    Ok(found)
}

fn search(db: &Db, ns: &str, viewer: Viewer, text: &str, limit: usize) -> Result<Vec<Memory>> {
    let Some(q) = fts_query(text) else { return Ok(vec![]) };
    let (sees, me) = viewer.sees();
    db.with(|c| {
        let sql = format!(
            "SELECT {COLS} FROM memories_fts f JOIN memories m ON m.rowid = f.rowid
              WHERE memories_fts MATCH ?1 AND m.ns = ?2 AND ({sees}) ORDER BY bm25(memories_fts, 1.0, 2.0) LIMIT ?3"
        )
        .replace("?9", "?4");
        let mut st = c.prepare(&sql)?;
        let rows = st.query_map(rusqlite::params![q, ns, limit.clamp(1, 50) as i64, me], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// What a save did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Saved {
    pub memory: Memory,
    /// It updated a memory that said nearly the same, instead of adding one.
    pub updated: bool,
}

/// Save a memory. `agent` is the agent saving it (None for the user); `private` keeps it to that
/// agent. Close to one it can already see in the same scope, it updates that one instead.
pub fn remember(db: &Db, ns: &str, agent: Option<(&str, &str)>, text: &str, about: Option<&str>, private: bool) -> Result<Saved> {
    let text = check_text(text)?;
    let summary = about.map(|a| a.trim()).filter(|a| !a.is_empty()).map(abstract_of).unwrap_or_else(|| abstract_of(text));
    let (scope, owner) = match (private, agent) {
        (true, Some((id, _))) => ("agent", Some(id)),
        (true, None) => return Err(KalypsoError::Invalid("only an agent keeps private memories".into())),
        _ => ("namespace", None),
    };
    let viewer = agent.map(|(id, _)| Viewer::Agent(id)).unwrap_or(Viewer::User);
    let source = agent.map(|(_, name)| name).unwrap_or("you");
    let close = search(db, ns, viewer, text, 5)?
        .into_iter()
        .filter(|m| m.scope == scope && m.agent_id.as_deref() == owner)
        .map(|m| (similarity(&m.text, text), m))
        .filter(|(s, _)| *s >= SAME)
        .max_by(|a, b| a.0.total_cmp(&b.0));
    if let Some((_, m)) = close {
        db.with(|c| {
            c.execute(
                "UPDATE memories SET text = ?1, abstract = ?2, updated_at = CURRENT_TIMESTAMP, source = ?3 WHERE id = ?4",
                (text, &summary, source, &m.id),
            )?;
            Ok(())
        })?;
        db.audit(Some(ns), source, "memory.update", &summary)?;
        return Ok(Saved { memory: get(db, ns, viewer, &m.id)?, updated: true });
    }
    let id = new_id("me");
    db.with(|c| {
        c.execute(
            "INSERT INTO memories (id, ns, text, source, scope, agent_id, abstract, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, CURRENT_TIMESTAMP)",
            rusqlite::params![id, ns, text, source, scope, owner, summary],
        )?;
        Ok(())
    })?;
    db.audit(Some(ns), source, "memory.add", &summary)?;
    Ok(Saved { memory: get(db, ns, viewer, &id)?, updated: false })
}

/// Change a memory's text (and its abstract, given or taken from the text).
pub fn edit(db: &Db, ns: &str, viewer: Viewer, id: &str, text: &str, about: Option<&str>, who: &str) -> Result<Memory> {
    let text = check_text(text)?;
    get(db, ns, viewer, id)?;
    let summary = about.map(|a| a.trim()).filter(|a| !a.is_empty()).map(abstract_of).unwrap_or_else(|| abstract_of(text));
    db.with(|c| {
        c.execute(
            "UPDATE memories SET text = ?1, abstract = ?2, updated_at = CURRENT_TIMESTAMP WHERE id = ?3 AND ns = ?4",
            (text, &summary, id, ns),
        )?;
        Ok(())
    })?;
    db.audit(Some(ns), who, "memory.update", &summary)?;
    get(db, ns, viewer, id)
}

pub fn forget(db: &Db, ns: &str, viewer: Viewer, id: &str, who: &str) -> Result<()> {
    let m = get(db, ns, viewer, id)?;
    db.with(|c| Ok(c.execute("DELETE FROM memories WHERE id = ?1 AND ns = ?2", (id, ns))?))?;
    db.audit(Some(ns), who, "memory.delete", &m.summary)
}

/// The index an agent starts with: (id, abstract) for the memories most relevant to `task`, then
/// the most used and most recent, within [`INDEX_ENTRIES`] and [`INDEX_CHARS`]. Also how many
/// memories it can see in all.
pub fn index(db: &Db, ns: &str, agent_id: &str, task: &str) -> Result<(Vec<(String, String)>, usize)> {
    let viewer = Viewer::Agent(agent_id);
    let all = list(db, ns, viewer, None, None)?;
    let mut picked: Vec<Memory> = search(db, ns, viewer, task, INDEX_ENTRIES)?;
    let mut rest = all.clone();
    rest.retain(|m| !picked.iter().any(|p| p.id == m.id));
    rest.sort_by(|a, b| b.recalled.cmp(&a.recalled).then_with(|| b.updated_at.cmp(&a.updated_at)));
    picked.extend(rest);
    let mut out = Vec::new();
    let mut chars = 0;
    for m in picked.into_iter().take(INDEX_ENTRIES) {
        let line = if m.summary.is_empty() { abstract_of(&m.text) } else { m.summary.clone() };
        chars += line.len() + m.id.len() + 6;
        if chars > INDEX_CHARS {
            break;
        }
        out.push((m.id, line));
    }
    Ok((out, all.len()))
}

// ---------- The memory graph (Memory page) ----------

/// Words too common to say two memories are about the same thing.
const STOP: &[&str] = &[
    "the", "and", "for", "with", "this", "that", "are", "was", "from", "into", "onto", "not", "but", "you", "your", "our", "its", "it's",
    "has", "have", "had", "use", "uses", "used", "run", "runs", "can", "will", "should", "when", "then", "than", "them", "they", "all",
    "any", "only", "one", "two", "via", "per", "out", "off", "also", "more", "most", "some", "such", "each", "after", "before", "over",
];
/// Links each memory keeps: its strongest few, so the graph stays readable.
const LINKS_PER_NODE: usize = 3;
/// How alike two memories must be to be linked (0 to 1).
const LINK_MIN: f64 = 0.12;
/// The most memories drawn, newest first.
const GRAPH_MAX: usize = 400;

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct GraphNode {
    pub id: String,
    /// "memory" or "agent".
    pub kind: String,
    /// The abstract for a memory, the name for an agent.
    pub label: String,
    /// For a memory: "namespace" or "agent".
    pub scope: Option<String>,
    /// How big to draw it: times recalled, plus one.
    pub weight: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    /// "related" (memory to memory) or "saved" (agent to the memories it saved).
    pub kind: String,
    /// 0 to 1.
    pub strength: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct MemoryGraph {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

/// Memories as a network: each linked to the few others that share the most distinctive words
/// (rarer words count more), and to the agent that saved it.
pub fn graph(db: &Db, ns: &str) -> Result<MemoryGraph> {
    let mems: Vec<Memory> = list(db, ns, Viewer::User, None, None)?.into_iter().take(GRAPH_MAX).collect();
    let agents = crate::agent::list(db, ns)?;
    let terms: Vec<std::collections::HashSet<String>> = mems
        .iter()
        .map(|m| {
            words(&format!("{} {}", m.summary, m.text))
                .into_iter()
                .filter(|w| w.chars().count() > 2 && !STOP.contains(&w.as_str()))
                .collect()
        })
        .collect();
    // Rarer words say more: weight each by how few memories use it.
    let mut df: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for t in &terms {
        for w in t {
            *df.entry(w.as_str()).or_default() += 1;
        }
    }
    let n = mems.len().max(1) as f64;
    let idf = |w: &str| (n / df.get(w).copied().unwrap_or(1) as f64).ln() + 1.0;
    let mass: Vec<f64> = terms.iter().map(|t| t.iter().map(|w| idf(w)).sum::<f64>()).collect();
    let mut best: Vec<Vec<(usize, f64)>> = vec![Vec::new(); mems.len()];
    for i in 0..mems.len() {
        for j in (i + 1)..mems.len() {
            let shared: f64 = terms[i].intersection(&terms[j]).map(|w| idf(w)).sum();
            if shared == 0.0 {
                continue;
            }
            let score = shared / (mass[i] * mass[j]).sqrt();
            if score >= LINK_MIN {
                best[i].push((j, score));
                best[j].push((i, score));
            }
        }
    }
    let mut edges = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, list) in best.iter_mut().enumerate() {
        list.sort_by(|a, b| b.1.total_cmp(&a.1));
        for &(j, score) in list.iter().take(LINKS_PER_NODE) {
            if seen.insert((i.min(j), i.max(j))) {
                edges.push(GraphEdge {
                    from: mems[i].id.clone(),
                    to: mems[j].id.clone(),
                    kind: "related".into(),
                    strength: score.min(1.0) as f32,
                });
            }
        }
    }
    let mut nodes: Vec<GraphNode> = mems
        .iter()
        .map(|m| GraphNode {
            id: m.id.clone(),
            kind: "memory".into(),
            label: if m.summary.is_empty() { abstract_of(&m.text) } else { m.summary.clone() },
            scope: Some(m.scope.clone()),
            weight: m.recalled + 1,
        })
        .collect();
    // Agents, linked to what they saved (by owner for private memories, by name otherwise).
    for a in &agents {
        let saved: Vec<&Memory> = mems.iter().filter(|m| m.agent_id.as_deref() == Some(a.id.as_str()) || m.source == a.name).collect();
        if saved.is_empty() {
            continue;
        }
        nodes.push(GraphNode { id: a.id.clone(), kind: "agent".into(), label: a.name.clone(), scope: None, weight: saved.len() as u32 });
        for m in saved {
            edges.push(GraphEdge { from: a.id.clone(), to: m.id.clone(), kind: "saved".into(), strength: 0.3 });
        }
    }
    Ok(MemoryGraph { nodes, edges })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        let db = Db::open_in_memory().unwrap();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');
                 INSERT INTO agents (id, ns, name, runtime) VALUES ('a1','work','scout','command'), ('a2','work','coder','command');",
            )?)
        })
        .unwrap();
        db
    }

    #[test]
    fn shared_memories_reach_other_agents_and_private_ones_dont() {
        let db = db();
        remember(&db, "work", Some(("a1", "scout")), "Releases go through the tag workflow in .github/workflows/release.yml.", None, false)
            .unwrap();
        remember(&db, "work", Some(("a1", "scout")), "I prefer to run the slow suite last.", None, true).unwrap();
        let coder = list(&db, "work", Viewer::Agent("a2"), None, None).unwrap();
        assert_eq!(coder.len(), 1);
        assert_eq!(coder[0].summary, "Releases go through the tag workflow in .github/workflows/release.yml.");
        assert_eq!(list(&db, "work", Viewer::Agent("a1"), None, None).unwrap().len(), 2);
        assert_eq!(list(&db, "work", Viewer::User, Some("agent"), None).unwrap().len(), 1);
        assert!(list(&db, "lab", Viewer::User, None, None).unwrap().is_empty());
        // Another agent can't open, change or forget a private one.
        let private = list(&db, "work", Viewer::User, Some("agent"), None).unwrap()[0].id.clone();
        assert!(recall(&db, "work", Viewer::Agent("a2"), &private, 5).is_err());
        assert!(forget(&db, "work", Viewer::Agent("a2"), &private, "coder").is_err());
    }

    #[test]
    fn recall_finds_exact_names_and_counts_use() {
        let db = db();
        remember(&db, "work", Some(("a1", "scout")), "The billing tests need STRIPE_TEST_KEY from the vault.", None, false).unwrap();
        remember(&db, "work", None, "Deploys happen on Fridays only.", Some("Deploy day"), false).unwrap();
        let hits = recall(&db, "work", Viewer::Agent("a2"), "where is STRIPE_TEST_KEY", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].text.contains("STRIPE_TEST_KEY"));
        assert_eq!(list(&db, "work", Viewer::User, None, None).unwrap().iter().find(|m| m.id == hits[0].id).unwrap().recalled, 1);
        let deploy = recall(&db, "work", Viewer::Agent("a2"), "deploys", 5).unwrap();
        assert_eq!(deploy[0].summary, "Deploy day", "porter stemming finds deploy from deploys");
        assert_eq!(recall(&db, "work", Viewer::Agent("a2"), &deploy[0].id, 5).unwrap()[0].id, deploy[0].id);
        assert!(recall(&db, "work", Viewer::Agent("a2"), "  ", 5).unwrap().is_empty());
    }

    #[test]
    fn saving_nearly_the_same_updates_instead_of_adding() {
        let db = db();
        let a = remember(&db, "work", Some(("a1", "scout")), "The API runs on port 8080 in development.", None, false).unwrap();
        let b = remember(&db, "work", Some(("a1", "scout")), "The API runs on port 8081 in development.", None, false).unwrap();
        assert!(b.updated);
        assert_eq!(b.memory.id, a.memory.id);
        assert!(b.memory.text.contains("8081"));
        let c = remember(&db, "work", Some(("a1", "scout")), "The frontend is built with Vite.", None, false).unwrap();
        assert!(!c.updated);
        assert_eq!(list(&db, "work", Viewer::User, None, None).unwrap().len(), 2);
        // The edit reached the search index.
        assert_eq!(recall(&db, "work", Viewer::User, "8081", 5).unwrap().len(), 1);
        assert!(recall(&db, "work", Viewer::User, "8080", 5).unwrap().is_empty());
    }

    #[test]
    fn the_start_index_is_small_and_puts_the_task_first() {
        let db = db();
        for i in 0..60 {
            remember(&db, "work", None, &format!("Fact number {i} about service-{i} and its owner team-{i}."), None, false).unwrap();
        }
        remember(&db, "work", None, "The payments service retries webhooks three times.", None, false).unwrap();
        let (idx, total) = index(&db, "work", "a1", "fix webhook retries in payments").unwrap();
        assert_eq!(total, 61);
        assert!(idx.len() <= INDEX_ENTRIES);
        assert!(idx[0].1.contains("payments service"), "{:?}", idx[0]);
        assert!(idx.iter().map(|(id, l)| id.len() + l.len() + 6).sum::<usize>() <= INDEX_CHARS);
    }

    #[test]
    fn abstracts_are_one_short_line() {
        assert_eq!(abstract_of("Use pnpm. Never npm in this repo.\nmore"), "Use pnpm.");
        assert_eq!(abstract_of(&"x".repeat(300)).chars().count(), MAX_ABSTRACT);
        assert_eq!(fts_query("a \"b\" .env/x"), Some("\"env/x\"".into()));
    }
    #[test]
    fn the_graph_links_memories_about_the_same_thing_and_their_agents() {
        let db = db();
        let a = remember(
            &db,
            "work",
            Some(("a1", "scout")),
            "Deploys go through the release workflow in .github/workflows/release.yml",
            None,
            false,
        )
        .unwrap()
        .memory;
        let b = remember(&db, "work", Some(("a1", "scout")), "The release workflow needs RELEASE_TOKEN from the vault", None, false)
            .unwrap()
            .memory;
        let c = remember(&db, "work", None, "Ana prefers short pull request descriptions", None, false).unwrap().memory;
        let g = graph(&db, "work").unwrap();
        let related: Vec<(&str, &str)> = g.edges.iter().filter(|e| e.kind == "related").map(|e| (e.from.as_str(), e.to.as_str())).collect();
        assert!(related.contains(&(a.id.as_str(), b.id.as_str())) || related.contains(&(b.id.as_str(), a.id.as_str())), "{related:?}");
        assert!(!related.iter().any(|(x, y)| *x == c.id || *y == c.id), "unrelated memories stay apart");
        let scout = g.nodes.iter().find(|n| n.kind == "agent").unwrap();
        assert_eq!((scout.label.as_str(), scout.weight), ("scout", 2));
        assert_eq!(g.edges.iter().filter(|e| e.kind == "saved").count(), 2);
        assert_eq!(g.nodes.iter().filter(|n| n.kind == "memory").count(), 3);
        assert!(graph(&db, "lab").unwrap().nodes.is_empty());
    }
}
