-- 20261209061435-a-packets-priority-is-stored-as-its-number.sql — a
-- packet's priority NUMBER is stored beside its word (backlog 9ca42fe5,
-- design 67f17da0 D1 and D6, car 2b-2b-2c).
--
-- Priority is an integer 0..1000 and HIGHER drains first (D1); its
-- words are bands over it, one file per band under
-- infra/platform/priority-bands/. Since car 2b-2b-2a the Rust type is
-- that number (job::Priority, a u16), and since 2b-2b-2b the wire reads
-- any number in range, while jobs.priority holds one of the four words
-- of the closed enum behind a CHECK that refuses anything else.
--
-- BESIDE, NOT IN PLACE (review 9af22dac F1, 2026-12-09). This car first
-- converted jobs.priority to SMALLINT in place. The jobs API commits its
-- migrations from an init container before the new image starts, and a
-- failed boot puts the PREVIOUS image back on the same database
-- (infra/forge/cluster-deploy-lib.sh); that image's migration runner
-- only warns about a newer file (infra/postgres/migrate.sh), and its
-- adapter binds the priority as TEXT and decodes it as a String, so the
-- review measured its filtered read failing with 42883 smallint = text.
-- So the word stays exactly as it was — column, type, CHECK — and the
-- number is a second column the image after this one reads. An image
-- rollback leaves the previous image reading and writing the word as it
-- always has. Dropping the word is a later car, once every image that
-- could be rolled back to reads the number.
--
-- THE NUMBER FOLLOWS THE WORD. An older image writes only the word, so
-- a trigger numbers it: an INSERT that names no number takes the
-- word's, and an UPDATE that changes the word and leaves the number
-- takes the new word's. A writer that sets the number itself keeps it,
-- which is what the car that stores a number between the words needs.
--
-- THE NUMBERS ARE THE REGISTRY'S migrates_from (D6): emergency 900,
-- urgent 800 (critical.toml), standard 200 and scheduled 100
-- (standard.toml). Spelt here as literals rather than read from the
-- priority_bands table, because that table is filled by the platform
-- seed AFTER migrations run. A fact that lives twice gets an equality
-- test (CLAUDE.md §9a):
-- boss_jobs::priority::tests::the_migration_backfills_each_word_with_its_registry_number
-- holds these four numbers to the registry, and
-- the_priority_number_survives_an_image_rollback_pg runs this file over
-- rows in the legacy shape. The CASE has no ELSE: the word's CHECK
-- admits exactly these four, and a word that matched none would leave
-- the number NULL and fail its NOT NULL rather than store a guess.

CREATE OR REPLACE FUNCTION jobs_priority_number_of_word(word TEXT)
RETURNS SMALLINT
LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT (CASE word
        WHEN 'emergency' THEN 900
        WHEN 'urgent' THEN 800
        WHEN 'standard' THEN 200
        WHEN 'scheduled' THEN 100
    END)::SMALLINT
$$;

ALTER TABLE jobs ADD COLUMN priority_number SMALLINT;

UPDATE jobs SET priority_number = jobs_priority_number_of_word(priority);

ALTER TABLE jobs ALTER COLUMN priority_number SET NOT NULL;

ALTER TABLE jobs
    ADD CONSTRAINT jobs_priority_number_in_range
    CHECK (priority_number BETWEEN 0 AND 1000);

CREATE OR REPLACE FUNCTION jobs_priority_number_follows_its_word()
RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.priority_number IS NULL THEN
            NEW.priority_number := jobs_priority_number_of_word(NEW.priority);
        END IF;
    ELSIF NEW.priority IS DISTINCT FROM OLD.priority
          AND NEW.priority_number IS NOT DISTINCT FROM OLD.priority_number THEN
        NEW.priority_number := jobs_priority_number_of_word(NEW.priority);
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER jobs_priority_number_follows_its_word
    BEFORE INSERT OR UPDATE OF priority ON jobs
    FOR EACH ROW EXECUTE FUNCTION jobs_priority_number_follows_its_word();
