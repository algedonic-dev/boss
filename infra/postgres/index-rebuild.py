#!/usr/bin/env python3
"""Rebuild ONE damaged index of the live database, once, under a signed plan.

WHY (backlog 8eb77136, design 61132475, car 2; David, 2026-12-25: yes). An
index is a sorted copy made from its table, so a damaged one can be made
again and nothing is lost. The one of 2026-12-24 was, by hand, from a Mac.
database-integrity.py, beside this, finds the damage; this repairs one of
what it found, and judges it with the same code.

  index-rebuild.py --plan <schema.index> <facts>   only reads; exit 0 with a plan
  index-rebuild.py <schema.index> <sha256> <facts> rebuilds it, once

THE PLAN IS ITS BYTES. Its sha256 is what the passkey signs, so nothing in it
moves by itself. Sizes do, however they are rounded: a live table grows while
a plan waits for a person, and David's signature of 2026-12-31 was refused for
one that had gone from 710 MB to 720. So they are said beside the plan, and it
holds the rule for the disk instead. The rebuild renders the plan again and does
nothing unless it is the same, so whatever moved since the signature, down to
the index's own file, refuses it. A rebuilt index passes the check, and that
refuses a second use. The newest backup is said beside the plan and is not in
it: one finishes every night, and that is no reason to sign again.

IT ASKS WHETHER EVERY ROW IS IN THE INDEX. Two of the four damaged indexes of
2026-12-27 were sorted correctly and lacked one row, which only that question
finds. Without it they would be refused here as healthy.

IT BLOCKS NO WRITER. REINDEX CONCURRENTLY lets reads and writes go on, but it
holds a lock that a schema change on the same table waits for, and every
writer then waits behind that change. So while it runs, any session found
waiting for it makes the rebuild stop itself. It also starts no rebuild while
a schema change is owed or running, or while a transaction has been open for a
minute: it has to wait for every transaction already open.

A UNIQUE INDEX WHOSE TABLE HOLDS TWO ROWS WITH ONE KEY cannot be built, and a
damaged index may have let the second one in. The passkey of 2026-12-29 was
spent on finding that out. So the plan looks for such rows itself, without the
index, and refuses with every key and the place of its rows; for the event
outbox it also says what became of each event, which is what a repair of the
table has to know. Only a very large table is not looked through, and the plan
says so: for that one Postgres refuses the new
copy (23505) and leaves the old index as it was. That copy, and the one of
any rebuild that is stopped, stays behind marked not valid; the report names
it. The next plan of the same index names it too, and what is signed removes
it first. It holds nothing its table does not, and no query uses it.

Exit 0 is a plan, or a rebuild whose index was read back and passes. 78 is a
refusal that changed nothing. 1 is an answer that could not be had, or a
rebuild that is not proven; it says which.
"""

import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import time
import uuid

_spec = importlib.util.spec_from_file_location("database_integrity", Path(__file__).with_name("database-integrity.py"))
base = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(base)
psql, Failed = base.psql, base.Failed

ME = "index-rebuild"
NAME = re.compile(r"([a-z_][a-z0-9_]{0,62})\.([a-z_][a-z0-9_]{0,62})")
# What REINDEX CONCURRENTLY calls the copy it is making and the one it sets aside.
COPY_OF = re.compile(r"_cc(?:new|old)[0-9]*\"?$")
# Objects under this number are the ones initdb made.
FIRST_OF_OURS = 16384
# migrate.sh's two advisory locks: the boot's, and the one its optional
# indexes take after the start. Held equal to it by
# a_damaged_index_is_rebuilt_once.rs.
MIGRATING = (477201126, 477201127)
# The new copy, the sort it is made with and its write-ahead log are each about
# the size of the index; and what stays free beyond them.
COPIES = 3
KEEP = 5 * 10**9
# One wait of the rebuild for another transaction. It blocks nobody meanwhile.
WAIT = 600
# One wait of a copy's removal for its table. Readers and writers wait behind it.
COPY_WAIT = 2
# A table above this is not looked through for two rows with one key: that
# sorts every key it holds, on the database's own disk.
LOOK = 2 * 10**9
# How many such keys, and rows of one key, a refusal names.
KEYS, ROWS = 20, 8
# How long the relay keeps a delivered row (DEFAULT_OUTBOX_RETENTION), and a
# day for its hourly pass to have come by.
OUTBOX_KEPT_DAYS = 8
# Kept back from the rebuild's time to check the index again.
RECHECK = 300
POLL = 2

