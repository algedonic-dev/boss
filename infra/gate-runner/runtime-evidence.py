#!/usr/bin/env python3
"""Bounded passive gate observations; absent evidence is never a zero."""
import datetime
import base64
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import zlib

RAW_BYTES = 2048
JOURNAL_BYTES = 2 * 1024 * 1024
RECEIPT_BYTES = 64 * 1024
RECEIPT_FILE_BYTES = 256 * 1024
RECEIPT_SAMPLES = 32
JOURNAL_ROWS = 512
ERRORS = 16
FILES = ("cpu.max", "cpuset.cpus.effective", "cpu.stat", "cpu.pressure",
         "memory.pressure", "io.pressure", "io.stat", "memory.current", "memory.peak", "memory.events")
# A journal written before io.stat was read stays readable without it; its
# bytes are then unknown, never zero (backlog f42bd52f).
LEGACY_FILES = tuple(name for name in FILES if name != "io.stat")
# The phases a receipt NAMES with their bytes, heaviest first; the rest are
# folded into one count so nothing is dropped from the total (f42bd52f).
IO_PHASES = 16
# Where a block device's major:minor resolves to its sysfs node (a test seam).
SYS_BLOCK_ENV = "BOSS_RUNTIME_SYS_BLOCK"
IDENTITY = ("GATE_RUN_JOB_ID", "BOSS_AGENT_RUN", "BOSS_GATE_SOURCE_HEAD", "POD_NAME",
            "POD_UID", "NODE_NAME", "NATIVE_JOB_NAME", "NATIVE_JOB_UID")
RESOURCES = ("GATE_CPU_REQUEST", "GATE_CPU_LIMIT", "GATE_MEMORY_REQUEST", "GATE_MEMORY_LIMIT")
# THE GATE POSTGRES DATA VOLUME (backlog 9cd74fd5). gate-runner.yaml keeps it
# in memory with a sizeLimit and mounts it read-only where this variable says,
# so every receipt carries how full it got. Readings go to a side journal
# beside the samples: the receipt's byte bound drops the samples first
# (measured 2026-10-07: 40 of 40 receipts carried none of their ~220), so a
# number that has to reach the receipt is a summary of its own.
PGDATA_ENV = "BOSS_GATE_PGDATA"
PGDATA_BYTES = 256 * 1024
PGDATA_SERIES = 16
# At this share of its size the receipt marks the volume `full`. EVIDENCE,
# NEVER A VERDICT (review bc011e92): a reading over a threshold says nothing
# about WHICH check failed or why, and a car whose own tests fill the
# database earned its red. The mark is there for the person reading a red.
PGDATA_FULL = 0.95
# What the watcher says about itself, read back onto the receipt: one line
# when it starts, one for its first failed reading, one if it dies. Never a
# line per reading.
WATCH_BYTES = 4096
# THE POSTGRES SIDECAR'S OWN MEMORY PEAK (backlog 4d3550a8; design f9cad6eb
# D3). The width trial judges each arm by the sidecar's lifetime memory.peak
# against its limit. This container cannot read the sidecar's cgroup (a
# private cgroup namespace; another container's /proc/<pid>/root is not this
# uid's) and holds no Pod API token, and two runs stopped there. But a
# Postgres backend runs IN the sidecar's cgroup, and pg_read_file of
# /sys/fs/cgroup/memory.peak there is the kernel's own file for that
# container (measured 2026-12-02 on the dev pod's sidecar: 104910848 against
# its 4 GiB memory.max, while the reading container's own read 15.9 GB of
# 32 GiB). So the runner-finish sample, after every check and while the
# sidecar still runs, asks the server the tests used for both files once and
# keeps the text verbatim. Which container that server ran in, and whether it
# restarted, is the kubelet's to say: the conductor records it beside the
# receipt as recorded_by.containers (carried_verdict.rs), and
# postgres-sidecar-evidence.py joins the two. The gate's tests are superuser
# on that server, so this reading is exactly as trustworthy as every other
# number this collector takes from inside the gate: evidence for a trial run
# at a fixed source, never a verdict.
SIDECAR_LABEL = "runner-finish"
SIDECAR_URL_ENV = "BOSS_TEST_POSTGRES_ADMIN_URL"
# The psql to run, for tests; unset, the one on PATH.
SIDECAR_PSQL_ENV = "BOSS_GATE_SIDECAR_PSQL"
SIDECAR_BYTES = 4096
SIDECAR_TIMEOUT_S = 30
SIDECAR_QUERY = (
    "SELECT pg_catalog.json_build_object("
    "'memory.peak', pg_catalog.pg_read_file('/sys/fs/cgroup/memory.peak'), "
    "'memory.max', pg_catalog.pg_read_file('/sys/fs/cgroup/memory.max'), "
    "'postmaster_started_at', pg_catalog.to_char(pg_catalog.pg_postmaster_start_time() "
    "AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'))")
SIDECAR_METHOD = ("cgroup v2 memory.peak and memory.max of the PostgreSQL sidecar, read by "
                  "pg_read_file in a backend of the server the gate's tests used, once, after "
                  "every check")
SIDECAR_COUNTER = re.compile(r"[0-9]{1,20}\n?")
# GATE.LOG, FRAMED WHOLE BEFORE ANYTHING REDUCES IT (backlog 7c49bd38; design
# 5a274e7c car 1, decided 2026-11-13). The bound is on the GZIP, 4 MiB: about
# 5.6 MiB of base64 frames beside an outer log measured at ~1.5 MB, so the pod
# log stays under the kubelet's 10 Mi rotation, and build chatter compresses
# about tenfold, so it covers a gate.log of roughly 40 MB. A frame carries
# 3072 gzip bytes, the raw journal's chunk, so no line nears the runtime's
# 16 KiB line split. The log is read in blocks and each block is flushed into
# the gzip on its own, so the retained bytes are always whole blocks and a
# block that would cross the bound is left out rather than cut.
LOG_GZ_BYTES = 4 * 1024 * 1024
LOG_BLOCK = 64 * 1024
LOG_FRAME_BYTES = 3072
# The final deflate block and gzip's 8-byte trailer, written by the finish.
LOG_GZ_FINISH = 64
# A block's deflate output never exceeds its length plus a few stored-block
# headers and the sync marker; below this much headroom no trial copy is needed.
LOG_BLOCK_SLACK = 1024


def text(value, bound=RAW_BYTES):
    return isinstance(value, str) and 0 < len(value) <= bound


def validate_browser(value):
    if not isinstance(value, dict):
        raise ValueError("browser observation must be an object")
    state = value.get("state")
    if state in ("unavailable", "invalid"):
        if set(value) == {"state", "reason"} and text(value.get("reason")) and value["reason"].strip():
            return value
    elif (state == "measured" and set(value) == {"state", "tests", "workers", "method", "source"}
          and type(value.get("tests")) is int and value["tests"] >= 0
          and type(value.get("workers")) is int and value["workers"] > 0
          and text(value.get("method")) and value["method"].strip()
          and text(value.get("source")) and value["source"].strip()):
        return value
    raise ValueError("malformed browser observation variant")


