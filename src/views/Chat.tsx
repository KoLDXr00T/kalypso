import { useEffect, useMemo, useRef, useState } from "react";
import { Archive, ArchiveRestore, ArrowLeft, KeyRound, MessageSquare, Pause, Pencil, Play, Plus, Search, Settings2, SlidersHorizontal, Square, Trash2 } from "lucide-react";
import { api, errorMessage, isLive, syncNamespace, toAgent } from "../backend";
import type { AgentEvent } from "../bindings/AgentEvent";
import type { Chat as ChatRecord } from "../bindings/Chat";
import { legacyChatsKey, readLegacyChats } from "../chatStream";
import { openTerminals } from "../components/shell";
import { Composer, Conversation, fileToBase64, type ContextSource, useAgentConversation, useAgentGate, useOrbState } from "../components/Conversation";
import { Skeleton, Status } from "../components/ui";
import { Orb } from "../components/Orb";
import { Pecten } from "../components/Pecten";
import { Logo } from "../components/Logo";
import { ChatSettingsModal } from "../components/ChatSettings";
import { PlanCards } from "../components/PlanCards";
import { ChangeCards } from "../components/ChangeCards";
import { ChatApprovals } from "../components/ChatApprovals";
import { CLAUDE_MODELS, ConnectProvider, modelLabel, providerModels, useModelChoices, useProviders } from "../components/Providers";
import type { ModelProvider } from "../bindings/ModelProvider";
import { useNamespaced, useStore, useToast } from "../store";
import type { Agent } from "../types";
import "../styles/agents.css";

/**
 * Chat with the master agent, laid out like a chat app: your chats and your agents on the right,
 * the model on top, the conversation in the middle. kalypso plans the work, creates and runs
 * the namespace's other agents through KALYPSO, and reports back here.
 */

/** Which provider a model id belongs to: `provider/model`, or a bare Claude id. */
const providerOf = (model: string) => (model.includes("/") ? model.split("/")[0] : "anthropic");

/** The model picked for kalypso before it exists; it is created with it on the first message. */
const pickedKey = (ns: string) => `kalypso.model.${ns}`;
const picked = (ns: string) => { try { return localStorage.getItem(pickedKey(ns)) || undefined; } catch { return undefined; } };
const pick = (ns: string, model: string) => { try { localStorage.setItem(pickedKey(ns), model); } catch { /* used for this session only */ } };

/** A model to create kalypso with: the one picked, Claude Sonnet if Anthropic is connected, else the first model of a connected provider. */
async function startModel(ns: string): Promise<string | undefined> {
  const p = picked(ns);
  if (p) return p;
  const connected = (await api.providerList(ns)).filter((x) => x.connected);
  if (connected.some((x) => x.id === "anthropic")) return undefined;
  for (const x of connected) {
    const models = await providerModels(ns, x.id).catch(() => []);
    if (models.length) return `${x.id}/${models[0]}`;
  }
  return undefined;
}

const STARTERS = [
  "Find out why the tests fail on main and fix them",
  "Review my open pull requests and summarize what needs attention",
  "Research how other tools handle prompt caching and write up the options",
  "Set up an agent that watches the deploy and tells me when it breaks",
];

// ---------- Chats: each is a stretch of the master agent's transcript ----------

/** A chat begins at a moment (UTC "YYYY-MM-DD HH:MM:SS", as the core stamps events); "" is the very start. */
interface ChatRec { id: string; title: string; since: string; preview?: string; archived?: boolean }

const fromRecord = (r: ChatRecord): ChatRec => ({ id: r.id, title: r.title, since: r.since, preview: r.preview, archived: r.archived });

/** Ctrl/⌘ K → "New chat": asked for before the Ask page may be open, so it waits here until it is. */
let newChatAsked = false;
export function askNewChat() {
  newChatAsked = true;
  window.dispatchEvent(new Event("kalypso:new-chat"));
}

