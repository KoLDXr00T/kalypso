import { useEffect, useState } from "react";
import { siGitlab } from "simple-icons";
import { Check, ExternalLink, GitBranch, Loader2, Plus, RefreshCw } from "lucide-react";
import { api, errorMessage } from "../backend";
import type { GitLabAccount } from "../bindings/GitLabAccount";
import { useStore, useToast } from "../store";
import { EmptyState, Modal } from "../components/ui";
import { BrandIcon } from "./Auth";

// GitLab accounts (#29), in Settings → Account, next to GitHub's: gitlab.com or a self-hosted
// instance, connected with a personal access token. The Changes page follows projects with them.

export function GitLabAccounts() {
  const toast = useToast();
  const [accounts, setAccounts] = useState<GitLabAccount[] | null>(null);
  const [connecting, setConnecting] = useState<{ replace?: GitLabAccount } | null>(null);
  useEffect(() => { api.glAccounts().then(setAccounts).catch((e) => { setAccounts([]); toast(errorMessage(e), "err"); }); }, []);
  const upsert = (a: GitLabAccount) => setAccounts((all) => (all ?? []).some((x) => x.id === a.id) ? (all ?? []).map((x) => (x.id === a.id ? a : x)) : [...(all ?? []), a]);

  return (
    <div style={{ marginBottom: 20 }}>
      <div className="row" style={{ alignItems: "baseline" }}>
        <div className="section-title">GitLab accounts</div>
        <span className="spacer" />
        {!!accounts?.length && <button className="btn sm" onClick={() => setConnecting({})}><Plus size={13} /> Connect account</button>}
      </div>
      <div className="card" style={{ padding: "4px 18px" }}>
        {accounts === null && <p className="faint" style={{ padding: "12px 0" }}><Loader2 size={14} className="spin" /> Loading accounts…</p>}
        {accounts?.length === 0 && (
          <EmptyState icon={GitBranch} title="No GitLab accounts yet" action={<button className="btn primary" onClick={() => setConnecting({})}>Connect GitLab</button>}>
            Connect gitlab.com or your own instance to follow its projects on the Changes page. The token stays in KALYPSO.
          </EmptyState>
        )}
        {accounts?.map((a) => (
          <Row key={a.id} a={a} onChange={upsert} onRemove={() => setAccounts((all) => (all ?? []).filter((x) => x.id !== a.id))} onReconnect={() => setConnecting({ replace: a })} />
        ))}
      </div>
      {connecting && <Connect replace={connecting.replace} onClose={() => setConnecting(null)} onDone={(a) => { upsert(a); setConnecting(null); toast(`${a.label} connected`); }} />}
    </div>
  );
}

