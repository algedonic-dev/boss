//! The rust gate has ONE definition: `infra/gate.sh`.
//!
//! On the 2026-08-10 train (PR #226) the gate's definition lived twice —
//! once in `.github/workflows/ci.yml`, once in whatever the agent ran
//! locally before pushing a car — and drifted twice in one day: a car
//! gated with named test files missed a lib-suite pin, and a car gated
//! with full crate suites missed a shell lint only CI ran. CLAUDE.md
//! §9a: collapse the pair, and pin what cannot collapse.
//!
//! The collapse: the gate runner (`infra/gate-runner/run.sh`) invokes
//! `infra/gate.sh` for every car and — since 2026-09-13, design 128b5496
//! — for every train, so a gate and a local run are the same definition.
//! The CI workflow's `test` job used to be the train's copy of it; that
//! job is gone. What cannot collapse is pinned here:
//! - the runner must actually call the script, and the workflow must
//!   not grow a second inline definition (a `test` job or a
//!   `run: infra/lint/...` line is the pair reopening);
//! - the script must keep covering the checks the gate exists to run —
//!   a trimmed roster is exactly the under-covering gate that let both
//!   #226 failures through.
//!
//! The GitHub workflow (`.github/workflows/ci.yml`) was deleted on
//! 2026-09-08 (design 7b59af2c) and came back on backlog 2328c95e,
//! because a public green that compiled nothing read as a green gate.
//! It runs this script in full on the public mirror and gates nothing;
//! its pins live in `the_mirror_runs_the_one_gate.rs`.
//!
//! Every test names the offending entry when it fails.

use boss_testing::{TREE_WIDE_FILE_PATTERN, repo_root, tree_wide_pattern};

/// A `tests/` file's tree-wide marker, as infra/gate.sh runs the pins by
/// it — read, never spelled here (backlog 07ad55b3).
fn tree_wide_file_marker() -> regex::Regex {
    regex::Regex::new(&tree_wide_pattern(TREE_WIDE_FILE_PATTERN))
        .expect("TREE_WIDE_FILE_PATTERN in infra/gate.sh is a regex")
}

fn read(rel: &str) -> String {
    let path = repo_root().join(rel);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// `bash infra/gate.sh <args>` in this tree, READABLE BY WHATEVER UID
/// RUNS THE TEST.
///
/// WHY, measured on 2026-09-11 (packet `b048c511`). Since that day the
/// gate runs as uid 65534 and every builder brief says to verify work
/// under `setpriv --reuid=65534`. The dev pod's checkout is root-owned
/// (`drwxrwsr-x root 1500`), so since git 2.35.2 every git command run
/// by any other uid refuses it:
///
///     fatal: detected dubious ownership in repository at '/work/boss'
///
/// `--auto` derives its scope from git, so the refusal became "found no
/// change at all against HEAD~1" and the gate declined before the poll
/// this file tests could happen: 12 of 13 as 65534, 13 of 13 as root.
/// A test ABOUT the gate that cannot pass the verification step the
/// gate itself demands leaves a builder choosing between ignoring a red
/// and stopping, which is the whole packet.
///
/// The fix is git's own env-var config channel, and it reaches every
/// git in the child tree rather than only gate.sh's own calls —
/// measured as 65534 in this tree: `--roster` and `--self-test` make 3
/// git calls each (trunk-candidate `rev-parse`, discarded in those
/// modes), `--quick` makes 223 of which 34 hit the refusal, and without
/// this env `--quick` exits 1 naming three pre-flight lints that read
/// history — `migrations-append-only`, `no-secrets`,
/// `steptype-bundle-ratchet` — while the receipt's `rev-parse HEAD`
/// degrades to `"head": "unknown"`. With the env supplied, the same
/// `--quick` as 65534 exits 0 and no ownership refusal is left.
///
/// SCOPED TO THE RESOLVED `repo_root()`, never `*`: blessing one known
/// path is a statement about this checkout, while a wildcard would bless
/// every repository a test ever reaches — including the throwaway clones
/// the sibling suites build.
///
/// Appended AFTER whatever `GIT_CONFIG_*` entries the parent already
/// exports, the way `boss-cli`'s `git_auth::apply_at` does, because
/// `infra/cluster/manifests/boss-dev.yaml` uses slot 0 for the forge
/// credential helper: a flat `GIT_CONFIG_COUNT=1` here would silently
/// take that helper away from the child.
///
/// WHY `safe.directory` IS RIGHT HERE AND WRONG IN
/// `infra/forge/delete-orphan-object.sh`, which rejected it by name and
/// drops to the tree's owner instead: that verb runs as root inside
/// somebody else's clone, and a root WRITE there leaves root-owned
/// objects that break the owner's later pulls — silencing the ownership
/// check would buy its read at the price of making that hazard reachable
/// by the next edit. Nothing in this direction writes: `--auto` diffs,
/// the receipt reads `HEAD`, the lints read history. That is the same
/// distinction `infra/forge/publish-github-pr.sh` drew when it DID
/// accept `safe.directory` for its fetch. Do not "tidy" this into a
/// wildcard, and do not copy it to a path that writes.
fn gate_cmd(args: &[&str]) -> std::process::Command {
    let root = repo_root();
    let slot = std::env::var("GIT_CONFIG_COUNT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut cmd = std::process::Command::new("bash");
    cmd.arg(root.join("infra/gate.sh"))
        .args(args)
        .env("GIT_CONFIG_COUNT", (slot + 1).to_string())
        .env(format!("GIT_CONFIG_KEY_{slot}"), "safe.directory")
        .env(format!("GIT_CONFIG_VALUE_{slot}"), &root)
        .env("BOSS_GATE_RECEIPT", nested_receipt())
        .current_dir(&root);
    cmd
}

// Each nested invocation owns its evidence, including simultaneous tests.
// Inheriting the runner's path overwrote its receipt with fixture refusals
// (a546e5fa). Callers reading a specific receipt may override this default.
fn nested_receipt() -> std::path::PathBuf {
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    boss_testing::scratch_dir(&format!(
        "nested-gate-receipt-{:?}-{at}",
        std::thread::current().id()
    ))
    .join("receipt.json")
}

#[test]
fn nested_gate_refusals_preserve_the_enclosing_receipt() {
    // Run real fixtures in child test processes, preserving their original
    // assertions without mutating the parent process's environment.
    let dir = boss_testing::scratch_dir("nested-gate-parent-receipt");
    let parent = dir.join("parent.json");
    let sentinel = "parent-gate-must-retain-this\n";
    for fixture in [
        "the_gate_rechecks_headroom_as_the_run_proceeds",
        "the_gate_refuses_to_run_without_headroom",
        "the_receipt_times_every_check",
    ] {
        boss_testing::write_file(&parent, sentinel);
        let out = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", fixture, "--nocapture"])
            .env("BOSS_GATE_RECEIPT", &parent)
            .output()
            .expect("run the nested gate fixture");
        assert!(
            out.status.success(),
            "{fixture} failed: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("1 passed"),
            "the exact fixture must run, rather than silently select no test"
        );
        assert_eq!(
            std::fs::read_to_string(&parent).expect("parent receipt"),
            sentinel,
            "{fixture} must never replace the enclosing gate's evidence"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Since 2026-09-13 (design 128b5496) the workflow has NO `test` job:
/// the Rust checks run as the train's cluster gate-run, which is
/// `infra/gate-runner/run.sh` invoking `infra/gate.sh` — the same one
/// definition every car's gate runs. What the workflow must not do is
/// grow the second definition back: no `test` job, no inline cargo or
/// lint invocation anywhere in it.
fn forge_workflow() -> String {
    read(".forgejo/workflows/ci.yml")
}

/// The gate runner — the thing that now judges a train's Rust — runs
/// the script, not a copy of its checks.
#[test]
fn the_gate_runner_invokes_the_gate_script() {
    let run = read("infra/gate-runner/run.sh");
    assert!(
        run.contains("./infra/gate.sh"),
        "infra/gate-runner/run.sh does not invoke infra/gate.sh — the runner that gates \
         every car and every train has forked away from the gate's definition"
    );
}

#[test]
fn the_forge_workflow_carries_no_second_definition_of_the_gate() {
    let ci = forge_workflow();
    assert!(
        !ci.contains("\n  test:") && !ci.contains("\n  fast:"),
        ".forgejo/workflows/ci.yml has a test or fast job again — the Rust checks run as \
         the train's cluster gate (128b5496); a second run of them here is the pair reopening"
    );
    let inline_checks = [
        "run: cargo clippy",
        "run: cargo test",
        "run: cargo build",
        "run: cargo fmt",
        "run: infra/lint/",
        "run: infra/gate.sh",
    ];
    for needle in inline_checks {
        assert!(
            !ci.contains(needle),
            ".forgejo/workflows/ci.yml inlines `{needle}` — the gate has two definitions \
             again; the checks live in infra/gate.sh, run by the gate runner"
        );
    }
}

/// The forge's `web` job runs only what the train's gate may skip on
/// the same assembled tree (backlog 81ee98b3).
///
/// The conductor gates every train branch with `--auto`
/// (train/conductor.rs `render_job(.., "--auto")`) and merges no train
/// without that verdict (`BOSS_TRAIN_GATE_REQUIRED=1`). In `--auto`,
/// gate.sh runs `svelte-check` on every tree — a top-level `check`, no
/// condition around it — so a typecheck in the workflow is the same
/// check run twice, serially, after the image build. The rest of the web
/// phase sat behind `web_touched`, which read only apps/web,
/// apps/simulator and libs/web-kit while the specs also read files from
/// infra/step-plugins, infra/estate and docs/: a train that changed only
/// those was judged by the forge's run of them and by nothing else. Since
/// a244c6e7 the unit suites run on every tree and `web_touched` is derived
/// from what the build and mocked specs read (web-suite-reads.ts), so on
/// the same tree the kept steps below are the train gate's checks run a
/// second time, in series.
///
/// SO THEY RUN ONLY ON A NEW RUNNER RECIPE (the rest of 81ee98b3,
/// 2026-10-20). They are not deleted, because one thing differs between
/// the lanes: the forge job runs in the image built from the train's own
/// infra/forge/boss-ci/, while the cluster gate runs the boss-ci:rust1.96
/// it pulled at launch. On a train that changes that recipe, the forge's
/// run is the only proof that the new image still runs bun, the browser
/// and the suite; on every other train it proves nothing the gate did not.
/// So each kept step must be present, unguarded by anything else, and
/// guarded by exactly [`ON_A_NEW_RECIPE`] — deleted, it loses the one
/// proof; unguarded, it is the serial duplicate again. The recipe step's
/// answer is pinned by EXECUTING it, in
/// the_forge_web_job_runs_on_a_new_recipe.rs, and that the gate lane pays
/// for what these steps no longer run is web-ci-coverage.ts's question.
///
/// It did not, at first (backlog 25a20d02, measured by mutation in
/// review run 57a5c8d6): `run: bun run test:unit` is spelled twice in the
/// workflow, so deleting apps/web's Unit tests step left the web-kit one
/// to satisfy it; wrapping the svelte-check line in an `if … fi` left a
/// line that still STARTED with the check; and a step spelled
/// `bunx svelte-check` passed the no-duplicate half. So each kept step
/// is now matched by its directory as well as its command, and by its
/// guard (none but the recipe's since 81ee98b3 closed);
/// the check must sit outside every `if … fi`; and a duplicate is any
/// invocation of svelte-check, by name or through a package.json script
/// that reaches it. `the_forge_web_job_pin_refuses_what_its_review_measured`
/// replays those mutations so the pin cannot weaken back silently.
#[test]
fn the_forge_web_job_runs_only_what_the_train_gate_may_skip() {
    let ci = forge_workflow();
    let gate = read("infra/gate.sh");
    let web_package = read("apps/web/package.json");
    if let Err(why) = svelte_check_runs_at_top_level(&gate) {
        panic!(
            "infra/gate.sh no longer runs svelte-check unconditionally ({why}) — the forge's \
             web job dropped its typecheck because the train's --auto gate always ran it \
             (81ee98b3); put the typecheck back in .forgejo/workflows/ci.yml or the check \
             back at top level"
        );
    }
    let duplicates = typecheck_invocations(&ci, &web_package);
    assert!(
        duplicates.is_empty(),
        ".forgejo/workflows/ci.yml runs svelte-check again — the train's gate runs it on the \
         identical tree on every train, so this is a serial duplicate: {duplicates:?}"
    );
    let off = kept_web_steps_off_the_recipe(&ci);
    assert!(
        off.is_empty(),
        ".forgejo/workflows/ci.yml's web job: {off:?} — each kept step runs only when the \
         train changes infra/forge/boss-ci/ (`if: {ON_A_NEW_RECIPE}`, after the unguarded \
         `recipe` step): deleted, nothing proves a new runner image still runs the web suite; \
         unguarded, it re-runs the train gate's checks in series on every train (81ee98b3)"
    );
}

/// The guard on every kept step: the `recipe` step's answer, so that
/// anything but an explicit `no` (a failed read included) runs them.
const ON_A_NEW_RECIPE: &str = "steps.recipe.outputs.changed != 'no'";

/// The steps the forge's web job keeps, as (working-directory, run).
/// The directory is half the identity: `bun run test:unit` is two
/// different suites in libs/web-kit and apps/web. The install is here
/// because, guarded or not, it is minutes of a fresh container's track
/// time spent on steps that will not run.
const KEPT_WEB_STEPS: [(&str, &str); 5] = [
    (
        "apps/web",
        "PUPPETEER_SKIP_DOWNLOAD=1 bun install --frozen-lockfile",
    ),
    ("libs/web-kit", "bun run test:unit"),
    ("apps/web", "bun run test:unit"),
    ("apps/web", "bun run build"),
    ("apps/web", "bun run test:mocked"),
];

/// One step of a workflow job, as much of it as the pin reads: its id,
/// where it runs, its one-line `run:`, its `if:`, and whether a failure
/// would not count (`continue-on-error: true`).
#[derive(Debug, Default)]
struct WorkflowStep {
    id: Option<String>,
    working_directory: Option<String>,
    run: Option<String>,
    condition: Option<String>,
    tolerated: bool,
}

/// The steps of job `job` in a workflow, read line by line: the job runs
/// from its `  <job>:` key to the next two-space key, and a step starts
/// at each `- ` item. Enough YAML for this file's shape, and no more.
fn job_steps(ci: &str, job: &str) -> Vec<WorkflowStep> {
    let header = format!("  {job}:");
    let next_key = |l: &&str| {
        let bare = l.trim_start_matches(' ');
        let indent = l.len() - bare.len();
        indent <= 2 && !bare.is_empty() && !bare.starts_with('#')
    };
    ci.lines()
        .skip_while(|l| *l != header)
        .skip(1)
        .take_while(|l| !next_key(l))
        .map(str::trim)
        .fold(Vec::new(), |mut steps: Vec<WorkflowStep>, line| {
            let field = match line.strip_prefix("- ") {
                Some(rest) => {
                    steps.push(WorkflowStep::default());
                    rest
                }
                None => line,
            };
            if let Some(step) = steps.last_mut() {
                let value = |key: &str| field.strip_prefix(key).map(|v| v.trim().to_string());
                if let Some(dir) = value("working-directory:") {
                    step.working_directory = Some(dir);
                } else if let Some(run) = value("run:") {
                    step.run = Some(run);
                } else if let Some(id) = value("id:") {
                    step.id = Some(id);
                } else if let Some(condition) = value("if:") {
                    step.condition = Some(condition);
                } else if value("continue-on-error:").as_deref() == Some("true") {
                    step.tolerated = true;
                }
            }
            steps
        })
}

/// What is wrong with the web job's kept steps, one entry per fault:
/// the `recipe` step missing, guarded, tolerated or after a kept step,
/// and each kept step that is absent from its own directory or not
/// guarded by exactly [`ON_A_NEW_RECIPE`] (with a failure that counts).
fn kept_web_steps_off_the_recipe(ci: &str) -> Vec<String> {
    let steps = job_steps(ci, "web");
    let recipe = steps.iter().position(|s| s.id.as_deref() == Some("recipe"));
    let recipe_faults = match recipe.map(|at| (at, &steps[at])) {
        None => vec!["no step with `id: recipe`".to_string()],
        Some((_, s)) if s.condition.is_some() || s.tolerated => {
            vec!["the recipe step is itself conditional or failure-tolerant".to_string()]
        }
        Some(_) => Vec::new(),
    };
    let kept_faults = KEPT_WEB_STEPS.iter().filter_map(|(dir, run)| {
        let found = steps.iter().enumerate().find(|(_, s)| {
            s.working_directory.as_deref() == Some(*dir) && s.run.as_deref() == Some(*run)
        });
        match found {
            None => Some(format!("{dir}: {run} is gone")),
            Some((_, s)) if s.condition.as_deref() != Some(ON_A_NEW_RECIPE) || s.tolerated => {
                Some(format!(
                    "{dir}: {run} runs on `{}`{}",
                    s.condition.as_deref().unwrap_or("every train"),
                    if s.tolerated {
                        ", failure tolerated"
                    } else {
                        ""
                    }
                ))
            }
            Some((at, _)) if recipe.is_some_and(|r| r > at) => {
                Some(format!("{dir}: {run} runs before the recipe step answers"))
            }
            Some(_) => None,
        }
    });
    recipe_faults.into_iter().chain(kept_faults).collect()
}

/// Whether gate.sh's `check "svelte-check"` runs on every tree: written
/// at column 0, outside every `if … fi`, and not the tail of a command
/// continued from the line above (`&&`, `||`, `|`, `\`).
///
/// The `if`/`fi` depth is counted over the whole script, skipping
/// comments and heredoc bodies, and must come back to zero at the end:
/// a count that does not balance is a script this reader cannot follow,
/// and it says so rather than answering (a pin that guesses is how this
/// one first passed a wrapped check).
fn svelte_check_runs_at_top_level(gate: &str) -> Result<(), String> {
    fn starts_with_word(text: &str, word: &str) -> bool {
        text.strip_prefix(word)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([' ', ';', ')', '|', '>', '&']))
    }
    fn heredoc_tag(line: &str) -> Option<String> {
        let at = line.find("<<")?;
        let rest = &line[at + 2..];
        if rest.starts_with('<') {
            return None; // a here-string, `<<<`, has no body
        }
        let tag: String = rest
            .trim_start_matches('-')
            .trim_start()
            .trim_start_matches(['\'', '"'])
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        (!tag.is_empty()).then_some(tag)
    }
    struct Walk {
        depth: i64,
        heredoc: Option<String>,
        continued: bool,
        found: Option<(usize, i64, bool)>,
    }
    let walk = gate.lines().enumerate().try_fold(
        Walk {
            depth: 0,
            heredoc: None,
            continued: false,
            found: None,
        },
        |mut w, (n, line)| {
            if let Some(tag) = &w.heredoc {
                if line.trim() == tag {
                    w.heredoc = None;
                }
                return Ok(w);
            }
            let code = line.trim();
            if code.is_empty() || code.starts_with('#') {
                return Ok(w);
            }
            if line.starts_with("check \"svelte-check\"") {
                w.found = Some((n + 1, w.depth, w.continued));
            }
            // A shell `if` opens; awk's `if (` inside a quoted program does
            // not (gate.sh carries ten). A `fi` token closes wherever it
            // sits: alone, after `else …;`, or ending a one-line `if`.
            let opens = starts_with_word(code, "if") && !code.starts_with("if (");
            let closes = code
                .split([' ', '\t', ';'])
                .any(|token| token == "fi" || token == "fi)");
            w.depth += i64::from(opens) - i64::from(closes);
            if w.depth < 0 {
                return Err(format!("a `fi` at line {} closes no `if`", n + 1));
            }
            w.heredoc = heredoc_tag(code);
            w.continued = ["&&", "||", "|", "\\"].iter().any(|c| code.ends_with(c));
            Ok(w)
        },
    )?;
    if walk.depth != 0 {
        return Err(format!(
            "its if/fi do not balance (depth {} at the end), so where the check sits cannot be read",
            walk.depth
        ));
    }
    match walk.found {
        None => Err("no line starts with `check \"svelte-check\"`".into()),
        Some((n, depth, _)) if depth > 0 => Err(format!("line {n} sits inside {depth} if/fi")),
        Some((n, _, true)) => Err(format!("line {n} continues a command from the line above")),
        Some(_) => Ok(()),
    }
}

/// Every line of the workflow that runs svelte-check, in any spelling:
/// the tool by name (`bunx svelte-check`, `bun x svelte-check`), or a
/// `run <script>` of any apps/web package.json script that reaches it —
/// `typecheck` directly, `gate` through `bun run typecheck`. Comment
/// lines are prose, not invocations.
fn typecheck_invocations(ci: &str, web_package: &str) -> Vec<String> {
    let package: serde_json::Value =
        serde_json::from_str(web_package).expect("apps/web/package.json is JSON");
    let scripts: Vec<(String, String)> = package["scripts"]
        .as_object()
        .expect("apps/web/package.json has scripts")
        .iter()
        .map(|(name, cmd)| (name.clone(), cmd.as_str().unwrap_or_default().to_string()))
        .collect();
    let runs = |cmd: &str, name: &str| {
        cmd.match_indices(&format!("run {name}")).any(|(at, m)| {
            let before = cmd[..at].chars().next_back();
            let after = cmd[at + m.len()..].chars().next();
            before.is_none_or(char::is_whitespace)
                && after.is_none_or(|c| !(c.is_ascii_alphanumeric() || ":-_".contains(c)))
        })
    };
    // The scripts that reach svelte-check, to a fixed point: a script
    // that runs one of them reaches it too.
    let mut reach: Vec<String> = Vec::new();
    loop {
        let more: Vec<String> = scripts
            .iter()
            .filter(|(name, cmd)| {
                !reach.contains(name)
                    && (cmd.contains("svelte-check") || reach.iter().any(|r| runs(cmd, r)))
            })
            .map(|(name, _)| name.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        reach.extend(more);
    }
    ci.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter(|l| l.contains("svelte-check") || reach.iter().any(|r| runs(l, r)))
        .map(|l| l.trim().to_string())
        .collect()
}

/// The three mutations review run 57a5c8d6 made to the real files, each
/// of which the first version of the pin above let through (backlog
/// 25a20d02), plus the guard a kept step could hide behind. Each one
/// must be refused, and the real files must not be — a mutation that no
/// longer applies to the file fails here by name rather than passing.
#[test]
fn the_forge_web_job_pin_refuses_what_its_review_measured() {
    let ci = forge_workflow();
    let gate = read("infra/gate.sh");
    let web_package = read("apps/web/package.json");
    let mutate = |text: &str, from: &str, to: &str| {
        assert!(
            text.contains(from),
            "the mutation's anchor is gone from the file — update the mutation: {from:?}"
        );
        text.replacen(from, to, 1)
    };

    assert_eq!(svelte_check_runs_at_top_level(&gate), Ok(()));
    assert_eq!(
        typecheck_invocations(&ci, &web_package),
        Vec::<String>::new()
    );
    assert_eq!(kept_web_steps_off_the_recipe(&ci), Vec::<String>::new());

    let guard = format!("        if: {ON_A_NEW_RECIPE}\n");
    let unit = format!(
        "      - name: Unit tests\n{guard}        working-directory: apps/web\n        run: bun run test:unit\n"
    );
    assert_eq!(
        kept_web_steps_off_the_recipe(&mutate(&ci, &unit, "")),
        vec!["apps/web: bun run test:unit is gone".to_string()],
        "deleting apps/web's Unit tests step must be seen although web-kit's step runs the same command"
    );

    // The recipe guard is the ONLY condition a kept step may carry: an
    // `if: false` never runs it, and no guard runs it on every train.
    let build = "      - name: Build\n";
    let guarded_build = format!("{build}{guard}");
    for (to, says) in [
        (format!("{build}        if: false\n"), "runs on `false`"),
        (build.to_string(), "runs on `every train`"),
        (
            format!("{guarded_build}        continue-on-error: true\n"),
            "failure tolerated",
        ),
    ] {
        let off = kept_web_steps_off_the_recipe(&mutate(&ci, &guarded_build, &to));
        assert!(
            off.len() == 1
                && off[0].starts_with("apps/web: bun run build")
                && off[0].contains(says),
            "a kept step whose guard is {to:?} must be refused for it: {off:?}"
        );
    }

    // The recipe step answers first, and answers unconditionally.
    let recipe = "        id: recipe\n";
    assert_eq!(
        kept_web_steps_off_the_recipe(&mutate(&ci, recipe, "        id: other\n")),
        vec!["no step with `id: recipe`".to_string()]
    );
    assert_eq!(
        kept_web_steps_off_the_recipe(&mutate(
            &ci,
            recipe,
            &format!("{recipe}        if: false\n")
        )),
        vec!["the recipe step is itself conditional or failure-tolerant".to_string()]
    );

    let line = gate
        .lines()
        .find(|l| l.starts_with("check \"svelte-check\""))
        .expect("gate.sh carries the svelte-check line");
    let wrapped = mutate(
        &gate,
        line,
        &format!("if [ \"$AUTO\" -eq 0 ]; then\n{line}\nfi"),
    );
    // Refused for its own reason, not because the walk lost count.
    let refusal = |script: &str| {
        svelte_check_runs_at_top_level(script)
            .err()
            .unwrap_or_default()
    };
    assert!(
        refusal(&wrapped).contains("sits inside 1 if/fi"),
        "svelte-check wrapped in an if/fi must not read as unconditional: {:?}",
        refusal(&wrapped)
    );
    let chained = mutate(&gate, line, &format!("[ \"$AUTO\" -eq 0 ] &&\n{line}"));
    assert!(
        refusal(&chained).contains("continues a command"),
        "svelte-check behind a continued && must not read as unconditional: {:?}",
        refusal(&chained)
    );

    for spelling in [
        "bunx svelte-check --tsconfig ./tsconfig.json",
        "bun run typecheck",
        "bun run gate",
    ] {
        let step = format!(
            "      - name: Typecheck\n        working-directory: apps/web\n        run: {spelling}\n{build}"
        );
        assert_eq!(
            typecheck_invocations(&mutate(&ci, build, &step), &web_package).len(),
            1,
            "a CI step running `{spelling}` re-runs the gate's svelte-check"
        );
    }
}

#[test]
fn gate_script_covers_the_checks() {
    let gate = read("infra/gate.sh");
    // The four cargo phases, with the flags that made each one catch a
    // real bug class (see ci.yml history for the provenance of each).
    let cargo_phases = [
        "cargo clippy",
        "-D warnings",
        "cargo build --workspace",
        "--all-features",
        "cargo fmt -- --check",
    ];
    for needle in cargo_phases.iter() {
        assert!(
            gate.contains(needle),
            "infra/gate.sh no longer runs `{needle}` — the gate \
             under-covers what it existed to cover"
        );
    }

    // The lint roster used to be hand-listed in gate.sh, and by
    // 2026-08-13 this test had drifted to a strict subset of it. It was
    // pinned then; on 2026-09-05 the list itself was collapsed — four
    // cars collided on its tail line in one day and train #218 left one
    // behind — so gate.sh now derives the pre-flight roster from
    // infra/lint/ minus a named exclusion set (CLAUDE.md §9a, the
    // manifest.txt lesson one level up).
    //
    // Under-covering can therefore arrive only one way now: a lint
    // slipping into that exclusion set. Until 2026-09-18 the set was
    // pinned by a second hand-typed copy of it HERE — one of FIVE copies
    // the tech-debt audit counted (H9, backlog 6fa15484): gate.sh's
    // array, this list, the conductor's compiled fallback, the
    // delivery-policy seed row and the live registry row, with nothing
    // holding gate.sh's copy equal to the conductor's. Now each excluded
    // lint declares its own exclusion in its header (`# consist: skip —
    // <why>`), gate.sh derives the set from those (`--exclusions`), and
    // the conductor asks the assembled tree's gate.sh for its roster.
    // So what is pinned is the DERIVATION: the roster is exactly the
    // directory minus what the lints themselves declare, asked of the
    // script rather than re-parsed from its text — a second parser
    // would be the pair reopening.
    let excluded = exclusions_of(&mut gate_cmd(&["--exclusions"]));
    assert!(
        !excluded.is_empty(),
        "no lint declares a consist skip — the four that need a live database, a \
         built workspace or a package manager must still say so in their headers"
    );

    let out = gate_cmd(&["--roster"])
        .output()
        .expect("run gate.sh --roster");
    assert!(
        out.status.success(),
        "infra/gate.sh --roster refused: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let roster = String::from_utf8_lossy(&out.stdout);
    let preflighted: Vec<&str> = roster
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(_, path)| path))
        .collect();
    assert_eq!(
        preflighted.first().copied(),
        Some("infra/lint/workspace-declares-what-it-runs.sh"),
        "the pre-flight must open by saying what the workspace cannot cover"
    );

    let mut disagree = Vec::new();
    for entry in std::fs::read_dir(repo_root().join("infra/lint")).expect("read infra/lint") {
        let path = entry.expect("dir entry").path();
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) if n.ends_with(".sh") => n.to_string(),
            _ => continue,
        };
        let rel = format!("infra/lint/{name}");
        let declared_skip = excluded.iter().any(|(p, _)| *p == rel);
        let runs = preflighted.iter().any(|p| *p == rel);
        if declared_skip == runs {
            disagree.push(name);
        }
    }
    disagree.sort();
    assert!(
        disagree.is_empty(),
        "infra/lint/ and gate.sh's pre-flight disagree on: {disagree:?}. A lint is out \
         of the pre-flight exactly when its own header declares `# consist: skip — <why>`, \
         and `--exclusions` must print exactly those."
    );
    assert!(
        gate.contains("infra/lint/svelte-check.sh"),
        "svelte-check.sh is kept out of the pre-flight for cost, not for coverage: \
         the gate's web phase must still run it"
    );
    // Not `contains("infra/lint/no-snapshot-arrays.sh")` — the exclusion
    // list already names the path, so that would pass with the lint
    // never run. From 2026-08-31 to 2026-09-12 the lint was excluded
    // here "because CI builds, then runs it", and nothing ran it: it
    // named a page deleted in #161 and stayed red, unread, for twelve
    // days (docs/invariants/spa-lists-are-generated.toml recorded the
    // gap as `unenforced`). A check nobody runs is not running.
    assert!(
        gate.contains("check \"no-snapshot-arrays\""),
        "no-snapshot-arrays.sh is kept out of the pre-flight because it needs the built \
         boss-ports-list: the gate's build phase must still run it as a check"
    );
}

/// EVERY `cargo test` THE GATE RUNS REACHES EVERY BINARY (backlog
/// 3bef4198). Without `--no-fail-fast` cargo stops at the first failing
/// test binary, so a red names one binary and every later one is never
/// run. Measured on the public mirror, 2026-09-27 (PR #246): seven tests
/// were red on the runner and its annotation named one, and runner-only
/// failures in later workspace crates have never been reached at all.
/// The gate caps what it NAMES (five annotations plus a summary; the
/// runner's `fails`/`fails_excerpt` caps), so running everything costs a
/// red run its remaining binaries and costs a reader nothing.
#[test]
fn every_cargo_test_the_gate_runs_carries_no_fail_fast() {
    let gate = read("infra/gate.sh");
    let runs: Vec<&str> = gate
        .lines()
        .filter(|l| !l.trim_start().starts_with('#') && l.contains("cargo test "))
        .collect();
    assert!(
        runs.len() >= 4,
        "found only {} `cargo test` line(s) in infra/gate.sh — the scan is broken or the \
         gate stopped testing: {runs:#?}",
        runs.len()
    );
    let stops_early: Vec<&str> = runs
        .into_iter()
        .filter(|l| !l.contains("--no-fail-fast"))
        .map(str::trim)
        .collect();
    assert!(
        stops_early.is_empty(),
        "these `cargo test` runs stop at the first failing binary, hiding every result \
         after it: {stops_early:#?}"
    );
}

/// `gate.sh --exclusions`, parsed: one `(path, why)` per line, the two
/// separated by a tab because a reason has spaces in it.
fn exclusions_of(cmd: &mut std::process::Command) -> Vec<(String, String)> {
    let out = cmd.output().expect("run gate.sh --exclusions");
    assert!(
        out.status.success(),
        "gate.sh --exclusions refused: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| {
            let (path, why) = l
                .split_once('\t')
                .unwrap_or_else(|| panic!("an exclusion line is `<path>\\t<why>`, got {l:?}"));
            (path.to_string(), why.to_string())
        })
        .collect()
}

/// A bare tree holding THIS tree's gate.sh and only the lints a test
/// puts there, so the derivation can be exercised on lints written for
/// the purpose rather than on whatever `infra/lint/` holds today. The
/// gate's first-pinned lint is stubbed because the roster refuses a
/// tree without it, which is a different claim.
fn skeleton(label: &str, lints: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = boss_testing::scratch_dir(label);
    let tree = dir.join("tree");
    boss_testing::create_dir(&tree.join("infra/lint/lib"));
    // gate.sh refuses to run without any helper it sources — the lint
    // vocabulary (LINT_CANNOT_ANSWER) and the target-dir rule (backlog
    // 955c99b6) — so the skeleton carries the gate and all of them.
    boss_testing::copy_gate_sh(&tree);
    boss_testing::write_file(
        &tree.join("infra/lint/workspace-declares-what-it-runs.sh"),
        "#!/usr/bin/env bash\nexit 0\n",
    );
    for (name, body) in lints {
        boss_testing::write_file(&tree.join("infra/lint").join(name), body);
    }
    tree
}

fn skeleton_gate(tree: &std::path::Path, mode: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("bash");
    cmd.arg(tree.join("infra/gate.sh"))
        .arg(mode)
        .env("BOSS_GATE_RECEIPT", nested_receipt())
        .current_dir(tree);
    cmd
}

/// THE ONE DEFINITION OF "NOT PRE-FLIGHTED" IS THE LINT'S OWN HEADER.
///
/// A lint that needs something a bare tree cannot answer in seconds — a
/// live database, a built workspace, a package manager — says so on a
/// header line, and that line is the whole mechanism: gate.sh reads it
/// to build the roster, prints it on `--exclusions`, and the conductor
/// asks gate.sh. Nothing else in the tree lists the excluded lints, so
/// nothing else can drift from this.
#[test]
fn a_lint_declares_its_own_consist_skip_in_its_header() {
    let tree = skeleton(
        "boss-gate-consist-skip",
        &[
            (
                "declared.sh",
                "#!/usr/bin/env bash\n\
                 # A lint that sweeps the live database.\n\
                 #\n\
                 # consist: skip — psql against a live database, not a question about a tree\n\
                 exit 0\n",
            ),
            (
                "plain.sh",
                "#!/usr/bin/env bash\n# An ordinary static check.\nexit 0\n",
            ),
            (
                "late.sh",
                "#!/usr/bin/env bash\n\
                 set -euo pipefail\n\
                 # consist: skip — below the first line of code, so prose, not a declaration\n\
                 exit 0\n",
            ),
        ],
    );

    let excluded = exclusions_of(&mut skeleton_gate(&tree, "--exclusions"));
    assert_eq!(
        excluded,
        vec![(
            "infra/lint/declared.sh".to_string(),
            "psql against a live database, not a question about a tree".to_string()
        )],
        "exactly the lint whose HEADER declares the skip, with its reason; a marker \
         below the first line of code is prose"
    );

    let out = skeleton_gate(&tree, "--roster")
        .output()
        .expect("run the skeleton's gate.sh --roster");
    assert!(
        out.status.success(),
        "--roster refused: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let roster = String::from_utf8_lossy(&out.stdout);
    let paths: Vec<&str> = roster
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(_, p)| p))
        .collect();
    assert_eq!(
        paths,
        vec![
            "infra/lint/workspace-declares-what-it-runs.sh",
            "infra/lint/late.sh",
            "infra/lint/plain.sh",
        ],
        "the roster is the directory minus what the lints themselves declare"
    );
    let _ = std::fs::remove_dir_all(tree.parent().expect("skeleton has a parent"));
}

