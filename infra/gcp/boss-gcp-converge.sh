#!/usr/bin/env bash
#
# boss-gcp-converge — boss-gcp adopts its OWN systemd units from forge
# main, the way forge-converge does on the build host.
#
# WHY THIS EXISTS. On 2026-09-04 the train conductor moved into the
# cluster (`feat/conductor-cutover`) and the boss-gcp deploy hop was
# retired with it. That hop was `sudo /opt/boss/infra/deploy-services.sh
# prod`, run by the train's `deployed` step, and it was the ONLY thing
# that installed systemd units on this host. Nothing replaced it, so
# every unit authored or FIXED after the cutover sat inert on main.
# Measured 2026-09-10 (backlog 408c81f6):
#
#   * maintenance-estate-observe-units — last packet 2026-09-04, the
#     cutover day, still OPEN. A five-minute observer.
#   * maintenance-conservation-invariants — last packet 2026-08-19,
#     while its timer fires hourly on the host.
#   * maintenance-ml-inference-batch — no packet has EVER been filed.
#
# Three urgent CADENCE SILENT alarms were auto-filed for exactly those,
# and the fix for the 400s behind them (4ef79606) had already LANDED —
# its own summary says why that changed nothing: "Nothing installs this
# unit on boss-gcp unattended today: landing this car changes the tree,
# not the host, until someone runs the deploy there." This is the
# "landed but never installed" class, and the forge host closed it with
# exactly this shape (infra/forge/forge-converge.sh, car 4 of "The build
# plane manages itself", docs/architecture-decisions.md).
#
# WHAT IT DOES, AND DELIBERATELY DOES NOT. It fast-forwards the checkout
# to forge main and runs `infra/gcp/install-units.sh units` — the
# installer, in a mode that installs unit FILES and nothing else. It
# does not build, stage binaries, converge the schema, or restart a
# service. That restraint is the point: boss-gcp is the WireGuard
# bastion, and a loop that bounced services every half hour would be a
# worse defect than the one it fixes. (Until 2026-09-18 the installer
# was the `units` mode of infra/deploy-services.sh, the bare-metal
# deploy this host's second, older stack ran on; the stack was retired
# on 2026-09-15 and the deploy path deleted with backlog e109bd71 — the
# container launcher is the one way to run BOSS, and this host installs
# unit files only.)
#
# ONE BINARY IS THE EXCEPTION, since 2026-09-15: the `boss` CLI. After
# the units, the converge runs infra/estate/install-cli-from-image.sh
# (host-neutral since 2026-09-18, backlog 9f00a805: the forge's
# install.sh runs the same file for its cluster-operator role) with
# the sha it just converged to, which takes /usr/local/bin/boss out of
# the cluster image built for that commit (backlog 6f58e9a1, David's
# option (b)). Nothing else refreshed that binary — `prod` is a deploy of
# the stack 45641c91 retires — so it printed `boss 0.1.0` with no commit
# and every host verb that shells to it (publish-workflow, and the Drift
# tab's Approve through the same door) refused 78 by name (ops-request
# 20ba7cdf). Now the CLI on this host is the tree's CLI by construction,
# and the packet says so: `cli_sha` beside `converge_sha`, `cli_result`
# the verdict. Nothing is restarted by it; no service execs the CLI.
#
# ONE-TIME BOOTSTRAP — the hand action that ends the hand actions.
# Nothing on boss-gcp installs the loop that does the installing, so
# somebody runs this once, from boss-gcp, as root. It is idempotent:
#
#   cd /opt/boss && git fetch forge main && git merge --ff-only FETCH_HEAD \
#     && sudo ./infra/gcp/install-units.sh units
#
# The `units` mode installs every row infra/estate/roles.toml names for
# this host, and `boss-gcp-converge` is one of them — so that command
# installs the loop that from then on installs everything, itself
# included. After it, no unit on this host needs a hand again.
#
# Exercised on every gate by infra/lint/boss-gcp-converges-itself.sh,
# which runs the whole loop against a scratch checkout and a stub
# installer. The env overrides below exist for it; on the host every
# one of them is the default.
set -euo pipefail

REPO="${BOSS_GCP_REPO_DIR:-/opt/boss}"
ROOT_MODE=0

# --resolve-remote: print the remote this loop would converge from and
# stop. No git writes, so it runs before the snapshot-exec below — it is
# the one question worth asking a host without changing it.
RESOLVE_ONLY=0
case "${1:-}" in
    --resolve-remote) RESOLVE_ONLY=1 ;;
    --root-generation) ROOT_MODE=1 ;;
    "") ;;
    *) echo "usage: $(basename "$0") [--resolve-remote]" >&2; exit 2 ;;
esac

if [ "$ROOT_MODE" = 1 ]; then
    PREP="${BOSS_GCP_PREPARED_DIR:-/var/lib/boss/gcp-root-prepared}"
    TREE="${BOSS_GCP_ROOT_TREE:-/var/lib/boss/gcp-tree}"
    accepted=$(BOSS_GCP_ROOT_TREE="$TREE" bash "$PREP/bootstrap/infra/gcp/root-tree.sh" path) \
        || { echo 'boss-gcp-converge: REFUSED — no accepted root generation' >&2; exit 78; }
    own_infra=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
    [ "$own_infra" = "$accepted/infra" ] \
        || { echo 'boss-gcp-converge: REFUSED — script is outside the accepted generation' >&2; exit 78; }
    REPO="$accepted"
    BOSS_GCP_CONVERGE_INFRA="$own_infra"
    export BOSS_GCP_CONVERGE_INFRA BOSS_GCP_PREPARED_DIR="$PREP" BOSS_GCP_ROOT_TREE="$TREE"
    deposit_user=${BOSS_GCP_DEPOSIT_USER:-}
    [[ "$deposit_user" =~ ^[a-z_][a-z0-9_-]*$ ]] && [ "$deposit_user" != root ] \
        || { echo 'boss-gcp-converge: REFUSED — no bound deposit account' >&2; exit 78; }
    export INSTALL_RECV_USER="$deposit_user"
fi

[ -d "$REPO/.git" ] || { echo "boss-gcp-converge: $REPO is not a git checkout" >&2; exit 1; }

