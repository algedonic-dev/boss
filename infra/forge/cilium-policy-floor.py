"""Hold back a policy this cluster's Cilium would read as something else.

WHY (backlog 5674bad2, review of car 017fed40). `enableDefaultDeny: false`
is what makes a deny-one-port policy safe on a pod whose other ingress
nobody lists. An agent older than the field does not read it, and then the
same object puts the pod it selects into default deny. On the boss pod that
is the jobs API and every LAN door, and no image rollback removes a
CiliumNetworkPolicy. Cilium is installed outside the tree
(infra/cluster/manifests/README.md), so a comment naming a version is a
belief. The converge asks the cluster before it applies.

WHAT IS HELD IS THE DOCUMENT, NOT THE CONVERGE. Stopping the run would stop
every later train on a fact about the CNI, including the train that
repairs it. So a depending document is taken out of the staged apply
directory, the rest of the tree is applied and rolled, and the runner ends
the run failed at its last stage, naming what it held. Nothing is deleted:
a policy already live stays as it was.

UNREAD IS HELD TOO. A read that failed, an agent with no version in its
image tag, or a DaemonSet that owns no pod is not a version.

With no depending document staged there is no read, so a tree without one
cannot be held up by this file. Exit 0 in every judged state; any other
exit leaves the directory unjudged and the caller applies nothing.
"""
import argparse
import importlib.util
import json
from pathlib import Path
import re
import shlex
import subprocess

# THE ONE FLOOR. `enableDefaultDeny` is documented from Cilium 1.16
# (docs.cilium.io v1.16 security/policy/intro, "Endpoint default policy";
# the v1.15 page does not name it). Read 2026-11-30.
FLOOR = (1, 16, 0)
FIELD = 'enableDefaultDeny'
GROUP = 'cilium.io/'


def claim_documents():
    """standalone-pvc.py's scanner, the one the rest of the apply reads by."""
    spec = importlib.util.spec_from_file_location(
        'claim_documents', Path(__file__).with_name('standalone-pvc.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def uncommented(body):
    return '\n'.join(line for line in body.splitlines() if not line.lstrip().startswith('#'))


def depends(body):
    """Both words outside a comment, whatever the kind is spelled as (a
    List, a flow mapping, a quoted key): every Cilium policy names its API
    group, and a wrong guess here only holds back below the floor."""
    text = uncommented(body)
    return FIELD in text and GROUP in text


def identity(row):
    """Kind/namespace/name, the key check-manifests-applied.sh reads by; or
    the file, when the text does not say it plainly. An unnamed policy is
    held all the same and excused from nothing."""
    block = re.search(r'^metadata:[ \t]*\n((?:[ \t].*\n|[ \t]*\n)+)', row['body'] + '\n', re.M)
    found = dict(re.findall(r'^  (name|namespace):[ \t]*["\']?([A-Za-z0-9.-]+)',
                            block[1] if block else '', re.M))
    if len(row['kinds']) != 1 or 'name' not in found:
        return 'unnamed document at %s line %d' % (row['path'].name, row['start'] + 1)
    return '/'.join((row['kinds'][0].removeprefix('kind: '), found.get('namespace', ''), found['name']))


def version(image):
    match = re.search(r':v?(\d+)\.(\d+)\.(\d+)(-[0-9A-Za-z.-]+)?(?:@sha256:[0-9a-f]{64})?$', image)
    if not match:
        raise ValueError('the agent image names no version: ' + image)
    # A pre-release of X.Y.Z sorts below X.Y.Z.
    return (int(match[1]), int(match[2]), int(match[3]), 0 if match[4] else 1)


def agent_image(spec):
    images = [c['image'] for c in spec['containers'] if c['name'] == 'cilium-agent']
    if len(images) != 1:
        raise ValueError('not exactly one cilium-agent container')
    return images[0]


def agents(kubectl):
    """Every agent's image: the DaemonSet's template, which the next node
    to boot runs, and each pod it owns, which is what runs now. Mid-roll
    the two differ, and the oldest is the one that would misread."""
    def read(*what):
        done = subprocess.run(shlex.split(kubectl) + ['get', *what, '-n', 'kube-system', '-o', 'json',
                              '--request-timeout=20s'], capture_output=True, text=True, timeout=120)
        if done.returncode != 0:
            raise ValueError('kubectl get %s exited %d: %s'
                             % (' '.join(what), done.returncode, ' '.join(done.stderr.split())[-300:]))
        return json.loads(done.stdout)
    owner = read('daemonset', 'cilium')
    uid = owner['metadata']['uid']
    if owner['kind'] != 'DaemonSet' or owner['metadata']['name'] != 'cilium' or not uid:
        raise ValueError('kube-system/cilium is not the DaemonSet read')
    pods = [pod for pod in read('pods')['items']
            if any(ref.get('kind') == 'DaemonSet' and ref.get('uid') == uid
                   for ref in pod['metadata'].get('ownerReferences', []))]
    if not pods:
        raise ValueError('DaemonSet kube-system/cilium owns no pod')
    return ([('DaemonSet template', agent_image(owner['spec']['template']['spec']))]
            + [('pod ' + pod['metadata']['name'], agent_image(pod['spec'])) for pod in pods])


def judge(kubectl):
    """(state, what the cluster runs, why) for a directory with a depending document."""
    floor = '.'.join(map(str, FLOOR))
    try:
        found = agents(kubectl)
        where, image = min(found, key=lambda agent: version(agent[1]))
        lowest = version(image)
    except (ValueError, KeyError, TypeError, AttributeError, OSError, subprocess.SubprocessError) as error:
        said = '%s: %s' % (type(error).__name__, error)
        return 'held', 'unread', ('the Cilium version could not be read (%s) and the floor is %s'
                                  % (' '.join(said.split())[:400], floor))
    tag = image.split('@')[0].rsplit(':', 1)[1]
    if lowest < FLOOR + (1,):
        return 'held', tag, '%s runs Cilium %s, below the floor %s' % (where, tag, floor)
    return 'met', tag, 'the oldest of %d agent images is Cilium %s, at or above the floor %s' % (len(found), tag, floor)


def hold(module, directory, rows):
    """Rewrite each file without its held documents, byte for byte otherwise."""
    for path in sorted({row['path'] for row in rows if depends(row['body'])}):
        kept = [row for row in rows if row['path'] == path and not depends(row['body'])]
        if any(uncommented(row['body']).strip() for row in kept):
            module.write_documents(path, kept)
        else:
            path.unlink()
    left = [row['path'].name for row in module.documents(directory) if depends(row['body'])]
    if left:
        raise SystemExit('cilium-policy-floor: a held document is still staged in ' + ', '.join(left))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory')
    parser.add_argument('--kubectl', required=True)
    parser.add_argument('--receipt', required=True)
    args = parser.parse_args()
    module = claim_documents()
    rows = module.documents(args.directory)
    policies = [identity(row) for row in rows if depends(row['body'])]
    state, running, why = 'none', None, 'no staged policy depends on ' + FIELD
    if policies:
        state, running, why = judge(args.kubectl)
    if state == 'held':
        hold(module, args.directory, rows)
    Path(args.receipt).write_text(json.dumps({
        'state': state, 'field': FIELD, 'floor': '.'.join(map(str, FLOOR)), 'cilium': running,
        'why': why, 'policies': policies}) + '\n')
    print('cilium-policy-floor: %s %s: %s' % (state, ', '.join(policies) or '-', why))


if __name__ == '__main__':
    main()
