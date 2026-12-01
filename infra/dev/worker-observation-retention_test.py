"""Inert retention policy and archive-copy fixtures; never a live store."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch


NAME = "dev-build-0123456789abcdef.observation-" + "a" * 32 + ".json"
OTHER = "dev-build-0123456789abcdef.observation-" + "b" * 32 + ".json"


class Retention(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location(
            "retention", Path(__file__).with_name("worker-observation-retention.py"))
        self.module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.module)

    def decision(self, **changes):
        facts = dict(name=NAME, mtime=1, order=1, latest_order=2,
                     outcome="successful", disputed=False, owners_complete=True,
                     ordering_complete=True, now=700000)
        return self.module.classify(**(facts | changes))

    def test_only_old_nonlatest_success_is_eligible(self):
        self.assertEqual(self.decision(), "archive-copy-eligible")
        for outcome in ("failed", "unknown", "active", "unreported", "closed", "observed"):
            self.assertEqual(self.decision(outcome=outcome), "retain:build-outcome")

    def test_disputed_latest_and_incomplete_reads_retain(self):
        for facts in ({"disputed": True}, {"disputed": None},
                      {"owners_complete": False}, {"ordering_complete": False},
                      {"order": 2}, {"order": None}, {"latest_order": None}):
            self.assertTrue(self.decision(**facts).startswith("retain:"), facts)

    def test_exact_age_boundary_and_future_times_retain(self):
        for mtime in (700000 - 604800, 700001):
            self.assertEqual(self.decision(mtime=mtime), "retain:age")
        self.assertEqual(self.decision(mtime=700000 - 604801), "archive-copy-eligible")

    def test_other_families_and_paths_are_excluded(self):
        for name in ("checkout-observation-" + "a" * 32 + ".json", "x.intent.json",
                     "../" + NAME, NAME + "/x", NAME.upper(), NAME.replace(".observation-", ".exec-")):
            self.assertEqual(self.decision(name=name), "retain:family")

    def test_malformed_order_and_time_retain(self):
        for facts in ({"order": True}, {"order": -1}, {"latest_order": 0},
                      {"mtime": float("nan")}, {"now": float("inf")},
                      {"owners_complete": 1}, {"ordering_complete": 1}):
            self.assertTrue(self.decision(**facts).startswith("retain:"), facts)

    def fixture(self, temporary):
        root = Path(temporary) / "observations"
        archive = Path(temporary) / "archives"
        root.mkdir()
        archive.mkdir()
        source = root / NAME
        source.write_bytes(b'{"full":"original bytes"}\n' * 1000)
        source.chmod(0o600)
        return root, archive, source

    def test_archive_roundtrip_retains_original_and_access_metadata(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "a" * 32)
            self.assertEqual(len(source.read_bytes()), identity["size"])
            with tarfile.open(receipt["archive"], "r:gz") as saved:
                self.assertEqual(saved.getnames(), [NAME])
                self.assertEqual(saved.extractfile(NAME).read(), source.read_bytes())
            manifest = json.loads(Path(receipt["manifest"]).read_text())
            self.assertEqual(manifest["members"], [identity])
            self.assertEqual(manifest["policy"], "observation-copy-v1")
            self.assertEqual(receipt["source_release"], "not-supported")
            self.assertEqual(os.stat(receipt["archive"]).st_mode & 0o777, 0o600)

    def test_changed_or_replaced_source_refuses_without_release(self):
        for change in ("content", "inode", "mode"):
            with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
                root, archive, source = self.fixture(temporary)
                identity = self.module.snapshot(root, NAME)
                if change == "content":
                    source.write_bytes(b"changed")
                elif change == "inode":
                    source.rename(root / OTHER)
                    source.write_bytes(b"replacement")
                    source.chmod(0o600)
                else:
                    source.chmod(0o644)
                with self.assertRaises(self.module.ArchiveFailure):
                    self.module.archive_copy(root, archive, (identity,), "b" * 32)
                self.assertTrue(source.exists())

    def test_symlink_source_is_refused(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            source.rename(root / OTHER)
            source.symlink_to(root / OTHER)
            with self.assertRaises(ValueError):
                self.module.snapshot(root, NAME)

    def test_symlink_archive_root_with_valid_members_is_refused(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            original = source.read_bytes()
            link = Path(temporary) / "archive-link"
            link.symlink_to(archive, target_is_directory=True)
            # A valid member isolates the directory guard: an empty list would
            # refuse even if the archive-directory check disappeared (M3).
            with self.assertRaisesRegex(self.module.ArchiveFailure, "without symlinks") as failure:
                self.module.archive_copy(root, link, (identity,), "c" * 32)
            self.assertEqual(failure.exception.artifacts, ())
            self.assertEqual(list(archive.iterdir()), [])
            self.assertEqual(source.read_bytes(), original)

    def test_identity_change_at_copy_open_refuses_before_member_copy(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            original = source.read_bytes()
            open_source = self.module._open
            calls = 0

            def change_at_copy_open(directory, name):
                nonlocal calls
                calls += 1
                if calls == 2:
                    # The first open is archive_copy's initial witness check;
                    # the second is the copy itself. Change real access metadata
                    # between them, while keeping the original bytes readable.
                    source.chmod(0o400)
                return open_source(directory, name)

            with patch.object(self.module, "_open", side_effect=change_at_copy_open), \
                    patch.object(self.module, "_verify_archive", wraps=self.module._verify_archive) as verify:
                with self.assertRaisesRegex(self.module.ArchiveFailure, "identity changed before copy") as failure:
                    self.module.archive_copy(root, archive, (identity,), "4" * 32)
            self.assertEqual(calls, 2)
            verify.assert_not_called()
            self.assertEqual(source.read_bytes(), original)
            self.assertEqual(source.stat().st_mode & 0o777, 0o400)
            self.assertEqual(set(failure.exception.artifacts), {str(path) for path in archive.iterdir()})
            self.assertTrue(all(path.endswith(".tar.gz.partial") for path in failure.exception.artifacts))

    def test_source_change_after_copy_refuses_before_publication(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            original = source.read_bytes()
            changed = b"writer changed these bytes after the copy\n"
            verify_archive = self.module._verify_archive

            def change_after_verification(path, members):
                verify_archive(path, members)
                source.write_bytes(changed)

            with patch.object(self.module, "_verify_archive", side_effect=change_after_verification) as verify:
                with self.assertRaisesRegex(self.module.ArchiveFailure, "changed while the copy was prepared") as failure:
                    self.module.archive_copy(root, archive, (identity,), "5" * 32)
            verify.assert_called_once()
            self.assertEqual(source.read_bytes(), changed)
            self.assertEqual(set(failure.exception.artifacts), {str(path) for path in archive.iterdir()})
            self.assertTrue(all(path.endswith(".tar.gz.partial") for path in failure.exception.artifacts))
            # The archive itself verified the pre-change bytes; only the later
            # source witness check distinguishes this concurrent writer (M2).
            with tarfile.open(failure.exception.artifacts[0], "r:gz") as saved:
                self.assertEqual(saved.extractfile(NAME).read(), original)

    def test_duplicate_manifest_and_budget_refuse_before_writing(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            for members in ((identity, identity), (identity,) * 65):
                with self.assertRaises(self.module.ArchiveFailure):
                    self.module.archive_copy(root, archive, members, "d" * 32)
            self.assertEqual(list(archive.iterdir()), [])
            self.assertTrue(source.exists())

    def test_existing_archive_is_never_overwritten(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "e" * 32)
            original = Path(receipt["archive"]).read_bytes()
            with self.assertRaises(self.module.ArchiveFailure):
                self.module.archive_copy(root, archive, (identity,), "e" * 32)
            self.assertEqual(Path(receipt["archive"]).read_bytes(), original)
            self.assertTrue(source.exists())

    def test_fsync_failure_reports_artifacts_and_preserves_source(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            with patch.object(self.module.os, "fsync", side_effect=OSError("fixture fsync failure")):
                with self.assertRaises(self.module.ArchiveFailure) as failure:
                    self.module.archive_copy(root, archive, (identity,), "f" * 32)
            self.assertTrue(source.exists())
            self.assertTrue(failure.exception.artifacts)
            self.assertTrue(all(Path(path).exists() for path in failure.exception.artifacts))

    def test_digest_refuses_a_growing_stream_past_its_bound(self):
        import io
        with self.assertRaises(ValueError):
            self.module._digest(io.BytesIO(b"a" * 9), limit=8)

    def test_corrupt_gzip_trailer_is_not_a_verified_tar_prefix(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "1" * 32)
            path = Path(receipt["archive"])
            raw = path.read_bytes()
            path.write_bytes(raw[:-8] + b"\0" * 8)
            with self.assertRaises((ValueError, OSError, tarfile.TarError)):
                self.module._verify_archive(path, (identity,))
            self.assertTrue(source.exists())

    def test_failed_manifest_publication_names_the_published_archive(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            link = self.module.os.link
            def publish(first, second, **kwargs):
                if str(second).endswith(".json"):
                    raise OSError("fixture manifest publication failed")
                return link(first, second, **kwargs)
            with patch.object(self.module.os, "link", side_effect=publish):
                with self.assertRaises(self.module.ArchiveFailure) as failure:
                    self.module.archive_copy(root, archive, (identity,), "2" * 32)
            self.assertTrue(any(path.endswith(".tar.gz") for path in failure.exception.artifacts))
            self.assertTrue(source.exists())

    def test_decoder_failures_name_partial_artifacts_without_releasing_sources(self):
        for mode in ("truncated-trailer", "invalid-deflate"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
                root, archive, source = self.fixture(temporary)
                identity = self.module.snapshot(root, NAME)
                sync = self.module.os.fsync
                corrupted = False
                def corrupt(fd):
                    nonlocal corrupted
                    sync(fd)
                    if not corrupted:
                        corrupted = True
                        if mode == "truncated-trailer":
                            os.ftruncate(fd, os.fstat(fd).st_size - 4)
                        else:
                            os.lseek(fd, 10, os.SEEK_SET)
                            os.write(fd, b"\x07")  # reserved DEFLATE block type
                with patch.object(self.module.os, "fsync", side_effect=corrupt):
                    with self.assertRaises(self.module.ArchiveFailure) as failure:
                        self.module.archive_copy(root, archive, (identity,), "3" * 32)
                self.assertEqual(source.read_bytes(), b'{"full":"original bytes"}\n' * 1000)
                self.assertTrue(failure.exception.artifacts)
                self.assertIn("no source release attempted", str(failure.exception))

    # reconcile(): the review of car 73d3e7cd asked that every partial and
    # published artifact a transaction left — after failure, signal or retry,
    # and the partial hard links a SUCCESS keeps — be named and judged before
    # anything wires the copy. It reads; it never removes or relinks.

    def listing(self, directory):
        return {path.name: (path.lstat().st_ino, path.read_bytes())
                for path in Path(directory).iterdir()}

    def test_success_names_its_retained_partial_hard_links(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "6" * 32)
            self.assertEqual(receipt["partials"], [receipt["archive"] + ".partial",
                                                   receipt["manifest"] + ".partial"])
            self.assertEqual(Path(receipt["partials"][0]).stat().st_ino,
                             Path(receipt["archive"]).stat().st_ino)
            self.assertEqual(Path(receipt["partials"][1]).stat().st_ino,
                             Path(receipt["manifest"]).stat().st_ino)

    def test_reconcile_absent_transaction_names_nothing(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            report = self.module.reconcile(archive, "7" * 32)
            self.assertEqual(report["state"], "absent")
            self.assertEqual(report["artifacts"], [])
            self.assertEqual(report["action"], "none")
            self.assertEqual(report["source_release"], "not-supported")

    def test_reconcile_complete_transaction_verifies_and_changes_nothing(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "8" * 32)
            before, original = self.listing(archive), source.read_bytes()
            report = self.module.reconcile(archive, "8" * 32)
            self.assertEqual(report["state"], "complete", report)
            self.assertEqual(report["sha256"], receipt["sha256"])
            self.assertEqual(report["count"], 1)
            self.assertEqual(sorted(row["role"] for row in report["artifacts"]),
                             ["archive", "archive-partial", "manifest", "manifest-partial"])
            self.assertEqual({row["path"] for row in report["artifacts"]},
                             {str(path) for path in archive.iterdir()})
            self.assertEqual(self.listing(archive), before)
            self.assertEqual(source.read_bytes(), original)

    def test_reconcile_names_a_published_archive_whose_manifest_never_landed(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            link = self.module.os.link
            def publish(first, second, **kwargs):
                if str(second).endswith(".json"):
                    raise OSError("fixture manifest publication failed")
                return link(first, second, **kwargs)
            with patch.object(self.module.os, "link", side_effect=publish):
                with self.assertRaises(self.module.ArchiveFailure):
                    self.module.archive_copy(root, archive, (identity,), "9" * 32)
            before = self.listing(archive)
            report = self.module.reconcile(archive, "9" * 32)
            self.assertEqual(report["state"], "interrupted")
            self.assertIn("manifest", report["reason"])
            self.assertEqual(sorted(row["role"] for row in report["artifacts"]),
                             ["archive", "archive-partial", "manifest-partial"])
            self.assertEqual(self.listing(archive), before)

    def test_reconcile_names_an_unpublished_partial_after_a_failed_write(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            with patch.object(self.module.os, "fsync", side_effect=OSError("fixture fsync failure")):
                with self.assertRaises(self.module.ArchiveFailure):
                    self.module.archive_copy(root, archive, (identity,), "a" * 31 + "0")
            report = self.module.reconcile(archive, "a" * 31 + "0")
            self.assertEqual(report["state"], "interrupted")
            self.assertEqual([row["role"] for row in report["artifacts"]], ["archive-partial"])
            self.assertTrue(source.exists())

    def test_reconcile_calls_only_a_prefix_of_the_creation_order_interrupted(self):
        # Review 1e23dc97 F1: archive_copy creates archive-partial,
        # manifest-partial, archive, manifest in that order and removes none,
        # so a failure, signal or refused retry leaves a PREFIX of that order.
        # Any other set means a name was lost or removed after it landed — a
        # manifest-vouched archive gone, its partial the only copy — and
        # "interrupted" would invite clearing it as a failed attempt. Every
        # subset of a successful copy's four names, removed, is judged here.
        import itertools
        order = ("archive-partial", "manifest-partial", "archive", "manifest")
        for count in range(len(order) + 1):
            for removed in itertools.combinations(order, count):
                kept = tuple(role for role in order if role not in removed)
                with self.subTest(removed=removed), tempfile.TemporaryDirectory(
                        prefix="boss-observation-copy-") as temporary:
                    root, archive, source = self.fixture(temporary)
                    identity = self.module.snapshot(root, NAME)
                    transaction = "7" * 31 + "1"
                    receipt = self.module.archive_copy(root, archive, (identity,), transaction)
                    paths = dict(zip(order, (Path(path) for path in
                                             receipt["partials"] + [receipt["archive"],
                                                                    receipt["manifest"]])))
                    for role in removed:
                        paths[role].unlink()
                    before = self.listing(archive)
                    report = self.module.reconcile(archive, transaction)
                    if not kept:
                        expected = "absent"
                    elif kept == order:
                        expected = "complete"
                    elif kept == order[:len(kept)]:
                        expected = "interrupted"
                    else:
                        expected = "mismatch"
                    self.assertEqual(report["state"], expected, report)
                    if expected == "mismatch":
                        self.assertIn("never removes", report["reason"])
                    self.assertEqual(sorted(row["role"] for row in report["artifacts"]),
                                     sorted(kept))
                    self.assertEqual(self.listing(archive), before)
                    self.assertTrue(source.exists())

    def test_reconcile_reports_an_interrupted_archive_that_is_not_its_partial_as_mismatch(self):
        # The hard-link witness is judged before an interruption is named:
        # a published archive that is not archive-partial's inode was not
        # produced by archive_copy stopping after its first link.
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "8" * 31 + "1")
            Path(receipt["manifest"]).unlink()
            published = Path(receipt["archive"])
            raw = published.read_bytes()
            published.unlink()
            published.write_bytes(raw)
            report = self.module.reconcile(archive, "8" * 31 + "1")
            self.assertEqual(report["state"], "mismatch", report)
            self.assertIn("archive-partial is not a hard link", report["reason"])

    def test_reconcile_reports_mismatch_when_published_bytes_disagree(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "b" * 31 + "0")
            path = Path(receipt["archive"])
            raw = path.read_bytes()
            path.write_bytes(raw[:-8] + b"\0" * 8)
            before = self.listing(archive)
            report = self.module.reconcile(archive, "b" * 31 + "0")
            self.assertEqual(report["state"], "mismatch")
            self.assertIn("sha256", report["reason"])
            self.assertEqual(self.listing(archive), before)

    def test_reconcile_reports_mismatch_when_the_manifest_names_another_member(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "c" * 31 + "0")
            manifest = Path(receipt["manifest"])
            payload = json.loads(manifest.read_text())
            payload["members"][0]["sha256"] = "0" * 64
            # Same inode, rewritten in place: the partial witness still links.
            with manifest.open("r+") as stream:
                stream.truncate(0)
                json.dump(payload, stream, sort_keys=True)
            report = self.module.reconcile(archive, "c" * 31 + "0")
            self.assertEqual(report["state"], "mismatch")
            self.assertIn("member", report["reason"])

    def test_reconcile_names_the_invalid_manifest_member_and_cause(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            transaction = "1c" * 16
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), transaction)
            manifest = Path(receipt["manifest"])
            payload = json.loads(manifest.read_text())
            incomplete = dict(identity)
            del incomplete["ctime_ns"]
            self.assertEqual(self.module.reconcile(archive, transaction)["state"], "complete")
            cases = (
                ([7], "0 is not an object"),
                ([identity, 7], "1 is not an object"),
                ([dict(identity, name=7)], "0 name is not a string"),
                ([dict(identity, name="unrelated.log")], "0 name is outside the observation family"),
                ([dict(identity, sha256=7)], "0 sha256 is not 64 lowercase hex"),
                ([dict(identity, sha256="A" * 64)], "0 sha256 is not 64 lowercase hex"),
                ([dict(identity, inode=-1)], "0 field inode is negative"),
                ([dict(identity, size=float(identity["size"]))],
                 "0 field size is missing or not an integer"),
                ([dict(identity, mtime_ns=True)], "0 field mtime_ns is missing or not an integer"),
                ([incomplete], "0 field ctime_ns is missing or not an integer"),
                ([dict(identity, mode=10**400)], "0 mode exceeds 0o7777"),
                ([dict(identity, mode=0o644)], "0 mode 0o644 is not private"),
            )
            for index, (members, reason) in enumerate(cases):
                with self.subTest(case=index, reason=reason):
                    # Preserve the partial hard link and all archive bytes.
                    manifest.write_text(json.dumps(dict(payload, members=members)))
                    before = self.listing(archive)
                    report = self.module.reconcile(archive, transaction)
                    self.assertEqual(report["state"], "mismatch", report)
                    self.assertEqual(report["reason"], f"manifest member {reason}")
                    self.assertEqual(self.listing(archive), before)

    def test_reconcile_rejects_a_duplicate_literal_member_even_when_both_digests_match(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            transaction = "2c" * 16
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), transaction)
            path, manifest = Path(receipt["archive"]), Path(receipt["manifest"])
            with tarfile.open(path, "r:gz") as saved:
                member = saved.getmember(NAME)
            with tarfile.open(path, "w:gz") as saved:
                for _ in range(2):
                    with source.open("rb") as content:
                        saved.addfile(member, content)
            payload = json.loads(manifest.read_text())
            payload["members"].append(identity)
            payload["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
            manifest.write_text(json.dumps(payload))
            before = self.listing(archive)
            report = self.module.reconcile(archive, transaction)
            self.assertEqual(report["state"], "mismatch", report)
            self.assertIn("duplicate member", report["reason"])
            self.assertEqual(self.listing(archive), before)

    def test_reconcile_applies_the_copy_payload_bound_excluding_tar_overhead(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            other = root / OTHER
            other.write_bytes(source.read_bytes())
            other.chmod(0o600)
            transaction = "3c" * 16
            members = tuple(self.module.snapshot(root, name) for name in (NAME, OTHER))
            logical_bytes = sum(member["size"] for member in members)
            self.module.archive_copy(root, archive, members, transaction)
            with patch.object(self.module, "MAX_BYTES", logical_bytes):
                self.assertEqual(self.module.reconcile(archive, transaction)["state"], "complete")
            before = self.listing(archive)
            with patch.object(self.module, "MAX_BYTES", logical_bytes - 1):
                report = self.module.reconcile(archive, transaction)
            self.assertEqual(report["state"], "mismatch", report)
            self.assertIn("aggregate byte bound", report["reason"])
            self.assertEqual(self.listing(archive), before)

    def test_reconcile_reports_mismatch_when_a_partial_is_not_its_published_inode(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "d" * 31 + "0")
            partial = Path(receipt["archive"] + ".partial")
            raw = partial.read_bytes()
            partial.unlink()
            partial.write_bytes(raw)
            partial.chmod(0o600)
            report = self.module.reconcile(archive, "d" * 31 + "0")
            self.assertEqual(report["state"], "mismatch")
            self.assertIn("partial", report["reason"])

    def test_reconcile_refuses_a_symlinked_artifact_and_removes_nothing(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "e" * 31 + "0")
            manifest = Path(receipt["manifest"])
            elsewhere = Path(temporary) / "elsewhere.json"
            manifest.rename(elsewhere)
            manifest.symlink_to(elsewhere)
            before = {path.name for path in archive.iterdir()}
            with self.assertRaisesRegex(ValueError, "symlink or not a regular file"):
                self.module.reconcile(archive, "e" * 31 + "0")
            self.assertEqual({path.name for path in archive.iterdir()}, before)
            self.assertTrue(elsewhere.exists())

    def test_reconcile_reports_a_corrupt_gzip_as_mismatch_even_when_its_digest_agrees(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "5" * 31 + "0")
            path, manifest = Path(receipt["archive"]), Path(receipt["manifest"])
            path.write_bytes(path.read_bytes()[:-8] + b"\0" * 8)
            payload = json.loads(manifest.read_text())
            # The manifest now vouches for the corrupt bytes: only decoding
            # the whole gzip stream (its CRC) can tell this archive is bad.
            payload["sha256"] = hashlib.sha256(path.read_bytes()).hexdigest()
            with manifest.open("r+") as stream:
                stream.truncate(0)
                json.dump(payload, stream, sort_keys=True)
            report = self.module.reconcile(archive, "5" * 31 + "0")
            self.assertEqual(report["state"], "mismatch")
            self.assertIn("archive member verification failed", report["reason"])

    def extended_archive(self, kind, content, identity, extension):
        """A gzip tar opening on a tar extension record (pax or GNU long name)
        whose body decodes to `extension` bytes, then the genuine member, so
        the member checks pass and only the order of the bound decides."""
        import gzip
        member = tarfile.TarInfo(NAME)
        member.size, member.mode = identity["size"], identity["mode"]
        member.uid, member.gid = identity["uid"], identity["gid"]
        member.mtime = identity["mtime_ns"] // 1000000000

        def pad(raw):
            return raw + b"\0" * (-len(raw) % tarfile.BLOCKSIZE)
        if kind == "pax":
            member.pax_headers = {"comment": "x" * extension}
            header = member.tobuf(tarfile.PAX_FORMAT)
        else:
            longname = tarfile.TarInfo("././@LongLink")
            body = NAME.encode() + b"\0" * (extension - len(NAME))
            longname.type, longname.size = tarfile.GNUTYPE_LONGNAME, len(body)
            header = (longname.tobuf(tarfile.GNU_FORMAT) + pad(body)
                      + member.tobuf(tarfile.GNU_FORMAT))
        return gzip.compress(header + pad(content) + b"\0" * (2 * tarfile.BLOCKSIZE))

    def test_reconcile_bounds_decoded_bytes_before_the_tar_parser_reads_an_extension(self):
        # Review 1b33544e: tarfile reads a pax or GNU long-name record's whole
        # decoded body before it returns the member, and the compressed-byte
        # bound does not bound decoding, so a small gzip could make the parser
        # read without limit before any member check ran. The bound is patched
        # small so the fixture stays small; the extension is four times it.
        import gzip
        bound, extension = 64 * 1024, 256 * 1024
        for kind in ("pax", "gnu-longname"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory(
                    prefix="boss-observation-copy-") as temporary:
                root, archive, source = self.fixture(temporary)
                identity = self.module.snapshot(root, NAME)
                receipt = self.module.archive_copy(root, archive, (identity,), "6" * 31 + "1")
                decoded = []
                read = gzip.GzipFile.read

                def counted(stream, size=-1):
                    block = read(stream, size)
                    decoded.append(len(block))
                    return block
                with patch.object(self.module, "ARCHIVE_BYTES", bound):
                    # Control: the genuine archive fits the bound and verifies.
                    self.assertEqual(self.module.reconcile(archive, "6" * 31 + "1")["state"],
                                     "complete")
                    path, manifest = Path(receipt["archive"]), Path(receipt["manifest"])
                    raw = self.extended_archive(kind, source.read_bytes(), identity, extension)
                    self.assertLess(len(raw), bound)
                    path.write_bytes(raw)
                    payload = json.loads(manifest.read_text())
                    payload["sha256"] = hashlib.sha256(raw).hexdigest()
                    with manifest.open("r+") as stream:
                        stream.truncate(0)
                        json.dump(payload, stream, sort_keys=True)
                    with patch.object(gzip.GzipFile, "read", counted):
                        report = self.module.reconcile(archive, "6" * 31 + "1")
                # Causal, so checked first: no decoder ever produced more than
                # the bound plus the one byte that proves it was exceeded. The
                # old order also ended in a byte-bound mismatch, but only after
                # the parser had decoded and interpreted the whole record.
                self.assertLessEqual(sum(decoded), bound + 1, (len(decoded), sum(decoded)))
                self.assertEqual(report["state"], "mismatch", report)
                self.assertIn("before the tar parser", report["reason"])
                self.assertTrue(source.exists())

    def test_reconcile_reports_mismatch_when_the_manifest_names_another_transaction(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "1" * 31 + "0")
            manifest = Path(receipt["manifest"])
            payload = json.loads(manifest.read_text())
            payload["transaction"] = "2" * 32
            with manifest.open("r+") as stream:
                stream.truncate(0)
                json.dump(payload, stream, sort_keys=True)
            report = self.module.reconcile(archive, "1" * 31 + "0")
            self.assertEqual(report["state"], "mismatch")
            self.assertIn("does not name this transaction", report["reason"])

    def test_reconcile_judges_a_deeply_nested_manifest_as_mismatch(self):
        # Review 1e23dc97 N2: nesting within MANIFEST_BYTES makes json.loads
        # raise RecursionError, which escaped the judgment uncaught.
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "9" * 31 + "1")
            nested = "[" * 200000
            self.assertLess(len(nested), self.module.MANIFEST_BYTES)
            # Same inode, rewritten in place: the partial witness still links.
            with open(receipt["manifest"], "r+") as stream:
                stream.truncate(0)
                stream.write(nested)
            report = self.module.reconcile(archive, "9" * 31 + "1")
            self.assertEqual(report["state"], "mismatch", report)
            self.assertIn("manifest unreadable as bounded JSON", report["reason"])

    def test_reconcile_refuses_an_unreadable_name_rather_than_calling_it_absent(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            self.module.archive_copy(root, archive, (identity,), "3" * 31 + "0")
            archive.chmod(0o600)  # no search: every lstat inside is denied
            try:
                with self.assertRaisesRegex(ValueError, "unreadable; nothing judged"):
                    self.module.reconcile(archive, "3" * 31 + "0")
            finally:
                archive.chmod(0o700)
            self.assertEqual(len(list(archive.iterdir())), 4)

    def test_reconcile_refuses_an_artifact_that_changes_while_it_is_judged(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            receipt = self.module.archive_copy(root, archive, (identity,), "4" * 31 + "0")
            judge = self.module._judge_published

            def touched_mid_judgment(paths, transaction):
                verdict = judge(paths, transaction)
                os.utime(receipt["manifest"], ns=(1, 1))
                return verdict

            with patch.object(self.module, "_judge_published", side_effect=touched_mid_judgment):
                with self.assertRaisesRegex(ValueError, "changed while it was judged"):
                    self.module.reconcile(archive, "4" * 31 + "0")

    def test_reconcile_refuses_a_malformed_transaction_or_directory(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-copy-") as temporary:
            root, archive, source = self.fixture(temporary)
            for transaction in ("../x", "A" * 32, "a" * 31, None):
                with self.assertRaises(ValueError):
                    self.module.reconcile(archive, transaction)
            link = Path(temporary) / "archive-link"
            link.symlink_to(archive, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, "without symlinks"):
                self.module.reconcile(link, "f" * 31 + "0")


if __name__ == "__main__":
    unittest.main()