# EVERY git CALL RUNS AS THE CHECKOUT'S OWNER, READS INCLUDED.
#
# Two reasons, and the second is the one that bites. A root `git` that
# WRITES in a user-owned clone leaves root-owned objects that break the
# owner's later pulls — the forge loop's reason. But git also REFUSES TO
# READ across an ownership boundary: since 2.35.2 a repository whose
# owner is not the calling user is "dubious ownership" and every command
# fails, so a root-run `git remote` in david's /opt/boss would fail every
# tick. Loudly, which is the good half — but a loop that cannot read its
# own remote never gets as far as converging anything.
#
# The owner is read off the directory rather than hardcoded, so a rebuild
# that lands the checkout under a different account does not silently
# start corrupting it. `runuser -l` for the owner's LOGIN environment:
# that is where the credential helper carrying the forge token lives, and
# a fetch without it fails on a private forge. Skipped when we already
# ARE the owner, which is how the lint drives the loop without root.
#
# git-owner.sh not used: this copy is a LOGIN shell (runuser -l) because the fetch below needs the credential helper the owner's login environment sets, where infra/lib/git-owner.sh's as_owner is non-login with HOME set so a profile cannot print into a verb's captured bytes; its owner is overridable (BOSS_GCP_CONVERGE_OWNER); and its busy-tree refusal is the whole checkout plus HEAD on main, not named directories. Moving it would change what its fetch authenticates with (backlog 5ff118da).
OWNER="${BOSS_GCP_CONVERGE_OWNER:-$(stat -c %U "$REPO")}"
as_owner() { # <command string>
    if [ "$(id -un)" = "$OWNER" ]; then
        bash -c "$1"
    else
        runuser -l "$OWNER" -c "$1"
    fi
}

# WHICH REMOTE IS THE SOURCE OF TRUTH. /opt/boss on boss-gcp carries
# BOTH the internal forge and the public GitHub mirror, under names that
# are per-clone and have surprised this pipeline before. GitHub is the
# mirror, never the source (27ab7680): it lags the forge by a publish,
# so a converge that read it would install yesterday's units and report
# success. So: an explicit override wins, then a remote named `forge`,
# then the single non-github remote. Anything else REFUSES and names
# what it saw — a wrong target answers instead of erroring, and this is
# the one decision in the loop where a plausible guess is expensive.
resolve_remote() {
    local remotes want url
    remotes=$(as_owner "git -C '$REPO' remote")
    if [ -n "${BOSS_GCP_CONVERGE_REMOTE:-}" ]; then
        want="$BOSS_GCP_CONVERGE_REMOTE"
        if grep -qxF -- "$want" <<< "$remotes"; then
            printf '%s\n' "$want"; return 0
        fi
        echo "boss-gcp-converge: BOSS_GCP_CONVERGE_REMOTE=$want names no remote of $REPO" >&2
        echo "    remotes: $(printf '%s' "$remotes" | tr '\n' ' ')" >&2
        return 1
    fi
    if grep -qx forge <<< "$remotes"; then
        echo forge; return 0
    fi
    local candidates=""
    for want in $remotes; do
        url=$(as_owner "git -C '$REPO' remote get-url '$want'" 2>/dev/null || true)
        case "$url" in
            *github.com*) continue ;;
            "") continue ;;
        esac
        candidates="$candidates $want"
    done
    set -- $candidates
    if [ "$#" -eq 1 ]; then
        printf '%s\n' "$1"; return 0
    fi
    echo "boss-gcp-converge: cannot tell which remote of $REPO is the internal forge." >&2
    if [ "$#" -eq 0 ]; then
        echo "    Every remote it has is the GitHub mirror, which lags the forge by a" >&2
        echo "    publish and is never the source of truth — converging from it would" >&2
        echo "    install yesterday's units and report success." >&2
    else
        echo "    More than one candidate ($*) and none named 'forge'." >&2
    fi
    echo "    Remotes: $(for r in $remotes; do printf '%s=%s ' "$r" "$(as_owner "git -C '$REPO' remote get-url '$r'" 2>/dev/null)"; done)" >&2
    echo "    Name it: BOSS_GCP_CONVERGE_REMOTE=<remote>, or add a remote called 'forge'." >&2
    return 1
}

if [ "$RESOLVE_ONLY" = 1 ]; then
    resolve_remote
    exit $?
fi

# SNAPSHOT-EXEC before touching git — the hazard forge-converge.sh and
# cluster-deploy-runner.sh both document at length: the fast-forward
# below rewrites THIS file's bytes while bash is still reading it by
# offset, so it resumes mid-token in the new contents. A silent,
# unrepeatable failure. exec into a copy first, so the bytes bash
# executes are unreachable from the repo git is about to move.
if [ "$ROOT_MODE" = 0 ] && [ -z "${BOSS_GCP_CONVERGE_SNAPSHOT:-}" ]; then
    snap="$(mktemp -t boss-gcp-converge.XXXXXX)"
    cat "$0" > "$snap"
    # WHERE THIS SCRIPT'S OWN LIBRARY LIVES, captured while $0 still
    # points into the checkout. After the exec it points at the snapshot
    # in /tmp, so `dirname $0` can no longer find anything of ours — and
    # the library must come from the same tree as the script, not from
    # $REPO, which may be a different checkout entirely under test.
    BOSS_GCP_CONVERGE_INFRA="${BOSS_GCP_CONVERGE_INFRA:-$(cd "$(dirname "$0")/.." && pwd)}" \
        BOSS_GCP_CONVERGE_SNAPSHOT="$snap" exec bash "$snap" "$@"
fi
if [ "$ROOT_MODE" = 0 ]; then trap 'rm -f "$BOSS_GCP_CONVERGE_SNAPSHOT"' EXIT; fi

INSTALLER="${BOSS_GCP_CONVERGE_INSTALLER:-$REPO/infra/gcp/install-units.sh}"
# Read from $REPO AFTER the fast-forward below, like the installer: the
# step that runs is the one the converged tree carries.
CLI_INSTALLER="${BOSS_GCP_CONVERGE_CLI_INSTALLER:-$REPO/infra/estate/install-cli-from-image.sh}"

