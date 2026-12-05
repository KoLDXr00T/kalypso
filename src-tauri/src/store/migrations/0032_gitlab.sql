-- GitLab accounts (#29), on gitlab.com or a self-hosted instance, connected with a personal
-- access token (read_api is enough to follow repositories). Like GitHub accounts they belong
-- to the user, their tokens are sealed with the master key, and each namespace chooses
-- which accounts it may use.
CREATE TABLE gitlab_accounts (
  id            TEXT PRIMARY KEY,
  label         TEXT NOT NULL,
  -- The instance's address, e.g. https://gitlab.com, without a trailing slash.
  host          TEXT NOT NULL,
  login         TEXT NOT NULL,
  avatar_url    TEXT,
  token         BLOB NOT NULL,
  token_nonce   BLOB NOT NULL,
  scopes        TEXT NOT NULL DEFAULT '',
  status        TEXT NOT NULL DEFAULT 'ok' CHECK (status IN ('ok', 'reconnect')),
  status_reason TEXT,
  checked_at    TEXT,
  created_at    TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE ns_gitlab_accounts (
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  account_id TEXT NOT NULL REFERENCES gitlab_accounts(id) ON DELETE CASCADE,
  PRIMARY KEY (ns, account_id)
);

-- GitLab projects a namespace follows on the Changes page. `repo` is the instance's host and
-- the project's path (gitlab.com/group/sub/project), so it never collides with a GitHub
-- owner/name in git_commits, git_pulls and git_sync.
CREATE TABLE ns_gitlab_repos (
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  repo       TEXT NOT NULL,
  account_id TEXT NOT NULL REFERENCES gitlab_accounts(id) ON DELETE CASCADE,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (ns, repo)
);
