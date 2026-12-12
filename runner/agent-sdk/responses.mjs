// OpenAI's Responses API for its reasoning models (#138). Chat Completions drops a model's
// reasoning between turns, so it thinks from scratch at every step of a tool loop, and the newest
// models don't take tools there at all. Here each turn's output items, the encrypted reasoning
// included, go back exactly as they came. Nothing is stored at OpenAI (`store: false`).
//
// The runner keeps Chat Completions messages everywhere else; this translates at the edge.

/** OpenAI's advice is to leave at least 25K tokens for thinking; this leaves room to answer too. */
export const MAX_OUTPUT = 64_000;

export function usesResponses(provider, model) {
  return provider === "openai" && /^(o\d|gpt-([5-9]|\d\d)|codex)/.test(model) && !/chat/.test(model);
}

const parts = (content) => (typeof content === "string" ? content : (content ?? []).map((c) => (c.type === "image_url" ? { type: "input_image", image_url: c.image_url.url } : { type: "input_text", text: c.text ?? "" })));

/** Chat messages as Responses input. The system prompt goes in `instructions`. */
export function toInput(messages) {
  return messages.flatMap((m) => {
    if (m.role === "system") return [];
    if (m.role === "tool") return [{ type: "function_call_output", call_id: m.tool_call_id, output: String(m.content ?? "") }];
    if (m.role !== "assistant") return [{ role: "user", content: parts(m.content) }];
    if (m.items) return m.items;
    // A turn from before a restart, or from another model: its reasoning isn't there to carry.
    return [
      ...(m.content ? [{ role: "assistant", content: m.content }] : []),
      ...(m.tool_calls ?? []).map((c) => ({ type: "function_call", call_id: c.id, name: c.function.name, arguments: c.function.arguments || "{}" })),
    ];
  });
}

/** A Chat Completions payload as a Responses one. */
export function toResponses({ model, messages, tools, reasoning_effort, prompt_cache_key }) {
  return {
    model,
    instructions: messages.find((m) => m.role === "system")?.content,
    input: toInput(messages),
    ...(tools ? { tools: tools.map(({ function: f }) => ({ type: "function", name: f.name, description: f.description, parameters: f.parameters, strict: false })), tool_choice: "auto" } : {}),
    ...(reasoning_effort ? { reasoning: { effort: reasoning_effort } } : {}),
    ...(prompt_cache_key ? { prompt_cache_key } : {}),
    max_output_tokens: MAX_OUTPUT,
    include: ["reasoning.encrypted_content"],
    store: false,
  };
}

/** A Responses answer as the Chat Completions body the runner works with. */
export function fromResponse(r) {
  const items = r.output ?? [];
  const text = items.filter((i) => i.type === "message").flatMap((i) => i.content ?? []).map((c) => c.text ?? c.refusal ?? "").join("");
  const tool_calls = items.filter((i) => i.type === "function_call").map((i) => ({ id: i.call_id, type: "function", function: { name: i.name, arguments: i.arguments } }));
  const cut = r.status === "incomplete" && r.incomplete_details?.reason === "max_output_tokens";
  return {
    choices: [{ finish_reason: cut ? "length" : tool_calls.length ? "tool_calls" : "stop", message: { role: "assistant", content: text || null, ...(tool_calls.length ? { tool_calls } : {}), items } }],
    usage: { prompt_tokens: r.usage?.input_tokens ?? 0, completion_tokens: r.usage?.output_tokens ?? 0 },
  };
}

/** Streamed events put back together, like openai.mjs's assemble(). */
export function assembleResponse() {
  let final;
  let error;
  return {
    chunk(e, onText) {
      if (e?.type === "response.output_text.delta") onText?.(e.delta);
      else if (e?.type === "response.completed" || e?.type === "response.incomplete") final = e.response;
      else if (e?.type === "response.failed") error = e.response?.error?.message ?? "the response failed";
      else if (e?.type === "error") error = e.message ?? "the stream failed";
    },
    /** Throws when the model never finished its answer. */
    done() {
      if (!final) throw new Error(error ?? "the answer was cut off");
      return fromResponse(final);
    },
  };
}
