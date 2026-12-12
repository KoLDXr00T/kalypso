//! Tauri commands. Every command that touches namespaced data takes `ns` first;
//! the services check ownership so a buggy view can't cross namespaces.

use std::sync::Arc;

use serde::Serialize;
use tauri::State;

use crate::agent::supervisor::Supervisor;
use crate::agent::{self, AgentEvent, AgentPatch, AgentRecord, AgentRun, NewAgent};
use crate::budget::{self, Budget, BudgetOverview, BudgetRule, NewBudgetRule};
use crate::error::{KalypsoError, Result};
use crate::forward::{Forwards, PortForward};
use crate::gateway::{self, Gateway, GatewayInfo, GatewayKey, MintedKey, UsageSummary};
use crate::github;
use crate::ns::{self, Namespace};
use crate::policy::{self, ApprovalRequest, NewPolicy, Policy, PolicyEvent, PolicyPatch};
use crate::sandbox::{self, NewSandbox, ProviderInfo, Runtime, SandboxRecord};
use crate::store::{AuditEntry, Db};
use crate::terminal::Terminals;
use crate::vault::{KeySource, SecretMeta, Vault};

pub struct AppState {
    pub db: Arc<Db>,
    pub vault: Arc<Vault>,
    pub rt: Runtime,
    pub forwards: Forwards,
    pub gateway: Arc<Gateway>,
    pub terminals: Terminals,
    pub agents: Arc<Supervisor>,
    pub board: Arc<crate::task::Board>,
    pub github: crate::github::GitHub,
    pub gitlab: crate::gitlab::GitLab,
    /// Events a command sends itself (a terminal's output).
    pub events: crate::events::Sink,
    pub inbox: Arc<crate::inbox::Inbox>,
}

/// The core as a command sees it. In the desktop app Tauri hands it over from its managed
/// [`AppState`]; the headless server (`server.rs`) hands over its own, so both run the
/// same command code.
pub struct Core<'r>(pub &'r AppState);

impl std::ops::Deref for Core<'_> {
    type Target = AppState;
    fn deref(&self) -> &AppState {
        self.0
    }
}

impl<'r, 'de: 'r, R: tauri::Runtime> tauri::ipc::CommandArg<'de, R> for Core<'r> {
    fn from_command(c: tauri::ipc::CommandItem<'de, R>) -> std::result::Result<Self, tauri::ipc::InvokeError> {
        let s: State<'r, AppState> = tauri::ipc::CommandArg::from_command(c)?;
        Ok(Core(s.inner()))
    }
}

fn ensure_ns(s: &AppState, ns: &str) -> Result<()> {
    if ns::exists(&s.db, ns)? {
        Ok(())
    } else {
        Err(KalypsoError::NotFound(format!("namespace {ns}")))
    }
}

#[derive(Serialize, ts_rs::TS)]
#[ts(export)]
pub struct CoreInfo {
    version: &'static str,
    runtime: String,
    #[ts(type = "\"keychain\" | \"file\" | \"memory\"")]
    key_source: KeySource,
}

#[tauri::command]
pub fn core_info(s: Core<'_>) -> CoreInfo {
    CoreInfo { version: env!("CARGO_PKG_VERSION"), runtime: s.rt.state(), key_source: s.vault.source }
}

// ---------- First-run setup (#94) ----------

/// The container engine KALYPSO is connected to, and whether one can be found now.
#[tauri::command]
pub async fn setup_engine(s: Core<'_>) -> Result<crate::setup::EngineStatus> {
    Ok(crate::setup::engine_status(&s.rt).await)
}

/// Try the namespace's Anthropic key with a free call.
#[tauri::command]
pub async fn setup_key_check(s: Core<'_>, ns: String) -> Result<crate::setup::KeyCheck> {
    ensure_ns(&s, &ns)?;
    crate::setup::check_anthropic_key(&s.db, &s.vault, &ns).await
}

/// Restart the app: how an engine started after KALYPSO gets connected.
#[tauri::command]
pub fn app_restart<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
    app.restart();
}

// ---------- GitHub accounts (#100) ----------

#[derive(Serialize, ts_rs::TS)]
#[ts(export)]
pub struct GhInfo {
    /// Whether "Sign in with GitHub" is set up (an OAuth App client ID is known).
    pub sign_in: bool,
}

#[tauri::command]
pub fn gh_info(s: Core<'_>) -> GhInfo {
    GhInfo { sign_in: github::client_id(&s.db).is_some() }
}

#[tauri::command]
pub fn gh_accounts(s: Core<'_>) -> Result<Vec<github::Account>> {
    github::list(&s.db)
}

/// Connect an account with a pasted token, or reconnect `replace` with a new one.
#[tauri::command]
pub async fn gh_connect_token(
    s: Core<'_>,
    label: String,
    token: String,
    namespaces: Vec<String>,
    replace: Option<String>,
) -> Result<github::Account> {
    let token = zeroize::Zeroizing::new(token.trim().to_string());
    if token.is_empty() {
        return Err(KalypsoError::Invalid("Paste a token first.".into()));
    }
    let t = github::TokenSet { access_token: token.to_string(), refresh_token: None, expires_in: None, refresh_token_expires_in: None };
    github::connect(&s.db, &s.vault, &s.github, &label, "token", t, &namespaces, replace.as_deref()).await
}

#[tauri::command]
pub async fn gh_device_start(s: Core<'_>) -> Result<github::DeviceStart> {
    let cid = github::client_id(&s.db)
        .ok_or_else(|| KalypsoError::Invalid("Sign-in with GitHub isn't set up in this build. Paste a token instead.".into()))?;
    s.github.device_start(&cid).await
}

/// One poll of a device sign-in; connects the account once the user has approved.
#[tauri::command]
pub async fn gh_device_poll(
    s: Core<'_>,
    device_code: String,
    label: String,
    namespaces: Vec<String>,
    replace: Option<String>,
) -> Result<github::DevicePoll> {
    let cid = github::client_id(&s.db).ok_or_else(|| KalypsoError::Invalid("Sign-in with GitHub isn't set up in this build.".into()))?;
    Ok(match s.github.device_poll(&cid, &device_code).await? {
        Ok(t) => github::DevicePoll::Done {
            account: Box::new(github::connect(&s.db, &s.vault, &s.github, &label, "oauth", t, &namespaces, replace.as_deref()).await?),
        },
        Err("pending") => github::DevicePoll::Pending { interval: 5 },
        Err("slow_down") => github::DevicePoll::Pending { interval: 10 },
        Err("denied") => github::DevicePoll::Denied,
        Err("expired") => github::DevicePoll::Expired,
        Err(other) => return Err(KalypsoError::Invalid(format!("GitHub sign-in failed ({other}). Try again."))),
    })
}

