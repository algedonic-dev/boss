-- The audit log keeps a count of its rows per hour and kind (backlog
-- aad6c5db).
--
-- GET /api/events/stats counted thirty days of audit_log on every read:
-- 3 of 9.8 million rows, 4 to 6 seconds, on 2026-12-28. Rows already in
-- the log never change, so their count is kept here and a read counts
-- only what came after.
--
-- A projection of audit_log like event_facts: boss_events::log_counts
-- writes it, in small pieces, from the five-minute catch-up. NOTHING IS
-- FILLED HERE: a migration runs at boot, and until the catch-up has been
-- round the read takes the rest from the log.
--
-- BY HOUR, not by day: the windows the read answers (24 hours, 7 and 30
-- days) start at an instant, so the part hour each starts in is read from
-- the log. A part day would be up to 125,000 rows for each window.
CREATE TABLE audit_log_hours (
    -- The UTC hour the events' own timestamps fall in.
    hour  TIMESTAMPTZ NOT NULL,
    kind  TEXT        NOT NULL,
    rows  BIGINT      NOT NULL CHECK (rows > 0),
    PRIMARY KEY (hour, kind)
);

-- How far the count goes: audit_log_hours holds exactly the log's rows
-- with an id up to through_id. No row: nothing is counted yet. By ID and
-- not by finished day, because the log takes rows for any day at any
-- time: a backdated row, or one that commits late, still gets a higher
-- id than every row before it (audit_log_compute_row_hash draws the id
-- under a lock its transaction holds to its end).
CREATE TABLE audit_log_counted (
    one         BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (one),
    through_id  BIGINT  NOT NULL CHECK (through_id > 0)
);
