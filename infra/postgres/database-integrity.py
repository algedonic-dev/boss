#!/usr/bin/env python3
"""Check the live database's indexes and tables for damage. It only reads.

WHY (backlog 8eb77136, design 61132475). The database stopped uncleanly and
came back on 2026-12-24 with one damaged index. For three hours each batch of
rule firings failed to save, and a session reading logs was the only alarm.

WHEN. `--due` runs every five minutes and files nothing. It compares the
server's start time with the newest finished check on record and answers
OWED (75) or not (0): once after every start, and every seven days a pass that
also asks whether each table row is present in its indexes. It waits, saying
so, while a schema file is not yet recorded: a long read can time out a
deploy's schema change (backlog 78625ebd). A read that fails is exit 1, never
a wait; database-integrity.sh tries again and then says so on a packet.

HOW. `--check` gives each index and each slice of a table its own short
transaction with its own time limit, and gives up a lock after five seconds
rather than queue a schema change behind it. Whatever ran out of time, was
locked, or failed for any reason but damage is NOT CHECKED, and a check with
one of those is not finished: silence is not a pass. Its own questions of the
catalog read the tables and use no index, because the catalog's indexes are
among what it checks.

WHAT MOVES MEANWHILE (backlog 4217f324). The lists are read again after the
last object, up to TURNS times: what appeared is checked, so the index that
replaced another is read too, and what went away is counted and named. An
index that is not valid is damage unless a session is building it now; one
left behind by a build that failed has no such session.

WHAT IT PRINTS is the record retained by infra/boss-chore.sh:

  RED <object> <kind>: <Postgres's own words>    critical items, up to the detail cap
  RED check:overflow ...                        counts beyond the cap, with details in the pod log
  being built now and not checked: <n> (<names>)
  gone during the check: <n> (<names>)
  verdict: finished|unfinished start=<ts> rows=yes|no indexes=<n> tables=<n> … gone=<n>

NOT COVERED, and said in each report: indexes that are not B-trees, which
amcheck in this Postgres cannot read, and every other database.
"""

import argparse
import datetime as dt
import itertools
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import time
from urllib.parse import quote

KIND = "maintenance-database-integrity"
OWED = 75
WEEK = dt.timedelta(days=7)
# A start whose check did not finish is tried again, but not every tick: a
# pass reads the whole database.
RETRY = dt.timedelta(hours=1)
# 1 GiB of table to a transaction: 131,072 pages of 8 KiB.
SLICE = 131072
LOCK = "5s"
# How often what appeared during the check is checked before the rest of it
# is said to be unread.
TURNS = 3
# Seconds between the two looks that call an index unusable.
SECOND_LOOK = 1
# A catalog index that lost one entry answers that a broken index is gone,
# and the check then finished with nothing found (landed review c0e730d2).
# The planner picks that index once the schema is large, so no question here
# may use one.
NO_INDEX = "-c enable_indexscan=off -c enable_indexonlyscan=off -c enable_bitmapscan=off"
# Leave room for the verdict and the two check-wide alarms inside
# boss-chore.sh's 48,000-character verdict budget, even with long names.
DAMAGE_DETAILS = 24
MISSED_DETAILS = 1
# SQLSTATEs that say the object is damaged: data_corrupted, index_corrupted.
DAMAGE = {"XX001", "XX002"}
# The object changed between the list and its turn, so the next list says what
# became of it: undefined table or object, an index no longer valid (a rebuild
# set it aside), a table with fewer pages than it had.
MOVED = {"42P01", "42704", "0A000", "22023"}
VERDICT = re.compile(r"^verdict: (finished|unfinished) start=(\S+) rows=(yes|no) ", re.M)
STARTED = re.compile(r"^check started: start=(\S+) rows=(yes|no)$", re.M)
# database-integrity.sh records a tick that could not tell whether a check is
# owed. No check ran, so it holds none back.
UNREAD = re.compile(r"^RED check:unread ", re.M)

