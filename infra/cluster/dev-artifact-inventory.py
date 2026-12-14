#!/usr/bin/python3 -I
"""dev-artifact-inventory — the agent-artifact lifecycle: its dry run, its
completion join, its archive actuator and its restore door.

WHY THIS EXISTS (backlog 25022367, design 195276f0, approved by David
2026-10-17). On 2026-10-16 the dev pod's /work volume reached 96% with
1.7 GiB free. The hourly reclaim (dev-scratch-reclaim.sh) has a
lifecycle for worktrees and cargo targets and none for the files agents
leave behind — ~14 GiB of Codex scratch, ~3.9 GiB of Codex sessions,
~4 GiB of Claude project records that day — and nothing could say which
of those bytes were active work, evidence an incident still needed, or
transcripts a harness reads back. Headroom was bought twice by hand
(byte-verified compression of old coordinator snapshots); neither was a
mechanism, and neither could be repeated without a person re-deriving
what was safe.

WHAT IT DOES. It reads the versioned policy (artifact-lifecycle.toml,
beside this file), walks each family's root under the work mount, and
accounts EVERY file it finds — logical bytes, allocated bytes with a
hard link counted once, its unit of ownership, the process holding it
open — under the first reason that retains it:

  open-writer          a process holds it open: active work
  recently-changed     changed inside the family's settle window
  reader-unqualified   the family's readers have not been measured
  completion-unproven  the family declares no completion join
  liveness-unknown     some process could not be read, so no file can be
                       shown free of a writer (a missing heartbeat is not
                       a dead writer) — unless every such process is a
                       declared `[[non_writer]]` whose writes lie outside
                       the family's root (design 45ba4201)
  owner-unjoined       the unit names no run the join can resolve
  owner-unknown        the record holds no agent run by that id
  owner-unread         the record could not be read (or the pass's read
                       budget ran out): unknown, so retained
  run-open             the owning run is not closed
  run-unreported       the run closed without its report recorded
  referenced-by-open-record  an open packet names the run or its files
  below-archive-floor  one block or less: an archive cannot free a byte
  candidate            complete, unreferenced, settled, unwritten

So the report answers the operator's question when the reserve is
short — is it active work, an unqualified reader, an owner that has not
finished, or evidence nobody has proven complete — with bytes and a
named owner for each. Its `retention` section ranks those bytes by
family, owner and reason with what clears each (CLEARS), beside the
shortfall and what the lifecycle may free, and its `says` line is what
the hourly pass puts on the disk incident when the /work floor is unmet.

THE JOIN (policy version 2, `completion = "agent-run"`). Completion is
read from the system of record and never inferred from age, a filename
or a quiet process table: a unit is complete only when the run its
directory names (`run-<8 hex>`) is CLOSED with its `reported` step
completed, and NO non-terminal packet's text names that run — an open
incident, an in-flight gate or an item still quoting the evidence holds
it. The run is read first and the open set only if some run completed,
so a pass with nothing complete costs one small read per unit (bounded
by --max-reads) and no list at all.

THE ACTION (`action = "archive"`, only where the reader is measured as
`plain-path` and a join proves completion; the loader refuses any other
pairing). Lossless and reversible, never an expiry: under an exclusive
claim (a kernel lock beside the manifest, so a dead pass holds nothing)
each candidate is revalidated — same device, inode, size, mtime and
ctime as planned, no link anywhere on its path, no open writer in a
FRESH read of the process table, its owner re-read and still complete
— then gzip-streamed to a temporary name on the same filesystem, the
archive decoded in full and its sha256 and length compared to the
original's, fsynced, linked into place without clobbering, and an
`archived` line appended to the manifest and fsynced and read back.
Only then is the plain copy released (revalidated once more), and a
`released` line follows. An interruption at any phase is recovered by
the next pass, once: an `archived` line with no `released` after it is
re-verified and finished, a partial temporary beside its intact
original is cleared, and anything that does not verify — an archive
that will not decode, a plain file that changed after its archive was
written, a partial with no original — is KEPT and reported as a
conflict, never guessed at.

THE RESTORE DOOR (`--restore PATH`). The family's readers open literal
paths (artifact-lifecycle.toml, reader_evidence), so an archived file is
restored before use: decoded to a temporary, its bytes verified against
the manifest's digest, its mode, owner and times put back, linked into
place without clobbering, a `restored` line recorded, and only then the
archive removed. It refuses over a standing file.

WHAT IT NEVER DOES. No file is expired, truncated or excerpted; no link
is followed (a linked root, or a linked directory on the way to one, is
refused; a link inside a root is counted as a link and its target never
read). What it cannot read is UNCERTAINTY, counted and named, and every
unknown retains. The tree's policy grants no action: activation is a
change to that file, through a held car (see its header).

THE GROWTH READING (`--growth HOURS --ring PATH`). The hourly pass
appends one totals line per pass to the ring; this reads it back as each
family's growth over the declared window, naming every sample that
cannot be trusted rather than smoothing over it (growth(), below). It
writes nothing:
  python3 -I infra/cluster/dev-artifact-inventory.py --growth 168 \
    --ring /work/telemetry/artifact-inventory/growth.jsonl

Exit: 0 written (or, for --growth, read); 64 the policy or arguments were
refused (nothing written); 65 the report was written and the action was
refused or met a conflict a person must read; 66 --growth could not read
the ring; 73 the report or ring could not be written.
"""
import argparse
import base64
import binascii
import fcntl
import gzip
import io
import hashlib
import json
import os
import re
import selectors
import stat
import sqlite3
import subprocess
import sys
import tempfile
import time
import tomllib
import zlib
import uuid
from datetime import datetime, timezone
from urllib.parse import urlsplit, urlunsplit
from pathlib import Path, PurePosixPath

SCHEMA = "artifact-inventory/2"
GROWTH_SCHEMA = "artifact-growth/1"
FIELDS = {
    "name": str,
    "root": str,
    "owner": str,
    "unit_depth": int,
    "settle_hours": int,
    "reader": str,
    "reader_evidence": str,
}
# Version 2's optional keys. Version 1 knows none of them.
OPTIONAL = {"completion": str, "action": str, "archive_budget_mb": int, "archive_store": str,
            "unit_pattern": str, "inventory_join": str}
INVENTORY_JOINS = ("controller-receipts", "opaque-receipt-archives")
# A declared non-writer (version 2 only; design 45ba4201, backlog
# f715ff7d): a process the reader cannot list, named by the uid its status
# states and its comm (and its exe when that link is readable), with every
# volume it can write, by absolute mount path, and why that is safe. Liveness reads AROUND
# such a process for a family whose root its writes do not reach; it never
# reads past one by capability (CAP_SYS_PTRACE is refused by the design).
NON_WRITER_FIELDS = {"name": str, "uid": int, "comm": str, "writes": list, "why": str}
NON_WRITER_OPTIONAL = {"exe": str}
LIVENESS_WHOLE = "read-whole"
LIVENESS_AROUND = "read-around-declared-non-writers"
LIVENESS_UNKNOWN = "unknown"
READERS = ("plain-path", "unmeasured")
COMPLETIONS = ("agent-run",)
ACTIONS = ("archive",)
NAME = re.compile(r"[a-z0-9]+(-[a-z0-9]+)*")
RUN_DIR = re.compile(r"run-([0-9a-f]{8})")
ARCHIVE_SUFFIX = ".archived.gz"
PARTIAL = re.compile(r"\.(.+)\.(archive|restore)-tmp-[0-9]+")
INVENTORY_ONLY = "policy version 1 is inventory only and grants no action"
VERSION_TWO = "policy version 2 knows only the completion join and the archive action"
REASONS = {
    "unit-out-of-scope": "the unit does not match its family's confined path pattern; retained without a completion claim",
    "open-writer": "a process holds the file open; its writer is active",
    "recently-changed": "changed inside the family's settle window; age is necessary and never sufficient",
    "reader-unqualified": "the family's readers have not been measured, so no archived form is known to be readable by them",
    "completion-unproven": "the family declares no completion join, so no record proves the file complete",
    "liveness-unknown": "some process could not be read and is no declared non-writer outside this family, so no file can be shown free of a writer",
    "owner-unjoined": "the unit names no run the completion join can resolve; its owner must say",
    "owner-unknown": "the system of record holds no agent run by the id the unit names",
    "owner-unread": "the system of record could not be read for this owner, or the pass's read budget ran out",
    "run-open": "the owning run is not closed",
    "run-unreported": "the owning run closed without its report recorded",
    "referenced-by-open-record": "an open packet names the run or its files",
    "below-archive-floor": "one block or less: an archive cannot free a byte",
    "candidate": "complete, unreferenced, settled and unwritten: the family's action may take it",
    "archive": "a lifecycle archive: the complete original, compressed; --restore gives the plain path back",
    "archive-partial": "a temporary a lifecycle pass left; the next acting pass clears it beside an intact original",
    "symlink-not-followed": "a symbolic link: counted, never followed, its target never read",
    "not-a-regular-file": "a fifo, socket or device: counted, never read",
}
# WHAT CLEARS EACH REASON (design 195276f0, "Operational result": when no
# safe candidate can meet the reserve, the disk incident names what is
# retained, its owner and the next clearance condition). REASONS says why
# a byte is held; this says what would release it, so the hourly pass's
# work-floor problem carries the next action instead of sending a person
# to re-derive it from the report. One key set, pinned equal to REASONS
# by test_every_retaining_reason_names_what_clears_it.
CLEARS = {
    "unit-out-of-scope": "the family's unit_pattern is widened by a reviewed policy car",
    "open-writer": "its writer closes the file",
    "recently-changed": "it stays unchanged for the family's settle_hours",
    "reader-unqualified": "the family's readers are measured and its policy row says plain-path",
    "completion-unproven": "the family's policy row declares a completion join",
    "liveness-unknown": "every process's open files can be read, or each unreadable one is a declared non-writer whose writes lie outside the family",
    "owner-unjoined": "the owner names the run the unit belongs to",
    "owner-unknown": "the owner names the run the unit belongs to",
    "owner-unread": "the system of record answers for the owning run",
    "run-open": "the owning run closes",
    "run-unreported": "the owning run records its report",
    "referenced-by-open-record": "the open packet naming the run closes",
    "below-archive-floor": "nothing: an archive cannot free a byte of it",
    "candidate": "a reviewed policy car grants the family action = archive",
    "archive": "nothing: it is already archived",
    "archive-partial": "the family's next acting pass clears it",
    "symlink-not-followed": "nothing: a link is never followed",
    "not-a-regular-file": "nothing: it is never read",
}
SAYS_ROWS = 3
SAMPLE = 20
BLOCK = 4096
WORK_MARGIN = 16 << 20
CHUNK = 1 << 20
OPEN_PAGE = 200
OPEN_PAGES_MAX = 50
DOCUMENT_BYTES = 4 << 20
# A page carries up to OPEN_PAGE documents; the observed 200-row response
# exceeded 6 MiB (review cc09f6bf B1). Keep private document reads at 4 MiB,
# while bounding the shared HTTP envelope separately and naming a refusal.
RESPONSE_BYTES = 64 << 20
INDEX_MAX_PAGES = 65536
OWNER_CACHE = 256
WALK_DEPTH = 16
CONTROLLER_SESSION = re.compile(r"dev-build-[0-9a-f]{16}")
CONTROLLER_RUN = re.compile(r"run-worker-([0-9a-f-]{36})\.json")
EXEC_FILE = re.compile(r"(dev-build-[0-9a-f]{16})\.exec-([0-9a-f]{32})(\.started)?\.json")
OBS_FILE = re.compile(r"(dev-build-[0-9a-f]{16})\.observation-[0-9a-f]{32}\.json")
# The controller writes a session's observations under observations/<session>/
# (dev-build.py observation_shard, backlog ca0349c1); the test that pins this
# join takes the shard from that writer's own helper.
OBSERVATION_SHARDS = "observations"


class PolicyError(ValueError):
    pass


class LifecycleError(RuntimeError):
    pass


class AccountingError(RuntimeError):
    pass


class AccountingIndex:
    """Disposable derived state, never an ownership ledger. A flat million-file
    store must not become a million-inode heap set (1dd336c9). The private
    temporary has a 256MiB page bound and 1MiB cache; exhaustion refuses exact
    accounting rather than evicting a hardlink identity and counting it twice.
    """
    def __init__(self):
        self.temp, self.db, self.error = None, None, None
        try:
            self.temp = tempfile.TemporaryDirectory(prefix="artifact-inventory-index-")
            self.db = sqlite3.connect(str(Path(self.temp.name) / "index.sqlite"))
            self.db.execute("PRAGMA page_size=4096")
            self.db.execute("PRAGMA journal_mode=OFF")
            self.db.execute("PRAGMA synchronous=OFF")
            self.db.execute("PRAGMA cache_size=-1024")
            self.db.execute(f"PRAGMA max_page_count={INDEX_MAX_PAGES}")
            self.db.execute("CREATE TABLE inodes(device TEXT, inode TEXT, PRIMARY KEY(device,inode)) WITHOUT ROWID")
            self.db.execute("CREATE TABLE bindings(session TEXT PRIMARY KEY, run TEXT, body TEXT, source TEXT, signature TEXT, conflict INTEGER)")
        except (OSError, sqlite3.Error) as error:
            self.error = f"bounded accounting index unavailable: {type(error).__name__}"

    def query(self, sql, args=()):
        if self.error:
            raise AccountingError(self.error)
        try:
            return self.db.execute(sql, args)
        except sqlite3.Error as error:
            self.error = f"bounded accounting index exhausted or unreadable: {type(error).__name__}"
            raise AccountingError(self.error) from None

    def __contains__(self, key):
        return self.query("SELECT 1 FROM inodes WHERE device=? AND inode=?", tuple(map(str, key))).fetchone() is not None

    def add(self, key):
        self.query("INSERT OR IGNORE INTO inodes VALUES(?,?)", tuple(map(str, key)))

    def close(self):
        if self.db is not None:
            self.db.close()
        if self.temp is not None:
            self.temp.cleanup()


