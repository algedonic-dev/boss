#!/usr/bin/python3 -I
"""Source-only extraction for an optional qualified broker runtime image.

The publisher must first qualify both immutable source platform images. This
copies public software only, not an enrollment or credential installation.
"""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import shutil
import struct


def regular(root, path):
    if not path.is_relative_to(root) or path.is_symlink() or not path.is_file():
        raise ValueError('software original is not a confined regular file')
    for entry in [path.parent, *path.parent.parents]:
        if entry == root.parent: break
        if entry.is_symlink(): raise ValueError('software original has a symlink ancestor')
    return path


def sha256(path):
    digest = hashlib.sha256()
    with path.open('rb') as source:
        while chunk := source.read(1024**2): digest.update(chunk)
    return digest.hexdigest()


def static_amd64(path):
    with path.open('rb') as source:
        header=source.read(64)
        if len(header)!=64 or header[:7]!=b'\x7fELF\x02\x01\x01':
            raise ValueError('native executable is not little-endian ELF64')
        kind,machine,version=struct.unpack_from('<HHI',header,16)
        offset=struct.unpack_from('<Q',header,32)[0]
        width,count=struct.unpack_from('<HH',header,54)
        if kind not in [2,3] or machine!=62 or version!=1 or width!=56 or not count or offset<64:
            raise ValueError('native executable platform/header differs')
        if offset+width*count>path.stat().st_size:
            raise ValueError('native executable program headers are incomplete')
        source.seek(offset)
        types=[struct.unpack_from('<I',source.read(width))[0] for _ in range(count)]
        if 1 not in types or 3 in types:
            raise ValueError('native executable requires an external interpreter')


def extract(modules, witness, output, required_version):
    if not re.fullmatch(r'codex-cli [0-9]+\.[0-9]+\.[0-9]+',required_version):
        raise ValueError('canonical controller version is absent')
    version=required_version.removeprefix('codex-cli ')
    package=modules/'@openai/codex'
    package_path=regular(modules,package/'package.json')
    package_data=json.loads(package_path.read_bytes())
    closure_path=regular(witness,witness/'package-closure.json')
    closure=json.loads(closure_path.read_bytes())
    version_path=regular(witness,witness/'version.txt')
    if (package_data.get('name')!='@openai/codex' or package_data.get('version')!=version
            or package_data.get('optionalDependencies',{}).get('@openai/codex-linux-x64')!='npm:@openai/codex@'+version+'-linux-x64'
            or closure.get('dependencies',{}).get('@openai/codex',{}).get('version')!=version
            or version_path.read_bytes()!=(required_version+'\n').encode()):
        raise ValueError('existing package/version originals differ')
    candidates=[path for path in [package/'node_modules/@openai/codex-linux-x64',modules/'@openai/codex-linux-x64'] if path.exists()]
    if len(candidates)!=1: raise ValueError('native package is missing or ambiguous')
    native=candidates[0]
    native_path=regular(modules,native/'package.json')
    native_data=json.loads(native_path.read_bytes())
    if native_data.get('name')!='@openai/codex' or native_data.get('version')!=version+'-linux-x64' or native_data.get('os')!=['linux'] or native_data.get('cpu')!=['x64']:
        raise ValueError('native package platform/version differs')
    binary=regular(modules,native/'vendor/x86_64-unknown-linux-musl/bin/codex')
    static_amd64(binary)
    originals={'package':package_path,'native_package':native_path,'package_closure':closure_path,'version':version_path}
    record={'schema':1,'binary_version':required_version,'binary_sha256':sha256(binary),
            'originals':{name:{'sha256':sha256(path),'original_base64':base64.b64encode(path.read_bytes()).decode()} for name,path in originals.items()},
            'enrollment_ready':False}
    output.mkdir(mode=0o755)
    shutil.copyfile(binary,output/'codex')
    (output/'codex').chmod(0o555)
    if sha256(output/'codex')!=record['binary_sha256']: raise ValueError('native executable copy differs')
    (output/'runtime-inputs.json').write_text(json.dumps(record,sort_keys=True,indent=2)+'\n')
    (output/'runtime-inputs.json').chmod(0o444)
    return record


def manifest(output):
    records=[]
    for path in sorted(output.rglob('*')):
        if path.is_dir() and not path.is_symlink(): continue
        regular(output,path)
        records.append(sha256(path)+'  '+str(path))
        # Offline CLI/schema generation creates writable output by default.
        # Seal public software originals before the immutable image is copied.
        path.chmod(0o555 if path == output/'codex' else 0o444)
    with (output/'runtime.sha256').open('x') as target:
        target.write('\n'.join(records)+'\n')
    (output/'runtime.sha256').chmod(0o444)


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--modules',type=Path)
    parser.add_argument('--witness',type=Path)
    parser.add_argument('--output',type=Path)
    parser.add_argument('--required-version')
    parser.add_argument('--manifest',type=Path)
    args=parser.parse_args()
    if args.manifest is not None:
        if any([args.modules,args.witness,args.output,args.required_version]): parser.error('manifest takes no extraction arguments')
        manifest(args.manifest)
        return
    if any(value is None for value in [args.modules,args.witness,args.output,args.required_version]): parser.error('complete extraction arguments are required')
    extract(args.modules,args.witness,args.output,args.required_version)


if __name__=='__main__': main()