/**
 * The namespace's chats. In the desktop app they are stored by the core (#88); the first time,
 * the ones this browser kept are moved over. The preview keeps them in the browser's storage.
 */
function useChats(ns: string, live: boolean) {
  const [chats, setChats] = useState<ChatRec[]>(() => (live ? [] : loadChats(ns)));
  const [ready, setReady] = useState(!live);
  const reload = async () => setChats((await api.chatList(ns)).map(fromRecord));

  useEffect(() => {
    if (!live) { setChats(loadChats(ns)); return; }
    let gone = false;
    setReady(false);
    (async () => {
      try {
        const old = readLegacyChats(ns);
        if (old) {
          await api.chatImport(ns, old);
          localStorage.removeItem(legacyChatsKey(ns));
        }
      } catch { /* storage blocked: start from what the core has */ }
      try {
        const list = (await api.chatList(ns)).map(fromRecord);
        if (!gone) setChats(list);
      } finally {
        if (!gone) setReady(true);
      }
    })();
    return () => { gone = true; };
  }, [ns, live]);
  useEffect(() => { if (!live) saveChats(ns, chats); }, [chats, ns, live]);
  return { chats, setChats, ready, reload };
}

const chatsKey = (ns: string) => `kalypso.chats.${ns}`;
function loadChats(ns: string): ChatRec[] {
  try {
    const v = JSON.parse(localStorage.getItem(chatsKey(ns)) ?? "[]");
    if (Array.isArray(v) && v.length) return v;
  } catch { /* fall through */ }
  return [{ id: "first", title: "", since: "" }];
}
function saveChats(ns: string, chats: ChatRec[]) {
  try { localStorage.setItem(chatsKey(ns), JSON.stringify(chats)); } catch { /* private window */ }
}
const utcNow = () => new Date().toISOString().replace("T", " ").slice(0, 19);

/** The events inside a chat. Events still arriving live carry no time stamp yet: they belong to the newest chat. */
function inChat(events: AgentEvent[], chats: ChatRec[], i: number) {
  const since = chats[i].since;
  const until = chats[i + 1]?.since;
  const newest = i === chats.length - 1;
  return events.filter((e) => (e.ts ? e.ts >= since && (!until || e.ts < until) : newest));
}

const titleOf = (events: AgentEvent[]) => {
  const first = events.find((e) => e.kind === "input")?.text.trim();
  return first ? (first.length > 48 ? `${first.slice(0, 46)}…` : first) : "";
};

