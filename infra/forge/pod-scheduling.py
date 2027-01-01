#!/usr/bin/env python3
"""Read a complete, bounded Kubernetes inventory. Never write or judge an alarm.

The forge's UTC is a labelled sample clock, NOT the system of record's
authoritative clock. Sequential API reads are a window, not an atomic
snapshot. Alarm acceptance, freshness, ordering and reconciliation remain
the responsibility of a future qualified observer protocol (2b7c78f8).

An unknown answer carries a diagnostic scope and stage. A producer can
fail inside a complete collection (F1/N1); only a verified intent can
tie its scheduling failure to the target node. An unknown answer never
carries partial findings.
"""
import datetime as dt
import json
import re
import sys
from contextlib import contextmanager

MAX_INPUT = 16 * 1024 * 1024
MAX_OUTPUT = 64 * 1024
# dev-build retires a builder it could not admit after 300 s, so a
# builder's wait is judged by this bound, never the caller's minutes when
# those are longer (43b9e416: at ten minutes no builder was ever a
# finding). A test holds it below dev-build's own deadline. 120 s is past
# an ordinary placement and leaves three minutes of the wait to be read.
WORKER_BOUND_SECONDS = 120
# Until the scheduler answers for a pod it has no PodScheduled condition,
# and a builder's is absent while its volume is cut: 3 s on both builders
# read on 2026-12-13, at most 1 s on 108 gates. A pod this young cannot
# have waited past any bound (a test holds it below the builder's and
# below the caller's smallest, one minute), so it is listed as too new to
# judge and the observation stands (1be120bf: four of the first five
# unknown alarms named a pod with no condition, and the one whose
# creation was read was seconds old). An older one is still unknown.
NEWBORN_BOUND_SECONDS = 30
READ_ERRORS = (ValueError, TypeError, KeyError, AttributeError, OverflowError, OSError)


class Unknown(ValueError):
    def __init__(self, error, scope, stage, evidence):
        super().__init__(str(error))
        self.evidence = {"scope": scope, "stage": stage, **evidence}


@contextmanager
def unknown_at(scope, stage, **evidence):
    try:
        yield
    except Unknown:
        raise
    except READ_ERRORS as error:
        raise Unknown(error, scope, stage, evidence) from error


def bounded_identity(identity):
    # A diagnostic must never echo a truncated identifier as a real UID.
    return identity if len(identity) <= 128 else None


def need(ok, why):
    if not ok:
        raise ValueError(why)


def text(value, field):
    need(isinstance(value, str) and bool(value.strip()), f"unread {field}")
    return value


def instant(value):
    text(value, "UTC timestamp")
    need(re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?(Z|\+00:00)", value),
         "timestamp is not a complete UTC instant")
    need(value.endswith("Z") or value.endswith("+00:00"), "timestamp is not UTC")
    parsed = dt.datetime.fromisoformat(value.replace("Z", "+00:00"))
    need(parsed.utcoffset() == dt.timedelta(0), "timestamp has no UTC offset")
    return parsed


def inventory(value, kind):
    need(isinstance(value, dict), f"unread {kind} inventory")
    need(value.get("kind") == kind + "List", f"wrong {kind} inventory kind")
    meta = value.get("metadata", {})
    text(meta.get("resourceVersion"), f"{kind} resourceVersion")
    continuation = meta.get("continue", "")
    need(isinstance(continuation, str) and not continuation, f"unread or incomplete {kind} inventory cursor")
    rows = value.get("items")
    need(isinstance(rows, list), f"unread {kind} items")
    ids, names = set(), set()
    for row in rows:
        need(isinstance(row, dict), f"malformed {kind} row")
        m = row.get("metadata", {})
        uid = text(m.get("uid"), f"{kind} UID")
        name = text(m.get("name"), f"{kind} name")
        ns = m.get("namespace", "")
        need(uid not in ids and (ns, name) not in names, f"duplicate {kind} identity")
        ids.add(uid)
        names.add((ns, name))
    return rows


def deleting(metadata):
    value = metadata.get("deletionTimestamp")
    if value is None:
        return False
    # A valid future deadline is normal during graceful deletion.
    # An unread optional value is never treated as an absent record.
    instant(value)
    return True


