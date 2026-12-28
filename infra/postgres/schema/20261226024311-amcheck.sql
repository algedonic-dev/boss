-- 8eb77136, 2026-12-26: Postgres can check its own indexes and tables for
-- damage, and the check that runs after every database start
-- (infra/postgres/database-integrity.py) calls amcheck's functions for it.
-- Production already has it, added by hand during the repair of 2026-12-24;
-- this gives it to every database built from this directory. It ships with
-- PostgreSQL 16's contrib in the image every instance runs. It is not a
-- trusted extension, so this needs a superuser: every migrate.sh caller is
-- one (POSTGRES_USER, or sudo -u postgres).
CREATE EXTENSION IF NOT EXISTS amcheck;
