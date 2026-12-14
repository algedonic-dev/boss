#!/usr/bin/env python3
"""tenant-rows.py — a tenant tree and the live export of it, compared ROW
by row rather than line by line.

    tenant-rows.py report TREE LIVE READ TAKEN
    tenant-rows.py status TREE LIVE READ
    tenant-rows.py read-files TREE READ
    tenant-rows.py export TREE LIVE READ
    tenant-rows.py plan-locations SNAPSHOT
    tenant-rows.py materialize-locations SNAPSHOT

TREE is the tenant directory publish-tenant.sh publishes, LIVE a copy of
it that `boss tenant export` has rewritten from the instance. Both read
tenant.toml and every seeds/*.toml and seeds/*.json. READ is the files
the export's report named (comma-joined): any other file was copied from
the tree and never rewritten, so it has no live side, and comparing it
would report the tree agreeing with itself — it is named NOT READ.
The classes registry accepts TOML input but exports JSON; read-files
maps that canonical export name to the tree's input, and the comparison
reads the JSON rather than the untouched TOML copy beside it.

`report` prints, per file, how its DECLARED rows (the rows the tree
names) stand live — the same, differing, or not live at all — and how
many live rows the tree does not declare, with the sha256 of the file's
live rows. For each TAKEN file (the file of a registry the publish is
told to --take) every differing row is printed field by field, `-` the
tree's value and `+` the instance's, because those `+` values are what
the take overwrites. For any other file a differing row is named, not
printed: no take, so the publish keeps the live row (insert-if-absent).

`plan-locations` prints a read-only JSON plan from a frozen snapshot of
up to 1 MiB. Supply the positively read `repo`, `live` and `seeded`
location arrays, the example reference `example_inventory` object, and
`base` from the last published snapshot. Use `base: null` only for a
known first export. An empty array represents a read with zero rows.
The result records excluded baseline identities and field-level changes.

`materialize-locations` uses the same frozen inputs and adds a candidate
location array to that plan. It takes proved live-only additions and
updates, preserves repo rows for repo-ahead changes, conflicts and
first-export ambiguity, and names missing live rows that require a deletion
decision. It prints JSON to stdout for inspection. The deployed export
still holds differing files.

`status` prints one line per declared row that is not the same live,
`<file>\\t<row>\\t<differs|absent>`, sorted — the read-back's comparison.

WHY (backlog 1610115d, review c757cf5d F2). The first cut diffed the
hand-written tree against the export's canonical rendering with git: on
the Algedonic tenant all 14 files differed on header comments and key
and row order alone, 210,105 bytes against a runner that refuses a plan
over 102,400 (OPS_OUTPUT_CAP), with the rows a take overwrites buried
in the churn. Both sides now become the same normal form first — one
line per field, `<path> = <json>`, nulls dropped (the export omits
them), an integral float read as the integer it equals (`2.0` and `2`),
a string's trailing newlines dropped (a TOML multi-line string ends in
one) — and rows are matched by identity, so what remains is a difference
in a ROW. Undeclared live rows are counted and not shown, because no
publish writes them: every door is insert-if-absent or overwrites a row
the tree DECLARES, and nothing is ever deleted (tenant_publish.rs). The
export writes the instance whole, platform rows included (classes.json:
93 live rows against 8 declared on that measurement). Their digest is
still in the bytes, so a live edit to ANY row after the approval is a
different plan.

Review 5efb93ef N1–N3 (backlog 26aab54b): grants are expanded to
(role, resource, action) before matching; a changed scope is a value,
never a new identity. Duplicate expanded identities refuse comparison.
Convergence compares only declared field paths, keeping a missing
declared field different. Undeclared live defaults do not prevent a take
from converging; a TAKEN row's plan and approval digest keep its full
live contents (review 90fa8afe F1). An empty optional list compares like
an absent field, as the export renders it, only when the other side has
no value or nested member there: a declared clear must not match live
members (the same review's F2). The one unsupported employee declaration
github_username is dropped like tenant_publish.rs::declared_changes already drops it.

A row's identity is the first IDENTITY key every declared and live row
of its table carries uniquely (qualified by `subject_kind` when it has
one), else the COMPOSITE of the identity-like keys, else the digest of
the row itself — the scheme is chosen once per table and applied to
both sides, or the two sides could not be matched. A nested list of
tables is keyed by its first unique IDENTITY key, else by position (a
workflow's steps carry no name of their own).

Exit 1, naming the file, when a file does not parse: a comparison of a
file this cannot read would read as "the instance agrees".
"""
import hashlib
import itertools
import json
import os
import sys
import tomllib

