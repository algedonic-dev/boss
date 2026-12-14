-- ac03ddee D3 (aae79d4d). A parent's ordinary route set goes live; the newest
-- published version per parent is live. Protected destinations stay held.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.station.routing_published', 'jobs', 'A parent routing set went live. Payload names the exact draft event, parent and version; the newest published version per parent is the live set. A set naming a protected destination is never published here.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
