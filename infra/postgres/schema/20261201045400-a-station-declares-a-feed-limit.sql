-- A station declares a feed limit and what it feeds (backlog 277df300,
-- design 09bf454d R1 as David amended it on 2026-12-01). `feed_limit` is
-- the most work a constraint's feed may hold at once: the runs in progress
-- at the stations that feed it plus its own depth. `feeds` is the
-- constraints a station's work feeds, by station name. ADDITIVE ONLY:
-- NULL and '{}' read every row before them as having no limit and feeding
-- nothing, and StationSpec skips both on the wire, so such a row
-- serializes as before. The build before this one names neither column in
-- its SELECT or INSERT, so it reads and writes past them. Nothing counts
-- or refuses by them yet (f8ae2894, 22d20e93).
ALTER TABLE stations ADD COLUMN feed_limit INT;
ALTER TABLE stations ADD COLUMN feeds TEXT[] NOT NULL DEFAULT '{}';
