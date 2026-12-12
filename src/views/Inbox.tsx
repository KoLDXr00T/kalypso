import { useEffect, useState } from "react";
import { Bell, BellOff, Check, Pencil, Plus, Send, Trash2 } from "lucide-react";
import { api, errorMessage, isLive, onInbox, onPolicyApproval } from "../backend";
import type { ApprovalRequest } from "../bindings/ApprovalRequest";
import type { Channel } from "../bindings/Channel";
import type { Notification } from "../bindings/Notification";
import { secretAsked } from "../components/SecretRequest";
import { EmptyState, Field, Modal, ModalActions, PageHead, PreviewNote, PrimaryButton, Skeleton, Toggle, useErrors } from "../components/ui";
import { formatDateTime, fromDb } from "../prefs";
import { useNamespaced, useStore, useToast } from "../store";
import type { ViewId } from "../types";
import "../styles/inbox.css";

const KINDS: { id: string; label: string; view: ViewId }[] = [
  { id: "approval", label: "Approvals", view: "policies" },
  { id: "agent_failed", label: "Failures", view: "agents" },
  { id: "agent_done", label: "Finished work", view: "agents" },
  { id: "budget", label: "Budget", view: "budget" },
  { id: "engine", label: "Sandboxes", view: "sandboxes" },
];

/** How many notifications in the current namespace are unread, kept current. */
export function useUnread(): number {
  const { state } = useStore();
  const [n, setN] = useState(0);
  useEffect(() => {
    if (!isLive() || !state.session) return;
    let gone = false;
    const load = () => api.inboxUnread(state.ns).then((x) => { if (!gone) setN(x); }).catch(() => {});
    setN(0);
    load();
    const off = onInbox((ns) => { if (ns === state.ns) load(); });
    return () => { gone = true; void off.then((f) => f()); };
  }, [state.ns, state.session]);
  return n;
}

