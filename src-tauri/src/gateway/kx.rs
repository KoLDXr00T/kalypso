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
use crate::kx_changes::Undo;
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
    Action("kx board review TASK_ID approve|changes [--note TEXT]", "approve a task in review, or send it back with notes", Asks::Never),
    Action("kx prompt list", "the Playbook: instructions and personas, and who has them", Asks::Never),
    Action("kx prompt create NAME --content TEXT [--kind instruction|persona] [--description D]", "add one to the Playbook", Asks::Never),
    Action("kx prompt assign|unassign PROMPT AGENT", "give an agent a Playbook entry, or take it away", Asks::Never),
    Action("kx insight spend [--days N]", "spend and tokens by model and by agent", Asks::Never),
    Action("kx insight audit [--limit N]", "the latest changes in this namespace, and who made them", Asks::Never),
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
        "board.review" => board_review(cx, args(body)?).await,
        "prompt.list" => prompt_list(cx),
        "prompt.create" => prompt_create(cx, args(body)?),
        "prompt.assign" => prompt_assign(cx, args(body)?),
        "insight.spend" => insight_spend(cx, args(body)?),
        "insight.audit" => insight_audit(cx, args(body)?),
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

    /// Audit a change and record it for Ask's change cards, with how to undo it (or why it can't be).
    fn changed(&self, action: &str, target: &str, summary: String, undo: Option<Undo>, why_not: &str) {
        self.audit(action, target);
        if let Err(e) = crate::kx_changes::record(&self.gw.db, self.ns(), action, &summary, undo, why_not) {
            tracing::warn!(error = %e, action, "could not record kalypso's change");
        }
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
        detail: what.into(),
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
    let before = Undo::agent(&a);
    let updated = ops::agent_update(&cx.gw.db, &cx.gw.vault, &rt, cx.ns(), &a.id, patch).await.map_err(error)?;
    cx.changed("agent.edit", &updated.name, format!("Changed agent {}", updated.name), Some(before), "");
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
    let what = format!("{} ({})", sb.name, sb.network);
    cx.changed("sandbox.create", &what, format!("Created sandbox {what}"), Some(Undo::DeleteSandbox { id: sb.id.clone() }), "");
    Ok(sandbox_view(&sb, &[]))
}

async fn sandbox_start(cx: &Kx, req: Named) -> Out {
    let sb = cx.sandbox(&req.name)?;
    let rt = cx.rt()?;
    let rec = ops::sandbox_start(&cx.gw.db, &cx.gw.vault, &rt, cx.ns(), &sb.id).await.map_err(error)?;
    cx.changed("sandbox.start", &rec.name, format!("Started sandbox {}", rec.name), Some(Undo::StopSandbox { id: rec.id.clone() }), "");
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
    cx.changed("sandbox.stop", &rec.name, format!("Stopped sandbox {}", rec.name), Some(Undo::StartSandbox { id: rec.id.clone() }), "");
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
    cx.changed("sandbox.delete", &sb.name, format!("Deleted sandbox {}", sb.name), None, "its files are gone");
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
    cx.changed(
        "rule.add",
        &p.name,
        format!("Added rule \"{}\" ({})", p.name, p.enforcement),
        Some(Undo::DeleteRule { id: p.id.clone() }),
        "",
    );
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
    cx.changed("rule.edit", &updated.name, format!("Changed rule \"{}\"", updated.name), Some(Undo::rule(&p)), "");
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
    cx.changed("rule.delete", &p.name, format!("Deleted rule \"{}\"", p.name), Some(Undo::recreate_rule(&p)), "");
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
    let was = if old.monthly_limit > 0 { budget::usd(old.monthly_limit) } else { "none".into() };
    let now = if b.monthly_limit > 0 { budget::usd(b.monthly_limit) } else { "none".into() };
    let undo = Undo::SetLimit { monthly_limit: old.monthly_limit, alert_at: old.alert_at };
    cx.changed("budget.limit", &budget::usd(b.monthly_limit), format!("Monthly limit {was} to {now}"), Some(undo), "");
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
    let what = format!("{} {} {}", r.target, r.period, budget::usd(r.cap));
    cx.changed(
        "budget.cap",
        &what,
        format!("Added a {} {} cap", budget::usd(r.cap), r.period),
        Some(Undo::RemoveCap { id: r.id.clone() }),
        "",
    );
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
    cx.changed("budget.uncap", &r.id, format!("Removed the {} {} cap", budget::usd(r.cap), r.period), Some(Undo::recreate_cap(&r)), "");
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
    let what = format!("{} ({})", meta.key, meta.scope);
    cx.changed("secret.request", &what, format!("You added secret {what}"), None, "you added it; remove it in Vault");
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
    let before = Undo::agent(&a);
    ops::agent_update(&cx.gw.db, &cx.gw.vault, &rt, cx.ns(), &a.id, patch).await.map_err(error)?;
    let what = format!("{} {} {}", s.key, if on { "to" } else { "from" }, a.name);
    let summary = if on { format!("Gave secret {what}") } else { format!("Took secret {what}") };
    cx.changed(if on { "secret.grant" } else { "secret.revoke" }, &what, summary, Some(before), "");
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
    let what = format!("{} {} {}", s.name, if req.on { "to" } else { "from" }, a.name);
    let undo = Undo::AssignSkill { skill_id: s.id.clone(), agent_id: a.id.clone(), on: !req.on };
    let summary = if req.on { format!("Gave skill {what}") } else { format!("Took skill {what}") };
    cx.changed(if req.on { "skill.assign" } else { "skill.unassign" }, &what, summary, Some(undo), "");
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
    let what = format!("{} {} {}", s.name, if req.on { "to" } else { "from" }, a.name);
    let undo = Undo::AssignMcp { server_id: s.id.clone(), agent_id: a.id.clone(), on: !req.on };
    let summary = if req.on { format!("Gave MCP server {what}") } else { format!("Took MCP server {what}") };
    cx.changed(if req.on { "mcp.assign" } else { "mcp.unassign" }, &what, summary, Some(undo), "");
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
    cx.changed(
        "board.create",
        &t.title,
        format!("Added task \"{}\" for {}", t.title, a.name),
        Some(Undo::DeleteTask { id: t.id.clone() }),
        "",
    );
    Ok(task_view(&t, &cx.agents()?))
}

