-- Provider profiles (#138): a namespace can refuse models with no known price while a budget is set,
-- so a cap can't be bypassed by a model it can't count.
ALTER TABLE budgets ADD COLUMN block_unpriced INTEGER NOT NULL DEFAULT 0;
