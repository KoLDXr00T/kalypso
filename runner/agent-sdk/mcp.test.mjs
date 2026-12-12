// node --test runner/agent-sdk/mcp.test.mjs (after npm ci there)
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { connectMcp, listAll, resultText, toolName, watchMcp } from "./mcp.mjs";

const sdk = path.join(path.dirname(fileURLToPath(import.meta.url)), "node_modules/@modelcontextprotocol/sdk/dist/esm");
const SERVER = `
import { Server } from ${JSON.stringify(sdk + "/server/index.js")};
import { StdioServerTransport } from ${JSON.stringify(sdk + "/server/stdio.js")};
import { CallToolRequestSchema, ListToolsRequestSchema } from ${JSON.stringify(sdk + "/types.js")};
const s = new Server({ name: "t", version: "1" }, { capabilities: { tools: {} } });
s.setRequestHandler(ListToolsRequestSchema, async ({ params }) => params?.cursor
  ? { tools: [{ name: "die", inputSchema: { type: "object" } }] }
  : { tools: [{ name: "add", description: "Adds", inputSchema: { type: "object", properties: { a: { type: "number" } } } }], nextCursor: "2" });
s.setRequestHandler(CallToolRequestSchema, async ({ params }) => {
  if (params.name === "die") process.exit(1);
  return { content: [{ type: "text", text: String(params.arguments.a + Number(process.env.PLUS)) }] };
});
await s.connect(new StdioServerTransport());
`;

test("a server's tools become the agent's, and its health is checked", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "kx-mcp-"));
  const file = path.join(dir, "server.mjs");
  fs.writeFileSync(file, SERVER);
  const mcp = await connectMcp({
    calc: { type: "stdio", command: process.execPath, args: [file], env: { ...process.env, PLUS: "2" } },
    gone: { type: "stdio", command: "/no/such/server", args: [], env: {} },
  });
  assert.deepEqual(mcp.tools.map((t) => t.name), ["mcp__calc__add", "mcp__calc__die"]);
  const add = mcp.tools[0];
  assert.deepEqual(add.policy({ a: 1 }), { kind: "mcp", tool: "mcp__calc__add", content: '{"a":1}' });
  assert.ok(add.policy({ a: "x".repeat(9000) + "END" }).content.endsWith('END"}'), "rules see all of it");
  assert.equal(await add.run({ a: 40 }), "42");
  const [calc, gone] = await mcp.check();
  assert.deepEqual(calc, { name: "calc", ok: true, tools: 2 });
  assert.equal(gone.ok, false);
  assert.match(gone.error, /ENOENT/);
  assert.equal((await mcp.check())[0].ok, true);
  await assert.rejects(mcp.tools[1].run({}));
  assert.equal((await mcp.check())[0].ok, false, "a server that died is noticed");
  await mcp.close();
  fs.rmSync(dir, { recursive: true });
});

test("no servers, no tools", async () => {
  const mcp = await connectMcp(undefined);
  assert.deepEqual([mcp.tools, await mcp.check()], [[], []]);
});

test("tool names fit the OpenAI format and stay unique", () => {
  const taken = new Set();
  assert.equal(toolName("docs", "search.all", taken), "mcp__docs__search_all");
  assert.equal(toolName("docs", "search all", taken), "mcp__docs__search_all_2");
  const long = [toolName("s", "x".repeat(90), taken), toolName("s", "x".repeat(91), taken)];
  assert.ok(long.every((n) => n.length <= 64) && long[0] !== long[1]);
});

test("results become text", () => {
  assert.equal(resultText({ content: [{ type: "text", text: "a" }, { type: "image", mimeType: "image/png", data: "" }] }), "a\n[image image/png not shown]");
  assert.equal(resultText({ isError: true, content: [{ type: "text", text: "no" }] }), "failed: no");
  assert.equal(resultText({ structuredContent: { n: 1 } }), '{"n":1}');
});

test("health is reported when it changes", async () => {
  const seen = [];
  const answers = [[{ name: "a", ok: true }], [{ name: "a", ok: true }], [{ name: "a", ok: false }]];
  const stop = watchMcp(async () => answers[0] && (answers.length > 1 ? answers.shift() : answers[0]), (e) => seen.push(e), 5);
  await new Promise((r) => setTimeout(r, 60));
  stop();
  assert.deepEqual(seen.map((e) => JSON.parse(e.text)[0].ok), [true, false]);
});

test("a list of tools that never ends is given up on", async () => {
  const pages = (tools, wait = 0) => ({ listTools: async () => { await new Promise((r) => setTimeout(r, wait)); return { tools, nextCursor: "again" }; } });
  await assert.rejects(listAll(pages([]), 5000), /doesn't end/);
  await assert.rejects(listAll(pages(Array(300).fill({})), 5000), /more than 500 tools/);
  await assert.rejects(listAll(pages([], 20), 50), /within 0.05 s/);
});
