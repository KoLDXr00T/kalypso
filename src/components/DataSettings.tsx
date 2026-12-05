import { useCallback, useEffect, useState } from "react";
import { ArchiveRestore, DatabaseBackup, RefreshCw, Trash2, X } from "lucide-react";
import { api, errorMessage, isLive } from "../backend";
import type { DataInfo } from "../bindings/DataInfo";
import { useToast } from "../store";
import { Skeleton } from "./ui";

const RETENTION = [
  [7, "1 week"],
  [30, "30 days"],
  [90, "90 days"],
  [365, "1 year"],
  [0, "Forever"],
] as const;

const KIND: Record<string, string> = { daily: "Daily", manual: "Backed up by you", "before-restore": "Before a restore" };
const kindLabel = (k: string) => KIND[k] ?? (k.startsWith("pre-v") ? "Before an update" : k);

export const formatBytes = (n: number) =>
  n < 1024 ? `${n} B` : n < 1024 ** 2 ? `${(n / 1024).toFixed(0)} KB` : n < 1024 ** 3 ? `${(n / 1024 ** 2).toFixed(1)} MB` : `${(n / 1024 ** 3).toFixed(2)} GB`;

/** Settings → Data (#130): where KALYPSO keeps everything, backups, restore and how long runs are kept. */
export function DataSettings() {
  const toast = useToast();
  const [info, setInfo] = useState<DataInfo | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const load = useCallback(() => {
    api.dataInfo().then(setInfo).catch((e) => toast(errorMessage(e), "err"));
  }, [toast]);
  useEffect(() => { if (isLive()) load(); }, [load]);

  const act = async (key: string, fn: () => Promise<unknown>, done?: string) => {
    setBusy(key);
    try {
      await fn();
      if (done) toast(done);
      load();
    } catch (e) {
      toast(errorMessage(e), "err");
    } finally {
      setBusy(null);
    }
  };

  if (!isLive()) return <p className="dim">Backups and retention are available in the desktop app.</p>;
  if (!info) return <Skeleton rows={4} />;
  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 22 }}>
      <div className="card data-summary">
        <div>
          <div className="faint small">Everything KALYPSO stores</div>
          <div className="data-size">{formatBytes(info.size)}</div>
          <div className="faint small mono clip" title={info.path}>{info.path}</div>
        </div>
        <button className="btn" disabled={busy === "backup"} onClick={() => act("backup", api.dataBackup, "Backed up")}>
          <DatabaseBackup size={14} /> Back up now
        </button>
      </div>

      {info.restore_pending && (
        <div className="card data-pending" role="status">
          <ArchiveRestore size={16} />
          <div style={{ flex: 1 }}>
            <b>Restore is ready.</b> KALYPSO will restore <span className="mono">{info.restore_pending}</span> when it restarts. Your current data is copied aside first.
          </div>
          <button className="btn primary sm" onClick={() => api.appRestart()}><RefreshCw size={13} /> Restart now</button>
          <button className="btn ghost sm icon" title="Cancel the restore" onClick={() => act("cancel", api.dataRestoreCancel, "Restore cancelled")}><X size={13} /></button>
        </div>
      )}

      <div className="field">
        Keep agent runs for
        <div className="segmented" role="radiogroup" aria-label="Keep agent runs for" style={{ alignSelf: "flex-start" }}>
          {RETENTION.map(([d, label]) => (
            <button key={d} role="radio" aria-checked={info.retention_days === d} className={info.retention_days === d ? "active" : ""} onClick={() => act("retention", () => api.dataSetRetention(d), `Runs kept ${d ? `for ${label.toLowerCase()}` : "forever"}`)}>
              {label}
            </button>
          ))}
        </div>
        <span className="faint small">
          Finished runs and their transcripts older than this are removed every hour, and the space is given back. Spend history is kept for 13 months, so budgets stay right.
          {" "}
          <button className="link" disabled={busy === "prune"} onClick={() => act("prune", async () => {
            const r = await api.dataPrune();
            toast(r.runs ? `Removed ${r.runs} old run${r.runs === 1 ? "" : "s"}, freed ${formatBytes(r.freed)}` : "Nothing to clean up");
          })}>
            <Trash2 size={11} /> Clean up now
          </button>
        </span>
      </div>

      <div className="field">
        Backups
        <span className="faint small">A copy is made every day and before every update. The last 7 are kept, and secrets stay encrypted in them.</span>
        {info.backups.length === 0 ? (
          <p className="dim" style={{ margin: 0 }}>No backups yet. The first one is made within the hour.</p>
        ) : (
          <div className="card data-backups">
            {info.backups.map((b) => (
              <div key={b.name} className="data-backup">
                <div style={{ minWidth: 0 }}>
                  <div>{b.created.slice(0, 16)} <span className="faint">UTC</span></div>
                  <div className="faint small">{kindLabel(b.kind)} · {formatBytes(b.size)}</div>
                </div>
                <span className="spacer" />
                <button
                  className="btn ghost sm"
                  disabled={info.restore_pending === b.name}
                  onClick={() => {
                    if (!confirm(`Restore the backup from ${b.created.slice(0, 16)} UTC? It replaces everything KALYPSO stores when it next starts. A copy of your current data is kept.`)) return;
                    act("restore", () => api.dataRestore(b.name));
                  }}
                >
                  <ArchiveRestore size={13} /> Restore
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
