#!/usr/bin/env bash
# rebuild-a-damaged-index: repair ONE damaged index of the live database, once,
# under a plan David's passkey signed.
#
#   rebuild-a-damaged-index.sh --plan <schema.index>
#   rebuild-a-damaged-index.sh <schema.index> <plan-sha256>
#
# WHY (backlog 8eb77136, design 61132475, car 2; David, 2026-12-25: yes).
# The database's check of itself finds a damaged index and files it; until
# this, repairing one meant kubectl and SQL from David's Mac. Every rule of
# the plan and of the rebuild, and why each is there, is
# infra/postgres/index-rebuild.py. This carries it to the database and back.
#
# THE TARGET IS FIXED: the live instance, namespace boss. No parameter names
# another, so the playground's database cannot be reached from here; it is
# rebuilt from its seeds.
#
# IT RUNS WHERE THE CHECK RUNS: in the boss image, which carries the check,
# the schema files and psql, so what judges the index here is what judged it
# there. One kubectl exec into deploy/boss, container boss, with that
# container's own DATABASE_URL and machine token, which are never read out,
# copied or printed. Before it, one exec into postgres-0 reads the free disk
# and the start time of the server that disk belongs to; the program refuses
# if that is not the server it is talking to.
#
# IT ENDS BEFORE THE RUNNER ENDS IT. Killing kubectl does not end what it
# started in the pod, so the program there has its own limit, inside this
# verb's `timeout`, and its one statement a shorter one on the server.
#
# ENV (test seams): BOSS_KUBECTL (infra/estate/ops-credentials.sh's reader,
# undeclared-objects.sh); BOSS_INDEX_REBUILD_POD_LIB and
# BOSS_INDEX_REBUILD_POD_DIR, where the program finds secret-header.sh and
# index-rebuild.py in the pod.
#
# Exit 78 is a refusal that changed nothing, 1 an answer that could not be had
# or a rebuild that is not proven.
set -uo pipefail
ME=rebuild-a-damaged-index
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(cd "$HERE/../.." && pwd)"
POD_LIB="${BOSS_INDEX_REBUILD_POD_LIB:-/usr/local/bin/lib}"
POD_DIR="${BOSS_INDEX_REBUILD_POD_DIR:-/opt/boss/infra/postgres}"
# Seconds: what the program gives itself, and what `timeout` gives it, with 60
# more to report. Held inside the verbs' own by rebuild_a_damaged_index_sh.rs.
PLAN_S=400 PLAN_KILL_S=420
ACT_S=1560 ACT_KILL_S=1620

refuse() { echo "$ME: REFUSED: $*" >&2; exit 78; }
fail() { echo "$ME: CANNOT ANSWER: $*" >&2; exit 1; }

