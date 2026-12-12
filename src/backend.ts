import { useEffect, useState } from "react";
import { invoke, listen, mode } from "./transport";
import type { PullRequest } from "./bindings/PullRequest";
import type { BackupInfo } from "./bindings/BackupInfo";
import type { DataInfo } from "./bindings/DataInfo";
import type { PruneReport } from "./bindings/PruneReport";
import type { GhInfo } from "./bindings/GhInfo";
import type { CoreInfo } from "./bindings/CoreInfo";
export type { CoreInfo };
import type { GitLabAccount } from "./bindings/GitLabAccount";
import type { GitLabProject } from "./bindings/GitLabProject";
import type { Account } from "./bindings/Account";
import type { DeviceStart } from "./bindings/DeviceStart";
import type { DevicePoll } from "./bindings/DevicePoll";
import type { Repo as GhRepo } from "./bindings/Repo";
import type { EngineStatus } from "./bindings/EngineStatus";
import type { KeyCheck } from "./bindings/KeyCheck";
import type { AuditEntry } from "./bindings/AuditEntry";
import type { SecretGrant } from "./bindings/SecretGrant";
import type { AgentEvent } from "./bindings/AgentEvent";
import type { AgentPatch } from "./bindings/AgentPatch";
import type { AgentRecord } from "./bindings/AgentRecord";
import type { AgentRun } from "./bindings/AgentRun";
import type { AgentUpdate } from "./bindings/AgentUpdate";
import type { AgentDelta } from "./bindings/AgentDelta";
import type { Chat as ChatRecord } from "./bindings/Chat";
import type { ChatImport } from "./bindings/ChatImport";
import type { KxChange } from "./bindings/KxChange";
import type { NewAgent } from "./bindings/NewAgent";
import type { Budget as BudgetRecord } from "./bindings/Budget";
import type { BudgetAlert } from "./bindings/BudgetAlert";
import type { BudgetOverview } from "./bindings/BudgetOverview";
import type { BudgetRule as BudgetRuleRecord } from "./bindings/BudgetRule";
import type { NewBudgetRule } from "./bindings/NewBudgetRule";
import type { ApprovalRequest } from "./bindings/ApprovalRequest";
import type { NewPolicy } from "./bindings/NewPolicy";
import type { Policy as PolicyRecord } from "./bindings/Policy";
import type { PolicyEvent as PolicyEventRecord } from "./bindings/PolicyEvent";
import type { JudgeStatus } from "./bindings/JudgeStatus";
import type { Channel } from "./bindings/Channel";
import type { ChannelInput } from "./bindings/ChannelInput";
import type { Notification } from "./bindings/Notification";
import type { PolicyPatch } from "./bindings/PolicyPatch";
import type { GatewayInfo } from "./bindings/GatewayInfo";
import type { Prompt } from "./bindings/Prompt";
import type { McpHealth } from "./bindings/McpHealth";
import type { McpServer } from "./bindings/McpServer";
import type { Skill } from "./bindings/Skill";
import type { SkillInput } from "./bindings/SkillInput";
import type { McpInput } from "./bindings/McpInput";
import type { ModelProvider } from "./bindings/ModelProvider";
import type { ProviderInput } from "./bindings/ProviderInput";
import type { Task as TaskRecord } from "./bindings/Task";
import type { Plan } from "./bindings/Plan";
import type { NewTask } from "./bindings/NewTask";
import type { TaskPatch } from "./bindings/TaskPatch";
import type { PromptInput } from "./bindings/PromptInput";
import type { ChatSettings } from "./bindings/ChatSettings";
import type { Memory } from "./bindings/Memory";
import type { GatewayKey } from "./bindings/GatewayKey";
import type { MintedKey } from "./bindings/MintedKey";
import type { UsageEvent } from "./bindings/UsageEvent";
import type { UsageSummary } from "./bindings/UsageSummary";
import type { Namespace as NsRecord } from "./bindings/Namespace";
import type { PortForward } from "./bindings/PortForward";
import type { ProviderInfo } from "./bindings/ProviderInfo";
import type { NewSandbox } from "./bindings/NewSandbox";
import type { SandboxRecord } from "./bindings/SandboxRecord";
import type { SandboxStatusEvent } from "./bindings/SandboxStatusEvent";
import type { SecretMeta } from "./bindings/SecretMeta";
import type { Action } from "./store";
import type { Agent, Namespace, Policy, Sandbox, Secret } from "./types";
import type { AgentSession } from "./bindings/AgentSession";
import type { MetricsRange } from "./bindings/MetricsRange";
import type { MetricsTick } from "./bindings/MetricsTick";
import type { CleanupReport } from "./bindings/CleanupReport";
import type { Link as LinkRecord } from "./bindings/Link";
import type { NewLink } from "./bindings/NewLink";
import type { Changes as ChangesRecord } from "./bindings/Changes";
import type { ChangedFile } from "./bindings/ChangedFile";
import type { MemoryGraph } from "./bindings/MemoryGraph";

