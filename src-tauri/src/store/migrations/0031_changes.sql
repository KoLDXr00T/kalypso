-- Changes (#29): repositories a namespace follows besides those its agents are linked to,
-- and what was last read from GitHub for them. Rows belong to the namespace, so two
-- namespaces following one repository never see each other's sync.
CREATE TABLE ns_repos (
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  repo       TEXT NOT NULL,
  account_id TEXT NOT NULL REFERENCES github_accounts(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (ns, repo)
);

CREATE TABLE git_sync (
  ns             TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  repo           TEXT NOT NULL,
  default_branch TEXT,
  synced_at      TEXT,
  error          TEXT,
  PRIMARY KEY (ns, repo)
);

-- `agent` is set only from a KALYPSO-Agent trailer (`via` = 'trailer') or an agent/<name>/
-- branch the commit is only on (`via` = 'branch'); everything else is a person's.
CREATE TABLE git_commits (
  ns        TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  repo      TEXT NOT NULL,
  sha       TEXT NOT NULL,
  message   TEXT NOT NULL,
  author    TEXT NOT NULL,
  agent     TEXT,
  via       TEXT CHECK (via IN ('trailer', 'branch')),
  branch    TEXT NOT NULL,
  ts        TEXT NOT NULL,
  additions INTEGER,
  deletions INTEGER,
  html_url  TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (ns, repo, sha)
);
CREATE INDEX git_commits_ns_ts ON git_commits (ns, ts);

CREATE TABLE git_pulls (
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  repo       TEXT NOT NULL,
  number     INTEGER NOT NULL,
  title      TEXT NOT NULL,
  author     TEXT NOT NULL,
  agent      TEXT,
  branch     TEXT NOT NULL,
  head_sha   TEXT NOT NULL,
  state      TEXT NOT NULL DEFAULT 'open' CHECK (state IN ('open', 'closed', 'merged')),
  draft      INTEGER NOT NULL DEFAULT 0,
  ci         TEXT NOT NULL DEFAULT 'none' CHECK (ci IN ('passing', 'failing', 'pending', 'none')),
  review     TEXT NOT NULL DEFAULT 'waiting' CHECK (review IN ('approved', 'changes', 'waiting')),
  html_url   TEXT NOT NULL DEFAULT '',
  updated_at TEXT NOT NULL,
  PRIMARY KEY (ns, repo, number)
);
