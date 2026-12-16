#!/usr/bin/env bash
#
# boss-step — close a step on the open Job of a given Workflow.
#
#   ./infra/boss-step.sh <workflow> <step-slug-or-title> [key=value ...]
#   ./infra/boss-step.sh regenerate-deployment build source_ref=abc1234
#
# The point: work a machine did should be recorded by the machine that
# did it. A regen's `build` step closing because the build script
# finished is a fact; the same step closing because someone typed
# afterwards is a claim. The reason to model an operation as a Job is
# that its state stays true without anyone maintaining it.
#
# ## Behaviour
#
# Finds the single OPEN Job of `<workflow>`, finds the step by its
# spec slug (`steps.spec_slug`, the stable machine-facing identifier —
# falling back to the rendered title for steps materialized before the
# column existed), merges the key=value pairs into its metadata,
# completes it.
#
# - No open Job → NO-OP, exit 0. These scripts run outside regens all
#   the time; a build is not required to belong to one, and failing a
#   build because no Job is open would be the tail wagging the dog.
# - More than one open Job → exit 1. Guessing which to close is worse
#   than stopping.
# - Step already terminal → retry its unchanged status to settle the
#   open packet. Identical evidence is idempotent; different evidence
#   is retained in the log and refused, never silently discarded.
#
# Metadata is MERGED, never replaced — by the server. The keys go
# through the step merge door (`PATCH .../steps/{id}/metadata`), then a
# PUT carries the status alone (backlog e39a9d2a, Stage 2). The step
# PUT swaps `metadata` wholesale, so this used to read the step and
# send every stored key back beside the new ones — including
# `authority_role`, which is what keeps a gated step gated — and its
# end state refuses any metadata body at all.
#
# Talks to jobs-api directly with an actor header, like
# feedback-queue.sh: the gateway is the browser edge and strips
# inbound `x-boss-*`, so terminal tooling cannot present itself there.
#
# All JSON parsing is jq with the payload on stdin and caller values
# passed via --arg, never spliced into the program text.
# feedback-queue.sh once embedded its parser in a double-quoted
# string and a literal double quote silently truncated the program.
set -euo pipefail

if [ $# -lt 2 ]; then
    sed -n '2,12p' "$0" >&2
    exit 2
fi

WORKFLOW="$1"; shift
STEP_TITLE="$1"; shift

# Host identity added below is not evidence of another invocation. An
# explicit result/output/summary is: it must survive a missing packet,
# including one whose predecessor closed but whose read-back was lost.
RECORDING_INPUT=0
if [ "$#" -gt 0 ] || [ -n "${SERVICE_RESULT:-}${BOSS_RUN_SUMMARY_FILE:-}${BOSS_STEP_OUTPUT_FILE:-}" ]; then
    RECORDING_INPUT=1
fi

# A mounted reading may be recorded before the operation ends (075d81f7).
# The same merge door, with no status transition or synthesized verdict.
METADATA_ONLY="${BOSS_STEP_METADATA_ONLY:-0}"
case "$METADATA_ONLY" in 0|1) ;; *) echo 'boss-step: BOSS_STEP_METADATA_ONLY must be 0 or 1' >&2; exit 2 ;; esac
REQUIRE_RECORD="${BOSS_STEP_REQUIRE_RECORD:-0}"
case "$REQUIRE_RECORD" in 0|1) ;; *) echo 'boss-step: BOSS_STEP_REQUIRE_RECORD must be 0 or 1' >&2; exit 2 ;; esac