def required_node(terms):
    """Every OR term must itself pin exactly the same hostname."""
    need(isinstance(terms, list) and bool(terms), "node intent is not uniquely pinned")
    nodes = set()
    for term in terms:
        pins = [x for x in term.get("matchExpressions", [])
                if x.get("key") == "kubernetes.io/hostname"]
        need(len(pins) == 1 and pins[0].get("operator") == "In"
             and isinstance(pins[0].get("values"), list) and len(pins[0]["values"]) == 1,
             "node intent is not uniquely pinned")
        nodes.add(text(pins[0]["values"][0], "required hostname"))
    need(len(nodes) == 1, "node intent names several nodes")
    return next(iter(nodes))


def node_intent(pod, category, pvcs, pvs):
    spec = pod.get("spec", {})
    if category == "worker":
        return required_node(spec.get("affinity", {}).get("nodeAffinity", {}).get(
            "requiredDuringSchedulingIgnoredDuringExecution", {}).get("nodeSelectorTerms")), {}
    claims = [v.get("persistentVolumeClaim", {}).get("claimName")
              for v in spec.get("volumes", []) if v.get("name") == "gate-disk"]
    need(len(claims) == 1 and claims[0], "gate disk claim is unread")
    ns = pod["metadata"]["namespace"]
    matches = [r for r in pvcs if r["metadata"].get("namespace") == ns
               and r["metadata"]["name"] == claims[0]]
    need(len(matches) == 1, "gate disk claim is absent or ambiguous")
    pvc = matches[0]
    need(pvc.get("status", {}).get("phase") == "Bound", "gate disk claim is not Bound")
    volume = text(pvc.get("spec", {}).get("volumeName"), "gate volumeName")
    matches = [r for r in pvs if r["metadata"]["name"] == volume]
    need(len(matches) == 1, "gate volume is absent or ambiguous")
    pv = matches[0]
    need(pv.get("status", {}).get("phase") == "Bound", "gate volume is not Bound")
    ref = pv.get("spec", {}).get("claimRef", {})
    need((ref.get("namespace"), ref.get("name"), ref.get("uid")) ==
         (ns, claims[0], pvc["metadata"]["uid"]), "gate volume claimRef identity disagrees")
    need(not pvc["metadata"].get("deletionTimestamp") and not pv["metadata"].get("deletionTimestamp"),
         "gate volume binding is deleting")
    node = required_node(pv.get("spec", {}).get("nodeAffinity", {}).get(
        "required", {}).get("nodeSelectorTerms"))
    return node, {"pvc_uid": pvc["metadata"]["uid"], "pv_uid": pv["metadata"]["uid"]}


