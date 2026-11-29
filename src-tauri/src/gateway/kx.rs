//! `kx` (#146): kalypso's one command for managing KALYPSO, for the namespace's master agent
//! only (`agents::caller`), on the sandbox socket and relay port.
//!
//! - `GET  /_kalypso/kx`            what kalypso can do, and which actions wait for the user's yes
//! - `POST /_kalypso/kx/{action}`   run one action (`sandbox.create`, `secret.grant`, …) with its
//!   arguments as a JSON object
//!
//! Crew and plans keep their own routes (`agents`, `tasks`); `kx agent …` and `kx plan …` use them.
//!
//! Every action calls the same functions the app's commands call (`ipc`, `ops`), so the checks
//! are the same and there is no second path. Each runs in [`crate::store::acting_as`], so the
//! audit log names kalypso for every change, and each change is also recorded as `kx.<action>`.
//! Anything that gives agents more reach (a secret, network access, a higher or removed
//! budget, a looser or deleted rule, a new MCP server, deleting an agent or sandbox) waits for
//! the user's approval through the policy Approvals broker, which shows it in Ask. A refusal
//! comes back as a 403 with the reason. Secrets are listed by name and scope: no value is ever
//! returned.

// Handlers answer with an HTTP response as their error, as in the other gateway routes.
#![allow(clippy::result_large_err)]

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};

use super::agents::{caller, error, fail};
use super::Gateway;
use crate::agent::supervisor::Supervisor;
use crate::agent::{self, AgentPatch, AgentRecord};
use crate::policy::{self, Answer, ApprovalRequest, Policy, Spec};
use crate::sandbox::{self, NewSandbox, SandboxRecord};
use crate::vault::SecretMeta;
use crate::{budget, mcp, ops, providers, skills, task};

/// The policy id approvals for kalypso's changes carry, so the app can tell them apart.
pub const POLICY_ID: &str = "kx";
const POLICY_NAME: &str = "Changes that give agents more reach";
const POLICY_RULE: &str = "kalypso asks before it grants a secret, opens network access, raises or removes a budget, loosens or deletes a rule, gives an agent an MCP server, or deletes an agent or sandbox.";
/// The policy id of kalypso asking the user to add a secret: the app shows a field for the value,
/// which goes straight to the vault, in place of Approve.
pub const SECRET_POLICY_ID: &str = "kx.secret";
/// The most sandboxes a namespace may have for kalypso to create another.
pub const MAX_SANDBOXES: usize = 16;