#[derive(Deserialize)]
struct TaskMove {
    id: String,
    status: String,
}

async fn board_move(cx: &Kx, req: TaskMove) -> Out {
    let board = cx.board()?;
    let was = task::get(&cx.gw.db, cx.ns(), req.id.trim()).map_err(error)?.status;
    let t = ops::task_move(&cx.gw.db, &board, cx.ns(), req.id.trim(), req.status.trim()).await.map_err(error)?;
    let what = format!("{} to {}", t.title, t.status);
    let (undo, why_not) = if was == "running" {
        (None, "it was running; only the Board starts tasks")
    } else {
        (Some(Undo::MoveTask { id: t.id.clone(), status: was }), "")
    };
    cx.changed("board.move", &what, format!("Moved \"{}\" to {}", t.title, t.status), undo, why_not);
    Ok(task_view(&t, &cx.agents()?))
}

#[derive(Deserialize)]
struct TaskReview {
    id: String,
    approve: bool,
    #[serde(default)]
    note: String,
}

async fn board_review(cx: &Kx, req: TaskReview) -> Out {
    let board = cx.board()?;
    let t = task::review(&cx.gw.db, cx.ns(), req.id.trim(), req.approve, &req.note).map_err(error)?;
    board.changed(cx.ns());
    board.pump(cx.ns(), &t.agent_id).await;
    let t = task::get(&cx.gw.db, cx.ns(), &t.id).map_err(error)?;
    let (what, summary) = if req.approve {
        (format!("{} approved", t.title), format!("Approved \"{}\"", t.title))
    } else {
        (format!("{} sent back", t.title), format!("Sent \"{}\" back with notes", t.title))
    };
    let (undo, why_not) = if t.status == "running" {
        (None, "it was handed to its agent again")
    } else {
        (Some(Undo::MoveTask { id: t.id.clone(), status: "review".into() }), "")
    };
    cx.changed("board.review", &what, summary, undo, why_not);
    Ok(task_view(&t, &cx.agents()?))
}

// ---------- Playbook ----------

fn prompt_list(cx: &Kx) -> Out {
    let all = crate::prompts::list(&cx.gw.db, cx.ns()).map_err(error)?;
    Ok(json!(all
        .iter()
        .map(|p| json!({ "name": p.name, "kind": p.kind, "description": p.description, "agents": cx.names(&p.agents) }))
        .collect::<Vec<_>>()))
}

