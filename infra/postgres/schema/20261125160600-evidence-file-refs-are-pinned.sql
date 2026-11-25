-- 20261125160600-evidence-file-refs-are-pinned.sql — a file a packet
-- references as evidence is pinned.
--
-- Origin: design 6ab85352 car 3 (backlog 4f8783fb). A writer that keeps
-- a large value in the file store writes a {"$evidence": {file_id,
-- sha256, ...}} reference into the packet's metadata. Until this car
-- the bytes behind that hash could still be detached, and the nightly
-- sweep deletes a detached row's bytes after DEFAULT_GC_GRACE_DAYS (30)
-- when no live row shares the sha256: a hash naming collectable bytes
-- is a mutable attachment posing as evidence, and conservation would
-- fail silently a month later.
--
-- So a referenced row carries a pin, {packet, key, pinned_by,
-- pinned_at}: its detach is refused naming the packet and key, the GC
-- sweep never takes it as a candidate and keeps any bytes it shares, and
-- the pin is never released. NULL is unpinned; every existing row stays
-- unpinned until a writer pins it through POST /api/files/{id}/pin.
--
-- The pin is recorded as content.file.pinned in the same transaction as
-- the column, and the file_refs rebuild sets it from that event, so a
-- rebuild reproduces every pin. Declared here so the kind does not ride
-- inside a passing audit-integrity run unread
-- (infra/lint/emitted-kinds-are-declared.sh).

ALTER TABLE file_refs ADD COLUMN IF NOT EXISTS pin JSONB;

INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('content.file.pinned', 'content', 'A file a packet references as evidence was pinned (design 6ab85352): payload {file_id, sha256, packet, key, pinned_by, pinned_at}. The row refuses its detach and the GC sweep keeps its bytes; the file_refs rebuild sets the pin from this event, and the first pin stands', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
