import { useEffect, useState } from "react";
import { Brain, Pencil, Plus, Search, Trash2 } from "lucide-react";
import { api, errorMessage, isLive } from "../backend";
import type { Memory as MemoryRecord } from "../bindings/Memory";
import { EmptyState, PageHead, Skeleton } from "../components/ui";
import { useNamespaced, useStore, useToast } from "../store";
import "../styles/pages.css";

type Scope = "all" | "namespace" | "agent";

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
        {live && <button className="btn primary" onClick={() => setAdding(true)}><Plus size={14} /> Add memory</button>}
      </PageHead>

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
    </>
  );
}