#[derive(Deserialize)]
struct PromptNew {
    name: String,
    content: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

fn prompt_create(cx: &Kx, req: PromptNew) -> Out {
    let input = crate::prompts::PromptInput {
        id: None,
        name: req.name,
        kind: req.kind.unwrap_or_else(|| "instruction".into()),
        description: req.description.unwrap_or_default(),
        content: req.content,
        agents: vec![],
    };
    let p = crate::prompts::save(&cx.gw.db, cx.ns(), input).map_err(error)?;
    cx.changed(
        "prompt.create",
        &p.name,
        format!("Added {} \"{}\" to the Playbook", p.kind, p.name),
        Some(Undo::DeletePrompt { id: p.id.clone() }),
        "",
    );
    Ok(json!({ "name": p.name, "kind": p.kind }))
}

fn prompt_assign(cx: &Kx, req: Assign) -> Out {
    let p = crate::prompts::list(&cx.gw.db, cx.ns())
        .map_err(error)?
        .into_iter()
        .find(|p| p.name == req.name.trim() || p.id == req.name.trim())
        .ok_or_else(|| {
            fail(StatusCode::NOT_FOUND, format!("there is nothing called {} in the Playbook. See it with: kx prompt list", req.name))
        })?;
    let a = cx.agent(&req.agent)?;
    crate::prompts::assign(&cx.gw.db, cx.ns(), &p.id, &a.id, req.on).map_err(error)?;
    let what = format!("{} {} {}", p.name, if req.on { "to" } else { "from" }, a.name);
    let undo = Undo::AssignPrompt { prompt_id: p.id.clone(), agent_id: a.id.clone(), on: !req.on };
    let summary = if req.on {
        format!("Gave \"{}\" to {} (from its next start)", p.name, a.name)
    } else {
        format!("Took \"{}\" from {}", p.name, a.name)
    };
    cx.changed(if req.on { "prompt.assign" } else { "prompt.unassign" }, &what, summary, Some(undo), "");
    Ok(json!({ "name": p.name, "agent": a.name, "assigned": req.on }))
}

// ---------- Insight ----------

#[derive(Deserialize)]
struct Days {
    #[serde(default)]
    days: Option<u32>,
}

fn insight_spend(cx: &Kx, req: Days) -> Out {
    let days = req.days.unwrap_or(7).clamp(1, 90);
    let s = super::summary(&cx.gw.db, Some(cx.ns()), days).map_err(error)?;
    Ok(json!({ "days": days, "totals": s.totals, "by_model": s.by_model, "by_agent": s.by_source }))
}

#[derive(Deserialize)]
struct Limit2 {
    #[serde(default)]
    limit: Option<u32>,
}

fn insight_audit(cx: &Kx, req: Limit2) -> Out {
    let entries = cx.gw.db.audit_list(Some(cx.ns()), None, req.limit.unwrap_or(30).clamp(1, 100)).map_err(error)?;
    Ok(json!(entries.iter().map(|e| json!({ "at": e.ts, "who": e.actor, "action": e.action, "target": e.target })).collect::<Vec<_>>()))
}

/// Anything the app can do is either reachable by kalypso, or listed here as the user's own, with
/// why (#146). A new IPC command fails this test until it is put in one list or the other.
#[cfg(test)]
mod parity {
    /// App command → how kalypso does the same (a `kx` action, or a `kx agent`/plan command).
    const REACHABLE: &[(&str, &str)] = &[
        ("agent_list", "kx agent list"),
        ("agent_create", "kx agent create"),
        ("agent_update", "agent.edit"),
        ("agent_delete", "kx agent delete"),
        ("agent_start", "kx agent start"),
        ("agent_stop", "kx agent stop"),
        ("agent_send", "kx agent send"),
        ("agent_runs", "kx agent log"),
        ("agent_events", "kx agent log"),
        ("sandbox_list", "sandbox.list"),
        ("sandbox_create", "sandbox.create"),
        ("sandbox_start", "sandbox.start"),
        ("sandbox_stop", "sandbox.stop"),
        ("sandbox_delete", "sandbox.delete"),
        ("policy_list", "rule.list"),
        ("policy_create", "rule.add"),
        ("policy_update", "rule.edit"),
        ("policy_delete", "rule.delete"),
        ("budget_overview", "budget.show"),
        ("budget_set", "budget.limit"),
        ("budget_rule_create", "budget.cap"),
        ("budget_rule_delete", "budget.uncap"),
        ("secret_list", "secret.list"),
        ("secret_grants", "secret.list"),
        ("secret_set", "secret.request"),
        ("secret_grant_revoke", "secret.revoke"),
        ("provider_list", "provider.list"),
        ("provider_models", "provider.models"),
        ("skill_list", "skill.list"),
        ("skill_assign", "skill.assign"),
        ("mcp_list", "mcp.list"),
        ("mcp_assign", "mcp.assign"),
        ("prompt_list", "prompt.list"),
        ("prompt_save", "prompt.create"),
        ("prompt_assign", "prompt.assign"),
        ("task_list", "board.list"),
        ("task_create", "board.create"),
        ("task_move", "board.move"),
        ("task_review", "board.review"),
        ("plan_list", "kx plan"),
        ("task_activity", "kx task-log"),
        ("task_retry", "kx retry"),
        ("task_cancel", "kx cancel"),
        ("plan_steer", "kx steer"),
        ("plan_stop", "kx plan-stop"),
        ("memory_list", "kx memories"),
        ("memory_add", "kx remember"),
        ("memory_edit", "kx update-memory"),
        ("memory_delete", "kx forget"),
        ("usage_summary", "insight.spend"),
        ("audit_list", "insight.audit"),
    ];

