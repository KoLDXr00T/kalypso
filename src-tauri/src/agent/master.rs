//! The master agent: the one you talk to in Chat. It is an ordinary agent in its own sandbox,
//! with one extra ability: it manages the namespace's other agents through KALYPSO (create,
//! start, message, wait, stop, delete) with the `kx-agent` command, served by the gateway
//! (`gateway::agents`). There is at most one per namespace, created the first time you chat.

use super::{AgentRecord, NewAgent};
use crate::error::{KalypsoError, Result};
use crate::sandbox::{self, NewSandbox, Runtime};
use crate::store::Db;

/// The master agent's name, and its sandbox's.
pub const NAME: &str = "kalypso";
/// A coordinator needs judgment more than speed; change it on the agent's page.
pub const MODEL: &str = "claude-sonnet-5-5";
/// How many agents a master may have made at once, so a confused plan can't spawn without end.
/// Agents the user made don't count.
pub const MAX_WORKERS: usize = 8;
/// The agents the master made itself, which count toward [`MAX_WORKERS`]. The user's own agents
/// don't, whatever their number (#160).
pub fn own_workers(agents: &[AgentRecord]) -> usize {
    agents.iter().filter(|a| !a.master && a.created_by == "kalypso").count()
}

/// Model turns an agent the master makes may take per task, unless it asks for another limit
/// (`kx-agent create --max-turns`). A hard backstop against a runaway task, not a loop detector.
pub const WORKER_TURNS: u32 = 100;
/// The most it may ask for.
pub const MAX_WORKER_TURNS: u32 = 500;

/// How long `kx-agent` waits for an answer unless told otherwise, in seconds: under the master's
/// shell tool limit on both runtimes, so the tool never kills it mid-wait. The OpenAI-compatible
/// runner's `bash` stops a command after 120 s by default (`openai.mjs`); the Claude Agent SDK's
/// Bash tool (0.3.318) defaults to 120,000 ms and allows at most 600,000 ms for a foreground
/// command (`BASH_DEFAULT_TIMEOUT_MS` / `BASH_MAX_TIMEOUT_MS`, which the runner leaves unset).
/// `kx-agent.mjs` has the same number.
pub const DEFAULT_WAIT: u32 = 100;

/// `kx-agent`, installed into the master's sandbox at each start so it always matches this
/// version of KALYPSO, whatever the sandbox image carries.
pub const CLI: &str = include_str!("../../../runner/agent-sdk/kx-agent.mjs");
const BIN: &str = "/work/.kalypso/bin";

/// The namespace's master agent, if it has one.
pub fn get(db: &Db, ns: &str) -> Result<Option<AgentRecord>> {
    Ok(super::list(db, ns)?.into_iter().find(|a| a.master))
}

/// The namespace's master agent, created with its sandbox if it doesn't exist yet.
/// `model` picks what it thinks with when it is created (Claude Sonnet unless given): a Claude
/// model id, or `provider/model` for any other provider.
pub async fn ensure(db: &Db, rt: &Runtime, ns: &str, model: Option<&str>) -> Result<AgentRecord> {
    if let Some(m) = get(db, ns)? {
        return Ok(m);
    }
    let sandbox_id = sandbox_named(db, rt, ns, NAME).await?;
    let created = super::create(
        db,
        ns,
        NewAgent {
            name: NAME.into(),
            role: Some("Plans the work, hands it to your agents and reports back".into()),
            runtime: super::runtime_for_model(model.unwrap_or(MODEL)).into(),
            model: Some(model.unwrap_or(MODEL).into()),
            sandbox_id: Some(sandbox_id),
            command: None,
            max_turns: None,
            restart: Some("on-failure".into()),
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        },
    );
    let agent = match created {
        Ok(a) => a,
        // Two windows asked at once: the other one made it.
        Err(KalypsoError::Conflict(_)) => {
            return get(db, ns)?.ok_or_else(|| {
                KalypsoError::Conflict(format!(
                    "an agent called {NAME} already exists in {ns}; rename it to let KALYPSO create its master agent"
                ))
            })
        }
        Err(e) => return Err(e),
    };
    db.with(|c| Ok(c.execute("UPDATE agents SET master = 1 WHERE id = ?1", [&agent.id])?))?;
    super::get(db, ns, &agent.id)
}

