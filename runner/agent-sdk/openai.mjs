// KALYPSO agent runner for any OpenAI-compatible model: OpenAI, OpenRouter, Ollama, vLLM,
// LM Studio, or anything else that speaks /chat/completions with tools.
//
//   env     KALYPSO_PROVIDER  the gateway route (openai, openrouter, ollama, …)
//           KALYPSO_MODEL     the model name at that provider
//           KALYPSO_TASK      the first task, KALYPSO_ROLE, KALYPSO_MAX_TURNS, KALYPSO_REPO*
//   stdin   one JSON object per line: {"type":"message","text":"..."}
//   stdout  one JSON event per line: {"t":"ready"|"text"|"tool"|"output"|"policy"|"result"|"error","text":...};
//           "result" also has "ok": false when it stopped at its turn limit
//
// Model calls go through the KALYPSO gateway (socket or relay) with the sandbox's virtual key;
// the provider's real key and base URL are gateway secrets and never enter the sandbox. Every
// tool call is checked by KALYPSO's policy engine first, and a blocked call never runs.

import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import readline from "node:readline";
import { spawn, spawnSync } from "node:child_process";
import { fromOpenAI, openSession, projectInstructions, toOpenAI, unreachable } from "./session.mjs";
import { mcpServers } from "./claude-common.mjs";
import { connectMcp, watchMcp } from "./mcp.mjs";
import { assembleResponse, fromResponse, toResponses, usesResponses } from "./responses.mjs";
import { SUMMARY_PROMPT, afterSummary, clearToolResults, estimate, kTokens, resultLimit, tailStart, thresholds, windowFor } from "./context.mjs";

const SOCK = process.env.KALYPSO_GATEWAY_SOCK || "/run/kalypso/gateway/gateway.sock";
const KEY_FILE = process.env.KALYPSO_GATEWAY_KEY_FILE || "/run/kalypso/secrets/KALYPSO_GATEWAY_KEY";
const AGENT = process.env.KALYPSO_AGENT || "agent";
const AGENT_ID = process.env.KALYPSO_AGENT_ID || "agent";
const PROVIDER = process.env.KALYPSO_PROVIDER || "";
const MODEL = process.env.KALYPSO_MODEL || "";
const STATE = path.join(process.env.KALYPSO_STATE_DIR || "/work/.kalypso", "agents", AGENT_ID);
const MAX_OUT = 20000;
// 0 means no limit; still stop a runaway loop eventually.
const MAX_TURNS = Number(process.env.KALYPSO_MAX_TURNS) || 200;
const WORK = process.env.KALYPSO_REPO_DIR || process.env.KALYPSO_CWD || "/work";

// Partial reply text ("delta") is shown live but never stored: it is gathered for a moment and
// sent as one line, so a fast model doesn't print a line per token. Any other event drops what
// is still gathered, since the full text it belongs to has arrived (or the reply was cut short).
const DELTA_MS = 50;
let gathered = "";
let gatherTimer = null;
const write = (event) => process.stdout.write(JSON.stringify(event) + "\n");
const flushDelta = () => {
  if (gatherTimer) clearTimeout(gatherTimer);
  gatherTimer = null;
  if (gathered) write({ t: "delta", text: gathered });
  gathered = "";
};
const delta = (text) => {
  if (!text) return;
  gathered += text;
  if (gathered.length >= 4000) flushDelta();
  else if (!gatherTimer) gatherTimer = setTimeout(flushDelta, DELTA_MS);
};
const emit = (event) => {
  if (gatherTimer) clearTimeout(gatherTimer);
  gatherTimer = null;
  gathered = "";
  write(event);
};
// The most of a tool's output the model gets: less on a small context window, set below.
let maxOut = MAX_OUT;
const clip = (s, n = maxOut) => (s.length > n ? s.slice(0, n) + `\n… (${s.length - n} more characters)` : s);
const fail = (text, code = 2) => {
  emit({ t: "error", text });
  process.exit(code);
};

