"""Inert observation policy and durable archive COPY, with no caller or CLI.

David's 2026-11-24 decision (ca0349c1, design dd10cef9) narrows only
routine successful-build observations. No command exit proves that outcome.
The future owner adapter must supply complete authoritative outcome/dispute
and ordering witnesses. This module neither reads jobs nor releases sources:
writer exclusion, literal-reader restore and native acceptance are still owed.
"""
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
FAMILY = re.compile(r"dev-build-[0-9a-f]{16}\.observation-[0-9a-f]{32}\.json")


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


def _verify_archive(path, members):
    with tarfile.open(path, "r:gz") as saved:
        for identity in members:
            member = saved.next()
            if (member is None or not member.isfile() or member.name != identity["name"]
                    or member.size != identity["size"]
                    or member.mode != identity["mode"]
                    or member.uid != identity["uid"] or member.gid != identity["gid"]):
                raise ValueError("archive member identity does not match")
            with saved.extractfile(member) as stream:
                if _digest(stream) != identity["sha256"]:
                    raise ValueError("full decoded member digest does not match")
        if saved.next() is not None:
            raise ValueError("archive contains an unlisted member")
    # tar ends before gzip's trailer: drain gzip separately to verify CRC/size
    # for the entire stream, rather than treating a readable tar prefix as proof.
    import gzip
    with gzip.open(path, "rb") as stream:
        _digest(stream, limit=MAX_BYTES + MAX_FILES * 10240 + 10240)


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
        if not isinstance(transaction, str) or re.fullmatch(r"[0-9a-f]{32}", transaction) is None:
            raise ValueError("transaction must be a unique run-qualified hex identity")
        if (not isinstance(members, tuple) or not 1 <= len(members) <= MAX_FILES
                or any(not isinstance(row, dict) for row in members)):
            raise ValueError("explicit bounded immutable member list required")
        # Copy caller data once; changing the caller's list cannot alter the
        # manifest midway through the transaction.
        members = tuple(dict(row) for row in members)
        names = [row["name"] for row in members]
        if len(set(names)) != len(names) or sum(row["size"] for row in members) > MAX_BYTES:
            raise ValueError("duplicate member or aggregate byte bound exceeded")
        for row in members:
            if snapshot(root, row["name"]) != row:
                raise ValueError("source differs from its explicit identity witness")
        required = sum(row["size"] for row in members) * 2 + 1024 * 1024
        available = os.statvfs(destination)
        if available.f_bavail * available.f_frsize < required:
            raise ValueError("insufficient bounded archive and manifest workspace")
        target = destination / ("observations-" + transaction + ".tar.gz")
        manifest = destination / ("observations-" + transaction + ".json")
        temporary = destination / (target.name + ".partial")
        manifest_tmp = destination / (manifest.name + ".partial")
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
            digest = _digest(stream, limit=MAX_BYTES + MAX_FILES * 10240 + 10240)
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
        return dict(archive=str(target), manifest=str(manifest), sha256=digest,
                    count=len(members), logical_bytes=sum(row["size"] for row in members),
                    archive_bytes=target.stat().st_size, source_release="not-supported")
    except (OSError, ValueError, KeyError, TypeError, EOFError, tarfile.TarError, zlib.error) as error:
        raise ArchiveFailure(str(error), artifacts) from error
