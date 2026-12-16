-- 20261216094500-a-fact-posted-from-the-log-is-a-declared-event.sql —
-- the ledger door that runs a refused event again records its own event
-- (backlog 63e667c6).
--
-- An audit-trail row, like `ledger.fact.superseded`: who posted which
-- logged event's facts, and why. No rebuilder reads it. The facts come
-- from the original event, which `event_id` names.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('ledger.fact.posted_from_log', 'ledger', 'A logged event the ledger had refused was run again and its facts posted (payload: event_id, reason, facts)', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