# WHAT THIS RUN LEAVES FOR ITS OWN PACKET.
#
# The packet carried `result=ok` and nothing else until 2026-09-11, and
# that one field cost a wrong diagnosis the day the ops-runner block
# landed: both converges installed it, both said only "ok", and the
# question "did it?" took an ops-request plus 200 journal lines off the
# host to answer (infra/run-summary.sh carries the measurement). The
# installer's every line still goes to the journal, in full; the counted
# shape and every anomaly now also ride the packet, which is the record a
# reader with no host access has.
#
# SOURCED BEFORE THE FAST-FORWARD, like infra/forge/checkout-lock.sh: the
# merge below rewrites these bytes, and bash reads a sourced file the same
# way it reads this one.
#
# CLEARED FIRST, BEFORE ANY REFUSAL. boss-step.sh reads this file in
# ExecStopPost — a different process, linked to this one by nothing but
# the path — so a run that dies or refuses early must leave NOTHING
# behind, or the previous run's success gets stamped on this run's
# packet. That is "a wrong target answers instead of erroring" one layer
# in, and it is the failure this ordering exists to make impossible.
# shellcheck source=infra/run-summary.sh
. "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")}/run-summary.sh"
run_summary_reset

# WHICH MACHINE THIS IS, BEFORE THE FIRST WRITE (backlog 62b09c57, N7).
# Everything below moves a checkout and writes /etc on the machine it
# runs on, and until this line nothing asked which machine that was: on
# 2026-10-07 the forge's twin of this loop ran for 1.5 s as root on the
# dev pod, out of a fixture tree with one seam forgotten, and installed
# the forge onto it (infra/lib/host-check.sh carries the account and the
# rule). Each line names one place this run would touch the machine's
# own system; with every one redirected the run is a test and proceeds,
# and with any one real the machine must hold the address
# infra/estate/estate.toml declares for boss-gcp, or this exits 78 with
# nothing fetched, moved or written — and says so on its packet
# (`host_check`), which the summary reset just above made room for.
#
# The installer (install-units.sh) and the credential receiver's
# installer ask for themselves; the journal cap, the CLI step and the
# cluster-operator's Talos client are named here, because those files
# are shared or installed as copies and this is the one caller that
# knows the host. Sourced BEFORE the fast-forward, like the summary
# library: the merge below rewrites these bytes.
# shellcheck source=infra/lib/host-check.sh
. "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/lib/host-check.sh"
host_seam BOSS_GCP_REPO_DIR /opt/boss
host_seam BOSS_GCP_CONVERGE_SOR_ENV /etc/boss/sor.env
host_seam BOSS_JOURNALD_CONF_DIR
host_seam BOSS_JOURNALD_SYSTEMCTL
host_seam INSTALL_TALOSCTL 1
# The protected-root branch's record of the generation it last converged.
[ "$ROOT_MODE" = 0 ] || host_seam BOSS_GCP_CONVERGED_FILE /var/lib/boss/gcp-converged
if [ -z "${BOSS_GCP_CONVERGE_CLI_INSTALLER:-}" ]; then
    host_seam BOSS_CLI_STORE
    host_seam BOSS_CLI_LINK
fi
host_check boss-gcp boss-gcp-converge
[ -z "$HOST_CHECK_VERDICT" ] || echo "boss-gcp-converge: host check — $HOST_CHECK_VERDICT"

# A BUSY TREE IS REFUSED, NEVER CLOBBERED. The retired deploy hop this
# replaces (boss-cli train.rs `deploy`) read exactly these two facts and
# declined — "deploy tree busy (branch=…, dirty=…)" — rather than
# discarding whatever a human was in the middle of. `git checkout -qf`,
# which the forge loop can afford on a machine nobody edits, would throw
# that work away. boss-gcp is hand-operated, so the refusal stands and
# systemd records a failed unit, which is the alarm.
if [ "$ROOT_MODE" = 0 ]; then
dirty=$(as_owner "git -C '$REPO' status --porcelain")
branch=$(as_owner "git -C '$REPO' rev-parse --abbrev-ref HEAD")
if [ -n "$dirty" ] || [ "$branch" != "main" ]; then
    # NAME WHAT FAILED, not that something did: which of the two facts
    # refused, and for a dirty tree every path, so the next reader does
    # not have to go and ask the host.
    echo "boss-gcp-converge: REFUSING — the checkout at $REPO is busy" >&2
    if [ "$branch" != "main" ]; then
        echo "    HEAD is on '$branch', not main." >&2
    fi
    if [ -n "$dirty" ]; then
        echo "    uncommitted paths:" >&2
        printf '%s\n' "$dirty" | sed 's/^/      /' >&2
    fi
    echo "    Nothing was fetched, moved or installed. Units on this host stay as they" >&2
    echo "    are until the tree is clean and on main — a converge that discarded" >&2
    echo "    somebody's work in progress would be a worse defect than a stale unit." >&2
    exit 1
fi

REMOTE=$(resolve_remote)
before=$(as_owner "git -C '$REPO' rev-parse HEAD")
as_owner "git -C '$REPO' fetch '$REMOTE' main"
target=$(as_owner "git -C '$REPO' rev-parse FETCH_HEAD")
# --ff-only so a checkout that has diverged from forge main fails loudly
# instead of growing a merge commit nobody authored.
as_owner "git -C '$REPO' merge --ff-only '$target'"
after=$(as_owner "git -C '$REPO' rev-parse HEAD")

# The first old tick hands over once, before any installer. Bootstrap fetches
# its bytes using the already-proven root receiver's own helper. Thereafter
# the installed launcher has no way back to executing /opt/boss.
if { [ -z "${BOSS_GCP_CONVERGE_INSTALLER:-}" ] && [ "${INSTALL_ETC:-/etc/systemd/system}" = /etc/systemd/system ]; } \
    || [ -n "${BOSS_GCP_TRUSTED_CREDENTIAL_HELPER:-}" ]; then
    bash "$REPO/infra/gcp/adopt-root-tree.sh" bootstrap "$OWNER"
    rm -f -- "$BOSS_GCP_CONVERGE_SNAPSHOT"
    unset BOSS_GCP_CONVERGE_SNAPSHOT BOSS_GCP_CONVERGE_INFRA
    exec bash "${BOSS_GCP_PREPARED_DIR:-/var/lib/boss/gcp-root-prepared}/bootstrap/infra/gcp/gcp-root-launch.sh" converge
