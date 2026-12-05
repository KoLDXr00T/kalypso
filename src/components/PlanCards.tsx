import { useCallback, useEffect, useState } from "react";
import { Check, ChevronDown, CircleDashed, ListChecks, Loader, RotateCcw, Square, X } from "lucide-react";
import { api, errorMessage, isLive, onTaskChanged } from "../backend";
import type { AgentEvent } from "../bindings/AgentEvent";
import type { Plan } from "../bindings/Plan";
import type { Task } from "../bindings/Task";
import { useToast } from "../store";

const open = (t: Task) => t.status === "queued" || t.status === "running";
const waiting = (t: Task, plan: Plan) => t.status === "queued" && t.depends_on.some((d) => plan.tasks.find((x) => x.id === d)?.status !== "done");

function StepIcon({ t, plan }: { t: Task; plan: Plan }) {
  if (t.status === "running") return <Loader size={14} className="plan-spin" aria-label="working" />;
  if (t.status === "done" || t.status === "review") return <Check size={14} className="plan-ok" aria-label="done" />;
  if (t.status === "failed") return <X size={14} className="plan-bad" aria-label="failed" />;
  return <CircleDashed size={14} className="plan-wait" aria-label={waiting(t, plan) ? "waiting for another step" : "queued"} />;
}

function stateLabel(t: Task, plan: Plan) {
  if (t.status === "running") return t.attempts > 1 ? `working · attempt ${t.attempts}` : "working";
  if (t.status === "queued") {
    if (t.status_note.startsWith("retrying")) return "retrying";
    if (waiting(t, plan)) {
      const first = plan.tasks.find((x) => t.depends_on.includes(x.id) && x.status !== "done");
      return first ? `after “${first.title}”` : "waiting";
    }
    return "queued";
  }
  if (t.status === "failed") return t.status_note.startsWith("skipped") ? "skipped" : t.status_note.startsWith("cancelled") ? "cancelled" : "failed";
  return "done";
}

/** What the agent did for one step: its tool calls and what it said, as a compact log. */
function Activity({ ns, id }: { ns: string; id: string }) {
  const [events, setEvents] = useState<AgentEvent[] | null>(null);
  useEffect(() => {
    api.taskActivity(ns, id).then(setEvents).catch(() => setEvents([]));
  }, [ns, id]);
  if (!events) return <div className="plan-log faint small">Loading…</div>;
  if (!events.length) return <div className="plan-log faint small">Not handed over yet.</div>;
  return (
    <ol className="plan-log">
      {events.filter((e) => e.kind !== "input").map((e) => (
        <li key={e.id} className={`plan-log-${e.kind}`}>
          {e.kind === "tool" ? <span className="mono">{e.text}</span> : e.text}
        </li>
      ))}
    </ol>
  );
}

