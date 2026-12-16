"""Observation policy, durable archive copy and literal restore primitives.

David's 2026-11-24 decision (ca0349c1, design dd10cef9) narrows only
routine successful-build observations. No command exit proves that outcome.
The future owner adapter must supply complete authoritative outcome/dispute
and ordering witnesses. This module reads no jobs. Restore takes an
explicit private reader directory and has no production caller or CLI.
reconcile() only names and judges what one copy transaction left on disk.
release_sources() (design bb3b00c6, 2026-12-11) unlinks only exact members
of a complete transaction whose originals are unchanged under the
controller's per-session publication lock, which it takes from dev-build.py
in the controller store whether the originals sit flat or in their session
shard (review c42fa5b9). plan_session() (2026-12-12) is the roll-up's dry run
for one session shard: it joins the shard to its owning run, names what
classify() would let a pass archive, and acts on nothing. roll_up_session()
(2026-12-13) is the pass that acts on that plan, one session and one batch
at a time. It has no caller, CLI or schedule and this file is not in the
published controller: the weekly workflow, the per-run roll-up of exec
receipts and a separately authorized native acceptance run are still owed.
"""
from contextlib import contextmanager
import gzip
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import stat
import sys
import tarfile
import uuid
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


def _digest(stream, limit=MAX_BYTES, *, copy_to=None):
    digest = hashlib.sha256()
    size = 0
    while block := stream.read(CHUNK):
        size += len(block)
        if size > limit:
            raise ValueError("stream exceeds its complete-read byte bound")
        digest.update(block)
        if copy_to is not None:
            copy_to.write(block)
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


@contextmanager
def _archive_directory(path):
    path = _directory(path)
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(fd)
        if (info.st_uid != os.getuid() or info.st_mode & 0o022
                or not os.path.samestat(info, path.lstat())):
            raise ValueError("restore archive directory must be controller-owned and writable only by its owner")
        yield fd
    finally:
        os.close(fd)


