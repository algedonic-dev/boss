-- 20261206024444-priority-bands-are-a-published-registry.sql — the
-- priority band registry's published record (backlog 9ca42fe5, design
-- 67f17da0 D2; car 2a, 2026-12-06).
--
-- Priority is a number 0..1000 and its words are BANDS over it, one
-- file per band under infra/platform/priority-bands/ (car 1). D2 has
-- the files "published insert-if-missing by (name, version) into a
-- priority_bands table by the same seed binary and --seed-path the
-- stations use", and car 1 left the table owed. This is the table; the
-- rows are NOT inserted here — boss-platform-workflow-seed publishes
-- the directory at every start (boss_jobs::priority_bands), and
-- migrations-declare-schema-only refuses a migration that inserts one.
--
-- One row per (name, version); at most one ACTIVE row per name. The
-- columns are the band file's keys, `migrates_from` as the object the
-- file's table becomes. Nothing reads this table yet: every binary
-- answers from the directory it compiled in (boss_core::priority), and
-- the table is the audited record of which band versions went live,
-- each publish a `jobs.priority_band.published` fact. Reading it at
-- service start (D3) is car 2b's.

CREATE TABLE IF NOT EXISTS priority_bands (
    name    TEXT NOT NULL,
    version INT  NOT NULL CHECK (version >= 1),
    status  TEXT NOT NULL CHECK (status IN ('draft', 'active', 'retired')),
    label   TEXT NOT NULL,
    floor   INT  NOT NULL CHECK (floor BETWEEN 0 AND 1000),
    "default" INT NOT NULL CHECK ("default" BETWEEN 0 AND 1000),
    meaning TEXT NOT NULL,
    outranks_standard    BOOLEAN NOT NULL,
    triggers_escalation  BOOLEAN NOT NULL,
    first_dispatch_guard BOOLEAN NOT NULL,
    migrates_from JSONB NOT NULL DEFAULT '{}'::jsonb
        CHECK (jsonb_typeof(migrates_from) = 'object'),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (name, version)
);

CREATE UNIQUE INDEX IF NOT EXISTS priority_bands_one_active_per_name
    ON priority_bands (name) WHERE status = 'active';

-- The fact each publish records, declared here so it never rides inside
-- a passing audit-integrity run unread (emitted-kinds-are-declared.sh).

INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.priority_band.published', 'jobs', 'A priority band version went live in priority_bands: any prior active row of the name retired and the declared version inserted active, in one transaction — the platform bundle seed publishing infra/platform/priority-bands/ (design 67f17da0 D2). Payload is the row written (PriorityBandSpec) with the actor as _actor', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
