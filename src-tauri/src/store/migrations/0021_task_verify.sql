-- Task checks (#162): a command run in the agent's sandbox before a task counts as done.
-- '' keeps the old behaviour: the agent's answer moves the task to review.
ALTER TABLE tasks ADD COLUMN verify TEXT NOT NULL DEFAULT '';