TARGET = """
SELECT c.oid, quote_ident(n.nspname)||'.'||quote_ident(c.relname), c.relkind, c.relpersistence, am.amname,
       i.indisunique, i.indisprimary, i.indisexclusion, i.indisvalid AND i.indisready, c.relfilenode,
       pg_relation_size(c.oid), pg_get_indexdef(c.oid),
       t.oid, quote_ident(tn.nspname)||'.'||quote_ident(t.relname), pg_relation_size(t.oid),
       current_setting('block_size'), ta.amname, t.relkind, tn.nspname,
       coalesce(p.oid::text, ''), coalesce(quote_ident(pn.nspname)||'.'||quote_ident(p.relname), ''),
       coalesce(pn.nspname, '')
  FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
  JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_am am ON am.oid = c.relam
  JOIN pg_class t ON t.oid = i.indrelid JOIN pg_namespace tn ON tn.oid = t.relnamespace
  LEFT JOIN pg_am ta ON ta.oid = t.relam
  LEFT JOIN pg_class p ON t.relkind = 't' AND p.reltoastrelid = t.oid
       AND p.relkind = 'r' AND p.relpersistence = 'p'
  LEFT JOIN pg_namespace pn ON pn.oid = p.relnamespace
 WHERE n.nspname = :'schema' AND c.relname = :'name'"""
FIELDS = ("oid", "name", "relkind", "kept", "am", "unique", "primary", "exclusion", "usable", "file", "size",
          "definition", "table", "table_name", "table_size", "block", "table_am", "table_kind", "table_schema",
          "owner_oid", "owner_name", "owner_schema")

BUSY = f"""
SELECT 'a schema change is running (session '||pid||')' FROM pg_locks
 WHERE locktype = 'advisory' AND granted AND classid = 0 AND objsubid = 1 AND objid IN {MIGRATING}
   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
UNION ALL SELECT 'another index is being built (session '||pid||')' FROM pg_stat_progress_create_index
 WHERE datname = current_database()
UNION ALL SELECT coalesce(nullif(application_name, ''), 'a program that gives no name')
       ||' has a transaction open since '||to_char(xact_start AT TIME ZONE 'UTC', 'HH24:MI:SS"Z"')
       ||' (session '||pid||')' FROM pg_stat_activity
 WHERE datname = current_database() AND backend_type = 'client backend' AND pid <> pg_backend_pid()
   AND xact_start < now() - make_interval(secs => %d)"""

# The sessions that wait for a lock the rebuild holds.
WAITING = """
SELECT coalesce(nullif(a.application_name, ''), 'a program that gives no name')||' (session '||a.pid||')'
  FROM pg_stat_activity a
 WHERE a.wait_event_type = 'Lock' AND a.backend_type = 'client backend' AND EXISTS (
       SELECT 1 FROM pg_stat_activity r WHERE r.application_name = :'app' AND r.datname = current_database()
          AND r.pid = ANY(pg_blocking_pids(a.pid)))"""
OURS = "FROM pg_stat_activity WHERE application_name = :'app' AND datname = current_database() " \
       "AND backend_type = 'client backend'"


class Refused(Exception):
    """This plan or this rebuild may not be; nothing was changed."""


class Unanswered(Exception):
    """A question that could not be answered, so there is no plan."""


def say(line):
    print(f"{ME}: {line}", file=sys.stderr, flush=True)


