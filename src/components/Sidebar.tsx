import { useLayoutEffect, useRef, useState } from "react";
import { openSettings } from "../views/Settings";
import { Logo } from "./Logo";
import {
  BarChart3,
  Bell,
  Bot,
  Boxes,
  Brain,
  BrainCircuit,
  Cable,
  Check,
  ChevronDown,
  ChevronsUpDown,
  GitCommitHorizontal,
  KanbanSquare,
  KeyRound,
  LogOut,
  LayoutDashboard,
  MessageSquare,
  Plus,
  Puzzle,
  ScrollText,
  Settings,
  ShieldCheck,
  Wallet,
  type LucideIcon,
} from "lucide-react";
import { useNamespaced, useStore, useToast } from "../store";
import { api, errorMessage, isLive, toNamespace } from "../backend";
import { Field, Modal, ModalActions, useErrors, usePopover } from "./ui";
import type { ViewId } from "../types";
import { useUnread } from "../views/Inbox";
import { SideNav, SideNavItem, SideNavSection } from "@astryxdesign/core/SideNav";
import { Badge } from "@astryxdesign/core/Badge";

export interface NavDef {
  id: ViewId;
  label: string;
  icon: LucideIcon;
}

export const NAV: { title: string; items: NavDef[] }[] = [
  {
    title: "Workspace",
    items: [
      { id: "chat", label: "Ask", icon: MessageSquare },
      { id: "overview", label: "Today", icon: LayoutDashboard },
      { id: "inbox", label: "Inbox", icon: Bell },
      { id: "analytics", label: "Pulse", icon: BarChart3 },
      { id: "agents", label: "Crew", icon: Bot },
      { id: "tracker", label: "Board", icon: KanbanSquare },
      { id: "git", label: "Changes", icon: GitCommitHorizontal },
      { id: "sandboxes", label: "Sandboxes", icon: Boxes },
      { id: "connections", label: "Links", icon: Cable },
    ],
  },

  {
    title: "Control",
    items: [
      { id: "policies", label: "Rules", icon: ShieldCheck },
      { id: "prompts", label: "Playbook", icon: ScrollText },
      { id: "memory", label: "Memory", icon: Brain },
      { id: "budget", label: "Spend", icon: Wallet },
      { id: "secrets", label: "Vault", icon: KeyRound },
    ],
  },
  {
    title: "Extend",
    items: [
      { id: "integrations", label: "Plug-ins", icon: BrainCircuit },
      { id: "registry", label: "Toolkit", icon: Puzzle },
    ],
  },
];
// Settings sits next to your account at the foot of the sidebar; terminal, browser and phone
// live in the tools layer, opened from the status bar.

export const viewLabel = (id: ViewId) => (id === "settings" ? "Settings" : NAV.flatMap((g) => g.items).find((i) => i.id === id)?.label ?? id);

/** Badge counts per page, from the current namespace. */
function useCounts(): Partial<Record<ViewId, number>> {
  const scoped = useNamespaced();
  const inbox = useUnread();
  return {
    inbox,
    agents: scoped.agents.length,
    tracker: scoped.tasks.filter((t) => t.status === "running").length,
    sandboxes: scoped.sandboxes.length,
    connections: scoped.connections.length,
    secrets: scoped.secrets.length,
    integrations: scoped.integrations.length,
    policies: scoped.policies.filter((p) => p.enabled).length,
  };
}

