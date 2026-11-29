-- Source-only persistence prerequisite for design14b6efdf / backlog7bfa8db1.
-- No admission, handoff, native lifecycle or ownership-transfer caller is wired.
-- The owning authenticated boundary still owes canonical actor/session checks.
-- JSONB retains exact timestamps (including nanoseconds) and the full u64
-- generation. CAS DERIVES its numeric value from this one state, not a second
-- column. Index identities cannot disagree with the record they locate.
CREATE TABLE root_invocation_ownership (
    actor TEXT PRIMARY KEY CHECK (octet_length(actor) BETWEEN 1 AND 256),
    state JSONB NOT NULL CHECK (octet_length(state::text) <= 16384),
    CHECK ((state #>> '{latest,request,binding,actor}') IS NOT DISTINCT FROM actor),
    CHECK (jsonb_typeof(state->'generation') IS NOT DISTINCT FROM 'number'),
    CHECK ((state->>'generation') ~ '^[0-9]+$'),
    CHECK ((state->>'generation')::NUMERIC BETWEEN 1 AND 18446744073709551615),
    CHECK ((state->>'generation')::NUMERIC = (state #>> '{latest,request,expected_generation}')::NUMERIC + 1)
);

CREATE TABLE root_invocation_receipts (
    request_id UUID PRIMARY KEY CHECK (request_id <> '00000000-0000-0000-0000-000000000000'),
    receipt JSONB NOT NULL CHECK (octet_length(receipt::text) <= 32768),
    CHECK ((receipt #>> '{change,request,id}')::UUID IS NOT DISTINCT FROM request_id),
    CHECK ((receipt #> '{state,latest}') IS NOT DISTINCT FROM (receipt->'change'))
);

INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
    ('jobs.root_invocation.recorded', 'jobs', 'Root invocation ownership CAS: full original receipt reconstructs the actor projection and immutable request receipt; native admission remains separately unwired', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
