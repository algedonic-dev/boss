"""One compiled copy of main for workers to start from, and the clone that times it.

Backlog db949aee, design 12559782 (David, 2026-11-13). A worker starts
cold: its first pre-flight builds for 9 to 17 minutes and its second on the
same volume for 4 to 5 (18 logs, 2026-12-30). The design starts it on a
clone of a volume that already holds main's compiled output, and accepts
that only on a measurement: the clone plus a warm first build must beat a
cold one. This module makes the two things that measurement needs and
chooses the seed a new worker starts from (`warmest`, called by the one door
that allocates workers). Nothing builds a seed by itself yet.

A SEED is a Job and the volume it owns, named for main's commit. It is
written once: the Job's one container builds, stamps .seed-head last and
ends, so a Job that did not succeed is not a seed and no clone can read one
that is being rewritten. Its checkout is the worker's own bootstrap and its
code is main's, because a worker that could write a seed could plant in
every later one (the gate seed's rule, c1e2e951). A PROOF is a second Job on
a clone of that volume. It holds no forge token and runs nothing from the
clone: it reads the stamp and the size. Both print when their volumes were
mounted, so what the clone cost over an empty volume is read from two
intervals that hold nothing else (`read`).

Neither volume is deleted by hand: this session may create a claim and not
delete one, so each is owned by its Job and goes when that Job's bounded
life ends. Neither draws a claim on a host's vCPU, so like every worker
without one they are kept off the check lane's host (`check_hosts`).
"""
import copy
import datetime
import json
import re
import subprocess
import uuid

SEED_NAME = re.compile(r"dev-seed-[0-9a-f]{12}")
PROOF_NAME = re.compile(r"dev-seed-proof-[0-9a-f]{12}")
# Volumes of 40 GiB on the disks workers place on. One more seed, or a second
# proof beside two seeds, waits until an older one expires.
SEED_LIMIT = 2
# A seed build is a cold one: 26 minutes for a first pre-flight on a busy
# host (2026-12-30). A seed is kept for a morning's proofs after it ends.
SEED_DEADLINE = 7200
SEED_KEPT = 14400
PROOF_DEADLINE = 1800
PROOF_KEPT = 3600

# What a builder's first pre-flight compiles, with its own settings: cargo
# builds again what was compiled under other flags, so a seed that differs in
# one is a cold start that looks warm (dev-seed_test.py holds them to
# gate.sh). The packages are the ones 21 of the last 25 pre-flights' pin
# builds named (2026-12-30). A test binary takes up to 6.4 GiB to compile, so
# that build is as wide as the memory holds. Niced, because gates share the
# host. The stamp is last, so its presence says the build finished.
#
# `--lib --bins` leaves the integration tests unlinked. Those eight packages
# declare 438 of them at about 120 MB each, some 50 GB, and the first seed
# filled its 40 GiB volume on them. What they link against is kept, 2 GB in a
# worker after its pre-flight, and a change links its own tests again anyway.
# The size is printed after each build, so a full disk says which filled it.
SEED_BUILD = r'''set -euo pipefail
head=$(git rev-parse HEAD)
git merge-base --is-ancestor "$head" refs/remotes/origin/main
. infra/dev/wt-target-dir.sh
export CARGO_INCREMENTAL=0
nice -n 19 infra/dev/wt-cargo clippy --workspace --all-features --all-targets -- -D warnings
du -sm /workspace/target
CARGO_BUILD_JOBS=$(wt_test_build_jobs "$CARGO_BUILD_JOBS") nice -n 19 infra/dev/wt-cargo test -p boss-cli -p boss-dispatcher -p boss-dispatcher-handlers -p boss-events -p boss-gateway -p boss-jobs -p boss-policy-client -p boss-testing --all-features --no-fail-fast --no-run --lib --bins
stat -c 'mounted %Y' /etc/resolv.conf
du -sm /workspace/target
printf '%s\n' "$head" > /workspace/target/.seed-head
'''

# The clone is data here: read, never run.
PROOF_READ = r'''set -euo pipefail
stat -c 'mounted %Y' /etc/resolv.conf
cat /workspace/target/.seed-head
du -sm /workspace/target
'''


