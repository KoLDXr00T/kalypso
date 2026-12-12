//! How a kind of agent is started, spoken to and stopped. The supervisor only talks
//! to this trait, so the Claude Agent SDK (#14) and Claude Code (#15) adapters plug in
//! next to the command runtime without the supervisor changing.

use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use futures_util::StreamExt;
use tokio::io::AsyncWrite;

use super::AgentRecord;
use crate::error::{KalypsoError, Result};
use crate::sandbox::SandboxProvider;

/// Where an agent runs.
pub struct AgentCtx<'a> {
    pub agent: &'a AgentRecord,
    pub sandbox_id: &'a str,
    pub provider: Arc<dyn SandboxProvider>,
    /// Its persona and instructions (and for the master agent its chat settings and memory),
    /// put together by `prompts::compose` when it starts.
    pub extra: String,
    /// Its MCP servers as the SDK's `mcpServers` JSON (`mcp::config_for`); "{}" for none.
    pub mcp: String,
    /// Its skills as `[{"name", "description", "content"}]` (`skills::bundle_for`); "[]" for none.
    pub skills: String,
}

/// Something an agent produced, already split into readable pieces.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// output, text, tool, result, policy, error or status (see `agent_events.kind`), or
    /// delta: part of a reply still being written, forwarded live and never stored.
    pub kind: &'static str,
    pub text: String,
}

impl Event {
    /// A line the agent printed.
    pub fn output(text: impl Into<String>) -> Self {
        Event { kind: "output", text: text.into() }
    }
}

/// A started agent process.
pub struct Run {
    pub events: BoxStream<'static, Event>,
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
    /// Provider handle, for the exit code once the process ends.
    pub handle: String,
    /// File inside the sandbox holding the process id, for signals.
    pub pid_file: String,
}

#[async_trait]
pub trait AgentRuntime: Send + Sync + 'static {
    fn kind(&self) -> &'static str;
    async fn start(&self, ctx: &AgentCtx<'_>) -> Result<Run>;
    /// Bytes to write to the agent's stdin to deliver one message.
    fn encode(&self, message: &str) -> Vec<u8>;
    /// True when the runtime enforces `max_turns` itself (as model turns), so the
    /// supervisor does not count messages against it.
    fn counts_turns(&self) -> bool {
        false
    }
}

/// The runtime for an agent kind.
pub fn for_kind(kind: &str) -> Result<Arc<dyn AgentRuntime>> {
    match kind {
        "command" => Ok(Arc::new(CommandRuntime)),
        "claude-sdk" => Ok(Arc::new(ClaudeSdkRuntime)),
        "openai-compat" => Ok(Arc::new(OpenAiRuntime)),
        "claude-code" => Ok(Arc::new(ClaudeCodeRuntime)),
        other => Err(KalypsoError::Invalid(format!("unknown runtime {other}"))),
    }
}

/// Agent ids are KALYPSO ids ([a-z0-9-]), so they are safe in a path.
pub fn pid_file(agent_id: &str) -> String {
    format!("/tmp/.kalypso-agent-{agent_id}.pid")
}

/// Any program run in the sandbox: a CLI agent, a script, a bot. Messages are lines on
/// stdin; everything it prints on stdout and stderr is the transcript.
pub struct CommandRuntime;

#[async_trait]
impl AgentRuntime for CommandRuntime {
    fn kind(&self) -> &'static str {
        "command"
    }

    async fn start(&self, ctx: &AgentCtx<'_>) -> Result<Run> {
        let command = ctx.agent.command.trim();
        if command.is_empty() {
            return Err(KalypsoError::Invalid(format!("{} has no command to run", ctx.agent.name)));
        }
        let pid_file = pid_file(&ctx.agent.id);
        // Record the PID, then become the command (exec keeps the PID). The command is
        // passed as an argument, so it needs no quoting.
        let wrapper = format!("echo $$ > {pid_file}; exec sh -c \"$1\"");
        let cmd = ["/bin/sh", "-c", wrapper.as_str(), "kalypso-agent", command];
        let env = vec![
            format!("KALYPSO_AGENT={}", ctx.agent.name),
            format!("KALYPSO_AGENT_ID={}", ctx.agent.id),
            format!("KALYPSO_MODEL={}", ctx.agent.model),
            "PYTHONUNBUFFERED=1".to_string(),
        ];
        let (env, cwd) = with_repo(env, ctx.agent);
        let (stream, handle) = ctx.provider.open_process(&ctx.agent.ns, ctx.sandbox_id, &cmd, &cwd, &env).await?;
        Ok(Run { events: lines(stream.output), input: stream.input, handle, pid_file })
    }

    fn encode(&self, message: &str) -> Vec<u8> {
        let mut b = message.replace('\n', " ").into_bytes();
        b.push(b'\n');
        b
    }
}