// Reasoning effort from the agent's settings, in each provider's own parameter (#138). Models
// with no such control get nothing and run at their default.
const EFFORT = process.env.KALYPSO_EFFORT || "";
function effortParams() {
  if (!EFFORT) return {};
  // These APIs top out at "high".
  const level = ["xhigh", "max"].includes(EFFORT) ? "high" : EFFORT;
  if (PROVIDER === "openai" || PROVIDER === "google") return { reasoning_effort: level };
  if (PROVIDER === "openrouter") return { reasoning: { effort: level } };
  // Groq: only its gpt-oss models take an effort; xAI: grok-3-mini, with low or high only.
  if (PROVIDER === "groq" && /gpt-oss/.test(MODEL)) return { reasoning_effort: level };
  if (PROVIDER === "xai" && /grok-3-mini/.test(MODEL)) return { reasoning_effort: level === "low" ? "low" : "high" };
  return {};
}

// Cache help (#138). OpenAI caches long prompts on its own but routes by `prompt_cache_key` to
// hit reliably; OpenRouter keeps a session on one provider with `session_id`; and Claude and
// Gemini behind OpenRouter only cache what's marked, so the system prompt (sent every turn)
// carries a cache marker. Other providers cache automatically or not at all.
function cacheParams() {
  if (PROVIDER === "openai") return { prompt_cache_key: `kalypso-${AGENT_ID}` };
  if (PROVIDER === "openrouter") return { session_id: `kalypso-${AGENT_ID}` };
  return {};
}
const marks = PROVIDER === "openrouter" && /^(anthropic|google)\//.test(MODEL);
function withCacheMarks(messages) {
  if (!marks) return messages;
  return messages.map((m, i) =>
    i === 0 && m.role === "system" && typeof m.content === "string"
      ? { ...m, content: [{ type: "text", text: m.content, cache_control: { type: "ephemeral" } }] }
      : m,
  );
}

if (!PROVIDER || !MODEL) fail("This agent has no model. Set it as provider/model, for example ollama/llama3.1.");
let key;
try {
  key = fs.readFileSync(KEY_FILE, "utf8").trim();
} catch {
  fail("This sandbox has no KALYPSO gateway key. Restart the sandbox so KALYPSO can deliver one.");
}
const RELAY = process.env.KALYPSO_GATEWAY_URL;
const viaSocket = fs.existsSync(SOCK);
if (!viaSocket && !RELAY) fail("This sandbox has no way to reach the KALYPSO gateway (no socket, no KALYPSO_GATEWAY_URL).");
const target = viaSocket ? { socketPath: SOCK } : (() => { const u = new URL(RELAY); return { host: u.hostname, port: Number(u.port || 80) }; })();
const offline = await unreachable(target);
if (offline) fail(offline);

/** POST JSON to the gateway; resolves to { status, body } (body parsed when it's JSON). */
function post(urlPath, payload, timeoutMs = 600_000) {
  return new Promise((resolve, reject) => {
    const body = JSON.stringify(payload);
    const req = http.request(
      { ...target, path: urlPath, method: "POST", headers: { authorization: `Bearer ${key}`, "content-type": "application/json", "content-length": Buffer.byteLength(body) } },
      (res) => {
        let data = "";
        res.setEncoding("utf8");
        res.on("data", (c) => (data += c));
        res.on("end", () => {
          let parsed = data;
          try { parsed = JSON.parse(data); } catch { /* not JSON: keep the text */ }
          resolve({ status: res.statusCode, body: parsed, headers: res.headers });
        });
      },
    );
    req.setTimeout(timeoutMs, () => req.destroy(new Error(`no answer within ${Math.round(timeoutMs / 1000)} s`)));
    req.on("error", reject);
    req.end(body);
  });
}

/**
 * Chat Completions chunks (`stream: true`), put back together as the one message a plain call
 * returns: `{ choices: [{ message }], usage }`. Each piece of text also goes to `onText`.
 */
export function assemble() {
  const message = { role: "assistant", content: "", tool_calls: [] };
  let usage;
  let finish;
  return {
    chunk(c, onText) {
      if (c?.usage) usage = c.usage;
      finish = c?.choices?.[0]?.finish_reason ?? finish;
      const d = c?.choices?.[0]?.delta;
      if (!d) return;
      if (typeof d.content === "string" && d.content) {
        message.content += d.content;
        onText?.(d.content);
      }
      for (const t of d.tool_calls ?? []) {
        const i = Number.isInteger(t.index) ? t.index : message.tool_calls.length;
        const call = (message.tool_calls[i] ??= { id: "", type: "function", function: { name: "", arguments: "" } });
        if (t.id) call.id = t.id;
        if (t.function?.name) call.function.name += t.function.name;
        if (t.function?.arguments) call.function.arguments += t.function.arguments;
        // Gemini signs its reasoning on each tool call; the signature must go back unchanged, or
        // the next turn starts its thinking over (#138).
        if (t.extra_content) call.extra_content = t.extra_content;
      }
    },
    done() {
      const tool_calls = message.tool_calls.filter(Boolean);
      return { choices: [{ finish_reason: finish, message: { role: "assistant", content: message.content || null, ...(tool_calls.length ? { tool_calls } : {}) } }], ...(usage ? { usage } : {}) };
    },
  };
}

