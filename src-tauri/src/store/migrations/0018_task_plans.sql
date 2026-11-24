-- kalypso's plans (#89): delegated work as Board tasks, grouped into a plan, with dependencies
-- the Board enforces and a retry allowance for kalypso's own tasks.
CREATE TABLE task_plans (
  id         TEXT PRIMARY KEY,
  ns         TEXT NOT NULL REFERENCES namespaces(id) ON DELETE CASCADE,
  title      TEXT NOT NULL,
  created_by TEXT NOT NULL DEFAULT 'kalypso',
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX task_plans_ns ON task_plans (ns, created_at);

-- Which plan a task belongs to ('' for tasks made on the Board).
ALTER TABLE tasks ADD COLUMN plan_id TEXT NOT NULL DEFAULT '';
-- Comma-separated ids of tasks that must be done before this one starts.
ALTER TABLE tasks ADD COLUMN depends_on TEXT NOT NULL DEFAULT '';
-- 'user' (made on the Board, reviewed by a person) or 'kalypso' (delegated, done when answered).
ALTER TABLE tasks ADD COLUMN created_by TEXT NOT NULL DEFAULT 'user';
-- How many attempts a failure may use before it stays failed.
ALTER TABLE tasks ADD COLUMN max_attempts INTEGER NOT NULL DEFAULT 1;
CREATE INDEX tasks_plan ON tasks (plan_id);