def about(size):
    """A size to two figures, for a person to read."""
    if size < 10**6:
        return "under 1 MB"
    power = 10 ** (len(str(size)) - 2)
    size = (size + power // 2) // power * power
    unit, name = next((u, n) for u, n in ((10**9, "GB"), (10**6, "MB")) if size >= u)
    return "about " + f"{size / unit:.1f}".removesuffix(".0") + f" {name}"


def target(index):
    schema, name = NAME.fullmatch(index).groups()
    rows = psql(TARGET, 30, schema=schema, name=name)
    if not rows:
        return None
    if len(rows) != 1:
        raise Unanswered(f"the catalog did not name a single owner for {index}")
    found = dict(zip(FIELDS, rows[0], strict=True))
    for key in ("oid", "table", "size", "table_size", "block"):
        found[key] = int(found[key])
    return found


def standing(index):
    schema, name = NAME.fullmatch(index).groups()
    rows = psql("SELECT c.oid, i.indisvalid AND i.indisready FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid "
                "JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = :'schema' AND c.relname = :'name'",
                30, schema=schema, name=name)
    return dict(zip(("oid", "usable"), rows[0], strict=True)) if rows else None


def not_valid(table):
    """The indexes of a table that Postgres marks not valid, by OID."""
    return dict(psql("SELECT c.oid, quote_ident(n.nspname)||'.'||quote_ident(c.relname) FROM pg_index i "
                     "JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_namespace n ON n.oid = c.relnamespace "
                     f"WHERE i.indrelid = {table} AND NOT (i.indisvalid AND i.indisready)", 30))


def copies(index):
    """What unfinished rebuilds of this index left behind, by OID."""
    base_name = COPY_OF.sub("", index["name"]).strip('"')
    return {oid: name for oid, name in sorted(not_valid(index["table"]).items(), key=lambda left: left[1])
            if oid != str(index["oid"]) and COPY_OF.search(name) and COPY_OF.sub("", name).strip('"') == base_name}


def removal(oid, copy, index):
    """Drop the signed copy and no other object, or nothing.

    A name is looked up when the statement runs, after the plan was read. So
    it is one transaction: with the table locked no copy can become usable,
    and unless the signed object is the one that went, all of it is undone.
    DROP INDEX CONCURRENTLY cannot be part of a transaction.

    LOCK TABLE refuses a TOAST table, so for one its owner is locked: every
    write of a long value goes through the owner. DROP INDEX then locks the
    TOAST table itself.

    A quoted name may hold any text, the mark that ends the block too, so the
    mark is one that is nowhere in it.
    """
    body = f""" BEGIN
  PERFORM set_config('lock_timeout', '{COPY_WAIT}s', true);
  LOCK TABLE {index['owner_name'] or index['table_name']} IN ACCESS EXCLUSIVE MODE;
  IF NOT EXISTS (SELECT 1 FROM pg_index WHERE indexrelid = {oid} AND indrelid = {index['table']}
                    AND NOT (indisvalid AND indisready)) THEN
    RAISE EXCEPTION 'object {oid} is no longer an unfinished copy';
  END IF;
  DROP INDEX {copy};
  IF EXISTS (SELECT 1 FROM pg_class WHERE oid = {oid}) THEN
    RAISE EXCEPTION 'that name is another index now, not object {oid}';
  END IF;
END """
    mark = "$remove$"
    while mark in body:
        mark = mark[:-1] + "_$"
    return f"DO {mark}{body}{mark}"


def still_there(oid):
    return psql(f"SELECT count(*) FROM pg_class WHERE oid = {oid}", 10)[0][0] != "0"


def backup(jobs):
    """The newest finished backup among the packets on stdin."""
    if not isinstance(jobs, list) or not jobs:
        raise Unanswered("no recorded backup could be read")
    done = [(m["closed_at"], job["id"]) for job in jobs
            if (m := job.get("metadata") or {}).get("outcome") == "completed" and m.get("closed_at")]
    if not done:
        return f"NONE of the last {len(jobs)} recorded backups finished"
    at, packet = max(done)
    return f"{at[:19]}Z (packet {packet})"


def outbox_row(index, damage):
    """Whether the event of an outbox row the index lacks was delivered.

    The relay marks a row delivered by its number. A row the index lacks may
    not have been marked, and one that was not may be delivered again.
    """
    missing = re.search(r"heap tuple \((\d+),(\d+)\) from table", damage)
    if index["table_name"] != "public.event_outbox" or not missing:
        return []
    place = "({},{})".format(*missing.groups())
    rows = psql("SELECT id, coalesce(to_char(delivered_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), 'never'), "
                f"dead_lettered_at IS NOT NULL FROM public.event_outbox WHERE ctid = '{place}'::tid", 60)
    if not rows:
        return [f"outbox row {place}: no longer there"]
    number, delivered, dead = rows[0]
    return [f"outbox row {place}: event {number}, delivered: {delivered}"
            + ("" if delivered != "never" else ", set aside as undeliverable" if dead == "t"
               else ". It may be delivered again, before or after this rebuild")]


def twice(index, seconds):
    """How many keys more than one row holds, and the first of them, as
    (key, places), read without any index."""
    parts = psql("SELECT pg_get_indexdef(i.indexrelid, k, true), coalesce(pg_get_expr(i.indpred, i.indrelid, true), ''), "
                 "i.indnullsnotdistinct FROM pg_index i, generate_series(1, i.indnkeyatts) k "
                 f"WHERE i.indexrelid = {index['oid']} ORDER BY k", 30)
    # The catalog's own words for its own columns, as in the definition above.
    keys = [f"({key})" for key, _, _ in parts]
    where = [f"({parts[0][1]})"] if parts[0][1] else []
    if parts[0][2] != "t":
        where += [f"{key} IS NOT NULL" for key in keys]
    rows = psql(f"SELECT count(*) OVER (), concat_ws(', ', {', '.join(f'{key}::text' for key in keys)}), "
                f"array_to_string((array_agg(ctid::text ORDER BY ctid))[1:{ROWS}], ' ') FROM {index['table_name']}"
                + (f" WHERE {' AND '.join(where)}" if where else "")
                + f" GROUP BY {', '.join(keys)} HAVING count(*) > 1 ORDER BY {', '.join(keys)} LIMIT {KEYS}", seconds)
    return int(rows[0][0]) if rows else 0, [(key, places.split(" ")) for _, key, places in rows]


def outbox_twice(found, seconds):
    """What became of each event whose number another event also has."""
    places = ",".join(f'"{place}"' for _, rows in found for place in rows)
    at = "coalesce(to_char({} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), 'never')".format
    # audit_log is far too large to read whole; its index on event_id is asked.
    rows = psql(f"SELECT o.id, o.ctid, o.event_id, o.kind, {at('o.created_at')}, {at('o.delivered_at')}, "
                "o.dead_lettered_at IS NOT NULL, EXISTS (SELECT 1 FROM public.audit_log a WHERE a.event_id = o.event_id "
                "AND a.timestamp = o.timestamp AND a.source = o.source AND a.kind = o.kind AND a.payload = o.payload) "
                f"FROM public.event_outbox o WHERE o.ctid = ANY('{{{places}}}'::tid[]) ORDER BY o.id, o.ctid",
                seconds, scans="")
    lines = [f"  {number} at {place}: event {event}, {kind}, written {made}, delivered: {sent}"
             + (", set aside as undeliverable" if dead == "t" else "")
             + (", the same event is in the audit log" if logged == "t" else ", NOT in the audit log as it stands here")
             for number, place, event, kind, made, sent, dead, logged in rows]
    top, following, overdue, first, last = psql(
        "SELECT max(id), (SELECT last_value FROM public.event_outbox_id_seq), count(*) FILTER (WHERE late), "
        "min(id) FILTER (WHERE late), max(id) FILTER (WHERE late) FROM (SELECT id, delivered_at < now() - "
        f"make_interval(days => {OUTBOX_KEPT_DAYS}) AS late FROM public.event_outbox) o", seconds)[0]
    lines.append(f"  the highest number in the table is {top}, and the last one given out is {following}")
    lines.append(f"  {overdue} delivered rows are past the week they are kept"
                 + (f", numbers {first} to {last}" if overdue != "0" else ""))
    return lines


def plan(index, args, deadline):
    """The plan's bytes and the index it names, or why there is none."""
    def seconds():
        left = int(deadline - time.monotonic())
        if left < 1:
            raise Unanswered("the time to read the index and its table in was over")
        return min(left, 300)

    if not NAME.fullmatch(index):
        raise Refused("the index must be given as schema.name, in small letters, digits and underscores")
    found = target(index)
    if not found:
        raise Refused(f"this database has no index {index}")
    name = found["name"]
    toast = name.startswith("pg_toast.")
    if (min(found["oid"], found["table"]) < FIRST_OF_OURS
            or (not toast and name.startswith(("pg_", "information_schema.")))):
        raise Refused(f"{name} belongs to Postgres itself; the rebuild door does not touch it")
    if COPY_OF.search(name) and found["usable"] != "t":
        raise Refused(f"{name} is the copy an unfinished rebuild left behind: it is to be removed, not rebuilt, "
                      "and the rebuild of the index it was to replace removes it")
    if toast:
        if (found["table_kind"] != "t" or found["table_schema"] != "pg_toast"
                or int(found["owner_oid"] or 0) < FIRST_OF_OURS
                or found["owner_schema"].startswith("pg_")
                or found["owner_schema"] == "information_schema"):
            raise Refused(f"{name} has no eligible owner table in this database")
        if found["usable"] != "t":
            raise Refused(f"{name} is an unusable TOAST index; Postgres does not rebuild it concurrently")
    if (found["relkind"], found["kept"], found["am"], found["exclusion"], found["table_am"]) != (
            "i", "p", "btree", "f", "heap"):
        raise Refused(f"{name} is not an ordinary B-tree index of an ordinary table, which is all the check can read")

    # What would make it wait, or make something wait for it.
    busy = [f"schema file {n} is not applied yet" for n in base.unrecorded(args.schema)[:1]]
    busy += [row[0] for row in psql(BUSY % args.old_seconds, 30)]
    if busy:
        raise Refused(f"not now, the rebuild would have to wait or be waited for: {base.few(busy)}. Ask again later")

    # One that was never finished says nothing of the size it will have. The
    # plan says in words which of the two was measured.
    size, measure = found["size"], "the size of the index"
    if found["usable"] != "t":
        size = max(found["size"], found["table_size"])
        measure = "the size of the index or of its table, whichever is larger, as Postgres marks this index not valid"
    if args.free_bytes < COPIES * size + KEEP:
        raise Refused(f"not enough free disk: {about(args.free_bytes)} is free beside the database, and this needs "
                      f"{about(COPIES * size)} and must leave {about(KEEP)}")
    say(f"now: the index is {about(found['size'])}, its table {about(found['table_size'])}; the rebuild may need "
        f"{about(COPIES * size)}, and {about(args.free_bytes)} is free")
    start = base.started()
    began = base.dt.datetime.fromisoformat(start).timestamp()
    if abs(began - args.server_start) > 60:
        raise Unanswered("the disk that was measured belongs to a database started at another time than this one")

    shown, damage = base.shown_as("index", name), []
    if found["usable"] != "t":
        damage.append(f"{shown} unusable: Postgres marks this index not valid, so no query uses it")
    else:
        say(f"checking {name}, and whether every row of {found['table_name']} is in it")
        said = base.one(shown, f"SELECT bt_index_check({found['oid']}::regclass, true)", seconds(), damage.append,
                        f"pg_index WHERE indexrelid = {found['oid']}")
        if said == "ok":
            raise Refused(f"{name} passes the check, and every row of {found['table_name']} is in it: "
                          "a sound index is not rebuilt")
        if said != "damaged":
            raise Unanswered(f"the index could not be checked: {said}")
    say(f"checking the table {found['table_name']}")
    under = base.shown_as("table", found["table_name"])
    bad = []
    said = base.heap(found["table"], under, found["table_size"] // found["block"], seconds(), bad.append)
    if bad:
        raise Refused(f"the table underneath is damaged, and a rebuild would copy that: {base.excerpt(bad[0])}")
    if said != "ok":
        raise Unanswered(f"the table underneath could not be checked: {said}")

    unique, looked = found["unique"] == "t", found["table_size"] <= args.look_bytes
    if unique and looked:
        say(f"looking for two rows of {found['table_name']} with one key")
        many, pairs = twice(found, seconds())
        if many:
            lines = [f"  ({key}) is held by the rows at {' '.join(places)}" for key, places in pairs]
            if found["table_name"] == "public.event_outbox":
                lines += outbox_twice(pairs, seconds())
            raise Refused(f"{found['table_name']} holds {many} keys of {name} more than once, so a unique index cannot "
                          f"be built from it. Which row is right is a person's to say; the first {len(pairs)}:\n"
                          + "\n".join(lines))

    found["copies"] = copies(found)
    remove = [f"DROP INDEX {copy} (object {oid}), first: an earlier rebuild left this copy unfinished. Postgres marks "
              f"it not valid and no query uses it. Reads and writes of the table wait while it goes, and it gives up "
              f"after {COPY_WAIT} seconds without the table. If that name is another object by then, nothing is removed."
              for oid, copy in found["copies"].items()]

    kind = "primary key" if found["primary"] == "t" else "unique" if found["unique"] == "t" else "not unique"
    database = psql("SELECT current_database()", 10)[0][0]
    double = [] if not unique else [
        "It is unique, and no two rows of the table have one key. If one is written meanwhile, the rebuild fails and "
        "the damaged index stays." if looked else
        "It is unique. The table is too large to look through for two rows with one key: if it holds them, the "
        "rebuild fails and the damaged index stays."]
    lines = [
        "plan: rebuild-a-damaged-index",
        f"database: {database}, running since {start}",
        f"index: {name} ({kind}; object {found['oid']}, file {found['file']})",
        f"table: {found['table_name']} (object {found['table']})",
        *([f"TOAST owner: {found['owner_name']} (object {found['owner_oid']})"] if toast else []),
        f"definition: {found['definition']}",
        "",
        "== the damage ==",
        *damage,
        *outbox_row(found, damage[0]),
        "The table underneath passes its check." + (
            "" if toast else " Its long values, which Postgres keeps apart, were not read."),
        "",
        "== disk ==",
        f"The rebuild may need {COPIES} times {measure}, with {about(KEEP)} left over. There was room when "
        "this was read; it is measured again before the rebuild, and without room nothing is rebuilt.",
        "",
        "== what can make it wait ==",
        "It waits for every transaction already open when it starts, 10 minutes for each at most. None was open for "
        "over a minute when this was read, no schema change was owed or running, and no other index was being built. "
        "It does not start while one is, which includes the nightly audit check and the nightly backup.",
        "Nothing waits for it: if a schema change or another session needs its lock, the rebuild stops and gives way.",
        "",
        "== the act this plan authorises ==",
        *remove,
        f"REINDEX INDEX CONCURRENTLY {name}, ONCE, in 30 minutes at most. Reads and writes go on meanwhile.",
        *double,
        "Then the index is checked again, with its rows; only a pass is success. If it stops or fails, the damaged "
        "index stays in use and the report names any unfinished copy to remove.",
    ]
    return "\n".join(lines) + "\n", found


def stop(app):
    psql("SELECT pg_cancel_backend(pid) " + OURS, 10, app=app)


def run(statement, app, seconds):
    """Run the one statement; None when it ended well, or why it did not."""
    env = {**os.environ, "PGAPPNAME": app, "PGCONNECT_TIMEOUT": "10",
           "PGOPTIONS": f"-c lock_timeout={WAIT}s -c statement_timeout={seconds}s"}
    ends, blind, why, told = time.monotonic() + seconds + 15, 0, None, time.monotonic()
    with tempfile.TemporaryFile("w+") as errors:
        # Its own process group: the enclosing timeout's signal is this
        # program's to answer, by asking the server to stop.
        child = subprocess.Popen(base.client(), stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=errors,
                                 env=env, text=True, start_new_session=True)
        try:
            # The name in it is the catalog's own, already quoted by quote_ident.
            child.stdin.write(f"{statement};\n")
            child.stdin.close()
            while child.poll() is None:
                time.sleep(POLL)
                if time.monotonic() - told > 60:
                    told = time.monotonic()
                    say("still at it")
                try:
                    waiting = [row[0] for row in psql(WAITING, 10, app=app)]
                    blind = 0
                except Failed as error:
                    waiting, blind = [], blind + 1
                    if blind == 3:
                        why = f"nobody could see whether it blocked a writer ({base.excerpt(str(error))})"
                        break
                if waiting:
                    why = f"it gave way to {base.few(waiting)}, which waited for it"
                    break
                if time.monotonic() > ends:
                    why = "its time was over"
                    break
        except (base.Interrupted, OSError) as error:
            why = str(error)
        # The stop is not itself stopped half way: `timeout -k` ends this
        # program if the server never answers.
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
        if child.poll() is None:
            try:
                stop(app)
                child.wait(30)
            except (Failed, subprocess.TimeoutExpired) as error:
                why = f"{why}; the server did not confirm that it stopped ({base.excerpt(str(error))})"
                child.kill()
                child.wait()
        signal.signal(signal.SIGTERM, base.interrupt)
        errors.seek(0)
        stderr = errors.read()
    if child.returncode == 0:
        return None
    error = base.refusal(child.returncode, stderr)
    if error.state == "23505":
        return ("the table holds two rows with the same key, so a unique index cannot be built from it. "
                f"Which row is right is a person's to say ({base.excerpt(error.words)})")
    return why or f"Postgres refused it ({error.state or 'no code'}: {base.excerpt(error.words)})"


def rebuild(index, args, deadline):
    text, before = plan(index, args, deadline - RECHECK)
    now = hashlib.sha256(text.encode()).hexdigest()
    if now != args.sha256:
        sys.stderr.write(text)
        raise Refused(f"the plan as it stands (above) is {now}, not the signed {args.sha256}: something it names "
                      "changed. Nothing was rebuilt; ask for a new plan")
    seconds = int(deadline - time.monotonic()) - RECHECK
    if seconds < 60:
        raise Refused("the checks left no time to rebuild in; nothing was rebuilt")
    sys.stdout.write(text + "\n")
    app = f"{ME}-{uuid.uuid4().hex[:16]}"
    for oid, copy in before["copies"].items():
        say(f"the signed plan still holds; removing the unfinished copy {copy}")
        why = run(removal(oid, copy, before), app, seconds)
        if why or still_there(oid):
            say(f"FAILED, not proven: the unfinished copy {copy} is not removed: {why or 'it is still there'}. "
                f"{before['name']} was not touched")
            return 1
        print(f"removed: {copy}", flush=True)
        seconds = int(deadline - time.monotonic()) - RECHECK
    if seconds < 60:
        say("FAILED, not proven: removing the unfinished copies left no time to rebuild in; the old index is still in place")
        return 1
    left_before = not_valid(before["table"])
    say(f"the signed plan still holds; rebuilding {before['name']}, {seconds} s at most")
    why = run(f"REINDEX INDEX CONCURRENTLY {before['name']}", app, seconds)

    # The statement's own answer is not the effect: read what stands now. Only
    # the catalog: asking for a size would wait behind whoever it gave way to.
    try:
        after = standing(index)
        left = [name for oid, name in not_valid(before["table"]).items()
                if oid not in left_before and not (after and oid == after["oid"])]
        running = psql("SELECT count(*) " + OURS, 10, app=app)[0][0] != "0"
    except (Failed, base.Interrupted) as error:
        say(f"FAILED, not proven: {why or 'the rebuild ended'}, and what stands now could not be read: "
            f"{base.excerpt(str(error))}. Look for an index of {before['table_name']} that is not valid")
        return 1
    stands = ("the index is gone" if not after else "the old index is still in place" if after["oid"] == str(before["oid"])
              else "a new index is in its place")
    if running:
        stands += "; the rebuild is STILL RUNNING on the server"
    if left:
        stands += f"; unfinished copy left behind, to be removed: {base.few(left)}"
    if why is None and after and after["oid"] != str(before["oid"]):
        seen = []
        try:
            said = "Postgres marks it not valid" if after["usable"] != "t" else base.one(
                base.shown_as("index", before["name"]), f"SELECT bt_index_check({after['oid']}::regclass, true)",
                max(10, int(deadline - time.monotonic())), seen.append, f"pg_index WHERE indexrelid = {after['oid']}")
        except base.Interrupted as error:
            said = str(error)
        if said == "ok" and not left:
            print(f"rebuilt: {before['name']} is object {after['oid']}, was {before['oid']}")
            print(f"read-back passed: {index}", flush=True)
            return 0
        if said != "ok":
            why = f"the new index does not pass the check: {seen[0] if seen else said}"
    say(f"FAILED, not proven: {why or 'the rebuild ended and did not finish'}. {stands}")
    return 1


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--plan", action="store_true", help="render the plan and change nothing")
    parser.add_argument("index")
    parser.add_argument("sha256", nargs="?")
    parser.add_argument("--free-bytes", type=int, required=True, help="free on the database's own volume")
    parser.add_argument("--server-start", type=int, required=True, help="when the server on that volume started")
    parser.add_argument("--seconds", type=int, required=True, help="for all of it")
    parser.add_argument("--old-seconds", type=int, default=60, help="how long a transaction may have been open")
    parser.add_argument("--look-bytes", type=int, default=LOOK, help="the largest table looked through for double keys")
    parser.add_argument("--schema", type=Path, default=Path(__file__).with_name("schema"))
    args = parser.parse_args()
    if args.plan == bool(args.sha256) or not re.fullmatch(r"[0-9a-f]{64}", args.sha256 or "0" * 64):
        parser.error("either --plan, or the sha256 of the signed plan")
    signal.signal(signal.SIGTERM, base.interrupt)
    deadline = time.monotonic() + args.seconds
    try:
        try:
            args.backup = backup(json.load(sys.stdin).get("data"))
        except (ValueError, AttributeError, KeyError, TypeError) as error:
            raise Unanswered(f"the recorded backups could not be read: {error}") from None
        say(f"newest finished backup: {args.backup}")
        if not args.plan:
            return rebuild(args.index, args, deadline)
        text, _ = plan(args.index, args, deadline)
    except Refused as why:
        say(f"REFUSED: {why}")
        return 78
    except (Unanswered, base.Interrupted) as why:
        say(f"CANNOT ANSWER: {why}. Nothing was changed")
        return 1
    except Failed as error:
        say(f"CANNOT ANSWER: the database refused a read ({error.state or 'no code'}: {base.excerpt(error.words)}). "
            "Nothing was changed")
        return 1
    sys.stdout.write(text)
    sys.stdout.flush()
    print(f"plan-sha256: {hashlib.sha256(text.encode()).hexdigest()}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main())
