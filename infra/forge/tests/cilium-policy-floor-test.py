#!/usr/bin/env python3
"""A policy this cluster's Cilium would misread never reaches an apply.

Every case runs the converge's own apply_instance, lifted from the runner,
against a kubectl that records what an apply of the staged directory holds
(backlog 5674bad2).
"""
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[3]
RUNNER = (ROOT / 'infra/forge/cluster-deploy-runner.sh').read_text()
FLOOR = ROOT / 'infra/forge/cilium-policy-floor.py'

SERVICE = '''# The fence, and why it names enableDefaultDeny (cilium.io/v2).
apiVersion: v1
kind: Service
metadata:
  name: boss-fence
  namespace: boss
spec:
  clusterIP: None
'''
# The shape of car 017fed40's boss-site-intake.yaml, which is on no train.
FENCE = '''# deny one port
apiVersion: cilium.io/v2
kind: CiliumNetworkPolicy
metadata:
  name: boss-fence
  namespace: boss
  labels:
    app.kubernetes.io/part-of: boss
spec:
  endpointSelector:
    matchLabels:
      app: boss
  enableDefaultDeny:
    ingress: false
    egress: false
  ingressDeny:
    - fromEntities: [world]
      toPorts:
        - ports:
            - {port: "4445", protocol: TCP}
'''
OTHER = '''apiVersion: v1
kind: ConfigMap
metadata: {name: other, namespace: boss}
data: {note: "enableDefaultDeny is a word here"}
'''
ADAPTER = '''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
root = Path(os.environ['FIXTURE']); a = sys.argv[1:]
with open(root / 'calls', 'a') as log: log.write(json.dumps(a) + '\\n')
if a[0] == 'apply':
    (root / 'applied.json').write_text(json.dumps(
        {p.name: p.read_text() for p in sorted((root / 'boss').glob('*.yaml'))}))
    sys.exit(0)
if a[0] == 'get' and a[1] in ('daemonset', 'pods'):
    reply = root / a[1]
    if not reply.exists():
        print('Error from server (Forbidden): cannot get', file=sys.stderr); sys.exit(1)
    print(reply.read_text()); sys.exit(0)
sys.exit(2)
'''


def image(tag):
    return 'quay.io/cilium/cilium:%s@sha256:%s' % (tag, 'a' * 64)


def spec(value, name='cilium-agent'):
    return {'containers': [{'name': name, 'image': value}]}


def pod(value, name='cilium-1', uid='ds-1', kind='DaemonSet'):
    return {'metadata': {'name': name, 'ownerReferences': [{'kind': kind, 'uid': uid}]}, 'spec': spec(value)}


def daemonset(value):
    return {'kind': 'DaemonSet', 'metadata': {'name': 'cilium', 'uid': 'ds-1'},
            'spec': {'template': {'spec': spec(value)}}}


