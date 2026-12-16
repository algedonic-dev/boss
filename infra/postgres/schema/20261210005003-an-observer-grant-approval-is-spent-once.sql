-- An observer grant's approval is spent once (design 38d4db5b Q2,
-- answered as proposed by David 2026-12-08 14:47Z; backlog 7bfa8db1).
-- A grant of root_lifecycle_observer_grants is written only on an
-- ops-request whose approve step the platform owner's passkey signed over
-- verb grant-lifecycle-observer and args [adapter,
-- automation:observer:<adapter>]. PgObserverGrantWriter reads that
-- request under lock and SPENDS it here, in the grant's own transaction:
-- the request's id is the key, so a second grant naming the same approval
-- conflicts and writes nothing, even after the row it wrote is gone. A row
-- is a spent approval and nothing else; the fact is
-- jobs.root_invocation.observer_granted, staged beside it. The shape is
-- automation_tier_approvals' (20261128131127).
--
-- SCHEMA ONLY: no grant and no approval is written here, and nothing
-- mounts the grant door yet.
CREATE TABLE IF NOT EXISTS root_lifecycle_observer_grant_approvals (
    approval    UUID PRIMARY KEY,
    observer    TEXT NOT NULL,
    adapter     TEXT NOT NULL,
    approved_by TEXT[] NOT NULL CHECK (cardinality(approved_by) > 0),
    spent_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

COMMENT ON TABLE root_lifecycle_observer_grant_approvals IS
  'One row per grant-lifecycle-observer ops-request the grant writer spent (design 38d4db5b Q2): the request id is the key, so an approval grants one observer once.';

UPDATE event_kinds
   SET description = 'A lifecycle observer was granted exactly one harness adapter on an ops-request whose approve step the platform owner''s passkey signed over that grant, judged from the record and spent once in the same transaction; its approvers are the grantor, judged first (never an executor of that adapter or an observer), as is the seat that filed it. The grant, the approval and approved_by ride the fact. Source-only: nothing mounts the grant door'
 WHERE kind_pattern = 'jobs.root_invocation.observer_granted';
