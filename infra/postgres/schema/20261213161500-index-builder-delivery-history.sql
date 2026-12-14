-- migrate: no-transaction
--
-- Backlog c6a95b41: the delivery-evidence history read counts the jobs
-- whose committed state once named a builder run, across audit_log and
-- event_outbox. Matched by payload containment alone, it scanned every
-- state row and spent its whole 5 s budget on each read (5250-5312 ms,
-- measured 2026-12-09), so it never answered Absent. Index the run key
-- in both logs, and the admission id in the outbox (audit_log_payload_id
-- already serves the audit side). Keys are bounded to a UUID's length so
-- no historical payload can fail the build or a later append; the read
-- still checks full identity by containment and the exact id.
--
-- Both logs take every write, so build without blocking them. An
-- interrupted concurrent build can leave an INVALID index before this
-- migration is recorded, so drop any remnant before recreating it
-- (as 20261027184724 does). Gate 8e24d0c6 refused the first cut of this
-- file for having no phase declaration: it is boot-wait, like the other
-- audit_log builds, and sets no lock_timeout.
DROP INDEX CONCURRENTLY IF EXISTS audit_log_builder_history_run;
CREATE INDEX CONCURRENTLY audit_log_builder_history_run
    ON audit_log (left(payload #>> '{metadata,agent_run}', 36))
    WHERE kind IN ('jobs.job.created', 'jobs.job.updated')
        AND payload #>> '{metadata,agent_run}' IS NOT NULL;

DROP INDEX CONCURRENTLY IF EXISTS event_outbox_builder_history_run;
CREATE INDEX CONCURRENTLY event_outbox_builder_history_run
    ON event_outbox (left(payload #>> '{metadata,agent_run}', 36))
    WHERE kind IN ('jobs.job.created', 'jobs.job.updated')
        AND payload #>> '{metadata,agent_run}' IS NOT NULL;

DROP INDEX CONCURRENTLY IF EXISTS event_outbox_job_admission_id;
CREATE INDEX CONCURRENTLY event_outbox_job_admission_id
    ON event_outbox (left(payload->>'id', 36))
    WHERE kind = 'jobs.job.created';
