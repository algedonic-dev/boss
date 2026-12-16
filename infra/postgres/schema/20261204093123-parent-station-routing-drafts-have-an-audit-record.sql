-- ac03ddee position 3. A draft is authored data and never a live route.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.station.routing_draft_saved', 'jobs', 'An immutable parent routing draft. Payload declaration contains the parent station ID, version and rules. It does not route packets.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