#[tauri::command]
pub fn gh_account_rename(s: Core<'_>, id: String, label: String) -> Result<github::Account> {
    github::rename(&s.db, &id, &label)
}

#[tauri::command]
pub fn gh_account_namespaces(s: Core<'_>, id: String, namespaces: Vec<String>) -> Result<github::Account> {
    github::set_namespaces(&s.db, &id, &namespaces)?;
    github::get(&s.db, &id)
}

#[tauri::command]
pub fn gh_account_remove(s: Core<'_>, id: String) -> Result<()> {
    github::remove(&s.db, &id)
}

#[tauri::command]
pub async fn gh_account_check(s: Core<'_>, id: String) -> Result<github::Account> {
    github::check(&s.db, &s.vault, &s.github, &id).await
}

/// Repositories a namespace can reach, across the accounts it may use.
#[tauri::command]
pub async fn gh_repos(s: Core<'_>, ns: String, query: String) -> Result<Vec<github::Repo>> {
    ensure_ns(&s, &ns)?;
    github::repos(&s.db, &s.vault, &s.github, &ns, &query).await
}

// ---------- GitLab accounts (#29) ----------

#[tauri::command]
pub fn gl_accounts(s: Core<'_>) -> Result<Vec<crate::gitlab::Account>> {
    crate::gitlab::list(&s.db)
}

/// Connect a GitLab account from a personal access token, or reconnect one (`replace`).
#[tauri::command]
pub async fn gl_connect(
    s: Core<'_>,
    host: String,
    label: String,
    token: String,
    namespaces: Vec<String>,
    replace: Option<String>,
) -> Result<crate::gitlab::Account> {
    crate::gitlab::connect(&s.db, &s.vault, &s.gitlab, &host, &label, &token, &namespaces, replace.as_deref()).await
}

#[tauri::command]
pub fn gl_account_rename(s: Core<'_>, id: String, label: String) -> Result<crate::gitlab::Account> {
    crate::gitlab::rename(&s.db, &id, &label)
}

#[tauri::command]
pub fn gl_account_namespaces(s: Core<'_>, id: String, namespaces: Vec<String>) -> Result<crate::gitlab::Account> {
    crate::gitlab::set_namespaces(&s.db, &id, &namespaces)?;
    crate::gitlab::get(&s.db, &id)
}

#[tauri::command]
pub fn gl_account_remove(s: Core<'_>, id: String) -> Result<()> {
    crate::gitlab::remove(&s.db, &id)
}

#[tauri::command]
pub async fn gl_account_check(s: Core<'_>, id: String) -> Result<crate::gitlab::Account> {
    crate::gitlab::check(&s.db, &s.vault, &s.gitlab, &id).await
}

/// Projects one of the namespace's GitLab accounts is a member of, for the follow picker.
#[tauri::command]
pub async fn gl_projects(s: Core<'_>, ns: String, account_id: String, query: String) -> Result<Vec<crate::gitlab::Project>> {
    ensure_ns(&s, &ns)?;
    crate::gitlab::projects(&s.db, &s.vault, &s.gitlab, &ns, &account_id, &query).await
}

/// Pull requests opened from an agent's branch in its linked repository (#100).
#[tauri::command]
pub async fn agent_pull_requests(s: Core<'_>, ns: String, id: String) -> Result<Vec<github::PullRequest>> {
    let a = agent::get(&s.db, &ns, &id)?;
    let (Some(repo), Some(branch), Some(account)) = (a.repo, a.branch, a.repo_account) else { return Ok(vec![]) };
    if !github::for_ns(&s.db, &ns)?.iter().any(|x| x.id == account) {
        return Err(KalypsoError::Invalid(format!("the GitHub account for {repo} isn't allowed in {ns} any more")));
    }
    let tok = github::token(&s.db, &s.vault, &s.github, &account).await?;
    Ok(s.github.pull_requests(&tok, &repo, &branch).await?)
}

// ---------- Audit log ----------

#[tauri::command]
pub fn audit_list(s: Core<'_>, ns: Option<String>, action: Option<String>, limit: Option<u32>) -> Result<Vec<AuditEntry>> {
    s.db.audit_list(ns.as_deref(), action.as_deref(), limit.unwrap_or(200))
}

// ---------- Data: backups, restore and retention (#130) ----------

#[tauri::command]
pub fn data_info(s: Core<'_>) -> Result<crate::store::data::DataInfo> {
    s.db.data_info()
}

#[tauri::command]
pub fn data_backup(s: Core<'_>) -> Result<crate::store::data::BackupInfo> {
    let b = s.db.backup_now()?;
    s.db.audit(None, "user", "data.backup", &b.name)?;
    Ok(b)
}

#[tauri::command]
pub fn data_restore(s: Core<'_>, name: String) -> Result<()> {
    s.db.schedule_restore(&name)?;
    s.db.audit(None, "user", "data.restore", &name)
}

#[tauri::command]
pub fn data_restore_cancel(s: Core<'_>) -> Result<()> {
    s.db.cancel_restore()
}

#[tauri::command]
pub fn data_set_retention(s: Core<'_>, days: u32) -> Result<()> {
    s.db.set_retention_days(days)?;
    s.db.audit(None, "user", "data.retention", &days.to_string())
}

#[tauri::command]
pub fn data_prune(s: Core<'_>) -> Result<crate::store::data::PruneReport> {
    s.db.prune()
}

// ---------- Settings ----------

#[tauri::command]
pub fn settings_get(s: Core<'_>, key: String) -> Result<Option<serde_json::Value>> {
    s.db.setting(&key)
}

#[tauri::command]
pub fn settings_set(s: Core<'_>, key: String, value: serde_json::Value) -> Result<()> {
    s.db.set_setting(&key, &value)
}

// ---------- Namespaces ----------

#[tauri::command]
pub fn ns_list(s: Core<'_>) -> Result<Vec<Namespace>> {
    ns::list(&s.db)
}

