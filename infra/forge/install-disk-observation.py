"""Check saved Talos systemdisk and disk observations without contacting a node."""

import argparse
import json
from pathlib import Path
import re
import sys


MAX_OBSERVATION_BYTES = 1024 * 1024
DISK_ID = re.compile(r"[a-z0-9][a-z0-9._-]{0,62}")
MODEL = re.compile(r"[A-Za-z0-9](?:[A-Za-z0-9 _.-]{0,253}[A-Za-z0-9])?")
JSON_SPACE = re.compile(r"[ \t\n\r]*")
SYSTEM_KIND = "SystemDisks.block.talos.dev"
DISK_KIND = "Disks.block.talos.dev"
MAX_NAMED_DISKS = 8


def unique_json_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate field")
    return fields


def read_resources(path, address, kind):
    with path.open("rb") as source:
        data = source.read(MAX_OBSERVATION_BYTES + 1)
    if len(data) > MAX_OBSERVATION_BYTES:
        raise ValueError("oversized observation")
    text = data.decode("utf-8")
    decoder = json.JSONDecoder(object_pairs_hook=unique_json_fields)
    resources = {}
    position = 0
    while (position := JSON_SPACE.match(text, position).end()) < len(text):
        row, position = decoder.raw_decode(text, position)
        name = row["metadata"]["id"]
        if (
            row["node"] != address
            or row["metadata"]["type"] != kind
            or not isinstance(row["spec"], dict)
            or not DISK_ID.fullmatch(name)
            or name in resources
        ):
            raise ValueError("wrong or ambiguous resource")
        resources[name] = row["spec"]
    return resources


def named(disk_ids):
    if not disk_ids:
        return "no other disk"
    more = len(disk_ids) - MAX_NAMED_DISKS
    return ", ".join(disk_ids[:MAX_NAMED_DISKS]) + (f" and {more} more" if more > 0 else "")


def observe(address, model, system_path, disks_path):
    system = read_resources(system_path, address, SYSTEM_KIND)
    if set(system) != {"system-disk"}:
        raise ValueError("missing or ambiguous system disk")
    recorded_system = system["system-disk"]
    ids = {recorded_system[key] for key in ("diskID", "disk_id") if key in recorded_system}
    if len(ids) != 1:
        raise ValueError("missing or conflicting system disk identity")
    disk_id = ids.pop()
    disks = read_resources(disks_path, address, DISK_KIND)
    if not isinstance(disk_id, str) or disk_id not in disks or "model" not in disks[disk_id]:
        raise ValueError("incomplete disk inventory")
    # Talos omits model on loop devices. An omitted model cannot match the selector.
    models = [spec["model"] for spec in disks.values() if "model" in spec]
    if any(not isinstance(value, str) or not value.strip() for value in models):
        raise ValueError("incomplete disk inventory")
    # A refusal names the disks it judged (review 27b038e4, F2). An id is
    # bounded by DISK_ID; an observed model is whatever Talos answered, so
    # it is printed only in the form a declared one takes.
    installed = disks[disk_id]["model"]
    others = sorted(name for name, spec in disks.items() if name != disk_id and spec.get("model") == model)
    if installed != model:
        shown = f"'{installed}'" if MODEL.fullmatch(installed) else "a model outside the declared-model form"
        raise RuntimeError(
            "declared model differs from the installed disk: Talos is installed on "
            f"{disk_id} ({shown}), and the declared model is on {named(others)}"
        )
    if others:
        raise RuntimeError(
            "declared model does not identify exactly one disk: Talos is installed on "
            f"{disk_id}, and the declared model is also on {named(others)}"
        )
    return {"disk_id": disk_id, "model": model}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("address")
    parser.add_argument("model")
    parser.add_argument("systemdisk", type=Path)
    parser.add_argument("disks", type=Path)
    args = parser.parse_args()
    if not MODEL.fullmatch(args.model):
        print("REFUSED: expected an exact declared install model", file=sys.stderr)
        return 78
    try:
        evidence = observe(args.address, args.model, args.systemdisk, args.disks)
    except (OSError, ValueError, KeyError, TypeError, RecursionError):
        print("REFUSED: cannot establish a complete disk observation", file=sys.stderr)
        return 78
    except RuntimeError as refusal:
        print(f"REFUSED: {refusal}", file=sys.stderr)
        return 78
    print(json.dumps(evidence))
    return 0


if __name__ == "__main__":
    sys.exit(main())
