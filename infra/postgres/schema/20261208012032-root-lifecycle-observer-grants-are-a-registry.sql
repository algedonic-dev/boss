-- Source-only registry for design 89530c55 / backlog 7bfa8db1: which
-- lifecycle observer principal may attest which registered harness adapters
-- (crates/core/boss-jobs/src/root_invocation/observer/postgres.rs,
-- PgObserverGrants). "The jobs API authenticates the observer and checks
-- that it is authorized for that adapter" — this is the "authorized" half.
--
-- It ships EMPTY and nothing in the tree writes it: an empty registry grants
-- nobody, so every attestation is refused as unauthorized. A grant names an
-- observer principal, and a new observer principal or credential is approved
-- under the credential boundary before it is installed (89530c55); the car
-- that writes the first row owes that approval and its audit fact.
--
-- A revocation is an UPDATE or DELETE of the observer's row. The filing
-- door reads every row FOR SHARE inside the transaction that retains an
-- attestation, so a revocation pending at filing is waited for and then
-- seen, and one issued after the read waits until the filing commits — the
-- attestation it then stops is re-judged at every later observation
-- (backlog a4325899, part 3).
CREATE TABLE root_lifecycle_observer_grants (
    observer TEXT PRIMARY KEY CHECK (octet_length(observer) BETWEEN 1 AND 256),
    adapters TEXT[] NOT NULL CHECK (
        cardinality(adapters) BETWEEN 1 AND 16
        AND array_position(adapters, NULL) IS NULL
    )
);
