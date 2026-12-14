#!/usr/bin/python3 -I
"""Recheck public software publication originals; never enrollment readiness.

This reader is not an authentication capability. The owning forge publisher
must supply its protected originals, and the installer must authenticate that
publisher independently before retaining a copied export.
"""
import base64
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import tarfile

spec=importlib.util.spec_from_file_location('image_witness',Path(__file__).with_name('image-witness.py'))
images=importlib.util.module_from_spec(spec); spec.loader.exec_module(images)
PHASES=('build','build-inspect','push','pull','inspect','runtime')
PREFIX='/opt/boss-managed-issuer/'
MAX_PUBLIC_BYTES=1024**2


def app_server_protocol(schemas):
    contract=json.loads(images.regular(Path(__file__).with_name('managed-issuer-app-server-contract.json')))
    def at(schema,path):
        for part in path.strip('/').split('/'):
            if not isinstance(schema,dict) or part not in schema: return None
            schema=schema[part]
        return schema
    matches=0
    for original in schemas.values():
        schema=json.loads(original)
        if any(at(schema,path)!=value for path,value in contract['definitions'].items()): continue
        valid=True
        for expected in contract['variants']:
            group=at(schema,expected['path'])
            rows=group.get('oneOf',[]) if isinstance(group,dict) else []
            selected=[row for row in rows if isinstance(row,dict) and row.get('properties',{}).get(expected['field'],{}).get('enum')==[expected['value']]]
            if selected!=[expected['original']]: valid=False; break
        if valid: matches+=1
    if matches!=1: raise ValueError('native app-server schemas lack one exact required account protocol')


def runtime_archive(path,version):
    # Inspect a native network-none, readonly tar stream without extracting it.
    # No archive name can select a host path and links never become software.
    if path.is_symlink() or not path.is_file() or not 0<path.stat().st_size<=256*1024**2:
        raise ValueError('native runtime archive absent or unbounded')
    contents={}; records=[]; count=0; total=0
    try:
        with tarfile.open(path,mode='r:') as archive:
            for member in archive:
                count+=1
                if count>512: raise ValueError('runtime archive roster exceeds bound')
                name=member.name.removeprefix('./')
                if member.isdir():
                    if name not in ['', '.','schema'] and not name.startswith('schema/'):
                        raise ValueError('foreign runtime archive directory')
                    continue
                if not member.isfile() or member.uid!=0 or member.mode&0o222 or not re.fullmatch(r'[a-zA-Z0-9._/-]+',name) or any(part in ['', '.', '..'] for part in name.split('/')) or name in contents:
                    raise ValueError('runtime archive contains replaceable, duplicate or foreign original')
                if member.mode!=(0o555 if name=='codex' else 0o444):
                    raise ValueError('runtime executable or original mode differs')
                maximum=256*1024**2 if name=='codex' else MAX_PUBLIC_BYTES
                total+=member.size
                if not 0<member.size<=maximum or total>256*1024**2:
                    raise ValueError('runtime archive original exceeds bound')
                stream=archive.extractfile(member)
                if stream is None: raise ValueError('runtime archive original unavailable')
                raw=stream.read(maximum+1)
                if len(raw)!=member.size: raise ValueError('runtime archive original incomplete')
                contents[name]=None if name=='codex' else raw
                if name!='runtime.sha256': records.append({'path':name,'bytes':len(raw),'sha256':hashlib.sha256(raw).hexdigest()})
    except tarfile.TarError as error:
        raise ValueError('native runtime archive malformed') from error
    required={'codex','runtime.sha256','runtime-inputs.json','version.txt','app-server-help.txt'}
    if not required<=set(contents): raise ValueError('runtime archive lacks required originals')
    if contents['version.txt']!=(version+'\n').encode(): raise ValueError('native runtime version differs')
    bundle={'schema':1,'manifest':contents['runtime.sha256'].decode(),'files':sorted(records,key=lambda row:row['path']),
            'version':version,'runtime_inputs':json.loads(contents['runtime-inputs.json']),
            'help':contents['app-server-help.txt'].decode(),
            'schemas':{name:raw.decode() for name,raw in contents.items() if name.startswith('schema/')}}
    runtime_bundle(json.dumps(bundle).encode(),version)
    return bundle


