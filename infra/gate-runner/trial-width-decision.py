"""Compare six qualified gate-width trial observations under design f9cad6eb D4.

Read bounded JSON on stdin and print one decision. Input is a projection of
already qualified receipts, not raw gate packets. The caller authenticates
receipt bytes and verifies the frozen seed, roster and regression evidence.
This helper neither collects observations nor applies widths.
"""

import json
import re
import sys

MAX_BYTES = 16 * 1024
GIB = 1 << 30
MAX_UINT = (1 << 64) - 1
ARM_CONFIG = {"A": (4, 2, 100), "B": (6, 2, 150), "C": (4, 4, 100)}
HEX40 = re.compile(r"[0-9a-f]{40}")
HEX64 = re.compile(r"[0-9a-f]{64}")
UUID = re.compile(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}")


def unique_object(pairs):
    row = dict(pairs)
    if len(row) != len(pairs):
        raise ValueError("duplicate object key")
    return row


def matches(pattern, value):
    return isinstance(value, str) and pattern.fullmatch(value)


def integer(row, field, minimum=0, maximum=MAX_UINT):
    value = row.get(field)
    if type(value) is not int or not minimum <= value <= maximum:
        raise ValueError(f"missing or invalid {field}")
    return value


def parse_runs(raw):
    if not raw or len(raw) > MAX_BYTES:
        raise ValueError("missing or oversized trial evidence")
    try:
        trial = json.loads(raw.decode("utf-8"), object_pairs_hook=unique_object)
    except (ValueError, RecursionError):
        raise ValueError("malformed or ambiguous trial evidence") from None
    if not isinstance(trial, dict):
        raise ValueError("trial must be an object")
    head, branch, runs = (trial.get(key) for key in ("head", "branch", "runs"))
    if not matches(HEX40, head) or not isinstance(branch, str) or not 0 < len(branch) < 256:
        raise ValueError("expected one trial branch and full source head")
    if not isinstance(runs, list) or len(runs) != 6:
        raise ValueError("expected six trials")

    arms = {arm: [] for arm in ARM_CONFIG}
    gate_ids, digests, rosters, cargo_widths = set(), set(), set(), set()
    for row in runs:
        if not isinstance(row, dict):
            raise ValueError("trial run must be an object")
        arm = row.get("arm")
        if not isinstance(arm, str) or arm not in ARM_CONFIG:
            raise ValueError("undeclared trial arm")
        gate_id, digest, roster = (row.get(key) for key in
                                   ("gate_run", "receipt_sha256", "test_roster_sha256"))
        if not matches(UUID, gate_id) or not matches(HEX64, digest) or not matches(HEX64, roster):
            raise ValueError("missing or invalid run, receipt or roster identity")
        if gate_id in gate_ids or digest in digests:
            raise ValueError("trial contains a reused gate or receipt")
        gate_ids.add(gate_id)
        digests.add(digest)
        rosters.add(roster)
        if any(row.get(key) != value for key, value in
               {"head": head, "branch": branch, "frozen_seed_head": head, "mode": "full"}.items()):
            raise ValueError("a gate differs in branch, head, frozen seed or full mode")

        config = tuple(integer(row, key) for key in
                       ("test_binaries", "test_threads", "max_connections"))
        # A data-driven cap adjustment for arm C needs its own qualified
        # connection witness under D1. This comparator handles fixed caps.
        if config != ARM_CONFIG[arm]:
            raise ValueError(f"unqualified width or Postgres cap for arm {arm}")
        integer(row, "cpu_request_millicores", 4000, 4000)
        integer(row, "cpu_limit_millicores", 20000, 20000)
        cargo_widths.add(integer(row, "cargo_jobs", 1))
        test_time = integer(row, "test_ms", 1)
        integer(row, "total_ms", test_time)
        integer(row, "other_gates")
        integer(row, "gate_cpu_peak_millicores")
        integer(row, "gate_memory_peak_bytes")
        integer(row, "postgres_peak_bytes")
        integer(row, "postgres_limit_bytes", 9 * GIB, 9 * GIB)
        integer(row, "io_some_avg10_hundredths", 0, 10_000)
        integer(row, "io_full_avg10_hundredths", 0, 10_000)
        integer(row, "baseline_regressions")
        if row.get("verdict") not in ("green", "failed", "refused", "lost"):
            raise ValueError("trial verdict is absent or nonterminal")
        arms[arm].append(row)

    if any(len(rows) != 2 for rows in arms.values()) or len(rosters) != 1 or len(cargo_widths) != 1:
        raise ValueError("repeats, test roster or Cargo widths are incomparable")
    if any(row["verdict"] != "green" or row["baseline_regressions"] for row in arms["A"]):
        raise ValueError("baseline has no two comparable green repeats")
    for rows in arms.values():
        rows.sort(key=lambda row: row["gate_run"])
    return arms


def failures(row, baseline_total):
    reasons = []
    # Integer arithmetic includes the exact 15% boundary without rounding
    # either the test times or their two-repeat baseline mean.
    if 200 * row["test_ms"] > 85 * baseline_total:
        reasons.append("test-time")
    if row["verdict"] != "green":
        reasons.append("verdict")
    if row["baseline_regressions"]:
        reasons.append("baseline-regression")
    if max(row["io_some_avg10_hundredths"], row["io_full_avg10_hundredths"]) >= 6500:
        reasons.append("drive-pressure")
    if row["postgres_limit_bytes"] - row["postgres_peak_bytes"] < GIB:
        reasons.append("sidecar-headroom")
    return reasons


def decide_width_trial(raw):
    baseline = {"state": "inconclusive", "arm": "A", "follow_up": False}
    try:
        arms = parse_runs(raw)
    except ValueError as error:
        return {**baseline, "reason": str(error)}
    totals = {arm: sum(row["test_ms"] for row in rows) for arm, rows in arms.items()}
    candidates = {arm: [failures(row, totals["A"]) for row in arms[arm]] for arm in ("B", "C")}
    evidence = {arm: [{"gate_run": row["gate_run"], "receipt_sha256": row["receipt_sha256"]}
                      for row in rows] for arm, rows in arms.items()}
    result = {**baseline, "candidates": candidates, "test_totals_ms": totals, "evidence": evidence}
    qualified = [arm for arm, repeats in candidates.items() if not any(repeats)]
    if not qualified:
        return {**result, "state": "keep-baseline", "reason": "no-candidate-met-d4"}
    if len(qualified) == 2 and totals["B"] == totals["C"]:
        return {**result, "reason": "qualifying-candidates-tied"}
    return {**result, "state": "adopt", "arm": min(qualified, key=totals.__getitem__),
            "follow_up": len(qualified) == 2}


if __name__ == "__main__":
    print(json.dumps(decide_width_trial(sys.stdin.buffer.read(MAX_BYTES + 1)), sort_keys=True))
