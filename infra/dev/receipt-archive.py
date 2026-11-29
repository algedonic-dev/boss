"""A run's exec receipts, archived as their exact controller originals.

WHY THIS EXISTS (backlog 25022367, 2026-11-23): `dev-build receipt --run`
prints a SUMMARY of a run's exec receipts — state, exit, a digest of each
stream — and the evidence behind it is the controller's own records, one
`.started.json` and one terminal `.json` per exec, which the worker's
retirement does not keep. Every archive of those originals until now was
hand-built, and the hand-built ones kept summaries where originals were
owed: run c893a508's held 57 summary rows and not one `.started.json`, and
three earlier runs had their originals rescued only after their verdicts
(native_evidence_capture_gap on 25022367). A summary is not the originals.

This reader writes one local artifact for one run: the EXACT bytes of every
record the receipt rows name, each terminal record's stdout and stderr fully
decoded, the summary itself, and a strict MANIFEST.json, as a deterministic
gzip'd tar. It moves, rewrites and deletes nothing in the store; it reads
only the two record paths a row may name, `<session>.exec-<id>.started.json`
and `<session>.exec-<id>.json` in the store itself, and it writes only the
artifact the caller names.

What it refuses, writing nothing: no receipts at all (a wrong run id
answers empty, and empty is not complete); a row naming a path the reader
does not publish; a record owned by another uid, or readable by others; a
record over the size bound; a record that names another run, session, exec
id or Job UID than its row, or two Job UIDs for one session; a census of the
rows and record files that differs between the read before the capture and
the read after it; a decoded stream that disagrees with the summary; a path
where an artifact already stands, before the write or at the link.

What it keeps and names UNKNOWN, never complete: a missing started or
terminal record (a terminal missing is an exec whose outcome no record
holds), a record that does not parse or has an unknown shape, and a stream
a terminal record lacks or that does not decode strictly. Their exact
bytes, where any exist, are still archived; `complete` is true only when
nothing is unknown.

The write is a temporary in the artifact's own directory, every write's
count checked, fsynced, read back whole from disk and round-tripped against
the manifest BEFORE it is hard-linked into place (link never replaces).
Until the link, every failure leaves nothing at the path and removes the
temporary, a signal included.

THE LINK IS PUBLICATION (review 5ae510bd B1, 2026-11-23). A failure after
it used to be raised as a refusal, so the door said REFUSED with no result
while a complete, verified archive stood at the path. Now each step after
the link — the directory's open and fsync that make the link survive a
crash, the temporary's removal — is attempted once, and a failure is named
in the answer beside the artifact's path, size and digest: published, and
`durable` false when the directory sync did not complete. Nothing is
retried and the artifact is not removed: removing it would be a second
unsynced change to the same directory, and the path could by then name
another writer's file. The one refusal after the link is a path that no
longer names the file verified; that file is left untouched.

AN UNREAD IDENTITY IS UNKNOWN (review a2bb8fd1 B1, 2026-11-23). The check
that the path still names the file verified used to treat a failed read
as a pass: with the path displaced, the door reported the other writer's
file as this archive, published and durable, and removed the temporary,
the original's last name. Now an unread identity answers `identity`
"unknown" with `published` and `durable` null, claims nothing about the
path, and keeps the temporary, named in `retained`.
"""
import base64
import binascii
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import tarfile
import uuid
import zlib

SCHEMA = "dev-build-receipt-archive/1"
# The largest terminal in run c893a508's 57 was 22,603 bytes; a full cargo
# suite's output is megabytes. A record over this is refused rather than
# held in the controller's memory.
MAX_RECORD_BYTES = 64 * 2 ** 20
SESSION_NAME = re.compile(r"dev-build-[0-9a-f]{16}")
EXEC_ID = re.compile(r"[0-9a-f]{32}")
TERMINAL_COMPLETIONS = ("observed", "interrupted", "unproven")
STREAMS = ("stdout", "stderr")
CHUNK = 1 << 20