/// An agent's role as its runner sees it: the master agent's also says how to manage the others.
/// The first task to hand a model runner: once per conversation, so a restart that resumes the
/// conversation doesn't get it again (#160).
fn first_task(a: &AgentRecord) -> &str {
    if a.task_sent {
        ""
    } else {
        &a.command
    }
}

fn role_of(a: &AgentRecord, extra: &str) -> String {
    let master = if a.master { super::master::instructions(&a.ns) } else { String::new() };
    [a.role.as_str(), master.as_str(), extra].iter().filter(|p| !p.trim().is_empty()).cloned().collect::<Vec<_>>().join("\n\n")
}

/// Where the runner lives in the agent runner image (`runner/agent-sdk`).
pub const RUNNER: &str = "/opt/kalypso/runner/runner.mjs";
/// The image with the runner; images built FROM it work too.
pub const RUNNER_IMAGE: &str = "ghcr.io/kalyppso/agent-runner:latest";

/// What an agent's process exits with when its sandbox's image can't run it (no runner, no Claude
/// Code). Starting it again can't help, so the supervisor doesn't (#195).
pub const NO_RUNNER: i64 = 64;

/// A Claude Agent SDK agent: the runner in the sandbox drives the SDK, sends model calls
/// through the gateway with the sandbox's virtual key, and asks the policy engine before
/// every tool call. Its stdout is JSON lines, turned into transcript events here.
pub struct ClaudeSdkRuntime;

#[async_trait]
impl AgentRuntime for ClaudeSdkRuntime {
    fn kind(&self) -> &'static str {
        "claude-sdk"
    }

    async fn start(&self, ctx: &AgentCtx<'_>) -> Result<Run> {
        let a = ctx.agent;
        let pid_file = pid_file(&a.id);
        let missing = format!(
            r#"{{"t":"error","text":"The sandbox image has no KALYPSO agent runner. Use {RUNNER_IMAGE}, or an image built FROM it."}}"#
        );
        let mut env = vec![
            format!("KALYPSO_AGENT={}", a.name),
            format!("KALYPSO_AGENT_ID={}", a.id),
            format!("KALYPSO_MODEL={}", a.model),
            format!("KALYPSO_ROLE={}", role_of(a, &ctx.extra)),
            format!("KALYPSO_TASK={}", first_task(a)),
            format!("KALYPSO_MAX_TURNS={}", a.max_turns),
            // Empty: the model's own default.
            format!("KALYPSO_EFFORT={}", a.effort),
            format!("KALYPSO_MCP={}", ctx.mcp),
            format!("KALYPSO_SKILLS={}", ctx.skills),
        ];
        let setup = if a.master { super::master::install(&mut env) } else { String::new() };
        let wrapper =
            format!("echo $$ > {pid_file}; [ -f {RUNNER} ] || {{ echo '{missing}'; exit {NO_RUNNER}; }}; {setup}exec node {RUNNER}");
        let cmd = ["/bin/sh", "-c", wrapper.as_str()];
        let (env, cwd) = with_repo(env, a);
        let (stream, handle) = ctx.provider.open_process(&a.ns, ctx.sandbox_id, &cmd, &cwd, &env).await?;
        Ok(Run { events: lines(stream.output).map(sdk_event).boxed(), input: stream.input, handle, pid_file })
    }

    fn encode(&self, message: &str) -> Vec<u8> {
        let mut b = serde_json::json!({ "type": "message", "text": message }).to_string().into_bytes();
        b.push(b'\n');
        b
    }

    fn counts_turns(&self) -> bool {
        true
    }
}

