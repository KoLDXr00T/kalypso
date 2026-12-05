import { useEffect, useRef, useState } from "react";
import { Pause, Play, X } from "lucide-react";
import ogg from "../assets/welcome/welcome.ogg";
import wav from "../assets/welcome/welcome.wav";
import backOgg from "../assets/welcome/back.ogg";
import backWav from "../assets/welcome/back.wav";
import cues from "../assets/welcome/welcome.json";
import { useStore } from "../store";
import type { ViewId } from "../types";
import { Orb } from "./Orb";

// The voice tour: on first start (and from Settings), one full page over the blurred app, the
// orb in the middle answering her voice. Each line takes the app to the page it talks about,
// so you see where things are behind the blur; at the end you're back where you were. The voice
// was made on this machine with Piper (en_US-hfc_female-medium) and a soft hall reverb.

const SEEN = "kalypso.welcome.v1";
/** Play the tour again (Settings → General). */
export const replayWelcome = () => window.dispatchEvent(new Event("kalypso:welcome"));
const firstStart = () => {
  try { return localStorage.getItem(SEEN) !== "done"; } catch { return false; }
};
const NAMES: Record<string, string> = { chat: "Ask", agents: "Crew", policies: "Rules", secrets: "Vault", budget: "Spend", registry: "Toolkit" };

type Cue = { at: number; end: number; view: string | null; text: string };

export function VoiceWelcome() {
  const { state, dispatch } = useStore();
  const [open, setOpen] = useState(firstStart);
  const [playing, setPlaying] = useState(false);
  const [line, setLine] = useState<Cue | null>(null);
  const [beat, setBeat] = useState(0);
  const audio = useRef<HTMLAudioElement>(null);
  const home = useRef<ViewId>(state.view);
  const meter = useRef<{ ctx: AudioContext; an: AnalyserNode } | null>(null);

  const done = () => {
    try { localStorage.setItem(SEEN, "done"); } catch { /* it just offers again */ }
  };
  const close = () => {
    audio.current?.pause();
    setPlaying(false);
    setLine(null);
    setOpen(false);
    done();
    dispatch({ type: "view", view: home.current });
  };
  const start = () => {
    const a = audio.current;
    if (!a) return;
    // Her voice level drives the orb's bars.
    if (!meter.current) {
      try {
        const ctx = new AudioContext();
        const an = ctx.createAnalyser();
        an.fftSize = 512;
        ctx.createMediaElementSource(a).connect(an);
        an.connect(ctx.destination);
        meter.current = { ctx, an };
      } catch { /* no meter: the orb still turns */ }
    }
    meter.current?.ctx.resume().catch(() => {});
    a.play().catch(() => {});
  };

  useEffect(() => {
    const again = () => {
      home.current = state.view;
      setOpen(true);
      setLine(null);
      if (audio.current) audio.current.currentTime = 0;
    };
    window.addEventListener("kalypso:welcome", again);
    return () => window.removeEventListener("kalypso:welcome", again);
  }, [state.view]);

  useEffect(() => {
    if (!open) return;
    const esc = (e: KeyboardEvent) => { if (e.key === "Escape") close(); };
    window.addEventListener("keydown", esc);
    return () => window.removeEventListener("keydown", esc);
  }, [open]);

  // While she speaks, louder moments make the bars jump.
  useEffect(() => {
    if (!playing || !meter.current) return;
    const { an } = meter.current;
    const buf = new Uint8Array(an.fftSize);
    let raf = 0;
    let last = 0;
    const tick = (now: number) => {
      an.getByteTimeDomainData(buf);
      let sum = 0;
      for (const v of buf) sum += (v - 128) * (v - 128);
      if (Math.sqrt(sum / buf.length) > 9 && now - last > 90) { last = now; setBeat((b) => b + 1); }
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [playing]);

  const at = (cues as Cue[]).findIndex((c) => c.text === line?.text);
  return (
    <>
      <audio
        ref={audio}
        preload={open ? "auto" : "none"}
        onPlay={() => { setPlaying(true); done(); }}
        onPause={() => setPlaying(false)}
        onEnded={() => { setPlaying(false); setTimeout(close, 1200); }}
        onTimeUpdate={(e) => {
          const t = e.currentTarget.currentTime;
          const c = (cues as Cue[]).find((x) => t >= x.at && t < x.end + 0.4) ?? null;
          if (c && c.text !== line?.text) {
            setLine(c);
            if (c.view) dispatch({ type: "view", view: c.view as ViewId });
          }
        }}
      >
        <source src={ogg} type="audio/ogg; codecs=opus" />
        <source src={wav} type="audio/wav" />
      </audio>
      {open && (
        <div className="voice-tour" role="dialog" aria-modal="true" aria-label="A spoken tour of KALYPSO">
          <button className="btn ghost sm voice-tour-skip" onClick={close}><X size={13} /> Skip tour</button>
          <button className="voice-tour-orb" onClick={() => (playing ? audio.current?.pause() : start())} aria-label={playing ? "Pause" : "Play the tour"}>
            <Orb size={240} active={playing} beat={beat} pulse={at} />
          </button>
          <p className="voice-tour-step">{line?.view ? `${NAMES[line.view] ?? ""} · ${at + 1} of ${cues.length}` : "Welcome"}</p>
          <p className="voice-tour-line" aria-live="polite">{line?.text ?? "A short spoken tour of KALYPSO. Turn your sound on."}</p>
          {playing ? (
            <button className="btn ghost sm voice-tour-play" onClick={() => audio.current?.pause()}><Pause size={13} /> Pause</button>
          ) : (
            <button className="btn primary voice-tour-play" onClick={start}><Play size={13} /> {line ? "Resume" : "Start the tour"}</button>
          )}
        </div>
      )}
    </>
  );
}

// "Welcome back, darling": a four-second greeting played once in the background each time
// KALYPSO opens (not on the first start, which has the tour). If the webview won't play sound
// before you've touched anything, it plays on your first click or key instead.
const GREET = "kalypso.greet";
export const greetingOn = () => {
  try { return localStorage.getItem(GREET) !== "off"; } catch { return true; }
};
export const setGreeting = (on: boolean) => {
  try { localStorage.setItem(GREET, on ? "on" : "off"); } catch { /* not kept */ }
};

export function WelcomeBack() {
  useEffect(() => {
    let once = false;
    try {
      if (firstStart() || !greetingOn() || sessionStorage.getItem("kalypso.greeted")) return;
      sessionStorage.setItem("kalypso.greeted", "1");
    } catch { return; }
    const a = new Audio();
    a.src = a.canPlayType("audio/ogg; codecs=opus") ? backOgg : backWav;
    a.volume = 0.85;
    const off = () => { window.removeEventListener("pointerdown", onFirst); window.removeEventListener("keydown", onFirst); };
    const onFirst = () => { if (!once) { once = true; a.play().catch(() => {}); } off(); };
    a.play().then(() => { once = true; }).catch(() => {
      window.addEventListener("pointerdown", onFirst, { once: true });
      window.addEventListener("keydown", onFirst, { once: true });
    });
    return () => { off(); a.pause(); };
  }, []);
  return null;
}