def observation(value, kind):
    if not isinstance(value, dict):
        return False
    state = value.get("state")
    if state == "unavailable":
        return set(value) == {"state", "reason"} and text(value.get("reason"))
    if kind == "reading":
        return set(value) == {"state", "raw"} and state in ("measured", "truncated") and isinstance(value.get("raw"), str) and len(value["raw"]) <= RAW_BYTES
    if kind == "control" and state == "invalid":
        return set(value) == {"state", "raw"} and isinstance(value.get("raw"), str) and len(value["raw"]) <= RAW_BYTES
    return (kind in ("control", "resource") and state == "configured"
            and set(value) == ({"state", "value", "method", "unit"} if kind == "resource" else {"state", "value", "method"})
            and type(value.get("value")) is int and value["value"] > 0
            and text(value.get("method")))


def validate_sample(row):
    """JSON syntax alone proves none of the observation's required shape."""
    if not isinstance(row, dict):
        raise ValueError("sample must be an object")
    required = ("label", "at", "monotonic_ns", "identity", "lifetime", "method",
                "workers", "resources", "files", "overlap", "child_runtime_workers")
    if set(row) != set(required):
        raise ValueError("sample fields disagree with declared shape")
    if not text(row["label"], 200) or not text(row["method"]):
        raise ValueError("invalid sample label or method")
    if not text(row["at"], 100):
        raise ValueError("invalid sample timestamp")
    try:
        instant = datetime.datetime.fromisoformat(row["at"])
        if instant.utcoffset() != datetime.timedelta(0):
            raise ValueError("timestamp must be UTC")
    except ValueError as error:
        raise ValueError("invalid sample timestamp") from error
    if type(row["monotonic_ns"]) is not int or row["monotonic_ns"] < 0:
        raise ValueError("invalid monotonic clock")
    identity = row["identity"]
    if not isinstance(identity, dict) or set(identity) != set(IDENTITY) or any(
            value is not None and not text(value) for value in identity.values()):
        raise ValueError("invalid sample identity")
    lifetime = row["lifetime"]
    if lifetime is not None and (not isinstance(lifetime, list) or len(lifetime) != 3
            or any(type(value) is not int or value < 0 for value in lifetime[:2])
            or not observation(lifetime[2], "reading")):
        raise ValueError("invalid cgroup lifetime")
    for field, keys, kind in (("files", FILES, "reading"),
                              ("workers", ("cargo", "rust_tests"), "control"),
                              ("resources", RESOURCES, "resource")):
        values = row[field]
        allowed = (set(keys), set(LEGACY_FILES)) if field == "files" else (set(keys),)
        if not isinstance(values, dict) or set(values) not in allowed or any(
                not observation(value, kind) for value in values.values()):
            raise ValueError("invalid " + field + " observations")
    for name, value in row["resources"].items():
        if value["state"] == "configured" and value.get("unit") != ("millicpu" if "CPU" in name else "bytes"):
            raise ValueError("invalid resource unit")
    for field in ("overlap", "child_runtime_workers"):
        if not observation(row[field], "unavailable"):
            raise ValueError("invalid " + field + " observation")
    return row


def reading(path):
    try:
        with open(path, "rb") as stream:
            raw = stream.read(RAW_BYTES + 1)
        return {"state": "truncated" if len(raw) > RAW_BYTES else "measured",
                "raw": raw[:RAW_BYTES].decode("utf-8", errors="replace")}
    except OSError as error:
        return {"state": "unavailable", "reason": str(error)}


def control(name):
    raw = os.environ.get(name)
    if raw is None:
        return {"state": "unavailable", "reason": "no explicit process control"}
    if not re.fullmatch(r"[1-9][0-9]*", raw):
        return {"state": "invalid", "raw": raw[:RAW_BYTES]}
    return {"state": "configured", "value": int(raw), "method": "effective exported process environment"}


def sample(label):
    root = Path(os.environ.get("BOSS_RUNTIME_CGROUP_ROOT", "/sys/fs/cgroup"))
    try:
        stat = root.stat()
        lifetime = [stat.st_dev, stat.st_ino, reading("/proc/sys/kernel/random/boot_id")]
    except OSError:
        lifetime = None
    identity = {name: os.environ.get(name) or None for name in IDENTITY}
    return {"label": label[:200], "at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "monotonic_ns": time.monotonic_ns(), "identity": identity, "lifetime": lifetime,
            "method": "passive cgroup v2 files and exported process controls",
            "workers": {"cargo": control("CARGO_BUILD_JOBS"), "rust_tests": control("RUST_TEST_THREADS")},
            "resources": {name: {"state": "configured", "value": int(os.environ[name]),
                                 "unit": "millicpu" if "CPU" in name else "bytes",
                                 "method": "Kubernetes resourceFieldRef"}
                          if re.fullmatch(r"[1-9][0-9]*", os.environ.get(name, ""))
                          else {"state": "unavailable", "reason": "missing or malformed declared quantity"} for name in
                          RESOURCES},
            "files": {name: reading(root / name) for name in FILES},
            "overlap": {"state": "unavailable", "reason": "no authenticated overlap observation supplied"},
            "child_runtime_workers": {"state": "unavailable", "reason": "child runtime does not publish counts"}}


def counters(row):
    source = row["files"]["cpu.stat"]
    if source["state"] != "measured":
        raise ValueError("CPU counters unavailable or truncated")
    result = {}
    for line in source["raw"].splitlines():
        key, value = line.split()
        if key in result or not value.isdigit():
            raise ValueError("malformed CPU counter")
        result[key] = int(value)
    return result


# HOW LONG A CHECK WAITED, NOT ONLY HOW MUCH CPU IT USED (backlog 17f6170c,
# 2026-10-09). Every sample reads the three pressure files, and until this
# no interval kept them: the receipt said a test check took 2300 s at 2.2
# cores and could not say whether the rest was the disk. Answering it took
# decoding the raw journal out of 66 gate pod logs, which live about a day
# (43 percent of the test check stalled on IO before the 2026-10-07 trim, a
# median 9.3 after it). The kernel's "total=" is cumulative microseconds in
# which some (or all) of the cgroup's tasks were stalled on that resource,
# so the difference across a check is that check's stall.
PRESSURE = ("io", "cpu", "memory")


def pressure_totals(source):
    if source.get("state") != "measured":
        raise ValueError(source.get("reason") or "pressure file " + source.get("state", "unread"))
    result = {}
    for line in source["raw"].splitlines():
        parts = line.split()
        if not parts:
            continue
        totals = [part[len("total="):] for part in parts[1:] if part.startswith("total=")]
        if parts[0] not in ("some", "full") or len(totals) != 1 or not totals[0].isdigit() or parts[0] in result:
            raise ValueError("malformed pressure line")
        result[parts[0]] = int(totals[0])
    if "some" not in result:
        raise ValueError("no some line in pressure file")
    return result


def stalls(before, after):
    """Stall microseconds per resource; an unreadable one says why, never 0."""
    measured, unavailable = {}, {}
    for resource in PRESSURE:
        name = resource + ".pressure"
        try:
            left = pressure_totals(before["files"][name])
            right = pressure_totals(after["files"][name])
            if left.keys() != right.keys():
                raise ValueError("pressure lines changed between samples")
            if any(right[kind] < left[kind] for kind in left):
                raise ValueError("pressure counter reset")
            measured.update({resource + "." + kind: right[kind] - left[kind] for kind in sorted(left)})
        except (KeyError, TypeError, ValueError) as error:
            unavailable[resource] = str(error)[:200] or "unreadable"
    return measured, unavailable


