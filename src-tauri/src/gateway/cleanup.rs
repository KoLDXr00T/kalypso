//! Tool output cleanup (#131 §2): fewer tokens for the same information, for every runtime.
//!
//! The gateway tidies **tool results only** in each model request, never the system prompt, tool
//! definitions or anything a person wrote. Every rule is deterministic, so the same output always
//! becomes the same bytes and cached prefixes survive from one request to the next. Results of
//! tools that read files are left exactly as they are, so code never changes.
//!
//! Rules, each of which can be turned off per namespace (setting `cleanup.<ns>`):
//! - `ansi`: colour and cursor codes.
//! - `redraw`: progress bars and spinners that redraw a line with a bare carriage return keep
//!   only what the line finally said (`\r\n` line endings are untouched).
//! - `repeats`: six or more identical non-blank lines in a row become one, with a count.
//! - `blobs`: base64 runs of 1,000+ characters become a placeholder with their size.
//! - `cap`: an output over 40,000 characters keeps its first and last 15,000, with a note.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const RULES: &[&str] = &["ansi", "redraw", "repeats", "blobs", "cap"];
const REPEAT_MIN: usize = 6;
const BLOB_MIN: usize = 1_000;
const CAP: usize = 40_000;
const KEEP: usize = 15_000;

/// Tools whose results are file contents: never changed.
fn reads_files(tool: &str) -> bool {
    matches!(tool.to_ascii_lowercase().as_str(), "read" | "read_file" | "view" | "notebookread" | "file_read")
}

/// The rules a namespace has turned off (setting `cleanup.<ns>`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CleanupSettings {
    #[serde(default)]
    pub off: Vec<String>,
}

impl CleanupSettings {
    fn on(&self, rule: &str) -> bool {
        !self.off.iter().any(|r| r == rule)
    }
}

/// Characters removed per rule, for Analytics.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Saved(pub Vec<(&'static str, usize)>);

impl Saved {
    fn add(&mut self, rule: &'static str, n: usize) {
        if n == 0 {
            return;
        }
        match self.0.iter_mut().find(|(r, _)| *r == rule) {
            Some((_, c)) => *c += n,
            None => self.0.push((rule, n)),
        }
    }
    pub fn total(&self) -> usize {
        self.0.iter().map(|(_, n)| n).sum()
    }
}

// ---------- The rules ----------

/// Remove ANSI escape sequences: CSI (`ESC [ … final`), OSC (`ESC ] … BEL|ESC \`) and two-byte ones.
pub fn strip_ansi(s: &str) -> String {
    if !s.contains('\u{1b}') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match it.peek() {
            Some('[') => {
                it.next();
                for c in it.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                it.next();
                while let Some(c) = it.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && it.peek() == Some(&'\\') {
                        it.next();
                        break;
                    }
                }
            }
            Some(_) => {
                it.next();
            }
            None => {}
        }
    }
    out
}

/// Keep what each line finally showed: text after the last bare `\r` (not part of `\r\n`).
pub fn redraws(s: &str) -> String {
    if !s.contains('\r') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let (body, crlf) = match line.strip_suffix('\r') {
            Some(b) => (b, true),
            None => (line, false),
        };
        // A redrawn line: keep the last non-empty frame.
        let last = body.rsplit('\r').find(|f| !f.is_empty()).unwrap_or("");
        out.push_str(if body.contains('\r') { last } else { body });
        if crlf {
            out.push('\r');
        }
    }
    out
}

/// Collapse runs of identical non-blank lines.
pub fn repeats(s: &str) -> String {
    let lines: Vec<&str> = s.split('\n').collect();
    if lines.len() < REPEAT_MIN {
        return s.to_string();
    }
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut i = 0;
    while i < lines.len() {
        let mut j = i + 1;
        while j < lines.len() && lines[j] == lines[i] {
            j += 1;
        }
        let n = j - i;
        if n >= REPEAT_MIN && !lines[i].trim().is_empty() {
            out.push(lines[i].to_string());
            out.push(format!("(the line above repeated {} more times)", n - 1));
        } else {
            out.extend(lines[i..j].iter().map(|l| l.to_string()));
        }
        i = j;
    }
    out.join("\n")
}

fn b64(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_')
}

