-- The declared jobs.job.closed_over_bound says what its digest covers.
--
-- Origin: backlog 9ca42fe5 (design 67f17da0 D5). 20261117195523 and
-- 20261201230607 say row_sha256 is the sha256 of the post-close row as
-- its jobs.job.updated would have carried it. A jobs.job.updated now
-- carries the priority as its number, while the digest goes on spelling
-- a priority that had one of the four words as that word
-- (boss_jobs::packet_budget::digest_of), so that every close already in
-- the log keeps reproducing. Both files are applied history, so the row
-- is corrected here.
UPDATE event_kinds
SET description = 'A packet whose whole row is over the outbox event bound was closed (backlog b96df4f8). A state event carrying a delta, not the row: payload {id, status, closed_on, merged, row_sha256, row_bytes, whole_row_event_bytes, bound}, plus purged when the close dropped scratch keys, with the actor as _actor, where merged is the metadata keys the close owns and row_sha256 is the sha256 of the post-close row as its jobs.job.updated would have carried it, except that a priority of 900, 800, 200 or 100 is digested as the word it was recorded under (emergency, urgent, standard, scheduled); row_bytes is the size of the same spelling. The rebuild applies the delta to the row earlier state events built and goes on: a result that does not hash to row_sha256 is warned and counted in its report as bounded_closes_unreproduced, so a finished rebuild proves every bounded close only when that count is 0'
WHERE kind_pattern = 'jobs.job.closed_over_bound';
