-- One signed privilege change is written once (design 71f1113a D3 and D4;
-- backlog 844aa03d).
--
-- A change-a-privilege packet is approved once and may be asked for
-- twice: the dispatcher sends a delivery again when an answer is lost.
-- The packet's id goes on the audit row its write leaves, in the write's
-- own transaction, and is unique here, so a second ask finds that row and
-- answers with it. Every other policy write leaves it null.
ALTER TABLE policy_rule_audit ADD COLUMN IF NOT EXISTS packet_id TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS policy_rule_audit_packet
    ON policy_rule_audit (packet_id) WHERE packet_id IS NOT NULL;
