"""The allowlist consumes protected packet data, never asserted actor ids."""
import contextlib
import copy
import importlib.util
import http.server
import io
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time
import types
import unittest
import unittest.mock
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

    def reader(self, script, *, deadline=20, read=5, before_retry=()):
        """Drive http_reader at a server that answers `script` in order.

        An entry is a status, "hang" (longer than one read's bound),
        "drop" (the connection closes with no reply) or (200, body).
        Returns the answer or the Refusal, the tally, the requests served
        and the seconds it took.
        """
        self.module.DEADLINE_SECONDS, self.module.READ_SECONDS = deadline, read
        self.module.PAUSE_SECONDS = 0.1
        script, served, done = list(script), [], threading.Event()

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                served.append(self.path)
                answer = script.pop(0) if len(script) > 1 else script[0]
                if answer == "hang":
                    done.wait(read + 5)
                    return
                if answer == "drop":
                    return
                status, body = answer if isinstance(answer, tuple) else (answer, b'{"held": true}')
                self.send_response(status)
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *args):
                pass

        with http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            server.handle_error = lambda *args: None
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            started = time.monotonic()
            try:
                fetch, tally = self.module.http_reader(
                    f"http://127.0.0.1:{server.server_port}",
                    json.dumps({"id": "fixture-netboot", "role": "audit-readonly"}), "", before_retry)
                try:
                    answer = fetch("/api/workflows/join-a-node")
                except self.module.Refusal as error:
                    answer = error
                took = time.monotonic() - started
            finally:
                done.set()
                server.shutdown()
                thread.join()
        return answer, tally, served, took

    def test_a_transient_failure_is_read_again_inside_the_deadline(self):
        # 79c1ca1b: one read that met a rolling system of record failed
        # the forge's whole converge, seven times in ten days.
        for fault in (502, 503, 504, "hang", "drop"):
            with self.subTest(fault=fault):
                answer, tally, served, _ = self.reader([fault, 200], read=1)
                self.assertEqual(answer, {"held": True})
                self.assertEqual(len(served), 2)
                self.assertIn("2 read(s), 1 of them read again after", str(tally))
                self.assertIn("/api/workflows/join-a-node", str(tally))

    def test_retry_diagnostics_bound_both_packet_outcomes(self):
        def reply(status, body):
            return subprocess.CompletedProcess(
                ["curl"], 0, body + b"\n" + str(status).encode(), b"")

        self.module.PAUSE_SECONDS = 0
        first = reply(503, ("é" * 512 + "first-body-tail").encode())
        for recovered in (True, False):
            with self.subTest(recovered=recovered):
                if recovered:
                    later = [reply(200, json.dumps(self.control).encode()),
                             reply(200, b'{"total": 0, "data": []}')]
                else:
                    later = [reply(500, ("界" * 512 + "last-body-tail").encode())]
                out, err = io.StringIO(), io.StringIO()
                argv = ["netboot-allow.py", "--base", "http://fixture.invalid",
                        "--reader", json.dumps({"id": "fixture-netboot", "role": "audit-readonly"})]
                with unittest.mock.patch.object(sys, "argv", argv), \
                        unittest.mock.patch.object(subprocess, "run", side_effect=[first, *later]), \
                        contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                    status = self.module.main()

                diagnostic = err.getvalue()
                self.assertEqual(status, 0 if recovered else 1)
                self.assertEqual(out.getvalue(), "\n" if recovered else "")
                self.assertIn("/api/workflows/join-a-node: HTTP 503", diagnostic)
                self.assertNotIn("first-body-tail", diagnostic)
                self.assertEqual(diagnostic.count("[truncated]"), 1 if recovered else 2)
                if recovered:
                    self.assertIn("netboot: allowlist read in 3 read(s), 1 of them read again", diagnostic)
                    self.assertLessEqual(len(diagnostic.encode()), 480)
                else:
                    self.assertIn("netboot: allowlist DOWN — /api/workflows/join-a-node: HTTP 500", diagnostic)
                    self.assertIn("answering nobody", diagnostic)
                    self.assertNotIn("last-body-tail", diagnostic)
                    self.assertLessEqual(len(diagnostic.encode()), 900)

    def test_a_real_refusal_is_never_read_again(self):
        for fault in (301, 400, 401, 403, 404, 409, 429, 500, (200, b"not json")):
            with self.subTest(fault=fault):
                answer, _, served, _ = self.reader([fault, 200])
                self.assertIsInstance(answer, self.module.Refusal)
                self.assertEqual(len(served), 1, "a refusal is an answer")

    def test_a_dark_source_is_refused_when_the_deadline_ends(self):
        for fault in (503, "hang"):
            with self.subTest(fault=fault):
                answer, tally, served, took = self.reader([fault], deadline=2, read=1)
                self.assertIsInstance(answer, self.module.Refusal)
                self.assertIn("within the 2 second bound", str(answer))
                self.assertGreater(len(served), 1)
                self.assertLess(took, 4, "the deadline bounds the retries too")

    def on_a_clock(self, reads, *, overrun=0.0):
        """Run main() on a clock only the script moves, so no load decides.

        Each entry of `reads` is (seconds the read takes, status, body); a
        pause sleeps `overrun` seconds longer than it was asked to.
        Returns the exit status, stdout, stderr and the reads that ran.
        """
        now, ran, reads = [0.0], [], list(reads)

        def sleep(seconds):
            now[0] += seconds + overrun

        def run(argv, **_):
            took, status, body = reads.pop(0)
            now[0] += took
            ran.append(argv[-1])
            return subprocess.CompletedProcess(argv, 0, body + b"\n" + str(status).encode(), b"")

        clock = types.SimpleNamespace(monotonic=lambda: now[0], sleep=sleep)
        out, err = io.StringIO(), io.StringIO()
        argv = ["netboot-allow.py", "--base", "http://fixture.invalid",
                "--reader", json.dumps({"id": "fixture-netboot", "role": "audit-readonly"})]
        with unittest.mock.patch.object(sys, "argv", argv), \
                unittest.mock.patch.object(self.module, "time", clock), \
                unittest.mock.patch.object(subprocess, "run", side_effect=run), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            status = self.module.main()
        return status, out.getvalue(), err.getvalue(), ran

    def test_a_pause_that_overruns_the_deadline_still_names_the_last_cause(self):
        # 905a4acb: a busy host slept past the deadline, and the refusal
        # said only that the time was up, not the 503 it was retrying.
        # 38 s is where the check still allows a pause; the overruns end
        # it exactly on the 40 s deadline, and past it.
        for overrun in (1, 5):
            with self.subTest(overrun=overrun):
                status, out, err, ran = self.on_a_clock(
                    [(38, 503, b"rolling"), (0, 200, json.dumps(self.control).encode())], overrun=overrun)
                self.assertEqual((status, out), (1, ""))
                self.assertIn("/api/workflows/join-a-node: HTTP 503: rolling; "
                              "no answer within the 40 second bound", err)
                self.assertIn("answering nobody", err)
                self.assertEqual(len(ran), 1, "no read starts after the deadline")

    def test_a_read_that_runs_long_is_still_bounded_and_blames_no_settled_cause(self):
        # The 503 was answered on the second try. What ended this refresh
        # is its own length, so the refusal does not blame the 503.
        status, out, err, ran = self.on_a_clock(
            [(1, 503, b"rolling"), (39, 200, json.dumps(self.control).encode()),
             (0, 200, b'{"total": 0, "data": []}')])
        self.assertEqual((status, out), (1, ""))
        self.assertIn("allowlist DOWN — the complete node-join read exceeded its 40 second bound", err)
        self.assertIn("answering nobody", err)
        self.assertEqual(len(ran), 2, "no read starts after the deadline")

    def test_the_listeners_stop_once_before_the_first_retry(self):
        with tempfile.TemporaryDirectory(prefix="netboot-pause-test-") as scratch:
            log = Path(scratch) / "pause.log"
            pause = ["sh", "-c", 'echo paused >> "$0"', str(log)]
            answer, _, served, _ = self.reader([200], before_retry=pause)
            self.assertEqual(answer, {"held": True})
            self.assertFalse(log.exists(), "a first read that answers pauses nothing")
            answer, _, served, _ = self.reader([503, 503, 200], before_retry=pause)
            self.assertEqual(answer, {"held": True})
            self.assertEqual(len(served), 3)
            self.assertEqual(log.read_text(), "paused\n")
            # Listeners that will not stop still answer the older list:
            # refuse now, so the empty list lands as early as it ever did.
            answer, _, served, _ = self.reader([503, 200], before_retry=["false"])
            self.assertIsInstance(answer, self.module.Refusal)
            self.assertEqual(len(served), 1)

    def test_a_source_that_refuses_connections_prints_no_mac_and_fails(self):
        with socket.socket() as held:
            held.bind(("127.0.0.1", 0))  # bound, never listening
            self.module.DEADLINE_SECONDS, self.module.PAUSE_SECONDS = 1, 0.1
            out, err = io.StringIO(), io.StringIO()
            argv = ["netboot-allow.py", "--base", f"http://127.0.0.1:{held.getsockname()[1]}",
                    "--reader", json.dumps({"id": "fixture-netboot", "role": "audit-readonly"})]
            with unittest.mock.patch.object(sys, "argv", argv), \
                    contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                status = self.module.main()
        self.assertEqual(status, 1)
        self.assertEqual(out.getvalue(), "")
        self.assertIn("allowlist DOWN", err.getvalue())
        self.assertRegex(err.getvalue(), r"[0-9]+ read\(s\), [0-9]+ of them read again after")

    def test_cli_presents_both_headers_and_reads_full_packets_after_the_list(self):
        result, requests = self.cli()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "02:aa:bb:cc:dd:01\n")
        self.assertEqual(len(requests), 3)
        self.assertIn("netboot: allowlist read in 3 read(s), 0 of them read again\n", result.stderr)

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
