#!/usr/bin/env python3
"""Summarize retained node-pods ops-request JSON files. This reader is offline.

The legacy summaries use the pod and owning Job names that node-pods renders.
Their sample mean is unweighted, p95 uses nearest rank, and the working-set
maximum is the largest sampled value. Typed points keep the Pod UID and each
metric's original source time and units. Optional retained agent-run packets
correlate typed points to their recorded worker identity and report the
observed CPU and memory intervals separately per worker. An offline match
does not authenticate the artifacts or establish workload phase, worker
lifetime, sampling cadence or a cgroup peak.
"""

import argparse
from collections import Counter, defaultdict
from datetime import datetime
import json
from pathlib import Path
import re
from statistics import mean
from uuid import UUID


MAX_SNAPSHOTS = 2_048
MAX_PACKET_BYTES = 1_048_576
MAX_POD_SAMPLES = 32
MAX_SAMPLE_CHARS = 4_096
POD = re.compile(
    r"pod (boss-dev/(dev-build-[a-f0-9]{16})-[a-z0-9]{5}) "
    r"(\S+) image .+ owner Job \2"
)
RATE = r"(0|[1-9]\d{0,9})(?:\.\d+)?"
USE = re.compile(
    rf"cpu now (?P<cpu>{RATE}) avg (?:{RATE}|unread) request {RATE} "
    rf"memory now (?P<memory>{RATE})Gi request {RATE}Gi"
)
POD_NAME = re.compile(r"[a-z0-9](?:[a-z0-9.-]{0,251}[a-z0-9])?")
POD_UID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._:-]{0,127}")
WORKER_JOB = re.compile(r"dev-build-[a-f0-9]{16}")
SOURCE_HEAD = re.compile(r"[a-f0-9]{40}")
SOURCE_TIME = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?Z", re.ASCII)
POINT_METRICS = {"cpu": "usageNanoCores", "memory": "workingSetBytes"}


def read_bounded_json(path, kind, **options):
    with path.open("rb") as source:
        raw = source.read(MAX_PACKET_BYTES + 1)
    if len(raw) > MAX_PACKET_BYTES:
        raise ValueError(f"{kind} exceeds the offline input bound")
    return json.loads(raw, **options)


def read_packet(path, node):
    packet = read_bounded_json(path, "ops-request")
    packet_id = str(UUID(packet["id"]))
    meta = packet["metadata"]
    if (
        packet["kind"] != "ops-request"
        or packet["status"] != "closed"
        or packet["simulated"] is not False
        or (meta["host"], meta["verb"], meta["args"]) != ("forge", "node-pods", [node])
    ):
        raise ValueError("expected a closed native node-pods request for this node")

    steps = [step for step in packet["steps"] if step["spec_slug"] == "execute"]
    if len(steps) != 1 or steps[0]["status"] != "completed":
        raise ValueError("execute step did not complete uniquely")
    result = steps[0]["metadata"]
    if result["disposition"] != "answered" or str(result["exit_code"]) != "0":
        raise ValueError("node-pods execution did not succeed")
    executed = result["executed"]
    argv = executed["argv"]
    if (
        (executed["host"], executed["verb"]) != ("forge", "node-pods")
        or len(argv) != 2
        or Path(argv[0]).name != "node-pods.sh"
        or argv[1] != node
    ):
        raise ValueError("recorded execution does not name this node-pods invocation")
    return packet_id, result["output"].splitlines()


def require_inventory_footer(lines, node):
    footer = re.compile(rf"node-pods: {re.escape(node)} — \d+ pod\(s\): .+")
    if not lines or not footer.fullmatch(lines[-1]):
        raise ValueError("node-pods output is missing its final inventory count")


def unique_object(fields):
    doc = dict(fields)
    if len(doc) != len(fields):
        raise ValueError("record has a duplicate JSON key")
    return doc


