-- migrate: no-transaction
--
-- GET /api/yard/rule-firings asks for the packets that carry a dead
-- letter (backlog aad6c5db). With no index the page and its count each
-- unpacked the metadata of every packet ever filed: 1.5 s and 1.4 s on
-- 2026-12-28, to find 260. The list now states the condition as written
-- here, so generic plans can use it too, as with jobs_held_gate_runs.
-- This index is optional for correctness. Build it after startup and remove
-- any remnant of a cancelled build before a later migration attempt.
SET lock_timeout = '5s';
DROP INDEX CONCURRENTLY IF EXISTS jobs_dead_lettered;
CREATE INDEX CONCURRENTLY jobs_dead_lettered
    ON jobs (id)
    WHERE metadata ? 'dead_letter';
RESET lock_timeout;
