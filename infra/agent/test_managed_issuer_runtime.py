import hashlib
import importlib.util
import json
from pathlib import Path
import struct
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('managed_issuer_runtime', HERE/'managed-issuer-runtime.py')
runtime = importlib.util.module_from_spec(spec)
spec.loader.exec_module(runtime)
# The controls' own pin, never the live codex-exec.toml (review 2db867d1 F1,
# 2026-12-08): the witness controls borrow test_image_witness's agent fixture,
# which is pinned at this version, so reading the live pin turned them red
# whenever a car bumped it (bab5a69c: 0.167.1). A bump changes the image,
# not what these controls prove.
VERSION = 'codex-cli 0.159.3'


class RuntimeTests(unittest.TestCase):
    def fixture(self, root, executable=None):
        version = VERSION.removeprefix('codex-cli ')
        modules, witness, output = root/'modules', root/'witness', root/'output'
        package = modules/'@openai/codex'
        native = package/'node_modules/@openai/codex-linux-x64'
        binary = native/'vendor/x86_64-unknown-linux-musl/bin/codex'
        binary.parent.mkdir(parents=True)
        header = bytearray(64)
        header[:7] = b'\x7fELF\x02\x01\x01'
        struct.pack_into('<HHI',header,16,2,62,1)
        struct.pack_into('<Q',header,24,0x401000)
        struct.pack_into('<Q',header,32,64)
        struct.pack_into('<HHH',header,52,64,56,1)
        binary.write_bytes(Path(executable).read_bytes() if executable is not None else header+struct.pack('<IIQQQQQQ',1,5,0,0x400000,0,120,120,4096))
        (package/'package.json').write_text(json.dumps({'name':'@openai/codex','version':version,
            'optionalDependencies':{'@openai/codex-linux-x64':'npm:@openai/codex@'+version+'-linux-x64'}}))
        (native/'package.json').write_text(json.dumps({'name':'@openai/codex','version':version+'-linux-x64','os':['linux'],'cpu':['x64']}))
        witness.mkdir()
        (witness/'version.txt').write_text(VERSION+'\n')
        (witness/'package-closure.json').write_text(json.dumps({'dependencies':{'@openai/codex':{'version':version}}}))
        return modules,witness,output,binary

    def test_extracts_only_public_native_software_and_exact_existing_witnesses(self):
        with tempfile.TemporaryDirectory() as temporary:
            modules,witness,output,binary = self.fixture(Path(temporary))
            record = runtime.extract(modules,witness,output,VERSION)
            self.assertEqual((output/'codex').read_bytes(),binary.read_bytes())
            self.assertEqual(record['binary_sha256'],hashlib.sha256(binary.read_bytes()).hexdigest())
            self.assertEqual(record['binary_version'],VERSION)
            self.assertEqual(sorted(p.name for p in output.iterdir()),['codex','runtime-inputs.json'])
            self.assertNotIn('auth',record)
            runtime.manifest(output)
            self.assertEqual((output/'runtime.sha256').read_text().splitlines(),[
                hashlib.sha256((output/name).read_bytes()).hexdigest()+'  '+str(output/name)
                for name in ['codex','runtime-inputs.json']])

    def test_manifest_seals_all_generated_offline_originals_read_only(self):
        with tempfile.TemporaryDirectory() as temporary:
            modules,witness,output,_ = self.fixture(Path(temporary))
            runtime.extract(modules,witness,output,VERSION)
            (output/'version.txt').write_text(VERSION+'\n')
            (output/'app-server-help.txt').write_text('synthetic offline help\n')
            (output/'schema').mkdir()
            (output/'schema/account.json').write_text('{}\n')
            runtime.manifest(output)
            for path in output.rglob('*'):
                if path.is_file():
                    self.assertEqual(path.stat().st_mode & 0o222, 0, path.name)
            self.assertEqual((output/'codex').stat().st_mode & 0o777, 0o555)

    def test_changed_package_dynamic_interpreter_or_ambiguous_paths_refuse_before_output(self):
        for corruption in ['version','dynamic','ambiguous','symlink']:
            with self.subTest(corruption=corruption), tempfile.TemporaryDirectory() as temporary:
                modules,witness,output,binary = self.fixture(Path(temporary))
                if corruption=='version': (witness/'version.txt').write_text('changed\n')
                if corruption=='dynamic':
                    # A PT_LOAD beside the PT_INTERP, so only the
                    # interpreter clause can refuse it (review 2db867d1 F3):
                    # a lone PT_INTERP is already refused for lacking a PT_LOAD.
                    data=bytearray(binary.read_bytes()); struct.pack_into('<H',data,56,2)
                    binary.write_bytes(bytes(data)+struct.pack('<IIQQQQQQ',3,4,0,0x400000,0,28,28,1))
                if corruption=='ambiguous':
                    import shutil
                    shutil.copytree(modules/'@openai/codex/node_modules/@openai/codex-linux-x64',modules/'@openai/codex-linux-x64')
                if corruption=='symlink':
                    original=binary.with_suffix('.original'); binary.rename(original); binary.symlink_to(original.name)
                with self.assertRaises(ValueError): runtime.extract(modules,witness,output,VERSION)
                self.assertFalse(output.exists())

if __name__=='__main__': unittest.main()
