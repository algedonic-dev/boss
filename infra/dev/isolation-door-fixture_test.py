"""Synthetic published-generation surrogate, not live session attestation."""
import http.server
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import tempfile
import threading
import unittest
from unittest import mock

SOURCE = Path(__file__).resolve().parents[2]
ARTIFACTS = Path(tempfile.mkdtemp(prefix='boss-isolation-door-artifacts-'))
print('Synthetic door artifact directory:', ARTIFACTS, flush=True)

# The door's first act is the dev-isolation hop: when its selector names
# a published generation, a copy outside that generation execs the
# PUBLISHED door, which ignores the copy's sor-url and token and signs
# with the live machine token. On the dev pod the selector resolves, so
# on 2026-11-21 every call below reached the live jobs API, and the RED
# control read that API's 400 as its own refusal (backlog 01c3bdcc). A
# gate and a worker have no selector, so neither can show it.
CONTROL = re.compile(r'^dev_control=(/\S+)$', re.MULTILINE)
SELECTOR_READ = '/usr/bin/readlink -- "$dev_control/enabled"'
HAND_OVER = 'exec "$dev_control/boss-api" "$@"'


class HopNotExcluded(RuntimeError):
    """The door copy could be handed to the published door: nothing ran."""


def control_root(door):
    """The controller root the door itself names, read off the copy that
    runs: never a second spelling here, and never a caller's choice."""
    text = door.read_text()
    if (text.count('dev_control=') != 1 or text.count(SELECTOR_READ) != 1
            or text.count(HAND_OVER) != 1 or text.count('exec "$dev_control') != 1):
        raise HopNotExcluded('the hop of ' + str(door) + ' is not the one this fixture can read')
    named = CONTROL.findall(text)
    if len(named) != 1:
        raise HopNotExcluded(str(door) + ' names no literal controller root')
    return Path(named[0])


def refuse_unless_the_hop_is_excluded(door):
    selector = control_root(door) / 'enabled'
    try:
        os.lstat(selector)
    except FileNotFoundError:
        return
    except OSError as error:
        # Unreadable is not absent.
        raise HopNotExcluded('cannot show ' + str(selector) + ' is absent: ' + str(error)) from error
    raise HopNotExcluded(str(selector) + ' exists: a door run here may be the published one, '
                         'on the live jobs API. Run this fixture in a worker or a gate.')


def run_door(argv, env):
    """The one way this fixture starts a door: judged before every call."""
    refuse_unless_the_hop_is_excluded(Path(argv[1]))
    return subprocess.run(argv, env=env, capture_output=True, timeout=10)


