-- Memory for every agent (#129): scopes, a one-line abstract for the index agents get at start,
-- and a full-text index (FTS5, BM25) behind recall. Earlier memories were the master agent's and
-- shared across its chats: they become namespace memories.
ALTER TABLE memories ADD COLUMN scope TEXT NOT NULL DEFAULT 'namespace' CHECK (scope IN ('namespace', 'agent'));
ALTER TABLE memories ADD COLUMN agent_id TEXT REFERENCES agents(id) ON DELETE CASCADE;
ALTER TABLE memories ADD COLUMN abstract TEXT NOT NULL DEFAULT '';
ALTER TABLE memories ADD COLUMN updated_at TEXT;
ALTER TABLE memories ADD COLUMN recalled INTEGER NOT NULL DEFAULT 0;
UPDATE memories SET updated_at = created_at;
CREATE INDEX memories_scope ON memories (ns, scope, agent_id);

CREATE VIRTUAL TABLE memories_fts USING fts5(text, abstract, content='memories', content_rowid='rowid', tokenize='porter unicode61');
CREATE TRIGGER memories_ai AFTER INSERT ON memories BEGIN
  INSERT INTO memories_fts (rowid, text, abstract) VALUES (new.rowid, new.text, new.abstract);
END;
CREATE TRIGGER memories_ad AFTER DELETE ON memories BEGIN
  INSERT INTO memories_fts (memories_fts, rowid, text, abstract) VALUES ('delete', old.rowid, old.text, old.abstract);
END;
CREATE TRIGGER memories_au AFTER UPDATE OF text, abstract ON memories BEGIN
  INSERT INTO memories_fts (memories_fts, rowid, text, abstract) VALUES ('delete', old.rowid, old.text, old.abstract);
  INSERT INTO memories_fts (rowid, text, abstract) VALUES (new.rowid, new.text, new.abstract);
END;
INSERT INTO memories_fts (memories_fts) VALUES ('rebuild');