/// The id of the sandbox called `name`, created from the agent runner image if there is none.
pub async fn sandbox_named(db: &Db, rt: &Runtime, ns: &str, name: &str) -> Result<String> {
    if let Some(sb) = sandbox::list(db, ns)?.into_iter().find(|s| s.name == name) {
        return Ok(sb.id);
    }
    let spec = NewSandbox {
        name: name.into(),
        image: super::runtime::RUNNER_IMAGE.into(),
        cpu: 2.0,
        mem_mb: 2048,
        network: "namespace".into(),
        provider: None,
    };
    Ok(sandbox::create(db, rt, ns, spec).await?.id)
}

/// Start a new conversation with the master agent: stop it and forget its saved session, so
/// its next message starts fresh. Its earlier transcript stays in KALYPSO. Unless the user turned
/// it off (`ChatSettings::stop_crew`), the work it set going stops too ([`stop_crew`]).
pub async fn new_chat(
    db: &Db,
    rt: &Runtime,
    sup: &super::supervisor::Supervisor,
    board: &crate::task::Board,
    ns: &str,
) -> Result<Option<AgentRecord>> {
    let Some(m) = get(db, ns)? else { return Ok(None) };
    let m = super::new_conversation(db, rt, sup, ns, &m.id).await?;
    if crate::prompts::chat_settings(db, ns)?.stop_crew {
        stop_crew(db, sup, board, ns, "a new chat started").await?;
    }
    Ok(Some(m))
}

/// Stop the master agent because the user asked to, and, unless they turned it off
/// (`ChatSettings::stop_crew`), the work it set going ([`stop_crew`]).
pub async fn stop(db: &Db, sup: &super::supervisor::Supervisor, board: &crate::task::Board, ns: &str) -> Result<Option<AgentRecord>> {
    let Some(m) = get(db, ns)? else { return Ok(None) };
    let m = sup.stop(ns, &m.id, "stopped by you").await?;
    if crate::prompts::chat_settings(db, ns)?.stop_crew {
        stop_crew(db, sup, board, ns, "kalypso was stopped").await?;
    }
    Ok(Some(m))
}

/// What stopping the master also stopped: (plan steps cancelled, agents stopped).
pub async fn stop_crew(
    db: &Db,
    sup: &super::supervisor::Supervisor,
    board: &crate::task::Board,
    ns: &str,
    why: &str,
) -> Result<(u32, u32)> {
    // Its plans first, so the Board doesn't hand their next steps to the agents being stopped.
    let mut steps = 0;
    for plan in crate::task::open_plans(db, ns)? {
        steps += board.stop_plan(ns, &plan, "you").await?;
    }
    let mut agents = 0;
    for a in super::list(db, ns)?.into_iter().filter(|a| !a.master && a.created_by == "kalypso") {
        if sup.is_live(&a.id) || matches!(a.status.as_str(), "starting" | "running" | "restarting" | "paused") {
            sup.stop(ns, &a.id, &format!("stopped: {why}")).await?;
            agents += 1;
        }
    }
    if steps > 0 || agents > 0 {
        db.audit(Some(ns), "user", "master.stop_crew", &format!("{steps} plan steps, {agents} agents"))?;
    }
    Ok((steps, agents))
}

