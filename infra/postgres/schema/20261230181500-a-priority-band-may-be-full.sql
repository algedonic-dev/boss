-- 20261230181500-a-priority-band-may-be-full.sql — a band row says how
-- many open backlog items it holds (design fe4a08fc D1, backlog 0e13e3b4).
--
-- NULL is a band with no limit, which every row published before this
-- column means. The rows are the platform seed's to publish
-- (boss_jobs::priority_bands), critical.toml at version 3 first.
ALTER TABLE priority_bands
    ADD COLUMN IF NOT EXISTS max_open INT
        CHECK (max_open > 0);
