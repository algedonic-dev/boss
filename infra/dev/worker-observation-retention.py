"""Inert observation policy and durable archive COPY, with no caller or CLI.

David's 2026-11-24 decision (ca0349c1, design dd10cef9) narrows only
routine successful-build observations. No command exit proves that outcome.
The future owner adapter must supply complete authoritative outcome/dispute
and ordering witnesses. This module neither reads jobs nor releases sources:
writer exclusion, literal-reader restore and native acceptance are still owed.
reconcile() only names and judges what one copy transaction left on disk.
"""
import gzip
import hashlib
import json
import math
import os
from pathlib import Path
import re
import stat
import tarfile
import zlib


MAX_FILES = 64
MAX_BYTES = 64 * 1024 * 1024
CHUNK = 65536
# Compressed archive (or decoded tar stream) bound: members plus tar headers.
ARCHIVE_BYTES = MAX_BYTES + MAX_FILES * 10240 + 10240
MANIFEST_BYTES = 1024 * 1024
FAMILY = re.compile(r"dev-build-[0-9a-f]{16}\.observation-[0-9a-f]{32}\.json")
TRANSACTION = re.compile(r"[0-9a-f]{32}")
SHA256 = re.compile(r"[0-9a-f]{64}")
# Every name one transaction can leave, in a fixed order. archive_copy writes
# these and reconcile reads them, so the two cannot disagree on a name.
ROLES = ("archive", "manifest", "archive-partial", "manifest-partial")
# The order archive_copy creates them in; it removes none of them.
CREATED = ("archive-partial", "manifest-partial", "archive", "manifest")


def classify(*, name, mtime, order, latest_order, outcome, disputed,
             owners_complete, ordering_complete, now):
    """Pure eligibility, never permission to remove or mutate an observation.

    Order is supplied by the authoritative complete receipt ordering, never
    inferred from UUIDs or mtime. Equal latest orders retain every tied row.
    """
    if not isinstance(name, str) or FAMILY.fullmatch(name) is None:
        return "retain:family"
    if owners_complete is not True or ordering_complete is not True:
        return "retain:incomplete-evidence"
    if outcome != "successful":
        return "retain:build-outcome"
    if disputed is not False:
        return "retain:dispute"
    if (type(order) is not int or type(latest_order) is not int
            or order < 0 or latest_order < 0 or order >= latest_order):
        return "retain:latest-or-unknown-order"
    if (type(mtime) not in (int, float) or type(now) not in (int, float)
            or not math.isfinite(mtime) or not math.isfinite(now)
            or mtime < 0 or mtime >= now - 7 * 86400):
        return "retain:age"
    return "archive-copy-eligible"


def _directory(path):
    path = Path(path)
    if path.resolve(strict=True) != path.absolute() or not stat.S_ISDIR(path.lstat().st_mode):
        raise ValueError("directory must be an existing literal path without symlinks")
    return path


def _identity(info):
    return dict(device=info.st_dev, inode=info.st_ino, size=info.st_size,
                mode=stat.S_IMODE(info.st_mode), uid=info.st_uid, gid=info.st_gid,
                mtime_ns=info.st_mtime_ns, ctime_ns=info.st_ctime_ns)