fi
else
    REMOTE=protected-root
    after=$(basename -- "$REPO")
    # WHAT THIS HOST LAST CONVERGED, read off its own record (backlog
    # 4870d6a8). The launcher refreshes `current` BEFORE this script runs,
    # so the generation it moved from is gone by the time we look, and
    # until 2026-10-22 this branch said `before=$after` — converge_from
    # equal to converge_sha on every tick, measured on six live runs while
    # the generation moved under them. The rule that files publish-drift
    # (check-publish-drift-on-boss-gcp-converge-moved) keys on the two
    # differing, so it never fired, and three workflow kinds sat behind
    # their files until a conductor published them by hand. So the move
    # is measured against the generation the last OK tick finished on,
    # written by record_converged below: a tick that fails after a move
    # leaves the record where it was, and the next ok tick still reports
    # the move. No record (the first tick after this landed, or a record
    # that does not read as a sha) is converge_from="", which differs —
    # one `--check`, a read, rather than a move nobody is told about.
    CONVERGED_FILE="${BOSS_GCP_CONVERGED_FILE:-/var/lib/boss/gcp-converged}"
    before=""
    if [ -e "$CONVERGED_FILE" ]; then
        read -r before <"$CONVERGED_FILE" || true
        if ! [[ "$before" =~ ^[0-9a-f]{40,64}$ ]]; then
            echo "boss-gcp-converge: $CONVERGED_FILE does not hold a sha (${before:0:20}) — reporting the move as from an unknown generation" >&2
            before=""
        fi
    fi
    # Refresh the recovery closure only FROM this authenticated generation.
    BOSS_GCP_PREP_SOURCE="$REPO/infra" bash "$REPO/infra/gcp/adopt-root-tree.sh" bootstrap "$deposit_user"
    bash "$PREP/bootstrap/infra/gcp/prepare-root-tree.sh" units "$after"
    export BOSS_GCP_ACCEPTED_SHA="$after" BOSS_REPO_ROOT="$REPO"
fi

if [ "$before" = "$after" ]; then
    echo "boss-gcp-converge: $REMOTE/main unchanged at ${after:0:8} — converging units anyway"
elif [ -z "$before" ]; then
    echo "boss-gcp-converge: no converged generation recorded at $CONVERGED_FILE — converging ${after:0:8} from $REMOTE/main as a move"
else
    echo "boss-gcp-converge: ${before:0:8} -> ${after:0:8} from $REMOTE/main"
fi
# Each fact on the packet as soon as it is true, never assembled at the
# end: the installer below can fail, and a summary built after it would
# be a summary the failure took with it.
run_summary_field converge_remote "$REMOTE"
run_summary_field converge_from "$before"
run_summary_field converge_sha "$after"

# CONVERGE, EVERY TICK, WHETHER OR NOT MAIN MOVED. The installer is
# idempotent and cheap (file copies + daemon-reload), and a unit removed
# or edited by hand has to come back on the next tick: that is what
# converge means. Gating the install on a moved sha would mean the host
# only self-heals when somebody happens to merge something.
#
# CAPTURED, THEN PRINTED — never reduced before it is stored. CLAUDE.md
# §Diagnosis: `-q`, a tail and a digest suppress OUTPUT, not work, and
# the cost is paid by whoever is next in front of the failure. So the
# installer's every line is kept and every line is printed, with a loud
# banner when it failed.
# WHAT THIS HOST IS FOR, read off the system of record — one definition
# for every managed host, in infra/estate/node-roles.sh (the forge reads
# its roles the same way). Best-effort: an unreachable registry leaves
# the roles empty and every row installs, as before roles existed.
NODE_ID="${BOSS_NODE_ID:-$(hostname -s)}"
# THE ADDRESS FILE, BEFORE ANYTHING THAT READS IT. /etc/boss/sor.env is
# the one place on this host that spells the system of record; every
# unit the installer below puts down reads it with EnvironmentFile=, the
# ops-runner installer checks it, and the roles read next uses it.
# Rendered from infra/estate/estate.toml on every tick — the one tree
# source (backlog 5222163e, audit H10) — so a moved address reaches this
# host by a merge and a tick, not an ssh. Written first so a unit
# installed on this tick never starts without it. The renderer is read
# from this script's own infra directory (on the host, $REPO/infra
# after the fast-forward above, so the converged tree's source; under
# test, the tree the script came from — a fixture checkout carries no
# estate.toml). The path is a knob only so a test never writes /etc.
SOR_ENV="${BOSS_GCP_CONVERGE_SOR_ENV:-/etc/boss/sor.env}"
if ! bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/estate/render-sor-env.sh" --to "$SOR_ENV"; then
    echo "boss-gcp-converge: could not render $SOR_ENV from infra/estate/estate.toml —" >&2
    echo "    nothing installed: every unit reads that file, and a unit without its address" >&2
    echo "    would answer a wrong target instead of erroring." >&2
    run_summary_field sor_env "not rendered"
    exit 1
fi
export BOSS_SOR_ENV="$SOR_ENV"
run_summary_field sor_env "$SOR_ENV"
. "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")}/estate/node-roles.sh"
BOSS_CONVERGE_NAME="boss-gcp-converge" read_node_roles "$NODE_ID"
run_summary_field node_id "$NODE_ID"

