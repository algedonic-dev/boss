-- A dispatcher rule names the standing station it runs for (design
-- 3d91184f D1, decided 2026-12-08; backlog 096a4354). The stable id of a
-- standing tree station, carried on the rule FILE and written by the
-- boot seed with the rule's version. Nullable: an older row keeps what it
-- was published with (the seed inserts a version, never updates one), a
-- tenant rule that names none stands at the root, and the pin
-- every_dispatcher_rule_names_a_standing_station holds every authored
-- file to one. The dispatcher does not read it yet; car 2 of the design
-- attributes each firing to its station's dispatcher row by it.
ALTER TABLE dispatcher_rules ADD COLUMN IF NOT EXISTS station text;
