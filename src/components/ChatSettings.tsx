import { useEffect, useState } from "react";
import { Trash2 } from "lucide-react";
import { api, errorMessage, isLive, syncNamespace } from "../backend";
import type { ChatSettings as Settings } from "../bindings/ChatSettings";
import type { Memory } from "../bindings/Memory";
import type { Prompt } from "../bindings/Prompt";
import { useStore, useToast } from "../store";
import type { Agent } from "../types";
import { Modal, Toggle } from "./ui";
import "../styles/prompts.css";

// ---------- Preferences kept on this machine ----------

export interface ChatPrefs {
  /** "enter": Enter sends, Shift+Enter is a new line. "mod": Ctrl/⌘+Enter sends, Enter is a new line. */
  send: "enter" | "mod";
  /** Show every step an agent takes, instead of folding long stretches. */
  expandSteps: boolean;
}

const PREFS_KEY = "kalypso.chat.prefs";
const DEFAULT_PREFS: ChatPrefs = { send: "enter", expandSteps: false };

function readPrefs(): ChatPrefs {
  try {
    return { ...DEFAULT_PREFS, ...JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}") };
  } catch {
    return DEFAULT_PREFS;
  }
}

/** The chat's local preferences, kept current when they change anywhere in the app. */
export function useChatPrefs(): [ChatPrefs, (p: Partial<ChatPrefs>) => void] {
  const [prefs, set] = useState(readPrefs);
  useEffect(() => {
    const on = () => set(readPrefs());
    window.addEventListener("kalypso:chat-prefs", on);
    return () => window.removeEventListener("kalypso:chat-prefs", on);
  }, []);
  const update = (p: Partial<ChatPrefs>) => {
    const next = { ...readPrefs(), ...p };
    try { localStorage.setItem(PREFS_KEY, JSON.stringify(next)); } catch { /* private window */ }
    window.dispatchEvent(new Event("kalypso:chat-prefs"));
  };
  return [prefs, update];
}

// ---------- The settings window ----------

type Tab = "instructions" | "memory" | "preferences";
const DEFAULTS: Settings = { instructions: "", style: "balanced", stop_when_done: true, memory: true, stop_crew: true, manage: "full" };

