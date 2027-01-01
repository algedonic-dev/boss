"""The dev controller forwards execution; it never runs worker programs."""
import contextlib
import copy
import base64
import errno
import hashlib
import dataclasses
import json
import os
import importlib.util
import io
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import patch


GIB = 2 ** 30


def disk_conditions(**kinds):
    return [{"type": kind, "status": "True" if value else "False"} for kind, value in kinds.items()]


def longhorn_node(name, maximum_gib, available_gib, ready=True, allow=True, disk_allow=True, disk_eviction=False,
                  tags=("dev-build",), disk="u-scratch", disk_tags=("scratch",)):
    """One Longhorn v1beta2 Node with one disk, in the shape the API lists.

    Tagged dev-build by default: a worker node, which the worker volume
    class may place on (backlog e14a472d). A control plane is untagged.
    Its one disk is a scratch disk by default, `u-scratch` tagged
    `scratch`, the only kind the worker class's diskSelector places on
    (backlog 46328c3a); with_disk adds the others a node carries.
    """
    node = {"metadata": {"name": name},
            "spec": {"allowScheduling": allow, "evictionRequested": False, "tags": list(tags), "disks": {}},
            "status": {"conditions": disk_conditions(Ready=ready, Schedulable=ready), "diskStatus": {}}}
    return with_disk(node, disk, maximum_gib, available_gib, disk_tags, allow=disk_allow, eviction=disk_eviction)


def with_disk(node, disk, maximum_gib, available_gib, tags, allow=True, eviction=False):
    """`node` with one more Longhorn disk, as a new value."""
    node = copy.deepcopy(node)
    node["spec"]["disks"][disk] = {"allowScheduling": allow, "evictionRequested": eviction, "tags": list(tags),
                                   "path": "/var/mnt/" + disk, "storageReserved": 0}
    node["status"]["diskStatus"][disk] = {"storageMaximum": int(maximum_gib * GIB),
                                          "storageAvailable": int(available_gib * GIB),
                                          "storageScheduled": 0,
                                          "conditions": disk_conditions(Ready=True, Schedulable=True)}
    return node


GIT_ENV = {"PATH": "/usr/bin:/bin", "HOME": "/nonexistent", "GIT_CONFIG_GLOBAL": "/dev/null",
           "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_NAME": "fixture", "GIT_AUTHOR_EMAIL": "fixture@boss.invalid",
           "GIT_COMMITTER_NAME": "fixture", "GIT_COMMITTER_EMAIL": "fixture@boss.invalid"}


def git(repo, *args):
    """A fixture commit in a real repository, isolated from any user config."""
    return subprocess.run([shutil.which("git"), "-C", str(repo), *args], env=GIT_ENV,
                          capture_output=True, check=True).stdout.decode().strip()


def host_git(argv, **kwargs):
    """The controller's metadata read, with this host's git for its fixed path."""
    return subprocess.run([shutil.which("git"), *argv[1:]], **kwargs)


# Room for every launch a test makes that is not about the budget.
ROOMY = [longhorn_node("w-1", 2000, 2000)]


def longhorn_reply(argv, nodes=ROOMY, floor="25", overprovision="100"):
    """The fake reader's answer to the bounded Longhorn reads, or None."""
    if argv[:2] == ["get", "nodes.longhorn.io"]:
        return subprocess.CompletedProcess(argv, 0, json.dumps({"items": nodes}).encode(), b"")
    if argv[:3] == ["get", "settings.longhorn.io", "storage-minimal-available-percentage"]:
        return subprocess.CompletedProcess(argv, 0, json.dumps({"value": floor}).encode(), b"")
    if argv[:3] == ["get", "settings.longhorn.io", "storage-over-provisioning-percentage"]:
        return subprocess.CompletedProcess(argv, 0, json.dumps({"value": overprovision}).encode(), b"")
    return None


class ControllerContract(unittest.TestCase):
    def test_native_cargo_settings_use_the_published_worker_layout_only(self):
        helper = Path(__file__).with_name("wt-target-dir.sh")
        launch = ["bash", "-c", '. "$1"; wt_uses_native_cargo_settings "$2"', "bash", str(helper)]
        source = self.mod.WORKER_VOLUME_PATH + "/source"
        for private in (False, True):
            declared = {entry["name"]: entry["value"] for entry in self.mod.worker_environment(private)}
            with self.subTest(private=private):
                result = subprocess.run([*launch, source], env=declared, capture_output=True)
                self.assertEqual(result.returncode, 0, result.stderr.decode())
                with tempfile.TemporaryDirectory() as folder:
                    # The same layout names in a developer's checkout do
                    # not make the controller's workspace their owner.
                    similar = {key: value.replace(self.mod.WORKER_VOLUME_PATH, folder)
                               for key, value in declared.items()}
                    result = subprocess.run([*launch, folder + "/source"], env=similar, capture_output=True)
                    self.assertEqual(result.returncode, 1, result.stderr.decode())
                for name, value in {"CARGO_TARGET_DIR": "/scratch/target", "CARGO_BUILD_JOBS": "",
                                    "WT_TARGET_ROOT": "/scratch", "WT_SEED": "/scratch/seed",
                                    "CARGO_HOME": "/usr/local/cargo"}.items():
                    result = subprocess.run([*launch, source], env={**declared, name: value}, capture_output=True)
                    self.assertEqual(result.returncode, 1, (name, result.stderr.decode()))

    @classmethod
    def setUpClass(cls):
        path = Path(__file__).with_name("dev-build.py")
        spec = importlib.util.spec_from_file_location("dev_build", path)
        cls.mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = cls.mod
        spec.loader.exec_module(cls.mod)

    def setUp(self):
        from unittest.mock import patch
        # A captured default bypasses a patched Path constructor. Refuse
        # its first filesystem operation before a fixture can touch the
        # operator's controller records (review 1ee318ed, item e04d2fe8).
        default_root = self.mod.main.__defaults__[-1]
        self.assertIsInstance(default_root, Path)
        for operation in ("mkdir", "open", "stat", "lstat"):
            original = getattr(Path, operation)
            def guarded(path, *args, _original=original, **kwargs):
                if path == default_root or default_root in path.parents:
                    raise AssertionError("controller fixture must pass a temporary root explicitly: " + str(path))
                return _original(path, *args, **kwargs)
            guard = patch.object(Path, operation, guarded)
            guard.start()
            self.addCleanup(guard.stop)
        # Backlog 14849e85: the run a caller names is an ownership claim
        # the controller reads, so a fixture must not inherit the run of
        # the shell that runs this file; the tests that need one set it.
        environment = patch.dict(os.environ)
        environment.start()
        self.addCleanup(environment.stop)
        os.environ.pop("BOSS_AGENT_RUN", None)

    def spec(self):
        return self.mod.worker_job(
            "dev-build-1234567890abcdef", "a" * 40,
            "registry.invalid/build@sha256:" + "b" * 64,
            "http://forge.invalid/owner/repo.git",
        )

    def test_owned_runs_inventory_is_bounded_fair_and_never_trusts_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            runs = [str(__import__('uuid').UUID(int=n)) for n in range(1, 5)]
            for run in runs:
                self.mod.save_record(self.mod.run_worker_path(root, run, "intent.json"),
                                     {"run":run,"session":"dev-build-1234567890abcdef",
                                      "source_head":"a" * 40,"local_root":"/work/tree"})
            first = self.mod.owned_runs(root, "", 2)
            second = self.mod.owned_runs(root, first["next"], 2)
            self.assertEqual([r["run"] for r in first["runs"] + second["runs"]], runs)
            self.assertEqual(self.mod.owned_runs(root, second["next"], 2)["runs"], first["runs"])
            path = self.mod.run_worker_path(root, runs[0], "intent.json")
            target = root / "untrusted"
            path.rename(target)
            path.symlink_to(target)
            refused = self.mod.owned_runs(root, "", 2)
            self.assertIn("error", refused["runs"][0])
            self.assertEqual(refused["runs"][1]["run"], runs[1], "one unread record cannot starve another")

    def test_owned_runs_holds_no_copy_of_a_large_store_in_memory(self):
        # Backlog e71557f4 (2026-11-09): the store had grown to 666,408
        # records, 492,766 of them `dev-build-<16 hex>.observation-<32 hex>
        # .json`, and Path.glob on Python 3.11 lists the WHOLE directory
        # into memory before it matches a name — one glob of it measured a
        # 229 MiB peak, `owned-runs` 273 MB resident, and the reclaim
        # sidecar that runs it every pass (limit 256Mi) was OOMKilled about
        # nine times an hour with no pass finishing for a day. The junk here
        # has that record's own name shape, which `dev-build-*.json` also
        # matches, so a stream that kept every match would fail too.
        import tracemalloc
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = str(__import__('uuid').UUID(int=1))
            self.mod.save_record(self.mod.run_worker_path(root, run, "intent.json"),
                                 {"run":run,"session":"dev-build-1234567890abcdef",
                                  "source_head":"a" * 40,"local_root":"/work/tree"})
            def peak():
                tracemalloc.start()
                try:
                    inventory = self.mod.owned_runs(root, "", 4)
                    return inventory, tracemalloc.get_traced_memory()[1]
                finally:
                    tracemalloc.stop()
            small, before = peak()
            for n in range(30000):
                (root / ("dev-build-%016x.observation-%032x.json" % (n, n))).touch()
            large, after = peak()
            self.assertEqual([row["run"] for row in large["runs"]], [run])
            self.assertEqual(large["runs"], small["runs"])
            self.assertLess(after - before, 2 * 2 ** 20,
                            "owned-runs held %d more bytes for 30,000 unrelated records: "
                            "the store is being listed into memory" % (after - before))

    def test_no_controller_reader_lists_its_store_with_glob(self):
        # The same e71557f4 defect at every reader of the controller store:
        # each Path.glob of it is the whole directory in memory. They read
        # it through store_entries, which streams it.
        for name in ("dev-build.py", "preflight-control.py"):
            source = Path(__file__).with_name(name).read_text()
            lines = [n for n, line in enumerate(source.splitlines(), 1) if ".glob(" in line]
            self.assertEqual(lines, [], "%s lists a directory with Path.glob at line(s) %s" % (name, lines))

    def test_inventory_names_a_checkout_worker_that_has_no_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name = "dev-build-1234567890abcdef"
            native = self.mod.asdict(self.mod.Session(name, "job-uid", "pod", "pod-uid", "container", "a" * 40, "pvc-uid"))
            self.mod.save_record(root / (name + ".json"), native)
            self.mod.save_record(root / (name + ".binding.json"),
                                 {"session": name, "local_root": "/work/boss", "source_head": "a" * 40})
            inventory = self.mod.owned_runs(root)
            self.assertEqual(inventory["runs"], [])
            self.assertEqual([row["session"] for row in inventory.get("unowned_workers", [])], [name],
                             "a checkout allocation must not disappear because no run owns it")
            row = inventory["unowned_workers"][0]
            self.assertEqual(row["native"], native)
            self.assertEqual(row["local_root"], "/work/boss")

    def test_live_unowned_binding_precedes_retired_history_and_claims_are_scanned_once(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for n in range(133):
                name = "dev-build-%016x" % n
                native = self.mod.asdict(self.mod.Session(name, "job-uid", "pod", "pod-uid", "container", "a" * 40, "pvc-uid"))
                self.mod.save_record(root / (name + ".json"), native)
                self.mod.save_record(root / (name + ".binding.json"),
                                     {"session":name,"local_root":"/work/boss","source_head":"a" * 40})
                if n < 132:
                    self.mod.save_record(root / (name + ".retired.json"), {"session":native})
            scans = []
            entries = self.mod.store_entries
            def counted(path, pattern):
                if path == root and pattern == "run-worker-*.json":
                    scans.append(pattern)
                return entries(path, pattern)
            with patch.object(self.mod, "store_entries", counted):
                page = self.mod.owned_runs(root)
            live = "dev-build-%016x" % 132
            self.assertEqual(len(scans), 1, "claim history is shared evidence, not a per-worker directory scan")
            self.assertEqual(page["unowned_workers"][0]["session"], live)
            self.assertFalse(page["unowned_workers"][0]["retirement_requested"])
            self.assertTrue(page["unowned_workers"][1]["retirement_requested"])

    def test_repeated_unowned_stop_replays_receipt_but_rechecks_identity_and_claims(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name = "dev-build-1234567890abcdef"
            native = self.mod.asdict(self.mod.Session(name, "job-uid", "pod", "pod-uid", "container", "a" * 40, "pvc-uid"))
            self.mod.save_record(root / (name + ".json"), native)
            self.mod.save_record(root / (name + ".binding.json"),
                                 {"session":name,"local_root":"/work/boss","source_head":"a" * 40})
            calls = []
            def retire(session):
                calls.append(session)
                return {"job_delete_acknowledged":True,"job_deletion_complete":False}
            first = self.mod.stop_unowned(name, "job-uid", root, retire)
            self.assertEqual(self.mod.stop_unowned(name, "job-uid", root, retire), first)
            self.assertEqual(len(calls), 1)
            with self.assertRaisesRegex(ValueError, "UID"):
                self.mod.stop_unowned(name, "replacement", root, retire)
            self.mod.save_record(self.mod.run_worker_path(root, "11111111-1111-4111-8111-111111111111", "intent.json"), {"session":name})
            with self.assertRaisesRegex(ValueError, "run"):
                self.mod.stop_unowned(name, "job-uid", root, retire)
            self.assertEqual(len(calls), 1)

    def test_shared_checkout_exec_auto_refuses_before_any_renewal_or_execution(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            load = self.mod.load_record
            with patch.object(self.mod.os, "getcwd", return_value="/work/boss"), \
                 patch.object(self.mod, "load_record", side_effect=lambda path: {} if path.name == "config.json" else load(path)), \
                 patch.object(self.mod, "checkout_worker", side_effect=AssertionError("silent renewal")) as renewed, \
                 patch.object(self.mod, "bound_exec", side_effect=AssertionError("candidate executed")) as executed:
                with self.assertRaisesRegex(ValueError, "shared checkout.*exec-auto"):
                    self.mod.main(["exec-auto", "--", "git", "rev-parse", "HEAD"], root=Path(tmp))
                renewed.assert_not_called()
                executed.assert_not_called()

    def test_unowned_retirement_requires_the_exact_uid_and_no_run_claim(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name = "dev-build-1234567890abcdef"
            native = self.mod.asdict(self.mod.Session(name, "job-uid", "pod", "pod-uid", "container", "a" * 40, "pvc-uid"))
            self.mod.save_record(root / (name + ".json"), native)
            self.mod.save_record(root / (name + ".binding.json"),
                                 {"session": name, "local_root": "/work/boss", "source_head": "a" * 40})
            calls = []
            def retire(session):
                calls.append(session)
                return {"job_delete_acknowledged": True, "job_deletion_complete": False}
            with self.assertRaisesRegex(ValueError, "UID"):
                self.mod.stop_unowned(name, "replacement", root, retire)
            self.assertEqual(calls, [])
            owner = root / (name + ".run-owner.json")
            self.mod.save_record(owner, {"run": "11111111-1111-4111-8111-111111111111"})
            with self.assertRaisesRegex(ValueError, "run"):
                self.mod.stop_unowned(name, "job-uid", root, retire)
            self.assertEqual(calls, [])
            owner.unlink()
            pending = self.mod.run_worker_path(root, "11111111-1111-4111-8111-111111111111", "intent.json")
            self.mod.save_record(pending, {"session": name})
            with self.assertRaisesRegex(ValueError, "run"):
                self.mod.stop_unowned(name, "job-uid", root, retire)
            self.assertEqual(calls, [])
            pending.unlink()
            result = self.mod.stop_unowned(name, "job-uid", root, retire)
            self.assertEqual([self.mod.asdict(s) for s in calls], [native])
            self.assertFalse(result["retirement"]["job_deletion_complete"], "ACK is not GC")

    def test_unowned_inventory_does_not_hide_bad_or_retired_bindings(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name = "dev-build-1234567890abcdef"
            path = root / (name + ".binding.json")
            self.mod.save_record(path, {"session": name, "local_root": "/work/boss", "source_head": "a" * 40})
            rows = self.mod.owned_runs(root)["unowned_workers"]
            self.assertEqual(rows[0]["session"], name)
            self.assertIn("error", rows[0], "an unread native record is UNKNOWN, never an absent allocation")
            self.mod.save_record(root / (name + ".retire-intent.json"), {"state": "retirement requested"})
            rows = self.mod.owned_runs(root)["unowned_workers"]
            self.assertIn("error", rows[0], "retirement intent is not physical absence or permission to hide an unread allocation")

    def test_unowned_worker_inventory_has_a_bounded_rotating_cursor(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            names = ["dev-build-%016x" % n for n in range(4)]
            for name in names:
                native = self.mod.asdict(self.mod.Session(name, "job-uid", "pod", "pod-uid", "container", "a" * 40, "pvc-uid"))
                self.mod.save_record(root / (name + ".json"), native)
                self.mod.save_record(root / (name + ".binding.json"),
                                     {"session":name,"local_root":"/work/boss","source_head":"a" * 40})
            first = self.mod.owned_runs(root, limit=2)
            second = self.mod.owned_runs(root, limit=2, unowned_after=first["unowned_next"])
            self.assertEqual([r["session"] for r in first["unowned_workers"] + second["unowned_workers"]], names)
            self.assertTrue(first["unowned_inventory_truncated"])
            self.assertFalse(second["unowned_inventory_truncated"], "an exact final page is complete, not a rotating false alarm")
            self.assertEqual(second["unowned_next"], "")

    def test_an_owner_for_another_native_uid_cannot_hide_a_worker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name = "dev-build-1234567890abcdef"
            run = "11111111-1111-4111-8111-111111111111"
            native = self.mod.asdict(self.mod.Session(name, "job-uid", "pod", "pod-uid", "container", "a" * 40, "pvc-uid"))
            binding = {"session":name,"local_root":"/work/boss","source_head":"a" * 40}
            self.mod.save_record(root / (name + ".json"), native)
            self.mod.save_record(root / (name + ".binding.json"), binding)
            self.mod.save_record(root / (name + ".run-owner.json"), {"run":run,"session":name,"local_root":"/work/boss"})
            self.mod.save_record(self.mod.run_worker_path(root, run),
                                 {"run":run,"session":name,"local_root":"/work/boss","native":{**native,"job_uid":"old-job-uid"}})
            rows = self.mod.owned_runs(root)["unowned_workers"]
            self.assertEqual(len(rows), 1, "an owner label for another native worker is not ownership")
            self.assertIn("error", rows[0])


    def test_owned_runs_inventory_refuses_mismatched_native_and_run_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = "11111111-1111-4111-8111-111111111111"
            name = "dev-build-1234567890abcdef"
            owned = {"run":run,"session":name,"source_head":"a" * 40,"local_root":"/work/tree",
                     "native": self.mod.asdict(self.mod.Session(name,"job","pod","uid","container","a" * 40,"volume"))}
            self.mod.save_record(self.mod.run_worker_path(root, run), owned)
            self.mod.save_record(root / (name + ".json"), {**owned["native"],"job_uid":"replacement"})
            self.assertIn("identity", self.mod.owned_runs(root, "", 2)["runs"][0]["error"])

    def test_owned_runs_prioritizes_unretired_owners_and_reserves_retirement_catchup(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            runs = [str(__import__('uuid').UUID(int=n)) for n in range(1, 5)]
            for run in runs:
                self.mod.save_record(self.mod.run_worker_path(root, run, "intent.json"),
                                     {"run":run,"session":"dev-build-1234567890abcdef",
                                      "source_head":"a" * 40,"local_root":"/work/tree"})
            for run in runs[:3]:
                self.mod.save_record(self.mod.run_worker_path(root, run, "stopped.json"),
                                     {"run":run,"session":"dev-build-1234567890abcdef","retirement":{"exact":True}})
            first = self.mod.owned_runs(root, "", 2)
            self.assertEqual([r["run"] for r in first["runs"]], [runs[3],runs[0]])
            second = self.mod.owned_runs(root, first["next"], 2, first["retired_next"])
            self.assertEqual([r["run"] for r in second["runs"]], [runs[3],runs[1]])

    def test_stop_run_refuses_a_replaced_identity_and_retries_one_failed_stop(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = "11111111-1111-4111-8111-111111111111"
            name = "dev-build-1234567890abcdef"
            native = self.mod.asdict(self.mod.Session(name,"original","pod","uid","container","a" * 40,"volume"))
            self.mod.save_record(self.mod.run_worker_path(root, run), {"run":run,"session":name,"native":native})
            self.mod.save_record(root / (name + ".json"), {**native,"job_uid":"replacement"})
            calls = []
            def retire(worker):
                calls.append(worker)
                if len(calls) == 1:
                    raise RuntimeError("UID-conditioned native delete refused")
                return {"exact":"original retirement"}
            with self.assertRaisesRegex(ValueError, "identity changed"):
                self.mod.stop_run(run, root, retire)
            self.assertEqual(calls, [])
            (root / (name + ".json")).unlink()
            self.mod.save_record(root / (name + ".json"), native)
            with self.assertRaisesRegex(RuntimeError, "UID-conditioned"):
                self.mod.stop_run(run, root, retire)
            receipt = self.mod.stop_run(run, root, retire)
            self.assertEqual(self.mod.stop_run(run, root, retire), receipt)
            self.assertEqual(calls, [name, name], "failed attempt retries once; success is retained")

    def test_owned_runs_does_not_wait_on_an_active_admission_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            runs = [str(__import__('uuid').UUID(int=n)) for n in (1, 2)]
            for run in runs:
                self.mod.save_record(self.mod.run_worker_path(root, run, "intent.json"),
                                     {"run":run,"session":"dev-build-1234567890abcdef",
                                      "source_head":"a" * 40,"local_root":"/work/tree"})
            done = threading.Event()
            result = []
            def inventory():
                result.append(self.mod.owned_runs(root, "", 2))
                done.set()
            try:
                with self.mod.controller_lock(self.mod.run_worker_path(root, runs[0], "lock")):
                    thread = threading.Thread(target=inventory)
                    thread.start()
                    self.assertTrue(done.wait(1), "one ongoing admission must not block later run observations")
            finally:
                thread.join(2)
            self.assertIn("error", result[0]["runs"][0])
            self.assertIs(result[0]["runs"][0].get("busy"), True)
            self.assertEqual(result[0]["runs"][1]["run"], runs[1])

    def test_owned_runs_keeps_owner_read_errors_distinct_from_lock_contention(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = "11111111-1111-4111-8111-111111111111"
            intent = self.mod.run_worker_path(root, run, "intent.json")
            self.mod.save_record(intent, {"run": run, "session": "dev-build-1234567890abcdef",
                                         "source_head": "a" * 40, "local_root": "/work/tree"})
            error = BlockingIOError(errno.EAGAIN, "fixture owner read error")
            with patch.object(self.mod, "load_record", side_effect=error):
                rows = self.mod.owned_runs(root)["runs"]
            self.assertEqual(rows, [{"run": run, "error": str(error)}])

    def test_stop_run_retains_the_actual_attempt_time_and_distinguishes_old_retirement(self):
        for marker in (None, ".retired.json", ".retire-intent.json"):
            with self.subTest(marker=marker), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                run = "11111111-1111-4111-8111-111111111111"
                name = "dev-build-1234567890abcdef"
                native = self.mod.asdict(self.mod.Session(name,"original","pod","uid","container","a" * 40,"volume"))
                self.mod.save_record(root / (name + ".json"), native)
                self.mod.save_record(self.mod.run_worker_path(root, run), {"run":run,"session":name,"native":native})
                if marker:
                    self.mod.save_record(root / (name + marker), {"original":"unchanged"})
                before = int(self.mod.time.time())
                calls = []
                def retire(worker):
                    calls.append(worker)
                    return {"native":"exact retirement receipt"}
                receipt = self.mod.stop_run(run, root, retire)
                self.assertEqual(receipt["retirement_preexisting"], marker is not None)
                self.assertEqual(receipt["retirement_requested_via"], "cli")
                self.assertGreaterEqual(receipt["retirement_requested_at_epoch"], before)
                self.assertLessEqual(receipt["retirement_requested_at_epoch"], int(self.mod.time.time()))
                self.assertEqual(receipt["retirement"], {"native":"exact retirement receipt"})
                self.assertEqual(self.mod.stop_run(run, root, retire, requested_via="reclaim"), receipt)
                self.assertEqual(calls, [name])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = "11111111-1111-4111-8111-111111111111"
            old = {"run":run,"session":"dev-build-1234567890abcdef","retirement":{"original":"old receipt"}}
            self.mod.save_record(self.mod.run_worker_path(root, run, "stopped.json"), old)
            self.assertEqual(self.mod.stop_run(run, root, lambda name: self.fail("cached receipt must not run a stop"),
                                               requested_via="reclaim"), old,
                             "old evidence is returned byte-shaped unchanged, never retroactively qualified")

    def test_stop_run_keeps_the_reclaim_request_route(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            run = "11111111-1111-4111-8111-111111111111"
            name = "dev-build-1234567890abcdef"
            native = self.mod.asdict(self.mod.Session(name,"original","pod","uid","container","a" * 40,"volume"))
            self.mod.save_record(self.mod.run_worker_path(root, run), {"run":run,"session":name,"native":native})
            self.mod.save_record(root / (name + ".json"), native)
            self.assertIs(self.mod.owned_runs(root)["retirement_request_route"], True)
            args = self.mod.parse_arguments(["stop-run", run, "--requested-via", "reclaim"])
            receipt = self.mod.stop_run(run, root, lambda worker: {"native":worker}, requested_via=args.requested_via)
            self.assertEqual(receipt["retirement_requested_via"], "reclaim")
            self.assertEqual(self.mod.stop_run(run, root, lambda worker: self.fail("cached receipt was replayed natively")), receipt)

    def test_run_binding_adopts_one_prebound_worker_and_retries_without_allocating(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            name, run = "dev-build-1234567890abcdef", "11111111-1111-4111-8111-111111111111"
            session = self.mod.Session(name, "job", "pod", "pod-uid", "container", "a" * 40, "volume")
            self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
            self.mod.save_record(root / (name + ".binding.json"), {"session":name,"local_root":str(local),"source_head":"a" * 40})
            def never(*args):
                self.fail("a prebound tree must not allocate a second worker")
            options = {"inspect":lambda session: None,"head_at":lambda tree: "a" * 40,
                       "forge_has":lambda head: self.fail("adopting a live worker allocates nothing, so it asks the forge nothing")}
            first = self.mod.ensure_run(run, "a" * 40, local, root, never, **options)
            self.assertEqual(first["session"], name)
            self.assertEqual(first["run"], run)
            self.assertEqual(self.mod.ensure_run(run, "a" * 40, local, root, never, **options), first)
            with self.assertRaisesRegex(ValueError, "another run"):
                self.mod.ensure_run("22222222-2222-4222-8222-222222222222", "a" * 40, local, root, never, **options)

    def test_run_binding_retries_a_refusal_that_created_nothing_under_its_retained_identity(self):
        # Backlog 74229190: this test used to pin the opposite (a second
        # admission refused as "retained"), and that refusal's own door,
        # recover-start, cannot work when no launch intent was written.
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            calls = []
            def refused(name, head, tree):
                calls.append(name)
                raise RuntimeError("storage budget: 25 GiB reserved; full allocation refusal")
            run = "11111111-1111-4111-8111-111111111111"
            for _ in range(2):
                with self.assertRaisesRegex(RuntimeError, "full allocation refusal"):
                    self.mod.ensure_run(run, "a" * 40, local, root, refused, head_at=lambda tree: "a" * 40, forge_has=lambda head: None)
            self.assertEqual(len(calls), 2, "a refusal before the launch intent is retried")
            self.assertEqual(calls[0], calls[1], "under the identity the run intent kept, never a new one")
            retired = self.mod.stop_run(run, root, lambda name: self.fail("a budget refusal created nothing"))
            self.assertEqual(retired["state"], "not-admitted")
            with self.assertRaisesRegex(ValueError, "stopped"):
                self.mod.ensure_run(run, "a" * 40, local, root, refused, head_at=lambda tree: "a" * 40, forge_has=lambda head: None)
            self.assertEqual(len(calls), 2, "a stopped run gets no worker")

    def test_admission_publishes_the_run_owner_under_the_session_receipt_lock(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            name, run = "dev-build-1234567890abcdef", "11111111-1111-4111-8111-111111111111"
            session = self.mod.Session(name, "job", "pod", "pod-uid", "container", "a" * 40, "volume")
            self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
            self.mod.save_record(root / (name + ".binding.json"),
                                 {"session": name, "local_root": str(local), "source_head": "a" * 40})
            save = self.mod.save_record
            owner_path = root / (name + ".run-owner.json")

            def publish(path, record):
                if path == owner_path:
                    with self.assertRaises(BlockingIOError):
                        with self.mod.controller_lock(root / (name + ".observation.lock"), wait=False):
                            self.fail("the archive writer could enter during owner publication")
                save(path, record)

            with patch.object(self.mod, "save_record", side_effect=publish):
                self.mod.ensure_run(run, "a" * 40, local, root, lambda *args: self.fail("worker already bound"),
                                    inspect=lambda _: None, head_at=lambda _: "a" * 40,
                                    forge_has=lambda _: self.fail("adopting a worker needs no forge read"))
            self.assertEqual(self.mod.run_owner(root, name), run)

    def half_written_admission(self, root, local, run, name, head="a" * 40):
        """The state run 4cfa7b7f left (backlog 74229190, 2026-11-05): the
        run intent and one `get pvc` observation, and no launch intent,
        session or binding."""
        self.mod.save_record(self.mod.run_worker_path(root, run, "intent.json"),
                             {"schema":1,"run":run,"session":name,"local_root":str(local),"source_head":head})
        self.mod.save_record(root / (name + ".launch-" + "0" * 32 + ".json"),
                             {"argv":["get","pvc","-o","json"],"completion":"observed","exit":0,
                              "stdout_base64":base64.b64encode(b'{"items": []}').decode("ascii"),"stderr_base64":""})

    def test_a_run_intent_whose_launch_wrote_nothing_is_admitted_under_that_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            run, name = "11111111-1111-4111-8111-111111111111", "dev-build-6db03a9ae3644f1f"
            self.half_written_admission(root, local, run, name)
            # recover-start answered `[Errno 2] No such file` here. It now
            # names the gap and the exact door that works in this state.
            with self.assertRaises(ValueError) as refused:
                self.mod.recover_start(name, root, local, transport=lambda argv, stdin: self.fail("nothing to observe"))
            message = str(refused.exception)
            self.assertIn("no launch intent", message)
            self.assertIn("nothing was created", message)
            self.assertIn("dev-build ensure-run %s %s --local-root %s" % (run, "a" * 40, local), message)
            allocated, asked = [], []
            def allocate(name, head, tree):
                allocated.append(name)
                session = self.mod.Session(name, "job", "pod", "pod-uid", "container", head, "volume")
                self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
                self.mod.save_record(root / (name + ".binding.json"), {"session":name,"local_root":str(tree),"source_head":head})
            receipt = self.mod.ensure_run(run, "a" * 40, local, root, allocate, inspect=lambda session: None,
                                          head_at=lambda tree: "a" * 40, forge_has=asked.append)
            self.assertEqual(allocated, [name], "the retry allocates once, under the run intent's identity")
            self.assertEqual(asked, ["a" * 40], "and asks the forge first, as any allocation does")
            self.assertEqual((receipt["run"], receipt["session"], receipt["native"]["job"]), (run, name, name))

    def test_a_half_written_admission_is_retried_only_when_the_record_proves_nothing_was_created(self):
        run, name = "11111111-1111-4111-8111-111111111111", "dev-build-6db03a9ae3644f1f"
        never = lambda *args: self.fail("no allocation may be retried here")
        options = {"inspect":lambda session: None, "forge_has":lambda head: None}
        def planted(tmp, extra=None):
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            self.half_written_admission(root, local, run, name)
            if extra:
                extra(root)
            return root, local
        # A launch intent means a create may have happened: still retained.
        with tempfile.TemporaryDirectory() as tmp:
            config = self.config()
            job = self.mod.worker_job(name, "a" * 40, config["worker_image"], config["forge_url"], config["postgres_image"])
            root, local = planted(tmp, lambda root: self.mod.save_record(root / (name + ".intent.json"), {"name":name,"head":"a" * 40,"job":job}))
            with self.assertRaisesRegex(ValueError, "is retained; use `dev-build recover-start"):
                self.mod.ensure_run(run, "a" * 40, local, root, never, head_at=lambda tree: "a" * 40, **options)
        # A receipt that is not a read is a write, whatever else is missing.
        with tempfile.TemporaryDirectory() as tmp:
            root, local = planted(tmp, lambda root: self.mod.save_record(
                root / (name + ".launch-" + "1" * 32 + ".json"), {"argv":["create","-f","-","-o","json"],"completion":"unproven"}))
            with self.assertRaisesRegex(ValueError, "is retained"):
                self.mod.ensure_run(run, "a" * 40, local, root, never, head_at=lambda tree: "a" * 40, **options)
        # The run intent is immutable, so the retry is at the head it names.
        with tempfile.TemporaryDirectory() as tmp:
            root, local = planted(tmp)
            with self.assertRaisesRegex(ValueError, "nothing was created.*%s.*%s" % ("a" * 40, "b" * 40)):
                self.mod.ensure_run(run, "b" * 40, local, root, never, head_at=lambda tree: "b" * 40, **options)

    def test_run_binding_allocates_once_and_stop_uses_its_retained_native_identity_once(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            allocated, stopped, inspected = [], [], []
            def allocate(name, head, tree):
                allocated.append(name)
                session = self.mod.Session(name, "job", "pod", "pod-uid", "container", head, "volume")
                self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
                self.mod.save_record(root / (name + ".binding.json"), {"session":name,"local_root":str(tree),"source_head":head})
            run = "11111111-1111-4111-8111-111111111111"
            options = {"inspect":lambda session: inspected.append(session), "head_at":lambda tree: "a" * 40, "forge_has":lambda head: None}
            receipt = self.mod.ensure_run(run, "a" * 40, local, root, allocate, **options)
            self.assertEqual(self.mod.ensure_run(run, "a" * 40, local, root, allocate, **options), receipt)
            self.assertEqual(len(allocated), 1)
            self.assertEqual(len(inspected), 2, "a retry observes the native worker again")
            def retire(name):
                stopped.append(name)
                return {"state":"retired","job_uid":"job","volume_uid":"volume"}
            first = self.mod.stop_run(run, root, retire)
            self.assertEqual(self.mod.stop_run(run, root, retire), first)
            self.assertEqual(stopped, allocated)

    def test_run_binding_refuses_a_shared_checkout_before_any_allocation(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").mkdir()
            def never(*args):
                self.fail("the shared checkout is not a run worktree")
            with self.assertRaisesRegex(ValueError, "own linked worktree"):
                self.mod.ensure_run("11111111-1111-4111-8111-111111111111", "a" * 40,
                    local, root, never, head_at=lambda tree: "a" * 40, forge_has=lambda head: None)

    # Backlog d3b42c99 (run 719bd0e6, 2026-11-11 17:05Z; 39d806c0, run
    # 98f9bd84, 02:17Z): a worker Pod still Unschedulable on w-1 at the
    # 300 s deadline was given up, its Job retired, and every later
    # --started of that run refused "retirement was requested; no
    # replacement allocated", though the refusal had told the builder to
    # run --started again. 12 of 17 such failure records are from 11-08
    # on. Design 4e79c324 decided the remedy: a re-admission for a cause
    # recorded as `capacity`, after the old Job's retirement is
    # acknowledged by UID, on the same tree, at most twice, each one an
    # append-only `run-worker-<run>.readmit-<n>.json` that stop and the
    # inventory follow to the newest session.
    UNPLACED = {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/6 nodes are available: 1 Insufficient cpu, 5 node(s) didn't match Pod's node affinity/selector."}]}
    RUN = "11111111-1111-4111-8111-111111111111"
    # Copied verbatim from dev-build-37f3138d11f9407b.failure.json,
    # cause_class null (9478bdce): the launch records a scheduler EVENT,
    # not only the PodScheduled condition the first test covered.
    RECORDED_FAILED_SCHEDULING = (
        "FailedScheduling: 0/6 nodes are available: 1 Insufficient cpu, 1 Insufficient memory, "
        "5 node(s) didn't match Pod's node affinity/selector. no new claims to deallocate, "
        "preemption: 0/6 nodes are available: 1 No preemption victims found for incoming pod, "
        "5 Preemption is not helpful for scheduling."
    )

    def run_tree(self, tmp):
        root, local = Path(tmp), Path(tmp) / "tree"
        local.mkdir()
        (local / ".git").write_text("gitdir: fixture\n")
        return root, local

    def unplaced_door(self, root, status=None, retire=None):
        """ensure_run's launch door onto w-1, whose worker Pod never places.

        It is the real launch() against a fake cluster, and the real
        UID-conditioned retirement against a delete that answers Success.
        """
        from unittest.mock import patch
        _, transport, _, _ = self.failing_launch(status or self.UNPLACED)
        deletes = []
        def delete(name, uid, record):
            deletes.append((name, uid))
            return {"kind": "Status", "status": "Success"}
        retire = retire or (lambda session: self.mod.retire_worker(session, root, delete))
        def door(name, head, tree):
            ticks = iter([0, 1, 2] + [400] * 10)
            with patch.object(self.mod.time, "sleep", lambda _: None), patch.object(self.mod.time, "monotonic", lambda: next(ticks)):
                return self.mod.launch(head, self.config(), root, tree, transport=transport, retire=retire,
                                       name=name, print_session=False, node="w-1")
        return door, deletes

    def placed_door(self, root, allocated):
        def door(name, head, tree):
            allocated.append(name)
            session = self.mod.Session(name, "job-" + name, "pod", "pod-uid", "container", head, "volume")
            self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
            self.mod.save_record(root / (name + ".binding.json"), {"session":name,"local_root":str(tree),"source_head":head})
        return door

    def ensure(self, root, local, door, head="a" * 40, asked=None):
        return self.mod.ensure_run(self.RUN, head, local, root, door, inspect=lambda session: None,
                                   head_at=lambda tree: head, forge_has=(asked.append if asked is not None else lambda h: None))

    def test_a_scheduler_room_miss_is_classed_capacity_and_nothing_else_is(self):
        cause = lambda message, reason="Unschedulable": "PodScheduled %s: %s" % (reason, message)
        self.assertEqual(self.mod.launch_cause_class(cause("0/6 nodes are available: 1 Insufficient cpu, 5 node(s) didn't match")), "capacity")
        self.assertEqual(self.mod.launch_cause_class(cause("0/6 nodes are available: 1 Insufficient memory.")), "capacity")
        for other in (cause("0/6 nodes are available: 1 node(s) had volume node affinity conflict."),
                      cause("0/6 nodes are available: 1 Insufficient cpu.", reason="SchedulingGated"),
                      "storage cannot be placed: FailedAttachVolume: volume pvc-1 is not ready for workloads",
                      "published-bootstrap exited 128 (Error)",
                      "worker selected multiple Pods; refusing (RuntimeError) Insufficient cpu"):
            with self.subTest(other=other):
                self.assertIsNone(self.mod.launch_cause_class(other))

    def test_the_recorded_failed_scheduling_event_is_a_capacity_miss(self):
        self.assertEqual(self.mod.launch_cause_class(self.RECORDED_FAILED_SCHEDULING), "capacity")
        self.assertEqual(self.mod.launch_cause_class("FailedScheduling: 0/6 nodes are available: 1 Insufficient memory."), "capacity")
        for other in ("FailedScheduling: 0/6 nodes are available: volume node affinity conflict.",
                      "FailedAttachVolume: Insufficient cpu", "worker waiting: FailedScheduling: Insufficient cpu",
                      "FailedScheduling: Insufficient ephemeral-storage"):
            with self.subTest(other=other):
                self.assertIsNone(self.mod.launch_cause_class(other))

    def test_an_old_null_class_scheduler_failure_readmits_without_rewriting_its_original(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            door, _ = self.unplaced_door(root)
            with self.assertRaises(self.mod.LaunchRefused) as refused:
                self.ensure(root, local, door)
            first = str(refused.exception).split(":")[0]
            path = root / (first + ".failure.json")
            failure = self.mod.load_record(path)
            failure.update(cause=self.RECORDED_FAILED_SCHEDULING, cause_class=None)
            path.write_text(json.dumps(failure))  # Plant the old persisted wire shape, only in this fixture.
            original = path.read_bytes()
            allocated = []
            receipt = self.ensure(root, local, self.placed_door(root, allocated))
            self.assertEqual(receipt["session"], allocated[0])
            self.assertNotEqual(allocated[0], first)
            self.assertEqual(path.read_bytes(), original, "read-time classification preserves the original failure record")
            readmit = self.mod.load_record(self.mod.run_worker_path(root, self.RUN, "readmit-1.json"))
            self.assertEqual((readmit["cause_class"], readmit["cause"]), ("capacity", self.RECORDED_FAILED_SCHEDULING))

    def test_an_explicit_non_capacity_class_is_never_replaced_from_its_prose(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            door, _ = self.unplaced_door(root)
            with self.assertRaises(self.mod.LaunchRefused) as refused:
                self.ensure(root, local, door)
            first = str(refused.exception).split(":")[0]
            path = root / (first + ".failure.json")
            failure = self.mod.load_record(path)
            failure.update(cause=self.RECORDED_FAILED_SCHEDULING, cause_class="storage")
            path.write_text(json.dumps(failure))
            with self.assertRaisesRegex(ValueError, "no replacement allocated"):
                self.ensure(root, local, lambda *args: self.fail("an explicit non-capacity verdict is not reclassified"))

    def test_a_capacity_miss_retires_its_job_and_the_next_started_binds_a_fresh_worker_for_the_same_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            door, deletes = self.unplaced_door(root)
            with self.assertRaises(self.mod.LaunchRefused) as refused:
                self.ensure(root, local, door)
            message = str(refused.exception)
            first = message.split(":")[0]
            self.assertIn("Insufficient cpu", message)
            self.assertIn("capacity", message)
            self.assertIn("once w-1 has room", message)
            self.assertIn("boss dispatch %s --started --local-root %s" % (self.RUN, local), message)
            failure = self.mod.load_record(root / (first + ".failure.json"))
            self.assertEqual(failure["cause_class"], "capacity")
            self.assertEqual(deletes, [(first, "job-uid")], "the Job is still retired, so its volume frees")
            self.assertTrue(self.mod.retirement_requested(root, first))
            allocated, asked = [], []
            receipt = self.ensure(root, local, self.placed_door(root, allocated), head="b" * 40, asked=asked)
            self.assertEqual(len(allocated), 1)
            self.assertNotEqual(allocated[0], first, "a fresh identity: the retired one is never revived")
            self.assertEqual((receipt["run"], receipt["session"], receipt["native"]["job"]), (self.RUN, allocated[0], allocated[0]))
            self.assertEqual(asked, ["b" * 40], "a re-admission asks the forge for its head, as any allocation does")
            readmit = self.mod.load_record(self.mod.run_worker_path(root, self.RUN, "readmit-1.json"))
            self.assertEqual((readmit["replaces"], readmit["session"], readmit["cause_class"]), (first, allocated[0], "capacity"))
            self.assertIn("Insufficient cpu", readmit["cause"])
            self.assertEqual(self.ensure(root, local, self.placed_door(root, allocated), head="b" * 40), receipt)
            self.assertEqual(len(allocated), 1, "a bound re-admission is adopted, never allocated twice")
            stopped = []
            self.mod.stop_run(self.RUN, root, lambda name: stopped.append(name) or {"state": "retired"})
            self.assertEqual(stopped, allocated, "stop follows the chain to the newest session")

    def test_a_run_is_readmitted_for_capacity_at_most_twice_and_then_says_how_to_go_on(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            door, deletes = self.unplaced_door(root)
            for attempt in range(3):
                with self.assertRaisesRegex(self.mod.LaunchRefused, "capacity"):
                    self.ensure(root, local, door)
                if attempt == 1:
                    row = self.mod.owned_runs(root)["runs"][0]
                    self.assertEqual(row["session"], deletes[-1][0], "the inventory follows the chain to the newest session")
            self.assertEqual(len({name for name, _ in deletes}), 3, "three identities, each retired by UID")
            with self.assertRaises(ValueError) as refused:
                self.ensure(root, local, lambda *args: self.fail("past the bound nothing is allocated"))
            message = str(refused.exception)
            self.assertIn("no replacement allocated", message)
            self.assertIn("2 re-admissions", message)
            self.assertIn("dispatch a fresh run", message)
            self.assertFalse(self.mod.run_worker_path(root, self.RUN, "readmit-3.json").exists())

    def test_a_deliberate_stop_or_a_non_capacity_cause_still_refuses_a_replacement(self):
        never = lambda *args: self.fail("no replacement for a deliberate stop or another cause")
        # An admitted worker an operator stopped.
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            allocated = []
            self.ensure(root, local, self.placed_door(root, allocated))
            session = self.mod.Session(**self.mod.load_record(root / (allocated[0] + ".json")))
            self.mod.retire_worker(session, root, lambda name, uid, record: {"kind": "Status", "status": "Success"})
            with self.assertRaisesRegex(ValueError, "retirement was requested; no replacement allocated"):
                self.ensure(root, local, never)
        # A capacity miss whose run was then stopped.
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            door, _ = self.unplaced_door(root)
            with self.assertRaises(self.mod.LaunchRefused):
                self.ensure(root, local, door)
            self.mod.stop_run(self.RUN, root, lambda name: {"state": "retired"})
            with self.assertRaisesRegex(ValueError, "stopped.*no replacement allocated"):
                self.ensure(root, local, never)
        # Storage that cannot be placed is not a capacity miss (d26832f7).
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            status = {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                      "message": "0/6 nodes are available: 1 node(s) had volume node affinity conflict."}]}
            door, _ = self.unplaced_door(root, status)
            with self.assertRaises(self.mod.LaunchRefused) as refused:
                self.ensure(root, local, door)
            self.assertNotIn("has room", str(refused.exception))
            with self.assertRaisesRegex(ValueError, "retirement was requested; no replacement allocated"):
                self.ensure(root, local, never)

    def test_a_capacity_miss_whose_retirement_is_unacknowledged_names_the_stop_first(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = self.run_tree(tmp)
            def refused_delete(name, uid, record):
                return {"kind": "Status", "status": "Failure", "reason": "Conflict"}
            door, _ = self.unplaced_door(root, retire=lambda session: self.mod.retire_worker(session, root, refused_delete))
            with self.assertRaises(self.mod.LaunchRefused) as launch:
                self.ensure(root, local, door)
            first = str(launch.exception).split(":")[0]
            with self.assertRaises(ValueError) as refusal:
                self.ensure(root, local, lambda *args: self.fail("an unacknowledged retirement allocates nothing"))
            self.assertIn("`dev-build stop %s`" % first, str(refusal.exception))
            self.assertFalse(self.mod.run_worker_path(root, self.RUN, "readmit-1.json").exists())

    def test_stop_run_delegates_an_unadmitted_native_launch_to_the_volume_cleanup_door(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            def interrupted(name, head, tree):
                config = self.config()
                job = self.mod.worker_job(name, head, config["worker_image"], config["forge_url"], config["postgres_image"])
                self.mod.save_record(root / (name + ".intent.json"), {"name":name,"head":head,"job":job})
                raise RuntimeError("Job create response unknown after volume admission")
            run = "11111111-1111-4111-8111-111111111111"
            with self.assertRaises(RuntimeError):
                self.mod.ensure_run(run, "a" * 40, local, root, interrupted, head_at=lambda tree: "a" * 40, forge_has=lambda head: None)
            stopped = []
            def release(name):
                stopped.append(name)
                return {"state":"volume ownership handed to garbage collector","gc_observed":False}
            receipt = self.mod.stop_run(run, root, release)
            self.assertEqual(len(stopped), 1, "no Job acknowledgment does not mean no PVC")
            self.assertFalse(receipt["retirement"]["gc_observed"])

    # Design 4e79c324 D5 (backlog d26832f7, 2026-10-29): three of the twenty
    # failure records were the worker bootstrap's own fetch answering
    # `upload-pack: not our ref <sha>`. Run c350a5df's head 27266ec5e
    # existed only in a local worktree, and that one failed admission
    # retired the run for good after spending a 100Gi volume and the 300 s
    # launch deadline. The stub forge is a real bare repository read over
    # file://, so the refusal under test is git's own, not a fixture's
    # spelling of it.
    def stub_forge(self, tmp):
        """A forge holding one pushed commit, and a local commit it lacks."""
        forge, local = Path(tmp) / "forge.git", Path(tmp) / "local"
        git(Path(tmp), "init", "-q", "--bare", str(forge))
        git(forge, "config", "uploadpack.allowFilter", "true")
        git(Path(tmp), "init", "-q", str(local))
        git(local, "commit", "-q", "--allow-empty", "-m", "pushed")
        pushed = git(local, "rev-parse", "HEAD")
        git(local, "push", "-q", forge.as_uri(), "HEAD:refs/heads/main")
        git(local, "commit", "-q", "--allow-empty", "-m", "never pushed")
        unpushed = git(local, "rev-parse", "HEAD")
        token = Path(tmp) / "token"
        token.write_text("fixture-read-token\n")
        return forge, local, pushed, unpushed, token

    def test_the_forge_is_asked_the_bootstraps_own_question_for_the_exact_head(self):
        with tempfile.TemporaryDirectory() as tmp:
            forge, _, pushed, unpushed, token = self.stub_forge(tmp)
            scratch = Path(tmp) / "store"
            scratch.mkdir(mode=0o700)
            receipts = []
            ask = lambda head, url=forge.as_uri(), run=host_git: self.mod.forge_holds(
                head, url, scratch, receipts.append, run=run, token=token)
            self.assertIsNone(ask(pushed), "a head the forge holds admits")
            with self.assertRaises(self.mod.SourceAbsent) as absent:
                ask(unpushed)
            message = str(absent.exception)
            self.assertIn(unpushed, message, "the refusal names the head")
            self.assertIn("not our ref", message, "and what the forge answered")
            self.assertIn("push", message, "and the fix")
            self.assertNotIsInstance(absent.exception, self.mod.ForgeUnreadable)
            # A forge that cannot be read says nothing about the head, so it
            # is a different refusal, never "head missing".
            with self.assertRaises(self.mod.ForgeUnreadable) as dark:
                ask(pushed, url=(Path(tmp) / "no-such-forge.git").as_uri())
            self.assertNotIsInstance(dark.exception, self.mod.SourceAbsent)
            self.assertNotIn("not on the forge", str(dark.exception))
            self.assertIn(pushed, str(dark.exception))
            def times_out(argv, **kwargs):
                if "fetch" in argv:
                    raise subprocess.TimeoutExpired(argv, kwargs.get("timeout"))
                return host_git(argv, **kwargs)
            with self.assertRaises(self.mod.ForgeUnreadable):
                ask(pushed, run=times_out)
            self.assertEqual([p.name for p in scratch.iterdir()], [], "each question leaves no repository behind")
            # The same identity and fetch path as the published bootstrap:
            # its credential helper with this pod's mount of the same Secret,
            # its fetch flags, and the config's forge URL, unchanged.
            fetches = [r["argv"] for r in receipts if "fetch" in r["argv"]]
            self.assertEqual(len(fetches), 4, "every question keeps its receipt")
            bootstrap = self.spec()["spec"]["template"]["spec"]["initContainers"][0]["command"][2]
            for argv in fetches:
                helper = argv[argv.index("credential.helper=") + 2]
                self.assertIn("'" + helper.replace(str(token), "/bootstrap-forge/token") + "'", bootstrap)
                self.assertIn("http.followRedirects=false", argv)
                self.assertIn("--no-tags", argv)
            self.assertEqual(fetches[0][-1], pushed, "the want is the exact head")
            self.assertTrue(all("fixture-read-token" not in json.dumps(r) for r in receipts), "a receipt never carries the token")

    def test_admission_asks_the_forge_before_it_writes_the_run_intent(self):
        with tempfile.TemporaryDirectory() as tmp:
            forge, source, _, unpushed, token = self.stub_forge(tmp)
            root, local = Path(tmp) / "store", Path(tmp) / "tree"
            root.mkdir(mode=0o700)
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            run = "11111111-1111-4111-8111-111111111111"
            allocated = []
            def allocate(name, head, tree):
                allocated.append(name)
                session = self.mod.Session(name, "job", "pod", "pod-uid", "container", head, "volume")
                self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
                self.mod.save_record(root / (name + ".binding.json"), {"session":name,"local_root":str(tree),"source_head":head})
            urls = [(Path(tmp) / "no-such-forge.git").as_uri()]
            options = {"inspect":lambda session: None, "head_at":lambda tree: unpushed,
                       "forge_has":lambda head: self.mod.forge_holds(head, urls[-1], root, lambda receipt: None, run=host_git, token=token)}
            intent = self.mod.run_worker_path(root, run, "intent.json")
            # Forge unreachable: a distinct refusal, and nothing written.
            with self.assertRaises(self.mod.ForgeUnreadable):
                self.mod.ensure_run(run, unpushed, local, root, allocate, **options)
            self.assertFalse(intent.exists(), "an unread forge writes no run intent")
            self.assertEqual(allocated, [])
            # Head absent (run c350a5df): refused before any intent.
            urls.append(forge.as_uri())
            with self.assertRaises(self.mod.SourceAbsent):
                self.mod.ensure_run(run, unpushed, local, root, allocate, **options)
            self.assertFalse(intent.exists(), "a head the forge lacks writes no run intent")
            self.assertEqual(allocated, [], "and spends no allocation")
            self.assertEqual(sorted(p.name for p in root.glob("dev-build-*")), [])
            # Pushed: the same run is still admittable, and admits.
            git(source, "push", "-q", forge.as_uri(), "HEAD:refs/heads/car")
            receipt = self.mod.ensure_run(run, unpushed, local, root, allocate, **options)
            self.assertEqual(len(allocated), 1)
            self.assertEqual(receipt["source_head"], unpushed)
            self.assertEqual(self.mod.load_record(intent)["session"], allocated[0])

    def test_the_controller_reads_the_same_secret_the_bootstrap_mounts(self):
        # A fact that lives twice (CLAUDE.md 9a): the controller's token path
        # is the dev container's mount of the Secret the bootstrap mounts.
        manifest = (Path(__file__).resolve().parents[2] / "infra/cluster/manifests/boss-dev.yaml").read_text()
        import re
        mounts = re.findall(r"- \{name: forge-token, mountPath: (\S+), readOnly: true\}", manifest)
        self.assertEqual(mounts, [str(self.mod.FORGE_READ_TOKEN.parent)])
        self.assertEqual(self.mod.FORGE_READ_TOKEN.name, "token")
        secrets = re.findall(r"- name: forge-token\n\s+secret: \{secretName: (\S+?),", manifest)
        volumes = self.spec()["spec"]["template"]["spec"]["volumes"]
        self.assertEqual(secrets, [v["secret"]["secretName"] for v in volumes if v["name"] == "forge-read"])

    def test_worker_has_no_control_credentials_mounts_or_authority(self):
        job = self.spec()
        self.assertIsNone(self.mod.worker_error(job))
        pod = job["spec"]["template"]["spec"]
        self.assertFalse(pod["automountServiceAccountToken"])
        self.assertFalse(pod["shareProcessNamespace"])
        self.assertNotIn("nodeSelector", pod)
        required = pod["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"]
        self.assertEqual(required, [{"matchExpressions": [{"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"}]}])
        worker = pod["containers"][0]
        self.assertEqual(worker["name"], "worker")
        self.assertTrue(worker["securityContext"]["runAsNonRoot"])
        self.assertFalse(worker["securityContext"]["allowPrivilegeEscalation"])
        self.assertEqual(worker["securityContext"]["capabilities"]["drop"], ["ALL"])
        self.assertEqual(worker["volumeMounts"], [{"name": "workspace", "mountPath": "/workspace"},
                                                  {"name": "workspace", "mountPath": "/tmp", "subPath": "tmp"}])
        self.assertEqual(next(e["value"] for e in worker["env"] if e["name"] == "PATH"), "/workspace/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin")
        self.assertEqual(pod["initContainers"][0]["name"], "published-bootstrap")
        self.assertNotIn("BOSS_ACTOR", {e["name"] for e in worker["env"]})

    def test_any_added_mount_secret_env_or_host_authority_is_refused(self):
        for mutate in (
            lambda p: p.update(hostPID=True),
            lambda p: p.update(hostNetwork=True),
            lambda p: p.update(automountServiceAccountToken=True),
            lambda p: p.update(shareProcessNamespace=True),
            lambda p: p["containers"][0]["volumeMounts"].append(
                {"name": "forge-read", "mountPath": "/etc/forge"}),
            lambda p: p["containers"][0]["env"].append(
                {"name": "BOSS_MACHINE_TOKEN", "value": "fake"}),
            lambda p: p["volumes"].append(
                {"name": "control", "hostPath": {"path": "/work"}}),
            lambda p: p["containers"][0]["securityContext"].update(
                allowPrivilegeEscalation=True),
            lambda p: p["containers"][0].update(command=["bash", "-c", "invented startup"]),
            lambda p: p["containers"][0]["env"][0].update(value="/work/home"),
            lambda p: p["containers"][0].update(envFrom=[{"secretRef": {"name": "fake"}}]),
            lambda p: p["containers"][1].update(envFrom=[{"secretRef": {"name": "fake"}}]),
            lambda p: p["containers"][0].update(lifecycle={"postStart": {"exec": {"command": ["candidate"]}}}),
        ):
            job = self.spec()
            mutate(job["spec"]["template"]["spec"])
            self.assertIsNotNone(self.mod.worker_error(job), job)

    def test_injection_cannot_choose_another_target_or_bootstrap_source(self):
        for name, head, image, url in (
            ("../another", "a" * 40, "registry.invalid/x@sha256:" + "b" * 64, "http://forge.invalid/x.git"),
            ("dev-build-1234567890abcdef", "main;echo bad", "registry.invalid/x@sha256:" + "b" * 64, "http://forge.invalid/x.git"),
            ("dev-build-1234567890abcdef", "a" * 40, "registry.invalid/x:latest", "http://forge.invalid/x.git"),
            ("dev-build-1234567890abcdef", "a" * 40, "registry.invalid/x@sha256:" + "b" * 64, "http://name:password@forge.invalid/x.git"),
        ):
            with self.assertRaises(ValueError):
                self.mod.worker_job(name, head, image, url)

    def test_bootstrap_cannot_be_replaced_with_credential_bearing_candidate_code(self):
        for mutate in (
            lambda c: c.update(command=["bash", "-c", "cat /bootstrap-forge/token"]),
            lambda c: c["securityContext"].update(runAsUser=0),
            lambda c: c["volumeMounts"].append({"name": "workspace", "mountPath": "/control"}),
            lambda c: c.update(envFrom=[{"secretRef": {"name": "machine-token"}}]),
        ):
            job = self.spec()
            mutate(job["spec"]["template"]["spec"]["initContainers"][0])
            self.assertIsNotNone(self.mod.worker_error(job))

    def test_the_bootstrap_clone_carries_the_trunk_and_makes_no_setgid_directory(self):
        # Backlog 12369ed7 (2026-10-22): the pre-flight run in a worker
        # could never be green. Its clone held one fetched commit and no
        # trunk ref, so five baseline lints refused on every branch; and
        # the fsGroup volume root is setgid, which every directory made
        # under it inherited, so mode pins read 02755 for the 0755 they
        # set. The bootstrap itself runs here against a fixture forge,
        # with /workspace and the token mount moved under a scratch root
        # that is setgid the way the volume root is.
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            forge, workspace, token = tmp / "forge", tmp / "workspace", tmp / "token"
            forge.mkdir()
            git(forge, "init", "-q", "-b", "main")
            git(forge, "commit", "-q", "--allow-empty", "-m", "trunk base")
            git(forge, "checkout", "-q", "-b", "car")
            git(forge, "commit", "-q", "--allow-empty", "-m", "the car")
            car = git(forge, "rev-parse", "car")
            git(forge, "checkout", "-q", "main")
            git(forge, "commit", "-q", "--allow-empty", "-m", "trunk moved on")
            trunk = git(forge, "rev-parse", "main")
            token.write_text("fixture\n")
            workspace.mkdir()
            os.chmod(workspace, 0o2775)
            self.assertTrue(os.stat(workspace).st_mode & 0o2000, "the fixture root must be setgid, as the volume root is")
            script = self.spec()["spec"]["template"]["spec"]["initContainers"][0]["command"][2]
            script = script.replace("/bootstrap-forge/token", str(token)).replace("/workspace", str(workspace))
            env = {"PATH": os.path.dirname(shutil.which("git")) + ":/usr/bin:/bin", "TMPDIR": str(tmp)}
            ran = subprocess.run(["/bin/bash", "-c", script, "bootstrap", car, str(forge)],
                                 env=env, capture_output=True)
            self.assertEqual(ran.returncode, 0, ran.stderr.decode())
            source = workspace / "source"
            self.assertEqual(git(source, "rev-parse", "HEAD"), car, "the admitted commit is what is checked out")
            self.assertEqual(git(source, "rev-parse", "refs/remotes/origin/main"), trunk, "the forge's main is the trunk")
            # Read the way the lints read it, not only by name.
            lib = Path(__file__).resolve().parent.parent / "lint/lib/trunk-ref.sh"
            found = subprocess.run(["/bin/bash", "-c", '. "$0" && resolve_trunk_ref fixture', str(lib)],
                                   cwd=source, env={**env, "HOME": str(tmp)}, capture_output=True)
            self.assertEqual((found.returncode, found.stdout.decode().strip()), (0, "origin/main"), found.stderr.decode())
            for made in ("bootstrap", "home", "cargo", "target", "cache", "tmp", "bin", "source"):
                self.assertFalse(os.stat(workspace / made).st_mode & 0o2000, made + " kept the volume's setgid bit")
            scratch = workspace / "tmp" / "a-test-scratch"
            scratch.mkdir()
            os.chmod(scratch, 0o755)
            self.assertEqual(os.stat(scratch).st_mode & 0o7777, 0o755, "a test's 0755 directory reads 0755")
            # Backlog a6d995ae (2026-11-10): the directory the worker
            # mounts as its /tmp is the bootstrap's own, private by an
            # explicit mode rather than by whatever umask the runtime has.
            worker = self.spec()["spec"]["template"]["spec"]["containers"][0]
            private = next(m["subPath"] for m in worker["volumeMounts"] if m["mountPath"] == "/tmp")
            made = os.stat(workspace / private)
            self.assertEqual((made.st_uid, made.st_mode & 0o7777), (os.getuid(), 0o700),
                             "the worker's /tmp must be owned by the bootstrap's uid and private")

    def test_the_bootstrap_starts_over_a_seeds_files_and_trusts_none_of_its_git(self):
        # Backlog db949aee: a worker's volume may be a clone of a seed, which
        # holds main's files, a .git that every build script of main could
        # write, and main's compiled output. Cargo rebuilds what is newer
        # than its output, so a file that did not change keeps its time; and
        # this bootstrap holds the forge token, so no setting of that .git
        # may be read by it.
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            forge, workspace, token = tmp / "forge", tmp / "workspace", tmp / "token"
            forge.mkdir()
            git(forge, "init", "-q", "-b", "main")
            for name in ("same", "changed", "gone"):
                (forge / name).write_text("main\n")
            git(forge, "add", ".")
            git(forge, "commit", "-q", "-m", "main")
            main = git(forge, "rev-parse", "HEAD")
            git(forge, "checkout", "-q", "-b", "car")
            (forge / "changed").write_text("car!\n")
            (forge / "gone").unlink()
            git(forge, "add", "-A")
            git(forge, "commit", "-q", "-m", "the car")
            car = git(forge, "rev-parse", "HEAD")
            token.write_text("fixture\n")
            workspace.mkdir()
            script = self.spec()["spec"]["template"]["spec"]["initContainers"][0]["command"][2]
            script = script.replace("/bootstrap-forge/token", str(token)).replace("/workspace", str(workspace))
            env = {"PATH": os.path.dirname(shutil.which("git")) + ":/usr/bin:/bin", "TMPDIR": str(tmp)}
            def start(head):
                return subprocess.run(["/bin/bash", "-c", script, "bootstrap", head, str(forge)], env=env, capture_output=True)
            first = start(main)
            self.assertEqual((first.returncode, first.stdout.decode().splitlines()[-1]), (0, "start: cold"), first.stderr.decode())
            # The seed is built, and something main compiles wrote what it could.
            source, met = workspace / "source", tmp / "met"
            (workspace / "target/.seed-head").write_text(main + "\n")
            (workspace / "target/compiled").write_text("kept")
            (workspace / "bootstrap/.gitconfig").write_text("[core]\n")
            (source / "stray").write_text("not main's")
            for key, value in (("core.fsmonitor", "touch %s; false" % met), ("url./nowhere/.insteadOf", str(forge)),
                               ("filter.f.smudge", "touch %s; cat" % met), ("filter.f.clean", "touch %s; cat" % met)):
                git(source, "config", key, value)
            (source / ".git/info/attributes").write_text("* filter=f\n")
            for name in ("same", "changed", "gone"):
                os.utime(source / name, (1000, 1000))
            again = start(car)
            self.assertEqual((again.returncode, again.stdout.decode().splitlines()[-1]), (0, "start: warm from " + main), again.stderr.decode())
            self.assertEqual(git(source, "rev-parse", "HEAD"), car)
            self.assertEqual(git(source, "status", "--porcelain", "--ignored"), "", "exactly the car's files")
            self.assertEqual((source / "changed").read_text(), "car!\n")
            self.assertEqual(os.stat(source / "same").st_mtime, 1000, "what the car left alone keeps its time")
            self.assertGreater(os.stat(source / "changed").st_mtime, 1000)
            self.assertFalse(met.exists(), "a command the seed's .git named was run")
            self.assertEqual((workspace / "target/compiled").read_text(), "kept")
            # A kept directory that is a link would lead the writes elsewhere.
            shutil.rmtree(source)
            source.symlink_to(tmp / "elsewhere")
            (tmp / "elsewhere").mkdir()
            self.assertNotEqual(start(car).returncode, 0)
            self.assertEqual(list((tmp / "elsewhere").iterdir()), [])

    def test_the_worker_tmpdir_has_an_ancestry_the_diagnostic_journal_admits(self):
        # Backlog a6d995ae (2026-11-10): the diagnostic journal refuses a
        # directory any ancestor of which another account could replace
        # (boss-cli train/diagnostic_journal.rs, private_directory): group-
        # or other-writable, unless root-owned AND sticky. Every volume
        # root in this Pod is the kubelet's: root-owned, made group-
        # writable and setgid by fsGroup, never sticky — /workspace read
        # 2775 and /tmp 2777 in a live worker — so a TMPDIR under any of
        # them failed 37 boss-cli tests in every worker (run 902c2d55)
        # while the gate, whose /tmp is the image's 1777, was green. The
        # worker's TMPDIR is therefore a subPath mount of a directory the
        # bootstrap made, with only the image's own root above it.
        pod = self.spec()["spec"]["template"]["spec"]
        worker = pod["containers"][0]
        tmpdir = next(e["value"] for e in worker["env"] if e["name"] == "TMPDIR")
        mounts = {m["mountPath"]: m for m in worker["volumeMounts"]}
        self.assertIn(tmpdir, mounts, "TMPDIR %s sits under a volume root the journal refuses" % tmpdir)
        self.assertEqual((mounts[tmpdir]["name"], mounts[tmpdir].get("subPath")), ("workspace", "tmp"),
                         "a whole volume is a kubelet root; TMPDIR must be the bootstrap's own directory")
        from pathlib import PurePosixPath
        under = [str(a) for a in PurePosixPath(tmpdir).parents if str(a) in mounts]
        self.assertEqual(under, [], "TMPDIR has a volume root above it")
        # The init container makes that directory through the same volume.
        init = pod["initContainers"][0]
        self.assertIn({"name": "workspace", "mountPath": "/workspace"}, init["volumeMounts"])

    def shared_tmp_spec(self):
        # The declaration the factory made before backlog a6d995ae, written
        # out here so it is not the code under test describing itself: the
        # whole worker-tmp emptyDir at /tmp, TMPDIR under the volume root,
        # and a bootstrap that sets no mode (digest 3b1b901a, as a live Job
        # carried it).
        job = self.spec()
        pod = job["spec"]["template"]["spec"]
        command = pod["initContainers"][0]["command"]
        command[2] = self.native_shared_tmp_bootstrap()
        self.assertEqual(hashlib.sha256(command[2].encode()).hexdigest(),
                         "3b1b901a9352a960602e7cbf9d2860f405e205a7ba0f5e049a9c8a26d1033194")
        worker = pod["containers"][0]
        worker["volumeMounts"] = [{"name": "workspace", "mountPath": "/workspace"},
                                  {"name": "worker-tmp", "mountPath": "/tmp"}]
        next(e for e in worker["env"] if e["name"] == "TMPDIR")["value"] = "/workspace/tmp"
        pod["volumes"].append({"name": "worker-tmp", "emptyDir": {"sizeLimit": "2Gi"}})
        return job

    def test_a_private_tmp_declaration_needs_a_bootstrap_that_sets_its_mode(self):
        from unittest.mock import patch
        # Review 7fe93840 on car 909a8593: the mounts were judged against
        # the new form and the bootstrap against every digest ever
        # admitted, so a Job whose /tmp is /workspace/tmp was recognised
        # under a bootstrap that never made that directory private.
        private, shared = self.spec(), self.shared_tmp_spec()
        command = lambda job: job["spec"]["template"]["spec"]["initContainers"][0]["command"]
        self.assertIsNone(self.mod.worker_error(private))
        self.assertTrue(self.mod.native_job_matches(private))
        for earlier in (command(shared)[2], self.native_shared_tmp_bootstrap()):
            self.assertIn(hashlib.sha256(earlier.encode()).hexdigest(), self.mod.ADMITTED_WORKER_BOOTSTRAPS)
            forged = copy.deepcopy(private)
            command(forged)[2] = earlier
            self.assertIsNotNone(self.mod.worker_error(forged))
            self.assertFalse(self.mod.native_job_matches(forged))
            # A recorded intent of that shape vouches for nothing either.
            self.assertFalse(self.mod.native_job_matches(forged, copy.deepcopy(forged)))
        # Naming the mode is not setting it, and an unadmitted text that
        # does set it is still unadmitted.
        for text in ("# chmod 00700 /workspace/tmp", "echo chmod 00700 /workspace/tmp", "chmod 00700 /workspace/tmp.d"):
            named = command(shared)[2] + text + "\n"
            forged = copy.deepcopy(private)
            command(forged)[2] = named
            with patch.object(self.mod, "ADMITTED_WORKER_BOOTSTRAPS", frozenset({hashlib.sha256(named.encode()).hexdigest()})):
                self.assertIsNotNone(self.mod.worker_error(forged), text)
        forged = copy.deepcopy(private)
        command(forged)[2] += "true\n"
        self.assertIsNotNone(self.mod.worker_error(forged))
        self.assertFalse(self.mod.native_job_matches(forged))
        for text in (None, 7, [self.mod.PRIVATE_TMP_MODE]):
            command(forged)[2] = text
            self.assertIsNotNone(self.mod.worker_error(forged))
            self.assertFalse(self.mod.native_job_matches(forged))

    def native_shared_tmp_bootstrap(self):
        native = json.loads((Path(__file__).parent / "tests/fixtures/defaulted-dev-job-shared-tmp.json").read_text())
        return native["spec"]["template"]["spec"]["initContainers"][0]["command"][2]

    def test_a_shared_tmp_declaration_is_recognised_whole_or_not_at_all(self):
        # The earlier form is what a worker the previous controller
        # launched still carries (07df587a), and it keeps every limit it
        # had: no field of one form is admitted in the other.
        shared = self.shared_tmp_spec()
        worker = lambda job: job["spec"]["template"]["spec"]["containers"][0]
        self.assertIsNone(self.mod.worker_error(shared))
        self.assertTrue(self.mod.native_job_matches(shared))
        self.assertTrue(self.mod.native_job_matches(shared, copy.deepcopy(shared)))
        self.assertFalse(self.mod.native_job_matches(shared, self.spec()))
        self.assertFalse(self.mod.native_job_matches(self.spec(), copy.deepcopy(shared)))
        for base, other in ((shared, self.spec()), (self.spec(), shared)):
            theirs = other["spec"]["template"]["spec"]
            for take in (
                lambda p: worker(p).update(volumeMounts=worker(other)["volumeMounts"]),
                lambda p: worker(p).update(env=worker(other)["env"]),
                lambda p: p["spec"]["template"]["spec"].update(volumes=theirs["volumes"]),
                lambda p: p["spec"]["template"]["spec"]["initContainers"][0]["command"].__setitem__(
                    2, theirs["initContainers"][0]["command"][2]),
            ):
                hybrid = copy.deepcopy(base)
                take(hybrid)
                self.assertNotEqual(hybrid, base)
                self.assertIsNotNone(self.mod.worker_error(hybrid))
                self.assertFalse(self.mod.native_job_matches(hybrid))
        for widen in (
            lambda p: p.update(hostPID=True),
            lambda p: p.update(automountServiceAccountToken=True),
            lambda p: p["containers"][0]["volumeMounts"].append({"name": "forge-read", "mountPath": "/etc/forge"}),
            lambda p: p["containers"][0]["env"].append({"name": "UNDECLARED", "value": "fake"}),
            lambda p: p["volumes"].append({"name": "control", "hostPath": {"path": "/work"}}),
            lambda p: p["volumes"][-1].update(hostPath={"path": "/work"}),
            lambda p: p["volumes"][-1].update(emptyDir={"sizeLimit": "20Gi"}),
            lambda p: p["containers"][0]["securityContext"].update(allowPrivilegeEscalation=True),
            lambda p: p["initContainers"][0]["volumeMounts"].append({"name": "worker-tmp", "mountPath": "/control"}),
        ):
            changed = copy.deepcopy(shared)
            widen(changed["spec"]["template"]["spec"])
            self.assertIsNotNone(self.mod.worker_error(changed), changed)
            self.assertFalse(self.mod.native_job_matches(changed))

    def test_the_factory_launches_the_private_form_only(self):
        # The earlier form is recognised, never made: no argument a launch
        # passes selects it, and an admitted bootstrap decides its own form.
        private, shared = self.spec(), self.shared_tmp_spec()
        remade = lambda job: self.mod.worker_job(
            job["metadata"]["name"], "a" * 40, "registry.invalid/build@sha256:" + "b" * 64, "http://forge.invalid/owner/repo.git",
            admitted_bootstrap=job["spec"]["template"]["spec"]["initContainers"][0]["command"][2])
        self.assertEqual(remade(private), private)
        self.assertEqual(remade(shared), shared)
        self.assertNotIn("worker-tmp", json.dumps(private))

    def test_admission_defaults_do_not_invalidate_the_declared_boundary(self):
        job = self.spec()
        pod = job["spec"]["template"]["spec"]
        pod["containers"][1]["readinessProbe"].update(timeoutSeconds=1, successThreshold=1, failureThreshold=3)
        for container in pod["containers"] + pod["initContainers"]:
            container.update(terminationMessagePath="/dev/termination-log", terminationMessagePolicy="File")
        self.assertIsNone(self.mod.worker_error(job))

    def test_every_bootstrap_the_factory_launches_is_an_admitted_one(self):
        # Backlog 07df587a (2026-10-22): a bootstrap edit that is not
        # admitted here leaves every live worker unrecognised the moment
        # it lands. Keep the earlier digest beside the new one.
        launched = self.spec()["spec"]["template"]["spec"]["initContainers"][0]["command"][2]
        digest = hashlib.sha256(launched.encode()).hexdigest()
        self.assertIn(digest, self.mod.ADMITTED_WORKER_BOOTSTRAPS,
                      "the worker bootstrap changed: add %s to ADMITTED_WORKER_BOOTSTRAPS in "
                      "infra/dev/dev-build.py and keep the earlier digest there" % digest)

    def test_a_worker_launched_under_an_earlier_admitted_bootstrap_is_still_recognised(self):
        # Backlog 07df587a (2026-10-22): a controller published with a
        # changed bootstrap refused exec into every worker the previous
        # one launched ("worker Job differs from recorded controller
        # intent"), and a-deleted-manifest-leaves-no-object called them
        # undeclared, until each was stopped. The earlier text is made
        # here by appending a line: the shape is what the history holds.
        job = self.spec()
        init = job["spec"]["template"]["spec"]["initContainers"][0]
        earlier = init["command"][2] + "# an earlier controller's bootstrap\n"
        init["command"][2] = earlier
        admitted = frozenset(getattr(self.mod, "ADMITTED_WORKER_BOOTSTRAPS", frozenset()))
        before = getattr(self.mod, "ADMITTED_WORKER_BOOTSTRAPS", None)
        self.mod.ADMITTED_WORKER_BOOTSTRAPS = admitted | {hashlib.sha256(earlier.encode()).hexdigest()}
        try:
            self.assertIsNone(self.mod.worker_error(job))
            self.assertTrue(self.mod.native_job_matches(job))
            self.assertTrue(self.mod.native_job_matches(job, copy.deepcopy(job)))
            # The bootstrap is the only part that may be an earlier one:
            # an admitted bootstrap does not admit a changed mount.
            widened = copy.deepcopy(job)
            widened["spec"]["template"]["spec"]["initContainers"][0]["volumeMounts"].append({"name": "forge-read", "mountPath": "/elsewhere"})
            self.assertFalse(self.mod.native_job_matches(widened))
            # Nor does a recorded intent under one admitted bootstrap
            # vouch for a live Job under another.
            self.assertFalse(self.mod.native_job_matches(self.spec(), copy.deepcopy(job)))
        finally:
            if before is None:
                del self.mod.ADMITTED_WORKER_BOOTSTRAPS
            else:
                self.mod.ADMITTED_WORKER_BOOTSTRAPS = before
        # A bootstrap nobody admitted is still refused.
        self.assertIsNotNone(self.mod.worker_error(job))
        self.assertFalse(self.mod.native_job_matches(job))

    def test_a_worker_launched_under_an_earlier_request_is_still_recognised(self):
        # Backlog 9dda3cad (2026-12-31): the trial of a fifth place makes a
        # worker's request smaller. A request is part of the Job's shape,
        # so without this every worker running when the change lands, and
        # again when it goes back, would refuse exec.
        requests = lambda job: job["spec"]["template"]["spec"]["containers"][0]["resources"]["requests"]
        today = self.spec()
        self.assertEqual(requests(today), {"cpu": "1500m", "memory": "3Gi"})
        self.assertIn({"cpu": "2", "memory": "4Gi"}, self.mod.ADMITTED_WORKER_REQUESTS)
        # Today's own request is listed too, so a car that changes it back
        # still recognises the workers this one launched.
        self.assertIn(requests(today), self.mod.ADMITTED_WORKER_REQUESTS)
        for admitted in self.mod.ADMITTED_WORKER_REQUESTS:
            job = self.spec()
            requests(job).update(admitted)
            self.assertIsNone(self.mod.worker_error(job))
            self.assertTrue(self.mod.native_job_matches(job), admitted)
            self.assertTrue(self.mod.native_job_matches(job, copy.deepcopy(job)), admitted)
            # An intent under one request vouches for no Job under another.
            if admitted != requests(today):
                self.assertFalse(self.mod.native_job_matches(today, copy.deepcopy(job)))
                self.assertFalse(self.mod.native_job_matches(job, copy.deepcopy(today)))
            # The request is the only part that may be an earlier one.
            raised = copy.deepcopy(job)
            raised["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["cpu"] = "8"
            self.assertFalse(self.mod.native_job_matches(raised))
            database = copy.deepcopy(job)
            database["spec"]["template"]["spec"]["containers"][1]["resources"]["requests"]["cpu"] = "1"
            self.assertFalse(self.mod.native_job_matches(database))
        # A request nobody admitted, one mixed from two, and none at all.
        for other in ({"cpu": "1", "memory": "1Gi"}, {"cpu": "2", "memory": "3Gi"}, {"cpu": "1500m"}, {}, None):
            job = self.spec()
            job["spec"]["template"]["spec"]["containers"][0]["resources"]["requests"] = other
            self.assertFalse(self.mod.native_job_matches(job), other)
            self.assertFalse(self.mod.native_job_matches(job, copy.deepcopy(job)), other)

    # Backlog 5608c1a2 (2026-11-08 10:05-10:42Z): a reviewer's worker
    # waited 300 s on the scheduler for w-1 while its run's robot slot was
    # already admitted. The run's claim now draws host:<node> vCPU from its
    # owner's floating share, and the worker goes to the node the claim
    # named — required, not preferred, so the claim and the box agree.
    def pinned_spec(self, node):
        return self.mod.worker_job(
            "dev-build-1234567890abcdef", "a" * 40,
            "registry.invalid/build@sha256:" + "b" * 64,
            "http://forge.invalid/owner/repo.git", node=node,
        )

    def test_a_worker_goes_to_the_node_its_runs_claim_named_and_is_still_recognised(self):
        job = self.pinned_spec("w-1")
        pod = job["spec"]["template"]["spec"]
        required = pod["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"]
        self.assertEqual(required, [{"matchExpressions": [
            {"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"},
            {"key": "kubernetes.io/hostname", "operator": "In", "values": ["w-1"]}]}])
        self.assertEqual(self.mod.job_node(pod), "w-1")
        self.assertIsNone(self.mod.job_node(self.spec()["spec"]["template"]["spec"]))
        self.assertIsNone(self.mod.worker_error(job))
        self.assertTrue(self.mod.native_job_matches(job))
        self.assertTrue(self.mod.native_job_matches(job, copy.deepcopy(job)))
        # A Job pinned elsewhere is not the intent that named w-1.
        self.assertFalse(self.mod.native_job_matches(self.pinned_spec("w-2"), copy.deepcopy(job)))
        for bad in ("W-1", "w 1", "", "-w1", "w-1\n"):
            with self.assertRaises(ValueError):
                self.pinned_spec(bad)

    def run_with(self, claim):
        steps = [{"spec_slug": "briefed", "metadata": {}},
                 {"spec_slug": "building", "metadata": {} if claim is None else {"resource_claim": claim}}]
        return {"id": "ac82e58c-1ac5-4059-a02b-2853754f0f53", "steps": steps}

    def test_the_node_is_read_off_the_runs_building_claim(self):
        claim = {"bill": {"model": "opus", "vcpu": "2.5", "host": {"node": "w-1", "station": "engineering"}},
                 "allocations": [{"pool": "host:w-1", "version": 2, "amount": "2.5"},
                                 {"pool": "robots:opus", "version": 2, "amount": "1"}]}
        self.assertEqual(self.mod.claimed_node(self.run_with(claim)), "w-1")
        self.assertEqual(self.mod.claimed_node({"data": self.run_with(claim)}), "w-1")
        # A run whose claim draws no host (a protocol version billing no
        # vCPU), or holds no claim yet, places as before: no pin.
        self.assertIsNone(self.mod.claimed_node(self.run_with({"bill": {"model": "opus"},
            "allocations": [{"pool": "robots:opus", "version": 2, "amount": "1"}]})))
        self.assertIsNone(self.mod.claimed_node(self.run_with(None)))
        # A claim whose bill and allocation disagree names no node.
        torn = copy.deepcopy(claim)
        torn["bill"]["host"]["node"] = "w-2"
        with self.assertRaises(ValueError):
            self.mod.claimed_node(self.run_with(torn))
        # The read goes through the door; a failed read creates nothing.
        read = lambda path: subprocess.CompletedProcess([path], 0, json.dumps(self.run_with(claim)).encode(), b"")
        self.assertEqual(self.mod.run_claimed_node("ac82e58c-1ac5-4059-a02b-2853754f0f53", read), "w-1")
        failed = lambda path: subprocess.CompletedProcess([path], 7, b"", b"HTTP:000")
        with self.assertRaises(RuntimeError):
            self.mod.run_claimed_node("ac82e58c-1ac5-4059-a02b-2853754f0f53", failed)

    def test_a_bound_worker_is_judged_against_the_node_its_runs_claim_bills(self):
        # Review 593436d2 R1 on backlog 5608c1a2: a worker admitted from a
        # READY, unclaimed run (the launch path's worker, or a --started
        # that asked before it claimed) is unpinned, and a claim landing
        # after it bills host:w-1 wherever the scheduler put the Pod. The
        # binding is now JUDGED against the claim at admission: the box the
        # Pod runs on must be the box the record charged, or nothing is
        # acknowledged and the refusal names the door that retires it.
        with tempfile.TemporaryDirectory() as tmp:
            root, local = Path(tmp), Path(tmp) / "tree"
            local.mkdir()
            (local / ".git").write_text("gitdir: fixture\n")
            name, run = "dev-build-1234567890abcdef", "11111111-1111-4111-8111-111111111111"
            session = self.mod.Session(name, "job", "pod", "pod-uid", "container", "a" * 40, "volume")
            self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
            self.mod.save_record(root / (name + ".binding.json"), {"session":name,"local_root":str(local),"source_head":"a" * 40})
            # The worker was built from the READY/no-claim read, as the
            # allocator builds it: no pin. The claim then named w-1.
            self.assertIsNone(self.mod.job_node(self.spec()["spec"]["template"]["spec"]))
            never = lambda *args: self.fail("a prebound tree must not allocate a second worker")
            on = lambda node: (lambda session: {"spec": {"nodeName": node}} if node else {"spec": {}})
            options = {"head_at":lambda tree: "a" * 40, "forge_has":lambda head: None}
            # The record charged w-1 and the Pod runs on w-2: refused,
            # naming both and the door; no run record or owner is kept.
            with self.assertRaisesRegex(ValueError, "host:w-1 .* runs on w-2") as refused:
                self.mod.ensure_run(run, "a" * 40, local, root, never, inspect=on("w-2"), node="w-1", **options)
            self.assertIn("dev-build stop-run " + run, str(refused.exception))
            self.assertFalse(self.mod.run_worker_path(root, run).exists())
            self.assertFalse((root / (name + ".run-owner.json")).exists())
            # A Pod not yet bound to a node cannot be judged, so it is refused too.
            with self.assertRaisesRegex(ValueError, "could not be read"):
                self.mod.ensure_run(run, "a" * 40, local, root, never, inspect=on(None), node="w-1", **options)
            self.assertFalse(self.mod.run_worker_path(root, run).exists())
            # The box agrees with the record: bound, and the receipt says where.
            receipt = self.mod.ensure_run(run, "a" * 40, local, root, never, inspect=on("w-1"), node="w-1", **options)
            self.assertEqual((receipt["session"], receipt["run"], receipt["node"]), (name, run, "w-1"))
            self.assertEqual(self.mod.ensure_run(run, "a" * 40, local, root, never, inspect=on("w-1"), node="w-1", **options), receipt)
            # A claim drawing no host judges nothing and names no node.
            self.assertNotIn("node", self.mod.ensure_run(run, "a" * 40, local, root, never, inspect=on("w-2"), node=None, **options))

    def test_the_run_bills_the_vcpu_its_worker_requests(self):
        # The fact lives twice (CLAUDE.md 9a): agent-run's building bills
        # what this factory's Pod requests, worker plus its test database.
        import decimal
        import tomllib
        path = Path(__file__).resolve().parents[2] / "infra/platform/workflows/agent-run.toml"
        with open(path, "rb") as handle:
            rows = tomllib.load(handle)["workflow"]
        building = next(s for w in rows if w["kind"] == "agent-run" for s in w["step"] if s["title"] == "building")
        def cpu(text):
            return decimal.Decimal(text[:-1]) / 1000 if text.endswith("m") else decimal.Decimal(text)
        requested = sum(cpu(c["resources"]["requests"]["cpu"]) for c in self.spec()["spec"]["template"]["spec"]["containers"])
        self.assertEqual(decimal.Decimal(building["resources"]["vcpu"]), requested)

    def test_a_profile_the_bill_waives_never_binds_a_worker(self):
        # The other half of the same fact (backlog db88f6a9, CLAUDE.md 9a):
        # the bill charges no vCPU to a run whose profile its
        # `workerless_profiles` names, so that profile must never bind a
        # worker. A worker is bound by `boss dispatch --started
        # --local-root`, which a car-lane run is made to pass and a rules
        # document can instruct; a waived profile is a `step`-lane one
        # whose rules never name that flag. The reviewer is not waivable
        # for that reason: a source review binds a worker for its checks.
        import tomllib
        root = Path(__file__).resolve().parents[2]
        with open(root / "infra/platform/workflows/agent-run.toml", "rb") as handle:
            rows = tomllib.load(handle)["workflow"]
        building = next(s for w in rows if w["kind"] == "agent-run" for s in w["step"] if s["title"] == "building")
        waived = building["resources"].get("workerless_profiles", [])
        self.assertIn("analyst", waived, "the measured case: an analyst run binds no worker")
        for profile in waived:
            document = root / "infra/platform/documents" / (profile + "-rules.md")
            self.assertTrue(document.is_file(), "%s names no rules document" % profile)
            text = document.read_text()
            front = text.split("---", 2)[1]
            self.assertIn("\nlane: step\n", front, "%s is waived but is not a step-lane profile" % profile)
            self.assertNotIn("--local-root", text, "%s is waived but its rules bind a worker" % profile)

    def test_native_api_omits_false_host_namespaces_without_adding_authority(self):
        # Shape observed on the first native worker, 2026-10-14: these
        # non-pointer PodSpec booleans disappear on API serialization.
        job = self.spec()
        pod = job["spec"]["template"]["spec"]
        for field in ("hostNetwork", "hostPID", "hostIPC"):
            pod.pop(field)
        self.assertIsNone(self.mod.worker_error(job))
        for field in ("hostNetwork", "hostPID", "hostIPC"):
            for value in (True, "false", None, 0):
                changed = copy.deepcopy(job)
                changed["spec"]["template"]["spec"][field] = value
                self.assertIsNotNone(self.mod.worker_error(changed), (field, value))
        for field in ("automountServiceAccountToken", "shareProcessNamespace", "enableServiceLinks"):
            changed = copy.deepcopy(job)
            changed["spec"]["template"]["spec"].pop(field)
            self.assertIsNotNone(self.mod.worker_error(changed), field)

    def test_native_namespace_defaults_match_intent_but_changed_authority_does_not(self):
        expected = self.spec()["spec"]["template"]["spec"]
        actual = copy.deepcopy(expected)
        for field in ("hostNetwork", "hostPID", "hostIPC"):
            actual.pop(field)
        self.assertTrue(self.mod.declared_matches(self.mod.observed_pod_spec(actual), expected))
        for field in ("hostNetwork", "hostPID", "hostIPC", "automountServiceAccountToken"):
            for value in (True, "false", None, 0):
                changed = {**actual, field: value}
                self.assertFalse(self.mod.declared_matches(self.mod.observed_pod_spec(changed), expected), (field, value))
        changed = copy.deepcopy(actual)
        changed["containers"][0]["volumeMounts"].append({"name": "forge-read", "mountPath": "/unexpected"})
        self.assertFalse(self.mod.declared_matches(self.mod.observed_pod_spec(changed), expected))

    def recovery_fixture(self, root, mutate=lambda _: None, acknowledged=True, mutate_ack=lambda _: None):
        name = "dev-build-1234567890abcdef"
        intent = self.spec()
        self.mod.save_record(root / (name + ".intent.json"), {"name": name, "head": "a" * 40, "job": intent})
        self.mod.save_record(root / (name + ".volume.json"), {"name": name, "uid": "volume-uid"})
        job = {**copy.deepcopy(intent), "metadata": {**copy.deepcopy(intent["metadata"]), "uid": "job-uid"}}
        pod = {"metadata": {"name": name + "-pod", "namespace": "boss-dev", "uid": "pod-uid", "labels": copy.deepcopy(intent["spec"]["template"]["metadata"]["labels"]), "ownerReferences": [{"kind": "Job", "uid": "job-uid"}]},
               "spec": copy.deepcopy(intent["spec"]["template"]["spec"]),
               "status": {"phase": "Running", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}}], "containerStatuses": [{"name": "worker", "ready": True, "restartCount": 0, "containerID": "container-id", "state": {"running": {}}}, {"name": "postgres", "ready": True, "restartCount": 0, "state": {"running": {}}}]}}
        volume = {"kind": "PersistentVolumeClaim", "metadata": {"name": name, "namespace": "boss-dev", "uid": "volume-uid", "ownerReferences": [{"apiVersion": "batch/v1", "kind": "Job", "name": name, "uid": "job-uid"}]}}
        if acknowledged:
            original = {**copy.deepcopy(job), "kind": "Job"}
            mutate_ack(original)
            self.mod.save_record(root / (name + ".launch-original.json"), {"argv": ["create", "-f", "-", "-o", "json"], "completion": "observed", "exit": 0, "stdout_base64": base64.b64encode(json.dumps(original).encode()).decode()})
        for spec in (job["spec"]["template"]["spec"], pod["spec"]):
            for field in ("hostNetwork", "hostPID", "hostIPC"):
                spec.pop(field)
        originals = {"job": job, "pod": pod, "volume": volume}
        mutate(originals)
        calls = []
        def transport(argv, stdin=None):
            calls.append(argv)
            data = {"job": originals["job"], "pods": {"items": [originals["pod"]]}, "pvc": originals["volume"]}[argv[1]]
            return subprocess.CompletedProcess(argv, 0, json.dumps(data).encode(), b"")
        return name, originals, calls, transport

    def test_recovery_uses_original_creation_uid_without_creating_or_executing(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, _, calls, transport = self.recovery_fixture(root)
            session = self.mod.recover_start(name, root, transport=transport)
            self.assertEqual(session.job_uid, "job-uid")
            self.assertEqual(session.volume_uid, "volume-uid")
            self.assertEqual(session.source_head, "a" * 40)
            self.assertEqual(self.mod.load_record(root / (name + ".json"))["pod_uid"], "pod-uid")
            self.assertEqual([call[:2] for call in calls], [["get", "job"], ["get", "pvc"], ["get", "pods"]])
            self.assertEqual(len(list(root.glob(name + ".recovery-*.json"))), 3)
            with self.assertRaises(ValueError):
                self.mod.recover_start(name, root, transport=transport)
            self.assertEqual(len(calls), 3)

    def test_recovery_and_observation_conserve_fence_labels_and_job_bounds(self):
        cases = [
            ("positive", lambda _: None),
            ("lost fence label", lambda o: o["pod"]["metadata"]["labels"].pop("boss.dev/purpose")),
            ("changed fence label", lambda o: o["pod"]["metadata"]["labels"].update({"boss.dev/purpose": "other"})),
            ("changed session label", lambda o: o["pod"]["metadata"]["labels"].update({"boss.dev/session": "other"})),
            ("changed deadline", lambda o: o["job"]["spec"].update(activeDeadlineSeconds=999999)),
            ("changed retries", lambda o: o["job"]["spec"].update(backoffLimit=6)),
            ("missing deadline", lambda o: o["job"]["spec"].pop("activeDeadlineSeconds")),
            ("changed parallelism", lambda o: o["job"]["spec"].update(parallelism=2)),
        ]
        failures = []
        for label, mutate in cases:
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, objects, calls, transport = self.recovery_fixture(root, mutate)
                refused = False
                try:
                    self.mod.recover_start(name, root, transport=transport)
                except (ValueError, RuntimeError):
                    refused = True
                if refused != (label != "positive"):
                    failures.append((label, "recovery", refused))
                if label != "positive":
                    self.assertEqual((root / (name + ".json")).exists(), not refused)
                def observe_transport(argv, stdin=None):
                    calls.append(argv)
                    value = objects[{"job": "job", "pod": "pod", "pvc": "volume"}[argv[1]]]
                    return subprocess.CompletedProcess(argv, 0, json.dumps(value).encode(), b"")
                session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
                refused = False
                try:
                    self.mod.observe(session, root=root, transport=observe_transport)
                except (ValueError, RuntimeError):
                    refused = True
                if refused != (label != "positive"):
                    failures.append((label, "observation", refused))
                self.assertTrue(all(call[0] == "get" for call in calls))
        self.assertFalse(failures, failures)

    def test_recovery_refuses_unknown_creation_replacement_and_changed_authority(self):
        cases = [
            (False, lambda _: None),
            (True, lambda r: r["job"]["metadata"].update(uid="replacement")),
            (True, lambda r: r["volume"]["metadata"].update(uid="replacement")),
            (True, lambda r: r["volume"]["metadata"].update(ownerReferences=[])),
            (True, lambda r: r["volume"]["metadata"].update(namespace="other")),
            (True, lambda r: r["pod"]["metadata"].update(namespace="other")),
            (True, lambda r: r["pod"]["spec"].update(hostNetwork=True)),
            (True, lambda r: r["pod"]["spec"].pop("automountServiceAccountToken")),
            (True, lambda r: r["pod"]["status"]["containerStatuses"][0].update(restartCount=1)),
            (True, lambda r: r["pod"]["status"]["initContainerStatuses"][0].update(state={"running": {}})),
        ]
        for acknowledged, mutate in cases:
            with self.subTest(acknowledged=acknowledged, mutate=mutate), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, _, calls, transport = self.recovery_fixture(root, mutate, acknowledged)
                with self.assertRaises((ValueError, RuntimeError)):
                    self.mod.recover_start(name, root, transport=transport)
                self.assertFalse((root / (name + ".json")).exists())
                self.assertTrue(all(call[0] == "get" for call in calls))
                if not acknowledged:
                    self.assertEqual(calls, [])

    def test_recovery_requires_original_creation_to_match_the_retained_intent(self):
        for mutate in (
            lambda j: j["spec"]["template"]["spec"]["initContainers"][0]["command"].__setitem__(4, "b" * 40),
            lambda j: j["spec"]["template"]["spec"].update(automountServiceAccountToken=True),
        ):
            with tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, _, calls, transport = self.recovery_fixture(root, mutate_ack=mutate)
                with self.assertRaises(ValueError):
                    self.mod.recover_start(name, root, transport=transport)
                self.assertEqual(calls, [])
                self.assertFalse((root / (name + ".json")).exists())

    def test_recovery_refuses_native_retirement_without_publishing_a_session(self):
        for kind in ("job", "pod", "volume"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                def mutate(objects):
                    objects[kind]["metadata"]["deletionTimestamp"] = "2026-10-14T11:00:00Z"
                name, _, calls, transport = self.recovery_fixture(root, mutate)
                with self.assertRaises((ValueError, RuntimeError)):
                    self.mod.recover_start(name, root, transport=transport)
                self.assertFalse((root / (name + ".json")).exists())
                self.assertTrue(all(call[0] == "get" for call in calls))

    def test_pre_execution_observation_refuses_retiring_resources(self):
        for kind in (None, "job", "pod", "volume"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, objects, calls, _ = self.recovery_fixture(root)
                if kind:
                    objects[kind]["metadata"]["deletionTimestamp"] = "2026-10-14T11:00:00Z"
                def transport(argv, stdin=None):
                    calls.append(argv)
                    value = objects[{"job": "job", "pod": "pod", "pvc": "volume"}[argv[1]]]
                    return subprocess.CompletedProcess(argv, 0, json.dumps(value).encode(), b"")
                session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
                if kind:
                    with self.assertRaises(RuntimeError):
                        self.mod.observe(session, root=root, transport=transport)
                else:
                    self.assertEqual(self.mod.observe(session, root=root, transport=transport), objects["pod"])
                self.assertTrue(all(call[0] == "get" for call in calls))

    def test_recovery_and_session_refuse_extra_container_and_pod_security_authority(self):
        for section, index in (("containers", 0), ("containers", 1), ("initContainers", 0), (None, None)):
            with self.subTest(section=section, index=index), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                def mutate(objects):
                    spec = objects["pod"]["spec"]
                    context = spec["securityContext"] if section is None else spec[section][index]["securityContext"]
                    context["runAsUser" if section is None else "privileged"] = 0 if section is None else True
                name, objects, calls, transport = self.recovery_fixture(root, mutate)
                with self.assertRaises((ValueError, RuntimeError)):
                    self.mod.recover_start(name, root, transport=transport)
                session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
                self.assertIsNotNone(self.mod.session_error(session, objects["pod"]))
                self.assertFalse((root / (name + ".json")).exists())
                self.assertTrue(all(call[0] == "get" for call in calls))

    def test_recovery_refuses_changed_job_template_authority_before_admission(self):
        for section, index in (("containers", 1), ("initContainers", 0)):
            with self.subTest(section=section), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                def mutate(objects):
                    objects["job"]["spec"]["template"]["spec"][section][index]["securityContext"]["privileged"] = True
                name, _, calls, transport = self.recovery_fixture(root, mutate)
                with self.assertRaises(RuntimeError):
                    self.mod.recover_start(name, root, transport=transport)
                self.assertFalse((root / (name + ".json")).exists())
                self.assertTrue(all(call[0] == "get" for call in calls))

    def test_recovery_refuses_malformed_ambiguous_or_retired_creation_before_reads(self):
        for mode in ("malformed", "duplicate", "retired"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, _, calls, transport = self.recovery_fixture(root)
                path = root / (name + ".launch-original.json")
                receipt = self.mod.load_record(path)
                if mode == "malformed":
                    path.unlink()
                    receipt["stdout_base64"] = base64.b64encode(b"[]").decode()
                    self.mod.save_record(path, receipt)
                elif mode == "duplicate":
                    self.mod.save_record(root / (name + ".launch-duplicate.json"), receipt)
                else:
                    self.mod.save_record(root / (name + ".retire-intent.json"), {"job": name})
                with self.assertRaises(ValueError):
                    self.mod.recover_start(name, root, transport=transport)
                self.assertEqual(calls, [])
                self.assertFalse((root / (name + ".json")).exists())

    def test_wrong_uid_restart_and_mutated_mount_refuse_before_exec(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
        job = self.spec()
        pod = {"metadata": {"name": "pod-name", "uid": "pod-uid", "labels": copy.deepcopy(job["spec"]["template"]["metadata"]["labels"]), "ownerReferences": [{"uid": "job-uid", "kind": "Job"}]},
               "spec": copy.deepcopy(job["spec"]["template"]["spec"]),
               "status": {"phase": "Running", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}}], "containerStatuses": [{"name": "worker", "ready": True, "restartCount": 0, "containerID": "container-id", "state": {"running": {}}}, {"name": "postgres", "ready": True, "restartCount": 0, "containerID": "postgres-id", "state": {"running": {}}}]}}
        self.assertIsNone(self.mod.session_error(session, pod))
        for mutate in (
            lambda p: p["metadata"].update(uid="replacement"),
            lambda p: p["metadata"].update(deletionTimestamp="2026-10-14T11:00:00Z"),
            lambda p: p["status"]["containerStatuses"][0].update(restartCount=1),
            lambda p: p["status"]["containerStatuses"][0].update(containerID="replacement"),
            lambda p: p["spec"].update(automountServiceAccountToken=True),
            lambda p: p["status"]["containerStatuses"][1].update(ready=False),
            lambda p: p["status"]["initContainerStatuses"][0].update(state={"running": {}}),
            lambda p: p["status"]["initContainerStatuses"][0].update(restartCount=1),
            lambda p: p["status"].pop("initContainerStatuses"),
        ):
            bad = copy.deepcopy(pod)
            mutate(bad)
            self.assertIsNotNone(self.mod.session_error(session, bad))

    def test_candidate_output_is_inert_and_transport_failure_never_runs_locally(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
        calls = []
        def transport(argv, stdin):
            calls.append((argv, stdin))
            return subprocess.CompletedProcess(argv, 42, b'{"success":true,"command":"touch /control"}', b"lost acknowledgment")
        result = self.mod.worker_exec(session, ["bash", "-c", "candidate command"], b"plain input", transport)
        self.assertEqual(result.returncode, 42)
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][0], ["exec", "-i", "pod-name", "-c", "worker", "--", "bash", "-c", "candidate command"])
        self.assertEqual(calls[0][1], b"plain input")
        self.assertEqual(result.stdout, b'{"success":true,"command":"touch /control"}')

    def test_over_limit_stdin_is_refused_without_execution(self):
        calls = []
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
        with self.assertRaises(ValueError):
            self.mod.worker_exec(session, ["cat"], b"x" * (16 * 1024 * 1024 + 1), lambda *args: calls.append(args))
        self.assertEqual(calls, [])

    def worker_input_with_idle_open_stdin(self, verb, forward):
        # Backlog c0a24b52 (2026-10-17 isolation trial): an agent shell
        # holds stdin open and writes nothing, and `exec` waited for an
        # EOF that never came until the caller's own timeout. The write
        # end stays open in the child for the whole call, as there.
        code = (
            "import importlib.util, os, sys\n"
            "spec = importlib.util.spec_from_file_location('dev_build', sys.argv[1])\n"
            "mod = importlib.util.module_from_spec(spec)\n"
            "spec.loader.exec_module(mod)\n"
            "read, write = os.pipe()\n"
            "data = mod.worker_input(sys.argv[2], sys.argv[3] == 'forward', os.fdopen(read, 'rb'))\n"
            "print(repr(data))\n"
        )
        return subprocess.run(
            [sys.executable, "-I", "-c", code, self.mod.__file__, verb, "forward" if forward else "closed"],
            stdin=subprocess.DEVNULL, capture_output=True, timeout=5, check=False)

    def test_exec_with_an_open_idle_stdin_returns_without_reading_it(self):
        for verb in ("exec", "exec-auto", "get"):
            try:
                result = self.worker_input_with_idle_open_stdin(verb, False)
            except subprocess.TimeoutExpired:
                self.fail(verb + " waited on an open, idle caller stdin")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout, b"b''\n", verb)

    def test_caller_stdin_is_forwarded_only_when_asked_or_for_put(self):
        stream = lambda: __import__("io").BytesIO(b"plain input")
        self.assertEqual(self.mod.worker_input("exec", True, stream()), b"plain input")
        self.assertEqual(self.mod.worker_input("exec-auto", True, stream()), b"plain input")
        self.assertEqual(self.mod.worker_input("put", False, stream()), b"plain input")
        with open(os.devnull, "rb") as nothing:
            self.assertEqual(self.mod.worker_input("exec", False, nothing), b"")
        self.assertEqual(self.mod.worker_input("get", True, stream()), b"")
        parser = self.mod.arguments()
        self.assertTrue(parser.parse_args(["exec", "--stdin", "dev-build-1234567890abcdef", "--", "cat"]).stdin)
        self.assertFalse(parser.parse_args(["exec", "dev-build-1234567890abcdef", "--", "cat"]).stdin)
        self.assertTrue(parser.parse_args(["exec-auto", "--stdin", "--", "cat"]).stdin)
        self.assertFalse(parser.parse_args(["exec-auto", "--", "cat"]).stdin)

    def test_exec_without_stdin_refuses_input_it_would_drop(self):
        # Backlog 056fc8b6 (reviewer run 9bead677 of car 5271ed88): after
        # c0a24b52 closed the worker's stdin, `exec <s> -- bash` with a
        # script on stdin ran NOTHING and exited 0 (python3 -, sh -s and
        # tee the same; tee left an empty file). Input the caller sent
        # and the worker would never see is refused, naming --stdin.
        with tempfile.TemporaryDirectory() as temporary:
            script = Path(temporary) / "script.sh"
            script.write_bytes(b"echo ran\n")
            empty = Path(temporary) / "empty"
            empty.write_bytes(b"")
            for verb, syntax in (("exec-auto", "exec-auto --stdin -- <argv>"),
                                 ("exec", "exec --stdin <session> -- <argv>")):
                with open(script, "rb") as stream, self.assertRaisesRegex(ValueError, syntax):
                    self.mod.worker_input(verb, False, stream)
                read, write = os.pipe()
                os.write(write, b"echo ran\n")
                with os.fdopen(read, "rb") as stream, os.fdopen(write, "wb"):
                    with self.assertRaisesRegex(ValueError, "--stdin.*nothing executed"):
                        self.mod.worker_input(verb, False, stream)
                read, write = os.pipe()
                os.write(write, b"echo ran\n")
                os.close(write)
                with os.fdopen(read, "rb") as stream, self.assertRaisesRegex(ValueError, "--stdin"):
                    self.mod.worker_input(verb, False, stream)
                # Nothing sent: an empty file, /dev/null, a pipe whose
                # writer closed without writing. Each still runs with a
                # closed stdin, as c0a24b52 made it.
                with open(empty, "rb") as stream:
                    self.assertEqual(self.mod.worker_input(verb, False, stream), b"")
                with open(os.devnull, "rb") as stream:
                    self.assertEqual(self.mod.worker_input(verb, False, stream), b"")
                read, write = os.pipe()
                os.close(write)
                with os.fdopen(read, "rb") as stream:
                    self.assertEqual(self.mod.worker_input(verb, False, stream), b"")
                # Asked for, the same input is forwarded whole.
                with open(script, "rb") as stream:
                    self.assertEqual(self.mod.worker_input(verb, True, stream), b"echo ran\n")
        # A stream that cannot be judged without reading it is refused,
        # never read and never dropped.
        with self.assertRaisesRegex(ValueError, "--stdin"):
            self.mod.worker_input("exec", False, __import__("io").BytesIO(b"plain input"))

    def test_a_socket_stdin_is_judged_by_the_bytes_it_holds_not_by_eof(self):
        # Review 42ea788b of car f60b19e3: libuv (Node) gives a child's
        # stdio as a socketpair, and a socket whose peer shut down or
        # closed reports POLLIN with zero bytes to read, so a caller that
        # sent NOTHING was refused 75 as "stdin carries input". Only the
        # bytes actually queued count, as for a pipe.
        import socket
        for verb in ("exec", "exec-auto"):
            for end in ("shutdown", "close", "idle"):
                ours, peer = socket.socketpair()
                with ours, peer, ours.makefile("rb") as stream:
                    if end == "shutdown":
                        peer.shutdown(socket.SHUT_WR)
                    elif end == "close":
                        peer.close()
                    self.assertEqual(self.mod.worker_input(verb, False, stream), b"", (verb, end))
            for end in ("open", "close"):
                ours, peer = socket.socketpair()
                with ours, peer, ours.makefile("rb") as stream:
                    peer.sendall(b"echo ran\n")
                    if end == "close":
                        peer.close()
                    with self.assertRaisesRegex(ValueError, "--stdin.*nothing executed"):
                        self.mod.worker_input(verb, False, stream)

    def test_a_misplaced_stdin_is_refused_by_the_parser(self):
        # After the session, --stdin fell into the worker argv
        # ('--stdin', '--', 'cat') and failed naming a missing executable.
        session = "dev-build-1234567890abcdef"
        for argv in (["exec", session, "--stdin", "--", "cat"], ["exec", session, "--stdin", "cat"]):
            stderr = __import__("io").StringIO()
            with contextlib.redirect_stderr(stderr), self.assertRaises(SystemExit) as refused:
                self.mod.parse_arguments(argv)
            self.assertEqual(refused.exception.code, 2, argv)
            self.assertIn("--stdin goes before the session", stderr.getvalue())
        self.assertTrue(self.mod.parse_arguments(["exec", "--stdin", session, "--", "cat"]).stdin)
        # After --, every word is the worker's, exactly as written.
        self.assertEqual(self.mod.parse_arguments(["exec", session, "--", "printf", "--stdin"]).argv[-2:], ["printf", "--stdin"])

    def test_main_routes_the_callers_stdin_through_worker_input(self):
        # Only the probe's grep held main() to worker_input until 056fc8b6;
        # this drives main() itself with a fake transport.
        import io
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
        saved = (self.mod.kube, self.mod.observe, sys.stdin, sys.stdout, sys.stderr)
        sent = []
        def transport(argv, stdin=None, timeout=None):
            sent.append((argv, stdin))
            return subprocess.CompletedProcess(argv, 0, b"worker out", b"")
        def caller(data):
            read, write = os.pipe()
            if data is not None:
                os.write(write, data)
            os.close(write)
            return io.TextIOWrapper(os.fdopen(read, "rb"))
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            self.mod.save_record(root / (session.job + ".json"), dataclasses.asdict(session))
            self.mod.kube, self.mod.observe = transport, lambda session: None
            try:
                sys.stdout, sys.stderr = io.TextIOWrapper(io.BytesIO()), io.TextIOWrapper(io.BytesIO())
                sys.stdin = caller(b"echo ran\n")
                self.assertEqual(self.mod.main(["exec", "--stdin", session.job, "--", "bash"], root=root), 0)
                # The command runs as its own process group (design 40517105 D2),
                # and its observed end removes the group's record (review 52e8404a).
                command, drop = sent[-2:]
                self.assertEqual(command[0][:6], ["exec", "-i", "pod-name", "-c", "worker", "--"])
                self.assertEqual(command[0][6:10], ["/usr/bin/python3", "-I", "-c", self.mod.GROUP_SCRIPT])
                self.assertEqual((command[0][-1], command[1]), ("bash", b"echo ran\n"))
                self.assertEqual(drop, (["exec", "-i", "pod-name", "-c", "worker", "--", "/usr/bin/python3", "-I", "-c",
                                         self.mod.DROP_SCRIPT, command[0][10]], b""))
                sys.stdin = caller(None)
                self.assertEqual(self.mod.main(["exec", session.job, "--", "true"], root=root), 0)
                self.assertEqual(sent[-2][1], b"")
                sys.stdin = caller(b"echo ran\n")
                calls = len(sent)
                with self.assertRaisesRegex(ValueError, "--stdin"):
                    self.mod.main(["exec", session.job, "--", "bash"], root=root)
                self.assertEqual(len(sent), calls, "refused input never reaches the transport")
                sys.stdin = caller(b"file bytes")
                self.assertEqual(self.mod.main(["put", session.job, "infra/dev/x.py"], root=root), 0)
                self.assertEqual(sent[-1][1], b"file bytes")
            finally:
                self.mod.kube, self.mod.observe, sys.stdin, sys.stdout, sys.stderr = saved

    def test_auto_execution_maps_only_the_bound_source_and_keeps_argv_data(self):
        binding = {"local_root": "/scratch/wt/agent-car"}
        argv = self.mod.bound_argv(binding, "/scratch/wt/agent-car/apps/web", ["/scratch/wt/agent-car/target/debug/boss", "literal;touch /control"])
        self.assertEqual(argv, ["/usr/bin/env", "-C", "/workspace/source/apps/web", "/workspace/source/target/debug/boss", "literal;touch /control"])
        with self.assertRaises(ValueError):
            self.mod.bound_argv(binding, "/work/home", ["bash"])
        with self.assertRaises(ValueError):
            self.mod.bound_argv(binding, "/scratch/wt/agent-car/../other", ["bash"])

    def test_a_cwd_in_a_nested_working_tree_refuses_naming_its_own_binding(self):
        # Backlog f7b43945 (2026-10-21, reviewer runs b52acf3f and
        # 0e001103): with only the shared checkout bound, a worktree under
        # its .claude/worktrees chose the checkout's binding as its nearest
        # ancestor and was mapped to /workspace/source/.claude/worktrees/<n>,
        # which the worker never holds (its source is the checkout's own
        # commit), so env died with exit 125 before cargo started.
        with tempfile.TemporaryDirectory() as tmp:
            checkout = Path(tmp) / "boss"
            review = checkout / ".claude" / "worktrees" / "review-x"
            (review / "crates").mkdir(parents=True)
            (review / ".git").write_text("gitdir: %s\n" % (checkout / ".git" / "worktrees" / "review-x"))
            (checkout / "apps" / "web").mkdir(parents=True)
            binding = {"session": "dev-build-" + "a" * 16, "local_root": str(checkout)}
            # A directory of the bound tree itself still maps.
            self.assertEqual(self.mod.bound_argv(binding, str(checkout / "apps" / "web"), ["bash"]),
                             ["/usr/bin/env", "-C", "/workspace/source/apps/web", "bash"])
            for cwd in (review, review / "crates"):
                with self.subTest(cwd=cwd):
                    with self.assertRaisesRegex(ValueError, "the worker does not hold it") as refused:
                        self.mod.bound_argv(binding, str(cwd), ["bash"])
                    message = str(refused.exception)
                    self.assertIn("dev-build start", message)
                    self.assertIn("--local-root %s" % review, message)
                    self.assertIn(binding["session"], message)
                    self.assertIn("nothing executed", message)
            # A program inside the nested tree, named from the bound tree,
            # would map to the same absent path.
            with self.assertRaisesRegex(ValueError, "--local-root %s" % review):
                self.mod.bound_argv(binding, str(checkout), [str(review / "infra" / "dev" / "wt-cargo")])
            # A nested clone (a .git directory, not a file) is another tree too.
            clone = checkout / "vendor" / "clone"
            (clone / ".git").mkdir(parents=True)
            with self.assertRaisesRegex(ValueError, "--local-root %s" % clone):
                self.mod.bound_argv(binding, str(clone), ["bash"])

    def test_the_nearest_live_binding_owns_a_nested_worktree(self):
        # Backlog 7dd185c6: the shared checkout /work/boss carries a binding
        # for the doors run from it, and every Claude Code builder worktree
        # nests under /work/boss/.claude/worktrees/<id>. The first isolated
        # build after re-activation on 2026-10-19 was refused because both
        # matched and the door demanded exactly one.
        checkout = {"session": "dev-build-" + "a" * 16, "local_root": "/work/boss"}
        nested = {"session": "dev-build-" + "b" * 16, "local_root": "/work/boss/.claude/worktrees/agent-x"}
        other = {"session": "dev-build-" + "c" * 16, "local_root": "/work/wt/agent-y"}
        never = lambda b: False
        pick = self.mod.nearest_binding
        self.assertIs(pick([checkout, nested, other], "/work/boss/.claude/worktrees/agent-x/crates", never), nested)
        self.assertIs(pick([checkout, nested, other], "/work/boss/infra", never), checkout)
        self.assertIs(pick([checkout, nested, other], "/work/wt/agent-y", never), other)
        # Two live bindings on the SAME root are still ambiguous.
        twin = dict(checkout, session="dev-build-" + "d" * 16)
        with self.assertRaisesRegex(ValueError, "no unique controller-owned worker binding"):
            pick([checkout, twin], "/work/boss/infra", never)
        # No binding owns the source at all.
        with self.assertRaisesRegex(ValueError, "no unique controller-owned worker binding"):
            pick([checkout, nested], "/scratch/elsewhere", never)
        # A retired checkout binding no longer counts against the nested one...
        retired_checkout = lambda b: b is checkout
        self.assertIs(pick([checkout, nested], "/work/boss/.claude/worktrees/agent-x", retired_checkout), nested)
        self.assertIs(pick([checkout, nested], "/work/boss", lambda b: b is nested), checkout)
        # ...but a retired NESTED binding never falls through to the parent
        # checkout's worker, whose source does not hold the worktree.
        with self.assertRaisesRegex(ValueError, "no unique controller-owned worker binding"):
            pick([checkout, nested], "/work/boss/.claude/worktrees/agent-x", lambda b: b is nested)

    def test_checkout_expiry_renews_once_and_resumes_after_interruption(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = self.mod.Session("dev-build-" + "a" * 16, "old-uid", "old-pod", "pod-uid", "container", "a" * 40)
            binding = {"session": old.job, "local_root": "/work/boss", "source_head": old.source_head}
            self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
            self.mod.save_record(root / (old.job + ".binding.json"), binding)
            calls = []
            def read(argv):
                calls.append(argv)
                if argv[:2] == ["get", "deployment"]:
                    return {"kind": "Deployment", "metadata": {"name": "boss-dev", "namespace": "boss-dev", "uid": "dev-uid"}}
                return {"kind": "JobList", "metadata": {}, "items": []}
            def retire(session):
                calls.append(("retire", session.job, session.job_uid))
                self.mod.save_record(root / (session.job + ".retire-intent.json"), {"session": self.mod.asdict(session)})
                self.mod.save_record(root / (session.job + ".retired.json"), {"session": self.mod.asdict(session)})
            attempts = []
            def allocate(name, head, local):
                attempts.append(name)
                if len(attempts) == 1:
                    raise RuntimeError("storage budget temporarily refused")
                new = self.mod.Session(name, "new-uid", "new-pod", "new-pod-uid", "container", head)
                self.mod.save_record(root / (name + ".json"), self.mod.asdict(new))
                self.mod.save_record(root / (name + ".binding.json"), {"session": name, "local_root": str(local), "source_head": head})
            def invoke():
                return self.mod.checkout_worker("/work/boss", root, read, retire, allocate,
                    lambda *args: self.fail("unacknowledged allocation must not recover"), lambda path: "b" * 40)
            with self.assertRaisesRegex(RuntimeError, "renew-checkout.*storage budget"):
                invoke()
            renewed = invoke()
            self.assertEqual(attempts[0], attempts[1], "retry retains the admitted renewal identity")
            self.assertEqual(renewed["source_head"], "b" * 40)
            self.assertEqual(sum(isinstance(c, tuple) and c[0] == "retire" for c in calls), 1)
            self.assertEqual(renewed["local_root"], "/work/boss")

    def test_checkout_retries_a_retired_replacement_with_a_fresh_identity(self):
        # Review 8ecbcd44: real launch saves its intent BEFORE scheduling,
        # and give_up records retirement before raising LaunchRefused.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = self.mod.Session("dev-build-" + "a" * 16, "old-uid", "pod", "pod-uid", "container", "a" * 40)
            self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
            self.mod.save_record(root / (old.job + ".binding.json"),
                                 {"session": old.job, "local_root": "/work/boss", "source_head": old.source_head})
            attempts = []
            def read(argv):
                if argv[:2] == ["get", "deployment"]:
                    return {"kind": "Deployment", "metadata": {"name": "boss-dev", "namespace": "boss-dev", "uid": "dev-uid"}}
                return {"kind": "JobList", "items": []}
            def retire(session):
                for suffix in (".retire-intent.json", ".retired.json"):
                    path = root / (session.job + suffix)
                    if not path.exists():
                        self.mod.save_record(path, {"session": self.mod.asdict(session)})
            def allocate(name, head, local):
                attempts.append(name)
                new = self.mod.Session(name, "uid-" + name, "pod", "pod-uid", "container", head)
                if len(attempts) <= 2:
                    self.mod.save_record(root / (name + ".intent.json"), {"name": name, "head": head})
                    retire(new)
                    raise self.mod.LaunchRefused("replacement scheduling refused after intent was saved")
                self.mod.save_record(root / (name + ".json"), self.mod.asdict(new))
                self.mod.save_record(root / (name + ".binding.json"),
                                     {"session": name, "local_root": str(local), "source_head": head})
            def invoke():
                return self.mod.checkout_worker("/work/boss", root, read, retire, allocate,
                    lambda name, local: self.mod.recover_start(name, root, local), lambda local: "b" * 40)
            for _ in range(2):
                with self.assertRaisesRegex(RuntimeError, "replacement scheduling refused"):
                    invoke()
            renewed = invoke()
            self.assertEqual(len(set(attempts)), 3, "each acknowledged retired launch needs a fresh identity")
            self.assertEqual(renewed["session"], attempts[-1])
            abandoned = list(root.glob("*.abandoned.json"))
            self.assertEqual(len(abandoned), 2)
            self.assertTrue(all(self.mod.load_record(p).get("cause") for p in abandoned))

    def test_a_live_manual_checkout_binding_supersedes_an_unacknowledged_replacement(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = self.mod.Session("dev-build-" + "a" * 16, "old-uid", "pod", "pod-uid", "container", "a" * 40)
            self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
            self.mod.save_record(root / (old.job + ".binding.json"),
                                 {"session": old.job, "local_root": "/work/boss", "source_head": old.source_head})
            declared = self.spec()
            manual_name = declared["metadata"]["name"]
            manual = self.mod.Session(manual_name, "manual-uid", "pod", "pod-uid", "container", "a" * 40)
            native = copy.deepcopy(declared)
            native["metadata"]["uid"] = manual.job_uid
            installed = []
            def read(argv):
                if argv[:2] == ["get", "deployment"]:
                    return {"kind": "Deployment", "metadata": {"name": "boss-dev", "namespace": "boss-dev", "uid": "dev-uid"}}
                return {"kind": "JobList", "items": [native] if installed else []}
            def retire(session):
                self.mod.save_record(root / (session.job + ".retire-intent.json"), {"session": self.mod.asdict(session)})
                self.mod.save_record(root / (session.job + ".retired.json"), {"session": self.mod.asdict(session)})
            def allocate(name, head, local):
                self.mod.save_record(root / (name + ".intent.json"), {"name": name, "head": head})
                raise RuntimeError("Job create outcome unknown; no blind retry")
            def invoke():
                return self.mod.checkout_worker("/work/boss", root, read, retire, allocate,
                    lambda name, local: self.mod.recover_start(name, root, local), lambda local: "a" * 40)
            with self.assertRaisesRegex(RuntimeError, "Job create outcome unknown"):
                invoke()
            # An unknown create alone still grants no second allocation.
            with self.assertRaises(RuntimeError):
                invoke()
            installed.append(manual_name)
            binding = {"session": manual_name, "source_head": manual.source_head, "local_root": "/work/boss"}
            self.mod.save_record(root / (manual_name + ".json"), self.mod.asdict(manual))
            self.mod.save_record(root / (manual_name + ".binding.json"), binding)
            self.mod.save_record(root / (manual_name + ".intent.json"), {"name": manual_name, "head": manual.source_head, "job": declared})
            self.assertEqual(invoke(), binding)
            completed = list(root.glob("checkout-renewal-*.complete.json"))
            self.assertEqual(len(completed), 1)
            self.assertTrue(self.mod.load_record(completed[0])["superseded"])

    def test_checkout_unknown_create_releases_only_through_the_bounded_stop_door(self):
        for release_ok in (False, True):
            with self.subTest(release_ok=release_ok), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                old = self.mod.Session("dev-build-" + "a" * 16, "uid", "pod", "pod-uid", "container", "a" * 40)
                self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
                self.mod.save_record(root / (old.job + ".binding.json"),
                    {"session": old.job, "local_root": "/work/boss", "source_head": old.source_head})
                attempts, releases = [], []
                def read(argv):
                    if argv[:2] == ["get", "deployment"]:
                        return {"kind": "Deployment", "metadata": {"name": "boss-dev", "namespace": "boss-dev", "uid": "dev-uid"}}
                    return {"kind": "JobList", "items": []}
                def retire(session):
                    for suffix in (".retire-intent.json", ".retired.json"):
                        self.mod.save_record(root / (session.job + suffix), {"session": self.mod.asdict(session)})
                def allocate(name, head, local):
                    attempts.append(name)
                    if len(attempts) == 1:
                        self.mod.save_record(root / (name + ".intent.json"), {"name": name, "head": head, "job": self.spec()})
                        raise RuntimeError("Job create outcome unknown")
                    new = self.mod.Session(name, "new-uid", "pod", "pod-uid", "container", head)
                    self.mod.save_record(root / (name + ".json"), self.mod.asdict(new))
                    self.mod.save_record(root / (name + ".binding.json"),
                        {"session": name, "local_root": str(local), "source_head": head})
                def release(name):
                    releases.append(name)
                    if not release_ok:
                        raise RuntimeError("bounded stop could not prove Job absence")
                    return {"state": "volume released to garbage collection", "name": name}
                def invoke():
                    return self.mod.checkout_worker("/work/boss", root, read, retire, allocate,
                        lambda name, local: (_ for _ in ()).throw(self.mod.NoJobAcknowledged("original Job creation is unknown")),
                        lambda local: "a" * 40, release_failed=release)
                with self.assertRaisesRegex(RuntimeError, "Job create outcome unknown"):
                    invoke()
                if release_ok:
                    self.assertNotEqual(invoke()["session"], attempts[0])
                    self.assertEqual(len(attempts), 2)
                else:
                    with self.assertRaisesRegex(RuntimeError, "could not prove Job absence"):
                        invoke()
                    self.assertEqual(len(attempts), 1, "an uncertain Job never permits blind allocation")
                self.assertEqual(releases, attempts[:1])

    def test_checkout_renewal_never_claims_a_builder_or_foreign_job(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            forbidden = lambda *args: self.fail("no native effect is authorized")
            self.assertIsNone(self.mod.checkout_worker("/work/wt/agent-a", root, forbidden, forbidden, forbidden, forbidden, forbidden))
            old = self.mod.Session("dev-build-" + "a" * 16, "old-uid", "pod", "pod-uid", "container", "a" * 40)
            self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
            self.mod.save_record(root / (old.job + ".binding.json"), {"session": old.job, "local_root": "/work/boss", "source_head": old.source_head})
            def foreign(argv):
                return {"kind": "JobList", "items": [{"metadata": {"name": old.job, "namespace": "boss-dev", "uid": "foreign"}}]}
            with self.assertRaisesRegex(RuntimeError, "checkout worker.*identity") as refused:
                self.mod.checkout_worker("/work/boss", root, foreign, forbidden, forbidden, forbidden, forbidden)
            self.assertNotIn("renew-checkout", str(refused.exception))

    def test_checkout_running_worker_is_kept_and_deadline_is_the_only_terminal_trigger(self):
        for reason in (None, "BackoffLimitExceeded", "DeadlineExceeded"):
            with self.subTest(reason=reason), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                job = self.spec()
                name = job["metadata"]["name"]
                declared = copy.deepcopy(job)
                job["metadata"]["uid"] = "job-uid"
                session = self.mod.Session(name, "job-uid", "pod", "pod-uid", "container", "a" * 40)
                binding = {"session": name, "source_head": session.source_head, "local_root": "/work/boss"}
                self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
                self.mod.save_record(root / (name + ".binding.json"), binding)
                self.mod.save_record(root / (name + ".intent.json"), {"name": name, "head": session.source_head, "job": declared})
                if reason:
                    job["status"] = {"conditions": [{"type": "Failed", "status": "True", "reason": reason}]}
                calls = []
                def read(argv):
                    calls.append(argv)
                    if argv[:2] == ["get", "jobs"]:
                        return {"kind": "JobList", "items": [job]}
                    raise RuntimeError("positive control deliberately refused")
                forbidden = lambda *args: self.fail("no replacement without complete expiry evidence")
                if reason == "DeadlineExceeded":
                    with self.assertRaisesRegex(RuntimeError, "positive control deliberately refused") as refused:
                        self.mod.checkout_worker("/work/boss", root, read, forbidden, forbidden, forbidden, forbidden)
                    self.assertNotIn("renew-checkout", str(refused.exception))
                    self.assertEqual(len(calls), 2)
                else:
                    self.assertEqual(self.mod.checkout_worker("/work/boss", root, read, forbidden, forbidden, forbidden, forbidden), binding)
                    self.assertEqual(len(calls), 1)
                self.assertEqual(calls[0], ["get", "jobs", "--field-selector", "metadata.name=" + name],
                                 "each checkout use observes only its own native Job")

    def test_checkout_unknown_or_partial_observation_never_retires_or_allocates(self):
        cases = [{}, {"kind": "JobList", "items": [], "metadata": {"continue": "next"}},
                 {"kind": "JobList", "items": [{}]}, {"kind": "JobList", "items": []}]
        for answer in cases:
            with self.subTest(answer=answer), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                old = self.mod.Session("dev-build-" + "a" * 16, "uid", "pod", "pod-uid", "container", "a" * 40)
                self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
                self.mod.save_record(root / (old.job + ".binding.json"), {"session": old.job, "source_head": old.source_head, "local_root": "/work/boss"})
                forbidden = lambda *args: self.fail("unknown observations authorize no effects")
                with self.assertRaisesRegex(RuntimeError, "checkout worker") as refused:
                    self.mod.checkout_worker("/work/boss", root, lambda argv: answer, forbidden, forbidden, forbidden, forbidden)
                self.assertNotIn("renew-checkout", str(refused.exception))
                self.assertFalse(list(root.glob("checkout-renewal-*.json")))

    def test_checkout_unacknowledged_retirement_cannot_allocate_a_replacement(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = self.mod.Session("dev-build-" + "a" * 16, "uid", "pod", "pod-uid", "container", "a" * 40)
            self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
            self.mod.save_record(root / (old.job + ".binding.json"), {"session": old.job, "source_head": old.source_head, "local_root": "/work/boss"})
            calls = []
            def read(argv):
                if argv[:2] == ["get", "jobs"]:
                    return {"kind": "JobList", "items": []}
                return {"kind": "Deployment", "metadata": {"name": "boss-dev", "namespace": "boss-dev", "uid": "known-dev"}}
            with self.assertRaisesRegex(RuntimeError, "renew-checkout.*retirement"):
                self.mod.checkout_worker("/work/boss", root, read, lambda session: None,
                    lambda *args: calls.append(args), lambda *args: None, lambda path: "a" * 40)
            self.assertEqual(calls, [], "unacknowledged retirement must not authorize allocation")

    def test_renew_checkout_cli_uses_the_native_controller_and_rejects_a_builder_cwd(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = self.mod.Session("dev-build-" + "a" * 16, "uid", "pod", "pod-uid", "container", "a" * 40)
            self.mod.save_record(root / (old.job + ".json"), self.mod.asdict(old))
            self.mod.save_record(root / (old.job + ".binding.json"), {"session": old.job, "source_head": old.source_head, "local_root": "/work/boss"})
            real_load = self.mod.load_record
            def load(value):
                return {} if value.name == "config.json" else real_load(value)
            def read(argv, **kwargs):
                if argv in (["get", "jobs", "--field-selector", "metadata.name=" + old.job], ["get", "jobs", "-l", "app=check-lane"]):
                    return {"kind": "List", "items": [], "metadata": {"resourceVersion": ""}}
                self.assertEqual(argv, ["get", "deployment", "boss-dev"])
                return {"kind": "Deployment", "metadata": {"name": "boss-dev", "namespace": "boss-dev", "uid": "dev-uid"}}
            def retire(session):
                self.assertEqual(session, old)
                self.mod.save_record(root / (old.job + ".retired.json"), {"session": self.mod.asdict(old)})
            def launch(head, config, store, local, **kwargs):
                self.assertEqual((head, store, str(local)), ("b" * 40, root, "/work/boss"))
                name = kwargs["name"]
                session = self.mod.Session(name, "new-uid", "new-pod", "new-pod-uid", "container", head)
                self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
                self.mod.save_record(root / (name + ".binding.json"), {"session": name, "source_head": head, "local_root": str(local)})
                return name
            with patch.object(self.mod, "load_record", side_effect=load), \
                 patch.object(self.mod, "kube_json", side_effect=read), patch.object(self.mod, "lifecycle_retire", return_value=retire), \
                 patch.object(self.mod, "launch", side_effect=launch) as launched, \
                 patch.object(self.mod, "check_hosts", return_value=("w-1",)), \
                 patch.object(self.mod, "source_head", return_value="b" * 40), \
                 patch.object(self.mod.os, "getcwd", return_value="/work/boss"):
                self.assertEqual(self.mod.main(["renew-checkout"], root=root), 0)
                self.assertEqual(launched.call_count, 1)
            with patch.object(self.mod.os, "getcwd", return_value="/work/wt/agent-car"):
                with self.assertRaisesRegex(ValueError, "only for the exact shared checkout"):
                    self.mod.main(["renew-checkout"], root=root)

    def test_explicit_checkout_renewal_refuses_an_unchanged_healthy_binding(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            declared = self.spec()
            name = declared["metadata"]["name"]
            session = self.mod.Session(name, "uid", "pod", "pod-uid", "container", "a" * 40)
            self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
            self.mod.save_record(root / (name + ".binding.json"), {"session": name, "local_root": "/work/boss", "source_head": session.source_head})
            self.mod.save_record(root / (name + ".intent.json"), {"name": name, "head": session.source_head, "job": declared})
            job = copy.deepcopy(declared)
            job["metadata"]["uid"] = session.job_uid
            with patch.object(self.mod, "load_record", wraps=self.mod.load_record) as loaded, \
                 patch.object(self.mod, "kube_json", return_value={"kind": "JobList", "items": [job]}), \
                 patch.object(self.mod.os, "getcwd", return_value="/work/boss"):
                original = loaded._mock_wraps
                loaded.side_effect = lambda p: {} if p.name == "config.json" else original(p)
                with self.assertRaisesRegex(RuntimeError, "no renewal:.*not expired or absent"):
                    self.mod.main(["renew-checkout"], root=root)

    def test_checkout_execution_failure_names_renewal_only_for_native_expiry_or_absence(self):
        from unittest.mock import patch
        declared = self.spec()
        name = declared["metadata"]["name"]
        session = self.mod.Session(name, "uid", "pod", "pod-uid", "container", "a" * 40)
        binding = {"session": name, "local_root": "/work/boss", "source_head": session.source_head}
        for reason in (None, "BackoffLimitExceeded", "DeadlineExceeded", "absent", "unknown"):
            with self.subTest(reason=reason):
                job = copy.deepcopy(declared)
                job["metadata"]["uid"] = session.job_uid
                if reason:
                    job["status"] = {"conditions": [{"type": "Failed", "status": "True", "reason": reason}]}
                def read(argv, **kwargs):
                    if argv[:2] == ["get", "deployment"]:
                        return {"kind": "Deployment", "metadata": {"name": "boss-dev", "namespace": "boss-dev", "uid": "dev-uid"}}
                    return {} if reason == "unknown" else {"kind": "JobList", "items": [] if reason == "absent" else [job]}
                with patch.object(self.mod, "observed_exec", side_effect=RuntimeError("original execution cause")), \
                     patch.object(self.mod, "kube_json", side_effect=read):
                    with self.assertRaises(RuntimeError) as raised:
                        self.mod.bound_exec(binding, session, ["/usr/bin/true"], None, lambda *a: None, lambda *a: None, lambda *a: None)
                self.assertIn("original execution cause", str(raised.exception))
                self.assertEqual("renew-checkout" in str(raised.exception), reason in ("DeadlineExceeded", "absent"))

    def test_shared_checkout_refuses_even_with_a_legacy_binding_before_native_reads(self):
        import io
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            declared = self.spec()
            name = declared["metadata"]["name"]
            session = self.mod.Session(name, "uid", "expired-pod", "pod-uid", "container", "a" * 40)
            self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
            self.mod.save_record(root / (name + ".binding.json"), {"session": name, "source_head": session.source_head, "local_root": "/work/boss"})
            self.mod.save_record(root / (name + ".intent.json"), {"name": name, "head": session.source_head, "job": declared})
            job = copy.deepcopy(declared)
            job["metadata"]["uid"] = session.job_uid
            real_load, real_main = self.mod.load_record, self.mod.main
            def load(value):
                return {} if value.name == "config.json" else real_load(value)
            stderr = io.StringIO()
            reads = []
            def observation(argv, **kwargs):
                reads.append(argv)
                current = copy.deepcopy(job)
                if len(reads) > 1:
                    current["status"] = {"conditions": [{"type": "Failed", "status": "True", "reason": "DeadlineExceeded"}]}
                return {"kind": "List", "items": [current]}
            with patch.object(self.mod, "load_record", side_effect=load), \
                 patch.object(self.mod, "kube_json", side_effect=observation), \
                 patch.object(self.mod, "source_head", return_value=session.source_head), \
                 patch.object(self.mod, "follow", return_value=(session.source_head, session.source_head)), \
                 patch.object(self.mod, "edit_level_hand_in", return_value=[]), \
                 patch.object(self.mod, "observed_exec", side_effect=RuntimeError("pods expired-pod not found")), \
                 patch.object(self.mod.os, "getcwd", return_value="/work/boss"), \
                 patch.object(sys, "stderr", stderr), \
                 patch.object(self.mod, "main", side_effect=lambda: real_main(["exec-auto", "--", "/usr/bin/true"], root=root)):
                self.assertEqual(self.mod.cli(), 75)
            self.assertIn("shared checkout refuses exec-auto", stderr.getvalue())
            self.assertEqual(reads, [], "legacy bindings cannot silently renew or execute")

    def test_stale_source_binding_refuses_before_any_worker_execution(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod", "pod-uid", "container-id", "a" * 40)
        binding = {"session": session.job, "local_root": "/scratch/wt/agent-car", "source_head": "a" * 40}
        self.mod.check_binding(binding, session, "a" * 40)
        for wrong in ("b" * 40, "not-a-commit"):
            with self.assertRaises(ValueError):
                self.mod.check_binding(binding, session, wrong)
        bad = dict(binding, source_head="b" * 40)
        with self.assertRaises(ValueError):
            self.mod.check_binding(bad, session, "a" * 40)

    # Backlog ceea10b8, design ac162341 (Q1, David 2026-10-20): a builder's
    # commit used to make the binding stale. A commit that DESCENDS from the
    # synced head is now shipped through the put door, path by path, and
    # the binding follows it; anything else still refuses, naming stop.
    def worktree(self, tmp):
        """A real git worktree at commit A, and a worker tree holding A."""
        repo, worker = Path(tmp) / "wt", Path(tmp) / "worker"
        git(repo.parent, "init", "-q", str(repo))
        (repo / "crates/x/src").mkdir(parents=True)
        (repo / "crates/x/src/lib.rs").write_bytes(b"pub fn a() {}\n")
        (repo / "gone.txt").write_bytes(b"deleted by the commit\n")
        (repo / "tool.sh").write_bytes(b"#!/bin/sh\necho one\n")
        (repo / "tool.sh").chmod(0o755)
        git(repo, "add", "-A")
        git(repo, "commit", "-q", "-m", "A")
        admitted = git(repo, "rev-parse", "HEAD")
        # The worker is what the published bootstrap leaves: a repository
        # that fetched the admitted sha alone and checked it out detached
        # (46b63903: its git is part of what a re-sync must carry).
        git(worker.parent, "init", "-q", str(worker))
        git(worker, "fetch", "-q", "--no-tags", str(repo), admitted)
        git(worker, "checkout", "-q", "--detach", admitted)
        return repo, worker, admitted

    def follower(self, tmp, repo, worker, admitted, fail_on=None):
        root = Path(tmp) / "workers"
        root.mkdir(mode=0o700)
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod", "pod-uid", "container-id", admitted)
        binding = {"session": session.job, "local_root": str(repo), "source_head": admitted}
        self.mod.save_record(root / (session.job + ".binding.json"), binding)
        shipped = []

        def ship(argv, stdin):
            # The REAL worker script, on a directory standing in for
            # /workspace/source: what it writes is what a worker would hold.
            shipped.append(argv[4:])
            if fail_on is not None and fail_on in argv:
                return subprocess.CompletedProcess(argv, 1, b"", b"fixture transport failure")
            local = [*argv]
            local[3] = local[3].replace("/workspace/source", str(worker))
            return subprocess.run(local, input=stdin, capture_output=True, check=False)

        def local_git(args, stdin=None):
            return self.mod.local_git(repo, args, lambda receipt: None, run=host_git, stdin=stdin)
        return root, session, binding, ship, shipped, local_git

    def test_uncommitted_source_cannot_silently_measure_the_workers_committed_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            mutant = b"#!/bin/sh\necho mutant\n"
            (repo / "tool.sh").write_bytes(mutant)
            self.assertNotEqual((repo / "tool.sh").read_bytes(), (worker / "tool.sh").read_bytes())
            # The review's real shape: a passing committed worker program
            # while the host's uncommitted replacement is a different test.
            result = subprocess.run(["/bin/sh", str(worker / "tool.sh")], capture_output=True)
            self.assertEqual((result.returncode, result.stdout), (0, b"one\n"))
            with self.assertRaisesRegex(ValueError, "uncommitted.*dev-build put.*dev-build get.*dev-build exec"):
                self.mod.follow(session, binding, a, root, local_git, ship)
            self.assertEqual(shipped, [], "a refusal must happen before a committed re-sync can overwrite a hand-in")
            self.assertEqual((worker / "tool.sh").read_bytes(), b"#!/bin/sh\necho one\n")

    def test_explicit_put_get_and_hand_exec_run_a_dirty_mutant_without_a_commit(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            original = (repo / "tool.sh").read_bytes()
            for raw, expected in ((b"#!/bin/sh\necho mutant\n", b"mutant\n"), (original, b"one\n")):
                (repo / "tool.sh").write_bytes(raw)
                put = ship(self.mod.source_file_argv("put", "tool.sh", "755"), raw)
                self.assertEqual((put.returncode, put.stdout.strip()), (0, hashlib.sha256(raw).hexdigest().encode()))
                got = ship(self.mod.source_file_argv("get", "tool.sh"), b"")
                self.assertEqual((got.returncode, got.stdout), (0, raw))
                result = subprocess.run(["/bin/sh", str(worker / "tool.sh")], capture_output=True)
                self.assertEqual((result.returncode, result.stdout), (0, expected))
                self.assertEqual(git(repo, "rev-parse", "HEAD"), a)
                self.assertEqual(git(worker, "rev-parse", "HEAD"), a)
            self.assertEqual(self.mod.follow(session, binding, a, root, local_git, ship), (a, a))

    def test_main_refuses_a_dirty_mutation_before_any_worker_execution(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            self.mod.save_record(root / (session.job + ".json"), dataclasses.asdict(session))
            (repo / "tool.sh").write_bytes(b"#!/bin/sh\necho mutant\n")
            ran = []
            def execute(*args):
                ran.append(args)
                return subprocess.run(["/bin/sh", str(worker / "tool.sh")], capture_output=True)
            with patch.object(self.mod.os, "getcwd", return_value=str(repo)), \
                 patch.object(self.mod, "bound_exec", side_effect=execute):
                with self.assertRaisesRegex(ValueError, 'uncommitted.*dev-build put'):
                    self.mod.main(["exec-auto", "--", "/bin/sh", "tool.sh"], root=root)
            self.assertEqual(ran, [])

    def test_staged_deleted_and_untracked_paths_refuse_and_data_is_never_shipped(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            (repo / "untracked-private.txt").write_bytes(b"not source and never transferred\n")
            with self.assertRaisesRegex(ValueError, 'uncommitted.*untracked-private.txt'):
                self.mod.follow(session, binding, a, root, local_git, ship)
            self.assertEqual(shipped, [])
            self.assertFalse((worker / "untracked-private.txt").exists())
            (repo / "tool.sh").write_bytes(b"#!/bin/sh\necho staged\n")
            git(repo, "add", "tool.sh")
            with self.assertRaisesRegex(ValueError, 'uncommitted.*tool.sh'):
                self.mod.follow(session, binding, a, root, local_git, ship)
            (repo / "gone.txt").unlink()
            with self.assertRaisesRegex(ValueError, 'uncommitted.*gone.txt'):
                self.mod.follow(session, binding, a, root, local_git, ship)
            self.assertEqual(shipped, [])

    def test_a_dirty_source_read_failure_is_not_a_clean_tree(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "u", "p", "pu", "c", "a" * 40)
        for failed in ("config", "diff", "ls-files"):
            def read(args):
                if args[0] == "config" and failed != "config":
                    return subprocess.CompletedProcess(args, 1, b"", b"")
                if args[0] == "diff":
                    self.assertEqual(args[-2:], ["HEAD", "--"])
                return subprocess.CompletedProcess(args, 128 if args[0] == failed else 0, b"", b"unreadable")
            with self.assertRaisesRegex(ValueError, 'cannot judge uncommitted source.*exit 128'):
                self.mod.require_committed_source(session, read)

    def test_malformed_filter_names_refuse_before_reading_source(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "u", "p", "pu", "c", "a" * 40)
        for raw in (b"", b"filter.x.clean", b"filter.x=bad.clean\0", b"filter.x\n.clean\0", b"filter.\xff.clean\0"):
            calls = []
            def read(args):
                calls.append(args)
                return subprocess.CompletedProcess(args, 0, raw, b"")
            with self.assertRaisesRegex(ValueError, 'malformed filter configuration'):
                self.mod.require_committed_source(session, read)
            self.assertEqual(len(calls), 1)

    def test_a_dirty_source_metadata_read_never_executes_a_configured_clean_filter(self):
        import shlex
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            (repo / ".gitattributes").write_text("tool.sh filter=fixture\n")
            git(repo, "add", ".gitattributes")
            git(repo, "commit", "-q", "-m", "attributes")
            marker, clean = Path(tmp) / "filter-ran", Path(tmp) / "clean.sh"
            clean.write_text("printf ran > " + shlex.quote(str(marker)) + "\ncat\n")
            git(repo, "config", "filter.fixture.clean", "/bin/sh " + shlex.quote(str(clean)))
            (repo / "tool.sh").write_bytes(b"#!/bin/sh\necho two\n")
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            with self.assertRaisesRegex(ValueError, 'uncommitted.*tool.sh'):
                self.mod.follow(session, binding, a, root, local_git, ship)
            self.assertFalse(marker.exists(), "a metadata read must not execute the repository's clean filter")
            git(repo, "hash-object", "--path=tool.sh", "tool.sh")
            self.assertTrue(marker.exists(), "positive control: the configured filter is live")
            self.assertEqual(shipped, [])

    def test_a_commit_that_descends_from_the_synced_head_is_shipped_and_the_binding_follows_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            (repo / "crates/x/src/lib.rs").write_bytes(b"pub fn b() {}\n")
            (repo / "crates/y").mkdir()
            (repo / "crates/y/new.rs").write_bytes(b"// added by the commit\n")
            (repo / "tool.sh").write_bytes(b"#!/bin/sh\necho two\n")
            git(repo, "rm", "-q", "gone.txt")
            git(repo, "add", "-A")
            git(repo, "commit", "-q", "-m", "B")
            b = git(repo, "rev-parse", "HEAD")
            before = (root / (session.job + ".binding.json")).read_bytes()

            self.assertEqual(self.mod.resync(session, binding, a, b, root, local_git, ship), b)

            self.assertEqual((worker / "crates/x/src/lib.rs").read_bytes(), b"pub fn b() {}\n")
            self.assertEqual((worker / "crates/y/new.rs").read_bytes(), b"// added by the commit\n")
            self.assertEqual((worker / "tool.sh").read_bytes(), b"#!/bin/sh\necho two\n")
            self.assertTrue(os.access(worker / "tool.sh", os.X_OK), "an executable stays executable")
            self.assertFalse((worker / "gone.txt").exists())
            # A receipt per path: the sha256 the worker printed, or removed.
            record = self.mod.load_record(root / (session.job + ".sync-" + a + ".json"))
            self.assertEqual((record["admitted_head"], record["from"], record["synced_head"]), (a, a, b))
            receipts = {r["path"]: r for r in record["paths"]}
            self.assertEqual(set(receipts), {"crates/x/src/lib.rs", "crates/y/new.rs", "tool.sh", "gone.txt"})
            self.assertEqual(receipts["crates/y/new.rs"]["sha256"], hashlib.sha256(b"// added by the commit\n").hexdigest())
            self.assertEqual(receipts["gone.txt"]["result"], "removed")
            # admitted_head stays the fetched sha: the binding is untouched,
            # and the synced head is followed beside it.
            self.assertEqual((root / (session.job + ".binding.json")).read_bytes(), before)
            self.assertEqual(self.mod.followed_head(root, binding), b)
            self.mod.check_binding(binding, session, b, self.mod.followed_head(root, binding))
            with self.assertRaises(ValueError):
                self.mod.check_binding(binding, session, a, self.mod.followed_head(root, binding))
            # The next commit follows from B, not from the admitted sha.
            (repo / "crates/y/new.rs").write_bytes(b"// changed again\n")
            git(repo, "commit", "-q", "-am", "C")
            c = git(repo, "rev-parse", "HEAD")
            shipped.clear()
            self.assertEqual(self.mod.resync(session, binding, b, c, root, local_git, ship), c)
            # The changed path, then the worker's git HEAD (46b63903).
            self.assertEqual(shipped, [["put", "crates/y/new.rs", "644"], [c]])
            self.assertEqual(self.mod.followed_head(root, binding), c)
            # An empty commit ships no path and still moves the binding.
            git(repo, "commit", "-q", "--allow-empty", "-m", "D")
            d = git(repo, "rev-parse", "HEAD")
            shipped.clear()
            self.assertEqual(self.mod.resync(session, binding, c, d, root, local_git, ship), d)
            self.assertEqual((shipped, self.mod.followed_head(root, binding)), ([[d]], d))

    # Backlog 46b63903 (2026-10-22, run 96f79210 on f7b43945): the put
    # door carried every file and the record followed the commit, but the
    # worker's git stayed at the admitted sha, so a probe rehearsal reading
    # `git show HEAD:` through exec-auto read a tree the worker no longer
    # held, and `git status` there called the builder's commit unstaged
    # edits. The worker's HEAD is now the followed commit itself.
    def test_a_re_sync_moves_the_workers_git_head_to_the_followed_commit(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            (repo / "crates/x/src/lib.rs").write_bytes(b"pub fn b() {}\n")
            git(repo, "commit", "-q", "-am", "B")
            b = git(repo, "rev-parse", "HEAD")
            self.assertEqual(self.mod.resync(session, binding, a, b, root, local_git, ship), b)
            self.assertEqual(git(worker, "rev-parse", "HEAD"), b)
            self.assertEqual(git(worker, "show", "HEAD:crates/x/src/lib.rs"), "pub fn b() {}")
            self.assertEqual(git(worker, "status", "--porcelain"), "", "the commit is HEAD, not unstaged edits")
            record = self.mod.load_record(root / (session.job + ".sync-" + a + ".json"))
            self.assertEqual(record["git_head"]["head"], b)
            # A worker re-synced before this fix holds B's files with its
            # HEAD still at the admitted sha: the objects reach back to the
            # admitted sha, which every worker fetched, so it follows too.
            git(worker, "reset", "-q", "--mixed", a)
            self.assertEqual(git(worker, "status", "--porcelain"), "M crates/x/src/lib.rs", "the old worker's shape")
            (repo / "tool.sh").write_bytes(b"#!/bin/sh\necho three\n")
            git(repo, "commit", "-q", "-am", "C")
            c = git(repo, "rev-parse", "HEAD")
            self.assertEqual(self.mod.resync(session, binding, b, c, root, local_git, ship), c)
            self.assertEqual(git(worker, "rev-parse", "HEAD"), c)
            self.assertEqual(git(worker, "status", "--porcelain"), "")
            # An empty commit ships no path and still moves HEAD.
            git(repo, "commit", "-q", "--allow-empty", "-m", "D")
            d = git(repo, "rev-parse", "HEAD")
            self.assertEqual(self.mod.resync(session, binding, c, d, root, local_git, ship), d)
            self.assertEqual(git(worker, "rev-parse", "HEAD"), d)
            for named in ("HEAD", "main", "-q", d[:12]):
                with self.assertRaises(ValueError):
                    self.mod.source_head_argv(named)

    def assert_refusal_names_a_fresh_run(self, error):
        # 5af9126c: stopping and re-admitting the SAME run is a dead end;
        # retirement is final. The refusal must name the reporting door.
        message = str(error)
        self.assertIn("report this run as refused", message)
        self.assertIn("fresh run", message)
        self.assertIn("no replacement", message)
        self.assertIn("boss step complete <run> --step building --field result=refused", message)
        self.assertIn("boss dispatch <run> --report --summary-file <handback>", message)
        self.assertNotIn("`dev-build stop ", message)
        self.assertNotIn("admit it as the new exact source", message)

    def test_objects_over_the_put_doors_bound_refuse_before_anything_ships(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            (repo / "noise.bin").write_bytes(os.urandom(90))
            git(repo, "add", "noise.bin")
            git(repo, "commit", "-q", "-m", "B")
            b = git(repo, "rev-parse", "HEAD")
            # The file fits the bound; the commit's objects around it do not.
            limit, self.mod.SOURCE_LIMIT = self.mod.SOURCE_LIMIT, 100
            try:
                with self.assertRaises(ValueError) as refused:
                    self.mod.resync(session, binding, a, b, root, local_git, ship)
            finally:
                self.mod.SOURCE_LIMIT = limit
            self.assertIn("objects", str(refused.exception))
            self.assert_refusal_names_a_fresh_run(refused.exception)
            self.assertEqual(shipped, [])
            self.assertEqual(git(worker, "rev-parse", "HEAD"), a)

    def test_a_head_that_does_not_descend_refuses_naming_a_fresh_run(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            (repo / "gone.txt").write_bytes(b"one line\n")
            git(repo, "commit", "-q", "-am", "B")
            b = git(repo, "rev-parse", "HEAD")
            git(repo, "reset", "-q", "--hard", a)
            (repo / "gone.txt").write_bytes(b"another line\n")
            git(repo, "commit", "-q", "-am", "B'")
            sibling = git(repo, "rev-parse", "HEAD")
            self.assertEqual(self.mod.resync(session, binding, a, b, root, local_git, ship), b)
            shipped.clear()
            with self.assertRaises(ValueError) as refused:
                self.mod.resync(session, binding, b, sibling, root, local_git, ship)
            self.assertIn("does not descend", str(refused.exception))
            # The refusal names the move that keeps the run (backlog
            # cfa2ce64): runs 25ea46a6, 994bd751 and dd24c588 were
            # refused squashing on 2026-11-16, and 2d75598b lost a whole
            # run proving a RED on a side branch.
            for said in ("squash", "dev-build put", "cmp", "OLD file"):
                self.assertIn(said, str(refused.exception))
            self.assert_refusal_names_a_fresh_run(refused.exception)
            self.assertEqual(shipped, [], "a refused re-sync ships nothing")
            self.assertEqual(self.mod.followed_head(root, binding), b)

    def test_a_symlink_submodule_mode_change_oversize_file_or_forbidden_path_refuses_before_anything_ships(self):
        # Each stages its own change; the gitlink has no directory, so a
        # blanket `add -A` after it would stage it away again.
        def symlink(repo):
            os.symlink("crates/x/src/lib.rs", repo / "link")
            git(repo, "add", "link")
        def submodule(repo):
            git(repo, "update-index", "--add", "--cacheinfo", "160000," + "1" * 40 + ",vendored")
        def mode_only(repo):
            (repo / "gone.txt").chmod(0o755)
            git(repo, "add", "gone.txt")
        def oversize(repo):
            (repo / "big.bin").write_bytes(b"x" * (16 * 1024 * 1024 + 1))
            git(repo, "add", "big.bin")
        def forbidden(repo):
            (repo / ".cargo").mkdir()
            (repo / ".cargo/config.toml").write_bytes(b"[build]\n")
            git(repo, "add", ".cargo/config.toml")
        cases = {"symlink": (symlink, "symlink"), "submodule": (submodule, "submodule"),
                 "mode": (mode_only, "mode change"), "oversize": (oversize, "16 MiB"),
                 "forbidden": (forbidden, ".cargo/config.toml")}
        for case, (change, named) in cases.items():
            with self.subTest(case), tempfile.TemporaryDirectory() as tmp:
                repo, worker, a = self.worktree(tmp)
                root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
                # A good path beside the bad one: nothing ships, not even it.
                (repo / "crates/x/src/lib.rs").write_bytes(b"pub fn ok() {}\n")
                git(repo, "add", "-A")
                change(repo)
                git(repo, "commit", "-q", "-m", case)
                head = git(repo, "rev-parse", "HEAD")
                with self.assertRaises(ValueError) as refused:
                    self.mod.resync(session, binding, a, head, root, local_git, ship)
                self.assertIn(named, str(refused.exception))
                self.assert_refusal_names_a_fresh_run(refused.exception)
                self.assertEqual(shipped, [])
                self.assertEqual((worker / "crates/x/src/lib.rs").read_bytes(), b"pub fn a() {}\n")
                self.assertEqual(self.mod.followed_head(root, binding), a)

    def test_a_re_sync_that_fails_part_way_does_not_advance_and_a_retry_completes_it(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a, fail_on="tool.sh")
            (repo / "crates/x/src/lib.rs").write_bytes(b"pub fn b() {}\n")
            (repo / "tool.sh").write_bytes(b"#!/bin/sh\necho two\n")
            git(repo, "commit", "-q", "-am", "B")
            b = git(repo, "rev-parse", "HEAD")
            with self.assertRaises(RuntimeError) as failed:
                self.mod.resync(session, binding, a, b, root, local_git, ship)
            self.assertIn("tool.sh", str(failed.exception))
            self.assert_refusal_names_a_fresh_run(failed.exception)
            # The receipt comes before the advance: no sync record, the
            # binding still at A, and the intent names what was attempted.
            self.assertEqual(self.mod.followed_head(root, binding), a)
            self.assertFalse((root / (session.job + ".sync-" + a + ".json")).exists())
            intents = [self.mod.load_record(p) for p in root.glob(session.job + ".resync-intent-*.json")]
            self.assertEqual([(i["from"], i["to"]) for i in intents], [(a, b)])
            # A head whose diff no longer covers the interrupted paths
            # cannot say what the worker holds: refused, naming a fresh run.
            git(repo, "reset", "-q", "--hard", a)
            (repo / "gone.txt").write_bytes(b"elsewhere\n")
            git(repo, "commit", "-q", "-am", "B'")
            other = git(repo, "rev-parse", "HEAD")
            with self.assertRaises(ValueError) as refused:
                self.mod.resync(session, binding, a, other, root, local_git, ship)
            self.assertIn("interrupted", str(refused.exception))
            self.assert_refusal_names_a_fresh_run(refused.exception)
            # The retry on the same head re-ships every path and advances.
            git(repo, "reset", "-q", "--hard", b)
            def ok(argv, stdin):
                local = [*argv]
                local[3] = local[3].replace("/workspace/source", str(worker))
                return subprocess.run(local, input=stdin, capture_output=True, check=False)
            self.assertEqual(self.mod.resync(session, binding, a, b, root, local_git, ok), b)
            self.assertEqual((worker / "tool.sh").read_bytes(), b"#!/bin/sh\necho two\n")
            self.assertEqual(self.mod.followed_head(root, binding), b)

    def caller_input_with_stdin(self, stdin, verb, *flags):
        # The caller's real sys.stdin in a child: stdin=None in the code
        # below CLOSES fd 0 there (preexec), which makes sys.stdin None,
        # the shape `<&-` gives (backlog 267af53d).
        code = (
            "import importlib.util, sys\n"
            "spec = importlib.util.spec_from_file_location('dev_build', sys.argv[1])\n"
            "mod = importlib.util.module_from_spec(spec)\n"
            "spec.loader.exec_module(mod)\n"
            "try:\n"
            "    data = mod.caller_input(sys.argv[2], 'forward' in sys.argv[3:], sys.stdin, 'allow-empty' in sys.argv[3:])\n"
            "except ValueError as error:\n"
            "    print('REFUSED ' + str(error))\n"
            "    sys.exit(75)\n"
            "print(repr(data))\n"
        )
        closed = stdin is None
        return subprocess.run(
            [sys.executable, "-I", "-c", code, self.mod.__file__, verb, *flags],
            stdin=subprocess.DEVNULL if closed else stdin, capture_output=True, timeout=5, check=False,
            preexec_fn=(lambda: os.close(0)) if closed else None)

    def test_a_put_with_no_input_refuses_and_sends_nothing(self):
        # Backlog 06e994f7 (run df127edb, 2026-10-19): `put <s> <path>`
        # without `< file` wrote an EMPTY file over a test, a script and
        # a verb in one worker, each answering e3b0c442..., the sha256
        # of nothing. Zero bytes is refused unless asked for by name.
        result = self.caller_input_with_stdin(subprocess.DEVNULL, "put")
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertIn(b"zero bytes", result.stdout)
        self.assertIn(b"< <file>", result.stdout)
        self.assertIn(b"--allow-empty", result.stdout)
        allowed = self.caller_input_with_stdin(subprocess.DEVNULL, "put", "allow-empty")
        self.assertEqual(allowed.stdout, b"b''\n", allowed.stderr)
        parser = self.mod.arguments()
        self.assertTrue(parser.parse_args(["put", "--allow-empty", "dev-build-1234567890abcdef", "a.txt"]).allow_empty)
        self.assertFalse(parser.parse_args(["put", "dev-build-1234567890abcdef", "a.txt"]).allow_empty)
        with tempfile.TemporaryFile() as given:
            given.write(b"the file")
            given.seek(0)
            self.assertEqual(self.caller_input_with_stdin(given, "put").stdout, b"b'the file'\n")

    def test_a_put_from_a_terminal_refuses_before_reading(self):
        class Terminal:
            def isatty(self):
                return True

            def read(self, size=-1):
                raise AssertionError("a terminal stdin was read")

        class Stdin:
            buffer = Terminal()

        with self.assertRaisesRegex(ValueError, "terminal.*< <file>"):
            self.mod.caller_input("put", False, Stdin(), False)

    def test_a_closed_stdin_is_a_named_refusal_not_a_traceback(self):
        # Backlog 267af53d (review 42ea788b): with fd 0 closed sys.stdin
        # is None and `sys.stdin.buffer` raised an AttributeError the
        # REFUSED handler does not catch, so every verb printed a trace.
        for verb, flags in (("put", ()), ("put", ("allow-empty",)), ("exec", ("forward",))):
            result = self.caller_input_with_stdin(None, verb, *flags)
            self.assertEqual(result.returncode, 75, (verb, result.stderr))
            self.assertIn(b"stdin is closed", result.stdout, verb)
            self.assertNotIn(b"Traceback", result.stderr, verb)
        for verb in ("exec", "exec-auto", "get"):
            result = self.caller_input_with_stdin(None, verb)
            self.assertEqual((result.returncode, result.stdout), (0, b"b''\n"), (verb, result.stderr))

    def test_the_remove_operation_keeps_the_put_doors_path_rules_and_removes_only_a_regular_file(self):
        for path in ("../control", ".git/config", "target/debug/boss", "apps/web/node_modules/x.js"):
            with self.assertRaises(ValueError):
                self.mod.source_file_argv("remove", path)
        for mode in ("777", "4755", "../x"):
            with self.assertRaises(ValueError):
                self.mod.source_file_argv("put", "a.txt", mode)
        with self.assertRaises(ValueError):
            self.mod.source_file_argv("exec", "a.txt")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "dir/sub").mkdir(parents=True)
            (root / "dir/file.txt").write_bytes(b"x")
            os.symlink("file.txt", root / "dir/link")

            def remove(path):
                argv = self.mod.source_file_argv("remove", path)
                argv[3] = argv[3].replace("/workspace/source", str(root))
                return subprocess.run(argv, capture_output=True, check=False)
            self.assertEqual(remove("dir/file.txt").stdout, b"removed\n")
            self.assertFalse((root / "dir/file.txt").exists())
            self.assertEqual(remove("dir/file.txt").stdout, b"absent\n")
            self.assertEqual(remove("missing/dir/file.txt").stdout, b"absent\n")
            self.assertNotEqual(remove("dir/sub").returncode, 0)
            self.assertNotEqual(remove("dir/link").returncode, 0)
            self.assertTrue((root / "dir/link").is_symlink(), "a symlink is never removed through the door")

    # Review b831d89e of car de0ed3a1 (B1, probe P1): two exec-autos from
    # one worktree with a commit between them each read the held head
    # unlocked, so one recorded X to H2 while the other's put of f.txt at
    # H1 landed after it; the record said H2, the worker held H1's bytes,
    # and the next exec-auto at H2 ran without refusing.
    def three_commits(self, tmp):
        repo, worker, x = self.worktree(tmp)
        (repo / "gone.txt").write_bytes(b"H1\n")
        git(repo, "commit", "-q", "-am", "H1")
        h1 = git(repo, "rev-parse", "HEAD")
        (repo / "gone.txt").write_bytes(b"H2\n")
        (repo / "crates/x/src/lib.rs").write_bytes(b"pub fn h2() {}\n")
        git(repo, "commit", "-q", "-am", "H2")
        return repo, worker, x, h1, git(repo, "rev-parse", "HEAD")

    def test_two_exec_autos_from_one_worktree_take_turns_and_the_record_matches_the_worker(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, x, h1, h2 = self.three_commits(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, x)
            a_shipping, release = threading.Event(), threading.Event()

            def held_open(argv, stdin):
                # exec-auto A stops inside its first put until released.
                a_shipping.set()
                release.wait(10)
                return ship(argv, stdin)
            results = {}

            def run(name, head, through):
                try:
                    results[name] = self.mod.follow(session, binding, head, root, local_git, through)
                except Exception as error:  # the test reads what each answered
                    results[name] = error
            a = threading.Thread(target=run, args=("A", h1, held_open))
            a.start()
            self.assertTrue(a_shipping.wait(10))
            before = len(shipped)
            b = threading.Thread(target=run, args=("B", h2, ship))
            b.start()
            b.join(0.5)
            # B waits on A's lock: it has neither read the held head nor
            # shipped a byte while A is part way through its re-sync.
            self.assertTrue(b.is_alive(), "a second exec-auto must wait for the first one's re-sync")
            self.assertEqual(len(shipped), before)
            release.set()
            a.join(10)
            b.join(10)
            self.assertEqual(results["A"], (x, h1))
            # B read the head under the lock, after A recorded: H1 to H2.
            self.assertEqual(results["B"], (h1, h2))
            self.assertEqual(self.mod.followed_head(root, binding), h2)
            self.assertEqual((worker / "gone.txt").read_bytes(), b"H2\n")
            self.assertEqual((worker / "crates/x/src/lib.rs").read_bytes(), b"pub fn h2() {}\n")

    def test_a_re_sync_that_loses_the_record_says_it_shipped_and_the_next_exec_auto_refuses(self):
        # The unlocked race itself, run as P1 runs it: B whole inside A's
        # first put. The lock keeps exec-auto out of it; if anything does
        # reach it, the loser leaves an intent from the RECORDED head.
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, x, h1, h2 = self.three_commits(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, x)
            first = {"yes": True}

            def racing(argv, stdin):
                if first.pop("yes", False):
                    self.assertEqual(self.mod.resync(session, binding, x, h2, root, local_git, ship), h2)
                return ship(argv, stdin)
            with self.assertRaises(ValueError) as lost:
                self.mod.resync(session, binding, x, h1, root, local_git, racing)
            self.assertNotIn("nothing shipped", str(lost.exception))
            self.assert_refusal_names_a_fresh_run(lost.exception)
            self.assertEqual(self.mod.followed_head(root, binding), h2)
            self.assertEqual((worker / "gone.txt").read_bytes(), b"H1\n", "the fixture reproduces P1")
            # The record says H2 and the worker does not hold it: the next
            # exec-auto at H2 refuses rather than build on that tree.
            with self.assertRaises(ValueError) as refused:
                self.mod.resync(session, binding, h2, h2, root, local_git, ship)
            self.assertIn("interrupted", str(refused.exception))
            self.assert_refusal_names_a_fresh_run(refused.exception)

    def test_a_replace_ref_cannot_ship_bytes_the_commit_does_not_name(self):
        # Review b831d89e N1 (probe P2): `git replace` in the worktree's
        # repository made the re-sync ship another blob's bytes under a
        # record naming the commit.
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, x = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, x)
            (repo / "gone.txt").write_bytes(b"committed\n")
            git(repo, "commit", "-q", "-am", "H")
            h = git(repo, "rev-parse", "HEAD")
            real = git(repo, "rev-parse", h + ":gone.txt")
            (Path(tmp) / "other").write_bytes(b"not what the commit names\n")
            other = git(repo, "hash-object", "-w", str(Path(tmp) / "other"))
            git(repo, "replace", real, other)
            self.assertEqual(self.mod.resync(session, binding, x, h, root, local_git, ship), h)
            self.assertEqual((worker / "gone.txt").read_bytes(), b"committed\n")
            record = self.mod.load_record(root / (session.job + ".sync-" + x + ".json"))
            self.assertEqual(record["paths"][0]["sha256"], hashlib.sha256(b"committed\n").hexdigest())

    def test_a_blob_whose_bytes_do_not_hash_to_its_id_stops_before_it_ships(self):
        # The same check without trusting git's configuration: the bytes
        # read for a blob id must be that id's bytes.
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, x = self.worktree(tmp)
            root, session, binding, ship, shipped, _ = self.follower(tmp, repo, worker, x)
            (repo / "gone.txt").write_bytes(b"committed\n")
            git(repo, "commit", "-q", "-am", "H")
            h = git(repo, "rev-parse", "HEAD")

            def lying_git(args, stdin=None):
                answer = self.mod.local_git(repo, args, lambda receipt: None, run=host_git, stdin=stdin)
                if args[:2] == ["cat-file", "blob"]:
                    return subprocess.CompletedProcess(answer.args, 0, b"other bytes\n", b"")
                return answer
            with self.assertRaises(RuntimeError) as stopped:
                self.mod.resync(session, binding, x, h, root, lying_git, ship)
            self.assertIn("gone.txt", str(stopped.exception))
            self.assertEqual(shipped, [])
            self.assertEqual(self.mod.followed_head(root, binding), x)

    def test_a_commit_that_turns_a_directory_into_a_file_refuses_naming_a_fresh_run(self):
        # Review b831d89e N2 (probe P3): the put of d onto the directory d
        # failed at os.replace on every retry while the message promised a
        # retry would ship it, and the remove never deletes a directory, so
        # no order of the two could succeed. Refused when planned.
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, x = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, x)
            git(repo, "rm", "-q", "-r", "crates/x/src")
            (repo / "crates/x").mkdir(parents=True, exist_ok=True)
            (repo / "crates/x/src").write_bytes(b"now a file\n")
            git(repo, "add", "-A")
            git(repo, "commit", "-q", "-m", "directory to file")
            head = git(repo, "rev-parse", "HEAD")
            with self.assertRaises(ValueError) as refused:
                self.mod.resync(session, binding, x, head, root, local_git, ship)
            self.assertIn("crates/x/src replaces a directory", str(refused.exception))
            self.assert_refusal_names_a_fresh_run(refused.exception)
            self.assertEqual(shipped, [])
            self.assertEqual(self.mod.followed_head(root, binding), x)

    def test_a_commit_that_turns_a_file_into_a_directory_is_shipped(self):
        # The other direction already works and stays working: git lists
        # the file's removal before the new directory's file, and the put
        # door makes the directory once the file is gone.
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, x = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, x)
            git(repo, "rm", "-q", "gone.txt")
            (repo / "gone.txt").mkdir()
            (repo / "gone.txt/inside.txt").write_bytes(b"now a directory\n")
            git(repo, "add", "-A")
            git(repo, "commit", "-q", "-m", "file to directory")
            head = git(repo, "rev-parse", "HEAD")
            self.assertEqual(self.mod.resync(session, binding, x, head, root, local_git, ship), head)
            self.assertEqual((worker / "gone.txt/inside.txt").read_bytes(), b"now a directory\n")

    def test_a_stale_worktree_binding_names_the_run_and_manual_recovery_separately(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo, worker, a = self.worktree(tmp)
            root, session, binding, ship, shipped, local_git = self.follower(tmp, repo, worker, a)
            stale = dict(binding, session="dev-build-ffffffffffffffff")
            with self.assertRaises(ValueError) as raised:
                self.mod.resync(session, stale, a, a, root, local_git, ship)
            message = str(raised.exception)
            run_advice, separator, manual_advice = message.partition("; only for a manually admitted worker without a run, ")
            self.assertTrue(separator, message)
            self.assert_refusal_names_a_fresh_run(run_advice)
            self.assertIn("`dev-build stop dev-build-ffffffffffffffff`", manual_advice)
            self.assertEqual(shipped, [])
            self.assertEqual(self.mod.followed_head(root, binding), a)

    # Backlog 3165dc62 (2026-10-19): the refusal said only "stop the old
    # session", naming neither the session nor the start that follows, and
    # an operator who started a new one without stopping left the old
    # binding LIVE. It names both verbs, exactly, in the order they work.
    def test_a_stale_binding_names_the_stop_then_the_start_that_repair_it(self):
        session = self.mod.Session("dev-build-57373249e9754af4", "job-uid", "pod", "pod-uid", "container-id", "a" * 40)
        binding = {"session": session.job, "local_root": "/work/boss", "source_head": "a" * 40}
        with self.assertRaises(ValueError) as raised:
            self.mod.check_binding(binding, session, "c" * 40)
        message = str(raised.exception)
        self.assertTrue(message.startswith("source binding is stale"), message)
        stop = message.index("`dev-build stop dev-build-57373249e9754af4`")
        start = message.index("`dev-build start " + "c" * 40 + " --local-root /work/boss`")
        self.assertLess(stop, start, "retire first, then admit the new source")
        self.assertIn("a" * 40, message, "the head the session is bound to")
        # Car de0ed3a1 split the check: a binding naming another worker is
        # refused by same_worker, in the same named-verb words (merge of
        # 7893b4c9, run 20302afe).
        other = dict(binding, session="dev-build-ffffffffffffffff")
        with self.assertRaises(ValueError) as raised:
            self.mod.same_worker(other, session, "c" * 40)
        self.assertIn("`dev-build stop dev-build-ffffffffffffffff`", str(raised.exception))
        self.assertIn("`dev-build start " + "c" * 40 + " --local-root /work/boss`", str(raised.exception))

    def test_retirement_blocks_execution_and_preserves_unknown_outcome(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            session = self.mod.Session("dev-build-1234567890abcdef", "known-job-uid", "pod", "pod-uid", "container-id", "a" * 40)
            calls = []
            def delete(name, uid, record):
                calls.append((name, uid))
                self.assertTrue((root / (name + ".retire-intent.json")).exists())
                record({"completion": "unproven", "error": "lost API acknowledgment"})
                raise RuntimeError("lost API acknowledgment")
            with self.assertRaises(RuntimeError):
                self.mod.retire_worker(session, root, delete)
            self.assertEqual(calls, [(session.job, session.job_uid)])
            self.assertTrue(self.mod.retirement_requested(root, session.job))
            self.assertFalse((root / (session.job + ".retired.json")).exists())
            self.assertEqual(len(calls), 1, "one stop attempts the delete once; it never loops on its own")

    # Backlog bc8db3ba (2026-10-18): the retire-intent was published with
    # os.link before the delete, so after one failed delete every later
    # `dev-build stop` refused with File exists and never reached the API.
    # A retry is safe because the delete is conditioned on the Job's UID.
    def test_a_failed_retirement_is_retried_by_the_next_stop_and_only_for_its_own_job(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            session = self.mod.Session("dev-build-1234567890abcdef", "known-job-uid", "pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
            calls = []
            def delete(name, uid, record):
                calls.append((name, uid))
                record({"completion": "observed"})
                if len(calls) == 1:
                    raise RuntimeError("UID-conditioned Job retirement unavailable; outcome retained, no retry")
                return {"kind": "Status", "status": "Success"}
            with self.assertRaises(RuntimeError):
                self.mod.retire_worker(session, root, delete)
            intent = (root / (session.job + ".retire-intent.json")).read_bytes()
            # The operator's handle for an unadmitted worker carries no pod.
            handle = self.mod.Session(session.job, session.job_uid, "", "", "", "a" * 40, "volume-uid")
            record = self.mod.retire_worker(handle, root, delete)
            self.assertEqual(record["state"], "local execution retired")
            self.assertEqual(calls, [(session.job, session.job_uid)] * 2, "the second stop attempts the UID-conditioned delete again")
            self.assertEqual((root / (session.job + ".retire-intent.json")).read_bytes(), intent, "the first intent is kept, never replaced")
            self.assertEqual(len(list(root.glob(session.job + ".lifecycle-*.json"))), 2, "each attempt keeps its own receipt")
            self.assertEqual(self.mod.retire_worker(handle, root, delete), record, "a retired worker answers its record")
            self.assertEqual(len(calls), 2, "a retired worker is not deleted again")
            other = self.mod.Session(session.job, "replacement-uid", "", "", "", "a" * 40, "volume-uid")
            with self.assertRaisesRegex(ValueError, "known-job-uid"):
                self.mod.retire_worker(other, root, delete)
            self.assertEqual(len(calls), 2, "an intent for another incarnation authorizes no delete")

    # Backlog cae3b25b (2026-10-20): a delete that succeeded on the server
    # but whose answer was lost leaves the intent on file; the retry then
    # meets a 404, which refused as "refused by API" forever. A NotFound
    # naming this Job, on a retry of an intent recorded for this same Job
    # name and UID, is the retirement having happened.
    def notfound(self, name):
        return {"kind": "Status", "status": "Failure", "reason": "NotFound", "code": 404,
                "details": {"name": name, "group": "batch", "kind": "jobs"}}

    def test_a_retried_delete_that_finds_the_job_gone_records_it_retired_with_the_404(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            session = self.mod.Session("dev-build-1234567890abcdef", "known-job-uid", "", "", "", "a" * 40, "volume-uid")
            calls = []
            def delete(name, uid, record):
                calls.append((name, uid))
                record({"completion": "unproven" if len(calls) == 1 else "observed"})
                if len(calls) == 1:
                    raise RuntimeError("UID-conditioned Job retirement unavailable; outcome retained, no retry")
                return self.notfound(name)
            with self.assertRaises(RuntimeError):
                self.mod.retire_worker(session, root, delete)
            record = self.mod.retire_worker(session, root, delete)
            self.assertEqual(record["state"], "local execution retired")
            self.assertTrue(record["job_absent"])
            self.assertFalse(record["job_delete_acknowledged"], "no delete was acknowledged; the 404 is the receipt")
            self.assertEqual(record["job_absent_receipt"], self.notfound(session.job))
            self.assertEqual(json.loads((root / (session.job + ".retired.json")).read_text()), record)
            self.assertEqual(self.mod.retire_worker(session, root, delete), record, "a retired worker answers its record")
            self.assertEqual(len(calls), 2, "a retired worker is not deleted again")

    # Backlog 3165dc62 (2026-10-19), and review 82b47175's N1 on 678fd302:
    # session dev-build-57373249e9754af4's Job was removed by its TTL or
    # the 10-18 clean-up, so the FIRST stop met 404 and refused, and the
    # stale-binding refusal sent the operator to that stop. A NotFound for
    # this Job's name proves no Job of that name exists, so none with its
    # UID (a same-name replacement answers 409 on the UID precondition,
    # never 404). The choice is: this Job's NotFound retires it on ANY
    # attempt, and the record says whether an earlier intent existed.
    def test_a_first_stop_that_finds_the_job_gone_records_the_404_as_its_retirement(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            session = self.mod.Session("dev-build-57373249e9754af4", "known-job-uid", "pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
            calls = []
            def delete(name, uid, record):
                calls.append((name, uid))
                record({"completion": "observed", "http_status": 404})
                return self.notfound(name)
            record = self.mod.retire_worker(session, root, delete)
            self.assertEqual(record["state"], "local execution retired")
            self.assertTrue(record["job_absent"])
            self.assertFalse(record["job_delete_acknowledged"], "no delete was acknowledged; the 404 is the receipt")
            self.assertFalse(record["retried_intent"], "the record says no earlier stop asked")
            self.assertEqual(record["job_absent_receipt"], self.notfound(session.job))
            self.assertEqual(json.loads((root / (session.job + ".retired.json")).read_text()), record)
            self.assertEqual(self.mod.retire_worker(session, root, delete), record, "a retired worker answers its record")
            self.assertEqual(len(calls), 1, "a retired worker is not deleted again")

    def test_a_404_for_another_name_or_not_a_batch_job_is_not_a_retirement(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            session = self.mod.Session("dev-build-1234567890abcdef", "known-job-uid", "", "", "", "a" * 40, "volume-uid")
            # A NotFound for some other name proves nothing about this Job.
            with self.assertRaisesRegex(RuntimeError, "execution stays disabled"):
                self.mod.retire_worker(session, root, lambda name, uid, record: self.notfound("dev-build-ffffffffffffffff"))
            self.assertTrue(self.mod.retirement_requested(root, session.job))
            self.assertFalse((root / (session.job + ".retired.json")).exists())
            # Review 82b47175 N2: the controller's check is the lifecycle
            # client's own, so a NotFound naming this Job but not as a
            # batch Job, or without code 404, retires nothing either.
            for key, value in (("code", 410), ("details", {"name": session.job, "group": "", "kind": "pods"})):
                answer = dict(self.notfound(session.job), **{key: value})
                with self.assertRaisesRegex(RuntimeError, "execution stays disabled"):
                    self.mod.retire_worker(session, root, lambda name, uid, record: answer)
                self.assertFalse((root / (session.job + ".retired.json")).exists(), key)

    def test_public_probe_values_are_worker_argv_and_never_controller_environment(self):
        argv = self.mod.probe_argv(["printf", "literal;touch /control"], ["BOSS_JOBS_URL=http://probe.invalid:7900", "BOSS_CAR_CONVERGED_AT=example time"])
        self.assertEqual(argv, ["/usr/bin/env", "--", "BOSS_JOBS_URL=http://probe.invalid:7900", "BOSS_CAR_CONVERGED_AT=example time", "printf", "literal;touch /control"])
        for entry in ("BASH_ENV=/candidate", "PATH=/candidate", "BOSS_ACTOR=admin", "BOSS_MACHINE_TOKEN=secret", "BOSS_JOBS_URL=bad\0value"):
            with self.assertRaises(ValueError):
                self.mod.probe_argv(["true"], [entry])

    def test_a_preflight_reader_is_handed_the_edit_level_the_controller_read_through_the_door(self):
        # Backlog bc6afd15 (2026-10-18, run 46a922d6): `exec-auto -- /bin/bash
        # infra/gate.sh --lint` refused with exit 2 before judging anything,
        # because a-car-stays-under-the-edit-level asked the instance itself
        # from a worker that has, by design, no route to it: HTTP 000. The
        # controller holds the door; it reads the level once and hands it in.
        root = "/work/boss/.claude/worktrees/agent-x"
        reads = []
        def door():
            reads.append(1)
            return subprocess.CompletedProcess([], 0, b'{"edit_level": null, "manifest": "tenant.toml"}\n', b"")
        handed = ["BOSS_EDIT_LEVEL_ANSWER=" + json.dumps({"edit_level": None, "manifest": "tenant.toml"}, separators=(",", ":"), sort_keys=True)]
        for cwd, argv in (
            (root, ["/bin/bash", "infra/lint/a-car-stays-under-the-edit-level.sh"]),
            (root, ["/bin/bash", "infra/gate.sh", "--lint"]),
            (root, ["bash", "infra/gate.sh", "--quick"]),
            (root, ["infra/gate.sh", "--lint"]),
            (root + "/infra", ["/bin/bash", "lint/a-car-stays-under-the-edit-level.sh"]),
            ("/work/home", ["/bin/bash", root + "/infra/lint/a-car-stays-under-the-edit-level.sh"]),
        ):
            self.assertEqual(self.mod.edit_level_hand_in(argv, cwd, root, [], door), handed, argv)
        self.assertEqual(len(reads), 6, "one door read per reader execution")

    def test_no_other_worker_program_is_handed_the_edit_level_or_costs_a_read(self):
        # Exported to every exec, the answer would reach the suites that run
        # this lint against a stub registry and be judged instead of the stub
        # (the class gate-run 5d576fba went red on; gate.sh scopes it to the
        # pre-flight for the same reason). So only the two readers get it.
        root = "/work/boss/.claude/worktrees/agent-x"
        def door():
            raise AssertionError("no door read for a program that does not read the level")
        for cwd, argv in (
            (root, ["/bin/bash", "infra/gate.sh"]),
            (root, ["/workspace/source/infra/dev/wt-cargo", "test", "-p", "boss-testing"]),
            (root, ["/bin/bash", "infra/lint/another-lint.sh"]),
            (root, ["/bin/bash", "/elsewhere/infra/lint/a-car-stays-under-the-edit-level.sh"]),
            (root, ["/bin/bash", "-c", "infra/gate.sh --lint"]),
            (root, ["/bin/bash"]),
        ):
            self.assertEqual(self.mod.edit_level_hand_in(argv, cwd, root, [], door), [], argv)
        # A caller that names its own instance is answered by the lint, as
        # gate.sh's door leaves a pre-flight that sets BOSS_JOBS_URL alone.
        self.assertEqual(self.mod.edit_level_hand_in(["/bin/bash", "infra/gate.sh", "--lint"], root, root,
                                                     ["BOSS_JOBS_URL=http://stub.invalid:7900"], door), [])

    def test_a_preflight_named_by_its_worker_path_is_handed_the_edit_level(self):
        # Backlog 04e7aa39 (review aeb40c35 N1): `/bin/bash
        # /workspace/source/infra/gate.sh --lint` is the bound tree's own
        # gate.sh, named the way the worker sees it, but it is not under the
        # local root, so it was handed nothing and answered CANNOT ANSWER.
        root = "/work/boss/.claude/worktrees/agent-x"
        reads = []
        def door():
            reads.append(1)
            return subprocess.CompletedProcess([], 0, b'{"edit_level": "core"}', b"")
        handed = ['BOSS_EDIT_LEVEL_ANSWER={"edit_level":"core"}']
        for cwd, argv in (
            (root, ["/bin/bash", "/workspace/source/infra/gate.sh", "--lint"]),
            (root, ["/workspace/source/infra/gate.sh", "--quick"]),
            (root, ["/bin/bash", "/workspace/source/infra/lint/a-car-stays-under-the-edit-level.sh"]),
            ("/workspace/source", ["/bin/bash", "infra/gate.sh", "--lint"]),
        ):
            self.assertEqual(self.mod.edit_level_hand_in(argv, cwd, root, [], door), handed, argv)
        self.assertEqual(len(reads), 4)
        def no_door():
            raise AssertionError("no door read for a program that does not read the level")
        for argv in (["/bin/bash", "/workspace/source/infra/gate.sh"],
                     ["/bin/bash", "/workspace/sourcery/infra/gate.sh", "--lint"],
                     ["/bin/bash", "/workspace/source/../elsewhere/infra/gate.sh", "--lint"],
                     ["/workspace/source/infra/dev/wt-cargo", "test"]):
            self.assertEqual(self.mod.edit_level_hand_in(argv, root, root, [], no_door), [], argv)

    def test_env_chdir_preflights_are_handed_the_level_in_the_script_directory(self):
        root = "/work/boss/.claude/worktrees/agent-x"
        reads = []
        def door():
            reads.append(1)
            return subprocess.CompletedProcess([], 0, b'{"edit_level":"core"}', b"")
        handed = ['BOSS_EDIT_LEVEL_ANSWER={"edit_level":"core"}']
        cases = (
            ["/usr/bin/env", "-C", "/workspace/source", "/bin/bash", "infra/gate.sh", "--lint"],
            ["/usr/bin/env", "-C", "/workspace/source", "/bin/bash", "/workspace/source/infra/gate.sh", "--lint"],
            ["/usr/bin/env", "-C", root, "--", "/bin/sh", "infra/gate.sh", "--quick"],
            ["/usr/bin/env", "--", "/bin/bash", "infra/gate.sh", "--lint"],
            ["/usr/bin/env", "-C", "infra", "/bin/sh", "gate.sh", "--lint"],
            ["/usr/bin/env", "-C", "/workspace/source", "infra/lint/a-car-stays-under-the-edit-level.sh"],
        )
        for argv in cases:
            with self.subTest(argv=argv):
                self.assertEqual(self.mod.edit_level_hand_in(argv, root, root, [], door), handed)
        self.assertEqual(len(reads), len(cases))
        for argv in (
            ["/usr/bin/env", "-C", "/workspace/sourcery", "/bin/bash", "infra/gate.sh", "--lint"],
            ["/usr/bin/env", "-C", "/workspace/source/../elsewhere", "/bin/bash", "infra/gate.sh", "--lint"],
            ["/usr/bin/env", "-C", "/workspace/source", "/bin/bash", "infra/gate.sh"],
            ["/usr/bin/env", "-C"],
            ["/usr/bin/env", "-C", "/workspace/source"],
            ["/usr/bin/env", "BOSS_JOBS_URL=http://stub.invalid", "/bin/bash", "infra/gate.sh", "--lint"],
        ):
            with self.subTest(argv=argv):
                self.assertEqual(self.mod.edit_level_hand_in(argv, root, root, [], door), [])
        self.assertEqual(len(reads), len(cases), "non-readers must not read the fixed door")
        self.assertEqual(self.mod.edit_level_hand_in(cases[0], root, root,
                         ["BOSS_JOBS_URL=http://stub.invalid"], door), [])
        self.assertEqual(len(reads), len(cases))

    def test_main_hands_the_level_to_the_verified_env_chdir_shape(self):
        argv = ["/usr/bin/env", "-C", "/workspace/source", "/bin/bash", "infra/gate.sh", "--lint"]
        ran, reads = self.run_main(["exec", "dev-build-0123456789abcdef", "--", *argv])
        self.assertEqual(ran, ["/usr/bin/env", "--", 'BOSS_EDIT_LEVEL_ANSWER={"edit_level":"core"}', *argv])
        self.assertEqual(reads, ["/api/tenant/edit-level"])

    def run_main(self, argv, door_answer=b'{"edit_level":"core"}'):
        """main() with every worker and cluster effect replaced; returns the
        argv main() handed the worker and the number of door reads."""
        code, ran, reads, _ = self.drive_main(argv, door_answer)
        self.assertEqual(code, 0)
        return ran[0], reads

    def drive_main(self, argv, door_answer=b'{"edit_level":"core"}', worker=None, synced="h", saved=None, owner=None,
                   grouped=None, follow=None, cli=False):
        """main() as run_main drives it, where `worker(argv)` answers each
        worker execution (exit 0 and no output by default); returns main()'s
        exit, every argv the worker was handed, the door reads, and stderr.

        `synced` is the head follow() answers it carried the worker to.
        With `saved` a list, each worker execution hands its recorder one
        started and one observed receipt and every (path, record) the
        controller would publish lands in `saved` instead of the store;
        `owner` is the worker's run-owner record (design 141be047 D1/D3).
        With `grouped` a list, it gets each execution's `group` argument
        (design 40517105 D2)."""
        from unittest.mock import patch
        import contextlib
        import io
        workers = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, workers)
        local = "/work/boss/.claude/worktrees/agent-x"
        binding = {"session": "dev-build-0123456789abcdef", "local_root": local}
        session = {"job": "dev-build-0123456789abcdef", "job_uid": "u", "pod": "p", "pod_uid": "pu",
                   "container_id": "c", "source_head": "h"}
        ran, reads = [], []
        def door(path):
            reads.append(path)
            return subprocess.CompletedProcess([], 0, door_answer, b"")
        def observed(session_, worker_argv, stdin, transport, inspect, record, group=False):
            ran.append(worker_argv)
            if grouped is not None:
                grouped.append(group)
            if saved is not None:
                exec_id = "%032x" % len(ran)
                record({"id": exec_id, "completion": "started", "argv": worker_argv})
                record({"id": exec_id, "completion": "observed", "argv": worker_argv, "exit": 0})
            if worker is not None:
                return worker(worker_argv)
            return subprocess.CompletedProcess(worker_argv, 0, b"", b"")
        def load(path):
            if owner is not None and path.name.endswith(".run-owner.json"):
                return owner
            return session
        m = self.mod
        err = io.BytesIO()
        with contextlib.ExitStack() as stack:
            for name, value in (("load_record", load),
                                ("nearest_binding", lambda *a: binding), ("retirement_requested", lambda *a: False),
                                ("hand_door_binding", lambda *a: None), ("source_head", lambda *a: "h"),
                                ("same_worker", lambda *a: None), ("follow", follow or (lambda *a: ("h", synced))),
                                ("check_binding", lambda *a: None), ("door_read", door), ("observed_exec", observed)):
                stack.enter_context(patch.object(m, name, value))
            if saved is not None:
                stack.enter_context(patch.object(m, "save_record", lambda path, record: saved.append((path, record))))
            stack.enter_context(patch.object(m.os, "getcwd", lambda: local))
            stack.enter_context(patch.object(m.sys, "argv", ["dev-build", *argv]))
            stream = io.TextIOWrapper(err, write_through=True)
            stack.enter_context(contextlib.redirect_stderr(stream))
            stack.enter_context(contextlib.redirect_stdout(io.TextIOWrapper(io.BytesIO())))
            if cli:
                main = m.main
                stack.enter_context(patch.object(m, "main", lambda: main(root=workers)))
                code = m.cli()
            else:
                code = m.main(root=workers)
            stream.flush()
        return code, ran, reads, err.getvalue().decode()

    # Design 141be047 D3 (backlog 3ef5fe30): the receipt named only
    # session.source_head, the sha the worker was ADMITTED at, so after a
    # follow a `--lint` receipt named a tree it did not check, and matching
    # it to a gated sha took a join through the sync records. Each record
    # of the candidate now names the head follow() carried the worker to,
    # the admission sha beside it, the run that owns the worker and the
    # argv as the caller typed it, which is what a reader asks for.
    def test_an_exec_auto_receipt_names_the_synced_head_the_admitted_head_and_the_run(self):
        run = "4f784b45-3db0-4a15-b150-29e117e0b1ca"
        saved = []
        typed = ["/bin/bash", "infra/gate.sh", "--lint"]
        code, ran, _, _ = self.drive_main(["exec-auto", "--", *typed], synced="h2", saved=saved,
                                          owner={"run": run, "session": "dev-build-0123456789abcdef"})
        self.assertEqual(code, 0)
        candidate = [(path, record) for path, record in saved if record.get("caller_argv") == typed]
        self.assertEqual([record["completion"] for _, record in candidate], ["started", "observed"])
        for path, record in candidate:
            self.assertEqual((record["head"], record["admitted_head"], record["run"]), ("h2", "h", run))
        started, terminal = (path.name for path, _ in candidate)
        self.assertEqual(started, "dev-build-0123456789abcdef.exec-%032x.started.json" % 1)
        self.assertEqual(terminal, "dev-build-0123456789abcdef.exec-%032x.json" % 1)
        # A hand exec by id runs on whatever the worker holds, puts
        # included, so it names no head rather than the admitted one.
        saved.clear()
        code, _, _, _ = self.drive_main(["exec", "dev-build-0123456789abcdef", "--", "/usr/bin/true"], saved=saved)
        self.assertEqual(code, 0)
        hand = [record for _, record in saved if record.get("caller_argv") == ["/usr/bin/true"]]
        self.assertEqual(len(hand), 2)
        self.assertTrue(all(r["head"] is None and r["admitted_head"] == "h" for r in hand))

    # Backlog 29a970a3: failure output names the error while a later
    # observation measures space available at the time of that read.
    def test_worker_exec_separates_enospc_from_the_later_volume_read(self):
        volume = self.mod.volume_argv()
        self.assertEqual(volume[-1], "/workspace", "the read is of the worker volume's mount")
        size = 100 * GIB
        disk_error = b"error: No space left on device (os error 28)\n"
        def worker_with(free, exit=2, read_exit=0, stderr=disk_error):
            def worker(argv):
                if argv == volume:
                    return subprocess.CompletedProcess(argv, read_exit, b"%d %d\n" % (size, free), b"")
                return subprocess.CompletedProcess(argv, exit, b"", stderr)
            return worker
        command = ["exec-auto", "--", "wt-cargo", "test", "-p", "boss-testing"]
        code, ran, _, err = self.drive_main(command, worker=worker_with(64 * 2 ** 20))
        self.assertEqual(code, 2, "the command's own exit is passed through")
        self.assertEqual(ran[-1], volume, "a failed command is followed by the volume read")
        self.assertIn("worker exec-auto output reports ENOSPC", err)
        self.assertIn("0.1 GiB free of 100.0 GiB", err)
        self.assertNotIn("each worker volume", err)
        self.assertTrue(err.startswith(disk_error.decode()), "original failure output comes first")
        # A hand exec by id is the same worker and the same volume.
        code, ran, _, err = self.drive_main(["exec", "dev-build-0123456789abcdef", "--", "/bin/false"],
                                            worker=worker_with(0))
        self.assertEqual((code, ran[-1]), (2, volume))
        self.assertIn("worker exec output reports ENOSPC", err)
        # A process can release space before the observation.
        code, ran, _, err = self.drive_main(command, worker=worker_with(30 * GIB))
        self.assertEqual((code, ran[-1]), (2, volume))
        self.assertIn("worker exec-auto output reports ENOSPC", err)
        self.assertIn("30.0 GiB free of 100.0 GiB", err)
        # A volume read can fail independently of the original error.
        code, _, _, err = self.drive_main(command, worker=worker_with(0, read_exit=1))
        self.assertEqual(code, 2)
        self.assertIn("worker exec-auto output reports ENOSPC", err)
        self.assertIn("worker volume was not read", err)
        # Low bytes alone say nothing about the failure, and an assertion
        # quoting the text of a fixture is not an error diagnostic.
        quoted_fixture = b"AssertionError: expected 'No space left on device'\n"
        code, ran, _, err = self.drive_main(command, worker=worker_with(GIB, stderr=quoted_fixture))
        self.assertEqual((code, ran[-1]), (2, volume))
        self.assertTrue(err.startswith(quoted_fixture.decode()))
        self.assertIn("worker volume has low free space", err)
        self.assertNotIn("reports ENOSPC", err)
        self.assertNotIn("not the branch", err)
        code, _, _, err = self.drive_main(command, worker=worker_with(3 * GIB, stderr=quoted_fixture))
        self.assertEqual(code, 2)
        self.assertEqual(err, quoted_fixture.decode())
        # A command that passed costs no read.
        code, ran, _, err = self.drive_main(command, worker=worker_with(0, exit=0))
        self.assertEqual(code, 0)
        self.assertNotIn(volume, ran)
        self.assertNotIn("reports ENOSPC", err)

    def test_worker_source_sync_reports_enospc_and_refuses_the_candidate(self):
        volume = self.mod.volume_argv()
        def worker(argv):
            if argv == volume:
                return subprocess.CompletedProcess(argv, 0, b"%d %d\n" % (100 * GIB, 3 * GIB), b"")
            return subprocess.CompletedProcess(argv, 1, b"", b"fatal: could not write: No space left on device\n")
        def follow(session, binding, head, root, git, ship):
            result = ship(["/fake-source-sync"], b"fixture")
            self.assertEqual(result.returncode, 1)
            raise RuntimeError("re-sync stopped at the worker's git HEAD; candidate not executed")
        code, ran, _, err = self.drive_main(
            ["exec-auto", "--", "/fake-candidate"], worker=worker, follow=follow, cli=True,
        )
        self.assertEqual((code, ran), (75, [["/fake-source-sync"], volume]))
        self.assertIn("REFUSED — re-sync stopped at the worker's git HEAD", err)
        self.assertIn("worker source sync output reports ENOSPC", err)
        self.assertIn("3.0 GiB free of 100.0 GiB", err)

    def test_worker_put_preserves_failure_status_and_reports_enospc(self):
        from unittest.mock import patch
        volume = self.mod.volume_argv()
        original = b"OSError: [Errno 28] No space left on device\n"
        def worker(argv):
            if argv == volume:
                return subprocess.CompletedProcess(argv, 0, b"%d %d\n" % (40 * GIB, 0), b"")
            return subprocess.CompletedProcess(argv, 1, b"", original)
        with patch.object(self.mod, "caller_input", return_value=b"fixture"):
            code, ran, _, err = self.drive_main(
                ["put", "dev-build-0123456789abcdef", "fixture.txt"], worker=worker,
            )
        self.assertEqual(code, 1)
        self.assertEqual(len(ran), 2)
        self.assertEqual(ran[-1], volume)
        self.assertTrue(err.startswith(original.decode()))
        self.assertIn("worker put output reports ENOSPC", err)

    def test_worker_enospc_reports_common_diagnostics_without_trusting_quoted_output(self):
        for line in (b"Error: ENOSPC: write",
                     b"rustc-LLVM ERROR: IO failure on output stream: No space left on device",
                     b"  os error 28"):
            with self.subTest(line=line):
                self.assertTrue(self.mod.worker_reports_enospc(subprocess.CompletedProcess([], 1, line, b"")))
        for line in (b"AssertionError: 'os error 28' not found", b"error: os error 280",
                     b"disk error fixture: expected 'ENOSPC'",
                     b"  = note: expected linker output 'rust-lld: error: No space left on device'",
                     b"  = note: rust-lld: error: undefined symbol: missing_symbol"):
            with self.subTest(line=line):
                self.assertFalse(self.mod.worker_reports_enospc(subprocess.CompletedProcess([], 1, b"", line)))

    def test_worker_exec_reports_linker_enospc_when_a_later_read_finds_free_space(self):
        # Keep rustc 1.96.1's rendered cc/linker layout measured in review
        # 67651adb. Substitute the disk-write failure for the missing symbol.
        failures = (
            b"error: linking with `cc` failed: exit status: 1\n"
            b"  = note: rust-lld: error: failed to write output 'suite': No space left on device\n"
            b"          collect2: error: ld returned 1 exit status\n",
            b"error: linking with `cc` failed: exit status: 1\n"
            b"  = note: /usr/bin/ld: final link failed: No space left on device\n",
            b"rust-lld: error: failed to write output 'suite': No space left on device\n",
            b"ld.lld: error: failed to write output 'suite': No space left on device\n",
            b"collect2: fatal error: write failed: No space left on device\n",
            b"LLVM ERROR: IO failure on output stream: No space left on device\n",
        )
        volume = self.mod.volume_argv()
        for failure in failures:
            with self.subTest(failure=failure):
                def worker(argv):
                    if argv == volume:
                        return subprocess.CompletedProcess(argv, 0, b"%d %d\n" % (40 * GIB, 3 * GIB), b"")
                    return subprocess.CompletedProcess(argv, 1, b"", failure)

                code, ran, _, err = self.drive_main(["exec-auto", "--", "wt-cargo", "test"], worker=worker)
                self.assertEqual((code, ran[-1]), (1, volume))
                self.assertTrue(err.startswith(failure.decode()))
                self.assertIn("worker exec-auto output reports ENOSPC", err)
                self.assertIn("3.0 GiB free of 40.0 GiB", err)

    def test_worker_volume_invalid_read_keeps_the_original_enospc_observation(self):
        for value in (b"", b"invalid output", b"0 0", b"5 -1", b"10 20"):
            with self.subTest(value=value):
                read = subprocess.CompletedProcess([], 0, value, b"")
                note = self.mod.full_volume_note(read, True, "put")
                self.assertIn("worker put output reports ENOSPC", note)
                self.assertIn("worker volume was not read", note)
                self.assertNotIn("GiB free", note)

    # Design 831a2f20 D1 (backlog e9e9c2b6, 2026-12-07): the note told a
    # builder "The run's next worker starts on an empty volume", which
    # holds only for a NEW run. Run 784ddafc read it, ran `dev-build
    # stop-run` for a fresh volume, and so retired its own worker with no
    # replacement. The note now says stop-run is final for the run, names
    # the ways to keep working, and gives a whole suite's verdict to the
    # gate (builder rule 4).
    def test_the_disk_full_note_says_stop_run_is_final_and_names_the_ways_on(self):
        size = self.mod.WORKER_VOLUME_GIB * GIB
        read = subprocess.CompletedProcess(self.mod.volume_argv(), 0, b"%d %d\n" % (size, 0), b"")
        note = self.mod.full_volume_note(read, True, "exec-auto")
        self.assertIn("worker exec-auto output reports ENOSPC", note)
        self.assertNotIn("next worker starts on an empty volume", note)
        self.assertIn("dev-build stop-run", note)
        self.assertIn("RETIRES this run's worker", note)
        self.assertIn("No replacement", note)
        self.assertIn("--test <name>", note)
        self.assertIn("wt-cargo suite <crate>", note)
        self.assertIn("belongs to the gate (builder rule 4", note)

    # Design 40517105 D2: only the caller's command is a process group an
    # interrupted controller reaps; the controller's own reads are not.
    def test_main_groups_the_callers_command_and_nothing_else(self):
        for command in (["exec-auto", "--", "wt-cargo", "test", "-p", "boss-jobs"],
                        ["exec", "dev-build-0123456789abcdef", "--", "/bin/false"]):
            with self.subTest(verb=command[0]):
                grouped = []
                code, ran, _, _ = self.drive_main(command, grouped=grouped,
                                                  worker=lambda argv: subprocess.CompletedProcess(argv, 2, b"", b""))
                self.assertEqual(code, 2)
                self.assertEqual(ran[-1], self.mod.volume_argv(), "a failed command is followed by the volume read")
                self.assertEqual(grouped, [True, False], ran)

    def test_main_hands_the_edit_level_to_an_exec_auto_preflight_named_either_way(self):
        # Review aeb40c35 N2: main()'s wiring — the reader judged on the
        # caller's argv BEFORE bound_argv rewrites it, the answer put in
        # front of the bound argv — had no test of its own.
        handed = 'BOSS_EDIT_LEVEL_ANSWER={"edit_level":"core"}'
        for program in ("infra/gate.sh", "/workspace/source/infra/gate.sh"):
            ran, reads = self.run_main(["exec-auto", "--", "/bin/bash", program, "--lint"])
            self.assertEqual(ran, ["/usr/bin/env", "--", handed, "/usr/bin/env", "-C", "/workspace/source",
                                   "/bin/bash", program, "--lint"], program)
            self.assertEqual(reads, ["/api/tenant/edit-level"])
        ran, reads = self.run_main(["exec-auto", "--", "/bin/bash", "infra/gate.sh"])
        self.assertEqual(ran, ["/usr/bin/env", "-C", "/workspace/source", "/bin/bash", "infra/gate.sh"])
        self.assertEqual(reads, [], "a program that does not read the level costs no door read")

    def test_main_hands_the_edit_level_to_a_preflight_run_by_hand_exec(self):
        # Backlog fa72c9fa (2026-10-22): `dev-build exec <session> --
        # /bin/bash infra/gate.sh --lint` runs from the worker's workingDir
        # and was handed nothing, so the lint answered CANNOT ANSWER.
        handed = 'BOSS_EDIT_LEVEL_ANSWER={"edit_level":"core"}'
        for program in ("infra/gate.sh", "/workspace/source/infra/gate.sh"):
            ran, reads = self.run_main(["exec", "dev-build-0123456789abcdef", "--", "/bin/bash", program, "--quick"])
            self.assertEqual(ran, ["/usr/bin/env", "--", handed, "/bin/bash", program, "--quick"], program)
            self.assertEqual(reads, ["/api/tenant/edit-level"])
        ran, reads = self.run_main(["exec", "dev-build-0123456789abcdef", "--", "/usr/bin/true"])
        self.assertEqual((ran, reads), (["/usr/bin/true"], []))
        with self.assertRaisesRegex(RuntimeError, "not the edit-level object"):
            self.run_main(["exec", "dev-build-0123456789abcdef", "--", "/bin/bash", "infra/gate.sh", "--lint"],
                          door_answer=b"<html>")

    def test_a_door_that_cannot_answer_refuses_before_the_worker_runs(self):
        # "Refuse loudly if the trusted read fails rather than letting the
        # worker report 000": a failed or malformed read is a refusal that
        # names the door, never a worker execution and never a guessed level.
        root = "/work/boss/.claude/worktrees/agent-x"
        argv = ["/bin/bash", "infra/gate.sh", "--lint"]
        for result, said in (
            (subprocess.CompletedProcess([], 7, b"", b"curl: (7) could not connect"), "exit 7.*could not connect"),
            (subprocess.CompletedProcess([], 0, b"<html>gateway</html>", b""), "not the edit-level object"),
            (subprocess.CompletedProcess([], 0, b'{"level": "core"}', b""), "not the edit-level object"),
            (subprocess.CompletedProcess([], 0, b"", b""), "not the edit-level object"),
        ):
            with self.assertRaisesRegex(RuntimeError, "edit level.*" + said):
                self.mod.edit_level_hand_in(argv, root, root, [], lambda: result)

    def test_the_edit_level_is_read_through_the_generations_own_door_at_its_own_address(self):
        calls = []
        def run(argv, **kwargs):
            calls.append((argv, kwargs))
            return subprocess.CompletedProcess(argv, 0, b'{"edit_level":null}', b"")
        os.environ["BOSS_JOBS_URL"] = "http://caller-chosen.invalid:7900"
        try:
            self.mod.door_read("/api/tenant/edit-level", run=run)
        finally:
            del os.environ["BOSS_JOBS_URL"]
        generation = Path(self.mod.__file__).resolve().parents[2]
        argv, kwargs = calls[0]
        self.assertEqual(argv, ["/bin/bash", str(generation / "infra/dev/boss-api"), "GET", "/api/tenant/edit-level"])
        self.assertNotIn("BOSS_JOBS_URL", kwargs["env"], "the token goes only to the door's own address")
        self.assertEqual(kwargs["env"]["BOSS_SOR_WAIT_SECONDS"], "60")
        self.assertEqual(kwargs["stdin"], subprocess.DEVNULL)
        self.assertLessEqual(kwargs["timeout"], 120)

    def test_probe_channel_is_only_an_existing_owned_parent_file(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            channel = root / ("boss-prove-notfound-123-" + str(os.getuid()) + "-" + str(os.getppid()))
            channel.write_bytes(b"")
            fd = self.mod.probe_channel(channel)
            os.write(fd, b"missing-command\n")
            os.close(fd)
            self.assertEqual(channel.read_bytes(), b"missing-command\n")
            for path in (root / "arbitrary-control-config", root / "boss-prove-notfound-123-0-99999999"):
                path.write_bytes(b"")
                with self.assertRaises(ValueError):
                    self.mod.probe_channel(path)
            channel.unlink()
            channel.symlink_to(root / "arbitrary-control-config")
            with self.assertRaises((ValueError, OSError)):
                self.mod.probe_channel(channel)

    def test_kubernetes_transport_uses_the_same_published_generation_as_controller(self):
        calls = []
        def run(argv, **kwargs):
            calls.append((argv, kwargs))
            return subprocess.CompletedProcess(argv, 0, b"observation", b"")
        result = self.mod.kube(["get", "pod", "bound-worker"], b"input", run=run)
        generation = Path(self.mod.__file__).resolve().parents[2]
        self.assertEqual(calls[0][0], [str(generation / "bin/kubectl"), "--namespace=boss-dev", "get", "pod", "bound-worker"])
        self.assertEqual(calls[0][1]["input"], b"input")
        self.assertEqual(result.stdout, b"observation")

    def test_exec_has_a_build_bound_and_api_reads_have_a_short_bound(self):
        calls = []
        def run(argv, **kwargs):
            calls.append(kwargs["timeout"])
            return subprocess.CompletedProcess(argv, 0, b"", b"")
        self.mod.kube(["exec", "-i", "worker", "-c", "worker", "--", "cargo", "test"], run=run)
        self.mod.kube(["get", "pod", "worker"], run=run)
        self.assertEqual(calls, [86400, 120])

    def test_failed_api_observation_retains_full_raw_evidence(self):
        records = []
        def transport(argv):
            return subprocess.CompletedProcess(argv, 1, b"full raw observation" * 10000, b"API refused the observed resource")
        with self.assertRaises(RuntimeError):
            self.mod.kube_json(["get", "job", "bound-job"], transport=transport, record=records.append)
        import base64
        self.assertEqual(base64.b64decode(records[0]["stdout_base64"]), b"full raw observation" * 10000)
        self.assertEqual(records[0]["exit"], 1)
        self.assertEqual(records[0]["completion"], "observed")

    def test_source_transfer_accepts_edits_and_refuses_control_or_cache_paths(self):
        argv = self.mod.source_file_argv("put", "crates/core/boss-core/src/lib.rs")
        self.assertEqual(argv[:3], ["/usr/bin/python3", "-I", "-c"])
        self.assertEqual(argv[-2:], ["put", "crates/core/boss-core/src/lib.rs"])
        for path in ("/work/home/.ssh/key", "../control", ".git/config", "apps/web/node_modules/pkg/index.js", "target/debug/boss", ".cargo/credentials.toml", ".config/boss/actor"):
            with self.assertRaises(ValueError):
                self.mod.source_file_argv("get", path)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "crates/core/boss-core/src").mkdir(parents=True)
            argv[3] = argv[3].replace("/workspace/source", str(root))
            edited = b"source edit bytes\n"
            result = subprocess.run(argv, input=edited, capture_output=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "crates/core/boss-core/src/lib.rs").read_bytes(), edited)
            read = self.mod.source_file_argv("get", "crates/core/boss-core/src/lib.rs")
            read[3] = read[3].replace("/workspace/source", str(root))
            result = subprocess.run(read, capture_output=True, check=False)
            self.assertEqual(result.stdout, edited)

    def test_a_hand_put_carries_the_bound_worktree_files_mode(self):
        # Backlog de1ec6d1 (2026-10-22): a hand put named no mode, so an
        # executable script put into a worker landed 644 and its test
        # failed falsely until a chmod inside the worker. The mode is the
        # bound worktree's own file's, the bit git records as 100755.
        with tempfile.TemporaryDirectory() as tmp:
            root, local, worker = Path(tmp) / "control", Path(tmp) / "worktree", Path(tmp) / "worker"
            root.mkdir()
            (local / "infra/dev").mkdir(parents=True)
            (worker / "infra/dev").mkdir(parents=True)
            session = "dev-build-0123456789abcdef"
            self.mod.save_record(root / (session + ".binding.json"), {"session": session, "local_root": str(local), "source_head": "0" * 40})
            (local / "infra/dev/tool.sh").write_bytes(b"#!/bin/sh\n")
            (local / "infra/dev/tool.sh").chmod(0o755)
            (local / "infra/dev/notes.txt").write_bytes(b"notes\n")
            (local / "infra/dev/notes.txt").chmod(0o644)
            (local / "infra/dev/link.sh").symlink_to("tool.sh")
            self.assertEqual(self.mod.hand_put_mode(root, session, "infra/dev/tool.sh"), "755")
            self.assertEqual(self.mod.hand_put_mode(root, session, "infra/dev/notes.txt"), "644")
            # Nothing to read the mode from: the door's old 644, unchanged.
            self.assertIsNone(self.mod.hand_put_mode(root, session, "infra/dev/link.sh"))
            self.assertIsNone(self.mod.hand_put_mode(root, session, "infra/dev/absent.sh"))
            self.assertIsNone(self.mod.hand_put_mode(root, "dev-build-fedcba9876543210", "infra/dev/tool.sh"))
            self.assertIsNone(self.mod.hand_put_mode(root, "../escape", "infra/dev/tool.sh"))
            # Through the worker argv: a replaced executable stays one.
            (worker / "infra/dev/tool.sh").write_bytes(b"old\n")
            (worker / "infra/dev/tool.sh").chmod(0o755)
            argv = self.mod.source_file_argv("put", "infra/dev/tool.sh", self.mod.hand_put_mode(root, session, "infra/dev/tool.sh"))
            argv[3] = argv[3].replace("/workspace/source", str(worker))
            result = subprocess.run(argv, input=b"#!/bin/sh\n", capture_output=True, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((worker / "infra/dev/tool.sh").stat().st_mode & 0o777, 0o755)

    def test_a_hand_put_or_exec_by_id_runs_only_from_the_tree_bound_to_that_worker(self):
        # Backlog f959a6b7 (2026-10-22, run dd16d27a): exec-auto from a
        # builder worktree reached the shared checkout's worker, the one
        # brief and dispatch read gate.sh --roster through. f7b43945 refuses
        # that resolution; the hand doors named the worker BY ID and asked
        # nothing of the caller's tree, so a builder anywhere could still
        # put a file into (or exec in) the checkout's worker.
        with tempfile.TemporaryDirectory() as tmp:
            root, checkout = Path(tmp) / "control", Path(tmp) / "boss"
            builder = checkout / ".claude" / "worktrees" / "agent-x"
            root.mkdir()
            (checkout / "infra" / "dev").mkdir(parents=True)
            (builder / "infra").mkdir(parents=True)
            (builder / ".git").write_text("gitdir: %s\n" % (checkout / ".git" / "worktrees" / "agent-x"))
            elsewhere = Path(tmp) / "wt" / "agent-y"
            elsewhere.mkdir(parents=True)
            session = "dev-build-0123456789abcdef"
            binding = {"session": session, "local_root": str(checkout), "source_head": "0" * 40}
            self.mod.save_record(root / (session + ".binding.json"), binding)
            gate = self.mod.hand_door_binding
            # The bound tree, and any directory of it, is the tree.
            self.assertEqual(gate(root, session, str(checkout)), binding)
            self.assertEqual(gate(root, session, str(checkout / "infra" / "dev")), binding)
            # A worktree nested in it, or a tree beside it, is another tree.
            for cwd in (builder, builder / "infra", elsewhere, Path(tmp)):
                with self.subTest(cwd=cwd):
                    with self.assertRaisesRegex(ValueError, "not the tree bound to worker %s" % session) as refused:
                        gate(root, session, str(cwd))
                    message = str(refused.exception)
                    self.assertIn(str(cwd), message)
                    self.assertIn(str(checkout), message)
                    self.assertIn("--local-root", message)
                    self.assertIn("nothing executed", message)
            # A worker started with no binding has no tree to hold it to.
            self.assertIsNone(gate(root, "dev-build-fedcba9876543210", str(elsewhere)))
            self.assertIsNone(gate(root, "../escape", str(elsewhere)))

    # Backlog 14849e85 (2026-11-20, triage run 08b092d1): three review
    # runs (cdca7429, 7e1d9715, d182e50c) each ended with no verdict on a
    # refused hand exec or exec-auto issued from /work/boss, the cwd every
    # shell call of the seat starts in. A hand exec by id never runs in the
    # caller's cwd, so the cwd was only an ownership assertion; the run is
    # a better one, and it rides on the same line as the command. These
    # fixtures are the controller's own records: a binding and a
    # run-owner record per run, and the shared checkout's binding, which
    # no run owns.
    RUN_A = "4f784b45-3db0-4a15-b150-29e117e0b1ca"
    RUN_B = "9a1e2f30-5b6c-4d7e-8f90-a1b2c3d4e5f6"
    RUN_NONE = "0c1d2e3f-4a5b-4c6d-8e7f-90a1b2c3d4e5"
    SESSION_A = "dev-build-aaaaaaaaaaaaaaaa"
    SESSION_A2 = "dev-build-a2a2a2a2a2a2a2a2"
    SESSION_B = "dev-build-bbbbbbbbbbbbbbbb"
    SESSION_CHECKOUT = "dev-build-cccccccccccccccc"

    def owned_store(self, tmp):
        """A controller store holding run A's and run B's bound trees and the checkout's."""
        root = Path(tmp) / "control"
        root.mkdir(mode=0o700)
        root.chmod(0o700)
        trees = {"A": Path(tmp) / "run-a" / "review-a", "B": Path(tmp) / "run-b" / "review-b"}
        for tree in trees.values():
            (tree / "infra").mkdir(parents=True)
            (tree / ".git").write_text("gitdir: elsewhere\n")
        def bind(session, local_root, run):
            self.mod.save_record(root / (session + ".binding.json"),
                                 {"session": session, "local_root": str(local_root), "source_head": "1" * 40})
            self.mod.save_record(root / (session + ".json"),
                                 {"job": session, "job_uid": "uid-" + session, "pod": "pod", "pod_uid": "pod-uid",
                                  "container_id": "container", "source_head": "1" * 40})
            if run is not None:
                self.mod.save_record(root / (session + ".run-owner.json"),
                                     {"run": run, "session": session, "local_root": str(local_root)})
        bind(self.SESSION_A, trees["A"], self.RUN_A)
        bind(self.SESSION_B, trees["B"], self.RUN_B)
        bind(self.SESSION_CHECKOUT, "/work/boss", None)
        return root, trees, bind

    def drive_owned(self, root, cwd, run, argv):
        """main(argv) as the published door runs it from `cwd` with
        BOSS_AGENT_RUN=`run` (None: unset); returns (exit or the refusal,
        [(session, worker argv)] executed, stderr)."""
        from unittest.mock import patch
        import contextlib
        import io
        ran = []
        def worker_exec(session, worker_argv, stdin, transport):
            ran.append((session.job, worker_argv))
            return subprocess.CompletedProcess(worker_argv, 0, b"", b"")
        m = self.mod
        err = io.BytesIO()
        stream = io.TextIOWrapper(err, write_through=True)
        with contextlib.ExitStack() as stack:
            for name, value in (("source_head", lambda *a: "1" * 40), ("same_worker", lambda *a: None),
                                ("follow", lambda *a: ("1" * 40, "1" * 40)), ("check_binding", lambda *a: None),
                                ("edit_level_hand_in", lambda *a: []), ("caller_input", lambda *a: b""),
                                ("observe", lambda *a: None), ("worker_exec", worker_exec),
                                ("grouped_argv", lambda group, argv: argv), ("drop_worker_group", lambda *a: None)):
                stack.enter_context(patch.object(m, name, value))
            stack.enter_context(patch.object(m.os, "getcwd", lambda: str(cwd)))
            stack.enter_context(patch.dict(os.environ, {"BOSS_AGENT_RUN": run} if run is not None else {}, clear=True))
            stack.enter_context(contextlib.redirect_stderr(stream))
            stack.enter_context(contextlib.redirect_stdout(io.TextIOWrapper(io.BytesIO())))
            try:
                outcome = m.main(argv, root=root)
            except ValueError as refused:
                outcome = refused
            stream.flush()
        return outcome, ran, err.getvalue().decode()

    def test_published_wt_web_observes_a_baseline_on_the_bound_review_worker(self):
        path = Path(__file__).with_name("control-tools.py")
        spec = importlib.util.spec_from_file_location("control_tools", path)
        published = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(published)
        with tempfile.TemporaryDirectory() as tmp:
            root, _, _ = self.owned_store(tmp)
            generation = Path(tmp) / "generation"
            kubeconfig = generation / "infra/dev/kubeconfig"
            kubeconfig.parent.mkdir(parents=True)
            kubeconfig.write_text("apiVersion: v1\nkind: Config\n")

            argv, env = published.tool_plan(generation, "wt-web", ["bun", "--version"],
                                            {"BOSS_AGENT_RUN": self.RUN_A})
            code, ran, _ = self.drive_owned(root, "/work/boss", env.get("BOSS_AGENT_RUN"), argv[3:])
            self.assertEqual(code, 0, code)
            command = ["/workspace/source/infra/dev/wt-web", "bun", "--version"]
            self.assertEqual(ran, [(self.SESSION_A, ["/usr/bin/env", "-C", "/workspace/source", *command])])
            receipts = list(root.glob(self.SESSION_A + ".exec-*.json"))
            terminal, = [json.loads(path.read_text()) for path in receipts if not path.name.endswith(".started.json")]
            self.assertEqual(terminal["completion"], "observed")
            self.assertEqual(terminal["exit"], 0)
            self.assertEqual(terminal["run"], self.RUN_A)
            self.assertEqual(terminal["session"]["job"], self.SESSION_A)
            self.assertEqual(terminal["caller_argv"], command)

            argv, env = published.tool_plan(generation, "wt-web", ["bun", "--version"], {})
            refusal, ran, _ = self.drive_owned(root, "/work/boss", env.get("BOSS_AGENT_RUN"), argv[3:])
            self.assertIsInstance(refusal, ValueError)
            self.assertIn("nothing executed", str(refusal))
            self.assertEqual(ran, [])

    def test_an_exec_auto_from_the_checkout_with_the_owning_run_lands_in_its_bound_tree(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, trees, _ = self.owned_store(tmp)
            for cwd in ("/work/boss", Path(tmp) / "elsewhere", "/work/home"):
                with self.subTest(cwd=cwd):
                    code, ran, stderr = self.drive_owned(root, cwd, self.RUN_A, ["exec-auto", "--", "/bin/true"])
                    self.assertEqual(code, 0, code)
                    self.assertEqual(ran, [(self.SESSION_A, ["/usr/bin/env", "-C", "/workspace/source", "/bin/true"])])
                    # Where it ran is said, not left to be inferred.
                    self.assertIn(str(trees["A"]), stderr)
                    self.assertIn(self.RUN_A, stderr)

    def test_an_exec_auto_naming_a_run_that_owns_no_worker_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, _, _ = self.owned_store(tmp)
            for run in (self.RUN_NONE, "not-a-run", self.RUN_A.upper()):
                with self.subTest(run=run):
                    refused, ran, _ = self.drive_owned(root, "/work/boss", run, ["exec-auto", "--", "/bin/true"])
                    self.assertIsInstance(refused, ValueError)
                    self.assertIn(run, str(refused))
                    self.assertIn("nothing executed", str(refused))
                    self.assertEqual(ran, [])

    def test_an_exec_auto_from_inside_another_runs_tree_is_refused(self):
        # The f959a6b7 guard, kept: a caller standing in run B's tree is not
        # run A's to move, whatever run it names.
        with tempfile.TemporaryDirectory() as tmp:
            root, trees, _ = self.owned_store(tmp)
            for cwd in (trees["B"], trees["B"] / "infra"):
                with self.subTest(cwd=cwd):
                    refused, ran, _ = self.drive_owned(root, cwd, self.RUN_A, ["exec-auto", "--", "/bin/true"])
                    self.assertIsInstance(refused, ValueError)
                    self.assertIn(str(trees["B"]), str(refused))
                    self.assertIn(self.RUN_B, str(refused))
                    self.assertIn("nothing executed", str(refused))
                    self.assertEqual(ran, [])
            # Its own run, or no run, from inside it runs there as before.
            for run in (self.RUN_B, None):
                with self.subTest(run=run):
                    code, ran, _ = self.drive_owned(root, trees["B"], run, ["exec-auto", "--", "/bin/true"])
                    self.assertEqual(code, 0, code)
                    self.assertEqual([session for session, _ in ran], [self.SESSION_B])

    def test_an_exec_auto_whose_run_owns_two_live_bindings_is_refused_naming_both(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, _, bind = self.owned_store(tmp)
            second = Path(tmp) / "run-a" / "second"
            second.mkdir(parents=True)
            bind(self.SESSION_A2, second, self.RUN_A)
            refused, ran, _ = self.drive_owned(root, "/work/boss", self.RUN_A, ["exec-auto", "--", "/bin/true"])
            self.assertIsInstance(refused, ValueError)
            for session in (self.SESSION_A, self.SESSION_A2):
                self.assertIn(session, str(refused))
            self.assertIn("nothing executed", str(refused))
            self.assertEqual(ran, [])
            # A retired one is not live: the run owns one again.
            (root / (self.SESSION_A2 + ".retire-intent.json")).write_text("{}")
            code, ran, _ = self.drive_owned(root, "/work/boss", self.RUN_A, ["exec-auto", "--", "/bin/true"])
            self.assertEqual(code, 0, code)
            self.assertEqual([session for session, _ in ran], [self.SESSION_A])

    def test_an_exec_auto_with_no_run_from_the_checkout_or_outside_every_tree_is_refused_naming_the_trees(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, trees, _ = self.owned_store(tmp)
            for cwd in ("/work/boss", Path(tmp) / "elsewhere"):
                with self.subTest(cwd=cwd):
                    refused, ran, _ = self.drive_owned(root, cwd, None, ["exec-auto", "--", "/bin/true"])
                    self.assertIsInstance(refused, ValueError)
                    message = str(refused)
                    self.assertIn("BOSS_AGENT_RUN=<your run id>", message)
                    for tree in trees.values():
                        self.assertIn(str(tree), message)
                    self.assertIn("nothing executed", message)
                    self.assertEqual(ran, [])

    def test_a_hand_put_or_exec_by_id_proceeds_from_anywhere_for_the_run_that_owns_the_worker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, trees, _ = self.owned_store(tmp)
            gate = self.mod.hand_door_binding
            binding = self.mod.load_record(root / (self.SESSION_A + ".binding.json"))
            for cwd in ("/work/boss", "/work/boss/infra/dev", str(Path(tmp) / "elsewhere"), str(trees["A"])):
                with self.subTest(cwd=cwd):
                    self.assertEqual(gate(root, self.SESSION_A, cwd, self.RUN_A), binding)
            # Through main: the hand exec reaches run A's worker from /work/boss.
            code, ran, _ = self.drive_owned(root, "/work/boss", self.RUN_A, ["exec", self.SESSION_A, "--", "/bin/true"])
            self.assertEqual(code, 0, code)
            self.assertEqual(ran, [(self.SESSION_A, ["/bin/true"])])
            # A run that does not own the worker is refused, naming both runs.
            for run in (self.RUN_B, self.RUN_NONE):
                with self.subTest(run=run):
                    with self.assertRaisesRegex(ValueError, "does not own worker %s" % self.SESSION_A) as refused:
                        gate(root, self.SESSION_A, "/work/boss", run)
                    self.assertIn(run, str(refused.exception))
                    self.assertIn(self.RUN_A, str(refused.exception))
                    self.assertIn("nothing executed", str(refused.exception))
                    refused, ran, _ = self.drive_owned(root, "/work/boss", run, ["exec", self.SESSION_A, "--", "/bin/true"])
                    self.assertIsInstance(refused, ValueError)
                    self.assertEqual(ran, [])
            # Standing inside ANOTHER bound tree is refused even for the owner
            # (f959a6b7): that tree's doors read through its own worker.
            for cwd in (trees["B"], trees["B"] / "infra"):
                with self.subTest(cwd=cwd):
                    with self.assertRaisesRegex(ValueError, "nothing executed") as refused:
                        gate(root, self.SESSION_A, str(cwd), self.RUN_A)
                    self.assertIn(str(trees["B"]), str(refused.exception))
            # No run: the cwd is the only assertion, exactly as before, and
            # the refusal names the run line that would have carried it.
            with self.assertRaisesRegex(ValueError, "not the tree bound to worker %s" % self.SESSION_A) as refused:
                gate(root, self.SESSION_A, "/work/boss", None)
            self.assertIn(str(trees["A"]), str(refused.exception))
            self.assertIn("BOSS_AGENT_RUN=", str(refused.exception))
            refused, ran, _ = self.drive_owned(root, "/work/boss", None, ["exec", self.SESSION_A, "--", "/bin/true"])
            self.assertIsInstance(refused, ValueError)
            self.assertEqual(ran, [])

    def test_database_is_local_disposable_and_cannot_hold_control_credentials(self):
        job = self.spec()
        pod = job["spec"]["template"]["spec"]
        postgres = next(c for c in pod["containers"] if c["name"] == "postgres")
        self.assertFalse(postgres["securityContext"]["allowPrivilegeEscalation"])
        self.assertTrue(postgres["securityContext"]["runAsNonRoot"])
        self.assertEqual(postgres["securityContext"]["capabilities"]["drop"], ["ALL"])
        self.assertEqual({m["name"] for m in postgres["volumeMounts"]}, {"pgdata", "pg-run", "pg-shm", "pg-tmp"})
        self.assertNotIn("workspace", {m["name"] for m in postgres["volumeMounts"]})
        self.assertTrue(all("secret" not in v and "hostPath" not in v for v in pod["volumes"] if v["name"].startswith("pg-")))

    def test_first_identity_refusal_records_the_cause_and_never_executes(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
        records = []
        calls = []
        def inspect(_):
            raise RuntimeError("original worker identity refused")
        def transport(argv, stdin):
            calls.append(argv)
            raise AssertionError("candidate transport must not run")
        with self.assertRaisesRegex(RuntimeError, "original worker identity refused"):
            self.mod.observed_exec(session, ["candidate"], b"", transport, inspect, records.append)
        self.assertEqual(calls, [])
        self.assertEqual(len(records), 1)
        self.assertEqual(records[0]["completion"], "unproven")
        self.assertEqual(records[0]["error"], "original worker identity refused")

    def test_first_identity_refusal_through_the_cli_exits_75_without_a_traceback(self):
        code = r'''
import importlib.util, json, sys
spec = importlib.util.spec_from_file_location("dev_build", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = mod
spec.loader.exec_module(mod)
session = mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
def inspect(_):
    raise RuntimeError("original worker identity refused")
def transport(argv, stdin):
    raise AssertionError("candidate transport must not run")
mod.main = lambda: mod.observed_exec(session, ["candidate"], b"", transport, inspect, lambda receipt: print(json.dumps(receipt)))
sys.exit(mod.cli())
'''
        result = subprocess.run([sys.executable, "-I", "-c", code, self.mod.__file__],
                                capture_output=True, timeout=5, check=False)
        self.assertEqual(result.returncode, 75, result.stderr)
        self.assertIn(b"REFUSED", result.stderr)
        self.assertIn(b"original worker identity refused", result.stderr)
        self.assertNotIn(b"Traceback", result.stderr)
        record = json.loads(result.stdout)
        self.assertEqual(record["completion"], "unproven")
        self.assertEqual(record["error"], "original worker identity refused")

    def test_lost_incarnation_retains_full_output_without_success_receipt(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
        reads = []
        records = []
        def inspect(_):
            reads.append(True)
            if len(reads) == 2:
                raise RuntimeError("worker disappeared")
        def transport(argv, stdin):
            return subprocess.CompletedProcess(argv, 0, b"\xff{" + b"x" * 100000 + b"}", b"diagnostic")
        with self.assertRaisesRegex(RuntimeError, "worker disappeared"):
            self.mod.observed_exec(session, ["candidate"], b"", transport, inspect, records.append)
        # Design 141be047 D1: the started record, then the terminal.
        self.assertEqual([r["completion"] for r in records], ["started", "unproven"])
        record = records[-1]
        self.assertEqual(record["completion"], "unproven")
        import base64
        self.assertEqual(base64.b64decode(record["stdout_base64"]), b"\xff{" + b"x" * 100000 + b"}")
        self.assertEqual(base64.b64decode(record["stderr_base64"]), b"diagnostic")

    def test_timeout_retains_partial_output_and_does_not_retry(self):
        session = self.mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
        calls = []
        records = []
        def transport(argv, stdin):
            calls.append(argv)
            raise subprocess.TimeoutExpired(argv, 1, output=b"full partial evidence", stderr=b"cause")
        with self.assertRaises(subprocess.TimeoutExpired):
            self.mod.observed_exec(session, ["candidate"], b"", transport, lambda _: None, records.append)
        self.assertEqual(len(calls), 1)
        self.assertEqual([r["completion"] for r in records], ["started", "unproven"])
        import base64
        self.assertEqual(base64.b64decode(records[-1]["stdout_base64"]), b"full partial evidence")

    def test_lost_launch_acknowledgment_retains_full_evidence_and_never_retries(self):
        calls = []
        def transport(argv, stdin=None):
            calls.append((argv, stdin))
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items": []}', b"")
            if longhorn_reply(argv):
                return longhorn_reply(argv)
            return subprocess.CompletedProcess(argv, 28, b"returned bytes" * 10000, b"acknowledgment lost")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = {"worker_image": "registry.invalid/build@sha256:" + "b" * 64, "postgres_image": "registry.invalid/postgres@sha256:" + "c" * 64, "forge_url": "http://forge.invalid/owner/repo.git"}
            with self.assertRaises(RuntimeError):
                self.mod.launch("a" * 40, config, root, transport=transport)
            receipts = [json.loads(p.read_text()) for p in root.glob("*.launch-*.json")]
            receipts = [r for r in receipts if r["argv"][0] == "create"]
            self.assertEqual(len(receipts), 1, "a failed launch owes full transport evidence")
            receipt = receipts[0]
            self.assertEqual(base64.b64decode(receipt["stdout_base64"]), b"returned bytes" * 10000)
            self.assertEqual(base64.b64decode(receipt["stderr_base64"]), b"acknowledgment lost")
            self.assertEqual(len(calls), 5)
            self.assertEqual(receipt["exit"], 28)
            self.assertEqual(json.loads(calls[4][1])["kind"], "PersistentVolumeClaim", "a token-bearing init must never start before private fresh storage is acknowledged")

    # Backlog 2346fe79 (2026-10-18): nine workers in one burst each held a
    # 150Gi volume, six failed with no readable cause, and two more could
    # not place storage and sat in Init. The launch abandoned every one.
    def config(self):
        return {"worker_image": "registry.invalid/build@sha256:" + "b" * 64, "postgres_image": "registry.invalid/postgres@sha256:" + "c" * 64, "forge_url": "http://forge.invalid/owner/repo.git"}

    def failing_launch(self, pod_status, events=(), log=b"", log_exit=0, *, job_uid="job-uid", edit_pods=None):
        calls = []
        objects = {}
        def transport(argv, stdin=None):
            calls.append(argv)
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items": []}', b"")
            if longhorn_reply(argv):
                return longhorn_reply(argv)
            if argv[0] == "create":
                obj = json.loads(stdin)
                obj["metadata"]["uid"] = "pvc-uid" if obj["kind"] == "PersistentVolumeClaim" else job_uid
                objects[obj["kind"]] = obj
                return subprocess.CompletedProcess(argv, 0, json.dumps(obj).encode(), b"")
            if argv[0] == "patch":
                volume = objects["PersistentVolumeClaim"]
                volume["metadata"]["ownerReferences"] = json.loads(argv[argv.index("-p") + 1])[1]["value"]
                return subprocess.CompletedProcess(argv, 0, json.dumps(volume).encode(), b"")
            if argv[:2] == ["get", "events"]:
                return subprocess.CompletedProcess(argv, 0, json.dumps({"items": list(events)}).encode(), b"")
            if argv[0] == "logs":
                return subprocess.CompletedProcess(argv, log_exit, log, b"" if log_exit == 0 else b"container is waiting to start")
            job = objects["Job"]
            pod = {"metadata": {"name": "bound-pod", "uid": "pod-uid", "namespace": "boss-dev", "labels": copy.deepcopy(job["spec"]["template"]["metadata"]["labels"]),
                                "ownerReferences": [{"apiVersion": "batch/v1", "kind": "Job", "controller": True, "name": job["metadata"]["name"], "uid": job_uid}]},
                   "spec": job["spec"]["template"]["spec"], "status": pod_status}
            pods = [pod] if edit_pods is None else edit_pods(pod)
            return subprocess.CompletedProcess(argv, 0, json.dumps({"items": pods}).encode(), b"")
        retired = []
        def retire(session):
            retired.append((session.job, session.job_uid, session.volume_uid))
            return {"state": "local execution retired"}
        return calls, transport, retired, retire

    def run_failing_launch(self, root, transport, retire, clock=None, **kwargs):
        from unittest.mock import patch
        ticks = iter(clock or [])
        monotonic = (lambda: next(ticks)) if clock else self.mod.time.monotonic
        with patch.object(self.mod.time, "sleep", lambda _: None), patch.object(self.mod.time, "monotonic", monotonic):
            with self.assertRaises(RuntimeError) as raised:
                self.mod.launch("a" * 40, self.config(), root, transport=transport, retire=retire, **kwargs)
        return str(raised.exception)

    def test_worker_volume_is_bounded_and_launch_refuses_past_the_storage_budget(self):
        held = [{"metadata": {"name": "dev-build-%016x" % i}} for i in range(self.mod.WORKER_VOLUME_LIMIT)]
        held.append({"metadata": {"name": "boss-dev-work"}})
        calls = []
        def transport(argv, stdin=None):
            calls.append(argv)
            return subprocess.CompletedProcess(argv, 0, json.dumps({"items": held}).encode(), b"")
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(RuntimeError) as raised:
                self.mod.launch("a" * 40, self.config(), Path(tmp), transport=transport)
        self.assertIn("worker storage budget", str(raised.exception))
        self.assertIn("dev-build-0000000000000005", str(raised.exception))
        # Reads only (the ceiling now reads Longhorn too, 0c55e31d).
        self.assertEqual({argv[0] for argv in calls}, {"get"}, "a refused budget creates nothing")
        self.assertLessEqual(int(self.mod.WORKER_VOLUME.removesuffix("Gi")), 100)
        self.assertLessEqual(int(self.mod.WORKER_VOLUME.removesuffix("Gi")) * self.mod.WORKER_VOLUME_LIMIT, 600)

    # Backlog b3ad4219 (2026-11-10): the size is a measurement, so its lower
    # bound is one. A builder's worker peaked at 17.9 GB, 16.7 GiB (run
    # c0a4b4cd: cold workspace clippy, a targeted boss-testing test and the
    # full `gate.sh --lint`, df sampled every 3 s inside the worker), and that
    # pre-flight refuses to start with less than GATE_MIN_FREE_GB free on
    # the target (infra/build-floor.env), so a volume under the peak plus
    # that floor would refuse the pre-flight its own door asks for. The
    # floor is read from its one file, never copied here.
    MEASURED_PEAK_GIB = 17

    def test_the_worker_volume_holds_the_measured_peak_and_the_preflight_floor(self):
        env = Path(__file__).resolve().parents[1] / "build-floor.env"
        floors = [line.split("=", 1)[1].strip() for line in env.read_text().splitlines()
                  if line.startswith("GATE_MIN_FREE_GB=")]
        self.assertEqual(len(floors), 1, "build-floor.env sets GATE_MIN_FREE_GB once")
        self.assertGreaterEqual(self.mod.WORKER_VOLUME_GIB, self.MEASURED_PEAK_GIB + int(floors[0]))
        self.assertEqual(self.mod.WORKER_VOLUME, "%dGi" % self.mod.WORKER_VOLUME_GIB)
        # The named cause fires before the volume is truly empty, and well
        # inside it: a threshold near the size would name every failure.
        self.assertLess(self.mod.WORKER_FULL_BYTES, self.mod.WORKER_VOLUME_GIB * GIB // 10)

    # Backlog 8fb56e63 (2026-10-18): the budget above was a read followed
    # by a create, so a burst of starts that all read before any created
    # all passed it, and 2346fe79's incident WAS a burst. Here two starts
    # face five held volumes and each reading start waits (up to a
    # second) for the other to read the same list before it creates.
    def test_two_interleaved_launches_against_five_held_volumes_admit_at_most_one(self):
        import threading
        held = [{"metadata": {"name": "dev-build-%016x" % i}} for i in range(self.mod.WORKER_VOLUME_LIMIT - 1)]
        cluster = threading.Lock()
        both_read = threading.Barrier(2, timeout=1)
        created = []
        def transport(argv, stdin=None):
            if argv[:2] == ["get", "pvc"]:
                with cluster:
                    body = json.dumps({"items": list(held)}).encode()
                try:
                    both_read.wait()
                except threading.BrokenBarrierError:
                    pass
                return subprocess.CompletedProcess(argv, 0, body, b"")
            if longhorn_reply(argv):
                return longhorn_reply(argv)
            obj = json.loads(stdin)
            if argv[0] == "create" and obj["kind"] == "PersistentVolumeClaim":
                obj["metadata"]["uid"] = "pvc-uid-" + obj["metadata"]["name"]
                with cluster:
                    held.append(obj)
                    created.append(obj["metadata"]["name"])
                return subprocess.CompletedProcess(argv, 0, json.dumps(obj).encode(), b"")
            # The Job is refused: what is under test ends at the volume.
            return subprocess.CompletedProcess(argv, 1, b"", b"refused by the test")
        refusals = []
        def start(root):
            try:
                self.mod.launch("a" * 40, self.config(), root, transport=transport)
            except RuntimeError as error:
                refusals.append(str(error))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            starts = [threading.Thread(target=start, args=(root,)) for _ in range(2)]
            for thread in starts:
                thread.start()
            for thread in starts:
                thread.join(timeout=30)
            self.assertFalse(any(thread.is_alive() for thread in starts), "a start never returned")
        self.assertEqual(len(created), 1, "two starts against five held volumes created %s" % created)
        ceiling = "worker storage budget reached: %d of %d" % (self.mod.WORKER_VOLUME_LIMIT, self.mod.WORKER_VOLUME_LIMIT)
        self.assertEqual(len([r for r in refusals if ceiling in r]), 1, refusals)

    # Backlog a386866e (2026-10-19): the count above admitted six 100Gi
    # volumes, but node-disk-usage w-1 (ca3c5881, 22:12Z) read 928.9 GiB
    # capacity and 603.8 GiB available, and Longhorn keeps 25% free, so
    # 371.6 GiB was placeable: three volumes. The fourth start would have
    # been refused at Longhorn's floor, naming the floor and not the
    # budget. The budget now reads the placeable space; the count stays
    # as a ceiling.
    #
    # Backlog b3ad4219 (2026-11-10): the volume was cut from 100Gi to its
    # measured size, so each incident's disk is read at the volume's
    # scale (incident_node): it places the slots it measured then, and
    # the arithmetic under test, not the 100Gi it happened at, is pinned.
    def incident_node(self, name, maximum_gib, available_gib):
        scale = self.mod.WORKER_VOLUME_GIB / 100
        return longhorn_node(name, maximum_gib * scale, available_gib * scale)

    def incident_gib(self, gib):
        return "%.1f" % (gib * self.mod.WORKER_VOLUME_GIB / 100)

    def budget_launch(self, nodes, held_count, floor="25", longhorn_exit=0, retiring=0, overprovision="100", *, node=None):
        held = [{"metadata": {"name": "dev-build-%016x" % i}} for i in range(held_count)]
        held += [{"metadata": {"name": "dev-build-%016x" % i, "deletionTimestamp": "2026-10-22T03:50:00Z"}}
                 for i in range(held_count, held_count + retiring)]
        held.append({"metadata": {"name": "boss-dev-work"}})
        calls = []
        def transport(argv, stdin=None):
            calls.append(argv)
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, json.dumps({"items": held}).encode(), b"")
            reply = longhorn_reply(argv, nodes, floor, overprovision)
            if reply and longhorn_exit:
                return subprocess.CompletedProcess(argv, longhorn_exit, b'{"items": []}', b"Error from server (Forbidden)")
            if reply:
                return reply
            # The volume create is refused: what is under test ends there.
            return subprocess.CompletedProcess(argv, 1, b"", b"refused by the test")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(RuntimeError) as raised:
                self.mod.launch("a" * 40, self.config(), root, transport=transport, node=node)
            if all(argv[0] == "get" for argv in calls):
                self.assertEqual(list(root.glob("*.intent.json")), [])
        return str(raised.exception), [argv[0] for argv in calls]

    # Backlog bf5bc4a1 (2026-10-22 ~03:50Z): a start refused "2 worker
    # volume(s) held (..., dev-build-d58749449442413d)" minutes after d587...
    # was stopped, and read as a stop that had failed. Its volume was
    # marked for deletion. It still COUNTS (review 52a992e6 B1): until
    # pvc-protection lets it go, its replica keeps its whole size in
    # Longhorn's scheduling ledger, which the budget does not read, so
    # admitting a start in its place admits one Longhorn may refuse. The
    # refusal names it as already marked, and sends the operator to wait
    # for it rather than to a stop that has already run.
    def test_a_volume_marked_for_deletion_still_counts_and_the_refusal_says_to_wait(self):
        w1 = self.incident_node("w-1", 928.9, 603.8)
        # 371.6 GiB placeable is three slots: two live and one marked fill them.
        message, verbs = self.budget_launch([w1], 2, retiring=1)
        self.assertIn("worker storage budget reached: 3 worker volume(s) held", message)
        self.assertIn("1 of them already marked for deletion (dev-build-0000000000000002)", message)
        self.assertIn("wait for that rather than stop it again", message)
        self.assertIn("`dev-build stop <name>` can request retirement", message)
        self.assertIn("volume release depends on ownership", message)
        self.assertNotIn("create", verbs)
        # Every held volume already marked: nothing is left to stop.
        message, verbs = self.budget_launch([w1], 0, retiring=3)
        self.assertIn("3 of them already marked for deletion", message)
        self.assertNotIn("dev-build stop", message)
        self.assertNotIn("create", verbs)
        # Nothing marked: the refusal is main's, word for word.
        message, _ = self.budget_launch([w1], 3)
        self.assertNotIn("marked for deletion", message)

    def test_the_volume_ceiling_counts_a_volume_marked_for_deletion_and_says_so(self):
        limit = self.mod.WORKER_VOLUME_LIMIT
        message, verbs = self.budget_launch([], limit - 1, retiring=1)
        self.assertIn("worker storage budget reached: %d of %d worker volumes held" % (limit, limit), message)
        self.assertIn("1 of them already marked for deletion (dev-build-%016x)" % (limit - 1), message)
        self.assertIn("`dev-build stop <name>` can request retirement", message)
        self.assertIn("volume release depends on ownership", message)
        self.assertNotIn("create", verbs)
        # Review 52a992e6 N2: a ceiling made only of marked volumes sends
        # nobody to a stop that has already run.
        message, _ = self.budget_launch([], 0, retiring=limit)
        self.assertIn("%d of them already marked for deletion" % limit, message)
        self.assertNotIn("dev-build stop", message)

    def test_the_storage_budget_is_the_space_longhorn_can_place_not_a_count(self):
        w1 = self.incident_node("w-1", 928.9, 603.8)
        message, verbs = self.budget_launch([w1], 3)
        self.assertIn("worker storage budget reached", message)
        self.assertIn("w-1", message)
        self.assertIn("%s GiB placeable" % self.incident_gib(371.575), message)
        self.assertIn("Longhorn can place 3 of %s" % self.mod.WORKER_VOLUME, message)
        self.assertNotIn("create", verbs, "a refused budget creates nothing")
        # Two held leave room for a third: the start passes the budget and
        # reaches the volume create, which this test refuses.
        message, verbs = self.budget_launch([w1], 2)
        self.assertIn("fresh private volume not acknowledged", message)
        self.assertIn("create", verbs)
        # w-2 rejoining with ~930 GiB placeable admits the fourth.
        w2 = self.incident_node("w-2", 1240, 1240)
        message, verbs = self.budget_launch([w1, w2], 3)
        self.assertIn("fresh private volume not acknowledged", message)

    # Backlog 0c55e31d (decided 20261106_1507Z (5)): worker storage stays
    # the LIVE Longhorn reading, never a published number, so the door
    # states it — at the ceiling too, which used to refuse naming only a
    # count. Six held against a roomy w-2 refuses at the ceiling and names
    # what Longhorn read; an unread Longhorn there says it was not read.
    def test_the_ceiling_refusal_names_the_live_longhorn_reading(self):
        w2 = self.incident_node("w-2", 1240, 1240)
        limit = self.mod.WORKER_VOLUME_LIMIT
        ceiling = "worker storage budget reached: %d of %d" % (limit, limit)
        message, verbs = self.budget_launch([w2], limit)
        self.assertIn(ceiling, message)
        self.assertIn("Longhorn can place 9 of %s" % self.mod.WORKER_VOLUME, message)
        self.assertIn("w-2/u-scratch %s GiB placeable" % self.incident_gib(930), message)
        self.assertNotIn("create", verbs)
        message, verbs = self.budget_launch([w2], limit, longhorn_exit=1)
        self.assertIn(ceiling, message)
        self.assertIn("the live reading was not taken", message)
        self.assertNotIn("create", verbs)

    def test_the_floor_is_read_from_longhorn_and_an_unread_budget_refuses(self):
        w1 = self.incident_node("w-1", 928.9, 603.8)
        # At a 10% floor, 510.9 GiB is placeable: five volumes, so three
        # held admit a fourth. The floor is Longhorn's setting, not ours.
        message, verbs = self.budget_launch([w1], 3, floor="10")
        self.assertIn("fresh private volume not acknowledged", message)
        # No evidence is not a pass: a forbidden read refuses the start.
        message, verbs = self.budget_launch([w1], 0, longhorn_exit=1)
        self.assertIn("worker storage budget cannot be measured", message)
        self.assertNotIn("create", verbs)
        message, verbs = self.budget_launch([w1], 0, floor="most")
        self.assertIn("worker storage budget cannot be measured", message)
        self.assertNotIn("create", verbs)

    def test_all_tagged_not_ready_retries_once_before_any_storage_write(self):
        from unittest.mock import patch
        down = longhorn_node("w-1", 1000, 900, ready=False)
        down["status"]["conditions"][0]["reason"] = "ManagerPodDown"
        up = longhorn_node("w-1", 1000, 900)
        reads, writes = [], []
        def transport(argv, stdin=None):
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items":[]}', b'')
            if argv[:2] == ["get", "nodes.longhorn.io"]:
                reads.append(argv)
                return longhorn_reply(argv, [down] if len(reads) == 1 else [up])
            reply = longhorn_reply(argv)
            if reply is not None:
                return reply
            writes.append(argv)
            self.assertEqual(len(reads), 2, "no create before the second budget snapshot")
            return subprocess.CompletedProcess(argv, 1, b'', b'fixture refuses create')
        with tempfile.TemporaryDirectory() as tmp, patch.object(self.mod.time, "sleep") as pause:
            with self.assertRaisesRegex(RuntimeError, "fresh private volume not acknowledged"):
                self.mod.launch("a" * 40, self.config(), Path(tmp), transport=transport, node="w-1")
        self.assertEqual(len(reads), 2)
        self.assertEqual(len(writes), 1)
        pause.assert_called_once_with(2)

    def test_persistent_manager_drop_names_conditions_and_never_retries_a_third_time(self):
        from unittest.mock import patch
        down = longhorn_node("w-1", 1000, 900, ready=False)
        down["status"]["conditions"][0]["reason"] = "ManagerPodDown"
        reads = []
        def transport(argv, stdin=None):
            self.assertEqual(argv[0], "get", "unready budget must never create")
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items":[]}', b'')
            if argv[:2] == ["get", "nodes.longhorn.io"]:
                reads.append(argv)
            return longhorn_reply(argv, [down])
        with tempfile.TemporaryDirectory() as tmp, patch.object(self.mod.time, "sleep") as pause:
            with self.assertRaisesRegex(RuntimeError, "w-1.*ManagerPodDown"):
                self.mod.launch("a" * 40, self.config(), Path(tmp), transport=transport)
        self.assertEqual(len(reads), 2)
        pause.assert_called_once_with(2)

    def test_pinned_worker_needs_its_own_longhorn_ready_condition_before_creating(self):
        other = longhorn_node("w-1", 1000, 900)
        down = longhorn_node("w-4", 1000, 900, ready=False)
        down["status"]["conditions"][0].update(reason="ManagerPodDown", lastTransitionTime="2026-12-14T17:21:05Z")
        unknown = longhorn_node("w-4", 1000, 900)
        unknown["status"]["conditions"][0]["status"] = "Unknown"
        missing = longhorn_node("w-4", 1000, 900)
        missing["status"]["conditions"] = []
        duplicate = longhorn_node("w-4", 1000, 900)
        duplicate["status"]["conditions"].append({"type": "Ready", "status": "False"})
        for observations, evidence in (
                ([down], "Ready=False.*ManagerPodDown.*2026-12-14T17:21:05Z"),
                ([unknown], "Ready=Unknown"),
                ([], "node record missing"),
                ([missing], "Ready condition missing"),
                ([duplicate], "Ready condition ambiguous"),
                ([down, unknown], "node record ambiguous")):
            with self.subTest(evidence=evidence):
                message, verbs = self.budget_launch([other, *observations], 0, node="w-4")
                self.assertEqual(verbs, ["get"] * 4)
                self.assertRegex(message, "w-4.*" + evidence + ".*nothing created")

    def test_ready_pinned_worker_can_use_a_replica_on_another_node(self):
        replica = longhorn_node("w-1", 1000, 900)
        host = longhorn_node("w-4", 1000, 900, allow=False, tags=())
        host["status"]["conditions"] = disk_conditions(Ready=True, Schedulable=False)
        message, verbs = self.budget_launch([replica, host], 0, node="w-4")
        self.assertIn("fresh private volume not acknowledged", message)
        self.assertEqual(verbs, ["get"] * 4 + ["create"])

    def test_only_disks_longhorn_may_place_on_count_toward_the_budget(self):
        nodes = [longhorn_node("w-1", 928.9, 603.8),
                 longhorn_node("w-2", 1000, 1000, ready=False),
                 longhorn_node("w-3", 1000, 1000, allow=False),
                 longhorn_node("w-4", 1000, 1000, disk_allow=False),
                 longhorn_node("w-5", 1000, 1000, disk_eviction=True),
                 longhorn_node("w-6", 1000, 100)]
        disks = self.mod.placeable_disks(nodes, 25, 100)
        self.assertEqual([(d["node"], d["placeable"] // GIB) for d in disks], [("w-1", 371), ("w-6", 0)])
        message, verbs = self.budget_launch(nodes[1:5], 0)
        self.assertIn("worker storage budget reached", message)
        self.assertIn("no disk", message)
        self.assertNotIn("create", verbs)

    def test_worker_disk_room_is_bounded_by_the_scheduling_ledger(self):
        node = longhorn_node("w-1", 1000, 900)
        node["spec"]["disks"]["u-scratch"]["storageReserved"] = 300 * GIB
        node["status"]["diskStatus"]["u-scratch"]["storageScheduled"] = 650 * GIB
        disks = self.mod.placeable_disks([node], 25, 100)
        self.assertEqual(disks[0]["placeable"], 50 * GIB)
        self.assertEqual(disks[0]["ledger_room"], 50 * GIB)
        self.assertEqual(self.mod.placeable_disks([node], 25, 200)[0]["placeable"], 650 * GIB)
        node["status"]["diskStatus"]["u-scratch"]["storageScheduled"] = 701 * GIB
        self.assertEqual(self.mod.placeable_disks([node], 25, 100)[0]["placeable"], 0)

    def test_the_worker_setting_reads_match_the_narrow_storage_role(self):
        path = Path(__file__).resolve().parents[2] / "infra/cluster/manifests/boss-dev-access.yaml"
        roles = [block for block in path.read_text().split("---")
                 if "\nkind: Role\n" in block and "\n  name: dev-session-storage-read\n" in block]
        self.assertEqual(len(roles), 1)
        names = [line.split(":", 1)[1].strip().strip("[]")
                 for line in roles[0].splitlines() if line.strip().startswith("resourceNames:")]
        self.assertEqual(len(names), 1)
        self.assertEqual({name.strip() for name in names[0].split(",")},
                         {self.mod.LONGHORN_FLOOR_SETTING, self.mod.LONGHORN_OVERPROVISION_SETTING})
        self.assertIn("resources: [settings]\n", roles[0])
        self.assertIn("verbs: [get]\n", roles[0])
        # The comment above the Role is the only written justification for
        # how narrow it is, so it names every setting the grant names
        # (review 82eb5dd5 B1: it read "the ONE setting ... no other name"
        # above a grant of two).
        comment = " ".join(line.lstrip("# ").strip() for line in roles[0].splitlines() if line.startswith("#"))
        for name in names[0].split(","):
            self.assertIn(name.strip(), comment)

    def test_scheduled_volumes_are_not_debited_from_ledger_room_twice(self):
        node = longhorn_node("w-1", 1000, 900)
        size = self.mod.WORKER_VOLUME_GIB
        node["spec"]["disks"]["u-scratch"]["storageReserved"] = 300 * GIB
        node["status"]["diskStatus"]["u-scratch"]["storageScheduled"] = (700 - size) * GIB
        message, verbs = self.budget_launch([node], 2)
        self.assertIn("fresh private volume not acknowledged", message)
        self.assertIn("create", verbs)

    def test_launch_reads_the_ledger_setting_before_any_storage_write(self):
        node = longhorn_node("w-1", 1000, 900)
        node["spec"]["disks"]["u-scratch"]["storageReserved"] = 300 * GIB
        node["status"]["diskStatus"]["u-scratch"]["storageScheduled"] = 701 * GIB
        message, verbs = self.budget_launch([node], 0, overprovision="100")
        self.assertIn("worker storage budget reached", message)
        self.assertIn("ledger", message)
        self.assertNotIn("create", verbs)
        message, verbs = self.budget_launch([node], 0, overprovision="200")
        self.assertIn("fresh private volume not acknowledged", message)
        self.assertIn("create", verbs)
        for value in ("", "unknown", "-1", "1.5"):
            with self.subTest(value=value):
                message, verbs = self.budget_launch([node], 0, overprovision=value)
                self.assertIn("worker storage budget cannot be measured", message)
                self.assertNotIn("create", verbs)

    def test_unplaceable_node_and_disk_conditions_never_create_storage(self):
        for condition in ("node-schedulable", "node-eviction", "disk-ready"):
            with self.subTest(condition=condition):
                node = longhorn_node("w-1", 1000, 900)
                if condition == "node-schedulable":
                    node["status"]["conditions"] = disk_conditions(Ready=True, Schedulable=False)
                elif condition == "node-eviction":
                    node["spec"]["evictionRequested"] = True
                else:
                    node["status"]["diskStatus"]["u-scratch"]["conditions"] = disk_conditions(Ready=False)
                message, verbs = self.budget_launch([node], 0)
                self.assertIn("worker storage budget reached", message)
                self.assertNotIn("create", verbs)

    def test_missing_storage_figures_and_invalid_floor_never_create_storage(self):
        for field in ("storageMaximum", "storageAvailable", "storageScheduled", "storageReserved"):
            with self.subTest(field=field):
                node = longhorn_node("w-1", 1000, 900)
                record = (node["spec"]["disks"]["u-scratch"] if field == "storageReserved"
                          else node["status"]["diskStatus"]["u-scratch"])
                del record[field]
                message, verbs = self.budget_launch([node], 0)
                self.assertIn("worker storage budget cannot be measured", message)
                self.assertNotIn("create", verbs)
        message, verbs = self.budget_launch([longhorn_node("w-1", 1000, 900)], 0, floor="101")
        self.assertIn("worker storage budget cannot be measured", message)
        self.assertNotIn("create", verbs)

    # Backlog e14a472d (option C, David 2026-10-29): the worker volume's
    # class places a replica only on a Longhorn node tagged dev-build, so
    # room on an untagged node (cp-3's system disk read 150 GB placeable
    # on 2026-10-27, beside etcd and the database) is room no worker
    # volume can use. Counted, it admits a start whose volume never
    # places — the 2346fe79 shape. It counts nothing, and with no tagged
    # node the refusal names the tag that is missing.
    def test_only_nodes_carrying_the_worker_class_tag_count_toward_the_budget(self):
        self.assertEqual(self.mod.WORKER_NODE_TAG, "dev-build")
        nodes = [longhorn_node("w-1", 928.9, 603.8),
                 longhorn_node("cp-3", 1000, 900, tags=()),
                 longhorn_node("w-2", 1000, 900, tags=("fast",))]
        disks = self.mod.placeable_disks(nodes, 25, 100)
        self.assertEqual([d["node"] for d in disks], ["w-1"])
        message, verbs = self.budget_launch(nodes[1:], 0)
        self.assertIn("worker storage budget reached", message)
        self.assertIn("tagged dev-build", message)
        self.assertNotIn("create", verbs)

    # Backlog 46328c3a (design 3c475a19 car 2): on 2026-11-12 at 15:29Z two
    # builder runs were refused naming "w-1/default-disk 229-230 GiB
    # placeable ... w-2/default-disk 30.6 GiB placeable": every worker
    # volume shared w-1's 980 PRO default disk with every durable replica,
    # while w-1's Kingston sat idle. The Kingston is now Longhorn disk
    # u-scratch, tagged scratch, and the worker class's diskSelector names
    # that tag, so room on an untagged default disk is room no worker
    # volume can use. Counted, it admits a start whose volume never places
    # (the 2346fe79 shape); it counts nothing, and the reading names the
    # scratch disk.
    def test_only_disks_tagged_scratch_count_toward_the_budget(self):
        self.assertEqual(self.mod.WORKER_DISK_TAG, "scratch")
        w1 = with_disk(longhorn_node("w-1", 928.9, 462, disk="default-disk", disk_tags=()),
                       "u-scratch", 931.5, 931.5, ("scratch",))
        w2 = longhorn_node("w-2", 1000, 280.6, disk="default-disk", disk_tags=())
        w4 = longhorn_node("w-4", 1000, 1000, disk="u-fast", disk_tags=("durable",))
        disks = self.mod.placeable_disks([w1, w2, w4], 25, 100)
        self.assertEqual([(d["node"], d["disk"]) for d in disks], [("w-1", "u-scratch")])
        self.assertEqual(disks[0]["placeable"] // GIB, 698)
        # Held to the ceiling, the reading names the Kingston's room and
        # not the 980 PRO's.
        message, verbs = self.budget_launch([w1, w2, w4], self.mod.WORKER_VOLUME_LIMIT)
        self.assertIn("w-1/u-scratch 698.6 GiB placeable", message)
        self.assertNotIn("default-disk", message)
        self.assertNotIn("u-fast", message)
        self.assertNotIn("create", verbs)
        # Five held on the incident's nodes: the scratch disk admits a sixth.
        message, verbs = self.budget_launch([w1, w2, w4], self.mod.WORKER_VOLUME_LIMIT - 1)
        self.assertIn("fresh private volume not acknowledged", message)
        self.assertIn("create", verbs)
        # Before u-scratch is tagged, nothing counts, and the refusal says
        # which disk tag is missing.
        message, verbs = self.budget_launch([w2, w4], 0)
        self.assertIn("worker storage budget reached", message)
        self.assertIn("disks tagged scratch", message)
        self.assertIn("longhorn-dev-scratch", message)
        self.assertNotIn("create", verbs)

    def test_the_worker_volume_is_cut_from_the_class_that_waits_for_its_pod(self):
        self.assertEqual(self.mod.WORKER_VOLUME_CLASS, "longhorn-dev-scratch")
        created = []
        def transport(argv, stdin=None):
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items": []}', b"")
            reply = longhorn_reply(argv)
            if reply:
                return reply
            if argv[0] == "create":
                created.append(json.loads(stdin))
            return subprocess.CompletedProcess(argv, 1, b"", b"refused by the test")
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(RuntimeError):
                self.mod.launch("a" * 40, self.config(), Path(tmp), transport=transport)
        self.assertEqual([c["kind"] for c in created], ["PersistentVolumeClaim"])
        self.assertEqual(created[0]["spec"]["storageClassName"], "longhorn-dev-scratch")

    def test_storage_that_cannot_be_placed_refuses_by_name_keeps_the_cause_and_retires(self):
        status = {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "True"}],
                  "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"waiting": {"reason": "PodInitializing"}}}]}
        event = {"reason": "FailedAttachVolume", "type": "Warning", "involvedObject": {"kind": "Pod", "name": "bound-pod"},
                 "message": "AttachVolume.Attach failed for volume \"pvc-1\" : volume pvc-1 is not ready for workloads"}
        calls, transport, retired, retire = self.failing_launch(status, [event], log_exit=1)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            message = self.run_failing_launch(root, transport, retire)
            self.assertIn("storage cannot be placed", message)
            self.assertIn("not ready for workloads", message)
            failures = list(root.glob("dev-build-*.failure.json"))
            self.assertEqual(len(failures), 1)
            failure = self.mod.load_record(failures[0])
            self.assertIn("not ready for workloads", failure["cause"])
            self.assertEqual(failure["pod_status"], status)
            self.assertEqual(failure["events"], [event])
            self.assertEqual(retired, [(failure["name"], "job-uid", "pvc-uid")])
            self.assertFalse((root / (failure["name"] + ".json")).exists(), "a failed launch admits no session")
        self.assertLess(len([a for a in calls if a[:2] == ["get", "pods"]]), 20, "refused before the 300 s deadline")

    def test_a_bootstrap_that_exits_keeps_its_log_and_exit_code_and_retires(self):
        status = {"phase": "Failed", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0,
                  "state": {"terminated": {"exitCode": 128, "reason": "Error"}}}]}
        log = b"fatal: remote error: upload-pack: not our ref " + b"a" * 40 + b"\n"
        calls, transport, retired, retire = self.failing_launch(status, log=log)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            message = self.run_failing_launch(root, transport, retire)
            self.assertIn("published-bootstrap exited 128", message)
            self.assertIn("not our ref", message)
            failure = self.mod.load_record(next(root.glob("dev-build-*.failure.json")))
            kept = self.mod.load_record(root / (failure["name"] + ".bootstrap-log.json"))
            self.assertEqual(base64.b64decode(kept["bootstrap_log_base64"]), log)
            self.assertEqual(kept["bootstrap_log_exit"], 0)
            self.assertEqual(len(retired), 1)
        self.assertIn(["logs", "bound-pod", "-c", "published-bootstrap", "--limit-bytes=65536"], calls)

    def test_a_launch_deadline_names_the_last_observed_state_and_retires(self):
        status = {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                  "message": "0/5 nodes are available: 2 Insufficient cpu."}]}
        calls, transport, retired, retire = self.failing_launch(status)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            message = self.run_failing_launch(root, transport, retire, clock=[0, 1, 2, 400, 400, 400])
            self.assertIn("unavailable after 300 seconds", message)
            self.assertIn("Insufficient cpu", message)
            self.assertEqual(len(retired), 1)
            self.assertTrue(list(root.glob("dev-build-*.failure.json")))

    def test_failure_receipt_only_qualifies_the_last_owned_pod_read(self):
        from unittest.mock import patch
        job_uid = "44ffdf73-5062-4a4c-b27d-9be806f66fa6"
        pod_uid = "b7867e58-371c-42af-82fb-233c4524ffb8"
        schedule = {"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                    "lastTransitionTime": "2026-11-23T12:59:00Z", "message": "0/5 nodes are available: 2 Insufficient cpu."}
        status = {"phase": "Pending", "conditions": [schedule]}
        window = ["2026-11-23T13:00:00+00:00", "2026-11-23T13:00:01+00:00",
                  "2026-11-23T13:00:02+00:00", "2026-11-23T13:00:03+00:00"]

        for mode in ("unbound", "assigned", "invalid assignment", "wrong owner", "empty last read", "different affinity", "reversed clock"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                pod_reads = 0

                def edit_pods(pod):
                    nonlocal pod_reads
                    pod_reads += 1
                    pod["metadata"]["uid"] = pod_uid
                    if pod_reads == 2:
                        if mode == "wrong owner":
                            pod["metadata"]["ownerReferences"][0]["uid"] = pod_uid
                        if mode == "empty last read":
                            return []
                        if mode == "assigned":
                            pod["spec"]["nodeName"] = "w-2"
                        if mode == "invalid assignment":
                            pod["spec"]["nodeName"] = []
                        if mode == "different affinity":
                            pod["spec"]["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"] = []
                    return [pod]

                root = Path(tmp)
                _, transport, retired, retire = self.failing_launch(status, job_uid=job_uid, edit_pods=edit_pods)
                times = window if mode != "reversed clock" else window[:2] + list(reversed(window[2:]))
                with patch.object(self.mod, "utc_now", side_effect=times):
                    message = self.run_failing_launch(root, transport, retire, clock=[0, 1, 2, 400, 400, 400], node="w-1")
                failure = self.mod.load_record(next(root.glob("dev-build-*.failure.json")))
                self.assertIn("Insufficient cpu", message)
                self.assertEqual(failure["pod_status"], status)
                self.assertEqual(failure["cause_class"], "capacity")
                self.assertEqual(retired, [(failure["name"], job_uid, "pvc-uid")])
                if mode in ("wrong owner", "empty last read", "reversed clock"):
                    self.assertNotIn("pod_observation", failure)
                    self.assertIn("Pod read: Unknown", message)
                    self.assertNotIn(pod_uid, message)
                    continue
                expected = {"namespace": "boss-dev", "name": "bound-pod", "uid": pod_uid,
                            "read_started_at": window[2], "read_finished_at": window[3]}
                if mode != "invalid assignment":
                    expected["assigned_node"] = "w-2" if mode == "assigned" else None
                if mode != "different affinity":
                    expected["required_node"] = "w-1"
                self.assertEqual(failure["job_uid"], job_uid)
                self.assertEqual(failure["pod_observation"], expected)
                self.assertIn(f"Pod read: boss-dev/bound-pod (UID {pod_uid})", message)
                self.assertIn(f"owner Job {failure['name']} (UID {job_uid})", message)
                self.assertIn(f"controller read {window[2]} to {window[3]}", message)
                assignment = {"assigned": "w-2", "invalid assignment": "Unknown"}.get(mode, "Unassigned")
                self.assertIn(f"assigned node: {assignment}", message)
                required = "Unknown" if mode == "different affinity" else "w-1"
                self.assertIn(f"required node: {required}", message)

    # Backlog 3165dc62 (2026-10-19): the workers store held 1213
    # launch-*.json receipts, 47 MB, from the 10-18 incident: a launch
    # that waits writes one per 2 s poll, each carrying the whole pod
    # list, and a stuck pod answers the same bytes every time. A repeat
    # of a read's last answer is recorded as a pointer to the receipt
    # that holds those bytes, so every poll stays on the record and a
    # stuck launch stores its pod once.
    def test_a_waiting_launch_stores_an_unchanged_answer_once_and_keeps_every_poll(self):
        status = {"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                  "message": "0/5 nodes are available: 2 Insufficient cpu."}]}
        calls, transport, retired, retire = self.failing_launch(status)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.run_failing_launch(root, transport, retire, clock=[0] + [1] * 30 + [400] * 5)
            polls = [a for a in calls if a[:2] == ["get", "pods"]]
            self.assertEqual(len(polls), 30)
            receipts = {p.name: self.mod.load_record(p) for p in root.glob("*.launch-*.json")}
            pods = {n: r for n, r in receipts.items() if r["argv"][:2] == ["get", "pods"]}
            self.assertEqual(len(pods), 30, "every poll keeps a receipt")
            full = [n for n, r in pods.items() if "stdout_base64" in r]
            self.assertEqual(len(full), 1, "an unchanged answer is stored once")
            for name, receipt in pods.items():
                if name in full:
                    continue
                self.assertEqual(receipt["unchanged_from"], full[0])
                self.assertEqual((receipt["completion"], receipt["exit"]), ("observed", 0))
            # Writes are never folded: the Job's creation stays whole.
            creates = [r for r in receipts.values() if r["argv"][0] == "create"]
            self.assertEqual(len(creates), 2)
            self.assertTrue(all("stdout_base64" in r for r in creates))
            self.assertLess(sum(p.stat().st_size for p in root.glob("*.launch-*.json")), 32 * 1024,
                            "thirty polls of one stuck pod no longer store thirty pods")

    def test_a_waiting_pod_is_named_only_at_the_deadline_and_by_its_most_specific_reason(self):
        pulling = {"metadata": {"name": "p"}, "status": {"phase": "Pending",
                   "conditions": [{"type": "Initialized", "status": "False", "reason": "ContainersNotInitialized", "message": "incomplete"}],
                   "initContainerStatuses": [{"name": "published-bootstrap", "state": {"waiting": {"reason": "ImagePullBackOff", "message": "pull denied"}}}]}}
        self.assertIsNone(self.mod.launch_failure(pulling, []))
        self.assertEqual(self.mod.launch_failure(pulling, [], final=True), "published-bootstrap waiting: ImagePullBackOff pull denied")
        started = {"metadata": {"name": "p"}, "status": {"phase": "Pending",
                   "initContainerStatuses": [{"name": "published-bootstrap", "state": {"terminated": {"exitCode": 0}}}],
                   "containerStatuses": [{"name": "worker", "state": {"running": {}}}]}}
        self.assertIsNone(self.mod.launch_failure(started, []), "a bootstrap that succeeded is not a failure")
        self.assertEqual(self.mod.launch_failure(None, [], final=True), "no worker Pod was created")

    # Backlog 8fb56e63 (2026-10-18): events persist for an hour, so an
    # attach warning from before the volume attached still sits beside a
    # pod whose bootstrap is running; that pod's storage WAS placed.
    def test_an_attach_warning_is_fatal_only_while_no_container_has_started(self):
        event = {"reason": "FailedAttachVolume", "type": "Warning",
                 "message": "AttachVolume.Attach failed for volume \"pvc-1\" : volume pvc-1 is not ready for workloads"}
        def pod(*states):
            return {"metadata": {"name": "p"}, "status": {"phase": "Pending",
                    "initContainerStatuses": [{"name": "published-bootstrap", "state": states[0]}],
                    "containerStatuses": [{"name": "worker", "state": state} for state in states[1:]]}}
        waiting = {"waiting": {"reason": "PodInitializing"}}
        self.assertIn("storage cannot be placed", self.mod.launch_failure(pod(waiting), [event]))
        self.assertIsNone(self.mod.launch_failure(pod({"running": {}}), [event]), "a running bootstrap has its volume")
        self.assertIsNone(self.mod.launch_failure(pod({"terminated": {"exitCode": 0}}, waiting), [event]), "a finished bootstrap had its volume")

    def test_a_failed_retirement_still_keeps_and_reports_the_cause(self):
        status = {"phase": "Failed", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0,
                  "state": {"terminated": {"exitCode": 1, "reason": "Error"}}}]}
        calls, transport, retired, _ = self.failing_launch(status)
        def retire(session):
            raise RuntimeError("UID-conditioned Job retirement refused by API")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            message = self.run_failing_launch(root, transport, retire)
            self.assertIn("published-bootstrap exited 1", message)
            self.assertIn("retirement refused by API", message)
            self.assertTrue(list(root.glob("dev-build-*.failure.json")))

    # Backlog bc8db3ba (2026-10-18), reproduced by review 68a60879 of car
    # 83dbb962: a start whose self-retirement failed printed a cause and a
    # path, and the `dev-build stop` it implied refused with File exists.
    def test_a_refused_start_whose_retirement_failed_is_retired_by_stop(self):
        status = {"phase": "Failed", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0,
                  "state": {"terminated": {"exitCode": 128, "reason": "Error"}}}]}
        calls, transport, _, _ = self.failing_launch(status)
        deletes = []
        def delete(name, uid, record):
            deletes.append((name, uid))
            record({"completion": "observed"})
            if len(deletes) == 1:
                raise RuntimeError("API unreachable")
            return {"kind": "Status", "status": "Success"}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            message = self.run_failing_launch(root, transport, lambda session: self.mod.retire_worker(session, root, delete))
            name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
            self.assertIn("API unreachable", message)
            self.assertIn("`dev-build stop %s`" % name, message, "a start that could not retire names the handle")
            session = self.mod.stoppable_session(name, root)
            self.assertEqual(self.mod.retire_worker(session, root, delete)["state"], "local execution retired")
            self.assertEqual(deletes, [(name, "job-uid")] * 2)

    def test_every_refusal_after_the_job_is_acknowledged_names_the_session_and_keeps_the_cause(self):
        waiting = {"phase": "Pending", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"waiting": {"reason": "PodInitializing"}}}]}
        exited = {"phase": "Failed", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"terminated": {"exitCode": 128, "reason": "Error"}}}]}
        def pods_read_fails(argv):
            return subprocess.CompletedProcess(argv, 1, b"", b"connection refused") if argv[:2] == ["get", "pods"] else None
        def two_pods(argv):
            if argv[:2] == ["get", "pods"]:
                return subprocess.CompletedProcess(argv, 0, json.dumps({"items": [{"metadata": {"name": "a"}}, {"metadata": {"name": "b"}}]}).encode(), b"")
        def events_read_fails(argv):
            return subprocess.CompletedProcess(argv, 1, b"", b"connection refused") if argv[:2] == ["get", "events"] else None
        def logs_time_out(argv):
            if argv[0] == "logs":
                raise subprocess.TimeoutExpired(argv, 120, output=b"partial log")
        modes = {"poll read": (waiting, pods_read_fails, "observation failed"),
                 "multiple pods": (waiting, two_pods, "multiple Pods"),
                 "events read": (waiting, events_read_fails, "observation failed"),
                 "bootstrap log timeout": (exited, logs_time_out, "published-bootstrap exited 128")}
        for mode, (status, fault, cause) in modes.items():
            for retires in (False, True):
                with self.subTest(mode=mode, retires=retires), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    _, inner, retired, succeed = self.failing_launch(status)
                    def transport(argv, stdin=None, fault=fault, inner=inner):
                        return fault(argv) or inner(argv, stdin)
                    def fail(session):
                        raise RuntimeError("API unreachable")
                    message = self.run_failing_launch(root, transport, succeed if retires else fail)
                    name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
                    self.assertIn(name, message, "the refusal names its session")
                    self.assertIn(cause, message)
                    failure = self.mod.load_record(root / (name + ".failure.json"))
                    self.assertIn(cause, failure["cause"], "the cause is kept before anything that can time out")
                    if retires:
                        self.assertEqual(retired, [(name, "job-uid", "pvc-uid")])
                    else:
                        self.assertIn("`dev-build stop %s`" % name, message)

    # Design 4e79c324 D6 (backlog d26832f7, 2026-10-29): six of the twenty
    # failure records in the controller store were ONE read, `get pods`,
    # answering `Error from server (Timeout)` while etcd flapped for about
    # 4 s, and each such launch gave up at once, retired its worker and
    # stranded its run. A read is idempotent, so a transient failure of one
    # is read again on the next poll inside the existing 300 s deadline; a
    # write is never blindly retried, and a read still failing at the
    # deadline gives up the way it always did.
    ETCD_TIMEOUT = (b"Error from server (Timeout): the server was unable to return a response in the time allotted, "
                    b"but may still be processing the request (get pods)")
    READY = {"phase": "Running", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}}],
             "containerStatuses": [{"name": "worker", "ready": True, "restartCount": 0, "containerID": "container-id", "state": {"running": {}}},
                                   {"name": "postgres", "ready": True, "restartCount": 0, "containerID": "postgres-id", "state": {"running": {}}}]}
    STARTING = {"phase": "Pending", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"waiting": {"reason": "PodInitializing"}}}]}

    def test_a_read_that_times_out_once_is_read_again_and_the_launch_admits(self):
        from unittest.mock import patch
        # The pods poll fails first; in the second mode the events read
        # (every fifth poll) fails while the pod is still starting.
        for failing, ready_after in ((["get", "pods"], 0), (["get", "events"], 6)):
            with self.subTest(failing=failing), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                _, ready, retired, retire = self.failing_launch(self.READY)
                _, starting, _, _ = self.failing_launch(self.STARTING)
                calls, faults = [], []
                def transport(argv, stdin=None, failing=failing, ready_after=ready_after, ready=ready, starting=starting, calls=calls, faults=faults):
                    calls.append(argv)
                    if argv[:2] == failing and not faults:
                        faults.append(argv)
                        return subprocess.CompletedProcess(argv, 1, b"", self.ETCD_TIMEOUT)
                    # Both fixtures must hold the created objects.
                    if argv[0] in ("create", "patch"):
                        starting(argv, stdin)
                        return ready(argv, stdin)
                    polls = len([a for a in calls if a[:2] == ["get", "pods"]])
                    return (ready if polls > ready_after else starting)(argv, stdin)
                with patch.object(self.mod.time, "sleep", lambda _: None):
                    name = self.mod.launch("a" * 40, self.config(), root, transport=transport, retire=retire, print_session=False)
                self.assertEqual(len(faults), 1, "the transient read failed exactly once")
                self.assertEqual(self.mod.load_record(root / (name + ".json"))["pod"], "bound-pod", "the worker is admitted")
                self.assertFalse((root / (name + ".failure.json")).exists(), "a transient read is not a launch failure")
                self.assertEqual(retired, [], "nothing is retired")
                self.assertEqual(len([a for a in calls if a[0] == "create"]), 2, "a read retry creates nothing")
                kept = [self.mod.load_record(p) for p in root.glob(name + ".launch-*.json")]
                self.assertTrue([r for r in kept if r.get("exit") == 1 and base64.b64decode(r["stderr_base64"]) == self.ETCD_TIMEOUT],
                                "the failed read keeps its receipt")

    def test_a_workers_volume_is_a_clone_of_the_seed_it_is_given_and_of_nothing_else(self):
        # Backlog db949aee: the volume differs in its source alone.
        volumes = []
        for seed in (None, "dev-seed-" + "c" * 12):
            with tempfile.TemporaryDirectory() as tmp:
                _, ready, _, retire = self.failing_launch(self.READY)
                def transport(argv, stdin=None, ready=ready):
                    if argv[0] == "create" and json.loads(stdin)["kind"] == "PersistentVolumeClaim":
                        volumes.append(json.loads(stdin)["spec"])
                    return ready(argv, stdin)
                self.mod.launch("a" * 40, self.config(), Path(tmp), transport=transport, retire=retire, print_session=False, seed=seed)
        self.assertNotIn("dataSource", volumes[0])
        self.assertEqual(volumes[1], {**volumes[0], "dataSource": {"kind": "PersistentVolumeClaim", "name": "dev-seed-" + "c" * 12}})

    def test_a_read_that_keeps_timing_out_gives_up_at_the_deadline_as_before(self):
        calls, inner, retired, retire = self.failing_launch(self.STARTING)
        def transport(argv, stdin=None):
            if argv[:2] == ["get", "pods"]:
                calls.append(argv)
                return subprocess.CompletedProcess(argv, 1, b"", self.ETCD_TIMEOUT)
            return inner(argv, stdin)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            message = self.run_failing_launch(root, transport, retire, clock=[0] + [1] * 4 + [400] * 5)
            name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
            self.assertEqual(len([a for a in calls if a[:2] == ["get", "pods"]]), 4, "read again on every poll until the deadline")
            self.assertIn("worker refused after its Job was acknowledged", message)
            self.assertIn("observation failed", message)
            self.assertIn(name, message)
            self.assertIn("observation failed", self.mod.load_record(root / (name + ".failure.json"))["cause"])
            self.assertEqual(retired, [(name, "job-uid", "pvc-uid")])
            self.assertEqual(len([a for a in calls if a[0] == "create"]), 2, "a read retry creates nothing")

    def test_a_write_that_fails_transiently_is_never_retried(self):
        for verb, kind in (("create", "PersistentVolumeClaim"), ("create", "Job"), ("patch", None)):
            with self.subTest(verb=verb, kind=kind), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                calls, inner, retired, retire = self.failing_launch(self.READY)
                writes = []
                def transport(argv, stdin=None, verb=verb, kind=kind, inner=inner, writes=writes):
                    if argv[0] == verb and (kind is None or json.loads(stdin)["kind"] == kind):
                        writes.append(argv)
                        return subprocess.CompletedProcess(argv, 1, b"", self.ETCD_TIMEOUT)
                    return inner(argv, stdin)
                message = self.run_failing_launch(root, transport, retire)
                self.assertEqual(len(writes), 1, "a failed %s is not retried: %s" % (verb, message))
                self.assertIn("not acknowledged", message)
                self.assertFalse([a for a in calls if a[:2] == ["get", "pods"]], "no worker is observed after a failed write")

    def test_observe_reads_again_after_a_transient_failure_three_tries_at_most(self):
        cases = {"one timeout": ([self.ETCD_TIMEOUT], None, 2),
                 "one transport timeout": (["expired"], None, 2),
                 "always timing out": ([self.ETCD_TIMEOUT] * 9, RuntimeError, 3),
                 "forbidden": ([b"Error from server (Forbidden): pods is forbidden"], RuntimeError, 1)}
        for mode, (faults, refused, job_reads) in cases.items():
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, objects, calls, _ = self.recovery_fixture(root)
                pending = list(faults)
                def transport(argv, stdin=None, pending=pending, objects=objects, calls=calls):
                    calls.append(argv)
                    if argv[:2] == ["get", "job"] and pending:
                        fault = pending.pop(0)
                        if fault == "expired":
                            raise subprocess.TimeoutExpired(argv, 120)
                        return subprocess.CompletedProcess(argv, 1, b"", fault)
                    value = objects[{"job": "job", "pod": "pod", "pvc": "volume"}[argv[1]]]
                    return subprocess.CompletedProcess(argv, 0, json.dumps(value).encode(), b"")
                slept = []
                session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
                if refused:
                    with self.assertRaises(refused):
                        self.mod.observe(session, root=root, transport=transport, sleep=slept.append)
                else:
                    self.assertEqual(self.mod.observe(session, root=root, transport=transport, sleep=slept.append), objects["pod"])
                self.assertEqual(len([c for c in calls if c[:2] == ["get", "job"]]), job_reads)
                self.assertEqual(len(slept), job_reads - 1)
                self.assertLessEqual(sum(slept), 12, "three tries span about 10 s")
                self.assertTrue(all(call[0] == "get" for call in calls))
                self.assertEqual(len(list((root / "observations" / name).glob(name + ".observation-*.json"))),
                                 len(calls), "every read keeps its receipt")

    def test_a_changed_job_whose_retirement_is_on_file_is_refused_as_retired(self):
        # Backlog bdc1ae74: run 7be3b3be's pre-flight ended "worker Job
        # changed" 31 s after its worker's retire-intent was written, and
        # the refusal sent its reader looking for a lost Job.
        for requested in (False, True):
            with self.subTest(requested=requested), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, objects, _, _ = self.recovery_fixture(root)
                session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
                objects["job"]["metadata"]["deletionTimestamp"] = "2026-12-13T16:55:09Z"
                intent = root / (name + ".retire-intent.json")
                if requested:
                    self.mod.save_record(intent, {"session": self.mod.asdict(session)})
                def transport(argv, objects=objects):
                    return subprocess.CompletedProcess(argv, 0, json.dumps(objects[argv[1]]).encode(), b"")
                with self.assertRaises(RuntimeError) as refused:
                    self.mod.observe(session, root=root, transport=transport)
                message = str(refused.exception)
                self.assertTrue(message.startswith("worker Job changed"), message)
                self.assertEqual("retirement was requested" in message and str(intent) in message, requested, message)

    def test_observation_publication_orders_originals_under_the_session_lock(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, objects, _, _ = self.recovery_fixture(root)
            session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid",
                                       "container-id", "a" * 40, "volume-uid")
            save = self.mod.save_record
            case = {"job": "job", "pod": "pod", "pvc": "volume"}

            def transport(argv):
                return subprocess.CompletedProcess(argv, 0, json.dumps(objects[case[argv[1]]]).encode(), b"")

            def save_while_locked(path, record):
                with self.assertRaises(BlockingIOError):
                    with self.mod.controller_lock(root / (name + ".observation.lock"), wait=False):
                        self.fail("a second controller took the publication lock")
                save(path, record)

            with patch.object(self.mod, "save_record", side_effect=save_while_locked):
                self.assertEqual(self.mod.observe(session, root, transport), objects["pod"])
            shard = root / "observations" / name
            records = sorted((self.mod.load_record(p) for p in shard.glob(name + ".observation-*.json")),
                             key=lambda row: row["publication_order"]["monotonic_ns"])
            self.assertEqual([row["argv"][1] for row in records], ["job", "pod", "pvc"])
            self.assertEqual(len({(row["publication_order"]["boot_id"], row["publication_order"]["time_namespace"])
                                  for row in records}), 1)
            self.assertTrue(all(row["publication_order"]["job_uid"] == session.job_uid for row in records))

    def test_unread_observation_clock_preserves_the_original_without_an_order(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, objects, _, _ = self.recovery_fixture(root)
            session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid",
                                       "container-id", "a" * 40, "volume-uid")
            case = {"job": "job", "pod": "pod", "pvc": "volume"}

            def transport(argv):
                return subprocess.CompletedProcess(argv, 0, json.dumps(objects[case[argv[1]]]).encode(), b"")

            with patch.object(self.mod, "BOOT_ID", root / "unavailable-boot-id"):
                self.assertEqual(self.mod.observe(session, root, transport), objects["pod"])
            shard = root / "observations" / name
            records = [self.mod.load_record(p) for p in shard.glob(name + ".observation-*.json")]
            self.assertEqual(len(records), 3)
            for row in records:
                self.assertIsNone(row["publication_order"])
                self.assertEqual(json.loads(base64.b64decode(row["stdout_base64"])), objects[case[row["argv"][1]]])

    def test_observation_receipts_live_in_their_sessions_shard_not_the_flat_store(self):
        # Backlog ca0349c1: every observe() wrote three receipts into the one
        # flat store, and nothing retires them. Measured 2026-12-04 00:12Z:
        # 333,401 entries, 202,617 of them observations, 15,882 observations
        # written in the last day out of about 28,000 new entries. Every
        # controller scan of the store (bindings, owned-runs) pays for each
        # one. A session's shard is the unit its run owns, so the flat store
        # stops growing by observations and the whole shard is the future
        # retirement unit; no existing receipt moves.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, objects, _, _ = self.recovery_fixture(root)
            session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid",
                                       "container-id", "a" * 40, "volume-uid")
            case = {"job": "job", "pod": "pod", "pvc": "volume"}

            def transport(argv):
                return subprocess.CompletedProcess(argv, 0, json.dumps(objects[case[argv[1]]]).encode(), b"")

            flat_before = sorted(p.name for p in root.iterdir())
            self.assertEqual(self.mod.observe(session, root, transport), objects["pod"])
            self.assertEqual(self.mod.observation_shard(root, name), root / "observations" / name)
            shard = root / "observations" / name
            self.assertEqual(len(list(shard.glob(name + ".observation-*.json"))), 3)
            self.assertEqual(sorted(p.name for p in root.iterdir() if ".observation-" in p.name), [],
                             "no observation receipt is written into the flat store")
            self.assertEqual(sorted(set(p.name for p in root.iterdir()) - set(flat_before)),
                             sorted(["observations", name + ".observation.lock"]),
                             "the flat store gains one shard root, not one entry per read")
            for directory in (root / "observations", shard):
                self.assertTrue(directory.is_dir() and not directory.is_symlink())
                self.assertEqual(directory.stat().st_mode & 0o077, 0, "a shard is private to the controller")

    def test_an_unsafe_observation_shard_refuses_before_any_read(self):
        # The shard is a path the controller writes evidence into, so it is
        # held to the store's own rule (run_verb): a directory, ours, private.
        # A symlink is never followed and a shard open to others is refused.
        cases = {"symlinked shard": lambda root, name, elsewhere: (
                     (root / "observations").mkdir(mode=0o700),
                     (root / "observations" / name).symlink_to(elsewhere, target_is_directory=True)),
                 "symlinked shard root": lambda root, name, elsewhere: (
                     (root / "observations").symlink_to(elsewhere, target_is_directory=True)),
                 "shard open to others": lambda root, name, elsewhere: (
                     (root / "observations").mkdir(mode=0o700),
                     (root / "observations" / name).mkdir(mode=0o700),
                     (root / "observations" / name).chmod(0o755)),
                 "shard is a file": lambda root, name, elsewhere: (
                     (root / "observations").mkdir(mode=0o700),
                     (root / "observations" / name).write_text("not a directory"))}
        for mode, plant in cases.items():
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp, \
                    tempfile.TemporaryDirectory() as elsewhere:
                root = Path(tmp)
                name, objects, _, _ = self.recovery_fixture(root)
                session = self.mod.Session(name, "job-uid", name + "-pod", "pod-uid",
                                           "container-id", "a" * 40, "volume-uid")
                plant(root, name, Path(elsewhere))
                reads = []

                def transport(argv):
                    reads.append(argv)
                    return subprocess.CompletedProcess(argv, 0, json.dumps({"job": objects["job"]}).encode(), b"")

                with self.assertRaisesRegex(ValueError, "observation shard"):
                    self.mod.observe(session, root, transport)
                self.assertEqual(reads, [], "the shard is judged before any read it would leave unrecorded")
                self.assertEqual(list(Path(elsewhere).iterdir()), [], "nothing is written through a symlink")
                self.assertEqual([p.name for p in root.iterdir() if ".observation-" in p.name], [])
        with tempfile.TemporaryDirectory() as tmp:
            for bad in ("../dev-build-1234567890abcdef", "dev-build-12/4567890abcdef", "worker"):
                with self.subTest(session=bad), self.assertRaisesRegex(ValueError, "observation shard"):
                    self.mod.observation_shard(Path(tmp), bad)
            self.assertEqual(list(Path(tmp).iterdir()), [], "a refused session name creates nothing")

    def test_observation_clock_refuses_shifted_or_unjoined_time_namespaces(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            offsets = Path(tmp) / "offsets"
            offsets.write_text("monotonic          10         0\nboottime            0         0\n")
            session = self.mod.Session("dev-build-0123456789abcdef", "job-uid", "pod", "pod-uid",
                                       "container-id", "a" * 40, "volume-uid")
            with patch.object(self.mod, "TIME_NAMESPACE_OFFSETS", offsets):
                self.assertIsNone(self.mod.observation_publication_order(session))
                offsets.write_text("monotonic           0         0\nboottime            0         0\n")
                with patch.object(self.mod.os, "readlink", side_effect=["time:[1]", "time:[2]"]):
                    self.assertIsNone(self.mod.observation_publication_order(session))

    def test_stop_finds_an_unadmitted_worker_by_its_acknowledged_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, _, calls, _ = self.recovery_fixture(root)
            session = self.mod.stoppable_session(name, root)
            self.assertEqual((session.job, session.job_uid, session.volume_uid, session.source_head), (name, "job-uid", "volume-uid", "a" * 40))
            self.assertEqual(calls, [], "finding the record reads no cluster state")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, _, _, _ = self.recovery_fixture(root, acknowledged=False)
            with self.assertRaisesRegex(ValueError, str(root)):
                self.mod.stoppable_session(name, root)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, _, _, _ = self.recovery_fixture(root)
            admitted = self.mod.Session(name, "admitted-uid", "pod", "pod-uid", "container-id", "a" * 40, "volume-uid")
            self.mod.save_record(root / (name + ".json"), self.mod.asdict(admitted))
            self.assertEqual(self.mod.stoppable_session(name, root), admitted, "an admitted session's own record wins")

    def test_stop_retires_a_matching_job_after_its_create_answer_was_lost(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, objects, calls, transport = self.recovery_fixture(root, acknowledged=False)
            failed = {"argv": ["create", "-f", "-", "-o", "json"], "completion": "observed",
                      "exit": 1, "stdout_base64": "", "stderr_base64": base64.b64encode(b"etcdserver: request timed out").decode()}
            self.mod.save_record(root / (name + ".launch-timeout.json"), failed)
            retired = []
            def retire(session):
                retired.append(session)
                return self.mod.retire_worker(session, root, lambda *args: {"kind": "Status", "status": "Success"})
            result = self.mod.stop(name, root, retire, transport=transport)
            self.assertTrue(result["job_delete_acknowledged"])
            self.assertEqual([(s.job_uid, s.volume_uid) for s in retired], [("job-uid", "volume-uid")])
            self.assertEqual(self.mod.load_record(root / (name + ".launch-timeout.json")), failed)
            adoption = self.mod.load_record(root / (name + ".stop-adoption.json"))
            self.assertFalse(adoption["creation_acknowledged"])
            self.assertEqual(adoption["session"]["job_uid"], "job-uid")
            objects["job"]["metadata"]["uid"] = "replacement"
            with self.assertRaisesRegex(RuntimeError, "changed"):
                self.mod.stop(name, root, retire, transport=transport)
            self.assertEqual(retired[-1].job_uid, "job-uid", "retry must never adopt a replacement")
            with self.assertRaises(ValueError):
                self.mod.recover_start(name, root, transport=transport)

    def test_stop_observed_adoption_refuses_changed_job_volume_or_unread_identity(self):
        changes = {
            "job namespace": lambda o: o["job"]["metadata"].update(namespace="other"),
            "job spec": lambda o: o["job"]["spec"]["template"]["spec"].update(hostNetwork=True),
            "job labels": lambda o: o["job"]["metadata"]["labels"].update({"boss.dev/purpose": "other"}),
            "volume uid": lambda o: o["volume"]["metadata"].update(uid="replacement"),
            "volume owner": lambda o: o["volume"]["metadata"]["ownerReferences"][0].update(uid="other"),
            "extra owner": lambda o: o["volume"]["metadata"]["ownerReferences"].append({"kind": "Job", "uid": "other"}),
            "missing job uid": lambda o: o["job"]["metadata"].pop("uid"),
            "volume namespace": lambda o: o["volume"]["metadata"].update(namespace="other"),
        }
        for case, change in changes.items():
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, _, _, transport = self.recovery_fixture(root, acknowledged=False, mutate=change)
                with self.assertRaises((ValueError, RuntimeError)):
                    self.mod.stop(name, root, lambda _: self.fail("unsafe retirement"), transport=transport)
                self.assertFalse((root / (name + ".stop-adoption.json")).exists())

    def test_stop_adoption_keeps_first_uid_when_delete_answer_is_lost(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, objects, calls, transport = self.recovery_fixture(root, acknowledged=False)
            deleted = []
            def delete(job, uid, record):
                deleted.append(uid)
                if len(deleted) == 1:
                    raise subprocess.TimeoutExpired(["delete", job], 120)
                raise RuntimeError("UID precondition rejected replacement")
            def retire(session):
                return self.mod.retire_worker(session, root, delete)
            with self.assertRaises(subprocess.TimeoutExpired):
                self.mod.stop(name, root, retire, transport=transport)
            objects["job"]["metadata"]["uid"] = "replacement"
            with self.assertRaisesRegex(RuntimeError, "changed"):
                self.mod.stop(name, root, retire, transport=transport)
            self.assertEqual(deleted, ["job-uid"], "the replacement is refused before another delete")

    def test_stop_adoption_refuses_unread_identity_without_retirement(self):
        for kind in ("job", "pvc"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, _, _, inner = self.recovery_fixture(root, acknowledged=False)
                def unread(argv, stdin=None):
                    if argv[:2] == ["get", kind]:
                        return subprocess.CompletedProcess(argv, 1, b"", b"API unavailable")
                    return inner(argv, stdin)
                with self.assertRaises(RuntimeError):
                    self.mod.stop(name, root, lambda _: self.fail("unread must not retire"), transport=unread)
                self.assertFalse((root / (name + ".stop-adoption.json")).exists())

    # Review d7990404 measured this via launch(), not recovery_fixture:
    # create may commit without ACK, BEFORE launch can bind PVC ownership.
    def committed_unacknowledged_launch(self, root, how):
        state, calls = {}, []
        def launching(argv, stdin=None):
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items": []}', b"")
            if longhorn_reply(argv):
                return longhorn_reply(argv)
            obj = json.loads(stdin)
            if obj["kind"] == "Job":
                state["job"] = copy.deepcopy(obj)
                state["job"]["metadata"]["uid"] = "committed-job-uid"
                if how == "timeout":
                    raise subprocess.TimeoutExpired(argv, 120)
                return subprocess.CompletedProcess(argv, 1, b"", b"etcdserver: request timed out")
            obj["metadata"].update(uid="pvc-uid", resourceVersion="7")
            state["volume"] = copy.deepcopy(obj)
            return subprocess.CompletedProcess(argv, 0, json.dumps(obj).encode(), b"")
        with self.assertRaises(RuntimeError):
            self.mod.launch("a" * 40, self.config(), root, transport=launching,
                            retire=lambda _: self.fail("unknown create cannot retire during launch"))
        name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
        self.assertFalse(state["volume"]["metadata"].get("ownerReferences"))
        self.assertTrue(self.mod.native_job_matches(state["job"], self.mod.retained_intent(name, root)["job"]))
        def cluster(argv, stdin=None):
            calls.append(argv)
            if argv[:2] in (["get", "job"], ["get", "pvc"]):
                obj = state["job" if argv[1] == "job" else "volume"]
                return subprocess.CompletedProcess(argv, 0, json.dumps(obj).encode() if obj else b"", b"")
            if argv[:2] == ["patch", "pvc"]:
                patch = json.loads(argv[argv.index("-p") + 1])
                meta = state["volume"]["metadata"]
                self.assertEqual(patch[:2], [{"op":"test", "path":"/metadata/uid", "value":meta["uid"]},
                                            {"op":"test", "path":"/metadata/resourceVersion", "value":meta["resourceVersion"]}])
                meta["ownerReferences"] = patch[2]["value"]
                meta["resourceVersion"] = str(int(meta["resourceVersion"]) + 1)
                return subprocess.CompletedProcess(argv, 0, json.dumps(state["volume"]).encode(), b"")
            self.fail("unexpected lifecycle call %s" % argv)
        return name, state, calls, cluster

    def test_real_missing_create_ack_binds_unowned_volume_before_uid_retirement(self):
        for how in ("exit1", "timeout"):
            with self.subTest(how=how), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, state, calls, cluster = self.committed_unacknowledged_launch(root, how)
                originals = {p.name:p.read_bytes() for p in root.glob(name + ".launch-*.json")}
                deleted = []
                def delete(job, uid, record):
                    self.assertEqual(state["volume"]["metadata"]["ownerReferences"],
                                     [{"apiVersion":"batch/v1", "kind":"Job", "name":name, "uid":uid}])
                    deleted.append(uid)
                    state["job"] = None
                    return {"kind":"Status", "status":"Success"}
                def retire(session):
                    return self.mod.retire_worker(session, root, delete)
                result = self.mod.stop(name, root, retire, transport=cluster)
                self.assertTrue(result["volume_handed_to_gc"])
                self.assertEqual(deleted, ["committed-job-uid"])
                self.assertFalse(self.mod.load_record(root / (name + ".stop-adoption.json"))["creation_acknowledged"])
                self.assertEqual({p.name:p.read_bytes() for p in root.glob(name + ".launch-*.json")}, originals)
                self.mod.stop(name, root, retire, transport=cluster)
                self.assertEqual(len(deleted), 1)
                self.assertEqual(sum(a[0] == "patch" for a in calls), 1)
                with self.assertRaises(ValueError):
                    self.mod.recover_start(name, root, transport=cluster)

    def test_missing_create_ack_job_never_appears_keeps_existing_volume_release(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            name, state, _, cluster = self.committed_unacknowledged_launch(root, "timeout")
            state["job"] = None
            result = self.mod.stop(name, root, lambda _:self.fail("no Job to retire"), transport=cluster)
            self.assertEqual(result["state"], "volume released to garbage collection")
            self.assertTrue(state["volume"]["metadata"]["ownerReferences"])
            self.assertFalse((root / (name + ".stop-adoption.json")).exists())

    def test_unowned_adoption_retries_lost_owner_patch_without_rebinding_replacements(self):
        for mode in ("committed", "not-committed", "job-replaced", "pvc-replaced", "foreign-owner"):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, state, calls, inner = self.committed_unacknowledged_launch(root, "timeout")
                deletes, patches = [], []
                def lost_patch(argv, stdin=None):
                    if argv[:2] == ["patch", "pvc"]:
                        patches.append(argv)
                        # Identity must be pinned BEFORE an uncertain write.
                        self.assertEqual(self.mod.load_record(root / (name + ".stop-adoption.json"))["session"]["job_uid"], "committed-job-uid")
                        if mode != "not-committed":
                            inner(argv, stdin)
                        raise subprocess.TimeoutExpired(argv, 120)
                    return inner(argv, stdin)
                def delete(job, uid, record):
                    deletes.append(uid)
                    state["job"] = None
                    return {"kind":"Status", "status":"Success"}
                def retire(session):
                    return self.mod.retire_worker(session, root, delete)
                with self.assertRaises(subprocess.TimeoutExpired):
                    self.mod.stop(name, root, retire, transport=lost_patch)
                self.assertEqual(deletes, [], "no owner ACK, no delete")
                if mode == "job-replaced": state["job"]["metadata"]["uid"] = "replacement"
                if mode == "pvc-replaced": state["volume"]["metadata"]["uid"] = "replacement"
                if mode == "foreign-owner": state["volume"]["metadata"]["ownerReferences"][0]["uid"] = "foreign"
                if mode in ("job-replaced", "pvc-replaced", "foreign-owner"):
                    with self.assertRaises(RuntimeError):
                        self.mod.stop(name, root, retire, transport=inner)
                    self.assertEqual(deletes, [])
                else:
                    result = self.mod.stop(name, root, retire, transport=inner)
                    self.assertTrue(result["volume_handed_to_gc"])
                    self.assertEqual(deletes, ["committed-job-uid"])
                    self.assertEqual(sum(a[0] == "patch" for a in calls), 1)

    def test_unowned_adoption_lost_delete_answer_preserves_owner_and_original_uid(self):
        for replacement in (False, True):
            with self.subTest(replacement=replacement), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, state, calls, cluster = self.committed_unacknowledged_launch(root, "exit1")
                deleted = []
                def delete(job, uid, record):
                    deleted.append(uid)
                    if len(deleted) == 1:
                        state["job"] = None
                        raise subprocess.TimeoutExpired(["delete", job], 120)
                    return self.notfound(name)
                def retire(session):
                    return self.mod.retire_worker(session, root, delete)
                original = copy.deepcopy(state["job"])
                with self.assertRaises(subprocess.TimeoutExpired):
                    self.mod.stop(name, root, retire, transport=cluster)
                if replacement:
                    original["metadata"]["uid"] = "replacement"
                    state["job"] = original
                    with self.assertRaisesRegex(RuntimeError, "changed"):
                        self.mod.stop(name, root, retire, transport=cluster)
                    self.assertEqual(deleted, ["committed-job-uid"])
                else:
                    result = self.mod.stop(name, root, retire, transport=cluster)
                    self.assertTrue(result["job_absent"])
                    self.assertTrue(result["volume_handed_to_gc"])
                    self.assertEqual(deleted, ["committed-job-uid", "committed-job-uid"])
                self.assertEqual(sum(a[0] == "patch" for a in calls), 1)

    def test_unowned_adoption_unread_recheck_cannot_patch_or_delete(self):
        for kind in ("job", "pvc"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                name, _, calls, inner = self.committed_unacknowledged_launch(root, "timeout")
                reads = 0
                def unread(argv, stdin=None):
                    nonlocal reads
                    if argv[:2] == ["get", kind]:
                        reads += 1
                        if reads == 2:
                            return subprocess.CompletedProcess(argv, 1, b"", b"API unread")
                    return inner(argv, stdin)
                with self.assertRaises(RuntimeError):
                    self.mod.stop(name, root, lambda _:self.fail("unread must not delete"), transport=unread)
                self.assertFalse(any(a[0] == "patch" for a in calls))
                self.assertFalse((root / (name + ".stop-volume-bound.json")).exists())

    # Backlog 86bd9fb8 (review ca8d3763 of car 559cfe13, 2026-10-19): a
    # Job create that failed after the PVC create left a 100Gi volume with
    # no owner. It counted toward WORKER_VOLUME_LIMIT, and the refusal
    # that named it said `dev-build stop <name>` releases one, while stop
    # refused it: no acknowledged Job. These pin the release.
    def unowned_volume_cluster(self, job=None, owners=None, present=True):
        """A cluster holding one unowned worker volume and, maybe, a Job."""
        calls, state = [], {"volume": None}
        def volume(name):
            if state["volume"] is None:
                state["volume"] = {"apiVersion": "v1", "kind": "PersistentVolumeClaim",
                                   "metadata": {"name": name, "namespace": "boss-dev", "uid": "pvc-uid",
                                                "resourceVersion": "7", "ownerReferences": owners or []}}
            return state["volume"]
        def transport(argv, stdin=None):
            calls.append(argv)
            if argv[:2] == ["get", "job"]:
                self.assertIn("--ignore-not-found", argv)
                return subprocess.CompletedProcess(argv, 0, json.dumps(job).encode() if job else b"", b"")
            if argv[:2] == ["get", "pvc"]:
                self.assertIn("--ignore-not-found", argv)
                return subprocess.CompletedProcess(argv, 0, json.dumps(volume(argv[2])).encode() if present else b"", b"")
            if argv[:2] == ["patch", "pvc"]:
                patch = json.loads(argv[argv.index("-p") + 1])
                self.assertEqual(patch[:2], [{"op": "test", "path": "/metadata/uid", "value": "pvc-uid"},
                                             {"op": "test", "path": "/metadata/resourceVersion", "value": "7"}])
                current = volume(argv[2])
                current["metadata"]["ownerReferences"] = patch[2]["value"]
                current["metadata"]["resourceVersion"] = "8"
                return subprocess.CompletedProcess(argv, 0, json.dumps(current).encode(), b"")
            self.fail("unexpected cluster call %s" % argv)
        return calls, transport, state

    def job_create_fails(self, argv, stdin=None):
        if argv[:2] == ["get", "pvc"]:
            return subprocess.CompletedProcess(argv, 0, b'{"items": []}', b"")
        if longhorn_reply(argv):
            return longhorn_reply(argv)
        obj = json.loads(stdin)
        if obj["kind"] == "Job":
            return subprocess.CompletedProcess(argv, 1, b"", b"admission webhook denied the request")
        obj["metadata"]["uid"] = "pvc-uid"
        return subprocess.CompletedProcess(argv, 0, json.dumps(obj).encode(), b"")

    def test_a_job_create_failure_leaves_a_volume_that_stop_releases(self):
        def retire(session):
            self.fail("a launch with no acknowledged Job has no Job to retire")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(RuntimeError) as raised:
                self.mod.launch("a" * 40, self.config(), root, transport=self.job_create_fails, retire=retire)
            name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
            self.assertIn("`dev-build stop %s`" % name, str(raised.exception), "the refusal names the handle that releases the volume")
            calls, cluster, state = self.unowned_volume_cluster()
            released = self.mod.stop(name, root, retire, transport=cluster)
            self.assertEqual(released["state"], "volume released to garbage collection")
            self.assertTrue(released["volume_uid_acknowledged"])
            owner = state["volume"]["metadata"]["ownerReferences"]
            self.assertEqual(len(owner), 1)
            self.assertEqual((owner[0]["apiVersion"], owner[0]["kind"], owner[0]["name"]), ("batch/v1", "Job", name))
            self.assertNotIn(owner[0]["uid"], ("pvc-uid", ""), "the owner names a Job that was never created")
            self.assertEqual([argv[:2] for argv in calls], [["get", "job"], ["get", "pvc"], ["patch", "pvc"]])
            self.assertEqual(self.mod.load_record(root / (name + ".volume-released.json")), released)
            self.assertEqual(self.mod.stop(name, root, retire, transport=cluster), released, "a second stop answers its record")
            self.assertEqual(len(calls), 3)

    def test_a_volume_release_whose_answer_was_lost_is_finished_by_the_next_stop(self):
        def retire(session):
            self.fail("no Job to retire")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            with self.assertRaises(RuntimeError):
                self.mod.launch("a" * 40, self.config(), root, transport=self.job_create_fails, retire=retire)
            name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
            calls, cluster, state = self.unowned_volume_cluster()
            def lost(argv, stdin=None):
                result = cluster(argv, stdin)
                if argv[0] == "patch":
                    raise subprocess.TimeoutExpired(argv, 120)
                return result
            with self.assertRaises(subprocess.TimeoutExpired):
                self.mod.stop(name, root, retire, transport=lost)
            released = self.mod.stop(name, root, retire, transport=cluster)
            self.assertEqual(released["state"], "volume released to garbage collection")
            self.assertEqual([argv[0] for argv in calls], ["get", "get", "patch", "get", "get"], "the release owner already on the volume is not patched twice")

    def test_stop_refuses_to_release_a_volume_a_job_or_another_owner_holds(self):
        def retire(session):
            self.fail("no Job to retire")
        cases = {"a Job of the name exists": ({"kind": "Job", "metadata": {"name": "x", "uid": "unacknowledged"}}, None, "Job"),
                 "the volume has an owner": (None, [{"apiVersion": "batch/v1", "kind": "Job", "name": "x", "uid": "other"}], "owner")}
        for case, (job, owners, said) in cases.items():
            with self.subTest(case=case), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                with self.assertRaises(RuntimeError):
                    self.mod.launch("a" * 40, self.config(), root, transport=self.job_create_fails, retire=retire)
                name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
                calls, cluster, _ = self.unowned_volume_cluster(job=job, owners=owners)
                with self.assertRaisesRegex(RuntimeError, said):
                    self.mod.stop(name, root, retire, transport=cluster)
                self.assertNotIn("patch", [argv[0] for argv in calls])
                self.assertFalse((root / (name + ".volume-released.json")).exists())

    def test_a_timed_out_volume_create_names_the_volume_and_stop_releases_what_it_left(self):
        def retire(session):
            self.fail("no Job to retire")
        def pvc_create_times_out(argv, stdin=None):
            if argv[0] == "create":
                raise subprocess.TimeoutExpired(argv, 120, output=b"")
            return self.job_create_fails(argv, stdin)
        for present in (True, False):
            with self.subTest(volume_left=present), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                with self.assertRaises(RuntimeError) as raised:
                    self.mod.launch("a" * 40, self.config(), root, transport=pvc_create_times_out, retire=retire)
                name = next(root.glob("dev-build-*.intent.json")).name.removesuffix(".intent.json")
                self.assertIn("volume %s" % name, str(raised.exception), "a timed-out create names the volume it may have left")
                self.assertIn("`dev-build stop %s`" % name, str(raised.exception))
                calls, cluster, _ = self.unowned_volume_cluster(present=present)
                released = self.mod.stop(name, root, retire, transport=cluster)
                if present:
                    self.assertEqual(released["state"], "volume released to garbage collection")
                    self.assertFalse(released["volume_uid_acknowledged"], "the UID was observed, never acknowledged by the create")
                else:
                    self.assertEqual(released["state"], "no volume of this name exists; nothing held")
                    self.assertEqual([argv[0] for argv in calls], ["get", "get"])

    def launch_transport(self, replacement=False):
        import json
        calls = []
        objects = {}
        def transport(argv, stdin=None):
            calls.append(argv)
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items": []}', b"")
            if longhorn_reply(argv):
                return longhorn_reply(argv)
            if argv[0] == "create":
                obj = json.loads(stdin)
                obj["metadata"]["uid"] = "pvc-uid" if obj["kind"] == "PersistentVolumeClaim" else "job-uid"
                objects[obj["kind"]] = obj
                return subprocess.CompletedProcess(argv, 0, json.dumps(obj).encode(), b"")
            if argv[0] == "patch":
                patch = json.loads(argv[argv.index("-p") + 1])
                self.assertEqual(patch[0], {"op": "test", "path": "/metadata/uid", "value": "pvc-uid"})
                self.assertEqual(patch[1]["value"][0]["uid"], "job-uid")
                volume = objects["PersistentVolumeClaim"]
                volume["metadata"]["ownerReferences"] = patch[1]["value"]
                if replacement:
                    volume["metadata"]["uid"] = "replacement"
                return subprocess.CompletedProcess(argv, 0, json.dumps(volume).encode(), b"")
            job = objects["Job"]
            pod = {"metadata": {"name": "bound-pod", "uid": "pod-uid", "labels": copy.deepcopy(job["spec"]["template"]["metadata"]["labels"]), "ownerReferences": [{"kind": "Job", "uid": "job-uid"}]},
                   "spec": job["spec"]["template"]["spec"],
                   "status": {"phase": "Running", "initContainerStatuses": [{"name": "published-bootstrap", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}}], "containerStatuses": [{"name": name, "ready": True, "restartCount": 0, "containerID": name + "-id", "state": {"running": {}}} for name in ("worker", "postgres")]}}
            return subprocess.CompletedProcess(argv, 0, json.dumps({"items": [pod]}).encode(), b"")
        return calls, transport

    def test_fresh_volume_precedes_job_and_gc_patch_tests_its_acknowledged_uid(self):
        import json
        calls, transport = self.launch_transport()
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            config = {"worker_image": "registry.invalid/build@sha256:" + "b" * 64, "postgres_image": "registry.invalid/postgres@sha256:" + "c" * 64, "forge_url": "http://forge.invalid/owner/repo.git"}
            self.mod.launch("a" * 40, config, root, transport=transport)
            records = [p for p in root.glob("dev-build-*.json") if not any(tag in p.name for tag in (".intent", ".volume", ".launch-"))]
            self.assertEqual(len(records), 1)
            self.assertEqual(json.loads(records[0].read_text())["volume_uid"], "pvc-uid")
            self.assertEqual([argv[0] for argv in calls], ["get", "get", "get", "get", "create", "create", "patch", "get"])

    def test_replaced_volume_patch_refuses_before_worker_admission(self):
        calls, transport = self.launch_transport(replacement=True)
        with tempfile.TemporaryDirectory() as tmp:
            config = {"worker_image": "registry.invalid/build@sha256:" + "b" * 64, "postgres_image": "registry.invalid/postgres@sha256:" + "c" * 64, "forge_url": "http://forge.invalid/owner/repo.git"}
            with self.assertRaises(RuntimeError):
                self.mod.launch("a" * 40, config, Path(tmp), transport=transport)
            self.assertEqual([argv[0] for argv in calls], ["get", "get", "get", "get", "create", "create", "patch"])

    def test_unacknowledged_volume_owner_remains_unverified_when_job_retires(self):
        for exit_code, payload in ((1, b""), (0, b"unreadable acknowledgment")):
            with self.subTest(exit_code=exit_code), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                _, transport = self.launch_transport()
                calls = []
                name = "dev-build-abcdef0123456789"

                def launch_call(argv, stdin=None):
                    calls.append(argv[0])
                    if argv[0] == "patch":
                        return subprocess.CompletedProcess(argv, exit_code, payload, b"")
                    return transport(argv, stdin)

                def delete(job, uid, record):
                    self.assertEqual((job, uid), (name, "job-uid"))
                    calls.append("delete")
                    return {"kind": "Status", "status": "Success"}

                def retire(session):
                    return self.mod.retire_worker(session, root, delete)

                message = self.run_failing_launch(root, launch_call, retire, name=name)
                self.assertEqual(calls, ["get", "get", "get", "get", "create", "create", "patch", "delete"])
                self.assertIn("Job retirement: local execution retired", message)
                self.assertIn("PVC ownership unconfirmed; volume release unverified", message)
                failure = self.mod.load_record(root / (name + ".failure.json"))
                self.assertEqual(failure["volume_uid"], "pvc-uid")
                self.assertFalse(failure["volume_owner_acknowledged"])
                retired = self.mod.load_record(root / (name + ".retired.json"))
                self.assertTrue(retired["job_delete_acknowledged"])
                self.assertIn("PVC ownership and release were not checked", retired["note"])
                self.assertFalse((root / (name + ".volume-released.json")).exists())

    def test_a_receipt_fifo_is_refused_without_blocking_the_controller(self):
        import os
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "receipt.json"
            os.mkfifo(path, 0o600)
            original_open = os.open

            def nonblocking_open(receipt, flags, *args, **kwargs):
                # Judge the open itself, before a missing flag can block;
                # child interpreter startup is not the controller's behavior.
                self.assertEqual(receipt, path)
                self.assertTrue(flags & os.O_NONBLOCK, "receipt FIFO must be opened nonblocking")
                return original_open(receipt, flags, *args, **kwargs)

            with patch.object(self.mod.os, "open", side_effect=nonblocking_open) as opened:
                with self.assertRaisesRegex(ValueError, "controller record ownership or mode is unsafe"):
                    self.mod.load_record(path)
                opened.assert_called_once()

    def test_interrupted_record_flush_cannot_publish_a_partial_receipt(self):
        from unittest.mock import patch
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "receipt.json"
            with patch.object(self.mod.os, "fsync", side_effect=OSError("fixture disk failure")):
                with self.assertRaises(OSError):
                    self.mod.save_record(path, {"completion": "observed", "output": "x" * 100000})
            self.assertFalse(path.exists(), "an interrupted write must leave no published receipt")
            self.mod.save_record(path, {"completion": "unproven"})
            self.assertEqual(self.mod.load_record(path), {"completion": "unproven"})
            with self.assertRaises(FileExistsError):
                self.mod.save_record(path, {"completion": "observed"})
            self.assertEqual(self.mod.load_record(path), {"completion": "unproven"})


# Design 141be047 (backlog 3ef5fe30, measured 2026-10-17): a builder's
# `infra/gate.sh --lint` ran in a tool context that then answered "Unknown
# process id". The full log survived and the exit did not, because the
# controller wrote its exec receipt only after the transport returned, so a
# controller killed mid-command left NOTHING, which is also what a command
# never run leaves. These are the controls D5 names, each seen red first:
# PASS-then-exit-1, SIGTERM and SIGHUP, SIGKILL, a live controller read from
# a second process, a head mismatch, and the full output byte-compared.
CONTROLLER = r'''
import importlib.util, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("dev_build", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = mod
spec.loader.exec_module(mod)
root, run, ready = Path(sys.argv[2]), sys.argv[3], sys.argv[4]
session = mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
child = ("import sys, time; sys.stdout.write('test result: ok. PASS so far\\n'); sys.stdout.flush();"
         "sys.stderr.write('still compiling\\n'); sys.stderr.flush(); open(sys.argv[1], 'w').close(); time.sleep(60)")
def transport(argv, stdin):
    return mod.captured_run([sys.executable, "-I", "-c", child, ready], input=stdin, capture_output=True,
                            timeout=120, check=False)
typed = ["/bin/bash", "infra/gate.sh", "--lint"]
record = mod.exec_recorder(root, session.job, run=run, head="b" * 40, admitted_head="a" * 40, caller_argv=typed)
def main():
    with mod.trapped_interruptions():
        return mod.observed_exec(session, typed, b"", transport, lambda _: None, record).returncode
mod.main = main
sys.exit(mod.cli())
'''
# Design 40517105 D2: the worker's command is cargo's shape, a parent that
# starts a compiler which outlives it. The compiler's stdio is its own, so
# the killed transport's pipes close when the shell dies.
GROUPED_COMMAND = ["/bin/sh", "-c", 'sleep 300 </dev/null >/dev/null 2>&1 & echo $! > "$1.compiler"; : > "$1"; wait',
                   "sh"]
GROUPED_CONTROLLER = r'''
import importlib.util, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("dev_build", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = mod
spec.loader.exec_module(mod)
root, run, ready, groups = Path(sys.argv[2]), sys.argv[3], sys.argv[4], Path(sys.argv[5])
mod.WORKER_GROUPS = groups
session = mod.Session("dev-build-1234567890abcdef", "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)
command = %r + [ready]
def transport(argv, stdin, timeout=120):
    # kubectl exec's words stand for the worker: what follows -- runs here.
    return mod.captured_run(argv[argv.index("--") + 1:], input=stdin, capture_output=True, timeout=timeout, check=False)
record = mod.exec_recorder(root, session.job, run=run, head="b" * 40, admitted_head="a" * 40, caller_argv=command)
def main():
    with mod.trapped_interruptions():
        return mod.observed_exec(session, command, b"", transport, lambda _: None, record, group=True).returncode
mod.main = main
sys.exit(mod.cli())
''' % (GROUPED_COMMAND,)


class ExecReceipts(unittest.TestCase):
    RUN = "4f784b45-3db0-4a15-b150-29e117e0b1ca"
    SESSION = "dev-build-1234567890abcdef"

    @classmethod
    def setUpClass(cls):
        path = Path(__file__).with_name("dev-build.py")
        spec = importlib.util.spec_from_file_location("dev_build_receipts", path)
        cls.mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = cls.mod
        spec.loader.exec_module(cls.mod)

    def store(self):
        """A controller store holding one run whose intent names SESSION."""
        root = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, root)
        root.chmod(0o700)
        self.mod.save_record(self.mod.run_worker_path(root, self.RUN, "intent.json"),
                             {"schema": 1, "run": self.RUN, "session": self.SESSION,
                              "local_root": "/work/tree", "source_head": "a" * 40})
        return root

    def session(self):
        return self.mod.Session(self.SESSION, "job-uid", "pod-name", "pod-uid", "container-id", "a" * 40)

    def exec_in(self, root, transport, head="b" * 40, typed=("/bin/bash", "infra/gate.sh", "--lint")):
        record = self.mod.exec_recorder(root, self.SESSION, run=self.RUN, head=head, admitted_head="a" * 40,
                                        caller_argv=list(typed))
        return self.mod.observed_exec(self.session(), list(typed), b"", transport, lambda _: None, record)

    def receipts(self, root, **filters):
        return self.mod.exec_receipts(root, self.RUN, **filters)

    def test_exec_publication_respects_archive_exclusion_for_its_session(self):
        from unittest.mock import patch
        root = self.store()
        session_lock = root / (self.SESSION + ".observation.lock")
        other_session = "dev-build-1111111111111111"
        exec_id = "1" * 32
        writer = self.mod.exec_recorder(root, self.SESSION, run=self.RUN)
        other_writer = self.mod.exec_recorder(root, other_session, run=self.RUN)
        lock = self.mod.controller_lock

        # Keep the real flock. A nonblocking acquisition lets the fixture
        # observe contention without a thread or a timing assertion.
        def nonblocking(path, *, wait):
            return lock(path, wait=False)

        with lock(session_lock), patch.object(self.mod, "controller_lock",
                                              side_effect=nonblocking):
            for completion in ("started", "observed"):
                with self.subTest(completion=completion), self.assertRaises(BlockingIOError):
                    writer({"id": exec_id, "completion": completion})
            other_writer({"id": exec_id, "completion": "observed"})
            self.assertEqual(list(root.glob(self.SESSION + ".exec-*.json")), [])

        writer({"id": exec_id, "completion": "started"})
        writer({"id": exec_id, "completion": "observed"})
        for session, suffix, completion in ((self.SESSION, ".started.json", "started"),
                                            (self.SESSION, ".json", "observed"),
                                            (other_session, ".json", "observed")):
            path = root / (session + ".exec-" + exec_id + suffix)
            self.assertEqual(self.mod.load_record(path),
                             {"run": self.RUN, "id": exec_id, "completion": completion})

    def placement_failures(self, root):
        import io
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(self.mod.main(["receipt", "--run", self.RUN, "--placement-failures"], root), 0)
        return json.loads(output.getvalue())

    def test_placement_receipt_keeps_a_capacity_miss_after_readmission(self):
        replacement = "dev-build-1122334455667788"
        job_uid = "39484880-cdb7-481a-b6fc-80bc11b95267"
        pod_uid = "bb5a8352-2e63-4fd1-9b18-267706019a7f"
        observation = {"namespace": "boss-dev", "name": self.SESSION + "-abcde", "uid": pod_uid,
                       "read_started_at": "2026-12-02T05:00:00Z", "read_finished_at": "2026-12-02T05:00:01Z",
                       "assigned_node": None, "required_node": "w-1"}
        message = "0/6 nodes available: Insufficient cpu"
        failure = {"name": self.SESSION, "head": "a" * 40, "job_uid": job_uid,
                   "cause_class": "capacity", "pod_observation": observation,
                   "cause": "PodScheduled Unschedulable: " + message,
                   "pod_status": {"conditions": [{"type": "PodScheduled", "status": "False",
                                                 "reason": "Unschedulable", "message": message}]}}
        for cause_class in ("capacity", None):
            with self.subTest(cause_class=cause_class):
                root = self.store()
                claim = self.mod.load_record(self.mod.run_worker_path(root, self.RUN, "intent.json"))
                self.mod.save_record(self.mod.run_worker_path(root, self.RUN, "readmit-1.json"),
                                     dict(claim, session=replacement, replaces=self.SESSION))
                path = root / (self.SESSION + ".failure.json")
                self.mod.save_record(path, dict(failure, cause_class=cause_class))
                original = path.read_bytes()
                self.assertEqual(self.placement_failures(root), {
                    "schema": 1, "run": self.RUN, "attempts": [
                        {"session": self.SESSION, "state": "capacity", "head": "a" * 40,
                         "job_uid": job_uid, "pod": observation},
                        {"session": replacement, "state": "unknown", "why": "no retained launch failure"},
                    ],
                })
                self.assertEqual(path.read_bytes(), original)

    def test_placement_receipt_keeps_legacy_capacity_without_a_pod_witness_unknown(self):
        replacement = "dev-build-1122334455667788"
        for cause in ("FailedScheduling: 0/6 nodes available: Insufficient cpu", "Pod volume affinity conflict"):
            with self.subTest(cause=cause):
                root = self.store()
                claim = self.mod.load_record(self.mod.run_worker_path(root, self.RUN, "intent.json"))
                self.mod.save_record(self.mod.run_worker_path(root, self.RUN, "readmit-1.json"),
                                     dict(claim, session=replacement, replaces=self.SESSION, cause_class="capacity"))
                path = root / (self.SESSION + ".failure.json")
                self.mod.save_record(path, {"name": self.SESSION, "head": "a" * 40,
                                           "cause_class": None, "cause": cause})
                failed, _replacement = self.placement_failures(root)["attempts"]
                self.assertEqual(failed["state"], "unknown")
                self.assertNotIn("pod", failed)

    def test_placement_receipt_refuses_an_absent_worker_chain(self):
        root = self.store()
        self.mod.run_worker_path(root, self.RUN, "intent.json").unlink()
        with self.assertRaisesRegex(ValueError, "no retained worker chain"):
            self.mod.main(["receipt", "--run", self.RUN, "--placement-failures"], root)

    def test_placement_receipt_rejects_a_scheduler_event_for_a_different_pod_uid(self):
        for matching in (True, False):
            with self.subTest(matching=matching):
                root = self.store()
                pod = {"namespace": "boss-dev", "name": self.SESSION + "-abcde",
                       "uid": "bb5a8352-2e63-4fd1-9b18-267706019a7f"}
                witness = dict(pod, read_started_at="2026-12-02T05:00:00Z",
                               read_finished_at="2026-12-02T05:00:01Z", assigned_node=None, required_node="w-1")
                target = dict(pod, kind="Pod")
                if not matching:
                    target["uid"] = "dc823143-5671-4151-82c8-34ffa1953ae3"
                message = "0/6 nodes available: Insufficient memory"
                failure = {"name": self.SESSION, "head": "a" * 40, "cause_class": "capacity",
                           "job_uid": "39484880-cdb7-481a-b6fc-80bc11b95267", "pod_observation": witness,
                           "cause": "FailedScheduling: " + message,
                           "events": [{"type": "Warning", "reason": "FailedScheduling",
                                       "message": message, "involvedObject": target}]}
                self.mod.save_record(root / (self.SESSION + ".failure.json"), failure)
                attempt, = self.placement_failures(root)["attempts"]
                self.assertEqual(attempt["state"], "capacity" if matching else "unknown")

    def test_placement_receipt_refuses_to_attribute_unbound_or_unverified_failures(self):
        for name, head, cause_class, expected in [
            (self.SESSION, "b" * 40, "capacity", "unknown"),
            (self.SESSION, "a" * 40, "capacity", "unknown"),
            (self.SESSION, "a" * 40, None, "other"),
            ("dev-build-0000000000000000", "a" * 40, "capacity", "unknown"),
        ]:
            with self.subTest(name=name, head=head, cause_class=cause_class):
                root = self.store()
                self.mod.save_record(root / (self.SESSION + ".failure.json"),
                                     {"name": name, "head": head, "cause_class": cause_class,
                                      "cause": "Pod volume affinity conflict"})
                attempt, = self.placement_failures(root)["attempts"]
                self.assertEqual(attempt["state"], expected)
                self.assertNotIn("pod", attempt)

    def test_a_pass_printed_before_exit_1_is_recorded_as_exit_1_after_a_started_record(self):
        root = self.store()
        seen = []
        def transport(argv, stdin):
            # D1: the started record is published BEFORE the transport runs.
            seen.extend(p.name for p in root.glob(self.SESSION + ".exec-*.started.json"))
            return subprocess.CompletedProcess(argv, 1, b"test result: ok. 412 passed\nPASS\n", b"lint: refused\n")
        self.assertEqual(self.exec_in(root, transport).returncode, 1)
        self.assertEqual(len(seen), 1, "the transport must start after its started record exists")
        exec_id = seen[0].split(".exec-")[1].removesuffix(".started.json")
        started = self.mod.load_record(root / seen[0])
        terminal = self.mod.load_record(root / ("%s.exec-%s.json" % (self.SESSION, exec_id)))
        self.assertEqual(started["completion"], "started")
        self.assertEqual((started["id"], terminal["id"]), (exec_id, exec_id))
        for record in (started, terminal):
            self.assertEqual((record["run"], record["head"], record["admitted_head"]), (self.RUN, "b" * 40, "a" * 40))
            self.assertEqual(record["controller"]["pid"], os.getpid())
            self.assertTrue(record["controller"]["start_ticks"] and record["controller"]["boot_id"])
            self.assertTrue(record["started_at"])
        self.assertEqual((terminal["completion"], terminal["exit"]), ("observed", 1))
        self.assertTrue(terminal["completed_at"])
        [row] = self.receipts(root)
        self.assertEqual((row["state"], row["exit"], row["id"]), ("observed", 1, exec_id))

    def test_the_complete_output_survives_byte_for_byte_and_the_reader_names_its_hash(self):
        root = self.store()
        stdout = bytes(range(256)) * 4096 + b"\xff{not json"
        stderr = b"\x00warning\n" * 50000
        self.exec_in(root, lambda argv, stdin: subprocess.CompletedProcess(argv, 0, stdout, stderr))
        [row] = self.receipts(root)
        terminal = self.mod.load_record(Path(row["terminal_record"]))
        self.assertEqual(base64.b64decode(terminal["stdout_base64"]), stdout)
        self.assertEqual(base64.b64decode(terminal["stderr_base64"]), stderr)
        self.assertEqual((row["stdout_sha256"], row["stdout_bytes"]), (hashlib.sha256(stdout).hexdigest(), len(stdout)))
        self.assertEqual((row["stderr_sha256"], row["stderr_bytes"]), (hashlib.sha256(stderr).hexdigest(), len(stderr)))
        self.assertEqual((row["state"], row["exit"]), ("observed", 0))

    def test_a_receipt_at_one_head_does_not_answer_for_another(self):
        root = self.store()
        ok = lambda argv, stdin: subprocess.CompletedProcess(argv, 0, b"", b"")
        self.exec_in(root, ok, head="b" * 40)
        self.exec_in(root, ok, head="c" * 40, typed=("/usr/bin/true",))
        self.assertEqual(self.receipts(root, head="d" * 40), [], "no receipt is not a pass, and not another head's")
        [row] = self.receipts(root, head="b" * 40)
        self.assertEqual(row["head"], "b" * 40)
        [row] = self.receipts(root, argv_prefix=["/bin/bash", "infra/gate.sh"])
        self.assertEqual(row["caller_argv"], ["/bin/bash", "infra/gate.sh", "--lint"])
        self.assertEqual(self.receipts(root, head="c" * 40, argv_prefix=["/bin/bash"]), [])
        self.assertEqual(len(self.receipts(root)), 2)
        # Another run's store answers nothing for this one.
        self.assertEqual(self.mod.exec_receipts(root, "11111111-1111-4111-8111-111111111111"), [])

    def controller(self, root, script=CONTROLLER, extra=()):
        """A real controller process blocked mid-command; returns it once
        its started record is published and the command has printed."""
        ready = root.parent / (root.name + ".ready")
        self.addCleanup(ready.unlink, missing_ok=True)
        process = subprocess.Popen([sys.executable, "-I", "-c", script, self.mod.__file__, str(root), self.RUN,
                                    str(ready), *extra], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                   start_new_session=True)
        def reap():
            with contextlib.suppress(ProcessLookupError):
                os.killpg(process.pid, 9)
            process.communicate()
        self.addCleanup(reap)
        for _ in range(200):
            if ready.exists() and list(root.glob(self.SESSION + ".exec-*.started.json")):
                return process
            if process.poll() is not None:
                break
            __import__("time").sleep(0.05)
        self.fail("the controller never started its command: %r" % (process.communicate(timeout=10),))

    def test_a_signalled_controller_records_interrupted_and_keeps_what_it_read(self):
        import signal
        for signum in (signal.SIGTERM, signal.SIGHUP):
            with self.subTest(signal=signum.name):
                root = self.store()
                process = self.controller(root)
                # D4: a live controller read from a SECOND process.
                [row] = self.receipts(root)
                self.assertEqual(row["state"], "active")
                process.send_signal(signum)
                out, err = process.communicate(timeout=30)
                self.assertEqual(process.returncode, 128 + signum, err)
                self.assertIn(b"INTERRUPTED", err)
                self.assertNotIn(b"Traceback", err)
                [row] = self.receipts(root)
                self.assertEqual(row["state"], "interrupted")
                self.assertIsNone(row["exit"], "an interrupted command has no exit to report")
                terminal = self.mod.load_record(Path(row["terminal_record"]))
                self.assertEqual((terminal["completion"], terminal["outcome"], terminal["signal"]),
                                 ("interrupted", "unknown", signum.name))
                self.assertEqual(base64.b64decode(terminal["stdout_base64"]), b"test result: ok. PASS so far\n")
                self.assertEqual(base64.b64decode(terminal["stderr_base64"]), b"still compiling\n")
                self.assertNotIn("exit", terminal, "a worker-side exit is never recorded as the outcome")

    def test_a_killed_controller_leaves_its_started_record_and_reads_as_lost(self):
        root = self.store()
        process = self.controller(root)
        os.killpg(process.pid, 9)
        process.communicate(timeout=30)
        terminals = [p for p in root.glob(self.SESSION + ".exec-*.json") if not p.name.endswith(".started.json")]
        self.assertEqual(terminals, [], "SIGKILL writes no terminal")
        [row] = self.receipts(root)
        self.assertEqual(row["state"], "lost")
        self.assertIsNone(row["terminal_record"])
        self.assertIsNone(row["exit"])

    # Design 40517105 D2 (backlog 8a8264f4): run 0cd3e8f1's controller
    # vanished mid `wt-cargo test`, cargo died with the exec stream, and six
    # rustc processes went on in the worker under PID 1 for nobody. Here the
    # worker's command is a shell that starts a "compiler" which outlives
    # it; SIGTERM reaches the controller, the transport is killed as the
    # real one is, and only the reap can end the compiler.
    def test_an_interrupted_controller_reaps_the_worker_group_it_started(self):
        import signal
        root = self.store()
        groups = root.parent / (root.name + ".groups")
        self.addCleanup(shutil.rmtree, groups, True)
        process = self.controller(root, GROUPED_CONTROLLER, (str(groups),))
        ready = root.parent / (root.name + ".ready")
        self.addCleanup(Path(str(ready) + ".compiler").unlink, missing_ok=True)
        compiler = int(Path(str(ready) + ".compiler").read_text().strip())
        def kill_compiler():
            with contextlib.suppress(ProcessLookupError):
                os.kill(compiler, 9)
        self.addCleanup(kill_compiler)
        self.assertIsNotNone(self.mod.process_start_ticks(compiler), "the compiler runs while its command does")
        process.send_signal(signal.SIGTERM)
        out, err = process.communicate(timeout=60)
        self.assertEqual(process.returncode, 128 + signal.SIGTERM, err)
        for _ in range(100):
            if self.mod.process_start_ticks(compiler) is None:
                break
            __import__("time").sleep(0.05)
        self.assertIsNone(self.mod.process_start_ticks(compiler),
                          "the command's process group outlived its interrupted controller: %r" % err)
        [row] = self.receipts(root)
        self.assertEqual(row["state"], "interrupted", "a reap never turns the outcome into a pass or a failure")
        self.assertIsNone(row["exit"])
        terminal = self.mod.load_record(Path(row["terminal_record"]))
        self.assertEqual((terminal["completion"], terminal["outcome"]), ("interrupted", "unknown"))
        self.assertEqual(terminal["worker_reap"], "sent", terminal.get("worker_reap_answer"))
        self.assertIn("SIGTERM to group", terminal["worker_reap_answer"])
        self.assertTrue(terminal["worker_group"].startswith(str(groups)), terminal["worker_group"])
        self.assertEqual(terminal["argv"][:-1], GROUPED_COMMAND, "the receipt names the command, not its wrapper")

    def test_a_grouped_command_keeps_its_argv_input_exit_and_signal_dispositions(self):
        root = self.store()
        groups = root.parent / (root.name + ".groups")
        self.addCleanup(shutil.rmtree, groups, True)
        local = lambda argv, stdin, timeout=120: self.mod.captured_run(
            argv[argv.index("--") + 1:], input=stdin, capture_output=True, timeout=timeout, check=False)
        status = ["/bin/sh", "-c", "grep -E '^Sig(Ign|Blk)' /proc/self/status; cat; exit 3", "sh", "-not-an-option"]
        from unittest.mock import patch
        with patch.object(self.mod, "WORKER_GROUPS", groups):
            record = self.mod.exec_recorder(root, self.SESSION, run=self.RUN)
            grouped = self.mod.observed_exec(self.session(), status, b"input\n", local, lambda _: None, record, group=True)
            plain = self.mod.observed_exec(self.session(), status, b"input\n", local, lambda _: None, record)
            missing = self.mod.observed_exec(self.session(), ["no-such-program-anywhere"], b"", local, lambda _: None,
                                             record, group=True)
        self.assertEqual((grouped.returncode, grouped.stdout), (3, plain.stdout),
                         "python ignores SIGPIPE and SIGXFSZ; the command it execs must not inherit that")
        self.assertIn(b"input\n", grouped.stdout)
        self.assertEqual(missing.returncode, 127, missing.stderr)
        # Review 52e8404a P2: an observed command's record goes with its
        # terminal, so no pid it named outlives it to be misread.
        self.assertEqual(sorted(groups.glob("exec-*.pgid")), [], "an observed command leaves no group record")
        self.assertTrue(groups.is_dir(), "the grouped commands did record their groups")

    def group_records(self):
        """A directory for group records, and a local transport for the reaper."""
        root = self.store()
        groups = root.parent / (root.name + ".groups")
        groups.mkdir()
        self.addCleanup(shutil.rmtree, groups, True)
        local = lambda argv, stdin, timeout=120: self.mod.captured_run(
            argv[argv.index("--") + 1:], input=stdin, capture_output=True, timeout=timeout, check=False)
        return groups, local

    def fixture(self, argv, **popen):
        """A process this test kills on cleanup, whatever the reap did."""
        process = subprocess.Popen(argv, stdin=subprocess.DEVNULL, **popen)
        def kill():
            with contextlib.suppress(ProcessLookupError):
                os.kill(process.pid, 9)
            with contextlib.suppress(subprocess.TimeoutExpired):
                process.communicate(timeout=10)
        self.addCleanup(kill)
        return process

    # Review 52e8404a P2 (2026-11-20): the group record was a bare pgid,
    # and the reaper signalled whatever group that number named. Once the
    # recorded group is gone the worker may give its pid to another
    # command; each fresh process here stands for that command, its pid
    # substituted into a stale record, and the reap must leave it running.
    def test_a_reap_refuses_a_stale_record_naming_another_processs_pid(self):
        import signal
        groups, local = self.group_records()
        def stale(name, pid):
            """The record GROUP_SCRIPT left for a command that has exited, naming `pid`."""
            path = groups / name
            subprocess.run([sys.executable, "-I", "-c", self.mod.GROUP_SCRIPT, str(path), "true"], check=True)
            record = json.loads(path.read_text())
            if isinstance(record, dict):
                record["pgid"] = pid
                path.write_text(json.dumps(record))
            else:
                # The bare form review 52e8404a read; kept so this test
                # was seen RED against that head.
                path.write_text("%d\n" % pid)
            return path
        leader = self.fixture(["sleep", "300"], start_new_session=True)
        member = self.fixture(["sleep", "300"])
        # A group whose leader has exited and left a child, as cargo's
        # rustc outlived it — but never started by this controller.
        shell = self.fixture(["/bin/sh", "-c", "sleep 300 </dev/null >/dev/null 2>&1 & echo $!"],
                             start_new_session=True, stdout=subprocess.PIPE)
        orphan = int(shell.communicate(timeout=30)[0].decode().strip())
        def kill_orphan():
            with contextlib.suppress(ProcessLookupError):
                os.kill(orphan, signal.SIGKILL)
        self.addCleanup(kill_orphan)
        for name, pid, victim in (("reused-as-a-leader", leader.pid, leader.pid),
                                  ("reused-in-another-group", member.pid, member.pid),
                                  ("reused-and-left-orphans", shell.pid, orphan)):
            with self.subTest(name):
                path = stale("exec-%s.pgid" % name, pid)
                reaped = self.mod.reap_worker_group(self.session(), path, local)
                self.assertEqual(reaped["worker_reap"], "refused", reaped)
                self.assertTrue(reaped["worker_reap_answer"].startswith("refused: "), reaped)
                self.assertIsNotNone(self.mod.process_start_ticks(victim),
                                     "a reap signalled a group its controller never started: %r" % reaped)
                self.assertTrue(path.exists(), "a refused record is kept as the evidence")

    def test_a_reap_signals_the_group_its_record_names_and_refuses_another_boot(self):
        groups, local = self.group_records()
        path = groups / "exec-live.pgid"
        live = self.fixture([sys.executable, "-I", "-c", self.mod.GROUP_SCRIPT, str(path), "sleep", "300"],
                            start_new_session=True)
        for _ in range(200):
            if path.exists() and path.read_text().endswith("}"):
                break
            __import__("time").sleep(0.05)
        record = json.loads(path.read_text())
        self.assertEqual((record["pgid"], record["start_ticks"]), (live.pid, self.mod.process_start_ticks(live.pid)))
        rebooted = groups / "exec-rebooted.pgid"
        rebooted.write_text(json.dumps({**record, "boot_id": "another-boot"}))
        reaped = self.mod.reap_worker_group(self.session(), rebooted, local)
        self.assertEqual(reaped["worker_reap"], "refused", reaped)
        self.assertIn("another-boot", reaped["worker_reap_answer"])
        # Review 73aef07f P2 (2026-11-20): GROUP_SCRIPT writes boot_id
        # null when the boot read fails, and the reaper checked the boot
        # only when one was recorded, so this real group's own record with
        # no boot was SIGTERMed and unlinked. An identity that cannot be
        # compared is a refusal, and the record stays as the evidence.
        unbooted = {"null": {**record, "boot_id": None}, "empty": {**record, "boot_id": ""},
                    "missing": {key: value for key, value in record.items() if key != "boot_id"},
                    "not-a-string": {**record, "boot_id": 7}}
        for name, body in unbooted.items():
            with self.subTest(boot_id=name):
                unproven = groups / ("exec-boot-%s.pgid" % name)
                unproven.write_text(json.dumps(body))
                reaped = self.mod.reap_worker_group(self.session(), unproven, local)
                self.assertEqual(reaped["worker_reap"], "refused", reaped)
                self.assertIn("boot", reaped["worker_reap_answer"])
                self.assertIsNone(live.poll(), "a record with no boot identity signalled its group: %r" % reaped)
                self.assertTrue(unproven.exists(), "a refused record is kept as the evidence")
        tokenless = groups / "exec-tokenless.pgid"
        tokenless.write_text(json.dumps({**record, "token": "0" * 32}))
        reaped = self.mod.reap_worker_group(self.session(), tokenless, local)
        self.assertEqual(reaped["worker_reap"], "refused", reaped)
        self.assertIsNone(live.poll(), "a refused reap signals nothing")
        # The control: the record GROUP_SCRIPT wrote still names its group.
        reaped = self.mod.reap_worker_group(self.session(), path, local)
        self.assertEqual(reaped["worker_reap"], "sent", reaped)
        self.assertEqual(live.wait(timeout=30), -15, "SIGTERM ended the group the record names")
        self.assertFalse(path.exists(), "a delivered reap removes its record")

    def test_liveness_is_judged_only_where_the_controller_can_be_seen(self):
        here = {"boot_id": "boot-1", "pid_namespace": "pid:[1]"}
        started = {"completion": "started",
                   "controller": {"pid": 42, "start_ticks": "100", "boot_id": "boot-1", "pid_namespace": "pid:[1]"}}
        state = lambda record, ticks: self.mod.exec_state(record, None, here, lambda pid: ticks)
        self.assertEqual(state(started, "100"), "active")
        self.assertEqual(state(started, "101"), "lost", "a reused pid is another process")
        self.assertEqual(state(started, None), "lost")
        rebooted = {**started, "controller": {**started["controller"], "boot_id": "boot-0"}}
        self.assertEqual(state(rebooted, "100"), "lost", "nothing survives a reboot")
        elsewhere = {**started, "controller": {**started["controller"], "pid_namespace": "pid:[2]"}}
        self.assertEqual(state(elsewhere, None), "unjudged", "another pid namespace's processes are not visible here")
        unread = {**started, "controller": {**started["controller"], "start_ticks": None}}
        self.assertEqual(state(unread, None), "unjudged")
        for completion, expected in (("observed", "observed"), ("interrupted", "interrupted"), ("unproven", "unproven")):
            self.assertEqual(self.mod.exec_state(started, {"completion": completion}, here, lambda pid: "100"), expected)

    def test_the_receipt_verb_prints_the_run_s_receipts_as_json(self):
        import io
        root = self.store()
        self.exec_in(root, lambda argv, stdin: subprocess.CompletedProcess(argv, 2, b"", b""))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            code = self.mod.main(["receipt", "--run", self.RUN, "--head", "b" * 40, "--",
                                  "/bin/bash", "infra/gate.sh", "--lint"], root=root)
        self.assertEqual(code, 0)
        answer = json.loads(out.getvalue())
        self.assertEqual(answer["run"], self.RUN)
        self.assertEqual([(r["state"], r["exit"]) for r in answer["receipts"]], [("observed", 2)])


class WorkersBesideACheck(unittest.TestCase):
    """THE JOIN GUARD IS THE CONTROLLER'S (review 4627c18d F4, F5; item 0ce148fc).

    Every client calls this one published controller, by the argv the CLI of
    3f63e1b72b sends, which asks nothing itself. The allocator, the cluster
    and the claim ledger are fakes; main() and ensure_run are the real ones.
    """
    RUNS = ["%08d-0000-4000-8000-000000000000" % n for n in range(1, 5)]

    @classmethod
    def setUpClass(cls):
        ControllerContract.setUpClass.__func__(cls)

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root, self.tree = Path(folder.name) / "store", Path(folder.name).resolve() / "tree"
        self.tree.mkdir()
        (self.tree / ".git").write_text("gitdir: fixture\n")
        self.claims, self.pods, self.checks, self.asked = {}, [], [], []
        self.now, self.each_poll, self.refuse = 0, lambda: None, {}
        self.ledger = lambda whole: whole
        # GET /api/stations/checks/versions, as the row this car ships.
        self.rows = [{"name": "checks", "status": "retired", "allocation": {"host:w-2": "3"}},
                     {"name": "checks", "status": "active", "allocation": {"host:w-1": "5"}}]
        self.meanwhile = lambda: None

    def check(self, node="w-1", **status):
        # The check Job as infra/check-lane/check-lane.yaml places it.
        return {"status": status, "spec": {"template": {"spec": {"affinity": {"nodeAffinity": {
            "requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [{"matchExpressions": [
                {"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"},
                {"key": "kubernetes.io/hostname", "operator": "In", "values": [node]}]}]}}}}}}}

    def cluster(self, argv, **kwargs):
        self.asked.append(argv)
        kind = argv[1]
        if kind in self.refuse:
            raise self.refuse[kind]
        self.assertIn(argv, (["get", "jobs", "-l", "app=check-lane"], ["get", "pods", "-l", "boss.dev/purpose=isolated-build"]))
        return {"items": self.checks if kind == "jobs" else self.pods}

    def door(self, path):
        said = lambda body, code=0: subprocess.CompletedProcess([], code, json.dumps(body).encode(), b"HTTP:403 forbidden" if code else b"")
        if path == "/api/stations/checks/versions":
            self.asked.append(path)
            return said(self.rows, 22 if "rows" in self.refuse else 0)
        if path.startswith("/api/jobs/"):
            node = self.claims.get(path.rsplit("/", 1)[1])
            claim = {"bill": {"host": {"node": node}}, "allocations": [{"pool": "host:" + node}]} if node else {}
            return said({"steps": [{"spec_slug": "building", "metadata": {"resource_claim": claim}}]})
        self.assertEqual(path, "/api/claims/capacity?station=checks")
        self.asked.append(path)
        if "ledger" in self.refuse:
            return said({}, 22)
        rows = [{"run": run, "claim": {"allocations": [{"pool": "account:x"}, {"pool": "host:" + node}]}}
                for run, node in self.claims.items()]
        return said(self.ledger({"basis": "current-reservation-ledger", "complete": True, "station": "checks",
                                 "total_claims": len(rows), "claims": rows}))

    def allocate(self, head, config, root, local, *, name, node=None, off=(), **kwargs):
        """The fake allocator: the Pod stands, as launch() leaves it, on the
        first build host (w-1 has most room) its real spec lets it on."""
        self.meanwhile()
        image = "registry.invalid/build@sha256:" + "b" * 64
        spec = self.mod.worker_job(name, head, image, "http://forge.invalid/owner/repo.git", node=node, **({"off": off} if off else {}))["spec"]["template"]["spec"]
        host = next(host for host in ("w-1", "w-4", "w-2") if self.mod.may_stand_on(spec, host))
        session = self.mod.Session(name, "job-" + name, "pod", "pod-uid", "container", head, "volume")
        self.mod.save_record(root / (name + ".json"), self.mod.asdict(session))
        self.mod.save_record(root / (name + ".binding.json"), {"session": name, "local_root": str(local), "source_head": head})
        self.pods.append(self.pod(name, host))
        return name

    def pod(self, session, node="w-1"):
        return {"metadata": {"name": session + "-x", "labels": {"boss.dev/session": session}},
                "spec": {"nodeName": node}, "status": {"phase": "Running"}}

    def ensure(self, run):
        """What the CLI of 3f63e1b72b runs: `ensure-run <run> <head> --local-root <tree>`."""
        tree = self.tree.parent / ("tree-" + run[:8])
        if not tree.exists():
            shutil.copytree(self.tree, tree)
        real = self.mod.load_record
        def sleep(seconds):
            self.now += seconds
            self.each_poll()
        out, said = io.StringIO(), io.StringIO()
        with patch.object(self.mod, "load_record", lambda path, **kw: {"forge_url": "f"} if path.name == "config.json" else real(path, **kw)), \
             patch.object(self.mod, "kube_json", self.cluster), patch.object(self.mod, "door_read", self.door), \
             patch.object(self.mod, "launch", self.allocate), patch.object(self.mod, "source_head", lambda *a: "a" * 40), \
             patch.object(self.mod, "forge_holds", lambda *a, **k: None), \
             patch.object(self.mod, "observe", lambda session, root: next(p for p in self.pods if p["metadata"]["labels"]["boss.dev/session"] == session.job)), \
             patch.object(self.mod.time, "sleep", sleep), patch.object(self.mod.time, "monotonic", lambda: self.now), \
             contextlib.redirect_stdout(out), contextlib.redirect_stderr(said):
            self.mod.main(["ensure-run", run, "a" * 40, "--local-root", str(tree)], root=self.root)
        return json.loads(out.getvalue())

    def standing(self, count=2):
        """`count` claimed workers on w-1, each started by the old client, and then a check."""
        for run in self.RUNS[:count]:
            self.claims[run] = "w-1"
            self.ensure(run)
        self.checks = [self.check(active=1)]
        self.asked.clear()

    def test_an_old_client_adds_no_third_worker_beside_a_check(self):
        self.standing()
        # Worker 1 gives its claim back and its Pod stands; the claim door,
        # whose books are within the rows again, grants run 3 that room.
        del self.claims[self.RUNS[0]]
        self.claims[self.RUNS[2]] = "w-1"
        with self.assertRaisesRegex(RuntimeError, r"capacity: retry once w-1 has room") as held:
            self.ensure(self.RUNS[2])
        self.assertIn(self.pods[0]["metadata"]["name"], str(held.exception))
        self.assertIn("nothing created", str(held.exception))
        self.assertEqual(len(self.pods), 2, "two workers, the check and three gates are what w-1 holds")
        self.assertEqual(self.now, 90, "a bounded wait")
        # The Pod goes: the same run asks again and is the second worker.
        del self.pods[0]
        receipt = self.ensure(self.RUNS[2])
        self.assertEqual((len(self.pods), receipt["node"]), (2, "w-1"))

    def test_a_worker_waits_out_a_passing_pod(self):
        self.standing()
        del self.claims[self.RUNS[0]]
        self.claims[self.RUNS[2]] = "w-1"
        def leaves():
            if self.now == 30:
                del self.pods[0]
        self.each_poll = leaves
        self.ensure(self.RUNS[2])
        self.assertEqual((self.now, len(self.pods)), (30, 2))

    def test_the_receipt_says_its_worker_was_judged(self):
        # What `boss check` reads off the newest run before it creates a
        # check (check_host.rs): any client copies this answer whole.
        self.claims[self.RUNS[0]] = "w-1"
        first = self.ensure(self.RUNS[0])
        self.assertEqual(first["beside_a_check"], "claimed-workers-only")
        # A client refuses a second receipt that is not the first
        # (dispatch_started.rs, "already records another worker binding").
        self.assertEqual(self.ensure(self.RUNS[0]), first)
        # So a worker the generation before this one admitted keeps the
        # receipt that one gave, and never carries a mark nothing earned.
        (self.root / (first["session"] + ".beside-a-check.json")).unlink()
        older = {key: value for key, value in first.items() if key != "beside_a_check"}
        self.assertEqual(self.ensure(self.RUNS[0]), older)

    def test_a_worker_is_held_only_where_a_check_stands(self):
        self.standing()
        del self.claims[self.RUNS[0]]
        for checks in ([], [self.check("w-4", active=1)],
                       [self.check(conditions=[{"type": "Complete", "status": "True"}])]):
            with self.subTest(checks=checks):
                self.checks, run = checks, self.RUNS[2]
                self.claims[run] = "w-1"
                self.ensure(run)
                self.assertEqual(self.now, 0)
                self.assertNotIn("/api/claims/capacity?station=checks", self.asked)
                shutil.rmtree(self.root)
                self.pods.pop()
        # One waiting for its Pod, or its Pod's replacement, stands there.
        for status in ({}, {"active": 1}, {"terminating": 1, "conditions": [{"type": "Failed", "status": "True"}]}):
            with self.subTest(status=status):
                self.checks = [self.check(**status)]
                with self.assertRaisesRegex(RuntimeError, "capacity: retry"):
                    self.ensure(self.RUNS[2])

    def test_an_unread_or_refused_observation_is_its_own_outcome(self):
        """F5: only an observed worker Pod is a capacity wait. Everything
        else is said once, as what it was, and never asked for again."""
        forbidden = self.mod.ReadFailed("Kubernetes read failed", b"Error from server (Forbidden)")
        late = subprocess.TimeoutExpired(["get"], 120)
        self.claims[self.RUNS[2]] = "w-1"
        cases = [("jobs", lambda: self.refuse.update(jobs=forbidden), "get jobs -l app=check-lane: .*Forbidden"),
                 ("jobs", lambda: self.refuse.update(jobs=late), "timed out"),
                 ("jobs", lambda: setattr(self, "checks", None), "did not list"),
                 ("pods", lambda: self.refuse.update(pods=forbidden), "get pods -l boss.dev/purpose=isolated-build: .*Forbidden"),
                 ("pods", lambda: setattr(self, "pods", None), "did not list"),
                 ("ledger", lambda: self.refuse.update(ledger=True), "HTTP:403 forbidden")]
        for key, value in (("complete", False), ("basis", "projection"), ("station", "gates"), ("total_claims", 9),
                           ("claims", None), ("claims", [{"run": "../x"}])):
            cases.append(("ledger", lambda key=key, value=value: setattr(self, "ledger", lambda whole: {**whole, key: value}),
                          "claim ledger"))
        for what, broken, says in cases:
            with self.subTest(what=what, says=says):
                self.refuse, self.pods, self.now = {}, [self.pod("dev-build-" + "f" * 16)], 0
                self.checks, self.ledger = [self.check(active=1)], lambda whole: whole
                self.asked.clear()
                broken()
                with self.assertRaisesRegex((RuntimeError, ValueError, subprocess.TimeoutExpired), says) as error:
                    self.ensure(self.RUNS[2])
                self.assertNotIn("capacity:", str(error.exception))
                self.assertEqual(self.now, 0, "a refusal is not waited on")
                asked = [a if isinstance(a, str) else a[1] for a in self.asked]
                self.assertEqual(len(asked), len(set(asked)), "nor asked twice: %s" % asked)
        # Control: the same Pod, observed, is waited on.
        self.refuse, self.pods, self.ledger = {}, [self.pod("dev-build-" + "f" * 16)], lambda whole: whole
        self.checks = [self.check(active=1)]
        with self.assertRaisesRegex(RuntimeError, "capacity: retry once w-1 has room"):
            self.ensure(self.RUNS[2])
        self.assertEqual(self.now, 90)

    def test_a_worker_no_claim_places_is_refused_while_a_check_stands(self):
        """It may land beside the check under no claim, whichever verb asks."""
        self.checks = [self.check(active=1)]
        launched = patch.object(self.mod, "launch", side_effect=AssertionError("launched"))
        with launched, patch.object(self.mod, "kube_json", self.cluster), patch.object(self.mod, "door_read", self.door):
            with self.assertRaisesRegex(RuntimeError, "names no one host") as refused:
                self.mod.launch_beside_checks("a" * 40, {}, self.root.parent, None)
        self.assertNotIn("capacity:", str(refused.exception))
        self.assertEqual(self.now, 0)
        # And no verb allocates past the guard.
        import inspect
        self.assertNotRegex(inspect.getsource(self.mod.run_verb), r"(?<![_\w])launch\(")

    def unclaimed(self):
        """`dev-build start`: a worker no run and no claim asks for."""
        self.root.mkdir(mode=0o700, exist_ok=True)
        with patch.object(self.mod, "launch", self.allocate), patch.object(self.mod, "kube_json", self.cluster), \
             patch.object(self.mod, "door_read", self.door):
            self.mod.launch_beside_checks("a" * 40, {}, self.root, self.tree, name="dev-build-%016x" % (len(list(self.root.glob("*.binding.json"))) + 1))

    def test_a_worker_starts_from_the_seed_and_its_receipt_says_what_it_did(self):
        # Backlog db949aee: warm or cold, and why, is on the run's receipt.
        SEED, asked, run = "dev-seed-" + "c" * 12, [], iter(self.RUNS)
        choice, log = (SEED, None), subprocess.CompletedProcess([], 0, b"start: warm from " + b"c" * 40 + b"\n", b"")
        given, whole = [], self.allocate
        def allocate(*args, seed="not said", **kwargs):
            given.append(seed)
            if fault:
                raise RuntimeError(fault)
            return whole(*args, **kwargs)
        self.allocate, fault = allocate, None
        def start():
            self.pods.clear()
            with patch.object(self.mod, "chosen_seed", lambda root, config: choice), \
                 patch.object(self.mod, "kube", lambda argv, stdin=None: asked.append(argv) or log):
                return self.ensure(next(run))["start"]
        self.assertEqual((start(), given), ("warm from " + "c" * 40, [SEED]))
        self.assertEqual(asked[-1][0:4], ["logs", asked[-1][1], "-c", "published-bootstrap"])
        log = subprocess.CompletedProcess([], 0, b"start: cold\n", b"")
        self.assertEqual(start(), "cold: the clone held no finished seed")
        choice, count = (None, "no seed is held"), len(asked)
        self.assertEqual((start(), given[-1], len(asked)), ("cold: no seed is held", None, count))

    def test_an_unread_start_is_never_called_warm(self):
        for said, code in ((b"", 0), (b"start: warm from main\n", 0), (b"start: warm from " + b"c" * 40, 1)):
            answer = subprocess.CompletedProcess([], code, said, b"")
            self.assertEqual(self.mod.observed_start("dev-build-x", self.root, lambda argv: answer), "from a seed, its own word unread")
        def slow(argv):
            raise subprocess.TimeoutExpired(argv, 1)
        self.assertEqual(self.mod.observed_start("dev-build-x", self.root, slow), "from a seed, its own word unread")

    def test_a_failed_start_passes_its_seed_over_and_a_full_host_does_not(self):
        SEED = "dev-seed-" + "c" * 12
        self.root.mkdir(mode=0o700, exist_ok=True)
        mark = self.root / (SEED + ".failed-start.json")
        def fail(message, seed=SEED):
            with patch.object(self.mod, "chosen_seed", lambda root, config: (seed, None if seed else "none")), \
                 patch.object(self.mod, "launch", side_effect=RuntimeError(message)), patch.object(self.mod, "door_read", self.door), \
                 patch.object(self.mod, "kube_json", self.cluster), self.assertRaisesRegex(RuntimeError, message):
                self.mod.launch_beside_checks("a" * 40, {}, self.root, self.tree, name="dev-build-" + "0" * 16)
        fail("the volume never attached", seed=None)
        fail("worker unavailable after 300 seconds .capacity: retry once w-1 has room.".replace(".", " "))
        fail("worker storage budget reached: 8 worker volumes held; nothing created")
        self.assertFalse(mark.exists())
        fail("the volume never attached")
        self.assertTrue(mark.exists())
        # Two starts may fail on one seed; the second still says its own fault.
        fail("the second one")

    def test_an_unread_seed_is_a_cold_start_and_never_a_refused_one(self):
        with patch.object(self.mod, "kube", side_effect=subprocess.TimeoutExpired("kubectl", 1)):
            seed, why = self.mod.chosen_seed(self.root, {"worker_image": "x"})
        self.assertIsNone(seed)
        self.assertIn("could not be read", why)

    def on(self, node):
        return [pod["metadata"]["name"] for pod in self.pods if pod["spec"]["nodeName"] == node]

    def test_an_unclaimed_worker_and_a_check_never_share_a_host_in_either_order(self):
        """F6 (review 33e54743): each side reads the host, then creates. Both
        reads can pass before either Job exists, so no read decides it: a
        worker under no claim is never let on the lane's host at all."""
        self.standing(2)
        arrives = lambda: self.checks.append(self.check(active=1))
        # The reviewer's order: the check is created after the worker's read
        # of the check Jobs and before the worker is. Then the other: the
        # worker is created after the check's last read of the host and
        # before the check is.
        for order, before, after in (("check first", arrives, lambda: None), ("worker first", lambda: None, arrives)):
            with self.subTest(order=order):
                self.checks, self.pods = [], self.pods[:2]
                self.asked.clear()
                self.meanwhile = before
                self.unclaimed()
                after()
                self.assertIn(["get", "jobs", "-l", "app=check-lane"], self.asked)
                self.assertEqual((len(self.checks), len(self.claims), len(self.on("w-1")), len(self.pods)), (1, 2, 2, 3))

    def test_the_lanes_host_is_read_off_its_active_row_or_nothing_is_created(self):
        for refuse, rows, says in (({"rows": True}, self.rows, "HTTP:403 forbidden"), ({}, [], "no one active row"), ({}, {}, "no one active row"),
                                   ({}, self.rows[:1], "no one active row"), ({}, [self.rows[1]] * 2, "no one active row"),
                                   ({}, [{"status": "active"}], "allocation"), ({}, [{"status": "active", "allocation": {"host:W 1": "5"}}], "allocation")):
            with self.subTest(rows=rows, refuse=refuse):
                self.refuse, self.rows = refuse, rows
                with self.assertRaisesRegex(RuntimeError, says) as error:
                    self.unclaimed()
                self.assertIn("nothing created", str(error.exception))
                self.assertNotIn("capacity:", str(error.exception))
                self.assertEqual(self.pods, [])
        # A row that seats the lane on no build host keeps nobody off one.
        self.refuse, self.rows = {}, [{"status": "active", "allocation": {"account:x": "1"}}]
        self.unclaimed()
        self.assertEqual(len(self.on("w-1")), 1)
        # And a worker its claim places never asks: the claim is the room.
        self.asked.clear()
        self.claims[self.RUNS[0]], self.rows = "w-1", []
        self.ensure(self.RUNS[0])
        self.assertNotIn("/api/stations/checks/versions", self.asked)

    def test_the_job_launch_creates_is_the_one_kept_off_the_host(self):
        # The real launch(), as far as the intent it saves of the Job it is
        # about to create; the volume create is refused, so it ends there.
        def transport(argv, stdin=None):
            if argv[:2] == ["get", "pvc"]:
                return subprocess.CompletedProcess(argv, 0, b'{"items": []}', b"")
            reply = longhorn_reply(argv, [longhorn_node("w-4", 4000, 4000)], "25", "100")
            return reply or subprocess.CompletedProcess(argv, 1, b"", b"refused by the test")
        self.root.mkdir(mode=0o700)
        name = "dev-build-" + "f" * 16
        with self.assertRaisesRegex(RuntimeError, "volume not acknowledged"):
            self.mod.launch("a" * 40, ControllerContract.config(self), self.root, transport=transport, name=name, off=("w-1",))
        intent = self.mod.load_record(self.root / (name + ".intent.json"))
        self.assertFalse(self.mod.may_stand_on(intent["job"]["spec"]["template"]["spec"], "w-1"))

    def test_a_worker_kept_off_a_host_is_still_the_controllers_own(self):
        make = lambda **placed: self.mod.worker_job("dev-build-1234567890abcdef", "a" * 40, "registry.invalid/build@sha256:" + "b" * 64,
                                                    "http://forge.invalid/owner/repo.git", **placed)
        job, plain = make(off=("w-1",)), make()
        pod = job["spec"]["template"]["spec"]
        self.assertEqual(pod["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"], [{"matchExpressions": [
            {"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"},
            {"key": "kubernetes.io/hostname", "operator": "NotIn", "values": ["w-1"]}]}])
        self.assertIsNone(self.mod.job_node(pod), "kept off a host is placed on none")
        self.assertEqual([self.mod.may_stand_on(pod, node) for node in ("w-1", "w-4")], [False, True])
        # The controller recognises it, one made before this rule, and
        # neither for the other.
        for one, other in ((job, plain), (plain, job)):
            self.assertIsNone(self.mod.worker_error(one))
            self.assertTrue(self.mod.native_job_matches(one))
            self.assertTrue(self.mod.native_job_matches(one, copy.deepcopy(one)))
            self.assertFalse(self.mod.native_job_matches(one, copy.deepcopy(other)))
        # A claim's host is where the worker goes, whatever it is kept off.
        with self.assertRaises(ValueError):
            make(node="w-1", off=("w-1",))
        with self.assertRaises(ValueError):
            make(off=("w 1",))

    def test_a_run_whose_own_claim_does_not_stand_there_is_no_capacity_wait(self):
        self.standing(1)
        run = self.RUNS[2]
        self.claims[run] = "w-1"
        self.ledger = lambda whole: {**whole, "total_claims": 1, "claims": whole["claims"][:1]}
        with self.assertRaisesRegex(RuntimeError, "holds no claim on host:w-1") as refused:
            self.ensure(run)
        self.assertNotIn("capacity:", str(refused.exception))


if __name__ == "__main__":
    unittest.main()
