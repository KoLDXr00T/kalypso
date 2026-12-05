import { useEffect, useRef, useState } from "react";
import logo from "../assets/logo-dark-lg.svg?raw";

// The first-start intro, shown once: Kalypso's wireframe draws itself on a dark, scanlined
// screen, the nodes in her hair light up, a short glitch, and the name decodes. Enter hands over
// to the voice welcome (the click also lets the audio play). Esc or Skip ends it at once.

const SEEN = "kalypso.intro.v1";
const NAME = "KALYPSO";
const GLYPHS = "▓▒░<>/\\|=+*#%01ΛΣΞ";

export const introPending = () => {
  try { return localStorage.getItem(SEEN) !== "done"; } catch { return false; }
};

export function Intro() {
  const [show, setShow] = useState(introPending);
  const [stage, setStage] = useState<"draw" | "name" | "ready" | "out">("draw");
  const [name, setName] = useState("");
  const art = useRef<HTMLDivElement>(null);
  const still = typeof window !== "undefined" && window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  const finish = (voice: boolean) => {
    try { localStorage.setItem(SEEN, "done"); } catch { /* it just shows again */ }
    setStage("out");
    setTimeout(() => {
      setShow(false);
      window.dispatchEvent(new CustomEvent("kalypso:intro-done", { detail: { voice } }));
    }, still ? 0 : 520);
  };

  useEffect(() => {
    if (!show) return;
    // One long wireframe path: draw it along its own length.
    const path = art.current?.querySelector("path");
    path?.setAttribute("pathLength", "1");
    art.current?.querySelectorAll("circle").forEach((c, i) => c.style.setProperty("--i", String(i % 40)));
    const timers = [
      setTimeout(() => setStage("name"), still ? 0 : 2900),
      setTimeout(() => setStage("ready"), still ? 0 : 4300),
    ];
    const esc = (e: KeyboardEvent) => { if (e.key === "Escape") finish(false); };
    window.addEventListener("keydown", esc);
    return () => { timers.forEach(clearTimeout); window.removeEventListener("keydown", esc); };
  }, [show]);

  // The name decodes left to right out of noise.
  useEffect(() => {
    if (stage !== "name" && stage !== "ready") return;
    if (still) { setName(NAME); return; }
    let f = 0;
    const id = setInterval(() => {
      f++;
      const fixed = Math.floor(f / 3);
      setName(NAME.split("").map((ch, i) => (i < fixed ? ch : GLYPHS[(f * 7 + i * 13) % GLYPHS.length])).join(""));
      if (fixed >= NAME.length) clearInterval(id);
    }, 45);
    return () => clearInterval(id);
  }, [stage === "draw"]);

  if (!show) return null;
  return (
    <div className={`intro stage-${stage}${still ? " still" : ""}`} role="dialog" aria-label="Welcome to KALYPSO">
      <div className="intro-grid" aria-hidden />
      <div className="intro-art" ref={art} aria-hidden dangerouslySetInnerHTML={{ __html: logo }} />
      <div className="intro-copy">
        <h1 className="intro-name" data-text={name}>{name || " "}</h1>
        <p className="intro-sub">Agents, safely, on your machine.</p>
        <button className="intro-enter" onClick={() => finish(true)} autoFocus={stage === "ready"}>
          <span>Enter</span>
        </button>
      </div>
      <button className="intro-skip" onClick={() => finish(false)}>Skip</button>
      <div className="intro-scan" aria-hidden />
    </div>
  );
}