def canonical_uuid(value):
    try:
        return isinstance(value, str) and str(uuid.UUID(value)) == value and uuid.UUID(value).int != 0
    except (ValueError, AttributeError):
        return False


def native_identity(value):
    if not isinstance(value, dict) or not CONTROLLER_SESSION.fullmatch(str(value.get("job", ""))):
        return None
    if not all(canonical_uuid(value.get(key)) for key in ("job_uid", "pod_uid")):
        return None
    if (not isinstance(value.get("pod"), str) or len(value["pod"]) > 253
            or not value["pod"].startswith(value["job"] + "-")):
        return None
    if value.get("volume_uid") is not None and not canonical_uuid(value["volume_uid"]):
        return None
    container = value.get("container_id")
    if container is not None and (not isinstance(container, str) or not 1 <= len(container) <= 256):
        return None
    head = value.get("source_head")
    if not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        return None
    return {k: value.get(k) for k in ("job", "job_uid", "pod", "pod_uid", "source_head", "volume_uid", "container_id")}


def receipt_signature(st):
    return ident(st) + (st.st_mode, st.st_uid, st.st_gid, st.st_nlink, st.st_blocks)


def unique_json_pairs(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON key")
        result[key] = value
    return result


def invalid_json_constant(_value):
    raise ValueError("non-finite JSON constant")


def strict_json(raw):
    return json.loads(raw, object_pairs_hook=unique_json_pairs, parse_constant=invalid_json_constant)


def private_document(directory, name, planned=None):
    """Read one complete bounded private controller record, without atime
    changes. A prefix, changed inode or permission mismatch proves no owner.
    Never decode or print an arbitrary stream to infer its filename's run.
    """
    fd = None
    try:
        noatime = getattr(os, "O_NOATIME", 0)
        if not noatime:
            return None
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | noatime, dir_fd=directory)
        st = os.fstat(fd)
        signature = receipt_signature(st)
        if (not stat.S_ISREG(st.st_mode) or st.st_uid != os.getuid() or st.st_mode & 0o077
                or st.st_size > DOCUMENT_BYTES or (planned is not None and signature != receipt_signature(planned))):
            return None
        chunks, size = [], 0
        while size <= DOCUMENT_BYTES:
            chunk = os.read(fd, min(CHUNK, DOCUMENT_BYTES + 1 - size))
            if not chunk:
                break
            chunks.append(chunk)
            size += len(chunk)
        if (size != st.st_size or receipt_signature(os.fstat(fd)) != signature
                or receipt_signature(os.stat(name, dir_fd=directory, follow_symlinks=False)) != signature):
            return None
        raw = b"".join(chunks)
        body = strict_json(raw)
        return (body, signature) if isinstance(body, dict) else None
    except (OSError, ValueError, RecursionError):
        return None
    finally:
        if fd is not None:
            os.close(fd)


def controller_bindings(directory, index):
    """Canonical private admission + independent run-owner record, read once.
    The file name locates a record; both bodies and registered native UIDs
    must still agree before any receipt can be affiliated with that run.
    """
    with os.scandir(directory) as entries:
        for entry in entries:
            match = CONTROLLER_RUN.fullmatch(entry.name)
            if not match or not canonical_uuid(match[1]):
                continue
            read = private_document(directory, entry.name)
            if read is None:
                continue
            body, signature = read
            native = native_identity(body.get("native"))
            if (type(body.get("schema")) is not int or body["schema"] != 1 or body.get("run") != match[1] or native is None
                    or body.get("session") != native["job"] or body.get("source_head") != native["source_head"]
                    or not isinstance(body.get("local_root"), str)):
                continue
            owner = private_document(directory, native["job"] + ".run-owner.json")
            expected = {k: body[k] for k in ("run", "session", "local_root")}
            if owner is None or owner[0] != expected:
                continue
            safe = {**expected, "schema": 1, "source_head": body["source_head"], "native": native,
                    "owner_signature": owner[1]}
            old = index.query("SELECT body FROM bindings WHERE session=?", (native["job"],)).fetchone()
            encoded = json.dumps(safe, sort_keys=True)
            if old is not None and old[0] != encoded:
                index.query("UPDATE bindings SET conflict=1 WHERE session=?", (native["job"],))
            else:
                index.query("INSERT OR IGNORE INTO bindings VALUES(?,?,?,?,?,0)",
                            (native["job"], body["run"], encoded, entry.name, json.dumps(signature)))


def registered_controller_runs(index, record, max_reads):
    """Bounded sanitized join cache. A CLOSED parent is not a binding. The
    exact agent-run's worker_session must name the same full native identity.
    Open references are protection only; absence never qualifies a reader.
    """
    joins, reads = {}, 0
    if record is None:
        return joins, reads
    rows = index.query("SELECT session,run,body FROM bindings WHERE conflict=0 ORDER BY run")
    for session, run, encoded in rows:
        if reads >= min(max_reads, OWNER_CACHE):
            break
        reads += 1
        code, body = record("/api/jobs/" + run)
        if code != 200 or not isinstance(body, dict) or body.get("id") != run or body.get("kind") != "agent-run":
            continue
        binding = json.loads(encoded)
        metadata = body.get("metadata")
        declared = metadata.get("worker_session") if isinstance(metadata, dict) else None
        if (not isinstance(declared, dict) or type(declared.get("schema")) is not int
                or declared["schema"] != 1 or declared.get("run") != run
                or declared.get("session") != session or native_identity(declared.get("native")) != binding["native"]):
            continue
        steps = body.get("steps")
        if not isinstance(steps, list) or len(steps) > 4096:
            continue
        reported = [s for s in steps if isinstance(s, dict) and s.get("spec_slug") == "reported"]
        if len(reported) > 1:
            continue
        done = bool(reported and reported[0].get("status") == "completed")
        status = body.get("status")
        if status not in ("open", "closed"):
            continue
        joins[session] = {"run": run, "reason": "run-open" if status != "closed" else
                          ("run-unreported" if not done else "reader-unqualified"),
                          "record": {"id": run, "status": status, "reported": done}}
    if not joins:
        return joins, reads
    # Keep pages, not the whole open population. Full UUID token equality,
    # not an eight-character prefix or a closed parent's label, protects it.
    by_run = {j["run"]: j for j in joins.values()}
    by_session = {session: join["run"] for session, join in joins.items()}
    seen, offset, total, complete = set(), 0, None, False
    for _ in range(OPEN_PAGES_MAX):
        code, body = record(f"/api/jobs?terminal=false&full=true&limit={OPEN_PAGE}&offset={offset}")
        if (code != 200 or not isinstance(body, dict) or type(body.get("total")) is not int
                or not isinstance(body.get("data"), list) or len(body["data"]) > OPEN_PAGE
                or body["total"] < 0 or (total is not None and total != body["total"])):
            break
        total = body["total"]
        page = body["data"]
        invalid = False
        for row in page:
            if not isinstance(row, dict) or not canonical_uuid(row.get("id")) or row["id"] in seen:
                invalid = True
                break
            seen.add(row["id"])
            text = json.dumps(row, sort_keys=True)
            if len(text) > DOCUMENT_BYTES:
                invalid = True
                break
            tokens = set(re.findall(r"(?<![0-9a-f-])[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}(?![0-9a-f-])", text))
            sessions = set(re.findall(r"(?<![a-z0-9])dev-build-[0-9a-f]{16}(?![0-9a-f])", text))
            protected = (tokens & by_run.keys()) | {by_session[s] for s in sessions & by_session.keys()}
            for run in protected:
                refs = by_run[run].setdefault("referenced_by", [])
                if len(refs) < SAMPLE:
                    refs.append(row["id"])
        if invalid:
            break
        offset += len(page)
        if offset == total:
            complete = True
            break
        if not page or offset > total:
            break
    for join in joins.values():
        if not complete:
            join.update(reason="owner-unread", why="open evidence dependencies were not read whole")
        elif join.get("referenced_by"):
            join["referenced_by"].sort()
            join["reason"] = "referenced-by-open-record"
    return joins, reads


def inventory_root(work_mount, relative):
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | getattr(os, "O_NOATIME", 0)
    if os.path.realpath(work_mount) != os.path.abspath(work_mount):
        raise OSError("the work mount is not a canonical directory")
    fd = os.open(work_mount, flags)
    try:
        for part in PurePosixPath(relative).parts:
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        return fd
    except BaseException:
        os.close(fd)
        raise


def interpretable_controller_path(parts):
    """A flat store record, or an observation inside the shard its own name
    names (observations/<session>/<session>.observation-*.json). Any other
    nested file is counted but never acquires an ownership interpretation.
    """
    if len(parts) == 1:
        return True
    observation = OBS_FILE.fullmatch(parts[-1]) if len(parts) == 3 and parts[0] == OBSERVATION_SHARDS else None
    return observation is not None and observation[1] == parts[1]


def controller_owner(root, directory, name, planned, index, joins):
    """Affiliation only. Native execution judgment stays with the published
    receipt reader; this inventory never reconstructs a competing outcome.
    `root` is the store, where the binding and owner records live;
    `directory` holds `name`, which is the store itself except for a sharded
    observation (interpretable_controller_path).
    """
    binding_name = CONTROLLER_RUN.fullmatch(name)
    execution, observation = EXEC_FILE.fullmatch(name), OBS_FILE.fullmatch(name)
    if binding_name:
        row = index.query("SELECT session,signature FROM bindings WHERE source=? AND conflict=0", (name,)).fetchone()
        if row is None or tuple(json.loads(row[1])) != receipt_signature(planned):
            return None, "binding", None
        session = row[0]
    else:
        session = execution[1] if execution else observation[1] if observation else None
    if session is None and name.endswith(".run-owner.json"):
        session = name.removesuffix(".run-owner.json")
    if session is None or not CONTROLLER_SESSION.fullmatch(session):
        return None, "unsupported", None
    row = index.query("SELECT body,source,signature FROM bindings WHERE session=? AND conflict=0", (session,)).fetchone()
    if row is None or session not in joins:
        return None, "unjoined", None
    binding = json.loads(row[0])
    def still_bound():
        try:
            return (receipt_signature(os.stat(row[1], dir_fd=root, follow_symlinks=False)) == tuple(json.loads(row[2]))
                    and receipt_signature(os.stat(session + ".run-owner.json", dir_fd=root, follow_symlinks=False))
                    == tuple(binding["owner_signature"]))
        except OSError:
            return False
    if not still_bound():
        return None, "changed-binding", None
    if binding_name:
        return joins.get(session), "binding", None
    document = private_document(directory, name, planned)
    if document is None or not still_bound():
        return None, "unread", None
    body = document[0]
    if execution:
        native = native_identity(body.get("session"))
        if (body.get("run") != binding["run"] or body.get("id") != execution[2]
                or native != binding["native"]
                or body.get("completion") not in ("started", "observed", "interrupted", "unproven")):
            return None, "native-mismatch", "unknown"
        # Even an observed terminal alone is not this inventory's proof of
        # the complete original pair. LOST/active/unjudged are never free.
        return joins[session], "execution", "unknown"
    if observation:
        try:
            raw = body.get("stdout_base64")
            if (body.get("completion") != "observed" or type(body.get("exit")) is not int
                    or body["exit"] != 0 or not isinstance(raw, str)):
                return None, "observation-unproven", None
            native = binding["native"]
            targets = {"job": ("Job", native["job"], native["job_uid"]),
                       "pod": ("Pod", native["pod"], native["pod_uid"]),
                       "pvc": ("PersistentVolumeClaim", native["job"], native["volume_uid"])}
            argv = body.get("argv")
            if not isinstance(argv, list) or len(argv) != 5 or argv[0] != "get" or argv[1] not in targets:
                return None, "observation-unbound", None
            kind, expected_name, uid = targets[argv[1]]
            if argv != ["get", argv[1], expected_name, "-o", "json"] or not canonical_uuid(uid):
                return None, "observation-unbound", None
            payload = strict_json(base64.b64decode(raw, validate=True))
            metadata = payload.get("metadata") if isinstance(payload, dict) else None
            if (not isinstance(metadata, dict) or payload.get("kind") != kind
                    or metadata.get("uid") != uid or metadata.get("name") != expected_name):
                return None, "observation-native-mismatch", None
            return joins[session], "observation", None
        except (ValueError, TypeError, binascii.Error, RecursionError):
            return None, "observation-unread", None
    expected = {key: binding[key] for key in ("run", "session", "local_root")}
    return (joins[session], "run-owner", None) if body == expected else (None, "owner-mismatch", None)


def controller_paths(directory, root_dev, out, uncertainty, parts=()):
    """Depth-bounded descriptor walk, one entry at a time, no sorted store
    listing or path-following race. Unexpected nested files are counted but
    cannot acquire a flat controller record's ownership interpretation.
    """
    try:
        with os.scandir(directory) as entries:
            for entry in entries:
                try:
                    st = os.stat(entry.name, dir_fd=directory, follow_symlinks=False)
                    path = (*parts, entry.name)
                    if stat.S_ISDIR(st.st_mode):
                        if len(path) >= WALK_DEPTH or st.st_dev != root_dev:
                            out["scan_complete"] = False
                            uncertainty["unreadable_dirs"] += 1
                            continue
                        child = os.open(entry.name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
                                        | getattr(os, "O_NOATIME", 0), dir_fd=directory)
                        try:
                            if receipt_signature(os.fstat(child)) != receipt_signature(st):
                                out["scan_complete"] = False
                                uncertainty["vanished"] += 1
                                continue
                            yield from controller_paths(child, root_dev, out, uncertainty, path)
                        finally:
                            os.close(child)
                    else:
                        yield directory, entry.name, path, st
                except OSError:
                    out["scan_complete"] = False
                    uncertainty["unreadable_dirs"] += 1
    except OSError:
        out["scan_complete"] = False
        uncertainty["unreadable_dirs"] += 1