/** A streamed model call: like post(), but text goes to `onText` as it arrives. Errors answer as plain JSON. */
function postStream(urlPath, payload, onText, parts = assemble(), timeoutMs = 600_000) {
  return new Promise((resolve, reject) => {
    const body = JSON.stringify({ ...payload, stream: true });
    const req = http.request(
      { ...target, path: urlPath, method: "POST", headers: { authorization: `Bearer ${key}`, "content-type": "application/json", "content-length": Buffer.byteLength(body) } },
      (res) => {
        res.setEncoding("utf8");
        const sse = res.statusCode === 200 && /event-stream/.test(String(res.headers["content-type"] ?? ""));
        let data = "";
        let buf = "";
        res.on("data", (c) => {
          if (!sse) return void (data += c);
          buf += c;
          let nl;
          while ((nl = buf.indexOf("\n")) >= 0) {
            const line = buf.slice(0, nl).trim();
            buf = buf.slice(nl + 1);
            if (!line.startsWith("data:")) continue;
            const v = line.slice(5).trim();
            if (!v || v === "[DONE]") continue;
            try { parts.chunk(JSON.parse(v), onText); } catch { /* a line that isn't JSON: skip it */ }
          }
        });
        res.on("end", () => {
          if (sse) {
            try { return resolve({ status: 200, body: parts.done(), headers: res.headers }); } catch (e) { return reject(e); }
          }
          let parsed = data;
          try { parsed = JSON.parse(data); } catch { /* not JSON: keep the text */ }
          resolve({ status: res.statusCode, body: parsed, headers: res.headers });
        });
      },
    );
    req.setTimeout(timeoutMs, () => req.destroy(new Error(`no answer within ${Math.round(timeoutMs / 1000)} s`)));
    req.on("error", reject);
    req.end(body);
  });
}

/** Ask KALYPSO whether a tool call may run. Fails closed. */
async function check(call) {
  try {
    const { status, body } = await post("/_kalypso/policy/check", call, 3_600_000);
    if (status !== 200 || typeof body !== "object") return { decision: "deny", reason: `KALYPSO could not check this call (${status})` };
    return body;
  } catch (e) {
    return { decision: "deny", reason: `KALYPSO's policy check is unreachable: ${e.message}` };
  }
}

// ---------- Tools ----------

const inWork = (p) => path.resolve(WORK, String(p ?? "."));

