#!/usr/bin/env bash
# check-lane/run.sh — compile and test one pushed branch's crates in the
# shared check lane, or run its pre-flight there (THE TWO CHECKS, below),
# and leave ONE receipt line in the pod log (item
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
# THE TWO CHECKS (item 7bfa8db1). CHECK_KIND is `tests`, the crates' own
# `cargo test`, or `pre-flight`, the branch's `infra/gate.sh --lint`: the
# command a builder runs in its own worker before it gates. The receipt
# says which ran, under `check`, so one is never read as the other. A
# pre-flight is believed on two things that agree, its exit and the two
# lines gate.sh ends a whole run on, read as the LAST two of its output.
# gate.sh exits 1 for a lost temp file and 2 for a full disk as well, so an
# exit alone does not say the branch was judged; and the pins it runs start
# gate.sh over trees of their own, so neither does such a line on the way
# (review c138cc60 F1: an earlier red, then a setup step that gave up, was
# recorded as the branch's red). Anything but the two agreeing is a
# refusal. `said` is the first of the two, which on a red names the checks
# that failed.
#
# THE RECEIPT is the line `check-lane: receipt <json>`, printed exactly
# once on every path that reaches the end of this file or a refusal:
# branch, head and base (the merge-base with main), check, crates, seed,
# node, seconds (whole and per phase), test counts summed from cargo's
# `test result:` lines, the tests that failed by name (failed_tests, below;
# left out when none is named or they do not fit), the work volume's
# highest use in MiB (disk_peak_mib, null when nothing ran), the
# container's most memory (WHAT IT HELD, below), exit status and status.
# `boss check` reads it from the pod log and records it on the caller's run.
#
# EXIT STATUS: the check's own, or 78 when it could not run at all (a
# missing input, a refused fetch, no database) or a pre-flight ended
# without its verdict — the receipt then
# says `refused` and names the stage, so a refusal never reads as a red.
set -uo pipefail

started=$(date +%s)
WORK=${CHECK_WORK:-/check-target}
SRC=$WORK/src
HANDOVER=$WORK/source.json
LOG=$WORK/test.log
head="" base="" stage=start
passed=0 failed=0 ignored=0 seconds_fetch=0 seconds_test=0
KIND=${CHECK_KIND:-}
said="" failed_tests=""
# The longest receipt `boss check` reads, in bytes, without its prefix:
# check.rs's RECEIPT_MAX, whose tests hold the two equal.
RECEIPT_MAX=8192
PEAK=$WORK/disk-peak-mib
disk_peak=null

# The work volume's use, in MiB; nothing when du gave no number. A file
# cargo removes while du walks is not an error worth a verdict.
disk_mib() {
    du -sm "$WORK" 2>/dev/null | awk 'NR == 1 && $1 ~ /^[0-9]+$/ { print $1 }'
}

# THE DISK, WHILE THE CHECK RUNS (backlog 9161d217). The first acceptance
# run was evicted for disk after 77 minutes with nothing said on the way,
# and an evicted pod keeps no log. So the highest reading goes onto the
# receipt, and the log says the use every DISK_SAY seconds, where a reader
# of a running pod sees it climb. The sleep holds no output open, so one
# that outlives the kill below keeps no reader of this log waiting.
DISK_EVERY=${CHECK_DISK_EVERY:-30}
DISK_SAY=300
watch_disk() {
    local now top=0 said=-$DISK_SAY
    while :; do
        now=$(disk_mib)
        if [ "${now:-0}" -gt "$top" ]; then
            top=$now
            echo "$top" > "$PEAK.part" && mv "$PEAK.part" "$PEAK"
        fi
        if [ -n "$now" ] && [ $((SECONDS - said)) -ge "$DISK_SAY" ]; then
            said=$SECONDS
            echo "check-lane: work volume $now MiB after ${SECONDS}s"
        fi
        sleep "$DISK_EVERY" > /dev/null 2>&1
    done
}

