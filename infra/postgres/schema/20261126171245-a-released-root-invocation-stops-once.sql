-- Source-only persistence prerequisite for design14b6efdf / backlog7bfa8db1.
-- No admission, handoff, native lifecycle or ownership-transfer caller is wired.
--
-- Review 798ff595 of car c4ceb7a8: the actor row keeps only its latest
-- change, so once a later owner records, it no longer names an earlier
-- released invocation, and that invocation could own the actor again. The
-- PostgreSQL adapter now reads the invocation's retained stop inside its
-- owning transaction (released_in_tx, judged by admit). This index serves
-- that read from the receipts already retained, rather than a second copy
-- of the fact, and holds at most one observed stop per actor and
-- invocation: a released invocation is never released from that actor
-- twice, because nothing it asks of the actor after its stop is admitted.
-- No production code writes either table yet (the adapter is unwired), so
-- the index is built over the receipts the table already holds, if any.
CREATE UNIQUE INDEX IF NOT EXISTS root_invocation_released_once
    ON root_invocation_receipts (
        (receipt #>> '{change,request,binding,actor}'),
        ((receipt #>> '{change,request,binding,invocation}')::UUID)
    )
    WHERE (receipt #>> '{change,observation,state}') = 'stopped';
