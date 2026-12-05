import { describe, expect, it } from "vitest";
import { PRESETS, currentPreset, presetPatch } from "./themes";
import { FONTS, themeChecks } from "./appearance";
import type { Appearance } from "./types";

describe("theme presets", () => {
  for (const p of PRESETS) {
    it(`${p.label} passes every contrast check`, () => {
      const a: Appearance = { ...presetPatch(p), size: "default" };
      const failing = themeChecks(a).filter((c) => !c.ok).map((c) => `${c.label} ${c.ratio.toFixed(2)}`);
      expect(failing).toEqual([]);
    });
    it(`${p.label} uses a bundled font`, () => expect(FONTS.some((f) => f.id === p.font)).toBe(true));
  }
  it("recognises the preset in use", () => {
    expect(currentPreset({ ...presetPatch(PRESETS[2]), accent: PRESETS[2].accent.toUpperCase() })?.id).toBe(PRESETS[2].id);
    expect(currentPreset({ theme: "black", bg: PRESETS[0].bg, text: PRESETS[0].text, accent: PRESETS[0].accent })).toBeUndefined();
  });
  it("has unique ids", () => expect(new Set(PRESETS.map((p) => p.id)).size).toBe(PRESETS.length));
});