export function Chat() {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const { loading, agents } = useNamespaced();
  const live = isLive();
  const { connected } = useProviders();
  const master = useMemo(() => (live ? agents.find((a) => a.master) : SAMPLE_MASTER), [agents, live]);
  const team = agents.filter((a) => !a.master);
  const convo = useAgentConversation(state.ns, master);
  const { chats, setChats, ready, reload } = useChats(state.ns, live);
  // null: the current (newest) chat.
  const [openId, setOpenId] = useState<string | null>(null);
  const [member, setMember] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [found, setFound] = useState<string[] | null>(null);
  const [renaming, setRenaming] = useState<{ id: string; title: string } | null>(null);
  const viewing = team.find((a) => a.id === member);
  const latest = chats.length - 1;
  const openAt = chats.findIndex((c) => c.id === openId);
  const open = openAt < 0 ? latest : openAt;
  const setOpen = (i: number) => setOpenId(i === latest ? null : chats[i]?.id ?? null);

  // Search titles and what was said; the preview searches titles only.
  useEffect(() => {
    const q = query.trim();
    if (!q) return setFound(null);
    if (!live) return setFound(chats.filter((c) => c.title.toLowerCase().includes(q.toLowerCase())).map((c) => c.id));
    const t = window.setTimeout(() => { api.chatSearch(state.ns, q).then(setFound).catch(() => setFound([])); }, 200);
    return () => window.clearTimeout(t);
  }, [query, state.ns, live, chats]);
  // Show more history once there is more than one chat.
  useEffect(() => { if (chats.length > 1 && convo.hasEarlier) convo.showEarlier(); }, [chats.length, convo.hasEarlier]);

  const newChat = async () => {
    setMember(null);
    const current = chats[chats.length - 1];
    if (!inChat(convo.events, chats, chats.length - 1).length && current) return setOpen(chats.length - 1);
    try {
      if (live) {
        await api.chatCreate(state.ns);
        await reload();
      } else {
        setChats([...chats, { id: `c${Date.now()}`, title: "", since: utcNow() }]);
      }
      await syncNamespace(state.ns, dispatch);
    } catch (e) {
      return toast(errorMessage(e), "err");
    }
    setOpenId(null);
  };

  // Ctrl/⌘ K → New chat, whether the page was open or not.
  const newChatRef = useRef(newChat);
  newChatRef.current = newChat;
  useEffect(() => {
    if (!ready) return;
    const on = () => { if (newChatAsked) { newChatAsked = false; newChatRef.current(); } };
    on();
    window.addEventListener("kalypso:new-chat", on);
    return () => window.removeEventListener("kalypso:new-chat", on);
  }, [ready]);

  const rename = async (id: string, title: string) => {
    setRenaming(null);
    try {
      if (live) await api.chatRename(state.ns, id, title);
      setChats((cs) => cs.map((c) => (c.id === id ? { ...c, title: title.trim() } : c)));
    } catch (e) { toast(errorMessage(e), "err"); }
  };
  const archive = async (id: string, archived: boolean) => {
    try {
      if (live) await api.chatArchive(state.ns, id, archived);
      setChats((cs) => cs.map((c) => (c.id === id ? { ...c, archived } : c)));
      if (archived && id === openId) setOpenId(null);
      toast(archived ? "Chat archived. Search finds it." : "Chat back in the list");
    } catch (e) { toast(errorMessage(e), "err"); }
  };
  const remove = async (id: string) => {
    if (!window.confirm("Delete this chat and everything said in it? This can't be undone.")) return;
    try {
      if (live) {
        await api.chatDelete(state.ns, id);
        await reload();
        await syncNamespace(state.ns, dispatch);
      } else {
        setChats((cs) => (cs.length > 1 ? cs.filter((c) => c.id !== id) : cs));
      }
      setOpenId(null);
      toast("Chat deleted");
    } catch (e) { toast(errorMessage(e), "err"); }
  };

  if (loading || !ready) return <div className="chat"><div className="chat-main" style={{ padding: 32 }}><Skeleton rows={4} /></div></div>;

  const titled = chats.map((c, i) => ({ ...c, label: c.title || c.preview || titleOf(inChat(convo.events, chats, i)) }));
  const listed = titled
    .map((c, i) => ({ ...c, i }))
    .filter((c) => (found ? found.includes(c.id) : (c.label || c.i === latest) && !c.archived))
    .reverse();

  return (
    <div className="chat">

      {viewing ? (
        <MemberThread agent={viewing} onBack={() => setMember(null)} />
      ) : (
        <MasterThread
          master={master}
          events={inChat(convo.events, chats, open)}
          runs={convo.runs}
          loading={convo.loading}
          past={open !== latest}
          toLatest={() => setOpenId(null)}
          send={convo.send}
          hasKey={!live || (master ? connected.some((p) => p.id === providerOf(master.model)) : connected.length > 0)}
          plans={<><ChatApprovals ns={state.ns} /><PlanCards ns={state.ns} since={chats[open]?.since ?? ""} until={chats[open + 1]?.since ?? ""} agents={team} /><ChangeCards ns={state.ns} since={chats[open]?.since ?? ""} until={chats[open + 1]?.since ?? ""} masterId={master?.id} /></>}
        />
      )}
      <aside className="chat-side" aria-label="Chats and agents">
        <button className="chat-new" onClick={newChat}>
          <Plus size={15} /> New chat
        </button>
        <div className="chat-side-label">Chats</div>
        <label className="chat-search">
          <Search size={12} />
          <input value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Search chats" aria-label="Search chats" spellCheck={false}
            onKeyDown={(e) => { if (e.key === "Escape") setQuery(""); }} />
        </label>
        <div className="chat-list">
          {listed.map((c) => renaming?.id === c.id ? (
            <form key={c.id} className="chat-item on" onSubmit={(e) => { e.preventDefault(); rename(c.id, renaming.title); }}>
              <Pencil size={13} />
              <input className="chat-rename" autoFocus value={renaming.title} maxLength={120} aria-label="Chat name"
                onChange={(e) => setRenaming({ id: c.id, title: e.target.value })}
                onBlur={() => rename(c.id, renaming.title)}
                onKeyDown={(e) => { if (e.key === "Escape") setRenaming(null); }} />
            </form>
          ) : (
            <div key={c.id} className={`chat-item ${!viewing && c.i === open ? "on" : ""}`}>
              <button className="chat-item-open" onClick={() => { setMember(null); setOpen(c.i); }} onDoubleClick={() => setRenaming({ id: c.id, title: c.title || c.label })}>
                <MessageSquare size={13} />
                <span className="clip">{c.label || "New chat"}</span>
                {c.archived && <span className="faint small">archived</span>}
              </button>
              <span className="chat-item-acts">
                <button className="btn ghost sm icon" onClick={() => setRenaming({ id: c.id, title: c.title || c.label })} title="Rename" aria-label="Rename"><Pencil size={11} /></button>
                {c.i !== latest && (
                  <>
                    <button className="btn ghost sm icon" onClick={() => archive(c.id, !c.archived)} title={c.archived ? "Back to the list" : "Archive"} aria-label={c.archived ? "Unarchive" : "Archive"}>
                      {c.archived ? <ArchiveRestore size={11} /> : <Archive size={11} />}
                    </button>
                    <button className="btn ghost sm icon danger" onClick={() => remove(c.id)} title="Delete" aria-label="Delete"><Trash2 size={11} /></button>
                  </>
                )}
              </span>
            </div>
          ))}
          {found && listed.length === 0 && <p className="chat-side-empty">No chat mentions that.</p>}
        </div>
        <div className="chat-side-label">
          Crew <span className="faint">{team.filter((a) => a.status === "running").length ? `${team.filter((a) => a.status === "running").length} working` : ""}</span>
        </div>
        <div className="chat-list agents">
          {team.map((a) => (
            <button key={a.id} className={`chat-item ${a.id === member ? "on" : ""}`} onClick={() => setMember(a.id)} title={a.role}>
              <Pecten size={22} active={a.status === "running"} />
              <span className="clip">{a.name}</span>
              {a.status === "running" && <span className="chat-item-live" aria-label="working" />}
            </button>
          ))}
          {team.length === 0 && <p className="chat-side-empty">kalypso creates agents as it needs them.</p>}
        </div>
        <button className="btn ghost sm chat-manage" onClick={() => dispatch({ type: "view", view: "agents" })}><SlidersHorizontal size={12} /> Manage crew</button>
      </aside>
    </div>
  );
}

