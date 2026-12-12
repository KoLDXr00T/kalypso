// KALYPSO Claude Code runner: runs one Claude Code agent (`claude -p`, #15) inside a sandbox.
//
// KALYPSO talks to it exactly as it talks to runner.mjs:
//   stdin   one JSON object per line: {"type":"message","text":"..."} (a plain line is a message too)
//   stdout  Claude Code's own stream-json lines (made smaller, see compact()), plus this runner's
//           {"t":"policy"|"status"|"error","text":...} lines. src-tauri/src/agent/runtime.rs
//           turns both into transcript events.
//
// Claude Code calls the KALYPSO gateway with the sandbox's virtual key, never a provider key.
// Every tool call goes through a PreToolUse hook (kx-hook.mjs) that asks this process, which asks
// KALYPSO's policy engine; if either can't be reached, the call is denied.

import { spawn } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import readline from "node:readline";
import { installSkills, instructions, mcpServers, openGateway, policyHook } from "./claude-common.mjs";
import { unreachable } from "./session.mjs";

const SOCK = process.env.KALYPSO_GATEWAY_SOCK || "/run/kalypso/gateway/gateway.sock";
const KEY_FILE = process.env.KALYPSO_GATEWAY_KEY_FILE || "/run/kalypso/secrets/KALYPSO_GATEWAY_KEY";
const AGENT_ID = process.env.KALYPSO_AGENT_ID || "agent";
const STATE = path.join(process.env.KALYPSO_STATE_DIR || "/work/.kalypso", "agents", AGENT_ID);
const CLAUDE = process.env.KALYPSO_CLAUDE_BIN || "claude";
const HOOK = new URL("./kx-hook.mjs", import.meta.url).pathname;
const MAX_TEXT = 8000;

const emit = (event) => process.stdout.write(JSON.stringify(event) + "\n");
const fail = (text, code = 2) => {
  emit({ t: "error", text });
  process.exit(code);
};

let gw;
try {
  gw = await openGateway(SOCK, KEY_FILE, process.env.KALYPSO_GATEWAY_URL);
} catch (e) {
  fail(e.message);
}
const offline = await unreachable(gw.target);
if (offline) fail(offline);

// The hook runs as its own process for each tool call; it reaches this one on a loopback port,
// with a token so nothing else can post to it.
const preToolUse = policyHook(gw, emit);
const token = crypto.randomBytes(16).toString("hex");
const hooks = http.createServer((req, res) => {
  if (req.method !== "POST" || req.url !== `/pre-tool-use/${token}`) return res.writeHead(404).end();
  let body = "";
  req.on("data", (c) => (body += c));
  req.on("end", async () => {
    let out;
    try {
      out = await preToolUse(JSON.parse(body));
    } catch (e) {
      out = { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: `KALYPSO could not check this call: ${e.message}` } };
    }
    res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(out));
  });
});
await new Promise((resolve) => hooks.listen(0, "127.0.0.1", resolve));
const hookUrl = `http://127.0.0.1:${hooks.address().port}/pre-tool-use/${token}`;

// The agent's own folders: its root file system is read-only, and a restart finds them again.
const home = path.join(STATE, "home");
const configDir = path.join(STATE, "claude");
fs.mkdirSync(home, { recursive: true });
fs.mkdirSync(configDir, { recursive: true });
installSkills(process.env.KALYPSO_SKILLS, path.join(configDir, "skills"));

// Resume the previous conversation after a restart, if Claude Code still has it.
const sessionFile = path.join(STATE, "session");
const saved = fs.existsSync(sessionFile) ? fs.readFileSync(sessionFile, "utf8").trim() : "";
const hasSession = (id) => {
  if (!/^[0-9a-f-]{36}$/.test(id)) return false;
  const projects = path.join(configDir, "projects");
  try {
    return fs.readdirSync(projects).some((p) => fs.existsSync(path.join(projects, p, `${id}.jsonl`)));
  } catch {
    return false;
  }
};
const resume = saved && hasSession(saved) ? saved : undefined;

const workDir = process.env.KALYPSO_REPO_DIR || process.env.KALYPSO_CWD || "/work";
const maxTurns = Number(process.env.KALYPSO_MAX_TURNS) || 0;
const args = [
  "-p",
  "--input-format", "stream-json",
  "--output-format", "stream-json",
  "--verbose",
  // KALYPSO is the permission system: the hook asks it about every call.
  "--permission-mode", "bypassPermissions",
  "--allow-dangerously-skip-permissions",
  // Settings given here outrank the project's and the user's, so a settings file the agent
  // writes can't turn the hook off.
  "--settings", JSON.stringify({
    disableAllHooks: false,
    hooks: { PreToolUse: [{ matcher: "*", hooks: [{ type: "command", command: `node ${HOOK}`, timeout: 900 }] }] },
  }),
  "--setting-sources", "user,project",
  "--append-system-prompt", instructions(),
  // Only the MCP servers KALYPSO gives it.
  "--strict-mcp-config",
];
if (process.env.KALYPSO_MODEL) args.push("--model", process.env.KALYPSO_MODEL);
// Fixed for the run: changing it mid-conversation would invalidate the prompt cache.
if (process.env.KALYPSO_EFFORT) args.push("--effort", process.env.KALYPSO_EFFORT);
if (maxTurns) args.push("--max-turns", String(maxTurns));
if (resume) args.push("--resume", resume);
// Server secrets go in a file only this agent's user can read, not on the command line.
const servers = mcpServers(process.env.KALYPSO_MCP, path.dirname(KEY_FILE), (text) => emit({ t: "status", text }));
if (servers) {
  const file = path.join(STATE, "mcp.json");
  fs.writeFileSync(file, JSON.stringify({ mcpServers: servers }), { mode: 0o600 });
  args.push("--mcp-config", file);
}