def renamed(job, name):
    """A worker Job's shape under this module's name, one container and no database."""
    job = copy.deepcopy(job)
    template = job["spec"]["template"]
    pod = template["spec"]
    job["metadata"]["name"] = name
    for labels in (job["metadata"]["labels"], template["metadata"]["labels"]):
        labels["boss.dev/session"] = name
    pod["containers"] = pod["containers"][:1]
    keep = {m["name"] for c in pod["containers"] + pod["initContainers"] for m in c["volumeMounts"]}
    pod["volumes"] = [v for v in pod["volumes"] if v["name"] in keep]
    pod["volumes"][0]["persistentVolumeClaim"]["claimName"] = name
    return job


def seed_job(factory, head, image, forge_url, off=()):
    job = renamed(factory.worker_job("dev-build-" + "0" * 16, head, image, forge_url, off=off), "dev-seed-" + head[:12])
    container = job["spec"]["template"]["spec"]["containers"][0]
    container.update(name="seed", command=["/bin/bash", "-c", SEED_BUILD])
    job["spec"].update(activeDeadlineSeconds=SEED_DEADLINE, ttlSecondsAfterFinished=SEED_KEPT)
    return job


def proof_job(factory, seed, image, off=()):
    if not SEED_NAME.fullmatch(seed):
        raise ValueError("a proof reads a clone of a seed, dev-seed-<12 hex>")
    head = seed.removeprefix("dev-seed-")
    # The head and forge only fill the bootstrap this Job drops: no init, no
    # Secret, so the clone never meets a credential.
    job = factory.worker_job("dev-build-" + "0" * 16, head.ljust(40, "0"), image, "http://unused.invalid/none", off=off)
    job["spec"]["template"]["spec"]["initContainers"] = []
    job = renamed(job, "dev-seed-proof-" + head)
    container = job["spec"]["template"]["spec"]["containers"][0]
    container.update(name="proof", command=["/bin/bash", "-c", PROOF_READ], workingDir="/workspace",
                     resources={"requests": {"cpu": "100m", "memory": "128Mi"},
                                "limits": {"cpu": "1", "memory": "512Mi"}})
    job["spec"].update(activeDeadlineSeconds=PROOF_DEADLINE, ttlSecondsAfterFinished=PROOF_KEPT)
    return job


def recognized(factory, defaults, job):
    """Whether a live Job is exactly one this module makes, never by its labels alone."""
    try:
        name = job["metadata"]["name"]
        pod = job["spec"]["template"]["spec"]
        image, off = pod["containers"][0]["image"], factory.job_off(pod)
        if SEED_NAME.fullmatch(name):
            command = pod["initContainers"][0]["command"]
            expected = seed_job(factory, command[4], image, command[5], off)
        elif PROOF_NAME.fullmatch(name):
            expected = proof_job(factory, name.replace("-proof", "", 1), image, off)
        else:
            return False
        actual = copy.deepcopy(job)
        # The API omits an empty list.
        actual["spec"]["template"]["spec"].setdefault("initContainers", [])
        actual = defaults.normalized(actual)
        if actual is None:
            return False
        for init in actual["spec"]["template"]["spec"]["initContainers"]:
            if not defaults.remove_default(init, "resources", {}):
                return False
        return defaults.matches(expected, actual, {})
    except (KeyError, TypeError, IndexError, ValueError, AttributeError):
        return False


def claim(factory, name, job_uid, source=None):
    spec = {"accessModes": ["ReadWriteOnce"], "storageClassName": factory.WORKER_VOLUME_CLASS,
            "resources": {"requests": {"storage": factory.WORKER_VOLUME}}}
    if source is not None:
        spec["dataSource"] = {"kind": "PersistentVolumeClaim", "name": source}
    owner = {"apiVersion": "batch/v1", "kind": "Job", "name": name, "uid": job_uid}
    return {"apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": {"name": name, "namespace": "boss-dev", "ownerReferences": [owner]}, "spec": spec}