def walk_controller_family(fam, work_mount, live, now, seen, uncertainty, record, max_reads):
    out = {"name": fam["name"], "root": fam["root"], "owner": fam["owner"], "reader": fam["reader"],
           "reader_evidence": fam["reader_evidence"], "settle_hours": fam["settle_hours"],
           "completion": None, "action": None, "inventory_join": fam["inventory_join"],
           "status": "read", "scan_complete": True, "preservation": "all retained; inventory only",
           "execution_outcome_contract": "not judged here; the original native receipt reader remains authoritative",
           "files": 0, "links": 0, "logical_bytes": 0, "allocated_bytes": 0, "hardlinked_paths": 0,
           "by_primary_reason": {}, "units": [],
           "units_omitted": {"units": 0, "files": 0, "logical_bytes": 0, "allocated_bytes": 0},
           "samples": [], "_units": {}, "_partials": [], "_archives": 0, "_record_reads": 0,
           "liveness": family_liveness(live, fam, work_mount)}
    known = out["liveness"] != LIVENESS_UNKNOWN
    root_fd = None
    try:
        root_fd = inventory_root(work_mount, fam["root"])
        root_stat = os.fstat(root_fd)
        trusted = root_stat.st_uid == os.getuid() and not root_stat.st_mode & 0o077
        joins = {}
        if fam["inventory_join"] == "controller-receipts" and trusted:
            controller_bindings(root_fd, seen)
            joins, out["_record_reads"] = registered_controller_runs(seen, record, max_reads)
            bindings = seen.query("SELECT count(*) FROM bindings WHERE conflict=0").fetchone()[0]
            out["controller_owner_reads"] = {
                "budget": min(max(0, max_reads), OWNER_CACHE),
                "attempted": out["_record_reads"],
                "unattempted_bindings": max(0, bindings - out["_record_reads"])}
        units = out["_units"]
        for directory, name, parts, st in controller_paths(root_fd, root_stat.st_dev, out, uncertainty):
            join, kind, outcome = None, "opaque", None
            key = (st.st_dev, st.st_ino)
            regular = stat.S_ISREG(st.st_mode)
            allocated = 0
            if regular:
                if key in seen:
                    out["hardlinked_paths"] += 1
                else:
                    seen.add(key)
                    allocated = st.st_blocks * 512
                if (fam["inventory_join"] == "controller-receipts" and trusted
                        and interpretable_controller_path(parts)):
                    join, kind, outcome = controller_owner(root_fd, directory, name, st, seen, joins)
            stable = receipt_signature(os.stat(name, dir_fd=directory, follow_symlinks=False)) == receipt_signature(st)
            if not stable:
                join, kind = None, "changed-during-read"
                out["scan_complete"] = False
                uncertainty["vanished"] += 1
            unit_name = join["run"] if join else "unknown"
            unit = units.setdefault(unit_name, {"unit": unit_name, "files": 0, "logical_bytes": 0,
                                                "allocated_bytes": 0, "open_files": 0, "writers": [],
                                                "newest_change": 0.0, "primary_reasons": {}, "_pending": [],
                                                "execution_outcomes": {}, "record_kinds": {}})
            if join:
                unit["join"] = dict(join)
            if not regular:
                reason = "symlink-not-followed" if stat.S_ISLNK(st.st_mode) else "not-a-regular-file"
                out["links"] += 1
                account(out, unit, reason, 0, 0)
                continue
            changed = max(st.st_mtime, st.st_ctime)
            writers = live["open_by"].get(key, [])
            if writers:
                reason = "open-writer"
                unit["open_files"] += 1
                for writer in writers:
                    if writer not in unit["writers"] and len(unit["writers"]) < SAMPLE:
                        unit["writers"].append(writer)
            elif not known:
                reason = "liveness-unknown"
            elif not stable:
                reason = "owner-unread"
            elif join:
                reason = join["reason"]
            elif fam["inventory_join"] == "opaque-receipt-archives":
                reason = "reader-unqualified"
            else:
                reason = "owner-unjoined"
            if not known:
                uncertainty["liveness_unknown_files"] += 1
                uncertainty["liveness_unknown_bytes"] += allocated
            for target in (out, unit):
                target["files"] += 1
                target["logical_bytes"] += st.st_size
                target["allocated_bytes"] += allocated
            unit["newest_change"] = max(unit["newest_change"], changed)
            unit["record_kinds"][kind] = unit["record_kinds"].get(kind, 0) + 1
            if outcome:
                unit["execution_outcomes"][outcome] = unit["execution_outcomes"].get(outcome, 0) + 1
            account(out, unit, reason, st.st_size, allocated)
            sample = {"path": "/".join(parts), "kind": kind, "reason": reason}
            out["samples"].append(sample)
            out["samples"].sort(key=lambda s: s["path"])
            del out["samples"][SAMPLE:]
        current_fd = inventory_root(work_mount, fam["root"])
        try:
            current_root = receipt_signature(os.fstat(current_fd))
        finally:
            os.close(current_fd)
        if (current_root != receipt_signature(root_stat)
                or receipt_signature(os.fstat(root_fd)) != receipt_signature(root_stat)):
            out["scan_complete"] = False
            out["refusal"] = "controller directory changed during non-atomic inventory; no complete snapshot claimed"
    except FileNotFoundError:
        out["status"] = "absent" if root_fd is None else "incomplete"
        out["scan_complete"] = root_fd is None
    except (OSError, AccountingError) as error:
        out.update(status="incomplete", scan_complete=False,
                   refusal=f"inventory incomplete: {type(error).__name__}; uncounted bytes remain UNKNOWN")
    finally:
        if root_fd is not None:
            os.close(root_fd)
    if not out["scan_complete"]:
        out["status"] = "incomplete"
        # A descriptor may still name an old tree after a canonical ancestor
        # moved. Retain the observed byte prefix, but withdraw its ownership
        # claims rather than rendering historical group labels as current runs.
        units = list(out["_units"].values())
        if units:
            unknown = {"unit": "unknown", "files": out["files"], "logical_bytes": out["logical_bytes"],
                       "allocated_bytes": out["allocated_bytes"], "open_files": sum(u["open_files"] for u in units),
                       "writers": sorted({w["pid"]: w for u in units for w in u["writers"]}.values(),
                                         key=lambda w: w["pid"])[:SAMPLE],
                       "newest_change": max(u["newest_change"] for u in units),
                       "primary_reasons": {"owner-unread": sum(sum(u["primary_reasons"].values()) for u in units)},
                       "_pending": [], "execution_outcomes": {}, "record_kinds": {}}
            for unit in units:
                for field in ("execution_outcomes", "record_kinds"):
                    for key, count in unit[field].items():
                        unknown[field][key] = unknown[field].get(key, 0) + count
            out["_units"] = {"unknown": unknown}
            out["by_primary_reason"] = {"owner-unread": {"files": out["files"] + out["links"],
                                                       "logical_bytes": out["logical_bytes"],
                                                       "allocated_bytes": out["allocated_bytes"]}}
            for sample in out["samples"]:
                sample["reason"] = "owner-unread"
    return out


def load_policy(path):
    path = Path(path)
    raw = path.read_bytes()
    try:
        data = tomllib.loads(raw.decode())
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise PolicyError(f"{path}: does not parse: {error}") from None
    version = data.get("version")
    if type(version) is not int or version not in (1, 2):
        raise PolicyError(f"{path}: version {version!r} is not one this inventory reads (it reads versions 1 and 2)")
    grants = INVENTORY_ONLY if version == 1 else VERSION_TWO
    known = dict(FIELDS, **OPTIONAL) if version == 2 else FIELDS
    for key in sorted(data):
        if key not in ("version", "family") + (("non_writer",) if version == 2 else ()):
            raise PolicyError(f"{path}: unknown key '{key}': {grants}")
    non_writers = load_non_writers(path, data.get("non_writer", []))
    families = data.get("family")
    if not isinstance(families, list) or not families:
        raise PolicyError(f"{path}: declares no [[family]]")
    out, roots = [], []
    for index, fam in enumerate(families):
        where = f"{path}: family {fam.get('name', index)!r}"
        for key in fam:
            if key not in known:
                raise PolicyError(f"{where}: unknown key '{key}': {grants}")
        for key, kind in FIELDS.items():
            if key not in fam:
                raise PolicyError(f"{where}: missing '{key}'")
            if type(fam[key]) is not kind:
                raise PolicyError(f"{where}: '{key}' must be a {kind.__name__}")
        for key, kind in OPTIONAL.items():
            if key in fam and type(fam[key]) is not kind:
                raise PolicyError(f"{where}: '{key}' must be a {kind.__name__}")
        if not NAME.fullmatch(fam["name"]):
            raise PolicyError(f"{where}: name must be kebab-case")
        if any(f["name"] == fam["name"] for f in out):
            raise PolicyError(f"{path}: family {fam['name']!r} is named twice")
        root = fam["root"]
        parts = root.split("/")
        if not root or root.startswith("/"):
            raise PolicyError(f"{where}: root must be relative to the work mount, got {root!r}")
        if ".." in parts or "." in parts or "" in parts:
            raise PolicyError(f"{where}: root may not contain '..', '.' or an empty component, got {root!r}")
        if not 0 <= fam["unit_depth"] <= 6:
            raise PolicyError(f"{where}: unit_depth must be 0..6")
        if "unit_pattern" in fam:
            if not fam["unit_pattern"] or len(fam["unit_pattern"]) > 256:
                raise PolicyError(f"{where}: unit_pattern must contain 1..256 characters")
            try:
                re.compile(fam["unit_pattern"])
            except re.error as error:
                raise PolicyError(f"{where}: invalid unit_pattern: {error}") from None
        if fam["settle_hours"] < 1:
            raise PolicyError(f"{where}: settle_hours must be at least 1")
        if fam["reader"] not in READERS:
            raise PolicyError(f"{where}: reader must be one of {', '.join(READERS)}, got {fam['reader']!r}")
        for key in ("owner", "reader_evidence"):
            if not fam[key].strip():
                raise PolicyError(f"{where}: '{key}' is blank")
        completion, action = fam.get("completion"), fam.get("action")
        if "inventory_join" in fam:
            if fam["inventory_join"] not in INVENTORY_JOINS:
                raise PolicyError(f"{where}: unknown inventory-only join")
            if fam["reader"] != "unmeasured" or any(
                    key in fam for key in ("completion", "action", "archive_budget_mb", "archive_store")):
                raise PolicyError(f"{where}: inventory-only joins grant no completion or archive action/budget")
        if "archive_store" in fam and (fam["archive_store"] != "filestore" or fam.get("action") != "archive"):
            raise PolicyError(f"{where}: archive_store must be filestore and needs action = archive")
        if completion is not None and completion not in COMPLETIONS:
            raise PolicyError(f"{where}: completion must be one of {', '.join(COMPLETIONS)}, got {completion!r}")
        if action is not None:
            if action not in ACTIONS:
                raise PolicyError(f"{where}: action must be one of {', '.join(ACTIONS)}, got {action!r}; "
                                  "no expiry or deletion is built")
            if fam["reader"] != "plain-path":
                raise PolicyError(f"{where}: may not be archived: its reader is {fam['reader']}, and an archive "
                                  "is qualified only for a reader measured to restore from a plain path")
            if completion is None:
                raise PolicyError(f"{where}: an action needs a completion join; age alone never proves completion")
            if fam.get("archive_budget_mb", 0) < 1:
                raise PolicyError(f"{where}: an action needs 'archive_budget_mb' of at least 1, its bound per pass")
        elif "archive_budget_mb" in fam:
            raise PolicyError(f"{where}: 'archive_budget_mb' without an action bounds nothing")
        mine = PurePosixPath(root)
        for other_name, other in roots:
            if mine == other or other in mine.parents or mine in other.parents:
                raise PolicyError(f"{path}: the root of {fam['name']!r} and of {other_name!r} lie inside one another; a byte is counted once")
        roots.append((fam["name"], mine))
        out.append(dict(fam, completion=completion, action=action))
    return {"path": str(path), "version": version, "sha256": hashlib.sha256(raw).hexdigest(), "families": out,
            "non_writers": non_writers}


def load_non_writers(path, rows):
    """The `[[non_writer]]` rows, each validated like a family: every
    field present and typed, nothing else, a unique kebab-case name, a
    reason that is not blank, and writes that are absolute, normalised
    paths. An empty `writes` is a declaration that the process writes
    nothing; leaving the key out is refused, so it is always said."""
    if not isinstance(rows, list):
        raise PolicyError(f"{path}: non_writer must be an array of tables")
    known = dict(NON_WRITER_FIELDS, **NON_WRITER_OPTIONAL)
    out = []
    for index, row in enumerate(rows):
        where = f"{path}: non_writer {row.get('name', index)!r}"
        for key in row:
            if key not in known:
                raise PolicyError(f"{where}: unknown key '{key}'")
        for key in NON_WRITER_FIELDS:
            if key not in row:
                raise PolicyError(f"{where}: missing '{key}'")
        for key, kind in known.items():
            if key in row and type(row[key]) is not kind:
                raise PolicyError(f"{where}: '{key}' must be a {kind.__name__}")
        if not NAME.fullmatch(row["name"]):
            raise PolicyError(f"{where}: name must be kebab-case")
        if any(r["name"] == row["name"] for r in out):
            raise PolicyError(f"{path}: non_writer {row['name']!r} is named twice")
        if row["uid"] < 0:
            raise PolicyError(f"{where}: uid must not be negative")
        for key in ("comm", "why"):
            if not row[key].strip():
                raise PolicyError(f"{where}: '{key}' is blank")
        if "exe" in row and not row["exe"].startswith("/"):
            raise PolicyError(f"{where}: exe must be an absolute path")
        for write in row["writes"]:
            if type(write) is not str or not write.startswith("/"):
                raise PolicyError(f"{where}: every write must be an absolute path, got {write!r}")
            if any(part in ("..", ".", "") for part in write.split("/")[1:]) and write != "/":
                raise PolicyError(f"{where}: a write may not contain '..', '.' or an empty component, got {write!r}")
        out.append(dict(row))
    return out


