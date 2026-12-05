-- Monitoring (#21): one value per namespace, metric and minute (unix time / 60, UTC).
-- Counters (requests, tokens, runs) hold the minute's total; gauges (agents running, CPU,
-- memory) hold the last sample taken in that minute. Kept 30 days (store::data::prune).
CREATE TABLE metrics (
  ns     TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  key    TEXT NOT NULL,
  minute INTEGER NOT NULL,
  value  REAL NOT NULL,
  PRIMARY KEY (ns, key, minute)
) WITHOUT ROWID;
CREATE INDEX metrics_minute ON metrics (minute);