interface MasterProps {
  master: Agent | undefined;
  events: AgentEvent[];
  runs: ReturnType<typeof useAgentConversation>["runs"];
  loading: boolean;
  past: boolean;
  toLatest: () => void;
  send: (text: string) => Promise<void>;
  hasKey: boolean;
  /** kalypso's plans for this chat (#89), shown above the message box. */
  plans: React.ReactNode;
}

/** The conversation with kalypso: a start screen for a new chat, the thread after. */
function MasterThread({ master, events, runs, loading, past, toLatest, send: sampleSend, hasKey, plans }: MasterProps) {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const live = isLive();
  const [busy, setBusy] = useState(false);
  const [draft, setDraft] = useState("");
  const [sent, setSent] = useState(0);
  // Every change to the draft is a beat for the orb.
  const [beat, setBeat] = useState(0);
  const type = (v: string) => { setDraft(v); setBeat((n) => n + 1); };
  const [pending, setPending] = useState<{ text: string; status: string } | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const sync = () => syncNamespace(state.ns, dispatch);

  // The message shows at once; KALYPSO creates kalypso and starts it as needed behind it.
  useEffect(() => {
    if (pending && events.some((e) => e.kind === "input" && e.text === pending.text)) setPending(null);
  }, [events, pending]);

  const send = async (text: string) => {
    setSent((n) => n + 1);
    if (!live) return sampleSend(text);
    setPending({ text, status: master && master.status === "running" ? "Thinking" : "Starting kalypso" });
    try {
      let m = master;
      if (!m) {
        m = toAgent(await api.masterEnsure(state.ns, await startModel(state.ns)));
        await sync();
      }
      if (m.status === "paused") {
        throw new Error(/^budget:/i.test(m.statusReason ?? "") ? `kalypso is paused at the budget (${m.statusReason!.replace(/^budget:\s*/i, "")}). Raise it on Spend, then resume.` : "kalypso is paused. Resume it first.");
      }
      if (!["running", "starting", "restarting"].includes(m.status)) {
        await api.agentStart(state.ns, m.id);
        await sync();
      }
      setPending({ text, status: "Thinking" });
      await api.agentSend(state.ns, m.id, text);
      setDraft("");
    } catch (e) {
      setPending(null);
      throw e;
    }
  };

  // Files go into kalypso's sandbox; kalypso is created first if this is the first message.
  const attachForMaster = async (file: File) => {
    let m = master;
    if (!m) {
      m = toAgent(await api.masterEnsure(state.ns, await startModel(state.ns)));
      await sync();
    }
    return api.agentAttach(state.ns, m.id, file.name, await fileToBase64(file));
  };

  // Context for a message (#88): what an open terminal shows, or a task from the Board.
  const sources: ContextSource[] = [
    { kind: "terminal", label: "Terminal output", items: async () => openTerminals().map((t) => ({ label: `Terminal · ${t.label}`, body: t.text })) },
    ...(live ? [{
      kind: "task" as const, label: "Board tasks",
      items: async () => (await api.taskList(state.ns)).slice(0, 30).map((t) => ({
        label: `Task · ${t.title}`,
        body: [`Title: ${t.title}`, `Status: ${t.status}${t.status_note ? ` (${t.status_note})` : ""}`, t.description && `Description:\n${t.description}`, t.result && `Result:\n${t.result.slice(0, 4000)}`].filter(Boolean).join("\n\n"),
      })),
    }] : []),
  ];

  const act = (done: string, fn: () => Promise<unknown>) => {
    setBusy(true);
    fn().then(sync).then(() => toast(done)).catch((e) => toast(errorMessage(e), "err")).finally(() => setBusy(false));
  };

  const lastInput = [...events].reverse().find((e) => e.kind === "input")?.text;
  const retry = lastInput ? () => { send(lastInput).catch((e) => toast(errorMessage(e), "err")); } : undefined;
  const working = live && master?.status === "running";
  const fresh = !loading && events.length === 0 && !pending;

  // The pinned orb: busy while a message is on its way or unanswered, a wave on each reply.
  const lastIn = events.map((e) => e.kind).lastIndexOf("input");
  const lastEnd = Math.max(events.map((e) => e.kind).lastIndexOf("result"), events.map((e) => e.kind).lastIndexOf("error"));
  const thinking = !!pending || (working && lastIn > lastEnd);
  const replies = events.filter((e) => e.kind === "text" || e.kind === "result").length;
  const [received, setReceived] = useState(0);
  const seenReplies = useRef<number | null>(null);
  useEffect(() => {
    if (loading) return;
    if (seenReplies.current !== null && replies > seenReplies.current) setReceived((n) => n + 1);
    seenReplies.current = replies;
  }, [replies, loading]);

  const head = (
    <header className="chat-top">
      {!fresh && (
        <span className="chat-top-orb" aria-hidden="true">
          <Orb size={78} active={thinking} pulse={sent + received} beat={beat} />
        </span>
      )}
      <ModelPicker master={master} />
      <span className="spacer" />
      {master && live && <Status value={master.status} />}
      {live && master?.status === "running" && <button className="btn ghost sm" disabled={busy} onClick={() => act("kalypso paused", () => api.agentPause(state.ns, master.id))}><Pause size={12} /> Pause</button>}
      {live && master?.status === "paused" && <button className="btn ghost sm" disabled={busy} onClick={() => act("kalypso resumed", () => api.agentResume(state.ns, master.id))}><Play size={12} /> Resume</button>}
      {live && master && ["running", "starting", "restarting", "paused"].includes(master.status) && (
        <button className="btn ghost sm" disabled={busy} onClick={() => act("kalypso stopped", () => api.agentStop(state.ns, master.id))} title="Stops kalypso. The agents it started keep running.">
          <Square size={12} /> Stop
        </button>
      )}
      <button className="btn ghost sm icon" onClick={() => setSettingsOpen(true)} title="Chat settings: instructions, memory and preferences" aria-label="Chat settings"><Settings2 size={15} /></button>
      {settingsOpen && <ChatSettingsModal master={master} onClose={() => setSettingsOpen(false)} />}
    </header>
  );

  const keyCard = !hasKey && <ConnectModel master={master} />;
  // Paused by the gateway at the budget (#88): say why, and where to raise it.
  const budgetStop = master?.status === "paused" && /^budget:/i.test(master.statusReason ?? "") ? master.statusReason!.replace(/^budget:\s*/i, "") : "";
  const blocked = !hasKey ? <>Connect a model above to start.</>
    : budgetStop ? <>Paused at the budget: {budgetStop}. <button className="link" onClick={() => dispatch({ type: "view", view: "budget" })}>Raise it on Spend</button>, then <button className="link" disabled={busy} onClick={() => act("kalypso resumed", () => api.agentResume(state.ns, master!.id))}>resume</button>.</>
    : master?.status === "paused" ? <>kalypso is paused. <button className="link" disabled={busy} onClick={() => act("kalypso resumed", () => api.agentResume(state.ns, master.id))}>Resume it</button> to continue.</>
    : undefined;

  if (fresh && !past) {
    return (
      <section className="chat-main" aria-label="New chat">
        {head}
        <div className="chat-start">
          <div className="chat-start-inner">
            <Orb size={124} active={!!pending} pulse={sent} beat={beat} className="chat-orb" label="kalypso" />
            <h1 className="chat-hello">What should we work on?</h1>
            <p className="chat-hello-sub">kalypso plans the work, creates agents for each part, and reports back here.</p>
            {keyCard}
            <Composer onSend={send} placeholder="Ask anything, or describe the work" autoFocus value={draft} onValue={type} large blocked={blocked} attach={live ? attachForMaster : undefined} sources={sources} />
            {hasKey && (
              <div className="chat-starters">
                {STARTERS.map((s) => <button key={s} className="chat-starter" onClick={() => type(s)}>{s}</button>)}
              </div>
            )}
          </div>
        </div>
      </section>
    );
  }

  return (
    <section className="chat-main" aria-label="Conversation with kalypso">
      {head}
      <Conversation events={events} runs={runs} loading={loading} working={working} pending={pending} onRetry={past ? undefined : retry} who={{ name: "kalypso", mark: <Logo size={26} fine /> }} />
      {plans}
      {past ? (
        <div className="cv-composer blocked"><div className="cv-composer-foot"><span className="cv-composer-hint">This is an earlier chat. <button className="link" onClick={toLatest}>Go to the current one</button> to keep talking.</span></div></div>
      ) : (
        <>
          {keyCard && <div className="chat-key-wrap">{keyCard}</div>}
          <Composer onSend={send} placeholder="Message kalypso" value={draft} onValue={type} blocked={blocked} attach={live ? attachForMaster : undefined} sources={sources} />
        </>
      )}
    </section>
  );
}

