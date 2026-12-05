-- Chats on the Ask page (#88). A chat is a stretch of the master agent's transcript: it begins
-- at `since` (UTC "YYYY-MM-DD HH:MM:SS", as events are stamped; '' is the very start) and runs
-- until the next chat begins. Before this table, chats were kept in the browser's storage.
CREATE TABLE chats (
  id         TEXT PRIMARY KEY,
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  title      TEXT NOT NULL DEFAULT '',
  since      TEXT NOT NULL DEFAULT '',
  archived   INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX chats_ns ON chats (ns, since);
