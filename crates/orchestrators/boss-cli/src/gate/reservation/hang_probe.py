"""Measure the wide test runner's live binary using its Cargo listing and /proc."""

import base64
import json
import os
import re
import select
import signal
import stat
import sys
import time
from pathlib import Path

PROC = Path("/proc")
TARGET = Path("/gate-target/target")
STATE = TARGET / "cargo-test-wide"
MIN_AGE = 30 * 60
SAMPLE = 120
MAX_BYTES = 2 * 1024 * 1024
MAX_LISTING_BYTES = 16 * 1024 * 1024
MAX_THREADS = 512


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def stat_fields(text):
    # comm may contain spaces and closing parentheses. Field 3 comes
    # after the LAST closing parenthesis, irrespective of the comm.
    fields = text.rsplit(")", 1)[1].split()
    return int(fields[1]), int(fields[19]), int(fields[11]), int(fields[12]), fields[0]


def measure(task):
    return stat_fields((task / "stat").read_text())


def counter(fields):
    _, start, user, system, state = fields
    return start, user, system, state


def descendants(pid):
    # A test that waits on a program it started sleeps at zero CPU while
    # that program works, and its own counters take the child's time only
    # once it is reaped. A process stat adds up all of its threads. One
    # whose parent has already exited is not found here.
    children = {}
    for task in PROC.iterdir():
        if not task.name.isascii() or not task.name.isdecimal():
            continue
        try:
            fields = measure(task)
        except (FileNotFoundError, ProcessLookupError):
            continue
        children.setdefault(fields[0], []).append((int(task.name), counter(fields)))
    found, walk = {}, [pid]
    while walk:
        for child, fields in children.get(walk.pop(), ()):
            if child not in found:
                found[child] = fields
                walk.append(child)
    require(len(found) <= MAX_THREADS, "test's child processes exceed the capture bound")
    return found


def sample(process):
    fields = measure(process)
    uptime = float((PROC / "uptime").read_text().split()[0])
    tasks = sorted((process / "task").iterdir())
    require(len(tasks) <= MAX_THREADS, "test thread set exceeds the capture bound")
    return {
        "age_seconds": uptime - fields[1] / os.sysconf("SC_CLK_TCK"),
        "process": counter(fields),
        "threads": {
            int(task.name): counter(measure(task))
            for task in tasks
        },
        "children": descendants(int(process.name)),
    }


def is_hung(before, after, elapsed):
    def unchanged(a, b):
        return a[:3] == b[:3] and a[3] in ("S", "D") and b[3] in ("S", "D")

    def idle(a, b):
        # A child may be asleep, stopped or ended and not yet reaped.
        return a[:3] == b[:3] and "R" not in (a[3], b[3])

    threads, children = before["threads"], before["children"]
    return (
        before["age_seconds"] >= MIN_AGE
        and elapsed >= SAMPLE
        and unchanged(before["process"], after["process"])
        and bool(threads)
        and threads.keys() == after["threads"].keys()
        and all(unchanged(t, after["threads"][key]) for key, t in threads.items())
        and children.keys() == after["children"].keys()
        and all(idle(c, after["children"][key]) for key, c in children.items())
    )


def bounded_regular(path, limit=MAX_BYTES):
    # A log or listing may be absent, replaced, or too large. Preserve
    # the whole file read before authorizing the operation or refuse.
    if path.is_relative_to(STATE):
        # Keep the read within the runner's own workspace, including
        # when a path component is replaced by a symlink between reads.
        base = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
        try:
            for component in path.parts[1:-1]:
                child = os.open(
                    component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=base
                )
                os.close(base)
                base = child
            fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=base)
        finally:
            os.close(base)
    else:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        require(stat.S_ISREG(os.fstat(stream.fileno()).st_mode), "not a regular file")
        data = stream.read(limit + 1)
    require(len(data) <= limit, "evidence exceeds the capture bound")
    return data


def listed_binary(binary):
    require(re.fullmatch(r"[A-Za-z0-9_-]+-[0-9a-f]{16}", binary), "expected a Cargo binary basename")
    matches = []
    for line in bounded_regular(STATE / "listing.json", MAX_LISTING_BYTES).splitlines():
        item = json.loads(line)
        if item.get("reason") != "compiler-artifact" or item.get("profile", {}).get("test") is not True:
            continue
        path = Path(item.get("executable") or "")
        if path.name == binary and path.parent == TARGET / "debug/deps":
            matches.append((path, item))
    require(len(matches) == 1, "binary does not name exactly one Cargo test artifact")
    return matches[0]


def selected_process(path):
    matches = []
    for task in PROC.iterdir():
        if not task.name.isascii() or not task.name.isdecimal():
            continue
        try:
            if os.readlink(task / "exe") == str(path):
                matches.append(task)
        except (FileNotFoundError, ProcessLookupError, PermissionError):
            # A disappearing/foreign process cannot establish the ownership we need.
            continue
    require(len(matches) == 1, "artifact does not name exactly one live test process")
    return matches[0]