/** The model kalypso thinks with, from any connected provider, switchable like in any chat app. */
function ModelPicker({ master }: { master: Agent | undefined }) {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const { connected } = useProviders();
  const choices = useModelChoices(connected);
  const [chosen, setChosen] = useState(() => picked(state.ns));
  const fallback = connected.some((p) => p.id === "anthropic") ? CLAUDE_MODELS[0].id : choices.find((c) => c.models.length)?.models[0]?.id ?? CLAUDE_MODELS[0].id;
  const current = master?.model ?? chosen ?? fallback;
  const known = choices.some((c) => c.models.some((m) => m.id === current));
  const change = async (model: string) => {
    if (!master || !isLive()) {
      pick(state.ns, model);
      setChosen(model);
      return toast(`kalypso starts on ${modelLabel(model)}`);
    }
    try {
      const running = ["running", "starting", "restarting", "paused"].includes(master.status);
      if (running) await api.agentStop(state.ns, master.id);
      // Moving between Claude and another provider changes its runtime too; the core does that.
      await api.agentUpdate(state.ns, master.id, { model });
      await syncNamespace(state.ns, dispatch);
      toast(`kalypso now uses ${modelLabel(model)}`);
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };
  return (
    <label className="chat-model" title="The model kalypso thinks with. Agents it creates use the same one unless it picks another. Connect more providers in Settings, Models.">
      <span className="chat-model-mark"><Logo size={22} fine /></span>
      <span className="chat-model-name">kalypso</span>
      <select className="chat-model-select" value={current} onChange={(e) => change(e.target.value)}>
        {!known && <option value={current}>{modelLabel(current)}</option>}
        {choices.map((c) => (
          <optgroup key={c.provider.id} label={c.provider.name}>
            {c.loading && <option disabled>Loading models…</option>}
            {!c.loading && c.models.length === 0 && <option disabled>No models listed</option>}
            {c.models.map((m) => <option key={m.id} value={m.id}>{m.label}</option>)}
          </optgroup>
        ))}
      </select>
    </label>
  );
}

/** No provider for kalypso's model yet: connect one right here instead of hunting through Settings. */
function ConnectModel({ master }: { master: Agent | undefined }) {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const { providers, reload } = useProviders();
  const connected = async (p: ModelProvider, models: string[]) => {
    reload();
    // kalypso follows the provider just connected when its own isn't there.
    const model = p.id === "anthropic" ? CLAUDE_MODELS[0].id : models[0] ? `${p.id}/${models[0]}` : undefined;
    if (!model) return;
    if (!master) return pick(state.ns, model);
    if (providerOf(master.model) === p.id) return;
    try {
      if (["running", "starting", "restarting", "paused"].includes(master.status)) await api.agentStop(state.ns, master.id);
      await api.agentUpdate(state.ns, master.id, { model });
      await syncNamespace(state.ns, dispatch);
      toast(`kalypso now uses ${modelLabel(model)}`);
    } catch (e) {
      toast(errorMessage(e), "err");
    }
  };
  return (
    <div className="chat-key">
      <div className="chat-key-title"><KeyRound size={14} /> Connect a model</div>
      <p>
        kalypso needs a model provider for <b>{state.ns}</b>: Anthropic, OpenAI, Gemini, Mistral, DeepSeek, Groq, OpenRouter, Ollama on this machine, or anything OpenAI-compatible.
        Keys are stored in the vault, added to model calls by KALYPSO, and never shown to agents.
      </p>
      {providers ? <ConnectProvider providers={providers} onConnected={connected} compact /> : null}
    </div>
  );
}

/** One agent's own conversation, opened from the list. */
function MemberThread({ agent: a, onBack }: { agent: Agent; onBack: () => void }) {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const convo = useAgentConversation(state.ns, a);
  const gate = useAgentGate(a, () => syncNamespace(state.ns, dispatch));
  const orb = useOrbState(convo.events, gate.working, convo.loading);
  // Its replies, counted once the transcript has loaded: each new one fans the shell open.
  const replies = convo.events.filter((e) => e.kind === "text" || e.kind === "result" || e.kind === "error").length;
  const [received, setReceived] = useState(0);
  const seen = useRef<number | null>(null);
  useEffect(() => {
    if (convo.loading) return;
    if (seen.current !== null && replies > seen.current) setReceived((n) => n + 1);
    seen.current = replies;
  }, [replies, convo.loading]);
  useEffect(() => { seen.current = null; }, [a.id]);
  useEffect(() => {
    const esc = (e: KeyboardEvent) => e.key === "Escape" && onBack();
    window.addEventListener("keydown", esc);
    return () => window.removeEventListener("keydown", esc);
  }, [onBack]);
  return (
    <section className="chat-main" aria-label={`Conversation with ${a.name}`}>
      <header className="chat-top">
        <button className="btn ghost sm icon" onClick={onBack} title="Back to kalypso (Esc)" aria-label="Back to kalypso"><ArrowLeft size={14} /></button>
        <span className="chat-crew-mark"><Pecten size={38} active={gate.working} pulse={received} label={`${a.name}${gate.working ? ", working" : ""}`} /></span>
        <span className="chat-top-orb" aria-hidden="true"><Orb size={78} active={orb.thinking} pulse={orb.received} /></span>
        <div className="chat-top-who">
          <div className="chat-head-name"><span className="clip">{a.name}</span><Status value={a.status} /></div>
          <div className="chat-head-sub clip"><span className="mono">{a.model || a.runtime}</span>{a.role ? ` · ${a.role}` : ""}</div>
        </div>
        <span className="spacer" />
        <button
          className="btn ghost sm"
          title="Clear its history: the next message starts a fresh conversation. Earlier runs stay readable."
          onClick={() => api.agentNewConversation(state.ns, a.id).then(() => syncNamespace(state.ns, dispatch)).then(() => toast(`New conversation with ${a.name}. It starts again with your next message.`)).catch((e) => toast(errorMessage(e), "err"))}
        >
          <Plus size={12} /> New conversation
        </button>
        <button className="btn ghost sm" onClick={() => dispatch({ type: "view", view: "agents", focus: a.id })}><SlidersHorizontal size={12} /> Details</button>
      </header>
      <Conversation events={convo.events} runs={convo.runs} loading={convo.loading} working={gate.working} onShowEarlier={convo.hasEarlier ? convo.showEarlier : undefined}
        who={{ name: a.name, mark: <Pecten size={26} active={gate.working} pulse={received} /> }}
        empty={<div className="chat-crew-empty"><Pecten size={96} active={gate.working} pulse={received} /><span>{gate.working ? `${a.name} is working on it.` : `${a.name} hasn't done anything yet. Send it a message to give it work.`}</span></div>} />
      <Composer onSend={convo.send} placeholder={`Message ${a.name} directly`} blocked={gate.blocked}
        attach={isLive() && a.sandboxId ? async (f) => api.agentAttach(state.ns, a.id, f.name, await fileToBase64(f)) : undefined} />
    </section>
  );
}

// ---------- Sample data, for the browser preview ----------

const SAMPLE_MASTER: Agent = {
  id: "master-sample", ns: "work", name: "kalypso", role: "Coordinates your agents", model: "claude-sonnet-5-5", status: "running", master: true,
  sandboxId: "sb", skills: [], mcps: [], secrets: [], config: "",
};
