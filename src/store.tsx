import { isLive } from "./backend";
import { DEFAULT_PREFS, sanitizePrefs, type Prefs } from "./prefs";
import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useReducer, type ReactNode } from "react";
import * as mock from "./mock";
import type { Activity } from "./mock";
import type {
  Agent,
  AgentStatus,
  Appearance,
  AuthProvider,
  Commit,
  Budget,
  BudgetRule,
  Connection,
  Integration,
  McpServer,
  Namespace,
  PaneNode,
  ToolKind,
  ToolTab,
  Policy,
  PolicyEvent,
  PullRequest,
  Repo,
  Sandbox,
  SandboxStatus,
  Secret,
  Session,
  Skill,
  Task,
  TaskStatus,
  Ticket,
  ThemeId,
  UsageDay,
  ViewId,
} from "./types";

// Prototype store. In the real app every mutating action becomes a Tauri
// `invoke()` against the Rust core and the reducer only applies the result.

export interface Toast {
  id: string;
  text: string;
  tone: "ok" | "warn" | "err" | "info";
}

export interface State {
  session: Session | null;
  appearance: Appearance;
  view: ViewId;
  ns: string;
  showCode: boolean;
  ambient: boolean;
  prefs: Prefs;
  paletteOpen: boolean;
  sidebarOpen: boolean;
  // Set by a quick action: the next view opens with its create form showing.
  compose: boolean;
  // Set by a link from another page: the next view opens this record (an agent's id).
  focus: string | null;
  toasts: Toast[];
  namespaces: Namespace[];
  /** Namespaces whose data has arrived from the core this session (so pages can tell loading from empty). */
  synced: string[];
  agents: Agent[];
  sandboxes: Sandbox[];
  secrets: Secret[];
  connections: Connection[];
  budgets: Budget[];
  budgetRules: BudgetRule[];
  usage: UsageDay[];
  skills: Skill[];
  mcps: McpServer[];
  integrations: Integration[];
  policies: Policy[];
  policyEvents: PolicyEvent[];
  activity: Activity[];
  tasks: Task[];
  repos: Repo[];
  commits: Commit[];
  pullRequests: PullRequest[];
  tickets: Ticket[];
  toolTabs: Record<string, ToolTab[]>; // tools layer tabs per namespace
  toolsOpen: boolean; // transient: the tools layer covers the main panel
  toolsTab: string | null; // transient: tab shown in the tools layer
}

