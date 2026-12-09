"""Qualify one retained PostgreSQL sidecar cgroup sample for width trial D3.

Usage: python3 postgres-sidecar-evidence.py GATE_RUN POD_UID CONTAINER_ID TEST_FINISHED_AT < sample.json

Copy the expected identities and test-finish timestamp from the gate and
native Pod records. The sample must carry the observed gate_run, pod_uid,
container ("postgres"), container_id, restart_count and captured_at,
plus a cgroup object with the raw memory.peak and memory.max file text
from that container. A qualified observer supplies the original bytes.
This offline reader checks identity, timing and shape.

Usage: python3 postgres-sidecar-evidence.py sample < receipt.json

prints that sample from a gate-run's recorded receipt (backlog 4d3550a8).
It has two authors. The runner read the cgroup text through the sidecar's
own server after every check and named its gate-run and pod from its own
environment (runtime_evidence.postgres_sidecar, runtime-evidence.py); the
conductor read the pod's uid and the sidecar's container id and restart
count from the kubelet (recorded_by.pod_uid and recorded_by.containers,
carried_verdict.rs). The two must name the same pod, or nothing is
printed: a container id is only this reading's when the pod is.
"""

import argparse
from datetime import datetime
from hashlib import sha256
import json
import re
import sys


MAX_SAMPLE_BYTES = 4096
# A recorded receipt: the runner bounds its runtime evidence to 64 KiB, and
# the whole receipt measured 70,650 bytes on train gate 1d989715
# (2026-12-02); four times that leaves room without leaving no bound.
MAX_RECEIPT_BYTES = 512 * 1024
GIB = 1 << 30
SIDECAR_LIMIT = 9 * GIB
UUID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")
CONTAINER_ID = re.compile(r"containerd://[0-9a-f]{64}")
UTC = re.compile(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(?:\.(\d{1,9}))?Z", re.ASCII)
COUNTER = re.compile(r"[0-9]{1,20}\n?")


def unique_object(pairs):
    row = dict(pairs)
    if len(row) != len(pairs):
        raise ValueError("duplicate object key")
    return row


def timestamp(value):
    match = UTC.fullmatch(value) if isinstance(value, str) else None
    if match is None:
        raise ValueError("sample or test-finish timestamp must be UTC RFC 3339")
    seconds, fraction = match.groups()
    try:
        return datetime.fromisoformat(seconds), int((fraction or "").ljust(9, "0"))
    except ValueError:
        raise ValueError("sample or test-finish timestamp is invalid") from None


def counter(cgroup, name):
    raw = cgroup.get(name) if isinstance(cgroup, dict) else None
    if not isinstance(raw, str) or COUNTER.fullmatch(raw) is None:
        raise ValueError(f"cgroup {name} is unread or invalid")
    value = int(raw)
    if value > (1 << 64) - 1:
        raise ValueError(f"cgroup {name} exceeds its counter range")
    return value


def qualify(raw, expected):
    if not UUID.fullmatch(expected.gate_run) or not UUID.fullmatch(expected.pod_uid):
        raise ValueError("expected gate-run or Pod identity is invalid")
    if not CONTAINER_ID.fullmatch(expected.container_id):
        raise ValueError("expected PostgreSQL container identity is invalid")
    if not raw:
        raise ValueError("no sidecar sample")
    if len(raw) > MAX_SAMPLE_BYTES:
        raise ValueError("sidecar sample exceeds the byte bound")
    try:
        sample = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)
    except (ValueError, RecursionError):
        raise ValueError("sidecar sample is malformed or ambiguous") from None

    identity = {
        "gate_run": expected.gate_run,
        "pod_uid": expected.pod_uid,
        "container": "postgres",
        "container_id": expected.container_id,
    }
    if not isinstance(sample, dict) or any(sample.get(key) != value for key, value in identity.items()):
        raise ValueError("sample is not the expected PostgreSQL sidecar")
    restarts = sample.get("restart_count")
    if type(restarts) is not int or restarts != 0:
        raise ValueError("sidecar restart count must be recorded zero")
    captured_at = sample.get("captured_at")
    if timestamp(captured_at) < timestamp(expected.test_finished_at):
        raise ValueError("sidecar peak was captured before test completion")

    cgroup = sample.get("cgroup")
    peak = counter(cgroup, "memory.peak")
    limit = counter(cgroup, "memory.max")
    if limit != SIDECAR_LIMIT:
        raise ValueError("sidecar memory.max differs from the 9 GiB trial limit")
    headroom = limit - peak
    return {
        "state": "measured",
        **identity,
        "restart_count": restarts,
        "captured_at": captured_at,
        "test_finished_at": expected.test_finished_at,
        "peak_bytes": peak,
        "limit_bytes": limit,
        "headroom_bytes": headroom,
        "meets_width_trial_memory_requirement": headroom >= GIB,
        "method": "cgroup v2 memory.peak and memory.max",
        "sample_sha256": sha256(raw).hexdigest(),
    }


def project(raw):
    if not raw or len(raw) > MAX_RECEIPT_BYTES:
        raise ValueError("no receipt, or a receipt over the byte bound")
    try:
        receipt = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)
    except (ValueError, RecursionError):
        raise ValueError("receipt is malformed or ambiguous") from None
    if not isinstance(receipt, dict):
        raise ValueError("receipt is not an object")
    evidence = receipt.get("runtime_evidence")
    reading = evidence.get("postgres_sidecar") if isinstance(evidence, dict) else None
    if not isinstance(reading, dict):
        raise ValueError("receipt carries no runtime_evidence.postgres_sidecar reading")
    if reading.get("state") != "measured":
        raise ValueError("the runner took no sidecar reading: "
                         + str(reading.get("reason") or "no reason recorded")[:300])
    recorded = receipt.get("recorded_by")
    containers = recorded.get("containers") if isinstance(recorded, dict) else None
    postgres = containers.get("postgres") if isinstance(containers, dict) else None
    if not isinstance(postgres, dict):
        raise ValueError("receipt carries no recorded_by.containers.postgres from the kubelet")
    if not reading.get("pod_uid") or reading.get("pod_uid") != recorded.get("pod_uid"):
        raise ValueError("the runner's reading and the recorder's kubelet read name different pods "
                         "(or the reading names none)")
    return {
        "gate_run": reading.get("gate_run"),
        "pod_uid": reading.get("pod_uid"),
        "container": "postgres",
        "container_id": postgres.get("container_id"),
        "restart_count": postgres.get("restart_count"),
        "captured_at": reading.get("captured_at"),
        "cgroup": reading.get("cgroup"),
    }


def main():
    if sys.argv[1:] == ["sample"]:
        try:
            sample = project(sys.stdin.buffer.read(MAX_RECEIPT_BYTES + 1))
        except (OSError, ValueError) as error:
            reason = str(error) if isinstance(error, ValueError) else "receipt could not be read"
            print(json.dumps({"state": "unavailable", "reason": reason}))
            return 75
        print(json.dumps(sample))
        return 0
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    for name in ("gate_run", "pod_uid", "container_id", "test_finished_at"):
        parser.add_argument(name)
    expected = parser.parse_args()
    try:
        report = qualify(sys.stdin.buffer.read(MAX_SAMPLE_BYTES + 1), expected)
    except (OSError, ValueError) as error:
        reason = str(error) if isinstance(error, ValueError) else "sidecar sample could not be read"
        print(json.dumps({"state": "unavailable", "reason": reason}))
        return 75
    print(json.dumps(report))
    return 0


if __name__ == "__main__":
    sys.exit(main())
