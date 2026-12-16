"""Fixture-only tests for a read-only installed disk observation."""

import json
from pathlib import Path
import subprocess
import tempfile
import unittest


READER = Path(__file__).resolve().parents[1] / "install-disk-observation.py"
NODE = "192.0.2.14"
EXPECTED = "Samsung SSD 980 PRO 1TB"
OTHER = "Kingston SNV3S1000G"


def resource(kind, name, spec, node=NODE):
    return {"node": node, "metadata": {"id": name, "type": kind}, "spec": spec}


def system_disk(spec):
    return resource("SystemDisks.block.talos.dev", "system-disk", spec)


def disk(name, model, node=NODE):
    return resource("Disks.block.talos.dev", name, {"model": model}, node=node)


def stream(*objects):
    return "\n".join(json.dumps(value, indent=2) for value in objects)


SYSTEM = stream(system_disk({"diskID": "nvme0n1"}))
DISKS = stream(disk("nvme0n1", EXPECTED), disk("nvme1n1", OTHER))
# Talos reports loop devices without a model, as in talos_read_diskstats_sh.rs.
LOOP = resource(
    "Disks.block.talos.dev",
    "loop0",
    {"dev_path": "/dev/loop0", "size": 4096, "pretty_size": "4.1 kB",
     "readonly": True, "bus_path": "/virtual"},
)


class InstallDiskObservation(unittest.TestCase):
    def read(self, system=SYSTEM, disks=DISKS, model=EXPECTED):
        with tempfile.TemporaryDirectory() as scratch:
            system_path = Path(scratch) / "system.json"
            disks_path = Path(scratch) / "disks.json"
            system_path.write_text(system, encoding="utf-8")
            disks_path.write_text(disks, encoding="utf-8")
            return subprocess.run(
                ["python3", READER, NODE, model, system_path, disks_path],
                capture_output=True, text=True, check=False,
            )

    def assert_refused(self, result, reason):
        self.assertEqual(result.returncode, 78, result)
        self.assertIn(reason, result.stderr)
        self.assertEqual(result.stdout, "")

    def test_declaring_the_other_drive_refuses(self):
        self.assert_refused(
            self.read(model=OTHER),
            "REFUSED: declared model differs from the installed disk: Talos is installed on "
            f"nvme0n1 ('{EXPECTED}'), and the declared model is on nvme1n1\n",
        )

    def test_a_declared_model_no_disk_carries_refuses(self):
        self.assert_refused(
            self.read(model="Absent Model"), "and the declared model is on no other disk\n"
        )

    def test_a_refusal_prints_no_unbounded_model(self):
        # An observed model is any text Talos answered, unlike a disk id.
        for model in ("line\nbreak", "\x1b[2J", "x" * 300, "quote' $(id)"):
            with self.subTest(model=model):
                result = self.read(disks=stream(disk("nvme0n1", model), disk("nvme1n1", OTHER)))
                self.assert_refused(result, "nvme0n1 (a model outside the declared-model form), and")
                self.assertNotIn(model, result.stderr)

    def test_a_refusal_names_at_most_eight_disks(self):
        rows = [disk(f"sd{letter}", EXPECTED) for letter in "abcdefghij"]
        result = self.read(disks=stream(disk("nvme0n1", OTHER), *rows))
        self.assert_refused(result, "is on sda, sdb, sdc, sdd, sde, sdf, sdg, sdh and 2 more\n")

    def test_unique_match(self):
        result = self.read(disks=DISKS + "\n" + stream(LOOP))
        self.assertEqual(result.returncode, 0, result)
        self.assertEqual(json.loads(result.stdout), {"disk_id": "nvme0n1", "model": EXPECTED})

    def test_installed_disk_without_model_refuses(self):
        system = stream(system_disk({"diskID": "loop0"}))
        result = self.read(system, DISKS + "\n" + stream(LOOP))
        self.assert_refused(result, "cannot establish a complete disk observation")

    def test_incomplete_and_ambiguous_observations_refuse(self):
        for system, disks in (
            ("", DISKS),
            (SYSTEM, ""),
            (SYSTEM, DISKS + "{"),
            (SYSTEM + "\n" + SYSTEM, DISKS),
            (SYSTEM, DISKS + "\n" + stream(disk("nvme0n1", EXPECTED))),
            (SYSTEM, DISKS + "\n" + stream(LOOP, LOOP)),
            (SYSTEM, DISKS + "\n" + stream({**LOOP, "node": "192.0.2.222"})),
            (SYSTEM, stream(disk("nvme1n1", OTHER))),
            (SYSTEM, stream(disk("nvme0n1", EXPECTED, node="192.0.2.222"))),
            (SYSTEM, stream(disk("nvme0n1", EXPECTED), disk("nvme1n1", None))),
            (stream(system_disk({"diskID": "nvme0n1", "disk_id": "nvme1n1"})), DISKS),
        ):
            with self.subTest(system=system, disks=disks):
                self.assert_refused(self.read(system, disks), "cannot establish a complete disk observation")

    def test_identical_model_on_two_drives_refuses(self):
        both = stream(disk("nvme0n1", EXPECTED), disk("nvme1n1", EXPECTED), LOOP)
        self.assert_refused(
            self.read(disks=both),
            "does not identify exactly one disk: Talos is installed on nvme0n1, "
            "and the declared model is also on nvme1n1\n",
        )


if __name__ == "__main__":
    unittest.main()