# A VERDICT FOR THE RUN THAT JUST ENDED. systemd hands every
# ExecStopPost= process $SERVICE_RESULT (success / exit-code / timeout /
# signal / ...) and $EXIT_STATUS, and ExecStopPost runs whether ExecStart
# succeeded or not — unlike ExecStartPost, which systemd SKIPS when
# ExecStart fails. Until 2026-09-05 every timer completed its packet
# from ExecStartPost, so a failed run recorded nothing: the disk-floor
# sweep's 16:10 packet sat open through two FLOOR UNMET runs looking
# exactly like a run in progress, and forge-converge's 17:39 failure
# (exit 1) was closed "ok" by the next run's recovery. A packet that
# cannot say "failed" is not the record of the run.
#
# So when the caller passes no result of its own, the result IS the
# service result: `ok` for success (the word the outcome predicates
# route on), otherwise systemd's word for how it died, with the exit
# status beside it. An explicit result= pair still wins.
if [ "$METADATA_ONLY" = 0 ] && [ -n "${SERVICE_RESULT:-}" ] && ! grep -q '^result=' <<< "$(printf '%s\n' "$@")"; then
    if [ "$SERVICE_RESULT" = "success" ]; then
        set -- "$@" "result=ok"
    else
        set -- "$@" "result=$SERVICE_RESULT" "exit_status=${EXIT_STATUS:-unknown}"
    fi
fi
# WHAT THE RUN ITSELF RECORDED — the other half of the verdict.
#
# $SERVICE_RESULT says whether the run died; it cannot say what the run
# DID. boss-gcp-converge's packet carried `result=ok` and nothing else
# until 2026-09-11, and on the day an ops-runner install block landed that
# was enough to support the wrong conclusion: both converges had installed
# it, both packets said only "ok", and establishing which took an
# ops-request and 200 journal lines off the host (infra/run-summary.sh
# carries the measurement and the shape).
#
# So a unit may leave structured facts in $BOSS_RUN_SUMMARY_FILE — a path
# its unit declares ONCE, in `Environment=`, which both `ExecStart=` and
# this `ExecStopPost=` inherit, so producer and consumer cannot disagree
# about where it is (CLAUDE.md §9a). They merge onto the step UNDER the
# caller's explicit pairs, which still win.
#
# READ AND MOVED ASIDE, and the file's absence is itself recorded. The run
# that wrote it has ended; leaving it would let the NEXT run's ExecStopPost
# stamp these facts on a packet they do not belong to — a stale record
# reads exactly as confident as a true one. It was DELETED here, before
# anything was sent, until 2026-12-16: converge 8b52dae3, the one that
# restarted production Postgres, was refused 413 at the merge and its
# record went with the file (backlog 523a559c). So it is deleted when the
# packet holds it, and any other ending leaves it whole and says where.
# `summary_absent` rather than silence for the same reason: "the run left
# no summary" is a finding, and the alternative is a packet that looks
# like every other packet.
#
# Kept as JSON rather than flattened to key=value pairs: an anomaly field
# holds the lines that caused it, verbatim, newlines and all, and a pair
# list cannot carry those without losing exactly the detail they are there
# for.
SUMMARY_JSON=""
# This run's summary as it was written, until RECORDED says the packet has
# it. The trap is set here, before secret-header chains its own onto it.
RECORD_FILE=""
RECORDED=0
metadata_file=""
finish() {
    [ -z "$metadata_file" ] || rm -f "$metadata_file"
    [ -n "$RECORD_FILE" ] && [ -s "$RECORD_FILE" ] || return 0
    if [ "$RECORDED" = 1 ]; then
        rm -f "$RECORD_FILE"
        return 0
    fi
    echo "boss-step: this run's summary is on no packet; it is whole in $RECORD_FILE" >&2
    # A pod's files end with the pod, so there its log is the copy.
    [ -z "${KUBERNETES_SERVICE_HOST:-}" ] || cat "$RECORD_FILE" >&2
}
trap finish EXIT
if [ -n "${BOSS_RUN_SUMMARY_FILE:-}" ]; then
    # Required recording acknowledges the producer's object, never the
    # legacy summary_absent fallback. Leave refused evidence for retry.
    if [ "$REQUIRE_RECORD" = 1 ]; then
        . "$(dirname "$0")/lib/jq.sh"
        if ! jq_doc_file "$BOSS_RUN_SUMMARY_FILE" || ! jq -e -s 'length == 1 and (.[0] | type == "object")' "$BOSS_RUN_SUMMARY_FILE" >/dev/null 2>&1; then
            echo 'boss-step: required summary is missing, empty or not one JSON object; nothing acknowledged' >&2
            exit 1
        fi
    fi
    if [ ! -s "$BOSS_RUN_SUMMARY_FILE" ]; then
        SUMMARY_JSON=$(jq -nc --arg f "$BOSS_RUN_SUMMARY_FILE" \
            '{summary_absent: ($f + " was not written by this run")}')
    elif ! SUMMARY_JSON=$(jq -ce 'if type == "object" then . else error("not an object") end' \
            "$BOSS_RUN_SUMMARY_FILE" 2>/dev/null); then
        SUMMARY_JSON=$(jq -nc --arg f "$BOSS_RUN_SUMMARY_FILE" \
            '{summary_absent: ($f + " is not a JSON object")}')
    fi
    RECORD_FILE=$BOSS_RUN_SUMMARY_FILE
    if [ ! -s "$RECORD_FILE" ]; then
        rm -f "$RECORD_FILE" 2>/dev/null || true
    elif [ "$REQUIRE_RECORD" = 0 ] && [ "$METADATA_ONLY" = 0 ]; then
        # The unit's own StateDirectory= when it has one: it outlives a
        # reboot, and /run does not. Those two modes' callers are still
        # running and own the file they named, so theirs is not moved.
        state_dir=${STATE_DIRECTORY:-}
        for keep_dir in "${state_dir%%:*}" "$(dirname "$BOSS_RUN_SUMMARY_FILE")"; do
            [ -n "$keep_dir" ] || continue
            aside=$(mktemp "$keep_dir/$WORKFLOW.run-record.XXXXXX.json" 2>/dev/null) || continue
            if mv -f "$BOSS_RUN_SUMMARY_FILE" "$aside" 2>/dev/null; then
                RECORD_FILE=$aside
                break
            fi
            rm -f "$aside"
        done
    fi
