#!/usr/bin/env python3
"""Read the PXE allowlist from protected, in-progress node joins (0fafa280).

collect takes a read port. No actor name or claimed role is authorization:
the admitted authorization field must reserve hardware_addr to the verified
platform-admin signer door. Old unprotected joins answer nobody. That
declaration is fixed on the step at admission and cannot be patched away.
"""
import re
import argparse
import json
from pathlib import Path
import subprocess
import sys
import time
import uuid


# The whole refresh, one read of it, and the rest between two tries.
DEADLINE_SECONDS = 40
READ_SECONDS = 5
PAUSE_SECONDS = 1
# curl: 7 refused, 28 timed out, 52 closed with no reply, 56 reset. With
# the three statuses a proxy answers for an absent server, these say the
# system of record is away, not what it answered.
TRANSIENT_CURL = (7, 28, 52, 56)
TRANSIENT_HTTP = (b"502", b"503", b"504")
# The shell carries these two excerpts onto the converge packet. A full
# HTTP body in either would spend the packet budget (0ffc3ca3, A1).
DIAGNOSTIC_BYTES = 400
TRUNCATED = b"... [truncated]"


class Refusal(ValueError):
    """An unreadable or incomplete source is not an empty registry."""


class Transient(Refusal):
    """The system of record did not answer; the same read may yet."""


class Tally:
    """How many reads one refresh took, so a slow source is still seen."""

    def __init__(self):
        self.reads = self.again = 0
        self.cause = ""

    def __str__(self):
        after = f" after {self.cause}" if self.again else ""
        return f"{self.reads} read(s), {self.again} of them read again{after}"


def diagnostic_excerpt(message):
    encoded = message.encode("utf-8", errors="replace")
    if len(encoded) <= DIAGNOSTIC_BYTES:
        return encoded.decode("utf-8")
    prefix = encoded[:DIAGNOSTIC_BYTES - len(TRUNCATED)].decode("utf-8", errors="ignore")
    return prefix + TRUNCATED.decode("ascii")


def protected(step, *, authored=False):
    if not isinstance(step, dict):
        return False
    fields = step.get("fields")
    if not isinstance(fields, list):
        return False
    mac_fields = [f for f in fields if isinstance(f, dict) and f.get("name") == "hardware_addr"]
    selectors = step.get("audience" if authored else "metadata")
    if not isinstance(selectors, dict):
        return False
    authority = selectors.get("role" if authored else "authority_role")
    return (authority == "platform-admin"
            and step.get("sign_offs_required") == ["platform-admin"]
            and len(mac_fields) == 1 and mac_fields[0].get("writer") == "signer")


def unique_step(steps, slug, key="spec_slug"):
    found = [s for s in steps if isinstance(s, dict) and s.get(key) == slug]
    if len(found) != 1:
        raise Refusal(f"expected one {slug} step, found {len(found)}")
    return found[0]