# Both lists read the catalog alone: asking a relation its size waits for its
# lock, so one locked table would leave every other object unread.
#
# The last column is whether a session is building the index now. The progress
# view names one index at a time, while REINDEX CONCURRENTLY makes a second
# copy of each index of a table and then sets the first ones aside; it holds
# this lock on every one of them until it ends, and an error releases it.
INDEXES = """
SELECT c.oid, quote_ident(n.nspname)||'.'||quote_ident(c.relname), am.amname,
       i.indisvalid AND i.indisready,
       c.oid IN (SELECT index_relid FROM pg_stat_progress_create_index WHERE datname = current_database()
                 UNION ALL
                 SELECT l.relation FROM pg_locks l JOIN pg_stat_progress_create_index p USING (pid)
                  WHERE p.datname = current_database() AND l.database = p.datid
                    AND l.locktype = 'relation' AND l.mode = 'ShareUpdateExclusiveLock' AND l.granted)
  FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
  JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_am am ON am.oid = c.relam
 WHERE c.relkind = 'i' AND c.relpersistence = 'p' ORDER BY c.relpages, 2"""
TABLES = """
SELECT c.oid, quote_ident(n.nspname)||'.'||quote_ident(c.relname)
  FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_am am ON am.oid = c.relam
 WHERE c.relkind IN ('r','m','t') AND c.relpersistence = 'p' AND am.amname = 'heap'
 ORDER BY c.relpages, 2"""


class Failed(Exception):
    """One statement refused, with its SQLSTATE and Postgres's own words."""

    def __init__(self, state, words):
        super().__init__(words)
        self.state, self.words = state, words


class Later(str):
    """Why an object could not be read just now; the next list decides."""


class Interrupted(Exception):
    """The enclosing timeout asked the checker to stop."""


def interrupt(_signal, _frame):
    raise Interrupted("the check's time limit expired")


# What COPY's text format writes for a character that would end a field or a
# row, so a name holding one is read back whole.
ESCAPED = {"b": "\b", "f": "\f", "n": "\n", "r": "\r", "t": "\t", "v": "\v", "\\": "\\", "N": ""}


def field(text):
    return re.sub(r"\\(.)", lambda found: ESCAPED[found.group(1)], text)


def shown_as(kind, name):
    """The object as its one alarm knows it: no blank, and never another's."""
    return f"{kind}:" + re.sub(r"[%\s\x00-\x1f\x7f]", lambda found: quote(found.group(), safe=""), name)


def client():
    argv = ["psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-v", "VERBOSITY=verbose"]
    return argv + ([os.environ["DATABASE_URL"]] if os.environ.get("DATABASE_URL") else [])


def refusal(code, stderr):
    """What psql's own report of a refused statement says."""
    found = re.search(r"(?:ERROR|FATAL):\s+([0-9A-Z]{5}): (.*)", stderr)
    words = found.group(2) if found else " ".join(stderr.split())[:400]
    return Failed(found.group(1) if found else "", words or f"psql exited {code}")


def psql(sql, seconds, scans=NO_INDEX, **values):
    """Rows of one query in a read-only transaction of its own.

    It reads tables and not their indexes, which may be what is damaged; a
    caller that names an index it can trust passes `scans=""`.

    Each of `values` is data: the query names it `:'key'`, and psql writes it
    there as a quoted literal.
    """
    # Keep the first damaged row stable when other sessions scan the same table.
    options = (
        f"-c default_transaction_read_only=on -c lock_timeout={LOCK} "
        f"-c statement_timeout={seconds}s {scans} -c synchronize_seqscans=off"
    )
    argv = client()
    for key, value in values.items():
        argv[1:1] = ["-v", f"{key}={value}"]
    env = {**os.environ, "PGOPTIONS": options, "PGCONNECT_TIMEOUT": "10"}
    try:
        out = subprocess.run(argv, input=f"COPY ({sql}) TO STDOUT;\n", env=env, text=True,
                             capture_output=True, timeout=seconds + 30)
    except subprocess.TimeoutExpired:
        raise Failed("", f"psql did not answer in {seconds + 30}s") from None
    if out.returncode != 0:
        raise refusal(out.returncode, out.stderr)
    # COPY ends every row with a line feed, and splitlines would also split at
    # a character it leaves as it is.
    return [[field(text) for text in line.split("\t")] for line in out.stdout.split("\n")[:-1]]