fi

# WHICH HOST RAN IT — recorded on the step, and the key of the one-open
# check below (backlog 79f7678b, 2026-09-26). The same derivation as
# boss-maintenance-wrap.sh, which says why: HOST_ID, else a converge
# unit's BOSS_NODE_ID, else the machine's own name; none in a pod, whose
# name is new every run. maintenance-estate-observe-host runs on the
# forge AND boss-gcp, and this counted and completed by kind alone — so
# one host's close could land on the other's packet, and two open made
# it refuse. An explicit host= pair still wins, as every explicit pair
# does. Pinned by a_loop_packet_names_its_host.rs.
HOST="${HOST_ID:-${BOSS_NODE_ID:-}}"
if [ -z "$HOST" ] && [ -z "${KUBERNETES_SERVICE_HOST:-}" ]; then
    HOST=$(uname -n)
fi
for pair in "$@"; do
    case "$pair" in host=*) HOST="${pair#host=}" ;; esac
done
if [ -n "$HOST" ] && ! grep -q '^host=' <<< "$(printf '%s\n' "$@")"; then
    set -- "$@" "host=$HOST"
fi

# The lint's self-test reads the pairs this run would record, and stops.
if [ -n "${BOSS_STEP_DRY_RUN:-}" ]; then
    if [ "$REQUIRE_RECORD" = 1 ]; then
        echo 'boss-step: a dry run cannot acknowledge a required record' >&2
        exit 1
    fi
    [ -n "$SUMMARY_JSON" ] && printf 'run-summary=%s\n' "$SUMMARY_JSON"
    RECORDED=1
    printf '%s\n' "$@"
    exit 0
fi