class Refused(ValueError):
    """No archive of this call stands at the destination: the run's
    originals cannot be archived as asked."""


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def published(root, session, exec_id, started):
    return Path(root) / ("%s.exec-%s%s" % (session, exec_id, ".started.json" if started else ".json"))


def identity(info):
    return [info.st_size, info.st_ino, info.st_mtime_ns, info.st_ctime_ns]


def published_rows(root, rows):
    """`rows`, refused unless every one names a published record name and
    only that exec's own two paths — checked before any path is touched."""
    rows = list(rows)
    for row in rows:
        session, exec_id = row.get("session"), row.get("id")
        if not isinstance(session, str) or not SESSION_NAME.fullmatch(session) \
                or not isinstance(exec_id, str) or not EXEC_ID.fullmatch(exec_id):
            raise Refused("a receipt row names session %r, exec %r: not a published record name" % (session, exec_id))
        for key, started in (("started_record", True), ("terminal_record", False)):
            expected = str(published(root, session, exec_id, started))
            if row.get(key) is not None and row[key] != expected:
                raise Refused("exec %s: row names %s %s, not the published %s; it is not read"
                              % (exec_id, key, row[key], expected))
    return rows


def census(root, rows):
    """The rows, ordered, and the on-disk identity of every record they name.

    Compared before and after the capture: a command that starts or ends,
    or a record replaced in place, between the two reads changes it.
    """
    rows = published_rows(root, rows)
    files = {}
    for row in rows:
        for key in ("started_record", "terminal_record"):
            if row.get(key):
                try:
                    files[row[key]] = identity(os.lstat(row[key]))
                except FileNotFoundError:
                    files[row[key]] = None
    ordered = sorted(rows, key=lambda r: (str(r.get("session")), str(r.get("id"))))
    return json.dumps({"rows": ordered, "files": files}, sort_keys=True)


def read_record(path, expected, max_record_bytes):
    """The exact bytes at `path`, refused unless they are the controller's
    own private regular file of the size and identity the census saw."""
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as error:
        raise Refused("record %s cannot be opened: %s" % (path, error)) from None
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise Refused("record %s ownership or mode is unsafe" % path)
        if info.st_size > max_record_bytes:
            raise Refused("record %s is %d bytes, over the %d-byte bound" % (path, info.st_size, max_record_bytes))
        if identity(info) != expected:
            raise Refused("census changed: record %s is not the file the census read" % path)
        raw = stream.read(max_record_bytes + 1)
        if len(raw) != info.st_size or identity(os.fstat(stream.fileno())) != expected:
            raise Refused("census changed: record %s changed while it was read" % path)
    return raw


def parse(raw):
    try:
        record = json.loads(raw)
    except (UnicodeDecodeError, ValueError) as error:
        return None, "does not parse: %s" % error
    if not isinstance(record, dict) or not isinstance(record.get("session"), dict):
        return None, "is not an exec record object"
    return record, None


def check_identity(record, run, session, exec_id, label):
    """Refuse a record that names anyone else; return its Job UID."""
    named = (record.get("run"), record.get("id"), record["session"].get("job"))
    if named != (run, exec_id, session):
        raise Refused("exec %s: %s names run %r, exec %r, session %r, not this row's %r, %r, %r"
                      % (exec_id, label, *named, run, exec_id, session))
    job_uid = record["session"].get("job_uid")
    if not isinstance(job_uid, str) or not job_uid:
        raise Refused("exec %s: %s names no job_uid" % (exec_id, label))
    return job_uid


def decoded_stream(terminal, stream):
    value = terminal.get(stream + "_base64")
    if value is None:
        return None, "the terminal record holds no %s" % stream
    if not isinstance(value, str):
        return None, "the terminal record's %s is not text" % stream
    try:
        return base64.b64decode(value, validate=True), None
    except (binascii.Error, ValueError) as error:
        return None, "the terminal record's %s does not decode: %s" % (stream, error)


