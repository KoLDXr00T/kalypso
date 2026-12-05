import { describe, expect, it } from "vitest";
import { toView } from "./changesData";

describe("Changes from the core", () => {
  it("become the page's commits and open pull requests, agents marked by the core", () => {
    const now = new Date().toISOString();
    const v = toView({
      repos: [{ repo: "acme/web", account_id: "a1", source: "agent", provider: "github", default_branch: "main", synced_at: now, error: null }],
      commits: [
        { repo: "acme/web", sha: "abc1234def", title: "Retry webhooks", author: "kalypso-bot", agent: "scout", via: "trailer", branch: "main", ts: now, additions: 4, deletions: 1, html_url: "" },
        { repo: "acme/web", sha: "fff0000", title: "Fix the README", author: "ana", agent: null, via: null, branch: "main", ts: now, additions: null, deletions: null, html_url: "" },
      ],
      pulls: [
        { repo: "acme/web", number: 7, title: "Rate limiting", author: "kalypso-bot", agent: "coder", branch: "agent/coder/x", state: "open", draft: false, ci: "failing", review: "waiting", html_url: "", updated_at: now },
        { repo: "acme/web", number: 6, title: "Old", author: "ana", agent: null, branch: "fix", state: "merged", draft: false, ci: "none", review: "waiting", html_url: "", updated_at: now },
      ],
      contributions: [],
    });
    expect(v.repos[0]).toMatchObject({ id: "acme/web", host: "github", defaultBranch: "main" });
    expect(v.commits.map((c) => [c.author, c.isAgent, c.day])).toEqual([["scout", true, 0], ["ana", false, 0]]);
    expect(v.commits[1].additions).toBe(0);
    expect(v.pullRequests).toHaveLength(1);
    expect(v.pullRequests[0]).toMatchObject({ author: "coder", isAgent: true, ci: "failing" });
  });
});