/// An exemption nobody explained is one nobody can later judge — the
/// rule the delivery-policy row used to enforce on its JSON, kept at
/// the one place the declaration now lives. Refused loudly, by name,
/// in both modes that derive from it: a bare `# consist: skip` must
/// not quietly drop a lint out of every gate.
#[test]
fn a_consist_skip_with_no_reason_is_refused() {
    let tree = skeleton(
        "boss-gate-consist-skip-mute",
        &[("mute.sh", "#!/usr/bin/env bash\n# consist: skip\nexit 0\n")],
    );
    for mode in ["--exclusions", "--roster"] {
        let out = skeleton_gate(&tree, mode)
            .output()
            .unwrap_or_else(|e| panic!("run the skeleton's gate.sh {mode}: {e}"));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "{mode} accepted a consist skip with no reason: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            stderr.contains("infra/lint/mute.sh") && stderr.contains("consist: skip"),
            "{mode}'s refusal names the lint and the line it wants: {stderr}"
        );
    }
    let _ = std::fs::remove_dir_all(tree.parent().expect("skeleton has a parent"));
}

/// THE GATE MUST NOT EAT THE DISK IT IS RUNNING ON.
///
/// Twice in two days a full `infra/gate.sh` on the Mac filled the
/// volume and took the whole session with it, not just the run
/// (packet `865992c1`). The second time is the instructive one: every
/// subsequent command failed *before executing*, because the agent
/// harness could not create the file it writes command output into
/// ("ENOSPC ... open '.../tasks/*.output'"), so `df` and `rm` were
/// equally unavailable and the failure had disabled its own diagnosis.
///
/// A one-shot precondition cannot catch this. The run STARTS with
/// plenty and then grows a `target/` — 32GB in the reported incident,
/// 81GB on this machine when the guard was written — so the check has
/// to be re-evaluated as the run proceeds. `check()` is where every
/// phase passes through, which makes it the poll point.
///
/// Driven through the real script with an impossible floor, because
/// the behaviour under test is "does the guard actually stop the run"
/// and a unit test of the arithmetic would not answer that.
#[test]
fn the_gate_refuses_to_run_without_headroom() {
    // THE ONE GATE INVOCATION IN THIS FILE THAT DOES NOT GO THROUGH
    // `gate_cmd`, and deliberately: a floor no disk can satisfy refuses
    // at `require_headroom "to start"`, which runs BEFORE the trunk
    // derivation — measured as 65534 in a root-owned tree, this mode
    // makes exactly 0 git calls, so it has no ownership dependency to
    // supply for. That ordering is not incidental; it is what
    // `headroom_is_checked_before_the_scope_is_derived` pins. Stating
    // the boundary here beats spraying the env over an invocation that
    // never reaches git, which would hide the dependency instead.
    let out = std::process::Command::new("bash")
        .arg(repo_root().join("infra/gate.sh"))
        .arg("--auto")
        .env("BOSS_GATE_MIN_FREE_GB", "99999999")
        .env("BOSS_GATE_RECEIPT", nested_receipt())
        .current_dir(repo_root())
        .output()
        .expect("run gate.sh");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "a floor no disk can satisfy must fail the gate.\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("Refusing to start"),
        "the refusal must name itself so it is not read as a test failure — \
         that misreading is the whole packet.\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("99999999"),
        "the refusal must state the floor it applied.\nstderr: {stderr}"
    );
    assert!(
        !stdout.contains("all checks green"),
        "an aborted gate must never report green.\nstdout: {stdout}"
    );
}

/// THE POLL, which is the half a startup check cannot cover.
///
/// A fake `df` that reports plenty once and then almost nothing models
/// the incident directly: the gate started with headroom and the run
/// itself consumed it. The assertion is that the gate notices at the
/// next phase boundary and stops — and that it says "to continue", so
/// a log reader can tell this from a machine that was too small to
/// begin with.
#[test]
fn the_gate_rechecks_headroom_as_the_run_proceeds() {
    let dir = boss_testing::scratch_dir("boss-gate-headroom-poll");
    let counter = dir.join("calls");
    let fake = dir.join("df");
    // 1st call: 900GB free. Every later call: 1GB.
    boss_testing::write_exec(
        &fake,
        &format!(
            "#!/usr/bin/env bash\n\
             n=$(cat {c} 2>/dev/null || echo 0)\n\
             echo $((n+1)) > {c}\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do if [ \"$n\" -eq 0 ]; then echo '/dev/fake 1 1 943718400 1% /'; \
             else echo '/dev/fake 1 1 1048576 99% /'; fi; done\n",
            c = counter.display()
        ),
    );

    let out = gate_cmd(&["--quick"])
        .env("BOSS_GATE_DF_CMD", fake.to_str().expect("utf8"))
        .env("BOSS_GATE_MIN_FREE_GB", "12")
        // The poll needs a phase, not a changed tree. An ancestry-only
        // merge can have the same tree as HEAD~1, so AUTO correctly
        // refuses before the poll. QUICK reaches its build-free phase
        // on both changed and unchanged trees (gate3ad12d6b).
        .output()
        .expect("run gate.sh");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let _ = std::fs::remove_dir_all(&dir);

    assert!(
        stdout.contains("gate:") || !stdout.is_empty(),
        "the gate should have started — the first reading was 900GB.\nstderr: {stderr}"
    );
    assert!(
        !out.status.success(),
        "the run consumed its own headroom and must stop.\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("Refusing to continue"),
        "a mid-run trip must be distinguishable from a too-small machine.\nstderr: {stderr}"
    );
    assert!(
        !stdout.contains("all checks green"),
        "an aborted gate must never report green.\nstdout: {stdout}"
    );
}

/// THE LISTINGS ANSWER BEFORE THE FLOOR. `--exclusions` and `--roster`
/// read no tree and run no check — they list `infra/lint/` and what its
/// headers declare — and the conductor's consist check asks the
/// assembled tree's gate.sh for them. Until 2026-09-18 the disk floor
/// ran before ANY mode dispatched, so at 9GB free on the conductor's
/// volume `gate.sh --exclusions` was refused with "9GB free, need
/// 12GB. Refusing to start." and the consist check recorded a failure
/// it could not judge (backlog 13700f6f; CLAUDE.md Diagnosis: an
/// infrastructure refusal is not a consist failure). The floor guards a
/// gate run, not a question about the roster — and the impossible
/// floor is set the way `the_gate_refuses_to_run_without_headroom`
/// sets it, so the two tests disagree only about the mode.
#[test]
fn the_listings_answer_below_the_disk_floor() {
    for mode in ["--exclusions", "--roster"] {
        let out = gate_cmd(&[mode])
            .env("BOSS_GATE_MIN_FREE_GB", "99999999")
            .output()
            .expect("run gate.sh");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "`gate.sh {mode}` is a read-only listing and must answer below the disk floor \
             (the conductor's consist check reads it, and a refusal there was recorded as \
             a consist failure at 9GB free on 2026-09-18).\nstderr: {stderr}"
        );
        assert!(
            !stderr.contains("Refusing to start"),
            "the floor must not speak on a listing.\nstderr: {stderr}"
        );
        assert!(
            stdout.contains("infra/lint/"),
            "`gate.sh {mode}` answered nothing.\nstdout: {stdout}"
        );
    }
}

/// THE HEADROOM CHECK MUST COME BEFORE SCOPE DERIVATION.
///
/// It landed after `--auto`'s derivation, which made the two tests
/// above depend on branch context: on a PR branch `--auto` finds
/// commits and reaches the disk check, but on a PUSH TO MAIN
/// `HEAD == origin/main` and the tree is clean, so `--auto` exits
/// first with "found no change at all" and the disk refusal never
/// runs. Both tests passed as PR #64 and then reddened main twice
/// (forge runs 155 and 157).
///
/// THIS IS A TEXT PIN, NOT A BEHAVIOURAL ONE, and deliberately so. I
/// wrote the behavioural version first and it could not fail: it
/// drives the real script from this working tree, and a working tree
/// with any edit in it always has changes for `--auto` to find, so
/// the no-change branch is unreachable from a test run. Reproducing
/// it needs a clean checkout whose HEAD is its own trunk — which is
/// CI, not a test. A test that cannot go red is worse than no test,
/// so this asserts the one thing that actually encodes the fix: the
/// order of two lines in the script.
#[test]
fn headroom_is_checked_before_the_scope_is_derived() {
    let script = std::fs::read_to_string(repo_root().join("infra/gate.sh")).expect("read gate.sh");
    let headroom = script
        .find("require_headroom \"to start\"")
        .expect("gate.sh still calls require_headroom at startup");
    let derivation = script
        .find("AUTO_TRUNK=")
        .expect("gate.sh still derives a trunk for --auto");
    assert!(
        headroom < derivation,
        "require_headroom must run BEFORE trunk derivation. After it, `--auto` \
         exits with 'found no change at all' on any clean checkout whose HEAD is \
         its trunk — every push to main — and the disk refusal never runs. \
         Refusing for want of disk should not wait on git archaeology either."
    );
}

