"""Public software evidence is qualified from retained native originals."""
import hashlib
import importlib.util
import json
import io
import re
import tarfile
import shutil
from pathlib import Path
import unittest

import test_image_witness as image_controls
import test_managed_issuer_runtime as runtime_controls

HERE = Path(__file__).resolve().parent
VERSION=runtime_controls.VERSION
SOURCE_FILES=['infra/agent/Dockerfile.managed-issuer','infra/agent/managed-issuer-runtime.py','infra/agent/managed-issuer-witness.py',
              'infra/agent/managed-issuer-app-server-contract.json','infra/platform/harnesses/codex-exec.toml','infra/gate-runner/gate-runner.yaml']
CONTROLLER='infra/platform/agent-controllers/codex-exec.toml'

def pin(controller,version):
    text,count=re.subn(r'(?m)^required_binary_version = "[^"\n]*"$','required_binary_version = "'+version+'"',controller)
    if count!=1: raise ValueError('codex-exec.toml carries no single required_binary_version line')
    return text

def source_tree(root,controller=None):
    """The source the witness judges: the repo's files, with the controller
    pinned at the controls' own VERSION. The live repo carries the live
    pin, which the borrowed agent fixture does not, so passing it turned
    these controls red with any car that bumped the pin (review 2db867d1
    F1, 2026-12-08; bab5a69c)."""
    source=root/'source'
    for name in SOURCE_FILES:
        target=source/name; target.parent.mkdir(parents=True,exist_ok=True)
        shutil.copyfile(HERE.parent.parent/name,target)
    live=(HERE.parent.parent/CONTROLLER).read_text() if controller is None else controller
    (source/CONTROLLER).parent.mkdir(parents=True,exist_ok=True)
    (source/CONTROLLER).write_text(pin(live,VERSION))
    return source

def required_protocol_schema():
    contract=json.loads((HERE/'managed-issuer-app-server-contract.json').read_bytes())
    schema={}
    for path,value in contract['definitions'].items():
        parts=path.strip('/').split('/'); parent=schema
        for part in parts[:-1]: parent=parent.setdefault(part,{})
        parent[parts[-1]]=value
    for row in contract['variants']:
        parent=schema
        for part in row['path'].strip('/').split('/'): parent=parent.setdefault(part,{})
        parent.setdefault('oneOf',[]).append(row['original'])
    return schema