const TOOLS = [
  {
    name: "bash",
    description: "Run a shell command in the sandbox (bash). Returns its output and exit code. Use it to run tests, git, build tools and so on.",
    parameters: { type: "object", properties: { command: { type: "string" }, timeout_seconds: { type: "integer", description: "default 120, at most 1800" } }, required: ["command"] },
    policy: (a) => ({ kind: "bash", command: a.command }),
    summary: (a) => a.command,
    run: (a) => new Promise((resolve) => {
      const limit = Math.min(Math.max(Number(a.timeout_seconds) || 120, 1), 1800) * 1000;
      const child = spawn("/bin/bash", ["-lc", String(a.command ?? "")], { cwd: WORK, env: process.env });
      let out = "";
      const add = (c) => { if (out.length < MAX_OUT * 2) out += c; };
      child.stdout.on("data", add);
      child.stderr.on("data", add);
      const timer = setTimeout(() => { child.kill("SIGKILL"); add(`\n(stopped after ${limit / 1000} s)`); }, limit);
      child.on("close", (code) => { clearTimeout(timer); resolve(`${clip(out) || "(no output)"}\n[exit ${code}]`); });
      child.on("error", (e) => { clearTimeout(timer); resolve(`could not run: ${e.message}`); });
    }),
  },
  {
    name: "read_file",
    description: "Read a file: text, an image (png, jpg, gif, webp: you'll see it) or a PDF (its text). Paths are relative to your working directory unless absolute.",
    parameters: { type: "object", properties: { path: { type: "string" }, offset: { type: "integer", description: "first line, from 1" }, limit: { type: "integer", description: "how many lines" } }, required: ["path"] },
    policy: (a) => ({ kind: "file_read", path: inWork(a.path) }),
    summary: (a) => a.path,
    run: async (a) => {
      const file = inWork(a.path);
      const ext = path.extname(file).toLowerCase();
      if (IMAGE_TYPES[ext]) {
        const bytes = fs.readFileSync(file);
        if (bytes.length > MAX_IMAGE) return `${a.path} is ${Math.round(bytes.length / 1024 / 1024)} MB; images up to ${MAX_IMAGE / 1024 / 1024} MB can be looked at.`;
        images.push({ path: a.path, url: `data:${IMAGE_TYPES[ext]};base64,${bytes.toString("base64")}` });
        return `Opened the image ${a.path}. It follows this message, for you to look at.`;
      }
      if (ext === ".pdf") {
        const out = spawnSync("pdftotext", ["-layout", file, "-"], { encoding: "utf8", maxBuffer: 20 * 1024 * 1024 });
        if (out.status === 0 && out.stdout.trim()) return clip(out.stdout);
        return `${a.path} is a PDF and this sandbox has no PDF reader (pdftotext). Ask for it to be installed, or for a model that reads PDFs directly.`;
      }
      const lines = fs.readFileSync(file, "utf8").split("\n");
      const from = Math.max(Number(a.offset) || 1, 1) - 1;
      const to = a.limit ? from + Number(a.limit) : lines.length;
      return clip(lines.slice(from, to).map((l, i) => `${from + i + 1}\t${l}`).join("\n"));
    },
  },
  {
    name: "write_file",
    description: "Create or overwrite a file with this content.",
    parameters: { type: "object", properties: { path: { type: "string" }, content: { type: "string" } }, required: ["path", "content"] },
    policy: (a) => ({ kind: "file_write", path: inWork(a.path), content: String(a.content ?? "") }),
    summary: (a) => a.path,
    run: async (a) => {
      fs.mkdirSync(path.dirname(inWork(a.path)), { recursive: true });
      fs.writeFileSync(inWork(a.path), String(a.content ?? ""));
      return `wrote ${inWork(a.path)} (${Buffer.byteLength(String(a.content ?? ""))} bytes)`;
    },
  },
  {
    name: "edit_file",
    description: "Replace one exact piece of text in a file with another. old_text must appear exactly once.",
    parameters: { type: "object", properties: { path: { type: "string" }, old_text: { type: "string" }, new_text: { type: "string" } }, required: ["path", "old_text", "new_text"] },
    policy: (a) => ({ kind: "file_write", path: inWork(a.path), content: String(a.new_text ?? "") }),
    summary: (a) => a.path,
    run: async (a) => {
      const file = inWork(a.path);
      const text = fs.readFileSync(file, "utf8");
      const n = text.split(String(a.old_text)).length - 1;
      if (n !== 1) return `not changed: old_text appears ${n} times in ${file} (it must appear exactly once)`;
      fs.writeFileSync(file, text.replace(String(a.old_text), () => String(a.new_text ?? "")));
      return `edited ${file}`;
    },
  },
  {
    name: "list_files",
    description: "List a directory's entries (directories end with /).",
    parameters: { type: "object", properties: { path: { type: "string", description: "default: your working directory" } } },
    policy: (a) => ({ kind: "file_read", path: inWork(a.path) }),
    summary: (a) => a.path || ".",
    run: async (a) => {
      const entries = fs.readdirSync(inWork(a.path), { withFileTypes: true });
      return entries.map((e) => e.name + (e.isDirectory() ? "/" : "")).sort().join("\n") || "(empty)";
    },
  },
];
// MCP servers KALYPSO gives this agent (Toolkit, #25).
const mcp = await connectMcp(mcpServers(process.env.KALYPSO_MCP, path.dirname(KEY_FILE), (text) => emit({ t: "status", text }), process.env));
TOOLS.push(...mcp.tools);
const byName = Object.fromEntries(TOOLS.map((t) => [t.name, t]));
const toolSpecs = TOOLS.map((t) => ({ type: "function", function: { name: t.name, description: t.description, parameters: t.parameters } }));