function PlanCard({ ns, plan, onChange, nameOf, agents }: { ns: string; plan: Plan; onChange: () => void; nameOf: (t: Task) => string; agents: { id: string; name: string }[] }) {
  const toast = useToast();
  const finished = plan.tasks.filter((t) => !open(t)).length;
  const failed = plan.tasks.filter((t) => t.status === "failed").length;
  const [expanded, setExpanded] = useState(finished < plan.tasks.length);
  const [shown, setShown] = useState<string | null>(null);
  const act = (fn: () => Promise<unknown>, done: string) => fn().then(() => { toast(done); onChange(); }).catch((e) => toast(errorMessage(e), "err"));
  const [note, setNote] = useState("");
  const running = plan.tasks.some(open);
  const steer = () => {
    const text = note.trim();
    if (!text) return;
    api.planSteer(ns, plan.id, text)
      .then(([r, w]) => { toast(r + w ? `Passed on to ${r + w} step${r + w === 1 ? "" : "s"}` : "Every step has finished"); setNote(""); onChange(); })
      .catch((e) => toast(errorMessage(e), "err"));
  };

  return (
    <div className={`plan-card ${expanded ? "open" : ""}`}>
      <button className="plan-head" onClick={() => setExpanded(!expanded)} aria-expanded={expanded}>
        <ListChecks size={15} />
        <span className="plan-title">{plan.title}</span>
        <span className="plan-progress">
          {finished}/{plan.tasks.length} done{failed ? ` · ${failed} not finished` : ""}
        </span>
        <span className="plan-bar" aria-hidden="true">
          {plan.tasks.map((t) => <i key={t.id} className={`plan-seg ${t.status}`} />)}
        </span>
        <ChevronDown size={14} className="plan-chev" />
      </button>
      {expanded && (
        <>
        <ol className="plan-steps">
          {plan.tasks.map((t) => (
            <li key={t.id} className={`plan-step ${t.status}`}>
              <button className="plan-step-row" onClick={() => setShown(shown === t.id ? null : t.id)} aria-expanded={shown === t.id}>
                <StepIcon t={t} plan={plan} />
                <span className="plan-step-title">{t.title}</span>
                <span className="plan-step-agent">{nameOf(t)}</span>
                <span className="plan-step-state">{stateLabel(t, plan)}</span>
              </button>
              {shown === t.id && (
                <div className="plan-step-detail">
                  {t.status_note && <p className="plan-note">{t.status_note}</p>}
                  {t.result && !open(t) && <p className="plan-result">{t.result}</p>}
                  <Activity ns={ns} id={t.id} />
                  <div className="plan-step-actions">
                    {t.status === "failed" && <button className="btn sm" onClick={() => act(() => api.taskRetry(ns, t.id), "Retrying")}><RotateCcw size={12} /> Retry</button>}
                    {t.status === "running" && <button className="btn ghost sm" onClick={() => act(() => api.taskCancel(ns, t.id), "Cancelled. The other steps keep going.")}><Square size={11} /> Cancel</button>}
                    {t.status === "queued" && <button className="btn ghost sm" onClick={() => act(() => api.taskCancel(ns, t.id), "Removed from the plan")}><X size={11} /> Remove</button>}
                    {(t.status === "queued" || t.status === "failed") && agents.length > 1 && (
                      <select className="select plan-reassign" aria-label="Give this step to another agent" value={t.agent_id}
                        onChange={(e) => act(async () => {
                          await api.taskUpdate(ns, t.id, { agent_id: e.target.value });
                          if (t.status === "failed") await api.taskRetry(ns, t.id);
                        }, `Given to ${agents.find((a) => a.id === e.target.value)?.name}`)}>
                        {agents.map((a) => <option key={a.id} value={a.id}>{a.name}</option>)}
                      </select>
                    )}
                    <span className="faint small">{t.seconds ? `${Math.max(1, Math.round(t.seconds / 60))} min` : ""}{t.cost_usd ? ` · $${t.cost_usd.toFixed(2)}` : ""}</span>
                  </div>
                </div>
              )}
            </li>
          ))}
        </ol>
        {running && (
          <div className="plan-steer">
            <input className="input" value={note} onChange={(e) => setNote(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter") steer(); }}
              placeholder="Change something while it runs, like “use Postgres, not SQLite”" aria-label="New instructions for the running and waiting steps" />
            <button className="btn sm" disabled={!note.trim()} onClick={steer}>Send to steps</button>
            <button className="btn ghost sm" title="Cancel every step that hasn't finished"
              onClick={() => { if (confirm("Stop this plan? Steps that haven't finished are cancelled.")) act(() => api.planStop(ns, plan.id), "Plan stopped"); }}>
              <Square size={11} /> Stop plan
            </button>
          </div>
        )}
        </>
      )}
    </div>
  );
}

/** kalypso's plans for this chat, live: each step, who has it, and how it's going (#89). */
export function PlanCards({ ns, since, until, agents }: { ns: string; since: string; until: string; agents: { id: string; name: string }[] }) {
  const [plans, setPlans] = useState<Plan[]>([]);
  const nameOf = (t: Task) => agents.find((a) => a.id === t.agent_id)?.name ?? "";
  const load = useCallback(() => {
    if (!isLive()) return;
    api.planList(ns, since, until).then(setPlans).catch(() => {});
  }, [ns, since, until]);

  useEffect(() => {
    load();
    let off: (() => void) | undefined;
    onTaskChanged((changed) => { if (changed === ns) load(); }).then((u) => { off = u; });
    return () => off?.();
  }, [load, ns]);
  // Time and cost tick while something is working.
  const busy = plans.some((p) => p.tasks.some((t) => t.status === "running"));
  useEffect(() => {
    if (!busy) return;
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
  }, [busy, load]);

  if (!plans.length) return null;
  const working = plans.flatMap((p) => p.tasks.filter((t) => t.status === "running"));
  return (
    <div className="plans" aria-label="kalypso's plans">
      {working.length > 0 && (
        <div className="plans-live" role="status">
          <span className="plans-live-dot" aria-hidden="true" />
          Working now: {[...new Set(working.map(nameOf).filter(Boolean))].join(", ")}
        </div>
      )}
      {plans.map((p) => <PlanCard key={p.id} ns={ns} plan={p} onChange={load} nameOf={nameOf} agents={agents} />)}
    </div>
  );
}
