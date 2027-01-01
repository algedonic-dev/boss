#!/usr/bin/env bash
# gate.sh — THE definition of the rust gate. CI's rust job invokes this
# script; anyone gating a car locally invokes this script. There is no
# second list of checks to drift from this one (CLAUDE.md §9a — on the
# 2026-08-10 train the gate's definition lived twice and drifted twice
# in one day; boss-testing/tests/gate_sh.rs pins this collapse).
#
# Usage:
#   infra/gate.sh                 # full gate — exactly what CI runs
#   infra/gate.sh --quick         # PRE-FLIGHT only: fmt + the lints
#                                 # that need no build, run 8 at a
#                                 # time: 23-36s on the dev pod
#                                 # (2026-09-25; 132s one at a time).
#                                 # Not a gate — nothing compiles. Run
#                                 # it before spending 17 minutes of
#                                 # cluster time on a formatting slip.
#   infra/gate.sh --lint          # --quick PLUS clippy on the crates
#                                 # the change implies. Clippy
#                                 # is the red class
#                                 # that buys the least: prefer this to
#                                 # --quick before pushing. Also the
#                                 # pre-flight pins, the crates' own
#                                 # pins, the tests that read
#                                 # a changed file (never one opening a
#                                 # test database) and apps/web's unit
#                                 # suite. Still not a gate — the
#                                 # build and the suites remain
#                                 # unproven.
#   infra/gate.sh --auto          # car mode, scope DERIVED from the
#                                 # tree. Skips cargo entirely when
#                                 # nothing changed implies a crate —
#                                 # 74 of 164 live branches are in that
#                                 # class. A migration implies every
#                                 # crate that stands up the schema.
#                                 # Never used by CI.
#   infra/gate.sh --lints <paths> # the dock's LINT DELTA: main's copy
#                                 # of each named infra/lint/<name>.sh
#                                 # (comma-separated), run over this
#                                 # head merged into origin/main, and
#                                 # nothing else. Receipt mode `lints`.
#                                 # Beside any other mode it refuses.
#   infra/gate.sh --self-test     # run the roster loop's own pin and
#                                 # nothing else. It runs inside every
#                                 # mode below too; this is the way to
#                                 # read its verdict on its own.
#   infra/gate.sh --roster        # print the pre-flight roster, one
#                                 # `<name> <path>` per lint, and stop
#   infra/gate.sh --exclusions    # print the lints the pre-flight
#                                 # leaves out, `<path>\t<why>` each,
#                                 # read off their own headers
#   infra/gate.sh --serial-lane   # print the lints that run one at a
#                                 # time beside the concurrent pool,
#                                 # `<path>\t<why>` each, read off
#                                 # their own headers
#   infra/gate.sh -p crate [...]  # car mode — cargo phases scoped to
#                                 # the named crates (FULL suites, all
#                                 # features); lints + fmt always run
#                                 # repo-wide, they are cheap
#
# Car mode REFUSES a `-p` set that does not cover the crates the tree
# actually changes — see "`-p` states a belief" below.
#
# Environment setup (toolchain, dependency cache, schema apply for
# DB-backed tests) is the caller's job — CI does it in ci.yml steps,
# a dev box has it standing. The gate is the checks, nothing else.

set -u

# Only the outer Actions gate publishes its failure and refusal
# annotations. Nested test gates still write their own logs and receipts.
# Choose the owner here because the startup floor can refuse before any check.
GATE_ANNOTATE=0
if [ "${GITHUB_ACTIONS:-}" = "true" ] && [ "${BOSS_GATE_ANNOTATION_OWNER:-}" != 1 ]; then
    GATE_ANNOTATE=1
    export BOSS_GATE_ANNOTATION_OWNER=1
fi

# Keep the runner-supplied journal in this shell, including across startup
# probes. Every collector receives its path explicitly; child commands and
# nested fixture gates must create their own journals. The runner parent
# retains its own environment for the final merge after this gate returns.
export -n BOSS_GATE_RUNTIME_EVIDENCE

# THE HOST'S SERVICE MANAGER STOPS AT THE GATE'S DOOR (backlog 92da4bdb).
# A process systemd starts inherits names that describe THAT unit. A
# GitHub-hosted runner runs every job step under the runner's systemd
# service, so the public mirror's Gate handed INVOCATION_ID and
# JOURNAL_STREAM to every check, while every forge gate — a Kubernetes
# pod with no systemd above it — has neither. surface-usage.sh and
# boss-maintenance-wrap.sh read a well-formed INVOCATION_ID as their OWN
# unit's invocation, so a test that did not scrub it went red on GitHub
# alone (publish PR 259; reproduced exactly by run 29713605, item
# 70e5bbc7, which fixed that one test). Each test fending for itself is
# the defect, so the names go once, here, before the gate's first child.
# Unconditional, not only under the public-mirror declaration: a
# developer who runs the gate under a systemd user service hands it the
# same names, and a forge pod has none to lose. The workflow's `env:`
# could not do it — it sets a name, it cannot remove one the runner's
# service manager exported.
#
# The list is systemd.exec(5)'s "Environment Variables in Spawned
# Processes" (and systemd.service(5)'s stop/monitor variables) minus the
# names a login shell carries too — PATH, HOME, USER, LOGNAME, SHELL,
# LANG, TERM, XDG_RUNTIME_DIR, which the checks run WITH — and minus the
# socket-accept peer's REMOTE_ADDR/REMOTE_PORT, whose names are CGI's as
# much as systemd's, and minus TMPDIR and pam_systemd's XDG_SEAT/XDG_VTNR,
# which a login carries too. The pidfd identities (MAINPIDFDID,
# MANAGERPIDFDID, LISTEN_PIDFDID, systemd 258), SO_COOKIE (258) and the
# CPU/IO pressure pairs (261) were missing from the first version: review
# run ed9dea02 measured the three pidfd names reaching the first children
# (systemd.exec(5) as published 2026-11-17). A fixture that wants an
# identity sets it on its own child, which this cannot reach. Pinned by
# the_gate_scrubs_the_host_service_manager_at_its_entry.rs, which holds
# its OWN copy of the documented names, so dropping one here goes red.
GATE_HOST_SERVICE_ENV=(
    INVOCATION_ID JOURNAL_STREAM SYSTEMD_EXEC_PID DEBUG_INVOCATION
    MANAGERPID MANAGERPIDFDID MAINPID MAINPIDFDID PIDFILE NOTIFY_SOCKET
    WATCHDOG_PID WATCHDOG_USEC
    LISTEN_FDS LISTEN_PID LISTEN_PIDFDID LISTEN_FDNAMES SO_COOKIE
    FDSTORE LOG_NAMESPACE
    RUNTIME_DIRECTORY STATE_DIRECTORY CACHE_DIRECTORY LOGS_DIRECTORY
    CONFIGURATION_DIRECTORY CREDENTIALS_DIRECTORY
    MEMORY_PRESSURE_WATCH MEMORY_PRESSURE_WRITE
    CPU_PRESSURE_WATCH CPU_PRESSURE_WRITE
    IO_PRESSURE_WATCH IO_PRESSURE_WRITE
    SERVICE_RESULT EXIT_CODE EXIT_STATUS
    MONITOR_SERVICE_RESULT MONITOR_EXIT_CODE MONITOR_EXIT_STATUS
    MONITOR_INVOCATION_ID MONITOR_UNIT
    TRIGGER_UNIT TRIGGER_PATH
    TRIGGER_TIMER_REALTIME_USEC TRIGGER_TIMER_MONOTONIC_USEC
)
_gate_scrubbed=()
for _gate_name in "${GATE_HOST_SERVICE_ENV[@]}"; do
    if [ -n "${!_gate_name+set}" ]; then
        _gate_scrubbed+=("$_gate_name")
        unset "$_gate_name"
    fi
done
# Names only, never a value — and said, because a run's log that does not
# name what it took away sends the next reader to re-derive it.
if [ "${#_gate_scrubbed[@]}" -gt 0 ]; then
    echo "gate.sh: unset the host service manager's ${_gate_scrubbed[*]} before any check — no forge gate carries them (backlog 92da4bdb)" >&2
fi
unset _gate_name _gate_scrubbed

# THE TREE CHECKED IS THE TREE THIS SCRIPT LIVES IN, so a caller standing
# in a different git tree is refused rather than told its tree is clean
# (backlog 67adb415). Measured 2026-09-22: `bash /work/boss/infra/gate.sh
# --lint` from a builder's worktree asked every git question of the main
# checkout, found no change, skipped clippy, and printed "clippy saw the
# crates this tree changed". Only a caller git can place in ANOTHER tree
# is refused: outside any repository, or where git cannot answer (the
# gate's uid on a root-owned checkout), nothing is judged and the run
# goes on as before.
_gate_tree=$(cd "$(dirname "$0")/.." && pwd -P)
if _caller_tree=$(git -C "$PWD" rev-parse --show-toplevel 2>/dev/null) \
    && _caller_tree=$(cd "$_caller_tree" && pwd -P) \
    && [ "$_caller_tree" != "$_gate_tree" ]; then
    echo "gate.sh: refusing — this script checks the tree it lives in ($_gate_tree), and you ran it from $_caller_tree. To check that tree, run it from there: (cd $_caller_tree && bash infra/gate.sh $*)" >&2
    exit 2
fi

cd "$_gate_tree"

# The lint vocabulary, read from its one definition: `LINT_CANNOT_ANSWER`
# (exit 3) is a lint saying "the machine could not answer", and
# `check_lint` below turns it into a refusal rather than a red. Sourced
# rather than spelled as a `3` here so the number cannot drift from the
# lints that exit it (CLAUDE.md §9a).
# shellcheck source=infra/lint/lib/git-answer.sh
. infra/lint/lib/git-answer.sh || {
    echo "gate.sh: infra/lint/lib/git-answer.sh could not be read — without it the pre-flight cannot tell a lint that could not answer from one that failed. Refusing." >&2
    exit 2
}
# And the words a live lint prints when the run declared BOSS_ESTATE=none
# and it did not read the estate — `check_lint` reads them off the lint's
# stderr so the receipt names every such lint (backlog 3e63662c).
# shellcheck source=infra/lint/lib/no-estate.sh
. infra/lint/lib/no-estate.sh || {
    echo "gate.sh: infra/lint/lib/no-estate.sh could not be read — without it the receipt cannot name a live check the run declared it would not make. Refusing." >&2
    exit 2
}
# And the words a trunk-relative lint prints when the run declared
# BOSS_TRUNK=none and it judged no car — read the same way, named under
# `trunk` on the receipt (backlog 2d28df78).
# shellcheck source=infra/lint/lib/trunk-ref.sh
. infra/lint/lib/trunk-ref.sh || {
    echo "gate.sh: infra/lint/lib/trunk-ref.sh could not be read — without it the receipt cannot name a trunk comparison the run declared it would not make. Refusing." >&2
    exit 2
}

# Incremental compilation helps REPEATED local builds; a gate build is
# cold and one-shot, so incremental only writes an incremental/ dir that
# is pure disk cost here — part of the ~80GB target/ that exhausted the
# forge CI disk and blocked trains (2026-09-04;
# docs/architecture-decisions.md, "The build plane manages itself"). Off
# for the gate and CI
# (this script IS the CI rust job); a human's own `cargo build` outside
# this script is untouched and keeps incremental.
export CARGO_INCREMENTAL=0

# AND IT MUST NOT CHECK INTO A TARGET DIR ANOTHER CHECKOUT OWNS
# (backlog 955c99b6, 2026-09-22). Setting CARGO_INCREMENTAL and not
# CARGO_TARGET_DIR left this script's cargo on the pod-wide
# /scratch/target while every builder's real build went through
# wt-cargo into its own — so six concurrent worktrees checked into one
# directory, and `--lint`, the door CLAUDE.md names before pushing,
# false-redded a clean tree three times for one builder. The helper
# holds both the reasoning and the rule; it moves a LINKED worktree
# into the dir wt-cargo already seeded for it and leaves every main
# checkout — the gate runner's per-run clone, forge CI, /work/boss —
# exactly as it is. Refused rather than skipped for the same reason as
# the source above: a gate that cannot tell whose artifacts it is
# reading has no verdict to give.
# shellcheck source=infra/dev/wt-target-dir.sh
. infra/dev/wt-target-dir.sh || {
    echo "gate.sh: infra/dev/wt-target-dir.sh could not be read — without it this gate cannot tell whether its target dir belongs to another checkout, and a verdict compiled against a neighbour's artifacts is not a verdict. Refusing." >&2
    exit 2
}
wt_isolate_target_dir

# The helper above also bounds a linked worktree's cargo WIDTH
# (`wt_bound_build_jobs`), but that call waits for the first mode that
# compiles — below `--quick`, which compiles nothing — so the listings
# and the pre-flight answer before it (backlog 9f7ee428).

# THE GATE'S GIT READS MUST WORK FOR WHATEVER UID THE GATE RUNS AS.
#
# Since #310 (2026-09-11) the gate runs as uid 65534 / gid 1500, and
# every builder brief says to verify work under `setpriv --reuid=65534`.
# This pod's checkout is root-owned (`drwxrwsr-x root 1500`), so since
# git 2.35.2 every git command run by any other uid refuses it:
#
#     fatal: detected dubious ownership in repository at '/work/boss'
#
# MEASURED as 65534 on this tree (packet 8674c440): `--quick` exits 1
# naming three pre-flight lints, and the defect is NOT three loud
# failures — it is five lints, failing three different ways:
#
#   no-secrets                 `git ls-files` refuses; the lint FAILS,
#                              printing the refusal. The honest one.
#   migrations-append-only     the trunk `rev-parse` is `2>/dev/null`,
#   steptype-bundle-ratchet    so the refusal is swallowed and the lint
#                              fails with "no trunk ref found … Fetch
#                              the trunk" — a confident WRONG diagnosis
#                              of an environment problem.
#   no-session-paths           `git grep` through pattern-scan.sh and
#   one-palette                one-palette's own call both end `|| true`.
#                              The scan returns nothing and the lint
#                              reports `clean`. A SILENT FALSE PASS:
#                              the gate certifies a tree it never read.
#
# The last pair is why the fix belongs HERE and not in the lints. A
# per-lint fix is three edits that have to FIND all five, and the two
# that matter most announce nothing when they are broken (CLAUDE.md §9a
# — that is the drift shape, not the fix). One exported env slot reaches
# every git in the child tree, including the lints nobody has written
# yet, and cannot drift from itself.
#
# git's env-var config channel, not a `git -c` on each call site, for
# the same reason: a call site list is the pair this repo keeps paying
# for.
#
# SCOPED TO THE RESOLVED ROOT, never `*`. Blessing one known path is a
# statement about this checkout; a wildcard would bless every repository
# any child ever reaches — the throwaway `git init` fixtures that
# migrations-append-only and an-expectation-names-a-rule build, the
# clones a probe makes — and those are exactly the repositories whose
# ownership nobody has vouched for.
#
# APPENDED after whatever `GIT_CONFIG_*` the caller already exports,
# the way `boss-cli`'s `git_auth::apply_at` appends:
# `infra/cluster/manifests/boss-dev.yaml` uses slot 0 for the forge
# credential helper, so a flat `GIT_CONFIG_COUNT=1` here would silently
# take that helper away from every child of the gate.
#
# WHY `safe.directory` IS RIGHT HERE AND WRONG IN
# `infra/forge/delete-orphan-object.sh`, which rejects it by name and
# drops to the tree's owner instead: that verb runs as root inside
# somebody else's clone, and a root WRITE there leaves root-owned
# objects that break the owner's later pulls — silencing the check would
# buy its read at the price of making that hazard reachable by the next
# edit. NOTHING IN THE GATE WRITES TO GIT: `--auto` diffs, the receipt
# reads HEAD, the lints read history and the index. That is the same
# distinction `infra/forge/publish-github-pr.sh` drew when it DID accept
# `safe.directory` for its fetch. Do not copy this to a path that
# writes, and do not widen it.
#
# It is not new trust, either: the gate is already EXECUTING this
# checkout's scripts, so declining to read its history was never a
# safety property — only a refusal in the wrong place.
GATE_REPO_ROOT="$(pwd -P)"
gate_git_slot="${GIT_CONFIG_COUNT:-0}"
case "$gate_git_slot" in
    ''|*[!0-9]*) gate_git_slot=0 ;;
esac
export "GIT_CONFIG_KEY_${gate_git_slot}=safe.directory"
export "GIT_CONFIG_VALUE_${gate_git_slot}=${GATE_REPO_ROOT}"
export GIT_CONFIG_COUNT=$((gate_git_slot + 1))

SCOPE=()
NAMED=()
AUTO=0
QUICK=0
LINT=0
ROSTER=0
EXCLUSIONS=0
SERIAL_LANE=0
SELFTEST=0
LINTS_ONLY=""
while [ $# -gt 0 ]; do
    case "$1" in
        -p) shift; SCOPE+=(-p "${1:?-p needs a crate name}"); NAMED+=("$1"); shift ;;
        --lints) shift; LINTS_ONLY="${1:?--lints needs a comma-separated list of infra/lint/<name>.sh paths}"; shift ;;
        --auto) AUTO=1; shift ;;
        --quick) QUICK=1; shift ;;
        --lint) LINT=1; shift ;;
        --roster) ROSTER=1; shift ;;
        --exclusions) EXCLUSIONS=1; shift ;;
        --serial-lane) SERIAL_LANE=1; shift ;;
        --self-test) SELFTEST=1; shift ;;
        *) echo "gate.sh: unknown arg: $1 (accepts -p <crate>, --auto, --quick, --lint, --lints <paths>, --roster, --exclusions, --serial-lane and --self-test)" >&2; exit 2 ;;
    esac