class DoorFixtureTests(unittest.TestCase):
    def assert_door_refused(self, result, words):
        # The door's OWN refusal: its exit code, its words, and no answer
        # from any listener. A bare nonzero is also what an HTTP 400 gives.
        stderr = result.stderr.decode()
        self.assertEqual(result.returncode, 2, stderr)
        self.assertIn(words, stderr)
        self.assertNotIn('HTTP:', stderr)

    def test_trusted_door_attribution_and_worker_denial(self):
        with tempfile.TemporaryDirectory(prefix='boss-door-fake-') as directory:
            generation = Path(directory)
            token = secrets.token_hex(24)
            records = []
            class Receiver(http.server.BaseHTTPRequestHandler):
                def do_POST(self):
                    actor = json.loads(self.headers.get('X-Boss-User', '{}')).get('id')
                    authenticated = self.headers.get('x-boss-machine-token') == token
                    records.append({'actor': actor, 'method': self.command, 'authenticated': authenticated,
                                    'accepted': authenticated and actor == 'agent-codex', 'path': self.path})
                    self.send_response(200 if records[-1]['accepted'] else 401)
                    self.end_headers()
                    self.wfile.write(b'fixture response\n')
                def log_message(self, *_):
                    pass
            server = http.server.HTTPServer(('127.0.0.1', 0), Receiver)
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                for relative in ('infra/dev/boss-api', 'infra/dev/door-freshness.sh',
                                 'infra/lib/secret-header.sh', 'infra/lib/curl-through-a-roll.sh',
                                 'infra/forge/probe-bin/sor-routes.sh'):
                    target = generation / relative
                    target.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(SOURCE / relative, target)
                data = generation / 'infra/dev'
                mount = generation / 'synthetic-token'
                mount.mkdir()
                (mount / 'current').write_text(token)
                url = 'http://127.0.0.1:' + str(server.server_port)
                (data / 'machine-token-dir').write_text(str(mount))
                for name in ('sor-url', 'sor-read-url'):
                    (data / name).write_text(url)
                (generation / 'infra/forge/sor-ports.env').write_text('jobs=' + str(server.server_port))
                (data / 'sor-read-ports.env').write_text('')
                spec = importlib.util.spec_from_file_location('trusted_control_tools', SOURCE / 'infra/dev/control-tools.py')
                control = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(control)
                def invoke(args, actor):
                    inherited = {'BOSS_SOR_WAIT_SECONDS': '0'}
                    if actor is not None:
                        inherited['BOSS_ACTOR'] = actor
                    argv, env = control.tool_plan(generation, 'boss-api', args, inherited)
                    # Surrogate HOME prevents reading a real session actor file.
                    env['HOME'] = str(generation / 'empty-home')
                    result = run_door(argv, env)
                    index = len(list(ARTIFACTS.glob('call-*.exit')))
                    stem = ARTIFACTS / ('call-' + str(index))
                    stem.with_suffix('.stdout').write_bytes(result.stdout)
                    stem.with_suffix('.stderr').write_bytes(result.stderr)
                    stem.with_suffix('.exit').write_text(str(result.returncode) + '\n')
                    return result
                # RED control: an incomplete generated protocol closure refuses
                # before the receiver sees any request. Restore only fixture copy.
                roll = generation / 'infra/lib/curl-through-a-roll.sh'
                reviewed_roll = roll.read_bytes()
                roll.unlink()
                incomplete = invoke(['POST', '/api/jobs'], 'agent-codex')
                self.assert_door_refused(incomplete, str(roll.name) + ' is missing')
                self.assertEqual(records, [])
                roll.write_bytes(reviewed_roll)
                positive = invoke(['POST', '/api/jobs'], 'agent-codex')
                self.assertEqual(positive.returncode, 0, positive.stderr.decode())
                self.assertEqual(records[-1]['actor'], 'agent-codex')
                self.assertTrue(records[-1]['accepted'])
                count = len(records)
                for args, actor, words in (
                        (['POST', '/api/jobs'], None, 'refusing to sign POST /api/jobs'),
                        (['TRACE', '/api/jobs'], 'agent-codex', 'usage: boss-api'),
                        (['POST', '@evil.invalid/x'], 'agent-codex', "the path must start with '/'")):
                    self.assert_door_refused(invoke(args, actor), words)
                    self.assertEqual(len(records), count)
                # Worker copy has only fake receiver config and no token slot.
                (mount / 'current').unlink()
                denied = invoke(['POST', '/api/jobs'], 'invented-worker')
                self.assertNotEqual(denied.returncode, 0)
                self.assertEqual(len(records), count + 1)
                self.assertFalse(records[-1]['authenticated'])
                self.assertFalse(records[-1]['accepted'])
                # Dot segments are accepted and curl normalizes them: observed,
                # rather than asserting a stronger restriction than this door.
                dot = invoke(['POST', '/api/../api/jobs'], 'invented-worker')
                self.assertNotEqual(dot.returncode, 0)
                self.assertEqual(records[-1]['path'], '/api/jobs')
                (ARTIFACTS / 'receiver.json').write_text(json.dumps(records, indent=2))
            finally:
                server.shutdown()
                server.server_close()
                thread.join()