def bounded(path):
    if path.is_symlink() or not path.is_file() or path.stat().st_size>MAX_PUBLIC_BYTES:
        raise ValueError('public software original missing or exceeds bound')
    raw=images.regular(path)
    if len(raw)>MAX_PUBLIC_BYTES: raise ValueError('public software original changed beyond bound')
    return raw


def runtime_bundle(raw,version):
    bundle=json.loads(raw)
    if set(bundle)!={'schema','manifest','files','version','runtime_inputs','help','schemas'} or type(bundle['schema']) is not int or bundle['schema']!=1 or bundle['version']!=version:
        raise ValueError('runtime observation schema/version differs')
    rows=bundle['files']
    if not isinstance(rows,list) or not 5<=len(rows)<=256:
        raise ValueError('runtime file roster is incomplete or unbounded')
    names=[]
    for row in rows:
        if not isinstance(row,dict) or set(row)!={'path','bytes','sha256'} or not isinstance(row['path'],str) or not re.fullmatch(r'[a-zA-Z0-9._/-]+',row['path']) or any(part in ['', '.', '..'] for part in row['path'].split('/')) or type(row['bytes']) is not int or not 0<row['bytes']<=256*1024**2 or not re.fullmatch('[0-9a-f]{64}',row['sha256']):
            raise ValueError('invalid public runtime file record')
        names.append(row['path'])
    if names!=sorted(set(names)) or not {'codex','runtime-inputs.json','version.txt','app-server-help.txt'}<=set(names) or any(name not in ['codex','runtime-inputs.json','version.txt','app-server-help.txt'] and not name.startswith('schema/') for name in names):
        raise ValueError('runtime roster is duplicate, unordered or foreign')
    expected=''.join(row['sha256']+'  '+PREFIX+row['path']+'\n' for row in rows)
    if bundle['manifest']!=expected: raise ValueError('runtime manifest differs from complete file roster')
    by_name={row['path']:row for row in rows}
    def matches(name,raw):
        if by_name[name]!={'path':name,'bytes':len(raw),'sha256':hashlib.sha256(raw).hexdigest()}:
            raise ValueError('runtime original differs from manifest: '+name)
    matches('version.txt',(version+'\n').encode())
    if not isinstance(bundle['help'],str) or not re.search(r'(?<![\w-])generate-json-schema(?![\w-])',bundle['help']):
        raise ValueError('offline app-server schema command absent')
    matches('app-server-help.txt',bundle['help'].encode())
    schemas=bundle['schemas']
    if not isinstance(schemas,dict) or not schemas or set(schemas)!={name for name in names if name.startswith('schema/')}:
        raise ValueError('offline schema originals differ from roster')
    for name,original in schemas.items():
        if not name.endswith('.json') or not isinstance(original,str) or not isinstance(json.loads(original),dict):
            raise ValueError('offline schema original is not a JSON object')
        matches(name,original.encode())
    app_server_protocol(schemas)
    inputs=bundle['runtime_inputs']
    if not isinstance(inputs,dict) or set(inputs)!={'schema','binary_version','binary_sha256','originals','enrollment_ready'} or type(inputs['schema']) is not int or inputs['schema']!=1 or inputs['binary_version']!=version or inputs['binary_sha256']!=by_name['codex']['sha256'] or inputs['enrollment_ready'] is not False:
        raise ValueError('public executable extraction provenance differs')
    matches('runtime-inputs.json',(json.dumps(inputs,sort_keys=True,indent=2)+'\n').encode())
    originals=inputs['originals']
    if not isinstance(originals,dict) or set(originals)!={'package','native_package','package_closure','version'}:
        raise ValueError('complete native package originals absent')
    decoded={}
    for name,row in originals.items():
        if not isinstance(row,dict) or set(row)!={'sha256','original_base64'}:
            raise ValueError('native package original shape differs')
        original=base64.b64decode(row['original_base64'],validate=True)
        if hashlib.sha256(original).hexdigest()!=row['sha256']:
            raise ValueError('native package original digest differs')
        decoded[name]=original
    short=version.removeprefix('codex-cli ')
    package=json.loads(decoded['package']); native=json.loads(decoded['native_package']); closure=json.loads(decoded['package_closure'])
    if decoded['version']!=(version+'\n').encode() or package.get('name')!='@openai/codex' or package.get('version')!=short or package.get('optionalDependencies',{}).get('@openai/codex-linux-x64')!='npm:@openai/codex@'+short+'-linux-x64' or native.get('name')!='@openai/codex' or native.get('version')!=short+'-linux-x64' or native.get('os')!=['linux'] or native.get('cpu')!=['x64'] or closure.get('dependencies',{}).get('@openai/codex',{}).get('version')!=short:
        raise ValueError('native package platform/version originals differ')
    return bundle