/// The receipt must distinguish "the database-backed checks did not
/// run here" from "this change is fine".
///
/// Three red trains on 2026-08-18 came from cars whose local gate read
/// "26 of 28 — the two failures are the absent local Postgres". That
/// sentence was true every time and the car was broken every time:
/// migration ordering against a unique index, then a registry seed
/// disagreeing with its migration, then the same pin again. None is
/// visible to `bash -n` or to the shape lints, and the receipt gave no
/// way to tell an environmental failure from a real one — so the
/// author supplied the optimistic reading three times running.
///
/// `unverifiable` closes that: it lists the changed paths only a
/// database can judge, and it is empty unless the DB-backed checks
/// actually failed to pass.
#[test]
fn the_receipt_names_what_only_a_database_could_have_judged() {
    let script = read("infra/gate.sh");

    assert!(
        script.contains("db_backed_paths()"),
        "the gate must be able to name the paths a database judges"
    );
    assert!(
        script.contains("db_checks_passed()"),
        "the gate must know whether the DB-backed checks actually passed"
    );
    assert!(
        script.contains("\"unverifiable\": [${unver}]"),
        "the receipt must carry the `unverifiable` list — a consumer \
         reading only `verdict` and `checks` cannot tell an absent \
         database from a sound change"
    );

    // The classification itself. Schema and the dispatcher registry are
    // the two that actually bit; seed TOMLs are the same shape.
    let filter = script
        .lines()
        .find(|l| l.contains("changed_paths | grep -E '^infra/postgres/schema/"))
        .expect("db_backed_paths filters changed paths");
    for needle in [
        "infra/postgres/schema/",
        "infra/dispatcher/rules/",
        "/seeds/",
    ] {
        assert!(
            filter.contains(needle),
            "db_backed_paths must cover {needle} — it is DB-judged and has drifted before:\n{filter}"
        );
    }

    // Emptiness is load-bearing: if it listed paths whenever the DB
    // checks failed, every car on this Mac would carry the warning and
    // it would be ignored within a day.
    assert!(
        script.contains("if ! db_checks_passed; then"),
        "the list must be gated on the DB checks NOT passing, so it \
         stays silent on changes a database has nothing to say about"
    );
}

/// `--quick` must stop BEFORE anything compiles, or it is not quick.
///
/// The mode exists because the cheap checks were unreachable without the
/// expensive ones: on 2026-08-27 a car spent 17 minutes of cluster time,
/// a scheduled pod and a clone to discover a `cargo fmt` slip that
/// `--quick` now finds in 13 seconds. The property that makes it worth
/// running is that it does not build — so this asserts by POSITION,
/// which is the only thing that can actually go wrong here: move the
/// early exit below the cargo phases and `--quick` silently becomes a
/// full gate that lies about its name.
#[test]
fn quick_mode_exits_before_the_first_compile() {
    let gate = read("infra/gate.sh");

    // BY LINE, AND ONLY REAL INVOCATIONS. gate.sh is more comment than
    // code, and two earlier drafts of this test compared byte offsets
    // against `cargo build` and `check "fixture"` as they appear in
    // PROSE — 25k and 9k bytes above any real call. A needle that can
    // match a comment tests the comment. A `check` invocation is a line
    // whose first non-space characters are `check "`; a comment's are `#`.
    let lines: Vec<&str> = gate.lines().collect();
    let is_invocation = |l: &str| l.trim_start().starts_with("check \"");

    let quick_at = lines
        .iter()
        .position(|l| l.contains("if [ \"$QUICK\" -eq 1 ]; then"))
        .expect("infra/gate.sh no longer has a --quick early exit");

    // The three that COMPILE, named rather than matched on "cargo ".
    // `cargo fmt` is a cargo command that builds nothing and is part of
    // the pre-flight itself, so a broad needle finds it and reports the
    // mode failing to exit before a check it is supposed to run.
    let builds = |l: &str| {
        ["cargo clippy", "cargo build", "cargo test"]
            .iter()
            .any(|c| l.contains(c))
    };
    let first_compile = lines
        .iter()
        .enumerate()
        .find(|(_, l)| is_invocation(l) && builds(l))
        .map(|(i, l)| (i, l.trim().to_string()))
        .expect("gate.sh no longer compiles anything through check()");

    assert!(
        quick_at < first_compile.0,
        "`--quick` exits at line {} but the first compiling check is at line {} ({}) — \
         the early exit must come FIRST or --quick compiles, which is the one thing \
         it promises not to do",
        quick_at + 1,
        first_compile.0 + 1,
        first_compile.1
    );
}

/// The full gate must still run the pre-flight set.
///
/// `run_preflight` holds fmt plus the whole lint roster. If it were only
/// ever called from the `--quick` branch, a normal gate would stop
/// linting entirely and stay green while doing less — the exact
/// under-covering shape `gate_script_covers_the_checks` was written for,
/// one level up. So it has to be invoked somewhere the QUICK branch is
/// not.
#[test]
fn the_full_gate_still_runs_the_preflight_set() {
    let gate = read("infra/gate.sh");
    let calls = gate.matches("\nrun_preflight").count();
    assert!(
        calls >= 2,
        "`run_preflight` is invoked {calls} time(s); the full gate and --quick must \
         BOTH call it, or one of them silently skips fmt and every lint"
    );
}

/// No lint can truncate the roster, and the gate says so on every run.
///
/// Until 2026-09-10 `run_preflight` ran the roster as `while read -r
/// name path; do check "$name" bash "$path"; done <<< "$roster"`, which
/// handed every lint the REMAINING ROSTER LINES as its stdin. A lint
/// that reads stdin — a `grep` or `awk` whose file list came out empty,
/// a bare `cat`, a `read` — ate the rest of the roster; the loop ended
/// normally, and the gate printed `pre-flight: clean` and exited 0.
/// Measured on a draft lint: a 61-lint roster ran NINE checks and the
/// gate called it clean (backlog 9d5797d4). That is a false green on the
/// pipeline's lint authority, and the same under-covering shape as
/// `gate_script_covers_the_checks` — arriving through the loop instead
/// of through the list.
///
/// The shell pin is `gate.sh --self-test`, and it runs inside every mode
/// the gate has, so it cannot be true only when someone remembers to
/// ask. Two things are asserted here that the shell cannot assert about
/// itself:
///
/// - it HOLDS on this tree, run rather than read (a text assertion about
///   a redirection would pass on a comment);
/// - `run_preflight` still CALLS it. Delete that one line and the pin
///   goes quiet while staying green under `--self-test`, which is the
///   "check nobody reads" failure one level up.
#[test]
fn no_lint_can_truncate_the_roster() {
    let gate = read("infra/gate.sh");

    // The INVOCATION inside run_preflight, not the word anywhere in the
    // file: the function's own definition and this test's provenance
    // comment both name it.
    let body: String = gate
        .split_once("\nrun_preflight() {")
        .map(|(_, rest)| rest.split("\n}").next().unwrap_or("").to_string())
        .expect("infra/gate.sh defines run_preflight");
    assert!(
        body.lines()
            .any(|l| l.trim() == "roster_loop_self_test" || l.trim() == "roster_loop_self_test;"),
        "run_preflight no longer calls roster_loop_self_test — the pin on the roster loop \
         then runs only when someone types --self-test, and a lint that eats the roster is \
         back to printing `pre-flight: clean` (backlog 9d5797d4). run_preflight reads:\n{body}"
    );

    // And it passes. The three cases each fail when exactly one of the
    // three mechanisms is removed, verified by mutation when this landed:
    // revert the loop to stdin, drop the `< /dev/null` on the call, or
    // remove the count comparison, and one case names it.
    let out = gate_cmd(&["--self-test"])
        .output()
        .expect("run gate.sh --self-test");
    assert!(
        out.status.success(),
        "infra/gate.sh --self-test failed — the roster loop cannot be trusted to run every \
         lint, so no gate receipt from this tree says what it claims:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The pre-push hook exists, is executable, and actually runs the
/// pre-flight.
///
/// A hook that is documented but not installed is advice, and advice is
/// what failed: `--quick` existed on 2026-08-28 and a push still went out
/// with a formatting slip, because the pre-flight had been chained with
/// `;` instead of `&&`. The cost is a full gate — ~40 minutes of cluster
/// time and a scheduled pod — for something answerable in 11 seconds.
///
/// Asserting the file merely exists would pass on an empty one, so this
/// checks the three properties that make it a check rather than a
/// gesture: it is executable, it invokes the pre-flight, and it exits
/// non-zero when the pre-flight fails.
#[test]
fn the_pre_push_hook_runs_the_preflight_and_refuses_on_failure() {
    let path = repo_root().join("infra/git-hooks/pre-push");
    let hook = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("reading {}: {e}", path.display()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path)
            .expect("stat the hook")
            .permissions()
            .mode();
        assert!(
            mode & 0o111 != 0,
            "infra/git-hooks/pre-push is not executable — git will ignore it silently"
        );
    }

    // Match the INVOCATION, not the prose. This asserted
    // `hook.contains("--quick")` anywhere in the file until 2026-08-28,
    // when the hook moved to `--lint` and the assertion kept passing on
    // the word "--quick" left behind in a comment. A test satisfied by
    // its own documentation is not testing anything.
    let invokes_preflight = hook.lines().any(|l| {
        let l = l.trim();
        !l.starts_with('#')
            && l.contains("gate.sh")
            && (l.contains("--quick") || l.contains("--lint"))
    });
    assert!(
        invokes_preflight,
        "no non-comment line invokes gate.sh with --quick or --lint — the hook is \
         a file that does nothing"
    );
    assert!(
        hook.contains("exit 1"),
        "the hook must REFUSE the push when the pre-flight fails; a hook that \
         only prints is the advice this replaces"
    );
    assert!(
        hook.contains("BOSS_SKIP_PREFLIGHT"),
        "there must be a deliberate escape hatch — a check with no way out \
         gets disabled wholesale the first time it is wrong"
    );
}

/// The install is one command and it has to be written down somewhere a
/// new clone will look, or the hook ships switched off.
#[test]
fn the_bootstrap_says_how_to_install_the_hook() {
    let doc = read("docs/runbooks/dev-environment-bootstrap.md");
    assert!(
        doc.contains("core.hooksPath") && doc.contains("infra/git-hooks"),
        "dev-environment-bootstrap.md does not say to set core.hooksPath — \
         a tracked hooks directory that nobody points git at is inert"
    );
}

/// EVERY CHECK CARRIES ITS DURATION, so a stall reads as a stall.
///
/// The receipt's `checks` array recorded `{name, result}` and nothing
/// else, which makes the two failure shapes that matter look identical:
/// a check that failed on the code, and a check that failed because it
/// was starved. A web unit test stalling ~8s under two parallel gates
/// once reddened a car that had nothing wrong with it; the receipt
/// could not say so, and the only way to learn it was to read a pod log
/// that no longer existed. A duration is one number per check and it is
/// the number that tells those two apart.
///
/// Driven through the real script — a text pin would assert that the
/// arithmetic was WRITTEN, not that the receipt CARRIES it. `--quick`
/// plus a fake `df` that goes tiny after the first check is the cheapest
/// path to a written receipt: nothing compiles, `fmt` runs, and the
/// mid-run headroom refusal writes the receipt with one real, timed
/// check in it.
#[test]
fn the_receipt_times_every_check() {
    let dir = boss_testing::scratch_dir("boss-gate-check-timing");
    let counter = dir.join("calls");
    let fake = dir.join("df");
    let receipt = dir.join("receipt.json");
    // Calls 1 (startup) and 2 (before `fmt`) see plenty; call 3 (before
    // the first lint) trips, which is what makes the gate write a
    // receipt holding exactly one, real, timed check.
    boss_testing::write_exec(
        &fake,
        &format!(
            "#!/usr/bin/env bash\n\
             n=$(cat {c} 2>/dev/null || echo 0)\n\
             echo $((n+1)) > {c}\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do if [ \"$n\" -lt 2 ]; then echo '/dev/fake 1 1 943718400 1% /'; \
             else echo '/dev/fake 1 1 1048576 99% /'; fi; done\n",
            c = counter.display()
        ),
    );

    let out = gate_cmd(&["--quick"])
        .env("BOSS_GATE_DF_CMD", fake.to_str().expect("utf8"))
        .env("BOSS_GATE_MIN_FREE_GB", "12")
        .env("BOSS_GATE_RECEIPT", receipt.to_str().expect("utf8"))
        .output()
        .expect("run gate.sh");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let body = std::fs::read_to_string(&receipt).unwrap_or_else(|e| {
        panic!("a mid-run refusal must still write a receipt ({e}).\nstderr: {stderr}")
    });
    let _ = std::fs::remove_dir_all(&dir);

    let parsed: serde_json::Value =
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("receipt is not JSON ({e}): {body}"));
    let checks = parsed
        .get("checks")
        .and_then(|c| c.as_array())
        .unwrap_or_else(|| panic!("receipt carries no checks array: {body}"))
        .clone();
    assert!(
        !checks.is_empty(),
        "`fmt` ran before the refusal, so the receipt must hold it: {body}"
    );
    for c in &checks {
        assert!(
            c.get("name").and_then(|n| n.as_str()).is_some(),
            "every check keeps its name: {body}"
        );
        assert!(
            c.get("result").and_then(|r| r.as_str()).is_some(),
            "every check keeps its result: {body}"
        );
        assert!(
            c.get("seconds")
                .and_then(serde_json::Value::as_u64)
                .is_some(),
            "every check must record how long it took — without it a starved \
             check and a broken one read the same: {body}"
        );
    }
}

/// `--auto` in a SCRATCH TREE: a shared clone of this checkout carrying
/// the working tree's `infra/gate.sh` (committed, so the clone is clean),
/// plus the files `touch` names as untracked scratch, gated with a `df`
/// that reports plenty at startup and trips at the first phase boundary
/// after it (`fixture`). The gate has derived its scope by then and the
/// refusal writes the receipt, so this reads what `--auto` DECIDED
/// without compiling anything — the same trick
/// `the_receipt_times_every_check` uses to get a receipt cheaply.
///
/// The gate under test is the one in THIS tree, not the one at HEAD: a
/// clone alone would gate the committed script and pass or fail about
/// the wrong version (a read without its version is a guess).
fn auto_scope_of(label: &str, touch: &[&str]) -> (String, serde_json::Value) {
    auto_scope_of_with(label, touch, &[])
}

