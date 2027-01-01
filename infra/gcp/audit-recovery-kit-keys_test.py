#!/usr/bin/env python3
"""Exercise the same line audit on synthetic hub and forge inventories."""

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


AUDIT = Path(__file__).with_name("audit-deposit-keys.sh")
OBSERVE = Path(__file__).with_name("audit-recovery-kit-keys.sh")
SIGNED = {
    "authority_id": "fixture-signer",
    "role": "platform-admin",
    "assurance": "presence",
    "presence_nonce": "fixture-only",
    "shape_hash": "fixture-only",
}
HUB_OPTIONS = (
    'restrict,port-forwarding,permitopen="192.0.2.42:22",'
    'from="192.0.2.0/24",command="/bin/false"'
)
FORGE_OPTIONS = os.environ.get(
    "BOSS_TEST_FORGE_KEY_OPTIONS",
    'command="set -f; exec sudo -n /usr/local/libexec/boss/'
    'recovery-kit-read $SSH_ORIGINAL_COMMAND",restrict',
)


class RecoveryKeyAudit(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.directory = Path(work.name)
        self.keys = self.directory / "authorized_keys"
        self.registry = self.directory / "registry.json"
        self.key = self.public_key("kit")
        self.ordinary_key = self.public_key("login")
        self.id = "e33f4b71-f68a-4739-af70-1d28db7710be"
        self.hub = f"{HUB_OPTIONS} {self.key}"
        self.forge = f"{FORGE_OPTIONS} {self.key}"
        self.record()

    def public_key(self, name):
        path = self.directory / name
        subprocess.run(
            ["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(path)],
            check=True,
        )
        fields = path.with_suffix(".pub").read_text().split()
        return " ".join(fields[:2])

    def record(self, approval=SIGNED, *, status="open", retire="pending"):
        result = subprocess.run(
            ["ssh-keygen", "-l", "-E", "sha256", "-f", "-"],
            input=self.key + "\n", text=True, capture_output=True, check=True,
        )
        metadata = {
            "hub_authorized_keys_line": self.hub,
            "forge_authorized_keys_line": self.forge,
            "fingerprint": result.stdout.split()[1],
        }
        self.registry.write_text(json.dumps([{
            "id": self.id, "kind": "admit-a-tunnel-machine-key", "status": status,
            "steps": [
                {"spec_slug": "propose", "status": "completed",
                 "metadata": {"public_key": self.key}},
                {"spec_slug": "render", "status": "completed", "metadata": metadata},
                {"spec_slug": "enroll", "status": "completed",
                 "metadata": metadata | {"decision": "approved"},
                 "sign_offs": [approval]},
                {"spec_slug": "retire", "status": retire, "metadata": {}},
            ],
        }]))

    OTHER = "11111111-f68a-4739-af70-1d28db7710be"

    def another_record(self, status="open", *, propose="completed", steps=True, **typed):
        """File a second record beside the signed one. Nobody signed it."""
        records = json.loads(self.registry.read_text())
        slugs = ["propose", "render", "enroll", "retire"] if steps else []
        records.append({
            "id": self.OTHER, "kind": "admit-a-tunnel-machine-key", "status": status,
            "steps": [{"spec_slug": slug, "metadata": typed if slug == "propose" else {},
                       "status": propose if slug == "propose" else "pending"} for slug in slugs],
        })
        self.registry.write_text(json.dumps(records))

    def run_audit(self, host, *lines):
        self.keys.write_text("".join(line + "\n" for line in lines))
        result = subprocess.run(
            ["bash", str(AUDIT), "--recovery-kit", host, str(self.registry), "fixture-signer",
             "--authorized-keys-command", "none", str(self.keys)],
            text=True, capture_output=True, check=False,
        )
        self.assertNotIn(self.key, result.stdout)
        self.assertNotIn(self.ordinary_key, result.stdout)
        return result

    def test_forge_ignores_ordinary_login_but_flags_a_bare_admitted_twin(self):
        result = self.run_audit("forge", self.ordinary_key, self.forge, self.key)
        self.assertEqual(result.returncode, 1, result)
        self.assertEqual(result.stdout.count("RECOVERY-FINDING "), 1, result)
        self.assertIn("line 3", result.stdout)
        self.assertIn("SHA256:", result.stdout)
        self.assertIn("ordinary login lines ignored: 1", result.stdout)

    def test_only_this_hosts_signed_line_is_accepted(self):
        for host, line in [("hub", self.hub), ("forge", self.forge)]:
            result = self.run_audit(host, line)
            self.assertEqual(result.returncode, 0, result)
            self.assertIn(f"RECOVERY-PRESENT {self.id} ", result.stdout)
        result = self.run_audit("hub", self.forge)
        self.assertEqual(result.returncode, 1, result)

    def test_hub_file_is_in_scope_even_for_an_unknown_bare_key(self):
        result = self.run_audit("hub", self.ordinary_key)
        self.assertEqual(result.returncode, 1, result)
        self.assertIn("RECOVERY-FINDING ", result.stdout)

    def test_unsigned_voided_and_retired_records_cannot_authorize_a_line(self):
        # The very line a good record admits, so the record alone decides: a
        # bare key is refused whatever the record says.
        self.assertEqual(self.run_audit("forge", self.forge).returncode, 0)
        for why, approval, status, retire in [
            ("a session is no passkey", SIGNED | {"assurance": "session"}, "open", "pending"),
            ("another person signed", SIGNED | {"authority_id": "fixture-another-person"}, "open", "pending"),
            ("another role signed", SIGNED | {"role": "fixture-role"}, "open", "pending"),
            ("no presence proof", SIGNED | {"presence_nonce": None}, "open", "pending"),
            ("no signed shape", SIGNED | {"shape_hash": None}, "open", "pending"),
            ("voided", SIGNED | {"voided_at": "2026-12-08T00:00:00Z"}, "open", "pending"),
            ("voided by an event", SIGNED | {"voided_by_event": "fixture-event"}, "open", "pending"),
            ("the record is closed", SIGNED, "closed", "pending"),
            ("the key is retired", SIGNED, "open", "completed"),
        ]:
            with self.subTest(why):
                self.record(approval, status=status, retire=retire)
                result = self.run_audit("forge", self.forge)
                self.assertEqual(result.returncode, 1, result)
                self.assertIn("RECOVERY-FINDING ", result.stdout)
                self.assertNotIn("RECOVERY-PRESENT ", result.stdout)

    def test_a_record_nobody_signed_never_switches_the_audit_off(self):
        # Anyone may file one. Whatever it is, the bare twin is still found.
        for host, signed in [("forge", self.forge), ("hub", self.hub)]:
            for why, unread, record in [
                *((f"empty and {status}", 0, {"status": status, "propose": "pending"})
                  for status in ["draft", "open", "closed", "cancelled"]),
                ("no steps at all", 0, {"status": "draft", "steps": False}),
                *((f"no key sshd reads, {status}", 1,
                   {"status": status, "public_key": "ssh-ed25519 nonsense"})
                  for status in ["draft", "open", "closed", "cancelled"]),
                ("typed and not completed", 1, {"propose": "ready", "public_key": "todo"}),
                ("not even text", 1, {"public_key": {"key": 1}}),
                ("completed with no key", 1, {}),
                ("two lines", 1, {"public_key": f"{self.key}\n{self.ordinary_key}"}),
                ("too long", 1, {"public_key": "a" * 5000}),
            ]:
                with self.subTest(why, host=host):
                    self.record()
                    self.another_record(**record)
                    result = self.run_audit(host, signed, self.key)
                    self.assertEqual(result.returncode, 1, result)
                    self.assertEqual(result.stdout.count("RECOVERY-FINDING "), 1, result)
                    self.assertIn("line 2", result.stdout)
                    self.assertEqual(
                        result.stdout.count(f"RECOVERY-UNREAD {self.OTHER}\n"), unread, result)

    def test_a_key_named_by_any_record_is_known(self):
        # Its line would else pass on the forge as an ordinary login.
        for status in ["draft", "open", "closed", "cancelled"]:
            for typed in [self.ordinary_key, self.ordinary_key + "\n"]:
                with self.subTest(status, typed=typed):
                    self.record()
                    self.another_record(status, public_key=typed)
                    result = self.run_audit("forge", self.forge, self.ordinary_key)
                    self.assertEqual(result.returncode, 1, result)
                    self.assertIn("line 2", result.stdout)

    def test_a_signed_record_that_cannot_be_read_stops_the_audit(self):
        def signed(change):
            self.record()
            records = json.loads(self.registry.read_text())
            change({step["spec_slug"]: step["metadata"] for step in records[0]["steps"]})
            self.registry.write_text(json.dumps(records))

        for why, change in [
            ("its key", lambda of: of["propose"].update(public_key="ssh-ed25519 nonsense")),
            ("no key", lambda of: of["propose"].clear()),
            ("its line", lambda of: of["render"].update(hub_authorized_keys_line="another")),
        ]:
            with self.subTest(why):
                signed(change)
                result = self.run_audit("forge", self.forge, self.key)
                self.assertEqual(result.returncode, 2, result)
                self.assertEqual(result.stdout, "", result)

    def test_an_unknown_status_stops_the_audit(self):
        self.another_record("ope")
        self.assertEqual(self.run_audit("forge", self.forge).returncode, 2)

    def test_unreadable_inventory_carries_no_findings(self):
        self.registry.write_text('{"error":"denied"}')
        result = self.run_audit("forge", self.forge)
        self.assertEqual(result.returncode, 2, result)
        self.assertNotIn("RECOVERY-FINDING ", result.stdout)
        self.assertNotIn("RECOVERY-PRESENT ", result.stdout)

    def test_a_later_unreadable_file_clears_the_whole_observation(self):
        self.keys.write_text(self.key + "\n")
        directory_instead_of_file = self.directory / "unexpected-directory"
        directory_instead_of_file.mkdir()
        result = subprocess.run(
            ["bash", str(AUDIT), "--recovery-kit", "forge", str(self.registry), "fixture-signer",
             "--authorized-keys-command", "none", str(self.keys),
             str(directory_instead_of_file)],
            text=True, capture_output=True, check=False,
        )
        self.assertEqual(result.returncode, 2, result)
        self.assertEqual(result.stdout, "", result)

    def test_converge_evidence_distinguishes_a_staged_registry_from_an_empty_one(self):
        self.registry.write_text("[]")
        self.keys.write_text(self.ordinary_key + "\n")
        stub = self.directory / "bin"
        stub.mkdir()
        commands = {
            "curl": r"""#!/bin/bash
case "${@: -1}" in
    */api/workflows/admit-a-tunnel-machine-key)
        [ "$MODE" = active ] || exit 22
        printf '%s\n' '{"kind":"admit-a-tunnel-machine-key","status":"active","version":1}' ;;
    */api/jobs/39bae465-44cc-406f-b630-470bb1caca0a)
        printf '%s\n' '{"kind":"design-doc","id":"39bae465-44cc-406f-b630-470bb1caca0a","steps":[{"spec_slug":"review","status":"completed","completed_by":"fixture-signer","metadata":{"resolutions":[{"anchor":"Q3","decision":"yes"}]}}]}' ;;
    */api/jobs\?kind=admit-a-tunnel-machine-key\&*)
        jq -c '{total:length,data:.}' "$REGISTRY" ;;
    *) exit 22 ;;
esac
""",
            "getent": r"""#!/bin/bash
printf 'fixture:x:123:123::%s:/bin/false\n' "$FIXTURE"
""",
            "sshd": r"""#!/bin/bash
printf 'debug3: fixture\n' >&2
printf 'authorizedkeysfile %s\n' "$KEYS"
printf '%s\n' 'permituserenvironment no' 'authorizedkeyscommand none' 'permittunnel no'
""",
        }
        for name, body in commands.items():
            path = stub / name
            path.write_text(body)
            path.chmod(0o700)
        summary = self.directory / "summary.json"
        env = os.environ | {
            "PATH": str(stub) + ":" + os.environ["PATH"],
            "BOSS_RUN_SUMMARY_FILE": str(summary),
            "BOSS_JOBS_URL": "http://fixture.invalid",
            "BOSS_SOR_ENV": str(self.directory / "no-sor-file"),
            "BOSS_MACHINE_TOKEN_DIR": str(self.directory / "no-token"),
            "BOSS_DEPOSIT_AUDIT_SSHD": str(stub / "sshd"),
            "KEYS": str(self.keys),
            "FIXTURE": str(self.directory),
            "REGISTRY": str(self.registry),
        }
        for mode, exit_code, verdict in [("staged", 2, "unverified"), ("active", 0, "clean")]:
            with self.subTest(mode=mode):
                summary.unlink(missing_ok=True)
                result = subprocess.run(
                    ["bash", str(OBSERVE), "forge", "fixture"],
                    env=env | {"MODE": mode}, text=True, capture_output=True, check=False,
                )
                self.assertEqual(result.returncode, exit_code, result)
                fields = json.loads(summary.read_text())
                self.assertEqual(fields["recovery_key_verdict"], verdict)
                self.assertNotIn(self.ordinary_key, str(fields))
                if mode == "staged":
                    self.assertNotIn("recovery_key_output", fields)
                else:
                    self.assertIn("ordinary login lines ignored: 1", fields["recovery_key_evidence"])
        for records, exit_code, says in [
            ([], 0, f"RECOVERY-UNREAD {self.OTHER}"),
            ([{"id": f"{n:036}"} for n in range(32)], 2, "more than the 32 records"),
        ]:
            with self.subTest(says):
                self.registry.write_text(json.dumps(records))
                self.another_record(public_key="ssh-ed25519 nonsense")
                summary.unlink(missing_ok=True)
                result = subprocess.run(
                    ["bash", str(OBSERVE), "forge", "fixture"],
                    env=env | {"MODE": "active"}, text=True, capture_output=True, check=False,
                )
                self.assertEqual(result.returncode, exit_code, result)
                self.assertIn(says, json.loads(summary.read_text())["recovery_key_evidence"])
        with self.subTest("an answer with no document names no count"):
            self.registry.write_text("")
            result = subprocess.run(
                ["bash", str(OBSERVE), "forge", "fixture"],
                env=env | {"MODE": "active"}, text=True, capture_output=True, check=False,
            )
            self.assertEqual(result.returncode, 2, result)
            says = json.loads(summary.read_text())["recovery_key_evidence"]
            self.assertIn("could not be read whole", says)


if __name__ == "__main__":
    unittest.main()