class Floor(unittest.TestCase):
    def converge(self, files, template=image('v1.19.6'), pods=None, raw=None):
        """Run the runner's apply_instance; what it applied, recorded and exited with."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'boss').mkdir()
            for name, text in files.items():
                (root / 'boss' / name).write_text(text)
            rows = [pod(template)] if pods is None else pods
            replies = {'daemonset': json.dumps(daemonset(template)), 'pods': json.dumps({'items': rows})}
            for name, text in dict(replies, **(raw or {})).items():
                if text is not None:
                    (root / name).write_text(text)
            adapter = root / 'kubectl'
            adapter.write_text(ADAPTER)
            adapter.chmod(0o700)
            apply = re.search(r'^apply_instance\(\) \{\n.*?^\}', RUNNER, re.M | re.S).group()
            script = root / 'run.sh'
            script.write_text('set -euo pipefail\n. "$REPO/infra/run-summary.sh"\n'
                              'POLICIES_HELD=""\napply_namespaces() { :; }\n'
                              'standalone_pvc_preserve() { printf "[]" > "$3"; }\n' + apply
                              + '\napply_instance boss\nprintf "%s" "$POLICIES_HELD" > "$APPLY_DIR/held"\n')
            env = dict(os.environ, REPO=str(ROOT), APPLY_DIR=str(root), FIXTURE=str(root), K=str(adapter),
                       KM=str(adapter), KAPPLY=str(adapter), CONVERGE_STATE=str(root), HEAD_FULL='1' * 40,
                       LAST='none', BOSS_RUN_SUMMARY_FILE=str(root / 'summary.json'))
            done = subprocess.run(['bash', str(script)], env=env, capture_output=True, text=True, timeout=60)
            calls = [json.loads(line) for line in (root / 'calls').read_text().splitlines()] \
                if (root / 'calls').exists() else []
            applied = root / 'applied.json'
            summary = root / 'summary.json'
            return {'rc': done.returncode, 'err': done.stderr, 'calls': calls,
                    'applied': json.loads(applied.read_text()) if applied.exists() else None,
                    'held': (root / 'held').read_text() if (root / 'held').exists() else None,
                    'summary': json.loads(summary.read_text()) if summary.exists() else {}}

    def assert_held(self, ran, *words):
        """The policy is out, the rest of the directory is applied, and the packet says why."""
        self.assertEqual(ran['rc'], 0, ran['err'])
        self.assertEqual(ran['applied'], {'fence.yaml': SERVICE, 'other.yaml': OTHER})
        self.assertEqual(ran['held'], 'CiliumNetworkPolicy/boss/boss-fence')
        record = ran['summary']['policy_floor_boss']
        self.assertEqual((record['state'], record['floor']), ('held', '1.16.0'))
        for word in words + ('1.16.0',):
            self.assertIn(word, record['why'])
            self.assertIn(word, ran['summary']['anomalies'])
        self.assertIn('CiliumNetworkPolicy/boss/boss-fence', ran['summary']['anomalies'])

    FILES = {'fence.yaml': SERVICE + '---\n' + FENCE, 'other.yaml': OTHER}

    def test_the_live_version_applies_the_policy_byte_for_byte(self):
        for tag in ('v1.19.6', 'v1.16.0', '1.16.0', 'v1.20.0-rc.1', 'v2.0.0'):
            with self.subTest(tag=tag):
                ran = self.converge(self.FILES, image(tag))
                self.assertEqual(ran['rc'], 0, ran['err'])
                self.assertEqual(ran['applied'], self.FILES)
                self.assertEqual(ran['held'], '')
                record = ran['summary']['policy_floor_boss']
                self.assertEqual((record['state'], record['cilium']), ('met', tag))
                self.assertEqual(record['policies'], ['CiliumNetworkPolicy/boss/boss-fence'])

    def test_below_the_floor_only_the_policy_is_held_and_both_versions_are_named(self):
        for tag in ('v1.15.99', 'v1.9.0', 'v0.99.1', 'v1.16.0-rc.1'):
            with self.subTest(tag=tag):
                ran = self.converge(self.FILES, image(tag))
                self.assert_held(ran, tag)
                self.assertEqual(ran['summary']['policy_floor_boss']['cilium'], tag)

    def test_the_oldest_agent_decides(self):
        """Mid-roll either way: a pod left behind, or a template moved back."""
        new, old = image('v1.19.6'), image('v1.15.4')
        self.assert_held(self.converge(self.FILES, new, [pod(new), pod(old, 'cilium-old')]),
                         'v1.15.4', 'pod cilium-old')
        self.assert_held(self.converge(self.FILES, old, [pod(new)]), 'v1.15.4', 'DaemonSet template')

    def test_another_daemonsets_pods_say_nothing_about_this_one(self):
        ran = self.converge(self.FILES, pods=[pod(image('v1.19.6')),
                                              pod(image('v1.2.3'), 'cilium-envoy-1', uid='ds-2')])
        self.assertEqual(ran['applied'], self.FILES, ran['err'])

    def test_an_unread_version_is_held_not_assumed(self):
        good = image('v1.19.6')
        for name, case in {
            'the daemonset read is refused': {'raw': {'daemonset': None}},
            'the pod read is refused': {'raw': {'pods': None}},
            'an empty answer': {'raw': {'daemonset': ''}},
            'not JSON': {'raw': {'pods': '<html>'}},
            'a list where an object was asked for': {'raw': {'daemonset': '[]'}},
            'another object': {'raw': {'daemonset': json.dumps(dict(daemonset(good), kind='Deployment'))}},
            'a null image': {'raw': {'pods': json.dumps({'items': [pod(None)]})}},
            'no pod': {'pods': []},
            'only a pod of another DaemonSet': {'pods': [pod(good, uid='ds-2')]},
            'no agent container': {'raw': {'pods': json.dumps(
                {'items': [dict(pod(good), spec=spec(good, 'sidecar'))]})}},
            'a digest and no tag': {'template': 'quay.io/cilium/cilium@sha256:' + 'a' * 64},
            'a moving tag': {'template': 'quay.io/cilium/cilium:latest'},
            'a two-part tag': {'template': 'quay.io/cilium/cilium:v1.19'},
            'a tag that only starts like one': {'template': 'quay.io/cilium/cilium:v1.19.6x'},
            'no tag, and a port': {'template': '10.20.0.15:3000/cilium/cilium'},
        }.items():
            with self.subTest(name):
                ran = self.converge(self.FILES, **case)
                self.assert_held(ran, 'could not be read')
                self.assertEqual(ran['summary']['policy_floor_boss']['cilium'], 'unread')

    def test_a_tree_with_no_depending_policy_asks_the_cluster_nothing(self):
        plain = FENCE.replace('  enableDefaultDeny:\n    ingress: false\n    egress: false\n', '')
        files = {'fence.yaml': SERVICE + '---\n' + plain, 'other.yaml': OTHER}
        ran = self.converge(files, raw={'daemonset': None, 'pods': None})
        self.assertEqual(ran['rc'], 0, ran['err'])
        self.assertEqual(ran['applied'], files)
        self.assertEqual([call[0] for call in ran['calls']], ['apply'])
        self.assertEqual(ran['summary']['policy_floor_boss']['state'], 'none')

    def test_every_spelling_of_the_object_is_held(self):
        body = '"spec": {"endpointSelector": {}, "enableDefaultDeny": {"ingress": false}}'
        for name, text in {
            'cluster-wide': FENCE.replace('CiliumNetworkPolicy', 'CiliumClusterwideNetworkPolicy')
                                 .replace('  namespace: boss\n', ''),
            'quoted kind': FENCE.replace('kind: CiliumNetworkPolicy', 'kind: "CiliumNetworkPolicy"'),
            'quoted key': FENCE.replace('kind: Cilium', '"kind": Cilium'),
            'several rules': FENCE.replace('spec:\n', 'specs:\n- x: 1\n'),
            'a List': 'apiVersion: v1\nkind: List\nitems:\n- ' + FENCE.split('\n', 1)[1].replace('\n', '\n  '),
            'JSON': '{"apiVersion": "cilium.io/v2", "kind": "CiliumNetworkPolicy", ' + body + '}\n',
            'a flow document': '--- {apiVersion: cilium.io/v2, kind: CiliumNetworkPolicy, ' + body + '}\n',
            'a trailing comment': FENCE.replace('enableDefaultDeny:', 'enableDefaultDeny: # not a comment line'),
        }.items():
            with self.subTest(name):
                ran = self.converge({'fence.yaml': text, 'other.yaml': OTHER}, image('v1.15.4'))
                self.assertEqual(ran['rc'], 0, ran['err'])
                self.assertEqual(ran['applied'], {'other.yaml': OTHER})
                self.assertEqual(len(ran['summary']['policy_floor_boss']['policies']), 1)
                self.assertTrue(ran['held'])

    def test_a_judgement_that_did_not_finish_applies_nothing(self):
        ran = self.converge({'fence.yaml': FENCE, 'bad.yaml': 'kind: @unread\n'})
        self.assertNotEqual(ran['rc'], 0)
        self.assertIsNone(ran['applied'])
        self.assertEqual(ran['calls'], [])

    def test_a_held_policy_fails_the_run_last(self):
        """The block is the runner's end: after the publication stage, so a
        policy held back costs the train nothing else."""
        stage = RUNNER.index('STAGE="policy floor"')
        self.assertLess(RUNNER.rindex('agent_image_publication_stage "$REPO'), stage)
        self.assertNotIn('\nSTAGE=', RUNNER[stage:])
        block = RUNNER[RUNNER.rindex('\nif [ -n "$POLICIES_HELD" ]', 0, stage):]
        for held, rc in (('', 0), ('CiliumNetworkPolicy/boss/boss-fence', 1)):
            done = subprocess.run(['bash', '-c', 'set -euo pipefail\nPOLICIES_HELD="$1"' + block, 'run', held],
                                  capture_output=True, text=True, timeout=60)
            self.assertEqual(done.returncode, rc, done.stderr)
            self.assertEqual(held in done.stderr, True)

    def test_what_the_tree_declares_today_passes_at_the_live_version(self):
        """Every rendered instance, through the same scanner: nothing is
        held at v1.19.6, and what does depend is judged, not skipped."""
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory) / 'rendered'
            subprocess.run(['bash', str(ROOT / 'infra/cluster/render-instance.sh'), '--all', str(out)],
                           check=True, capture_output=True, timeout=60)
            adapter = Path(directory) / 'kubectl'
            (Path(directory) / 'daemonset').write_text(json.dumps(daemonset(image('v1.19.6'))))
            (Path(directory) / 'pods').write_text(json.dumps({'items': [pod(image('v1.19.6'))]}))
            adapter.write_text(ADAPTER)
            adapter.chmod(0o700)
            policies = 0
            for instance in sorted(path for path in out.iterdir() if path.is_dir()):
                before = {p.name: p.read_bytes() for p in instance.glob('*.yaml')}
                receipt = Path(directory) / 'receipt.json'
                subprocess.run(['python3', '-B', str(FLOOR), str(instance), '--kubectl', str(adapter),
                                '--receipt', str(receipt)], check=True, capture_output=True, timeout=60,
                               env=dict(os.environ, FIXTURE=directory))
                record = json.loads(receipt.read_text())
                self.assertIn(record['state'], ('none', 'met'), record)
                self.assertEqual({p.name: p.read_bytes() for p in instance.glob('*.yaml')}, before)
                policies += sum(len(re.findall(rb'^kind: Cilium', text, re.M)) for text in before.values())
            self.assertGreater(policies, 0, 'no Cilium policy read is not a passing pin')


if __name__ == '__main__':
    unittest.main()
