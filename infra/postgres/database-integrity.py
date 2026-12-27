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

WHAT IT PRINTS is the record retained by infra/boss-chore.sh:

  RED <object> <kind>: <Postgres's own words>    critical items, up to the detail cap
  RED check:overflow ...                        counts beyond the cap, with details in the pod log
  verdict: finished|unfinished start=<ts> rows=yes|no indexes=<n> tables=<n> …

NOT COVERED, and said in each report: indexes that are not B-trees, which
amcheck in this Postgres cannot read, and every other database.
"""

import argparse
import datetime as dt
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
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
# The object went away between the list and its turn: undefined table/object.
GONE = {"42P01", "42704"}
VERDICT = re.compile(r"^verdict: (finished|unfinished) start=(\S+) rows=(yes|no) ", re.M)
STARTED = re.compile(r"^check started: start=(\S+) rows=(yes|no)$", re.M)
# database-integrity.sh records a tick that could not tell whether a check is
# owed. No check ran, so it holds none back.
UNREAD = re.compile(r"^RED check:unread ", re.M)

# Both lists read the catalog alone: asking a relation its size waits for its
# lock, so one locked table would leave every other object unread.
INDEXES = """
SELECT c.oid, quote_ident(n.nspname)||'.'||quote_ident(c.relname), am.amname,
       i.indisvalid AND i.indisready,
       EXISTS (SELECT 1 FROM pg_stat_progress_create_index p WHERE p.index_relid = c.oid)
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


def psql(sql, seconds):
    """Rows of one query in a read-only transaction of its own."""
    options = f"-c default_transaction_read_only=on -c lock_timeout={LOCK} -c statement_timeout={seconds}s {NO_INDEX}"
    argv = ["psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-v", "VERBOSITY=verbose"]
    if os.environ.get("DATABASE_URL"):
        argv.append(os.environ["DATABASE_URL"])
    env = {**os.environ, "PGOPTIONS": options, "PGCONNECT_TIMEOUT": "10"}
    try:
        out = subprocess.run(argv, input=f"COPY ({sql}) TO STDOUT;\n", env=env, text=True,
                             capture_output=True, timeout=seconds + 30)
    except subprocess.TimeoutExpired:
        raise Failed("", f"psql did not answer in {seconds + 30}s") from None
    if out.returncode != 0:
        found = re.search(r"(?:ERROR|FATAL):\s+([0-9A-Z]{5}): (.*)", out.stderr)
        words = found.group(2) if found else " ".join(out.stderr.split())[:400]
        raise Failed(found.group(1) if found else "", words or f"psql exited {out.returncode}")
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


def one(name, sql, seconds, tell, *, index_oid=None):
    """Run one check; 'ok', 'damaged', 'gone' or why it was not checked."""
    try:
        rows = psql(sql, seconds)
    except Failed as error:
        if error.state in DAMAGE:
            tell(f"{name} damaged: {excerpt(error.words)}")
            return "damaged"
        if error.state == "XX000" and index_oid is not None:
            # amcheck uses XX000 for a vanished OID and for other internal
            # errors. Ask the catalog's table (NO_INDEX) whether this exact
            # index left it.
            try:
                present = psql(f"SELECT EXISTS (SELECT 1 FROM pg_index WHERE indexrelid = {index_oid})", 10)
            except Failed as recheck:
                return f"{unchecked(name, error)}; {unchecked('catalog recheck failed', recheck)}"
            if present == [["f"]]:
                return "gone"
        return "gone" if error.state in GONE else unchecked(name, error)
    # verify_heapam answers damage as rows. The query returns the count
    # and one example instead of moving every damaged tuple into psql.
    if rows and rows[0][0] not in ("", "0"):
        total, example = rows[0]
        tell(f"{name} damaged: {total} finding(s), example at block/item/column {excerpt(example)}")
        return "damaged"
    return "ok"


def check(rows, limits, tell=lambda line: print(line, flush=True)):
    start, stopped = "unknown", None
    row_mode = "yes" if rows else "no"
    damaged, missed = 0, 0
    damage_details, missed_details = [], []
    counted = {"index": 0, "table": 0}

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

    def note(kind, said):
        if said in ("ok", "damaged"):
            counted[kind] += 1
        elif said != "gone":
            miss(said)

    try:
        start = started()
        tell(f"check started: start={start} rows={row_mode}")
        indexes, tables = psql(INDEXES, 60), psql(TABLES, 60)
        others = [shown_as("index", name) for _, name, am, _, _ in indexes if am != "btree"]
        other_names = ", ".join(others[:8]) or "none"
        if len(others) > 8:
            other_names += f", and {len(others) - 8} more"
        tell(f"not covered: {len(others)} indexes that are not B-trees ({other_names}); every database but this one")

        for oid, name, am, usable, building in indexes:
            shown = shown_as("index", name)
            if usable != "t":
                if building != "t":
                    damage(f"{shown} unusable: Postgres marks this index not valid, so no query uses it")
                continue
            if am == "btree":
                said = one(shown, f"SELECT bt_index_check({oid}::regclass, {str(rows).lower()})",
                           limits["index"], damage, index_oid=oid)
                note("index", said)
        for oid, name in tables:
            shown = shown_as("table", name)
            try:
                size = psql(f"SELECT pg_relation_size({oid}) / current_setting('block_size')::int", 30)[0][0]
            except Failed as error:
                miss(unchecked(shown, error))
                continue
            # No size: the table went away.
            said, blocks = ("ok", int(size)) if size else ("gone", 0)
            for first in range(0, blocks, SLICE):
                last = min(first + SLICE, blocks) - 1
                said = one(shown, "SELECT count(*), min(format('%s/%s/%s: %s', blkno, offnum, attnum, left(msg, 200))) "
                           f"FROM verify_heapam({oid}::regclass, startblock => {first}, endblock => {last})",
                           limits["table"], damage)
                if said != "ok":
                    break
            note("table", said)
        if started() != start:
            stopped = "the database restarted during the check"
    except Failed as error:
        stopped = unchecked("the scan stopped", error)
    except Interrupted as error:
        stopped = str(error)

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
    report.append(f"verdict: {'unfinished' if unfinished else 'finished'} start={start} rows={row_mode} "
                  f"indexes={counted['index']} tables={counted['table']} damaged={damaged} "
                  f"not_checked={'unknown' if stopped else missed}")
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
