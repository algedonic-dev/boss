-- Preserve the launcher budgets on each published station version (b1559f5f).
ALTER TABLE stations
    ADD COLUMN IF NOT EXISTS host_budgets JSONB NOT NULL DEFAULT '{}'::jsonb
    CHECK (jsonb_typeof(host_budgets) = 'object');