/// When an action waits for the user.
#[derive(Clone, Copy)]
enum Asks {
    Never,
    Always,
    When(&'static str),
}

/// One thing kalypso can do: how it calls it, what it does, and when it asks first.
struct Action(&'static str, &'static str, Asks);

const ACTIONS: &[Action] = &[
    Action("kx agent list", "the crew: every agent but you, and what each is doing", Asks::Never),
    Action(
        "kx agent create NAME --role ROLE [--model M] [--effort E] [--repo R] [--task T]",
        "a new agent in its own sandbox",
        Asks::Never,
    ),
    Action(
        "kx agent edit NAME [--name N] [--role R] [--model M] [--effort E] [--sandbox S] [--task T] [--max-turns N]",
        "change an agent (applies from its next start)",
        Asks::When("moving it into a sandbox with internet access"),
    ),
    Action("kx agent send|wait|log|start|stop NAME", "work with one agent and read its transcript", Asks::Never),
    Action("kx agent delete NAME", "remove an agent", Asks::Always),
    Action("kx plan …", "plans: work the user follows on the Board (see kx help)", Asks::Never),
    Action("kx sandbox list", "sandboxes, their state, network and agents", Asks::Never),
    Action(
        "kx sandbox create NAME [--network isolated|namespace|internet] [--image I] [--cpu N] [--mem MB]",
        "a new sandbox (created stopped)",
        Asks::When("its network is internet"),
    ),
    Action("kx sandbox start|stop NAME", "start or stop a sandbox and its agents", Asks::Never),
    Action("kx sandbox delete NAME", "remove a sandbox and its files", Asks::Always),
    Action("kx rule list", "the rules every tool call is checked against", Asks::Never),
    Action(
        "kx rule add NAME --rule TEXT [--category C] [--enforcement block|approve|warn] [--spec JSON]",
        "a new rule",
        Asks::When("it lets secret requests run without asking"),
    ),
    Action(
        "kx rule edit RULE [--name N] [--rule TEXT] [--enforcement E] [--enabled true|false] [--spec JSON]",
        "change a rule",
        Asks::When("it loosens the rule: weaker enforcement, turned off, or new text or checks"),
    ),
    Action("kx rule delete RULE", "remove a rule", Asks::Always),
    Action("kx budget show", "the monthly limit, caps, spend and what is paused", Asks::Never),
    Action("kx budget limit USD", "set the namespace's monthly limit (0 removes it)", Asks::When("it raises or removes the limit")),
    Action(
        "kx budget cap USD [--agent A | --sandbox S] [--period day|month|run] [--action pause|alert|downgrade] [--to MODEL]",
        "add a cap",
        Asks::Never,
    ),
    Action("kx budget uncap CAP_ID", "remove a cap", Asks::Always),
    Action("kx secret list", "secret names, scopes and which agents have them; never values", Asks::Never),
    Action(
        "kx secret request NAME [--scope agent|on-request|namespace] [--why TEXT]",
        "ask the user to add a secret: they type the value in the chat and it goes straight to the vault; you never see it",
        Asks::Always,
    ),
    Action("kx secret grant NAME AGENT", "give an agent a secret for chosen agents", Asks::Always),
    Action("kx secret revoke NAME AGENT", "take it away again", Asks::Never),
    Action("kx provider list", "AI providers and whether each is connected", Asks::Never),
    Action("kx provider models PROVIDER", "a connected provider's models", Asks::Never),
    Action("kx skill list", "skills and who has them", Asks::Never),
    Action("kx skill assign|unassign SKILL AGENT", "give an agent a skill, or take it away", Asks::Never),
    Action("kx mcp list", "MCP servers and who has them", Asks::Never),
    Action("kx mcp assign|unassign SERVER AGENT", "give an agent an MCP server, or take it away", Asks::When("assigning")),
    Action("kx board list", "tasks on the Board", Asks::Never),
    Action("kx board create AGENT TITLE [--brief B] [--priority low|normal|high]", "a task for one agent", Asks::Never),
    Action("kx board move TASK_ID queued|review|done|failed", "move a task", Asks::Never),
];

/// `GET /_kalypso/kx`: what kalypso can do here, and what waits for the user.
pub async fn actions(State(gw): State<Arc<Gateway>>, headers: HeaderMap) -> Response {
    if let Err(r) = caller(&gw, &headers) {
        return r;
    }
    let list: Vec<Value> = ACTIONS
        .iter()
        .map(|Action(cmd, does, asks)| {
            let approval = match asks {
                Asks::Never => "no".to_string(),
                Asks::Always => "yes".to_string(),
                Asks::When(w) => format!("when {w}"),
            };
            json!({ "command": cmd, "does": does, "approval": approval })
        })
        .collect();
    Json(list).into_response()
}

/// `POST /_kalypso/kx/{action}`.
pub async fn run(State(gw): State<Arc<Gateway>>, headers: HeaderMap, Path(action): Path<String>, body: axum::body::Bytes) -> Response {
    let (me, sup) = match caller(&gw, &headers) {
        Ok(c) => c,
        Err(r) => return r,
    };
    if let Err(r) = allowed(&gw, &me.ns, &action) {
        return r;
    }
    let actor = me.name.clone();
    let cx = Kx { gw, me, sup };
    match crate::store::acting_as(&actor, dispatch(&cx, &action, &body)).await {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

type Out = std::result::Result<Value, Response>;

/// Actions that only look.
fn reads(action: &str) -> bool {
    action.ends_with(".list") || action.ends_with(".show") || action == "provider.models"
}

/// The user's switch for kalypso's management (Chat settings): "full", "read" or "off".
#[allow(clippy::result_large_err)]
fn allowed(gw: &Gateway, ns: &str, action: &str) -> std::result::Result<(), Response> {
    let manage = crate::prompts::chat_settings(&gw.db, ns).map(|s| s.manage).unwrap_or_else(|_| "full".into());
    match manage.as_str() {
        "off" => Err(fail(
            StatusCode::FORBIDDEN,
            "The user turned off your management of KALYPSO (Chat settings). Tell them what they'd change, and on which page.",
        )),
        "read" if !reads(action) => Err(fail(
            StatusCode::FORBIDDEN,
            "The user made your management of KALYPSO read-only (Chat settings): you can look, not change. Tell them what they'd change, and on which page.",
        )),
        _ => Ok(()),
    }
}

async fn dispatch(cx: &Kx, action: &str, body: &[u8]) -> Out {
    match action {
        "agent.edit" => agent_edit(cx, args(body)?).await,
        "sandbox.list" => sandbox_list(cx),
        "sandbox.create" => sandbox_create(cx, args(body)?).await,
        "sandbox.start" => sandbox_start(cx, args(body)?).await,
        "sandbox.stop" => sandbox_stop(cx, args(body)?).await,
        "sandbox.delete" => sandbox_delete(cx, args(body)?).await,
        "rule.list" => rule_list(cx),
        "rule.add" => rule_add(cx, args(body)?).await,
        "rule.edit" => rule_edit(cx, args(body)?).await,
        "rule.delete" => rule_delete(cx, args(body)?).await,
        "budget.show" => budget_show(cx),
        "budget.limit" => budget_limit(cx, args(body)?).await,
        "budget.cap" => budget_cap(cx, args(body)?),
        "budget.uncap" => budget_uncap(cx, args(body)?).await,
        "secret.list" => secret_list(cx),
        "secret.request" => secret_request(cx, args(body)?).await,
        "secret.grant" => secret_grant(cx, args(body)?, true).await,
        "secret.revoke" => secret_grant(cx, args(body)?, false).await,
        "provider.list" => provider_list(cx),
        "provider.models" => provider_models(cx, args(body)?).await,
        "skill.list" => skill_list(cx),
        "skill.assign" => skill_assign(cx, args(body)?),
        "mcp.list" => mcp_list(cx),
        "mcp.assign" => mcp_assign(cx, args(body)?).await,
        "board.list" => board_list(cx),
        "board.create" => board_create(cx, args(body)?).await,
        "board.move" => board_move(cx, args(body)?).await,
        other => Err(fail(StatusCode::NOT_FOUND, format!("kx has no action {other}. See what it can do with: kx actions"))),
    }
}

#[allow(clippy::result_large_err)]
fn args<T: DeserializeOwned>(body: &[u8]) -> std::result::Result<T, Response> {
    let body = if body.iter().all(u8::is_ascii_whitespace) { b"{}".as_slice() } else { body };
    serde_json::from_slice(body).map_err(|e| fail(StatusCode::BAD_REQUEST, format!("bad arguments: {e}")))
}

struct Kx {
    gw: Arc<Gateway>,
    me: AgentRecord,
    sup: Arc<Supervisor>,
}

#[allow(clippy::result_large_err)]
impl Kx {
    fn ns(&self) -> &str {
        &self.me.ns
    }

    /// One `kx.<action>` audit entry under kalypso's name.
    fn audit(&self, action: &str, target: &str) {
        let _ = self.gw.db.audit(Some(self.ns()), &self.me.name, &format!("kx.{action}"), target);
    }

    fn rt(&self) -> std::result::Result<crate::sandbox::Runtime, Response> {
        self.gw.runtime().ok_or_else(|| fail(StatusCode::SERVICE_UNAVAILABLE, "no container engine is connected"))
    }

    fn board(&self) -> std::result::Result<Arc<task::Board>, Response> {
        self.gw.board.get().cloned().ok_or_else(|| fail(StatusCode::SERVICE_UNAVAILABLE, "KALYPSO is still starting"))
    }

    async fn ask(&self, what: &str, why: &str) -> std::result::Result<(), Response> {
        ask(&self.gw, &self.me, what, why).await
    }

    async fn ask_as(&self, policy_id: &str, what: &str, why: &str) -> std::result::Result<(), Response> {
        ask_as(&self.gw, &self.me, policy_id, what, why).await
    }

    fn agents(&self) -> std::result::Result<Vec<AgentRecord>, Response> {
        agent::list(&self.gw.db, self.ns()).map_err(error)
    }

    /// One of the namespace's agents by name, never kalypso itself.
    fn agent(&self, name: &str) -> std::result::Result<AgentRecord, Response> {
        self.agents()?
            .into_iter()
            .find(|a| a.name == name.trim() && !a.master)
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no agent called {name}. See them with: kx agent list")))
    }

    fn names(&self, ids: &[String]) -> Vec<String> {
        let all = self.agents().unwrap_or_default();
        ids.iter().filter_map(|id| all.iter().find(|a| &a.id == id).map(|a| a.name.clone())).collect()
    }

    /// A sandbox by name (or id).
    fn sandbox(&self, name: &str) -> std::result::Result<SandboxRecord, Response> {
        sandbox::list(&self.gw.db, self.ns())
            .map_err(error)?
            .into_iter()
            .find(|s| s.name == name.trim() || s.id == name.trim())
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no sandbox called {name}. See them with: kx sandbox list")))
    }

    /// kalypso's own sandbox: it can't be stopped, deleted or shared from here.
    fn is_mine(&self, sb: &SandboxRecord) -> bool {
        self.me.sandbox_id.as_deref() == Some(sb.id.as_str())
    }

    fn secret(&self, name: &str) -> std::result::Result<SecretMeta, Response> {
        self.gw
            .vault
            .list(&self.gw.db, self.ns())
            .map_err(error)?
            .into_iter()
            .find(|s| s.key == name.trim())
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no secret called {name}. See them with: kx secret list")))
    }

    /// A rule of this namespace by id or name. Rules for every namespace are the user's to change.
    fn rule(&self, which: &str) -> std::result::Result<Policy, Response> {
        let which = which.trim();
        let all = policy::list(&self.gw.db, self.ns()).map_err(error)?;
        let p = all
            .iter()
            .find(|p| p.id == which)
            .or_else(|| all.iter().find(|p| p.name.eq_ignore_ascii_case(which)))
            .cloned()
            .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no rule called {which}. See them with: kx rule list")))?;
        if p.ns == "*" {
            return Err(fail(
                StatusCode::FORBIDDEN,
                format!("\"{}\" applies in every namespace; only the user changes it, in Rules", p.name),
            ));
        }
        Ok(p)
    }
}

/// Wait for the user's yes to `what`, asked by `me` (the master agent) in Ask and the app-wide
/// prompt. A no, or no answer in time, is a 403 with the reason; both are logged and audited.
pub(super) async fn ask(gw: &Gateway, me: &AgentRecord, what: &str, why: &str) -> std::result::Result<(), Response> {
    ask_as(gw, me, POLICY_ID, what, why).await
}

async fn ask_as(gw: &Gateway, me: &AgentRecord, policy_id: &str, what: &str, why: &str) -> std::result::Result<(), Response> {
    let ns = me.ns.clone();
    let synthetic = Policy {
        id: policy_id.into(),
        ns: ns.clone(),
        name: POLICY_NAME.into(),
        rule: POLICY_RULE.into(),
        category: "custom".into(),
        enforcement: "approve".into(),
        applies_to: None,
        enabled: true,
        spec: Spec::Text,
    };
    let log = |outcome: &str| {
        let _ = policy::log(&gw.db, &ns, &synthetic, &me.name, what, outcome);
        let _ = gw.policy_log.send(ns.clone());
    };
    let refused = |msg: String| {
        log("denied");
        let _ = gw.db.audit(Some(&ns), &me.name, "kx.denied", what);
        Err(fail(StatusCode::FORBIDDEN, msg))
    };
    log("asked");
    let req = ApprovalRequest {
        id: crate::vault::new_id("ap"),
        ns: ns.clone(),
        policy_id: policy_id.into(),
        policy: POLICY_NAME.into(),
        rule: POLICY_RULE.into(),
        reason: why.into(),
        source: me.name.clone(),
        action: what.into(),
    };
    // Each change is asked for on its own: "don't ask again" doesn't carry over.
    match gw.approvals.ask(req, gw.approval_wait()).await {
        Answer::Approved { .. } => {
            log("approved");
            Ok(())
        }
        Answer::Denied => refused(format!(
            "The user said no to: {what}. Nothing was changed. Don't try another way; tell them, or ask what they want instead."
        )),
        Answer::TimedOut => refused(format!("The user didn't answer in time, so this wasn't done: {what}. Ask them again later.")),
    }
}

// ---------- Crew ----------

#[derive(Deserialize)]
struct AgentEdit {
    name: String,
    #[serde(default)]
    rename: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    sandbox: Option<String>,
    /// The task it starts on (its first message).
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    max_turns: Option<u32>,
}

fn agent_view(a: &AgentRecord, sandboxes: &[SandboxRecord]) -> Value {
    let sb = sandboxes.iter().find(|s| Some(&s.id) == a.sandbox_id.as_ref());
    json!({
        "name": a.name, "role": a.role, "model": a.model, "effort": a.effort, "status": a.status, "reason": a.status_reason,
        "sandbox": sb.map(|s| s.name.clone()), "network": sb.map(|s| s.network.clone()), "max_turns": a.max_turns, "repo": a.repo,
    })
}

async fn agent_edit(cx: &Kx, req: AgentEdit) -> Out {
    let a = cx.agent(&req.name)?;
    let rt = cx.rt()?;
    let mut patch = AgentPatch {
        name: req.rename,
        role: req.role,
        model: req.model,
        effort: req.effort,
        command: req.task,
        max_turns: req.max_turns,
        ..Default::default()
    };
    if let Some(name) = &req.sandbox {
        let sb = cx.sandbox(name)?;
        if cx.is_mine(&sb) {
            return Err(fail(StatusCode::FORBIDDEN, "agents can't share your sandbox; give it its own"));
        }
        let from = a.sandbox_id.as_deref().and_then(|id| sandbox::get(&cx.gw.db, cx.ns(), id).ok());
        if sb.network == "internet" && from.as_ref().is_none_or(|f| f.network != "internet") {
            cx.ask(
                &format!("move agent {} into sandbox {} (internet access)", a.name, sb.name),
                &format!("{} would reach hosts outside KALYPSO, through the egress proxy and your host rules", a.name),
            )
            .await?;
        }
        patch.sandbox_id = Some(sb.id);
    }
    let updated = ops::agent_update(&cx.gw.db, &cx.gw.vault, &rt, cx.ns(), &a.id, patch).await.map_err(error)?;
    cx.audit("agent.edit", &updated.name);
    cx.sup.announce(cx.ns(), &updated.id);
    let sandboxes = sandbox::list(&cx.gw.db, cx.ns()).unwrap_or_default();
    Ok(agent_view(&updated, &sandboxes))
}

// ---------- Sandboxes ----------

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct SandboxNew {
    name: String,
    #[serde(default)]
    network: Option<String>,
    #[serde(default)]
    image: Option<String>,
    #[serde(default)]
    cpu: Option<f64>,
    #[serde(default)]
    mem_mb: Option<i64>,
}

fn sandbox_view(s: &SandboxRecord, agents: &[AgentRecord]) -> Value {
    let inside: Vec<&str> = agents.iter().filter(|a| a.sandbox_id.as_deref() == Some(s.id.as_str())).map(|a| a.name.as_str()).collect();
    json!({ "name": s.name, "status": s.status, "network": s.network, "image": s.image, "cpu": s.cpu, "mem_mb": s.mem_mb, "agents": inside })
}

fn sandbox_list(cx: &Kx) -> Out {
    let agents = cx.agents()?;
    let all = sandbox::list(&cx.gw.db, cx.ns()).map_err(error)?;
    Ok(json!(all.iter().map(|s| sandbox_view(s, &agents)).collect::<Vec<_>>()))
}

async fn sandbox_create(cx: &Kx, req: SandboxNew) -> Out {
    let spec = NewSandbox {
        name: req.name.trim().to_string(),
        image: req.image.filter(|i| !i.trim().is_empty()).unwrap_or_else(|| agent::runtime::RUNNER_IMAGE.into()),
        cpu: req.cpu.unwrap_or(2.0),
        mem_mb: req.mem_mb.unwrap_or(2048),
        network: req.network.unwrap_or_else(|| "namespace".into()),
        provider: None,
    };
    sandbox::validate(&spec).map_err(error)?;
    let existing = sandbox::list(&cx.gw.db, cx.ns()).map_err(error)?;
    if existing.len() >= MAX_SANDBOXES {
        return Err(fail(
            StatusCode::CONFLICT,
            format!(
                "this namespace already has {} sandboxes, the most kalypso may create. Reuse one, or ask the user to delete one.",
                existing.len()
            ),
        ));
    }
    let rt = cx.rt()?;
    if spec.network == "internet" {
        cx.ask(
            &format!("create sandbox {} with internet access", spec.name),
            "agents in it can reach hosts outside KALYPSO, through the egress proxy and your host rules",
        )
        .await?;
    }
    let sb = sandbox::create(&cx.gw.db, &rt, cx.ns(), spec).await.map_err(error)?;
    cx.audit("sandbox.create", &format!("{} ({})", sb.name, sb.network));
    Ok(sandbox_view(&sb, &[]))
}

async fn sandbox_start(cx: &Kx, req: Named) -> Out {
    let sb = cx.sandbox(&req.name)?;
    let rt = cx.rt()?;
    let rec = ops::sandbox_start(&cx.gw.db, &cx.gw.vault, &rt, cx.ns(), &sb.id).await.map_err(error)?;
    cx.audit("sandbox.start", &rec.name);
    Ok(sandbox_view(&rec, &cx.agents()?))
}

async fn sandbox_stop(cx: &Kx, req: Named) -> Out {
    let sb = cx.sandbox(&req.name)?;
    if cx.is_mine(&sb) {
        return Err(fail(StatusCode::FORBIDDEN, "that is your own sandbox; you can't stop it"));
    }
    let rt = cx.rt()?;
    let rec = ops::sandbox_stop(&cx.gw.db, &rt, &cx.sup, cx.ns(), &sb.id).await.map_err(error)?;
    cx.gw.sandbox_gone(cx.ns(), &sb.id);
    cx.audit("sandbox.stop", &rec.name);
    Ok(sandbox_view(&rec, &cx.agents()?))
}

async fn sandbox_delete(cx: &Kx, req: Named) -> Out {
    let sb = cx.sandbox(&req.name)?;
    if cx.is_mine(&sb) {
        return Err(fail(StatusCode::FORBIDDEN, "that is your own sandbox; you can't delete it"));
    }
    let rt = cx.rt()?;
    let inside: Vec<String> =
        cx.agents()?.into_iter().filter(|a| a.sandbox_id.as_deref() == Some(sb.id.as_str())).map(|a| a.name).collect();
    let why = if inside.is_empty() {
        "its files are lost".to_string()
    } else {
        format!("its files are lost, and {} stop and are left without a sandbox", inside.join(", "))
    };
    cx.ask(&format!("delete sandbox {}", sb.name), &why).await?;
    ops::sandbox_delete(&cx.gw.db, &rt, &cx.sup, cx.ns(), &sb.id).await.map_err(error)?;
    cx.gw.sandbox_gone(cx.ns(), &sb.id);
    cx.audit("sandbox.delete", &sb.name);
    Ok(json!({ "deleted": sb.name }))
}

// ---------- Rules ----------

fn spec_kind(spec: &Spec) -> &'static str {
    match spec {
        Spec::Command { .. } => "command",
        Spec::Path { .. } => "path",
        Spec::Host { .. } => "host",
        Spec::Secrets => "secrets",
        Spec::Cost { .. } => "cost",
        Spec::Text => "text",
        Spec::SecretRequest { .. } => "secret_request",
    }
}

fn rule_view(p: &Policy) -> Value {
    json!({
        "id": p.id, "name": p.name, "rule": p.rule, "category": p.category, "enforcement": p.enforcement,
        "enabled": p.enabled, "kind": spec_kind(&p.spec), "spec": p.spec, "applies_to": p.applies_to,
        "everywhere": p.ns == "*",
    })
}

fn rule_list(cx: &Kx) -> Out {
    let all = policy::list(&cx.gw.db, cx.ns()).map_err(error)?;
    Ok(json!(all.iter().map(rule_view).collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct RuleNew {
    name: String,
    rule: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    enforcement: Option<String>,
    #[serde(default)]
    spec: Option<Spec>,
    #[serde(default)]
    applies_to: Option<Vec<String>>,
}

/// A rule with `warn` on secret requests lets them run without asking: that loosens.
fn lets_secrets_through(spec: &Spec, enforcement: &str) -> bool {
    matches!(spec, Spec::SecretRequest { .. }) && enforcement == "warn"
}

async fn rule_add(cx: &Kx, req: RuleNew) -> Out {
    let new = policy::NewPolicy {
        name: req.name,
        rule: req.rule,
        category: req.category.unwrap_or_else(|| "custom".into()),
        enforcement: req.enforcement.unwrap_or_else(|| "block".into()),
        applies_to: req.applies_to,
        spec: req.spec.unwrap_or(Spec::Text),
        // kalypso works in its own namespace only.
        everywhere: None,
    };
    policy::validate_spec(&new.spec).map_err(error)?;
    if lets_secrets_through(&new.spec, &new.enforcement) {
        cx.ask(
            &format!("add rule \"{}\": secret requests run without asking", new.name.trim()),
            "agents get on-request secrets without your yes",
        )
        .await?;
    }
    let p = policy::create(&cx.gw.db, cx.ns(), new).map_err(error)?;
    cx.audit("rule.add", &p.name);
    Ok(rule_view(&p))
}

#[derive(Deserialize)]
struct RuleEdit {
    /// The rule's id or name.
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    rule: Option<String>,
    #[serde(default)]
    enforcement: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    spec: Option<Spec>,
}

/// What in `req` would loosen `p`, if anything. Only stricter enforcement, turning it on and a
/// new name go ahead without asking; new text or checks may let more through, so they ask.
fn loosens(p: &Policy, req: &RuleEdit) -> Vec<String> {
    let mut why = Vec::new();
    if let Some(e) = &req.enforcement {
        if policy::rank(e) > policy::rank(&p.enforcement) {
            why.push(format!("enforcement {} to {e}", p.enforcement));
        }
    }
    if req.enabled == Some(false) && p.enabled {
        why.push("turned off".into());
    }
    if req.rule.as_deref().is_some_and(|r| r.trim() != p.rule) {
        why.push("new rule text".into());
    }
    if req.spec.as_ref().is_some_and(|s| s != &p.spec) {
        why.push("new checks".into());
    }
    let (spec, enforcement) = (req.spec.as_ref().unwrap_or(&p.spec), req.enforcement.as_deref().unwrap_or(&p.enforcement));
    if lets_secrets_through(spec, enforcement) && !lets_secrets_through(&p.spec, &p.enforcement) {
        why.push("secret requests run without asking".into());
    }
    why
}

async fn rule_edit(cx: &Kx, req: RuleEdit) -> Out {
    let p = cx.rule(&req.id)?;
    if let Some(spec) = &req.spec {
        policy::validate_spec(spec).map_err(error)?;
    }
    let why = loosens(&p, &req);
    if !why.is_empty() {
        cx.ask(&format!("loosen rule \"{}\": {}", p.name, why.join(", ")), "agents may be able to do what the rule stops now").await?;
    }
    let patch = policy::PolicyPatch { name: req.name, rule: req.rule, enforcement: req.enforcement, enabled: req.enabled, spec: req.spec };
    let updated = policy::update(&cx.gw.db, cx.ns(), &p.id, patch).map_err(error)?;
    cx.audit("rule.edit", &updated.name);
    Ok(rule_view(&updated))
}

#[derive(Deserialize)]
struct RuleRef {
    id: String,
}

async fn rule_delete(cx: &Kx, req: RuleRef) -> Out {
    let p = cx.rule(&req.id)?;
    cx.ask(&format!("delete rule \"{}\"", p.name), &format!("it stops checking: {}", p.rule)).await?;
    policy::delete(&cx.gw.db, cx.ns(), &p.id).map_err(error)?;
    cx.audit("rule.delete", &p.name);
    Ok(json!({ "deleted": p.name }))
}

// ---------- Budgets ----------

fn micros(usd: f64) -> std::result::Result<i64, Response> {
    if !usd.is_finite() || usd < 0.0 || usd > 1e9 {
        return Err(fail(StatusCode::BAD_REQUEST, "give an amount in dollars, like 5 or 2.50"));
    }
    Ok((usd * 1e6).round() as i64)
}

fn dollars(micros: i64) -> f64 {
    (micros as f64 / 1e4).round() / 100.0
}

fn budget_show(cx: &Kx) -> Out {
    let o = budget::overview(&cx.gw.db, cx.ns()).map_err(error)?;
    let caps: Vec<Value> = o
        .rules
        .iter()
        .map(|r| {
            json!({
                "id": r.rule.id, "target": r.label, "period": r.rule.period, "cap_usd": dollars(r.rule.cap),
                "action": r.rule.action, "downgrade_to": r.rule.downgrade_to, "spent_usd": dollars(r.spent), "hit": r.hit,
            })
        })
        .collect();
    Ok(json!({
        "monthly_limit_usd": dollars(o.budget.monthly_limit), "alert_at": o.budget.alert_at, "month_spent_usd": dollars(o.month_spent),
        "caps": caps, "paused": o.blocks.iter().map(|b| b.message.clone()).collect::<Vec<_>>(),
    }))
}

#[derive(Deserialize)]
struct Limit {
    usd: f64,
}

async fn budget_limit(cx: &Kx, req: Limit) -> Out {
    let new = micros(req.usd)?;
    let old = budget::get(&cx.gw.db, cx.ns()).map_err(error)?;
    // No limit is the widest there is; adding one or lowering it goes ahead.
    let widens = old.monthly_limit > 0 && (new == 0 || new > old.monthly_limit);
    if widens {
        let what = if new == 0 {
            format!("remove the monthly limit of {}", budget::usd(old.monthly_limit))
        } else {
            format!("raise the monthly limit from {} to {}", budget::usd(old.monthly_limit), budget::usd(new))
        };
        cx.ask(&what, "agents in this namespace may spend more").await?;
    }
    let b = budget::set(&cx.gw.db, cx.ns(), new, old.alert_at).map_err(error)?;
    cx.audit("budget.limit", &budget::usd(b.monthly_limit));
    Ok(json!({ "monthly_limit_usd": dollars(b.monthly_limit), "alert_at": b.alert_at }))
}

#[derive(Deserialize)]
struct Cap {
    usd: f64,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    sandbox: Option<String>,
    #[serde(default)]
    period: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    downgrade_to: Option<String>,
}

fn budget_cap(cx: &Kx, req: Cap) -> Out {
    // A cap for an agent is a cap on its sandbox: that is where its spend is counted.
    let target = match (&req.agent, &req.sandbox) {
        (Some(_), Some(_)) => return Err(fail(StatusCode::BAD_REQUEST, "cap an agent or a sandbox, not both")),
        (Some(name), None) => {
            let a = cx.agent(name)?;
            let sb = a
                .sandbox_id
                .ok_or_else(|| fail(StatusCode::BAD_REQUEST, format!("{} has no sandbox, so it has no spend to cap", a.name)))?;
            format!("sandbox:{sb}")
        }
        (None, Some(name)) => format!("sandbox:{}", cx.sandbox(name)?.id),
        (None, None) => "namespace".into(),
    };
    let rule = budget::NewBudgetRule {
        target,
        period: req.period.unwrap_or_else(|| "day".into()),
        cap: micros(req.usd)?,
        action: req.action.unwrap_or_else(|| "pause".into()),
        downgrade_to: req.downgrade_to,
    };
    let r = budget::create_rule(&cx.gw.db, cx.ns(), rule).map_err(error)?;
    cx.audit("budget.cap", &format!("{} {} {}", r.target, r.period, budget::usd(r.cap)));
    Ok(json!({ "id": r.id, "target": r.target, "period": r.period, "cap_usd": dollars(r.cap), "action": r.action }))
}

async fn budget_uncap(cx: &Kx, req: RuleRef) -> Out {
    let rules = budget::list_rules(&cx.gw.db, cx.ns()).map_err(error)?;
    let r = rules
        .into_iter()
        .find(|r| r.id == req.id.trim())
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no cap {}. See them with: kx budget show", req.id)))?;
    cx.ask(&format!("remove the {} {} cap on {}", budget::usd(r.cap), r.period, r.target), "what it capped may spend more").await?;
    budget::delete_rule(&cx.gw.db, cx.ns(), &r.id).map_err(error)?;
    cx.audit("budget.uncap", &r.id);
    Ok(json!({ "deleted": r.id }))
}

// ---------- Secrets: names and scopes, never values ----------

fn secret_list(cx: &Kx) -> Out {
    let agents = cx.agents()?;
    let all = cx.gw.vault.list(&cx.gw.db, cx.ns()).map_err(error)?;
    Ok(json!(all
        .iter()
        .map(|s| {
            let holders: Vec<&str> = agents.iter().filter(|a| a.secrets.contains(&s.id)).map(|a| a.name.as_str()).collect();
            json!({ "name": s.key, "scope": s.scope, "updated_at": s.updated_at, "agents": holders })
        })
        .collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct SecretAsk {
    name: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    why: Option<String>,
}

/// The action text of a secret request, read back by the app to show the value field.
pub fn secret_request_action(name: &str, scope: &str) -> String {
    format!("add the secret {name} (scope: {scope})")
}

/// Ask the user to add a secret. They type the value into the card in Ask, which writes it to
/// the vault through the app; kalypso only learns that it now exists.
async fn secret_request(cx: &Kx, req: SecretAsk) -> Out {
    let name = req.name.trim().to_string();
    let scope = req.scope.unwrap_or_else(|| "agent".into());
    if !crate::vault::valid_key(&name) {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            format!("{name} isn't a valid secret name: use capitals, digits and _, like STRIPE_KEY"),
        ));
    }
    if !["agent", "on-request", "namespace"].contains(&scope.as_str()) {
        let msg = if scope == "gateway" {
            "provider keys are the user's to add: ask them to connect the provider in Settings, Models".to_string()
        } else {
            format!("scope {scope} isn't one of: agent, on-request, namespace")
        };
        return Err(fail(StatusCode::BAD_REQUEST, msg));
    }
    if cx.secret(&name).is_ok() {
        return Err(fail(StatusCode::CONFLICT, format!("{name} already exists. The user changes it in Vault.")));
    }
    let why = req.why.unwrap_or_default();
    cx.ask_as(SECRET_POLICY_ID, &secret_request_action(&name, &scope), &why).await?;
    let meta = cx.secret(&name).map_err(|_| {
        fail(StatusCode::CONFLICT, format!("The user approved but {name} isn't in the vault yet. Ask them to add it in Vault."))
    })?;
    cx.audit("secret.request", &format!("{} ({})", meta.key, meta.scope));
    Ok(json!({ "name": meta.key, "scope": meta.scope, "added": true }))
}

#[derive(Deserialize)]
struct SecretGrant {
    name: String,
    agent: String,
}

async fn secret_grant(cx: &Kx, req: SecretGrant, on: bool) -> Out {
    let s = cx.secret(&req.name)?;
    let a = cx.agent(&req.agent)?;
    if s.scope != "agent" {
        return Err(fail(
            StatusCode::BAD_REQUEST,
            format!("{} goes to {}, not to chosen agents, so it isn't granted one by one", s.key, scope_words(&s.scope)),
        ));
    }
    let has = a.secrets.contains(&s.id);
    if has == on {
        return Ok(json!({ "name": s.key, "agent": a.name, "granted": on }));
    }
    let rt = cx.rt()?;
    if on {
        cx.ask(&format!("give secret {} to {}", s.key, a.name), &format!("{} can read its value", a.name)).await?;
    }
    let mut ids: Vec<String> = a.secrets.iter().filter(|id| **id != s.id).cloned().collect();
    if on {
        ids.push(s.id.clone());
    }
    let patch = AgentPatch { secrets: Some(ids), ..Default::default() };
    ops::agent_update(&cx.gw.db, &cx.gw.vault, &rt, cx.ns(), &a.id, patch).await.map_err(error)?;
    cx.audit(if on { "secret.grant" } else { "secret.revoke" }, &format!("{} {} {}", s.key, if on { "to" } else { "from" }, a.name));
    Ok(json!({ "name": s.key, "agent": a.name, "granted": on }))
}

fn scope_words(scope: &str) -> &'static str {
    match scope {
        "namespace" => "every agent",
        "gateway" => "the model gateway",
        "on-request" => "approved commands only",
        _ => "chosen agents",
    }
}

// ---------- Providers ----------

fn provider_list(cx: &Kx) -> Out {
    let all = providers::list(&cx.gw.db, &cx.gw.vault, cx.ns()).map_err(error)?;
    Ok(json!(all
        .iter()
        .map(
            |p| json!({ "id": p.id, "name": p.name, "connected": p.connected, "local": p.local, "runtime": p.runtime, "custom": p.custom })
        )
        .collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct ProviderRef {
    id: String,
}

async fn provider_models(cx: &Kx, req: ProviderRef) -> Out {
    let models = providers::models(&cx.gw.db, &cx.gw.vault, &cx.gw.http, cx.ns(), req.id.trim()).await.map_err(error)?;
    Ok(json!(models))
}

// ---------- Skills and MCP servers ----------

#[derive(Deserialize)]
struct Assign {
    /// The skill's or server's name (or id).
    name: String,
    agent: String,
    #[serde(default = "yes")]
    on: bool,
}

fn yes() -> bool {
    true
}

fn skill_list(cx: &Kx) -> Out {
    let all = skills::list(&cx.gw.db, cx.ns()).map_err(error)?;
    Ok(json!(all
        .iter()
        .map(|s| json!({ "name": s.name, "description": s.description, "scope": s.scope, "agents": cx.names(&s.agents), "enabled": s.enabled }))
        .collect::<Vec<_>>()))
}

fn skill_assign(cx: &Kx, req: Assign) -> Out {
    let s = skills::list(&cx.gw.db, cx.ns())
        .map_err(error)?
        .into_iter()
        .find(|s| s.name == req.name.trim() || s.id == req.name.trim())
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no skill called {}. See them with: kx skill list", req.name)))?;
    let a = cx.agent(&req.agent)?;
    let s = skills::assign(&cx.gw.db, cx.ns(), &s.id, &a.id, req.on).map_err(error)?;
    cx.audit(
        if req.on { "skill.assign" } else { "skill.unassign" },
        &format!("{} {} {}", s.name, if req.on { "to" } else { "from" }, a.name),
    );
    Ok(json!({ "name": s.name, "agents": cx.names(&s.agents) }))
}

fn mcp_list(cx: &Kx) -> Out {
    let all = mcp::list(&cx.gw.db, cx.ns()).map_err(error)?;
    // Not its command, address or environment: those can hold credentials.
    Ok(json!(all
        .iter()
        .map(|s| json!({ "name": s.name, "transport": s.transport, "scope": s.scope, "agents": cx.names(&s.agents), "enabled": s.enabled }))
        .collect::<Vec<_>>()))
}

async fn mcp_assign(cx: &Kx, req: Assign) -> Out {
    let s = mcp::list(&cx.gw.db, cx.ns())
        .map_err(error)?
        .into_iter()
        .find(|s| s.name == req.name.trim() || s.id == req.name.trim())
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, format!("there is no MCP server called {}. See them with: kx mcp list", req.name)))?;
    let a = cx.agent(&req.agent)?;
    if s.scope != "chosen" {
        // The same refusal the app gives, before asking for anything.
        return mcp::assign(&cx.gw.db, cx.ns(), &s.id, &a.id, req.on).map(|_| Value::Null).map_err(error);
    }
    if req.on && !s.agents.contains(&a.id) {
        cx.ask(&format!("give MCP server {} to {}", s.name, a.name), &format!("{} gets its tools, and whatever they can reach", a.name))
            .await?;
    }
    let s = mcp::assign(&cx.gw.db, cx.ns(), &s.id, &a.id, req.on).map_err(error)?;
    cx.audit(if req.on { "mcp.assign" } else { "mcp.unassign" }, &format!("{} {} {}", s.name, if req.on { "to" } else { "from" }, a.name));
    Ok(json!({ "name": s.name, "agents": cx.names(&s.agents) }))
}

// ---------- Board ----------

fn task_view(t: &task::Task, agents: &[AgentRecord]) -> Value {
    let name = agents.iter().find(|a| a.id == t.agent_id).map(|a| a.name.clone()).unwrap_or_default();
    json!({
        "id": t.id, "title": t.title, "agent": name, "status": t.status, "priority": t.priority, "note": t.status_note,
        "created_by": t.created_by, "plan": t.plan_id,
    })
}

fn board_list(cx: &Kx) -> Out {
    let agents = cx.agents()?;
    let all = task::list(&cx.gw.db, cx.ns()).map_err(error)?;
    Ok(json!(all.iter().map(|t| task_view(t, &agents)).collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct TaskNew {
    agent: String,
    title: String,
    #[serde(default)]
    brief: Option<String>,
    #[serde(default)]
    priority: Option<String>,
}

async fn board_create(cx: &Kx, req: TaskNew) -> Out {
    let a = cx.agent(&req.agent)?;
    let board = cx.board()?;
    let new = task::NewTask {
        agent_id: a.id.clone(),
        title: req.title,
        description: req.brief,
        priority: req.priority,
        verify: None,
        max_attempts: None,
    };
    let t = ops::task_create(&cx.gw.db, &board, cx.ns(), new).await.map_err(error)?;
    cx.audit("board.create", &t.title);
    Ok(task_view(&t, &cx.agents()?))
}

#[derive(Deserialize)]
struct TaskMove {
    id: String,
    status: String,
}

async fn board_move(cx: &Kx, req: TaskMove) -> Out {
    let board = cx.board()?;
    let t = ops::task_move(&cx.gw.db, &board, cx.ns(), req.id.trim(), req.status.trim()).await.map_err(error)?;
    cx.audit("board.move", &format!("{} to {}", t.title, t.status));
    Ok(task_view(&t, &cx.agents()?))
}
