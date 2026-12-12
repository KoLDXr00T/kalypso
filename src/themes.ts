import type { ThemeId } from "./types";

export interface ThemeMeta {
  id: ThemeId;
  label: string;
  hint: string;
  swatch: [string, string, string];
  /** Accent applied when the theme is picked; the user can still change it after. */
  accent?: string;
}

// The tokens themselves live in styles.css under [data-kalypso-theme="..."].
export const themes: ThemeMeta[] = [
  { id: "black", label: "Black", hint: "Black background, grey accent", swatch: ["#000000", "#ffffff", "#dddedf"], accent: "#dddedf" },
  { id: "white", label: "White", hint: "White background, black accent", swatch: ["#ffffff", "#000000", "#1a1a1a"], accent: "#1a1a1a" },
  { id: "blossom", label: "Blossom", hint: "Soft pink background, rose accent", swatch: ["#fdf1f5", "#3d1029", "#c2185b"], accent: "#c2185b" },
];

/** What to change when a theme is picked: the theme, plus its own accent if it has one. */
export const themePatch = (id: ThemeId) => {
  const accent = themes.find((t) => t.id === id)?.accent;
  return accent ? { theme: id, accent } : { theme: id };
};

export const isTheme = (v: unknown): v is ThemeId => themes.some((t) => t.id === v);

/** Ready-made themes: a full set of colours and a font, applied as a custom theme the user can
 *  tweak afterwards. Each passes the same WCAG AA checks as a hand-made one (themes.test.ts). */
export interface ThemePreset {
  id: string;
  label: string;
  hint: string;
  bg: string;
  text: string;
  accent: string;
  font: string;
}

export const PRESETS: ThemePreset[] = [
  { id: "ink", label: "Ink", hint: "Warm black, pearl accent", bg: "#101010", text: "#f6f4ef", accent: "#e9e6df", font: "geist" },
  { id: "paper", label: "Paper", hint: "Warm white, black accent", bg: "#fffdfa", text: "#000000", accent: "#101010", font: "geist" },
  { id: "ogygia", label: "Ogygia", hint: "Deep sea teal, gold accent", bg: "#062a2c", text: "#e8f3ef", accent: "#ffc15e", font: "geist" },
  { id: "nacre", label: "Nacre", hint: "Aubergine night, lavender accent", bg: "#15121f", text: "#f1ecff", accent: "#c4b2ff", font: "geist" },
  { id: "harbour", label: "Harbour", hint: "Night navy, sky accent", bg: "#0e1726", text: "#e4ecf7", accent: "#6ea8ff", font: "inter" },
  { id: "ember", label: "Ember", hint: "Charcoal, coral accent", bg: "#1a1210", text: "#f6e9e2", accent: "#ff8a5c", font: "dm-sans" },
  { id: "sea-glass", label: "Sea glass", hint: "Pale green, teal accent", bg: "#f8fcfa", text: "#000000", accent: "#0f766e", font: "manrope" },
  { id: "sand", label: "Sand", hint: "Pale sand, rust accent", bg: "#fdfaf4", text: "#000000", accent: "#a8480c", font: "ibm-plex-sans" },
  { id: "signal", label: "High contrast", hint: "Pure black and white, yellow accent", bg: "#000000", text: "#ffffff", accent: "#ffd60a", font: "geist" },
];

/** The patch that applies a preset: a custom theme with its colours and font. */
export const presetPatch = (p: ThemePreset) => ({ theme: "custom" as const, bg: p.bg, text: p.text, accent: p.accent, font: p.font });

/** The preset the appearance matches, if any. */
export const currentPreset = (a: { theme: string; bg: string; text: string; accent: string }) =>
  a.theme === "custom" ? PRESETS.find((p) => p.bg === a.bg.toLowerCase() && p.text === a.text.toLowerCase() && p.accent === a.accent.toLowerCase()) : undefined;
