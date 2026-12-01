-- A station declares the steps that record its crossings (backlog
-- 11fb5155, design 5704c7dc). `flow` is two marks, `arrived` and
-- `departed`, each a packet kind and the step of it whose completion is
-- the crossing. ADDITIVE ONLY: NULL reads every row before it as counted
-- by its predicate, and StationSpec skips the key on the wire, so such a
-- row serializes as before. The build before this one does not name the
-- column in its SELECT or INSERT, so it reads and writes past it.
ALTER TABLE stations ADD COLUMN flow JSONB;