// Calls into the Rust core (src-tauri/src/ipc.rs): over Tauri IPC in the desktop app, over HTTP
// when kalypso-server serves the page (src/transport.ts). In a plain browser (`npm run dev`)
// there is no core, and the app runs on mock data instead.
export const isLive = () => mode() !== "mock";
/** The desktop app itself: its own window, updates and the system browser. */
export const isDesktop = () => mode() === "desktop";


export const api = {
  coreInfo: () => invoke<CoreInfo>("core_info"),
  ghInfo: () => invoke<GhInfo>("gh_info"),
  ghAccounts: () => invoke<Account[]>("gh_accounts"),
  changesOverview: (ns: string, days: number) => invoke<ChangesRecord>("changes_overview", { ns, days }),
  changesFollow: (ns: string, repo: string, accountId: string) => invoke<ChangesRecord>("changes_follow", { ns, repo, accountId }),
  changesUnfollow: (ns: string, repo: string) => invoke<void>("changes_unfollow", { ns, repo }),
  changesSync: (ns: string) => invoke<ChangesRecord>("changes_sync", { ns }),
  changesCommitFiles: (ns: string, repo: string, sha: string) => invoke<ChangedFile[]>("changes_commit_files", { ns, repo, sha }),
  ghConnectToken: (label: string, token: string, namespaces: string[], replace?: string) => invoke<Account>("gh_connect_token", { label, token, namespaces, replace: replace ?? null }),
  ghDeviceStart: () => invoke<DeviceStart>("gh_device_start"),
  ghDevicePoll: (deviceCode: string, label: string, namespaces: string[], replace?: string) => invoke<DevicePoll>("gh_device_poll", { deviceCode, label, namespaces, replace: replace ?? null }),
  ghAccountRename: (id: string, label: string) => invoke<Account>("gh_account_rename", { id, label }),
  ghAccountNamespaces: (id: string, namespaces: string[]) => invoke<Account>("gh_account_namespaces", { id, namespaces }),
  ghAccountRemove: (id: string) => invoke<void>("gh_account_remove", { id }),
  ghAccountCheck: (id: string) => invoke<Account>("gh_account_check", { id }),
  ghRepos: (ns: string, query: string) => invoke<GhRepo[]>("gh_repos", { ns, query }),
  glAccounts: () => invoke<GitLabAccount[]>("gl_accounts"),
  glConnect: (host: string, label: string, token: string, namespaces: string[], replace?: string) => invoke<GitLabAccount>("gl_connect", { host, label, token, namespaces, replace: replace ?? null }),
  glAccountRename: (id: string, label: string) => invoke<GitLabAccount>("gl_account_rename", { id, label }),
  glAccountNamespaces: (id: string, namespaces: string[]) => invoke<GitLabAccount>("gl_account_namespaces", { id, namespaces }),
  glAccountRemove: (id: string) => invoke<void>("gl_account_remove", { id }),
  glAccountCheck: (id: string) => invoke<GitLabAccount>("gl_account_check", { id }),
  glProjects: (ns: string, accountId: string, query: string) => invoke<GitLabProject[]>("gl_projects", { ns, accountId, query }),
  agentPullRequests: (ns: string, id: string) => invoke<PullRequest[]>("agent_pull_requests", { ns, id }),
  setupEngine: () => invoke<EngineStatus>("setup_engine"),
  setupKeyCheck: (ns: string) => invoke<KeyCheck>("setup_key_check", { ns }),
  appRestart: () => invoke<void>("app_restart"),
  auditList: (ns: string | null, action: string | null, limit = 200) => invoke<AuditEntry[]>("audit_list", { ns, action, limit }),
  dataInfo: () => invoke<DataInfo>("data_info"),
  dataBackup: () => invoke<BackupInfo>("data_backup"),
  dataRestore: (name: string) => invoke<void>("data_restore", { name }),
  dataRestoreCancel: () => invoke<void>("data_restore_cancel"),
  dataSetRetention: (days: number) => invoke<void>("data_set_retention", { days }),
  dataPrune: () => invoke<PruneReport>("data_prune"),
  settingsGet: (key: string) => invoke<unknown>("settings_get", { key }),
  settingsSet: (key: string, value: unknown) => invoke<void>("settings_set", { key, value }),
  nsList: () => invoke<NsRecord[]>("ns_list"),
  nsCreate: (id: string, description: string) => invoke<NsRecord>("ns_create", { id, description }),
  nsDelete: (ns: string) => invoke<void>("ns_delete", { ns }),
  secretList: (ns: string) => invoke<SecretMeta[]>("secret_list", { ns }),
  secretSet: (ns: string, key: string, value: string, scope: string) => invoke<SecretMeta>("secret_set", { ns, key, value, scope }),
  secretGrants: (ns: string, limit?: number) => invoke<SecretGrant[]>("secret_grants", { ns, limit }),
  secretGrantRevoke: (ns: string, id: string) => invoke<void>("secret_grant_revoke", { ns, id }),
  secretReveal: (ns: string, id: string) => invoke<string>("secret_reveal", { ns, id }),
  secretDelete: (ns: string, id: string) => invoke<void>("secret_delete", { ns, id }),
  gatewayInfo: () => invoke<GatewayInfo>("gateway_info"),
  gatewayKeyList: (ns: string) => invoke<GatewayKey[]>("gateway_key_list", { ns }),
  gatewayKeyCreate: (ns: string, label: string) => invoke<MintedKey>("gateway_key_create", { ns, label }),
  gatewayKeyRevoke: (ns: string, id: string) => invoke<void>("gateway_key_revoke", { ns, id }),
  pricingModels: () => invoke<string[]>("pricing_models"),
  budgetOverview: (ns: string) => invoke<BudgetOverview>("budget_overview", { ns }),
  budgetSet: (ns: string, monthlyLimit: number, alertAt: number) => invoke<BudgetRecord>("budget_set", { ns, monthlyLimit, alertAt }),
  budgetBlockUnpriced: (ns: string, on: boolean) => invoke<BudgetRecord>("budget_block_unpriced", { ns, on }),
  budgetRuleCreate: (ns: string, rule: NewBudgetRule) => invoke<BudgetRuleRecord>("budget_rule_create", { ns, rule }),
  budgetRuleDelete: (ns: string, id: string) => invoke<void>("budget_rule_delete", { ns, id }),
  policyList: (ns: string) => invoke<PolicyRecord[]>("policy_list", { ns }),
  policyCreate: (ns: string, policy: NewPolicy) => invoke<PolicyRecord>("policy_create", { ns, policy }),
  policyUpdate: (ns: string, id: string, patch: PolicyPatch) => invoke<PolicyRecord>("policy_update", { ns, id, patch }),
  policyDelete: (ns: string, id: string) => invoke<void>("policy_delete", { ns, id }),
  policyEvents: (ns: string, limit = 200) => invoke<PolicyEventRecord[]>("policy_events", { ns, limit }),
  policyJudge: (ns: string) => invoke<JudgeStatus>("policy_judge", { ns }),
  /** An empty model goes back to the default. */
  policyJudgeSet: (ns: string, model: string) => invoke<JudgeStatus>("policy_judge_set", { ns, model }),
  inboxList: (ns: string) => invoke<Notification[]>("inbox_list", { ns }),
  inboxUnread: (ns: string) => invoke<number>("inbox_unread", { ns }),
  inboxMark: (ns: string, id: number | null, read: boolean) => invoke<void>("inbox_mark", { ns, id, read }),
  inboxMute: (ns: string, agentId: string, minutes: number) => invoke<void>("inbox_mute", { ns, agentId, minutes }),
  channelList: (ns: string) => invoke<Channel[]>("channel_list", { ns }),
  channelSave: (ns: string, channel: ChannelInput) => invoke<Channel>("channel_save", { ns, channel }),
  channelDelete: (ns: string, id: string) => invoke<void>("channel_delete", { ns, id }),
  channelTest: (ns: string, id: string) => invoke<void>("channel_test", { ns, id }),
  policyPending: (ns: string) => invoke<ApprovalRequest[]>("policy_pending", { ns }),
  policyDecide: (ns: string, id: string, approve: boolean, remember: boolean) => invoke<void>("policy_decide", { ns, id, approve, remember }),
  termOpen: (ns: string, sandboxId: string, pane: string, rows: number, cols: number) => invoke<void>("term_open", { ns, sandboxId, pane, rows, cols }),
  termWrite: (ns: string, pane: string, data: string) => invoke<void>("term_write", { ns, pane, data }),
  termResize: (ns: string, pane: string, rows: number, cols: number) => invoke<void>("term_resize", { ns, pane, rows, cols }),
  termClose: (ns: string, pane: string) => invoke<boolean>("term_close", { ns, pane }),
  agentList: (ns: string) => invoke<AgentRecord[]>("agent_list", { ns }),
  agentCreate: (ns: string, agent: NewAgent) => invoke<AgentRecord>("agent_create", { ns, agent }),
  agentUpdate: (ns: string, id: string, patch: AgentPatch) => invoke<AgentRecord>("agent_update", { ns, id, patch }),
  agentDelete: (ns: string, id: string) => invoke<void>("agent_delete", { ns, id }),
  masterGet: (ns: string) => invoke<AgentRecord | null>("master_get", { ns }),
  masterEnsure: (ns: string, model?: string) => invoke<AgentRecord>("master_ensure", { ns, model }),
  providerList: (ns: string) => invoke<ModelProvider[]>("provider_list", { ns }),
  providerSave: (ns: string, provider: ProviderInput) => invoke<ModelProvider>("provider_save", { ns, provider }),
  providerRemove: (ns: string, id: string) => invoke<void>("provider_remove", { ns, id }),
  providerModels: (ns: string, id: string) => invoke<string[]>("provider_models", { ns, id }),
  masterNewChat: (ns: string) => invoke<AgentRecord | null>("master_new_chat", { ns }),
  chatList: (ns: string) => invoke<ChatRecord[]>("chat_list", { ns }),
  chatCreate: (ns: string) => invoke<ChatRecord>("chat_create", { ns }),
  chatRename: (ns: string, id: string, title: string) => invoke<ChatRecord>("chat_rename", { ns, id, title }),
  chatArchive: (ns: string, id: string, archived: boolean) => invoke<ChatRecord>("chat_archive", { ns, id, archived }),
  chatDelete: (ns: string, id: string) => invoke<void>("chat_delete", { ns, id }),
  chatSearch: (ns: string, query: string) => invoke<string[]>("chat_search", { ns, query }),
  chatImport: (ns: string, chats: ChatImport[]) => invoke<number>("chat_import", { ns, chats }),
  kxChanges: (ns: string, since: string) => invoke<KxChange[]>("kx_changes", { ns, since }),
  kxUndo: (ns: string, id: string) => invoke<KxChange>("kx_undo", { ns, id }),
  mcpHealth: (ns: string) => invoke<McpHealth[]>("mcp_health", { ns }),
  mcpList: (ns: string) => invoke<McpServer[]>("mcp_list", { ns }),
  mcpSave: (ns: string, server: McpInput) => invoke<McpServer>("mcp_save", { ns, server }),
  mcpDelete: (ns: string, id: string) => invoke<void>("mcp_delete", { ns, id }),
  mcpAssign: (ns: string, id: string, agentId: string, on: boolean) => invoke<McpServer>("mcp_assign", { ns, id, agentId, on }),
  skillList: (ns: string) => invoke<Skill[]>("skill_list", { ns }),
  skillSave: (ns: string, skill: SkillInput) => invoke<Skill>("skill_save", { ns, skill }),
  skillDelete: (ns: string, id: string) => invoke<void>("skill_delete", { ns, id }),
  skillAssign: (ns: string, id: string, agentId: string, on: boolean) => invoke<Skill>("skill_assign", { ns, id, agentId, on }),
  promptAssign: (ns: string, id: string, agentId: string, on: boolean) => invoke<void>("prompt_assign", { ns, id, agentId, on }),
  taskList: (ns: string) => invoke<TaskRecord[]>("task_list", { ns }),
  planList: (ns: string, since: string, until: string) => invoke<Plan[]>("plan_list", { ns, since, until }),
  taskActivity: (ns: string, id: string) => invoke<AgentEvent[]>("task_activity", { ns, id }),
  taskRetry: (ns: string, id: string) => invoke<TaskRecord>("task_retry", { ns, id }),
  taskCancel: (ns: string, id: string) => invoke<TaskRecord>("task_cancel", { ns, id }),
  planSteer: (ns: string, id: string, text: string) => invoke<[number, number]>("plan_steer", { ns, id, text }),
  planStop: (ns: string, id: string) => invoke<number>("plan_stop", { ns, id }),
  taskCreate: (ns: string, task: NewTask) => invoke<TaskRecord>("task_create", { ns, task }),
  taskUpdate: (ns: string, id: string, patch: TaskPatch) => invoke<TaskRecord>("task_update", { ns, id, patch }),
  taskMove: (ns: string, id: string, status: string) => invoke<TaskRecord>("task_move", { ns, id, status }),
  taskReview: (ns: string, id: string, approve: boolean, note: string) => invoke<TaskRecord>("task_review", { ns, id, approve, note }),
  taskDelete: (ns: string, id: string) => invoke<void>("task_delete", { ns, id }),
  promptList: (ns: string) => invoke<Prompt[]>("prompt_list", { ns }),
  promptSave: (ns: string, prompt: PromptInput) => invoke<Prompt>("prompt_save", { ns, prompt }),
  promptDelete: (ns: string, id: string) => invoke<void>("prompt_delete", { ns, id }),
  chatSettingsGet: (ns: string) => invoke<ChatSettings>("chat_settings_get", { ns }),
  chatSettingsSet: (ns: string, settings: ChatSettings) => invoke<ChatSettings>("chat_settings_set", { ns, settings }),
  memoryGraph: (ns: string) => invoke<MemoryGraph>("memory_graph", { ns }),
  memoryList: (ns: string, scope?: string, agent?: string, query?: string) => invoke<Memory[]>("memory_list", { ns, scope, agent, query }),
  memoryAdd: (ns: string, text: string, about?: string) => invoke<Memory>("memory_add", { ns, text, about }),
  memoryEdit: (ns: string, id: string, text: string, about?: string) => invoke<Memory>("memory_edit", { ns, id, text, about }),
  memoryDelete: (ns: string, id: string) => invoke<void>("memory_delete", { ns, id }),
  agentStart: (ns: string, id: string) => invoke<AgentRecord>("agent_start", { ns, id }),
  agentStop: (ns: string, id: string) => invoke<AgentRecord>("agent_stop", { ns, id }),
  agentPause: (ns: string, id: string) => invoke<AgentRecord>("agent_pause", { ns, id }),
  agentResume: (ns: string, id: string) => invoke<AgentRecord>("agent_resume", { ns, id }),
  agentSend: (ns: string, id: string, message: string) => invoke<void>("agent_send", { ns, id, message }),
  /** Put a file (base64) into the agent's sandbox; returns its path there. */
  agentAttach: (ns: string, id: string, name: string, data: string) => invoke<string>("agent_attach", { ns, id, name, data }),
  /** Start the agent's conversation afresh; it stops, and the next message starts clean. */
  agentNewConversation: (ns: string, id: string) => invoke<AgentRecord>("agent_new_conversation", { ns, id }),
  agentSession: (ns: string, id: string) => invoke<AgentSession | null>("agent_session", { ns, id }),
  agentContinueFrom: (ns: string, id: string, from: string) => invoke<AgentRecord>("agent_continue_from", { ns, id, from }),
  agentRuns: (ns: string, id: string, limit = 50) => invoke<AgentRun[]>("agent_runs", { ns, id, limit }),
  agentEvents: (ns: string, runId: string, after = 0) => invoke<AgentEvent[]>("agent_events", { ns, runId, after }),
  usageSummary: (ns: string | null, days: number) => invoke<UsageSummary>("usage_summary", { ns, days }),
  metricsQuery: (ns: string, keys: string[], minutes: number, points: number) => invoke<MetricsRange>("metrics_query", { ns, keys, minutes, points }),
  cleanupReport: (ns: string, days: number) => invoke<CleanupReport>("cleanup_report", { ns, days }),
  cleanupSet: (ns: string, off: string[]) => invoke<void>("cleanup_set", { ns, off }),
  connectionList: (ns: string) => invoke<LinkRecord[]>("connection_list", { ns }),
  connectionCreate: (ns: string, link: NewLink) => invoke<LinkRecord>("connection_create", { ns, link }),
  connectionTest: (ns: string, id: string) => invoke<LinkRecord>("connection_test", { ns, id }),
  connectionDelete: (ns: string, id: string) => invoke<void>("connection_delete", { ns, id }),
  sandboxProviders: () => invoke<ProviderInfo[]>("sandbox_providers"),
  sandboxList: (ns: string) => invoke<SandboxRecord[]>("sandbox_list", { ns }),
  sandboxCreate: (ns: string, spec: NewSandbox) => invoke<SandboxRecord>("sandbox_create", { ns, spec }),
  sandboxStart: (ns: string, id: string) => invoke<SandboxRecord>("sandbox_start", { ns, id }),
  sandboxPause: (ns: string, id: string) => invoke<SandboxRecord>("sandbox_pause", { ns, id }),
  sandboxStop: (ns: string, id: string) => invoke<SandboxRecord>("sandbox_stop", { ns, id }),
  sandboxDelete: (ns: string, id: string) => invoke<void>("sandbox_delete", { ns, id }),
  portForwardOpen: (ns: string, id: string, port: number) => invoke<PortForward>("port_forward_open", { ns, id, port }),
  portForwardList: (ns: string) => invoke<PortForward[]>("port_forward_list", { ns }),
  portForwardClose: (ns: string, id: string, port: number) => invoke<boolean>("port_forward_close", { ns, id, port }),
};

