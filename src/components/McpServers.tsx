import { useEffect, useState } from "react";
import { Pencil, Plug, Plus, Trash2, X } from "lucide-react";
import { api, errorMessage } from "../backend";
import type { McpServer } from "../bindings/McpServer";
import type { McpHealth } from "../bindings/McpHealth";
import type { McpValue } from "../bindings/McpValue";
import { useNamespaced, useStore, useToast } from "../store";
import { EmptyState, Field, Modal, ModalActions, Skeleton, Toggle, useErrors } from "./ui";

/**
 * MCP servers in the desktop app (#25): tools for kalypso and the crew. A server is a command
 * run inside the agent's sandbox, or a URL; it goes to every agent, chosen ones, or kalypso only,
 * and every tool call it serves is checked against your Rules. Agents pick changes up when they
 * next start.
 */
export function McpServers() {
  const { state } = useStore();
  const toast = useToast();
  const { agents } = useNamespaced();
  const [servers, setServers] = useState<McpServer[] | null>(null);
  const [editing, setEditing] = useState<McpServer | "new" | null>(null);
  const load = () => api.mcpList(state.ns).then(setServers).catch((e) => { setServers([]); toast(errorMessage(e), "err"); });
  useEffect(() => { load(); }, [state.ns]);
  // Running agents ask their servers for their tools every minute (#25).
  const [health, setHealth] = useState<McpHealth[]>([]);
  useEffect(() => {
    const ask = () => api.mcpHealth(state.ns).then(setHealth).catch(() => {});
    setHealth([]);
    ask();
    const t = setInterval(ask, 15_000);
    return () => clearInterval(t);
  }, [state.ns]);

  const who = (s: McpServer) =>
    s.scope === "all" ? "Every agent" : s.scope === "master" ? "kalypso only" : agents.filter((a) => s.agents.includes(a.id)).map((a) => a.name).join(", ") || "No agents yet";
  const toggle = async (s: McpServer) => {
    try {
      await api.mcpSave(state.ns, { ...s, id: s.id, enabled: !s.enabled });
      toast(`${s.name} ${s.enabled ? "off" : "on"}. Agents pick it up when they next start.`);
      load();
    } catch (e) { toast(errorMessage(e), "err"); }
  };
  const remove = async (s: McpServer) => {
    if (!confirm(`Remove ${s.name}? Agents lose its tools when they next start.`)) return;
    try { await api.mcpDelete(state.ns, s.id); toast(`Removed ${s.name}`, "warn"); load(); } catch (e) { toast(errorMessage(e), "err"); }
  };

  if (!servers) return <Skeleton rows={3} />;
  return (
    <>
      <div className="row" style={{ marginBottom: 12 }}>
        <p className="dim" style={{ margin: 0, flex: 1 }}>
          Tools for kalypso and your agents in <b>{state.ns}</b>. Every call they make goes through your Rules, like any other tool. Changes apply when an agent next starts.
        </p>
        <button className="btn primary" onClick={() => setEditing("new")}><Plus size={14} /> Add MCP server</button>
      </div>
      {servers.length === 0 ? (
        <EmptyState icon={Plug} title="No MCP servers yet" action={<button className="btn primary sm" onClick={() => setEditing("new")}><Plus size={13} /> Add one</button>}>
          MCP servers give agents more tools: GitHub, a database, a browser, your own services.
        </EmptyState>
      ) : (
        <div className="card flush">
          <table className="table">
            <thead><tr><th>Server</th><th>Runs</th><th>Who gets it</th><th>Health</th><th>On</th><th /></tr></thead>
            <tbody>
              {servers.map((s) => (
                <tr key={s.id}>
                  <td><b>{s.name}</b><div className="faint small">{s.transport === "stdio" ? "In the agent's sandbox" : s.transport.toUpperCase()}</div></td>
                  <td className="mono small clip" style={{ maxWidth: 320 }} title={s.transport === "stdio" ? [s.command, ...s.args].join(" ") : s.url}>{s.transport === "stdio" ? [s.command, ...s.args].join(" ") : s.url}</td>
                  <td className="small">{who(s)}</td>
                  <td className="small"><Health seen={health.filter((h) => h.status.name === s.name)} /></td>
                  <td><Toggle on={s.enabled} onChange={() => toggle(s)} label={`Turn ${s.name} ${s.enabled ? "off" : "on"}`} /></td>
                  <td style={{ whiteSpace: "nowrap", textAlign: "right" }}>
                    <button className="btn ghost sm icon" title={`Edit ${s.name}`} onClick={() => setEditing(s)}><Pencil size={13} /></button>
                    <button className="btn ghost sm icon danger" title={`Remove ${s.name}`} onClick={() => remove(s)}><Trash2 size={13} /></button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {editing && <McpForm server={editing === "new" ? null : editing} onClose={() => setEditing(null)} onSaved={load} />}
    </>
  );
}

/** Whether a server answers, as the running agents that have it see it. */
function Health({ seen }: { seen: McpHealth[] }) {
  if (!seen.length) return <span className="faint" title="Checked while an agent that has it is running">No agent running</span>;
  const bad = seen.filter((h) => !h.status.ok);
  if (!bad.length) return <span>{seen[0].status.tools} tool{seen[0].status.tools === 1 ? "" : "s"}</span>;
  return <span className="agent-reason bad" title={bad.map((h) => `${h.agent}: ${h.status.error ?? "no answer"}`).join("\n")}>Failing for {bad.map((h) => h.agent).join(", ")}</span>;
}

/** Widely used servers, filled in for you. Commands run inside the agent's sandbox (Node, no
 *  browser), so `npx` needs internet access there. Keys come from the namespace's secrets. */
type Preset = { id: string; group: string; label: string; name: string; command: string; args: string[]; env: Record<string, McpValue> };
const npx = (id: string, group: string, label: string, name: string, pkg: string[], env: Record<string, McpValue> = {}): Preset => ({ id, group, label, name, command: "npx", args: ["-y", ...pkg], env });
const PRESETS: Preset[] = [
  npx("github", "Code", "GitHub", "github", ["@modelcontextprotocol/server-github"], { GITHUB_PERSONAL_ACCESS_TOKEN: { secret: "GITHUB_TOKEN" } }),
  npx("filesystem", "Code", "Files in /work", "files", ["@modelcontextprotocol/server-filesystem", "/work"]),
  npx("sentry", "Code", "Sentry", "sentry", ["@sentry/mcp-server"], { SENTRY_ACCESS_TOKEN: { secret: "SENTRY_ACCESS_TOKEN" } }),
  npx("supabase", "Code", "Supabase (read-only)", "supabase", ["@supabase/mcp-server-supabase@latest", "--read-only"], { SUPABASE_ACCESS_TOKEN: { secret: "SUPABASE_ACCESS_TOKEN" } }),
  npx("context7", "Docs and thinking", "Context7 library docs", "context7", ["@upstash/context7-mcp"]),
  npx("thinking", "Docs and thinking", "Sequential thinking", "thinking", ["@modelcontextprotocol/server-sequential-thinking"]),
  npx("memory", "Docs and thinking", "Knowledge graph memory", "memory", ["@modelcontextprotocol/server-memory"]),
  npx("brave", "Search and web", "Brave Search", "brave", ["@brave/brave-search-mcp-server"], { BRAVE_API_KEY: { secret: "BRAVE_API_KEY" } }),
  npx("tavily", "Search and web", "Tavily", "tavily", ["tavily-mcp"], { TAVILY_API_KEY: { secret: "TAVILY_API_KEY" } }),
  npx("exa", "Search and web", "Exa", "exa", ["exa-mcp-server"], { EXA_API_KEY: { secret: "EXA_API_KEY" } }),
  npx("firecrawl", "Search and web", "Firecrawl", "firecrawl", ["firecrawl-mcp"], { FIRECRAWL_API_KEY: { secret: "FIRECRAWL_API_KEY" } }),
  npx("notion", "Work apps", "Notion", "notion", ["@notionhq/notion-mcp-server"], { NOTION_TOKEN: { secret: "NOTION_TOKEN" } }),
  npx("figma", "Work apps", "Figma", "figma", ["figma-developer-mcp", "--stdio"], { FIGMA_API_KEY: { secret: "FIGMA_API_KEY" } }),
];
const PRESET_GROUPS = [...new Set(PRESETS.map((p) => p.group))];

interface Row { key: string; kind: "text" | "secret"; value: string }

function McpForm({ server, onClose, onSaved }: { server: McpServer | null; onClose: () => void; onSaved: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const { agents, secrets } = useNamespaced();
  const crew = agents.filter((a) => !a.master);
  const { errors, check, clear } = useErrors();
  const [name, setName] = useState(server?.name ?? "");
  const [transport, setTransport] = useState(server?.transport ?? "stdio");
  const [command, setCommand] = useState(server?.command ?? "");
  const [args, setArgs] = useState((server?.args ?? []).join("\n"));
  const [url, setUrl] = useState(server?.url ?? "");
  const [rows, setRows] = useState<Row[]>(() =>
    Object.entries(server?.env ?? {}).map(([key, v]) => (typeof v === "string" ? { key, kind: "text", value: v } : { key, kind: "secret", value: v.secret })),
  );
  const [scope, setScope] = useState(server?.scope ?? "all");
  const [chosen, setChosen] = useState<string[]>(server?.agents ?? []);
  const [saving, setSaving] = useState(false);
  // Secrets an agent's sandbox can hold: for every agent, or for chosen agents.
  const deliverable = secrets.filter((x) => x.scope === "namespace" || x.scope === "agent").map((x) => x.key);
  const stdio = transport === "stdio";

  const usePreset = (id: string) => {
    const p = PRESETS.find((x) => x.id === id);
    if (!p) return;
    setName(p.name); setTransport("stdio"); setCommand(p.command); setArgs(p.args.join("\n"));
    setRows(Object.entries(p.env).map(([key, v]) => (typeof v === "string" ? { key, kind: "text", value: v } : { key, kind: "secret", value: v.secret })));
  };

  const save = async () => {
    const ok = check({
      name: /^[a-z][a-z0-9_-]{0,39}$/.test(name.trim()) ? undefined : "Lowercase letters, digits, - and _, starting with a letter, like github.",
      command: !stdio || command.trim() ? undefined : "Which command starts it, for example npx.",
      url: stdio || /^https?:\/\//.test(url.trim()) ? undefined : "A URL starting with http:// or https://.",
    });
    if (!ok) return;
    const env: Record<string, McpValue> = {};
    for (const r of rows.filter((r) => r.key.trim())) env[r.key.trim()] = r.kind === "secret" ? { secret: r.value } : r.value;
    setSaving(true);
    try {
      await api.mcpSave(state.ns, {
        id: server?.id, name: name.trim(), transport, command: command.trim(), url: url.trim(),
        args: args.split("\n").map((a) => a.trim()).filter(Boolean), env, scope, agents: scope === "chosen" ? chosen : [], enabled: server?.enabled ?? true,
      });
      toast(`${name.trim()} saved. Agents get it when they next start.`);
      onSaved();
      onClose();
    } catch (e) {
      toast(errorMessage(e), "err");
    } finally {
      setSaving(false);
    }
  };

  return (
    <Modal title={server ? `Edit ${server.name}` : "Add MCP server"} subtitle="Tools for your agents. Every call goes through your Rules." onClose={onClose} wide>
      {!server && (
        <div className="mcp-presets" aria-label="Start from a common server">
          {PRESET_GROUPS.map((g) => (
            <div key={g} className="mcp-preset-group">
              <span className="faint small">{g}</span>
              <div className="row" style={{ gap: 6, flexWrap: "wrap" }}>
                {PRESETS.filter((p) => p.group === g).map((p) => (
                  <button key={p.id} className="btn sm" title={Object.keys(p.env).length ? `Needs the secret ${Object.values(p.env).map((v) => (typeof v === "string" ? v : v.secret)).join(", ")}` : "No key needed"} onClick={() => usePreset(p.id)}>{p.label}</button>
                ))}
              </div>
            </div>
          ))}
        </div>
      )}
      <div className="field-row">
        <Field label="Name" error={errors.name} hint="Its tools show up as mcp__name__tool.">
          <input className="input mono" value={name} onChange={(e) => { setName(e.target.value); clear("name"); }} placeholder="github" />
        </Field>
        <label className="field">Runs as
          <select className="select" value={transport} onChange={(e) => setTransport(e.target.value)}>
            <option value="stdio">A command in the agent's sandbox</option>
            <option value="http">A URL (HTTP)</option>
            <option value="sse">A URL (SSE)</option>
          </select>
        </label>
      </div>
      {stdio ? (
        <div className="field-row">
          <Field label="Command" error={errors.command} hint="Run inside the sandbox. npx and uvx need internet access there.">
            <input className="input mono" value={command} onChange={(e) => { setCommand(e.target.value); clear("command"); }} placeholder="npx" />
          </Field>
          <Field label="Arguments" hint="One per line.">
            <textarea className="input mono" rows={3} value={args} onChange={(e) => setArgs(e.target.value)} placeholder={"-y\n@modelcontextprotocol/server-github"} />
          </Field>
        </div>
      ) : (
        <Field label="URL" error={errors.url} hint="Reached from the agent's sandbox: an internet sandbox needs the host allowed by your Rules.">
          <input className="input mono" value={url} onChange={(e) => { setUrl(e.target.value); clear("url"); }} placeholder="https://example.com/mcp" />
        </Field>
      )}
      <div className="field" role="group" aria-labelledby="mcp-env">
        <span id="mcp-env">{stdio ? "Environment variables" : "Headers"}</span>
        {rows.map((r, i) => (
          <div key={i} className="mcp-row">
            <input className="input mono" value={r.key} onChange={(e) => setRows(rows.map((x, j) => (j === i ? { ...x, key: e.target.value } : x)))} placeholder={stdio ? "NAME" : "Authorization"} aria-label="Name" />
            <select className="select" value={r.kind} onChange={(e) => setRows(rows.map((x, j) => (j === i ? { ...x, kind: e.target.value as Row["kind"], value: "" } : x)))} aria-label="Value from">
              <option value="text">Text</option>
              <option value="secret">Secret</option>
            </select>
            {r.kind === "secret" ? (
              <select className="select mono" value={r.value} onChange={(e) => setRows(rows.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))} aria-label="Secret">
                <option value="">Pick a secret</option>
                {[...new Set([...deliverable, r.value].filter(Boolean))].map((k) => <option key={k} value={k}>{k}</option>)}
              </select>
            ) : (
              <input className="input mono" value={r.value} onChange={(e) => setRows(rows.map((x, j) => (j === i ? { ...x, value: e.target.value } : x)))} aria-label="Value" />
            )}
            <button className="btn ghost sm icon" onClick={() => setRows(rows.filter((_, j) => j !== i))} aria-label="Remove"><X size={13} /></button>
          </div>
        ))}
        <button className="btn ghost sm" style={{ alignSelf: "flex-start" }} onClick={() => setRows([...rows, { key: "", kind: "text", value: "" }])}><Plus size={12} /> Add</button>
        <span className="faint small">A secret is read inside the agent's sandbox when it starts, so it must reach that agent (every agent, or granted to it). Its value is never shown to the agent.</span>
      </div>
      <div className="field" role="group" aria-labelledby="mcp-who">
        <span id="mcp-who">Who gets it</span>
        <div className="row" style={{ gap: 14 }}>
          {([["all", "Every agent"], ["chosen", "Chosen agents"], ["master", "kalypso only"]] as const).map(([v, label]) => (
            <label key={v} className="row" style={{ gap: 6 }}><input type="radio" name="mcp-scope" checked={scope === v} onChange={() => setScope(v)} /> {label}</label>
          ))}
        </div>
        {scope === "chosen" && (
          <div className="grant-list">
            {crew.length === 0 && <span className="faint small">No agents yet.</span>}
            {crew.map((a) => (
              <label key={a.id} className="grant-item">
                <input type="checkbox" checked={chosen.includes(a.id)} onChange={(e) => setChosen(e.target.checked ? [...chosen, a.id] : chosen.filter((x) => x !== a.id))} />
                <span>{a.name}</span>
                <span className="faint small clip">{a.role}</span>
              </label>
            ))}
          </div>
        )}
      </div>
      <ModalActions onCancel={onClose} onConfirm={save} confirm={saving ? "Saving…" : "Save"} />
    </Modal>
  );
}
