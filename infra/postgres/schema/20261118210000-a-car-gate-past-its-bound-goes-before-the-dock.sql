-- 20261118210000-a-car-gate-past-its-bound-goes-before-the-dock.sql —
-- the delivery policy learns how long a car gate may wait behind the
-- dock (backlog 7c2ad89b).
--
-- The dock's re-gates stand ahead of every car gate in the gate line
-- (design 42279fb2 D3), and nothing aged that order. With three bays and
-- a train an hour, every landing refilled the front with fresh dock
-- claims: on 2026-11-18 car gate 476673fa (UI step 1, urgent) waited
-- 17:07Z to about 19:20Z while five dock re-gates and a train gate took
-- bays ahead of it, and its re-gate 8df30bcc (queued 20:16Z) was passed
-- again by dock re-gates at 20:22Z and 20:34Z. Past this many minutes in
-- line a car gate goes before the dock; a waiting train still goes
-- first (design 1e787fc2).
--
-- ADD COLUMN with a DEFAULT so every existing row carries the bound the
-- compiled fallback does (`boss_jobs::delivery::DEFAULT_CAR_GATE_AGE_
-- BOUND_MINS`, which the conductor's `DeliveryPolicy::compiled()` reads),
-- and the CHECK every budget on this table has. The bundle declares it
-- from train-conductor v13.

ALTER TABLE delivery_policy
    ADD COLUMN IF NOT EXISTS car_gate_age_bound_mins INT NOT NULL DEFAULT 120
        CHECK (car_gate_age_bound_mins > 0);
