-- 20261203230000-the-gates-keep-a-queue-floor.sql — the delivery policy
-- learns how many cars should always wait in front of the gates (backlog
-- 9dbac3e7; fb016721, David 2026-12-03: "we like to have at least a few
-- cars always waiting", 3 to start, his to tune).
--
-- Read at 20:17Z on 2026-12-03, 2 of 3 gate bays ran with nothing queued
-- and 2 of 4 builder slots were in use while about 1,300 build steps were
-- ready: the gates, the factory's testing constraint, starved while work
-- waited, and nothing but an operator's eye said so. `/api/yard/status`
-- serves the floor as `policy.gate_queue_floor` and against the cars
-- waiting as `gates.floor` ("queue N / floor F"). Nothing starts a build
-- by it yet; the refill reaction is the following car of 9dbac3e7.
--
-- ADD COLUMN with a DEFAULT so every existing row carries the floor
-- (`boss_jobs::delivery::DEFAULT_GATE_QUEUE_FLOOR`), and the CHECK every
-- budget on this table has. The bundle declares it from train-conductor
-- v17.

ALTER TABLE delivery_policy
    ADD COLUMN IF NOT EXISTS gate_queue_floor INT NOT NULL DEFAULT 3
        CHECK (gate_queue_floor > 0);