if [ "${1-}" = --plan ]; then
    [ $# -eq 2 ] || refuse "usage: $ME --plan <schema.index>"
    INDEX=$2 WHAT=(--plan "$2") SECONDS_FOR=$PLAN_S KILL_AFTER=$PLAN_KILL_S
else
    [ $# -eq 2 ] || refuse "usage: $ME <schema.index> <plan-sha256>: it rebuilds only under a signed plan, which plan-a-damaged-index-rebuild renders"
    [[ $2 =~ ^[0-9a-f]{64}$ ]] || refuse "the plan's hash must be 64 hex characters"
    INDEX=$1 WHAT=("$1" "$2") SECONDS_FOR=$ACT_S KILL_AFTER=$ACT_KILL_S
fi
[[ $INDEX =~ ^[a-z_][a-z0-9_]{0,62}\.[a-z_][a-z0-9_]{0,62}$ ]] \
    || refuse "the index must be given as schema.name, in small letters, digits and underscores"

PORT=$(sed -n 's/^[[:space:]]*jobs=\([0-9][0-9]*\)[[:space:]]*$/\1/p' "$HERE/sor-ports.env")
[[ $PORT =~ ^[0-9]+$ ]] || fail "$HERE/sor-ports.env names no jobs=<port> line"
KUBECTL_LINE=$("$REPO/infra/cluster/undeclared-objects.sh" --kubectl) || fail "no kubectl to reach the database with (above)"
read -r -a KUBECTL <<<"$KUBECTL_LINE"

# --- the disk, and the server it belongs to --------------------------------
DISK=$("${KUBECTL[@]}" -n boss exec postgres-0 -c postgres -- \
    sh -c 'df -Pk /var/lib/postgresql/data | sed -n 2p && sed -n 3p "$PGDATA/postmaster.pid"') \
    || fail "postgres-0 did not say how much of its disk is free (above)"
FREE_KB=$(awk 'NR == 1 { print $4 }' <<<"$DISK")
STARTED=$(awk 'NR == 2 { print $1 }' <<<"$DISK")
[[ $FREE_KB =~ ^[0-9]+$ && $STARTED =~ ^[0-9]+$ ]] || fail "postgres-0 answered no free space and start time: $DISK"

# --- the program that runs in the boss container ---------------------------
# POSIX sh: the image's is dash. $1 the jobs port, $2 the directory of
# secret-header.sh, $3 of index-rebuild.py, $4 the limit; then its arguments.
# It reads the recorded backups as an auditor and hands them over on stdin.
IN_POD=$(cat <<'SH'
set -u
port=$1 lib=$2 dir=$3 bound=$4
shift 4
[ -r "$dir/index-rebuild.py" ] || { echo "in-pod: this build has no $dir/index-rebuild.py yet" >&2; exit 1; }
[ -r "$lib/secret-header.sh" ] || { echo "in-pod: $lib/secret-header.sh is missing, so the backups cannot be read" >&2; exit 1; }
d=$(mktemp -d) || exit 1
trap 'rm -rf "$d"' EXIT
. "$lib/secret-header.sh"
url="http://127.0.0.1:$port/api/jobs?kind=maintenance-backup&status=closed&limit=10"
user='{"id":"automation:ops-runner","role":"audit-readonly","access_tier":"auditor","territory_account_ids":[],"direct_report_ids":[],"department":"platform"}'
machine_token_header MT_HDR "$url" || exit 1
code=$(curl -sS --max-time 30 -o "$d/backups" -w '%{http_code}' ${MT_HDR:+-H "$MT_HDR"} -H "x-boss-user: $user" "$url") || code=none
[ "$code" = 200 ] || { echo "in-pod: the recorded backups could not be read (HTTP $code)" >&2; exit 1; }
timeout -k 60 "$bound" python3 -B "$dir/index-rebuild.py" "$@" < "$d/backups"
SH
)
in_pod() {
    "${KUBECTL[@]}" -n boss exec deploy/boss -c boss -- sh -c "$IN_POD" index-rebuild \
        "$PORT" "$POD_LIB" "$POD_DIR" "$KILL_AFTER" \
        "${WHAT[@]}" --free-bytes "$((FREE_KB * 1024))" --server-start "$STARTED" --seconds "$SECONDS_FOR"
}

# A plan's stdout is the signed bytes, and its hash rides stderr: both are
# handed through untouched.
if [ "${WHAT[0]}" = --plan ]; then
    in_pod
    exit
fi

echo "$ME: ops-request ${OPS_REQUEST_ID:-unnamed} asks for $INDEX under plan $2" >&2
SAID=$(in_pod)
RC=$?
printf '%s\n' "$SAID"
if [ "$RC" -ne 0 ]; then
    [ "$RC" -ne 78 ] || exit 78
    echo "$ME: FAILED: the rebuild of $INDEX is NOT proven (exit $RC); the lines above say what stands. If they do not, it may still be running, for half an hour at most: read plan-a-damaged-index-rebuild $INDEX again" >&2
    exit 1
fi
# The effect line is printed here, and only over the program's own read-back.
if [ "${SAID##*$'\n'}" != "read-back passed: $INDEX" ]; then
    echo "$ME: FAILED: the rebuild of $INDEX answered 0 without its read-back, so it is NOT proven" >&2
    exit 1
fi
echo "$ME: $INDEX was rebuilt once and read back: it passes the check, with every row of its table in it"