function Row({ a, onChange, onRemove, onReconnect }: { a: GitLabAccount; onChange: (a: GitLabAccount) => void; onRemove: () => void; onReconnect: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const [renaming, setRenaming] = useState(false);
  const [label, setLabel] = useState(a.label);
  const [busy, setBusy] = useState(false);
  const run = (p: Promise<GitLabAccount>) => { setBusy(true); p.then(onChange).catch((e) => toast(errorMessage(e), "err")).finally(() => setBusy(false)); };
  const toggleNs = (ns: string) => run(api.glAccountNamespaces(a.id, a.namespaces.includes(ns) ? a.namespaces.filter((n) => n !== ns) : [...a.namespaces, ns]));
  const save = () => { run(api.glAccountRename(a.id, label)); setRenaming(false); };
  const reconnect = a.status === "reconnect";
  return (
    <div className="gh-account">
      <div className="row" style={{ gap: 12, alignItems: "flex-start" }}>
        {a.avatar_url ? <img className="gh-avatar" src={a.avatar_url} alt="" /> : <span className="gh-avatar"><BrandIcon icon={siGitlab} size={16} /></span>}
        <div style={{ flex: 1, minWidth: 0 }}>
          {renaming ? (
            <div className="row" style={{ gap: 6 }}>
              <input className="input" autoFocus value={label} maxLength={40} onChange={(e) => setLabel(e.target.value)}
                onKeyDown={(e) => { if (e.key === "Enter") save(); if (e.key === "Escape") { setLabel(a.label); setRenaming(false); } }} />
              <button className="btn sm" onClick={save}>Save</button>
            </div>
          ) : (
            <div>{a.label} <span className="faint">· {a.login}</span> <span className="badge">{a.host.replace(/^https?:\/\//, "")}</span></div>
          )}
          <div className="faint small">{a.scopes.length ? `Scopes: ${a.scopes.join(", ")}` : "Personal access token"}</div>
          {reconnect && <div className="gh-reconnect small" role="alert">{a.status_reason ?? "GitLab no longer accepts this account's token."}</div>}
        </div>
        <div className="row" style={{ gap: 4 }}>
          {reconnect
            ? <button className="btn primary sm" onClick={onReconnect}>Reconnect</button>
            : <button className="btn ghost sm icon" title="Check now" aria-label="Check now" disabled={busy} onClick={() => run(api.glAccountCheck(a.id))}>{busy ? <Loader2 size={13} className="spin" /> : <RefreshCw size={13} />}</button>}
          {!renaming && <button className="btn ghost sm" onClick={() => setRenaming(true)}>Rename</button>}
          <button className="btn ghost sm" onClick={() => {
            if (!confirm(`Disconnect ${a.label}? The Changes page stops following its projects.`)) return;
            api.glAccountRemove(a.id).then(() => { onRemove(); toast(`${a.label} disconnected`, "info"); }).catch((e) => toast(errorMessage(e), "err"));
          }}>Disconnect</button>
        </div>
      </div>
      <div className="gh-ns" role="group" aria-label={`Namespaces that may use ${a.label}`}>
        <span className="faint small">Used in</span>
        {state.namespaces.map((n) => (
          <button key={n.id} className={`chip${a.namespaces.includes(n.id) ? " on" : ""}`} aria-pressed={a.namespaces.includes(n.id)} disabled={busy} onClick={() => toggleNs(n.id)}>
            {a.namespaces.includes(n.id) && <Check size={11} />} {n.name}
          </button>
        ))}
      </div>
    </div>
  );
}

function Connect({ replace, onClose, onDone }: { replace?: GitLabAccount; onClose: () => void; onDone: (a: GitLabAccount) => void }) {
  const { state } = useStore();
  const [host, setHost] = useState("https://gitlab.com");
  const [label, setLabel] = useState("");
  const [token, setToken] = useState("");
  const [namespaces, setNamespaces] = useState<string[]>(replace ? replace.namespaces : [state.ns]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const base = (replace?.host ?? host).replace(/\/+$/, "") || "https://gitlab.com";
  const connect = () => {
    if (!token.trim()) { setError("Paste a token first."); return; }
    setBusy(true); setError(null);
    api.glConnect(host, label, token, namespaces, replace?.id).then(onDone).catch((e) => setError(errorMessage(e))).finally(() => setBusy(false));
  };
  return (
    <Modal title={replace ? `Reconnect ${replace.label}` : "Connect a GitLab account"} subtitle={replace ? `Paste a new token for ${replace.login} on ${replace.host.replace(/^https?:\/\//, "")}.` : "Follow its projects on the Changes page. The token stays in KALYPSO."} onClose={onClose}>
      {!replace && (
        <>
          <label className="field">Instance<input className="input mono" value={host} spellCheck={false} placeholder="https://gitlab.com" onChange={(e) => setHost(e.target.value)} /></label>
          <label className="field">Name<input className="input" value={label} maxLength={40} placeholder="For example: work, or personal" onChange={(e) => setLabel(e.target.value)} /></label>
          <div className="field">
            Namespaces that may use it
            <div className="gh-ns" style={{ marginTop: 6 }}>
              {state.namespaces.map((n) => {
                const on = namespaces.includes(n.id);
                return <button key={n.id} type="button" className={`chip${on ? " on" : ""}`} aria-pressed={on} onClick={() => setNamespaces(on ? namespaces.filter((x) => x !== n.id) : [...namespaces, n.id])}>{on && <Check size={11} />} {n.name}</button>;
              })}
            </div>
          </div>
        </>
      )}
      <label className="field">
        Token
        <input className="input mono" type="password" autoComplete="off" spellCheck={false} placeholder="glpat-…" value={token}
          onChange={(e) => { setToken(e.target.value); setError(null); }} onKeyDown={(e) => e.key === "Enter" && connect()} />
      </label>
      <p className="faint small" style={{ margin: 0 }}>
        A personal access token with the <code>read_api</code> scope.{" "}
        <a href={`${base}/-/user_settings/personal_access_tokens?name=KALYPSO&scopes=read_api`} target="_blank" rel="noreferrer">Create one <ExternalLink size={11} /></a>
      </p>
      {error && <div className="setup-problem" role="alert">{error}</div>}
      <div className="row" style={{ justifyContent: "flex-end", gap: 8 }}>
        <button className="btn ghost" onClick={onClose}>Cancel</button>
        <button className="btn primary" disabled={busy} onClick={connect}>{busy && <Loader2 size={13} className="spin" />} {replace ? "Reconnect" : "Connect"}</button>
      </div>
    </Modal>
  );
}
