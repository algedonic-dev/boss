-- A station declares how long work may stand still at it (backlog
-- f54fa212): `still_bound` is `{waiting_hours, held_hours, quiet_hours}`,
-- each optional, and its floor draws what passes one. ADDITIVE ONLY: NULL
-- reads every row before it as declaring none, and StationSpec skips the
-- key on the wire, so such a row serializes as before. The build before
-- this one does not name the column in its SELECT or INSERT, so it reads
-- and writes past it.
ALTER TABLE stations ADD COLUMN still_bound JSONB;
