import { useEffect, useState, type ReactNode } from "react";
import { Theme } from "@astryxdesign/core/theme";
import { themes, themeModes, type ThemeSlug } from "../astryx-themes";

// The app's style (#106): KALYPSO's own look, or one of the Astryx themes.
// Per machine, like the folded sidebar sections.
export type Style = "kalypso" | ThemeSlug;
const STYLE_KEY = "kalypso.style";
const STYLE_EVENT = "kalypso:style";
export const STYLES: { id: Style; label: string; hint: string }[] = [
  { id: "kalypso", label: "KALYPSO", hint: "Your theme's colours and font" },
  { id: "neutral", label: "Neutral", hint: "Astryx: quiet greys, Figtree" },
  { id: "stone", label: "Stone", hint: "Astryx: cool stone and slate" },
  { id: "matcha", label: "Matcha", hint: "Astryx: earthy greens, script headings" },
  { id: "gothic", label: "Gothic", hint: "Astryx: dark blue-grey, always dark" },
];
const readStyle = (): Style => {
  const v = localStorage.getItem(STYLE_KEY);
  return v && STYLES.some((s) => s.id === v) ? (v as Style) : "kalypso";
};

export function useStyle(): [Style, (s: Style) => void] {
  const [style, setStyle] = useState(readStyle);
  useEffect(() => {
    const on = () => setStyle(readStyle());
    window.addEventListener(STYLE_EVENT, on);
    return () => window.removeEventListener(STYLE_EVENT, on);
  }, []);
  const set = (s: Style) => {
    try { localStorage.setItem(STYLE_KEY, s); } catch { /* convenience only */ }
    window.dispatchEvent(new Event(STYLE_EVENT));
  };
  return [style, set];
}

// Dark when the app's page background is dark, whatever the theme is called.
const scheme = (): "light" | "dark" => {
  const [r, g, b] = (getComputedStyle(document.documentElement).backgroundColor.match(/[\d.]+/g) ?? ["255", "255", "255"]).map(Number);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b < 128 ? "dark" : "light";
};

/** Wraps the app in the chosen style. With an Astryx theme, astryx-bridge.css
 *  points KALYPSO's own colour variables at the theme, so screens not yet
 *  built from Astryx components follow it too. Light or dark comes from the
 *  app's theme, unless the Astryx theme has only one. */
export function AstryxLook({ children }: { children: ReactNode }) {
  const [style] = useStyle();
  const [mode, setMode] = useState(scheme);
  useEffect(() => {
    const watch = new MutationObserver(() => setMode(scheme()));
    watch.observe(document.documentElement, { attributes: true, attributeFilter: ["data-kalypso-theme", "style"] });
    return () => watch.disconnect();
  }, []);
  if (style === "kalypso") return <>{children}</>;
  return (
    <div className="astryx-look">
      <Theme theme={themes[style]} mode={themeModes[style] ?? mode}>{children}</Theme>
    </div>
  );
}
