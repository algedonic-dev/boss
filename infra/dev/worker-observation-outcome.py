"""Read-only ownership and dispute evidence for observation retention (bb3b00c6).

The caller supplies literal run-owner records and an independently selected
known-positive run. The reader accepts a jobs API GET path and returns the
HTTP status and decoded JSON. It must have read access to the whole real job
population for the queried kinds. A listing's total counts only jobs visible
to the reader, so the known-positive control cannot detect a scope filter.
This adapter never touches the receipt store.
"""
import json
import re
from urllib.parse import urlencode


SESSION = re.compile(r"dev-build-[0-9a-f]{16}")
UUID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")
MERGE_REF = re.compile(r"[0-9a-f]{12,40}")
PAGE_SIZE = 64
MAX_JOBS = 4096
MAX_SESSIONS = 64


class IncompleteEvidence(ValueError):
    pass


def evidence(outcome, disputed=None, car=None, why=None):
    return dict(outcome=outcome, disputed=disputed, car=car, why=why,
                owners_complete=outcome != "unknown")


def canonical_id(value):
    return isinstance(value, str) and UUID.fullmatch(value) is not None


def get(read, path):
    status, body = read(path)
    if status != 200:
        raise IncompleteEvidence(f"{path} answered HTTP {status}")
    if not isinstance(body, dict):
        raise IncompleteEvidence(f"{path} did not answer with a JSON object")
    return body


def list_jobs(read, *, full=False, **filters):
    if full:
        filters["full"] = "true"
    seen = set()
    expected = None
    while True:
        offset = len(seen)
        path = "/api/jobs?" + urlencode(dict(
            filters, partition="real", order="oldest", limit=PAGE_SIZE, offset=offset))
        page = get(read, path)
        if full and page.get("full") is not True:
            raise IncompleteEvidence("jobs listing did not serve full steps")
        total, rows = page.get("total"), page.get("data")
        if (type(total) is not int or not 0 <= total <= MAX_JOBS
                or (expected is not None and expected != total)
                or page.get("offset") != offset or not isinstance(rows, list)
                or len(rows) != min(PAGE_SIZE, total - offset)):
            raise IncompleteEvidence("jobs listing is incomplete, moved, or exceeds its bound")
        expected = total
        for row in rows:
            job_id = row.get("id")
            if not canonical_id(job_id) or job_id in seen:
                raise IncompleteEvidence("jobs listing returned an invalid or duplicate identity")
            seen.add(job_id)
            yield row
        if len(seen) == expected:
            return


def run_jobs(read, kind, run, *, full=False):
    for row in list_jobs(read, kind=kind, metadata=json.dumps({"agent_run": run}), full=full):
        if row.get("kind") != kind or row["metadata"].get("agent_run") != run:
            raise IncompleteEvidence("jobs listing returned a record outside the owning run")
        yield row


def prior_changes(read, car):
    car_id = car["id"]
    history = get(read, f"/api/jobs/{car_id}/review-history")
    rows = history.get("data")
    if (history.get("car") != car_id or not isinstance(rows, list)
            or history.get("total") != len(rows) or len(rows) > 200):
        raise IncompleteEvidence("car review history is incomplete")
    verdicts = []
    seen = set()
    for row in rows:
        run_id = row.get("id")
        metadata = row["metadata"]
        review = metadata.get("review") or {}
        packet = metadata.get("packet")
        if (not canonical_id(run_id) or run_id in seen or row.get("kind") != "agent-run"
                or (packet and (packet != car_id or metadata.get("step") != "review"))
                or (not packet and review.get("car") != car_id)):
            raise IncompleteEvidence("car review history returned invalid lineage")
        seen.add(run_id)
        verdicts.append(review.get("verdict"))
    verdicts.extend(step["metadata"].get("verdict") for step in car["steps"]
                    if step.get("spec_slug") in ("review", "landed-review"))
    return any(verdict and verdict != "release" for verdict in verdicts)