def known_lifetime(row):
    lifetime = row["lifetime"]
    return (lifetime is not None and lifetime[2]["state"] == "measured"
            and bool(lifetime[2]["raw"].strip()))


def io_pressure_avg10(source):
    if source["state"] == "unavailable":
        # Journal text can contain filenames. Only a known errno from the
        # OSError prefix can become part of the receipt's summary.
        match = re.match(r"\[Errno ([0-9]{1,3})\](?: |$)", source["reason"])
        if match and (code := int(match[1])) in errno.errorcode:
            raise ValueError(f"I/O pressure reading unavailable (errno {code})")
        raise ValueError("I/O pressure reading unavailable")
    if source["state"] == "truncated":
        raise ValueError("I/O pressure reading truncated")
    averages = {}
    for line in source["raw"].splitlines():
        fields = line.split()
        if not fields:
            continue
        category, *metrics = fields
        values = [value.removeprefix("avg10=") for value in metrics if value.startswith("avg10=")]
        if (category not in ("some", "full") or category in averages or len(values) != 1
                or not re.fullmatch(r"[0-9]{1,3}\.[0-9]{2}", values[0])):
            raise ValueError("malformed I/O pressure avg10 reading")
        value = float(values[0])
        if value > 100:
            raise ValueError("I/O pressure avg10 exceeds 100 percent")
        averages[category] = value
    if len(averages) != 2:
        raise ValueError("I/O pressure avg10 requires both some and full")
    return averages


def io_pressure_report(rows, incomplete):
    # cgroup v2 PSI measures all I/O stalls within this cgroup. The separate
    # io.stat workspace device mapping cannot assign that pressure to a disk.
    # These are maxima of the observed averages, including check boundaries
    # dropped below, so they can miss peaks between samples.
    evidence = {"state": "unavailable", "scope": "gate-container-cgroup",
                "method": "maximum sampled cgroup v2 io.pressure avg10 percentage"}
    if not rows:
        evidence["reason"] = "no runtime samples"
        return evidence
    first = rows[0]
    if any(not known_lifetime(row) or row["lifetime"] != first["lifetime"]
           or row["identity"] != first["identity"] for row in rows):
        evidence["reason"] = "unknown or changed cgroup lifetime or identity"
        return evidence
    peaks = {"some": 0.0, "full": 0.0}
    unread_reasons = {}
    other_unread_samples = 0
    for row in rows:
        try:
            reading_ = io_pressure_avg10(row["files"]["io.pressure"])
        except ValueError as error:
            reason = str(error)
            if reason in unread_reasons or len(unread_reasons) < ERRORS:
                unread_reasons[reason] = unread_reasons.get(reason, 0) + 1
            else:
                other_unread_samples += 1
            continue
        for category, value in reading_.items():
            peaks[category] = max(peaks[category], value)
    unread_samples = sum(unread_reasons.values()) + other_unread_samples
    if unread_samples:
        evidence.update(unread_samples=unread_samples, unread_reasons=unread_reasons)
    if other_unread_samples:
        evidence["other_unread_samples"] = other_unread_samples
    reasons = ["runtime journal incomplete"] if incomplete else []
    if unread_samples == len(rows):
        reasons.append("no sample held valid some and full I/O pressure averages")
    else:
        evidence.update(state="partial" if incomplete or unread_samples else "measured",
                        sample_count=len(rows) - unread_samples, unread_samples=unread_samples,
                        some_avg10_peak_percent=peaks["some"], full_avg10_peak_percent=peaks["full"])
        if unread_samples:
            reasons.append("one or more samples lacked valid some and full I/O pressure averages")
    if reasons:
        evidence["reason"] = "; ".join(reasons)
    return evidence


def interval(before, after):
    result = {"from": before["label"], "to": after["label"], "state": "invalid"}
    try:
        if (not known_lifetime(before) or not known_lifetime(after)
                or before["lifetime"] != after["lifetime"] or before["identity"] != after["identity"]):
            raise ValueError("lifetime or identity mismatch")
        elapsed = after["monotonic_ns"] - before["monotonic_ns"]
        if elapsed <= 0:
            raise ValueError("nonpositive monotonic interval")
        left, right = counters(before), counters(after)
        if left.keys() != right.keys() or any(right[key] < left[key] for key in left):
            raise ValueError("counter reset or changed counter set")
        if "usage_usec" not in left:
            raise ValueError("CPU usage counter absent")
        result.update(state="measured", elapsed_ns=elapsed,
                      cpu_usage_usec=right["usage_usec"] - left["usage_usec"],
                      counter_deltas={key: right[key] - left[key] for key in left})
        stall, unavailable = stalls(before, after)
        result["stall_usec"] = stall
        if unavailable:
            result["stall_unavailable"] = unavailable
    except (KeyError, TypeError, ValueError) as error:
        result["reason"] = str(error)
    return result


# BYTES PER DEVICE PER PHASE (backlog f42bd52f, car 2 of design 121f44a1,
# D4). The gate drive's budget is a byte count, and io.pressure says only how
# long a check waited on it. io.stat is the cgroup's cumulative read and
# write bytes per block device, so a difference across a check is that
# check's bytes. It is a SUMMARY over every sample, computed before the
# receipt's reductions, and not a field on each interval: on 2026-11-12 two
# green receipts kept 115 of ~225 intervals and the last one kept was a
# pre-flight lint, so build and test, the phases that write the drive, never
# reach the record that way (the first attempt, bb4eeee6, kept 79 of 229).
IO_METHOD = ("cgroup v2 io.stat read and write byte deltas of the gate container, per "
             "major:minor as io.stat keys it (a whole disk), over every sample before the "
             "receipt's reductions; bytes this cgroup issued, not device wear; evidence "
             "only, it changes no verdict")
WORKSPACE_METHOD = ("stat of the gate's working directory, and its whole disk from sysfs (a "
                    "partition's parent), which is the key io.stat counts it under")


def io_counters(row):
    source = row["files"].get("io.stat", {"state": "unavailable", "reason": "not read by this collector"})
    if source.get("state") != "measured":
        raise ValueError("io.stat " + str(source.get("state")) + " at " + row["label"]
                         + (": " + source["reason"] if "reason" in source else ""))
    devices = {}
    for line in source["raw"].splitlines():
        parts = line.split()
        if not parts or not re.fullmatch(r"[0-9]+:[0-9]+", parts[0]) or parts[0] in devices:
            raise ValueError("malformed or duplicate io.stat device at " + row["label"])
        counters = {}
        for part in parts[1:]:
            key, separator, value = part.partition("=")
            if not separator or not key or key in counters or not re.fullmatch(r"[0-9]+", value):
                raise ValueError("malformed or duplicate io.stat counter at " + row["label"])
            counters[key] = int(value)
        if not {"rbytes", "wbytes"} <= counters.keys():
            raise ValueError("io.stat read/write bytes absent at " + row["label"])
        devices[parts[0]] = (counters["rbytes"], counters["wbytes"])
    return devices


