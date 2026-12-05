import { useEffect, useState } from "react";
import { Brain, Pencil, Plus, Search, Trash2 } from "lucide-react";
import { api, errorMessage, isLive } from "../backend";
import type { Memory as MemoryRecord } from "../bindings/Memory";
import { EmptyState, PageHead, Skeleton } from "../components/ui";
import { MemoryGraph } from "../components/MemoryGraph";
import type { MemoryGraph as GraphData } from "../bindings/MemoryGraph";
import { useNamespaced, useStore, useToast } from "../store";
import "../styles/pages.css";

type Scope = "all" | "namespace" | "agent";

/** What the browser preview draws: a small crew's memories, three topics and one stray fact. */
const SAMPLE_GRAPH: GraphData = (() => {
  const mem = (id: string, label: string, scope = "namespace", weight = 1) => ({ id, kind: "memory", label, scope, weight });
  const nodes = [
    mem("m1", "Releases go through the tag workflow", "namespace", 6),
    mem("m2", "The release workflow needs RELEASE_TOKEN from the vault", "namespace", 3),
    mem("m3", "Never push to main; open a pull request", "namespace", 5),
    mem("m4", "Pull requests need one approval and green CI", "namespace", 2),
    mem("m5", "The billing tests read STRIPE_TEST_KEY", "namespace", 4),
    mem("m6", "Billing webhooks retry three times", "namespace", 2),
    mem("m7", "The flaky login test races the session check", "agent", 3),
    mem("m8", "Run the slow test suite last", "agent", 1),
    mem("m9", "The API runs on port 8081 in development", "namespace", 2),
    mem("m10", "The frontend proxies /api to port 8081", "namespace", 1),
    mem("m11", "Ana prefers short pull request descriptions", "namespace", 2),
    mem("m12", "Deploys happen on Fridays only", "namespace", 3),
    { id: "a1", kind: "agent", label: "scout", scope: null, weight: 5 },
    { id: "a2", kind: "agent", label: "coder", scope: null, weight: 4 },
    { id: "a3", kind: "agent", label: "kalypso", scope: null, weight: 3 },
  ];
  const rel = (from: string, to: string, strength: number) => ({ from, to, kind: "related", strength });
  const saved = (from: string, to: string) => ({ from, to, kind: "saved", strength: 0.3 });
  const edges = [
    rel("m1", "m2", 0.7), rel("m1", "m12", 0.45), rel("m3", "m4", 0.6), rel("m4", "m11", 0.35), rel("m1", "m3", 0.25),
    rel("m5", "m6", 0.55), rel("m7", "m8", 0.4), rel("m9", "m10", 0.75), rel("m6", "m9", 0.15),
    saved("a1", "m1"), saved("a1", "m2"), saved("a1", "m5"), saved("a1", "m7"), saved("a1", "m8"),
    saved("a2", "m6"), saved("a2", "m9"), saved("a2", "m10"), saved("a2", "m3"),
    saved("a3", "m11"), saved("a3", "m12"), saved("a3", "m4"),
  ];
  return { nodes, edges } as GraphData;
})();

/** UTC "YYYY-MM-DD HH:MM:SS" from the core, as a local date. */
const day = (ts: string) => new Date(`${ts.replace(" ", "T")}Z`).toLocaleDateString([], { day: "numeric", month: "short" });

/**
 * Memory (#129): what agents keep across runs. Shared memories reach every agent in the namespace
 * (as an index at the start of each run); private ones stay with the agent that saved them. You
 * can find, add, edit and delete any of them.
 */
