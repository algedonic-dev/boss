-- An automation tier approval is spent once (backlog fdc9901d; design
-- 308ccde1 Q1, David 2026-11-14). Recording a read tier on a held
-- automation_actors row grants read authority, so it is a passkey act:
-- POST /api/automations/{id}/tier records only on a
-- record-an-automation-tier packet whose approve step the platform
-- owner's passkey signed over a plan naming the row, its old tier and
-- its new tier. The door judges that packet from the record and SPENDS
-- it here, in the record's own transaction: the packet's id is the key,
-- so a second record naming the same approval conflicts and writes
-- nothing, even after a revoke has put the row back at the plan's old
-- tier. A row is a spent approval and nothing else; the fact is
-- automation.tier.recorded, staged beside it.
--
-- SCHEMA ONLY: no tier and no approval is written here.
CREATE TABLE IF NOT EXISTS automation_tier_approvals (
    approval      UUID PRIMARY KEY,
    automation_id TEXT NOT NULL,
    new_tier      TEXT NOT NULL CHECK (new_tier IN ('auditor')),
    why           TEXT NOT NULL,
    spent_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

COMMENT ON TABLE automation_tier_approvals IS
  'One row per record-an-automation-tier approval the tier door spent (design 308ccde1 Q1): the packet id is the key, so an approval records one tier once.';

-- 20261125084500 declared automation.tier.recorded as not emitted yet.
-- It is emitted now; the registry's description says what it carries.
UPDATE event_kinds
   SET description = 'The tier door recorded a read tier on one held automation_actors row that recorded none, on a record-an-automation-tier packet whose approve step the platform owner''s passkey signed over a plan naming the row and its old and new tier, judged server-side and spent once: id, old (null), new (the tier), actor, why, approval (the packet) and approved_by. One per record, in the write''s transaction; a refused request records nothing'
 WHERE kind_pattern = 'automation.tier.recorded';