/** Everything that needs you (#104), and the channels it is also sent to. */
export function Inbox() {
  const { state, dispatch } = useStore();
  const toast = useToast();
  const { agents } = useNamespaced();
  const [items, setItems] = useState<Notification[] | null>(isLive() ? null : []);
  const [pending, setPending] = useState<ApprovalRequest[]>([]);
  const [kind, setKind] = useState("all");
  const [unreadOnly, setUnreadOnly] = useState(false);
  const fail = (e: unknown) => toast(errorMessage(e), "err");

  useEffect(() => {
    if (!isLive()) return;
    let gone = false;
    const load = () =>
      Promise.all([api.inboxList(state.ns), api.policyPending(state.ns)])
        .then(([n, p]) => { if (!gone) { setItems(n); setPending(p); } })
        .catch((e) => { if (!gone) { setItems((x) => x ?? []); fail(e); } });
    setItems(null);
    load();
    const offs = [onInbox((ns) => { if (ns === state.ns) load(); }), onPolicyApproval((r) => { if (r.ns === state.ns) load(); })];
    return () => { gone = true; offs.forEach((o) => void o.then((f) => f())); };
  }, [state.ns]);

  const answer = (r: ApprovalRequest, approve: boolean) =>
    api.policyDecide(r.ns, r.id, approve, false).then(() => toast(approve ? `Approved for ${r.source}` : `Denied ${r.source}`, approve ? "ok" : "warn")).catch(fail);
  const open = (n: Notification) => {
    if (!n.read && !n.approval) api.inboxMark(state.ns, n.id, true).catch(fail);
    dispatch({ type: "view", view: KINDS.find((k) => k.id === n.kind)?.view ?? "overview" });
  };
  const mute = (n: Notification) =>
    api.inboxMute(state.ns, n.agent_id!, 60).then(() => toast(`${agents.find((a) => a.id === n.agent_id)?.name ?? "The agent"} is muted for an hour. Its approvals still come through.`)).catch(fail);

  const shown = (items ?? []).filter((n) => (kind === "all" || n.kind === kind) && (!unreadOnly || !n.read));
  const unread = (items ?? []).filter((n) => !n.read).length;

  return (
    <>
      <PageHead title="Inbox" subtitle="What needs you: approvals, failures, finished work and budget alerts.">
        {unread > 0 && <button className="btn" onClick={() => api.inboxMark(state.ns, null, true).catch(fail)}><Check size={14} /> Mark all read</button>}
      </PageHead>
      {!isLive() && <PreviewNote issue={104}>Notifications come from the desktop app's core. They arrive with</PreviewNote>}

      <div className="row" style={{ marginBottom: 12, flexWrap: "wrap" }}>
        <div className="segmented">
          {[{ id: "all", label: "All" }, ...KINDS].map((k) => <button key={k.id} className={kind === k.id ? "active" : ""} aria-pressed={kind === k.id} onClick={() => setKind(k.id)}>{k.label}</button>)}
        </div>
        <span className="spacer" />
        <label className="row small dim" style={{ gap: 6 }}><input type="checkbox" checked={unreadOnly} onChange={(e) => setUnreadOnly(e.target.checked)} /> Unread only</label>
      </div>

      {!items ? <Skeleton rows={4} /> : shown.length === 0 ? (
        <EmptyState icon={Bell} title={items.length ? "Nothing here" : "You're all caught up"}>
          {items.length ? "No notification matches these filters." : "When an agent needs you, fails or finishes, it shows up here."}
        </EmptyState>
      ) : (
        <div className="card flush" style={{ marginBottom: 24 }}>
          {shown.map((n) => {
            const ask = n.approval ? pending.find((p) => p.id === n.approval) : undefined;
            return (
              <div key={n.id} className={`inbox-row${n.read ? "" : " unread"}`}>
                <button className="inbox-text" onClick={() => open(n)} aria-label={`${n.read ? "" : "Unread: "}${n.title}`}>
                  <span className="inbox-title">{n.title}</span>
                  {/* What you approve is shown whole, from the request itself. */}
                  {ask ? (
                    <>
                      <code className="approval-action">{ask.detail}</code>
                      <span className="dim small">{ask.policy}: {ask.reason}. {ask.rule}</span>
                    </>
                  ) : n.body && <span className="dim small inbox-body">{n.body}</span>}
                  <span className="faint small">{formatDateTime(fromDb(n.ts), state.prefs)}</span>
                </button>
                <div className="row" style={{ gap: 6 }}>
                  {/* A request for a secret needs its value, which the prompt on screen asks for. */}
                  {ask && !secretAsked(ask) && <><button className="btn sm" onClick={() => answer(ask, false)}>Deny</button><button className="btn sm primary" onClick={() => answer(ask, true)}>Approve</button></>}
                  {n.agent_id && <button className="btn ghost sm icon" title="Mute this agent for an hour" aria-label="Mute this agent for an hour" onClick={() => mute(n)}><BellOff size={13} /></button>}
                  {!n.approval && <button className="btn ghost sm" onClick={() => api.inboxMark(state.ns, n.id, !n.read).catch(fail)}>{n.read ? "Mark unread" : "Mark read"}</button>}
                </div>
              </div>
            );
          })}
        </div>
      )}
      {isLive() && <Channels />}
    </>
  );
}

const SERVICES: { id: string; label: string; hint: string; placeholder: string }[] = [
  { id: "slack", label: "Slack", hint: "An incoming webhook, from your Slack app's settings.", placeholder: "https://hooks.slack.com/services/…" },
  { id: "discord", label: "Discord", hint: "Channel settings, Integrations, Webhooks.", placeholder: "https://discord.com/api/webhooks/…" },
  { id: "teams", label: "Microsoft Teams", hint: "A Workflows webhook: “Post to a channel when a webhook request is received”.", placeholder: "https://…" },
  { id: "ntfy", label: "ntfy", hint: "The topic's address. Anyone who knows a public topic can read it.", placeholder: "https://ntfy.sh/my-topic" },
  { id: "webhook", label: "Webhook", hint: "Gets signed JSON.", placeholder: "https://example.com/kalypso" },
];
const service = (id: string) => SERVICES.find((s) => s.id === id);

function Channels() {
  const { state } = useStore();
  const toast = useToast();
  const [channels, setChannels] = useState<Channel[]>([]);
  const [editing, setEditing] = useState<Channel | "new" | null>(null);
  const [testing, setTesting] = useState("");
  const load = () => api.channelList(state.ns).then(setChannels).catch(() => {});
  useEffect(() => {
    setChannels([]);
    load();
    const off = onInbox((ns) => { if (ns === state.ns) load(); });
    return () => void off.then((f) => f());
  }, [state.ns]);
  const fail = (e: unknown) => toast(errorMessage(e), "err");
  const test = (c: Channel) => {
    setTesting(c.id);
    api.channelTest(state.ns, c.id).then(() => toast(`Sent to ${c.name}`)).catch(fail).finally(() => { setTesting(""); load(); });
  };
  const toggle = (c: Channel) => api.channelSave(state.ns, { id: c.id, name: c.name, kind: c.kind, kinds: c.kinds, enabled: !c.enabled }).then(load).catch(fail);
  const remove = (c: Channel) => {
    if (confirm(`Stop sending to ${c.name}? Its address is removed from the Vault.`)) api.channelDelete(state.ns, c.id).then(load).catch(fail);
  };
  return (
    <>
      <div className="row" style={{ marginBottom: 8 }}>
        <div style={{ flex: 1 }}>
          <div className="section-title" style={{ margin: 0 }}>Also send to</div>
          <span className="faint small">Messages leave this computer. Secret values are taken out first. Approvals are answered in KALYPSO.</span>
        </div>
        <PrimaryButton onClick={() => setEditing("new")} icon={<Plus size={14} />}>Add channel</PrimaryButton>
      </div>
      {channels.length > 0 && (
        <div className="card flush">
          {channels.map((c) => (
            <div key={c.id} className="inbox-row">
              <div className="inbox-text">
                <span className="inbox-title">{c.name} <span className="badge">{service(c.kind)?.label ?? c.kind}</span></span>
                <span className="dim small">{KINDS.filter((k) => c.kinds.includes(k.id)).map((k) => k.label).join(", ") || "Nothing picked yet"}</span>
                {c.last_error ? <span className="small inbox-bad">Last delivery failed: {c.last_error}</span> : c.last_ok && <span className="faint small">Last delivered {formatDateTime(fromDb(c.last_ok), state.prefs)}</span>}
              </div>
              <div className="row" style={{ gap: 6 }}>
                <button className="btn sm" disabled={!!testing} onClick={() => test(c)}><Send size={12} /> {testing === c.id ? "Sending…" : "Send test"}</button>
                <Toggle on={c.enabled} onChange={() => toggle(c)} label={`Send to ${c.name}`} />
                <button className="btn ghost sm icon" title={`Edit ${c.name}`} onClick={() => setEditing(c)}><Pencil size={13} /></button>
                <button className="btn ghost sm icon danger" title={`Remove ${c.name}`} onClick={() => remove(c)}><Trash2 size={13} /></button>
              </div>
            </div>
          ))}
        </div>
      )}
      {editing && <ChannelForm channel={editing === "new" ? null : editing} onClose={() => setEditing(null)} onSaved={load} />}
    </>
  );
}

function ChannelForm({ channel, onClose, onSaved }: { channel: Channel | null; onClose: () => void; onSaved: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const { errors, check, clear } = useErrors();
  const [kind, setKind] = useState(channel?.kind ?? "slack");
  const [name, setName] = useState(channel?.name ?? "");
  const [url, setUrl] = useState("");
  const [kinds, setKinds] = useState<string[]>(channel?.kinds ?? ["approval", "agent_failed", "budget"]);
  const s = service(kind)!;
  const save = () => {
    if (!check({ name: name.trim() ? undefined : "Name it, for example the channel it posts to.", url: channel || url.trim() ? undefined : "Paste its address." })) return;
    api.channelSave(state.ns, { id: channel?.id, name: name.trim(), kind, url: url.trim() || undefined, kinds, enabled: channel?.enabled ?? true })
      .then(() => { toast(`${name.trim()} saved. Send a test to check it.`); onSaved(); onClose(); })
      .catch((e) => toast(errorMessage(e), "err"));
  };
  return (
    <Modal title={channel ? `Edit ${channel.name}` : "Add channel"} subtitle={`Sends notifications from ${state.ns}.`} onClose={onClose}>
      <div className="field-row">
        <label className="field">Service
          <select className="select" value={kind} disabled={!!channel} onChange={(e) => setKind(e.target.value)}>{SERVICES.map((x) => <option key={x.id} value={x.id}>{x.label}</option>)}</select>
        </label>
        <Field label="Name" error={errors.name}>
          <input className="input" value={name} onChange={(e) => { setName(e.target.value); clear("name"); }} placeholder="#agents" />
        </Field>
      </div>
      <Field label="Address" error={errors.url} hint={channel ? "Kept in the Vault. Leave it empty to keep the saved one." : `${s.hint} Kept in the Vault.`}>
        <input className="input mono" type="password" autoComplete="off" value={url} onChange={(e) => { setUrl(e.target.value); clear("url"); }} placeholder={s.placeholder} />
      </Field>
      <div className="field" role="group" aria-labelledby="channel-kinds">
        <span id="channel-kinds">Send</span>
        {KINDS.map((k) => (
          <label key={k.id} className="row" style={{ gap: 6 }}>
            <input type="checkbox" checked={kinds.includes(k.id)} onChange={(e) => setKinds(e.target.checked ? [...kinds, k.id] : kinds.filter((x) => x !== k.id))} /> {k.label}
          </label>
        ))}
      </div>
      {channel?.signing_secret && <p className="faint small" style={{ margin: 0 }}>Check <span className="mono">x-kalypso-signature</span>: <span className="mono">sha256=</span> and the HMAC-SHA256 of <span className="mono">timestamp.body</span>, with the secret <span className="mono">{channel.signing_secret}</span> from the Vault.</p>}
      <ModalActions onCancel={onClose} onConfirm={save} confirm="Save" />
    </Modal>
  );
}