class CheckedWriter(io.RawIOBase):
    """A file object over `fd` whose writes complete or raise.

    os.write returns a short count on a full disk, a quota or RLIMIT_FSIZE;
    this loops on it, and a write that makes no progress is an error, never
    a silent truncation (the restore door's lesson, car 555d4864).
    """

    def __init__(self, fd, write):
        super().__init__()
        self.fd, self.raw_write = fd, write

    def writable(self):
        return True

    def write(self, data):
        # Closed before its fd is: a gzip buffer abandoned by an exception
        # may flush when it is collected, after the fd number is reused
        # (measured in this car's own cancellation test, 2026-11-23).
        if self.closed:
            raise ValueError("the archive writer is closed")
        view = memoryview(data).cast("B")
        while view:
            done = self.raw_write(self.fd, view)
            if not done or done < 0:
                raise OSError("a write to the archive made no progress")
            view = view[done:]
        return len(data)


def member(tar, name, data):
    info = tarfile.TarInfo(name)
    info.size, info.mode, info.mtime, info.type = len(data), 0o600, 0, tarfile.REGTYPE
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    tar.addfile(info, io.BytesIO(data))
    return {"member": name, "bytes": len(data), "sha256": sha256(data)}


def capture_row(tar, root, run, row, files, uids, max_record_bytes, unknown):
    session, exec_id = row["session"], row["id"]
    entry ={"session": session, "id": exec_id, "state": row.get("state"), "exit": row.get("exit"),
             "job_uid": None, "started_record": None, "terminal_record": None, "stdout": None, "stderr": None}
    def missing(what, why):
        unknown.append({"session": session, "id": exec_id, "what": what, "why": why})
    records = {}
    for key, started in (("started_record", True), ("terminal_record", False)):
        path = row.get(key)
        if path is None:
            missing(key, "no %s is published for this exec (state %s)" % (key.replace("_", " "), row.get("state")))
            continue
        raw = read_record(path, files.get(path), max_record_bytes)
        entry[key] = {**member(tar, "records/" + Path(path).name, raw), "path": path}
        record, why = parse(raw)
        if record is not None:
            completion = record.get("completion")
            if started and completion != "started":
                record, why = None, "a started record whose completion is %r" % completion
            elif not started and completion not in TERMINAL_COMPLETIONS:
                record, why = None, "a terminal record whose completion is %r" % completion
        if record is None:
            missing(key, "exact bytes kept, unvalidated: %s" % why)
            continue
        job_uid = check_identity(record, run, session, exec_id, key.replace("_", " "))
        if entry["job_uid"] not in (None, job_uid) or uids.setdefault(session, job_uid) != job_uid:
            raise Refused("exec %s: session %s names job_uid %r and %r" % (exec_id, session, uids[session], job_uid))
        entry["job_uid"] = job_uid
        records[key] = record
    terminal = records.get("terminal_record")
    if terminal is None:
        return entry
    for stream in STREAMS:
        data, why = decoded_stream(terminal, stream)
        if data is None:
            missing(stream, why)
            continue
        # The summary states no digest when its own reader could not read
        # the pair (a damaged started record makes the row `unproven`);
        # that is the summary's silence, recorded as such, not agreement.
        said = (row.get(stream + "_sha256"), row.get(stream + "_bytes"))
        if said != (None, None) and said != (sha256(data), len(data)):
            raise Refused("exec %s: the receipt summary's %s %r disagrees with the record's %r"
                          % (exec_id, stream, said, (sha256(data), len(data))))
        entry[stream] = {**member(tar, "streams/%s.exec-%s.%s" % (session, exec_id, stream), data),
                         "summary": "unstated" if said == (None, None) else "agrees"}
    return entry


