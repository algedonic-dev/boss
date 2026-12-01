-- A vendor interaction is written by any actor (backlog bfc23f84,
-- 2026-12-01).
--
-- The vendor CRM records every write as the caller that signed it. An
-- interaction's author and who removed it were `TEXT REFERENCES
-- employees(id)`, so a signer that is no employee — an agent, an
-- automation — could record or remove one only by naming a person who
-- had not. 127-initiated-by-free-form.sql met the same choice on
-- employee_changes.initiated_by and dropped the key: a person-only column
-- forces an omission or an impersonation, and the actors registry both
-- kinds would resolve against is a design of its own (approval 7b466bb7).
-- The same answer, at the same accepted cost: nothing in the database
-- resolves these two columns any more. The service takes them from the
-- signed request and from nowhere else.
--
-- By catalog rather than by name, so a key a past rename left under
-- another name is dropped and not silently kept. Every value stands.
DO $$
DECLARE
    fk RECORD;
BEGIN
    FOR fk IN
        SELECT conname FROM pg_constraint
        WHERE conrelid = 'vendor_interactions'::regclass
          AND confrelid = 'employees'::regclass
          AND contype = 'f'
    LOOP
        EXECUTE format('ALTER TABLE vendor_interactions DROP CONSTRAINT %I', fk.conname);
    END LOOP;
END
$$;

COMMENT ON COLUMN vendor_interactions.actor_id IS
    'Actor that signed the write: an employee id, agent id or automation slug (backlog bfc23f84).';
COMMENT ON COLUMN vendor_interactions.deleted_by IS
    'Actor that signed the removal, spelled as actor_id is (backlog bfc23f84).';
