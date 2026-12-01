-- 20261130190520-an-elevation-ends-an-hour-after-its-assertion.sql — the
-- event catalog's auth.session.elevated row says what expires_at means
-- now (backlog eaaea606).
--
-- 20260927232421 declared the kind when an elevation lasted as long as
-- its session, and expires_at was the session's own expiry. Since car
-- 884576a4 (design 2cb6256f Q3, live 2026-11-30) the gateway writes the
-- operator tier's end there: one hour after the assertion, or the
-- session's own expiry if that is sooner
-- (boss_core::session_claims::elevation_ends_at). The session itself
-- stays signed in at the user tier.
--
-- The first insert does nothing on conflict and an applied migration is
-- never edited, so the row is corrected here. An event recorded before
-- that car keeps the payload it was written with, and the row says how
-- to read it. Held to ELEVATION_SECONDS by event_kinds_registry_pg.
UPDATE event_kinds
   SET description = 'The platform owner''s session was raised to the operator tier by a verified assertion from an operator-tier passkey (names the email and employee, elevated_at when it was verified, expires_at when the operator tier ends: one hour after the assertion, or the session''s own expiry if that is sooner; an event recorded before car 884576a4 carries the session''s own expiry there; and the key''s label and registration time; never credential material)'
 WHERE kind_pattern = 'auth.session.elevated';