/** Readable message from a core error ({ code, message }) or anything else thrown. */
export { describeError, errorMessage, type ErrorInfo } from "./errors";

const day = (ts: string) => ts.slice(0, 10);

export const toNamespace = (n: NsRecord): Namespace => ({ id: n.id, name: n.name, color: n.color, description: n.description });

export const toSecret = (m: SecretMeta): Secret => ({
  id: m.id, ns: m.ns, key: m.key, value: "", scope: m.scope as Secret["scope"], updatedAt: day(m.updated_at),
});

export const toSandbox = (r: SandboxRecord): Sandbox => ({
  id: r.id, ns: r.ns, name: r.name,
  runtime: r.runtime,
  image: r.image,
  status: (r.status === "running" || r.status === "paused" ? r.status : "stopped") as Sandbox["status"],
  cpu: r.cpu, memMb: Number(r.mem_mb), network: r.network as Sandbox["network"], createdAt: day(r.created_at),
});

/** Reload one namespace's secrets and sandboxes from the core into the store. */
export async function syncNamespace(ns: string, dispatch: (a: Action) => void) {
  const [secrets, sandboxes, policies, agents] = await Promise.all([api.secretList(ns), api.sandboxList(ns), api.policyList(ns), api.agentList(ns)]);
  dispatch({ type: "hydrateNs", ns, secrets: secrets.map(toSecret), sandboxes: sandboxes.map(toSandbox) });
  dispatch({ type: "hydratePolicies", ns, policies: policies.map(toPolicy) });
  dispatch({ type: "hydrateAgents", ns, agents: agents.map(toAgent) });
}

