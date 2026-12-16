-- A factory seat's launch is recorded once, by its launcher (design
-- b1a57de0 decision 1, Q1 answered by David 2026-12-13 14:54Z: option A;
-- backlog 7bfa8db1). The observer judges a pod against the launch kept
-- here, so what it expects never comes from the pod being judged.
-- crates/core/boss-jobs/src/root_invocation/observer/factory_pod/launch_record/postgres.rs
-- keeps a row only after judge_launch judged it, with one fact.
--
-- SCHEMA ONLY: no route takes a launch, no launcher credential exists and
-- nothing calls the store, so this table stays empty until those cars land.
--
-- One row per invocation and per pod UID, ever. The store has no UPDATE or
-- DELETE path: a launch record never changes. JSONB keeps the exact record;
-- the columns are its keys and cannot disagree with it, and the pod name is
-- the one the invocation is launched as (factory_pod_name).
CREATE TABLE root_factory_pod_launches (
    invocation  UUID PRIMARY KEY CHECK (invocation <> '00000000-0000-0000-0000-000000000000'),
    pod_uid     UUID NOT NULL UNIQUE CHECK (pod_uid <> '00000000-0000-0000-0000-000000000000'),
    launcher    TEXT NOT NULL CHECK (octet_length(launcher) BETWEEN 1 AND 256),
    record      JSONB NOT NULL CHECK (octet_length(record::text) <= 4096),
    recorded_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK ((record #>> '{binding,invocation}')::UUID IS NOT DISTINCT FROM invocation),
    CHECK ((record->>'pod_uid')::UUID IS NOT DISTINCT FROM pod_uid),
    CHECK ((record->>'launcher') IS NOT DISTINCT FROM launcher),
    CHECK ((record->>'pod_name') IS NOT DISTINCT FROM 'factory-seat-' || invocation::text)
);

COMMENT ON TABLE root_factory_pod_launches IS
  'One launch record per factory seat invocation, filed by its launcher (design b1a57de0): the binding, the pod name and the UID the API server answered the create call with. Never updated or deleted.';

INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
    ('jobs.root_invocation.launch_recorded', 'jobs', 'A factory seat''s launch record, judged and kept once per invocation and pod UID: the binding, pod name and the UID the API server answered the create call with, filed by the adapter''s launcher. The full record rides the fact. Source-only: no route or launcher credential is wired', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
