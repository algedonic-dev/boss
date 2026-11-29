-- 20261121202353-a-retired-credential-has-a-retired-state.sql — the
-- credentials registry grows the retired state every other registry
-- already has (backlog eb88a82a).
--
-- MEASURED 2026-11-21 on origin/main d2ddcc928 and the live registry
-- (GET /api/credentials, 19 rows, keys only): `dauld-github-token` was
-- retired on 2026-09-30 by 20260930234959, which could only write PROSE
-- — consumers emptied and a note beginning 'RETIRED 2026-09-30' — because
-- the table had no column to say it and the registry no door to say it
-- through. So the retirement emitted no event (that migration's own header:
-- "visible here and not in the audit log"), `boss tenant export` wrote the
-- row back into the tenant seed as a live declaration, and a fresh instance
-- bootstrapped from that seed would get the retired personal token as a
-- live row: the defect backlog 2c4b99e7 fixed, reintroduced by the inverse
-- verb. classes, locations, estate subjects and the catalog carry
-- `retired_at` already (01-registries.sql, 144-estate-subjects.sql).
--
-- THREE THINGS, all small:
--
-- 1. The column. NULL = live, the convention of every other registry.
--    Nullable with no default, so the ADD is a catalogue change and
--    rewrites nothing; the table is the registry's few dozen rows and no
--    hot path writes it, so its brief lock is not a boot-path hazard. No
--    index: nothing filters the table by it at a size an index would help.
--    IF NOT EXISTS so a test can replay this file (credentials_pg.rs).
ALTER TABLE credentials ADD COLUMN IF NOT EXISTS retired_at TIMESTAMPTZ;

-- 2. The one retirement that predates the door, read from what it left:
--    the row 20260930234959 rewrote, matched by id AND by the note's own
--    opening words, stamped with the day that note names. A database
--    without the row (every fresh one: 20260918063829 removed the seeded
--    rows) matches nothing, and a second run matches nothing either. This
--    is the one retirement with no `credential.retired` fact, and it is
--    named here as such: every later one goes through the door below.
UPDATE credentials
   SET retired_at = TIMESTAMPTZ '2026-09-30 00:00:00+00'
 WHERE id = 'dauld-github-token'
   AND notes LIKE 'RETIRED 2026-09-30%'
   AND retired_at IS NULL;

-- 3. The fact the door records. Source 'jobs': the door is boss-jobs'
--    `POST /api/credentials/{id}/retire`, whose EventStamp carries the
--    jobs service's source, as the rotation phases' and the declaration's
--    rows do (202609031830, 20260918063829). The payload rule is the
--    registry's: an id and a reason, never a value.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('credential.retired', 'jobs', 'A credentials registry row was retired through POST /api/credentials/{id}/retire: nothing reads the credential any more. Sets credentials.retired_at to this event''s timestamp in the same transaction; the row stays. Payload: credential_id, reason, retired_by (the actor the request signed with) — never a value. One per row moved from live to retired, none for a row already retired', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