def _open_artifact(path, *, directory=None):
    fd = os.open(path if directory is None else path.name,
                 os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    stream = os.fdopen(fd, "rb")
    info = os.fstat(stream.fileno())
    if not stat.S_ISREG(info.st_mode):
        stream.close()
        raise ValueError("artifact is not a regular file")
    # Inspection can judge read-only copies. Restore publishes controller-owned
    # bytes, so both inputs must come from the checked directory and uid.
    if directory is not None and (info.st_uid != os.getuid() or info.st_mode & 0o077):
        stream.close()
        raise ValueError(f"restore artifact {path.name} has unsafe ownership or mode")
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


def _verify_stream(stream, members, *, restore=None):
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
                    sink = restore[1] if restore is not None and member.name == restore[0] else None
                    if _digest(content, copy_to=sink) != identity["sha256"]:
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


def _read_manifest(path, *, directory=None):
    with _open_artifact(path, directory=directory) as stream:
        raw = stream.read(MANIFEST_BYTES + 1)
    if len(raw) > MANIFEST_BYTES:
        raise ValueError("manifest exceeds its byte bound")
    return json.loads(raw)


def _judge_published(paths, transaction, *, restore=None, directory=None):
    """(manifest, None) when the published pair verifies, else (None, reason)."""
    try:
        payload = _read_manifest(paths["manifest"], directory=directory)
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
    if restore is not None and all(row["name"] != restore[0] for row in members):
        return None, "requested member is absent from the archive manifest"
    with _open_artifact(paths["archive"], directory=directory) as stream:
        if _digest(stream, limit=ARCHIVE_BYTES) != payload.get("sha256"):
            return None, "archive sha256 differs from its manifest"
        stream.seek(0)
        try:
            _verify_stream(stream, tuple(members), restore=restore)
        # BadGzipFile (a CRC or size trailer failure) is an OSError, but it is
        # a judgment on the bytes, not a failure to read them.
        except (ValueError, KeyError, TypeError, EOFError, tarfile.TarError, zlib.error,
                gzip.BadGzipFile) as error:
            return None, "archive member verification failed: " + str(error)
    return payload, None


def restore_member(destination, transaction, reader_root, name):
    """Verify the whole archive and restore one member without replacing a file."""
    if not isinstance(name, str) or FAMILY.fullmatch(name) is None:
        raise ValueError("restore needs one exact literal observation name")
    paths = _transaction_paths(Path(destination), transaction)
    root = _directory(reader_root)
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(directory)
        if (info.st_uid != os.getuid() or info.st_mode & 0o077
                or not os.path.samestat(info, root.lstat())):
            raise ValueError("reader directory must be private and owned by the controller uid")
        temporary = ".observation-restore-" + uuid.uuid4().hex
        fd = os.open(temporary, os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                     0o600, dir_fd=directory)
        published = False
        try:
            with os.fdopen(fd, "w+b") as out:
                try:
                    with _archive_directory(destination) as archive:
                        payload, reason = _judge_published(
                            paths, transaction, restore=(name, out), directory=archive)
                except OSError as error:
                    raise ValueError(f"restore archive or manifest unreadable: {error}") from error
                if reason is not None:
                    raise ValueError(reason)
                row = next(row for row in payload["members"] if row["name"] == name)
                if row["uid"] != os.getuid() or row["mode"] & ~0o700:
                    raise ValueError("member ownership or mode is unsafe for a controller record")
                out.flush()
                saved = os.fstat(out.fileno())
                out.seek(0)
                if saved.st_size != row["size"] or _digest(out) != row["sha256"]:
                    raise ValueError("restored bytes differ from the manifest")
                if saved.st_gid != row["gid"]:
                    os.fchown(out.fileno(), -1, row["gid"])
                os.fchmod(out.fileno(), row["mode"])
                os.utime(out.fileno(), ns=(saved.st_atime_ns, row["mtime_ns"]))
                os.fsync(out.fileno())
                if not os.path.samestat(info, root.lstat()):
                    raise ValueError("literal reader directory changed during restore")
                try:
                    os.link(temporary, name, src_dir_fd=directory, dst_dir_fd=directory,
                            follow_symlinks=False)
                except FileExistsError as error:
                    raise ValueError(f"{root / name} already exists") from error
                published = True
                if not os.path.samestat(info, root.lstat()):
                    raise ValueError(f"reader directory moved after publishing {name} "
                                     f"under directory inode {info.st_ino}")
        finally:
            try:
                os.unlink(temporary, dir_fd=directory)
                os.fsync(directory)
            except OSError as error:
                state = f"{name} was linked" if published else f"{name} was never linked"
                raise ValueError(f"restore cleanup or sync failed in {root}. {state}. "
                                 f"Check temporary record {temporary}: {error}") from error
        return root / name
    finally:
        os.close(directory)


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


def _controller():
    """dev-build.py beside this file: the controller whose writers release excludes.

    Review c42fa5b9 F1 (2026-12-11): release spelled the publication lock's
    path itself, as <root>/<session>.observation.lock, where root is the
    originals' directory. That equals the controller's file only for the
    flat store; handed a session shard it locked a file it had just created
    there, which no writer takes. The store layout (OBSERVATION_SHARDS) and
    the lock (receipt_publication_lock) are therefore taken from the
    controller itself, so neither can drift from the writer that obeys it.
    """
    path = Path(__file__).resolve().with_name("dev-build.py")
    spec = importlib.util.spec_from_file_location("worker_observation_controller", path)
    module = importlib.util.module_from_spec(spec)
    # Its dataclasses resolve their module through sys.modules while it loads.
    sys.modules[spec.name] = module
    try:
        spec.loader.exec_module(module)
    finally:
        sys.modules.pop(spec.name, None)
    return module


def _store_root(controller, store, root, names):
    """Refuse unless `root` is the controller store or the names' own shard in it.

    The writers' lock is <store>/<session>.observation.lock wherever the
    originals sit, so a wrong store would lock a file no writer takes. A
    store is refused when it is itself the shards directory or a shard, and
    a root other than the store must be exactly store/observations/<session>
    for the one session every name belongs to.
    """
    shards = controller.OBSERVATION_SHARDS
    if shards in (store.name, store.parent.name):
        raise ValueError(f"store {store} is a shard directory, not the controller store")
    if os.path.samestat(root.lstat(), store.lstat()):
        return
    sessions = {name.split(".observation-")[0] for name in names}
    session = sessions.pop() if len(sessions) == 1 else None
    try:
        shard = None if session is None else _directory(store / shards / session)
    except (OSError, ValueError):
        shard = None
    if shard is None or not os.path.samestat(root.lstat(), shard.lstat()):
        raise ValueError(f"root {root} is neither the store {store} nor the one session "
                         "shard in it that every name belongs to")


class ReleaseFailure(ValueError):
    """A release that unlinked and then failed carries its whole receipt."""
    def __init__(self, reason, receipt):
        self.receipt = receipt
        super().__init__(reason + "; receipt=" + repr(receipt))


def release_sources(store, root, destination, transaction, names, *, withhold=None):
    """Unlink archived originals, fail-closed: the retirement act itself.

    Design bb3b00c6 (Q1 resolved yes, 2026-12-09) lets an original leave its
    literal path once a verified archive holds it, and the item's trust mark
    (mutating-verb, ca0349c1) makes this the step that must not guess. So the
    whole call refuses, releasing nothing, unless `store` is the controller
    store and `root` is it or the names' own session shard in it, the
    transaction reconciles complete, its archive and manifest are fsynced
    again, and every requested name is an exact member of it, at most
    MAX_FILES distinct names in a tuple. Each original is then released only
    while the controller's own publication lock for its session, taken from
    dev-build.py and never waited on, is ours, and only while its fresh
    witness (inode, size, mode, owner, mtime, ctime, sha256) equals the
    archived one; anything else is retained with its reason, and an already
    missing name is named absent, never released. Eligibility is the
    caller's: this takes no outcome, age or classify() verdict. `withhold`
    is the caller's last say on it, asked under that lock before each
    unlink: the reason this original must stay, or None. It must be a
    brief local look that calls no controller writer, because a live exec
    of the session waits on this lock with its signals blocked (f0604f60).
    """
    try:
        store, root, destination = _directory(store), _directory(root), _directory(destination)
        if root.stat().st_dev != destination.stat().st_dev:
            raise ValueError("archive must share the durable source filesystem")
        if (not isinstance(names, tuple) or not 1 <= len(names) <= MAX_FILES
                or len(set(names)) != len(names)
                or any(not isinstance(name, str) or FAMILY.fullmatch(name) is None
                       for name in names)):
            raise ValueError("release needs a bounded tuple of distinct exact observation names")
        controller = _controller()
        _store_root(controller, store, root, names)
        paths = _transaction_paths(destination, transaction)
        state = reconcile(destination, transaction)
        if state["state"] != "complete":
            raise ValueError("transaction is " + state["state"] + ": " + state.get("reason", ""))
        for role in ("archive", "manifest"):
            with _open_artifact(paths[role]) as stream:
                os.fsync(stream.fileno())
        _fsync_directory(destination)
        payload, reason = _judge_published(paths, transaction)
        if reason is not None or payload["sha256"] != state["sha256"]:
            raise ValueError("published pair changed after reconcile: " + str(reason))
        members = {row["name"]: row for row in payload["members"]}
        outside = [name for name in names if name not in members]
        if outside:
            raise ValueError("names outside the archive manifest: " + ", ".join(outside))
    except (OSError, ValueError, KeyError, TypeError, ImportError, AttributeError) as error:
        raise ValueError(str(error) + "; nothing released") from error
    released, retained, absent = [], [], []
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        for name in names:
            try:
                with controller.receipt_publication_lock(
                        store, name.split(".observation-")[0], wait=False):
                    try:
                        os.lstat(name, dir_fd=directory)
                    except FileNotFoundError:
                        absent.append(name)
                        continue
                    reason = None if withhold is None else withhold()
                    if reason is not None:
                        raise ValueError(reason)
                    if snapshot(root, name) != members[name]:
                        raise ValueError("original differs from its archived witness")
                    # The last look, on the directory fd the unlink uses.
                    last = _identity(os.lstat(name, dir_fd=directory))
                    if last != {key: members[name][key] for key in last}:
                        raise ValueError("original path changed after its witness")
                    os.unlink(name, dir_fd=directory)
                    released.append(name)
            except BlockingIOError:
                retained.append(dict(name=name, reason="a writer holds the session's publication lock"))
            except (OSError, ValueError) as error:
                retained.append(dict(name=name, reason=str(error)))
        receipt = dict(transaction=transaction, archive=str(paths["archive"]),
                       manifest=str(paths["manifest"]), sha256=payload["sha256"],
                       released=released, retained=retained, absent=absent)
        try:
            os.fsync(directory)
        except OSError as error:
            # Partial failure names what landed (builder rule 21.7), and why
            # each other name stayed (review c42fa5b9 F2): the whole receipt.
            raise ReleaseFailure("the store's directory sync failed after release; the archive "
                                 + str(paths["archive"]) + " holds every released name: "
                                 + str(error), receipt) from error
    finally:
        os.close(directory)
    return receipt


# The roll-up's selection, dry: entries one shard may hold before the plan
# refuses it whole. A session writes three receipts per observe() call, so
# a shard past this is itself the growth ca0349c1 names, and is reported.
MAX_SCAN = 4096
# One observation receipt is a native kubectl read (a Job or Pod document,
# tens of KiB); the bound only stops a damaged file being read whole.
RECORD_BYTES = 4 * 1024 * 1024
CLOCK_DOMAIN = ("job_uid", "boot_id", "time_namespace")


def _outcome_adapter():
    """worker-observation-outcome.py beside this file: the owner joins (c7119cc8)."""
    path = Path(__file__).resolve().with_name("worker-observation-outcome.py")
    spec = importlib.util.spec_from_file_location("worker_observation_outcome", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _publication_order(stamps):
    """Each name's monotonic position, or None when no latest can be named.

    observe() stamps every receipt with publication_order under the
    session's publication lock (dev-build.py). The position compares only
    inside one clock domain, so every record must carry the same domain and
    an integer position; a legacy receipt without the stamp, a second boot
    or namespace, or anything malformed leaves the order unknown, and
    classify() then retains the whole session.
    """
    domains, positions = set(), {}
    for name, stamp in stamps.items():
        if not isinstance(stamp, dict) or stamp.get("schema") != 1:
            return None
        domain = tuple(stamp.get(key) for key in CLOCK_DOMAIN)
        position = stamp.get("monotonic_ns")
        if (not all(isinstance(part, str) and part for part in domain)
                or type(position) is not int or position < 0):
            return None
        domains.add(domain)
        positions[name] = position
    return positions if len(domains) <= 1 else None


def plan_session(store, session, read, positive_run, now):
    """The dry run of one session's roll-up: what it would archive, and why the rest stays.

    Design bb3b00c6 joins a session to its owning run's record; nothing on
    main made that join for a shard until now, so release_sources() had no
    batch to be handed. This reads the literal run-owner record, the
    outcome adapter's evidence for its run (with the known-positive
    control), and every receipt in observations/<session>/, then asks
    classify() about each. It copies, locks, moves and writes nothing: the
    action is always "none", and roll_up_session() is what acts on it.
    `eligible` is the one batch archive_copy() accepts: the oldest eligible
    names within its MAX_FILES and its MAX_BYTES (8641fb4b: a batch bounded
    by count alone could be one the copy refuses, every pass, forever);
    `eligible_total` counts them all. A stranger in the shard (a write in
    flight leaves .record-<hex>) or an unreadable receipt makes the order
    incomplete, which retains the whole session.
    """
    controller = _controller()
    adapter = _outcome_adapter()
    if not isinstance(session, str) or adapter.SESSION.fullmatch(session) is None:
        raise ValueError(f"plan needs a controller session name, not {session!r}")
    store = _directory(store)
    shards = controller.OBSERVATION_SHARDS
    if shards in (store.name, store.parent.name):
        raise ValueError(f"store {store} is a shard directory, not the controller store")
    shard = _directory(store / shards / session)
    info = shard.lstat()
    if info.st_uid != os.getuid() or info.st_mode & 0o077:
        raise ValueError(f"shard {shard} is not a private controller directory")
    names, complete = [], True
    with os.scandir(shard) as entries:
        for count, entry in enumerate(entries, 1):
            if count > MAX_SCAN:
                raise ValueError(f"shard {shard} holds more than {MAX_SCAN} entries")
            if FAMILY.fullmatch(entry.name) and entry.name.startswith(session + "."):
                names.append(entry.name)
            else:
                complete = False
    # Only each receipt's order stamp outlives its read: MAX_SCAN whole
    # bodies cost 172 MiB, and the sidecar's limit is 256Mi (8641fb4b).
    stamps, identities = {}, {}
    for name in names:
        try:
            stream, identity = _open(shard, name)
            with stream:
                raw = stream.read(RECORD_BYTES + 1)
            if len(raw) > RECORD_BYTES:
                raise ValueError("observation receipt exceeds its read bound")
            record = json.loads(raw)
            stamps[name] = record.get("publication_order") if isinstance(record, dict) else None
            identities[name] = identity
        except (OSError, ValueError):
            complete = False
    order = _publication_order(stamps) if complete else None
    latest = max(order.values(), default=None) if order else None
    try:
        owner = controller.load_record(store / (session + ".run-owner.json"), limit=65536)
    except (OSError, ValueError):
        owner = None
    evidence = adapter.session_outcomes(read, positive_run, {session: owner})[session]
    decisions = {
        name: classify(name=name, mtime=identities[name]["mtime_ns"] / 1e9 if name in identities else None,
                       order=order.get(name) if order else None, latest_order=latest,
                       outcome=evidence["outcome"], disputed=evidence["disputed"],
                       owners_complete=evidence["owners_complete"],
                       ordering_complete=order is not None, now=now)
        for name in names
    }
    eligible = sorted((name for name, decision in decisions.items()
                       if decision == "archive-copy-eligible"),
                      key=lambda name: (order[name], name))
    batch, size = [], 0
    for name in eligible[:MAX_FILES]:
        size += identities[name]["size"]
        if size > MAX_BYTES:
            break
        batch.append(name)
    retained = {}
    for decision in decisions.values():
        if decision != "archive-copy-eligible":
            retained[decision] = retained.get(decision, 0) + 1
    return dict(action="none", session=session,
                run=owner["run"] if isinstance(owner, dict)
                and adapter.canonical_id(owner.get("run")) else None,
                car=evidence["car"], outcome=evidence["outcome"],
                disputed=evidence["disputed"], why=evidence["why"],
                ordering_complete=order is not None, entries=len(names),
                eligible=batch, eligible_total=len(eligible),
                retained=dict(sorted(retained.items())))


# One pass at a time over a store, whatever its session or destination. The
# kernel drops a dead pass's lock, so under it an interrupted copy is known
# not to be a live one (9165728e).
ROLL_UP_LOCK = "observation-roll-up.lock"
# How many interrupted copies of one batch may stand before a pass refuses:
# nothing here removes them, so each retry needs its own names.
MAX_ATTEMPTS = 8


def _space(path):
    """What df would say of the store's volume: free bytes and free inodes."""
    info = os.statvfs(path)
    return dict(bytes_free=info.f_bavail * info.f_frsize, inodes_free=info.f_favail)


def _batch_transaction(session, members, attempt):
    """The transaction identity of one batch: its session's own hex, then the batch's.

    The first half is how _standing_batch() finds a session's copies by name
    alone, whatever is left of the batch that made them.
    """
    witness = json.dumps([session, attempt, members], sort_keys=True).encode()
    return session.removeprefix("dev-build-") + hashlib.sha256(witness).hexdigest()[:16]


def _standing_batch(session, destination, members):
    """The whole batch, as archived, of a published copy that holds one of `members`, else `members`.

    A pass killed between unlinks leaves fewer originals than its batch had,
    so the batch's identity cannot be derived from them (d3bd4dbf): the copy
    is found by what its manifest holds, and its rows derive it again. Only
    an exactly equal witness counts as held. The same bytes under another
    identity (a restored or renumbered volume) are no damage, but that copy
    can release nothing, so they are copied again. Other bytes under an
    archived name, or a manifest of this session that cannot be read, is
    damage or doubt: it refuses.
    """
    named = re.compile("observations-(" + session.removeprefix("dev-build-") + r"[0-9a-f]{16})\.json")
    for entry in sorted(os.listdir(destination)):
        found = named.fullmatch(entry)
        if found is None:
            continue
        transaction = found[1]
        try:
            rows = _read_manifest(destination / entry)["members"]
            _check_members(rows)
        except (OSError, ValueError, KeyError, TypeError, RecursionError) as error:
            raise ValueError(f"transaction {transaction} has no readable manifest, so what it holds "
                             f"is unknown: {error}; every original stays") from error
        archived = {row["name"]: row for row in rows}
        for row in members:
            if row["name"] in archived and row["sha256"] != archived[row["name"]]["sha256"]:
                raise ValueError(f"{row['name']} has other bytes than transaction {transaction} "
                                 "archived; every original stays")
        if any(archived.get(row["name"]) == row for row in members):
            return tuple(rows)
    return members


def _batch_copy(session, shard, destination, members):
    """(transaction, its member names, interrupted): a verified copy, found or made.

    A pass that died after its copy, before or between its unlinks, left a
    pair this one resumes (_standing_batch), even when that pair holds only
    some of this batch. An interrupted attempt is named and stepped over,
    never repaired or removed. A mismatch is damage to a published name: it
    refuses.
    """
    members = _standing_batch(session, destination, members)
    interrupted = []
    for attempt in range(MAX_ATTEMPTS):
        transaction = _batch_transaction(session, members, attempt)
        state = reconcile(destination, transaction)
        if state["state"] == "interrupted":
            interrupted.append(dict(transaction=transaction, reason=state["reason"]))
            continue
        if state["state"] == "absent":
            archive_copy(shard, destination, members, transaction)
        elif state["state"] != "complete":
            raise ValueError(f"transaction {transaction} is {state['state']}: {state['reason']}; "
                             "every original stays")
        return transaction, tuple(row["name"] for row in members), interrupted
    raise ValueError(f"{MAX_ATTEMPTS} interrupted copies of one batch stand in {destination}; "
                     "every original stays")


def roll_up_session(store, session, destination, read, positive_run, now):
    """One bounded pass over one session: plan, copy, judge again, release.

    Design bb3b00c6 car 3, the observation half (Q1 resolved yes by David,
    2026-12-09). The plan's one batch (plan_session: at most MAX_FILES and
    MAX_BYTES, only a closed successful run's merged, undisputed, older,
    non-latest receipts) is copied by archive_copy(), or found already
    copied by an interrupted pass. The session is then planned AGAIN, so a
    dispute, a red gate or an unread answer that arrived during the copy
    keeps its originals (dd10cef9: eligibility is checked twice), and only
    names eligible both times reach release_sources(). What a local writer
    can still change is checked under its own lock: a receipt the second
    plan did not see may be a new latest or another clock domain, so one
    in the shard keeps everything. The jobs reads stay outside that lock,
    which is taken last and briefly (f0604f60).

    Two lock files are all the pass opens for writing in the store: its own
    observation-roll-up.lock, and the session's publication lock,
    <session>.observation.lock, which it holds around each unlink. Both are
    created when missing and neither is written. Exec receipts, the
    run-owner record and the run's worker intent, claim and record files
    stay where they are: run_sessions() reads those, and an archived exec
    receipt is refused without them (36efe424).

    Returns the plan, the transaction, what was released, retained (with
    why) and absent, the interrupted attempts, and df before and after. A
    df that fails after the release is said in its place and loses nothing
    (d3bd4dbf). A pass killed between unlinks returns nothing; the next one
    with anything left of that batch resumes its transaction, and names
    under `absent` each member already gone. A refusal says which copy
    stands; one after an unlink is ReleaseFailure, which carries
    release_sources()'s whole receipt.
    """
    controller = _controller()
    store, destination = _directory(store), _directory(destination)
    try:
        with controller.controller_lock(store / ROLL_UP_LOCK, wait=False):
            return _roll_up(store, store / controller.OBSERVATION_SHARDS, session,
                            destination, read, positive_run, now)
    except BlockingIOError as error:
        raise ValueError(f"another roll-up holds {store / ROLL_UP_LOCK}; nothing copied or released") from error


def _roll_up(store, shards, session, destination, read, positive_run, now):
    disk = _space(store)
    plan = plan_session(store, session, read, positive_run, now)
    receipt = dict(action="none", session=session, plan=plan, transaction=None, archive=None,
                   manifest=None, sha256=None, released=[], retained=[], absent=[],
                   interrupted=[], disk_before=disk, disk_after=disk)
    if not plan["eligible"]:
        return receipt
    shard = shards / session
    members = tuple(snapshot(shard, name) for name in plan["eligible"])
    transaction, archived, receipt["interrupted"] = _batch_copy(session, shard, destination, members)
    paths = _transaction_paths(destination, transaction)
    receipt.update(action="copied", transaction=transaction, archive=str(paths["archive"]),
                   manifest=str(paths["manifest"]))
    try:
        # Listed before the second plan, so a name missing from it is at
        # worst one that plan judged: the error is towards keeping.
        known = set(os.listdir(shard))
        again = plan_session(store, session, read, positive_run, now)
        held = [name for name in plan["eligible"] if name in archived]
        names = tuple(name for name in held if name in again["eligible"])
        withheld = [dict(name=name, reason="not eligible when judged again before release: outcome "
                         f"{again['outcome']}, disputed {again['disputed']}, ordering complete "
                         f"{again['ordering_complete']}, {again['why']}")
                    for name in held if name not in names]
        withheld += [dict(name=name, reason=f"not in transaction {transaction}, which this pass "
                          "resumed; a later pass archives it")
                     for name in plan["eligible"] if name not in archived]
        gone = [name for name in archived if name not in known and name not in held]

        def newcomer():
            fresh = set(os.listdir(shard)) - known
            return f"{min(fresh)} was published after the last judgment" if fresh else None

        if names:
            receipt.update(release_sources(store, shard, destination, transaction, names,
                                           withhold=newcomer))
    except ReleaseFailure:
        raise
    except (OSError, ValueError) as error:
        raise ValueError(f"{error}; transaction {transaction} stands in {destination} and "
                         "no original was released") from error
    receipt["retained"] = withheld + receipt["retained"]
    receipt["absent"] = gone + receipt["absent"]
    if receipt["released"]:
        receipt["action"] = "released"
    try:
        receipt["disk_after"] = _space(store)
    except OSError as error:
        # The originals are already unlinked: their receipt outlives this read.
        receipt["disk_after"] = dict(unread=str(error))
    return receipt