export function Memory() {
  const { state } = useStore();
  const toast = useToast();
  const { agents } = useNamespaced();
  const live = isLive();
  const [items, setItems] = useState<MemoryRecord[] | null>(live ? null : []);
  const [query, setQuery] = useState("");
  const [scope, setScope] = useState<Scope>("all");
  const [agent, setAgent] = useState("");
  const [adding, setAdding] = useState(false);
  const [draft, setDraft] = useState("");
  const [editing, setEditing] = useState<{ id: string; text: string } | null>(null);
  // List or Graph, remembered on this computer.
  const [mode, setModeState] = useState<"list" | "graph">(() => { try { return localStorage.getItem("kalypso.memory.view") === "graph" ? "graph" : "list"; } catch { return "list"; } });
  const setMode = (m: "list" | "graph") => { setModeState(m); try { localStorage.setItem("kalypso.memory.view", m); } catch { /* private window */ } };
  const [graph, setGraph] = useState<GraphData | null>(live ? null : SAMPLE_GRAPH);
  useEffect(() => {
    if (!live || mode !== "graph") return;
    api.memoryGraph(state.ns).then(setGraph).catch((e) => toast(errorMessage(e), "err"));
  }, [state.ns, mode, live]);
  // A memory clicked in the graph opens in the list, found by its id.
  const openFromGraph = (id: string) => {
    if (!live) return toast("In the app, this opens the memory to read and edit.");
    setScope("all");
    setAgent("");
    setQuery(id);
    setMode("list");
  };

  const load = () => {
    if (!live) return;
    api.memoryList(state.ns, scope === "all" ? undefined : scope, agent || undefined, query.trim() || undefined).then(setItems).catch((e) => toast(errorMessage(e), "err"));
  };
  useEffect(() => {
    const t = window.setTimeout(load, query ? 200 : 0);
    return () => window.clearTimeout(t);
  }, [state.ns, scope, agent, query]);

  const nameOf = (id: string | null) => agents.find((a) => a.id === id)?.name ?? "an agent";
  const add = () => {
    if (!draft.trim()) return;
    api.memoryAdd(state.ns, draft).then(() => { setDraft(""); setAdding(false); toast("Saved. Every agent in this namespace gets it from its next run."); load(); }).catch((e) => toast(errorMessage(e), "err"));
  };
  const save = () => {
    if (!editing) return;
    api.memoryEdit(state.ns, editing.id, editing.text).then(() => { setEditing(null); load(); }).catch((e) => toast(errorMessage(e), "err"));
  };
  const remove = (m: MemoryRecord) => {
    if (!window.confirm(`Forget "${m.abstract}"?`)) return;
    api.memoryDelete(state.ns, m.id).then(() => { toast("Forgotten"); load(); }).catch((e) => toast(errorMessage(e), "err"));
  };

  return (
    <>
      <PageHead title="Memory" subtitle="What agents keep across runs. Shared memories reach every agent here; private ones stay with the agent that saved them.">
        <div className="segmented">
          <button className={mode === "list" ? "active" : ""} onClick={() => setMode("list")}>List</button>
          <button className={mode === "graph" ? "active" : ""} onClick={() => setMode("graph")}>Graph</button>
        </div>
        {live && <button className="btn primary" onClick={() => setAdding(true)}><Plus size={14} /> Add memory</button>}
      </PageHead>

      {mode === "graph" && (
        !graph ? <Skeleton rows={4} />
        : graph.nodes.length === 0 ? <EmptyState icon={Brain} title="Nothing to draw yet">The graph fills in as agents remember things.</EmptyState>
        : <>
            {!live && <p className="faint small" style={{ margin: "0 0 10px" }}>Sample memories. In the app, this is what your agents actually know.</p>}
            <MemoryGraph graph={graph} onOpen={openFromGraph} />
          </>
      )}
      {mode === "list" && <>

      <div className="row" style={{ gap: 10, marginBottom: 14, flexWrap: "wrap" }}>
        <label className="input-search" style={{ flex: "1 1 240px" }}>
          <Search size={14} aria-hidden="true" />
          <input className="input" value={query} onChange={(e) => setQuery(e.target.value)} placeholder="Search by words, names or paths" aria-label="Search memories" spellCheck={false} />
        </label>
        <div className="segmented">
          {([["all", "All"], ["namespace", "Shared"], ["agent", "Private"]] as const).map(([v, l]) => (
            <button key={v} className={scope === v ? "active" : ""} onClick={() => setScope(v)}>{l}</button>
          ))}
        </div>
        <select className="input" style={{ width: "auto" }} value={agent} onChange={(e) => setAgent(e.target.value)} aria-label="Private memories of">
          <option value="">Any agent</option>
          {agents.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
        </select>
      </div>

      {adding && (
        <div className="card" style={{ marginBottom: 14 }}>
          <textarea className="textarea" autoFocus rows={3} value={draft} onChange={(e) => setDraft(e.target.value)} placeholder={"One fact agents should know, for example:\nDeploys go through the tag workflow; never push to main."} />
          <div className="row" style={{ justifyContent: "flex-end", gap: 8, marginTop: 8 }}>
            <button className="btn ghost sm" onClick={() => { setAdding(false); setDraft(""); }}>Cancel</button>
            <button className="btn primary sm" disabled={!draft.trim()} onClick={add}>Save, shared</button>
          </div>
        </div>
      )}

      {!live ? (
        <EmptyState icon={Brain} title="Memory lives in the desktop app">Agents save what they learn there, and you can see and edit all of it on this page.</EmptyState>
      ) : items === null ? (
        <Skeleton rows={4} />
      ) : items.length === 0 ? (
        <EmptyState icon={Brain} title={query ? "Nothing matches" : "Nothing remembered yet"}>
          {query ? "Try other words, a file name or an identifier." : "Agents add to this as they work. You can add facts yourself too."}
        </EmptyState>
      ) : (
        <div className="card flush">
          <table className="table">
            <thead><tr><th>Memory</th><th>Who</th><th>Updated</th><th /></tr></thead>
            <tbody>
              {items.map((m) => (
                <tr key={m.id}>
                  <td style={{ maxWidth: 520 }}>
                    {editing?.id === m.id ? (
                      <>
                        <textarea className="textarea" rows={3} autoFocus value={editing.text} onChange={(e) => setEditing({ id: m.id, text: e.target.value })} />
                        <div className="row" style={{ gap: 8, marginTop: 6 }}>
                          <button className="btn primary sm" disabled={!editing.text.trim()} onClick={save}>Save</button>
                          <button className="btn ghost sm" onClick={() => setEditing(null)}>Cancel</button>
                        </div>
                      </>
                    ) : (
                      <>
                        <div style={{ fontWeight: 500 }}>{m.abstract}</div>
                        {m.text !== m.abstract && <div className="faint small" style={{ whiteSpace: "pre-wrap", marginTop: 2 }}>{m.text}</div>}
                      </>
                    )}
                  </td>
                  <td>
                    <span className="badge">{m.scope === "agent" ? `Private · ${nameOf(m.agent_id)}` : "Shared"}</span>
                    <div className="faint small" style={{ marginTop: 4 }}>by {m.source}</div>
                  </td>
                  <td className="faint small">
                    {day(m.updated_at)}
                    {m.recalled > 0 && <div>recalled {m.recalled}×</div>}
                  </td>
                  <td style={{ whiteSpace: "nowrap" }}>
                    <button className="btn ghost sm icon" title="Edit" aria-label="Edit" onClick={() => setEditing({ id: m.id, text: m.text })}><Pencil size={13} /></button>
                    <button className="btn ghost sm icon danger" title="Forget" aria-label="Forget" onClick={() => remove(m)}><Trash2 size={13} /></button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      </>}
    </>
  );
}
