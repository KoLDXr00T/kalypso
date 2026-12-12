// MCP servers for the any-model runner (#25). The Claude runtimes bring their own client; here
// each server's tools become tools of the agent, named mcp__<server>__<tool> as on Claude, so one
// rule covers every runtime. Tools are listed once, at the start: a list that changed mid-run
// would invalidate the prompt cache.

import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { SSEClientTransport } from "@modelcontextprotocol/sdk/client/sse.js";
import { StdioClientTransport } from "@modelcontextprotocol/sdk/client/stdio.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";

/** npx may have to download the server first. */
const START_MS = 60_000;
const CHECK_MS = 15_000;
const CALL_MS = 600_000;

/** A server that keeps sending pages, or thousands of tools, is broken or hostile. */
const MAX_PAGES = 50;
const MAX_TOOLS = 500;

/** Function names are at most 64 characters of [A-Za-z0-9_-] in the OpenAI format. */
export function toolName(server, tool, taken = new Set()) {
  const name = `mcp__${server}__${tool}`.replace(/[^A-Za-z0-9_-]/g, "_").slice(0, 64);
  for (let i = 2, n = name; ; n = `${name.slice(0, 61)}_${i++}`) if (!taken.has(n)) return taken.add(n), n;
}

/** A tool result as text: what the model can read here, and a note for the rest. */
export function resultText(r) {
  const parts = (r.content ?? []).map((c) =>
    c.type === "text" ? c.text : c.type === "resource" && c.resource?.text !== undefined ? c.resource.text : `[${c.type}${c.mimeType ? ` ${c.mimeType}` : ""} not shown]`,
  );
  const text = parts.join("\n") || (r.structuredContent ? JSON.stringify(r.structuredContent) : "(no output)");
  return r.isError ? `failed: ${text}` : text;
}

function transport(s) {
  if (s.type === "stdio") return new StdioClientTransport({ command: s.command, args: s.args, env: s.env, stderr: "ignore" });
  const Kind = s.type === "sse" ? SSEClientTransport : StreamableHTTPClientTransport;
  return new Kind(new URL(s.url), { requestInit: { headers: s.headers } });
}

/** Every page of a server's tools, within `ms` for all of them. */
export async function listAll(client, ms) {
  const until = Date.now() + ms;
  const tools = [];
  let cursor;
  for (let n = 0; n < MAX_PAGES; n++) {
    const left = until - Date.now();
    if (left <= 0) throw new Error(`its tools weren't listed within ${ms / 1000} s`);
    const page = await client.listTools(cursor ? { cursor } : {}, { timeout: left });
    tools.push(...page.tools);
    if (tools.length > MAX_TOOLS) throw new Error(`it has more than ${MAX_TOOLS} tools`);
    if (!page.nextCursor) return tools;
    cursor = page.nextCursor;
  }
  throw new Error("its list of tools doesn't end");
}

/**
 * Start `servers` (as claude-common's mcpServers returns them) side by side. One that doesn't
 * start is reported and left out; it never stops the agent. Returns the agent's extra tools and
 * check(), which asks each server for its tools again and returns [{ name, ok, tools, error }].
 */
export async function connectMcp(servers = {}) {
  const taken = new Set();
  const all = await Promise.all(Object.entries(servers).map(async ([name, s]) => {
    const client = new Client({ name: "kalypso", version: "1" });
    try {
      await client.connect(transport(s), { timeout: START_MS });
      return { name, client, tools: await listAll(client, CHECK_MS) };
    } catch (e) {
      client.close().catch(() => {});
      return { name, error: e.message, tools: [] };
    }
  }));
  const tools = all.flatMap(({ name: server, client, tools: list }) => list.map((t) => {
    const name = toolName(server, t.name, taken);
    return {
      name,
      description: (t.description || t.title || t.name).slice(0, 1024),
      parameters: t.inputSchema ?? { type: "object", properties: {} },
      // All of it: rules must see what the server will. KALYPSO refuses a check that is too large,
      // and a refused check blocks the call.
      policy: (a) => ({ kind: "mcp", tool: `mcp__${server}__${t.name}`, content: JSON.stringify(a ?? {}) }),
      summary: (a) => JSON.stringify(a ?? {}),
      run: async (a) => resultText(await client.callTool({ name: t.name, arguments: a }, undefined, { timeout: CALL_MS, resetTimeoutOnProgress: true })),
    };
  }));
  const report = (s, error) => ({ name: s.name, ok: !error, tools: s.tools.length, ...(error ? { error: String(error).slice(0, 300) } : {}) });
  let first = true;
  const check = () => Promise.all(all.map(async (s) => {
    if (s.error || first) return report(s, s.error);
    try { await listAll(s.client, CHECK_MS); return report(s); } catch (e) { return report(s, e.message); }
  })).finally(() => { first = false; });
  return { tools, check, close: () => Promise.allSettled(all.map((s) => s.client?.close())) };
}

/** Report server health now and every minute (`read` returns the list), when it changed. */
export function watchMcp(read, emit, every = 60_000) {
  let last = "";
  let busy = false;
  const look = async () => {
    if (busy) return;
    busy = true;
    try {
      const servers = await read();
      const now = JSON.stringify(servers);
      if (now !== last) emit({ t: "mcp", text: now });
      last = now;
    } catch { /* asked again in a minute */ } finally { busy = false; }
  };
  look();
  const timer = setInterval(look, every);
  timer.unref();
  return () => clearInterval(timer);
}
