// Context management for the OpenAI-compatible runner (#127): keep long runs under the model's
// limit, cheapest step first.
//
//   1. Count: the prompt size from each response's `usage`, with an estimate as fallback.
//   2. Clear: past a threshold, replace old tool results with a stub, in one large pass (every
//      pass rewrites the cached prefix, so it has to free enough to pay for that).
//   3. Summarize: past a higher threshold, ask the model for a structured summary and carry on
//      from it plus the last few turns. The summary is stored as a checkpoint in KALYPSO's copy of
//      the session (#128); the full history stays there.
//
// Two limits, whichever comes first: a cost limit in tokens (resending 600K tokens a turn is
// expensive even cached) and a share of the window (small local models truncate silently).
// Claude runtimes never come through here: their SDK and API manage their own history.

/** Context windows by model name, most specific first. KALYPSO_CONTEXT_WINDOW overrides. */
const WINDOWS = [
  [/gemini/i, 1_048_576],
  [/gpt-4\.1/i, 1_047_576],
  [/gpt-5/i, 400_000],
  [/claude/i, 200_000],
  [/(^|\/)o[134](-|$)/i, 200_000],
  [/kimi-k2-instruct-0905|kimi-k2-0905/i, 262_144],
  [/gpt-oss|llama-3\.[13]|llama-4|qwen3|kimi|deepseek|mistral-(large|medium)|gpt-4o/i, 131_072],
];
const LOCAL_PROVIDERS = new Set(["ollama", "lmstudio", "local", "llamacpp"]);
/** The cost limits, for models with large windows. */
const CLEAR_TOKENS = 100_000;
const COMPACT_TOKENS = 150_000;
/** Tool results kept as they are when clearing: the agent is usually working with these. */
const KEEP_RESULTS = 6;
/** Turns kept word for word after a summary. */
const KEEP_TURNS = 2;

/**
 * The model's context window in tokens. A local server runs a model with whatever window it was
 * started with, not the one the model was made for, and many cut the prompt without saying so.
 * So for those the name says nothing: `ask` fetches the server's model list, where vLLM and
 * llama.cpp give the real window, and without an answer it counts as small.
 */
export async function windowFor(provider, model, { env = process.env, ask = async () => null } = {}) {
  const set = Number(env.KALYPSO_CONTEXT_WINDOW);
  if (set > 0) return set;
  if (LOCAL_PROVIDERS.has(provider)) {
    const list = (await ask())?.data;
    const m = Array.isArray(list) ? list.find((x) => x?.id === model) : null;
    const served = Number(m?.max_model_len ?? m?.meta?.n_ctx);
    return served > 0 ? served : 8_192;
  }
  for (const [re, n] of WINDOWS) if (re.test(model)) return n;
  return 128_000;
}

/** The most characters of one tool result to send: at most about an eighth of the window. */
export const resultLimit = (window, most) => Math.min(most, Math.floor(window / 2));

/** When to clear and when to summarize, in prompt tokens. KALYPSO_CLEAR_AT / KALYPSO_COMPACT_AT override. */
export function thresholds(window, env = process.env) {
  const clearAt = Number(env.KALYPSO_CLEAR_AT) || Math.min(CLEAR_TOKENS, Math.floor(window * 0.6));
  const compactAt = Number(env.KALYPSO_COMPACT_AT) || Math.min(COMPACT_TOKENS, Math.floor(window * 0.8));
  // In a small window, six results alone would fill it.
  return { clearAt, compactAt: Math.max(compactAt, clearAt), keep: window < 32_000 ? 2 : KEEP_RESULTS };
}

const textOf = (m) => (typeof m.content === "string" ? m.content : Array.isArray(m.content) ? m.content.map((c) => c.text ?? "").join("\n") : "");

/** About how many tokens the messages take: four characters a token, plus a little per message. */
export function estimate(messages) {
  let chars = 0;
  for (const m of messages) {
    chars += textOf(m).length + 16;
    for (const c of m.tool_calls ?? []) chars += (c.function?.name?.length ?? 0) + (c.function?.arguments?.length ?? 0);
  }
  return Math.ceil(chars / 4);
}

const STUB = /^\[cleared: /;

/**
 * Replace all but the last few tool results with a stub naming the tool and its size. Returns the
 * new messages, how many were cleared and about how many tokens that freed.
 */
export function clearToolResults(messages, keep = KEEP_RESULTS) {
  const names = new Map();
  for (const m of messages) for (const c of m.tool_calls ?? []) names.set(c.id, c.function?.name ?? "tool");
  const results = messages.map((m, i) => (m.role === "tool" && !STUB.test(textOf(m)) ? i : -1)).filter((i) => i >= 0);
  const clear = new Set(results.slice(0, Math.max(0, results.length - keep)));
  let freed = 0;
  const out = messages.map((m, i) => {
    if (!clear.has(i)) return m;
    const was = Math.ceil(textOf(m).length / 4);
    const stub = `[cleared: ${names.get(m.tool_call_id) ?? "tool"} output, about ${was >= 1000 ? `${(was / 1000).toFixed(1)}k` : was} tokens; run it again if you need it]`;
    freed += Math.max(0, was - Math.ceil(stub.length / 4));
    return { ...m, content: stub };
  });
  return { messages: out, cleared: clear.size, freed };
}

/** Steps kept word for word when one long task is summarized halfway. */
const KEEP_STEPS = 3;

/**
 * Where the kept tail starts: at the user message that opens the last `turns` turns, so a tool
 * call is never separated from its result. One long task has no such message, so there it is the
 * model message that opens the last few steps. -1 when there is nothing before it to summarize.
 */
export function tailStart(messages, turns = KEEP_TURNS, limit = Infinity) {
  const users = messages.map((m, i) => (m.role === "user" ? i : -1)).filter((i) => i > 0);
  if (!users.length) return -1;
  const at = users[Math.max(0, users.length - turns)];
  // The system prompt is at 0; keep at least one message to summarize. A tail that would
  // itself take half the limit frees nothing: then cut inside the current task instead.
  if (at > 1 && estimate(messages.slice(at)) < limit / 2) return at;
  const steps = messages.map((m, i) => (m.role === "assistant" ? i : -1)).filter((i) => i > 0);
  if (steps.length >= KEEP_STEPS * 2) return steps[steps.length - KEEP_STEPS];
  return at > 1 ? at : -1;
}

export const SUMMARY_PROMPT = `Write a summary of this conversation so far, for yourself, to carry on the work from it. Use these headings:
Goal: what the user wants, in their words where it matters.
Decisions: what was decided and why.
Done: what you did, with the files you touched and commands that matter.
State: what works, what fails, the last error if any.
Next: the open steps, in order.
Keep names, paths, numbers and error messages exact. Leave out anything that no longer matters. Write only the summary.`;

/** The messages to carry on with after a summary: system, the summary, then the kept tail. */
export function afterSummary(system, summary, tail) {
  return [system, { role: "user", content: `Summary of the conversation so far:\n${summary}` }, ...tail];
}

/** "48.2k" */
export const kTokens = (n) => (n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n));
