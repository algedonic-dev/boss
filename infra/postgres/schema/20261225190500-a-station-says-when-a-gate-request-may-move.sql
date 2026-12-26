-- A station says how long an accepted gate request may wait on a full host
-- before it may move to one with a free bay (design ba7d80d1, backlog
-- 7fe00359): `gate_move_after_minutes`. It is data on the gates station,
-- not a constant.
--
-- ADDITIVE ONLY: NULL reads every row before it as declaring none, and
-- with none nothing moves. No row declares it here. StationSpec skips the
-- key on the wire, so such a row serializes and hashes as before. The build
-- before this one does not name the column in its SELECT or INSERT, so it
-- reads past it, and a version it writes declares none and moves nothing.
ALTER TABLE stations ADD COLUMN gate_move_after_minutes INTEGER
    CHECK (gate_move_after_minutes > 0);
