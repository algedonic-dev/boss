import contextlib
import ctypes
import importlib.util
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock


def load_probe():
    path = Path(__file__).with_name("hang_probe.py")
    spec = importlib.util.spec_from_file_location("test_hang_probe", path)
    probe = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(probe)
    return probe


# A body still at work when the test first finds it, for two seconds or more.
STILL_WORKING = "end=$((SECONDS + 3)); while ((SECONDS < end)); do :; done; "
SLEEP = 'read -r _ < "{scratch}/never"'
WORKING_CHILD = "{python} -c 'while True: pass' &\n"


class TestHangProbe(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # A process that outlives its parent becomes a child of this one,
        # so it can be found, ended and reaped here (backlog 9d7b23a9).
        pr_set_child_subreaper = 36
        if ctypes.CDLL(None).prctl(pr_set_child_subreaper, 1, 0, 0, 0) != 0:
            raise OSError("this process cannot adopt what its tests leave behind")

    def tearDown(self):
        # Running, stopped or dead: whatever a test left is a child by now.
        with self.assertRaises(ChildProcessError, msg="the test left a process behind"):
            os.waitpid(-1, os.WNOHANG)

    def sample(self, *, age=1800, state="S", threads=None, children=None):
        return {
            "age_seconds": age,
            "process": (837, 31, 2, state),
            "threads": threads if threads is not None else {
                19: (837, 22, 1, "S"),
                24: (841, 9, 1, "D"),
            },
            "children": children or {},
        }

    def test_only_an_old_unchanged_sleeping_thread_set_can_pass(self):
        probe = load_probe()
        sample = self.sample()
        self.assertTrue(probe.is_hung(sample, sample, 120))
        self.assertFalse(probe.is_hung(self.sample(age=1799), sample, 120))
        self.assertFalse(probe.is_hung(sample, sample, 119.99))
        self.assertFalse(probe.is_hung(sample, self.sample(state="R"), 120))
        for threads in [
            {},
            {19: (837, 22, 1, "S")},
            {19: (837, 22, 1, "S"), 24: (842, 9, 1, "D")},
            {19: (837, 22, 1, "S"), 24: (841, 10, 1, "D")},
            {19: (837, 22, 1, "S"), 24: (841, 9, 1, "R")},
        ]:
            with self.subTest(threads=threads):
                self.assertFalse(probe.is_hung(sample, self.sample(threads=threads), 120))

    def test_a_test_whose_child_works_is_not_hung(self):
        probe = load_probe()

        def judged(before, after):
            return probe.is_hung(
                self.sample(children=before), self.sample(children=after), 120
            )

        asleep = {31: (900, 5, 1, "S")}
        self.assertTrue(judged(asleep, asleep))
        ended = {31: (900, 5, 1, "Z")}
        self.assertTrue(judged(ended, ended))
        for after in [
            {},
            {31: (900, 6, 1, "S")},
            {31: (900, 5, 1, "R")},
            {31: (901, 5, 1, "S")},
            {31: (900, 5, 1, "S"), 32: (950, 0, 0, "S")},
        ]:
            with self.subTest(after=after):
                self.assertFalse(judged(asleep, after))

    def test_a_program_started_by_a_child_is_measured_too(self):
        probe = load_probe()
        with tempfile.TemporaryDirectory() as proc:
            # 10 is the test, 20 its child and 30 the child's own; 40 is
            # somebody else's, and "self" is no process id.
            for pid, parent in [(10, 1), (20, 10), (30, 20), (40, 1)]:
                task = Path(proc) / str(pid)
                task.mkdir()
                rest = " ".join(str(pid + i) for i in range(5, 23))
                (task / "stat").write_text(f"{pid} (x) S {parent} {rest}")
            (Path(proc) / "self").mkdir()
            probe.PROC = Path(proc)
            self.assertEqual(probe.descendants(10).keys(), {20, 30})
            self.assertEqual(probe.descendants(30), {})

    def test_a_probe_for_another_pod_job_or_packet_reads_nothing(self):
        probe = load_probe()
        own = {
            "GATE_RUN_JOB_ID": "packet", "NATIVE_JOB_NAME": "job",
            "NATIVE_JOB_UID": "job-uid", "POD_UID": "pod-uid",
        }
        argv = ["-", "probe", "packet", "job", "job-uid", "pod-uid", "test"]
        for key in own:
            with (
                self.subTest(key=key),
                mock.patch.dict(probe.os.environ, {**own, key: "another"}),
                mock.patch.object(probe.sys, "argv", argv),
                mock.patch.object(probe, "probe") as read,
            ):
                with self.assertRaisesRegex(ValueError, f"runner {key} does not match"):
                    probe.main()
                read.assert_not_called()

    def test_stat_uses_the_last_parenthesis_before_numbered_fields(self):
        probe = load_probe()
        text = "24 (worker ) suffix) S 19 " + " ".join(str(i) for i in range(5, 23))
        self.assertEqual(probe.stat_fields(text), (19, 22, 14, 15, "S"))

    def test_a_reused_pid_does_not_reach_signal_delivery(self):
        probe = load_probe()
        identity = {"pid": 42, "start": 7}
        with (
            mock.patch.object(probe, "listed_binary", return_value=("/synthetic/test", {})),
            mock.patch.object(probe.os, "pidfd_open", return_value=123),
            mock.patch.object(probe.os, "close") as close,
            mock.patch.object(probe, "process_identity", return_value={"pid": 42, "start": 8}),
            mock.patch.object(probe.signal, "pidfd_send_signal") as send,
        ):
            with self.assertRaisesRegex(ValueError, "authorized test identity changed"):
                probe.deliver("test", {"identity": identity}, "terminate")
            send.assert_not_called()
            close.assert_called_once_with(123)

    def test_progress_after_terminate_prevents_escalation(self):
        probe = load_probe()
        identity = {"pid": 42, "start": 7}
        accepted = self.sample()
        moving = self.sample(threads={19: (837, 23, 1, "S"), 24: (841, 9, 1, "D")})
        with (
            mock.patch.object(probe, "listed_binary", return_value=("/synthetic/test", {})),
            mock.patch.object(probe.os, "pidfd_open", return_value=123),
            mock.patch.object(probe.os, "close"),
            mock.patch.object(probe, "process_identity", return_value=identity),
            mock.patch.object(probe, "sample", return_value=moving),
            mock.patch.object(probe.signal, "pidfd_send_signal") as send,
        ):
            with self.assertRaisesRegex(ValueError, "test has moved"):
                probe.deliver("test", {"identity": identity, "sample": accepted}, "finish")
            send.assert_not_called()

    @contextlib.contextmanager
    def under_the_wide_runner(self, body, redirect=""):
        # infra/cargo-test-wide.sh itself starts the "test": a copy of
        # bash that runs `body`. Only the two durations are shortened.
        root = next(p for p in Path(__file__).resolve().parents if (p / "infra").is_dir())
        with tempfile.TemporaryDirectory() as scratch:
            scratch = Path(scratch).resolve()
            binary = scratch / "debug/deps/smoke-0123456789abcdef"
            binary.parent.mkdir(parents=True)
            shutil.copy(shutil.which("bash"), binary)
            (scratch / "cargo-test-wide").mkdir()
            os.mkfifo(scratch / "never")
            (scratch / "env").write_text(
                f'if [ "$BASH" = "{binary}" ]; then {redirect}\n'
                f'{body.format(scratch=scratch, python=sys.executable)}\nfi\n'
            )
            artifact = {
                "reason": "compiler-artifact",
                "profile": {"test": True},
                "package_id": f"path+file://{scratch}/smoke#1.0.0",
                "target": {"kind": ["test"], "name": "smoke", "src_path": f"{scratch}/s.rs"},
                "executable": str(binary),
                "manifest_path": f"{scratch}/Cargo.toml",
            }
            (scratch / "cargo-test-wide/listing.json").write_text(json.dumps(artifact) + "\n")
            probe = load_probe()
            probe.TARGET, probe.STATE = scratch, scratch / "cargo-test-wide"
            probe.SAMPLE = 0.5
            runner = subprocess.Popen(
                ["bash", "infra/cargo-test-wide.sh", "run", str(probe.STATE), "cargo", "test"],
                cwd=root,
                env={**os.environ, "BASH_ENV": str(scratch / "env")},
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                start_new_session=True,
            )
            try:
                # Kept, never read again: the body may be forking by now.
                process = self.until(
                    lambda: self.found(probe, binary), "the test never started"
                )
                yield probe, binary, process, runner
            finally:
                runner.stdout.close()
                self.end_group(runner.pid)
                runner.wait(timeout=30)

    def end_group(self, group):
        # Everything the runner started is in its group, also a process
        # whose parent has ended, and a group is killed as one: no fork
        # escapes. While a child of ours is in it the number is not reused.
        with contextlib.suppress(ChildProcessError):
            while True:
                os.waitid(os.P_PGID, group, os.WEXITED | os.WNOHANG | os.WNOWAIT)
                os.killpg(group, signal.SIGKILL)
                self.until(
                    lambda: os.waitpid(-group, os.WNOHANG)[0], "a killed process never ended"
                )

    def until(self, ready, why):
        deadline = time.monotonic() + 30
        while not (answer := ready()):
            self.assertLess(time.monotonic(), deadline, why)
            time.sleep(0.05)
        return answer

    def off_the_cpu(self, probe, pid, state):
        # A process shows its new state while it still runs towards it, and
        # its CPU time can move until it has left the run queue. The kernel
        # names where it waits only after that.
        task = probe.PROC / str(pid)
        self.until(
            lambda: probe.measure(task)[4] == state
            and (task / "wchan").read_text() not in ("", "0"),
            f"process {pid} never came to rest in state {state}",
        )

    def stop(self, probe, process, worker):
        # The only way a test here stops a child. A signalled process can
        # still be running (backlog ab2eb628, gate 16138250), and its stop
        # wakes the waiting test, which uses the CPU before it sleeps again.
        os.kill(worker, signal.SIGSTOP)
        self.off_the_cpu(probe, worker, "T")
        self.off_the_cpu(probe, process.name, "S")

    def working_child(self, probe, process):
        (worker,) = self.until(
            lambda: [
                pid for pid, counters in probe.descendants(int(process.name)).items()
                if counters[1] >= 20
            ],
            "the child never worked",
        )
        return worker

    def found(self, probe, binary):
        try:
            return probe.selected_process(binary)
        except ValueError:
            return None

    def test_a_sleeping_binary_under_the_real_wide_runner_is_measured_then_ended(self):
        for body in (SLEEP, STILL_WORKING + SLEEP):
            with self.subTest(body=body), self.under_the_wide_runner(body) as (
                probe, binary, process, runner,
            ):
                with self.assertRaisesRegex(ValueError, "less than 30 minutes"):
                    probe.probe(binary.name)
                probe.MIN_AGE = 0
                self.off_the_cpu(probe, process.name, "S")
                measured = probe.probe(binary.name)
                self.assertEqual(measured["identity"]["log"], f"{probe.STATE}/logs/1.log")
                # As the CLI hands it back: through JSON.
                proved = json.loads(json.dumps(
                    {"identity": measured["identity"], "sample": measured["probe"]["after"]}
                ))
                self.assertEqual(
                    probe.deliver(binary.name, proved, "terminate"),
                    {"process_exit_observed": True},
                )
                said = runner.stdout.read()
                runner.wait(timeout=30)
                self.assertNotEqual(runner.returncode, 0)
                self.assertIn(
                    "error: test failed, to rerun pass `-p smoke --test smoke` "
                    "(exit status: 143, signal: 15, SIGTERM)",
                    said,
                )

    def test_a_test_waiting_on_a_working_child_is_refused_until_the_child_sleeps(self):
        # The review of car f7aaa381 (run b780d236, F1): the test sleeps at
        # zero CPU for the whole sample while its child uses a full core.
        self.refused_until_the_child_sleeps(WORKING_CHILD + "wait")

    def test_a_test_that_works_on_after_starting_its_child_is_waited_for(self):
        self.refused_until_the_child_sleeps(WORKING_CHILD + STILL_WORKING + "wait")

    def test_a_stop_that_takes_effect_late_is_waited_for(self):
        # Certain here, 4 in 2429 on an idle pod: the first read after the
        # signal finds the child still running, and only then does it stop.
        kill, load, asked = os.kill, load_probe, []

        def ask(pid, signum):
            if signum == signal.SIGSTOP:
                asked.append(pid)
            else:
                kill(pid, signum)

        def stopping_after_the_next_read():
            probe = load()
            measure = probe.measure

            def read(task):
                fields = measure(task)
                if asked == [int(task.name)]:
                    kill(asked.pop(), signal.SIGSTOP)
                return fields

            probe.measure = read
            return probe

        with (
            mock.patch.object(os, "kill", ask),
            mock.patch.dict(globals(), load_probe=stopping_after_the_next_read),
        ):
            self.refused_until_the_child_sleeps(WORKING_CHILD + "wait")

    def refused_until_the_child_sleeps(self, body):
        with self.under_the_wide_runner(body) as (probe, binary, process, _):
            probe.MIN_AGE = 0
            worker = self.working_child(probe, process)
            with self.assertRaisesRegex(ValueError, "do not show a hung test"):
                probe.probe(binary.name)
            # Proved asleep, then its child works again: no signal is sent.
            self.stop(probe, process, worker)
            measured = probe.probe(binary.name)
            self.assertEqual(list(measured["snapshot"]["children"]), [str(worker)])
            proved = json.dumps(
                {"identity": measured["identity"], "sample": measured["probe"]["after"]}
            )
            os.kill(worker, signal.SIGCONT)
            self.until(
                lambda: probe.descendants(int(process.name))[worker][1]
                > measured["probe"]["after"]["children"][worker][1],
                "the child never worked again",
            )
            with self.assertRaisesRegex(ValueError, "test has moved"):
                probe.deliver(binary.name, json.loads(proved), "terminate")
            self.stop(probe, process, worker)
            measured = probe.probe(binary.name)
            proved = json.loads(json.dumps(
                {"identity": measured["identity"], "sample": measured["probe"]["after"]}
            ))
            self.assertEqual(
                probe.deliver(binary.name, proved, "terminate"), {"process_exit_observed": True}
            )

    def test_a_test_that_fails_part_way_leaves_no_process(self):
        # Its child is stopped and has outlived it, so no walk down from
        # the runner reaches the child (backlog 9d7b23a9).
        with (
            self.assertRaisesRegex(ValueError, "part way"),
            self.under_the_wide_runner(WORKING_CHILD + "wait") as (probe, binary, process, _),
        ):
            worker = self.working_child(probe, process)
            self.stop(probe, process, worker)
            os.kill(int(process.name), signal.SIGKILL)
            self.until(lambda: not self.found(probe, binary), "the test never ended")
            raise ValueError("part way")
        self.assertFalse((probe.PROC / str(worker)).exists(), "the child was left behind")

    def test_the_same_binary_outside_the_wide_runner_is_refused(self):
        with self.under_the_wide_runner(SLEEP) as (
            probe, binary, process, _,
        ):
            os.kill(int(process.name), signal.SIGKILL)
            self.until(lambda: not self.found(probe, binary), "the test never ended")
            loose = subprocess.Popen(
                [str(binary), "-c", "read -r _"], stdin=subprocess.PIPE, env={}
            )
            try:
                self.until(lambda: self.found(probe, binary), "the loose test never started")
                probe.MIN_AGE = 0
                with self.assertRaisesRegex(ValueError, "does not belong to the wide test runner"):
                    probe.probe(binary.name)
            finally:
                loose.kill()
                loose.stdin.close()
                loose.wait(timeout=30)

    def test_a_child_forked_after_the_waiting_read_leaves_the_test_it_found(self):
        # Until it execs, a forked child's /proc/<pid>/exe names the test's
        # own binary. This one never execs, and is forked the moment the
        # helper's waiting read has its answer (backlog 04312b6a, gate
        # 3c84d3d9): a second read there finds two processes.
        read = []

        def forking_after_the_first_read():
            probe = load()
            select = probe.selected_process

            def selected(path):
                process = select(path)
                probe.selected_process = select
                read.append(process)
                (probe.TARGET / "never").write_text("fork\n")
                self.until(
                    lambda: probe.descendants(int(process.name)), "the child never started"
                )
                return process

            probe.selected_process = selected
            return probe

        load = load_probe
        with (
            mock.patch.dict(globals(), load_probe=forking_after_the_first_read),
            self.under_the_wide_runner(
                'exec 3<>"{scratch}/never"; read -r _ <&3; (read -r _ <&3) & wait'
            ) as (probe, binary, process, _),
        ):
            self.assertEqual([process], read)
            # The probe itself still refuses to choose between the two.
            with self.assertRaisesRegex(ValueError, "exactly one live test process"):
                probe.probe(binary.name)

    def test_a_test_whose_output_goes_elsewhere_is_refused(self):
        with self.under_the_wide_runner(SLEEP, redirect="exec 2>/dev/null") as (
            probe, binary, process, _,
        ):
            probe.MIN_AGE = 0
            self.until(
                lambda: os.readlink(process / "fd/2") == "/dev/null", "stderr never moved"
            )
            with self.assertRaisesRegex(ValueError, "per-binary log"):
                probe.probe(binary.name)


if __name__ == "__main__":
    unittest.main()