# WHAT THE cluster-operator ROLE BRINGS, when this host holds it. Added
# 2026-09-20: the forge was the estate's ONLY cluster-operator, so a
# forge window — planned or not — left nobody holding talosctl, kubectl
# or the cluster credentials, and boss-gcp is the one estate node that
# is neither the forge nor inside the cluster it would be operating.
# The installer is the same file the forge runs (infra/estate/
# install-cluster-operator.sh): one talosctl pin, one credential check,
# reported here through run_summary_field the way the forge reports it.
# Sourced AFTER read_node_roles above, because has_role is what decides.
. "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/estate/install-cluster-operator.sh"
if has_role cluster-operator; then
    # The node id picks which credentials this host is checked for — its
    # [ops_credentials.<id>] table in estate.toml (backlog f371c749).
    install_cluster_operator "$NODE_ID"
    # THE DOOR ITS CREDENTIAL ARRIVES THROUGH (backlog 7336cb5f). This
    # host's kubeconfig is SCOPED, so no person places it: the cluster's
    # deposit CronJob pipes it over ssh to a forced-command receiver,
    # and this installs that receiver and its one sudoers rule. Recorded,
    # never fatal: a receiver that did not install leaves the credential
    # undelivered, which ops_credentials above already reports, and no
    # unit below depends on it.
    rlog="$(mktemp -t boss-gcp-converge-recv.XXXXXX)"
    rrc=0
    bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/install-ops-credential-receiver.sh" >"$rlog" 2>&1 || rrc=$?
    sed 's/^/  receiver: /' "$rlog"
    rm -f "$rlog"
    if [ "$rrc" -eq 0 ]; then
        run_summary_field ops_credential_receiver "installed"
    else
        run_summary_field ops_credential_receiver "failed (exit $rrc) — see this tick's journal"
    fi
fi

# THE DOOR THE OPS RUNNER'S OWN CREDENTIAL ARRIVES THROUGH (backlog
# 1e50e66b, R-b of its 2026-10-09 ledger). The runner deposit key's
# forced command runs a root-owned copy of runner-credential-recv.sh;
# this installs that copy and its one sudoers rule, on a host the
# ops-runner role names — strictly: a dark roles read never widens a
# root door. The enroll step of prepare-a-deposit-key tells David to
# sign only once a converge summary records the receiver installed, in
# exactly these words (runner_credential_recv_sh.rs holds the two
# equal; review c59facbf N1). Recorded, never fatal: nothing below
# depends on it, and an absent receiver leaves the credential
# undelivered, which the rotation packet's delivered step shows.
if has_role ops-runner; then
    rlog="$(mktemp -t boss-gcp-converge-runner-recv.XXXXXX)"
    rrc=0
    bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/install-runner-credential-receiver.sh" >"$rlog" 2>&1 || rrc=$?
    sed 's/^/  runner receiver: /' "$rlog"
    rm -f "$rlog"
    if [ "$rrc" -eq 0 ]; then
        run_summary_field runner_credential_receiver "installed"
    else
        run_summary_field runner_credential_receiver "failed (exit $rrc) — see this tick's journal"
    fi
else
    run_summary_field runner_credential_receiver "not installed: this host's roles do not name ops-runner"
fi

# Root's read-only Forgejo token uses a separate fixed-purpose receiver.
# Installation alone authorizes no key and delivers no credential.
if has_role ops-runner; then
    root_recv_log="$(mktemp -t boss-gcp-root-tree-recv.XXXXXX)"
    root_recv_rc=0
    bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/install-root-tree-token-receiver.sh" > "$root_recv_log" 2>&1 || root_recv_rc=$?
    cat "$root_recv_log"
    rm -f "$root_recv_log"
    if [ "$root_recv_rc" -eq 0 ]; then
        run_summary_field root_tree_token_receiver "installed"
    else
        run_summary_field root_tree_token_receiver "failed (exit $root_recv_rc); full installer result in this tick's journal"
    fi
fi

# WHAT THE DEPOSIT ACCOUNT'S authorized_keys GRANTS, READ (backlog
# dea2236f; N5 of car c1cdb202's review). Both receivers above are root
# doors reached by a deposit key's forced command, and the line that
# forces it is David's to place, by hand, in this account's file. On the
# first live enrolment (packet 96a0f7bb, 2026-10-07) he placed the bare
# key, and it opened the account's shell. The senders now wait for the
# receiver's greeting, which refuses a bare key ALONE; a line forcing the
# receiver without `restrict`, or the key ALSO on a bare line, is
# greeted all the same, and only a read of the file shows it
# (infra/gcp/audit-deposit-keys.sh says why each matters).
#
# The account is the checkout's owner, which is the account both
# installers write the sudoers rules for; its files are the ones sshd
# names for it, read as root from `sshd -T` by the audit's
# --keys-files-of — not the default pair, which a host whose sshd reads
# another AuthorizedKeysFile never opens (backlog e85c4dbd) — and a list
# that cannot be read is UNVERIFIED. The same read prints sshd's
# AcceptEnv for the account as `--accept-env <patterns>` ahead of the
# files, so ak_files is handed to the audit whole, as its arguments
# (backlog 54104a05). BOSS_GCP_CONVERGE_AUTHORIZED_KEYS
# names other files, so a test never reads the home of whoever runs it.
# Every role reads it: a deposit line is a root door whether or not this
# tick installed one.
#
# A FINDING IS ALARMED FROM THE PACKET; THE TICK STILL CONVERGES. A
# finding is the account's file, not this loop's work, so it never reds
# the tick: review 1fa0d093 (B2) measured that a red tick reads
# result=exit-code on the run step, which landing.rs reads as "not
# converged" for every infra-channel car and the publish-drift rule
# reads as "did not move" — the moved tick's drift check lost for good.
# The packet carries `deposit_key_audit` (the verdict line),
# `deposit_key_verdict` (clean | unconfined | unverified, the one word a
# rule's `when` can compare), each finding under anomalies, and one
# `RED boss-gcp-converge/deposit-key-unconfined refused: …` line per
# finding in `output`; the rule
# file-backlog-items-on-boss-gcp-deposit-key-unconfined hands that to the
# chore judge, which files ONE backlog-item while it is open. An audit
# that could not read the file is UNVERIFIED on the packet, never clean,
# and files nothing: no evidence is not a pass, and it is not a finding
# either.
#
# RUN AS THE ACCOUNT, BOUNDED (review 1fa0d093, N2 and N3). sshd reads
# this file as its owner, so the audit does too: a symlink in the
# owner's ~/.ssh then reads only what the owner can read, and a file
# root alone can read is UNVERIFIED — sshd could not read it either.
# `runuser -u`, not as_owner's `-l`: a login shell's rc would print into
# the verdict. The bound is the effect check's shape below: a home that
# stalls costs this tick 60 s, not the installer and the CLI step behind
# it.
#
# THE BOUND RUNS INSIDE runuser (review dd8f18e0, N8). `timeout` kills
# its own process group, and runuser starts its command in a session of
# its own, so a bound outside runuser killed runuser and left the
# audit's children running: measured on the dev pod 2026-10-10, a
# `sleep` under `timeout -k 1 2 runuser -u nobody -- bash -c …` was alive
# after the bound in both shapes tried, and none was under the inner
# shape below. The inner bound kills the audit's whole group; the outer
# one, ten seconds longer, bounds runuser itself.
audit_bound="${BOSS_GCP_DEPOSIT_AUDIT_BOUND_S:-60}"
DEPOSIT_ACCOUNT="${BOSS_GCP_DEPOSIT_USER:-$OWNER}"
case "$audit_bound" in '' | *[!0-9]*) audit_bound=60 ;; esac
ak_files=()
ak_why=""
if [ -n "${BOSS_GCP_CONVERGE_AUTHORIZED_KEYS:-}" ]; then
    read -r -a ak_files <<< "$BOSS_GCP_CONVERGE_AUTHORIZED_KEYS"