def round_trip(path, manifest_bytes, manifest):
    """Read the archive back whole from disk and hold it to its manifest."""
    expected = []
    for row in manifest["rows"]:
        for key in ("started_record", "terminal_record", "stdout", "stderr"):
            if row[key] is not None:
                expected.append((row[key]["member"], row[key]["sha256"], row[key]["bytes"]))
    expected.append(("receipt.json", manifest["receipt"]["sha256"], manifest["receipt"]["bytes"]))
    try:
        read_back(path, expected, manifest_bytes)
    except (tarfile.TarError, EOFError, zlib.error, OSError) as error:
        raise Refused("round trip: the archive written does not read back: %s" % error) from None


def read_back(path, expected, manifest_bytes):
    with tarfile.open(path, "r:gz") as tar:
        members = tar.getmembers()
        names = [m.name for m in members]
        if names != [name for name, _, _ in expected] + ["MANIFEST.json"]:
            raise Refused("round trip: the archive holds %d members, not the manifest's %d"
                          % (len(names), len(expected) + 1))
        for info, (name, digest, size) in zip(members, expected):
            data = tar.extractfile(info).read() if info.isreg() else None
            if data is None or (sha256(data), len(data)) != (digest, size):
                raise Refused("round trip: member %s is not the bytes the manifest names" % name)
        if tar.extractfile(members[-1]).read() != manifest_bytes:
            raise Refused("round trip: MANIFEST.json is not the manifest written")


def after_link(errors, step, action, *args, **detail):
    """One step after publication, attempted once: True when it succeeded.
    An OSError is appended to `errors` under `step`, never raised."""
    try:
        action(*args)
        return True
    except OSError as error:
        errors.append({"step": step, **detail, "error": str(error)})
        return False


def sync_directory(path, errors):
    """fsync the directory the link was made in, once: True when it did."""
    try:
        directory = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    except OSError as error:
        errors.append({"step": "directory open", "error": str(error)})
        return False
    synced = after_link(errors, "directory sync", os.fsync, directory)
    after_link(errors, "directory close", os.close, directory)
    return synced


def kept_identity(temporary, verified, errors):
    """Whether the kept `temporary` still names the verified inode, read
    once: "confirmed", "displaced", or "unknown" with the failure named."""
    try:
        return "confirmed" if os.lstat(temporary).st_ino == verified.st_ino else "displaced"
    except FileNotFoundError:
        return "displaced"
    except OSError as error:
        errors.append({"step": "temporary identity check", "path": str(temporary), "error": str(error)})
        return "unknown"


