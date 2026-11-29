"""Exercise the gate's actual input scanner in hermetic source trees."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
GATE = (ROOT / 'infra/gate.sh').read_text()
MARKER = next(line for line in GATE.splitlines() if line.startswith('TREE_WIDE_FILE_PATTERN='))


def function(name):
    """One shell function out of the gate, as it is defined there."""
    return name + '() {' + GATE.split('\n' + name + '() {', 1)[1].split('\n}\n', 1)[0] + '\n}\n'


# The index and the one scan behind it (backlog 136d6b5b shared the scan
# with `reader_tests`): extracting the index alone ran it without its
# scan, and every control that expects a row failed — gate a5e9a782.
SCANNER = MARKER + '\n' + function('file_input_scan') + function('file_input_index')

# One tree exercising every kind of literal the scan reads: a declared
# tree-wide tests/ target, an ordinary tests/ reader, a src/ const, and
# a src/ #[test] fn reading through `.join(`.
EVERY_SHAPE = {
    'tests/global.rs': '//! tree-wide pin — entire target\nfn check() { read("docs/record.md"); }\n',
    'tests/local.rs': 'fn check() { read("docs/record.md"); }\n',
    'src/lib.rs': (
        'const SOURCE: &str = "docs/record.md";\n'
        '#[cfg(test)]\nmod tests {\n'
        '    #[test]\n    fn reads_it() {\n'
        '        let _ = root().join("docs/record.md");\n    }\n}\n'
    ),
}


class InputScope(unittest.TestCase):
    def run_in(self, readers, command):
        with tempfile.TemporaryDirectory(prefix='boss-gate-input-scope-') as temporary:
            root = Path(temporary)
            document = root / 'docs/record.md'
            document.parent.mkdir()
            document.write_text('record\n')
            for name, body in readers.items():
                path = root / 'crates/core/sample' / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(body)
            result = subprocess.run(['bash'], input=SCANNER + '\n' + command + '\n',
                                    text=True, cwd=root, capture_output=True,
                                    env={**os.environ, 'LC_ALL': 'C'}, check=False)
            self.assertEqual(result.returncode, 0, result.stderr)
            return result.stdout.splitlines()

    def scan(self, readers):
        return self.run_in(readers, 'file_input_index')

    def test_declared_tree_wide_reader_does_not_select_its_entire_crate(self):
        self.assertEqual(self.scan({'tests/global.rs':
            '//! tree-wide pin — every scoped gate runs this whole target\n'
            'fn check() { read("docs/record.md"); }\n'}), [])

    def test_ordinary_document_reader_still_selects_its_crate(self):
        self.assertEqual(self.scan({'tests/local.rs':
            'fn check() { read("docs/record.md"); }\n'}), ['docs/record.md sample'])

    def test_function_marker_in_production_is_not_a_whole_target_declaration(self):
        self.assertEqual(self.scan({'src/lib.rs':
            '// tree-wide pin — only one function is filtered, not the entire target\n'
            'const SOURCE: &str = "docs/record.md";\n'}), ['docs/record.md sample'])

    def test_other_reader_preserves_crate_scope_when_a_global_reader_also_exists(self):
        self.assertEqual(self.scan({
            'tests/global.rs': '//! tree-wide pin — entire target\nfn check() { read("docs/record.md"); }\n',
            'tests/local.rs': 'fn check() { read("docs/record.md"); }\n',
        }), ['docs/record.md sample'])

    def test_the_tests_mode_only_adds_to_the_index_rows(self):
        # The index is mode 0; mode 1 (`reader_tests`) prints the same
        # (path, crate) reads with columns after them, and the test fns.
        index = self.run_in(EVERY_SHAPE, 'file_input_scan 0 | sort -u')
        tests = self.run_in(EVERY_SHAPE, 'file_input_scan 1')
        self.assertEqual(index, sorted({' '.join(row.split()[:2])
                                        for row in tests if not row.startswith('T ')}))
        self.assertIn('T sample reads_it crates/core/sample/src/lib.rs 5:7', tests)
        self.assertIn('docs/record.md sample crates/core/sample/src/lib.rs reads_it 5:7', tests)
        self.assertIn('docs/record.md sample crates/core/sample/tests/local.rs - -', tests)


if __name__ == '__main__':
    unittest.main()