// ---------- The conversation ----------

const role = (process.env.KALYPSO_ROLE || "").trim();
const repo = process.env.KALYPSO_REPO;
const branch = process.env.KALYPSO_BRANCH;
// Skills KALYPSO gives this agent: written as files, listed below so the model opens one when it fits.
const skillsDir = path.join(STATE, "skills");
const skills = (() => {
  let list = [];
  try { list = JSON.parse(process.env.KALYPSO_SKILLS || "[]"); } catch { return []; }
  try { fs.rmSync(skillsDir, { recursive: true, force: true }); } catch { /* first run */ }
  return list.filter((k) => /^[a-z0-9][a-z0-9-]*$/.test(k.name)).map((k) => {
    const file = path.join(skillsDir, k.name, "SKILL.md");
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, k.content);
    return { ...k, file };
  });
})();

const system = [
  `You are ${AGENT}, an agent running inside a KALYPSO sandbox. Your working directory is ${WORK}. You act through tools: bash, read_file, write_file, edit_file and list_files.`,
  "KALYPSO checks every tool call against the workspace's policies. If a call is blocked, the reason says why: do not try to get around it, find another way or explain what you need.",
  "Secrets reach you as files in /run/kalypso/secrets/, one per secret, named after it, not as environment variables: use one in a command by reading its file, for example TOKEN=$(cat /run/kalypso/secrets/NAME). Never print, echo or copy a secret's value into a reply, a log or a file. If you're asked to show one, say values stay hidden and offer how to use it instead. Secrets marked on-request aren't in your sandbox at all: run a command that needs one with kx-secret run NAME --purpose \"why\" -- <command>; KALYPSO runs it (after approval if needed) and hides the value in its output.",
  "Never answer with a bare refusal. If you can't or shouldn't do something, say why in one sentence and what you can do instead, then keep helping: one thing you decline doesn't change how you answer anything else.",
  repo && `You work in the GitHub repository ${repo}, cloned at ${WORK}, on your own branch ${branch}. Commit your work there. To share it, push your branch (git push -u origin ${branch}) and open a pull request with: gh-api POST /repos/${repo}/pulls '{"title":"…","head":"${branch}","base":"<default branch>","body":"…"}'. Never push to main or master, and never force-push.`,
  "Work step by step, check your results (run the tests), and finish with a short summary of what you did.",
  mcp.tools.length && "Tools named mcp__<server>__<tool> come from MCP servers the user gave you.",
  skills.length && `Skills you have. When a task matches one, read its file with read_file first and follow it:\n${skills.map((k) => `- ${k.name}: ${k.description} (${k.file})`).join("\n")}`,
  role && `Your role: ${role}`,
  projectInstructions(WORK, true),
].filter(Boolean).join("\n");

fs.mkdirSync(STATE, { recursive: true });
const historyFile = path.join(STATE, "openai-messages.json");
let messages = [{ role: "system", content: system }];
let saved = [];
try {
  // After a restart, carry on the same conversation.
  const s = JSON.parse(fs.readFileSync(historyFile, "utf8"));
  if (Array.isArray(s)) saved = s.filter((m) => m.role !== "system");
} catch { /* first run */ }
// KALYPSO's copy of the conversation wins (#128): it survives the sandbox, and another runtime or
// model may have added to it. The local file is the fallback when KALYPSO can't be reached.
const store = await openSession(AGENT_ID, "openai");
const kept = toOpenAI(store.view);
if (kept.length) messages.push(...kept);
else {
  messages.push(...saved);
  // A conversation from before KALYPSO kept sessions: hand it over once.
  if (saved.length) store.record(saved.map((m) => fromOpenAI(m, MODEL)));
}
let synced = messages.length;

// Context management (#127): the window, the two thresholds, and the last prompt's real size.
const WINDOW = await windowFor(PROVIDER, MODEL, { ask: () => ask(`/${PROVIDER}/models`) });
maxOut = resultLimit(WINDOW, MAX_OUT);
const LIMITS = thresholds(WINDOW);
let promptTokens = 0;

/** GET from the gateway, or null: only for things it can do without. */
function ask(urlPath) {
  return new Promise((resolve) => {
    const req = http.get({ ...target, path: urlPath, headers: { authorization: `Bearer ${key}` }, timeout: 5_000 }, (res) => {
      let data = "";
      res.on("data", (c) => (data += c));
      res.on("end", () => { try { resolve(JSON.parse(data)); } catch { resolve(null); } });
    });
    req.on("timeout", () => req.destroy());
    req.on("error", () => resolve(null));
  });
}