/// Replace long base64 runs with a placeholder.
pub fn blobs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.len() >= BLOB_MIN && run.chars().any(|c| c.is_ascii_digit()) && run.chars().any(|c| c.is_ascii_uppercase()) {
            out.push_str(&format!("[base64 data, {} KB]", (run.len() * 3 / 4).div_ceil(1024)));
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in s.chars() {
        if b64(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// Keep the head and tail of a very long output, saying what was left out.
pub fn cap(s: &str) -> String {
    if s.len() <= CAP {
        return s.to_string();
    }
    let mut head = KEEP;
    while !s.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = s.len() - KEEP;
    while !s.is_char_boundary(tail) {
        tail += 1;
    }
    let cut = &s[head..tail];
    format!("{}\n… [{} characters, {} lines left out] …\n{}", &s[..head], cut.len(), cut.matches('\n').count(), &s[tail..])
}

/// A rule's name and what it does to an output.
type Step = (&'static str, fn(&str) -> String);

/// Tidy one tool result; `tool` is the tool's name.
pub fn clean(text: &str, tool: &str, settings: &CleanupSettings, saved: &mut Saved) -> String {
    if reads_files(tool) {
        return text.to_string();
    }
    let mut s = text.to_string();
    let steps: [Step; 5] = [("ansi", strip_ansi), ("redraw", redraws), ("repeats", repeats), ("blobs", blobs), ("cap", cap)];
    for (rule, f) in steps {
        if settings.on(rule) {
            let next = f(&s);
            saved.add(rule, s.len().saturating_sub(next.len()));
            s = next;
        }
    }
    s
}

// ---------- Settings and savings ----------

fn key(ns: &str) -> String {
    format!("cleanup.{ns}")
}

/// A namespace's cleanup settings; all rules on unless turned off.
pub fn settings(db: &crate::store::Db, ns: &str) -> CleanupSettings {
    db.setting(&key(ns)).ok().flatten().and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
}

pub fn set_settings(db: &crate::store::Db, ns: &str, s: &CleanupSettings) -> crate::error::Result<()> {
    if let Some(bad) = s.off.iter().find(|r| !RULES.contains(&r.as_str())) {
        return Err(crate::error::KalypsoError::Invalid(format!("unknown cleanup rule {bad}")));
    }
    db.set_setting(&key(ns), &serde_json::to_value(s).unwrap_or_default())
}

/// Add what one request saved to today's totals.
pub fn record(db: &crate::store::Db, ns: &str, saved: &Saved) {
    let res = db.with(|c| {
        for (rule, n) in &saved.0 {
            c.execute(
                "INSERT INTO cleanup_savings (ns, day, rule, chars) VALUES (?1, date('now'), ?2, ?3)
                 ON CONFLICT (ns, day, rule) DO UPDATE SET chars = chars + excluded.chars",
                rusqlite::params![ns, rule, *n as i64],
            )?;
        }
        Ok(())
    });
    if let Err(e) = res {
        tracing::warn!(error = %e, "could not record cleanup savings");
    }
}

/// The cleanup settings and what each rule saved over the last `days` days, in tokens.
#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CleanupReport {
    pub off: Vec<String>,
    pub days: u32,
    /// (rule, tokens saved), every rule listed.
    #[ts(type = "Array<[string, number]>")]
    pub saved: Vec<(String, u64)>,
}

pub fn report(db: &crate::store::Db, ns: &str, days: u32) -> crate::error::Result<CleanupReport> {
    let rows: Vec<(String, i64)> = db.with(|c| {
        let mut st = c.prepare("SELECT rule, SUM(chars) FROM cleanup_savings WHERE ns = ?1 AND day >= date('now', ?2) GROUP BY rule")?;
        let rows = st
            .query_map(rusqlite::params![ns, format!("-{days} days")], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let saved = RULES
        .iter()
        .map(|r| (r.to_string(), rows.iter().find(|(x, _)| x == r).map(|(_, n)| (*n).max(0) as u64 / 4).unwrap_or(0)))
        .collect();
    Ok(CleanupReport { off: settings(db, ns).off, days, saved })
}

// ---------- Requests ----------

/// Tidy the tool results in a model request (Anthropic Messages or OpenAI Chat Completions).
/// Returns what it saved; the request is changed in place only where something was removed.
pub fn clean_request(json: &mut Value, settings: &CleanupSettings) -> Saved {
    let mut saved = Saved::default();
    if RULES.iter().all(|r| !settings.on(r)) {
        return saved;
    }
    // The Responses API calls them `input`.
    let key = if json.get("messages").is_some() { "messages" } else { "input" };
    let Some(messages) = json.get_mut(key).and_then(|m| m.as_array_mut()) else { return saved };
    // Tool names by call id, from the assistant turns.
    let mut names = std::collections::HashMap::new();
    for m in messages.iter() {
        if m.get("type").and_then(|t| t.as_str()) == Some("function_call") {
            if let (Some(id), Some(n)) = (m.get("call_id").and_then(|v| v.as_str()), m.get("name").and_then(|v| v.as_str())) {
                names.insert(id.to_string(), n.to_string());
            }
        }
        for b in m.get("content").and_then(|c| c.as_array()).into_iter().flatten() {
            if b.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                if let (Some(id), Some(n)) = (b.get("id").and_then(|v| v.as_str()), b.get("name").and_then(|v| v.as_str())) {
                    names.insert(id.to_string(), n.to_string());
                }
            }
        }
        for c in m.get("tool_calls").and_then(|c| c.as_array()).into_iter().flatten() {
            if let (Some(id), Some(n)) = (c.get("id").and_then(|v| v.as_str()), c.pointer("/function/name").and_then(|v| v.as_str())) {
                names.insert(id.to_string(), n.to_string());
            }
        }
    }
    let name_of = |id: Option<&str>| id.and_then(|i| names.get(i)).cloned().unwrap_or_default();
    let tidy = |v: &mut Value, tool: &str, saved: &mut Saved| {
        if let Some(t) = v.as_str() {
            let c = clean(t, tool, settings, saved);
            if c.len() != t.len() {
                *v = Value::String(c);
            }
        }
    };
    for m in messages.iter_mut() {
        // Responses: {"type":"function_call_output","call_id":…,"output":"…"}
        if m.get("type").and_then(|t| t.as_str()) == Some("function_call_output") {
            let tool = name_of(m.get("call_id").and_then(|v| v.as_str()));
            if let Some(out) = m.get_mut("output") {
                tidy(out, &tool, &mut saved);
            }
            continue;
        }
        // OpenAI: {"role":"tool","tool_call_id":…,"content":"…" | [{"type":"text","text":…}]}
        if m.get("role").and_then(|r| r.as_str()) == Some("tool") {
            let tool = name_of(m.get("tool_call_id").and_then(|v| v.as_str()));
            match m.get_mut("content") {
                Some(c @ Value::String(_)) => tidy(c, &tool, &mut saved),
                Some(Value::Array(parts)) => {
                    for p in parts.iter_mut() {
                        if let Some(t) = p.get_mut("text") {
                            tidy(t, &tool, &mut saved);
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        // Anthropic: user content blocks {"type":"tool_result","tool_use_id":…,"content":"…" | [blocks]}
        let Some(blocks) = m.get_mut("content").and_then(|c| c.as_array_mut()) else { continue };
        for b in blocks.iter_mut() {
            if b.get("type").and_then(|t| t.as_str()) != Some("tool_result") {
                continue;
            }
            let tool = name_of(b.get("tool_use_id").and_then(|v| v.as_str()));
            match b.get_mut("content") {
                Some(c @ Value::String(_)) => tidy(c, &tool, &mut saved),
                Some(Value::Array(parts)) => {
                    for p in parts.iter_mut() {
                        if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                            if let Some(t) = p.get_mut("text") {
                                tidy(t, &tool, &mut saved);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    saved
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PYTHON: &str = "def f(x):\r\n    if x:\r\n        return 1\n\n\n\n\n\n\n    return 0\n# ====\n# ====\n# ====\n";
    const YAML: &str =
        "steps:\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\n  - run: npm ci\nkey: |\n  line\n";

    #[test]
    fn npm_install_noise_goes_and_the_result_stays() {
        let out = "\u{1b}[32m⠋\u{1b}[0m fetching\r\u{1b}[32m⠙\u{1b}[0m fetching\r⠹ done\nadded 312 packages\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\nnpm warn deprecated x\n";
        let mut saved = Saved::default();
        let c = clean(out, "bash", &CleanupSettings::default(), &mut saved);
        assert_eq!(c, "⠹ done\nadded 312 packages\nnpm warn deprecated x\n(the line above repeated 6 more times)\n");
        assert!(saved.total() > 100);
        assert!(saved.0.iter().any(|(r, _)| *r == "ansi") && saved.0.iter().any(|(r, _)| *r == "repeats"));
        // Deterministic: the same output, the same bytes.
        assert_eq!(clean(out, "bash", &CleanupSettings::default(), &mut Saved::default()), c);
    }

    #[test]
    fn code_files_are_never_changed() {
        for code in [PYTHON, YAML] {
            for tool in ["Read", "read_file"] {
                assert_eq!(clean(code, tool, &CleanupSettings::default(), &mut Saved::default()), code, "{tool}");
            }
        }
        // Printed by a command, the CRLF endings, blank lines and short repeats survive too.
        assert_eq!(clean(PYTHON, "bash", &CleanupSettings::default(), &mut Saved::default()), PYTHON);
    }

    #[test]
    fn blobs_and_huge_outputs_shrink_and_say_so() {
        let blob = format!("img: {}Q9 end", "QUJD".repeat(600));
        let c = blobs(&blob);
        assert!(c.starts_with("img: [base64 data, 2 KB]") && c.ends_with(" end"), "{c}");
        assert_eq!(blobs("a short sha256 abcDEF123 stays"), "a short sha256 abcDEF123 stays");
        let long = "x\n".repeat(30_000);
        let c = cap(&long);
        assert!(c.len() < 31_000 && c.contains("lines left out"));
    }

    #[test]
    fn savings_add_up_per_rule_and_settings_are_checked() {
        let db = crate::store::Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
        record(&db, "work", &Saved(vec![("ansi", 400), ("repeats", 4000)]));
        record(&db, "work", &Saved(vec![("ansi", 400)]));
        let r = report(&db, "work", 30).unwrap();
        assert_eq!(r.saved.iter().find(|(k, _)| k == "ansi").unwrap().1, 200);
        assert_eq!(r.saved.iter().find(|(k, _)| k == "repeats").unwrap().1, 1000);
        assert_eq!(r.saved.len(), RULES.len());
        set_settings(&db, "work", &CleanupSettings { off: vec!["cap".into()] }).unwrap();
        assert_eq!(settings(&db, "work").off, ["cap"]);
        assert!(set_settings(&db, "work", &CleanupSettings { off: vec!["nope".into()] }).is_err());
    }

    #[test]
    fn a_rule_turned_off_leaves_its_part_alone() {
        let out = "\u{1b}[1mbold\u{1b}[0m";
        let off = CleanupSettings { off: vec!["ansi".into()] };
        assert_eq!(clean(out, "bash", &off, &mut Saved::default()), out);
        let all_off = CleanupSettings { off: RULES.iter().map(|r| r.to_string()).collect() };
        let mut req = json!({"messages":[{"role":"tool","tool_call_id":"c1","content":out}]});
        assert_eq!(clean_request(&mut req, &all_off).total(), 0);
        assert_eq!(req["messages"][0]["content"], out);
    }

    #[test]
    fn only_tool_results_in_both_request_formats() {
        let noisy = "\u{1b}[31mFAIL\u{1b}[0m";
        let mut anthropic = json!({"system": noisy, "messages": [
            {"role":"user","content": noisy},
            {"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}},{"type":"tool_use","id":"t2","name":"Read","input":{}}]},
            {"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content": noisy},
                {"type":"tool_result","tool_use_id":"t2","content":[{"type":"text","text": noisy}]}
            ]}
        ]});
        let saved = clean_request(&mut anthropic, &CleanupSettings::default());
        assert_eq!(anthropic["messages"][2]["content"][0]["content"], "FAIL");
        assert_eq!(anthropic["messages"][2]["content"][1]["content"][0]["text"], noisy, "a file read is left alone");
        assert_eq!(anthropic["system"], noisy);
        assert_eq!(anthropic["messages"][0]["content"], noisy, "what a person wrote is left alone");
        assert!(saved.total() > 0);

        let mut openai = json!({"messages": [
            {"role":"assistant","content":"","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"c1","content": noisy}
        ]});
        clean_request(&mut openai, &CleanupSettings::default());
        assert_eq!(openai["messages"][1]["content"], "FAIL");

        let mut responses = json!({"instructions": noisy, "input": [
            {"role":"user","content": noisy},
            {"type":"function_call","call_id":"c1","name":"bash","arguments":"{}"},
            {"type":"function_call_output","call_id":"c1","output": noisy},
            {"type":"function_call","call_id":"c2","name":"read_file","arguments":"{}"},
            {"type":"function_call_output","call_id":"c2","output": noisy}
        ]});
        clean_request(&mut responses, &CleanupSettings::default());
        assert_eq!(responses["input"][2]["output"], "FAIL");
        assert_eq!(responses["input"][4]["output"], noisy, "a file read is left alone");
        assert_eq!((&responses["input"][0]["content"], &responses["instructions"]), (&json!(noisy), &json!(noisy)));
    }
}