/** The vertical navigation, left or right. `rail` shows icons only; `hidden` takes it out of the way. */
export function Sidebar({ rail = false, hidden = false }: { rail?: boolean; hidden?: boolean }) {
  const { state, dispatch } = useStore();
  const counts = useCounts();

  // Folded sections, remembered per machine. The page you are on stays visible.
  const [folded, setFolded] = useState<string[]>(() => {
    try {
      const v = JSON.parse(localStorage.getItem(FOLDED_KEY) ?? "[]");
      return Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];
    } catch {
      return [];
    }
  });
  const toggle = (title: string) => {
    const next = folded.includes(title) ? folded.filter((t) => t !== title) : [...folded, title];
    setFolded(next);
    try { localStorage.setItem(FOLDED_KEY, JSON.stringify(next)); } catch { /* convenience only */ }
  };

  // One highlight that glides to the active item instead of each item snapping on.
  const navRef = useRef<HTMLElement>(null);
  const [mark, setMark] = useState<{ top: number; height: number } | null>(null);
  useLayoutEffect(() => {
    const el = navRef.current?.querySelector<HTMLElement>(".nav-item.active");
    setMark(el ? { top: el.offsetTop, height: el.offsetHeight } : null);
  }, [state.view, folded, rail]);

  // The labelled sidebar is Astryx's SideNav (#106); the icon rail stays as it was.
  if (!rail && !hidden) {
    return (
      <aside className="sidebar astryx" aria-label="Navigation" data-tauri-drag-region>
          <SideNav
            header={<div className="astryx-ns"><NamespaceSwitcher /></div>}
            footer={
              <div className="sidebar-me">
                <UserMenu />
                <SettingsButton />
              </div>
            }
          >
            {NAV.map((g) => (
              <SideNavSection key={g.title} title={g.title}>
                {g.items.map(({ id, label, icon: Icon }) => (
                  <SideNavItem
                    key={id}
                    label={label}
                    // data-nav: the voice tour lights the item up (VoiceWelcome).
                    icon={<span className="nav-ico" data-nav={id}><Icon size={16} /></span>}
                    isSelected={state.view === id}
                    endContent={counts[id] ? <Badge label={String(counts[id])} /> : undefined}
                    onClick={() => dispatch({ type: "view", view: id })}
                  />
                ))}
              </SideNavSection>
            ))}
          </SideNav>
      </aside>
    );
  }

  return (
    <aside className={`sidebar ${rail ? "rail" : ""}`} aria-hidden={hidden || undefined} aria-label="Navigation" data-tauri-drag-region>
      <NamespaceSwitcher compact={rail} />
      <nav className="nav" ref={navRef}>
        <span className="nav-mark" style={{ transform: `translateY(${mark?.top ?? 0}px)`, height: mark?.height ?? 0, opacity: mark ? 1 : 0 }} aria-hidden />
        {NAV.map((g) => {
          // The rail shows every page: folding is for the labelled list.
          const isFolded = !rail && folded.includes(g.title);
          const items = isFolded ? g.items.filter((i) => i.id === state.view) : g.items;
          return (
            <div key={g.title} className="nav-section">
              <button className="nav-group" onClick={() => !rail && toggle(g.title)} aria-expanded={!isFolded} tabIndex={rail ? -1 : undefined}>
                {g.title}
                <ChevronDown size={12} className="nav-chevron" style={{ transform: isFolded ? "rotate(-90deg)" : undefined }} />
              </button>
              {items.map(({ id, label, icon: Icon }) => (
                <button
                  key={id}
                  className={`nav-item ${state.view === id ? "active" : ""}`}
                  data-nav={id}
                  aria-current={state.view === id ? "page" : undefined}
                  aria-label={counts[id] ? `${label}, ${counts[id]}` : label}
                  title={rail ? (counts[id] ? `${label} (${counts[id]})` : label) : undefined}
                  onClick={() => dispatch({ type: "view", view: id })}
                >
                  <Icon size={15} />
                  <span className="clip">{label}</span>
                  {!!counts[id] && <span className="count">{counts[id]}</span>}
                </button>
              ))}
            </div>
          );
        })}
      </nav>
      <div className="sidebar-foot">
        <div className="sidebar-me">
          <UserMenu compact={rail} />
          {!rail && <SettingsButton />}
        </div>
        {rail && <SettingsButton />}
      </div>
    </aside>
  );
}

const FOLDED_KEY = "kalypso.nav.folded";

