-- Design 1bd241ef, amended by 65d19d13. Store the whole reviewable revision
-- as one bounded document so a pinned reader cannot see half of a revision.
-- This slice supplies schema and reads. The authorized publication door and
-- its audit fact belong to a later car. No seats are seeded here.
CREATE TABLE factory_seat_revisions (
    revision NUMERIC(20, 0) PRIMARY KEY CHECK (revision BETWEEN 1 AND 18446744073709551615),
    document JSONB NOT NULL CHECK (jsonb_typeof(document) = 'object')
        CHECK (octet_length(document::text) <= 65536),
    recorded_by TEXT NOT NULL CHECK (octet_length(recorded_by) BETWEEN 1 AND 256),
    recorded_at TIMESTAMPTZ NOT NULL,
    CHECK (document->'revision' IS NOT DISTINCT FROM to_jsonb(revision))
);

CREATE FUNCTION refuse_factory_seat_revision_rewrite() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'factory seat revisions are immutable';
END;
$$;

CREATE TRIGGER factory_seat_revision_immutable
    BEFORE UPDATE OR DELETE OR TRUNCATE ON factory_seat_revisions
    FOR EACH STATEMENT EXECUTE FUNCTION refuse_factory_seat_revision_rewrite();
