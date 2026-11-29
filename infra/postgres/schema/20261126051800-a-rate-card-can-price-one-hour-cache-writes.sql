-- Design 091e8034 adds a prospective one-hour cache write rate. A price
-- is attributable only with its dated provider source. Leave every
-- existing model and recorded run as it stands. Publishing this schema
-- does not declare any rates.
ALTER TABLE agent_rate_card
    ADD COLUMN IF NOT EXISTS cache_write_1h_usd_micros_per_mtok BIGINT,
    ADD COLUMN IF NOT EXISTS cache_write_1h_rate_source TEXT,
    ADD COLUMN IF NOT EXISTS cache_write_1h_rate_observed_on DATE;

ALTER TABLE agent_rate_card DROP CONSTRAINT IF EXISTS agent_rate_card_cache_write_1h_rate_check;
ALTER TABLE agent_rate_card ADD CONSTRAINT agent_rate_card_cache_write_1h_rate_check
    CHECK (
        num_nonnulls(
            cache_write_1h_usd_micros_per_mtok,
            cache_write_1h_rate_source,
            cache_write_1h_rate_observed_on
        ) = 0
        OR
        (
            cache_write_1h_usd_micros_per_mtok IS NOT NULL
            AND cache_write_1h_usd_micros_per_mtok >= 0
            AND cache_write_1h_rate_source IS NOT NULL
            AND cache_write_1h_rate_source LIKE 'https://_%'
            AND octet_length(cache_write_1h_rate_source) <= 2048
            AND cache_write_1h_rate_observed_on IS NOT NULL
        )
    );