def iso(epoch):
    return datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def listing(path):
    with os.scandir(path) as entries:
        return sorted(entries, key=lambda e: e.name)


def read_comm(pid_dir):
    try:
        return Path(pid_dir, "comm").read_text().strip() or "?"
    except OSError:
        return "?"


def read_uid(pid_dir):
    """The uid a process's status states, only when its real, effective,
    saved and filesystem uids agree; anything else is no uid at all, so
    it can match no declaration."""
    try:
        for line in Path(pid_dir, "status").read_text().splitlines():
            if line.startswith("Uid:"):
                uids = set(line.split()[1:])
                return int(uids.pop()) if len(uids) == 1 else None
    except (OSError, ValueError):
        pass
    return None


def declared_non_writer(pid_dir, comm, uid, non_writers):
    """The row an unreadable process matches exactly — its uid and comm,
    and its exe when the row names one and the link can be read — or
    None. The exe link of another uid's process is usually unreadable
    without the capability the design refuses, so an unreadable link
    leaves uid and comm to decide; a READABLE one that differs refuses."""
    if uid is None:
        return None
    for row in non_writers:
        if row["uid"] != uid or row["comm"] != comm:
            continue
        if "exe" in row:
            try:
                if os.readlink(Path(pid_dir, "exe")) != row["exe"]:
                    continue
            except OSError:
                pass
        return row["name"]
    return None


def read_liveness(proc_root, non_writers=()):
    """Which regular files any process holds open, by (device, inode),
    and which processes could not be read. A table that cannot be read
    at all is not an empty one. Each unreadable process is named with
    its uid and the `[[non_writer]]` row it matches, if any; `complete`
    still means every process was read, and only the inventory's
    per-family judgement (family_liveness) reads around a declaration.
    The act pass and the release check call this without declarations,
    so an unreadable process of any kind still refuses an archive."""
    live = {"table_read": True, "processes_read": 0, "unreadable": [], "open_by": {},
            "non_writers": {row["name"]: row for row in non_writers}}

    def unreadable(entry, comm):
        uid = read_uid(entry.path)
        live["unreadable"].append({"pid": int(entry.name), "comm": comm, "uid": uid,
                                   "non_writer": declared_non_writer(entry.path, comm, uid, non_writers)})
    try:
        pids = [e for e in listing(proc_root) if e.name.isdigit()]
    except OSError:
        live["table_read"] = False
        live["complete"] = False
        return live
    for entry in sorted(pids, key=lambda e: int(e.name)):
        pid = int(entry.name)
        try:
            fds = listing(os.path.join(entry.path, "fd"))
        except FileNotFoundError:
            continue  # it exited between the two reads
        except OSError:
            unreadable(entry, read_comm(entry.path))
            continue
        comm, refused = read_comm(entry.path), False
        for fd in fds:
            try:
                st = os.stat(fd.path)
            except FileNotFoundError:
                continue
            except OSError:
                refused = True
                continue
            if stat.S_ISREG(st.st_mode):
                live["open_by"].setdefault((st.st_dev, st.st_ino), []).append({"pid": pid, "comm": comm})
        if refused:
            unreadable(entry, comm)
        else:
            live["processes_read"] += 1
    live["complete"] = not live["unreadable"]
    return live


def writes_reach(writes, root):
    """Whether any declared write lies inside the root, is it, or holds it."""
    return any(w == root or w in root.parents or root in w.parents for w in map(PurePosixPath, writes))


def family_liveness(live, fam, work_mount):
    """How much of the process table a family's files can be judged
    against: `read-whole` when every process was read; around declared
    non-writers when every unreadable process matches a row whose writes
    do not reach this family's root; otherwise `unknown` — a table that
    could not be read, a process matching no row, or a declared writer
    reaching the root never counts as 'no writer'."""
    if not live["table_read"]:
        return LIVENESS_UNKNOWN
    if live["complete"]:
        return LIVENESS_WHOLE
    root = PurePosixPath(os.path.abspath(work_mount), fam["root"])
    for process in live["unreadable"]:
        row = live["non_writers"].get(process.get("non_writer"))
        if row is None or writes_reach(row["writes"], root):
            return LIVENESS_UNKNOWN
    return LIVENESS_AROUND


def tally():
    return {"files": 0, "logical_bytes": 0, "allocated_bytes": 0}


def add(t, logical, allocated):
    t["files"] += 1
    t["logical_bytes"] += logical
    t["allocated_bytes"] += allocated


def ident(st):
    """What revalidation compares: the same file, unchanged."""
    return (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns)


def run_of(unit):
    """The run a unit names: its deepest `run-<8 hex>` component."""
    for part in reversed(unit.split("/")):
        match = RUN_DIR.fullmatch(part)
        if match:
            return match.group(1)
    return None


def unit_allowed(fam, unit):
    pattern = fam.get("unit_pattern")
    return pattern is None or (isinstance(unit, str) and re.fullmatch(pattern, unit) is not None)


def unit_name(fam, parts):
    return "/".join(parts[: min(fam["unit_depth"], len(parts) - 1)]) or "."


def recovery_unit_allowed(fam, entry):
    if fam.get("unit_pattern") is None:
        return True  # legacy families retain their existing recovery contract
    parts, root = entry["path"].split("/"), fam["root"].split("/")
    if any(part in ("", ".", "..") for part in parts) or parts[:len(root)] != root:
        return False
    relative = parts[len(root):]
    if not relative:
        return False
    # A manifest label is evidence, not authority over another path. Use
    # the same unit derivation as inventory, under the CURRENT family root.
    actual = unit_name(fam, relative)
    return entry.get("unit") == actual and unit_allowed(fam, actual)


def account(out, unit, reason, logical, allocated):
    add(out["by_primary_reason"].setdefault(reason, tally()), logical, allocated)
    unit["primary_reasons"][reason] = unit["primary_reasons"].get(reason, 0) + 1


def walk_family(fam, work_mount, live, now, seen, uncertainty, record=None, max_reads=200):
    """Walk one family. Files whose reason waits on the completion join
    are held in `_pending` (per unit) and accounted after it."""
    if fam.get("inventory_join"):
        return walk_controller_family(fam, work_mount, live, now, seen, uncertainty, record, max_reads)
    out = {
        "name": fam["name"], "root": fam["root"], "owner": fam["owner"], "reader": fam["reader"],
        "reader_evidence": fam["reader_evidence"], "settle_hours": fam["settle_hours"],
        "completion": fam.get("completion"), "action": fam.get("action"), "status": "read",
        "files": 0, "links": 0, "logical_bytes": 0, "allocated_bytes": 0, "hardlinked_paths": 0,
        "by_primary_reason": {}, "units": [], "units_omitted": {"units": 0, "files": 0, "allocated_bytes": 0},
        "_units": {}, "_partials": [], "_archives": 0, "liveness": family_liveness(live, fam, work_mount),
    }
    known = out["liveness"] != LIVENESS_UNKNOWN
    if fam.get("inventory_join"):
        out["inventory_join"] = fam["inventory_join"]
    here = Path(work_mount)
    for part in PurePosixPath(fam["root"]).parts:
        here = here / part
        try:
            st = os.lstat(here)
        except FileNotFoundError:
            out["status"] = "absent"
            return out
        except OSError as error:
            out["status"], out["refusal"] = "refused", f"{here} could not be read: {error.strerror}"
            return out
        if stat.S_ISLNK(st.st_mode):
            out["status"] = "refused"
            out["refusal"] = f"{here} is a symbolic link; a root is never followed, so its bytes are not counted here"
            return out
        if not stat.S_ISDIR(st.st_mode):
            out["status"], out["refusal"] = "refused", f"{here} is not a directory"
            return out
    root, root_dev = here, st.st_dev
    settle = fam["settle_hours"] * 3600
    units = out["_units"]
    stack = [root]
    while stack:
        directory = stack.pop()
        try:
            entries = listing(directory)
        except FileNotFoundError:
            uncertainty["vanished"] += 1
            continue
        except OSError as error:
            uncertainty["unreadable_dirs"] += 1
            if len(uncertainty["unreadable_sample"]) < SAMPLE:
                uncertainty["unreadable_sample"].append(
                    {"path": str(Path(directory).relative_to(work_mount)), "error": error.strerror or str(error)})
            continue
        for entry in entries:
            try:
                st = os.lstat(entry.path)
            except FileNotFoundError:
                uncertainty["vanished"] += 1
                continue
            except OSError as error:
                uncertainty["unreadable_dirs"] += 1
                if len(uncertainty["unreadable_sample"]) < SAMPLE:
                    uncertainty["unreadable_sample"].append(
                        {"path": str(Path(entry.path).relative_to(work_mount)), "error": error.strerror or str(error)})
                continue
            if stat.S_ISDIR(st.st_mode):
                if st.st_dev == root_dev:
                    stack.append(entry.path)
                else:
                    uncertainty["other_filesystem"] += 1
                continue
            parts = Path(entry.path).relative_to(root).parts
            name = unit_name(fam, parts)
            unit = units.setdefault(name, {"unit": name, "files": 0, "logical_bytes": 0, "allocated_bytes": 0,
                                           "open_files": 0, "writers": [], "newest_change": 0.0,
                                           "primary_reasons": {}, "_pending": []})
            if not stat.S_ISREG(st.st_mode):
                reason = "symlink-not-followed" if stat.S_ISLNK(st.st_mode) else "not-a-regular-file"
                out["links"] += 1
                account(out, unit, reason, 0, 0)
                continue
            key = (st.st_dev, st.st_ino)
            try:
                if key in seen:
                    allocated = 0
                    out["hardlinked_paths"] += 1
                else:
                    seen.add(key)
                    allocated = st.st_blocks * 512
            except AccountingError:
                out.update(status="incomplete", refusal="bounded inode accounting unavailable; uncounted bytes UNKNOWN")
                return out
            changed = max(st.st_mtime, st.st_ctime)
            writers = live["open_by"].get(key)
            if not unit_allowed(fam, name):
                reason = "unit-out-of-scope"
            elif entry.name.endswith(ARCHIVE_SUFFIX):
                reason = "archive"
                out["_archives"] += 1
            elif PARTIAL.fullmatch(entry.name):
                reason = "archive-partial"
                out["_partials"].append(entry.path)
            elif writers:
                reason = "open-writer"
                unit["open_files"] += 1
                for w in writers:
                    if w not in unit["writers"] and len(unit["writers"]) < SAMPLE:
                        unit["writers"].append(w)
            elif now - changed < settle:
                reason = "recently-changed"
            elif fam["reader"] == "unmeasured":
                reason = "reader-unqualified"
            elif not fam.get("completion"):
                reason = "completion-unproven"
            elif not known:
                reason = "liveness-unknown"
            else:
                reason = None  # waits on the join
            if not known:
                uncertainty["liveness_unknown_files"] += 1
                uncertainty["liveness_unknown_bytes"] += allocated
            out["files"] += 1
            out["logical_bytes"] += st.st_size
            out["allocated_bytes"] += allocated
            unit["files"] += 1
            unit["logical_bytes"] += st.st_size
            unit["allocated_bytes"] += allocated
            unit["newest_change"] = max(unit["newest_change"], changed)
            if reason is None:
                unit["_pending"].append((entry.path, ident(st), st.st_size, allocated))
            else:
                account(out, unit, reason, st.st_size, allocated)
    return out


# ---------------------------------------------------------------------
# THE COMPLETION JOIN — read from the system of record, never inferred.
# ---------------------------------------------------------------------