#[tauri::command]
pub async fn ns_create(s: Core<'_>, id: String, description: String) -> Result<Namespace> {
    ns::create(&s.db, &s.vault, &s.rt, &id, &description).await
}

#[tauri::command]
pub async fn ns_delete(s: Core<'_>, ns: String) -> Result<()> {
    ns::delete(&s.db, &s.rt, &ns).await
}

// ---------- Secrets ----------

#[tauri::command]
pub fn secret_list(s: Core<'_>, ns: String) -> Result<Vec<SecretMeta>> {
    ensure_ns(&s, &ns)?;
    s.vault.list(&s.db, &ns)
}

#[tauri::command]
pub async fn secret_set(s: Core<'_>, ns: String, key: String, value: String, scope: String) -> Result<SecretMeta> {
    ensure_ns(&s, &ns)?;
    crate::ops::secret_set(&s.db, &s.vault, &s.rt, &ns, &key, &value, &scope).await
}

#[tauri::command]
pub fn secret_reveal(s: Core<'_>, ns: String, id: String) -> Result<String> {
    ensure_ns(&s, &ns)?;
    s.vault.reveal(&s.db, &ns, &id)
}

#[tauri::command]
pub async fn secret_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    s.vault.delete(&s.db, &ns, &id)?;
    sandbox::redeliver_running(&s.db, &s.vault, &s.rt, &ns).await;
    Ok(())
}

// ---------- Model gateway ----------

#[tauri::command]
pub fn gateway_info(s: Core<'_>) -> GatewayInfo {
    s.gateway.info()
}

#[tauri::command]
pub fn gateway_key_list(s: Core<'_>, ns: String) -> Result<Vec<GatewayKey>> {
    ensure_ns(&s, &ns)?;
    gateway::list_keys(&s.db, &ns)
}

/// A key for a tool outside KALYPSO. The token is returned once and never again.
#[tauri::command]
pub fn gateway_key_create(s: Core<'_>, ns: String, label: String) -> Result<MintedKey> {
    ensure_ns(&s, &ns)?;
    gateway::mint(&s.db, &ns, None, &label)
}

#[tauri::command]
pub fn gateway_key_revoke(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    gateway::revoke_key(&s.db, &ns, &id)
}

/// Spend over the last `days` days; all namespaces when `ns` is omitted.
#[tauri::command]
pub fn usage_summary(s: Core<'_>, ns: Option<String>, days: Option<u32>) -> Result<UsageSummary> {
    if let Some(ns) = &ns {
        ensure_ns(&s, ns)?;
    }
    gateway::summary(&s.db, ns.as_deref(), days.unwrap_or(30))
}

/// Models with a price in pricing.toml, for picking a downgrade target.
#[tauri::command]
pub fn pricing_models(s: Core<'_>) -> Vec<String> {
    s.gateway.pricing.table().models()
}

// ---------- Budgets ----------

#[tauri::command]
pub fn budget_overview(s: Core<'_>, ns: String) -> Result<BudgetOverview> {
    ensure_ns(&s, &ns)?;
    budget::overview(&s.db, &ns)
}

/// `monthly_limit` in millionths of a dollar (0 for none); `alert_at` as a fraction.
/// Refuse models with no known price while a monthly limit is set (#138).
#[tauri::command]
pub fn budget_block_unpriced(s: Core<'_>, ns: String, on: bool) -> Result<Budget> {
    ensure_ns(&s, &ns)?;
    budget::set_block_unpriced(&s.db, &ns, on)
}

#[tauri::command]
pub fn budget_set(s: Core<'_>, ns: String, monthly_limit: i64, alert_at: f64) -> Result<Budget> {
    ensure_ns(&s, &ns)?;
    budget::set(&s.db, &ns, monthly_limit, alert_at)
}

#[tauri::command]
pub fn budget_rule_create(s: Core<'_>, ns: String, rule: NewBudgetRule) -> Result<BudgetRule> {
    ensure_ns(&s, &ns)?;
    budget::create_rule(&s.db, &ns, rule)
}

#[tauri::command]
pub fn budget_rule_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    budget::delete_rule(&s.db, &ns, &id)
}

// ---------- Policies ----------

/// The namespace's policies and the ones that apply everywhere.
#[tauri::command]
pub fn policy_list(s: Core<'_>, ns: String) -> Result<Vec<Policy>> {
    ensure_ns(&s, &ns)?;
    policy::list(&s.db, &ns)
}

#[tauri::command]
pub fn policy_create(s: Core<'_>, ns: String, policy: NewPolicy) -> Result<Policy> {
    ensure_ns(&s, &ns)?;
    policy::create(&s.db, &ns, policy)
}

#[tauri::command]
pub fn policy_update(s: Core<'_>, ns: String, id: String, patch: PolicyPatch) -> Result<Policy> {
    ensure_ns(&s, &ns)?;
    policy::update(&s.db, &ns, &id, patch)
}

#[tauri::command]
pub fn policy_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    policy::delete(&s.db, &ns, &id)
}

/// Newest first.
#[tauri::command]
pub fn policy_events(s: Core<'_>, ns: String, limit: Option<u32>) -> Result<Vec<PolicyEvent>> {
    ensure_ns(&s, &ns)?;
    policy::events(&s.db, &ns, limit.unwrap_or(200))
}

/// Recent on-request secret grants (#87), newest first. Never values.
#[tauri::command]
pub fn secret_grants(s: Core<'_>, ns: String, limit: Option<u32>) -> Result<Vec<crate::gateway::SecretGrant>> {
    ensure_ns(&s, &ns)?;
    crate::gateway::secrets::list(&s.db, &ns, limit.unwrap_or(50).min(500))
}

/// Stop a command that is running with a secret, now.
#[tauri::command]
pub fn secret_grant_revoke(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    if !s.gateway.grants.revoke(&ns, &id) {
        return Err(KalypsoError::NotFound(format!("running grant {id}")));
    }
    s.db.audit(Some(&ns), "user", "secret.revoke", &id)?;
    Ok(())
}

/// Calls waiting for the user's decision.
#[tauri::command]
pub fn policy_judge(s: Core<'_>, ns: String) -> Result<crate::policy::JudgeStatus> {
    ensure_ns(&s, &ns)?;
    let st = crate::policy::judge_status(&s.db, &s.vault, &ns)?;
    Ok(crate::gateway::judge_status_now(&s.gateway, &ns, st))
}

