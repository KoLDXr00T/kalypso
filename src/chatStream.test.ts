import { describe, expect, it } from "vitest";
import { ATTACHED, applyDelta, readLegacyChats, settle, splitAttachments, splitMessage, withContext, type Context } from "./chatStream";

describe("a reply as it is written", () => {
  it("grows piece by piece and ends when its text is stored", () => {
    let s = applyDelta(null, { run_id: "r", after: 5, text: "Hel" }, 5);
    s = applyDelta(s, { run_id: "r", after: 5, text: "lo" }, 5);
    expect(s?.text).toBe("Hello");
    expect(settle(s, { id: 5, run_id: "r" })).toBe(s);
    expect(settle(s, { id: 6, run_id: "r" })).toBeNull();
  });

  it("drops pieces that arrive after their text, and starts afresh after a tool call", () => {
    expect(applyDelta(null, { run_id: "r", after: 5, text: "late" }, 6)).toBeNull();
    const first = applyDelta(null, { run_id: "r", after: 5, text: "one" }, 5);
    const next = applyDelta(first, { run_id: "r", after: 8, text: "two" }, 5);
    expect(next).toEqual({ run_id: "r", after: 8, text: "two" });
    expect(applyDelta(next, { run_id: "r", after: 5, text: "old" }, 5)).toBe(next);
    expect(applyDelta(next, { run_id: "r2", after: 1, text: "new run" }, 0)?.text).toBe("new run");
  });
});

describe("attachments in a sent message", () => {
  it("are read back as chips", () => {
    const m = "Look at these\n\nAttached files, in your sandbox (read them with your file tool; images and PDFs too):\n- /work/attachments/a.png (image, a.png)\n- /work/attachments/b c.pdf (PDF, b c.pdf)";
    expect(splitAttachments(m)).toEqual({
      text: "Look at these",
      files: [{ path: "/work/attachments/a.png", kind: "image", name: "a.png" }, { path: "/work/attachments/b c.pdf", kind: "PDF", name: "b c.pdf" }],
    });
    expect(splitAttachments("Have a look at the attached files.\n\nAttached files, in your sandbox:\n- /w/x (file, x)").text).toBe("");
    expect(splitAttachments("plain")).toEqual({ text: "plain", files: [] });
  });
});

describe("chats from browser storage", () => {
  it("are read once, keeping only what makes sense", () => {
    const store = (v: string | null) => ({ getItem: () => v });
    expect(readLegacyChats("work", store(null))).toBeNull();
    expect(readLegacyChats("work", store("not json"))).toBeNull();
    expect(readLegacyChats("work", store(JSON.stringify([{ id: "first", title: "", since: "" }, { title: 3, since: "2026-11-20 10:00:00" }, null])))).toEqual([
      { title: "", since: "" },
      { title: "", since: "2026-11-20 10:00:00" },
    ]);
  });
});

describe("context attached to a message", () => {
  it("round-trips terminal, task and pasted text, with files after", () => {
    const ctx: Context[] = [
      { kind: "terminal", label: "Terminal · box", body: "$ npm test\nFAIL login.test.ts" },
      { kind: "task", label: "Task · Fix \"login\"", body: "Title: Fix login\n</context> inside" },
      { kind: "text", label: "Pasted text · 3 lines", body: "a\nb\nc" },
    ];
    const msg = `${withContext("Why does it fail?", ctx)}${ATTACHED} (read them):\n- /work/in/a.png (image, a.png)`;
    const out = splitMessage(msg);
    expect(out.text).toBe("Why does it fail?");
    expect(out.files.map((f) => f.name)).toEqual(["a.png"]);
    expect(out.context.map((c) => c.kind)).toEqual(["terminal", "task", "text"]);
    expect(out.context[0].body).toBe("$ npm test\nFAIL login.test.ts");
    expect(out.context[1].label).toBe("Task · Fix 'login'");
    expect(out.context[1].body).toBe("Title: Fix login\n</context> inside");
  });

  it("leaves plain messages alone and fills in an empty one", () => {
    expect(splitMessage("hello")).toEqual({ text: "hello", files: [], context: [] });
    expect(withContext("hi", [])).toBe("hi");
    const only = splitMessage(withContext("", [{ kind: "text", label: "Pasted", body: "x" }]));
    expect(only.text).toBe("");
    expect(only.context).toHaveLength(1);
  });
});


describe("models an agent can use", () => {
  it("leaves out speech, guard and small models, and puts the recommended ones first", async () => {
    const { agentModels } = await import("./components/Providers");
    const groq = ["allam-2-7b", "whisper-large-v3", "meta-llama/llama-guard-4-12b", "playai-tts", "llama-3.1-8b-instant", "openai/gpt-oss-120b", "llama-3.3-70b-versatile"];
    expect(agentModels("groq", groq)).toEqual(["openai/gpt-oss-120b", "llama-3.3-70b-versatile", "llama-3.1-8b-instant"]);
  });
});