class Door:
    """The cluster as this verb uses it: every answer kept, a write never retried."""

    def __init__(self, factory, root, name, transport):
        self.factory, self.root, self.name, self.transport = factory, root, name, transport

    def keep(self, receipt):
        self.factory.save_record(self.root / ("%s.%s.json" % (self.name, uuid.uuid4().hex)), receipt)

    def read(self, argv):
        return self.factory.kube_json(argv, transport=self.transport, record=self.keep)

    def create(self, body):
        receipt = {"create": body, "completion": "unproven"}
        what = "%s %s" % (body["kind"], self.name)
        try:
            out = self.transport(["create", "-f", "-", "-o", "json"], json.dumps(body).encode())
            receipt.update(exit=out.returncode, completion="observed", stdout=out.stdout.decode("utf-8", "replace"),
                           stderr=out.stderr.decode("utf-8", "replace"))
        except subprocess.TimeoutExpired:
            raise RuntimeError(what + ": create timed out, outcome unknown, not retried") from None
        finally:
            self.keep(receipt)
        if out.returncode:
            raise RuntimeError("%s was not created: %s" % (what, receipt["stderr"].strip()[-400:]))
        return json.loads(out.stdout)["metadata"]["uid"]


def admit(factory, door, most):
    """Refuse a name in use, one volume too many, or the last worker's room."""
    names = [v["metadata"]["name"] for v in door.read(["get", "pvc"])["items"]]
    seeds = sorted(n for n in names if n.startswith("dev-seed-"))
    # A volume by this name is an earlier Job's; a new Job would mount it.
    if door.name in names:
        raise RuntimeError("volume %s is held already; `seed read %s` says by what; nothing created" % (door.name, door.name))
    if len(seeds) >= most:
        raise RuntimeError("%d seed volume(s) held (%s) and the most is %d; one goes when its Job expires; nothing created"
                           % (len(seeds), ", ".join(seeds), most))
    held = len(seeds) + sum(1 for n in names if re.fullmatch(r"dev-build-[0-9a-f]{16}", n))
    system = "--namespace=" + factory.LONGHORN_NAMESPACE
    setting = lambda key: door.read(["get", "settings.longhorn.io", key, system])
    floor = factory.longhorn_floor(setting(factory.LONGHORN_FLOOR_SETTING))
    over = factory.longhorn_overprovision(setting(factory.LONGHORN_OVERPROVISION_SETTING))
    disks = factory.placeable_disks(door.read(["get", "nodes.longhorn.io", system])["items"], floor, over)
    if factory.placeable_slots(disks, held=held) < 2:
        raise RuntimeError("a seed never takes the last worker's room (%d volumes held); %s; nothing created"
                           % (held, factory.longhorn_reading(disks, floor)))


def create(factory, root, job, source, most, transport):
    """The Job, then the volume it owns from birth.

    The Job's Pod waits for a volume of its name. In this order nothing is
    left without an owner: a volume that is refused leaves a Job that ends
    at its deadline, where the other order leaves a volume nobody may delete.
    """
    name = job["metadata"]["name"]
    door = Door(factory, root, name, transport)
    with factory.storage_budget_lock(root):
        admit(factory, door, most)
        job_uid = door.create(job)
        volume_uid = door.create(claim(factory, name, job_uid, source))
    return {"name": name, "job_uid": job_uid, "volume_uid": volume_uid}


def build(factory, root, head, config, off, transport):
    return create(factory, root, seed_job(factory, head, config["worker_image"], config["forge_url"], off),
                  None, SEED_LIMIT, transport)


def prove(factory, root, seed, config, off, transport):
    job = proof_job(factory, seed, config["worker_image"], off)
    state = read(factory, root, seed, transport)["state"]
    if state != "succeeded":
        raise RuntimeError("%s is %s, so it is not a seed; nothing created" % (seed, state))
    return create(factory, root, job, seed, SEED_LIMIT + 1, transport)


