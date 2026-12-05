//! Runaway-loop guard (#131 §5): an agent that sends the exact same tool call again and again,
//! with nothing else in between, is stuck. On the sixth time in a row the call is refused and the
//! agents behind that key are paused, with the reason in their transcript and a notification.
//!
//! Waiting on purpose doesn't count: `kx agent wait`, `plan-wait`, `task-wait` and `sleep`.

use std::collections::HashMap;
use std::sync::Mutex;

/// Identical calls in a row that count as stuck.
pub const LIMIT: u32 = 6;

#[derive(Default)]
pub struct LoopGuard {
    /// Per gateway key: the last call's fingerprint and how many times in a row it came.
    last: Mutex<HashMap<String, (String, u32)>>,
}

/// Commands that wait on purpose and may repeat.
fn waits(call: &serde_json::Value) -> bool {
    let cmd = call.get("command").and_then(|c| c.as_str()).unwrap_or("").trim_start();
    cmd.starts_with("sleep ")
        || ["kx agent wait", "kx-agent wait", "kx wait", "kx plan-wait", "kx-agent plan-wait", "kx task-wait", "kx-agent task-wait"]
            .iter()
            .any(|w| cmd.starts_with(w))
}

impl LoopGuard {
    /// Note a tool call from `key`. Returns how many times in a row it came when that reaches
    /// [`LIMIT`] (and starts counting again), else None.
    pub fn see(&self, key: &str, call: &serde_json::Value) -> Option<u32> {
        if waits(call) {
            return None;
        }
        // serde_json orders object keys, so equal calls give equal strings.
        let fp = call.to_string();
        let mut last = self.last.lock().unwrap();
        let entry = last.entry(key.to_string()).or_insert_with(|| (String::new(), 0));
        if entry.0 == fp {
            entry.1 += 1;
        } else {
            *entry = (fp, 1);
        }
        if entry.1 >= LIMIT {
            let n = entry.1;
            entry.1 = 0;
            return Some(n);
        }
        None
    }
}

/// What the agent and the user are told.
pub fn reason(call: &serde_json::Value, n: u32) -> String {
    let what = call
        .get("command")
        .or_else(|| call.get("path"))
        .or_else(|| call.get("url"))
        .and_then(|v| v.as_str())
        .map(|s| if s.chars().count() > 80 { format!("{}…", s.chars().take(80).collect::<String>()) } else { s.to_string() })
        .unwrap_or_else(|| call.get("kind").and_then(|k| k.as_str()).unwrap_or("tool").to_string());
    format!("stuck: the same call {n} times in a row ({what}). Paused so it doesn't keep spending; look at its last steps, then resume or give it new instructions")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn six_identical_calls_in_a_row_are_stuck_and_anything_between_resets() {
        let g = LoopGuard::default();
        let test = json!({"kind": "bash", "command": "npm test"});
        let edit = json!({"kind": "file_write", "path": "src/a.ts"});
        for _ in 0..5 {
            assert_eq!(g.see("k1", &test), None);
        }
        // An edit in between: fixing and re-running tests is normal work.
        assert_eq!(g.see("k1", &edit), None);
        for _ in 0..5 {
            assert_eq!(g.see("k1", &test), None);
        }
        assert_eq!(g.see("k1", &test), Some(LIMIT));
        // Counting starts again, and other keys are separate.
        assert_eq!(g.see("k1", &test), None);
        assert_eq!(g.see("k2", &test), None);
        // Same fields in another order are the same call.
        let a = json!({"kind": "bash", "command": "ls"});
        let b: serde_json::Value = serde_json::from_str(r#"{"command":"ls","kind":"bash"}"#).unwrap();
        assert_eq!(a.to_string(), b.to_string());
    }

    #[test]
    fn waiting_on_purpose_never_counts() {
        let g = LoopGuard::default();
        for cmd in ["kx agent wait scout --timeout 600", "kx-agent plan-wait plan-1", "sleep 30"] {
            for _ in 0..10 {
                assert_eq!(g.see("k", &json!({"kind": "bash", "command": cmd})), None, "{cmd}");
            }
        }
        assert!(reason(&json!({"kind":"bash","command":"npm test"}), 6).contains("6 times in a row (npm test)"));
    }
}
