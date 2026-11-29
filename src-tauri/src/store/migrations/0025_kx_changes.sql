-- What kalypso changed with kx (#146), and the steps that undo each change (JSON; NULL when it
-- can't be undone, with why_not saying why). Ask shows them as cards with Undo.
CREATE TABLE kx_changes (
  id         TEXT PRIMARY KEY,
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  action     TEXT NOT NULL,
  summary    TEXT NOT NULL,
  undo       TEXT,
  why_not    TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  undone_at  TEXT
);
CREATE INDEX kx_changes_ns ON kx_changes (ns, created_at);