def started():
    return psql("SELECT to_char(pg_postmaster_start_time() AT TIME ZONE 'UTC', "
                "'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')", 10)[0][0]


def unrecorded(schema):
    """Schema files of this build that the database has not recorded."""
    have = {row[0] for row in psql("SELECT id FROM schema_migrations", 10)}
    return sorted({p.name for p in schema.glob("*.sql")} - have)


def checks(packets):
    """(verdict, start, rows, closed at) of each recorded check, newest first."""
    for packet in packets:
        closed = (packet.get("metadata") or {}).get("closed_at")
        if not closed:
            continue
        at = dt.datetime.fromisoformat(closed)
        run = next((s for s in packet.get("steps") or [] if s.get("spec_slug") == "run"), {})
        output = (run.get("metadata") or {}).get("output") or ""
        if UNREAD.search(output):
            continue
        said = VERDICT.search(output)
        if said:
            verdict, start, rows = said.groups()
            yield verdict, None if start == "unknown" else start, rows, at
        else:
            marker = STARTED.search(output)
            start, rows = marker.groups() if marker else (None, None)
            yield "unfinished", start, rows, at


def owed(start, packets, now):
    """Why a check is owed and whether it reads rows too, or (None, why not)."""
    seen = list(checks(packets))
    finished = [c for c in seen if c[0] == "finished"]
    newest_rows = next((c for c in finished if c[2] == "yes"), None)
    rows = newest_rows is None or now - newest_rows[3] >= WEEK
    # With no start marker, a terminal packet can only throttle a start
    # older than its close. It can never stand in for a finished verdict.
    began = dt.datetime.fromisoformat(start)
    tried = next((c for c in seen if c[1] == start or (c[1] is None and c[3] >= began)), None)
    if tried and tried[0] == "unfinished" and now - tried[3] < RETRY:
        return None, "the last relevant check did not finish less than an hour ago"
    if not any(c[1] == start for c in finished):
        return rows, f"no finished check of the database started {start}"
    if rows:
        return True, "no finished check in seven days asked whether every row is in its indexes"
    return None, f"the database started {start} is checked"


def excerpt(words):
    """One bounded line of the database's diagnostic."""
    line = " ".join(words.split()).encode()
    return line.decode() if len(line) <= 200 else line[:197].decode(errors="ignore") + "..."


def unchecked(name, error):
    return f"{name} ({error.state or 'no code'}: {excerpt(error.words)})"


def few(names):
    """The first eight names, and how many more there are."""
    names = list(names)
    more = f", and {len(names) - 8} more" if len(names) > 8 else ""
    return (", ".join(names[:8]) or "none") + more


def listed():
    """The indexes as they are now, and those not valid that nobody builds.

    A build that is just beginning or just ending is for a moment neither
    valid nor named by its session, so it takes two looks to say so.
    """
    def loose(rows):
        return {oid for oid, _, _, usable, building in rows if "t" not in (usable, building)}

    rows = psql(INDEXES, 60)
    left = loose(rows)
    if left:
        time.sleep(SECOND_LOOK)
        rows = psql(INDEXES, 60)
        left &= loose(rows)
    return rows, left