/// The runner for any OpenAI-compatible model, in the same image.
pub const OPENAI_RUNNER: &str = "/opt/kalypso/runner/openai.mjs";

/// An agent on any OpenAI-compatible model (OpenAI, OpenRouter, Ollama, vLLM, LM Studio, …).
/// Its model is "provider/model"; calls go to the gateway's `/<provider>/chat/completions`, so the
/// provider's key and base URL are gateway secrets, never in the sandbox. Same tools, policy
/// checks and transcript as the Claude runner.
pub struct OpenAiRuntime;

#[async_trait]
impl AgentRuntime for OpenAiRuntime {
    fn kind(&self) -> &'static str {
        "openai-compat"
    }

    async fn start(&self, ctx: &AgentCtx<'_>) -> Result<Run> {
        let a = ctx.agent;
        let Some((provider, model)) = a.model.split_once('/') else {
            return Err(KalypsoError::Invalid(format!("{} needs a model as provider/model, for example ollama/llama3.1", a.name)));
        };
        let pid_file = pid_file(&a.id);
        let missing = format!(
            r#"{{"t":"error","text":"The sandbox image has no KALYPSO agent runner for other models. Use {RUNNER_IMAGE} (or an image built FROM it), and pull it again if it is older."}}"#
        );
        let mut env = vec![
            format!("KALYPSO_AGENT={}", a.name),
            format!("KALYPSO_AGENT_ID={}", a.id),
            format!("KALYPSO_PROVIDER={provider}"),
            format!("KALYPSO_MODEL={model}"),
            format!("KALYPSO_ROLE={}", role_of(a, &ctx.extra)),
            format!("KALYPSO_TASK={}", first_task(a)),
            format!("KALYPSO_MAX_TURNS={}", a.max_turns),
            // Empty: the model's own default.
            format!("KALYPSO_EFFORT={}", a.effort),
            format!("KALYPSO_MCP={}", ctx.mcp),
            format!("KALYPSO_SKILLS={}", ctx.skills),
            // MCP servers at a URL go out through the sandbox's proxy settings, which Node
            // only follows when told to.
            "NODE_USE_ENV_PROXY=1".into(),
        ];
        let setup = if a.master { super::master::install(&mut env) } else { String::new() };
        let wrapper = format!(
            "echo $$ > {pid_file}; [ -f {OPENAI_RUNNER} ] || {{ echo '{missing}'; exit {NO_RUNNER}; }}; {setup}exec node {OPENAI_RUNNER}"
        );
        let cmd = ["/bin/sh", "-c", wrapper.as_str()];
        let (env, cwd) = with_repo(env, a);
        let (stream, handle) = ctx.provider.open_process(&a.ns, ctx.sandbox_id, &cmd, &cwd, &env).await?;
        Ok(Run { events: lines(stream.output).map(sdk_event).boxed(), input: stream.input, handle, pid_file })
    }

    fn encode(&self, message: &str) -> Vec<u8> {
        let mut b = serde_json::json!({ "type": "message", "text": message }).to_string().into_bytes();
        b.push(b'\n');
        b
    }

    fn counts_turns(&self) -> bool {
        true
    }
}

/// The Claude Code runner, in the same image: it runs `claude -p` (#15).
pub const CLAUDE_CODE_RUNNER: &str = "/opt/kalypso/runner/claude-code.mjs";

/// A Claude Code agent: `claude -p --input-format stream-json --output-format stream-json` in
/// the sandbox, started by `claude-code.mjs`. Like the SDK runner it calls the gateway with the
/// sandbox's virtual key and asks the policy engine before every tool call (a PreToolUse hook);
/// messages arrive the same way. Its output is Claude Code's own stream-json, mapped here.
pub struct ClaudeCodeRuntime;

