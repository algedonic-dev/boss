-- Design 4b7a304d D1 (backlog 740b25b2). The resource-lease sweep renews an
-- agent-run's lease from the died rule's own progress predicate instead of
-- expiring it while the run still moves. The claim body stays frozen; the
-- renewal moves step_resource_claims.lease_until and records this fact.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.step.resource_lease_renewed', 'jobs', 'The lease sweep renewed an agent-run''s lapsed lease to its newest progress + 2 x the claim''s resolved duration (design 4b7a304d D1). Payload: job_id, step_id, the frozen claim, progress_at, lease_until and observed_at, all on the server''s clock. No units move.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