def run_outcome(read, run):
    packet = get(read, f"/api/jobs/{run}")
    if packet.get("id") != run or packet.get("kind") != "agent-run":
        raise IncompleteEvidence("the run read returned a different packet")
    gates = list(run_jobs(read, "gate-run", run))
    if any(gate["status"] == "closed" and gate["metadata"].get("outcome") == "failed"
           for gate in gates):
        return evidence("failed", why="a gate on the owning run went red")
    if packet.get("status") != "closed":
        return evidence("unknown", why="the owning run is open or its terminal is unavailable")
    outcome = packet["metadata"].get("outcome")
    if outcome and outcome != "landed":
        return evidence("failed", why=f"the owning run closed {outcome}")
    if outcome != "landed":
        return evidence("unknown", why="the owning run has no recorded outcome")
    gate_outcomes = [gate["metadata"].get("outcome") for gate in gates]
    if (any(gate["status"] != "closed" for gate in gates)
            or "completed" not in gate_outcomes
            or any(value not in ("completed", "lost", "refused", "withdrawn")
                   for value in gate_outcomes)):
        return evidence("unknown", why="the delivering run's gate evidence is incomplete")
    cars = list(run_jobs(read, "ship-a-change", run, full=True))
    if len(cars) != 1:
        return evidence("unknown", why="the delivering run does not have exactly one car")
    car, = cars
    car_id = car["id"]
    metadata = car["metadata"]
    if metadata.get("unlanded") == "true" or metadata.get("outcome") in ("unlanded", "superseded"):
        return evidence("unknown", disputed=True, car=car_id, why="the car lost its merge")
    if (car["status"] != "closed" or metadata.get("outcome") != "merged"
            or metadata.get("merged") != "true" or not canonical_id(metadata.get("train"))
            or not MERGE_REF.fullmatch(metadata.get("merge_ref") or "")):
        return evidence("unknown", car=car_id, why="the car has no completed merge record")
    return evidence("successful", disputed=prior_changes(read, car), car=car_id)


def open_disputes(read, ids):
    # Operators name packets by full IDs or the ordinary eight-character
    # abbreviation. A prefix collision errs toward keeping the evidence.
    by_label = {}
    for packet in ids:
        for label in (packet, packet[:8]):
            by_label.setdefault(label, set()).add(packet)
    labels = re.compile(r"(?<![0-9a-f])(?:"
                        + "|".join(sorted(by_label, key=len, reverse=True))
                        + r")(?![0-9a-f])", re.I)
    disputed = set()
    kinds = ("backlog-item", "incident")
    for row in list_jobs(read, kinds=json.dumps(kinds), status="open", full=True):
        if row.get("kind") not in kinds or row.get("status") != "open":
            raise IncompleteEvidence("open dispute listing returned an unexpected packet")
        for match in labels.finditer(json.dumps(row)):
            disputed.update(by_label[match.group().lower()])
    return disputed


def session_outcomes(read, positive_run, owners):
    """Return a bounded, JSON-serializable result for each requested session.

    The positive run is the independently established newest closed run with a
    merged car. Its successful read and all other reads must agree in the same
    pass. The result is only owner evidence. Ordering, file identity and
    writer exclusion must be established before it can feed any archive action.
    """
    if len(owners) > MAX_SESSIONS:
        raise ValueError("session batch exceeds the evidence bound")
    try:
        if not canonical_id(positive_run):
            raise IncompleteEvidence("the known-positive run has no canonical identity")
        control = run_outcome(read, positive_run)
        if control["outcome"] != "successful":
            raise IncompleteEvidence("the known-positive run did not read as successful")
        runs = {positive_run: control}
        results = {}
        owner_ids = {}
        for session, owner in owners.items():
            run = owner.get("run") if isinstance(owner, dict) else None
            if (not SESSION.fullmatch(session) or not canonical_id(run)
                    or owner.get("session") != session):
                results[session] = evidence("unknown", why="no exact literal session owner")
                continue
            if run not in runs:
                runs[run] = run_outcome(read, run)
            owner_ids[session] = run
            results[session] = runs[run].copy()
        candidates = {run for run in owner_ids.values() if runs[run]["outcome"] == "successful"}
        if candidates:
            disputed = open_disputes(read, candidates | {runs[run]["car"] for run in candidates})
            for session, run in owner_ids.items():
                if run in disputed or results[session]["car"] in disputed:
                    results[session]["disputed"] = True
        return results
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
        return {session: evidence("unknown", why=str(error)) for session in owners}
