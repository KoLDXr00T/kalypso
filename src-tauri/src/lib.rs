// KALYPSO core. Phase 1 services: SQLite store, namespaces, secrets vault and
// sandboxes on Docker or Podman. See docs/ARCHITECTURE.md and the Roadmap issue.

pub mod agent;
pub mod budget;
pub mod changes;
pub mod chats;
pub mod egress;
pub mod error;
pub mod events;
pub mod forward;
pub mod gateway;
pub mod github;
pub mod gitlab;
pub mod ipc;
pub mod kx_changes;
pub mod links;
pub mod mcp;
pub mod memory;
pub mod metrics;
pub mod ns;
pub mod ns_guard;
pub mod ops;
pub mod policy;
pub mod prompts;
pub mod providers;
pub mod repo;
pub mod sandbox;
pub mod setup;
pub mod skills;
pub mod store;
pub mod task;
pub mod terminal;
pub mod vault;

use tauri::Manager;

use crate::ipc::AppState;

const SEED: &[(&str, &str)] = &[("personal", "Side projects and experiments"), ("work", "Client agents, production credentials")];

/// Log to stderr and to a daily file in `<app data>/logs`, keeping the last week.
fn init_logging(dir: &std::path::Path) {
    use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};
    static GUARD: std::sync::OnceLock<tracing_appender::non_blocking::WorkerGuard> = std::sync::OnceLock::new();

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "kalypso_lib=info".into());
    let file = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("kalypso")
        .filename_suffix("log")
        .max_log_files(7)
        .build(dir);
    let registry = tracing_subscriber::registry().with(filter).with(fmt::layer());
    match file {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let _ = GUARD.set(guard); // flushes the file on exit
            let _ = registry.with(fmt::layer().with_ansi(false).with_writer(writer)).try_init();
        }
        Err(e) => {
            let _ = registry.try_init();
            tracing::warn!(error = %e, "could not open the log file; logging to stderr only");
        }
    }
}