const env = {
  ...process.env,
  ANTHROPIC_BASE_URL: `${gw.base}/anthropic`,
  ANTHROPIC_API_KEY: gw.key,
  HOME: home,
  CLAUDE_CONFIG_DIR: configDir,
  KALYPSO_HOOK_URL: hookUrl,
  IS_SANDBOX: "1",
  DISABLE_TELEMETRY: "1",
  DISABLE_ERROR_REPORTING: "1",
  DISABLE_AUTOUPDATER: "1",
  CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
};
// Only the gateway key: no other way to sign in.
for (const k of ["ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "CLAUDE_CODE_USE_VERTEX"]) delete env[k];

let claude;
try {
  claude = spawn(CLAUDE, args, { cwd: workDir, env, stdio: ["pipe", "pipe", "pipe"] });
} catch (e) {
  fail(`Claude Code could not start: ${e.message}`, 64);
}
claude.on("error", (e) =>
  fail(e.code === "ENOENT" ? "The sandbox image has no Claude Code. Use ghcr.io/kalyppso/agent-runner:latest, or an image built FROM it." : `Claude Code could not start: ${e.message}`, 64),
);

/** Strings over MAX_TEXT are cut, so a line stays well under KALYPSO's line limit. */
function clipDeep(v) {
  if (typeof v === "string") return v.length > MAX_TEXT ? v.slice(0, MAX_TEXT) + ` … (${v.length - MAX_TEXT} more characters)` : v;
  if (Array.isArray(v)) return v.map(clipDeep);
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, clipDeep(x)]));
  return v;
}

/** A Claude Code line, without what KALYPSO doesn't show. */
function compact(m) {
  if (m.type === "system" && m.subtype === "init") {
    const tools = Array.isArray(m.tools) ? m.tools : [];
    return { type: "system", subtype: "init", session_id: m.session_id, model: m.model, tools: tools.length, resumed: !!resume, version: m.claude_code_version };
  }
  // The tool's raw result repeats what the message already says.
  const { tool_use_result: _, ...rest } = m;
  return clipDeep(rest);
}

let refused = false;
readline.createInterface({ input: claude.stdout }).on("line", (line) => {
  let m;
  try {
    m = JSON.parse(line);
  } catch {
    if (line.trim()) emit({ t: "output", text: line });
    return;
  }
  if (m.type === "system" && m.subtype === "init" && m.session_id) fs.writeFileSync(sessionFile, m.session_id);
  if (m.type === "system" && m.subtype === "init" && m.mcp_servers?.length) {
    const count = (name) => (m.tools ?? []).filter((t) => t.startsWith(`mcp__${name}__`)).length;
    emit({ t: "mcp", text: JSON.stringify(m.mcp_servers.map((s) => ({ name: s.name, ok: s.status === "connected", tools: count(s.name), ...(s.status === "connected" ? {} : { error: s.status }) }))) });
  }
  if (m.type === "system" && m.subtype === "api_retry" && (m.error_status === 401 || m.error_status === 403)) {
    // A refused key won't fix itself: say so at once instead of retrying for minutes.
    emit({ t: "error", text: `The model provider refused KALYPSO's request (${m.error_status}). Check the provider key in the Vault page (gateway scope), for example ANTHROPIC_API_KEY.` });
    refused = true;
    claude.kill("SIGTERM");
    return;
  }
  process.stdout.write(JSON.stringify(compact(m)) + "\n");
});
// What Claude Code says on stderr is shown as plain output.
readline.createInterface({ input: claude.stderr }).on("line", (line) => line.trim() && emit({ t: "output", text: line.slice(0, 2000) }));

// Messages: the agent's task first, then whatever arrives on stdin, until stdin closes.
const send = (text) => claude.stdin.write(JSON.stringify({ type: "user", message: { role: "user", content: text } }) + "\n");
claude.stdin.on("error", () => {});
const task = (process.env.KALYPSO_TASK || "").trim();
if (task) send(task);
{
  const rl = readline.createInterface({ input: process.stdin });
  rl.on("line", (line) => {
    if (!line.trim()) return;
    try {
      const m = JSON.parse(line);
      if (m.type === "message" && typeof m.text === "string" && m.text.trim()) send(m.text);
    } catch {
      send(line); // a plain line is a message too
    }
  });
  // stdin closed: the conversation is over once Claude Code finishes what it has.
  rl.on("close", () => claude.stdin.end());
}

// Stopping the agent stops Claude Code with it.
for (const sig of ["SIGTERM", "SIGINT", "SIGHUP"]) process.on(sig, () => claude.kill(sig));

claude.on("exit", (code, signal) => {
  hooks.close();
  gw.shim?.close();
  if (code && !refused) emit({ t: "error", text: `Claude Code stopped (exit ${code}).` });
  // 64 means "this image has no runner" to the supervisor, which then stops retrying: never pass it on.
  process.exit(refused ? 3 : code === 64 ? 1 : code ?? (signal ? 1 : 0));
});
