# KALYPSO — Architecture

KALYPSO is a desktop workspace for running and supervising AI agents. You use it to manage sandboxes, secrets, agents, budgets, guardrail policies, skills and MCP servers, links to outside tools (Obsidian, Notion, wikis, any MCP or REST API), and the links between agents. A built-in browser and phone preview sit next to all of it, and namespaces separate one workspace from another.

Status: **UI prototype** (mock data in `src/mock.ts`). This document is the plan for turning it into the real application.

---

## 1. Goals and non-goals

**Goals**
- A native desktop app (Linux, Windows, macOS). It is not a website or a hosted service. The same core can also run headless (`kalypso-server`, in a container or not), serving its UI to a browser for one person (§4.21).
- **Namespaces are the security boundary.** Two namespaces can't see each other's network, secrets, browser cookies or budget.
- Real enforcement, not just dashboards. A budget limit pauses agents, a policy blocks an action before it runs, a secret scope decides what gets injected, and a network setting decides which packets leave.
- KALYPSO connects to the tools you already use. Any wiki or notes app can become a shared long-term memory for agents (a "brain").
- **Code only when asked.** The UI shows outcomes and status first. Configs, manifests and diffs stay hidden until the user expands them or turns on "Show code" globally.
- A polished product feel. Black and violet *Void* is the default theme, with an animated web of nodes in the background. The other themes are *Dark Blur* (frosted glass), *Cappuccino*, *Blossom* (girls), *Ocean* (boys) and *Daylight*.

**Non-goals (v1)**
- Multi-user or team servers. The design leaves room for them (§9).
- Hosting models. KALYPSO calls providers' APIs and does not run models itself.

---

## 2. Big picture

```
┌──────────────────────────── KALYPSO.app (Tauri 2) ────────────────────────────┐
│                                                                                │
│  React UI (webview)                                                            │
│  ├─ Shell: sidebar · namespace switcher · theme · "show code"                  │
│  ├─ Views: Overview Agents Sandboxes Connections Secrets Budget Registry ...    │
│  └─ Child webviews: Browser tabs · Phone preview  (one data dir per namespace) │
│            │  invoke() / events                                                │
│  ──────────┼──────────────────────────────────────────────────────────────    │
│  Rust core │                                                                   │
│  ├─ ipc      typed commands, per-namespace authorisation                       │
│  ├─ ns       namespace registry, isolation resources                           │
│  ├─ store    SQLite (sqlx) + migrations                                        │
│  ├─ vault    secrets: XChaCha20-Poly1305, per-ns keys, master key in keychain  │
│  ├─ sandbox  Docker/Podman (bollard) · Firecracker (later)                     │
│  ├─ agents   supervisor + runtime adapters                                     │
│  ├─ gateway  local LLM proxy → metering, budgets, key injection                │
│  ├─ mesh     agent-to-agent bus, tunnels (WireGuard/SSH/relay)                 │
│  ├─ registry skills + MCP servers, health checks                               │
│  ├─ policy   guardrail engine: rules → checks at every enforcement point       │
│  ├─ connect  integrations (Obsidian, Notion, GitHub, REST…) → MCP servers      │
│  └─ events   tokio broadcast → UI live updates                                 │
└──────────────┬───────────────────────────┬────────────────────────────────────┘
               │ Docker socket             │ HTTPS
        ┌──────▼───────┐            ┌──────▼──────────┐
        │ ns-work net  │            │ Model providers  │
        │ ┌──────────┐ │            │ (Anthropic, …)   │
        │ │ sandbox  │─┼── gateway ─┤                  │
        │ │ + agent  │ │            └──────────────────┘
        │ └──────────┘ │
        └──────────────┘
```

All privileged work runs in one Rust process. The UI never holds raw secret values, except for a short window after the user explicitly clicks "Reveal".

---

## 3. Technology choices

| Concern | Choice | Why |
|---|---|---|
| Shell | **Tauri 2** | Native binary of about 10 MB, Rust backend, OS webview, multi-webview support for the browser |
| UI | React 18 + TypeScript + Vite | Already used by the prototype |
| State (UI) | Reducer store → later TanStack Query over IPC | Prototype store maps 1:1 to IPC commands |
| Persistence | SQLite via `rusqlite` (bundled) | Single file, embedded migrations (`PRAGMA user_version`), works offline, no build-time database |
| Secrets | `chacha20poly1305` + `keyring` crate | Encryption at rest; master key kept in the OS keychain |
| Containers | `bollard` (Docker API), Podman via its Docker-compatible socket | Same code path for both |
| MicroVMs | Firecracker (Linux only, phase 4) | Stronger isolation for untrusted code |
| Agent bus | Embedded NATS (`async-nats` + `nats-server` sidecar), one account per namespace | Pub/sub and request/reply, subject ACLs give namespace isolation |
| Tunnels | `boringtun` (userspace WireGuard), SSH (`russh`), optional cloudflared | No root needed for the default path |
| Async | `tokio` | — |

---

## 4. Components

### 4.1 Namespaces (isolation boundary)

Creating a namespace `X` creates:

| Resource | Isolation |
|---|---|
| Docker network `kalypso-ns-X` (internal, no default route) | Sandboxes in different namespaces can't reach each other |
| Vault data key `K_X`, wrapped by the master key | A leaked row from another namespace can't be decrypted with `K_X` |
| NATS account `X` | Agents can only publish and subscribe inside their own account |
| Webview data dir `…/profiles/X/` | Separate cookies, storage and logins in the browser and phone panels |
| Budget record | Its own spending limit |
| Gateway virtual keys tagged `ns=X` | Spend is charged to the correct namespace |

Every IPC command takes `ns` as its first argument. The `ipc` layer checks that each referenced entity belongs to `ns` before the command reaches any service, so a buggy view can't cross namespaces. Switching namespaces in the UI remounts the views; the prototype already does this with `key={state.ns}`.

