import { describe, expect, it } from "vitest";
import src from "./backend.ts?raw";

// #4: whatever crosses IPC uses the types generated from Rust (src/bindings), never a
// hand-written one, so the frontend can't drift from the core. src/types.ts stays for UI and
// browser-preview shapes, which backend.ts converts to with its to* helpers.
describe("IPC types", () => {
  it("every invoke<T> names only generated types", () => {
    const generated = new Set<string>();
    for (const m of src.matchAll(/import type \{([^}]+)\} from "\.\/bindings\/[^"]+"/g)) {
      for (const name of m[1].split(",")) generated.add(name.trim().split(/\s+as\s+/).pop()!);
    }
    const builtin = new Set(["void", "string", "number", "boolean", "unknown", "null", "Array", "Record"]);
    const bad = new Set<string>();
    let calls = 0;
    for (const m of src.matchAll(/invoke<([^>]*(?:<[^>]*>[^>]*)*)>\(/g)) {
      calls++;
      for (const id of m[1].match(/[A-Za-z_][A-Za-z0-9_]*/g) ?? []) {
        if (!generated.has(id) && !builtin.has(id)) bad.add(id);
      }
    }
    expect(calls, "the check found the IPC calls").toBeGreaterThan(50);
    expect([...bad], "generate these from Rust with ts-rs instead of writing them by hand").toEqual([]);
  });
});