def observe(data, node, minutes, sampled_at, completed_at):
    with unknown_at("sample", "clock"):
        start, end = instant(sampled_at), instant(completed_at)
        need(end >= start, "sample clock moved backwards")
        need(isinstance(minutes, int) and minutes > 0, "threshold_minutes must be positive")
    with unknown_at("node", "node"):
        control = data.get("node", {})
        need(control.get("kind") == "Node" and control.get("metadata", {}).get("name") == node,
             "target control is not the requested Node")
        node_uid = text(control["metadata"].get("uid"), "Node UID")
    lists = {}
    for key, kind in (("pods", "Pod"), ("jobs", "Job"), ("pvcs", "PersistentVolumeClaim"),
                      ("pvs", "PersistentVolume")):
        with unknown_at("inventory", key):
            lists[key] = inventory(data.get(key), kind)
    pods, jobs, pvcs, pvs = (lists[key] for key in ("pods", "jobs", "pvcs", "pvs"))
    findings, placed, waiting, retained, too_new = [], [], [], [], []
    for pod in pods:
        m = pod["metadata"]
        pod_evidence = {"pod_uid": bounded_identity(m["uid"])}
        with unknown_at("producer", "pod", **pod_evidence):
            labels = m.get("labels", {})
            category = ("worker" if labels.get("boss.dev/purpose") == "isolated-build"
                        else "gate" if labels.get("app") == "gate-runner" else None)
            if category is None:
                continue
            need(m.get("namespace") == "boss-dev", "producer is outside boss-dev")
            status = pod.get("status", {})
            phase = status.get("phase")
            need(phase in ("Pending", "Running", "Succeeded", "Failed"), "unread or Unknown Pod phase")
            pod_deleted = deleting(m)
            if phase in ("Succeeded", "Failed"):
                continue
        with unknown_at("producer", "controller", **pod_evidence):
            owners = [o for o in m.get("ownerReferences", []) if o.get("controller") is True]
            need(len(owners) == 1 and owners[0].get("kind") == "Job", "producer controller is unread")
            owner = owners[0]
            for key in ("batch.kubernetes.io/controller-uid", "controller-uid"):
                if key in labels:
                    need(labels[key] == owner.get("uid"), "Pod controller UID label disagrees")
            matches = [j for j in jobs if j["metadata"].get("namespace") == m["namespace"]
                       and j["metadata"]["name"] == owner.get("name")
                       and j["metadata"]["uid"] == owner.get("uid")]
            need(len(matches) == 1, "producer controller UID is absent or disagrees")
            job = matches[0]
            jl = job["metadata"].get("labels", {})
            if category == "worker":
                need(labels.get("boss.dev/session") == owner.get("name")
                     and labels.get("app.kubernetes.io/part-of") == "boss"
                     and jl.get("app.kubernetes.io/part-of") == "boss"
                     and jl.get("boss.dev/purpose") == "isolated-build"
                     and jl.get("boss.dev/session") == owner.get("name"), "worker producer labels disagree")
            else:
                need(jl.get("app") == "gate-runner", "gate producer labels disagree")
                text(jl.get("boss.dev/packet"), "gate packet label")
        producer = {**pod_evidence, "owner_uid": bounded_identity(owner["uid"])}
        # A terminal/deleting controller can retain its Pod during
        # cleanup. That is history, not an ongoing execution waiting
        # for capacity. Failed-pod counters alone are not terminals:
        # a Job may legitimately be retrying another Pod.
        with unknown_at("producer", "controller-status", **producer):
            conditions = job.get("status", {}).get("conditions", [])
            need(isinstance(conditions, list), "unread Job conditions")
            terminal = [c for c in conditions if c.get("type") in ("Complete", "Failed")]
            need(len({c["type"] for c in terminal}) == len(terminal), "duplicate Job terminal conditions")
            need(all(c.get("status") in ("True", "False") for c in terminal), "unknown Job terminal state")
            completed = sum(c["status"] == "True" for c in terminal)
            need(completed <= 1, "contradictory Job terminals")
            job_deleted = deleting(job["metadata"])
            for c in terminal:
                if c.get("lastTransitionTime") is not None:
                    need(instant(c["lastTransitionTime"]) <= end, "Job terminal timestamp is in the future")
        with unknown_at("producer", "node-intent", **producer):
            intent, binding = node_intent(pod, category, pvcs, pvs)
        # An unqualified producer still makes the observation unknown.
        # Its scope can name this node only after node intent was verified.
        with unknown_at("node" if intent == node else "producer", "scheduling",
                        node_intent=bounded_identity(intent), **producer):
            conditions = [c for c in status.get("conditions", []) if c.get("type") == "PodScheduled"]
            assigned = pod.get("spec", {}).get("nodeName")
            created = instant(m.get("creationTimestamp"))
            # The Pod read follows the sample's start, so a pod can be
            # created between them; one created after the reads ended is
            # a clock this sample cannot trust.
            newborn = (not conditions and not assigned and phase == "Pending" and created <= end
                       and (start - created).total_seconds() <= NEWBORN_BOUND_SECONDS)
            need(newborn or len(conditions) == 1, "PodScheduled condition is absent or duplicated")
            scheduled = None
            if not newborn:
                condition = conditions[0]
                scheduled = condition.get("status")
                need(scheduled in ("True", "False"), "PodScheduled state is unknown")
                need(bool(assigned) == (scheduled == "True"), "nodeName and PodScheduled contradict")
                need(not assigned or assigned == intent, "assignment and required node disagree")
                transitioned = instant(condition.get("lastTransitionTime"))
                # Up to the end of the reads, as for a newborn: a pod can be
                # placed while this sample is being read (backlog a95c79ec).
                need(created <= transitioned <= end, "Pod timestamps are future or contradictory")
            if job["metadata"].get("creationTimestamp") is not None:
                need(instant(job["metadata"]["creationTimestamp"]) <= created, "Job and Pod creation timestamps contradict")
            if not assigned and not newborn:
                need(phase == "Pending", "unscheduled Pod is not Pending")
                message = text(condition.get("message"), "scheduler message")
                reason = text(condition.get("reason"), "scheduler reason")
        if intent != node:
            continue
        identity = {"namespace": m["namespace"], "pod": m["name"], "pod_uid": m["uid"],
                    "owner": owner["name"], "owner_uid": owner["uid"], "category": category,
                    "node_intent": intent, "phase": phase, "pod_scheduled": scheduled,
                    "assigned_node": assigned or None, **binding}
        # Validate the same Pending proof BEFORE excluding a retained
        # Pod. A terminal is not permission to ignore bad identity,
        # contradictory scheduling, malformed deletion or future time.
        if completed or job_deleted or pod_deleted:
            retained.append({**identity, "exclusion": "controller terminal" if completed else "deleting",
                             "job_deletion_timestamp": job["metadata"].get("deletionTimestamp"),
                             "pod_deletion_timestamp": m.get("deletionTimestamp")})
            continue
        if newborn:
            too_new.append({**identity, "created_at": m["creationTimestamp"],
                            "age_seconds": max(0, int((start - created).total_seconds())),
                            "bound_seconds": NEWBORN_BOUND_SECONDS})
            continue
        if assigned:
            placed.append(identity)
            continue
        age = max(0, int((start - transitioned).total_seconds()))
        bound = min(minutes * 60, WORKER_BOUND_SECONDS) if category == "worker" else minutes * 60
        capacity = reason == "Unschedulable" and bool(re.search(r"\bInsufficient (cpu|memory)\b", message))
        wait = {**identity, "unscheduled_since": condition["lastTransitionTime"],
                "unscheduled_seconds": age, "bound_seconds": bound, "reason": reason, "message": message,
                "capacity_cause": capacity,
                "message_scope": "scheduler aggregate refusal; not a per-node resource diagnosis"}
        waiting.append(wait)
        if capacity and age > bound:
            findings.append(wait)
    result = {"schema": 1, "status": "observed", "node": node, "node_uid": node_uid, "threshold_minutes": minutes,
              "sampled_at": sampled_at, "completed_at": completed_at, "clock_source": "forge-host-wall-clock",
              "snapshot": "sequential Kubernetes GET read window; not atomic",
              "resource_versions": {k: data[k]["metadata"]["resourceVersion"] for k in ("pods", "jobs", "pvcs", "pvs")},
              "placed": placed, "waiting": waiting, "retained": retained, "too_new": too_new,
              "findings": findings,
              "qualification": "read-only source observation; no alarm or authoritative freshness judgement"}
    encoded = json.dumps(result, sort_keys=True)
    with unknown_at("sample", "output"):
        need(len(encoded.encode()) <= MAX_OUTPUT, "observation exceeds bounded output; no partial observation")
    return encoded


