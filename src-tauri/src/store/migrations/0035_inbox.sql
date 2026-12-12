-- Inbox (#104): what needs the user, kept across restarts, and where else it is sent.
CREATE TABLE notifications (
  id       INTEGER PRIMARY KEY AUTOINCREMENT,
  ns       TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  ts       TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  -- "approval", "budget", "agent_failed", "agent_done" or "engine"
  kind     TEXT NOT NULL,
  title    TEXT NOT NULL,
  body     TEXT NOT NULL,
  agent_id TEXT,
  -- The approval it is about, while that is still waiting.
  approval TEXT,
  read_at  TEXT
);
CREATE INDEX notifications_ns ON notifications (ns, id);

CREATE TABLE notify_channels (
  id         TEXT PRIMARY KEY,
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  name       TEXT NOT NULL,
  -- "slack", "discord", "teams", "ntfy" or "webhook"; its address is a secret in the vault.
  kind       TEXT NOT NULL,
  -- JSON list of the notification kinds it gets.
  kinds      TEXT NOT NULL,
  enabled    INTEGER NOT NULL DEFAULT 1,
  last_ok    TEXT,
  last_error TEXT
);
