// node --test runner/agent-sdk/context.test.mjs
import assert from "node:assert/strict";
import test from "node:test";
import { afterSummary, clearToolResults, estimate, resultLimit, tailStart, thresholds, windowFor } from "./context.mjs";

test("windows by model, with local servers asked, and small without an answer", async () => {
  const env = {};
  assert.equal(await windowFor("groq", "openai/gpt-oss-120b", { env }), 131_072);
  assert.equal(await windowFor("openai", "gpt-4.1-mini", { env }), 1_047_576);
  assert.equal(await windowFor("someone", "unknown", { env }), 128_000);
  assert.equal(await windowFor("ollama", "qwen3", { env }), 8_192, "made for 128K, served with whatever Ollama was set to");
  const vllm = async () => ({ data: [{ id: "other", max_model_len: 1 }, { id: "qwen3", max_model_len: 40_960 }] });
  assert.equal(await windowFor("local", "qwen3", { env, ask: vllm }), 40_960);
  assert.equal(await windowFor("llamacpp", "m", { env, ask: async () => ({ data: [{ id: "m", meta: { n_ctx: 16_384 } }] }) }), 16_384);
  assert.equal(await windowFor("ollama", "my-model", { env: { KALYPSO_CONTEXT_WINDOW: "32768" } }), 32_768);
});

test("a small window is summarized before it is full, in the middle of one task", () => {
  const window = 8_192;
  const limits = thresholds(window, {});
  const size = resultLimit(window, 20_000);
  assert.equal(size, 4_096);
  let msgs = [{ role: "system", content: "s".repeat(4000) }, { role: "user", content: "go" }];
  for (let i = 0; i < 40; i++) {
    msgs.push({ ...call(`c${i}`, "bash"), content: "thinking ".repeat(40) }, result(`c${i}`, size));
    if (estimate(msgs) >= limits.clearAt) msgs = clearToolResults(msgs, limits.keep).messages;
    if (estimate(msgs) >= limits.compactAt) {
      const at = tailStart(msgs);
      assert.ok(at > 1 && msgs[at].role === "assistant", "cut where a step starts, so calls keep their results");
      msgs = afterSummary(msgs[0], "Goal: x", msgs.slice(at));
    }
    assert.ok(estimate(msgs) < window, `step ${i}: ${estimate(msgs)} tokens`);
  }
});

test("a long task in a later message of a small window is cut mid-task too", () => {
  const window = 8_192;
  const limits = thresholds(window, {});
  const size = resultLimit(window, 20_000);
  let msgs = [{ role: "system", content: "s".repeat(4000) }];
  for (const q of ["first", "second"]) msgs.push({ role: "user", content: q }, { role: "assistant", content: `done ${q}` });
  msgs.push({ role: "user", content: "third, long" });
  let summaries = 0;
  for (let i = 0; i < 60; i++) {
    msgs.push({ ...call(`c${i}`, "bash"), content: "thinking ".repeat(40) }, result(`c${i}`, size));
    if (estimate(msgs) >= limits.clearAt) msgs = clearToolResults(msgs, limits.keep).messages;
    if (estimate(msgs) >= limits.compactAt) {
      const at = tailStart(msgs, undefined, limits.compactAt);
      assert.ok(at > 1, "there is something to summarize");
      msgs = afterSummary(msgs[0], "Goal: x", msgs.slice(at));
      summaries++;
    }
    assert.ok(estimate(msgs) < window, `step ${i}: ${estimate(msgs)} tokens`);
  }
  assert.ok(summaries < 30, `${summaries} summaries`);
});

test("big windows hit the cost limit, small ones the share of the window", () => {
  assert.deepEqual(thresholds(1_000_000, {}), { clearAt: 100_000, compactAt: 150_000, keep: 6 });
  assert.deepEqual(thresholds(8_192, {}), { clearAt: 4_915, compactAt: 6_553, keep: 2 });
  assert.deepEqual(thresholds(128_000, { KALYPSO_CLEAR_AT: "50000", KALYPSO_COMPACT_AT: "40000" }), { clearAt: 50_000, compactAt: 50_000, keep: 6 });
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
