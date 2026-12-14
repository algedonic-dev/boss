"""The receipt archive keeps a run's exact controller originals (backlog 25022367).

Every fixture below is written by dev-build.py's own recorder
(exec_recorder + observed_exec), so a record here has the shape the
controller publishes; a test that needs a damaged one damages that real
record, the way a crash, a disk or a hand edit would. Nothing here reads
a live controller store.
"""
import base64
import contextlib
import datetime
import errno
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import signal
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock


def load(name, file):
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(file))
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


class ReceiptArchive(unittest.TestCase):
    RUN = "4f784b45-3db0-4a15-b150-29e117e0b1ca"
    SESSION = "dev-build-1234567890abcdef"

    @classmethod
    def setUpClass(cls):
        cls.mod = load("dev_build_archive", "dev-build.py")
        cls.archive_mod = load("receipt_archive", "receipt-archive.py")

    def store(self):
        """A controller store whose run intent names SESSION, as dev-build's
        own receipt tests build it."""
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        root.chmod(0o700)
        self.mod.save_record(self.mod.run_worker_path(root, self.RUN, "intent.json"),
                             {"schema": 1, "run": self.RUN, "session": self.SESSION,
                              "local_root": "/work/tree", "source_head": "a" * 40})
        return root

    def out_dir(self):
        out = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, out)
        return out

    def session(self, job_uid="job-uid"):
        return self.mod.Session(self.SESSION, job_uid, "pod-name", "pod-uid", "container-id", "a" * 40)

    def exec_in(self, root, stdout=b"", stderr=b"", code=0, typed=("/usr/bin/true",)):
        """One real exec record pair; returns its exec id."""
        record = self.mod.exec_recorder(root, self.SESSION, run=self.RUN, head="b" * 40, admitted_head="a" * 40,
                                        caller_argv=list(typed))
        before = set(p.name for p in root.iterdir())
        self.mod.observed_exec(self.session(), list(typed), b"",
                               lambda argv, stdin: subprocess.CompletedProcess(argv, code, stdout, stderr),
                               lambda _: None, record)
        [started] = [n for n in set(p.name for p in root.iterdir()) - before if n.endswith(".started.json")]
        return started.split(".exec-")[1].removesuffix(".started.json")

    def started_only(self, root):
        """What a controller killed mid-command leaves: a started record and
        no terminal (design 141be047 D1)."""
        record = self.mod.exec_recorder(root, self.SESSION, run=self.RUN, head="b" * 40, admitted_head="a" * 40,
                                        caller_argv=["/usr/bin/sleep", "600"])
        exec_id = "f" * 32
        record({"id": exec_id, "session": dataclass_dict(self.session()), "argv": ["/usr/bin/sleep", "600"],
                "completion": "started", "controller": self.mod.controller_identity(),
                "started_at": self.mod.utc_now()})
        return exec_id

    def path(self, root, exec_id, started=False):
        return root / ("%s.exec-%s%s" % (self.SESSION, exec_id, ".started.json" if started else ".json"))

    def replace(self, path, raw):
        """Damage a published record in place, keeping its owner and mode."""
        path.unlink()
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "wb") as stream:
            stream.write(raw)

    def edit(self, path, change):
        record = json.loads(path.read_bytes())
        change(record)
        self.replace(path, json.dumps(record, indent=2).encode() + b"\n")

    def cli(self, root, *argv):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                code = self.mod.main(["receipt", "--run", self.RUN, *argv], root=root)
            except (ValueError, RuntimeError, OSError) as error:
                print("REFUSED " + str(error), file=sys.stderr)
                code = 75
        return code, out.getvalue(), err.getvalue()

    def receipts(self, root):
        return lambda: self.mod.exec_receipts(root, self.RUN)

    def members(self, artifact):
        with tarfile.open(artifact, "r:gz") as tar:
            return {m.name: tar.extractfile(m).read() for m in tar.getmembers()}

    def manifest(self, artifact):
        return json.loads(self.members(artifact)["MANIFEST.json"])

    def assertNothingLeft(self, out):
        self.assertEqual(sorted(p.name for p in out.iterdir()), [], "no artifact and no temporary may remain")

    def roll_up_fixture(self):
        root = self.store()
        self.mod.save_record(root / (self.SESSION + ".run-owner.json"),
                             {"run": self.RUN, "session": self.SESSION,
                              "local_root": "/work/tree"})
        packet = {"id": self.RUN, "kind": "agent-run", "partition": "real", "status": "closed",
                  "metadata": {"closed_at": "2026-11-30T00:00:00Z", "outcome": "refused"}}
        return root, packet

    def roll_up_plan(self, root, packet, now="2026-12-07T00:00:00Z", status=200):
        def read(path):
            self.assertEqual(path, "/api/jobs/" + self.RUN)
            return status, packet
        return self.mod.plan_exec_roll_up(root, self.RUN, read, datetime.datetime.fromisoformat(now))

    def test_roll_up_plans_exact_files_at_seven_days_even_for_refused_run(self):
        root, packet = self.roll_up_fixture()
        exec_id = self.exec_in(root, stdout=b"original output", code=2)
        files = {path.name: path.read_bytes() for path in root.iterdir() if ".exec-" in path.name}
        before = {path.name for path in root.iterdir()}
        plan = self.roll_up_plan(root, packet)
        self.assertEqual(plan["closed_at"], packet["metadata"]["closed_at"])
        self.assertEqual(plan["archive"], str(root / "archive" / "2026-11" / (self.RUN + ".tar.gz")))
        self.assertEqual(plan["source_bytes"], sum(map(len, files.values())))
        self.assertEqual({Path(entry["path"]).name: entry["sha256"] for entry in plan["members"]},
                         {name: hashlib.sha256(raw).hexdigest() for name, raw in files.items()})
        self.assertEqual({path.name for path in root.iterdir()}, before)
        self.assertEqual(self.path(root, exec_id).read_bytes(), files[self.path(root, exec_id).name])

    def test_roll_up_requires_exact_controller_ownership(self):
        root, packet = self.roll_up_fixture()
        self.exec_in(root)
        path = root / (self.SESSION + ".run-owner.json")
        owner = json.loads(path.read_bytes())
        for field, replacement in (
            ("run", "7bfdc63f-47ee-45be-bfec-a37d3d04a8c3"),
            ("session", "dev-build-fedcba0987654321"),
            ("local_root", "/work/other-tree"),
            ("schema", 1),
        ):
            with self.subTest(field=field):
                self.replace(path, json.dumps({**owner, field: replacement}).encode())
                with self.assertRaisesRegex(ValueError, "owner record does not bind"):
                    self.roll_up_plan(root, packet)

    def test_roll_up_names_the_missing_controller_owner_record(self):
        _, packet = self.roll_up_fixture()
        root = self.store()
        with self.assertRaisesRegex(ValueError, "cannot read controller owner record.*run-owner.json"):
            self.roll_up_plan(root, packet)

    def test_roll_up_refuses_before_using_receipts_without_an_aged_real_run(self):
        root, packet = self.roll_up_fixture()
        invalid = (
            ({**packet, "status": "open"}, 200, "closed"),
            ({**packet, "id": "other"}, 200, "packet"),
            ({**packet, "partition": "simulated"}, 200, "packet"),
            ({**packet, "metadata": {"closed_at": "2026-11-30"}}, 200, "closed_at"),
            ({**packet, "metadata": {"closed_at": "2026-11-30T00:00:00.000000001Z"}}, 200, "seven days"),
            (packet, 403, "HTTP 403"),
        )
        with mock.patch.object(self.mod, "run_sessions", side_effect=AssertionError("read receipts too early")):
            for body, status, reason in invalid:
                with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                    self.roll_up_plan(root, body, status=status)

    def test_roll_up_never_selects_a_partial_run_or_collects_beyond_its_bound(self):
        root, packet = self.roll_up_fixture()
        self.exec_in(root)
        self.started_only(root)
        with self.assertRaisesRegex(ValueError, "started and terminal"):
            self.roll_up_plan(root, packet)
        with mock.patch.object(self.archive_mod, "MAX_ROLL_UP_SOURCE_FILES", 2), \
                mock.patch.object(self.mod, "receipt_archive_module", return_value=self.archive_mod):
            with self.assertRaisesRegex(ValueError, "file bound"):
                self.roll_up_plan(root, packet)
        self.assertFalse((root / "archive").exists())

    def test_roll_up_refuses_when_restore_evidence_already_exists(self):
        root, packet = self.roll_up_fixture()
        exec_id = self.exec_in(root)
        artifact = self.store_archive(root)
        before = artifact.read_bytes()
        self.path(root, exec_id).unlink()
        with self.assertRaisesRegex(ValueError, "archive already exists"):
            self.roll_up_plan(root, packet)
        self.assertEqual(artifact.read_bytes(), before)

    # --- the exact valid round trip -------------------------------------

    def store_archive(self, root):
        shard = root / "archive" / "2026-12"
        shard.parent.mkdir(mode=0o700)
        shard.mkdir(mode=0o700)
        artifact = shard / (self.RUN + ".tar.gz")
        code, _, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 0, err)
        return artifact

    def test_receipt_summary_matches_when_verified_archive_members_replace_flat_files(self):
        root = self.store()
        exec_id = self.exec_in(root, stdout=b"\x00result\xff", stderr=b"warning", code=2)
        code, before, err = self.cli(root, "--head", "b" * 40)
        self.assertEqual(code, 0, err)
        self.store_archive(root)

        # The roll-up can be interrupted after removing only one of these
        # names. Both intermediate and final reads must preserve the row.
        for started in (False, True):
            self.path(root, exec_id, started).unlink()
            code, after, err = self.cli(root, "--head", "b" * 40)
            self.assertEqual(code, 0, err)
            self.assertEqual(json.loads(after), json.loads(before))

    def test_receipt_summary_refuses_an_unreadable_archive_instead_of_answering_empty(self):
        root = self.store()
        exec_id = self.exec_in(root)
        artifact = self.store_archive(root)
        artifact.write_bytes(artifact.read_bytes()[:24])
        self.path(root, exec_id).unlink()
        self.path(root, exec_id, True).unlink()

        code, output, err = self.cli(root)
        self.assertEqual(code, 75)
        self.assertEqual(output, "")
        self.assertIn("archive", err)

    def test_receipt_summary_refuses_a_month_shard_it_cannot_open(self):
        # The shard holds the only copy here, so reading its failure as
        # absence would answer an empty run.
        root = self.store()
        exec_id = self.exec_in(root)
        self.store_archive(root)
        self.path(root, exec_id).unlink()
        self.path(root, exec_id, True).unlink()
        real_open = os.open

        def failing_open(path, flags, *rest, **named):
            if path == "2026-12" and flags & os.O_DIRECTORY:
                raise OSError(errno.EIO, "injected: shard open failed", path)
            return real_open(path, flags, *rest, **named)

        with mock.patch.object(self.archive_mod.os, "open", failing_open):
            code, output, err = self.cli(root)
        self.assertEqual(code, 75)
        self.assertEqual(output, "")
        self.assertIn("REFUSED receipt archive lookup", err)

    def test_receipt_summary_refuses_two_archives_of_one_run(self):
        root = self.store()
        self.exec_in(root)
        artifact = self.store_archive(root)
        other = root / "archive" / "2026-11"
        other.mkdir(mode=0o700)
        shutil.copy2(artifact, other / artifact.name)

        code, output, err = self.cli(root)
        self.assertEqual(code, 75)
        self.assertEqual(output, "")
        self.assertIn("more than one archive", err)

    def test_receipt_summary_survives_a_release_between_its_listing_and_its_read(self):
        # The roll-up may publish the archive and release the originals after
        # this reader listed the flat names and found no archive. Its first
        # missing name looks once more instead of answering unproven.
        root = self.store()
        exec_id = self.exec_in(root, stdout=b"known original\n", code=2)
        code, before, err = self.cli(root)
        self.assertEqual(code, 0, err)
        real_load, released = self.mod.load_record, []

        def load(path, **named):
            if path == self.path(root, exec_id, True) and not released:
                released.append(path)
                self.store_archive(root)
                self.path(root, exec_id, True).unlink()
                self.path(root, exec_id).unlink()
            return real_load(path, **named)

        with mock.patch.object(self.mod, "load_record", load):
            code, after, err = self.cli(root)
        self.assertEqual(code, 0, err)
        self.assertEqual(len(released), 1)
        self.assertEqual(json.loads(after), json.loads(before))

    def test_receipt_summary_uses_the_literal_record_when_both_copies_stand(self):
        root = self.store()
        exec_id = self.exec_in(root, code=2)
        self.store_archive(root)
        self.edit(self.path(root, exec_id), lambda record: record.update(exit=17))
        self.path(root, exec_id, True).unlink()

        code, output, err = self.cli(root)
        self.assertEqual(code, 0, err)
        [row] = json.loads(output)["receipts"]
        self.assertEqual((row["state"], row["exit"]), ("observed", 17))

    def test_receipt_summary_rejects_changed_member_bytes_in_a_readable_archive(self):
        root = self.store()
        exec_id = self.exec_in(root, code=2)
        artifact = self.store_archive(root)
        entries = self.members(artifact)
        terminal = "records/" + self.path(root, exec_id).name
        record = json.loads(entries[terminal])
        record["exit"] = 17
        entries[terminal] = json.dumps(record).encode()
        with tarfile.open(artifact, "w:gz") as tar:
            for name, raw in entries.items():
                self.archive_mod.member(tar, name, raw)
        self.path(root, exec_id).unlink()
        self.path(root, exec_id, True).unlink()

        code, output, err = self.cli(root)
        self.assertEqual(code, 75)
        self.assertEqual(output, "")
        self.assertIn("disagrees with its manifest", err)

    def test_receipt_summary_refuses_an_archive_row_for_a_session_the_run_never_held(self):
        # 36efe424 A1: the archive verifies whole, but the store's run claims
        # no longer bind its session, so no row of it may answer for the run.
        # It is also why a roll-up leaves the files run_sessions() reads.
        root = self.store()
        exec_id = self.exec_in(root, code=2)
        self.store_archive(root)
        self.path(root, exec_id).unlink()
        self.path(root, exec_id, True).unlink()
        intent = self.mod.run_worker_path(root, self.RUN, "intent.json")
        self.edit(intent, lambda record: record.update(session="dev-build-fedcba0987654321"))

        code, output, err = self.cli(root)
        self.assertEqual(code, 75)
        self.assertEqual(output, "")
        self.assertIn("names an unbound session", err)

    def test_a_run_id_that_is_not_canonical_is_refused_and_the_help_says_so(self):
        # 36efe424 A2: an empty list here would read as a run with no receipts.
        root = self.store()
        self.exec_in(root)
        for run in (self.RUN.upper(), self.RUN.replace("-", ""), "not-a-run"):
            with self.subTest(run=run):
                code, output, err = self.cli(root, "--run", run)
                self.assertEqual(code, 75, err)
                self.assertEqual(output, "")
        out = io.StringIO()
        with contextlib.redirect_stdout(out), self.assertRaises(SystemExit):
            self.mod.parse_arguments(["receipt", "--help"])
        said = " ".join(out.getvalue().split())
        self.assertIn("exit 75 and no list", said)
        self.assertIn("not canonical", said)

    def test_a_valid_run_archives_exact_record_bytes_and_decoded_streams_and_round_trips(self):
        root = self.store()
        binary = bytes(range(256)) * 64 + b"\xff{not json"
        one = self.exec_in(root, stdout=binary, stderr=b"\x00warn\n" * 100, code=0)
        two = self.exec_in(root, stdout=b"test result: FAILED\n", stderr=b"", code=2, typed=("/bin/bash", "x"))
        out = self.out_dir()
        artifact = out / "originals.tar.gz"
        code, printed, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 0, err)
        answer = json.loads(printed)
        raw = artifact.read_bytes()
        self.assertEqual(answer["artifact"], str(artifact))
        self.assertEqual((answer["sha256"], answer["bytes"]), (hashlib.sha256(raw).hexdigest(), len(raw)))
        self.assertIs(answer["complete"], True)
        self.assertEqual(answer["unknown"], [])
        members = self.members(artifact)
        for exec_id in (one, two):
            for started in (True, False):
                path = self.path(root, exec_id, started)
                self.assertEqual(members["records/" + path.name], path.read_bytes(), "exact published bytes")
        stem = "streams/%s.exec-%s" % (self.SESSION, one)
        self.assertEqual(members[stem + ".stdout"], binary)
        self.assertEqual(members[stem + ".stderr"], b"\x00warn\n" * 100)
        self.assertEqual(members["streams/%s.exec-%s.stderr" % (self.SESSION, two)], b"", "an empty stream is known")
        manifest = json.loads(members["MANIFEST.json"])
        self.assertEqual(manifest["schema"], "dev-build-receipt-archive/1")
        self.assertEqual((manifest["run"], manifest["complete"], manifest["unknown"]), (self.RUN, True, []))
        self.assertEqual(len(manifest["rows"]), 2)
        for row in manifest["rows"]:
            self.assertEqual(row["job_uid"], "job-uid")
            self.assertEqual(row["session"], self.SESSION)
            for member in (row["started_record"], row["terminal_record"], row["stdout"], row["stderr"]):
                self.assertEqual(hashlib.sha256(members[member["member"]]).hexdigest(), member["sha256"])
                self.assertEqual(len(members[member["member"]]), member["bytes"])
        summary = json.loads(members["receipt.json"])
        self.assertEqual(summary["run"], self.RUN)
        self.assertEqual(len(summary["receipts"]), 2)
        # Deterministic: the same run archives to the same bytes.
        again = out / "again.tar.gz"
        self.assertEqual(self.cli(root, "--archive", str(again))[0], 0)
        self.assertEqual(again.read_bytes(), raw)

    # --- collision -------------------------------------------------------

    def test_an_existing_artifact_is_never_overwritten(self):
        root = self.store()
        self.exec_in(root, stdout=b"ok\n")
        out = self.out_dir()
        artifact = out / "originals.tar.gz"
        artifact.write_bytes(b"an earlier archive")
        code, printed, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 75)
        self.assertIn("exists", err)
        self.assertEqual(artifact.read_bytes(), b"an earlier archive")
        self.assertEqual(sorted(p.name for p in out.iterdir()), ["originals.tar.gz"])

    def test_an_artifact_that_appears_during_the_write_is_not_clobbered(self):
        root = self.store()
        self.exec_in(root, stdout=b"ok\n")
        out = self.out_dir()
        artifact = out / "originals.tar.gz"
        def racing_write(fd, data):
            if not artifact.exists():
                artifact.write_bytes(b"another writer")
            return os.write(fd, data)
        with self.assertRaises(ValueError) as refused:
            self.archive_mod.archive(root, self.RUN, artifact, self.receipts(root), write=racing_write)
        self.assertIn("exists", str(refused.exception))
        self.assertEqual(artifact.read_bytes(), b"another writer")
        self.assertEqual(sorted(p.name for p in out.iterdir()), ["originals.tar.gz"])

    # --- missing records -------------------------------------------------

    def test_a_missing_terminal_record_is_unknown_and_never_complete(self):
        root = self.store()
        self.exec_in(root, stdout=b"ok\n")
        lost = self.started_only(root)
        out = self.out_dir()
        artifact = out / "originals.tar.gz"
        code, printed, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 3, err)
        answer = json.loads(printed)
        self.assertIs(answer["complete"], False)
        manifest = self.manifest(artifact)
        self.assertIs(manifest["complete"], False)
        self.assertIn({"session": self.SESSION, "id": lost, "what": "terminal_record"},
                      [{k: u[k] for k in ("session", "id", "what")} for u in manifest["unknown"]])
        [row] = [r for r in manifest["rows"] if r["id"] == lost]
        self.assertIsNone(row["terminal_record"])
        self.assertEqual((row["stdout"], row["stderr"]), (None, None))
        members = self.members(artifact)
        started = self.path(root, lost, started=True)
        self.assertEqual(members["records/" + started.name], started.read_bytes())
        self.assertFalse(any(name.startswith("streams/%s.exec-%s" % (self.SESSION, lost)) for name in members))

    def test_a_missing_started_record_is_unknown(self):
        root = self.store()
        exec_id = self.exec_in(root, stdout=b"ok\n")
        self.path(root, exec_id, started=True).unlink()
        artifact = self.out_dir() / "originals.tar.gz"
        code, printed, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 3, err)
        manifest = self.manifest(artifact)
        self.assertIs(manifest["complete"], False)
        self.assertEqual([(u["id"], u["what"]) for u in manifest["unknown"]], [(exec_id, "started_record")])

    def test_no_receipts_is_refused_not_archived_as_complete(self):
        root = self.store()
        out = self.out_dir()
        code, printed, err = self.cli(root, "--archive", str(out / "originals.tar.gz"))
        self.assertEqual(code, 75)
        self.assertIn("no exec receipts", err)
        self.assertNothingLeft(out)

    # --- identity --------------------------------------------------------

    def test_a_record_naming_another_session_run_exec_or_uid_is_refused(self):
        cases = {
            "terminal job_uid": (False, lambda r: r["session"].update(job_uid="another-uid")),
            "started job_uid": (True, lambda r: r["session"].update(job_uid="another-uid")),
            "terminal session": (False, lambda r: r["session"].update(job="dev-build-fedcba0987654321")),
            "terminal run": (False, lambda r: r.update(run="11111111-1111-4111-8111-111111111111")),
            "terminal exec id": (False, lambda r: r.update(id="e" * 32)),
            "started run absent": (True, lambda r: r.pop("run")),
            "terminal uid absent": (False, lambda r: r["session"].pop("job_uid")),
        }
        for label, (started, change) in cases.items():
            with self.subTest(label):
                root = self.store()
                exec_id = self.exec_in(root, stdout=b"ok\n")
                self.edit(self.path(root, exec_id, started), change)
                out = self.out_dir()
                code, printed, err = self.cli(root, "--archive", str(out / "originals.tar.gz"))
                self.assertEqual(code, 75, label)
                self.assertIn(exec_id, err)
                self.assertNothingLeft(out)

    def test_two_execs_of_one_session_naming_different_uids_are_refused(self):
        root = self.store()
        self.exec_in(root, stdout=b"one\n")
        record = self.mod.exec_recorder(root, self.SESSION, run=self.RUN, head="b" * 40, admitted_head="a" * 40,
                                        caller_argv=["/usr/bin/true"])
        self.mod.observed_exec(self.session(job_uid="a-reused-name"), ["/usr/bin/true"], b"",
                               lambda argv, stdin: subprocess.CompletedProcess(argv, 0, b"", b""),
                               lambda _: None, record)
        out = self.out_dir()
        code, printed, err = self.cli(root, "--archive", str(out / "originals.tar.gz"))
        self.assertEqual(code, 75)
        self.assertIn("job_uid", err)
        self.assertNothingLeft(out)

    def test_a_row_pointing_outside_the_published_record_names_is_refused_unread(self):
        root = self.store()
        self.exec_in(root, stdout=b"ok\n")
        elsewhere = self.out_dir() / "secret"
        elsewhere.write_bytes(b"not a receipt")
        def forged():
            rows = self.mod.exec_receipts(root, self.RUN)
            return [{**rows[0], "terminal_record": str(elsewhere)}]
        out = self.out_dir()
        with self.assertRaises(ValueError) as refused:
            self.archive_mod.archive(root, self.RUN, out / "originals.tar.gz", forged)
        self.assertIn("published", str(refused.exception))
        self.assertNothingLeft(out)

    def test_a_summary_that_disagrees_with_its_record_is_refused(self):
        root = self.store()
        exec_id = self.exec_in(root, stdout=b"the record's own bytes\n")
        def misstated():
            [row] = self.mod.exec_receipts(root, self.RUN)
            return [{**row, "stdout_sha256": hashlib.sha256(b"what a summary claimed").hexdigest()}]
        out = self.out_dir()
        with self.assertRaises(ValueError) as refused:
            self.archive_mod.archive(root, self.RUN, out / "originals.tar.gz", misstated)
        self.assertIn("disagrees", str(refused.exception))
        self.assertIn(exec_id, str(refused.exception))
        self.assertNothingLeft(out)

    # --- short, corrupt, unknown records and streams ---------------------

    def test_short_corrupt_or_unknown_records_and_streams_are_kept_exactly_and_named_unknown(self):
        cases = {
            "short terminal": (False, lambda raw: raw[:len(raw) // 2], "terminal_record"),
            "corrupt started": (True, lambda raw: b"\x00\xff" + raw, "started_record"),
            "terminal not an object": (False, lambda raw: b"[1, 2, 3]\n", "terminal_record"),
            "unknown completion": (False, lambda raw: reshape(raw, lambda r: r.update(completion="bogus")),
                                   "terminal_record"),
            "started that is not started": (True, lambda raw: reshape(raw, lambda r: r.update(completion="observed")),
                                            "started_record"),
            "stdout does not decode": (False, lambda raw: reshape(raw, lambda r: r.update(stdout_base64="@@@=")),
                                       "stdout"),
            "stdout cut short": (False, lambda raw: reshape(raw, lambda r: r.update(stdout_base64=r["stdout_base64"][:-3])),
                                 "stdout"),
            "stderr absent": (False, lambda raw: reshape(raw, lambda r: r.pop("stderr_base64")), "stderr"),
        }
        for label, (started, damage, what) in cases.items():
            with self.subTest(label):
                root = self.store()
                exec_id = self.exec_in(root, stdout=b"0123456789" * 30, stderr=b"warn\n")
                path = self.path(root, exec_id, started)
                self.replace(path, damage(path.read_bytes()))
                artifact = self.out_dir() / "originals.tar.gz"
                code, printed, err = self.cli(root, "--archive", str(artifact))
                self.assertEqual(code, 3, label + ": " + err)
                manifest = self.manifest(artifact)
                self.assertIs(manifest["complete"], False, label)
                self.assertIn((exec_id, what), [(u["id"], u["what"]) for u in manifest["unknown"]], label)
                members = self.members(artifact)
                self.assertEqual(members["records/" + path.name], path.read_bytes(), label + ": exact bytes kept")
                if what in ("stdout", "stderr"):
                    self.assertNotIn("streams/%s.exec-%s.%s" % (self.SESSION, exec_id, what), members, label)

    # --- census ----------------------------------------------------------

    def test_a_census_that_changes_between_reads_is_refused(self):
        root = self.store()
        self.exec_in(root, stdout=b"ok\n")
        calls = []
        def growing():
            calls.append(1)
            if len(calls) == 2:
                self.exec_in(root, stdout=b"a command that finished mid-archive\n")
            return self.mod.exec_receipts(root, self.RUN)
        out = self.out_dir()
        with self.assertRaises(ValueError) as refused:
            self.archive_mod.archive(root, self.RUN, out / "originals.tar.gz", growing)
        self.assertIn("census changed", str(refused.exception))
        self.assertNothingLeft(out)

    def test_a_record_replaced_between_reads_is_refused(self):
        root = self.store()
        exec_id = self.exec_in(root, stdout=b"ok\n")
        terminal = self.path(root, exec_id)
        calls = []
        def rewritten():
            calls.append(1)
            if len(calls) == 2:
                self.replace(terminal, terminal.read_bytes())
            return self.mod.exec_receipts(root, self.RUN)
        out = self.out_dir()
        with self.assertRaises(ValueError) as refused:
            self.archive_mod.archive(root, self.RUN, out / "originals.tar.gz", rewritten)
        self.assertIn("census changed", str(refused.exception))
        self.assertNothingLeft(out)

    # --- bounds and partial writes ---------------------------------------

    def test_an_oversize_record_is_refused(self):
        root = self.store()
        exec_id = self.exec_in(root, stdout=b"x" * 8192)
        out = self.out_dir()
        with self.assertRaises(ValueError) as refused:
            self.archive_mod.archive(root, self.RUN, out / "originals.tar.gz", self.receipts(root),
                                     max_record_bytes=4096)
        self.assertIn(exec_id, str(refused.exception))
        self.assertIn("4096", str(refused.exception))
        self.assertNothingLeft(out)

    def test_short_write_counts_are_completed_and_a_zero_write_is_refused(self):
        root = self.store()
        self.exec_in(root, stdout=os.urandom(50000))
        out = self.out_dir()
        short = lambda fd, data: os.write(fd, data[:max(1, len(data) // 3)])
        self.archive_mod.archive(root, self.RUN, out / "short.tar.gz", self.receipts(root), write=short)
        self.archive_mod.archive(root, self.RUN, out / "whole.tar.gz", self.receipts(root))
        self.assertEqual((out / "short.tar.gz").read_bytes(), (out / "whole.tar.gz").read_bytes())
        stalled = self.out_dir()
        with self.assertRaises(OSError):
            self.archive_mod.archive(root, self.RUN, stalled / "originals.tar.gz", self.receipts(root),
                                     write=lambda fd, data: 0)
        self.assertNothingLeft(stalled)
        # A buffer abandoned by an exception may flush when collected, after
        # the archive closed its fd and the number went to another file.
        writes = []
        writer = self.archive_mod.CheckedWriter(99, lambda fd, data: writes.append(fd) or len(data))
        writer.close()
        with self.assertRaises(ValueError):
            writer.write(b"late")
        self.assertEqual(writes, [])

    def test_bytes_that_land_wrong_are_caught_by_the_round_trip_before_the_link(self):
        root = self.store()
        self.exec_in(root, stdout=os.urandom(100000))
        out = self.out_dir()
        def flipped(fd, data):
            data = bytearray(data)
            if len(data) > 4096:
                data[len(data) // 2] ^= 0xFF
            return os.write(fd, data)
        with self.assertRaises(ValueError) as refused:
            self.archive_mod.archive(root, self.RUN, out / "originals.tar.gz", self.receipts(root), write=flipped)
        self.assertIn("round trip", str(refused.exception))
        self.assertNothingLeft(out)

    def test_a_kernel_short_write_leaves_no_artifact(self):
        root = self.store()
        self.exec_in(root, stdout=os.urandom(1 << 20))
        out = self.out_dir()
        script = (
            "import importlib.util, resource, sys\n"
            "from pathlib import Path\n"
            "def load(name, path):\n"
            "    spec = importlib.util.spec_from_file_location(name, path)\n"
            "    module = importlib.util.module_from_spec(spec)\n"
            "    sys.modules[name] = module\n"
            "    spec.loader.exec_module(module)\n"
            "    return module\n"
            "build = load('dev_build', sys.argv[1])\n"
            "archive = load('receipt_archive', sys.argv[2])\n"
            "resource.setrlimit(resource.RLIMIT_FSIZE, (256 * 1024, 256 * 1024))\n"
            "root = Path(sys.argv[3])\n"
            "try:\n"
            "    archive.archive(root, sys.argv[4], Path(sys.argv[5]), lambda: build.exec_receipts(root, sys.argv[4]))\n"
            "except OSError as error:\n"
            "    print('refused', error.errno)\n"
            "    sys.exit(9)\n"
        )
        result = subprocess.run([sys.executable, "-I", "-c", script, self.mod.__file__, self.archive_mod.__file__,
                                 str(root), self.RUN, str(out / "originals.tar.gz")], capture_output=True)
        self.assertEqual(result.returncode, 9, result.stderr.decode())
        self.assertIn(b"refused 27", result.stdout)
        self.assertNothingLeft(out)

    def test_a_cancellation_mid_write_leaves_no_artifact_and_no_temporary(self):
        root = self.store()
        self.exec_in(root, stdout=os.urandom(200000))
        out = self.out_dir()
        sent = []
        def cancelled(fd, data):
            # One signal, as an operator's kill sends; a write after it
            # (gzip's close on the way out) proceeds.
            if not sent:
                sent.append(1)
                os.kill(os.getpid(), signal.SIGTERM)
            return os.write(fd, data)
        with self.assertRaises(self.mod.Interrupted):
            with self.mod.trapped_interruptions():
                self.archive_mod.archive(root, self.RUN, out / "originals.tar.gz", self.receipts(root),
                                         write=cancelled)
        self.assertNothingLeft(out)

    # --- publication: what the link has already done ----------------------
    #
    # Review 5ae510bd B1 (2026-11-23): os.link published a complete, verified
    # archive, the directory's open or fsync then failed, and the door said
    # REFUSED 75 with no result while the artifact stood at the path. Before
    # the link a failure leaves nothing; after it, the answer names the
    # artifact that stands and what could not be confirmed, exit 4, with no
    # retry and no removal.

    def test_a_directory_failure_after_the_link_names_the_standing_artifact_as_unconfirmed(self):
        # The fault is armed by the link itself. The receipt reader opens the
        # run's archive directories before the link (ca0349c1), so a fault on
        # every directory open fails that read first: a refusal with nothing
        # standing, which is the next test's case and not this one's.
        real_open, real_fsync, real_link = os.open, os.fsync, os.link

        def arming_link(source, target, *rest, **named):
            real_link(source, target, *rest, **named)
            linked.append(target)

        def failing_open(path, flags, *rest, **named):
            if linked and flags & os.O_DIRECTORY:
                calls.append(path)
                raise OSError(errno.EIO, "injected: directory open failed")
            return real_open(path, flags, *rest, **named)

        def failing_fsync(fd):
            if linked and stat.S_ISDIR(os.fstat(fd).st_mode):
                calls.append(fd)
                raise OSError(errno.EIO, "injected: directory sync failed")
            return real_fsync(fd)

        for step, name, fault in (("directory open", "open", failing_open),
                                  ("directory sync", "fsync", failing_fsync)):
            with self.subTest(step):
                root = self.store()
                self.exec_in(root, stdout=b"known original\n")
                out = self.out_dir()
                artifact = out / "originals.tar.gz"
                calls, linked = [], []
                with mock.patch.object(self.archive_mod.os, "link", arming_link), \
                        mock.patch.object(self.archive_mod.os, name, fault):
                    code, printed, err = self.cli(root, "--archive", str(artifact))
                self.assertEqual(code, 4, err)
                self.assertEqual(linked, [artifact], "the fault was armed by this archive's link")
                self.assertEqual(len(calls), 1, "the failed step is not retried")
                answer = json.loads(printed)
                raw = artifact.read_bytes()
                self.assertEqual(answer["artifact"], str(artifact))
                self.assertEqual((answer["sha256"], answer["bytes"]), (hashlib.sha256(raw).hexdigest(), len(raw)))
                self.assertIs(answer["published"], True)
                self.assertIs(answer["durable"], False)
                self.assertIs(answer["complete"], True)
                self.assertEqual([e["step"] for e in answer["post_publication_errors"]], [step])
                self.assertIn("Errno 5", answer["post_publication_errors"][0]["error"])
                self.assertIn("UNCONFIRMED", err)
                self.assertIn(str(artifact), err)
                self.assertNotIn("REFUSED", err)
                self.assertIs(self.manifest(artifact)["complete"], True)
                self.assertEqual(sorted(p.name for p in out.iterdir()), ["originals.tar.gz"],
                                 "the artifact stands, not removed, and no temporary is left")

    def test_a_directory_failure_in_the_archive_lookup_refuses_and_nothing_stands(self):
        # The same fault one phase earlier. `--archive` reads the receipts
        # twice before its link, and each read looks for the run's archive;
        # one it cannot open is unread, never absent, so the door refuses
        # and leaves neither an artifact nor its temporary.
        real_open = os.open
        for read in (1, 2):
            with self.subTest(lookup=read):
                root = self.store()
                self.exec_in(root, stdout=b"known original\n")
                out = self.out_dir()
                temporaries, calls = [], []

                def failing_open(path, flags, *rest, **named):
                    if os.fspath(path) == str(root / "archive"):
                        calls.append(path)
                        temporaries[:] = [p.name for p in out.iterdir()]
                        if len(calls) == read:
                            raise OSError(errno.EIO, "injected: directory open failed", os.fspath(path))
                    return real_open(path, flags, *rest, **named)

                with mock.patch.object(self.archive_mod.os, "open", failing_open):
                    code, printed, err = self.cli(root, "--archive", str(out / "originals.tar.gz"))
                self.assertEqual(code, 75, err)
                self.assertEqual(printed, "")
                self.assertIn("REFUSED receipt archive lookup", err)
                self.assertIn("Errno 5", err)
                self.assertNotIn("PUBLISHED", err)
                self.assertEqual(len(calls), read, "a failed lookup is not retried")
                self.assertEqual(len(temporaries), read - 1, "the second read is the one made beside the temporary")
                self.assertNothingLeft(out)

    def test_a_temporary_that_cannot_be_removed_after_the_link_is_named_with_the_artifact(self):
        root = self.store()
        self.exec_in(root, stdout=b"known original\n")
        out = self.out_dir()
        artifact = out / "originals.tar.gz"
        real_unlink = os.unlink

        def failing_unlink(path, *rest, **named):
            if ".tmp-" in os.fspath(path):
                raise OSError(errno.EIO, "injected: temporary removal failed")
            return real_unlink(path, *rest, **named)

        with mock.patch.object(self.archive_mod.os, "unlink", failing_unlink):
            code, printed, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 4, err)
        answer = json.loads(printed)
        self.assertIs(answer["durable"], True, "the directory sync itself succeeded")
        [error] = answer["post_publication_errors"]
        self.assertEqual(error["step"], "temporary removal")
        left = Path(error["path"])
        self.assertEqual(left.parent, out)
        self.assertEqual(os.stat(left).st_ino, os.stat(artifact).st_ino, "the leftover is the artifact's second name")
        self.assertEqual(hashlib.sha256(artifact.read_bytes()).hexdigest(), answer["sha256"])
        self.assertIn("UNCONFIRMED", err)

    def test_a_file_sync_failure_before_the_link_leaves_nothing(self):
        # The control for the two above: the same fault one step earlier
        # is a refusal, and nothing stands.
        root = self.store()
        self.exec_in(root, stdout=b"known original\n")
        out = self.out_dir()

        def failing(fd):
            raise OSError(errno.EIO, "injected: file sync failed")

        with mock.patch.object(self.archive_mod.os, "fsync", failing):
            code, printed, err = self.cli(root, "--archive", str(out / "originals.tar.gz"))
        self.assertEqual(code, 75, err)
        self.assertEqual(printed, "")
        self.assertIn("REFUSED", err)
        self.assertNothingLeft(out)

    def test_an_artifact_displaced_after_the_link_is_refused_and_the_other_file_left_untouched(self):
        # The collision control after the link: another writer replaces the
        # path between the link and the identity check. Its file is neither
        # claimed as this archive nor removed.
        root = self.store()
        self.exec_in(root, stdout=b"known original\n")
        out = self.out_dir()
        artifact = out / "originals.tar.gz"
        real_link = os.link

        def displaced(source, target, *rest, **named):
            real_link(source, target, *rest, **named)
            os.unlink(target)
            Path(target).write_bytes(b"another writer")

        with mock.patch.object(self.archive_mod.os, "link", displaced):
            code, printed, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 75, err)
        self.assertEqual(printed, "")
        self.assertIn("REFUSED", err)
        self.assertEqual(artifact.read_bytes(), b"another writer")
        self.assertEqual(sorted(p.name for p in out.iterdir()), ["originals.tar.gz"])

    # Review a2bb8fd1 B1 (2026-11-23): an identity check after the link that
    # could not be READ was taken for confirmation. With the path displaced
    # by another writer, the door printed the original's bytes and digest
    # for that writer's 14-byte file as PUBLISHED and durable true, and
    # removed the temporary, the original's last name. An unread identity is
    # UNKNOWN: nothing is claimed at the path, and the temporary is kept.

    def unread_identity(self, artifact, displace, kept_unread=False):
        """os.link and os.lstat for the archive door: the link is made, then
        optionally displaced by another writer, and every lstat of the path
        (and, with `kept_unread`, of the temporary) after it fails EIO."""
        real_link, real_lstat = os.link, os.lstat
        linked, reads = [], []

        def link(source, target, *rest, **named):
            real_link(source, target, *rest, **named)
            linked.append(Path(source))
            if displace:
                os.unlink(target)
                Path(target).write_bytes(b"another writer")

        def lstat(path, *rest, **named):
            if linked and (Path(path) == artifact or (kept_unread and Path(path) == linked[0])):
                reads.append(Path(path))
                raise OSError(errno.EIO, "injected: identity read failed")
            return real_lstat(path, *rest, **named)

        return link, lstat, reads

    def test_an_unread_identity_of_a_displaced_path_claims_nothing_and_keeps_the_original(self):
        root = self.store()
        self.exec_in(root, stdout=b"known original\n")
        out = self.out_dir()
        artifact = out / "originals.tar.gz"
        link, lstat, reads = self.unread_identity(artifact, displace=True)
        with mock.patch.object(self.archive_mod.os, "link", link), \
                mock.patch.object(self.archive_mod.os, "lstat", lstat):
            code, printed, err = self.cli(root, "--archive", str(artifact))
        self.assertEqual(code, 4, err)
        answer = json.loads(printed)
        self.assertEqual(reads, [artifact], "the identity read is attempted once, never retried")
        # The other writer's file is untouched, and nothing claims it.
        actual = artifact.read_bytes()
        self.assertEqual(actual, b"another writer")
        # The defect itself, in the keys the reviewed head already had: the
        # path claimed as published and durable, and the original with no
        # name left. One comparison, so a failure shows all three.
        survivors = [p for p in out.iterdir() if p != artifact]
        self.assertEqual((answer["published"] is True, answer["durable"] is True, len(survivors)), (False, False, 1),
                         "(published claimed, durable claimed, names left for the original)")
        self.assertEqual(answer.get("identity"), "unknown")
        self.assertIsNone(answer["published"], "the path was not observed to name the archive")
        self.assertIsNone(answer["durable"], "durability at an unread path is unknown, never true")
        self.assertNotEqual(answer["sha256"], hashlib.sha256(actual).hexdigest())
        # The original keeps its temporary name, and the answer names it.
        kept = Path(answer["retained"]["path"])
        self.assertEqual(answer["retained"]["identity"], "confirmed")
        self.assertEqual(kept.parent, out)
        raw = kept.read_bytes()
        self.assertEqual((hashlib.sha256(raw).hexdigest(), len(raw)), (answer["sha256"], answer["bytes"]))
        self.assertIs(self.manifest(kept)["complete"], True)
        self.assertEqual(sorted(p.name for p in out.iterdir()), sorted([kept.name, "originals.tar.gz"]))
        self.assertEqual([e["step"] for e in answer["post_publication_errors"]], ["identity check"])
        self.assertIn("UNKNOWN", err)
        self.assertIn(str(kept), err)
        self.assertNotIn("PUBLISHED", err)
        self.assertNotIn("durable true", err)

    def test_an_unread_identity_keeps_the_temporary_and_names_what_could_not_be_read(self):
        # The controls for the case above: the same unread identity with the
        # path NOT displaced (the archive in fact stands there, unconfirmed),
        # and with the temporary's own identity unread as well.
        for name, kept_unread in (("path unread", False), ("path and temporary unread", True)):
            with self.subTest(name):
                root = self.store()
                self.exec_in(root, stdout=b"known original\n")
                out = self.out_dir()
                artifact = out / "originals.tar.gz"
                link, lstat, reads = self.unread_identity(artifact, displace=False, kept_unread=kept_unread)
                real_fsync, synced = os.fsync, []

                def counted_fsync(fd):
                    if stat.S_ISDIR(os.fstat(fd).st_mode):
                        synced.append(fd)
                    return real_fsync(fd)

                with mock.patch.object(self.archive_mod.os, "link", link), \
                        mock.patch.object(self.archive_mod.os, "lstat", lstat), \
                        mock.patch.object(self.archive_mod.os, "fsync", counted_fsync):
                    code, printed, err = self.cli(root, "--archive", str(artifact))
                self.assertEqual(code, 4, err)
                answer = json.loads(printed)
                self.assertEqual((answer["durable"] is True, len(list(out.iterdir()))), (False, 2),
                                 "(durable claimed, names left: the path and the kept temporary)")
                self.assertEqual(len(synced), 1, "the directory holding the kept name is synced once")
                self.assertEqual(answer.get("identity"), "unknown")
                self.assertIsNone(answer["published"])
                self.assertIsNone(answer["durable"])
                kept = Path(answer["retained"]["path"])
                self.assertEqual(os.stat(kept).st_ino, os.stat(artifact).st_ino, "the second name is kept")
                self.assertEqual(hashlib.sha256(kept.read_bytes()).hexdigest(), answer["sha256"])
                self.assertEqual(answer["retained"]["identity"], "unknown" if kept_unread else "confirmed")
                self.assertEqual([e["step"] for e in answer["post_publication_errors"]],
                                 ["identity check"] + (["temporary identity check"] if kept_unread else []))
                self.assertEqual(len(reads), 2 if kept_unread else 1, "each identity is read once")
                self.assertIn("UNKNOWN", err)
                self.assertNotIn("PUBLISHED", err)

    # --- the door --------------------------------------------------------

    def test_the_archive_is_the_whole_run_never_a_filtered_one(self):
        root = self.store()
        self.exec_in(root, stdout=b"ok\n")
        out = self.out_dir()
        code, printed, err = self.cli(root, "--head", "b" * 40, "--archive", str(out / "originals.tar.gz"))
        self.assertEqual(code, 75)
        self.assertIn("whole run", err)
        self.assertNothingLeft(out)

    def test_the_archive_reader_ships_in_the_published_control_closure(self):
        roster = Path(__file__).with_name("control-files.txt").read_text().splitlines()
        self.assertEqual(roster.count("infra/dev/receipt-archive.py"), 1)


def reshape(raw, change):
    record = json.loads(raw)
    change(record)
    return json.dumps(record, indent=2).encode() + b"\n"


def dataclass_dict(session):
    import dataclasses
    return dataclasses.asdict(session)


if __name__ == "__main__":
    unittest.main()