# WHERE THE PACKET GOES IS NOT A DEFAULT, IT IS A DECISION.
#
# This read `${BOSS_JOBS_URL:-http://127.0.0.1:7900}` until 2026-08-17.
# On a box whose local instance is not the system of record that
# fallback is a silent redirect, and it ran for weeks: the backup,
# audit-integrity and ledger-replay timers each left 7 packets on
# boss-gcp's demo instance and ZERO on the cluster SoR, while firing
# exactly on schedule. Every check in `timers-leave-a-packet` passed
# the whole time, because none of them can see WHERE a packet lands.
#
# The estate model already knows: `service_instances.authoritative` is
# true for boss-cluster and false for boss-gcp-local. It was inert
# metadata — nothing consulted it, and a plausible default beat it.
#
# So: no default. A maintenance tool with no system of record
# configured refuses, loudly, and systemd records a failed unit — which
# is a state somebody notices, unlike a packet filed in the wrong
# database. Set BOSS_JOBS_URL explicitly; every unit reads it from the
# host's /etc/boss/sor.env (infra/estate/estate.toml, rendered by the
# converge).
if [ -z "${BOSS_JOBS_URL:-}" ]; then
    echo "$(basename "$0"): BOSS_JOBS_URL is not set, and there is no safe default." >&2
    echo "    Defaulting to 127.0.0.1 is how nightly maintenance packets spent weeks" >&2
    echo "    landing on a non-authoritative instance (2026-08-17). Name the system of" >&2
    echo "    record explicitly:" >&2
    echo "        BOSS_JOBS_URL=http://<jobs-api-host>:<port> $(basename "$0") ..." >&2
    echo "    A unit pins it inline with env(1) on its Exec lines (timers-leave-a-packet check 7)." >&2
    exit 78   # EX_CONFIG — a configuration fault, not a run-time one.
fi
BASE="${BOSS_JOBS_URL}"

# An automated close should read as automation in the audit trail, not
# as whichever human happened to be logged in.
ACTOR="${BOSS_STEP_ACTOR:-automation:boss-step}"
BOSS_USER="{\"id\":\"$ACTOR\",\"role\":\"platform-admin\",\"access_tier\":\"operator\",\"territory_account_ids\":[],\"direct_report_ids\":[],\"department\":\"platform\"}"

# Transport-retry curl (25e518c0) — same resolution as
# boss-maintenance-wrap.sh: next-to-self (repo checkout and image
# both keep the pair together), PATH as the fallback.
API_CURL="$(dirname "$0")/boss-api-curl.sh"
[ -x "$API_CURL" ] || API_CURL=boss-api-curl.sh

# EVERY REQUEST HAS A DEADLINE (backlog 81bc8c90). The helper's
# BOSS_API_RETRY_DEADLINE bounds the re-sends of a REFUSED connect; it
# cannot bound one call that connects and is never answered, and until
# 2026-10-22 none of the three below carried --max-time: against a
# listener that accepts and never answers the call never returned
# (measured by review run ffb8efa0, killed at 90 s). Harmless in
# ExecStopPost; inside an ExecStart it holds the unit to its
# TimeoutStartSec — 90 minutes on the converge — and a oneshot then
# blocks the next run, the one that would ship the fix. The wrap's twin
# is BOSS_WRAP_MAX_TIME (re-review of 324597eb), and this matches its
# 30 s. The connect is bounded inside it: a black-holed SoR answers 28
# in at most 10 s, which the helper does not re-send. curl's 28 on
# either is named below and is never a success. Pinned by
# a_step_close_has_a_deadline.rs.
MAX_TIME="${BOSS_STEP_MAX_TIME:-30}"
# curl reads 0 as NO deadline, so zero (in any spelling) is refused too.
if [ -z "$MAX_TIME" ] || [ -n "${MAX_TIME//[0-9]/}" ] || [ -z "${MAX_TIME//0/}" ]; then
    echo "boss-step: BOSS_STEP_MAX_TIME='$MAX_TIME' is not a positive whole number of seconds — refusing rather than send a request with no deadline; '$STEP_TITLE' not recorded" >&2
    exit 2
fi
MAX_TIME=$((10#$MAX_TIME))
CONNECT_TIME=10
[ "$MAX_TIME" -ge "$CONNECT_TIME" ] || CONNECT_TIME=$MAX_TIME
# It stamps the machine token too, so every call carries both in one
# place (the header file is made below, before the first call).
api() {
    "$API_CURL" --connect-timeout "$CONNECT_TIME" --max-time "$MAX_TIME" \
        ${MT_HDR:+-H "$MT_HDR"} "$@"
}
# The phrase for a failed call: a timeout says so, by its deadline.
unanswered() {
    case "$1" in
        28) echo "not answered within ${MAX_TIME}s (curl exit 28; BOSS_STEP_MAX_TIME)" ;;
        *) echo "curl exit $1" ;;
    esac
}