#[tauri::command]
pub fn policy_judge_set(s: Core<'_>, ns: String, model: String) -> Result<crate::policy::JudgeStatus> {
    ensure_ns(&s, &ns)?;
    let st = crate::policy::set_judge(&s.db, &s.vault, &ns, &model)?;
    Ok(crate::gateway::judge_status_now(&s.gateway, &ns, st))
}

#[tauri::command]
pub fn policy_pending(s: Core<'_>, ns: String) -> Result<Vec<ApprovalRequest>> {
    ensure_ns(&s, &ns)?;
    Ok(s.gateway.approvals.pending(&ns))
}

/// Answer a waiting call. `remember` approves the same policy for the rest of the run.
#[tauri::command]
pub fn policy_decide(s: Core<'_>, ns: String, id: String, approve: bool, remember: Option<bool>) -> Result<()> {
    ensure_ns(&s, &ns)?;
    s.gateway.approvals.decide(&ns, &id, approve, remember.unwrap_or(false))?;
    s.db.audit(Some(&ns), "user", if approve { "policy.approve" } else { "policy.deny" }, &id)
}

// ---------- Sandboxes ----------

/// Sandbox providers available on this machine, default first.
#[tauri::command]
pub fn sandbox_providers(s: Core<'_>) -> Vec<ProviderInfo> {
    s.rt.infos()
}

#[tauri::command]
pub fn sandbox_list(s: Core<'_>, ns: String) -> Result<Vec<SandboxRecord>> {
    ensure_ns(&s, &ns)?;
    sandbox::list(&s.db, &ns)
}

#[tauri::command]
pub async fn sandbox_create(s: Core<'_>, ns: String, spec: NewSandbox) -> Result<SandboxRecord> {
    ensure_ns(&s, &ns)?;
    sandbox::create(&s.db, &s.rt, &ns, spec).await
}

#[tauri::command]
pub async fn sandbox_start(s: Core<'_>, ns: String, id: String) -> Result<SandboxRecord> {
    crate::ops::sandbox_start(&s.db, &s.vault, &s.rt, &ns, &id).await
}

#[tauri::command]
pub async fn sandbox_pause(s: Core<'_>, ns: String, id: String) -> Result<SandboxRecord> {
    sandbox::pause(&s.db, &s.rt, &ns, &id).await
}

#[tauri::command]
pub async fn sandbox_stop(s: Core<'_>, ns: String, id: String) -> Result<SandboxRecord> {
    let rec = crate::ops::sandbox_stop(&s.db, &s.rt, &s.agents, &ns, &id).await?;
    s.forwards.close_sandbox(&id);
    s.terminals.close_sandbox(&ns, &id);
    Ok(rec)
}

#[tauri::command]
pub async fn sandbox_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    crate::ops::sandbox_delete(&s.db, &s.rt, &s.agents, &ns, &id).await?;
    s.forwards.close_sandbox(&id);
    s.terminals.close_sandbox(&ns, &id);
    Ok(())
}

// ---------- Agents ----------

#[tauri::command]
pub fn agent_list(s: Core<'_>, ns: String) -> Result<Vec<AgentRecord>> {
    ensure_ns(&s, &ns)?;
    agent::list(&s.db, &ns)
}

#[tauri::command]
pub fn agent_create(s: Core<'_>, ns: String, agent: NewAgent) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    agent::create(&s.db, &ns, agent)
}

/// Changes apply from the agent's next start.
#[tauri::command]
pub async fn agent_update(s: Core<'_>, ns: String, id: String, patch: AgentPatch) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    crate::ops::agent_update(&s.db, &s.vault, &s.rt, &ns, &id, patch).await
}

#[tauri::command]
pub async fn agent_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::ops::agent_delete(&s.db, &s.agents, &ns, &id).await
}

#[tauri::command]
pub async fn agent_start(s: Core<'_>, ns: String, id: String) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    s.agents.start(&ns, &id).await
}

#[tauri::command]
pub async fn agent_stop(s: Core<'_>, ns: String, id: String) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    // Stopping kalypso also stops the work it set going, unless the user turned that off (#160).
    if agent::get(&s.db, &ns, &id)?.master {
        if let Some(m) = agent::master::stop(&s.db, &s.agents, &s.board, &ns).await? {
            return Ok(m);
        }
    }
    s.agents.stop(&ns, &id, "stopped by you").await
}

#[tauri::command]
pub async fn agent_pause(s: Core<'_>, ns: String, id: String) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    s.agents.pause(&ns, &id, "paused by you").await
}

#[tauri::command]
pub async fn agent_resume(s: Core<'_>, ns: String, id: String) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    s.agents.resume(&ns, &id).await
}

#[tauri::command]
pub async fn agent_send(s: Core<'_>, ns: String, id: String, message: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    s.agents.send(&ns, &id, &message).await
}

/// Newest first.
/// The namespace's master agent (the one Chat talks to), if it has been created.
#[tauri::command]
pub fn master_get(s: Core<'_>, ns: String) -> Result<Option<AgentRecord>> {
    ensure_ns(&s, &ns)?;
    agent::master::get(&s.db, &ns)
}

/// The namespace's master agent, created with its sandbox the first time.
#[tauri::command]
pub async fn master_ensure(s: Core<'_>, ns: String, model: Option<String>) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    let created = agent::master::get(&s.db, &ns)?.is_none();
    let model = model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
    let m = agent::master::ensure(&s.db, &s.rt, &ns, model.as_deref()).await?;
    if created {
        s.agents.announce(&ns, &m.id);
    }
    Ok(m)
}

/// A fresh conversation with the master agent; earlier ones stay readable.
#[tauri::command]
pub async fn master_new_chat(s: Core<'_>, ns: String) -> Result<Option<AgentRecord>> {
    ensure_ns(&s, &ns)?;
    agent::master::new_chat(&s.db, &s.rt, &s.agents, &s.board, &ns).await
}

// ---------- Chats on the Ask page ----------

/// The namespace's chats, oldest first (archived ones too); there is always at least one.
#[tauri::command]
pub fn chat_list(s: Core<'_>, ns: String) -> Result<Vec<crate::chats::Chat>> {
    ensure_ns(&s, &ns)?;
    crate::chats::list(&s.db, &ns)
}