def io_delta(before, after):
    """Bytes per device between two samples; raises, saying why, when unknown."""
    if (not known_lifetime(before) or not known_lifetime(after)
            or before["lifetime"] != after["lifetime"] or before["identity"] != after["identity"]):
        raise ValueError("cgroup lifetime or identity changed at " + after["label"])
    if after["monotonic_ns"] <= before["monotonic_ns"]:
        raise ValueError("nonpositive monotonic interval at " + after["label"])
    left, right = io_counters(before), io_counters(after)
    if left.keys() != right.keys():
        raise ValueError("io.stat device set changed at " + after["label"])
    delta = {device: (right[device][0] - left[device][0], right[device][1] - left[device][1])
             for device in left}
    if any(value < 0 for pair in delta.values() for value in pair):
        raise ValueError("io.stat byte counter reset at " + after["label"])
    return delta


def io_bytes(totals):
    return {device: {"rbytes": pair[0], "wbytes": pair[1]} for device, pair in sorted(totals.items())}


def io_sum(deltas, devices):
    return {device: (sum(delta[device][0] for delta in deltas), sum(delta[device][1] for delta in deltas))
            for device in devices}


def workspace_disk():
    """The disk under the gate's working directory, as io.stat keys it.

    io.stat counts a whole disk; the gate volume's st_dev is its partition
    (on 2026-11-12 w-1's nvme1n1p1, 259:7, counted under nvme1n1, 259:6). Read
    at report time from the directory the gate builds in, never typed: the
    last layout's numbers went stale the night the volume moved.
    """
    try:
        path = os.getcwd()
        stat = os.stat(path)
    except OSError as error:
        return {"state": "unavailable", "reason": str(error)[:200]}
    device = "%d:%d" % (os.major(stat.st_dev), os.minor(stat.st_dev))
    result = {"state": "partial", "path": path, "device": device, "method": WORKSPACE_METHOD}
    node = os.path.realpath(os.path.join(os.environ.get(SYS_BLOCK_ENV, "/sys/dev/block"), device))
    try:
        if os.path.exists(os.path.join(node, "partition")):
            node = os.path.dirname(node)
        with open(os.path.join(node, "dev")) as stream:
            disk = stream.read(64).strip()
        if not re.fullmatch(r"[0-9]+:[0-9]+", disk):
            raise ValueError("its sysfs dev reads " + repr(disk[:40]))
        result.update(state="measured", disk=disk)
    except (OSError, ValueError) as error:
        result["reason"] = "no whole disk read for " + device + ": " + str(error)[:200]
    return result


def io_report(rows, incomplete):
    """Bytes per device: the total, the heaviest phases, the rest, the gaps.

    A phase is a check-start:X sample followed by its check-finish:X. Every
    boundary is checked, so a reset or a changed identity cannot hide inside
    endpoints that look monotonic, and an unknown is never a zero: one bad
    boundary makes the whole table unavailable, saying where, and the raw
    journal is retained. The named phases, the folded rest and the gaps
    between phases sum to the endpoint total exactly (conservation).
    """
    output = {"state": "unavailable", "method": IO_METHOD, "workspace": workspace_disk()}
    if incomplete or len(rows) < 2:
        output["reason"] = "incomplete journal or fewer than two valid samples; raw journal retained"
        return output
    try:
        steps = [(left, right, io_delta(left, right)) for left, right in zip(rows, rows[1:])]
        total = io_delta(rows[0], rows[-1])
    except (KeyError, TypeError, ValueError) as error:
        output["reason"] = str(error)[:200] + "; raw journal retained"
        return output
    phases, between = [], []
    for left, right, delta in steps:
        name = left["label"][len("check-start:"):]
        if left["label"].startswith("check-start:") and right["label"] == "check-finish:" + name:
            phases.append((name, delta))
        else:
            between.append(delta)
    # Heaviest first for the cut (a stable sort keeps ties in run order),
    # then listed in the order they ran.
    ranked = sorted(range(len(phases)), key=lambda index: -sum(r + w for r, w in phases[index][1].values()))
    named = sorted(ranked[:IO_PHASES])
    folded = [phases[index][1] for index in sorted(ranked[IO_PHASES:])]
    output.update({"state": "measured", "from": rows[0]["label"], "to": rows[-1]["label"],
                   "devices": io_bytes(total),
                   "phases": [{"phase": phases[index][0], "devices": io_bytes(phases[index][1])}
                              for index in named],
                   "other_phases": {"count": len(folded), "devices": io_bytes(io_sum(folded, total))},
                   "between_phases": {"count": len(between), "devices": io_bytes(io_sum(between, total))}})
    return output


def append(path, row):
    encoded = json.dumps(row, separators=(",", ":"))
    # A bound is visible both in the retained log and in the final receipt.
    if (path.stat().st_size if path.exists() else 0) + len((encoded + "\n").encode()) > JOURNAL_BYTES:
        path.with_suffix(path.suffix + ".truncated").write_text("journal byte bound reached")
        print("gate-runtime-evidence: collection truncated at declared journal bound", file=sys.stderr)
        return
    with path.open("a") as stream:
        stream.write(encoded + "\n")
    print("gate-runtime-evidence: " + encoded)


def pgdata_journal(path):
    return path.with_suffix(path.suffix + ".pgdata")


