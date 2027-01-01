-- Design 1bd241ef Q1, backlog 37e71bb1. Record the exact published document
-- in the same transaction as the revision that readers can select.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.factory_seat.published', 'jobs', 'A factory seat revision was published from an exact draft. Payload names its draft event, digest, and complete document.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
