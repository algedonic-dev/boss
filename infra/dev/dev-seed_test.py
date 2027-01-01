import copy
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

HERE = Path(__file__).resolve().parent


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


FACTORY = load("dev_worker_factory", HERE / "dev-build.py")
SEED = load("dev_seed", HERE / "dev-seed.py")
READER = load("worker_declaration", HERE.parent / "consist-worker/declaration.py")
HEAD = "3f2f42f98e" + "0" * 30
NAME = "dev-seed-" + HEAD[:12]
PROOF = "dev-seed-proof-" + HEAD[:12]
IMAGE = "registry.invalid/boss-dev@sha256:" + "a" * 64
CONFIG = {"worker_image": IMAGE, "forge_url": "http://forge.invalid/boss.git"}
GIB = 2 ** 30


def answer(body, code=0, err=b""):
    return subprocess.CompletedProcess([], code, json.dumps(body).encode(), err)


class Cluster:
    """The API as far as the verb asks it, with every write kept in order."""

    def __init__(self, volumes=(), room=200, refuse=None, state=None):
        self.volumes, self.room, self.refuse, self.state = list(volumes), room, refuse, state or {}
        self.created = []

    def __call__(self, argv, stdin=None):
        if argv[0] == "create":
            body = json.loads(stdin)
            if self.refuse == body["kind"]:
                return answer({}, 1, b"forbidden")
            self.created.append(body)
            return answer({"metadata": {"name": body["metadata"]["name"], "uid": "uid-" + body["kind"]}})
        if argv[0] == "logs":
            return subprocess.CompletedProcess([], 0, self.state.get("log", b"stamp\n"), b"")
        what = argv[1]
        if what == "pvc" and argv[2].startswith("dev-seed-"):
            # kubectl leaves who wrote what, and when, out unless it is asked.
            fields = self.state.get("fields", []) if "--show-managed-fields" in argv else []
            return answer({"metadata": {"name": argv[2], "managedFields": fields}})
        if what == "pvc":
            return answer({"items": [{"metadata": {"name": n}} for n in self.volumes]})
        if what == "settings.longhorn.io":
            return answer({"metadata": {"name": argv[2]}, "value": self.state["settings"][argv[2]]})
        if what == "nodes.longhorn.io":
            return answer({"items": []})
        if what == "job":
            return answer({"metadata": {"name": argv[2]}, "status": self.state.get("job", {})})
        if what == "pods":
            return answer({"items": self.state.get("pods", [])})
        raise AssertionError(argv)


