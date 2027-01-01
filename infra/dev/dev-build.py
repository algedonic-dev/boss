#!/usr/bin/python3 -I
"""Execute repository programs in an uncredentialed Pod, never here.

Installed from published main by install-control.sh. The controller owns
Kubernetes calls and its private session record; worker output is data.
"""
import argparse
import base64
import collections
import contextlib
from dataclasses import asdict, dataclass
import datetime
import errno
import fcntl
import fnmatch
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import shlex
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import uuid
from urllib.parse import urlsplit


# Backlog 2346fe79 (2026-10-18): nine workers started in one burst after
# re-activation, each with its own 150Gi Longhorn volume (about 1.35 TiB
# reserved); the eighth and ninth could not place a replica ("not ready
# for workloads") and sat in Init until the launch gave up, and every
# given-up launch left its Job, and the volume it owns, behind. So the
# size and the count are both bounded here. Six of them reserved 600Gi at
# 100Gi each, under the ~1 TiB that seven 150Gi volumes placed before the
# burst failed.
#
# Backlog b3ad4219 (2026-11-10): 100Gi was sized to hold the cold
# `cargo test --all-features` target of the whole workspace (~74 GB,
# infra/cluster/manifests/boss-dev.yaml), which no builder runs, and the
# budget below divides placeable space by this size: with w-2 down, w-1's
# 296.7 GiB placed two workers, three builders were refused that day, and
# gate bays sat idle. MEASURED that day in run c0a4b4cd's own worker, df
# sampled every 3 s inside it: a cold workspace clippy (7.9 GB), a
# targeted boss-testing test (10.1 GB), then `gate.sh --lint` complete
# (its workspace clippy and 80 tree-wide pins, into a second target)
# peaked at 17.9 GB (16.7 GiB): wt-cargo's target 9.6 GB, the pre-flight's
# 7.4 GB, cargo home 0.4 GB, source 0.14 GB. That measured sequence fits
# in 40Gi. A full test target plus pre-flight can exceed the budget:
# gate.sh checks its 12 GiB free-space floor before every phase
# (e3ec2d95, measured on runs 2e458a4d, 2b3a214e and ce167bae).
#
# Backlog a4f981e4 step 6 (David approved 2026-12-05T21:38Z): 6 -> 8, so
# each of the eight worker claims engineering floats (four on w-1, four on
# w-4) has a volume, and a claimed builder never meets this ceiling first
# (review 974824e5 finding 3; pinned by station_tree.rs
# the_worker_volume_limit_admits_every_worker_claim_engineering_floats).
# Eight reserve 320Gi. This is a ceiling, not the budget: the measured
# placeable space below still refuses a worker that does not fit.
WORKER_VOLUME_GIB = 40
WORKER_VOLUME = "%dGi" % WORKER_VOLUME_GIB
WORKER_VOLUME_LIMIT = 8
# Where the worker mounts its volume. Below 2 GiB a test binary link can
# run out of space, so a failed command gets a low-space observation.
WORKER_VOLUME_PATH = "/workspace"
WORKER_FULL_BYTES = 2 * 2 ** 30
# Backlog e14a472d (option C, David 2026-10-29): the class a worker
# volume is cut from, and the Longhorn node tag its nodeSelector names
# (infra/cluster/manifests/boss-dev.yaml). The class binds on its first
# consumer and places a replica only on a node carrying the tag, which
# every Talos worker declares and no control plane does, so a worker's
# replica no longer lands on a system disk beside etcd and the
# database. The budget below counts the same nodes the class selects;
# crates/core/boss-testing/tests/dev_build_volume_class.rs pins every
# name here to the manifest.
#
# Backlog 46328c3a (design 3c475a19 car 2, 2026-11-13): the class is now
# longhorn-dev-scratch, the same nodes AND a diskSelector naming the
# Longhorn disk tag `scratch`, which w-1's Kingston (disk u-scratch)
# alone carries. Two builder runs were refused on 2026-11-12 at 15:29Z
# because every worker volume shared w-1's 980 PRO default disk with
# every durable replica (229 GiB placeable); the budget now counts only
# disks carrying the tag, so a start is judged against the Kingston's
# room. The old class stays declared for the volumes that still hold it.
WORKER_VOLUME_CLASS = "longhorn-dev-scratch"
WORKER_NODE_TAG = "dev-build"
WORKER_DISK_TAG = "scratch"
CHECKOUT_RENEWAL_DOOR = "/work/tools/dev-control/dev-build renew-checkout"
# Backlog a386866e (2026-10-19): six is a ceiling, not the budget. The
# space is: node-disk-usage w-1 (ca3c5881) read 928.9 GiB capacity and
# 603.8 GiB available, and Longhorn refuses a replica that would take a
# disk under its minimal-available floor (25%), so 371.6 GiB was
# placeable, three volumes, and a fourth start would have been refused
# by Longhorn naming its floor. The budget reads Longhorn's own disks,
# its floor and its scheduling ledger's over-provisioning percentage
# before each start (aa9a84c7). The read is `list` on its Nodes and `get`
# on those two named settings, granted by dev-session-storage-read in
# infra/cluster/manifests/boss-dev-access.yaml, and nothing else there.
LONGHORN_NAMESPACE = "longhorn-system"
LONGHORN_FLOOR_SETTING = "storage-minimal-available-percentage"
LONGHORN_OVERPROVISION_SETTING = "storage-over-provisioning-percentage"
# Read with each refusal: what a pod is waiting on is in events, never in
# its status (a pod whose volume cannot attach reads PodInitializing).
UNPLACEABLE_STORAGE = "not ready for workloads"
# Design 4e79c324 D6 (backlog d26832f7, 2026-10-29): six of the twenty
# failure records in the controller store were ONE read, `get pods`,
# answering `Error from server (Timeout)` while etcd failed /readyz for
# about 4 s at a time, and each such launch gave up, retired its worker
# and stranded its run. A read is idempotent, so a read failing this way
# is read again: on the next poll inside a launch's 300 s deadline, and
# up to OBSERVE_TRIES times OBSERVE_PAUSE apart (about 10 s) under
# observe(). A write is never retried on this basis: its outcome is
# unknown, and a second create could be a second worker.
TRANSIENT_READ = re.compile(rb"\((?:Timeout|ServiceUnavailable|InternalError|TooManyRequests)\)|\b50[0234]\b")
OBSERVE_TRIES = 3
OBSERVE_PAUSE = 5
# Design 4e79c324 D5 (backlog d26832f7, 2026-10-29): three of the twenty
# failure records were the bootstrap's own fetch answering `upload-pack:
# not our ref <sha>`. Run c350a5df's head 27266ec5e existed only in a
# local worktree, and learning that cost a 100Gi volume, the 300 s launch
# deadline and then the run. So admission asks the forge that question
# first, the way the bootstrap asks it: the config's forge_url, the same
# Secret (forge-read; this container mounts it here through boss-dev.yaml's
# forge-token volume, the bootstrap at /bootstrap-forge), the same
# credential helper and fetch flags, and the same `want <sha>`. --depth=1
# and --filter=tree:0 shrink only what is packed (one commit object, about
# 90K measured against the live forge), never which want upload-pack takes.
FORGE_READ_TOKEN = Path("/etc/forge/token")
FORGE_ASK_SECONDS = 60
SOURCE_ABSENT = b"not our ref"


@dataclass(frozen=True)
class Session:
    job: str
    job_uid: str
    pod: str
    pod_uid: str
    container_id: str
    source_head: str
    volume_uid: str = ""


def security():
    return {"runAsNonRoot": True, "runAsUser": 65534, "runAsGroup": 1500,
            "allowPrivilegeEscalation": False, "readOnlyRootFilesystem": True,
            "capabilities": {"drop": ["ALL"]}, "seccompProfile": {"type": "RuntimeDefault"}}


def pod_security():
    return {"fsGroup": 1500, "fsGroupChangePolicy": "OnRootMismatch"}


def security_matches(actual, expected):
    """Authority is exact, including nested keys and boolean types."""
    if isinstance(expected, dict):
        return isinstance(actual, dict) and actual.keys() == expected.keys() and all(security_matches(actual[k], v) for k, v in expected.items())
    if isinstance(expected, list):
        return isinstance(actual, list) and len(actual) == len(expected) and all(security_matches(a, e) for a, e in zip(actual, expected))
    return type(actual) is type(expected) and actual == expected


def worker_environment(private=True):
    return [{"name": k, "value": v} for k, v in (
        ("HOME", "/workspace/home"), ("CARGO_HOME", "/workspace/cargo"),
        ("CARGO_TARGET_DIR", "/workspace/target"), ("RUSTUP_HOME", "/usr/local/rustup"),
        ("CARGO_BUILD_JOBS", "4"), ("TMPDIR", "/tmp" if private else "/workspace/tmp"),
        ("PATH", "/workspace/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/bin:/bin"),
        ("BUN_INSTALL_CACHE_DIR", "/workspace/home/bun-cache"),
        ("WT_TARGET_ROOT", "/workspace/cache"), ("WT_SEED", "/workspace/no-seed"))]


# THE WORKER'S /tmp HAS TWO FORMS, AND THE BOOTSTRAP DECIDES WHICH (review
# 7fe93840 on car 909a8593, 2026-11-30). The private form mounts the
# bootstrap's own /workspace/tmp as /tmp, never a volume root (backlog
# a6d995ae; the reason is at the bootstrap in worker_job), so it is safe
# only under a bootstrap that sets that directory's mode: one whose text
# carries this line, as a whole line. Every other admitted bootstrap
# launched the earlier form, an emptyDir at /tmp and a TMPDIR under the
# volume root, and a Job under one is recognised in that form alone. The
# mounts, environment and volumes follow from the text, so neither form can
# be declared under the other's bootstrap; what makes a text trustworthy is
# still its digest in ADMITTED_WORKER_BOOTSTRAPS. Nothing launches the
# earlier form: it may go with the last digest that does not carry the line.
PRIVATE_TMP_MODE = "chmod 00700 /workspace/tmp"


def private_tmp(bootstrap):
    return isinstance(bootstrap, str) and PRIVATE_TMP_MODE in bootstrap.split("\n")


def worker_mounts(private=True):
    return [{"name": "workspace", "mountPath": "/workspace"},
            {"name": "workspace", "mountPath": "/tmp", "subPath": "tmp"} if private
            else {"name": "worker-tmp", "mountPath": "/tmp"}]


def worker_tmp_volumes(private=True):
    return [] if private else [{"name": "worker-tmp", "emptyDir": {"sizeLimit": "2Gi"}}]


def postgres_container(image):
    context = {**security(), "runAsUser": 999}
    return {"name": "postgres", "image": image, "imagePullPolicy": "IfNotPresent",
            "securityContext": context,
            "args": ["-c", "fsync=off", "-c", "synchronous_commit=off", "-c", "full_page_writes=off"],
            "env": [{"name": k, "value": v} for k, v in (
                ("POSTGRES_USER", "boss"), ("POSTGRES_PASSWORD", "boss"),
                ("POSTGRES_DB", "postgres"), ("PGDATA", "/pgdata/data"))],
            "readinessProbe": {"exec": {"command": ["pg_isready", "-U", "boss", "-d", "postgres"]},
                               "initialDelaySeconds": 2, "periodSeconds": 2},
            "resources": {"requests": {"cpu": "500m", "memory": "1Gi", "ephemeral-storage": "4Gi"},
                          "limits": {"cpu": "2", "memory": "4Gi", "ephemeral-storage": "12Gi"}},
            "volumeMounts": [{"name": "pgdata", "mountPath": "/pgdata"},
                             {"name": "pg-run", "mountPath": "/var/run/postgresql"},
                             {"name": "pg-shm", "mountPath": "/dev/shm"},
                             {"name": "pg-tmp", "mountPath": "/tmp"}]}


def postgres_volumes():
    return [{"name": "pgdata", "emptyDir": {"sizeLimit": "10Gi"}},
            {"name": "pg-run", "emptyDir": {"medium": "Memory", "sizeLimit": "16Mi"}},
            {"name": "pg-shm", "emptyDir": {"medium": "Memory", "sizeLimit": "1Gi"}},
            {"name": "pg-tmp", "emptyDir": {"sizeLimit": "1Gi"}}]


def declared_matches(actual, expected):
    """Compare owned fields while allowing API-added default fields."""
    if isinstance(expected, bool):
        return actual is expected
    if isinstance(expected, dict):
        return isinstance(actual, dict) and all(k in actual and declared_matches(actual[k], v) for k, v in expected.items())
    if isinstance(expected, list):
        return isinstance(actual, list) and len(actual) == len(expected) and all(declared_matches(a, e) for a, e in zip(actual, expected))
    return actual == expected


# Backlog 07df587a (2026-10-22): the bootstrap text is part of the Job's
# shape, so when a controller with a changed bootstrap was published,
# every worker the previous one launched stopped being recognised:
# observe() refused exec ("worker Job differs from recorded controller
# intent") and a-deleted-manifest-leaves-no-object called them undeclared
# until each was stopped. Recognition takes a live bootstrap only by its
# sha256 here, and every other field must still be today's factory's.
# A bootstrap edit ADDS its digest (a test names it) and keeps the one it
# replaces; an earlier digest may go once every worker launched under it
# has gone, which activeDeadlineSeconds plus ttlSecondsAfterFinished
# bound at 25 hours after the last controller that launched one.
ADMITTED_WORKER_BOOTSTRAPS = frozenset({
    "3b1b901a9352a960602e7cbf9d2860f405e205a7ba0f5e049a9c8a26d1033194",
    # Backlog 12369ed7 (2026-10-22): the trunk fetch and the g-s clear.
    "d2291037c05b8824c9434cb5ca9f03899f12245172fa1751e802f0cd6401c067",
    # Backlog a6d995ae (2026-11-10): the worker's /tmp made private, 00700.
    "26dbace7cb909619c381d25e65e0e6e3dd4af6b4847b712323811aa11d272588",
    # Backlog db949aee (2026-12-31): a start over a seed's files.
    "322047f2f15d3ddbd8abcf87678a306f6b68ed850be5d284de2ef81045708484",
})


# Backlog 9dda3cad (2026-12-31): a worker's CPU and memory request is part
# of the Job's shape too, so a car that changes it must leave the workers
# already running recognised. Each request a controller has launched with
# is listed, today's among them, so the car that changes it back needs no
# edit here. Only the worker container's request may be an earlier one. An
# entry may go once every worker launched under it has gone (25 hours, as
# above).
ADMITTED_WORKER_REQUESTS = (
    {"cpu": "2", "memory": "4Gi"},
    # The one-day trial of a fifth place on w-1: 2 vCPU and 4Gi with the
    # test database's 500m and 1Gi.
    {"cpu": "1500m", "memory": "3Gi"},
)


def admitted_requests(pod):
    """The worker container's request when a controller launched with it, or None."""
    held = pod["containers"][0]["resources"].get("requests")
    return held if held in ADMITTED_WORKER_REQUESTS else None


# Backlog 5608c1a2 (2026-11-08): a run's building claim draws host:<node>
# vCPU from its protocol owner's floating share, and its worker is
# REQUIRED onto that node, so the box the record charged is the box the
# Pod runs on. The estate node id is the Kubernetes node name.
NODE_LABEL = "kubernetes.io/hostname"
NODE_NAME = re.compile(r"[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?")
HOST_POOL_PREFIX = "host:"


def job_node(pod):
    """The node a worker's Pod spec is required onto by its run's claim, or None."""
    terms = pod["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"]
    pinned = [e.get("values") for t in terms for e in t.get("matchExpressions", [])
              if e.get("key") == NODE_LABEL and e.get("operator") != "NotIn"]
    return pinned[0][0] if len(pinned) == 1 and isinstance(pinned[0], list) and len(pinned[0]) == 1 else None


def job_off(pod):
    """The hosts a worker's Pod spec is kept off (`check_hosts`), or none."""
    terms = pod["affinity"]["nodeAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"]["nodeSelectorTerms"]
    return tuple(node for t in terms for e in t.get("matchExpressions", [])
                 if e.get("key") == NODE_LABEL and e.get("operator") == "NotIn" for node in e.get("values") or [])


def claimed_node(run):
    """The node a run's building claim drew its vCPU from, or None when it drew none.

    The claim's bill names the host and its allocations charge the host
    pool; both must say the same node, or no node is named."""
    run = run.get("data", run) if isinstance(run, dict) else {}
    for step in run.get("steps", []):
        if step.get("spec_slug") != "building":
            continue
        claim = (step.get("metadata") or {}).get("resource_claim") or {}
        pools = [a.get("pool", "") for a in claim.get("allocations", []) if isinstance(a, dict)]
        nodes = [p[len(HOST_POOL_PREFIX):] for p in pools if isinstance(p, str) and p.startswith(HOST_POOL_PREFIX)]
        named = ((claim.get("bill") or {}).get("host") or {}).get("node")
        if not nodes and named is None:
            return None
        if len(nodes) != 1 or named != nodes[0] or not NODE_NAME.fullmatch(nodes[0]):
            raise ValueError("the run's building claim names its host ambiguously (%r, bill %r); no worker placed" % (nodes, named))
        return nodes[0]
    return None


def pod_node(pod):
    """The node a worker's Pod runs on, as the scheduler bound it, or None while it is unbound."""
    return ((pod or {}).get("spec") or {}).get("nodeName") or None


def judge_placement(run, name, node, pod):
    """THE BINDING IS JUDGED AGAINST THE CLAIM (review 593436d2 R1 on backlog 5608c1a2).

    `node` is the host the run's building claim bills (`claimed_node`), read
    before the worker was asked for; `pod` is the worker's Pod as observed.
    A worker admitted before its claim — a launch's worker precedes the
    harness's `--started`, and a run returned to waiting is admitted again —
    carries no pin, so the box the Pod runs on is compared to the box the
    record charged, and a disagreement is a refusal rather than a binding:
    the record would otherwise charge host:w-1 for work on another node. A
    claim drawing no host judges nothing. Returns the judged node, or None.
    """
    if node is None:
        return None
    placed = pod_node(pod)
    if placed is None:
        raise ValueError("run %s's building claim bills host:%s, and the node its worker %s runs on could not be read from the Pod; "
                         "the binding is not judged, so nothing is acknowledged; `dev-build stop-run %s` retires the worker"
                         % (run, node, name, run))
    if placed != node:
        raise ValueError("run %s's building claim bills host:%s and its worker %s runs on %s: the record and the box disagree, "
                         "so the worker is not bound to this claim; `dev-build stop-run %s` retires it, and the next --started "
                         "places a new worker on the node the claim names" % (run, node, name, placed, run))
    return placed


def run_claimed_node(run, read=None):
    """`claimed_node` of the run as the system of record holds it, read through the door."""
    result = (read or door_read)("/api/jobs/" + run)
    if result.returncode:
        raise RuntimeError("the run's claim could not be read through the door (boss-api GET /api/jobs/%s exit %d: %s); nothing created"
                           % (run, result.returncode, (result.stderr or b"").decode("utf-8", "replace").strip()[-2000:]))
    try:
        answer = json.loads(result.stdout)
    except ValueError:
        raise RuntimeError("the run's claim could not be read: the door's answer is not JSON; nothing created") from None
    return claimed_node(answer)


# NO WORKER JOINS A CHECK'S HOST BESIDE A POD NO CLAIM ACCOUNTS FOR (item
# 0ce148fc, reviews e6938d44 F3 and 4627c18d F4). The rows seat the check
# lane's one pod on a build host beside three gates and two worker claims,
# and that is all the host holds. A claim is given back when its step ends
# and its Pod can outlive it (145 of 159 went inside 67 s), while the claim
# door grants the same room again. A third worker there is 33.91 of w-1's
# 31.95 vCPU and 66.40 of its 62.22 GiB with everything else the rows let
# on, so the third gate takes the check's room.
#
# HERE, AND NOT IN A CLIENT. Until 2026-12-25 the `boss` CLI asked this
# before it called `ensure-run`, so a CLI built before that asked nothing.
# Every client, whatever its age, execs the ONE published generation of
# this file (control-tools.py), so what is refused here is refused to all.
#
# A GENERATION WITHOUT THIS IS HELD FROM THE OTHER SIDE. The receipt of a
# worker admitted here carries BESIDE_A_CHECK, every client copies the
# receipt whole onto its run, and `boss check` creates no check while the
# newest worker on the record has none (check_host.rs). So the lane opens by
# itself after the first worker this generation admits, and nobody has to
# order the two. It is recorded beside the worker, never said of an older
# generation's: a client refuses a second receipt that is not the first.
#
# TWO READS DO NOT ORDER TWO CREATES (review 33e54743 F6). `judge_room` and
# `boss check` each read and then create, so both can pass before either Job
# exists. What closes that is not a third read here:
#   - A worker under NO claim is never let on the lane's host, check or no
#     check (`check_hosts`), so there is nothing to order. All of the 78
#     newest workers on 2026-12-25 had a claim, so this costs almost nobody.
#   - A CLAIMED worker is announced by its claim, which stood before this
#     controller was asked. `boss check` makes its Job and THEN reads the
#     claims again, and withdraws that Job if the host no longer holds only
#     what they account for (check_host.rs, `launched`). So a worker whose
#     read here came before the check's Job is seen by the check, and one
#     whose read came after sees the check.
# Neither side holds a lock, so neither can leave one behind.
CHECK_STATION = "checks"
CHECK_JOBS = "app=check-lane"
WORKER_PODS = "boss.dev/purpose=isolated-build"
BESIDE_A_CHECK = "claimed-workers-only"
# A hand-off's Pod is gone inside the bound; one that stays is a refusal.
ROOM_BOUND_SECONDS = 90
ROOM_POLL_SECONDS = 10


class RoomHeld(RuntimeError):
    """Worker Pods, OBSERVED, stand beside a check under no standing claim.

    The one outcome here that waiting mends, so the one that is waited on
    and the one called capacity (review 4627c18d F5). A read that failed, was
    refused or did not answer whole is any other error, raised at once.
    """


def may_stand_on(spec, node):
    """Whether a Pod of `spec` holds, or may yet take, room on `node`.

    Bound, it is where it is bound. Not yet bound, it is elsewhere only when
    every alternative it requires names hosts and none of them is `node`, or
    keeps it off `node`.
    """
    if spec.get("nodeName"):
        return spec["nodeName"] == node
    required = ((spec.get("affinity") or {}).get("nodeAffinity") or {}).get("requiredDuringSchedulingIgnoredDuringExecution") or {}
    terms = required.get("nodeSelectorTerms") or []
    elsewhere = lambda term: any(e.get("key") == NODE_LABEL and (node in (e.get("values") or [])) == (e["operator"] == "NotIn")
                                 for e in term.get("matchExpressions") or [] if e.get("operator") in ("In", "NotIn"))
    return not (terms and all(elsewhere(term) for term in terms))


def job_ended(job):
    """A Job with a terminal condition and no Pod left, active or terminating."""
    status = job.get("status") or {}
    return not status.get("active") and not status.get("terminating") and any(
        c.get("type") in ("Complete", "Failed") and c.get("status") == "True" for c in status.get("conditions") or [])


def listed(answer, what):
    items = answer.get("items") if isinstance(answer, dict) else None
    if not isinstance(items, list):
        raise RuntimeError("%s did not list, so what stands beside a check is unread; nothing created" % what)
    return items


def check_hosts(door):
    """The hosts the active `checks` row seats the lane on: where no worker without a claim may stand.

    `boss check` starts nothing until that row has stood ten minutes
    (SETTLE, check_host.rs), and then counts every worker Pod there. So a
    worker made off the row before it is seen, not missed.
    """
    path = "/api/stations/%s/versions" % CHECK_STATION
    result = door(path)
    if result.returncode:
        raise RuntimeError("the check lane's host could not be read through the door (boss-api GET %s exit %d: %s); nothing created"
                           % (path, result.returncode, (result.stderr or b"").decode("utf-8", "replace").strip()[-2000:]))
    try:
        rows = json.loads(result.stdout)
    except ValueError:
        raise RuntimeError("the check lane's host could not be read: the door's answer is not JSON; nothing created") from None
    rows = rows.get("data") if isinstance(rows, dict) else rows
    active = [row for row in rows if isinstance(row, dict) and row.get("status") == "active"] if isinstance(rows, list) else []
    if len(active) != 1:
        raise RuntimeError("`%s` has no one active row (%d read), so the check lane's host is unread; nothing created" % (CHECK_STATION, len(active)))
    shares = active[0].get("allocation")
    hosts = tuple(sorted(p[len(HOST_POOL_PREFIX):] for p in shares if p.startswith(HOST_POOL_PREFIX))) if isinstance(shares, dict) else None
    if hosts is None or not all(NODE_NAME.fullmatch(host) for host in hosts):
        raise RuntimeError("the active `%s` row's allocation names no readable host (%r); nothing created" % (CHECK_STATION, shares))
    return hosts


def runs_claiming(node, door):
    """The runs whose standing claims draw on `node`, off one whole read of the claim ledger."""
    path = "/api/claims/capacity?station=" + CHECK_STATION
    result = door(path)
    if result.returncode:
        raise RuntimeError("the claim ledger could not be read through the door (boss-api GET %s exit %d: %s); nothing created"
                           % (path, result.returncode, (result.stderr or b"").decode("utf-8", "replace").strip()[-2000:]))
    try:
        ledger = json.loads(result.stdout)
        claims = ledger["claims"]
        whole = (ledger["basis"] == "current-reservation-ledger" and ledger["complete"] is True
                 and ledger["station"] == CHECK_STATION and ledger["total_claims"] == len(claims))
        runs = {c.get("run") for c in claims if any(a["pool"] == HOST_POOL_PREFIX + node for a in c["claim"]["allocations"])}
    except (ValueError, KeyError, TypeError, AttributeError) as error:
        raise RuntimeError("the claim ledger could not be read: %s: %s; nothing created" % (type(error).__name__, error)) from None
    # A claim naming no run accounts for no Pod: its worker reads unclaimed.
    runs.discard(None)
    if not whole or not all(isinstance(run, str) and canonical_run(run) for run in runs):
        raise RuntimeError("the claim ledger did not answer whole for `%s`; nothing created" % CHECK_STATION)
    return runs


def judge_room(run, node, root, read, door):
    """Raise unless a worker of `run` may be created on `node` now.

    THE LEDGER IS READ BEFORE THE PODS. Every Pod seen after it is the worker
    of a claim that stood at that read, and so is the one about to be made:
    together they are no more than the claim door had granted at one instant.
    """
    checks = [job["spec"]["template"]["spec"] for job in listed(read(["get", "jobs", "-l", CHECK_JOBS]), "the check-lane Jobs")
              if not job_ended(job)]
    if not checks:
        return
    if node is None:
        raise RuntimeError("a check runs, and this worker names no one host by a claim, so it could stand beside the check "
                           "with no claim to account for it; nothing created: claim the run's step first, or ask when the check has ended")
    if not any(may_stand_on(spec, node) for spec in checks):
        return
    claiming = runs_claiming(node, door)
    if run not in claiming:
        raise RuntimeError("run %s holds no claim on host:%s in the claim ledger, and a check runs there; nothing created" % (run, node))
    sessions = {held_session(root, claimed) for claimed in claiming}
    left = [pod for pod in listed(read(["get", "pods", "-l", WORKER_PODS]), "the worker Pods")
            if (pod.get("status") or {}).get("phase") not in ("Succeeded", "Failed") and may_stand_on(pod.get("spec") or {}, node)
            and ((pod.get("metadata") or {}).get("labels") or {}).get("boss.dev/session") not in sessions - {None}]
    if left:
        raise RoomHeld("worker Pod(s) %s stand on %s beside a running check under no claim that stands there"
                       % (", ".join(sorted((pod.get("metadata") or {}).get("name") or "(unnamed)" for pod in left)), node))


def held_session(root, run):
    """The worker session this store records `run` as holding, or None."""
    record = run_worker_path(root, run)
    if record.exists():
        return load_record(record).get("session")
    chain = run_worker_chain(root, run)
    return chain[-1].get("session") if chain else None


def room_beside_a_check(run, node, root):
    """Wait, no longer than the bound, while `judge_room` OBSERVES a Pod in the way."""
    stem = root / "worker-room-observation" if run is None else run_worker_path(root, run, "room")
    def read(argv):
        try:
            return kube_json(argv, record=lambda receipt: save_record(
                stem.with_name(stem.name + "-" + uuid.uuid4().hex + ".json"), receipt))
        except (ReadFailed, subprocess.TimeoutExpired) as error:
            said = (error.stderr or b"").decode("utf-8", "replace").strip()[-2000:] if isinstance(error, ReadFailed) else str(error)
            raise RuntimeError("what stands beside a check could not be read (kubectl %s: %s); nothing created" % (" ".join(argv), said)) from error
    began = time.monotonic()
    while True:
        try:
            return judge_room(run, node, root, read, door_read)
        except RoomHeld as held:
            if time.monotonic() - began >= ROOM_BOUND_SECONDS:
                raise RoomHeld("worker unavailable after %d seconds (capacity: retry once %s has room): %s; nothing created, and "
                               "the same run may ask again" % (ROOM_BOUND_SECONDS, node, held)) from None
            print("dev-build: %s; asking again" % held, file=sys.stderr)
        time.sleep(ROOM_POLL_SECONDS)


def launch_beside_checks(head, config, root, local_root, run=None, node=None, **launching):
    """The one way a verb allocates a worker: judged first, then launched, then marked as judged."""
    off = check_hosts(door_read) if node is None else ()
    room_beside_a_check(run, node, root)
    seed, cold = chosen_seed(root, config)
    try:
        launched = launch(head, config, root, local_root, retire=lifecycle_retire(root), node=node, off=off, seed=seed, **launching)
    except (RuntimeError, OSError, subprocess.TimeoutExpired) as error:
        # A full host, and a refusal before anything was made, say nothing
        # of the seed; anything else may.
        if seed is not None and not any(said in str(error) for said in ("capacity:", "nothing created")):
            with contextlib.suppress(FileExistsError):
                save_record(dev_seed_module().failed_start(root, seed), {"seed": seed, "error": str(error), "at": utc_now()})
        raise
    start = observed_start(launched, root, kube) if cold is None else "cold: " + cold
    save_record(root / (launched + ".start.json"), {"start": start})
    print("dev-build: %s starts %s" % (launched, start), file=sys.stderr)
    if run is not None:
        save_record(root / (launching["name"] + ".beside-a-check.json"), {"beside_a_check": BESIDE_A_CHECK})
    return launched


def chosen_seed(root, config):
    """The seed a new worker's volume is cloned from, or why it starts cold (db949aee).

    A seed only saves time, so whatever keeps one from being read makes a
    cold start that says so, never a refused one."""
    module = dev_seed_module()
    try:
        return module.warmest(sys.modules[__name__], worker_api_defaults(), root, config["worker_image"], kube)
    except (RuntimeError, OSError, ValueError, KeyError, TypeError, subprocess.TimeoutExpired) as error:
        return None, "the seeds could not be read (%s)" % str(error)[:200]


def observed_start(session, root, transport):
    """How a worker given a seed began, in its own bootstrap's last line."""
    try:
        log = transport(["logs", "job/" + session, "-c", "published-bootstrap", "--tail=1", "--limit-bytes=4096"])
    except subprocess.TimeoutExpired:
        return "from a seed, its own word unread"
    said = re.fullmatch(r"start: (cold|warm from [0-9a-f]{40})", log.stdout.decode("utf-8", "replace").strip()) if log.returncode == 0 else None
    if said is None:
        return "from a seed, its own word unread"
    return said[1] if said[1] != "cold" else "cold: the clone held no finished seed"


def judged_beside_a_check(root, session):
    """What a run's receipt says of its worker: how it was admitted, and how it started.

    Nothing for a worker an earlier controller launched."""
    marks = {}
    for path in (root / (session + ".beside-a-check.json"), root / (session + ".start.json")):
        if path.exists():
            marks.update(load_record(path))
    return marks


