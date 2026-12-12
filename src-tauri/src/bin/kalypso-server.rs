//! kalypso-server: KALYPSO without the desktop window. The same core, with the UI served to a
//! browser over HTTP (src/server.rs), so KALYPSO can run headless or in a container
//! (see compose.yml and docs/ARCHITECTURE.md, "Headless server").
//!
//! Settings, from the environment:
//! - `KALYPSO_DATA_DIR`: the store, vault key, logs and sockets (default `~/.local/share/kalypso-server`)
//! - `KALYPSO_LISTEN`: the address to listen on (default `127.0.0.1:8420`)
//! - `KALYPSO_PUBLIC_URL`: the address browsers use, for the sign-in link (default `http://<KALYPSO_LISTEN>`)
//! - `KALYPSO_WEB_DIR`: the built UI, `npm run build`'s `dist/` (default `dist`)
//! - `KALYPSO_TOKEN`: the sign-in token (default: made on first start and kept in the data dir)

use std::path::{Path, PathBuf};
use std::sync::Arc;

use kalypso_lib::{events, server};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // One runtime for everything: the core spawns its background work on Tauri's.
    tauri::async_runtime::set(tokio::runtime::Handle::current());
    let dir = data_dir();
    let state = Arc::new(kalypso_lib::boot(&dir).await?);
    {
        // kalypso stopping or deleting a sandbox (`kx`) closes what browsers hold on it.
        let state_ref = Arc::downgrade(&state);
        state.gateway.set_sandbox_gone(Box::new(move |ns, id| {
            if let Some(s) = state_ref.upgrade() {
                s.forwards.close_sandbox(id);
                s.terminals.close_sandbox(ns, id);
            }
        }));
    }
    let hub = server::Hub::new(state);
    events::spawn_forwarders(hub.clone());
    events::spawn_watchers(hub.clone());

    let token = token(&dir)?;
    let listen = env("KALYPSO_LISTEN").unwrap_or_else(|| "127.0.0.1:8420".into());
    let public = env("KALYPSO_PUBLIC_URL").unwrap_or_else(|| format!("http://{listen}"));
    let web = PathBuf::from(env("KALYPSO_WEB_DIR").unwrap_or_else(|| "dist".into()));
    let secure = public.starts_with("https://");
    if !secure && !listen.starts_with("127.") && !listen.starts_with("localhost") && !listen.starts_with("[::1]") {
        tracing::warn!(%listen, "listening beyond this machine without HTTPS: put a TLS proxy in front and set KALYPSO_PUBLIC_URL to its https:// address");
    }
    let app = server::router(hub, &token, secure).merge(server::ui(&web));
    let listener = tokio::net::TcpListener::bind(&listen).await?;
    tracing::info!(%listen, web = %web.display(), "kalypso-server listening");
    // After `#`: browsers don't send it, so it stays out of request logs.
    println!("\nKALYPSO is ready. Sign in by opening:\n\n    {}/login#token={token}\n", public.trim_end_matches('/'));

    tokio::select! {
        served = axum::serve(listener, app) => served?,
        _ = stop_signal() => tracing::info!("stopping"),
    }
    Ok(())
}

fn env(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn data_dir() -> PathBuf {
    if let Some(dir) = env("KALYPSO_DATA_DIR") {
        return dir.into();
    }
    let base = env("XDG_DATA_HOME").map(PathBuf::from).or_else(|| env("HOME").map(|h| Path::new(&h).join(".local/share")));
    base.unwrap_or_else(|| ".".into()).join("kalypso-server")
}

/// The sign-in token: `KALYPSO_TOKEN`, or one made on first start and kept (owner-only) in
/// the data dir, so sessions survive restarts. It goes in a URL and a cookie, so it's
/// letters, digits, `-` and `_` only.
fn token(dir: &Path) -> std::io::Result<String> {
    if let Some(t) = env("KALYPSO_TOKEN") {
        if t.len() < 16 || !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            return Err(std::io::Error::other("KALYPSO_TOKEN needs at least 16 characters, all letters, digits, - or _"));
        }
        return Ok(t);
    }
    let path = dir.join("server-token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        if !t.trim().is_empty() {
            return Ok(t.trim().to_string());
        }
    }
    let t: String = rand::random::<[u8; 32]>().iter().map(|b| format!("{b:02x}")).collect();
    let mut file = std::fs::OpenOptions::new();
    file.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    std::io::Write::write_all(&mut file.open(&path)?, t.as_bytes())?;
    Ok(t)
}

/// Ctrl-C, or SIGTERM from `docker stop` (as PID 1 in a container, nothing else would stop us).
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    let _ = tokio::signal::ctrl_c().await;
}