IDENTITY = ("id", "code", "slug", "kind", "name", "email", "fact_kind",
            "event_kind", "jurisdiction", "resource")
COMPOSITE = IDENTITY + ("role", "scope", "state", "subject_kind",
                        "source_table", "version", "on_event")


def scalar(value):
    return isinstance(value, (str, int)) and not isinstance(value, bool)


def canonical(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def normal(value):
    if isinstance(value, dict):
        return {k: normal(v) for k, v in value.items() if v is not None}
    if isinstance(value, list):
        return [normal(v) for v in value]
    if isinstance(value, float) and value.is_integer():
        return int(value)
    if isinstance(value, str):
        return value.rstrip("\n")
    return value


def is_table_list(value):
    return isinstance(value, list) and value and all(isinstance(v, dict) for v in value)


def by_key(key):
    def name(row):
        if not scalar(row.get(key)):
            return None
        ident = f"{key}={row[key]}"
        if key != "subject_kind" and scalar(row.get("subject_kind")):
            ident = f"subject_kind={row['subject_kind']},{ident}"
        return ident
    return name


def composite(row):
    return ",".join(f"{k}={row[k]}" for k in sorted(COMPOSITE) if scalar(row.get(k))) or None


def digest(row):
    return "#" + hashlib.sha256(canonical(row).encode()).hexdigest()[:12]


def scheme(*sides):
    """The one naming that is total and unique on every side given."""
    for name in [by_key(k) for k in IDENTITY] + [composite]:
        ok = True
        for rows in sides:
            idents = [name(r) for r in rows]
            if None in idents or len(set(idents)) != len(idents):
                ok = False
                break
        if ok:
            return name
    return digest


def lines(path, value, out):
    if isinstance(value, dict) and value:
        for key in sorted(value):
            lines(f"{path}.{key}" if path else key, value[key], out)
    elif is_table_list(value):
        name = None
        for key in IDENTITY:
            idents = [by_key(key)(r) for r in value]
            if None not in idents and len(set(idents)) == len(idents):
                name = by_key(key)
                break
        for i, row in enumerate(value):
            lines(f"{path}[{name(row) if name else i}]", row, out)
    else:
        out.append(f"{path} = {canonical(value)}")


def load(path):
    if not os.path.isfile(path):
        return None
    with open(path, "rb") as fh:
        doc = tomllib.load(fh) if path.endswith(".toml") else json.load(fh)
    # The publisher accepts [[class]] TOML as well as a JSON array;
    # export always writes the array. Compare the registry, not its codec.
    if os.path.basename(path) == "classes.toml":
        doc = doc.get("class", [])
    if os.path.basename(path) == "departments.toml":
        # A department declaration supplies these values even when omitted.
        # Compare them so retirement and order drift appear in the plan.
        if "department" in doc:
            doc["department"] = [
                {"sort_order": 0, "retired": False, **row}
                for row in doc["department"]
            ]
    # The people door explicitly drops this unsupported declaration
    # (tenant_publish.rs::declared_changes). No take can converge it.
    if os.path.basename(path) == "employees.json" and isinstance(doc, list):
        doc = [{k: v for k, v in row.items() if k != "github_username"} for row in doc]
    return normal(doc)


def expanded_grants(rows):
    """The publisher's role x resource x action product, with fixed identity.
    Scope is a value a take overwrites, never part of that identity.
    Refuse ambiguous rows rather than falling back to a whole-row digest.
    """
    expanded = []
    seen = set()
    for row in rows:
        axes = []
        for key in ("role", "resource", "action"):
            singular, plural = row.get(key), row.get(key + "s")
            if (singular is None) == (plural is None):
                raise ValueError(f"policy grant must set exactly one of {key}/{key}s")
            values = [singular] if singular is not None else plural
            if not isinstance(values, list) or not values or not all(isinstance(v, str) for v in values):
                raise ValueError(f"policy grant has invalid {key}/{key}s")
            axes.append(values)
        for role, resource, action in itertools.product(*axes):
            ident = (role, resource, action)
            if ident in seen:
                raise ValueError(f"duplicate policy identity {ident}")
            seen.add(ident)
            # Normalise only the axes. Keep every other live field in
            # the approval digest, even when the tree does not declare it.
            body = {k: v for k, v in row.items()
                    if k not in ("role", "roles", "resource", "resources", "action", "actions")}
            expanded.append({**body, "role": role, "resource": resource, "action": action})
    return expanded


def grant_identity(row):
    return ",".join(f"{key}={row[key]}" for key in ("role", "resource", "action"))


def files_of(root):
    found = set()
    if os.path.isfile(os.path.join(root, "tenant.toml")):
        found.add("tenant.toml")
    seeds = os.path.join(root, "seeds")
    if os.path.isdir(seeds):
        found |= {f"seeds/{n}" for n in os.listdir(seeds)
                  if n.endswith((".toml", ".json")) and os.path.isfile(os.path.join(seeds, n))}
    return found


def rows_of(docs, top):
    """{row identity: [line]} for a file, all sides at once. A file's
    rows are its top-level lists of tables (`[[table]]`, or a JSON file's
    bare array); everything else in it is one row named by its table."""
    out = tuple({} for _ in docs)
    tables = set()
    for side in docs:
        if isinstance(side, list):
            tables.add(top)
        elif isinstance(side, dict):
            tables |= {k for k, v in side.items() if is_table_list(v)}

    def table(side, name):
        if isinstance(side, list):
            return side if name == top and is_table_list(side) else []
        if isinstance(side, dict):
            value = side.get(name)
            return value if is_table_list(value) else []
        return []

    for name in sorted(tables):
        sides = [table(doc, name) for doc in docs]
        if name == "grants":
            sides = [expanded_grants(rows) for rows in sides]
            namer = grant_identity
        else:
            namer = scheme(*[s for s in sides if s])
        for i, rows in enumerate(sides):
            for row in rows:
                ident = f"{name}[{namer(row)}]"
                body = []
                lines("", row, body)
                out[i][ident] = body
    # The rest of a dict-shaped file (tenant.toml's [meta], [modules]) is
    # one row per top-level key.
    for i, side in enumerate(docs):
        if isinstance(side, dict):
            for key, value in side.items():
                if key in tables:
                    continue
                body = []
                lines("", value, body)
                out[i][key] = body
    return out


def toml_classes_input(root):
    """One decision for the live comparison and the shell's READ mapping."""
    return (os.path.isfile(os.path.join(root, "seeds/classes.toml"))
            and not os.path.isfile(os.path.join(root, "seeds/classes.json")))


def compare(tree_root, live_root):
    """[(file, tree rows, live rows)] over every file either side has."""
    result = []
    paths = files_of(tree_root) | files_of(live_root)
    toml_classes = toml_classes_input(tree_root)
    if toml_classes:
        paths.discard("seeds/classes.json")
    for rel in sorted(paths):
        top = os.path.splitext(os.path.basename(rel))[0]
        try:
            live_rel = rel
            if toml_classes and rel == "seeds/classes.toml":
                # The TOML beside the JSON is the untouched bootstrap copy,
                # not a live read. An absent export must not agree with itself.
                live_rel = "seeds/classes.json"
            pair = (load(os.path.join(tree_root, rel)), load(os.path.join(live_root, live_rel)))
            tree, live = rows_of(pair, top)
        except (OSError, ValueError, tomllib.TOMLDecodeError) as err:
            raise SystemExit(f"tenant-rows: cannot read {rel}: {err}")
        result.append((rel, tree, live))
    return result


def state(tree, live, ident, declared_only=True):
    if ident not in live:
        return "absent"
    want, have = compared_lines(tree[ident], live[ident], declared_only)
    return "same" if want == have else "differs"


def compared_lines(tree, live, declared_only, *, previously_declared=()):
    # Keep clears until BOTH sides are known (review 90fa8afe F2).
    # A list the export omits is empty, but a live table member occupies
    # its container even though its flattened path is a descendant.
    def path(line):
        return line.split(" = ", 1)[0]

    def present(field, paths):
        return any(p == field or p.startswith(field + ".") or p.startswith(field + "[")
                   for p in paths)

    tree_paths, live_paths = ({path(line) for line in side} for side in (tree, live))
    want = {line for line in tree if not (line.endswith(" = []")
                                        and not present(path(line), live_paths))}
    have = {line for line in live if not (line.endswith(" = []")
                                        and not present(path(line), tree_paths))}
    # Only convergence ignores undeclared defaults. A taken row's PLAN
    # must name the full live contents the take overwrites (F1), not
    # silently discard a field or an extra nested member.
    if declared_only:
        tree_paths.update(path(line) for line in previously_declared)
        have = {line for line in have if path(line) in tree_paths}
    return want, have


def three_way_rows(base, repo, live, top):
    """Classify differing rows in three parsed versions of one registry.

    Q2 of design 77e36e73: repo-only changes and conflicts keep the repo
    value. Include all three values as field lines for a later plan to
    explain the decision. None as the base means no publish base is
    known; pass an empty document for a known base without this file.
    Inputs must have the shape returned by load(), including its
    per-file adjustments. A repo-only removal has no repo value and a
    later plan must handle it separately from a publish take.
    The caller still has to establish ownership and a successful live
    read before it can act on any result.
    """
    def same(left, right, *, declared_only=False, previously_declared=()):
        if left is None or right is None:
            return left is right
        want, have = compared_lines(left, right, declared_only,
                                    previously_declared=previously_declared)
        return want == have

    bases, repos, lives = rows_of(tuple(map(normal, (base, repo, live))), top)
    changes = {}
    for ident in sorted(repos.keys() | lives.keys()):
        before, declared, observed = bases.get(ident), repos.get(ident), lives.get(ident)
        # Match publisher convergence for instance defaults. Keep fields
        # removed from the repo visible when the base declared them.
        if same(declared, observed, declared_only=True, previously_declared=before or ()):
            continue
        if base is None:
            kind = "ambiguous"
        elif same(before, observed, declared_only=True):
            kind = "repo-only"
        elif same(before, declared):
            kind = "live-only"
        else:
            kind = "conflict"
        changes[ident] = {
            "kind": kind,
            "base": sorted(before) if before is not None else None,
            "repo": sorted(declared) if declared is not None else None,
            "live": sorted(observed) if observed is not None else None,
        }
    return changes


def read_files(tree_root, read):
    """Map the export's canonical class filename to the publisher's input."""
    if ("seeds/classes.json" in read
            and toml_classes_input(tree_root)):
        return (read - {"seeds/classes.json"}) | {"seeds/classes.toml"}
    return read


def live_digest(live):
    text = "".join(f"{ident}{line}\n" for ident in sorted(live) for line in live[ident])
    return hashlib.sha256(text.encode()).hexdigest()


def report(tree_root, live_root, read, taken):
    read = read_files(tree_root, read)
    for rel, tree, live in compare(tree_root, live_root):
        if rel not in read:
            print(f"{rel}: NOT READ — boss tenant export has no read of this file's "
                  f"registry, so this plan neither shows nor guards its live rows; "
                  f"no take may name it, and the publish inserts what the instance lacks")
            continue
        states = {i: state(tree, live, i, declared_only=rel not in taken) for i in sorted(tree)}
        differ = [i for i, s in states.items() if s == "differs"]
        absent = [i for i, s in states.items() if s == "absent"]
        undeclared = len(set(live) - set(tree))
        mark = " (TAKEN)" if rel in taken else ""
        print(f"{rel}{mark}: {len(tree)} declared row(s) — "
              f"{len(tree) - len(differ) - len(absent)} the same live, {len(differ)} differ, "
              f"{len(absent)} not live; {undeclared} live row(s) the tree does not declare "
              f"(no publish writes them: counted, not shown); live rows sha256 {live_digest(live)}")
        if absent:
            print(f"  not live, the publish inserts: {', '.join(absent)}")
        if differ and rel not in taken:
            print(f"  differ, the publish keeps the live row (not taken): {', '.join(differ)}")
        if differ and rel in taken:
            for ident in differ:
                print(f"  OVERWRITTEN {ident} — a - line is the tree, a + line is the instance now:")
                t, l = compared_lines(tree[ident], live[ident], declared_only=False)
                for line in sorted(t - l):
                    print(f"    - {line}")
                for line in sorted(l - t):
                    print(f"    + {line}")


def status(tree_root, live_root, read):
    read = read_files(tree_root, read)
    for rel, tree, live in compare(tree_root, live_root):
        if rel not in read:
            continue
        for ident in sorted(tree):
            s = state(tree, live, ident)
            if s != "same":
                print(f"{rel}\t{ident}\t{s}")


NAMED = 20


def location_values(rows):
    if not isinstance(rows, list):
        raise ValueError("expected a location row list")
    values = {}
    for row in rows:
        ident = row.get("id") if isinstance(row, dict) else None
        if not isinstance(ident, str) or not ident.strip() or ident in values:
            raise ValueError("missing or duplicate location identity")
        if ident.endswith("\n"):
            raise ValueError("a location identity cannot end in a newline")
        # Q2's generic row comparer treats subject_kind as an identity
        # prefix. Location has one identity, its id, on all three sides.
        if "subject_kind" in row:
            raise ValueError("a location row cannot declare subject_kind")
        # Compare the full value. The publish convergence reader may
        # disregard extra live fields, which could be a tenant edit here.
        values[ident] = canonical(normal(row))
    return values


def unchanged_platform_location_ids(declared, live, seeded, example_inventory):
    """Q1 comparison for use once the export has a trusted seeded reference.

    The inputs are positively read location lists and the complete result
    of example-reference-rows.sh seeds. An example ID is never suppressed
    here, even if it also occurs in the seeded reference. Nothing in this
    comparison can authorize adoption of a file.
    """
    example_ids = example_inventory.get("locations") if isinstance(example_inventory, dict) else None
    if not isinstance(example_ids, list) or not example_ids or not all(
        isinstance(ident, str) and ident.strip() for ident in example_ids
    ):
        raise ValueError("the example reference inventory has no complete location ID set")

    tree_rows, live_rows, seed_rows = map(location_values, (declared, live, seeded))
    candidates = (live_rows.keys() & seed_rows.keys()) - tree_rows.keys() - set(example_ids)
    return sorted(
        ident for ident in candidates
        if live_rows[ident] == seed_rows[ident]
    )


def read_location_snapshot(path):
    limit = 1024 * 1024
    with open(path, "rb") as source:
        body = source.read(limit + 1)
    if len(body) > limit:
        raise ValueError("location snapshot exceeds 1 MiB")

    snapshot = json.loads(body)
    inputs = ("base", "repo", "live", "seeded", "example_inventory")
    if not isinstance(snapshot, dict) or snapshot.keys() != set(inputs):
        raise ValueError("location snapshot requires base, repo, live, seeded and example_inventory")
    return tuple(snapshot[key] for key in inputs)


def location_plan(base, repo, live, seeded, example_inventory):
    """Compose the location comparisons from explicit frozen reads (77e36e73 Q1/Q2)."""
    # A published declaration remains material when the repo removes it.
    # Compare that removal against the live row even if it is still seeded.
    previously_declared = location_values(base) if base is not None else {}
    candidates = unchanged_platform_location_ids(repo, live, seeded, normal(example_inventory))
    excluded = set(candidates) - previously_declared.keys()
    visible = [row for row in live if row["id"] not in excluded]
    return {
        "changes": three_way_rows(base, repo, visible, "locations"),
        "excluded_baseline_ids": sorted(excluded),
    }


def materialize_locations(base, repo, live, seeded, example_inventory):
    plan = location_plan(base, repo, live, seeded, example_inventory)

    def change(row):
        return plan["changes"].get(f"locations[id={row['id']}]", {})

    # Use the original values for both materialized sides. Normalization
    # judges changes but must not rewrite fields the repository kept.
    rows = {row["id"]: row for row in repo}
    adopted = {
        row["id"]: row for row in live if change(row).get("kind") == "live-only"
    }
    held_absent = [
        ident for ident, row in rows.items()
        if (decision := change(row)).get("kind") == "live-only" and decision["live"] is None
    ]
    rows.update(adopted)
    return {
        **plan,
        "adopted_ids": sorted(adopted),
        "held_absent_ids": sorted(held_absent),
        "rows": [rows[ident] for ident in sorted(rows)],
    }


def named(idents):
    """At most NAMED identities, then a count: a record bounded by the
    number of rows is never written whole (builder rule 21.1)."""
    shown = ", ".join(idents[:NAMED])
    rest = len(idents) - NAMED
    return f"{shown}, and {rest} more" if rest > 0 else shown


def export(tree_root, live_root, read):
    """One line per READ file whose rows differ in either direction,
    `<adopt|held>\\t<file>\\t<what differs>`, sorted by file. Nothing
    printed is an instance that agrees with the tree row by row.

    THE SAME JUDGEMENT AS THE PUBLISH PLAN (design 77e36e73 decision 4):
    a declared row is the same live exactly when `status` would say so,
    so an export and a publish plan never disagree about whether a row
    differs. On top of that, a live row the tree does not declare is a
    difference here — it is what the export exists to bring back.

    `held` keeps the tree's file and names every reason it cannot take
    the export's bytes. `adopt` would name a file (its live spelling)
    export-tenant.sh takes the export's bytes for — and today no file
    can be adopted, because a difference of any kind needs an input this
    tree does not have (review ab386e53 on car 4739d541, which found the
    first cut adopting the platform's own default locations and
    overwriting a row the repo had moved on since the publish):

    - an UNDECLARED live row may be the platform's, not the tenant's —
      loc-hq, loc-field-default and loc-remote-default are seeded on
      every instance. Q1 of design 77e36e73 drops an unchanged baseline
      row, with the baseline set derived from the source
      example-reference-rows.sh reads; that filter is car (b) of the
      design, so ownership is unknown here and the file is held.
    - a declared row that DIFFERS live may be the repo's edit since the
      last publish, not the instance's. Q2 keeps the repo row unless the
      tenant main sha of the last publish proves only the instance
      moved; the publish stamp records no such sha yet (car a), so the
      row is ambiguous and the file is held — the machine never replaces
      a line a person wrote.
    - a declared row the instance does not hold: a publish would INSERT
      it, so the repo is ahead there, and the rewrite would delete it.
    - classes declared in TOML, which the export renders as JSON beside
      them: adopting would leave two files for one registry.

    Cars (a) and (b) give this judge its two inputs, each with its own
    fixture, and only then can a file be adopted; the accepted car order
    puts them before the verb, and this slice stays inert until then."""
    read = read_files(tree_root, read)
    toml_classes = toml_classes_input(tree_root)
    for rel, tree, live in compare(tree_root, live_root):
        if rel not in read:
            continue
        states = {i: state(tree, live, i) for i in sorted(tree)}
        differ = [i for i, s in states.items() if s == "differs"]
        absent = [i for i, s in states.items() if s == "absent"]
        undeclared = sorted(set(live) - set(tree))
        if not (differ or absent or undeclared):
            continue
        live_rel = "seeds/classes.json" if toml_classes and rel == "seeds/classes.toml" else rel
        why = []
        if absent:
            why.append(f"declares {len(absent)} row(s) the instance does not hold "
                       f"({named(absent)}) — a publish inserts them, so the repo is ahead "
                       f"there and the export's rewrite would delete them")
        if differ:
            why.append(f"{len(differ)} declared row(s) differ live ({named(differ)}) — "
                       f"no publish base is recorded (design 77e36e73 car a), so the "
                       f"repo's edit cannot be told from the instance's, and the repo "
                       f"row is kept")
        if undeclared:
            why.append(f"{len(undeclared)} live row(s) the tree does not declare "
                       f"({named(undeclared)}) — the platform-baseline filter (car b) "
                       f"is not built, so a platform default cannot be told from a "
                       f"tenant row")
        if live_rel != rel:
            why.append(f"the tree declares these rows in {rel} and the export renders "
                       f"{live_rel} — adopting it would leave two files for one registry")
        print(f"held\t{rel}\t{'; '.join(why)}; not exported")


def files(csv):
    return {f for f in csv.split(",") if f}


def main(argv):
    if len(argv) == 4 and argv[1] == "read-files":
        print(",".join(sorted(read_files(argv[2], files(argv[3])))))
        return 0
    if len(argv) == 6 and argv[1] == "report":
        report(argv[2], argv[3], files(argv[4]), files(argv[5]))
        return 0
    if len(argv) == 5 and argv[1] == "status":
        status(argv[2], argv[3], files(argv[4]))
        return 0
    if len(argv) == 5 and argv[1] == "export":
        export(argv[2], argv[3], files(argv[4]))
        return 0
    location_commands = {
        "plan-locations": location_plan,
        "materialize-locations": materialize_locations,
    }
    if len(argv) == 3 and argv[1] in location_commands:
        try:
            snapshot = read_location_snapshot(argv[2])
            print(canonical(location_commands[argv[1]](*snapshot)))
        except (OSError, ValueError, RecursionError) as error:
            print(f"{argv[1]}: {error}", file=sys.stderr)
            return 2
        return 0
    print("usage: tenant-rows.py report TREE LIVE READ TAKEN | status TREE LIVE READ "
          "| export TREE LIVE READ | plan-locations SNAPSHOT | materialize-locations SNAPSHOT "
          "(READ and TAKEN: comma-joined tenant-relative files)", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