    /// App command → why it stays the user's.
    const USERS_OWN: &[(&str, &str)] = &[
        ("core_info", "app internals"),
        ("app_restart", "the user's app"),
        ("setup_engine", "first-run setup on the user's machine"),
        ("setup_key_check", "first-run setup on the user's machine"),
        ("settings_get", "the app's own preferences"),
        ("settings_set", "the app's own preferences"),
        ("gh_info", "the user's GitHub accounts"),
        ("gh_accounts", "the user's GitHub accounts"),
        ("gh_connect_token", "the user's GitHub credentials"),
        ("gh_device_start", "the user's GitHub sign-in"),
        ("gh_device_poll", "the user's GitHub sign-in"),
        ("gh_account_rename", "the user's GitHub accounts"),
        ("gh_account_namespaces", "the user's GitHub accounts"),
        ("gh_account_remove", "the user's GitHub accounts"),
        ("gh_account_check", "the user's GitHub accounts"),
        ("gh_repos", "the user's GitHub accounts; agents use gh-api in their own repository"),
        ("budget_block_unpriced", "the user's spending rules"),
        ("gl_accounts", "the user's GitLab accounts"),
        ("gl_connect", "the user's GitLab credentials"),
        ("gl_account_rename", "the user's GitLab accounts"),
        ("gl_account_namespaces", "the user's GitLab accounts"),
        ("gl_account_remove", "the user's GitLab accounts"),
        ("gl_account_check", "the user's GitLab accounts"),
        ("gl_projects", "the user's GitLab accounts"),
        ("agent_pull_requests", "shown to the user; agents use gh-api in their own repository"),
        ("data_info", "backups and restore are the user's"),
        ("data_backup", "backups and restore are the user's"),
        ("data_restore", "backups and restore are the user's"),
        ("data_restore_cancel", "backups and restore are the user's"),
        ("data_set_retention", "backups and restore are the user's"),
        ("data_prune", "deleting history is the user's"),
        ("ns_list", "kalypso works inside one namespace"),
        ("ns_create", "kalypso works inside one namespace"),
        ("ns_delete", "kalypso works inside one namespace"),
        ("secret_reveal", "kalypso never sees a secret value"),
        ("secret_delete", "removing secrets is the user's"),
        ("gateway_info", "gateway keys are credentials"),
        ("gateway_key_list", "gateway keys are credentials"),
        ("gateway_key_create", "gateway keys are credentials"),
        ("gateway_key_revoke", "gateway keys are credentials"),
        ("pricing_models", "the price table behind Spend"),
        ("policy_events", "the rule log, on the Rules page"),
        ("policy_judge", "which model judges the rules, in Settings"),
        ("policy_judge_set", "kalypso can't pick who judges it"),
        ("policy_pending", "kalypso can't see or answer approvals"),
        ("policy_decide", "kalypso can't answer its own approvals"),
        ("sandbox_providers", "container engines on the user's machine"),
        ("sandbox_pause", "pausing is the user's brake"),
        ("agent_pause", "pausing is the user's brake"),
        ("agent_resume", "pausing is the user's brake"),
        ("agent_attach", "files the user attaches"),
        ("agent_new_conversation", "the user's control over an agent's history"),
        ("agent_session", "the user's control over an agent's history"),
        ("agent_continue_from", "the user's control over an agent's history"),
        ("master_get", "kalypso itself"),
        ("master_ensure", "kalypso itself"),
        ("master_new_chat", "the user's chats"),
        ("chat_list", "the user's chats"),
        ("chat_create", "the user's chats"),
        ("chat_rename", "the user's chats"),
        ("chat_archive", "the user's chats"),
        ("chat_delete", "the user's chats"),
        ("chat_search", "the user's chats"),
        ("chat_import", "the user's chats"),
        ("chat_settings_get", "the user's settings for kalypso"),
        ("chat_settings_set", "the user's settings for kalypso"),
        ("kx_changes", "Undo is the user's"),
        ("kx_undo", "Undo is the user's"),
        ("provider_save", "provider keys come from the user"),
        ("provider_remove", "provider keys come from the user"),
        ("mcp_health", "shown in Toolkit"),
        ("inbox_list", "the user's inbox"),
        ("inbox_unread", "the user's inbox"),
        ("inbox_mark", "the user's inbox"),
        ("inbox_mute", "the user's inbox"),
        ("channel_list", "where the user is notified"),
        ("channel_save", "kalypso can't send the user's notifications elsewhere"),
        ("channel_delete", "where the user is notified"),
        ("channel_test", "where the user is notified"),
        ("skill_save", "adding code agents run is the user's"),
        ("skill_delete", "removing skills is the user's"),
        ("mcp_save", "adding servers agents run is the user's"),
        ("mcp_delete", "removing servers is the user's"),
        ("prompt_delete", "removing Playbook entries is the user's"),
        ("task_update", "editing tasks people made is the user's"),
        ("task_delete", "removing tasks is the user's"),
        ("term_open", "the user's terminal"),
        ("term_write", "the user's terminal"),
        ("term_resize", "the user's terminal"),
        ("term_close", "the user's terminal"),
        ("port_forward_open", "ports on the user's machine"),
        ("port_forward_list", "ports on the user's machine"),
        ("port_forward_close", "ports on the user's machine"),
        ("memory_graph", "a picture for the user; agents recall memories with kx memory recall"),
        ("metrics_query", "the live charts on Analytics; kalypso reads spend with kx insight spend"),
        ("cleanup_report", "tool output cleanup is set by the user on Spend"),
        ("cleanup_set", "tool output cleanup is set by the user on Spend"),
        ("connection_list", "links are the user's: they decide which agents may talk"),
        ("connection_create", "links are the user's: they decide which agents may talk"),
        ("connection_test", "links are the user's: they decide which agents may talk"),
        ("connection_delete", "links are the user's: they decide which agents may talk"),
        ("changes_overview", "shown to the user; agents use gh-api in their own repository"),
        ("changes_follow", "which repositories are followed is the user's"),
        ("changes_unfollow", "which repositories are followed is the user's"),
        ("changes_sync", "shown to the user; agents use gh-api in their own repository"),
        ("changes_commit_files", "shown to the user; agents use gh-api in their own repository"),
    ];

