-- Provider profiles (#138): output tokens spent thinking, for every provider that reports them.
ALTER TABLE usage_events ADD COLUMN reasoning_tokens INTEGER NOT NULL DEFAULT 0;