def note_pgdata(path, label):
    """One statvfs of the data volume, appended; False when none is declared.

    A statvfs of a tmpfs is its pages in use, which is what the pod's memory
    is charged for. It reads no file of the database: the directory is 0700
    to the postgres uid, and the gate container is not that uid.
    """
    mount = os.environ.get(PGDATA_ENV)
    if not mount:
        return False
    row = {"label": label[:200], "at": datetime.datetime.now(datetime.timezone.utc).isoformat()}
    try:
        stat = os.statvfs(mount)
        row.update(used_bytes=(stat.f_blocks - stat.f_bfree) * stat.f_frsize,
                   capacity_bytes=stat.f_blocks * stat.f_frsize)
    except OSError as error:
        row["error"] = str(error)[:200]
    side = pgdata_journal(path)
    encoded = (json.dumps(row, separators=(",", ":")) + "\n").encode()
    # One O_APPEND write per reading, so the watcher and a check boundary
    # never interleave inside a line. A full side journal stops taking
    # readings and the report says so; it never drops the earlier ones.
    # A reading that cannot be WRITTEN costs that reading and is said on
    # stderr; it never fails the sample it rides beside.
    try:
        if (side.stat().st_size if side.exists() else 0) + len(encoded) > PGDATA_BYTES:
            return True
        descriptor = os.open(side, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
        try:
            os.write(descriptor, encoded)
        finally:
            os.close(descriptor)
    except OSError as error:
        print("gate-runtime-evidence: data volume reading not recorded: " + str(error)[:200], file=sys.stderr)
    return True


def watch_log(path):
    return path.with_suffix(path.suffix + ".watch")


def last_reading_failed(path):
    """The OS's words when the newest reading could not be taken, else None."""
    try:
        with pgdata_journal(path).open("rb") as stream:
            stream.seek(max(0, stream.seek(0, os.SEEK_END) - RAW_BYTES))
            row = json.loads(stream.read().splitlines()[-1])
        return row.get("error") if isinstance(row, dict) else None
    except (OSError, ValueError, IndexError):
        return None


def watch(path, interval, ticks):
    """Read the data volume between check boundaries until the parent is gone.

    The test check is ONE boundary pair thirty minutes apart, and scratch
    databases are dropped again, so the boundaries alone can miss the peak.
    Ends by itself: on its tick bound, or within a second of its parent's
    exit (the gate image has no `kill`, and nothing should need one).

    IT IS HEARD (review bc011e92, F5). run.sh starts it in the background
    with its output inherited, and it moves its own stdout and stderr onto
    the side file the report reads back, so the receipt tells a watcher
    that never started from one that started and died, in the watcher's own
    words. Three lines at most: the start, the FIRST failed reading, and a
    death. A collector that predates this action says so on the pod log,
    once, because nothing redirected it.
    """
    side = os.open(watch_log(path), os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
    os.dup2(side, 1)
    os.dup2(side, 2)
    os.close(side)
    mount = os.environ.get(PGDATA_ENV)
    if not mount:
        print("gate-runtime-evidence: watcher not started: " + PGDATA_ENV + " is unset", flush=True)
        return
    print("gate-runtime-evidence: watcher started: pid %d, every %gs, %s"
          % (os.getpid(), interval, mount[:200]), flush=True)
    parent = os.getppid()
    done, said_failure = 0, False
    while ticks is None or done < ticks:
        note_pgdata(path, "watch")
        failure = None if said_failure else last_reading_failed(path)
        if failure:
            said_failure = True
            print("gate-runtime-evidence: watcher reading %d failed (said once; every failed "
                  "reading is counted in pgdata.errors): %s" % (done + 1, str(failure)[:200]), flush=True)
        done += 1
        waited = 0.0
        while waited < interval:
            time.sleep(min(1.0, interval - waited))
            waited += 1.0
            if os.getppid() != parent:
                return
        if os.getppid() != parent:
            return


def pgdata_report(path):
    """The data volume's peak over every reading; absent is never a zero."""
    side = pgdata_journal(path)
    try:
        with side.open("rb") as stream:
            raw = stream.read(PGDATA_BYTES + 1)
    except OSError:
        return {"state": "unavailable", "watcher": watcher_report(path),
                "reason": "no reading of the gate Postgres data volume: " + PGDATA_ENV
                          + " was unset for every sample (a runner manifest older than the volume)"}
    valid, errors, first_error = [], 0, None
    for line in raw[:PGDATA_BYTES].splitlines():
        try:
            row = json.loads(line)
        except (ValueError, RecursionError):
            row = None
        used, capacity = (row.get("used_bytes"), row.get("capacity_bytes")) if isinstance(row, dict) else (None, None)
        if (type(used) is int and type(capacity) is int and 0 <= used and 0 < capacity
                and text(row.get("label"), 200) and text(row.get("at"), 100)):
            valid.append((row["label"], row["at"], used, capacity))
            continue
        errors += 1
        if first_error is None:
            # A reading that could not be TAKEN carries the OS's own words.
            said = row.get("error") if isinstance(row, dict) else None
            first_error = said[:200] if text(said) else "malformed reading"
    watcher = watcher_report(path)
    if not valid:
        return {"state": "unavailable", "errors": errors, "watcher": watcher,
                "reason": "the gate Postgres data volume could not be read: "
                          + (first_error or "no valid reading")}
    peak = max(valid, key=lambda row: row[2])
    watched = sum(1 for row in valid if row[0] == "watch")
    capacity = valid[-1][3]
    stride = max(1, -(-len(valid) // PGDATA_SERIES))
    output = {"state": "measured" if watched else "partial",
              "method": "statvfs of the data volume's mount (tmpfs pages in use) at every check "
                        "boundary and from the runner's watcher between them",
              "mount": os.environ.get(PGDATA_ENV), "capacity_bytes": capacity,
              "peak_bytes": peak[2], "peak_label": peak[0], "peak_at": peak[1],
              "last_bytes": valid[-1][2], "readings": len(valid), "watch_readings": watched,
              "errors": errors, "full": peak[2] >= PGDATA_FULL * peak[3],
              "watcher": watcher,
              "series": [[row[1], row[2]] for row in valid[::stride]][:PGDATA_SERIES]}
    if not watched:
        # WHY it is partial, in the watcher's own words when it had any.
        output["note"] = ("check boundaries only: the peak is a lower bound, the test check is "
                          "one boundary pair. " + (
                              "The watcher started and recorded no reading; it said: "
                              + " | ".join(watcher["said"]) if watcher["state"] == "started"
                              else "No watcher started: " + watcher["reason"]))
    if len(raw) + 256 > PGDATA_BYTES:
        output.update(state="partial", truncated="side journal byte bound reached; later readings were not taken")
    return output


def watcher_report(path):
    """Whether run.sh's watcher started, and what it said; bounded."""
    try:
        with watch_log(path).open("rb") as stream:
            raw = stream.read(WATCH_BYTES + 1)
    except OSError:
        return {"state": "not started",
                "reason": "the watcher left no file (" + watch_log(path).name + "): run.sh did not "
                          "start it, or its collector predates the watch action (a runner script "
                          "older than the volume; the pod log then carries its refusal)"}
    said = [line[:300] for line in raw[:WATCH_BYTES].decode("utf-8", errors="replace").splitlines() if line.strip()]
    started = any("watcher started:" in line for line in said)
    output = {"state": "started" if started else "not started", "said": said[:8]}
    if not started:
        output["reason"] = "the watcher's file holds no start line"
    if len(raw) > WATCH_BYTES or len(said) > 8:
        output["truncated"] = True
    return output


def sidecar_file(path):
    return path.with_suffix(path.suffix + ".sidecar")


def note_sidecar(path, label):
    """At runner-finish, the sidecar's memory.peak and memory.max, read
    through its own server; one reading, kept whole or kept as its error.

    The instant is taken BEFORE the query, so the peak read covers at
    least up to it: a lifetime high-water mark only grows.
    """
    if label != SIDECAR_LABEL:
        return False
    row = {"label": label,
           "at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ"),
           "gate_run": os.environ.get("GATE_RUN_JOB_ID") or None,
           "pod_uid": os.environ.get("POD_UID") or None}
    url = os.environ.get(SIDECAR_URL_ENV)
    psql = os.environ.get(SIDECAR_PSQL_ENV) or "psql"
    if not url:
        row["error"] = "no " + SIDECAR_URL_ENV + ": this process names no gate Postgres to ask"
    else:
        try:
            done = subprocess.run(
                [psql, url, "-X", "-q", "-t", "-A", "-v", "ON_ERROR_STOP=1", "-c", SIDECAR_QUERY],
                stdin=subprocess.DEVNULL, capture_output=True, timeout=SIDECAR_TIMEOUT_S,
                env={**os.environ, "PGCONNECT_TIMEOUT": "5",
                     "PGOPTIONS": "-c statement_timeout=5000"})
            said = done.stderr[:300].decode("utf-8", errors="replace").strip()
            if done.returncode != 0:
                row["error"] = "psql exited %d: %s" % (done.returncode, said or "it said nothing")
            elif len(done.stdout) > SIDECAR_BYTES:
                row["error"] = "the sidecar's answer exceeds %d bytes" % SIDECAR_BYTES
            else:
                row["answer"] = done.stdout.decode("utf-8", errors="replace")
        except subprocess.TimeoutExpired:
            row["error"] = "psql did not answer within %d s" % SIDECAR_TIMEOUT_S
        except OSError as error:
            row["error"] = "psql could not be run (%s): %s" % (psql, str(error)[:200])
    # One reading, written whole: a second runner-finish replaces it.
    try:
        sidecar_file(path).write_text(json.dumps(row, separators=(",", ":")))
    except OSError as error:
        print("gate-runtime-evidence: sidecar reading not recorded: " + str(error)[:200], file=sys.stderr)
    return True


def sidecar_counter(answer, name):
    raw = answer.get(name)
    if not isinstance(raw, str) or SIDECAR_COUNTER.fullmatch(raw) is None:
        return raw, None
    value = int(raw)
    return raw, value if value <= (1 << 64) - 1 else None


def sidecar_report(path):
    """The sidecar's reading for the receipt; absent is never a zero."""
    try:
        with sidecar_file(path).open("rb") as stream:
            raw = stream.read(2 * SIDECAR_BYTES + 1)
    except OSError:
        return {"state": "unavailable",
                "reason": "no reading of the PostgreSQL sidecar: no " + SIDECAR_LABEL + " sample "
                          "ran, or its collector predates this reading"}
    try:
        row = json.loads(raw[:2 * SIDECAR_BYTES])
    except (ValueError, RecursionError):
        row = None
    if not isinstance(row, dict) or len(raw) > 2 * SIDECAR_BYTES:
        return {"state": "unavailable", "reason": "the sidecar reading's own record is unreadable"}
    output = {"state": "unavailable", "container": "postgres",
              "gate_run": row.get("gate_run"), "pod_uid": row.get("pod_uid"),
              "label": row.get("label"), "captured_at": row.get("at")}
    if text(row.get("error"), 400):
        return {**output, "reason": row["error"]}
    try:
        answer = json.loads(row.get("answer") or "")
    except (ValueError, RecursionError):
        answer = None
    if not isinstance(answer, dict):
        return {**output, "reason": "the sidecar's answer is malformed: "
                                    + json.dumps(str(row.get("answer"))[:200])}
    peak_raw, peak = sidecar_counter(answer, "memory.peak")
    limit_raw, limit = sidecar_counter(answer, "memory.max")
    if peak is None:
        return {**output, "reason": "the sidecar's memory.peak is not a counter: "
                                    + json.dumps(str(peak_raw)[:100])}
    # memory.max reads `max` for a container with no limit: a peak with no
    # limit, never a zero limit.
    if limit is None and limit_raw != "max\n":
        return {**output, "reason": "the sidecar's memory.max is neither a counter nor max: "
                                    + json.dumps(str(limit_raw)[:100])}
    started = answer.get("postmaster_started_at")
    return {**output, "state": "measured", "method": SIDECAR_METHOD,
            "postmaster_started_at": started if text(started, 100) else None,
            "cgroup": {"memory.peak": peak_raw, "memory.max": limit_raw},
            "peak_bytes": peak, "limit_bytes": limit,
            "headroom_bytes": None if limit is None else limit - peak}


def integer(reading_):
    raw = reading_.get("raw", "").strip() if reading_.get("state") == "measured" else ""
    return int(raw) if raw.isdigit() else None


def oom_kills(row):
    source = row["files"]["memory.events"]
    if source.get("state") != "measured":
        return None
    for line in source["raw"].splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[0] == "oom_kill" and parts[1].isdigit():
            return int(parts[1])
    return None


def memory_report(rows):
    """The gate container's memory over EVERY sample, before any is dropped.

    The sidecar's cgroup is not visible from the gate container. The pgdata
    summary records data-volume usage, which only accounts for some of the
    sidecar's memory.
    """
    peaks = [value for value in (integer(row["files"]["memory.peak"]) for row in rows) if value is not None]
    if not peaks:
        return {"state": "unavailable", "reason": "no sample read the cgroup's memory.peak"}
    output = {"state": "measured", "peak_bytes": max(peaks), "limit_bytes": None, "oom_kill": None,
              "method": "cgroup v2 memory.peak (file cache included) and the memory.events "
                        "oom_kill delta of the gate container, first to last sample; evidence "
                        "only, it changes no verdict"}
    limit = rows[-1]["resources"]["GATE_MEMORY_LIMIT"]
    if limit.get("state") == "configured":
        output["limit_bytes"] = limit["value"]
    first, last = oom_kills(rows[0]), oom_kills(rows[-1])
    if (len(rows) > 1 and first is not None and last is not None and last >= first
            and known_lifetime(rows[0]) and rows[0]["lifetime"] == rows[-1]["lifetime"]):
        output["oom_kill"] = last - first
    return output


def report(path):
    rows, errors, intervals, omitted_rows, invalid_rows = [], [], [], 0, 0
    previous = None
    try:
        with path.open("rb") as stream:
            raw = stream.read(JOURNAL_BYTES + 1)
        if len(raw) > JOURNAL_BYTES:
            errors.append("journal exceeds declared bound")
        lines = raw[:JOURNAL_BYTES].splitlines()
        omitted_rows = max(0, len(lines) - JOURNAL_ROWS)
        for index, line in enumerate(lines[:JOURNAL_ROWS], 1):
            try:
                row = validate_sample(json.loads(line))
                if previous is not None:
                    intervals.append(interval(previous, row))
                rows.append(row)
                previous = row
            except (ValueError, RecursionError) as error:
                invalid_rows += 1
                previous = None
                if len(errors) < ERRORS:
                    errors.append("unreadable journal row " + str(index) + ": " + str(error)[:200])
        if omitted_rows:
            errors.append("journal row bound reached; original journal retained")
    except OSError as error:
        errors.append(str(error))
    if path.with_suffix(path.suffix + ".truncated").exists():
        errors.append("collection truncated at journal bound")
    if path.with_suffix(path.suffix + ".failed").exists():
        errors.append("one or more collection calls failed")
    kept = rows[:RECEIPT_SAMPLES // 2] + rows[-RECEIPT_SAMPLES // 2:] if len(rows) > RECEIPT_SAMPLES else rows
    output = {"version": 1, "state": "partial" if errors else "measured",
              "bounds": {"raw_file_bytes": RAW_BYTES, "journal_bytes": JOURNAL_BYTES,
                         "receipt_bytes": RECEIPT_BYTES, "receipt_samples": RECEIPT_SAMPLES,
                         "journal_rows": JOURNAL_ROWS, "diagnostic_errors": ERRORS,
                         "io_phases": IO_PHASES},
              "raw_record": str(path), "collection_errors": errors[:ERRORS], "sample_count": len(rows),
              "invalid_rows": invalid_rows,
              "omitted_rows": omitted_rows,
              "samples": kept, "intervals": intervals,
              # Summaries over EVERY row and reading, computed before the
              # reductions below, which keep neither.
              "pgdata": pgdata_report(path), "postgres_sidecar": sidecar_report(path),
              "memory": memory_report(rows),
              "io": io_report(rows, bool(errors)),
              "io_pressure": io_pressure_report(rows, bool(errors)),
              "browser": {"state": "unavailable", "reason": "no observed browser runtime record"},
              "browser_policy": {"state": "unavailable", "reason": "no resolved browser configuration"}}
    # The runner copies raw bytes independently of verdict before cleanup;
    # receipt reductions name their omissions rather than claiming completeness.
    if len(kept) != len(rows):
        output.update(state="partial", omitted_samples=len(rows) - len(kept))
    while len(json.dumps(output).encode()) > RECEIPT_BYTES - 2 * RAW_BYTES and output["samples"]:
        output["samples"].pop(-2 if len(output["samples"]) > 1 else -1)
        output.update(state="partial", omitted_samples=len(rows) - len(output["samples"]))
    interval_count = len(intervals)
    while len(json.dumps(output).encode()) > RECEIPT_BYTES - 2 * RAW_BYTES and output["intervals"]:
        output["intervals"].pop()
        output.update(state="partial", omitted_intervals=interval_count - len(output["intervals"]))
    if any(any(v.get("state") != "measured" for v in row.get("files", {}).values())
           or any(value is None for value in row["identity"].values())
           or not known_lifetime(row) for row in rows):
        output["state"] = "partial"
    # A legacy row carries no io.stat key at all, so the file check above
    # cannot see that its bytes are unknown; the summary's own state can.
    if output["io"]["state"] != "measured":
        output["state"] = "partial"
    if not rows:
        output["state"] = "unavailable"
    try:
        with path.with_suffix(path.suffix + ".browser").open("rb") as stream:
            raw = stream.read(RAW_BYTES + 1)
        if len(raw) > RAW_BYTES:
            raise ValueError("browser observation exceeds declared byte bound")
        output["browser"] = validate_browser(json.loads(raw))
    except OSError as error:
        output["browser"]["reason"] = str(error)[:RAW_BYTES]
    except (ValueError, RecursionError) as error:
        output["browser"] = {"state": "invalid", "reason": str(error)[:RAW_BYTES]}
    try:
        with path.with_suffix(path.suffix + ".browser-config").open("rb") as stream:
            raw = stream.read(RAW_BYTES + 1)
        if len(raw) > RAW_BYTES:
            raise ValueError("resolved browser configuration exceeds declared byte bound")
        policy = json.loads(raw)
        if (not isinstance(policy, dict) or set(policy) != {"workers", "retries"}
                or type(policy.get("workers")) is not int or policy["workers"] < 1
                or type(policy.get("retries")) is not int or policy["retries"] < 0):
            raise ValueError("malformed resolved browser configuration")
        output["browser_policy"] = {"state": "configured", "workers": policy["workers"],
                                    "retries": policy["retries"], "method": "loaded Playwright configuration"}
    except OSError:
        output["browser_policy"]["reason"] = "resolved browser configuration unavailable"
    except (ValueError, RecursionError):
        output["browser_policy"]["reason"] = (
            "resolved browser configuration exceeds declared byte bound" if len(raw) > RAW_BYTES
            else "malformed resolved browser configuration")
    return output


def browser(path):
    try:
        with path.open("rb") as stream:
            raw = stream.read(JOURNAL_BYTES + 1)
        observations = re.findall(r"Running ([0-9]+) tests? using ([0-9]+) workers?", raw[:JOURNAL_BYTES].decode(errors="replace"))
        if len(observations) != 1 or len(raw) > JOURNAL_BYTES:
            return {"state": "unavailable", "reason": "missing, ambiguous or truncated browser runtime output"}
        tests, workers = map(int, observations[0])
        if workers < 1:
            return {"state": "invalid", "reason": "nonpositive worker observation"}
        return {"state": "measured", "tests": tests, "workers": workers,
                "method": "Playwright list reporter runtime announcement", "source": str(path)}
    except OSError as error:
        return {"state": "unavailable", "reason": str(error)}


def retain(path, receipt):
    """Copy original bounded bytes to runner stdout before its workspace dies."""
    diagnostics, raw = [], None
    try:
        with path.open("rb") as stream:
            raw = stream.read(JOURNAL_BYTES + 1)
        if len(raw) > JOURNAL_BYTES:
            diagnostics.append("journal exceeds declared bound; retained prefix only")
            raw = raw[:JOURNAL_BYTES]
    except OSError as error:
        diagnostics.append("journal unavailable: " + str(error)[:200])
    for suffix, reason in ((".truncated", "collection truncated at journal bound"),
                           (".failed", "one or more collection calls failed")):
        if path.with_suffix(path.suffix + suffix).exists():
            diagnostics.append(reason)
    identity = {name: (os.environ[name][:RAW_BYTES] or None) if name in os.environ else None for name in IDENTITY}
    if any(len(os.environ.get(name, "")) > RAW_BYTES for name in IDENTITY):
        diagnostics.append("identity exceeds declared field bound; retained prefix only")
    record = {"version": 1, "state": "unavailable" if raw is None else
              "partial" if diagnostics else "retained", "method": "runner stdout base64 frames",
              "source": str(path)[:RAW_BYTES], "identity": identity,
              "bytes": len(raw) if raw is not None else 0, "bound_bytes": JOURNAL_BYTES,
              "sha256": hashlib.sha256(raw).hexdigest() if raw is not None else None,
              "diagnostics": diagnostics,
              "lifetime": "runner stdout; availability follows pod log retention, not permanent archival"}
    # Prepare the binding without claiming bytes that stdout has not accepted.
    # A full/broken output sink must never leave a retained stamp behind.
    body = None
    try:
        with receipt.open("rb") as stream:
            receipt_raw = stream.read(RECEIPT_FILE_BYTES + 1)
        if len(receipt_raw) > RECEIPT_FILE_BYTES:
            raise ValueError("receipt exceeds declared retention reader byte bound")
        candidate = json.loads(receipt_raw)
        if not isinstance(candidate, dict) or not isinstance(candidate.get("runtime_evidence"), dict):
            raise ValueError("receipt has no runtime evidence object")
        candidate["runtime_evidence"]["raw_retention"] = record
        if len(json.dumps(candidate["runtime_evidence"]).encode()) > RECEIPT_BYTES:
            raise ValueError("retention binding exceeds receipt evidence bound")
        body = candidate
        binding = {"state": "prepared", "method": "receipt written only after stdout end frame is flushed"}
    except (OSError, ValueError, RecursionError) as error:
        binding = {"state": "unavailable", "reason": str(error)[:200]}
    output_error = None
    try:
        if raw is not None:
            for index, offset in enumerate(range(0, len(raw), 3072)):
                print("gate-runtime-raw: " + json.dumps({"kind": "chunk", "index": index,
                      "data": base64.b64encode(raw[offset:offset + 3072]).decode("ascii")}, separators=(",", ":")))
        print("gate-runtime-raw: " + json.dumps(dict(record, kind="end", receipt_binding=binding), separators=(",", ":")), flush=True)
    except OSError as error:
        output_error = error
        record = dict(record, state="unavailable", diagnostics=diagnostics +
                      ["stdout retention failed: " + str(error)[:200]])
    if body is not None:
        body["runtime_evidence"]["raw_retention"] = record
        temporary = receipt.with_suffix(receipt.suffix + ".retention-tmp")
        temporary.write_text(json.dumps(body, separators=(",", ":")))
        temporary.replace(receipt)
    if output_error is not None:
        raise SystemExit("raw journal was not retained: stdout output failed")


def gzip_prefix(stream, bound):
    """The whole stream's size and hash, and a gzip of its leading blocks that fits bound."""
    whole, kept = hashlib.sha256(), hashlib.sha256()
    total = kept_bytes = 0
    packer, packed, full = zlib.compressobj(6, zlib.DEFLATED, 31), bytearray(), False
    for block in iter(lambda: stream.read(LOG_BLOCK), b""):
        whole.update(block)
        total += len(block)
        if full:
            continue
        # Near the bound, try the block on a copy so a block that does not fit
        # leaves the gzip exactly as it was.
        near = len(packed) + len(block) + LOG_BLOCK_SLACK + LOG_GZ_FINISH > bound
        trial = packer.copy() if near else packer
        piece = trial.compress(block) + trial.flush(zlib.Z_SYNC_FLUSH)
        if len(packed) + len(piece) + LOG_GZ_FINISH > bound:
            full = True
            continue
        packer = trial
        packed += piece
        kept.update(block)
        kept_bytes += len(block)
    packed += packer.flush()
    return {"bytes": total, "sha256": whole.hexdigest(), "kept_bytes": kept_bytes,
            "kept_sha256": kept.hexdigest(), "gz": bytes(packed), "full": full}


def one_word(value):
    """A trailer field: no whitespace, never empty ('-' is absent, never a zero)."""
    word = re.sub(r"\s", "_", str(value))[:RAW_BYTES] if value is not None else ""
    return word or "-"


def retain_log(path, receipt, stream="gate.log"):
    """Frame a log whole onto runner stdout before anything reduces it, and bind it in the receipt."""
    reason, measured = None, None
    try:
        with path.open("rb") as source:
            measured = gzip_prefix(source, LOG_GZ_BYTES)
    except OSError as error:
        reason = ("%s unavailable: %s" % (stream, error))[:RAW_BYTES]
    if measured is not None and measured["full"]:
        reason = ("gzip bound of %d bytes reached: the frames hold the leading %d of %d "
                  "original bytes" % (LOG_GZ_BYTES, measured["kept_bytes"], measured["bytes"]))
    packed = measured["gz"] if measured is not None else b""
    chunks = [packed[at:at + LOG_FRAME_BYTES] for at in range(0, len(packed), LOG_FRAME_BYTES)]
    record = {
        "version": 1, "stream": stream,
        "state": "unavailable" if measured is None else "partial" if measured["full"] else "retained",
        "reason": reason, "source": str(path)[:RAW_BYTES],
        "original_bytes": measured["bytes"] if measured else None,
        "original_sha256": measured["sha256"] if measured else None,
        "kept_bytes": measured["kept_bytes"] if measured else None,
        "kept_sha256": measured["kept_sha256"] if measured else None,
        "encoding": "gzip", "gz_bytes": len(packed) if measured else None,
        "gz_sha256": hashlib.sha256(packed).hexdigest() if measured else None,
        "frames": len(chunks), "bound_gz_bytes": LOG_GZ_BYTES, "frame_bytes": LOG_FRAME_BYTES,
        "job": os.environ.get("NATIVE_JOB_NAME", "")[:RAW_BYTES] or None,
        "pod_uid": os.environ.get("POD_UID", "")[:RAW_BYTES] or None,
        "head": os.environ.get("BOSS_GATE_SOURCE_HEAD", "")[:RAW_BYTES] or None,
        "carrier": "runner stdout: gate-runner-log: frames, then one gate-runner: log-end v1 trailer",
        "lifetime": "runner stdout until the conductor stores it (design 5a274e7c car 2); "
                    "until then availability follows pod log retention",
    }
    # The binding is prepared before the frames and written only after stdout
    # has taken them, as the raw journal's is: a sink that refuses the bytes
    # must never leave `retained` on the receipt. An unreadable receipt is
    # left exactly as it was - it may be the only copy.
    body = None
    try:
        candidate = json.loads(receipt.read_bytes())
        if isinstance(candidate, dict) and isinstance(candidate.get("log_retention", {}), dict):
            body = candidate
    except (OSError, ValueError, RecursionError):
        pass
    trailer = "gate-runner: log-end v1 " + " ".join("%s=%s" % (key, one_word(value)) for key, value in (
        ("job", record["job"]), ("stream", stream), ("bytes", record["original_bytes"]),
        ("sha256", record["original_sha256"]), ("kept_bytes", record["kept_bytes"]),
        ("kept_sha256", record["kept_sha256"]), ("gz_bytes", record["gz_bytes"]),
        ("gz_sha256", record["gz_sha256"]), ("frames", len(chunks)), ("state", record["state"])))
    if reason:
        trailer += " reason=" + reason.replace("\n", " ")
    output_error = None
    try:
        for index, chunk in enumerate(chunks):
            print("gate-runner-log: " + json.dumps({
                "stream": stream, "i": index, "of": len(chunks),
                "b64": base64.b64encode(chunk).decode("ascii"),
                "sha256": hashlib.sha256(chunk).hexdigest()}, separators=(",", ":")))
        print(trailer, flush=True)
    except OSError as error:
        output_error = error
        record = dict(record, state="unavailable",
                      reason=("stdout retention failed: %s" % error)[:RAW_BYTES])
    if body is not None:
        body.setdefault("log_retention", {})[stream.replace(".", "_")] = record
        temporary = receipt.with_suffix(receipt.suffix + ".log-retention-tmp")
        temporary.write_text(json.dumps(body, separators=(",", ":")))
        temporary.replace(receipt)
    if output_error is not None:
        raise SystemExit("%s was not retained: stdout output failed" % stream)


if __name__ == "__main__":
    action, path = sys.argv[1], Path(sys.argv[2])
    if action == "sample":
        append(path, sample(sys.argv[3]))
        note_pgdata(path, sys.argv[3])
        note_sidecar(path, sys.argv[3])
    elif action == "watch":
        watch(path, float(sys.argv[3]) if len(sys.argv) > 3 else 15.0,
              int(sys.argv[4]) if len(sys.argv) > 4 else None)
    elif action == "report":
        print(json.dumps(report(path), separators=(",", ":")))
    elif action == "browser":
        print(json.dumps(browser(path), separators=(",", ":")))
    elif action == "retain":
        retain(path, Path(sys.argv[3]))
    elif action == "retain-log":
        retain_log(path, Path(sys.argv[3]))
    elif action == "merge":
        receipt = Path(sys.argv[3])
        body = json.loads(receipt.read_text())
        if not isinstance(body, dict):
            raise SystemExit("receipt is not an object; original preserved")
        # EVIDENCE BESIDE THE VERDICT, NEVER INSTEAD OF IT (review bc011e92,
        # F1). gate.sh wrote the verdict from the checks; this adds what the
        # run's own resources did (runtime_evidence.pgdata.full,
        # runtime_evidence.memory.oom_kill) and touches nothing else. A full
        # volume or a kill beside a red is CO-OCCURRENCE: this collector does
        # not know which check failed or why, a car whose own tests fill the
        # database or eat the gate's memory earned its red, and `refused` is
        # relaunched without bound and strikes nobody. Pinned by
        # gate_pgdata_evidence.rs.
        body["runtime_evidence"] = report(path)
        temporary = receipt.with_suffix(receipt.suffix + ".runtime-tmp")
        temporary.write_text(json.dumps(body, separators=(",", ":")))
        temporary.replace(receipt)
    else:
        raise SystemExit("unknown runtime evidence action")
