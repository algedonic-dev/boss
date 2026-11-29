-- Design 77e36e73 requires an exact tenant source commit for three-way
-- export reconciliation. Historic stamps and image-sourced publishes
-- can lack the provenance, so the column is nullable and has no default.
ALTER TABLE tenant_publishes ADD COLUMN IF NOT EXISTS tenant_sha TEXT;

UPDATE event_kinds
SET description = 'A tenant directory was published and stamped. Payload is the stamp row: tenant_id, published_at, published_by, boss_commit (the publishing binary build), took, writes, and optional tenant_sha (the exact tenant source commit), with the credited actor as _actor.'
WHERE kind_pattern = 'tenant.published';