function SettingsButton() {
  const { state, dispatch } = useStore();
  return (
    <button
      className={`btn ghost icon sidebar-settings ${state.view === "settings" ? "on" : ""}`}
      title="Settings"
      aria-label="Settings"
      aria-current={state.view === "settings" ? "page" : undefined}
      onClick={() => dispatch({ type: "view", view: "settings" })}
    >
      <Settings size={16} />
    </button>
  );
}

function UserMenu({ compact = false, below = false }: { compact?: boolean; below?: boolean }) {
  const { state, dispatch } = useStore();
  const { open, setOpen, ref } = usePopover();
  const user = state.session;
  if (!user) return null;
  return (
    <div className="pop-wrap" ref={ref} style={{ marginTop: 4 }}>
      <button className="user-btn" onClick={() => setOpen(!open)} title={compact ? user.name : undefined} aria-label={compact ? `Account: ${user.name}` : undefined}>
        <span className="avatar user-avatar">
          {user.name.split(" ").map((p) => p[0]).join("").slice(0, 2).toUpperCase()}
          <i className="presence" aria-hidden />
        </span>
        <div className="clip user-line" style={{ minWidth: 0 }}>
          <span style={{ fontWeight: 500 }}>{user.name}</span>
          <span className="faint"> · {user.email || (user.provider === "local" ? "On this machine" : "")}</span>
        </div>
        <ChevronDown size={14} className="faint" style={{ marginLeft: "auto", flex: "none" }} />
      </button>
      {open && (
        <div className="popover" style={below ? { right: 0, left: "auto", minWidth: 220 } : { top: "auto", bottom: "calc(100% + 6px)", left: 0, right: "auto", width: compact ? 220 : "100%", minWidth: 0 }}>
          <button className="pop-item" onClick={() => { openSettings(dispatch, "account"); setOpen(false); }}><Settings size={14} /> Account and appearance</button>
          {user.provider !== "local" && <button className="pop-item" onClick={() => dispatch({ type: "logout" })}><LogOut size={14} /> Sign out</button>}
        </div>
      )}
    </div>
  );
}

function NamespaceSwitcher({ compact = false }: { compact?: boolean }) {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const { open, setOpen, ref } = usePopover();
  const [creating, setCreating] = useState(false);
  const [newNs, setNewNs] = useState("");
  const { errors, check, clear } = useErrors();
  const current = state.namespaces.find((n) => n.id === state.ns);
  const closeModal = () => { setCreating(false); setNewNs(""); check({}); };

  const createNs = () => {
    const id = newNs.trim();
    const valid = check({
      name: !id ? "Give the namespace a name."
        : !/^[a-z0-9][a-z0-9-]*$/.test(id) ? "Use lowercase letters, digits and dashes, starting with a letter or digit."
        : id.length > 40 ? "Keep it under 40 characters."
        : state.namespaces.some((n) => n.id === id) ? `A namespace called ${id} already exists.`
        : undefined,
    });
    if (!valid) return;
    const done = () => { toast(`Created namespace ${id}`); closeModal(); };
    if (isLive()) {
      api.nsCreate(id, "New isolated namespace")
        .then((n) => { dispatch({ type: "addNamespace", ns: toNamespace(n) }); done(); })
        .catch((e) => toast(errorMessage(e), "err"));
      return;
    }
    dispatch({ type: "addNamespace", ns: { id, name: id, color: "#dddedf", description: "New isolated namespace" } });
    done();
  };

  return (
    <div className="pop-wrap" ref={ref} style={{ marginBottom: 6 }}>
      <button className="user-btn ns-card" onClick={() => setOpen(!open)} title={compact ? `Namespace: ${current?.name}` : "Switch namespace"} aria-label={compact ? `Namespace: ${current?.name}` : undefined} aria-expanded={open}>
        <Logo size={26} />
        <div style={{ minWidth: 0 }}>
          <div className="clip" style={{ fontWeight: 500 }}>{current?.name}</div>
          <div className="faint small clip">{current?.description}</div>
        </div>
        <ChevronsUpDown size={14} className="faint" style={{ marginLeft: "auto", flex: "none" }} />
      </button>
      {open && (
        <div className="popover" style={{ left: 0, right: "auto", width: compact ? 260 : "100%", minWidth: 0, transformOrigin: "top left" }}>
          <div className="pop-label">Namespaces</div>
          {state.namespaces.map((n) => (
            <button
              key={n.id}
              className={`pop-item ${n.id === state.ns ? "active" : ""}`}
              onClick={() => { dispatch({ type: "ns", ns: n.id }); setOpen(false); }}
            >
              <div>
                <div>{n.name}</div>
                <div className="faint small">{n.description}</div>
              </div>
              {n.id === state.ns && <Check size={14} style={{ marginLeft: "auto", color: "var(--accent-hi)" }} />}
            </button>
          ))}
          <button className="pop-item" onClick={() => { setCreating(true); setOpen(false); }}>
            <Plus size={14} /> New namespace
          </button>
        </div>
      )}
      {creating && (
        <Modal title="New namespace" subtitle="Gets its own network, secrets, budget, policies and browser profile." onClose={closeModal}>
          <Field label="Name" error={errors.name} hint="Lowercase letters, digits and dashes.">
            <input className="input" autoFocus value={newNs} onChange={(e) => { setNewNs(e.target.value); clear("name"); }} onKeyDown={(e) => e.key === "Enter" && createNs()} placeholder="e.g. client-acme" aria-invalid={!!errors.name} />
          </Field>
          <ModalActions onCancel={closeModal} onConfirm={createNs} confirm="Create namespace" />
        </Modal>
      )}
    </div>
  );
}