# WHAT IT HELD, IN MEMORY (item 7bfa8db1). A pre-flight was never measured
# in this container's 8 GiB, so each check says its most. memory_peak_mib is
# the kernel's own number for the container, and counts file cache, which
# the kernel gives back, so a big build reads near the limit.
# memory_anon_peak_mib is what it cannot give back, the highest of a reading
# every MEMORY_EVERY seconds, so a shorter peak can be missed. A reading
# that is not there is null and said, never a number.
CGROUP=${CHECK_CGROUP:-/sys/fs/cgroup}
ANON=$WORK/memory-anon-peak
MEMORY_EVERY=5
memory_peak=null memory_anon=null
anon_bytes() { awk '$1 == "anon" && NF == 2 { print $2; exit }' "$CGROUP/memory.stat" 2>/dev/null; }
watch_memory() {
    while :; do
        anon_bytes >> "$ANON"
        sleep "$MEMORY_EVERY" > /dev/null 2>&1
    done
}
# The highest whole number of bytes on stdin, in MiB rounded up; `null` for
# none, and for one past what a machine holds.
most_mib() {
    awk '/^[0-9]+$/ && length($0) < 15 && $0 + 0 > top { top = $0 + 0 }
         END { if (top) printf "%d\n", (top + 1048575) / 1048576; else print "null" }'
}
read_memory() {
    memory_peak=$(cat "$CGROUP/memory.peak" 2>/dev/null | most_mib)
    memory_anon=$({ cat "$ANON" 2>/dev/null; anon_bytes; } | most_mib)
    if [ "$memory_peak" = null ] || [ "$memory_anon" = null ]; then
        echo "check-lane: the peak memory was not read (memory.peak $memory_peak, memory.stat anon $memory_anon, in $CGROUP)"
    fi
}

# THE NAMES GIVE WAY TO THE VERDICT (review 20e85400). `boss check` drops
# the whole receipt past RECEIPT_MAX bytes, and a name is the branch's own
# text: a control character is one there and six in JSON. So the encoded
# line is measured, and one that is too long goes out without the names.
receipt() { # <exit> <status> [reason]
    local line
    line=$(receipt_line "$@")
    if [ -n "$failed_tests" ] && [ "$(printf '%s' "$line" | wc -c)" -gt "$RECEIPT_MAX" ]; then
        echo "check-lane: the names of the failed tests do not fit the receipt; they are in this log"
        failed_tests=""
        line=$(receipt_line "$@")
    fi
    [ -z "$line" ] || printf 'check-lane: receipt %s\n' "$line"
}

receipt_line() { # <exit> <status> [reason]
    jq -nc \
        --arg branch "${CHECK_BRANCH:-}" --arg head "$head" --arg base "$base" \
        --arg crates "${CHECK_CRATES:-}" --arg node "${NODE_NAME:-}" \
        --arg jobs "${CARGO_BUILD_JOBS:-}" --arg status "$2" \
        --arg reason "${3:-}" --arg stage "$stage" \
        --argjson exit "$1" --argjson seconds "$(( $(date +%s) - started + seconds_fetch ))" \
        --argjson fetch "$seconds_fetch" --argjson test "$seconds_test" \
        --argjson passed "$passed" --argjson failed "$failed" --argjson ignored "$ignored" \
        --argjson disk_peak "$disk_peak" \
        --argjson memory_peak "$memory_peak" --argjson memory_anon "$memory_anon" \
        --arg check "$KIND" --arg said "${said:0:600}" \
        --arg failed_tests "$failed_tests" \
        '{schema: 1, branch: $branch, head: $head, base: $base, check: $check,
          crates: ($crates | split(" ") | map(select(. != ""))),
          seed: "none", node: $node, jobs: $jobs,
          seconds: $seconds,
          phases: {fetch: $fetch, (if $check == "pre-flight" then $check else "test" end): $test},
          tests: {passed: $passed, failed: $failed, ignored: $ignored},
          disk_peak_mib: $disk_peak,
          memory_peak_mib: $memory_peak, memory_anon_peak_mib: $memory_anon,
          exit: $exit, status: $status}
         + (if $said == "" then {} else {said: $said} end)
         + (if $failed_tests == "" then {} else {failed_tests: ($failed_tests | split("\n"))} end)
         + (if $reason == "" then {} else {reason: $reason, stage: $stage} end)'
}

refuse() { # <reason>
    echo "check-lane: REFUSED at $stage: $1" >&2
    receipt 78 refused "$1"
    exit 78
}

[ -n "${CHECK_BRANCH:-}" ] || refuse "CHECK_BRANCH is not set"
case "$KIND" in
    tests) [ -n "${CHECK_CRATES:-}" ] || refuse "CHECK_CRATES is not set" ;;
    pre-flight) CHECK_CRATES="" ;;
    *) refuse "CHECK_KIND '$KIND' is no check this lane knows" ;;
