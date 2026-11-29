"""Compare recorded Cargo test executable identities for a proposed pin cohort.

Inputs are the gate's tree-wide catalog (package selector pin rows), Cargo
metadata --no-deps --format-version 1, one grouped --no-run JSON stream,
and one package-scoped --no-run JSON stream per package in the cohort.
Capture the grouped leg first, with the same clean head, toolchain, cwd,
and target directory as the ordinary legs. Use --locked --all-features
--no-fail-fast --no-run --message-format=json-render-diagnostics for both,
with their recorded package and target selectors, and retain the commands
and receipts. This reader checks the observed test targets and
Cargo's exact executable paths (which include the Cargo unit hashes). It
does not certify how the inputs were collected, compare executable bytes,
run any tests, predict timings, or choose a gate execution plan.
"""

import argparse
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import sys


MAX_CAPTURE_BYTES = 16 * 1024 * 1024
MAX_PACKAGES = 32
MAX_TARGETS = 256
NAME = re.compile(r"[A-Za-z0-9_-]+")
SELECTOR = re.compile(r"lib|(?:test|bin):[A-Za-z0-9_-]+")
LIB_KINDS = {"lib", "rlib", "dylib", "staticlib", "cdylib", "proc-macro"}


def read_bounded(path, limit):
    with Path(path).open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError(f"{path}: exceeds {limit} bytes")
    return data


def absolute(value):
    if not isinstance(value, str) or len(value) > 4096:
        raise ValueError("invalid path in Cargo output")
    path = PurePosixPath(value)
    if not path.is_absolute() or ".." in path.parts or str(path) != value:
        raise ValueError("Cargo path is not absolute and normalized")
    return path


def target_identity(target):
    kinds = target["kind"]
    name = target["name"]
    if not isinstance(name, str) or not NAME.fullmatch(name):
        raise ValueError("invalid Cargo target name")
    if not isinstance(kinds, list) or not kinds or not all(isinstance(k, str) for k in kinds):
        raise ValueError("invalid Cargo target kinds")
    return name, tuple(sorted(kinds)), absolute(target["src_path"])


def selector_for(identity):
    name, kinds, _ = identity
    if kinds in (("test",), ("bin",)):
        return f"{kinds[0]}:{name}"
    if set(kinds) <= LIB_KINDS:
        return "lib"
    return None


def cohort_targets(catalog, metadata, packages):
    selectors = {package: set() for package in packages}
    for line in catalog.decode().splitlines():
        package, selector, pin = line.split()
        if not NAME.fullmatch(package) or not SELECTOR.fullmatch(selector) or not NAME.fullmatch(pin):
            raise ValueError("malformed tree-wide pin catalog row")
        if package in selectors:
            selectors[package].add(selector)
    if any(not values for values in selectors.values()):
        raise ValueError("a selected package has no declared tree-wide pins")
    if sum(map(len, selectors.values())) > MAX_TARGETS:
        raise ValueError("too many pin targets")

    root = absolute(metadata["workspace_root"])
    members = set(metadata["workspace_members"])
    expected = {}
    for package, wanted in selectors.items():
        rows = [
            row for row in metadata["packages"]
            if row["name"] == package and row["id"] in members
        ]
        if len(rows) != 1:
            raise ValueError(f"{package}: workspace package identity missing or ambiguous")
        row = rows[0]
        for selector in wanted:
            matching = [
                identity for identity in map(target_identity, row["targets"])
                if selector_for(identity) == selector and identity[2].is_relative_to(root)
            ]
            if len(matching) != 1:
                raise ValueError(f"{package} {selector}: Cargo target identity missing or ambiguous")
            key = row["id"], matching[0]
            if key in expected:
                raise ValueError(f"{package} {selector}: duplicate Cargo target identity")
            expected[key] = package, selector
    return expected