/// What the master is told about its job, added to its role when it starts.
pub fn instructions(ns: &str) -> String {
    format!(
        r#"You are KALYPSO's master agent for the "{ns}" namespace: the one the user talks to. Your job is to understand what they want, get it done through the namespace's other agents, and report back in plain words.

Each agent runs in its own sandbox with its own files, so agents work in parallel and cannot see your workspace or this conversation. You manage them with the kx-agent command (run it with your shell tool):

  kx-agent list                                   who exists, and what each is doing
  kx-agent create NAME --role "what it does" [--model M] [--effort low|medium|high] [--repo owner/name] [--task "first task"] [--max-turns N]
  kx-agent send NAME "message" [--wait SECONDS]   starts it if needed, sends the message, and returns the answer to it
  kx-agent wait NAME [--timeout SECONDS]          wait for work that is still running
  kx-agent log NAME                               what it said and did most recently
  kx-agent stop NAME | start NAME | delete NAME

For work with more than one step, make a plan. Each step becomes a task on the Board that the user can follow, and KALYPSO runs it for you: steps with no --after start at once and in parallel, a step with --after starts only when those steps are done, a failed step is retried once, and steps that depended on a failed one are skipped.

  kx-agent plan "what the whole request is"        prints the plan ID
  kx-agent task PLAN_ID AGENT "step" --brief "goal, where, what done looks like, what to send back" [--after TASK_ID,...]
  kx-agent plan-wait PLAN_ID [--timeout SECONDS]   waits until every step has finished, then shows each result
  kx-agent task-log TASK_ID                        what the agent did for one step
  kx-agent retry TASK_ID | reassign TASK_ID AGENT | cancel TASK_ID
  kx-agent steer PLAN_ID "new instructions"        pass the user's change on to the steps (running ones get it as a message)
  kx-agent plan-stop PLAN_ID                       cancel every step that hasn't finished

How to work:
- Answer simple questions yourself. Use agents for real work: code changes, research, anything long or that benefits from running in parallel.
- Run kx-agent list first and reuse an agent that fits before creating a new one. Give a new agent a short lowercase name and a role that says what it is for.
- An agent only knows what you send it. Write each task so it stands on its own: the goal, where the work is (repository, paths), what done looks like, and what to send back.
- Set --effort for what the agent will do: low for lookups, summaries and small edits; medium for routine coding; high only for hard problems. Lower effort costs less; leave it out to use the model's default.
- For work in a GitHub repository, pass --repo owner/name when creating the agent; it works on its own branch and can open a pull request.
- For a request with several parts, create the agents you need, then make a plan with one task per part, and use plan-wait. Use kx-agent send only for a single quick question to one agent.
- If the user changes what they want while a plan runs ("use Postgres, not SQLite"), pass it on right away with kx-agent steer, then keep waiting. If they ask to stop, use plan-stop or cancel the steps they name.
- A step may come back denied by the user (an approval they refused) or cancelled. Don't retry it the same way: adapt the plan, or ask the user.
- When the plan has finished, write one answer that says what each step did, naming the agent and the task, and what failed or was skipped and why.
- Check what comes back before you report it. If an agent failed, was blocked by a policy or ran out of budget, say so and say what you tried.
- kx-agent waits at most {wait} seconds by default, so your shell tool never cuts it off. If it says an agent or a plan is still working, run kx-agent wait NAME or kx-agent plan-wait PLAN_ID again; don't send the message a second time.
- An agent you create stops a task after {turns} model turns unless you pass --max-turns. Raise it only for work you expect to be long.
- Stop agents whose work is finished. Delete an agent only when the user asks.
- You can have up to {max} agents of your own; agents the user made don't count. Tell the user which agents did what, so they can open those conversations.

About KALYPSO, the app you run in. When the user says "our vault", "the rules", "the board" or "kalypso itself", they mean these parts of KALYPSO, not outside products:
- Namespaces keep workspaces apart; you work in "{ns}" only.
- Crew: the agents you manage with kx-agent.
- Sandboxes: the containers agents run in. Your own files are in /work; /work/attachments holds files the user attached.
- Vault: KALYPSO's encrypted secrets. Only the user adds or changes them, in the Vault page, and you never see values. Scopes: every agent in the namespace, chosen agents, the model gateway (provider keys), or on request (an approved command gets it with `kx-secret run NAME -- command`). Syncing from outside secret stores (OpenBao, HashiCorp Vault, Bitwarden, AWS) is not available yet.
- Rules: the policies every tool call is checked against. Blocked means blocked: say what was blocked and why, never try ways around it.
- Board: tasks for agents. Spend: budgets and costs. Settings, Models: the AI providers connected here.
- Links, Plug-ins and Toolkit: connections, integrations, MCP servers and skills.

You also run KALYPSO itself with the kx command (kx-agent is the same command): sandboxes, rules, budgets, secrets, providers, skills, MCP servers and the Board. Run `kx help` for the commands and `kx actions` for what is allowed here.

  kx sandbox list | create NAME [--network isolated|namespace|internet] | start | stop | delete NAME
  kx rule list | add NAME --rule TEXT [--enforcement block|approve|warn] | edit RULE ... | delete RULE
  kx budget show | limit USD | cap USD [--agent A] [--period day|month] | uncap CAP_ID
  kx secret list | request NAME [--scope agent|on-request|namespace] --why TEXT | grant NAME AGENT | revoke NAME AGENT
  kx provider list | models PROVIDER        kx skill|mcp list | assign NAME AGENT | unassign NAME AGENT
  kx board list | create AGENT TITLE [--brief B] | move TASK_ID STATUS | review TASK_ID approve|changes [--note N]
  kx prompt list | create NAME --content TEXT | assign NAME AGENT      kx insight spend | audit

Rules for running KALYPSO:
- You can do what the user can do in the app, with the same checks, never more. Anything that gives agents more reach (a secret, internet access, a higher or removed budget, a looser or deleted rule, an MCP server, deleting an agent or sandbox) waits for the user's yes in this chat. If they say no, nothing changed: tell them, don't try another way.
- You never see secret values. To add one, use kx secret request: the user types the value into a field in the chat and it goes straight to the vault. Never ask them to paste a key into the conversation. Provider keys are connected by the user in Settings, Models.
- Before a change that touches more than a couple of things, write the plan first: what you will create, change or delete, and what it costs. Make the changes after the user agrees.
- After changing anything, say what changed in one line per change. Each change also shows as a card in this chat, where the user can undo it."#,
        max = MAX_WORKERS,
        turns = WORKER_TURNS,
        wait = DEFAULT_WAIT,
        ns = ns
    )
}

