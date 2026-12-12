import type { Agent } from "./types";
import { sanitizePrefs } from "./prefs";
import { setTerminalPrefs } from "./components/shell";
import { useEffect, useRef, useState, type JSX } from "react";
import { AstryxLook } from "./components/AstryxLook";

import { revealWindow } from "./window";
import { WindowControls } from "./components/WindowControls";
import { ApprovalPrompt } from "./components/ApprovalPrompt";
import { api, errorMessage, isLive, openUrl, onAgentUpdate, onEngine, onBudgetAlert, onSandboxStatus, syncNamespace, toNamespace, type CoreInfo } from "./backend";
import { applyAppearance, sanitizeAppearance } from "./appearance";
import { NeuralWeb, Spider } from "./components/Ambient";
import { CommandPalette } from "./components/CommandPalette";
import { Sidebar, TopNav } from "./components/Sidebar";
import { VoiceWelcome, WelcomeBack } from "./components/VoiceWelcome";
import { Topbar } from "./components/Topbar";
import { PageBoundary, ShortcutsSheet, Toasts } from "./components/ui";
import { useNamespaced, useStore, useToast } from "./store";
import type { ViewId } from "./types";
import { Overview } from "./views/Overview";
import { Analytics } from "./views/Analytics";
import { Auth } from "./views/Auth";
import { Tracker } from "./views/Tracker";
import { Git } from "./views/Git";
import { TOOLS, ToolsLayer, currentToolTab, tabHasTool } from "./views/Terminal";
import { Agents } from "./views/Agents";
import { Chat } from "./views/Chat";
import { Prompts } from "./views/Prompts";
import { Sandboxes } from "./views/Sandboxes";
import { Secrets } from "./views/Secrets";
import { Connections } from "./views/Connections";
import { Budget } from "./views/Budget";
import { Registry } from "./views/Registry";
import { Integrations } from "./views/Integrations";
import { Policies } from "./views/Policies";
import { Memory } from "./views/Memory";
import { Inbox } from "./views/Inbox";
import { SettingsView } from "./views/Settings";
import { UpdateNotice } from "./components/UpdateNotice";
import { Setup } from "./views/Setup";

const views: Record<ViewId, () => JSX.Element> = {
  chat: Chat,
  overview: Overview,
  analytics: Analytics,
  agents: Agents,
  prompts: Prompts,
  memory: Memory,
  inbox: Inbox,
  tracker: Tracker,
  git: Git,
  sandboxes: Sandboxes,
  secrets: Secrets,
  connections: Connections,
  budget: Budget,
  registry: Registry,
  integrations: Integrations,
  policies: Policies,
  settings: SettingsView,
};

