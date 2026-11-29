"""The allowlist consumes protected packet data, never asserted actor ids."""
import copy
import importlib.util
import http.server
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
import uuid

MODULE = Path(__file__).with_name("netboot-allow.py")


def load():
    spec = importlib.util.spec_from_file_location("netboot_allow", MODULE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def authorization():
    return {"spec_slug": "authorize-netboot", "status": "completed", "assignee_id": "agent-operator",
            "sign_offs_required": ["platform-admin"],
            "fields": [{"name": "hardware_addr", "writer": "signer"}],
            "metadata": {"authority_role": "platform-admin", "decision": "approved", "hardware_addr": "02-AA-BB-CC-DD-01"}}


def job(index=1):
    return {"id": str(uuid.UUID(int=index)), "kind": "join-a-node", "status": "open",
            "steps": [authorization(), {"spec_slug": "apply", "status": "pending"},
                      {"spec_slug": "measure", "status": "ready"}]}


class NetbootAllow(unittest.TestCase):
    def test_rejection_or_missing_decision_never_authorizes_network_boot(self):
        for decision in (None, "rejected", "changes-requested"):
            packet = job()
            packet["steps"][0]["metadata"]["decision"] = decision
            self.assertEqual(self.collect([packet]), [])

    def test_a_completed_authorization_precedes_any_measurement(self):
        control = {"kind": "join-a-node", "status": "active", "steps": [
            {"title": "authorize-netboot", "audience": {"role": "platform-admin"},
             "sign_offs_required": ["platform-admin"],
             "fields": [{"name": "hardware_addr", "writer": "signer"}]}]}
        packet = job()
        packet["steps"][0]["spec_slug"] = "authorize-netboot"
        packet["steps"][0]["status"] = "completed"
        self.assertEqual(self.collect([packet], control=control), ["02:aa:bb:cc:dd:01"])
        packet["steps"][0]["status"] = "active"
        self.assertEqual(self.collect([packet], control=control), [])

    def setUp(self):
        self.module = load()
        self.control = {"kind": "join-a-node", "status": "active", "steps": [
            {"title": "authorize-netboot", "audience": {"role": "platform-admin"},
             "sign_offs_required": ["platform-admin"],
             "fields": [{"name": "hardware_addr", "writer": "signer"}]}]}

    def collect(self, jobs, *, control=None, pages=None):
        mapping = {"/api/workflows/join-a-node": self.control if control is None else control}
        if pages is None:
            pages = [{"total": len(jobs), "data": [{"id": j["id"]} for j in jobs]}]
        offset = 0
        for page in pages:
            mapping[f"/api/jobs?kind=join-a-node&status=open&limit=100&offset={offset}"] = page
            offset += len(page["data"])
        mapping.update({f'/api/jobs/{j["id"]}': j for j in jobs})
        return self.module.collect(lambda path: copy.deepcopy(mapping[path]))

    def test_completed_authorizations_normalize_and_deduplicate(self):
        one, two = job(), job(2)
        two["steps"][0]["status"] = "completed"
        self.assertEqual(self.collect([one, two]), ["02:aa:bb:cc:dd:01"])

    def test_closed_ready_and_apply_started_or_done_answer_nobody(self):
        for stage in ("closed", "ready", "apply-active", "apply-completed", "apply-skipped"):
            with self.subTest(stage=stage):
                value = job()
                if stage == "closed":
                    value["status"] = "closed"
                elif stage == "ready":
                    value["steps"][0]["status"] = "ready"
                else:
                    value["steps"][1]["status"] = stage.removeprefix("apply-")
                self.assertEqual(self.collect([value]), [])

    def test_a_role_named_holder_does_not_authorize_unprotected_metadata(self):
        value = job()
        value["steps"][0]["fields"][0].pop("writer")
        value["steps"][0]["assignee_id"] = "emp-operator"
        value["steps"][0]["completed_by"] = "emp-operator"
        self.assertEqual(self.collect([value]), [])

    def test_other_signoff_roles_cannot_authorize_the_mac(self):
        value = job()
        value["steps"][0]["sign_offs_required"].append("sales")
        self.assertEqual(self.collect([value]), [])

    def test_malformed_and_glob_values_are_refused_singly(self):
        good = job()
        for mac in ("*", "02:aa:bb:cc:dd:01\nboot", "not-a-mac", None):
            with self.subTest(mac=mac):
                bad = job(2)
                bad["steps"][0]["metadata"]["hardware_addr"] = mac
                self.assertEqual(self.collect([bad, good]), ["02:aa:bb:cc:dd:01"])

    def test_pages_are_followed_until_the_declared_total_is_held(self):
        one, two = job(), job(2)
        two["steps"][0]["metadata"]["hardware_addr"] = "02:aa:bb:cc:dd:02"
        pages = [{"total": 2, "data": [{"id": one["id"]}]},
                 {"total": 2, "data": [{"id": two["id"]}]}]
        self.assertEqual(self.collect([one, two], pages=pages),
                         ["02:aa:bb:cc:dd:01", "02:aa:bb:cc:dd:02"])

    def test_cut_or_duplicate_pages_are_not_an_empty_list(self):
        one = job()
        for tail in ([], [{"id": one["id"]}]):
            pages = [{"total": 2, "data": [{"id": one["id"]}]}, {"total": 2, "data": tail}]
            with self.subTest(tail=tail), self.assertRaises(self.module.Refusal):
                self.collect([one], pages=pages)

    def test_missing_or_unprotected_workflow_control_refuses_even_an_empty_list(self):
        for control in ({}, {"kind": "join-a-node", "status": "active", "steps": []}):
            with self.subTest(control=control), self.assertRaises(self.module.Refusal):
                self.collect([], control=control)

    def cli(self, *, denied=False, proxy_url=None):
        packet = job()
        paths = {"/api/workflows/join-a-node": self.control,
                 "/api/jobs?kind=join-a-node&status=open&limit=100&offset=0":
                     {"total": 1, "data": [{"id": packet["id"]}]},
                 f'/api/jobs/{packet["id"]}': packet}
        requests = []
        reader = json.dumps({"id": "fixture-netboot", "role": "audit-readonly"})

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                requests.append((self.path, dict(self.headers)))
                okay = (not denied and self.headers.get("x-boss-user") == reader
                        and self.headers.get("x-boss-machine-token") == "fixture-not-a-credential")
                self.send_response(200 if okay else 403)
                self.end_headers()
                self.wfile.write(json.dumps(paths.get(self.path, {})).encode())

            def log_message(self, *args):
                pass

        with tempfile.TemporaryDirectory(prefix="netboot-read-test-") as scratch:
            header = Path(scratch) / "machine.header"
            header.write_text("x-boss-machine-token: fixture-not-a-credential\n")
            with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
                thread = threading.Thread(target=server.serve_forever, daemon=True)
                thread.start()
                try:
                    env = None if proxy_url is None else dict(os.environ,
                        http_proxy=proxy_url, https_proxy=proxy_url, all_proxy=proxy_url,
                        HTTP_PROXY=proxy_url, HTTPS_PROXY=proxy_url, ALL_PROXY=proxy_url,
                        no_proxy="", NO_PROXY="")
                    result = subprocess.run([sys.executable, "-I", str(MODULE),
                        "--base", f"http://127.0.0.1:{server.server_port}",
                        "--reader", reader, "--machine-header", "@" + str(header)],
                        text=True, capture_output=True, timeout=10, env=env)
                finally:
                    server.shutdown()
                    thread.join()
        return result, requests

    def test_cli_presents_both_headers_and_reads_full_packets_after_the_list(self):
        result, requests = self.cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "02:aa:bb:cc:dd:01\n")
        self.assertEqual(len(requests), 3)

    def test_cli_keeps_a_403_as_a_refusal_and_never_prints_partial_macs(self):
        result, requests = self.cli(denied=True)
        self.assertEqual(result.returncode, 1)
        self.assertEqual(result.stdout, "")
        self.assertIn("403", result.stderr)
        self.assertEqual(len(requests), 1)

    def test_the_machine_header_is_never_presented_to_an_environment_proxy(self):
        proxy_requests = []

        class Proxy(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                proxy_requests.append(dict(self.headers))
                self.send_response(502)
                self.end_headers()

            def log_message(self, *args):
                pass

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Proxy) as proxy:
            thread = threading.Thread(target=proxy.serve_forever, daemon=True)
            thread.start()
            try:
                result, requests = self.cli(proxy_url=f"http://127.0.0.1:{proxy.server_port}")
            finally:
                proxy.shutdown()
                thread.join()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "02:aa:bb:cc:dd:01\n")
        self.assertEqual(len(requests), 3)
        self.assertEqual(proxy_requests, [], "even a fixture machine header must bypass the proxy")


if __name__ == "__main__":
    unittest.main()