def process_identity(process, path):
    pid = int(process.name)
    require(pid > 1 and os.readlink(process / "exe") == str(path), "test process changed")
    parent, start, *_ = measure(process)
    parent_path = PROC / str(parent)
    argv = (parent_path / "cmdline").read_bytes().rstrip(b"\0").split(b"\0")
    require(
        len(argv) >= 4 and Path(os.fsdecode(argv[1])).name == "cargo-test-wide.sh"
        and argv[2:4] == [b"run", os.fsencode(STATE)],
        "test process does not belong to the wide test runner",
    )
    logfile = os.readlink(process / "fd/1")
    require(
        Path(logfile).parent == STATE / "logs"
        and re.fullmatch(r"[1-9][0-9]*\.log", Path(logfile).name)
        and os.readlink(process / "fd/2") == logfile,
        "test output is not the wide test runner's per-binary log",
    )
    return {
        "pid": pid,
        "start": start,
        "parent": parent,
        "parent_start": measure(parent_path)[1],
        "pid_namespace": os.readlink(process / "ns/pid"),
        "log": logfile,
    }


def snapshot(process, identity):
    def encode(path):
        return base64.b64encode(bounded_regular(path)).decode("ascii")

    tasks = sorted((process / "task").iterdir())
    require(len(tasks) <= MAX_THREADS, "test thread set changed before capture")
    return {
        "process": {name: encode(process / name) for name in ("cmdline", "stat", "status", "wchan")},
        "threads": {
            task.name: {name: encode(task / name) for name in ("comm", "stat", "wchan")}
            for task in tasks
        },
        # What the test was waiting on, if it had started anything.
        "children": {
            str(pid): {name: encode(PROC / str(pid) / name) for name in ("comm", "stat", "wchan")}
            for pid in descendants(int(process.name))
        },
        "output": encode(Path(identity["log"])),
        # Runtime images do not guarantee a tracer. The state and counters above
        # supply the measurements without attaching a debugger to the test.
        "stack": "unavailable: this probe does not attach a debugger",
    }


def probe(binary):
    path, artifact = listed_binary(binary)
    process = selected_process(path)
    identity = process_identity(process, path)
    before = sample(process)
    require(before["age_seconds"] >= MIN_AGE, "test process has run for less than 30 minutes")
    start = time.monotonic()
    time.sleep(SAMPLE)
    after = sample(process)
    elapsed = time.monotonic() - start
    require(is_hung(before, after, elapsed), "states or counters of the test and its children do not show a hung test")
    require(process_identity(process, path) == identity, "test identity changed during probe")
    evidence = snapshot(process, identity)
    require(process_identity(process, path) == identity, "test identity changed during capture")
    return {
        "identity": identity,
        "artifact": artifact,
        "probe": {"before": before, "after": after, "sample_seconds": elapsed},
        "snapshot": evidence,
    }


def deliver(binary, proved, operation):
    path, _ = listed_binary(binary)
    identity = proved["identity"]
    process = PROC / str(identity["pid"])
    # pidfd pins the kernel process across numeric PID reuse, including
    # between the last /proc identity read and the signal system call.
    with_pid = os.pidfd_open(identity["pid"])
    try:
        require(process_identity(process, path) == identity, "authorized test identity changed")
        after = sample(process)
        accepted = proved["sample"]
        # JSON stores a tuple as an array and task IDs as keys.
        accepted["process"] = tuple(accepted["process"])
        for group in ("threads", "children"):
            accepted[group] = {int(k): tuple(v) for k, v in accepted[group].items()}
        require(is_hung(accepted, after, SAMPLE), "authorized test has moved since evidence capture")
        if operation == "terminate":
            signum, wait_ms = signal.SIGTERM, 30_000
        else:
            signum, wait_ms = signal.SIGKILL, 5000
        signal.pidfd_send_signal(with_pid, signum)
        print(f"{signum.name} delivered to the recorded test process", file=sys.stderr, flush=True)
        poller = select.poll()
        poller.register(with_pid, select.POLLIN)
        return {"process_exit_observed": bool(poller.poll(wait_ms))}
    finally:
        os.close(with_pid)


def main():
    operation, packet, job, job_uid, pod_uid, binary, *extra = sys.argv[1:]
    for key, value in [
        ("GATE_RUN_JOB_ID", packet), ("NATIVE_JOB_NAME", job),
        ("NATIVE_JOB_UID", job_uid), ("POD_UID", pod_uid),
    ]:
        require(value and os.environ.get(key) == value, f"runner {key} does not match")
    if operation == "probe" and not extra:
        result = probe(binary)
    elif operation in ("terminate", "finish") and len(extra) == 1:
        result = deliver(binary, json.loads(extra[0]), operation)
    else:
        raise ValueError("unsupported test probe operation")
    body = json.dumps(result, separators=(",", ":")).encode()
    require(len(body) <= MAX_BYTES, "evidence exceeds the capture bound")
    sys.stdout.buffer.write(body + b"\n")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, IndexError, KeyError) as exc:
        print(f"gate test probe: {exc}", file=sys.stderr)
        sys.exit(1)
