-- A held automation is placed at its bundle station (backlog 096a4354;
-- design 4b27a65a, docs/design/station-tree.md section 6: "Automations
-- get a host station"). Migration 20261108044535 added
-- automation_actors.station NULL for every row the registry already held,
-- 46 on the live instance, and the platform seed only inserted. The seed
-- now brings a held row's station into agreement with its bundle row,
-- in its own transaction (boss_jobs::agents::automations::placement_differs
-- says why the bundle wins on this one field), and leaves one fact per
-- row it moved. SCHEMA ONLY: no row is placed here; the seed places them
-- (migrations-declare-schema-only.sh lists automation_actors).
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('automation.placed', 'jobs', 'The platform seed placed one HELD automation_actors row at the station its bundle row in infra/platform/automations/ names: id, station (where it stands now), from (where it stood, null for a row that predates the station column) and placed_by, the seed''s actor. One per row it moved, none for a row already there, none per run', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