def validate_metric(metric, field):
    if not isinstance(metric, dict) or metric.keys() != {"time", field}:
        raise ValueError(f"pod sample {field} fields are invalid")
    stamp, count = metric["time"], metric[field]
    if not isinstance(stamp, str) or not SOURCE_TIME.fullmatch(stamp):
        raise ValueError(f"pod sample {field} source time is invalid")
    # Validate the calendar without rounding or rewriting the retained time.
    try:
        datetime.fromisoformat(stamp.removesuffix("Z") + "+00:00")
    except ValueError as error:
        raise ValueError(f"pod sample {field} source time is invalid") from error
    if type(count) is not int or not 0 <= count <= 9_007_199_254_740_991:
        raise ValueError(f"pod sample {field} value is invalid")


def read_pod_sample_records(lines, node):
    records = []
    for line in lines:
        label, _, value = line.partition(" ")
        if label == "pod-sample-v1":
            records.append(value)
        elif line.startswith("pod samples unread"):
            raise ValueError("source reported the pod sample census unread")
    if len(records) > MAX_POD_SAMPLES:
        raise ValueError("pod sample census exceeds the input bound")

    samples = []
    names, uids = set(), set()
    for record in records:
        if len(record) > MAX_SAMPLE_CHARS:
            raise ValueError("pod sample record exceeds the input bound")
        sample = json.loads(record, object_pairs_hook=unique_object)
        if (
            not isinstance(sample, dict)
            or sample.keys() != {"node", "namespace", "name", "uid", "cpu", "memory"}
            or (sample["node"], sample["namespace"]) != (node, "boss-dev")
            or not isinstance(sample["name"], str)
            or not POD_NAME.fullmatch(sample["name"])
            or not isinstance(sample["uid"], str)
            or not POD_UID.fullmatch(sample["uid"])
        ):
            raise ValueError("pod sample identity is invalid or for another node")
        name, uid = sample["name"], sample["uid"]
        if name in names or uid in uids:
            raise ValueError("pod sample census has a duplicate name or UID")
        validate_metric(sample["cpu"], "usageNanoCores")
        validate_metric(sample["memory"], "workingSetBytes")
        names.add(name)
        uids.add(uid)
        samples.append(sample)
    return sorted(samples, key=lambda sample: sample["name"])


def retained_uuid(value):
    parsed = UUID(value)
    if str(parsed) != value or not parsed.int:
        raise ValueError("worker identity requires a canonical nonzero UUID")
    return value


def read_worker_run(path):
    packet = read_bounded_json(path, "agent-run", object_pairs_hook=unique_object)
    if packet["kind"] != "agent-run" or packet["simulated"] is not False:
        raise ValueError("expected a retained native agent-run packet")
    run = retained_uuid(packet["id"])
    session = packet["metadata"]["worker_session"]
    profile = packet["metadata"].get("profile")
    native = session["native"]
    job = session["session"]
    if (
        type(session["schema"]) is not int
        or session["schema"] != 1
        or session["run"] != run
        or not WORKER_JOB.fullmatch(job)
        or native["job"] != job
        or not re.fullmatch(rf"{job}-[a-z0-9]{{5}}", native["pod"])
        or not POD_NAME.fullmatch(session["node"])
        or not SOURCE_HEAD.fullmatch(session["source_head"])
        or native["source_head"] != session["source_head"]
    ):
        raise ValueError("agent-run worker session identity is invalid")
    return {
        "run": run, "session": job, "job_uid": retained_uuid(native["job_uid"]),
        "pod_uid": retained_uuid(native["pod_uid"]),
        "node": session["node"], "pod": native["pod"],
        "profile": profile if profile in ("builder", "reviewer") else "unknown",
    }


def source_nanoseconds(stamp):
    whole = datetime.fromisoformat(stamp[:19])
    seconds = whole.toordinal() * 86_400 + whole.hour * 3_600 + whole.minute * 60 + whole.second
    fraction = stamp[19:-1].removeprefix(".").ljust(9, "0")
    return seconds * 1_000_000_000 + int(fraction)