    #[test]
    fn every_app_command_is_reachable_by_kalypso_or_listed_as_the_users() {
        let lib = include_str!("../lib.rs");
        let handlers = lib.split("generate_handler![").nth(1).and_then(|s| s.split(']').next()).expect("the command list in lib.rs");
        let app: Vec<&str> =
            handlers.split("ipc::").skip(1).map(|s| s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next().unwrap()).collect();
        assert!(app.len() > 100, "found the command list");
        let dispatch = include_str!("kx.rs");
        let cli = include_str!("../../../runner/agent-sdk/kx-agent.mjs");
        let mut missing = vec![];
        for cmd in &app {
            let reach = REACHABLE.iter().find(|(c, _)| c == cmd);
            let own = USERS_OWN.iter().find(|(c, _)| c == cmd);
            match (reach, own) {
                (Some(_), Some(_)) => panic!("{cmd} is in both lists"),
                (None, None) => missing.push(*cmd),
                (Some((_, how)), None) if how.starts_with("kx ") => {
                    let verb = how.split_whitespace().last().unwrap();
                    assert!(cli.contains(&format!("case \"{verb}\"")), "{cmd}: kx has no command {verb}");
                }
                (Some((_, action)), None) => assert!(dispatch.contains(&format!("\"{action}\" =>")), "{cmd}: kx has no action {action}"),
                _ => {}
            }
        }
        assert!(missing.is_empty(), "decide whether kalypso can reach these (REACHABLE) or not (USERS_OWN, with why): {missing:?}");
        for (c, _) in REACHABLE.iter().chain(USERS_OWN) {
            assert!(app.contains(c), "{c} is listed but is no longer an app command");
        }
    }
}
