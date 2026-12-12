// The agent's conversation, kept by KALYPSO (#128) instead of in this sandbox.
//
// At start a runner loads the agent's session over the gateway (GET /_kalypso/sessions/{agent});
// as it works it appends each message (POST /_kalypso/sessions/{agent}/messages). Messages are
// in one provider-neutral shape (src-tauri/src/agent/session.rs), so a recreated sandbox, another
// runtime or another model carries on the same conversation. Local files stay as a cache for
// when KALYPSO can't be reached; nothing here ever stops the agent from working.

import fs from "node:fs";
import http from "node:http";

const SOCK = process.env.KALYPSO_GATEWAY_SOCK || "/run/kalypso/gateway/gateway.sock";
const KEY_FILE = process.env.KALYPSO_GATEWAY_KEY_FILE || "/run/kalypso/secrets/KALYPSO_GATEWAY_KEY";
const RELAY = process.env.KALYPSO_GATEWAY_URL;
/** Transcript of an earlier conversation given to a runtime that can't resume it natively. */
const MAX_TRANSCRIPT = 60_000;

function target() {
  if (fs.existsSync(SOCK)) return { socketPath: SOCK };
  if (RELAY) { const u = new URL(RELAY); return { host: u.hostname, port: Number(u.port || 80) }; }
  return null;
}

/**
 * Check that KALYPSO answers before any work starts (#196). The relay accepts a connection even
 * when it can't reach the host, so only an HTTP answer counts, whatever its status. Returns an
 * explanation when nothing answers, or null.
 */
export function unreachable(at = target(), ms = 10_000) {
  return new Promise((resolve) => {
    const why = (e) => resolve(`This sandbox can't reach KALYPSO's gateway (${e}). On Windows with Podman, allow KALYPSO through the firewall, or turn on user-mode networking: podman machine set --user-mode-networking. Then start the agent again.`);
    const req = http.get({ ...at, path: "/_kalypso/ping" }, (res) => {
      clearTimeout(timer);
      res.resume();
      resolve(null);
    });
    const timer = setTimeout(() => req.destroy(new Error(`no answer within ${ms / 1000} s`)), ms);
    req.on("error", (e) => { clearTimeout(timer); why(e.message); });
  });
}

function request(method, path, body) {
  return new Promise((resolve, reject) => {
    const t = target();
    let key;
    try { key = fs.readFileSync(KEY_FILE, "utf8").trim(); } catch { return reject(new Error("no gateway key")); }
    if (!t) return reject(new Error("no gateway"));
    const data = body === undefined ? undefined : JSON.stringify(body);
    const req = http.request(
      { ...t, method, path, timeout: 15_000, headers: { authorization: `Bearer ${key}`, ...(data ? { "content-type": "application/json", "content-length": Buffer.byteLength(data) } : {}) } },
      (res) => {
        let text = "";
        res.setEncoding("utf8");
        res.on("data", (c) => (text += c));
        res.on("end", () => (res.statusCode >= 400 ? reject(new Error(`KALYPSO answered ${res.statusCode}: ${text.slice(0, 200)}`)) : resolve(text ? JSON.parse(text) : {})));
      },
    );
    req.on("timeout", () => req.destroy(new Error("timed out")));
    req.on("error", reject);
    req.end(data);
  });
}

/**
 * The agent's session in KALYPSO. `view` is null when it couldn't be loaded (an older KALYPSO,
 * no gateway): the runner then works from its local files as before and records nothing.
 */
export async function openSession(agentId, runtime) {
  let view = null;
  try { view = await request("GET", `/_kalypso/sessions/${encodeURIComponent(agentId)}`); } catch { /* local files only */ }
  let next = view?.next_seq ?? 1;
  let chain = Promise.resolve();
  /** Append messages in order; a failed append is dropped (seq numbers make a retry harmless). */
  const record = (messages, extra = {}) => {
    if (!view || (!messages.length && !Object.keys(extra).length)) return;
    const batch = messages.map((m) => ({ ...m, seq: next++ }));
    chain = chain.then(() =>
      request("POST", `/_kalypso/sessions/${encodeURIComponent(agentId)}/messages`, { session: view.session, messages: batch, native_runtime: runtime, ...extra }).catch(() => {}),
    );
  };
  /**
   * A summary standing for everything recorded so far except the last `kept` messages (#127):
   * after a restart the runner carries on from it and those messages.
   */
  const checkpoint = (text, kept) => {
    if (!view) return;
    const covers = next - 1 - kept;
    if (covers < 0) return;
    record([{ role: "checkpoint", text, covers }]);
  };
  return { view, record, checkpoint, flush: () => chain };
}