done
# `--lints` is the dock's lint delta (below), and it runs NOTHING but the
# lints it names: beside any other mode it would be one of two answers.
if [ -n "$LINTS_ONLY" ] && { [ "$AUTO" -eq 1 ] || [ ${#NAMED[@]} -gt 0 ] || [ "$QUICK" -eq 1 ] || [ "$LINT" -eq 1 ]; }; then
    echo "gate.sh: --lints and every other mode are alternatives; --lints runs only the lints it names" >&2
    exit 2
fi
# Alternatives, not companions: --auto derives exactly what -p states,
# so accepting both would mean silently preferring one belief over the
# other — and the whole point of the refusal below is that a stated
# belief gets checked, never quietly overridden.
if [ "$AUTO" -eq 1 ] && [ ${#NAMED[@]} -gt 0 ]; then
    echo "gate.sh: --auto and -p are alternatives; --auto derives what -p would state" >&2
    exit 2
fi


# ---------------------------------------------------------------------
# The pre-flight set: every check that needs no build
# ---------------------------------------------------------------------
# `cargo fmt -- --check` and the lint roster are repo-wide greps and
# audits. Together they took ~17 SECONDS on a cold tree when this was
# written; by 2026-09-24 the roster had grown to 90 lints and 106 s,
# which is why it now runs concurrently ("Running a roster"). They used to
# run near the END of the gate, behind clippy, the full test suite and
# the bun web suite.
#
# That ordering is not a bug — `check()` deliberately runs every check
# even after one fails, "a red gate should report every failure it can
# see, not make the author fix serially", and reordering saves a red
# gate nothing because it runs everything regardless.
#
# The cost lands somewhere else: there was no way to run the cheap
# checks WITHOUT the expensive ones. So the only way to find a
# formatting slip was to spend a gate. On 2026-08-27 a car did exactly
# that — 17 minutes of cluster time, a scheduled pod and a clone, to
# learn that `cargo fmt` had been run on one crate and not another.
# 17 seconds of local work, discovered 60x more slowly.
#
# Hence `--quick`, and hence this list existing ONCE. Two rosters would
# drift (CLAUDE.md §9a) and would drift in the worst direction: a check
# quietly missing from the local pre-flight still passes locally and
# still reds a full gate, which is precisely the failure being fixed.
#
# The roster is the DIRECTORY. Until 2026-09-05 it was a hand-listed
# array here, and every car that added a lint edited the same tail
# line: four cars collided on it in one day, and the fourth was left
# behind by train #218 ("conflict: infra/gate.sh"). That is the
# manifest.txt lesson (CLAUDE.md §9a) one level up — a list holding no
# information its source does not is a merge conflict waiting to
# happen. Adding a lint is now dropping a file in infra/lint/; this
# file does not change. The conductor's consist check reads the same
# directory and asks THIS SCRIPT what to leave out (train/consist.rs
# `gate_exclusions` runs `gate.sh --exclusions` in the assembled
# tree), so the two readers agree by construction rather than by
# being kept in step.
#
# What is NOT run here is declared BY THE LINT ITSELF, on one line of
# its header:
#
#     # consist: skip — <what a bare tree cannot answer in seconds>
#
# The header, not anywhere in the file: the first line that is not a
# comment ends it, so a lint that mentions the marker in its prose is
# not excluded by it. The reason is required — a bare declaration is
# refused by name, because an exemption nobody explained is one nobody
# can later judge. Each declaring lint needs something a bare tree
# cannot answer in seconds: a live database, a built workspace, a
# package manager.
#
# WHY THE LINT DECLARES IT, rather than a list here. Until 2026-09-18
# the exclusion set lived FIVE times — an array here, a hand copy in
# boss-testing's gate_sh.rs, the conductor's compiled fallback in
# delivery_policy.rs, the delivery-policy seed migration, and the live
# registry row — with two pins holding two of the pairs and NOTHING
# holding this array equal to what the conductor ran on (tech-debt
# audit H9, backlog 6fa15484). A fact the lint's author already knows
# when writing it (this needs psql; this needs a built binary) was
# being retyped four times by four other people. Now the lint says it
# once, this function reads it, `--exclusions` prints it, and every
# other reader asks here. The set is pinned by gate_sh.rs against the
# roster, both asked of this script rather than re-parsed from it.
#
# The reader is `header_declarations`, shared with the serial lane
# below (`# preflight: serial — <why>`): one parser for "what a lint
# says about itself in its header", so the two declarations cannot come
# to disagree about where a header ends or what counts as a reason.
header_declarations() { # <marker> <what the reason says> <file>...
    local marker="$1" reason="$2"
    shift 2
    [ $# -eq 0 ] && return 0
    LC_ALL=C awk -v marker="# $marker" -v reason="$reason" '
        FNR == 1 { header = 1; if (/^#!/) next }
        !header { next }
        /^[ \t]*$/ { next }
        !/^#/ { header = 0; next }
        index($0, marker) == 1 {
            $0 = substr($0, length(marker) + 1)
            sub(/^[ \t]*/, "")
            sub(/[ \t]+$/, "")
            if (!sub(/^—[ \t]*/, "") || $0 == "") {
                printf "gate.sh: %s declares %s with no reason — the line is: %s — <%s>\n", FILENAME, marker, marker, reason > "/dev/stderr"
                bad = 1
                next
            }
            print FILENAME "\t" $0
        }
        END { exit bad }
    ' "$@"
}

# Only files awk can open: a lint it cannot read (a dangling symlink
# some car left) declares nothing, and the roster loop below reports it
# as a check that could not run — which is the honest verdict, where an
# awk refusal here would take the whole roster down over one name.
readable_lints() {
    local path
    for path in $(LC_ALL=C ls infra/lint/*.sh); do
        [ -r "$path" ] && printf '%s\n' "$path"
    done
    return 0
}

consist_exclusions() {
    local listed
    # shellcheck disable=SC2046 # one path per line, none with a space
    listed=$(header_declarations "consist: skip" "why a bare tree cannot answer it" \
        $(readable_lints)) || return 1
    [ -n "$listed" ] && printf '%s\n' "$listed"
    return 0
}

# THE SERIAL LANE, declared the same way and for the same reason: the
# lint's author is the one who knows it reads something outside the
# tree. The pre-flight runs its roster CONCURRENTLY (see "Running a
# roster" below), and a lint whose header says
#
#     # preflight: serial — <what it reads that another reader shares>
#
# runs instead in one lane beside that pool, one lint at a time, in
# roster order. Two kinds today: a lint that reads the LIVE system of
# record or cluster (every lint that sources `lib/sor-read.sh`, pinned
# by gate_sh.rs `a_lint_that_reads_the_live_record_runs_in_the_serial_
# lane`), and one that holds host-wide state (`cargo-advisories` and
# the advisory DB under CARGO_HOME). The lane keeps a pre-flight ONE
# reader of the record, as it was when every lint ran in sequence — a
# dozen builders' pre-flights during a roll must not become three dozen
# simultaneous readers of it. It costs no wall time unless the lane is
# the longest path: it runs beside the pool, not after it.
#
# `<path>\t<why>` per lint, among the paths given (default: every lint).
serial_lane() {
    # shellcheck disable=SC2046 # one path per line, none with a space
    if [ $# -eq 0 ]; then set -- $(readable_lints); fi
    header_declarations "preflight: serial" "what it reads that another reader shares" "$@"
}

# FIRST on purpose: it says what this workspace cannot cover, which
# frames every result below it. A green pre-flight on a machine with
# no Postgres is 118 database-backed test targets unrun, and saying
# so before the rest is the difference between confidence and a
# gate failure eleven minutes later (design 775f0b35 Q3).
PREFLIGHT_FIRST="infra/lint/workspace-declares-what-it-runs.sh"

# One `<name> <path>` line per lint, in the order they run: the pinned
# first, then the directory in C-locale order, so two hosts ask the
# same questions in the same sequence. The excluded set cannot name a
# file that does not exist any more — it is read off the files that
# do — so the only roster entry that can be missing is the pinned one.
#
# `cargo-advisories` is the one lint allowed a network fetch: it is
# report-only (always exits 0) and soft-skips when the tool or the
# advisory DB is absent, so it cannot red a gate — only add a line.
preflight_roster() {
    local excluded path nl=$'\n'
    excluded=$(consist_exclusions) || return 1
    excluded=$(printf '%s\n' "$excluded" | cut -f1)
    # A serial-lane declaration with no reason is refused HERE, where the
    # consist skip's is, rather than silently run in the pool: the roster
    # is what every mode runs from, so a mute declaration stops them all.
    serial_lane > /dev/null || return 1
    if [ ! -f "$PREFLIGHT_FIRST" ]; then
        echo "gate.sh: the pre-flight roster names a lint that does not exist: $PREFLIGHT_FIRST" >&2
        return 1
    fi
    echo "$(basename "$PREFLIGHT_FIRST" .sh) $PREFLIGHT_FIRST"
    for path in $(LC_ALL=C ls infra/lint/*.sh); do
        [ "$path" = "$PREFLIGHT_FIRST" ] && continue
        case "${nl}${excluded}${nl}" in *"${nl}${path}${nl}"*) continue ;; esac
        echo "$(basename "$path" .sh) $path"
    done
}

# THE LISTINGS ANSWER BEFORE EVERY REFUSAL. `--roster` and `--exclusions`
# read no tree and run no check: they list infra/lint/ and what its
# headers declare, and the conductor's consist check asks the assembled
# tree's gate.sh for exactly that. Until 2026-09-18 this dispatch sat
# BELOW the disk floor, so at 9GB free on the conductor's volume
# `gate.sh --exclusions` was refused with "9GB free, need 12GB.
# Refusing to start." and the consist check recorded a failure it could
# not judge (backlog 13700f6f; CLAUDE.md Diagnosis: an infrastructure
# refusal is not a consist failure). The floor guards a gate RUN — a
# build that fills the volume — not a question about the roster; and
# the untracked-files refusal (`refuse_untracked_files`, the other
# exit-2 before a check runs) is asked only by the pre-flight modes,
# which certify a tree, where a listing certifies nothing. So the two
# listings dispatch here, in one place, ahead of both — pinned by
# gate_sh.rs `the_listings_answer_below_the_disk_floor`.
if [ "$ROSTER" -eq 1 ]; then
    preflight_roster
    exit $?
fi

# `<path>\t<why>` per excluded lint, in directory order — the set the
# roster above leaves out and the reason each lint gave. This is the
# print the conductor's consist check and gate_sh.rs both read.
if [ "$EXCLUSIONS" -eq 1 ]; then
    consist_exclusions
    exit $?
fi

# `<path>\t<why>` per lint that runs in the serial lane, in directory
# order — read-only, so it answers below the floor with the two above.
if [ "$SERIAL_LANE" -eq 1 ]; then
    serial_lane
    exit $?
fi

# DISK FLOOR, before anything compiles — and after the listings above,
# which compile nothing.
#
# On 2026-08-16 this box ran out of disk mid-`cargo build`. The failure
# was not a build error: the volume filled, the tool harness could no
# longer create a file to hold a command's output, and NOTHING would
# run — not the gate, not `df`, not the cleanup. Recovering it needed a
# human at a terminal.
#
# locomotive.sh has had exactly this check for the CI runner since
# 2026-08-14 (`min_free_gb`, default 70), written after a full disk
# surfaced as four unrelated boss-ledger tests failing on "could not
# extend file" and cost an hour of archaeology. Three hosts run builds
# — the runner, the dev pod, this box — and only the runner could say
# "not enough disk" before spending twenty minutes finding out. That
# asymmetry is the defect (CLAUDE.md 9a), not the number.
#
# A FLOOR, not a prediction. A cold workspace build measured ~74GB on
# the forge host; an incremental one on a warm target is a fraction of
# that, so a gate floor set at 74 would refuse almost every honest run.
# 12GB is set where it means something: below it a compile is likely to
# die partway and take the shell with it, and refusing costs two
# seconds instead of a wedged machine. It will not catch every
# too-tight case, and that is stated rather than papered over.
#
# The durable fix is not a bigger number: it is building in the dev pod
# (188GB on node-local scratch, one workspace instead of six worktrees
# each with their own target/). This is the guard for whichever host
# ends up running it.
#
# AND IT IS CHECKED BEFORE EVERY PHASE, not only at startup. A one-shot
# precondition cannot catch the failure it was written for: the run
# STARTS above the floor and then grows a `target/` — 32GB in the
# 2026-08-16 incident, 81GB on the Mac when this poll was added — so
# the only reading that matters is the one taken while the build is
# under way. `check()` is where every phase passes through, which makes
# it the poll point; the cost is one `df` per phase against a gate whose
# phases run for minutes.
#
# Tripping mid-run EXITS rather than recording a failed check. A gate
# that keeps going after this consumes the disk it just warned about,
# and the reported incident is precisely what that costs: the harness
# could no longer create the file it writes command output into, so
# `df` and `rm` stopped working too and the failure had disabled its
# own diagnosis.
#
# THE NUMBER LIVES IN infra/build-floor.env, with the dev pod reclaim's
# trigger defined above it (backlog 99ce8744). Until 2026-09-24 it was a
# literal here and the reclaim's /work floor a separate literal of 6, so
# the automatic pass never fired before this refused, and two builders
# in one hour lowered BOSS_GATE_MIN_FREE_GB by hand. The env knob stays
# for the tests that drive the refusal; the default is the file's, and
# a file that does not define it is refused rather than guessed at.
gate_floor_from="BOSS_GATE_MIN_FREE_GB"
if [ -z "${BOSS_GATE_MIN_FREE_GB:-}" ]; then
    gate_floor_from="GATE_MIN_FREE_GB in infra/build-floor.env"
fi
gate_min_free_gb="${BOSS_GATE_MIN_FREE_GB:-$(awk -F= '$1 == "GATE_MIN_FREE_GB" {v = $2} END {print v}' infra/build-floor.env 2>/dev/null)}"
case "${gate_min_free_gb:-empty}" in
    empty|*[!0-9]*)
        echo "gate: the disk floor is not a whole number (got '${gate_min_free_gb}' from ${gate_floor_from}) — refusing rather than guessing one." >&2
        exit 2
        ;;
esac

# WHERE THE RUN WRITES, not where it was started (backlog 878e5a0f).
# Until 2026-10-19 the floor read `df -Pk .` — the CHECKOUT's volume —
# in every mode. Measured 2026-10-17 ~23:00Z by builder run e4eee763: a
# linked worktree's checkout sat on /work (84% full, 6 GB free) while
# wt-cargo puts its cargo target on /scratch (248 GB free), where
# `--lint`'s clippy writes; `--lint` refused with "6GB free, need 12GB"
# before any check ran, and the builder shipped its car without the
# pre-flight this door exists for. The same hour a worktree under /tmp
# was not refused, so the verdict followed where the worktree lived
# rather than where the build writes, and run e205c820 measured the same
# line refusing `--quick`, which compiles nothing.
#
# So each MODE names the volumes it writes and the floor judges each:
#   - the lint roster's scratch, TMPDIR: every mode runs the roster;
#   - the cargo target, CARGO_TARGET_DIR or ./target: `--lint` and the
#     gate, the modes that compile. Read AFTER wt_isolate_target_dir
#     above, so a linked worktree is judged on the dir it will build in;
#   - the checkout: the gate alone, whose web install and builds write
#     into it. `--lint` and `--quick` write nothing there worth a floor.
# `--quick` holding TMPDIR to the build floor is stricter than its lints
# need, and is KEPT (backlog 011be442): no such refusal has been
# measured — on the dev pod /tmp is the node's root, 529 GB free on
# 2026-10-20 — and a lower number would be a second floor with no
# measurement behind it. The poll is also the cheap stop several suites
# drive `--quick` to (a fake df that trips before fmt, as
# a_quick_preflight_refuses_an_untracked_file.rs does), so dropping it
# moves those pins for a refusal nobody has seen.
# On the gate pod the checkout and the target are both on /gate-target
# (infra/gate-runner/run.sh), so its answer is the one it always gave,
# plus /tmp, which its tests write too; in forge CI and any lone clone
# ./target is inside the checkout, the same volume as before. On the
# GitHub mirror (.github/workflows/ci.yml) TMPDIR is unset, so /tmp is
# the runner's root filesystem — the one its "Free runner disk" step
# clears for the build and prints with `df -h /` — so that row reads the
# checkout's volume again and cannot move the verdict.
# CARGO_HOME is deliberately NOT a row: on the dev pod it is
# /work/home/.cargo, the checkout's /work, and judging /work against the
# build floor in `--lint` is exactly the refusal 878e5a0f removed. Cargo
# writes there only a download when the lockfile moves, and /work has
# its own keeper: the reclaim sidecar prunes it below the floor plus
# WORK_RECLAIM_MARGIN_GB (infra/build-floor.env).
#
# Each row is `<key>\t<path>\t<what writes there>`; the key picks the
# writer's repair in gate_floor_repair below.
gate_floor_volumes() {
    printf '%s\t%s\t%s\n' tmp "${TMPDIR:-/tmp}" "the lint roster's scratch (TMPDIR)"
    [ "$QUICK" -eq 1 ] && return 0
    printf '%s\t%s\t%s\n' target "${CARGO_TARGET_DIR:-target}" "the cargo target"
    [ "$LINT" -eq 1 ] && return 0
    printf '%s\t%s\t%s\n' checkout "$(pwd)" "the checkout"
}

# THE REPAIR FOLLOWS THE VOLUME THAT REFUSED (backlog 011be442). Until
# 2026-10-20 every refusal ended in one fixed paragraph — "drop target/
# dirs from landed worktrees: du -sh */target ... Better: build in the
# dev pod, which has 188GB of scratch" — written when the floor could
# only mean the checkout's volume on a workstation. Once the refusal
# named its volume (878e5a0f) the paragraph visibly mismatched: a
# /scratch refusal was told to look for */target where worktree targets
# are /scratch/target-<name>, a TMPDIR refusal got target advice, and
# "build in the dev pod" was circular on the dev pod, where every
# pre-flight runs. So each writer carries its own repair, at its own
# path, and a refusal prints the repair of every writer under the floor —
# several when writers share the full volume (review 2452d6ff, F1).
# On the dev pod the target's repair names the reclaim door rather than a hand rm -rf
# (review 2452d6ff, F2): the door spares the seed and records what it took.
gate_floor_repair() {
    local keys="$1" key path what
    while IFS=$'\t' read -r key path what; do
        case " ${keys} " in *" ${key} "*) ;; *) continue ;; esac
        case "$key" in
            tmp)
                echo "  remediation for the lint roster's scratch (TMPDIR=${path}): it holds what runs left behind —" >&2
                echo "    du -sh ${path}/* 2>/dev/null | sort -hr | head    # the largest leftovers" >&2
                echo "    rm -rf <a dir no running process owns>, or run with TMPDIR on a roomier volume" >&2
                ;;
            target)
                echo "  remediation for the cargo target (${path}): it is regenerable build output —" >&2
                echo "    du -sh $(dirname "$path")/* 2>/dev/null | sort -hr | head    # this target and its siblings" >&2
                # Print the bounded pass with the same seed naming and
                # declared transport as wt-cargo, not the caller's target
                # or token overrides (review 77b63de0, F3). Nothing runs here.
                echo '    (' >&2
                echo '      set -euo pipefail' >&2
                echo '      . infra/dev/wt-target-dir.sh' >&2
                echo '      scratch=${WT_TARGET_ROOT:-/scratch}' >&2
                echo '      common=$(git rev-parse --path-format=absolute --git-common-dir)' >&2
                echo '      seed=${WT_SEED:-$(wt_target_dir "$scratch" "$(dirname "$common")")}' >&2
                echo '      token_dir=$(tr -d "[:space:]" < infra/dev/machine-token-dir)' >&2
                echo '      token_host=$(tr -d "[:space:]" < infra/dev/sor-url)' >&2
                echo '      token_host=${token_host#*://}; token_host=${token_host%%[/?#]*}; token_host=${token_host##*@}; token_host=${token_host%%:*}' >&2
                echo '      [ -n "$token_dir" ] || { echo "reclaim: declared token directory is empty" >&2; exit 1; }' >&2
                echo '      [ -n "$token_host" ] || { echo "reclaim: declared SoR host is empty" >&2; exit 1; }' >&2
                echo '      env SCRATCH_MOUNT="$scratch" CARGO_TARGET_DIR="$seed" BOSS_MACHINE_TOKEN_DIR="$token_dir" BOSS_MACHINE_TOKEN_HOSTS="$token_host" bash infra/cluster/dev-scratch-reclaim.sh --scratch-floor' >&2
                echo '    )' >&2
                echo "      (/scratch/target-<worktree>) oldest first, sparing the seed, recorded on its packet" >&2
                echo "    elsewhere: cargo clean for this one, or rm -rf <a sibling target no build is using>" >&2
                ;;
            checkout)
                echo "  remediation for the checkout (${path}): it holds worktrees and their web installs —" >&2
                echo "    du -sh $(dirname "$path")/* 2>/dev/null | sort -hr | head" >&2
                echo "    git worktree remove <a worktree whose branch has landed>    # refuses one with uncommitted work" >&2
                ;;
            *)
                echo "  no repair is recorded for the volume '${key}' (${what}) — gate_floor_repair owes one." >&2
                ;;
        esac
    done < <(gate_floor_volumes)
}

# The nearest existing ancestor: a cold worktree's target dir does not
# exist until its first build, and df answers only for a path that does.
# Only a MISSING path walks up (backlog e9599816, review 5b87e9e7): `[ -e ]`
# is false for a path this account may not stat as well, and the walk then
# handed df the unreadable directory's readable parent, so the floor
# recorded the parent's volume as the path's. Below an ancestor this
# account cannot search, missing and denied look alike, so the path goes
# to df as itself: df gives no row, and the floor refuses it by name.
# A symbolic link that does not resolve is not missing either (review
# 7ea9fd07 F1): `[ -e ]` follows it, and the directory holding the link is
# on the link's filesystem, not its target's. So the walk stops there with
# the path itself. `[ -L link/ ]` follows the link as well, hence no
# trailing slash on the component it asks about.
gate_existing_path() {
    local p="$1"
    while [ "$p" != / ] && [ "$p" != "${p%/}" ]; do p="${p%/}"; done
    while [ ! -e "$p" ] && [ "$p" != / ] && [ "$p" != . ]; do
        if [ -L "$p" ]; then
            printf '%s\n' "$1"
            return 0
        fi
        p="$(dirname "$p")"
    done
    if [ "$p" != "$1" ] && [ -d "$p" ] && [ ! -x "$p" ]; then
        p="$1"
    fi
    printf '%s\n' "$p"
}

# One `<GB free>\t<mount>\t<what writes there>` line per volume, from ONE
# df over every path — one call per poll, as before, so a fake that
# shrinks across calls still models the incident call for call.
#
# ALL OR NOTHING (backlog 8a08c00d). df answers one row per path it can
# read, in order, and for a path it cannot it prints its complaint on
# stderr and NO row — measured on the dev pod 2026-10-21: `df -Pk /tmp
# /tmp /nonexistent-x /work` printed three rows for four paths and exited
# 1. Until then a short answer passed the floor on the rows that came
# back, each labelled with every writer, so the output claimed volumes
# were measured that were not, and df's stderr — the only copy of which
# path failed and why — went to /dev/null. Now a row short is an EMPTY
# report, which every reader takes as unmeasured, and df's stderr
# reaches the log.
#
# The df is overridable ONLY so the poll itself can be tested — a fake
# that shrinks across calls is a faithful model of the incident, and
# there is no other way to prove re-evaluation without actually filling
# a disk. The seam is handed the paths too, so a fake answers per path,
# one row each, as df does (the_disk_floor_measures_where_the_run_writes.rs,
# a_volume_df_did_not_answer_refuses_the_floor.rs).
# A fourth column carries the writer's key for gate_floor_repair;
# display and receipt readers retain the first three columns.
# Keep block sources distinct, and qualify pseudo filesystems by mount:
# names such as tmpfs alone do not identify a volume (review 7059bd3c).
# The dev pod's overlay and backing partition have different names but
# the same full df capacity snapshot. Coalesce that observation only
# when exactly one block source matches it; equal readings on two block
# sources cannot identify which backs the overlay. This is a capacity
# report, not proof of mount topology. Keep every label, writer and
# repair key, and the lowest free GB when repeated readings differ.
gate_free_report() {
    local keys=() paths=() whats=() key path what rows i=0 line
    while IFS=$'\t' read -r key path what; do
        keys+=("$key")
        paths+=("$(gate_existing_path "$path")")
        whats+=("${what}: ${path}")
    done < <(gate_floor_volumes)
    rows="$(${BOSS_GATE_DF_CMD:-df -Pk} "${paths[@]}" \
        | awk 'NR > 1 && $2 ~ /^[0-9]+$/ && $3 ~ /^[0-9]+$/ && $4 ~ /^[0-9]+$/ {print int($4 / 1024 / 1024) "\t" $6 "\t" $1 "\t" $2 ":" $3 ":" $4}')"
    [ -n "$rows" ] || return 0
    [ "$(printf '%s\n' "$rows" | wc -l)" -eq "${#paths[@]}" ] || return 0
    while IFS= read -r line; do
        printf '%s\t%s\t%s\n' "$line" "${whats[$i]}" "${keys[$i]}"
        i=$((i + 1))
    done <<< "$rows" | awk -F'\t' '
        {
            row = ++rows
            available[row] = $1
            mount[row] = $2
            source[row] = $3
            capacity[row] = $4
            writer[row] = $5
            repair[row] = $6
            if ($3 ~ /^\/dev\// && !seen_source[$4 SUBSEP $3]++) {
                backing_count[$4]++
                backing[$4] = $3
            }
        }
        END {
            for (row = 1; row <= rows; row++) {
                device = source[row] ~ /^\/dev\// ? source[row] : source[row] SUBSEP mount[row]
                if (source[row] == "overlay" && backing_count[capacity[row]] == 1)
                    device = backing[capacity[row]]
                if (!(device in free)) {
                    order[++n] = device
                    free[device] = available[row]
                }
                if (available[row] + 0 < free[device] + 0) free[device] = available[row]
                if (!seen_mount[device SUBSEP mount[row]]++)
                    mounts[device] = mounts[device] (mounts[device] == "" ? "" : ", ") mount[row]
                writers[device] = writers[device] (writers[device] == "" ? "" : "; ") writer[row]
                keys[device] = keys[device] (keys[device] == "" ? "" : " ") repair[row]
            }
            for (i = 1; i <= n; i++) {
                device = order[i]
                printf "%s\t%s\t%s\t%s\n", free[device], mounts[device], writers[device], keys[device]
            }
        }
    '
}

# The volumes df gave no row for, as `<path>\t<what writes there>`, asked
# one path at a time — which only a refusal pays for. A short combined
# answer cannot say which row it dropped: a row names the MOUNT, not the
# path asked, and two writers can share a mount. stderr is dropped HERE
# only because the combined call above already printed df's complaint.
gate_unanswered_volumes() {
    local key path what
    while IFS=$'\t' read -r key path what; do
        if [ -z "$(${BOSS_GATE_DF_CMD:-df -Pk} "$(gate_existing_path "$path")" 2>/dev/null \
            | awk 'NR > 1 && $4 ~ /^[0-9]+$/')" ]; then
            printf '%s\t%s\n' "$path" "$what"
        fi
    done < <(gate_floor_volumes)
}

# The lowest free GB across a report — the volume that binds.
gate_report_lowest() {
    printf '%s\n' "$1" | awk -F'\t' 'NF && (!seen || $1 + 0 < min + 0) {seen = 1; min = $1; low = $0} END {print low}'
}

# Startup reaches these helpers before the receipt and check machinery.
# Keep the same escaping and annotation path for early and mid-run refusals.
gh_escape_data() {
    local s="$1"
    s="${s//%/%25}"
    s="${s//$'\r'/%0D}"
    s="${s//$'\n'/%0A}"
    printf '%s' "$s"
}
gh_annotate_refusal() { # <why>
    [ "${GATE_ANNOTATE:-0}" -eq 1 ] || return 0
    printf '::error title=GATE REFUSED::%s\n' "$(gh_escape_data "$1")"
}

# A volume this run writes that df did not answer for is refused like
# one under the floor, and on the receipt the same way: the run has not
# measured it, and a floor judged on the volumes that did answer is a
# guess (backlog 8a08c00d). Before, this refusal named every path and
# none in particular, and mid-run it left no receipt at all.
gate_refuse_unmeasured() {
    local when="$1" missing
    missing="$(gate_unanswered_volumes)"
    # Every path answered when asked alone: the combined call came back
    # short and cannot say which row it dropped, so none stands measured.
    [ -n "$missing" ] || missing="$(gate_floor_volumes | cut -f2-)"
    echo "gate: could not read free space for every volume this run writes — refusing ${when} rather than guessing." >&2
    echo "  df gave no row for:" >&2
    printf '%s\n' "$missing" | awk -F'\t' '{printf "    %s — %s\n", $1, $2}' >&2
    GATE_REFUSAL="no free space read (${when}) for $(printf '%s\n' "$missing" | awk -F'\t' '{printf "%s%s, %s", sep, $1, $2; sep = "; "}')"
    if declare -F write_receipt >/dev/null 2>&1; then
        write_receipt "refused"
    else
        gh_annotate_refusal "$GATE_REFUSAL"
    fi
    exit 2
}

# `when` is "to start" or "to continue" — the distinction matters when
# reading a log: the second means the run itself ate the headroom.
require_headroom() {
    local when="$1" report lowest avail
    report="$(gate_free_report)"
    if [ -z "${report}" ]; then
        gate_refuse_unmeasured "$when"
    fi
    lowest="$(gate_report_lowest "$report")"
    avail="$(printf '%s\n' "$lowest" | cut -f1)"
    if [ "${avail}" -ge "${gate_min_free_gb}" ]; then
        return 0
    fi
    echo "gate: ${avail}GB free, need ${gate_min_free_gb}GB. Refusing ${when}." >&2
    # Every volume measured, so the reader sees which one refused and
    # that the others were fine (backlog 878e5a0f: the refusal named no
    # volume, and the target's 248 GB was found only by asking again).
    echo "  measured where this run writes:" >&2
    printf '%s\n' "$report" | awk -F'\t' '{printf "    %sGB free on %s — %s\n", $1, $2, $3}' >&2
    echo "  A build that fills this volume does not fail cleanly — it wedges the" >&2
    echo "  shell, and on 2026-08-16 it stopped even \`df\` from running." >&2
    # The repair of EVERY row under the floor, not only the row that binds
    # (review 2452d6ff, F1): writers that share a volume tie at one free
    # GB, and the lowest row is the first of them, which is always TMPDIR.
    # On the dev pod / (TMPDIR=/tmp) and /scratch are one partition, so a
    # --lint refusal there printed only the /tmp repair, never the target's.
    gate_floor_repair "$(printf '%s\n' "$report" | awk -F'\t' -v f="$gate_min_free_gb" '$1 + 0 < f + 0 {print $4}' | tr '\n' ' ')"
    # A REFUSAL IS NOT A FAILURE, and the receipt has to say which.
    #
    # The distinction already lived in the exit code — `exit 1` after
    # `write_receipt "failed"` means "I ran the checks and the branch is
    # bad"; `exit 2` means "I declined to run" — but a refusal wrote no
    # receipt at all, so every reader downstream saw only a dead run and
    # guessed. On 2026-09-02 that guess cost two trains: CI reported a
    # plain failure, the conductor recorded it as a verdict on the
    # consist, and the cars aboard were one auto-cancel away from taking
    # strikes for a full disk on the host. Two strikes hold a car out of
    # the queue until a human looks.
    #
    # `refused` is deliberately its own word, not a flavour of failed: a
    # reader that only knows green/failed must not silently round this
    # to either. Written before exiting so the reason survives the
    # process.
    # The binding volume rides AFTER the words readers already match on.
    GATE_REFUSAL="${avail}GB free, need ${gate_min_free_gb}GB (${when}) on $(printf '%s\n' "$lowest" | cut -f2), $(printf '%s\n' "$lowest" | cut -f3)"
    # The startup call happens before `write_receipt` and GATE_RECEIPT
    # exist — nothing has run yet, so there is no receipt to write and
    # an annotation carries the reason. The mid-run calls (one before
    # every phase) are the ones a reader needs, and by then both are
    # defined. Guarding on the function keeps that honest instead of
    # emitting a half-built receipt.
    if declare -F write_receipt >/dev/null 2>&1; then
        write_receipt "refused"
    else
        gh_annotate_refusal "$GATE_REFUSAL"
    fi
    exit 2
}

# A worker's tests can leave too little room for the pre-flight that must
# follow them; the helper says what goes and why that is safe.
[ "$LINT" -eq 0 ] || wt_drop_unread_incremental "$(pwd -P)"
require_headroom "to start"

# ---------------------------------------------------------------------
# `-p` states a belief; the tree states a fact
# ---------------------------------------------------------------------
# Car mode asks the author which crates they changed, and on 2026-08-16
# the answer was wrong in the way that matters. A docs branch was gated
# `-p boss-docs` while `git add -A` had also swept an uncommitted
# crates/core/boss-jobs change into the commit — so the gate compiled
# the crate the author believed they touched, missed two independent
# defects in the one they had, and a three-car train went red on
# clippy (a6ffcb7c).
#
# The fix is not a new flag to remember. A flag you have to remember is
# the folklore this repo keeps paying for; the check has to fire
# exactly when `-p` is used, which is when the belief is being stated.
# So: derive the crate set from the tree and refuse a `-p` that does
# not cover it.
#
# Derivation is deliberately dumb — a path under crates/<tier>/<name>/
# means <name>. Two extras earn their place:
#
#   docs/design/ used to map to boss-docs, because those markdown files
#       were INPUT to a corpus gate: boss-docs/tests/docs_corpus_presents.rs
#       parsed every one, so a docs-only change really could fail a
#       crate's tests. That crate, the test and the corpus index behind
#       it were deleted on 2026-09-10 (backlog f5da586c) — the packet is
#       the doc — so docs/design/ now implies no crate, like every other
#       path under docs/. The rule it illustrated still holds for the
#       data files below: path-to-crate is not the same question as
#       which SOURCE files a crate compiles.
#
#   Data files some crate's test READS, so changing one can redden that
#   crate without touching a line of its source:
#     infra/gate.sh, infra/lint/*, .forgejo/workflows/ci.yml
#         -> boss-testing, which owns gate_sh.rs. That test pins that
#            ci.yml invokes this script, that this script runs every
#            check, and that every infra/lint/*.sh either runs in the
#            pre-flight or is named in its exclusion set. Omitting these would let `--auto` skip the only
#            test guarding the file being edited — which this very car
#            would have done to itself.
#            infra/lint/* ALSO implies boss-cli (added with backlog
#            294bb7c9): train/consist.rs's `the_roster_is_the_lint_directory
#            _itself` reads infra/lint/ and asserts every lint the
#            delivery policy excuses is STILL a file there, so deleting
#            or renaming a lint reddens the conductor's consist check.
#            The gate already compiles boss-testing for these paths;
#            compiling the other reader too is the cheap half.
#     infra/dispatcher/rules/*.toml -> every crate that calls
#            `boss_testing::dispatcher_rules_dir()`, DERIVED by
#            `rules_crates` below rather than listed on this line
#            (backlog a6100e01) — boss-dispatcher, which owns
#            dispatcher_rules_seed.rs. It compares the seeded registry
#            against that directory in BOTH directions, and skipping the
#            authored half is what reddened the 13-car train
#            20260815-0621.
#            AND boss-brewery-engine, decided with backlog 294bb7c9 —
#            the one reader still on the shape line.
#            protocol_holds_e2e.rs's `overhead_absorption_rules_agree`
#            reads three NAMED rule files and asserts the three overhead
#            drivers and their rates match the brewery's own table — a
#            §9a pin on a fact that lives twice, whose own doc comment
#            says "change a rate → change it here + in the rule's own
#            file". Scoped out, a rate edit passes the gate and the two
#            halves disagree silently. It is listed rather than derived
#            because the test assembles the filename at run time
#            (`rules_dir.join(format!("{name}.toml"))`), so no scan of
#            the source can see which rule files it reads; the derivation
#            below finds literals, not format strings.
#            AND boss-dispatcher-handlers (backlog 757a67bd): cascade.rs's
#            `every_shipped_trigger_has_something_upstream` reads every
#            rule through `boss_testing::dispatcher_rules_dir()`, a call
#            no literal scan sees, so a rule whose trigger had nothing
#            upstream gated green and landed main red (#770). That test
#            is ALSO a tree-wide pin, so a train scoped off its consist
#            runs it too; the derivation runs the crate's whole suite.
#            AND boss-testing, whose four rule-reading script tests the
#            hand list still missed after #770 — which is why the list
#            became a derivation (backlog a6100e01).
#     examples/<tenant>/seeds/* -> boss-jobs for workflows.toml (its
#            seed_loader parses the brewery's bundle through the
#            viability lint), boss-sim for tenant.toml (seven of its
#            shape-driven unit tests load that exact file),
#            boss-policy-client for policy_rules.toml (its loader's unit
#            tests parse the brewery's grants), and
#            boss-<tenant>-engine for anything in the bundle — four of
#            the brewery's TOMLs are `include_str!`d into that crate, so
#            they are compile input, and its layer-1 lint test reads the
#            directory. This line was missing until backlog b59efe54:
#            the rule above it was written for infra/platform/workflows
#            and the tenant's equivalent never got a line beside it, so
#            a bundle-only car scoped to ZERO crates and the one test
#            that can reject a broken predicate never ran on it. The
#            tenant name is DERIVED from the directory, never listed — a
#            brewery-only rule would have left the same hole for the
#            used-device-shop bundle and its 36 kinds while it lived
#            (retired 2026-09-24, backlog a8991c86), and for the next.
#
#   Anything else (infra/, apps/, .forgejo/) maps to no crate and is
#       REPORTED rather than ignored. The lints already run repo-wide,
#       so there is nothing to scope — but the author should see the
#       list, because a file they did not expect is the whole warning.
changed_paths() {
    # THE QUESTION IS "what will this car land", and that has three
    # answers depending on where the author is in the loop. Asking only
    # the first two is a bug I shipped: `--auto` derived from the
    # WORKING TREE alone, so gating after a commit — or after a rebase,
    # which is when you most want to re-check — found a clean tree,
    # scoped to nothing, skipped every cargo phase and reported
    # "all checks green". A gate that runs nothing must never say that.
    #
    # THE UNION, NEVER THE FIRST NON-EMPTY (backlog d472aeaf). This
    # used to answer with staged, else dirty, else the commits, so ONE
    # uncommitted file stood in for the whole car. Measured 2026-11-05 on
    # car 7aef2405 (worker exec 50b5e521): its commits changed boss-jobs,
    # boss-cli and boss-dispatcher-handlers, an earlier `wt-cargo test`
    # had re-resolved Cargo.lock in the worker, and `--lint` mapped that
    # one dirty file, which names no crate, to "no crate implied —
    # skipping clippy". The car lands its commits AND whatever is
    # committed next, so all four sets are what it lands; a path in more
    # than one is named once. Over-scoping is the safe direction.
    #
    # EVERY READ IS `-z` (review 93d22fbe R1). Line-oriented, git's
    # default core.quotePath spells `crates/core/boss-a/src/café.rs` as
    # `"crates/core/boss-a/src/caf\303\251.rs"`, the leading quote
    # matches no `^crates/` shape, and a car whose change was that file
    # skipped clippy. NUL-separated output is never quoted.
    #
    # AND EVERY NAME STAYS ONE LINE (review d0d0a78d R2). The readers
    # downstream are line-oriented, and a newline is a legal byte in a
    # git path: turned back into a line break, `infra/platform/w/a<LF>b.toml`
    # became two fragments, neither matched the `.toml$` shape that
    # scopes boss-jobs, and the car skipped clippy; a name that was only
    # a newline was dropped outright. So each NUL-ended name is read
    # whole and a newline inside it is spelled `\n`, which keeps the
    # name's prefix and suffix — every reader matches shapes, none opens
    # the file.
    {
        git diff --no-renames -z --cached --name-only 2>/dev/null
        git diff --no-renames -z --name-only 2>/dev/null
        git ls-files -z --others --exclude-standard 2>/dev/null
        # The commits this branch adds over the trunk. A clean tree on a
        # branch with commits is not "no change" — it is a car that is
        # ready, which is exactly when it gets gated. No base answers
        # none here; `--lint` asks `branch_base` itself and refuses to
        # read that as "nothing to compile".
        local base
        if base=$(branch_base); then
            git diff --no-renames -z --name-only "$base" HEAD 2>/dev/null
        fi
    } | while IFS= read -r -d '' name; do
        printf '%s\n' "${name//$'\n'/\\n}"
    done | sort -u
}

# The commit this branch forked from the trunk, or exit 1 when there is
# no trunk ref or it shares no history with HEAD. Its own function so
# `--lint` can tell "the car adds no commit" from "the car's commits are
# unknowable" — the second is not evidence that nothing compiles.
branch_base() {
    local base
    [ -n "$AUTO_TRUNK" ] || return 1
    base=$(git merge-base "$AUTO_TRUNK" HEAD 2>/dev/null) || return 1
    [ -n "$base" ] || return 1
    printf '%s\n' "$base"
}

# Paths whose correctness ONLY a database can judge. A migration is
# valid SQL long before it is a valid migration: ordering against a
# unique index, agreement with the registry seed it duplicates, and
# whether it applies at all on top of the migrations already recorded
# are all invisible to shape lints and to `bash -n`.
#
# This list is the answer to three red trains on 2026-08-18, every one
# of them from a car whose local gate read "26 of 28 — the two
# failures are the absent local Postgres". That sentence was true and
# the car was still broken; the receipt gave no way to tell those
# apart, so the author (me) supplied the optimistic reading each time.
db_backed_paths() {
    changed_paths | grep -E '^infra/postgres/schema/|^infra/dispatcher/rules/[^/]*\.toml$|/seeds/[^/]*\.toml$' || true
}

# Did the checks that need a live database actually pass? `fixture`
# standing up IS the database being reachable, so a fixture failure
# means every DB-backed result below it is absent rather than green.
db_checks_passed() {
    local entry name result seen=0
    for entry in ${RAN+"${RAN[@]}"}; do
        name="$(ran_name "$entry")"; result="$(ran_result "$entry")"
        case "$name" in
            fixture|test|"test build") seen=1; [ "$result" = "pass" ] || return 1 ;;
        esac
    done
    [ "$seen" -eq 1 ]
}

crates_from_paths() {
    changed_paths | path_map | tr ' ' '\n' | sed '/^$/d'
}

# Following invariant-register.sh and no-secrets.sh: a check that
# cannot demonstrate itself is a check nobody can trust. This one is
# pure string work, so it runs every time car mode does — a rule that
# only self-tests when asked is a rule that stops working quietly.
#
# The fixtures are path lists rather than real trees on purpose. The
# rule under test is paths -> crates; staging files would test git.
# ---------------------------------------------------------------------
# Files a crate READS: derived from the tree, never listed here
# ---------------------------------------------------------------------
# The rules below are hand-written path shapes, and hand-written shapes
# only cover the couplings somebody noticed. On 2026-09-10 a survey found
# the cost (backlog 294bb7c9): nine infra paths that a crate compiles in
# or a test executes mapped to NO crate, and one —
# infra/deploy-services.sh — was positively asserted to map to none while
# boss-ports `include_str!`s it. A car editing it scoped away the very
# test CLAUDE.md §9a cites as the fix for "two services silently absent
# from a deploy".
#
# So don't list them: DERIVE them. A crate that reads a file names that
# file, and the name is in the source. Two scans answer it, and each is
# one fact, not a roster:
#
#   A COMPILE INPUT escapes its own crate. `include_str!("../../../..
#   /infra/deploy-services.sh")`, a build.rs `.join("../../../infra/
#   estate/observe-lib.sh")`, a `#[cfg(test)]` read of `../../../infra/
#   gate-runner/gate-runner.yaml` — all are relative literals that climb
#   out of the crate, which is a shape nothing else has. Anywhere in the
#   crate's .rs, because `include_str!` and build.rs are not confined to
#   tests/.
#
#   A TEST SUBJECT is named repo-relative. boss-testing's script tests do
#   `read("infra/ops/ops-runner.sh")` from a root joined separately, so
#   there is no `../` to key on — but a plain repo path literal inside a
#   crate's tests/ directory that names an existing file is a fixture by
#   construction. Restricted to tests/ deliberately: the same literal in
#   src/ is usually prose (boss-content's 503 body mentions
#   infra/deploy-services.sh in a help string, and boss-policy's and
#   boss-jobs' port defaults mention it in comments), and mapping those
#   would compile three crates for a shell-script edit.
#
#   A PATH BEING JOINED is a path being read, wherever it sits. The
#   two shapes above left one idiom uncounted: a `#[cfg(test)]` module
#   under src/ reading `boss_testing::repo_root().join("docs/
#   tenant-contract.md")` — repo-relative, so not escaping, and not in
#   tests/. On 2026-09-19 train #470's car 4f1ba1f9 edited that doc
#   without editing the CONTRACT it is held equal to; the pin lives in
#   boss-cli's src/tenant.rs, the car derived boss-gateway alone, the
#   train gate derived the same, and origin/main went red on the pin
#   the first time anything ran it, striking the next car gated on top
#   (backlog 1b52c278). Measured at #471: eight (path, crate) pairs sat
#   outside the index this way (estate.toml, sor-ports.env,
#   pod-build.env, as-gate-uid.sh, access.toml, tax.toml, the contract
#   doc). What separates them from the prose the src/ restriction
#   exists for is the call around the literal: `.join("…")` is a path
#   being built, and a sentence never sits inside one. So a literal
#   whose immediate prefix is `.join(` counts in src/ too — still
#   subject to the existence test, so `dir.join("seeds/x.toml")` on a
#   scratch base maps to nothing because no such file sits at the root.
#
#   A PATH NAMED BY A CONST is the same read one step removed. boss-cli's
#   recovery.rs holds its sheet as `pub const SOURCE: &str = "infra/
#   recovery/re-entry.toml"` and joins the CONST, so the literal sits
#   beside no `.join(` and an edit to the sheet scoped boss-cli out
#   (backlog 6ac90873). A const or static whose whole value is the
#   literal is a name given to a path, never a sentence, so it counts in
#   src/ too. Measured at 21d83290 it adds thirteen pairs. Twelve are
#   files their crate reads: the recovery sheet and five of its inputs,
#   boss-ports' launcher and service map, the brief's instance table and
#   dev-pod manifest, the
#   trust areas, the break-glass manifest the gateway checks against.
#   The thirteenth, conductor.rs's PHONE_STRIP, names a real web test as
#   a fixture path in a scratch repo, so editing that one test also
#   compiles boss-cli — over-scoping, the safe direction. Absolute literals (`/var/run/secrets/…`) are the host's, not the
#   tree's, and are dropped before the existence test can pass them.
#
#   A FILE A DATA FILE NAMES is read by that data file's readers.
#   `data_file_refs` below takes one hop out of the index: every
#   `file = "…"` a TOML in it names is an input of the TOML's crates.
#   The recovery sheet names ~27 files that way and boss-cli's
#   `the_roads_the_runbooks_held_are_on_the_sheet` reads each one through
#   it, so car 594df586 edited the backup manifest, derived boss-testing
#   alone, gated green, and that test was red on its head (review
#   298f7808).
#
# RESOLVED AGAINST TWO BASES because the two idioms differ:
# `include_str!` is relative to the source FILE, while
# `env!("CARGO_MANIFEST_DIR").join("../../../x")` is relative to the
# crate ROOT. A literal that lands on a real file under either is a
# reference to it; one that lands nowhere (`"../../etc/passwd"` in a
# traversal test, `"../fixtures/upstream.git"` in an assertion) is not,
# and the existence test is what separates them — no allow-list.
#
# TWO EXCLUSIONS, both measured, both deliberate:
#
#   infra/postgres/schema/** — boss-testing's build.rs compiles every
#   migration in, and boss-jobs names one in a test, so this scan would
#   map migrations to those TWO crates — an under-count, and a wrong
#   shape: a migration is read by every crate that stands up the
#   schema, not by the ones that mention it by path. `schema_readers`
#   below derives that set, and `path_map` applies it to any change
#   under this tree (backlog 4711828d).
#
#   docs/design/** — boss-jobs' subject_existence_pg.rs uses
#   "docs/design/subject-identity-and-relationships.md" as a Subject ID,
#   not as a file it reads. It is a path-shaped string that happens to
#   name a real file, so the existence test cannot tell it apart, and
#   including it would compile boss-jobs for any docs-only car. The one
#   real dependency in the docs tree (gate_sh.rs reads
#   docs/runbooks/dev-environment-bootstrap.md) is outside design/ and is
#   picked up normally.
#
# Cost: one awk pass over 843 .rs files, ~0.12s, once per invocation.
# `[ -f ]` is a builtin, so filtering the candidates costs no processes.
#
# `/dev/null` is passed to awk as a guaranteed file argument, and it is
# not decoration: GNU xargs runs the command once even with no input, and
# an awk with no file arguments reads STDIN — which here is the gate's own
# stdin. That is the same defect this car fixes on the other side (a
# check inheriting the gate's stdin), so the scanner must not commit it.
# A fixed file argument closes it portably, where `xargs -r` would not
# (BSD xargs has no -r).
TREE_WIDE_FILE_PATTERN='^//! tree-wide pin( —|$)'

file_input_index() {
    local path crate
    file_input_scan 0 | sort -u | while read -r path crate; do
        case "$path" in
            crates/*|infra/postgres/schema*|docs/design/*) continue ;;
        esac
        if [ -f "$path" ]; then printf '%s %s\n' "$path" "$crate"; fi
    done
}

# THE ONE SCAN behind the index above and `reader_tests` below (backlog
# 136d6b5b), so the two cannot disagree about which literal is a read
# (CLAUDE.md §9a). With <want_tests> 0 it prints `<path> <crate>` per
# literal, both resolutions, for the index to filter — byte for byte
# what the index's own awk printed before this scan was shared; the
# tests mode only ADDS (infra/tests/gate-input-scope-test.py holds both).
# With 1 it prints `<path> <crate> <file> <test> <lines>`: <file> is the
# .rs that holds the literal, <test> the `#[test]`-attributed fn around
# it under src/ and <lines> its `<first>:<last>` line range (both `-`
# for a tests/ file, or src/ code outside any test). Every src/ test fn
# is also printed as `T <crate> <fn> <file> <first>:<last>`, because
# `cargo test -- <name>` is a SUBSTRING filter and runs every test whose
# name holds <name>; `reader_tests` reads those ranges for a database.
#
# A TEST FN ENDS at a line that is its own indent and `}` — rustfmt's
# shape, which `cargo fmt` holds every file in this tree to — or on its
# own line when it opens and closes there; <last> 0 is the end of file.
file_input_scan() { # <want_tests: 0|1>
    find crates -name '*.rs' -print0 2>/dev/null | xargs -0 awk -v global_marker="$TREE_WIDE_FILE_PATTERN" -v want_tests="$1" '
        # `a/b/../c` -> `a/c`, iteratively, with no realpath: GNU
        # realpath --relative-to does not exist on a Mac, and the Mac
        # gate and the runner must derive the same scope.
        function resolve(base, rel) {
            if (rel !~ /^\.\.\//) return rel
            while (sub(/^\.\.\//, "", rel)) {
                if (base ~ /\//) sub(/\/[^\/]*$/, "", base); else base = ""
            }
            return (base == "" ? rel : base "/" rel)
        }
        function flush_test(last,   i) {
            for (i = 1; i <= nbuf; i++) print buf[i] " " test " " test_first ":" last
            print "T " test_crate " " test " " test_file " " test_first ":" last
            nbuf = 0
            test = ""
        }
        FNR == 1 {
            if (test != "") flush_test(0)
            pending = 0
            crate = ""
            global_target = 0
            n = split(FILENAME, p, "/")
            if (n >= 4 && p[1] == "crates") {
                crate = p[3]
                root = p[1] "/" p[2] "/" p[3]
                dir = FILENAME
                sub(/\/[^\/]*$/, "", dir)
                intests = (index(FILENAME, root "/tests/") == 1)
            }
        }
        crate == "" { next }
        # A declared top-level integration target already runs WHOLE
        # in run_tree_wide_pins, even in lints-only auto mode. Making
        # its inputs select the crate runs unrelated tests as well
        # (271a2f6e: a decision-record fold paid 34 gate minutes).
        # A function-level marker in src/ cannot exempt its module.
        $0 ~ global_marker && intests && n == 5 { global_target = 1 }
        global_target { next }
        /^[[:space:]]*\/\// { next }
        want_tests && !intests {
            if (test == "" && $0 ~ /^[[:space:]]*#\[([A-Za-z0-9_]+::)*test([](]|$)/) {
                pending = 1
            } else if (test == "" && match($0, /(^|[^A-Za-z0-9_])fn [A-Za-z0-9_]+/)) {
                if (pending) {
                    test = substr($0, RSTART, RLENGTH)
                    sub(/^.*fn /, "", test)
                    test_crate = crate
                    test_file = FILENAME
                    test_first = FNR
                    nbuf = 0
                    indent = $0
                    sub(/[^[:space:]].*$/, "", indent)
                    closes = ($0 ~ /\{.*\}[[:space:]]*$/)
                }
                pending = 0
            }
        }
        {
            rest = $0
            while (match(rest, /"[^"]*"/)) {
                spec = substr(rest, RSTART + 1, RLENGTH - 2)
                joined = (substr(rest, 1, RSTART - 1) ~ /\.join\($/)
                named = (substr(rest, 1, RSTART - 1) ~ /^[[:space:]]*(pub(\([a-z]+\))? )?(const|static) [A-Z0-9_]+: &[^=]*str = $/)
                rest = substr(rest, RSTART + RLENGTH)
                # A test can also join a root document such as CLAUDE.md.
                if (spec !~ /\// && !(want_tests && test != "" && joined && spec ~ /^[[:alnum:]_-]+\.md$/)) continue
                # A literal with whitespace in it is a sentence that
                # mentions a path, not a path.
                if (spec ~ /[[:space:]]/) continue
                # Absolute paths are the host, never the tree.
                if (spec ~ /^\//) continue
                # Outside tests/, only an ESCAPING literal counts — or
                # one being `.join`ed onto a base (backlog 1b52c278), or
                # one that IS a const/static (backlog 6ac90873).
                if (!intests && !joined && !named && spec !~ /^\.\.\//) continue
                if (!want_tests) {
                    print resolve(dir, spec) " " crate
                    print resolve(root, spec) " " crate
                } else if (!intests && test != "") {
                    buf[++nbuf] = resolve(dir, spec) " " crate " " FILENAME
                    buf[++nbuf] = resolve(root, spec) " " crate " " FILENAME
                } else {
                    print resolve(dir, spec) " " crate " " FILENAME " - -"
                    print resolve(root, spec) " " crate " " FILENAME " - -"
                }
            }
        }
        want_tests && test != "" && (closes || $0 == indent "}") { flush_test(FNR); closes = 0 }
        END { if (test != "") flush_test(0) }
    ' /dev/null
}

# The bounded START fixture checks its source reads against the citations
# printed by the renderer (f99ef3bb, cc50af09). Select its crate pins
# from those same reads, including crate paths the reader map skips.
# This augments only preflight's pin plan, so the gate's suite scope
# still comes from crates_from_paths.
start_source_pin_crates() { # <changed paths, newline separated>
    local reads
    reads=$(file_input_scan 1) || return 1
    printf '%s\n' "$reads" | awk -v paths="$1" '
        BEGIN { n = split(paths, changed, "\n"); for (i = 1; i <= n; i++) want[changed[i]] = 1 }
        ($1 in want) && $2 == "boss-cli" && $4 == "an_invariant_source_change_reads_its_bounded_start_headroom_before_the_gate" { print $2 }
    ' | sort -u
}

# THE TESTS THAT READ A CHANGED FILE, for `--lint` (backlog 136d6b5b).
# The index above answers "which CRATE reads this file", and `--lint`
# used it only to scope clippy, so a test that reads the file was
# compiled and never run. Three reds of 2026-11-20 were that gap: a lib
# test in boss-dispatcher-handlers reading infra/dev/factory-loop.sh
# (gate 6cca2a8f), and the two older items it folds in — a boss-testing
# test of infra/dev/drain.md (6618d9ab) and the tests that lift blocks
# out of infra/gate-runner/run.sh (888109b6).
#
# One row per read of a changed path, from the same scan as the index:
#   run <crate> <selector> <name>   `--lint` runs it, as a crate pin runs
#   db <crate> <selector> <name> <file>
#                                   it opens a test database: still the
#                                   gate's, because on the dev pod
#                                   127.0.0.1 may be production
#   unplaced <file> <path>          a read this map cannot tie to one
#                                   test (src/ code outside a test, a
#                                   tests/ module): still the gate's
#   unread <name> <file> <module>   a tests/ reader with a module this
#                                   cannot read, so cannot call clean:
#                                   still the gate's
# A tests/<file>.rs literal is the whole `test:<file>` target, held when
# any file of its module tree — `#[path]` modules included, see
# `rust_module_files` — opens a test database.
# A src/ literal is the `#[test]` fn around it, held when that fn, or
# any test fn of its crate whose name holds its name, opens one. "Opens"
# is read as CODE, by `rust_ranges_name_a_test_database` below — never
# a mention: the first form held any file whose TEXT held the word, and
# so held gate_sh.rs, the main reader of this script, because its prose
# and its string literals talk about the database; --lint passed and
# gate a5e9a782 went red on gate_sh.rs (backlog 136d6b5b).
# Paths the index leaves out (crates/, the schema, docs/design) are
# left out here for the same reasons.
reader_tests() { # <changed path>... (every changed path when none)
    local changed rows specs held crate file test rel sel stem m roots tree unread
    if [ "$#" -gt 0 ]; then changed=$(printf '%s\n' "$@"); else changed=$(changed_paths); fi
    [ -n "$changed" ] || return 0
    # `row <crate> <file> <test>` per read of a changed path, and `spec
    # <key> <file> <first> <last>` per line range that decides whether a
    # src/ reader is held: its own fn and every test fn of its crate its
    # name is a substring of, keyed `<crate>:<fn>`.
    rows=$(file_input_scan 1 | awk -v changed="$changed" '
        BEGIN { n = split(changed, c, "\n"); for (i = 1; i <= n; i++) if (c[i] != "") want[c[i]] = 1 }
        $1 == "T" { k = ++nt[$2]; tn[$2, k] = $3; tf[$2, k] = $4; tr[$2, k] = $5; next }
        $1 ~ /^(crates\/|infra\/postgres\/schema|docs\/design\/)/ { next }
        ($1 in want) && !(($2 " " $3 " " $4) in seen) { seen[$2 " " $3 " " $4] = 1; rows[++nr] = $2 " " $3 " " $4 }
        END {
            for (i = 1; i <= nr; i++) {
                split(rows[i], f, " ")
                print "row", f[1], f[2], f[3]
                if (f[3] == "-") continue
                for (j = 1; j <= nt[f[1]]; j++) {
                    if (index(tn[f[1], j], f[3]) == 0) continue
                    split(tr[f[1], j], r, ":")
                    print "spec", f[1] ":" f[3], tf[f[1], j], r[1], r[2]
                }
            }
        }') || return 1
    [ -n "$rows" ] || return 0
    # A tests/ reader's ranges are every file of its module tree, whole,
    # keyed by the reader (see `rust_module_files`); a module that tree
    # cannot read holds the reader as `unread`.
    roots=$(printf '%s\n' "$rows" | sed -n 's/^row //p' | while read -r crate file test; do
        rel=${file#crates/*/"$crate"/}
        case "$rel" in tests/*/*) ;; tests/*.rs) printf '%s\n' "$file" ;; esac
    done | sort -u)
    tree=""
    if [ -n "$roots" ]; then tree=$(printf '%s\n' "$roots" | rust_module_files) || return 1; fi
    unread=$(printf '%s\n' "$tree" | awk 'NF == 2 && substr($2, 1, 1) == "!"')
    specs=$(
        printf '%s\n' "$rows" | sed -n 's/^spec //p'
        printf '%s\n' "$tree" | awk 'NF == 2 && substr($2, 1, 1) != "!" { print $1, $2, 1, 0 }'
    )
    held=$(printf '%s\n' "$specs" | rust_ranges_name_a_test_database) || return 1
    local out runs
    out=$(printf '%s\n' "$rows" | sed -n 's/^row //p' | while read -r crate file test; do
        [ -n "$crate" ] || continue
        rel=${file#crates/*/"$crate"/}
        case "$rel" in
            tests/*/*)
                printf 'unplaced %s\n' "$file"
                ;;
            tests/*.rs)
                stem=${rel#tests/}
                stem=${stem%.rs}
                m=$(printf '%s\n' "$unread" | awk -v f="$file" '$1 == f && !said { print substr($2, 2); said = 1 }')
                if [ -n "$m" ]; then
                    printf 'unread %s %s %s\n' "$stem" "$file" "$m"
                    continue
                fi
                case $'\n'"$held"$'\n' in
                    *$'\n'"$file"$'\n'*) printf 'db %s test:%s %s %s\n' "$crate" "$stem" "$stem" "$file" ;;
                    *) printf 'run %s test:%s %s\n' "$crate" "$stem" "$stem" ;;
                esac
                ;;
            src/*)
                if [ "$test" = "-" ]; then
                    printf 'unplaced %s\n' "$file"
                    continue
                fi
                sel=$(tree_wide_target "${file%%/src/*}" "${rel#src/}")
                case $'\n'"$held"$'\n' in
                    *$'\n'"$crate:$test"$'\n'*) printf 'db %s %s %s %s\n' "$crate" "$sel" "$test" "$file" ;;
                    *) printf 'run %s %s %s\n' "$crate" "$sel" "$test" ;;
                esac
                ;;
            *) printf 'unplaced %s\n' "$file" ;;
        esac
    done | sort -u)
    printf '%s\n' "$out" | awk 'NF && $1 != "run"'
    # The run rows go through the integration-target map, which names
    # the grouped binary a tests/ file links into, in any crate that
    # declares autotests = false (boss-testing, boss-jobs; 0ce148fc).
    runs=$(printf '%s\n' "$out" | sed -n 's/^run //p')
    [ -n "$runs" ] || return 0
    runs=$(printf '%s\n' "$runs" | python3 infra/gate-runner/test-targets.py) || return 1
    printf '%s\n' "$runs" | sed 's/^/run /'
}

# The CLI model settings travel together, even when only one file moves
# (backlog a0d18d46). Use the canonical pricing, placement and session
# checks. A missing reader, one that needs the database, or a read the
# map cannot place keeps the full gate.
agent_cli_model_readers() {
    local paths rows required
    local -a config_files=()
    paths=$(python3 infra/gate-runner/agent-cli-model-change.py "$AUTO_TRUNK") || return 1
    mapfile -t config_files <<< "$paths"
    rows=$(reader_tests "${config_files[@]}") || return 1
    if grep -qv '^run ' <<< "$rows"; then return 1; fi
    for required in the_cli_agents_are_registrable_and_priced dev_session_sh the_cli_sessions_reach_their_doors; do
        if ! grep -Eq "^run [^ ]+ [^ ]+ ${required}$" <<< "$rows"; then
            echo "gate: cannot place required CLI config reader $required" >&2
            return 1
        fi
    done
    printf '%s\n' "$rows" | cut -d' ' -f2-
}

# Which line ranges of Rust OPEN a test database, read as code: stdin is
# `<key> <file> <first> <last>` (<last> 0 = end of file), and each key
# with a range that does is printed once. A file is read from its first
# line, so a string or block comment open at a range's start is known.
#
# Code is what is left of a line once its comments and its string, raw
# string, byte string and char literals are dropped — the same TOKENS
# the declared-pin guard reads (the_preflight_runs_the_tree_wide_pins.rs,
# `names_the_database`): a doc comment, an assert message or a fixture
# that spells the word opens nothing. Opening one is, as this tree does
# it, the `TestDb` type (TestDb::new, a helper taking &TestDb, its
# import), a path into or a call of `test_db` (boss_testing::test_db::),
# or an `sqlx::test` attribute, which provisions a database per test
# (none in this tree today; the next one opens a database all the same).
# A helper defined elsewhere that opens one is not followed — the same
# boundary that guard holds.
#
# `code` is shared with `rust_module_files` below, as an awk prelude run
# with `-v q="'"`: what one reads as a string the other must too, or a
# `"mod x;"` in a fixture would be a module to one and a word to the
# other. It carries its lexer state in `st`, reset per file by its caller.
RUST_CODE_AWK='
        function code(s,   out, i, n, c, two, rest, h) {
            if (st == 0 && index(s, "\"") == 0 && index(s, q) == 0 && index(s, "/") == 0) return s
            if (st == 1 || st == 2) { if (index(s, "\"") == 0) return "" }
            out = ""
            n = length(s)
            i = 1
            while (i <= n) {
                c = substr(s, i, 1)
                if (st == 1) {
                    if (c == "\\") { i += 2; continue }
                    if (c == "\"") st = 0
                    i++
                    continue
                }
                if (st == 2) {
                    if (c == "\"" && substr(s, i + 1, hashes) == closer) { st = 0; i += 1 + hashes; continue }
                    i++
                    continue
                }
                two = substr(s, i, 2)
                if (st == 3) {
                    if (two == "*/") { depth--; if (depth == 0) st = 0; i += 2; continue }
                    if (two == "/*") { depth++; i += 2; continue }
                    i++
                    continue
                }
                if (two == "//") break
                if (two == "/*") { st = 3; depth = 1; i += 2; continue }
                if (c == "\"") { st = 1; out = out " "; i++; continue }
                rest = substr(s, i)
                if ((c == "r" || c == "b") && (i == 1 || substr(s, i - 1, 1) !~ /[A-Za-z0-9_]/) && match(rest, /^b?r#*"/)) {
                    hashes = RLENGTH - 2 - (c == "b")
                    closer = ""
                    for (h = 0; h < hashes; h++) closer = closer "#"
                    st = 2
                    out = out " "
                    i += RLENGTH
                    continue
                }
                if (c == q && match(rest, charlit)) { out = out " "; i += RLENGTH; continue }
                out = out c
                i++
            }
            return out
        }
        BEGIN { charlit = "^" q "(\\\\u[{][0-9A-Fa-f]+[}]|\\\\.|[^" q "\\\\])" q }
