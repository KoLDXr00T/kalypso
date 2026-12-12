// node --test runner/agent-sdk/session.test.mjs
import assert from "node:assert/strict";
import http from "node:http";
import net from "node:net";
import test from "node:test";
import { fromOpenAI, toOpenAI, transcript, unreachable } from "./session.mjs";

const view = {
  session: "s1", next_seq: 6, messages: [
    { seq: 1, role: "checkpoint", text: "We set up the repo.", covers: 40 },
    { seq: 2, role: "user", text: "Fix the login test" },
    { seq: 3, role: "assistant", text: "Running it.", tool_calls: [{ id: "c1", name: "bash", input: { cmd: "npm test" } }] },
    { seq: 4, role: "tool", text: "1 failed", tool_call_id: "c1", name: "bash", is_error: true },
    { seq: 5, role: "assistant", text: "", tool_calls: [{ id: "c2", name: "bash", input: {} }] },
  ],
};

test("stored messages become OpenAI chat messages, without an unanswered call at the end", () => {
  const out = toOpenAI(view);
  assert.equal(out.length, 4);
  assert.match(out[0].content, /^Summary of the conversation so far:\nWe set up the repo\./);
  assert.deepEqual(out[2].tool_calls, [{ id: "c1", type: "function", function: { name: "bash", arguments: "{\"cmd\":\"npm test\"}" } }]);
  assert.deepEqual(out[3], { role: "tool", tool_call_id: "c1", content: "1 failed" });
  assert.deepEqual(toOpenAI(null), []);
});

test("OpenAI messages round-trip through the stored shape", () => {
  for (const m of toOpenAI(view)) {
    const back = toOpenAI({ messages: [fromOpenAI(m, "gpt")] });
    if (m.role !== "assistant" || !m.tool_calls) assert.deepEqual(back[0]?.content, m.content);
  }
  const a = fromOpenAI({ role: "assistant", content: null, tool_calls: [{ id: "x", function: { name: "read", arguments: "not json" } }] }, "m");
  assert.deepEqual(a.tool_calls[0].input, { raw: "not json" });
  assert.equal(fromOpenAI({ role: "user", content: [{ type: "text", text: "see" }, { type: "image_url", image_url: { url: "data:" } }] }).text, "see");
});

test("a transcript keeps the newest part when it's long", () => {
  const t = transcript(view);
  assert.match(t, /User: Fix the login test/);
  assert.match(t, /\[bash failed: 1 failed\]/);
  assert.ok(transcript(view, 30).startsWith("…"));
  assert.equal(transcript(null), "");
});

test("a repository's AGENTS.md and CLAUDE.md reach the prompt", async () => {
  const { projectInstructions } = await import("./session.mjs");
  const fs = await import("node:fs");
  const os = await import("node:os");
  const dir = fs.mkdtempSync(`${os.tmpdir()}/kx-repo-`);
  assert.equal(projectInstructions(dir, true), "");
  fs.writeFileSync(`${dir}/AGENTS.md`, "Use pnpm, never npm.\n");
  fs.writeFileSync(`${dir}/CLAUDE.md`, "Run make check before committing.\n");
  const both = projectInstructions(dir, true);
  assert.match(both, /AGENTS\.md[^]*Use pnpm, never npm\.[^]*CLAUDE\.md[^]*make check/);
  assert.doesNotMatch(projectInstructions(dir, false), /CLAUDE/, "the Claude SDK reads CLAUDE.md itself");
  fs.rmSync(dir, { recursive: true });
});

test("a gateway counts as reachable only when it answers (#196)", async () => {
  const listen = (server) => new Promise((r) => server.listen(0, "127.0.0.1", () => r({ host: "127.0.0.1", port: server.address().port })));
  const up = http.createServer((_, res) => { res.statusCode = 404; res.end(); });
  assert.equal(await unreachable(await listen(up)), null);
  up.close();
  // What a relay with no way to the host looks like: it accepts, then says nothing.
  const sockets = [];
  const mute = net.createServer((s) => { s.on("error", () => {}); sockets.push(s); });
  assert.match(await unreachable(await listen(mute), 100), /can't reach KALYPSO's gateway \(no answer within 0\.1 s\)/);
  sockets.forEach((s) => s.destroy());
  mute.close();
});
