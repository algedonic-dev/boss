-- Source-only fact for design 38d4db5b Q2 / backlog 7bfa8db1: a grant of
-- root_lifecycle_observer_grants is written only by
-- PgObserverGrantWriter (crates/core/boss-jobs/src/root_invocation/observer/postgres.rs),
-- in the same transaction as one fact of this kind carrying the grant.
-- Nothing calls the writer yet: the `boss observer grant` verb, its
-- platform-admin check and the passkey-approved first grants are later
-- cars, so the registry stays empty and this kind unused until then.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
    ('jobs.root_invocation.observer_granted', 'jobs', 'A lifecycle observer was granted exactly one harness adapter, judged first (never by an executor of that adapter or by an observer); the grant rides the fact. Source-only: no verb or route calls the writer', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
