-- A station serves how long an empty pull waits before its puller asks
-- again (design ecc45bb1 Q1, item 2ae53ee2): `empty_recheck_minutes`. A
-- station that declares it stores an Empty original under the pull's
-- request, in station_claim_receipts, with `check_at` that many minutes
-- after the pull was judged, and records it as one jobs.station.pull_empty
-- fact carrying the receipt's exact JSON, so a replay of the log restores
-- it as it restores a claimed one.
--
-- ADDITIVE ONLY: NULL reads every row before it as declaring none, so its
-- empty pulls store nothing and answer 204 alone, as before. StationSpec
-- skips the key on the wire, so such a row serializes and hashes as
-- before. The build before this one does not name the column in its
-- SELECT or INSERT, so it reads and writes past it.
ALTER TABLE stations ADD COLUMN empty_recheck_minutes INTEGER
    CHECK (empty_recheck_minutes > 0);

INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.station.pull_empty', 'jobs', 'A station pull found no ready step and conserved its Empty receipt under the request, with the recheck time its station serves', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
