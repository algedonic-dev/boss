-- Source-only storage for design 89530c55 / backlog 7bfa8db1 step (1b):
-- the attestations a BOSS-managed lifecycle observer files about one exact
-- root binding, retained only after accept_attestation judged them
-- (crates/core/boss-jobs/src/root_invocation/observer/postgres.rs). No
-- intake route, observer principal, installed adapter or admission caller is
-- wired; a new observer principal is approved under the credential boundary
-- before it is installed (89530c55). Both tables are append-only: the
-- adapter has no UPDATE or DELETE path.
--
-- The pin is the harness incarnation of a binding's FIRST accepted
-- attestation. It is its own row, keyed by the exact binding, and every
-- attestation references it with its incarnation, so PostgreSQL itself
-- refuses a second incarnation for one binding even if two first filings
-- race past the adapter's locks. A restarted harness is a new incarnation
-- and cannot speak for the old one.
CREATE TABLE root_lifecycle_attestation_pins (
    actor TEXT NOT NULL CHECK (octet_length(actor) BETWEEN 1 AND 256),
    work_session UUID NOT NULL CHECK (work_session <> '00000000-0000-0000-0000-000000000000'),
    invocation UUID NOT NULL CHECK (invocation <> '00000000-0000-0000-0000-000000000000'),
    adapter TEXT NOT NULL CHECK (octet_length(adapter) BETWEEN 1 AND 256),
    harness_incarnation UUID NOT NULL CHECK (harness_incarnation <> '00000000-0000-0000-0000-000000000000'),
    PRIMARY KEY (actor, work_session, invocation, adapter),
    UNIQUE (actor, work_session, invocation, adapter, harness_incarnation)
);

-- One row per evidence id, ever: the key is the original native evidence,
-- so a replay of it, identical or not and under any binding, finds its
-- original. JSONB keeps the exact attestation (nanosecond observation time
-- included); the columns are its index identities and cannot disagree with
-- it. `seq` is retention order, which the adapter keeps equal to
-- observation order by refusing a regression under the binding lock.
CREATE TABLE root_lifecycle_attestations (
    evidence UUID PRIMARY KEY CHECK (evidence <> '00000000-0000-0000-0000-000000000000'),
    seq BIGINT GENERATED ALWAYS AS IDENTITY UNIQUE,
    actor TEXT NOT NULL,
    work_session UUID NOT NULL,
    invocation UUID NOT NULL,
    adapter TEXT NOT NULL,
    harness_incarnation UUID NOT NULL,
    attestation JSONB NOT NULL CHECK (octet_length(attestation::text) <= 4096),
    FOREIGN KEY (actor, work_session, invocation, adapter, harness_incarnation)
        REFERENCES root_lifecycle_attestation_pins (actor, work_session, invocation, adapter, harness_incarnation),
    CHECK ((attestation #>> '{observation,evidence}')::UUID IS NOT DISTINCT FROM evidence),
    CHECK ((attestation #>> '{observation,binding,actor}') IS NOT DISTINCT FROM actor),
    CHECK ((attestation #>> '{observation,binding,work_session}')::UUID IS NOT DISTINCT FROM work_session),
    CHECK ((attestation #>> '{observation,binding,invocation}')::UUID IS NOT DISTINCT FROM invocation),
    CHECK ((attestation #>> '{observation,binding,adapter}') IS NOT DISTINCT FROM adapter),
    CHECK ((attestation->>'harness_incarnation')::UUID IS NOT DISTINCT FROM harness_incarnation)
);

CREATE INDEX root_lifecycle_attestations_by_binding
    ON root_lifecycle_attestations (actor, work_session, invocation, adapter, seq);

INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
    ('jobs.root_invocation.attested', 'jobs', 'A granted, isolated lifecycle observer''s attestation about one exact root binding, retained after judgement; the full attestation rides the fact. Source-only: no intake route or admission caller is wired', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
