// The UI's view models (#4). Records from the core are never typed here: they arrive as the
// generated bindings in src/bindings/ (ts-rs, from the Rust structs) and are turned into these
// shapes by typed converters in backend.ts (toAgent, toPolicy, …), so a change on the Rust side
// fails the TypeScript build at that converter instead of drifting. The same shapes carry the
// sample data the browser preview runs on. Some names match a binding (Task, Policy, …) but not
// its shape; import the binding under another name (`Task as TaskRecord`) where both are needed.


export type ThemeId = "black" | "white" | "blossom" | "custom";

export type ViewId =
  | "chat"
  | "overview"
  | "inbox"
  | "analytics"
  | "agents"
  | "prompts"
  | "memory"
  | "tracker"
  | "git"
  | "sandboxes"
  | "secrets"
  | "connections"
  | "budget"
  | "registry"
  | "integrations"
  | "policies"
  | "settings";

export interface Namespace {
  id: string;
  name: string;
  color: string;
  description: string;
}

export type AgentStatus = "running" | "idle" | "stopped" | "error" | "starting" | "paused" | "restarting" | "failed";

export interface Agent {
  id: string;
  ns: string;
  name: string;
  role: string;
  model: string;
  status: AgentStatus;
  sandboxId: string | null;
  skills: string[];
  mcps: string[];
  secrets: string[];
  // Shown only when the user explicitly asks to see code.
  config: string;
  /** From the core: why it is in its status ("crashed (exit 137)"). */
  statusReason?: string;
  runtime?: string;
  /** The namespace's master agent: the one Chat talks to, which manages the others. */
  master?: boolean;
  command?: string;
  restart?: string;
  maxRestarts?: number;
  maxTurns?: number;
  /** Reasoning effort (desktop app): low to max, or empty for the model's default. */
  effort?: string;
  /** A linked GitHub repository, "owner/name" (#100), the account used for it, and the agent's branch. */
  repo?: string | null;
  repoAccount?: string | null;
  branch?: string | null;
}

export type SandboxStatus = "running" | "paused" | "stopped";

export interface Sandbox {
  id: string;
  ns: string;
  name: string;
  runtime: string; // provider kind: "docker", "podman", "microsandbox", …
  image: string;
  status: SandboxStatus;
  cpu: number; // cores
  memMb: number;
  network: "isolated" | "namespace" | "internet";
  createdAt: string;
}

export interface Secret {
  id: string;
  ns: string;
  key: string;
  value: string;
  scope: "namespace" | "agent" | "gateway" | "on-request";
  updatedAt: string;
}

export type ConnectionKind = "direct" | "tunnel" | "relay";

export interface Connection {
  id: string;
  ns: string;
  from: string; // agent id
  to: string; // agent id
  kind: ConnectionKind;
  protocol: "a2a" | "mcp" | "http" | "grpc";
  status: "up" | "down" | "unknown";
  latencyMs: number;
  /** Why it is down. */
  reason?: string;
  twoWay?: boolean;
  remote?: string; // set when `to` is an address outside this machine
}

export interface UsageDay {
  date: string;
  byAgent: Record<string, number>; // USD
}

export interface Budget {
  ns: string;
  monthlyLimit: number;
  alertAt: number; // 0..1
}

export interface Skill {
  id: string;
  name: string;
  version: string;
  description: string;
  source: string;
  enabled: boolean;
  /** Set for skills added from GitHub: the repository page. */
  url?: string;
}

export interface McpServer {
  id: string;
  name: string;
  transport: "stdio" | "http" | "sse";
  endpoint: string;
  tools: number;
  health: "healthy" | "degraded" | "offline";
  enabled: boolean;
}

export type BudgetPeriod = "daily" | "monthly" | "per-run";
export type BudgetAction = "pause" | "alert" | "downgrade";

// Extra caps on top of the namespace's monthly limit.
export interface BudgetRule {
  id: string;
  ns: string;
  target: "namespace" | string; // "namespace" or an agent id
  period: BudgetPeriod;
  limit: number; // USD
  action: BudgetAction;
}

export type IntegrationKind =
  | "jira"
  | "github-issues"
  | "gitlab-issues"
  | "servicenow"
  | "zendesk"
  | "asana"
  | "obsidian"
  | "notion"
  | "logseq"
  | "github"
  | "slack"
  | "linear"
  | "gdrive"
  | "confluence"
  | "mcp"
  | "rest"
  | "folder";