elif ak_list="$(timeout -k 5 "$audit_bound" bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/audit-deposit-keys.sh" --keys-files-of "$DEPOSIT_ACCOUNT")"; then
    [ -z "$ak_list" ] || mapfile -t ak_files <<< "$ak_list"
else
    ak_why="$ak_list"
fi
alog="$(mktemp -t boss-gcp-converge-keys.XXXXXX)"
arc=0
# THE KEYS THE PREPARE PACKETS RECORDED, judged by fingerprint on every
# line that carries one, whatever its command says (backlog 77920d6a;
# review 728c6f76 of car 3cd92f7a). Recognised by text alone, a door
# spelled through the shell — `lib'exec'`, `bo\ss`, `$L`, `libexe?` —
# with no restrict read clean while sshd granted a pty and forwarding,
# and the deposit key placed bare with no confined twin read as one of
# the owner's own logins. prepared-deposit-keys.sh reads each public
# key off its prepare packet, as root and before the uid drop (it
# presents the machine token); infra/gcp/prepared-deposit-keys.sh says
# which packets and why none at all is a refusal.
#
# BEFORE THE FILES, every call (backlog 26173f40): the audit reads its
# options up to the first file, and one placed after a file is read as
# an absent file, so the set would read clean with the key unjudged.
#
# A READ THAT FAILS IS UNVERIFIED, NEVER A TEXT-ONLY CLEAN. The audit
# still runs over the files without the keys, so a finding it reaches
# by text still stands; a clean it reaches that way is not a clean, and
# the packet says UNVERIFIED, naming the read.
prepared_args=()
pk_why=""
pk_rc=0
case "${BOSS_GCP_PREPARED_KEYS_URL:-}" in
    file://*) ;; # An explicit snapshot cannot honour incremental queries.
    *) export BOSS_GCP_PREPARED_KEYS_CACHE="${BOSS_GCP_PREPARED_KEYS_CACHE:-/var/cache/boss/prepared-deposit-keys.json}" ;;
esac
pk_list="$(timeout -k 5 "$audit_bound" bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/prepared-deposit-keys.sh")" || pk_rc=$?
if [ "$pk_rc" -eq 0 ]; then
    while IFS= read -r pk; do
        [ -z "$pk" ] || prepared_args+=(--prepared-key "$pk")
    done <<< "$pk_list"
    [ "${#prepared_args[@]}" -eq 0 ] || prepared_args+=(--require-recorded)
fi
if [ "${#prepared_args[@]}" -eq 0 ]; then
    case "$pk_list" in
        "deposit-key-audit: UNVERIFIED"*) pk_why="${pk_list%%$'\n'*}" ;;
        *) pk_why="deposit-key-audit: UNVERIFIED — the prepared deposit keys could not be read (status $pk_rc), so a line carrying one is judged by its text alone" ;;
    esac
    echo "  deposit keys: $pk_why"
fi
audit_script="${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/audit-deposit-keys.sh"
if [ "${#ak_files[@]}" -eq 0 ]; then
    echo "${ak_why:-deposit-key-audit: UNVERIFIED — the files sshd reads the keys of $DEPOSIT_ACCOUNT from could not be named}" >"$alog"
    arc=2
elif [ "$(id -un)" = "$DEPOSIT_ACCOUNT" ]; then
    timeout -k 5 "$audit_bound" bash -s -- "${prepared_args[@]}" "${ak_files[@]}" >"$alog" 2>&1 < "$audit_script" || arc=$?
else
    # The accepted generation is root-only (4d7465d2). Root opens its
    # immutable code before dropping uid; the account still reads its own
    # key files, and neither the generation nor root's read authority is
    # handed to it. The inner timeout still owns the descendant session.
    timeout -k 5 "$((audit_bound + 10))" runuser -u "$DEPOSIT_ACCOUNT" -- \
        timeout -k 5 "$audit_bound" bash -s -- "${prepared_args[@]}" "${ak_files[@]}" >"$alog" 2>&1 < "$audit_script" || arc=$?
fi
sed 's/^/  deposit keys: /' "$alog"
averdict="$(tail -n 1 "$alog")"
# A finding is exit 1 AND the audit's own finding verdict, so a runuser
# or timeout that fails with status 1 reads as UNVERIFIED, never as a
# finding with someone else's last line on it.
case "$arc:$averdict" in
    "0:deposit-key-audit: clean"*)
        if [ -n "$pk_why" ]; then
            run_summary_field deposit_key_audit "UNVERIFIED: $pk_why; over the files without them the audit read: $averdict"
            run_summary_field deposit_key_verdict unverified
        else
            run_summary_field deposit_key_audit "$averdict"
            run_summary_field deposit_key_verdict clean
        fi
        ;;
    "1:deposit-key-audit: "[0-9]*" finding(s) in"*)
        run_summary_field deposit_key_audit "UNCONFINED: $averdict"
        run_summary_field deposit_key_verdict unconfined
        areds=""
        # A finding is a line the audit OPENS with its finding mark, never
        # one that merely says the word: its verdict line ends "each
        # UNCONFINED line above names the line to act on", and read as a
        # finding it carried one more RED line than there were findings,
        # naming no key, which the chore judge keys on its whole text and
        # re-filed each time the count or the file list in it changed
        # (backlog 54104a05).
        while IFS= read -r aline; do
            case "$aline" in
                "deposit-key-audit: UNCONFINED "*)
                    run_summary_note "$aline"
                    areds+="${areds:+$'\n'}RED boss-gcp-converge/deposit-key-unconfined refused: $(printf '%s' "$aline" | cut -c1-600)"
                    ;;
            esac
        done < "$alog"
        run_summary_field output "$areds"
        echo "boss-gcp-converge: a deposit key on this host reaches more than its receiver (above); the tick still converges, and the packet carries the finding for the rule that files it." >&2
        ;;
    *)
        run_summary_field deposit_key_audit "UNVERIFIED: the audit did not reach a verdict (status $arc): $averdict"
        run_summary_field deposit_key_verdict unverified
        ;;