### 4.2 Secrets vault
- Master key: 256-bit random, stored in the OS keychain (`keyring`). If no keychain service is reachable (headless Linux, WSL), it falls back to a `master.key` file in the app data dir with mode 0600; a passphrase-derived key (Argon2id) is planned as an alternative. The status bar shows which is in use.
- Each namespace has its own data key, encrypted ("wrapped") with the master key. Each secret is stored as `nonce ‖ ciphertext` in SQLite.
- **Delivery to agents:** when a sandbox starts, the vault decrypts the secrets the agent is allowed (namespace scope plus explicit agent grants). It mounts them as files in a tmpfs at `/run/kalypso/secrets/`, never as environment variables of the sandbox.
- **Model API keys never enter sandboxes.** Agents call the gateway (§4.5) with a per-agent virtual key, and the gateway adds the real provider key.
- **On-request secrets (secret gateway, #87).** Secrets with the `on-request` scope are never delivered at start. An agent runs `kx-secret run NAME --purpose "…" -- <command>` (in the agent runner image), which calls `POST /_kalypso/secrets/run`.
  - **Socket only.** That route is only on the gateway's Unix socket, never on the TCP port.
  - **Decision.** The policy engine checks the request: a `secret_request` spec, plus every other spec against the command. A request no policy matches always asks the user. Approvals can be remembered for the sandbox's current key.
  - **Run.** KALYPSO then runs that command itself through the engine's exec API:
    - as a fresh uid for each grant (20000+, group root), with no capabilities
    - with the secret only in that process's environment
    - with its output streamed back to the agent, the value replaced by `‹NAME›` even across chunk boundaries
  - **Why the agent can't read it.** Reading another uid's `/proc/<pid>/environ`, or tracing it, needs `CAP_SYS_PTRACE`, which every sandbox process lacks, so the agent can't read the value even as root.
  - **End and cleanup.**
    - The grant ends when the command exits, at its TTL (10 s to 1 h, default 15 min), on revoke, or when `kx-secret` disconnects. Its processes are then killed by its own uid, the only one allowed to signal them.
    - Files it left holding the value (under `/work`, `/tmp`, `/var/tmp` and `/dev/shm`) are removed, and the removal is audited.
  - **Model calls.** While a grant is live, model calls through the gateway that contain its value are refused.
  - **No values at rest.** The value is decrypted only to start the command and kept in zeroized memory. `secret_grants` records the command, purpose, outcome and leaks, never the value.
  - **Audit entries:** `secret.request`, `secret.grant`, `secret.deny`, `secret.run`, `secret.expire`, `secret.revoke`, `secret.leak`, `secret.leak_blocked` and `secret.throttle`.
  - **Limits.** A sandbox key may make at most 10 requests per 10 minutes and run 2 grants at once.
  - **What it can't stop:** the approved command is code the agent may have written. Approve commands, not just secrets; network egress rules (§4.3) limit where a hostile command could send the value.
- Revealing a secret in the UI requires a recent OS authentication (Touch ID, Windows Hello or polkit) when that's available. Every reveal is written to the audit log.

### 4.3 Sandboxes
- **Providers.** KALYPSO builds on existing sandbox tools rather than being one. Every engine sits behind the `SandboxProvider` trait (`src-tauri/src/sandbox/provider.rs`), which covers:
  - namespace preparation and teardown;
  - create, start, resume, pause, stop and remove;
  - status;
  - exec (with stdin or as a live stream);
  - address lookup and status events.

  Each provider also describes itself (`ProviderInfo`: isolation level, supported network modes, limits, hosted or local), and the New sandbox form lists what is installed. Each sandbox records its provider in the `runtime` column.
  - **Docker/Podman** (`oci.rs`): the default, done.
  - **Microsandbox** (#48): microVMs on Linux and macOS.
  - **E2B** (#49): hosted or self-hosted microVMs.
  - **Quicksand** (#50): full VMs, including Windows.

  Secrets delivery, port forwarding, policies and budgets work the same for every provider.
- `SandboxSpec { runtime, image, cpu, mem_mb, network: isolated|namespace|internet, mounts, ports }`.
- **Docker/Podman.** Containers are labelled `kalypso.ns=X` and `kalypso.sandbox=<id>`. They run with a read-only root filesystem plus a writable `/work` volume, `--cap-drop=ALL`, `no-new-privileges` and a seccomp profile.
- Network modes:
  - `isolated`: no network at all.
  - `namespace`: joins `kalypso-ns-X` only.
  - `internet`: out only through KALYPSO's egress proxy (`src-tauri/src/egress.rs`, #33). The sandbox sits on `kalypso-eg-X`, an internal network with no route out, next to the namespace's egress relay (`egress.kalypso:3128`, a pinned socat container) that forwards to the proxy: through its socket on local engines (a folder never mounted into sandboxes), its loopback port on VM engines. The sandbox gets `HTTP(S)_PROXY` with its own credentials (an HMAC of its id under a secret in settings), so the proxy knows which sandbox asks; it also refuses sandboxes that aren't in `internet` mode. Every host goes through the same policy check as a tool call (`kind: network`), so a `host` policy's allow-list applies, blocked hosts get a 403 with the reason, and "Ask before new hosts" holds the connection until you answer. Decisions are remembered per sandbox and host (10 minutes allowed, 30 seconds refused). Programs that ignore the proxy settings have no route out. Sandboxes made before #33 keep their old network until recreated.
- Port forwarding to `localhost`, so the Phone and Browser panels can show an app an agent is building.
- **Firecracker** (phase 4): same spec, run as a microVM through `firecracker-go-sdk` or a direct API client. Linux only; the option is hidden on other platforms.
- The UI gets live status from the Docker events stream, sent as `sandbox://status` events.

### 4.4 Agents and the supervisor
An agent is a record in the `agents` table (name, role, runtime, model, sandbox, command, restart policy, `max_restarts`, `max_turns`), plus a **runtime adapter** (`src-tauri/src/agent/runtime.rs`):

```rust
#[async_trait]
trait AgentRuntime {
    fn kind(&self) -> &'static str;
    async fn start(&self, ctx: &AgentCtx<'_>) -> Result<Run>; // event stream, stdin, exec handle, pid file
    fn encode(&self, message: &str) -> Vec<u8>;              // one message as bytes on stdin
}
```

Adapters:
1. **Command** (done): any program run in the sandbox through the provider's `open_process`. Each line it prints is a transcript event, and each message is written to its stdin as one line. The wrapper writes the PID to `/tmp/.kalypso-agent-<id>.pid`, so the supervisor can signal it.
2. **Claude Agent SDK** (done): sandboxes run the agent runner image (`ghcr.io/kalyppso/agent-runner`, source in `runner/agent-sdk`). `runner.mjs` drives the SDK, with these details:
   - **Model calls** go through the gateway socket via a loopback shim, using the sandbox's virtual key.
   - **Every tool call** first goes through a `PreToolUse` hook that asks `POST /_kalypso/policy/check`. A denied call does not run and Claude gets the reason. Approvals hold the call. If KALYPSO is unreachable, the call is denied.
   - **The first message** is the agent's task. Later messages arrive on stdin, as JSON lines.
   - **Output** is JSON lines, shown as typed transcript events: text, tool, output, policy, result and error.
   - **`max_turns`** is passed to the SDK as model turns per task.
   - **`effort`** (`low` to `max`, empty for the model's default) is passed as `KALYPSO_EFFORT` and set as the SDK's `effort`. It is fixed for a run: changing effort mid-conversation invalidates the prompt cache. The OpenAI-compatible runner sends it as `reasoning_effort` to OpenAI and `reasoning.effort` to OpenRouter (capped at `high`), and to no one else until provider profiles (#138).
   - **After a restart**, the agent resumes its conversation from `/work/.kalypso/agents/<id>/`. Its first task (`command`) is delivered once per conversation (`agents.task_sent`), so a crash or a KALYPSO restart that resumes the conversation doesn't redo it; a new conversation, or a changed first task, delivers it again.
   - **A finished task** leaves the agent running, "waiting for a message".
3. **Claude Code** (#15, done): `claude-code.mjs` runs Claude Code itself headless (`claude -p --output-format stream-json`) in the same runner image, which carries the native CLI that ships with the Agent SDK. Model calls go through the gateway with the sandbox's key. Every tool call passes a `PreToolUse` hook (`kx-hook.mjs`) that asks the runner, which asks the policy engine; if either can't be reached, the call is denied. Skills, MCP servers and instructions are set up as for the SDK runner (`claude-common.mjs`). `runtime.rs` maps the stream to transcript events: init and retries as status lines, text, tool calls, tool output, compaction, and a result. A run that stopped short is an error first, so the Board fails it instead of sending it to review.
4. **Any OpenAI-compatible model** (done): `openai.mjs` in the same runner image, for OpenAI, OpenRouter, Ollama, vLLM and others. The agent's model is `provider/model`, never `anthropic/…`: Anthropic's OpenAI-compatible endpoint has no prompt caching and ignores effort, so Claude models are refused here and run on the Claude runtime; calls go through the gateway's `/<provider>/chat/completions` with the sandbox's key, and it has its own small tool set (`bash`, `read_file`, `write_file`, `edit_file`, `list_files`), each call checked by the policy engine first. Same events and stdin as the Claude runner.

The **supervisor** (`agent/supervisor.rs`) owns every live run:
- **Runs.** Each start is a row in `agent_runs` (attempt, exit code, outcome: running, exited, crashed or stopped, and a reason). Its output, inputs and status changes go to `agent_events`, and are forwarded live as the `agent://update` event.
- **Restarts.** The policy is `never`, `on-failure` (the default) or `always`. Backoff doubles from 1 s up to 30 s. After `max_restarts` restarts the agent is marked `failed`, with the reason, for example "gave up after 3 restart(s); last run crashed (exit 137)".
- **Turns.** On the command runtime, a message past `max_turns` stops the agent with "reached its limit of N turns". On the model runtimes `max_turns` is model turns per task: 0 means no limit on Claude and 200 on OpenAI-compatible. Agents kalypso creates get 100 per task unless it asks for another limit (at most 500).
- **Pause and resume** send SIGSTOP and SIGCONT. **Stop** sends SIGTERM, then SIGKILL after 5 s. Stopping or deleting a sandbox stops its agents first.
- **Budgets.** When the gateway refuses a call with `budget_exceeded`, it reports the block, and the supervisor pauses the running agents in that key's sandbox with the reason "budget: …". A namespace-wide limit (the monthly limit or a `namespace` rule) pauses every running agent in the namespace at once, so none keeps running tools while the others wait.
- **The master agent (kalypso).** It manages the namespace's other agents with `kx-agent`, served on the sandbox socket at `/_kalypso/agents*` (list, create, send, wait, log, start, stop, delete) and `/_kalypso/memory*` (its memories, with ids), for the namespace's master only and audited under its name. It may have up to `MAX_WORKERS` (8) agents of its own (`agents.created_by = 'kalypso'`); the user's agents don't count. A `send` returns the answer to that message, even when earlier messages are still queued (answers are matched by counting messages and results after the message's input line). `kx-agent` waits 100 s by default, under the shell tool's 120 s limit on both runtimes, and says when work is still going. Stopping kalypso, or starting a new chat, cancels its unfinished plan steps and stops the agents it made, unless the user turns that off in Chat settings.
- **App restarts.** Runs still marked running when KALYPSO quit are closed as stopped ("KALYPSO restarted").

### 4.5 Model gateway (budget enforcement)
A local HTTP proxy (`src-tauri/src/gateway/`) that every model request goes through. It listens on `127.0.0.1:47821` (or a free port) for tools on the host, and on `<app data>/run/gateway.sock` for sandboxes.
- **Providers** (`src-tauri/src/providers.rs`): Anthropic, OpenAI, Google Gemini, Mistral, DeepSeek, xAI, Groq, OpenRouter, Together, Fireworks, Cerebras, and Ollama, LM Studio and vLLM on this machine are known, with their base URLs, so connecting one is pasting a key (Settings → Models, or Ask's "Connect a model"). Anything else that speaks the OpenAI chat API is added with its own base URL. A provider's model list comes from its own `/models`, which also tests the key. Claude models run on the Claude runtime; every other provider's run on the OpenAI-compatible one as `provider/model`, and changing an agent's model moves it between the two.
- **Routes** mirror each provider SDK's base URL: `/<provider>/<path>` goes to `<PROVIDER>_BASE_URL/<path>`. `anthropic` (Messages API) and `openai` have built-in base URLs; any other OpenAI-compatible provider (OpenRouter, Ollama, vLLM, …) works once its `<PROVIDER>_BASE_URL` is set.
- **Keys.** Provider keys (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `<PROVIDER>_API_KEY`) are namespace secrets with the `gateway` scope: the gateway decrypts them per request and they are never delivered into a sandbox. Callers present a KALYPSO virtual key (`kx_…`, stored only as a SHA-256 hash) in `x-api-key` or `Authorization: Bearer`; the gateway resolves it to its namespace and swaps in the real key.
- **Sandboxes.** On every start (and secret refresh) a sandbox gets a fresh key in `/run/kalypso/secrets/KALYPSO_GATEWAY_KEY`; the previous one is revoked. On Linux engines the socket folder is bind-mounted read-only at `/run/kalypso/gateway`, so even a sandbox with no network can call `http://gateway.kalypso/anthropic/v1/messages` with `curl --unix-socket /run/kalypso/gateway/gateway.sock`. SDKs that only speak TCP need a loopback shim inside the sandbox; the agent runner image ships one (§4.4). Engines that run in a VM (Docker Desktop on Windows, macOS or Linux, and Podman machine) can't share host sockets. There, each sandbox reaches the gateway through a **relay**:
  - **The relay:** one small container per namespace (`kalypso-gw-<ns>`, `alpine/socat` pinned, read-only, no capabilities, 32 MB). It forwards to a dedicated sandbox listener on the host (`127.0.0.1:47822`, or a free port), via `host-gateway`.
  - **The network:** each sandbox gets a private internal network (`kalypso-gw-<ns>-<id>`) shared only with the relay, which it reaches as `http://gateway.kalypso:8080`. The sandbox sees this as `KALYPSO_GATEWAY_URL`. In the isolated mode that is the sandbox's only network, so it still has no internet and can't see other sandboxes.
  - **Same routes as the socket:** the sandbox listener serves exactly what the socket serves, including the secret gateway (#87). The host TCP port for tools still doesn't serve the secret gateway.
  - **Recovery:** the relay is recreated on demand (engine restart, new port) and rejoins every sandbox network of the namespace. Removing a sandbox removes its network, and removing the namespace removes the relay.
  - **Overrides:** `KALYPSO_GATEWAY_TRANSPORT=relay|socket` forces the choice.
- **Metering.** Responses stream back unchanged while the gateway reads `usage`: JSON bodies; Anthropic SSE `message_start` and `message_delta` (running totals); OpenAI `usage` chunks (the gateway sets `stream_options.include_usage` on streamed Chat Completions) and Responses `response.completed`. Input, output, cache-write (5-minute and 1-hour) and cache-read tokens are priced from `<app data>/pricing.toml` (created with defaults, re-read when it changes) and written to `usage_events` with the namespace, source (sandbox or key label), model, status and latency. Models without a price are counted and flagged as unpriced.
- **Secrets stay out of model requests.** Before forwarding, the gateway replaces the value of every secret sandboxes can read (scopes `namespace` and `agent`) with `[secret NAME hidden by KALYPSO]`, found as written or as escaped inside a JSON string, and records `secret.redacted` in the audit log; if it can't check, the request is refused. Values shorter than 6 characters aren't matched. A value an agent transforms first (encoded, split, reversed) isn't recognised, so this is a safety net, not a replacement for on-request secrets, whose values never enter a sandbox and whose appearance in a request blocks it.
- **Budgets.** Before forwarding, the gateway checks the namespace's monthly limit and every budget rule that applies to the request's key (§4.14). A paused request gets HTTP 402 with `budget_exceeded` and a message saying which cap was hit and when requests resume; it is recorded in `usage_events` but never forwarded. A downgrade rewrites the request's `model` only for a request that opens a conversation (no assistant turn in `messages`); a conversation already under way keeps its model, because switching would re-write its whole history to a new cache and drop its thinking. Alerts and hits become desktop notifications, once per period.

### 4.6 Links (#23)
- **What a link is** (`src-tauri/src/links.rs`, table `connections`, migration 0030): permission for one agent to message another (both ways unless one-way), or a reachability watch on a `host:port` elsewhere. Links are made on the Links page and stay inside their namespace.
- **Messaging:** messages go through KALYPSO, not a direct network path. `POST /_kalypso/links/{agent}/message` (the CLI: `kx link send AGENT "message" [--wait S]`) takes the same path as kalypso's `kx agent send` (`gateway::agents::deliver`): the target starts if needed, gets the message, and the sender can wait for its answer. Without a link the request is refused, and the agent is told not to look for another way. `GET /_kalypso/links` (`kx link list`) lists whom an agent can reach, and each agent's prompt names them.
- **Health:** a heartbeat every 10 s (`events::spawn_links`) checks every link and writes status, latency and the reason it's down. An agent link is up when both agents' sandboxes are running; a remote link is up when a TCP connection opens within 3 s. A change of state is sent as `links://changed`, so a broken link shows within about 20 s.
- **Later:** tunnels to other machines (WireGuard or SSH) and a relay for peers behind NAT. The `kind` and `protocol` recorded on a link are for those.

### 4.7 Skills and MCP registry
- **Skills** (`src-tauri/src/skills.rs`, tables `skills` and `agent_skills`) are a `SKILL.md` per skill, kept per namespace, added in Toolkit by pasting or uploading it (name and description come from its front matter). Each goes to every agent, chosen agents, or kalypso only. At each start the supervisor passes the agent's skills as `KALYPSO_SKILLS`: the Claude runner writes them to the agent's own config folder (`$CLAUDE_CONFIG_DIR/skills/<name>/SKILL.md`, loaded through the `user` setting source) and enables exactly those with the SDK's `skills` option; the OpenAI-compatible runner writes them to its state folder and lists them in its instructions to open when a task matches. Skill files are readable by the agent, so they never hold secrets. Scanning before install is #152.
- **An agent's page** shows everything it gets in one place (secrets, prompts, MCP servers, skills), each removable, with + Add and "New…" to make one for that agent. Secrets reach a running agent at once; the rest apply from its next start, with a Restart button.
- **MCP servers** (`src-tauri/src/mcp.rs`, tables `mcp_servers` and `mcp_agents`) are kept per namespace, managed in Toolkit, and come in two kinds:
  - `stdio` servers run *inside* the agent's sandbox, started by its runner, so their filesystem and network access are the sandbox's.
  - `http` and `sse` servers are reached from the sandbox: through the namespace network, or the egress proxy and its allow-list for `internet` sandboxes (#33).
- Each server goes to every agent, chosen agents, or kalypso only, and can be switched off. At each start the supervisor builds the agent's config (`mcp::config_for`) and passes it as `KALYPSO_MCP`; the Claude runner hands it to the SDK as `mcpServers`.
- Environment variables and headers can name a secret (`{"secret": "NAME"}`) instead of a value. The runner reads it from the secrets delivered to that sandbox when it starts, so values never sit in the server's config or the agent's prompt; a server whose secret isn't delivered is skipped with a note in the transcript.
- Every tool call a server serves is checked against the namespace's rules (`kind: "mcp"`), like any other tool call.
- Not yet: MCP for agents on the OpenAI-compatible runtime, and a health checker calling `tools/list`.

### 4.8 Integrated browser
- Each tab is a Tauri 2 **child webview** placed in the content area (`Window::add_child`, behind the `unstable` feature). Unlike the prototype's iframe, it can't be blocked by `X-Frame-Options`.
- The webview data directory is set to `profiles/<ns>`, which keeps browser profiles separate per namespace.
- **Agent control (opt-in):** the core exposes a "browser" MCP server backed by the active namespace's webview. Its tools are navigate, click, type, read DOM and screenshot. A banner shows whenever an agent is driving the browser.

### 4.9 Phone panel
- **v1 (prototype direction):** a device-frame child webview with a mobile user agent and viewport presets. It's meant for previewing what agents build, usually through a sandbox's forwarded port.
- **Later:** mirror a real Android device or emulator via `scrcpy`, embedded as a video stream, with `adb` exposed as an MCP tool so agents can test on real devices.
- **Optional:** a telephony adapter (Twilio) so agents can place calls or send SMS, with every action gated by user approval.

### 4.10 Appearance
- Defaults: **Black** (pure `#000`) and **White** (pure `#fff`), with a purple accent as the only colour. Status uses the same palette: purple for healthy, grey for warning, inverted badges for errors.
- **Custom** theme: the user picks background, text and accent colours. Every other surface (borders, hover, muted text) is mixed from those with `color-mix`, so any combination stays consistent. A contrast check warns below 4.5:1, and button text switches between black and white automatically for the chosen accent.
- **Fonts**: seven bundled fonts (Geist, Inter, Manrope, DM Sans, IBM Plex Sans, Space Grotesk, JetBrains Mono) work offline. Any font installed on the computer can also be used by name. There are three UI sizes.
- Appearance belongs to the user account and is stored in `settings`, so it follows the user across machines once sync exists (phase 5).

### 4.11 "Code only when asked"
- One component (`CodeReveal`) is the only way code appears in the UI.
- There is a global "Show code" toggle in the top bar and in Settings, plus a reveal button on each block.
- Agent transcripts collapse tool inputs and outputs and file diffs into summaries such as "edited 3 files (+42 −7)". The full code is one click away.

### 4.12 Policies (guardrails)
Users write a policy in plain language ("Never force-push to main"). It is stored together with a **spec**, a rule the engine can check, which stays hidden unless code is requested. A policy has:
- **enforcement:** `block`, `approve` (ask the user) or `warn`
- **scope:** one namespace, or `*` for every namespace
- **targets:** all agents, or a list of agents
- **category:** filesystem, network, git, secrets, spend, comms, deploy or custom

**Enforcement points.** Each policy is checked at the place where the action can actually be stopped:

| Point | What it sees | How |
|---|---|---|
| Agent runtime hook | Every tool call (bash, edit, MCP tool, browser) *before* it runs | Claude Agent SDK `PreToolUse` hook / permission callback → `policy.check()` over a Unix socket |
| Model gateway (§4.5) | Every model request and its cost | Spend and runaway-run rules; secret-value scanning on prompts and outputs |
| Egress proxy | Every outbound host | Domain allow-list rules; `approve` turns into an approval prompt |
| Mesh (§4.6) | Agent-to-agent messages | Secret scanning; communication rules |

**Evaluation** (`src-tauri/src/policy.rs`). A policy's spec is one of:
- `command`: regexes matched against shell commands.
- `path`: globs of allowed or denied paths. Paths are resolved (`..`, relative to `/work`) before matching, so `/work/../etc/passwd` is judged as `/etc/passwd`.
- `host`: allowed or denied hosts, with `*.example.com` for subdomains.
- `secrets`: any of the namespace's secret values appearing in the call.
- `cost`: a per-call limit.
- `text`: plain language only, checked by the judge: a small, fast model given the action and the rule. Each namespace can pick its model in Settings, a local one included; by default it is Claude Haiku or GPT-4.1 mini, whichever has a key. Its calls are metered as `policy judge` and count toward budgets, and a verdict is remembered for identical calls within a run. It **fails closed**: if it times out, has no key or the budget is reached, the rule counts as tripped.

Checks run in Rust, block before approve before warn.

**Check endpoint.** Agent runtimes call `POST /_kalypso/policy/check` on the gateway (TCP or the sandbox socket, authenticated with the sandbox's gateway key) with the tool call before running it, and get `allow` or `deny` with a reason to show the agent.
- `approve` holds the response, shows an approval prompt in the app plus a desktop notification, and waits for the user. With no answer in 10 minutes the call is denied.
- An approval can be remembered for the rest of the run (the life of the gateway key).

Every decision except a silent allow goes to `policy_events`, which feeds the enforcement log in the UI, with secret values masked.

**Defaults.** Every namespace starts, once, with:
- never reveal secrets
- stay inside `/work` and `/tmp`
- no force-push to main or master
- ask before contacting a host outside a short list of common ones

Deleting a default is respected. Spend and runaway runs are handled by budgets (§4.14).

### 4.12a Agent memory (#129)
- **Store:** `memories` (migration 0029 adds `scope`, `agent_id`, `abstract`, `updated_at`, `recalled`) with an FTS5 index (`memories_fts`, porter stemming) kept current by triggers (`src-tauri/src/memory.rs`).
- **Scopes:** `namespace` memories are shared by every agent in the namespace. `agent` memories (`--private`) stay with the agent that saved them, and other agents can neither see nor change them. The user sees and edits all of them on the **Memory** page.
- **Small at start:** a run isn't given every memory. Its prompt gets the instructions and an index of up to 30 one-line abstracts with ids (at most 3,000 characters): those matching the agent's role and first task first (BM25), then the most recalled and most recent. The agent reads one in full with `kx memory recall ID`, or searches with `kx memory recall "words"`.
- **Recall:** BM25 over text and abstract. It finds exact identifiers and paths (`STRIPE_TEST_KEY`) and word forms (deploys → deploy). Semantic search with a local embedding model, merged with BM25, is the next step.
- **Clean writes:** saving something whose words mostly match a memory the agent can see in the same scope (70% or more) updates that memory instead of adding a near-copy. Every change is audited.
- **Routes:** `/_kalypso/memory` (list, save), `/_kalypso/memory/recall?q=`, `/_kalypso/memory/{id}` (update, forget). They're served on the sandbox socket to any agent. The agent is identified by its sandbox key and, when several share a sandbox, the `x-kalypso-agent` header the CLI sends. Chat settings → Memory turns memory off for every agent.
- **Graph:** the Memory page's Graph view (`memory_graph`, the user's own command; agents recall instead) links memories that share uncommon words (IDF-weighted, the 3 strongest links per memory, score 0.12 or more) and each agent to what it saved, up to 400 memories. The view groups linked memories into labelled topics; above 250 memories, zoomed out, each topic is one bubble and clicking it opens its memories.
- **A repository's own instructions:** `AGENTS.md` reaches the prompt on both runtimes. `CLAUDE.md` is read by the Claude SDK itself, and the OpenAI-compatible runner adds it too.

### 4.13 Integrations and brains
An integration connects an outside tool to a namespace. It always reaches agents **as an MCP server**, so it reuses the access model of §4.7.

| Kind | Transport |
|---|---|
| Obsidian | Vault folder mounted into permitted sandboxes, plus the Obsidian Local REST API plugin for search and links |
| Logseq, local folder | Folder mount plus a local BM25/embedding index |
| Notion, Confluence, Google Drive, GitHub, Linear, Slack | Their official or community MCP servers. The token comes from the vault |
| Any MCP server | Used as-is |
| REST / webhook | KALYPSO's OpenAPI→MCP bridge turns each endpoint into a tool |

- **Access** is either `read` or `read-write`, and is granted per agent. Write access is still subject to policies.
- **Brain flag.** Marking an integration as a brain gives every permitted agent a `memory` toolset (`recall`, `remember`, `link`) backed by that store. This gives agents shared long-term memory that persists across runs and that the user can read in their own app. With an Obsidian brain, for example, notes appear in the vault with `source: kalypso/<agent>` frontmatter.
- **Credentials** are vault secrets with `agent` scope, given only to the integration's MCP process, never to the agent itself.

### 4.14 Budget rules
`src-tauri/src/budget.rs`. Caps stack on top of the namespace's monthly limit (`budgets`, with a heads-up at `alert_at`, 80% by default):

- **Applies to:** the whole namespace, one sandbox or one gateway key (one agent once agents exist, #13).
- **Period:** a UTC day, a calendar month, or a run. A sandbox's run is the time since it last started, because every start mints a new gateway key; a key's run is its whole life.
- **When hit:** `pause` (HTTP 402 until the period resets), `downgrade` (new conversations are sent with a cheaper model; ones under way finish on theirs) or `alert` (a notification only).

The gateway (§4.5) checks the applicable caps before forwarding each request; when several are hit, the tightest one names the reason. Checks happen before a request is sent, so one request can take spend past a cap and the next one is stopped. Each hit and the monthly heads-up notify once per period (`budget_alerts`). The Overview and Budget page list everything currently paused and why.

### 4.15 Experience principles
- **Command menu (⌘/Ctrl-K)** for every navigation and action. Every action also has a keyboard path.
- **Calm by default.** Code, specs and diffs stay collapsed. The ambient web can be turned off and honours `prefers-reduced-motion`.
- **Motion.** Only `transform` and `opacity` are animated, with spring-like curves. Blur is limited to fixed layers, apart from the Dark Blur theme's glass cards.
- **Fonts are bundled** (Geist, Geist Mono, Fraunces, Space Grotesk, Nunito via `@fontsource-variable`), so the app looks the same offline.

### 4.16 Accounts and sign-in
- Sign-in options are **Google, GitHub and GitLab** (OAuth 2.0 / OIDC) and **email with password**.
- **Desktop OAuth flow:** KALYPSO opens the provider in the system browser, never in an embedded webview, so users can trust the page. It uses **PKCE** with a one-time loopback redirect (`http://127.0.0.1:<random>/callback`) and falls back to a `kalypso://auth` deep link (`tauri-plugin-deep-link`).
- **Identity service:** a small backend (or a hosted provider such as Supabase Auth or Clerk) issues the KALYPSO session. A desktop-only install can skip the account entirely and work offline.
- **Tokens:** session and refresh tokens are kept in the OS keychain, never in `localStorage`.
- **Linked accounts:** GitHub and GitLab OAuth grants can be reused, with the user's consent, as credentials for the matching integrations (§4.13). Their scopes are requested step by step: identity scopes at sign-in, repo scopes only when an integration is added.
- **Passwords:** hashed with Argon2id on the server, plus email verification and rate-limited sign-in.

### 4.17 Monitoring (#21, shown on Analytics)
- **Store:** per-minute buckets in SQLite (`metrics`, migration 0026, `src-tauri/src/metrics.rs`), one row per namespace, minute and key, kept 30 days by the data pruning job.
- **Where the numbers come from:**
  - **Counters, rolled up from the gateway's `usage_events` and from `agent_runs`:** requests, errors, tokens, cost and latency (average and p95), runs and crashes per minute. Rolling up rewrites a range from the source rows, so repeating it is harmless. At start, `backfill` catches up from the last bucket.
  - **Gauges, sampled every 15 s:** agents running and failed, sandboxes running, and CPU and memory summed over the namespace's running sandboxes from the engine's stats endpoint (CPU as `docker stats` computes it, memory without the page cache). Sampling runs on its own task, since each sandbox takes about a second.
- **Reading:** `metrics_query(ns, keys, minutes, points)` returns evenly spaced points, with `null` where nothing is known; `error_pct` is derived from errors and requests. The current minute is rolled up and sent on `metrics://tick` every 2 s, and the Analytics page re-reads its range on each tick while Live is on.
- **Not yet:** OpenTelemetry (OTLP) export.

### 4.17a Ask: chats, streaming and context (#88)
- **Chats** are stored per namespace (`src-tauri/src/chats.rs`, table `chats`, migration 0022). A chat is a stretch of the master agent's transcript: it begins at `since` and runs until the next chat begins, so starting one copies nothing (`chat_create` also starts a fresh conversation for kalypso). Chats can be renamed, archived (hidden from the list, still found by search), deleted with their part of the transcript, and searched by name and by what was said. Chats that older versions kept in the browser are imported once. `Ctrl/⌘ K` → New chat starts one from anywhere.
- **Streaming:** runners send partial reply text as `{"t":"delta"}` lines, gathered for 50 ms so a fast model doesn't send a line per token. The supervisor passes them to the UI as `agent://delta` without storing them; the full text is stored as usual when the turn's message is complete and replaces what was streamed.
- **Context:** besides files (uploaded into kalypso's sandbox), a message can carry the output of an open terminal pane, a Board task (title, status, description, result) or a long paste (over 2,000 characters), each shown as a chip. They are sent in the message as `<context kind label>` blocks after `Context attached by the user:`, so the agent sees exactly what was attached and the chips can be shown again from the transcript.
- **Budget:** when the gateway pauses kalypso at the budget, the message box says why and links to Spend and Resume.
- Compacting long conversations is part of #127.

### 4.17b Agent sessions (#128)
- An agent's conversation belongs to KALYPSO, not its sandbox: tables `agent_sessions` and `agent_messages` (migration 0024) hold it in one provider-neutral shape (user, assistant with tool calls, tool results, and `checkpoint` summaries that stand for everything before them, for #127). Retention never prunes them; they go with the agent.
- Runners (`runner/agent-sdk/session.mjs`) load the open session at start over `GET /_kalypso/sessions/{agent}` (the agent's own sandbox key only) and append each message with runner-given sequence numbers, so a retried append is harmless. The OpenAI-compatible runner rebuilds its chat messages from it. The Claude SDK runner resumes its own SDK session when it is the one KALYPSO last saw; otherwise (a new sandbox, another runtime or model was here) it starts fresh with KALYPSO's transcript in its system prompt. Local files are only a fallback for when KALYPSO can't be reached.
- New conversation closes the open session (it stays stored); Continue from… starts an agent on a new session that carries on from another agent's latest summary and what follows it. The agent page shows how full the model's context was.

### 4.17c Context management (#127)
- **OpenAI-compatible agents** (`runner/agent-sdk/context.mjs`) keep long runs under the model's limit, cheapest step first, before each model call:
  1. **Count:** the prompt size comes from each response's `usage`, with a four-characters-a-token estimate as fallback. Context windows come from a small table by model name (`KALYPSO_CONTEXT_WINDOW` overrides it); local servers default to 8K, since they often truncate silently.
  2. **Clear:** past the clear threshold, all but the last six tool results become a stub naming the tool and its size. Clearing rewrites the cached prefix, so it only happens when it frees at least 10% (and 5K tokens).
  3. **Summarize:** past the compact threshold, the model writes a structured summary (goal, decisions, done, state, next). The runner carries on from it plus the last two turns, starting at a user turn so no tool call loses its result. The summary is stored as a checkpoint in the session (§4.17b), so a restart resumes from it.
- **Thresholds:** whichever comes first of a cost limit (clear from 100K tokens, summarize from 150K) and a share of the window (60%, 80%). They can be overridden with `KALYPSO_CLEAR_AT` / `KALYPSO_COMPACT_AT`.
- **Visibility:** both steps show in the transcript as status lines with how much was cleared or summarized. KALYPSO's copy of the session keeps the full history.
- **Claude agents** are never rewritten by KALYPSO: their SDK and the API manage the history, because editing earlier messages breaks the cache and the model's preserved reasoning. The runner only reports how full the context is (cached tokens included) and the window the SDK reports, so the agent page's meter works for every agent.

### 4.17d Spending less per task (#131)
- **Tool output cleanup** (`src-tauri/src/gateway/cleanup.rs`): before forwarding a model request, the gateway tidies **tool results only**, in Anthropic Messages and OpenAI Chat Completions requests alike, so it covers every runtime, including the Claude SDK's built-in tools. Rules:
  - colour and cursor codes;
  - progress redraws: a bare `\r` keeps the line's last frame, and `\r\n` endings are untouched;
  - six or more identical non-blank lines in a row become one, with a count;
  - base64 runs of 1,000+ characters become a placeholder;
  - outputs over 40,000 characters keep the first and last 15,000.
- **Cleanup guarantees:** every rule is deterministic, so cached prefixes survive. Results of file-reading tools are never changed. Each rule can be turned off per namespace (setting `cleanup.<ns>`, Spend page), and the characters saved per rule and day go to `cleanup_savings` (migration 0028).
- **Loop guard** (`gateway/loops.rs`): the tool-call check counts identical calls per gateway key. On the sixth in a row, with nothing in between, the call is refused and the agents behind that key are paused with a `stuck:` reason. Deliberate waits (`kx agent wait`, `plan-wait`, `task-wait`, `sleep`) don't count.
- **Already in place:**
  - Claude models are refused on the OpenAI-compatible runtime, which has no prompt caching.
  - A budget downgrade only applies when a new conversation starts.
  - Effort is set per agent.
- **Left for #138 (provider profiles):** cache keep-alive while waiting, provider cache hints, on-demand tool definitions, batch APIs and the per-request token breakdown.

### 4.18 Board (agent tracker)
- **Tasks** are the unit of work given to one agent (`src-tauri/src/task.rs`, table `tasks`). A task moves `queued → running → review → done`, or ends `failed`. The master agent isn't given tasks; it works from Ask.
- **Hand-over:** the `Board` follows the supervisor's updates. When an agent has a queued task it starts the agent if it is stopped, waits until it is free (its last message has been answered), and sends the brief (title, description, any review notes) as a message. One task per agent at a time; the rest wait by priority, then age.
- **Answers:** the agent's `result` after that message moves the task to `review`, with what it said kept for the reviewer; an `error`, or the agent stopping mid-task, moves it to `failed` with the reason. A command agent that exits cleanly counts as done.
- **Unfinished runs (#162):** a runner that stops short (turn limit, budget) sends `{"t":"result","ok":false}`; the runtime records it as an `error` with the runner's text, so the task fails (or a plan step retries) instead of reaching review. A `result` without `ok` still counts as done, for older runners.
- **Checks (#162):** a task can carry a check command (`tasks.verify`, for example `npm test`), and the brief tells the agent to run it. When the agent answers (the last answer, if it was steered), the task stays `running` with `checking: <command>` while the Board runs `sh -c` in the agent's sandbox through the provider's `exec`, in the repository when the agent has one and in `/work` otherwise, with a 10-minute limit. It runs in the background, never holding the Board's lock, and its outcome is dropped if the task was moved, cancelled or steered meanwhile. Exit 0 moves it to `review` (`done` for kalypso's steps) with `check passed`. A failure or timeout with attempts left requeues it through the same `settle()` path and attempts budget as other failures: `review_note` gets the last ~4 KB of output and asks the agent to explain the failure first and not to edit tests to pass. At the limit it is `failed` (`check failed after N attempts`). Either way the end of the output is appended to `result`. A task given a check defaults to `max_attempts = 3`; a check that can't run at all (no sandbox or engine) fails the task without retrying.
- **Review:** approving moves it to `done`. Requesting changes needs notes; the task goes back to `queued` and the notes are sent with the next attempt.
- **By hand:** a card can be dragged to any column except Running, which only the Board sets. Tasks that were running when KALYPSO quit are marked failed on the next start.
- **Time and cost** add up over attempts. Cost is what the gateway metered for the agent's sandbox while the task ran, so agents sharing a sandbox share it. The UI reloads on `task://changed`.
- **kalypso's plans (#89):** the master agent turns a multi-part request into a **plan** (table `task_plans`) whose steps are ordinary tasks with `created_by = 'kalypso'`, a `plan_id`, `depends_on` (task ids in the same plan) and `max_attempts = 2`. It drives them through `kx-agent plan | task | plan-wait | task-log | retry | reassign | cancel`, served at `/_kalypso/plans*` and `/_kalypso/tasks*` on the sandbox socket for the namespace's master only, every call audited. The Board starts a queued step only when everything it depends on is `done`, skips a step whose dependency failed (with the reason), retries a failed attempt once (`retrying after: …`), and moves kalypso's steps straight to `done` on an answer, since kalypso merges the results; tasks people make still go to review. When a task ends, the Board looks at every agent with queued work, so dependents on other agents start. Ask shows the chat's plans above the message box: progress, each step's agent and state, and on opening a step its notes, result and the agent's tool calls for that attempt, with Retry and Cancel.
- **kalypso runs KALYPSO (#146):** the master agent's CLI is `kx` (`kx-agent` is the same file, so `kx agent …` and the old commands keep working). Besides crew and plans it reaches `GET /_kalypso/kx` (what it may do, and what waits for approval) and `POST /_kalypso/kx/{area.verb}` for sandboxes, rules, budgets, secrets (names and scopes only), providers, skills, MCP servers and the Board (`src-tauri/src/gateway/kx.rs`), master only, calling the same functions as the app's commands. Each change runs as kalypso for the audit log, plus a `kx.<action>` entry. Narrowing changes (a blocking rule, a lower or first cap, stopping) go ahead. Anything that widens reach (internet access, a higher or removed budget, a looser or deleted rule, granting a secret or an MCP server, deleting an agent or sandbox) waits for the user's yes through the Approvals broker (policy id `kx`), and a no is a 403 the agent is told not to work around. **Secrets:** `kx secret request NAME` raises an approval with policy id `kx.secret`, which Ask and the app-wide prompt show as a password field: the value goes from it straight to the vault through `secret_set`, and kalypso only learns that the secret exists. **Switch:** Chat settings → "kalypso can change KALYPSO's setup" (`ChatSettings.manage`: `full`, `read` for list/show only, `off`); crew and plans work either way. **Undo:** every change is recorded in `kx_changes` (migration 0025, `src-tauri/src/kx_changes.rs`) with a one-line summary and the steps that reverse it: delete what was created, restore earlier values, recreate what was removed, or flip an assignment back. Ask shows them as a folded card per chat with Undo, which runs as the user through the same functions as the app's commands. A deleted sandbox, a secret the user added and a task that moved on can't be undone; the card says why. **Coverage:** a test (`gateway::kx::parity`) reads the app's command list and fails until each command is either reachable by kalypso or listed as the user's own, with a reason.
- **Staying in charge (#90):** in Ask, approvals from any agent show as cards in the conversation (the app-wide prompt stands aside there); answering either one settles it everywhere via `policy://settled`, which the broker also sends when a request times out. A denial reaches the agent as a refused tool call, so its step reports it and kalypso adapts. **Steer:** new instructions for a plan (`plan_steer`, or `kx-agent steer` when the user tells kalypso mid-run) go to running steps as a message, and the step then ends only with the answer to the last one (`tasks.steers`), while waiting steps get them added to their brief. **Interrupt:** cancel one step (only its agent stops; the others go on) or stop the whole plan. **Edit:** remove a waiting step (its dependents are skipped) or give it to another agent.

### 4.19 Changes (#29)
- **What is followed** (`src-tauri/src/changes.rs`, tables `ns_repos`, `git_sync`, `git_commits`, `git_pulls`, migration 0031): every repository linked to an agent in the namespace, plus any added on the Changes page, each read with its GitHub account's token. Rows belong to the namespace, so two namespaces following one repository never see each other's sync.
- **Sync every 60 s** (`events::spawn_changes`, or Sync now):
  - the default branch's commits (a year on the first sync, then only what's new);
  - commits on `agent/*` branches that aren't on the default branch yet;
  - the latest 30 pull requests, with CI (from check runs: failing, then pending, then passing) and reviews (each reviewer's latest) for the open ones.
  - A repository that can't be read keeps its error, shown on the page.
- **Who made a commit, without guessing:** an agent's commits carry a `KALYPSO-Agent:` trailer, added by the commit hook in agents' repositories (§4.19a). A commit only on an `agent/<name>/` branch is that agent's too. Everything else is a person's. A pull request is an agent's when its head is an agent branch. A commit first seen on an agent branch keeps its agent once merged.
- **Diffs** (files, line counts, patches) are fetched when you open a commit, and the counts are kept.
- **Today's contribution graph** shows the last year's commits per day, split into agents and people, from the same table. Commits are pruned after about 380 days.
- **GitLab** (`src-tauri/src/gitlab.rs`, migration 0032): accounts on gitlab.com or a self-hosted instance (https only), connected in Settings → Account with a personal access token (`read_api`), sealed like GitHub's and chosen per namespace (`ns_gitlab_accounts`). Projects followed on the Changes page are kept in `ns_gitlab_repos` under their instance and path (`gitlab.com/group/project`), so they never collide with a GitHub `owner/name`, and sync into the same tables: merge requests as pull requests, CI from the head pipeline, review from approvals and "changes requested". Taking an account away from a namespace stops following its projects there.
- **Polling, not webhooks:** a desktop app has no public address for GitHub or GitLab to call. Webhooks wait for the relay (#32).

### 4.19a GitHub accounts and repository-linked agents (#100)
- **Accounts** (`github.rs`) belong to the user, not a namespace. Several at once, connected by **Sign in with GitHub** (OAuth device flow; the OAuth App's client ID is public and built in, or set as `github.client_id`) or a **pasted token**.
  - Tokens are sealed with the master key in `github_accounts` and never leave the core.
  - Accounts are checked at start and hourly. Expiring tokens are refreshed 10 minutes ahead; a token GitHub refuses marks the account **Reconnect**.
  - `ns_github_accounts` says which namespaces may use which account. Repository search covers only those, organisation repositories included.
- **Repository-linked agents** (`repo.rs`): an agent may have a `repo` ("owner/name"), the `repo_account` to reach it with, and its own `branch`, `agent/<name>/<task>`, set the first time.
  - **On start**, the supervisor installs KALYPSO's helpers in the sandbox (`/work/.kalypso/bin`: `git-credential-kalypso`, `gh-api`; hooks in `/work/.kalypso/hooks`), clones the repository into `/work/<name>` (or reuses the clone) and checks out the branch. A failed clone fails the start, with the reason.
  - **The agent** starts in the repository, with `KALYPSO_REPO`, `KALYPSO_REPO_DIR`, `KALYPSO_BRANCH`, the helpers on `PATH`, and `GIT_TERMINAL_PROMPT=0`.
  - **Credentials** never enter the sandbox. Git's credential helper calls `POST /_kalypso/git/credential` on the gateway socket or relay (never the host TCP port) with the sandbox key. KALYPSO answers only for a repository linked to an agent in that sandbox, through an account that namespace may use, after the policy check. Each answer and refusal is audited (`git.credential`, `git.credential_denied`).
  - **The GitHub API** is reached through `/_kalypso/github/<path>`, only for paths under `/repos/<linked repository>`. Writes are checked against policy and audited (`github.api`). `gh-api POST /repos/<repo>/pulls …` opens a pull request.
  - **Guardrails:** a `commit-msg` hook adds the `KALYPSO-Agent: <name>` trailer (§4.19); a `pre-push` hook refuses pushes to main, master and the default branch; the **No pushes to main** default policy blocks the same through the policy engine.
  - The end-to-end test (`tests/git_agent.rs`) checks all of this in a real sandbox, including that the token appears in no file, environment or command line there.

### 4.20 Terminal
- **Panes:** each terminal pane is an **xterm.js** view attached to a sandbox. The layout is a binary split tree (`PaneNode`), saved per namespace. Panes split right or down, the dividers can be dragged, and Ctrl+Shift+D / E / W split and close.
- **Backend** (`src-tauri/src/terminal.rs`): each pane opens an interactive shell through the sandbox provider's TTY exec. For Docker and Podman that is the engine API (`exec` with a TTY plus `resize`), so no `docker` CLI is needed, and microVM providers plug in through the same trait.
  - The shell is `bash -l` when the image has it, otherwise `sh -l`, started in `/work`.
  - Output streams to the pane as base64 on `term://data/<pane>`, and `term://exit/<pane>` fires when the shell ends. Input, `term_resize` and `term_close` go back over IPC.
  - Closing a pane hangs up its shell (engines don't end an exec'd process when the connection drops). Stopping or deleting a sandbox closes its panes.
  - A pane on a stopped sandbox says so and connects when the sandbox starts. Every session opened is audited.
- **Scrollback:** sessions outlive the React view, so a pane keeps its scrollback while the layout around it changes.
- **Policies:** terminal input from a person is not subject to agent policies, but an agent typing into a shared pane is.

### 4.21 Headless server (`kalypso-server`)
- **What it is** (`src-tauri/src/server.rs`, `src-tauri/src/bin/kalypso-server.rs`): the desktop app's core with no window. It serves the built UI and the IPC surface over HTTP, so KALYPSO runs in a browser, on a server or in a container. It is still one person's workspace, not a multi-user server (§1).
- **Same core, same commands.** `kalypso_lib::boot` starts the core for both. Commands take a `Core` (`ipc.rs`) that Tauri fills from its state and the server from its own, so the code is shared. `build.rs` reads every `#[tauri::command]` in `ipc.rs` and generates the server's dispatch table, so a new command works in both with nothing to register twice.
  - `POST /api/{command}` takes the JSON `invoke` sends, with the same camelCase argument names, and answers with the same JSON. A failed command gets a 4xx response whose body is the error, `{ code, message }`.
  - `app_restart` needs the desktop app. In a container, restart the container instead.
- **Events.** `events.rs` sends through a `Host`: the Tauri app handle, or the server's `Hub`. `GET /api/events` is a Server-Sent Events stream of `{ event, payload }`. The UI opens one stream for all its listeners. Commands that emit their own events (terminal output) use `AppState::events`.
- **The UI** (`src/transport.ts`) knows the server by a `<meta name="kalypso-transport" content="http">` tag that the server adds to `index.html`, so one build serves both. `isLive()` means "a core is behind me". `isDesktop()` means the desktop app, which has a custom title bar, auto-update and the system browser.
- **Sign-in.** Every route except `/login` and the UI's files needs the server's token.
  - Scripts send it as `Authorization: Bearer`.
  - Browsers open the link the server prints at start, `/login#token=…`. The token is after `#`, which browsers don't send, so it stays out of server and proxy logs; the page posts it and removes it from the address bar. Without a link, the page asks for the token.
  - The browser gets a session cookie (`HttpOnly`, `SameSite=Strict`, and `Secure` when `KALYPSO_PUBLIC_URL` is `https://`). It holds an expiry 7 days ahead signed with the token (HMAC-SHA256), never the token itself, so a copied cookie stops working and changing the token ends every session. An expired session sends the browser back to sign in.
  - The token comes from `KALYPSO_TOKEN`, or is made once and kept owner-only in the data dir.
  - The server listens on loopback unless told otherwise, and warns when it listens wider without an `https://` public address. Anything wider needs a TLS proxy in front.
- **Containers** (`Dockerfile`, `compose.yml`):
  - The image holds the server and the UI, and runs as its own user (`kalypso`, 10001), not root. The server binary links only libc and D-Bus.
  - Sandboxes run on a Docker-in-Docker engine beside it (privileged), not on the host's engine, reached through a socket on a shared volume. The socket's group is KALYPSO's, so KALYPSO needs no root to use it.
  - The engine mounts only KALYPSO's socket folder (`/var/lib/kalypso/run`, its own volume) at the same path, so sandboxes bind-mount the gateway and egress sockets exactly as on a Linux desktop (`KALYPSO_GATEWAY_TRANSPORT=socket`). It never sees the store, the vault key or the logs.
  - Without a keychain, the vault keeps its master key in the data volume (§4.2), next to the data it protects.
- **Not yet:** port forwards (§4.3) listen on the server's loopback, which a remote browser can't reach, so the Browser and Phone panels can't show an agent's app. There are no desktop notifications (alerts still show in the app and the Inbox) and no auto-update (pull a new image).

---

## 5. Data model (SQLite)

**Keeping the store healthy (#130).** One file (`kalypso.db`) in the app data dir, opened with WAL, `busy_timeout = 5000`, `synchronous = NORMAL` and `auto_vacuum = INCREMENTAL`. On open: a restore chosen in Settings is applied first (after a `before-restore` copy of the current file), a database whose `user_version` is newer than the app is refused with a clear error, a `pre-v<N>` copy is taken before any migration, and `PRAGMA quick_check` runs after them. Backups are `VACUUM INTO` copies in `backups/` (daily, kept 7; safety copies kept 3); vault values stay sealed in them. An hourly job takes the daily copy and applies retention: finished runs and their transcripts and rule logs older than `data.retention_days` (default 30, 0 keeps forever), spend history after 400 days and the audit log after a year, then `incremental_vacuum` gives the space back. Settings → Data shows the size and backups, backs up now, schedules a restore and sets retention. Full-text search over transcripts (FTS5) arrives with #129.

```
namespaces(id PK, name, color, description, created_at)
sandboxes(id PK, ns FK, name, runtime, image, cpu, mem_mb, network, status, container_ref, created_at)
agents(id PK, ns FK, name, role, model, runtime, sandbox_id FK?, autonomy, max_turns, config_json, status)
agent_skills(agent_id, skill_id)          agent_mcps(agent_id, mcp_id)
secrets(id PK, ns FK, key, ciphertext, nonce, scope, updated_at)
secret_grants(secret_id, agent_id)
connections(id PK, ns FK, from_agent, to_agent, kind, protocol, config_json, status)
tunnels(id PK, ns FK, kind, peer_config_enc, endpoint, status)
budgets(ns PK, monthly_limit_usd, alert_at)
budget_rules(id PK, ns FK, target, period, limit_usd, action)
policies(id PK, ns|'*', name, rule_text, spec, category, enforcement, applies_to_json, enabled)
policy_events(id PK, ns, policy_id, agent_id, outcome, detail, ts)
integrations(id PK, ns FK, kind, name, target, access, brain, secret_id?, status, last_sync)
integration_grants(integration_id, agent_id)
usage_events(id PK, ns, agent_id, model, in_tok, out_tok, cache_tok, cost_usd, ts)
skills(id PK, name, version, source, path, enabled)
mcp_servers(id PK, name, transport, endpoint, env_secret_ids, enabled, health, tools)
runs(id PK, agent_id, started_at, ended_at, status, transcript_path)
audit_log(id PK, ns, actor, action, target, ts)
settings(key PK, value)
accounts(id PK, name, email, provider, linked_json, created_at)        -- tokens live in the OS keychain
tasks(id PK, ns FK, title, agent_id, status, priority, progress, started_at, minutes, cost_usd, pr_ref)
metrics(ts, ns, source, key, value)                                    -- per-minute buckets, 30-day retention
repos(id PK, ns FK, host, name, default_branch, integration_id)
commits(sha PK, repo_id, author, is_agent, branch, additions, deletions, ts)
pull_requests(id PK, repo_id, number, title, author, is_agent, ci, review, updated_at)
```

The TypeScript types in `src/types.ts` mirror these records. Rust structs derive `serde` and are exported to TypeScript with `ts-rs` so the two can't drift apart.

---

## 6. IPC surface (Tauri commands)

All commands are `async`, return `Result<T, KALYPSOError>` and take `ns` first.

```
ns_list / ns_create / ns_delete
sandbox_list / sandbox_create / sandbox_start / sandbox_pause / sandbox_stop / sandbox_delete / sandbox_logs
agent_list / agent_create / agent_update / agent_delete / agent_start / agent_stop / agent_pause / agent_resume / agent_send / agent_runs / agent_events
secret_list (metadata only) / secret_set / secret_reveal (auth-gated) / secret_delete / secret_grant
connection_list / connection_create / connection_delete / tunnel_create / tunnel_delete
budget_get / budget_set / budget_rule_add / budget_rule_delete / usage_daily / usage_by_agent
policy_list / policy_create / policy_update / policy_delete / policy_events / policy_decide (approve|deny)
integration_list / integration_connect / integration_grant / integration_set_brain / integration_sync / integration_disconnect
skill_list / skill_install / skill_toggle / mcp_list / mcp_add / mcp_toggle / mcp_check
browser_open_tab / browser_close_tab / browser_navigate
settings_get / settings_set / appearance_set
auth_begin(provider) / auth_complete / auth_sign_out / auth_link(provider) / auth_session
task_list / task_create / task_move / task_delete
metrics_query(ns, keys, range) / metrics_subscribe
git_commits(ns, repo?, who?) / git_pull_requests / git_diff(sha) / git_contributions(ns, year)
term_open(ns, sandbox) / term_write(pane, bytes) / term_resize(pane, cols, rows) / term_close(pane)
```

Events (Rust → UI): `sandbox://status`, `agent://event`, `mesh://link`, `budget://alert`, `mcp://health`, `policy://approval-needed`, `policy://event`, `integration://sync`.

Migration from the prototype: each `dispatch({type: …})` in `src/store.tsx` is replaced by an `invoke(...)`, and the reducer just applies the result or the incoming event. The views don't change.

---

## 7. Security model (summary)

| Threat | Mitigation |
|---|---|
| Agent reads another namespace's data | Separate Docker networks, NATS accounts, vault keys and webview profiles. IPC checks `ns` on every command |
| Agent leaks the provider API key | The key never enters a sandbox; the gateway adds it |
| Agent runs up costs | The gateway checks the budget before every request (HTTP 402) |
| Agent escapes its container | cap-drop, seccomp, read-only root, non-root user; Firecracker for untrusted work |
| Agent sends data out | `isolated` and `namespace` network modes; egress allow-list for `internet`; secret-scanning policy at the gateway and on the mesh |
| Agent does something destructive | Policy engine checks every tool call before it runs (block, ask or warn) |
| An integration exposes too much | Access granted per agent, read-only by default for non-brain integrations, credentials kept away from the agent |
| Prompt injection via the browser | Agents can drive the browser only when you opt in, with a visible indicator and per-namespace profiles |
| Malicious skill or MCP | Mounted read-only, stdio MCPs run inside the sandbox, install needs confirmation and shows the source |

---

## 8. Repository layout

```
kalypso/
├─ src/                    React UI (prototype)
│  ├─ components/          Sidebar, Topbar, shared UI (CodeReveal, Modal, …)
│  ├─ views/               one file per section
│  ├─ store.tsx            reducer store → becomes the IPC client
│  ├─ mock.ts              seed data
│  ├─ themes.ts / styles.css
├─ src-tauri/              Rust core
│  └─ src/  (planned) ipc/ ns/ store/ vault/ sandbox/ agents/ gateway/ mesh/ registry/ events/
└─ docs/ARCHITECTURE.md
```

---

## 9. Roadmap

| Phase | Scope | Exit criteria |
|---|---|---|
| **0 — Prototype** ✅ | All screens, black/white/custom themes and fonts, sign-in, tracker, monitoring, Git activity, policies, integrations, budget rules, mock data | Clickable app (`npm run tauri dev`) |
| **1 — Core** | SQLite store, namespaces, vault, Docker sandboxes, IPC replacing mocks | Create a namespace → sandbox → secret, all persisted and isolated |
| **2 — Agents, budget and policies** | Supervisor + Claude Agent SDK adapter, model gateway, budget rules, policy engine (deterministic rules + approvals) | An agent is blocked from force-pushing and paused when its daily cap is hit |
| **3 — Mesh, registry and integrations** | NATS bus, direct links, skills and MCP install, Obsidian/Notion/GitHub integrations, brain memory toolset, judge-model policies | An agent writes a note to the Obsidian brain that another agent recalls the next day |
| **4 — Reach** | WireGuard/SSH tunnels, relay, browser child webviews and agent control, Firecracker, Android mirror | Agent tests a web app on a phone preview and reports back |
| **5 — Team** | Accounts (Google/GitHub/GitLab/email), sync server, shared namespaces, RBAC | Sign in on a second machine and see the same namespaces and appearance |

---

## 10. Open questions
1. **Agent runtimes:** is Claude-only acceptable for v1, or are other providers needed from the start? (This affects how general the gateway's pricing and parsing must be.)
2. **Phone:** is a device-frame preview enough, or is the Android mirror or telephony a near-term need?
3. **Remote sandboxes:** local Docker only, or should a namespace be able to target a remote Docker host or Kubernetes cluster?
4. **Sync:** should a namespace be exportable or importable (encrypted bundle) between machines?
