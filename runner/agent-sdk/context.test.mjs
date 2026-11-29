// node --test runner/agent-sdk/context.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { afterSummary, clearToolResults, estimate, tailStart, thresholds, windowFor } from "./context.mjs";

test("windows by model, with local servers small and an override", () => {
  assert.equal(windowFor("groq", "openai/gpt-oss-120b", {}), 131_072);
  assert.equal(windowFor("openai", "gpt-4.1-mini", {}), 1_047_576);
  assert.equal(windowFor("ollama", "my-model", {}), 8_192);
  assert.equal(windowFor("someone", "unknown", {}), 128_000);
  assert.equal(windowFor("ollama", "my-model", { KALYPSO_CONTEXT_WINDOW: "32768" }), 32_768);
});

test("big windows hit the cost limit, small ones the share of the window", () => {
  assert.deepEqual(thresholds(1_000_000, {}), { clearAt: 100_000, compactAt: 150_000 });
  assert.deepEqual(thresholds(8_192, {}), { clearAt: 4_915, compactAt: 6_553 });
  assert.deepEqual(thresholds(128_000, { KALYPSO_CLEAR_AT: "50000", KALYPSO_COMPACT_AT: "40000" }), { clearAt: 50_000, compactAt: 50_000 });
});

const call = (id, name) => ({ role: "assistant", content: "", tool_calls: [{ id, type: "function", function: { name, arguments: "{}" } }] });
const result = (id, n) => ({ role: "tool", tool_call_id: id, content: "x".repeat(n) });

test("old tool results become stubs; the last few and everything else stay", () => {
  const msgs = [{ role: "system", content: "s" }, { role: "user", content: "go" }];
  for (let i = 0; i < 8; i++) msgs.push(call(`c${i}`, i % 2 ? "read_file" : "bash"), result(`c${i}`, 8000));
  const before = estimate(msgs);
  const { messages, cleared, freed } = clearToolResults(msgs, 6);
  assert.equal(cleared, 2);
  assert.match(messages[3].content, /^\[cleared: bash output, about 2\.0k tokens/);
  assert.match(messages[5].content, /^\[cleared: read_file output/);
  assert.equal(messages[17].content.length, 8000, "the newest stay");
  assert.ok(freed > 3900 && estimate(messages) < before);
  assert.equal(clearToolResults(messages, 6).cleared, 0, "stubs aren't cleared again");
  assert.equal(messages.length, msgs.length, "no message goes missing, so calls keep their results");
});

test("the kept tail starts at a user turn, and a summary leads into it", () => {
  const msgs = [{ role: "system", content: "s" }, { role: "user", content: "a" }, call("c1", "bash"), result("c1", 10), { role: "user", content: "b" }, call("c2", "bash"), result("c2", 10), { role: "user", content: "c" }];
  assert.equal(tailStart(msgs, 2), 4);
  assert.equal(tailStart(msgs.slice(0, 4), 2), -1, "nothing before the first turn to summarize");
  const next = afterSummary(msgs[0], "Goal: x", msgs.slice(4));
  assert.equal(next.length, 6);
  assert.match(next[1].content, /^Summary of the conversation so far:\nGoal: x/);
  assert.equal(next[2].content, "b");
});