'
rust_ranges_name_a_test_database() {
    awk -v q="'" "$RUST_CODE_AWK"'
        function opens(s) {
            return s ~ /(^|[^A-Za-z0-9_])TestDb([^A-Za-z0-9_]|$)/ ||
                s ~ /(^|[^A-Za-z0-9_])test_db[[:space:]]*(::|\()/ ||
                s ~ /#[[:space:]]*\[[[:space:]]*sqlx[[:space:]]*::[[:space:]]*test/
        }
        NF == 4 { key[++nr] = $1; file[nr] = $2; first[nr] = $3; last[nr] = $4 }
        END {
            for (r = 1; r <= nr; r++) {
                f = file[r]
                if (!(f in lines)) {
                    st = 0
                    ln = 0
                    while ((getline line < f) > 0) {
                        ln++
                        if (opens(code(line))) hit[f, ln] = 1
                    }
                    close(f)
                    lines[f] = ln
                }
                hi = (last[r] == 0 || last[r] > lines[f]) ? lines[f] : last[r]
                for (ln = first[r]; ln <= hi; ln++) {
                    if (!((f, ln) in hit)) continue
                    if (!(key[r] in said)) print key[r]
                    said[key[r]] = 1
                    break
                }
            }
        }'
}

# THE MODULE TREE of each tests/ reader on stdin (one root file a line):
# every file its test binary compiles in, printed `<root> <file>`, the
# root first. Resolved as rustc resolves it, and as the declared-pin
# guard's `module_tree` does (the_preflight_runs_the_tree_wide_pins.rs):
# `mod x;` is x.rs or x/mod.rs in the declaring file's directory when
# that file owns it (a crate root, a mod.rs, a `#[path]` file) and under
# <stem>/ when it does not; inside an inline `mod y { … }` both move
# under y/; and a `#[path = "…"]` names the file outright, from the
# declaring file's directory or from the inline block's.
#
# The first form read `mod x;` as tests/x.rs or tests/x/** and nothing
# else, so a reader whose `#[path = "support/db.rs"] mod helper;` opened
# a test database was emitted `run` and `--lint` would have executed it
# on a pod where 127.0.0.1 may be production (review 21afdc6d of car
# 96257580). A module this cannot read — a declared file that is not
# there, or a `#[cfg_attr(…, path = …)]` it cannot evaluate — is printed
# `<root> !<what>`, and the reader is held for it: a module it did not
# read is one it cannot call clean, the same refusal that guard makes.
rust_module_files() {
    awk -v q="'" "$RUST_CODE_AWK"'
        function norm(p,   n, a, i, k, s, out) {
            n = split(p, a, "/")
            k = 0
            for (i = 1; i <= n; i++) {
                if (a[i] == "" || a[i] == ".") continue
                if (a[i] == ".." && k > 0 && s[k] != "..") { k--; continue }
                s[++k] = a[i]
            }
            out = ""
            for (i = 1; i <= k; i++) out = out (i > 1 ? "/" : "") s[i]
            return out
        }
        function dirof(p) { if (p !~ /\//) return "."; sub(/\/[^\/]*$/, "", p); return p }
        function stem(p) { sub(/^.*\//, "", p); sub(/\.rs$/, "", p); return p }
        # A file already walked exists, and must not be read here: one
        # still open in the loop below would be closed under it.
        function exists(p,   junk, r) { if (p in seen) return 1; r = (getline junk < p); close(p); return r >= 0 }
        # The name out of a matched `mod <name>` (the match may open on
        # the one non-word character before `mod`).
        function name_of(s) { sub(/^[^A-Za-z0-9_]?mod[[:space:]]+(r#)?/, "", s); sub(/[^A-Za-z0-9_].*$/, "", s); return s }
        NF {
            root = $1
            split("", seen)
            nq = 1; qf[1] = root; qo[1] = 1; head = 0
            while (head < nq) {
                f = qf[++head]
                owns = qo[head]
                if (f in seen) continue
                seen[f] = 1
                print root, f
                dir = dirof(f)
                kids = owns ? dir : dir "/" stem(f)
                # `bd` is brace depth; `depth` belongs to code(), for /* */.
                st = 0; bd = 0; ns = 0; pend = ""
                while ((getline line < f) > 0) {
                    c = code(line)
                    if (c ~ /#[[:space:]]*\[[[:space:]]*cfg_attr/ && c ~ /(^|[^A-Za-z0-9_])path[[:space:]]*=/) {
                        pend = "?"
                    } else if (c ~ /#[[:space:]]*\[[[:space:]]*path[[:space:]]*=/ && match(line, /path[[:space:]]*=[[:space:]]*"[^"]*"/)) {
                        pend = substr(line, RSTART, RLENGTH)
                        sub(/^[^"]*"/, "", pend)
                        sub(/"$/, "", pend)
                    }
                    inner = ""
                    for (i = 1; i <= ns; i++) inner = inner "/" sname[i]
                    if (match(c, /(^|[^A-Za-z0-9_])mod[[:space:]]+(r#)?[A-Za-z0-9_]+[[:space:]]*;/)) {
                        m = name_of(substr(c, RSTART, RLENGTH))
                        if (pend == "?") {
                            print root, "!" f ":cfg_attr-path-of-mod-" m
                        } else if (pend != "") {
                            t = norm((ns ? kids inner : dir) "/" pend)
                            if (exists(t)) { qf[++nq] = t; qo[nq] = 1 } else print root, "!" t
                        } else {
                            t = norm(kids inner "/" m ".rs")
                            t2 = norm(kids inner "/" m "/mod.rs")
                            if (exists(t)) { qf[++nq] = t; qo[nq] = 0 }
                            else if (exists(t2)) { qf[++nq] = t2; qo[nq] = 1 }
                            else print root, "!" t
                        }
                        pend = ""
                    } else if (match(c, /(^|[^A-Za-z0-9_])mod[[:space:]]+(r#)?[A-Za-z0-9_]+[[:space:]]*\{/)) {
                        sname[++ns] = name_of(substr(c, RSTART, RLENGTH))
                        slevel[ns] = bd
                        pend = ""
                    }
                    if (c ~ /[;{]/) pend = ""
                    bd += gsub(/\{/, "{", c) - gsub(/\}/, "}", c)
                    while (ns > 0 && bd <= slevel[ns]) ns--
                }
                close(f)
            }
        }'
}

# One hop out of the index (backlog 6ac90873): for each `<toml> <crate>`
# row on stdin, every `file = "…"` the TOML names is an input of that
# crate too. Keyed on the TOML key rather than on any path-shaped string,
# because a key called `file` is a reference by construction, while a
# path in a TOML's prose or pattern is not. Paths under crates/ are kept
# on purpose, unlike the index's own scan: the recovery sheet names
# boss-gateway's main.rs and boss-policy's check_mode.rs by `file =`,
# and boss-cli's recovery tests read them, so a car editing either can
# redden boss-cli — that is the read this hop exists to count. One hop
# is the whole answer today: only infra/recovery/re-entry.toml carries
# the key, and nothing it names carries it in turn.
data_file_refs() {
    local path crate ref
    while read -r path crate; do
        case "$path" in *.toml) ;; *) continue ;; esac
        [ -n "$crate" ] && [ -f "$path" ] || continue
        grep -oE "(^|[{ ,])file = (\"[^\"]*\"|'[^']*')" "$path" \
            | sed -E "s/^.*file = [\"']//; s/[\"']\$//" | sort -u \
            | while read -r ref; do
                case "$ref" in /*) continue ;; esac
                if [ -f "$ref" ]; then printf '%s %s\n' "$ref" "$crate"; fi
            done
    done
}

# Computed ONCE and read by `path_map` out of the environment: path_map
# runs inside a command substitution on every call, and the self-test
# calls it a few dozen times.
GATE_FILE_INPUTS="$(file_input_index)"
GATE_FILE_INPUTS="$({ printf '%s\n' "${GATE_FILE_INPUTS}"
                      printf '%s\n' "${GATE_FILE_INPUTS}" | data_file_refs; } \
                    | sed '/^$/d' | sort -u)"

# ---------------------------------------------------------------------
# Crates that READ THE SCHEMA: derived from the tree, never listed here
# ---------------------------------------------------------------------
# A migration is a change to every crate whose tests stand the schema
# up. On 2026-09-16 two cars each added a credentials-registry
# migration; `--auto` scoped each to the crates whose FILES changed
# (boss-dispatcher-handlers, boss-testing) and never ran boss-jobs,
# whose credentials_pg.rs pins the seeded rows. Both gated green
# (receipts 4c2f15c5, 719b6e61), the train gate ran boss-jobs on the
# assembled tree, and all six cars aboard were struck (train 767cfb14,
# gate-run 06995f6c; backlog 4711828d). Until then a migration-only car
# ran "fixture + lints only": the fixture proves the schema APPLIES,
# and nothing proved that what it seeds still agrees with the tests
# that read it.
#
# THE PREDICATE IS THE CONSTRUCTOR, not a feature flag or a file name.
# `boss_testing::TestDb::new` (and `new_without`) is the one call that
# applies infra/postgres/schema/ to a fresh database, so a crate that
# calls it anywhere in src/ or tests/ reads every migration. Measured
# on 2026-09-16 against the alternatives: "declares a `postgres`
# feature AND has tests/*_pg.rs" names 13 crates and drops
# boss-dispatcher (no feature, stands up a TestDb in rules_wait_pg.rs)
# and eleven others whose DB tests are named differently; the
# constructor names 25 — which is the whole Pg-tested workspace, and
# that is the honest answer, not a cost to optimise away. Correctness
# over speed: a migration-only gate now runs those 25 crates instead of
# none, ~2 minutes to a workspace-shaped run.
#
# Members come from `cargo metadata --no-deps` (~0.05 s, no resolution,
# no network), so a crate outside the workspace cannot be named and a
# `-p` it produces is one cargo can satisfy. The crate name is the
# manifest's directory, the same convention `path_shapes` reads off
# `crates/<tier>/<name>/`, and `scope_self_test` refuses a name that is
# not a crate. ~0.12 s in total, once per invocation, in every mode —
# `--quick` derives no scope and never reads it, but the cost is the
# same either way and a conditional would be a second code path to
# keep honest.
#
# The member walk is ONE function taking the call to look for, because a
# second registry read through a boss_testing call arrived with the same
# shape (`dispatcher_rules_dir`, below) — one walk, two questions.
GATE_CRATE_DIRS="$(cargo metadata --no-deps --format-version 1 2>/dev/null \
    | grep -o '"manifest_path":"[^"]*/Cargo.toml"' \
    | sed -e 's|^"manifest_path":"||' -e 's|/Cargo.toml"$||')"

# The workspace crates whose src/ or tests/ name the fixed string $1,
# space-separated, sorted, named once each.
crates_calling() {
    local dir
    printf '%s\n' "${GATE_CRATE_DIRS}" | while read -r dir; do
        [ -n "$dir" ] || continue
        if grep -rlqF --include='*.rs' "$1" "$dir/src" "$dir/tests" 2>/dev/null; then
            basename "$dir"
        fi
    done | sort -u | tr '\n' ' '
}

schema_readers() {
    crates_calling 'TestDb::new'
}
GATE_SCHEMA_READERS="$(schema_readers)"
GATE_SCHEMA_READERS="${GATE_SCHEMA_READERS% }"

# ---------------------------------------------------------------------
# Crates that READ THE DISPATCHER RULES: derived, the same way
# ---------------------------------------------------------------------
# A rule file is read by every crate that calls
# `boss_testing::dispatcher_rules_dir()` — the one definition of where
# the rules live (backlog 94f150f9) — and that call names no rule file,
# so the file-input index above cannot see it. The shape line for
# infra/dispatcher/rules/ listed its readers by hand, and each was added
# after a red: boss-dispatcher-handlers only once #770 had landed main
# red (backlog 757a67bd). Measured the day that landed, boss-testing was
# still outside the list — four of its tests (the judged-verb timeout,
# prune-registry-versions, read-publish-checks and tag-release) read the
# rules through the helper and are not tree-wide pins, so a car editing
# the prune or publish-checks rule ran none of them (backlog a6100e01).
# THE PREDICATE IS THE CALL, as with the schema's constructor: a crate
# that names `dispatcher_rules_dir(` in src/ or tests/ reads the rules.
# A doc comment naming it over-scopes by one crate at worst, which is
# the safe direction. boss-brewery-engine stays on the shape line: it
# reads NAMED rule files through a format string, which no scan sees.
GATE_RULES_READERS="$(crates_calling 'dispatcher_rules_dir(')"
GATE_RULES_READERS="${GATE_RULES_READERS% }"

# The paths on stdin that are authored dispatcher rules, one per line.
rules_paths() {
    grep -E '^infra/dispatcher/rules/[^/]*\.toml$' || true
}

# The rules half of the map: a changed rule file implies every reader.
rules_crates() {
    if [ -n "$(rules_paths)" ]; then printf '%s\n' "${GATE_RULES_READERS}"; fi
}

# ---------------------------------------------------------------------
# Crates that READ A REGISTRY DIRECTORY: derived, never listed
# ---------------------------------------------------------------------
# A protocol row is read by every crate that reads its DIRECTORY, and the
# file-input index above cannot see one: it keys on a literal naming an
# existing FILE, while the registries under infra/platform/ are read as
# directories — through a helper that resolves one
# (`boss_jobs::registry::platform_bundle_path()` is
# `concat!(env!("CARGO_MANIFEST_DIR"), "/../../../infra/platform/workflows")`,
# a literal the index drops as absolute), through a wrapper over that
# helper (`seedable_platform_workflows()`), or through a `.join` of the
# directory. So `infra/platform/<registry>/*.toml` mapped to boss-jobs
# alone, on the shape line. On 2026-11-08 train 22:32 changed the
# backlog-item row's build executor, gated green on 'boss-jobs
# boss-testing', and main's full gate went red for ~1.6 h on
# boss-dispatcher's `dispatcher::model_class_tests`, which reads that row
# through `platform_bundle_path()` (gate-run acd9b76e; backlog 736f1bab,
# David's decision 2026-11-09: widen the scope to every crate that reads
# a changed registry row).
#
# THE PREDICATE IS THE READ, in three shapes, each one scan:
#
#   A LITERAL THAT RESOLVES TO A REGISTRY DIRECTORY (or a format template
#   whose fixed prefix does: `"infra/platform/workflows/{kind}.toml"`),
#   repo-relative, `../`-escaping, or `"/../"` inside a `concat!`, in any
#   crate's src/, tests/ or build.rs. Comment lines do not count; a
#   string literal in code that names the directory over-scopes by one
#   crate at worst — a scratch `root.join("infra/platform/workflows")`
#   fixture is the case — which is the safe direction.
#
#   A HELPER THAT RESOLVES ONE: a `pub fn` in src/ whose body carries the
#   escaping literal. Every crate that calls it reads the directory.
#
#   ONE WRAPPER OVER A HELPER: a `pub fn` in src/ that calls a helper,
#   admitted only when its name is defined ONCE in the workspace. The
#   uniqueness is not tidiness: measured on 7381cde96, a hop without it
#   admitted `serve` (boss-jobs' boot reads the pools) and, a hop later,
#   every function in the workspace, because a common name's callers are
#   everyone's. One hop is the whole chain today
#   (`seedable_platform_workflows`, `feedback_branch_for_disposition`); a
#   deeper one is a new reader for this comment to name.
#
# A changed path implies the readers of every registry directory above
# it. Prose beside the rows (`*.md`) implies none: every reader of a
# registry directory parses its rows, and the README case in
# `scope_self_test` keeps it so.
#
# Cost, measured on the dev pod at 7381cde96: two awk passes over the
# workspace's .rs files, under half a second, once per invocation.
#
# THREE REGISTRY TREES, NOT ONE (backlog a0d18d46). The scan keyed on
# infra/platform alone, and the ops verbs are read the same way — by
# DIRECTORY: boss-jobs' build.rs lists `../../../infra/ops/verbs` and
# `include_str!`s every verb into `VERB_FILES`, and ops-runner tests
# build `format!("infra/ops/verbs/{verb}.json")`. Neither names a FILE,
# so the file-input index could not see them, and on 0291b4122 a car
# editing a verb no test names (agent-image-status.json) derived no
# crate at all and gated lints-only past the compiler that reads it.
# The dispatcher rules are the third tree: their helper's callers are
# counted by `rules_crates` below, and the scan adds the literal reads
# (boss-brewery-engine's `"infra/dispatcher/rules/{}.toml"` template)
# that no helper carries. Space-separated; a tree is a directory.
REGISTRY_TREES='infra/platform infra/ops/verbs infra/dispatcher/rules'
REGISTRY_SCAN='
    function resolve(base, rel) {
        if (rel !~ /^\.\.\//) return rel
        while (sub(/^\.\.\//, "", rel)) {
            if (base ~ /\//) sub(/\/[^\/]*$/, "", base); else base = ""
        }
        return (base == "" ? rel : base "/" rel)
    }
    function in_registry(r,    i) {
        for (i = 1; i <= ntrees; i++)
            if (r == tl[i] || index(r, tl[i] "/") == 1) return 1
        return 0
    }
    BEGIN {
        ntrees = split(trees, tl, " ")
        nh = split(helpers, hl, " ")
        for (i = 1; i + 1 <= nh; i += 2) hdir[hl[i]] = hdir[hl[i]] " " hl[i + 1]
    }
    FNR == 1 {
        crate = ""; curfn = ""; curpub = 0; global_target = 0
        n = split(FILENAME, p, "/")
        if (n >= 4 && p[1] == "crates") {
            crate = p[3]; root = p[1] "/" p[2] "/" p[3]
            dir = FILENAME; sub(/\/[^\/]*$/, "", dir)
            intests = (index(FILENAME, root "/tests/") == 1)
        }
    }
    crate == "" { next }
    # A declared tree-wide pin runs whole on every scoped gate already;
    # its reads select nothing (the index above, 271a2f6e).
    $0 ~ global_marker && intests && n == 5 { global_target = 1 }
    global_target { next }
    /^[[:space:]]*\/\// { next }
    match($0, /fn [A-Za-z_0-9]+[<(]/) {
        curfn = substr($0, RSTART + 3, RLENGTH - 4)
        curpub = (!intests && $0 ~ /pub(\([a-z]+\))? (const )?(async )?(unsafe )?fn /)
    }
    pass == 1 {
        rest = $0
        while (match(rest, /"[^"]*"/)) {
            spec = substr(rest, RSTART + 1, RLENGTH - 2)
            rest = substr(rest, RSTART + RLENGTH)
            if (spec ~ /[[:space:]]/) continue
            if (spec ~ /^\/\.\.\//) spec = substr(spec, 2)
            else if (spec ~ /^\//) continue
            esc = (spec ~ /^\.\.\//)
            sub(/\{.*$/, "", spec)
            sub(/\/+$/, "", spec)
            if (spec !~ /\//) continue
            for (b = 0; b < 2; b++) {
                r = resolve(b ? root : dir, spec)
                if (!in_registry(r)) continue
                print "R " r " " crate " " FILENAME ":" FNR
                if (esc && curpub) print "H " curfn " " r
            }
        }
    }
    pass == 2 {
        for (h in hdir) {
            if (index($0, h "(") == 0 || $0 ~ ("fn " h "[<(]")) continue
            m = split(hdir[h], ds, " ")
            for (j = 1; j <= m; j++) {
                print "R " ds[j] " " crate " " FILENAME ":" FNR
                if (curpub && curfn != h) print "W " curfn " " ds[j]
            }
        }
    }
'

# One scan: pass 1 finds literals and helpers, pass 2 the callers of the
# helpers named in $2 ("name dir name dir …"). Sorted, so the answer
# does not depend on the order find walks the tree.
#
# Only the files that carry one of the fixed strings in $3… are read: a
# line the scan can count holds the tree's name or a helper's call, so
# the grep is a filter, not a second predicate — and it is what keeps
# the three passes at a fraction of a second rather than three.
registry_scan() {
    local pass="$1" helpers="$2" needle
    local -a needles=()
    shift 2
    for needle in "$@"; do needles+=(-e "$needle"); done
    grep -rlZF --include='*.rs' "${needles[@]}" crates 2>/dev/null \
        | xargs -0 awk -v pass="$pass" -v helpers="$helpers" \
            -v trees="${REGISTRY_TREES}" -v global_marker="$TREE_WIDE_FILE_PATTERN" \
            "${REGISTRY_SCAN}" /dev/null | sort -u
}

# `H <name> <dir>` rows on stdin as the `name dir name dir …` pairs the
# scan's `helpers` takes, and as the `name(` needles its filter takes.
registry_pairs() { awk '{ printf "%s %s ", $2, $3 }'; }
registry_needles() { awk '{ print $2 "(" }' | sort -u; }

# The names on stdin that are defined exactly once in the workspace.
registry_defined_once() {
    local names
    names="$(sort -u | sed '/^$/d' | paste -sd '|' -)"
    [ -n "$names" ] || return 0
    grep -rhoE --include='*.rs' "fn (${names})[<(]" crates 2>/dev/null \
        | sed -E 's/^fn //; s/[<(]$//' | sort | uniq -c | awk '$1 == 1 { print $2 }'
}

# Rows `<tag> <a> <b>` on stdin whose `<b>` names an existing directory.
registry_dirs_only() {
    local tag a b
    while read -r tag a b; do
        if [ -n "$b" ] && [ -d "$b" ]; then printf '%s %s %s\n' "$tag" "$a" "$b"; fi
    done
}

# `H <helper> <dir>` rows: the helpers, then the one admitted wrapper hop.
# `R <dir> <crate>` rows: every reader. Printed together, sorted.
registry_index() {
    local first helpers second once wrappers
    local -a needles=()
    local -a trees=()
    read -r -a trees <<< "${REGISTRY_TREES}"
    first="$(registry_scan 1 '' "${trees[@]}")"
    helpers="$(printf '%s\n' "$first" | awk '$1 == "H"' | registry_dirs_only | sort -u)"
    if [ -n "$helpers" ]; then
        mapfile -t needles < <(printf '%s\n' "$helpers" | registry_needles)
        second="$(registry_scan 2 "$(printf '%s\n' "$helpers" | registry_pairs)" "${needles[@]}")"
        once=" $(printf '%s\n' "$second" | awk '$1 == "W" { print $2 }' | registry_defined_once | tr '\n' ' ')"
        wrappers="$(printf '%s\n' "$second" | awk -v once="$once" '
            $1 == "W" && index(once, " " $2 " ") { print "H", $2, $3 }' | sort -u)"
    fi
    {
        printf '%s\n' "$helpers" "${wrappers:-}"
        printf '%s\n' "$first" "${second:-}" | awk '$1 == "R" { print $3, $4, $2 }' \
            | registry_dirs_only | awk '{ print "R", $3, $1, $2 }'
        if [ -n "${wrappers:-}" ]; then
            mapfile -t needles < <(printf '%s\n' "$wrappers" | registry_needles)
            registry_scan 2 "$(printf '%s\n' "$wrappers" | registry_pairs)" "${needles[@]}" \
                | awk '$1 == "R" { print "R", $2, $3, $4 }'
        fi
    } | sed '/^$/d' | sort -u
}
GATE_REGISTRY_INDEX="$(registry_index)"
# `<dir> <crate>`, the half `path_map` reads.
GATE_REGISTRY_READERS="$(printf '%s\n' "${GATE_REGISTRY_INDEX}" | awk '$1 == "R" { print $2, $3 }' | sort -u)"

# The readers of every registry directory above each path on stdin.
registry_crates() {
    awk -v idx="${GATE_REGISTRY_READERS}" -v trees="${REGISTRY_TREES}" '
        BEGIN {
            n = split(idx, rows, "\n")
            for (i = 1; i <= n; i++) {
                split(rows[i], f, " ")
                if (f[1] != "") readers[f[1]] = readers[f[1]] " " f[2]
            }
            ntrees = split(trees, tl, " ")
        }
        $0 ~ /\.md$/ { next }
        {
            top = ""
            for (i = 1; i <= ntrees; i++) if (index($0, tl[i] "/") == 1) top = tl[i]
            if (top == "") next
            d = $0
            while (sub(/\/[^\/]*$/, "", d)) {
                if (d in readers) print readers[d]
                if (d == top) break
            }
        }
    '
}

# The paths on stdin that are NOT registry data, one per line: anything
# outside the registry trees, and anything inside them that is not a row
# (`*.toml`) or a verb (`*.json`) — a README, a script. Empty means every
# path is data, which is the one question the data lane asks (backlog
# a0d18d46). A path it cannot place is NOT data, so ambiguity keeps the
# compile checks rather than skipping them.
not_registry_data() {
    awk -v trees="${REGISTRY_TREES}" '
        BEGIN { ntrees = split(trees, tl, " ") }
        $0 == "" { next }
        {
            data = 0
            if ($0 ~ /\.(toml|json)$/)
                for (i = 1; i <= ntrees; i++) if (index($0, tl[i] "/") == 1) data = 1
            if (!data) print
        }
    '
}

# The crates that read registry directory $1, space-separated, sorted —
# the question `scope_self_test` asks of the derivation by name.
registry_readers_of() {
    printf '%s\n' "${GATE_REGISTRY_READERS}" | awk -v d="$1" '$1 == d { print $2 }' \
        | sort -u | paste -sd ' ' -
}

# The paths on stdin that are migrations, one per line. Empty when the
# change touches none.
schema_paths() {
    grep -E '^infra/postgres/schema/' || true
}

# The schema half of the map: a change under infra/postgres/schema/
# implies every reader. Reads the readers out of the environment for
# the same reason `input_crates` does.
schema_crates() {
    if [ -n "$(schema_paths)" ]; then printf '%s\n' "${GATE_SCHEMA_READERS}"; fi
}

# Did this change move the schema at all — the question the receipt,
# the `-p` refusal and `--auto` each ask. Defined HERE, above every
# caller: bash defines a function when execution reaches it, and until
# 2026-09-23 it sat below the `-p` refusal that calls it, so that path
# printed `schema_touched: command not found` and dropped the line
# saying the schema widened the scope (backlog d8637703; pinned by
# gate_sh.rs `every_gate_function_is_defined_above_its_first_top_level_caller`).
schema_touched() {
    if [ -n "$(changed_paths | schema_paths)" ]; then echo yes; else echo no; fi
}

# The derived half of the map: which crates read the paths on stdin.
input_crates() {
    awk -v idx="${GATE_FILE_INPUTS}" '
        BEGIN {
            n = split(idx, rows, "\n")
            for (i = 1; i <= n; i++) {
                split(rows[i], f, " ")
                if (f[1] != "") map[f[1]] = map[f[1]] " " f[2]
            }
        }
        $0 != "" && ($0 in map) { print map[$0] }
    '
}

path_map() {
    # Stdin is read ONCE and handed to all five parts: the hand-written
    # shapes below, the file-input derivation above that reads the
    # tree, the schema readers, the dispatcher-rule readers and the
    # registry-directory readers.
    local paths
    paths="$(cat)"
    { printf '%s\n' "$paths" | path_shapes
      printf '%s\n' "$paths" | input_crates
      printf '%s\n' "$paths" | schema_crates
      printf '%s\n' "$paths" | rules_crates
      printf '%s\n' "$paths" | registry_crates
    } | tr ' ' '\n' | sed '/^$/d' | sort -u | live_crates | tr '\n' ' '
}

# A DELETED CRATE IS NOT A SCOPE. The first shape in `path_shapes` reads
# the crate name off `crates/<tier>/<name>/…`, and a car that retires a
# crate changes every file under it — so until 2026-09-23 the map named
# the crate the car had just removed, and `--lint` ran `cargo clippy -p
# boss-cybernetics`, which cargo refuses ("did not match any packages")
# before checking anything (backlog 467175e7, car A). `--auto` would
# have handed the gate the same impossible `-p`. The files are gone, so
# there is nothing of that crate left to compile; what the retirement
# can break lives in the crates that still exist, and those are named by
# their own paths. `[ -f ]` is a builtin, so the filter costs no process.
live_crates() {
    local name manifest
    while read -r name; do
        for manifest in crates/*/"$name"/Cargo.toml; do
            if [ -f "$manifest" ]; then printf '%s\n' "$name"; break; fi
        done
    done
}

path_shapes() {
    # An expression REWRITES the pattern space, so the one that matches
    # first wins and the later ones never see the original path. That is
    # why the two specific bundle files sit above the catch-all below
    # them. A rule may name more than one crate, space-separated; the
    # split happens before the dedupe so a crate implied twice is still
    # named once.
    sed -n -e 's|^crates/[^/]*/\([^/]*\)/.*|\1|p' \
           -e 's|^infra/gate\.sh$|boss-testing|p' \
           -e 's|^infra/lint/.*|boss-cli boss-testing|p' \
           -e 's|^\.forgejo/workflows/ci\.yml$|boss-testing|p' \
           -e 's|^infra/dispatcher/rules/[^/]*\.toml$|boss-brewery-engine|p' \
           -e 's|^infra/platform/[^/]*/[^/]*\.toml$|boss-jobs|p' \
           -e 's|^examples/\([^/]*\)/seeds/workflows\.toml$|boss-jobs boss-\1-engine|p' \
           -e 's|^examples/\([^/]*\)/seeds/tenant\.toml$|boss-sim boss-\1-engine|p' \
           -e 's|^examples/\([^/]*\)/seeds/policy_rules\.toml$|boss-policy-client boss-\1-engine|p' \
           -e 's|^examples/\([^/]*\)/seeds/.*|boss-\1-engine|p'
}

# ---------------------------------------------------------------------
# Tree-wide pins: run on EVERY scoped gate, whatever the scope
# ---------------------------------------------------------------------
# Everything above maps a changed FILE to the crates that read it. A pin
# that scans a whole TREE — `the_public_mirror_url_lives_once` walks
# infra/ and apps/web/src/, the lives-once and one-door pins walk
# crates/ — reads paths no file-level map can attribute to it, because
# no literal names them. On 2026-09-23 car 622c6944 changed one Svelte
# page, `--auto` derived web + dispatcher, and the page's hard-coded
# mirror URL was first seen by the TRAIN's gate, which ran the whole
# workspace and struck ~16 cars (train 11bda216; backlog c87ad472).
#
# Running boss-testing's whole suite on every car would close it at
# 6-10 minutes a car (measured off the gate receipts of 2026-09-26). The
# pins themselves are read-only scans that take seconds, so each one
# DECLARES itself — a `//! tree-wide pin` line in its own header, the
# one place a reader of the pin sees it — and every scoped gate runs
# the declared set. Derived from the files, never listed here (§9a). A
# pin whose crate is already in the scope rides that crate's own test
# run and is not named twice.
#
# IN ANY CRATE, AND ONE TEST AT A TIME UNDER src/ (backlog cb2157f9).
# The declaration first covered whole `tests/*.rs` files, and the pin
# that most needed it is neither: boss-gateway's
# `every_api_path_the_web_fetches_is_routed` reads apps/web/src — the
# one tree a web-only car changes — and is a unit test in the BINARY,
# beside the private route table it probes. So map car R3 added a fetch
# of /api/yard/routes, derived no crate, never ran it, and the read
# 404'd at the human door after train #718: the fifth time. A single
# test under `src/` now declares itself with a `// tree-wide pin` line
# above it, and runs as a filter on the test binary that owns it — the
# crate's bin when `src/main.rs` holds it or declares its module, else
# its lib. A filter can match nothing (a rename, a module moved), so
# `run_tree_wide_pins` refuses a named test that did not report `ok`.
# `a_tree_walk_declares_itself_tree_wide.rs` refuses a test that walks a
# top-level tree and says neither this nor why not (backlog bc978312).
#
# THE MARKER IS THE WHOLE LINE, OR THE MARKER AND AN EM DASH (backlog
# 18e58c96): `//! tree-wide pin` / `// tree-wide pin`, alone or followed
# by ` — <why>`. Any following word used to do, so a wrapped prose
# comment in boss-cli's judged_red.rs that began "// tree-wide pin no
# car changed" declared a pure string test a gate pin by accident.
#
# Prints `<crate> <selector> <name>` per line: `test:<file>` for a whole
# tests/ file (the name is the file), `lib` or `bin:<name>` for one test.
#
# BOTH MARKERS ARE SPELLED ONCE, AS VARIABLES (backlog 1c03eeb0). The
# guard that holds every declared pin free of a test database
# (the_preflight_runs_the_tree_wide_pins.rs) reads TREE_WIDE_FILE_PATTERN
# and this one out of this file, so it finds the pins by the pattern
# that runs them and cannot drift to a second spelling (CLAUDE.md §9a).
TREE_WIDE_TEST_PATTERN='^[[:space:]]*// tree-wide pin( —|$)'
tree_wide_pins() {
    local records mapped
    records=$(
    {
        grep -lE "$TREE_WIDE_FILE_PATTERN" crates/*/*/tests/*.rs 2>/dev/null \
            | sed -n 's|^crates/[^/]*/\([^/]*\)/tests/\([^/]*\)\.rs$|\1 test:\2 \2|p'
        src_pin_records "$TREE_WIDE_TEST_PATTERN" crates/*/*/src
    }
    )
    mapped=$(printf '%s\n' "$records" |
        python3 infra/gate-runner/test-targets.py
    ) || return 1
    printf '%s\n' "$mapped" | sort
}

# `<crate>/<file>` for each tests/ file whose header says `--lint` runs
# it. It is a tree-wide pin first: `--lint` takes only the ones
# `tree_wide_pins` also names, so a pre-flight pin the gate does not run
# cannot exist (the_preflight_runs_the_tree_wide_pins.rs refuses the
# marker without the other). A pin earns the line by having gone red in
# builders' pre-flights, and says how often beside it.
PREFLIGHT_PIN_FILE_PATTERN='^//! pre-flight pin( —|$)'
preflight_pin_files() {
    grep -lE "$PREFLIGHT_PIN_FILE_PATTERN" crates/*/*/tests/*.rs 2>/dev/null \
        | sed -n 's|^crates/[^/]*/\([^/]*\)/tests/\([^/]*\)\.rs$|\1/\2|p'
}

# `<crate> <selector> <name>` for the test under each line matching
# <marker> in the .rs files below the given `crates/<tier>/<crate>/src`
# directories: the first `fn <name>` on a non-comment line below it, in
# the test binary that owns it. ONE scan for both src/ markers, so a
# crate pin is found exactly as a tree-wide pin is.
src_pin_records() { # <marker ERE> <src dir>...
    local marker="$1" f crate dir rel sel
    shift
    [ "$#" -gt 0 ] || return 0
    grep -rlE --include='*.rs' "$marker" "$@" 2>/dev/null \
        | while read -r f; do
            crate=$(printf '%s\n' "$f" | cut -d/ -f3)
            dir=$(printf '%s\n' "$f" | cut -d/ -f1-3)
            rel=${f#"$dir"/src/}
            sel=$(tree_wide_target "$dir" "$rel")
            awk -v pre="${crate} ${sel} " -v marker="$marker" '
                $0 ~ marker { want = 1; next }
                want && $0 !~ /^[[:space:]]*\/\// && match($0, /fn [A-Za-z0-9_]+/) {
                    print pre substr($0, RSTART + 3, RLENGTH - 3)
                    want = 0
                }
            ' "$f"
        done
}

# ---------------------------------------------------------------------
# Crate pins: the in-crate pins `--lint` runs for the crates it implies
# ---------------------------------------------------------------------
# Measured on gate 1a44704a (item ada4d019, 2026-10-18; backlog
# e2d091f7): a car added a 22nd machine filing site in
# boss-dispatcher-handlers, `--lint` passed, and the gate went red on
# `lane_pin::every_backlog_item_this_crate_files_stamps_an_input_lane`,
# which counts its OWN crate's filing sites — so it is no tree-wide pin,
# the gate's scoped `cargo test -p` runs it, and `--lint` ran none of a
# crate's tests at all. The repair cost a second gate while the bays
# were full.
#
# A DECLARED MARKER, NOT A NAME PATTERN. Measured on origin/main that
# day, two unit-test modules were named `*_pin`: `lane_pin`, the source
# count, and boss-cli's `dock_pin`, an equality of two predicates whose
# tests open a TestDb — so a `*_pin` filter would have run a database test
# where 127.0.0.1 may be production, and `every_*` names hundreds of
# tests of every kind. A test that reads only its own crate's source
# says so with a `// crate pin` line above it (or ` — <why>`), the
# sibling of `// tree-wide pin`, found by the same scan, run by the same
# runner, and held free of a test database by the same guard
# (the_preflight_runs_the_tree_wide_pins.rs). The gate needs no second
# copy: its `cargo test -p` already runs every test of the crate.
#
# AND A WHOLE tests/ FILE, by a `//! crate pin` line in its header
# (backlog 136d6b5b), the sibling of `//! tree-wide pin`: a test that
# walks only its own crate's tests/ — boss-testing's
# a_test_that_signals_a_child_starts_it_with_default_signals reds every
# car that adds a `kill -TERM` without the helper (gate c879eef5) — reads
# no single file the map could attribute, and src/ was the only place
# this scan looked. It runs through the integration-target map, so a
# file grouped into a crate's group binary runs as that binary filtered
# to its module (`run_declared_pins`).
CRATE_PIN_TEST_PATTERN='^[[:space:]]*// crate pin( —|$)'
CRATE_PIN_FILE_PATTERN='^//! crate pin( —|$)'
crate_pins() { # <crate>...
    local name d files records
    local -a dirs=()
    for name in "$@"; do
        for d in crates/*/"$name"/src; do
            [ -d "$d" ] && dirs+=("$d")
        done
    done
    files=$(for name in "$@"; do
        grep -lE "$CRATE_PIN_FILE_PATTERN" crates/*/"$name"/tests/*.rs 2>/dev/null
    done | sed -n 's|^crates/[^/]*/\([^/]*\)/tests/\([^/]*\)\.rs$|\1 test:\2 \2|p')
    if [ -n "$files" ]; then
        files=$(printf '%s\n' "$files" | python3 infra/gate-runner/test-targets.py) || return 1
    fi
    records=$(
        [ -z "$files" ] || printf '%s\n' "$files"
        [ "${#dirs[@]}" -eq 0 ] || src_pin_records "$CRATE_PIN_TEST_PATTERN" "${dirs[@]}"
    )
    [ -z "$records" ] || printf '%s\n' "$records" | sort
}

# Which test binary holds a test in `<crate dir>/src/<rel>`: the binary
# when it is main.rs or a module main.rs declares, else the library.
tree_wide_target() { # <crate dir> <path under src/>
    local dir="$1" rel="$2" top
    top=${rel%%/*}
    top=${top%.rs}
    if [ "$rel" = "main.rs" ] || { [ -f "$dir/src/main.rs" ] \
        && grep -qE "^[[:space:]]*(pub(\([a-z]+\))? )?mod ${top};" "$dir/src/main.rs"; }; then
        printf 'bin:%s\n' "$(tree_wide_bin_name "$dir")"
    else
        printf 'lib\n'
    fi
}

# The name cargo knows `<crate dir>/src/main.rs` by, read from the
# crate's own Cargo.toml: the `[[bin]]` whose path is src/main.rs, else
# the package name. NOT the directory name — boss-cli's binary is
# `boss`, so `--bin boss-cli` was "no bin target named `boss-cli`" and
# gate-run 3faa181f went red with no test failing (backlog 43587b6f).
tree_wide_bin_name() { # <crate dir>
    local dir="$1" name=""
    [ -f "$dir/Cargo.toml" ] && name=$(awk '
        function q(s) { return match(s, /"[^"]*"/) ? substr(s, RSTART + 1, RLENGTH - 2) : "" }
        function flush() { if (inbin && path == "src/main.rs" && bin != "") found = bin; bin = ""; path = "" }
        /^[[:space:]]*\[/ { flush(); inbin = ($0 ~ /^\[\[bin\]\]/); inpkg = ($0 ~ /^\[package\]/); next }
        inbin && /^name[[:space:]]*=/ { bin = q($0) }
        inbin && /^path[[:space:]]*=/ { path = q($0) }
        inpkg && /^name[[:space:]]*=/ && pkg == "" { pkg = q($0) }
        END { flush(); print (found != "" ? found : pkg) }
    ' "$dir/Cargo.toml")
    printf '%s\n' "${name:-${dir##*/}}"
}

# The names on the command line that `<log>` does not show passing — a
# libtest `test <path>::<name> ... ok` line. Empty when every one did.
# A name ending `::` is a module filter on a grouped binary (see
# `run_declared_pins`): it counts once any test under it passed.
# A qualified test name is exact: a passing sibling covers none of it.
tree_wide_unreported() { # <log> <name>...
    local log="$1" name
    shift
    for name in "$@"; do
        case "$name" in
            *::) grep -qE "^test ${name}.* \.\.\. ok$" "$log" || printf '%s\n' "$name" ;;
            *::*) grep -qFx "test ${name} ... ok" "$log" || printf '%s\n' "$name" ;;
            *) grep -qE "^test (.*::)?${name} \.\.\. ok$" "$log" || printf '%s\n' "$name" ;;
        esac
    done
}

# Run declared pins: build every pin package and target in ONE `cargo
# test --no-run` (`build_declared_pins`), then run their binaries several
# at a time out of that build. Unit-test binaries take their named pins
# as filters. Every run's output is captured and printed whole, in order,
# once all have ended — a filtered run has to be READ to know it ran
# anything.
#
# ONE BUILD, ONE FEATURE RESOLUTION (backlog e06ae1eb). Cargo unifies
# features over the packages ONE command names, so a `cargo test -p
# <crate> --all-features` per pin package resolved the shared core crates
# differently for each and rebuilt them under each: measured 2026-11-27
# over 11 retained gate logs, a scoped car gate's pins took 5-10 min
# against about 1 on a train, whose scope had already built them, and
# gate e60e7563 compiled boss-core 4 times in 13 commands. So the build
# names every pin package with `-p` and the union of their selectors,
# with every feature each declares (`--all-features`, as before), and
# each binary then starts from cargo's own JSON listing of that build
# through `infra/cargo-test-wide.sh exec`, exactly as the gate's test
# runner starts every test binary (package root, cargo's runtime
# environment). Running one with `cargo test -p` again would resolve for
# that one package and build again. Cargo applies `--lib`, `--bin` and
# `--test` to every package it names, so a named package's own lib tests
# compile with the rest when another package has a lib pin; the listing
# names them and nothing runs them. The features a pin sees are its
# package's own, as before, plus whatever its co-built packages enable in
# shared dependencies — a subset of what the full and train gates build
# the whole workspace with, where every pin already runs.
#
# AND ONE BUILD FOR A WHOLE PRE-FLIGHT (backlog 0ce148fc). The crate pins
# and the reader tests kept a build per package until 2026-12-12, for the
# `--list` each module filter reads first, so `--lint` still paid what
# the paragraph above measured. Over a car that changes this script, in a
# build worker and from cargo's own artifact list: after the tree-wide
# pins' build of 499 units, the crate pins' package built 96 more and the
# reader packages 41, 29 and 8. Ten of those 174 were new test targets;
# the other 164 were units the first build had already made, under other
# features (boss-jobs without `postgres`, sqlx without `rust_decimal`).
# And every further `cargo test -p boss-cli` compiled that binary again
# (77 s), because its build script runs on each cargo invocation. So
# `--lint` derives all three sets first, builds them once as `pin build`,
# and hands the listing to each run as PIN_LISTING; a module filter's
# inventory is asked of the built binary. The gate's own `tree-wide pins`
# has no other set to share with and builds its own.
#
# A SHARED BUILD THAT FAILS IS NOT SHARED. `cargo test` stops building at
# the first target that does not compile — `--no-fail-fast` keeps the
# RUNS going, not the build (measured 2026-12-12: one broken reader left
# another package's reader unbuilt) — so one broken reader would take the
# pins' runs with it. A red `pin build` therefore hands over no listing,
# and each set builds as it did before: the pins together, the crate pins
# and the readers a package at a time.
#
# SEVERAL AT A TIME (backlog 19347752). Run one after another, the pins
# were the slowest check a scoped gate or `--lint` paid for nothing:
# measured on the dev pod 2026-10-18, 64 pins took 276 s warm (573 s
# cold) and all but ~2 s of the warm run was the binaries' own time, a
# handful of ~30 s scans and dozens of short ones. The floor is the
# slowest single pin.
#
# THE WIDTH is CARGO_BUILD_JOBS — the gate's cgroup CPU quota
# (infra/gate-runner/run.sh), wt-cargo's bound in a linked worktree
# (wt_bound_build_jobs) — and 1, cargo's serial order, where it is
# unset. Not infra/cargo-test-wide.sh's half-capped-at-four within the
# sidecar's connection budget: that bound protects the shared Postgres,
# and no pin opens a test database
# (the_preflight_runs_the_tree_wide_pins.rs holds them to it), so CPU is
# the only thing the width spends.
#
# A RUN THAT LEFT NO STATUS FAILED. The worker writes its status last
# and by rename, as the lint roster's does; a run with no `.done` was
# killed or could not record one, and no evidence is not a pass.
#
# A run's argv is the wide runner's (`exec …`, a binary out of the one
# build); the worker's log opens with the command it ran.
# shellcheck disable=SC2016 # expanded by the worker's bash, not here
TREE_WIDE_WORKER='
dir=$1 at=$2 argv=()
while IFS= read -r -d "" a; do argv+=("$a"); done < "$dir/$at.argv"
{ echo "+ infra/cargo-test-wide.sh ${argv[*]}"; infra/cargo-test-wide.sh "${argv[@]}"; } < /dev/null > "$dir/$at.log" 2> "$dir/$at.err"
status=$?
printf "%s %s\n" "$status" "$SECONDS" > "$dir/$at.part" && mv "$dir/$at.part" "$dir/$at.done"
'
run_tree_wide_pins() {
    run_declared_pins "tree-wide pin" whole ${TREE_WIDE[@]+"${TREE_WIDE[@]}"}
}

# The tree-wide pins `--lint` runs (see `preflight_pin_files`). By module,
# not `whole`: each shares its group's binary with pins left to the gate.
run_preflight_pins() {
    run_declared_pins "pre-flight pin" module ${PREFLIGHT_PINS[@]+"${PREFLIGHT_PINS[@]}"}
}

# The crate pins `--lint` found for the crates the tree implies (see
# `crate_pins`), through the same runner and the same refusals.
run_crate_pins() {
    run_declared_pins "crate pin" module ${CRATE_PINS[@]+"${CRATE_PINS[@]}"}
}

# The tests that read a changed file (see `reader_tests`), the same way.
run_reader_tests() {
    # A rule's readers open test databases, which no pin does: they run at
    # the width the wide runner would take here, by its own calculation.
    local -x CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-1}"
    if [ "${AUTO_RULES_ONLY:-0}" -eq 1 ]; then
        CARGO_BUILD_JOBS=$(infra/cargo-test-wide.sh width) || return 1
        echo "gate: a rule's readers run $CARGO_BUILD_JOBS at a time, the width infra/cargo-test-wide.sh takes here"
    fi
    run_declared_pins "reader test" module ${READERS[@]+"${READERS[@]}"}
}

# Build <record>s' packages and targets in one cargo invocation, its JSON
# list of them added to <listing>. Every package, then the union of
# selectors: the lib, each bin, each test target, once each.
#
# PIN_BUILD_JOBS, when set, is the width the compile may take: the
# pre-flight sets what its memory holds (`wt_test_build_jobs`, backlog
# 99711220). It is read HERE so a set that builds its own after a red
# shared build is held to it too; the runs keep CARGO_BUILD_JOBS. The gate
# sets nothing.
PIN_BUILD_JOBS=""
build_declared_pins() { # <label> <listing> <crate selector name>...
    local label="$1" listing="$2" crate sel sels ambient="${CARGO_BUILD_JOBS:-}"
    shift 2
    if [ -n "${PIN_BUILD_JOBS:-}" ] && [ "$PIN_BUILD_JOBS" != "$ambient" ]; then
        local -x CARGO_BUILD_JOBS="$PIN_BUILD_JOBS"
        echo "gate: the pin build runs $PIN_BUILD_JOBS jobs wide, not ${ambient:-one per CPU}: a test binary takes up to 6.4 GiB to compile, and this container's memory holds no more of them at once"
    fi
    local -a build=()
    for crate in $(printf '%s\n' "$@" | cut -d' ' -f1 | sort -u); do build+=(-p "$crate"); done
    sels=$(printf '%s\n' "$@" | cut -d' ' -f2 | sort -u)
    case $'\n'"$sels"$'\n' in *$'\nlib\n'*) build+=(--lib) ;; esac
    for sel in $(printf '%s\n' "$sels" | grep '^bin:'); do build+=(--bin "${sel#bin:}"); done
    for sel in $(printf '%s\n' "$sels" | grep '^test:'); do build+=(--test "${sel#test:}"); done
    echo "gate: ${label}s build once, in one feature resolution: cargo test ${build[*]} --all-features --no-fail-fast --no-run"
    # Cargo's JSON on stdout is the listing each run starts from; its
    # diagnostics render to stderr, into the log.
    if ! cargo test "${build[@]}" --all-features --no-fail-fast --no-run --message-format json-render-diagnostics >> "$listing"; then
        echo "gate: ${label}s did not all build — a run below that needs a binary no build listed is named as not run" >&2
        return 1
    fi
}

# The one build of everything a mode will run: the tree-wide pins it
# names here, the crate pins and the reader tests (see ONE BUILD above).
# The pre-flight names its pre-flight pins; a model-only gate names every
# tree-wide pin, because it runs every one out of this build.
run_pin_build() { # <crate selector name>...
    build_declared_pins "declared pin and reader test" "$PIN_LISTING" \
        "$@" ${CRATE_PINS[@]+"${CRATE_PINS[@]}"} ${READERS[@]+"${READERS[@]}"}
}

# <grouping> says how a tests/ file grouped into a larger binary of its
# crate (boss-testing's or boss-jobs') runs. `whole` runs the binary:
# test-targets.py refuses a group that mixes tree-wide pins with other
# tests, so a pin group is all pins. `module` selects native test names
# rooted at `<file>::`, because a crate pin or a reader shares its
# group with tests nobody declared — some of them
# slow, any of them free to need what this host does not have.
#
# PIN_LISTING, when set, is the build these run from; unset, they build:
# a `whole` set at once, a `module` set a package at a time.
PIN_LISTING=""
run_declared_pins() { # <label> <whole|module> <crate selector name>...
    local label="$1" grouping="$2"
    shift 2
    local -a recs=("$@")
    local rc=0 crate rec c sel name target dir at=0 i width status took sum=0 t0=$SECONDS missing listing
    local -a targets names labels filters test_runs modules exact
    width=${CARGO_BUILD_JOBS:-1}
    case ${width:-empty} in empty|*[!0-9]*|0) width=1 ;; esac
    dir="$(mktemp -d)" || { echo "gate.sh: ${label}s cannot make a temp dir" >&2; return 1; }
    listing=${PIN_LISTING:-}
    if [ -z "$listing" ]; then
        listing="$dir/listing.json"
        if [ "$grouping" = whole ] && [ "${#recs[@]}" -gt 0 ]; then
            build_declared_pins "$label" "$listing" "${recs[@]}" || rc=1
        fi
    fi
    for crate in $(printf '%s\n' "${recs[@]}" | cut -d' ' -f1 | sort -u); do
        targets=()
        test_runs=()
        for rec in "${recs[@]}"; do
            read -r c sel name <<< "$rec"
            [ "$c" = "$crate" ] || continue
            case "$sel" in test:*) continue ;; esac
            case " ${targets[*]:-} " in *" $sel "*) continue ;; esac
            targets+=("$sel")
        done
        if [ "$grouping" = module ] && [ -z "${PIN_LISTING:-}" ]; then
            names=()
            for rec in "${recs[@]}"; do
                if [ "${rec%% *}" = "$crate" ]; then names+=("$rec"); fi
            done
            build_declared_pins "$label" "$listing" "${names[@]}" || rc=1
        fi
        # The unit-test binaries first: one is often the longest run
        # (boss-dispatcher-handlers' lib, ~27 s), so it starts early.
        for target in ${targets[@]+"${targets[@]}"}; do
            names=()
            for rec in "${recs[@]}"; do
                read -r c sel name <<< "$rec"
                if [ "$c" = "$crate" ] && [ "$sel" = "$target" ]; then names+=("$name"); fi
            done
            at=$((at + 1))
            printf '%s\0' exec "$listing" "$crate" "$target" "${names[@]}" > "$dir/$at.argv"
            labels[at]="${names[*]} (${crate} ${target})"
            filters[at]="${names[*]}"
        done
        for rec in "${recs[@]}"; do
            read -r c sel name <<< "$rec"
            [ "$c" = "$crate" ] || continue
            case "$sel" in test:*) ;; *) continue ;; esac
            # Several source pins can share one Cargo executable. Its
            # membership reader refuses mixed pin/non-pin groups, so
            # running it once preserves the original file-only scope.
            case " ${test_runs[*]:-} " in *" $sel "*) continue ;; esac
            test_runs+=("$sel")
            names=()
            local member owner selection member_name
            for member in "${recs[@]}"; do
                read -r owner selection member_name <<< "$member"
                if [ "$owner" = "$crate" ] && [ "$selection" = "$sel" ]; then names+=("$member_name"); fi
            done
            modules=()
            if [ "$grouping" = module ]; then
                for member_name in "${names[@]}"; do
                    # A member that IS the target is the whole binary.
                    if [ "$member_name" = "${sel#test:}" ]; then modules=(); break; fi
                    # The prefix is the MODULE, and Rust names a file's
                    # module with `-` read as `_` (test-targets.py holds
                    # each group to that rule): no-session-paths-proof.rs
                    # is `mod no_session_paths_proof`, and the stem as
                    # written selected no test (backlog 27167d0f). The
                    # target comparison above keeps the stem: a Cargo
                    # target name keeps its hyphens.
                    modules+=("${member_name//-/_}::")
                done
            fi
            if [ "${#modules[@]}" -gt 0 ]; then
                # Libtest filters are substrings: root_tree_sh:: also
                # runs gcp_root_tree_sh::. Enumerate the binary itself,
                # then pass full names with --exact (backlog 6d6f438b).
                # Every declared module must contribute tests, and every
                # selected test must later leave its own passing line.
                local inventory line test_name module found
                inventory="$dir/inventory.log"
                if ! infra/cargo-test-wide.sh exec "$listing" "$crate" "$sel" --list > "$inventory" 2>&1; then
                    cat "$inventory"
                    echo "gate: ${label} ${names[*]} (${crate} ${sel}) native test inventory failed — none ran" >&2
                    rc=1
                    continue
                fi
                cat "$inventory"
                exact=()
                missing=""
                for module in "${modules[@]}"; do
                    found=0
                    while IFS= read -r line; do
                        case "$line" in *': test') test_name=${line%: test} ;; *) continue ;; esac
                        case "$test_name" in "$module"*) exact+=("$test_name"); found=1 ;; esac
                    done < "$inventory"
                    if [ "$found" -eq 0 ]; then missing+=" ${module}"; fi
                done
                if [ -n "$missing" ]; then
                    echo "gate: ${label} ${names[*]} (${crate} ${sel}) native inventory has no tests for:${missing} — none ran" >&2
                    rc=1
                    continue
                fi
                at=$((at + 1))
                printf '%s\0' exec "$listing" "$crate" "$sel" --exact "${exact[@]}" > "$dir/$at.argv"
                filters[at]="${exact[*]}"
            else
                at=$((at + 1))
                printf '%s\0' exec "$listing" "$crate" "$sel" > "$dir/$at.argv"
                filters[at]=""
            fi
            labels[at]="${names[*]} (${crate} ${sel})"
        done
    done
    if [ "$at" -gt 0 ]; then
        # GNU and BSD xargs both take -0, -n and -P; it is never handed
        # an empty list, on which GNU would run the worker once.
        for ((i = 1; i <= at; i++)); do printf '%s\0' "$i"; done \
            | xargs -0 -n 1 -P "$width" bash -c "$TREE_WIDE_WORKER" tree-wide-worker "$dir"
    fi
    for ((i = 1; i <= at; i++)); do
        echo "gate: ${label} run ${i}/${at}: ${labels[i]}"
        # Two streams, two files: a test that writes to stderr while
        # libtest prints another's result used to land inside that line,
        # and a pin that passed read as not seen (backlog 7ccaf680).
        cat "$dir/$i.log" "$dir/$i.err" 2>/dev/null
        if [ ! -f "$dir/$i.done" ]; then
            echo "gate: ${label} ${labels[i]} failed: its run left no status — killed, or the record could not be written, and a run that did not finish is not a pass" >&2
            rc=1
            continue
        fi
        read -r status took < "$dir/$i.done"
        sum=$((sum + took))
        if [ "$status" != 0 ]; then
            echo "gate: ${label} ${labels[i]} failed (exit ${status}) — its output is above" >&2
            rc=1
        elif [ -n "${filters[i]}" ]; then
            # shellcheck disable=SC2086 # the names are words by construction
            missing=$(tree_wide_unreported "$dir/$i.log" ${filters[i]})
            if [ -n "$missing" ]; then
                echo "gate: ${label}(s) ${labels[i]} not seen passing: $(echo "$missing" | tr '\n' ' ')— each failed above or matched no test, and a filter that matches nothing tested nothing" >&2
                rc=1
            fi
        fi
    done
    rm -rf "$dir"
    echo "gate: ${label}s: ${at} run(s), ${width} at a time, in $((SECONDS - t0))s with the build; their own times sum to ${sum}s (what one at a time would cost)"
    return "$rc"
}

# The refusal above, proved on a log rather than trusted: a named pin
# the log shows passing is reported, one it does not is not.
tree_wide_self_test() {
    local tmp got
    tmp="$(mktemp)" || { echo "gate.sh: the tree-wide self-test cannot make a temp file" >&2; exit 2; }
    printf 'running 2 tests\ntest routing_tests::seen_pin ... ok\ntest failing_pin ... FAILED\n' > "$tmp"
    got=$(tree_wide_unreported "$tmp" seen_pin failing_pin absent_pin | tr '\n' ' ')
    rm -f "$tmp"
    if [ "$got" != "failing_pin absent_pin " ]; then
        echo "gate.sh tree-wide self-test FAIL: wanted [failing_pin absent_pin ] unreported, got [${got}] — a filtered pin run that matched nothing would read as green (backlog cb2157f9)" >&2
        exit 2
    fi
    # A pin in a bin crate's module runs under the binary's cargo name,
    # not its directory's: boss-cli's shape (a second [[bin]] listed
    # first, then `boss` at src/main.rs), and a crate with no [[bin]] at
    # all, which cargo names after its package (backlog 43587b6f).
    local crates
    crates="$(mktemp -d)" || { echo "gate.sh: the tree-wide self-test cannot make a temp dir" >&2; exit 2; }
    mkdir -p "$crates/boss-cli/src" "$crates/plain-dir/src"
    printf '[package]\nname = "boss-cli"\n\n[[bin]]\nname = "boss-aux"\npath = "src/bin/aux.rs"\n\n[[bin]]\nname = "boss"\npath = "src/main.rs"\n\n[dependencies]\nname = "not-a-bin"\n' > "$crates/boss-cli/Cargo.toml"
    printf 'mod train;\n' > "$crates/boss-cli/src/main.rs"
    printf '[package]\nname = "plain-pkg"\nversion = "0.1.0"\n' > "$crates/plain-dir/Cargo.toml"
    printf 'mod walk;\n' > "$crates/plain-dir/src/main.rs"
    got="$(tree_wide_target "$crates/boss-cli" train/judged_red.rs) $(tree_wide_target "$crates/plain-dir" walk.rs)"
    rm -rf "$crates"
    if [ "$got" != "bin:boss bin:plain-pkg" ]; then
        echo "gate.sh tree-wide self-test FAIL: wanted [bin:boss bin:plain-pkg], got [${got}] — a bin pin named by its directory asks cargo for a --bin that does not exist, which cargo refuses (backlog 43587b6f)" >&2
        exit 2
    fi
    # The marker is the whole line or the marker and an em dash, never a
    # sentence that happens to start with its words: a wrapped comment in
    # boss-cli's judged_red.rs began "// tree-wide pin no car changed"
    # and made a pure string test a gate pin (backlog 18e58c96).
    crates="$(mktemp -d)" || { echo "gate.sh: the tree-wide self-test cannot make a temp dir" >&2; exit 2; }
    mkdir -p "$crates/crates/core/fixture/src" "$crates/crates/core/fixture/tests"
    printf '[package]\nname = "fixture"\n' > "$crates/crates/core/fixture/Cargo.toml"
    printf '%s\n' \
        '    // tree-wide pin — it reads a tree no map attributes' '    #[test]' '    fn dashed_pin() {}' \
        '    // tree-wide pin' '    #[test]' '    fn bare_pin() {}' \
        '    // tree-wide pin no car changed, and its panic message named' '    // the two files the car had added' '    #[test]' '    fn prose_is_not_a_pin() {}' \
        > "$crates/crates/core/fixture/src/lib.rs"
    printf '//! tree-wide pin — it scans a tree\n#[test]\nfn t() {}\n' > "$crates/crates/core/fixture/tests/whole.rs"
    printf '//! tree-wide pinning is what the other file does\n#[test]\nfn t() {}\n' > "$crates/crates/core/fixture/tests/prose.rs"
    mkdir -p "$crates/infra/gate-runner"
    cp "$_gate_tree/infra/gate-runner/test-targets.py" "$crates/infra/gate-runner/test-targets.py"
    cp "$_gate_tree/infra/gate.sh" "$crates/infra/gate.sh"
    got=$(cd "$crates" && tree_wide_pins | tr '\n' ',')
    rm -rf "$crates"
    if [ "$got" != "fixture lib bare_pin,fixture lib dashed_pin,fixture test:whole whole," ]; then
        echo "gate.sh tree-wide self-test FAIL: wanted [fixture lib bare_pin,fixture lib dashed_pin,fixture test:whole whole,], got [${got}] — a prose comment that begins with the marker's words declares a pin nobody meant (backlog 18e58c96)" >&2
        exit 2
    fi
}


scope_self_test() {
    local fails=0 label want got seeds tenant bundle_dir
    _case() {
        label="$1"; want="$2"; shift 2
        got=$(printf '%s\n' "$@" | path_map); got="${got% }"
        if [ "$got" != "$want" ]; then
            echo "gate.sh scope self-test FAIL: ${label} -> [${got}], wanted [${want}]" >&2
            fails=1
        fi
    }
    # The commit this rule was written for: a docs title over a
    # boss-jobs change (a6ffcb7c). The docs file contributed a crate of
    # its own until 2026-09-10; the defect it caught was never about
    # that, it was about the boss-jobs change riding along unnamed.
    _case "the commit that earned this rule" "boss-jobs" \
        "docs/design/station-tree.md" \
        "crates/core/boss-jobs/src/registry.rs" \
        "crates/core/boss-jobs/tests/platform_bundle.rs"
    # No crate parses the design corpus any more (boss-docs and its
    # docs_corpus_presents.rs went on 2026-09-10), so a docs-only car
    # has nothing to compile — the lints still run repo-wide.
    _case "a genuinely docs-only car" "" "docs/design/factory-taxonomy-v2.md"
    # The platform bundle is DATA, but boss-jobs compiles a test that
    # parses and lints it (`the_platform_bundle_matches_the_specs_it
    # _replaced`). Without this line a protocol-only car scoped to
    # "lints + fmt only" and never ran the one test that can reject it
    # — which is how correct-the-record's second defect nearly shipped:
    # the bundle lint caught a free-text fork with no fallback, and the
    # gate would not have run that lint at all.
    # THE SIXTH RE-PIN (backlog 736f1bab): boss-jobs was only the crate
    # that OWNS the bundle. Every crate that reads the row's directory is
    # owed too — the want is the derivation's, and the named check at the
    # end holds boss-dispatcher in it.
    _case "a protocol-only car scopes the bundle's owner and every reader" \
        "$({ echo boss-jobs; registry_readers_of infra/platform/workflows; registry_readers_of infra/platform; } \
            | tr ' ' '\n' | sed '/^$/d' | sort -u | tr '\n' ' ' | sed 's/ $//')" \
        "infra/platform/workflows/ship-a-change.toml"
    # THE THIRD RE-PIN (backlog f532c345). The line above was written
    # when infra/platform/ held one registry, and the shape it pinned
    # named `workflows/`. On 2026-09-18 the bundle grew stations/ and
    # step-plugins/ (H4 cars 1 and 3), each held equal to the migrations
    # by a `*_bundle_is_the_migrations_pg.rs` pin in boss-jobs — and a
    # row in either derived NO crate (measured on main at #452:
    # stations/repair.toml -> [], step-plugins/sign-off.toml -> []), so
    # a bundle-only car gated lints + fmt and never ran the pin. The
    # three bundle cars gated boss-jobs only because each also changed
    # Rust. Same hole as the tenant bundle two cases down, same fix: the
    # shape is now `infra/platform/<registry>/*.toml` — the directory,
    # not a list of names — and this loop walks the directory so a
    # fourth registry is pinned the day it appears. A fictional row, not
    # a real one, so the answer is the shape's alone and not the
    # file-input index's.
    # Since backlog 736f1bab the row ALSO implies every crate that reads
    # its directory — derived, so the want is read from the same
    # derivation and this case pins the WIRING; the named checks near
    # the end pin the derivation itself.
    for bundle_dir in infra/platform/*/; do
        [ -d "$bundle_dir" ] || continue
        bundle_dir="${bundle_dir%/}"
        _case "a row in ${bundle_dir} implies boss-jobs and its readers" \
            "$({ echo boss-jobs; printf '%s\n' "${bundle_dir}/zz-a-scratch-row.toml" | registry_crates; } \
                | tr ' ' '\n' | sed '/^$/d' | sort -u | tr '\n' ' ' | sed 's/ $//')" \
            "${bundle_dir}/zz-a-scratch-row.toml"
    done
    # …and the bundle's prose does not: a README beside the rows is read
    # by nobody a compile can reach, so it must not cost a boss-jobs
    # build. The shape is keyed on `.toml`, and this is the case that
    # keeps it so.
    _case "a README in a platform bundle implies no crate" "" \
        "infra/platform/stations/README.md"
    _case "two files, one crate" "boss-cli" \
        "crates/orchestrators/boss-cli/src/train/conductor.rs" \
        "crates/orchestrators/boss-cli/src/gate.rs"
    # The tier segment must not be mistaken for the crate name.
    _case "tier is not the crate" "boss-people" "crates/modules/boss-people/src/http.rs"
    _case "a crate's root files count" "boss-jobs" "crates/core/boss-jobs/Cargo.toml"
    # A retired crate's files are all in the diff and none are in the
    # tree; cargo cannot build a `-p` for it (467175e7). A fictional
    # name, so the answer is the filter's alone.
    _case "a deleted crate implies no crate" "" \
        "crates/core/boss-zz-retired/src/lib.rs" "crates/core/boss-zz-retired/Cargo.toml"
    _case "a deleted crate beside a live one implies the live one" "boss-cli" \
        "crates/core/boss-zz-retired/src/lib.rs" "crates/orchestrators/boss-cli/src/doctor.rs"
    # Everything outside those two trees implies nothing to scope —
    # the lints already run repo-wide.
    # gate.sh and ci.yml are READ by boss-testing's gate_sh.rs, so a
    # change to either must compile and run that crate. Since
    # docs/design/a-probe-shape-follows-the-car.md, gate.sh is ALSO read
    # by boss-jobs/tests/a_probe_shape_follows_the_car.rs (the receipt
    # shape is one of the four facts it pins), and the file-input index
    # above derives that on its own — this line is the pinned copy of a
    # derived fact, so it moves whenever a new crate starts reading the
    # gate's files, and a red here after adding such a reader is the
    # index being right.
    _case "the gate's own files imply boss-testing" "boss-cli boss-jobs boss-testing" \
        "infra/gate.sh" ".forgejo/workflows/ci.yml" "infra/lint/no-secrets.sh"
    # The readers are DERIVED (backlog a6100e01), so the want is read
    # from the same derivation plus the one listed reader — this case
    # pins the WIRING, and the checks near the end pin the derivation.
    _case "a dispatcher rule file implies every crate that reads the rules" \
        "$(printf '%s\n' "${GATE_RULES_READERS}" boss-brewery-engine | tr ' ' '\n' | sort -u | tr '\n' ' ' | sed 's/ $//')" \
        "infra/dispatcher/rules/converge-on-merge.toml"
    # A TENANT seed bundle is the same shape as the platform bundle one
    # case up, and it was missed for the same reason: the rule was
    # written for infra/platform/workflows and the tenant's equivalent
    # never got a line beside it (backlog b59efe54). boss-jobs parses
    # the brewery's workflows.toml through the viability lint
    # (`round_trips_brewery_seed_bundle`; the used-device-shop twin
    # retired with that tenant, backlog a8991c86), and the tenant's own
    # engine parses it again in its layer-1 lint test — so a bundle-only
    # car that scoped to no crate ran neither, and a broken predicate or
    # a missing terminal would have gated GREEN on its way to the live
    # registry. boss-testing since 2026-09-17 (backlog 18d6a6c9):
    # the_step_type_registry_names_no_tenant_role.rs reads this bundle
    # to hold the four steps that once relied on the platform's
    # required_roles to their own authority_role.
    _case "a tenant seed bundle still has a crate" "boss-brewery-engine boss-jobs boss-testing" \
        "examples/brewery/seeds/workflows.toml"
    # A RETIRED tenant's bundle implies what still parses its kind of
    # file and nothing else: the engine name is still derived from the
    # directory, and `live_crates` drops it once the crate is gone — the
    # shape of the car that deleted the used-device shop's engine and
    # bundle together (backlog a8991c86, car 7), whose own case here had
    # demanded that engine. A -p for it would be one cargo refuses.
    _case "a retired tenant's bundle implies no deleted engine" "boss-jobs" \
        "examples/zz-retired/seeds/workflows.toml"
    # The rest of a bundle is its tenant engine's business: four of the
    # brewery's TOMLs are `include_str!`d into boss-brewery-engine, so
    # they are compile INPUT, and its e2e test reads the whole directory.
    _case "the rest of a tenant bundle implies its engine" "boss-brewery-engine" \
        "examples/brewery/seeds/vendors.toml"
    # policy_rules.toml is parsed by boss-policy-client's own unit tests
    # (`brewery_seed_parses`) — the
    # privilege model every write passes through, so a malformed grant
    # must not reach the seed with nothing compiled against it.
    _case "a tenant policy bundle implies the policy loader" "boss-brewery-engine boss-policy-client" \
        "examples/brewery/seeds/policy_rules.toml"
    # tenant.toml is boss-sim's parse fixture — seven of its unit tests
    # load this exact file, so a shape change there reddens the sim.
    # boss-testing since 2026-09-17 (backlog b03f38de):
    # generate_configs_sh.rs runs the config generator against this
    # manifest (the [demo_agents] switch it read retired with
    # boss-observability, 467175e7), so a manifest change there must
    # run that test too.
    _case "a tenant manifest implies the sim that parses it" "boss-brewery-engine boss-sim boss-testing" \
        "examples/brewery/seeds/tenant.toml"
    # A bundle edit beside a boss-jobs edit must name boss-jobs ONCE:
    # these rules emit more than one crate, so the split has to happen
    # before the dedupe.
    _case "a crate named twice is named once" "boss-brewery-engine boss-jobs boss-testing" \
        "examples/brewery/seeds/workflows.toml" \
        "crates/core/boss-jobs/src/seed_loader.rs"
    # What is deliberately NOT mapped: everything in examples/ outside a
    # seed bundle. The domain docs compile nowhere, and the data/ JSON
    # rosters are read best-effort (`if let Ok(...)`) by the engines, so
    # a malformed one degrades rather than failing a test.
    _case "examples outside a seed bundle imply no crate" "" \
        "examples/brewery/DOMAIN.md" "examples/brewery/data/assets.json"
    # Infra no crate READS. Both are real scripts, and that is the point:
    # "unmapped" has to be a fact about the tree, not a fact about which
    # paths nobody got round to listing.
    _case "other infra implies no crate" "" \
        "infra/forge/registry-login.lib.sh"
    # locomotive.sh left the case above on 2026-10-07 because the answer
    # for it CHANGED, correctly (backlog 44b2087e): boss-testing's
    # every_shell_identity_sender_presents_the_machine_token.rs now judges
    # every command that runs curl in every shell file under infra/, and
    # names the locomotive's forge-API request in its roster of sends
    # that must not carry the estate token — so editing that line can
    # redden boss-testing. The same holds for every file that roster
    # names. registry-login.lib.sh runs no curl and no crate names it.
    #
    # cluster-watchdog.sh left the case above on 2026-09-25 because the
    # answer for it CHANGED, correctly (design 6805c764, car 1):
    # boss-testing's every_service_mounts_the_machine_gate.rs reads it to
    # hold every path it curls from the jobs API to that service's
    # machine-gate exemptions, so editing the watchdog can redden
    # boss-testing. Derived, not listed — this case is the record of it.
    # rollback-to.sh followed on 2026-09-28 for the same reason (backlog
    # fb444bbb, car 1): the_watchdog_reads_the_admin_kubeconfig_david_placed.rs
    # runs it to hold it to the one admin kubeconfig.
    _case "a script a pin reads implies that pin's crate" "boss-testing" \
        "infra/forge/cluster-watchdog.sh"
    # rollback-to.sh left the case above on 2026-10-09 because the answer
    # for it CHANGED, correctly (backlog 6ac90873): the recovery sheet
    # names it by `file =`, and boss-cli's recovery tests resolve every
    # such reference, so editing it can redden boss-cli as well.
    _case "a script the recovery sheet names implies the sheet's reader too" \
        "boss-cli boss-testing" "infra/forge/rollback-to.sh"
    # THE RE-PIN (backlog 294bb7c9). Until that car, the case above also
    # asserted `infra/deploy-services.sh` implies no crate — and that
    # answer was WRONG, not merely incomplete: boss-ports `include_str!`d
    # that script, so it was a COMPILE INPUT, and the gate was scoping
    # out the documented mechanism for a defect that had already bitten.
    # Nothing was missing; the wrong answer was asserted, which is why it
    # needed un-asserting rather than adding to. The fixture moved to
    # host-absent-tools.txt when the bare-metal deploy script was deleted
    # (2026-09-18, e109bd71); boss-jobs' probe.rs `include_str!`s it.
    _case "a file a crate include_str!s is that crate's compile input" \
        "boss-jobs" "infra/forge/host-absent-tools.txt"
    # A build script's read is a compile input too: boss-dispatcher-
    # handlers' build.rs `.expect`s infra/estate/observe-lib.sh to exist
    # and compiles its text in. boss-testing owes it as well since
    # 2026-10-06: host_senders_present_the_machine_token.rs copies that
    # file by path and runs its post (backlog 2710c8fc).
    _case "a build script's input implies its crate" \
        "boss-dispatcher-handlers boss-testing" "infra/estate/observe-lib.sh"
    # Three crates read this manifest — boss-cli defaults to it and asserts
    # against the real file, boss-testing's gate_runner_manifests.rs pins
    # it, and boss-jobs' station_tree.rs holds the gates' allocation to its
    # CPU request (backlog 3f58c823) — and the map owes every one, not
    # whichever was noticed first.
    _case "a file several crates read implies each" \
        "boss-cli boss-jobs boss-testing" "infra/gate-runner/gate-runner.yaml"
    # The wide set the old map simply omitted: boss-testing owns tests
    # that EXECUTE infra scripts, and the map gave it only infra/gate.sh
    # and infra/lint/*. Editing one of these scoped to NO crate, so the
    # only test that runs the script never ran on the car that changed it.
    _case "a script boss-testing executes implies boss-testing" "boss-testing" \
        "infra/forge/checkout-lock.sh" \
        "infra/maintenance/forge-token-audit.py" "infra/prep-github-publish.sh"
    # ops-runner.sh left the case above on 2026-09-23 because the answer
    # for it CHANGED, and changed correctly (backlog 10eecbbc): boss-jobs'
    # the_list_envelope_holds_what_its_readers_assume.rs now reads it to
    # hold the jobs-list reader it names (`QUEUE_PAGE=1000`), so editing
    # the runner can redden boss-jobs as well as boss-testing's tests that
    # execute it. The argument-bearing remedy contract (53c8cb72) also
    # runs the runner's pure decide function from boss-dispatcher-handlers.
    # Derived, not listed — this case records every current reader.
    # boss-cli joined on 2026-10-20 (backlog 82946cd9): its prove.rs pin
    # holds the owed payment's credential file equal to the runner's
    # `RUNNER_CREDENTIAL_FILE=` line, so editing the runner can redden it.
    _case "a script four crates read implies all four" "boss-cli boss-dispatcher-handlers boss-jobs boss-testing" \
        "infra/ops/ops-runner.sh"
    _case "docs outside design/ imply no crate" "" "docs/invariants/x.toml" "README.md"
    # …unless a crate READS it. gate_sh.rs asserts this runbook tells a
    # developer to set core.hooksPath, so editing the runbook can redden
    # boss-testing. Derived, not listed — the point of the rule is that
    # nobody had to notice this one.
    _case "a runbook a test reads implies that crate" "boss-testing" \
        "docs/runbooks/dev-environment-bootstrap.md"
    # THE FOURTH RE-PIN (backlog 1b52c278). The runbook above is read
    # from boss-testing's tests/, which the index always counted; this
    # doc is read from a #[cfg(test)] module under boss-cli's src/
    # through repo_root().join(...), which it did not — so a docs-only
    # car derived NO crate, gated lints-only, and train #470 landed a
    # doc edit that reddened main on the equality pin holding the doc's
    # table to CONTRACT. The `.join(` prefix is what counts it now.
    _case "a doc a crate's own test module reads by repo path implies that crate" \
        "boss-cli" "docs/tenant-contract.md"
    # THE FIFTH RE-PIN (backlog 6ac90873). recovery.rs names the sheet in
    # `pub const SOURCE` and joins the const, so the sheet derived
    # boss-testing alone and a sheet-only car never ran boss-cli's
    # recovery tests. The const idiom counts it now. And the file car
    # 594df586 edited — named only by the sheet's `file =` — derived
    # boss-testing alone, so that car gated green with boss-cli's
    # `the_roads_the_runbooks_held_are_on_the_sheet` red on its head
    # (review 298f7808). The hop in `data_file_refs` counts it now.
    _case "a data file a crate names in a const implies that crate" \
        "boss-cli boss-testing" "infra/recovery/re-entry.toml"
    _case "a file a data file names by file = implies the data file's readers" \
        "boss-cli boss-testing" "infra/cluster/manifests/boss-backup.yaml"
    _case "the web app implies no crate" "" "apps/web/src/me/MePage.svelte"
    # THE SECOND RE-PIN (backlog 4711828d). Until this car the line here
    # asserted "a migration implies no crate", with a note that mapping
    # schema to a crate "would compile a crate for no reason". The
    # reason arrived on 2026-09-16: two migration cars gated green
    # without boss-jobs and struck a six-car train on its
    # credentials_pg pin. A migration implies every crate that stands
    # up the schema — derived, so the want is read from the same
    # derivation and this case pins the WIRING (path_map consults it),
    # while the checks below pin the derivation itself.
    _case "a migration implies every crate that stands up the schema" \
        "${GATE_SCHEMA_READERS}" "infra/postgres/schema/141-x.sql"
    # And beside a crate change it implies both, named once each.
    _case "a migration beside a crate change implies both" \
        "$(printf '%s\n' "${GATE_SCHEMA_READERS}" boss-expr | tr ' ' '\n' | sort -u | tr '\n' ' ' | sed 's/ $//')" \
        "infra/postgres/schema/141-x.sql" "crates/core/boss-expr/src/lib.rs"
    # The tenant-bundle rules DERIVE a crate name from the directory
    # rather than listing the tenants, which moves the thing that
    # can rot: a new tenant whose engine crate is not
    # `boss-<dir>-engine` would make this map demand a `-p` cargo cannot
    # satisfy, and the gate would refuse with an impossible instruction.
    # So pin the derivation against the tree that defines it (CLAUDE.md
    # §9a — the directory is the definition, and a derivation that
    # cannot be collapsed any further gets a test).
    for seeds in examples/*/seeds; do
        [ -d "$seeds" ] || continue
        tenant="$(basename "$(dirname "$seeds")")"
        if [ ! -f "crates/tenants/boss-${tenant}-engine/Cargo.toml" ]; then
            echo "gate.sh scope self-test FAIL: ${seeds} maps to boss-${tenant}-engine, which is not a crate under crates/tenants/" >&2
            fails=1
        fi
    done
    # And pin the OTHER derivation the same way: the file-input index is
    # read out of the tree, so the two ways it can rot are rotting to
    # nothing and naming a crate cargo cannot build.
    #
    # A GREP THAT MATCHES NOTHING IS A MAP THAT COVERS NOTHING, and it
    # fails exactly like the defect this car fixes — silently, with every
    # infra file implying no crate. The floor is deliberately a round
    # number well under the live count rather than an exact total: an
    # exact total is a second copy of the tree (CLAUDE.md §9a) that every
    # car adding a test would have to edit.
    local idx_rows idx_path idx_crate idx_manifest idx_found
    idx_rows=$(printf '%s\n' "${GATE_FILE_INPUTS}" | grep -c '[^[:space:]]')
    if [ "$idx_rows" -lt 20 ]; then
        echo "gate.sh scope self-test FAIL: the file-input index found ${idx_rows} crate/file pairs in this tree, which is too few to be a real answer — the scan is broken and every infra path now implies no crate (backlog 294bb7c9)" >&2
        fails=1
    fi
    while read -r idx_path idx_crate; do
        [ -n "$idx_crate" ] || continue
        idx_found=0
        for idx_manifest in crates/*/"$idx_crate"/Cargo.toml; do
            [ -f "$idx_manifest" ] && idx_found=1
        done
        if [ "$idx_found" -eq 0 ]; then
            echo "gate.sh scope self-test FAIL: ${idx_path} was derived as an input of ${idx_crate}, which is not a crate — the map would demand a -p cargo cannot satisfy" >&2
            fails=1
        fi
    done <<< "${GATE_FILE_INPUTS}"
    # The schema readers rot the same two ways, plus a third: the
    # derivation could quietly key on the wrong thing and drop a crate
    # that reads the schema without saying so. Two named readers pin
    # that — boss-jobs, whose credentials_pg pin is the one the train
    # found, and boss-dispatcher, which declares no `postgres` feature
    # and stands up a TestDb anyway, so a derivation keyed on the
    # manifest instead of the constructor reds here by name. The floor
    # is a round number well under the live 25, for the reason given
    # above the index floor.
    local rd_count=0 rd_crate rd_found rd_manifest
    for rd_crate in ${GATE_SCHEMA_READERS}; do
        rd_count=$((rd_count + 1))
        rd_found=0
        for rd_manifest in crates/*/"$rd_crate"/Cargo.toml; do
            [ -f "$rd_manifest" ] && rd_found=1
        done
        if [ "$rd_found" -eq 0 ]; then
            echo "gate.sh scope self-test FAIL: ${rd_crate} was derived as a schema reader, which is not a crate — the map would demand a -p cargo cannot satisfy" >&2
            fails=1
        fi
    done
    if [ "$rd_count" -lt 10 ]; then
        echo "gate.sh scope self-test FAIL: only ${rd_count} crate(s) derived as schema readers, which is too few to be a real answer — cargo metadata or the TestDb scan is broken and a migration now implies almost nothing (backlog 4711828d)" >&2
        fails=1
    fi
    for rd_crate in boss-jobs boss-dispatcher; do
        case " ${GATE_SCHEMA_READERS} " in
            *" ${rd_crate} "*) ;;
            *) echo "gate.sh scope self-test FAIL: ${rd_crate} stands up a TestDb and was not derived as a schema reader — a migration car would gate without the crate that reads it (backlog 4711828d)" >&2
               fails=1 ;;
        esac
    done
    # The rule readers the same way, named: the crate that owns the seed
    # pin, the crate whose cascade test #770 slipped past, and the crate
    # this derivation was written to catch (backlog a6100e01). A scan
    # that loses any of them reds here by name rather than scoping a
    # rule car without it.
    for rd_crate in boss-dispatcher boss-dispatcher-handlers boss-testing; do
        case " ${GATE_RULES_READERS} " in
            *" ${rd_crate} "*) ;;
            *) echo "gate.sh scope self-test FAIL: ${rd_crate} calls boss_testing::dispatcher_rules_dir() and was not derived as a rule reader — a rule-file car would gate without it (backlog a6100e01)" >&2
               fails=1 ;;
        esac
    done
    for rd_crate in ${GATE_RULES_READERS}; do
        rd_found=0
        for rd_manifest in crates/*/"$rd_crate"/Cargo.toml; do
            [ -f "$rd_manifest" ] && rd_found=1
        done
        if [ "$rd_found" -eq 0 ]; then
            echo "gate.sh scope self-test FAIL: ${rd_crate} was derived as a rule reader, which is not a crate — the map would demand a -p cargo cannot satisfy" >&2
            fails=1
        fi
    done
    # The registry readers (backlog 736f1bab), named the same way: the
    # crate train 22:32 gated without — boss-dispatcher reads the
    # backlog-item row through `platform_bundle_path()` in
    # dispatcher::model_class_tests — and the crate that owns the bundle.
    # A scan that loses the helper, or keys on a literal the helper does
    # not carry, reds here by name rather than scoping a protocol car
    # without its readers.
    local wf_readers
    wf_readers=" $(registry_readers_of infra/platform/workflows) "
    for rd_crate in boss-dispatcher boss-jobs; do
        case "$wf_readers" in
            *" ${rd_crate} "*) ;;
            *) echo "gate.sh scope self-test FAIL: ${rd_crate} reads infra/platform/workflows and was not derived as its reader — a protocol-row car would gate without it (backlog 736f1bab)" >&2
               fails=1 ;;
        esac
    done
    # The verb directory's compiled reader (backlog a0d18d46): boss-jobs'
    # build.rs include_str!s every verb, and the data lane skips clippy on
    # the promise that this crate's test build still runs on a verb car.
    case " $(registry_readers_of infra/ops/verbs) " in
        *" boss-jobs "*) ;;
        *) echo "gate.sh scope self-test FAIL: boss-jobs compiles infra/ops/verbs in (build.rs VERB_FILES) and was not derived as its reader — a verb car would gate past the compiler that reads it (backlog a0d18d46)" >&2
           fails=1 ;;
    esac
    # The data lane's predicate: rows and verbs are data; prose beside
    # them, a script, and anything outside the trees are not.
    local not_data
    not_data="$(printf '%s\n' infra/platform/workflows/x.toml infra/ops/verbs/x.json \
        infra/dispatcher/rules/x.toml infra/ops/verbs/README.md infra/ops/ops-runner.sh \
        crates/core/boss-jobs/src/lib.rs | not_registry_data | tr '\n' ' ')"
    if [ "$not_data" != "infra/ops/verbs/README.md infra/ops/ops-runner.sh crates/core/boss-jobs/src/lib.rs " ]; then
        echo "gate.sh scope self-test FAIL: not_registry_data answered '${not_data}' — the data lane would skip clippy for a change that is not only rows and verbs (backlog a0d18d46)" >&2
        fails=1
    fi
    case "$(printf '%s\n' "${GATE_REGISTRY_INDEX}" | awk '$1 == "H" && $2 == "platform_bundle_path" { print $3 }')" in
        infra/platform/workflows) ;;
        *) echo "gate.sh scope self-test FAIL: platform_bundle_path() was not derived as the helper that resolves infra/platform/workflows — every crate that reads the bundle through it now implies nothing (backlog 736f1bab)" >&2
           fails=1 ;;
    esac
    while read -r _ rd_crate; do
        [ -n "$rd_crate" ] || continue
        rd_found=0
        for rd_manifest in crates/*/"$rd_crate"/Cargo.toml; do
            [ -f "$rd_manifest" ] && rd_found=1
        done
        if [ "$rd_found" -eq 0 ]; then
            echo "gate.sh scope self-test FAIL: ${rd_crate} was derived as a registry reader, which is not a crate — the map would demand a -p cargo cannot satisfy" >&2
            fails=1
        fi
    done <<< "${GATE_REGISTRY_READERS}"
    if [ "$fails" -ne 0 ]; then
        echo "gate.sh: the scope check cannot be trusted — fix it before relying on -p" >&2
        exit 2
    fi
}

if [ ${#NAMED[@]} -gt 0 ]; then
    scope_self_test
    IMPLIED=$(crates_from_paths)
    if [ -n "$IMPLIED" ]; then
        echo "gate: tree implies $(echo "$IMPLIED" | tr '\n' ' ')"
        MISSING=""
        for c in $IMPLIED; do
            covered=0
            for n in "${NAMED[@]}"; do [ "$n" = "$c" ] && covered=1; done
            [ "$covered" -eq 0 ] && MISSING="${MISSING} ${c}"
        done
        if [ -n "$MISSING" ]; then
            echo "" >&2
            echo "GATE REFUSED: -p names [${NAMED[*]}] but the tree also changes:${MISSING}" >&2
            if [ "$(schema_touched)" = "yes" ]; then
                echo "  (a change under infra/postgres/schema/ is a change to every crate that stands up the schema)" >&2
            fi
            echo "" >&2
            echo "Those crates would not be compiled or tested by this run. Either add" >&2
            echo "them (-p ${MISSING# }) or run the full gate. If a change is there by" >&2
            echo "accident — \`git add -A\` sweeping an unrelated edit into a car is how" >&2
            echo "this rule was earned — this is the moment to notice." >&2
            exit 2
        fi
    fi
fi

# ---------------------------------------------------------------------
# `--auto`: derive the scope instead of stating it
# ---------------------------------------------------------------------
# The refusal above is the SAFETY half of scoping — it stops a `-p`
# that misses a crate. This is the efficiency half, and it is worth
# having on a measured basis: of 164 live branches, 74 touch no Rust
# at all, and two of the fourteen cars shipped on 2026-08-16 were in
# that class. For those, everything cargo does is dead weight — the
# lint roster and fmt are the entire useful gate, thirty seconds
# against eight to fifteen minutes.
#
# A FLAG, not the default, because bare `infra/gate.sh` is what CI
# invokes and must keep meaning "the whole workspace,
# unconditionally". A gate that quietly narrowed itself in CI would be
# the same hole as the mis-scoped `-p` that reddened a three-car train
# (a6ffcb7c), pointed the other way.
#
# THE SCHEMA IS THE SUBTLE PART. `infra/postgres/schema/**` is not a
# crate, but the shared fixture LOADS it into every DB-backed test in
# the workspace, so a schema-only change can break any of them. Until
# 2026-09-16 the answer was "fixture + lints only": the fixture proved
# the schema applied and no test that reads it ran (backlog 4711828d —
# two such cars struck a six-car train). Now `path_map` maps a schema
# change to every crate that stands up the schema (`schema_readers`),
# so a migration-only car derives a scope like any other and the
# fixture runs unscoped ahead of it as before. What remains here is the
# question the receipt asks: did the schema move at all — `schema_touched`,
# defined beside `schema_paths` above, because the `-p` refusal asks it
# too and runs first.

# Which ref is "the trunk" for deriving a branch's own commits. The
# remote-tracking main this repo actually uses, with the local branch
# and an override as fallbacks — a box whose remote is named
# differently must not silently fall through to gating nothing.
AUTO_TRUNK="${BOSS_GATE_TRUNK:-}"
if [ -z "$AUTO_TRUNK" ]; then
    for candidate in gcp/forge-main origin/main main; do
        if git rev-parse --verify --quiet "$candidate" >/dev/null 2>&1; then
            AUTO_TRUNK="$candidate"
            break
        fi
    done
fi

AUTO_LINTS_ONLY=0
AUTO_SKIP_FIXTURE=0
AUTO_DATA_ONLY=0
AUTO_AGENT_CLI_MODEL_ONLY=0
AUTO_RULES_ONLY=0
if [ "$AUTO" -eq 1 ]; then
    scope_self_test
    cli_changes=$(changed_paths | awk '/^infra\/dev\/cli\// && $0 != "infra/dev/cli/gemini-cli.toml"')
    if [ -n "$cli_changes" ]; then
        if cli_readers=$(agent_cli_model_readers); then
            mapfile -t READERS <<< "$cli_readers"
            mapfile -t NAMED < <(printf '%s\n' "$cli_readers" | cut -d' ' -f1 | sort -u)
            AUTO_SKIP_FIXTURE=1
            AUTO_DATA_ONLY=1
            AUTO_AGENT_CLI_MODEL_ONLY=1
            echo "gate: --auto agent CLI models only — reader tests: $(printf '%s\n' "$cli_readers" | cut -d' ' -f3 | paste -sd ' ' -)"
        else
            AUTO=0
            echo "gate: --auto could not qualify this agent CLI change for reader tests only; running the full gate"
        fi
    fi
fi
if [ "$AUTO" -eq 1 ] && [ "$AUTO_AGENT_CLI_MODEL_ONLY" -eq 0 ]; then
    DERIVED=$(crates_from_paths)
    if [ -n "$DERIVED" ]; then
        for c in $DERIVED; do SCOPE+=(-p "$c"); NAMED+=("$c"); done
        echo "gate: --auto scoping to $(echo "$DERIVED" | tr '\n' ' ')"
        # Say WHY when the schema widened it: an author who changed one
        # crate and sees twenty-six in the scope should read the reason
        # here, not infer it.
        if [ "$(schema_touched)" = "yes" ]; then
            echo "gate: --auto schema change -> $(changed_paths | schema_paths | tr '\n' ' ')is read by ${GATE_SCHEMA_READERS}"
        fi
        # And when a registry row widened it (backlog 736f1bab).
        registry_why="$(changed_paths | registry_crates | tr ' ' '\n' | sed '/^$/d' | sort -u | tr '\n' ' ')"
        if [ -n "$registry_why" ]; then
            echo "gate: --auto registry rows under ${REGISTRY_TREES// /, } are read by ${registry_why}"
        fi
        # THE DATA LANE (backlog a0d18d46). Every changed path is a
        # registry row or verb, so no Rust source, manifest or build
        # script moved: the workspace clippy and the default-feature
        # build would compile the base's code and repeat its verdict.
        # Skip those two, and ONLY those two — the derived scope above
        # still runs whole, and its `test build` compiles each reader's
        # build script and `include_str!` against the new data, so a row
        # a compiler reads still meets that compiler (boss-jobs'
        # VERB_FILES, boss-cli's workflow roster). Pinned both ways by
        # gate_sh.rs a_registry_only_change_skips_the_compile_checks_and_keeps_every_reader.
        if [ -z "$(changed_paths | not_registry_data)" ]; then
            AUTO_DATA_ONLY=1
            echo "gate: --auto data only — every changed path is a registry row or verb; no Rust moved, so clippy and the default-feature build are skipped and every reader above is tested"
            # RULES ALONE RUN THEIR READERS ALONE (the same item). No crate
            # compiles a dispatcher rule in, so what a rule can break is a
            # test that reads it. The whole crates those tests live in took
            # 2,084 s over 406 programs for one rule (gate ee0b5ba9,
            # 2026-12-29); compiling was never the cost. A read the map
            # cannot place keeps that scope, and the line above says why.
            if [ -z "$(changed_paths | sed '/^$/d' | grep -vE '^infra/dispatcher/rules/[^/]*\.toml$')" ] \
                && rule_rows=$(changed_paths | sed '/^$/d' | xargs python3 infra/gate-runner/rule-readers.py) \
                && rule_rows=$(python3 infra/gate-runner/test-targets.py <<< "$rule_rows"); then
                AUTO_RULES_ONLY=1
                mapfile -t READERS <<< "$rule_rows"
                NAMED=()
                SCOPE=()
                while read -r c; do SCOPE+=(-p "$c"); NAMED+=("$c"); done < <(cut -d' ' -f1 <<< "$rule_rows" | sort -u)
                echo "gate: --auto rules only — ${#READERS[@]} readers run in place of every test of $(printf '%s ' "${NAMED[@]}")"
            fi
        fi
    else
        AUTO_LINTS_ONLY=1
        AUTO_SKIP_FIXTURE=1
        local_changed=$(changed_paths | tr '\n' ' ')
        if [ -z "${local_changed// /}" ]; then
            # Nothing staged, nothing dirty, and nothing this branch
            # adds over the trunk. Refuse rather than report green:
            # "the gate passed" and "the gate had nothing to check"
            # must not look the same, and they did.
            echo "GATE REFUSED: --auto found no change at all against ${AUTO_TRUNK:-<no trunk>}." >&2
            echo "" >&2
            echo "Nothing is staged, the tree is clean, and this branch adds no commit" >&2
            echo "over the trunk — so there is nothing to scope and nothing to check." >&2
            echo "If that is wrong, the trunk ref is: ${AUTO_TRUNK:-<none found>}." >&2
            echo "Set BOSS_GATE_TRUNK to the right one, or run the full gate." >&2
            exit 2
        fi
        echo "gate: --auto — nothing changed implies a crate; lints + fmt only"
        echo "gate: (changed: ${local_changed})"
    fi
fi

# The tree-wide pins this scoped gate owes (see `tree_wide_pins`), one
# `<crate> <selector> <name>` record each, minus any whose crate the
# scope already tests. Empty in full mode, which tests the workspace and
# so runs every one.
TREE_WIDE=()
# Full gates compile only Cargo's declared targets too. Refuse an
# omitted source even when the scoped pin runner is not needed.
INTEGRATION_PACKAGING_UNREAD=0
INTEGRATION_PACKAGING_STATUS=0
INTEGRATION_PACKAGING_STDERR=""
# Keep the whole reader refusal before bounding its receipt summary. The
# runner deposits files named by evidence, including a refusal before checks.
if INTEGRATION_PACKAGING_STDERR="$(mktemp)"; then
    if python3 infra/gate-runner/test-targets.py --json > /dev/null 2>"$INTEGRATION_PACKAGING_STDERR"; then
        :
    else
        INTEGRATION_PACKAGING_STATUS=$?
        INTEGRATION_PACKAGING_UNREAD=1
    fi
    cat "$INTEGRATION_PACKAGING_STDERR" >&2
else
    INTEGRATION_PACKAGING_STATUS=$?
    INTEGRATION_PACKAGING_UNREAD=1
fi
if [ "$INTEGRATION_PACKAGING_UNREAD" -eq 0 ] && { [ "$AUTO" -eq 1 ] || [ "${#SCOPE[@]}" -gt 0 ]; }; then
    if tw_records=$(tree_wide_pins 2>>"$INTEGRATION_PACKAGING_STDERR"); then
        :
    else
        INTEGRATION_PACKAGING_STATUS=$?
        INTEGRATION_PACKAGING_UNREAD=1
        cat "$INTEGRATION_PACKAGING_STDERR" >&2
    fi
    tw_tests=""
    while read -r tw_crate tw_sel tw_test; do
        [ -n "$tw_crate" ] || continue
        if [ "$AUTO_AGENT_CLI_MODEL_ONLY" -eq 0 ] && [ "$AUTO_RULES_ONLY" -eq 0 ]; then
            case " ${NAMED[*]:-} " in *" ${tw_crate} "*) continue ;; esac
        fi
        TREE_WIDE+=("${tw_crate} ${tw_sel} ${tw_test}")
        tw_tests="${tw_tests} ${tw_test}"
    done <<< "$tw_records"
    if [ -n "$tw_tests" ]; then
        echo "gate: tree-wide pins, run whatever the scope:${tw_tests}"
    fi
fi

# ---------------------------------------------------------------------
# The failure, named where the public can read it
# ---------------------------------------------------------------------
# MEASURED 2026-09-27 (backlog 29c36336): PR #245's mirror Gate exited
# 1 and the estate recorded only `failing: Gate (infra/gate.sh, full):
# failure`. This script names the failed check twice — `GATE FAIL:` on
# stderr and the receipt ci.yml cats into the job log — and GitHub
# serves a job's log only to a repository ADMIN: the API answers 403
# "Must have admin rights" with no credential, so no BOSS reader could
# name the check and a human reproduced the lint roster by hand. A
# check-run's ANNOTATIONS are public through the same API, anonymous.
#
# So in the outer gate on GitHub Actions each failed check prints ONE
# workflow-command annotation:
#
#   ::error title=GATE FAIL: <name>::<first useful line> (exit N, after Ts)
#
# and a refusal prints `::error title=GATE REFUSED::<why>`.
# infra/forge/read-publish-checks.sh reads them back onto the publish
# packet's `code_scanning.failing`, per check with its message. Nowhere
# else is anything printed, and nothing is captured: off Actions this
# block is inert.
#
# THE CAP. GitHub keeps ten error annotations per step and drops the
# rest silently, and the web suite's deliberate browser-error fixtures
# spend two of them on this step (#245). Five by name, then ONE summary
# naming the rest a line each, plus at most one refusal: seven.
#
# THE FIRST USEFUL LINE is read off the check's own output, teed to a
# file only here — the log still gets every byte, live. The first line
# that MARKS a failure (a failed test, a panic, an `error:`/`ERROR`
# line, a Playwright ✘, a FAIL word — the gate-runner's excerpt markers
# in infra/gate-runner/run.sh, which read the same logs) on stdout, then
# on stderr; else the first non-blank line of stderr, then of stdout;
# else it says the check printed nothing. Clipped to 300 characters: an
# annotation is a pointer to the log, not a copy of it.
GATE_ANNOTATION_CAP=5
GATE_FAIL_MARKER='^test [^ ]+ \.\.\. FAILED|panicked at|^[[:space:]]*([0-9]+[[:space:]]+)?(error(\[E[0-9]+\])?|Error|ERROR)[: ]|^[[:space:]]*✘[[:space:]]|(^|[^[:alnum:]_])FAIL(ED)?([^[:alnum:]_]|$)'
ANNOTATED=()
ANNOTATED_REST=0

# GitHub's workflow-command escaping: data escapes % CR LF, and a
# property value (the title) also `:` and `,` — a check name carries
# commas, and the title carries the colon after GATE FAIL.
gh_escape_prop() {
    local s
    s="$(gh_escape_data "$1")"
    s="${s//:/%3A}"
    s="${s//,/%2C}"
    printf '%s' "$s"
}

# Run <cmd> with its stdout and stderr each teed to a file, returning its
# status — in THIS shell, because a check may set gate state (the roster
# replay hands over CHECK_TOOK). Each tee drops a marker when it has seen
# EOF, and the wait for both is what keeps the check's last words inside
# its own ::group:: block. Bounded at ten seconds: a check that leaves a
# daemon holding its stdout would otherwise hold the gate forever, and
# past the bound the capture is whatever arrived.
gh_capturing() { # <stdout file> <stderr file> <cmd...>
    local out="$1" err="$2" status n=0
    shift 2
    "$@" > >(tee "$out"; : > "$out.eof") 2> >(tee "$err" >&2; : > "$err.eof")
    status=$?
    while { [ ! -e "$out.eof" ] || [ ! -e "$err.eof" ]; } && [ "$n" -lt 100 ]; do
        sleep 0.1
        n=$((n + 1))
    done
    return "$status"
}

# `check`'s way to run a command: captured when there is a directory to
# capture into (on Actions), plain otherwise.
check_run() { # <capture dir, or empty> <cmd...>
    local cap="$1"
    shift
    if [ -z "$cap" ]; then
        "$@"
        return
    fi
    gh_capturing "$cap/out" "$cap/err" "$@"
}

gh_first_useful_line() { # <stdout file> <stderr file>
    local line="" f
    for f in "$1" "$2"; do
        [ -z "$line" ] || break
        line="$(grep -m1 -E -e "$GATE_FAIL_MARKER" "$f" 2>/dev/null || true)"
    done
    for f in "$2" "$1"; do
        [ -z "$line" ] || break
        line="$(grep -m1 -v -e '^[[:space:]]*$' -e '^::' "$f" 2>/dev/null || true)"
    done
    line="$(printf '%s' "$line" | sed -e $'s/\x1b\\[[0-9;]*[A-Za-z]//g' -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')"
    printf '%s' "${line:0:300}"
}

# One failed check as one annotation, while the cap allows.
gh_annotate_fail() { # <name> <message>
    [ "$GATE_ANNOTATE" -eq 1 ] || return 0
    [ "${#ANNOTATED[@]}" -lt "$GATE_ANNOTATION_CAP" ] || return 0
    ANNOTATED+=("$1")
    printf '::error title=%s::%s\n' "$(gh_escape_prop "GATE FAIL: $1")" "$(gh_escape_data "$2")"
}

# At the end of a run: every failed check not yet annotated — past the
# cap, or failed outside `check` (preflight-roster) — gets its own
# annotation while the cap allows, and the rest ONE summary, a name per
# line. Once per run, whichever exit reaches it first.
gh_annotate_rest() {
    [ "$GATE_ANNOTATE" -eq 1 ] && [ "$ANNOTATED_REST" -eq 0 ] || return 0
    ANNOTATED_REST=1
    local name a seen rest=() names=""
    for name in ${FAILED+"${FAILED[@]}"}; do
        seen=0
        for a in ${ANNOTATED+"${ANNOTATED[@]}"}; do
            [ "$a" = "$name" ] && seen=1
        done
        [ "$seen" -eq 0 ] || continue
        if [ "${#ANNOTATED[@]}" -lt "$GATE_ANNOTATION_CAP" ]; then
            gh_annotate_fail "$name" "${name} failed; its words are in the job log"
        else
            rest+=("$name")
        fi
    done
    [ "${#rest[@]}" -gt 0 ] || return 0
    for name in "${rest[@]}"; do names="${names}"$'\n'"${name}"; done
    printf '::error title=%s::%s\n' \
        "$(gh_escape_prop "GATE FAIL (${#rest[@]} more)")" \
        "$(gh_escape_data "${#rest[@]} more check(s) failed past the ${GATE_ANNOTATION_CAP} this gate annotates by name; their words are in the job log:${names}")"
}

FAILED=()
# Every check, how it went, and HOW LONG IT TOOK, so the receipt can say
# what RAN rather than only what broke — and can tell a starved check
# from a broken one.
#
# One entry is `name:result:seconds`. The duration is the field that was
# missing: a web unit test stalling ~8s under two parallel gates reddened
# a car that had nothing wrong with it, and the receipt could not say so.
# Without a number, "slow" and "wrong" are the same observation.
#
# The FORMAT is parsed in two places (`db_checks_passed` and
# `write_receipt`), so it gets accessors rather than two copies of the
# same parameter expansion (CLAUDE.md §9a). They peel from the RIGHT, so
# a check name containing a colon still reads correctly — which is what
# the two-field version did, and is worth not losing.
RAN=()
ran_name() { local e="$1"; printf '%s' "${e%:*:*}"; }
ran_result() { local e="${1%:*}"; printf '%s' "${e##*:}"; }
ran_secs() { printf '%s' "${1##*:}"; }

# --- web evidence (begin) ---
# WHAT THE PAGE SHOWED WHEN A SPEC FAILED, KEPT (backlog 4d928d0a).
#
# Dock re-gate 7b2acdc4 (2026-09-27) went red on ONE mocked spec at the
# 1.0 m test timeout, on a tree that did not touch it. Playwright had
# written what the page was showing to
# apps/web/test-results/<test>/error-context.md — the page snapshot that
# says what the spec was waiting on — and its list reporter printed only
# that file's PATH. The file lived in the gate's workspace and died with
# it, so the diagnosis rested on reproducing the red, which did not
# reproduce, and it went down as unexplained. CLAUDE.md §Diagnosis:
# capture to a file and print it on failure; a reduction made before the
# record is stored throws away the only copy.
#
# So when the web suite fails, every error context Playwright wrote
# DURING that check (newer than a marker taken before it: a local
# test-results/ from an earlier run is not this run's evidence) is
# copied whole, each under the path it came from, into ONE file beside
# the receipt, printed whole in a `::group::gate-evidence: <check>` block
# of its own — outside the check's group, so the gate-runner's excerpt
# of the check keeps its budget for Playwright's verdict — and named on
# the receipt as `evidence: {"<check>": "<absolute path>"}`. The
# gate-runner copies it onto the durable record as `fails_context`
# (bounded there, and saying so). A failure that left no context says
# that instead, so silence is never the answer.
#
# ONLY THE PAGES OF SPECS THAT FAILED (backlog a766e20d). Playwright
# writes an error context for a `test.fail` spec too — it failed as told
# and is counted PASSED — and red gate-run 5b5a04d8 (2026-09-28) kept
# four of them beside its two real timeouts, so they filled the evidence
# file, the replay and the receipt's context budget ahead of a real
# timeout's page. Playwright's own `N failed` roll-up lists exactly the
# specs whose outcome was unexpected, as `[project] › file:line:col ›
# title`, and each context names its spec as `- Location: file:line:col`.
# So the call site tees the check's output to a file (`output_to`), and
# a context whose Location the roll-up does not list is set aside — by
# name, in the log, never in silence. With no roll-up to read (a run
# killed before Playwright's epilogue, an output not captured) nothing
# tells the two apart, and every context is kept, saying so.
#
# Bracketed so the_gate_keeps_a_failed_specs_error_context.rs can lift
# the block and RUN it. Defined above write_receipt, which calls
# `evidence_json` on every path — a refusal included.
EVIDENCE=()
output_to() { # <file, or empty> <cmd...>: run it, its output ALSO written to the file
    local out="$1"
    shift
    if [ -z "$out" ]; then
        "$@"
        return
    fi
    "$@" 2>&1 | tee "$out"
    return "${PIPESTATUS[0]}"
}
# The indented lines under each `N failed` line of Playwright's output.
failed_rollup() { # <output file>
    awk '
        ind != "" {
            match($0, /^ */)
            if ($0 ~ /^[[:space:]]*$/ || RLENGTH <= ind) { ind = "" } else { print; next }
        }
        /^[[:space:]]*[0-9]+ failed([^[:alnum:]_]|$)/ { match($0, /^ */); ind = RLENGTH }
    ' "$1" 2>/dev/null || true
}
keep_error_context() { # <check name> <marker file taken before the check> [<the check's output>]
    local name="$1" since="$2" output="${3:-}" kept f loc n=0 aside=0 rollup=""
    local -a found=()
    kept="${GATE_RECEIPT%.json}.error-context.md"
    case "$kept" in /*) ;; *) kept="$PWD/$kept" ;; esac
    rm -f "$kept"
    if [ -d apps/web/test-results ]; then
        while IFS= read -r f; do
            found+=("$f")
        done < <(find apps/web/test-results -name error-context.md -newer "$since" 2>/dev/null | LC_ALL=C sort)
    fi
    if [ -n "$output" ] && [ -r "$output" ]; then rollup="$(failed_rollup "$output")"; fi
    if [ "${#found[@]}" -gt 0 ] && [ -z "$rollup" ]; then
        echo "gate: no Playwright roll-up of failed specs in ${name}'s output (the run ended before its summary, or the output was not captured), so an expected failure's error context cannot be told from a real one — every one is kept"
    fi
    for f in ${found[@]+"${found[@]}"}; do
        loc="$(grep -m1 '^- Location: ' "$f" 2>/dev/null || true)"
        loc="${loc#- Location: }"
        if [ -n "$rollup" ] && [ -n "$loc" ]; then
            case "$rollup" in
                *" › ${loc} › "*) ;;
                *)
                    echo "gate: set aside ${f} — its spec (${loc}) is not in Playwright's roll-up of failed specs: an expected failure (test.fail, counted passed) or a flaky spec's failed attempt (counted flaky); the check's output above still names it"
                    aside=$((aside + 1))
                    continue
                    ;;
            esac
        fi
        { printf '===== %s =====\n' "$f"; cat "$f"; printf '\n'; } >> "$kept"
        n=$((n + 1))
    done
    if [ "$n" -eq 0 ] && [ "$aside" -gt 0 ]; then
        echo "gate: ${name} failed and Playwright wrote ${aside} error context(s) during it, every one for a spec its roll-up does not count failed — none kept; the check's own output above is the whole account"
        return 0
    fi
    if [ "$n" -eq 0 ]; then
        echo "gate: ${name} failed and Playwright wrote no error context during it — a unit-test, build or boot failure, or a crash before any spec failed; the check's own output above is the whole account"
        return 0
    fi
    echo "::group::gate-evidence: ${name}"
    local also=""
    [ "$aside" -eq 0 ] || also=" (${aside} more set aside above)"
    echo "gate: ${n} Playwright error context(s) for ${name}, kept whole at ${kept} and named on the receipt under evidence${also}:"
    cat "$kept"
    echo "::endgroup::"
    EVIDENCE+=("${name}"$'\t'"${kept}")
}
# The receipt's `evidence` object: check name -> the file kept for it.
# `{}` when nothing was kept. A path is made safe for a JSON string.
evidence_json() {
    local e name path out=""
    for e in ${EVIDENCE[@]+"${EVIDENCE[@]}"}; do
        name="${e%%$'\t'*}"
        path="$(printf '%s' "${e#*$'\t'}" | tr -d '"\\' | tr '[:cntrl:]' ' ')"
        out="${out:+${out},}\"${name}\":\"${path}\""
    done
    printf '{%s}' "$out"
}
# --- web evidence (end) ---

# ---------------------------------------------------------------------
# The receipt
# ---------------------------------------------------------------------
# A car's `gate` step is free text, so "the gate was green" has always
# been an assertion the protocol takes on trust. On 2026-08-17 a car
# asserted `infra/gate.sh --auto green` while its crate did not compile,
# and the train it boarded went red twice (packet 742d1faa).
#
# This writes down what actually happened, in a form the author did not
# type: the mode, the commit, the host, whether CI markers were set, the
# free space, and every check with its result. It is evidence, not
# enforcement — nothing here can stop someone pasting a fiction into the
# step — but it makes the honest thing the easy thing, and it records
# the one fact that keeps catching us out: WHERE the gate ran. Two of
# today's reds were "passed on my machine, failed on the runner",
# and neither prose field would have shown that.
GATE_RECEIPT="${BOSS_GATE_RECEIPT:-.gate-receipt.json}"
# Anchored to the tree the gate judges: a lint delta runs its lints from
# another directory, and a refusal written from there must land here.
case "$GATE_RECEIPT" in /*) ;; *) GATE_RECEIPT="$GATE_REPO_ROOT/$GATE_RECEIPT" ;; esac

# --- web timings (begin) ---
# WHAT THE WEB SUITES TOOK, ON THE RECEIPT (backlog ebb750cd).
#
# Two trains were disassembled on 2026-09-28 by web-suite reds that were
# not code failures: a unit file at 30 155 ms against its 30 s budget
# (5.0 s alone on the dev pod), and a mocked paint at 27.6 s against a
# 15 s expect (0.65 s on the dev pod) — both beside two other gates
# building cargo 20-wide on one NVMe. The receipt kept each failure and
# not one duration, so the 40x was learned by reproducing it by hand.
#
# The gate-runner now declares its load and the web tree scales its
# budgets (apps/web/src/dev-load.ts). A bigger budget also hides the
# load, so the web phase names a file here — beside the receipt,
# absolute because every web check cds into its package — the unit
# runner appends one line per test file and the mocked suite's reporter
# one per spec (ms, suite, result, name, tab-separated), and the receipt
# carries each suite's WEB_SLOWEST_N slowest as `web_timings`, with the
# load the runner declared. `null` means the web phase did not run;
# `"suites": {}` means it ran and recorded nothing, which is the finding.
#
# Bracketed so the_gate_states_its_web_load.rs can lift the block and
# RUN it; defined above write_receipt, which calls web_timings_json on
# every path — a refusal included.
WEB_TIMINGS=""
WEB_SLOWEST_N=8
web_timings_begin() {
    WEB_TIMINGS="${GATE_RECEIPT%.json}.web-timings.tsv"
    case "$WEB_TIMINGS" in /*) ;; *) WEB_TIMINGS="$PWD/$WEB_TIMINGS" ;; esac
    # A file that cannot be made is said here and left unnamed, so no
    # runner fails a web check over the gate's own bookkeeping; the
    # receipt then reads `"suites": {}`.
    if : > "$WEB_TIMINGS"; then
        export BOSS_WEB_TIMINGS="$WEB_TIMINGS"
    else
        echo "gate: cannot create ${WEB_TIMINGS} — this receipt's web_timings will be empty"
    fi
}
# A value made safe for a JSON string (the file is another program's).
web_timings_safe() { printf '%s' "$1" | tr -d '"\\' | tr '[:cntrl:]' ' '; }
web_timings_json() {
    local suite suites="" rows count ms s result name
    if [ -z "$WEB_TIMINGS" ]; then printf 'null'; return; fi
    # Only lines whose time is a number are read at all.
    local valid
    valid="$(awk -F'\t' 'NF >= 4 && $1 ~ /^[0-9]+$/' "$WEB_TIMINGS" 2>/dev/null)"
    for suite in $(printf '%s\n' "$valid" | awk -F'\t' 'NF >= 4 { print $2 }' | LC_ALL=C sort -u); do
        rows=""
        count=0
        while IFS=$'\t' read -r ms s result name; do
            rows="${rows:+${rows},}{\"ms\":${ms},\"result\":\"$(web_timings_safe "$result")\",\"test\":\"$(web_timings_safe "$name")\"}"
        done < <(printf '%s\n' "$valid" | awk -F'\t' -v s="$suite" '$2 == s' \
                   | LC_ALL=C sort -t$'\t' -k1,1nr | awk -v n="$WEB_SLOWEST_N" 'NR <= n')
        count="$(printf '%s\n' "$valid" | awk -F'\t' -v s="$suite" '$2 == s { n++ } END { print n + 0 }')"
        suites="${suites:+${suites},}\"$(web_timings_safe "$suite")\":{\"count\":${count},\"slowest\":[${rows}]}"
    done
    printf '{"gate_load":"%s","slowest_n":%s,"suites":{%s}}' \
        "$(web_timings_safe "${BOSS_WEB_GATE_LOAD:-}")" "$WEB_SLOWEST_N" "$suites"
}
# --- web timings (end) ---

# The test check, in two halves (backlog 2d234222).
#
# Measured 2026-10-09 by run c4a8df09 over every gate-run: the `test`
# check took a median 2041 s at the fixed scope boss-testing on 2.25 of
# the container's 20 cores, IO wait 9% — cargo runs test binaries one at
# a time, 2 threads each, and boss-testing had tripled (905 -> 3063
# tests). One check timed the compile and the run together, so how much
# of that was compiling could not be read off any receipt.
#
# Now `test build` is `cargo test … --no-run` and `test` runs the list
# it produced through infra/cargo-test-wide.sh, several binaries at a
# time (the width, and why four, are in that file's header). Each half
# is a check with its own seconds, and `test_binaries` on the receipt is
# the run's own account: width, binaries, wall seconds, and the sum of
# every binary's own seconds — what one at a time would have cost — so
# the gain is read from one receipt. `null` means no test run happened.
# The state lives under the target dir, which no git-based lint reads.
TEST_WIDE_STATE="${CARGO_TARGET_DIR:-target}/cargo-test-wide"
case "$TEST_WIDE_STATE" in /*) ;; *) TEST_WIDE_STATE="$PWD/$TEST_WIDE_STATE" ;; esac
# One JSON object or `null`, never an empty value: slurped, so a file
# holding no document (or two) answers null rather than breaking the
# receipt it is spliced into.
#
# Read ONLY when this gate's `test` check ran, and never deleted here
# (review 465e723f F4, backlog c0259ecc). This file used to `rm -f` the
# summary at top level, in every invocation — `--self-test` and
# `--quick` included — so a gate.sh run by a test INSIDE a gate,
# inheriting that gate's CARGO_TARGET_DIR, deleted the outer gate's
# summary (reproduced with a plain clone, which is how the runner checks
# out). The runner's own `build` half clears it before a run, and a
# summary lying in the target dir of a gate that ran no test is someone
# else's, so it is not read rather than removed.
test_binaries_json() {
    local s="$TEST_WIDE_STATE/summary.json" out="" entry ran=0
    for entry in ${RAN+"${RAN[@]}"}; do
        [ "$(ran_name "$entry")" != "test" ] || ran=1
    done
    if [ "$ran" -eq 1 ] && [ -s "$s" ]; then
        out="$(jq -c -s 'if length == 1 and (.[0] | type == "object") then .[0] else null end' "$s" 2>/dev/null)" || out=""
    fi
    printf '%s' "${out:-null}"
}

runtime_evidence_sample() {
    python3 infra/gate-runner/runtime-evidence.py sample "$BOSS_GATE_RUNTIME_EVIDENCE" "$1" \
        || { printf 'gate-runtime-evidence: collector failed at %s\n' "$1" >&2; printf '%s\n' "$1" >> "${BOSS_GATE_RUNTIME_EVIDENCE}.failed"; }
}
runtime_evidence_report() {
    python3 infra/gate-runner/runtime-evidence.py report "$BOSS_GATE_RUNTIME_EVIDENCE" \
        || printf '%s' '{"state":"unavailable","collection_errors":["collector report failed"]}'
}
# The runner supplies its retained workspace path. Local preflights must not
# create an untracked file in the very tree whose cleanliness they judge.
BOSS_GATE_RUNTIME_EVIDENCE="${BOSS_GATE_RUNTIME_EVIDENCE:-$(mktemp -d)/runtime-evidence.jsonl}"
export BOSS_GATE_SOURCE_HEAD="$(git rev-parse HEAD 2>/dev/null || true)"
EVIDENCE+=("runtime observations"$'\t'"$BOSS_GATE_RUNTIME_EVIDENCE")
runtime_evidence_sample gate-start

write_receipt() {
    local verdict="$1" mode checks="" first=1 entry name result secs
    runtime_evidence_sample "receipt:${verdict}"
    # The public half of the same verdict, on Actions only (backlog
    # 29c36336): why the gate declined, and every failure not yet named.
    if [ -n "${GATE_REFUSAL:-}" ]; then gh_annotate_refusal "$GATE_REFUSAL"; fi
    gh_annotate_rest
    if [ -n "$LINTS_ONLY" ]; then mode="lints"
    elif [ "$AUTO" -eq 1 ]; then mode="auto"
    elif [ ${#NAMED[@]} -gt 0 ]; then mode="scoped"
    else mode="full"; fi
    for entry in ${RAN+"${RAN[@]}"}; do
        name="$(ran_name "$entry")"
        result="$(ran_result "$entry")"
        secs="$(ran_secs "$entry")"
        [ "$first" -eq 1 ] || checks="${checks},"
        first=0
        checks="${checks}{\"name\":\"${name}\",\"result\":\"${result}\",\"seconds\":${secs}}"
    done
    # `ci` is the fact that keeps mattering: a gate run where no CI
    # marker is set cannot have exercised anything those markers gate.
    local in_ci=false
    if [ -n "${CI:-}${GITHUB_ACTIONS:-}${FORGEJO_ACTIONS:-}" ]; then in_ci=true; fi
    # The honest-reading guard. Empty when nothing DB-backed changed,
    # or when the DB-backed checks actually ran and passed.
    # A lint delta claims its named lints and nothing else, so it states
    # no database-backed result either way: the car's own gate did. Its
    # own `if`, not a clause of the one below, so the guard keeps the
    # shape gate_sh's the_receipt_names_what_only_a_database_could_have_judged
    # pins.
    local unver="" unver_count=0 p
    if [ -z "$LINTS_ONLY" ]; then
        if ! db_checks_passed; then
            for p in $(db_backed_paths); do
                [ "$unver_count" -eq 0 ] || unver="${unver},"
                unver="${unver}\"${p}\""
                unver_count=$((unver_count + 1))
            done
        fi
    fi
    # WHY the scope is what it is, for the half of it a reader cannot
    # infer from the changed files: a migration names no crate, so a
    # scope of twenty-five crates over a one-file diff looks wrong
    # until the receipt says the schema moved and these are its
    # readers. `paths` is the migrations this change carries (empty
    # when none), `readers` the derived set whether or not it was
    # pulled in — so a full-mode receipt still states which crates a
    # migration reaches (backlog 4711828d).
    local schema_json="" schema_n=0
    for p in $(changed_paths | schema_paths); do
        [ "$schema_n" -eq 0 ] || schema_json="${schema_json},"
        schema_json="${schema_json}\"${p}\""
        schema_n=$((schema_n + 1))
    done
    # Only a refusal sets this; it names WHY the gate declined, which is
    # the fact a reader needs to tell "the host was unfit" from "the
    # branch was bad".
    local refusal_json=""
    if [ -n "${GATE_REFUSAL:-}" ]; then
        # A reader's diagnostic may contain quotes and newlines. Encode the
        # value rather than interpolating those bytes into receipt syntax.
        refusal_json="\"refused_because\": $(printf '%s' "$GATE_REFUSAL" | python3 -c 'import json,sys; print(json.dumps(sys.stdin.read()))'),"
    fi
    # Only a run that DECLARED it has no estate sets this (BOSS_ESTATE,
    # lib/no-estate.sh; backlog 3e63662c): the declared word, and every
    # lint whose live half did not run because of it, read off what each
    # lint printed. A green beside it is a green on the tree, and this is
    # where a reader sees that the live comparisons were not made. The
    # value is the environment's, so it is made safe for a JSON string.
    local estate_json="" declared live="" lint
    if [ -n "${BOSS_ESTATE:-}" ]; then
        declared="$(printf '%s' "$BOSS_ESTATE" | tr -d '"\\' | tr '[:cntrl:]' ' ' | cut -c1-40)"
        for lint in ${NO_ESTATE_LINTS[@]+"${NO_ESTATE_LINTS[@]}"}; do
            live="${live:+${live},}\"${lint}\""
        done
        estate_json="\"estate\": {\"declared\": \"${declared}\", \"live_not_run\": [${live}]},"
    fi
    # The same for a run that DECLARED it has no per-car trunk (BOSS_TRUNK,
    # lib/trunk-ref.sh; backlog 2d28df78): every lint that made no trunk
    # comparison, read off what each printed. The forge's per-car receipts
    # hold those judgements; this is where a reader sees they were not
    # remade here.
    local trunk_json="" trunk_declared not_judged=""
    if [ -n "${BOSS_TRUNK:-}" ]; then
        trunk_declared="$(printf '%s' "$BOSS_TRUNK" | tr -d '"\\' | tr '[:cntrl:]' ' ' | cut -c1-40)"
        for lint in ${NO_TRUNK_LINTS[@]+"${NO_TRUNK_LINTS[@]}"}; do
            not_judged="${not_judged:+${not_judged},}\"${lint}\""
        done
        trunk_json="\"trunk\": {\"declared\": \"${trunk_declared}\", \"not_judged\": [${not_judged}]},"
    fi
    # The floor's reading, volume by volume (backlog 8a08c00d). `free_gb`
    # is the binding volume's — the lowest, as before — and `free_gb_on`
    # names it, because since the floor judged several volumes (878e5a0f)
    # the bare number was a minimum over volumes a reader could not tell
    # apart: on the gate pod the smaller of /gate-target and the node's
    # /tmp. Null, never a guess, when a volume went unmeasured.
    local floor_report floor_low free_gb_json=null free_on_json=null free_volumes_json
    floor_report="$(gate_free_report)"
    if [ -n "${floor_report}" ]; then
        floor_low="$(gate_report_lowest "$floor_report")"
        free_gb_json="$(printf '%s\n' "$floor_low" | cut -f1)"
        free_on_json="\"$(printf '%s\n' "$floor_low" | cut -f2 | tr -d '"\\')\""
    fi
    free_volumes_json="$(printf '%s\n' "$floor_report" | tr -d '"\\' \
        | awk -F'\t' 'NF >= 3 {printf "%s{\"free_gb\": %s, \"mount\": \"%s\", \"writes\": \"%s\"}", sep, $1, $2, $3; sep = ", "}')"
    cat > "${GATE_RECEIPT}" <<RECEIPT
{
  ${refusal_json}
  ${estate_json}
  ${trunk_json}
  ${LINTS_JSON:-}
  "verdict": "${verdict}",
  "mode": "${mode}",
  "scope": "${NAMED[*]:-}",
  "data_only": $( [ "${AUTO_DATA_ONLY:-0}" -eq 1 ] && echo true || echo false ),
  "rules_only": $( [ "${AUTO_RULES_ONLY:-0}" -eq 1 ] && echo true || echo false ),
  "agent_cli_models_only": $( [ "${AUTO_AGENT_CLI_MODEL_ONLY:-0}" -eq 1 ] && echo true || echo false ),
  "head": "$(git -C "$GATE_REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)",
  "dirty": $( [ -n "$(git -C "$GATE_REPO_ROOT" status --porcelain 2>/dev/null)" ] && echo true || echo false ),
  "host": "$(hostname 2>/dev/null || echo unknown)",
  "ci": ${in_ci},
  "free_gb": ${free_gb_json},
  "free_gb_on": ${free_on_json},
  "free_volumes": [${free_volumes_json}],
  "web_timings": $(web_timings_json),
  "test_binaries": $(test_binaries_json),
  "runtime_evidence": $(runtime_evidence_report),
  "unverifiable": [${unver}],
  "schema_change": {"paths": [${schema_json}], "readers": "${GATE_SCHEMA_READERS}"},
  "evidence": $(evidence_json),
  "checks": [${checks}]
}
RECEIPT
    if [ -n "${unver}" ]; then
        printf 'gate: UNVERIFIABLE — this change touches %s, and the database-backed checks did not pass here.\n' "${unver_count} path(s)" >&2
        printf '      A migration or registry row cannot be called green on a machine that cannot apply it.\n' >&2
        printf '      Do not record this receipt as evidence of green; let CI judge it.\n' >&2
    fi
    if [ -n "${estate_json}" ]; then
        printf 'gate: NO ESTATE — BOSS_ESTATE=%s — the live half of %s lint(s) did not run: %s\n' \
            "${declared}" "${#NO_ESTATE_LINTS[@]}" "${NO_ESTATE_LINTS[*]:-(none)}" >&2
        printf '      This receipt is a verdict on the tree; the live comparisons were not made (receipt: estate).\n' >&2
    fi
    if [ -n "${trunk_json}" ]; then
        printf 'gate: NO TRUNK — BOSS_TRUNK=%s — %s lint(s) judged no car against a trunk: %s\n' \
            "${trunk_declared}" "${#NO_TRUNK_LINTS[@]}" "${NO_TRUNK_LINTS[*]:-(none)}" >&2
        printf '      Each car was judged against its own base on the forge; those comparisons were not remade here (receipt: trunk).\n' >&2
    fi
}

# Each check runs even if an earlier one failed — a red gate should
# report every failure it can see, not make the author fix serially.
#
# EVERY CHECK GETS AN EMPTY STDIN, and it is declared here rather than at
# the call sites so the property holds for phases nobody has written yet.
# The roster loop does its own `< /dev/null` (for the separate reason
# written there), but twelve direct `check "…"` calls — the cargo phases,
# the web phases, svelte-check — inherited whatever stdin the GATE got: a
# pipe under the gate-runner, a terminal when a person runs it by hand.
# A check that reads stdin would then read different bytes, or block
# forever, depending on how the gate was invoked rather than on anything
# in the tree (backlog f1369b3b, the small sibling of 9d5797d4). No
# present check wants stdin — cargo, bun and svelte-check all read none —
# and if one ever does, that is the finding: a gate phase that can block
# on input cannot run unattended. `check_stdin_self_test` pins this.
check() {
    local name="$1"; shift
    runtime_evidence_sample "check-start:${name}"
    # The poll. Growth during the run is what wedges the box, so the
    # reading taken before this phase is the one that counts.
    require_headroom "to continue before '${name}'"
    echo "::group::gate: ${name}"
    # TIMED, and the timing starts AFTER the headroom poll: the number
    # has to be what the check cost, not what the gate's own bookkeeping
    # cost around it.
    #
    # A roster lint has ALREADY RUN when `check` sees it — the roster
    # runs concurrently and `check` replays each lint's record in order
    # (see "Running a roster") — so the time `check` could measure is the
    # replay's, about nothing. The replay hands over the lint's own
    # measured seconds in CHECK_TOOK, and that is the number recorded;
    # every other check leaves it empty and is timed here as before.
    local t0=$SECONDS took cap="" why
    CHECK_TOOK=""
    # On Actions only, the output is ALSO teed to a file, so a failure's
    # annotation can quote its first useful line (see "The failure, named
    # where the public can read it").
    if [ "$GATE_ANNOTATE" -eq 1 ]; then cap="$(mktemp -d 2>/dev/null)" || cap=""; fi
    if check_run "$cap" "$@" < /dev/null; then
        CHECK_STATUS=0
        took="${CHECK_TOOK:-$((SECONDS - t0))}"
        echo "::endgroup::"
        RAN+=("${name}:pass:${took}")
    else
        # Kept for `check_lint`, which needs the NUMBER: a lint's exit 3
        # is not a failure, and pass/fail cannot carry that.
        CHECK_STATUS=$?
        took="${CHECK_TOOK:-$((SECONDS - t0))}"
        echo "::endgroup::"
        echo "GATE FAIL: ${name} (exit ${CHECK_STATUS}, after ${took}s)" >&2
        FAILED+=("${name}")
        RAN+=("${name}:fail:${took}")
        # A status the caller reads as a REFUSAL (a lint's exit 3, set by
        # `check_lint`) is left to the caller, which annotates it as one.
        if [ "$CHECK_STATUS" != "${CHECK_REFUSES_ON:-}" ]; then
            if [ -n "$cap" ]; then
                why="$(gh_first_useful_line "$cap/out" "$cap/err")"
                why="${why:-${name} failed and printed nothing}"
            else
                why="${name} failed; no temp dir, so its output was not captured"
            fi
            gh_annotate_fail "$name" "${why} (exit ${CHECK_STATUS}, after ${took}s)"
        fi
    fi
    runtime_evidence_sample "check-finish:${name}"
    [ -z "$cap" ] || rm -rf "$cap"
}
CHECK_STATUS=0
CHECK_TOOK=""
CHECK_REFUSES_ON=""

# A LINT THAT COULD NOT ANSWER IS A REFUSAL, NOT A RED.
#
# `infra/lint/lib/git-answer.sh` gives the lints a third exit: 0 clean,
# 1 a violation — a fact about the BRANCH — and 3, `LINT_CANNOT_ANSWER`,
# the lint never read what it judges — a fact about the MACHINE, which
# no author can fix by editing code. It named this mapping as the half
# still open: `check` knows only pass/fail, so a 3 was a plain red.
#
# MEASURED 2026-09-18 (backlog a26f92c4, gate 35f4ff0c): the system of
# record was rolling under a converge, so
# `the-live-protocols-are-the-authored-protocols` could not read the
# registry, and the gate went red on a car that had changed nothing the
# lint judges. CLAUDE.md §Diagnosis: "an infrastructure refusal is not a
# consist failure" — recorded as one it strikes every car aboard.
#
# THE DISK FLOOR'S SHAPE, exactly: `GATE_REFUSAL` set, `write_receipt
# "refused"`, exit 2. `train_gate::standing` reads that receipt as
# `Standing::Refused` and relaunches; the yard and `red_verdict_detail`
# print `refused_because`; nothing takes a strike. Immediate, like the
# floor, rather than at the end of the roster: a machine that cannot
# answer one lint is not a machine whose other verdicts are worth
# recording as the branch's.
#
# The lint's own stderr is kept to a file so the receipt can carry its
# first refusal line — the WHY, in the lint's words, which is otherwise
# a log the runner reaps (§Diagnosis: a verdict someone must go
# re-derive is not a verdict). It is replayed to the gate's stderr after
# the lint exits, so nothing is lost, only delayed by one lint's runtime.
# Only the roster runs through here; cargo, bun and svelte-check have no
# such vocabulary, and a 3 from them means nothing this maps.
lint_keeping_stderr() { # <file> <cmd...>
    local keep="$1" status
    shift
    "$@" 2>"$keep"
    status=$?
    cat "$keep" >&2
    return "$status"
}

# The lints `--quick` could not run to a verdict, named in its closing
# line (see the warning branch in `check_lint`). Only `--quick` fills it.
CANNOT_READ=()
# The lints whose live half did not run because the run declared
# BOSS_ESTATE=none (lib/no-estate.sh), named on the receipt's `estate`.
NO_ESTATE_LINTS=()
# The lints that made no trunk comparison because the run declared
# BOSS_TRUNK=none (lib/trunk-ref.sh), named on the receipt's `trunk`.
NO_TRUNK_LINTS=()
# Resolve membership before choosing pins, but refuse only once the ordinary
# receipt machinery exists. No phase may run with an unread target roster.
if [ "$INTEGRATION_PACKAGING_UNREAD" -ne 0 ]; then
    echo "gate: unread integration packaging" >&2
    packaging_detail="no temp file to retain reader stderr"
    if [ -n "$INTEGRATION_PACKAGING_STDERR" ]; then
        packaging_detail="$(head -c 2048 "$INTEGRATION_PACKAGING_STDERR")"
        EVIDENCE+=("integration packaging"$'\t'"${INTEGRATION_PACKAGING_STDERR}")
    fi
    GATE_REFUSAL="unread integration packaging: reader exit ${INTEGRATION_PACKAGING_STATUS}: ${packaging_detail:-reader produced no stderr}"
    write_receipt "refused"
    exit 2
fi
rm -f "$INTEGRATION_PACKAGING_STDERR"
check_lint() {
    local name="$1" keep why target
    shift
    keep="$(mktemp)" || {
        echo "gate: could not make a file to keep a lint's stderr — refusing rather than running a lint whose words would be lost." >&2
        GATE_REFUSAL="no temp file for lint stderr"
        write_receipt "refused"
        exit 2
    }
    # Through a variable, as `run_roster` invokes its runner: boss-cli's
    # brief.rs derives the gate's PHASE list from lines that begin
    # `check "<name>"`, and a literal `check "$name"` here would put a
    # phase called `$name` in every brief.
    local runner=check
    # A 3 is this lint saying it could not answer — a refusal below, or a
    # warning under --quick — so `check` must not annotate it as a fail.
    CHECK_REFUSES_ON="$LINT_CANNOT_ANSWER"
    "$runner" "$name" lint_keeping_stderr "$keep" "$@"
    CHECK_REFUSES_ON=""
    # A lint that honoured BOSS_ESTATE=none said so on stderr; the
    # receipt names it, read off what the lint printed rather than off a
    # list kept here (backlog 3e63662c).
    if grep -qF "$LINT_NO_ESTATE_MARKER" "$keep"; then
        NO_ESTATE_LINTS+=("$name")
    fi
    # And one that honoured BOSS_TRUNK=none (backlog 2d28df78).
    if grep -qF "$LINT_NO_TRUNK_MARKER" "$keep"; then
        NO_TRUNK_LINTS+=("$name")
    fi
    if [ "$CHECK_STATUS" -ne "$LINT_CANNOT_ANSWER" ]; then
        rm -f "$keep"
        return 0
    fi
    # `check` recorded a failure; the lint said otherwise. Rewrite that
    # one entry so the receipt's checks list agrees with its verdict —
    # a reader counting `fail` entries must not count this one.
    unset "FAILED[$((${#FAILED[@]} - 1))]"
    RAN[${#RAN[@]} - 1]="${name}:refused:$(ran_secs "${RAN[${#RAN[@]} - 1]}")"
    # The first line carrying the marker, else the first line at all,
    # made safe for a JSON string literal (the receipt is written by
    # interpolation): quotes and backslashes dropped, control characters
    # flattened, bounded so a chatty lint cannot bloat the receipt.
    why="$(grep -m1 -F "$LINT_CANNOT_ANSWER_MARKER" "$keep" || grep -m1 '[^[:space:]]' "$keep" || true)"
    why="$(printf '%s' "${why:-(the lint printed nothing on stderr)}" | tr -d '"\\' | tr '[:cntrl:]' ' ' | cut -c1-400)"
    # The lint's own `target: <url> (override with <VAR>)` line, when it
    # prints one — the two live lints read different variables
    # (BOSS_JOBS_URL, BOSS_DISPATCHER_URL), and the lint knows which.
    target="$(grep -m1 -F 'override with' "$keep" | tr -s '[:space:]' ' ' | sed -e 's/^ *//' -e 's/ *$//' || true)"
    rm -f "$keep"
    # `--quick` WARNS instead. It is not a gate and says so — its whole
    # claim is "you will not lose a gate to a lint", and it judges
    # nothing a gate will not re-judge on the receipt that counts. The
    # refusal above, landing here for every mode, made a workstation
    # with no route to the registry (the Mac off the LAN) lose the 80
    # lints that can read a bare tree to the two that cannot (backlog
    # c7bea0e2). So: the lint's own CANNOT ANSWER line as a WARNING,
    # the address it was reading so the operator sees WHICH registry,
    # and the closing line counts these rather than saying `clean`
    # bare — a pre-flight must not claim what it could not check.
    # `--lint` and the gate proper keep refusing: their receipts are
    # read as verdicts, and a refused check is not a warning there.
    if [ "$QUICK" -eq 1 ]; then
        CANNOT_READ+=("$name")
        echo "pre-flight: WARNING — '${name}' could not answer: ${why}" >&2
        echo "pre-flight: WARNING — ${target:-BOSS_JOBS_URL=${BOSS_JOBS_URL:-<unset, the lint used its default>}}; the gate will run this lint against the registry it CAN reach." >&2
        return 0
    fi
    echo "gate: REFUSED — the pre-flight lint '${name}' could not answer (exit ${LINT_CANNOT_ANSWER}), so this run judged nothing about the branch." >&2
    echo "  ${why}" >&2
    echo "  An infrastructure refusal, recorded as one (the GATE FAIL line above is check's" >&2
    echo "  pass/fail bookkeeping; the receipt records this check as refused). Fix what the" >&2
    echo "  lint could not reach and gate again — there is nothing here for the author to edit." >&2
    GATE_REFUSAL="pre-flight lint ${name} could not answer (exit ${LINT_CANNOT_ANSWER}): ${why}"
    write_receipt "refused"
    exit 2
}

# ---------------------------------------------------------------------
# Running a roster
# ---------------------------------------------------------------------
# The roster runs CONCURRENTLY, bounded, and is REPORTED in roster
# order, in two phases:
#
#   1. `roster_pool` runs every lint to a RECORD: its stdout, its stderr,
#      its exit status and its own seconds, each in a file named by the
#      lint's place in the roster. BOSS_GATE_LINT_JOBS lints at a time
#      (default 8), and the serial lane (`serial_lane` above) beside
#      them, one lint at a time.
#   2. The loop in `run_roster` walks the roster in order and hands each
#      record to the runner — `check_lint` in the gate — which replays it
#      inside the lint's own `::group::` block as if the lint had run
#      there: the same stdout, the same stderr, the same exit status and
#      the same duration (`check` records the lint's seconds, handed over
#      in CHECK_TOOK, not the instant the replay took).
#
# WHY (backlog dc5b6302). Measured 2026-09-24 on a72cd3e5 (run
# d3928d0b): fmt plus the 90 lints took 106 s one at a time, and the
# slowest single lint took 10 s. That day's 117 pre-flights spent about
# 2.3 h of builder time in this loop, and every gate spent another 55 s
# in it. Measured on this change, on the dev pod, 2026-09-25, with the
# node at a load of 34-80: `--quick` took 131.8 s with the roster run
# one lint at a time, and 23-36 s (three runs) with it run eight at a
# time — the roster itself 19-28 s of that.
#
# WHAT DOES NOT CHANGE, and each one is why the record is replayed in
# order rather than printed as it arrives:
#   - the ORDER of the report is the roster's, whatever order the lints
#     finish in, so one tree prints one log. The gate runner lifts a
#     failed check's `::group::` block into the receipt's failure detail,
#     and a lint's words are still in its own block and no one else's;
#   - NOTHING IS REDUCED. Every byte a lint prints is kept in its file
#     and replayed: stdout, then stderr. The one thing a concurrent run
#     cannot keep is how the two streams interleaved in time;
#   - a lint's exit 3 is still a REFUSAL, decided by `check_lint` on the
#     replayed status, and it still stops the run at that lint in roster
#     order. The records behind it are discarded unread, as their lints
#     used to go unrun;
#   - the COUNT still holds the run to the roster (below).
#
# THE BOUND. 8 by default, because a lint is a grep or a parse over the
# tree and nproc cannot be trusted to size it: on the dev pod it reads
# the NODE's 32 CPUs while the pod's cgroup holds 16, and a dozen
# builders may be pre-flighting on that one pod at once. The gate
# runner's container is limited to 20. Measured on the pod, 2026-09-25,
# whole `--quick` wall-clock: 25 s at 4, 23-36 s at 8, 27 s at 12, 20 s
# at 16 — inside the noise of a node at load 40-80, because the floor
# under every one of them is the slowest single lint, not the bound
# (`a-deleted-manifest-leaves-no-object`, 9-18 s in the serial lane on
# a box with kubectl, then `the-estate-address-lives-once`, 8-16 s).
# The closing line of every pre-flight names the three slowest, so the
# next reader measures this from the log. BOSS_GATE_LINT_JOBS overrides
# the bound; 1 runs the pool one lint at a time, the serial lane still
# beside it.
#
# The loop and the mechanisms that keep it from eating itself.
#
# Until 2026-09-10 this was `while read -r name path; do check "$name"
# bash "$path"; done <<< "$roster"`, which handed every lint the
# REMAINING ROSTER LINES as its stdin. Any lint that reads stdin — a
# `grep` or `awk` whose file list came out empty and so falls back to
# it, a bare `cat`, a `read` — consumed the rest of the roster. The loop
# then ended normally having run only the checks above it, and the gate
# printed `pre-flight: clean` and exited 0. MEASURED on a draft lint
# with an empty grep file list: a 61-lint roster ran NINE checks and the
# gate called it clean (backlog 9d5797d4).
#
# The irony is the point, and it is the comment the old loop carried: it
# ran `bash <path>` rather than executing the file precisely because "a
# lint that quietly could not run is the under-covering gate this roster
# exists to prevent". It guarded one way a lint silently does not run
# and introduced another.
#
# THREE mechanisms, because they fail differently:
#
#   `3<<<` / `<&3` — the ROSTER's defence. The list the loop reads is
#   not on a descriptor a child is handed by default, so no body this
#   loop ever grows can truncate it. Since the roster went concurrent no
#   lint runs inside this loop at all — `roster_pool` reads the roster
#   into two lists with builtins alone before any lint starts — so the
#   descriptor now guards the replay loop's own body, which is ours.
#
#   `< /dev/null` — the CHILD's defence. A stdin-reading lint must not
#   inherit whatever stdin the GATE got: a pipe under the runner, a
#   terminal by hand. The same lint would then read different bytes, or
#   block forever, depending on how the gate was invoked. The worker
#   below hands every lint an explicit empty stdin, so it reads EOF
#   everywhere, which is the only answer a lint can be written against.
#
#   the COUNT — the unknown mechanism's defence. A lint that left NO
#   RECORD did not run to an answer: its worker was killed, the record
#   could not be written, xargs gave up. The loop counts the records it
#   replayed against the lines the roster holds and refuses BY NAME when
#   they differ, whatever ate them. A truncation is invisible by nature;
#   this is the one check that can see it.
#
# `$runner` is `check_lint` in the gate and a recorder in the self-test
# below, so the pin exercises THIS loop rather than a copy of it
# (CLAUDE.md §9a).
#
# `bash <path>` rather than executing it, as the consist check does: a
# checkout may not carry the executable bit, and a lint that quietly
# could not run is the under-covering gate this roster exists to
# prevent.
GATE_LINT_JOBS="${BOSS_GATE_LINT_JOBS:-8}"
case "$GATE_LINT_JOBS" in
    ''|*[!0-9]*|0)
        echo "gate.sh: BOSS_GATE_LINT_JOBS='${GATE_LINT_JOBS}' is not a whole number of at least 1 — refusing rather than guessing how many lints to run at once" >&2
        exit 2
        ;;
esac

# ONE lint, run to a record. A separate `bash -c` rather than a
# function, because xargs runs it: its SECONDS starts at zero with it,
# so the number it writes is that lint's own. The status file is
# written LAST and by rename, so a `.done` that exists is whole, and one
# that does not is a lint that did not run to an answer.
# shellcheck disable=SC2016 # expanded by the worker's bash, not here
ROSTER_WORKER='
dir=$1 at=$2 path=$3
[ -n "$path" ] || exit 0
bash "$path" < /dev/null > "$dir/$at.out" 2> "$dir/$at.err"
status=$?
printf "%s %s\n" "$status" "$SECONDS" > "$dir/$at.part" && mv "$dir/$at.part" "$dir/$at.done"
'

# Phase 1: every lint in <roster> to a record under <dir>. The roster is
# read into two lists — the serial lane and the pool — with builtins
# alone, before any lint starts, so nothing a lint does can reach it.
# The lane starts first because its lints wait on things outside the
# tree; the pool fills BOSS_GATE_LINT_JOBS slots through `xargs -P`
# (GNU and BSD both take -0, -n and -P; neither is handed an empty list,
# on which GNU would run the worker once).
roster_pool() { # <results dir> <roster>
    local dir="$1" roster="$2" name path at=0 lane nl=$'\n' lane_pid="" k
    local paths=() serial=() pool=()
    while read -r name path; do
        [ -n "$name" ] && paths+=("$path")
    done <<< "$roster"
    [ ${#paths[@]} -eq 0 ] && return 0
    lane=$(serial_lane "${paths[@]}" | cut -f1)
    while read -r name path; do
        [ -n "$name" ] || continue
        at=$((at + 1))
        case "${nl}${lane}${nl}" in
            *"${nl}${path}${nl}"*) serial+=("$at" "$path") ;;
            *) pool+=("$at" "$path") ;;
        esac
    done <<< "$roster"
    if [ ${#serial[@]} -gt 0 ]; then
        (
            k=0
            while [ "$k" -lt "${#serial[@]}" ]; do
                bash -c "$ROSTER_WORKER" roster-worker "$dir" "${serial[k]}" "${serial[k + 1]}"
                k=$((k + 2))
            done
        ) < /dev/null &
        lane_pid=$!
    fi
    if [ ${#pool[@]} -gt 0 ]; then
        printf '%s\0' "${pool[@]}" \
            | xargs -0 -n 2 -P "$GATE_LINT_JOBS" bash -c "$ROSTER_WORKER" roster-worker "$dir"
    fi
    if [ -n "$lane_pid" ]; then wait "$lane_pid"; fi
    return 0
}

# Phase 2's command: one lint's record, replayed as the lint would have
# printed it, returning its exit status. A record that is not two
# numbers is a failure, said out loud, never a guessed pass.
roster_replay() { # <results dir> <place in the roster>
    local dir="$1" at="$2" status="" secs=""
    read -r status secs < "$dir/$at.done"
    cat "$dir/$at.out"
    cat "$dir/$at.err" >&2
    case "${status:-x}${secs:-x}" in
        *[!0-9]*)
            echo "gate: this lint's record is unreadable ($dir/$at.done) — counted as a failure, not guessed at" >&2
            return 1
            ;;
    esac
    CHECK_TOOK="$secs"
    return "$status"
}

run_roster() {
    local roster="$1" runner="$2" name path want ran=0 at=0 last="(none)" dir missing=""
    want=$(printf '%s\n' "$roster" | grep -c '[^[:space:]]')
    dir="$(mktemp -d)" || {
        echo "gate.sh: no temp dir to hold the roster's records — refusing rather than running lints whose words would be lost" >&2
        return 1
    }
    # The records go with the run, however it ends: a lint's exit 3
    # makes `check_lint` exit the gate from inside the loop below.
    # shellcheck disable=SC2064
    trap "rm -rf '$dir'" EXIT
    roster_pool "$dir" "$roster"
    while read -r name path <&3; do
        [ -n "$name" ] || continue
        at=$((at + 1))
        if [ ! -f "$dir/$at.done" ]; then
            missing="${missing} ${name}"
            continue
        fi
        "$runner" "$name" roster_replay "$dir" "$at" < /dev/null
        ran=$((ran + 1))
        last="$name"
    done 3<<< "$roster"
    rm -rf "$dir"
    trap - EXIT
    if [ "$ran" -ne "$want" ]; then
        printf 'GATE REFUSED: the roster holds %s checks but %s ran.\n' "$want" "$ran" >&2
        printf '  Left no record:%s. The last check replayed was `%s`.\n' "${missing:- (none — the roster itself was cut short)}" "$last" >&2
        printf '  A lint with no record did not run to an answer — its worker died, or\n' >&2
        printf '  the record could not be written — and without this count the gate\n' >&2
        printf '  would report clean having run %s of %s checks (backlog 9d5797d4).\n' "$ran" "$want" >&2
        return 1
    fi
    return 0
}

# The pin on the loop's mechanisms, and it runs wherever the roster runs.
# That is why it is NOT a case inside `scope_self_test`: that one fires
# only on a `-p` invocation, and the modes that matter most here are the
# bare run CI makes and the `--quick` a builder makes, neither of which
# names a crate.
#
# The fixtures live in a temp directory, NEVER in infra/lint/: a file
# there would be discovered as a real lint by this roster and by the
# conductor's consist check, which is the one way a fixture could ship.
#
# Every case hands the loop a stdin of its own, so no fixture can block
# on a terminal: case 1 hands it the roster text, which is exactly what
# the defect did.
roster_loop_self_test() {
    local tmp bad=0 fixture seen_want
    tmp="$(mktemp -d)" || { echo "gate.sh: the roster self-test cannot make a temp dir" >&2; exit 2; }
    # shellcheck disable=SC2064
    trap "rm -rf '$tmp'" RETURN
    printf 'cat > /dev/null\n' > "$tmp/eats-stdin.sh"
    printf 'kill -9 "$PPID"\nexit 0\n' > "$tmp/kills-its-worker.sh"
    printf 'if IFS= read -r l; then echo "stdin carried: $l" >&2; exit 1; fi\nexit 0\n' \
        > "$tmp/demands-empty-stdin.sh"
    printf 'sleep 0.3\nexit 0\n' > "$tmp/slow.sh"
    printf 'exit 0\n' > "$tmp/quiet.sh"
    local ST_SEEN=""
    # The same shape as `check`: take a name, shift, run the rest, record
    # the name and how it went. A runner that redirected anything itself
    # would be testing itself.
    _st_runner() {
        local n="$1"; shift
        if "$@"; then ST_SEEN="${ST_SEEN}${n}:pass "; else ST_SEEN="${ST_SEEN}${n}:fail "; fi
    }

    # 1. THE DEFECT, reproduced. Three checks with a stdin-eater in the
    #    middle, and the loop's own stdin set to the roster text — which
    #    is what `done <<< "$roster"` made it. All three must run.
    fixture="first $tmp/quiet.sh
eats-stdin $tmp/eats-stdin.sh
last $tmp/quiet.sh"
    printf '%s\n' "$fixture" > "$tmp/as-stdin"
    seen_want="first:pass eats-stdin:pass last:pass "
    ST_SEEN=""
    if ! run_roster "$fixture" _st_runner < "$tmp/as-stdin"; then
        echo "gate.sh roster self-test FAIL: a stdin-reading check truncated the roster" >&2
        bad=1
    fi
    if [ "$ST_SEEN" != "$seen_want" ]; then
        echo "gate.sh roster self-test FAIL: ran [${ST_SEEN}], wanted [${seen_want}] — a check that reads stdin ate the roster behind it" >&2
        bad=1
    fi

    # 2. THE COUNT IS NOT VACUOUS. A lint that kills its own worker
    #    leaves no record — the route by which a concurrent roster loses
    #    a check without any lint failing — and the count is the only
    #    thing that can see it. `run_roster` must REFUSE. (Its stderr is
    #    dropped here only because xargs reports the kill, and this is a
    #    fixture, not a finding.)
    fixture="first $tmp/quiet.sh
kills-its-worker $tmp/kills-its-worker.sh
last $tmp/quiet.sh"
    ST_SEEN=""
    if run_roster "$fixture" _st_runner < /dev/null 2>/dev/null; then
        echo "gate.sh roster self-test FAIL: a lint that left no record left [${ST_SEEN}] and run_roster still returned success — the count guard is gone" >&2
        bad=1
    fi

    # 3. EVERY CHECK GETS AN EMPTY STDIN, which case 1 cannot see: with
    #    the roster on fd 3, a lint reading stdin no longer breaks the
    #    ROSTER, so the truncation cases stay green while the lint reads
    #    the gate's own stdin — different bytes on a runner than by hand,
    #    or a block forever on a terminal. This roster holds no eater, so
    #    what gives this check EOF is the worker's `< /dev/null` (GNU
    #    xargs also hands its commands /dev/null, and the serial lane's
    #    subshell is redirected from it; the worker's is the layer that
    #    holds however the lint is launched).
    fixture="first $tmp/quiet.sh
demands-empty-stdin $tmp/demands-empty-stdin.sh
last $tmp/quiet.sh"
    seen_want="first:pass demands-empty-stdin:pass last:pass "
    ST_SEEN=""
    run_roster "$fixture" _st_runner < "$tmp/as-stdin" 2>/dev/null
    if [ "$ST_SEEN" != "$seen_want" ]; then
        echo "gate.sh roster self-test FAIL: ran [${ST_SEEN}], wanted [${seen_want}] — a check was handed the gate's own stdin instead of an empty one, so what it reads depends on how the gate was invoked" >&2
        bad=1
    fi

    # 4. THE REPORT IS IN ROSTER ORDER. The first lint finishes last; the
    #    report must still name it first, or one tree prints two logs and
    #    a lint's words can land beside the wrong name.
    fixture="slow $tmp/slow.sh
fast $tmp/quiet.sh"
    seen_want="slow:pass fast:pass "
    ST_SEEN=""
    run_roster "$fixture" _st_runner < /dev/null
    if [ "$ST_SEEN" != "$seen_want" ]; then
        echo "gate.sh roster self-test FAIL: reported [${ST_SEEN}], wanted [${seen_want}] — the roster is reported in the order lints finished, not the order it holds them" >&2
        bad=1
    fi

    if [ "$bad" -ne 0 ]; then
        echo "gate.sh: the roster loop cannot be trusted to run every lint — fix it before trusting a green pre-flight" >&2
        exit 2
    fi
}

# The SAME property, one layer out: the roster loop is not the only
# caller of `check`. The cargo phases, the web phases and svelte-check
# are direct `check "…"` calls outside that loop, and until this car they
# inherited whatever stdin the GATE got — a pipe under the gate-runner, a
# terminal by hand. Same class as the defect above, one step smaller: a
# phase whose behaviour depends on a file descriptor nobody declared, so
# a check that reads stdin reads different bytes on the runner than on a
# workstation, or blocks forever (backlog f1369b3b).
#
# Fixing the twelve call sites one by one would have been a list, not a
# fix; the redirection lives inside `check` so every FUTURE phase
# inherits it too. That makes this the pin on `check`'s own contract, and
# it exercises the REAL `check` rather than a copy of it (CLAUDE.md §9a)
# — which is why it has to put the two ledgers back afterwards.
check_stdin_self_test() {
    local tmp bad=0 failed_before saved_ran=() saved_failed=()
    tmp="$(mktemp -d)" || { echo "gate.sh: the check self-test cannot make a temp dir" >&2; exit 2; }
    # shellcheck disable=SC2064
    trap "rm -rf '$tmp'" RETURN
    printf 'if IFS= read -r l; then echo "stdin carried: $l" >&2; exit 1; fi\nexit 0\n' \
        > "$tmp/demands-empty-stdin.sh"
    printf 'a line the gate itself was handed\n' > "$tmp/as-stdin"
    # A df OF ITS OWN, because `check` polls the disk and gate_sh.rs tests
    # that poll with a fake df that shrinks on every call. A fixture that
    # ate one of those readings would move the refusal that test expects
    # — which is exactly what it did on the first attempt, turning a
    # green receipt-timing test red. The self-test is about stdin; it must
    # leave the poll's own fixture untouched. One row per path it is
    # handed, as df answers: a row short is a refusal (backlog 8a08c00d).
    printf '#!/usr/bin/env bash\necho "Filesystem 1024-blocks Used Available Capacity Mounted on"\nfor _ in "$@"; do echo "/dev/check-self-test 1 1 943718400 1%% /"; done\n' \
        > "$tmp/df"
    chmod +x "$tmp/df"
    saved_ran=(${RAN+"${RAN[@]}"})
    saved_failed=(${FAILED+"${FAILED[@]}"})
    failed_before=${#FAILED[@]}
    # The gate's own stdin is NOT empty here — that is the environment
    # being modelled. Only a redirection inside `check` can give the
    # child EOF.
    BOSS_GATE_DF_CMD="$tmp/df" \
        check "check-stdin-self-test" bash "$tmp/demands-empty-stdin.sh" \
        < "$tmp/as-stdin" > /dev/null
    if [ "${#FAILED[@]}" -ne "$failed_before" ]; then
        echo "gate.sh check self-test FAIL: a check was handed the gate's own stdin instead of an empty one, so every phase outside the roster loop behaves one way under the runner and another by hand (backlog f1369b3b)" >&2
        bad=1
    fi
    # Put the ledgers back: a fixture must not appear in the receipt.
    RAN=(${saved_ran+"${saved_ran[@]}"})
    FAILED=(${saved_failed+"${saved_failed[@]}"})
    if [ "$bad" -ne 0 ]; then
        echo "gate.sh: a gate phase that can block on input cannot run unattended — fix \`check\` before trusting this run" >&2
        exit 2
    fi
}

# THE GATE'S GIT READS SURVIVE A FOREIGN-OWNED CHECKOUT — the pin on the
# `safe.directory` slot this script exports at the top.
#
# Same class as the two self-tests above: a mechanism whose failure is
# INVISIBLE. A gate whose git reads refuse does not stop — two lints
# report `clean` on a tree they never read (`no-session-paths` and
# `one-palette`, both through a `git grep` that ends `|| true`) and two
# more mis-diagnose it as a missing trunk ref. There is no red to notice,
# which is why the property needs a pin rather than a comment.
#
# It is NOT a restatement of the export. The probes below set no
# `safe.directory` of their own; they run git as a CHILD of this script,
# which is the inheritance every lint depends on. Delete the export at
# the top and step 2 fails.
#
# `GIT_TEST_ASSUME_DIFFERENT_OWNER` is git's own "pretend another user
# owns this" knob, and using it is what makes this pin UID-INDEPENDENT:
# it reproduces the uid-65534 refusal while running as root, so the pin
# holds on the runner, on a workstation, and under `setpriv` alike — no
# `chown`, and so no root, required to prove it.
gate_git_reads_self_test() {
    # No git, or no repository here at all: there is nothing to pin, and
    # refusing would invent a precondition the gate never had (it reads
    # HEAD as `|| echo unknown` for exactly this case). Deliberately a
    # WORKING-TREE test — `git rev-parse --git-dir` would be answered by
    # the ownership check itself, so a refused tree would skip the pin
    # that exists to catch the refusal.
    command -v git >/dev/null 2>&1 || return 0
    [ -e .git ] || return 0

    # `ls-files` rather than `rev-parse HEAD`: it is ownership-checked,
    # it is what two of the five affected lints actually call, and it
    # answers on a repository with no commit yet — so a failure here is
    # the ownership refusal and not an empty history.
    #
    # 1. THE SIMULATION IS REAL. With every config channel that could
    #    carry a `safe.directory` silenced, the knob MUST produce the
    #    refusal. If it does not, this git cannot simulate a foreign
    #    owner and step 2 would be vacuously green — say so rather than
    #    bank a proof that did not happen (CLAUDE.md §Diagnosis: a check
    #    nobody can read is a check that is not running).
    if env GIT_CONFIG_COUNT=0 GIT_CONFIG_GLOBAL=/dev/null \
           GIT_CONFIG_SYSTEM=/dev/null GIT_TEST_ASSUME_DIFFERENT_OWNER=1 \
           git ls-files >/dev/null 2>&1; then
        echo "gate.sh: $(git --version) did not refuse a checkout it was told another user owns \
(GIT_TEST_ASSUME_DIFFERENT_OWNER had no effect) — the foreign-owner pin is UNPROVEN on this host, not green" >&2
        return 0
    fi

    # 2. THE DOOR OPENS ANYWAY, through the environment this script
    #    exports and a child inherits.
    if ! GIT_TEST_ASSUME_DIFFERENT_OWNER=1 git ls-files >/dev/null 2>&1; then
        echo "gate.sh git self-test FAIL: a child of the gate cannot read git in $GATE_REPO_ROOT when another \
user owns it. On a root-owned checkout the gate's own uid (65534 since #310) hits this for real, and it does not \
surface as one failure: no-secrets fails, migrations-append-only and steptype-bundle-ratchet fail claiming \
\"no trunk ref found\", and no-session-paths and one-palette report \`clean\` on a tree they never read. The \
scoped safe.directory slot exported at the top of this script is what prevents it (packet 8674c440)" >&2
        exit 2
    fi
}

# Runnable on its own, because a pin whose only output is silence is a
# pin nobody can check is still a pin. `roster_loop_self_test` exits 2
# with a named failure, so reaching the line below means it held.
if [ "$SELFTEST" -eq 1 ]; then
    roster_loop_self_test
    check_stdin_self_test
    gate_git_reads_self_test
    tree_wide_self_test
    echo "gate.sh: roster self-test ok — a check that reads stdin cannot truncate the roster, \
every check is handed an empty stdin (inside the roster loop and out), a truncation by any \
other route is refused by count, a child's git reads survive a foreign-owned checkout, and \
a tree-wide pin that reports no result is refused, and a bin pin runs under the binary's cargo name, \
and a prose line declares no pin"
    exit 0
fi

# --- handed edit level (begin) ---
# THE HANDED EDIT LEVEL IS THE PRE-FLIGHT'S, AND NOBODY ELSE'S (backlog
# 934ccad1). A gate's launcher hands the instance's edit level to the
# pod as BOSS_EDIT_LEVEL_ANSWER, for one reader: the pre-flight lint
# a-car-stays-under-the-edit-level. Left exported it reaches every
# check this script runs - the test suites among them, which run that
# same lint against stub registries and would be answered by the pod
# instead of by their stub (the class gate-run 5d576fba went red on,
# through the runner's own variable). So it is taken out of this
# script's environment here, before any check runs, and put back for
# the pre-flight alone (`local -x`, the first line of run_preflight).
GATE_EDIT_LEVEL_HANDED="${BOSS_EDIT_LEVEL_ANSWER:-}"
unset BOSS_EDIT_LEVEL_ANSWER
# --- handed edit level (end) ---

# A PRE-FLIGHT HAS NO LAUNCHER, SO IT ASKS THE DOOR (backlog 37742794,
# R2). With nothing handed, a-car-stays-under-the-edit-level read
# GET /api/tenant/edit-level itself, with no machine token, from the
# dev container: 15 would-refuse facts in the 24 h to
# 2026-10-09T05:30Z and 7 more from the dev pod between 06:00Z and
# 13:48Z. Each keeps the machine gate's clean window dirty, so the
# enforce flip cannot read clean, and under enforce each is refused.
# That container already holds the token for its doors
# (infra/dev/machine-token-dir), so the pre-flight asks the door —
# `boss-api`, which stamps it — ONCE, and hands the answer the way a
# launcher does. Only when every one of these holds:
#   - a pre-flight mode (--quick, --lint). The gate proper runs a car's
#     branch and is handed its level by its launcher, never a door;
#   - nothing was handed already;
#   - the roster carries the lint that reads the level;
#   - BOSS_JOBS_URL and BOSS_ESTATE are both unset. A run that names
#     its own instance (a stub, a test, another host) or declares its
#     estate state is answered by the lint as before: the door stamps
#     loopback, and a pre-flight never sends the token to an address a
#     caller chose;
#   - a `boss-api` is on PATH.
# The door waits out a roll for the lint's own sixty seconds unless the
# operator set BOSS_SOR_WAIT_SECONDS. A door that refuses, or answers
# anything but the edit-level object (gate.rs `handable_edit_level`'s
# shape), hands NOTHING, says so, and the lint reads the level itself
# as it always did — so this can save a request and never pass a car:
# a handed answer is judged exactly as a read one.
# Pinned by a_preflight_reads_the_edit_level_through_the_door.rs.
DOOR_EDIT_LEVEL=""
edit_level_through_the_door() {
    local roster=$1 err answer status
    DOOR_EDIT_LEVEL=""
    { [ "$QUICK" -eq 1 ] || [ "$LINT" -eq 1 ]; } || return 1
    [ -z "$GATE_EDIT_LEVEL_HANDED" ] || return 1
    case "$roster" in *" infra/lint/a-car-stays-under-the-edit-level.sh"*) ;; *) return 1 ;; esac
    [ -z "${BOSS_JOBS_URL:-}" ] && [ -z "${BOSS_ESTATE:-}" ] || return 1
    command -v boss-api >/dev/null 2>&1 || return 1
    command -v jq >/dev/null 2>&1 || return 1
    err=$(mktemp) || return 1
    answer=$(BOSS_SOR_WAIT_SECONDS="${BOSS_SOR_WAIT_SECONDS:-60}" boss-api GET /api/tenant/edit-level 2>"$err" </dev/null)
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "pre-flight: the door (boss-api) could not read the instance's edit level (exit ${status}); the lint reads it itself, without a token:"
        sed 's/^/  /' "$err"
        rm -f "$err"
        return 1
    fi
    rm -f "$err"
    # The answer jq PRINTS, not its exit code: over an empty body jq-1.6
    # exits 0 (backlog d96e38ab), and silence prints nothing here. Two
    # documents print two lines, which is not one `true` either.
    if [ "$(printf '%s' "$answer" | jq -c 'type == "object" and has("edit_level")' 2>/dev/null)" != true ]; then
        echo "pre-flight: the door (boss-api) answered something that is not the edit-level object; handing nothing, and the lint reads it itself, without a token"
        return 1
    fi
    DOOR_EDIT_LEVEL=$answer
    echo "pre-flight: the instance's edit level was read through the door (boss-api, which presents this container's machine token) and is handed to a-car-stays-under-the-edit-level, which sends no request of its own"
}

run_preflight() {
    if [ -n "$GATE_EDIT_LEVEL_HANDED" ]; then local -x BOSS_EDIT_LEVEL_ANSWER="$GATE_EDIT_LEVEL_HANDED"; fi
    roster_loop_self_test
    check_stdin_self_test
    gate_git_reads_self_test
    tree_wide_self_test
    check "fmt" cargo fmt -- --check
    local roster
    if ! roster=$(preflight_roster); then
        echo "GATE FAIL: preflight-roster" >&2
        FAILED+=("preflight-roster")
        RAN+=("preflight-roster:fail:0")
        return
    fi
    # Say what is NOT asked before asking the rest, the way the first
    # lint says what the workspace cannot cover: a reader of a clean
    # pre-flight should not have to open the directory to learn which
    # lints declared themselves out of it.
    echo "pre-flight: not run here, by their own headers: $(consist_exclusions | cut -f1 | sed 's|.*/||; s/\.sh$//' | tr '\n' ' ')"
    # And how it will be asked: a reader of a slow or strange log should
    # not have to open this file to learn that the lints ran at once.
    local lane t0
    # shellcheck disable=SC2046 # one path per line, none with a space
    lane=$(serial_lane $(printf '%s\n' "$roster" | cut -d' ' -f2) | cut -f1 | sed 's|.*/||; s/\.sh$//' | tr '\n' ' ')
    echo "pre-flight: $(printf '%s\n' "$roster" | grep -c '[^[:space:]]') lints, ${GATE_LINT_JOBS} at a time; one at a time beside them, by their own headers: ${lane:-(none)}"
    # The poll `check` takes before every phase, taken ONCE for the whole
    # pool: every lint in it starts before the first one is replayed, so
    # this is the last reading taken before they run.
    require_headroom "to continue before the lint roster"
    # The door's answer, for a pre-flight that was handed none (above).
    if edit_level_through_the_door "$roster"; then local -x BOSS_EDIT_LEVEL_ANSWER="$DOOR_EDIT_LEVEL"; fi
    # A truncated roster is a FAILED check, not a quiet shortfall: the
    # receipt has to carry the fact that the gate did not ask everything
    # it claims to ask. `check_lint`, not `check`: a lint's exit 3 is a
    # refusal, and only the roster speaks that vocabulary.
    t0=$SECONDS
    local first=${#RAN[@]} entry slowest
    if ! run_roster "$roster" check_lint; then
        FAILED+=("preflight-roster-complete")
        RAN+=("preflight-roster-complete:fail:0")
    fi
    # The wall-clock and the three lints that set it: with the roster
    # running at once, the slowest lint IS the roster's floor, so a slow
    # pre-flight names its own cause instead of sending a reader to time
    # ninety lints by hand (which is how backlog dc5b6302 was measured).
    slowest=$(for entry in "${RAN[@]:first}"; do
        printf '%s %s\n' "$(ran_secs "$entry")" "$(ran_name "$entry")"
    done | sort -rn | awk 'NR <= 3 { printf "%s%s (%ss)", sep, $2, $1; sep = ", " }')
    echo "pre-flight: the lint roster took $((SECONDS - t0))s wall-clock; slowest: ${slowest:-(none)}"
}

# THE PRE-FLIGHT CERTIFIES ONLY A TREE ITS LINTS CAN READ.
#
# Every git-based lint — `pattern_scan`, `git_answer … ls-files`, `git
# grep` — reads the INDEX. An untracked file is not in it, so a dirty
# tree with a NEW file is clean here and red at the gate, which checks
# out the pushed commit where the file IS tracked. MEASURED 2026-09-18
# (backlog a5efc919): the H12 builder's `--quick` said clean, and gate
# a3b26113 went red on `the-estate-address-lives-once` over a manifest
# the pre-flight had never been able to see.
#
# ONE refusal here, not `--others` taught to every reader: the readers
# are many (lib/pattern-scan.sh, lib/git-answer.sh, no-secrets's own
# `ls-files -z`, and the lints nobody has written yet), the refusal is
# one place, and a builder has to `git add` the file before committing
# anyway — this only moves that step in front of the read that depends
# on it. The roots the lints scan are the WHOLE tree (`no-secrets` and
# `the-estate-address-lives-once` read every tracked path), so the
# question is exactly `git ls-files --others --exclude-standard`: a
# tracked-but-modified file is read from the working copy and is fine;
# an ignored file never reaches the gate workspace either and is fine.
#
# A REFUSAL, not a failed check (exit 2, the disk floor's shape): the
# lints did not run, so there is no verdict on the branch to record.
# ONLY the pre-flight modes ask it: the runner's workspace is a fresh
# checkout of the pushed sha, and `--auto` is exercised on scratch trees
# that carry untracked files by design (gate_sh.rs `auto_scope_of`).
# Pinned by boss-testing's
# a_quick_preflight_refuses_an_untracked_file.rs, which runs THIS
# script against synthetic trees.
# One path, for a person to read: as spelled, unless it holds a control
# character that would break the line it is printed on — then in bash's
# `$'…'` quoting, so a file whose name is a newline is still a visible
# line rather than a blank one (review d0d0a78d R2).
gate_show_path() {
    case "$1" in
        *[[:cntrl:]]*) printf '%q' "$1" ;;
        *) printf '%s' "$1" ;;
    esac
}

refuse_untracked_files() {
    local listing errors status name
    local -a untracked=()
    # `-z`, so a path git would quote is listed as spelled (review
    # 93d22fbe R1). The NUL list goes to a FILE and is read name by name,
    # never through a substitution (review d0d0a78d R2): a substitution
    # strips trailing newlines, so an untracked file whose whole name is
    # a newline became an empty list and this refusal waved it through.
    listing=$(mktemp) || {
        echo "gate: cannot make a temp file to list untracked files in — refusing rather than certifying a tree the lints may not have read." >&2
        GATE_REFUSAL="no temp file for the untracked listing"
        write_receipt "refused"
        exit 2
    }
    errors=$(git ls-files -z --others --exclude-standard 2>&1 >"$listing")
    status=$?
    if [ "$status" -ne 0 ]; then
        rm -f "$listing"
        echo "gate: cannot tell which files are untracked (git ls-files exited ${status}: ${errors}) — refusing rather than certifying a tree the lints may not have read." >&2
        GATE_REFUSAL="git ls-files --others exited ${status}"
        write_receipt "refused"
        exit 2
    fi
    while IFS= read -r -d '' name; do untracked+=("$name"); done <"$listing"
    rm -f "$listing"
    [ "${#untracked[@]}" -gt 0 ] || return 0
    echo "gate: the tree holds untracked files the lints cannot see. Refusing to certify it." >&2
    for name in "${untracked[@]}"; do printf '  %s\n' "$(gate_show_path "$name")"; done >&2
    echo "  Every git-based lint reads the index, so an untracked file is clean here and" >&2
    echo "  red at the gate, which checks out the pushed commit (backlog a5efc919)." >&2
    echo "  remediation: git add <file>   # the gate will read it once it is tracked" >&2
    echo "            or add it to .gitignore, if it is scratch that must never ship" >&2
    GATE_REFUSAL="${#untracked[@]} untracked file(s) the lints cannot read"
    write_receipt "refused"
    exit 2
}

# THE PRE-FLIGHT VOUCHES FOR THIS TREE; THE GATE READS THE PUSHED COMMIT.
#
# The other half of the refusal above. `refuse_untracked_files` covers
# the file git cannot see at all, and every word of its reasoning — "an
# untracked file is clean here and red at the gate, which checks out the
# pushed commit" — applies to a file git CAN see and reads differently
# from HEAD. The lints read the WORKING COPY of a tracked path, so they
# are right about this tree and say nothing about the commit that gets
# gated.
#
# MEASURED 2026-09-21 (backlog 87454e54, gate-run 9e02228b), and it cost
# a gate. Resolving a rerail, a builder ran `cherry-pick --continue`
# (which commits), then `cargo fmt --all`, then `--lint` (clean), then
# `git push`: the fmt had moved one mis-indented closing brace and was
# never committed, so the push carried the PRE-fmt commit. The gate went
# red on `fmt`, and on `no-employee-id-literal` — the brace was where
# that lint reads the `cfg(test)` region to end, so a literal inside a
# test module read as production code. One whitespace character, two
# failed checks, neither of them about the change.
#
# A WARNING, NOT A REFUSAL, unlike the untracked case: running the
# pre-flight mid-edit to see whether the lints are happy is the normal
# builder loop, and refusing that would break it. What must not happen
# silently is pre-flight -> push with edits in between. So the note
# rides beside the verdict — named files, and what the gate will read
# instead — and the builder decides. Pinned by boss-testing's
# a_preflight_says_which_files_the_gate_will_not_read.rs, which runs
# THIS script against synthetic trees.
note_uncommitted_modifications() {
    local listing errors status code name
    local -a modified=()
    # `git diff HEAD` rather than a bare `git diff`: a staged edit is
    # still not in the commit the push carries, and `git add` without a
    # commit is the other half of the same slip.
    # `-z` emits `<status>NUL<path>NUL` and never quotes the path
    # (review 93d22fbe R1). Each pair is read off the NULs, never off
    # lines (review d0d0a78d R2): a name holding a newline was two
    # lines, so `paste - -` paired the status with half the name and
    # the next file with the other half, and one edit counted as two.
    if ! listing=$(mktemp); then
        echo "pre-flight: cannot make a temp file to compare this tree with HEAD" >&2
        echo "pre-flight: the gate reads the PUSHED commit, so commit before you push." >&2
        return 0
    fi
    errors=$(git diff --no-renames -z --name-status HEAD 2>&1 >"$listing")
    status=$?
    if [ "$status" -ne 0 ]; then
        rm -f "$listing"
        # Not fatal — this is a warning, and a pre-flight that cannot
        # compare to HEAD still ran its lints. Said out loud rather than
        # swallowed, because silence here is the defect above.
        echo "pre-flight: cannot tell how this tree differs from HEAD (git diff exited ${status}: ${errors})" >&2
        echo "pre-flight: the gate reads the PUSHED commit, so commit before you push." >&2
        return 0
    fi
    while IFS= read -r -d '' code && IFS= read -r -d '' name; do
        modified+=("${code}"$'\t'"$(gate_show_path "$name")")
    done <"$listing"
    rm -f "$listing"
    [ "${#modified[@]}" -gt 0 ] || return 0
    echo "pre-flight: ${#modified[@]} tracked file(s) here differ from HEAD, and the gate reads the PUSHED commit:"
    printf '  %s\n' "${modified[@]}"
    echo "  The lints above read the working copy, so this verdict is about THIS tree."
    echo "  remediation: commit before you push — an edit made after the pre-flight is"
    echo "            judged by the gate and vouched for by nobody (backlog 87454e54)."
}

# `--quick` stops here. It is a PRE-FLIGHT, not a gate, and says so:
# nothing compiles, so it cannot see a clippy error, a failing test or a
# broken build. Its whole claim is "you will not lose a gate to a lint
# or a formatting slip", which is the class of red it is answering.
if [ "$QUICK" -eq 1 ]; then
    refuse_untracked_files
    run_preflight
    echo ""
    note_uncommitted_modifications
    if [ "${#FAILED[@]}" -gt 0 ]; then
        gh_annotate_rest
        echo "pre-flight: ${#FAILED[@]} check(s) failed: ${FAILED[*]}" >&2
        echo "pre-flight: fix these before spending a gate on them." >&2
        exit 1
    fi
    if [ "${#CANNOT_READ[@]}" -gt 0 ]; then
        # Never a bare `clean` here: the count is the claim's honest
        # edge, and the WARNING lines above name each lint and why.
        echo "pre-flight: clean except ${#CANNOT_READ[@]} lint(s) that could not read the registry: ${CANNOT_READ[*]}"
        echo "pre-flight: no build ran, so this is NOT a gate; the gate runs those lints itself."
        echo "pre-flight: clippy, build and the test suites are still unproven — infra/gate.sh --lint proves clippy in seconds."
        exit 0
    fi
    echo "pre-flight: clean — no build ran, so this is NOT a gate."
    echo "pre-flight: clippy, build and the test suites are still unproven — infra/gate.sh --lint proves clippy in seconds."
    exit 0
fi

# ---------------------------------------------------------------------
# --lints <paths>: the dock's LINT DELTA (backlog ce60b5c6; design
# 7c4024d8 Q2)
# ---------------------------------------------------------------------
# A parked car's green ran the checks its BASE had. When main changes
# only lints a bare tree can run, the dock classes the car lint-only
# (crates/orchestrators/boss-cli/src/train/dock_regate.rs) and, rather
# than a full re-gate — a median 41 minutes, twelve of them on
# 2026-11-19, every one green — files this: MAIN's copy of each named
# lint, run over the car's head MERGED WITH MAIN, and nothing else.
#
# MAIN FIRST, THEN THE CAR. The merge is checked out at origin/main and
# takes the car as its second parent, so a lint resolving its baseline as
# `merge-base(origin/main, HEAD)` reads the car's own diff — the way the
# consist check reads a train's. In a worktree of its own, so HEAD — the
# head the receipt vouches for, and the one the dock's `lint_delta` keys
# on — is the car's, untouched.
#
# A REFUSAL for what the launcher asked wrongly (a path of the wrong
# shape, a lint main does not hold, no origin/main to merge): nothing
# about the car was judged. A RED for a merge that conflicts — no lint
# can read the tree that would board — and for any lint that fails.
LINTS_JSON=""
lint_delta_refuse() { # <why>
    GATE_REFUSAL="--lints: $1"
    echo "gate.sh: $GATE_REFUSAL" >&2
    write_receipt "refused"
    exit 2
}

run_lint_delta() { # <comma-separated infra/lint/<name>.sh paths>
    local list="$1" path main head merged merge roster="" ran="" sha nl=$'\n'
    local -a paths=()
    IFS=',' read -r -a paths <<< "$list"
    [ "${#paths[@]}" -gt 0 ] || lint_delta_refuse "names no lint"
    for path in "${paths[@]}"; do
        case "$path" in
            infra/lint/*/*|*[!A-Za-z0-9._/-]*|infra/lint/.*) lint_delta_refuse "$path is not a top-level infra/lint/<name>.sh" ;;
            infra/lint/?*.sh) ;;
            *) lint_delta_refuse "$path is not a top-level infra/lint/<name>.sh" ;;
        esac
    done
    main="$(git rev-parse --verify -q 'refs/remotes/origin/main^{commit}')" \
        || lint_delta_refuse "no origin/main in this clone to merge the car with"
    head="$(git rev-parse --verify HEAD)" || lint_delta_refuse "HEAD is not a commit"
    for path in "${paths[@]}"; do
        git cat-file -e "${main}:${path}" 2>/dev/null \
            || lint_delta_refuse "${path} is not a lint main (${main:0:12}) holds"
    done
    merged="$(mktemp -d)" || lint_delta_refuse "no temp dir for the merged tree"
    rmdir "$merged"
    if ! git worktree add -q --detach "$merged" "$main"; then
        rm -rf "$merged"
        lint_delta_refuse "could not check out main (${main:0:12}) beside the car"
    fi
    # shellcheck disable=SC2064 # the path is fixed now
    trap "git -C '$GATE_REPO_ROOT' worktree remove --force '$merged' >/dev/null 2>&1 || rm -rf '$merged'" EXIT
    echo "lint delta: ${#paths[@]} lint(s) from main ${main:0:12}, over ${head:0:12} merged into it"
    if ! git -C "$merged" -c user.name='boss gate' -c user.email='gate@boss.invalid' \
            -c commit.gpgsign=false merge -q --no-ff --no-edit "$head"; then
        echo "GATE FAIL: lints-merge — ${head:0:12} does not merge into main ${main:0:12}; no lint can read the tree that would board" >&2
        FAILED+=("lints-merge")
        RAN+=("lints-merge:fail:0")
        LINTS_JSON="\"lints\": {\"main\": \"${main}\", \"merge\": null, \"ran\": []},"
        return 0
    fi
    merge="$(git -C "$merged" rev-parse HEAD)"
    for path in "${paths[@]}"; do
        roster="${roster}$(basename "$path" .sh) ${path}${nl}"
        sha="$(sha256sum "$merged/$path" | cut -d' ' -f1)"
        ran="${ran:+${ran}, }{\"path\": \"${path}\", \"sha256\": \"${sha}\"}"
    done
    LINTS_JSON="\"lints\": {\"main\": \"${main}\", \"merge\": \"${merge}\", \"ran\": [${ran}]},"
    # The merged tree's git reads must survive the runner's uid the way the
    # gated tree's do (`gate_git_reads_self_test`): a refused read inside a
    # lint ends `|| true` and reports clean on a tree it never read.
    export "GIT_CONFIG_KEY_${GIT_CONFIG_COUNT}=safe.directory"
    export "GIT_CONFIG_VALUE_${GIT_CONFIG_COUNT}=${merged}"
    export GIT_CONFIG_COUNT=$((GIT_CONFIG_COUNT + 1))
    cd "$merged" || lint_delta_refuse "could not enter the merged tree"
    if ! run_roster "$roster" check_lint; then
        FAILED+=("lints-complete")
        RAN+=("lints-complete:fail:0")
    fi
    cd "$GATE_REPO_ROOT" || exit 2
    git worktree remove --force "$merged" >/dev/null 2>&1 || rm -rf "$merged"
    trap - EXIT
}

if [ -n "$LINTS_ONLY" ]; then
    run_lint_delta "$LINTS_ONLY"
    if [ "${#FAILED[@]}" -gt 0 ]; then
        write_receipt "failed"
        echo "gate: lint delta — ${#FAILED[@]} check(s) failed: ${FAILED[*]}" >&2
        exit 1
    fi
    write_receipt "green"
    echo "gate: lint delta green — the named lint(s) pass over this head merged with main; nothing else ran"
    exit 0
fi

# AND IT MUST NOT RUN WIDER THAN THE WORKTREE'S BUILDS (backlog
# 9ecd12ea, ask 3). In a linked worktree — a builder's on the dev pod —
# `--lint`'s workspace clippy ran at cargo's default, one job per NODE
# CPU (32 there) against a 32Gi container that every builder shares; the
# memory watch saw it hold ten clippy-drivers at once, where wt-cargo
# allows four. The helper bounds it to wt-cargo's width and says so; a
# main checkout (the gate runner, CI) keeps its full width. A missing
# bound is refused, as wt-cargo refuses one.
#
# HERE, below the listings and `--quick`, above every cargo that
# compiles (backlog 9f7ee428, from review 9612e118 of car d7b90451). It
# sat at the top of the script until then, above the listings dispatch
# whose rule (13700f6f) is that a listing answers before every refusal:
# `--roster` in a linked worktree printed a width no cargo would use,
# and with pod-build.env missing it refused the question. `--lint`'s
# clippy and tree-wide pins and every gate phase below this line are the
# cargo it bounds; `cargo metadata` above reads a manifest and compiles
# nothing. A refusal here is the disk floor's shape — an infrastructure
# refusal on the receipt, never a verdict on the branch.
if ! wt_bound_build_jobs; then
    GATE_REFUSAL="no cargo bound for this linked worktree (infra/dev/pod-build.env; backlog 9ecd12ea)"
    write_receipt "refused"
    exit 2
fi

# `--lint` is `--quick` plus the one compiled check that pays for
# itself. It exists because of a measured waste: on 2026-08-28 a car
# went red on `clippy` alone, costing a gate and a re-gate — about 22
# minutes of cluster time — for two unused imports. The pre-flight had
# passed and was right to: it says in its own output that clippy is
# still unproven.
#
# David, 2026-08-28: "Inherent slowness is fine. That just incentivizes
# us to squeeze out errors around those steps to ensure they are never
# wasted." A gate takes ~11 minutes and train CI ~15; a scoped clippy
# takes seconds on a warm tree. Trading the second for the first is the
# whole argument.
#
# WORKSPACE TARGETS, INCLUDING DEPENDENTS (4669e9d7, design caa2acc9).
# A new core field can break a literal in another crate's test without
# breaking the core crate itself. Clippy must compile that consumer,
# both here and at the car gate; build and test remain scoped there.
# The path map still decides whether anything needs to compile: a
# docs, infra or apps change mapping to no crate skips clippy and says
# so. No separate workspace `cargo check` repeats this compilation.
#
# STILL NOT A GATE. The build and the test suites remain unproven, and
# a DB-backed test cannot run here at all. This narrows the red-gate
# classes by one; it does not replace the gate.
#
# THE SCOPE SELF-TEST RUNS HERE TOO, first, because it is the gate's
# first act on `--auto` and needs no build. Until 2026-09-23 it ran only
# on the gate's own paths, so a stale case in it passed `--lint` twice
# and then red gate-run 1f412b9e before any check ran, leaving no
# receipt (backlog d8637703). It exits 2 naming the case, as the gate
# does — and ahead of `crates_from_paths`, the map it checks, because
# the clippy scope below is derived from that map.
#
# ONLY WHERE THERE IS A WORKSPACE for the map to name. The self-test
# checks its cases against this tree's crates and `cargo metadata`, so on
# a tree with no Cargo.toml — the synthetic trees boss-testing drives
# this script in — every case fails for want of a crate, not for a stale
# map. It says so rather than skipping in silence; the repo always has
# one, so here the check always runs.
# apps/web's unit suite for `--lint`, the gate's own `web unit` command,
# after the gate's own `web install`, verbatim (backlog cc02d175). The
# first form refused a tree with no node_modules and named wt-web, and a
# fresh build worker has none, so every builder's FIRST pre-flight failed
# at its last check and was run again whole: ~36 minutes a builder, run
# 7a5fd426. The install answers for the lockfile this tree carries, as
# the gate's does, and costs ~128 ms warm (wt-web's own measurement). It
# is not wt-web: under dev isolation that door execs into the controller,
# and it proves Playwright, which the unit suite does not need. A failed
# install is still a failed check, named by its cause — lockfile drift
# reds the gate too — and no unit test runs over it.
#
# THE COMMAND IS READ OFF THE GATE'S OWN `web install` LINE, never spelled
# here a second time (CLAUDE.md §9a). A second spelling broke
# the_gate_builds_the_web_app_once (backlog efd7f75c: the install runs
# once, as a timed check) on this car's first pre-flight, and would drift
# from the gate's the next time either changed.
#
# IT SAYS THE MACHINE IS LOADED, as the gate-runner does. A builder's
# worker shares its node with other builds, and the unscaled 30 s a test
# ended two pre-flights red on 2026-12-30 with nothing failed in them
# (backlog d58b1b29). A test that hangs still ends red, later. A caller
# that states the load itself, as 0 or as empty, is taken at its word:
# only a name nobody set reads as loaded.
preflight_web_unit() {
    local install
    install=$(sed -n "s/^check \"web install\" bash -c '\(.*\)'\$/\1/p" "${BASH_SOURCE[0]}")
    if [ -z "$install" ]; then
        echo "pre-flight: cannot read the gate's own web install command off its check line in ${BASH_SOURCE[0]}, so the web unit tests did not run" >&2
        return 1
    fi
    bash -c "$install" || {
        echo "pre-flight: the gate's frozen web install failed in apps/web (output above), so the web unit tests did not run" >&2
        return 1
    }
    (cd apps/web && BOSS_WEB_GATE_LOAD="${BOSS_WEB_GATE_LOAD-1}" bun run test:unit)
}

if [ "$LINT" -eq 1 ]; then
    if [ -f Cargo.toml ]; then
        scope_self_test
    else
        echo "pre-flight: no Cargo.toml here — no workspace for the scope self-test to check the path map against"
    fi
    refuse_untracked_files
    run_preflight
    # A RED AT THE CHEAP CHECKS STOPS HERE (backlog 51555fc4). fmt and the
    # lint roster — every build-free lint, the wording and vocabulary ones
    # among them — answer in two or three minutes; what follows takes
    # twenty to thirty. Measured on car 4's repair (run 4d5fc254,
    # 2026-12-11): pre-flight 1 logged `GATE FAIL: factory-vocabulary`
    # 1m51s in, then ran clippy (4m03s), the tree-wide pins (9m20s), the
    # crate pins, the reader tests (15m02s) and the web unit suite before
    # exiting 1 at 31m54s; its only other red was the tree-wide pin on the
    # same word. A red here is the builder's to fix whatever the compiled
    # checks would say, and the fix is a commit the next run judges whole,
    # so running them on a tree already known red buys nothing. `check`
    # still runs every check of the stage it is in; only the next stage
    # waits. A roster that passes runs exactly what it ran before, and the
    # gate proper is untouched: it still runs everything.
    if [ "${#FAILED[@]}" -gt 0 ]; then
        echo ""
        note_uncommitted_modifications
        gh_annotate_rest
        echo "pre-flight: ${#FAILED[@]} check(s) failed: ${FAILED[*]}" >&2
        echo "pre-flight: stopped after fmt and the lint roster — clippy, the pre-flight pins, the crate pins, the reader tests and the web unit suite did NOT run and are still owed; fix these and run it again." >&2
        exit 1
    fi
    LINT_CRATES=$(crates_from_paths)
    # NO BASE IS NOT "NO CHANGE" (backlog d472aeaf). Without a merge-base
    # against the trunk the car's commits are unknowable, so an empty map
    # says nothing about whether anything compiles: run the workspace
    # clippy and name the ref, rather than skip it on a guess.
    LINT_NO_BASE=0
    branch_base >/dev/null || LINT_NO_BASE=1
    if [ "$LINT_NO_BASE" -eq 1 ]; then
        echo ""
        echo "pre-flight: cannot find this branch's base against the trunk (${AUTO_TRUNK:-<no trunk ref found>}) — its commits are unknown, so clippy runs on the whole workspace (set BOSS_GATE_TRUNK to the trunk ref to scope it)"
    fi
    if [ -n "$LINT_CRATES" ] || [ "$LINT_NO_BASE" -eq 1 ]; then
        lint_scope="${LINT_CRATES//$'\n'/ }"
        # THE CRATES THE CHANGE IMPLIES, NOT THEIR DEPENDENTS (backlog
        # 46e496d6). The whole workspace was the scope until 2026-12-29,
        # for the literal a core-type edit breaks in another crate
        # (4669e9d7). Read over 595 pre-flight logs of ten days: clippy
        # went red 21 times, all 21 in a crate the change itself touched
        # and none in a dependent alone, at a median 316 s a run. The
        # gate still runs the whole workspace. With no base, or a changed
        # root Cargo.toml (every crate's lints and dependencies), no
        # narrower scope is known, so the workspace is checked here too.
        #
        # --no-deps, because clippy denies warnings in every workspace crate
        # it compiles, and a dependency compiled with only the features this
        # selection turns on has unused items: boss-testing alone builds
        # boss-jobs without `postgres` and failed on 16 (backlog e21561d4).
        LINT_CLIPPY=(--no-deps)
        for cl_crate in $LINT_CRATES; do LINT_CLIPPY+=(-p "$cl_crate"); done
        cl_changed=$(changed_paths) || { echo "gate: cannot read paths for pre-flight clippy" >&2; exit 1; }
        if [ "$LINT_NO_BASE" -eq 1 ] || printf '%s\n' "$cl_changed" | grep -qxF Cargo.toml; then
            LINT_CLIPPY=(--workspace)
        fi
        echo ""
        if [ "${LINT_CLIPPY[0]}" = --workspace ]; then
            echo "pre-flight: workspace clippy (${lint_scope:-no base to scope from})"
        else
            echo "pre-flight: clippy on ${lint_scope} — the crates that depend on them are the gate's"
        fi
        # The gate's flags, over a narrower set.
        #
        # --all-targets, not --tests (backlog 7e535a67, 2026-09-27):
        # --tests checks a bin only as a test harness, where
        # dev-dependencies resolve, so a bin missing a NORMAL dependency
        # passed clippy and failed the build. --all-targets also checks
        # lib and bins in their normal cfg; on a warm tree it cost the
        # same within noise (boss-jobs after a lib.rs touch, 16-20 s
        # either way). The pin is clippy_checks_every_target_the_build_compiles.
        check "clippy" cargo clippy "${LINT_CLIPPY[@]}" --all-features --all-targets -- -D warnings
    else
        echo ""
        echo "pre-flight: no crate implied by the tree — skipping clippy (nothing to compile)"
    fi
    # THE PRE-FLIGHT PINS: the tree-wide pins that catch builders, and no
    # others (backlog 46e496d6). Every tree-wide pin ran here from
    # 2f0c722a until 2026-12-29, when 111 of them took a median 415 s to
    # run and most of a 470 s build to compile, and the gate then ran
    # them all again. Read over the 595 pre-flight logs of ten days, 21
    # runs went red on one, and a handful of source scans were most of
    # that. Each of those says so in its own header, beside its
    # `tree-wide pin` line, with a `//! pre-flight pin` line; no list of
    # them lives here (§9a). The rest stay the gate's, which runs every
    # tree-wide pin at every scope, and the count left to it is printed.
    # They are read-only scans and open no test database — held so by
    # the_preflight_runs_the_tree_wide_pins.rs — so this stays safe on a
    # pod whose 127.0.0.1 may be a forward to production.
    PREFLIGHT_PINS=()
    pp_left=0
    tw_records=$(tree_wide_pins) || { echo "gate: cannot resolve integration pin membership" >&2; exit 1; }
    pp_declared=" $(preflight_pin_files | tr '\n' ' ')"
    while read -r tw_crate tw_sel tw_test; do
        [ -n "$tw_crate" ] || continue
        case "${tw_sel}${pp_declared}" in
            test:*" ${tw_crate}/${tw_test} "*) PREFLIGHT_PINS+=("${tw_crate} ${tw_sel} ${tw_test}") ;;
            *) pp_left=$((pp_left + 1)) ;;
        esac
    done <<< "$tw_records"
    # AND THE IMPLIED CRATES' CRATE PINS (backlog e2d091f7). The gate's
    # scoped `cargo test -p` runs every test of the crates this tree
    # implies; the `// crate pin` ones (see `crate_pins`) read only their
    # own crate's source and answer here in seconds, warm, with no
    # database. Bounded to the crates the map named — every crate when
    # there is no base to scope from, as clippy is — and named, so a
    # builder reads which in-crate pins ran and that the rest of each
    # crate's suite is still the gate's.
    CRATE_PINS=()
    if [ "$LINT_NO_BASE" -eq 1 ]; then
        cp_crates=$(printf '%s\n' crates/*/*/src | cut -d/ -f3)
    else
        cp_changed=$(changed_paths) || { echo "gate: cannot read paths for pre-flight crate pins" >&2; exit 1; }
        cp_source_crates=$(start_source_pin_crates "$cp_changed") || { echo "gate: cannot read bounded START sources for pre-flight crate pins" >&2; exit 1; }
        cp_crates=$(printf '%s\n' "$LINT_CRATES" "$cp_source_crates" | sort -u)
    fi
    # shellcheck disable=SC2086 # crate names are words by construction
    cp_records=$(crate_pins $cp_crates) || { echo "gate: cannot resolve crate pin membership" >&2; exit 1; }
    while read -r cp_crate cp_sel cp_test; do
        [ -n "$cp_crate" ] && CRATE_PINS+=("${cp_crate} ${cp_sel} ${cp_test}")
    done <<< "$cp_records"
    # THE TESTS THAT READ A CHANGED FILE (backlog 136d6b5b; see
    # `reader_tests`). A pin above is run because it declared itself; a
    # reader is run because the literal naming the changed file sits in
    # it. Neither is the crate's whole suite. A reader already run above
    # as a pin is not run twice, and one that opens a test database, or
    # that the map cannot place, is NAMED as still the gate's — a read
    # left out in silence is how all three reds of 2026-11-20 got by.
    READERS=()
    rd_rows=$(reader_tests) || { echo "gate: cannot derive the tests that read the changed files" >&2; exit 1; }
    rd_held=""
    rd_unplaced=""
    rd_unread=""
    while read -r rd_kind rd_a rd_b rd_c rd_d; do
        case "$rd_kind" in
            run)
                rd_rec="${rd_a} ${rd_b} ${rd_c}"
                case $'\n'"$(printf '%s\n' ${PREFLIGHT_PINS[@]+"${PREFLIGHT_PINS[@]}"} ${CRATE_PINS[@]+"${CRATE_PINS[@]}"})"$'\n' in
                    *$'\n'"${rd_rec}"$'\n'*) ;;
                    *) READERS+=("$rd_rec") ;;
                esac
                ;;
            db) rd_held+="${rd_held:+, }${rd_c} (${rd_a} ${rd_b}, ${rd_d})" ;;
            unplaced) rd_unplaced+="${rd_unplaced:+, }${rd_a}" ;;
            unread) rd_unread+="${rd_unread:+, }${rd_a} (${rd_b} declares ${rd_c})" ;;
        esac
    done <<< "$rd_rows"
    # ONE BUILD, THEN THE THREE SETS RUN OUT OF IT (backlog 0ce148fc; see
    # ONE BUILD at `run_tree_wide_pins`). Its own check, so a target that
    # does not compile is named as the build's failure and timed as the
    # build's time.
    if [ $((${#PREFLIGHT_PINS[@]} + ${#CRATE_PINS[@]} + ${#READERS[@]})) -gt 0 ]; then
        PIN_LISTING=$(mktemp) || { echo "gate: cannot make a temp file for the pin build's target list" >&2; exit 1; }
        echo ""
        PIN_BUILD_JOBS=$(wt_test_build_jobs "${CARGO_BUILD_JOBS:-}")
        check "pin build" run_pin_build ${PREFLIGHT_PINS[@]+"${PREFLIGHT_PINS[@]}"}
        # Red, it is no build to share: each set below builds its own.
        if [ "$CHECK_STATUS" -ne 0 ]; then rm -f "$PIN_LISTING"; PIN_LISTING=""; fi
    fi
    if [ $((${#PREFLIGHT_PINS[@]} + pp_left)) -gt 0 ]; then
        echo ""
        echo "pre-flight: ${#PREFLIGHT_PINS[@]} pre-flight pin(s); the other ${pp_left} tree-wide pin(s) did NOT run and are the gate's"
    fi
    if [ "${#PREFLIGHT_PINS[@]}" -gt 0 ]; then
        check "pre-flight pins" run_preflight_pins
    fi
    if [ "${#CRATE_PINS[@]}" -gt 0 ]; then
        cp_in=$(printf '%s\n' "${CRATE_PINS[@]}" | cut -d' ' -f1 | sort -u | tr '\n' ' ')
        cp_names=$(printf '%s\n' "${CRATE_PINS[@]}" | cut -d' ' -f3 | tr '\n' ' ')
        echo ""
        echo "pre-flight: ${#CRATE_PINS[@]} crate pin(s) in ${cp_in% }: ${cp_names% } — the rest of each crate's tests is still the gate's"
        check "crate pins" run_crate_pins
    elif [ -n "$LINT_CRATES" ]; then
        echo ""
        echo "pre-flight: no crate pin declared in ${lint_scope} — every test of those crates is still the gate's"
    fi
    if [ "${#READERS[@]}" -gt 0 ]; then
        rd_names=$(printf '%s\n' "${READERS[@]}" | cut -d' ' -f3 | tr '\n' ' ')
        echo ""
        echo "pre-flight: ${#READERS[@]} reader test(s) of the changed files: ${rd_names% }"
        check "reader tests" run_reader_tests
    fi
    [ -z "$PIN_LISTING" ] || rm -f "$PIN_LISTING"
    if [ -n "$rd_held" ]; then
        echo ""
        echo "pre-flight: reader test(s) of the changed files NOT run here, because each opens a test database in its code and on this pod 127.0.0.1 may be production — still the gate's: ${rd_held}"
    fi
    if [ -n "$rd_unread" ]; then
        echo ""
        echo "pre-flight: reader test(s) whose module tree this map cannot read — NOT run here, because a module it did not read may open a test database — still the gate's: ${rd_unread}"
    fi
    if [ -n "$rd_unplaced" ]; then
        echo ""
        echo "pre-flight: changed files are also read outside any test this map can place — still the gate's: ${rd_unplaced}"
    fi
    # THE WEB UNIT TESTS, ON EVERY TREE (backlog 136d6b5b). The gate runs
    # `web unit` whatever the car changes, because apps/web's unit files
    # read ci.yml, Rust handlers, workflow rows and seeds, so no path
    # list can say when to skip them (a244c6e7, at the check below); the
    # pre-flight therefore does not try either. Gate b9239f53 went red on
    # estate.test.ts reading a workflow row's terminals after `--lint`
    # passed; 3328 tests ran in 26 s on the dev pod. It installs first,
    # as the gate does, so a fresh worker with no node_modules runs the
    # suite rather than failing its first pre-flight (backlog cc02d175);
    # a failed install fails the check, never passing one it did not run.
    if [ -f apps/web/package.json ]; then
        echo ""
        check "web unit" preflight_web_unit
    else
        echo ""
        echo "pre-flight: no apps/web/package.json here — no web unit suite in this tree to run"
    fi
    echo ""
    note_uncommitted_modifications
    if [ "${#FAILED[@]}" -gt 0 ]; then
        gh_annotate_rest
        echo "pre-flight: ${#FAILED[@]} check(s) failed: ${FAILED[*]}" >&2
        echo "pre-flight: fix these before spending a gate on them." >&2
        exit 1
    fi
    echo "pre-flight: clean; the gate still runs clippy on dependent crates and the other tree-wide pins."
    echo "pre-flight: the build and the test suites are still unproven — this is NOT a gate."
    exit 0
fi

# The shared fixture, checked in BOTH modes and named before anything
# else. Measured across the forge's CI history on 2026-08-15 (106 runs,
# 36 trains): 79% of train reds surfaced only in `test`, the slowest
# stage, and the expensive ones were not a crate's logic failing. They
# were the shared fixture failing — the schema directory, or the TestDb
# harness itself — which reds every DB-backed crate at once.
#
# Those are exactly the breaks car mode could not see. `-p <crate>`
# answers "did I break my crate"; a fixture break belongs to everyone,
# so scoping the gate to the changed crate scoped the check away and the
# first thing to notice was a train. Running it unscoped here puts a
# fixture break in front of the agent who caused it.
if [ "$AUTO_AGENT_CLI_MODEL_ONLY" -eq 1 ]; then
    echo "gate: skipping fixture — CLI model readers require no test database"
elif [ "$AUTO_SKIP_FIXTURE" -eq 1 ]; then
    echo "gate: skipping fixture — no crate and no schema change to break it"
else
    check "fixture" cargo test -p boss-testing --features postgres --test fixture_smoke --no-fail-fast
fi

if [ "$AUTO_AGENT_CLI_MODEL_ONLY" -eq 1 ] || [ "$AUTO_RULES_ONLY" -eq 1 ]; then
    PIN_LISTING=$(mktemp) || { echo "gate: cannot make a temp file for the pin build's target list" >&2; exit 1; }
    check "pin build" run_pin_build ${TREE_WIDE[@]+"${TREE_WIDE[@]}"}
    if [ "$CHECK_STATUS" -ne 0 ]; then rm -f "$PIN_LISTING"; PIN_LISTING=""; fi
    check "reader tests" run_reader_tests
elif [ "$AUTO_LINTS_ONLY" -eq 1 ]; then
    echo "gate: skipping clippy / build / test — nothing changed implies a crate"
elif [ "${#SCOPE[@]}" -eq 0 ]; then
    # Full gate — the CI shape.
    check "clippy"  cargo clippy --workspace --all-features --all-targets -- -D warnings
    # Default-feature build: a dangling `#[cfg(feature = ...)]` rebinds
    # onto the next item and is invisible to every --all-features step
    # (see #180). One cheap build closes the class.
    check "build (default features)" cargo build --workspace
    # The tenant bundles the image ships, judged by the `boss` the
    # build above just produced (backlog fd8ee021). Out of the
    # pre-flight for the same reason as no-snapshot-arrays below —
    # the roster runs before any binary exists — and run here so the
    # exclusion is not a lint nobody runs. Before `test`: a bundle a
    # gateway would refuse to boot from is the cheaper, louder
    # verdict, and the train's assembled-tree gate runs this branch.
    check "an-image-sourced-tenant-passes-its-check" infra/lint/an-image-sourced-tenant-passes-its-check.sh
    # --no-fail-fast on EVERY cargo test here (backlog 3bef4198). Without
    # it cargo stops at the first failing test binary, and every binary
    # after it is never run: the public mirror's red on PR #246
    # (2026-09-27) had seven tests failing on the runner, the annotation
    # named one, and runner-only failures in later crates have never been
    # reached. A red run now pays for its remaining binaries; what it
    # NAMES stays capped (five annotations and a summary here, `fails`
    # and `fails_excerpt` in infra/gate-runner/run.sh, which parses the
    # whole check so an early failure is not lost under later passes).
    # Pinned by gate_sh.rs `every_cargo_test_the_gate_runs_carries_no_fail_fast`.
    #
    # TWO CHECKS, AND THE SECOND RUNS WIDE (backlog 2d234222): `test build`
    # compiles every test target, `test` runs them several binaries at a
    # time. See "The test check, in two halves" for why and how wide.
    check "test build" infra/cargo-test-wide.sh build "$TEST_WIDE_STATE" cargo test --all-features --no-fail-fast
    check "test"       infra/cargo-test-wide.sh run   "$TEST_WIDE_STATE" cargo test --all-features --no-fail-fast
    # Kept out of the pre-flight because it reads the built
    # boss-ports-list; the build above just produced it. This line was
    # missing from 2026-08-31 to 2026-09-12: the exclusion said "CI
    # builds, then runs it", CI did not, and the lint sat red on a page
    # #161 had deleted, read by nobody (spa-lists-are-generated.toml).
    check "no-snapshot-arrays" infra/lint/no-snapshot-arrays.sh
else
    if [ "$AUTO_DATA_ONLY" -eq 1 ]; then
        echo "gate: skipping clippy / build (default features) — data only, no Rust moved (see --auto above)"
    else
        check "clippy"  cargo clippy --workspace --all-features --all-targets -- -D warnings
        check "build (default features)" cargo build "${SCOPE[@]}"
    fi
    check "test build" infra/cargo-test-wide.sh build "$TEST_WIDE_STATE" cargo test "${SCOPE[@]}" --all-features --no-fail-fast
    check "test"       infra/cargo-test-wide.sh run   "$TEST_WIDE_STATE" cargo test "${SCOPE[@]}" --all-features --no-fail-fast
    # A scoped car pays for the binary only when it could have moved
    # the answer: the registry crate, or a generated copy of it.
    if changed_paths | grep -qE '^(crates/core/boss-ports/|apps/(web|simulator)/src/_generated/ports\.ts$)'; then
        check "build boss-ports-list" cargo build -p boss-ports
        check "no-snapshot-arrays" infra/lint/no-snapshot-arrays.sh
    fi
    # Likewise the tenant bundles (backlog fd8ee021): a car that edits
    # a shipped bundle, the verb that judges it, or the lint itself
    # pays for the CLI. Built by name — a bundle car's derived scope is
    # its engine crate (`examples/<t>/seeds/*` -> boss-<t>-engine),
    # not boss-cli — then judged with it.
    if changed_paths | grep -qE '^(examples/[^/]+/|crates/orchestrators/boss-cli/|infra/lint/an-image-sourced-tenant-passes-its-check\.sh$)'; then
        check "build boss-cli" cargo build -p boss-cli
        check "an-image-sourced-tenant-passes-its-check" infra/lint/an-image-sourced-tenant-passes-its-check.sh
    fi
fi
# Outside the branches above ON PURPOSE: a lints-only car is the one
# that needs it most — car 622c6944 was web-only (backlog c87ad472).
if [ "${#TREE_WIDE[@]}" -gt 0 ]; then
    check "tree-wide pins" run_tree_wide_pins
fi
[ -z "$PIN_LISTING" ] || rm -f "$PIN_LISTING"

# THE WEB SUITE. Unit + build + the mocked Playwright suite; before
# this gate ran svelte-check alone, so a car could pass here and red the
# train on a check only CI's web job ran. That job is no longer a second
# copy of this block: svelte-check below runs on every tree, the train's
# --auto gate included, so CI runs no typecheck; and CI runs the rest
# only on a train that changes its runner image's recipe, the one thing
# this gate's image cannot prove (backlog 81ee98b3). Which lane pays for
# each of apps/web's checks is read by apps/web's web-ci-coverage.ts.
#
# FULL MODE RUNS IT UNCONDITIONALLY, matching CI — the full gate is the
# authoritative one and must not be narrower than the train it feeds.
# It used to be gated to `--auto` as well (`AUTO -eq 1 && web_touched`),
# which is exactly why `boss gate` runs full mode, skipped the suite,
# and let mocked-spec reds through: trains #160 (route crawl missed the
# estate page) and #161 (~35 specs after the IT consolidation moved
# surfaces) both died that way — ade5d82b. The browser is baked into
# boss-ci at /opt/ms-playwright (the keystone), so this needs no
# run-time download — the gate-runner points PLAYWRIGHT_BROWSERS_PATH
# there.
#
# WHAT --auto RUNS (backlog a244c6e7, 2026-10-19). The unit suites run
# on EVERY tree: web install, web-kit unit, the simulator and apps/web's
# test:unit take ~21 s together (dev pod, the gate's own 4-wide runner),
# and they read far outside the web trees — ci.yml, Rust handlers,
# workflows, seeds — so no list of paths could say when to skip them.
# The build and the mocked suite take minutes (257-425 s for the
# web-suite check in the 2026-10-18 receipts), so --auto runs them only
# when the car changes something they read, and what they read is
# DERIVED from their own files by apps/web/scripts/web-suite-reads.ts:
# apps/web and the workspace packages it depends on, the install's
# inputs, and every relative path their code names outside those trees.
# Until then web_touched grepped for three directories while the specs
# read infra/step-plugins, infra/estate and docs/, so a step-plugin car
# was green without the specs that render it, and the forge's web job on
# the train was their first run. A derivation that cannot answer (no
# bun, a file whose reads it cannot see) answers yes: the suite runs.
# Pinned by an_auto_gate_runs_the_web_suite_on_what_it_reads.rs.
web_touched() {
    local answer
    answer=$(changed_paths | (cd apps/web && bun scripts/web-suite-reads.ts --touched)) || answer=""
    case "$answer" in
        yes|no) echo "$answer" ;;
        *) echo "gate: web-suite-reads gave no answer, so the web suite runs" >&2; echo yes ;;
    esac
}
# Every web check below appends what it took (see "web timings").
web_timings_begin

# A clean install FIRST, with puppeteer's postinstall skipped. bun
# aborts the WHOLE install on a failed postinstall, and puppeteer's
# browser download is the flaky one — the exact reason ci.yml's web
# job and svelte-check.sh both set PUPPETEER_SKIP_DOWNLOAD. This is
# the install the web checks run on, and the web-suite check below
# is the one build: the gate-runner's silenced warm-up of both is
# gone (backlog efd7f75c), so what they take and whether they fail
# are on the receipt (the_gate_builds_the_web_app_once.rs).
check "web install" bash -c 'cd apps/web && PUPPETEER_SKIP_DOWNLOAD=1 bun install --frozen-lockfile'
# web-kit FIRST: its 7 test files existed for weeks and ran in no
# job at all - not here, not in ci.yml. One of them could not even
# load, because it imported a module whose top-level `$state` made
# it unloadable outside the Svelte compiler; the rest silently
# protected nothing. A test nothing runs is not a test.
check "web-kit unit" bash -c 'cd libs/web-kit && bun run test:unit'
# THE SIMULATOR (backlog 5796d7ea, 2026-09-26). web_touched opened
# the web phase on an apps/simulator change and then ran nothing of
# it: no typecheck, no unit test, no build here, in ci.yml or anywhere
# else, so a broken simulator was green. Measured clean the day it
# was added (0 errors, 6 tests, a 4-file bundle, ~7 s warm), so no
# baseline. It was scoped in --auto to its own tree and web-kit until
# a244c6e7 measured it at 6 s and ran it on every tree.
check "simulator (typecheck+unit+build)" bash -c 'cd apps/simulator && bun run typecheck && bun run test:unit && bun run build'
if [ "$AUTO" -eq 0 ] || [ "$(web_touched)" = "yes" ]; then
    # Resolve controls in the same toolchain/environment; runtime output remains
    # a separate observation rather than a configured worker count posing as one.
    (cd apps/web && bun -e 'import config from "./playwright.mocked.config.ts"; console.log(JSON.stringify({workers:config.workers,retries:config.retries}));') \
        > "${BOSS_GATE_RUNTIME_EVIDENCE}.browser-config" 2> "${BOSS_GATE_RUNTIME_EVIDENCE}.browser-config-error" \
        || printf '%s\n' browser-config >> "${BOSS_GATE_RUNTIME_EVIDENCE}.failed"
    # The check's own output, teed, so the keeper can read Playwright's
    # roll-up of failed specs (see "web evidence"; backlog a766e20d).
    web_out="$(mktemp)" || web_out=""
    # The marker the error-context keeper reads (see "web evidence"):
    # only what Playwright writes after this is this check's evidence.
    web_since="$(mktemp)" || web_since=""
    check "web-suite (unit+build+mocked)" output_to "$web_out" bash -c 'cd apps/web && bun run test:unit && bun run build && bun run test:mocked'
    if [ -n "$web_out" ]; then cp "$web_out" "${BOSS_GATE_RUNTIME_EVIDENCE}.browser-output"; fi
    python3 infra/gate-runner/runtime-evidence.py browser "${BOSS_GATE_RUNTIME_EVIDENCE}.browser-output" > "${BOSS_GATE_RUNTIME_EVIDENCE}.browser" \
        || printf '%s\n' browser >> "${BOSS_GATE_RUNTIME_EVIDENCE}.failed"
    if [ "$CHECK_STATUS" -ne 0 ] && [ -n "$web_since" ]; then keep_error_context "web-suite (unit+build+mocked)" "$web_since" "$web_out"; fi
    [ -z "$web_since" ] || rm -f "$web_since"
    [ -z "$web_out" ] || rm -f "$web_out"
else
    # apps/web's unit files, which the web-suite check above opens with:
    # a car that skips the browser still has them judged (a244c6e7),
    # gate-matches-ci.test.ts and estate.test.ts among them.
    check "web unit" bash -c 'cd apps/web && bun run test:unit'
fi

run_preflight


# The frontend type gate. Last, because it is the only check that
# installs anything, and a Rust-only car should learn about its Rust
# failures before waiting on a package install.
check "svelte-check"             infra/lint/svelte-check.sh

if [ "${#FAILED[@]}" -gt 0 ]; then
    write_receipt "failed"
    echo "" >&2
    echo "gate: ${#FAILED[@]} check(s) failed: ${FAILED[*]}" >&2
    echo "gate: receipt written to ${GATE_RECEIPT}" >&2
    exit 1
fi
write_receipt "green"
echo "gate: all checks green"
echo "gate: receipt written to ${GATE_RECEIPT}"