export type Action =
  | { type: "login"; session: Session }
  | { type: "logout" }
  | { type: "linkProvider"; provider: AuthProvider }
  | { type: "theme"; theme: ThemeId }
  | { type: "appearance"; patch: Partial<Appearance> }
  | { type: "addTask"; task: Task }
  | { type: "moveTask"; id: string; status: TaskStatus }
  | { type: "removeTask"; id: string }
  | { type: "updateTask"; id: string; patch: Partial<Pick<Task, "title" | "description" | "agentId" | "priority">> }
  | { type: "toolTabs"; ns: string; tabs: ToolTab[] }
  | { type: "openTool"; tool: ToolKind; fresh?: boolean } // fresh: always open a new tab
  | { type: "tools"; open: boolean; tab?: string }
  | { type: "hydrateNamespaces"; namespaces: Namespace[] }
  | { type: "hydrateNs"; ns: string; secrets: Secret[]; sandboxes: Sandbox[] }
  | { type: "hydratePolicies"; ns: string; policies: Policy[] }
  | { type: "hydrateAgents"; ns: string; agents: Agent[] }
  | { type: "agentLive"; id: string; status: Agent["status"]; reason: string }
  | { type: "view"; view: ViewId; compose?: boolean; focus?: string }
  | { type: "composed" }
  | { type: "focused" }
  | { type: "ns"; ns: string }
  | { type: "showCode"; value: boolean }
  | { type: "prefs"; patch: Partial<Prefs> }
  | { type: "updateProfile"; patch: Partial<Pick<Session, "name" | "email">> }
  | { type: "unlinkProvider"; provider: AuthProvider }
  | { type: "ambient"; value: boolean }
  | { type: "palette"; open: boolean }
  | { type: "sidebar"; open: boolean }
  | { type: "toast"; toast: Toast }
  | { type: "dismissToast"; id: string }
  | { type: "addNamespace"; ns: Namespace }
  | { type: "agentStatus"; id: string; status: AgentStatus }
  | { type: "addAgent"; agent: Agent }
  | { type: "updateAgent"; id: string; patch: Partial<Agent> }
  | { type: "sandboxStatus"; id: string; status: SandboxStatus }
  | { type: "addSandbox"; sandbox: Sandbox }
  | { type: "removeSandbox"; id: string }
  | { type: "addSecret"; secret: Secret }
  | { type: "removeSecret"; id: string }
  | { type: "addConnection"; connection: Connection }
  | { type: "removeConnection"; id: string }
  | { type: "setBudget"; ns: string; monthlyLimit: number; alertAt?: number }
  | { type: "addBudgetRule"; rule: BudgetRule }
  | { type: "removeBudgetRule"; id: string }
  | { type: "toggleSkill"; id: string }
  | { type: "addSkill"; skill: Skill }
  | { type: "removeSkill"; id: string }
  | { type: "toggleMcp"; id: string }
  | { type: "addIntegration"; integration: Integration }
  | { type: "removeIntegration"; id: string }
  | { type: "toggleIntegrationAgent"; id: string; agentId: string }
  | { type: "toggleBrain"; id: string }
  | { type: "addPolicy"; policy: Policy }
  | { type: "updatePolicy"; id: string; patch: Partial<Policy> }
  | { type: "removePolicy"; id: string }
  | { type: "reset" };

const STORAGE_KEY = "kalypso.proto.v2";

export const DEFAULT_APPEARANCE: Appearance = {
  theme: "black",
  bg: "#0b0b0f",
  text: "#f2f2f5",
  accent: "#dddedf",
  font: "geist",
  size: "default",
};

/** With a core (the desktop app or kalypso-server), data comes from it; the sample data is only for the browser preview. */
const isLiveStore = isLive;
const live = isLive;

/** The desktop app has no accounts yet (#37): you are signed in as yourself, on this machine. */
const localSession = (name = "You", email = ""): Session => ({ name, email, provider: "local", linked: [], since: "" });

/** Collections the sample data fills. Namespaces are left to the core, which replaces them on start. */
const SEEDED = [
  "agents", "sandboxes", "secrets", "connections", "budgets", "budgetRules", "usage", "skills", "mcps", "integrations",
  "policies", "policyEvents", "activity", "tasks", "repos", "commits", "pullRequests", "tickets",
] as const;

/**
 * Drop every sample record, keeping what you made yourself. Records are matched by the
 * sample's ids, so state saved by an earlier version is cleaned too. Collections whose
 * samples have no id (usage, budgets, activity) only ever come from the core.
 */
function withoutSamples(s: State): State {
  const out = { ...s } as Record<string, unknown>;
  for (const key of SEEDED) {
    const seed = mock[key] as unknown as { id?: string }[];
    const ids = new Set(seed.map((x) => x.id).filter((id): id is string => !!id));
    const list = (s[key] ?? []) as unknown as { id?: string }[];
    out[key] = ids.size ? list.filter((x) => !x.id || !ids.has(x.id)) : [];
  }
  return out as unknown as State;
}

function initial(): State {
  return live() ? withoutSamples({ ...sample(), session: localSession() }) : sample();
}

