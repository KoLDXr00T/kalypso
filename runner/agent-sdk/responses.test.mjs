// node --test runner/agent-sdk/responses.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { assembleResponse, fromResponse, toResponses, usesResponses } from "./responses.mjs";

test("only OpenAI's own reasoning models", () => {
  for (const m of ["gpt-5", "gpt-5.6-mini", "o3", "o4-mini", "codex-mini-latest"]) assert.ok(usesResponses("openai", m), m);
  for (const [p, m] of [["openai", "gpt-4.1"], ["openai", "gpt-5-chat-latest"], ["openrouter", "openai/gpt-5"], ["groq", "openai/gpt-oss-120b"]]) assert.ok(!usesResponses(p, m), m);
});

test("a turn's reasoning goes back unchanged, before its tool call", () => {
  const output = [
    { type: "reasoning", id: "rs_1", summary: [], encrypted_content: "abc" },
    { type: "function_call", id: "fc_1", call_id: "c1", name: "bash", arguments: "{\"command\":\"ls\"}" },
  ];
  const { message, finish_reason } = fromResponse({ output }).choices[0];
  assert.equal(finish_reason, "tool_calls");
  assert.deepEqual(message.tool_calls, [{ id: "c1", type: "function", function: { name: "bash", arguments: "{\"command\":\"ls\"}" } }]);
  const p = toResponses({
    model: "gpt-5", reasoning_effort: "low", prompt_cache_key: "k",
    tools: [{ type: "function", function: { name: "bash", description: "d", parameters: {} } }],
    messages: [{ role: "system", content: "sys" }, { role: "user", content: "go" }, message, { role: "tool", tool_call_id: "c1", content: "a.txt" }],
  });
  assert.equal(p.instructions, "sys");
  assert.deepEqual(p.input, [{ role: "user", content: "go" }, ...output, { type: "function_call_output", call_id: "c1", output: "a.txt" }]);
  assert.deepEqual([p.reasoning, p.store, p.include, p.prompt_cache_key], [{ effort: "low" }, false, ["reasoning.encrypted_content"], "k"]);
  assert.equal(p.tools[0].name, "bash");
});

test("turns without kept items, and images, translate too", () => {
  const p = toResponses({ model: "o3", messages: [
    { role: "assistant", content: "hi", tool_calls: [{ id: "c", function: { name: "f", arguments: "" } }] },
    { role: "user", content: [{ type: "text", text: "look" }, { type: "image_url", image_url: { url: "data:x" } }] },
  ] });
  assert.deepEqual(p.input, [
    { role: "assistant", content: "hi" },
    { type: "function_call", call_id: "c", name: "f", arguments: "{}" },
    { role: "user", content: [{ type: "input_text", text: "look" }, { type: "input_image", image_url: "data:x" }] },
  ]);
});

test("streams stream, and an unfinished or failed one is an error", () => {
  const said = [];
  const a = assembleResponse();
  a.chunk({ type: "response.output_text.delta", delta: "he" }, (t) => said.push(t));
  a.chunk({ type: "response.output_text.delta", delta: "y" }, (t) => said.push(t));
  assert.throws(() => a.done(), /cut off/);
  a.chunk({ type: "response.completed", response: { output: [{ type: "message", content: [{ type: "output_text", text: "hey" }] }], usage: { input_tokens: 5, output_tokens: 2 } } });
  assert.deepEqual([said.join(""), a.done().choices[0].message.content, a.done().usage.prompt_tokens], ["hey", "hey", 5]);
  const b = assembleResponse();
  b.chunk({ type: "response.failed", response: { error: { message: "overloaded" } } });
  assert.throws(() => b.done(), /overloaded/);
  assert.equal(fromResponse({ status: "incomplete", incomplete_details: { reason: "max_output_tokens" }, output: [] }).choices[0].finish_reason, "length");
});