/// Every IPC command the frontend may call. Shared by the app and the IPC tests.
pub fn register<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder.invoke_handler(tauri::generate_handler![
        ipc::core_info,
        ipc::gh_info,
        ipc::gh_accounts,
        ipc::gh_connect_token,
        ipc::gh_device_start,
        ipc::gh_device_poll,
        ipc::gh_account_rename,
        ipc::gh_account_namespaces,
        ipc::gh_account_remove,
        ipc::gh_account_check,
        ipc::gh_repos,
        ipc::gl_accounts,
        ipc::gl_connect,
        ipc::gl_account_rename,
        ipc::gl_account_namespaces,
        ipc::gl_account_remove,
        ipc::gl_account_check,
        ipc::gl_projects,
        ipc::agent_pull_requests,
        ipc::setup_engine,
        ipc::setup_key_check,
        ipc::app_restart,
        ipc::audit_list,
        ipc::data_info,
        ipc::data_backup,
        ipc::data_restore,
        ipc::data_restore_cancel,
        ipc::data_set_retention,
        ipc::data_prune,
        ipc::settings_get,
        ipc::settings_set,
        ipc::ns_list,
        ipc::ns_create,
        ipc::ns_delete,
        ipc::secret_list,
        ipc::secret_set,
        ipc::secret_reveal,
        ipc::secret_delete,
        ipc::gateway_info,
        ipc::gateway_key_list,
        ipc::gateway_key_create,
        ipc::gateway_key_revoke,
        ipc::usage_summary,
        ipc::pricing_models,
        ipc::budget_overview,
        ipc::budget_set,
        ipc::budget_block_unpriced,
        ipc::budget_rule_create,
        ipc::budget_rule_delete,
        ipc::policy_list,
        ipc::policy_create,
        ipc::policy_update,
        ipc::policy_delete,
        ipc::policy_events,
        ipc::secret_grants,
        ipc::secret_grant_revoke,
        ipc::policy_pending,
        ipc::policy_decide,
        ipc::sandbox_providers,
        ipc::sandbox_list,
        ipc::sandbox_create,
        ipc::sandbox_start,
        ipc::sandbox_pause,
        ipc::sandbox_stop,
        ipc::sandbox_delete,
        ipc::agent_list,
        ipc::agent_create,
        ipc::agent_update,
        ipc::agent_delete,
        ipc::agent_start,
        ipc::agent_stop,
        ipc::agent_pause,
        ipc::agent_resume,
        ipc::agent_send,
        ipc::agent_runs,
        ipc::agent_events,
        ipc::master_get,
        ipc::master_ensure,
        ipc::master_new_chat,
        ipc::chat_list,
        ipc::chat_create,
        ipc::chat_rename,
        ipc::chat_archive,
        ipc::chat_delete,
        ipc::chat_search,
        ipc::chat_import,
        ipc::kx_changes,
        ipc::kx_undo,
        ipc::metrics_query,
        ipc::cleanup_report,
        ipc::cleanup_set,
        ipc::connection_list,
        ipc::connection_create,
        ipc::connection_test,
        ipc::connection_delete,
        ipc::changes_overview,
        ipc::changes_follow,
        ipc::changes_unfollow,
        ipc::changes_sync,
        ipc::changes_commit_files,
        ipc::provider_list,
        ipc::provider_save,
        ipc::provider_remove,
        ipc::provider_models,
        ipc::agent_attach,
        ipc::agent_new_conversation,
        ipc::agent_session,
        ipc::agent_continue_from,
        ipc::mcp_list,
        ipc::mcp_assign,
        ipc::skill_list,
        ipc::skill_save,
        ipc::skill_delete,
        ipc::skill_assign,
        ipc::prompt_assign,
        ipc::mcp_save,
        ipc::mcp_delete,
        ipc::task_list,
        ipc::plan_list,
        ipc::task_activity,
        ipc::task_retry,
        ipc::task_cancel,
        ipc::plan_steer,
        ipc::plan_stop,
        ipc::task_create,
        ipc::task_update,
        ipc::task_move,
        ipc::task_review,
        ipc::task_delete,
        ipc::prompt_list,
        ipc::prompt_save,
        ipc::prompt_delete,
        ipc::chat_settings_get,
        ipc::chat_settings_set,
        ipc::memory_list,
        ipc::memory_graph,
        ipc::memory_add,
        ipc::memory_edit,
        ipc::memory_delete,
        ipc::term_open,
        ipc::term_write,
        ipc::term_resize,
        ipc::term_close,
        ipc::port_forward_open,
        ipc::port_forward_list,
        ipc::port_forward_close,
    ])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    register(
        tauri::Builder::default()
            .plugin(tauri_plugin_notification::init())
            .plugin(tauri_plugin_updater::Builder::new().build())
            .plugin(tauri_plugin_process::init())
            .plugin(tauri_plugin_opener::init()),
    )
    .setup(|app| {
        let dir = app.path().app_data_dir()?;
        std::fs::create_dir_all(&dir)?;
        init_logging(&dir.join("logs"));
        // The window starts hidden and the page shows it once its first frame is painted,
        // so it never opens blank. If the page fails to load, show it anyway.
        if let Some(win) = app.get_webview_window("main") {
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                if !win.is_visible().unwrap_or(true) {
                    let _ = win.show();
                    let _ = win.set_focus();
                }
            });
        }
        let db = std::sync::Arc::new(store::Db::open(&dir.join("kalypso.db"))?);
        let vault = std::sync::Arc::new(vault::Vault::load(&dir)?);
        let rt = tauri::async_runtime::block_on(sandbox::Runtime::detect());
        tracing::info!(data = %dir.display(), runtime = %rt.kind(), key = ?vault.source, "core ready");

        // First run: start with the two namespaces the prototype shows.
        if ns::list(&db)?.is_empty() {
            for (id, desc) in SEED {
                tauri::async_runtime::block_on(ns::create(&db, &vault, &rt, id, desc))?;
            }
        }
        // Namespaces made before policies existed get the defaults once.
        for n in ns::list(&db)? {
            policy::seed_defaults(&db, &n.id)?;
        }
        // Networks can vanish (engine reset, manual cleanup); make sure every namespace has one.
        if rt.available() {
            for n in ns::list(&db)? {
                if let Err(e) = tauri::async_runtime::block_on(rt.ensure_network(&n.id)) {
                    tracing::warn!(ns = %n.id, error = %e, "could not ensure namespace network");
                }
            }
        }
        let gw = gateway::Gateway::new(db.clone(), vault.clone(), gateway::pricing::Pricing::load(&dir)?);
        tauri::async_runtime::block_on(async {
            if let Err(e) = gw.listen_tcp(gateway::DEFAULT_PORT).await {
                tracing::error!(error = %e, "model gateway could not start");
            }
            // Engines in a VM (Docker Desktop, Podman machine) reach it through a relay to this port.
            if let Err(e) = gw.listen_sandbox_tcp().await {
                tracing::warn!(error = %e, "sandbox gateway port unavailable; sandboxes on VM engines cannot reach the gateway");
            }
            // Sandboxes reach the gateway through this socket (Linux engines can mount it).
            #[cfg(target_os = "linux")]
            if let Err(e) = gw.listen_unix(dir.join("run")).await {
                tracing::warn!(error = %e, "model gateway socket unavailable; sandboxes cannot reach the gateway");
            }
        });
        // The egress proxy (#33): internet sandboxes reach hosts only through it.
        egress::init_secret(&db)?;
        let egress = egress::Egress::new(gw.clone());
        tauri::async_runtime::block_on(async {
            #[cfg(unix)]
            if let Err(e) = egress.listen_unix(dir.join("run").join("egress")).await {
                tracing::warn!(error = %e, "egress proxy socket unavailable");
            }
            if let Err(e) = egress.listen_tcp().await {
                tracing::warn!(error = %e, "egress proxy port unavailable");
            }
        });
        // Approved secret commands (#87) run in sandboxes through the engine.
        gw.set_runtime(rt.clone());
        events::spawn_usage_events(app.handle().clone(), gw.subscribe());
        events::spawn_budget_alerts(app.handle().clone(), gw.subscribe_alerts());
        events::spawn_policy_events(app.handle().clone(), gw.approvals.subscribe(), gw.subscribe_policy_log());
        events::spawn_approval_settled(app.handle().clone(), gw.approvals.subscribe_settled());
        // Agents that were running when KALYPSO quit aren't supervised any more.
        gateway::secrets::reset_after_restart(&db)?;
        let reset = agent::reset_after_restart(&db)?;
        if reset > 0 {
            tracing::info!(agents = reset, "marked agents from the last session as stopped");
        }
        let stale = task::reset_after_restart(&db)?;
        if stale > 0 {
            tracing::info!(tasks = stale, "marked tasks from the last session as failed");
        }
        let agents = agent::supervisor::Supervisor::new(db.clone(), vault.clone(), rt.clone());
        // The Board (#20) hands queued tasks to agents and moves them along as they answer.
        let board = task::Board::new(db.clone(), agents.clone());
        board.spawn();
        events::spawn_task_events(app.handle().clone(), board.subscribe());
        // The master agent manages the others through the gateway.
        gw.set_agents(agents.clone());
        gw.set_board(board.clone());
        {
            // kalypso stopping or deleting a sandbox (`kx`) closes what the window holds on it.
            let app = app.handle().clone();
            gw.set_sandbox_gone(Box::new(move |ns, id| {
                if let Some(s) = app.try_state::<ipc::AppState>() {
                    s.forwards.close_sandbox(id);
                    s.terminals.close_sandbox(ns, id);
                }
            }));
        }
        events::spawn_agent_events(app.handle().clone(), agents.clone(), gw.subscribe_blocks());
        // Store upkeep (#130): a daily backup and the retention clean-up, checked hourly.
        {
            let db = db.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                loop {
                    let db2 = db.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Err(e) = db2.daily_backup_if_due() {
                            tracing::warn!(error = %e, "daily backup failed");
                        }
                        match db2.prune() {
                            Ok(r) if r.runs > 0 => tracing::info!(runs = r.runs, events = r.events, freed = r.freed, "old runs removed"),
                            Ok(_) => {}
                            Err(e) => tracing::warn!(error = %e, "retention clean-up failed"),
                        }
                    })
                    .await;
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }
            });
        }
        // GitHub accounts (#100): checked as KALYPSO starts, then hourly, so a revoked token
        // shows "Reconnect" and expiring ones are refreshed before they lapse.
        let github = github::GitHub::default();
        {
            let (db, vault, github) = (db.clone(), vault.clone(), github.clone());
            tauri::async_runtime::spawn(async move {
                loop {
                    github::check_all(&db, &vault, &github).await;
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }
            });
        }
        app.manage(AppState {
            db,
            vault,
            rt,
            forwards: Default::default(),
            gateway: gw,
            terminals: Default::default(),
            agents,
            board,
            github,
            gitlab: gitlab::GitLab::default(),
        });
        events::spawn_sandbox_watcher(app.handle().clone());
        // No engine yet (Podman or Docker not running, or started after KALYPSO): keep looking,
        // and connect as soon as one answers, without a restart.
        events::spawn_engine_watcher(app.handle().clone());
        events::spawn_metrics(app.handle().clone());
        events::spawn_links(app.handle().clone());
        events::spawn_changes(app.handle().clone());
        Ok(())
    })
    .run(tauri::generate_context!())
    .expect("error while running KALYPSO");
}