#[async_trait]
impl AgentRuntime for ClaudeCodeRuntime {
    fn kind(&self) -> &'static str {
        "claude-code"
    }

    async fn start(&self, ctx: &AgentCtx<'_>) -> Result<Run> {
        let a = ctx.agent;
        let pid_file = pid_file(&a.id);
        let missing = format!(
            r#"{{"t":"error","text":"The sandbox image has no Claude Code runner. Use {RUNNER_IMAGE} (or an image built FROM it), and pull it again if it is older."}}"#
        );
        let mut env = vec![
            format!("KALYPSO_AGENT={}", a.name),
            format!("KALYPSO_AGENT_ID={}", a.id),
            format!("KALYPSO_MODEL={}", a.model),
            format!("KALYPSO_ROLE={}", role_of(a, &ctx.extra)),
            format!("KALYPSO_TASK={}", a.command),
            format!("KALYPSO_MAX_TURNS={}", a.max_turns),
            // Empty: the model's own default.
            format!("KALYPSO_EFFORT={}", a.effort),
            format!("KALYPSO_MCP={}", ctx.mcp),
            format!("KALYPSO_SKILLS={}", ctx.skills),
        ];
        let setup = if a.master { super::master::install(&mut env) } else { String::new() };
        let wrapper = format!(
            "echo $$ > {pid_file}; [ -f {CLAUDE_CODE_RUNNER} ] || {{ echo '{missing}'; exit {NO_RUNNER}; }}; {setup}exec node {CLAUDE_CODE_RUNNER}"
        );
        let cmd = ["/bin/sh", "-c", wrapper.as_str()];
        let (env, cwd) = with_repo(env, a);
        let (stream, handle) = ctx.provider.open_process(&a.ns, ctx.sandbox_id, &cmd, &cwd, &env).await?;
        let max_turns = a.max_turns;
        let events = lines_up_to(stream.output, CLAUDE_CODE_MAX_LINE)
            .flat_map(move |e| futures_util::stream::iter(claude_code_events(e, max_turns)))
            .boxed();
        Ok(Run { events, input: stream.input, handle, pid_file })
    }

    fn encode(&self, message: &str) -> Vec<u8> {
        ClaudeSdkRuntime.encode(message)
    }

    fn counts_turns(&self) -> bool {
        true
    }
}

/// Claude Code's lines can be long (a whole tool call); the runner keeps them under this.
const CLAUDE_CODE_MAX_LINE: usize = 256 * 1024;

/// Cut text to `n` characters, saying how much was left out.
fn clip(s: &str, n: usize) -> String {
    let count = s.chars().count();
    if count <= n {
        return s.to_string();
    }
    format!("{} … ({} more characters)", s.chars().take(n).collect::<String>(), count - n)
}

/// One line for the transcript: the tool and what it is acting on (as `summary` in claude-common.mjs).
fn tool_summary(name: &str, input: &serde_json::Value) -> String {
    let target = ["command", "file_path", "notebook_path", "url", "query", "pattern", "path", "description"]
        .iter()
        .find_map(|k| input.get(*k).filter(|v| !v.is_null()))
        .map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()));
    match target {
        Some(t) => format!("{name}  {}", t.lines().next().unwrap_or_default().chars().take(300).collect::<String>()),
        None => name.to_string(),
    }
}

