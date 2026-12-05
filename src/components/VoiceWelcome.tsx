import { useEffect, useRef, useState } from "react";
import { Pause, Play, Volume2, X } from "lucide-react";
import ogg from "../assets/welcome/welcome.ogg";
import wav from "../assets/welcome/welcome.wav";
import cues from "../assets/welcome/welcome.json";

// The spoken welcome: a 36-second voice tour, offered once on first start and replayable from
// Settings. While a line plays, the part of the app it names lights up in the sidebar. The voice
// was made on this machine with Piper (en_US-hfc_female-medium) plus a soft hall reverb.

const SEEN = "kalypso.welcome.v1";
/** Ask the welcome to play again (Settings → General). */
export const replayWelcome = () => window.dispatchEvent(new Event("kalypso:welcome"));

type Cue = { at: number; end: number; view: string | null; text: string };

export function VoiceWelcome() {
  const [open, setOpen] = useState(() => {
    try { return localStorage.getItem(SEEN) !== "done"; } catch { return false; }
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
    window.addEventListener("kalypso:welcome", again);
    return () => { window.removeEventListener("kalypso:welcome", again); light(null); };
  }, []);

  if (!open) return null;
  return (
    <div className="voice-welcome" role="dialog" aria-label="Voice welcome">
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
  );
}