/// A new chat: the master agent starts a fresh conversation, and earlier chats stay readable.
#[tauri::command]
pub async fn chat_create(s: Core<'_>, ns: String) -> Result<crate::chats::Chat> {
    ensure_ns(&s, &ns)?;
    agent::master::new_chat(&s.db, &s.rt, &s.agents, &s.board, &ns).await?;
    crate::chats::create(&s.db, &ns)
}

#[tauri::command]
pub fn chat_rename(s: Core<'_>, ns: String, id: String, title: String) -> Result<crate::chats::Chat> {
    ensure_ns(&s, &ns)?;
    crate::chats::rename(&s.db, &ns, &id, &title)
}

#[tauri::command]
pub fn chat_archive(s: Core<'_>, ns: String, id: String, archived: bool) -> Result<crate::chats::Chat> {
    ensure_ns(&s, &ns)?;
    crate::chats::archive(&s.db, &ns, &id, archived)
}

/// Delete a chat and what was said in it. Deleting the current chat starts a new one first.
#[tauri::command]
pub async fn chat_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    if crate::chats::is_newest(&s.db, &ns, &id)? {
        agent::master::new_chat(&s.db, &s.rt, &s.agents, &s.board, &ns).await?;
        crate::chats::create(&s.db, &ns)?;
    }
    crate::chats::delete(&s.db, &ns, &id)
}

/// The ids of chats whose name or transcript contains `query`.
#[tauri::command]
pub fn chat_search(s: Core<'_>, ns: String, query: String) -> Result<Vec<String>> {
    ensure_ns(&s, &ns)?;
    crate::chats::search(&s.db, &ns, &query)
}

/// One-time move of the chats this namespace kept in the browser's storage.
#[tauri::command]
pub fn chat_import(s: Core<'_>, ns: String, chats: Vec<crate::chats::ChatImport>) -> Result<usize> {
    ensure_ns(&s, &ns)?;
    crate::chats::import(&s.db, &ns, &chats)
}

// ---------- Prompts, chat settings and memory ----------

#[tauri::command]
pub fn prompt_list(s: Core<'_>, ns: String) -> Result<Vec<crate::prompts::Prompt>> {
    ensure_ns(&s, &ns)?;
    crate::prompts::list(&s.db, &ns)
}

#[tauri::command]
pub fn prompt_save(s: Core<'_>, ns: String, prompt: crate::prompts::PromptInput) -> Result<crate::prompts::Prompt> {
    ensure_ns(&s, &ns)?;
    crate::prompts::save(&s.db, &ns, prompt)
}

#[tauri::command]
pub fn prompt_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::prompts::delete(&s.db, &ns, &id)
}

#[tauri::command]
pub fn chat_settings_get(s: Core<'_>, ns: String) -> Result<crate::prompts::ChatSettings> {
    ensure_ns(&s, &ns)?;
    crate::prompts::chat_settings(&s.db, &ns)
}

#[tauri::command]
pub fn chat_settings_set(s: Core<'_>, ns: String, settings: crate::prompts::ChatSettings) -> Result<crate::prompts::ChatSettings> {
    ensure_ns(&s, &ns)?;
    crate::prompts::set_chat_settings(&s.db, &ns, settings)
}

// ---------- Inbox (#104) ----------

#[tauri::command]
pub fn inbox_list(s: Core<'_>, ns: String) -> Result<Vec<crate::inbox::Notification>> {
    s.inbox.list(&ns, 300)
}

#[tauri::command]
pub fn inbox_unread(s: Core<'_>, ns: String) -> Result<u32> {
    s.inbox.unread(&ns)
}

/// One notification, or all of them without an `id`.
#[tauri::command]
pub fn inbox_mark(s: Core<'_>, ns: String, id: Option<i64>, read: bool) -> Result<()> {
    s.inbox.mark(&ns, id, read)
}

/// 0 minutes unmutes.
#[tauri::command]
pub fn inbox_mute(s: Core<'_>, ns: String, agent_id: String, minutes: u32) -> Result<()> {
    s.inbox.mute(&ns, &agent_id, minutes)
}

#[tauri::command]
pub fn channel_list(s: Core<'_>, ns: String) -> Result<Vec<crate::inbox::Channel>> {
    s.inbox.channels(&ns)
}

#[tauri::command]
pub fn channel_save(s: Core<'_>, ns: String, channel: crate::inbox::ChannelInput) -> Result<crate::inbox::Channel> {
    ensure_ns(&s, &ns)?;
    s.inbox.save_channel(&ns, channel)
}

#[tauri::command]
pub fn channel_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    s.inbox.delete_channel(&ns, &id)
}

#[tauri::command]
pub async fn channel_test(s: Core<'_>, ns: String, id: String) -> Result<()> {
    s.inbox.test_channel(&ns, &id).await
}

/// Memories for the Memory page (#129): all of them, narrowed by scope, agent or a search.
#[tauri::command]
pub fn memory_list(
    s: Core<'_>,
    ns: String,
    scope: Option<String>,
    agent: Option<String>,
    query: Option<String>,
) -> Result<Vec<crate::memory::Memory>> {
    ensure_ns(&s, &ns)?;
    use crate::memory::Viewer;
    let found = match query.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => crate::memory::recall(&s.db, &ns, Viewer::User, q, 50)?,
        None => crate::memory::list(&s.db, &ns, Viewer::User, None, None)?,
    };
    Ok(found
        .into_iter()
        .filter(|m| scope.as_deref().is_none_or(|sc| m.scope == sc) && agent.as_deref().is_none_or(|a| m.agent_id.as_deref() == Some(a)))
        .collect())
}

/// A memory you add, shared by every agent in the namespace.
#[tauri::command]
pub fn memory_add(s: Core<'_>, ns: String, text: String, about: Option<String>) -> Result<crate::memory::Memory> {
    ensure_ns(&s, &ns)?;
    Ok(crate::memory::remember(&s.db, &ns, None, &text, about.as_deref(), false)?.memory)
}

#[tauri::command]
pub fn memory_edit(s: Core<'_>, ns: String, id: String, text: String, about: Option<String>) -> Result<crate::memory::Memory> {
    ensure_ns(&s, &ns)?;
    crate::memory::edit(&s.db, &ns, crate::memory::Viewer::User, &id, &text, about.as_deref(), "user")
}

#[tauri::command]
pub fn memory_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::memory::forget(&s.db, &ns, crate::memory::Viewer::User, &id, "user")
}