def one(name, sql, seconds, tell, still):
    """Run one check; 'ok', 'damaged' or why it was not checked.

    `still` finds the object's own row in the catalog.
    """
    try:
        rows = psql(sql, seconds)
    except Failed as error:
        if error.state in DAMAGE:
            tell(f"{name} damaged: {excerpt(error.words)}")
            return "damaged"
        if error.state in MOVED:
            return Later(unchecked(name, error))
        if error.state == "XX000":
            # amcheck uses XX000 for a vanished OID and for other internal
            # errors. Ask the catalog's table (NO_INDEX) whether this exact
            # object left it.
            try:
                present = psql(f"SELECT EXISTS (SELECT 1 FROM {still})", 10)
            except Failed as recheck:
                return f"{unchecked(name, error)}; {unchecked('catalog recheck failed', recheck)}"
            if present == [["f"]]:
                return Later(unchecked(name, error))
        return unchecked(name, error)
    # verify_heapam answers damage as rows. The query returns the count
    # and one example instead of moving every damaged tuple into psql.
    if rows and rows[0][0] not in ("", "0"):
        total, example = rows[0]
        tell(f"{name} damaged: {total} finding(s), example at block/item/column {excerpt(example)}")
        return "damaged"
    return "ok"


def heap(oid, name, blocks, seconds, tell):
    """Run `one` over a table a slice at a time, up to the first not sound."""
    said = "ok"
    for first in range(0, blocks, SLICE):
        last = min(first + SLICE, blocks) - 1
        said = one(name, "SELECT count(*), min(format('%s/%s/%s: %s', "
                   "blkno, offnum, attnum, left(msg, 200))) "
                   f"FROM verify_heapam({oid}::regclass, startblock => {first}, endblock => {last})",
                   seconds, tell, f"pg_class WHERE oid = {oid}")
        if said != "ok":
            break
    return said


