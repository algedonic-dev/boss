#!/usr/bin/env bash
# check-lane/run.sh — compile and test one pushed branch's crates in the
# shared check lane, and leave ONE receipt line in the pod log (item
# 0ce148fc, design 71deb9bf decision 1, David 2026-12-11 17:37Z: "Yes,
# let's use w-4"; car 1 of the item's plan).
#
# WHY THIS EXISTS. Every builder compiled cold in its own 40Gi dev-build
# worker: infra/dev/dev-build.py's WORKER_VOLUME_LIMIT (8) capped building
# robots at 8 of 14 slots, one targeted test pass of boss-dispatcher left
# ~20G of target (e3ec2d95), and a pre-flight ran ~55 of ~70 min of run
# 4d5fc254 (51555fc4). The lane moves the compile into ONE gate-shaped
# Job on the host the `checks` station row names, so a builder no longer
# needs a worker volume to learn whether its crates test green.
#
# WHAT RUNS THIS. `boss check <branch> -p <crate>...` renders
# infra/check-lane/check-lane.yaml with THIS FILE inlined as the check
# container's script. Both are compiled into the `boss` binary
# (include_str!), and the published `boss` is built from main, so the
# script a check runs is main's, never the candidate branch's. The
# candidate's code runs only under `cargo test`, as uid 65534 in gid 1500,
# in this pod's own emptyDir, with no service-account token.
#
# NO CREDENTIAL IS IN THIS CONTAINER (review 5857fe89 F2). The branch's
# code runs here, so the fetch that needs the forge credential is another
# container's, fetch.sh, which has exited before this one starts. It
# leaves the pinned checkout at src/ and source.json beside it: the head,
# the base, its seconds, or why it refused, which is printed here as the
# receipt. Both are read BEFORE any of the branch's code runs.
#
# CAR 1 IS COLD, and says so. The receipt's `seed` is "none": there is no
# warm target yet, so `seconds` is a cold targeted compile, the number
# e3ec2d95 asks for and nothing recorded until now. The warm seed (a
# claim on the lane's host holding a target built ONLY from a main sha,
# stamped with that sha, copied into this emptyDir before the candidate
# builds) is the next car; candidate code must never write it.
#
# THE RECEIPT is the line `check-lane: receipt <json>`, printed exactly
# once on every path that reaches the end of this file or a refusal:
# branch, head and base (the merge-base with main), crates, seed, node,
# seconds (whole and per phase), test counts summed from cargo's
# `test result:` lines, exit status and status. `boss check` reads it
# from the pod log and records it on the caller's run.
#
# EXIT STATUS: cargo's own, or 78 when the check could not run at all (a
# missing input, a refused fetch, no database) — the receipt then
# says `refused` and names the stage, so a refusal never reads as a red.
set -uo pipefail

started=$(date +%s)
WORK=${CHECK_WORK:-/check-target}
SRC=$WORK/src
HANDOVER=$WORK/source.json
LOG=$WORK/test.log
head="" base="" stage=start
passed=0 failed=0 ignored=0 seconds_fetch=0 seconds_test=0

receipt() { # <exit> <status> [reason]
    jq -nc \
        --arg branch "${CHECK_BRANCH:-}" --arg head "$head" --arg base "$base" \
        --arg crates "${CHECK_CRATES:-}" --arg node "${NODE_NAME:-}" \
        --arg jobs "${CARGO_BUILD_JOBS:-}" --arg status "$2" \
        --arg reason "${3:-}" --arg stage "$stage" \
        --argjson exit "$1" --argjson seconds "$(( $(date +%s) - started + seconds_fetch ))" \
        --argjson fetch "$seconds_fetch" --argjson test "$seconds_test" \
        --argjson passed "$passed" --argjson failed "$failed" --argjson ignored "$ignored" \
        '{schema: 1, branch: $branch, head: $head, base: $base,
          crates: ($crates | split(" ") | map(select(. != ""))),
          seed: "none", node: $node, jobs: $jobs,
          seconds: $seconds, phases: {fetch: $fetch, test: $test},
          tests: {passed: $passed, failed: $failed, ignored: $ignored},
          exit: $exit, status: $status}
         + (if $reason == "" then {} else {reason: $reason, stage: $stage} end)' \
        | sed 's/^/check-lane: receipt /'
}

refuse() { # <reason>
    echo "check-lane: REFUSED at $stage: $1" >&2
    receipt 78 refused "$1"
    exit 78
}

[ -n "${CHECK_BRANCH:-}" ] || refuse "CHECK_BRANCH is not set"
[ -n "${CHECK_CRATES:-}" ] || refuse "CHECK_CRATES is not set"

# What the fetch stage left: the pinned source, or its refusal.
stage=source
handed() { jq -r --arg k "$1" '.[$k] // empty' "$HANDOVER" 2>/dev/null; }
seconds=$(handed seconds)
case "$seconds" in
    '' | *[!0-9]*) refuse "the fetch stage left no source (its log: container fetch)" ;;
esac
seconds_fetch=$seconds
head=$(handed head) base=$(handed base) reason=$(handed reason)
if [ -n "$reason" ]; then
    stage=$(handed stage)
    refuse "$reason"
fi
[ -n "$head" ] && [ -n "$base" ] || refuse "the fetch stage named no head or no base"
echo "check-lane: $CHECK_BRANCH@$head, base $base, crates: $CHECK_CRATES"

# The sidecar is this pod's own database (127.0.0.1, never a forward to
# the cluster's), started before this container; wait for it to listen.
stage=database
DB_PORT=${CHECK_DB_PORT:-5432}
listening() { (exec 3<>"/dev/tcp/127.0.0.1/$DB_PORT") 2>/dev/null; }
for _ in $(seq 1 60); do
    listening && break
    sleep 1
done
listening || refuse "the database sidecar did not listen on 127.0.0.1:$DB_PORT within 60 s"

stage=test
args=()
for c in $CHECK_CRATES; do
    args+=(-p "$c")
done
export CARGO_TARGET_DIR=$WORK/target CARGO_HOME=$WORK/cargo
cd "$SRC" || refuse "cannot enter $SRC"
t0=$(date +%s)
echo "check-lane: cargo test ${args[*]} (${CARGO_BUILD_JOBS:-?} jobs)"
cargo test "${args[@]}" 2>&1 | tee "$LOG"
rc=${PIPESTATUS[0]}
seconds_test=$(( $(date +%s) - t0 ))
# `test result: ok. 12 passed; 0 failed; 3 ignored; 0 measured; ...`, one
# line per test binary, summed.
read -r passed failed ignored < <(awk '
    /^test result: / {
        for (i = 2; i <= NF; i++) {
            if ($i == "passed;") p += $(i - 1)
            if ($i == "failed;") f += $(i - 1)
            if ($i == "ignored;") g += $(i - 1)
        }
    }
    END { print p + 0, f + 0, g + 0 }
' "$LOG")
passed=${passed:-0} failed=${failed:-0} ignored=${ignored:-0}
if [ "$rc" -eq 0 ]; then
    receipt "$rc" passed
else
    receipt "$rc" failed
fi
exit "$rc"