export function ChatSettingsModal({ master, onClose }: { master: Agent | undefined; onClose: () => void }) {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const live = isLive();
  const [tab, setTab] = useState<Tab>("instructions");
  const [settings, setSettings] = useState<Settings | null>(live ? null : DEFAULTS);
  const [saved, setSaved] = useState<Settings | null>(live ? null : DEFAULTS);
  const [memories, setMemories] = useState<Memory[]>([]);
  const [prompts, setPrompts] = useState<Prompt[]>([]);
  const [prefs, setPrefs] = useChatPrefs();

  useEffect(() => {
    if (!live) return;
    api.chatSettingsGet(state.ns).then((s) => { setSettings(s); setSaved(s); }).catch((e) => toast(errorMessage(e), "err"));
    api.memoryList(state.ns).then(setMemories).catch(() => {});
    api.promptList(state.ns).then(setPrompts).catch(() => {});
  }, [state.ns]);

  const dirty = !!settings && !!saved && JSON.stringify(settings) !== JSON.stringify(saved);
  const running = !!master && ["running", "starting", "restarting", "paused"].includes(master.status);

  const save = async (restart: boolean) => {
    if (!settings) return;
    try {
      const s = live ? await api.chatSettingsSet(state.ns, settings) : settings;
      setSettings(s);
      setSaved(s);
      if (restart && master && live) {
        // Its conversation carries on: the session is kept across a restart.
        await api.agentStop(state.ns, master.id);
        await api.agentStart(state.ns, master.id);
        await syncNamespace(state.ns, dispatch);
        toast("Saved, and kalypso restarted with it");
      } else {
        toast(running ? "Saved. kalypso uses it from its next start." : "Saved");
      }
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };

  const mine = prompts.filter((p) => master && p.agents.includes(master.id));

  return (
    <Modal wide title="Chat settings" subtitle={`For kalypso in ${state.ns}.`} onClose={onClose}>
      <div className="segmented cs-tabs">
        <button className={tab === "instructions" ? "active" : ""} onClick={() => setTab("instructions")}>Instructions</button>
        <button className={tab === "memory" ? "active" : ""} onClick={() => setTab("memory")}>Memory</button>
        <button className={tab === "preferences" ? "active" : ""} onClick={() => setTab("preferences")}>Preferences</button>
      </div>

      {!settings ? (
        <p className="faint">Loading…</p>
      ) : tab === "instructions" ? (
        <>
          <p className="cs-note">What kalypso should always keep in mind: how you work, what to avoid, who it's working for. It's added to kalypso's system prompt.</p>
          <textarea className="textarea pr-content" value={settings.instructions} onChange={(e) => setSettings({ ...settings, instructions: e.target.value })}
            placeholder={"For example:\nI work mostly in acme/platform. Ask before touching the database migrations.\nPrefer small pull requests, one change each."} />
          <div className="cs-row" style={{ borderTop: 0 }}>
            <div className="cs-row-text">
              <b>From the Playbook</b>
              <span>{mine.length ? "Also given to kalypso:" : "None given to kalypso yet."}</span>
              {mine.length > 0 && <div className="cs-assigned">{mine.map((p) => <span key={p.id} className="badge">{p.kind === "persona" ? "Persona" : "Instruction"} · {p.name}</span>)}</div>}
            </div>
            <button className="btn ghost sm" onClick={() => { onClose(); dispatch({ type: "view", view: "prompts" }); }}>Open Playbook</button>
          </div>
        </>
      ) : tab === "memory" ? (
        <MemoryTab settings={settings} setSettings={setSettings} memories={memories} setMemories={setMemories} />
      ) : (
        <>
          <div className="cs-row">
            <div className="cs-row-text"><b>Reply style</b><span>How much kalypso says when it reports back.</span></div>
            <div className="segmented">
              {(["concise", "balanced", "detailed"] as const).map((s) => (
                <button key={s} className={settings.style === s ? "active" : ""} onClick={() => setSettings({ ...settings, style: s })}>{s[0].toUpperCase() + s.slice(1)}</button>
              ))}
            </div>
          </div>
          <div className="cs-row">
            <div className="cs-row-text"><b>Stop agents when their work is done</b><span>Off: kalypso leaves them running for follow-ups.</span></div>
            <Toggle on={settings.stop_when_done} onChange={(v) => setSettings({ ...settings, stop_when_done: v })} label="Stop agents when done" />
          </div>
          <div className="cs-row">
            <div className="cs-row-text"><b>Stopping kalypso stops its agents too</b><span>Also when you start a new chat. Its unfinished plan steps are cancelled. Agents you made yourself keep running.</span></div>
            <Toggle on={settings.stop_crew} onChange={(v) => setSettings({ ...settings, stop_crew: v })} label="Stopping kalypso stops its agents" />
          </div>
          <div className="cs-row">
            <div className="cs-row-text"><b>kalypso can change KALYPSO's setup</b><span>Sandboxes, rules, budgets, secrets and plug-ins. It always asks before giving agents more reach. Its crew and plans work either way.</span></div>
            <div className="segmented">
              {([["full", "Yes"], ["read", "Read only"], ["off", "No"]] as const).map(([v, label]) => (
                <button key={v} className={settings.manage === v ? "active" : ""} onClick={() => setSettings({ ...settings, manage: v })}>{label}</button>
              ))}
            </div>
          </div>
          <div className="cs-row">
            <div className="cs-row-text"><b>Send with</b><span>The other combination adds a new line.</span></div>
            <div className="segmented">
              <button className={prefs.send === "enter" ? "active" : ""} onClick={() => setPrefs({ send: "enter" })}>Enter</button>
              <button className={prefs.send === "mod" ? "active" : ""} onClick={() => setPrefs({ send: "mod" })}>{/Mac/.test(navigator.platform) ? "⌘" : "Ctrl"}+Enter</button>
            </div>
          </div>
          <div className="cs-row">
            <div className="cs-row-text"><b>Show every step</b><span>Off: long stretches of agent work fold into one line.</span></div>
            <Toggle on={prefs.expandSteps} onChange={(v) => setPrefs({ expandSteps: v })} label="Show every step" />
          </div>
        </>
      )}

      {settings && tab !== "memory" && (
        <div className="row" style={{ marginTop: 18 }}>
          <span className="faint small">{tab === "preferences" ? "Send and steps apply right away, on this computer." : ""}</span>
          <span className="spacer" />
          <button className="btn ghost" onClick={onClose}>Close</button>
          {running && <button className="btn" disabled={!dirty} onClick={() => save(true)} title="Restart kalypso so it uses this now. The conversation carries on.">Save and restart</button>}
          <button className="btn primary" disabled={!dirty} onClick={() => save(false)}>Save</button>
        </div>
      )}
    </Modal>
  );
}

function MemoryTab({ settings, setSettings, memories, setMemories }: { settings: Settings; setSettings: (s: Settings) => void; memories: Memory[]; setMemories: (m: Memory[]) => void }) {
  const { state } = useStore();
  const toast = useToast();
  const live = isLive();

  const toggle = async (on: boolean) => {
    const next = { ...settings, memory: on };
    try {
      setSettings(live ? await api.chatSettingsSet(state.ns, next) : next);
      toast(on ? "Memory on: kalypso remembers again from its next start" : "Memory off: kalypso won't see or save memories");
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };
  const remove = async (id: string) => {
    try {
      if (live) await api.memoryDelete(state.ns, id);
      setMemories(memories.filter((m) => m.id !== id));
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };

  return (
    <>
      <div className="cs-row" style={{ borderTop: 0, paddingTop: 0 }}>
        <div className="cs-row-text">
          <b>Memory</b>
          <span>kalypso manages this itself: it saves what will matter in later chats, updates facts that change and drops ones that no longer hold. Remove anything you don't want it to keep.</span>
        </div>
        <Toggle on={settings.memory} onChange={toggle} label="Memory" />
      </div>
      <div className="cs-mem">
        {memories.length === 0 && <p className="faint small" style={{ margin: "8px 10px" }}>{settings.memory ? "Nothing yet. kalypso adds to this as you work together." : "Memory is off."}</p>}
        {memories.map((m) => (
          <div key={m.id} className="cs-mem-item">
            <p>{m.text}</p>
            <span className="cs-mem-src">{m.created_at ? m.created_at.slice(0, 10) : ""}</span>
            <button className="btn ghost sm icon danger" onClick={() => remove(m.id)} aria-label="Forget this" title="Forget this"><Trash2 size={12} /></button>
          </div>
        ))}
      </div>
    </>
  );
}