export const toAgent = (a: AgentRecord): Agent => ({
  id: a.id, ns: a.ns, name: a.name, role: a.role, model: a.model, status: a.status as Agent["status"], sandboxId: a.sandbox_id,
  skills: [], mcps: [], secrets: a.secrets, statusReason: a.status_reason, runtime: a.runtime, command: a.command,
  restart: a.restart, maxRestarts: a.max_restarts, maxTurns: a.max_turns, effort: a.effort,
  repo: a.repo, repoAccount: a.repo_account, branch: a.branch, master: a.master,
  config: [`# ${a.name} (${a.runtime})`, `command: ${a.command}`, `restart: ${a.restart}`, `max_restarts: ${a.max_restarts}`, `max_turns: ${a.max_turns || "no limit"}`].join("\n"),
});

export const toPolicy = (p: PolicyRecord): Policy => ({
  id: p.id, ns: p.ns, name: p.name, rule: p.rule, category: p.category as Policy["category"], enforcement: p.enforcement as Policy["enforcement"],
  appliesTo: p.applies_to ?? "all", enabled: p.enabled, spec: JSON.stringify(p.spec, null, 2),
});

/** Engine-reported sandbox changes (src-tauri/src/events.rs). Returns an unsubscribe function. */
export const onSandboxStatus = (fn: (e: SandboxStatusEvent) => void) => listen<SandboxStatusEvent>("sandbox://status", (e) => fn(e.payload));