def worker_job(name, head, image, forge_url, postgres_image=None, admitted_bootstrap=None, node=None, off=(), requests=None):
    if node is not None and not (isinstance(node, str) and NODE_NAME.fullmatch(node)):
        raise ValueError("worker node must be a node name")
    if not all(isinstance(host, str) and NODE_NAME.fullmatch(host) for host in off) or (off and node is not None):
        raise ValueError("a worker is kept off named hosts, and only when no claim places it")
    if not re.fullmatch(r"dev-build-[0-9a-f]{16}", name):
        raise ValueError("invalid controller-owned worker name")
    if not re.fullmatch(r"[0-9a-f]{40}", head):
        raise ValueError("source must be an exact commit")
    if not re.fullmatch(r"[A-Za-z0-9.:/_-]+@sha256:[0-9a-f]{64}", image):
        raise ValueError("worker image must be pinned by published digest")
    if postgres_image is None:
        postgres_image = image
    if not re.fullmatch(r"[A-Za-z0-9.:/_-]+@sha256:[0-9a-f]{64}", postgres_image):
        raise ValueError("worker database image must be pinned by published digest")
    url = urlsplit(forge_url)
    if url.scheme not in ("http", "https") or not url.hostname or url.username or url.password or url.query or url.fragment or any(p in (".", "..") for p in url.path.split("/")) or "%" in url.path:
        raise ValueError("forge source must be an uncredentialed fixed URL")
    # No checkout hooks, global config, credential config or executable
    # artifacts survive the fixed bootstrap. Its mount is init-only.
    #
    # Two things make the worker's clone the shape the gate's clone has,
    # because the pre-flight run here is judged by the same lints and pins
    # (backlog 12369ed7, 2026-10-22: `infra/gate.sh --lint` in a worker
    # could never be green on any branch):
    #   - THE TRUNK. A gate clones the forge, so its `origin/main` is the
    #     forge's main; this clone fetched one exact commit and carried no
    #     trunk ref at all, so five baseline lints answered "no trunk ref
    #     found" and a pin that runs one of them failed. The forge's main is
    #     fetched into `refs/remotes/origin/main` — the name the lints try
    #     (infra/lint/lib/trunk-ref.sh) — AFTER the admitted commit is
    #     checked, so FETCH_HEAD still vouches for exactly that commit.
    #   - NO SETGID. The pod's fsGroup makes the volume root setgid, and a
    #     directory made under a setgid directory inherits it, so every
    #     scratch directory a test made under TMPDIR was 02755 where the
    #     gate's is 0755 (converge_hold_sh, registry_token_deposit_sh,
    #     secret_header_sh compare the mode they set). The bit buys nothing
    #     here: runAsGroup is already the fsGroup, so a new file's group is
    #     1500 either way. It is cleared on the directories this bootstrap
    #     makes, before anything is made inside them.
    #   - A /tmp WITH NO VOLUME ROOT ABOVE IT (backlog a6d995ae,
    #     2026-11-10). Every volume root here is the kubelet's: root-owned,
    #     made group-writable and setgid by fsGroup, never sticky — a live
    #     worker read /workspace 2775 and its emptyDir /tmp 2777 — and no
    #     uid this Pod runs as may chmod one. The diagnostic journal
    #     refuses exactly such an ancestor (boss-cli
    #     train/diagnostic_journal.rs, private_directory: another account
    #     could replace it), so with TMPDIR at /workspace/tmp, 37 boss-cli
    #     train tests failed in every worker (run 902c2d55) while the gate,
    #     whose /tmp is the image's 1777, was green. The worker mounts
    #     /workspace/tmp, which this bootstrap makes and owns, as /tmp
    #     (subPath) and TMPDIR names it, so /tmp's only ancestor is the
    #     image's /. Its mode is set here rather than left to the runtime's
    #     umask; five digits, because GNU chmod keeps a directory's setgid
    #     under four. The consist worker made the same move for the same
    #     reason (infra/consist-worker/private-tmp.sh).
    #   - A VOLUME THAT MAY HOLD A SEED (backlog db949aee). Its cargo and
    #     target directories are kept, and its source files but not its
    #     .git: main's build scripts could write that one, and this step
    #     holds the forge token, so no setting in it is read here. Git then
    #     compares each file with the commit and writes only those that
    #     differ. A file it leaves alone keeps its time, and cargo compiles
    #     again only what is newer than its output (measured 2026-12-31: 25
    #     of 5933 files written, 273 of 284 crates kept). On an empty
    #     volume the same lines write every file.
    bootstrap = r'''set -euo pipefail
export HOME=/workspace/bootstrap GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
for kept in /workspace/cargo /workspace/target /workspace/source; do test ! -L "$kept"; done
rm -rf /workspace/bootstrap /workspace/home /workspace/cache /workspace/tmp /workspace/bin /workspace/source/.git
mkdir -p /workspace/bootstrap /workspace/home /workspace/cargo /workspace/target /workspace/cache /workspace/tmp /workspace/bin /workspace/source
chmod g-s /workspace/bootstrap /workspace/home /workspace/cargo /workspace/target /workspace/cache /workspace/tmp /workspace/bin /workspace/source
chmod 00700 /workspace/tmp
git -c core.hooksPath=/dev/null init -q /workspace/source
cd /workspace/source
forge_fetch() { git -c http.followRedirects=false -c core.hooksPath=/dev/null -c credential.helper= -c 'credential.helper=!f() { printf "username=x-access-token\npassword="; cat /bootstrap-forge/token; printf "\n"; }; f' fetch --no-tags -- "$forge" "$@"; }
forge=$2
forge_fetch "$1"
test "$(git rev-parse FETCH_HEAD)" = "$1"
forge_fetch +refs/heads/main:refs/remotes/origin/main
git rev-parse --verify --quiet refs/remotes/origin/main >/dev/null
git config --local core.hooksPath /dev/null
git read-tree "$1"
git update-index -q --refresh >/dev/null || true
git update-ref --no-deref HEAD "$1"
git reset -q --hard
git clean -ffdxq
git config --local --unset-all credential.helper || test "$?" = 5
test "$(git rev-parse HEAD)" = "$1"
ln -s /workspace/source/infra/dev/wt-cargo /workspace/bin/wt-cargo
ln -s /workspace/source/infra/dev/wt-web /workspace/bin/wt-web
if [ -f /workspace/target/.seed-head ]; then echo "start: warm from $(cat /workspace/target/.seed-head)"; else echo "start: cold"; fi
'''

    # A live Job's own bootstrap, recognised only when admitted (07df587a).
    if admitted_bootstrap is not None:
        if not isinstance(admitted_bootstrap, str) or hashlib.sha256(admitted_bootstrap.encode()).hexdigest() not in ADMITTED_WORKER_BOOTSTRAPS:
            raise ValueError("worker bootstrap is not one this controller admits")
        bootstrap = admitted_bootstrap
    private = private_tmp(bootstrap)
    worker = {"name": "worker", "image": image, "imagePullPolicy": "IfNotPresent",
              "command": ["/bin/sleep", "infinity"], "workingDir": "/workspace/source",
              "securityContext": security(),
              "env": worker_environment(private),
              "resources": {"requests": {"cpu": "1500m", "memory": "3Gi"},
                            "limits": {"cpu": "4", "memory": "16Gi"}},
              "volumeMounts": worker_mounts(private)}
    # A live Job's own request, recognised only when admitted (9dda3cad).
    if requests is not None:
        if requests not in ADMITTED_WORKER_REQUESTS:
            raise ValueError("worker request is not one this controller admits")
        worker["resources"]["requests"] = dict(requests)
    init = {"name": "published-bootstrap", "image": image, "imagePullPolicy": "IfNotPresent",
            "command": ["/bin/bash", "-c", bootstrap, "bootstrap", head, forge_url],
            "securityContext": security(),
            "env": [{"name": "TMPDIR", "value": "/workspace/tmp"}],
            "volumeMounts": [{"name": "workspace", "mountPath": "/workspace"},
                             {"name": "forge-read", "mountPath": "/bootstrap-forge", "readOnly": True}]}
    labels = {"app.kubernetes.io/part-of": "boss", "boss.dev/purpose": "isolated-build",
              "boss.dev/session": name}
    pod = {"automountServiceAccountToken": False, "enableServiceLinks": False,
           "hostNetwork": False, "hostPID": False, "hostIPC": False,
           "shareProcessNamespace": False, "restartPolicy": "Never",
           "affinity": {"nodeAffinity": {
               "requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [
                   {"matchExpressions": [{"key": "node-role.kubernetes.io/control-plane", "operator": "DoesNotExist"}]
                    + ([{"key": NODE_LABEL, "operator": "In", "values": [node]}] if node else [])
                    + ([{"key": NODE_LABEL, "operator": "NotIn", "values": list(off)}] if off else [])}]},
               "preferredDuringSchedulingIgnoredDuringExecution": [{"weight": 100, "preference": {
                   "matchExpressions": [{"key": "boss.dev/purpose", "operator": "In", "values": ["build"]}]}}]}},
           "securityContext": pod_security(),
           "containers": [worker, postgres_container(postgres_image)], "initContainers": [init],
           "volumes": [{"name": "workspace", "persistentVolumeClaim": {"claimName": name}},
                       {"name": "forge-read", "secret": {"secretName": "forge-read", "defaultMode": 0o440}},
                       *postgres_volumes(), *worker_tmp_volumes(private)],
           "imagePullSecrets": [{"name": "forgejo-registry"}]}
    return {"apiVersion": "batch/v1", "kind": "Job",
            "metadata": {"name": name, "namespace": "boss-dev", "labels": labels},
            "spec": {"backoffLimit": 0, "activeDeadlineSeconds": 86400,
                     "ttlSecondsAfterFinished": 3600,
                     "template": {"metadata": {"labels": labels}, "spec": pod}}}


def observed_pod_spec(spec):
    # The API omits these non-pointer false booleans (first native
    # worker, 2026-10-14). Normalize only their documented false defaults;
    # token mounting and process sharing still need explicit refusal.
    # https://kubernetes.io/docs/reference/kubernetes-api/core/pod-v1/
    return {**spec, **{field: spec.get(field, False)
                      for field in ("hostNetwork", "hostPID", "hostIPC")}}


def worker_api_defaults():
    path = Path(__file__).resolve().parent.parent / "consist-worker/declaration.py"
    loader = importlib.util.spec_from_file_location("worker_api_defaults", path)
    defaults = importlib.util.module_from_spec(loader)
    loader.loader.exec_module(defaults)
    return defaults


def native_job_matches(job, expected=None):
    """Conserve the owning Job shape after the shared bounded API defaults."""
    try:
        defaults = worker_api_defaults()
        pod = job["spec"]["template"]["spec"]
        init = pod["initContainers"][0]["command"]
        factory = worker_job(job["metadata"]["name"], init[4], pod["containers"][0]["image"], init[5], pod["containers"][1]["image"], init[2],
                             node=job_node(pod), off=job_off(pod), requests=admitted_requests(pod))
        if expected is not None and not native_job_matches(expected):
            return False
        actual = defaults.normalized(job)
        if actual is None or worker_error(job):
            return False
        if not defaults.remove_default(actual["spec"]["template"]["spec"]["initContainers"][0], "resources", {}):
            return False
        probe = actual["spec"]["template"]["spec"]["containers"][1]["readinessProbe"]
        for key, value in {"failureThreshold": 3, "successThreshold": 1, "timeoutSeconds": 1}.items():
            if not defaults.remove_default(probe, key, value):
                return False
        return defaults.matches(factory if expected is None else expected, actual, {})
    except (OSError, KeyError, TypeError, IndexError, ValueError, AttributeError):
        return False


def worker_error(job):
    try:
        if job.get("metadata", {}).get("deletionTimestamp") is not None:
            return "worker Job is retiring"
        pod = observed_pod_spec(job["spec"]["template"]["spec"])
        if any(pod.get(k) is not False for k in ("automountServiceAccountToken", "hostNetwork", "hostPID", "hostIPC", "shareProcessNamespace")):
            return "worker carries host or token authority"
        if pod.get("enableServiceLinks") is not False or pod.get("restartPolicy") != "Never":
            return "worker lifecycle or inherited environment changed"
        if len(pod["containers"]) != 2 or len(pod["initContainers"]) != 1:
            return "unexpected container"
        # API defaults may extend other fields; security authority must be
        # exactly the factory's, including the credential-bearing bootstrap.
        if not security_matches(pod.get("securityContext"), pod_security()):
            return "worker Pod security context changed"
        for container in pod["containers"] + pod["initContainers"]:
            context = postgres_container(container.get("image"))["securityContext"] if container.get("name") == "postgres" else security()
            if not security_matches(container.get("securityContext"), context):
                return "container security context changed"
            if any(container.get(k) for k in ("envFrom", "lifecycle", "volumeDevices", "ports")):
                return "container carries an undeclared authority or startup hook"
        worker = pod["containers"][0]
        if worker["name"] != "worker" or worker["securityContext"] != security():
            return "worker security context changed"
        if worker.get("command") != ["/bin/sleep", "infinity"] or worker.get("args") or worker.get("workingDir") != "/workspace/source":
            return "worker startup changed"
        command = pod["initContainers"][0].get("command", [])
        if len(command) != 6:
            return "bootstrap is not the fixed init"
        private = private_tmp(command[2])
        if worker["volumeMounts"] != worker_mounts(private):
            return "worker mount crosses control boundary"
        if worker["env"] != worker_environment(private):
            return "worker inherits undeclared environment"
        if any("valueFrom" in e for e in worker["env"]) or worker.get("envFrom"):
            return "worker environment reads another resource"
        volumes = pod["volumes"]
        if len(volumes) != 6 + len(worker_tmp_volumes(private)) or volumes[0] != {"name": "workspace", "persistentVolumeClaim": {"claimName": job["metadata"]["name"]}}:
            return "worker storage is not private"
        if volumes[1] != {"name": "forge-read", "secret": {"secretName": "forge-read", "defaultMode": 0o440}}:
            return "bootstrap credential changed"
        if volumes[2:] != postgres_volumes() + worker_tmp_volumes(private):
            return "test database mounts changed"
        postgres = pod["containers"][1]
        if postgres.get("command"):
            return "test database startup changed"
        if not declared_matches(postgres, postgres_container(postgres["image"])):
            return "test database carries unexpected authority"
        init = pod["initContainers"][0]
        expected = worker_job(job["metadata"]["name"], command[4], worker["image"], command[5], postgres["image"], command[2])
        expected_init = expected["spec"]["template"]["spec"]["initContainers"][0]
        if not declared_matches(init, expected_init) or init.get("envFrom") or init.get("args"):
            return "bootstrap code, mounts or authority changed"
        return None
    except (KeyError, TypeError, IndexError, ValueError):
        return "incomplete worker manifest"


def session_error(session, pod):
    try:
        if pod.get("metadata", {}).get("deletionTimestamp") is not None:
            return "worker Pod is retiring"
        if pod["metadata"]["name"] != session.pod or pod["metadata"]["uid"] != session.pod_uid:
            return "worker Pod identity changed"
        owners = pod["metadata"].get("ownerReferences", [])
        if not any(o.get("kind") == "Job" and o.get("uid") == session.job_uid for o in owners):
            return "worker Job identity changed"
        error = worker_error({"metadata": {"name": session.job}, "spec": {"template": {"spec": pod["spec"]}}})
        if error:
            return error
        spec = pod["spec"]
        expected = worker_job(session.job, session.source_head, spec["containers"][0]["image"], spec["initContainers"][0]["command"][5], spec["containers"][1]["image"])
        if not declared_matches(pod["metadata"].get("labels"), expected["spec"]["template"]["metadata"]["labels"]):
            return "worker Pod fence or controller labels changed"
        bootstrap = [c for c in pod["status"].get("initContainerStatuses", []) if c["name"] == "published-bootstrap"]
        if len(bootstrap) != 1 or bootstrap[0].get("restartCount") != 0 or bootstrap[0].get("state", {}).get("terminated", {}).get("exitCode") != 0:
            return "credential-bearing bootstrap completion is not observed"
        states = [c for c in pod["status"]["containerStatuses"] if c["name"] == "worker"]
        if len(states) != 1 or states[0].get("restartCount") != 0 or states[0].get("containerID") != session.container_id:
            return "worker container incarnation changed"
        if pod["status"]["phase"] != "Running" or not states[0].get("ready") or "running" not in states[0].get("state", {}):
            return "worker is not running and ready"
        databases = [c for c in pod["status"]["containerStatuses"] if c["name"] == "postgres"]
        if len(databases) != 1 or databases[0].get("restartCount") != 0 or not databases[0].get("ready") or "running" not in databases[0].get("state", {}):
            return "private test database is not running and ready"
        return None
    except (KeyError, TypeError, IndexError):
        return "incomplete worker observation"


def worker_exec(session, argv, stdin, transport):
    if not argv or any(not isinstance(a, str) or "\0" in a for a in argv):
        raise ValueError("worker execution needs an argv")
    if stdin is not None and len(stdin) > 16 * 1024 * 1024:
        raise ValueError("worker stdin exceeds 16 MiB; nothing executed")
    # No shell, host executable, context, namespace or container flag
    # comes from the candidate. Only the worker's argv follows --.
    return transport(["exec", "-i", session.pod, "-c", "worker", "--", *argv], stdin)


def worker_input(verb, forward, stream):
    # Backlog c0a24b52 (2026-10-17 isolation trial): `exec` read the
    # caller's stdin to EOF before it executed anything, so a caller
    # holding stdin open and idle (an agent shell) hung to its own
    # timeout (180 s, 400 s) with no output, while the same command
    # with </dev/null returned in 5-11 s. The worker now gets a closed
    # stdin unless the caller asks with --stdin; `put` is the one verb
    # whose input IS its stdin.
    if verb == "put" or (forward and verb != "get"):
        return stream.read(16 * 1024 * 1024 + 1)
    # Backlog 056fc8b6 (reviewer run 9bead677): closing it silently
    # turned a script piped to `exec <s> -- bash` into a run of NOTHING
    # that exited 0. Input the caller sent is refused, never dropped.
    if verb in ("exec", "exec-auto") and input_waiting(stream):
        syntax = "exec --stdin <session> -- <argv>" if verb == "exec" else "exec-auto --stdin -- <argv>"
        raise ValueError(f"stdin carries input that {verb} would drop. Use {syntax} to forward it. "
                         "The command was refused and nothing executed.")
    return b""


def nested_tree(local, path):
    """The innermost working tree strictly inside `local` that holds `path`.

    Backlog f7b43945 (2026-10-21, reviewer runs b52acf3f and 0e001103):
    a worktree under /work/boss/.claude/worktrees took the checkout's
    binding as its nearest ancestor (7dd185c6) and was mapped beneath
    /workspace/source, but the worker's source is the bound tree's own
    commit, fetched from the forge: another working tree nested in it
    (a worktree's .git file, a clone's .git directory) is never there,
    and env died with exit 125 before cargo started. Lexical, so a path
    that does not exist yet answers None.
    """
    for directory in (path, *path.parents):
        if directory == local or not directory.is_relative_to(local):
            return None
        if os.path.lexists(directory / ".git"):
            return directory
    return None


def input_waiting(stream):
    """Whether the caller's stdin holds input, judged without reading it.

    A non-empty regular file, or a pipe or socket with bytes queued now
    (FIONREAD, which is 0 at EOF for both).
    A terminal, /dev/null and an open pipe nobody has written to answer
    no: the last is the idle agent shell c0a24b52 must not wait on, and a
    writer that has not written YET cannot be told from it, so that one
    still runs with a closed stdin. A stream with no descriptor cannot be
    judged without reading it and answers yes, so it is refused.
    """
    try:
        fd = stream.fileno()
    except (AttributeError, OSError, ValueError):
        return True
    info = os.fstat(fd)
    if stat.S_ISREG(info.st_mode):
        return info.st_size > os.lseek(fd, 0, os.SEEK_CUR)
    if stat.S_ISFIFO(info.st_mode) or stat.S_ISSOCK(info.st_mode):
        # The bytes queued, not POLLIN: a socket whose peer shut down or
        # closed reports POLLIN with nothing to read, and libuv (Node)
        # makes a child's stdio a socketpair, so a caller that sent
        # nothing was refused as carrying input (review 42ea788b).
        return struct.unpack("i", fcntl.ioctl(fd, termios.FIONREAD, b"\0\0\0\0"))[0] > 0
    return False


def bound_argv(binding, cwd, argv):
    local = Path(binding["local_root"])
    current = Path(cwd)
    if not local.is_absolute() or not current.is_absolute() or ".." in current.parts or ".." in local.parts:
        raise ValueError("source binding must use absolute paths without traversal")
    try:
        relative = current.relative_to(local)
    except ValueError:
        raise ValueError("current directory is outside the controller-owned source binding") from None
    if not argv:
        raise ValueError("worker execution needs an argv")
    program = Path(argv[0])
    for path in (current, program):
        tree = nested_tree(local, path) if path.is_absolute() else None
        if tree is not None:
            raise ValueError("%s is inside the working tree %s, nested in %s, the source bound to session %s; "
                             "the worker does not hold it (its source is the bound tree's own commit), so it would "
                             "only fail to find the path; bind that tree's own worker with `dev-build start <a commit "
                             "the forge holds that %s descends from> --local-root %s` and run again; nothing executed"
                             % (path, tree, local, binding.get("session"), tree, tree))
    if program.is_absolute() and program.is_relative_to(local):
        program = Path("/workspace/source") / program.relative_to(local)
    return ["/usr/bin/env", "-C", str(Path("/workspace/source") / relative), str(program), *argv[1:]]


def probe_argv(argv, entries):
    allowed = {"BOSS_JOBS_URL", "BOSS_SOR_PORTS", "BOSS_CAR_CONVERGED_AT", "BOSS_CAR_MERGE_REF"}
    seen = set()
    for entry in entries:
        key, separator, value = entry.partition("=")
        if not separator or key not in allowed or key in seen or "\0" in value or len(value.encode()) > 65536:
            raise ValueError("probe environment contains undeclared or unbounded data")
        if key == "BOSS_JOBS_URL":
            url = urlsplit(value)
            if url.scheme not in ("http", "https") or not url.hostname or url.username or url.password or url.query or url.fragment:
                raise ValueError("probe address contains authentication or undeclared routing data")
        seen.add(key)
    return ["/usr/bin/env", "--", *entries, *argv] if entries else argv


# Backlog bc6afd15 (2026-10-18, run 46a922d6): `exec-auto -- /bin/bash
# infra/gate.sh --lint` refused with exit 2 before judging any check,
# because a-car-stays-under-the-edit-level asked the instance for its
# edit level from a worker that has, by design, no route to it, and read
# HTTP 000. The lint already takes a launcher's answer as
# BOSS_EDIT_LEVEL_ANSWER (backlog 934ccad1), and the controller is this
# worker's launcher: it holds the door, so it reads the level ONCE and
# hands the door's own object in. Only to the two programs that read it
# (the lint itself, and gate.sh in a pre-flight mode, which scopes it to
# its pre-flight): exported to every exec it would reach the suites that
# run this lint against a stub registry, the class gate-run 5d576fba went
# red on. A caller that names its own instance (BOSS_JOBS_URL) is left to
# the lint, as gate.sh's own door leaves such a pre-flight alone. A read
# that fails is a refusal here, naming the door, never a worker run that
# reports 000.
EDIT_LEVEL_LINT = "infra/lint/a-car-stays-under-the-edit-level.sh"
EDIT_LEVEL_PATH = "/api/tenant/edit-level"
# The worker's own copy of the bound tree (its pod's workingDir).
WORKER_SOURCE = Path("/workspace/source")


def reads_the_edit_level(argv, cwd, local_root):
    """Whether argv runs one of the two readers, named under either copy
    of the tree: the bound local root, or the worker's WORKER_SOURCE.

    Backlog 04e7aa39 (review aeb40c35 N1): a pre-flight named by its
    worker path (`/bin/bash /workspace/source/infra/gate.sh --lint`, the
    absolute form tool_plan uses for wt-cargo) is not under the local
    root, so it was handed nothing and the lint answered CANNOT ANSWER."""
    words = argv
    # Review ce39e951 B1: bound_argv emits this prefix, and a hand exec
    # copied from that receipt must resolve the script in the same dir.
    # Do not interpret env assignments or other options as a reader.
    if words and words[0] == "/usr/bin/env":
        words = words[1:]
        if words[:1] == ["-C"]:
            if len(words) < 3:
                return False
            cwd = os.path.normpath(Path(cwd) / words[1])
            words = words[2:]
        if words[:1] == ["--"]:
            words = words[1:]
    words = words[1:] if words and Path(words[0]).name in ("bash", "sh") else words
    if not words:
        return False
    script = Path(os.path.normpath(Path(cwd) / words[0]))
    for tree in (Path(local_root), WORKER_SOURCE):
        if script.is_relative_to(tree):
            relative = script.relative_to(tree).as_posix()
            return relative == EDIT_LEVEL_LINT or (relative == "infra/gate.sh" and bool({"--quick", "--lint"} & set(words[1:])))
    return False


def door_read(api_path, run=subprocess.run):
    generation = Path(__file__).resolve().parents[2]
    # The generation's own door at its own address: BOSS_JOBS_URL is not
    # passed, so the machine token never goes where a caller pointed it.
    env = {k: os.environ[k] for k in ("HOME", "TMPDIR", "BOSS_ACTOR", "BOSS_ACTOR_FILE", "BOSS_AGENT_RUN") if k in os.environ}
    env.update(PATH=os.environ.get("PATH", "/usr/bin:/bin"), BOSS_SOR_WAIT_SECONDS="60")
    return run(["/bin/bash", str(generation / "infra/dev/boss-api"), "GET", api_path], env=env,
               stdin=subprocess.DEVNULL, capture_output=True, timeout=120, check=False)


def edit_level_hand_in(argv, cwd, local_root, entries, read):
    """The worker env entries that hand a pre-flight reader the instance's edit level."""
    if not reads_the_edit_level(argv, cwd, local_root) or any(e.startswith("BOSS_JOBS_URL=") for e in entries):
        return []
    result = read()
    if result.returncode:
        raise RuntimeError("the instance's edit level could not be read through the door (boss-api GET %s exit %d: %s); "
                           "nothing executed — the worker has no route of its own and would only report HTTP 000"
                           % (EDIT_LEVEL_PATH, result.returncode, (result.stderr or b"").decode("utf-8", "replace").strip()[-2000:]))
    try:
        answer = json.loads(result.stdout)
    except ValueError:
        answer = None
    if not isinstance(answer, dict) or "edit_level" not in answer:
        raise RuntimeError("the instance's edit level could not be read: the door answered GET %s with something that is "
                           "not the edit-level object; nothing executed and no level is guessed" % EDIT_LEVEL_PATH)
    return ["BOSS_EDIT_LEVEL_ANSWER=" + json.dumps(answer, separators=(",", ":"), sort_keys=True)]


def source_refusal_recovery():
    # 5af9126c: ensure_run never replaces a retired run's worker.
    # Every source-refusal path must name the same owned-run handoff.
    return ("report this run as refused: `boss step complete <run> --step building --field result=refused`, "
            "then `boss dispatch <run> --report --summary-file <handback>`; dispatch a fresh run for the published head — "
            "a retired run gets no replacement worker")


def stale_binding(binding, current_head):
    # Backlog 3165dc62 (2026-10-19): "stop the old session" named
    # neither the session nor the start after it, so an operator
    # started a second worker and left this binding LIVE.
    return ValueError("source binding is stale: session %s is bound to %s at %s, and that source is at %s; "
                      "for run-bound work, %s; only for a manually admitted worker without a run, "
                      "retire it with `dev-build stop %s`, then admit the new exact source with "
                      "`dev-build start %s --local-root %s`" % (
                          binding.get("session"), binding.get("local_root"), binding.get("source_head"),
                          current_head, source_refusal_recovery(), binding.get("session"), current_head, binding.get("local_root")))


def same_worker(binding, session, current_head):
    """The binding names this worker and the sha it was admitted on."""
    if binding.get("session") != session.job or binding.get("source_head") != session.source_head:
        raise stale_binding(binding, current_head)


def check_binding(binding, session, current_head, synced_head=None):
    """The worktree is at the head the worker holds: the admitted sha, or
    the last commit a re-sync carried it to (ceea10b8)."""
    same_worker(binding, session, current_head)
    if current_head != (synced_head or session.source_head):
        raise stale_binding(binding, current_head)


# Backlog ceea10b8, design ac162341 (Q1, answered yes by David,
# 2026-10-20): a worker is admitted on one exact sha, so a builder's first
# commit made every later exec-auto refuse stale, and the only way on was
# push, stop and a fresh 100Gi worker per commit; the activation rehearsal
# could never pass its own commit-then-build check. The worker's tree was
# already "admitted sha plus whatever the builder put", so a commit that
# DESCENDS from the head the worker holds is now shipped through the same
# put door, plus a remove under the same path rules, path by path. The
# binding record is never rewritten (save_record publishes once): the
# admitted sha stays its `source_head`, and each re-sync is its own
# record, <session>.sync-<from>.json, naming the commit it carried the
# worker to, so the head the worker holds is that chain followed from the
# admitted sha. No credential and no network path reaches the worker; the
# bytes are the ones a hand put already carries, now with a receipt each.
SOURCE_LIMIT = 16 * 1024 * 1024
# The only file modes a re-sync carries; the put door writes exactly these.
SHIPPED_MODES = {"100644": "644", "100755": "755"}


def followed_head(root, binding):
    """The head the bound worker holds: the admitted sha, then every re-sync from it."""
    head, seen = binding["source_head"], set()
    while True:
        path = root / ("%s.sync-%s.json" % (binding["session"], head))
        try:
            record = load_record(path)
        except FileNotFoundError:
            return head
        if (record.get("session") != binding["session"] or record.get("from") != head or head in seen
                or record.get("admitted_head") != binding["source_head"]
                or not re.fullmatch(r"[0-9a-f]{40}", str(record.get("synced_head")))):
            raise ValueError("re-sync record %s does not continue this binding; nothing executed" % path)
        seen.add(head)
        head = record["synced_head"]


def changed_files(raw):
    """`git diff --raw -z --no-renames` as (old mode, new mode, new blob, status, path)."""
    fields = raw.split(b"\0")
    if fields and fields[-1] == b"":
        fields.pop()
    if len(fields) % 2:
        raise ValueError("git diff answered an unparseable raw listing")
    entries = []
    for meta, path in zip(fields[0::2], fields[1::2]):
        words = meta.decode("ascii").lstrip(":").split(" ")
        if len(words) != 5:
            raise ValueError("git diff answered an unparseable raw entry")
        entries.append((words[0], words[1], words[3], words[4], path.decode("utf-8")))
    return entries


