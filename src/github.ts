// Finding skills in public GitHub repositories, for the Add from GitHub flow.
// Unauthenticated GitHub API: 60 requests an hour per IP, plenty for browsing.

export interface RepoRef {
  owner: string;
  repo: string;
  /** Folder inside the repo to look in, without leading or trailing slashes. */
  path: string;
  ref?: string;
}

export interface FoundSkill {
  /** Folder holding SKILL.md, "" for the repo root. */
  path: string;
  name: string;
  description: string;
  /** The SKILL.md itself. */
  content: string;
  /** Other files in its folder. Agents get the SKILL.md only. */
  others: number;
}

/** Where KALYPSO's own skills live. */
export const OFFICIAL: RepoRef = { owner: "kalyppso", repo: "skills", path: "skills", ref: "main" };

/** What an installed skill records: `owner/repo/folder@commit`. */
export const sourceOf = (f: SkillLookup, s: FoundSkill) => `${f.owner}/${f.repo}${s.path ? `/${s.path}` : ""}@${f.sha}`;

/** The repository and folder a recorded source came from, or null for a file or a pasted skill. */
export function parseSource(source: string): (RepoRef & { sha: string }) | null {
  const m = /^([^@\s]+)@([0-9a-f]{40})$/.exec(source);
  const ref = m && parseRepo(m[1]);
  return ref ? { owner: ref.owner, repo: ref.repo, path: ref.path, sha: m[2] } : null;
}

/** A name agents can use: lowercase letters, digits and dashes. */
export const skillSlug = (name: string) => name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 64);

/** The newest version of one skill at its source, or null if it isn't there any more. */
export async function latestSkill(from: RepoRef): Promise<{ found: SkillLookup; skill: FoundSkill } | null> {
  const official = from.owner === OFFICIAL.owner && from.repo === OFFICIAL.repo;
  const found = await lookupSkills({ ...from, ref: official ? OFFICIAL.ref : undefined });
  const skill = found.skills.find((s) => s.path === from.path);
  const problem = found.skipped.find((s) => s.path === from.path)?.problem;
  if (!skill && problem) throw new Error(problem);
  return skill ? { found, skill } : null;
}

export interface DiffLine {
  kind: "same" | "add" | "del";
  text: string;
}

/** A line diff (longest common subsequence). When too much changed to compare, all old lines are
 *  shown as removed and all new ones as added. */
