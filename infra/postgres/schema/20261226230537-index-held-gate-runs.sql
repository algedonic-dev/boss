-- migrate: no-transaction
--
-- The yard reads each page and count of the full held gate-run history.
-- Its prepared list now states this predicate explicitly so generic plans
-- can use the same narrow index. JSON key existence also matches a null value.
-- This index is optional for correctness. Build it after startup and remove
-- any remnant of a cancelled build before a later migration attempt.
SET lock_timeout = '5s';
DROP INDEX CONCURRENTLY IF EXISTS jobs_held_gate_runs;
CREATE INDEX CONCURRENTLY jobs_held_gate_runs
    ON jobs (id)
    WHERE kind = 'gate-run' AND metadata ? 'hold';
RESET lock_timeout;