def resync(session, binding, synced, head, root, git, ship):
    """Carry the worker from `synced` to the worktree's committed `head`.

    `git(args, stdin=None)` reads the bound worktree's metadata; `ship(argv,
    stdin)` runs one put-door argv in the observed worker. Everything is
    judged before anything ships, and the head advances only after every
    path's receipt: a refusal ships nothing, a failure part way leaves the
    worker's head where it was and an intent naming what was attempted.
    """
    recovery = source_refusal_recovery()

    def refused(why):
        return ValueError("source binding cannot follow the worktree from %s to %s: %s; nothing shipped and the worker "
                          "still holds %s — %s" % (synced, head, why, synced, recovery))

    def interrupted(planned):
        # A re-sync that stopped part way left the worker between two
        # commits. Shipping again is exact only when this head's diff
        # covers every path that attempt may have written.
        for path in sorted(store_entries(root, session.job + ".resync-intent-*.json")):
            intent = load_record(path)
            if intent.get("from") == synced and not set(intent.get("paths", [])) <= planned:
                raise ValueError("source binding cannot follow the worktree from %s to %s: an interrupted re-sync from "
                                 "it (%s) wrote paths this commit does not carry, so what the worker holds is unknown; "
                                 "this exec-auto shipped nothing — %s" % (synced, head, path.name, recovery))

    same_worker(binding, session, head)
    if head == synced:
        interrupted(set())
        return synced
    ancestry = git(["merge-base", "--is-ancestor", synced, head])
    if ancestry.returncode == 1:
        # Backlog cfa2ce64: four runs were refused here on 2026-11-16,
        # one after proving a RED on a side branch; the refusal names the
        # route that keeps a run, which builder rule 3 points to.
        raise refused("it does not descend from the head the worker holds (a rebase, reset, squash or amend). After "
                      "the receipt every commit descends from the worker's head and the train squashes; a RED is "
                      "proven by handing the OLD file in through `dev-build put`, `get` and `cmp`, then restoring it")
    if ancestry.returncode:
        raise refused("git could not say whether it descends (merge-base exit %d)" % ancestry.returncode)
    diff = git(["diff", "--raw", "-z", "--no-renames", "--no-abbrev", "--no-ext-diff", "--no-textconv", synced, head])
    if diff.returncode:
        raise refused("git diff exit %d" % diff.returncode)
    try:
        entries = changed_files(diff.stdout)
    except (ValueError, UnicodeDecodeError) as error:
        raise refused("its changed paths cannot be read (%s)" % error) from None
    plan = []
    for old_mode, new_mode, blob, status, path in entries:
        try:
            source_file_argv("remove", path)
        except ValueError:
            raise refused("%s is a path the put door refuses" % path) from None
        if "120000" in (old_mode, new_mode):
            raise refused("%s is a symlink" % path)
        if "160000" in (old_mode, new_mode):
            raise refused("%s is a submodule" % path)
        if status == "D":
            plan.append(("remove", path, None, None))
        elif status == "M" and old_mode != new_mode:
            raise refused("%s carries a mode change (%s to %s)" % (path, old_mode, new_mode))
        elif status in ("A", "M") and new_mode in SHIPPED_MODES:
            plan.append(("put", path, blob, SHIPPED_MODES[new_mode]))
        else:
            raise refused("%s changed as %s %s to %s, which the put door cannot carry" % (path, status, old_mode, new_mode))
    # Review b831d89e N2: a commit that turns a directory into a file lists
    # the new file before the directory's removals, the put cannot replace
    # a directory, and the remove never deletes one, so no retry of it can
    # succeed. Refused here, before anything ships. (A file turned into a
    # directory is listed removal first and ships as it is.)
    removed = {path for op, path, _, _ in plan if op == "remove"}
    for op, path, _, _ in plan:
        if op == "put" and any(gone.startswith(path + "/") for gone in removed):
            raise refused("%s replaces a directory with a file, which the put door cannot carry" % path)
    interrupted({path for _, path, _, _ in plan})
    blobs = [blob for op, _, blob, _ in plan if op == "put"]
    if blobs:
        sizes = git(["cat-file", "--batch-check"], stdin="".join(b + "\n" for b in blobs).encode())
        lines = sizes.stdout.decode("ascii", "replace").splitlines()
        if sizes.returncode or len(lines) != len(blobs):
            raise refused("git could not size the committed files (cat-file exit %d)" % sizes.returncode)
        for (op, path, blob, _), line in zip([p for p in plan if p[0] == "put"], lines):
            words = line.split(" ")
            if len(words) != 3 or words[0] != blob or words[1] != "blob" or not words[2].isdigit():
                raise refused("git could not size %s" % path)
            if int(words[2]) > SOURCE_LIMIT:
                raise refused("%s is %s bytes, over the put door's 16 MiB" % (path, words[2]))
    admitted = binding["source_head"]
    # Backlog 46b63903 (2026-10-22, run 96f79210): the files followed the
    # commit and the worker's git did not — HEAD stayed at the admitted
    # sha, so `git show HEAD:` there read the old tree and `git status`
    # called the commit unstaged edits. The commit's own objects ship too,
    # and HEAD becomes that exact sha. Packed back to the ADMITTED sha,
    # which every worker fetched at bootstrap, so a worker re-synced before
    # this (files at the synced head, HEAD still admitted) follows as well.
    objects = git(["pack-objects", "--stdout", "--revs", "-q"], stdin=("%s\n^%s\n" % (head, admitted)).encode())
    if objects.returncode:
        raise refused("git could not pack the commit's objects (pack-objects exit %d)" % objects.returncode)
    if len(objects.stdout) > SOURCE_LIMIT:
        raise refused("the commit's objects pack to %d bytes, over the put door's 16 MiB" % len(objects.stdout))
    save_record(root / ("%s.resync-intent-%s.json" % (session.job, uuid.uuid4().hex)),
                {"session": session.job, "admitted_head": admitted, "from": synced, "to": head,
                 "paths": sorted(path for _, path, _, _ in plan)})
    def stopped(path, said):
        return RuntimeError("re-sync stopped at %s: %s; the worker's head stays %s, and the next exec-auto on %s "
                            "ships every path again — if it stops here again, %s" % (path, said, synced, head, recovery))
    receipts = []
    for op, path, blob, mode in plan:
        if op == "put":
            content = git(["cat-file", "blob", blob])
            if content.returncode or len(content.stdout) > SOURCE_LIMIT:
                raise stopped(path, "git cat-file exit %d" % content.returncode)
            # Review b831d89e N1: the bytes shipped are the blob the commit
            # names, whatever the repository's replace refs, alternates or
            # configuration say — checked against the id itself.
            if blob_id(content.stdout, len(blob)) != blob:
                raise stopped(path, "the bytes git read for blob %s do not hash to that id" % blob)
            digest = hashlib.sha256(content.stdout).hexdigest()
            result = ship(source_file_argv("put", path, mode), content.stdout)
            if result.returncode or result.stdout.decode("ascii", "replace").strip() != digest:
                raise stopped(path, "the worker answered exit %d, not the sha256 of the committed bytes" % result.returncode)
            receipts.append({"path": path, "op": "put", "mode": mode, "sha256": digest})
        else:
            result = ship(source_file_argv("remove", path), b"")
            said = result.stdout.decode("ascii", "replace").strip()
            if result.returncode or said not in ("removed", "absent"):
                raise stopped(path, "the worker answered exit %d to the remove" % result.returncode)
            receipts.append({"path": path, "op": "remove", "result": said})
    # Last, once every file is in place: the worker's git answers the head
    # it now holds, or the re-sync has not finished.
    result = ship(source_head_argv(head), objects.stdout)
    if result.returncode or result.stdout.decode("ascii", "replace").strip() != head:
        raise stopped("the worker's git HEAD", "the worker answered exit %d, not HEAD at %s" % (result.returncode, head))
    git_head = {"head": head, "objects_sha256": hashlib.sha256(objects.stdout).hexdigest(),
                "objects_bytes": len(objects.stdout)}
    record = root / ("%s.sync-%s.json" % (session.job, synced))
    try:
        save_record(record, {"session": session.job, "admitted_head": admitted, "from": synced,
                             "synced_head": head, "paths": receipts, "git_head": git_head})
    except FileExistsError:
        # A concurrent exec-auto from the same worktree shipped the same
        # bytes and recorded first; any other head is a second line.
        recorded = load_record(record).get("synced_head")
        if recorded != head:
            # Review b831d89e B1: `follow` serialises exec-autos, so only a
            # re-sync run outside it reaches here — but this one SHIPPED,
            # over a worker the record now says holds another head. Its
            # paths are left as an intent from the head the chain now
            # ends at, so the next exec-auto refuses unless it ships them.
            now = followed_head(root, binding)
            save_record(root / ("%s.resync-intent-%s.json" % (session.job, uuid.uuid4().hex)),
                        {"session": session.job, "admitted_head": admitted, "from": now, "to": head,
                         "paths": sorted(path for _, path, _, _ in plan)})
            raise ValueError("source binding cannot follow the worktree from %s to %s: another re-sync from it "
                             "recorded the worker at %s (%s) while this one shipped %d path(s) over it, so what the "
                             "worker holds is unknown — %s"
                             % (synced, head, recorded, record.name, len(receipts), recovery)) from None
    return head


def blob_id(raw, width):
    """The git object id of `raw` as a blob, sha1 (40 hex) or sha256 (64)."""
    return hashlib.new("sha1" if width == 40 else "sha256", b"blob %d\0" % len(raw) + raw).hexdigest()


def require_committed_source(session, git):
    # Backlog 959f1a9a: exec-auto follows committed heads, so a dirty
    # host mutation used to run the worker's unchanged test and say green.
    # Read names only; never copy uncommitted source or untracked data.
    # Even a names-only working-tree diff invokes clean/process filters.
    # Discover keys, never command values, and disable every named driver.
    config = git(["config", "--null", "--name-only", "--get-regexp", r"^filter\..*\.(clean|smudge|process|required)$"])
    if config.returncode not in (0, 1) or (config.returncode == 1 and config.stdout):
        raise ValueError("cannot judge uncommitted source (git config exit %d); nothing executed" % config.returncode)
    overrides = []
    if config.returncode == 0:
        try:
            keys = config.stdout.decode("utf-8", "strict").split("\0")
            if not keys[-1] == "" or len(keys) < 2:
                raise ValueError("missing configuration name framing")
            drivers = set()
            for key in keys[:-1]:
                match = re.fullmatch(r"filter\.(.*)\.(clean|smudge|process|required)", key)
                if match is None or "=" in key or any(ord(c) < 32 or ord(c) == 127 for c in key):
                    raise ValueError("unsafe configuration name")
                drivers.add(match[1])
            for driver in sorted(drivers):
                for field, value in (("clean", ""), ("smudge", ""), ("process", ""), ("required", "false")):
                    overrides.extend(["-c", "filter.%s.%s=%s" % (driver, field, value)])
        except (UnicodeError, ValueError) as error:
            raise ValueError("cannot judge uncommitted source (malformed filter configuration names); nothing executed") from error
    paths = []
    for args in (["diff", "--name-only", "-z", "--no-ext-diff", "--no-textconv", "--no-renames", "HEAD", "--"],
                 ["ls-files", "--others", "--exclude-standard", "-z"]):
        result = git([*overrides, *args])
        if result.returncode:
            raise ValueError("cannot judge uncommitted source (git %s exit %d); nothing executed" % (args[0], result.returncode))
        paths.extend(p.decode("utf-8", "replace") for p in result.stdout.split(b"\0") if p)
    if paths:
        raise ValueError("uncommitted source differs from HEAD (tracked edits or nonignored untracked paths): %s (%d path(s)); exec-auto carries commits, "
                         "not these edits, so nothing executed; for a mutation without a commit use dev-build put %s "
                         "<path> < <local-file>, then dev-build get %s <path> and compare the returned bytes, then "
                         "dev-build exec %s -- /workspace/source/infra/dev/wt-cargo <args> (or the test's worker argv); "
                         "restore and verify the original bytes the same way; a builder may instead commit the intended tree"
                         % (json.dumps(paths[:8], ensure_ascii=True), len(paths), session.job, session.job, session.job))


def follow(session, binding, head, root, git, ship):
    """Read the head the worker holds and carry it to `head`, under one lock.

    Review b831d89e B1 (2026-10-20): two exec-autos from one worktree, a
    commit between them, each read the held head unlocked; one recorded
    the worker at H2 while the other's put of a file at H1 landed after
    it, and the next exec-auto built on a tree the record did not attest.
    The storage_budget_lock pattern (8fb56e63): an exclusive flock per
    session, held from the read of the held head through the record
    write, makes read-plan-ship-record one step for every exec-auto on
    this worker. Returns (the head it held, the head it holds now).
    """
    with controller_lock(root / (session.job + ".resync.lock")):
        require_committed_source(session, git)
        held = followed_head(root, binding)
        return held, resync(session, binding, held, head, root, git, ship)


def nearest_binding(bindings, cwd, retired):
    """The one live binding that owns `cwd`: the NEAREST ancestor root.

    Backlog 7dd185c6 (2026-10-19): a builder worktree under
    /work/boss/.claude/worktrees/<id> nests inside the shared checkout,
    whose own binding (the doors run from /work/boss) always matches as
    an ancestor too. Requiring exactly one match refused every nested
    builder the moment the checkout was bound, which was the first
    isolated build after re-activation. The nearest root wins; two live
    bindings on the SAME root are still ambiguous and still refused, and
    no match is still refused, in the same words the door always used.
    """
    here = Path(cwd)
    owning = [b for b in bindings if here.is_relative_to(Path(b["local_root"]))]
    # The nearest root is chosen among EVERY binding that ever owned it,
    # retired ones included: a worktree whose own worker was stopped must
    # get a fresh one, never fall through to its parent checkout's worker,
    # whose source does not contain the worktree at all.
    nearest = max((len(Path(b["local_root"]).parts) for b in owning), default=0)
    live = [b for b in owning if len(Path(b["local_root"]).parts) == nearest and not retired(b)]
    if len(live) != 1:
        raise ValueError("source has no unique controller-owned worker binding; nothing executed")
    return live[0]


# Backlog 14849e85 (2026-11-20, triage run 08b092d1): three review runs
# (cdca7429, 7e1d9715, d182e50c) each ended with no verdict on one
# refused command issued from /work/boss, the directory every shell call
# of a seat starts in. A hand exec by id never runs in the caller's cwd
# (it runs in the worker's workingDir), so the cwd was only an ownership
# assertion (f959a6b7), and a seat holds no cwd between calls. The run
# that owns the worker is the stronger assertion, and it rides on the
# same line as the command: `BOSS_AGENT_RUN=<run> dev-build ...`. The
# controller already keeps ownership on disk as <session>.run-owner.json
# = {run, session, local_root}, written by ensure_run.
SHARED_CHECKOUT = "/work/boss"


def caller_run():
    """The run the caller names in BOSS_AGENT_RUN, or None when it names none."""
    return os.environ.get("BOSS_AGENT_RUN", "").strip() or None


def canonical_run(run):
    try:
        return str(uuid.UUID(run)) == run
    except (TypeError, ValueError):
        return False


def bound_owner(root, binding):
    """The run whose run-owner record names this binding's session AND
    tree, or None. A record naming another tree owns nothing here."""
    session = binding.get("session")
    if not isinstance(session, str) or not re.fullmatch(r"dev-build-[0-9a-f]{16}", session):
        return None
    try:
        owner = load_record(root / (session + ".run-owner.json"))
    except FileNotFoundError:
        return None
    if owner.get("session") != session or owner.get("local_root") != binding.get("local_root"):
        return None
    run = owner.get("run")
    return run if isinstance(run, str) else None


def run_bound_trees(root, bindings, retired):
    """[(binding, run)] for every live binding a run owns, by tree."""
    owned = [(b, bound_owner(root, b)) for b in bindings if not retired(b)]
    return sorted(((b, run) for b, run in owned if run), key=lambda pair: (pair[0]["local_root"], pair[0]["session"]))


def named_trees(owned, limit=8):
    if not owned:
        return "none is live"
    named = ["%s (worker %s, run %s)" % (b["local_root"], b["session"], run) for b, run in owned[:limit]]
    return "; ".join(named) + ("; and %d more" % (len(owned) - limit) if len(owned) > limit else "")


def auto_binding(root, bindings, cwd, run, retired):
    """The binding exec-auto runs in and the directory it runs from.

    From inside a bound tree that is not the shared checkout itself, the
    nearest binding owns the cwd exactly as before (7dd185c6); a run named
    beside it must not be another run's, so a caller standing in run B's
    tree cannot run as run A there (the f959a6b7 guard, kept). From
    /work/boss itself, or from a path no binding owns, the tree comes from
    the ONE live binding the named run owns, run from its root; with no run
    named, or a run owning none or several, it is a refusal naming them.
    """
    here = Path(cwd)
    if cwd != SHARED_CHECKOUT:
        try:
            binding = nearest_binding(bindings, cwd, retired)
        except ValueError:
            if any(here.is_relative_to(Path(b["local_root"])) for b in bindings):
                raise
        else:
            owner = bound_owner(root, binding) if run else None
            if owner is not None and owner != run:
                raise ValueError("%s is inside %s, the tree bound to worker %s, which run %s owns, not BOSS_AGENT_RUN=%s: "
                                 "one run cannot run in another run's worker; run it from your own tree, or from "
                                 "/work/boss with your run on the same line; nothing executed"
                                 % (cwd, binding["local_root"], binding["session"], owner, run))
            return binding, cwd
    live = run_bound_trees(root, bindings, retired)
    if not run:
        lead = ("shared checkout refuses exec-auto without a run: /work/boss is the checkout every door runs from, "
                "not a run's tree" if cwd == SHARED_CHECKOUT else "%s is inside no bound tree" % cwd)
        raise ValueError("%s, and no BOSS_AGENT_RUN names the run whose tree it should run in; put "
                         "BOSS_AGENT_RUN=<your run id> on the same line as the command, or run it from your bound tree "
                         "(live run-bound trees: %s); no worker renewed and nothing executed" % (lead, named_trees(live)))
    if not canonical_run(run):
        raise ValueError("BOSS_AGENT_RUN=%s is not a canonical run id, so it owns no worker; nothing executed" % run)
    owned = [(b, r) for b, r in live if r == run]
    if not owned:
        raise ValueError("BOSS_AGENT_RUN=%s owns no live worker binding, so exec-auto from %s has no tree to run in; "
                         "bind one with `boss dispatch %s --started --local-root <its tree>`; nothing executed"
                         % (run, cwd, run))
    if len(owned) > 1:
        raise ValueError("BOSS_AGENT_RUN=%s owns %d live worker bindings (%s), so which tree exec-auto from %s means "
                         "is ambiguous; run it from the tree you mean; nothing executed"
                         % (run, len(owned), named_trees(owned), cwd))
    binding = owned[0][0]
    print("dev-build: exec-auto from %s runs in %s, the tree bound to worker %s, which BOSS_AGENT_RUN=%s owns"
          % (cwd, binding["local_root"], binding["session"], run), file=sys.stderr)
    return binding, binding["local_root"]


