import { useEffect, useState } from "react";
import { Check, Plus, RefreshCw } from "lucide-react";
import { api, errorMessage } from "../backend";
import type { Skill } from "../bindings/Skill";
import { diffLines, latestSkill, lookupSkills, parseSource, skillSlug, sourceOf, OFFICIAL, type FoundSkill, type SkillLookup } from "../github";
import { useStore, useToast } from "../store";
import { Modal, ModalActions, Skeleton } from "./ui";

/** Save skills found on GitHub in the namespace, pinned to the commit they were read at. */
export async function installSkills(ns: string, found: SkillLookup, chosen: FoundSkill[]) {
  for (const s of chosen) await api.skillSave(ns, { name: skillSlug(s.name), description: s.description, content: s.content, source: sourceOf(found, s), scope: "chosen", agents: [] });
}

/** An installed skill and the version its source has now. */
export interface Update {
  skill: Skill;
  found: SkillLookup;
  next: FoundSkill;
}

const sameText = (a: string, b: string) => a.replace(/\r\n/g, "\n") === b.replace(/\r\n/g, "\n");

/** Ask an installed skill's source for its newest version. Null when it is up to date. */
export async function findUpdate(skill: Skill): Promise<Update | null> {
  const from = parseSource(skill.source);
  if (!from) return null;
  const latest = await latestSkill({ owner: from.owner, repo: from.repo, path: from.path });
  if (!latest) throw new Error(`${skill.name} is no longer in ${from.owner}/${from.repo}. The one you have keeps working.`);
  return sameText(latest.skill.content, skill.content) ? null : { skill, found: latest.found, next: latest.skill };
}

/** KALYPSO's own skills (#159), read from kalyppso/skills when this is opened and never before. */
export function OfficialSkills({ installed, onChanged, onUpdate }: { installed: Skill[]; onChanged: () => void; onUpdate: (u: Update) => void }) {
  const { state } = useStore();
  const toast = useToast();
  const [found, setFound] = useState<SkillLookup | null>(null);
  const [failed, setFailed] = useState("");
  const [adding, setAdding] = useState("");
  const load = () => {
    setFailed("");
    setFound(null);
    lookupSkills(OFFICIAL).then(setFound).catch((e) => setFailed(e instanceof TypeError ? "GitHub can't be reached." : errorMessage(e)));
  };
  useEffect(load, []);
  const add = (s: FoundSkill) => {
    setAdding(s.path);
    installSkills(state.ns, found!, [s])
      .then(() => { toast(`${s.name} added. Give it to agents with Edit, or from their page.`); onChanged(); })
      .catch((e) => toast(errorMessage(e), "err"))
      .finally(() => setAdding(""));
  };

  if (failed) {
    return (
      <div className="no-engine" role="status">
        <div><div>The official skills can't be shown right now.</div><div className="faint small">{failed} The skills you have keep working.</div></div>
        <button className="btn sm" onClick={load}><RefreshCw size={12} /> Try again</button>
      </div>
    );
  }
  if (!found) return <Skeleton rows={3} />;
  return (
    <div className="skill-grid">
      {found.skills.map((s) => {
        const mine = installed.find((k) => { const from = parseSource(k.source); return from?.owner === OFFICIAL.owner && from.repo === OFFICIAL.repo && from.path === s.path; });
        const taken = !mine && installed.some((k) => k.name === skillSlug(s.name));
        return (
          <div key={s.path} className="card">
            <h2 className="clip">{s.name}</h2>
            <p className="dim clamp-3" style={{ margin: "8px 0" }} title={s.description}>{s.description}</p>
            <div className="row small" style={{ gap: 6 }}>
              <span className="faint mono">{found.sha.slice(0, 7)}</span>
              <span className="spacer" />
              {!mine && <button className="btn sm" disabled={taken || !!adding} title={taken ? `You already have a skill called ${s.name}` : undefined} onClick={() => add(s)}><Plus size={12} /> {adding === s.path ? "Adding…" : "Add"}</button>}
              {mine && sameText(mine.content, s.content) && <span className="faint"><Check size={12} /> Added</span>}
              {mine && !sameText(mine.content, s.content) && <button className="btn sm" onClick={() => onUpdate({ skill: mine, found, next: s })}>Update available</button>}
            </div>
          </div>
        );
      })}
    </div>
  );
}

/** What an update changes in the SKILL.md. Nothing changes until it is accepted. */
export function ReviewUpdate({ update: { skill, found, next }, onClose, onSaved }: { update: Update; onClose: () => void; onSaved: () => void }) {
  const { state } = useStore();
  const toast = useToast();
  const [saving, setSaving] = useState(false);
  const accept = () => {
    setSaving(true);
    // Its name, and who has it, stay as they are.
    api.skillSave(state.ns, { id: skill.id, name: skill.name, description: next.description || skill.description, content: next.content, source: sourceOf(found, next), scope: skill.scope, agents: skill.agents, enabled: skill.enabled })
      .then(() => { toast(`${skill.name} updated. Agents get it when they next start.`); onSaved(); onClose(); })
      .catch((e) => toast(errorMessage(e), "err"))
      .finally(() => setSaving(false));
  };
  return (
    <Modal title={`Update ${skill.name}`} subtitle={`${found.owner}/${found.repo} at ${found.sha.slice(0, 7)}. Any edits you made to it are replaced.`} onClose={onClose} wide>
      <pre className="skill-md" aria-label="Changes to SKILL.md">
        {diffLines(skill.content, next.content).map((l, i) => <div key={i} className={`diff-${l.kind}`}>{l.kind === "add" ? "+ " : l.kind === "del" ? "- " : "  "}{l.text}</div>)}
      </pre>
      <ModalActions onCancel={onClose} onConfirm={accept} confirm={saving ? "Updating…" : "Update"} />
    </Modal>
  );
}