/** A namespace's inbox or channels changed (src-tauri/src/events.rs); the payload is the namespace. */
export const onInbox = (fn: (ns: string) => void) => listen<string>("inbox://changed", (e) => fn(e.payload));

/** The container engine connected, went away or is being started ("podman", "docker", "none", "starting"). */
export const onEngine = (fn: (kind: string) => void) => listen<string>("core://engine", (e) => fn(e.payload));

/** Every model request metered by the gateway (src-tauri/src/events.rs). */
/** A namespace's Changes were synced from GitHub (src-tauri/src/events.rs, #29). */
export const onChangesSynced = (fn: (ns: string) => void) => listen<string>("changes://synced", (e) => fn(e.payload));

export const onUsage = (fn: (e: UsageEvent) => void) => listen<UsageEvent>("usage://event", (e) => fn(e.payload));

/** The current minute's numbers per namespace, every 2 s (src-tauri/src/events.rs, #21). */
export const onMetricsTick = (fn: (t: MetricsTick) => void) => listen<MetricsTick>("metrics://tick", (e) => fn(e.payload));
/** A namespace's links went up or down (src-tauri/src/events.rs, #23). */
export const onLinksChanged = (fn: (ns: string) => void) => listen<string>("links://changed", (e) => fn(e.payload));

