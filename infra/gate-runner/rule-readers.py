#!/usr/bin/env python3
"""The tests that read the dispatcher rules, for a change that is rules alone.

usage: rule-readers.py <changed rule file>...

Prints one `<crate> <selector> <name>` record per reader, for
`run_declared_pins ... module`. Exits 1, saying why, when a read cannot be
placed: the gate then runs every reading crate whole, as it did before
(backlog a0d18d46). Measured on the one rules-only car of 598 (gate
ee0b5ba9, 2026-12-29): that scope ran 406 test programs for 2,084 s.

A test reads the rules when its own code, or a file its `mod` tree holds,
  names the rules directory or calls the helper that resolves it,
  names the changed file,
  names a script that reads the directory or the changed file, or
  uses an item whose text does one of those: a function, constant, type,
  impl or macro that is test code, or anything in boss-testing.
A script calls each one it names, but for a line that only prints.
Both of the last two hold through any number of steps (review 2246516e of
car 52008472, F1): a script that calls a reading script reads, and an item
that uses a reading item reads. A step nothing here can follow is refused.
A read in code that ships has no test of its own to run, so it is refused
unless the line above it says `registry path, not a read: <why>`.
"""
import collections
import functools
from pathlib import Path
import re
import subprocess
import sys

RULES = "infra/dispatcher/rules/"
DIRECTORY = re.compile(r"(?<!/api/)\bdispatcher/rules\b")
HELPER = "dispatcher_rules_dir"
NOT_A_READ = "registry path, not a read: "
# The gate names the directory to scope a change; it reads no rule, and its
# own self-test runs at every launch.
NOT_READERS = {"infra/gate.sh", "infra/gate-runner/rule-readers.py"}
# Names the files an accepted generation must hold, and runs the one its
# caller names: a list of scripts, which calls none of them.
NOT_CALLERS = {"infra/gcp/root-tree.sh"}
CFG_TEST = re.compile(r"^\s*#\[cfg\((?:test|all\(test\b.*)\)\]")


TOP_ITEM = re.compile(r"(?:pub(?:\([^)]*\))? )?(?:const |async |unsafe |extern )*(?:(?:fn|mod|struct|enum|trait|type|static|use) \w|const \w+: |impl[ <]|macro_rules! )")
# In code that ships, a path is a read only as a whole string: one inside a
# sentence is a message.
SHIPPED_PATH = re.compile(r'"[^"\s]*(?<!/api/)\bdispatcher/rules\b[^"\s]*"|\b' + HELPER + r"\(")


# The item a line stands in, when it stands in no function.
ITEM = re.compile(r"\s*(pub(?:\([^)]*\))? )?(?:unsafe )?(?:const|static(?: mut)?|struct|enum|union|type|trait) (\w+)|\s*macro_rules! (\w+)")
IMPL = re.compile(r"\s*(?:unsafe )?impl(?:<.*?>)? (?:.*\bfor )?(?:&(?:'\w+ )?(?:mut )?)?(?:dyn )?(?:\w+::)*(\w+)")
OUTER = re.compile(r"\s*(?:unsafe )?impl\b|\s*(?:pub(?:\([^)]*\))? )?(?:const |async |unsafe )*(?:fn|mod|trait) \w")


class Unplaced(Exception):
    pass


@functools.cache
def declared_types():
    declared = re.compile(r"^\s*(?:pub(?:\([^)]*\))? )?(?:struct|enum|union|type|trait) (\w+)", re.M)
    return {name for path in tracked("crates") if path.endswith(".rs") for name in declared.findall("\n".join(lines(path)))}


def tracked(*paths):
    return subprocess.run(["git", "ls-files", "--", *paths], check=True, capture_output=True, text=True).stdout.splitlines()


@functools.cache
def lines(path):
    return Path(path).read_text(errors="replace").splitlines()


def code(line, comment):
    return "" if line.lstrip().startswith(comment) else line


def words(names):
    return re.compile(r"(?<![\w.-])(?:" + "|".join(map(re.escape, sorted(names))) + r")(?![\w-])") if names else None


