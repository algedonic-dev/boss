-- 20261230104500-a-priority-band-may-lapse.sql — a band row says how
-- long a priority in it holds (design fe4a08fc D1, backlog 0e13e3b4).
--
-- NULL is a band whose priorities never lapse, which every row published
-- before this column means. The rows are the platform seed's to publish
-- (boss_jobs::priority_bands), critical.toml at version 2 first.
ALTER TABLE priority_bands
    ADD COLUMN IF NOT EXISTS expires_after_hours INT
        CHECK (expires_after_hours > 0);
