//! What a sandbox backend must do. KALYPSO sits on top of existing tools
//! (Docker/Podman today; Microsandbox, E2B and Quicksand next), so everything
//! engine-specific lives behind this trait. Namespaces, the vault, policies,
//! budgets and IPC never talk to an engine directly.

use std::pin::Pin;

use async_trait::async_trait;
use futures_util::stream::BoxStream;
use serde::Serialize;
use ts_rs::TS;

use super::{NewSandbox, SandboxStatusEvent};
use crate::error::{KalypsoError, Result};

/// A provider as the UI sees it: shown in the New sandbox form.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ProviderInfo {
    /// Stored on each sandbox (`runtime` column): "docker", "podman", "microsandbox"…
    pub kind: String,
    pub label: String,
    /// "container", "microvm" or "vm".
    pub isolation: String,
    pub network_modes: Vec<String>,
    pub resource_limits: bool,
    /// Runs somewhere else (hosted); costs and latency apply.
    pub remote: bool,
}

/// What a sandbox is using right now, for monitoring (#21).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SandboxStats {
    /// CPU in use, in percent of one core (two busy cores are 200).
    pub cpu_pct: f64,
    /// Memory in use, in bytes, without the page cache.
    pub mem_bytes: u64,
}

/// A running command's stdout and stdin, for byte streams such as port forwards.
pub struct ExecStream {
    pub output: BoxStream<'static, std::io::Result<Vec<u8>>>,
    pub input: Pin<Box<dyn tokio::io::AsyncWrite + Send>>,
}

/// A sandbox is identified by its namespace and KALYPSO id; each provider maps
/// that to its own handle (container name, VM id, remote sandbox id).
#[async_trait]
pub trait SandboxProvider: Send + Sync + 'static {
    fn info(&self) -> ProviderInfo;

    /// Whether this provider owns sandboxes recorded with `kind`.
    fn handles(&self, kind: &str) -> bool {
        self.info().kind == kind
    }

    /// For tests and engine-specific diagnostics only.
    fn as_any(&self) -> &dyn std::any::Any;

    /// Set up what isolates a namespace (e.g. its internal network). Idempotent.
    async fn prepare_namespace(&self, ns: &str) -> Result<()>;
    /// Undo `prepare_namespace`. Idempotent.
    async fn teardown_namespace(&self, ns: &str) -> Result<()>;

    /// Create the sandbox, stopped and hardened. Returns the provider's handle.
    async fn create(&self, ns: &str, id: &str, spec: &NewSandbox) -> Result<String>;
    async fn start(&self, ns: &str, id: &str) -> Result<()>;
    async fn resume(&self, ns: &str, id: &str) -> Result<()>;
    async fn pause(&self, ns: &str, id: &str) -> Result<()>;
    async fn stop(&self, ns: &str, id: &str) -> Result<()>;
    /// Delete the sandbox and its storage. Succeeds if it is already gone.
    async fn remove(&self, ns: &str, id: &str) -> Result<()>;
    /// "running", "paused" or "stopped".
    async fn status(&self, ns: &str, id: &str) -> Result<&'static str>;

    /// Run a command as root and collect its output, or start it in the background with `detach`.
    /// These are KALYPSO's own commands; agents choose their user through the supervisor.
    async fn exec(&self, ns: &str, id: &str, cmd: &[&str], detach: bool) -> Result<(i64, String)>;
    /// Run a command with `input` on stdin, so data never appears in its arguments.
    async fn exec_with_stdin(&self, ns: &str, id: &str, cmd: &[&str], input: &[u8]) -> Result<i64>;
    /// Run a command and hand back its stdin/stdout as a live byte stream.
    async fn open_stream(&self, ns: &str, id: &str, cmd: &[&str]) -> Result<ExecStream>;

    /// An interactive terminal running `cmd` with a TTY: stdin in, everything the
    /// terminal shows out. Returns the stream and a handle for [`Self::resize_tty`].
    async fn open_tty(&self, _ns: &str, _id: &str, _cmd: &[&str], _cwd: &str, _rows: u16, _cols: u16) -> Result<(ExecStream, String)> {
        Err(crate::error::KalypsoError::Runtime(format!("{} sandboxes don't support terminals yet", self.info().label)))
    }

    async fn resize_tty(&self, _handle: &str, _rows: u16, _cols: u16) -> Result<()> {
        Ok(())
    }

    /// A long-running process without a TTY: stdin in, stdout and stderr out (in
    /// order of arrival). Returns the stream and a handle for [`Self::exit_code`].
    async fn open_process(&self, _ns: &str, _id: &str, _cmd: &[&str], _cwd: &str, _env: &[String]) -> Result<(ExecStream, String)> {
        Err(crate::error::KalypsoError::Runtime(format!("{} sandboxes can't run agents yet", self.info().label)))
    }

    /// The exit code of a process from [`Self::open_process`] or [`Self::open_tty`],
    /// or `None` while it is still running.
    /// Like `open_process`, but as `user` ("uid" or "uid:gid") with no stdin. The secret
    /// gateway (#87) runs approved commands this way, as a user the agent isn't.
    async fn run_as(&self, _ns: &str, _id: &str, _cmd: &[&str], _cwd: &str, _env: &[String], _user: &str) -> Result<(ExecStream, String)> {
        Err(KalypsoError::Invalid("this sandbox provider can't run commands as another user".into()))
    }

    async fn exit_code(&self, _handle: &str) -> Result<Option<i64>> {
        Ok(None)
    }

    /// CPU and memory in use, or `None` when the provider can't tell.
    async fn stats(&self, _ns: &str, _id: &str) -> Result<Option<SandboxStats>> {
        Ok(None)
    }

    /// The sandbox's address on its namespace network, if it has one.
    async fn address(&self, ns: &str, id: &str) -> Result<Option<String>>;

    /// Whether the backend still answers. Asked every few seconds while it is connected.
    async fn alive(&self) -> bool {
        true
    }

    /// Status changes for KALYPSO sandboxes, whoever caused them. Ends if the backend disconnects.
    fn watch(&self) -> Result<BoxStream<'static, SandboxStatusEvent>>;
}
