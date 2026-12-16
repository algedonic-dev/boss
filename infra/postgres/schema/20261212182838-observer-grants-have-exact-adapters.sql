-- Review a4325899 F4: admitting a malformed adapter would make the grant
-- reader refuse the whole registry. Match its UTF-8 byte bound and its
-- Rust str::trim whitespace set. The PostgreSQL observer fixture pins
-- the check to the reader for edge whitespace and byte-length boundaries.
CREATE FUNCTION root_lifecycle_observer_adapters_are_exact(adapters TEXT[])
RETURNS BOOLEAN
LANGUAGE SQL IMMUTABLE STRICT
SET search_path = pg_catalog
AS $$
    SELECT CASE
        WHEN cardinality(adapters) > 16 THEN FALSE
        ELSE NOT EXISTS (
            SELECT 1
            FROM unnest(adapters) AS grant_adapter(adapter)
            WHERE CASE
                WHEN octet_length(adapter) BETWEEN 1 AND 256 THEN
                    octet_length(btrim(adapter, U&'\0009\000A\000B\000C\000D\0020\0085\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\2028\2029\202F\205F\3000'))
                        <> octet_length(adapter)
                ELSE TRUE
            END
        )
    END
$$;

-- Check new writes without scanning or changing historical rows.
-- A historical invalid row continues to make the reader fail closed.
-- The normal migration transaction bounds its DDL lock wait.
ALTER TABLE root_lifecycle_observer_grants
    ADD CONSTRAINT root_lifecycle_observer_grants_exact_adapters
    CHECK (root_lifecycle_observer_adapters_are_exact(adapters)) NOT VALID;