def unique_object(pairs):
    result = {}
    for key, value in pairs:
        need(key not in result, "duplicate JSON object key")
        result[key] = value
    return result


def decode(raw):
    return json.loads(raw, object_pairs_hook=unique_object,
                      parse_constant=lambda _: need(False, "non-finite JSON number"))


def main():
    try:
        need(len(sys.argv) in (4, 5, 10), "usage: pod-scheduling.py node minutes sampled_at [completed_at [node pods jobs pvcs pvs]]")
        node, threshold, sampled_at = sys.argv[1:4]
        need(re.fullmatch(r"[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?", node), "invalid node")
        need(re.fullmatch(r"[1-9][0-9]{0,8}", threshold), "invalid positive minutes")
        if len(sys.argv) == 10:
            data, total = {}, 0
            for key, path in zip(("node", "pods", "jobs", "pvcs", "pvs"), sys.argv[5:]):
                with unknown_at("node" if key == "node" else "inventory", key):
                    with open(path, "rb") as stream:
                        raw = stream.read(MAX_INPUT + 1)
                    total += len(raw)
                    need(total <= MAX_INPUT, "inventory exceeds bounded input")
                    data[key] = decode(raw)
        else:
            raw = sys.stdin.buffer.read(MAX_INPUT + 1)
            need(len(raw) <= MAX_INPUT, "inventory exceeds bounded input")
            data = decode(raw)
        need(isinstance(data, dict), "inventory is not an object")
        print(observe(data, node, int(threshold), sampled_at, sys.argv[4] if len(sys.argv) >= 5 else sampled_at))
        return 0
    except READ_ERRORS as error:
        evidence = error.evidence if isinstance(error, Unknown) else {"scope": "sample", "stage": "input"}
        print(json.dumps({"schema": 1, "status": "unknown", "error": str(error)[:1024],
                          "unknown": evidence}))
        return 1


if __name__ == "__main__":
    sys.exit(main())