def only_says(line):
    """Does this shell line print a message and do nothing else? One that
    substitutes, pipes, redirects to a file or goes on may run what it names."""
    said = re.match(r"\s*(?:(?:\|\||&&) )?(?:echo|printf|say|refuse|log|warn|die) (.*)", line)
    if not said or "$(" in line or "`" in line:
        return False
    rest = re.sub(r"\"[^\"]*\"|'[^']*'", "", said.group(1))
    return not re.search(r"[;|&<>]", re.sub(r"\d?>&\d", "", rest))


def reading_scripts(changed):
    """The scripts that read the rules, and the scripts that call them."""
    files = [f for f in tracked("infra") if re.search(r"\.(sh|py)$", f)
             and not f.startswith("infra/lint/") and f not in NOT_READERS and not Path(f).name.startswith("test_")]
    text = {f: "\n".join(code(l, "#") for l in lines(f)) for f in files}
    names = words({Path(c).name for c in changed} | {Path(c).stem for c in changed})
    # A path that goes on to one rule is a read of that rule, not of all.
    whole = re.compile(DIRECTORY.pattern + r"(?!/[a-z<])")
    first = {f for f, t in text.items() if whole.search(t) or names.search(t)}
    does = {f: "\n".join(l for l in t.splitlines() if not only_says(l)) for f, t in text.items() if f not in NOT_CALLERS}
    while first:
        calls = words({Path(f).name for f in first})
        modules = "|".join(re.escape(Path(f).stem) for f in first if f.endswith(".py"))
        loads = re.compile(rf"^\s*(?:import|from) (?:{modules})\b", re.M) if modules else None
        more = {f for f, t in does.items() if f not in first and (calls.search(t) or loads and f.endswith(".py") and loads.search(t))}
        if not more:
            break
        first |= more
    return {Path(f).name for f in first}


class Source:
    """One Rust file: which of its lines are test code, and its functions."""

    def __init__(self, path):
        self.path = path
        self.crate = path.split("/")[2]
        self.root = "/".join(path.split("/")[:3])
        self.rel = path[len(self.root) + 1:]
        self.lines = lines(path)

    def in_test_module(self, at):
        # The nearest item above `at` that starts at the margin, as
        # rustfmt leaves every top-level one, is a `#[cfg(test)]` module.
        for i in range(at - 1, 0, -1):
            if TOP_ITEM.match(self.lines[i]):
                return bool(re.match(r"(?:pub(?:\([^)]*\))? )?mod \w+ \{", self.lines[i]) and CFG_TEST.match(self.lines[i - 1]))
        return False

    def _is_test_file(self):
        """Is this src/ file declared only under `#[cfg(test)]`, by itself or by a module above it?"""
        path = Path(self.path)
        while path.name not in ("lib.rs", "main.rs") and path != Path(self.root, "src"):
            name = path.parent.name if path.name == "mod.rs" else path.stem
            home = path.parent.parent if path.name == "mod.rs" else path.parent
            parents = [p for p in (home / "mod.rs", home / "lib.rs", home / "main.rs", home.with_suffix(".rs")) if p.is_file() and p != path]
            for parent in parents:
                held = parent.read_text().splitlines()
                for i, line in enumerate(held):
                    if re.match(rf"\s*(?:pub(?:\([a-z ]+\))? )?mod {name};", line):
                        above = i - 1
                        while above >= 0 and held[above].lstrip().startswith("#["):
                            if CFG_TEST.match(held[above]):
                                return True
                            above -= 1
                        path = parent
                        break
                else:
                    continue
                break
            else:
                return False
        return False

    def is_test_code(self, at):
        return self.crate == "boss-testing" or self.in_test_module(at) or self.is_test_file()

    @functools.cache
    def is_test_file(self):
        return self._is_test_file()

    def function(self, at):
        """(name, is public, line) of the function line `at` (from 1) stands
        in. One already closed above `at`, by a brace at its own margin, does
        not hold it: a constant below a test is not that test's."""
        for i in range(at - 1, -1, -1):
            m = re.match(r"(\s*)(pub(?:\([^)]*\))? )?(?:const )?(?:async )?(?:unsafe )?fn (\w+)", self.lines[i])
            closed = i < at - 1 and self.lines[i].rstrip().endswith("}")
            if m and not closed and m.group(1) + "}" not in self.lines[i + 1:at - 1]:
                return m.group(3), bool(m.group(2)), i
        return None, False, None

    def holder(self, at):
        """(name, is public) of the item line `at` (from 1) stands in, as code
        that uses the item spells it. A method is reached through a value of
        its type, and whoever makes or passes one names the type or uses an
        item that does. None for an import, whose name is matched where it
        is used."""
        name, public, here = self.function(at)
        if name:
            margin = len(self.lines[here]) - len(self.lines[here].lstrip())
            for i in range(here - 1, -1, -1):
                line = self.lines[i]
                if len(line) - len(line.lstrip()) < margin and OUTER.match(line):
                    owner = IMPL.match(line)
                    return self.type_name(owner, i) if owner else (name, public)
            return name, public
        for i in range(at - 1, -1, -1):
            line = self.lines[i]
            if re.match(r"\s*(?:pub(?:\([^)]*\))? )?use ", line):
                if ";" in "".join(self.lines[i:at - 1]):
                    continue
                return None
            if owner := IMPL.match(line):
                return self.type_name(owner, i)
            if m := ITEM.match(line):
                return m.group(2) or m.group(3), bool(m.group(1)) or bool(m.group(3))
        raise Unplaced(f"{self.path}:{at} reads the rules outside any item")

    def type_name(self, owner, at):
        name = owner.group(1)
        if name not in declared_types():
            raise Unplaced(f"{self.path}:{at + 1} reads the rules in an impl of a type that is not ours: {self.lines[at].strip()}")
        return name, True

    def test(self, at):
        """The test function line `at` stands in, if it stands in one."""
        name, _, here = self.function(at)
        above = here - 1 if name else -1
        while above >= 0 and self.lines[above].lstrip().startswith(("#[", "//")):
            if re.match(r"\s*#\[(?:tokio::)?test\b", self.lines[above]):
                return name
            above -= 1
        return None