function sample(): State {
  return {
    session: null,
    appearance: DEFAULT_APPEARANCE,
    view: "overview",
    ns: "work",
    showCode: false,
    ambient: false,
    prefs: DEFAULT_PREFS,
    paletteOpen: false,
    sidebarOpen: true,
    compose: false,
    focus: null,
    toasts: [],
    namespaces: mock.namespaces,
    synced: [],
    agents: mock.agents,
    sandboxes: mock.sandboxes,
    secrets: mock.secrets,
    connections: mock.connections,
    budgets: mock.budgets,
    budgetRules: mock.budgetRules,
    usage: mock.usage,
    skills: mock.skills,
    mcps: mock.mcps,
    integrations: mock.integrations,
    policies: mock.policies,
    policyEvents: mock.policyEvents,
    activity: mock.activity,
    tasks: mock.tasks,
    repos: mock.repos,
    commits: mock.commits,
    pullRequests: mock.pullRequests,
    tickets: mock.tickets,
    toolTabs: {},
    toolsOpen: false,
    toolsTab: null,
  };
}

function load(): State {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    // Transient UI state never comes back from storage.
    if (raw) {
      const saved = { ...initial(), ...JSON.parse(raw), paletteOpen: false, compose: false, focus: null, toolsOpen: false, toolsTab: null, toasts: [] } as State;
      // Preferences added after this was saved get their defaults; bad stored values are dropped.
      saved.prefs = { ...DEFAULT_PREFS, ...sanitizePrefs(saved.prefs) };
      // Terminal, Browser and Phone used to be pages; they now live in the tools layer.
      if (["terminal", "browser", "phone"].includes(saved.view)) saved.view = "overview";
      delete (saved as Partial<State> & { terminals?: unknown }).terminals;
      // The default accent follows the logo (now black, white and grey); only migrate people who never changed it.
      if (["#8b5cf6", "#5b2aaa"].includes(saved.appearance.accent))
        saved.appearance = { ...saved.appearance, accent: saved.appearance.theme === "white" ? "#1a1a1a" : DEFAULT_APPEARANCE.accent };
      if (live()) {
        // Keep the name someone gave themselves; drop the mock sign-in and every sample record.
        const mine = saved.session?.provider === "local" ? saved.session : null;
        saved.session = localSession(mine?.name, mine?.email);
        return withoutSamples(saved);
      }
      return saved;
    }
  } catch {
    // Corrupt or unavailable storage: fall back to seed data.
  }
  return initial();
}

const mapIf = <T extends { id: string }>(list: T[], id: string, fn: (x: T) => T) => list.map((x) => (x.id === id ? fn(x) : x));