# The machine token rides to curl in a 0600 file, never in its argv,
# where every local user reads it in ps (backlog 5f3ad356). The lib is
# found the way the curl helper is — lib/ next to this file, which is
# infra/lib in a checkout and /usr/local/bin/lib in the image (the
# Dockerfile COPYs it; the playground crawl copies lib/ whole).
SECRET_LIB="$(dirname "$0")/lib/secret-header.sh"
if [ ! -r "$SECRET_LIB" ]; then
    echo "boss-step: $SECRET_LIB is missing — the machine token cannot be sent without putting it in curl's command line; '$STEP_TITLE' not recorded" >&2
    exit 1
fi
# shellcheck source=infra/lib/secret-header.sh
. "$SECRET_LIB"
machine_token_header MT_HDR "$BOSS_JOBS_URL"

rc=0
jobs_json=$(api -fsS -H "x-boss-user: $BOSS_USER" \
        "$BASE/api/jobs?kind=$WORKFLOW&status=open&limit=50&full=true" 2>/dev/null) || rc=$?
if [ "$rc" -ne 0 ]; then
    echo "boss-step: jobs-api unreachable at $BASE, $(unanswered "$rc") — '$STEP_TITLE' not recorded" >&2
    exit 1
fi

if [ "$METADATA_ONLY" = 1 ] && ! printf '%s' "$jobs_json" | jq -se '
    length == 1 and (.[0] | type == "object" and (.data | type) == "array" and
    (.total | type) == "number" and .total == (.data | length))' >/dev/null; then
    echo 'boss-step: metadata-only needs the entire native open-job answer — no metadata recorded' >&2
    exit 1
fi