export function diffLines(before: string, after: string): DiffLine[] {
  const a = before.replace(/\r\n/g, "\n").split("\n");
  const b = after.replace(/\r\n/g, "\n").split("\n");
  // Only what is between the common start and end needs comparing.
  let start = 0;
  while (start < a.length && start < b.length && a[start] === b[start]) start++;
  let end = 0;
  while (end < a.length - start && end < b.length - start && a[a.length - 1 - end] === b[b.length - 1 - end]) end++;
  const x = a.slice(start, a.length - end);
  const y = b.slice(start, b.length - end);
  if (x.length * y.length > MAX_DIFF) {
    const all = (kind: DiffLine["kind"], lines: string[]) => lines.map((text): DiffLine => ({ kind, text }));
    return [...all("same", a.slice(0, start)), ...all("del", x), ...all("add", y), ...all("same", a.slice(a.length - end))];
  }
  const lcs = Array.from({ length: x.length + 1 }, () => new Uint32Array(y.length + 1));
  for (let i = x.length - 1; i >= 0; i--) for (let j = y.length - 1; j >= 0; j--) lcs[i][j] = x[i] === y[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
  const out: DiffLine[] = a.slice(0, start).map((text) => ({ kind: "same", text }));
  for (let i = 0, j = 0; i < x.length || j < y.length; ) {
    if (i < x.length && j < y.length && x[i] === y[j]) { out.push({ kind: "same", text: x[i++] }); j++; }
    else if (i < x.length && (j >= y.length || lcs[i + 1][j] >= lcs[i][j + 1])) out.push({ kind: "del", text: x[i++] });
    else out.push({ kind: "add", text: y[j++] });
  }
  return [...out, ...a.slice(a.length - end).map((text): DiffLine => ({ kind: "same", text }))];
}

export interface SkillLookup {
  owner: string;
  repo: string;
  /** Tag or branch the skills were read from. */
  ref: string;
  /** Exact commit, so an install never changes under you. */
  sha: string;
  skills: FoundSkill[];
  /** SKILL.md files that couldn't be read (too big, or GitHub refused), with why. */
  skipped: { path: string; problem: string }[];
}

/** The largest SKILL.md the core takes (src-tauri/src/skills.rs). */
const MAX_SKILL = 100 * 1024;
/** Lines compared against lines before a diff gives up on finding what moved. */
const MAX_DIFF = 4_000_000;

const NAME = /^[A-Za-z0-9_.-]+$/;

/** `owner/repo`, `owner/repo/sub/folder`, or a github.com URL (tree or blob links included). */
export function parseRepo(input: string, ref?: string): RepoRef | null {
  let s = input.trim().replace(/\.git$/, "").replace(/\/+$/, "");
  s = s.replace(/^(https?:\/\/)?(www\.)?github\.com\//i, "");
  const parts = s.split("/").filter(Boolean);
  if (parts.length < 2 || !NAME.test(parts[0]) || !NAME.test(parts[1])) return null;
  const [owner, repo, ...rest] = parts;
  let path = rest;
  let linkRef: string | undefined;
  // github.com/o/r/tree/<ref>/<path> or /blob/<ref>/<path>/SKILL.md
  if ((rest[0] === "tree" || rest[0] === "blob") && rest.length >= 2) {
    linkRef = rest[1];
    path = rest.slice(2);
    if (path[path.length - 1]?.toLowerCase() === "skill.md") path = path.slice(0, -1);
  }
  return { owner, repo, path: path.join("/"), ref: ref?.trim() || linkRef };
}

async function api<T>(url: string): Promise<T> {
  const res = await fetch(`https://api.github.com${url}`, { headers: { Accept: "application/vnd.github+json" } });
  if (res.status === 404) throw new Error("Not found. Check the name, or the repository may be private.");
  if (res.status === 403 || res.status === 429) throw new Error("GitHub's rate limit was hit. Try again in a few minutes.");
  if (!res.ok) throw new Error(`GitHub answered ${res.status}.`);
  return res.json() as Promise<T>;
}

/** The `name` and `description` from SKILL.md's front matter, falling back to its first heading and paragraph. */
export function readSkillMd(text: string, fallbackName: string): { name: string; description: string } {
  const fm = /^---\s*\n([\s\S]*?)\n---/.exec(text);
  const field = (k: string) => {
    if (!fm) return "";
    const lines = fm[1].split("\n");
    const i = lines.findIndex((l) => new RegExp(`^${k}:`).test(l));
    if (i < 0) return "";
    const first = lines[i].slice(k.length + 1).trim();
    // YAML block scalars (">", "|", ">-") and plain values wrapped onto indented lines.
    const more: string[] = [];
    for (const l of lines.slice(i + 1)) {
      if (!/^\s+\S/.test(l)) break;
      more.push(l.trim());
    }
    const value = /^[>|][-+]?$/.test(first) ? more.join(" ") : [first, ...more].join(" ");
    return value.trim().replace(/^["']|["']$/g, "");
  };
  const body = fm ? text.slice(fm[0].length) : text;
  const heading = /^#\s+(.+)$/m.exec(body)?.[1]?.trim();
  const para = body.split(/\n\s*\n/).map((p) => p.trim()).find((p) => p && !p.startsWith("#"));
  return { name: field("name") || heading || fallbackName, description: field("description") || para?.slice(0, 200) || "" };
}

/** Every SKILL.md under `ref.path`, read at one pinned commit. */
export async function lookupSkills(ref: RepoRef): Promise<SkillLookup> {
  const repo = await api<{ default_branch: string }>(`/repos/${ref.owner}/${ref.repo}`);
  let use = ref.ref;
  if (!use) {
    // Latest release when there is one, otherwise the default branch.
    use = await api<{ tag_name: string }>(`/repos/${ref.owner}/${ref.repo}/releases/latest`).then((r) => r.tag_name).catch(() => repo.default_branch);
  }
  const commit = await api<{ sha: string }>(`/repos/${ref.owner}/${ref.repo}/commits/${encodeURIComponent(use)}`);
  const tree = await api<{ tree: { path: string; type: string; size?: number }[]; truncated: boolean }>(
    `/repos/${ref.owner}/${ref.repo}/git/trees/${commit.sha}?recursive=1`,
  );
  const prefix = ref.path ? `${ref.path}/` : "";
  const files = tree.tree
    .filter((t) => t.type === "blob" && /(^|\/)SKILL\.md$/i.test(t.path) && (t.path.startsWith(prefix) || !prefix))
    .slice(0, 50);
  // One unreadable SKILL.md is skipped with its reason; the rest of the repo still works.
  const read = await Promise.all(
    files.map(async (f): Promise<FoundSkill | { path: string; problem: string }> => {
      const dir = f.path.includes("/") ? f.path.slice(0, f.path.lastIndexOf("/")) : "";
      if ((f.size ?? 0) > MAX_SKILL) return { path: dir, problem: `${f.path} is larger than ${MAX_SKILL / 1024} KB, the most a skill can be.` };
      const raw = await fetch(`https://raw.githubusercontent.com/${ref.owner}/${ref.repo}/${commit.sha}/${f.path}`).catch(() => null);
      if (!raw?.ok) return { path: dir, problem: `GitHub answered ${raw?.status ?? "nothing"} for ${f.path}.` };
      const content = await raw.text();
      const others = tree.tree.filter((t) => t.type === "blob" && t.path !== f.path && dir && t.path.startsWith(`${dir}/`)).length;
      return { path: dir, content, others, ...readSkillMd(content, dir.split("/").pop() || ref.repo) };
    }),
  );
  const skills = read.filter((r): r is FoundSkill => !("problem" in r)).sort((a, b) => a.path.localeCompare(b.path));
  const skipped = read.filter((r): r is { path: string; problem: string } => "problem" in r);
  return { owner: ref.owner, repo: ref.repo, ref: use, sha: commit.sha, skills, skipped };
}