def checkout_worker(cwd, root, read, retire, allocate, recover, head_at, release_failed=None, require_renewal=False):
    """Renew only the shared checkout's expired worker, under a durable lock.

    Builder bindings never enter this door. An interrupted allocation keeps
    its identity; an acknowledged retirement permits a recorded fresh attempt.
    """
    if cwd != "/work/boss":
        return None
    door = CHECKOUT_RENEWAL_DOOR
    old_name = "unknown"
    actionable = False
    try:
        with controller_lock(root / "checkout-renewal.lock"):
            pending = [p for p in store_entries(root, "checkout-renewal-*.json")
                       if not p.name.endswith(".complete.json") and not p.with_suffix(".complete.json").exists()]
            if len(pending) > 1:
                raise ValueError("ambiguous unfinished checkout renewal")
            if pending:
                path = pending[0]
                intent = load_record(path)
                old_name = intent["old"]
                if (intent.get("local_root") != cwd or
                        not re.fullmatch(r"dev-build-[0-9a-f]{16}", old_name) or
                        not re.fullmatch(r"dev-build-[0-9a-f]{16}", intent.get("new", "")) or
                        not re.fullmatch(r"[0-9a-f]{40}", intent.get("head", "")) or
                        path.name != "checkout-renewal-" + old_name + ".json"):
                    raise ValueError("unsafe retained checkout renewal identity")
                actionable = True
                live = [load_record(p) for p in store_entries(root, "dev-build-*.binding.json")]
                live = [b for b in live if b.get("local_root") == cwd and not retirement_requested(root, b["session"])]
                if len(live) > 1:
                    raise ValueError("ambiguous live checkout bindings")
                if live and live[0]["session"] not in (old_name, intent["new"]):
                    # A normal manual start may have repaired an unknown
                    # create. Validate that live identity before it supersedes
                    # this unfinished attempt; never erase the unknown cause.
                    binding = live[0]
                    replacement = Session(**load_record(root / (binding["session"] + ".json")))
                    same_worker(binding, replacement, binding["source_head"])
                    listing = read(["get", "jobs", "--field-selector", "metadata.name=" + replacement.job])
                    jobs = listing.get("items") if isinstance(listing, dict) else None
                    if (listing.get("kind") not in ("List", "JobList") or not isinstance(jobs, list) or
                            listing.get("metadata", {}).get("continue") or len(jobs) != 1 or
                            jobs[0].get("metadata", {}).get("name") != replacement.job or
                            jobs[0]["metadata"].get("namespace") != "boss-dev" or
                            jobs[0]["metadata"].get("uid") != replacement.job_uid or
                            not native_job_matches(jobs[0], retained_intent(replacement.job, root)["job"]) or
                            any(c.get("type") == "Failed" and c.get("status") == "True"
                                for c in jobs[0].get("status", {}).get("conditions", []))):
                        raise ValueError("superseding checkout native identity is not live")
                    save_record(path.with_suffix(".complete.json"),
                                {"intent": intent, "session": asdict(replacement), "superseded": True,
                                 "cause": "independently admitted live checkout binding supersedes unfinished renewal"})
                    return binding
            else:
                bindings = [load_record(p) for p in store_entries(root, "dev-build-*.binding.json")]
                binding = nearest_binding(bindings, cwd, lambda b: retirement_requested(root, b["session"]))
                if binding["local_root"] != cwd:
                    raise ValueError("checkout has no exact worker binding")
                old_name = binding["session"]
                session = Session(**load_record(root / (old_name + ".json")))
                if session.job != old_name or session.source_head != binding["source_head"]:
                    raise ValueError("checkout session identity changed")
                listing = read(["get", "jobs", "--field-selector", "metadata.name=" + old_name])
                if (not isinstance(listing, dict) or listing.get("kind") not in ("List", "JobList") or
                        not isinstance(listing.get("items"), list) or not isinstance(listing.get("metadata", {}), dict) or
                        listing.get("metadata", {}).get("continue")):
                    raise ValueError("incomplete native Job inventory")
                if any(not isinstance(j, dict) or not isinstance(j.get("metadata"), dict) or
                       j["metadata"].get("name") != old_name or not j["metadata"].get("uid") or
                       j["metadata"].get("namespace") != "boss-dev" for j in listing["items"]):
                    raise ValueError("malformed native Job inventory")
                jobs = [j for j in listing["items"] if j["metadata"]["name"] == old_name]
                if len(jobs) > 1:
                    raise ValueError("ambiguous native worker identity")
                if jobs:
                    job = jobs[0]
                    if job["metadata"]["uid"] != session.job_uid:
                        raise ValueError("native worker identity changed")
                    if not native_job_matches(job, retained_intent(old_name, root)["job"]):
                        raise ValueError("native worker specification changed")
                    expired = any(c.get("type") == "Failed" and c.get("status") == "True" and
                                  c.get("reason") == "DeadlineExceeded" for c in job.get("status", {}).get("conditions", []))
                    if not expired:
                        if require_renewal:
                            raise RuntimeError("no renewal: checkout worker %s is not expired or absent" % old_name)
                        return binding
                # An empty inventory on the wrong connection is not proof of
                # absence. Check the named, existing dev deployment too.
                control = read(["get", "deployment", "boss-dev"])
                if (control.get("kind") != "Deployment" or control.get("metadata", {}).get("name") != "boss-dev" or
                        control["metadata"].get("namespace") != "boss-dev" or not control["metadata"].get("uid")):
                    raise ValueError("native checkout connection positive control failed")
                head = head_at(Path(cwd))
                if not re.fullmatch(r"[0-9a-f]{40}", head):
                    raise ValueError("checkout source identity is unavailable")
                intent = {"old": old_name, "new": "dev-build-" + uuid.uuid4().hex[:16],
                          "head": head, "local_root": cwd}
                path = root / ("checkout-renewal-" + old_name + ".json")
                save_record(path, intent)
                actionable = True
            old = Session(**load_record(root / (old_name + ".json")))
            if old.job != old_name:
                raise ValueError("retained checkout session identity changed")
            retired_path = root / (old_name + ".retired.json")
            if not retired_path.exists():
                # Existing retirement is UID-conditioned, including an absent
                # Job. Retrying an intent still retries that exact old UID.
                retire(old)
            if not retired_path.exists():
                raise ValueError("old checkout retirement is not acknowledged")
            retired_session = load_record(retired_path).get("session", {})
            if (retired_session.get("job"), retired_session.get("job_uid")) != (old.job, old.job_uid):
                raise ValueError("old checkout retirement identity changed")
            name = intent["new"]
            visited = set()
            while True:
                # Review 8ecbcd44: give_up saves retirement before refusing
                # launch. recover_start deliberately cannot revive that
                # identity. Keep each abandoned attempt, and advance only
                # after its exact Job retirement has been acknowledged.
                if name in visited:
                    raise ValueError("cyclic checkout replacement history")
                visited.add(name)
                abandoned = root / (name + ".abandoned.json")
                if retirement_requested(root, name) and not abandoned.exists():
                    failed = Session(**load_record(root / (name + ".retire-intent.json"))["session"])
                    if failed.job != name or failed.source_head != intent["head"] or not failed.job_uid:
                        raise ValueError("failed checkout replacement identity changed")
                    acknowledged = root / (name + ".retired.json")
                    if not acknowledged.exists():
                        retire(failed)
                    observed = load_record(acknowledged).get("session", {})
                    if (observed.get("job"), observed.get("job_uid")) != (failed.job, failed.job_uid):
                        raise ValueError("failed checkout replacement retirement is not acknowledged")
                    failure = root / (name + ".failure.json")
                    cause = load_record(failure).get("cause") if failure.exists() else "replacement retirement acknowledged"
                    save_record(abandoned, {"intent": intent, "cause": cause,
                        "next": dict(intent, new="dev-build-" + uuid.uuid4().hex[:16])})
                if not abandoned.exists():
                    if not (root / (name + ".json")).exists():
                        if (root / (name + ".intent.json")).exists():
                            try:
                                recover(name, Path(cwd))
                            except NoJobAcknowledged as error:
                                if release_failed is None:
                                    raise
                                # Stop may retire a matching observed Job by
                                # UID, or release an unowned volume. A Job
                                # retirement is recovered on the next call's
                                # retire-intent path, not guessed as this
                                # volume-release acknowledgment.
                                released = release_failed(name)
                                if released.get("name") != name or released.get("state") not in (
                                        "volume released to garbage collection", "no volume of this name exists; nothing held"):
                                    raise ValueError("unacknowledged checkout volume release was not acknowledged")
                                save_record(abandoned, {"intent": intent, "cause": str(error), "release": released,
                                    "next": dict(intent, new="dev-build-" + uuid.uuid4().hex[:16])})
                        else:
                            allocate(name, intent["head"], Path(cwd))
                    if not abandoned.exists():
                        break
                record = load_record(abandoned)
                next_intent = record.get("next", {})
                if (record.get("intent") != intent or not record.get("cause") or
                        set(next_intent) != {"old", "new", "head", "local_root"} or
                        any(next_intent.get(k) != intent[k] for k in ("old", "head", "local_root")) or
                        not re.fullmatch(r"dev-build-[0-9a-f]{16}", next_intent.get("new", "")) or
                        next_intent["new"] == name):
                    raise ValueError("unsafe abandoned checkout replacement record")
                intent = next_intent
                name = intent["new"]
            renewed = load_record(root / (name + ".binding.json"))
            session = Session(**load_record(root / (name + ".json")))
            if (renewed != {"session": name, "local_root": cwd, "source_head": intent["head"]} or
                    session.job != name or session.source_head != intent["head"] or retirement_requested(root, name)):
                raise ValueError("renewed checkout identity is incomplete")
            save_record(path.with_suffix(".complete.json"), {"intent": intent, "session": asdict(session)})
            print("dev-build: renewed expired checkout worker %s as %s" % (old_name, name), file=sys.stderr)
            return renewed
    except (ValueError, RuntimeError, OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
        if str(error).startswith("no renewal:"):
            raise
        advice = "; retry the supported %s door from /work/boss" % door if actionable else ""
        raise RuntimeError("checkout worker %s unavailable%s: %s" % (old_name, advice, error)) from error


def retirement_requested(root, name):
    return (root / (name + ".retire-intent.json")).exists()


def retire_worker(session, root, delete):
    # Backlog bc8db3ba (2026-10-18): the intent is published with os.link
    # and so refuses an existing path; after one failed delete every later
    # `stop` refused with File exists and the Job and its volume stayed for
    # a day. An intent already on file for THIS Job incarnation is the
    # same request (execution is already disabled), so the delete is tried
    # again: it is conditioned on the Job UID, so a retry cannot touch a
    # replacement. A retired worker answers its record and is not deleted
    # twice. Pod fields are not compared: the handle `stop` builds for an
    # unadmitted worker has none, and the delete does not use them.
    def same_job(path):
        record = load_record(path)
        recorded = record.get("session") if isinstance(record, dict) else None
        recorded = recorded if isinstance(recorded, dict) else {}
        if (recorded.get("job"), recorded.get("job_uid")) != (session.job, session.job_uid):
            raise ValueError("%s records Job UID %s, not %s; no delete" % (path, recorded.get("job_uid"), session.job_uid))
    retired = root / (session.job + ".retired.json")
    if retired.exists():
        same_job(retired)
        return load_record(retired)
    intent = root / (session.job + ".retire-intent.json")
    retry = False
    try:
        save_record(intent, {"session": asdict(session), "state": "retirement requested; execution disabled"})
    except FileExistsError:
        same_job(intent)
        retry = True
    result = delete(session.job, session.job_uid,
                    lambda receipt: save_record(root / (session.job + ".lifecycle-" + uuid.uuid4().hex + ".json"), receipt))
    accepted = (result.get("kind") == "Status" and result.get("status") == "Success") or (
        result.get("kind") == "Job" and result.get("metadata", {}).get("uid") == session.job_uid and result.get("metadata", {}).get("deletionTimestamp"))
    # Backlog cae3b25b (2026-10-20): a retry whose first delete succeeded
    # with its answer lost met 404 and refused. Backlog 3165dc62
    # (2026-10-19): so did a FIRST stop of a session whose Job its TTL or
    # a clean-up had removed, and the stale-binding refusal sent the
    # operator to exactly that stop. A NotFound for this Job's name proves
    # no Job of that name exists, so none with this UID (a same-name
    # replacement answers 409 on the UID precondition, never 404), on any
    # attempt. It is recorded as retired with the 404 as its receipt,
    # never as an acknowledged delete, and `retried_intent` says whether
    # an earlier stop had asked (review 82b47175 N1 on 678fd302).
    # The check is the lifecycle client's own job_absent, so the two
    # cannot disagree about what a NotFound for this Job is (N2).
    absent = lifecycle_module().job_absent(json.dumps(result), session.job) is not None
    volume_note = "PVC ownership and release were not checked by Job retirement"
    if absent and not accepted:
        record = {"session": asdict(session), "state": "local execution retired", "job_delete_acknowledged": False,
                  "job_absent": True, "job_absent_receipt": result, "retried_intent": retry,
                  "note": "the UID-conditioned delete found no Job of this name (404): a TTL, a clean-up or an earlier "
                          "delete whose answer was lost retired it; " + volume_note}
        save_record(root / (session.job + ".retired.json"), record)
        return record
    if not accepted:
        raise RuntimeError("retirement acknowledgment is not a supported API result; execution stays disabled")
    record = {"session": asdict(session), "state": "local execution retired", "job_delete_acknowledged": True,
              "job_deletion_complete": False, "note": "Job deletion remains to be observed; " + volume_note}
    save_record(root / (session.job + ".retired.json"), record)
    return record


def local_git(path, args, record, run=subprocess.run, stdin=None, timeout=120):
    # Metadata-only built-in: no checkout, hooks, filters, network,
    # source executables, pager or inherited git configuration.
    argv = ["/usr/bin/git", "--no-optional-locks", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false", "-C", str(path), *args]
    # No replace refs either (review b831d89e N1): `git replace` in the
    # worktree's repository would otherwise answer another object's bytes.
    env = {"PATH": "/usr/bin:/bin", "HOME": "/nonexistent", "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_SYSTEM": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1",
           "GIT_NO_REPLACE_OBJECTS": "1"}
    result = run(argv, env=env, input=stdin, capture_output=True, timeout=timeout, check=False)
    receipt = {"argv": argv, "exit": result.returncode,
               "stderr_base64": base64.b64encode(result.stderr).decode("ascii")}
    if args[:2] == ["cat-file", "blob"] or args[:1] == ["pack-objects"]:
        # A blob read is named by its id, which the object store keeps;
        # its receipt carries the digest, not a second copy of the file.
        # A re-sync's pack (46b63903) is the same: the commits it names
        # are in the store.
        receipt.update(stdout_sha256=hashlib.sha256(result.stdout).hexdigest(), stdout_bytes=len(result.stdout))
    else:
        receipt["stdout_base64"] = base64.b64encode(result.stdout).decode("ascii")
    record(receipt)
    return result


def source_head(path, record, run=subprocess.run):
    result = local_git(path, ["rev-parse", "HEAD"], record, run=run, timeout=30)
    value = result.stdout.decode("ascii").strip()
    if result.returncode or not re.fullmatch(r"[0-9a-f]{40}", value):
        raise ValueError("local metadata did not supply one exact source commit")
    return value


class SourceAbsent(ValueError):
    """The forge answered that it does not hold the head: final until pushed."""


class ForgeUnreadable(RuntimeError):
    """The forge could not be asked: says nothing about the head, ask again."""


def forge_holds(head, forge_url, scratch, record, run=subprocess.run, token=FORGE_READ_TOKEN, timeout=FORGE_ASK_SECONDS):
    """Ask the forge whether it serves this exact head (design 4e79c324 D5).

    Returns None when it does. The question is the published bootstrap's
    fetch, into a throwaway bare repository, so the two cannot disagree.
    """
    if not re.fullmatch(r"[0-9a-f]{40}", head):
        raise ValueError("the forge is asked only for an exact source head")
    helper = r'!f() { printf "username=x-access-token\npassword="; cat %s; printf "\n"; }; f' % shlex.quote(str(token))
    with tempfile.TemporaryDirectory(prefix=".forge-ask-", dir=scratch) as probe:
        env = {"PATH": "/usr/bin:/bin", "HOME": probe, "GIT_CONFIG_GLOBAL": "/dev/null",
               "GIT_CONFIG_SYSTEM": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0"}
        def ask(args, seconds):
            argv = ["/usr/bin/git", "-c", "core.hooksPath=/dev/null", *args]
            receipt = {"argv": argv, "completion": "unproven"}
            try:
                result = run(argv, env=env, capture_output=True, timeout=seconds, check=False)
                receipt.update(exit=result.returncode, completion="observed",
                               stdout_base64=base64.b64encode(result.stdout).decode("ascii"),
                               stderr_base64=base64.b64encode(result.stderr).decode("ascii"))
                return result
            except (subprocess.TimeoutExpired, OSError) as error:
                receipt["error"] = str(error)
                raise ForgeUnreadable("the forge could not be read for head %s (%s); that says nothing about whether it "
                                      "holds the head. No run intent was written and no worker allocated; ask again" % (head, error)) from error
            finally:
                record(receipt)
        if ask(["init", "-q", "--bare", probe], 30).returncode:
            raise ForgeUnreadable("could not prepare the question to the forge for head %s; no run intent was written" % head)
        fetched = ask(["-C", probe, "-c", "http.followRedirects=false", "-c", "credential.helper=", "-c", "credential.helper=" + helper,
                       "-c", "remote.forge.url=" + forge_url, "-c", "remote.forge.promisor=true",
                       "fetch", "--no-tags", "--depth=1", "--filter=tree:0", "forge", head], timeout)
        said = fetched.stderr.decode("utf-8", "replace").strip()
        if fetched.returncode and SOURCE_ABSENT in fetched.stderr:
            raise SourceAbsent("head %s is not on the forge (it answered: %s). Push it first (`git push origin HEAD:<branch>`), "
                               "or bind a fresh worktree at a pushed head and fast-forward locally. No run intent was written "
                               "and no worker allocated, so this run stays admittable once the head is pushed" % (head, said))
        if fetched.returncode:
            raise ForgeUnreadable("the forge could not be read for head %s (git fetch exited %d: %s); that says nothing about "
                                  "whether it holds the head. No run intent was written and no worker allocated; ask again"
                                  % (head, fetched.returncode, said))
        # The bootstrap's own next line: FETCH_HEAD must be the head asked for.
        answered = ask(["-C", probe, "rev-parse", "FETCH_HEAD"], 30).stdout.decode("ascii", "replace").strip()
        if answered != head:
            raise ForgeUnreadable("the forge answered a fetch of %s with %r; no run intent was written" % (head, answered))
    return None


def probe_channel(path):
    expected = r"boss-prove-notfound-[0-9]+-" + str(os.getuid()) + "-" + str(os.getppid())
    if not path.is_absolute() or not re.fullmatch(expected, path.name):
        raise ValueError("probe telemetry target is not the authenticated parent's channel")
    fd = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW | os.O_NONBLOCK)
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_size > 1024 * 1024:
        os.close(fd)
        raise ValueError("probe telemetry target is not owned bounded regular data")
    return fd


def telemetry_argv(path):
    if not re.fullmatch(r"/workspace/tmp/notfound-[0-9a-f]{32}", path):
        raise ValueError("unknown controller-created worker telemetry path")
    script = r'''import os, stat, sys
path = sys.argv[1]
try:
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
except FileNotFoundError:
    sys.exit(0)
with os.fdopen(fd, "rb") as stream:
    info = os.fstat(stream.fileno())
    if not stat.S_ISREG(info.st_mode) or info.st_size > 1024 * 1024:
        raise ValueError("worker telemetry is not bounded regular data")
    raw = stream.read(1024 * 1024 + 1)
    if len(raw) > 1024 * 1024:
        raise ValueError("worker telemetry exceeds its bound")
os.unlink(path)
sys.stdout.buffer.write(raw)
'''
    return ["/usr/bin/python3", "-I", "-c", script, path]


def volume_argv():
    """The worker's own read of its volume: total and unprivileged-free bytes."""
    script = r'''import os, sys
s = os.statvfs(sys.argv[1])
sys.stdout.write("%d %d\n" % (s.f_blocks * s.f_frsize, s.f_bavail * s.f_frsize))
'''
    return ["/usr/bin/python3", "-I", "-c", script, WORKER_VOLUME_PATH]


# rustc prefixes linker stderr with "= note:". Recognize the linker there,
# without treating an arbitrary note that quotes ENOSPC as a failure.
ENOSPC_DIAGNOSTIC = re.compile(
    rb"^[ \t]*(?:(?:error(?:\[[^\]\r\n]+\])?|fatal|OSError|IOError|rustc-LLVM ERROR|"
    rb"/[\w./+-]+|cat|cp|mv|mkdir|tee|dd|git|"
    rb"(?:=[ \t]*note:[ \t]*)?(?:LLVM ERROR|(?:(?:/[\w.+-]+)*/)?(?:rust-lld|ld(?:\.lld)?|collect2)))"
    rb":[^\r\n]*?)?"
    rb"(?:No space left on device|os error 28\b|\[Errno 28\]|ENOSPC\b)(?=$|[ ,.:)\r])",
    re.IGNORECASE | re.MULTILINE,
)


def worker_reports_enospc(result):
    # Report a diagnostic from either stream. A mention in a fixture or
    # assertion does not establish what failed (29a970a3).
    return any(ENOSPC_DIAGNOSTIC.search(output) for output in (result.stderr, result.stdout))


def full_volume_note(read, enospc, phase):
    """Keep the reported error separate from the later volume reading."""
    reported = "dev-build: worker %s output reports ENOSPC." % phase
    try:
        if isinstance(read, Exception):
            raise ValueError(str(read))
        if read.returncode:
            raise ValueError("exit %d" % read.returncode)
        size, free = (int(n) for n in read.stdout.split())
        if size <= 0 or not 0 <= free <= size:
            raise ValueError("invalid free or total bytes")
    except ValueError as error:
        unknown = "the worker volume was not read after this failure (%s). %s capacity is unknown." % (
            error, WORKER_VOLUME_PATH)
        return "%s %s" % (reported, unknown) if enospc else "dev-build: " + unknown
    if not enospc and free >= WORKER_FULL_BYTES:
        return None
    observation = "%s had %.1f GiB free of %.1f GiB after the failure." % (
        WORKER_VOLUME_PATH, free / 2 ** 30, size / 2 ** 30)
    if not enospc:
        return "dev-build: the worker volume has low free space. %s The failure's cause is unknown." % observation
    # Design 831a2f20 D1 (e9e9c2b6): stopping is final for this run. Name
    # the regenerable build artifacts without authorizing any removal.
    return ("%s %s Compiled targets under /workspace/target and /workspace/cache/target-source are "
            "regenerable. `dev-build stop-run` RETIRES this run's worker. No replacement is allocated "
            "to this run. For build work, use a targeted `wt-cargo test -p <crate> --test <name>` or "
            "`wt-cargo suite <crate>` to link one chunk at a time. A whole suite's verdict belongs "
            "to the gate (builder rule 4, be724701)." % (reported, observation))


def hand_put_mode(root, session, path):
    """The mode a hand put writes: the bound worktree's own file's, as git
    records it (100755 when the owner may execute it), or None for the
    door's old 644 when there is no binding or no regular file to read.
    Backlog de1ec6d1 (2026-10-22): a hand put named no mode, so a 755
    script put into a worker landed 644 and its test failed falsely until
    a chmod inside the worker. Only the controller's own records and the
    builder's worktree are read; the path is checked by source_file_argv."""
    if not re.fullmatch(r"dev-build-[0-9a-f]{16}", session):
        return None
    record = root / (session + ".binding.json")
    if not record.is_file():
        return None
    try:
        info = os.lstat(Path(load_record(record)["local_root"]) / path)
    except FileNotFoundError:
        return None
    if not stat.S_ISREG(info.st_mode):
        return None
    return SHIPPED_MODES["100755" if info.st_mode & stat.S_IXUSR else "100644"]


def hand_door_binding(root, session, cwd, run=None):
    """The binding a hand `put` or `exec` by id must be run from, or None
    for a worker started with no binding.

    Backlog f959a6b7 (2026-10-22, run dd16d27a): exec-auto from a builder
    worktree reached the shared checkout's worker, the one brief and
    dispatch read gate.sh --roster through; f7b43945 refuses that
    resolution. The hand doors name the worker BY ID and asked nothing of
    the caller's tree, so a builder anywhere could still put a file into,
    or run in, a worker bound to a tree that is not its own. The caller's
    directory must be the bound tree itself, never a working tree nested
    in it (nested_tree), the same test exec-auto applies to its cwd.

    Backlog 14849e85: or the caller names, in `run`, the run that owns the
    worker, from anywhere but inside ANOTHER live bound tree (the shared
    checkout excepted: it is where every shell call starts). A run that
    does not own the worker is refused wherever it stands."""
    if not re.fullmatch(r"dev-build-[0-9a-f]{16}", session):
        return None
    record = root / (session + ".binding.json")
    if not record.is_file():
        return None
    binding = load_record(record)
    local, here = Path(binding["local_root"]), Path(cwd)
    if run:
        owner = bound_owner(root, binding)
        if owner == run:
            bindings = [load_record(path) for path in store_entries(root, "dev-build-*.binding.json")]
            owning = [b for b in bindings if b.get("local_root") != SHARED_CHECKOUT and
                      here.is_relative_to(Path(b["local_root"])) and not retirement_requested(root, b["session"])]
            nearest = max(owning, key=lambda b: len(Path(b["local_root"]).parts), default=None)
            if nearest is not None and Path(nearest["local_root"]) != local:
                raise ValueError("%s is inside %s, the tree bound to worker %s, not the tree of worker %s (%s) that "
                                 "BOSS_AGENT_RUN=%s owns: a builder in one tree cannot move the worker of another; "
                                 "run it from %s or from /work/boss with the run on the same line; nothing executed"
                                 % (here, nearest["local_root"], nearest["session"], session, local, run, local))
            return binding
        if owner is not None or not here.is_relative_to(local) or nested_tree(local, here) is not None:
            raise ValueError("BOSS_AGENT_RUN=%s does not own worker %s (%s): a hand put or exec by id runs for the run "
                             "that owns the worker, or, with no run named, only from its tree %s; nothing executed"
                             % (run, session, "run %s owns it" % owner if owner else "no run owns it", local))
        return binding
    if not here.is_relative_to(local) or nested_tree(local, here) is not None:
        raise ValueError("%s is not the tree bound to worker %s (%s): a hand put or exec by id runs only from that "
                         "tree, so a builder elsewhere cannot move a worker another tree's doors read through; run it "
                         "from %s, put BOSS_AGENT_RUN=<the run that owns it> on the same line, or bind this tree's own "
                         "worker with `dev-build start <a commit the forge holds> --local-root <this tree>`; nothing "
                         "executed" % (here, session, local, local))
    return binding


def source_file_argv(verb, path, mode=None):
    forbidden = {".git", "target", "node_modules", ".cargo", ".config", ".ssh", ".env"}
    if verb not in ("put", "get", "remove") or not isinstance(path, str) or path.startswith("/") or "\\" in path or "\0" in path or any(p in ("", ".", "..") or p in forbidden for p in path.split("/")):
        raise ValueError("source transfer requires a relative source file, never control metadata or caches")
    # A re-sync (ceea10b8) names the committed mode so an executable stays
    # one; a hand put names its worktree file's (hand_put_mode, de1ec6d1),
    # and one with nothing to read names none and writes 644.
    if mode is not None and (verb != "put" or mode not in SHIPPED_MODES.values()):
        raise ValueError("a source file is shipped 644 or 755, nothing else")
    script = r'''import hashlib, os, stat, sys, uuid
limit = 16 * 1024 * 1024
verb, path, *mode = sys.argv[1:]
parts = path.split("/")
directory = os.open("/workspace/source", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
try:
    for part in parts[:-1]:
        if verb == "put":
            try:
                os.mkdir(part, 0o755, dir_fd=directory)
            except FileExistsError:
                pass
        try:
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=directory)
        except FileNotFoundError:
            if verb != "remove":
                raise
            print("absent")
            sys.exit(0)
        os.close(directory)
        directory = child
    if verb == "put":
        raw = sys.stdin.buffer.read(limit + 1)
        if len(raw) > limit:
            raise ValueError("source edit exceeds 16 MiB; nothing written")
        temporary = ".source-" + uuid.uuid4().hex
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644, dir_fd=directory)
        with os.fdopen(fd, "wb") as output:
            if mode:
                os.fchmod(output.fileno(), int(mode[0], 8))
            output.write(raw)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, parts[-1], src_dir_fd=directory, dst_dir_fd=directory)
        print(hashlib.sha256(raw).hexdigest())
    elif verb == "remove":
        # Only a regular file goes, never a directory or a symlink; one
        # already gone is the same request finished (a re-sync retried).
        try:
            info = os.stat(parts[-1], dir_fd=directory, follow_symlinks=False)
        except FileNotFoundError:
            print("absent")
        else:
            if not stat.S_ISREG(info.st_mode):
                raise ValueError("source removal requires a regular file; nothing removed")
            os.unlink(parts[-1], dir_fd=directory)
            print("removed")
    else:
        fd = os.open(parts[-1], os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
        with os.fdopen(fd, "rb") as source:
            info = os.fstat(source.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_size > limit:
                raise ValueError("source retrieval requires a bounded regular file")
            raw = source.read(limit + 1)
            if len(raw) > limit:
                raise ValueError("source retrieval exceeds 16 MiB; no partial output")
        sys.stdout.buffer.write(raw)
finally:
    os.close(directory)
'''
    return ["/usr/bin/python3", "-I", "-c", script, verb, path, *([mode] if mode else [])]


def caller_input(verb, forward, stdin, allow_empty=False):
    """The bytes the caller's stdin hands the worker, read before anything
    is sent, or a ValueError (the REFUSED exit 75) naming what to do.

    Backlog 267af53d (review 42ea788b): with fd 0 closed (`<&-`) sys.stdin
    is None and `sys.stdin.buffer` raised an AttributeError the REFUSED
    handler does not catch, so every verb printed a traceback. A verb
    that sends no input needs none, so only one that would send it
    refuses. Backlog 06e994f7 (run df127edb, 2026-10-19): `put <s> <path>`
    with no `< <file>` wrote an EMPTY file over three of a worker's files,
    each answering e3b0c442..., the sha256 of nothing. A put refuses a
    terminal before reading it and zero bytes after, unless --allow-empty
    says an empty file is meant. It does NOT read the bound tree's file
    instead: the bytes a put sends are the ones its command names, and a
    caller with no input (an agent's /dev/null, not a terminal) would be
    the one case that fallback never reached."""
    stream = getattr(stdin, "buffer", None)
    sends = verb == "put" or (forward and verb != "get")
    if stream is None:
        if sends:
            raise ValueError("stdin is closed, and %s sends it to the worker: %s; nothing executed"
                             % (verb, "dev-build put <session> <path> < <file>" if verb == "put" else
                                "give it the input, or drop --stdin"))
        return b""
    if verb != "put":
        return worker_input(verb, forward, stream)
    if stream.isatty():
        raise ValueError("put reads the file from stdin and stdin is a terminal: "
                         "dev-build put <session> <path> < <file>; nothing sent")
    raw = worker_input(verb, forward, stream)
    if not raw and not allow_empty:
        raise ValueError("put read zero bytes from stdin, and an empty file is not written unless asked: "
                         "dev-build put <session> <path> < <file>, or put --allow-empty to mean it; nothing sent")
    return raw


def source_head_argv(head):
    """The worker argv that takes a re-sync's pack on stdin and makes `head`
    the worker's git HEAD (46b63903): the objects are indexed into the
    worker's repository, then HEAD and the index move to `head` and the
    working tree, which the put door already carried there, is untouched.
    It prints the HEAD git then answers, which the controller compares."""
    if not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head):
        raise ValueError("a worker's HEAD is moved only to an exact commit")
    script = r'''import os, subprocess, sys
limit = 16 * 1024 * 1024
head = sys.argv[1]
raw = sys.stdin.buffer.read(limit + 1)
if len(raw) > limit:
    raise ValueError("commit objects exceed 16 MiB; HEAD not moved")
env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1", GIT_NO_REPLACE_OBJECTS="1")
def git(*args, data=None):
    result = subprocess.run(["/usr/bin/git", "-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false",
                             "-C", "/workspace/source", *args], input=data, env=env, capture_output=True)
    if result.returncode:
        sys.stderr.buffer.write(result.stderr)
        sys.exit(result.returncode)
    return result.stdout
git("index-pack", "--stdin", data=raw)
if git("cat-file", "-t", head).strip() != b"commit":
    raise ValueError("the shipped objects do not hold the commit; HEAD not moved")
git("reset", "-q", "--mixed", head)
sys.stdout.buffer.write(git("rev-parse", "--verify", "HEAD"))
'''
    return ["/usr/bin/python3", "-I", "-c", script, head]


# Design 141be047 (backlog 3ef5fe30, 2026-10-17): a builder's pre-flight
# ran in a tool context that later answered "Unknown process id"; the full
# log survived and the exit did not. observed_exec wrote its receipt only
# in `finally`, after the transport returned, so a controller ended
# mid-command by SIGTERM, SIGHUP or SIGKILL left NOTHING, and nothing is
# also what a command never run leaves. Now every exec is two records
# from the owning process, each link-published by save_record: a
# `started` record before the transport (D1), then the terminal, which a
# trapped SIGTERM or SIGHUP writes as `interrupted`, outcome unknown (D2).
# SIGKILL leaves only the started record, and the reader below tells that
# loss from a live command by the controller's pid, start ticks and boot.
INTERRUPTIONS = (signal.SIGTERM, signal.SIGHUP)
BOOT_ID = Path("/proc/sys/kernel/random/boot_id")
TIME_NAMESPACE_OFFSETS = Path("/proc/self/timens_offsets")


class Interrupted(Exception):
    """A trapped signal reached the controller mid-command (D2).

    Not a RuntimeError: the refusal handlers between here and cli() must
    not answer it with a renewal read or a retry. `stdout`/`stderr` hold
    what the transport had read when it came, if it came in the transport.
    """

    def __init__(self, signum):
        super().__init__("%s reached the controller" % signal.Signals(signum).name)
        self.signum = signum
        self.stdout = self.stderr = None


@contextlib.contextmanager
def trapped_interruptions(enabled=True):
    """SIGTERM and SIGHUP raise Interrupted inside the block, once.

    The first signal ignores both from then on, so the drain and the
    terminal record it causes cannot be torn by a second one. Only the
    main thread can hold a handler; elsewhere this traps nothing.
    """
    if not enabled or threading.current_thread() is not threading.main_thread():
        yield
        return
    def interrupted(signum, _frame):
        for each in INTERRUPTIONS:
            signal.signal(each, signal.SIG_IGN)
        raise Interrupted(signum)
    previous = {each: signal.signal(each, interrupted) for each in INTERRUPTIONS}
    try:
        yield
    finally:
        for each, handler in previous.items():
            signal.signal(each, handler)


@contextlib.contextmanager
def deferred_interruptions():
    """Hold SIGTERM and SIGHUP while a terminal record is published, so an
    observed exit is never lost to a signal arriving as it is written; a
    held signal is delivered as the block ends."""
    held = signal.pthread_sigmask(signal.SIG_BLOCK, INTERRUPTIONS)
    try:
        yield
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, held)


