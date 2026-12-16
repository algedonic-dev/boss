-- The declared jobs.job.closed_over_bound says what the rebuild does.
--
-- Origin: backlog 065b38a5. 20261117195523 declared that the rebuild
-- refuses to continue on a digest mismatch; it has always counted the
-- close and gone on, because the log cannot change and a stop would end
-- every later rebuild over one packet. That INSERT is ON CONFLICT DO
-- NOTHING and applied history, so the row is corrected here. The payload
-- list also gains `purged`, the scratch keys a close drops (4f8783fb).
UPDATE event_kinds
SET description = 'A packet whose whole row is over the outbox event bound was closed (backlog b96df4f8). A state event carrying a delta, not the row: payload {id, status, closed_on, merged, row_sha256, row_bytes, whole_row_event_bytes, bound}, plus purged when the close dropped scratch keys, with the actor as _actor, where merged is the metadata keys the close owns and row_sha256 is the sha256 of the post-close row as its jobs.job.updated would have carried it. The rebuild applies the delta to the row earlier state events built and goes on: a result that does not hash to row_sha256 is warned and counted in its report as bounded_closes_unreproduced, so a finished rebuild proves every bounded close only when that count is 0'
WHERE kind_pattern = 'jobs.job.closed_over_bound';