export function App() {
  const { state, dispatch } = useStore();
  const { agents, policies } = useNamespaced();

  useEffect(() => applyAppearance(state.appearance), [state.appearance]);
  // Colours are applied, so the first frame is the real one: show the window now.
  useEffect(() => void revealWindow().catch(() => {}), []);
  // The desktop webview can't open web links itself: send them to the system browser.
  useEffect(() => {
    if (!isLive()) return;
    const onClick = (e: MouseEvent) => {
      const a = (e.target as Element | null)?.closest?.("a[href]") as HTMLAnchorElement | null;
      if (!a || !/^https?:\/\//.test(a.href)) return;
      e.preventDefault();
      openUrl(a.href);
    };
    document.addEventListener("click", onClick);
    return () => document.removeEventListener("click", onClick);
  }, []);

  // Desktop build: namespaces, secrets and sandboxes come from the Rust core.
  const toast = useToast();
  const [core, setCore] = useState<CoreInfo | null>(null);
  useEffect(() => {
    if (!isLive() || !state.session) return;
    api.coreInfo().then(setCore).catch(() => setCore(null));
    api.nsList()
      .then((list) => dispatch({ type: "hydrateNamespaces", namespaces: list.map(toNamespace) }))
      .catch((e) => toast(errorMessage(e), "err"));
  }, [state.session, dispatch, toast]);
  useEffect(() => {
    if (!isLive() || !state.session) return;
    syncNamespace(state.ns, dispatch).catch((e) => toast(errorMessage(e), "err"));
  }, [state.ns, state.session, dispatch, toast]);
  // Appearance and preferences live in the core's settings table.
  const prefsLoaded = useRef(false);
  useEffect(() => {
    if (!isLive() || !state.session) return;
    prefsLoaded.current = false;
    Promise.all([api.settingsGet("appearance"), api.settingsGet("preferences")])
      .then(([look, prefs]) => {
        const patch = sanitizeAppearance(look);
        if (Object.keys(patch).length) dispatch({ type: "appearance", patch });
        const p = (prefs ?? {}) as { showCode?: unknown; ambient?: unknown };
        if (typeof p.showCode === "boolean") dispatch({ type: "showCode", value: p.showCode });
        if (typeof p.ambient === "boolean") dispatch({ type: "ambient", value: p.ambient });
        const rest = sanitizePrefs(prefs);
        if (Object.keys(rest).length) dispatch({ type: "prefs", patch: rest });
      })
      .catch((e) => toast(errorMessage(e), "err"))
      .finally(() => { prefsLoaded.current = true; });
  }, [state.session, dispatch, toast]);
  useEffect(() => {
    if (!isLive() || !state.session || !prefsLoaded.current) return;
    // Debounced so dragging a colour picker doesn't write on every frame.
    const t = setTimeout(() => api.settingsSet("appearance", state.appearance).catch(() => {}), 400);
    return () => clearTimeout(t);
  }, [state.appearance, state.session]);
  useEffect(() => {
    if (!isLive() || !state.session || !prefsLoaded.current) return;
    // The core reads notifyBudget, notifyApprovals and approvalTimeoutMin from here.
    api.settingsSet("preferences", { showCode: state.showCode, ambient: state.ambient, ...state.prefs }).catch(() => {});
  }, [state.showCode, state.ambient, state.prefs, state.session]);

  // Open the chosen start page and namespace once per launch or sign-in.
  const booted = useRef(false);
  useEffect(() => {
    if (!state.session) { booted.current = false; return; }
    if (booted.current) return;
    booted.current = true;
    const { startView, defaultNs } = state.prefs;
    if (defaultNs !== "last" && defaultNs !== state.ns && state.namespaces.some((n) => n.id === defaultNs)) dispatch({ type: "ns", ns: defaultNs });
    if (startView !== "last" && startView !== state.view) dispatch({ type: "view", view: startView });
  }, [state.session, state.namespaces]);

  useEffect(() => {
    document.documentElement.classList.toggle("reduce-motion", state.prefs.reduceMotion);
  }, [state.prefs.reduceMotion]);
  useEffect(() => {
    setTerminalPrefs({ fontSize: state.prefs.termFontSize, cursorStyle: state.prefs.termCursor, scrollback: state.prefs.termScrollback });
  }, [state.prefs.termFontSize, state.prefs.termCursor, state.prefs.termScrollback]);

  // Containers changed outside KALYPSO (CLI, crash, engine restart) show up without a refresh.
  useEffect(() => {
    if (!isLive() || !state.session) return;
    const off = onSandboxStatus((e) => {
      if (e.ns === state.ns) syncNamespace(state.ns, dispatch).catch(() => {});
    });
    return () => void off.then((unlisten) => unlisten());
  }, [state.ns, state.session, dispatch]);

  // The engine connects, stops and starts by itself: refresh what depends on it, and say so.
  useEffect(() => {
    if (!isLive() || !state.session) return;
    const off = onEngine((kind) => {
      api.coreInfo().then(setCore).catch(() => {});
      syncNamespace(state.ns, dispatch).catch(() => {});
      if (kind === "starting") toast("Starting Podman…");
      else if (kind === "none") toast("No container engine is running, so sandboxes are stopped. KALYPSO reconnects when it's back.", "warn");
      else toast(`${kind === "podman" ? "Podman" : kind === "docker" ? "Docker" : kind} connected. You can create sandboxes now.`);
    });
    return () => void off.then((unlisten) => unlisten());
  }, [state.ns, state.session, dispatch]);

  // Agents change state on their own (crashes, restarts, budget pauses); keep the store current.
  useEffect(() => {
    if (!isLive() || !state.session) return;
    const off = onAgentUpdate((u) => {
      if (u.status) dispatch({ type: "agentLive", id: u.agent_id, status: u.status as Agent["status"], reason: u.reason ?? "" });
      // An agent was created or deleted outside this window (by the master agent): reload the list.
      else if (!u.event && u.ns === state.ns) syncNamespace(u.ns, dispatch).catch(() => {});
    });
    return () => void off.then((unlisten) => unlisten());
  }, [state.session, state.ns, dispatch]);

  // Budget alerts are desktop notifications too; inside the app they show as a notice.
  useEffect(() => {
    if (!isLive() || !state.session) return;
    const off = onBudgetAlert((e) => toast(e.message, "warn"));
    return () => void off.then((unlisten) => unlisten());
  }, [state.session, toast]);

  const [narrow, setNarrow] = useState(() => typeof window !== "undefined" && window.matchMedia("(max-width: 1100px)").matches);
  useEffect(() => {
    const mq = window.matchMedia("(max-width: 1100px)");
    const on = () => setNarrow(mq.matches);
    mq.addEventListener("change", on);
    return () => mq.removeEventListener("change", on);
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!state.session || !(e.ctrlKey || e.metaKey)) return;
      const key = e.key.toLowerCase();
      if (key === "k") {
        e.preventDefault();
        dispatch({ type: "palette", open: !state.paletteOpen });
      } else if (key === "b") {
        e.preventDefault();
        dispatch({ type: "sidebar", open: !state.sidebarOpen });
      } else if (key === "`" && e.ctrlKey) {
        e.preventDefault();
        dispatch(state.toolsOpen ? { type: "tools", open: false } : { type: "openTool", tool: "terminal" });
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [dispatch, state.paletteOpen, state.sidebarOpen, state.toolsOpen, state.session]);

  // The tools layer mounts on first open and stays mounted so shells keep running.
  const toolsSeen = useRef(false);
  if (state.toolsOpen) toolsSeen.current = true;
  const toolTab = currentToolTab(state);

  if (!state.session) return <><div className="win-strip" data-tauri-drag-region><WindowControls /></div><Auth /></>;

  const View = views[state.view];
  const pos = state.prefs.sidebarPosition;
  // Narrow windows fall back to the rail; the choice you made comes back when there's room.
  const expanded = state.sidebarOpen && !narrow;
  const mode = pos === "top" ? "top" : expanded ? "expanded" : state.prefs.collapseTo === "hidden" ? "hidden" : "rail";
  return (
    <AstryxLook>
    <>
      {state.ambient && <NeuralWeb theme={state.appearance.theme} active />}
      <div className={`shell pos-${pos} mode-${mode} density-${state.prefs.density}`} data-tauri-drag-region>
        {pos === "top" ? <TopNav /> : <Sidebar rail={mode === "rail"} hidden={mode === "hidden"} />}
        <div className="main">
          <Topbar />
          {state.ambient && <Spider />}
          <main className="content">
            {/* Remount on namespace or view change so per-view state never leaks across namespaces. */}
            <div className="page" key={`${state.ns}-${state.view}`}>
              <PageBoundary page={state.view}>
                <View />
              </PageBoundary>
            </div>
          </main>
          {toolsSeen.current && <ToolsLayer />}
          <VoiceWelcome />
          <WelcomeBack />
          <footer className="statusbar">
            {core ? (
              <span title={`KALYPSO core ${core.version}`}>
                <span className={`dot ${core.runtime === "none" || core.runtime === "starting" ? "warn" : "ok"}`} />
                {core.runtime === "none" ? "No container runtime" : core.runtime === "starting" ? "Starting Podman…" : `${core.runtime[0].toUpperCase()}${core.runtime.slice(1)} connected`}, keys in {core.key_source === "keychain" ? "OS keychain" : core.key_source === "file" ? "key file" : "memory"}
              </span>
            ) : (
              <span><span className="dot" /> Sample data</span>
            )}
            <span>{agents.filter((a) => a.status === "running").length} agents running</span>
            <span>{policies.filter((p) => p.enabled).length} policies active</span>
            <span className="spacer" />
            {TOOLS.map(({ kind, label, icon: Icon }) => {
              const on = state.toolsOpen && tabHasTool(toolTab, kind);
              return (
                <button key={kind} className={`status-tool ${on ? "active" : ""}`} aria-pressed={on} title={kind === "terminal" ? "Terminal (Ctrl `)" : label}
                  onClick={() => dispatch(on ? { type: "tools", open: false } : { type: "openTool", tool: kind })}>
                  <Icon size={13} /> {label}
                </button>
              );
            })}
          </footer>
        </div>
      </div>
      {state.paletteOpen && <CommandPalette />}
      <Toasts />
      <ShortcutsSheet />
      <ApprovalPrompt />
      <UpdateNotice />
      <Setup />
    </>
    </AstryxLook>
  );
}