def captured_run(argv, input=None, capture_output=True, timeout=None, check=False):
    """subprocess.run for kube's call shape, except that an Interrupted
    keeps the output already read: the child is killed and its pipes are
    drained into the exception (D2, "with whatever output it has captured").
    subprocess.run kills on any exception and discards what it had read."""
    if not capture_output or check:
        raise ValueError("captured_run captures output and never checks")
    with subprocess.Popen(argv, stdin=subprocess.PIPE if input is not None else None,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as process:
        try:
            stdout, stderr = process.communicate(input, timeout=timeout)
        except subprocess.TimeoutExpired:
            # POSIX communicate already put the output so far on the error.
            process.kill()
            process.wait()
            raise
        except Interrupted as interruption:
            process.kill()
            # A resumed communicate returns everything read, before and after.
            interruption.stdout, interruption.stderr = process.communicate()
            raise
        except BaseException:
            process.kill()
            raise
    return subprocess.CompletedProcess(argv, process.returncode, stdout, stderr)


def utc_now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()


def stat_start_ticks(text):
    """Field 22 of a /proc/<pid>/stat line, or None for a dead process.

    The command name (field 2) may hold spaces and parentheses, so the
    fields are counted from its LAST closing parenthesis; a zombie is dead.
    """
    fields = text.rsplit(")", 1)[-1].split()
    if len(fields) < 20 or fields[0] in ("Z", "X"):
        return None
    return fields[19]


def process_start_ticks(pid):
    try:
        return stat_start_ticks(Path("/proc/%d/stat" % int(pid)).read_text())
    except (OSError, ValueError, TypeError):
        return None


def controller_identity():
    """The facts that name this controller process, and None for any this
    host does not let it read: an unread fact makes liveness unjudged
    rather than refusing the command (D1)."""
    def read(fact):
        try:
            return fact()
        except OSError:
            return None
    return {"pid": os.getpid(), "start_ticks": process_start_ticks(os.getpid()),
            "boot_id": read(lambda: BOOT_ID.read_text().strip()),
            "pid_namespace": read(lambda: os.readlink("/proc/self/ns/pid")),
            "host": os.uname().nodename}


def exec_recorder(root, session, **context):
    """Publish an exec's records under `<session>.exec-<id>`: `.started.json`
    for the started record, `.json` for the terminal, the name every exec
    receipt had before (D1), each carrying `context` (D3: run, head,
    admitted_head, caller_argv). A receipt without an id, a renewal read,
    keeps the fresh name it always had."""
    def record(receipt):
        exec_id = receipt.get("id")
        if not isinstance(exec_id, str) or not re.fullmatch(r"[0-9a-f]{32}", exec_id):
            exec_id = uuid.uuid4().hex
        suffix = ".started.json" if receipt.get("completion") == "started" else ".json"
        with receipt_publication_lock(root, session):
            save_record(root / ("%s.exec-%s%s" % (session, exec_id, suffix)), {**context, **receipt})
    return record


def run_owner(root, session):
    """The run whose worker `session` is, read off its run-owner record, or None."""
    try:
        return load_record(root / (session + ".run-owner.json")).get("run")
    except FileNotFoundError:
        return None


# Design 40517105 D2 (backlog 8a8264f4, 2026-11-18): run 0cd3e8f1's
# controller vanished mid `wt-cargo test`; the dropped exec stream ended
# cargo and left six rustc processes under PID 1 in the worker, holding
# its CPU and cargo's lock for nobody. 141be047 made the loss visible as
# an `interrupted` receipt; this reaps what it left. The caller's command
# runs as the leader of its own process group, its pgid written under
# WORKER_GROUPS by the exec's id, and an interrupted controller sends that
# group ONE bounded SIGTERM before it publishes its terminal record, as
# `worker_reap`. The reap only frees the worker: the outcome stays
# interrupted and unknown, and what the reaper answers is the worker's own
# word, so it is recorded beside the outcome and never decides it.
#
# Review 52e8404a P2 (2026-11-20): a bare pgid is a number, not a group.
# Once the group is gone the kernel may hand that pid to another command
# in the worker, and a reap trusting the number would SIGTERM a group this
# controller never started and call it `sent`. So the record names the
# group by what only it has: the leader's start ticks and boot, which a
# reused pid cannot share, and a random token in the command's
# environment, which every descendant inherits — cargo hands its own to
# rustc. While the leader lives the reap checks that it still leads the
# group and started at those ticks; once it is gone (cargo dead, its
# compilers on — run 0cd3e8f1's shape) every live member must carry the
# token. Anything else is refused, with why, and nothing is signalled.
# An observed command's record is removed when its terminal is published:
# nothing can reap it after that, so nothing should be left to misread.
WORKER_GROUPS = Path("/workspace/.dev-build")
REAP_TIMEOUT = 20
# Python ignores SIGPIPE and SIGXFSZ at startup, and an ignored signal
# survives exec, so the wrapper restores both before it becomes the
# command: a `producer | head` must die of SIGPIPE in the worker as it
# does anywhere else. A session leader already leads its own group.
# exec keeps the pid and its start ticks, so the wrapper's are the
# command's.
GROUP_SCRIPT = r'''import json, os, secrets, signal, sys
path, argv = sys.argv[1], sys.argv[2:]
try:
    os.setpgid(0, 0)
except PermissionError:
    pass
if os.getpgid(0) == os.getpid():
    token = secrets.token_hex(16)
    os.environ["DEV_BUILD_GROUP"] = token
    try:
        with open("/proc/self/stat") as stream:
            ticks = stream.read().rsplit(")", 1)[-1].split()[19]
        try:
            with open("/proc/sys/kernel/random/boot_id") as stream:
                boot = stream.read().strip()
        except OSError:
            boot = None
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as stream:
            json.dump({"pgid": os.getpid(), "start_ticks": ticks, "boot_id": boot, "token": token}, stream)
    except (OSError, IndexError) as error:
        sys.stderr.write("dev-build: process group not recorded (%s); an interrupted controller cannot reap it\n" % error)
for each in (signal.SIGPIPE, signal.SIGXFSZ):
    signal.signal(each, signal.SIG_DFL)
try:
    os.execvp(argv[0], argv)
except OSError as error:
    sys.stderr.write("dev-build: cannot run %s: %s\n" % (argv[0], error))
    sys.exit(127)
'''
REAP_SCRIPT = r'''import json, os, signal, sys
path = sys.argv[1]
def refuse(why):
    print("refused: " + why)
    sys.exit(4)
def facts(pid):
    """(state, pgrp, start ticks) of a pid, or None once it is gone."""
    try:
        with open("/proc/%d/stat" % pid) as stream:
            fields = stream.read().rsplit(")", 1)[-1].split()
        return fields[0], int(fields[2]), fields[19]
    except (OSError, ValueError, IndexError):
        return None
try:
    with open(path) as stream:
        record = json.load(stream)
    pgid, ticks, token = int(record["pgid"]), str(record["start_ticks"]), str(record["token"])
except (OSError, ValueError, KeyError, TypeError) as error:
    print("refused: no verifiable process group recorded (%s: %s)" % (type(error).__name__, error))
    sys.exit(3)
if pgid <= 1 or pgid == os.getpgid(0) or not ticks or not token:
    refuse("%d is not a command's process group" % pgid)
# A pid means nothing across a reboot, so the boot is part of the
# identity, never optional: a record whose boot is null, empty, missing
# or not a string (GROUP_SCRIPT writes null when its boot read fails),
# or a boot unreadable here, cannot be compared and is a refusal that
# keeps the record (review 73aef07f P2).
recorded = record.get("boot_id")
if not isinstance(recorded, str) or not recorded.strip():
    refuse("group %d's record carries no boot identity (%r): it cannot be proven this boot's" % (pgid, recorded))
try:
    with open("/proc/sys/kernel/random/boot_id") as stream:
        boot = stream.read().strip()
except OSError as error:
    refuse("this boot's identity is unreadable (%s): group %d cannot be proven this boot's" % (error, pgid))
if not boot or boot != recorded.strip():
    refuse("group %d was recorded under boot %s and this is boot %s" % (pgid, recorded, boot or "unknown"))
def carries(pid):
    """Whether pid's environment holds this group's token; None once it is gone."""
    try:
        with open("/proc/%d/environ" % pid, "rb") as stream:
            return ("DEV_BUILD_GROUP=" + token).encode() in stream.read().split(b"\0")
    except FileNotFoundError:
        return None
    except OSError:
        return False
leader = facts(pgid)
if leader is not None:
    if leader[1] != pgid:
        refuse("pid %d no longer leads group %d (it is in group %d)" % (pgid, pgid, leader[1]))
    if leader[2] != ticks:
        refuse("pid %d started at tick %s, not the recorded leader's %s: it is another process" % (pgid, leader[2], ticks))
    # Ticks are 10 ms apart; the token tells two processes in one apart.
    # A zombie's environment reads empty, and its pid and ticks are its own.
    if leader[0] not in ("Z", "X") and carries(pgid) is False:
        refuse("pid %d does not carry group %d's token: it is another process" % (pgid, pgid))
else:
    marked, unmarked = [], []
    for name in os.listdir("/proc"):
        if not name.isdigit() or int(name) == os.getpid():
            continue
        member = facts(int(name))
        if member is None or member[1] != pgid or member[0] in ("Z", "X"):
            continue
        mark = carries(int(name))
        if mark is not None:
            (marked if mark else unmarked).append(int(name))
    if unmarked:
        refuse("group %d's leader is gone and pid(s) %s in it do not carry its token" % (pgid, sorted(unmarked)))
    if not marked:
        print("gone: group %d had already exited" % pgid)
        os.unlink(path)
        sys.exit(0)
try:
    os.killpg(pgid, signal.SIGTERM)
    print("sent: SIGTERM to group %d" % pgid)
except ProcessLookupError:
    print("gone: group %d had already exited" % pgid)
os.unlink(path)
'''
DROP_SCRIPT = r'''import os, sys
try:
    os.unlink(sys.argv[1])
except FileNotFoundError:
    pass
'''


def grouped_argv(path, argv):
    """The worker argv that runs `argv` as its own process group, its pgid at `path`."""
    return ["/usr/bin/python3", "-I", "-c", GROUP_SCRIPT, str(path), *argv]


def reap_worker_group(session, path, transport):
    """One bounded SIGTERM to the group an interrupted command left (D2).

    `sent` and `gone` are the reaper's own answers; a refusal is any other
    exit, and a transport that fails or times out leaves it `unproven`."""
    try:
        result = worker_exec(session, ["/usr/bin/python3", "-I", "-c", REAP_SCRIPT, str(path)], b"",
                             lambda argv, stdin: transport(argv, stdin, timeout=REAP_TIMEOUT))
    except (subprocess.TimeoutExpired, OSError, ValueError, RuntimeError) as error:
        return {"worker_reap": "unproven", "worker_reap_answer": str(error)}
    said = (result.stdout + result.stderr).decode("utf-8", "replace").strip()[:1000]
    word = said.split(":", 1)[0]
    return {"worker_reap": word if result.returncode == 0 and word in ("sent", "gone") else "refused",
            "worker_reap_answer": said or "exit %d" % result.returncode}


def drop_worker_group(session, path, transport):
    """Remove an observed command's group record (review 52e8404a P2).

    Its terminal is published, so no reap can follow; a record left behind
    only names a pid the worker may hand to someone else. A record this
    cannot remove is said, never fatal: the command's result stands, and
    a later reap still verifies the group before it signals."""
    try:
        result = worker_exec(session, ["/usr/bin/python3", "-I", "-c", DROP_SCRIPT, str(path)], b"",
                             lambda argv, stdin: transport(argv, stdin, timeout=REAP_TIMEOUT))
        if result.returncode == 0:
            return
        why = (result.stdout + result.stderr).decode("utf-8", "replace").strip()[:200] or "exit %d" % result.returncode
    except (subprocess.TimeoutExpired, OSError, ValueError, RuntimeError) as error:
        why = str(error)
    print("dev-build: process-group record %s not removed (%s); a reap verifies the group before it signals"
          % (path, why), file=sys.stderr)


def observed_exec(session, argv, stdin, transport, inspect, record, group=False):
    receipt = {"id": uuid.uuid4().hex, "session": asdict(session), "argv": argv, "completion": "unproven",
               "controller": controller_identity()}
    if group:
        receipt["worker_group"] = str(WORKER_GROUPS / ("exec-%s.pgid" % receipt["id"]))
    result = None
    in_transport = False
    try:
        inspect(session)
        receipt["started_at"] = utc_now()
        record({**receipt, "completion": "started"})
        in_transport = True
        result = worker_exec(session, grouped_argv(receipt["worker_group"], argv) if group else argv,
                             stdin, transport)
        in_transport = False
        receipt.update(exit=result.returncode,
                       stdout_base64=base64.b64encode(result.stdout).decode("ascii"),
                       stderr_base64=base64.b64encode(result.stderr).decode("ascii"))
        inspect(session)
        # The trusted transport's exit, never a worker envelope, says
        # whether execution completed. Nonzero is still completed FAIL.
        receipt["completion"] = "observed"
    except Interrupted as error:
        # D2: never trust a worker-side exit; a lost run is run again.
        # An interruption after the transport returned keeps the exit it
        # returned, beside the identity recheck it never finished.
        receipt.update(completion="interrupted", signal=signal.Signals(error.signum).name,
                       outcome="unknown" if in_transport or result is not None else "not-run")
        if in_transport:
            receipt.update(error="%s mid-command; outcome unknown" % error,
                           stdout_base64=base64.b64encode(error.stdout or b"").decode("ascii"),
                           stderr_base64=base64.b64encode(error.stderr or b"").decode("ascii"))
            if group:
                # Before the terminal is published, which never replaces a
                # record; both signals are ignored by now, so it is bounded
                # only by REAP_TIMEOUT, and a SIGKILL during it reads `lost`.
                receipt.update(reap_worker_group(session, receipt["worker_group"], transport))
        elif result is None:
            receipt["error"] = "%s before the transport started; nothing executed" % error
        else:
            receipt["error"] = "%s after the transport returned; identity recheck unfinished" % error
        raise
    except subprocess.TimeoutExpired as error:
        receipt.update(error="transport timed out; outcome unknown",
                       stdout_base64=base64.b64encode(error.stdout or b"").decode("ascii"),
                       stderr_base64=base64.b64encode(error.stderr or b"").decode("ascii"))
        raise
    except (ValueError, RuntimeError, OSError) as error:
        receipt["error"] = str(error)
        raise
    finally:
        # Even a failed identity recheck cannot erase returned output.
        receipt["completed_at"] = utc_now()
        with deferred_interruptions():
            record(receipt)
    # Only an observed command reaches here; every other end re-raised.
    if group:
        drop_worker_group(session, receipt["worker_group"], transport)
    return result


def exec_state(started, terminal, here, ticks_of=process_start_ticks):
    """One exec's state (design 141be047 D4).

    A terminal record says what it says: `observed` (with the transport's
    exit), `interrupted`, or `unproven`. A started record with none is
    `active` while its controller is visibly the same live process — same
    boot, same pid namespace, same pid and start ticks — and `lost` once it
    cannot be: a reboot, or that pid gone or reused. Neither is a pass.
    Another pid namespace's processes cannot be seen from here, so a
    started record from one is `unjudged`, never called lost while it may
    still be running: the item asks that a command not be re-run merely
    because observation disappeared.
    """
    if terminal is not None:
        completion = terminal.get("completion")
        return completion if completion in ("observed", "interrupted") else "unproven"
    controller = started.get("controller") or {}
    if not controller.get("boot_id") or not here.get("boot_id"):
        return "unjudged"
    if controller["boot_id"] != here["boot_id"]:
        return "lost"
    if not controller.get("pid_namespace") or controller["pid_namespace"] != here.get("pid_namespace"):
        return "unjudged"
    if not controller.get("start_ticks"):
        return "unjudged"
    return "active" if ticks_of(controller.get("pid")) == controller["start_ticks"] else "lost"


def run_worker_claims(root, run, *, limit=None):
    """The run's intent, re-admissions and admitted binding, when present."""
    claims = run_worker_chain(root, run, limit=limit)
    with contextlib.suppress(FileNotFoundError):
        claims.append(load_record(run_worker_path(root, run), limit=limit))
    return claims


def run_sessions(root, run):
    """Every worker a run has held: its intent, re-admissions and admission."""
    sessions = [claim.get("session") for claim in run_worker_claims(root, run)]
    return sorted({s for s in sessions if isinstance(s, str) and re.fullmatch(r"dev-build-[0-9a-f]{16}", s)})


def output_digest(record, stream):
    raw = base64.b64decode(record.get(stream + "_base64") or "")
    return hashlib.sha256(raw).hexdigest(), len(raw)


def receipt_archive_module():
    path = Path(__file__).resolve().with_name("receipt-archive.py")
    spec = importlib.util.spec_from_file_location("receipt_archive", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def dev_seed_module():
    path = Path(__file__).resolve().with_name("dev-seed.py")
    spec = importlib.util.spec_from_file_location("dev_seed", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def seed_verb(args, root):
    """`seed`: one compiled main, its clone's timing, or what either says (dev-seed.py)."""
    module, factory = dev_seed_module(), sys.modules[__name__]
    if args.act == "read":
        return module.read(factory, root, args.subject, kube)
    config = load_record(Path(__file__).resolve().parents[2] / "config.json")
    act = module.build if args.act == "build" else module.prove
    return act(factory, root, args.subject, config, check_hosts(door_read), kube)


def plan_exec_roll_up(root, run, read, now):
    """Read the one-run exec archive plan for design bb3b00c6 Q1.

    `read` is the authoritative jobs GET port (status and decoded body).
    Closure, independent of outcome, is the age basis. A plan is evidence
    for a future copy; it grants no authority to change a source path.
    """
    closure, owners = closed_run_owners(root, run, read, now)
    root = Path(root)
    sessions = sorted(owners)
    archive = receipt_archive_module()
    if archive.lookup_records(root, run, sessions):
        raise ValueError("a verified archive already exists for this run; reconcile before planning another copy")
    members = archive.plan_flat_records(root, run, sessions)
    month = closure["closed_at"][:7]
    return {"run": run, **closure,
            "archive": str(root / "archive" / month / (run + ".tar.gz")),
            "source_bytes": sum(member["identity"][0] for member in members), "members": members}


def closure_receipt(read, run):
    """(closure, instant) off the jobs service's receipt for `run`, or ValueError.

    Design c70e1f02 Q1 (David, 2026-12-14): the seven days run from the
    server-recorded instant of the transition into the run's current closed
    interval. Only the service judges that, from the row, the log and the
    outbox as of one instant (GET /api/agent-runs/{id}/closure, boss-jobs
    agent_runs/closure.rs, backlog 76754cd7). Nothing here derives it again:
    not from the per-job history page, whose rows name no version of the run
    (review e94afb61 F2), and not from metadata.closed_at or closed_on,
    which any writer of the run can set (review ec13c939 F1).

    Every other answer is a refusal, and a refusal keeps the flat receipts:
    an HTTP error, as from a service without the door; a body that is not
    this run's receipt; one whose fields are not what the service serves;
    and `ineligible`, with the service's own reason. Of those,
    version_unmatched can be a change still in the outbox, so it says that
    a later pass may find the closure established.
    """
    status, answer = read("/api/agent-runs/%s/closure" % run)
    if status != 200:
        raise ValueError("the owning run's closure read answered HTTP %s" % status)
    if not isinstance(answer, dict) or answer.get("run") != run:
        raise ValueError("the owning run's closure read returned no closure receipt for this run")
    reason = answer.get("reason")
    if answer.get("evidence") == "ineligible":
        raise ValueError("the jobs service finds the owning run ineligible (%s: %s)%s" % (
            reason, answer.get("detail"),
            "; a later pass may find it established" if reason == "version_unmatched" else ""))
    version, closure = answer.get("run_version"), answer.get("closure")
    if (answer.get("evidence") != "established" or reason is not None
            or not isinstance(version, str) or not re.fullmatch(r"[0-9a-f]{64}", version)
            or not isinstance(closure, dict) or not isinstance(closure.get("closing_event"), str)
            or not canonical_run(closure["closing_event"])):
        raise ValueError("the owning run's closure receipt is malformed")
    instant = audited_instant(closure.get("closed_at"))
    return {"closed_at": closure["closed_at"], "closing_event": closure["closing_event"],
            "run_version": version}, instant


def audited_instant(text):
    """The receipt's UTC instant, rounded up to the microsecond, or ValueError."""
    stamp = re.fullmatch(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.(\d{1,9}))?(?:Z|\+00:00)", text) \
        if isinstance(text, str) else None
    if not stamp:
        raise ValueError("the owning run's audited transition has no precise UTC instant")
    instant = datetime.datetime.fromisoformat(text)
    # The server can record nanoseconds. Round toward later closure so the
    # microsecond clock cannot cross the boundary before the recorded time.
    if (stamp[1] or "")[6:].strip("0"):
        instant += datetime.timedelta(microseconds=1)
    return instant


def closed_run_owners(root, run, read, now):
    """(closure, {session: owner record}) of a run closed seven days, or ValueError.

    `closure` is what the service's receipt established: the instant the age
    was measured from, `closed_at`, its event, `closing_event`, and the
    version of the run it describes, `run_version` (closure_receipt). The
    packet is read between two receipts that must be equal, so the version
    they name is the one it was read at. The service serves the digest for
    that comparison; computing it here would spell its encoding twice.
    """
    if not isinstance(run, str) or not canonical_run(run):
        raise ValueError("exec roll-up requires a canonical run id")
    receipt = closure_receipt(read, run)
    status, packet = read("/api/jobs/" + run)
    if status != 200:
        raise ValueError("the owning run read answered HTTP %s" % status)
    if (not isinstance(packet, dict) or packet.get("id") != run
            or packet.get("kind") != "agent-run" or packet.get("partition") != "real"):
        raise ValueError("the owning run read did not return the real agent-run packet")
    if packet.get("status") != "closed":
        raise ValueError("the owning run is not closed")
    if closure_receipt(read, run) != receipt:
        raise ValueError("the owning run changed while it was read; a later pass judges it again")
    closure, closed = receipt
    if now.tzinfo is None or now.utcoffset() is None or now - closed < datetime.timedelta(days=7):
        raise ValueError("the owning run has not been closed for seven days on the supplied clock")

    root = Path(root)
    record_limit = 65536
    try:
        claims = run_worker_claims(root, run, limit=record_limit)
    except OSError as error:
        raise ValueError("cannot read the controller worker claims for %s: %s" % (run, error)) from error
    if not claims:
        raise ValueError("the owning run has no recorded controller sessions")

    owners = {}
    for claim in claims:
        if not isinstance(claim, dict):
            raise ValueError("the controller worker claim is not a record")
        session, local_root = claim.get("session"), claim.get("local_root")
        if (claim.get("run") != run or not isinstance(session, str)
                or not re.fullmatch(r"dev-build-[0-9a-f]{16}", session)
                or not isinstance(local_root, str) or not Path(local_root).is_absolute()):
            raise ValueError("the controller worker claim does not bind a session and workspace to this run")
        expected = {"run": run, "session": session, "local_root": local_root}
        if owners.setdefault(session, expected) != expected:
            raise ValueError("the controller worker claims disagree on the workspace for %s" % session)

    for session, expected in owners.items():
        path = root / (session + ".run-owner.json")
        try:
            owner = load_record(path, limit=record_limit)
        except OSError as error:
            raise ValueError("cannot read controller owner record %s: %s" % (path, error)) from error
        if owner != expected:
            raise ValueError("the controller owner record does not bind %s to this run" % session)
    return closure, owners


# One exec roll-up at a time over a store. The kernel drops a dead pass's
# lock, so a pass that holds it knows no other copy or release is live.
EXEC_ROLL_UP_LOCK = "exec-roll-up.lock"


def store_space(root):
    """What df would say of the store's volume: free bytes and free inodes."""
    info = os.statvfs(root)
    return {"bytes_free": info.f_bavail * info.f_frsize, "inodes_free": info.f_favail}


def roll_up_exec_receipts(root, run, read, now):
    """One closed run's flat exec receipts: archived, verified, then released.

    Design bb3b00c6 car 3, the exec half (Q1 answered yes by David,
    2026-12-09): seven days after its run closed, whatever the outcome, a
    run's exec receipts leave the flat store once one verified archive per
    run holds them, and `dev-build receipt --run` reads them there
    (c1da9891). The plan (plan_flat_records) witnesses every pair; the copy
    is the existing archive(), whose result must be complete, confirmed at
    its path and durable; the archive is then synced with its whole path,
    read back through the reader's own lookup_records() (durable_archive)
    and must hold exactly the planned bytes; the run is judged again
    (the same version of it, closed by the same event, with the same
    owners); and only then is anything released. A pass whose archive already stands (one killed after
    its copy) resumes at that sync, and is judged against the archive.

    Nothing a live worker or binding needs is released (ca0349c1). Per
    session, under that session's publication lock, never waited on:
    the worker must have retirement requested, which disables execution;
    its run-owner record must still bind it to this run (an adopted
    session belongs to its new run); and its flat exec records must be
    exactly the archived ones, so an exec published after the copy keeps
    the whole session. Each original goes only while its bytes equal the
    archived bytes and its path still names the file read. Run-owner,
    worker intent, claim, binding and retirement records are never touched:
    run_sessions() and lookup_records() read them.

    Returns what was released, retained (with why) and absent, and df
    before and after. A refusal before any unlink releases nothing and
    says which archive stands; a failed directory sync after an unlink
    names the released originals.
    """
    root = Path(root)
    try:
        with controller_lock(root / EXEC_ROLL_UP_LOCK, wait=False):
            return roll_up_exec_held(root, run, read, now)
    except BlockingIOError as error:
        raise ValueError("another exec roll-up holds %s; nothing copied or released"
                         % (root / EXEC_ROLL_UP_LOCK)) from error


def roll_up_exec_held(root, run, read, now):
    archive = receipt_archive_module()
    disk = store_space(root)
    closure, owners = closed_run_owners(root, run, read, now)
    sessions = sorted(owners)
    dest = root / "archive" / closure["closed_at"][:7] / (run + ".tar.gz")
    receipt = {"action": "none", "run": run, **closure, "archive": None, "sha256": None,
               "resumed": False, "released": [], "retained": [], "absent": [],
               "disk_before": disk, "disk_after": disk}
    if archive.lookup_records(root, run, sessions):
        archived = durable_archive(archive, root, run, sessions, dest)
        receipt.update(resumed=True, archive=str(dest))
    else:
        members = archive.plan_flat_records(root, run, sessions)
        for directory in (root / "archive", dest.parent):
            with contextlib.suppress(FileExistsError):
                directory.mkdir(mode=0o700)
        answer = archive.archive(root, run, dest, lambda: exec_receipts(root, run))
        receipt.update(archive=answer["artifact"], sha256=answer["sha256"])
        if (not answer["complete"] or answer["identity"] != "confirmed" or answer["durable"] is not True
                or answer["post_publication_errors"]):
            raise ValueError("the archive at %s is not complete, confirmed and durable (%s); it stands and "
                             "no original was released" % (dest, json.dumps(answer, sort_keys=True)))
        archived = durable_archive(archive, root, run, sessions, dest)
        planned = {member["path"]: member["sha256"] for member in members}
        if {str(path): archive.sha256(raw) for path, raw in archived.items()} != planned:
            raise ValueError("the archive at %s, read back by the receipt reader, does not hold exactly "
                             "the planned originals; it stands and no original was released" % dest)
        receipt["action"] = "archived"
    try:
        if closed_run_owners(root, run, read, now) != (closure, owners):
            raise ValueError("the run, its closure or its sessions changed while it was archived")
    except (OSError, ValueError) as error:
        raise ValueError("%s; the archive stands and no original was released" % error) from error

    names = {}
    for path in archived:
        names.setdefault(path.name.partition(".exec-")[0], []).append(path.name)
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        for session in sessions:
            held = sorted(names.get(session, ()))
            if held:
                release_session_execs(root, directory, session, owners[session], held, archived, receipt)
        try:
            os.fsync(directory)
        except OSError as error:
            raise ValueError("the store's directory sync failed after release: %s; the archive %s holds every "
                             "released original; receipt %s" % (error, receipt["archive"],
                                                                json.dumps(receipt, sort_keys=True))) from error
    finally:
        os.close(directory)
    if receipt["released"]:
        receipt["action"] = "released"
    try:
        receipt["disk_after"] = store_space(root)
    except OSError as error:
        # The originals are already unlinked: the receipt outlives this read.
        receipt["disk_after"] = {"unread": str(error)}
    return receipt


class JobsUnanswered(RuntimeError):
    """BOSS did not answer a pass's read, so the pass judges nothing more.

    Not a ValueError: a run's refusal is one, and an outage says nothing
    about the run it was met on.
    """


def jobs_get(api_path):
    """(HTTP status, decoded body or None) off the generation's own door.

    boss-api prints the body on stdout and `HTTP:<code>` on stderr. No such
    line is no answer, which is status 0 whatever stdout holds.
    """
    answer = door_read(api_path)
    codes = re.findall(rb"^HTTP:(\d{3})\s*$", answer.stderr or b"", re.MULTILINE)
    if not codes:
        return 0, None
    try:
        return int(codes[-1]), json.loads(answer.stdout)
    except ValueError:
        return int(codes[-1]), None


def utc_clock():
    return datetime.datetime.now(datetime.timezone.utc)


def roll_up_candidates(root, now):
    """(runs oldest first, sessions too young, sessions no run owns) of the store.

    One scan names every session that still has a flat exec receipt, so a run
    whose receipts all left is not asked about again, and one whose release
    was cut short is. A session's owner record is written when a run takes
    the worker, so a record younger than seven days belongs to a run that
    cannot have been closed for seven: it costs no read of BOSS. The age only
    orders and skips; whether a run may go is closed_run_owners' judgement.
    """
    sessions = {path.name.partition(".exec-")[0] for path in store_entries(root, "dev-build-*.exec-*.json")}
    runs, young, unowned = {}, 0, 0
    oldest_open = (now - datetime.timedelta(days=7)).timestamp()
    for session in sorted(sessions):
        path = root / (session + ".run-owner.json")
        try:
            written, run = path.stat().st_mtime, load_record(path, limit=65536).get("run")
        except (OSError, ValueError, AttributeError):
            unowned += 1
            continue
        if not isinstance(run, str) or not canonical_run(run):
            unowned += 1
        elif written > oldest_open:
            young += 1
        else:
            runs[run] = min(written, runs.get(run, written))
    return sorted(runs, key=lambda run: (runs[run], run)), young, unowned


def roll_up_line(act, root, run, read, now):
    """One run's answer, with counts where the archive's manifest has the names."""
    if act == "plan":
        plan = plan_exec_roll_up(root, run, read, now)
        return {"run": run, "closed_at": plan["closed_at"], "archive": plan["archive"],
                "files": len(plan["members"]), "source_bytes": plan["source_bytes"]}
    receipt = roll_up_exec_receipts(root, run, read, now)
    kept = collections.Counter(row["reason"] for row in receipt["retained"])
    return {**receipt, "released": len(receipt["released"]), "absent": len(receipt["absent"]),
            "retained": dict(kept)}


def roll_up_verb(args, root):
    """`roll-up plan|release`: one bounded pass of design bb3b00c6's exec half.

    Backlog ca0349c1: roll_up_exec_receipts had no caller, so the flat store
    kept growing; on 2026-12-31 it held 731,996 entries and one cold scan of
    it took 20 to 28 s, near the 30 s the reclaim's worker inventory has.
    `plan` writes nothing. `release` archives and then unlinks, run by run,
    under every check of that function. Each run answers on its own line as it
    ends, so a pass that is cut short leaves what it did; the last line is
    the pass. A run that is refused keeps its receipts and says why, and the
    pass goes on. When BOSS does not answer, the pass ends there, exit 75.
    `next` is the first run this pass did not try, the --from of a following
    one, and null once every candidate has been tried. It is never the last
    one tried: that run may have left the candidates.
    """
    if args.runs < 1 or args.seconds < 0:
        raise ValueError("--runs takes at least 1 and --seconds at least 0")
    now, began = utc_clock(), time.monotonic()
    candidates, young, unowned = roll_up_candidates(root, now)
    if args.start and args.start not in candidates:
        raise ValueError("--from %s is no candidate now; start again without it" % args.start)
    waiting = candidates[candidates.index(args.start):] if args.start else candidates
    asked = {"tried": 0, "refused": 0, "released": 0}

    def read(path):
        # A door that times out or cannot start is silence, never the run's own
        # refusal, which is what the pass's catch below makes of either error.
        try:
            status, body = jobs_get(path)
            said = "HTTP %s" % status
        except (OSError, subprocess.TimeoutExpired) as error:
            status, body, said = 0, None, "nothing (%s)" % error
        if status in (0, 401, 403) or status >= 500:
            raise JobsUnanswered("BOSS answered %s to %s; the pass ends, %d run(s) tried and %d receipt(s) "
                                 "released before it" % (said, path, asked["tried"], asked["released"]))
        return status, body

    for run in waiting:
        if asked["tried"] == args.runs or time.monotonic() - began >= args.seconds:
            break
        try:
            line = roll_up_line(args.act, root, run, read, now)
            asked["released"] += line.get("released", 0)
        except (OSError, ValueError, subprocess.TimeoutExpired) as error:
            line = {"run": run, "refused": str(error)[:2000]}
            asked["refused"] += 1
        except Interrupted as error:
            # No command's receipt says this, so cli()'s sentence would be false.
            print("dev-build: roll-up INTERRUPTED — %s, at run %s; every original it released is in that run's "
                  "archive, and a later pass resumes there" % (error, run), file=sys.stderr)
            return 128 + error.signum
        asked["tried"] += 1
        print(json.dumps(line), flush=True)
    left = waiting[asked["tried"]:]
    print(json.dumps({"pass": args.act, "candidates": len(candidates), **asked, "next": left[0] if left else None,
                      "too_young": young, "unowned_sessions": unowned,
                      "seconds": round(time.monotonic() - began, 1), "disk": store_space(root)}), flush=True)
    return 0


def durable_archive(archive, root, run, sessions, dest):
    """The run's archived records, read once `dest` and its path are synced.

    Review cd932f4c F1 (2026-12-14): a readable archive is not a durable one.
    A pass killed at its link, or whose directory sync failed, leaves a whole
    archive under a name a crash can still lose, while the originals' removals
    survive it. So a copy and a resume both come through here: sync the file
    and every directory that names it, up to the store (a killed pass may have
    made those too), then read it, and refuse unless the file synced is the
    one still at its path. It stays open, so its inode cannot be reused.
    """
    try:
        fd = os.open(dest, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        try:
            os.fsync(fd)
            for directory in (dest.parent, root / "archive", root):
                fsync_directory(directory)
            records = archive.lookup_records(root, run, sessions)
            if not os.path.samestat(os.fstat(fd), os.lstat(dest)):
                raise ValueError("another file took its path while it was synced")
        finally:
            os.close(fd)
    except (OSError, ValueError) as error:
        raise ValueError("the archive at %s cannot be confirmed durable: %s; no original was released"
                         % (dest, error)) from error
    return records


def fsync_directory(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def release_session_execs(root, directory, session, owner, held, archived, receipt):
    """Release one session's archived exec originals, or keep them all with why."""
    def keep(reason, names=held):
        receipt["retained"].extend({"name": name, "reason": reason} for name in names)
    if not retirement_requested(root, session):
        return keep("worker %s has no retirement requested, so it may still execute" % session)
    try:
        with receipt_publication_lock(root, session, wait=False):
            try:
                if load_record(root / (session + ".run-owner.json"), limit=65536) != owner:
                    return keep("the run-owner record of %s no longer binds it to this run" % session)
                prefix = session + ".exec-"
                flat = {entry.name for entry in store_entries(root, prefix + "*.json")}
            except (OSError, ValueError) as error:
                return keep("the session could not be judged under its lock: %s" % error)
            fresh = sorted(flat - set(held))
            if fresh:
                return keep("%s was published and is not in the archive" % fresh[0])
            for name in held:
                if name not in flat:
                    receipt["absent"].append(name)
                    continue
                why = release_original(directory, name, archived[root / name])
                if why is None:
                    receipt["released"].append(name)
                else:
                    keep(why, [name])
    except BlockingIOError:
        keep("a writer holds the session's publication lock")


def release_original(directory, name, expected):
    """Unlink `name` when it is still exactly the archived bytes; else why not."""
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    except OSError as error:
        return "the original cannot be opened: %s" % error
    try:
        with os.fdopen(fd, "rb") as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
                return "the original's ownership or mode is unsafe"
            raw = stream.read(len(expected) + 1)
            after = os.fstat(stream.fileno())
        last = os.lstat(name, dir_fd=directory)
        if raw != expected:
            return "the original differs from its archived bytes"
        if (after.st_ino, after.st_size, after.st_mtime_ns, after.st_ctime_ns) != \
                (info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns) \
                or (last.st_dev, last.st_ino) != (info.st_dev, info.st_ino):
            return "the original's path changed while it was read"
        os.unlink(name, dir_fd=directory)
    except OSError as error:
        return "the original was not released: %s" % error
    return None


def exec_receipts(root, run, head=None, argv_prefix=(), here=None, ticks_of=process_start_ticks):
    """The run's exec receipts, newest first, each judged by exec_state (D4).

    `head` keeps only records naming that head (D3), so a receipt for one
    tree never answers for another; `argv_prefix` keeps only commands the
    caller typed with that prefix. Records written before D3 name no head
    and no caller argv, so either filter leaves them out.
    """
    here = controller_identity() if here is None else here
    prefix = list(argv_prefix)
    sessions = run_sessions(root, run)
    flat = {session: list(store_entries(root, session + ".exec-*.json")) for session in sessions}
    archive = receipt_archive_module()
    # Publication precedes removal. Check archives after the flat census so
    # a name removed before the census is still found. A flat name can also
    # disappear between the census and its open; look once more in that case.
    archived = archive.lookup_records(root, run, sessions)
    rechecked_archive = bool(archived)

    def read(path):
        nonlocal archived, rechecked_archive
        try:
            return load_record(path)
        except FileNotFoundError:
            if not rechecked_archive:
                rechecked_archive = True
                archived = archive.lookup_records(root, run, sessions)
            if path not in archived:
                raise
            return json.loads(archived[path])

    rows = []
    for session in sessions:
        named = session + ".exec-"
        paths = {}
        for path in (*flat[session], *(path for path in archived if path.name.startswith(named))):
            stem = path.name[len(named):].removesuffix(".json")
            phase = "started" if stem.endswith(".started") else "terminal"
            paths.setdefault(stem.removesuffix(".started"), {})[phase] = path
        for exec_id, pair in paths.items():
            row = {"id": exec_id, "session": session, "state": None, "exit": None,
                   "started_record": str(pair["started"]) if "started" in pair else None,
                   "terminal_record": str(pair["terminal"]) if "terminal" in pair else None}
            try:
                started = read(pair["started"]) if "started" in pair else None
                terminal = read(pair["terminal"]) if "terminal" in pair else None
                facts = terminal or started
                if any(r is not None and r.get("id", exec_id) != exec_id for r in (started, terminal)):
                    raise ValueError("a record's id differs from its name")
                if head is not None and facts.get("head") != head:
                    continue
                if prefix and (facts.get("caller_argv") or [])[:len(prefix)] != prefix:
                    continue
                row["state"] = exec_state(started or {}, terminal, here, ticks_of)
                row.update({key: facts.get(key) for key in ("run", "head", "admitted_head", "argv", "caller_argv",
                                                            "started_at", "completed_at", "signal", "outcome", "error")})
                if terminal is not None:
                    if row["state"] == "observed":
                        row["exit"] = terminal.get("exit")
                    for stream in ("stdout", "stderr"):
                        row[stream + "_sha256"], row[stream + "_bytes"] = output_digest(terminal, stream)
            except archive.Refused:
                raise
            except (OSError, ValueError, TypeError, AttributeError) as error:
                row.update(state="unproven", error="record unreadable: %s" % error)
            rows.append(row)
    return sorted(rows, key=lambda r: r.get("started_at") or r.get("completed_at") or "", reverse=True)


def bound_exec(binding, session, argv, stdin, transport, inspect, record, group=False):
    """Keep a checkout expiry after the initial check actionable, without retry.

    A command may already have run before its final identity check failed.
    Preserve its receipt and original cause; never replay that command.
    `group` runs it as a process group an interruption reaps (40517105 D2).
    """
    try:
        return observed_exec(session, argv, stdin, transport, inspect, record, group=group)
    except (ValueError, RuntimeError, OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
        if binding is not None and binding.get("local_root") == "/work/boss":
            advice = ""
            try:
                read = lambda command: kube_json(command, transport=lambda native: transport(native, None), record=record)
                if checkout_renewal_needed(session, read):
                    advice = "; supported renewal door: %s from /work/boss" % CHECKOUT_RENEWAL_DOOR
            except (ValueError, RuntimeError, OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as observation:
                advice = "; renewal eligibility unread: %s" % observation
            raise RuntimeError("checkout worker %s failed; command was not retried%s; %s" %
                               (session.job, advice, error)) from error
        raise


def checkout_renewal_needed(session, read):
    """Name the renewal door only when a native observation says it helps."""
    listing = read(["get", "jobs", "--field-selector", "metadata.name=" + session.job])
    if (not isinstance(listing, dict) or listing.get("kind") not in ("List", "JobList") or
            not isinstance(listing.get("items"), list) or listing.get("metadata", {}).get("continue")):
        raise ValueError("incomplete native checkout observation")
    jobs = listing["items"]
    if len(jobs) > 1:
        raise ValueError("ambiguous native checkout identity")
    if jobs:
        job = jobs[0]
        meta = job.get("metadata", {})
        if (meta.get("name"), meta.get("namespace"), meta.get("uid")) != (session.job, "boss-dev", session.job_uid):
            raise ValueError("native checkout identity changed")
        return any(c.get("type") == "Failed" and c.get("status") == "True" and c.get("reason") == "DeadlineExceeded"
                   for c in job.get("status", {}).get("conditions", []))
    control = read(["get", "deployment", "boss-dev"])
    meta = control.get("metadata", {})
    if (control.get("kind") != "Deployment" or meta.get("name") != "boss-dev" or
            meta.get("namespace") != "boss-dev" or not meta.get("uid")):
        raise ValueError("native checkout connection positive control failed")
    return True


def kube(argv, stdin=None, timeout=None, run=captured_run):
    # This binary is installed into the published control generation;
    # PATH and worker caches cannot replace it.
    binary = Path(__file__).resolve().parents[2] / "bin/kubectl"
    if timeout is None:
        timeout = 86400 if argv[:1] == ["exec"] else 120
    return run([str(binary), "--namespace=boss-dev", *argv],
                          input=stdin, capture_output=True, timeout=timeout, check=False)


class ReadFailed(RuntimeError):
    """A Kubernetes read that answered nonzero, carrying what it said."""

    def __init__(self, message, stderr):
        super().__init__(message)
        self.stderr = stderr


def transient_read(error):
    """Whether a failed READ may be read again (design 4e79c324 D6)."""
    if isinstance(error, subprocess.TimeoutExpired):
        return True
    return isinstance(error, ReadFailed) and TRANSIENT_READ.search(error.stderr or b"") is not None


def kube_json(argv, transport=kube, record=None):
    receipt = {"argv": [*argv, "-o", "json"], "completion": "unproven"}
    try:
        out = transport(receipt["argv"])
        receipt.update(exit=out.returncode, completion="observed",
                       stdout_base64=base64.b64encode(out.stdout).decode("ascii"),
                       stderr_base64=base64.b64encode(out.stderr).decode("ascii"))
        if out.returncode:
            sys.stderr.buffer.write(out.stderr)
            raise ReadFailed("Kubernetes read failed; full observation retained, no local fallback", out.stderr)
        return json.loads(out.stdout)
    except subprocess.TimeoutExpired as error:
        receipt.update(error="Kubernetes observation timed out; outcome unknown",
                       stdout_base64=base64.b64encode(error.stdout or b"").decode("ascii"),
                       stderr_base64=base64.b64encode(error.stderr or b"").decode("ascii"))
        raise
    finally:
        if record is not None:
            record(receipt)


def save_record(path, record):
    raw = json.dumps(record, indent=2).encode() + b"\n"
    temporary = path.with_name(".record-" + uuid.uuid4().hex)
    try:
        fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        with os.fdopen(fd, "wb") as stream:
            stream.write(raw)
            stream.flush()
            os.fsync(stream.fileno())
        # Publish only flushed bytes, without replacing an earlier
        # observation or retirement intent (dev isolation b3071bf4).
        os.link(temporary, path, follow_symlinks=False)
    finally:
        temporary.unlink(missing_ok=True)


def load_record(path, *, limit=None):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError("controller record ownership or mode is unsafe")
        if limit is None:
            return json.load(stream)
        raw = stream.read(limit + 1)
        if len(raw) > limit:
            raise ValueError("controller record exceeds read bound")
        return json.loads(raw)


def store_entries(root, pattern):
    """The paths in one store directory whose names match `pattern`, streamed.

    Never Path.glob here. On Python 3.11 it lists the WHOLE directory into
    memory before it matches a name (pathlib's _WildcardSelector), and this
    store keeps every receipt it writes: on 2026-11-09 it held 666,408
    records, one glob of it peaked at 229 MiB, and `owned-runs` — which the
    reclaim sidecar runs every pass under a 256Mi limit — reached 273 MB
    resident, so the sidecar was OOMKilled about nine times an hour and no
    pass finished for a day (backlog e71557f4). A generator, so a caller
    that filters further (owned_runs' `dev-build-*.json`, which every
    observation record also matches) keeps only what it keeps. A missing
    directory yields nothing, as Path.glob's did.
    """
    try:
        entries = os.scandir(root)
    except (FileNotFoundError, NotADirectoryError):
        return
    with entries:
        for entry in entries:
            if fnmatch.fnmatchcase(entry.name, pattern):
                yield root / entry.name


def observation_publication_order(session):
    """A comparable position only within this native Job's clock domain.

    Across controller boots, time namespaces or worker re-admissions, or
    beside legacy originals without this witness, latest is unknown.
    """
    try:
        boot_id = BOOT_ID.read_text().strip()
        time_namespace = os.readlink("/proc/self/ns/time")
        if not canonical_run(boot_id) or not re.fullmatch(r"time:\[\d+\]", time_namespace):
            return None
        # timens_offsets describes the namespace of children. Only use it
        # when it also describes this process, and require the boot's zero
        # monotonic offset so a recycled namespace inode cannot shift order.
        if os.readlink("/proc/self/ns/time_for_children") != time_namespace:
            return None
        if not re.search(r"^monotonic[ \t]+0[ \t]+0$", TIME_NAMESPACE_OFFSETS.read_text(), re.MULTILINE):
            return None
        return {"schema": 1, "job_uid": session.job_uid, "boot_id": boot_id,
                "time_namespace": time_namespace, "monotonic_ns": time.monotonic_ns()}
    except (OSError, UnicodeError):
        return None


OBSERVATION_SHARDS = "observations"


def observation_shard(root, session):
    """The private directory holding one session's observation receipts.

    Backlog ca0349c1: observe() wrote three receipts per call into the flat
    store and nothing retires them. Measured 2026-12-04 00:12Z: 333,401
    entries, 202,617 of them observations, which were 15,882 of the ~28,000
    entries written that day, and every controller scan of the store pays
    for each one. A session is the unit a run owns (its binding), so its
    shard is also the unit a reviewed retirement can later release whole.
    Receipts already in the flat store stay exactly where they are; the
    artifact inventory reads both places (dev-artifact-inventory.py).

    Held to run_verb's rule for the store itself: a directory, this uid's,
    open to nobody else. A symlink is never followed.
    """
    if not isinstance(session, str) or not re.fullmatch(r"dev-build-[0-9a-f]{16}", session):
        raise ValueError("observation shard needs a controller session name, not %r" % (session,))
    path = root
    for part in (OBSERVATION_SHARDS, session):
        path = path / part
        try:
            os.mkdir(path, 0o700)
        except FileExistsError:
            pass
        info = os.lstat(path)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError("observation shard %s is not a private controller directory" % path)
    return path


def observe(session, root=Path("/work/home/.config/boss/workers"), transport=kube, sleep=None):
    # Judged before the first read, so an unsafe shard refuses with no
    # cluster read left unrecorded.
    shard = observation_shard(root, session.job)

    def record(receipt):
        # Serialize clock sampling and publication. The position is the
        # controller's publish order, never filename or mtime order. Still
        # keep the whole native read when the ordering clock is unavailable.
        with receipt_publication_lock(root, session.job):
            path = shard / (session.job + ".observation-" + uuid.uuid4().hex + ".json")
            save_record(path, {**receipt, "publication_order": observation_publication_order(session)})

    def read(argv):
        # Every try keeps its own receipt; only a transient failure of
        # this read is tried again, and the last failure is the refusal.
        for attempt in range(1, OBSERVE_TRIES + 1):
            try:
                return kube_json(argv, transport=transport, record=record)
            except (ReadFailed, subprocess.TimeoutExpired) as error:
                if attempt == OBSERVE_TRIES or not transient_read(error):
                    raise
            (sleep or time.sleep)(OBSERVE_PAUSE)
    job = read(["get", "job", session.job])
    if worker_error(job) or job["metadata"]["uid"] != session.job_uid:
        # Backlog bdc1ae74: a worker retired under a running command read as
        # a lost Job. The intent names no requester; the run's record does.
        raise RuntimeError("worker Job changed" if not retirement_requested(root, session.job) else
                           "worker Job changed: its retirement was requested (%s); worker_host_gone or worker_terminal_cleanup "
                           "on the run names the reclaim when it asked" % (root / (session.job + ".retire-intent.json")))
    intent = load_record(root / (session.job + ".intent.json"))
    if intent["head"] != session.source_head or intent["name"] != session.job:
        raise RuntimeError("worker source binding changed")
    expected = intent["job"]["spec"]["template"]["spec"]
    if not native_job_matches(job, intent["job"]):
        raise RuntimeError("worker Job differs from recorded controller intent")
    pod = read(["get", "pod", session.pod])
    if not declared_matches(observed_pod_spec(pod["spec"]), expected):
        raise RuntimeError("worker Pod differs from recorded controller intent")
    volume = read(["get", "pvc", session.job])
    if volume["metadata"].get("deletionTimestamp") is not None or not session.volume_uid or volume["metadata"]["uid"] != session.volume_uid or not any(o.get("uid") == session.job_uid and o.get("kind") == "Job" for o in volume["metadata"].get("ownerReferences", [])):
        raise RuntimeError("private worker volume identity or lifecycle owner changed")
    error = session_error(session, pod)
    if error:
        raise RuntimeError(error)
    return pod


def launch_failure(pod, events, final=False):
    """Name why an unadmitted worker cannot become ready, or None.

    A terminated container or unplaceable storage is fatal at once; a
    pod that is merely waiting is named only once the deadline passed.
    """
    status = (pod or {}).get("status", {})
    containers = status.get("initContainerStatuses", []) + status.get("containerStatuses", [])
    for container in containers:
        ended = container.get("state", {}).get("terminated")
        if ended and (ended.get("exitCode") != 0 or container.get("name") != "published-bootstrap"):
            return "%s exited %s (%s)" % (container.get("name"), ended.get("exitCode"), ended.get("reason") or ended.get("message") or "no reason given")
    # Backlog 8fb56e63: events outlive what they describe by an hour, so
    # an attach warning is read only while no container has started; a
    # container that ran had its volume, whatever an older event said.
    started = any("running" in c.get("state", {}) or "terminated" in c.get("state", {}) for c in containers)
    for event in [] if started else events:
        if UNPLACEABLE_STORAGE in (event.get("message") or ""):
            return "storage cannot be placed: %s: %s" % (event.get("reason"), event.get("message"))
    if status.get("phase") in ("Failed", "Succeeded"):
        return "worker Pod %s before admission" % status["phase"]
    if not final:
        return None
    if pod is None:
        return "no worker Pod was created"
    # Most specific first: the scheduler's verdict, then a container's
    # own waiting reason, then the newest warning, then the generic.
    conditions = {c.get("type"): c for c in status.get("conditions", []) if c.get("status") == "False"}
    if "PodScheduled" in conditions:
        return "PodScheduled %s: %s" % (conditions["PodScheduled"].get("reason"), conditions["PodScheduled"].get("message") or "")
    for container in status.get("initContainerStatuses", []) + status.get("containerStatuses", []):
        waiting = container.get("state", {}).get("waiting") or {}
        if waiting.get("reason") not in (None, "PodInitializing", "ContainerCreating"):
            return "%s waiting: %s %s" % (container.get("name"), waiting["reason"], waiting.get("message") or "")
    warnings = [e for e in events if e.get("type") == "Warning"]
    if warnings:
        return "%s: %s" % (warnings[-1].get("reason"), warnings[-1].get("message"))
    if "Initialized" in conditions:
        return "Initialized %s: %s" % (conditions["Initialized"].get("reason"), conditions["Initialized"].get("message") or "")
    return "pod phase %s, no readiness" % status.get("phase")


# Backlog d3b42c99 (2026-11-11): a scheduler verdict that w-1 had no
# room is the one cause classed `capacity` (design 4e79c324), because it
# is the one a later try can meet differently. A volume affinity or an
# attach failure is storage (d26832f7), and stays out of this class.
# The launch can retain the scheduler's warning EVENT instead of its
# Pod condition (9478bdce); both describe the same bounded retry cause.
CAPACITY_MISS = re.compile(r"(?:PodScheduled Unschedulable|FailedScheduling): .*\bInsufficient (cpu|memory)\b")


def launch_cause_class(cause):
    """`capacity` when the recorded cause is the scheduler finding no room, else None."""
    return "capacity" if CAPACITY_MISS.match(cause or "") else None


def failure_cause_class(failure):
    """Judge old unclassified causes without rewriting their original record.

    An explicit verdict stays explicit. Only an absent/null class is
    derived from the retained cause, under the same narrow classifier.
    """
    recorded = failure.get("cause_class")
    return launch_cause_class(failure.get("cause")) if recorded is None else recorded


def capacity_witness(failure, session):
    """A failed placement attributed to this exact unassigned Pod."""
    pod = failure.get("pod_observation") or {}
    job_uid, pod_uid = failure.get("job_uid"), pod.get("uid")
    name, node = pod.get("name"), pod.get("required_node")
    if (not isinstance(job_uid, str) or not canonical_run(job_uid)
            or not isinstance(pod_uid, str) or not canonical_run(pod_uid) or pod_uid == job_uid
            or pod.get("namespace") != "boss-dev"
            or not isinstance(name, str) or not re.fullmatch(session + r"-[a-z0-9]{1,63}", name)
            or not isinstance(node, str) or not NODE_NAME.fullmatch(node)
            or "assigned_node" not in pod or pod["assigned_node"] is not None):
        raise ValueError("capacity failure lacks an attributable unassigned Pod read")
    raw_times = [pod[key] for key in ("read_started_at", "read_finished_at")]
    if any(not isinstance(value, str) or len(value) > 35 for value in raw_times):
        raise ValueError("capacity failure has an invalid Pod read window")
    try:
        started, finished = map(datetime.datetime.fromisoformat, raw_times)
    except ValueError:
        raise ValueError("capacity failure has an invalid Pod read window") from None
    if started.utcoffset() is None or finished.utcoffset() is None or started > finished:
        raise ValueError("capacity failure has an invalid Pod read window")

    # Launch also accepts a scheduler Event when the Pod condition is
    # absent. Events can outlive their Pod, so require the exact target
    # before passing that historical observation to another reader.
    conditions = (failure.get("pod_status") or {}).get("conditions", [])
    scheduled = [c for c in conditions if c.get("type") == "PodScheduled"]
    cause = failure["cause"]
    if launch_cause_class(cause) != "capacity":
        raise ValueError("capacity failure lacks a recorded scheduler cause")
    if len(scheduled) == 1:
        condition, = scheduled
        qualified = (condition.get("status") == "False" and condition.get("reason") == "Unschedulable"
                     and "PodScheduled Unschedulable: " + condition["message"] == cause)
    elif not scheduled:
        target = {"kind": "Pod", "namespace": "boss-dev", "name": name, "uid": pod_uid}
        qualified = any(event.get("type") == "Warning" and event.get("reason") == "FailedScheduling"
                        and declared_matches(event.get("involvedObject"), target)
                        and "FailedScheduling: " + event["message"] == cause
                        for event in failure.get("events", []))
    else:
        qualified = False
    if not qualified:
        raise ValueError("capacity failure lacks a matching scheduler witness")
    return {key: pod[key] for key in (
        "namespace", "name", "uid", "read_started_at", "read_finished_at", "assigned_node", "required_node")}


def placement_failures(root, run):
    """Read retained launch outcomes, including attempts superseded by readmission.

    This bounded history can omit a concurrent readmission. It supplies
    evidence about past attempts and cannot clear a placement alarm.
    """
    record_limit = 1024 * 1024
    chain = run_worker_chain(root, run, limit=record_limit)
    if not chain:
        raise ValueError("no retained worker chain for run " + run)
    attempts, seen = [], set()
    for index, claim in enumerate(chain):
        session, head = claim.get("session"), claim.get("source_head")
        if (claim.get("run") != run or not isinstance(session, str)
                or not re.fullmatch(r"dev-build-[0-9a-f]{16}", session) or session in seen
                or not isinstance(head, str) or not re.fullmatch(r"[0-9a-f]{40}", head)):
            raise ValueError("invalid retained run worker attempt")
        seen.add(session)
        row = {"session": session, "state": "unknown"}
        attempts.append(row)
        try:
            failure = load_record(root / (session + ".failure.json"), limit=record_limit)
            if failure.get("name") != session or failure.get("head") != head:
                raise ValueError("retained launch failure names another worker or head")
            if failure_cause_class(failure) != "capacity":
                if "cause_class" not in failure or failure["cause_class"] is not None:
                    raise ValueError("retained launch failure has no recorded classification")
                # The chain already verifies which session each link replaces.
                if index + 1 < len(chain) and chain[index + 1].get("cause_class") == "capacity":
                    row["why"] = "retained launch failure conflicts with capacity readmission"
                    continue
                row["state"] = "other"
                continue
            pod = capacity_witness(failure, session)
            row.update(state="capacity", head=head, job_uid=failure["job_uid"], pod=pod)
        except FileNotFoundError:
            row["why"] = "no retained launch failure"
        except (AttributeError, KeyError, OSError, TypeError, ValueError):
            row["why"] = "retained launch failure is unreadable"
    return {"schema": 1, "run": run, "attempts": attempts}


def retained_pod_observation(pod, job_metadata, requested_spec, node, read_window):
    """Bind the last Pod read to the acknowledged Job before adding evidence."""
    if read_window is None or read_window[0] > read_window[1]:
        return None
    metadata = pod.get("metadata") if isinstance(pod, dict) else None
    if not isinstance(metadata, dict) or metadata.get("namespace") != job_metadata.get("namespace"):
        return None
    job_uid = job_metadata["uid"]
    if job_metadata.get("namespace") != "boss-dev" or not isinstance(job_uid, str) or not canonical_run(job_uid):
        return None
    name, uid = metadata.get("name"), metadata.get("uid")
    if not isinstance(name, str) or not re.fullmatch(r"[a-z0-9][a-z0-9.-]{0,251}[a-z0-9]|[a-z0-9]", name):
        return None
    if not isinstance(uid, str) or not canonical_run(uid) or uid == job_uid:
        return None
    owners = metadata.get("ownerReferences")
    if not isinstance(owners, list):
        return None
    controllers = [o for o in owners if isinstance(o, dict) and o.get("controller") is True]
    owner = {"apiVersion": "batch/v1", "kind": "Job", "controller": True,
             "name": job_metadata["name"], "uid": job_uid}
    if not declared_matches(controllers, [owner]):
        return None
    observed = {"namespace": metadata["namespace"], "name": name, "uid": uid,
                "read_started_at": read_window[0], "read_finished_at": read_window[1]}
    spec = pod.get("spec")
    if isinstance(spec, dict):
        assigned = spec.get("nodeName")
        if assigned is None or assigned == "":
            observed["assigned_node"] = None
        elif isinstance(assigned, str) and NODE_NAME.fullmatch(assigned):
            observed["assigned_node"] = assigned
        required = "requiredDuringSchedulingIgnoredDuringExecution"
        requested = requested_spec["affinity"]["nodeAffinity"][required]
        if node and NODE_NAME.fullmatch(node) and declared_matches(spec, {"affinity": {"nodeAffinity": {required: requested}}}):
            observed["required_node"] = job_node(spec)
    return observed


def stoppable_session(name, root):
    """The session `stop` retires: the admitted record, else the launch's.

    A launch that never admitted its worker leaves no `<name>.json`, so
    `stop` refused exactly the workers that were stuck (2346fe79). The
    one acknowledged Job creation names the UID the retirement needs.
    """
    if not re.fullmatch(r"dev-build-[0-9a-f]{16}", name):
        raise ValueError("unknown controller session name")
    if (root / (name + ".json")).exists():
        return Session(**load_record(root / (name + ".json")))
    adoption = root / (name + ".stop-adoption.json")
    if adoption.exists():
        observed = load_record(adoption)
        session = Session(**observed["session"])
        if session.job != name or observed.get("creation_acknowledged") is not False:
            raise ValueError("stop adoption names another worker or fabricated creation acknowledgment")
        return session
    try:
        intent, job_uid = acknowledged_launch(name, root)
        volume = load_record(root / (name + ".volume.json"))
    except NoJobAcknowledged as error:
        raise NoJobAcknowledged("no admitted session or acknowledged launch for %s under %s (%s)" % (name, root, error)) from None
    except (FileNotFoundError, ValueError) as error:
        raise ValueError("no admitted session or acknowledged launch for %s under %s (%s)" % (name, root, error)) from None
    return Session(name, job_uid, "", "", "", intent["head"], volume.get("uid", ""))


def stop(name, root, retire, transport=kube):
    """`dev-build stop`: retire the session's Job, or, when its launch
    never acknowledged one, release the volume that launch left (86bd9fb8)."""
    try:
        session = stoppable_session(name, root)
    except NoJobAcknowledged:
        return release_unowned_volume(name, root, transport, retire=retire)
    if (root / (name + ".stop-adoption.json")).exists() and not (root / (name + ".json")).exists():
        return retire_adopted_volume(session, root, retire, transport)
    return retire(session)


def retire_adopted_volume(session, root, retire, transport):
    """Bind the pinned launch's volume before its UID-conditioned delete.

    A lost patch answer is observed on retry; a lost delete answer never
    changes the pinned UID. Neither cached retirement nor Job absence may
    skip the volume half of a committed-but-unacknowledged creation.
    """
    name = session.job
    intent = retained_intent(name, root)
    volume_ack = load_record(root / (name + ".volume.json"))
    if volume_ack.get("uid") != session.volume_uid or intent["head"] != session.source_head:
        raise ValueError("adopted launch or volume identity changed; nothing retired")
    def call(argv):
        receipt = {"argv": argv, "completion": "unproven"}
        try:
            out = transport(argv, None)
            receipt.update(exit=out.returncode, completion="observed",
                           stdout_base64=base64.b64encode(out.stdout).decode("ascii"),
                           stderr_base64=base64.b64encode(out.stderr).decode("ascii"))
        finally:
            save_record(root / (name + ".adoption-" + uuid.uuid4().hex + ".json"), receipt)
        if out.returncode:
            raise RuntimeError("adoption observation or owner binding failed; full transport evidence retained")
        return out
    def read(kind):
        raw = call(["get", kind, name, "--ignore-not-found", "-o", "json"]).stdout
        return json.loads(raw) if raw.strip() else None
    job = read("job")
    if job is not None and (job.get("metadata", {}).get("uid") != session.job_uid
                            or not native_job_matches(job, intent["job"])):
        raise RuntimeError("adopted Job changed or is already retiring; no owner patch or delete")
    volume = read("pvc")
    if volume is None:
        return {**retire(session), "volume_absent": True}
    meta = volume.get("metadata") or {}
    owner = {"apiVersion": "batch/v1", "kind": "Job", "name": name, "uid": session.job_uid}
    if meta.get("name") != name or meta.get("namespace") != "boss-dev" or meta.get("uid") != session.volume_uid:
        raise RuntimeError("adopted private volume changed; no owner patch or delete")
    owners = meta.get("ownerReferences") or []
    if owners and owners != [owner]:
        raise RuntimeError("adopted private volume has a foreign owner; nothing retired")
    if not owners and meta.get("deletionTimestamp") is not None:
        return {**retire(session), "volume_deletion_observed": True}
    if not owners and meta.get("deletionTimestamp") is None:
        if not meta.get("resourceVersion"):
            raise RuntimeError("volume resourceVersion unread; no owner patch or delete")
        patch = [{"op": "test", "path": "/metadata/uid", "value": session.volume_uid},
                 {"op": "test", "path": "/metadata/resourceVersion", "value": meta["resourceVersion"]},
                 {"op": "add", "path": "/metadata/ownerReferences", "value": [owner]}]
        observed = json.loads(call(["patch", "pvc", name, "--type=json", "-p", json.dumps(patch), "-o", "json"]).stdout)
        if observed.get("metadata", {}).get("uid") != session.volume_uid or observed.get("metadata", {}).get("ownerReferences") != [owner]:
            raise RuntimeError("volume ownership was not acknowledged; no delete")
    binding = {"job_uid": session.job_uid, "volume_uid": session.volume_uid, "owner": owner}
    bound = root / (name + ".stop-volume-bound.json")
    if bound.exists():
        if load_record(bound) != binding:
            raise ValueError("recorded volume binding names another incarnation")
    else:
        save_record(bound, binding)
    return {**retire(session), "volume_handed_to_gc": True, "volume_binding": binding}


def release_unowned_volume(name, root, transport=kube, retire=None):
    """Hand a worker volume no Job owns to the garbage collector.

    Backlog 86bd9fb8 (review ca8d3763, 2026-10-19): a Job create that
    failed after the PVC create left a 100Gi volume with no owner. It
    counted toward WORKER_VOLUME_LIMIT, the budget refusal said `stop`
    releases one, and `stop` refused it for want of a Job UID. The
    dev-session Role may patch a PVC and may not delete one
    (infra/cluster/manifests/boss-dev.yaml), so ownership is the one
    release door it holds, the same one an admitted worker's volume
    leaves by: the volume is given an owner that names a Job of the
    session's name under a UID the API never assigned, the garbage
    collector's own lookup finds that owner absent and deletes the
    volume. It runs only once a read finds no Job of this name — a Job
    whose creation was not acknowledged refuses, rather than lose its
    volume under it — and the patch is tested against the volume UID
    and the resourceVersion that read observed, so it lands on exactly
    the unowned volume read and on nothing that changed since.
    """
    intent = retained_intent(name, root)
    released = root / (name + ".volume-released.json")
    if released.exists():
        return load_record(released)
    try:
        acknowledged_uid = load_record(root / (name + ".volume.json")).get("uid") or None
    except FileNotFoundError:
        # The create timed out or failed unread: no UID was acknowledged,
        # and the volume, if one exists, is identified by the read below.
        acknowledged_uid = None
    def call(argv):
        receipt = {"argv": argv, "completion": "unproven"}
        try:
            out = transport(argv, None)
            receipt.update(exit=out.returncode, completion="observed",
                           stdout_base64=base64.b64encode(out.stdout).decode("ascii"),
                           stderr_base64=base64.b64encode(out.stderr).decode("ascii"))
        finally:
            save_record(root / (name + ".release-" + uuid.uuid4().hex + ".json"), receipt)
        if out.returncode:
            sys.stderr.buffer.write(out.stderr)
            raise RuntimeError("%s: volume release call failed; full transport evidence retained" % name)
        return out
    def read(kind):
        out = call(["get", kind, name, "--ignore-not-found", "-o", "json"])
        body = json.loads(out.stdout) if out.stdout.strip() else None
        if isinstance(body, dict) and body.get("kind", "").endswith("List") and not body.get("items"):
            return None
        return body
    job = read("job")
    if job is not None:
        # c4e91a72: a timed-out create may have committed. An observed
        # adoption authorizes retirement only, never execution or a made-up
        # create ACK. Pin its UID before delete so retries cannot adopt a
        # replacement after an answer was lost.
        meta = job.get("metadata") or {}
        volume = read("pvc")
        volume_meta = (volume or {}).get("metadata") or {}
        owners = volume_meta.get("ownerReferences") or []
        if (retire is not None and acknowledged_uid and meta.get("name") == name
                and meta.get("namespace") == "boss-dev" and meta.get("uid")
                and native_job_matches(job, intent["job"])
                and volume_meta.get("name") == name and volume_meta.get("namespace") == "boss-dev"
                and volume_meta.get("uid") == acknowledged_uid
                and (not owners or owners == [{"apiVersion": "batch/v1", "kind": "Job", "name": name, "uid": meta["uid"]}])):
            session = Session(name, meta["uid"], "", "", "", intent["head"], acknowledged_uid)
            save_record(root / (name + ".stop-adoption.json"),
                        {"session": asdict(session), "creation_acknowledged": False,
                         "purpose": "observed identity authorizes UID-conditioned retirement only"})
            return retire_adopted_volume(session, root, retire, transport)
        raise RuntimeError("%s: a Job of this name exists (uid %s) though no creation of it was acknowledged; no volume release"
                           % (name, (job.get("metadata") or {}).get("uid")))
    volume = read("pvc")
    record = {"name": name, "head": intent["head"], "volume_uid_acknowledged": acknowledged_uid is not None}
    if volume is None:
        record.update(state="no volume of this name exists; nothing held", volume_absent=True)
        save_record(released, record)
        return record
    meta = volume.get("metadata") or {}
    uid = meta.get("uid")
    if meta.get("name") != name or meta.get("namespace") != "boss-dev" or not uid or uid != (acknowledged_uid or uid):
        raise RuntimeError("%s: the volume read is not the one this launch created (uid %s, acknowledged %s); no release"
                           % (name, uid, acknowledged_uid))
    intent_path = root / (name + ".volume-release-intent.json")
    try:
        release = load_record(intent_path)
    except FileNotFoundError:
        release = {"name": name, "volume_uid": uid,
                   "owner": {"apiVersion": "batch/v1", "kind": "Job", "name": name, "uid": str(uuid.uuid4())}}
        save_record(intent_path, release)
    if release.get("volume_uid") != uid:
        raise RuntimeError("%s: an earlier release named volume uid %s, not %s; no release" % (name, release.get("volume_uid"), uid))
    owners = meta.get("ownerReferences") or []
    record.update(volume_uid=uid, owner=release["owner"],
                  note="the owner names a Job that was never created; the garbage collector finds it absent and "
                       "deletes the volume. Deletion remains to be observed")
    if meta.get("deletionTimestamp") is not None or owners == [release["owner"]]:
        # A volume already terminating, or one an earlier stop's patch
        # reached with its answer lost, is released already.
        record.update(state="volume released to garbage collection")
        save_record(released, record)
        return record
    if owners:
        raise RuntimeError("%s: the volume has an owner (%s); its owner's retirement releases it, not this one"
                           % (name, ", ".join("%s %s" % (o.get("kind"), o.get("uid")) for o in owners)))
    patch = [{"op": "test", "path": "/metadata/uid", "value": uid},
             {"op": "test", "path": "/metadata/resourceVersion", "value": meta.get("resourceVersion")},
             {"op": "add", "path": "/metadata/ownerReferences", "value": [release["owner"]]}]
    patched = json.loads(call(["patch", "pvc", name, "--type=json", "-p", json.dumps(patch), "-o", "json"]).stdout)
    if (patched.get("metadata") or {}).get("uid") != uid or release["owner"] not in (patched.get("metadata") or {}).get("ownerReferences", []):
        raise RuntimeError("%s: the volume release was not acknowledged; full transport evidence retained" % name)
    record.update(state="volume released to garbage collection")
    save_record(released, record)
    return record


def retire_unadmitted(name, job_uid, head, volume_uid, pod, root, retire):
    """Retire the Job of a launch that will never be admitted."""
    if retire is None:
        return "not retired: this caller supplied no retirement door"
    session = Session(name, job_uid, (pod or {}).get("metadata", {}).get("name", ""),
                      (pod or {}).get("metadata", {}).get("uid", ""), "", head, volume_uid)
    try:
        return retire(session).get("state", "retired")
    except (ValueError, RuntimeError, OSError, subprocess.TimeoutExpired) as error:
        return "not retired: " + str(error)


def condition_true(conditions, kind):
    """Longhorn v1beta2 lists conditions; an absent one is not True."""
    return any(c.get("type") == kind and c.get("status") == "True" for c in conditions or [])


def placeable_disks(nodes, floor_percent, overprovision_percent):
    """Every disk Longhorn may place a new replica on, with its room.

    Room is bounded by both Longhorn's physical floor and its scheduling
    ledger (aa9a84c7): reserved bytes are excluded from the provisioned
    limit, and scheduled bytes already consume it. The held-volume
    budget remains conservative: it also counts each held volume at its
    full size, rather than treating thin allocation as free capacity. A node that
    is not Ready and Schedulable (w-2 while it is off), a node or disk
    that refuses scheduling, and a disk being evicted hold no room. A
    node without WORKER_NODE_TAG holds none either: the worker class
    cannot place a replica there (e14a472d); nor does a disk without
    WORKER_DISK_TAG, which the class's diskSelector refuses (46328c3a).
    A figure the node does not report raises: no evidence is not a pass.
    """
    disks = []
    for node in nodes:
        spec, status = node.get("spec", {}), node.get("status", {})
        if not spec.get("allowScheduling") or spec.get("evictionRequested"):
            continue
        if WORKER_NODE_TAG not in (spec.get("tags") or []):
            continue
        if not (condition_true(status.get("conditions"), "Ready") and condition_true(status.get("conditions"), "Schedulable")):
            continue
        for name, disk in sorted((spec.get("disks") or {}).items()):
            state = (status.get("diskStatus") or {}).get(name) or {}
            if not disk.get("allowScheduling") or disk.get("evictionRequested") or not condition_true(state.get("conditions"), "Ready"):
                continue
            if WORKER_DISK_TAG not in (disk.get("tags") or []):
                continue
            maximum, available = int(state["storageMaximum"]), int(state["storageAvailable"])
            reserved, scheduled = int(disk["storageReserved"]), int(state["storageScheduled"])
            if maximum <= 0 or min(available, reserved, scheduled) < 0 or max(available, reserved) > maximum:
                raise ValueError("invalid Longhorn storage figures for %s/%s" % (node["metadata"]["name"], name))
            floor = maximum * floor_percent // 100
            ledger_room = max(0, (maximum - reserved) * overprovision_percent // 100 - scheduled)
            disks.append({"node": node["metadata"]["name"], "disk": name, "maximum": maximum,
                          "available": available, "floor": floor, "reserved": reserved, "scheduled": scheduled,
                          "overprovision_percent": overprovision_percent, "ledger_room": ledger_room,
                          "placeable": max(0, min(available - floor, ledger_room))})
    return disks


def longhorn_floor(setting):
    value = str(setting.get("value", ""))
    if not value.isdigit() or int(value) > 100:
        raise ValueError("%s reads %r, not a percentage" % (LONGHORN_FLOOR_SETTING, value))
    return int(value)


def longhorn_overprovision(setting):
    value = str(setting.get("value", ""))
    if not value.isdigit():
        raise ValueError("%s reads %r, not a nonnegative percentage" % (LONGHORN_OVERPROVISION_SETTING, value))
    return int(value)


def required_longhorn_node_refusal(nodes, name):
    """Why the pinned workload node cannot yet be trusted to attach."""
    matches = [node for node in nodes if node.get("metadata", {}).get("name") == name]
    if len(matches) != 1:
        return "node record ambiguous" if matches else "node record missing"
    conditions = (matches[0].get("status") or {}).get("conditions") or []
    if not isinstance(conditions, list) or any(not isinstance(condition, dict) for condition in conditions):
        return "Ready conditions unreadable"
    ready = [condition for condition in conditions if condition.get("type") == "Ready"]
    if len(ready) != 1:
        return "Ready condition ambiguous" if ready else "Ready condition missing"
    condition = ready[0]
    if condition.get("status") == "True":
        return None
    state = "False" if condition.get("status") == "False" else "Unknown"
    # The launch receipt holds all transport bytes. Copy only bounded
    # printable evidence into the operator-facing refusal.
    reason, since = (
        ascii(value[:96]) if isinstance(value, str) and value else "unknown"
        for value in (condition.get("reason"), condition.get("lastTransitionTime"))
    )
    return "Ready=%s (reason %s, since %s)" % (state, reason, since)


def all_tagged_nodes_not_ready(nodes):
    """Only explicit Ready=False on every tagged node permits one reread.

    An empty list, missing condition, unread response or lack of disk space
    is not the transient manager-drop observation (1462e441).
    """
    tagged = [node for node in nodes if WORKER_NODE_TAG in (node.get("spec", {}).get("tags") or [])]
    if not tagged:
        return []
    readings = []
    for node in tagged:
        ready = [c for c in node.get("status", {}).get("conditions", []) if c.get("type") == "Ready"]
        if len(ready) != 1 or ready[0].get("status") != "False":
            return []
        readings.append("%s Ready=False (%s)" % (node["metadata"]["name"], ready[0].get("reason") or "reason UNKNOWN"))
    return sorted(readings)


def held_note(held, retiring=()):
    """What a budget refusal tells the operator to do about what is held.

    Backlog bf5bc4a1 (2026-10-22 ~03:50Z): a start was refused minutes
    after `dev-build stop`, naming the stopped worker's volume as held,
    and read as a stop that had failed. A volume marked for deletion
    (its PVC carries a deletionTimestamp) still counts: until
    pvc-protection releases it, its Longhorn replica keeps its full size
    in the scheduling ledger. So the refusal names it as already marked and says to
    wait, and offers `stop` only while a volume not yet marked remains.
    """
    note = ""
    if retiring:
        note = ("%d of them already marked for deletion (%s), holding their space until garbage collection and "
                "Longhorn delete them: wait for that rather than stop it again; " % (len(retiring), ", ".join(retiring)))
    if len(held) > len(retiring):
        note += "`dev-build stop <name>` can request retirement; volume release depends on ownership; "
    return note


def storage_refusal(held, disks, floor_percent, retiring=()):
    """Why one more worker volume would not fit, or None.

    Every held worker volume is counted at its full size: a thin volume
    grows to it as its build fills the target. Space it has already
    written is also gone from `available`, so the count errs toward
    refusing early, never toward a start Longhorn then refuses. One
    already marked for deletion (`retiring`) counts the same (held_note).
    """
    if placeable_slots(disks, held=len(held)) > 0:
        return None
    return ("worker storage budget reached: %d worker volume(s) held (%s) and %s; %snothing created"
            % (len(held), ", ".join(held) or "none", longhorn_reading(disks, floor_percent),
               held_note(held, retiring)))


def placeable_slots(disks, held=0):
    """New slots under the physical promise and the scheduling ledger.

    Held volumes reserve their full size against physical room. They
    already appear in storageScheduled, so debiting them from the ledger
    room again refuses a new volume that both limits can accommodate.
    """
    size = WORKER_VOLUME_GIB * 2 ** 30
    physical = sum(max(0, d["available"] - d["floor"]) // size for d in disks)
    placeable = sum(d["placeable"] // size for d in disks)
    return min(max(0, physical - held), placeable)


def longhorn_reading(disks, floor_percent):
    """The live Longhorn reading a refusal names, disk by disk.

    Backlog 0c55e31d (decided 20261106_1507Z (5)): worker storage stays
    this LIVE reading, never a published capacity number, because the
    disks change and a typed number goes stale. So every refusal of the
    worker door, the ceiling's included, says what Longhorn read.
    """
    gib = lambda n: "%.1f" % (n / 2 ** 30)
    measured = "; ".join("%s/%s %s GiB placeable (%s GiB available less the %d%% floor of %s GiB; "
                         "ledger %s GiB remaining at %d%%, %s GiB reserved, %s GiB scheduled)" % (
        d["node"], d["disk"], gib(d["placeable"]), gib(d["available"]), floor_percent, gib(d["maximum"]),
        gib(d["ledger_room"]), d["overprovision_percent"], gib(d["reserved"]), gib(d["scheduled"])) for d in disks)
    return "Longhorn can place %d of %s: %s" % (
        placeable_slots(disks), WORKER_VOLUME,
        measured or ("Longhorn reports no disk a worker volume may be placed on (only disks tagged %s on nodes "
                     "tagged %s count: the class %s places nowhere else)"
                     % (WORKER_DISK_TAG, WORKER_NODE_TAG, WORKER_VOLUME_CLASS)))


class LaunchRefused(RuntimeError):
    """A start refused after its Job was acknowledged; it names the session."""


@contextlib.contextmanager
def storage_budget_lock(root):
    """Hold the one lock every `start` sharing this session directory takes.

    Backlog 8fb56e63 (2026-10-18): the budget is a list followed by a
    create, two client-side steps, so starts that each listed before any
    created all passed it. Every start runs this controller against the
    same directory, so an exclusive flock there makes list-then-create
    one step for all of them. Closing the descriptor releases it.
    """
    with controller_lock(root / "storage-budget.lock"):
        yield


class ControllerLockBusy(BlockingIOError):
    """A nonblocking controller lock is held by another operation."""


@contextlib.contextmanager
def controller_lock(path, wait=True):
    """An exclusive flock on `path` in the session directory, released on close."""
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | (0 if wait else fcntl.LOCK_NB))
        except OSError as error:
            if not wait and error.errno in (errno.EAGAIN, errno.EWOULDBLOCK):
                raise ControllerLockBusy(*error.args) from error
            raise
        yield
    finally:
        os.close(fd)


def receipt_publication_lock(root, session, *, wait=True):
    """Exclude receipt publications for one session (design bb3b00c6).

    Keep the existing observation lock path, including across the shard
    rollout. The roll-up takes this lock for its final verification and
    release. Acquire any run lock first, as admission does when it publishes
    the owner, and this one last.

    Each taking opens its own descriptor, so it cannot be taken twice in one
    process: a second waits for the first forever. Hold it briefly and call
    no writer (save_record through exec_recorder or observe) inside it. A
    live exec publishes its terminal record waiting here with SIGTERM and
    SIGHUP blocked (backlog f0604f60).
    """
    if not isinstance(session, str) or not re.fullmatch(r"dev-build-[0-9a-f]{16}", session):
        raise ValueError("receipt publication lock needs a controller session name")
    return controller_lock(root / (session + ".observation.lock"), wait=wait)


def launch(head, config, root, local_root=None, transport=None, retire=None, name=None, print_session=True, node=None, off=(), seed=None):
    name = name or "dev-build-" + uuid.uuid4().hex[:16]
    job = worker_job(name, head, config["worker_image"], config["forge_url"], config["postgres_image"], node=node, off=off)
    if worker_error(job):
        raise RuntimeError(worker_error(job))
    transport = transport or kube
    # Backlog 3165dc62 (2026-10-19): the store held 1213 launch receipts,
    # 47 MB, because a waiting launch polls every 2 s and a stuck pod
    # answers the same bytes each time. A read (no stdin) whose answer
    # repeats its own last one is recorded as a pointer to the receipt
    # holding those bytes: every poll stays on the record, its bytes once.
    # A write is never folded; recovery reads the creation's own receipt.
    last = {}
    def call(argv, stdin=None):
        receipt = {"argv": argv, "completion": "unproven"}
        try:
            result = transport(argv, stdin)
            receipt.update(exit=result.returncode, completion="observed",
                           stdout_base64=base64.b64encode(result.stdout).decode("ascii"),
                           stderr_base64=base64.b64encode(result.stderr).decode("ascii"))
            return result
        except subprocess.TimeoutExpired as error:
            receipt.update(error="launch transport timed out; outcome unknown",
                           stdout_base64=base64.b64encode(error.stdout or b"").decode("ascii"),
                           stderr_base64=base64.b64encode(error.stderr or b"").decode("ascii"))
            raise
        finally:
            path = root / (name + ".launch-" + uuid.uuid4().hex + ".json")
            key = json.dumps(argv)
            answer = (receipt.get("exit"), receipt.get("stdout_base64"), receipt.get("stderr_base64"))
            if stdin is None and receipt["completion"] == "observed" and key in last and last[key][0] == answer:
                receipt = {"argv": argv, "completion": "observed", "exit": receipt["exit"], "unchanged_from": last[key][1]}
            elif stdin is None and receipt["completion"] == "observed":
                last[key] = (answer, path.name)
            save_record(path, receipt)
    def read(argv):
        result = call([*argv, "-o", "json"])
        if result.returncode:
            sys.stderr.buffer.write(result.stderr)
            raise ReadFailed("worker observation failed; full transport evidence retained", result.stderr)
        return json.loads(result.stdout)
    # Design 4e79c324 D6: a poll's read that fails transiently answers no
    # value and its failure, and the poll is taken again; its receipt is
    # already saved. Any other failure refuses at once, as it always did.
    def poll_read(argv):
        try:
            return read(argv), None
        except (ReadFailed, subprocess.TimeoutExpired) as error:
            if not transient_read(error):
                raise
            return None, error
    # The budget is read before anything is written: a refused launch
    # leaves this read's receipt and no intent, volume or Job (2346fe79).
    # A volume still terminating holds its storage, so it counts, and
    # the refusal names it (bf5bc4a1; held_note). The read and the create
    # share one lock (8fb56e63): the next start's list is taken only
    # after this one's volume exists or failed.
    with storage_budget_lock(root):
        workers = [v.get("metadata", {}) for v in read(["get", "pvc"]).get("items", [])
                   if re.fullmatch(r"dev-build-[0-9a-f]{16}", v.get("metadata", {}).get("name", ""))]
        held = sorted(m["name"] for m in workers)
        retiring = sorted(m["name"] for m in workers if m.get("deletionTimestamp") is not None)
        ceiling = lambda reading: RuntimeError(
            "worker storage budget reached: %d of %d worker volumes held (%s), the ceiling this door keeps over the live "
            "reading; %s; %snothing created"
            % (len(held), WORKER_VOLUME_LIMIT, ", ".join(held), reading, held_note(held, retiring)))
        # The budget is the measured space (a386866e), read under the same
        # lock so a burst of starts sees each other. It is read at the
        # ceiling too, so that refusal names the reading (0c55e31d).
        try:
            floor_percent = longhorn_floor(read(["get", "settings.longhorn.io", LONGHORN_FLOOR_SETTING, "--namespace=" + LONGHORN_NAMESPACE]))
            overprovision_percent = longhorn_overprovision(read(["get", "settings.longhorn.io", LONGHORN_OVERPROVISION_SETTING, "--namespace=" + LONGHORN_NAMESPACE]))
            nodes = read(["get", "nodes.longhorn.io", "--namespace=" + LONGHORN_NAMESPACE]).get("items", [])
            not_ready = all_tagged_nodes_not_ready(nodes)
            if not_ready:
                # Still under the admission lock, before intent/PVC/Job.
                # One short reread is the whole budget, never a retry loop.
                print("worker storage budget: all tagged nodes NotReady; rereading once after 2s: " + "; ".join(not_ready), file=sys.stderr)
                time.sleep(2)
                floor_percent = longhorn_floor(read(["get", "settings.longhorn.io", LONGHORN_FLOOR_SETTING, "--namespace=" + LONGHORN_NAMESPACE]))
                overprovision_percent = longhorn_overprovision(read(["get", "settings.longhorn.io", LONGHORN_OVERPROVISION_SETTING, "--namespace=" + LONGHORN_NAMESPACE]))
                nodes = read(["get", "nodes.longhorn.io", "--namespace=" + LONGHORN_NAMESPACE]).get("items", [])
            disks = placeable_disks(nodes, floor_percent, overprovision_percent)
        except (RuntimeError, ValueError, KeyError, TypeError, AttributeError) as error:
            if len(held) >= WORKER_VOLUME_LIMIT:
                raise ceiling("the live reading was not taken: Longhorn's disks or settings were not read (%s); full transport "
                              "evidence retained" % error) from None
            raise RuntimeError("worker storage budget cannot be measured: Longhorn's disks or settings were not read (%s); full transport evidence retained; nothing created" % error) from None
        if len(held) >= WORKER_VOLUME_LIMIT:
            raise ceiling("the live reading: " + longhorn_reading(disks, floor_percent))
        # Replica room elsewhere can satisfy the budget while the workload
        # node still cannot attach a volume (70a237f4). Judge the required
        # node from the final Longhorn read before writing launch intent.
        if node is not None:
            why = required_longhorn_node_refusal(nodes, node)
            if why:
                raise RuntimeError("worker storage attachment refused on required Longhorn node %s: %s; "
                                   "full transport evidence retained; nothing created" % (node, why))
        refusal = storage_refusal(held, disks, floor_percent, retiring)
        if refusal:
            remaining = all_tagged_nodes_not_ready(nodes)
            if remaining:
                refusal += "; after one NotReady reread: " + "; ".join(remaining)
            raise RuntimeError(refusal)
        intent = {"name": name, "head": head, "job": job}
        save_record(root / (name + ".intent.json"), intent)
        # Fresh storage is acknowledged BEFORE a token-bearing init can
        # start. A collision therefore creates no Job. Worker-written
        # source/cache is never mounted back into a privileged bootstrap.
        pvc = {"apiVersion": "v1", "kind": "PersistentVolumeClaim",
               "metadata": {"name": name, "namespace": "boss-dev"},
               "spec": {"accessModes": ["ReadWriteOnce"], "storageClassName": WORKER_VOLUME_CLASS,
                        "resources": {"requests": {"storage": WORKER_VOLUME}}}}
        # A seed's volume is main's own work and never a worker's (db949aee).
        if seed is not None:
            pvc["spec"]["dataSource"] = {"kind": "PersistentVolumeClaim", "name": seed}
        # Backlog 86bd9fb8 (C): a timed-out create escaped as a bare
        # TimeoutExpired, so a volume that may exist and count toward the
        # budget was named nowhere. Every refusal from here on names the
        # volume and the `stop` that releases what it left.
        release = "`dev-build stop %s` releases it" % name
        try:
            out = call(["create", "-f", "-", "-o", "json"], json.dumps(pvc).encode())
        except subprocess.TimeoutExpired:
            raise RuntimeError("%s: fresh private volume create timed out, outcome unknown: volume %s may exist and count toward "
                               "the worker storage budget; no Job created, no blind retry; %s" % (name, name, release)) from None
    if out.returncode:
        sys.stderr.buffer.write(out.stderr)
        raise RuntimeError("%s: fresh private volume not acknowledged; no Job created, outcome retained; if volume %s exists, %s"
                           % (name, name, release))
    created_volume = json.loads(out.stdout)
    if created_volume["metadata"]["name"] != name or not created_volume["metadata"].get("uid"):
        raise RuntimeError("%s: private volume identity not acknowledged; no Job created; %s" % (name, release))
    volume_uid = created_volume["metadata"]["uid"]
    save_record(root / (name + ".volume.json"), {"name": name, "uid": volume_uid, "lifecycle": "unowned until Job acknowledgment and owner patch"})
    try:
        out = call(["create", "-f", "-", "-o", "json"], json.dumps(job).encode())
    except subprocess.TimeoutExpired:
        raise RuntimeError("%s: worker Job create timed out, outcome unknown; volume %s is unowned and counts toward the worker "
                           "storage budget, no blind retry; %s once no Job of this name exists" % (name, name, release)) from None
    if out.returncode:
        sys.stderr.buffer.write(out.stderr)
        raise RuntimeError("%s: worker launch not acknowledged; volume %s is unowned and counts toward the worker storage budget, "
                           "no blind retry; %s" % (name, name, release))
    created = json.loads(out.stdout)
    if created["metadata"]["name"] != name or not created["metadata"].get("uid"):
        raise RuntimeError("worker Job identity not acknowledged; volume outcome retained")
    job_uid = created["metadata"]["uid"]
    volume_owner_acknowledged = False
    def give_up(pod, events, cause, verdict):
        # Backlog 2346fe79: six workers failed and their Pods were reaped
        # before anyone read why. Keep the cause FIRST, then retire the
        # Job. A refused or unread owner patch leaves PVC release unverified
        # even when the Job is retired (9890fd0b).
        # Backlog bc8db3ba: FIRST means before anything that can time out,
        # so the bootstrap log (a cluster read) is kept after the cause in
        # its own record, every step below is guarded, and the refusal
        # names the session and, unless it is retired, the handle that is.
        path = root / (name + ".failure.json")
        cause_class = launch_cause_class(cause)
        if cause_class == "capacity":
            # Backlog d3b42c99: the Job is still retired so its volume
            # frees, and the refusal says the miss is temporary.
            verdict = "worker unavailable after 300 seconds (capacity: retry once %s has room), no local fallback" % (node or "the cluster")
        pod_read = "Pod read: Unknown"
        try:
            failure = {"name": name, "head": head, "job_uid": job_uid, "volume_uid": volume_uid,
                       "volume_owner_acknowledged": volume_owner_acknowledged, "cause": cause,
                       "cause_class": cause_class, "pod_status": (pod or {}).get("status"), "events": events}
            observation = retained_pod_observation(pod, created["metadata"], job["spec"]["template"]["spec"], node, read_window)
            if observation is not None:
                failure["pod_observation"] = observation
            save_record(path, failure)
            kept = "cause kept in %s" % path
            if observation is not None:
                assigned = observation.get("assigned_node", "Unknown")
                required = observation.get("required_node") or "Unknown"
                pod_read = (
                    f"Pod read: {observation['namespace']}/{observation['name']} (UID {observation['uid']}), "
                    f"owner Job {name} (UID {job_uid}), "
                    f"controller read {observation['read_started_at']} to {observation['read_finished_at']}, "
                    f"assigned node: {'Unassigned' if assigned is None else assigned}, required node: {required}"
                )
        except OSError as error:
            kept = "cause NOT kept (%s); transport receipts are under %s" % (error, root)
        said = ""
        if pod is not None and pod.get("metadata", {}).get("name"):
            try:
                log = call(["logs", pod["metadata"]["name"], "-c", "published-bootstrap", "--limit-bytes=65536"])
                save_record(root / (name + ".bootstrap-log.json"), {"bootstrap_log_exit": log.returncode,
                            "bootstrap_log_base64": base64.b64encode(log.stdout).decode("ascii")})
                # The log's last line rides in the refusal; it is fetched
                # data, so nothing unprintable reaches the terminal.
                lines = log.stdout.decode("utf-8", "replace").strip().splitlines()[-1:] if log.returncode == 0 else []
                said = " (bootstrap said: %s)" % "".join(c if c.isprintable() else "?" for c in lines[0][:300]) if lines else ""
            except (OSError, subprocess.TimeoutExpired) as error:
                said = " (bootstrap log unread: %s)" % error
        retirement = retire_unadmitted(name, job_uid, head, volume_uid, pod, root, retire)
        handle = "; `dev-build stop %s` retires it" % name if retirement.startswith("not retired") else ""
        volume = ("; PVC ownership unconfirmed; volume release unverified"
                  if not volume_owner_acknowledged else "")
        raise LaunchRefused("%s: %s: %s%s; %s; %s; Job retirement: %s%s%s" % (
            name, verdict, cause, said, pod_read, kept, retirement, handle, volume))
    pod, events, polls = None, [], 0
    read_window = None
    try:
        # PVC patch is existing authority; PVC deletion is not. Test the
        # acknowledged UID in the same server operation that assigns GC.
        patch = [{"op": "test", "path": "/metadata/uid", "value": volume_uid},
                 {"op": "add", "path": "/metadata/ownerReferences", "value": [
                     {"apiVersion": "batch/v1", "kind": "Job", "name": name, "uid": job_uid}]}]
        out = call(["patch", "pvc", name, "--type=json", "-p", json.dumps(patch), "-o", "json"])
        if out.returncode:
            sys.stderr.buffer.write(out.stderr)
            raise RuntimeError("private volume ownership not acknowledged; Job and volume outcomes retained")
        owned_volume = json.loads(out.stdout)
        if owned_volume["metadata"].get("uid") != volume_uid or not any(o.get("uid") == job_uid and o.get("kind") == "Job" and o.get("name") == name for o in owned_volume["metadata"].get("ownerReferences", [])):
            raise RuntimeError("private volume replacement or wrong owner observed; no worker admission")
        volume_owner_acknowledged = True
        deadline = time.monotonic() + 300
        unread = None
        while time.monotonic() < deadline:
            # This brackets the controller's Pod read. The scheduler's
            # transition remains in pod_status, on the scheduler's clock.
            read_window = None
            read_started = utc_now()
            listed, unread = poll_read(["get", "pods", "-l", "job-name=" + name])
            read_finished = utc_now()
            if unread is not None:
                time.sleep(2)
                continue
            pods = listed["items"]
            if len(pods) > 1:
                raise RuntimeError("worker selected multiple Pods; refusing")
            polls += 1
            if pods:
                pod = pods[0]
                read_window = (read_started, read_finished)
                # What a waiting pod is stuck on is only in its events; read
                # them every fifth poll rather than double every receipt.
                # An events read that fails transiently keeps the last
                # events read; the deadline's own read is not retried.
                if polls % 5 == 0:
                    listed, _ = poll_read(["get", "events", "--field-selector", "involvedObject.name=" + pod["metadata"]["name"]])
                    events = events if listed is None else listed.get("items", [])
                cause = launch_failure(pod, events)
                if cause:
                    give_up(pod, events, cause, "worker cannot be admitted")
                states = [s for s in pod.get("status", {}).get("containerStatuses", []) if s["name"] == "worker"]
                databases = [s for s in pod.get("status", {}).get("containerStatuses", []) if s["name"] == "postgres"]
                if states and states[0].get("ready") and databases and databases[0].get("ready"):
                    session = Session(name, job_uid, pod["metadata"]["name"], pod["metadata"]["uid"], states[0]["containerID"], head, volume_uid)
                    error = session_error(session, pod)
                    if error:
                        raise RuntimeError(error)
                    save_record(root / (name + ".json"), asdict(session))
                    if local_root is not None:
                        binding = {"session": name, "local_root": str(local_root), "source_head": head}
                        save_record(root / (name + ".binding.json"), binding)
                    if print_session:
                        print(name)
                    return name
            time.sleep(2)
        # The last poll's read still failing at the deadline refuses the
        # way a failed read always did, through the handler below.
        if unread is not None:
            raise unread
        if pod is not None:
            events = read(["get", "events", "--field-selector", "involvedObject.name=" + pod["metadata"]["name"]]).get("items", [])
        give_up(pod, events, launch_failure(pod, events, final=True), "worker unavailable after 300 seconds, no local fallback")
    except LaunchRefused:
        raise
    except (RuntimeError, ValueError, OSError, KeyError, TypeError, subprocess.TimeoutExpired) as error:
        # Backlog bc8db3ba: a failed read, a second Pod or a timeout used
        # to refuse here with no session name, so nobody could stop it.
        give_up(pod, events, "%s (%s)" % (error, type(error).__name__), "worker refused after its Job was acknowledged")


class NoJobAcknowledged(ValueError):
    """A retained launch none of whose receipts acknowledges a Job creation."""


def launch_wrote_nothing(name, root):
    """The record proves `name`'s launch created nothing native.

    launch() saves its intent before its FIRST create; every transport call
    before that is a read. So no intent, session, binding or volume record,
    and only `get` receipts, is a launch that stopped in its budget reads.
    Backlog 74229190 (run 4cfa7b7f, 2026-11-05): that state was refused as
    "retained" and recover-start could not read the intent it never had.
    """
    if any(os.path.lexists(root / (name + suffix)) for suffix in (".intent.json", ".json", ".binding.json", ".volume.json")):
        return False
    return all(load_record(path).get("argv", [])[:1] == ["get"] for path in store_entries(root, name + ".launch-*.json"))


def retained_intent(name, root):
    """The launch intent this controller saved before creating anything."""
    intent = load_record(root / (name + ".intent.json"))
    if intent.get("name") != name or not re.fullmatch(r"[0-9a-f]{40}", intent.get("head", "")) or not native_job_matches(intent.get("job", {})):
        raise ValueError("retained worker intent is incomplete or unsafe")
    expected = intent["job"]["spec"]["template"]["spec"]
    if intent["job"]["metadata"].get("name") != name or intent["job"]["metadata"].get("namespace") != "boss-dev" or expected["initContainers"][0]["command"][4] != intent["head"]:
        raise ValueError("retained launch identity or source is inconsistent")
    return intent


def acknowledged_launch(name, root):
    """The retained intent and the ONE Job UID its creation acknowledged."""
    intent = retained_intent(name, root)
    acknowledged = []
    for path in store_entries(root, name + ".launch-*.json"):
        receipt = load_record(path)
        if receipt.get("argv") != ["create", "-f", "-", "-o", "json"] or receipt.get("completion") != "observed" or type(receipt.get("exit")) is not int or receipt["exit"] != 0:
            continue
        body = json.loads(base64.b64decode(receipt.get("stdout_base64", ""), validate=True))
        if not isinstance(body, dict):
            raise ValueError("original creation is not a Kubernetes object; no recovery")
        if body.get("kind") == "Job" and body.get("metadata", {}).get("name") == name:
            if body["metadata"].get("namespace") != "boss-dev" or not body["metadata"].get("uid"):
                raise ValueError("original creation did not acknowledge the bounded Job identity")
            if not native_job_matches(body, intent["job"]):
                raise ValueError("original creation differs from retained intent; no recovery")
            acknowledged.append(body["metadata"]["uid"])
    if not acknowledged:
        raise NoJobAcknowledged("original Job creation is unknown; no recovery or retry")
    if len(acknowledged) != 1:
        raise ValueError("original Job creation is unknown or ambiguous; no recovery or retry")
    return intent, acknowledged[0]


def recover_start(name, root, local_root=None, transport=kube):
    """Recover an acknowledged launch; never create, replace or execute it."""
    if not re.fullmatch(r"dev-build-[0-9a-f]{16}", name):
        raise ValueError("recovery needs a controller-owned worker name")
    if retirement_requested(root, name) or (root / (name + ".json")).exists():
        raise ValueError("worker is already admitted or retirement was requested")
    if local_root is not None and (not local_root.is_absolute() or ".." in local_root.parts):
        raise ValueError("local source binding must be absolute without traversal")
    if launch_wrote_nothing(name, root):
        claims = [claim for claim in map(load_record, sorted(filter(is_run_claim, store_entries(root, "run-worker-*.json"))))
                  if claim.get("session") == name]
        door = "; ".join("`dev-build ensure-run %s %s --local-root %s` (what `boss dispatch %s --started --local-root %s` runs) "
                         "retries the allocation under the same identity" % (c["run"], c["source_head"], c["local_root"], c["run"], c["local_root"])
                         for c in claims) or "no run claims it, so there is nothing to retry"
        raise ValueError("%s has no launch intent: its admission stopped before launch wrote one, so nothing was created "
                         "and there is nothing to recover; %s" % (name, door))
    intent, job_uid = acknowledged_launch(name, root)
    expected = intent["job"]["spec"]["template"]["spec"]
    acknowledged = [job_uid]
    volume = load_record(root / (name + ".volume.json"))
    if volume.get("name") != name or not volume.get("uid"):
        raise ValueError("original private volume identity is unknown")
    record = lambda receipt: save_record(root / (name + ".recovery-" + uuid.uuid4().hex + ".json"), receipt)
    def read(argv):
        return kube_json(argv, transport=lambda command: transport(command, None), record=record)
    job = read(["get", "job", name])
    if job["metadata"].get("name") != name or job["metadata"].get("namespace") != "boss-dev" or job["metadata"].get("uid") != acknowledged[0] or not native_job_matches(job, intent["job"]):
        raise RuntimeError("acknowledged worker Job changed; no recovery")
    current_volume = read(["get", "pvc", name])
    if current_volume["metadata"].get("deletionTimestamp") is not None or current_volume["metadata"].get("name") != name or current_volume["metadata"].get("namespace") != "boss-dev" or current_volume["metadata"].get("uid") != volume["uid"] or not any(owner.get("kind") == "Job" and owner.get("name") == name and owner.get("uid") == acknowledged[0] for owner in current_volume["metadata"].get("ownerReferences", [])):
        raise RuntimeError("private volume identity or owner changed; no recovery")
    pods = read(["get", "pods", "-l", "job-name=" + name])["items"]
    if len(pods) != 1:
        raise RuntimeError("worker does not have one observed Pod; no recovery")
    pod = pods[0]
    if pod["metadata"].get("namespace") != "boss-dev" or not declared_matches(observed_pod_spec(pod["spec"]), expected):
        raise RuntimeError("worker Pod differs from retained intent; no recovery")
    workers = [status for status in pod.get("status", {}).get("containerStatuses", []) if status.get("name") == "worker"]
    if len(workers) != 1 or not workers[0].get("containerID") or not pod["metadata"].get("uid"):
        raise RuntimeError("worker incarnation is not observed; no recovery")
    session = Session(name, acknowledged[0], pod["metadata"]["name"], pod["metadata"]["uid"], workers[0]["containerID"], intent["head"], volume["uid"])
    error = session_error(session, pod)
    if error:
        raise RuntimeError(error)
    if local_root is not None and source_head(local_root, record) != intent["head"]:
        raise ValueError("local source differs from the retained launch; no recovery")
    save_record(root / (name + ".json"), asdict(session))
    if local_root is not None:
        save_record(root / (name + ".binding.json"), {"session": name, "local_root": str(local_root), "source_head": intent["head"]})
    return session


def lifecycle_module():
    """dev-lifecycle.py, published beside this controller."""
    path = Path(__file__).resolve().with_name("dev-lifecycle.py")
    spec = importlib.util.spec_from_file_location("dev_lifecycle", path)
    lifecycle = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(lifecycle)
    return lifecycle


def lifecycle_retire(root):
    """The UID-conditioned Job retirement `stop` and a failed launch share."""
    def retire(session):
        lifecycle = lifecycle_module()
        def read(argv):
            result = kube(argv)
            save_record(root / (session.job + ".authority-" + uuid.uuid4().hex + ".json"),
                        {"argv": argv, "exit": result.returncode,
                         "stdout_base64": base64.b64encode(result.stdout).decode("ascii"),
                         "stderr_base64": base64.b64encode(result.stderr).decode("ascii")})
            return result
        def delete(name, uid, record):
            client = lifecycle.existing_session(read)
            return client.delete_job(name, uid, record)
        return retire_worker(session, root, delete)
    return retire


def run_worker_path(root, run, suffix="json"):
    if str(uuid.UUID(run)) != run:
        raise ValueError("worker ownership requires the canonical run UUID")
    return root / ("run-worker-" + run + "." + suffix)


# Design 4e79c324: at most twice per run, each re-admission a link-once
# record, so two racing controllers collide rather than double-allocate.
RUN_WORKER_READMISSIONS = 2
RUN_CLAIM = re.compile(r"run-worker-[0-9a-f-]{36}(\.intent|\.readmit-[0-9]+)?\.json")


def is_run_claim(path):
    """A record naming a session a run holds: admitted, pending or re-admitted."""
    return RUN_CLAIM.fullmatch(path.name) is not None


def run_worker_chain(root, run, *, limit=None):
    """The run's pending claims, oldest first: its intent, then each re-admission.

    Each re-admission names the session it replaces, so the chain is read,
    never guessed, and its newest entry is the session the run holds.
    """
    intent_path = run_worker_path(root, run, "intent.json")
    if not intent_path.exists():
        return []
    chain = [load_record(intent_path, limit=limit)]
    for n in range(1, RUN_WORKER_READMISSIONS + 1):
        path = run_worker_path(root, run, "readmit-%d.json" % n)
        if not path.exists():
            break
        record = load_record(path, limit=limit)
        if (record.get("run") != run or record.get("replaces") != chain[-1].get("session")
                or record.get("local_root") != chain[0].get("local_root")):
            raise ValueError("run worker re-admission %d does not follow its chain" % n)
        chain.append(record)
    return chain


def capacity_readmission(run, name, head, local_root, root, chain, live, forge_has):
    """The next re-admission record after `name`'s capacity miss, or a refusal.

    Backlog d3b42c99: a worker that never placed on w-1 was retired and its
    run refused every later --started. Only the capacity cause re-opens
    admission (design 4e79c324); a deliberate stop keeps the old refusal.
    """
    final = "this run's worker retirement was requested; no replacement allocated"
    failure_path = root / (name + ".failure.json")
    failure = load_record(failure_path) if failure_path.exists() else {}
    if failure_cause_class(failure) != "capacity" or failure.get("name") != name or (root / (name + ".json")).exists():
        raise ValueError(final)
    ended = run_worker_path(root, run, "stopped.json")
    if ended.exists():
        raise ValueError("run %s was stopped (%s) after its worker %s missed capacity; a stopped run gets no worker; "
                         "no replacement allocated; dispatch a new run" % (run, load_record(ended).get("state", "stopped"), name))
    retired = root / (name + ".retired.json")
    observed = load_record(retired).get("session", {}) if retired.exists() else {}
    if (observed.get("job"), observed.get("job_uid")) != (name, failure.get("job_uid")):
        raise ValueError("worker %s missed capacity but its Job's retirement is not acknowledged by UID; `dev-build stop %s` "
                         "retires it, then run --started again; no replacement allocated" % (name, name))
    if live:
        raise ValueError("worker %s missed capacity and the run tree still has a live worker binding (%s); no replacement allocated"
                         % (name, live[0]["session"]))
    if len(chain) > RUN_WORKER_READMISSIONS:
        raise ValueError("this run's worker missed capacity again after %d re-admissions, the bound; no replacement allocated; "
                         "end this run refused and dispatch a fresh run once there is room" % RUN_WORKER_READMISSIONS)
    forge_has(head)
    record = {"schema":1,"run":run,"session":"dev-build-" + uuid.uuid4().hex[:16],"local_root":str(local_root),
              "source_head":head,"replaces":name,"cause_class":"capacity","cause":failure.get("cause")}
    save_record(run_worker_path(root, run, "readmit-%d.json" % len(chain)), record)
    return record


def ensure_run(run, head, local_root, root, launch_worker, inspect=None, head_at=None, *, forge_has, node=None):
    """Bind one native worker to this run, adopting its unique prebound tree.

    The controller keeps the identity BEFORE allocation or the API's receipt:
    an interrupted handoff is retried against that identity, never a new volume.
    Before that identity is kept for a new allocation, `forge_has(head)` asks
    the forge for the head (D5); it is a required port, so no caller can
    admit without asking. `node` is the host the run's building claim bills,
    read before this call: the bound worker's Pod must run there
    (`judge_placement`), and the receipt then names the node.
    """
    record_path = run_worker_path(root, run)
    intent_path = run_worker_path(root, run, "intent.json")
    if not local_root.is_absolute() or ".." in local_root.parts or local_root.resolve(strict=True) != local_root:
        raise ValueError("run worker needs an existing canonical absolute local root")
    try:
        linked = stat.S_ISREG((local_root / ".git").lstat().st_mode)
    except FileNotFoundError:
        linked = False
    if not linked:
        raise ValueError("a run worker requires its own linked worktree, never the shared checkout")
    if not re.fullmatch(r"[0-9a-f]{40}", head):
        raise ValueError("run worker needs an exact source head")
    record_read = lambda receipt: save_record(root / ("run-worker-" + run + ".source-" + uuid.uuid4().hex + ".json"), receipt)
    actual = head_at(local_root) if head_at else source_head(local_root, record_read)
    if actual != head:
        raise ValueError("the run worker source changed before admission")
    inspect = inspect or (lambda session: observe(session, root))
    tree_lock = hashlib.sha256(str(local_root).encode()).hexdigest()
    with controller_lock(run_worker_path(root, run, "lock")), controller_lock(root / ("worker-tree-" + tree_lock + ".lock")):
        remembered = load_record(record_path) if record_path.exists() else None
        chain = run_worker_chain(root, run)
        pending = chain[-1] if chain else None
        intent = remembered or pending
        if intent and (intent.get("run") != run or intent.get("local_root") != str(local_root)):
            raise ValueError("this run already owns a worker for another tree")
        bindings = [load_record(path) for path in store_entries(root, "dev-build-*.binding.json")]
        live = [b for b in bindings if b.get("local_root") == str(local_root) and not retirement_requested(root, b["session"])]
        if len(live) > 1:
            raise ValueError("the run tree has multiple live worker bindings; no worker allocated")
        def allocate(name):
            # The refusal of a capacity miss names this run's own retry.
            try:
                launch_worker(name, head, local_root)
            except LaunchRefused as refused:
                failure = root / (name + ".failure.json")
                if not failure.exists() or failure_cause_class(load_record(failure)) != "capacity":
                    raise
                left = RUN_WORKER_READMISSIONS + 1 - len(run_worker_chain(root, run))
                raise LaunchRefused("%s; this run %s" % (refused, (
                    "keeps its claim on a fresh worker: `boss dispatch %s --started --local-root %s` again allocates one "
                    "(%d re-admission(s) left)" % (run, local_root, left)) if left > 0 else (
                    "has used its %d re-admissions: end it refused and dispatch a fresh run" % RUN_WORKER_READMISSIONS))) from None
        if intent:
            name = intent["session"]
            if retirement_requested(root, name):
                if remembered:
                    raise ValueError("this run's worker retirement was requested; no replacement allocated")
                pending = capacity_readmission(run, name, head, local_root, root, chain, live, forge_has)
                name = pending["session"]
                allocate(name)
            elif not remembered and not live and launch_wrote_nothing(name, root):
                # Backlog 74229190: the run intent names an identity whose
                # launch stopped in its reads, so the record proves nothing
                # was created; retry under that identity, as the docstring
                # promises. Records are never replaced (save_record), so the
                # retry is at the head the intent names, and a stopped run
                # stays stopped: stop-run already recorded it not-admitted.
                ended = run_worker_path(root, run, "stopped.json")
                if ended.exists():
                    raise ValueError("run %s was stopped (%s) before worker admission %s created anything; a stopped run gets no worker; dispatch a new run"
                                     % (run, load_record(ended).get("state", "stopped"), name))
                if pending.get("source_head") != head:
                    raise ValueError("worker admission %s stopped before its launch intent, so nothing was created; it is retried only at the head "
                                     "this run's intent names, %s, and this tree is at %s: check that head out and retry, or stop this run; no new allocation"
                                     % (name, pending.get("source_head"), head))
                forge_has(head)
                allocate(name)
            elif not live or live[0]["session"] != name:
                raise ValueError("worker admission %s is retained; use `dev-build recover-start %s --local-root %s` or stop this run; no new allocation" % (name, name, local_root))
        else:
            name = live[0]["session"] if live else "dev-build-" + uuid.uuid4().hex[:16]
            owner_path = root / (name + ".run-owner.json")
            if owner_path.exists() and load_record(owner_path).get("run") != run:
                raise ValueError("the tree's worker belongs to another run")
            if not live:
                # D5: a head the forge cannot serve is refused HERE, before
                # the run intent below is written, so a refusal spends no
                # allocation and leaves the run admittable once it is pushed.
                # Adopting a live worker allocates nothing, so asks nothing.
                forge_has(head)
            pending = {"schema":1,"run":run,"session":name,"local_root":str(local_root),"source_head":head}
            save_record(intent_path, pending)
            if not live:
                allocate(name)
        binding = load_record(root / (name + ".binding.json"))
        session = Session(**load_record(root / (name + ".json")))
        if binding.get("local_root") != str(local_root):
            raise ValueError("the worker no longer names this run's tree")
        same_worker(binding, session, head)
        placed = judge_placement(run, name, node, inspect(session))
        owner_path = root / (name + ".run-owner.json")
        owner = {"run":run,"session":name,"local_root":str(local_root)}
        with receipt_publication_lock(root, name):
            if owner_path.exists():
                if load_record(owner_path) != owner:
                    raise ValueError("the worker belongs to another run")
            else:
                save_record(owner_path, owner)
        observed = {**(remembered or pending), "native":asdict(session)}
        if remembered:
            if observed != remembered:
                raise ValueError("the run's native worker identity changed")
        else:
            save_record(record_path, observed)
        # The receipt names the judged node; the record keeps its shape.
        return {**observed, "node": placed} if placed else observed


def owned_runs(root, after="", limit=32, retired_after="", unowned_after=""):
    """Read a bounded, rotating page of controller-owned run handles (B3).

    No API state authorizes a name or UID: stop_run rechecks the private
    record under its lock. A cursor only schedules observations, never stops.
    """
    if after:
        run_worker_path(root, after)
    if retired_after:
        run_worker_path(root, retired_after)
    if not 1 <= limit <= 32:
        raise ValueError("owned-run inventory limit must be between 1 and 32")
    handles = set()
    claim_paths = list(store_entries(root, "run-worker-*.json"))
    for path in claim_paths:
        match = re.fullmatch(r"run-worker-([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?:\.intent)?\.json", path.name)
        if match:
            run_worker_path(root, match[1])
            handles.add(match[1])
    ended = {run for run in handles if os.path.lexists(run_worker_path(root, run, "stopped.json"))}
    def rotate(values, cursor):
        return sorted(run for run in values if run > cursor) + sorted(run for run in values if run <= cursor)
    active = rotate(handles - ended, after)
    retired = rotate(ended, retired_after)
    # Reserve a catchup slot, so failures publishing a prior receipt do
    # not starve; prioritize new owners over years of stopped history.
    active = active[:max(1, limit - 1) if retired else limit]
    retired = retired[:limit - len(active)]
    ordered = active + retired
    rows = []
    def read_owned(run):
        with controller_lock(run_worker_path(root, run, "lock"), wait=False):
            path = run_worker_path(root, run)
            owned = load_record(path) if path.exists() else run_worker_chain(root, run)[-1]
            if owned.get("run") != run or not re.fullmatch(r"dev-build-[0-9a-f]{16}", owned.get("session", "")):
                raise ValueError("owned-run inventory identity differs from its handle")
            if not re.fullmatch(r"[0-9a-f]{40}", owned.get("source_head", "")):
                raise ValueError("owned-run inventory source identity is invalid")
            if path.exists():
                session = Session(**owned["native"])
                if session.job != owned["session"] or session.source_head != owned["source_head"] or load_record(root / (session.job + ".json")) != owned["native"]:
                    raise ValueError("owned-run inventory native identity changed")
                owner = load_record(root / (session.job + ".run-owner.json"))
                if owner != {"run":run,"session":session.job,"local_root":owned["local_root"]}:
                    raise ValueError("owned-run inventory owner identity changed")
            ended = run_worker_path(root, run, "stopped.json")
            receipt = load_record(ended) if ended.exists() else None
            if receipt and receipt.get("run") != run:
                raise ValueError("owned-run retirement identity changed")
            return {"run":run,"session":owned["session"],"source_head":owned["source_head"],
                    "retirement":receipt}
    for run in ordered[:limit]:
        try:
            rows.append(read_owned(run))
        except ControllerLockBusy as error:
            # Older reclaim readers keep the worker using the error field.
            rows.append({"run":run,"busy":True,"error":str(error)})
        except (OSError, ValueError, KeyError, TypeError) as error:
            # One corrupt/unread record must neither acquire authority nor
            # starve later valid owners. The caller records this refusal.
            rows.append({"run":run,"error":str(error)})
    unowned = []
    claimed = set()
    claim_error = None
    for path in claim_paths:
        if is_run_claim(path):
            try:
                claim = load_record(path)
                if claim.get("session"):
                    claimed.add(claim["session"])
            except (OSError, ValueError, KeyError, TypeError) as error:
                claim_error = str(error)
    names = sorted({path.name.removesuffix(".binding.json") for path in store_entries(root, "dev-build-*.binding.json")}
                   | {path.stem for path in store_entries(root, "dev-build-*.json")
                      if re.fullmatch(r"dev-build-[0-9a-f]{16}\.json", path.name)})
    if unowned_after and not re.fullmatch(r"dev-build-[0-9a-f]{16}", unowned_after):
        raise ValueError("invalid unmatched-worker inventory cursor")
    # Requested retirement is not GC, but it must not bury a still-unretired
    # allocation behind years of immutable retirement records.
    retiring = {name: any(os.path.lexists(root / (name + suffix))
                         for suffix in (".retire-intent.json", ".retired.json")) for name in names}
    names.sort(key=lambda name: (retiring[name], name))
    if unowned_after in names:
        names = names[names.index(unowned_after) + 1:]
    for name in names:
        try:
            owner_path = root / (name + ".run-owner.json")
            if os.path.lexists(owner_path):
                owner = load_record(owner_path)
                record = load_record(run_worker_path(root, owner["run"]))
                native = load_record(root / (name + ".json"))
                binding = load_record(root / (name + ".binding.json"))
                if (record.get("run") != owner["run"] or record.get("session") != name
                        or owner.get("session") != name or record.get("local_root") != owner.get("local_root")
                        or record.get("native") != native or binding.get("local_root") != owner.get("local_root")
                        or binding.get("session") != name or binding.get("source_head") != native.get("source_head")):
                    raise ValueError("unread or inconsistent run ownership; native liveness UNKNOWN")
                continue
            if claim_error is not None:
                raise ValueError("run claims unread; native liveness UNKNOWN: " + claim_error)
            binding, session = unowned_worker(name, root, claimed)
            unowned.append({"session":name,"local_root":binding["local_root"],
                            "native":asdict(session),"state":"controller binding without a run; native liveness UNKNOWN",
                            "retirement_requested":retiring[name],
                            "retire_door":"/work/tools/dev-control/dev-build stop-unowned %s --job-uid %s" % (name, shlex.quote(session.job_uid))})
        except (OSError, ValueError, KeyError, TypeError) as error:
            unowned.append({"session":name,"error":str(error)})
        if len(unowned) > limit:
            break
    truncated = len(unowned) > limit
    unowned = unowned[:limit]
    return {"runs":rows,"next":active[-1] if active else "",
            "retirement_request_route":True,
            "retired_next":retired[-1] if retired else "",
            "unowned_workers":unowned,"unowned_inventory_version":1,
            "unowned_next":unowned[-1]["session"] if truncated else "",
            "unowned_inventory_truncated":truncated}


def unowned_worker(name, root, claimed=None):
    """Private identity only: an inventory row never proves native liveness."""
    if not re.fullmatch(r"dev-build-[0-9a-f]{16}", name):
        raise ValueError("invalid worker session name")
    binding = load_record(root / (name + ".binding.json"))
    session = Session(**load_record(root / (name + ".json")))
    local = Path(binding["local_root"])
    if (binding["session"] != name or session.job != name or binding["source_head"] != session.source_head
            or not local.is_absolute() or ".." in local.parts or not session.job_uid or not session.volume_uid):
        raise ValueError("unowned worker binding or native identity changed")
    if os.path.lexists(root / (name + ".run-owner.json")):
        raise ValueError("worker has a run owner; use stop-run")
    # An interrupted admission can claim a worker before publishing its
    # run-owner record. Unread records are uncertainty, never permission.
    if claimed is None:
        claimed = set()
        for path in store_entries(root, "run-worker-*.json"):
            if is_run_claim(path):
                claim = load_record(path)
                if claim.get("session"):
                    claimed.add(claim["session"])
    if name in claimed:
        raise ValueError("worker is claimed by a run; use stop-run")
    return binding, session


def stop_unowned(name, job_uid, root, retire):
    """Explicit retirement of one private, run-unclaimed native identity.

    This never guesses a run owner or selects a worker from a live list.
    Existing lifecycle retirement still re-observes and UID-fences the
    native resources. Its ACK remains distinct from physical collection.
    """
    with controller_lock(root / "checkout-renewal.lock"):
        binding, _ = unowned_worker(name, root)
        tree_lock = hashlib.sha256(binding["local_root"].encode()).hexdigest()
        with controller_lock(root / ("worker-tree-" + tree_lock + ".lock")):
            binding, session = unowned_worker(name, root)
            if session.job_uid != job_uid:
                raise ValueError("worker Job UID differs; nothing retired")
            receipt = root / (name + ".unowned-retirement.json")
            if receipt.exists():
                previous = load_record(receipt)
                if (previous.get("session") != name or previous.get("native") != asdict(session)
                        or previous.get("local_root") != binding["local_root"]):
                    raise ValueError("unowned retirement receipt identity changed")
                return previous
            result = {"session":name,"native":asdict(session),"local_root":binding["local_root"],
                      "retirement":retire(session)}
            save_record(receipt, result)
            return result


def stop_run(run, root, stop_worker, *, requested_via="cli"):
    """Stop only the native worker the controller recorded for this run."""
    record_path = run_worker_path(root, run)
    ended_path = run_worker_path(root, run, "stopped.json")
    with controller_lock(run_worker_path(root, run, "lock")):
        if ended_path.exists():
            ended = load_record(ended_path)
            if ended.get("run") != run:
                raise ValueError("retired worker record names another run")
            return ended
        chain = run_worker_chain(root, run)
        if not record_path.exists() and not chain:
            return {"run":run,"state":"no-worker"}
        # A re-admitted run holds the chain's newest session (4e79c324).
        owned = load_record(record_path) if record_path.exists() else chain[-1]
        if owned.get("run") != run:
            raise ValueError("run worker record names another run")
        name = owned["session"]
        if record_path.exists():
            if load_record(root / (name + ".json")) != owned["native"]:
                raise ValueError("native run worker identity changed; nothing stopped")
        elif not (root / (name + ".intent.json")).exists():
            # launch publishes this intent before its FIRST native create.
            # A budget refusal precedes it and left no resource to retire.
            result = {"run":run,"session":name,"state":"not-admitted",
                      "note":"no native launch intent: allocation stopped before any create"}
            save_record(ended_path, result)
            return result
        # An unadmitted launch may still own a PVC. The existing stop door
        # handles both its acknowledged Job and a volume with no Job owner.
        # The attempt, not a later publication, supplies these facts.
        # Cached old receipts stay unchanged and cannot acquire a fresh
        # timestamp merely because the observer retries its API PATCH.
        preexisting = any(os.path.lexists(root / (name + suffix))
                          for suffix in (".retire-intent.json", ".retired.json"))
        requested = int(time.time())
        result = {"run":run,"session":name,"retirement_preexisting":preexisting,
                  "retirement_requested_via":requested_via,
                  "retirement_requested_at_epoch":requested,"retirement":stop_worker(name)}
        save_record(ended_path, result)
        return result


def arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="verb", required=True)
    sub.add_parser("renew-checkout")
    start = sub.add_parser("start")
    start.add_argument("head")
    start.add_argument("--local-root", type=Path)
    ensure = sub.add_parser("ensure-run")
    ensure.add_argument("run")
    ensure.add_argument("head")
    ensure.add_argument("--local-root", type=Path, required=True)
    seed = sub.add_parser("seed", help="build one compiled copy of main, time a clone of it, or read either as JSON")
    seed.add_argument("act", choices=("build", "prove", "read"))
    seed.add_argument("subject", help="build: a commit on main; prove: dev-seed-<12 hex>; read: either's name")
    stop_owned = sub.add_parser("stop-run")
    stop_owned.add_argument("run")
    stop_owned.add_argument("--requested-via", choices=("cli", "reclaim"), default="cli")
    inventory = sub.add_parser("owned-runs")
    inventory.add_argument("--after", default="")
    inventory.add_argument("--retired-after", default="")
    inventory.add_argument("--limit", type=int, default=32)
    inventory.add_argument("--unowned-after", default="")
    unowned_stop = sub.add_parser("stop-unowned", help="retire one controller binding with no run owner; exact Job UID required")
    unowned_stop.add_argument("session")
    unowned_stop.add_argument("--job-uid", required=True)
    recover = sub.add_parser("recover-start")
    recover.add_argument("session")
    recover.add_argument("--local-root", type=Path)
    run = sub.add_parser("exec")
    run.add_argument("--stdin", action="store_true", help="forward the caller's stdin to the worker")
    run.add_argument("session")
    run.add_argument("argv", nargs=argparse.REMAINDER)
    stop = sub.add_parser("stop")
    stop.add_argument("session")
    auto = sub.add_parser("exec-auto")
    auto.add_argument("--stdin", action="store_true", help="forward the caller's stdin to the worker")
    auto.add_argument("--worker-env", action="append", default=[])
    auto.add_argument("--notfound-channel", type=Path)
    auto.add_argument("argv", nargs=argparse.REMAINDER)
    for verb in ("put", "get"):
        transfer = sub.add_parser(verb)
        transfer.add_argument("session")
        transfer.add_argument("path")
    sub.choices["put"].add_argument("--allow-empty", action="store_true",
                                    help="write an empty file when stdin gives zero bytes (refused otherwise)")
    roll_up = sub.add_parser("roll-up", help="archive the exec receipts of runs closed seven days, one archive per "
                                              "run, and release the flat originals (design bb3b00c6); one JSON "
                                              "line per run, then the pass")
    roll_up.add_argument("act", choices=("plan", "release"), help="plan writes nothing")
    roll_up.add_argument("--runs", type=int, default=16, help="try at most this many runs")
    roll_up.add_argument("--seconds", type=int, default=300, help="start no run after this long")
    roll_up.add_argument("--from", dest="start", default="", help="the `next` of the pass before")
    receipt = sub.add_parser("receipt", help="a run's exec receipts, each observed, interrupted, unproven, active, "
                                             "lost or unjudged, newest first, as JSON (design 141be047 D4)")
    receipt.add_argument("--run", required=True,
                         help="the run's full lowercase id; exit 75 and no list when the id is not canonical, or "
                              "when the run's archive stands but does not verify. An empty list is no receipt "
                              "found under that id, which a wrong id answers too")
    receipt.add_argument("--head", help="only receipts for commands run on this head")
    output_kind = receipt.add_mutually_exclusive_group()
    output_kind.add_argument("--archive", type=Path,
                         help="write the whole run's exact started and terminal records and decoded streams to "
                              "this new file (receipt-archive.py); exit 3 when it names anything UNKNOWN, "
                              "4 when a step after the link failed or the path's identity could not be read")
    output_kind.add_argument("--placement-failures", action="store_true",
                             help="read bounded historical launch failures as JSON; refuses a missing worker chain "
                                  "and cannot clear a placement alarm")
    receipt.add_argument("argv", nargs=argparse.REMAINDER, help="-- then a prefix of the command as typed")
    return parser


def parse_arguments(argv=None):
    parser = arguments()
    args = parser.parse_args(argv)
    # Backlog 056fc8b6: after the session, --stdin fell into the worker's
    # argv ('--stdin', '--', 'cat') and failed naming a missing program.
    if args.verb == "exec" and args.argv[:1] == ["--stdin"]:
        parser.error("--stdin goes before the session (exec --stdin <session> -- <argv>); "
                     "after it, it would be the worker's command")
    return args


def main(argv=None, root=Path("/work/home/.config/boss/workers")):
    args = parse_arguments(argv)
    # D2: a verb that runs a worker command records a SIGTERM or SIGHUP as
    # an interrupted receipt before it exits, rather than vanishing.
    archiving = args.verb == "receipt" and args.archive is not None
    with trapped_interruptions(args.verb in ("exec", "exec-auto", "put", "get", "roll-up") or archiving):
        return run_verb(args, root)


def archive_receipts(args, root):
    """`receipt --archive`: the run's exact originals, not its summary.

    Backlog 25022367 (2026-11-23): every archive of a run's controller
    records was hand-built, and run c893a508's held 57 summaries and no
    started record. receipt-archive.py, published beside this controller,
    reads only the records the summary names and writes one new file. The
    archive is the WHOLE run, so a --head or command filter is refused
    rather than producing a partial archive that looks complete.
    """
    if args.head is not None or [a for a in args.argv if a != "--"]:
        raise ValueError("--archive takes the whole run; --head and a command prefix filter the summary only")
    module = receipt_archive_module()
    try:
        answer = module.archive(root, args.run, args.archive, lambda: exec_receipts(root, args.run))
    except Interrupted as error:
        # Said from the path itself, read now: the archive links only a
        # file it has round-tripped, and never over another.
        stands = os.path.lexists(args.archive)
        print("dev-build: receipt archive INTERRUPTED — %s; %s" % (
            error, "a file stands at %s" % args.archive if stands
            else "nothing stands at %s and its temporary is removed" % args.archive), file=sys.stderr)
        return 128 + error.signum
    print(json.dumps(answer))
    if answer["post_publication_errors"]:
        # Review 5ae510bd B1 (2026-11-23): a step after the link failed. The
        # archive was linked, so this is no refusal: say what stands and
        # what is unconfirmed, and exit 4, ahead of complete's 3, which the
        # JSON above still states.
        failed = "; ".join("%s failed: %s" % (e["step"], e["error"]) for e in answer["post_publication_errors"])
        if answer["identity"] != "confirmed":
            # Review a2bb8fd1 B1: the path's identity was not read, so
            # nothing is said to stand there; the kept temporary is named.
            print("dev-build: receipt archive linked at %s, its identity there UNKNOWN: %s; the archive verified "
                  "(%d bytes, sha256 %s) is kept at %s (identity %s); nothing is claimed at the path, retried or "
                  "removed" % (answer["artifact"], failed, answer["bytes"], answer["sha256"],
                               answer["retained"]["path"], answer["retained"]["identity"]), file=sys.stderr)
        else:
            print("dev-build: receipt archive PUBLISHED at %s (%d bytes, sha256 %s), durable %s; UNCONFIRMED after "
                  "the link: %s; nothing is retried or removed" % (
                      answer["artifact"], answer["bytes"], answer["sha256"], str(answer["durable"]).lower(), failed),
                  file=sys.stderr)
        return 4
    return 0 if answer["complete"] else 3


def run_verb(args, root):
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    if root.is_symlink() or root.stat().st_uid != os.getuid() or root.stat().st_mode & 0o077:
        raise ValueError("unsafe controller session directory")
    renewed = None
    # Backlog 14849e85: exec-auto from /work/boss is no longer refused
    # outright; auto_binding takes its tree from the run named on the
    # line, and refuses (naming the run-bound trees) when none is named.
    if args.verb == "renew-checkout":
        if os.getcwd() != "/work/boss":
            raise ValueError("renew-checkout is only for the exact shared checkout /work/boss")
        config = load_record(Path(__file__).resolve().parents[2] / "config.json")
        record = lambda receipt: save_record(root / ("checkout-observation-" + uuid.uuid4().hex + ".json"), receipt)
        renewed = checkout_worker(os.getcwd(), root, lambda argv: kube_json(argv, record=record),
            lifecycle_retire(root),
            lambda name, head, local: launch_beside_checks(head, config, root, local, name=name, print_session=False),
            lambda name, local: recover_start(name, root, local), lambda local: source_head(local, record),
            release_failed=lambda name: stop(name, root, lifecycle_retire(root)), require_renewal=args.verb == "renew-checkout")
        if args.verb == "renew-checkout":
            print(json.dumps(renewed))
            return 0
    if args.verb == "owned-runs":
        print(json.dumps(owned_runs(root, args.after, args.limit, args.retired_after, args.unowned_after)))
        return 0
    if args.verb == "roll-up":
        return roll_up_verb(args, root)
    if args.verb == "receipt" and args.archive is not None:
        return archive_receipts(args, root)
    if args.verb == "receipt" and args.placement_failures:
        if args.head is not None or [a for a in args.argv if a != "--"]:
            raise ValueError("--placement-failures reads all placement attempts for the run")
        print(json.dumps(placement_failures(root, args.run)))
        return 0
    if args.verb == "receipt":
        prefix = args.argv[1:] if args.argv[:1] == ["--"] else args.argv
        print(json.dumps({"run": args.run, "head": args.head, "argv_prefix": prefix,
                          "receipts": exec_receipts(root, args.run, args.head, prefix)}))
        return 0
    if args.verb == "stop-unowned":
        print(json.dumps(stop_unowned(args.session, args.job_uid, root, lifecycle_retire(root))))
        return 0
    if args.verb == "ensure-run":
        config = load_record(Path(__file__).resolve().parents[2] / "config.json")
        # THE CLAIM'S HOST IS READ BEFORE THE WORKER IS ASKED FOR (backlog
        # 5608c1a2; review 593436d2 R1): `boss dispatch --started` claims
        # building first, so the draw is on the record here. A launched
        # worker is required onto that node; an adopted one is judged to
        # run there. A run whose claim draws no host, or holds none yet (a
        # launch's worker precedes the harness's claim), places as before
        # and is judged at the --started that claims.
        node = run_claimed_node(args.run)
        def allocate(name, head, local):
            return launch_beside_checks(head, config, root, local, run=args.run, node=node, name=name, print_session=False)
        def forge_has(head):
            receipt = lambda r: save_record(run_worker_path(root, args.run, "forge-" + uuid.uuid4().hex + ".json"), r)
            return forge_holds(head, config["forge_url"], root, receipt)
        receipt = ensure_run(args.run, args.head, args.local_root, root, allocate, forge_has=forge_has, node=node)
        print(json.dumps({**receipt, **judged_beside_a_check(root, receipt["session"])}))
        return 0
    if args.verb == "stop-run":
        # Reclaim labels its request route. This describes the receipt's
        # origin for consumers and grants no authority to stop the worker.
        print(json.dumps(stop_run(args.run, root, lambda name: stop(name, root, lifecycle_retire(root)),
                                  requested_via=args.requested_via)))
        return 0
    if args.verb == "seed":
        print(json.dumps(seed_verb(args, root)))
        return 0
    if args.verb == "start":
        config = load_record(Path(__file__).resolve().parents[2] / "config.json")
        local_root = args.local_root
        if local_root is not None and (not local_root.is_absolute() or ".." in local_root.parts):
            raise ValueError("local source binding must be an absolute path without traversal")
        launch_beside_checks(args.head, config, root, local_root)
        return 0
    if args.verb == "recover-start":
        print(json.dumps(asdict(recover_start(args.session, root, args.local_root))))
        return 0
    if args.verb == "stop":
        argv = []
    elif args.verb in ("put", "get"):
        argv = source_file_argv(args.verb, args.path)
        if args.verb == "put":
            argv = source_file_argv(args.verb, args.path, hand_put_mode(root, args.session, args.path))
    else:
        argv = args.argv[1:] if args.argv[:1] == ["--"] else args.argv
    # D3: the command as the caller typed it, before any mapping, so a
    # reader asks for `/bin/bash infra/gate.sh --lint` and finds it.
    typed = list(argv) if args.verb in ("exec", "exec-auto") else None
    if args.verb == "exec-auto":
        cwd = os.getcwd()
        bindings = [load_record(path) for path in store_entries(root, "dev-build-*.binding.json")]
        binding, cwd = (renewed, cwd) if renewed else auto_binding(
            root, bindings, cwd, caller_run(), lambda b: retirement_requested(root, b["session"]))
        args.session = binding["session"]
        reader = argv
        argv = bound_argv(binding, cwd, argv)
        argv = probe_argv(argv, args.worker_env)
    if not re.fullmatch(r"dev-build-[0-9a-f]{16}", args.session):
        raise ValueError("unknown controller session name")
    if args.verb in ("put", "exec"):
        hand_door_binding(root, args.session, os.getcwd(), caller_run())
    if args.verb == "stop":
        print(json.dumps(stop(args.session, root, lifecycle_retire(root))))
        return 0
    session = Session(**load_record(root / (args.session + ".json")))
    if retirement_requested(root, session.job):
        raise ValueError("worker retirement is already requested; no execution or local fallback")
    # D1/D3: every exec record names the run owning this worker and the
    # sha it was admitted at; `head` is the tree the command ran on, known
    # only once follow() has carried the worker there, and a hand exec by
    # id runs on whatever the worker holds, puts included, so it names none.
    owner = run_owner(root, args.session)
    worker_binding = binding if args.verb == "exec-auto" else None

    def diagnose_volume(result, phase, record, *, reported_only=False):
        enospc = worker_reports_enospc(result)
        if reported_only and not enospc:
            return
        try:
            read = bound_exec(worker_binding, session, volume_argv(), b"",
                              lambda argv, data: kube(argv, data, timeout=30), observe, record)
        except (ValueError, RuntimeError, OSError, subprocess.TimeoutExpired) as error:
            read = error
        note = full_volume_note(read, enospc, phase)
        if note:
            print(note, file=sys.stderr)

    synced = None
    if args.verb == "exec-auto":
        local_root = Path(binding["local_root"])
        git_record = lambda receipt: save_record(root / (args.session + ".source-" + uuid.uuid4().hex + ".json"), receipt)
        current_head = source_head(local_root, git_record)
        same_worker(binding, session, current_head)
        # A commit since the last exec-auto is shipped before this one runs
        # (ceea10b8); a head that cannot be followed refuses, naming stop.
        # The held head is read under the session's lock (b831d89e B1).
        sync_record = exec_recorder(root, args.session, run=owner, head=None, admitted_head=session.source_head)

        def ship_worker_source(ship_argv, stdin):
            result = bound_exec(binding, session, ship_argv, stdin, kube, observe, sync_record)
            if result.returncode:
                diagnose_volume(result, "source sync", sync_record, reported_only=True)
            return result

        held, synced = follow(session, binding, current_head, root,
                              lambda git_args, stdin=None: local_git(local_root, git_args, git_record, stdin=stdin),
                              ship_worker_source)
        if synced != held:
            print("dev-build: the worker followed this worktree from %s to %s through the put door; per-path receipts in %s"
                  % (held, synced, root / ("%s.sync-%s.json" % (args.session, held))), file=sys.stderr)
        check_binding(binding, session, current_head, synced)
        handed = edit_level_hand_in(reader, cwd, binding["local_root"], args.worker_env, lambda: door_read(EDIT_LEVEL_PATH))
    elif args.verb == "exec":
        # Backlog fa72c9fa (2026-10-22): a hand `exec` by id runs argv as
        # given from the worker's workingDir, so a pre-flight run that way
        # was handed nothing and the lint answered CANNOT ANSWER (HTTP 000).
        handed = edit_level_hand_in(argv, WORKER_SOURCE, WORKER_SOURCE, [], lambda: door_read(EDIT_LEVEL_PATH))
    else:
        handed = []
    if handed:
        print("dev-build: the instance's edit level was read through the door and is handed to the worker as BOSS_EDIT_LEVEL_ANSWER",
              file=sys.stderr)
        argv = ["/usr/bin/env", "--", *handed, *argv]
    # stdin is plain worker input; returned bytes never become a host
    # command or a successful execution envelope.
    channel = args.notfound_channel if args.verb == "exec-auto" else None
    fd = probe_channel(channel) if channel is not None else None
    remote_channel = "/workspace/tmp/notfound-" + uuid.uuid4().hex
    if fd is not None:
        argv = ["/usr/bin/env", "--", "BOSS_PROBE_NOTFOUND=" + remote_channel, *argv]
    record = exec_recorder(root, args.session, run=owner, head=synced, admitted_head=session.source_head)
    try:
        result = bound_exec(
            worker_binding, session, argv, caller_input(args.verb, getattr(args, "stdin", False), sys.stdin, getattr(args, "allow_empty", False)),
            kube, observe, exec_recorder(root, args.session, run=owner, head=synced,
                                         admitted_head=session.source_head, caller_argv=typed),
            group=args.verb in ("exec", "exec-auto"))
        if fd is not None:
            telemetry = bound_exec(binding, session, telemetry_argv(remote_channel), b"", kube, observe, record)
            if telemetry.returncode or len(telemetry.stdout) > 1024 * 1024:
                raise RuntimeError("worker telemetry retrieval failed; execution evidence retained")
            current = channel.stat(follow_symlinks=False)
            opened = os.fstat(fd)
            if (current.st_ino, current.st_dev) != (opened.st_ino, opened.st_dev):
                raise RuntimeError("parent telemetry channel was replaced; no write to replacement")
            # Candidate command names remain untrusted telemetry. They
            # can neither select this target nor authorize an effect.
            os.write(fd, telemetry.stdout)
    finally:
        if fd is not None:
            os.close(fd)
    sys.stdout.buffer.write(result.stdout)
    sys.stderr.buffer.write(result.stderr)
    # 29a970a3: preserve the output and exit. A failed command gets an
    # observation; for source puts, only a reported ENOSPC prompts one.
    if result.returncode and args.verb in ("exec", "exec-auto", "put"):
        diagnose_volume(result, args.verb, record, reported_only=args.verb == "put")
    return result.returncode


def cli():
    try:
        return main()
    except Interrupted as error:
        # D2: the command's outcome is unknown, so it is unproven, and it
        # is recovered by running it again, never by reading a log tail.
        print("dev-build: INTERRUPTED — %s; its receipt says interrupted, outcome unknown, and `dev-build "
              "receipt --run <run>` reads it; run the command again to prove it" % error, file=sys.stderr)
        return 128 + error.signum
    except (ValueError, RuntimeError, OSError, subprocess.TimeoutExpired, json.JSONDecodeError) as error:
        print("dev-build: REFUSED — " + str(error), file=sys.stderr)
        return 75


if __name__ == "__main__":
    sys.exit(cli())
