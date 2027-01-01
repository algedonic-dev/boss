-- migrate: no-transaction
--
-- GET /api/flags asks for the packets that carry a flag, open or closed
-- (backlog aad6c5db). With no index the page and its count each unpacked
-- the metadata of every packet ever filed: 3.4 s on 2026-12-29 to answer
-- an empty list. The list states the condition as written here, as with
-- jobs_dead_lettered.
-- This index is optional for correctness. Build it after startup and remove
-- any remnant of a cancelled build before a later migration attempt.
SET lock_timeout = '5s';
DROP INDEX CONCURRENTLY IF EXISTS jobs_flagged;
CREATE INDEX CONCURRENTLY jobs_flagged
    ON jobs (id)
    WHERE metadata ? 'flags';
RESET lock_timeout;
