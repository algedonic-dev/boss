-- Operating-rule version envelopes (design e41d96c6 D1, backlog 269ef05b).
-- The publish path must validate values against the reader's typed contract,
-- retire the previous version and stage the audit event in one transaction.
-- This migration has no seed rows and grants no publish authority.
CREATE TABLE IF NOT EXISTS operating_rules (
    name          TEXT NOT NULL CHECK (name ~ '[^[:space:]]'),
    version       INT NOT NULL CHECK (version > 0),
    status        TEXT NOT NULL CHECK (status IN ('draft', 'active', 'retired')),
    reader        TEXT NOT NULL CHECK (reader ~ '[^[:space:]]'),
    kind          TEXT NOT NULL CHECK (kind ~ '[^[:space:]]'),
    owner_station TEXT NOT NULL CHECK (owner_station ~ '[^[:space:]]'),
    value         JSONB NOT NULL CHECK (jsonb_typeof(value) = 'object'),
    why           TEXT NOT NULL CHECK (why ~ '[^[:space:]]'),
    PRIMARY KEY (name, version)
);

CREATE UNIQUE INDEX IF NOT EXISTS operating_rules_one_active_per_name
    ON operating_rules (name) WHERE status = 'active';