export interface Integration {
  id: string;
  ns: string;
  kind: IntegrationKind;
  name: string;
  target: string; // vault path, workspace URL, endpoint…
  access: "read" | "read-write";
  brain: boolean; // agents may use it as long-term memory
  secretId: string | null;
  agents: string[];
  status: "connected" | "syncing" | "error";
  ticketing?: TicketSync; // set for ticketing tools
  lastSync: string;
}

export type PolicyCategory = "filesystem" | "network" | "git" | "secrets" | "spend" | "comms" | "deploy" | "custom";
export type Enforcement = "block" | "approve" | "warn";

export interface Policy {
  id: string;
  ns: string | "*"; // "*" = every namespace
  name: string;
  rule: string; // plain-language "never…" statement shown to the user and the agent
  category: PolicyCategory;
  enforcement: Enforcement;
  appliesTo: "all" | string[];
  enabled: boolean;
  spec: string; // machine-checkable form, hidden unless code is requested
}

export interface PolicyEvent {
  id: string;
  ns: string;
  policyId: string;
  agentId: string;
  outcome: "blocked" | "approved" | "denied" | "warned";
  detail: string;
  at: string; // HH:MM today
}

// Appearance is per user. "custom" builds every surface from bg + text.
export interface Appearance {
  theme: ThemeId;
  bg: string; // used when theme === "custom"
  text: string; // used when theme === "custom"
  accent: string;
  font: string; // a key of FONTS, or "system:<family>" for any installed font
  size: "compact" | "default" | "large";
}

/** "local": the desktop app without an account (accounts arrive with #37). */
export type AuthProvider = "google" | "github" | "gitlab" | "email" | "local";

export interface Session {
  name: string;
  email: string;
  provider: AuthProvider;
  linked: AuthProvider[];
  since: string;
}

export type TaskStatus = "queued" | "running" | "review" | "done" | "failed";

export interface Task {
  id: string;
  ns: string;
  title: string;
  /** The brief the agent works from: what done looks like, links, constraints. */
  description?: string;
  agentId: string;
  status: TaskStatus;
  priority: "low" | "normal" | "high";
  progress: number; // 0..1, meaningful while running
  startedAt: string; // HH:MM or "" when queued
  minutes: number;
  cost: number;
  pr: string | null;
  ticket?: TicketRef;
  /** Desktop app: why it is where it is (the agent's closing line, an error, a reviewer's notes). */
  note?: string;
  /** Desktop app: what the agent said when it finished. */
  result?: string;
  /** Desktop app: changes asked for in the last review, sent with the next attempt. */
  reviewNote?: string;
  attempts?: number;
  /** A command run in the agent's sandbox when it says it's done; the task is done only when it exits 0. */
  verify?: string;
  /** Attempts before it stays failed. */
  maxAttempts?: number;
}

export interface Repo {
  id: string;
  ns: string;
  name: string; // owner/name
  host: "github" | "gitlab";
  defaultBranch: string;
}

export interface Commit {
  sha: string;
  repoId: string;
  message: string;
  author: string; // agent id or human handle
  isAgent: boolean;
  branch: string;
  additions: number;
  deletions: number;
  day: number; // days ago, 0 = today
  at: string; // HH:MM
  diff: string;
}

export interface PullRequest {
  id: string;
  repoId: string;
  number: number;
  title: string;
  author: string;
  isAgent: boolean;
  ci: "passing" | "failing" | "pending" | "none";
  review: "approved" | "changes" | "waiting";
  updated: string;
}

// Tools layer (terminal, browser, phone). Each tab is a binary tree of panes;
// each split divides its area between two children at `ratio` (0..1, share of the first child).
export type ToolKind = "terminal" | "browser" | "phone";
export type PaneNode =
  | { kind: "pane"; id: string; tool?: ToolKind; sandboxId: string | null } // no tool = terminal (older saved layouts)
  | { kind: "split"; id: string; dir: "row" | "column"; ratio: number; a: PaneNode; b: PaneNode };
export interface ToolTab {
  id: string;
  layout: PaneNode;
}

// Ticketing integrations: which tickets come into the Tracker, and whether
// status changes flow back to the ticketing tool.
export interface TicketSync {
  project: string; // Jira project key, Linear team, repo, queue…
  label: string; // only tickets with this label; empty = all assigned to agents
  twoWay: boolean;
}

export interface TicketRef {
  integrationId: string;
  key: string; // ENG-142, #311, INC0012345
  url: string;
}

export interface Ticket {
  integrationId: string;
  key: string;
  title: string;
  description?: string;
  status: string;
  priority: "low" | "normal" | "high";
  url: string;
}
