import { useEffect, useState } from "react";
import { Hand } from "lucide-react";
import { api, errorMessage, isLive, onPolicyApproval, onPolicySettled } from "../backend";
import type { ApprovalRequest } from "../bindings/ApprovalRequest";
import { useToast } from "../store";
import { SecretRequestForm, secretAsked } from "./SecretRequest";

/**
 * Approvals inside the conversation (#90): when any agent hits an "Ask me" rule while you're in
 * Ask, the request shows here, with the exact action, the rule and who is asking. Answering it is
 * the same as answering the app-wide prompt, and either one clears the other.
 */
export function ChatApprovals({ ns }: { ns: string }) {
  const toast = useToast();
  const [queue, setQueue] = useState<ApprovalRequest[]>([]);
  const [remember, setRemember] = useState<Record<string, boolean>>({});

  useEffect(() => {
    if (!isLive()) return;
    api.policyPending(ns).then(setQueue).catch(() => {});
    const added = onPolicyApproval((r) => {
      if (r.ns === ns) setQueue((q) => (q.some((x) => x.id === r.id) ? q : [...q, r]));
    });
    const settled = onPolicySettled((id) => setQueue((q) => q.filter((x) => x.id !== id)));
    return () => { void added.then((f) => f()); void settled.then((f) => f()); };
  }, [ns]);

  if (!queue.length) return null;
  const answer = (r: ApprovalRequest, approve: boolean) =>
    api.policyDecide(r.ns, r.id, approve, approve && !!remember[r.id])
      .then(() => toast(approve ? `Approved for ${r.source}` : `Denied. ${r.source} will be told, and kalypso can adapt the plan.`, approve ? "ok" : "warn"))
      .catch((e) => toast(errorMessage(e), "err"))
      .finally(() => setQueue((q) => q.filter((x) => x.id !== r.id)));

  return (
    <div className="chat-approvals" aria-live="polite">
      {queue.map((r) => secretAsked(r) ? (
        <div key={r.id} className="chat-approval"><SecretRequestForm r={r} onDone={() => setQueue((q) => q.filter((x) => x.id !== r.id))} /></div>
      ) : (
        <div key={r.id} className="chat-approval" role="alertdialog" aria-labelledby={`ap-${r.id}`}>
          <div className="chat-approval-head">
            <span className="chat-approval-icon" aria-hidden="true"><Hand size={14} /></span>
            <div style={{ minWidth: 0 }}>
              <div id={`ap-${r.id}`} className="chat-approval-title"><b>{r.source}</b> wants to run this</div>
              <div className="faint small">Your rule: {r.policy}</div>
            </div>
          </div>
          <code className="chat-approval-action">{r.action}</code>
          {(r.reason || r.rule) && <div className="dim small">{[r.reason, r.rule].filter(Boolean).join(". ")}</div>}
          <div className="chat-approval-foot">
            <label className="row small dim" style={{ gap: 6, cursor: "pointer" }}>
              <input type="checkbox" checked={!!remember[r.id]} onChange={(e) => setRemember({ ...remember, [r.id]: e.target.checked })} style={{ accentColor: "var(--accent)" }} />
              Don't ask again for this run
            </label>
            <span className="spacer" />
            <button className="btn ghost sm" onClick={() => answer(r, false)}>Deny</button>
            <button className="btn primary sm" onClick={() => answer(r, true)}>Approve</button>
          </div>
        </div>
      ))}
    </div>
  );
}
