-- An automation row's read tier changes through one audited door
-- (backlog fdc9901d; design 308ccde1, David 2026-11-14, Q1 accepted).
-- Until it the platform seed's insert-if-absent was the only writer of
-- automation_actors.access_tier, so changing a HELD row's tier was hand
-- SQL that stated no event. POST /api/automations/{id}/tier writes that
-- one column on one row, in one transaction with one of these facts.
--
-- Both kinds the design names are declared here, so the contract is one
-- migration. automation.tier.revoked is emitted by the door today.
-- automation.tier.recorded is not emitted yet: recording grants read
-- authority and is a passkey act (Q1) whose approval the door does not
-- judge yet, so it refuses every record.
--
-- SCHEMA ONLY: no tier is written here (migrations-declare-schema-only.sh
-- lists automation_actors).
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('automation.tier.recorded', 'jobs', 'The tier door recorded a read tier on one held automation_actors row, approved with the platform owner''s passkey over a plan naming the row and its old and new tier: id, old (null), new (the tier), actor and why. One per record; a refused request records nothing. Not emitted until the passkey record is built', NULL),
  ('automation.tier.revoked', 'jobs', 'The tier door revoked the read tier one held automation_actors row recorded, writing access_tier and no other column: id, old (the tier it held), new (null), actor and why. One per revoke, in the write''s transaction; a refused request records nothing', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;
