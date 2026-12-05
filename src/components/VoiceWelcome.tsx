import { useEffect, useRef, useState } from "react";
import { Pause, Play, Volume2, X } from "lucide-react";
import ogg from "../assets/welcome/welcome.ogg";
import wav from "../assets/welcome/welcome.wav";
import backOgg from "../assets/welcome/back.ogg";
import backWav from "../assets/welcome/back.wav";
import cues from "../assets/welcome/welcome.json";
import { introPending } from "./Intro";

// The spoken welcome: a 36-second voice tour, offered once on first start and replayable from
// Settings. While a line plays, the part of the app it names lights up in the sidebar. The voice
// was made on this machine with Piper (en_US-hfc_female-medium) plus a soft hall reverb.

const SEEN = "kalypso.welcome.v1";
/** Ask the welcome to play again (Settings → General). */
export const replayWelcome = () => window.dispatchEvent(new Event("kalypso:welcome"));

type Cue = { at: number; end: number; view: string | null; text: string };

export function VoiceWelcome() {
  const [open, setOpen] = useState(() => {
    // After the intro, which hands over itself; on later starts, only until it's been heard.
    try { return !introPending() && localStorage.getItem(SEEN) !== "done"; } catch { return false; }
  });
  const [playing, setPlaying] = useState(false);
  const [line, setLine] = useState<Cue | null>(null);
  const audio = useRef<HTMLAudioElement>(null);

  const done = () => {
    try { localStorage.setItem(SEEN, "done"); } catch { /* private mode: it just offers again */ }
  };
  const light = (view: string | null) => {
    document.querySelectorAll(".nav-item.tour-lit").forEach((el) => el.classList.remove("tour-lit"));
    if (view) document.querySelector(`.nav-item[data-nav="${view}"]`)?.classList.add("tour-lit");
  };
  const close = () => {
    audio.current?.pause();
    setPlaying(false);
    setLine(null);
    light(null);
    setOpen(false);
    done();
  };

  useEffect(() => {
    const again = () => {
      setOpen(true);
      setLine(null);
      if (audio.current) audio.current.currentTime = 0;
      audio.current?.play().catch(() => {});
    };
    // Enter on the intro plays the welcome straight away (that click allows the audio); Skip
    // leaves it offered as a card.
    const afterIntro = (e: Event) => {
      const voice = (e as CustomEvent<{ voice: boolean }>).detail?.voice;
      let heard = false;
      try { heard = localStorage.getItem(SEEN) === "done"; } catch { /* offer it */ }
      if (voice) again();
      else if (!heard) setOpen(true);
    };
    window.addEventListener("kalypso:welcome", again);
    window.addEventListener("kalypso:intro-done", afterIntro);
    return () => { window.removeEventListener("kalypso:welcome", again); window.removeEventListener("kalypso:intro-done", afterIntro); light(null); };
  }, []);

  return (
    <>
      <audio
        ref={audio}
        preload="auto"
        onPlay={() => { setPlaying(true); done(); }}
        onPause={() => setPlaying(false)}
        onEnded={() => { setPlaying(false); light(null); setTimeout(close, 1600); }}
        onTimeUpdate={(e) => {
          const t = e.currentTarget.currentTime;
          const c = (cues as Cue[]).find((x) => t >= x.at && t < x.end + 0.4) ?? null;
          if (c?.text !== line?.text) { setLine(c); light(c?.view ?? null); }
        }}
      >
        <source src={ogg} type="audio/ogg; codecs=opus" />
        <source src={wav} type="audio/wav" />
      </audio>
      {open && (
        <div className="voice-welcome" role="dialog" aria-label="Voice welcome">
          <span className={`voice-welcome-orb${playing ? " on" : ""}`} aria-hidden><Volume2 size={14} /></span>
          <div className="voice-welcome-body">
            <b>{line ? "KALYPSO" : "Welcome to KALYPSO"}</b>
            <p aria-live="polite">{line?.text ?? "A 36-second spoken tour of where things are. Turn your sound on."}</p>
          </div>
          <button className="btn sm" onClick={() => (playing ? audio.current?.pause() : audio.current?.play().catch(() => {}))} aria-label={playing ? "Pause" : "Play the welcome"}>
            {playing ? <Pause size={13} /> : <Play size={13} />} {playing ? "Pause" : line ? "Resume" : "Play"}
          </button>
          <button className="btn ghost sm icon" onClick={close} aria-label="Close the welcome" title="Not now"><X size={13} /></button>
        </div>
      )}
    </>
  );
}

// "Welcome back, darling": a four-second greeting played once in the background each time
// KALYPSO opens (not on the first start, which has the intro and the tour). If the webview
// won't play sound before you've touched anything, it plays on your first click or key instead.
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
      if (introPending() || !greetingOn() || sessionStorage.getItem("kalypso.greeted")) return;
      sessionStorage.setItem("kalypso.greeted", "1");
    } catch { return; }
    const a = new Audio();
    a.src = a.canPlayType("audio/ogg; codecs=opus") ? backOgg : backWav;
    a.volume = 0.85;
    const onFirst = () => { if (!once) { once = true; a.play().catch(() => {}); } off(); };
    const off = () => { window.removeEventListener("pointerdown", onFirst); window.removeEventListener("keydown", onFirst); };
    a.play().then(() => { once = true; }).catch(() => {
      window.addEventListener("pointerdown", onFirst, { once: true });
      window.addEventListener("keydown", onFirst, { once: true });
    });
    return () => { off(); a.pause(); };
  }, []);
  return null;
}