def typed_metric_coverage(observations):
    # Repeated snapshots can carry the same native point. Disagreement
    # at one source time leaves that time unqualified for this metric.
    times = sorted(stamp for stamp, values in observations.items() if len(values) == 1)
    return {
        "source_times": len(times),
        "conflicting_times": len(observations) - len(times),
        "observed_span_seconds": (times[-1] - times[0]) / 1_000_000_000 if times else None,
        "largest_interval_seconds": max(
            ((after - before) / 1_000_000_000 for before, after in zip(times, times[1:])),
            default=None,
        ),
    }


def correlate_worker_runs(pod_records, paths):
    by_uid = defaultdict(list)
    fields = ("run", "session", "job_uid")
    counts = Counter()
    unread = []
    for path in paths:
        try:
            binding = read_worker_run(path)
        except (AttributeError, KeyError, OSError, RecursionError, TypeError, ValueError) as error:
            unread.append({"input": str(path), "reason": str(error)})
            continue
        by_uid[binding["pod_uid"]].append(binding)
        counts.update((field, binding[field]) for field in fields)

    # An unread packet can hide a second claim to a Pod UID. Leave all
    # matches unqualified until the complete supplied set can be read.
    points = []
    observations = {}
    for record in pod_records:
        for sample in record["samples"]:
            uid = sample["uid"]
            point = {"request": record["request"], "pod_uid": uid}
            candidates = by_uid.get(uid, [])
            binding = candidates[0] if candidates else None
            if unread:
                point["status"] = "unread"
            elif binding is None:
                point["status"] = "unmatched"
            elif len(candidates) != 1 or any(counts[field, binding[field]] != 1 for field in fields):
                point["status"] = "ambiguous"
            elif (binding["node"], binding["pod"]) != (sample["node"], sample["name"]):
                point["status"] = "mismatch"
            else:
                point["status"] = "matched"
                point.update((field, binding[field]) for field in fields)
                if uid not in observations:
                    observations[uid] = {metric: defaultdict(set) for metric in POINT_METRICS}
                for metric, field in POINT_METRICS.items():
                    sample_metric = sample[metric]
                    stamp = source_nanoseconds(sample_metric["time"])
                    observations[uid][metric][stamp].add(sample_metric[field])
            points.append(point)
    coverage = [
        {
            "pod_uid": uid,
            "run": by_uid[uid][0]["run"],
            "profile": by_uid[uid][0]["profile"],
            **{metric: typed_metric_coverage(series) for metric, series in metrics.items()},
        }
        for uid, metrics in sorted(observations.items())
    ]
    return {"points": points, "unread_inputs": unread, "coverage": coverage}


def read_snapshot(lines, node):
    use_prefix = f"== use on {node} (the kubelet's /stats/summary at "
    headers = [line for line in lines if line.startswith(use_prefix)]
    if len(headers) != 1:
        raise ValueError("kubelet summary unread or absent in this record")
    at = headers[0].removeprefix(use_prefix).split(": CPU now", 1)[0]
    if not re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z", at):
        raise ValueError("kubelet summary time is unread")
    timestamp = datetime.fromisoformat(at.replace("Z", "+00:00"))

    inventory = {}
    observed = {}
    for line in lines:
        pod = POD.fullmatch(line)
        if pod and pod[3] not in ("Succeeded", "Failed"):
            if pod[1] in inventory:
                raise ValueError("duplicate worker pod in inventory")
            inventory[pod[1]] = (pod[2], pod[3])
        if line.startswith("uses boss-dev/dev-build-"):
            _, name, phase, usage = line.split(" ", 3)
            if name in observed:
                raise ValueError("duplicate worker usage row")
            observed[name] = (phase, usage)

    readings = {}
    for name, (job, phase) in inventory.items():
        used_phase, usage = observed.get(name, (None, ""))
        sample = USE.fullmatch(usage) if used_phase == phase else None
        readings[(name, job)] = (
            (float(sample["cpu"]), float(sample["memory"])) if sample else None
        )
    return timestamp, readings