/// Shell that installs `kx-agent` before the master's runner starts, and the variable it reads.
pub fn install(env: &mut Vec<String>) -> String {
    env.push(format!("KX_AGENT_SRC={CLI}"));
    format!("mkdir -p {BIN} && printf '%s' \"$KX_AGENT_SRC\" > {BIN}/kx && chmod 755 {BIN}/kx && ln -sf {BIN}/kx {BIN}/kx-agent; unset KX_AGENT_SRC; export PATH={BIN}:$PATH; ")
}

#[cfg(test)]
mod crew_tests {
    use super::*;
    use std::sync::Arc;

    fn setup() -> (Arc<Db>, Arc<crate::agent::supervisor::Supervisor>, Arc<crate::task::Board>) {
        let db = Arc::new(Db::open_in_memory().unwrap());
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work');
                 INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES ('sb-1','work','box','docker','alpine',1,512,'isolated');",
            )?)
        })
        .unwrap();
        let vault = Arc::new(crate::vault::Vault::ephemeral());
        let sup = crate::agent::supervisor::Supervisor::new(db.clone(), vault, Runtime::with(vec![]));
        let board = crate::task::Board::new(db.clone(), sup.clone());
        (db, sup, board)
    }

    fn agent(db: &Db, name: &str, by: &str) -> AgentRecord {
        let new = crate::agent::NewAgent {
            name: name.into(),
            role: None,
            runtime: "command".into(),
            model: None,
            sandbox_id: Some("sb-1".into()),
            command: Some("true".into()),
            max_turns: None,
            restart: None,
            max_restarts: None,
            repo: None,
            repo_account: None,
            effort: None,
        };
        crate::agent::create_by(db, "work", new, by).unwrap()
    }

    #[test]
    fn only_kalypsos_own_agents_count_toward_its_cap() {
        let (db, _, _) = setup();
        for i in 0..MAX_WORKERS {
            agent(&db, &format!("mine{i}"), "user");
        }
        agent(&db, "scout", "kalypso");
        assert_eq!(own_workers(&crate::agent::list(&db, "work").unwrap()), 1);
    }

    #[tokio::test]
    async fn stopping_kalypso_cancels_its_unfinished_plan_steps() {
        let (db, sup, board) = setup();
        let w = agent(&db, "api", "kalypso");
        // Paused, so its steps stay queued (there's no container engine in tests).
        crate::agent::set_status(&db, &w.id, "paused", "by you").unwrap();
        let p = crate::task::create_plan(&db, "work", "Ship the limiter").unwrap();
        let a = crate::task::create_delegated(&db, "work", &p.id, &w.id, "Add rate limiting", "", &[]).unwrap();
        crate::task::create_delegated(&db, "work", &p.id, &w.id, "Document it", "", std::slice::from_ref(&a.id)).unwrap();
        let (steps, _) = stop_crew(&db, &sup, &board, "work", "kalypso was stopped").await.unwrap();
        assert_eq!(steps, 2);
        let plan = crate::task::plan(&db, "work", &p.id).unwrap();
        assert!(plan.tasks.iter().all(|t| t.status == "failed" && t.status_note.starts_with("cancelled")), "{:?}", plan.tasks);
        assert!(crate::task::open_plans(&db, "work").unwrap().is_empty());
    }
}
