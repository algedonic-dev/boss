-- 20261127113122-an-evidence-externalisation-is-declared.sql — the
-- repair door's state event is declared before its writer ships.
--
-- Origin: backlog 4f8783fb, design 6ab85352 point 5. A packet that grew
-- past its budget before the budget existed (6cd6c935 refused a short
-- note at 983,662 bytes against the 983,040-byte bound) gets smaller
-- only by moving large values to the file store. The decided door
-- records ONE state event for that move: the shrunken row, as
-- jobs.job.updated carries it, plus the keys it moved. The rebuild reads
-- it first (this car), so the writer that follows has a reader waiting.
--
-- Declared here so the kind does not ride inside a passing
-- audit-integrity run unread (infra/lint/emitted-kinds-are-declared.sh).

INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.job.evidence_externalised', 'jobs', 'Large metadata values of a Job moved to the file store by the repair door (backlog 4f8783fb, design 6ab85352). A state event carrying the whole shrunken Job row, as jobs.job.updated does, with the actor as _actor and _externalised, the list of metadata keys moved; each such key now holds an {"$evidence": {file_id, sha256, size_bytes, mime, encoding}} reference whose sha256 and size are over the json-v1 bytes of the value it replaced. The rebuild applies the row and checks every listed reference against the value the earlier state events left under that key, and that no other key moved; one that does not is applied, warned and counted as externalisations_unverified. The originals stay byte for byte in the earlier state events', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
