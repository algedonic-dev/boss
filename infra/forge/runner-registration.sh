#!/usr/bin/env bash
# runner-registration.sh — at which level this host's Forgejo act runner
# is registered: instance, owner or repository, with the owner or
# repository named, and the labels it carries. READ-ONLY: no arguments,
# nothing mutated, no token read into anything that is printed. It serves
# the forge (infra/ops/verbs/runner-registration.json).
#
# WHY (backlog 300aa256, part 2). Design dev-cluster Q3 recommended
# re-registering the forge runner at REPOSITORY scope — the runner sees
# every branch pushed to the forge, so an instance-level registration
# would hand it every repository's jobs as well — and the tree never
# recorded whether that was done (docs/architecture-decisions.md, the
# dev-cluster fold). Measure run 359bbd10 (2026-12-06) found no door that
# could say: the level is Forgejo's `action_runner` row (owner_id,
# repo_id), not anything in a file the estate reads, and recovery-kit.sh
# only copies `.runner`, which holds the runner's uuid, name, labels and
# token but not its level. This verb joins the two. Whether a
# re-registration follows is decided from its first live answer; that
# re-registration touches a registration token and is a separate,
# passkey-approved MUTATING verb, never this one and never a hand act.
#
# HOW, AND WHAT IT NEVER TOUCHES.
#   * `.runner` is found where recovery-kit.sh finds it, through the one
#     derivation both share (lib/runner-state-file.sh). Only its uuid,
#     name and labels are taken, by key; its token is never read into
#     anything that is printed.
#   * Forgejo's SQLite database is opened READ-ONLY (sqlite's mode=ro
#     URI, the precedent infra/maintenance/forge-token-audit.py set), and
#     only named columns are selected — never token_hash or token_salt.
#     Python's sqlite3 module, not the sqlite3 CLI, which the forge is not
#     known to carry. The runner runs verbs as root, which is what may
#     read both files.
#   * Every live (not soft-deleted) runner row is printed, this host's
#     marked `local`, because a second registration at a wider level is
#     exactly the fact Q3 is about.
#
# NO EVIDENCE IS NOT A PASS. The last line is the verdict:
#   verdict: level=repository repository=<owner>/<repo> runner=<name> uuid=<uuid>
#   verdict: level=owner owner=<owner> runner=<name> uuid=<uuid>
#   verdict: level=instance runner=<name> uuid=<uuid>
# exit 0; or `verdict: unanswered (<why>)`, exit 1, when the database or
# `.runner` cannot be read or the uuid it names has no live row. An
# argument is refused, exit 78, before anything is read.
#
# The one env knob names a fixture database for the pin
# (crates/core/boss-testing/tests/runner_registration_sh.rs); unset on
# the host. Forgejo's data directory keeps its path across the
# move-forgejo-data verb (it becomes a bind mount), so the default holds.
set -uo pipefail

ME="runner-registration"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"

if [ "$#" -ne 0 ]; then
    echo "$ME: REFUSED — takes no arguments (got $#); nothing was read" >&2
    exit 78
fi

# shellcheck source=infra/forge/lib/runner-state-file.sh
. "$HERE/lib/runner-state-file.sh"

RUNNER_UNIT="forgejo-runner.service"
FORGE_DB="${BOSS_RUNNER_REGISTRATION_DB:-/opt/forgejo/data/gitea/gitea.db}"
STATE_FILE="$(runner_state_file "$RUNNER_UNIT")"

if ! command -v python3 > /dev/null 2>&1; then
    echo "verdict: unanswered (python3 is not on PATH, so $FORGE_DB was not read)"
    exit 1
fi

exec python3 -I "$HERE/runner-registration.py" "$FORGE_DB" "$STATE_FILE"