/** The navigation as a bar across the top: each group is a compact menu. */
export function TopNav() {
  const { state, dispatch } = useStore();
  const counts = useCounts();
  return (
    <header className="topnav" data-tauri-drag-region>
      <div className="topnav-ns"><NamespaceSwitcher compact /></div>
      <nav className="topnav-groups" aria-label="Navigation">
        {NAV.filter((g) => g.title !== "App").map((g) => (
          <GroupMenu key={g.title} title={g.title} items={g.items} counts={counts} />
        ))}
      </nav>
      <span className="spacer" data-tauri-drag-region />
      <button
        className={`btn ghost icon ${state.view === "settings" ? "on" : ""}`}
        title="Settings"
        aria-label="Settings"
        aria-current={state.view === "settings" ? "page" : undefined}
        onClick={() => dispatch({ type: "view", view: "settings" })}
      >
        <Settings size={15} />
      </button>
      <UserMenu compact below />
    </header>
  );
}

function GroupMenu({ title, items, counts }: { title: string; items: NavDef[]; counts: Partial<Record<ViewId, number>> }) {
  const { state, dispatch } = useStore();
  const { open, setOpen, ref } = usePopover();
  const current = items.find((i) => i.id === state.view);
  const Icon = current?.icon;
  return (
    <div className="pop-wrap" ref={ref}>
      <button className={`topnav-group ${current ? "active" : ""}`} onClick={() => setOpen(!open)} aria-expanded={open} aria-haspopup="menu">
        {Icon && <Icon size={14} />}
        <span>{current ? current.label : title}</span>
        <ChevronDown size={12} className="faint" />
      </button>
      {open && (
        <div className="popover" role="menu" style={{ left: 0, right: "auto", minWidth: 220, transformOrigin: "top left" }}>
          <div className="pop-label">{title}</div>
          {items.map(({ id, label, icon: ItemIcon }) => (
            <button
              key={id}
              role="menuitem"
              className={`pop-item ${state.view === id ? "active" : ""}`}
              onClick={() => { dispatch({ type: "view", view: id }); setOpen(false); }}
            >
              <ItemIcon size={14} /> {label}
              {!!counts[id] && <span className="faint small" style={{ marginLeft: "auto" }}>{counts[id]}</span>}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