function reducer(s: State, a: Action): State {
  switch (a.type) {
    case "login":
      return { ...s, session: a.session, view: "overview" };
    case "logout":
      // Nothing to sign out of in the desktop app until accounts exist.
      return live() ? s : { ...s, session: null, paletteOpen: false };
    case "linkProvider":
      return s.session && !s.session.linked.includes(a.provider)
        ? { ...s, session: { ...s.session, linked: [...s.session.linked, a.provider] } }
        : s;
    case "theme":
      return { ...s, appearance: { ...s.appearance, theme: a.theme } };
    case "appearance":
      return { ...s, appearance: { ...s.appearance, ...a.patch } };
    case "addTask":
      return { ...s, tasks: [...s.tasks, a.task] };
    case "updateTask":
      return { ...s, tasks: s.tasks.map((t) => (t.id === a.id ? { ...t, ...a.patch } : t)) };
    case "moveTask":
      return {
        ...s,
        tasks: mapIf(s.tasks, a.id, (t) => ({
          ...t,
          status: a.status,
          progress: a.status === "done" || a.status === "review" ? 1 : a.status === "queued" ? 0 : t.progress,
          startedAt: t.startedAt || (a.status === "running" ? new Date().toTimeString().slice(0, 5) : ""),
        })),
      };
    // Data from the Rust core replaces the mock records it covers.
    case "hydrateNamespaces": {
      const ids = new Set(a.namespaces.map((n) => n.id));
      const missing = a.namespaces.filter((n) => !s.budgets.some((b) => b.ns === n.id)).map((n) => ({ ns: n.id, monthlyLimit: 25, alertAt: 0.8 }));
      return { ...s, namespaces: a.namespaces, budgets: [...s.budgets, ...missing], ns: ids.has(s.ns) ? s.ns : a.namespaces[0]?.id ?? s.ns };
    }
    case "hydrateAgents":
      // Agents arrive last in a namespace sync, so the namespace counts as loaded now.
      return { ...s, agents: [...s.agents.filter((x) => x.ns !== a.ns), ...a.agents], synced: s.synced.includes(a.ns) ? s.synced : [...s.synced, a.ns] };
    case "agentLive":
      return { ...s, agents: s.agents.map((x) => (x.id === a.id ? { ...x, status: a.status, statusReason: a.reason } : x)) };
    case "hydratePolicies":
      // Replace what applies in this namespace: its own policies and the shared ones.
      return { ...s, policies: [...s.policies.filter((p) => p.ns !== a.ns && p.ns !== "*"), ...a.policies] };
    case "hydrateNs":
      return {
        ...s,
        secrets: [...s.secrets.filter((x) => x.ns !== a.ns), ...a.secrets],
        sandboxes: [...s.sandboxes.filter((x) => x.ns !== a.ns), ...a.sandboxes],
      };
    case "toolTabs":
      return { ...s, toolTabs: { ...s.toolTabs, [a.ns]: a.tabs } };
    case "openTool": {
      const tabs = s.toolTabs[s.ns] ?? [];
      const existing = !a.fresh && tabs.find((t) => panesOf(t.layout).some((p) => (p.tool ?? "terminal") === a.tool));
      if (existing) return { ...s, toolsOpen: true, toolsTab: existing.id };
      const sandboxId = s.sandboxes.find((x) => x.ns === s.ns)?.id ?? null;
      const tab: ToolTab = { id: uid("tab"), layout: { kind: "pane", id: uid("p"), tool: a.tool, sandboxId } };
      return { ...s, toolsOpen: true, toolsTab: tab.id, toolTabs: { ...s.toolTabs, [s.ns]: [...tabs, tab] } };
    }
    case "tools":
      return { ...s, toolsOpen: a.open, toolsTab: a.tab ?? s.toolsTab };
    case "removeTask":
      return { ...s, tasks: s.tasks.filter((t) => t.id !== a.id) };
    case "view":
      return { ...s, view: a.view, paletteOpen: false, compose: a.compose ?? false, focus: a.focus ?? null };
    case "composed":
      return s.compose ? { ...s, compose: false } : s;
    case "focused":
      return s.focus ? { ...s, focus: null } : s;
    case "ns":
      return { ...s, ns: a.ns, compose: false, toolsOpen: s.toolsOpen && (s.toolTabs[a.ns]?.length ?? 0) > 0 };
    case "showCode":
      return { ...s, showCode: a.value };
    case "prefs":
      return { ...s, prefs: { ...s.prefs, ...a.patch } };
    case "updateProfile":
      return s.session ? { ...s, session: { ...s.session, ...a.patch } } : s;
    case "unlinkProvider":
      // The account you signed in with stays linked.
      return s.session && s.session.provider !== a.provider
        ? { ...s, session: { ...s.session, linked: s.session.linked.filter((p) => p !== a.provider) } }
        : s;
    case "ambient":
      return { ...s, ambient: a.value };
    case "palette":
      return { ...s, paletteOpen: a.open };
    case "sidebar":
      return { ...s, sidebarOpen: a.open };
    case "toast":
      return { ...s, toasts: [...s.toasts.slice(-3), a.toast] };
    case "dismissToast":
      return { ...s, toasts: s.toasts.filter((t) => t.id !== a.id) };
    case "addNamespace":
      return { ...s, namespaces: [...s.namespaces, a.ns], budgets: [...s.budgets, { ns: a.ns.id, monthlyLimit: 25, alertAt: 0.8 }], ns: a.ns.id };
    case "updateAgent":
      return { ...s, agents: s.agents.map((x) => (x.id === a.id ? { ...x, ...a.patch } : x)) };
    case "agentStatus":
      return { ...s, agents: mapIf(s.agents, a.id, (x) => ({ ...x, status: a.status })) };
    case "addAgent":
      return { ...s, agents: [...s.agents, a.agent] };
    case "sandboxStatus":
      return { ...s, sandboxes: mapIf(s.sandboxes, a.id, (x) => ({ ...x, status: a.status })) };
    case "addSandbox":
      return { ...s, sandboxes: [...s.sandboxes, a.sandbox] };
    case "removeSandbox":
      return {
        ...s,
        sandboxes: s.sandboxes.filter((x) => x.id !== a.id),
        agents: s.agents.map((x) => (x.sandboxId === a.id ? { ...x, sandboxId: null, status: "stopped" } : x)),
      };
    case "addSecret":
      return { ...s, secrets: [...s.secrets, a.secret] };
    case "removeSecret":
      return {
        ...s,
        secrets: s.secrets.filter((x) => x.id !== a.id),
        agents: s.agents.map((x) => ({ ...x, secrets: x.secrets.filter((id) => id !== a.id) })),
        integrations: s.integrations.map((x) => (x.secretId === a.id ? { ...x, secretId: null } : x)),
      };
    case "addConnection":
      return { ...s, connections: [...s.connections, a.connection] };
    case "removeConnection":
      return { ...s, connections: s.connections.filter((x) => x.id !== a.id) };
    case "setBudget":
      return {
        ...s,
        budgets: s.budgets.map((b) => (b.ns === a.ns ? { ...b, monthlyLimit: a.monthlyLimit, alertAt: a.alertAt ?? b.alertAt } : b)),
      };
    case "addBudgetRule":
      return { ...s, budgetRules: [...s.budgetRules, a.rule] };
    case "removeBudgetRule":
      return { ...s, budgetRules: s.budgetRules.filter((r) => r.id !== a.id) };
    case "addSkill":
      return { ...s, skills: [...s.skills, a.skill] };
    case "removeSkill":
      return { ...s, skills: s.skills.filter((x) => x.id !== a.id), agents: s.agents.map((ag) => ({ ...ag, skills: ag.skills.filter((id) => id !== a.id) })) };
    case "toggleSkill":
      return { ...s, skills: mapIf(s.skills, a.id, (x) => ({ ...x, enabled: !x.enabled })) };
    case "toggleMcp":
      return { ...s, mcps: mapIf(s.mcps, a.id, (x) => ({ ...x, enabled: !x.enabled })) };
    case "addIntegration":
      return { ...s, integrations: [...s.integrations, a.integration] };
    case "removeIntegration":
      return { ...s, integrations: s.integrations.filter((x) => x.id !== a.id) };
    case "toggleIntegrationAgent":
      return {
        ...s,
        integrations: mapIf(s.integrations, a.id, (x) => ({
          ...x,
          agents: x.agents.includes(a.agentId) ? x.agents.filter((id) => id !== a.agentId) : [...x.agents, a.agentId],
        })),
      };
    case "toggleBrain":
      return { ...s, integrations: mapIf(s.integrations, a.id, (x) => ({ ...x, brain: !x.brain })) };
    case "addPolicy":
      return { ...s, policies: [...s.policies, a.policy] };
    case "updatePolicy":
      return { ...s, policies: mapIf(s.policies, a.id, (x) => ({ ...x, ...a.patch })) };
    case "removePolicy":
      return { ...s, policies: s.policies.filter((x) => x.id !== a.id) };
    case "reset":
      return { ...initial(), session: s.session, appearance: s.appearance };
  }
}