def curl_reader(curl, url, user, header=None, timeout=120):
    """A GET through the reclaim pass's own curl helper (boss-api-curl.sh,
    which waits out a deploy roll), signed as the pass and carrying its
    machine-token header file. Answers (http code, JSON body or None),
    (size refusal, None) at the response bound, or (None, None) when
    nothing answered. A bound is not a server that answered nothing."""
    def read(path):
        argv = [curl, "-sS", "-H", f"x-boss-user: {user}"]
        if header:
            argv += ["-H", header]
        argv += ["-w", "\n%{http_code}", url.rstrip("/") + path]
        process = None
        try:
            process = subprocess.Popen(argv, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            chunks, size, deadline = [], 0, time.monotonic() + timeout
            with selectors.DefaultSelector() as ready:
                ready.register(process.stdout, selectors.EVENT_READ)
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not ready.select(remaining):
                        return None, None
                    chunk = os.read(process.stdout.fileno(), min(CHUNK, RESPONSE_BYTES + 1 - size))
                    if not chunk:
                        break
                    chunks.append(chunk)
                    size += len(chunk)
                    if size > RESPONSE_BYTES:
                        return f"response exceeds {RESPONSE_BYTES} bytes", None
            if process.wait(timeout=max(0.001, deadline - time.monotonic())) != 0:
                return None, None
            body, _, code = b"".join(chunks).rpartition(b"\n")
        except (OSError, subprocess.TimeoutExpired):
            return None, None
        finally:
            if process is not None:
                if process.poll() is None:
                    process.kill()
                process.wait()
                process.stdout.close()
        try:
            code = int(code.strip())
        except ValueError:
            return None, None
        try:
            return code, json.loads(body)
        except ValueError:
            return code, None
    return read


def read_run(record, id8):
    code, body = record(f"/api/jobs/{id8}")
    if code == 404:
        return {"reason": "owner-unknown", "why": f"the record holds no job {id8}"}
    if code != 200 or not isinstance(body, dict):
        return {"reason": "owner-unread", "why": f"the read of job {id8} answered {code if code else 'nothing'}"}
    job_id, kind = str(body.get("id", "")), body.get("kind")
    if kind != "agent-run" or not job_id.startswith(id8):
        return {"reason": "owner-unknown", "why": f"job {job_id or id8} is a {kind}, not an agent run"}
    steps = body.get("steps") if isinstance(body.get("steps"), list) else []
    reported = next((s for s in steps if isinstance(s, dict) and s.get("spec_slug") == "reported"), None)
    info = {"id": job_id, "status": body.get("status"),
            "reported": bool(reported and reported.get("status") == "completed"),
            "reported_at": reported.get("completed_at") if reported else None}
    if info["status"] != "closed":
        return {"reason": "run-open", "record": info}
    if not info["reported"]:
        return {"reason": "run-unreported", "record": info}
    return {"reason": "complete", "record": info}


def read_open_records(record):
    """Every non-terminal packet, whole (step metadata included), paged
    until the rows equal the total. Anything less is unread, never a
    smaller world."""
    rows, offset = [], 0
    for _ in range(OPEN_PAGES_MAX):
        code, body = record(f"/api/jobs?terminal=false&full=true&limit={OPEN_PAGE}&offset={offset}")
        if code != 200 or not isinstance(body, dict) or not isinstance(body.get("data"), list) \
                or type(body.get("total")) is not int:
            return None, f"the open packets could not be read whole (answered {code if code else 'nothing'})"
        page = body["data"]
        rows += page
        offset += len(page)
        if len(rows) >= body["total"]:
            return rows, None
        if not page:
            return None, f"the open packets ended at {len(rows)} of {body['total']}"
    return None, f"more than {OPEN_PAGE * OPEN_PAGES_MAX} open packets; the set was not read whole"


def join_units(names, record, max_reads):
    """name -> {reason, run, record?, referenced_by?, why?}"""
    out, runs, reads = {}, {}, 0
    for name in sorted(names):
        id8 = run_of(name)
        if id8 is None:
            out[name] = {"reason": "owner-unjoined", "why": "no run-<8 hex> directory in the unit's path"}
            continue
        if record is None:
            out[name] = {"reason": "owner-unread", "run": id8, "why": "no system of record named"}
            continue
        if id8 not in runs:
            if reads >= max_reads:
                out[name] = {"reason": "owner-unread", "run": id8,
                             "why": f"the pass's budget of {max_reads} record reads ran out"}
                continue
            reads += 1
            runs[id8] = read_run(record, id8)
        out[name] = dict(runs[id8], run=id8)
    complete = [n for n, j in out.items() if j["reason"] == "complete"]
    if complete:
        rows, why = read_open_records(record)
        texts = None if rows is None else [(str(r.get("id", "?")), json.dumps(r, sort_keys=True)) for r in rows]
        for name in complete:
            if texts is None:
                out[name].update(reason="owner-unread", why=why)
                continue
            hits = [rid for rid, text in texts if out[name]["run"] in text]
            if hits:
                out[name].update(reason="referenced-by-open-record", referenced_by=hits[:SAMPLE])
            else:
                out[name]["reason"] = "candidate"
    return out, reads


# ---------------------------------------------------------------------
# THE MANIFEST AND THE CLAIM.
# ---------------------------------------------------------------------

def fsync_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def load_manifest(manifest):
    """Every line, parsed. Missing is empty; one bad line is a refusal."""
    try:
        text = Path(manifest).read_text()
    except FileNotFoundError:
        return None
    entries = []
    for number, line in enumerate(text.split("\n"), 1):
        if not line:
            continue
        try:
            entry = json.loads(line)
        except ValueError:
            raise LifecycleError(f"manifest {manifest} line {number} does not parse") from None
        if not isinstance(entry, dict) or not isinstance(entry.get("action"), str) \
                or not isinstance(entry.get("path"), str):
            raise LifecycleError(f"manifest {manifest} line {number} is not a lifecycle entry")
        entries.append(entry)
    if text and not text.endswith("\n"):
        raise LifecycleError(f"manifest {manifest} ends in a torn line")
    return entries


def append_manifest(manifest, entry):
    """Append one line, fsync it and its directory, and read it back."""
    line = (json.dumps(entry, sort_keys=True) + "\n").encode()
    fd = os.open(manifest, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o640)
    try:
        written = os.write(fd, line)
        if written != len(line):
            raise LifecycleError(f"manifest {manifest}: short write")
        os.fsync(fd)
        size = os.fstat(fd).st_size
    finally:
        os.close(fd)
    fsync_dir(Path(manifest).parent)
    rfd = os.open(manifest, os.O_RDONLY)
    try:
        if os.pread(rfd, len(line), size - len(line)) != line:
            raise LifecycleError(f"manifest {manifest}: the entry did not read back")
    finally:
        os.close(rfd)


def open_claim(manifest, block):
    path = Path(str(manifest) + ".lock")
    path.parent.mkdir(parents=True, exist_ok=True)
    handle = open(path, "a")
    try:
        fcntl.flock(handle, fcntl.LOCK_EX | (0 if block else fcntl.LOCK_NB))
    except BlockingIOError:
        handle.close()
        return None
    return handle


def latest_by_path(entries):
    last = {}
    for entry in entries:
        last[entry["path"]] = entry
    return last


def last_archived(entries, rel):
    return next((e for e in reversed(entries) if e["path"] == rel and e["action"] == "archived"), None)


# ---------------------------------------------------------------------
# THE ACTUATOR.
# ---------------------------------------------------------------------

def decoded_digest(path):
    """Decode an archive in full: (sha256, length) of what it holds."""
    sha, n = hashlib.sha256(), 0
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(fd, "rb") as raw, gzip.GzipFile(fileobj=raw, mode="rb") as decoded:
        while True:
            chunk = decoded.read(CHUNK)
            if not chunk:
                break
            sha.update(chunk)
            n += len(chunk)
    return sha.hexdigest(), n


def file_digest(path):
    sha, n = hashlib.sha256(), 0
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(fd, "rb") as handle:
        while True:
            chunk = handle.read(CHUNK)
            if not chunk:
                break
            sha.update(chunk)
            n += len(chunk)
    return sha.hexdigest(), n


def keep_owner(fd, uid, gid):
    """Give a new file its original's owner, or prove it already has it."""
    try:
        os.fchown(fd, uid, gid)
        return True
    except PermissionError:
        st = os.fstat(fd)
        return (st.st_uid, st.st_gid) == (uid, gid)


class Refused(Exception):
    def __init__(self, reason, detail=""):
        super().__init__(reason)
        self.reason, self.detail = reason, detail


def release_plain(path, planned):
    """Release the plain copy, only if it is still exactly what was
    archived."""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return
    if not stat.S_ISREG(st.st_mode) or ident(st) != planned:
        raise Refused("changed-before-release", "the plain file changed after its archive was written; both kept")
    os.unlink(path)
    fsync_dir(Path(path).parent)


def release_checked(ctx, path, planned):
    """Re-read every regular FD at the release boundary, not just once
    before compression/upload. This is a fresh observation, not a kernel
    fence against a reader opening after this scan; activation still needs
    independent reader qualification and native acceptance."""
    live = read_liveness(ctx["proc_root"])
    if not live["complete"]:
        raise Refused("liveness-unknown-before-release", "the process table is not wholly readable; both copies kept")
    if tuple(planned[:2]) in live["open_by"]:
        raise Refused("open-reader-before-release", "a process holds the plain copy open; both copies kept")
    release_plain(path, planned)


# Native FILESTORE mode is an explicit publication choice, not an activation
# grant. Legacy families retain their existing local-only behavior. The tree
# policy grants NOACTION; neither a file row nor this receipt changes it.
# Conservative client file bound: content's 2 MiB WHOLE multipart limit,
# less the existing attach framing allowance. The owning suite pins this
# duplicated boundary to the native declaration (a long filename can still
# receive a native 413, which retains rather than relaxing the bound).
FILESTORE_LIMIT = 2096128
FILE_ID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")


def native_archive(ctx, fam, archive, entry):
    if fam.get("archive_store") != "filestore":
        return None
    store = ctx.get("archive_store")
    if store is None:
        raise Refused("filestore-unverified", "native verification selected but no signed FILESTORE adapter is available")
    size = os.lstat(archive).st_size
    if size > FILESTORE_LIMIT:
        raise Refused("filestore-unverified", "archive exceeds the existing FILESTORE file limit; plain copy retained")
    try:
        row, remote = store(archive, entry)
        digest, actual_size = file_digest(archive)
        if not isinstance(row, dict) or not isinstance(remote, bytes) or len(remote) > FILESTORE_LIMIT:
            raise ValueError("malformed or oversized native response")
        target = {"kind": "job", "id": entry["run"]["job"]}
        if (not isinstance(row.get("id"), str) or not FILE_ID.fullmatch(row["id"])
                or row.get("target") != target or row.get("deleted_at") is not None
                or row.get("sha256") != digest or type(row.get("size_bytes")) is not int
                or row["size_bytes"] != actual_size or len(remote) != actual_size
                or hashlib.sha256(remote).hexdigest() != digest):
            raise ValueError("native identity, target, size or whole archive bytes differ")
        # The door answers an upload of bytes this target already holds with
        # the EXISTING row, and that row keeps its ORIGINAL uploader
        # (reuse_presented in crates/core/boss-content/src/files/http.rs), so
        # a non-empty uploaded_by proved nothing about who attached it
        # (review bf8e5e15 N4). The row must name the actor this adapter
        # signs as. Our own earlier attachment still verifies: a pass whose
        # upload ACK was lost, and a second identical file in the same run.
        # Another actor's attachment retains, because this pass did not make
        # it and cannot say what will keep it.
        actor = getattr(store, "actor", None)
        if not isinstance(actor, str) or not actor or row.get("uploaded_by") != actor:
            raise ValueError("native row was not attached by this archiving actor")
        # Decode incrementally and stop at the manifest's original byte bound.
        # A compressed bomb or a different logical member never earns release.
        original, count = hashlib.sha256(), 0
        with gzip.GzipFile(fileobj=io.BytesIO(remote)) as packed:
            while True:
                chunk = packed.read(min(CHUNK, entry["logical_bytes"] - count + 1))
                if not chunk:
                    break
                count += len(chunk)
                if count > entry["logical_bytes"]:
                    raise ValueError("decoded native archive exceeds original member bound")
                original.update(chunk)
        if (original.hexdigest(), count) != (entry["sha256"], entry["logical_bytes"]):
            raise ValueError("native archive does not decode to the original member")
        return {"file_id": row["id"], "target": target, "uploaded_by": row["uploaded_by"],
                "archive_sha256": digest, "archive_bytes": actual_size,
                "member": {"path": entry["path"], "sha256": entry["sha256"], "bytes": count},
                "policy": ctx["policy_id"], "run": entry["run"]}
    except (OSError, ValueError, KeyError, TypeError, EOFError, zlib.error, subprocess.SubprocessError) as error:
        raise Refused("filestore-unverified", f"native archive verification refused: {error}") from None


def filestore_adapter(curl, sor_url, user, header, ports_path):
    """The sidecar already has curl, its signed header and the source port
    roster. No installed boss CLI, credential discovery or new grant assumed.
    Only the SoR host at its registered content port can receive the header.
    Unknown configuration or a lost upload ACK retains for this pass, and
    one call never retries a write. A LATER pass does send it again: the
    recovery of an archived entry with no FILESTORE receipt POSTs the same
    bytes (review bf8e5e15 N5). That is idempotent only because the content
    door answers a same-target duplicate with 200 and the existing row
    (reuse_presented), and native_archive then requires that row to name
    this adapter's own actor. It never searches for a write it cannot name.
    """
    base = urlsplit(sor_url)
    try:
        identity = json.loads(user) if user else None
    except ValueError:
        identity = None
    # The door records a new row's uploaded_by as the `id` of the signed
    # x-boss-user JSON, so that id is the actor a verified row must name.
    actor = identity.get("id") if isinstance(identity, dict) else None
    if (base.scheme not in ("http", "https") or not base.hostname or base.username
            or base.password or base.path not in ("", "/") or base.query or base.fragment
            or not isinstance(actor, str) or not actor or not header):
        raise LifecycleError("FILESTORE needs the existing signed SoR URL/user/header")
    rows = [line.split("=", 1)[1] for line in Path(ports_path).read_text().splitlines()
            if line.startswith("content=")]
    if len(rows) != 1 or not rows[0].isdigit() or not 1 <= int(rows[0]) <= 65535:
        raise LifecycleError("registered content port unavailable")
    host = f"[{base.hostname}]" if ":" in base.hostname else base.hostname
    url = urlunsplit((base.scheme, f"{host}:{rows[0]}", "", "", ""))

    def request(path, fields=()):
        with tempfile.TemporaryDirectory(prefix="artifact-filestore-") as tmp:
            output = Path(tmp) / "body"
            argv = [curl, "--silent", "--show-error", "--max-time", "20", "--max-redirs", "0",
                    "--max-filesize", str(FILESTORE_LIMIT), "--proto", "=http,https",
                    "-H", f"x-boss-user: {user}", "-H", header,
                    "--output", str(output), "--write-out", "%{http_code}"]
            argv.extend(fields)
            done = subprocess.run(argv + [url + path], capture_output=True, timeout=25)
            if done.returncode or done.stdout not in (b"200", b"201"):
                raise ValueError("FILESTORE request refused or unavailable; upload outcome may be unknown")
            with open(output, "rb") as handle:
                body = handle.read(FILESTORE_LIMIT + 1)
            if len(body) > FILESTORE_LIMIT:
                raise ValueError("FILESTORE response exceeds bounded file limit")
            return body

    def store(archive, entry):
        if "filestore" in entry:
            prior = entry["filestore"]
            if not isinstance(prior, dict):
                raise ValueError("malformed prior FILESTORE identity")
            # Recovery reads the SAME immutable ID; never falls back to a new
            # upload when the prior receipt is malformed or unreadable.
            fid = prior.get("file_id")
            if not isinstance(fid, str) or not FILE_ID.fullmatch(fid):
                raise ValueError("malformed prior FILESTORE identity")
            # Current target membership is read from the native row roster.
            from urllib.parse import urlencode
            rows = json.loads(request("/api/files?" + urlencode({"target_kind": "job", "target_id": entry["run"]["job"]})))
            matches = [row for row in rows if isinstance(row, dict) and row.get("id") == fid] if isinstance(rows, list) else []
            if len(matches) != 1:
                raise ValueError("prior FILESTORE identity not uniquely present on native target")
            row = matches[0]
        else:
            quoted_path = str(archive).replace('\\', '\\\\').replace('"', '\\"')
            row = json.loads(request("/api/files", [
                "--form-string", "target_kind=job", "--form-string", "target_id=" + entry["run"]["job"],
                "--form", 'file=@"' + quoted_path + '";type=application/gzip']))
            fid = row.get("id") if isinstance(row, dict) else None
            if not isinstance(fid, str) or not FILE_ID.fullmatch(fid):
                raise ValueError("native upload returned no immutable file identity")
        return row, request("/api/files/" + fid)
    store.actor = actor
    return store


def archive_one(ctx, fam, join, path, planned):
    """One candidate, every phase revalidated. Returns the manifest entry
    on success; raises Refused with the plain copy intact otherwise."""
    work = ctx["work_real"]
    path = Path(path)
    rel = str(path.relative_to(ctx["work_mount"]))
    parent = path.parent
    if os.path.realpath(parent) != os.path.join(work, str(Path(rel).parent)):
        raise Refused("path-escaped", "a directory on the path is no longer the one planned")
    try:
        src = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError:
        raise Refused("changed-since-plan", "the planned file is gone or is now a link") from None
    tmp, tfd = parent / f".{path.name}.archive-tmp-{os.getpid()}", None
    try:
        st = os.fstat(src)
        if not stat.S_ISREG(st.st_mode) or ident(st) != planned:
            raise Refused("changed-since-plan", "not the file the plan saw")
        if st.st_nlink != 1:
            raise Refused("hardlinked", "its bytes are shared with another path")
        if (st.st_dev, st.st_ino) in ctx["live"]["open_by"]:
            raise Refused("open-writer", "a process opened it since the plan")
        archive = parent / (path.name + ARCHIVE_SUFFIX)
        if os.path.lexists(archive):
            raise Refused("archive-name-taken", f"{archive.name} already stands")
        fs = os.statvfs(parent)
        if fs.f_bavail * fs.f_frsize < st.st_size + WORK_MARGIN:
            raise Refused("no-working-space", "too little free space to write the archive beside it")
        # The archive is keyed to the run's job, which is the native target
        # it is attached to (review bf8e5e15 N6, measured by
        # test_identical_evidence_in_two_runs_is_archived_to_each_runs_own_native_object).
        # An archive is deterministic (mtime 0), and the content door holds
        # ONE row per object_key sha256/<digest>, answering the same bytes
        # only on the same target. With no name in the header, identical
        # evidence in two runs made one object, and the second run's upload
        # was refused 409 on every pass, so it was retained forever. The job
        # id rides in the gzip header's name field. Decoding ignores that
        # field, so the member, its hash and the restore are unchanged.
        # Identical files within ONE run still share that run's one object.
        # An id the record answers that is not a job id is not a name this
        # header can carry faithfully, so it retains.
        job = join["record"]["id"]
        if not isinstance(job, str) or not FILE_ID.fullmatch(job):
            raise Refused("unkeyed-run", "the run's job id cannot key its archive")
        tfd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        sha, n = hashlib.sha256(), 0
        with os.fdopen(os.dup(tfd), "wb") as sink, \
                gzip.GzipFile(filename="job-" + job, mode="wb", fileobj=sink, mtime=0) as packed:
            while True:
                chunk = os.read(src, CHUNK)
                if not chunk:
                    break
                sha.update(chunk)
                n += len(chunk)
                packed.write(chunk)
        os.fsync(tfd)
        if ident(os.fstat(src)) != planned or n != st.st_size:
            raise Refused("changed-while-reading", "the file changed while it was read")
        digest = sha.hexdigest()
        if decoded_digest(tmp) != (digest, n):
            raise Refused("hash-mismatch", "the archive does not decode to the original's bytes")
        os.fchmod(tfd, stat.S_IMODE(st.st_mode))
        if not keep_owner(tfd, st.st_uid, st.st_gid):
            raise Refused("cannot-preserve-ownership", "the archive could not be given the original's owner")
        os.fsync(tfd)
        packed_alloc = os.fstat(tfd).st_blocks * 512
        if packed_alloc >= st.st_blocks * 512:
            raise Refused("no-saving", "the archive would take as many blocks as the original")
        try:
            os.link(tmp, archive)
        except FileExistsError:
            raise Refused("archive-name-taken", f"{archive.name} appeared while the archive was written") from None
        os.unlink(tmp)
        fsync_dir(parent)
    except BaseException:
        # The temporary is this pass's own partial write and the original
        # is untouched, so it goes; a pass that DIED leaves it for the
        # next one's recovery instead.
        if tfd is not None:
            try:
                os.unlink(tmp)
            except FileNotFoundError:
                pass
        raise
    finally:
        os.close(src)
        if tfd is not None:
            os.close(tfd)
    entry = {
        "action": "archived", "at": iso(ctx["now"]), "path": rel,
        "archive": str(archive.relative_to(ctx["work_mount"])),
        "family": fam["name"], "owner": fam["owner"], "unit": join["unit"],
        "run": {"id": join["run"], "job": join["record"]["id"], "status": join["record"]["status"],
                "reported_at": join["record"]["reported_at"]},
        "dev": st.st_dev, "ino": st.st_ino, "logical_bytes": n, "allocated_bytes": st.st_blocks * 512,
        "archive_allocated_bytes": packed_alloc, "archive_bytes": os.lstat(archive).st_size,
        "sha256": digest, "mode": stat.S_IMODE(st.st_mode), "uid": st.st_uid, "gid": st.st_gid,
        "atime_ns": st.st_atime_ns, "mtime_ns": st.st_mtime_ns,
        "policy": ctx["policy_id"],
    }
    append_manifest(ctx["manifest"], entry)
    receipt = native_archive(ctx, fam, archive, entry)
    if receipt is not None:
        entry["filestore"] = receipt
        append_manifest(ctx["manifest"], entry)
    release_checked(ctx, path, planned)
    append_manifest(ctx["manifest"], {"action": "released", "at": iso(ctx["now"]), "path": rel,
                                      "sha256": digest, "archive": entry["archive"]})
    return entry


def conflict(act, kind, path, detail):
    act["conflicts"].append({"kind": kind, "path": path, "detail": detail})


def recover(ctx, act, entries, partials):
    """Finish or report what an interrupted pass left. Returns the paths
    it handled, so the candidates loop does not touch them again."""
    handled, work = set(), Path(ctx["work_mount"])
    for rel, last in sorted(latest_by_path(entries).items()):
        if last["action"] != "archived":
            continue
        handled.add(str(work / rel))
        plain, archive = work / rel, work / last["archive"]
        plain_here = os.path.lexists(plain)
        try:
            astat = os.lstat(archive)
            verified = stat.S_ISREG(astat.st_mode) and \
                decoded_digest(archive) == (last["sha256"], last["logical_bytes"])
        except (OSError, EOFError, zlib.error, gzip.BadGzipFile):
            verified = False
        if not verified:
            conflict(act, "archive-unverified", rel, "an archived entry whose archive is missing or does not decode; "
                     + ("the plain copy is kept" if plain_here else "NO plain copy stands either"))
            continue
        try:
            fam = next((f for f in ctx["acting"] if f["name"] == last["family"]), None)
            if fam is None:
                raise Refused("policy-changed", "archive family no longer grants this action")
            if not recovery_unit_allowed(fam, last):
                raise Refused("unit-out-of-scope", "the archived unit no longer matches its family's path pattern")
            # recovery_unit_allowed reads the path STRING. Bind where it
            # actually resolves, and the archive label to the one name a
            # fresh pass writes, as archive_one does (review d2f5016a: a
            # symlinked session directory, or a '..' label, otherwise carried
            # release and restore into another actor's tree).
            if fam.get("unit_pattern") is not None and (
                    last.get("archive") != rel + ARCHIVE_SUFFIX
                    or os.path.realpath(plain.parent) != os.path.join(ctx["work_real"], str(Path(rel).parent))):
                raise Refused("path-escaped", "the archived path or its archive label no longer resolves where it was planned")
            receipt = native_archive(ctx, fam, archive, last)
            if receipt is not None:
                # Persist the immutable ID before the same release boundary as
                # a fresh archive. A crash or failed flush must retain plain.
                append_manifest(ctx["manifest"], dict(last, filestore=receipt))
        except OSError as error:
            raise LifecycleError(f"native recovery receipt was not durable: {error}") from None
        except Refused as refused:
            conflict(act, refused.reason, rel, refused.detail)
            continue
        if plain_here:
            try:
                pst = os.lstat(plain)
                same = stat.S_ISREG(pst.st_mode) and file_digest(plain) == (last["sha256"], last["logical_bytes"])
            except OSError:
                same = False
            if not same:
                conflict(act, "plain-differs-from-archive", rel,
                         "the plain file no longer matches its archive; both kept for a person to judge")
                continue
            if (pst.st_dev, pst.st_ino) in ctx["live"]["open_by"]:
                conflict(act, "open-writer-on-archived", rel, "a process holds the plain copy open; release waits")
                continue
            try:
                release_checked(ctx, plain, ident(pst))
            except Refused as refused:
                conflict(act, refused.reason, rel, refused.detail)
                continue
        append_manifest(ctx["manifest"], {"action": "released", "at": iso(ctx["now"]), "path": rel,
                                          "sha256": last["sha256"], "archive": last["archive"], "recovered": True,
                                          **({"filestore": receipt} if receipt else {})})
        act["recovered"] += 1
    for partial in sorted(partials):
        partial = Path(partial)
        match = PARTIAL.fullmatch(partial.name)
        original = partial.parent / match.group(1)
        rel = str(partial.relative_to(work))
        beside = original if match.group(2) == "archive" else original.with_name(original.name + ARCHIVE_SUFFIX)
        try:
            ost = os.lstat(beside)
        except FileNotFoundError:
            ost = None
        if ost is None or not stat.S_ISREG(ost.st_mode):
            conflict(act, "partial-without-original", rel, f"no {beside.name} stands beside it; kept")
            continue
        os.unlink(partial)
        fsync_dir(partial.parent)
        act["partials_cleared"] += 1
    return handled


def refuse(act, reason, rel, detail=""):
    act["refused"][reason] = act["refused"].get(reason, 0) + 1
    if len(act["refused_sample"]) < SAMPLE:
        act["refused_sample"].append({"path": rel, "reason": reason, "detail": detail})


def act_pass(ctx, plan, archives_seen, partials, record, max_reads, proc_root):
    act = {"status": "ran", "archived_files": 0, "logical_bytes": 0, "allocated_bytes_before": 0,
           "archive_allocated_bytes": 0, "saved_allocated_bytes": 0, "budget_bytes": 0,
           "refused": {}, "refused_sample": [], "archived_sample": [], "recovered": 0,
           "partials_cleared": 0, "conflicts": [], "manifest": str(ctx["manifest"]) if ctx["manifest"] else None}
    budgets = {fam["name"]: fam["archive_budget_mb"] << 20 for fam in ctx["acting"]}
    act["budget_bytes"] = sum(budgets.values())
    if ctx["manifest"] is None:
        act.update(status="refused", refusal="no manifest named; nothing is archived without one")
        return act
    claim = open_claim(ctx["manifest"], block=False)
    if claim is None:
        act.update(status="refused", refusal="another lifecycle pass holds the claim")
        return act
    with claim:
        try:
            entries = load_manifest(ctx["manifest"])
        except LifecycleError as error:
            act.update(status="refused", refusal=str(error))
            return act
        if entries is None and archives_seen:
            act.update(status="refused", refusal=f"{archives_seen} archive(s) stand but the manifest "
                                                 f"{ctx['manifest']} is absent; nothing acts until it is found")
            return act
        live = read_liveness(proc_root)
        if not live["complete"]:
            act.update(status="refused", refusal="the process table could not be read whole at act time")
            return act
        ctx["live"] = live
        try:
            handled = recover(ctx, act, entries or [], partials)
        except LifecycleError as error:
            act.update(status="refused", refusal=f"recovery stopped: {error}")
            return act
        units = sorted({unit for _, unit, _, _, _, _ in plan})
        fresh, _ = join_units(units, record, max_reads) if units else ({}, 0)
        spent = dict.fromkeys(budgets, 0)
        for fam, unit, path, planned, size, allocated in plan:
            rel = str(Path(path).relative_to(ctx["work_mount"]))
            if path in handled:
                continue
            now_join = fresh.get(unit, {"reason": "owner-unread"})
            if now_join["reason"] != "candidate":
                refuse(act, f"raced:{now_join['reason']}", rel, now_join.get("why", ""))
                continue
            if spent[fam["name"]] + size > budgets[fam["name"]]:
                refuse(act, "budget-exhausted", rel)
                continue
            try:
                entry = archive_one(ctx, fam, dict(now_join, unit=unit), path, planned)
            except Refused as refused:
                refuse(act, refused.reason, rel, refused.detail)
                continue
            except LifecycleError as error:
                # The manifest itself failed: nothing more acts this pass.
                act.update(status="refused", refusal=str(error))
                break
            except (OSError, EOFError, zlib.error) as error:
                refuse(act, "io-error", rel, str(error))
                continue
            spent[fam["name"]] += size
            act["archived_files"] += 1
            act["logical_bytes"] += entry["logical_bytes"]
            act["allocated_bytes_before"] += entry["allocated_bytes"]
            act["archive_allocated_bytes"] += entry["archive_allocated_bytes"]
            if len(act["archived_sample"]) < SAMPLE:
                act["archived_sample"].append({"path": rel, "sha256": entry["sha256"],
                                               "logical_bytes": entry["logical_bytes"]})
        act["saved_allocated_bytes"] = act["allocated_bytes_before"] - act["archive_allocated_bytes"]
    return act


# ---------------------------------------------------------------------
# THE RESTORE DOOR.
# ---------------------------------------------------------------------

def restore(path, manifest, work_mount, now):
    """Give an archived file back at its literal path, verified."""
    path = Path(os.path.abspath(path))
    work = Path(os.path.abspath(work_mount))
    rel = os.path.relpath(path, work)
    if rel.startswith(".."):
        raise LifecycleError(f"{path} is not under the work mount {work}")
    with open_claim(manifest, block=True):
        if os.path.lexists(path):
            raise LifecycleError(f"a file already stands at {path}; nothing restored over it")
        entries = load_manifest(manifest) or []
        last = latest_by_path(entries).get(rel)
        archived = last_archived(entries, rel)
        if last is None or last["action"] != "released" or archived is None:
            raise LifecycleError(f"no archive recorded for {rel} (its last manifest entry: "
                                 f"{last['action'] if last else 'none'})")
        # A label is evidence, not authority over another path: this door
        # unlinks what it names, so it names only this path's own archive
        # (review d2f5016a P2b: a '..' label unlinked a file outside the root).
        if archived.get("archive") != rel + ARCHIVE_SUFFIX:
            raise LifecycleError(f"the recorded archive {archived.get('archive')!r} is not the archive of {rel}; "
                                 "nothing restored or removed")
        archive = work / archived["archive"]
        fs = os.statvfs(path.parent)
        if fs.f_bavail * fs.f_frsize < archived["logical_bytes"] + WORK_MARGIN:
            raise LifecycleError(f"too little free space beside {path} to restore {archived['logical_bytes']} bytes")
        tmp = path.parent / f".{path.name}.restore-tmp-{os.getpid()}"
        tfd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        try:
            sha, n = hashlib.sha256(), 0
            try:
                afd = os.open(archive, os.O_RDONLY | os.O_NOFOLLOW)
                with os.fdopen(afd, "rb") as raw, gzip.GzipFile(fileobj=raw, mode="rb") as decoded:
                    while True:
                        chunk = decoded.read(CHUNK)
                        if not chunk:
                            break
                        sha.update(chunk)
                        n += len(chunk)
                        # A successful write may still be short (disk/quota
                        # exhaustion or a signal). Only installed bytes count.
                        remaining = memoryview(chunk)
                        while remaining:
                            written = os.write(tfd, remaining)
                            if written <= 0:
                                raise OSError("restore temporary write made no progress")
                            remaining = remaining[written:]
            except (OSError, EOFError, zlib.error, gzip.BadGzipFile) as error:
                raise LifecycleError(f"the archive {archive} does not decode: {error}") from None
            if (sha.hexdigest(), n) != (archived["sha256"], archived["logical_bytes"]):
                raise LifecycleError(f"the archive {archive} decodes to other bytes than the manifest recorded")
            os.fchmod(tfd, archived["mode"])
            if not keep_owner(tfd, archived["uid"], archived["gid"]):
                raise LifecycleError(f"{path} could not be given its original owner {archived['uid']}:{archived['gid']}")
            os.fsync(tfd)
            # The decoder's digest alone says nothing about the file that
            # reached disk. Preserve the sole archive unless that file agrees.
            if file_digest(tmp) != (archived["sha256"], archived["logical_bytes"]):
                raise LifecycleError(f"restore temporary {tmp} differs from the manifest")
            # Readback may update atime. Restore and persist metadata only
            # after verification, before installing the exact original.
            os.utime(tmp, ns=(archived["atime_ns"], archived["mtime_ns"]), follow_symlinks=False)
            os.fsync(tfd)
            try:
                os.link(tmp, path)
            except FileExistsError:
                raise LifecycleError(f"a file appeared at {path}; nothing restored over it") from None
        except BaseException:
            os.close(tfd)
            try:
                os.unlink(tmp)
            except FileNotFoundError:
                pass
            raise
        os.close(tfd)
        os.unlink(tmp)
        fsync_dir(path.parent)
        append_manifest(manifest, {"action": "restored", "at": iso(now), "path": rel,
                                   "sha256": archived["sha256"], "archive": archived["archive"]})
        os.unlink(archive)
        fsync_dir(path.parent)
    return {"path": str(path), "sha256": archived["sha256"], "logical_bytes": archived["logical_bytes"]}


# ---------------------------------------------------------------------
# THE PASS.
# ---------------------------------------------------------------------

def finish_family(out, joins, plan, candidates):
    """Account the files that waited on the join, under its answer."""
    for name, unit in out.pop("_units").items():
        pending = unit.pop("_pending")
        if not pending:
            continue
        join = joins.get((out["name"], name), {"reason": "owner-unread", "why": "not joined"})
        unit["join"] = {k: v for k, v in join.items()}
        unit_candidates = tally()
        for path, planned, size, allocated in pending:
            reason = join["reason"]
            if reason == "candidate":
                if allocated <= BLOCK:
                    reason = "below-archive-floor"
                else:
                    add(unit_candidates, size, allocated)
                    plan.append((out, name, path, planned, size, allocated))
            account(out, unit, reason, size, allocated)
        if unit_candidates["files"]:
            candidates.append({"family": out["name"], "unit": name, "run": join.get("run"), **unit_candidates})


def rank_units(out, units, unit_limit):
    ranked = sorted(units, key=lambda u: (-u["allocated_bytes"], -u["logical_bytes"], u["unit"]))
    for u in ranked:
        u.pop("_pending", None)
        u["writers"].sort(key=lambda w: w["pid"])
        u["newest_change"] = iso(u["newest_change"]) if u["files"] else None
    out["units"] = ranked[:unit_limit]
    for u in ranked[unit_limit:]:
        out["units_omitted"]["units"] += 1
        out["units_omitted"]["files"] += u["files"]
        out["units_omitted"]["allocated_bytes"] += u["allocated_bytes"]
        out["units_omitted"]["logical_bytes"] = out["units_omitted"].get("logical_bytes", 0) + u["logical_bytes"]


def mount_reading(work_mount, reserve_bytes):
    reading = {"path": str(work_mount), "reserve_bytes": reserve_bytes}
    try:
        fs = os.statvfs(work_mount)
    except OSError as error:
        reading["unread"] = error.strerror or str(error)
        return reading
    reading["capacity_bytes"] = fs.f_frsize * fs.f_blocks
    reading["free_bytes"] = fs.f_frsize * fs.f_bavail
    reading["shortfall_bytes"] = max(0, reserve_bytes - reading["free_bytes"])
    return reading


def _inventory_pass(policy, work_mount, proc_root, now, reserve_bytes, unit_limit=40, record=None,
                    manifest=None, act=False, max_reads=200, archive_store=None, seen=None):
    work_mount = Path(work_mount)
    live = read_liveness(proc_root, policy.get("non_writers", ()))
    uncertainty = {"liveness_unknown_files": 0, "liveness_unknown_bytes": 0, "unreadable_dirs": 0,
                   "unreadable_sample": [], "vanished": 0, "other_filesystem": 0}
    seen = set() if seen is None else seen
    families, inventory_families = [], []
    for family in policy["families"]:
        if family.get("inventory_join"):
            inventory_families.append(family)
        else:
            families.append(walk_family(family, work_mount, live, now, seen, uncertainty,
                                        record=record, max_reads=max_reads))
    waiting = [(fam["name"], name) for fam in families for name, u in fam["_units"].items() if u["_pending"]]
    joined, reads = join_units({name for _, name in waiting}, record, max_reads) if waiting else ({}, 0)
    joins = {(fam_name, name): joined[name] for fam_name, name in waiting}
    # Inventory-only ownership must not consume the existing completion
    # join's budget first (review cc09f6bf B2). It uses only the remainder;
    # an exhausted budget keeps its ownership unknown, without extra reads.
    controller_reads = 0
    for family in inventory_families:
        out = walk_family(family, work_mount, live, now, seen, uncertainty,
                          record=record, max_reads=max(0, max_reads - reads - controller_reads))
        controller_reads += out.get("_record_reads", 0)
        families.append(out)
    walked = {family["name"]: family for family in families}
    families = [walked[family["name"]] for family in policy["families"]]
    plan, candidates = [], []
    by_name = {f["name"]: f for f in policy["families"]}
    for fam in families:
        units = list(fam["_units"].values())
        finish_family(fam, joins, plan, candidates)
        rank_units(fam, units, unit_limit)
    totals = {"files": 0, "logical_bytes": 0, "allocated_bytes": 0, "by_primary_reason": {}}
    for fam in families:
        # `links` too, so the per-reason files sum to files + links here as they
        # do per family; the totals named no links before (backlog ea54c3ff).
        for key in ("files", "links", "logical_bytes", "allocated_bytes"):
            totals[key] = totals.get(key, 0) + fam[key]
        for reason, t in fam["by_primary_reason"].items():
            into = totals["by_primary_reason"].setdefault(reason, tally())
            for key in into:
                into[key] += t[key]
    acting = [f for f in policy["families"] if f.get("action") == "archive"]
    accounting_complete = (not getattr(seen, "error", None)
                           and all(f["status"] in ("read", "absent") and f.get("scan_complete", True) for f in families)
                           and not any(uncertainty[k] for k in ("unreadable_dirs", "vanished", "other_filesystem")))
    policy_id = {"path": policy["path"], "version": policy["version"], "sha256": policy["sha256"]}
    # The declarations this pass relied on, so its judgement can be reread
    # (design 45ba4201): a family is judged around them only when EVERY
    # unreadable process matched a row, so when any family was, all of them
    # were relied on — by pid and row, bounded like every other sample.
    relied = live["unreadable"] if any(f["liveness"] == LIVENESS_AROUND for f in families) else []
    by_row = {}
    for process in relied:
        by_row[process["non_writer"]] = by_row.get(process["non_writer"], 0) + 1
    report = {
        "schema": SCHEMA,
        "mode": "dry-run",
        "mutated": False,
        "accounting_complete": accounting_complete,
        "byte_scope": "regular-file observations; directory overhead excluded" if accounting_complete else
                      "known partial regular-file observations; uncounted bytes UNKNOWN",
        "actions": ("none: " + (INVENTORY_ONLY if policy["version"] == 1 else "no family grants an action")
                    if not acting else "archive: " + ", ".join(f["name"] for f in acting)
                    + ("" if act else " (granted, but this is a dry run)")),
        "observed_at": iso(now),
        "policy": policy_id,
        "mount": mount_reading(work_mount, reserve_bytes),
        "liveness": {
            "table_read": live["table_read"],
            "processes_read": live["processes_read"],
            "unreadable_processes": len(live["unreadable"]),
            "unreadable_sample": live["unreadable"][:SAMPLE],
            "undeclared_processes": sum(1 for p in live["unreadable"] if p["non_writer"] is None),
            "relied_on_processes": len(relied),
            "relied_on_sample": relied[:SAMPLE],
            "relied_on_by_row": by_row,
            "open_regular_files": len(live["open_by"]),
        },
        "families": [{k: v for k, v in fam.items() if not k.startswith("_")} for fam in families],
        "totals": totals,
        "candidates": sorted(candidates, key=lambda c: (c["family"], c["unit"])),
        "candidate_bytes": sum(c["allocated_bytes"] for c in candidates),
        "record_reads": reads + controller_reads,
        "uncertainty": uncertainty,
        "reasons": REASONS,
    }
    if act and acting:
        acting_names = {f["name"] for f in acting}
        ctx = {"work_mount": work_mount, "work_real": os.path.realpath(work_mount), "now": now,
               "manifest": Path(manifest) if manifest else None, "acting": acting, "policy_id": policy_id,
               "archive_store": archive_store, "proc_root": proc_root}
        fam_plan = [(by_name[out["name"]], unit, path, planned, size, allocated)
                    for out, unit, path, planned, size, allocated in sorted(plan, key=lambda p: p[2])
                    if out["name"] in acting_names]
        archives_seen = sum(f["_archives"] for f in families)
        partials = [p for f in families if f["name"] in acting_names for p in f["_partials"]]
        report["mode"] = "act"
        if accounting_complete:
            report["act"] = act_pass(ctx, fam_plan, archives_seen, partials, record, max_reads, proc_root)
        else:
            report["act"] = {"status": "refused", "refusal": "inventory incomplete; every original retained",
                             "archived_files": 0, "logical_bytes": 0, "allocated_bytes_before": 0,
                             "archive_allocated_bytes": 0, "saved_allocated_bytes": 0, "budget_bytes": 0,
                             "refused": {}, "refused_sample": [], "archived_sample": [], "recovered": 0,
                             "partials_cleared": 0, "conflicts": [], "manifest": str(manifest) if manifest else None}
        a = report["act"]
        report["mutated"] = bool(a["archived_files"] or a["recovered"] or a["partials_cleared"])
    report["retention"] = retention(report, {f["name"] for f in acting})
    return report


def run_inventory(policy, work_mount, proc_root, now, reserve_bytes, unit_limit=40, record=None,
                  manifest=None, act=False, max_reads=200, archive_store=None):
    index = AccountingIndex() if any(f.get("inventory_join") for f in policy["families"]) else None
    try:
        return _inventory_pass(policy, work_mount, proc_root, now, reserve_bytes, unit_limit, record,
                               manifest, act, max_reads, archive_store, seen=index)
    finally:
        if index is not None:
            index.close()


def retention(report, acting):
    """The reserve, named: what the mount is short, what the lifecycle may
    free (the candidates of a family that acts, an upper bound since an
    archive keeps its compressed bytes), and every other byte by family,
    owner and reason with what clears it, largest first. `says` is the one
    line the hourly pass hands the disk incident."""
    owners = {f["name"]: f["owner"] for f in report["families"]}
    freeable, rows = 0, []
    for fam in report["families"]:
        for reason, t in fam["by_primary_reason"].items():
            if reason == "candidate" and fam["name"] in acting:
                freeable += t["allocated_bytes"]
                continue
            if t["allocated_bytes"]:
                rows.append({"family": fam["name"], "owner": owners[fam["name"]], "reason": reason,
                             "files": t["files"], "allocated_bytes": t["allocated_bytes"],
                             "clears_when": CLEARS[reason]})
    rows.sort(key=lambda r: (-r["allocated_bytes"], r["family"], r["reason"]))
    m = report["mount"]
    short = m.get("shortfall_bytes")
    met = None if short is None else short <= freeable
    if short is None:
        reading = f"{m['path']} unread ({m.get('unread')}), so its reserve cannot be judged"
    elif short:
        reading = (f"{m['path']} {gib(m['free_bytes'])} free, {gib(short)} short of its "
                   f"{gib(m['reserve_bytes'])} reserve")
    else:
        reading = f"{m['path']} {gib(m['free_bytes'])} free, not short of its {gib(m['reserve_bytes'])} reserve"
    # Short on purpose: the hourly pass's problem() keeps 400 characters,
    # and the retained rows after this are the part an operator acts on.
    # Rows past that bound are not lost: the pass records this whole
    # section on its run step as work_floor_retention (review 23965fce).
    may = f"the lifecycle may free at most {gib(freeable)}" + ("" if acting else " (no family grants an action)")
    named = "; ".join(f"{r['family']} {r['reason']} {gib(r['allocated_bytes'])} "
                      f"({r['owner']}; clears when {r['clears_when']})" for r in rows[:SAYS_ROWS])
    rest = len(rows) - SAYS_ROWS
    says = (f"{reading}; {may}; retained, largest first: {named or 'nothing'}"
            + (f"; {rest} more in the report" if rest > 0 else ""))
    if not report.get("accounting_complete", True):
        says = "INCOMPLETE inventory, uncounted bytes UNKNOWN; " + says
    return {"shortfall_bytes": short, "freeable_bytes": freeable, "met": met, "retained": rows, "says": says}


def write_atomic(path, body):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as handle:
            os.fchmod(handle.fileno(), 0o640)
            handle.write(body)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise
    fsync_dir(path.parent)


def append_ring(path, line, keep):
    path = Path(path)
    try:
        lines = path.read_text().splitlines()
    except FileNotFoundError:
        lines = []
    lines = (lines + [line])[-keep:]
    write_atomic(path, ("\n".join(lines) + "\n").encode())


def gib(n):
    return f"{n / (1 << 30):.2f} GiB"


def summary(report):
    t = report["totals"]
    held = ", ".join(f"{r} {gib(v['allocated_bytes'])}" for r, v in sorted(t["by_primary_reason"].items()))
    m = report["mount"]
    free = f"{gib(m['free_bytes'])} free of {gib(m['capacity_bytes'])}" if "free_bytes" in m else f"unread ({m.get('unread')})"
    u, live = report["uncertainty"], report["liveness"]
    if "act" in report:
        a = report["act"]
        head = (f"artifact-inventory: archive pass, {a['status']}"
                + (f" ({a['refusal']})" if a.get("refusal") else "")
                + f" — {a['archived_files']} archived, {gib(a['saved_allocated_bytes'])} allocated freed, "
                  f"{sum(a['refused'].values())} refused, {a['recovered']} recovered, "
                  f"{len(a['conflicts'])} conflicts; ")
    else:
        head = "artifact-inventory: dry run, inventory only — "
    if not report.get("accounting_complete", True):
        head += "INCOMPLETE accounting, uncounted bytes UNKNOWN — "
    return (head + f"{t['files']} files, {gib(t['allocated_bytes'])} allocated "
            f"in {len(report['families'])} families; {len(report['candidates'])} candidates "
            f"({gib(report['candidate_bytes'])}); retained by reason: "
            f"{held or 'nothing'}; liveness unknown for {u['liveness_unknown_files']} files "
            f"({live['unreadable_processes']} processes unreadable, {live.get('undeclared_processes', 0)} of them "
            f"undeclared, {live.get('relied_on_processes', 0)} read around as declared non-writers, "
            f"table read: {live['table_read']}); "
            f"{u['unreadable_dirs']} unreadable paths; {m['path']} {free}, reserve {gib(m['reserve_bytes'])}")


def ring_line(report):
    t, m = report["totals"], report["mount"]
    a = report.get("act", {})
    return json.dumps({
        "observed_at": report["observed_at"],
        # Whether this sample counted every byte: an incomplete pass reads
        # SMALLER, and without the flag a growth reading cannot tell that
        # from a family shrinking (backlog 25022367; measured 2026-12-03,
        # 720 samples carried none while the latest report said False).
        "accounting_complete": report.get("accounting_complete"),
        "policy_sha256": report["policy"]["sha256"],
        "files": t["files"],
        "allocated_bytes": t["allocated_bytes"],
        "free_bytes": m.get("free_bytes"),
        "liveness_unknown_files": report["uncertainty"]["liveness_unknown_files"],
        "candidate_bytes": report["candidate_bytes"],
        "archived_files": a.get("archived_files", 0),
        "saved_allocated_bytes": a.get("saved_allocated_bytes", 0),
        "families": {f["name"]: f["allocated_bytes"] for f in report["families"]},
    }, sort_keys=True)


def growth(lines, hours, now):
    """The growth reading over the ring: each family's allocated bytes
    between its first and last sample in the window `hours` long ending
    at `now`. Backlog 25022367 owes "measure growth over a defined
    window", and design 195276f0 says how: "with censored/unknown samples
    explicit". So nothing here is smoothed or dropped in silence. A
    sample whose accounting was incomplete (or that predates the flag)
    censors a reading it bounds, a policy change between a reading's two
    ends censors it (a root or unit may have moved), a family carried by
    fewer than two samples is UNKNOWN rather than zero, a line that does
    not parse is counted, and the largest gap between samples is named.
    It reads the ring and writes nothing."""
    start = now - hours * 3600
    unreadable, samples = 0, []
    for line in lines:
        try:
            row = json.loads(line)
            at = datetime.strptime(row["observed_at"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc).timestamp()
            policy, fams = row["policy_sha256"], row["families"]
            if not isinstance(policy, str) or not all(type(v) is int for v in fams.values()):
                raise ValueError("not a ring sample")
        except (ValueError, KeyError, TypeError, AttributeError):
            unreadable += 1
            continue
        if start <= at <= now:
            flag = row.get("accounting_complete")
            censor = None if flag is True else "accounting-incomplete" if flag is False else "accounting-unrecorded"
            samples.append((at, policy, fams, censor))
    samples.sort(key=lambda s: s[0])
    censored = {}
    for s in samples:
        if s[3]:
            censored[s[3]] = censored.get(s[3], 0) + 1
    gaps = [b[0] - a[0] for a, b in zip(samples, samples[1:])]
    policies = []
    for at, policy, _, _ in samples:
        if policy not in (p["sha256"] for p in policies):
            policies.append({"sha256": policy, "first_at": iso(at)})
    families = {}
    for name in sorted({n for s in samples for n in s[2]}):
        have = [s for s in samples if name in s[2]]
        out = {"samples": len(have), "absent_from": len(samples) - len(have)}
        families[name] = out
        if len(have) < 2:
            out.update(growth_allocated_bytes=None, unknown="fewer than two samples in the window carry it")
            continue
        first, last = have[0], have[-1]
        censored_by = ([f"from: {first[3]}"] if first[3] else []) + ([f"to: {last[3]}"] if last[3] else []) \
            + (["policy-changed"] if first[1] != last[1] else [])
        delta, span = last[2][name] - first[2][name], last[0] - first[0]
        out.update({"from": iso(first[0]), "to": iso(last[0]),
                    "from_allocated_bytes": first[2][name], "to_allocated_bytes": last[2][name],
                    "growth_allocated_bytes": delta,
                    "per_day_allocated_bytes": round(delta * 86400 / span) if span > 0 else None,
                    "basis": "censored" if censored_by else "complete", "censored_by": censored_by})
    head = f"artifact growth over {hours} h to {iso(now)}: "
    if not samples:
        says = head + "no samples in the window"
    else:
        says = (head + f"{len(samples)} samples, {sum(1 for s in samples if not s[3])} complete"
                + "".join(f", {v} censored {k}" for k, v in sorted(censored.items()))
                + f"; largest gap {round(max(gaps) / 3600, 2) if gaps else 'unknown'} h; {len(policies)} policies; "
                + "; ".join(
                    f"{n} unknown ({f['unknown']})" if f["growth_allocated_bytes"] is None else
                    f"{n} {'+' if f['growth_allocated_bytes'] >= 0 else ''}{gib(f['growth_allocated_bytes'])}"
                    f" ({'rate unknown' if f['per_day_allocated_bytes'] is None else gib(f['per_day_allocated_bytes']) + '/day'},"
                    f" {f['basis']})"
                    for n, f in families.items()))
    if unreadable:
        says += f"; {unreadable} unreadable lines"
    return {"schema": GROWTH_SCHEMA, "window": {"hours": hours, "from": iso(start), "to": iso(now)},
            "samples": len(samples), "complete_samples": sum(1 for s in samples if not s[3]),
            "censored": censored, "unreadable_lines": unreadable,
            "largest_gap_hours": round(max(gaps) / 3600, 2) if gaps else None,
            "policies": policies, "families": families, "says": says}


def main(argv=None):
    parser = argparse.ArgumentParser(description="The artifact lifecycle: account, join, archive, restore.")
    parser.add_argument("--policy")
    parser.add_argument("--work-mount", help="required except for --growth, which reads only the ring")
    parser.add_argument("--proc-root", default="/proc")
    parser.add_argument("--reserve-gb", type=int, default=0)
    parser.add_argument("--report")
    parser.add_argument("--ring")
    parser.add_argument("--ring-keep", type=int, default=720)
    parser.add_argument("--unit-limit", type=int, default=40)
    parser.add_argument("--now", type=float)
    parser.add_argument("--manifest", help="the append-only archive manifest; acting and restoring need it")
    parser.add_argument("--dry-run", action="store_true", help="act on nothing, even where the policy grants it")
    parser.add_argument("--max-reads", type=int, default=200, help="record reads one pass may make for owners")
    parser.add_argument("--sor-url", help="the system of record; unnamed, every owner is unread and retained")
    parser.add_argument("--sor-user", default="")
    parser.add_argument("-H", "--sor-header", dest="sor_header",
                        help="a curl -H argument for every record read: the machine token's @file")
    parser.add_argument("--via", dest="curl", default="curl",
                        help="the curl to read the record through (the pass hands its boss-api-curl.sh)")
    parser.add_argument("--restore", metavar="PATH", help="restore one archived file at its plain path")
    parser.add_argument("--growth", metavar="HOURS", type=int,
                        help="read the --ring's growth over the HOURS ending at --now; writes nothing")
    args = parser.parse_args(argv)
    now = time.time() if args.now is None else args.now
    if args.growth is not None:
        if args.growth < 1 or not args.ring:
            print("artifact-inventory: --growth needs a positive window in hours and the --ring to read")
            return 64
        try:
            lines = Path(args.ring).read_text().splitlines()
        except (OSError, UnicodeDecodeError) as error:
            # An unread ring is not a ring with no growth in it.
            print(f"artifact-inventory: the ring could not be read, so no growth is known: {error}")
            return 66
        print(json.dumps(growth(lines, args.growth, now), indent=1, sort_keys=True))
        return 0
    if not args.work_mount:
        print("artifact-inventory: --work-mount is required")
        return 64
    if args.restore:
        if not args.manifest:
            print("artifact-inventory: --restore needs --manifest")
            return 64
        try:
            done = restore(args.restore, args.manifest, args.work_mount, now)
        except (LifecycleError, OSError) as error:
            print(f"artifact-inventory: restore refused, nothing installed: {error}")
            return 65
        print(json.dumps(done, sort_keys=True))
        return 0
    if not args.policy:
        print("artifact-inventory: --policy is required")
        return 64
    if args.ring_keep < 1 or args.unit_limit < 1 or args.reserve_gb < 0 or args.max_reads < 0:
        print("artifact-inventory: --ring-keep and --unit-limit must be positive, --reserve-gb and --max-reads not negative")
        return 64
    try:
        policy = load_policy(args.policy)
    except (PolicyError, OSError) as error:
        print(f"artifact-inventory: policy refused, nothing written: {error}")
        return 64
    record = curl_reader(args.curl, args.sor_url, args.sor_user, args.sor_header) if args.sor_url else None
    archive_store = None
    if any(f.get("archive_store") == "filestore" for f in policy["families"]):
        try:
            archive_store = filestore_adapter(args.curl, args.sor_url or "", args.sor_user,
                                             args.sor_header, Path(__file__).resolve().parent.parent / "forge/sor-ports.env")
        except (LifecycleError, OSError, ValueError) as error:
            # An unavailable adapter is not evidence; the release boundary will
            # retain each candidate and name the missing native verification.
            print(f"artifact-inventory: FILESTORE adapter unavailable: {error}", file=sys.stderr)
    report = run_inventory(policy, Path(args.work_mount), Path(args.proc_root), now,
                           args.reserve_gb << 30, args.unit_limit, record=record, manifest=args.manifest,
                           act=not args.dry_run, max_reads=args.max_reads, archive_store=archive_store)
    body = (json.dumps(report, indent=1, sort_keys=True) + "\n").encode()
    for target, write in ((args.report, lambda p: write_atomic(p, body)),
                          (args.ring, lambda p: append_ring(p, ring_line(report), args.ring_keep))):
        if not target:
            continue
        try:
            write(target)
        except OSError as error:
            print(f"artifact-inventory: could not write {target}: {error}")
            return 73
    print(summary(report))
    a = report.get("act")
    if a and (a["status"] != "ran" or a["conflicts"]):
        return 65
    return 0


if __name__ == "__main__":
    sys.exit(main())
