import { useState } from "react";
import { KeyRound } from "lucide-react";
import { api, errorMessage } from "../backend";
import type { ApprovalRequest } from "../bindings/ApprovalRequest";
import { useToast } from "../store";

/** kalypso asking you to add a secret (`kx secret request`, #146); matches `SECRET_POLICY_ID` in gateway/kx.rs. */
const SECRET_POLICY_ID = "kx.secret";

/** The secret a request asks for, or null when it's an ordinary approval. */
export function secretAsked(r: ApprovalRequest): { name: string; scope: string } | null {
  if (r.policy_id !== SECRET_POLICY_ID) return null;
  const m = /^add the secret ([A-Z0-9_]+) \(scope: ([a-z-]+)\)$/.exec(r.action);
  return m ? { name: m[1], scope: m[2] } : null;
}

const SCOPE_WORDS: Record<string, string> = {
  agent: "for the agents it's given to",
  "on-request": "only for approved commands",
  namespace: "for every agent in this namespace",
};

/**
 * The value goes from this field straight to the vault through the app; kalypso is only told
 * that the secret now exists. Declining tells it you said no.
 */
export function SecretRequestForm({ r, onDone }: { r: ApprovalRequest; onDone: () => void }) {
  const toast = useToast();
  const asked = secretAsked(r)!;
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);

  const add = async () => {
    if (!value) return;
    setBusy(true);
    try {
      await api.secretSet(r.ns, asked.name, value, asked.scope);
      setValue("");
      await api.policyDecide(r.ns, r.id, true, false);
      toast(`${asked.name} is in the vault. kalypso never sees its value.`);
      onDone();
    } catch (e) {
      toast(errorMessage(e), "err");
    } finally {
      setBusy(false);
    }
  };
  const decline = () => {
    api.policyDecide(r.ns, r.id, false, false).then(() => toast(`Declined. ${r.source} will be told.`, "warn")).catch((e) => toast(errorMessage(e), "err")).finally(onDone);
  };

  return (
    <form className="secret-request" onSubmit={(e) => { e.preventDefault(); add(); }}>
      <div className="row" style={{ gap: 8 }}>
        <span className="chat-approval-icon" aria-hidden="true"><KeyRound size={14} /></span>
        <div style={{ minWidth: 0 }}>
          <div className="chat-approval-title"><b>{r.source}</b> asks you to add <code>{asked.name}</code></div>
          <div className="faint small">Used {SCOPE_WORDS[asked.scope] ?? asked.scope}. The value goes straight to the vault.</div>
        </div>
      </div>
      {r.reason && <div className="dim small">{r.reason}</div>}
      <input className="input mono" type="password" autoComplete="off" spellCheck={false} value={value} onChange={(e) => setValue(e.target.value)}
        placeholder={`Value of ${asked.name}`} aria-label={`Value of ${asked.name}`} autoFocus disabled={busy} />
      <div className="row" style={{ justifyContent: "flex-end", gap: 8 }}>
        <button type="button" className="btn ghost sm" onClick={decline} disabled={busy}>Decline</button>
        <button type="submit" className="btn primary sm" disabled={!value || busy}>Add to vault</button>
      </div>
    </form>
  );
}