esac
rm -f "$alog"

# Prepare the empty jump account before auditing recovery keys.
jump_installer="${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/install-recovery-kit-jump.sh"
if [ "$ROOT_MODE" = 1 ] && [ -f "$jump_installer" ]; then
    if bash "$jump_installer"; then
        run_summary_field recovery_key_jump_account ready
    else
        run_summary_field recovery_key_jump_account unverified
    fi
fi
# The recovery-key audit has its own report and filing rule. An absent
# account or unpublished registry is unverified and does not stop converge.
recovery_audit="${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/audit-recovery-kit-keys.sh"
if [ "$ROOT_MODE" = 1 ] && [ -f "$recovery_audit" ]; then
    run_summary_field recovery_key_verdict unverified
    timeout -k 5 25 bash "$recovery_audit" hub || true
fi

# IS THIS HOST'S STAMPED CALL ADMITTED? (design-doc bdc60b65, question
# gcp-push; backlog 88379df3). The estate machine token is pushed here
# every ten minutes by the cluster's boss-machine-token-push CronJob,
# through the receiver the block above installs; the push proves the
# slots arrived, and THIS proves what they are worth — the gate's own
# answer to a read stamped by the reader every caller on this host uses
# (infra/estate/machine-token-effect.sh). It lands on this run's packet
# as `machine_token_effect`. A reading, never a precondition: it exits 0
# whatever it finds, a missing script (a checkout from before it) costs
# one line, and no unit below waits on it — a host with no token is a
# host whose callers send without one.
#
# ITS TIME IS BOUNDED AS WELL AS ITS EXIT (adversarial review 9a1e289b of
# the forge's deposit, B1: an exit that is not carried is half of owing
# nothing — a wait in here is this converge's wait). The script bounds
# its one read at 15 s; this stops the whole of it at 60, records that,
# and goes on.
effect_rc=0
timeout -k 5 "${BOSS_GCP_EFFECT_BOUND_S:-60}" bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/estate/machine-token-effect.sh" || effect_rc=$?
[ "$effect_rc" -eq 0 ] || run_summary_field machine_token_effect "UNVERIFIED: the effect check did not run (status $effect_rc)"

log="$(mktemp -t boss-gcp-converge-install.XXXXXX)"
rc=0
"$INSTALLER" units >"$log" 2>&1 || rc=$?
sed 's/^/  install: /' "$log"
rm -f "$log"
if [ "$rc" -ne 0 ]; then
    echo "boss-gcp-converge: the installer FAILED (exit $rc) at ${after:0:8} — its complete" >&2
    echo "    output is above, every line of it. Units on this host are whatever the" >&2
    echo "    previous converge left; nothing was removed." >&2
    # systemd's own verdict says the run died; this says WHERE, on the
    # packet, beside whatever the installer had already recorded.
    run_summary_field installer_exit "$rc"
    run_summary_note "install-units.sh units exited $rc — see this host's journal for every line"
    exit "$rc"
fi
echo "boss-gcp-converge: units converged on ${after:0:8} ($REMOTE/main)"

# THE JOURNAL BOUND, EVERY TICK (backlog d3c7eada, 2026-09-29). The
# signed reclaim vacuumed this host's journal from 3.9G to 916M and left
# root 204 MiB short of its estate floor, and journald's default ceiling
# grows it back; infra/gcp/journald-cap.conf is the bound and
# cap-journal.sh puts it down (idempotent: an unchanged drop-in restarts
# nothing). After the units, so a journald hiccup never holds a unit
# back; a failure still reds the tick, because a cap that did not land
# is the disk alarm again in a few weeks.
log="$(mktemp -t boss-gcp-converge-journal.XXXXXX)"
jrc=0
bash "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/cap-journal.sh" >"$log" 2>&1 || jrc=$?
sed 's/^/  journal: /' "$log"
rm -f "$log"
# NON-FATAL HERE, RED AT THE END (review b5adba9d). journald is not what
# this loop delivers: exiting now would stop the CLI step on every tick
# for as long as journald cannot restart — an arm that needs an
# unrelated patient. So the failure is recorded, the CLI step still
# runs, and every exit below it turns non-zero (the shape of
# infra/journal-door-ensure.sh, plus the red, because a cap that did not
# land is the disk alarm again).
if [ "$jrc" -ne 0 ]; then
    echo "boss-gcp-converge: the journal cap FAILED (exit $jrc) — its output is above; the CLI step runs anyway and this tick exits non-zero at the end." >&2
    run_summary_field journal_cap "failed (exit $jrc)"
    run_summary_note "journal cap: cap-journal.sh exited $jrc — journald keeps its old ceiling; the next tick retries"
else
    run_summary_field journal_cap "$(grep -E '^SystemMaxUse=' "${BOSS_GCP_CONVERGE_INFRA:-$(dirname "$0")/..}/gcp/journald-cap.conf")"