def collect(fetch):
    """Return sorted MACs only after holding every page and full packet.

    fetch returns JSON or raises Refusal; neither transport failure nor a
    cut answer can leave a partial allowlist on stdout. Individual bad MACs
    are refused by name on stderr while other supported joins still work.
    """
    workflow = fetch("/api/workflows/join-a-node")
    if not isinstance(workflow, dict) or workflow.get("kind") != "join-a-node" or (
            workflow.get("status") != "active" or not isinstance(workflow.get("steps"), list)):
        raise Refusal("join-a-node workflow control is not an active protocol")
    if not protected(unique_step(workflow["steps"], "authorize-netboot", "title"), authored=True):
        raise Refusal("join-a-node authorization does not reserve the MAC to the platform-admin signer")

    ids = []
    seen = set()
    total = None
    while total is None or len(ids) < total:
        page = fetch(f"/api/jobs?kind=join-a-node&status=open&limit=100&offset={len(ids)}")
        if not isinstance(page, dict) or not isinstance(page.get("data"), list):
            raise Refusal("join list is not a paged job list")
        count = page.get("total")
        if type(count) is not int or not 0 <= count <= 5000:
            raise Refusal("join list total is missing, invalid or exceeds the bounded read")
        if total is not None and total != count:
            raise Refusal("join list total moved during the read")
        total = count
        if not page["data"] and len(ids) < total:
            raise Refusal("join list ended before its declared total")
        for row in page["data"]:
            try:
                identity = row["id"]
                if not isinstance(identity, str) or str(uuid.UUID(identity)) != identity:
                    raise ValueError("not a canonical UUID")
            except (KeyError, TypeError, ValueError, AttributeError) as error:
                raise Refusal("join list contains an invalid packet identity") from error
            if identity in seen:
                raise Refusal("join list repeats a packet; its pages are not complete")
            seen.add(identity)
            ids.append(identity)
        if len(ids) > total:
            raise Refusal("join list holds more rows than its declared total")

    allowed = set()
    for identity in ids:
        packet = fetch(f"/api/jobs/{identity}")
        if not isinstance(packet, dict) or packet.get("id") != identity or (
                packet.get("kind") != "join-a-node" or not isinstance(packet.get("steps"), list)):
            raise Refusal(f"packet {identity} did not read back as the named node join")
        if packet.get("status") != "open":
            continue
        authorization = unique_step(packet["steps"], "authorize-netboot")
        measure = unique_step(packet["steps"], "measure")
        apply = unique_step(packet["steps"], "apply")
        if authorization.get("status") != "completed" or (
                measure.get("status") not in ("pending", "ready", "active", "completed")) or (
                apply.get("status") not in ("pending", "ready")):
            continue
        if not protected(authorization):
            print(f"netboot: join {identity} has no protected platform-admin MAC; refused", file=sys.stderr)
            continue
        if authorization["metadata"].get("decision") != "approved":
            continue
        raw = authorization["metadata"].get("hardware_addr")
        mac = raw.lower().replace("-", ":") if isinstance(raw, str) else ""
        if re.fullmatch(r"[0-9a-f]{2}(?::[0-9a-f]{2}){5}", mac) is None:
            print(f"netboot: join {identity} hardware_addr {raw!r} is not one MAC; refused", file=sys.stderr)
            continue
        allowed.add(mac)
    return sorted(allowed)