def artifacts(path, expected, target_dir):
    capture = read_bounded(path, MAX_CAPTURE_BYTES)
    found = {}
    finished = False
    for line in capture.decode().splitlines():
        if finished:
            raise ValueError(f"{path}: message after build-finished")
        record = json.loads(line)
        reason = record["reason"]
        if reason == "build-finished":
            if record.get("success") is not True:
                raise ValueError(f"{path}: Cargo did not finish successfully")
            finished = True
        if reason != "compiler-artifact" or record["profile"].get("test") is not True:
            continue
        identity = record["package_id"], target_identity(record["target"])
        if identity not in expected:
            raise ValueError(f"{path}: unexpected Cargo test target {identity[1][0]}")
        label = expected[identity]
        if label in found:
            raise ValueError(f"{path}: duplicate test artifact for {' '.join(label)}")
        exe = absolute(record["executable"])
        if not exe.is_relative_to(target_dir) or exe == target_dir:
            raise ValueError(f"{path}: test executable outside the recorded target directory")
        fresh = record["fresh"]
        if type(fresh) is not bool:
            raise ValueError(f"{path}: missing boolean Cargo freshness")
        found[label] = str(exe), fresh
    if not finished:
        raise ValueError(f"{path}: Cargo did not finish successfully")
    missing = sorted(set(expected.values()) - found.keys())
    if missing:
        raise ValueError(f"{path}: missing test artifacts for {missing}")
    if len({exe for exe, _ in found.values()}) != len(found):
        raise ValueError(f"{path}: duplicate executable identity across test targets")
    return found, hashlib.sha256(capture).hexdigest()


def compare(catalog_path, metadata_path, grouped_path, controls):
    separate = {}
    for control in controls:
        package, equals, path = control.partition("=")
        if not equals or not NAME.fullmatch(package) or not path or package in separate:
            raise ValueError("expected distinct PACKAGE=JSONL controls")
        separate[package] = path
    if not 2 <= len(separate) <= MAX_PACKAGES:
        raise ValueError(f"a cohort requires 2–{MAX_PACKAGES} distinct packages")

    catalog = read_bounded(catalog_path, 256 * 1024)
    metadata_bytes = read_bounded(metadata_path, 1024 * 1024)
    metadata = json.loads(metadata_bytes)
    target_dir = absolute(metadata["target_directory"])
    expected = cohort_targets(catalog, metadata, separate)
    grouped, grouped_hash = artifacts(grouped_path, expected, target_dir)
    rows = []
    hashes = {}
    for package, path in sorted(separate.items()):
        package_targets = {identity: label for identity, label in expected.items() if label[0] == package}
        observed, hashes[package] = artifacts(path, package_targets, target_dir)
        for label, (exe, fresh) in sorted(observed.items()):
            first, _ = grouped[label]
            reason = "executable-changed" if first != exe else "reused" if fresh else "not-fresh"
            rows.append({
                "package": package, "selector": label[1], "grouped": first,
                "separate": exe, "fresh": fresh, "result": reason,
            })
    return {
        "state": "reused" if all(row["result"] == "reused" for row in rows) else "not-reused",
        "targets": rows,
        "catalog_sha256": hashlib.sha256(catalog).hexdigest(),
        "metadata_sha256": hashlib.sha256(metadata_bytes).hexdigest(),
        "grouped_sha256": grouped_hash,
        "separate_sha256": hashes,
    }


def main():
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("catalog")
    parser.add_argument("metadata")
    parser.add_argument("grouped")
    parser.add_argument("separate", nargs="+", metavar="PACKAGE=JSONL")
    args = parser.parse_args()
    try:
        report = compare(args.catalog, args.metadata, args.grouped, args.separate)
    except (OSError, ValueError, KeyError, TypeError, AttributeError, RecursionError) as err:
        print(json.dumps({"state": "unavailable", "reason": str(err)[:512]}))
        return 2
    print(json.dumps(report, sort_keys=True))
    return 0 if report["state"] == "reused" else 1


if __name__ == "__main__":
    sys.exit(main())