# The reply may be enveloped ({"data": [...]}) or a bare array; keep
# only the open rows either way — and only this host's, or a hostless
# one filed before hosts were named (see WHICH HOST above).
open_jobs=$(printf '%s' "$jobs_json" | jq --arg host "$HOST" '
    (if type == "object" and has("data") then .data else . end)
    | map(select(.status == "open"))
    | map(select((.metadata.host // "") as $h | $h == $host or $h == ""))')
open_count=$(printf '%s' "$open_jobs" | jq 'length')

if [ "$open_count" -eq 0 ]; then
    if [ "$RECORDING_INPUT" = 1 ]; then
        echo "boss-step: no open $WORKFLOW Job — current evidence is not recorded; full facts follow:" >&2
        [ -z "$SUMMARY_JSON" ] || printf '%s\n' "$SUMMARY_JSON" >&2
        [ "$#" -eq 0 ] || printf '%s\n' "$@" >&2
        if [ -n "${BOSS_STEP_OUTPUT_FILE:-}" ]; then
            if [ -r "$BOSS_STEP_OUTPUT_FILE" ]; then
                cat "$BOSS_STEP_OUTPUT_FILE" >&2
            else
                echo "boss-step: current output file unreadable: $BOSS_STEP_OUTPUT_FILE" >&2
            fi
        fi
        exit 1
    fi
    echo "boss-step: no open $WORKFLOW Job — nothing to record" >&2
    [ "$METADATA_ONLY" = 0 ] && [ "$REQUIRE_RECORD" = 0 ] || exit 1
    exit 0
fi
if [ "$open_count" -gt 1 ]; then
    ids=$(printf '%s' "$open_jobs" | jq -r '[.[].id[:8]] | join(", ")')
    echo "boss-step: $open_count open $WORKFLOW Jobs ($ids) — refusing to guess" >&2
    exit 1
fi

job=$(printf '%s' "$open_jobs" | jq '.[0]')
job_id=$(printf '%s' "$job" | jq -r '.id')

# Slug first (the stable identifier), title as fallback for steps
# materialized before spec_slug existed. Never both vocabularies in
# one pass — an exact slug match must not lose to a title elsewhere.
step=$(printf '%s' "$job" | jq --arg t "$STEP_TITLE" '
    ((.steps // []) | map(select(.spec_slug == $t)) | .[0])
    // ((.steps // []) | map(select(.title == $t)) | .[0])')

if [ "$step" = "null" ]; then
    have=$(printf '%s' "$job" | jq -r '
        [(.steps // [])[] | "\(.spec_slug // "?") (\(.title // "?"))"]
        | join(", ")')
    echo "boss-step: no step '$STEP_TITLE' on ${job_id:0:8} (has slug (title): $have)" >&2
    exit 1
fi

step_status=$(printf '%s' "$step" | jq -r '.status // ""')
if [ "$METADATA_ONLY" = 1 ]; then
    . "$(dirname "$0")/lib/jq.sh"
    if ! jq_doc_text "$job" || ! printf '%s' "$job" | jq -e -s --arg actor "$ACTOR" --arg workflow "$WORKFLOW" --argjson step "$step" '
        length == 1 and (.[0] |
        .kind == $workflow and .partition == "real" and .simulated == false and
        $step.job_id == .id and $step.assignee_id == $actor and
        ($step.status == "ready" or $step.status == "active"))' >/dev/null; then
        echo 'boss-step: metadata-only requires the actor-owned nonterminal step on a real native packet — no metadata recorded' >&2
        exit 1
    fi
fi
# Only the keys this run writes. The run summary merges DEEP onto what
# the step holds (`*`), so each of its top-level keys is sent as that
# deep merge; the merge door itself merges top-level keys only.
merged='{}'
# The run's own facts go under the caller's explicit pairs: a verdict the
# unit line states wins over one a script left in a file.
if [ -n "$SUMMARY_JSON" ]; then
    # A file-backed summary may exceed Linux's per-argument bound. Keep
    # both documents on stdin; deep merge and explicit-pair precedence
    # are unchanged (b11c5e91 worktree coverage).
    merged=$(printf '%s\n%s\n' "$step" "$SUMMARY_JSON" | jq -s '
        .[0] as $step | .[1] as $s |
        (($step.metadata // {}) * $s) | with_entries(select(.key as $k | $s | has($k)))')
fi
pairs='{}'
for pair in "$@"; do
    case "$pair" in
        *=*) ;;
        *)
            echo "boss-step: '$pair' is not key=value" >&2
            exit 2
            ;;
    esac
    pairs=$(printf '%s' "$pairs" \
        | jq --arg k "${pair%%=*}" --arg v "${pair#*=}" '. + {($k): $v}')
done

keys=$(printf '%s\n%s\n' "$merged" "$pairs" | jq -sc '.[0] + .[1]')
if [ "$METADATA_ONLY" = 1 ] && [ "$keys" = '{}' ]; then
    echo 'boss-step: metadata-only has no evidence to merge — nothing recorded' >&2
    exit 1
fi
metadata_data=(-d "$keys")
# A whole record the packet cannot hold has somewhere else to go only when
# it is a summary this script holds: an output file and a required record
# keep their own contract, which is to be refused whole.
CAN_REFER=0
if [ -n "$RECORD_FILE" ] && [ -s "$RECORD_FILE" ] && [ -z "${BOSS_STEP_OUTPUT_FILE:-}" ] \
        && [ "$REQUIRE_RECORD" = 0 ] && [ "$METADATA_ONLY" = 0 ]; then
    CAN_REFER=1
fi
too_large=""
if [ -n "$SUMMARY_JSON" ] || [ -n "${BOSS_STEP_OUTPUT_FILE:-}" ]; then
    # The break-glass chore needs its complete observed refusal, even past
    # Linux's 128 KiB per-argument limit (review a432c7be, d40eddc0).
    # Neither jq nor curl sees the bytes in argv; both read a private file.
    if [ -n "${BOSS_STEP_OUTPUT_FILE:-}" ] && { [ ! -f "$BOSS_STEP_OUTPUT_FILE" ] || [ ! -r "$BOSS_STEP_OUTPUT_FILE" ]; }; then
        echo "boss-step: output file is not readable: $BOSS_STEP_OUTPUT_FILE — no metadata recorded" >&2
        exit 1
    fi
    metadata_file=$(mktemp "${TMPDIR:-/tmp}/boss-step-output.XXXXXX")
    if [ -n "${BOSS_STEP_OUTPUT_FILE:-}" ]; then
        printf '%s' "$keys" | jq -c --rawfile output "$BOSS_STEP_OUTPUT_FILE" '. + {output: $output}' > "$metadata_file"
    else
        printf '%s\n' "$keys" > "$metadata_file"
    fi
    if [ ! -s "$metadata_file" ]; then
        echo 'boss-step: could not read the complete output into metadata — no metadata recorded' >&2
        exit 1
    fi
    # Json at the jobs step merge door uses axum's default 2 MiB body
    # limit. Judge the encoded body, never trim evidence to fit it.
    metadata_bytes=$(wc -c < "$metadata_file")
    if [ "$metadata_bytes" -gt 2097152 ] && [ "$CAN_REFER" = 1 ]; then
        too_large="the merge is $metadata_bytes bytes, over the jobs API's 2097152-byte body limit"
    elif [ "$metadata_bytes" -gt 2097152 ]; then
        echo "boss-step: complete output metadata is $metadata_bytes bytes, beyond the jobs API's 2097152-byte body limit — no metadata recorded; the chore log retains the whole output" >&2
        exit 1
    fi
    keys="@$metadata_file"
    metadata_data=(--data-binary "$keys")
fi
step_id=$(printf '%s' "$step" | jq -r '.id')
url="$BASE/api/jobs/$job_id/steps/$step_id"
if [ "$step_status" = completed ] || [ "$step_status" = skipped ]; then
    # Retry only the finished status, never its immutable evidence. The
    # server settles an open packet on this idempotent re-send. New facts
    # belong to a new invocation, not to its completed predecessor.
    if [ -n "$metadata_file" ]; then
        same=$(printf '%s' "$step" | jq --slurpfile patch "$metadata_file" '
            .metadata as $old | all($patch[0] | to_entries[]; $old[.key] == .value)')
    else
        same=$(printf '%s' "$step" | jq --argjson patch "$keys" '
            .metadata as $old | all($patch | to_entries[]; $old[.key] == .value)')
    fi
    status_body=$(printf '%s' "$step" | jq -c '{status}')
    retain_unrecorded_evidence() {
        echo 'boss-step: full current evidence not recorded follows:' >&2
        if [ -n "$metadata_file" ]; then
            cat "$metadata_file" >&2
        else
            printf '%s\n' "$keys" >&2
        fi
    }
    if ! api -fsS -X PUT -H 'content-type: application/json' -H "x-boss-user: $BOSS_USER" \
        -d "$status_body" "$url"; then
        echo "boss-step: finished step settlement failed; current evidence is not recorded" >&2
        retain_unrecorded_evidence
        exit 1
    fi
    if [ "$same" != true ] || [ "$REQUIRE_RECORD" = 1 ]; then
        echo "boss-step: $STEP_TITLE is $step_status; current evidence is not acknowledged — a fresh invocation packet is required" >&2
        retain_unrecorded_evidence
        exit 1
    fi
    RECORDED=1
    echo "boss-step: retried unchanged $step_status step $STEP_TITLE; original evidence retained"
    exit 0
fi
# The keys first: a result required at done is judged at the flip, so a
# merge that did not land is not followed by one.
merge_metadata() {
    merge_err=$(api -fsS -X PATCH -H "content-type: application/json" \
        -H "x-boss-user: $BOSS_USER" "$@" "$url/metadata" 2>&1 >/dev/null)
}
# refer_to_the_record WHY — the metadata for a summary too large for the
# packet (backlog 523a559c). The summary goes whole to the file store,
# attached to this packet by the door that reads it back; the step carries
# every value that is small, a note in the place of each that is not, and
# `summary_refused`, which names the whole: the tree's one evidence
# reference (boss_core::evidence) when it is attached, else this host and
# path with the store's own words. Nothing is cut that is not kept whole
# first. The values replace what an earlier run left under the same keys
# rather than merging into it: one run's outcome beside another run's
# commands would be a record of neither.
refer_to_the_record() {
    local sha size said file_id kept attach_rc=0
    sha=$(sha256sum "$RECORD_FILE" | cut -d' ' -f1) || return 1
    size=$(wc -c < "$RECORD_FILE") || return 1
    kept=$(jq -nc --arg why "$1" --arg sha "$sha" --argjson size "$size" \
        '{why: $why, sha256: $sha, size_bytes: $size}') || return 1
    said=$(BOSS_ACTOR="$ACTOR" timeout "$((MAX_TIME * 2))" \
        "${BOSS_CLI:-boss}" attach "$job_id" "$RECORD_FILE" 2>&1) || attach_rc=$?
    file_id=$(sed -n 's/.* as file \([0-9a-f-]\{36\}\),.*/\1/p' <<< "$said")
    if [ "$attach_rc" -eq 0 ] && [ "${#file_id}" -eq 36 ] \
            && grep -qF "$sha" <<< "$said" && grep -qF 'byte-identical' <<< "$said"; then
        ATTACHED=1
        kept=$(jq -c --arg id "$file_id" '. + {evidence: {"$evidence": {file_id: $id, sha256,
            size_bytes, mime: "application/json", encoding: "bytes"}}}' <<< "$kept") || return 1
    elif [ -n "${KUBERNETES_SERVICE_HOST:-}" ]; then
        # No file of a pod's is a place to send a reader.
        echo "boss-step: the summary could not be attached either, exit $attach_rc — $said" >&2
        return 1
    else
        kept=$(jq -c --arg host "$HOST" --arg at "$RECORD_FILE" --arg said "$said" --arg rc "$attach_rc" \
            '. + {kept_on: $host, kept_at: $at, not_attached: "boss attach exit \($rc): \($said[-1000:])"}' <<< "$kept") || return 1
    fi
    printf '%s\n%s\n%s\n' "$SUMMARY_JSON" "$kept" "$pairs" | jq -sc '
        def size: tojson | utf8bytelength;
        def note: "[\(size) bytes, whole in the record summary_refused names]";
        def fit($cap): if size <= $cap then .
            elif type == "string" then "\(.[0:1000]) \(note) \(.[-1000:])"
            else note end;
        (.[0] | map_values(
            (if size > 4096 and type == "object" then map_values(fit(4096)) else . end)
            | fit(16384)))
        + {summary_refused: .[1]} + .[2]' > "$metadata_file"
}
ATTACHED=0
rc=0
if [ "$keys" != '{}' ] && [ -z "$too_large" ]; then
    merge_metadata "${metadata_data[@]}" || rc=$?
    if [ "$rc" -eq 22 ] && [ "$CAN_REFER" = 1 ]; then
        # `-f` drops the body, so curl's own words are where the code is.
        case "$merge_err" in *'error: 413'*) too_large="the step merge answered 413 to $metadata_bytes bytes" ;; esac
    fi
fi
if [ -n "$too_large" ]; then
    echo "boss-step: $too_large; recording its small facts and where the whole is" >&2
    refer_to_the_record "$too_large" || exit 1
    rc=0
    merge_metadata --data-binary "@$metadata_file" || rc=$?
fi
if [ "$rc" -ne 0 ]; then
    echo "boss-step: metadata merge failed, $(unanswered "$rc") — $merge_err" >&2
    exit 1
fi
# The packet holds the summary now, or names the file that does: that one
# stays where the step says it is.
RECORDED=1
[ -z "$too_large" ] || [ "$ATTACHED" = 1 ] || RECORD_FILE=""
if [ "$METADATA_ONLY" = 1 ]; then
    echo "boss-step: recorded metadata on $WORKFLOW/$STEP_TITLE on ${job_id:0:8}; status unchanged"
    exit 0
fi
rc=0
put_err=$(api -fsS -X PUT -H "content-type: application/json" \
        -H "x-boss-user: $BOSS_USER" \
        -d '{"status":"completed"}' "$url" 2>&1 >/dev/null) || rc=$?
if [ "$rc" -ne 0 ]; then
    echo "boss-step: PUT failed, $(unanswered "$rc") — $put_err" >&2
    exit 1
fi
echo "boss-step: closed $WORKFLOW/$STEP_TITLE on ${job_id:0:8}"
