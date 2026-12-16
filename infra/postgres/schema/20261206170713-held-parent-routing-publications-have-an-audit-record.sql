-- ac03ddee D9. Protected publications are held and carry their draft lineage.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.station.routing_publication_held', 'jobs', 'A held parent routing publication. Payload records the exact draft event and current protected destination markers. It does not activate routes.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