fi
# Every exit from here on goes through this, so a failed cap is never
# reported as a success — the CLI's exit 0 and its wait's exit 0 alike.
finish() { # <exit status the CLI step would have had>
    if [ "$1" -eq 0 ] && [ "$jrc" -ne 0 ]; then
        echo "boss-gcp-converge: exiting $jrc — the journal cap failed earlier this tick" >&2
        exit "$jrc"
    fi
    [ "$1" -ne 0 ] || record_converged
    exit "$1"
}
# THE GENERATION THIS TICK CONVERGED, for the next tick's converge_from
# (backlog 4870d6a8; read near the top of the protected-root branch).
# Only on the way out of an OK tick, so the record is what the packet's
# result=ok vouched for. A record that cannot be written is said, not
# fatal: the next ok tick reports this move again, which costs one more
# publish-drift --check (a read), never a publish.
record_converged() {
    [ "$ROOT_MODE" = 1 ] || return 0
    local tmpf="$CONVERGED_FILE.$$"
    if printf '%s\n' "$after" >"$tmpf" 2>/dev/null && mv -f -- "$tmpf" "$CONVERGED_FILE"; then
        return 0
    fi
    rm -f -- "$tmpf"
    echo "boss-gcp-converge: could not record ${after:0:8} as converged at $CONVERGED_FILE — the next ok tick reports this move again" >&2
    run_summary_note "converged generation not recorded at $CONVERGED_FILE — the next ok tick reports the move from ${before:-an unknown generation} again"
}

# THE CLI, FROM THE IMAGE AT THE SHA JUST CONVERGED TO. After the units
# and never instead of them: a CLI step that cannot pull (the forge or
# the LAN dark, a tag the deploy runner has not built yet) must leave
# the units converged and REPORTED, which they are by now — its own
# facts (cli_sha, cli_result, cli_action, cli_image) it records itself
# through the same summary file. Its output is captured and printed
# whole under its own prefix, like the installer's. A failure here is
# still a failed converge: the host has not converged on the tree until
# its CLI is the tree's, and a packet that read `ok` over a stale CLI
# would be the 2026-09-15 defect with a green light on it.
#
# EXCEPT A WAIT, since 2026-09-26 (backlog f15ff5f2). Exit 75 is the
# installer's `not yet`: the registry answered and has no image for this
# commit's tag, because the deploy runner builds it after each train —
# measured on #713, landed 16:14Z, this tick 404'd at 16:41:58Z, the
# image rolled at 16:43:49Z. Redding on it made the tick after nearly
# every train a failed unit, and the unit observer an URGENT alarm the
# next tick closed by itself: 7 between 2026-09-23 and 2026-09-26, none
# a fault — an alarm nobody could read (CLAUDE.md §Diagnosis). The forge
# made this choice first (infra/forge/install.sh). So a wait is exit 0,
# on the packet as the installer's `cli_result` plus `cli_wait_minutes`
# here, and the next tick retries.
#
# THE WAIT HAS A LIMIT, so the stale-CLI concern above stays loud: the
# age is measured from the OLDEST commit on main the host's CLI lacks
# (the first after `current` in the installer's store; the converged
# commit itself when there is no generation to measure from), so a
# train landing every half hour cannot keep resetting it. Past
# BOSS_GCP_CONVERGE_CLI_WAIT_MAX_MIN (90: three ticks, against a build
# measured at ~30 min after landing) the image is not coming and the
# wait reds like any other failure. The alarm is the age of the wait,
# not the first tick after every train.
CLI_WAIT_MAX_MIN="${BOSS_GCP_CONVERGE_CLI_WAIT_MAX_MIN:-90}"
log="$(mktemp -t boss-gcp-converge-cli.XXXXXX)"
cli_rc=0
"$CLI_INSTALLER" "$after" >"$log" 2>&1 || cli_rc=$?
sed 's/^/  cli: /' "$log"
rm -f "$log"
if [ "$cli_rc" -eq 75 ]; then
    have=$(readlink "${BOSS_CLI_STORE:-/opt/boss-cli}/current" 2>/dev/null || true)
    missing=""
    if [ -n "$have" ]; then
        missing=$(as_owner "git -C '$REPO' rev-list --reverse '$have..$after'" 2>/dev/null || true)
    fi
    oldest="${missing%%$'\n'*}"
    oldest="${oldest:-$after}"
    landed=$(as_owner "git -C '$REPO' log -1 --format=%ct '$oldest'" 2>/dev/null || true)
    case "${landed:-empty}" in
        empty|*[!0-9]*)
            # An age that cannot be read is not a wait that can be
            # bounded: red, naming why, rather than wait forever.
            echo "boss-gcp-converge: cannot read when ${oldest:0:8} landed — the CLI wait cannot be bounded" >&2
            run_summary_field cli_exit "$cli_rc"
            exit "$cli_rc" ;;
    esac
    wait_min=$(( ($(date +%s) - landed) / 60 ))
    [ "$wait_min" -ge 0 ] || wait_min=0
    run_summary_field cli_wait_minutes "$wait_min"
    if [ "$wait_min" -lt "$CLI_WAIT_MAX_MIN" ]; then
        echo "boss-gcp-converge: units converged on ${after:0:8}; the CLI image is not built yet —"
        echo "    ${wait_min} min since ${oldest:0:8} landed (limit ${CLI_WAIT_MAX_MIN} min). The deploy runner"
        echo "    builds it after each train; the next tick retries, and /usr/local/bin/boss stays"
        echo "    whatever the previous converge confirmed (cli_result on the packet)."
        finish 0
    fi
    run_summary_note "the CLI image is not built ${wait_min} min after ${oldest:0:8} landed (limit ${CLI_WAIT_MAX_MIN} min) — the host's boss is falling behind the tree"
    echo "boss-gcp-converge: the CLI image is still not built ${wait_min} min after ${oldest:0:8} landed" >&2
    echo "    (limit ${CLI_WAIT_MAX_MIN} min) — not a wait any longer: the deploy runner is not building it." >&2
fi
if [ "$cli_rc" -ne 0 ]; then
    echo "boss-gcp-converge: the CLI step FAILED (exit $cli_rc) at ${after:0:8} — its complete" >&2
    echo "    output is above. Units on this host are converged; /usr/local/bin/boss is" >&2
    echo "    whatever the previous converge confirmed (cli_result on the packet says why)." >&2
    # The step records cli_result itself when it can; a step that died
    # before it could still leaves the exit on the packet.
    run_summary_field cli_exit "$cli_rc"
    exit "$cli_rc"
fi
echo "boss-gcp-converge: converged on ${after:0:8} ($REMOTE/main) — units and CLI"
finish 0
