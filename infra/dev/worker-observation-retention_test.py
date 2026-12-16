"""Inert retention policy and archive-copy fixtures; never a live store."""
import contextlib
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch


NAME = "dev-build-0123456789abcdef.observation-" + "a" * 32 + ".json"
OTHER = "dev-build-0123456789abcdef.observation-" + "b" * 32 + ".json"
THIRD = "dev-build-0123456789abcdef.observation-" + "c" * 32 + ".json"
SESSION = NAME.split(".observation-")[0]
ELSEWHERE = "dev-build-fedcba9876543210.observation-" + "d" * 32 + ".json"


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

    def test_restore_reopens_literal_path_with_controller_reader(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-restore-") as temporary:
            root, archive, source = self.fixture(temporary)
            original = b'{"stdout":"original bytes"}\n'
            source.write_bytes(original)
            source.chmod(0o400)
            identity = self.module.snapshot(root, NAME)
            transaction = "1" * 32
            self.module.archive_copy(root, archive, (identity,), transaction)
            target = Path(temporary) / "reader"
            target.mkdir(mode=0o700)

            self.module.restore_member(archive, transaction, target, NAME)

            restored = target / NAME
            installed = restored.stat()
            self.assertEqual(restored.read_bytes(), original)
            self.assertEqual(installed.st_mode & 0o777, identity["mode"])
            self.assertEqual(installed.st_uid, identity["uid"])
            self.assertEqual(installed.st_gid, identity["gid"])
            self.assertEqual(installed.st_mtime_ns, identity["mtime_ns"])
            spec = importlib.util.spec_from_file_location(
                "observation_restore_controller", Path(__file__).with_name("dev-build.py"))
            controller = importlib.util.module_from_spec(spec)
            with patch.dict(sys.modules, {spec.name: controller}):
                spec.loader.exec_module(controller)
                self.assertEqual(controller.load_record(restored), {"stdout": "original bytes"})
            self.assertEqual(list(target.iterdir()), [restored])
            self.assertEqual(self.module.reconcile(archive, transaction)["state"], "complete")

    def test_restore_does_not_publish_from_a_corrupt_or_incomplete_pair(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-restore-") as temporary:
            root, archive, source = self.fixture(temporary)
            transaction = "2" * 32
            receipt = self.module.archive_copy(
                root, archive, (self.module.snapshot(root, NAME),), transaction)
            target = Path(temporary) / "reader"
            target.mkdir(mode=0o700)
            with self.assertRaisesRegex(ValueError, "member"):
                self.module.restore_member(archive, transaction, target, OTHER)
            with open(receipt["archive"], "ab") as stream:
                stream.write(b"invalid trailer")
            with self.assertRaisesRegex(ValueError, "sha256"):
                self.module.restore_member(archive, transaction, target, NAME)
            self.assertEqual(list(target.iterdir()), [])
            self.assertTrue(source.is_file())

    def test_restore_refuses_a_destination_installed_during_verification(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-restore-") as temporary:
            root, archive, source = self.fixture(temporary)
            transaction = "3" * 32
            self.module.archive_copy(
                root, archive, (self.module.snapshot(root, NAME),), transaction)
            target = Path(temporary) / "reader"
            target.mkdir(mode=0o700)
            restored = target / NAME
            real_link = os.link

            def other_writer_first(*args, **kwargs):
                restored.write_bytes(b"the other writer's record")
                return real_link(*args, **kwargs)

            with patch.object(self.module.os, "link", side_effect=other_writer_first):
                with self.assertRaisesRegex(ValueError, "already exists"):
                    self.module.restore_member(archive, transaction, target, NAME)
            self.assertEqual(restored.read_bytes(), b"the other writer's record")
            self.assertEqual(list(target.iterdir()), [restored])

    def test_archive_directory_requires_controller_ownership_and_safe_mode(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-archive-") as temporary:
            directory = Path(temporary)
            directory.chmod(0o750)
            with self.module._archive_directory(directory):
                pass
            directory.chmod(0o770)
            with self.assertRaisesRegex(ValueError, "archive directory"):
                with self.module._archive_directory(directory):
                    self.fail("opened a group-writable archive directory")
            directory.chmod(0o750)
            with patch.object(self.module.os, "getuid", return_value=directory.stat().st_uid + 1):
                with self.assertRaisesRegex(ValueError, "archive directory"):
                    with self.module._archive_directory(directory):
                        self.fail("opened a foreign archive directory")

    def test_restore_artifact_open_requires_private_controller_files(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-artifact-") as temporary:
            directory = Path(temporary)
            path = directory / "record"
            path.touch(mode=0o600)
            fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY)
            try:
                with self.module._open_artifact(path, directory=fd):
                    pass
                path.chmod(0o660)
                with self.assertRaisesRegex(ValueError, "ownership or mode"):
                    self.module._open_artifact(path, directory=fd).close()
                path.chmod(0o600)
                with patch.object(self.module.os, "getuid", return_value=path.stat().st_uid + 1):
                    with self.assertRaisesRegex(ValueError, "ownership or mode"):
                        self.module._open_artifact(path, directory=fd).close()
            finally:
                os.close(fd)

    def test_restore_requires_a_private_reader_directory(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-restore-") as temporary:
            root, archive, source = self.fixture(temporary)
            transaction = "4" * 32
            self.module.archive_copy(root, archive, (self.module.snapshot(root, NAME),), transaction)
            target = Path(temporary) / "reader"
            target.mkdir()
            target.chmod(0o755)
            with self.assertRaisesRegex(ValueError, "reader directory"):
                self.module.restore_member(archive, transaction, target, NAME)
            self.assertEqual(list(target.iterdir()), [])
            target.chmod(0o700)
            with patch.object(self.module.os, "getuid", return_value=target.stat().st_uid + 1):
                with self.assertRaisesRegex(ValueError, "reader directory"):
                    self.module.restore_member(archive, transaction, target, NAME)
            with patch.object(self.module.os.path, "samestat", return_value=False):
                with self.assertRaisesRegex(ValueError, "reader directory"):
                    self.module.restore_member(archive, transaction, target, NAME)
            self.assertEqual(list(target.iterdir()), [])

    def test_restore_wires_in_archive_permissions_for_both_inputs(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-restore-") as temporary:
            root, archive, source = self.fixture(temporary)
            transaction = "6" * 32
            receipt = self.module.archive_copy(
                root, archive, (self.module.snapshot(root, NAME),), transaction)
            target = Path(temporary) / "reader"
            target.mkdir(mode=0o700)
            for key in ("archive", "manifest"):
                with self.subTest(artifact=key):
                    path = Path(receipt[key])
                    path.chmod(0o660)
                    with self.assertRaisesRegex(ValueError, "ownership or mode"):
                        self.module.restore_member(archive, transaction, target, NAME)
                    self.assertEqual(list(target.iterdir()), [])
                    path.chmod(0o600)
            with self.assertRaisesRegex(ValueError, "archive or manifest unreadable"):
                self.module.restore_member(archive, "7" * 32, target, NAME)
            self.assertEqual(list(target.iterdir()), [])

    def test_restore_validates_member_metadata_and_staged_bytes(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-restore-") as temporary:
            root, archive, source = self.fixture(temporary)
            identity = self.module.snapshot(root, NAME)
            transaction = "5" * 32
            self.module.archive_copy(root, archive, (identity,), transaction)
            target = Path(temporary) / "reader"
            target.mkdir(mode=0o700)
            original_judge = self.module._judge_published

            def validate_with_fault(paths, transaction_id, **kwargs):
                payload, reason = original_judge(paths, transaction_id, **kwargs)
                if fault == "foreign uid":
                    payload["members"][0] = dict(identity, uid=identity["uid"] + 1)
                elif fault == "unsafe mode":
                    payload["members"][0] = dict(identity, mode=0o4640)
                else:
                    kwargs["restore"][1].truncate(identity["size"] - 1)
                return payload, reason

            for fault, reason in (("foreign uid", "ownership or mode"),
                                  ("unsafe mode", "ownership or mode"),
                                  ("short write", "bytes differ")):
                with self.subTest(fault=fault), \
                        patch.object(self.module, "_judge_published", side_effect=validate_with_fault):
                    with self.assertRaisesRegex(ValueError, reason):
                        self.module.restore_member(archive, transaction, target, NAME)
                    self.assertEqual(list(target.iterdir()), [])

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

    # Release is the retirement act (design bb3b00c6, Q1 resolved yes): an
    # original leaves its literal path only behind a verified published pair
    # and its own unchanged witness, taken under the session's writer lock.
    #
    # Review c42fa5b9 F1: the writers' lock lives in the controller STORE,
    # wherever the originals sit, so the fixture is a store laid out the
    # way dev-build.py lays it out: the flat store itself, or one session's
    # shard inside it made by the controller's own observation_shard.
    def archived(self, temporary, transaction, names=(NAME, OTHER), shard=False):
        store = Path(temporary) / "workers"
        store.mkdir(mode=0o700)
        root = self.controller().observation_shard(store, SESSION) if shard else store
        archive = Path(temporary) / "archives"
        archive.mkdir(mode=0o700)
        for index, name in enumerate(names):
            (root / name).write_bytes(b'{"full":"original bytes"}\n' * 1000 if index == 0
                                      else b'{"other":"original bytes"}\n' * 10)
            (root / name).chmod(0o600)
        members = tuple(self.module.snapshot(root, name) for name in names)
        self.module.archive_copy(root, archive, members, transaction)
        return store, root, archive

    def controller(self):
        spec = importlib.util.spec_from_file_location(
            "observation_release_controller", Path(__file__).with_name("dev-build.py"))
        controller = importlib.util.module_from_spec(spec)
        with patch.dict(sys.modules, {spec.name: controller}):
            spec.loader.exec_module(controller)
        return controller

    def test_release_unlinks_verified_unchanged_originals_and_restore_returns_them(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "5" * 32
            store, root, archive = self.archived(temporary, transaction)
            original = (root / NAME).read_bytes()
            receipt = self.module.release_sources(store, root, archive, transaction, (NAME, OTHER))
            self.assertEqual(receipt["released"], [NAME, OTHER])
            self.assertEqual(receipt["retained"], [])
            self.assertFalse((root / NAME).exists())
            self.assertFalse((root / OTHER).exists())
            self.assertEqual(self.module.reconcile(archive, transaction)["state"], "complete")
            reader = Path(temporary) / "reader"
            reader.mkdir(mode=0o700)
            self.assertEqual(self.module.restore_member(archive, transaction, reader, NAME).read_bytes(),
                             original)

    def test_release_retains_an_original_that_changed_after_its_copy(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "6" * 32
            store, root, archive = self.archived(temporary, transaction)
            changed = bytearray((root / OTHER).read_bytes())
            changed[0:1] = b"["
            with open(root / OTHER, "r+b") as stream:
                stream.write(bytes(changed))
            receipt = self.module.release_sources(store, root, archive, transaction, (NAME, OTHER))
            self.assertEqual(receipt["released"], [NAME])
            self.assertEqual([row["name"] for row in receipt["retained"]], [OTHER])
            self.assertIn("differs from its archived witness", receipt["retained"][0]["reason"])
            self.assertTrue((root / OTHER).is_file())

    def test_release_refuses_whole_before_any_unlink_on_an_unverified_pair(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "7" * 32
            store, root, archive = self.archived(temporary, transaction)
            with open(archive / ("observations-" + transaction + ".tar.gz"), "ab") as stream:
                stream.write(b"invalid trailer")
            with self.assertRaisesRegex(ValueError, "nothing released"):
                self.module.release_sources(store, root, archive, transaction, (NAME,))
            self.assertTrue((root / NAME).is_file())
            self.assertTrue((root / OTHER).is_file())

    def test_release_refuses_names_outside_the_manifest_or_its_bound(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "8" * 32
            store, root, archive = self.archived(temporary, transaction, names=(NAME,))
            (root / OTHER).write_bytes(b"{}\n")
            (root / OTHER).chmod(0o600)
            for names in ((NAME, OTHER), (NAME, NAME), (), [NAME], ("../" + NAME,)):
                with self.assertRaisesRegex(ValueError, "nothing released"):
                    self.module.release_sources(store, root, archive, transaction, names)
            self.assertTrue((root / NAME).is_file())
            self.assertTrue((root / OTHER).is_file())

    def test_release_retains_while_a_writer_holds_the_controllers_publication_lock(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "9" * 32
            store, root, archive = self.archived(temporary, transaction, names=(NAME,))
            with self.controller().receipt_publication_lock(store, SESSION):
                receipt = self.module.release_sources(store, root, archive, transaction, (NAME,))
            self.assertEqual(receipt["released"], [])
            self.assertIn("publication lock", receipt["retained"][0]["reason"])
            self.assertTrue((root / NAME).is_file())

    def test_release_from_a_shard_retains_while_the_controllers_publication_lock_is_held(self):
        # Review c42fa5b9 F1: observe() writes into <store>/observations/<session>/
        # under <store>/<session>.observation.lock. Handed the shard, release
        # locked a stray file it created in the shard, which no writer takes,
        # and unlinked the original while the controller held the real lock.
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "9" * 31 + "1"
            store, root, archive = self.archived(temporary, transaction, names=(NAME,), shard=True)
            self.assertEqual(root, store / "observations" / SESSION)
            with self.controller().receipt_publication_lock(store, SESSION):
                receipt = self.module.release_sources(store, root, archive, transaction, (NAME,))
            self.assertEqual(receipt["released"], [])
            self.assertIn("publication lock", receipt["retained"][0]["reason"])
            self.assertTrue((root / NAME).is_file())
            self.assertEqual(sorted(p.name for p in root.iterdir()), [NAME],
                             "release creates no lock file of its own in the shard")
            # Once the writer lets go, the same call releases from the shard.
            again = self.module.release_sources(store, root, archive, transaction, (NAME,))
            self.assertEqual(again["released"], [NAME])
            self.assertFalse((root / NAME).exists())

    def test_release_refuses_whole_a_root_that_is_not_the_store_or_the_names_shard(self):
        # The lock is right only if `store` is the controller's store and the
        # originals sit in it or in their own session's shard; any other
        # pairing would lock a file no writer takes, so it releases nothing.
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "9" * 31 + "2"
            store, root, archive = self.archived(temporary, transaction, names=(NAME,), shard=True)
            controller = self.controller()
            neighbour = controller.observation_shard(store, ELSEWHERE.split(".observation-")[0])
            unrelated = Path(temporary) / "unrelated"
            unrelated.mkdir(mode=0o700)
            pairs = {"the shard named as its own store": (root, root),
                     "the shards directory named as the store": (store / "observations", root),
                     "the shards directory named as the root": (store, store / "observations"),
                     "another session's shard": (store, neighbour),
                     "a store the shard is not inside": (unrelated, root)}
            for case, (claimed_store, claimed_root) in pairs.items():
                with self.subTest(case=case):
                    with self.assertRaisesRegex(ValueError, "store.*nothing released"):
                        self.module.release_sources(claimed_store, claimed_root, archive,
                                                    transaction, (NAME,))
                    self.assertTrue((root / NAME).is_file())
            self.assertEqual(sorted(p.name for p in root.iterdir()), [NAME])
            self.assertEqual([p.name for p in unrelated.iterdir()], [])
            self.assertEqual([p.name for p in neighbour.iterdir()], [])

    def test_a_shard_release_refuses_names_of_another_session(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "9" * 31 + "3"
            store, root, archive = self.archived(temporary, transaction, names=(NAME, ELSEWHERE),
                                                 shard=True)
            with self.assertRaisesRegex(ValueError, "store.*nothing released"):
                self.module.release_sources(store, root, archive, transaction, (NAME, ELSEWHERE))
            self.assertTrue((root / NAME).is_file())
            self.assertTrue((root / ELSEWHERE).is_file())

    def test_a_failed_store_sync_names_every_released_retained_and_absent_name(self):
        # Review c42fa5b9 F2: the error named only what was released; the
        # caller lost why each other name stayed.
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "9" * 31 + "4"
            store, root, archive = self.archived(temporary, transaction, names=(NAME, OTHER, THIRD))
            with open(root / OTHER, "r+b") as stream:
                stream.write(b"[")
            (root / THIRD).unlink()
            real = os.fsync
            directory = root.stat()

            def failing(fd):
                if os.path.samestat(os.fstat(fd), directory):
                    raise OSError(5, "planted store directory sync failure")
                return real(fd)

            with patch.object(self.module.os, "fsync", side_effect=failing):
                with self.assertRaises(ValueError) as refused:
                    self.module.release_sources(store, root, archive, transaction, (NAME, OTHER, THIRD))
            receipt = refused.exception.receipt
            self.assertEqual(receipt["released"], [NAME])
            self.assertEqual([row["name"] for row in receipt["retained"]], [OTHER])
            self.assertEqual(receipt["absent"], [THIRD])
            for said in (NAME, OTHER, THIRD, "differs from its archived witness",
                         "planted store directory sync failure"):
                self.assertIn(said, str(refused.exception))
            self.assertFalse((root / NAME).exists())
            self.assertTrue((root / OTHER).is_file())

    def test_release_names_an_already_absent_original_without_claiming_it(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "a" * 31 + "1"
            store, root, archive = self.archived(temporary, transaction)
            first = self.module.release_sources(store, root, archive, transaction, (NAME,))
            again = self.module.release_sources(store, root, archive, transaction, (NAME, OTHER))
            self.assertEqual(first["released"], [NAME])
            self.assertEqual(again["released"], [OTHER])
            self.assertEqual(again["absent"], [NAME])

    def test_release_retains_a_symlink_or_replaced_original(self):
        with tempfile.TemporaryDirectory(prefix="boss-observation-release-") as temporary:
            transaction = "b" * 31 + "1"
            store, root, archive = self.archived(temporary, transaction)
            saved = (root / NAME).read_bytes()
            (root / NAME).unlink()
            (root / NAME).write_bytes(saved)
            (root / NAME).chmod(0o600)
            target = Path(temporary) / "elsewhere"
            target.write_bytes((root / OTHER).read_bytes())
            (root / OTHER).unlink()
            (root / OTHER).symlink_to(target)
            receipt = self.module.release_sources(store, root, archive, transaction, (NAME, OTHER))
            self.assertEqual(receipt["released"], [])
            self.assertEqual(len(receipt["retained"]), 2)
            self.assertTrue((root / NAME).is_file())
            self.assertTrue((root / OTHER).is_symlink())
            self.assertTrue(target.is_file())


def _outcome_fixtures():
    """The adapter's own evidence fixture, so the plan reads through the real joins."""
    spec = importlib.util.spec_from_file_location(
        "worker_outcome_fixtures", Path(__file__).with_name("worker-observation-outcome_test.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class PlanSession(unittest.TestCase):
    """The roll-up's dry run (bb3b00c6): one session shard, names only, no act."""

    OLD = 1000
    NOW = OLD + 8 * 86400

    def setUp(self):
        spec = importlib.util.spec_from_file_location(
            "retention_plan", Path(__file__).with_name("worker-observation-retention.py"))
        self.module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.module)
        self.fixtures = _outcome_fixtures()
        self.evidence = self.fixtures.Evidence()
        self.temporary = tempfile.TemporaryDirectory(prefix="boss-observation-plan-")
        self.addCleanup(self.temporary.cleanup)
        self.store = Path(self.temporary.name) / "workers"
        self.store.mkdir(mode=0o700)
        self.shard = self.store / "observations" / SESSION
        self.shard.parent.mkdir(mode=0o700)
        self.shard.mkdir(mode=0o700)
        self.owner(dict(run=self.fixtures.RUN, session=SESSION, local_root="/work/wt/x"))
        for position, name in enumerate((NAME, OTHER, THIRD), 1):
            self.receipt(name, position)

    def owner(self, record):
        path = self.store / (SESSION + ".run-owner.json")
        path.write_text(json.dumps(record))
        path.chmod(0o600)

    def receipt(self, name, position, **order):
        stamp = dict(schema=1, job_uid="job-uid", boot_id="boot", time_namespace="time:[1]",
                     monotonic_ns=position) | order
        path = self.shard / name
        path.write_text(json.dumps({"argv": ["get", "pod"], "publication_order": stamp}))
        path.chmod(0o600)
        os.utime(path, (self.OLD, self.OLD))

    def plan(self):
        return self.module.plan_session(self.store, SESSION, self.evidence.read,
                                        self.fixtures.CONTROL, self.NOW)

    def tree(self):
        return {path.relative_to(self.store): (path.read_bytes() if path.is_file() else None,
                                               path.lstat().st_mtime_ns, path.lstat().st_ino)
                for path in sorted(self.store.rglob("*"))}

    def test_plan_selects_old_nonlatest_successful_receipts_and_changes_nothing(self):
        before = self.tree()
        plan = self.plan()
        self.assertEqual(self.tree(), before)
        self.assertEqual(json.loads(json.dumps(plan)), plan)
        self.assertEqual(plan["action"], "none")
        self.assertEqual(plan["outcome"], "successful")
        self.assertTrue(plan["ordering_complete"])
        self.assertEqual(plan["eligible"], [NAME, OTHER])
        self.assertEqual(plan["eligible_total"], 2)
        self.assertEqual(plan["retained"], {"retain:latest-or-unknown-order": 1})
        self.assertEqual(plan["entries"], 3)

    def test_plan_retains_every_receipt_of_a_session_without_its_owner_record(self):
        (self.store / (SESSION + ".run-owner.json")).unlink()
        plan = self.plan()
        self.assertEqual(plan["outcome"], "unknown")
        self.assertEqual(plan["eligible"], [])
        self.assertEqual(plan["retained"], {"retain:incomplete-evidence": 3})

    def test_plan_retains_every_receipt_of_a_failed_or_disputed_run(self):
        self.evidence.gates[self.fixtures.RUN][0]["metadata"]["outcome"] = "failed"
        plan = self.plan()
        self.assertEqual(plan["outcome"], "failed")
        self.assertEqual(plan["eligible"], [])
        self.assertEqual(plan["retained"], {"retain:build-outcome": 3})
        self.evidence = self.fixtures.Evidence()
        self.evidence.disputes = [self.fixtures.job(self.fixtures.INCIDENT, "incident", "open",
                                                    note=self.fixtures.CAR)]
        plan = self.plan()
        self.assertIs(plan["disputed"], True)
        self.assertEqual(plan["eligible"], [])
        self.assertEqual(plan["retained"], {"retain:dispute": 3})

    def test_plan_retains_the_whole_session_when_no_latest_can_be_named(self):
        cases = {
            "a receipt without its order": lambda: self.receipt(THIRD, 3, schema=None),
            "another clock domain": lambda: self.receipt(THIRD, 3, boot_id="other-boot"),
            "an order that is not an integer": lambda: self.receipt(THIRD, 3, monotonic_ns="3"),
            "a write in flight": lambda: (self.shard / ".record-0123").write_text("{}"),
            "an unreadable receipt": lambda: (self.shard / THIRD).chmod(0o644),
            "a receipt that is not JSON": lambda: (self.shard / THIRD).write_text("{"),
        }
        for case, damage in cases.items():
            with self.subTest(case=case):
                self.setUp()
                damage()
                plan = self.plan()
                self.assertFalse(plan["ordering_complete"])
                self.assertEqual(plan["eligible"], [])
                self.assertEqual(plan["retained"], {"retain:incomplete-evidence": 3})

    def test_plan_keeps_young_receipts_and_bounds_its_batch_oldest_first(self):
        os.utime(self.shard / NAME, (self.NOW - 86400, self.NOW - 86400))
        plan = self.plan()
        self.assertEqual(plan["eligible"], [OTHER])
        self.assertEqual(plan["retained"], {"retain:age": 1, "retain:latest-or-unknown-order": 1})
        names = ["%s.observation-%032x.json" % (SESSION, index) for index in range(70)]
        for index, name in enumerate(reversed(names)):
            self.receipt(name, 10 + index)
        plan = self.plan()
        self.assertEqual(len(plan["eligible"]), self.module.MAX_FILES)
        self.assertEqual(plan["eligible_total"], 71)
        # THIRD is no longer the latest once newer receipts arrive; names[0] is.
        self.assertEqual(plan["eligible"][:3], [OTHER, THIRD, names[-1]])
        self.assertEqual(plan["retained"], {"retain:age": 1, "retain:latest-or-unknown-order": 1})

    def test_plan_refuses_a_shard_past_its_scan_bound_or_not_the_controllers(self):
        with patch.object(self.module, "MAX_SCAN", 2):
            with self.assertRaisesRegex(ValueError, "more than 2 entries"):
                self.plan()
        self.shard.chmod(0o750)
        with self.assertRaisesRegex(ValueError, "private controller directory"):
            self.plan()
        self.shard.chmod(0o700)
        target = Path(self.temporary.name) / "elsewhere"
        self.shard.rename(target)
        self.shard.symlink_to(target)
        with self.assertRaises(ValueError):
            self.plan()
        with self.assertRaisesRegex(ValueError, "shard directory"):
            self.module.plan_session(self.store / "observations", SESSION, self.evidence.read,
                                     self.fixtures.CONTROL, self.NOW)
        with self.assertRaisesRegex(ValueError, "session"):
            self.module.plan_session(self.store, "not-a-session", self.evidence.read,
                                     self.fixtures.CONTROL, self.NOW)



class RollUpSession(unittest.TestCase):
    """The pass that acts on one session's plan (bb3b00c6 car 3), on fixtures only."""

    OLD, NOW = PlanSession.OLD, PlanSession.NOW
    owner, receipt, plan, tree = (PlanSession.owner, PlanSession.receipt,
                                  PlanSession.plan, PlanSession.tree)
    controller = Retention.controller

    def setUp(self):
        PlanSession.setUp(self)
        self.archive = Path(self.temporary.name) / "archives"
        self.archive.mkdir(mode=0o700)

    def roll_up(self, read=None):
        return self.module.roll_up_session(self.store, SESSION, self.archive,
                                           read or self.evidence.read,
                                           self.fixtures.CONTROL, self.NOW)

    def standing(self):
        return sorted(path.name for path in self.shard.iterdir())

    def after_copy(self, act):
        """Run `act` once, when the archive pair is published and nothing is released."""
        real = self.module.archive_copy

        def copied(*args):
            answer = real(*args)
            act()
            return answer

        return patch.object(self.module, "archive_copy", copied)

    def dispute(self):
        self.evidence.disputes = [self.fixtures.job(self.fixtures.INCIDENT, "incident", "open",
                                                    note=self.fixtures.CAR)]

    def test_a_pass_archives_then_releases_the_plan_and_touches_no_other_record(self):
        # 36efe424 A3: run_sessions() reads the run's worker intent, claim and
        # record files, and every archived read needs them where they stand.
        run = self.fixtures.RUN
        keep = [SESSION + ".run-owner.json", SESSION + ".binding.json", "run-worker-%s.json" % run,
                "run-worker-%s.intent.json" % run, SESSION + ".exec-" + "e" * 32 + ".json", NAME]
        for name in keep[1:]:
            (self.store / name).write_text('{"kept": "%s"}' % name)
            (self.store / name).chmod(0o600)
        original = {name: (self.shard / name).read_bytes() for name in (NAME, OTHER)}
        before = self.tree()
        receipt = self.roll_up()
        self.assertEqual(json.loads(json.dumps(receipt)), receipt)
        self.assertEqual(receipt["action"], "released")
        self.assertEqual(receipt["released"], [NAME, OTHER])
        self.assertEqual((receipt["retained"], receipt["absent"], receipt["interrupted"]), ([], [], []))
        self.assertEqual(self.standing(), [THIRD], "the latest stays at its literal path")
        after = self.tree()
        for path, facts in before.items():
            if path.parent != self.shard.relative_to(self.store) and path.suffix == ".json":
                self.assertEqual(after[path], facts, path)
        for side in ("disk_before", "disk_after"):
            self.assertEqual(sorted(receipt[side]), ["bytes_free", "inodes_free"])
        self.assertEqual(self.module.reconcile(self.archive, receipt["transaction"])["state"], "complete")
        reader = Path(self.temporary.name) / "reader"
        reader.mkdir(mode=0o700)
        for name, raw in original.items():
            self.assertEqual(self.module.restore_member(
                self.archive, receipt["transaction"], reader, name).read_bytes(), raw)

    def test_unknown_open_failed_disputed_and_unreadable_sessions_copy_and_release_nothing(self):
        run, control = self.fixtures.RUN, self.fixtures.CONTROL
        cases = {
            "no owner record": lambda: (self.store / (SESSION + ".run-owner.json")).unlink(),
            "an unreadable owner record": lambda: (self.store / (SESSION + ".run-owner.json")).chmod(0o644),
            "an open run": lambda: self.evidence.runs[run].update(status="open"),
            "a run with no recorded outcome": lambda: self.evidence.runs[run]["metadata"].clear(),
            "a red gate": lambda: self.evidence.gates[run][0]["metadata"].update(outcome="failed"),
            "an unmerged car": lambda: self.evidence.cars[run][0].update(status="open"),
            "a disputed car": self.dispute,
            "a failed known-positive control":
                lambda: self.evidence.runs[control]["metadata"].update(outcome="died"),
            "an unreadable receipt": lambda: (self.shard / THIRD).chmod(0o644),
            "a write in flight": lambda: (self.shard / ".record-0123").write_text("{}"),
        }
        for case, arrange in cases.items():
            with self.subTest(case=case):
                self.setUp()
                arrange()
                before = self.standing()
                receipt = self.roll_up()
                self.assertEqual(receipt["action"], "none")
                self.assertEqual(receipt["released"], [])
                self.assertEqual(self.standing(), before)
                self.assertEqual(list(self.archive.iterdir()), [], "nothing is copied either")

    def test_a_denied_read_copies_and_releases_nothing(self):
        receipt = self.roll_up(read=lambda url: (403, {}))
        self.assertEqual(receipt["action"], "none")
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])
        self.assertEqual(list(self.archive.iterdir()), [])

    def test_a_dispute_opened_during_the_copy_keeps_every_original(self):
        # dd10cef9: build eligibility is judged again before any release.
        with self.after_copy(self.dispute):
            receipt = self.roll_up()
        self.assertEqual(receipt["action"], "copied")
        self.assertEqual(receipt["released"], [])
        self.assertEqual([row["name"] for row in receipt["retained"]], [NAME, OTHER])
        self.assertIn("disputed True", receipt["retained"][0]["reason"])
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])

    def test_a_writer_holding_the_publication_lock_keeps_every_original(self):
        with self.controller().receipt_publication_lock(self.store, SESSION):
            receipt = self.roll_up()
        self.assertEqual((receipt["action"], receipt["released"]), ("copied", []))
        self.assertIn("publication lock", receipt["retained"][0]["reason"])
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])
        # The copy stands, so the next pass resumes it instead of copying again.
        copies = sorted(path.name for path in self.archive.iterdir())
        again = self.roll_up()
        self.assertEqual(again["released"], [NAME, OTHER])
        self.assertEqual(again["transaction"], receipt["transaction"])
        self.assertEqual(sorted(path.name for path in self.archive.iterdir()), copies)

    def test_a_receipt_published_after_the_last_judgment_keeps_every_original(self):
        # The writer races the pass: it publishes between the second plan and
        # the release, from another clock domain, so no latest can be named.
        real = self.module.release_sources

        def raced(*args, **kwargs):
            self.receipt(ELSEWHERE.replace("fedcba9876543210", "0123456789abcdef"), 9, boot_id="other-boot")
            return real(*args, **kwargs)

        with patch.object(self.module, "release_sources", raced):
            receipt = self.roll_up()
        self.assertEqual((receipt["action"], receipt["released"]), ("copied", []))
        self.assertEqual([row["name"] for row in receipt["retained"]], [NAME, OTHER])
        self.assertIn("published after", receipt["retained"][0]["reason"])
        self.assertEqual(len(self.standing()), 4)

    def test_an_original_changed_during_the_copy_is_kept(self):
        def rewrite(first):
            """A writer racing the copy, its age put back so only the bytes tell."""
            with open(self.shard / OTHER, "r+b") as stream:
                stream.write(first)
            os.utime(self.shard / OTHER, (self.OLD, self.OLD))

        original = (self.shard / OTHER).read_bytes()
        still_valid = original.replace(b'"get"', b'"GET"')
        with self.after_copy(lambda: rewrite(still_valid)):
            receipt = self.roll_up()
        self.assertEqual(receipt["released"], [NAME])
        self.assertEqual([row["name"] for row in receipt["retained"]], [OTHER])
        self.assertIn("differs from its archived witness", receipt["retained"][0]["reason"])
        self.assertEqual(self.standing(), [OTHER, THIRD])
        # One that no longer parses leaves no latest to name, so all stay.
        self.setUp()
        with self.after_copy(lambda: rewrite(b" ")):
            receipt = self.roll_up()
        self.assertEqual(receipt["released"], [])
        self.assertIn("ordering complete False", receipt["retained"][0]["reason"])
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])

    def test_an_interrupted_copy_is_named_and_the_next_pass_finishes(self):
        with patch.object(self.module.os, "link", side_effect=OSError(5, "planted")):
            with self.assertRaisesRegex(ValueError, "planted"):
                self.roll_up()
        left = sorted(path.name for path in self.archive.iterdir())
        self.assertEqual(len(left), 2, "two unpublished partials stand")
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])
        receipt = self.roll_up()
        self.assertEqual(receipt["released"], [NAME, OTHER])
        [interrupted] = receipt["interrupted"]
        self.assertNotEqual(interrupted["transaction"], receipt["transaction"])
        self.assertTrue(all(interrupted["transaction"] in name for name in left))
        self.assertLessEqual(set(left), {path.name for path in self.archive.iterdir()},
                             "an earlier attempt's artifacts are never removed")

    def test_repeated_interruptions_and_a_damaged_copy_refuse_with_every_original(self):
        with patch.object(self.module.os, "link", side_effect=OSError(5, "planted")):
            for _ in range(self.module.MAX_ATTEMPTS):
                with self.assertRaisesRegex(ValueError, "planted"):
                    self.roll_up()
            with self.assertRaisesRegex(ValueError, "interrupted copies"):
                self.roll_up()
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])
        self.setUp()
        with self.controller().receipt_publication_lock(self.store, SESSION):
            copied = self.roll_up()
        with open(copied["archive"], "ab") as stream:
            stream.write(b"damage")
        with self.assertRaisesRegex(ValueError, copied["transaction"] + " is mismatch"):
            self.roll_up()
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])

    def killed_after_one_unlink(self):
        """A real pass in a child process that dies at its second unlink, no cleanup run."""
        real, calls = os.unlink, []

        def unlink(*args, **kwargs):
            if calls:
                os._exit(9)
            calls.append(args)
            return real(*args, **kwargs)

        child = os.fork()
        if child == 0:
            try:
                with patch.object(self.module.os, "unlink", unlink):
                    self.roll_up()
            finally:
                os._exit(1)
        self.assertEqual(os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]), 9)
        self.assertEqual(self.standing(), [OTHER, THIRD], "killed between the two unlinks")
        [manifest] = self.archive.glob("*.json")
        return manifest.name.removeprefix("observations-").removesuffix(".json")

    def copies(self):
        return {path.name: path.read_bytes() for path in self.archive.iterdir()}

    def test_a_failed_read_after_the_release_still_returns_the_receipt(self):
        # d3bd4dbf: the last df ran unguarded, so its failure lost the only
        # account of two originals already unlinked.
        real = os.statvfs

        def failing(path):
            if not (self.shard / NAME).exists():
                raise OSError(5, "planted statvfs failure")
            return real(path)

        with patch.object(self.module.os, "statvfs", failing):
            receipt = self.roll_up()
        self.assertEqual(json.loads(json.dumps(receipt)), receipt)
        self.assertEqual((receipt["action"], receipt["released"]), ("released", [NAME, OTHER]))
        self.assertIn(receipt["transaction"], receipt["archive"])
        self.assertEqual(self.module.reconcile(self.archive, receipt["transaction"])["state"], "complete")
        self.assertEqual(sorted(receipt["disk_before"]), ["bytes_free", "inodes_free"])
        self.assertEqual(list(receipt["disk_after"]), ["unread"], "an unread disk is said, not guessed")
        self.assertIn("planted statvfs failure", receipt["disk_after"]["unread"])

    def test_a_pass_killed_between_unlinks_resumes_its_own_transaction(self):
        original = {name: (self.shard / name).read_bytes() for name in (NAME, OTHER)}
        transaction = self.killed_after_one_unlink()
        copies = self.copies()
        receipt = self.roll_up()
        self.assertEqual(receipt["transaction"], transaction)
        self.assertEqual(self.copies(), copies, "nothing is copied a second time")
        self.assertEqual((receipt["action"], receipt["released"]), ("released", [OTHER]))
        self.assertEqual(receipt["absent"], [NAME], "what the killed pass had unlinked is named")
        self.assertEqual(self.standing(), [THIRD])
        reader = Path(self.temporary.name) / "reader"
        reader.mkdir(mode=0o700)
        for name, raw in original.items():
            self.assertEqual(self.module.restore_member(
                self.archive, transaction, reader, name).read_bytes(), raw)

    def test_a_resumed_pass_still_names_the_interrupted_copy_before_it(self):
        with patch.object(self.module.os, "link", side_effect=OSError(5, "planted")):
            with self.assertRaisesRegex(ValueError, "planted"):
                self.roll_up()
        left = {path.name for path in self.archive.iterdir()}
        transaction = self.killed_after_one_unlink()
        receipt = self.roll_up()
        self.assertEqual((receipt["transaction"], receipt["released"]), (transaction, [OTHER]))
        [interrupted] = receipt["interrupted"]
        self.assertTrue(all(interrupted["transaction"] in name for name in left))

    def test_a_resumed_pass_leaves_what_its_transaction_does_not_hold(self):
        transaction = self.killed_after_one_unlink()
        fourth = SESSION + ".observation-" + "d" * 32 + ".json"
        self.receipt(fourth, 4)
        receipt = self.roll_up()
        self.assertEqual((receipt["transaction"], receipt["released"]), (transaction, [OTHER]))
        [kept] = receipt["retained"]
        self.assertEqual(kept["name"], THIRD)
        self.assertIn("a later pass", kept["reason"])
        self.assertEqual(self.standing(), [THIRD, fourth])
        later = self.roll_up()
        self.assertNotEqual(later["transaction"], transaction)
        self.assertEqual((later["released"], later["absent"]), ([THIRD], []))
        self.assertEqual(self.standing(), [fourth])

    def test_a_remainder_that_changed_after_the_kill_refuses(self):
        self.killed_after_one_unlink()
        raw = (self.shard / OTHER).read_bytes()
        (self.shard / OTHER).write_bytes(raw.replace(b'"get"', b'"GET"'))
        os.utime(self.shard / OTHER, (self.OLD, self.OLD))
        copies = self.copies()
        with self.assertRaisesRegex(ValueError, "other bytes.*every original stays"):
            self.roll_up()
        self.assertEqual(self.standing(), [OTHER, THIRD])
        self.assertEqual(self.copies(), copies)

    def test_the_same_bytes_under_another_identity_are_copied_again_then_released(self):
        # A volume restored or renumbered after the kill: the archived witness
        # can release nothing, and the same bytes are no damage.
        transaction = self.killed_after_one_unlink()
        raw = (self.shard / OTHER).read_bytes()
        (self.shard / "moved").write_bytes(raw)
        (self.shard / "moved").chmod(0o600)
        os.utime(self.shard / "moved", (self.OLD, self.OLD))
        (self.shard / "moved").replace(self.shard / OTHER)
        receipt = self.roll_up()
        self.assertNotEqual(receipt["transaction"], transaction)
        self.assertEqual((receipt["released"], receipt["absent"]), ([OTHER], []))
        self.assertEqual(self.module.reconcile(self.archive, receipt["transaction"])["state"], "complete")

    def test_a_remainder_whose_archive_is_damaged_refuses_for_its_session_alone(self):
        def append(suffix):
            [path] = self.archive.glob("*" + suffix)
            with open(path, "ab") as stream:
                stream.write(b"damage")

        for suffix, said in ((".tar.gz", " is mismatch"), (".json", " has no readable manifest")):
            with self.subTest(damaged=suffix):
                self.setUp()
                transaction = self.killed_after_one_unlink()
                append(suffix)
                copies = self.copies()
                with self.assertRaisesRegex(ValueError, transaction + said + ".*every original stays"):
                    self.roll_up()
                self.assertEqual(self.standing(), [OTHER, THIRD])
                self.assertEqual(self.copies(), copies)
        self.setUp()
        elsewhere = ELSEWHERE.split(".observation-")[0].removeprefix("dev-build-")
        (self.archive / ("observations-" + elsewhere + "0" * 16 + ".json")).write_text("damage")
        self.assertEqual(self.roll_up()["released"], [NAME, OTHER])

    def test_the_pass_creates_two_lock_files_in_the_store_and_says_so(self):
        before = set(self.tree())
        self.roll_up()
        locks = {self.module.ROLL_UP_LOCK, SESSION + ".observation.lock"}
        self.assertEqual({str(path) for path in set(self.tree()) - before}, locks)
        said = " ".join(self.module.roll_up_session.__doc__.split())
        for lock in (self.module.ROLL_UP_LOCK, "<session>.observation.lock"):
            self.assertIn(lock, said)

    def test_a_failure_after_the_copy_names_the_standing_transaction(self):
        with self.after_copy(lambda: self.shard.chmod(0o750)):
            with self.assertRaisesRegex(ValueError, "transaction [0-9a-f]{32} stands.*no original was released"):
                self.roll_up()
        self.shard.chmod(0o700)
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])

    def test_two_passes_never_run_at_once(self):
        lock = self.store / self.module.ROLL_UP_LOCK
        with self.controller().controller_lock(lock):
            with self.assertRaisesRegex(ValueError, "another roll-up"):
                self.roll_up()
        self.assertEqual(self.standing(), [NAME, OTHER, THIRD])
        self.assertEqual(list(self.archive.iterdir()), [])

    def test_the_publication_lock_is_taken_last_and_no_writer_or_job_read_runs_inside_it(self):
        # f0604f60: a live exec of the session waits on this lock with its
        # signals blocked, and one process cannot take it twice.
        controller, held, taken = self.controller(), [], []
        real = controller.receipt_publication_lock

        @contextlib.contextmanager
        def watched(*args, **kwargs):
            with real(*args, **kwargs):
                held.append(args)
                taken.append(args)
                try:
                    yield
                finally:
                    held.pop()

        def outside(call):
            def checked(*args, **kwargs):
                self.assertEqual(held, [], "called inside the publication lock")
                return call(*args, **kwargs)
            return checked

        controller.receipt_publication_lock = watched
        for writer in ("save_record", "exec_recorder", "observe"):
            setattr(controller, writer, outside(getattr(controller, writer)))
        with patch.object(self.module, "_controller", lambda: controller), \
                patch.object(self.module, "archive_copy", outside(self.module.archive_copy)), \
                patch.object(self.module, "plan_session", outside(self.module.plan_session)):
            receipt = self.roll_up(read=outside(self.evidence.read))
        self.assertEqual(receipt["released"], [NAME, OTHER])
        self.assertEqual(len(taken), 2, "held once per original, never across the batch")
        with real(self.store, SESSION):
            with self.assertRaises(BlockingIOError):
                with real(self.store, SESSION, wait=False):
                    self.fail("one process took the publication lock twice")
        for said in ("cannot be taken twice", "call no writer"):
            self.assertIn(said, " ".join(real.__doc__.split()))

    def test_the_plan_bounds_its_batch_by_the_copys_own_byte_limit(self):
        # 8641fb4b F1: 66 receipts of 1.2 MiB made a 64-name batch that
        # archive_copy refused, so a pass acting on the plan would stall.
        size = (self.shard / NAME).stat().st_size
        with patch.object(self.module, "MAX_BYTES", size + 1):
            plan = self.plan()
            self.assertEqual((plan["eligible"], plan["eligible_total"]), ([NAME], 2))
            self.assertEqual(self.roll_up()["released"], [NAME])
            self.assertEqual(self.roll_up()["released"], [OTHER])
        self.assertEqual(self.standing(), [THIRD])

    def test_the_plan_keeps_each_receipts_stamp_and_not_its_body(self):
        # 8641fb4b F2: the sidecar that would run this has a 256Mi limit.
        seen = []
        real = self.module._publication_order
        with patch.object(self.module, "_publication_order",
                          lambda records: seen.append(records) or real(records)):
            self.plan()
        self.assertNotIn("argv", json.dumps(seen))

    def test_the_pass_is_unpublished_and_nothing_calls_it(self):
        # No caller, CLI or schedule until a separately authorized run.
        here = Path(__file__).resolve()
        infra = here.parents[1]
        self.assertNotIn("worker-observation-retention", (here.parent / "control-files.txt").read_text())
        callers = []
        for folder, _, names in os.walk(infra):
            for name in names:
                path = Path(folder) / name
                if path.suffix in (".py", ".sh", ".toml", ".yaml", ".txt", "") and path.is_file():
                    if b"roll_up_session" in path.read_bytes():
                        callers.append(path.name)
        self.assertEqual(sorted(callers), ["worker-observation-retention.py", here.name])
        source = (here.parent / "worker-observation-retention.py").read_text()
        self.assertNotIn("__main__", source)
        self.assertNotIn("/work/home/.config/boss/workers", source)


if __name__ == "__main__":
    unittest.main()
