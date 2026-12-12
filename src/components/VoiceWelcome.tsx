import { useEffect, useRef, useState } from "react";
import { Pause, Play, X } from "lucide-react";
import ogg from "../assets/welcome/welcome.ogg";
import wav from "../assets/welcome/welcome.wav";
import backOgg from "../assets/welcome/back.ogg";
import backWav from "../assets/welcome/back.wav";
import askOgg from "../assets/welcome/ask.ogg";
import askWav from "../assets/welcome/ask.wav";
import cues from "../assets/welcome/welcome.json";
import { useStore } from "../store";
import type { ViewId } from "../types";
import { Orb } from "./Orb";

// The voice tour: it starts on its own at first start (and from Settings). The greeting plays
// over the blurred app with the orb in the middle; then the orb floats to a corner and each line
// takes the app to the page it talks about, sharp, with that page lit in the sidebar. At the end
// you're back where you were. The voice was made on this machine with Kokoro
// (af_heart), cleaned up and given a little room.

const SEEN = "kalypso.welcome.v1";
/** Play the tour again (Settings → General). */
export const replayWelcome = () => window.dispatchEvent(new Event("kalypso:welcome"));
const firstStart = () => {
  try { return localStorage.getItem(SEEN) !== "done"; } catch { return false; }
};
const NAMES: Record<string, string> = { chat: "Ask", agents: "Crew", tracker: "Board", policies: "Rules", secrets: "Vault", budget: "Spend", memory: "Memory", registry: "Toolkit" };
const ASK = "Hi, I'm Kalypso. Would you like a quick tour of the app, or would you rather skip it for now?";

type Cue = { at: number; end: number; view: string | null; text: string };

export function VoiceWelcome() {
  const { state, dispatch } = useStore();
  const [open, setOpen] = useState(firstStart);
  // First start asks before touring; from Settings the tour just plays.
  const [asking, setAsking] = useState(firstStart);
  const [askPlaying, setAskPlaying] = useState(false);
  const askAudio = useRef<HTMLAudioElement | null>(null);
  const [playing, setPlaying] = useState(false);
  const [line, setLine] = useState<Cue | null>(null);
  const [beat, setBeat] = useState(0);
  // The webview wouldn't play sound before a click: it starts on the first one.
  const [blocked, setBlocked] = useState(false);
  const audio = useRef<HTMLAudioElement>(null);
  const home = useRef<ViewId>(state.view);
  const meter = useRef<{ ctx: AudioContext; an: AnalyserNode } | null>(null);

  const done = () => {
    try { localStorage.setItem(SEEN, "done"); } catch { /* it just offers again */ }
  };
  const light = (view: string | null) => {
    document.querySelectorAll(".tour-lit").forEach((el) => el.classList.remove("tour-lit"));
    // The old rail item carries data-nav; in the Astryx sidebar its icon does.
    const hit = view && document.querySelector(`[data-nav="${view}"]`);
    if (hit) (hit.closest(".astryx-side-nav-item, .nav-item") ?? hit).classList.add("tour-lit");
  };
  const close = () => {
    light(null);
    audio.current?.pause();
    setPlaying(false);
    setLine(null);
    setOpen(false);
    done();
    dispatch({ type: "view", view: home.current });
  };
  const start = async () => {
    const a = audio.current;
    if (!a) return;
    // Her voice level drives the orb's bars, but only through a running audio context: routing
    // the voice into a suspended one would silence it.
    if (!meter.current) {
      try {
        const ctx = new AudioContext();
        await ctx.resume();
        if (ctx.state === "running") {
          const an = ctx.createAnalyser();
          an.fftSize = 512;
          ctx.createMediaElementSource(a).connect(an);
          an.connect(ctx.destination);
          meter.current = { ctx, an };
        } else ctx.close();
      } catch { /* no meter: the orb still turns */ }
    }
    try {
      await a.play();
      setBlocked(false);
    } catch {
      setBlocked(true);
      const go = () => { window.removeEventListener("pointerdown", go); start(); };
      window.addEventListener("pointerdown", go);
    }
  };

  useEffect(() => {
    const again = () => {
      home.current = state.view;
      setAsking(false);
      setOpen(true);
      setLine(null);
      if (audio.current) audio.current.currentTime = 0;
      start();
    };
    window.addEventListener("kalypso:welcome", again);
    return () => window.removeEventListener("kalypso:welcome", again);
  }, [state.view]);

  // First start: she asks whether you'd like the tour (if the webview allows sound yet).
  useEffect(() => {
    if (!open || !asking) return;
    const a = new Audio();
    a.src = a.canPlayType("audio/ogg; codecs=opus") ? askOgg : askWav;
    a.onplay = () => setAskPlaying(true);
    a.onpause = a.onended = () => setAskPlaying(false);
    askAudio.current = a;
    a.play().catch(() => {});
    return () => a.pause();
  }, []);
  const takeTour = () => { askAudio.current?.pause(); setAsking(false); start(); };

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
            light(c.view);
            if (c.view) dispatch({ type: "view", view: c.view as ViewId });
          }
        }}
      >
        <source src={ogg} type="audio/ogg; codecs=opus" />
        <source src={wav} type="audio/wav" />
      </audio>
      {open && (
        <div className={`voice-tour ${line?.view ? "on-page" : "greeting"}`} role="dialog" aria-label="A spoken tour of KALYPSO">
          {!asking && <button className="btn ghost sm voice-tour-skip" onClick={close}><X size={13} /> Skip tour</button>}
          <button className="voice-tour-orb" onClick={() => (asking ? takeTour() : playing ? audio.current?.pause() : start())} aria-label={asking ? "Take the tour" : playing ? "Pause the tour" : "Play the tour"}>
            <Orb size={220} active={playing || askPlaying} beat={beat} pulse={at} />
          </button>
          <div className="voice-tour-caption" aria-live="polite">
            <p className="voice-tour-step">
              {line?.view ? `${NAMES[line.view] ?? ""} · ${at + 1} of ${cues.length}` : blocked && !asking ? "Click anywhere to hear her" : "Welcome"}
            </p>
            <p className="voice-tour-line">{asking ? ASK : line?.text ?? "Welcome to KALYPSO."}</p>
            {asking && (
              <div className="row" style={{ gap: 8, marginTop: 8 }}>
                <button className="btn primary" autoFocus onClick={takeTour}><Play size={13} /> Take the tour</button>
                <button className="btn ghost" onClick={close}>Skip for now</button>
              </div>
            )}
            {line && !playing && <button className="btn sm" onClick={start}><Play size={12} /> Resume</button>}
            {playing && line?.view && <button className="btn ghost sm" onClick={() => audio.current?.pause()}><Pause size={12} /> Pause</button>}
          </div>
        </div>
      )}
    </>
  );
}

// "Welcome back, honey": a two-second greeting played once in the background each time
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