def archive(root, run, dest, receipts, max_record_bytes=MAX_RECORD_BYTES, write=os.write):
    """Archive `run`'s receipts, read by `receipts()`, to the new file `dest`.

    Before the link: raises Refused, or the OSError a write met, with
    nothing at `dest` and no temporary left beside it.

    After the link, returns the manifest's verdict with the path, and the
    size and digest of the archive verified before the link, and in
    `post_publication_errors` each step after the link that failed, once,
    unretried. `identity` "confirmed" means `dest` was observed to name the
    verified file: `published` is true, `durable` false when the directory
    was not synced, and the temporary is removed. `identity` "unknown"
    means that observation failed: `published` and `durable` are None,
    never true, and the temporary is kept and named in `retained` with its
    own observed identity. It raises Refused only when `dest` was observed
    to name another file or none (another writer displaced it), leaving
    that file untouched.
    """
    dest = Path(dest)
    if not dest.is_absolute() or ".." in dest.parts:
        raise Refused("the archive path must be absolute, without traversal: %s" % dest)
    if not dest.parent.is_dir():
        raise Refused("the archive's directory %s does not exist" % dest.parent)
    if os.path.lexists(dest):
        raise Refused("an artifact already exists at %s; nothing is overwritten" % dest)
    first = published_rows(root, receipts())
    if not first:
        raise Refused("no exec receipts for run %s; nothing archived (a wrong run id answers empty)" % run)
    before = census(root, first)
    files = json.loads(before)["files"]
    temporary = dest.with_name(".%s.tmp-%s" % (dest.name, uuid.uuid4().hex))
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    writer = CheckedWriter(fd, write)
    try:
        rows, unknown, uids = [], [], {}
        with gzip.GzipFile(filename="", mode="wb", mtime=0, fileobj=writer) as packed:
            with tarfile.open(fileobj=packed, mode="w", format=tarfile.GNU_FORMAT) as tar:
                for row in sorted(first, key=lambda r: (str(r.get("session")), str(r.get("id")))):
                    rows.append(capture_row(tar, root, run, row, files, uids, max_record_bytes, unknown))
                if census(root, list(receipts())) != before:
                    raise Refused("census changed between reads for run %s: an exec started or ended, or a record "
                                  "changed, while it was archived; nothing written" % run)
                ordered = json.loads(before)["rows"]
                summary = json.dumps({"run": run, "head": None, "argv_prefix": [], "receipts": ordered},
                                     indent=1, sort_keys=True).encode() + b"\n"
                manifest = {"schema": SCHEMA, "run": run, "complete": not unknown, "unknown": unknown,
                            "sessions": dict(sorted(uids.items())), "rows": rows,
                            "receipt": member(tar, "receipt.json", summary)}
                manifest_bytes = json.dumps(manifest, indent=1, sort_keys=True).encode() + b"\n"
                member(tar, "MANIFEST.json", manifest_bytes)
        os.fsync(fd)
        with open(temporary, "rb") as stream:
            whole = hashlib.sha256()
            for chunk in iter(lambda: stream.read(CHUNK), b""):
                whole.update(chunk)
        round_trip(temporary, manifest_bytes, manifest)
        verified = os.fstat(fd)
        try:
            os.link(temporary, dest, follow_symlinks=False)
        except FileExistsError:
            raise Refused("an artifact already exists at %s; nothing is overwritten" % dest) from None
    except BaseException:
        writer.close()
        os.close(fd)
        temporary.unlink(missing_ok=True)
        raise
    # Linked: the verified archive was linked at `dest`. From here an
    # OSError is named beside it, never raised as a refusal (review
    # 5ae510bd B1).
    errors = []
    writer.close()
    after_link(errors, "descriptor close", os.close, fd)
    # Three answers, never two (review a2bb8fd1 B1): the path names the
    # verified inode, it names another file or none, or it could not be
    # read. An unread identity was taken for the first, so a displaced path
    # was reported published and durable with the original's digest, and
    # the temporary — then the original's only name — was removed.
    try:
        displaced = os.lstat(dest).st_ino != verified.st_ino
    except FileNotFoundError:
        displaced = True
    except OSError as error:
        displaced = None
        errors.append({"step": "identity check", "error": str(error)})
    # Unknown still syncs the directory once: that can only make the kept
    # temporary's name survive, and touches no other file.
    synced = displaced is not True and sync_directory(dest.parent, errors)
    durable = synced if displaced is False else None
    retained = None
    if displaced is None:
        # The temporary may be the original's last name: it is kept, not
        # removed, and named with what its own single read observed.
        retained = {"path": str(temporary), "identity": kept_identity(temporary, verified, errors)}
    else:
        after_link(errors, "temporary removal", lambda: temporary.unlink(missing_ok=True), path=str(temporary))
    if displaced:
        raise Refused("the path %s was displaced after the link: it no longer names the archive verified, so "
                      "this archive does not stand there; the file now there is left untouched%s"
                      % (dest, "".join("; %s failed at %s: %s" % (e["step"], e["path"], e["error"])
                                       for e in errors if "path" in e)))
    return {"artifact": str(dest), "bytes": verified.st_size, "sha256": whole.hexdigest(), "run": run,
            "complete": manifest["complete"], "unknown": unknown, "rows": len(rows),
            "manifest_sha256": sha256(manifest_bytes),
            "identity": "unknown" if displaced is None else "confirmed",
            "published": None if displaced is None else True, "durable": durable, "retained": retained,
            "post_publication_errors": errors}