esac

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
echo "check-lane: $KIND of $CHECK_BRANCH@$head, base $base, crates: ${CHECK_CRATES:-(none named)}"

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
# WHAT FILLED THE VOLUME (backlog 9161d217, measured 2026-12-16 at 17ffc232
# in a dev-build worker over boss-jobs' lib and 29 of its 283 test targets,
# scaled to all). Two runs in a row were evicted at 60 GiB, compiling:
#
#                                  a test target   all of boss-jobs
#   as it was                      209 MiB         62 GiB
#   no incremental files           130 MiB         38 GiB
#   and no debug info              42 MiB          14 GiB
#
# cargo links every test target before it runs the first, so the volume
# holds them all at once. Incremental files help a second build, and this
# is a cold, single one: the gate turns them off too (infra/gate.sh). The
# debug info is the line tables of every crate, copied into each binary.
# Only a backtrace reads it, and nothing here sets RUST_BACKTRACE; a
# panic's own file and line are compiled in and still printed. Neither
# setting changes which tests are built or run.
export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
cd "$SRC" || refuse "cannot enter $SRC"
t0=$(date +%s)
: > "$ANON"
watch_disk &
watcher=$!
watch_memory &
memory_watcher=$!
if [ "$KIND" = pre-flight ]; then
    stage=pre-flight
    echo "check-lane: infra/gate.sh --lint (${CARGO_BUILD_JOBS:-?} jobs)"
    bash infra/gate.sh --lint 2>&1 | tee "$LOG"
    piped=("${PIPESTATUS[@]}")
    rc=${piped[0]}
else
    echo "check-lane: cargo test ${args[*]} (${CARGO_BUILD_JOBS:-?} jobs)"
    cargo test "${args[@]}" 2>&1 | tee "$LOG"
    rc=${PIPESTATUS[0]}
fi
seconds_test=$(( $(date +%s) - t0 ))
kill "$watcher" "$memory_watcher" 2>/dev/null
wait "$watcher" "$memory_watcher" 2>/dev/null
read_memory
# The last reading counts too. The file is on the branch's volume, so what
# is not a number is no reading, never a broken receipt.
disk_peak=$({ cat "$PEAK" 2>/dev/null; disk_mib; } \
    | awk '/^[0-9]+$/ && length($0) < 10 && $0 + 0 > top { top = $0 + 0 } END { print (top ? top : "null") }')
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
# WHICH ONES (backlog a35c0906). The first red pre-flight here named its
# check and not the test, which had to be found in the pod's log. libtest
# says `test <name> ... FAILED` once per failure, in both checks: gate.sh
# prints the log of a check that failed. The first ten names, once each, so
# the receipt stays small; tests.failed is the count. They come from the
# branch's own output, so they say where to look and judge nothing. Only a
# name that is kept is remembered: the rest of a long log is read and let go.
failed_names() {
    sed -nE 's/^test (.+) \.\.\. FAILED$/\1/p' "$LOG" \
        | awk 'n < 10 { name = substr($0, 1, 200); if (!(name in kept)) { kept[name]; n++; print name } }'
}
if [ "$rc" -ne 0 ]; then
    failed_tests=$(failed_names)
fi
if [ "$KIND" = pre-flight ]; then
    # A log that lost its last words can end on an earlier verdict.
    [ "${piped[1]}" -eq 0 ] \
        || refuse "the output of infra/gate.sh --lint was not kept whole (tee exited ${piped[1]}), so how it ended is not known"
    # Only how it ended is a verdict, and only with its own exit (THE TWO
    # CHECKS). check.rs runs gate.sh's own endings through these.
    mapfile -t end < <(tail -n 2 "$LOG")
    case "$rc:${end[1]:-}" in
        '0:pre-flight: the build and the test suites are still unproven — this is NOT a gate.')
            verdict='^pre-flight: clean; ' ;;
        '1:pre-flight: fix these before spending a gate on them.' | \
        '1:pre-flight: stopped after fmt and the lint roster '*' run it again.')
            verdict='^pre-flight: [1-9][0-9]* check\(s\) failed: .' ;;
        *) verdict='' ;;
    esac
    if [ -n "$verdict" ] && [[ ${end[0]} =~ $verdict ]]; then
        said=${end[0]}
    else
        last=$(grep -aE '^(gate|gate\.sh|infra/gate\.sh|pre-flight): ' "$LOG" | tail -n 1)
        refuse "infra/gate.sh --lint exited $rc without ending on the verdict that exit has, so it judged nothing; the last thing it said: ${last:0:300}"
    fi
fi
if [ "$rc" -eq 0 ]; then
    receipt "$rc" passed
else
    receipt "$rc" failed
fi
exit "$rc"