class HopGuardTests(unittest.TestCase):
    """The guard, against a controller under a temporary root. The real
    selector is never written, and no door started here can reach it."""

    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix='boss-door-hop-')
        self.addCleanup(scratch.cleanup)
        self.scratch = Path(scratch.name)
        self.root = self.scratch / 'dev-control'
        self.called = self.scratch / 'published-door-called'
        # A source tree equal to the repository's but for the one line
        # naming the controller root.
        self.source = self.scratch / 'source'
        shutil.copytree(SOURCE / 'infra/dev', self.source / 'infra/dev', symlinks=True)
        for name in ('infra/lib', 'infra/forge'):
            (self.source / name).symlink_to(SOURCE / name)
        self.door = self.source / 'infra/dev/boss-api'
        text = self.door.read_text()
        real = str(control_root(self.door))
        self.door.write_text(text.replace('dev_control=' + real, 'dev_control=' + str(self.root)))
        self.assertNotIn(real, self.door.read_text())
        self.assertEqual(control_root(self.door), self.root)

    def enable(self):
        generation = self.root / 'generations' / ('0' * 40)
        generation.mkdir(parents=True)
        (self.root / 'enabled').symlink_to(generation)
        published = self.root / 'boss-api'
        published.write_text('#!/bin/sh\nprintf called > "' + str(self.called) + '"\n')
        published.chmod(0o755)
        return generation

    def call(self):
        # TRACE: a door that did NOT hop refuses the method as usage,
        # before it reads an address or a token.
        return ['/bin/bash', str(self.door), 'TRACE', '/api/jobs'], {
            'PATH': '/usr/bin:/bin', 'HOME': str(self.scratch / 'empty-home')}

    def test_the_simulated_selector_really_hands_the_door_over(self):
        # Control: unguarded, this shape is the defect itself.
        self.enable()
        argv, env = self.call()
        subprocess.run(argv, env=env, capture_output=True, timeout=10, check=True)
        self.assertTrue(self.called.exists())

    def test_the_fixture_refuses_before_its_first_call(self):
        # The whole fixture, not the guard alone: the case that posted to
        # the live jobs API must end in the refusal with no door started.
        self.enable()
        result = unittest.TestResult()
        with mock.patch.dict(globals(), SOURCE=self.source), \
                mock.patch.object(subprocess, 'run', wraps=subprocess.run) as started:
            DoorFixtureTests('test_trusted_door_attribution_and_worker_denial').run(result)
        self.assertEqual(started.call_count, 0)
        self.assertFalse(self.called.exists())
        self.assertEqual((result.testsRun, len(result.failures), len(result.errors)), (1, 0, 1))
        self.assertIn('HopNotExcluded: ' + str(self.root / 'enabled') + ' exists', result.errors[0][1])

    def refused(self, words):
        argv, env = self.call()
        with mock.patch.object(subprocess, 'run') as started, \
                self.assertRaisesRegex(HopNotExcluded, words):
            run_door(argv, env)
        self.assertEqual(started.call_count, 0)
        self.assertFalse(self.called.exists())

    def test_a_dangling_selector_refuses(self):
        # The door reads the link's text, never whether its target exists.
        self.enable().rmdir()
        self.refused(' exists: ')

    def test_a_selector_that_is_not_a_link_refuses(self):
        self.root.mkdir()
        (self.root / 'enabled').write_text('')
        self.refused(' exists: ')

    def test_a_selector_that_cannot_be_read_refuses(self):
        for error in (PermissionError(13, 'denied'), OSError(5, 'input/output error')):
            with mock.patch.object(os, 'lstat', side_effect=error):
                self.refused('cannot show ')

    def test_a_door_whose_hop_cannot_be_read_refuses(self):
        text = self.door.read_text()
        for changed in (text.replace('dev_control=', 'other_control='),
                        text + 'dev_control=/elsewhere\n',
                        text.replace('dev_control=/', 'dev_control=$ELSEWHERE/'),
                        text.replace(SELECTOR_READ, '/usr/bin/readlink -- "$dev_control/current"'),
                        text.replace(HAND_OVER, 'exec "$dev_control/other" "$@"'),
                        text + HAND_OVER + '\n'):
            self.assertNotEqual(changed, text)
            self.door.write_text(changed)
            self.refused('is not the one this fixture can read|names no literal controller root')

    def test_an_absent_selector_lets_the_copy_itself_answer(self):
        argv, env = self.call()
        result = run_door(argv, env)
        self.assertEqual(result.returncode, 2)
        self.assertIn(b'usage: boss-api', result.stderr)
        self.assertFalse(self.called.exists())

    def test_a_listeners_answer_is_not_the_doors_refusal(self):
        # The bytes of the 2026-11-21 false pass, and a refusal for
        # another reason than the one the RED control planted.
        case = DoorFixtureTests('test_trusted_door_attribution_and_worker_denial')
        for code, stderr in ((1, b'HTTP:400\n'), (2, b'usage: boss-api\n'),
                             (2, b'curl-through-a-roll.sh is missing\nHTTP:400\n')):
            with self.assertRaises(AssertionError):
                case.assert_door_refused(subprocess.CompletedProcess([], code, b'', stderr),
                                         'curl-through-a-roll.sh is missing')


if __name__ == '__main__':
    unittest.main()
