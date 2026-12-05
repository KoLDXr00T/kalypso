-- Links (#23): what lets one agent message another, or a reachability watch on an address
-- elsewhere. The heartbeat writes status, latency and the reason it is down.
CREATE TABLE connections (
  id         TEXT PRIMARY KEY,
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  from_agent TEXT NOT NULL REFERENCES agents(id) ON DELETE CASCADE,
  to_agent   TEXT REFERENCES agents(id) ON DELETE CASCADE,
  remote     TEXT,
  kind       TEXT NOT NULL CHECK (kind IN ('direct', 'tunnel', 'relay')),
  protocol   TEXT NOT NULL CHECK (protocol IN ('a2a', 'mcp', 'http', 'grpc')),
  two_way    INTEGER NOT NULL DEFAULT 1,
  status     TEXT NOT NULL DEFAULT 'unknown' CHECK (status IN ('up', 'down', 'unknown')),
  latency_ms INTEGER,
  reason     TEXT NOT NULL DEFAULT '',
  checked_at TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  CHECK ((to_agent IS NULL) <> (remote IS NULL))
);
CREATE INDEX connections_ns ON connections (ns);
