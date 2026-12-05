import { useEffect, useState } from "react";
import { api, isLive, onChangesSynced } from "./backend";
import type { Changes as ChangesRecord } from "./bindings/Changes";
import type { Commit, PullRequest, Repo } from "./types";

/** A commit's UTC timestamp as days ago (0 = today) and a local "HH:MM". */
function when(ts: string): { day: number; at: string } {
  const d = new Date(ts);
  const today = new Date();
  today.setHours(0, 0, 0, 0);
  const that = new Date(d);
  that.setHours(0, 0, 0, 0);
  return { day: Math.round((today.getTime() - that.getTime()) / 86400000), at: d.toTimeString().slice(0, 5) };
}

const ago = (ts: string) => {
  const m = Math.max(0, Math.round((Date.now() - new Date(ts).getTime()) / 60000));
  return m < 60 ? `${m}m` : m < 1440 ? `${Math.round(m / 60)}h` : `${Math.round(m / 1440)}d`;
};

/** The core's Changes (#29) in the shapes the Changes page and the graph already use. */
export function toView(c: ChangesRecord) {
  const repos: Repo[] = c.repos.map((r) => ({ id: r.repo, ns: "", name: r.repo, host: r.provider === "gitlab" ? "gitlab" : "github", defaultBranch: r.default_branch ?? "" }));
  const commits: Commit[] = c.commits.map((x) => ({
    sha: x.sha, repoId: x.repo, message: x.title, author: x.agent ?? x.author, isAgent: !!x.agent, branch: x.branch,
    additions: x.additions ?? 0, deletions: x.deletions ?? 0, ...when(x.ts), diff: "",
  }));
  const pullRequests: PullRequest[] = c.pulls.filter((p) => p.state === "open").map((p) => ({
    id: `${p.repo}#${p.number}`, repoId: p.repo, number: p.number, title: p.title, author: p.agent ?? p.author, isAgent: !!p.agent,
    ci: p.ci as PullRequest["ci"], review: p.review as PullRequest["review"], updated: ago(p.updated_at),
  }));
  return { repos, commits, pullRequests, contributions: c.contributions, followed: c.repos };
}

/** The namespace's Changes from the core, refreshed after every sync. Null in the browser preview. */
export function useChanges(ns: string) {
  const [data, setData] = useState<ChangesRecord | null>(null);
  const reload = () => { if (isLive()) api.changesOverview(ns, 14).then(setData).catch(() => {}); };
  useEffect(() => {
    if (!isLive()) return;
    setData(null);
    reload();
    const off = onChangesSynced((n) => { if (n === ns) reload(); });
    return () => { void off.then((f) => f()); };
  }, [ns]);
  return { data, view: data ? toView(data) : null, reload, setData };
}
