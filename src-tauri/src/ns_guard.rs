//! Namespaces keep workspaces apart (#4): nothing in one namespace can read, change, delete or
//! point at something in another, whatever ids a request carries. Every app command takes the
//! namespace first; these tests try to cross the line from each side of the data model.
//! (GitHub accounts, backups and creating a namespace are app-wide on purpose.)

#[cfg(test)]
mod tests {
    use crate::store::Db;

    /// Two namespaces, each with a sandbox, an agent, a secret, a prompt, a skill, an MCP server,
    /// a task and a memory. Returns the store and lab's ids.
    fn world() -> (Db, crate::vault::Vault, Lab) {
        let db = Db::open_in_memory().unwrap();
        let vault = crate::vault::Vault::ephemeral();
        db.with(|c| {
            Ok(c.execute_batch(
                "INSERT INTO namespaces (id, name) VALUES ('work','work'), ('lab','lab');
                 INSERT INTO sandboxes (id, ns, name, runtime, image, cpu, mem_mb, network) VALUES
                   ('sb-w','work','w','docker','img',1,512,'isolated'), ('sb-l','lab','l','docker','img',1,512,'isolated');",
            )?)
        })
        .unwrap();
        for ns in ["work", "lab"] {
            vault.create_ns_key(&db, ns).unwrap();
        }
        let agent = |ns: &str, sb: &str| {
            crate::agent::create(
                &db,
                ns,
                crate::agent::NewAgent {
                    name: format!("{ns}-agent"),
                    role: None,
                    runtime: "command".into(),
                    model: None,
                    sandbox_id: Some(sb.into()),
                    command: Some("true".into()),
                    max_turns: None,
                    restart: None,
                    max_restarts: None,
                    repo: None,
                    repo_account: None,
                    effort: None,
                },
            )
            .unwrap()
        };
        let w = agent("work", "sb-w");
        let l = agent("lab", "sb-l");
        let secret = vault.set(&db, "lab", "LAB_TOKEN", "v", "agent").unwrap();
        let task = crate::task::create(
            &db,
            "lab",
            crate::task::NewTask {
                agent_id: l.id.clone(),
                title: "Lab work".into(),
                description: None,
                priority: None,
                verify: None,
                max_attempts: None,
            },
        )
        .unwrap();
        let memory = crate::memory::remember(&db, "lab", None, "Lab facts stay in lab.", None, false).unwrap().memory;
        let prompt = crate::prompts::save(
            &db,
            "work",
            crate::prompts::PromptInput {
                id: None,
                name: "Style".into(),
                kind: "instruction".into(),
                description: String::new(),
                content: "Be brief.".into(),
                agents: vec![],
            },
        )
        .unwrap();
        let lab = Lab { agent: l.id, work_agent: w.id, secret: secret.id, task: task.id, memory: memory.id, work_prompt: prompt.id };
        (db, vault, lab)
    }

    struct Lab {
        agent: String,
        work_agent: String,
        secret: String,
        task: String,
        memory: String,
        work_prompt: String,
    }

    #[test]
    fn nothing_is_read_changed_or_deleted_across_namespaces() {
        let (db, _vault, lab) = world();
        assert!(crate::agent::get(&db, "work", &lab.agent).is_err());
        assert!(crate::sandbox::get(&db, "work", "sb-l").is_err());
        assert!(crate::task::get(&db, "work", &lab.task).is_err());
        assert!(crate::task::delete(&db, "work", &lab.task).is_err());
        let user = crate::memory::Viewer::User;
        assert!(crate::memory::forget(&db, "work", user, &lab.memory, "user").is_err());
        assert!(crate::memory::edit(&db, "work", user, &lab.memory, "changed", None, "user").is_err());
        assert!(crate::memory::list(&db, "work", user, None, None).unwrap().is_empty());
        assert!(crate::memory::recall(&db, "work", user, "lab facts", 5).unwrap().is_empty());
        let patch = crate::agent::AgentPatch { role: Some("taken over".into()), ..Default::default() };
        assert!(crate::agent::update(&db, "work", &lab.agent, patch).is_err());
        // Still there, unchanged, in lab.
        assert_eq!(crate::agent::get(&db, "lab", &lab.agent).unwrap().role, "");
        assert!(crate::task::get(&db, "lab", &lab.task).is_ok());
    }

    #[test]
    fn nothing_points_at_another_namespace() {
        let (db, _vault, lab) = world();
        // An agent in another namespace's sandbox.
        let mut moved = crate::agent::AgentPatch { sandbox_id: Some("sb-l".into()), ..Default::default() };
        assert!(crate::agent::update(&db, "work", &lab.work_agent, moved.clone()).is_err(), "sandbox from lab");
        moved.sandbox_id = None;
        // Another namespace's secret.
        let grant = crate::agent::AgentPatch { secrets: Some(vec![lab.secret.clone()]), ..Default::default() };
        assert!(crate::agent::update(&db, "work", &lab.work_agent, grant).is_err(), "secret from lab");
        // A task for another namespace's agent.
        let new = crate::task::NewTask {
            agent_id: lab.agent.clone(),
            title: "x".into(),
            description: None,
            priority: None,
            verify: None,
            max_attempts: None,
        };
        assert!(crate::task::create(&db, "work", new).is_err(), "task for lab's agent");
        // A prompt, skill or MCP server given to another namespace's agent.
        assert!(crate::prompts::assign(&db, "work", &lab.work_prompt, &lab.agent, true).is_err(), "prompt to lab's agent");
        let skill = crate::skills::save(
            &db,
            "work",
            crate::skills::SkillInput {
                id: None,
                name: Some("review".into()),
                description: Some("Reviews code".into()),
                content: "---\nname: review\ndescription: Reviews code\n---\nRead the diff.".into(),
                source: None,
                scope: Some("chosen".into()),
                agents: None,
                enabled: None,
            },
        )
        .unwrap();
        assert!(crate::skills::assign(&db, "work", &skill.id, &lab.agent, true).is_err(), "skill to lab's agent");
        let mut with_lab = crate::skills::SkillInput {
            id: None,
            name: Some("other".into()),
            description: Some("x".into()),
            content: "---\nname: other\ndescription: x\n---\nx".into(),
            source: None,
            scope: Some("chosen".into()),
            agents: Some(vec![lab.agent.clone()]),
            enabled: None,
        };
        assert!(crate::skills::save(&db, "work", with_lab.clone()).is_err(), "skill saved for lab's agent");
        with_lab.agents = None;
        let server = crate::mcp::save(
            &db,
            "work",
            crate::mcp::McpInput {
                id: None,
                name: "docs".into(),
                transport: "stdio".into(),
                command: Some("docs-mcp".into()),
                args: None,
                url: None,
                env: None,
                scope: Some("chosen".into()),
                agents: None,
                enabled: None,
            },
        )
        .unwrap();
        assert!(crate::mcp::assign(&db, "work", &server.id, &lab.agent, true).is_err(), "MCP server to lab's agent");
        // A budget cap on another namespace's sandbox.
        let cap = crate::budget::NewBudgetRule {
            target: "sandbox:sb-l".into(),
            period: "day".into(),
            cap: 1_000_000,
            action: "pause".into(),
            downgrade_to: None,
        };
        assert!(crate::budget::create_rule(&db, "work", cap).is_err(), "cap on lab's sandbox");
        // A conversation carried on from another namespace's agent.
        assert!(crate::agent::session::continue_from(&db, "work", &lab.work_agent, &lab.agent).is_err(), "session from lab");
    }
}