class SeedTests(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory()
        self.addCleanup(held.cleanup)
        self.root = Path(held.name)
        # Longhorn's own readings are dev-build_test's subject; here only the
        # number of volumes they leave room for matters.
        self.slots = 2
        for name, value in (("longhorn_floor", lambda s: 25), ("longhorn_overprovision", lambda s: 100),
                            ("placeable_disks", lambda n, f, o: []), ("longhorn_reading", lambda d, f: "the reading"),
                            ("placeable_slots", lambda d, held=0: self.slots)):
            self.addCleanup(setattr, FACTORY, name, getattr(FACTORY, name))
            setattr(FACTORY, name, value)

    def cluster(self, **kw):
        cluster = Cluster(**kw)
        cluster.state["settings"] = {FACTORY.LONGHORN_FLOOR_SETTING: "25", FACTORY.LONGHORN_OVERPROVISION_SETTING: "100"}
        return cluster

    def build(self, cluster):
        return SEED.build(FACTORY, self.root, HEAD, CONFIG, ("w-2",), cluster)

    def prove(self, cluster):
        return SEED.prove(FACTORY, self.root, NAME, CONFIG, (), cluster)

    def test_a_seed_is_built_by_its_own_job_from_main_and_stamped_last(self):
        job = SEED.seed_job(FACTORY, HEAD, IMAGE, CONFIG["forge_url"])
        pod = job["spec"]["template"]["spec"]
        self.assertEqual([c["name"] for c in pod["containers"]], ["seed"])
        lines = pod["containers"][0]["command"][2].strip().split("\n")
        self.assertIn('git merge-base --is-ancestor "$head" refs/remotes/origin/main', lines[:3])  # before anything of the commit's runs
        self.assertTrue(lines[-1].endswith("/workspace/target/.seed-head"))
        # The bootstrap is the only container that meets the forge token, and
        # the build writes the target a worker's own cargo reads.
        self.assertNotIn("forge-read", [m["name"] for m in pod["containers"][0]["volumeMounts"]])
        self.assertIn({"name": "CARGO_TARGET_DIR", "value": "/workspace/target"}, pod["containers"][0]["env"])
        self.assertEqual({v["name"] for v in pod["volumes"]}, {"workspace", "forge-read"})
        self.assertEqual(pod["volumes"][0]["persistentVolumeClaim"]["claimName"], NAME)
        self.assertEqual((job["spec"]["backoffLimit"], job["spec"]["activeDeadlineSeconds"]), (0, 7200))

    def test_a_seed_is_compiled_with_the_pre_flights_own_settings(self):
        # Cargo compiles again whatever another flag compiled, so each setting
        # below must stand in both, or the seed warms nothing.
        gate = (HERE.parent / "gate.sh").read_text()
        for setting, there in (("export CARGO_INCREMENTAL=0", "\nexport CARGO_INCREMENTAL=0\n"),
                               ("--all-features --all-targets -- -D warnings",
                                'cargo clippy "${LINT_CLIPPY[@]}" --all-features --all-targets -- -D warnings\n'),
                               ("--all-features --no-fail-fast --no-run",
                                'cargo test "${build[@]}" --all-features --no-fail-fast --no-run'),
                               ("$(wt_test_build_jobs ", "PIN_BUILD_JOBS=$(wt_test_build_jobs ")):
            with self.subTest(setting=setting):
                self.assertIn(setting, SEED.SEED_BUILD)
                self.assertIn(there, gate)

    def test_a_seed_links_no_integration_test_and_says_its_size_after_each_build(self):
        # 438 test binaries filled the first seed's volume (db949aee).
        lines = SEED.SEED_BUILD.strip().split("\n")
        built = [i for i, line in enumerate(lines) if "infra/dev/wt-cargo " in line]
        self.assertEqual(len(built), 2)
        self.assertTrue(lines[built[1]].endswith(" --no-run --lib --bins"))
        self.assertEqual([i for i, line in enumerate(lines) if line == "du -sm /workspace/target"],
                         [built[0] + 1, built[1] + 2])

    def test_a_proof_holds_no_token_and_runs_nothing_from_the_clone(self):
        pod = SEED.proof_job(FACTORY, NAME, IMAGE)["spec"]["template"]["spec"]
        self.assertEqual(pod["initContainers"], [])
        self.assertNotIn("secret", json.dumps(pod["volumes"]))
        script = pod["containers"][0]["command"][2]
        self.assertEqual([line.split()[0] for line in script.strip().split("\n")], ["set", "stat", "cat", "du"])
        for name in ("dev-build-" + "0" * 16, PROOF, NAME + "0"):
            with self.assertRaises(ValueError):
                SEED.proof_job(FACTORY, name, IMAGE)

    def test_a_volume_is_owned_by_its_job_from_birth(self):
        cluster = self.cluster()
        self.assertEqual(self.build(cluster), {"name": NAME, "job_uid": "uid-Job", "volume_uid": "uid-PersistentVolumeClaim"})
        job, volume = cluster.created
        self.assertEqual((job["kind"], volume["kind"]), ("Job", "PersistentVolumeClaim"))
        self.assertEqual(volume["metadata"]["ownerReferences"],
                         [{"apiVersion": "batch/v1", "kind": "Job", "name": NAME, "uid": "uid-Job"}])
        self.assertNotIn("dataSource", volume["spec"])
        self.assertEqual(FACTORY.job_off(job["spec"]["template"]["spec"]), ("w-2",))
        # Refused halfway, no volume stands: the Job alone is left, bounded.
        for refused, left in (("Job", []), ("PersistentVolumeClaim", ["Job"])):
            cluster = self.cluster(refuse=refused)
            with self.assertRaisesRegex(RuntimeError, refused + ".*not created: forbidden"):
                self.build(cluster)
            self.assertEqual([b["kind"] for b in cluster.created], left)

    def test_a_proof_clones_a_seed_that_finished_and_no_other(self):
        cluster = self.cluster(volumes=[NAME, "dev-seed-" + "b" * 12], state={"job": {"succeeded": 1}})
        self.prove(cluster)
        self.assertEqual(cluster.created[1]["spec"]["dataSource"], {"kind": "PersistentVolumeClaim", "name": NAME})
        for status, word in (({}, "running"), ({"active": 1}, "running"), ({"failed": 1}, "failed")):
            cluster = self.cluster(volumes=[NAME], state={"job": status})
            with self.assertRaisesRegex(RuntimeError, "is %s, so it is not a seed" % word):
                self.prove(cluster)
            self.assertEqual(cluster.created, [])

    def test_a_seed_never_takes_a_name_in_use_a_third_volume_or_the_last_room(self):
        for volumes, slots, why in (([NAME], 2, "held already"),
                                    (["dev-seed-" + c * 12 for c in "bc"], 9, "the most is 2"),
                                    (["dev-build-" + "0" * 16], 1, "last worker's room .1 volumes held")):
            self.slots = slots
            cluster = self.cluster(volumes=volumes)
            with self.assertRaisesRegex(RuntimeError, why):
                self.build(cluster)
            self.assertEqual(cluster.created, [])

    def reading(self, name, log=b"", placed="2026-12-30T08:10:00Z", started="2026-12-30T08:11:30Z", **state):
        """What `seed read` says of a finished Job whose claim was made at 08:00."""
        field = lambda manager, key, at: {"manager": manager, "time": at, "fieldsV1": {"f:metadata": {"f:annotations": {key: {}}}}}
        fields = [field("kubectl-create", "f:other", "2026-12-30T08:00:00Z"),
                  field("kube-controller-manager", "f:pv.kubernetes.io/bind-completed", "2026-12-30T08:10:05Z")]
        if placed:
            fields.insert(1, field("kube-scheduler", "f:volume.kubernetes.io/selected-node", placed))
        ended = {"state": {"terminated": {"startedAt": started, "finishedAt": "2026-12-30T08:40:00Z", "exitCode": 0}}}
        pod = {"metadata": {"name": name + "-abcde"}, "status": {"containerStatuses": [ended]}}
        return SEED.read(FACTORY, self.root, name, self.cluster(
            state={"job": {"succeeded": 1}, "pods": [pod], "fields": fields, "log": log, **state}))

    def test_a_volume_is_timed_from_its_host_to_its_mount_and_by_nothing_else(self):
        # Review fd4f1238 F1: the seed checks source out before its container
        # starts and the proof does not, so a time to that start is not a
        # volume's. Mounted 15 s after a host was chosen, both read 15.
        mounted = b"compiled\nmounted 1798618215\n39000\t/workspace/target\n"
        checkout = self.reading(NAME, mounted, started="2026-12-30T08:25:00Z")
        bare = self.reading(PROOF, mounted, started="2026-12-30T08:10:16Z")
        self.assertEqual((checkout["volume_seconds"], checkout["setup_seconds"]), (15, 885))
        self.assertEqual((bare["volume_seconds"], bare["setup_seconds"]), (15, 1))
        # A slower clone is the one thing that moves it.
        slow = self.reading(PROOF, mounted.replace(b"8215", b"8395"), started="2026-12-30T08:13:16Z")
        self.assertEqual((slow["volume_seconds"], slow["setup_seconds"]), (195, 1))
        # An unread stamp is no reading, never the claim's own birth instead.
        self.assertIsNone(self.reading(PROOF, mounted, placed=None)["volume_seconds"])
        for log in (b"", b"unmounted 1798618215\n", b"mounted soon\n"):
            self.assertIsNone(self.reading(PROOF, log)["volume_seconds"])
        # Both print the same file's time: the Pod's sandbox writes it once
        # its volumes are mounted and before an image is pulled.
        for script in (SEED.SEED_BUILD, SEED.PROOF_READ):
            self.assertEqual(script.count("\nstat -c 'mounted %Y' /etc/resolv.conf\n"), 1)

    def test_a_reading_says_how_the_job_stands(self):
        done = self.reading(PROOF, b"stamp\n")
        self.assertEqual((done["state"], done["run_seconds"], done["exit"], done["said"]), ("succeeded", 1710, 0, "stamp\n"))
        read = lambda state: SEED.read(FACTORY, self.root, PROOF, self.cluster(state=state))
        waiting = read({"pods": [{"metadata": {"name": "p"}, "status": {}}]})
        self.assertEqual((waiting["state"], waiting["volume_seconds"], waiting["said"]), ("running", None, None))
        self.assertEqual(read({"job": {"failed": 1}})["pods"], 0)
        with self.assertRaises(ValueError):
            SEED.read(FACTORY, self.root, "dev-build-" + "0" * 16, self.cluster())

    def test_both_jobs_are_declared_and_a_changed_one_is_not(self):
        for job in (SEED.seed_job(FACTORY, HEAD, IMAGE, CONFIG["forge_url"], ("w-2",)), SEED.proof_job(FACTORY, NAME, IMAGE)):
            live = copy.deepcopy(job)
            live["metadata"].update(uid="u", creationTimestamp="t", generation=1)
            live["status"] = {"active": 1}
            live["spec"].update(suspend=False, completions=1)
            pod = live["spec"]["template"]["spec"]
            if not pod["initContainers"]:
                del pod["initContainers"]
            self.assertTrue(SEED.recognized(FACTORY, READER, live), job["metadata"]["name"])
            for change in (lambda j: j["metadata"].update(name="dev-seed-foreign"),
                           lambda j: j["metadata"].update(namespace="boss"),
                           lambda j: j["spec"]["template"]["spec"]["containers"][0]["command"].__setitem__(2, "id"),
                           lambda j: j["spec"]["template"]["spec"].update(serviceAccountName="dev-session"),
                           lambda j: j["spec"].update(ttlSecondsAfterFinished=999999)):
                forged = copy.deepcopy(live)
                change(forged)
                self.assertFalse(SEED.recognized(FACTORY, READER, forged))

    def held(self, head=HEAD, ended="2026-12-31T06:30:00Z", job=None, volume=None, image=IMAGE):
        """A finished seed as the API lists it: its Job and the volume that Job owns."""
        live = SEED.seed_job(FACTORY, head, image, CONFIG["forge_url"], ("w-2",))
        live["metadata"]["uid"] = "uid-" + head
        live["status"] = {"succeeded": 1, "completionTime": ended}
        (job or (lambda j: None))(live)
        name = live["metadata"]["name"]
        meta = {"name": name, "ownerReferences": [{"kind": "Job", "name": name, "uid": "uid-" + head}]}
        (volume or (lambda v: None))(meta)
        return live, {"metadata": meta}

    def warmest(self, *held):
        lists = {"jobs": [job for job, _ in held], "pvc": [volume for _, volume in held]}
        return SEED.warmest(FACTORY, READER, self.root, IMAGE, lambda argv, stdin=None: answer({"items": lists[argv[1]]}))

    def test_a_worker_starts_from_the_newest_finished_seed(self):
        newer = "4a" + HEAD[2:]
        self.assertEqual(self.warmest(self.held(), self.held(newer, "2026-12-31T08:30:00Z")), ("dev-seed-" + newer[:12], None))
        self.assertEqual(self.warmest(self.held(newer, "2026-12-31T05:30:00Z"), self.held()), (NAME, None))
        self.assertEqual(self.warmest(), (None, "no seed is held"))

    def test_a_seed_that_may_not_be_started_from_is_a_cold_start_that_says_why(self):
        for why, held in (
                ("is not finished", self.held(job=lambda j: j.update(status={"active": 1}))),
                ("is not finished", self.held(job=lambda j: j.update(status={"failed": 1}))),
                ("has no volume of its own", self.held(volume=lambda v: v.update(deletionTimestamp="t"))),
                ("has no volume of its own", self.held(volume=lambda v: v.update(ownerReferences=[]))),
                ("has no volume of its own", self.held(volume=lambda v: v.update(name="another"))),
                ("was compiled by another image", self.held(image=IMAGE.replace("a" * 64, "b" * 64))),
                ("is not a seed this controller builds",
                 self.held(job=lambda j: j["spec"]["template"]["spec"]["containers"][0]["command"].__setitem__(2, "id")))):
            with self.subTest(why=why):
                self.assertEqual(self.warmest(held), (None, "%s %s" % (NAME, why)))
        FACTORY.save_record(SEED.failed_start(self.root, NAME), {"seed": NAME})
        self.assertEqual(self.warmest(self.held()), (None, "a start from %s failed" % NAME))


if __name__ == "__main__":
    unittest.main()
