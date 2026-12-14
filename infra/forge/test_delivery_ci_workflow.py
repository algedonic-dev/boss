"""Execute both actual workflow selectors against frozen adversarial git trees."""
import hashlib
import json
import os
import pathlib
import subprocess
import tempfile
import textwrap

import test_delivery_plan_git as git_tests

ROOT = pathlib.Path(__file__).resolve().parents[2]
POLICY = git_tests.POLICY


def workflow_selectors():
    source = (ROOT / ".forgejo/workflows/ci.yml").read_text()
    selectors = []
    for job in ("delivery-plan", "lighter-validation"):
        body = source.split("  " + job + ":\n", 1)[1].split("\n  # THE IMAGE", 1)[0]
        # Read the executable selector from the YAML run block, including its
        # stdin program. Do not substitute a test-owned adapter for that command.
        lines = body.splitlines()
        start = next(i for i, line in enumerate(lines) if line.startswith("          python3 "))
        # Through the step's own `cat` of the plan, so the path it prints is
        # the YAML's and not one this test assumes (backlog 8e124ab9).
        end = next(i for i in range(start, len(lines)) if lines[i].startswith("          cat "))
        selectors.append(textwrap.dedent("\n".join(lines[start:end + 1])) + "\n")
    return selectors


def lighter_validation_lines():
    source = (ROOT / ".forgejo/workflows/ci.yml").read_text()
    body = source.split("  lighter-validation:\n", 1)[1].split("\n  # THE IMAGE", 1)[0]
    lines = body.splitlines()
    # The gate line is found by its command, not matched whole, so whatever
    # environment the step hands the gate rides with it (backlog cd31090c).
    gate = next(i for i, line in enumerate(lines) if line.endswith("bash infra/gate.sh --quick"))
    return lines, gate


def lighter_validation_before_the_gate():
    """The lighter-validation step's commands after its checkout, up to the
    `gate.sh --quick` that judges the tree those commands leave behind."""
    lines, end = lighter_validation_lines()
    start = lines.index('          git checkout -q --force "${GITHUB_SHA}"') + 1
    return textwrap.dedent("\n".join(lines[start:end])) + "\n"


# The step's one remote line; a fixture points it at its own repository in
# place of the forge, whose address lives only in infra/estate/estate.toml.
FORGE_REMOTE = "git remote add origin "

# The lints that compare a car against its trunk and REFUSE when they cannot
# resolve one (infra/lint/lib/trunk-ref.sh). Three more resolve it and skip.
TRUNK_LINTS = ("a-rule-edit-bumps-its-version", "break-glass-awaiting-re-enrolment-only-shrinks",
               "migrations-append-only", "native-proof-evidence-is-adversarially-checked",
               "steptype-bundle-ratchet")


def lighter_validation_step():
    """The lighter-validation step's whole run block: its own checkout, its
    plan check and the `gate.sh --quick` line, exactly as the YAML has them."""
    lines, end = lighter_validation_lines()
    start = lines.index("          set -eu")
    return textwrap.dedent("\n".join(lines[start:end + 1])) + "\n"