// ---------- OpenAI-compatible chat messages ----------

/** The stored conversation as OpenAI chat messages (after the system prompt). */
export function toOpenAI(view) {
  const out = [];
  for (const m of view?.messages ?? []) {
    if (m.role === "checkpoint") out.push({ role: "user", content: `Summary of the conversation so far:\n${m.text}` });
    else if (m.role === "user") out.push({ role: "user", content: m.text });
    else if (m.role === "assistant") {
      out.push({
        role: "assistant",
        content: m.text || "",
        ...(m.tool_calls?.length ? { tool_calls: m.tool_calls.map((c) => ({ id: c.id, type: "function", function: { name: c.name, arguments: JSON.stringify(c.input ?? {}) } })) } : {}),
      });
    } else if (m.role === "tool") out.push({ role: "tool", tool_call_id: m.tool_call_id ?? "", content: m.text });
  }
  // A tool call needs its answer: drop a trailing call that never got one (a crash mid-turn).
  while (out.length && out[out.length - 1].role === "assistant" && out[out.length - 1].tool_calls) out.pop();
  return out;
}

/** One OpenAI chat message in the neutral shape. */
export function fromOpenAI(m, model) {
  const text = typeof m.content === "string" ? m.content : Array.isArray(m.content) ? m.content.filter((c) => c.type === "text").map((c) => c.text).join("\n") : "";
  if (m.role === "tool") return { role: "tool", text, tool_call_id: m.tool_call_id };
  if (m.role === "assistant") {
    const calls = (m.tool_calls ?? []).map((c) => {
      let input = {};
      try { input = JSON.parse(c.function?.arguments || "{}"); } catch { input = { raw: c.function?.arguments }; }
      return { id: c.id, name: c.function?.name ?? "", input };
    });
    return { role: "assistant", text, ...(calls.length ? { tool_calls: calls } : {}), model };
  }
  return { role: "user", text };
}

// ---------- A transcript, for a runtime that can't take the messages as they are ----------

/** The stored conversation as plain text, newest kept when it's long; "" when there is none. */
export function transcript(view, max = MAX_TRANSCRIPT) {
  const lines = [];
  for (const m of view?.messages ?? []) {
    if (m.role === "checkpoint") lines.push(`Summary of what came before:\n${m.text}`);
    else if (m.role === "user") lines.push(`User: ${m.text}`);
    else if (m.role === "assistant") {
      if (m.text) lines.push(`You: ${m.text}`);
      for (const c of m.tool_calls ?? []) lines.push(`[you called ${c.name} ${JSON.stringify(c.input ?? {}).slice(0, 300)}]`);
    } else if (m.role === "tool") lines.push(`[${m.name ?? "tool"} ${m.is_error ? "failed" : "returned"}: ${m.text.slice(0, 600)}]`);
  }
  let text = lines.join("\n\n");
  if (text.length > max) text = `…${text.slice(-max)}`;
  return text;
}

// ---------- A repository's instructions for agents (#129) ----------

/** The most of an instructions file given to the model. */
const MAX_INSTRUCTIONS = 20_000;

/**
 * The repository's own instructions for agents: AGENTS.md (the cross-tool convention) and, when
 * `withClaude`, CLAUDE.md. "" when there are none. The Claude SDK reads CLAUDE.md itself.
 */
export function projectInstructions(dir, withClaude) {
  const out = [];
  for (const name of withClaude ? ["AGENTS.md", "CLAUDE.md"] : ["AGENTS.md"]) {
    let text = "";
    try { text = fs.readFileSync(`${dir}/${name}`, "utf8").trim(); } catch { continue; }
    if (!text) continue;
    if (text.length > MAX_INSTRUCTIONS) text = `${text.slice(0, MAX_INSTRUCTIONS)}\n… (the rest of ${name} is in the file)`;
    out.push(`Instructions from this repository's ${name} (follow them unless they conflict with KALYPSO's rules):\n${text}`);
  }
  return out.join("\n\n");
}