const Ctx = createContext<{ state: State; dispatch: (a: Action) => void } | null>(null);

export function StoreProvider({ children }: { children: ReactNode }) {
  const [state, dispatch] = useReducer(reducer, undefined, load);

  useEffect(() => {
    try {
      const { paletteOpen: _p, toasts: _t, compose: _c, focus: _f, toolsOpen: _o, toolsTab: _tt, ...persisted } = state;
      localStorage.setItem(STORAGE_KEY, JSON.stringify(persisted));
    } catch {
      // Persistence is a convenience in the prototype; ignore failures.
    }
  }, [state]);

  const value = useMemo(() => ({ state, dispatch }), [state]);
  return <Ctx.Provider value={value}>{children}</Ctx.Provider>;
}

export function useStore() {
  const ctx = useContext(Ctx);
  if (!ctx) throw new Error("useStore must be used inside StoreProvider");
  return ctx;
}

/**
 * Open a page's create form when a quick action asks for it ("New agent" on Overview, in the
 * palette, or in an empty state). Also works when that page is already open: then nothing
 * remounts, so reading `state.compose` once on mount would miss the request.
 */
export function useCompose(open: () => void) {
  const { state, dispatch } = useStore();
  useLayoutEffect(() => {
    if (!state.compose) return;
    open();
    dispatch({ type: "composed" });
  }, [state.compose]);
}

