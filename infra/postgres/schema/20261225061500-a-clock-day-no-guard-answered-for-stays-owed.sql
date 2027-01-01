-- 20261225061500-a-clock-day-no-guard-answered-for-stays-owed.sql —
-- a scheduled rule whose guard could not be read keeps its day.
--
-- Origin: backlog 14d4b4ca. A clock day fires once. When a rule's `when`
-- asks the jobs API and the jobs API does not answer, the schedule runner
-- skipped the rule and then recorded the day as done, so a weekly review
-- due on 2026-12-21, caught up while the estate was coming back, was lost
-- for the week with one log line as its only trace.
--
-- WHY A TABLE AND NOT MEMORY. The runner is rebuilt on every rule change
-- and every roll, and the outage that leaves a guard unread is when pods
-- roll. The row is written before the day's cursor moves.
--
-- WHY NOT dispatcher_firings. That table holds what a rule DID, under an
-- id nothing rewrites. An owed day is work still to do: it is retried,
-- then deleted, or marked lost when its bound ends.
--
-- One row per (rule, day), so a day caught up twice owes one firing.
-- `lost_at` is null while the runner still tries. A lost row is kept as
-- long as the firing record is, for GET /api/dispatcher/schedule to show.

CREATE TABLE IF NOT EXISTS dispatcher_owed_firings (
    rule_name  TEXT        NOT NULL,
    sim_day    DATE        NOT NULL,
    owed_since TIMESTAMPTZ NOT NULL,
    reason     TEXT        NOT NULL,
    lost_at    TIMESTAMPTZ,
    PRIMARY KEY (rule_name, sim_day)
);

COMMENT ON TABLE dispatcher_owed_firings IS
  'Scheduled firings whose guard or arguments could not be read on their '
  'day: retried by the schedule runner until lost_at is set (14d4b4ca).';