class ManagedIssuerWitness(unittest.TestCase):
    def fixture(self, executable=None):
        helper = image_controls.ImageWitness()
        helper.addCleanup = self.addCleanup
        root, generation = helper.fixture()
        agent = root/'agent'; agent.mkdir()
        for path in list(root.iterdir()):
            if path.is_file(): path.rename(agent/path.name)
        (agent/'image-witness.json').write_text(json.dumps(helper.build(agent, generation)))
        boss = root/'boss'; boss.mkdir()
        output = root/'output'; output.mkdir()
        for target in [boss, output]:
            for name in ['manifest.json','image-config.json','layer-0.blob','digest',
                         'build-inspect.stdout','inspect.stdout']:
                (target/name).write_bytes((agent/name).read_bytes())
        repository = 'registry.invalid/david/boss-managed-issuer'
        pin = repository+'@'+(output/'digest').read_text()
        inspection=json.loads((output/'inspect.stdout').read_text())
        inspection[0]['RepoDigests']=[pin]
        (output/'inspect.stdout').write_text(json.dumps(inspection))
        phases=['build','build-inspect','push','pull','inspect','runtime']
        context=root/'context/infra/agent'; context.mkdir(parents=True)
        for name in ['Dockerfile.managed-issuer','managed-issuer-runtime.py','managed-issuer-witness.py','managed-issuer-app-server-contract.json']:
            shutil.copyfile(HERE/name,context/name)
        agent_pin=json.loads((agent/'image-witness.json').read_text())['image']
        boss_pin='registry.invalid/david/boss@'+(boss/'digest').read_text()
        (boss/'repository').write_text('registry.invalid/david/boss\n')
        commands=[]
        for phase in phases:
            argv=['/usr/bin/docker','--host','unix:///var/run/docker.sock']
            if phase=='build':
                argv+=['build','--progress=plain','--platform','linux/amd64','--file',str(context/'Dockerfile.managed-issuer'),
                       '--build-arg','AGENT_IMAGE='+agent_pin,'--build-arg','BOSS_RUNTIME_IMAGE='+boss_pin,
                       '--build-arg','CODEX_REQUIRED_VERSION='+VERSION,'--label','org.opencontainers.image.revision='+generation,
                       '--tag',repository+':'+generation,str(root/'context')]
            elif phase in ['build-inspect','inspect']:
                argv+=['image','inspect', repository+':'+generation if phase=='build-inspect' else pin]
            elif phase=='runtime': argv+=['run','--rm','--network','none','--read-only','--cap-drop','ALL','--security-opt','no-new-privileges','--user','65534:1500','--entrypoint','/bin/tar',pin,'-c','-C','/opt/boss-managed-issuer','.']
            else: argv+=[phase,repository+':'+generation if phase=='push' else pin]
            commands.append({'phase':phase,'exit':0,'argv':argv})
            (output/(phase+'.stdout')).touch(exist_ok=True)
            (output/(phase+'.stderr')).write_bytes(b'')
        (output/'native-commands.jsonl').write_text(''.join(json.dumps(row)+'\n' for row in commands))
        software_root=root/'software'; software_root.mkdir()
        modules,originals,software,binary=runtime_controls.RuntimeTests().fixture(software_root, executable)
        runtime_inputs=runtime_controls.runtime.extract(modules,originals,software,VERSION)
        files={'codex':binary.read_bytes(), 'runtime-inputs.json':(software/'runtime-inputs.json').read_bytes(),
               'version.txt':(VERSION+'\n').encode(), 'app-server-help.txt':b'generate-json-schema\n',
               'schema/account.json':(json.dumps(required_protocol_schema())+'\n').encode()}
        records=[{'path':name,'bytes':len(raw),'sha256':hashlib.sha256(raw).hexdigest()}
                 for name,raw in sorted(files.items())]
        bundle={'schema':1,'manifest':''.join(row['sha256']+'  /opt/boss-managed-issuer/'+row['path']+'\n' for row in records),
                'files':records,'version':VERSION,
                'runtime_inputs':runtime_inputs,
                'help':'generate-json-schema\n','schemas':{'schema/account.json':files['schema/account.json'].decode()}}
        # The binary record is addressed by its path, never list position.
        bundle['runtime_inputs']['binary_sha256']=next(row['sha256'] for row in records if row['path']=='codex')
        files['runtime-inputs.json']=json.dumps(bundle['runtime_inputs'],sort_keys=True,indent=2).encode()+b'\n'
        for row in records:
            if row['path']=='runtime-inputs.json': row.update(bytes=len(files[row['path']]),sha256=hashlib.sha256(files[row['path']]).hexdigest())
        bundle['manifest']=''.join(row['sha256']+'  /opt/boss-managed-issuer/'+row['path']+'\n' for row in records)
        self.write_archive(output,bundle,files['codex'])
        source_tree(root)
        return root, generation, repository

    def write_archive(self,output,bundle,binary):
        contents={'codex':binary,'runtime.sha256':bundle['manifest'].encode(),
                  'runtime-inputs.json':(json.dumps(bundle['runtime_inputs'],sort_keys=True,indent=2)+'\n').encode(),
                  'version.txt':(bundle['version']+'\n').encode(),'app-server-help.txt':bundle['help'].encode(),
                  **{name:raw.encode() for name,raw in bundle['schemas'].items()}}
        with tarfile.open(output/'runtime.stdout','w') as archive:
            for name,raw in sorted(contents.items()):
                info=tarfile.TarInfo('./'+name); info.size=len(raw); info.mode=0o555 if name=='codex' else 0o444
                archive.addfile(info,io.BytesIO(raw))

    def module(self):
        spec=importlib.util.spec_from_file_location('managed_issuer_witness',HERE/'managed-issuer-witness.py')
        result=importlib.util.module_from_spec(spec); spec.loader.exec_module(result)
        return result

    def test_native_originals_are_required_before_public_software_export(self):
        root,generation,repository=self.fixture()
        module=self.module()
        result=module.witness(root,generation,repository,root/'source')
        self.assertFalse(result['enrollment_ready'])
        self.assertEqual(result['kind'],'managed-issuer-software')
        self.assertEqual(result['generation'],generation)
        self.assertEqual(result['image'],repository+'@'+(root/'output/digest').read_text())
        (root/'managed-issuer-witness.json').write_text(json.dumps(result))
        self.assertEqual(module.readiness(root,root/'source'),result)
        for name in ['runtime.stdout','inspect.stdout','build-inspect.stdout','push.stderr','manifest.json']:
            with self.subTest(original=name):
                path=root/'output'/name; raw=path.read_bytes(); path.write_bytes(raw+b'changed')
                with self.assertRaises((ValueError,json.JSONDecodeError)): module.readiness(root,root/'source')
                path.write_bytes(raw)

    def test_optional_publisher_uses_existing_guarded_native_and_registry_ports(self):
        entry=(HERE/'publish-image.sh').read_text()
        self.assertIn('publish-managed-issuer',entry)
        self.assertIn('status-managed-issuer',entry)
        self.assertLess(entry.index('host_check forge agent-image'),entry.index('publish-managed-issuer.sh'))
        producer=(HERE/'publish-managed-issuer.sh').read_text()
        self.assertIn('forge_need REGISTRY',producer)
        self.assertIn('fetch_image "$REGISTRY" "$SHA" "$stage/boss"',producer)
        self.assertIn('native build no',producer)
        self.assertIn('native push yes',producer)
        self.assertIn('native runtime no',producer)
        self.assertNotIn('docker login',producer)
        self.assertNotIn('codex app-server',producer)

    def test_a_bumped_live_codex_pin_does_not_change_what_the_controls_judge(self):
        # Review 2db867d1 F1: car bab5a69c bumps the live pin to 0.167.1,
        # and the controls must stay green assembled with it.
        root,generation,repository=self.fixture()
        bumped=pin((HERE.parent.parent/CONTROLLER).read_text(),'codex-cli 0.167.1')
        shutil.rmtree(root/'source')
        result=self.module().witness(root,generation,repository,source_tree(root,bumped))
        self.assertEqual(result['agent_input']['binary_version'],VERSION)

    def test_full_schema_originals_remain_in_native_archive_without_duplicating_wire_payload(self):
        root,generation,repository=self.fixture(); module=self.module(); output=root/'output'
        bundle=module.runtime_archive(output/'runtime.stdout',VERSION)
        with tarfile.open(output/'runtime.stdout') as archive: binary=archive.extractfile('./codex').read()
        bundle['schemas']={name:json.dumps({**(required_protocol_schema() if index==0 else {'type':'object'}),'description':'x'*size})
            for index,(name,size) in enumerate([('schema/protocol.json',712712),('schema/protocol-v2.json',611560)])}
        bundle['files']=[row for row in bundle['files'] if not row['path'].startswith('schema/')]
        bundle['files']+= [{'path':name,'bytes':len(raw.encode()),'sha256':hashlib.sha256(raw.encode()).hexdigest()} for name,raw in bundle['schemas'].items()]
        bundle['files'].sort(key=lambda row:row['path'])
        bundle['manifest']=''.join(row['sha256']+'  /opt/boss-managed-issuer/'+row['path']+'\n' for row in bundle['files'])
        self.write_archive(output,bundle,binary)
        original=(output/'runtime.stdout').read_bytes()
        result=module.witness(root,generation,repository,root/'source')
        self.assertLess(len(json.dumps(result).encode()),module.MAX_PUBLIC_BYTES)
        self.assertNotIn('schemas',result['runtime'])
        self.assertEqual((output/'runtime.stdout').read_bytes(),original)
        self.assertEqual(result['originals']['output']['runtime.stdout']['sha256'],hashlib.sha256(original).hexdigest())

    def test_changed_or_missing_runtime_and_native_effects_refuse(self):
        module=self.module()
        for fault in ['missing','failed','reordered','image','manifest','version','extra','schema','binary','writable','symlink','foreign','agent-input','boss-input','build-context','push-command','probe-network','not-executable','protocol','enrollment-ready']:
            with self.subTest(fault=fault):
                root,generation,repository=self.fixture(); output=root/'output'
                module=self.module()
                bundle=module.runtime_archive(output/'runtime.stdout',VERSION)
                with tarfile.open(output/'runtime.stdout') as archive: binary=archive.extractfile('./codex').read()
                rows=[json.loads(line) for line in (output/'native-commands.jsonl').read_text().splitlines()]
                if fault=='missing': (output/'push.stderr').unlink()
                elif fault=='failed': rows[-1]['exit']=1
                elif fault=='reordered': rows.reverse()
                elif fault=='image': rows[-1]['argv'][-2]='registry.invalid/foreign@sha256:'+'b'*64
                elif fault=='manifest': bundle['manifest']+='0'*64+'  /etc/codex/config.toml\n'
                elif fault=='version': bundle['version']='changed'
                elif fault=='extra': bundle['files'].append(bundle['files'][0])
                elif fault=='schema': bundle['schemas']['schema/account.json']='changed'
                elif fault=='binary': bundle['runtime_inputs']['binary_sha256']='b'*64
                elif fault=='agent-input': rows[0]['argv'][rows[0]['argv'].index('--build-arg')+1]='AGENT_IMAGE=foreign:tag'
                elif fault=='boss-input': rows[0]['argv']=[word.replace('BOSS_RUNTIME_IMAGE=','FOREIGN=') for word in rows[0]['argv']]
                elif fault=='build-context': (root/'context/infra/agent/Dockerfile.managed-issuer').write_text('changed')
                elif fault=='push-command': rows[2]['argv'][-1]='foreign:tag'
                elif fault=='probe-network': rows[-1]['argv'][rows[-1]['argv'].index('--network')+1]='host'
                elif fault=='enrollment-ready':
                    # The image's own runtime-inputs.json claims enrollment,
                    # with its roster, manifest and archive recomputed, so only
                    # the enrollment_ready clause can refuse it (review
                    # 2db867d1 F2).
                    bundle['runtime_inputs']['enrollment_ready']=True
                    raw=(json.dumps(bundle['runtime_inputs'],sort_keys=True,indent=2)+'\n').encode()
                    for row in bundle['files']:
                        if row['path']=='runtime-inputs.json': row.update(bytes=len(raw),sha256=hashlib.sha256(raw).hexdigest())
                    bundle['manifest']=''.join(row['sha256']+'  /opt/boss-managed-issuer/'+row['path']+'\n' for row in bundle['files'])
                elif fault=='protocol':
                    schema=json.loads(bundle['schemas']['schema/account.json'])
                    schema['definitions']['v2']['LoginAccountParams']['oneOf'][0]['properties']['type']['enum']=['changed']
                    raw=json.dumps(schema)+'\n'; bundle['schemas']['schema/account.json']=raw
                    for row in bundle['files']:
                        if row['path']=='schema/account.json': row.update(bytes=len(raw.encode()),sha256=hashlib.sha256(raw.encode()).hexdigest())
                    bundle['manifest']=''.join(row['sha256']+'  /opt/boss-managed-issuer/'+row['path']+'\n' for row in bundle['files'])
                self.write_archive(output,bundle,binary)
                if fault=='not-executable':
                    with tarfile.open(output/'runtime.stdout') as archive:
                        entries=[(member,archive.extractfile(member).read()) for member in archive]
                    with tarfile.open(output/'runtime.stdout','w') as archive:
                        for member,raw in entries:
                            if member.name=='./codex': member.mode=0o444
                            archive.addfile(member,io.BytesIO(raw))
                if fault in ['extra','writable','symlink','foreign']:
                    with tarfile.open(output/'runtime.stdout','a') as archive:
                        name='./codex' if fault=='extra' else './schema/additional.json'
                        if fault=='foreign': name='../config.toml'
                        info=tarfile.TarInfo(name); info.size=3; info.mode=0o644 if fault=='writable' else 0o444
                        if fault=='symlink': info.type=tarfile.SYMTYPE; info.linkname='/etc/codex/config.toml'; info.size=0
                        archive.addfile(info,io.BytesIO(b'{}\n'))
                (output/'native-commands.jsonl').write_text(''.join(json.dumps(row)+'\n' for row in rows))
                with self.assertRaises((ValueError,FileNotFoundError)):
                    module.witness(root,generation,repository,root/'source')


if __name__=='__main__':
    import sys
    if len(sys.argv) in [3,4,5] and sys.argv[1]=='--fixture':
        fixture=ManagedIssuerWitness()
        try:
            root,generation,repository=fixture.fixture(Path(sys.argv[4]) if len(sys.argv)==5 else None)
            Path(sys.argv[2]).write_text(json.dumps(fixture.module().witness(root,generation,repository,root/'source')))
            if len(sys.argv)>=4:
                destination=Path(sys.argv[3]); (destination/'etc').mkdir(parents=True,exist_ok=True)
                with tarfile.open(root/'output/runtime.stdout') as archive:
                    for member in archive:
                        name=member.name.removeprefix('./')
                        path=destination/'opt/boss-managed-issuer'/name
                        path.parent.mkdir(parents=True,exist_ok=True)
                        path.write_bytes(archive.extractfile(member).read())
                        path.chmod(member.mode)
                for path in destination.rglob('*'):
                    if path.is_dir(): path.chmod(0o755)
        finally: fixture.doCleanups()
    else: unittest.main()