/// One line of the Claude Code runner to transcript events. Claude Code's stream-json:
/// `system` (init, api_retry, compact_boundary), `assistant` (text and tool calls), `user` (tool
/// results) and `result`; the runner's own `{"t": …}` lines map as the SDK runner's do. Other
/// Claude Code lines (hook and progress notices) aren't shown; anything that isn't JSON is output.
fn claude_code_events(e: Event, max_turns: u32) -> Vec<Event> {
    use serde_json::Value;
    let Ok(v) = serde_json::from_str::<Value>(&e.text) else { return vec![e] };
    if v.get("t").is_some() {
        return vec![sdk_event(e)];
    }
    let ev = |kind: &'static str, text: String| Event { kind, text };
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let mut out = Vec::new();
    match v.get("type").and_then(Value::as_str) {
        Some("system") => match v.get("subtype").and_then(Value::as_str) {
            Some("init") => {
                let tools = v.get("tools").and_then(|t| t.as_u64().or_else(|| t.as_array().map(|a| a.len() as u64))).unwrap_or(0);
                let resumed = if v.get("resumed").and_then(Value::as_bool) == Some(true) { " · resumed" } else { "" };
                out.push(ev("status", format!("{} · {tools} tools · Claude Code{resumed}", s(&v, "model"))));
            }
            Some("api_retry") => {
                let (attempt, max) = (v["attempt"].as_u64().unwrap_or(0), v["max_retries"].as_u64().unwrap_or(0));
                if attempt == 1 || attempt == max {
                    let why = match v["error_status"].as_u64() {
                        Some(code) => format!("the model answered {code}"),
                        None => "couldn't reach the model".into(),
                    };
                    out.push(ev("status", format!("Retrying: {why} (attempt {attempt} of {max})")));
                }
            }
            Some("compact_boundary") => out.push(ev("status", "Compacted the conversation to keep it within the context window".into())),
            _ => {}
        },
        Some("assistant") => {
            for b in v["message"]["content"].as_array().into_iter().flatten() {
                match b["type"].as_str() {
                    Some("text") if !s(b, "text").trim().is_empty() => out.push(ev("text", clip(&s(b, "text"), 8000))),
                    Some("tool_use") => out.push(ev("tool", tool_summary(&s(b, "name"), &b["input"]))),
                    _ => {}
                }
            }
            if let Some(err) = v.get("error").and_then(Value::as_str) {
                out.push(ev("error", format!("Model call failed: {err}")));
            }
        }
        Some("user") => {
            for b in v["message"]["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result") {
                let text = match &b["content"] {
                    Value::String(t) => t.clone(),
                    Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
                    _ => String::new(),
                };
                if !text.trim().is_empty() {
                    out.push(ev("output", clip(&text, 2000)));
                }
            }
        }
        Some("result") => {
            let subtype = s(&v, "subtype");
            let ok = subtype == "success" && v["is_error"] != true;
            let turns = v["num_turns"].as_u64().unwrap_or(0);
            let cost = v["total_cost_usd"].as_f64().map(|c| format!(" · about ${c:.4}")).unwrap_or_default();
            let what = match subtype.as_str() {
                "success" if ok => "Done".to_string(),
                "success" => "Stopped by an error".to_string(),
                "error_max_turns" => format!("Stopped at its limit of {max_turns} turns"),
                "error_max_budget_usd" => "Stopped at its budget".to_string(),
                "error_during_execution" => "Stopped by an error".to_string(),
                other => other.to_string(),
            };
            if !ok {
                // What went wrong: the errors Claude Code lists, or its closing words.
                let why =
                    v["errors"].as_array().map(|e| e.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; ")).unwrap_or_default();
                let why = if why.is_empty() { s(&v, "result") } else { why };
                if !why.trim().is_empty() {
                    out.push(ev("error", clip(&why, 2000)));
                }
            }
            out.push(ev("result", format!("{what} · {turns} turn{}{cost}", if turns == 1 { "" } else { "s" })));
        }
        _ => {}
    }
    out
}

/// One runner line to a transcript event. Anything that is not a runner event (a stack
/// trace, a stray print) is kept as plain output.
fn sdk_event(e: Event) -> Event {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&e.text) else { return e };
    let text = v.get("text").and_then(|t| t.as_str()).unwrap_or_default().to_string();
    let kind = match v.get("t").and_then(|t| t.as_str()) {
        Some("text") => "text",
        // Part of a reply still being written: shown live, never stored (the full text follows).
        Some("delta") => "delta",
        // How its MCP servers are doing (#25): kept by the supervisor, never stored.
        Some("mcp") => "mcp",
        Some("tool") => "tool",
        Some("output") => "output",
        // A run that stopped short (turn limit, budget, an error) didn't finish its work.
        // Older runners send no `ok`: their results count as success.
        Some("result") if v.get("ok").and_then(|o| o.as_bool()) == Some(false) => "error",
        Some("result") => "result",
        Some("policy") => "policy",
        Some("error") => "error",
        Some("ready") | Some("status") => "status",
        _ => return e,
    };
    Event { kind, text }
}