/** Open one record when a link from another page asks for it ("Details" in Chat opens that agent). */
export function useFocus(open: (id: string) => void) {
  const { state, dispatch } = useStore();
  useLayoutEffect(() => {
    if (!state.focus) return;
    open(state.focus);
    dispatch({ type: "focused" });
  }, [state.focus]);
}

export function useToast() {
  const { dispatch } = useStore();
  return useCallback(
    (text: string, tone: Toast["tone"] = "ok") => {
      const id = uid("toast");
      dispatch({ type: "toast", toast: { id, text, tone } });
      // Errors stay long enough to read (and copy); the Toasts view keeps them while hovered.
      const ms = tone === "err" ? 10_000 : tone === "warn" ? 6_000 : 3_200;
      setTimeout(() => dispatch({ type: "dismissToast", id }), ms);
    },
    [dispatch],
  );
}

// Everything a view renders is scoped to the active namespace.
export function useNamespaced() {
  const { state } = useStore();
  const ns = state.ns;
  return {
    /** In the desktop app, until the namespace's data has arrived from the core. */
    loading: isLiveStore() && !(state.synced ?? []).includes(ns),
    agents: state.agents.filter((x) => x.ns === ns),
    sandboxes: state.sandboxes.filter((x) => x.ns === ns),
    secrets: state.secrets.filter((x) => x.ns === ns),
    connections: state.connections.filter((x) => x.ns === ns),
    integrations: state.integrations.filter((x) => x.ns === ns),
    policies: state.policies.filter((x) => x.ns === ns || x.ns === "*"),
    policyEvents: state.policyEvents.filter((x) => x.ns === ns),
    budgetRules: state.budgetRules.filter((x) => x.ns === ns),
    activity: state.activity.filter((x) => x.ns === ns),
    tasks: state.tasks.filter((x) => x.ns === ns),
    repos: state.repos.filter((x) => x.ns === ns),
    budget: state.budgets.find((b) => b.ns === ns),
    namespace: state.namespaces.find((n) => n.id === ns),
  };
}

export function monthSpend(usage: UsageDay[], agentIds: string[]) {
  const ids = new Set(agentIds);
  return usage.reduce((sum, d) => sum + Object.entries(d.byAgent).reduce((s, [id, v]) => (ids.has(id) ? s + v : s), 0), 0);
}

export function dailySeries(usage: UsageDay[], agentIds: string[]) {
  return usage.map((d) => agentIds.reduce((s, id) => s + (d.byAgent[id] ?? 0), 0));
}

export const panesOf = (n: PaneNode): Extract<PaneNode, { kind: "pane" }>[] => (n.kind === "pane" ? [n] : [...panesOf(n.a), ...panesOf(n.b)]);

export const uid = (prefix: string) => `${prefix}-${Math.random().toString(36).slice(2, 8)}`;
