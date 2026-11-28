-- Agent sessions (#128): the conversation belongs to KALYPSO, not to the sandbox it ran in.
-- Messages are provider-neutral; each runner adapts them on the way in and out. Sessions go
-- with their agent and are never pruned by transcript retention (#130).
CREATE TABLE agent_sessions (
  id             TEXT PRIMARY KEY,
  agent_id       TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  ns             TEXT NOT NULL,
  -- The session this one was continued from (another agent's, for a hand-off).
  parent_id      TEXT REFERENCES agent_sessions(id) ON DELETE SET NULL,
  -- The runtime's own session id (the Claude SDK's), a cache valid only for that runtime.
  native_runtime TEXT NOT NULL DEFAULT '',
  native_id      TEXT NOT NULL DEFAULT '',
  -- The last model that wrote to it, and how full its context was at the last turn.
  model          TEXT NOT NULL DEFAULT '',
  context_tokens INTEGER NOT NULL DEFAULT 0,
  context_window INTEGER NOT NULL DEFAULT 0,
  created_at     TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  updated_at     TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  -- NULL while it is the agent's current session.
  closed_at      TEXT
);
CREATE INDEX agent_sessions_agent ON agent_sessions (agent_id, created_at);

-- role 'checkpoint' is a compaction summary (#127): it stands for every message up to `covers`.
CREATE TABLE agent_messages (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id    TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
  seq           INTEGER NOT NULL,
  role          TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'tool', 'checkpoint')),
  text          TEXT NOT NULL DEFAULT '',
  -- assistant: [{"id", "name", "input"}]
  tool_calls    TEXT,
  -- tool: the call it answers, and the tool's name
  tool_call_id  TEXT,
  name          TEXT,
  is_error      INTEGER NOT NULL DEFAULT 0,
  covers        INTEGER,
  model         TEXT NOT NULL DEFAULT '',
  input_tokens  INTEGER NOT NULL DEFAULT 0,
  output_tokens INTEGER NOT NULL DEFAULT 0,
  ts            TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  UNIQUE (session_id, seq)
);