def warmest(factory, defaults, root, image, transport):
    """(the newest finished seed a worker may start from, None), or (None, why it starts cold).

    Only a Job this module makes counts, never one by its name, and only one
    compiled by the image the worker runs: cargo compiles everything again
    under another compiler. A seed a start failed on is passed over, so one
    bad copy costs one start and not every later one.
    """
    door = Door(factory, root, "dev-seed-choice", transport)
    jobs = door.read(["get", "jobs", "-l", "boss.dev/purpose=isolated-build"])["items"]
    volumes = {v["metadata"]["name"]: v["metadata"] for v in door.read(["get", "pvc"])["items"]}
    why, ready = "no seed is held", []
    for job in jobs:
        name = job["metadata"]["name"]
        if not SEED_NAME.fullmatch(name):
            continue
        volume = volumes.get(name) or {}
        if not recognized(factory, defaults, job):
            why = "%s is not a seed this controller builds" % name
        elif not (job.get("status") or {}).get("succeeded"):
            why = "%s is not finished" % name
        elif volume.get("deletionTimestamp") or job["metadata"]["uid"] not in [o.get("uid") for o in volume.get("ownerReferences") or []]:
            why = "%s has no volume of its own" % name
        elif job["spec"]["template"]["spec"]["containers"][0]["image"] != image:
            why = "%s was compiled by another image" % name
        elif failed_start(root, name).exists():
            why = "a start from %s failed" % name
        else:
            ready.append((instant(job["status"]["completionTime"]), name))
    return (max(ready)[1], None) if ready else (None, why)


def failed_start(root, seed):
    return root / (seed + ".failed-start.json")


def instant(text):
    return datetime.datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp() if text else None


def seconds(start, end):
    return None if start is None or end is None else int(end - start)


def placed(volume):
    """When the scheduler chose the volume's host, which starts its making."""
    for entry in volume["metadata"].get("managedFields") or []:
        annotations = ((entry.get("fieldsV1") or {}).get("f:metadata") or {}).get("f:annotations") or {}
        if "f:volume.kubernetes.io/selected-node" in annotations:
            return instant(entry.get("time"))
    return None


def mounted(said):
    """When the Pod's volumes were mounted, as its container printed it.

    The Pod's sandbox writes /etc/resolv.conf once every volume is mounted
    and before any image is pulled. The cluster's own stamp for that moment,
    PodReadyToStartContainers, equalled it to the second on a live worker
    (2026-12-30) and is overwritten when the Pod ends.
    """
    stamps = re.findall(r"^mounted ([0-9]{10})$", said or "", re.MULTILINE)
    return int(stamps[-1]) if stamps else None


def read(factory, root, name, transport):
    """What the cluster says of one seed or proof, timed by its own stamps.

    `volume_seconds` runs from the choice of a host to the mount: an empty
    volume's making for a seed, the clone's for a proof. A clone costs the
    difference. `setup_seconds` is the rest of the way to the container's
    start, the image and, for a seed alone, the checkout, so it is never part
    of that cost (review fd4f1238 F1). Nor is a wait for room on a host,
    which ends where `volume_seconds` starts.
    """
    if not SEED_NAME.fullmatch(name) and not PROOF_NAME.fullmatch(name):
        raise ValueError("a seed is dev-seed-<12 hex> and its proof dev-seed-proof-<12 hex>")
    door = Door(factory, root, name, transport)
    job = door.read(["get", "job", name])
    volume = door.read(["get", "pvc", name, "--show-managed-fields"])
    pods = door.read(["get", "pods", "-l", "job-name=" + name])["items"]
    status = job.get("status") or {}
    state = "succeeded" if status.get("succeeded") else "failed" if status.get("failed") else "running"
    answer = {"name": name, "state": state, "volume_seconds": None, "setup_seconds": None,
              "run_seconds": None, "exit": None, "said": None}
    if len(pods) != 1:
        return {**answer, "pods": len(pods)}
    states = (pods[0].get("status") or {}).get("containerStatuses") or [{}]
    now = states[0].get("state") or {}
    ended = now.get("terminated") or {}
    started = instant(ended.get("startedAt") or (now.get("running") or {}).get("startedAt"))
    answer.update(run_seconds=seconds(started, instant(ended.get("finishedAt"))), exit=ended.get("exitCode"))
    if ended:
        log = transport(["logs", pods[0]["metadata"]["name"], "--tail=20", "--limit-bytes=16384"])
        if log.returncode:
            return {**answer, "said": "log unread"}
        said = log.stdout.decode("utf-8", "replace")
        ready = mounted(said)
        answer.update(said=said, volume_seconds=seconds(placed(volume), ready), setup_seconds=seconds(ready, started))
    return answer