fn auto_scope_of_with(
    label: &str,
    touch: &[&str],
    replace: &[(&str, &str, &str)],
) -> (String, serde_json::Value) {
    let root = repo_root();
    let dir = boss_testing::scratch_dir(label);
    let tree = dir.join("tree");
    let git = |args: &[&str], cwd: &std::path::Path| {
        let slot = std::env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_COUNT", (slot + 1).to_string())
            .env(format!("GIT_CONFIG_KEY_{slot}"), "safe.directory")
            .env(format!("GIT_CONFIG_VALUE_{slot}"), &root)
            .output()
            .unwrap_or_else(|e| panic!("git {}: {e}", args.join(" ")));
        assert!(
            out.status.success(),
            "git {} in {} failed: {}",
            args.join(" "),
            cwd.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(
        &[
            "clone",
            "--shared",
            "--quiet",
            root.to_str().expect("utf8"),
            tree.to_str().expect("utf8"),
        ],
        &dir,
    );
    // Carry the script and all inputs to its target reader: a shared clone
    // otherwise pairs the working reader with pre-repair membership.
    for rel in [
        "infra/gate.sh",
        "infra/gate-runner/agent-cli-model-change.py",
        "infra/gate-runner/test-targets.py",
        "crates/core/boss-testing/Cargo.toml",
        "crates/core/boss-jobs/Cargo.toml",
        "crates/core/boss-jobs/tests/the_cli_agents_are_registrable_and_priced.rs",
    ] {
        // mode-bits-ok: interpreters below open these files read-only
        std::fs::copy(root.join(rel), tree.join(rel))
            .expect("carry this tree's gate and target reader into the scratch clone");
    }
    // Every grouped crate's membership (boss-jobs since backlog 0ce148fc).
    for groups in [
        "crates/core/boss-testing/tests/groups",
        "crates/core/boss-jobs/tests/groups",
    ] {
        boss_testing::create_dir(&tree.join(groups));
        for entry in std::fs::read_dir(root.join(groups)).unwrap() {
            let entry = entry.unwrap();
            if entry.path().extension().is_some_and(|ext| ext == "rs") {
                // mode-bits-ok: Rust and the reader open these declarations read-only
                std::fs::copy(entry.path(), tree.join(groups).join(entry.file_name()))
                    .expect("carry actual group membership into the scratch clone");
            }
        }
    }
    git(
        &["add", "--", "infra/gate-runner/agent-cli-model-change.py"],
        &tree,
    );
    git(
        &[
            "-c",
            "user.email=gate-scope@test",
            "-c",
            "user.name=gate-scope",
            "commit",
            "--quiet",
            "--allow-empty",
            "-am",
            "the gate under test",
        ],
        &tree,
    );
    git(&["branch", "scope-base"], &tree);
    for (rel, from, to) in replace {
        let path = tree.join(rel);
        let contents = std::fs::read_to_string(&path).expect("read mutation input");
        assert!(contents.contains(from), "{rel} must contain {from}");
        boss_testing::write_file(&path, &contents.replace(from, to));
    }
    if !replace.is_empty() {
        git(
            &[
                "-c",
                "user.email=gate-scope@test",
                "-c",
                "user.name=gate-scope",
                "commit",
                "--quiet",
                "-am",
                "mutate the agent CLI configuration",
            ],
            &tree,
        );
    }
    // An existing file is EDITED, not blanked: a real car keeps what the
    // file says, and the scope can depend on it — the recovery sheet's
    // `file =` references are part of the map (backlog 6ac90873), so a
    // sheet emptied here would derive a map no car could produce.
    for rel in touch {
        let path = tree.join(rel);
        boss_testing::create_dir(path.parent().expect("a scratch path has a parent"));
        let kept = std::fs::read_to_string(&path).unwrap_or_default();
        boss_testing::write_file(&path, &format!("{kept}-- scratch\n"));
    }

    let counter = dir.join("calls");
    let fake = dir.join("df");
    boss_testing::write_exec(
        &fake,
        &format!(
            "#!/usr/bin/env bash\n\
             n=$(cat {c} 2>/dev/null || echo 0)\n\
             echo $((n+1)) > {c}\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do if [ \"$n\" -lt 1 ]; then echo '/dev/fake 1 1 943718400 1% /'; \
             else echo '/dev/fake 1 1 1048576 99% /'; fi; done\n",
            c = counter.display()
        ),
    );
    let receipt = dir.join("receipt.json");
    let out = std::process::Command::new("bash")
        .arg(tree.join("infra/gate.sh"))
        .arg("--auto")
        .current_dir(&tree)
        .env("BOSS_GATE_DF_CMD", fake.to_str().expect("utf8"))
        .env("BOSS_GATE_MIN_FREE_GB", "12")
        .env("BOSS_GATE_RECEIPT", receipt.to_str().expect("utf8"))
        .env("BOSS_GATE_TRUNK", "scope-base")
        .output()
        .expect("run gate.sh --auto in the scratch clone");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let body = std::fs::read_to_string(&receipt).unwrap_or_else(|e| {
        panic!(
            "the refusal at the first phase must still write a receipt ({e}).\nstdout: {stdout}\nstderr: {stderr}"
        )
    });
    let parsed: serde_json::Value = serde_json::from_str(&body)
        .unwrap_or_else(|e| panic!("receipt is not JSON ({e}): {body}\nstderr: {stderr}"));
    if let Some(path) = parsed["evidence"]["integration packaging"].as_str() {
        let kept = std::fs::read_to_string(path).expect("reader evidence retained before cleanup");
        assert!(
            !kept.is_empty() && stderr.contains(&kept),
            "the complete reader stderr must remain in both evidence and the runner log"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !stderr.contains("Traceback (most recent call last)"),
        "membership refusal must be named without an interpreter traceback: {stderr}"
    );
    (stdout, parsed)
}

#[test]
fn only_model_value_changes_take_the_agent_cli_reader_lane() {
    let cli = "infra/dev/cli";
    let codex = format!("{cli}/codex-config.toml");
    let agents = format!("{cli}/agents.json");
    let config: toml::Value =
        toml::from_str(&std::fs::read_to_string(repo_root().join(&codex)).unwrap()).unwrap();
    let current = config["model"].as_str().expect("current Codex model");
    let codex_from = format!("\nmodel = \"{current}\"\n");
    let agents_from = format!("\"default_model\": \"{current}\"");
    let model_edits: [(&str, &str, &str); 2] = [
        (&codex, &codex_from, "\nmodel = \"fixture-model\"\n"),
        (
            &agents,
            &agents_from,
            "\"default_model\": \"fixture-model\"",
        ),
    ];
    let (out, receipt) = auto_scope_of_with("gate-scope-agent-cli-model", &[], &model_edits);
    assert_eq!(receipt["agent_cli_models_only"], true, "{out}");
    assert_eq!(receipt["mode"], "auto", "{out}");
    for reader in [
        "the_cli_agents_are_registrable_and_priced",
        "dev_session_sh",
        "the_cli_sessions_reach_their_doors",
    ] {
        assert!(out.contains(reader), "the lane must name {reader}: {out}");
    }
    assert_eq!(scope_of(&receipt), ["boss-jobs", "boss-testing"], "{out}");

    // Keep the same aligned model edits and change one independent field.
    // A display-name edit alone would leave the model values equal.
    let agents_config: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(repo_root().join(&agents)).unwrap()).unwrap();
    let codex_agent = agents_config
        .iter()
        .find(|agent| agent["id"] == "agent-codex")
        .expect("Codex agent declaration");
    let display_name_from = format!("\"display_name\": {}", codex_agent["display_name"]);
    let (out, receipt) = auto_scope_of_with(
        "gate-scope-agent-cli-model-and-display-name",
        &[],
        &[
            model_edits[0],
            model_edits[1],
            (
                &agents,
                &display_name_from,
                "\"display_name\": \"Gate scope fixture\"",
            ),
        ],
    );
    assert_eq!(
        receipt["agent_cli_models_only"], false,
        "display name: {out}"
    );
    assert_eq!(receipt["mode"], "full", "display name: {out}");

    for (label, path, from, to) in [
        (
            "approval",
            &codex,
            "\napproval_policy = \"on-request\"",
            "\napproval_policy = \"never\"",
        ),
        (
            "unknown-key",
            &codex,
            "\n[sandbox_workspace_write]",
            "\nnew_config_key = true\n\n[sandbox_workspace_write]",
        ),
        (
            "role",
            &agents,
            "\"role\": \"platform-admin\"",
            "\"role\": null",
        ),
        (
            "model-shape",
            &codex,
            &codex_from,
            "\nmodel = [\"fixture-model\"]\n",
        ),
    ] {
        let (out, receipt) = auto_scope_of_with(
            &format!("gate-scope-agent-cli-{label}"),
            &[],
            &[(path, from, to)],
        );
        assert_eq!(receipt["agent_cli_models_only"], false, "{label}: {out}");
        assert_eq!(receipt["mode"], "full", "{label}: {out}");
    }

    let (out, receipt) = auto_scope_of_with(
        "gate-scope-agent-cli-mixed",
        &["crates/core/boss-jobs/src/lib.rs"],
        &[(&codex, &codex_from, "\nmodel = \"fixture-model\"\n")],
    );
    assert_eq!(
        receipt["agent_cli_models_only"], false,
        "mixed change: {out}"
    );
    assert_eq!(receipt["mode"], "full", "mixed change: {out}");
}

fn scope_of(receipt: &serde_json::Value) -> Vec<String> {
    receipt
        .get("scope")
        .and_then(|s| s.as_str())
        .unwrap_or_else(|| panic!("receipt carries no scope: {receipt}"))
        .split_whitespace()
        .map(str::to_string)
        .collect()
}

/// Does this crate stand up the shared schema in a test? `TestDb::new`
/// (and `new_without`) is the one constructor that applies
/// `infra/postgres/schema/` to a fresh database, so a crate that calls
/// it reads every migration, whatever its test files are named and
/// whether or not its manifest declares a `postgres` feature.
fn stands_up_the_schema(crate_name: &str) -> bool {
    // not a tree-wide pin: it reads crates/ only to find one named crate's
    // directory, and what its callers judge is infra/gate.sh's map, which
    // scopes this crate (backlog bc978312).
    let root = repo_root();
    let manifest = std::fs::read_dir(root.join("crates"))
        .expect("crates/")
        .filter_map(Result::ok)
        .map(|tier| tier.path().join(crate_name))
        .find(|p| p.join("Cargo.toml").is_file())
        .unwrap_or_else(|| panic!("{crate_name} is not a crate under crates/*/"));
    fn mentions(dir: &std::path::Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.filter_map(Result::ok).any(|e| {
            let p = e.path();
            if p.is_dir() {
                mentions(&p)
            } else {
                p.extension().is_some_and(|x| x == "rs")
                    && std::fs::read_to_string(&p)
                        .map(|s| s.contains("TestDb::new"))
                        .unwrap_or(false)
            }
        })
    }
    mentions(&manifest.join("src")) || mentions(&manifest.join("tests"))
}

const SCRATCH_MIGRATION: &str =
    "infra/postgres/schema/99991231235959-a-scratch-migration-gates-its-readers.sql";

/// THE PACKET (backlog 4711828d). On 2026-09-16 two cars each added a
/// credentials-registry migration; `--auto` scoped each to the crates
/// whose FILES changed (boss-dispatcher-handlers, boss-testing) and never
/// ran boss-jobs, whose `credentials_pg.rs` pins the seeded rows. Both
/// gated green (receipts 4c2f15c5, 719b6e61); the train gate ran boss-jobs
/// on the assembled tree and struck all six cars aboard (train 767cfb14,
/// gate-run 06995f6c). A schema change is a change to every crate that
/// stands up the schema, and the scope has to say so.
#[test]
fn a_migration_only_car_scopes_every_crate_that_stands_up_the_schema() {
    let (stdout, receipt) = auto_scope_of("gate-scope-migration-only", &[SCRATCH_MIGRATION]);
    let scope = scope_of(&receipt);
    // The crate from the incident, and the crate that owns the fixture.
    for must in ["boss-jobs", "boss-testing"] {
        assert!(
            scope.iter().any(|c| c == must),
            "a migration-only car must scope {must} — the car that struck train 767cfb14 \
             gated without it.\nscope: {scope:?}\nstdout: {stdout}"
        );
    }
    // The HONEST predicate, not the convenient one: boss-dispatcher
    // declares no `postgres` feature and still stands up a TestDb in
    // tests/rules_wait_pg.rs. A derivation keyed on the feature flag
    // would drop it and read 13 crates where 25 read the schema.
    assert!(
        scope.iter().any(|c| c == "boss-dispatcher"),
        "boss-dispatcher stands up the schema without a `postgres` feature; a scope \
         that omits it was derived from the manifest instead of from the tests.\n\
         scope: {scope:?}"
    );
    // Every crate pulled in is one that reads the schema — nothing rides
    // in on a name or a list.
    for c in &scope {
        assert!(
            stands_up_the_schema(c),
            "{c} was scoped by a schema change but constructs no TestDb — the \
             derivation named a crate that does not read the schema.\nscope: {scope:?}"
        );
    }
    assert!(
        scope.len() >= 10,
        "the schema readers came back suspiciously few ({}) — a grep that matches \
         nothing is a map that covers nothing.\nscope: {scope:?}",
        scope.len()
    );
    // The receipt names WHY: the migration it saw and the crates it
    // pulled in for it, so a reader of the packet can tell "scoped
    // because the tree changed these crates" from "scoped because the
    // schema moved".
    let why = receipt
        .get("schema_change")
        .unwrap_or_else(|| panic!("receipt carries no schema_change field: {receipt}"));
    let paths: Vec<&str> = why
        .get("paths")
        .and_then(|p| p.as_array())
        .unwrap_or_else(|| panic!("schema_change carries no paths array: {receipt}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert_eq!(
        paths,
        vec![SCRATCH_MIGRATION],
        "schema_change.paths must name the migration the gate saw: {receipt}"
    );
    let readers: Vec<String> = why
        .get("readers")
        .and_then(|r| r.as_str())
        .unwrap_or_else(|| panic!("schema_change carries no readers: {receipt}"))
        .split_whitespace()
        .map(str::to_string)
        .collect();
    assert_eq!(
        readers, scope,
        "for a migration-only car the scope IS the readers, and the receipt must say \
         so in one place: {receipt}"
    );
    assert!(
        stdout.contains("schema change ->"),
        "the gate must say on stdout that the schema change is what widened the \
         scope.\nstdout: {stdout}"
    );
}

/// A migration beside a crate change scopes BOTH: the crate the tree
/// changed and the crates that read the schema. And the contrast — a
/// crate change with no migration pulls no reader in — pins that the
/// widening is keyed on `infra/postgres/schema/`, not on every car.
#[test]
fn a_migration_beside_a_crate_change_scopes_both() {
    // boss-expr constructs no TestDb, so it can only enter the scope
    // through its own changed file.
    assert!(
        !stands_up_the_schema("boss-expr"),
        "this test needs a crate that does NOT read the schema; pick another"
    );
    let (stdout, receipt) = auto_scope_of(
        "gate-scope-migration-and-crate",
        &[SCRATCH_MIGRATION, "crates/core/boss-expr/src/zz_scratch.rs"],
    );
    let scope = scope_of(&receipt);
    for must in ["boss-expr", "boss-jobs"] {
        assert!(
            scope.iter().any(|c| c == must),
            "a migration beside a boss-expr change must scope {must}.\nscope: {scope:?}\n\
             stdout: {stdout}"
        );
    }

    let (stdout, receipt) = auto_scope_of(
        "gate-scope-crate-only",
        &["crates/core/boss-expr/src/zz_scratch.rs"],
    );
    let scope = scope_of(&receipt);
    assert_eq!(
        scope,
        vec!["boss-expr".to_string()],
        "a crate change with no migration must not pull the schema readers in — \
         that would make every car a whole-workspace gate.\nstdout: {stdout}"
    );
    let paths = receipt
        .get("schema_change")
        .and_then(|w| w.get("paths"))
        .and_then(|p| p.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        paths.is_empty(),
        "no migration changed, so schema_change.paths must be empty: {receipt}"
    );
}

/// THE PACKET (backlog f532c345). The platform bundle grew two more
/// registries on 2026-09-18 — `infra/platform/stations/` (H4 car 1) and
/// `infra/platform/step-plugins/` (car 3), each held equal to the
/// migrations by a `*_bundle_is_the_migrations_pg.rs` pin in boss-jobs —
/// and the gate's `path_shapes` still named only `workflows/`. Measured
/// on main at #452 through the gate's own `path_map`:
/// `infra/platform/stations/repair.toml` and
/// `infra/platform/step-plugins/sign-off.toml` each derived NO crate,
/// while `infra/platform/workflows/gate-run.toml` derived boss-jobs. The
/// three bundle cars gated `boss-cli boss-jobs boss-testing` (receipts on
/// gate-runs dd939905, 531ab449, 0c6e6ac9) only because each also
/// changed Rust; a bundle-ONLY car — the ordinary kind, once the bundle
/// is the registry — would have gated lints-only and never run the pin
/// that exists to reject it (the class "a green gate only covers what it
/// runs"). Same hole, same fix as the tenant bundle (b59efe54): the
/// shape is derived from the DIRECTORY, so this walks `infra/platform/`
/// and gates one scratch row in each bundle it finds — a fourth bundle
/// is covered the day its directory appears, and a bundle the map
/// forgets names itself here.
#[test]
fn a_platform_bundle_edit_scopes_the_crate_whose_pins_hold_it_to_the_migrations() {
    let root = repo_root();
    let mut bundles: Vec<String> = std::fs::read_dir(root.join("infra/platform"))
        .expect("infra/platform/ is the platform bundle")
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    bundles.sort();
    assert!(
        bundles.len() >= 3,
        "infra/platform/ holds fewer bundle directories ({bundles:?}) than the three that \
         existed when this test was written — a walk that finds nothing pins nothing"
    );
    for bundle in &bundles {
        let scratch = format!("infra/platform/{bundle}/zz-a-scratch-row.toml");
        let (stdout, receipt) = auto_scope_of(&format!("gate-scope-bundle-{bundle}"), &[&scratch]);
        let scope = scope_of(&receipt);
        assert!(
            scope.iter().any(|c| c == "boss-jobs"),
            "a car that only edits {scratch} must scope boss-jobs — that crate holds \
             the bundle equal to the migrations, and a bundle-only car that gates \
             lints-only never runs the one test that can reject it.\n\
             scope: {scope:?}\nstdout: {stdout}"
        );
        assert!(
            stdout.contains("--auto scoping to"),
            "the gate must say it scoped for {scratch}, not fall to lints-only.\n\
             stdout: {stdout}"
        );
    }
}

/// THE PACKET (backlog 736f1bab). On 2026-11-08 train 22:32 changed the
/// backlog-item row's build executor and gated green on a scope of
/// 'boss-jobs boss-testing'; boss-dispatcher's
/// `dispatcher::model_class_tests` reads that row through
/// `boss_jobs::registry::platform_bundle_path()` and asserted the old
/// executor, so main's full gate (acd9b76e) went red and every full car
/// gate failed for ~1.6 h. The row's file is named by no literal the
/// file-input index counts: the helper is a `concat!` of a DIRECTORY.
/// So a row-only car must scope every crate that reads the row's
/// directory — boss-dispatcher by name, and the bundle's other readers
/// (the wrapper `seedable_platform_workflows()` reaches boss-dispatcher-
/// handlers and boss-cli) — and the derivation must answer the same on
/// a second run, because a scope that depends on the order `find` walks
/// the tree is not a scope a receipt can vouch for.
#[test]
fn a_protocol_row_edit_scopes_every_crate_that_reads_the_registry_row() {
    let row = "infra/platform/workflows/backlog-item.toml";
    let (stdout, receipt) = auto_scope_of("gate-scope-registry-row", &[row]);
    let scope = scope_of(&receipt);
    for must in [
        "boss-dispatcher",
        "boss-dispatcher-handlers",
        "boss-cli",
        "boss-jobs",
    ] {
        assert!(
            scope.iter().any(|c| c == must),
            "a car that only edits {row} must scope {must} — it reads the platform bundle \
             (through platform_bundle_path() or a wrapper over it), and a row-only train \
             gated without boss-dispatcher landed main red for 1.6 h (backlog 736f1bab).\n\
             scope: {scope:?}\nstdout: {stdout}"
        );
    }
    let (_, again) = auto_scope_of("gate-scope-registry-row-again", &[row]);
    assert_eq!(
        scope,
        scope_of(&again),
        "the registry readers are derived from the tree, so the same change must derive \
         the same scope twice"
    );
}

/// The other half of 736f1bab's pin: the widening is keyed on the
/// registry tree, so a docs-only car still derives no crate at all and
/// gates lints + fmt — the widening costs nothing a change does not read.
#[test]
fn a_docs_only_change_derives_no_registry_reader() {
    let doc = "docs/design/zz-a-scratch-design-reads-no-registry.md";
    let (stdout, receipt) = auto_scope_of("gate-scope-docs-only", &[doc]);
    assert!(
        scope_of(&receipt).is_empty(),
        "a docs-only car must scope no crate.\nstdout: {stdout}"
    );
    assert!(
        stdout.contains("nothing changed implies a crate"),
        "a docs-only car must say it fell to lints + fmt.\nstdout: {stdout}"
    );
    assert_eq!(
        receipt["data_only"],
        serde_json::Value::Bool(false),
        "a docs page is not registry data, so it never takes the data lane.\nstdout: {stdout}"
    );
}

/// A READER THE COMPILER IS (backlog a0d18d46). boss-jobs' build.rs
/// lists `infra/ops/verbs/` and `include_str!`s every verb into
/// `VERB_FILES`, and `ops_verbs.rs` judges each one — yet the verb
/// directory sat outside the registry scan (it read `infra/platform`
/// only) and the file-input index counts a literal naming a FILE, so a
/// car editing a verb no test names by file derived NO crate and gated
/// lints-only: a malformed verb was green on its car and red on main.
/// `agent-image-status.json` is such a verb, measured on 0291b4122. A
/// data lane that skips the compile checks is only as safe as the reader
/// set it keeps, so this is the reader it must never lose.
#[test]
fn a_verb_edit_scopes_the_crate_that_compiles_every_verb_in() {
    let verb = "infra/ops/verbs/agent-image-status.json";
    let (stdout, receipt) = auto_scope_of("gate-scope-verb-compiled-in", &[verb]);
    let scope = scope_of(&receipt);
    assert!(
        scope.iter().any(|c| c == "boss-jobs"),
        "a car that only edits {verb} must scope boss-jobs: its build.rs compiles every \
         verb in and ops_verbs.rs judges each one, so skipping it gates a malformed verb \
         green.\nscope: {scope:?}\nstdout: {stdout}"
    );
}

/// THE DATA LANE (backlog a0d18d46, David 2026-10-31: "fewer changes
/// requiring compiling"). A change whose every path is registry data —
/// a protocol row, a station, a dispatcher rule, an ops verb — moves no
/// Rust source, so the workspace clippy and the default-feature build
/// can only repeat the base's verdict; the lane skips those two and says
/// so on the receipt (`data_only`). What it must NOT skip is any reader:
/// the derived scope still runs whole, and its `test build` compiles the
/// build scripts and `include_str!`s that read the data. So the lane is
/// held to two things here — it engages on a row-only change WITH every
/// reader the row has (the crates 736f1bab named), and a change that
/// also moves a .rs file never takes it.
#[test]
fn a_registry_only_change_skips_the_compile_checks_and_keeps_every_reader() {
    let row = "infra/platform/workflows/backlog-item.toml";
    let (stdout, receipt) = auto_scope_of("gate-scope-data-lane", &[row]);
    assert_eq!(
        receipt["data_only"],
        serde_json::Value::Bool(true),
        "a row-only car must take the data lane and record it.\nstdout: {stdout}"
    );
    assert!(
        stdout.contains("gate: --auto data only"),
        "the gate must say why clippy and the build did not run.\nstdout: {stdout}"
    );
    let scope = scope_of(&receipt);
    for must in [
        "boss-dispatcher",
        "boss-dispatcher-handlers",
        "boss-cli",
        "boss-jobs",
    ] {
        assert!(
            scope.iter().any(|c| c == must),
            "the data lane must keep {must}, a reader of {row}: it skips the compile \
             checks, never a reader.\nscope: {scope:?}\nstdout: {stdout}"
        );
    }

    let code = "crates/core/boss-jobs/src/lib.rs";
    let (mixed_out, mixed) = auto_scope_of("gate-scope-data-lane-mixed", &[row, code]);
    assert_eq!(
        mixed["data_only"],
        serde_json::Value::Bool(false),
        "a change that also edits {code} moves Rust, so it must run clippy and the \
         build.\nstdout: {mixed_out}"
    );
    assert!(
        !mixed_out.contains("gate: --auto data only"),
        "a mixed change must not announce the data lane.\nstdout: {mixed_out}"
    );
}

/// A rule moves no Rust and no crate compiles one in, so a change of
/// rules alone runs the tests that read them and not the whole of every
/// crate those tests live in (backlog a0d18d46: 406 programs, 2,084 s,
/// for one rule). What it must keep is each way a test reaches a rule,
/// and a change it cannot place must keep the wider scope.
#[test]
fn a_change_of_rules_alone_runs_the_tests_that_read_them() {
    let rule = "infra/dispatcher/rules/run-car-probes-on-train-arrived.toml";
    let (out, receipt) = auto_scope_of("gate-scope-rules-only", &[rule]);
    assert_eq!(receipt["rules_only"], true, "{out}");
    assert_eq!(receipt["data_only"], true, "{out}");
    let rows = |files: &[&str]| {
        std::process::Command::new("python3")
            .arg("infra/gate-runner/rule-readers.py")
            .args(files)
            .current_dir(repo_root())
            .output()
            .expect("run rule-readers.py")
    };
    let named = rows(&[rule]);
    assert!(named.status.success(), "{named:?}");
    let named = String::from_utf8(named.stdout).expect("utf8");
    for (reader, how) in [
        (
            "boss-dispatcher test:dispatcher_rules_seed ",
            "a shared module of its test",
        ),
        (
            "boss-dispatcher-handlers lib a_probed_car_aboard_the_train_gets_one_bounded_request",
            "the rule by name",
        ),
        (
            "boss-jobs lib failure_facts::",
            "a constant that stands below another test",
        ),
        (
            "boss-dispatcher-handlers lib handlers::verdict_streak::",
            "a helper its unit tests share",
        ),
        (
            "boss-testing test:github_act_sh ",
            "a script that reads the directory",
        ),
        (
            "boss-testing test:codebase_metrics_sh ",
            "a script that counts the rules",
        ),
    ] {
        assert!(
            named.lines().any(|l| l.starts_with(reader)),
            "{reader}reads the rules through {how} and must run:\n{named}"
        );
    }
    // Programs, as the 406 above were counted: a crate's own unit tests are
    // one program, run once for each reader in it.
    let programs = named
        .lines()
        .filter_map(|l| l.rsplit_once(' ').map(|(program, _)| program))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    assert!(
        programs < 300,
        "{programs} programs is no longer a narrow lane:\n{named}"
    );

    // Beside another kind of row, and for a rule this tree does not hold,
    // every reading crate runs whole.
    let (out, mixed) = auto_scope_of(
        "gate-scope-rules-and-a-verb",
        &[rule, "infra/ops/verbs/agent-image-status.json"],
    );
    assert_eq!(mixed["rules_only"], false, "{out}");
    assert_eq!(mixed["data_only"], true, "{out}");
    let gone = rows(&["infra/dispatcher/rules/no-such-rule.toml"]);
    assert_eq!(gone.status.code(), Some(1), "{gone:?}");
    assert!(gone.stdout.is_empty(), "{gone:?}");
}

/// Each step a read may be taken through, in a tree written for it. A
/// roster that follows one step and stops leaves the test out in silence
/// (review 2246516e of car 52008472, F1), so the whole roster is held, and
/// a step the selector cannot follow must keep the wider scope.
#[test]
fn a_rules_readers_are_followed_through_every_step() {
    let dir = boss_testing::scratch_dir("rule-readers-steps");
    let put = |path: &str, text: &str| {
        let at = dir.join(path);
        boss_testing::create_dir(at.parent().expect("a parent"));
        boss_testing::write_file(&at, text);
    };
    let unit = |body: &str| format!("#[cfg(test)]\nmod tests {{\n{body}\n}}\n");
    let rule = "infra/dispatcher/rules/one.toml";
    put(rule, "");
    put("infra/reads.sh", "ls infra/dispatcher/rules\n");
    put("infra/calls.sh", "bash infra/reads.sh\n");
    put("infra/calls-the-caller.sh", "bash infra/calls.sh\n");
    put("infra/names-it.sh", "echo \"run reads.sh first\" >&2\n");
    put("infra/says-and-runs.sh", "echo \"$(infra/reads.sh)\"\n");
    let shell = "crates/core/boss-testing/tests";
    for script in ["calls-the-caller", "names-it", "says-and-runs"] {
        put(
            &format!("{shell}/{}_sh.rs", script.replace('-', "_")),
            &format!("const SCRIPT: &str = \"infra/{script}.sh\";\n"),
        );
    }
    let demo = "crates/core/demo/src";
    put(
        &format!("{demo}/lib.rs"),
        "#[cfg(test)]\nmod support;\nmod chain;\nmod constant;\nmod library;\nmod none;\nmod typed;\n",
    );
    put(
        &format!("{demo}/support.rs"),
        "pub const DIR: &str = \"infra/dispatcher/rules\";\n\n\
         fn inner() -> String {\n    read(\"infra/dispatcher/rules\")\n}\n\n\
         pub fn outer() -> String {\n    inner()\n}\n\n\
         pub struct Table;\n\n\
         impl Table {\n    pub fn load() -> String {\n        outer()\n    }\n}\n\n\
         pub fn unrelated() {}\n",
    );
    for (file, used) in [
        ("chain", "crate::support::outer()"),
        ("constant", "read(crate::support::DIR)"),
        ("library", "boss_testing::table()"),
        ("none", "crate::support::unrelated()"),
        ("typed", "crate::support::Table::load()"),
    ] {
        put(
            &format!("{demo}/{file}.rs"),
            &unit(&format!(
                "    #[test]\n    fn {file}_case() {{\n        {used};\n    }}"
            )),
        );
    }
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .expect("run git");
        assert!(done.status.success(), "{done:?}");
    };
    let rows = || {
        git(&["add", "-A"]);
        std::process::Command::new("python3")
            .arg(repo_root().join("infra/gate-runner/rule-readers.py"))
            .arg(rule)
            .current_dir(&dir)
            .output()
            .expect("run rule-readers.py")
    };
    git(&["init", "-q"]);
    let named = rows();
    assert!(named.status.success(), "{named:?}");
    let roster = |out: &std::process::Output| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let mut want = vec![
        "boss-testing test:calls_the_caller_sh calls_the_caller_sh",
        "boss-testing test:says_and_runs_sh says_and_runs_sh",
        "demo lib chain_case",
        "demo lib constant_case",
        "demo lib support::",
        "demo lib typed_case",
    ];
    assert_eq!(roster(&named), want, "{named:?}");

    // boss-testing is every crate's test library, so a read in it is
    // followed across crates.
    put(
        "crates/core/boss-testing/src/lib.rs",
        "fn found() -> String {\n    read(\"infra/dispatcher/rules\")\n}\n\n\
         pub fn table() -> String {\n    found()\n}\n",
    );
    let named = rows();
    want.insert(4, "demo lib library_case");
    assert_eq!(roster(&named), want, "{named:?}");

    put(
        &format!("{demo}/none.rs"),
        &unit(
            "    use crate::support::outer as other;\n\n    #[test]\n    fn none_case() {\n        other();\n    }",
        ),
    );
    let renamed = rows();
    assert_eq!(renamed.status.code(), Some(1), "{renamed:?}");
    assert!(renamed.stdout.is_empty(), "{renamed:?}");
}

/// A rule's readers open test databases, so they run at the width the
/// wide runner would take on the same allocation, not at its cap (review
/// 2246516e of car 52008472, F2).
#[test]
fn a_rules_readers_run_at_the_wide_runners_width() {
    for (rules_only, want) in [("1", "2"), ("0", "4")] {
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                "eval \"$(sed -n '/^run_reader_tests() {/,/^}/p' infra/gate.sh)\"\n\
                 run_declared_pins() { echo \"width=$CARGO_BUILD_JOBS\"; }\n\
                 READERS=(x)\nrun_reader_tests",
            ])
            .current_dir(repo_root())
            .env("AUTO_RULES_ONLY", rules_only)
            .env("CARGO_BUILD_JOBS", "4")
            .env_remove("BOSS_TEST_BINARIES_WIDE")
            .env_remove("BOSS_TEST_POSTGRES_ADMIN_URL")
            .output()
            .expect("run run_reader_tests");
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && said.lines().any(|l| l == format!("width={want}")),
            "rules only {rules_only}: {out:?}"
        );
    }
}