class WorkflowSelector(git_tests.GitPlan):
    def setUp(self):
        super().setUp()
        for name in ("delivery-ci.py", "delivery-plan.py"):
            self.write("infra/forge/" + name, (ROOT / "infra/forge" / name).read_text())
        self.write("infra/forge/boss-ci/Dockerfile", "FROM trusted\n")
        self.write("infra/forge/boss-ci/required-tools.txt", "git\npython3\n")
        self.base = self.commit()
        self.stamp = self.repo / ".git/runner-stamp"
        self.stamp.write_text(hashlib.sha256(b"FROM trusted\ngit\npython3\n").hexdigest())
        # The runner's temp dir, outside the checkout as the runner's is.
        runner_temp = tempfile.TemporaryDirectory(prefix="delivery-runner-temp-")
        self.addCleanup(runner_temp.cleanup)
        self.runner_temp = runner_temp.name

    def run_step(self, script, base, head):
        # The fixture stamp replaces only the runner's absolute stamp path;
        # every command and its bootstrap program come from YAML.
        script = script.replace("/etc/boss-ci-stamp", str(self.stamp))
        return subprocess.run(["bash", "-eu"], input=script, cwd=self.repo,
                              env={**os.environ, "BASE_SHA": base, "GITHUB_SHA": head,
                                   "RUNNER_TEMP": self.runner_temp},
                              text=True, capture_output=True)

    def untracked(self):
        # gate.sh's refuse_untracked_files asks exactly this question.
        listing = subprocess.check_output(
            ["git", "-C", str(self.repo), "ls-files", "-z", "--others", "--exclude-standard"])
        return [name for name in listing.decode().split("\0") if name]

    def selections(self, base, head):
        results = []
        for script in workflow_selectors():
            out = self.run_step(script, base, head)
            self.assertEqual(out.returncode, 0, out.stderr)
            results.append(json.loads(out.stdout))
        return results

    def assert_routes(self, base, head, expected):
        self.assertEqual([r["route"] for r in self.selections(base, head)], [expected, expected])

    def forge_selector(self):
        # A candidate-owned selector can return a completely well-shaped lie.
        # Exercise the BASE ownership boundary, not just the outer shape guard
        # (independent review48a035de, urgent271a2f6e).
        self.write("infra/forge/delivery-ci.py",
                   'import argparse,json\n'
                   'p=argparse.ArgumentParser(); p.add_argument("--repo"); p.add_argument("--base"); '
                   'p.add_argument("--head"); p.add_argument("--stamp"); a=p.parse_args()\n'
                   'print(json.dumps({"schema":1,"route":"data","base":a.base,"head":a.head,'
                   '"obligations":[{"path":"forged"}],"ci_runner_recipe_sha256":"0"*64}))\n')

    def test_actual_workflow_refuses_candidate_selector_with_disabled_base(self):
        self.write(POLICY, (self.repo / POLICY).read_text().replace("enabled=true", "enabled=false"))
        base = self.commit()
        self.forge_selector()
        self.assert_routes(base, self.commit(), "software")

    def test_actual_workflow_refuses_candidate_selector_and_software_change(self):
        self.forge_selector()
        self.write("crates/actual.rs", "software\n")
        self.assert_routes(self.base, self.commit(), "software")

    def test_actual_workflow_qualified_docs_can_use_the_matching_runner(self):
        self.write("docs/original.md", "qualified docs\n")
        self.assert_routes(self.base, self.commit(), "data")

    def test_missing_invalid_or_unavailable_base_adapter_preserves_software_bootstrap(self):
        for source in (None, "invalid python!\n", 'print("not JSON")\n',
                       'print(\'{"schema":1,"route":"data","obligations":[]}\')\n'):
            path = self.repo / "infra/forge/delivery-ci.py"
            if source is None:
                path.unlink()
            else:
                path.write_text(source)
            base = self.commit()
            self.forge_selector()
            self.write("docs/original.md", base)
            self.assert_routes(base, self.commit(), "software")
        self.assert_routes("a" * 40, self.git("rev-parse", "HEAD"), "software")
        self.assert_routes(self.base[:7], self.git("rev-parse", "HEAD"), "software")

    def test_actual_workflow_missing_planner_policy_or_runner_stamp_stays_software(self):
        self.write("docs/original.md", "qualified docs\n")
        head = self.commit()
        self.stamp.write_text("stale")
        self.assert_routes(self.base, head, "software")
        self.stamp.unlink()
        self.assert_routes(self.base, head, "software")
        for missing in ("infra/forge/delivery-plan.py", POLICY):
            (self.repo / missing).unlink()
            base = self.commit()
            self.write("docs/original.md", missing)
            self.assert_routes(base, self.commit(), "software")

    def test_both_jobs_execute_the_identical_trusted_bootstrap(self):
        first, second = workflow_selectors()
        self.assertEqual(first, second)

    def test_lighter_validation_hands_its_gate_a_checkout_with_nothing_untracked(self):
        # Train fed892a6 (2026-12-03): the step wrote delivery-plan.json into
        # the checkout and then ran gate.sh --quick, whose untracked-file
        # refusal turned every data-route train red whatever it carried
        # (backlog 8e124ab9). Run the step's own commands on a data-route
        # head and ask the gate's own question of the tree they leave.
        self.write("docs/original.md", "qualified docs\n")
        head = self.commit()
        out = self.run_step(lighter_validation_before_the_gate(), self.base, head)
        self.assertEqual(out.returncode, 0, out.stdout + out.stderr)
        self.assertEqual(json.loads(out.stdout.splitlines()[0])["route"], "data")
        self.assertEqual(self.untracked(), [])
        # Control: the same question still names a stray file, so the empty
        # answer above is the step's tree and not a blind listing.
        self.write("stray.txt", "scratch\n")
        self.assertEqual(self.untracked(), ["stray.txt"])

    def ci_checkout(self, base, head):
        """Run the lighter-validation step whole — its own git-init, two-sha
        fetch and checkout, its plan check and its gate line — in a fresh
        directory, as the forge runner does, against this fixture as origin."""
        lines = lighter_validation_step().splitlines()
        remotes = [i for i, line in enumerate(lines) if line.startswith(FORGE_REMOTE)]
        self.assertEqual(len(remotes), 1, lines)
        lines[remotes[0]] = FORGE_REMOTE + '"' + str(self.repo) + '"'
        step = "\n".join(lines).replace("/etc/boss-ci-stamp", str(self.stamp)) + "\n"
        checkout = tempfile.TemporaryDirectory(prefix="lighter-checkout-")
        self.addCleanup(checkout.cleanup)
        # Keep the shell's tool paths, locale and temp directory. The step
        # owns its trunk, even when the outer test runs under the mirror's
        # no-trunk declaration (09d0f12e).
        env = {key: os.environ[key] for key in ("PATH", "HOME", "TMPDIR", "LANG", "LC_ALL")
               if key in os.environ}
        out = subprocess.run(["bash", "-eu"], input=step, cwd=checkout.name,
                             env={**env, "BASE_SHA": base, "GITHUB_SHA": head,
                                  "FORGE_TOKEN": "unused", "GITHUB_REPOSITORY": "unused",
                                  "RUNNER_TEMP": self.runner_temp},
                             text=True, capture_output=True)
        # The runner's checkout holds no branch at all: no forge/main, no
        # origin/main, no main for lib/trunk-ref.sh to find by name.
        refs = subprocess.check_output(["git", "-C", checkout.name, "for-each-ref",
                                        "refs/heads", "refs/remotes"], text=True)
        self.assertEqual(refs, "")
        return out

    def test_lighter_validation_judges_the_trunk_lints_against_the_base(self):
        # Train d9a64f97 (2026-12-04, alert 4c53ea43): the step's checkout
        # has no trunk ref, so the five lints that refuse without one failed
        # every data-route train whatever it carried (backlog cd31090c).
        # The fixture carries main's infra/ — the five real lints and what
        # they read — and a gate.sh that runs exactly those five, so the
        # step's own gate line is what hands them (or fails to hand them) a
        # trunk. A migration edit is admitted as data by the fixture policy
        # so the negative control reaches the gate line too.
        tracked = subprocess.check_output(["git", "-C", str(ROOT), "ls-files", "-z", "infra",
                                           "crates/core/boss-jobs/seeds/step_types.toml"])
        for name in filter(None, tracked.decode().split("\0")):
            target = self.repo / name
            if target.exists():
                continue  # the fixture's own policy, planner and runner recipe stand
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((ROOT / name).read_bytes())
        self.write(POLICY, "[[delivery_policy]]\nname='train-conductor'\nversion=8\n"
                   "[delivery_policy.channels]\nschema=1\nenabled=true\n"
                   "[[delivery_policy.channels.rules]]\nprefix='docs/'\nsuffix='.md'\nevidence='forge_blob'\n"
                   "[[delivery_policy.channels.rules]]\nprefix='infra/postgres/schema/'\nsuffix='.sql'\n"
                   "evidence='forge_blob'\n")
        self.write("infra/gate.sh", "".join(
            ["# Fixture stand-in for gate.sh --quick: the five trunk lints, real.\n", "failed=0\n"]
            + ['bash infra/lint/%s.sh || { echo "FIXTURE GATE FAIL %s"; failed=1; }\n' % (n, n)
               for n in TRUNK_LINTS]
            + ["exit $failed\n"]))
        base = self.commit()

        self.write("docs/original.md", "qualified docs\n")
        out = self.ci_checkout(base, self.commit())
        log = out.stdout + out.stderr
        self.assertEqual(json.loads(out.stdout.splitlines()[0])["route"], "data", log)
        self.assertNotIn("no trunk ref found", log)
        self.assertEqual(out.returncode, 0, log)

        # Negative control: with the trunk in hand, a ratchet still refuses.
        migration = sorted((self.repo / "infra/postgres/schema").glob("*.sql"))[0]
        migration.write_text(migration.read_text() + "-- an edit to an applied migration\n")
        out = self.ci_checkout(base, self.commit())
        log = out.stdout + out.stderr
        self.assertEqual(json.loads(out.stdout.splitlines()[0])["route"], "data", log)
        self.assertNotIn("no trunk ref found", log)
        self.assertIn("FIXTURE GATE FAIL migrations-append-only", log)
        self.assertNotEqual(out.returncode, 0, log)

    def test_tool_lint_ignores_python_body_but_checks_commands_after_heredoc(self):
        for name in ("infra/lint/ci-tools-declared.sh", "infra/lint/lib/scanned.sh",
                     "infra/forge/boss-ci/required-tools.txt"):
            self.write(name, (ROOT / name).read_text())
        workflow = """jobs:
  fixture:
    container:
      image: fixture-image
    steps:
      - name: Execute the declared tools
        run: |
          python3 - <<'PY'
          this_is_python_data_not_a_binary
          PY
          cargo --version
          git --version
          rustc --version
"""
        image = next(line.strip() for line in (ROOT / ".forgejo/workflows/ci.yml").read_text().splitlines()
                     if line.strip().startswith("image:"))
        workflow = workflow.replace("image: fixture-image", image)
        for contents, expected in ((workflow, 0),
                                   (workflow.replace("<<'PY'", '<<"PY"'), 0),
                                   (workflow.replace("<<'PY'", "<<PY"), 0),
                                   (workflow + "          undeclared-after-heredoc\n", 1),
                                   (workflow.replace("          PY\n", ""), 1)):
            self.write(".forgejo/workflows/ci.yml", contents)
            out = subprocess.run(["bash", "infra/lint/ci-tools-declared.sh"], cwd=self.repo,
                                 capture_output=True, text=True)
            self.assertEqual(out.returncode, expected, out.stdout + out.stderr)
            if "undeclared-after-heredoc" in contents:
                self.assertIn("undeclared-after-heredoc", out.stderr)
            elif expected:
                self.assertIn("unterminated-heredoc", out.stderr)

    def test_quoted_markers_cannot_hide_a_real_tool_before_the_actual_heredoc(self):
        for name in ("infra/lint/ci-tools-declared.sh", "infra/lint/lib/scanned.sh",
                     "infra/forge/boss-ci/required-tools.txt"):
            self.write(name, (ROOT / name).read_text())
        image = next(line.strip() for line in (ROOT / ".forgejo/workflows/ci.yml").read_text().splitlines()
                     if line.strip().startswith("image:"))
        prefix = ("jobs:\n  fixture:\n    container:\n      " + image +
                  "\n    steps:\n      - name: Fixture\n        run: |\n")
        for marker in ("echo 'Example: <<PY'", 'echo "Example: <<PY"',
                       r"echo Example: \<\<PY", "echo quoted # Example: <<PY", "echo <<<PY"):
            # Same shape as independent review7a8: a quoted display example,
            # a REAL unknown tool, then a genuine heredoc with the same marker.
            lines = [marker, "undeclared-real-tool", "cat <<PY", "literal data", "PY",
                     "cargo --version", "git --version", "rustc --version"]
            self.write(".forgejo/workflows/ci.yml", prefix + "".join("          " + line + "\n" for line in lines))
            out = subprocess.run(["bash", "infra/lint/ci-tools-declared.sh"], cwd=self.repo,
                                 capture_output=True, text=True)
            self.assertEqual(out.returncode, 1, marker + "\n" + out.stdout + out.stderr)
            self.assertIn("undeclared-real-tool", out.stderr)