/** Before each model call: clear old tool output, then summarize, when the prompt gets too big. */
async function manageContext() {
  let used = Math.max(promptTokens, estimate(messages));
  if (used < LIMITS.clearAt) return;
  const c = clearToolResults(messages, LIMITS.keep);
  // Clearing rewrites the cached prefix: only worth it when it frees a good share.
  if (c.cleared && c.freed >= Math.max(Math.min(5_000, WINDOW * 0.05), used * 0.1)) {
    messages = c.messages;
    used = Math.max(0, used - c.freed);
    promptTokens = 0;
    emit({ t: "status", text: `Cleared ${c.cleared} old tool result${c.cleared === 1 ? "" : "s"} to stay within the context (about ${kTokens(c.freed)} tokens freed; KALYPSO keeps the full history)` });
  }
  if (used < LIMITS.compactAt) return;
  const start = tailStart(messages, undefined, LIMITS.compactAt);
  if (start < 0) return;
  save();
  emit({ t: "status", text: `Summarizing the conversation to carry on (about ${kTokens(used)} tokens of ${kTokens(WINDOW)})` });
  let res;
  try {
    res = await complete({ model: MODEL, messages: withCacheMarks([...messages.slice(0, start), { role: "user", content: SUMMARY_PROMPT }]), ...effortParams(), ...cacheParams() });
  } catch (e) {
    return emit({ t: "status", text: `Couldn't summarize (${e.message}); carrying on as it is` });
  }
  const summary = res.status === 200 ? res.body?.choices?.[0]?.message?.content?.trim() : "";
  if (!summary) return emit({ t: "status", text: `Couldn't summarize (${modelError(res.status, res.body)}); carrying on as it is` });
  const tail = messages.slice(start);
  messages = afterSummary(messages[0], summary, tail);
  shownAt = -1;
  store.checkpoint(summary, tail.length);
  synced = messages.length;
  promptTokens = 0;
  const now = estimate(messages);
  emit({ t: "status", text: `Summarized: about ${kTokens(used)} → ${kTokens(now)} tokens. KALYPSO keeps the full history.` });
  store.record([], { context_tokens: now, context_window: WINDOW });
}

const save = () => {
  try { fs.writeFileSync(historyFile, JSON.stringify(messages.slice(1))); } catch { /* best effort */ }
  store.record(messages.slice(synced).map((m) => fromOpenAI(m, MODEL)), { model: `${PROVIDER}/${MODEL}` });
  synced = messages.length;
};

function modelError(status, body) {
  const msg = typeof body === "object" ? body?.error?.message ?? body?.error ?? body?.message ?? JSON.stringify(body) : String(body);
  if (status === 401) return `The gateway has no working key for ${PROVIDER}: ${msg}. Add ${PROVIDER.toUpperCase().replace(/-/g, "_")}_API_KEY (gateway scope) in the Vault page.`;
  if (status === 400 && /BASE_URL/.test(msg)) return `${msg}. Add ${PROVIDER.toUpperCase().replace(/-/g, "_")}_BASE_URL (gateway scope) in the Vault page, for example http://localhost:11434/v1 for Ollama on this machine.`;
  if (status === 402) return `Budget: ${msg}`;
  if (status === 429) return `${PROVIDER} kept rate limiting after ${MAX_ATTEMPTS} tries: ${msg}`;
  return `${PROVIDER} answered ${status}: ${msg}`;
}