def sites(source, needle):
    for at, line in enumerate(source.lines, 1):
        if needle.search(code(line, "//")):
            yield at


def test_roots(sources):
    """Each tests/ file that is a program, with every file its `mod` tree
    holds; and those with a module whose file is not found, which are run
    because nothing says what they read."""
    held, unread = collections.defaultdict(set), set()
    for path, source in sources.items():
        if not re.fullmatch(r"tests/[^/]+\.rs", source.rel):
            continue
        queue = [(path, Path(path).parent)]
        while queue:
            at, home = queue.pop()
            if at in held[path]:
                continue
            held[path].add(at)
            own = lines(at)
            for i, line in enumerate(own):
                # At the margin, as rustfmt leaves one: an indented `mod x;`
                # in these files is the text of a fixture.
                m = re.match(r"(?:pub(?:\([a-z ]+\))? )?mod (\w+);", line)
                if not m:
                    continue
                given = re.match(r'\s*#\[path = "([^"]+)"\]', own[i - 1]) if i else None
                if given:
                    found = [Path(at).parent / given.group(1)]
                else:
                    found = [home / f"{m.group(1)}.rs", home / m.group(1) / "mod.rs"]
                for child in found:
                    child = Path(*collapse(child.parts))
                    if child.is_file():
                        queue.append((str(child), child.parent if child.name == "mod.rs" or given else child.parent / child.stem))
                        break
                else:
                    unread.add(path)
    return held, unread


def collapse(parts):
    out = []
    for part in parts:
        if part == ".." and out:
            out.pop()
        elif part != ".":
            out.append(part)
    return out


def unit_target(source):
    """(selector, module path) of a src/ file."""
    rel = source.rel[len("src/"):]
    if rel.startswith("bin/"):
        raise Unplaced(f"{source.path}: a test inside src/bin/ is not mapped")
    parts = rel[:-3].split("/")
    if parts[-1] in ("mod", "lib", "main"):
        parts.pop()
    main = Path(source.root, "src/main.rs")
    owner = "lib"
    if rel == "main.rs" or (main.is_file() and parts and re.search(rf"^\s*(?:pub(?:\([a-z]+\))? )?mod {parts[0]};", main.read_text(), re.M)):
        owner = f"bin:{bin_name(source.root)}"
    return owner, "::".join(parts)


def bin_name(root):
    import tomllib
    doc = tomllib.loads(Path(root, "Cargo.toml").read_text())
    for target in doc.get("bin", []):
        if target.get("path") == "src/main.rs":
            return target["name"]
    return doc["package"]["name"]