def http_reader(base, reader, machine_header, before_retry=()):
    """The host adapter keeps status, identity and bounded refusal details.

    The shell's existing secret-header door supplies @file, never a token
    value. No redirect can forward that credential to another host. Each
    read and the whole refresh are bounded; timeout answers no MACs.

    Returns the fetch and its Tally. A read the system of record did not
    answer is tried again until the refresh's one deadline: a single
    5 second curl that met a roll failed the forge's whole converge seven
    times in ten days (79c1ca1b). An answer, a 4xx or a body that is not
    JSON included, is never asked for twice. before_retry is run once,
    ahead of the first retry: netboot.sh stops its listeners with it, so
    no machine is answered from the older list while this waits.
    """
    if re.fullmatch(r"https?://[^/?#\s@]+(?::[0-9]+)?", base) is None:
        raise Refusal("the system-of-record base is not one http(s) origin")
    try:
        identity = json.loads(reader)
    except (TypeError, json.JSONDecodeError) as error:
        raise Refusal("the system-of-record reader is not a named JSON identity") from error
    if not isinstance(identity, dict) or identity.get("role") != "audit-readonly" or not identity.get("id"):
        raise Refusal("the system-of-record reader is not named audit-readonly")
    if machine_header and (not machine_header.startswith("@") or "\n" in machine_header):
        raise Refusal("the machine header must be the secret-header door's file reference")
    deadline = time.monotonic() + DEADLINE_SECONDS
    tally = Tally()

    def unanswered(error):
        return Refusal(f"{error}; no answer within the {DEADLINE_SECONDS} second bound")

    def fetch(path):
        retrying = None
        while True:
            try:
                return read_once(path, retrying)
            except Transient as error:
                if not tally.again:
                    tally.cause = diagnostic_excerpt(" ".join(str(error).split()))
                    pause_once()
                if deadline - time.monotonic() <= PAUSE_SECONDS:
                    raise unanswered(error) from error
                retrying = error
                time.sleep(PAUSE_SECONDS)
                tally.again += 1

    def pause_once():
        if not before_retry:
            return
        try:
            subprocess.run(before_retry, check=True, stdout=subprocess.DEVNULL,
                           timeout=max(0.1, deadline - time.monotonic()))
        except (OSError, subprocess.SubprocessError) as error:
            raise Refusal(f"{tally.cause}; not tried again, the listeners could not be stopped: {error}") from error

    def read_once(path, retrying):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            # A busy host can sleep through the deadline. What ended the
            # refresh is still the failure being retried (905a4acb).
            if retrying:
                raise unanswered(retrying) from retrying
            raise Refusal(f"the complete node-join read exceeded its {DEADLINE_SECONDS} second bound")
        tally.reads += 1
        argv = ["curl", "-sS", "--noproxy", "*", "--max-time", str(min(READ_SECONDS, remaining)),
                "--max-filesize", "2097152", "-H", "x-boss-user: " + reader]
        if machine_header:
            argv += ["-H", machine_header]
        argv += ["-w", "\n%{http_code}", base + path]
        try:
            result = subprocess.run(argv, capture_output=True, timeout=min(READ_SECONDS + 1, remaining))
        except subprocess.TimeoutExpired as error:
            raise Transient(f"{path}: the bounded system-of-record read did not end in time") from error
        except OSError as error:
            raise Refusal(f"{path}: the bounded system-of-record read could not finish: {type(error).__name__}") from error
        if result.returncode:
            kind = Transient if result.returncode in TRANSIENT_CURL else Refusal
            raise kind(diagnostic_excerpt(
                f"{path}: curl exited {result.returncode}: {result.stderr.decode(errors='replace')}"))
        body, separator, status = result.stdout.rpartition(b"\n")
        if not separator or not re.fullmatch(rb"2[0-9]{2}", status):
            kind = Transient if status in TRANSIENT_HTTP else Refusal
            raise kind(diagnostic_excerpt(
                f"{path}: HTTP {status.decode(errors='replace')}: {body.decode(errors='replace')}"))
        try:
            return json.loads(body)
        except (ValueError, UnicodeError) as error:
            raise Refusal(diagnostic_excerpt(f"{path}: response was not JSON: {body!r}")) from error

    return fetch, tally


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--base")
    source.add_argument("--fixture", type=Path, help="redirected-host tests only: path-to-JSON read map")
    parser.add_argument("--reader", default="")
    parser.add_argument("--machine-header", default="")
    parser.add_argument("--before-retry", nargs="+", default=[], metavar="ARGV",
                        help="last: the command run once before the first retry; if it fails there is none")
    args = parser.parse_args()
    tally = None
    try:
        if args.fixture:
            mapping = json.loads(args.fixture.read_text())

            def fetch(path):
                if not isinstance(mapping, dict) or path not in mapping:
                    raise Refusal(f"fixture does not hold the required read {path}")
                return mapping[path]
        else:
            fetch, tally = http_reader(args.base, args.reader, args.machine_header, args.before_retry)
        macs = collect(fetch)
    except (Refusal, OSError, ValueError, TypeError, KeyError) as error:
        took = f" ({tally})" if tally else ""
        print(f"netboot: allowlist DOWN — {error}{took}; answering nobody", file=sys.stderr)
        return 1
    if tally:
        print(f"netboot: allowlist read in {tally}", file=sys.stderr)
    print(" ".join(macs))
    return 0


if __name__ == "__main__":
    sys.exit(main())
