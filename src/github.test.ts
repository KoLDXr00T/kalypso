import { describe, expect, it } from "vitest";
import { diffLines, parseSource, skillSlug, sourceOf, type SkillLookup } from "./github";

describe("skills from GitHub", () => {
  it("records a source it can read back", () => {
    const sha = "a".repeat(40);
    const found: SkillLookup = { owner: "kalyppso", repo: "skills", ref: "main", sha, skills: [], skipped: [] };
    const skill = { path: "skills/release-notes", name: "release-notes", description: "", content: "", others: 0 };
    const source = sourceOf(found, skill);
    expect(source).toBe(`kalyppso/skills/skills/release-notes@${sha}`);
    expect(parseSource(source)).toEqual({ owner: "kalyppso", repo: "skills", path: "skills/release-notes", sha });
    expect(parseSource(sourceOf(found, { ...skill, path: "" }))?.path).toBe("");
    for (const other of ["", "SKILL.md", "kalyppso/skills", "kalyppso/skills@main"]) expect(parseSource(other)).toBeNull();
  });

  it("names skills the way the core accepts", () => {
    expect(skillSlug("My Great Skill!")).toBe("my-great-skill");
  });

  it("diffs lines", () => {
    const show = (a: string, b: string) => diffLines(a, b).map((l) => ({ same: " ", add: "+", del: "-" })[l.kind] + l.text).join("|");
    expect(show("a\nb\nc", "a\nx\nc\nd")).toBe(" a|-b|+x| c|+d");
    expect(show("a\r\nb", "a\nb")).toBe(" a| b");
    expect(show("a\na", "a")).toBe(" a|-a");
    const long = (c: string) => Array.from({ length: 5000 }, (_, i) => c + i).join("\n");
    expect(diffLines(long("a"), long("b")).map((l) => l.kind).filter((k, i, all) => k !== all[i - 1])).toEqual(["del", "add"]);
  });
});