// Images opened with read_file this turn: shown to the model in one message after the tool results
// (tool results can only be text). Once the model has seen them they're replaced with a note, so
// they aren't sent again with every later request.
const IMAGE_TYPES = { ".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".gif": "image/gif", ".webp": "image/webp" };
const MAX_IMAGE = 5 * 1024 * 1024;
let images = [];
let shownAt = -1;

// Rate limits and overloaded servers pass: wait as long as the provider asks, then try again.
const RETRY = new Set([408, 409, 425, 429, 500, 502, 503, 504, 529]);
const MAX_ATTEMPTS = 8;
const MAX_WAIT_MS = 120_000;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** How long the provider asked us to wait, in ms: retry-after, its rate-limit reset headers, or "try again in 10.8s". */
function waitFor(res, attempt) {
  const h = res.headers ?? {};
  const after = Number(h["retry-after"]);
  if (Number.isFinite(after) && after >= 0) return after * 1000;
  const msg = typeof res.body === "object" ? JSON.stringify(res.body) : String(res.body ?? "");
  const m = msg.match(/try again in\s+(?:(\d+)m)?\s*([\d.]+)\s*(ms|s)\b/i);
  if (m) return (Number(m[1] || 0) * 60 + (m[3] === "ms" ? Number(m[2]) / 1000 : Number(m[2]))) * 1000;
  for (const k of ["x-ratelimit-reset-tokens", "x-ratelimit-reset-requests", "x-ratelimit-reset"]) {
    const v = String(h[k] ?? "").match(/^(?:(\d+)m)?([\d.]+)(ms|s)?$/);
    if (v) return (Number(v[1] || 0) * 60 + (v[3] === "ms" ? Number(v[2]) / 1000 : Number(v[2]))) * 1000;
  }
  return Math.min(2000 * 2 ** (attempt - 1), 60_000);
}

/** One model call, retried through rate limits and passing server errors, saying so in the transcript. */
// Replies stream in; a provider that refuses streaming gets plain calls from then on.
let streaming = process.env.KALYPSO_STREAM !== "0";
// OpenAI's reasoning models use the Responses API; a server behind OPENAI_BASE_URL that doesn't
// have it gets Chat Completions from then on.
let responses = usesResponses(PROVIDER, MODEL);
async function call(payload) {
  if (responses) {
    const p = toResponses(payload);
    const url = `/${PROVIDER}/responses`;
    let res = streaming ? await postStream(url, p, delta, assembleResponse()) : await post(url, p);
    if (streaming && res.status === 400 && /stream/i.test(JSON.stringify(res.body ?? ""))) {
      streaming = false;
      res = await post(url, p);
    }
    if (res.status === 404 && !/model/i.test(JSON.stringify(res.body ?? ""))) responses = false;
    else return res.status === 200 && res.body?.output ? { ...res, body: fromResponse(res.body) } : res;
  }
  // Only the Responses API knows `items`.
  payload = { ...payload, messages: payload.messages.map(({ items: _, ...m }) => m) };
  if (!streaming) return post(`/${PROVIDER}/chat/completions`, payload);
  const res = await postStream(`/${PROVIDER}/chat/completions`, payload, delta);
  if (res.status === 400 && /stream/i.test(JSON.stringify(res.body ?? ""))) {
    streaming = false;
    return post(`/${PROVIDER}/chat/completions`, payload);
  }
  return res;
}

async function complete(payload) {
  for (let attempt = 1; ; attempt++) {
    const res = await call(payload);
    if (res.status === 200 || !RETRY.has(res.status) || attempt >= MAX_ATTEMPTS) return res;
    // A little extra, and a little jitter, so parallel agents don't all come back at once.
    const wait = Math.min(MAX_WAIT_MS, Math.ceil(waitFor(res, attempt) + 500 + Math.random() * 1000));
    const why = res.status === 429 ? `${PROVIDER} is rate limiting` : `${PROVIDER} answered ${res.status}`;
    emit({ t: "status", text: `${why}; trying again in ${Math.round(wait / 1000)} s (attempt ${attempt + 1} of ${MAX_ATTEMPTS})` });
    await sleep(wait);
  }
}

async function work(task) {
  messages.push({ role: "user", content: task });
  let turns = 0;
  // Set when the model stops on its own, before the turn limit.
  let finished = false;
  const tokens = { in: 0, out: 0 };
  while (turns < MAX_TURNS) {
    turns++;
    await manageContext();
    let res;
    try {
      res = await complete({ model: MODEL, messages: withCacheMarks(messages), tools: toolSpecs, tool_choice: "auto", ...effortParams(), ...cacheParams() });
    } catch (e) {
      emit({ t: "error", text: `Couldn't reach the model through KALYPSO: ${e.message}` });
      return;
    }
    if (res.status !== 200 || typeof res.body !== "object") {
      emit({ t: "error", text: modelError(res.status, res.body) });
      return;
    }
    if (shownAt >= 0 && Array.isArray(messages[shownAt]?.content)) {
      messages[shownAt] = { role: "user", content: `${messages[shownAt].content[0].text} (shown earlier; open them again to look again)` };
      shownAt = -1;
    }
    tokens.in += res.body.usage?.prompt_tokens ?? 0;
    promptTokens = res.body.usage?.prompt_tokens ?? estimate(messages);
    store.record([], { context_tokens: promptTokens, context_window: WINDOW });
    tokens.out += res.body.usage?.completion_tokens ?? 0;
    const msg = res.body.choices?.[0]?.message;
    if (!msg) {
      emit({ t: "error", text: `${PROVIDER} answered without a message.` });
      return;
    }
    // Keep only what the API accepts back.
    messages.push({ role: "assistant", content: msg.content ?? "", ...(msg.tool_calls?.length ? { tool_calls: msg.tool_calls } : {}), ...(msg.items ? { items: msg.items } : {}) });
    if (res.body.choices[0].finish_reason === "length" && !msg.content?.trim() && !msg.tool_calls?.length) {
      emit({ t: "error", text: `${MODEL} used its whole output limit thinking and didn't answer. Lower this agent's effort, or split the work into smaller steps.` });
      messages.pop();
      save();
      return;
    }
    if (msg.content?.trim()) emit({ t: "text", text: msg.content.trim() });
    const calls = msg.tool_calls ?? [];
    if (!calls.length) { finished = true; break; }
    for (const call of calls) {
      const tool = byName[call.function?.name];
      let args = {};
      try { args = JSON.parse(call.function?.arguments || "{}"); } catch { /* left empty: the tool reports what's missing */ }
      let result;
      if (!tool) {
        result = `There is no tool called ${call.function?.name}. Use one of: ${TOOLS.map((t) => t.name).join(", ")}.`;
      } else {
        const label = `${tool.name}  ${String(tool.summary(args) ?? "").split("\n")[0].slice(0, 300)}`;
        emit({ t: "tool", text: label });
        const d = await check(tool.policy(args));
        for (const w of d.warnings ?? []) emit({ t: "policy", text: `Warning: ${w}` });
        if (d.decision === "deny") {
          const reason = d.reason || "Blocked by a KALYPSO policy.";
          emit({ t: "policy", text: `Blocked ${label}: ${reason}` });
          result = `Blocked by KALYPSO: ${reason}`;
        } else {
          try {
            result = await tool.run(args);
          } catch (e) {
            result = `failed: ${e.message}`;
          }
          emit({ t: "output", text: clip(result, 4000) });
        }
      }
      messages.push({ role: "tool", tool_call_id: call.id, content: clip(String(result)) });
    }
    if (images.length) {
      messages.push({ role: "user", content: [{ type: "text", text: `The image${images.length === 1 ? "" : "s"} you opened: ${images.map((i) => i.path).join(", ")}` }, ...images.map((i) => ({ type: "image_url", image_url: { url: i.url } }))] });
      shownAt = messages.length - 1;
      images = [];
    }
    save();
  }
  save();
  const used = tokens.in || tokens.out ? ` · ${tokens.in.toLocaleString()} in, ${tokens.out.toLocaleString()} out tokens` : "";
  // ok:false tells KALYPSO the work isn't finished, so the Board doesn't send it to review.
  emit({ t: "result", ok: finished, text: finished ? `Done · ${turns} turn${turns === 1 ? "" : "s"}${used}` : `Stopped at its limit of ${MAX_TURNS} turns${used}` });
}

if (process.env.KALYPSO_MCP) watchMcp(mcp.check, emit);
emit({ t: "ready", text: `${PROVIDER}/${MODEL} · ${TOOLS.length} tools` });

// The task first, then whatever arrives on stdin, one at a time, until stdin closes.
const queue = [];
let busy = false;
const next = async () => {
  if (busy || !queue.length) return;
  busy = true;
  await work(queue.shift());
  busy = false;
  next();
};
const task = (process.env.KALYPSO_TASK || "").trim();
if (task) queue.push(task);
next();
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  try {
    const m = JSON.parse(line);
    if (m?.type === "message" && String(m.text ?? "").trim()) { queue.push(String(m.text)); next(); }
  } catch { /* not a message */ }
});
rl.on("close", async () => {
  while (busy || queue.length) await new Promise((r) => setTimeout(r, 200));
  await store.flush();
  await mcp.close();
  process.exit(0);
});
