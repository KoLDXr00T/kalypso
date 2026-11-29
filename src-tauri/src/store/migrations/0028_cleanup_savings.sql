-- Tool output cleanup (#131): characters the gateway removed from tool results, per namespace,
-- day and rule, for the Spend page. About four characters make a token.
CREATE TABLE cleanup_savings (
  ns    TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  day   TEXT NOT NULL,
  rule  TEXT NOT NULL,
  chars INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (ns, day, rule)
);