#[tauri::command]
pub fn agent_runs(s: Core<'_>, ns: String, id: String, limit: Option<u32>) -> Result<Vec<AgentRun>> {
    ensure_ns(&s, &ns)?;
    agent::runs(&s.db, &ns, &id, limit.unwrap_or(50))
}

/// A run's transcript after event `after` (0 for all of it).
#[tauri::command]
pub fn agent_events(s: Core<'_>, ns: String, run_id: String, after: Option<i64>) -> Result<Vec<AgentEvent>> {
    ensure_ns(&s, &ns)?;
    agent::events(&s.db, &ns, &run_id, after.unwrap_or(0), 2000)
}

// ---------- Terminals ----------

/// Open a shell for `pane` in a running sandbox. Output arrives as base64 on
/// `term://data/<pane>`; `term://exit/<pane>` fires when the shell ends.
#[tauri::command]
pub async fn term_open(s: Core<'_>, ns: String, sandbox_id: String, pane: String, rows: u16, cols: u16) -> Result<()> {
    use base64::Engine;
    ensure_ns(&s, &ns)?;
    let (data_to, exit_to) = (s.events.clone(), s.events.clone());
    let (data_event, exit_event) = (format!("term://data/{pane}"), format!("term://exit/{pane}"));
    s.terminals
        .open(
            &s.db,
            &s.rt,
            &ns,
            &sandbox_id,
            &pane,
            rows,
            cols,
            move |bytes| {
                data_to.emit(&data_event, base64::engine::general_purpose::STANDARD.encode(bytes));
            },
            move || {
                exit_to.emit(&exit_event, ());
            },
        )
        .await
}

#[tauri::command]
pub async fn term_write(s: Core<'_>, ns: String, pane: String, data: String) -> Result<()> {
    s.terminals.write(&ns, &pane, data.as_bytes()).await
}

#[tauri::command]
pub async fn term_resize(s: Core<'_>, ns: String, pane: String, rows: u16, cols: u16) -> Result<()> {
    s.terminals.resize(&ns, &pane, rows, cols).await
}

#[tauri::command]
pub async fn term_close(s: Core<'_>, ns: String, pane: String) -> Result<bool> {
    Ok(s.terminals.close(&ns, &pane).await)
}

// ---------- Port forwarding ----------

#[tauri::command]
pub async fn port_forward_open(s: Core<'_>, ns: String, id: String, port: u16) -> Result<PortForward> {
    let rec = sandbox::get(&s.db, &ns, &id)?;
    if rec.status != "running" {
        return Err(KalypsoError::Invalid(format!("start {} before forwarding a port", rec.name)));
    }
    s.forwards.open(s.rt.provider(&rec.runtime)?, &ns, &id, port).await
}

#[tauri::command]
pub fn port_forward_list(s: Core<'_>, ns: String) -> Result<Vec<PortForward>> {
    ensure_ns(&s, &ns)?;
    Ok(s.forwards.list(&ns))
}

#[tauri::command]
pub fn port_forward_close(s: Core<'_>, ns: String, id: String, port: u16) -> Result<bool> {
    sandbox::get(&s.db, &ns, &id)?;
    Ok(s.forwards.close(&id, port))
}

// kalypso's plans (#89), shown in the Ask chat.

/// kalypso's plans made between `since` and `until` (UTC "YYYY-MM-DD HH:MM:SS"; "" for open ends).
#[tauri::command]
pub fn plan_list(s: Core<'_>, ns: String, since: String, until: String) -> Result<Vec<crate::task::Plan>> {
    ensure_ns(&s, &ns)?;
    let mut plans = crate::task::plans_since(&s.db, &ns, if since.is_empty() { "0000" } else { &since })?;
    if !until.is_empty() {
        plans.retain(|p| p.created_at < until);
    }
    Ok(plans)
}

/// What the agent did for one task: its brief, tool calls, what it said and how it ended.
#[tauri::command]
pub fn task_activity(s: Core<'_>, ns: String, id: String) -> Result<Vec<crate::agent::AgentEvent>> {
    ensure_ns(&s, &ns)?;
    crate::task::activity(&s.db, &ns, &id, 200)
}

#[tauri::command]
pub async fn task_retry(s: Core<'_>, ns: String, id: String) -> Result<crate::task::Task> {
    ensure_ns(&s, &ns)?;
    let t = crate::task::retry(&s.db, &ns, &id, "you")?;
    s.db.audit(Some(&ns), "user", "task.retry", &t.title)?;
    after_task_change(&s, &t).await;
    crate::task::get(&s.db, &ns, &id)
}

#[tauri::command]
pub async fn task_cancel(s: Core<'_>, ns: String, id: String) -> Result<crate::task::Task> {
    ensure_ns(&s, &ns)?;
    let before = crate::task::get(&s.db, &ns, &id)?;
    let t = crate::task::cancel(&s.db, &ns, &id, "you")?;
    if before.status == "running" {
        let _ = s.agents.stop(&ns, &t.agent_id, "task cancelled by you").await;
    }
    s.db.audit(Some(&ns), "user", "task.cancel", &t.title)?;
    s.board.changed(&ns);
    s.board.pump_waiting(&ns).await;
    Ok(t)
}

/// Pass new instructions on to a plan's steps (#90). Returns how many running and waiting steps got them.
#[tauri::command]
pub async fn plan_steer(s: Core<'_>, ns: String, id: String, text: String) -> Result<(u32, u32)> {
    ensure_ns(&s, &ns)?;
    let reached = s.board.steer(&ns, &id, &text, "you").await?;
    s.db.audit(Some(&ns), "user", "plan.steer", &id)?;
    Ok(reached)
}

/// Stop a whole plan: cancel every step that hasn't finished (#90).
#[tauri::command]
pub async fn plan_stop(s: Core<'_>, ns: String, id: String) -> Result<u32> {
    ensure_ns(&s, &ns)?;
    let n = s.board.stop_plan(&ns, &id, "you").await?;
    s.db.audit(Some(&ns), "user", "plan.stop", &id)?;
    Ok(n)
}

// The Board (#20). Every change wakes the agent the task belongs to, so queued work starts.

#[tauri::command]
pub fn task_list(s: Core<'_>, ns: String) -> Result<Vec<crate::task::Task>> {
    ensure_ns(&s, &ns)?;
    crate::task::list(&s.db, &ns)
}

async fn after_task_change(s: &AppState, t: &crate::task::Task) {
    s.board.changed(&t.ns);
    s.board.pump(&t.ns, &t.agent_id).await;
}