def witness(root,generation,repository,source):
    if not re.fullmatch('[0-9a-f]{40}',generation) or not re.fullmatch(r'[a-zA-Z0-9.-]+(?::[0-9]+)?/[a-zA-Z0-9._/-]+',repository):
        raise ValueError('publication generation/repository is not exact')
    version,_=images.source_inputs(source)
    agent=images.readiness(root/'agent')
    if agent['generation']!=generation or agent['binary_version']!=version:
        raise ValueError('qualified agent input source differs')
    boss_manifest,boss_config,boss_digest=images.verified(root/'boss')
    boss_repository=bounded(root/'boss/repository').decode().strip()
    if not re.fullmatch(r'[a-zA-Z0-9.-]+(?::[0-9]+)?/[a-zA-Z0-9._/-]+',boss_repository) or boss_config.get('config',{}).get('Labels',{}).get('org.opencontainers.image.revision')!=generation:
        raise ValueError('BOSS runtime input lacks exact source generation')
    boss_pin=boss_repository+'@'+boss_digest
    output=root/'output'
    manifest,config,image_digest=images.verified(output)
    if config.get('config',{}).get('Labels',{}).get('org.opencontainers.image.revision')!=generation:
        raise ValueError('published runtime source generation differs')
    pin=repository+'@'+image_digest
    commands=[json.loads(line) for line in bounded(output/'native-commands.jsonl').decode().splitlines()]
    if tuple(row.get('phase') for row in commands)!=PHASES:
        raise ValueError('native software publication effects incomplete or reordered')
    for row in commands:
        argv=row.get('argv')
        if type(row.get('exit')) is not int or row['exit']!=0 or not isinstance(argv,list) or any(not isinstance(word,str) for word in argv) or argv[:3]!=['/usr/bin/docker','--host','unix:///var/run/docker.sock']:
            raise ValueError('native software publication command failed or unknown')
        if row['phase'] in ['pull','inspect','runtime'] and pin not in argv:
            raise ValueError('native observation names another image')
        for stream in ['stdout','stderr']:
            if (row['phase'],stream)!=('runtime','stdout'): bounded(output/(row['phase']+'.'+stream))
    build=commands[0]['argv']
    context=Path(build[-1])
    expected_build=['/usr/bin/docker','--host','unix:///var/run/docker.sock','build','--progress=plain','--platform','linux/amd64',
                    '--file',str(context/'infra/agent/Dockerfile.managed-issuer'),'--build-arg','AGENT_IMAGE='+agent['image'],
                    '--build-arg','BOSS_RUNTIME_IMAGE='+boss_pin,'--build-arg','CODEX_REQUIRED_VERSION='+version,
                    '--label','org.opencontainers.image.revision='+generation,'--tag',repository+':'+generation,str(context)]
    if not context.is_absolute() or context.name!='context' or '..' in context.parts or build!=expected_build:
        raise ValueError('native build source binding differs')
    for name in ['Dockerfile.managed-issuer','managed-issuer-runtime.py','managed-issuer-witness.py','managed-issuer-app-server-contract.json']:
        if images.regular(root/'context/infra/agent'/name)!=images.regular(source/'infra/agent'/name):
            raise ValueError('native build context differs from exact source')
    expected_commands={
        'build-inspect':['image','inspect',repository+':'+generation],
        'push':['push',repository+':'+generation],
        'pull':['pull',pin],
        'inspect':['image','inspect',pin]}
    for row in commands[1:-1]:
        if row['argv'][3:]!=expected_commands[row['phase']]:
            raise ValueError('native image effect differs from fixed command')
    for name in ['build-inspect.stdout','inspect.stdout']:
        rows=json.loads(bounded(output/name))
        if not isinstance(rows,list) or len(rows)!=1 or not isinstance(rows[0],dict):
            raise ValueError('native image observation is not unique')
        index=images.regular(output/'tag.json') if (output/'tag.json').exists() else None
        images.native_image_identity(rows[0],images.regular(output/'manifest.json'),config,index,name=='build-inspect.stdout')
        if name=='inspect.stdout' and pin not in rows[0].get('RepoDigests',[]):
            raise ValueError('native daemon did not acknowledge immutable runtime image')
    runtime_command=['/usr/bin/docker','--host','unix:///var/run/docker.sock','run','--rm','--network','none','--read-only','--cap-drop','ALL','--security-opt','no-new-privileges','--user','65534:1500','--entrypoint','/bin/tar',pin,'-c','-C','/opt/boss-managed-issuer','.']
    if commands[-1]['argv']!=runtime_command: raise ValueError('native runtime archive command differs from fixed readonly probe')
    observed_runtime=runtime_archive(output/'runtime.stdout',version)
    # Complete schema bytes stay in this native archive and immutable image.
    # The receiver must read the descriptor-bound local originals matching the
    # exact roster/hashes, rather than transport a second copy of both bundles.
    runtime={name:value for name,value in observed_runtime.items() if name!='schemas'}
    originals={}
    for group in ['boss','output']:
        originals[group]={}
        for path in sorted((root/group).iterdir()):
            if path.is_file():
                length,sha=images.file_hash(path); originals[group][path.name]={'bytes':length,'sha256':sha}
    files=['infra/agent/Dockerfile.managed-issuer','infra/agent/managed-issuer-runtime.py','infra/agent/managed-issuer-witness.py','infra/agent/managed-issuer-app-server-contract.json',
           'infra/platform/agent-controllers/codex-exec.toml','infra/platform/harnesses/codex-exec.toml']
    return {'schema':1,'kind':'managed-issuer-software','generation':generation,
            'image':pin,'image_platform':'linux/amd64','config_digest':manifest['config']['digest'],
            'agent_input':agent,'boss_input':{'image':boss_pin,'digest':boss_digest,'descriptors':[{'name':name,**row} for name,row in images.descriptors(boss_manifest)]},
            'source_files':{name:hashlib.sha256(images.regular(source/name)).hexdigest() for name in files},
            'runtime':runtime,'native_commands':commands,'originals':originals,'enrollment_ready':False}


