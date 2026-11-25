"""Inert retention policy and archive-copy fixtures; never a live store."""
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


if __name__ == "__main__":
    unittest.main()