def check(rows, limits, tell=lambda line: print(line, flush=True)):
    start, stopped = "unknown", None
    row_mode = "yes" if rows else "no"
    damaged, missed = 0, 0
    damage_details, missed_details = [], []
    counted = {"index": set(), "table": set()}
    # By OID: every object listed, under the first name it had; those the last
    # list lacks; those the next one decides; and those read for good, with
    # whether they were usable, so an index that loses that is looked at again.
    known, gone, later, building, settled = {}, {}, {}, [], set()

    def damage(detail):
        nonlocal damaged
        damaged += 1
        # Stream every object to the pod log. The packet's RED lines are
        # emitted with its verdict so a hard stop during the scan reaches
        # the judge's no-RED failure route, with this log as evidence.
        tell(f"damage detail: {detail}")
        if len(damage_details) < DAMAGE_DETAILS:
            damage_details.append(detail)

    def miss(detail):
        nonlocal missed
        missed += 1
        if len(missed_details) < MISSED_DETAILS:
            missed_details.append(detail)

    def note(kind, oid, said):
        if isinstance(said, Later):
            later[oid] = said
            return
        settled.add((oid, "t"))
        if said in ("ok", "damaged"):
            counted[kind].add(oid)
        else:
            miss(said)

    try:
        start = started()
        tell(f"check started: start={start} rows={row_mode}")
        for turn in itertools.count():
            (indexes, left), tables = listed(), psql(TABLES, 60)
            now = {oid: shown_as("index", name) for oid, name, *_ in indexes}
            now.update((oid, shown_as("table", name)) for oid, name in tables)
            known = {**now, **known}
            gone = {oid: shown for oid, shown in known.items() if oid not in now}
            before, later = later, {}
            building = [now[oid] for oid, _, _, usable, _ in indexes if usable != "t" and oid not in left]
            indexes = [(oid, am, usable) for oid, _, am, usable, _ in indexes
                       if (usable == "t" or oid in left) and (oid, usable) not in settled]
            tables = [oid for oid, _ in tables if (oid, "t") not in settled]
            if turn and not (indexes or tables):
                break
            if turn == TURNS:
                for oid in [oid for oid, *_ in indexes] + tables:
                    miss(f"{before.get(oid, now[oid])} still in the catalog after {TURNS} turns")
                break
            others = [now[oid] for oid, am, _ in indexes if am != "btree"]
            if others or not turn:
                tell(f"not covered: {len(others)} indexes that are not B-trees ({few(others)}); "
                     "every database but this one")

            for oid, am, usable in indexes:
                if usable != "t":
                    damage(f"{now[oid]} unusable: Postgres marks this index not valid, so no query uses it")
                if usable != "t" or am != "btree":
                    settled.add((oid, usable))
                    continue
                note("index", oid, one(now[oid], f"SELECT bt_index_check({oid}::regclass, {str(rows).lower()})",
                                       limits["index"], damage, f"pg_index WHERE indexrelid = {oid}"))
            for oid in tables:
                try:
                    size = psql(f"SELECT pg_relation_size({oid}) / current_setting('block_size')::int", 30)[0][0]
                except Failed as error:
                    note("table", oid, unchecked(now[oid], error))
                    continue
                # No size: the table went away, or cannot be opened.
                said = (heap(oid, now[oid], int(size), limits["table"], damage) if size
                        else Later(f"{now[oid]} (it has no size)"))
                note("table", oid, said)
        if started() != start:
            stopped = "the database restarted during the check"
    except Failed as error:
        stopped = unchecked("the scan stopped", error)
    except Interrupted as error:
        stopped = str(error)

    for why in later.values():
        miss(why)
    unfinished = bool(missed or stopped)
    report = []
    if unfinished:
        details = "; ".join(missed_details)
        if missed > len(missed_details):
            details += f"; and {missed - len(missed_details)} more"
        if stopped:
            details = "; ".join(filter(None, (f"{stopped}; coverage could not be established", details)))
        report.append(f"RED check:unfinished not-checked: {missed} known not checked; {details}")
    omitted = damaged - len(damage_details)
    if omitted:
        report.append(f"RED check:overflow widespread-damage: {damaged} damaged objects observed; "
                      f"{omitted} beyond the {DAMAGE_DETAILS} individual alarms. "
                      "See the damage detail lines in the chore pod log for their names.")
    report.extend(f"RED {detail}" for detail in damage_details)
    # Last before the verdict: the packet keeps the end of a long output.
    if building:
        report.append(f"being built now and not checked: {len(building)} ({few(building)})")
    if gone:
        report.append(f"gone during the check: {len(gone)} ({few(gone.values())})")
    report.append(f"verdict: {'unfinished' if unfinished else 'finished'} start={start} rows={row_mode} "
                  f"indexes={len(counted['index'])} tables={len(counted['table'])} damaged={damaged} "
                  f"not_checked={'unknown' if stopped else missed} gone={len(gone)}")
    for line in report:
        tell(line)
    return 1 if damaged or unfinished else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--due", action="store_true", help="exit 75 when a check is owed; reads packets on stdin")
    mode.add_argument("--check", action="store_true")
    parser.add_argument("--rows", action="store_true", help="also ask whether every row is in each index")
    parser.add_argument("--index-seconds", type=int, default=600)
    parser.add_argument("--table-seconds", type=int, default=300)
    parser.add_argument("--schema", type=Path, default=Path(__file__).with_name("schema"))
    args = parser.parse_args()
    if args.check:
        signal.signal(signal.SIGTERM, interrupt)
        return check(args.rows, {"index": args.index_seconds, "table": args.table_seconds})
    try:
        packets = json.load(sys.stdin)
        waiting = unrecorded(args.schema)
        start = started()
    except (Failed, ValueError) as error:
        print(f"database integrity: a read failed: {excerpt(str(error))}")
        return 1
    if waiting:
        print(f"database integrity: not yet, {len(waiting)} schema file(s) not recorded, first {waiting[0]}")
        return 0
    rows, why = owed(start, packets, dt.datetime.now(dt.timezone.utc))
    print(f"database integrity: {why}")
    if rows is None:
        return 0
    print(f"rows={'yes' if rows else 'no'}")
    return OWED


if __name__ == "__main__":
    sys.exit(main())