def percentile95(values):
    return sorted(values)[(95 * len(values) + 99) // 100 - 1]


def worker_summary(pod, job, samples):
    present = [sample for sample in samples if sample is not None]
    row = {
        "pod": pod,
        "job": job,
        "samples_read": len(present),
        "samples_unread": len(samples) - len(present),
        "cpu_sample_mean_cores": None,
        "cpu_sample_p95_cores": None,
        "working_set_sample_max_gib": None,
        "working_set_sample_p95_gib": None,
    }
    if present:
        cpu, memory = zip(*present)
        row.update(
            cpu_sample_mean_cores=mean(cpu),
            cpu_sample_p95_cores=percentile95(cpu),
            working_set_sample_max_gib=max(memory),
            working_set_sample_p95_gib=percentile95(memory),
        )
    return row


def summarize(node, paths, worker_paths=()):
    snapshots = {}
    pod_records = {}
    unread_inputs = []
    worker_samples = defaultdict(list)
    seen_ids = set()
    for path in paths:
        packet_id = None
        try:
            packet_id, lines = read_packet(path, node)
            if packet_id in seen_ids:
                raise ValueError("duplicate ops-request")
            seen_ids.add(packet_id)
            require_inventory_footer(lines, node)
            # The legacy node-level clock can be unread even when the two
            # per-pod source clocks are present. Judge each evidence form on
            # its own bytes and preserve the originating request for both.
            try:
                samples = read_pod_sample_records(lines, node)
                pod_records[packet_id] = {
                    "request": packet_id,
                    "status": "read" if samples else "missing",
                    "samples": samples,
                }
            except (RecursionError, ValueError) as error:
                pod_records[packet_id] = {
                    "request": packet_id, "status": "unread", "samples": [], "reason": str(error),
                }
            timestamp, readings = read_snapshot(lines, node)
        except (AttributeError, KeyError, OSError, TypeError, ValueError) as error:
            unread_inputs.append({"input": str(path), "request": packet_id, "reason": str(error)})
            continue
        if timestamp in snapshots:
            raise ValueError("duplicate kubelet snapshot time; provide one recording per snapshot")
        snapshots[timestamp] = packet_id
        for worker, reading in readings.items():
            worker_samples[worker].append(reading)

    times = sorted(snapshots)
    result = {
        "node": node,
        "snapshots": [{"at": stamp.isoformat(), "request": snapshots[stamp]} for stamp in times],
        "pod_sample_records": [pod_records[key] for key in sorted(pod_records)],
        "unread_inputs": unread_inputs,
        "snapshot_span_seconds": (times[-1] - times[0]).total_seconds() if times else None,
        "largest_snapshot_interval_seconds": max(
            ((after - before).total_seconds() for before, after in zip(times, times[1:])),
            default=None,
        ),
        "workers": [worker_summary(*key, worker_samples[key]) for key in sorted(worker_samples)],
        "sizing_verdict": "unqualified",
        "sizing_evidence_needed": (
            "At least 24 hours of qualified cadence and observed worker lifetimes, "
            "with verified run phases and separate cgroup peak evidence."
        ),
    }
    if worker_paths:
        result["worker_identity"] = correlate_worker_runs(result["pod_sample_records"], worker_paths)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--worker-run", action="append", type=Path, default=[], metavar="AGENT_RUN_JSON",
        help="correlate Pod UIDs with a retained agent-run worker session; repeat for each packet",
    )
    parser.add_argument("node")
    parser.add_argument("paths", type=Path, nargs="+", metavar="OPS_REQUEST_JSON")
    args = parser.parse_args()
    if len(args.paths) + len(args.worker_run) > MAX_SNAPSHOTS:
        parser.error(f"at most {MAX_SNAPSHOTS} input files in total")
    try:
        print(json.dumps(summarize(args.node, args.paths, args.worker_run), indent=2, allow_nan=False))
    except ValueError as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