def readiness(root,source):
    saved=json.loads(bounded(root/'managed-issuer-witness.json'))
    actual=witness(root,saved['generation'],saved['image'].split('@')[0],source)
    if saved!=actual: raise ValueError('software publication witness differs from retained originals')
    return actual


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('mode',choices=['agent-pin','publish','status'])
    parser.add_argument('directory',type=Path)
    parser.add_argument('--source',type=Path,required=True)
    parser.add_argument('--generation')
    parser.add_argument('--repository')
    args=parser.parse_args()
    images.trusted_path(args.source)
    images.trusted_path(args.directory)
    for path in args.directory.rglob('*'):
        images.trusted_path(path)
    if args.mode=='agent-pin':
        agent=images.readiness(args.directory/'agent')
        if agent['generation']!=args.generation or agent['binary_version']!=images.source_inputs(args.source)[0]:
            raise ValueError('qualified agent input differs from requested source')
        print(agent['image'])
    elif args.mode=='status':
        result=readiness(args.directory,args.source)
        if result['generation']!=args.directory.name:
            raise ValueError('publication directory differs from source generation')
        print(json.dumps(result))
    else:
        result=witness(args.directory,args.generation,args.repository,args.source)
        raw=(json.dumps(result,indent=2)+'\n').encode()
        if len(raw)>MAX_PUBLIC_BYTES: raise ValueError('public software witness exceeds export bound')
        with (args.directory/'managed-issuer-witness.json').open('xb') as target: target.write(raw)
        if readiness(args.directory,args.source)!=result: raise ValueError('immutable software witness readback differs')
        print(json.dumps(result))


if __name__=='__main__': main()
