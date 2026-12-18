-- Design 1bd241ef, backlog 37e71bb1. A draft is authored data and never a
-- recorded revision, so it adds no row to factory_seat_revisions.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.factory_seat.draft_saved', 'jobs', 'An immutable factory seat revision draft. Payload document holds the revision number, the default seat and every seat. No seat reads it.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