/// Split a byte stream into lines (UTF-8, lossy), keeping a partial last line until it ends.
fn lines(output: BoxStream<'static, std::io::Result<Vec<u8>>>) -> BoxStream<'static, Event> {
    lines_up_to(output, 16 * 1024)
}

/// [`lines`], with a longer line cut into pieces of `max_line` bytes.
#[allow(non_snake_case)]
fn lines_up_to(output: BoxStream<'static, std::io::Result<Vec<u8>>>, max_line: usize) -> BoxStream<'static, Event> {
    futures_util::stream::unfold((output, Vec::<u8>::new(), false), move |(mut out, mut buf, mut done)| async move {
        loop {
            if let Some(i) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=i).collect();
                let text = String::from_utf8_lossy(&line[..line.len() - 1]).trim_end_matches('\r').to_string();
                return Some((Event::output(text), (out, buf, done)));
            }
            if buf.len() >= max_line {
                let text = String::from_utf8_lossy(&buf).into_owned();
                buf.clear();
                return Some((Event::output(text), (out, buf, done)));
            }
            if done {
                if buf.is_empty() {
                    return None;
                }
                let text = String::from_utf8_lossy(&buf).trim_end_matches('\r').to_string();
                buf.clear();
                return Some((Event::output(text), (out, buf, done)));
            }
            match out.next().await {
                Some(Ok(chunk)) => buf.extend_from_slice(&chunk),
                Some(Err(_)) | None => done = true,
            }
        }
    })
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn collect(chunks: Vec<&'static str>) -> Vec<String> {
        let s = futures_util::stream::iter(chunks.into_iter().map(|c| Ok(c.as_bytes().to_vec()))).boxed();
        lines(s).map(|e| e.text).collect().await
    }

    #[tokio::test]
    async fn output_is_split_into_lines() {
        assert_eq!(collect(vec!["hel", "lo\nwor", "ld\r\n", "tail"]).await, ["hello", "world", "tail"]);
        assert_eq!(collect(vec!["a\n\nb\n"]).await, ["a", "", "b"]);
        assert!(collect(vec![]).await.is_empty());
    }

    #[test]
    fn messages_are_one_line() {
        assert_eq!(CommandRuntime.encode("hi\nthere"), b"hi there\n");
        assert_eq!(for_kind("claude-sdk").unwrap().kind(), "claude-sdk");
        assert_eq!(for_kind("claude-code").unwrap().kind(), "claude-code");
        assert!(for_kind("magic").is_err());
        assert_eq!(for_kind("command").unwrap().kind(), "command");
    }

    #[test]
    fn the_first_task_goes_once_per_conversation() {
        let db = crate::store::Db::open_in_memory().unwrap();
        db.with(|c| Ok(c.execute_batch("INSERT INTO namespaces (id, name) VALUES ('work','work');")?)).unwrap();
        let new = crate::agent::NewAgent {
            name: "scout".into(),
            role: None,
            runtime: "claude-sdk".into(),
            model: Some("claude-sonnet-5-5".into()),
            sandbox_id: None,
            command: Some("Fix the login test".into()),
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        };
        let a = crate::agent::create(&db, "work", new).unwrap();
        assert_eq!(first_task(&a), "Fix the login test", "a new agent gets its task");
        crate::agent::set_task_sent(&db, &a.id, true).unwrap();
        let resumed = crate::agent::get(&db, "work", &a.id).unwrap();
        assert_eq!(first_task(&resumed), "", "a restart that resumes the conversation doesn't get it again");
    }
}

#[cfg(test)]
mod sdk_tests {
    use super::*;

