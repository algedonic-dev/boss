-- 20261126003000-an-owed-review-outranks-urgent-past-the-held-bound.sql —
-- the delivery policy learns how many held cars make a review owed on a
-- car outrank urgent builds (backlog 544984e5; design 3f6b579f D1 rule 2,
-- decided by David 2026-11-26).
--
-- From 18:56Z to 00:00Z on 2026-11-25 no train arrived and the held pile
-- rose from 25 cars to 30, while builder slots ran 3-4 of 4 on urgent
-- builds: `boss dispatch` refused every re-review URGENT FIRST because the
-- cars' items were standard. At or over this many held cars, the
-- urgent-first door judges a held car's review, or a landed car's
-- landed-review, as urgent work. `/api/yard/status` serves it beside the
-- pile it bounds, as `policy.held_review_bound`.
--
-- ADD COLUMN with a DEFAULT so every existing row carries the bound
-- (`boss_jobs::delivery::DEFAULT_HELD_REVIEW_BOUND`), and the CHECK every
-- budget on this table has. The bundle declares it from train-conductor
-- v16.

ALTER TABLE delivery_policy
    ADD COLUMN IF NOT EXISTS held_review_bound INT NOT NULL DEFAULT 10
        CHECK (held_review_bound > 0);