/** Budget caps reached or crossed (src-tauri/src/budget.rs). Also shown as desktop notifications. */
export const onBudgetAlert = (fn: (e: BudgetAlert) => void) => listen<BudgetAlert>("budget://alert", (e) => fn(e.payload));

/** The namespace's budget from the core, refreshed when spend or alerts arrive. Null outside the desktop app. */
export function useBudgetOverview(ns: string) {
  const [overview, setOverview] = useState<BudgetOverview | null>(null);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (!isLive()) return;
    let gone = false;
    const load = () => api.budgetOverview(ns).then((o) => { if (!gone) setOverview(o); }).catch(() => {});
    load();
    const offs = [onUsage((e) => e.ns === ns && load()), onBudgetAlert((e) => e.ns === ns && load())];
    return () => { gone = true; offs.forEach((p) => p.then((f) => f())); };
  }, [ns, tick]);
  return { overview, reload: () => setTick((t) => t + 1) };
}

/** A tool call waiting for the user (src-tauri/src/policy.rs). */
export const onPolicyApproval = (fn: (e: ApprovalRequest) => void) => listen<ApprovalRequest>("policy://approval", (e) => fn(e.payload));
/** An approval stopped waiting: answered anywhere (here or in the chat), or timed out. */
export const onPolicySettled = (fn: (id: string) => void) => listen<string>("policy://settled", (e) => fn(e.payload));
/** A policy decision was logged in this namespace. */
export const onPolicyLog = (fn: (ns: string) => void) => listen<string>("policy://log", (e) => fn(e.payload));