    #[test]
    fn runner_lines_become_typed_events() {
        let ev = |l: &str| sdk_event(Event::output(l));
        assert_eq!(ev(r#"{"t":"tool","text":"Bash  ls"}"#), Event { kind: "tool", text: "Bash  ls".into() });
        assert_eq!(ev(r#"{"t":"ready","text":"claude-haiku-5-5"}"#).kind, "status");
        assert_eq!(ev(r#"{"t":"status","text":"groq is rate limiting; trying again in 12 s"}"#).kind, "status");
        assert_eq!(ev("plain words"), Event::output("plain words"));
        assert_eq!(ev(r#"{"t":"nope"}"#).kind, "output");
        // A run that stopped at its limit is an error, keeping why; no `ok` still counts as done.
        assert_eq!(
            ev(r#"{"t":"result","ok":false,"text":"Stopped at its limit of 40 turns · 40 turns"}"#),
            Event { kind: "error", text: "Stopped at its limit of 40 turns · 40 turns".into() }
        );
        assert_eq!(ev(r#"{"t":"result","ok":true,"text":"Done · 3 turns"}"#).kind, "result");
        assert_eq!(ev(r#"{"t":"result","text":"Done · 3 turns"}"#).kind, "result");
        assert_eq!(ev(r#"{"t":"delta","text":"Hel"}"#), Event { kind: "delta", text: "Hel".into() });
        assert_eq!(ClaudeSdkRuntime.encode("hi\nthere"), b"{\"text\":\"hi\\nthere\",\"type\":\"message\"}\n".to_vec());
        assert!(ClaudeSdkRuntime.counts_turns() && !CommandRuntime.counts_turns());
    }
}

/// An agent linked to a repository (#100) works inside it: it starts there, knows which
/// repository and branch it's on, has KALYPSO's git helpers on its PATH, and git never stops
/// to ask for a password. Without a repository it starts in /work.
pub(crate) fn with_repo(mut env: Vec<String>, a: &AgentRecord) -> (Vec<String>, String) {
    let Some(repo) = a.repo.as_deref() else { return (env, "/work".into()) };
    let dir = crate::repo::dir(repo);
    env.push(format!("KALYPSO_REPO={repo}"));
    env.push(format!("KALYPSO_REPO_DIR={dir}"));
    if let Some(b) = &a.branch {
        env.push(format!("KALYPSO_BRANCH={b}"));
    }
    env.push(format!("PATH={}", crate::repo::AGENT_PATH));
    env.push("GIT_TERMINAL_PROMPT=0".into());
    (env, dir)
}

#[cfg(test)]
mod claude_code_tests {
    use super::*;

    fn map(line: &str) -> Vec<(&'static str, String)> {
        claude_code_events(Event::output(line), 40).into_iter().map(|e| (e.kind, e.text)).collect()
    }

    #[test]
    fn claude_codes_stream_becomes_the_transcript() {
        let init = map(r#"{"type":"system","subtype":"init","model":"claude-sonnet-5-5","tools":["Bash","Read","Edit"]}"#);
        assert_eq!(init, [("status", "claude-sonnet-5-5 · 3 tools · Claude Code".to_string())]);
        let turn = map(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Running the tests."},{"type":"tool_use","name":"Bash","input":{"command":"npm test"}}]}}"#,
        );
        assert_eq!(turn[0], ("text", "Running the tests.".to_string()));
        assert_eq!(turn[1].0, "tool");
        assert!(turn[1].1.contains("npm test"), "{:?}", turn[1]);
        let out = map(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":[{"type":"text","text":"12 passed"}]}]}}"#);
        assert_eq!(out, [("output", "12 passed".to_string())]);
        let done = map(r#"{"type":"result","subtype":"success","is_error":false,"num_turns":3,"total_cost_usd":0.0123}"#);
        assert_eq!(done, [("result", "Done · 3 turns · about $0.0123".to_string())]);
    }

    #[test]
    fn stopping_short_is_an_error_before_the_result() {
        let stopped =
            map(r#"{"type":"result","subtype":"error_max_turns","is_error":true,"num_turns":40,"errors":["hit the turn limit"]}"#);
        assert_eq!(stopped[0], ("error", "hit the turn limit".to_string()));
        assert_eq!(stopped[1], ("result", "Stopped at its limit of 40 turns · 40 turns".to_string()));
        // Retries are shown once at the start and once at the end; the runner's own lines and stray text pass through.
        assert_eq!(map(r#"{"type":"system","subtype":"api_retry","attempt":2,"max_retries":5}"#), []);
        assert_eq!(
            map(r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":5,"error_status":529}"#)[0].1,
            "Retrying: the model answered 529 (attempt 1 of 5)"
        );
        assert_eq!(map(r#"{"t":"policy","text":"blocked: rm -rf /"}"#)[0].0, "policy");
        assert_eq!(map("plain words"), [("output", "plain words".to_string())]);
        assert_eq!(map(r#"{"type":"stream_event"}"#), []);
    }
}