#[tauri::command]
pub async fn task_create(s: Core<'_>, ns: String, task: crate::task::NewTask) -> Result<crate::task::Task> {
    ensure_ns(&s, &ns)?;
    crate::ops::task_create(&s.db, &s.board, &ns, task).await
}

#[tauri::command]
pub async fn task_update(s: Core<'_>, ns: String, id: String, patch: crate::task::TaskPatch) -> Result<crate::task::Task> {
    ensure_ns(&s, &ns)?;
    let t = crate::task::update(&s.db, &ns, &id, patch)?;
    after_task_change(&s, &t).await;
    crate::task::get(&s.db, &ns, &id)
}

#[tauri::command]
pub async fn task_move(s: Core<'_>, ns: String, id: String, status: String) -> Result<crate::task::Task> {
    ensure_ns(&s, &ns)?;
    crate::ops::task_move(&s.db, &s.board, &ns, &id, &status).await
}

/// Approve a task in review, or send it back with notes.
#[tauri::command]
pub async fn task_review(s: Core<'_>, ns: String, id: String, approve: bool, note: String) -> Result<crate::task::Task> {
    ensure_ns(&s, &ns)?;
    let t = crate::task::review(&s.db, &ns, &id, approve, &note)?;
    after_task_change(&s, &t).await;
    crate::task::get(&s.db, &ns, &id)
}

#[tauri::command]
pub fn task_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::task::delete(&s.db, &ns, &id)?;
    s.board.changed(&ns);
    Ok(())
}

// Model providers: connect any AI provider and list its models.

#[tauri::command]
pub fn provider_list(s: Core<'_>, ns: String) -> Result<Vec<crate::providers::ModelProvider>> {
    ensure_ns(&s, &ns)?;
    crate::providers::list(&s.db, &s.vault, &ns)
}

#[tauri::command]
pub fn provider_save(s: Core<'_>, ns: String, provider: crate::providers::ProviderInput) -> Result<crate::providers::ModelProvider> {
    ensure_ns(&s, &ns)?;
    crate::providers::save(&s.db, &s.vault, &ns, provider)
}

#[tauri::command]
pub fn provider_remove(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::providers::remove(&s.db, &s.vault, &ns, &id)
}

/// The provider's models, which also tests its key and address.
#[tauri::command]
pub async fn provider_models(s: Core<'_>, ns: String, id: String) -> Result<Vec<String>> {
    ensure_ns(&s, &ns)?;
    let http = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| KalypsoError::Invalid(e.to_string()))?;
    crate::providers::models(&s.db, &s.vault, &http, &ns, &id).await
}

/// A file you attach in a chat: written into the agent's sandbox, which is started if needed.
/// `data` is base64. Returns the file's path in the sandbox, for the message to point at.
#[tauri::command]
pub async fn agent_attach(s: Core<'_>, ns: String, id: String, name: String, data: String) -> Result<String> {
    use base64::Engine;
    ensure_ns(&s, &ns)?;
    let a = agent::get(&s.db, &ns, &id)?;
    let sb = a.sandbox_id.ok_or_else(|| KalypsoError::Invalid(format!("{} has no sandbox to put files in; assign one first", a.name)))?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.as_bytes())
        .map_err(|_| KalypsoError::Invalid(format!("{name} could not be read")))?;
    sandbox::attach(&s.db, &s.rt, &ns, &sb, &name, &bytes).await
}

// MCP servers (#25): tools for agents.

/// Which MCP servers answer, as the running agents that have them see it (#25).
#[tauri::command]
pub fn mcp_health(s: Core<'_>, ns: String) -> Result<Vec<crate::agent::supervisor::McpHealth>> {
    ensure_ns(&s, &ns)?;
    s.agents.mcp_health(&ns)
}

#[tauri::command]
pub fn mcp_list(s: Core<'_>, ns: String) -> Result<Vec<crate::mcp::McpServer>> {
    ensure_ns(&s, &ns)?;
    crate::mcp::list(&s.db, &ns)
}

/// Add or change a server. Agents pick it up from their next start.
#[tauri::command]
pub fn mcp_save(s: Core<'_>, ns: String, server: crate::mcp::McpInput) -> Result<crate::mcp::McpServer> {
    ensure_ns(&s, &ns)?;
    crate::mcp::save(&s.db, &ns, server)
}

#[tauri::command]
pub fn mcp_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::mcp::delete(&s.db, &ns, &id)
}

/// Give one agent an MCP server, or take it away.
#[tauri::command]
pub fn mcp_assign(s: Core<'_>, ns: String, id: String, agent_id: String, on: bool) -> Result<crate::mcp::McpServer> {
    ensure_ns(&s, &ns)?;
    crate::mcp::assign(&s.db, &ns, &id, &agent_id, on)
}

// Skills (#24).

#[tauri::command]
pub fn skill_list(s: Core<'_>, ns: String) -> Result<Vec<crate::skills::Skill>> {
    ensure_ns(&s, &ns)?;
    crate::skills::list(&s.db, &ns)
}

#[tauri::command]
pub fn skill_save(s: Core<'_>, ns: String, skill: crate::skills::SkillInput) -> Result<crate::skills::Skill> {
    ensure_ns(&s, &ns)?;
    crate::skills::save(&s.db, &ns, skill)
}

#[tauri::command]
pub fn skill_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::skills::delete(&s.db, &ns, &id)
}

/// Give one agent a skill, or take it away.
#[tauri::command]
pub fn skill_assign(s: Core<'_>, ns: String, id: String, agent_id: String, on: bool) -> Result<crate::skills::Skill> {
    ensure_ns(&s, &ns)?;
    crate::skills::assign(&s.db, &ns, &id, &agent_id, on)
}

/// Give one agent a prompt (persona or instruction), or take it away.
#[tauri::command]
pub fn prompt_assign(s: Core<'_>, ns: String, id: String, agent_id: String, on: bool) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::prompts::assign(&s.db, &ns, &id, &agent_id, on)
}

/// Start an agent's conversation afresh (a stuck or long history); earlier runs stay readable.
#[tauri::command]
pub async fn agent_new_conversation(s: Core<'_>, ns: String, id: String) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    agent::new_conversation(&s.db, &s.rt, &s.agents, &ns, &id).await
}