/// THE PACKET (backlog 1b52c278). Train #470's car 4f1ba1f9 edited
/// `docs/tenant-contract.md` (one sentence on the tenant.toml row)
/// without touching `CONTRACT` in boss-cli's tenant.rs. The equality pin
/// `the_contract_doc_carries_the_codes_table` lives in boss-cli, which
/// the car did not change, so neither the car's gate nor the train gate
/// (both `--auto`, both scoped to boss-gateway) ran it; origin/main went
/// red on that pin at 04:38Z and struck the next car gated on top of it
/// (5e4951a4) — the FIRST time the pin ran at all.
///
/// Measured through the gate's own `file_input_index` at #471: 191
/// (path, crate) pairs, and `docs/tenant-contract.md` in none of them.
/// The index counted a repo-relative literal only inside a crate's
/// `tests/` directory and, elsewhere, only a `../`-escaping one — and
/// the pin is a `#[cfg(test)]` module under `src/` that reads the doc
/// through `boss_testing::repo_root().join("docs/tenant-contract.md")`,
/// which is neither. Eight (path, crate) pairs sat outside the map for
/// the same reason (estate.toml, sor-ports.env, pod-build.env,
/// as-gate-uid.sh, access.toml, tax.toml, this doc). The idiom is the
/// discriminator the index lacked: a literal that is the argument of
/// `.join(` is a path being read, not a sentence that mentions one, so
/// the gate now counts it under `src/` too. This gates a scratch edit to
/// the doc and asserts the crate holding its pin is in scope.
#[test]
fn a_doc_a_test_module_reads_by_repo_path_scopes_the_crate_that_pins_it() {
    // The doc's path is read off the pin's own source rather than
    // restated here: a repo-path literal in this file would be a second
    // reader the index counts (this crate), and a pin that stops
    // reading the doc must fail by name rather than pass about nothing.
    let pin = read("crates/orchestrators/boss-cli/src/tenant.rs");
    let doc = pin
        .split("repo_root().join(\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .find(|p| p.starts_with("docs/"))
        .unwrap_or_else(|| {
            panic!(
                "boss-cli's tenant.rs no longer reads a doc through repo_root().join(\"docs/…\") — \
                 move this test to whichever crate pins the contract doc now"
            )
        })
        .to_string();
    let (stdout, receipt) = auto_scope_of("gate-scope-doc-read-by-a-pin", &[&doc]);
    let scope = scope_of(&receipt);
    assert!(
        scope.iter().any(|c| c == "boss-cli"),
        "a car that only edits {doc} must scope boss-cli — that crate's tenant.rs holds \
         the doc's table equal to CONTRACT, and a docs-only car that gates lints-only \
         never runs the pin that exists to reject it (train #470).\n\
         scope: {scope:?}\nstdout: {stdout}"
    );
    assert!(
        stdout.contains("--auto scoping to"),
        "the gate must say it scoped for {doc}, not fall to lints-only.\nstdout: {stdout}"
    );
}

/// A document's declared tree-wide readers already run in every scoped
/// gate. Selecting their entire crate repeats hundreds of unrelated
/// script tests (urgent271a2f6e measured34 minutes for a record fold).
#[test]
fn a_document_read_only_by_tree_wide_pins_does_not_select_the_whole_crate() {
    let reader = read("crates/core/boss-testing/tests/the_vsm_mapping_outlives_its_code.rs");
    let doc = reader
        .split("repo_root().join(\"")
        .skip(1)
        .filter_map(|rest| rest.split('"').next())
        .find(|p| p.starts_with("docs/"))
        .expect("the mapping pin reads its decision record");
    let (stdout, receipt) = auto_scope_of("gate-scope-doc-tree-wide-readers", &[doc]);
    assert!(
        !scope_of(&receipt).iter().any(|c| c == "boss-testing"),
        "tree-wide document readers must remain checked without selecting all boss-testing: {stdout}"
    );
    let marker = tree_wide_file_marker();
    for pin in [
        "the_vsm_mapping_outlives_its_code",
        "a_retired_crate_is_superseded_not_dead",
    ] {
        let source = read(&format!("crates/core/boss-testing/tests/{pin}.rs"));
        assert!(
            source.lines().any(|line| marker.is_match(line)),
            "{pin} must remain an actual declared tree-wide target"
        );
    }
}

#[test]
fn file_input_scope_keeps_non_global_readers_and_does_not_duplicate_global_targets() {
    let root = repo_root();
    let out = std::process::Command::new("python3")
        .arg(root.join("infra/tests/gate-input-scope-test.py"))
        .current_dir(root)
        .output()
        .expect("run hermetic controls against the gate's actual scanner");
    assert!(
        out.status.success(),
        "input scanner controls failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The recovery sheet's source and the manifest the incident edited,
/// both read off the tree rather than restated here — a repo-path
/// literal in this file would make this crate a reader the index counts,
/// and a sheet that moves must fail this test by name rather than let it
/// pass about a file nobody reads.
fn the_sheet_and_the_backup_manifest() -> (String, String) {
    let reader = read("crates/orchestrators/boss-cli/src/recovery.rs");
    let sheet = reader
        .lines()
        .find_map(|l| l.trim().strip_prefix("pub const SOURCE: &str = \""))
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| {
            panic!(
                "boss-cli's recovery.rs no longer names its sheet in `pub const SOURCE` — \
                 move this test to wherever the recovery sheet is read now"
            )
        })
        .to_string();
    let manifest = read(&sheet)
        .lines()
        .filter_map(|l| l.trim().strip_prefix("file = \""))
        .filter_map(|rest| rest.split('"').next())
        .find(|p| p.ends_with("boss-backup.yaml"))
        .unwrap_or_else(|| {
            panic!(
                "{sheet} no longer names the backup manifest by `file =` — pick another of \
                 its `file =` references for this test"
            )
        })
        .to_string();
    (sheet, manifest)
}

/// THE CAR THAT EARNED THIS (backlog 6ac90873, review 298f7808). Car
/// 594df586 edited only the backup manifest. boss-cli reads that file —
/// not by naming it, but because the recovery sheet names it as a
/// `file =` and recovery.rs's `the_roads_the_runbooks_held_are_on_the_sheet`
/// resolves every such reference against the tree. The index counted the
/// sheet's own readers and stopped there, so `--auto` derived boss-testing
/// alone, the car went green, and the test was red on its head. A file a
/// data file names by `file =` is read by every crate that reads that
/// data file.
#[test]
fn a_file_the_recovery_sheet_names_scopes_the_crate_that_reads_the_sheet() {
    let (_, manifest) = the_sheet_and_the_backup_manifest();
    let (stdout, receipt) = auto_scope_of("gate-scope-file-ref-hop", &[&manifest]);
    let scope = scope_of(&receipt);
    assert!(
        scope.iter().any(|c| c == "boss-cli"),
        "a car that only edits {manifest} must scope boss-cli — the recovery sheet names it \
         by `file =` and boss-cli's recovery tests read it through the sheet, which is how \
         car 594df586 gated green with that test red on its head.\n\
         scope: {scope:?}\nstdout: {stdout}"
    );
}

/// …and the sheet itself. recovery.rs names it in `pub const SOURCE` and
/// joins the CONST, not the literal, so neither the `.join(` idiom nor the
/// tests/ rule counted it: an edit to the sheet alone scoped boss-cli out
/// too, and the triage of 6ac90873 asked for exactly this check.
#[test]
fn the_recovery_sheet_scopes_the_crate_that_names_it_in_a_const() {
    let (sheet, _) = the_sheet_and_the_backup_manifest();
    let (stdout, receipt) = auto_scope_of("gate-scope-const-path", &[&sheet]);
    let scope = scope_of(&receipt);
    assert!(
        scope.iter().any(|c| c == "boss-cli"),
        "a car that only edits {sheet} must scope boss-cli, whose recovery.rs holds its path \
         in a `const` and renders and tests the sheet from it.\n\
         scope: {scope:?}\nstdout: {stdout}"
    );
}

/// The line `--auto` prints naming the tree-wide pins it will run, if
/// it printed one.
fn tree_wide_line(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .find(|l| l.starts_with("gate: tree-wide pins"))
        .map(str::to_string)
}

/// THE CAR THAT EARNED THIS (backlog c87ad472). Car 622c6944 changed a
/// Svelte page and nothing else, so `--auto` derived web + dispatcher
/// and never ran boss-testing — and the page added a hard-coded public
/// mirror URL, which `the_public_mirror_url_lives_once` refuses by
/// scanning `apps/web/src`. A pin that scans the TREE reads paths no
/// file-level map can attribute to its crate, so it ran first on the
/// train's assembled gate and struck ~16 cars. A tree-wide pin now
/// declares itself in its own header and every scoped gate runs it,
/// whatever the scope.
#[test]
fn a_web_only_car_still_runs_the_tree_wide_pins() {
    // Built, not spelled: a whole repo-path literal in this file names
    // the scratch page the clone then holds, and the gate's file-input
    // index would map it to THIS crate — the fixture scoping itself.
    let page = format!("apps/web/src/{}", "zz-a-scratch-page.svelte");
    let (stdout, receipt) = auto_scope_of("gate-auto-tree-wide-pins-web", &[&page]);
    assert!(
        !scope_of(&receipt).iter().any(|c| c == "boss-testing"),
        "the fixture is a web-only car, whose derived scope must NOT already hold \
         boss-testing — else this proves nothing.\nstdout: {stdout}"
    );
    let line = tree_wide_line(&stdout).unwrap_or_else(|| {
        panic!("a web-only --auto gate must name the tree-wide pins it runs.\nstdout: {stdout}")
    });
    assert!(
        line.contains("the_public_mirror_url_lives_once"),
        "the pin whose absence struck train 11bda216 must be among them: {line}"
    );
}

/// …and a car whose scope already holds the pin's crate runs that
/// crate's whole suite, pins included — naming them again would run
/// them twice.
#[test]
fn a_car_scoped_to_the_pins_crate_does_not_run_them_twice() {
    let (stdout, receipt) = auto_scope_of(
        "gate-auto-tree-wide-pins-in-scope",
        // This is a declared target even when automatic discovery is disabled.
        &["crates/core/boss-testing/tests/gate_sh.rs"],
    );
    assert!(
        scope_of(&receipt).iter().any(|c| c == "boss-testing"),
        "the fixture must scope boss-testing.\nstdout: {stdout}"
    );
    if let Some(line) = tree_wide_line(&stdout) {
        assert!(
            !line.contains("the_public_mirror_url_lives_once"),
            "boss-testing is in scope, so its pins ride its own test run: {line}"
        );
    }
}

#[test]
fn an_unowned_integration_source_refuses_with_a_receipt() {
    let (_, receipt) = auto_scope_of(
        "gate-auto-unowned-integration-source",
        &[
            "crates/core/boss-testing/tests/zz_a_scratch_pin.rs",
            "crates/core/boss-testing/tests/zz_a_\"quoted\"_scratch.rs",
        ],
    );
    assert_eq!(receipt["verdict"], "refused");
    let reason = receipt["refused_because"].as_str().unwrap();
    assert!(reason.starts_with("unread integration packaging"));
    assert!(
        reason.contains("reader exit 1"),
        "reader status lost: {reason}"
    );
    assert!(
        reason.contains("integration source coverage differs")
            && reason.contains("zz_a_scratch_pin"),
        "the receipt must retain the actual reader diagnostic: {reason}"
    );
    assert!(
        reason.contains("\"quoted\""),
        "diagnostic quoting lost: {reason}"
    );
    assert!(receipt["evidence"]["integration packaging"].is_string());
    assert_eq!(receipt["checks"].as_array().unwrap().len(), 0);
}

/// The gateway's two route-coverage pins, by name. Read off the source's
/// own marker rather than restated as a list of what should be there:
/// the question is whether the gate runs what the file DECLARES.
const GATEWAY_ROUTE_PINS: [&str; 2] = [
    "every_api_path_the_web_fetches_is_routed",
    "no_service_route_is_shadowed_by_the_catch_all",
];

/// THE PACKET (backlog cb2157f9). Map car R3 was web-only: it added a
/// fetch of `/api/yard/routes` to a page and nothing to the gateway, so
/// `--auto` derived no crate and the gateway's
/// `every_api_path_the_web_fetches_is_routed` — which reads
/// `apps/web/src` for exactly this — never ran. The read 404'd at the
/// human door after train #718 (dc9006f1), the FIFTH time that shape
/// shipped. The tree-wide mechanism (c87ad472) ran only whole
/// `tests/*.rs` files, and the gateway's pins are unit tests in the
/// binary, beside the private route table they probe. A single test
/// under `src/` now declares itself with a `// tree-wide pin` line
/// above it, and every scoped gate runs it with its own crate's test
/// binary.
#[test]
fn a_web_only_car_runs_the_gateways_route_coverage_pins() {
    let page = format!("apps/web/src/{}", "zz-a-scratch-page.svelte");
    let (stdout, receipt) = auto_scope_of("gate-auto-tree-wide-gateway-pins", &[&page]);
    assert!(
        !scope_of(&receipt).iter().any(|c| c == "boss-gateway"),
        "the fixture is a web-only car, whose derived scope must NOT already hold \
         boss-gateway — else this proves nothing.\nstdout: {stdout}"
    );
    let line = tree_wide_line(&stdout).unwrap_or_else(|| {
        panic!("a web-only --auto gate must name the tree-wide pins it runs.\nstdout: {stdout}")
    });
    for pin in GATEWAY_ROUTE_PINS {
        assert!(
            line.contains(pin),
            "`{pin}` reads apps/web/src, which no changed-file map attributes to \
             boss-gateway, so a web-only car must run it (backlog cb2157f9): {line}"
        );
    }
}

/// …and a car that changes the gateway runs its whole suite, the two
/// route pins included, so they are not named a second time.
#[test]
fn a_car_scoped_to_the_gateway_runs_its_route_pins_once() {
    let (stdout, receipt) = auto_scope_of(
        "gate-auto-tree-wide-gateway-in-scope",
        &["crates/core/boss-gateway/src/zz_a_scratch.rs"],
    );
    assert!(
        scope_of(&receipt).iter().any(|c| c == "boss-gateway"),
        "the fixture must scope boss-gateway.\nstdout: {stdout}"
    );
    if let Some(line) = tree_wide_line(&stdout) {
        for pin in GATEWAY_ROUTE_PINS {
            assert!(
                !line.contains(pin),
                "boss-gateway is in scope, so `{pin}` rides its own test run: {line}"
            );
        }
    }
}

/// THE PACKET's second half (backlog bc978312), measured 2026-09-26: of
/// the files that `read_dir` a top-level tree joined onto the repo root,
/// two carried no marker and so never ran on a scoped gate — boss-testing's
/// `a_lint_that_cannot_read_does_not_say_clean.rs` (two tests walk every
/// shell under `infra/`) and the `test_db` unit test that walks `crates/`
/// for a hand-spelled scratch-database prefix. Both now declare
/// themselves, and `a_tree_walk_declares_itself_tree_wide` refuses the
/// next one.
#[test]
fn the_unmarked_tree_walks_found_by_bc978312_now_run_on_a_web_only_car() {
    let page = format!("apps/web/src/{}", "zz-a-scratch-page.svelte");
    let (stdout, _) = auto_scope_of("gate-auto-tree-wide-bc978312", &[&page]);
    let line = tree_wide_line(&stdout).unwrap_or_else(|| {
        panic!("a web-only --auto gate must name the tree-wide pins it runs.\nstdout: {stdout}")
    });
    for pin in [
        "a_lint_that_cannot_read_does_not_say_clean",
        "no_test_file_spells_the_scratch_prefix_itself",
    ] {
        assert!(line.contains(pin), "`{pin}` walks a top-level tree: {line}");
    }
}

/// THE PACKET (backlog 757a67bd). Car 6bbe1fba added one dispatcher rule
/// file, `--auto` derived boss-events boss-nats boss-dispatcher
/// boss-testing, and its gate was green — while the new rule's trigger
/// had nothing upstream, which boss-dispatcher-handlers'
/// `every_shipped_trigger_has_something_upstream` exists to refuse. It
/// reads the rules through `boss_testing::dispatcher_rules_dir()`, a call
/// the file-input index cannot see, so the red landed on main (#770) and
/// the next train, scoped off its own consist, missed it too. A rule file
/// now implies the handlers crate.
#[test]
fn a_changed_dispatcher_rule_scopes_the_handlers_crate() {
    // Built, not spelled, for the reason `a_web_only_car_still_runs_the_
    // tree_wide_pins` gives: a whole repo-path literal here is indexed.
    let rule = format!("infra/dispatcher/{}/{}", "rules", "zz-a-scratch-rule.toml");
    let (stdout, receipt) = auto_scope_of("gate-auto-rule-scopes-handlers", &[&rule]);
    let scope = scope_of(&receipt);
    assert!(
        scope.iter().any(|c| c == "boss-dispatcher-handlers"),
        "a car that only changes a dispatcher rule file must scope \
         boss-dispatcher-handlers, whose cascade test reads every rule \
         (backlog 757a67bd).\nscope: {scope:?}\nstdout: {stdout}"
    );
}

/// The crates whose `src/` or `tests/` call `dispatcher_rules_dir(` —
/// every crate that reads the authored rule registry through the one
/// helper, found by walking the source rather than listed here.
fn crates_calling_the_rules_helper() -> Vec<String> {
    // not a tree-wide pin: it reads crates/ to find the helper's callers,
    // and what its caller judges is infra/gate.sh's map, which derives
    // the same set at run time and scopes this crate (backlog a6100e01).
    fn calls(dir: &std::path::Path) -> bool {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return false;
        };
        entries.filter_map(Result::ok).any(|e| {
            let p = e.path();
            if p.is_dir() {
                calls(&p)
            } else {
                p.extension().is_some_and(|x| x == "rs")
                    && std::fs::read_to_string(&p)
                        .map(|s| s.contains("dispatcher_rules_dir("))
                        .unwrap_or(false)
            }
        })
    }
    let mut out = Vec::new();
    for tier in std::fs::read_dir(repo_root().join("crates"))
        .expect("crates/")
        .filter_map(Result::ok)
    {
        for krate in std::fs::read_dir(tier.path())
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
        {
            let dir = krate.path();
            if dir.join("Cargo.toml").is_file()
                && (calls(&dir.join("src")) || calls(&dir.join("tests")))
            {
                out.push(krate.file_name().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

/// THE PACKET (backlog a6100e01). The line above was the second crate
/// added to the rule-file shape by hand after a red: boss-dispatcher-
/// handlers joined it only once #770 had landed main red. Measured the
/// day it landed, boss-testing still sat outside it — four of its tests
/// (`a_judged_verb_declares_its_timeout.rs`, `prune_registry_versions_
/// sh.rs`, `read_publish_checks_sh.rs`, `tag_release_sh.rs`) read the
/// rules through `boss_testing::dispatcher_rules_dir()`, no literal names
/// a rule file for the file-input index to see, and none is a tree-wide
/// pin, so a car editing the publish-checks or prune rule ran none of
/// them. A list of callers rots the moment a new one is written; the
/// scope is DERIVED from the calls, and this holds it to every caller.
#[test]
fn a_changed_dispatcher_rule_scopes_every_crate_that_reads_the_rules() {
    let callers = crates_calling_the_rules_helper();
    // Non-vacuous: the crate from #770 and the crate this packet found
    // missing are both callers, so a walk that found neither proves
    // nothing about the scope below.
    for must in ["boss-dispatcher-handlers", "boss-testing"] {
        assert!(
            callers.iter().any(|c| c == must),
            "{must} calls boss_testing::dispatcher_rules_dir(), and the walk did not \
             find it — the walk is broken.\ncallers: {callers:?}"
        );
    }
    let rule = format!("infra/dispatcher/{}/{}", "rules", "zz-a-scratch-rule.toml");
    let (stdout, receipt) = auto_scope_of("gate-auto-rule-scopes-its-readers", &[&rule]);
    let scope = scope_of(&receipt);
    let missing: Vec<&String> = callers
        .iter()
        .filter(|c| !scope.iter().any(|s| s == *c))
        .collect();
    assert!(
        missing.is_empty(),
        "a car that only changes a dispatcher rule file must scope every crate that \
         reads the rules through boss_testing::dispatcher_rules_dir(); these call it \
         and were left out: {missing:?} (backlog a6100e01).\nscope: {scope:?}\n\
         stdout: {stdout}"
    );
}

/// …and, whatever a car or a train changes, the cascade test runs: it
/// walks the whole rules directory AND every crate's handler emits, so a
/// red it would see can already be on main — a train scoped off its
/// consist carried #770's red through #771 green (backlog 757a67bd).
#[test]
fn a_web_only_car_runs_the_dispatcher_cascade_pin() {
    let page = format!("apps/web/src/{}", "zz-a-scratch-page.svelte");
    let (stdout, receipt) = auto_scope_of("gate-auto-tree-wide-cascade", &[&page]);
    assert!(
        !scope_of(&receipt)
            .iter()
            .any(|c| c == "boss-dispatcher-handlers"),
        "the fixture is a web-only car, whose derived scope must NOT already hold \
         boss-dispatcher-handlers — else this proves nothing.\nstdout: {stdout}"
    );
    let line = tree_wide_line(&stdout).unwrap_or_else(|| {
        panic!("a web-only --auto gate must name the tree-wide pins it runs.\nstdout: {stdout}")
    });
    assert!(
        line.contains("every_shipped_trigger_has_something_upstream"),
        "the dispatcher cascade test must run on every scoped gate: {line}"
    );
}

/// …and so does the brief's reading of CLAUDE.md (review e207853d,
/// 2026-10-20). boss-cli renders every builder brief's pre-flight
/// invariant from CLAUDE.md's `Before pushing` entry and refuses to
/// render ANY lane's brief when that entry records no measurement. A
/// CLAUDE.md-only car selects no crate — the name has no slash for the
/// file-input index and no shape line maps it — so the docs edit that
/// re-words the measurement gated green and would have stopped dispatch.
#[test]
fn a_claude_md_only_car_runs_the_briefs_reading_of_it() {
    let (stdout, receipt) = auto_scope_of("gate-auto-tree-wide-claude-md", &["CLAUDE.md"]);
    assert!(
        !scope_of(&receipt).iter().any(|c| c == "boss-cli"),
        "the fixture is a CLAUDE.md-only car, whose derived scope must NOT already hold \
         boss-cli — else this proves nothing.\nstdout: {stdout}"
    );
    let line = tree_wide_line(&stdout).unwrap_or_else(|| {
        panic!(
            "a CLAUDE.md-only --auto gate must name the tree-wide pins it runs.\nstdout: {stdout}"
        )
    });
    assert!(
        line.contains("the_preflight_cost_is_the_measurement_the_doors_entry_records"),
        "the brief's reading of CLAUDE.md must run on every scoped gate: {line}"
    );
}

/// A single test named as a cargo FILTER can match nothing — a test
/// renamed, a module moved from the binary to the library — and a
/// filtered run that matched nothing is a green run that tested nothing.
/// The gate refuses that: every named pin must report `ok` in its own
/// run's output. `gate.sh --self-test` holds the shell half; this holds
/// that the self-test still asks.
#[test]
fn a_tree_wide_pin_that_reports_no_result_is_refused() {
    let out = gate_cmd(&["--self-test"])
        .output()
        .expect("run gate.sh --self-test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success()
            && stdout.contains("a tree-wide pin that reports no result is refused"),
        "gate.sh --self-test must prove that a named tree-wide pin with no `ok` line \
         fails the check.\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// THE PACKET (backlog 43587b6f). Gate-run 3faa181f went red on "no bin
/// target named `boss-cli` in `boss-cli` package" with no test failing:
/// the classifier named a bin pin's test binary after its crate's
/// DIRECTORY, and boss-cli's binary is `boss`. The name now comes from
/// the crate's Cargo.toml; `gate.sh --self-test` classifies a pin in a
/// boss-cli-shaped crate and refuses anything but `bin:boss`, and this
/// holds that the self-test still asks.
#[test]
fn a_bin_pin_runs_under_the_binarys_cargo_name() {
    let out = gate_cmd(&["--self-test"])
        .output()
        .expect("run gate.sh --self-test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("a bin pin runs under the binary's cargo name"),
        "gate.sh --self-test must prove a tree-wide pin in a bin crate's module is run as \
         `cargo test --bin <the [[bin]] name>`, not the crate directory's name.\n\
         stdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// THE PACKET (backlog 18e58c96). A wrapped prose comment in boss-cli's
/// `train/judged_red.rs` began "// tree-wide pin no car changed", and the
/// declaration regex took any following word, so a pure string test
/// became a gate pin by accident. The marker is now the whole line or
/// the marker and an em dash; `gate.sh --self-test` runs the declaration
/// scan over a fixture holding both shapes and both prose shapes, and
/// this holds that the self-test still asks.
#[test]
fn a_prose_line_declares_no_tree_wide_pin() {
    let out = gate_cmd(&["--self-test"])
        .output()
        .expect("run gate.sh --self-test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("and a prose line declares no pin"),
        "gate.sh --self-test must prove a comment that merely begins with the words \
         `tree-wide pin` declares nothing.\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// ---- the hosting door's gate half (a479faf7; design 01c3cc3f reader 3) ----

/// The lint the gate runs the edit level through, by name.
const EDIT_LEVEL_LINT: &str = "a-car-stays-under-the-edit-level";

/// A synthetic tree carrying this tree's gate, its lint libs, the REAL
/// tier map and the edit-level lint; `main` holds the tree, a `car`
/// branch adds one core file and one doc. The instance is a one-shot
/// HTTP server on a loopback port answering `edit_level` as the case
/// says — the lint reads it the way the gate's other live lint reads
/// the registry, through `BOSS_JOBS_URL`.
struct LevelTree {
    dir: std::path::PathBuf,
    tree: std::path::PathBuf,
}

impl LevelTree {
    fn new(tag: &str) -> LevelTree {
        let dir = boss_testing::scratch_dir(&format!("gate-edit-level-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        boss_testing::copy_lint_libs(&tree);
        boss_testing::copy_gate_sh(&tree);
        for rel in [
            "infra/platform/tiers.toml",
            &format!("infra/lint/{EDIT_LEVEL_LINT}.sh"),
        ] {
            let to = tree.join(rel);
            boss_testing::create_dir(to.parent().unwrap());
            std::fs::copy(repo_root().join(rel), &to)
                .unwrap_or_else(|e| panic!("carry {rel} into the synthetic tree: {e}"));
        }
        boss_testing::write_file(
            &tree.join("infra/lint/workspace-declares-what-it-runs.sh"),
            "#!/usr/bin/env bash\nexit 0\n",
        );
        for web in ["apps/web", "apps/simulator", "libs/web-kit"] {
            boss_testing::create_dir(&tree.join(web));
        }
        let t = LevelTree { dir, tree };
        t.vcs(&["init", "-q", "-b", "main"]);
        t.vcs(&["add", "."]);
        t.commit("the tree");
        t.vcs(&["checkout", "-q", "-b", "car"]);
        for (rel, body) in [
            ("docs/a.md", "# a\n"),
            ("crates/core/boss-a/src/lib.rs", "// a\n"),
        ] {
            let to = t.tree.join(rel);
            boss_testing::create_dir(to.parent().unwrap());
            boss_testing::write_file(&to, body);
        }
        t.vcs(&["add", "."]);
        t.commit("the car");
        let bin = t.dir.join("bin");
        boss_testing::create_dir(&bin);
        for tool in ["cargo", "bun"] {
            boss_testing::write_exec(&bin.join(tool), "#!/usr/bin/env bash\nexit 0\n");
        }
        boss_testing::write_exec(
            &t.dir.join("df"),
            "#!/usr/bin/env bash\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do echo '/dev/fake 1 1 943718400 1% /'; done\n",
        );
        t
    }

    fn vcs(&self, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&self.tree)
            .output()
            .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn commit(&self, msg: &str) {
        self.vcs(&[
            "-c",
            "user.email=edit-level@test",
            "-c",
            "user.name=edit-level",
            "commit",
            "-q",
            "-m",
            msg,
        ]);
    }

    /// Serve `body` (a JSON object, or a 404 when `None`) to every
    /// request on a loopback port, in a thread that answers a bounded
    /// number of connections and then stops.
    fn instance(body: Option<&'static str>) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().take(8) {
                let Ok(mut s) = stream else { break };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let resp = match body {
                    Some(b) => format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\nconnection: close\r\n\r\n{b}",
                        b.len()
                    ),
                    None => "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\
                             connection: close\r\n\r\n"
                        .to_string(),
                };
                let _ = s.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}")
    }

    fn quick(&self, jobs_url: &str) -> std::process::Output {
        let path = std::env::var("PATH").unwrap_or_default();
        std::process::Command::new("bash")
            .arg(self.tree.join("infra/gate.sh"))
            .arg("--quick")
            .env("BOSS_GATE_RECEIPT", nested_receipt())
            .current_dir(&self.tree)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("BOSS_GATE_DF_CMD", self.dir.join("df"))
            .env("BOSS_GATE_MIN_FREE_GB", "12")
            .env("BOSS_GATE_TRUNK", "main")
            .env("BOSS_TRUNK_REF", "main")
            .env("GIT_CEILING_DIRECTORIES", "")
            .env("BOSS_JOBS_URL", jobs_url)
            // The public mirror declares BOSS_ESTATE=none (backlog
            // 3e63662c), under which the lint reads no level; every case
            // here is about the level it reads.
            .env_remove("BOSS_ESTATE")
            // And BOSS_TRUNK=none (backlog 2d28df78), refused beside the
            // BOSS_TRUNK_REF above.
            .env_remove("BOSS_TRUNK")
            .output()
            .expect("run gate.sh --quick")
    }
}

impl Drop for LevelTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn both(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// THE REFUSAL. A car whose diff against the trunk touches a path
/// closer to the core than the instance's edit level admits is a red
/// naming the lint, the FIRST offending path, its tier and the level
/// with both ranks — the same sentence `boss dispatch` prints, from
/// the one predicate. A doc beside it is not named: only the first
/// path above.
#[test]
fn the_gate_refuses_a_car_whose_diff_crosses_the_edit_level_naming_the_path_and_the_level() {
    let tree = LevelTree::new("refuses");
    let out = tree.quick(&LevelTree::instance(Some(
        r#"{"edit_level":"tenants","manifest":"/opt/boss/tenant/seeds/tenant.toml"}"#,
    )));
    let t = both(&out);
    assert_eq!(
        out.status.code(),
        Some(1),
        "a crossing is the car's red:\n{t}"
    );
    assert!(t.contains(EDIT_LEVEL_LINT), "{t}");
    assert!(
        t.contains("edit level `tenants` (rank 3) does not admit `crates/core/boss-a/src/lib.rs`"),
        "names the level and the first offending path:\n{t}"
    );
    assert!(t.contains("`core` (rank 1)"), "names the path's tier:\n{t}");
    assert!(
        !t.contains("does not admit `docs/a.md`"),
        "only the first path above:\n{t}"
    );
    assert!(t.contains("check(s) failed"), "{t}");
}

/// THE CONTROLS. The same car under `core` is clean; an instance that
/// declares no level (`null`) or has no level door at all (404 — a
/// server from before this car) enforces nothing and says so; and a
/// dark instance is CANNOT ANSWER, which `--quick` warns about and the
/// gate proper refuses (the generic pin on live-reading lints).
#[test]
fn the_edit_level_lint_admits_under_core_under_no_level_and_under_no_level_door() {
    let tree = LevelTree::new("admits");
    for (tag, body) in [
        ("core", Some(r#"{"edit_level":"core","manifest":"/m"}"#)),
        ("null", Some(r#"{"edit_level":null,"manifest":null}"#)),
        ("404", None),
    ] {
        let out = tree.quick(&LevelTree::instance(body));
        let t = both(&out);
        assert_eq!(out.status.code(), Some(0), "[{tag}] admitted:\n{t}");
        assert!(t.contains("pre-flight: clean"), "[{tag}] {t}");
        if tag != "core" {
            assert!(
                t.contains("no edit level"),
                "[{tag}] says nothing is enforced rather than staying silent:\n{t}"
            );
        }
    }
    let out = tree.quick("http://[::1]:9");
    let t = both(&out);
    assert_eq!(out.status.code(), Some(0), "--quick warns:\n{t}");
    assert!(
        t.contains(&format!("WARNING — '{EDIT_LEVEL_LINT}' could not answer")),
        "{t}"
    );
}

/// A MODE THE PARSER ACCEPTS MUST BE NAMED WHERE MODES ARE LISTED.
///
/// THE COST, paid twice (packet 410e21e2). `--lint` is `--quick` plus a
/// clippy scoped to the crates the tree changed. Its own comment in
/// gate.sh records why it was added on 2026-08-28: a car went red on
/// clippy alone, costing a gate and a re-gate — about 22 minutes of
/// cluster time — for two unused imports. On 2026-09-21 an agent spent
/// a gate on a redundant closure, having run `--quick`, because the
/// flag that would have caught it appeared in exactly one place a
/// reader ever sees: the unknown-arg error, which you reach only by
/// getting it wrong.
///
/// THE PAIR (CLAUDE.md §9a). The set of modes lives in the `case` block
/// that parses them and in the usage header that advertises them. They
/// cannot be collapsed — one is control flow, the other is the comment
/// a reader opens the file for — so the pair is pinned, and this test
/// names the flag that drifted.
#[test]
fn every_mode_the_parser_accepts_is_named_in_the_usage_header() {
    let gate = read("infra/gate.sh");
    let lines: Vec<&str> = gate.lines().collect();

    let parse_at = lines
        .iter()
        .position(|l| l.contains("while [ $# -gt 0 ]; do"))
        .expect("infra/gate.sh no longer parses its arguments in a while loop");

    // The header is everything above the parser; the flags are the arms
    // of the `case`, read as `--name)`.
    let (header, parser) = lines.split_at(parse_at);
    let header = header.join("\n");

    let mut missing: Vec<&str> = Vec::new();
    let mut found = 0usize;
    for line in parser {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("--") else {
            continue;
        };
        let Some(name) = rest.split(')').next() else {
            continue;
        };
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
            continue;
        }
        found += 1;
        let flag = &t[..name.len() + 2];
        if !header.contains(flag) {
            missing.push(flag);
        }
    }

    assert!(
        found >= 5,
        "only {found} mode(s) were read out of the parser — the shape this test reads has \
         changed, and a pin that matches nothing passes while proving nothing"
    );
    assert!(
        missing.is_empty(),
        "infra/gate.sh accepts {missing:?} but its usage header never names them. \
         A mode a reader cannot find is a mode nobody runs: --lint went unnamed there \
         and cost two gates to clippy errors it would have caught (packet 410e21e2)."
    );
}

/// `--quick` NAMES THE MODE THAT CLOSES THE GAP IT REPORTS.
///
/// `--quick` ends by stating, correctly, that clippy and the suites are
/// unproven. That is the moment a builder decides whether to push, and
/// stating a gap while withholding the remedy is what sent a gate after
/// a redundant closure. The line that names the gap must name `--lint`.
#[test]
fn the_quick_exit_names_the_mode_that_proves_clippy() {
    let gate = read("infra/gate.sh");
    let lines: Vec<&str> = gate.lines().collect();

    let quick_at = lines
        .iter()
        .position(|l| l.contains("if [ \"$QUICK\" -eq 1 ]; then"))
        .expect("infra/gate.sh no longer has a --quick early exit");
    let lint_at = lines
        .iter()
        .position(|l| l.contains("if [ \"$LINT\" -eq 1 ]; then"))
        .expect("infra/gate.sh no longer has a --lint branch");
    assert!(quick_at < lint_at, "the --quick branch precedes --lint");

    // Only what --quick itself PRINTS, so a comment mentioning --lint
    // somewhere in the file cannot satisfy this.
    let printed: Vec<&&str> = lines[quick_at..lint_at]
        .iter()
        .filter(|l| {
            let t = l.trim_start();
            t.starts_with("echo ") && !t.starts_with('#')
        })
        .collect();
    assert!(
        !printed.is_empty(),
        "the --quick branch prints nothing — this pin reads the wrong lines"
    );

    let unproven: Vec<&&&str> = printed.iter().filter(|l| l.contains("unproven")).collect();
    assert!(
        !unproven.is_empty(),
        "--quick no longer says what it leaves unproven; the honest edge of its claim \
         is the whole reason it is not a gate"
    );
    assert!(
        unproven.iter().any(|l| l.contains("--lint")),
        "--quick reports clippy as unproven without naming `--lint`, the mode that \
         proves it in seconds (packet 410e21e2). The lines it prints: {unproven:?}"
    );
}

/// THE DOORS LIST IS WHERE A SESSION LOOKS, so the door has to be there.
///
/// CLAUDE.md §Doors says a door that stops being true is a defect worth
/// a car. "Before pushing" named only `--quick` — true, but the half
/// that leaves clippy unproven — so every session read the cheaper door
/// and paid for the gap at the gate.
#[test]
fn the_doors_list_names_the_mode_that_proves_clippy() {
    let doc = read("CLAUDE.md");
    let door = doc
        .split("- **Before pushing")
        .nth(1)
        .and_then(|rest| rest.split("\n\n- **").next())
        .expect("CLAUDE.md §Doors no longer carries a `Before pushing` entry");
    assert!(
        door.contains("--lint"),
        "the `Before pushing` door names only the pre-flight. `infra/gate.sh --lint` is \
         the same pre-flight plus a scoped clippy, and clippy is the red class the door \
         exists to prevent (packet 410e21e2). The entry as written:\n{door}"
    );
}

/// `--lint` RUNS THE CHECK THE GATE'S FIRST ACT RUNS.
///
/// MEASURED on origin/main 1d917084, 2026-09-23 (backlog d8637703).
/// `scope_self_test` is build-free and was called on only two paths, `-p`
/// and `--auto` — the gate's own. Gate-run 1f412b9e went red before any
/// check ran, on `gate.sh scope self-test FAIL: a script boss-testing
/// executes implies boss-testing -> [boss-jobs boss-testing], wanted
/// [boss-testing]`, and no receipt was written. The branch had passed
/// `--lint` twice. A pre-flight that skips the check the gate runs first
/// vouches for a tree the gate refuses in its first second.
///
/// Read out of the `--lint` branch rather than run: `--lint` compiles
/// (clippy), and `scope_self_test` is silent on success, so a run could
/// not tell "held" from "never asked". The call must precede the scope
/// it vouches for — `crates_from_paths` is the map it tests.
#[test]
fn lint_runs_the_scope_self_test_before_the_scope_it_vouches_for() {
    let gate = read("infra/gate.sh");
    let lines: Vec<&str> = gate.lines().collect();
    let start = lines
        .iter()
        .position(|l| l.trim_end() == "if [ \"$LINT\" -eq 1 ]; then")
        .expect("infra/gate.sh no longer has a --lint branch");
    let len = lines[start..]
        .iter()
        .position(|l| *l == "fi")
        .expect("the --lint branch never closes at column 0");
    let branch = &lines[start..start + len];

    let scope = branch
        .iter()
        .position(|l| {
            let t = l.trim_start();
            !t.starts_with('#') && t.contains("crates_from_paths")
        })
        .expect("the --lint branch no longer derives its scope from crates_from_paths");
    match branch.iter().position(|l| l.trim() == "scope_self_test") {
        Some(at) => assert!(
            at < scope,
            "the --lint branch calls scope_self_test AFTER crates_from_paths — it derives \
             the clippy scope from a map it has not yet checked:\n{}",
            branch.join("\n")
        ),
        None => panic!(
            "the --lint branch never calls scope_self_test, so a stale scope fixture passes \
             the pre-flight and reds the gate before any check runs (gate-run 1f412b9e, \
             backlog d8637703). The branch reads:\n{}",
            branch.join("\n")
        ),
    }
}

/// EVERY FUNCTION IS DEFINED ABOVE ITS FIRST TOP-LEVEL CALLER.
///
/// bash defines a function when execution reaches its definition, so a
/// top-level line that calls one defined further down answers `command
/// not found` — and inside `$(...)` that is an empty string, not an
/// error, so the surrounding test simply goes the other way. MEASURED on
/// origin/main 1d917084 (backlog d8637703, reported by builder run
/// 2094f5d9): the `-p` refusal ran `$(schema_touched)` at :1167 and the
/// function was defined at :1207, so the refusal printed `schema_touched:
/// command not found` and silently dropped the line saying a schema
/// change widened the scope.
///
/// Read for EVERY function, not only that one, because the shape is the
/// file's and not the function's: the script is one long top-level
/// program with its functions defined inline, where the next one moved
/// or added is the next instance. Only column-0 definitions (`name() {`
/// through a column-0 `}`) and only call-shaped uses count — a statement
/// start, `$(`, `if`, `!`, `then`, `do`, or after `;`, `&`, `|` — so a
/// function's name inside a sentence an `echo` prints does not (`check`
/// is one: "nothing to check." is printed above `check()`).
#[test]
fn every_gate_function_is_defined_above_its_first_top_level_caller() {
    let gate = read("infra/gate.sh");
    let lines: Vec<&str> = gate.lines().collect();

    let def = regex::Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*)\(\) \{").expect("definition regex");
    let mut defined: Vec<(String, usize)> = Vec::new();
    let mut in_body = vec![false; lines.len()];
    let mut i = 0;
    while i < lines.len() {
        let Some(name) = def.captures(lines[i]).map(|c| c[1].to_string()) else {
            i += 1;
            continue;
        };
        if !defined.iter().any(|(n, _)| *n == name) {
            defined.push((name, i));
        }
        let end = lines[i..]
            .iter()
            .position(|l| *l == "}")
            .map_or(lines.len() - 1, |n| i + n);
        in_body[i..=end].iter_mut().for_each(|b| *b = true);
        i = end + 1;
    }
    assert!(
        defined.len() >= 20,
        "only {} function definition(s) were read out of infra/gate.sh — the shape this \
         test reads has changed, and a pin that matches nothing passes while proving nothing",
        defined.len()
    );

    let mut called = 0usize;
    let mut early: Vec<String> = Vec::new();
    for (name, at) in &defined {
        let call = regex::Regex::new(&format!(
            r"(?:^|[;&|(]\s*|\bthen\s+|\bdo\s+|\bif\s+|!\s+){}(?:\s|$|\)|;)",
            regex::escape(name)
        ))
        .expect("call regex");
        let first = lines.iter().enumerate().find(|(k, l)| {
            let t = l.trim();
            !in_body[*k] && !t.starts_with('#') && call.is_match(t)
        });
        if let Some((k, l)) = first {
            called += 1;
            if k < *at {
                early.push(format!(
                    "{name}: called at line {}, defined at line {}: {}",
                    k + 1,
                    at + 1,
                    l.trim()
                ));
            }
        }
    }
    assert!(
        called >= 10,
        "only {called} function(s) were found called at top level — the call shape this \
         test reads has changed, and a pin that matches nothing passes while proving nothing"
    );
    assert!(
        early.is_empty(),
        "infra/gate.sh calls a function above its definition, which bash answers with \
         `command not found` (backlog d8637703):\n{}",
        early.join("\n")
    );
}

/// THE PRE-FLIGHT CHECKS THE TREE IT LIVES IN, SO IT REFUSES TO CLAIM ANOTHER.
///
/// Measured 2026-09-22 on one worktree, one commit, one second (backlog
/// 67adb415): `bash /work/boss/infra/gate.sh --lint` from a builder's
/// worktree printed "no crate implied by the tree - skipping clippy",
/// while `bash infra/gate.sh --lint` there said "clippy on boss-testing".
/// The script `cd`s to its own tree, so an absolute path asked every git
/// question of the clean main checkout — and then printed "pre-flight:
/// clean, and clippy saw the crates this tree changed", which is false
/// and is the sentence a builder reads.
///
/// So a caller standing in a DIFFERENT git tree is refused before any
/// check runs, and the refusal names the command that checks the
/// caller's tree. A caller inside the script's own tree — the gate
/// runner, CI, every other test in this file — is untouched.
#[test]
fn run_from_another_tree_the_pre_flight_refuses_rather_than_checking_its_own() {
    let caller = boss_testing::scratch_dir("gate-sh-other-tree");
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&caller)
        .status()
        .expect("git init");
    assert!(init.success(), "git init in {}", caller.display());

    let out = gate_cmd(&["--quick"])
        .current_dir(&caller)
        .output()
        .expect("run gate.sh");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "gate.sh run by absolute path from another git tree must refuse (exit 2), \
         not check its own tree and call it yours. stderr:\n{stderr}"
    );
    let caller_real = std::fs::canonicalize(&caller).expect("canonicalize caller");
    assert!(
        stderr.contains(&caller_real.display().to_string())
            && stderr.contains("bash infra/gate.sh"),
        "the refusal names the caller's tree and the command that checks it:\n{stderr}"
    );
}

// ---------------------------------------------------------------------
// The roster runs its lints at once (backlog dc5b6302)
// ---------------------------------------------------------------------
//
// MEASURED 2026-09-24 (a72cd3e5, run d3928d0b): fmt plus 90 lints took
// 106 s serially, the slowest single lint 10 s, and 117 pre-flights that
// day spent about 2.3 h of builder time waiting on them. So the roster
// runs its lints concurrently, bounded, and replays each one's record in
// roster order. What must NOT change with it is everything a reader of a
// red gate relies on: the failing lint is named, its own words sit in its
// own `::group::` block (the block the gate runner lifts into the
// receipt's failure detail), the run still fails, and every check still
// carries its own duration.

/// A git repository holding this tree's `infra/gate.sh` and what it
/// sources, the pinned-first lint, the lints a test plants, and stubs for
/// everything the gate proper runs by name — `cargo`, `bun`, the three
/// lints it calls outside the roster, a `df` with plenty — so the only
/// thing that can decide a verdict is the roster.
struct RosterTree {
    dir: std::path::PathBuf,
    tree: std::path::PathBuf,
}

impl RosterTree {
    fn new(tag: &str, lints: &[(&str, &str)]) -> RosterTree {
        let dir = boss_testing::scratch_dir(&format!("gate-roster-{tag}"));
        let tree = dir.join("tree");
        boss_testing::create_dir(&tree.join("infra/lint/lib"));
        boss_testing::copy_gate_sh(&tree);
        boss_testing::write_exec(
            &tree.join("infra/lint/workspace-declares-what-it-runs.sh"),
            "#!/usr/bin/env bash\nexit 0\n",
        );
        // Called BY PATH by the gate proper, so each is executable, and
        // each declares itself out of the roster the way the real ones do.
        for called in [
            "an-image-sourced-tenant-passes-its-check.sh",
            "no-snapshot-arrays.sh",
            "svelte-check.sh",
        ] {
            boss_testing::write_exec(
                &tree.join("infra/lint").join(called),
                "#!/usr/bin/env bash\n# consist: skip — a stub the gate proper runs by path\nexit 0\n",
            );
        }
        // The test runner the gate's two cargo test checks call by path
        // (backlog 2d234222): stubbed like cargo below, since what this
        // tree tests is the roster, not a test run — but keeping the
        // runner's contract with the receipt: `build` clears the state
        // dir's summary and `run` writes one, so a receipt read here says
        // whose summary it carries (review 465e723f F4, backlog c0259ecc).
        boss_testing::write_exec(
            &tree.join("infra/cargo-test-wide.sh"),
            "#!/usr/bin/env bash\n\
             case $1 in\n\
             build) mkdir -p \"$2\" && rm -f \"$2/summary.json\" ;;\n\
             run) printf '%s\\n' '{\"width\":1,\"stub\":\"this gate\"}' > \"$2/summary.json\" ;;\n\
             esac\n",
        );
        for (name, body) in lints {
            boss_testing::write_exec(&tree.join("infra/lint").join(name), body);
        }
        for web in ["apps/web", "apps/simulator", "libs/web-kit"] {
            boss_testing::create_dir(&tree.join(web));
        }
        let bin = dir.join("bin");
        boss_testing::create_dir(&bin);
        for tool in ["cargo", "bun"] {
            boss_testing::write_exec(&bin.join(tool), "#!/usr/bin/env bash\nexit 0\n");
        }
        boss_testing::write_exec(
            &dir.join("df"),
            "#!/usr/bin/env bash\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do echo '/dev/fake 1 1 943718400 1% /'; done\n",
        );
        boss_testing::create_dir(&dir.join("shared"));
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."][..],
            &[
                "-c",
                "user.email=gate-roster@test",
                "-c",
                "user.name=gate-roster",
                "commit",
                "-q",
                "-m",
                "the gate under test",
            ][..],
        ] {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&tree)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        RosterTree { dir, tree }
    }

    fn receipt_path(&self) -> std::path::PathBuf {
        self.dir.join("receipt.json")
    }

    /// The gate with `args`, stdout and stderr into ONE file, the way the
    /// gate runner captures `gate.log` — so a `::group::` block and the
    /// lint's stderr can be read in the order a reader of that log sees.
    fn run(&self, args: &[&str]) -> (Option<i32>, String) {
        self.run_with(args, &[])
    }

    /// `run`, with `env` set last so it overrides the fixture's own.
    ///
    /// CARGO_TARGET_DIR is the fixture's own, always. Inherited, it is
    /// the OUTER gate's target dir — /gate-target/target when this suite
    /// runs inside a gate — and this nested gate, a plain repository
    /// that `wt_isolate_target_dir` leaves alone, would read and write
    /// that gate's test-runner state (review 465e723f F4).
    fn run_with(&self, args: &[&str], env: &[(&str, &str)]) -> (Option<i32>, String) {
        let log = self.dir.join("gate.log");
        let file = std::fs::File::create(&log).expect("create gate.log");
        let path = std::env::var("PATH").unwrap_or_default();
        let mut cmd = std::process::Command::new("bash");
        cmd.arg(self.tree.join("infra/gate.sh"))
            .args(args)
            .current_dir(&self.tree)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("CARGO_TARGET_DIR", self.dir.join("target"))
            .env("BOSS_GATE_DF_CMD", self.dir.join("df"))
            .env("BOSS_GATE_MIN_FREE_GB", "12")
            .env("BOSS_GATE_RECEIPT", self.receipt_path())
            .env("BOSS_GATE_TRUNK", "HEAD")
            .env("GIT_CEILING_DIRECTORIES", "")
            .env("ROSTER_TEST_DIR", self.dir.join("shared"));
        for (k, v) in env {
            cmd.env(k, v);
        }
        let status = cmd
            .stdin(std::process::Stdio::null())
            .stdout(file.try_clone().expect("clone gate.log"))
            .stderr(file)
            .status()
            .expect("run gate.sh");
        let text = std::fs::read_to_string(&log).expect("read gate.log");
        (status.code(), text)
    }
}

impl Drop for RosterTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The lines inside `::group::gate: <name>` … `::endgroup::`.
fn group_block(log: &str, name: &str) -> Vec<String> {
    let open = format!("::group::gate: {name}");
    log.lines()
        .skip_while(|l| *l != open)
        .skip(1)
        .take_while(|l| *l != "::endgroup::")
        .map(str::to_string)
        .collect()
}

/// A FAILING LINT IS STILL NAMED AND STILL FAILS THE RUN, run concurrently.
///
/// The gate proper, so there is a receipt to read. Three lints beside the
/// pinned first: a slow one that passes, the one that fails — printing a
/// line on each stream — and a quick one after it. The failing lint must
/// be named in the `GATE FAIL` line, in the closing count, and as `fail`
/// in the receipt; its words must be inside its OWN group block and no
/// one else's; the checks must be reported in roster order, not in the
/// order they finished; and the slow lint must carry its own two seconds,
/// not the instant it took to replay its record.
#[test]
fn a_failing_lint_is_still_named_and_still_fails_the_run() {
    let tree = RosterTree::new(
        "a-failing-lint",
        &[
            (
                "a-slow-pass.sh",
                "#!/usr/bin/env bash\nsleep 2\necho 'a-slow-pass: scanned 1 thing'\nexit 0\n",
            ),
            (
                "b-fails.sh",
                "#!/usr/bin/env bash\n\
                 echo 'b-fails: read 3 files'\n\
                 echo 'b-fails: VIOLATION at x.rs:1 — the words a reader needs' >&2\n\
                 exit 1\n",
            ),
            ("c-quick-pass.sh", "#!/usr/bin/env bash\nexit 0\n"),
        ],
    );
    let (code, log) = tree.run(&[]);
    assert_eq!(
        code,
        Some(1),
        "a lint that found a violation fails the run:\n{log}"
    );
    assert!(
        log.contains("GATE FAIL: b-fails (exit 1"),
        "the failing lint is named where it fails:\n{log}"
    );
    assert!(
        log.contains("gate: 1 check(s) failed: b-fails"),
        "the closing line names exactly the failing lint:\n{log}"
    );

    let block = group_block(&log, "b-fails");
    assert!(
        block.iter().any(|l| l == "b-fails: read 3 files")
            && block
                .iter()
                .any(|l| l == "b-fails: VIOLATION at x.rs:1 — the words a reader needs"),
        "the lint's stdout AND stderr sit inside its own ::group:: block — the block the \
         gate runner lifts into the failure detail. The block reads:\n{block:#?}\n{log}"
    );
    assert!(
        !block.iter().any(|l| l.contains("a-slow-pass")),
        "another lint's words leaked into b-fails's block:\n{block:#?}"
    );
    assert!(
        group_block(&log, "a-slow-pass")
            .iter()
            .any(|l| l == "a-slow-pass: scanned 1 thing"),
        "a passing lint's words stay in its own block:\n{log}"
    );

    let raw = std::fs::read_to_string(tree.receipt_path())
        .unwrap_or_else(|e| panic!("the gate proper writes a receipt ({e}):\n{log}"));
    let receipt: serde_json::Value =
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("the receipt is JSON ({e}): {raw}"));
    assert_eq!(receipt["verdict"], "failed", "{raw}");
    let checks = receipt["checks"]
        .as_array()
        .unwrap_or_else(|| panic!("the receipt carries a checks array: {raw}"));
    let at = |name: &str| {
        checks
            .iter()
            .position(|c| c["name"] == name)
            .unwrap_or_else(|| panic!("{name} is missing from the receipt's checks: {raw}"))
    };
    let order = [
        "workspace-declares-what-it-runs",
        "a-slow-pass",
        "b-fails",
        "c-quick-pass",
    ]
    .map(at);
    assert!(
        order.windows(2).all(|w| w[0] < w[1]),
        "the checks are reported in ROSTER order, whatever order they finished in: {raw}"
    );
    assert_eq!(checks[at("b-fails")]["result"], "fail", "{raw}");
    let slow = checks[at("a-slow-pass")]["seconds"]
        .as_u64()
        .unwrap_or_else(|| panic!("a-slow-pass carries its seconds: {raw}"));
    assert!(
        slow >= 2,
        "a-slow-pass slept two seconds and the receipt says {slow} — the duration must be \
         the lint's own, not the time it took to replay its record: {raw}"
    );
}

/// A NESTED GATE LEAVES THE OUTER GATE'S TEST SUMMARY ALONE, AND A GATE
/// CLAIMS ONLY A TEST RUN IT RAN (review 465e723f F4, backlog c0259ecc).
///
/// gate.sh removed `<target>/cargo-test-wide/summary.json` at top level,
/// in every invocation past `--roster`, `--self-test` included — so a
/// gate.sh run by a test inside a gate, inheriting that gate's
/// CARGO_TARGET_DIR, deleted the outer gate's summary and nulled the
/// receipt's `test_binaries`. Reproduced by the reviewer with a plain
/// clone and `--self-test`; a plain repository is what this fixture is.
/// The summary is cleared by the runner's own `build` half now, and the
/// receipt reads it only when this gate's `test` check ran, so `null`
/// still means "no test run happened HERE" without deleting anyone's.
#[test]
fn a_nested_gate_leaves_the_outer_test_summary_and_claims_only_its_own_run() {
    let tree = RosterTree::new("test-summary", &[]);
    let state = tree.dir.join("target/cargo-test-wide");
    boss_testing::create_dir(&state);
    let summary = state.join("summary.json");
    let outer = "{\"width\":4,\"marker\":\"the outer gate\"}\n";
    boss_testing::write_file(&summary, outer);

    let (code, log) = tree.run(&["--self-test"]);
    assert_eq!(code, Some(0), "gate.sh --self-test:\n{log}");
    assert_eq!(
        std::fs::read_to_string(&summary).ok().as_deref(),
        Some(outer),
        "a nested gate.sh --self-test deleted or changed the outer gate's test summary:\n{log}"
    );

    let receipt = |log: &str| -> serde_json::Value {
        let raw = std::fs::read_to_string(tree.receipt_path())
            .unwrap_or_else(|e| panic!("the gate writes a receipt ({e}):\n{log}"));
        serde_json::from_str(&raw).unwrap_or_else(|e| panic!("the receipt is JSON ({e}): {raw}"))
    };

    // A gate that writes a receipt and runs no test: the disk floor lets
    // it start (the first df answers plenty) and refuses it at its first
    // check (every later one answers 1 MB). The summary lying in its
    // target dir is not its own, so it carries none and deletes none.
    let calls = tree.dir.join("df-calls");
    let shrinking = tree.dir.join("df-shrinking");
    boss_testing::write_exec(
        &shrinking,
        &format!(
            "#!/usr/bin/env bash\n\
             n=$(cat '{calls}' 2>/dev/null || echo 0)\n\
             echo $((n + 1)) > '{calls}'\n\
             avail=943718400\n\
             [ \"$n\" -eq 0 ] || avail=1024\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do echo \"/dev/fake 1 1 $avail 1% /\"; done\n",
            calls = calls.display()
        ),
    );
    let (_, log) = tree.run_with(
        &[],
        &[("BOSS_GATE_DF_CMD", shrinking.to_str().expect("utf8"))],
    );
    let r = receipt(&log);
    assert_eq!(r["verdict"], "refused", "{r}\n{log}");
    assert!(
        !log.contains("::group::gate: test"),
        "the refused leg ran no test:\n{log}"
    );
    assert_eq!(
        r["test_binaries"],
        serde_json::Value::Null,
        "a gate that ran no test claimed a summary it did not write: {r}"
    );
    assert_eq!(
        std::fs::read_to_string(&summary).ok().as_deref(),
        Some(outer),
        "a gate that ran no test deleted a summary it did not write:\n{log}"
    );
    std::fs::remove_file(tree.receipt_path()).expect("remove the refused receipt");

    // The gate proper runs both halves and carries the summary ITS run wrote.
    let (_, log) = tree.run(&[]);
    let r = receipt(&log);
    assert_eq!(
        r["test_binaries"]["stub"], "this gate",
        "the receipt carries this gate's own test run: {r}\n{log}"
    );
}

/// THE ROSTER RUNS ITS LINTS AT ONCE — AND A SERIAL-LANE LINT ALONE.
///
/// Two lints that each wait (up to five seconds) to see the other one
/// running: run one at a time, the first gives up and fails. Two more
/// that declare `# preflight: serial` and each hold one shared thing
/// (a directory only one can create): run at once, the second finds it
/// held and fails. `--quick` is clean only when the pool is concurrent
/// AND the serial lane is serial.
#[test]
fn the_roster_runs_its_lints_at_once_and_its_serial_lane_one_at_a_time() {
    let rendezvous = |me: &str, other: &str| {
        format!(
            "#!/usr/bin/env bash\n\
             : \"${{ROSTER_TEST_DIR:?}}\"\n\
             touch \"$ROSTER_TEST_DIR/{me}\"\n\
             for _ in $(seq 1 50); do [ -e \"$ROSTER_TEST_DIR/{other}\" ] && exit 0; sleep 0.1; done\n\
             echo '{me}: {other} never ran while I did — the roster ran its lints one at a time' >&2\n\
             exit 1\n"
        )
    };
    let holder = |me: &str| {
        format!(
            "#!/usr/bin/env bash\n\
             # preflight: serial — a test lint that holds one thing another reader shares\n\
             : \"${{ROSTER_TEST_DIR:?}}\"\n\
             if ! mkdir \"$ROSTER_TEST_DIR/held\" 2>/dev/null; then\n\
             \x20   echo '{me}: another serial-lane lint held the shared thing beside me' >&2\n\
             \x20   exit 1\n\
             fi\n\
             sleep 0.5\n\
             rmdir \"$ROSTER_TEST_DIR/held\"\n"
        )
    };
    let (a, b) = (
        rendezvous("pair-a", "pair-b"),
        rendezvous("pair-b", "pair-a"),
    );
    let (x, y) = (holder("lane-x"), holder("lane-y"));
    let tree = RosterTree::new(
        "at-once",
        &[
            ("lane-x.sh", &x),
            ("lane-y.sh", &y),
            ("pair-a.sh", &a),
            ("pair-b.sh", &b),
        ],
    );
    let (code, log) = tree.run(&["--quick"]);
    assert_eq!(
        code,
        Some(0),
        "the pool must run its lints concurrently and the serial lane one at a time:\n{log}"
    );
    assert!(
        log.contains("pre-flight: clean"),
        "--quick closes clean when every lint passed:\n{log}"
    );
}

/// `--serial-lane` LISTS WHAT THE LINTS DECLARE, AND REFUSES A MUTE ONE.
///
/// Same rule as the consist skip, for the same reason: a lint says in its
/// own header that it must not run beside another reader of what it
/// reads, and says why — a bare declaration nobody explained is one
/// nobody can later judge, so it is refused by name, in the listing and
/// in the roster the pre-flight runs from.
#[test]
fn a_serial_lane_declaration_names_its_reason_or_is_refused() {
    let tree = skeleton(
        "boss-gate-serial-lane",
        &[
            (
                "declared.sh",
                "#!/usr/bin/env bash\n\
                 # A lint that reads the live record.\n\
                 # preflight: serial — reads the live jobs API, one reader at a time\n\
                 exit 0\n",
            ),
            (
                "plain.sh",
                "#!/usr/bin/env bash\n# An ordinary static check.\nexit 0\n",
            ),
        ],
    );
    let out = skeleton_gate(&tree, "--serial-lane")
        .output()
        .expect("run the skeleton's gate.sh --serial-lane");
    assert!(
        out.status.success(),
        "--serial-lane refused: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "infra/lint/declared.sh\treads the live jobs API, one reader at a time\n",
        "exactly the lint whose header declares the serial lane, with its reason"
    );
    let _ = std::fs::remove_dir_all(tree.parent().expect("skeleton has a parent"));

    let mute = skeleton(
        "boss-gate-serial-lane-mute",
        &[(
            "mute.sh",
            "#!/usr/bin/env bash\n# preflight: serial\nexit 0\n",
        )],
    );
    for mode in ["--serial-lane", "--roster"] {
        let out = skeleton_gate(&mute, mode)
            .output()
            .unwrap_or_else(|e| panic!("run the skeleton's gate.sh {mode}: {e}"));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !out.status.success(),
            "{mode} accepted a serial-lane declaration with no reason: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(
            stderr.contains("infra/lint/mute.sh") && stderr.contains("preflight: serial"),
            "{mode}'s refusal names the lint and the line it wants: {stderr}"
        );
    }
    let _ = std::fs::remove_dir_all(mute.parent().expect("skeleton has a parent"));
}

/// A LINT THAT READS THE LIVE RECORD RUNS IN THE SERIAL LANE.
///
/// `infra/lint/lib/sor-read.sh` is how a lint reads a registry off the
/// system of record, so a roster lint that sources it is one whose answer
/// depends on something outside the tree. Those run one at a time — a
/// pre-flight is one reader of the record, as it was before the roster
/// went concurrent, so a dozen builders' pre-flights during a roll do not
/// become three dozen simultaneous readers of it. Read off the lints and
/// asked of the script, so the lane cannot quietly lose one.
#[test]
fn a_lint_that_reads_the_live_record_runs_in_the_serial_lane() {
    let roster = gate_cmd(&["--roster"])
        .output()
        .expect("run gate.sh --roster");
    assert!(
        roster.status.success(),
        "--roster refused: {}",
        String::from_utf8_lossy(&roster.stderr)
    );
    let lane = gate_cmd(&["--serial-lane"])
        .output()
        .expect("run gate.sh --serial-lane");
    assert!(
        lane.status.success(),
        "--serial-lane refused: {}",
        String::from_utf8_lossy(&lane.stderr)
    );
    let lane = String::from_utf8_lossy(&lane.stdout).to_string();
    let in_lane: Vec<&str> = lane
        .lines()
        .filter_map(|l| l.split_once('\t').map(|(p, _)| p))
        .collect();
    let sources =
        regex::Regex::new(r"^\s*(?:\.|source)\s+\S*lib/sor-read\.sh").expect("sources regex");
    let mut readers = 0usize;
    let mut missing: Vec<String> = Vec::new();
    for line in String::from_utf8_lossy(&roster.stdout).lines() {
        let Some((_, path)) = line.split_once(' ') else {
            continue;
        };
        if !read(path).lines().any(|l| sources.is_match(l)) {
            continue;
        }
        readers += 1;
        if !in_lane.contains(&path) {
            missing.push(path.to_string());
        }
    }
    assert!(
        readers >= 1,
        "no roster lint sources infra/lint/lib/sor-read.sh — the shape this test reads has \
         changed, and a pin that matches nothing passes while proving nothing"
    );
    assert!(
        missing.is_empty(),
        "these roster lints read the live record through lib/sor-read.sh but do not declare \
         `# preflight: serial — <why>` in their headers, so they would run beside each other: \
         {missing:?}\n--serial-lane printed:\n{lane}"
    );
}

/// The live-registry COMPARISONS a gate does not run — design d349e0ba,
/// car 1, answering backlog b79054b2. Each compares a registry the
/// running estate holds with what a tree authors, so its answer is a fact
/// about the estate and not a function of the sha a gate vouches for.
const LIVE_COMPARISONS_OUT_OF_THE_GATE: [&str; 2] = [
    "infra/lint/the-live-protocols-are-the-authored-protocols.sh",
    "infra/lint/the-live-rules-are-the-authored-rules.sh",
];

/// A GATE'S VERDICT IS A FUNCTION OF THE SHA IT VOUCHES FOR, so the two
/// live-registry comparisons are out of the pre-flight roster — and with
/// it out of `a_lint_that_scanned_nothing_is_red.rs`'s re-run, which
/// reads the same roster — each saying why in its own header.
///
/// MEASURED 2026-09-21T14:00Z..2026-09-28T13:57Z (triage run fcd19a26):
/// 14 of 92 failed gates were failed by these two, and no car caused
/// any of them. 13 were the rules lint in one 78-minute window on
/// 2026-09-27 (two train gates, eleven car gates); one was the protocols
/// lint on gate 2f82e7fa, whose base predated train #782 while the
/// converge had already seeded `break-glass-enrolment` live — so the age
/// of a car's base decided its verdict, twice (pre-flight, then `test`).
/// On 2026-09-28 the same shape reddened at least four more gates
/// (651480d4 among them). The comparison is not deleted: the lints and
/// their self-tests stay, and the design moves the live run to the
/// converge's last phase, which files the drift as work.
///
/// ONLY THE LIVE READ LEAVES THE GATE. A lint's tree half (the protocols
/// lint's `platform_workflows()`-is-empty check, its fixture self-test)
/// still runs on every scoped gate, through the tree-wide pin
/// `a_lint_that_reads_the_api_waits_out_a_roll.rs`, which runs both
/// lints on this tree against a refused registry and wants exit 3 — so a
/// tree finding (exit 1) reds it. This test holds that file to being a
/// tree-wide pin that names both, so the skip cannot silently take the
/// tree half with it.
///
/// "Exactly these two" is read among the lints that read the live record
/// (source `lib/sor-read.sh`): `a-car-stays-under-the-edit-level` reads
/// the instance's edit level to judge the CAR'S OWN DIFF, a question
/// about the sha, and stays in the gate. A new live reader therefore
/// lands in the roster by default and this pin says nothing about it —
/// but it cannot quietly take one of these two back into the gate.
#[test]
fn the_live_registry_comparisons_are_out_of_the_gate_and_say_why() {
    let excluded = exclusions_of(&mut gate_cmd(&["--exclusions"]));
    let roster = gate_cmd(&["--roster"])
        .output()
        .expect("run gate.sh --roster");
    assert!(
        roster.status.success(),
        "--roster refused: {}",
        String::from_utf8_lossy(&roster.stderr)
    );
    let roster = String::from_utf8_lossy(&roster.stdout).to_string();
    let rostered: Vec<&str> = roster
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(_, p)| p))
        .collect();

    let sources =
        regex::Regex::new(r"^\s*(?:\.|source)\s+\S*lib/sor-read\.sh").expect("sources regex");
    let mut live_readers: Vec<String> = std::fs::read_dir(repo_root().join("infra/lint"))
        .expect("read infra/lint")
        .map(|e| e.expect("an entry").path())
        .filter(|p| p.extension().is_some_and(|x| x == "sh"))
        .map(|p| {
            format!(
                "infra/lint/{}",
                p.file_name().expect("a name").to_string_lossy()
            )
        })
        .filter(|rel| read(rel).lines().any(|l| sources.is_match(l)))
        .collect();
    live_readers.sort();
    for lint in LIVE_COMPARISONS_OUT_OF_THE_GATE {
        assert!(
            live_readers.iter().any(|r| r == lint),
            "{lint} no longer reads the live record through lib/sor-read.sh (or is gone) — \
             this pin's premise changed; read design d349e0ba before editing it. \
             Live readers now: {live_readers:?}"
        );
    }

    let mut skipped_readers: Vec<&str> = live_readers
        .iter()
        .map(String::as_str)
        .filter(|r| excluded.iter().any(|(p, _)| p == r))
        .collect();
    skipped_readers.sort();
    let mut want = LIVE_COMPARISONS_OUT_OF_THE_GATE.to_vec();
    want.sort();
    assert_eq!(
        skipped_readers, want,
        "of the lints that read the live record, the gate must leave out exactly the two \
         live-registry comparisons (design d349e0ba): a gate that reads a registry the \
         estate holds judges the estate, not the sha it vouches for"
    );

    for lint in LIVE_COMPARISONS_OUT_OF_THE_GATE {
        assert!(
            !rostered.contains(&lint),
            "{lint} is still in the pre-flight roster, so every gate — and the \
             a_lint_that_scanned_nothing_is_red re-run — would judge a car by live state"
        );
        let why = excluded
            .iter()
            .find(|(p, _)| p == lint)
            .map(|(_, w)| w.as_str())
            .unwrap_or_default();
        assert!(
            why.contains("sha") && why.contains("d349e0ba"),
            "{lint}'s `# consist: skip` reason must say why a gate may not run it — its \
             answer is not a function of the sha the gate vouches for — and name the \
             decision (d349e0ba) that moved the live run to the converge; it says: {why:?}"
        );
    }

    let tree_half = "crates/core/boss-testing/tests/a_lint_that_reads_the_api_waits_out_a_roll.rs";
    let text = read(tree_half);
    assert!(
        text.lines().any(|l| tree_wide_file_marker().is_match(l)),
        "{tree_half} is no longer a tree-wide pin, so a scoped gate may skip it — and with \
         both live comparisons out of the roster, nothing else runs their tree halves on \
         every gate"
    );
    for lint in LIVE_COMPARISONS_OUT_OF_THE_GATE {
        assert!(
            text.contains(lint),
            "{tree_half} no longer runs {lint}, so its tree half and self-test run on no gate"
        );
    }
}

// ---- `--lint` scopes clippy from the whole car (backlog d472aeaf) ----
//
// MEASURED 2026-11-05 on car 7aef2405 (run 6543fe4e, worker exec
// 50b5e521): `--lint` printed "no crate implied by the tree — skipping
// clippy" on a branch whose commits changed boss-jobs, boss-cli and
// boss-dispatcher-handlers. The same run's closing note named the one
// file that hid them: `M Cargo.lock`, which an earlier `wt-cargo test`
// had re-resolved in the worker and nobody committed. `changed_paths`
// answered with the FIRST non-empty of staged, dirty and the branch's
// commits, so one dirty file that maps to no crate stood in for the
// whole car. The later run on the commit that locked the dependency
// had a clean tree, fell through to the commits, and ran clippy.

/// The lint the roster refuses to run without; the synthetic tree's
/// only lint.
const CAR_SCOPE_LINT: &str = "infra/lint/workspace-declares-what-it-runs.sh";

/// A synthetic repository: `main` holds this tree's gate, one lint, a
/// tracked `Cargo.lock` and one crate, `boss-a`; the `car` branch
/// commits one change to that crate. `cargo` records its argv, so the
/// test reads whether clippy ran rather than what was printed about it.
struct CarScopeTree {
    dir: std::path::PathBuf,
    tree: std::path::PathBuf,
}

impl CarScopeTree {
    fn new(tag: &str) -> CarScopeTree {
        let dir = boss_testing::scratch_dir(&format!("preflight-car-scope-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        let tree = dir.join("tree");
        boss_testing::copy_lint_libs(&tree);
        boss_testing::copy_gate_sh(&tree);
        for (rel, body) in [
            (CAR_SCOPE_LINT, "#!/usr/bin/env bash\nexit 0\n"),
            (".gitignore", "scratch/\n"),
            ("Cargo.lock", "# the lock main carries\n"),
            (
                "crates/core/boss-a/Cargo.toml",
                "[package]\nname = \"boss-a\"\nversion = \"0.0.0\"\n",
            ),
            ("crates/core/boss-a/src/lib.rs", "// a\n"),
        ] {
            let to = tree.join(rel);
            boss_testing::create_dir(to.parent().expect("a relative path has a parent"));
            boss_testing::write_file(&to, body);
        }
        let t = CarScopeTree { dir, tree };
        t.vcs(&["init", "-q", "-b", "main"]);
        t.vcs(&["add", "."]);
        t.commit("the tree");
        t.vcs(&["checkout", "-q", "-b", "car"]);
        boss_testing::write_file(
            &t.tree.join("crates/core/boss-a/src/lib.rs"),
            "// a\npub fn added() {}\n",
        );
        t.vcs(&["add", "."]);
        t.commit("the car changes boss-a");
        let bin = t.dir.join("bin");
        boss_testing::create_dir(&bin);
        boss_testing::write_exec(
            &bin.join("cargo"),
            &format!(
                "#!/usr/bin/env bash\necho \"$*\" >> '{}'\nexit 0\n",
                t.dir.join("cargo.log").display()
            ),
        );
        boss_testing::write_exec(
            &t.dir.join("df"),
            "#!/usr/bin/env bash\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             for _ in \"$@\"; do echo '/dev/fake 1 1 943718400 1% /'; done\n",
        );
        t
    }

    fn vcs(&self, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&self.tree)
            .output()
            .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn commit(&self, msg: &str) {
        self.vcs(&[
            "-c",
            "user.email=car-scope@test",
            "-c",
            "user.name=car-scope",
            "commit",
            "-q",
            "-m",
            msg,
        ]);
    }

    /// The 7aef2405 shape: a tracked file that maps to no crate,
    /// modified after the car's commits and never committed.
    fn relock(&self) {
        boss_testing::write_file(
            &self.tree.join("Cargo.lock"),
            "# the lock main carries\n# the dependency a wt-cargo run resolved\n",
        );
    }

    /// `infra/gate.sh --lint` with `trunk` as the base the car is
    /// measured from; the lints' own trunk stays `main`.
    fn lint(&self, trunk: &str) -> (std::process::Output, String) {
        self.lint_with(trunk, |_| {})
    }

    /// `lint`, with `env` adjusting the command before it runs.
    fn lint_with(
        &self,
        trunk: &str,
        env: impl Fn(&mut std::process::Command),
    ) -> (std::process::Output, String) {
        let path = std::env::var("PATH").unwrap_or_default();
        let mut cmd = std::process::Command::new("bash");
        cmd.arg(self.tree.join("infra/gate.sh"))
            .arg("--lint")
            .current_dir(&self.tree)
            .env("PATH", format!("{}:{path}", self.dir.join("bin").display()))
            .env("BOSS_GATE_DF_CMD", self.dir.join("df"))
            .env("BOSS_GATE_MIN_FREE_GB", "12")
            .env("BOSS_GATE_RECEIPT", nested_receipt())
            .env("BOSS_GATE_TRUNK", trunk)
            .env("BOSS_TRUNK_REF", "main")
            .env("GIT_CEILING_DIRECTORIES", "");
        // Last, so a caller can override a default (the receipt path).
        env(&mut cmd);
        let out = cmd.output().expect("run gate.sh --lint");
        let log = std::fs::read_to_string(self.dir.join("cargo.log")).unwrap_or_default();
        (out, log)
    }
}

impl Drop for CarScopeTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// What `--lint` asked clippy to check: `--workspace`, or the `-p` list.
fn clippy_scope(cargo_log: &str) -> Option<String> {
    cargo_log.lines().find_map(|l| {
        let (scope, flags) = l.strip_prefix("clippy ")?.split_once(" --all-features")?;
        assert_eq!(
            flags, " --all-targets -- -D warnings",
            "the gate's own flags"
        );
        Some(scope.to_string())
    })
}

/// A changed root Cargo.toml carries every crate's lints and
/// dependencies, so no crate list is narrower than the workspace
/// (backlog 46e496d6).
#[test]
fn a_lint_preflight_checks_the_workspace_when_its_manifest_changed() {
    // The car takes the manifest away: a tree that holds one starts the
    // gate's scope self-test, which needs the real workspace.
    let tree = CarScopeTree::new("root-manifest");
    let manifest = tree.tree.join("Cargo.toml");
    let source = tree.tree.join("crates/core/boss-a/src/lib.rs");
    tree.vcs(&["checkout", "-q", "main"]);
    boss_testing::write_file(&manifest, "[workspace]\n");
    tree.vcs(&["add", "."]);
    tree.commit("main holds a workspace manifest");
    tree.vcs(&["checkout", "-q", "car"]);
    tree.vcs(&["reset", "-q", "--hard", "main"]);
    std::fs::remove_file(&manifest).expect("take the manifest away");
    boss_testing::write_file(&source, "// the car's change\n");
    tree.vcs(&["add", "-A"]);
    tree.commit("the car changes boss-a and the workspace manifest");
    let (out, log) = tree.lint("main");
    let t = both(&out);
    assert_eq!(
        clippy_scope(&log).as_deref(),
        Some("--workspace"),
        "{log}\n{t}"
    );
    assert_eq!(out.status.code(), Some(0), "{t}");
}

/// THE DEFECT, in the shape it had: the car's commits change a crate
/// and the tree also holds an uncommitted edit to a file that maps to
/// no crate — modified, then the same edit staged. Clippy must run, and
/// the scope it names must be the car's crate.
#[test]
fn a_lint_preflight_runs_clippy_for_a_car_beside_an_uncommitted_edit() {
    for staged in [false, true] {
        let tag = if staged { "staged" } else { "modified" };
        let tree = CarScopeTree::new(&format!("beside-{tag}"));
        tree.relock();
        if staged {
            tree.vcs(&["add", "Cargo.lock"]);
        }
        let (out, log) = tree.lint("main");
        let t = both(&out);
        assert_eq!(
            clippy_scope(&log).as_deref(),
            Some("--no-deps -p boss-a"),
            "[{tag}] the car's commits change boss-a, so --lint must run clippy on it \
             whatever else the tree holds; an uncommitted Cargo.lock hid the whole car on \
             7aef2405 (backlog d472aeaf). cargo was asked:\n{log}\n{t}"
        );
        assert!(
            t.contains(
                "pre-flight: clippy on boss-a — the crates that depend on them are the gate's"
            ),
            "[{tag}] the scope names the car's crate:\n{t}"
        );
        assert!(!t.contains("no crate implied"), "[{tag}] {t}");
        assert_eq!(out.status.code(), Some(0), "[{tag}] {t}");
    }
}

/// THE CONTROLS. The same car on a clean tree runs clippy — the shape
/// that already worked, so the fixture is one that CAN run it — and
/// `main` itself, which adds nothing over the trunk, still skips it:
/// the fix scopes from the whole car, it does not run clippy always.
#[test]
fn a_lint_preflight_scopes_a_clean_car_and_skips_a_tree_that_adds_nothing() {
    let tree = CarScopeTree::new("controls");
    let (out, log) = tree.lint("main");
    let t = both(&out);
    assert_eq!(
        clippy_scope(&log).as_deref(),
        Some("--no-deps -p boss-a"),
        "a clean car:\n{log}\n{t}"
    );
    assert_eq!(out.status.code(), Some(0), "{t}");

    tree.vcs(&["checkout", "-q", "main"]);
    let _ = std::fs::remove_file(tree.dir.join("cargo.log"));
    let (out, log) = tree.lint("main");
    let t = both(&out);
    assert!(
        clippy_scope(&log).is_none(),
        "a tree that adds nothing over the trunk has nothing to compile:\n{log}\n{t}"
    );
    assert!(t.contains("no crate implied by the tree"), "{t}");
    assert_eq!(out.status.code(), Some(0), "{t}");
}

/// NO BASE IS NOT "NO CHANGE". When the trunk cannot be resolved to a
/// merge-base with HEAD, the car's commits are unknowable, and an empty
/// map is not evidence that nothing compiles: --lint runs workspace
/// clippy and names the ref it could not use.
#[test]
fn a_lint_preflight_that_cannot_find_its_base_runs_clippy_and_says_so() {
    let tree = CarScopeTree::new("no-base");
    let (out, log) = tree.lint("refs/heads/no-such-trunk");
    let t = both(&out);
    assert_eq!(
        clippy_scope(&log).as_deref(),
        Some("--workspace"),
        "an unresolvable base must run the whole workspace, not skip it:\n{log}\n{t}"
    );
    assert!(
        t.contains("refs/heads/no-such-trunk") && t.contains("cannot find"),
        "the pre-flight names the base it could not resolve:\n{t}"
    );
    assert!(!t.contains("no crate implied"), "{t}");
    assert_eq!(out.status.code(), Some(0), "{t}");
}

/// A PATH GIT QUOTES IS STILL A PATH (backlog d472aeaf, review 93d22fbe
/// R1). Under git's default `core.quotePath=true` a name-only read
/// spells `crates/core/boss-a/src/café.rs` as
/// `"crates/core/boss-a/src/caf\303\251.rs"`, and the leading quote
/// kept it from every `^crates/` shape: a car whose only change was
/// that file printed "no crate implied" and skipped clippy. The gate
/// reads every path list NUL-separated, which git never quotes, so the
/// scope, the dirty-file note and the untracked refusal all name the
/// file as it is spelled. quotePath is set to its default here so a
/// HOME config that turns it off cannot hide the shape.
#[test]
fn a_lint_preflight_reads_a_path_git_would_quote() {
    let tree = CarScopeTree::new("non-ascii");
    tree.vcs(&["reset", "-q", "--hard", "main"]);
    let cafe = tree.tree.join("crates/core/boss-a/src/café.rs");
    boss_testing::write_file(&cafe, "// é\n");
    tree.vcs(&["add", "."]);
    tree.commit("the car adds a non-ASCII source file to boss-a");
    let quoted = |cmd: &mut std::process::Command| {
        cmd.env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.quotePath")
            .env("GIT_CONFIG_VALUE_0", "true");
    };

    let (out, log) = tree.lint_with("main", quoted);
    let t = both(&out);
    assert_eq!(
        clippy_scope(&log).as_deref(),
        Some("--no-deps -p boss-a"),
        "the car's only change is crates/core/boss-a/src/café.rs, so --lint must run \
         clippy on boss-a; a git-quoted spelling mapped to no crate. cargo was asked:\n{log}\n{t}"
    );
    assert!(
        t.contains("pre-flight: clippy on boss-a — the crates that depend on them are the gate's"),
        "the scope names the crate the file is in:\n{t}"
    );
    assert!(!t.contains("no crate implied"), "{t}");
    assert_eq!(out.status.code(), Some(0), "{t}");

    // The dirty-file note names the file as spelled, not octal-escaped.
    boss_testing::write_file(&cafe, "// é, edited\n");
    let (out, _) = tree.lint_with("main", quoted);
    let t = both(&out);
    assert!(
        t.contains("M\tcrates/core/boss-a/src/café.rs"),
        "the uncommitted-edit note names café.rs as spelled:\n{t}"
    );
    assert_eq!(out.status.code(), Some(0), "{t}");

    // The untracked refusal names it as spelled too.
    boss_testing::write_file(&tree.tree.join("crates/core/boss-a/src/naïve.rs"), "// ï\n");
    let (out, _) = tree.lint_with("main", quoted);
    let t = both(&out);
    assert!(
        t.contains("  crates/core/boss-a/src/naïve.rs\n"),
        "the untracked refusal names naïve.rs as spelled:\n{t}"
    );
    assert_eq!(out.status.code(), Some(2), "{t}");
}

// ---- A name a line cannot hold (review d0d0a78d R2) ----
//
// The previous round read every path list `-z` and then turned the NULs
// back into newlines, three times inside a command substitution. A
// newline is a legal byte in a git path, and a substitution strips every
// trailing newline: an untracked file whose whole name is one newline
// became an empty list, the refusal's `-n` test passed, and `--lint`
// exited 0 where an ordinary untracked file exits 2. A newline INSIDE a
// name split it into two lines, so the note counted two files, and the
// scope matched two fragments, neither of which a `.toml$` shape reads.
// The three cases below are those three readers, each with the name in
// the shape that broke it.

/// THE REFUSAL counts the names git returned, never the lines left
/// after a substitution: each of these is ONE untracked file, refused
/// exit 2 like an ordinary one, listed once and counted once. A name
/// holding a control character is shown in bash's `$'…'` quoting so the
/// newline-only file is a visible line.
#[test]
fn a_lint_preflight_refuses_an_untracked_file_whose_name_holds_a_newline() {
    for (tag, name, shown) in [
        ("ordinary", "stray.txt", "  stray.txt\n"),
        ("newline-only", "\n", "  $'\\n'\n"),
        ("trailing-newline", "stray\n", "  $'stray\\n'\n"),
        ("embedded-newline", "str\nay", "  $'str\\nay'\n"),
    ] {
        let tree = CarScopeTree::new(&format!("untracked-{tag}"));
        boss_testing::write_file(&tree.tree.join(name), "untracked\n");
        let receipt = tree.dir.join("receipt.json");
        let at = receipt.clone();
        let (out, log) = tree.lint_with("main", move |cmd| {
            cmd.env("BOSS_GATE_RECEIPT", &at);
        });
        let t = both(&out);
        assert_eq!(
            out.status.code(),
            Some(2),
            "[{tag}] an untracked file is refused whatever its name; a newline-only \
             name became an empty substitution and --lint exited 0:\n{t}"
        );
        assert!(
            clippy_scope(&log).is_none(),
            "[{tag}] a refusal compiles nothing:\n{log}"
        );
        assert!(
            t.contains(shown),
            "[{tag}] the refusal lists the file as {shown:?}:\n{t}"
        );
        let receipt = std::fs::read_to_string(&receipt).unwrap_or_default();
        assert!(
            receipt.contains("\"refused_because\": \"1 untracked file(s)"),
            "[{tag}] the receipt counts one file:\n{receipt}"
        );
    }
}

/// THE NOTE pairs each status with its whole name: one tracked file
/// whose name is, ends in or holds a newline is ONE file, listed on one
/// line beside its status.
#[test]
fn a_preflight_note_names_a_tracked_file_whose_name_holds_a_newline_once() {
    for (tag, name, shown) in [
        ("newline-only", "\n", "  M\t$'\\n'\n"),
        ("trailing-newline", "x\n", "  M\t$'x\\n'\n"),
        (
            "embedded-newline",
            "crates/core/boss-a/src/x\ny.rs",
            "  M\t$'crates/core/boss-a/src/x\\ny.rs'\n",
        ),
    ] {
        let tree = CarScopeTree::new(&format!("note-{tag}"));
        let odd = tree.tree.join(name);
        boss_testing::write_file(&odd, "// x\n");
        tree.vcs(&["add", "."]);
        tree.commit("the car adds a file whose name holds a newline");
        boss_testing::write_file(&odd, "// x, edited\n");
        let (out, _) = tree.lint("main");
        let t = both(&out);
        assert!(
            t.contains("pre-flight: 1 tracked file(s) here differ from HEAD"),
            "[{tag}] one modified file is counted once, not once per line of its name:\n{t}"
        );
        assert!(
            t.contains(shown),
            "[{tag}] the note shows the status beside the whole name, {shown:?}:\n{t}"
        );
        assert_eq!(out.status.code(), Some(0), "[{tag}] {t}");
    }
}

/// THE SCOPE keeps a name on one line, so a shape anchored at its end
/// still reads it. The car's only change is a workflow bundle whose name
/// holds a newline; `^infra/platform/<dir>/<file>.toml$` scopes it to
/// boss-jobs, and split at the newline neither fragment matched, so
/// --lint said "no crate implied" and skipped clippy. Each of the reads
/// `changed_paths` unions carries the change alone once: the car's
/// commit, the index, the working copy. (An untracked bundle never
/// reaches the scope: the refusal above stops it first.)
#[test]
fn a_lint_preflight_scopes_a_car_whose_only_change_has_a_newline_in_its_name() {
    for read in ["committed", "staged", "modified"] {
        let tree = CarScopeTree::new(&format!("newline-scope-{read}"));
        tree.vcs(&["checkout", "-q", "main"]);
        let bundle = tree.tree.join("infra/platform/workflows/odd\nname.toml");
        boss_testing::create_dir(bundle.parent().expect("a relative path has a parent"));
        for (rel, body) in [
            (
                "crates/core/boss-jobs/Cargo.toml",
                "[package]\nname = \"boss-jobs\"\nversion = \"0.0.0\"\n",
            ),
            ("crates/core/boss-jobs/src/lib.rs", "// jobs\n"),
        ] {
            let to = tree.tree.join(rel);
            boss_testing::create_dir(to.parent().expect("a relative path has a parent"));
            boss_testing::write_file(&to, body);
        }
        if read == "modified" {
            boss_testing::write_file(&bundle, "kind = \"odd\"\n");
        }
        tree.vcs(&["add", "."]);
        tree.commit("main carries boss-jobs");
        // The car is main plus the one change, in the read under test.
        tree.vcs(&["checkout", "-q", "car"]);
        tree.vcs(&["reset", "-q", "--hard", "main"]);
        match read {
            "committed" | "staged" => {
                boss_testing::write_file(&bundle, "kind = \"odd\"\n");
                tree.vcs(&["add", "."]);
                if read == "committed" {
                    tree.commit("the car's only change is a bundle whose name holds a newline");
                }
            }
            _ => boss_testing::write_file(&bundle, "kind = \"odd, edited\"\n"),
        }

        let (out, log) = tree.lint("main");
        let t = both(&out);
        assert!(
            clippy_scope(&log).is_some_and(|s| s.contains("-p boss-jobs")),
            "[{read}] a workflow bundle scopes boss-jobs whatever bytes its name holds; split \
             at the newline it mapped to no crate. cargo was asked:\n{log}\n{t}"
        );
        assert!(
            t.contains("pre-flight: clippy on") && t.contains("boss-jobs"),
            "[{read}] the scope names boss-jobs:\n{t}"
        );
        assert!(!t.contains("no crate implied"), "[{read}] {t}");
        assert_eq!(out.status.code(), Some(0), "[{read}] {t}");
    }
}