def _open(root, name):
    if not isinstance(name, str) or FAMILY.fullmatch(name) is None:
        raise ValueError("only exact flat worker observations are supported")
    fd = os.open(root / name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    stream = os.fdopen(fd, "rb")
    info = os.fstat(stream.fileno())
    if (not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid()
            or info.st_mode & 0o077 or info.st_size > MAX_BYTES):
        stream.close()
        raise ValueError("source ownership, mode, family or byte bound is unsafe")
    return stream, _identity(info)


def _digest(stream, limit=MAX_BYTES):
    digest = hashlib.sha256()
    size = 0
    while block := stream.read(CHUNK):
        size += len(block)
        if size > limit:
            raise ValueError("stream exceeds its complete-read byte bound")
        digest.update(block)
    return digest.hexdigest()


def snapshot(root, name):
    """Bounded identity witness of one file; no build-state conclusion."""
    root = _directory(root)
    try:
        stream, identity = _open(root, name)
    except OSError as error:
        raise ValueError("source cannot be opened without following links") from error
    with stream:
        digest = _digest(stream)
        if identity != _identity(os.fstat(stream.fileno())):
            raise ValueError("source changed during its identity read")
    if identity != _identity((root / name).lstat()):
        raise ValueError("source path changed during its identity read")
    return dict(name=name, sha256=digest, **identity)


class ArchiveFailure(ValueError):
    """A failed copy names retained artifacts; originals are never released."""
    def __init__(self, reason, artifacts=()):
        self.artifacts = tuple(str(path) for path in artifacts if path.exists())
        super().__init__(reason + "; no source release attempted; artifacts=" + repr(self.artifacts))


def _fsync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _transaction_paths(destination, transaction):
    if not isinstance(transaction, str) or TRANSACTION.fullmatch(transaction) is None:
        raise ValueError("transaction must be a unique run-qualified hex identity")
    archive = destination / ("observations-" + transaction + ".tar.gz")
    manifest = destination / ("observations-" + transaction + ".json")
    return dict(zip(ROLES, (archive, manifest, destination / (archive.name + ".partial"),
                            destination / (manifest.name + ".partial"))))


def _open_artifact(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    stream = os.fdopen(fd, "rb")
    if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
        stream.close()
        raise ValueError("artifact is not a regular file")
    return stream


def _verify_archive(path, members):
    with _open_artifact(path) as stream:
        _verify_stream(stream, members)


class _DecodedBound:
    """The decoded stream the tar parser reads, refused past ARCHIVE_BYTES.

    tarfile reads a pax or GNU long-name record's whole decoded body before
    it returns the member that record describes, and a compressed-byte bound
    does not bound decoding, so the limit is enforced on the parser's own
    input rather than after it has interpreted the archive (review 1b33544e).
    """
    def __init__(self, stream, limit):
        self.stream, self.remaining = stream, limit

    def read(self, size=-1):
        if size is None or size < 0 or size > self.remaining:
            size = self.remaining + 1
        block = self.stream.read(size)
        self.remaining -= len(block)
        if self.remaining < 0:
            raise ValueError("decoded archive exceeds its byte bound before the tar parser read it")
        return block


def _verify_stream(stream, members):
    with gzip.GzipFile(fileobj=stream, mode="rb") as decoded:
        bounded = _DecodedBound(decoded, ARCHIVE_BYTES)
        # Stream mode reads forward only, through the bound, never seeking
        # the decoder behind it.
        with tarfile.open(fileobj=bounded, mode="r|") as saved:
            for identity in members:
                member = saved.next()
                if (member is None or not member.isfile() or member.name != identity["name"]
                        or member.size != identity["size"]
                        or member.mode != identity["mode"]
                        or member.uid != identity["uid"] or member.gid != identity["gid"]):
                    raise ValueError("archive member identity does not match")
                with saved.extractfile(member) as content:
                    if _digest(content) != identity["sha256"]:
                        raise ValueError("full decoded member digest does not match")
            if saved.next() is not None:
                raise ValueError("archive contains an unlisted member")
        # tar ends before gzip's trailer: drain the same bounded stream to
        # gzip EOF so its CRC/size verify the entire stream, rather than
        # treating a readable tar prefix as proof.
        while bounded.read(CHUNK):
            pass


def _check_members(members):
    # Digest agreement alone cannot establish a unique literal path or supply
    # the original identity fields needed for eventual reader restoration.
    nonnegative = ("device", "inode", "size", "mode", "uid", "gid")
    for index, row in enumerate(members):
        witness = f"manifest member {index}"
        if not isinstance(row, dict):
            raise ValueError(f"{witness} is not an object")
        name = row.get("name")
        if not isinstance(name, str):
            raise ValueError(f"{witness} name is not a string")
        if FAMILY.fullmatch(name) is None:
            raise ValueError(f"{witness} name is outside the observation family")
        digest = row.get("sha256")
        if not isinstance(digest, str) or SHA256.fullmatch(digest) is None:
            raise ValueError(f"{witness} sha256 is not 64 lowercase hex")
        for key in (*nonnegative, "mtime_ns", "ctime_ns"):
            if type(row.get(key)) is not int:
                raise ValueError(f"{witness} field {key} is missing or not an integer")
        for key in nonnegative:
            if row[key] < 0:
                raise ValueError(f"{witness} field {key} is negative")
        mode = row["mode"]
        if mode > 0o7777:
            raise ValueError(f"{witness} mode exceeds 0o7777")
        if mode & 0o077:
            raise ValueError(f"{witness} mode {mode:#o} is not private")
    if len({row["name"] for row in members}) != len(members):
        raise ValueError("manifest contains a duplicate member name")
    if sum(row["size"] for row in members) > MAX_BYTES:
        raise ValueError("manifest member aggregate byte bound exceeded")


def archive_copy(root, destination, members, transaction):
    """Copy at most 64 explicit identities into a new durable archive/manifest.

    There is intentionally no unlink, restore, scheduler or production-store
    default. A verified copy is not writer exclusion or source-release authority.
    No existing archive is replaced. Every failure preserves originals and names
    all artifacts this invocation created, including an already published copy.
    """
    artifacts = []
    try:
        root, destination = _directory(root), _directory(destination)
        if root.stat().st_dev != destination.stat().st_dev:
            raise ValueError("archive destination must share the durable source filesystem")
        paths = _transaction_paths(destination, transaction)
        if (not isinstance(members, tuple) or not 1 <= len(members) <= MAX_FILES
                or any(not isinstance(row, dict) for row in members)):
            raise ValueError("explicit bounded immutable member list required")
        # Copy caller data once; changing the caller's list cannot alter the
        # manifest midway through the transaction.
        members = tuple(dict(row) for row in members)
        _check_members(members)
        for row in members:
            if snapshot(root, row["name"]) != row:
                raise ValueError("source differs from its explicit identity witness")
        required = sum(row["size"] for row in members) * 2 + 1024 * 1024
        available = os.statvfs(destination)
        if available.f_bavail * available.f_frsize < required:
            raise ValueError("insufficient bounded archive and manifest workspace")
        target, manifest, temporary, manifest_tmp = (paths[role] for role in ROLES)
        if any(path.exists() or path.is_symlink() for path in (target, manifest, temporary, manifest_tmp)):
            raise ValueError("transaction artifact already exists; preserve it for reconciliation")
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        artifacts.append(temporary)
        with os.fdopen(fd, "wb") as raw:
            with tarfile.open(fileobj=raw, mode="w:gz") as saved:
                for row in members:
                    stream, identity = _open(root, row["name"])
                    with stream:
                        if identity != {key: row[key] for key in identity}:
                            raise ValueError("source identity changed before copy")
                        entry = tarfile.TarInfo(row["name"])
                        entry.size, entry.mode = row["size"], row["mode"]
                        entry.uid, entry.gid = row["uid"], row["gid"]
                        entry.mtime = row["mtime_ns"] / 1000000000
                        saved.addfile(entry, stream)
            raw.flush()
            os.fsync(raw.fileno())
        _verify_archive(temporary, members)
        for row in members:
            if snapshot(root, row["name"]) != row:
                raise ValueError("source changed while the copy was prepared")
        with temporary.open("rb") as stream:
            digest = _digest(stream, limit=ARCHIVE_BYTES)
        payload = dict(policy="observation-copy-v1", transaction=transaction,
                       archive=target.name, sha256=digest, members=list(members),
                       source_release="not-supported")
        fd = os.open(manifest_tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        artifacts.append(manifest_tmp)
        with os.fdopen(fd, "w") as stream:
            json.dump(payload, stream, sort_keys=True)
            stream.flush()
            os.fsync(stream.fileno())
        # Exclusive hard links publish without os.replace's overwrite race.
        # Partial names remain as recovery witnesses; no cleanup happens here.
        os.link(temporary, target, follow_symlinks=False)
        artifacts.append(target)
        _fsync_directory(destination)
        os.link(manifest_tmp, manifest, follow_symlinks=False)
        artifacts.append(manifest)
        _fsync_directory(destination)
        with manifest.open() as stream:
            if json.load(stream) != payload:
                raise ValueError("durable manifest readback differs")
        _verify_archive(target, members)
        # A success leaves its two .partial names as hard links to the
        # published pair; the receipt names them, as a failure names its own.
        return dict(archive=str(target), manifest=str(manifest), sha256=digest,
                    count=len(members), logical_bytes=sum(row["size"] for row in members),
                    archive_bytes=target.stat().st_size,
                    partials=[str(temporary), str(manifest_tmp)],
                    source_release="not-supported")
    except (OSError, ValueError, KeyError, TypeError, EOFError, tarfile.TarError, zlib.error) as error:
        raise ArchiveFailure(str(error), artifacts) from error


def _read_manifest(path):
    with _open_artifact(path) as stream:
        raw = stream.read(MANIFEST_BYTES + 1)
    if len(raw) > MANIFEST_BYTES:
        raise ValueError("manifest exceeds its byte bound")
    return json.loads(raw)


def _judge_published(paths, transaction):
    """(manifest, None) when the published pair verifies, else (None, reason)."""
    try:
        payload = _read_manifest(paths["manifest"])
    # Nesting within MANIFEST_BYTES raises RecursionError from json.loads: a
    # judgment on the bytes like any other malformed JSON (review 1e23dc97 N2).
    except (ValueError, UnicodeDecodeError, RecursionError) as error:
        return None, "manifest unreadable as bounded JSON: " + str(error)
    if (not isinstance(payload, dict) or payload.get("policy") != "observation-copy-v1"
            or payload.get("transaction") != transaction
            or payload.get("archive") != paths["archive"].name
            or payload.get("source_release") != "not-supported"):
        return None, "manifest does not name this transaction's archive"
    members = payload.get("members")
    if not isinstance(members, list) or not 1 <= len(members) <= MAX_FILES:
        return None, "manifest member count is outside the bounded observation list"
    try:
        _check_members(members)
    except ValueError as error:
        return None, str(error)
    with _open_artifact(paths["archive"]) as stream:
        if _digest(stream, limit=ARCHIVE_BYTES) != payload.get("sha256"):
            return None, "archive sha256 differs from its manifest"
        stream.seek(0)
        try:
            _verify_stream(stream, tuple(members))
        # BadGzipFile (a CRC or size trailer failure) is an OSError, but it is
        # a judgment on the bytes, not a failure to read them.
        except (ValueError, KeyError, TypeError, EOFError, tarfile.TarError, zlib.error,
                gzip.BadGzipFile) as error:
            return None, "archive member verification failed: " + str(error)
    return payload, None


def reconcile(destination, transaction):
    """Name every artifact one copy transaction left and judge it; read-only.

    States: absent (nothing), interrupted (a proper prefix of CREATED: the
    pair was never both published, by a failure, signal or refused retry),
    mismatch (any other set of names, or published bytes, members or a
    .partial witness that disagree), complete (verified). Nothing here
    removes, relinks or repairs: acting on a state is a mutation behind the
    mutating-verb hold (ca0349c1). Only a missing name counts as absent; any
    other unreadable, symlinked or irregular artifact refuses with ValueError.
    """
    destination = _directory(destination)
    paths = _transaction_paths(destination, transaction)
    found = {}
    for role in ROLES:
        try:
            info = paths[role].lstat()
        except FileNotFoundError:
            continue
        except OSError as error:
            # A denied lstat is not an absence (builder rule 21.2).
            raise ValueError(role + " " + str(paths[role]) + " unreadable; nothing judged: "
                             + str(error)) from error
        if not stat.S_ISREG(info.st_mode):
            raise ValueError(role + " " + str(paths[role]) + " is a symlink or not a regular "
                             "file; nothing judged or removed")
        found[role] = info
    report = dict(transaction=transaction, action="none", source_release="not-supported",
                  artifacts=[dict(role=role, path=str(paths[role]), device=info.st_dev,
                                  inode=info.st_ino, links=info.st_nlink, size=info.st_size)
                             for role, info in found.items()])
    if not found:
        return dict(report, state="absent")
    # archive_copy creates its names in CREATED order and removes none, so a
    # failure, signal or refused retry leaves a prefix of that order. Any
    # other set is a name lost or removed after it landed — a published
    # manifest whose archive is gone is a loss, not an attempt to clear and
    # retry (review 1e23dc97 F1).
    created = [role for role in CREATED if role in found]
    if created != list(CREATED[:len(created)]):
        gone = [role for role in CREATED[:CREATED.index(created[-1])] if role not in found]
        return dict(report, state="mismatch",
                    reason=created[-1] + " present without " + ", ".join(gone)
                    + ", which archive_copy creates before it and never removes")
    # The hard-link witness is judged before an interruption is named: an
    # archive that is not its partial's inode was not left by archive_copy.
    for published in ("archive", "manifest"):
        partial = found.get(published + "-partial")
        if published in found and (partial.st_dev, partial.st_ino) != (
                found[published].st_dev, found[published].st_ino):
            return dict(report, state="mismatch",
                        reason=published + "-partial is not a hard link to its published " + published)
    missing = [role for role in ("archive", "manifest") if role not in found]
    if missing:
        return dict(report, state="interrupted",
                    reason="never published: " + ", ".join(missing))
    try:
        payload, reason = _judge_published(paths, transaction)
    except OSError as error:
        raise ValueError("published artifact unreadable; nothing judged: " + str(error)) from error
    for role, info in found.items():
        try:
            same = _identity(info) == _identity(paths[role].lstat())
        except OSError:
            same = False
        if not same:
            raise ValueError(role + " changed while it was judged; judge it again")
    if reason is not None:
        return dict(report, state="mismatch", reason=reason)
    return dict(report, state="complete", sha256=payload["sha256"], count=len(payload["members"]))
