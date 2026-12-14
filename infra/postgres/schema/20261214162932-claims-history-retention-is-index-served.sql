-- Backlog b8622460: the claims history's retention pass was refused by its
-- own 2 s budget on every attempt (158 refusals in twenty minutes on
-- 2026-12-14), and each refusal rolled back everything the pass had
-- deleted. Measured on a Postgres filled to a live-like size (900,000
-- facts, 450,000 groups, 644,000 rows, 235,000 current entities): the
-- delete on jobs_claim_history_current ran past 45 s, because it asked for
-- each finished job whether a step or station claim still named it, and no
-- index answers that for both kinds. With nothing expired the four deletes
-- still read their whole tables, 3.8 s in all.
--
-- These indexes hold what the reshaped passes ask
-- (crates/core/boss-jobs/src/claims_console/retention.rs): the groups that
-- end at or below the prune watermark, the current entities of one kind
-- older than a floor, and the steps and station claims of one job. The
-- last replaces jobs_claim_history_current_step_jobs, which covered steps
-- alone and which no statement read.
--
-- THE BOOT. Ordinary transactional CREATE INDEX, as every index on these
-- tables has been; never CONCURRENTLY on the boot path (78625ebd). The
-- jobs API is the only writer and reader of this projection, and it is
-- stopped while boss-init migrates (a Recreate rollout). At the size above
-- the three builds took 0.50 s, 0.46 s and 0.28 s.
CREATE INDEX IF NOT EXISTS jobs_claim_history_groups_by_end
    ON jobs_claim_history_groups(generation,hi);
CREATE INDEX IF NOT EXISTS jobs_claim_history_current_by_age
    ON jobs_claim_history_current(generation,kind,at);
CREATE INDEX IF NOT EXISTS jobs_claim_history_current_of_a_job
    ON jobs_claim_history_current(generation,(body->>'job_id')) WHERE kind IN('step','station-claim');
DROP INDEX IF EXISTS jobs_claim_history_current_step_jobs;

-- What retention knows about itself, on the projection's one head row.
-- superseded_at/_seq: the newest row version whose older versions are gone,
-- so a pass walks the versions that crossed the floor since the last one
-- and not every version the projection retains. The rest is the reading
-- GET /api/claims serves: when a pass last left nothing expired, and since
-- when, how often and why passes have been refused.
ALTER TABLE jobs_claim_history_head
    ADD COLUMN IF NOT EXISTS superseded_at timestamptz NOT NULL DEFAULT 'epoch',
    ADD COLUMN IF NOT EXISTS superseded_seq bigint NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS retention_drained_at timestamptz,
    ADD COLUMN IF NOT EXISTS retention_refused_since timestamptz,
    ADD COLUMN IF NOT EXISTS retention_refusals bigint NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS retention_refusal text;
