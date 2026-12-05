-- Steering (#90): extra instructions sent to a running task. Each one is its own turn for the
-- agent, so the task is finished only when every one of them has been answered.
ALTER TABLE tasks ADD COLUMN steers INTEGER NOT NULL DEFAULT 0;