/** Terminal output for one pane, as bytes (src-tauri/src/terminal.rs). */
export const onTermData = (pane: string, fn: (bytes: Uint8Array) => void) =>
  listen<string>(`term://data/${pane}`, (e) => fn(Uint8Array.from(atob(e.payload), (c) => c.charCodeAt(0))));
/** The pane's shell ended (exit, crash, or the sandbox stopped). */
export const onTermExit = (pane: string, fn: () => void) => listen(`term://exit/${pane}`, () => fn());

/** A namespace's Board changed (src-tauri/src/task.rs); the payload is the namespace. */
export const onTaskChanged = (fn: (ns: string) => void) => listen<string>("task://changed", (e) => fn(e.payload));

/** Agent status changes and transcript lines (src-tauri/src/agent/supervisor.rs). */
export const onAgentUpdate = (fn: (e: AgentUpdate) => void) => listen<AgentUpdate>("agent://update", (e) => fn(e.payload));
/** Part of a reply still being written; never stored (the full text arrives as an update). */
export const onAgentDelta = (fn: (e: AgentDelta) => void) => listen<AgentDelta>("agent://delta", (e) => fn(e.payload));

/** Open a link in the system browser (the desktop app's webview can't), or a new tab in a browser. */
export function openUrl(url: string) {
  if (!isDesktop()) { window.open(url, "_blank", "noopener"); return; }
  import("@tauri-apps/plugin-opener").then((m) => m.openUrl(url)).catch(() => {});
}
