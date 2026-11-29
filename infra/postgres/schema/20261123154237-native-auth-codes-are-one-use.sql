-- Native browser-to-app handoff (a6811b70, Q1/Q2 decided by David;
-- source702eb491). These are ephemeral code grants, not session rows.
-- Only a SHA256 digest of the random code is stored, never its verifier.
-- The signed grant has a purpose-separated MAC under the current session
-- key, so rotating that key also invalidates an outstanding code.
--
-- Consuming a code keeps a tombstone until its signed pending handoff
-- expires: a replay of complete cannot issue a second code after redeem.
-- Issuance prunes only expired handoffs; immutable outbox facts remain.
CREATE TABLE IF NOT EXISTS native_auth_codes (
    code_hash TEXT PRIMARY KEY CHECK (code_hash ~ '^[0-9a-f]{64}$'),
    handoff TEXT NOT NULL UNIQUE CHECK (octet_length(handoff) BETWEEN 1 AND 128),
    grant_value TEXT NOT NULL CHECK (octet_length(grant_value) BETWEEN 1 AND 32768),
    retain_until BIGINT NOT NULL CHECK (retain_until >= 0),
    consumed BOOLEAN NOT NULL DEFAULT false
);
CREATE INDEX IF NOT EXISTS native_auth_codes_expiry ON native_auth_codes(retain_until);

INSERT INTO event_kinds(kind_pattern, source, description, suffix_domain) VALUES
('auth.native.code_issued', 'gateway', 'A signed browser handoff issued its one-time native code: employee, registered client and version, tier and code expiry. Staged in the code transaction. Never the code, verifier, pending cookie or session value', NULL),
('auth.native.session_redeemed', 'gateway', 'A consumed native code and matching S256 verifier authorized a fresh boss_session: employee, registered client and version, tier, elevation instant and bounded expiry. Recorded before the session leaves the gateway. Never the code, verifier or session value', NULL)
ON CONFLICT(kind_pattern) DO NOTHING;