/// The agent's current session (#128): how long it is, and how full the model's context was.
#[tauri::command]
pub fn agent_session(s: Core<'_>, ns: String, id: String) -> Result<Option<agent::session::AgentSession>> {
    ensure_ns(&s, &ns)?;
    agent::session::info(&s.db, &ns, &id)
}

/// Start an agent on a new session that carries on from another agent's conversation.
#[tauri::command]
pub async fn agent_continue_from(s: Core<'_>, ns: String, id: String, from: String) -> Result<AgentRecord> {
    ensure_ns(&s, &ns)?;
    agent::continue_from(&s.db, &s.rt, &s.agents, &ns, &id, &from).await
}

// ---------- kalypso's changes (#146) ----------

/// What kalypso changed with `kx` since `since` (UTC; "" for all), oldest first.
#[tauri::command]
pub fn kx_changes(s: Core<'_>, ns: String, since: String) -> Result<Vec<crate::kx_changes::KxChange>> {
    ensure_ns(&s, &ns)?;
    crate::kx_changes::list(&s.db, &ns, &since)
}

/// Undo one of kalypso's changes, as the user.
#[tauri::command]
pub async fn kx_undo(s: Core<'_>, ns: String, id: String) -> Result<crate::kx_changes::KxChange> {
    ensure_ns(&s, &ns)?;
    let cx = crate::kx_changes::Ctx { db: &s.db, vault: &s.vault, rt: &s.rt, sup: &s.agents, board: &s.board };
    crate::kx_changes::undo(&cx, &ns, &id).await
}

// ---------- Monitoring (#21) ----------

/// `keys` over the last `minutes` minutes, in `points` buckets; the live minute follows on `metrics://tick`.
#[tauri::command]
pub fn metrics_query(s: Core<'_>, ns: String, keys: Vec<String>, minutes: i64, points: usize) -> Result<crate::metrics::MetricsRange> {
    ensure_ns(&s, &ns)?;
    crate::metrics::query(&s.db, &ns, &keys, minutes, points)
}

// ---------- Tool output cleanup (#131) ----------

/// The namespace's cleanup rules (which are off) and the tokens each saved over `days` days.
#[tauri::command]
pub fn cleanup_report(s: Core<'_>, ns: String, days: u32) -> Result<crate::gateway::cleanup::CleanupReport> {
    ensure_ns(&s, &ns)?;
    crate::gateway::cleanup::report(&s.db, &ns, days.clamp(1, 90))
}

/// Turn cleanup rules off (or back on) for a namespace.
#[tauri::command]
pub fn cleanup_set(s: Core<'_>, ns: String, off: Vec<String>) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::gateway::cleanup::set_settings(&s.db, &ns, &crate::gateway::cleanup::CleanupSettings { off })?;
    s.db.audit(Some(&ns), "user", "cleanup.set", "tool output cleanup rules")
}

// ---------- Links (#23) ----------

#[tauri::command]
pub fn connection_list(s: Core<'_>, ns: String) -> Result<Vec<crate::links::Link>> {
    ensure_ns(&s, &ns)?;
    crate::links::list(&s.db, &ns)
}

/// A new link, checked once right away.
#[tauri::command]
pub async fn connection_create(s: Core<'_>, ns: String, link: crate::links::NewLink) -> Result<crate::links::Link> {
    ensure_ns(&s, &ns)?;
    let l = crate::links::create(&s.db, &ns, link)?;
    let c = crate::links::check(&s.db, &l).await;
    crate::links::record(&s.db, &l, &c)?;
    crate::links::get(&s.db, &ns, &l.id)
}

/// Check a link now: reachability and round-trip time.
#[tauri::command]
pub async fn connection_test(s: Core<'_>, ns: String, id: String) -> Result<crate::links::Link> {
    ensure_ns(&s, &ns)?;
    let l = crate::links::get(&s.db, &ns, &id)?;
    let c = crate::links::check(&s.db, &l).await;
    crate::links::record(&s.db, &l, &c)?;
    crate::links::get(&s.db, &ns, &id)
}

#[tauri::command]
pub fn connection_delete(s: Core<'_>, ns: String, id: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::links::delete(&s.db, &ns, &id)
}

// ---------- Changes (#29) ----------

/// Followed repositories, the last `days` days of commits, pull requests and a year of contributions.
#[tauri::command]
pub fn changes_overview(s: Core<'_>, ns: String, days: u32) -> Result<crate::changes::Changes> {
    ensure_ns(&s, &ns)?;
    crate::changes::overview(&s.db, &ns, days.clamp(1, 365))
}

/// Follow a repository with one of the namespace's GitHub or GitLab accounts, and read it now.
#[tauri::command]
pub async fn changes_follow(s: Core<'_>, ns: String, repo: String, account_id: String) -> Result<crate::changes::Changes> {
    ensure_ns(&s, &ns)?;
    crate::changes::follow(&s.db, &ns, &repo, &account_id)?;
    crate::changes::sync_ns(&s.db, &s.vault, &s.github, &s.gitlab, &ns).await;
    crate::changes::overview(&s.db, &ns, 14)
}

#[tauri::command]
pub fn changes_unfollow(s: Core<'_>, ns: String, repo: String) -> Result<()> {
    ensure_ns(&s, &ns)?;
    crate::changes::unfollow(&s.db, &ns, &repo)
}

/// Read every followed repository from GitHub and GitLab now.
#[tauri::command]
pub async fn changes_sync(s: Core<'_>, ns: String) -> Result<crate::changes::Changes> {
    ensure_ns(&s, &ns)?;
    crate::changes::sync_ns(&s.db, &s.vault, &s.github, &s.gitlab, &ns).await;
    crate::changes::overview(&s.db, &ns, 14)
}

/// A commit's files and diffs, fetched when it is opened.
#[tauri::command]
pub async fn changes_commit_files(s: Core<'_>, ns: String, repo: String, sha: String) -> Result<Vec<crate::changes::ChangedFile>> {
    ensure_ns(&s, &ns)?;
    crate::changes::commit_files(&s.db, &s.vault, &s.github, &s.gitlab, &ns, &repo, &sha).await
}

/// Memories as a network for the Memory page's graph (#129).
#[tauri::command]
pub fn memory_graph(s: Core<'_>, ns: String) -> Result<crate::memory::MemoryGraph> {
    ensure_ns(&s, &ns)?;
    crate::memory::graph(&s.db, &ns)
}