def follow(sources, found):
    """Add to `found` each use of an item that reads, then each use of an
    item holding such a use, until there is no new one."""
    text = {p: "\n".join(code(l, "//") for l in s.lines) for p, s in sources.items()}
    waiting = [(p, at) for p, ats in found.items() for at in ats]
    known = {p: set(ats) for p, ats in found.items()}
    followed = set()
    while waiting:
        path, at = waiting.pop()
        source = sources[path]
        # A tests/ program runs whole, so nothing in one has to be followed;
        # and no test can use what ships by a test's name for it.
        if source.rel.startswith("tests/") or not source.is_test_code(at) or source.test(at):
            continue
        held = source.holder(at)
        if not held or held[0] == HELPER:
            continue
        name, public = held
        reach = "everywhere" if public and source.crate == "boss-testing" else source.crate if public else path
        if (reach, name) in followed:
            continue
        followed.add((reach, name))
        used = re.compile(rf"(?<![\w.]){name}\b(?!\s*:[^:])")
        renamed = re.compile(rf"\b{name}\s+as\s+(?!_\b)\w")
        inside = path[:-3] if Path(path).name not in ("mod.rs", "lib.rs", "main.rs") else str(Path(path).parent)
        for other, there in sources.items():
            if not (reach == "everywhere" or there.crate == source.crate and (public or other == path or other.startswith(inside + "/"))):
                continue
            if name not in text[other]:
                continue
            for line in sites(there, used):
                if line in known[other]:
                    continue
                if renamed.search(there.lines[line - 1]) and there.is_test_code(line) and not there.rel.startswith("tests/"):
                    raise Unplaced(f"{other}:{line} gives {name}, which reads the rules, another name")
                known[other].add(line)
                found[other].append(line)
                waiting.append((other, line))


def readers(changed):
    if not changed:
        raise Unplaced("no changed rule was named")
    for path in changed:
        if not (path.startswith(RULES) and path.endswith(".toml") and Path(path).is_file()):
            raise Unplaced(f"{path} is not a rule this tree holds (a deleted or renamed rule runs every reading crate whole)")
    sources = {p: Source(p) for p in tracked("crates") if p.endswith(".rs")}
    names = {Path(c).name for c in changed} | {Path(c).stem for c in changed}
    needle = re.compile(DIRECTORY.pattern + r"|\b" + HELPER + r"\b(?!,)|" + words(names).pattern
                        + "|" + words(reading_scripts(changed)).pattern)
    found = {p: list(sites(s, needle)) for p, s in sources.items()}
    follow(sources, found)
    roots, unread = test_roots(sources)
    records, placed = set(), set()
    for root, held in roots.items():
        hit = [p for p in held if found.get(p)]
        placed.update(hit)
        if hit or root in unread:
            records.add((sources[root].crate, "test:" + Path(root).stem, Path(root).stem))
    for path, ats in found.items():
        source = sources[path]
        if not ats or path in placed:
            continue
        if source.rel.startswith("tests/"):
            raise Unplaced(f"{path} reads the rules and no test program holds it")
        whole_file = source.rel.startswith("src/") and source.is_test_file()
        for at in ats:
            if whole_file or source.in_test_module(at):
                owner, module = unit_target(source)
                # A read inside one test is that test's; one in a helper is
                # every test's that shares the module.
                name = source.test(at)
                if not (name or module):
                    raise Unplaced(f"{path}:{at} reads the rules in a helper of the crate's root file")
                records.add((source.crate, owner, name or module + "::"))
            elif source.crate == "boss-testing" and not source.rel.startswith("src/bin/"):
                continue  # `follow` took each test that uses it
            elif NOT_A_READ in "".join(source.lines[max(0, at - 2):at - 1]):
                continue
            elif SHIPPED_PATH.search(source.lines[at - 1]):
                raise Unplaced(f"{path}:{at} reads the rules in code that ships: {source.lines[at - 1].strip()}")
    if not records:
        raise Unplaced("no reader was found, and this tree is known to hold some")
    return sorted(records)


def main():
    try:
        rows = readers(sys.argv[1:])
    except Unplaced as why:
        print(f"rule readers: {why}", file=sys.stderr)
        return 1
    print("\n".join(" ".join(row) for row in rows))
    return 0


if __name__ == "__main__":
    sys.exit(main())
