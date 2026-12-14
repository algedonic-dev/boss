-- Design ac03ddee D9 (aae79d4d). Station versions may name a protected
-- destination. Legacy rows stay unclassified.
ALTER TABLE stations
    ADD COLUMN IF NOT EXISTS trust_boundary JSONB
    CHECK (jsonb_typeof(trust_boundary) = 'string');
