import { useCallback, useEffect, useState } from "react";
import { ChevronDown, RotateCcw, Wrench } from "lucide-react";
import { api, errorMessage, isLive, onAgentUpdate } from "../backend";
import type { KxChange } from "../bindings/KxChange";
import { useToast } from "../store";

/** UTC "YYYY-MM-DD HH:MM:SS" from the core, as a local "HH:MM". */
const hhmm = (ts: string) => new Date(`${ts.replace(" ", "T")}Z`).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/**
 * What kalypso changed in KALYPSO during this chat (#146): one line per change, newest last, with
 * Undo where it can be taken back. Folded like steps once there are more than a few.
 */
export function ChangeCards({ ns, since, until, masterId }: { ns: string; since: string; until: string; masterId?: string }) {
  const toast = useToast();
  const [changes, setChanges] = useState<KxChange[]>([]);
  const [open, setOpen] = useState<boolean | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const load = useCallback(() => {
    if (!isLive()) return;
    api.kxChanges(ns, since).then((all) => setChanges(until ? all.filter((c) => c.created_at < until) : all)).catch(() => {});
  }, [ns, since, until]);
  useEffect(load, [load]);
  // kalypso's changes happen in its turns: look again when it does something.
  useEffect(() => {
    if (!masterId) return;
    let t: number | undefined;
    const off = onAgentUpdate((u) => {
      if (u.agent_id !== masterId) return;
      window.clearTimeout(t);
      t = window.setTimeout(load, 400);
    });
    return () => { window.clearTimeout(t); void off.then((f) => f()); };
  }, [masterId, load]);

  if (!changes.length) return null;
  const expanded = open ?? changes.length <= 3;
  const undo = (c: KxChange) => {
    setBusy(c.id);
    api.kxUndo(ns, c.id).then(() => { toast(`Undone: ${c.summary}`); load(); }).catch((e) => toast(errorMessage(e), "err")).finally(() => setBusy(null));
  };

  return (
    <div className="plans">
      <div className="plan-card kx-changes">
        <button className="plan-head" onClick={() => setOpen(!expanded)} aria-expanded={expanded}>
          <Wrench size={14} className="plan-wait" aria-hidden="true" />
          <span className="plan-title">kalypso changed {changes.length === 1 ? "1 thing" : `${changes.length} things`} in KALYPSO</span>
          <ChevronDown size={14} style={{ transform: expanded ? "rotate(180deg)" : undefined, transition: "transform .15s" }} aria-hidden="true" />
        </button>
        {expanded && (
          <ol className="kx-change-list">
            {changes.map((c) => (
              <li key={c.id} className={c.undone_at ? "undone" : ""}>
                <span className="kx-change-text">{c.summary}</span>
                <span className="faint small">{hhmm(c.created_at)}</span>
                {c.undone_at ? (
                  <span className="faint small">Undone</span>
                ) : c.undoable ? (
                  <button className="btn ghost sm" disabled={busy === c.id} onClick={() => undo(c)} title="Put it back the way it was"><RotateCcw size={12} /> Undo</button>
                ) : (
                  <span className="faint small" title={c.why_not}>Can't undo</span>
                )}
              </li>
            ))}
          </ol>
        )}
      </div>
    </div>
  );
}
